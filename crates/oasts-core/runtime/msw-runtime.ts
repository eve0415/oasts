// MSW handler kernel.
//
// Handlers mock the server side, so this module deliberately imports nothing from the client
// runtime — not the transport, not the result model, not a validation engine. `SourcePointer` and
// `ApplicationPath` are therefore re-declared here rather than imported from `result.ts`, and a
// drift test pins the two declarations structurally identical. The duplication is the price of
// letting the MSW artifact be consumed on its own, without the client artifact in the tree.

import { HttpResponse } from "msw";

export type SourcePointer = { readonly logicalSourceId: string; readonly jsonPointer: string };
export type ApplicationPath = readonly (string | number)[]; // empty array = the root value

type MediaKey = "contentType" | "body";
type CarriesMediaKey<T> = [Extract<keyof T, MediaKey>] extends [never] ? false : true;
export type NoPayloadGuard<T, NoPayloadMatch> = T extends { match: NoPayloadMatch }
  ? CarriesMediaKey<T> extends true
    ? { readonly __noPayloadResponseTakesNoContentTypeOrBody: never }
    : unknown
  : unknown;

/**
 * How a declared response media is written to the wire, as decided at generation time.
 *
 * The four sequential kinds frame an iterable of items: JSON Lines, an RFC 7464 JSON text sequence, and an event stream whose event data is written as JSON or as raw text.
 */
export type ResponsePayloadKind =
  | "json"
  | "text"
  | "binary"
  | "stream"
  | "json-lines"
  | "json-seq"
  | "sse-json"
  | "sse-text";

type SequentialPayloadKind = Exclude<ResponsePayloadKind, "json" | "text" | "binary" | "stream">;

// The scalar a multipart part carried as text holds, where its schema admits a number, a boolean or both and no string, or `never` where it admits only null or nothing, so no text converts: it applies to a text payload alone, never to a JSON or byte one or to part headers.
// A `|string` kind's schema admits strings too, but only a closed set of them, such as an `enum` or a `date-time`, so a text spelling the scalar is that scalar and any other text is a string, except the string literals its descriptor's `literals` lists, which keep their string reading.
// An `int64` kind's number is an int64 under the bigint integer representation, so it is the bigint its digits spell rather than the nearest double.
export type ScalarPartKind =
  | "number"
  | "boolean"
  | "number|boolean"
  | "never"
  | "number|string"
  | "boolean|string"
  | "number|boolean|string"
  | "int64"
  | "int64|boolean"
  | "int64|string"
  | "int64|boolean|string";

/** How one part of an OpenAPI 3.2 multipart response streamed by `itemSchema` is written, as the client writes a part of a request body encoded by position: how it is named, whether the resolver's item is a `{ body, contentType?, headers?, filename? }` wrapper, the part headers it carries, and how its body is serialized under which Content-Type. */
export type MultipartStreamPartDescriptor = {
  readonly naming:
    | { readonly kind: "unnamed" }
    | { readonly kind: "named"; readonly name: string }
    | { readonly kind: "caller" };
  readonly wrapper: boolean;
  readonly headers?: readonly { readonly name: string; readonly required: boolean }[];
  readonly filename?: boolean;
  readonly payload: "json" | "text" | "binary";
  // Index-aligned with a selected `contentType`'s `admitted`, where the resolver picks the media.
  readonly payloads?: readonly ("json" | "text" | "binary")[];
  readonly contentType:
    | { readonly kind: "none" }
    | { readonly kind: "fixed"; readonly value: string }
    | {
        readonly kind: "selected";
        readonly admitted: readonly string[];
        // Index-aligned with `admitted`: whether the resolver's bytes under that media are a multipart body of their own, whose boundary its `contentType` names.
        readonly callerBoundary?: readonly boolean[];
      }
    // A part whose schema admits both a value with a text form and an object or array: its media follows the resolver's item body, `json` for an object or array and `text` for anything else, and the resolver never selects it.
    | { readonly kind: "by-value"; readonly text: string; readonly json: string };
};

/** An OpenAPI 3.2 multipart response streamed by `itemSchema` (§4.14.3.1.1): one part per item the resolver returns, framed under a boundary chosen here and sent as `media`, the declared media type with any `boundary` left out, plus that boundary. */
export type MultipartStreamResponsePayload = {
  readonly kind: "multipart-stream";
  readonly media: string;
  readonly part: MultipartStreamPartDescriptor;
};

/** How one declared response media is written: a payload kind, or the description of a multipart stream's parts, which the kernel needs to frame them. */
export type ResponsePayload = ResponsePayloadKind | MultipartStreamResponsePayload;

// Declared on a method, as the client runtime's encoder hook is, so a codec naming the application type of the value it converts assigns where the kernel hands it what the resolver returned.
type ValueEncoderHost = {
  encode(value: unknown): unknown;
};

/** A codec emitted with the handler that converts a value an int64 reaches under the bigint integer representation into the one `JSON.stringify` writes, its bigints as raw JSON digits. */
export type ValueEncoder = ValueEncoderHost["encode"];

/**
 * The codecs a handler runs on what its resolver returns, by the declared response key the resolver names as `match`, then by content type.
 * Keyed by both because two statuses can declare one content type with different schemas; a JSON body is converted whole, each item of a JSON Lines or JSON text sequence body and each event's JSON data on its own, and each part of a multipart stream sent as JSON.
 */
export type ResponseEncoders = Readonly<Record<string, Readonly<Record<string, ValueEncoder>>>>;

function responseEncoder(
  encoders: ResponseEncoders | undefined,
  match: number | string | undefined,
  contentType: string,
): ValueEncoder | undefined {
  if (encoders === undefined || match === undefined) {
    return undefined;
  }
  const key = String(match);
  const byMedia = Object.hasOwn(encoders, key) ? encoders[key] : undefined;
  return byMedia !== undefined && Object.hasOwn(byMedia, contentType)
    ? byMedia[contentType]
    : undefined;
}

