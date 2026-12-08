import { HttpHandler, type DefaultBodyType, type HttpResponseResolver, type PathParams } from "msw";

import {
  OastsHandlerError,
  parseMediaType,
  type ApplicationPath,
  type ParsedMediaType,
  type ScalarPartKind,
  type SourcePointer,
  validMultipartBoundary,
} from "./msw-runtime.ts";

/**
 * The body type MSW is told a handler may send.
 *
 * A document that leaves a media entry's schema open renders as `unknown`, which is not a body MSW
 * knows how to send — and a named alias resolving to `unknown` is not detectable by looking at the
 * emitted text. Deciding it in the type system instead makes the check total: a representable
 * union passes through unchanged, anything else widens to whatever MSW accepts.
 */
export type SendableBody<T> = [T] extends [DefaultBodyType] ? T : DefaultBodyType;

export type ParameterHelper =
  | "path-simple"
  | "path-simple-explode"
  | "path-label"
  | "path-label-explode"
  | "path-matrix"
  | "path-matrix-explode"
  | "query-form"
  | "query-form-explode"
  | "query-space-delimited"
  | "query-space-delimited-object"
  | "query-pipe-delimited"
  | "query-pipe-delimited-object"
  | "query-deep-object"
  | "query-deep-object-extended"
  | "header-simple"
  | "header-simple-explode"
  | "cookie-style"
  | "content-json-path"
  | "content-json-query"
  | "content-json-header";

type ScalarShape =
  | { readonly kind: "string"; readonly enum?: readonly unknown[] }
  | { readonly kind: "number"; readonly enum?: readonly unknown[] }
  | { readonly kind: "integer"; readonly enum?: readonly unknown[] }
  // An int64 under the bigint integer representation, which decodes to the bigint its digits spell; an int64 `enum` or `const` stays an `integer`, since its members stay numbers.
  | { readonly kind: "int64"; readonly enum?: never }
  | { readonly kind: "boolean"; readonly enum?: readonly unknown[] }
  | { readonly kind: "null"; readonly enum?: readonly unknown[] };

type LiteralShape = {
  readonly kind: "literal";
  readonly values: readonly unknown[];
};

type ParameterProperty = {
  readonly required: boolean;
  readonly shape: ParameterShape;
};

type ObjectShape = {
  readonly kind: "object";
  readonly properties: Readonly<Record<string, ParameterProperty>>;
  readonly additional: ParameterShape | boolean;
};

export type ParameterShape =
  | ScalarShape
  | LiteralShape
  | { readonly kind: "array"; readonly items: ParameterShape }
  | ObjectShape
  | { readonly kind: "nullable"; readonly value: ParameterShape }
  | { readonly kind: "union"; readonly variants: readonly ParameterShape[] }
  | { readonly kind: "intersection"; readonly variants: readonly ParameterShape[] }
  | { readonly kind: "unknown" }
  | { readonly kind: "never" };

type RequiredPropertyKeys<P extends Readonly<Record<string, ParameterProperty>>> = {
  [K in keyof P]: P[K]["required"] extends true ? K : never;
}[keyof P];

type OptionalPropertyKeys<P extends Readonly<Record<string, ParameterProperty>>> = Exclude<
  keyof P,
  RequiredPropertyKeys<P>
>;

type ProjectedObject<
  P extends Readonly<Record<string, ParameterProperty>>,
  D extends readonly unknown[],
> = {
  readonly [K in RequiredPropertyKeys<P>]: ProjectedValue<P[K]["shape"], [...D, unknown]>;
} & {
  readonly [K in OptionalPropertyKeys<P>]?: ProjectedValue<P[K]["shape"], [...D, unknown]>;
};

type ProjectedAdditional<
  S extends ObjectShape,
  D extends readonly unknown[],
> = S["additional"] extends ParameterShape
  ? { readonly [key: string]: ProjectedValue<S["additional"], [...D, unknown]> }
  : unknown;

type UnionValues<
  S extends readonly ParameterShape[],
  D extends readonly unknown[],
> = ProjectedValue<S[number], [...D, unknown]>;

type IntersectionValues<
  S extends readonly ParameterShape[],
  D extends readonly unknown[],
> = S extends readonly [
  infer Head extends ParameterShape,
  ...infer Tail extends readonly ParameterShape[],
]
  ? ProjectedValue<Head, [...D, unknown]> & IntersectionValues<Tail, D>
  : unknown;

type ProjectedScalar<S extends ScalarShape> = S extends {
  readonly enum: infer E extends readonly unknown[];
}
  ? E[number]
  : S extends { readonly kind: "int64" }
    ? bigint
    : S extends { readonly kind: "string" }
      ? string
      : S extends { readonly kind: "number" | "integer" }
        ? number
        : S extends { readonly kind: "boolean" }
          ? boolean
          : null;

// Generated descriptors stop two levels before this guard. It terminates instantiation only when
// callers widen a descriptor back to the recursive ParameterShape union.
export type ProjectedValue<
  S extends ParameterShape,
  D extends readonly unknown[] = [],
> = D["length"] extends 12
  ? unknown
  : S extends {
        readonly kind: "literal";
        readonly values: infer V extends readonly unknown[];
      }
    ? V[number]
    : S extends ScalarShape
      ? ProjectedScalar<S>
      : S extends { readonly kind: "array"; readonly items: infer I extends ParameterShape }
        ? ProjectedValue<I, [...D, unknown]>[]
        : S extends ObjectShape
          ? ProjectedObject<S["properties"], D> & ProjectedAdditional<S, D>
          : S extends {
                readonly kind: "nullable";
                readonly value: infer V extends ParameterShape;
              }
            ? ProjectedValue<V, [...D, unknown]> | null
            : S extends {
                  readonly kind: "union";
                  readonly variants: infer V extends readonly ParameterShape[];
                }
              ? UnionValues<V, D>
              : S extends {
                    readonly kind: "intersection";
                    readonly variants: infer V extends readonly ParameterShape[];
                  }
                ? IntersectionValues<V, D>
                : S extends { readonly kind: "never" }
                  ? never
                  : unknown;

/**
 * A projected parameter group, as the handler actually hands it over.
 *
 * Projection always writes every declared key and stores `undefined` where the request carried no
 * value, so an optional member is present-and-undefined rather than absent. Under
 * `exactOptionalPropertyTypes` those are different types, and a plain `tags?: string[]` would
 * reject the object the handler builds — so the optional members widen to admit the `undefined`
 * they really hold. Required members are untouched: this is a homomorphic mapped type, so it keeps
 * each member's optionality and only widens the ones that were already optional.
 */
export type Projected<T> = {
  [K in keyof T]: undefined extends T[K] ? T[K] | undefined : T[K];
};

export type RequestBodyMediaKind =
  | "json"
  | "text"
  | "binary"
  | "urlencoded"
  | "multipart"
  | "multipart-positional"
  | "multipart-stream"
  | "json-lines"
  | "json-seq";

/**
 * The `JSON.parse` reviver that reads each number's source text, which a handler takes from the client transform kernel as its `losslessInt64Reviver` and hands in through a descriptor, since this module imports nothing from the client output.
 * It makes every integer token outside the safe range the bigint it spells; `null` means the runtime gives a reviver no `context.source`.
 */
export type LosslessJsonParseReviver = (key: string, value: unknown) => unknown;

// Declared on methods, as the client runtime's hooks are, so a codec naming the wire and application types of its slot assigns where the kernel hands it a `JSON.parse` result.
type JsonValueDecoderHost = {
  revive(value: unknown, lossless: unknown): unknown;
  decode(value: unknown): unknown;
};

/**
 * The conversion of one JSON value an int64 reaches under the bigint integer representation, a body, an item or a part, emitted with the handler.
 * The text is parsed a second time with `lossless`, `revive` takes the exact token at each int64 path of the plain parse, so a `type: number` value keeps its plain parse, and `decode` converts the result to the value the resolver receives.
 * A `null` reviver skips the second parse and the revive, so `decode` reads the plain parse and refuses an int64 token the parse rounded.
 */
export type JsonValueDecoder = {
  readonly lossless: LosslessJsonParseReviver | null;
  readonly revive: JsonValueDecoderHost["revive"];
  readonly decode: JsonValueDecoderHost["decode"];
};

function decodedJson(text: string, decoder: JsonValueDecoder | undefined): unknown {
  return convertedJson(JSON.parse(text), text, decoder);
}

// `plain` is the plain parse of `text`.
function convertedJson(
  plain: unknown,
  text: string,
  decoder: JsonValueDecoder | undefined,
): unknown {
  if (decoder === undefined) {
    return plain;
  }
  return decoder.decode(
    decoder.lossless === null ? plain : decoder.revive(plain, JSON.parse(text, decoder.lossless)),
  );
}

type BodyFieldDescriptor = {
  readonly name: string;
  readonly required: boolean;
  readonly sourcePointer: SourcePointer;
};

export type UrlencodedFieldDescriptor = BodyFieldDescriptor &
  (
    | {
        readonly decoder: "style";
        readonly helper: Extract<ParameterHelper, `query-${string}`>;
        readonly shape: ParameterShape;
      }
    | { readonly decoder: "json"; readonly json?: JsonValueDecoder }
    | { readonly decoder: "text"; readonly shape: ParameterShape }
  );

export type MultipartContentTypeDescriptor =
  | { readonly kind: "none" }
  | { readonly kind: "fixed"; readonly value: string }
  | {
      readonly kind: "selected";
      readonly admitted: readonly string[];
    }
  // A part whose schema admits both a value with a text form and an object or array, which its sender writes as JSON under `json` for an object or array and as text under `text` for anything else.
  | { readonly kind: "by-value"; readonly text: string; readonly json: string };

// A part whose body is a single value, decoded by its payload kind.
export type MultipartValueDescriptor = {
  readonly payload: "json" | "text" | "binary";
  readonly payloads?: readonly ("json" | "text" | "binary")[];
  // The scalar a text payload of this part holds, where its schema admits no string or only a closed set of strings.
  readonly scalar?: ScalarPartKind;
  // The string literals of a `|string` scalar that keep their string reading.
  readonly literals?: readonly string[];
  // How a JSON payload of this part converts where an int64 reaches it; a text payload reads its int64 by `scalar` instead.
  readonly json?: JsonValueDecoder;
  readonly contentType: MultipartContentTypeDescriptor;
};

// An OpenAPI 3.2 part whose body is a multipart body of its own (§4.15.2), decoded by its nested parts at the boundary its own Content-Type carries.
export type MultipartNestedDescriptor = {
  readonly payload: "multipart";
  readonly contentType: { readonly kind: "fixed"; readonly value: string };
  readonly nested: PositionalPartsDescriptor | readonly MultipartFieldDescriptor[];
};

export type MultipartFieldDescriptor = BodyFieldDescriptor & {
  readonly repeated: boolean;
  readonly filename: boolean;
} & (MultipartValueDescriptor | MultipartNestedDescriptor);

// How an OpenAPI 3.2 part of a body ordered by position is named: not at all outside `multipart/form-data`, and by its one-member object's key in array-modelled form data (§4.14.5.3), a key the slot fixes or one the sender chooses.
export type PositionalPartNaming =
  | { readonly kind: "unnamed" }
  | { readonly kind: "named"; readonly name: string }
  | { readonly kind: "caller" };

export type PositionalPartDescriptor = {
  readonly naming: PositionalPartNaming;
  // Whether a named or caller-named part may carry a filename, as a binary multipart field may.
  readonly filename?: boolean;
} & (MultipartValueDescriptor | MultipartNestedDescriptor);

// Part `i` decodes under `prefix[i]` and every later part under `rest`, unless the tuple is closed, when a part past the prefix is refused, as are fewer than `required` parts.
export type PositionalPartsDescriptor = {
  readonly prefix: readonly PositionalPartDescriptor[];
  readonly required: number;
} & (
  | { readonly rest: PositionalPartDescriptor; readonly closed: false }
  | { readonly rest: null; readonly closed: true }
);

// The one part every part of an OpenAPI 3.2 multipart body streamed by `itemSchema` decodes under, as the rest part of a body ordered by position does, with the part headers its Encoding Object declares, which an item then carries.
export type MultipartStreamPartDescriptor = PositionalPartDescriptor & {
  readonly headers?: readonly { readonly name: string; readonly required: boolean }[];
};

export type RequestBodyMediaDescriptor = {
  readonly media: string;
  readonly kind: RequestBodyMediaKind;
  readonly sourcePointer: SourcePointer;
  readonly fields?: readonly (UrlencodedFieldDescriptor | MultipartFieldDescriptor)[];
  readonly parts?: PositionalPartsDescriptor;
  // A streamed body's part, and the bytes one part body may hold.
  readonly part?: MultipartStreamPartDescriptor;
  readonly limit?: number;
  // How a JSON body, or each item of a JSON Lines or JSON text sequence body, converts where an int64 reaches it.
  readonly json?: JsonValueDecoder;
};

export type RequestBodyDescriptor = {
  readonly required: boolean;
  readonly discriminated: boolean;
  readonly sourcePointer: SourcePointer;
  readonly media: readonly RequestBodyMediaDescriptor[];
};

type RequiredRequestBodyDescriptor = RequestBodyDescriptor & { readonly required: true };
type OptionalRequestBodyDescriptor = RequestBodyDescriptor & { readonly required: false };

type SelectedRequestBodyMedia = {
  readonly descriptor: RequestBodyMediaDescriptor;
  readonly actual: ParsedMediaType;
};

type MultipartPart = {
  readonly name: string;
  readonly filename: string | undefined;
  readonly contentType: string | undefined;
  readonly body: Uint8Array;
};

// A malformed byte decodes as U+FFFD, as it does in the client runtime and in Fetch's `text()` and `json()`.
const BODY_UTF8_DECODER = new TextDecoder();
const BODY_TOKEN_PATTERN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/u;

export function projectRequestBody<T>(
  request: Request,
  descriptor: RequiredRequestBodyDescriptor,
): Promise<T>;
export function projectRequestBody<T>(
  request: Request,
  descriptor: OptionalRequestBodyDescriptor,
): Promise<T | undefined>;
export async function projectRequestBody(
  request: Request,
  descriptor: RequestBodyDescriptor,
): Promise<unknown> {
  // msw 3 hands a request sent without a body to the resolver as a present, zero-byte stream where msw 2 handed `fetch` without a body a `null` one, and keeps any Content-Type the request named.
  // A request with no body and one with an empty body therefore look the same, so a zero-byte body is read as the bodiless request msw 2 reported as absent.
  // It counts as absent when nothing names its media type, when the named media type is not one the operation declares, or when the selected media cannot represent an empty value.
  // msw 2 checked for a missing body before it read the Content-Type, so an absent required body reports `body-missing` rather than a content-type mismatch.
  const content = await requestBodyContent(request);
  const contentType = request.headers.get("content-type");
  if (content === "none") {
    return absentRequestBody(descriptor);
  }

  let selected: SelectedRequestBodyMedia;
  try {
    selected = selectRequestBodyMedia(contentType, descriptor.media);
  } catch (cause) {
    if (content === "empty") {
      return absentRequestBody(descriptor);
    }
    throw bodyError("content-type-mismatch", descriptor.sourcePointer, null, cause);
  }
  if (content === "empty" && !EMPTY_BODY_REPRESENTABLE[selected.descriptor.kind]) {
    return absentRequestBody(descriptor);
  }

  try {
    const body = await decodeRequestBody(request, selected);
    return descriptor.discriminated
      ? { contentType: selectedBodyDiscriminant(selected), body }
      : body;
  } catch (cause) {
    throw bodyError(
      isMultipartKind(selected.descriptor.kind) ? "multipart-decode" : "body-decode",
      selected.descriptor.sourcePointer,
      ["body"],
      cause,
    );
  }
}

