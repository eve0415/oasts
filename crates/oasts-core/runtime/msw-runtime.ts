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

/**
 * Builds the response a resolver asked for.
 *
 * `payloads` maps each of the operation's declared content types onto how it is written. The kernel
 * is *told* rather than asked on purpose: it used to classify the content type itself, and its rule
 * drifted from the compiler's — a body typed as its declared schema was then written with
 * `String(...)` and reached the wire as `[object Object]`. Two copies of one rule is the defect;
 * deleting the copy is the fix, and it holds however the compiler's own rule changes.
 */
export function respondWith(
  status: number,
  contentType: string | null,
  body: unknown,
  payloads: Readonly<Record<string, ResponsePayloadKind>>,
): HttpResponse<never>;
export function respondWith(
  status: number,
  contentType: string | null,
  body: unknown,
  payloads: Readonly<Record<string, ResponsePayloadKind>>,
) {
  if (contentType === undefined || (contentType === null && body !== null)) {
    throw new TypeError("a no-payload response cannot carry contentType or body");
  }
  if (contentType === null) {
    return new HttpResponse(null, { status });
  }

  const payload = Object.hasOwn(payloads, contentType) ? payloads[contentType] : undefined;
  if (payload === undefined) {
    // Unreachable through the typed surface, which admits only declared content types. Untyped
    // JavaScript can still get here, and guessing would put the wrong bytes on the wire.
    throw new TypeError(`content type ${contentType} is not declared for this response`);
  }
  // A stream is handed to the Response constructor as-is: the resolver owns the framing (the
  // client runtime's SSE frame encoder is exported for exactly that), and cancellation and
  // mid-stream errors then propagate through the stream itself rather than through this call.
  const responseBody =
    payload === "stream"
      ? streamOf(body)
      : payload === "json"
        ? (JSON.stringify(body) ?? null)
        : payload === "binary"
          ? bytesOf(body)
          : payload === "text"
            ? String(body)
            : sequenceOf(body, payload);
  return new HttpResponse(responseBody, {
    status,
    headers: { "Content-Type": contentType },
  });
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
  return framedStream(body, SEQUENCE_FRAMES[payload]);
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

/**
 * The `event`, `id` and `retry` lines that precede an event's data, checked as the client encoder checks them.
 * The items here are untyped, so a member that is not a string or a number is refused too, where the typed client encoder never sees one.
 */
function sseFieldLines(event: object): string {
  let frame = "";
  if ("event" in event && event.event !== undefined) {
    frame += sseField("event", event.event);
  }
  if ("id" in event && event.id !== undefined) {
    frame += sseField("id", event.id);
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

function sseJsonFrame(value: unknown): string {
  const event = sseEventOf(value);
  const data = jsonText(event.data, "SSE event data is not JSON-serializable");
  return `${sseFieldLines(event)}data: ${data}\n\n`;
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
  const fields = sseFieldLines(event);
  let lines = "";
  for (const line of event.data.split("\n")) {
    lines += `data: ${line}\n`;
  }
  return `${fields}${lines}\n`;
}

const SEQUENCE_FRAMES = {
  "json-lines": (item: unknown): string =>
    `${jsonText(item, "sequence item is not JSON-serializable")}\n`,
  "json-seq": (item: unknown): string =>
    `\u001e${jsonText(item, "sequence item is not JSON-serializable")}\n`,
  "sse-json": sseJsonFrame,
  "sse-text": sseTextFrame,
} as const satisfies Record<SequentialPayloadKind, (item: unknown) => string>;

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

/** A media type's type and subtype, lowercased, and its parameters, sorted by name, with a `charset` value lowercased; RFC 9110 §8.3.1. */
export type ParsedMediaType = {
  readonly type: string;
  readonly subtype: string;
  readonly parameters: readonly (readonly [string, string])[];
};

const MEDIA_TCHAR = "!#$%&'*+-.^_`|~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const MEDIA_QUOTED_PAIR_PATTERN = /^[\t\x20-\x7e\x80-\xff]$/u;
const MEDIA_QDTEXT_PATTERN = /^[\t\x20-!#-[\]-~\x80-\xff]$/u;
const MEDIA_SAFE_PARAMETER_VALUE_PATTERN = /^[\t\x20-\x7e]*$/u;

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