function encodedValue(value: unknown, encode: ValueEncoder | undefined): unknown {
  return encode === undefined ? value : encode(value);
}

/**
 * How one declared response header the resolver supplies is written, as decided at generation time from the way the client reads it back.
 *
 * `text` is written as the string its value spells, `list` as its items' texts joined by commas (the `simple` style, RFC 6570 §3.2.2), and `json` as the JSON text of its value, through `encode` where an int64 reaches it.
 */
export type ResponseHeaderDescriptor = {
  readonly name: string;
  readonly required: boolean;
  readonly kind: "text" | "list" | "json";
  readonly encode?: ValueEncoder;
};

/** The headers each declared response writes, by the declared response key the resolver names as `match`. */
export type ResponseHeaderDescriptors = Readonly<
  Record<string, readonly ResponseHeaderDescriptor[]>
>;

// JSON text is ASCII outside its strings, so escaping each code unit past `~` inside them keeps the value `JSON.parse` reads back while every character becomes a byte a header value can carry.
const NON_ASCII_JSON = /[\u{7f}-\u{10ffff}]/gu;

function asciiEscaped(character: string): string {
  let escaped = "";
  for (let index = 0; index < character.length; index += 1) {
    escaped += `\\u${character.charCodeAt(index).toString(16).padStart(4, "0")}`;
  }
  return escaped;
}

// An item the client splits back out of the list text must be non-empty and carry no comma, because the reader drops empty items; surrounding whitespace is refused for every text already.
const UNLISTABLE_HEADER_ITEM = /^$|,/u;

// `Headers` trims SP and HTAB around a value, so a text with either at an end would reach the client as another text.
const UNTRIMMED_HEADER_TEXT = /^[ \t]|[ \t]$/u;

// A header value is a byte sequence (RFC 9110 §5.5) that `Headers` refuses with CR, LF or NUL in it, and a code unit past U+00FF names no byte.
const UNWRITABLE_HEADER_TEXT = /[\r\n]|[\u{100}-\u{10ffff}]/u;

// Only the declared names are read, as own members, and in declaration order, as a multipart stream part's headers are, so nothing the resolver's object carries beyond them reaches the wire.
function responseHeaderLines(
  descriptors: ResponseHeaderDescriptors | undefined,
  match: number | string | undefined,
  supplied: unknown,
): [string, string][] {
  const key = String(match);
  const declared =
    descriptors !== undefined && Object.hasOwn(descriptors, key) ? descriptors[key] : undefined;
  if (declared === undefined) {
    return [];
  }
  if (supplied !== undefined && !isObject(supplied)) {
    throw new TypeError("response headers must be an object");
  }
  const values: Readonly<Record<PropertyKey, unknown>> = isObject(supplied) ? supplied : {};
  const lines: [string, string][] = [];
  for (const header of declared) {
    const value = Object.hasOwn(values, header.name) ? values[header.name] : undefined;
    if (value === undefined) {
      if (header.required) {
        throw new TypeError(`response is missing required header ${header.name}`);
      }
      continue;
    }
    lines.push([header.name, responseHeaderText(header, value)]);
  }
  return lines;
}

function responseHeaderText(header: ResponseHeaderDescriptor, value: unknown): string {
  if (header.kind === "json") {
    return jsonText(
      encodedValue(value, header.encode),
      `response header ${header.name} is not JSON-serializable`,
    ).replace(NON_ASCII_JSON, (character) => asciiEscaped(character));
  }
  if (header.kind === "text") {
    return scalarHeaderText(header.name, value);
  }
  if (!Array.isArray(value)) {
    throw new TypeError(`response header ${header.name} must be an array`);
  }
  const items: readonly unknown[] = value;
  return items
    .map((item) => {
      const text = scalarHeaderText(header.name, item);
      if (UNLISTABLE_HEADER_ITEM.test(text)) {
        throw new TypeError(
          `response header ${header.name} item ${JSON.stringify(text)} cannot be read back from a comma-separated list`,
        );
      }
      return text;
    })
    .join(",");
}

// No receiver reads `NaN` or an infinity back as the number it was, so neither is sent.
function scalarHeaderText(name: string, value: unknown): string {
  if (
    typeof value !== "string" &&
    typeof value !== "number" &&
    typeof value !== "boolean" &&
    typeof value !== "bigint"
  ) {
    throw new TypeError(`response header ${name} must be a string, number, boolean or bigint`);
  }
  if (typeof value === "number" && !Number.isFinite(value)) {
    throw new TypeError(`response header ${name} must be a finite number`);
  }
  const text = String(value);
  if (UNTRIMMED_HEADER_TEXT.test(text)) {
    throw new TypeError(`response header ${name} cannot start or end with a space or a tab`);
  }
  if (UNWRITABLE_HEADER_TEXT.test(text) || text.includes(SSE_NUL)) {
    throw new TypeError(
      `response header ${name} must not carry CR, LF, NUL or a character past U+00FF`,
    );
  }
  return text;
}

/**
 * Builds the response a resolver asked for.
 *
 * `payloads` maps each of the operation's declared content types onto how it is written. The kernel
 * is *told* rather than asked on purpose: it used to classify the content type itself, and its rule
 * drifted from the compiler's — a body typed as its declared schema was then written with
 * `String(...)` and reached the wire as `[object Object]`. Two copies of one rule is the defect;
 * deleting the copy is the fix, and it holds however the compiler's own rule changes.
 *
 * `encoders`, keyed by `match`, the declared response key the resolver named, converts what the resolver returned where an int64 reaches it, before it is written.
 *
 * `headers`, keyed by `match` too, lists the response headers that response declares, which are written from the resolver's `supplied` object beside the Content-Type the kernel sets.
 */