// Whether zero bytes decode to a value of the media: `""`, an empty byte array, an empty form.
// JSON has no empty value and an empty multipart body has no closing delimiter to parse.
// Zero bytes of a sequential media are a sequence of no items.
const EMPTY_BODY_REPRESENTABLE = {
  json: false,
  text: true,
  binary: true,
  urlencoded: true,
  multipart: false,
  "multipart-positional": false,
  "multipart-stream": false,
  "json-lines": true,
  "json-seq": true,
} as const satisfies Record<RequestBodyMediaKind, boolean>;

function isMultipartKind(kind: RequestBodyMediaKind): boolean {
  return kind === "multipart" || kind === "multipart-positional" || kind === "multipart-stream";
}

function absentRequestBody(descriptor: RequestBodyDescriptor): undefined {
  if (!descriptor.required) {
    return undefined;
  }
  throw bodyError("body-missing", descriptor.sourcePointer, null, new TypeError("body is absent"));
}

/**
 * Whether the request carries no body, an empty one, or at least one byte.
 * The answer comes from the first non-empty chunk of a clone, so the original stays unread and the rest of the body is never buffered.
 * A consumed or locked body cannot be cloned and an unreadable one cannot be measured.
 * All three count as bytes, and decoding the original then reports the failure.
 */
async function requestBodyContent(request: Request): Promise<"none" | "empty" | "bytes"> {
  let stream: ReadableStream<Uint8Array> | null;
  try {
    stream = request.clone().body;
  } catch {
    return "bytes";
  }
  if (stream === null) {
    return "none";
  }
  const reader = stream.getReader();
  let content: "empty" | "bytes";
  try {
    content = await firstChunkContent(reader);
  } catch {
    // An errored stream rejects `cancel` too, and there is nothing left to release.
    return "bytes";
  }
  // Drops the clone's queue so the rest of the body is not buffered twice.
  // Not awaited, because a cancelled clone settles only once the original is cancelled too, which reading it never does.
  void reader.cancel();
  return content;
}

async function firstChunkContent(
  reader: ReadableStreamDefaultReader<Uint8Array>,
): Promise<"empty" | "bytes"> {
  for (;;) {
    const chunk = await reader.read();
    if (chunk.done) {
      return "empty";
    }
    if (chunk.value.byteLength > 0) {
      return "bytes";
    }
  }
}

function bodyError(
  code: "content-type-mismatch" | "body-decode" | "multipart-decode" | "body-missing",
  sourcePointer: SourcePointer,
  applicationPath: ApplicationPath | null,
  cause: unknown,
): OastsHandlerError {
  return new OastsHandlerError({ code, sourcePointer, applicationPath, cause });
}

function selectRequestBodyMedia(
  contentType: string | null,
  media: readonly RequestBodyMediaDescriptor[],
): SelectedRequestBodyMedia {
  if (contentType === null) {
    throw new TypeError("request body has no Content-Type header");
  }
  const actual = parseMediaType(contentType);
  if (actual === null || actual.type === "*" || actual.subtype === "*") {
    throw new TypeError("request Content-Type is not a concrete media type");
  }
  let selected: RequestBodyMediaDescriptor | undefined;
  let selectedScore = -1;
  for (const candidate of media) {
    const declared = parseMediaType(candidate.media);
    if (declared === null) {
      continue;
    }
    const score = requestMediaScore(declared, actual, isMultipartKind(candidate.kind));
    if (score > selectedScore) {
      selected = candidate;
      selectedScore = score;
    }
  }
  if (selected === undefined) {
    throw new TypeError("request Content-Type matches no declared media type");
  }
  return { descriptor: selected, actual };
}

// RFC 9110 §12.5.1 specificity, as the client ranks a response Content-Type against its declared keys: a concrete key applies when every parameter it declares is received with the same value, whatever else is received, and outranks a range of its type, which outranks `*/*`; among concrete keys more declared parameters rank higher, and the first declared wins a tie. Parameter names and a `charset` value arrive lowercased from the parser, so the pairs compare directly.
function requestMediaScore(
  declared: ParsedMediaType,
  actual: ParsedMediaType,
  multipart: boolean,
): number {
  if (declared.type === "*" && declared.subtype === "*" && declared.parameters.length === 0) {
    return 0;
  }
  if (
    declared.type === actual.type &&
    declared.subtype === "*" &&
    declared.parameters.length === 0
  ) {
    return 1;
  }
  if (declared.type !== actual.type || declared.subtype !== actual.subtype) {
    return -1;
  }
  // The sender chooses a multipart boundary, so a declared one takes no part in matching.
  const parameters = multipart
    ? declared.parameters.filter(([name]) => name !== "boundary")
    : declared.parameters;
  for (const [name, value] of parameters) {
    const received = actual.parameters.find(([candidate]) => candidate === name);
    if (received === undefined || received[1] !== value) {
      return -1;
    }
  }
  return 2 + parameters.length;
}

function selectedBodyDiscriminant(selected: SelectedRequestBodyMedia): string {
  const declared = parseMediaType(selected.descriptor.media);
  if (declared !== null && declared.type !== "*" && declared.subtype !== "*") {
    return selected.descriptor.media;
  }
  return serializeBodyMediaType(selected.actual);
}

async function decodeRequestBody(
  request: Request,
  selected: SelectedRequestBodyMedia,
): Promise<unknown> {
  if (selected.descriptor.kind === "binary") {
    return new Uint8Array(await request.arrayBuffer());
  }
  if (selected.descriptor.kind === "json-lines" || selected.descriptor.kind === "json-seq") {
    return decodeSequenceBody(
      request.body,
      selected.descriptor.kind,
      selected.descriptor.sourcePointer,
      null,
      selected.descriptor.json,
    );
  }
  if (selected.descriptor.kind === "multipart-stream") {
    return decodeMultipartStreamBody(
      request.body,
      multipartBoundary(selected.actual),
      multipartStreamPlan(selected.descriptor),
      selected.descriptor.sourcePointer,
    );
  }
  const bytes = new Uint8Array(await request.arrayBuffer());
  if (selected.descriptor.kind === "multipart") {
    return decodeMultipartBody(bytes, selected.actual, multipartFields(selected.descriptor));
  }
  if (selected.descriptor.kind === "multipart-positional") {
    return decodePositionalBody(bytes, selected.actual, positionalParts(selected.descriptor));
  }
  const text = BODY_UTF8_DECODER.decode(bytes);
  if (selected.descriptor.kind === "json") {
    return decodedJson(text, selected.descriptor.json);
  }
  if (selected.descriptor.kind === "urlencoded") {
    return decodeUrlencodedBody(text, urlencodedFields(selected.descriptor));
  }
  return text;
}

/**
 * Decodes a JSON Lines or RFC 7464 JSON text sequence request body into its JSON-decoded items, read lazily as the resolver iterates.
 *
 * The items are read after the handler has handed the resolver its input, so a failure surfaces from the iteration itself: a read or framing failure, an `onSkip` that throws and a JSON Lines line that is not JSON reject it with an `OastsHandlerError` of code `body-decode`.
 * A JSON text sequence record that does not parse is skipped, as RFC 7464 sections 2.1 and 2.3 recommend, and handed to `onSkip` with the parse error; `null` skips it unreported.
 * Where an int64 reaches the items, each parsed item converts through `decoder`, and an item that does not convert rejects the iteration as a JSON Lines line that is not JSON does, in either framing.
 * A body that is `null` is a sequence of no items.
 */
export function decodeSequenceBody(
  body: ReadableStream<Uint8Array> | null,
  framing: "json-lines" | "json-seq",
  sourcePointer: SourcePointer,
  onSkip: ((record: string, cause: unknown) => void) | null = null,
  decoder?: JsonValueDecoder,
): AsyncIterable<unknown> {
  return cancelBodyOnReturn((state) =>
    sequenceBodyItems(body, framing, sourcePointer, onSkip, decoder, state),
  );
}

// Distinct from every value `JSON.parse` returns, so a skipped record cannot be mistaken for an item.
const SKIPPED_BODY_RECORD = Symbol("skipped record");

// RFC 7464 sections 2.1 and 2.3: a JSON text sequence parser continues past a record that does not parse, and can report it; JSON Lines has no such rule.
// Only the parse is skipped past: a record that parses but does not convert is no parse failure, so it rejects in both framings.
function parsedBodyRecord(
  record: string,
  framing: "json-lines" | "json-seq",
  onSkip: ((record: string, cause: unknown) => void) | null,
  decoder: JsonValueDecoder | undefined,
): unknown {
  if (framing === "json-lines") {
    return decodedJson(record, decoder);
  }
  let plain: unknown;
  try {
    plain = JSON.parse(record);
  } catch (cause) {
    onSkip?.(record, cause);
    return SKIPPED_BODY_RECORD;
  }
  return convertedJson(plain, record, decoder);
}

async function* sequenceBodyItems(
  body: ReadableStream<Uint8Array> | null,
  framing: "json-lines" | "json-seq",
  sourcePointer: SourcePointer,
  onSkip: ((record: string, cause: unknown) => void) | null,
  decoder: JsonValueDecoder | undefined,
  state: BodyReturnState,
): AsyncGenerator {
  if (body === null) {
    return;
  }
  const framer = framing === "json-lines" ? jsonLinesBodyFramer() : jsonSeqBodyFramer();
  let reader: ReadableStreamDefaultReader<Uint8Array>;
  try {
    reader = body.getReader();
  } catch (cause) {
    throw bodyError("body-decode", sourcePointer, ["body"], cause);
  }
  state.reader = reader;
  try {
    for (;;) {
      let records: readonly string[];
      let done: boolean;
      try {
        const step = await reader.read();
        // `return()` or `throw()` cancels the reader to settle this read, so an end it reports cannot be told from the body's own and never flushes a final record, even one the body really completed by ending there; a chunk that arrived first is still decoded.
        if (state.stopped && step.done) {
          return;
        }
        done = step.done;
        records = step.done ? framer.finish() : framer.push(step.value);
      } catch (cause) {
        throw bodyError("body-decode", sourcePointer, ["body"], cause);
      }
      // Decoded one record at a time, so every item before a malformed line still reaches the resolver.
      for (const record of records) {
        let item: unknown;
        try {
          item = parsedBodyRecord(record, framing, onSkip, decoder);
        } catch (cause) {
          throw bodyError("body-decode", sourcePointer, ["body"], cause);
        }
        if (item === SKIPPED_BODY_RECORD) {
          continue;
        }
        yield item;
      }
      if (done) {
        return;
      }
    }
  } finally {
    // Reached from a normal end, a failure and a resolver's `break` alike; a failed body rejects the cancel too.
    // Not awaited: MSW hands the handler one branch of a teed body, whose cancel settles only once the other branch is cancelled too, so awaiting it would never end the iteration or deliver its failure.
    void reader.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
  }
}

const IGNORE_BODY_CANCEL_FAILURE = (): void => {};

// What a body decoder's generator shares with the iterator wrapping it: the reader once the generator has taken it, and whether `return()` or `throw()` has asked it to stop.
type BodyReturnState = {
  reader: ReadableStreamDefaultReader<Uint8Array> | null;
  stopped: boolean;
};

// A generator queues `return()` and `throw()` behind a pending `next()`, so a resolver that stops iterating while a read waits on a stalled body would wait for more bytes; marking the generator `stopped` and cancelling the reader first settles that read, the generator ends there without judging the end that read reports, and the queued call then completes.
// That end cannot be told from one the body reached in the same tick, so a final record only the end of the body completes is not delivered and a body cut short is not reported.
// A read that had already returned a chunk is still decoded, so the pending `next()` receives the first item the chunk completes, or rejects if the chunk does not decode, and the queued call lands at that `yield`.
// A `return()` or `throw()` before the first `next()` cancels nothing, because the generator has not taken its reader yet.
// Like the generator it stands in for, the wrapper is its own async iterable and, where the host has `Symbol.asyncDispose`, disposes by calling `return()` and resolving `undefined`.
function cancelBodyOnReturn(
  start: (state: BodyReturnState) => AsyncGenerator,
): AsyncIterator<unknown> & AsyncIterable<unknown> {
  const state: BodyReturnState = { reader: null, stopped: false };
  const generator = start(state);
  // The host's `Symbol.asyncDispose`, or `undefined` on a host without explicit resource management; read by name so the module compiles against a lib that does not declare it, and here rather than at module level so a bundle that never wraps a stream drops the lookup.
  const asyncDispose: unknown = Reflect.get(Symbol, "asyncDispose");
  const halt = (): void => {
    state.stopped = true;
    if (state.reader !== null) {
      void state.reader.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
    }
  };
  const stop = (value?: unknown): Promise<IteratorResult<unknown>> => {
    halt();
    return generator.return(value);
  };
  const iterator: AsyncIterator<unknown> & AsyncIterable<unknown> = {
    next: () => generator.next(),
    return: stop,
    throw: (error?: unknown): Promise<IteratorResult<unknown>> => {
      halt();
      return generator.throw(error);
    },
    [Symbol.asyncIterator]: () => iterator,
  };
  if (typeof asyncDispose === "symbol") {
    Object.defineProperty(iterator, asyncDispose, {
      value: async (): Promise<void> => {
        await stop();
      },
      writable: true,
      configurable: true,
    });
  }
  return iterator;
}

// The framers below are this module's own copies of the client runtime's, because the MSW artifact imports nothing from it.
// One set of frozen vectors drives both copies, which is what keeps them reading the same bytes as the same records.
// Both substitute U+FFFD for bytes that are not UTF-8, as each module's buffered body path does.
type SequenceBodyFramer = {
  push(chunk: Uint8Array): readonly string[];
  finish(): readonly string[];
};

const SEQUENCE_BODY_LINE_FEED = "\n";
const SEQUENCE_BODY_RECORD_SEPARATOR = "\u001e";
// RFC 8259 section 2: JSON whitespace is space, tab, LF and CR, and nothing else.
const SEQUENCE_BODY_BLANK = /^[ \t\n\r]*$/u;
// RFC 7464 section 2.4: a top-level number, `true`, `false` or `null` is not self-delimited, so one that no whitespace follows may have been cut short.
// This matches such a record: a number's characters, or a non-empty prefix of one of the three literals, with nothing after it.
const SEQUENCE_BODY_POSSIBLY_TRUNCATED =
  /^[ \t\n\r]*(?:-|-?[0-9][0-9.eE+-]*|t(?:r(?:ue?)?)?|f(?:a(?:l(?:se?)?)?)?|n(?:u(?:ll?)?)?)$/u;

// One decoder per body, so a multi-byte character may straddle a chunk boundary.
// Like the buffered body path's, it decodes a malformed byte as U+FFFD rather than failing.
function sequenceBodyDecoder(): TextDecoder {
  return new TextDecoder();
}

