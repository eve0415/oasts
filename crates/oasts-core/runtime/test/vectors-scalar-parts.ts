// How a multipart part carried as text converts to and from the scalar its schema admits, shared by the client runtime and the MSW runtime so both sides agree on every text. Expected values are hand-derived from the rule, never recorded from either implementation.
// Receive: a `boolean` part is exactly `true` or `false`; a `number` part is a text matching the JSON number token (RFC 8259 §6, `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?`) with nothing around it, converted to the nearest double, which must be finite; a `number|boolean` part tries the number rule, then the boolean one. The text `null` is refused whatever the part's nullability, and a `never` part, whose schema admits only null or nothing, refuses every text.
// An `int64` part, whose number is an int64 under the bigint integer representation, reads a text matching the integers of that token, `-?(0|[1-9][0-9]*)`, as the bigint its digits spell, with no range check, and the `int64` composites read it in place of the number rule.
// A `|string` part, whose schema admits strings from a closed set beside its scalar, keeps a text listed in its `literals` as that string, then tries its scalar rules as above, and keeps any other text but `null` as a string, so a number token that overflows is a string there rather than refused.
// Send: a text part body is written with `String(value)`, a string unchanged and a bigint as its digits; a non-finite number and `null` are refused.
// Compare every expected number with `Object.is`, which tells `-0` from `0`.

import type { ScalarPartKind } from "../serialize.ts";

export type ScalarReceiveAccepted = {
  readonly kind: ScalarPartKind;
  readonly literals?: readonly string[];
  readonly text: string;
  readonly value: number | bigint | boolean | string;
};