export function respondWith(
  status: number,
  contentType: string | null,
  body: unknown,
  payloads: Readonly<Record<string, ResponsePayload>>,
  encoders?: ResponseEncoders,
  match?: number | string,
  headers?: ResponseHeaderDescriptors,
  supplied?: unknown,
): HttpResponse<never>;
export function respondWith(
  status: number,
  contentType: string | null,
  body: unknown,
  payloads: Readonly<Record<string, ResponsePayload>>,
  encoders?: ResponseEncoders,
  match?: number | string,
  headers?: ResponseHeaderDescriptors,
  supplied?: unknown,
) {
  if (contentType === undefined || (contentType === null && body !== null)) {
    throw new TypeError("a no-payload response cannot carry contentType or body");
  }
  if (contentType === null) {
    return new HttpResponse(null, {
      status,
      headers: responseHeaderLines(headers, match, supplied),
    });
  }

  const payload = Object.hasOwn(payloads, contentType) ? payloads[contentType] : undefined;
  if (payload === undefined) {
    // Unreachable through the typed surface, which admits only declared content types. Untyped
    // JavaScript can still get here, and guessing would put the wrong bytes on the wire.
    throw new TypeError(`content type ${contentType} is not declared for this response`);
  }
  const headerLines = responseHeaderLines(headers, match, supplied);
  const encode = responseEncoder(encoders, match, contentType);
  if (typeof payload === "object") {
    const boundary = randomMultipartBoundary();
    return new HttpResponse(multipartStreamOf(body, payload.part, boundary, encode), {
      status,
      headers: [["Content-Type", `${payload.media}; boundary=${boundary}`], ...headerLines],
    });
  }
  // A stream is handed to the Response constructor as-is: the resolver owns the framing (the
  // client runtime's SSE frame encoder is exported for exactly that), and cancellation and
  // mid-stream errors then propagate through the stream itself rather than through this call.
  const responseBody =
    payload === "stream"
      ? streamOf(body)
      : payload === "json"
        ? (JSON.stringify(encodedValue(body, encode)) ?? null)
        : payload === "binary"
          ? bytesOf(body)
          : payload === "text"
            ? textOf(body)
            : sequenceOf(body, payload, encode);
  return new HttpResponse(responseBody, {
    status,
    headers: [["Content-Type", contentType], ...headerLines],
  });
}

// No receiver reads `NaN` or an infinity back as the number it was, so neither is sent.
function textOf(body: unknown): string {
  if (typeof body === "number" && !Number.isFinite(body)) {
    throw new TypeError("text body must be a finite number");
  }
  return String(body);
}

// No declared return type: a narrowed `Uint8Array` carries an `ArrayBufferLike` buffer, which is
// wider than the `BodyInit` annotation would admit even though every value returned here is one
// the Response constructor accepts. Inference keeps it honest without an assertion.
function bytesOf(body: unknown) {
  if (body instanceof Uint8Array || body instanceof ArrayBuffer) {
    return body;
  }
  if (body === null || body === undefined) {
    return null;
  }
  throw new TypeError("a binary response body must be bytes");
}

function streamOf(body: unknown): ReadableStream<Uint8Array> | null {
  if (body instanceof ReadableStream) {
    return body;
  }
  if (body === null || body === undefined) {
    return null;
  }
  throw new TypeError("a streaming response body must be a ReadableStream");
}

// The sequential framings below are this module's own copies of the client runtime's encoders, because this module imports nothing from it.
// One set of frozen vectors drives both copies, which is what keeps them writing the same bytes.
function sequenceOf(
  body: unknown,
  payload: SequentialPayloadKind,
  encode: ValueEncoder | undefined,
): ReadableStream<Uint8Array> | null {
  // Checked before iterability, because a stream is itself async-iterable: a stream is bytes the resolver already framed.
  if (body instanceof ReadableStream) {
    return body;
  }
  if (body === null || body === undefined) {
    return null;
  }
  if (!isItemIterable(body)) {
    throw new TypeError(
      "a sequential response body must be an iterable of items or a ReadableStream",
    );
  }
  const frame = SEQUENCE_FRAMES[payload];
  return framedStream(body, (item) => frame(item, encode));
}

function isItemIterable(value: unknown): value is AsyncIterable<unknown> | Iterable<unknown> {
  // `typeof` excludes a string, which is iterable but is never a sequence of items.
  return (
    typeof value === "object" &&
    value !== null &&
    // The framer takes the asynchronous iterator whenever the key is present, so the check follows the same choice.
    (Symbol.asyncIterator in value
      ? typeof value[Symbol.asyncIterator] === "function"
      : Symbol.iterator in value && typeof value[Symbol.iterator] === "function")
  );
}

function jsonText(value: unknown, message: string): string {
  const text = JSON.stringify(value);
  if (text === undefined) {
    throw new TypeError(message);
  }
  return text;
}

const SSE_UNFRAMABLE = /[\r\n]/u;
// A plain string rather than a character class: a NUL inside a regex literal is a lint error.
const SSE_NUL = "\u0000";

function sseField(name: "event" | "id", value: unknown): string {
  if (typeof value !== "string") {
    throw new TypeError(`SSE ${name} field must be a string`);
  }
  if (SSE_UNFRAMABLE.test(value) || (name === "id" && value.includes(SSE_NUL))) {
    throw new TypeError(`SSE ${name} field carries a character that cannot be framed`);
  }
  return `${name}: ${value}\n`;
}

// A text-data event's `id` is a string, or the scalar its item schema types it as, written as the text the client decodes back by that schema; no receiver reads `NaN` or an infinity back as the number it was.
function sseIdText(value: unknown): unknown {
  if (typeof value === "number" && !Number.isFinite(value)) {
    throw new TypeError("SSE id field must be a finite number");
  }
  if (typeof value === "number" || typeof value === "boolean" || typeof value === "bigint") {
    return String(value);
  }
  if (typeof value !== "string") {
    throw new TypeError("SSE id field must be a string, number, boolean or bigint");
  }
  return value;
}

/**
 * The `event`, `id` and `retry` lines that precede an event's data, checked as the client encoder checks them.
 * The items here are untyped, so a member that is not a string or a number is refused too, where the typed client encoder never sees one.
 * A text-data event's `id` may also be the scalar its item schema types it as (`scalarId`); a JSON-data event's is the string its envelope carries.
 */
