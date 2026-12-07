/// <reference lib="esnext.temporal" preserve="true" />
// Hand-written date/time codec kernel, emitted verbatim as client/transform/runtime.ts. Every
// export is part of the generated-transform ABI: the Rust emitter compiles call sites against
// these exact signatures, so the surface is fixed and additive-only. All helpers are pure and
// side-effect-free at import time — the module-scope RegExps and the month-length table are
// constant allocations that never throw or touch IO.
// The only work done on import is reading the `JSON.rawJSON` global once and parsing one constant to probe whether a `JSON.parse` reviver receives `context.source`.
//
// The wire grammar is validated here rather than delegated to the engine, because both engines
// are more permissive than the contract: `new Date(...)` accepts shapes outside RFC 3339 and
// `Temporal.Instant.from` silently clamps the leap second `:60` down to `:59`. Every accepted
// string is parsed field by field, and the engine value is then built from the parsed fields.
//
// Encoding runs the inverse: the engine produces its canonical text and that text is checked
// against the same grammar, so an expanded year (`+010000-01-01`) or a calendar annotation
// (`2024-02-29[u-ca=hebrew]`) is refused rather than silently written to the wire.

import { type ApplicationPath, type SourcePointer, TransformError } from "./result.ts";

type RawJson = Readonly<{ rawJSON: string }>;

declare global {
  interface JSON {
    rawJSON?: (text: string) => RawJson;
    isRawJSON?: (value: unknown) => boolean;
  }
}

// Captured once: a missing API is a runtime capability, not a value-by-value decision.
const rawJson = typeof JSON.rawJSON === "function" ? JSON.rawJSON : null;
const isRawJson = typeof JSON.isRawJSON === "function" ? JSON.isRawJSON : null;

type JsonParseContext = { readonly source?: unknown };

/** A `JSON.parse` reviver that reads each number's source text, as `losslessInt64Reviver` is. */
type LosslessJsonParseReviver = (
  key: string,
  value: unknown,
  context?: JsonParseContext,
) => unknown;

// Probed once, for the reason `JSON.rawJSON` is captured once: a reviver that receives no `context.source` cannot recover a rounded token, so it is a runtime capability rather than a value-by-value decision.
let jsonParseProbeContext: unknown;
JSON.parse("0", (_key: string, value: unknown, context?: JsonParseContext) => {
  jsonParseProbeContext = context;
  return value;
});
const jsonParseHasSource =
  typeof jsonParseProbeContext === "object" &&
  jsonParseProbeContext !== null &&
  "source" in jsonParseProbeContext &&
  jsonParseProbeContext.source === "0";
const NONZERO_DIGIT = /[1-9]/u;
const MAX_SAFE_BIGINT = BigInt(Number.MAX_SAFE_INTEGER);
const MIN_SAFE_BIGINT = BigInt(Number.MIN_SAFE_INTEGER);
// The most decimal digits an integer token is read exactly at, above int64's 19 and the 309 of the largest double.
const MAX_INTEGER_DIGITS = 400;

function jsonIntegerToken(source: string): bigint | null {
  // `context.source` for a numeric reviver value is always a valid JSON number token.
  const exponentIndex = source.search(/[eE]/u);
  const mantissa = exponentIndex === -1 ? source : source.slice(0, exponentIndex);
  const exponent = exponentIndex === -1 ? "0" : source.slice(exponentIndex + 1);
  const sign = mantissa.startsWith("-") ? "-" : "";
  const unsignedMantissa = sign === "" ? mantissa : mantissa.slice(1);
  const decimalIndex = unsignedMantissa.indexOf(".");
  const whole = decimalIndex === -1 ? unsignedMantissa : unsignedMantissa.slice(0, decimalIndex);
  const fraction = decimalIndex === -1 ? "" : unsignedMantissa.slice(decimalIndex + 1);
  const digits = `${whole}${fraction}`;
  // Counted from the token's text before any BigInt arithmetic, so a token such as `1e100000000` costs no exponentiation: an integer past the bound is past both int64 and the double range, where the plain parse is already plus or minus Infinity, and the plain value is kept.
  const leadingZeros = digits.search(NONZERO_DIGIT);
  const significant = leadingZeros === -1 ? 0 : digits.length - leadingZeros;
  if (significant + Number(exponent) - fraction.length > MAX_INTEGER_DIGITS) {
    return null;
  }
  const scale = BigInt(exponent) - BigInt(fraction.length);
  let magnitude: bigint;
  if (scale >= 0n) {
    magnitude = BigInt(digits) * 10n ** scale;
  } else {
    const decimalPlaces = -scale;
    if (decimalPlaces >= BigInt(digits.length)) {
      return NONZERO_DIGIT.test(digits) ? null : 0n;
    }
    const retainedLength = digits.length - Number(decimalPlaces);
    if (NONZERO_DIGIT.test(digits.slice(retainedLength))) {
      return null;
    }
    magnitude = BigInt(digits.slice(0, retainedLength));
  }
  return sign === "-" ? -magnitude : magnitude;
}