export type ScalarReceiveRefused = {
  readonly kind: ScalarPartKind;
  readonly literals?: readonly string[];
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

// A receive vector's kind as a test name reads it, with the literals it keeps as strings.
export function vectorKind(vector: ScalarReceiveRefused): string {
  return vector.literals === undefined
    ? vector.kind
    : `${vector.kind} keeping ${JSON.stringify(vector.literals)}`;
}

// A decoded value as a test name reads it, telling a string from the number it spells and `-0` from `0`.
export function vectorValue(value: number | bigint | boolean | string): string {
  if (typeof value === "string") {
    return JSON.stringify(value);
  }
  if (typeof value === "bigint") {
    return `${value}n`;
  }
  return Object.is(value, -0) ? "-0" : String(value);
}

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
  { kind: "number|string", text: "5", value: 5 },
  { kind: "number|string", text: "-0", value: -0 },
  { kind: "number|string", text: "1.5", value: 1.5 },
  { kind: "number|string", text: "auto", value: "auto" },
  // Three characters, the JSON string `"5"`, which spells no number.
  { kind: "number|string", text: '"5"', value: '"5"' },
  { kind: "number|string", text: "007", value: "007" },
  { kind: "number|string", text: " 5", value: " 5" },
  { kind: "number|string", text: "", value: "" },
  // Matches the token but overflows to Infinity, so it is no number.
  { kind: "number|string", text: "1e400", value: "1e400" },
  // No boolean side, so `true` is a string.
  { kind: "number|string", text: "true", value: "true" },
  { kind: "number|string", literals: ["5"], text: "5", value: "5" },
  { kind: "number|string", literals: ["5"], text: "7", value: 7 },
  { kind: "number|string", literals: ["5"], text: "5.0", value: 5 },
  { kind: "number|string", literals: ["null"], text: "null", value: "null" },
  { kind: "number|string", literals: ["5", "null"], text: "5", value: "5" },
  { kind: "number|string", literals: ["5", "null"], text: "null", value: "null" },
  { kind: "boolean|string", text: "true", value: true },
  { kind: "boolean|string", text: "false", value: false },
  { kind: "boolean|string", text: "True", value: "True" },
  { kind: "boolean|string", text: "1", value: "1" },
  { kind: "boolean|string", text: "off", value: "off" },
  { kind: "boolean|string", literals: ["true"], text: "true", value: "true" },
  { kind: "boolean|string", literals: ["true"], text: "false", value: false },
  { kind: "number|boolean|string", text: "1", value: 1 },
  { kind: "number|boolean|string", text: "true", value: true },
  { kind: "number|boolean|string", text: "auto", value: "auto" },
  { kind: "number|boolean|string", text: "1e400", value: "1e400" },
  { kind: "number|boolean|string", literals: ["1", "false"], text: "1", value: "1" },
  { kind: "number|boolean|string", literals: ["1", "false"], text: "false", value: "false" },
  { kind: "number|boolean|string", literals: ["1", "false"], text: "2", value: 2 },
  { kind: "number|boolean|string", literals: ["1", "false"], text: "true", value: true },
  { kind: "int64", text: "0", value: 0n },
  // A bigint has no negative zero.
  { kind: "int64", text: "-0", value: 0n },
  { kind: "int64", text: "-1", value: -1n },
  // One past 2^53, which a double rounds to 2^53.
  { kind: "int64", text: "9007199254740993", value: 9007199254740993n },
  { kind: "int64", text: "-9223372036854775808", value: -9223372036854775808n },
  // One past the int64 range: no decoder checks the range, as a JSON body's int64 does not.
  { kind: "int64", text: "9223372036854775808", value: 9223372036854775808n },
  { kind: "int64|boolean", text: "9007199254740993", value: 9007199254740993n },
  { kind: "int64|boolean", text: "true", value: true },
  { kind: "int64|boolean", text: "false", value: false },
  { kind: "int64|string", text: "9007199254740993", value: 9007199254740993n },
  { kind: "int64|string", text: "auto", value: "auto" },
  // Texts that spell no int64 are strings beside a closed string set, as a text that spells no number is beside a number.
  { kind: "int64|string", text: "1.5", value: "1.5" },
  { kind: "int64|string", text: "1e3", value: "1e3" },
  { kind: "int64|string", text: "007", value: "007" },
  { kind: "int64|string", text: "+1", value: "+1" },
  { kind: "int64|string", text: " 1 ", value: " 1 " },
  { kind: "int64|string", text: "0x1f", value: "0x1f" },
  { kind: "int64|string", text: "", value: "" },
  { kind: "int64|string", text: "true", value: "true" },
  { kind: "int64|string", literals: ["5"], text: "5", value: "5" },
  { kind: "int64|string", literals: ["5"], text: "7", value: 7n },
  { kind: "int64|string", literals: ["null"], text: "null", value: "null" },
  { kind: "int64|boolean|string", text: "9007199254740993", value: 9007199254740993n },
  { kind: "int64|boolean|string", text: "true", value: true },
  { kind: "int64|boolean|string", text: "auto", value: "auto" },
  { kind: "int64|boolean|string", text: "1.5", value: "1.5" },
  { kind: "int64|boolean|string", literals: ["1", "false"], text: "1", value: "1" },
  { kind: "int64|boolean|string", literals: ["1", "false"], text: "false", value: "false" },
  { kind: "int64|boolean|string", literals: ["1", "false"], text: "2", value: 2n },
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
  { kind: "number|string", text: "null" },
  { kind: "number|string", literals: ["5"], text: "null" },
  { kind: "boolean|string", text: "null" },
  { kind: "boolean|string", literals: ["true"], text: "null" },
  { kind: "number|boolean|string", text: "null" },
  // The texts `BigInt` reads leniently, and the number tokens that are no integer.
  { kind: "int64", text: "" },
  { kind: "int64", text: " 1 " },
  { kind: "int64", text: "+1" },
  { kind: "int64", text: "007" },
  { kind: "int64", text: "0x1f" },
  { kind: "int64", text: "1.5" },
  { kind: "int64", text: "1e3" },
  { kind: "int64", text: "1.0" },
  { kind: "int64", text: "-" },
  { kind: "int64", text: "true" },
  { kind: "int64", text: "null" },
  { kind: "int64|boolean", text: "1.5" },
  { kind: "int64|boolean", text: "True" },
  { kind: "int64|boolean", text: "null" },
  { kind: "int64|string", text: "null" },
  { kind: "int64|boolean|string", text: "null" },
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