function sseFieldLines(event: object, scalarId: boolean): string {
  let frame = "";
  if ("event" in event && event.event !== undefined) {
    frame += sseField("event", event.event);
  }
  if ("id" in event && event.id !== undefined) {
    frame += sseField("id", scalarId ? sseIdText(event.id) : event.id);
  }
  if ("retry" in event && event.retry !== undefined) {
    if (typeof event.retry !== "number" || !Number.isSafeInteger(event.retry) || event.retry < 0) {
      throw new TypeError("SSE retry field must be a non-negative safe integer");
    }
    frame += `retry: ${String(event.retry)}\n`;
  }
  return frame;
}

function sseEventOf(value: unknown): object & { readonly data: unknown } {
  if (typeof value !== "object" || value === null || !("data" in value)) {
    throw new TypeError("an SSE response item must be an event object with data");
  }
  return value;
}

function sseJsonFrame(value: unknown, encode: ValueEncoder | undefined): string {
  const event = sseEventOf(value);
  const data = jsonText(
    encodedValue(event.data, encode),
    "SSE event data is not JSON-serializable",
  );
  return `${sseFieldLines(event, false)}data: ${data}\n\n`;
}

function sseTextFrame(value: unknown): string {
  const event = sseEventOf(value);
  if (typeof event.data !== "string") {
    throw new TypeError("SSE text event data must be a string");
  }
  // A CR is a line terminator to the parser and would come back as an LF, so it cannot round-trip.
  if (event.data.includes("\r")) {
    throw new TypeError("SSE text data carries a CR, which cannot be framed");
  }
  const fields = sseFieldLines(event, true);
  let lines = "";
  for (const line of event.data.split("\n")) {
    lines += `data: ${line}\n`;
  }
  return `${fields}${lines}\n`;
}

// A text event's `data` is a string, so no codec converts it and its frame takes none.
const SEQUENCE_FRAMES = {
  "json-lines": (item: unknown, encode: ValueEncoder | undefined): string =>
    `${jsonText(encodedValue(item, encode), "sequence item is not JSON-serializable")}\n`,
  "json-seq": (item: unknown, encode: ValueEncoder | undefined): string =>
    `\u001e${jsonText(encodedValue(item, encode), "sequence item is not JSON-serializable")}\n`,
  "sse-json": sseJsonFrame,
  "sse-text": sseTextFrame,
} as const satisfies Record<
  SequentialPayloadKind,
  (item: unknown, encode: ValueEncoder | undefined) => string
>;

// A source that throws on close is reporting its own cleanup, so that failure never replaces the one being reported.
const IGNORE_SOURCE_CLOSE_FAILURE = (): void => {};

// `yield*` over a synchronous iterable forwards `return` to it, so cancelling closes a synchronous source as it closes an asynchronous one.
async function* fromSync(items: Iterable<unknown>): AsyncGenerator {
  yield* items;
}

function framedStream(
  items: AsyncIterable<unknown> | Iterable<unknown>,
  frame: (item: unknown) => string,
): ReadableStream<Uint8Array> {
  const encoder = new TextEncoder();
  const iterator = Symbol.asyncIterator in items ? items[Symbol.asyncIterator]() : fromSync(items);
  return new ReadableStream<Uint8Array>({
    async pull(controller) {
      const step = await iterator.next();
      if (step.done === true) {
        controller.close();
        return;
      }
      let text: string;
      try {
        text = frame(step.value);
      } catch (cause) {
        // Erroring the stream does not run `cancel`, so this is what returns the source.
        // Run inside a promise, so a `return` that throws synchronously or returns a non-promise cannot replace the failure either.
        await Promise.resolve()
          .then(() => iterator.return?.(cause))
          .catch(IGNORE_SOURCE_CLOSE_FAILURE);
        throw cause;
      }
      controller.enqueue(encoder.encode(text));
    },
    async cancel(reason: unknown) {
      await iterator.return?.(reason);
    },
  });
}

// The multipart stream framing below is this module's own copy of the client runtime's request part encoder, because this module imports nothing from it.
// One set of frozen vectors drives both copies, so for the same parts and boundary they write the same bytes, and the client's stream decoder reads them back.

const MULTIPART_ENCODER = new TextEncoder();
const MULTIPART_HEADER_NAME = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/u;

// 128 random bits, so a part's chance of carrying the boundary by accident is negligible; every part is still checked, since a part cannot be framed again once it is sent.
function randomMultipartBoundary(): string {
  let hex = "";
  for (const byte of crypto.getRandomValues(new Uint8Array(16))) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return `oxb-${hex}`;
}

// A `ReadableStream` of parts, read through its reader rather than its async iterator, which not every browser ships, as the client reads one for a request body.
// Each `next` reads one chunk as one part, closing the source cancels the stream with the reason, and a stream that errors fails the `next` that reads it.
// The reader is taken when the encoder takes the source's iterator, so a stream already locked fails the `respondWith` call that returns it.
function readableStreamParts(stream: ReadableStream<unknown>): AsyncIterable<unknown> {
  return {
    [Symbol.asyncIterator]: () => {
      const reader = stream.getReader();
      return {
        async next() {
          const step = await reader.read();
          return step.done ? { done: true, value: undefined } : { done: false, value: step.value };
        },
        async return(reason?: unknown) {
          // Not awaited: the stream may be one branch of a tee the caller made, whose cancel settles only once the other branch is cancelled too, so awaiting it would hold up the cancel or refusal that closes the source.
          void reader.cancel(reason).catch(IGNORE_SOURCE_CLOSE_FAILURE);
          return { done: true, value: undefined };
        },
      };
    },
  };
}

