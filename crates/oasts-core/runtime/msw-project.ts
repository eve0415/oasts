import { HttpHandler, type DefaultBodyType, type HttpResponseResolver, type PathParams } from "msw";

import { OastsHandlerError, type ApplicationPath, type SourcePointer } from "./msw-runtime.ts";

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
  | "json-lines"
  | "json-seq";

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
    | { readonly decoder: "json" }
    | { readonly decoder: "text"; readonly shape: ParameterShape }
  );

export type MultipartContentTypeDescriptor =
  | { readonly kind: "none" }
  | { readonly kind: "fixed"; readonly value: string }
  | {
      readonly kind: "selected";
      readonly admitted: readonly string[];
      // Index-aligned with `admitted`: whether that media carries a multipart body its sender framed, under a boundary the sender chose.
      readonly callerBoundary?: readonly boolean[];
    };

// A part whose body is a single value, decoded by its payload kind.
export type MultipartValueDescriptor = {
  readonly payload: "json" | "text" | "binary";
  readonly payloads?: readonly ("json" | "text" | "binary")[];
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

export type RequestBodyMediaDescriptor = {
  readonly media: string;
  readonly kind: RequestBodyMediaKind;
  readonly sourcePointer: SourcePointer;
  readonly fields?: readonly (UrlencodedFieldDescriptor | MultipartFieldDescriptor)[];
  readonly parts?: PositionalPartsDescriptor;
};

export type RequestBodyDescriptor = {
  readonly required: boolean;
  readonly discriminated: boolean;
  readonly sourcePointer: SourcePointer;
  readonly media: readonly RequestBodyMediaDescriptor[];
};

type RequiredRequestBodyDescriptor = RequestBodyDescriptor & { readonly required: true };
type OptionalRequestBodyDescriptor = RequestBodyDescriptor & { readonly required: false };

type ParsedBodyMediaType = {
  readonly type: string;
  readonly subtype: string;
  readonly parameters: readonly (readonly [string, string])[];
};

type SelectedRequestBodyMedia = {
  readonly descriptor: RequestBodyMediaDescriptor;
  readonly actual: ParsedBodyMediaType;
};

type MultipartPart = {
  readonly name: string;
  readonly filename: string | undefined;
  readonly contentType: string | undefined;
  readonly body: Uint8Array;
};

const BODY_UTF8_DECODER = new TextDecoder("utf-8", { fatal: true });
const BODY_TCHAR = "!#$%&'*+-.^_`|~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BODY_TOKEN_PATTERN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/u;
const BODY_QUOTED_PAIR_PATTERN = /^[\t\x20-\x7e\x80-\xff]$/u;
const BODY_QDTEXT_PATTERN = /^[\t\x20-!#-[\]-~\x80-\xff]$/u;
const BODY_SAFE_PARAMETER_VALUE_PATTERN = /^[\t\x20-\x7e]*$/u;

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
  "json-lines": true,
  "json-seq": true,
} as const satisfies Record<RequestBodyMediaKind, boolean>;

function isMultipartKind(kind: RequestBodyMediaKind): boolean {
  return kind === "multipart" || kind === "multipart-positional";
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
  const actual = parseBodyMediaType(contentType);
  if (actual === null || actual.type === "*" || actual.subtype === "*") {
    throw new TypeError("request Content-Type is not a concrete media type");
  }
  let selected: RequestBodyMediaDescriptor | undefined;
  let selectedScore = -1;
  for (const candidate of media) {
    const declared = parseBodyMediaType(candidate.media);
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

function requestMediaScore(
  declared: ParsedBodyMediaType,
  actual: ParsedBodyMediaType,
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
  // The sender chooses a multipart boundary, so a boundary on either side takes no part in matching.
  const withoutBoundary = (parameters: ParsedBodyMediaType["parameters"]) =>
    multipart ? parameters.filter(([name]) => name !== "boundary") : parameters;
  return sameBodyParameters(
    withoutBoundary(declared.parameters),
    withoutBoundary(actual.parameters),
  )
    ? 2
    : -1;
}

function sameBodyParameters(
  left: readonly (readonly [string, string])[],
  right: readonly (readonly [string, string])[],
): boolean {
  return (
    left.length === right.length &&
    left.every(([name, value], index) => {
      const candidate = right[index];
      return candidate !== undefined && candidate[0] === name && candidate[1] === value;
    })
  );
}

function selectedBodyDiscriminant(selected: SelectedRequestBodyMedia): string {
  const declared = parseBodyMediaType(selected.descriptor.media);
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
    return JSON.parse(text);
  }
  if (selected.descriptor.kind === "urlencoded") {
    return decodeUrlencodedBody(text, urlencodedFields(selected.descriptor));
  }
  return text;
}

/**
 * Decodes a JSON Lines or RFC 7464 JSON text sequence request body into its JSON-decoded items, read lazily as the resolver iterates.
 *
 * The items are read after the handler has handed the resolver its input, so a failure surfaces from the iteration itself: a read, UTF-8 or framing failure, an `onSkip` that throws and a JSON Lines line that is not JSON reject it with an `OastsHandlerError` of code `body-decode`.
 * A JSON text sequence record that does not parse is skipped, as RFC 7464 sections 2.1 and 2.3 recommend, and handed to `onSkip` with the parse error; `null` skips it unreported.
 * A body that is `null` is a sequence of no items.
 */
export function decodeSequenceBody(
  body: ReadableStream<Uint8Array> | null,
  framing: "json-lines" | "json-seq",
  sourcePointer: SourcePointer,
  onSkip: ((record: string, cause: unknown) => void) | null = null,
): AsyncIterable<unknown> {
  return sequenceBodyItems(body, framing, sourcePointer, onSkip);
}

// Distinct from every value `JSON.parse` returns, so a skipped record cannot be mistaken for an item.
const SKIPPED_BODY_RECORD = Symbol("skipped record");

// RFC 7464 sections 2.1 and 2.3: a JSON text sequence parser continues past a record that does not parse, and can report it; JSON Lines has no such rule.
function parsedBodyRecord(
  record: string,
  framing: "json-lines" | "json-seq",
  onSkip: ((record: string, cause: unknown) => void) | null,
): unknown {
  if (framing === "json-lines") {
    return JSON.parse(record);
  }
  try {
    return JSON.parse(record);
  } catch (cause) {
    onSkip?.(record, cause);
    return SKIPPED_BODY_RECORD;
  }
}

async function* sequenceBodyItems(
  body: ReadableStream<Uint8Array> | null,
  framing: "json-lines" | "json-seq",
  sourcePointer: SourcePointer,
  onSkip: ((record: string, cause: unknown) => void) | null,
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
  try {
    for (;;) {
      let records: readonly string[];
      let done: boolean;
      try {
        const step = await reader.read();
        done = step.done;
        records = step.done ? framer.finish() : framer.push(step.value);
      } catch (cause) {
        throw bodyError("body-decode", sourcePointer, ["body"], cause);
      }
      // Decoded one record at a time, so every item before a malformed line still reaches the resolver.
      for (const record of records) {
        let item: unknown;
        try {
          item = parsedBodyRecord(record, framing, onSkip);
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
    await reader.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
  }
}

const IGNORE_BODY_CANCEL_FAILURE = (): void => {};

// The framers below are this module's own copies of the client runtime's, because the MSW artifact imports nothing from it.
// One set of frozen vectors drives both copies, which is what keeps them reading the same bytes as the same records.
// They differ on bytes that are not UTF-8 alone: each follows its own module's buffered JSON path, so the client substitutes U+FFFD where this copy fails with `body-decode`.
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
// It is fatal like the buffered JSON body path's, so a malformed byte is a decode failure rather than a replacement character.
function sequenceBodyDecoder(): TextDecoder {
  return new TextDecoder("utf-8", { fatal: true });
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
    return raw === MISSING ? MISSING : JSON.parse(decodeComponent(raw));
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
  contentType: ParsedBodyMediaType,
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
  contentType: ParsedBodyMediaType,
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
  const label = String(index);
  if (slot.naming.kind === "unnamed") {
    const { headers, body } = multipartPartHeaders(encapsulation, true);
    return decodePartContent(slot, label, headers.get("content-type"), body);
  }
  const part = parseMultipartPart(encapsulation);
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

function multipartBoundary(contentType: ParsedBodyMediaType): string {
  const boundary = contentType.parameters.find(([name]) => name === "boundary")?.[1];
  if (boundary === undefined || !validMultipartBoundary(boundary)) {
    throw new TypeError("multipart Content-Type has no valid boundary");
  }
  return boundary;
}

function validMultipartBoundary(boundary: string): boolean {
  return (
    boundary.length > 0 &&
    boundary.length <= 70 &&
    /^[0-9A-Za-z'()+_,\-./:=? ]+$/u.test(boundary) &&
    !boundary.endsWith(" ")
  );
}

// The bytes of every part between the opening and the closing delimiter, headers included.
function splitMultipartBody(bytes: Uint8Array, boundary: string): readonly Uint8Array[] {
  const opening = new TextEncoder().encode(`--${boundary}`);
  if (!bodyBytesMatchAt(bytes, opening, 0)) {
    throw new TypeError("multipart body does not start with its boundary");
  }
  let cursor = opening.length;
  if (bodyBytesMatchAt(bytes, Uint8Array.of(45, 45), cursor)) {
    if (cursor + 2 !== bytes.length) {
      throw new TypeError("multipart closing boundary has trailing bytes");
    }
    return [];
  }
  cursor = consumeMultipartCrlf(bytes, cursor);
  const delimiter = new TextEncoder().encode(`\r\n--${boundary}`);
  const encapsulations: Uint8Array[] = [];
  for (;;) {
    const next = findBodyBytes(bytes, delimiter, cursor);
    if (next < 0) {
      throw new TypeError("multipart body has no closing boundary");
    }
    encapsulations.push(bytes.subarray(cursor, next));
    cursor = next + delimiter.length;
    if (bodyBytesMatchAt(bytes, Uint8Array.of(45, 45), cursor)) {
      if (cursor + 2 !== bytes.length) {
        throw new TypeError("multipart closing boundary has trailing bytes");
      }
      return encapsulations;
    }
    cursor = consumeMultipartCrlf(bytes, cursor);
  }
}

function consumeMultipartCrlf(bytes: Uint8Array, index: number): number {
  if (bytes[index] !== 13 || bytes[index + 1] !== 10) {
    throw new TypeError("multipart boundary is not followed by CRLF");
  }
  return index + 2;
}

function findBodyBytes(haystack: Uint8Array, needle: Uint8Array, from: number): number {
  for (let index = from; index + needle.length <= haystack.length; index += 1) {
    if (bodyBytesMatchAt(haystack, needle, index)) {
      return index;
    }
  }
  return -1;
}

function bodyBytesMatchAt(haystack: Uint8Array, needle: Uint8Array, start: number): boolean {
  if (start + needle.length > haystack.length) {
    return false;
  }
  for (let offset = 0; offset < needle.length; offset += 1) {
    if (haystack[start + offset] !== needle[offset]) {
      return false;
    }
  }
  return true;
}

// A part's header fields, by lowercased name, and its body. A part with no header fields at all starts with the blank line that ends them.
// Where any header is accepted, a repeated one other than Content-Type keeps its first value, since only Content-Type is read.
function multipartPartHeaders(
  encapsulation: Uint8Array,
  anyHeaders = false,
): {
  readonly headers: ReadonlyMap<string, string>;
  readonly body: Uint8Array;
} {
  const crlf = Uint8Array.of(13, 10);
  if (bodyBytesMatchAt(encapsulation, crlf, 0)) {
    return { headers: new Map(), body: Uint8Array.from(encapsulation.subarray(2)) };
  }
  const separator = findBodyBytes(encapsulation, Uint8Array.of(13, 10, 13, 10), 0);
  if (separator < 0) {
    throw new TypeError("multipart part has no header terminator");
  }
  const headerText = BODY_UTF8_DECODER.decode(encapsulation.subarray(0, separator));
  const headers = new Map<string, string>();
  for (const line of headerText.split("\r\n")) {
    const colon = line.indexOf(":");
    const name = line.slice(0, colon).trim().toLowerCase();
    if (colon <= 0 || !BODY_TOKEN_PATTERN.test(name)) {
      throw new TypeError("multipart part header is malformed");
    }
    if (headers.has(name)) {
      if (anyHeaders && name !== "content-type") {
        continue;
      }
      throw new TypeError(`multipart part repeats header ${name}`);
    }
    headers.set(name, line.slice(colon + 1).trim());
  }
  return { headers, body: Uint8Array.from(encapsulation.subarray(separator + 4)) };
}

function parseMultipartPart(encapsulation: Uint8Array): MultipartPart {
  const { headers, body } = multipartPartHeaders(encapsulation);
  for (const name of headers.keys()) {
    if (name !== "content-disposition" && name !== "content-type") {
      throw new TypeError(`multipart part carries unsupported header ${name}`);
    }
  }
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
  return payload === "json" ? JSON.parse(text) : text;
}

// A nested part is split only where its descriptor declares nesting, at the boundary of its own Content-Type (RFC 2046 §5.1.1), which its sender chooses.
function decodeNestedPart(
  content: MultipartNestedDescriptor,
  label: string,
  contentType: string | undefined,
  body: Uint8Array,
): unknown {
  if (contentType === undefined) {
    throw new TypeError(`multipart part ${label} has no Content-Type`);
  }
  const actual = parseBodyMediaType(contentType);
  const declared = parseBodyMediaType(content.contentType.value);
  if (actual === null || declared === null || requestMediaScore(declared, actual, true) !== 2) {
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
  if (contentType === undefined) {
    throw new TypeError(`multipart part ${label} has no Content-Type`);
  }
  if (content.contentType.kind === "fixed") {
    const actual = parseBodyMediaType(contentType);
    const declared = parseBodyMediaType(content.contentType.value);
    // A part declared as a multipart media type is a nested multipart body, whose sender chooses its boundary.
    if (
      actual === null ||
      declared === null ||
      requestMediaScore(declared, actual, declared.type === "multipart") !== 2
    ) {
      throw new TypeError(`multipart part ${label} has the wrong Content-Type`);
    }
    return content.payload;
  }
  const selected = selectPartMedia(contentType, content.contentType);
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

// A part whose media mix text and bytes takes the payload of the declared media its Content-Type matches, a part with no Content-Type being `text/plain` (RFC 2046 §5.1), and arrives as its raw bytes when it matches none, which the handler's union always admits and which lose nothing the part carried.
function mixedPartPayload(
  contentType: string | undefined,
  admitted: readonly string[],
  payloads: readonly ("json" | "text" | "binary")[],
): "json" | "text" | "binary" {
  const actual = parseBodyMediaType(contentType ?? "text/plain");
  return (actual === null ? undefined : payloads[mixedPartMedia(actual, admitted)]) ?? "binary";
}

// The declared media a part mixing text and bytes is decoded under, as the client decodes a response part of the same kind: its own type and subtype whatever the parameters, since every media of one type and subtype takes the same payload, then a range of its type, then `*/*`, the first declared winning a tie; -1 when none matches.
function mixedPartMedia(actual: ParsedBodyMediaType, admitted: readonly string[]): number {
  let selected = -1;
  let selectedScore = -1;
  for (const [index, value] of admitted.entries()) {
    const declared = parseBodyMediaType(value);
    if (declared === null) {
      continue;
    }
    const score = mixedPartMediaScore(declared, actual);
    if (score > selectedScore) {
      selected = index;
      selectedScore = score;
    }
  }
  return selected;
}

function mixedPartMediaScore(declared: ParsedBodyMediaType, actual: ParsedBodyMediaType): number {
  if (declared.subtype !== "*") {
    return declared.type === actual.type && declared.subtype === actual.subtype ? 2 : -1;
  }
  if (declared.type === "*") {
    return 0;
  }
  return declared.type === actual.type ? 1 : -1;
}

function selectPartMedia(
  contentType: string,
  policy: { readonly admitted: readonly string[]; readonly callerBoundary?: readonly boolean[] },
): number {
  const actual = parseBodyMediaType(contentType);
  if (actual === null || actual.type === "*" || actual.subtype === "*") {
    throw new TypeError("multipart part Content-Type is not concrete");
  }
  const selected = matchPartMedia(actual, policy.admitted, policy.callerBoundary ?? []);
  if (selected < 0) {
    throw new TypeError("multipart part Content-Type matches no declared media type");
  }
  return selected;
}

// The declared media that matches a part's Content-Type most specifically, or -1 when none does; a media `callerBoundary` marks carries a multipart body whose sender chose its boundary, which takes no part in matching.
function matchPartMedia(
  actual: ParsedBodyMediaType,
  admitted: readonly string[],
  callerBoundary: readonly boolean[],
): number {
  let selected = -1;
  let selectedScore = -1;
  for (const [index, value] of admitted.entries()) {
    const declared = parseBodyMediaType(value);
    if (declared === null) {
      continue;
    }
    const score = requestMediaScore(declared, actual, callerBoundary.at(index) ?? false);
    if (score > selectedScore) {
      selected = index;
      selectedScore = score;
    }
  }
  return selected;
}

function parseBodyMediaType(input: string): ParsedBodyMediaType | null {
  const typeEnd = consumeBodyToken(input, 0);
  if (typeEnd === 0 || input[typeEnd] !== "/") {
    return null;
  }
  const subtypeStart = typeEnd + 1;
  const subtypeEnd = consumeBodyToken(input, subtypeStart);
  if (subtypeEnd === subtypeStart) {
    return null;
  }

  const parameters: [string, string][] = [];
  const parameterNames = new Set<string>();
  let index = subtypeEnd;
  while (index < input.length) {
    index = consumeBodyOws(input, index);
    if (index === input.length || input[index] !== ";") {
      return null;
    }
    index = consumeBodyOws(input, index + 1);
    const nameStart = index;
    index = consumeBodyToken(input, index);
    if (index === nameStart || input[index] !== "=") {
      return null;
    }
    const name = input.slice(nameStart, index).toLowerCase();
    index += 1;
    let value = "";
    const tokenEnd = consumeBodyToken(input, index);
    if (tokenEnd > index) {
      value = input.slice(index, tokenEnd);
      index = tokenEnd;
    } else {
      if (input[index] !== '"') {
        return null;
      }
      index += 1;
      let closed = false;
      while (index < input.length) {
        // charAt over [] because the loop condition already proves the index is in range, and it
        // types as string rather than string | undefined without adding a check that never fires.
        const character = input.charAt(index);
        if (character === '"') {
          closed = true;
          index += 1;
          break;
        }
        if (character === "\\") {
          index += 1;
          const escaped = input[index];
          if (escaped === undefined || !BODY_QUOTED_PAIR_PATTERN.test(escaped)) {
            return null;
          }
          value += escaped;
          index += 1;
        } else {
          if (!BODY_QDTEXT_PATTERN.test(character)) {
            return null;
          }
          value += character;
          index += 1;
        }
      }
      if (!closed) {
        return null;
      }
    }
    if (!BODY_SAFE_PARAMETER_VALUE_PATTERN.test(value) || parameterNames.has(name)) {
      return null;
    }
    parameterNames.add(name);
    parameters.push([name, name === "charset" ? value.toLowerCase() : value]);
  }
  parameters.sort(([left], [right]) => compareBodyAscii(left, right));
  return {
    type: input.slice(0, typeEnd).toLowerCase(),
    subtype: input.slice(subtypeStart, subtypeEnd).toLowerCase(),
    parameters,
  };
}

function consumeBodyToken(input: string, start: number): number {
  let index = start;
  // The length check runs first, so charAt is only ever asked for an in-range index — which matters
  // because `includes("")` is true for every string and would otherwise never terminate.
  while (index < input.length && BODY_TCHAR.includes(input.charAt(index))) {
    index += 1;
  }
  return index;
}

function consumeBodyOws(input: string, start: number): number {
  let index = start;
  while (input[index] === " " || input[index] === "\t") {
    index += 1;
  }
  return index;
}

function compareBodyAscii(left: string, right: string): number {
  const sharedLength = Math.min(left.length, right.length);
  for (let index = 0; index < sharedLength; index += 1) {
    const difference = left.charCodeAt(index) - right.charCodeAt(index);
    if (difference !== 0) {
      return difference;
    }
  }
  return left.length - right.length;
}

function serializeBodyMediaType(parsed: ParsedBodyMediaType): string {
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
  | { readonly kind: "json" | "text"; readonly shape: ParameterShape }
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
    ? decodeJson(text, descriptor.shape)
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
    return raw === MISSING ? MISSING : decodeJson(decodeComponent(raw), descriptor.shape);
  }
  if (descriptor.helper === "content-json-query") {
    if (descriptor.location === "cookie") {
      const raw = cookieValue(context, descriptor.name);
      return raw === MISSING ? MISSING : decodeJson(decodeComponent(raw), descriptor.shape);
    }
    const raw = singleQueryValue(
      queryPairs(context.request.url),
      descriptor.name,
      "query parameter",
    );
    return raw === MISSING ? MISSING : decodeJson(decodeComponent(raw), descriptor.shape);
  }
  if (descriptor.helper === "content-json-header") {
    const raw = context.request.headers.get(descriptor.name);
    return raw === null ? MISSING : decodeJson(raw, descriptor.shape);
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

function decodeJson(text: string, shape: ParameterShape): unknown {
  return validateJson(JSON.parse(text), shape);
}

function validateJson(value: unknown, shape: ParameterShape): unknown {
  if (shape.kind === "nullable") {
    return value === null ? null : validateJson(value, shape.value);
  }
  if (shape.kind === "union") {
    return decodeSingleCandidate(shape.variants, (variant) => validateJson(value, variant));
  }
  if (shape.kind === "intersection") {
    return decodeIntersection(shape.variants, (variant) => validateJson(value, variant));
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
    return value.map((item) => validateJson(item, shape.items));
  }
  if (!isRecord(value)) {
    throw new TypeError("JSON parameter is not an object");
  }
  const decoded: Record<string, unknown> = {};
  for (const [name, property] of Object.entries(shape.properties)) {
    if (Object.hasOwn(value, name)) {
      define(decoded, name, validateJson(value[name], property.shape));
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
    define(decoded, name, validateJson(item, additionalShape));
  }
  return decoded;
}

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function decodeSingleCandidate<T, R>(candidates: readonly T[], decode: (candidate: T) => R): R {
  // Held in a wrapper rather than as a bare R, because R may itself admit undefined and "no branch
  // accepted this" has to stay distinguishable from "a branch decoded it to undefined".
  let accepted: { readonly value: R } | undefined;
  for (const candidate of candidates) {
    let value: R;
    try {
      value = decode(candidate);
    } catch {
      continue;
    }
    if (accepted === undefined) {
      accepted = { value };
    } else if (!jsonEqual(value, accepted.value)) {
      throw new TypeError("parameter has more than one distinct declared decoding");
    }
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
  if (candidates.length === 0) {
    throw new TypeError("an empty intersection has no projection plan");
  }
  const decoded = candidates.map(decode);
  const first = decoded[0];
  if (decoded.some((candidate) => !jsonEqual(candidate, first))) {
    throw new TypeError("intersection branches produced distinct values");
  }
  return first;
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