function int64SourceReviver(_key: string, value: unknown, context?: JsonParseContext): unknown {
  if (typeof value !== "number" || context === undefined || typeof context.source !== "string") {
    return value;
  }
  const integer = jsonIntegerToken(context.source);
  return integer !== null && (integer < MIN_SAFE_BIGINT || integer > MAX_SAFE_BIGINT)
    ? integer
    : value;
}

/**
 * The `JSON.parse` reviver that makes every integer token outside the safe range the bigint it spells, so a `revive*` codec can read the exact token at an int64 path while every other number keeps its plain parse.
 * `null` on a runtime whose reviver receives no `context.source`, where no parse recovers the token: a decoder then skips the lossless parse, and `decodeInt64` refuses the rounded number an unsafe token parses to.
 * Every response decoder that reads JSON an int64 reaches carries it in its descriptor, since the client runtime never imports this module.
 */
export const losslessInt64Reviver: LosslessJsonParseReviver | null = jsonParseHasSource
  ? int64SourceReviver
  : null;

/** Extend a path without mutating the parent, so each nested transform forks its own child path. */
export function pushPath(path: ApplicationPath, key: string | number): ApplicationPath {
  return [...path, key];
}

let losslessJsonValue: unknown;

/** Runs a synchronous schema walk against the exact parse of the same JSON document. */
export function withLosslessJson<T>(lossless: unknown, revive: () => T): T {
  const previous = losslessJsonValue;
  losslessJsonValue = lossless;
  try {
    return revive();
  } finally {
    losslessJsonValue = previous;
  }
}

/** Reads the exact integer token at one schema-selected path in the active JSON document. */
export function losslessInt64(path: ApplicationPath): number | bigint {
  let value = losslessJsonValue;
  for (const key of path) {
    if (typeof value !== "object" || value === null) {
      throw new TypeError("lossless JSON path does not exist");
    }
    value = Reflect.get(value, key);
  }
  if (typeof value !== "number" && typeof value !== "bigint") {
    throw new TypeError("lossless JSON path is not an integer");
  }
  return value;
}

/**
 * Runs one conversion, turning any non-`TransformError` throw into one.
 *
 * The codecs validate every leaf they read, but they walk containers by property access and
 * `.map()` — so a body that parses as JSON and is simply the wrong shape (`null`, or an array where
 * an object is declared) faults natively part-way through rather than at a leaf. That is a decode
 * failure like any other, and the contract is that a decode failure is a result arm, not a rejected
 * promise. Wrapping at the operation's own entry point covers every position beneath it, so the
 * per-property codecs stay free of shape guards they would otherwise repeat at every node.
 *
 * The native error is preserved as `cause`; the pointer is the converting position's own.
 */
export function guarded<T>(
  convert: () => T,
  direction: TransformError["direction"],
  pointer: SourcePointer,
): T {
  try {
    return convert();
  } catch (error) {
    if (error instanceof TransformError) {
      throw error;
    }
    throw new TransformError({
      direction,
      code: direction === "response" ? "invalid-wire-value" : "invalid-application-value",
      sourcePointer: pointer,
      applicationPath: [],
      cause: error,
    });
  }
}