// Checked before iterability, because a stream and a byte array are themselves iterable.
// A `ReadableStream`'s chunks are parts this encoder frames, while bytes the resolver framed under a boundary of its own could not be sent under the one chosen here.
function multipartStreamOf(
  body: unknown,
  part: MultipartStreamPartDescriptor,
  boundary: string,
  encode: ValueEncoder | undefined,
): ReadableStream<Uint8Array> {
  if (body instanceof ReadableStream) {
    return encodeMultipartStreamResponse(readableStreamParts(body), part, boundary, encode);
  }
  if (ArrayBuffer.isView(body)) {
    throw new TypeError(
      "a multipart stream response body must be an iterable of parts, not bytes already framed, since its boundary is chosen here",
    );
  }
  if (!isItemIterable(body)) {
    throw new TypeError("a multipart stream response body must be an iterable of parts");
  }
  return encodeMultipartStreamResponse(body, part, boundary, encode);
}

/**
 * Frames each item as one part under `boundary`, written as `part` describes, taking an item from `items` only as the stream is read.
 * A part missing a required header, carrying a control character in a header value or the boundary anywhere, or an item that is not what `part` takes, errors the stream after the parts before it and closes the source; so do no items at all, since a multipart body carries at least one part (RFC 2046 §5.1.1).
 * `encode` converts each part body sent as JSON, where an int64 reaches the part.
 */
export function encodeMultipartStreamResponse(
  items: AsyncIterable<unknown> | Iterable<unknown>,
  part: MultipartStreamPartDescriptor,
  boundary: string,
  encode?: ValueEncoder,
): ReadableStream<Uint8Array> {
  const iterator = Symbol.asyncIterator in items ? items[Symbol.asyncIterator]() : fromSync(items);
  const marker = MULTIPART_ENCODER.encode(boundary);
  let framed = 0;
  return new ReadableStream<Uint8Array>(
    {
      async pull(controller) {
        const step = await iterator.next();
        if (step.done === true) {
          if (framed === 0) {
            throw new TypeError(
              "multipart stream response has no parts to send, and a multipart body needs at least one",
            );
          }
          // The delimiter after the last part is already on the wire, so `--` turns it into the close delimiter.
          controller.enqueue(MULTIPART_ENCODER.encode("--"));
          controller.close();
          return;
        }
        let encapsulated: Uint8Array;
        try {
          encapsulated = await encapsulatedStreamPart(part, step.value, framed, encode);
          if (bytesContain(encapsulated, marker)) {
            throw new TypeError(
              `multipart stream part ${framed} carries the boundary ${JSON.stringify(boundary)}, which would end it early`,
            );
          }
        } catch (cause) {
          // Erroring the stream does not run `cancel`, so this is what returns the source.
          // Run inside a promise, so a `return` that throws synchronously or returns a non-promise cannot replace the failure either.
          await Promise.resolve()
            .then(() => iterator.return?.(cause))
            .catch(IGNORE_SOURCE_CLOSE_FAILURE);
          throw cause;
        }
        // Each part goes out with the delimiter that ends it, so the receiver can take the part without waiting for the next one; the next chunk then begins with the line break that ends that delimiter's line.
        const opening = framed === 0 ? `--${boundary}\r\n` : "\r\n";
        controller.enqueue(
          concatBytes([
            MULTIPART_ENCODER.encode(opening),
            encapsulated,
            MULTIPART_ENCODER.encode(`\r\n--${boundary}`),
          ]),
        );
        framed += 1;
      },
      async cancel(reason: unknown) {
        await iterator.return?.(reason);
      },
    },
    // No read-ahead, so the first item is taken from the source only when the body is first read.
    { highWaterMark: 0 },
  );
}

function concatBytes(chunks: readonly Uint8Array[]): Uint8Array<ArrayBuffer> {
  let length = 0;
  for (const chunk of chunks) {
    length += chunk.length;
  }
  const joined = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.length;
  }
  return joined;
}

// The bare boundary anywhere in a part, as the client encoder checks, so a part that would end the body early, or open a delimiter of its own, is never sent.
function bytesContain(bytes: Uint8Array, candidate: Uint8Array): boolean {
  const lastStart = bytes.length - candidate.length;
  for (let start = 0; start <= lastStart; start += 1) {
    let matches = true;
    for (let offset = 0; offset < candidate.length; offset += 1) {
      if (bytes[start + offset] !== candidate[offset]) {
        matches = false;
        break;
      }
    }
    if (matches) {
      return true;
    }
  }
  return false;
}

function isObject(value: unknown): value is Readonly<Record<PropertyKey, unknown>> {
  return typeof value === "object" && value !== null;
}

// One item as its encapsulated part: the header lines, the blank line and the payload, as the client frames a part of a request body encoded by position.
async function encapsulatedStreamPart(
  part: MultipartStreamPartDescriptor,
  item: unknown,
  index: number,
  encode: ValueEncoder | undefined,
): Promise<Uint8Array> {
  if (item === null || item === undefined) {
    throw new TypeError(`multipart stream part ${index} cannot be null or undefined`);
  }
  const { name, value } = streamPartName(part.naming, item, index);
  let wrapper: Readonly<Record<PropertyKey, unknown>> | undefined;
  if (part.wrapper) {
    if (!isObject(value)) {
      throw new TypeError(`multipart stream part ${index} wrapper must be an object`);
    }
    wrapper = value;
  }
  const body = wrapper === undefined ? value : wrapper["body"];
  if (body === null || body === undefined) {
    throw new TypeError(`multipart stream part ${index} has no body`);
  }
  const suppliedFilename = wrapper?.["filename"];
  if (suppliedFilename !== undefined && typeof suppliedFilename !== "string") {
    throw new TypeError(`multipart stream part ${index} filename must be a string`);
  }
  // Narrowed by `typeof`, which a consumer compiling with strictNullChecks off still narrows by.
  const selectedFilename = typeof suppliedFilename === "string" ? suppliedFilename : undefined;
  const media = streamPartMedia(part, wrapper?.["contentType"], body, index);
  if (
    media.payload === "json" &&
    part.payloads?.includes("binary") === true &&
    (body instanceof Blob || body instanceof Uint8Array)
  ) {
    throw new TypeError(
      `multipart stream part ${index} takes bytes only under a byte media type, not under its JSON media type`,
    );
  }
  // A part sent as text keeps a bigint's digits as `String` writes them, so only a JSON payload converts.
  const payload = await streamPartPayload(
    media.payload,
    media.payload === "json" ? encodedValue(body, encode) : body,
    index,
  );
  const filename =
    part.filename === true
      ? (selectedFilename ?? (body instanceof File ? body.name : undefined))
      : undefined;
  const lines: string[] = [];
  if (name !== undefined) {
    let disposition = `Content-Disposition: form-data; name="${dispositionName(name, index)}"`;
    if (filename !== undefined) {
      disposition += `; filename="${dispositionFilename(filename)}"`;
    }
    lines.push(disposition);
  }
  if (media.contentType !== undefined) {
    lines.push(`Content-Type: ${media.contentType}`);
  }
  for (const [header, headerValue] of streamPartHeaders(part, wrapper?.["headers"], index)) {
    lines.push(headerLine(header, headerValue, index));
  }
  // A part with no header field is its blank line and its body (RFC 2046 §5.1.1).
  const head = lines.length === 0 ? "\r\n" : `${lines.join("\r\n")}\r\n\r\n`;
  return concatBytes([MULTIPART_ENCODER.encode(head), payload]);
}

