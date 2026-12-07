// How a multipart part whose schema admits both a value with a text form (a string, a number or a boolean) and an object or array is sent and received, shared by the client runtime and the MSW runtime so both sides agree on every vector. Expected values are hand-derived from the rule, never recorded from either implementation.
// Send: the part's media follows its value, never a caller's selection. A non-null object, an array included, is sent as `JSON.stringify` writes it under the part's JSON media; anything else is sent under its text media as the text `String(value)` writes, which takes a string unchanged, a finite number, a boolean or a bigint and refuses a non-finite number, `null` and `undefined`. Bytes (a `Blob`, an `ArrayBuffer` or a view of one) are refused rather than sent as JSON of what they are not.
// Receive: the part decodes under the one of its two media its Content-Type matches by type and subtype whatever the parameters, a part with no Content-Type being `text/plain` (RFC 7578 §4.4). Its JSON media parses the body as JSON, `null` included, whatever the scalar kind; its text media keeps the text, or converts it by the part's scalar kind where its text side admits no string. A Content-Type matching neither media is refused.

import type { ScalarPartKind } from "../serialize.ts";

export type ByValueMedia = { readonly text: string; readonly json: string };

export const PLAIN_OR_JSON = {
  text: "text/plain",
  json: "application/json",
} as const satisfies ByValueMedia;

export const CSV_OR_JSON = {
  text: "text/csv",
  json: "application/json",
} as const satisfies ByValueMedia;

export type ByValueSendAccepted = {
  readonly name: string;
  readonly media: ByValueMedia;
  readonly value: unknown;
  readonly contentType: string;
  readonly body: string;
};

// Why a value is refused, which each runtime words in its own message: `null` and `undefined` are refused as a part with no value before its media is chosen, `non-finite` by the text payload, and `bytes` by the media choice.
export type ByValueSendRefusal = "null" | "undefined" | "non-finite" | "bytes";

export type ByValueSendRefused = {
  readonly name: string;
  readonly value: unknown;
  readonly refusal: ByValueSendRefusal;
};

export type ByValueReceiveAccepted = {
  readonly media: ByValueMedia;
  readonly contentType: string | undefined;
  readonly body: string;
  readonly scalar?: ScalarPartKind;
  readonly value: unknown;
};

// Why a part is refused: `scalar` when its text is not the scalar its kind declares, `json` when its JSON media holds no JSON, and `media` when its Content-Type matches neither media.
export type ByValueReceiveRefusal = "scalar" | "json" | "media";

export type ByValueReceiveRefused = {
  readonly media: ByValueMedia;
  readonly contentType: string | undefined;
  readonly body: string;
  readonly scalar?: ScalarPartKind;
  readonly refusal: ByValueReceiveRefusal;
};

export const BY_VALUE_SEND_ACCEPTED: readonly ByValueSendAccepted[] = [
  { name: "5", media: PLAIN_OR_JSON, value: 5, contentType: "text/plain", body: "5" },
  // What `String(-0)` writes.
  { name: "-0", media: PLAIN_OR_JSON, value: -0, contentType: "text/plain", body: "0" },
  { name: "true", media: PLAIN_OR_JSON, value: true, contentType: "text/plain", body: "true" },
  { name: '"s"', media: PLAIN_OR_JSON, value: "s", contentType: "text/plain", body: "s" },
  // A string that reads as JSON is still a string, so it is text.
  {
    name: '"{\\"a\\":1}"',
    media: PLAIN_OR_JSON,
    value: '{"a":1}',
    contentType: "text/plain",
    body: '{"a":1}',
  },
  { name: "10n", media: PLAIN_OR_JSON, value: 10n, contentType: "text/plain", body: "10" },
  { name: "{}", media: PLAIN_OR_JSON, value: {}, contentType: "application/json", body: "{}" },
  {
    name: "{ a: 1 }",
    media: PLAIN_OR_JSON,
    value: { a: 1 },
    contentType: "application/json",
    body: '{"a":1}',
  },
  {
    name: '[1, "x"]',
    media: PLAIN_OR_JSON,
    value: [1, "x"],
    contentType: "application/json",
    body: '[1,"x"]',
  },
  { name: "[]", media: PLAIN_OR_JSON, value: [], contentType: "application/json", body: "[]" },
  {
    name: "{ a: null }",
    media: PLAIN_OR_JSON,
    value: { a: null },
    contentType: "application/json",
    body: '{"a":null}',
  },
  { name: "7 under text/csv", media: CSV_OR_JSON, value: 7, contentType: "text/csv", body: "7" },
  {
    name: "{ a: 1 } beside text/csv",
    media: CSV_OR_JSON,
    value: { a: 1 },
    contentType: "application/json",
    body: '{"a":1}',
  },
];