// A line that is empty or only JSON whitespace carries no item; a CR before the LF is left to JSON.parse as whitespace.
function keepBodyJsonLine(records: string[], line: string): void {
  if (!SEQUENCE_BODY_BLANK.test(line)) {
    records.push(line);
  }
}

function jsonLinesBodyFramer(): SequenceBodyFramer {
  const decoder = sequenceBodyDecoder();
  let pending = "";
  return {
    push(chunk) {
      const records: string[] = [];
      // Only the newly decoded text is searched, so a long line arriving in many chunks costs time linear in its length.
      const text = decoder.decode(chunk, { stream: true });
      let start = 0;
      let end = text.indexOf(SEQUENCE_BODY_LINE_FEED);
      while (end >= 0) {
        keepBodyJsonLine(records, pending + text.slice(start, end));
        pending = "";
        start = end + 1;
        end = text.indexOf(SEQUENCE_BODY_LINE_FEED, start);
      }
      pending += text.slice(start);
      return records;
    },
    finish() {
      const records: string[] = [];
      keepBodyJsonLine(records, pending + decoder.decode());
      pending = "";
      return records;
    },
  };
}

function jsonSeqBodyFramer(): SequenceBodyFramer {
  const decoder = sequenceBodyDecoder();
  let started = false;
  let record = "";
  const complete = (records: string[]): void => {
    // Section 2.1 skips consecutive RS, and section 2.4 drops a top-level number, `true`, `false` or `null` that no whitespace follows, since it may have been truncated.
    if (record !== "" && !SEQUENCE_BODY_POSSIBLY_TRUNCATED.test(record)) {
      records.push(record.endsWith(SEQUENCE_BODY_LINE_FEED) ? record.slice(0, -1) : record);
    }
    record = "";
  };
  const consume = (records: string[], text: string): void => {
    let start = 0;
    if (!started) {
      const first = text.indexOf(SEQUENCE_BODY_RECORD_SEPARATOR);
      if (!SEQUENCE_BODY_BLANK.test(first < 0 ? text : text.slice(0, first))) {
        throw new SyntaxError(
          "JSON text sequence carries content before its first record separator",
        );
      }
      if (first < 0) {
        return;
      }
      started = true;
      start = first + 1;
    }
    let end = text.indexOf(SEQUENCE_BODY_RECORD_SEPARATOR, start);
    while (end >= 0) {
      record += text.slice(start, end);
      complete(records);
      start = end + 1;
      end = text.indexOf(SEQUENCE_BODY_RECORD_SEPARATOR, start);
    }
    record += text.slice(start);
  };
  return {
    push(chunk) {
      const records: string[] = [];
      consume(records, decoder.decode(chunk, { stream: true }));
      return records;
    },
    finish() {
      const records: string[] = [];
      consume(records, decoder.decode());
      complete(records);
      return records;
    },
  };
}

function multipartStreamPlan(descriptor: RequestBodyMediaDescriptor): MultipartStreamBodyPlan {
  if (descriptor.part === undefined || descriptor.limit === undefined) {
    throw new TypeError("multipart stream descriptor has no part");
  }
  return { part: descriptor.part, limit: descriptor.limit };
}

/** How every part of a streamed multipart body decodes, and the bytes one part body may hold. */
export type MultipartStreamBodyPlan = {
  readonly part: MultipartStreamPartDescriptor;
  readonly limit: number;
};

/**
 * Decodes an OpenAPI 3.2 multipart request body streamed by `itemSchema` (§4.14.3.1.1) into its items, one per part, each decoded under `plan.part` as the rest part of a body ordered by position is, read lazily as the resolver iterates.
 *
 * A part whose Encoding Object declares headers is the item `{ body, headers }`, whose `headers` carries those names only, as the raw strings received, and a part missing a required one fails the stream.
 * The items are read after the handler has handed the resolver its input, so a failure surfaces from the iteration itself, after the parts before it: a read, framing or part failure, a part header block over 16384 bytes and a part body over `plan.limit` bytes reject it with an `OastsHandlerError` of code `multipart-decode` at `["body", n]`, where `n` is the index of the part that failed or could not complete.
 * The epilogue after the close delimiter is never read, a resolver's `break` cancels the body, and the iterable is single-consumer.
 */
export function decodeMultipartStreamBody(
  body: ReadableStream<Uint8Array> | null,
  boundary: string,
  plan: MultipartStreamBodyPlan,
  sourcePointer: SourcePointer,
): AsyncIterable<unknown> {
  if (body === null) {
    throw new TypeError("multipart stream body is absent");
  }
  let consumed = false;
  return {
    [Symbol.asyncIterator](): AsyncIterator<unknown> {
      if (consumed) {
        throw new TypeError("a streamed multipart request body can only be consumed once");
      }
      consumed = true;
      return cancelBodyOnReturn((state) =>
        multipartStreamBodyItems(body, boundary, plan, sourcePointer, state),
      );
    },
  };
}

async function* multipartStreamBodyItems(
  body: ReadableStream<Uint8Array>,
  boundary: string,
  plan: MultipartStreamBodyPlan,
  sourcePointer: SourcePointer,
  state: BodyReturnState,
): AsyncGenerator {
  const framer = createMultipartBodyFramer(boundary, plan.limit);
  let index = 0;
  const failure = (cause: unknown): OastsHandlerError =>
    bodyError("multipart-decode", sourcePointer, ["body", index], cause);
  let reader: ReadableStreamDefaultReader<Uint8Array>;
  try {
    reader = body.getReader();
  } catch (cause) {
    throw failure(cause);
  }
  state.reader = reader;
  try {
    for (;;) {
      let encapsulations: readonly Uint8Array[];
      try {
        const step = await reader.read();
        // `return()` or `throw()` cancels the reader to settle this read, so an end it reports cannot be told from the body's own and is never judged as a part cut short, even when the body really ended there; a chunk that arrived first is still decoded.
        if (state.stopped && step.done) {
          return;
        }
        encapsulations = step.done ? framer.finish() : framer.push(step.value);
      } catch (cause) {
        throw failure(cause);
      }
      // Decoded one part at a time, so every part before a malformed one still reaches the resolver.
      for (const encapsulation of encapsulations) {
        let item: unknown;
        try {
          item = streamedBodyPart(plan.part, encapsulation, index);
        } catch (cause) {
          throw failure(cause);
        }
        index += 1;
        yield item;
      }
      // The epilogue after the close delimiter is never read, and a pending framing error is raised without waiting for another chunk.
      // A finished stream never gets here: `finish` either finds the stream closed, which returned above, or throws.
      if (framer.closed) {
        return;
      }
      if (framer.failed) {
        try {
          framer.finish();
        } catch (cause) {
          throw failure(cause);
        }
      }
    }
  } finally {
    // Reached from a normal end, a failure and a resolver's `break` alike; a failed body rejects the cancel too.
    // Not awaited: MSW hands the handler one branch of a teed body, whose cancel settles only once the other branch is cancelled too, so awaiting it would never end the stream or deliver its failure.
    void reader.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
  }
}

// The item one encapsulation decodes to: its value, the one-member object for a part of `multipart/form-data`, and for any other part a `{ body, headers }` wrapper where its Encoding Object declares headers.
function streamedBodyPart(
  part: MultipartStreamPartDescriptor,
  encapsulation: Uint8Array,
  index: number,
): unknown {
  const { headers, body } = multipartStreamPartHeaders(encapsulation);
  const value = positionalPartValue(part, index, headers, body);
  if (part.naming.kind !== "unnamed" || part.headers === undefined) {
    return value;
  }
  const received: Record<string, unknown> = {};
  for (const header of part.headers) {
    const field = headers.get(header.name.toLowerCase());
    if (field !== undefined) {
      define(received, header.name, field);
    } else if (header.required) {
      throw new TypeError(
        `multipart part ${index} has no ${header.name} header, which its Encoding Object requires`,
      );
    }
  }
  return { body: value, headers: received };
}

// The framer and the part-header reader below are this module's own copies of the client runtime's streaming multipart decoder, because the MSW artifact imports nothing from it.
// One set of frozen vectors drives both copies, so they frame the same bytes into the same parts and read the same header fields, whatever the chunking.
// They follow the client's buffered splitter, which takes a preamble, an epilogue, transport padding and bare LF line breaks, as this module's buffered splitter `splitMultipartBody` does, and its buffered part-header reader, like the one below, ends a header line at an LF.

const STREAM_CARRIAGE_RETURN = 0x0d;
const STREAM_LINE_FEED = 0x0a;
const STREAM_HYPHEN = 0x2d;
const STREAM_SPACE = 0x20;
const STREAM_HORIZONTAL_TAB = 0x09;
const STREAM_HEADER_DECODER = new TextDecoder();
// Bytes before the empty line that ends a part's header fields, that line excluded.
const MULTIPART_STREAM_HEADER_LIMIT = 16384;
// One more byte than the bound decides it: the empty line itself is never counted, so a header block of exactly the bound is told apart from a longer one once a CR LF could follow it.
const MULTIPART_STREAM_HEADER_SCAN = MULTIPART_STREAM_HEADER_LIMIT + 2;
// The line break before a delimiter belongs to it, so a bound counts these bytes only once the delimiter after them is seen.
const MULTIPART_STREAM_TRAILING_BREAK = 2;

/**
 * The framing half of the streaming multipart decoder, split from the part decoding so the shared vectors drive it on its own.
 * A framing error or an exceeded bound found in a chunk is held back until the encapsulations the chunk completed before it are returned: the next `push` or `finish` throws it, and `failed` says it is pending.
 */
export type MultipartBodyFramer = {
  /** Frames one upstream chunk and returns the encapsulations it completed, in order. */
  push(chunk: Uint8Array): readonly Uint8Array[];
  /** Ends the stream, and throws when the close delimiter was never seen. */
  finish(): readonly Uint8Array[];
  /** True once the close delimiter has been read; every later byte is epilogue and is not examined. */
  readonly closed: boolean;
  /** True once a framing error or an exceeded bound is pending. */
  readonly failed: boolean;
};

// Drops the line break that belongs to the delimiter rather than to the part body: at most one LF, then at most one CR.
function withoutStreamBreak(bytes: Uint8Array, start: number, end: number): Uint8Array {
  let stop = end;
  if (stop > start && bytes[stop - 1] === STREAM_LINE_FEED) {
    stop -= 1;
  }
  if (stop > start && bytes[stop - 1] === STREAM_CARRIAGE_RETURN) {
    stop -= 1;
  }
  return bytes.subarray(start, stop);
}

// Where a part's header block ends, scanned once over the first bytes of an encapsulation: lines end at LF, and an empty line is LF or CR LF alone.
type StreamHeaderScan = {
  scanned: number;
  lineStart: number;
  // The bytes of the current line so far, and whether they are a lone CR, which an LF would still turn into the empty line.
  lineLength: number;
  lineIsCr: boolean;
  // The index the body starts at, past the empty line, and the length of the header block before it; -1 until the empty line is seen.
  bodyStart: number;
  headerBytes: number;
};

function streamHeaderScan(): StreamHeaderScan {
  return {
    scanned: 0,
    lineStart: 0,
    lineLength: 0,
    lineIsCr: false,
    bodyStart: -1,
    headerBytes: -1,
  };
}

function scanStreamHeaders(scan: StreamHeaderScan, head: Uint8Array, end: number): void {
  while (scan.bodyStart < 0 && scan.scanned < end) {
    const found = head.subarray(scan.scanned, end).indexOf(STREAM_LINE_FEED);
    // The bytes up to the next LF, or to `end` without one, continue the current line.
    const run = found < 0 ? end - scan.scanned : found;
    if (run > 0) {
      scan.lineIsCr =
        scan.lineLength === 0 && run === 1 && head[scan.scanned] === STREAM_CARRIAGE_RETURN;
      scan.lineLength += run;
      scan.scanned += run;
    }
    if (found < 0) {
      return;
    }
    scan.scanned += 1;
    if (scan.lineLength === 0 || scan.lineIsCr) {
      scan.headerBytes = scan.lineStart;
      scan.bodyStart = scan.scanned;
      return;
    }
    scan.lineStart = scan.scanned;
    scan.lineLength = 0;
    scan.lineIsCr = false;
  }
}

// The header bytes a scan has certainly seen: a current line that is still empty or a lone CR may yet be the empty line, so it does not count.
function scannedStreamHeaderBytes(scan: StreamHeaderScan): number {
  if (scan.bodyStart >= 0) {
    return scan.headerBytes;
  }
  return scan.lineLength === 0 || scan.lineIsCr ? scan.lineStart : scan.scanned;
}

// The smallest buffer a framer allocates, so small chunks are not each given a buffer of their own.
const MULTIPART_STREAM_MIN_BUFFER = 1024;