/**
 * `value` without `key`.
 *
 * A converted optional property cannot simply be spread over the original: TypeScript unions the
 * spread of `{} | { at: Date }` with the base's own `at?: string`, so the result keeps both types
 * and assigns to neither surface. Removing the key from the base first is what makes the spread
 * land — and it keeps an absent optional absent, rather than present with `undefined`, which the
 * simpler form would do and which fails outright under `exactOptionalPropertyTypes`.
 */
export function omit<T extends object, K extends keyof T>(value: T, key: K): Omit<T, K> {
  const { [key]: _removed, ...rest } = value;
  return rest;
}

// Anchored, and deliberately without `\s` slack: surrounding whitespace is not part of the
// grammar. The fraction is captured at any width and its width is checked per mode, so the
// three-digit `Date` ceiling and the nine-digit `Instant` ceiling share one pattern.
const DATE_TIME =
  /^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(?:([Zz])|([+-])(\d{2}):(\d{2}))$/;
const FULL_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;
// The canonical forms each encoder must produce. `Date#toISOString` and `Temporal`'s `toString`
// widen the year and annotate the calendar when the value leaves the representable space, so
// matching these is what makes an unrepresentable application value observable.
const CANONICAL_DATE_TIME_MS = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/;
const CANONICAL_INSTANT = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?Z$/;
const CANONICAL_FULL_DATE = /^\d{4}-\d{2}-\d{2}$/;

const DAYS_IN_MONTH = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