export const BY_VALUE_SEND_REFUSED: readonly ByValueSendRefused[] = [
  { name: "null", value: null, refusal: "null" },
  { name: "undefined", value: undefined, refusal: "undefined" },
  { name: "NaN", value: Number.NaN, refusal: "non-finite" },
  { name: "Infinity", value: Number.POSITIVE_INFINITY, refusal: "non-finite" },
  { name: "a Uint8Array", value: Uint8Array.of(0x7b, 0x7d), refusal: "bytes" },
  { name: "a Blob", value: new Blob(["{}"]), refusal: "bytes" },
  { name: "an ArrayBuffer", value: new ArrayBuffer(2), refusal: "bytes" },
  { name: "a DataView", value: new DataView(new ArrayBuffer(1)), refusal: "bytes" },
];

export const BY_VALUE_RECEIVE_ACCEPTED: readonly ByValueReceiveAccepted[] = [
  { media: PLAIN_OR_JSON, contentType: "text/plain", body: "5", scalar: "number", value: 5 },
  { media: PLAIN_OR_JSON, contentType: undefined, body: "5", scalar: "number", value: 5 },
  {
    media: PLAIN_OR_JSON,
    contentType: "text/plain; charset=utf-8",
    body: "5",
    scalar: "number",
    value: 5,
  },
  { media: PLAIN_OR_JSON, contentType: "application/json", body: "5", scalar: "number", value: 5 },
  {
    media: PLAIN_OR_JSON,
    contentType: "application/json",
    body: '{"a":1}',
    scalar: "number",
    value: { a: 1 },
  },
  {
    media: PLAIN_OR_JSON,
    contentType: "application/json",
    body: "null",
    scalar: "number",
    value: null,
  },
  {
    media: PLAIN_OR_JSON,
    contentType: "application/json",
    body: "[1]",
    scalar: "number",
    value: [1],
  },
  { media: PLAIN_OR_JSON, contentType: "text/plain", body: "true", scalar: "boolean", value: true },
  // A text side that admits a string keeps the text as it came.
  { media: PLAIN_OR_JSON, contentType: "text/plain", body: "abc", value: "abc" },
  { media: PLAIN_OR_JSON, contentType: "text/plain", body: '{"a":1}', value: '{"a":1}' },
  { media: CSV_OR_JSON, contentType: "text/csv", body: "7", scalar: "number", value: 7 },
];

export const BY_VALUE_RECEIVE_REFUSED: readonly ByValueReceiveRefused[] = [
  // JSON under the text media is text, which a number part cannot read.
  {
    media: PLAIN_OR_JSON,
    contentType: "text/plain",
    body: '{"a":1}',
    scalar: "number",
    refusal: "scalar",
  },
  // A text part never decodes to `null`.
  {
    media: PLAIN_OR_JSON,
    contentType: "text/plain",
    body: "null",
    scalar: "number",
    refusal: "scalar",
  },
  {
    media: PLAIN_OR_JSON,
    contentType: "application/json",
    body: "{",
    scalar: "number",
    refusal: "json",
  },
  { media: PLAIN_OR_JSON, contentType: "image/png", body: "5", scalar: "number", refusal: "media" },
  { media: PLAIN_OR_JSON, contentType: "text/html", body: "5", scalar: "number", refusal: "media" },
  // A part with no Content-Type is `text/plain`, which a `text/csv` part does not declare.
  { media: CSV_OR_JSON, contentType: undefined, body: "5", scalar: "number", refusal: "media" },
];