/** A framer for one multipart body under `boundary`, failing a part whose header block passes 16384 bytes or whose body passes `limit` bytes. */
export function createMultipartBodyFramer(boundary: string, limit: number): MultipartBodyFramer {
  const marker = new TextEncoder().encode(`--${boundary}`);
  // `preamble` and `part` search for the next delimiter, `delimiter` reads what follows one.
  let phase: "preamble" | "part" | "delimiter" | "closed" = "preamble";
  // Every byte still needed, in one buffer each chunk is copied into once; `length` bytes of it are in use.
  let buffer = new Uint8Array(0);
  let length = 0;
  // Where the current segment starts in `buffer`, and whether that byte starts a line: the current encapsulation's first byte, or in the preamble the first byte that may still start a delimiter.
  let segment = 0;
  let segmentAtLineStart = true;
  // No delimiter starts before `decided`, each byte there having been checked with a whole delimiter's worth of bytes after it, and no dash lies between `decided` and `searched`.
  let decided = 0;
  let searched = 0;
  // The next byte the delimiter phase reads; every byte before it has been framed.
  let cursor = 0;
  // After a delimiter's boundary: nothing read yet, one dash, or transport padding.
  let after: "start" | "dash" | "padding" = "start";
  let scan = streamHeaderScan();
  let index = 0;
  let failure: TypeError | null = null;

  // Makes room for `incoming` bytes; once they would not fit, or the bytes no longer needed are at least as many as the ones still needed, the needed bytes move to the front of a fresh buffer, so the buffer stays a small multiple of what is kept and each byte moves a bounded number of times.
  const reserve = (incoming: number): void => {
    const start = phase === "preamble" || phase === "part" ? segment : length;
    const kept = length - start;
    if (length + incoming <= buffer.length && (start === 0 || start < kept)) {
      return;
    }
    const next = new Uint8Array(Math.max(MULTIPART_STREAM_MIN_BUFFER, incoming + 2 * kept));
    next.set(buffer.subarray(start, length));
    buffer = next;
    length -= start;
    segment -= start;
    decided -= start;
    searched -= start;
    cursor -= start;
  };

  const startPart = (): void => {
    phase = "part";
    // The byte after the LF that ends a delimiter line starts a line, so a delimiter right there is found, as the client's buffered splitter finds it.
    segment = cursor;
    segmentAtLineStart = true;
    decided = cursor;
    searched = cursor;
    scan = streamHeaderScan();
  };

  const headerBound = (): TypeError =>
    new TypeError(`multipart part ${index} headers exceed ${MULTIPART_STREAM_HEADER_LIMIT} bytes`);
  const bodyBound = (): TypeError =>
    new TypeError(`multipart part ${index} exceeds ${limit} bytes`);

  // The bounds over the bytes certainly in the current encapsulation; `certain` leaves out the bytes the delimiter could still claim.
  const checkBounds = (certain: number): TypeError | null => {
    scanStreamHeaders(
      scan,
      buffer.subarray(segment, length),
      Math.min(certain, MULTIPART_STREAM_HEADER_SCAN),
    );
    if (scannedStreamHeaderBytes(scan) > MULTIPART_STREAM_HEADER_LIMIT) {
      return headerBound();
    }
    return scan.bodyStart >= 0 && certain - scan.bodyStart > limit ? bodyBound() : null;
  };

  // The encapsulation ending at `end`, copied out of the buffer without the line break that belongs to its delimiter, judged by the bounds once its every byte is known.
  const complete = (end: number): Uint8Array | TypeError => {
    const encapsulation = withoutStreamBreak(buffer, segment, end).slice();
    const final = streamHeaderScan();
    scanStreamHeaders(
      final,
      encapsulation,
      Math.min(encapsulation.length, MULTIPART_STREAM_HEADER_SCAN),
    );
    // No line of a completed encapsulation can still become the empty line, so without one every byte the scan saw is a header byte.
    if ((final.bodyStart < 0 ? final.scanned : final.headerBytes) > MULTIPART_STREAM_HEADER_LIMIT) {
      return headerBound();
    }
    return final.bodyStart >= 0 && encapsulation.length - final.bodyStart > limit
      ? bodyBound()
      : encapsulation;
  };

  const atLineStart = (start: number): boolean =>
    start === segment ? segmentAtLineStart : buffer[start - 1] === STREAM_LINE_FEED;

  // Where the first delimiter at a line start in the current segment begins, or -1; only the bytes from `searched` on are examined, so no byte is searched twice, and only a dash can start one.
  const findDelimiter = (): number => {
    const data = buffer.subarray(0, length);
    for (
      let start = data.indexOf(STREAM_HYPHEN, searched);
      start >= 0;
      start = data.indexOf(STREAM_HYPHEN, start + 1)
    ) {
      if (start + marker.length > length) {
        searched = start;
        return -1;
      }
      if (atLineStart(start) && bodyBytesMatchAt(data, marker, start)) {
        return start;
      }
    }
    searched = length;
    return -1;
  };

  // Frames the buffered bytes from `cursor` on, pushing every completed encapsulation; returns the error that stops it, if any.
  const consume = (completed: Uint8Array[]): TypeError | null => {
    while (cursor < length) {
      if (phase === "closed") {
        return null;
      }
      if (phase === "delimiter") {
        while (cursor < length && phase === "delimiter") {
          const byte = buffer[cursor];
          cursor += 1;
          if (after === "start" && byte === STREAM_HYPHEN) {
            after = "dash";
          } else if (after === "dash") {
            if (byte !== STREAM_HYPHEN) {
              return new TypeError("multipart boundary delimiter carries trailing data");
            }
            phase = "closed";
          } else if (byte === STREAM_LINE_FEED) {
            startPart();
          } else if (
            byte === STREAM_SPACE ||
            byte === STREAM_HORIZONTAL_TAB ||
            byte === STREAM_CARRIAGE_RETURN
          ) {
            after = "padding";
          } else {
            return new TypeError("multipart boundary delimiter carries trailing data");
          }
        }
        continue;
      }
      const found = findDelimiter();
      if (found < 0) {
        // Every byte that cannot start a delimiter is decided; the rest waits for the next chunk.
        decided = Math.max(decided, length - marker.length + 1);
        cursor = length;
        if (phase === "part") {
          return checkBounds(decided - segment - MULTIPART_STREAM_TRAILING_BREAK);
        }
        // The decided preamble is discarded.
        segmentAtLineStart = atLineStart(decided);
        segment = decided;
        return null;
      }
      if (phase === "part") {
        const encapsulation = complete(found);
        if (encapsulation instanceof TypeError) {
          return encapsulation;
        }
        completed.push(encapsulation);
        index += 1;
      }
      phase = "delimiter";
      after = "start";
      cursor = found + marker.length;
    }
    return null;
  };

  // Where a held-back tail that could still start a delimiter begins: the first line start from which the rest is a prefix of `--boundary`.
  const delimiterStart = (): number => {
    for (let start = decided; start < length; start += 1) {
      if (
        atLineStart(start) &&
        bodyBytesMatchAt(marker.subarray(0, length - start), buffer.subarray(start, length), 0)
      ) {
        return start;
      }
    }
    return length;
  };

  return {
    push(chunk) {
      if (failure !== null) {
        throw failure;
      }
      const completed: Uint8Array[] = [];
      reserve(chunk.length);
      buffer.set(chunk, length);
      length += chunk.length;
      failure = consume(completed);
      // What the chunk left behind is compacted now rather than on the next chunk, which may be long in coming.
      reserve(0);
      return completed;
    },
    finish() {
      if (failure !== null) {
        throw failure;
      }
      if (phase === "closed") {
        return [];
      }
      if (phase === "preamble") {
        throw new TypeError("multipart body has no boundary delimiter");
      }
      if (phase === "delimiter") {
        // A lone dash after the boundary is trailing data; nothing or padding alone ends inside the delimiter.
        throw new TypeError(
          after === "dash"
            ? "multipart boundary delimiter carries trailing data"
            : "multipart body ends inside a boundary delimiter",
        );
      }
      // No delimiter can follow: a held-back start of one at a line start, and the line break before it, are left out, the rest belongs to the part, and the part is judged by the bounds as if that delimiter had completed it before it is reported as cut short.
      const cut = complete(delimiterStart());
      throw cut instanceof TypeError
        ? cut
        : new TypeError("multipart body has no closing boundary delimiter");
    },
    get closed() {
      return phase === "closed";
    },
    get failed() {
      return failure !== null;
    },
  };
}

/**
 * Splits one streamed encapsulation into its header fields, by lowercased name, and its body, as the client's part-header reader does: a line ends at LF, values are trimmed, the first of two fields with one name is kept, and a line with no colon, an obs-fold continuation included, is malformed (RFC 9112 §5.2).
 * Exported beside the framer so the shared vectors drive it on its own.
 */
export function multipartStreamPartHeaders(encapsulation: Uint8Array): {
  readonly headers: ReadonlyMap<string, string>;
  readonly body: Uint8Array;
} {
  const headers = new Map<string, string>();
  let index = 0;
  for (;;) {
    const end = encapsulation.indexOf(STREAM_LINE_FEED, index);
    if (end < 0) {
      throw new TypeError("multipart part has no header terminator");
    }
    const line = withoutStreamBreak(encapsulation, index, end + 1);
    index = end + 1;
    if (line.length === 0) {
      return { headers, body: encapsulation.subarray(index) };
    }
    const text = STREAM_HEADER_DECODER.decode(line);
    const separator = text.indexOf(":");
    if (separator <= 0) {
      throw new TypeError("multipart part header field is malformed");
    }
    const name = text.slice(0, separator).trim().toLowerCase();
    if (!headers.has(name)) {
      headers.set(name, text.slice(separator + 1).trim());
    }
  }
}

function urlencodedFields(
  descriptor: RequestBodyMediaDescriptor,
): readonly UrlencodedFieldDescriptor[] {
  const fields = descriptor.fields ?? [];
  if (fields.some(isMultipartField)) {
    throw new TypeError("urlencoded descriptor contains a multipart field");
  }
  return fields.filter(isUrlencodedField);
}

function multipartFields(
  descriptor: RequestBodyMediaDescriptor,
): readonly MultipartFieldDescriptor[] {
  const fields = descriptor.fields ?? [];
  if (fields.some(isUrlencodedField)) {
    throw new TypeError("multipart descriptor contains a urlencoded field");
  }
  return fields.filter(isMultipartField);
}

function isMultipartField(
  field: UrlencodedFieldDescriptor | MultipartFieldDescriptor,
): field is MultipartFieldDescriptor {
  return "repeated" in field;
}

function isUrlencodedField(
  field: UrlencodedFieldDescriptor | MultipartFieldDescriptor,
): field is UrlencodedFieldDescriptor {
  return "decoder" in field;
}

function decodeUrlencodedBody(
  text: string,
  fields: readonly UrlencodedFieldDescriptor[],
): Readonly<Record<string, unknown>> {
  return decodeUrlencodedPairs(bodyQueryPairs(text), fields);
}

function decodeUrlencodedPairs(
  pairs: readonly QueryPair[],
  fields: readonly UrlencodedFieldDescriptor[],
): Readonly<Record<string, unknown>> {
  const claimed = new Set<number>();
  const decoded: Record<string, unknown> = {};
  const fieldNames = fields.map((field) => field.name);
  for (const field of fields) {
    const indexes = urlencodedClaimedIndexes(pairs, field, fieldNames);
    for (const index of indexes) {
      if (claimed.has(index)) {
        throw new TypeError(`form pair ${index} is claimed by more than one field`);
      }
      claimed.add(index);
    }
    const value = decodeUrlencodedField(pairs, field, fieldNames);
    if (value === MISSING) {
      if (field.required) {
        throw new TypeError(`required form field ${field.name} is absent`);
      }
    } else {
      define(decoded, field.name, value);
    }
  }
  if (claimed.size !== pairs.length) {
    throw new TypeError("form body carries an undeclared field");
  }
  return decoded;
}

function decodeUrlencodedField(
  pairs: readonly QueryPair[],
  field: UrlencodedFieldDescriptor,
  fieldNames: readonly string[],
): unknown {
  if (field.decoder === "json") {
    const raw = singleQueryValue(pairs, field.name, "query parameter");
    return raw === MISSING ? MISSING : decodedJson(decodeComponent(raw), field.json);
  }
  const descriptor: ParameterDescriptor = {
    location: "query",
    name: field.name,
    helper: field.decoder === "text" ? "query-form-explode" : field.helper,
    required: field.required,
    shape: field.shape,
    sourcePointer: field.sourcePointer,
    applicationPath: ["body", field.name],
    queryParameterNames: fieldNames,
  };
  return decodeQueryValue(pairs, descriptor);
}

function urlencodedClaimedIndexes(
  pairs: readonly QueryPair[],
  field: UrlencodedFieldDescriptor,
  fieldNames: readonly string[],
): readonly number[] {
  if (field.decoder === "json") {
    return matchingPairIndexes(pairs, (pair) => pair.name === field.name);
  }
  const helper = field.decoder === "text" ? "query-form-explode" : field.helper;
  if (helper === "query-deep-object" || helper === "query-deep-object-extended") {
    const prefix = `${field.name}[`;
    return matchingPairIndexes(
      pairs,
      (pair) =>
        pair.name === field.name || (pair.name.startsWith(prefix) && pair.name.endsWith("]")),
    );
  }
  if (helper !== "query-form-explode") {
    return matchingPairIndexes(pairs, (pair) => pair.name === field.name);
  }
  return matchingPairIndexes(pairs, (pair) =>
    formExplodePairBelongs(pair, field.name, field.shape, fieldNames),
  );
}

function formExplodePairBelongs(
  pair: QueryPair,
  fieldName: string,
  shape: ParameterShape,
  fieldNames: readonly string[],
): boolean {
  if (shape.kind === "nullable") {
    return formExplodePairBelongs(pair, fieldName, shape.value, fieldNames);
  }
  if (shape.kind === "union" || shape.kind === "intersection") {
    return shape.variants.some((variant) =>
      formExplodePairBelongs(pair, fieldName, variant, fieldNames),
    );
  }
  if (shape.kind !== "object") {
    return pair.name === fieldName;
  }
  return (
    Object.hasOwn(shape.properties, pair.name) ||
    (shape.additional !== false && !fieldNames.includes(pair.name))
  );
}

function matchingPairIndexes(
  pairs: readonly QueryPair[],
  matches: (pair: QueryPair) => boolean,
): readonly number[] {
  return pairs.flatMap((pair, index) => (matches(pair) ? [index] : []));
}

function bodyQueryPairs(body: string): readonly QueryPair[] {
  if (body === "") {
    return [];
  }
  return body.split("&").map((pair) => {
    const equals = pair.indexOf("=");
    if (equals < 0) {
      throw new TypeError("form field lacks an equals sign");
    }
    return {
      name: decodeComponent(pair.slice(0, equals)),
      rawValue: pair.slice(equals + 1),
    };
  });
}

function decodeMultipartBody(
  bytes: Uint8Array,
  contentType: ParsedMediaType,
  fields: readonly MultipartFieldDescriptor[],
): Readonly<Record<string, unknown>> {
  const parts = splitMultipartBody(bytes, multipartBoundary(contentType)).map(parseMultipartPart);
  const buckets = new Map<string, unknown[]>();
  for (const part of parts) {
    const field = fields.find((candidate) => candidate.name === part.name);
    if (field === undefined) {
      throw new TypeError(`multipart part ${part.name} is not declared`);
    }
    const bucket = buckets.get(part.name) ?? [];
    if (!field.repeated && bucket.length !== 0) {
      throw new TypeError(`multipart part ${part.name} repeats`);
    }
    bucket.push(decodeMultipartPart(part, field));
    buckets.set(part.name, bucket);
  }

  const decoded: Record<string, unknown> = {};
  for (const field of fields) {
    const bucket = buckets.get(field.name);
    if (bucket === undefined) {
      if (field.required) {
        throw new TypeError(`required multipart part ${field.name} is absent`);
      }
      continue;
    }
    define(decoded, field.name, field.repeated ? bucket : bucket[0]);
  }
  return decoded;
}

function positionalParts(descriptor: RequestBodyMediaDescriptor): PositionalPartsDescriptor {
  if (descriptor.parts === undefined) {
    throw new TypeError("positional multipart descriptor has no parts");
  }
  return descriptor.parts;
}

// An OpenAPI 3.2 multipart body ordered by position (§4.14.5.2): part `i` is item `i` of the decoded array.
function decodePositionalBody(
  bytes: Uint8Array,
  contentType: ParsedMediaType,
  parts: PositionalPartsDescriptor,
): readonly unknown[] {
  const encapsulations = splitMultipartBody(bytes, multipartBoundary(contentType));
  if (encapsulations.length < parts.required) {
    throw new TypeError(
      `positional multipart body has ${encapsulations.length} parts, fewer than the ${parts.required} it requires`,
    );
  }
  return encapsulations.map((encapsulation, index) =>
    decodePositionalPart(encapsulation, positionalSlot(parts, index, encapsulations.length), index),
  );
}

function positionalSlot(
  parts: PositionalPartsDescriptor,
  index: number,
  count: number,
): PositionalPartDescriptor {
  const slot = parts.prefix[index];
  if (slot !== undefined) {
    return slot;
  }
  if (parts.closed) {
    throw new TypeError(
      `positional multipart body takes at most ${parts.prefix.length} parts, got ${count}`,
    );
  }
  return parts.rest;
}