// A part of array-modelled form data is an object with exactly one own enumerable member: its key is the part name, which a named part declares, and its value is what the part carries.
function streamPartName(
  naming: MultipartStreamPartDescriptor["naming"],
  item: unknown,
  index: number,
): { readonly name: string | undefined; readonly value: unknown } {
  if (naming.kind === "unnamed") {
    return { name: undefined, value: item };
  }
  if (!isObject(item)) {
    throw new TypeError(
      `multipart stream part ${index} must be an object with one member, which names the part`,
    );
  }
  const keys = Reflect.ownKeys(item).filter((key) =>
    Object.prototype.propertyIsEnumerable.call(item, key),
  );
  const [key] = keys;
  if (keys.length !== 1) {
    throw new TypeError(
      `multipart stream part ${index} must have exactly one member, which names the part; it has ${keys.length}`,
    );
  }
  if (typeof key !== "string") {
    throw new TypeError(
      `multipart stream part ${index} is keyed by a symbol, which cannot name a part`,
    );
  }
  if (naming.kind === "named" && key !== naming.name) {
    throw new TypeError(
      `multipart stream part ${index} must be named ${JSON.stringify(naming.name)}, not ${JSON.stringify(key)}`,
    );
  }
  return { name: key, value: item[key] };
}

// A part name is written into Content-Disposition as a quoted string, so it may hold no control character, C1 controls included, which would reach the wire as UTF-8.
function dispositionName(name: string, index: number): string {
  for (let offset = 0; offset < name.length; offset += 1) {
    const code = name.charCodeAt(offset);
    if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) {
      // The name is left out of the message, which would otherwise carry the control character itself.
      throw new TypeError(
        `multipart stream part ${index} has a name that contains a control character`,
      );
    }
  }
  return name.replaceAll("\\", "\\\\").replaceAll('"', '\\"');
}

// Every byte outside printable ASCII, and `%`, `"` and `\`, is percent-encoded, as the client writes a filename.
function dispositionFilename(filename: string): string {
  let encoded = "";
  for (const byte of MULTIPART_ENCODER.encode(filename)) {
    if (byte >= 0x20 && byte <= 0x7e && byte !== 0x25 && byte !== 0x22 && byte !== 0x5c) {
      encoded += String.fromCharCode(byte);
    } else {
      encoded += `%${byte.toString(16).toUpperCase().padStart(2, "0")}`;
    }
  }
  return encoded;
}

// A header value is written into the part's header block as is, so a line break or any other control character but a horizontal tab (RFC 9110 §5.5) would let it end the field and write another.
function headerLine(name: string, value: string, index: number): string {
  if (!MULTIPART_HEADER_NAME.test(name)) {
    throw new TypeError(
      `multipart stream part ${index} header name ${JSON.stringify(name)} is not a token`,
    );
  }
  for (let offset = 0; offset < value.length; offset += 1) {
    const code = value.charCodeAt(offset);
    if ((code < 0x20 && code !== 0x09) || code === 0x7f) {
      throw new TypeError(
        `multipart stream part ${index} header ${name} value contains a control character`,
      );
    }
  }
  return `${name}: ${value}`;
}

// The Content-Type a part is sent under and the payload its body is serialized as, from one media selection so the two never disagree.
function streamPartMedia(
  part: MultipartStreamPartDescriptor,
  selected: unknown,
  body: unknown,
  index: number,
): { readonly contentType: string | undefined; readonly payload: "json" | "text" | "binary" } {
  if (part.contentType.kind === "none") {
    return { contentType: undefined, payload: part.payload };
  }
  if (part.contentType.kind === "by-value") {
    return byValueStreamMedia(part.contentType, body, index);
  }
  if (part.contentType.kind === "fixed") {
    return { contentType: part.contentType.value, payload: part.payload };
  }
  const chosen = selectedStreamMedia(selected, part.contentType, index);
  const payload = part.payloads === undefined ? part.payload : part.payloads[chosen.index];
  if (payload === undefined) {
    throw new TypeError(
      `multipart stream part ${index} has no payload kind for the selected media type`,
    );
  }
  return { contentType: chosen.concrete, payload };
}

// A part sent by its value's media writes an object or array, a non-null one, as JSON under its JSON media and anything else under its text media, where the text payload refuses what has no text form, as the client sends such a part. Bytes have neither form, and JSON would write them as an object of their indices, so they are refused rather than sent as data they do not carry.
function byValueStreamMedia(
  policy: { readonly text: string; readonly json: string },
  body: unknown,
  index: number,
): { readonly contentType: string; readonly payload: "json" | "text" } {
  if (body instanceof Blob || body instanceof ArrayBuffer || ArrayBuffer.isView(body)) {
    throw new TypeError(
      `multipart stream part ${index} takes no bytes, since it is sent as text or JSON by its value`,
    );
  }
  return typeof body === "object" && body !== null
    ? { contentType: policy.json, payload: "json" }
    : { contentType: policy.text, payload: "text" };
}

