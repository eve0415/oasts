// How a multipart part carried as text converts to and from the scalar its schema admits, shared by the client runtime and the MSW runtime so both sides agree on every text. Expected values are hand-derived from the rule, never recorded from either implementation.
// Receive: a `boolean` part is exactly `true` or `false`; a `number` part is a text matching the JSON number token (RFC 8259 §6, `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?`) with nothing around it, converted to the nearest double, which must be finite; a `number|boolean` part tries the number rule, then the boolean one. The text `null` is refused whatever the part's nullability, and a `never` part, whose schema admits only null or nothing, refuses every text.
// Send: a text part body is written with `String(value)`, a string unchanged and a bigint as its digits; a non-finite number and `null` are refused.
// Compare every expected number with `Object.is`, which tells `-0` from `0`.

import type { ScalarPartKind } from "../serialize.ts";

export type ScalarReceiveAccepted = {
  readonly kind: ScalarPartKind;
  readonly text: string;
  readonly value: number | boolean;
};

export type ScalarReceiveRefused = {
  readonly kind: ScalarPartKind;
  readonly text: string;
};

// A refused text of a part whose schema admits no value a text part decodes to.
export type ScalarReceiveNever = {
  readonly kind: "never";
  readonly text: string;
};

export type ScalarSendAccepted = {
  readonly value: string | number | boolean | bigint;
  readonly text: string;
};

export type ScalarSendRefused = {
  readonly value: number | null;
};

export const SCALAR_RECEIVE_ACCEPTED: readonly ScalarReceiveAccepted[] = [
  { kind: "number", text: "0", value: 0 },
  { kind: "number", text: "-0", value: -0 },
  { kind: "number", text: "1", value: 1 },
  { kind: "number", text: "-1", value: -1 },
  { kind: "number", text: "1.0", value: 1 },
  { kind: "number", text: "1.5", value: 1.5 },
  { kind: "number", text: "1e3", value: 1000 },
  { kind: "number", text: "1E3", value: 1000 },
  { kind: "number", text: "1e+3", value: 1000 },
  { kind: "number", text: "1e-3", value: 0.001 },
  { kind: "number", text: "-1.25e-2", value: -0.0125 },
  // What `String(1e21)` writes.
  { kind: "number", text: "1e+21", value: 1e21 },
  // One past 2^53 has no double of its own and rounds to the nearest one, 2^53.
  { kind: "number", text: "9007199254740993", value: 9007199254740992 },
  { kind: "number", text: "0.1", value: 0.1 },
  { kind: "boolean", text: "true", value: true },
  { kind: "boolean", text: "false", value: false },
  { kind: "number|boolean", text: "1", value: 1 },
  { kind: "number|boolean", text: "-0", value: -0 },
  { kind: "number|boolean", text: "1.5", value: 1.5 },
  { kind: "number|boolean", text: "true", value: true },
  { kind: "number|boolean", text: "false", value: false },
];

export const SCALAR_RECEIVE_REFUSED: readonly ScalarReceiveRefused[] = [
  { kind: "number", text: "007" },
  { kind: "number", text: "01" },
  { kind: "number", text: "+1" },
  { kind: "number", text: "0x10" },
  { kind: "number", text: "" },
  { kind: "number", text: " 1" },
  { kind: "number", text: "1 " },
  { kind: "number", text: "1." },
  { kind: "number", text: ".5" },
  { kind: "number", text: "1e" },
  { kind: "number", text: "1e+" },
  { kind: "number", text: "NaN" },
  { kind: "number", text: "Infinity" },
  { kind: "number", text: "-Infinity" },
  // Matches the token but overflows to Infinity.
  { kind: "number", text: "1e400" },
  { kind: "number", text: "true" },
  { kind: "number", text: "null" },
  { kind: "boolean", text: "True" },
  { kind: "boolean", text: "TRUE" },
  { kind: "boolean", text: "1" },
  { kind: "boolean", text: "0" },
  { kind: "boolean", text: "" },
  { kind: "boolean", text: " true" },
  { kind: "boolean", text: "true " },
  { kind: "boolean", text: "null" },
  { kind: "number|boolean", text: "null" },
  { kind: "number|boolean", text: "abc" },
  { kind: "number|boolean", text: "" },
  { kind: "number|boolean", text: "007" },
  { kind: "number|boolean", text: "True" },
  { kind: "number|boolean", text: "1e400" },
];

export const SCALAR_RECEIVE_NEVER: readonly ScalarReceiveNever[] = [
  { kind: "never", text: "null" },
  { kind: "never", text: "" },
  { kind: "never", text: "x" },
  { kind: "never", text: "0" },
  { kind: "never", text: "true" },
];

export const SCALAR_SEND_ACCEPTED: readonly ScalarSendAccepted[] = [
  { value: 0, text: "0" },
  // `String(-0)` drops the sign.
  { value: -0, text: "0" },
  { value: -1, text: "-1" },
  { value: 1.5, text: "1.5" },
  { value: 1e21, text: "1e+21" },
  { value: 1e-7, text: "1e-7" },
  { value: true, text: "true" },
  { value: false, text: "false" },
  { value: 9007199254740993n, text: "9007199254740993" },
  { value: "abc", text: "abc" },
  { value: "", text: "" },
  { value: " 007 ", text: " 007 " },
  { value: "null", text: "null" },
];

export const SCALAR_SEND_REFUSED: readonly ScalarSendRefused[] = [
  { value: Number.NaN },
  { value: Number.POSITIVE_INFINITY },
  { value: Number.NEGATIVE_INFINITY },
  { value: null },
];