// A part outside `multipart/form-data` carries whatever headers its sender adds, so only its Content-Type is read. A part of array-modelled form data follows the form-data rules a part decoded by name does, and decodes to the one-member object its name keys.
function decodePositionalPart(
  encapsulation: Uint8Array,
  slot: PositionalPartDescriptor,
  index: number,
): unknown {
  const { headers, body } = multipartPartHeaders(encapsulation);
  return positionalPartValue(slot, index, headers, body);
}

// The value of a part decoded by position, from its header fields, by lowercased name, and its body.
function positionalPartValue(
  slot: PositionalPartDescriptor,
  index: number,
  headers: ReadonlyMap<string, string>,
  body: Uint8Array,
): unknown {
  const label = String(index);
  if (slot.naming.kind === "unnamed") {
    return decodePartContent(slot, label, headers.get("content-type"), body);
  }
  const part = formDataPart(headers, body);
  if (slot.naming.kind === "named" && part.name !== slot.naming.name) {
    throw new TypeError(`multipart part ${index} is not named ${JSON.stringify(slot.naming.name)}`);
  }
  if (slot.filename !== true && part.filename !== undefined) {
    throw new TypeError(`multipart part ${index} carries an unexpected filename`);
  }
  const member: Record<string, unknown> = {};
  define(member, part.name, decodePartContent(slot, label, part.contentType, part.body));
  return member;
}

function multipartBoundary(contentType: ParsedMediaType): string {
  const boundary = contentType.parameters.find(([name]) => name === "boundary")?.[1];
  if (boundary === undefined || !validMultipartBoundary(boundary)) {
    throw new TypeError("multipart Content-Type has no valid boundary");
  }
  return boundary;
}

/**
 * The bytes of every part between the first delimiter and the close delimiter, headers included, split as the client runtime's buffered splitter splits a response (RFC 2046 §5.1.1).
 * A delimiter is `--` and the boundary at the start of the body or right after an LF, so a bare LF ends a line as CRLF does; after it, `--` closes the body, and otherwise spaces, tabs and CRs up to an LF are transport padding.
 * The preamble before the first delimiter and the epilogue after the close delimiter are discarded, and each part loses the line break before the next delimiter.
 * A body with no delimiter, or one that stops before its close delimiter, is refused.
 */
export function splitMultipartBody(bytes: Uint8Array, boundary: string): readonly Uint8Array[] {
  const marker = new TextEncoder().encode(`--${boundary}`);
  let cursor = nextBodyDelimiter(bytes, marker, 0);
  if (cursor < 0) {
    throw new TypeError("multipart body has no boundary delimiter");
  }
  const encapsulations: Uint8Array[] = [];
  for (;;) {
    cursor += marker.length;
    if (bytes[cursor] === STREAM_HYPHEN && bytes[cursor + 1] === STREAM_HYPHEN) {
      return encapsulations;
    }
    const start = bodyLineStartAfter(bytes, cursor);
    const next = nextBodyDelimiter(bytes, marker, start);
    if (next < 0) {
      throw new TypeError("multipart body has no closing boundary delimiter");
    }
    encapsulations.push(withoutStreamBreak(bytes, start, next));
    cursor = next;
  }
}

function nextBodyDelimiter(bytes: Uint8Array, marker: Uint8Array, from: number): number {
  for (let start = from; start + marker.length <= bytes.length; start += 1) {
    if (
      (start === 0 || bytes[start - 1] === STREAM_LINE_FEED) &&
      bodyBytesMatchAt(bytes, marker, start)
    ) {
      return start;
    }
  }
  return -1;
}

// Skips the transport padding after a delimiter and returns where the line after it starts.
function bodyLineStartAfter(bytes: Uint8Array, from: number): number {
  for (let index = from; index < bytes.length; index += 1) {
    const byte = bytes[index];
    if (byte === STREAM_LINE_FEED) {
      return index + 1;
    }
    if (
      byte !== STREAM_SPACE &&
      byte !== STREAM_HORIZONTAL_TAB &&
      byte !== STREAM_CARRIAGE_RETURN
    ) {
      throw new TypeError("multipart boundary delimiter carries trailing data");
    }
  }
  throw new TypeError("multipart body ends inside a boundary delimiter");
}

// `start + needle.length <= haystack.length` is every caller's own bound, so no length guard here.
function bodyBytesMatchAt(haystack: Uint8Array, needle: Uint8Array, start: number): boolean {
  for (let offset = 0; offset < needle.length; offset += 1) {
    if (haystack[start + offset] !== needle[offset]) {
      return false;
    }
  }
  return true;
}

// A part's header fields, by lowercased name, and its body. A part with no header fields at all starts with the blank line that ends them.
// Lines are read as the client's part-header reader and `multipartStreamPartHeaders` read them: a line ends at an LF, with or without the CR before it, and is decoded on its own once it is known not to be the blank line; a line with no colon, or one that starts with it, is malformed, so a line holding only a byte order mark is too; any other name is a field, read or ignored by its trimmed, lowercased name.
// A repeated field keeps its first value, Content-Disposition included, as those readers keep it. The one difference is a repeated Content-Type, which is refused here and whose first value those readers keep.
function multipartPartHeaders(encapsulation: Uint8Array): {
  readonly headers: ReadonlyMap<string, string>;
  readonly body: Uint8Array;
} {
  const headers = new Map<string, string>();
  let index = 0;
  for (;;) {
    const end = encapsulation.indexOf(STREAM_LINE_FEED, index);
    if (end < 0) {
      throw new TypeError("multipart part has no header terminator");
    }
    const bytes = withoutStreamBreak(encapsulation, index, end + 1);
    index = end + 1;
    if (bytes.length === 0) {
      return { headers, body: Uint8Array.from(encapsulation.subarray(index)) };
    }
    const line = BODY_UTF8_DECODER.decode(bytes);
    const colon = line.indexOf(":");
    if (colon <= 0) {
      throw new TypeError("multipart part header field is malformed");
    }
    const name = line.slice(0, colon).trim().toLowerCase();
    if (headers.has(name)) {
      if (name === "content-type") {
        throw new TypeError("multipart part repeats header content-type");
      }
      continue;
    }
    headers.set(name, line.slice(colon + 1).trim());
  }
}

function parseMultipartPart(encapsulation: Uint8Array): MultipartPart {
  const { headers, body } = multipartPartHeaders(encapsulation);
  return formDataPart(headers, body);
}

// Only a form-data part's Content-Disposition and Content-Type are read: RFC 7578 §4.8 says any other field "MUST be ignored", as the client ignores it in a response part.
function formDataPart(headers: ReadonlyMap<string, string>, body: Uint8Array): MultipartPart {
  const disposition = parseMultipartDisposition(headers.get("content-disposition"));
  return {
    name: disposition.name,
    filename: disposition.filename,
    contentType: headers.get("content-type"),
    body,
  };
}

function parseMultipartDisposition(value: string | undefined): {
  readonly name: string;
  readonly filename: string | undefined;
} {
  if (value === undefined) {
    throw new TypeError("multipart part has no Content-Disposition header");
  }
  const segments = splitBodyQuoted(value, ";");
  if (segments[0]?.trim().toLowerCase() !== "form-data") {
    throw new TypeError("multipart part is not form-data");
  }
  const parameters = new Map<string, string>();
  for (const segment of segments.slice(1)) {
    const equals = segment.indexOf("=");
    const name = segment.slice(0, equals).trim().toLowerCase();
    if (equals <= 0 || (name !== "name" && name !== "filename") || parameters.has(name)) {
      throw new TypeError("multipart Content-Disposition parameter is malformed");
    }
    parameters.set(name, decodeDispositionValue(segment.slice(equals + 1).trim()));
  }
  const name = parameters.get("name");
  if (name === undefined) {
    throw new TypeError("multipart Content-Disposition has no name");
  }
  return { name, filename: parameters.get("filename") };
}

function splitBodyQuoted(input: string, separator: string): readonly string[] {
  const segments: string[] = [];
  let start = 0;
  let quoted = false;
  let escaped = false;
  for (let index = 0; index < input.length; index += 1) {
    const character = input[index];
    if (escaped) {
      escaped = false;
    } else if (quoted && character === "\\") {
      escaped = true;
    } else if (character === '"') {
      quoted = !quoted;
    } else if (!quoted && character === separator) {
      segments.push(input.slice(start, index));
      start = index + 1;
    }
  }
  if (quoted || escaped) {
    throw new TypeError("quoted header value is unterminated");
  }
  segments.push(input.slice(start));
  return segments;
}

function decodeDispositionValue(value: string): string {
  if (!value.startsWith('"')) {
    if (!BODY_TOKEN_PATTERN.test(value)) {
      throw new TypeError("multipart disposition value is malformed");
    }
    return value;
  }
  if (!value.endsWith('"')) {
    throw new TypeError("multipart disposition value is unterminated");
  }
  let decoded = "";
  let escaped = false;
  for (const character of value.slice(1, -1)) {
    if (escaped) {
      decoded += character;
      escaped = false;
    } else if (character === "\\") {
      escaped = true;
    } else if (character === '"' || character.charCodeAt(0) < 0x20) {
      throw new TypeError("multipart disposition value is malformed");
    } else {
      decoded += character;
    }
  }
  return decoded;
}

function decodeMultipartPart(part: MultipartPart, field: MultipartFieldDescriptor): unknown {
  if (!field.filename && part.filename !== undefined) {
    throw new TypeError(`multipart part ${field.name} carries an unexpected filename`);
  }
  return decodePartContent(field, field.name, part.contentType, part.body);
}

// `label` names the part in an error: its field name, or its index for a part decoded by position.
function decodePartContent(
  content: MultipartValueDescriptor | MultipartNestedDescriptor,
  label: string,
  contentType: string | undefined,
  body: Uint8Array,
): unknown {
  if (content.payload === "multipart") {
    return decodeNestedPart(content, label, contentType, body);
  }
  const payload = multipartPayload(content, label, contentType);
  if (payload === "binary") {
    return body;
  }
  const text = BODY_UTF8_DECODER.decode(body);
  if (payload === "json") {
    return decodedJson(text, content.json);
  }
  return content.scalar === undefined
    ? text
    : scalarPartValue(content.scalar, text, label, content.literals);
}

// This module's own copy of the client runtime's scalar part rule, since the MSW artifact imports nothing from it; one set of frozen vectors drives both copies.
const SCALAR_PART_NUMBER = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?$/u;
// The integers of that token, which an `int64` kind reads as the bigint they spell, with no range check, as a JSON body's int64 decodes.
const SCALAR_PART_INT64 = /^-?(?:0|[1-9][0-9]*)$/u;

// The scalar a text part carries: a number by the JSON number token, which must convert to a finite number, or under an `int64` kind a bigint by the integers of that token, then, for a part admitting both, exactly `true` or `false`. A text part never decodes to `null`: the text `null` is refused whatever the part's nullability, as a null part is refused on send, and a `never` part refuses every text.
// A `|string` part's text that is one of its `literals` stays that string, and any other text spelling no scalar, `null` aside, is a string too.
function scalarPartValue(
  kind: ScalarPartKind,
  text: string,
  label: string,
  literals: readonly string[] | undefined,
): number | bigint | boolean | string {
  if (kind === "never") {
    throw new TypeError(`multipart part ${label} admits no value a text part decodes to`);
  }
  const strings = kind.endsWith("|string");
  if (strings && literals?.includes(text) === true) {
    return text;
  }
  if (kind.startsWith("number") && SCALAR_PART_NUMBER.test(text)) {
    const value = Number(text);
    if (Number.isFinite(value)) {
      return value;
    }
  }
  if (kind.startsWith("int64") && SCALAR_PART_INT64.test(text)) {
    return BigInt(text);
  }
  if (kind.includes("boolean") && (text === "true" || text === "false")) {
    return text === "true";
  }
  if (strings && text !== "null") {
    return text;
  }
  throw new TypeError(`multipart part ${label} is not the ${kind} text its schema declares`);
}

// A nested part is split only where its descriptor declares nesting, at the boundary of its own Content-Type (RFC 2046 §5.1.1), which its sender chooses.
function decodeNestedPart(
  content: MultipartNestedDescriptor,
  label: string,
  contentType: string | undefined,
  body: Uint8Array,
): unknown {
  const actual = concretePartMedia(contentType);
  if (actual === null || partMediaIndex(actual, [content.contentType.value]) < 0) {
    throw new TypeError(`multipart part ${label} has the wrong Content-Type`);
  }
  try {
    return "prefix" in content.nested
      ? decodePositionalBody(body, actual, content.nested)
      : decodeMultipartBody(body, actual, content.nested);
  } catch (cause) {
    throw new TypeError(
      `multipart part ${label} is not the nested multipart body its Encoding Object declares`,
      { cause },
    );
  }
}

function multipartPayload(
  content: MultipartValueDescriptor,
  label: string,
  contentType: string | undefined,
): "json" | "text" | "binary" {
  if (content.contentType.kind === "none") {
    if (contentType !== undefined) {
      throw new TypeError(`multipart part ${label} carries an unexpected Content-Type`);
    }
    return content.payload;
  }
  if (content.contentType.kind === "selected" && mixesTextAndBytes(content.payloads)) {
    return mixedPartPayload(contentType, content.contentType.admitted, content.payloads);
  }
  if (content.contentType.kind === "fixed") {
    const actual = concretePartMedia(contentType);
    if (actual === null || partMediaIndex(actual, [content.contentType.value]) < 0) {
      throw new TypeError(`multipart part ${label} has the wrong Content-Type`);
    }
    return content.payload;
  }
  // Its Content-Type picks the text or the JSON payload as a selected part's does, and one matching neither is refused.
  if (content.contentType.kind === "by-value") {
    return selectPartMedia(contentType, [content.contentType.text, content.contentType.json]) === 0
      ? "text"
      : "json";
  }
  const selected = selectPartMedia(contentType, content.contentType.admitted);
  const payload = content.payloads?.[selected];
  if (payload === undefined) {
    throw new TypeError(`multipart part ${label} has no payload decoder`);
  }
  return payload;
}

// Only an OpenAPI 3.2 part whose media mix text and bytes declares byte payloads beside others; a part by name takes one payload for every media it admits.
function mixesTextAndBytes(
  payloads: MultipartValueDescriptor["payloads"],
): payloads is readonly ("json" | "text" | "binary")[] {
  return (
    payloads !== undefined &&
    payloads.includes("binary") &&
    payloads.some((payload) => payload !== "binary")
  );
}

// A part whose media mix text and bytes takes the payload of the declared media its Content-Type matches, a part with no Content-Type being `text/plain` (RFC 7578 §4.4), and arrives as its raw bytes when it matches none, which the handler's union always admits and which lose nothing the part carried.
function mixedPartPayload(
  contentType: string | undefined,
  admitted: readonly string[],
  payloads: readonly ("json" | "text" | "binary")[],
): "json" | "text" | "binary" {
  const actual = parseMediaType(contentType ?? "text/plain");
  return (actual === null ? undefined : payloads[partMediaIndex(actual, admitted)]) ?? "binary";
}

// A part's Content-Type, `text/plain` when it carries none (RFC 7578 §4.4), or `null` when it is not a media type or is a range, which no part's own Content-Type can be.
function concretePartMedia(contentType: string | undefined): ParsedMediaType | null {
  const actual = parseMediaType(contentType ?? "text/plain");
  return actual === null || actual.type === "*" || actual.subtype === "*" ? null : actual;
}