// The admitted media a resolver's `contentType` names, matched as the client matches a caller's: an admitted media of the same type, subtype and parameters, then a range of its type, then `*/*`, the first admitted winning within each.
// A media whose resolver frames a multipart body of its own, a concrete one marked `callerBoundary` or a `multipart/*` type matched by a range or `*/*`, needs the boundary of that body, one RFC 2046 §5.1.1 allows, as the client needs it of a caller's part.
function selectedStreamMedia(
  selected: unknown,
  policy: { readonly admitted: readonly string[]; readonly callerBoundary?: readonly boolean[] },
  index: number,
): { readonly concrete: string; readonly index: number } {
  if (typeof selected !== "string") {
    throw new TypeError(`multipart stream part ${index} requires a contentType selection`);
  }
  const actual = parseMediaType(selected);
  if (actual === null || actual.type === "*" || actual.subtype === "*") {
    throw new TypeError(
      `multipart stream part ${index} contentType must be a well-formed concrete media type`,
    );
  }
  const callerBoundary = policy.callerBoundary ?? [];
  for (const tier of ["exact", "range", "any"] as const) {
    for (const [position, value] of policy.admitted.entries()) {
      const declared = parseMediaType(value);
      if (
        declared === null ||
        !mediaMatches(tier, declared, actual, callerBoundary.at(position) === true)
      ) {
        continue;
      }
      if (
        (callerBoundary.at(position) === true ||
          (tier !== "exact" && actual.type === "multipart")) &&
        !validMultipartBoundary(
          actual.parameters.find(([parameter]) => parameter === "boundary")?.[1] ?? "",
        )
      ) {
        throw new TypeError(
          `multipart stream part ${index} contentType must name a valid boundary of the multipart body it carries`,
        );
      }
      return { concrete: serializeWireMediaType(actual), index: position };
    }
  }
  throw new TypeError(
    `multipart stream part ${index} contentType does not match an admitted media type`,
  );
}

function mediaMatches(
  tier: "exact" | "range" | "any",
  declared: ParsedMediaType,
  actual: ParsedMediaType,
  callerBoundary: boolean,
): boolean {
  if (tier === "any") {
    return declared.type === "*" && declared.subtype === "*" && declared.parameters.length === 0;
  }
  if (tier === "range") {
    return (
      declared.type === actual.type && declared.subtype === "*" && declared.parameters.length === 0
    );
  }
  // The resolver frames a body that carries a multipart body of its own, so its boundary takes no part in matching.
  const parameters = (parsed: ParsedMediaType) =>
    callerBoundary ? parsed.parameters.filter(([name]) => name !== "boundary") : parsed.parameters;
  const left = parameters(declared);
  const right = parameters(actual);
  return (
    declared.type === actual.type &&
    declared.subtype === actual.subtype &&
    left.length === right.length &&
    left.every(([name, value], position) => {
      const other = right[position];
      return other !== undefined && other[0] === name && other[1] === value;
    })
  );
}

async function streamPartPayload(
  payload: "json" | "text" | "binary",
  body: unknown,
  index: number,
): Promise<Uint8Array> {
  if (payload === "binary") {
    if (body instanceof Uint8Array) {
      return body;
    }
    if (body instanceof ArrayBuffer) {
      return new Uint8Array(body);
    }
    if (body instanceof Blob) {
      return new Uint8Array(await body.arrayBuffer());
    }
    throw new TypeError(`multipart stream part ${index} must be bytes`);
  }
  if (payload === "text") {
    // No receiver reads `NaN` or an infinity back as the number it was, so neither is sent.
    if (typeof body === "number" && !Number.isFinite(body)) {
      throw new TypeError(`multipart stream part ${index} must be a finite number`);
    }
    if (
      typeof body !== "string" &&
      typeof body !== "number" &&
      typeof body !== "boolean" &&
      typeof body !== "bigint"
    ) {
      throw new TypeError(
        `multipart stream part ${index} must be a string, number, boolean or bigint`,
      );
    }
    return MULTIPART_ENCODER.encode(String(body));
  }
  return MULTIPART_ENCODER.encode(
    jsonText(body, `multipart stream part ${index} is not JSON-serializable`),
  );
}

// Only the declared names are read, as own members, and in declaration order, so nothing the resolver's object carries beyond them reaches the wire.
function streamPartHeaders(
  part: MultipartStreamPartDescriptor,
  supplied: unknown,
  index: number,
): readonly (readonly [string, string])[] {
  const declared = part.headers ?? [];
  if (declared.length === 0) {
    return [];
  }
  if (supplied !== undefined && !isObject(supplied)) {
    throw new TypeError(`multipart stream part ${index} headers must be an object`);
  }
  const headers: Readonly<Record<PropertyKey, unknown>> = isObject(supplied) ? supplied : {};
  const lines: (readonly [string, string])[] = [];
  for (const header of declared) {
    const value = Object.hasOwn(headers, header.name) ? headers[header.name] : undefined;
    if (value === undefined) {
      if (header.required) {
        throw new TypeError(
          `multipart stream part ${index} is missing required header ${header.name}`,
        );
      }
      continue;
    }
    if (
      typeof value !== "string" &&
      typeof value !== "number" &&
      typeof value !== "boolean" &&
      typeof value !== "bigint"
    ) {
      throw new TypeError(
        `multipart stream part ${index} header ${header.name} must be a string, number, boolean or bigint`,
      );
    }
    if (typeof value === "number" && !Number.isFinite(value)) {
      throw new TypeError(
        `multipart stream part ${index} header ${header.name} must be a finite number`,
      );
    }
    lines.push([header.name, String(value)]);
  }
  return lines;
}

/** A media type's type and subtype, lowercased, and its parameters, sorted by name, with a `charset` value lowercased; RFC 9110 §8.3.1. */
export type ParsedMediaType = {
  readonly type: string;
  readonly subtype: string;
  readonly parameters: readonly (readonly [string, string])[];
};