function isLeapYear(year: number): boolean {
  return (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
}

// undefined when the month falls outside 1..12: the table lookup is the range check.
function daysInMonth(year: number, month: number): number | undefined {
  return month === 2 && isLeapYear(year) ? 29 : DAYS_IN_MONTH[month - 1];
}

function wireFailure(
  value: unknown,
  pointer: SourcePointer,
  path: ApplicationPath,
): TransformError {
  return new TransformError({
    direction: "response",
    code: "invalid-wire-value",
    sourcePointer: pointer,
    applicationPath: path,
    cause: value,
  });
}

function applicationFailure(
  value: unknown,
  pointer: SourcePointer,
  path: ApplicationPath,
): TransformError {
  return new TransformError({
    direction: "request",
    code: "invalid-application-value",
    sourcePointer: pointer,
    applicationPath: path,
    cause: value,
  });
}

const INT64_WIRE_INTEGER = /^-?(?:0|[1-9]\d*)$/;

/**
 * Whether `value` is a genuine raw JSON value, as `JSON.rawJSON` makes one; `false` on a runtime
 * without raw JSON, where no such value exists.
 *
 * A union dispatching on the JSON kind selects an int64 branch by this as well as by `number` and
 * `bigint`, so a raw value an encoder wrote decodes rather than falling through, while a plain
 * object of another branch, `rawJSON` key or not, still does.
 */
export function isRawJsonValue(value: unknown): value is RawJson {
  return isRawJson !== null && isRawJson(value);
}

/** Decodes an int64 wire number without losing a digit. */
export function decodeInt64(
  value: number | bigint | RawJson,
  pointer: SourcePointer,
  path: ApplicationPath,
): bigint {
  if (typeof value === "bigint") {
    return value;
  }
  // Only a genuine raw JSON value carries a token: a plain record shaped like one is no wire value, and a runtime without raw JSON has none.
  if (typeof value === "object" && value !== null) {
    if (isRawJson !== null && isRawJson(value)) {
      const token = Reflect.get(value, "rawJSON");
      if (typeof token === "string" && INT64_WIRE_INTEGER.test(token)) {
        return BigInt(token);
      }
    }
    throw wireFailure(value, pointer, path);
  }
  if (typeof value !== "number" || !Number.isSafeInteger(value)) {
    throw wireFailure(value, pointer, path);
  }
  return BigInt(value);
}

/** Encodes an int64 bigint as exact unquoted JSON digits where the runtime supports raw JSON. */
export function encodeInt64(
  value: bigint,
  pointer: SourcePointer,
  path: ApplicationPath,
): RawJson | number {
  if (typeof value !== "bigint") {
    throw applicationFailure(value, pointer, path);
  }
  if (rawJson !== null) {
    return rawJson(String(value));
  }
  const number = Number(value);
  if (!Number.isSafeInteger(number)) {
    throw applicationFailure(value, pointer, path);
  }
  return number;
}

function temporalFailure(
  direction: "request" | "response",
  pointer: SourcePointer,
  path: ApplicationPath,
): TransformError {
  return new TransformError({
    direction,
    code: "temporal-unavailable",
    sourcePointer: pointer,
    applicationPath: path,
    cause: undefined,
  });
}

/**
 * The Temporal namespace, or a named failure. Read through this at every call rather than once at
 * import time: a module-scope read would freeze the answer before a polyfill-free host could ever
 * report it, and would make the failure a load-time surprise instead of a result arm.
 */
function requireTemporal(
  direction: "request" | "response",
  pointer: SourcePointer,
  path: ApplicationPath,
): typeof Temporal {
  if (typeof globalThis.Temporal === "undefined") {
    throw temporalFailure(direction, pointer, path);
  }
  return globalThis.Temporal;
}

type WireDateTime = {
  /** Milliseconds since the epoch with the fractional part excluded and the offset applied. */
  readonly epochMilliseconds: number;
  /** The fraction exactly as written, without its leading dot; empty when none was written. */
  readonly fraction: string;
};

/**
 * Parses an RFC 3339 date-time under the contract's exact grammar, returning `null` for anything
 * outside it: a leap second, `-00:00`, a fraction wider than `maxFractionDigits`, an out-of-range
 * field, or a calendar day the month does not have.
 */
function parseDateTime(value: unknown, maxFractionDigits: number): WireDateTime | null {
  if (typeof value !== "string") {
    return null;
  }
  const match = DATE_TIME.exec(value);
  if (match === null) {
    return null;
  }
  const [
    ,
    yearText,
    monthText,
    dayText,
    hourText,
    minuteText,
    secondText,
    fraction,
    zulu,
    sign,
    offsetHourText,
    offsetMinuteText,
  ] = match;
  if (fraction !== undefined && fraction.length > maxFractionDigits) {
    return null;
  }
  const year = Number(yearText);
  const month = Number(monthText);
  const day = Number(dayText);
  const hour = Number(hourText);
  const minute = Number(minuteText);
  const second = Number(secondText);
  const maxDay = daysInMonth(year, month);
  if (maxDay === undefined || day < 1 || day > maxDay) {
    return null;
  }
  // Second 60 is legal RFC 3339 but neither Date nor Instant can hold a leap second.
  if (hour > 23 || minute > 59 || second > 59) {
    return null;
  }
  let offsetMinutes = 0;
  if (zulu === undefined) {
    const offsetHour = Number(offsetHourText);
    const offsetMinute = Number(offsetMinuteText);
    if (offsetHour > 23 || offsetMinute > 59) {
      return null;
    }
    offsetMinutes = offsetHour * 60 + offsetMinute;
    if (sign === "-") {
      // -00:00 denotes an unknown local offset rather than UTC, so it names no instant.
      if (offsetMinutes === 0) {
        return null;
      }
      offsetMinutes = -offsetMinutes;
    }
  }
  // `setUTCFullYear` rather than `Date.UTC`, which maps years 0-99 into the 1900s.
  const utc = new Date(0);
  utc.setUTCFullYear(year, month - 1, day);
  utc.setUTCHours(hour, minute, second, 0);
  return {
    epochMilliseconds: utc.getTime() - offsetMinutes * 60_000,
    fraction: fraction ?? "",
  };
}

/**
 * Whether `value` is a `Temporal.Instant`, answering `false` rather than throwing on a runtime with
 * no Temporal at all.
 *
 * A union branch is selected by the value's own shape, and on the application side a converted
 * branch holds a runtime object where the wire held a string — so the encode direction tests the
 * application shape. A bare `instanceof globalThis.Temporal.Instant` would throw before it could
 * answer where the global is missing.
 */
export function isInstant(value: unknown): value is Temporal.Instant {
  return typeof globalThis.Temporal !== "undefined" && value instanceof globalThis.Temporal.Instant;
}

/** Whether `value` is a `Temporal.PlainDate`; see [`isInstant`] for why this is not bare instanceof. */
export function isPlainDate(value: unknown): value is Temporal.PlainDate {
  return (
    typeof globalThis.Temporal !== "undefined" && value instanceof globalThis.Temporal.PlainDate
  );
}

/** Decodes an RFC 3339 date-time to a `Date`, at millisecond resolution. */
export function decodeDateTimeDate(
  value: unknown,
  pointer: SourcePointer,
  path: ApplicationPath,
): Date {
  const parsed = parseDateTime(value, 3);
  if (parsed === null) {
    throw wireFailure(value, pointer, path);
  }
  return new Date(parsed.epochMilliseconds + Number(parsed.fraction.padEnd(3, "0")));
}

/** Encodes a `Date` as canonical UTC `YYYY-MM-DDTHH:mm:ss.sssZ`; a source offset is normalized. */
export function encodeDateTimeDate(
  value: unknown,
  pointer: SourcePointer,
  path: ApplicationPath,
): string {
  if (!(value instanceof Date) || !Number.isFinite(value.getTime())) {
    throw applicationFailure(value, pointer, path);
  }
  const text = value.toISOString();
  if (!CANONICAL_DATE_TIME_MS.test(text)) {
    throw applicationFailure(value, pointer, path);
  }
  return text;
}

/** Decodes an RFC 3339 date-time to a `Temporal.Instant`, at nanosecond resolution. */
export function decodeInstant(
  value: unknown,
  pointer: SourcePointer,
  path: ApplicationPath,
): Temporal.Instant {
  const temporal = requireTemporal("response", pointer, path);
  const parsed = parseDateTime(value, 9);
  if (parsed === null) {
    throw wireFailure(value, pointer, path);
  }
  const nanoseconds =
    BigInt(parsed.epochMilliseconds) * 1_000_000n + BigInt(parsed.fraction.padEnd(9, "0"));
  return new temporal.Instant(nanoseconds);
}

/** Encodes a `Temporal.Instant` as canonical UTC with the minimal fractional digits needed. */
export function encodeInstant(
  value: unknown,
  pointer: SourcePointer,
  path: ApplicationPath,
): string {
  const temporal = requireTemporal("request", pointer, path);
  if (!(value instanceof temporal.Instant)) {
    throw applicationFailure(value, pointer, path);
  }
  const text = value.toString();
  if (!CANONICAL_INSTANT.test(text)) {
    throw applicationFailure(value, pointer, path);
  }
  return text;
}

/** Decodes an RFC 3339 `full-date` to an ISO-calendar `Temporal.PlainDate`. */
export function decodePlainDate(
  value: unknown,
  pointer: SourcePointer,
  path: ApplicationPath,
): Temporal.PlainDate {
  const temporal = requireTemporal("response", pointer, path);
  if (typeof value !== "string") {
    throw wireFailure(value, pointer, path);
  }
  const match = FULL_DATE.exec(value);
  if (match === null) {
    throw wireFailure(value, pointer, path);
  }
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const maxDay = daysInMonth(year, month);
  if (maxDay === undefined || day < 1 || day > maxDay) {
    throw wireFailure(value, pointer, path);
  }
  return new temporal.PlainDate(year, month, day);
}

/** Encodes an ISO-calendar `Temporal.PlainDate` as canonical `YYYY-MM-DD`. */
export function encodePlainDate(
  value: unknown,
  pointer: SourcePointer,
  path: ApplicationPath,
): string {
  const temporal = requireTemporal("request", pointer, path);
  if (!(value instanceof temporal.PlainDate)) {
    throw applicationFailure(value, pointer, path);
  }
  // A non-ISO calendar renders as `YYYY-MM-DD[u-ca=hebrew]` and a year outside the four-digit
  // range renders expanded, so the canonical test refuses both without reading a calendar field
  // whose name has moved between Temporal revisions.
  const text = value.toString();
  if (!CANONICAL_FULL_DATE.test(text)) {
    throw applicationFailure(value, pointer, path);
  }
  return text;
}