// The declared media every part is decoded under, scored as the client scores a response part it decodes by its media, though over a strictly parsed Content-Type: its own type and subtype whatever the parameters on either side, since every media of one type and subtype takes the same payload and a multipart part's boundary is its sender's choice, then a range of its type, then `*/*`, the first declared winning a tie; -1 when none matches.
function partMediaIndex(actual: ParsedMediaType, admitted: readonly string[]): number {
  let selected = -1;
  let selectedScore = -1;
  for (const [index, value] of admitted.entries()) {
    const declared = parseMediaType(value);
    if (declared === null) {
      continue;
    }
    const score = partMediaScore(declared, actual);
    if (score > selectedScore) {
      selected = index;
      selectedScore = score;
    }
  }
  return selected;
}

function partMediaScore(declared: ParsedMediaType, actual: ParsedMediaType): number {
  if (declared.subtype !== "*") {
    return declared.type === actual.type && declared.subtype === actual.subtype ? 2 : -1;
  }
  if (declared.type === "*") {
    return 0;
  }
  return declared.type === actual.type ? 1 : -1;
}

function selectPartMedia(contentType: string | undefined, admitted: readonly string[]): number {
  const actual = concretePartMedia(contentType);
  if (actual === null) {
    throw new TypeError("multipart part Content-Type is not concrete");
  }
  const selected = partMediaIndex(actual, admitted);
  if (selected < 0) {
    throw new TypeError("multipart part Content-Type matches no declared media type");
  }
  return selected;
}

function serializeBodyMediaType(parsed: ParsedMediaType): string {
  let serialized = `${parsed.type}/${parsed.subtype}`;
  for (const [name, value] of parsed.parameters) {
    const emitted = BODY_TOKEN_PATTERN.test(value)
      ? value
      : `"${value.replaceAll("\\", "\\\\").replaceAll('"', '\\"')}"`;
    serialized += `;${name}=${emitted}`;
  }
  return serialized;
}

export type PathTemplatePart = { readonly literal: string } | { readonly parameter: string };

export type PathTemplate = readonly (readonly PathTemplatePart[])[];

export type ProjectionContext = {
  readonly request: Request;
  /** The raw path parameter values the operation's handler matched, by wire name. */
  readonly pathParameters?: Readonly<Record<string, string>>;
  readonly cookies?: Readonly<Record<string, string>>;
};

type ParameterDescriptor<S extends ParameterShape = ParameterShape> = {
  readonly location: "path" | "query" | "header" | "cookie";
  readonly name: string;
  readonly helper: ParameterHelper;
  readonly required: boolean;
  readonly allowReserved?: boolean;
  readonly shape: S;
  readonly sourcePointer: SourcePointer;
  readonly applicationPath: ApplicationPath;
  readonly queryParameterNames: readonly string[];
  /** The operation's other cookie parameters, whose cookies a `cookie-style` parameter never reads. */
  readonly cookieParameterNames?: readonly string[];
  /** The cookie API keys the operation's security reaches, whose cookies a `cookie-style` parameter never reads. */
  readonly credentialNames?: readonly string[];
  /** For a JSON-content parameter whose shape reaches an `int64`, the reviver its text is parsed a second time with, so the int64 reads the exact token while every other number keeps the plain parse. */
  readonly lossless?: LosslessJsonParseReviver | null;
};

type RequiredParameterDescriptor<S extends ParameterShape> = ParameterDescriptor<S> & {
  readonly required: true;
};

type OptionalParameterDescriptor<S extends ParameterShape> = ParameterDescriptor<S> & {
  readonly required: false;
};

export function projectParameter<const S extends ParameterShape>(
  context: ProjectionContext,
  descriptor: RequiredParameterDescriptor<S>,
): ProjectedValue<S>;
export function projectParameter<const S extends ParameterShape>(
  context: ProjectionContext,
  descriptor: OptionalParameterDescriptor<S>,
): ProjectedValue<S> | undefined;
export function projectParameter(
  context: ProjectionContext,
  descriptor: ParameterDescriptor,
): unknown {
  try {
    const projected = projectWireValue(context, descriptor);
    if (projected === MISSING) {
      if (descriptor.required) {
        throw new TypeError(`required ${descriptor.location} parameter is absent`);
      }
      return undefined;
    }
    return projected;
  } catch (cause) {
    throw new OastsHandlerError({
      code: "parameter-decode",
      sourcePointer: descriptor.sourcePointer,
      applicationPath: descriptor.applicationPath,
      cause,
    });
  }
}

/** An OpenAPI 3.2 `in: querystring` parameter, whose value is the whole query string, decoded by its media type. */
export type QuerystringDescriptor = {
  readonly required: boolean;
  readonly sourcePointer: SourcePointer;
  readonly applicationPath: ApplicationPath;
} & (
  | {
      readonly kind: "urlencoded";
      readonly fields: readonly UrlencodedFieldDescriptor[];
      /** The query API keys the client appends after the querystring, which are not its fields. */
      readonly credentialNames: readonly string[];
    }
  | {
      readonly kind: "json" | "text";
      readonly shape: ParameterShape;
      /** As a JSON-content parameter's. */
      readonly lossless?: LosslessJsonParseReviver | null;
    }
);

// A JSON-content form field carries no shape, which is why the emitter emits no querystring handler with one.
type FieldProperties<F extends readonly UrlencodedFieldDescriptor[]> = {
  readonly [Field in F[number] as Field["name"]]: {
    readonly required: Field["required"];
    readonly shape: Field extends { readonly shape: infer S extends ParameterShape }
      ? S
      : { readonly kind: "unknown" };
  };
};

/** The value a querystring descriptor projects: a form's fields as an object, or the JSON or text value. Text is never null, because the query string it is read from is a string. */
export type ProjectedQuerystring<D extends QuerystringDescriptor> = D extends {
  readonly kind: "urlencoded";
  readonly fields: infer F extends readonly UrlencodedFieldDescriptor[];
}
  ? ProjectedObject<FieldProperties<F>, []>
  : D extends { readonly kind: "text"; readonly shape: infer S extends ParameterShape }
    ? NonNullable<ProjectedValue<S>>
    : D extends { readonly shape: infer S extends ParameterShape }
      ? ProjectedValue<S>
      : never;

/** Reads the querystring from the request URL, where an empty query string is an absent querystring, like an omitted parameter. */
export function projectQuerystring<
  const D extends QuerystringDescriptor & { readonly required: true },
>(request: Request, descriptor: D): ProjectedQuerystring<D>;
export function projectQuerystring<
  const D extends QuerystringDescriptor & { readonly required: false },
>(request: Request, descriptor: D): ProjectedQuerystring<D> | undefined;
export function projectQuerystring(request: Request, descriptor: QuerystringDescriptor): unknown {
  try {
    return decodeQuerystring(new URL(request.url).search.slice(1), descriptor);
  } catch (cause) {
    throw new OastsHandlerError({
      code: "parameter-decode",
      sourcePointer: descriptor.sourcePointer,
      applicationPath: descriptor.applicationPath,
      cause,
    });
  }
}

/**
 * A form reads as `URLSearchParams` does, so a raw `+` is a space while `%2B` stays a plus.
 * JSON and text are the whole query string as one percent-encoded component.
 * The client sends no query string both for an absent querystring and for one that encodes to nothing (a form whose fields are all absent, an empty text), so nothing left is absent when the parameter is optional and that empty value when it is required.
 */
function decodeQuerystring(search: string, descriptor: QuerystringDescriptor): unknown {
  if (descriptor.kind === "urlencoded") {
    // Split as `URLSearchParams` splits: an empty segment is skipped, and a segment without `=` is that name with an empty value, as for a query parameter.
    const pairs = search
      .replaceAll("+", "%20")
      .split("&")
      .flatMap((segment) => (segment === "" ? [] : [queryPair(segment)]))
      .filter((pair) => !descriptor.credentialNames.includes(pair.name));
    if (pairs.length === 0 && !descriptor.required) {
      return undefined;
    }
    return decodeUrlencodedPairs(pairs, descriptor.fields);
  }
  // A required JSON querystring has no empty value, so an empty one fails to parse below.
  if (search === "" && !descriptor.required) {
    return undefined;
  }
  const text = decodeComponent(search);
  return descriptor.kind === "json"
    ? decodeJson(text, descriptor.shape, descriptor.lossless)
    : validateJson(text, descriptor.shape);
}

const MISSING = Symbol("missing parameter");

type QueryPair = {
  readonly name: string;
  readonly rawValue: string;
};

function projectWireValue(context: ProjectionContext, descriptor: ParameterDescriptor): unknown {
  if (descriptor.location === "query" && descriptor.allowReserved === true) {
    throw new TypeError("allowReserved query serialization cannot preserve parameter boundaries");
  }
  if (descriptor.helper === "content-json-path") {
    const raw = rawPathParameter(context, descriptor.name);
    return raw === MISSING
      ? MISSING
      : decodeJson(decodeComponent(raw), descriptor.shape, descriptor.lossless);
  }
  if (descriptor.helper === "content-json-query") {
    if (descriptor.location === "cookie") {
      const raw = cookieValue(context, descriptor.name);
      return raw === MISSING
        ? MISSING
        : decodeJson(decodeComponent(raw), descriptor.shape, descriptor.lossless);
    }
    const raw = singleQueryValue(
      queryPairs(context.request.url),
      descriptor.name,
      "query parameter",
    );
    return raw === MISSING
      ? MISSING
      : decodeJson(decodeComponent(raw), descriptor.shape, descriptor.lossless);
  }
  if (descriptor.helper === "content-json-header") {
    const raw = context.request.headers.get(descriptor.name);
    return raw === null ? MISSING : decodeJson(raw, descriptor.shape, descriptor.lossless);
  }
  if (descriptor.location === "path") {
    const raw = rawPathParameter(context, descriptor.name);
    return raw === MISSING
      ? MISSING
      : decodePathValue(raw, descriptor.name, descriptor.helper, descriptor.shape);
  }
  if (descriptor.location === "query") {
    return decodeQueryValue(queryPairs(context.request.url), descriptor);
  }
  if (descriptor.location === "cookie") {
    if (descriptor.helper === "cookie-style") {
      // Cookies are ambient: under `setupWorker` every cookie of the page arrives, so an object claims only the cookies its declared properties name, never an additional key, and nothing another parameter or a cookie API key owns.
      const owned = [
        ...(descriptor.cookieParameterNames ?? []),
        ...(descriptor.credentialNames ?? []),
      ];
      return decodeFormExplode(
        cookiePairs(context).filter((pair) => !owned.includes(pair.name)),
        descriptor.name,
        descriptor.shape,
        null,
        decodeScalar,
        "cookie",
      );
    }
    const raw = cookieValue(context, descriptor.name);
    if (raw === MISSING) {
      return MISSING;
    }
    if (descriptor.helper !== "query-form") {
      throw new TypeError(`helper ${descriptor.helper} cannot decode a cookie parameter`);
    }
    return decodeSimple(raw, false, descriptor.shape, ",");
  }
  const raw = context.request.headers.get(descriptor.name);
  return raw === null ? MISSING : decodeHeaderValue(raw, descriptor.helper, descriptor.shape);
}

// The optional whitespace a sender may leave around a cookie-pair: RFC 6265 §5.4 joins pairs with "; ", and lenient senders add more or leave a trailing separator.
const COOKIE_PAIR_OWS = /^[\t ]+|[\t ]+$/gu;

/**
 * Every cookie-pair the request carries, in order, read from the raw `Cookie` header because MSW's parsed record keeps one value per name and an exploded `style: cookie` array repeats its name.
 * A request without the header, as a browser's service worker sees it, falls back to that record, whose values MSW has already percent-decoded.
 * Values read from the header stay as sent, because `style: cookie` applies no percent-encoding, and a pair without `=` is a nameless cookie, as browsers store one.
 */
function cookiePairs(context: ProjectionContext): readonly QueryPair[] {
  const header = context.request.headers.get("cookie");
  if (header === null) {
    return Object.entries(context.cookies ?? {}).map(([name, rawValue]) => ({ name, rawValue }));
  }
  return header.split(";").flatMap((part) => {
    const pair = part.replace(COOKIE_PAIR_OWS, "");
    if (pair === "") {
      return [];
    }
    const equals = pair.indexOf("=");
    return equals < 0
      ? [{ name: "", rawValue: pair }]
      : [{ name: pair.slice(0, equals), rawValue: pair.slice(equals + 1) }];
  });
}

function cookieValue(context: ProjectionContext, name: string): string | typeof MISSING {
  return context.cookies === undefined ? MISSING : ownValue(context.cookies, name);
}

/**
 * The record's own value for the key, so an inherited member such as `toString` or `constructor` is not read as one.
 * A key the record lacks reads `undefined` and fails the first test, which is why no request reaches a separate arm for a present-but-undefined value, a state a string-valued record cannot hold.
 */
function ownValue(record: Readonly<Record<string, string>>, key: string): string | typeof MISSING {
  const value = record[key];
  return value !== undefined && Object.hasOwn(record, key) ? value : MISSING;
}

/**
 * An MSW handler for a parameterised path that matches only the operation's exact path template.
 *
 * MSW's pattern for such a path is looser than the template, because each parameter is a wildcard that also matches across a `/`.
 * The pattern still decides origin, base path and trailing slash, and the template check then narrows the match while MSW parses the request.
 * A request that fails it does not match this handler at all, so MSW tries the next handler and reports a request no handler matches as unhandled.
 * Rejecting it from the resolver instead would make MSW treat it as matched and let it through to the network.
 * The parameter values the template captured replace MSW's wildcard captures as the resolver's `params`, so projection reads the same match that admitted the request.
 */
class PathTemplateHttpHandler<
  Params extends PathParams<keyof Params>,
  RequestBody extends DefaultBodyType,
  ResponseBody extends DefaultBodyType,
> extends HttpHandler {
  readonly #baseUrl: string;
  readonly #template: TemplatePattern;
  #compiled: CompiledTemplatePattern | undefined;

  constructor(
    method: string,
    baseUrl: string,
    pathPattern: string,
    pathTemplate: PathTemplate,
    resolver: HttpResponseResolver<Params, RequestBody, ResponseBody>,
  ) {
    super(method, `${baseUrl}${pathPattern}`, resolver);
    this.#baseUrl = baseUrl;
    this.#template = templatePattern(pathTemplate);
  }

  override async parse(
    args: Parameters<HttpHandler["parse"]>[0],
  ): Promise<Awaited<ReturnType<HttpHandler["parse"]>>> {
    const parsed = await super.parse(args);
    if (!parsed.match.matches) {
      return parsed;
    }
    const basePathname = resolvedBaseUrl(
      this.#baseUrl,
      args.resolutionContext?.baseUrl,
      args.request.url,
    ).pathname;
    const parameters = matchPathTemplate(
      args.request.url,
      this.#pattern(basePathname),
      this.#template.names,
    );
    return {
      match:
        parameters === null
          ? { matches: false, params: {} }
          : { matches: true, params: parameters },
      cookies: parsed.cookies,
    };
  }

  /**
   * The template compiled behind a base pathname.
   * The base resolves the same way on every request in practice, so the last compiled pattern is kept and reused while its base pathname stays the same.
   */
  #pattern(basePathname: string): RegExp {
    const compiled = this.#compiled;
    if (compiled !== undefined && compiled.basePathname === basePathname) {
      return compiled.pattern;
    }
    const pattern = new RegExp(
      `^${escapeRegex(basePathname.replace(/\/$/u, ""))}${this.#template.source}/?$`,
      "u",
    );
    this.#compiled = { basePathname, pattern };
    return pattern;
  }
}