const MEDIA_TCHAR = "!#$%&'*+-.^_`|~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const MEDIA_TOKEN_PATTERN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/u;
const MEDIA_QUOTED_PAIR_PATTERN = /^[\t\x20-\x7e\x80-\xff]$/u;
const MEDIA_QDTEXT_PATTERN = /^[\t\x20-!#-[\]-~\x80-\xff]$/u;
const MEDIA_SAFE_PARAMETER_VALUE_PATTERN = /^[\t\x20-\x7e]*$/u;

/** Whether `boundary` is one RFC 2046 §5.1.1 allows: 1 to 70 characters from `bchars` (digits, ASCII letters, space and `'()+_,-./:=?`), not ending in a space, read after any quoting is undone. */
export function validMultipartBoundary(boundary: string): boolean {
  return (
    boundary.length > 0 &&
    boundary.length <= 70 &&
    /^[0-9A-Za-z'()+_,\-./:=? ]+$/u.test(boundary) &&
    !boundary.endsWith(" ")
  );
}

/** Parses a media type as RFC 9110 §8.3.1 writes one, or returns `null` for anything else, a repeated parameter or a value with a control character included. */
export function parseMediaType(input: string): ParsedMediaType | null {
  const typeEnd = consumeMediaToken(input, 0);
  if (typeEnd === 0 || input[typeEnd] !== "/") {
    return null;
  }
  const subtypeStart = typeEnd + 1;
  const subtypeEnd = consumeMediaToken(input, subtypeStart);
  if (subtypeEnd === subtypeStart) {
    return null;
  }

  const parameters: [string, string][] = [];
  const parameterNames = new Set<string>();
  let index = subtypeEnd;
  while (index < input.length) {
    index = consumeMediaOws(input, index);
    if (index === input.length || input[index] !== ";") {
      return null;
    }
    index = consumeMediaOws(input, index + 1);
    // RFC 9110 §5.6.6 makes the parameter in each `;` slot optional, so an empty slot, trailing or between two others, is skipped.
    if (index === input.length || input[index] === ";") {
      continue;
    }
    const nameStart = index;
    index = consumeMediaToken(input, index);
    if (index === nameStart || input[index] !== "=") {
      return null;
    }
    const name = input.slice(nameStart, index).toLowerCase();
    index += 1;
    let value = "";
    const tokenEnd = consumeMediaToken(input, index);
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
          if (escaped === undefined || !MEDIA_QUOTED_PAIR_PATTERN.test(escaped)) {
            return null;
          }
          value += escaped;
          index += 1;
        } else {
          if (!MEDIA_QDTEXT_PATTERN.test(character)) {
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
    if (!MEDIA_SAFE_PARAMETER_VALUE_PATTERN.test(value) || parameterNames.has(name)) {
      return null;
    }
    parameterNames.add(name);
    parameters.push([name, name === "charset" ? value.toLowerCase() : value]);
  }
  parameters.sort(([left], [right]) => compareMediaAscii(left, right));
  return {
    type: input.slice(0, typeEnd).toLowerCase(),
    subtype: input.slice(subtypeStart, subtypeEnd).toLowerCase(),
    parameters,
  };
}

function consumeMediaToken(input: string, start: number): number {
  let index = start;
  // The length check runs first, so charAt is only ever asked for an in-range index — which matters
  // because `includes("")` is true for every string and would otherwise never terminate.
  while (index < input.length && MEDIA_TCHAR.includes(input.charAt(index))) {
    index += 1;
  }
  return index;
}

function consumeMediaOws(input: string, start: number): number {
  let index = start;
  while (input[index] === " " || input[index] === "\t") {
    index += 1;
  }
  return index;
}

function compareMediaAscii(left: string, right: string): number {
  const sharedLength = Math.min(left.length, right.length);
  for (let index = 0; index < sharedLength; index += 1) {
    const difference = left.charCodeAt(index) - right.charCodeAt(index);
    if (difference !== 0) {
      return difference;
    }
  }
  return left.length - right.length;
}

// The `; `-spaced form the client writes onto the wire, quoting a value that is not a token.
function serializeWireMediaType(parsed: ParsedMediaType): string {
  let serialized = `${parsed.type}/${parsed.subtype}`;
  for (const [name, value] of parsed.parameters) {
    const emitted = MEDIA_TOKEN_PATTERN.test(value)
      ? value
      : `"${value.replaceAll("\\", "\\\\").replaceAll('"', '\\"')}"`;
    serialized += `; ${name}=${emitted}`;
  }
  return serialized;
}

/**
 * The ways a real `Request` can fail to project onto the declared operation input.
 *
 * Each value names one class: an undecodable path, query, header or cookie value; a missing or
 * mismatched `Content-Type`; a malformed JSON, text or binary body; malformed multipart framing or
 * parts; and an absent body where the document requires one.
 */
export type HandlerErrorCode =
  | "parameter-decode"
  | "content-type-mismatch"
  | "body-decode"
  | "multipart-decode"
  | "body-missing";

/**
 * Raised when a request cannot be projected onto the operation's typed input.
 *
 * It never synthesizes an HTTP response. A handler that answered a malformed request with a
 * plausible-looking mock would hide the defect precisely where a test is meant to reveal it, so the
 * handler invocation rejects instead and the typed resolver is never called.
 */
export class OastsHandlerError extends Error {
  override readonly name: "OastsHandlerError" = "OastsHandlerError";
  readonly code: HandlerErrorCode;
  readonly sourcePointer: SourcePointer;
  /** Null when no value path exists, as for a content-type mismatch. */
  readonly applicationPath: ApplicationPath | null;
  override readonly cause: unknown;

  constructor(fields: {
    code: HandlerErrorCode;
    sourcePointer: SourcePointer;
    applicationPath: ApplicationPath | null;
    cause: unknown;
  }) {
    super();
    this.code = fields.code;
    this.sourcePointer = fields.sourcePointer;
    this.applicationPath = fields.applicationPath;
    this.cause = fields.cause;
  }
}