/** Takes the same type arguments as `http.get` and the other `http` factories. */
export function pathTemplateHandler<
  Params extends PathParams<keyof Params>,
  RequestBody extends DefaultBodyType,
  ResponseBody extends DefaultBodyType,
>(
  method: string,
  baseUrl: string,
  pathPattern: string,
  pathTemplate: PathTemplate,
  resolver: HttpResponseResolver<Params, RequestBody, ResponseBody>,
): HttpHandler {
  return new PathTemplateHttpHandler(method, baseUrl, pathPattern, pathTemplate, resolver);
}

/**
 * An MSW handler for a method `http` has no factory for, such as `QUERY` or a custom method, on a path with no parameters.
 * Takes the same type arguments as `http.get`, and MSW compares the method case-insensitively, as it does for every handler.
 */
export function methodHandler<
  Params extends PathParams<keyof Params>,
  RequestBody extends DefaultBodyType,
  ResponseBody extends DefaultBodyType,
>(
  method: string,
  path: string,
  resolver: HttpResponseResolver<Params, RequestBody, ResponseBody>,
): HttpHandler {
  return new HttpHandler(method, path, resolver);
}

function rawPathParameter(
  context: ProjectionContext,
  parameterName: string,
): string | typeof MISSING {
  return context.pathParameters === undefined
    ? MISSING
    : ownValue(context.pathParameters, parameterName);
}

/**
 * The base URL the way MSW resolves the start of the handler's pattern.
 * MSW resolves a relative pattern against the resolution base it was given, else against the document location, else leaves it relative.
 * A relative pattern then matches no absolute request URL unless it starts with a wildcard, which the template check does not reproduce, so the request URL serves as the last resort only to keep the result a URL.
 * The trailing `/` makes the base resolve as the start of the whole pattern: resolved alone, `v1` would replace the last segment of the resolution base and `""` would keep its whole path, where MSW puts `""` followed by `/items/*` at the root.
 */
function resolvedBaseUrl(
  baseUrl: string,
  resolutionBase: string | undefined,
  requestUrl: string,
): URL {
  const origin =
    resolutionBase !== undefined && resolutionBase !== "" ? resolutionBase : documentLocation();
  return new URL(`${baseUrl}/`, origin ?? requestUrl);
}

function documentLocation(): string | undefined {
  const location: unknown = Reflect.get(globalThis, "location");
  return typeof location === "object" &&
    location !== null &&
    "href" in location &&
    typeof location.href === "string"
    ? location.href
    : undefined;
}

type TemplatePattern = {
  /** The regular-expression source for the path after the base. */
  readonly source: string;
  /** The parameter names in capture-group order. */
  readonly names: readonly string[];
};

type CompiledTemplatePattern = {
  readonly basePathname: string;
  readonly pattern: RegExp;
};

/** The part of the template's pattern that does not depend on the base URL, built once per handler. */
function templatePattern(pathTemplate: PathTemplate): TemplatePattern {
  let source = "";
  const names: string[] = [];
  for (const segment of pathTemplate) {
    source += "/";
    for (const part of segment) {
      if ("literal" in part) {
        source += literalPattern(part.literal);
      } else {
        source += "([^/]*)";
        names.push(part.parameter);
      }
    }
  }
  return { source, names };
}

/** The template's raw parameter values by name when the request path is exactly the base path followed by the template. */
function matchPathTemplate(
  requestUrl: string,
  pattern: RegExp,
  names: readonly string[],
): Record<string, string | undefined> | null {
  const match = pattern.exec(new URL(requestUrl).pathname);
  return match === null
    ? null
    : Object.fromEntries(names.map((name, index) => [name, match[index + 1]]));
}

// The WHATWG path percent-encode set — everything outside printable ASCII, plus space and these marks — and the backslash, which a special URL would otherwise turn into a separator.
const PATH_PERCENT_ENCODED = /[^!-~]|["#<>?\\^`{}]/u;

/**
 * A path literal as the URL parser puts it on the wire: a client sends the literal raw and the parser percent-encodes `a b` to `a%20b`, so the raw literal never matches the request pathname.
 * Hex digits match in either case, as percent-encoding leaves them.
 */
function literalPattern(literal: string): string {
  let pattern = "";
  for (const character of literal) {
    pattern += PATH_PERCENT_ENCODED.test(character)
      ? encodeURIComponent(character).replace(
          /[A-F]/gu,
          (digit) => `[${digit}${digit.toLowerCase()}]`,
        )
      : escapeRegex(character);
  }
  return pattern;
}

function escapeRegex(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&");
}

function queryPairs(url: string): readonly QueryPair[] {
  const query = new URL(url).search.slice(1);
  if (query === "") {
    return [];
  }
  return query.split("&").map(queryPair);
}

function queryPair(segment: string): QueryPair {
  const equals = segment.indexOf("=");
  const rawName = equals < 0 ? segment : segment.slice(0, equals);
  return {
    name: decodeComponent(rawName),
    rawValue: equals < 0 ? "" : segment.slice(equals + 1),
  };
}

/** What a name-value pair names, for the message that refuses a repeated one. */
type PairOwner = "query parameter" | "cookie";

function singleQueryValue(
  pairs: readonly QueryPair[],
  name: string,
  owner: PairOwner,
): string | typeof MISSING {
  const matching = pairs.filter((pair) => pair.name === name);
  const [first] = matching;
  if (first === undefined) {
    return MISSING;
  }
  if (matching.length !== 1) {
    throw new TypeError(`${owner} ${name} occurs more than once`);
  }
  return first.rawValue;
}

function decodePathValue(
  raw: string,
  name: string,
  helper: ParameterHelper,
  shape: ParameterShape,
): unknown {
  if (helper === "path-simple" || helper === "path-simple-explode") {
    return decodeSimple(raw, helper.endsWith("explode"), shape, ",");
  }
  if (helper === "path-label") {
    return decodeSimple(stripPrefix(raw, "."), false, shape, ",");
  }
  if (helper === "path-label-explode") {
    if (shapeAdmitsCollection(shape)) {
      throw new TypeError("exploded label serialization cannot preserve collection boundaries");
    }
    return decodeSimple(stripPrefix(raw, "."), true, shape, ".");
  }
  if (helper === "path-matrix") {
    return decodeSimple(stripPrefix(raw, `;${encodeName(name)}=`), false, shape, ",");
  }
  if (helper === "path-matrix-explode") {
    return decodeMatrixExplode(raw, name, shape);
  }
  throw new TypeError(`helper ${helper} cannot decode a path parameter`);
}

function shapeAdmitsCollection(shape: ParameterShape): boolean {
  if (shape.kind === "array" || shape.kind === "object") {
    return true;
  }
  if (shape.kind === "nullable") {
    return shapeAdmitsCollection(shape.value);
  }
  if (shape.kind === "union" || shape.kind === "intersection") {
    return shape.variants.some(shapeAdmitsCollection);
  }
  return false;
}

function decodeHeaderValue(raw: string, helper: ParameterHelper, shape: ParameterShape): unknown {
  if (helper !== "header-simple" && helper !== "header-simple-explode") {
    throw new TypeError(`helper ${helper} cannot decode a header parameter`);
  }
  return decodeSimple(raw, helper === "header-simple-explode", shape, ",", false);
}

function decodeQueryValue(pairs: readonly QueryPair[], descriptor: ParameterDescriptor): unknown {
  const { helper, name, shape } = descriptor;
  if (helper === "query-form") {
    const raw = singleQueryValue(pairs, name, "query parameter");
    return raw === MISSING ? MISSING : decodeSimple(raw, false, shape, ",");
  }
  if (helper === "query-form-explode") {
    return decodeFormExplode(
      pairs,
      descriptor.name,
      descriptor.shape,
      descriptor.queryParameterNames,
      decodeComponentValue,
      "query parameter",
    );
  }
  if (
    helper === "query-space-delimited" ||
    helper === "query-space-delimited-object" ||
    helper === "query-pipe-delimited" ||
    helper === "query-pipe-delimited-object"
  ) {
    const raw = singleQueryValue(pairs, name, "query parameter");
    if (raw === MISSING) {
      return MISSING;
    }
    const separator = helper.startsWith("query-space") ? "%20" : "%7C";
    return decodeDelimited(raw, separator, shape);
  }
  if (helper === "query-deep-object" || helper === "query-deep-object-extended") {
    return decodeDeepObject(pairs, name, shape, helper === "query-deep-object-extended");
  }
  throw new TypeError(`helper ${helper} cannot decode a query parameter`);
}

/**
 * An exploded form serialization over name-value pairs: a query string's, or a `Cookie` header's under `style: cookie`, which has the same structure without percent-encoding.
 * `parameterNames` are the other parameters in the same location, whose pairs an object with additional properties leaves alone, or `null` when an object claims only its declared properties.
 */
function decodeFormExplode(
  pairs: readonly QueryPair[],
  name: string,
  shape: ParameterShape,
  parameterNames: readonly string[] | null,
  decodeValue: (raw: string, shape: ParameterShape) => unknown,
  owner: PairOwner,
): unknown {
  const direct = pairs.filter((pair) => pair.name === name);
  const soleDirect = direct.length === 1 ? direct[0] : undefined;
  return decodeComposedShape(
    shape,
    soleDirect !== undefined && soleDirect.rawValue === "null",
    (structural) => {
      if (structural.kind === "array") {
        return direct.length === 0
          ? MISSING
          : direct.map((pair) => decodeValue(pair.rawValue, structural.items));
      }
      if (structural.kind === "object") {
        const claimed = pairs.filter(
          (pair) =>
            Object.hasOwn(structural.properties, pair.name) ||
            (parameterNames !== null &&
              structural.additional !== false &&
              !parameterNames.includes(pair.name)),
        );
        return claimed.length === 0 ? MISSING : decodeObjectPairs(claimed, structural, decodeValue);
      }
      const raw = singleQueryValue(pairs, name, owner);
      return raw === MISSING ? MISSING : decodeValue(raw, structural);
    },
  );
}

function decodeDelimited(raw: string, separator: "%20" | "%7C", shape: ParameterShape): unknown {
  const parts = raw === "" ? [] : raw.split(separator);
  return decodeComposedShape(shape, raw === "null", (structural) => {
    if (structural.kind === "array") {
      return parts.map((part) => decodeComponentValue(part, structural.items));
    }
    if (structural.kind === "object") {
      return decodeAlternatingObject(parts, structural, decodeComponent, decodeComponentValue);
    }
    throw new TypeError("delimited query serialization requires an array or object schema");
  });
}

function decodeDeepObject(
  pairs: readonly QueryPair[],
  name: string,
  shape: ParameterShape,
  extended: boolean,
): unknown {
  const direct = pairs.filter((pair) => pair.name === name);
  const soleDirect = direct.length === 1 ? direct[0] : undefined;
  const prefix = `${name}[`;
  const nested = pairs.flatMap((pair) =>
    pair.name.startsWith(prefix) && pair.name.endsWith("]")
      ? [{ name: pair.name.slice(prefix.length, -1), rawValue: pair.rawValue }]
      : [],
  );
  return decodeComposedShape(
    shape,
    soleDirect !== undefined && soleDirect.rawValue === "null",
    (structural) => {
      if (extended && structural.kind === "array") {
        if (nested.length === 0) {
          return MISSING;
        }
        const indexed = nested.map((pair) => ({ index: parseIndex(pair.name), pair }));
        indexed.sort((left, right) => left.index - right.index);
        indexed.forEach((entry, index) => {
          if (entry.index !== index) {
            throw new TypeError("deep-object array indices must be contiguous from zero");
          }
        });
        return indexed.map((entry) => decodeComponentValue(entry.pair.rawValue, structural.items));
      }
      if (structural.kind === "object") {
        return nested.length === 0
          ? MISSING
          : decodeObjectPairs(nested, structural, decodeComponentValue);
      }
      if (extended) {
        const raw =
          direct.length === 0 ? MISSING : singleQueryValue(direct, name, "query parameter");
        return raw === MISSING ? MISSING : decodeComponentValue(raw, structural);
      }
      throw new TypeError("deep-object serialization requires an object schema");
    },
  );
}

function parseIndex(value: string): number {
  const index = Number(value);
  if (!Number.isSafeInteger(index) || index < 0 || String(index) !== value) {
    throw new TypeError("deep-object array index is malformed");
  }
  return index;
}

function decodeMatrixExplode(raw: string, name: string, shape: ParameterShape): unknown {
  const entries = raw === "" ? [] : matrixEntries(raw);
  // The sole entry, when there is exactly one. Both the null probe below and the primitive branch
  // ask the same question, so they read one binding instead of indexing twice.
  const sole = entries.length === 1 ? entries[0] : undefined;
  return decodeComposedShape(
    shape,
    sole !== undefined && sole.name === name && sole.rawValue === "null",
    (structural) => {
      if (raw === "") {
        if (structural.kind === "array") {
          return [];
        }
        if (structural.kind === "object") {
          return decodeObjectPairs(entries, structural, decodeComponentValue);
        }
        throw new TypeError("empty matrix serialization requires a collection schema");
      }
      if (structural.kind === "array") {
        if (entries.some((entry) => entry.name !== name)) {
          throw new TypeError("matrix array entry has the wrong parameter name");
        }
        return entries.map((entry) => decodeComponentValue(entry.rawValue, structural.items));
      }
      if (structural.kind === "object") {
        return decodeObjectPairs(entries, structural, decodeComponentValue);
      }
      if (sole === undefined || sole.name !== name) {
        throw new TypeError("matrix primitive has malformed framing");
      }
      return decodeComponentValue(sole.rawValue, structural);
    },
  );
}

function matrixEntries(raw: string): readonly QueryPair[] {
  if (!raw.startsWith(";")) {
    throw new TypeError("matrix parameter lacks its semicolon prefix");
  }
  return raw
    .slice(1)
    .split(";")
    .map((entry) => {
      const equals = entry.indexOf("=");
      if (equals < 0) {
        throw new TypeError("matrix parameter entry lacks an equals sign");
      }
      return {
        name: decodeComponent(entry.slice(0, equals)),
        rawValue: entry.slice(equals + 1),
      };
    });
}

function decodeSimple(
  raw: string,
  explode: boolean,
  shape: ParameterShape,
  explodedSeparator: "," | ".",
  percentEncoded = true,
): unknown {
  const decodeName = percentEncoded ? decodeComponent : (value: string) => value;
  const decodeValue = percentEncoded ? decodeComponentValue : decodeScalar;
  return decodeComposedShape(shape, raw === "null", (structural) => {
    if (structural.kind === "array") {
      const separator = explode ? explodedSeparator : ",";
      return raw === ""
        ? []
        : raw.split(separator).map((part) => decodeValue(part, structural.items));
    }
    if (structural.kind === "object") {
      if (explode && !percentEncoded) {
        return decodeHeaderExplodedObject(raw, structural);
      }
      const parts = raw === "" ? [] : raw.split(explode ? explodedSeparator : ",");
      if (explode) {
        return decodeExplodedObject(parts, structural, decodeName, decodeValue);
      }
      return decodeAlternatingObject(parts, structural, decodeName, decodeValue);
    }
    return decodeValue(raw, structural);
  });
}

function decodeHeaderExplodedObject(raw: string, shape: ObjectShape): unknown {
  const pairs: QueryPair[] = [];
  for (const part of raw === "" ? [] : raw.split(",")) {
    const equals = part.indexOf("=");
    const name = equals < 0 ? "" : part.slice(0, equals);
    const startsEntry =
      equals >= 0 &&
      (pairs.length === 0 || Object.hasOwn(shape.properties, name) || shape.additional !== false);
    if (startsEntry) {
      pairs.push({ name, rawValue: part.slice(equals + 1) });
      continue;
    }
    const previous = pairs.pop();
    if (previous === undefined) {
      throw new TypeError("exploded object entry lacks an equals sign");
    }
    pairs.push({ name: previous.name, rawValue: `${previous.rawValue},${part}` });
  }
  return decodeObjectPairs(pairs, shape, decodeScalar);
}

function decodeExplodedObject(
  parts: readonly string[],
  shape: ObjectShape,
  decodeName: (raw: string) => string,
  decodeValue: (raw: string, shape: ParameterShape) => unknown,
): unknown {
  const pairs = parts.map((part) => {
    const equals = part.indexOf("=");
    if (equals < 0) {
      throw new TypeError("exploded object entry lacks an equals sign");
    }
    return {
      name: decodeName(part.slice(0, equals)),
      rawValue: part.slice(equals + 1),
    };
  });
  return decodeObjectPairs(pairs, shape, decodeValue);
}

function decodeAlternatingObject(
  parts: readonly string[],
  shape: ObjectShape,
  decodeName: (raw: string) => string,
  decodeValue: (raw: string, shape: ParameterShape) => unknown,
): unknown {
  if (parts.length % 2 !== 0) {
    throw new TypeError("non-exploded object has an odd number of components");
  }
  // Paired by carrying the name across one iteration rather than by indexing two positions. The
  // even-length check above already proves every name has a successor, but an index cannot say so
  // to the compiler — and restating it as a guard would be a branch no input can reach.
  const pairs: QueryPair[] = [];
  let pendingName: string | null = null;
  for (const part of parts) {
    if (pendingName === null) {
      pendingName = part;
      continue;
    }
    pairs.push({ name: decodeName(pendingName), rawValue: part });
    pendingName = null;
  }
  return decodeObjectPairs(pairs, shape, decodeValue);
}

function decodeObjectPairs(
  pairs: readonly QueryPair[],
  shape: ObjectShape,
  decodeValue: (raw: string, shape: ParameterShape) => unknown,
): unknown {
  const decoded: Record<string, unknown> = {};
  for (const pair of pairs) {
    if (Object.hasOwn(decoded, pair.name)) {
      throw new TypeError(`object property ${pair.name} occurs more than once`);
    }
    const property = Object.entries(shape.properties).find(([name]) => name === pair.name)?.[1];
    let propertyShape: ParameterShape | false;
    if (property !== undefined) {
      propertyShape = property.shape;
    } else if (shape.additional === true) {
      propertyShape = UNKNOWN_SHAPE;
    } else {
      propertyShape = shape.additional;
    }
    if (propertyShape === false) {
      throw new TypeError(`object property ${pair.name} is not declared`);
    }
    define(decoded, pair.name, decodeValue(pair.rawValue, propertyShape));
  }
  for (const [name, property] of Object.entries(shape.properties)) {
    if (property.required && !Object.hasOwn(decoded, name)) {
      throw new TypeError(`required object property ${name} is absent`);
    }
  }
  return decoded;
}

const UNKNOWN_SHAPE: ParameterShape = { kind: "unknown" };

function decodeComponentValue(raw: string, shape: ParameterShape): unknown {
  return decodeScalar(decodeComponent(raw), shape);
}

function decodeScalar(value: string, shape: ParameterShape): unknown {
  if (shape.kind === "nullable") {
    return value === "null" ? null : decodeScalar(value, shape.value);
  }
  if (shape.kind === "union") {
    return decodeSingleCandidate(shape.variants, (variant) => decodeScalar(value, variant));
  }
  if (shape.kind === "intersection") {
    return decodeIntersection(shape.variants, (variant) => decodeScalar(value, variant));
  }
  if (shape.kind === "literal") {
    const candidates = shape.values.filter(
      (candidate) =>
        candidate === null ||
        typeof candidate === "string" ||
        typeof candidate === "number" ||
        typeof candidate === "boolean",
    );
    return decodeSingleCandidate(candidates, (candidate) => {
      if (String(candidate) !== value) {
        throw new TypeError("literal does not match");
      }
      return candidate;
    });
  }
  if (shape.kind === "unknown") {
    return value;
  }
  if (shape.kind === "string") {
    return validateScalarEnum(value, shape);
  }
  if (shape.kind === "boolean") {
    if (value === "true") {
      return validateScalarEnum(true, shape);
    }
    if (value === "false") {
      return validateScalarEnum(false, shape);
    }
    throw new TypeError("boolean parameter is neither true nor false");
  }
  if (shape.kind === "int64") {
    if (!SCALAR_PART_INT64.test(value)) {
      throw new TypeError("int64 parameter is not the integer text its schema declares");
    }
    return BigInt(value);
  }
  if (shape.kind === "number" || shape.kind === "integer") {
    const decoded = Number(value);
    if (!Number.isFinite(decoded) || String(decoded) !== value) {
      throw new TypeError("number parameter is not in canonical finite form");
    }
    if (shape.kind === "integer" && !Number.isInteger(decoded)) {
      throw new TypeError("integer parameter has a fractional value");
    }
    return validateScalarEnum(decoded, shape);
  }
  if (shape.kind === "null") {
    if (value === "null") {
      return validateScalarEnum(null, shape);
    }
    throw new TypeError("null parameter is not the string null");
  }
  if (shape.kind === "never") {
    throw new TypeError("no value inhabits the parameter schema");
  }
  throw new TypeError(`a ${shape.kind} schema cannot decode one scalar component`);
}

function validateScalarEnum(value: unknown, shape: ScalarShape): unknown {
  if (shape.enum !== undefined && !shape.enum.some((candidate) => jsonEqual(candidate, value))) {
    throw new TypeError("parameter is outside the declared enum");
  }
  return value;
}

function decodeComposedShape(
  shape: ParameterShape,
  nullWireValue: boolean,
  decode: (structural: ParameterShape) => unknown,
): unknown {
  if (shape.kind === "nullable") {
    return decodeSingleCandidate([NULL_SHAPE, shape.value], (candidate) => {
      if (candidate.kind !== "null") {
        return decodeComposedShape(candidate, nullWireValue, decode);
      }
      if (!nullWireValue) {
        throw new TypeError("wire value is not null");
      }
      return null;
    });
  }
  if (shape.kind === "union") {
    return decodeSingleCandidate(shape.variants, (variant) =>
      decodeComposedShape(variant, nullWireValue, decode),
    );
  }
  if (shape.kind === "intersection") {
    return decodeIntersection(shape.variants, (variant) =>
      decodeComposedShape(variant, nullWireValue, decode),
    );
  }
  return decode(shape);
}

const NULL_SHAPE: ParameterShape = { kind: "null" };

function decodeJson(
  text: string,
  shape: ParameterShape,
  lossless: LosslessJsonParseReviver | null | undefined,
): unknown {
  const plain: unknown = JSON.parse(text);
  return validateJson(
    plain,
    shape,
    lossless === null || lossless === undefined ? plain : JSON.parse(text, lossless),
  );
}

// `lossless` is the same value parsed with the lossless reviver, walked in step with `value` and read only at an `int64`, so a `type: number` value keeps its plain parse.
function validateJson(value: unknown, shape: ParameterShape, lossless: unknown = value): unknown {
  if (shape.kind === "nullable") {
    return value === null ? null : validateJson(value, shape.value, lossless);
  }
  if (shape.kind === "union") {
    return decodeSingleCandidate(shape.variants, (variant) =>
      validateJson(value, variant, lossless),
    );
  }
  if (shape.kind === "intersection") {
    return decodeIntersection(shape.variants, (variant) => validateJson(value, variant, lossless));
  }
  if (shape.kind === "int64") {
    if (typeof lossless === "bigint") {
      return lossless;
    }
    if (typeof value !== "number" || !Number.isSafeInteger(value)) {
      throw new TypeError("JSON parameter is not an int64 its token spells exactly");
    }
    return BigInt(value);
  }
  if (shape.kind === "literal") {
    return decodeSingleCandidate(shape.values, (candidate) => {
      if (!jsonEqual(candidate, value)) {
        throw new TypeError("JSON literal does not match");
      }
      return value;
    });
  }
  if (shape.kind === "unknown") {
    return value;
  }
  if (shape.kind === "never") {
    throw new TypeError("no value inhabits the parameter schema");
  }
  if (shape.kind === "null") {
    if (value !== null) {
      throw new TypeError("JSON parameter is not null");
    }
    return validateScalarEnum(value, shape);
  }
  if (shape.kind === "string" || shape.kind === "boolean") {
    if (typeof value !== shape.kind) {
      throw new TypeError(`JSON parameter is not a ${shape.kind}`);
    }
    return validateScalarEnum(value, shape);
  }
  if (shape.kind === "number" || shape.kind === "integer") {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      throw new TypeError("JSON parameter is not a finite number");
    }
    if (shape.kind === "integer" && !Number.isInteger(value)) {
      throw new TypeError("JSON parameter is not an integer");
    }
    return validateScalarEnum(value, shape);
  }
  if (shape.kind === "array") {
    if (!Array.isArray(value)) {
      throw new TypeError("JSON parameter is not an array");
    }
    return value.map((item, index) =>
      validateJson(item, shape.items, losslessMember(lossless, index)),
    );
  }
  if (!isRecord(value)) {
    throw new TypeError("JSON parameter is not an object");
  }
  const decoded: Record<string, unknown> = {};
  for (const [name, property] of Object.entries(shape.properties)) {
    if (Object.hasOwn(value, name)) {
      define(
        decoded,
        name,
        validateJson(value[name], property.shape, losslessMember(lossless, name)),
      );
    } else if (property.required) {
      throw new TypeError(`required JSON object property ${name} is absent`);
    }
  }
  for (const [name, item] of Object.entries(value)) {
    if (Object.hasOwn(shape.properties, name)) {
      continue;
    }
    const additionalShape = shape.additional === true ? UNKNOWN_SHAPE : shape.additional;
    if (additionalShape === false) {
      throw new TypeError(`JSON object property ${name} is not declared`);
    }
    define(decoded, name, validateJson(item, additionalShape, losslessMember(lossless, name)));
  }
  return decoded;
}

// The lossless parse has the plain parse's structure, so a member the walk reaches exists in it too; `Object` only gives the read a target to type against.
function losslessMember(lossless: unknown, key: string | number): unknown {
  const twin: object = Object(lossless);
  return Reflect.get(twin, key);
}

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function decodeSingleCandidate<T>(
  candidates: readonly T[],
  decode: (candidate: T) => unknown,
): unknown {
  // Held in a wrapper rather than as a bare value, because a branch may decode to undefined and "no
  // branch accepted this" has to stay distinguishable from "a branch decoded it to undefined".
  let accepted: { readonly value: unknown } | undefined;
  for (const candidate of candidates) {
    let value: unknown;
    try {
      value = decode(candidate);
    } catch {
      continue;
    }
    if (accepted === undefined) {
      accepted = { value };
      continue;
    }
    const agreed = agreedDecoding(value, accepted.value);
    if (agreed === DISTINCT) {
      throw new TypeError("parameter has more than one distinct declared decoding");
    }
    accepted = { value: agreed };
  }
  if (accepted === undefined) {
    throw new TypeError("parameter matches no declared schema branch");
  }
  return accepted.value;
}

function decodeIntersection(
  candidates: readonly ParameterShape[],
  decode: (candidate: ParameterShape) => unknown,
): unknown {
  const [first, ...rest] = candidates;
  if (first === undefined) {
    throw new TypeError("an empty intersection has no projection plan");
  }
  let agreed: unknown = decode(first);
  for (const candidate of rest) {
    agreed = agreedDecoding(decode(candidate), agreed);
    if (agreed === DISTINCT) {
      throw new TypeError("intersection branches produced distinct values");
    }
  }
  return agreed;
}

const DISTINCT: unique symbol = Symbol("distinct decodings");

/**
 * The value two branch decodings of one parameter both describe, or `DISTINCT`.
 * Under the bigint integer representation a branch that declares an int64 reads its exact token, while a branch that leaves the member undeclared keeps the plain parse, which is the number that token rounds to; the two describe one value, and the bigint is kept.
 */
function agreedDecoding(left: unknown, right: unknown): unknown {
  if (Object.is(left, right)) {
    return left;
  }
  if (typeof left === "bigint" || typeof right === "bigint") {
    const [exact, plain] = typeof left === "bigint" ? [left, right] : [right, left];
    return typeof plain === "number" && Number(exact) === plain ? exact : DISTINCT;
  }
  if (Array.isArray(left) && Array.isArray(right) && left.length === right.length) {
    const merged = left.map((item, index) => agreedDecoding(item, right[index]));
    return merged.includes(DISTINCT) ? DISTINCT : merged;
  }
  if (
    isRecord(left) &&
    isRecord(right) &&
    Object.keys(left).length === Object.keys(right).length &&
    Object.keys(left).every((key) => Object.hasOwn(right, key))
  ) {
    const merged: Record<string, unknown> = {};
    for (const [key, item] of Object.entries(left)) {
      define(merged, key, agreedDecoding(item, right[key]));
    }
    return Object.values(merged).includes(DISTINCT) ? DISTINCT : merged;
  }
  return DISTINCT;
}

function jsonEqual(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) {
    return true;
  }
  if (Array.isArray(left) && Array.isArray(right)) {
    return (
      left.length === right.length && left.every((value, index) => jsonEqual(value, right[index]))
    );
  }
  if (!isRecord(left) || !isRecord(right)) {
    return false;
  }
  const leftKeys = Object.keys(left);
  const rightKeys = Object.keys(right);
  return (
    leftKeys.length === rightKeys.length &&
    leftKeys.every((key) => Object.hasOwn(right, key) && jsonEqual(left[key], right[key]))
  );
}

function stripPrefix(value: string, prefix: string): string {
  if (!value.startsWith(prefix)) {
    throw new TypeError(`parameter lacks the ${prefix} prefix`);
  }
  return value.slice(prefix.length);
}

function decodeComponent(value: string): string {
  return decodeURIComponent(value);
}

function encodeName(value: string): string {
  return encodeURIComponent(value).replace(
    /[!'()*]/gu,
    (character) => `%${character.charCodeAt(0).toString(16).toUpperCase()}`,
  );
}

function define(target: Record<string, unknown>, name: string, value: unknown): void {
  Object.defineProperty(target, name, {
    value,
    enumerable: true,
    writable: true,
    configurable: true,
  });
}
