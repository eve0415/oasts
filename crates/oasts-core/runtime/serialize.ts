// Regions are ordered as oxs:core followed by byte-lexicographically sorted helper ids;
// the Rust embedding engine preserves this exact order when emitting any helper subset.

//#region oxs:core
export type ParamPrimitive = string | number | boolean | bigint;
export type ParamValue =
  | ParamPrimitive
  | readonly ParamPrimitive[]
  | Readonly<Record<string, ParamPrimitive>>;

// The reserved characters a component leaves raw: none (`false`), every RFC 3986 reserved character (`true`), or the subset a location admits.
type ReservedPolicy = boolean | string;
// `null` passes the text through unencoded.
type ComponentPolicy = ReservedPolicy | null;

const UNRESERVED = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
const RESERVED = ":/?#[]@!$&'()*+,;=";
const HEX_DIGITS = "0123456789ABCDEFabcdef";
const TCHAR = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!#$%&'*+-.^_`|~";
const TOKEN_PATTERN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/u;
const QDTEXT_PATTERN = /^[\t\x20\x21\x23-\x5b\x5d-\x7e\u0080-\u00ff]$/u;
const QUOTED_PAIR_PATTERN = /^[\t\x20-\x7e\u0080-\u00ff]$/u;
const SAFE_PARAMETER_VALUE_PATTERN = /^[\x20-\x7e]*$/u;
const UTF8_ENCODER = new TextEncoder();

export class EncodeError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "EncodeError";
  }
}

export function encodeComponent(
  text: string,
  allowReserved: ReservedPolicy,
): string {
  const reserved =
    allowReserved === true ? RESERVED : allowReserved === false ? "" : allowReserved;
  const bytes = UTF8_ENCODER.encode(text);
  let encoded = "";

  for (const [index, byte] of bytes.entries()) {
    const character = String.fromCharCode(byte);
    if (
      UNRESERVED.includes(character) ||
      reserved.includes(character) ||
      (allowReserved !== false && isPercentTriple(bytes, index))
    ) {
      encoded += character;
    } else {
      encoded += `%${byte.toString(16).toUpperCase().padStart(2, "0")}`;
    }
  }

  return encoded;
}

// Reserved expansion (RFC 6570 §3.2.3, OAS 3.2 §4.12.2.2) passes a percent-encoded triple through unchanged, so a `%` followed by two hex digits stays raw and only a lone `%` is encoded. The two digits are unreserved and pass on their own, which also keeps their case.
function isPercentTriple(bytes: Uint8Array, index: number): boolean {
  return (
    bytes[index] === 0x25 && isHexDigit(bytes[index + 1]) && isHexDigit(bytes[index + 2])
  );
}

function isHexDigit(byte: number | undefined): boolean {
  return byte !== undefined && HEX_DIGITS.includes(String.fromCharCode(byte));
}

function isParamArray(value: ParamValue): value is readonly ParamPrimitive[] {
  return Array.isArray(value);
}

function isParamObject(
  value: ParamValue,
): value is Readonly<Record<string, ParamPrimitive>> {
  return typeof value === "object" && !Array.isArray(value);
}

function renderComponent(text: string, policy: ComponentPolicy): string {
  return policy === null ? text : encodeComponent(text, policy);
}

function renderPrimitive(
  value: ParamPrimitive,
  policy: ComponentPolicy,
): string {
  return renderComponent(String(value), policy);
}

function renderName(name: string): string {
  return encodeComponent(name, false);
}

function serializeSimpleValue(
  value: ParamValue,
  explode: boolean,
  policy: ComponentPolicy,
): string {
  if (isParamArray(value)) {
    return value.map((item) => renderPrimitive(item, policy)).join(",");
  }
  if (isParamObject(value)) {
    return Object.entries(value)
      .map(([key, item]) =>
        explode
          ? `${renderComponent(key, policy)}=${renderPrimitive(item, policy)}`
          : `${renderComponent(key, policy)},${renderPrimitive(item, policy)}`,
      )
      .join(",");
  }
  return renderPrimitive(value, policy);
}

function serializeQueryFormValue(
  name: string,
  value: ParamValue,
  explode: boolean,
  allowReserved: ReservedPolicy,
): string {
  const encodedName = renderName(name);
  if (!explode) {
    return `${encodedName}=${serializeSimpleValue(value, false, allowReserved)}`;
  }
  if (isParamArray(value)) {
    return value
      .map(
        (item) =>
          `${encodedName}=${renderPrimitive(item, allowReserved)}`,
      )
      .join("&");
  }
  if (isParamObject(value)) {
    return Object.entries(value)
      .map(
        ([key, item]) =>
          `${renderComponent(key, allowReserved)}=${renderPrimitive(item, allowReserved)}`,
      )
      .join("&");
  }
  return `${encodedName}=${renderPrimitive(value, allowReserved)}`;
}

function serializeDelimitedQueryValue(
  name: string,
  value: readonly ParamPrimitive[],
  separator: "%20" | "%7C",
  allowReserved: boolean,
): string {
  return `${renderName(name)}=${value
    .map((item) => renderPrimitive(item, allowReserved))
    .join(separator)}`;
}

function serializeDeepObjectValue(
  name: string,
  value: Readonly<Record<string, ParamPrimitive>>,
  allowReserved: boolean,
): string {
  const encodedName = renderName(name);
  return Object.entries(value)
    .map(
      ([key, item]) =>
        `${encodedName}[${renderComponent(key, allowReserved)}]=${renderPrimitive(item, allowReserved)}`,
    )
    .join("&");
}

// Bracket-path encoding, dispatched on the value's shape: `p[key]=v` for an object — the form
// OpenAPI defines — `p[0]=v` for an array, and `p=v` for a scalar, which has no nesting to bracket
// and so is the same rule at depth zero. Measured against `qs.stringify`, the library `deepObject`
// is modelled on. Only the object form is specified, so the generator admits the other shapes only
// under `compat.deepObjectEncoding: "extended"`.
function serializeDeepObjectDispatched(
  name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  if (isParamArray(value)) {
    const encodedName = renderName(name);
    return value
      .map(
        (item, index) =>
          `${encodedName}[${index}]=${renderPrimitive(item, allowReserved)}`,
      )
      .join("&");
  }
  if (isParamObject(value)) {
    return serializeDeepObjectValue(name, value, allowReserved);
  }
  return `${renderName(name)}=${renderPrimitive(value, allowReserved)}`;
}

function consumeToken(input: string, start: number): number {
  let index = start;
  // The length check runs first, so charAt is only ever asked for an in-range index — which matters
  // because `includes("")` is true for every string and would otherwise never terminate.
  while (index < input.length && TCHAR.includes(input.charAt(index))) {
    index += 1;
  }
  return index;
}

function consumeOws(input: string, start: number): number {
  let index = start;
  while (input[index] === " " || input[index] === "\t") {
    index += 1;
  }
  return index;
}

function isToken(value: string): boolean {
  return TOKEN_PATTERN.test(value);
}

function compareAsciiBytes(left: string, right: string): number {
  const sharedLength = Math.min(left.length, right.length);
  for (let index = 0; index < sharedLength; index += 1) {
    const difference = left.charCodeAt(index) - right.charCodeAt(index);
    if (difference !== 0) {
      return difference;
    }
  }
  return left.length - right.length;
}

function escapeMultipartName(name: string): string {
  for (const byte of UTF8_ENCODER.encode(name)) {
    if (byte < 0x20 || byte === 0x7f) {
      throw new EncodeError("multipart field name contains a control byte");
    }
  }

  return name.replaceAll("\\", "\\\\").replaceAll('"', '\\"');
}

function encodeMultipartFilenameValue(filename: string): string {
  let encoded = "";

  for (const byte of UTF8_ENCODER.encode(filename)) {
    if (
      byte >= 0x20 &&
      byte <= 0x7e &&
      byte !== 0x25 &&
      byte !== 0x22 &&
      byte !== 0x5c
    ) {
      encoded += String.fromCharCode(byte);
    } else {
      encoded += `%${byte.toString(16).toUpperCase().padStart(2, "0")}`;
    }
  }

  return encoded;
}
// The `JSON.parse` reviver a streaming or multipart decoder parses a JSON item, event data or part with a second time, declared in core for the reason the plan types below are: transport.ts type-imports it, and the four helper regions that take it are not all selected together.
// The generated client hands it in as the transform kernel's `losslessInt64Reviver`, which also reads the `context.source` argument `JSON.parse` passes; `null` there means the runtime gives no source, and a decoder then uses the plain parse as the lossless value.
export type LosslessJsonParseReviver = (key: string, value: unknown) => unknown;

// The generated conversion of a JSON part of a multipart response decoded by name or by position, called with the part's plain parse and its lossless value; what it returns is the part's value.
// Declared on a method, as the transport's stream hooks are, so a hook naming its part's wire type assigns where the decoder hands it a `JSON.parse` result.
type MultipartPartHookHost = {
  hook(value: unknown, lossless: unknown): unknown;
};

export type MultipartPartHook = MultipartPartHookHost["hook"];

// The multipart response decoding plan, declared here rather than beside the decoder in its own
// helper region: transport.ts type-imports it unconditionally, so a client that selects no
// multipart helper would otherwise import a name its serialize.ts no longer declares. Types are
// erased, so carrying them in core costs an emitted client nothing.
//
// How a part decodes is fixed at generation time from the declared schema, not sniffed from the
// wire, because the decoded value has to inhabit the TypeScript type the same schema produced. The
// one exception is `"wire"`, emitted where the schema constrains nothing and the property type is
// therefore `unknown`: there the part's own `Content-Type` decides, defaulting to `text/plain`
// (RFC 7578 §4.4).
export type MultipartResponsePayload = "json" | "text" | "binary" | "wire";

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

// How one part's body decodes: as a single value by its payload kind, or, for an OpenAPI 3.2 part whose Encoding Object declares nesting (§4.15.2), as a multipart body of its own, split at the boundary its own Content-Type carries and decoded by position or, under `multipart/form-data`, by name.
// An OpenAPI 3.2 part that constrains nothing, decoded by position or nested, whose Encoding Object admits both text and byte media decodes by the media its own Content-Type matches: `payloads[i]` for `admitted[i]`.
// So does a constrained OpenAPI 3.2 part whose Encoding Object admits both JSON and text media, and, in every OpenAPI version, a part whose schema admits both a value with a text form and an object or an array, under its text media and `application/json`: its JSON media parse and its text one is a string, or, for a part carrying a number or a boolean, or admitting only null or nothing, what its `scalar` converts the text to or refuses.
export type MultipartResponseContent =
  | {
      readonly payload: MultipartResponsePayload;
      readonly scalar?: ScalarPartKind;
      readonly literals?: readonly string[];
    }
  | {
      readonly payload: "selected";
      readonly admitted: readonly string[];
      readonly payloads: readonly Exclude<MultipartResponsePayload, "wire">[];
      readonly scalar?: ScalarPartKind;
      readonly literals?: readonly string[];
    }
  | { readonly payload: "multipart"; readonly nested: NestedMultipartResponsePlan };

export type NestedMultipartResponsePlan = MultipartResponsePlan | PositionalResponsePlan;

export type MultipartResponsePartShape = MultipartResponseContent & {
  // True when the property's schema is an array: every part carrying this name contributes one
  // element, in wire order, and a single occurrence still decodes to a one-element array.
  readonly repeated: boolean;
  // Present where the part's JSON reaches an int64: run on each occurrence the part decodes as JSON, and never on one it decodes otherwise.
  readonly hook?: MultipartPartHook;
};

export type MultipartResponsePartPlan = MultipartResponsePartShape & {
  readonly name: string;
};

export type MultipartResponsePlan = {
  readonly parts: readonly MultipartResponsePartPlan[];
  // The shape a part whose name matches no declared property decodes under: the schema's
  // `additionalProperties`, or the wire-classified fallback when the schema omits or closes it.
  readonly additional: MultipartResponsePartShape;
};

// How a part of an OpenAPI 3.2 multipart body ordered by position is named, in both directions: a part of any multipart media type other than `multipart/form-data` is unnamed and carries no Content-Disposition, and a part of array-modelled `multipart/form-data` is a one-member object, whose member is the declared name or, for a caller-named part, any name.
export type PositionalPartNaming =
  | { readonly kind: "unnamed" }
  | { readonly kind: "named"; readonly name: string }
  | { readonly kind: "caller" };

// One slot of an OpenAPI 3.2 multipart response decoded by position. A part with declared `headers` decodes to `{ body, headers }`, whose `headers` carries those names only, as the raw strings received.
export type PositionalResponsePartPlan = MultipartResponseContent & {
  readonly naming: PositionalPartNaming;
  readonly headers?: readonly { readonly name: string; readonly required: boolean }[];
  // Present where the part's JSON reaches an int64, as a named part's is, and run before a declared header or a form-data name wraps the value.
  readonly hook?: MultipartPartHook;
};

// Part `i` decodes under `prefix[i]` and every later part under `rest`; fewer than `required` parts, or a part past the prefix when `rest` is null, fails the decode, so the decoded array always matches its tuple type.
export type PositionalResponsePlan = {
  readonly prefix: readonly PositionalResponsePartPlan[];
  readonly rest: PositionalResponsePartPlan | null;
  readonly required: number;
};
//#endregion

//#region oxs:helper:content-json-header
export function serializeContentJsonHeader(
  _name: string,
  value: unknown,
  _allowReserved: boolean,
): string {
  // Content JSON header parameter: the JSON text is the simple-style header value, emitted verbatim
  // with no component encoding (the `null` policy).
  return serializeSimpleValue(contentJsonString(value), false, null);
}
//#endregion

//#region oxs:helper:content-json-path
export function serializeContentJsonPath(
  _name: string,
  value: unknown,
  _allowReserved: boolean,
): string {
  // Content JSON path parameter: the JSON text is percent-encoded as a single path segment (the
  // simple-style `false` policy), with no name prefix.
  return serializeSimpleValue(contentJsonString(value), false, false);
}
//#endregion

//#region oxs:helper:content-json-query
export function serializeContentJsonQuery(
  name: string,
  value: unknown,
  _allowReserved: boolean,
): string {
  // Content JSON query parameter: the JSON text becomes one `name=value` pair whose value takes the
  // component encoding form query values use.
  return serializeQueryFormValue(name, contentJsonString(value), false, false);
}
//#endregion

//#region oxs:helper:content-json-value
// The JSON text a content-sourced parameter (OpenAPI Parameter Object `content` with a JSON-family
// media type) puts on the wire before location encoding. `JSON.stringify` returns `undefined` for a
// value it cannot represent (a function, a symbol, or bare `undefined`); the caller-facing types
// never admit those, but the guard turns a would-be `undefined` wire value into a clear failure.
function contentJsonString(value: unknown): string {
  const serialized = JSON.stringify(value);
  if (serialized === undefined) {
    throw new TypeError("content parameter value is not JSON-serializable");
  }
  return serialized;
}
//#endregion

//#region oxs:helper:cookie-form
// RFC 6265 §4.2.1 `cookie-octet`'s reserved members: `,` and `;` would end the cookie-pair.
const COOKIE_RESERVED = ":/?#[]@!$&'()*+=";

export function serializeCookieForm(
  name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  // Generated clients route only scalar cookies here: a collection's list separator could not be encoded apart from a value's own comma, so a cookie collection ignores allowReserved at generation time.
  return serializeQueryFormValue(
    name,
    value,
    false,
    allowReserved ? COOKIE_RESERVED : false,
  );
}
//#endregion

//#region oxs:helper:cookie-style
// RFC 6265 §4.2.1 `cookie-value`: `cookie-octet`s (printable US-ASCII except the space, `"`, `,`, `;` and `\`), bare or wrapped in one pair of double quotes.
const COOKIE_VALUE_PATTERN =
  /^(?:[\x21\x23-\x2b\x2d-\x3a\x3c-\x5b\x5d-\x7e]*|"[\x21\x23-\x2b\x2d-\x3a\x3c-\x5b\x5d-\x7e]*")$/u;

// One cookie-pair passed through unchanged (OAS 3.2 Appendix D: `style: cookie` neither applies nor removes percent-encoding), so a name that is not a token or a value outside `cookie-octet` is refused rather than escaped.
function cookiePair(name: string, value: ParamPrimitive): string {
  const text = String(value);
  if (!TOKEN_PATTERN.test(name)) {
    throw new EncodeError(`cookie name ${name} is not an RFC 6265 token`);
  }
  if (!COOKIE_VALUE_PATTERN.test(text)) {
    throw new EncodeError(`cookie ${name} has a value that is not an RFC 6265 cookie-value`);
  }
  return `${name}=${text}`;
}

export function serializeCookieStyle(
  name: string,
  value: ParamValue,
  _allowReserved: boolean,
): string {
  // OAS 3.2 §4.12.6: an exploded array repeats the name, an exploded object names each pair after its property, and either joins its pairs with `; ` as RFC 6265 §4.2.1 does.
  if (isParamArray(value)) {
    return value.map((item) => cookiePair(name, item)).join("; ");
  }
  if (isParamObject(value)) {
    return Object.entries(value)
      .map(([key, item]) => cookiePair(key, item))
      .join("; ");
  }
  return cookiePair(name, value);
}
//#endregion

//#region oxs:helper:form-urlencoded-body
export type UrlencodedStyleField = {
  readonly name: string;
  readonly value: ParamValue;
  readonly style?: "form" | "spaceDelimited" | "pipeDelimited" | "deepObject";
  readonly explode?: boolean;
  readonly allowReserved?: boolean;
};

// Discriminated by property presence (`"json" in field`) rather than a `kind` tag like every other
// descriptor union: a tag string would ship in the descriptor bytes of every generated client, and
// these urlencoded field descriptors are emitted per field. Size over the tagging convention, on
// purpose. `UrlencodedFieldPlan` in transport.ts makes the same tradeoff (`"payloads" in`).
export type UrlencodedField =
  | UrlencodedStyleField
  | {
      readonly name: string;
      readonly json: unknown;
    };

export function encodeFormUrlencodedBody(
  fields: readonly UrlencodedField[],
): string {
  return fields
    .map((field) => {
      if ("json" in field) {
        // OAS 3.1.1: urlencoded bodies serialize complex objects to a string (JSON) before RFC1866
        // percent-encoding; JSON.stringify returns undefined for values it cannot represent.
        const serialized = JSON.stringify(field.json);
        if (serialized === undefined) {
          throw new TypeError(`json form field ${field.name} is not serializable`);
        }
        return `${renderName(field.name)}=${encodeComponent(serialized, false)}`;
      }
      const style = field.style ?? "form";
      const explode = field.explode ?? true;
      const allowReserved = field.allowReserved ?? false;

      if (style === "form") {
        return serializeQueryFormValue(
          field.name,
          field.value,
          explode,
          allowReserved,
        );
      }
      if (style === "spaceDelimited") {
        if (!isParamArray(field.value)) {
          throw new TypeError("spaceDelimited fields require an array value");
        }
        return serializeDelimitedQueryValue(
          field.name,
          field.value,
          "%20",
          allowReserved,
        );
      }
      if (style === "pipeDelimited") {
        if (!isParamArray(field.value)) {
          throw new TypeError("pipeDelimited fields require an array value");
        }
        return serializeDelimitedQueryValue(
          field.name,
          field.value,
          "%7C",
          allowReserved,
        );
      }
      // A field only ever holds a non-object value under `compat.deepObjectEncoding: "extended"`,
      // where the generator has already admitted the shape; under the strict default the schema is
      // object-only, so the dispatch takes its object branch and the wire bytes are unchanged.
      return serializeDeepObjectDispatched(
        field.name,
        field.value,
        allowReserved,
      );
    })
    // An empty exploded array or object contributes no pair, so it must not leave an empty one between its neighbours' separators.
    .filter((pair) => pair.length !== 0)
    .join("&");
}
//#endregion

//#region oxs:helper:header-simple
export function serializeHeaderSimple(
  _name: string,
  value: ParamValue,
  _allowReserved: boolean,
): string {
  return serializeSimpleValue(value, false, null);
}
//#endregion

//#region oxs:helper:header-simple-explode
export function serializeHeaderSimpleExplode(
  _name: string,
  value: ParamValue,
  _allowReserved: boolean,
): string {
  return serializeSimpleValue(value, true, null);
}
//#endregion

//#region oxs:helper:media-canonical
export type ParsedMediaType = {
  readonly type: string;
  readonly subtype: string;
  readonly parameters: readonly (readonly [string, string])[];
};

export function parseMediaType(input: string): ParsedMediaType | null {
  const typeEnd = consumeToken(input, 0);
  if (typeEnd === 0 || input[typeEnd] !== "/") {
    return null;
  }

  const subtypeStart = typeEnd + 1;
  const subtypeEnd = consumeToken(input, subtypeStart);
  if (subtypeEnd === subtypeStart) {
    return null;
  }

  const parameters: [string, string][] = [];
  const parameterNames = new Set<string>();
  let index = subtypeEnd;

  while (index < input.length) {
    index = consumeOws(input, index);
    if (index === input.length || input[index] !== ";") {
      return null;
    }
    index = consumeOws(input, index + 1);
    // RFC 9110 §5.6.6 makes the parameter in each `;` slot optional, so an empty slot, trailing or between two others, is skipped.
    if (index === input.length || input[index] === ";") {
      continue;
    }

    const nameStart = index;
    index = consumeToken(input, index);
    if (index === nameStart || input[index] !== "=") {
      return null;
    }
    const name = input.slice(nameStart, index).toLowerCase();
    index += 1;

    let value = "";
    const tokenEnd = consumeToken(input, index);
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
          if (escaped === undefined || !QUOTED_PAIR_PATTERN.test(escaped)) {
            return null;
          }
          value += escaped;
          index += 1;
          continue;
        }
        if (!QDTEXT_PATTERN.test(character)) {
          return null;
        }
        value += character;
        index += 1;
      }
      if (!closed) {
        return null;
      }
    }

    if (!SAFE_PARAMETER_VALUE_PATTERN.test(value)) {
      return null;
    }
    if (parameterNames.has(name)) {
      return null;
    }
    parameterNames.add(name);
    parameters.push([name, name === "charset" ? value.toLowerCase() : value]);
  }

  parameters.sort(([left], [right]) => compareAsciiBytes(left, right));
  return {
    type: input.slice(0, typeEnd).toLowerCase(),
    subtype: input.slice(subtypeStart, subtypeEnd).toLowerCase(),
    parameters,
  };
}

export function serializeMediaType(parsed: ParsedMediaType): string {
  let serialized = `${parsed.type}/${parsed.subtype}`;
  for (const [name, value] of parsed.parameters) {
    const emittedValue = isToken(value)
      ? value
      : `"${value.replaceAll("\\", "\\\\").replaceAll('"', '\\"')}"`;
    serialized += `; ${name}=${emittedValue}`;
  }
  return serialized;
}
//#endregion

//#region oxs:helper:multipart
export type MultipartPart = {
  // A part with no name gets no Content-Disposition, and so no filename either.
  readonly name?: string;
  readonly payload: Uint8Array;
  readonly contentType?: string;
  readonly filename?: string;
  // Further part header fields, written after Content-Type in order.
  readonly headers?: readonly (readonly [string, string])[];
};

export type MultipartBody = {
  readonly boundary: string;
  readonly contentTypeHeader: string;
  readonly body: Uint8Array;
};

function concatMultipartBytes(
  chunks: readonly Uint8Array[],
): Uint8Array<ArrayBuffer> {
  let length = 0;
  for (const chunk of chunks) {
    length += chunk.length;
  }

  const concatenated = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    concatenated.set(chunk, offset);
    offset += chunk.length;
  }
  return concatenated;
}

const MULTIPART_HEADER_NAME = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;

// A header value is written into the part's header block as is, so a line break or any other control character but a horizontal tab (RFC 9110 §5.5) would let it end the field and write another.
function multipartHeaderLine(name: string, value: string): string {
  if (!MULTIPART_HEADER_NAME.test(name)) {
    throw new TypeError(`multipart part header name ${JSON.stringify(name)} is not a token`);
  }
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if ((code < 0x20 && code !== 0x09) || code === 0x7f) {
      throw new TypeError(`multipart part header ${name} value contains a control character`);
    }
  }
  return `${name}: ${value}`;
}

function buildEncapsulatedPart(part: MultipartPart): Uint8Array {
  const headerLines: string[] = [];
  if (part.name !== undefined) {
    let contentDisposition =
      `Content-Disposition: form-data; name="${escapeMultipartName(part.name)}"`;
    if (part.filename !== undefined) {
      contentDisposition +=
        `; filename="${encodeMultipartFilenameValue(part.filename)}"`;
    }
    headerLines.push(contentDisposition);
  }
  if (part.contentType !== undefined) {
    headerLines.push(`Content-Type: ${part.contentType}`);
  }
  for (const [name, value] of part.headers ?? []) {
    headerLines.push(multipartHeaderLine(name, value));
  }

  // A part with no header field is its blank line and its body (RFC 2046 §5.1.1).
  const head =
    headerLines.length === 0 ? "\r\n" : `${headerLines.join("\r\n")}\r\n\r\n`;
  return concatMultipartBytes([UTF8_ENCODER.encode(head), part.payload]);
}

function multipartBytesContain(
  bytes: Uint8Array,
  candidate: Uint8Array,
): boolean {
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

async function multipartBoundary(
  parts: readonly MultipartPart[],
  encapsulatedParts: readonly Uint8Array[],
): Promise<string> {
  const preimageChunks: Uint8Array[] = [];
  for (const part of parts) {
    const lengthPrefix = new Uint8Array(8);
    new DataView(lengthPrefix.buffer).setBigUint64(
      0,
      BigInt(part.payload.length),
    );
    preimageChunks.push(lengthPrefix, part.payload);
  }

  const digest = new Uint8Array(
    await crypto.subtle.digest(
      "SHA-256",
      concatMultipartBytes(preimageChunks),
    ),
  );
  let digestHex = "";
  for (const byte of digest) {
    digestHex += byte.toString(16).padStart(2, "0");
  }

  const candidate = `oxb-${digestHex.slice(0, 24)}`;
  let boundary = candidate;
  let suffix = 1;
  while (
    encapsulatedParts.some((part) =>
      multipartBytesContain(part, UTF8_ENCODER.encode(boundary)),
    )
  ) {
    boundary = `${candidate}-${suffix}`;
    suffix += 1;
  }
  return boundary;
}

function buildMultipartBody(
  boundary: string,
  encapsulatedParts: readonly Uint8Array[],
): Uint8Array {
  if (encapsulatedParts.length === 0) {
    return UTF8_ENCODER.encode(`--${boundary}--`);
  }

  // Iterated by value rather than by index, and the inter-part delimiter is encoded once instead
  // of once per part.
  const between = UTF8_ENCODER.encode(`\r\n--${boundary}\r\n`);
  const chunks: Uint8Array[] = [UTF8_ENCODER.encode(`--${boundary}\r\n`)];
  let first = true;
  for (const part of encapsulatedParts) {
    if (!first) {
      chunks.push(between);
    }
    chunks.push(part);
    first = false;
  }
  chunks.push(UTF8_ENCODER.encode(`\r\n--${boundary}--`));
  return concatMultipartBytes(chunks);
}

// `mediaType` carries no `boundary` parameter of its own: the boundary is chosen here, from the parts.
export async function encodeMultipart(
  parts: readonly MultipartPart[],
  mediaType = "multipart/form-data",
): Promise<MultipartBody> {
  const encapsulatedParts = parts.map(buildEncapsulatedPart);
  const boundary = await multipartBoundary(parts, encapsulatedParts);
  return {
    boundary,
    contentTypeHeader: `${mediaType}; boundary=${boundary}`,
    body: buildMultipartBody(boundary, encapsulatedParts),
  };
}

/**
 * Whether `boundary` is one RFC 2046 §5.1.1 allows: 1 to 70 characters from `bchars` (digits, ASCII letters, space and `'()+_,-./:=?`), not ending in a space.
 * It is the parameter's value after any quoting is undone. A multipart response's boundary, a nested part's, the boundary a caller names for a part it sends under a multipart type, whether its listed media is that concrete type or a range that matches it, and a multipart boundary a caller names for a content-discriminated body whose arm sends the caller's bytes are checked here, in a region every client carries; a missing boundary on such a body is not.
 */
export function validMultipartBoundary(boundary: string): boolean {
  return /^[\w'()+,\-./:=? ]{0,69}[\w'()+,\-./:=?]$/u.test(boundary);
}
//#endregion

//#region oxs:helper:multipart-cd
export function escapeContentDispositionName(name: string): string {
  return escapeMultipartName(name);
}

export function encodeContentDispositionFilename(filename: string): string {
  return encodeMultipartFilenameValue(filename);
}
//#endregion

//#region oxs:helper:multipart-response
// The response-side counterpart to the multipart request encoder, in its own helper region and
// reached only through the response descriptor — never through a static transport import — so a
// client whose operations declare no multipart response carries none of this, in the emitted file
// or in a bundle. Its plan types live in `oxs:core`; see the note there.
// `TransformError` arrives under a local alias so no other region importing the same name collides with it.
import { TransformError as PartTransformError } from "./result.ts";

const CARRIAGE_RETURN = 0x0d;
const LINE_FEED = 0x0a;
const HYPHEN = 0x2d;
const SPACE = 0x20;
const HORIZONTAL_TAB = 0x09;
const UTF8_DECODER = new TextDecoder();

export class DecodeError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "DecodeError";
  }
}

// `start + needle.length <= haystack.length` is the caller's loop bound, so no length guard here.
function bytesMatchAt(
  haystack: Uint8Array,
  needle: Uint8Array,
  start: number,
): boolean {
  for (let offset = 0; offset < needle.length; offset += 1) {
    if (haystack[start + offset] !== needle[offset]) {
      return false;
    }
  }
  return true;
}

// The next `--boundary` at or after `from` that sits where RFC 2046 §5.1.1 puts a delimiter: at the
// very start of the body, or on its own line. `\n` alone is accepted as well as `\r\n`, because a
// receiver has to take what a server sends, not only what this repo's own encoder would produce.
function nextDelimiter(
  bytes: Uint8Array,
  marker: Uint8Array,
  from: number,
): number {
  for (let start = from; start + marker.length <= bytes.length; start += 1) {
    if (!bytesMatchAt(bytes, marker, start)) {
      continue;
    }
    if (start === 0 || bytes[start - 1] === LINE_FEED) {
      return start;
    }
  }
  return -1;
}

// Consumes the transport padding RFC 2046 §5.1.1 allows after a delimiter and returns the index the
// following line starts at.
function lineStartAfter(bytes: Uint8Array, from: number): number {
  let index = from;
  while (index < bytes.length) {
    const byte = bytes[index];
    if (byte === LINE_FEED) {
      return index + 1;
    }
    if (byte !== SPACE && byte !== HORIZONTAL_TAB && byte !== CARRIAGE_RETURN) {
      throw new DecodeError("multipart boundary delimiter carries trailing data");
    }
    index += 1;
  }
  throw new DecodeError("multipart body ends inside a boundary delimiter");
}

// Drops the line break that belongs to the delimiter rather than to the part body.
function withoutTrailingBreak(
  bytes: Uint8Array,
  start: number,
  end: number,
): Uint8Array {
  let stop = end;
  if (stop > start && bytes[stop - 1] === LINE_FEED) {
    stop -= 1;
  }
  if (stop > start && bytes[stop - 1] === CARRIAGE_RETURN) {
    stop -= 1;
  }
  return bytes.subarray(start, stop);
}

// Splits the encapsulation boundaries, discarding the preamble and the epilogue (RFC 2046 §5.1.1
// makes both ignorable). A body with no delimiter at all, or one that stops before its closing
// delimiter, is malformed and never yields a partial object.
function splitEncapsulations(
  bytes: Uint8Array,
  boundary: string,
): readonly Uint8Array[] {
  const marker = UTF8_ENCODER.encode(`--${boundary}`);
  let cursor = nextDelimiter(bytes, marker, 0);
  if (cursor < 0) {
    throw new DecodeError("multipart body has no boundary delimiter");
  }
  const encapsulations: Uint8Array[] = [];
  for (;;) {
    cursor += marker.length;
    if (bytes[cursor] === HYPHEN && bytes[cursor + 1] === HYPHEN) {
      return encapsulations;
    }
    const start = lineStartAfter(bytes, cursor);
    const next = nextDelimiter(bytes, marker, start);
    if (next < 0) {
      throw new DecodeError("multipart body has no closing boundary delimiter");
    }
    encapsulations.push(withoutTrailingBreak(bytes, start, next));
    cursor = next;
  }
}

// Splits one encapsulation into its header fields and its body. Header field names fold to
// lowercase; obs-fold continuation lines are rejected rather than unfolded, which is the option
// RFC 9112 §5.2 leaves a recipient that is not a proxy.
function partHeaders(encapsulation: Uint8Array): {
  readonly headers: ReadonlyMap<string, string>;
  readonly body: Uint8Array;
} {
  const headers = new Map<string, string>();
  let index = 0;
  for (;;) {
    let end = index;
    while (end < encapsulation.length && encapsulation[end] !== LINE_FEED) {
      end += 1;
    }
    if (end >= encapsulation.length) {
      throw new DecodeError("multipart part has no header terminator");
    }
    const line = withoutTrailingBreak(encapsulation, index, end + 1);
    index = end + 1;
    if (line.length === 0) {
      return { headers, body: encapsulation.subarray(index) };
    }
    const text = UTF8_DECODER.decode(line);
    const separator = text.indexOf(":");
    if (separator <= 0) {
      throw new DecodeError("multipart part header field is malformed");
    }
    const name = text.slice(0, separator).trim().toLowerCase();
    if (!headers.has(name)) {
      headers.set(name, text.slice(separator + 1).trim());
    }
  }
}

// RFC 7578 §4.2 requires `Content-Disposition: form-data` with a `name` parameter on every part, so
// a part without one has no property to map onto and the whole body is rejected.
function dispositionName(disposition: string | undefined): string {
  if (disposition === undefined) {
    throw new DecodeError("multipart part has no Content-Disposition header field");
  }
  for (const [index, segment] of splitOutsideQuotes(disposition, ";").entries()) {
    if (index === 0) {
      if (segment.trim().toLowerCase() !== "form-data") {
        throw new DecodeError("multipart part is not a form-data disposition");
      }
      continue;
    }
    const separator = segment.indexOf("=");
    if (separator < 0 || segment.slice(0, separator).trim().toLowerCase() !== "name") {
      continue;
    }
    return unquoteDispositionValue(segment.slice(separator + 1).trim());
  }
  throw new DecodeError("multipart part Content-Disposition has no name parameter");
}

function splitOutsideQuotes(input: string, separator: string): string[] {
  const segments: string[] = [];
  let start = 0;
  let quoted = false;
  let escaped = false;
  for (let index = 0; index < input.length; index += 1) {
    const character = input[index];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (quoted && character === "\\") {
      escaped = true;
      continue;
    }
    if (character === '"') {
      quoted = !quoted;
      continue;
    }
    if (!quoted && character === separator) {
      segments.push(input.slice(start, index));
      start = index + 1;
    }
  }
  segments.push(input.slice(start));
  return segments;
}

function unquoteDispositionValue(value: string): string {
  if (!value.startsWith('"')) {
    return value;
  }
  let unquoted = "";
  let escaped = false;
  for (const character of value.slice(1)) {
    if (escaped) {
      unquoted += character;
      escaped = false;
      continue;
    }
    if (character === "\\") {
      escaped = true;
      continue;
    }
    if (character === '"') {
      return unquoted;
    }
    unquoted += character;
  }
  throw new DecodeError("multipart part name is an unterminated quoted string");
}

// A part's own Content-Type reduced to what a json/text/bytes decision needs: the essence,
// lowercased, parameters dropped. Deliberately not the canonical media-type parser — a helper
// region may not name another helper region's export, and the full RFC 9110 parse is far more than
// this decision asks for.
function partMediaEssence(contentType: string | undefined): string {
  // RFC 7578 §4.4: a part's Content-Type defaults to text/plain.
  const value = contentType ?? "text/plain";
  const parameters = value.indexOf(";");
  return (parameters < 0 ? value : value.slice(0, parameters)).trim().toLowerCase();
}

function wireClassifiedPayload(
  contentType: string | undefined,
): Exclude<MultipartResponsePayload, "wire"> {
  const essence = partMediaEssence(contentType);
  // The same JSON family the compiler recognizes everywhere else: RFC 8259 application/json and
  // any `+json` structured suffix. Unregistered aliases like text/json are text, as they are there.
  if (essence === "application/json" || essence.endsWith("+json")) {
    return "json";
  }
  if (essence.startsWith("text/") || essence === "application/x-www-form-urlencoded") {
    return "text";
  }
  return "binary";
}

// The JSON number token (RFC 8259 §6) and nothing around it, so `007`, `+1`, `0x10`, `.5` and padded text are not numbers, although `Number` reads each of them as one.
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
    throw new DecodeError(`multipart part ${label} admits no value a text part decodes to`);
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
  throw new DecodeError(`multipart part ${label} is not the ${kind} text its schema declares`);
}

// A part's decoded value and its lossless value: for a part decoded as JSON, the same text parsed again with the reviver a caller passes, and otherwise, the reviver absent or `null` included, the decoded value itself.
type DecodedPart = { readonly value: unknown; readonly lossless: unknown };

function decodedPart(value: unknown): DecodedPart {
  return { value, lossless: value };
}

// `label` names the part in the error a malformed JSON body or an unconvertible scalar raises: its quoted name, or its index for a part decoded by position.
// The JSON choice of a `wire` or `selected` part is made here, so this is where a JSON part is parsed again with `lossless` and handed to its `hook`, whose result is its value.
function decodePart(
  declared: MultipartResponsePayload,
  contentType: string | undefined,
  body: Uint8Array,
  label: string,
  scalar: ScalarPartKind | undefined,
  literals: readonly string[] | undefined,
  lossless: LosslessJsonParseReviver | null | undefined,
  hook: MultipartPartHook | undefined,
): DecodedPart {
  const payload = declared === "wire" ? wireClassifiedPayload(contentType) : declared;
  if (payload === "binary") {
    return decodedPart(body);
  }
  const text = UTF8_DECODER.decode(body);
  if (payload !== "json") {
    return decodedPart(scalar === undefined ? text : scalarPartValue(scalar, text, label, literals));
  }
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch (cause) {
    throw new DecodeError(`multipart part ${label} is not valid JSON`, { cause });
  }
  // Text the plain parse accepted parses again, so this needs no catch of its own.
  const exact: unknown = typeof lossless === "function" ? JSON.parse(text, lossless) : value;
  return { value: hook === undefined ? value : hook(value, exact), lossless: exact };
}

// A nested part is split only where its slot declares nesting, so a part decoded by its own Content-Type never recurses, whatever that Content-Type says; its parts are parsed again with the same `lossless`.
function decodePartContent(
  content: MultipartResponseContent & { readonly hook?: MultipartPartHook },
  contentType: string | undefined,
  body: Uint8Array,
  label: string,
  lossless?: LosslessJsonParseReviver | null,
): DecodedPart {
  if (content.payload === "selected") {
    const payload = selectedPartPayload(content.admitted, content.payloads, contentType);
    // Only a part whose media mix text and bytes admits its raw bytes; one whose media mix JSON and text, a scalar or no value at all (`never`) included, fails on a Content-Type matching none of its media.
    if (payload === undefined && !content.payloads.includes("binary")) {
      throw new DecodeError(`multipart part ${label} has a Content-Type its Encoding Object does not declare`);
    }
    return decodePart(
      payload ?? "binary",
      contentType,
      body,
      label,
      content.scalar,
      content.literals,
      lossless,
      content.hook,
    );
  }
  if (content.payload !== "multipart") {
    return decodePart(
      content.payload,
      contentType,
      body,
      label,
      content.scalar,
      content.literals,
      lossless,
      content.hook,
    );
  }
  const parameters = [["boundary", partBoundary(contentType, label)]] as const;
  try {
    return decodedPart(
      "parts" in content.nested
        ? decodeMultipartResponse(body, parameters, content.nested, lossless)
        : decodePositionalMultipartResponse(body, parameters, content.nested, lossless),
    );
  } catch (cause) {
    // A nested part's hook that cannot convert its value fails as the conversion it is, not as a malformed body.
    if (cause instanceof PartTransformError) {
      throw cause;
    }
    throw new DecodeError(`multipart part ${label} is not the nested multipart body its Encoding Object declares`, { cause });
  }
}

// The payload of the admitted media type a part's Content-Type matches most narrowly: its own type and subtype whatever the parameters, since every media of one type and subtype takes the same payload, then a range of its type, then `*/*`. A part with no Content-Type is `text/plain` (RFC 2046 §5.1), and one that matches none of them is `undefined`, which a part mixing text and byte media decodes as its raw bytes, since its type always admits them and they lose nothing it carried.
function selectedPartPayload(
  admitted: readonly string[],
  payloads: readonly Exclude<MultipartResponsePayload, "wire">[],
  contentType: string | undefined,
): Exclude<MultipartResponsePayload, "wire"> | undefined {
  const essence = partMediaEssence(contentType);
  const slash = essence.indexOf("/");
  const range = slash < 0 ? undefined : `${essence.slice(0, slash)}/*`;
  let selected: Exclude<MultipartResponsePayload, "wire"> | undefined;
  let score = -1;
  for (const [index, value] of admitted.entries()) {
    const declared = partMediaEssence(value);
    const match = declared === essence ? 2 : declared === range ? 1 : declared === "*/*" ? 0 : -1;
    if (match > score) {
      score = match;
      selected = payloads[index];
    }
  }
  return selected;
}

// A nested part's boundary is in its own Content-Type (RFC 2046 §5.1.1), never in the enclosing one, and nothing in an OpenAPI description can declare it.
// A Content-Type that gives the `boundary` parameter twice, under names that compare case-insensitively (RFC 9110 §5.6.6), does not say which one frames the body, so the part is refused, as one whose single boundary RFC 2046 §5.1.1 does not allow is.
function partBoundary(contentType: string | undefined, label: string): string {
  const [boundary, ...others] = splitOutsideQuotes(contentType ?? "", ";")
    .slice(1)
    .flatMap((segment) => {
      const separator = segment.indexOf("=");
      return separator > 0 && segment.slice(0, separator).trim().toLowerCase() === "boundary"
        ? [unquoteDispositionValue(segment.slice(separator + 1).trim())]
        : [];
    });
  if (boundary === undefined || others.length > 0 || !validMultipartBoundary(boundary)) {
    throw new DecodeError(`multipart part ${label} is nested multipart, but its Content-Type has no valid boundary parameter`);
  }
  return boundary;
}

// RFC 2046 §5.1.1 puts the boundary in the received Content-Type's parameters, and nothing in an OpenAPI description can declare it, so a response that arrives without one, or with one that section does not allow, is rejected rather than guessed at.
function responseBoundary(parameters: readonly (readonly [string, string])[]): string {
  const boundary = parameters.find(([name]) => name === "boundary")?.[1];
  if (boundary === undefined || !validMultipartBoundary(boundary)) {
    throw new DecodeError("multipart response Content-Type has no valid boundary parameter");
  }
  return boundary;
}

/**
 * Decodes a `multipart/form-data` response body into the object its declared schema describes.
 *
 * A part maps to the property named by its `Content-Disposition` `name`; a part naming no declared
 * property is kept and decoded under the schema's `additionalProperties`, and a declared property
 * with no part is simply absent — both mirroring how a JSON body decodes without consulting the
 * schema. Filenames and per-part headers are not surfaced: the declared object schema has no place
 * to put them.
 *
 * The boundary is read from `parameters` — the received `Content-Type`'s own parameters, which RFC
 * 2046 §5.1.1 requires to carry it.
 * Nothing in an OpenAPI description can declare it, so a response that arrives without one, or with one that section does not allow, is rejected rather than guessed at.
 *
 * A part whose plan carries a `hook`, at any depth, decodes as JSON to what the hook returns for its plain parse and its lossless value: the same text parsed again with `lossless`, or the plain parse where `lossless` is absent or `null`.
 *
 * Throws `DecodeError` on any malformed body; the transport turns that into a `response-decode`
 * failure. A hook's `TransformError` passes through unwrapped, and the transport turns it into a `response-transform` failure.
 */
export function decodeMultipartResponse(
  bytes: Uint8Array,
  parameters: readonly (readonly [string, string])[],
  plan: MultipartResponsePlan,
  lossless?: LosslessJsonParseReviver | null,
): Readonly<Record<string, unknown>> {
  const boundary = responseBoundary(parameters);
  const order: string[] = [];
  const repeated = new Map<string, unknown[]>();
  const single = new Map<string, unknown>();
  for (const encapsulation of splitEncapsulations(bytes, boundary)) {
    const { headers, body } = partHeaders(encapsulation);
    const name = dispositionName(headers.get("content-disposition"));
    const shape = plan.parts.find((declared) => declared.name === name) ?? plan.additional;
    const { value } = decodePartContent(shape, headers.get("content-type"), body, `"${name}"`, lossless);
    if (!repeated.has(name) && !single.has(name)) {
      order.push(name);
    }
    if (shape.repeated) {
      const bucket = repeated.get(name);
      if (bucket === undefined) {
        repeated.set(name, [value]);
      } else {
        bucket.push(value);
      }
      continue;
    }
    if (single.has(name)) {
      // RFC 7578 §5.2 forbids coalescing parts that share a field name, and the declared property
      // is not an array, so there is no non-lossy value to produce.
      throw new DecodeError(
        `multipart response repeats part "${name}", which is not declared as an array`,
      );
    }
    single.set(name, value);
  }

  const decoded: Record<string, unknown> = {};
  for (const name of order) {
    const bucket = repeated.get(name);
    // Part names are attacker-controlled, so every property is defined rather than assigned: a
    // plain assignment to `__proto__` would reach the prototype setter instead of adding a key.
    Object.defineProperty(decoded, name, {
      value: bucket ?? single.get(name),
      enumerable: true,
      writable: true,
      configurable: true,
    });
  }
  return decoded;
}

// A received name or header name becomes a key here, so it is defined rather than assigned: an assignment to `__proto__` would reach the prototype setter instead of adding a member.
function defineMember(target: Record<string, unknown>, key: string, value: unknown): void {
  Object.defineProperty(target, key, {
    value,
    enumerable: true,
    writable: true,
    configurable: true,
  });
}

// A part's header fields, its body and, for a part of array-modelled `multipart/form-data`, its form-data name; anything malformed is reported against the part's index.
function readPositionalPart(
  slot: PositionalResponsePartPlan,
  encapsulation: Uint8Array,
  index: number,
): {
  readonly headers: ReadonlyMap<string, string>;
  readonly body: Uint8Array;
  readonly name: string | null;
} {
  try {
    const { headers, body } = partHeaders(encapsulation);
    const name = slot.naming.kind === "unnamed"
      ? null
      : dispositionName(headers.get("content-disposition"));
    return { headers, body, name };
  } catch (cause) {
    throw new DecodeError(`multipart response part ${index} is malformed`, { cause });
  }
}

function decodePositionalPart(
  slot: PositionalResponsePartPlan,
  encapsulation: Uint8Array,
  index: number,
  lossless: LosslessJsonParseReviver | null | undefined,
): unknown {
  const { headers, body, name } = readPositionalPart(slot, encapsulation, index);
  if (slot.naming.kind === "named" && name !== slot.naming.name) {
    throw new DecodeError(
      `multipart response part ${index} is named "${String(name)}", but its slot expects "${slot.naming.name}"`,
    );
  }
  const { value } = decodePartContent(slot, headers.get("content-type"), body, String(index), lossless);
  if (name !== null) {
    const member: Record<string, unknown> = {};
    defineMember(member, name, value);
    return member;
  }
  if (slot.headers === undefined) {
    return value;
  }
  const received: Record<string, unknown> = {};
  for (const header of slot.headers) {
    const field = headers.get(header.name.toLowerCase());
    if (field !== undefined) {
      defineMember(received, header.name, field);
    } else if (header.required) {
      throw new DecodeError(
        `multipart response part ${index} has no ${header.name} header, which its Encoding Object requires`,
      );
    }
  }
  return { body: value, headers: received };
}

/**
 * Decodes an OpenAPI 3.2 multipart response ordered by position (§4.14.5.2) into the array its schema describes: part `i` is item `i`, decoded under `plan.prefix[i]`, and every part past the prefix under `plan.rest`.
 *
 * A part of a multipart media type other than `multipart/form-data` is read with no Content-Disposition at all. A part of array-modelled `multipart/form-data` (§4.14.5.3) must carry a form-data name, equal to its slot's for a named slot and any name for a caller-named one, and decodes to the one-member object `{ [name]: value }`. A slot whose Encoding Object declares headers decodes to `{ body, headers }`, whose `headers` carries those names only, as the raw strings received.
 *
 * A part decoded by its own Content-Type is never split further, so a nested multipart part in such a slot decodes to its raw bytes; only a slot whose Encoding Object declares nesting is split, at the boundary of the part's own Content-Type.
 *
 * A slot whose plan carries a `hook` decodes a JSON part as a part decoded by name does, before a declared header or a form-data name wraps it.
 *
 * Throws `DecodeError`, naming the part's index, for too few parts, a part past a closed tuple, a malformed part, a named part with another name, and a missing required header; the transport turns that into a `response-decode` failure, and a hook's `TransformError` into a `response-transform` one.
 */
export function decodePositionalMultipartResponse(
  bytes: Uint8Array,
  parameters: readonly (readonly [string, string])[],
  plan: PositionalResponsePlan,
  lossless?: LosslessJsonParseReviver | null,
): readonly unknown[] {
  const encapsulations = splitEncapsulations(bytes, responseBoundary(parameters));
  if (encapsulations.length < plan.required) {
    throw new DecodeError(
      `multipart response has too few parts: ${encapsulations.length} of the ${plan.required} its schema requires`,
    );
  }
  return encapsulations.map((encapsulation, index) => {
    const slot = plan.prefix[index] ?? plan.rest;
    if (slot === null) {
      throw new DecodeError(
        `multipart response part ${index} is past the ${plan.prefix.length} its schema admits`,
      );
    }
    return decodePositionalPart(slot, encapsulation, index, lossless);
  });
}
//#endregion
//#region oxs:helper:multipart-stream

// The incremental decoder of an OpenAPI 3.2 multipart response streamed part by part (`itemSchema`, §4.14.3.1.1), reached only through the response descriptor, so a client that declares no such response carries none of it.
// `oxs:helper:multipart-response` and `oxs:helper:stream-raw` are always selected alongside this region, so their part reader, part decoder, `DecodeError`, `saturatingAdd`, `abortCancel`, `cancelOnReturn` and `IGNORE_CANCEL_FAILURE` are used from there rather than restated here.
// `SequenceStreamFailure` arrives under a local alias because `oxs:helper:sequence-decode` imports the same name, and a client may select both regions.
import type { SequenceStreamFailure as MultipartStreamFailure } from "./result.ts";

// Bytes before the empty line that ends a part's header fields, that line excluded.
const MULTIPART_STREAM_HEADER_LIMIT = 16384;
// One more byte than the bound decides it: the empty line itself is never counted, so a header block of exactly the bound is told apart from a longer one once a CR LF could follow it.
const MULTIPART_STREAM_HEADER_SCAN = MULTIPART_STREAM_HEADER_LIMIT + 2;
// `withoutTrailingBreak` may still drop this many bytes from the end of an encapsulation, so a bound counts them only once the delimiter after them is seen.
const MULTIPART_STREAM_TRAILING_BREAK = 2;

/**
 * The framing half of the streaming multipart decoder, split from the part decoding so each is exercised on its own.
 * It frames exactly what the buffered splitter frames for the same bytes, whatever the chunking, and also bounds each part while its bytes arrive.
 * A framing error or an exceeded bound found in a chunk is held back until the encapsulations the chunk completed before it are returned: the next `push` or `finish` throws it, and `failed` says it is pending.
 */
export type MultipartFramer = {
  /** Frames one upstream chunk and returns the encapsulations it completed, in order. */
  push(chunk: Uint8Array): readonly Uint8Array[];
  /** Ends the stream, and throws a `DecodeError` when the close delimiter was never seen. */
  finish(): readonly Uint8Array[];
  /** True once the close delimiter has been read; every later byte is epilogue and is not examined. */
  readonly closed: boolean;
  /** True once a framing error or an exceeded bound is pending. */
  readonly failed: boolean;
};

// Where a part's header block ends, scanned once over the first bytes of an encapsulation: lines end at LF, and an empty line is LF or CR LF alone, as `partHeaders` reads them.
type MultipartHeaderScan = {
  scanned: number;
  lineStart: number;
  // The bytes of the current line so far, and whether they are a lone CR, which an LF would still turn into the empty line.
  lineLength: number;
  lineIsCr: boolean;
  // The index the body starts at, past the empty line, and the length of the header block before it; -1 until the empty line is seen.
  bodyStart: number;
  headerBytes: number;
};

function multipartHeaderScan(): MultipartHeaderScan {
  return { scanned: 0, lineStart: 0, lineLength: 0, lineIsCr: false, bodyStart: -1, headerBytes: -1 };
}

function scanMultipartHeaders(scan: MultipartHeaderScan, head: Uint8Array, end: number): void {
  while (scan.bodyStart < 0 && scan.scanned < end) {
    const found = head.subarray(scan.scanned, end).indexOf(LINE_FEED);
    // The bytes up to the next LF, or to `end` without one, continue the current line.
    const run = found < 0 ? end - scan.scanned : found;
    if (run > 0) {
      scan.lineIsCr = scan.lineLength === 0 && run === 1 && head[scan.scanned] === CARRIAGE_RETURN;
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
function scannedHeaderBytes(scan: MultipartHeaderScan): number {
  if (scan.bodyStart >= 0) {
    return scan.headerBytes;
  }
  return scan.lineLength === 0 || scan.lineIsCr ? scan.lineStart : scan.scanned;
}

// The smallest buffer a framer allocates, so small chunks are not each given a buffer of their own.
const MULTIPART_STREAM_MIN_BUFFER = 1024;

/** A framer for one multipart body under `boundary`, failing a part whose header block passes 16384 bytes or whose body passes `limit` bytes. */
export function createMultipartFramer(boundary: string, limit: number): MultipartFramer {
  const marker = UTF8_ENCODER.encode(`--${boundary}`);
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
  let scan = multipartHeaderScan();
  let index = 0;
  let failure: DecodeError | null = null;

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
    // The byte after the LF that ends a delimiter line starts a line, so a delimiter right there is found, as the buffered splitter finds it.
    segment = cursor;
    segmentAtLineStart = true;
    decided = cursor;
    searched = cursor;
    scan = multipartHeaderScan();
  };

  const headerBound = (): DecodeError =>
    new DecodeError(`multipart part ${index} headers exceed ${MULTIPART_STREAM_HEADER_LIMIT} bytes`);
  const bodyBound = (): DecodeError => new DecodeError(`multipart part ${index} exceeds ${limit} bytes`);

  // The bounds over the bytes certainly in the current encapsulation; `certain` leaves out the bytes the delimiter could still claim.
  const checkBounds = (certain: number): DecodeError | null => {
    scanMultipartHeaders(scan, buffer.subarray(segment, length), Math.min(certain, MULTIPART_STREAM_HEADER_SCAN));
    if (scannedHeaderBytes(scan) > MULTIPART_STREAM_HEADER_LIMIT) {
      return headerBound();
    }
    return scan.bodyStart >= 0 && certain - scan.bodyStart > limit ? bodyBound() : null;
  };

  // The encapsulation ending at `end`, copied out of the buffer without the line break that belongs to its delimiter, judged by the bounds once its every byte is known.
  const complete = (end: number): Uint8Array | DecodeError => {
    const encapsulation = withoutTrailingBreak(buffer, segment, end).slice();
    const final = multipartHeaderScan();
    scanMultipartHeaders(final, encapsulation, Math.min(encapsulation.length, MULTIPART_STREAM_HEADER_SCAN));
    // No line of a completed encapsulation can still become the empty line, so without one every byte the scan saw is a header byte.
    if ((final.bodyStart < 0 ? final.scanned : final.headerBytes) > MULTIPART_STREAM_HEADER_LIMIT) {
      return headerBound();
    }
    return final.bodyStart >= 0 && encapsulation.length - final.bodyStart > limit ? bodyBound() : encapsulation;
  };

  const atLineStart = (start: number): boolean =>
    start === segment ? segmentAtLineStart : buffer[start - 1] === LINE_FEED;

  // Where the first delimiter at a line start in the current segment begins, or -1; only the bytes from `searched` on are examined, so no byte is searched twice, and only a dash can start one.
  const findDelimiter = (): number => {
    const data = buffer.subarray(0, length);
    for (let start = data.indexOf(HYPHEN, searched); start >= 0; start = data.indexOf(HYPHEN, start + 1)) {
      if (start + marker.length > length) {
        searched = start;
        return -1;
      }
      if (atLineStart(start) && bytesMatchAt(data, marker, start)) {
        return start;
      }
    }
    searched = length;
    return -1;
  };

  // Frames the buffered bytes from `cursor` on, pushing every completed encapsulation; returns the error that stops it, if any.
  const consume = (completed: Uint8Array[]): DecodeError | null => {
    while (cursor < length) {
      if (phase === "closed") {
        return null;
      }
      if (phase === "delimiter") {
        while (cursor < length && phase === "delimiter") {
          const byte = buffer[cursor];
          cursor += 1;
          if (after === "start" && byte === HYPHEN) {
            after = "dash";
          } else if (after === "dash") {
            if (byte !== HYPHEN) {
              return new DecodeError("multipart boundary delimiter carries trailing data");
            }
            phase = "closed";
          } else if (byte === LINE_FEED) {
            startPart();
          } else if (byte === SPACE || byte === HORIZONTAL_TAB || byte === CARRIAGE_RETURN) {
            after = "padding";
          } else {
            return new DecodeError("multipart boundary delimiter carries trailing data");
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
        if (encapsulation instanceof DecodeError) {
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
      if (atLineStart(start) && bytesMatchAt(marker.subarray(0, length - start), buffer.subarray(start, length), 0)) {
        return start;
      }
    }
    return length;
  };

  const fail = (error: DecodeError | null): void => {
    failure = error;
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
      fail(consume(completed));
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
        throw new DecodeError("multipart body has no boundary delimiter");
      }
      if (phase === "delimiter") {
        // A lone dash after the boundary is trailing data, as `lineStartAfter` reads it; nothing or padding alone ends inside the delimiter.
        throw new DecodeError(
          after === "dash"
            ? "multipart boundary delimiter carries trailing data"
            : "multipart body ends inside a boundary delimiter",
        );
      }
      // No delimiter can follow: a held-back start of one at a line start, and the line break before it, are left out, the rest belongs to the part, and the part is judged by the bounds as if that delimiter had completed it before it is reported as cut short.
      const cut = complete(delimiterStart());
      throw cut instanceof DecodeError ? cut : new DecodeError("multipart body has no closing boundary delimiter");
    },
    get closed() {
      return phase === "closed";
    },
    get failed() {
      return failure !== null;
    },
  };
}

function multipartStreamFailure(itemsYielded: number, cause: unknown): MultipartStreamFailure {
  return { kind: "sequence", itemsYielded, cause };
}

// The item one encapsulation decodes to: the value `itemSchema` describes, the one-member object for a part of `multipart/form-data`, checked by `onItem`, and only then wrapped with the part headers its Encoding Object declares, so the check applies to what the item schema describes rather than to the wrapper.
// The buffered decoder wraps before anything checks a part, which is why this step is not shared with it.
// Where `lossless` is present, `onItem` also receives the part's lossless value, wrapped exactly as the item is.
function streamedPart(
  slot: PositionalResponsePartPlan,
  encapsulation: Uint8Array,
  index: number,
  onItem: ((item: unknown, lossless?: unknown) => unknown) | null,
  lossless: LosslessJsonParseReviver | null | undefined,
): unknown {
  const { headers, body, name } = readPositionalPart(slot, encapsulation, index);
  if (slot.naming.kind === "named" && name !== slot.naming.name) {
    throw new DecodeError(
      `multipart response part ${index} is named "${String(name)}", but its slot expects "${slot.naming.name}"`,
    );
  }
  const decoded = decodePartContent(slot, headers.get("content-type"), body, String(index), lossless);
  let item: unknown = decoded.value;
  let exact: unknown = decoded.lossless;
  if (name !== null) {
    const member: Record<string, unknown> = {};
    defineMember(member, name, item);
    item = member;
    const exactMember: Record<string, unknown> = {};
    defineMember(exactMember, name, exact);
    exact = exactMember;
  }
  if (onItem !== null) {
    item = lossless === undefined ? onItem(item) : onItem(item, exact);
  }
  if (name !== null || slot.headers === undefined) {
    return item;
  }
  const received: Record<string, unknown> = {};
  for (const header of slot.headers) {
    const field = headers.get(header.name.toLowerCase());
    if (field !== undefined) {
      defineMember(received, header.name, field);
    } else if (header.required) {
      throw new DecodeError(
        `multipart response part ${index} has no ${header.name} header, which its Encoding Object requires`,
      );
    }
  }
  return { body: item, headers: received };
}

async function* multipartStreamItems(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  boundary: string,
  plan: { readonly slot: PositionalResponsePartPlan; readonly limit: number },
  onItem: ((item: unknown, lossless?: unknown) => unknown) | null,
  lossless: LosslessJsonParseReviver | null | undefined,
  state: StreamReturnState,
): AsyncGenerator {
  const framer = createMultipartFramer(boundary, plan.limit);
  const reader = body.getReader();
  state.reader = reader;
  const abort = abortCancel(signal, reader);
  // Once `return()` or `throw()` has stopped the stream the caller's abort no longer applies, so a chunk that had already arrived is still decoded, delivering the item it completes or rejecting with its decode failure, and the stream then ends at the next `yield` or read instead of rejecting with the abort reason.
  const aborted = (): boolean => signal.aborted && !state.stopped;
  let itemsYielded = 0;
  let index = 0;
  try {
    for (;;) {
      let step: ReadableStreamReadResult<Uint8Array>;
      try {
        step = await reader.read();
      } catch (cause) {
        // The cancel by `return()` or `throw()` settles this read as done and never rejects it, but a `fetch` response whose signal fired in the same tick errors its body first, rejecting the read instead; the stop wins over the caller's own abort, and a read the body itself failed is still reported unless the signal has fired too.
        if (state.stopped && signal.aborted) {
          return;
        }
        // A cancel racing an in-flight read may reject it, and a caller's own cancellation must never reach them as a stream failure.
        if (signal.aborted) {
          throw signal.reason;
        }
        throw multipartStreamFailure(itemsYielded, cause);
      }
      // `return()` or `throw()` cancels the reader to settle this read, so an end it reports cannot be told from the body's own and is never judged as a part cut short, even when the body really ended there; a chunk that arrived first is still decoded.
      if (state.stopped && step.done) {
        return;
      }
      // Cancelling on abort is what settles the read, so an aborted stream arrives here as a completed one.
      if (aborted()) {
        throw signal.reason;
      }
      let encapsulations: readonly Uint8Array[];
      try {
        encapsulations = step.done ? framer.finish() : framer.push(step.value);
      } catch (cause) {
        throw multipartStreamFailure(itemsYielded, cause);
      }
      for (const encapsulation of encapsulations) {
        // Re-checked per part, so a consumer that aborts while handling one part does not receive the rest of the same chunk.
        if (aborted()) {
          throw signal.reason;
        }
        let item: unknown;
        try {
          item = streamedPart(plan.slot, encapsulation, index, onItem, lossless);
        } catch (cause) {
          throw multipartStreamFailure(itemsYielded, cause);
        }
        index += 1;
        yield item;
        // Counted only once the consumer has the item.
        itemsYielded = saturatingAdd(itemsYielded, 1);
      }
      // A consumer that aborted while handling the last part of a chunk is told so whatever follows that part in the chunk.
      if (aborted()) {
        throw signal.reason;
      }
      // The epilogue after the close delimiter is never read, and a pending framing error is raised without waiting for another chunk.
      if (framer.closed) {
        return;
      }
      if (framer.failed) {
        try {
          framer.finish();
        } catch (cause) {
          throw multipartStreamFailure(itemsYielded, cause);
        }
      }
    }
  } finally {
    abort.release();
    // Reached from a normal end, a failure and a `break` alike; a cancel that rejects with an upstream failure must not replace the failure being thrown.
    // Not awaited: the close delimiter ends the stream before its body does, and the body may be one branch of a teed response (a `fetch` wrapper that clones it), whose cancel settles only once the other branch is cancelled too.
    void reader.cancel().catch(IGNORE_CANCEL_FAILURE);
  }
}

/**
 * Decodes an OpenAPI 3.2 multipart response streamed part by part into its items, each part decoded under `plan.slot` as the rest slot of a body decoded by position is, as soon as the delimiter after it arrives.
 * `onItem` is the generated per-item check, which throws on failure and runs on the value `itemSchema` describes, before a declared part header wraps it; `null` means the operation checks no part.
 * Where `lossless` is given, `onItem` also receives each part's lossless value as its second argument, wrapped as the item is: a part decoded as JSON parsed again with that reviver, or its plain parse where the reviver is `null`, and any other part's decoded value. Where it is absent no part is parsed twice.
 * The boundary is read from `parameters` before anything else, and its absence, or a boundary RFC 2046 §5.1.1 does not allow, throws a `DecodeError` at once, which the transport reports as a `response-decode` failure.
 * Every read, framing, bound, part decoding, part header and `onItem` failure rejects with a `SequenceStreamFailure` after the parts before it were yielded, and caller cancellation rejects with the signal's own reason.
 * The iterable is single-consumer: the body is read once and cannot be replayed.
 */
export function decodeMultipartStream(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  parameters: readonly (readonly [string, string])[],
  plan: { readonly slot: PositionalResponsePartPlan; readonly limit: number },
  onItem: ((item: unknown, lossless?: unknown) => unknown) | null,
  lossless?: LosslessJsonParseReviver | null,
): AsyncIterable<unknown> {
  const boundary = responseBoundary(parameters);
  let consumed = false;
  return {
    [Symbol.asyncIterator](): AsyncIterator<unknown> {
      if (consumed) {
        throw new TypeError("a streamed multipart response body can only be consumed once");
      }
      consumed = true;
      return cancelOnReturn((state) =>
        multipartStreamItems(body, signal, boundary, plan, onItem, lossless, state),
      );
    },
  };
}
//#endregion
//#region oxs:helper:multipart-stream-encode

// The encoder of an OpenAPI 3.2 multipart request body streamed part by part (`itemSchema`, §4.14.3.1.1), reached only through the operation module that hands it to `multipartStreamBody`, so a client that sends no such body carries none of it.
// Each part is framed by the force-included `oxs:helper:multipart` region's `buildEncapsulatedPart` and checked by its collision rule, so for the same parts and boundary the bytes are the buffered encoder's.
// The later parts are not known when the request starts, so the boundary is chosen before the first part rather than from the parts, and a part that carries it errors the stream instead of choosing another.
// A source that throws on close is reporting its own cleanup, so that failure never replaces the one being reported.
const IGNORE_MULTIPART_SOURCE_CLOSE_FAILURE = (): void => {};

/** Frames each part as one encapsulation under `boundary`, taking a part from `parts` only as the stream is read. */
export function encodeMultipartStream(
  parts: AsyncIterable<MultipartPart>,
  boundary: string,
): ReadableStream<Uint8Array> {
  // Taken here rather than in `start`, so `pull` has no case for an iterator that does not exist yet.
  const iterator = parts[Symbol.asyncIterator]();
  const marker = UTF8_ENCODER.encode(boundary);
  let framed = 0;
  return new ReadableStream<Uint8Array>({
    async pull(controller) {
      const step = await iterator.next();
      if (step.done === true) {
        // A multipart body carries one or more body parts (RFC 2046 §5.1.1), so a lone close delimiter is no body at all.
        if (framed === 0) {
          throw new TypeError("multipart stream body has no parts to send, and a multipart body needs at least one");
        }
        // The delimiter after the last part is already on the wire, so `--` turns it into the close delimiter.
        controller.enqueue(UTF8_ENCODER.encode("--"));
        controller.close();
        return;
      }
      let encapsulated: Uint8Array;
      try {
        encapsulated = buildEncapsulatedPart(step.value);
        if (multipartBytesContain(encapsulated, marker)) {
          throw new TypeError(`multipart stream part ${framed} carries the boundary ${JSON.stringify(boundary)}, which would end it early`);
        }
      } catch (cause) {
        // Erroring the stream does not run `cancel`, so this is what returns the source.
        // Run inside a promise, so a `return` that throws synchronously or returns a non-promise cannot replace the failure either.
        await Promise.resolve()
          .then(() => iterator.return?.(cause))
          .catch(IGNORE_MULTIPART_SOURCE_CLOSE_FAILURE);
        throw cause;
      }
      // Each part goes out with the delimiter that ends it, so the receiver can take the part without waiting for the next one; the next chunk then begins with the line break that ends that delimiter's line.
      const opening = framed === 0 ? `--${boundary}\r\n` : "\r\n";
      controller.enqueue(
        concatMultipartBytes([UTF8_ENCODER.encode(opening), encapsulated, UTF8_ENCODER.encode(`\r\n--${boundary}`)]),
      );
      framed += 1;
    },
    async cancel(reason: unknown) {
      await iterator.return?.(reason);
    },
    // No read-ahead, so the first part is taken from the source only when the body is first read.
  }, { highWaterMark: 0 });
}
//#endregion

//#region oxs:helper:path-label
export function serializePathLabel(
  _name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeLabelValue(value, false, pathPolicy(allowReserved));
}
//#endregion

//#region oxs:helper:path-label-explode
export function serializePathLabelExplode(
  _name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeLabelValue(value, true, pathPolicy(allowReserved));
}
//#endregion

//#region oxs:helper:path-label-value
function serializeLabelValue(
  value: ParamValue,
  explode: boolean,
  policy: ComponentPolicy,
): string {
  if (!explode) {
    return `.${serializeSimpleValue(value, false, policy)}`;
  }
  if (isParamArray(value)) {
    return value.map((item) => `.${renderPrimitive(item, policy)}`).join("");
  }
  if (isParamObject(value)) {
    return Object.entries(value)
      .map(
        ([key, item]) =>
          `.${renderComponent(key, policy)}=${renderPrimitive(item, policy)}`,
      )
      .join("");
  }
  return `.${renderPrimitive(value, policy)}`;
}
//#endregion

//#region oxs:helper:path-matrix
export function serializePathMatrix(
  name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeMatrixValue(name, value, false, pathPolicy(allowReserved));
}
//#endregion

//#region oxs:helper:path-matrix-explode
export function serializePathMatrixExplode(
  name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeMatrixValue(name, value, true, pathPolicy(allowReserved));
}
//#endregion

//#region oxs:helper:path-matrix-value
function serializeMatrixParameter(name: string, value: string): string {
  return value === "" ? `;${name}` : `;${name}=${value}`;
}

function serializeMatrixValue(
  name: string,
  value: ParamValue,
  explode: boolean,
  policy: ComponentPolicy,
): string {
  const encodedName = renderName(name);
  if (!explode) {
    return serializeMatrixParameter(
      encodedName,
      serializeSimpleValue(value, false, policy),
    );
  }
  if (isParamArray(value)) {
    return value
      .map((item) =>
        serializeMatrixParameter(encodedName, renderPrimitive(item, policy)),
      )
      .join("");
  }
  if (isParamObject(value)) {
    return Object.entries(value)
      .map(([key, item]) =>
        serializeMatrixParameter(
          renderComponent(key, policy),
          renderPrimitive(item, policy),
        ),
      )
      .join("");
  }
  return serializeMatrixParameter(encodedName, renderPrimitive(value, policy));
}
//#endregion

//#region oxs:helper:path-reserved
// RFC 3986 `pchar`'s reserved members: OAS 3.2 §4.12.2.2 keeps `/`, `?` and `#` out of a path value, and `[` and `]` are not legal in a path segment at all.
const PATH_RESERVED = ":@!$&'()*+,;=";

// A path value under OAS 3.2 `allowReserved` keeps every reserved character a path segment admits.
function pathPolicy(allowReserved: boolean): ReservedPolicy {
  return allowReserved ? PATH_RESERVED : false;
}
//#endregion

//#region oxs:helper:path-simple
export function serializePathSimple(
  _name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeSimpleValue(value, false, pathPolicy(allowReserved));
}
//#endregion

//#region oxs:helper:path-simple-explode
export function serializePathSimpleExplode(
  _name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeSimpleValue(value, true, pathPolicy(allowReserved));
}
//#endregion

//#region oxs:helper:query-deep-object
export function serializeQueryDeepObject(
  name: string,
  value: Readonly<Record<string, ParamPrimitive>>,
  allowReserved: boolean,
): string {
  return serializeDeepObjectValue(name, value, allowReserved);
}
//#endregion

//#region oxs:helper:query-deep-object-extended
export function serializeQueryDeepObjectExtended(
  name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeDeepObjectDispatched(name, value, allowReserved);
}
//#endregion

//#region oxs:helper:query-delimited-object-value
function serializeDelimitedObjectValue(
  name: string,
  value: Readonly<Record<string, ParamPrimitive>>,
  separator: "%20" | "%7C",
  allowReserved: boolean,
): string {
  return `${renderName(name)}=${Object.entries(value)
    .flatMap(([key, item]) => [
      renderComponent(key, allowReserved),
      renderPrimitive(item, allowReserved),
    ])
    .join(separator)}`;
}
//#endregion

//#region oxs:helper:query-form
export function serializeQueryForm(
  name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeQueryFormValue(name, value, false, allowReserved);
}
//#endregion

//#region oxs:helper:query-form-explode
export function serializeQueryFormExplode(
  name: string,
  value: ParamValue,
  allowReserved: boolean,
): string {
  return serializeQueryFormValue(name, value, true, allowReserved);
}
//#endregion

//#region oxs:helper:query-pipe-delimited
export function serializeQueryPipeDelimited(
  name: string,
  value: readonly ParamPrimitive[],
  allowReserved: boolean,
): string {
  return serializeDelimitedQueryValue(name, value, "%7C", allowReserved);
}
//#endregion

//#region oxs:helper:query-pipe-delimited-object
export function serializeQueryPipeDelimitedObject(
  name: string,
  value: Readonly<Record<string, ParamPrimitive>>,
  allowReserved: boolean,
): string {
  return serializeDelimitedObjectValue(name, value, "%7C", allowReserved);
}
//#endregion

//#region oxs:helper:query-space-delimited
export function serializeQuerySpaceDelimited(
  name: string,
  value: readonly ParamPrimitive[],
  allowReserved: boolean,
): string {
  return serializeDelimitedQueryValue(name, value, "%20", allowReserved);
}
//#endregion

//#region oxs:helper:query-space-delimited-object
export function serializeQuerySpaceDelimitedObject(
  name: string,
  value: Readonly<Record<string, ParamPrimitive>>,
  allowReserved: boolean,
): string {
  return serializeDelimitedObjectValue(name, value, "%20", allowReserved);
}
//#endregion

//#region oxs:helper:sequence-decode
// The response-side decoder for JSON Lines (`application/jsonl`, `application/x-ndjson`) and JSON text sequences (RFC 7464: `application/json-seq` and every `+json-seq` subtype).
// It is reached only through the response descriptor, so a client that declares no sequential response carries none of it.
// `oxs:helper:stream-raw` is always selected alongside this region, so `saturatingAdd`, `abortCancel`, `cancelOnReturn` and `IGNORE_CANCEL_FAILURE` are used from there rather than restated here.
// The import sits inside the region because a top-level import nothing uses fails a consumer's `noUnusedLocals`.
import type { SequenceStreamFailure } from "./result.ts";

/**
 * The framing half of the decoder, split from the JSON stage so each is exercised on its own.
 * A record is the JSON text of one item before any decoding.
 */
export type SequenceFramer = {
  /** Frames one upstream chunk and returns the records it completed, in order. */
  push(chunk: Uint8Array): readonly string[];
  /** Ends the stream and returns the records that only the end of the stream completes. */
  finish(): readonly string[];
};

const SEQUENCE_LINE_FEED = "\n";
const SEQUENCE_RECORD_SEPARATOR = "\u001e";
// RFC 8259 section 2: JSON whitespace is space, tab, LF and CR, and nothing else.
const SEQUENCE_BLANK = /^[ \t\n\r]*$/u;
// RFC 7464 section 2.4: a top-level number, `true`, `false` or `null` is not self-delimited, so one that no whitespace follows may have been cut short.
// This matches such a record: a number's characters, or a non-empty prefix of one of the three literals, with nothing after it.
const SEQUENCE_POSSIBLY_TRUNCATED =
  /^[ \t\n\r]*(?:-|-?[0-9][0-9.eE+-]*|t(?:r(?:ue?)?)?|f(?:a(?:l(?:se?)?)?)?|n(?:u(?:ll?)?)?)$/u;

// A line that is empty or only JSON whitespace carries no item and is skipped.
// A CR before the LF stays in the record, where JSON.parse reads it as whitespace.
function keepJsonLine(records: string[], line: string): void {
  if (!SEQUENCE_BLANK.test(line)) {
    records.push(line);
  }
}

/** A JSON Lines framer: records end at LF, and a final line with no LF is a record at end of stream. */
export function createJsonLinesFramer(): SequenceFramer {
  // One decoder for the whole stream, so a multi-byte character may straddle a chunk boundary.
  const decoder = new TextDecoder();
  let pending = "";

  return {
    push(chunk) {
      const records: string[] = [];
      // Only the newly decoded text is searched, so a long line arriving in many chunks costs time linear in its length.
      const text = decoder.decode(chunk, { stream: true });
      let start = 0;
      let end = text.indexOf(SEQUENCE_LINE_FEED);
      while (end >= 0) {
        keepJsonLine(records, pending + text.slice(start, end));
        pending = "";
        start = end + 1;
        end = text.indexOf(SEQUENCE_LINE_FEED, start);
      }
      pending += text.slice(start);
      return records;
    },
    finish() {
      const records: string[] = [];
      keepJsonLine(records, pending + decoder.decode());
      pending = "";
      return records;
    },
  };
}

/** An RFC 7464 JSON text sequence framer: each record starts at RS and ends at the next RS or at end of stream. */
export function createJsonSeqFramer(): SequenceFramer {
  const decoder = new TextDecoder();
  let started = false;
  let record = "";

  const complete = (records: string[]): void => {
    // Section 2.1: consecutive RS octets do not denote empty elements between them.
    // Section 2.4: an element that may have been truncated MUST be dropped, and it is dropped here without being reported, since it is a value cut short rather than a record that failed to parse.
    // Every other record is emitted, and the decoder skips and reports one that does not parse, a whitespace-only one included.
    if (record !== "" && !SEQUENCE_POSSIBLY_TRUNCATED.test(record)) {
      // Section 2.2: the LF that ends each JSON text belongs to the record, not to the value.
      records.push(record.endsWith(SEQUENCE_LINE_FEED) ? record.slice(0, -1) : record);
    }
    record = "";
  };

  const consume = (records: string[], text: string): void => {
    let start = 0;
    if (!started) {
      // Section 2.1 starts every element with RS, so anything before the first one that is not whitespace is not a sequence.
      const first = text.indexOf(SEQUENCE_RECORD_SEPARATOR);
      if (!SEQUENCE_BLANK.test(first < 0 ? text : text.slice(0, first))) {
        throw new SyntaxError("JSON text sequence carries content before its first record separator");
      }
      if (first < 0) {
        return;
      }
      started = true;
      start = first + 1;
    }
    let end = text.indexOf(SEQUENCE_RECORD_SEPARATOR, start);
    while (end >= 0) {
      record += text.slice(start, end);
      complete(records);
      start = end + 1;
      end = text.indexOf(SEQUENCE_RECORD_SEPARATOR, start);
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

function sequenceStreamFailure(itemsYielded: number, cause: unknown): SequenceStreamFailure {
  return { kind: "sequence", itemsYielded, cause };
}

// Distinct from every value `JSON.parse` returns, so a skipped record cannot be mistaken for an item.
const SKIPPED_RECORD = Symbol("skipped record");

// RFC 7464 sections 2.1 and 2.3: a JSON text sequence parser continues past a record that does not parse, and can report it, so such a record goes to `onSkip` and is passed over.
// JSON Lines has no such rule, so a line that is not JSON still fails the stream.
function parsedRecord(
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
    return SKIPPED_RECORD;
  }
}

async function* sequenceItems(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  framing: "json-lines" | "json-seq",
  onItem: ((item: unknown, lossless?: unknown) => unknown) | null,
  onSkip: ((record: string, cause: unknown) => void) | null,
  lossless: LosslessJsonParseReviver | null | undefined,
  state: StreamReturnState,
): AsyncGenerator {
  const framer = framing === "json-lines" ? createJsonLinesFramer() : createJsonSeqFramer();
  const reader = body.getReader();
  state.reader = reader;
  const abort = abortCancel(signal, reader);
  // Once `return()` or `throw()` has stopped the stream the caller's abort no longer applies, so a chunk that had already arrived is still decoded, delivering the item it completes or rejecting with its decode failure, and the stream then ends at the next `yield` or read instead of rejecting with the abort reason.
  const aborted = (): boolean => signal.aborted && !state.stopped;
  let itemsYielded = 0;
  try {
    for (;;) {
      let step: ReadableStreamReadResult<Uint8Array>;
      try {
        step = await reader.read();
      } catch (cause) {
        // The cancel by `return()` or `throw()` settles this read as done and never rejects it, but a `fetch` response whose signal fired in the same tick errors its body first, rejecting the read instead; the stop wins over the caller's own abort, and a read the body itself failed is still reported unless the signal has fired too.
        if (state.stopped && signal.aborted) {
          return;
        }
        // A cancel racing an in-flight read may reject it, and a caller's own cancellation must never reach them as a stream failure.
        if (signal.aborted) {
          throw signal.reason;
        }
        throw sequenceStreamFailure(itemsYielded, cause);
      }
      // `return()` or `throw()` cancels the reader to settle this read, so an end it reports cannot be told from the body's own and never flushes a final record, even one the body really completed by ending there; a chunk that arrived first is still decoded.
      if (state.stopped && step.done) {
        return;
      }
      // Cancelling on abort is what settles the read, so an aborted stream arrives here as a completed one.
      if (aborted()) {
        throw signal.reason;
      }
      let records: readonly string[];
      try {
        records = step.done ? framer.finish() : framer.push(step.value);
      } catch (cause) {
        throw sequenceStreamFailure(itemsYielded, cause);
      }
      for (const record of records) {
        // Re-checked per record, so a consumer that aborts while handling one item does not receive the rest of the same chunk.
        if (aborted()) {
          throw signal.reason;
        }
        let item: unknown;
        try {
          item = parsedRecord(record, framing, onSkip);
          if (item === SKIPPED_RECORD) {
            continue;
          }
          if (onItem !== null) {
            // A record the plain parse accepted parses again, so the lossless parse fails nothing the plain one passed.
            item =
              lossless === undefined
                ? onItem(item)
                : onItem(item, typeof lossless === "function" ? JSON.parse(record, lossless) : item);
          }
        } catch (cause) {
          throw sequenceStreamFailure(itemsYielded, cause);
        }
        yield item;
        // Counted only once the consumer has the item.
        itemsYielded = saturatingAdd(itemsYielded, 1);
      }
      if (step.done) {
        return;
      }
    }
  } finally {
    abort.release();
    // Reached from a normal end, a failure and a `break` alike; a cancel that rejects with an upstream failure must not replace the failure being thrown.
    // Not awaited: the body may be one branch of a teed response (a `fetch` wrapper that clones it), whose cancel settles only once the other branch is cancelled too.
    void reader.cancel().catch(IGNORE_CANCEL_FAILURE);
  }
}

/**
 * Decodes a JSON Lines or JSON text sequence body into its items.
 * `onItem` is the generated per-item validate-then-transform pipeline, which throws on failure; `null` means the operation declares no per-item checking.
 * A JSON text sequence record that does not parse is skipped, as RFC 7464 sections 2.1 and 2.3 recommend, and handed to `onSkip` with the parse error; `null` skips it unreported.
 * Where `lossless` is given, `onItem` also receives each item's record parsed again with that reviver as its second argument, or the plain parse where the reviver is `null`; where it is absent no record is parsed twice.
 * Every read, framing or pipeline failure, an `onSkip` that throws and a JSON Lines line that is not JSON reject with a `SequenceStreamFailure`, and caller cancellation rejects with the signal's own reason.
 * The iterable is single-consumer: the body is read once and cannot be replayed.
 */
export function decodeJsonSequence(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  framing: "json-lines" | "json-seq",
  onItem: ((item: unknown, lossless?: unknown) => unknown) | null,
  onSkip: ((record: string, cause: unknown) => void) | null = null,
  lossless?: LosslessJsonParseReviver | null,
): AsyncIterable<unknown> {
  let consumed = false;
  return {
    [Symbol.asyncIterator](): AsyncIterator<unknown> {
      if (consumed) {
        throw new TypeError("a sequential response body can only be consumed once");
      }
      consumed = true;
      return cancelOnReturn((state) =>
        sequenceItems(body, signal, framing, onItem, onSkip, lossless, state),
      );
    },
  };
}
//#endregion

//#region oxs:helper:sequence-encode
// The JSON Lines and JSON text sequence encoders, shared by sequential request bodies and the caller's own code.
// Like the SSE frame encoder, an item is taken and framed only as the stream is read, so a bad item is an exception in the reader rather than a request-encode result.
// A source that throws on close is reporting its own cleanup, so that failure never replaces the one being reported.
const IGNORE_SEQUENCE_SOURCE_CLOSE_FAILURE = (): void => {};

// `yield*` over a synchronous iterable forwards `return` to it, so cancelling closes a synchronous source as it closes an asynchronous one.
async function* sequenceFromSync(items: Iterable<unknown>): AsyncGenerator {
  yield* items;
}

function encodeSequence(
  items: AsyncIterable<unknown> | Iterable<unknown>,
  separator: string,
  item: ((value: unknown) => unknown) | undefined,
): ReadableStream<Uint8Array> {
  // Taken here rather than in `start`, so `pull` has no case for an iterator that does not exist yet.
  const iterator =
    Symbol.asyncIterator in items ? items[Symbol.asyncIterator]() : sequenceFromSync(items);
  return new ReadableStream<Uint8Array>({
    async pull(controller) {
      const step = await iterator.next();
      if (step.done === true) {
        controller.close();
        return;
      }
      let text: string | undefined;
      try {
        text = JSON.stringify(item === undefined ? step.value : item(step.value));
        if (text === undefined) {
          throw new TypeError("sequence item is not JSON-serializable");
        }
      } catch (cause) {
        // Erroring the stream does not run `cancel`, so this is what returns the source.
        // Run inside a promise, so a `return` that throws synchronously or returns a non-promise cannot replace the failure either.
        await Promise.resolve()
          .then(() => iterator.return?.(cause))
          .catch(IGNORE_SEQUENCE_SOURCE_CLOSE_FAILURE);
        throw cause;
      }
      controller.enqueue(UTF8_ENCODER.encode(`${separator}${text}\n`));
    },
    async cancel(reason: unknown) {
      await iterator.return?.(reason);
    },
    // No read-ahead, so the first item is taken from the source only when the body is first read.
  }, { highWaterMark: 0 });
}

/** Writes each item as one JSON text followed by LF, as `application/jsonl` and `application/x-ndjson` frame it, after running `item` on it when given. */
export function encodeJsonLines(
  items: AsyncIterable<unknown> | Iterable<unknown>,
  item?: (value: unknown) => unknown,
): ReadableStream<Uint8Array> {
  return encodeSequence(items, "", item);
}

/** Writes each item as RS, one JSON text and LF, as RFC 7464 section 2.2 frames a JSON text sequence, after running `item` on it when given. */
export function encodeJsonSeq(
  items: AsyncIterable<unknown> | Iterable<unknown>,
  item?: (value: unknown) => unknown,
): ReadableStream<Uint8Array> {
  return encodeSequence(items, "\u001e", item);
}
//#endregion

//#region oxs:helper:sse-decode
// The response-side SSE parser, in its own helper region and reached only through the response
// descriptor — never through a static transport import — so a client whose operations declare no
// event-stream response carries none of this, in the emitted file or in a bundle.
//
// `oxs:helper:stream-raw` is always selected alongside this region, so `saturatingAdd`, `abortCancel`, `cancelOnReturn` and that region's `StreamFailure` import are used from there rather than restated here.
//
// `SseEvent` arrives under a local alias because `oxs:helper:sse-encode` binds the same name and is
// NOT guaranteed to be co-selected — a client selecting both regions would otherwise carry two
// bindings of one identifier. The import sits inside the region for the reason spelled out there.
import type { SseEvent as StreamedSseEvent } from "./result.ts";

// WHATWG HTML "server-sent events", id field: a value carrying U+0000 is ignored entirely. Spelled
// as a string because a NUL inside a regex literal is a lint error, and this is a membership test.
const SSE_NULL = "\u0000";
// retry field: "if the field value consists of only ASCII digits" — ASCII specifically, so a
// Unicode digit property would be wrong here, and the empty string is excluded by `+`.
const SSE_ASCII_DIGITS = /^[0-9]+$/u;
const SSE_LINE_FEED = "\n";

/** The index of the next line terminator at or after `from`, or -1 when the text carries none. */
function nextSseTerminator(text: string, from: number): number {
  const carriageReturn = text.indexOf("\r", from);
  const lineFeed = text.indexOf(SSE_LINE_FEED, from);
  if (carriageReturn < 0) {
    return lineFeed;
  }
  if (lineFeed < 0) {
    return carriageReturn;
  }
  return Math.min(carriageReturn, lineFeed);
}

/**
 * The framing half of the parser, split from the JSON stage so each is exercised on its own: this
 * one is pure WHATWG stream parsing over bytes, and `data` is the accumulated buffer before any
 * decoding.
 */
export type SseFramer = {
  /** Frames one upstream chunk and returns the events it completed, in dispatch order. */
  push(chunk: Uint8Array): readonly StreamedSseEvent<string>[];
  /** The standard's "last event ID string": committed by dispatch step 1 and never reset. */
  readonly lastEventId: string;
};

/** A WHATWG event-stream parser over the bytes of one response body. */
export function createSseFramer(): SseFramer {
  // One decoder for the whole stream, which is what makes the UTF-8 decode algorithm's "strip one
  // leading BOM" apply to the stream rather than to each chunk, and lets a multi-byte sequence —
  // the BOM included — straddle a chunk boundary.
  const decoder = new TextDecoder();
  let pendingLine = "";
  // A CR ends its line the moment it is seen; a following LF is then that same terminator's second
  // half and is swallowed, including when the pair straddles a chunk boundary. Ending the line
  // eagerly is also what dispatches a CR that turns out to be the last byte of the stream.
  let afterCarriageReturn = false;
  let data = "";
  let eventType = "";
  let retry: number | undefined;
  let lastEventIdBuffer = "";
  let lastEventId = "";
  let dispatched: StreamedSseEvent<string>[] = [];

  const dispatch = (): void => {
    // Step 1 runs before step 2's early return, and no step resets the last event ID buffer, so an
    // id-only block commits an id that every later event carries.
    lastEventId = lastEventIdBuffer;
    if (data === "") {
      // Step 2 resets the data and event type buffers and returns without dispatching. The Oasts
      // per-event `retry` is per-block by the same rule, so it is cleared here too.
      eventType = "";
      retry = undefined;
      return;
    }
    // Step 3 removes "the last character", singular — never every trailing LF. Every `data` field
    // appended a value plus an LF and step 2 already returned on an empty buffer, so there is
    // always exactly one to remove.
    const event: StreamedSseEvent<string> = { data: data.slice(0, -1) };
    // Step 6 overrides the type only when the event type buffer is non-empty.
    if (eventType !== "") {
      event.event = eventType;
    }
    // Oasts convention: `id` mirrors the last event ID string, and is absent when that is empty.
    if (lastEventId !== "") {
      event.id = lastEventId;
    }
    if (retry !== undefined) {
      event.retry = retry;
    }
    dispatched.push(event);
    // Step 7.
    data = "";
    eventType = "";
    retry = undefined;
  };

  const processLine = (line: string): void => {
    if (line === "") {
      dispatch();
      return;
    }
    if (line.startsWith(":")) {
      return;
    }
    const colon = line.indexOf(":");
    // A non-empty line with no colon is the whole line as the field name and the empty string as
    // the field value.
    const field = colon < 0 ? line : line.slice(0, colon);
    const raw = colon < 0 ? "" : line.slice(colon + 1);
    // "If value starts with a U+0020 SPACE character, remove it from value" — one, not all.
    const value = raw.startsWith(" ") ? raw.slice(1) : raw;
    if (field === "data") {
      data += `${value}${SSE_LINE_FEED}`;
      return;
    }
    if (field === "event") {
      eventType = value;
      return;
    }
    if (field === "id") {
      // A value carrying NUL leaves the buffer at its prior value rather than clearing it.
      if (!value.includes(SSE_NULL)) {
        lastEventIdBuffer = value;
      }
      return;
    }
    if (field === "retry" && SSE_ASCII_DIGITS.test(value)) {
      retry = Number.parseInt(value, 10);
    }
    // Every other field name — and a `retry` that is not all ASCII digits — is ignored.
  };

  const push = (chunk: Uint8Array): readonly StreamedSseEvent<string>[] => {
    // A fresh array per chunk: the one returned is never touched again.
    dispatched = [];
    const text = decoder.decode(chunk, { stream: true });
    let start = 0;
    while (start < text.length) {
      if (afterCarriageReturn) {
        afterCarriageReturn = false;
        if (text.startsWith(SSE_LINE_FEED, start)) {
          start += 1;
          continue;
        }
      }
      const terminator = nextSseTerminator(text, start);
      if (terminator < 0) {
        // An unterminated trailing line is held for the next chunk, and discarded unread if the
        // stream ends first.
        pendingLine += text.slice(start);
        break;
      }
      processLine(pendingLine + text.slice(start, terminator));
      pendingLine = "";
      afterCarriageReturn = !text.startsWith(SSE_LINE_FEED, terminator);
      start = terminator + 1;
    }
    return dispatched;
  };

  return {
    push,
    get lastEventId(): string {
      return lastEventId;
    },
  };
}

function sseStreamFailure(eventsYielded: number, cause: unknown): StreamFailure {
  return { kind: "sse", eventsYielded, cause };
}

function sseJsonEvent(
  framed: StreamedSseEvent<string>,
  onEvent: ((data: unknown, lossless?: unknown) => unknown) | null,
  lossless: LosslessJsonParseReviver | null | undefined,
): StreamedSseEvent<unknown> {
  // The declared schema describes the decoded value, so JSON decoding runs before the per-event pipeline, and either failing is a mid-stream failure.
  let data: unknown = JSON.parse(framed.data);
  if (onEvent !== null) {
    // Data the plain parse accepted parses again, so the lossless parse fails nothing the plain one passed.
    data =
      lossless === undefined
        ? onEvent(data)
        : onEvent(data, typeof lossless === "function" ? JSON.parse(framed.data, lossless) : data);
  }
  return { ...framed, data };
}

// The JSON number token and its integers, as a multipart text part reads them; restated here because `oxs:helper:multipart-response`, which holds that reader, is not selected beside this region.
const SSE_ID_NUMBER = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?$/u;
const SSE_ID_INT64 = /^-?(?:0|[1-9][0-9]*)$/u;

// The scalar an `id` field text carries, read as a multipart text part's text is: a finite number by the JSON number token, or under an `int64` kind a bigint by its integers, then exactly `true` or `false`, and for a `|string` kind one of its `literals` or any other text spelling no scalar, the text `null` aside.
function sseIdValue(
  scalar: ScalarPartKind,
  text: string,
  literals: readonly string[],
): number | bigint | boolean | string {
  if (scalar === "never") {
    throw new SyntaxError("SSE id field admits no value its text decodes to");
  }
  const strings = scalar.endsWith("|string");
  if (strings && literals.includes(text)) {
    return text;
  }
  if (scalar.startsWith("number") && SSE_ID_NUMBER.test(text)) {
    const value = Number(text);
    if (Number.isFinite(value)) {
      return value;
    }
  }
  if (scalar.startsWith("int64") && SSE_ID_INT64.test(text)) {
    return BigInt(text);
  }
  if (scalar.includes("boolean") && (text === "true" || text === "false")) {
    return text === "true";
  }
  if (strings && text !== "null") {
    return text;
  }
  throw new SyntaxError(`SSE id field is not the ${scalar} text its schema declares`);
}

// Declared as a method so its parameter is compared bivariantly, as the descriptor's own `onEvent` slot is: a converting pipeline names its event's wire type while the parser hands it what it framed.
type SseEventIdHookHost = {
  hook(event: unknown): unknown;
};

/**
 * The per-event pipeline of a text-data event stream whose item schema types the event's `id` (OpenAPI 3.2 §4.14.4: only a field given no explicit value type is a string).
 * Each event's `id` field text decodes by `scalar` before `onEvent` checks and converts the event, and an event with no `id` is passed on unchanged.
 * A text that is not that scalar throws a `SyntaxError`, which fails the stream as a `data` that is not JSON does.
 */
export function decodeSseEventId(
  onEvent: SseEventIdHookHost["hook"] | null,
  scalar: ScalarPartKind,
  literals: readonly string[] = [],
): (event: unknown) => unknown {
  return (framed) => {
    const event =
      typeof framed === "object" && framed !== null && "id" in framed && typeof framed.id === "string"
        ? { ...framed, id: sseIdValue(scalar, framed.id, literals) }
        : framed;
    return onEvent === null ? event : onEvent(event);
  };
}

// In text mode the declared schema describes the whole event with `data` as its raw field text, so the pipeline receives the framed event and what it returns is the item.
function sseTextEvent(
  framed: StreamedSseEvent<string>,
  onEvent: ((data: unknown) => unknown) | null,
): unknown {
  return onEvent === null ? framed : onEvent(framed);
}

async function* sseEvents(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  onEvent: ((data: unknown, lossless?: unknown) => unknown) | null,
  dataMode: "json" | "text",
  onFrame: ((event: StreamedSseEvent<string>) => void) | null,
  lossless: LosslessJsonParseReviver | null | undefined,
  state: StreamReturnState,
): AsyncGenerator {
  const framer = createSseFramer();
  const reader = body.getReader();
  state.reader = reader;
  const abort = abortCancel(signal, reader);
  // Once `return()` or `throw()` has stopped the stream the caller's abort no longer applies, so a chunk that had already arrived is still decoded, delivering the item it completes or rejecting with its decode failure, and the stream then ends at the next `yield` or read instead of rejecting with the abort reason.
  const aborted = (): boolean => signal.aborted && !state.stopped;
  let eventsYielded = 0;
  try {
    for (;;) {
      let step: ReadableStreamReadResult<Uint8Array>;
      try {
        step = await reader.read();
      } catch (cause) {
        // The cancel by `return()` or `throw()` settles this read as done and never rejects it, but a `fetch` response whose signal fired in the same tick errors its body first, rejecting the read instead; the stop wins over the caller's own abort, and a read the body itself failed is still reported unless the signal has fired too.
        if (state.stopped && signal.aborted) {
          return;
        }
        // The abort check precedes the failure here for the same reason it does below: a cancel racing an in-flight read settles it either way — resolved as done, or rejected with the abort error, depending on the host — and a caller's cancellation must never reach them dressed as a mid-stream stream failure.
        // Which of the two happens is not something to depend on.
        if (signal.aborted) {
          throw signal.reason;
        }
        throw sseStreamFailure(eventsYielded, cause);
      }
      // Before the done check: cancelling on abort is what settles the read, so an aborted stream
      // arrives here as a completed one and must reject with the caller's own reason.
      if (aborted()) {
        throw signal.reason;
      }
      // This is also how the end that `return()` or `throw()` causes by cancelling the reader ends the stream: an event stream flushes nothing at its end, so that end needs no check of its own.
      if (step.done) {
        return;
      }
      for (const framed of framer.push(step.value)) {
        // One chunk can carry several complete frames, and the caller may abort while its loop body
        // is handling the first. Re-checked per frame, not per read, so a cancelled consumer's body
        // does not run again for events that happened to arrive in the same chunk.
        if (aborted()) {
          throw signal.reason;
        }
        let event: unknown;
        try {
          // The envelope check sees the event as framed, with `data` still its raw text, before anything decodes it.
          if (onFrame !== null) {
            onFrame(framed);
          }
          event =
            dataMode === "text"
              ? sseTextEvent(framed, onEvent)
              : sseJsonEvent(framed, onEvent, lossless);
        } catch (cause) {
          throw sseStreamFailure(eventsYielded, cause);
        }
        yield event;
        // Counted only once the consumer has the event: framing, decoding and the per-event
        // pipeline all succeeded before this point.
        eventsYielded = saturatingAdd(eventsYielded, 1);
      }
    }
  } finally {
    abort.release();
    // Reached from a normal end, from a failure, and from a `break` out of a `for await` alike.
    // An upstream failure makes the cancel itself reject with that same error, which must not replace the failure being thrown.
    // Not awaited: the body may be one branch of a teed response (a `fetch` wrapper that clones it), whose cancel settles only once the other branch is cancelled too.
    void reader.cancel().catch(IGNORE_CANCEL_FAILURE);
  }
}

/**
 * Decodes a `text/event-stream` body into its events. `onEvent` is the generated per-event
 * validate-then-transform pipeline, which throws on failure; `null` means the operation declares no
 * per-event checking. The iterable is single-consumer: the body is read once and cannot be replayed.
 *
 * `data` picks how an event's data reaches the pipeline.
 * `"json"` JSON-decodes it and yields the event with the pipeline's result as its `data`.
 * `"text"` leaves it as the raw field text, hands the pipeline the whole framed event, and yields what the pipeline returns.
 *
 * `onFrame` is the generated check of the event envelope, run on each framed event before `data` is decoded and before `onEvent`, in either mode.
 * Its return value is ignored, and a throw fails the stream exactly as an `onEvent` failure does.
 *
 * Where `lossless` is given, `onEvent` in JSON mode also receives each event's data parsed again with that reviver as its second argument, or the plain parse where the reviver is `null`; where it is absent no data is parsed twice. Text mode parses nothing and ignores it.
 */
export function decodeSseStream(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  onEvent: ((data: unknown, lossless?: unknown) => unknown) | null,
  data?: "json",
  onFrame?: ((event: StreamedSseEvent<string>) => void) | null,
  lossless?: LosslessJsonParseReviver | null,
): AsyncIterable<StreamedSseEvent<unknown>>;
export function decodeSseStream(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  onEvent: ((data: unknown, lossless?: unknown) => unknown) | null,
  data: "json" | "text",
  onFrame?: ((event: StreamedSseEvent<string>) => void) | null,
  lossless?: LosslessJsonParseReviver | null,
): AsyncIterable<unknown>;
export function decodeSseStream(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  onEvent: ((data: unknown, lossless?: unknown) => unknown) | null,
  data: "json" | "text" = "json",
  onFrame: ((event: StreamedSseEvent<string>) => void) | null = null,
  lossless?: LosslessJsonParseReviver | null,
): AsyncIterable<unknown> {
  let consumed = false;
  return {
    [Symbol.asyncIterator](): AsyncIterator<unknown> {
      if (consumed) {
        throw new TypeError("an event stream response body can only be consumed once");
      }
      consumed = true;
      return cancelOnReturn((state) =>
        sseEvents(body, signal, onEvent, data, onFrame, lossless, state),
      );
    },
  };
}
//#endregion

//#region oxs:helper:sse-encode
// The import sits inside the region, not at the top of the file: a top-level import would be
// emitted for every client, and one that nothing in the rendered helper subset uses fails a
// consumer's `noUnusedLocals`. Relative `.ts` suffixes are contractual — the Rust embedding engine
// rewrites them to the configured emit extension — and `result.ts` is emitted for every client, so
// this resolves wherever the region lands.
import type { SseEvent } from "./result.ts";

// The Oasts-owned SSE frame encoders, shared by streaming request bodies and the msw stream resolver so both sides of a round trip frame identically.
// For an OpenAPI 3.0/3.1 event stream the request body is bytes, and the caller frames them with these exports directly.
// For an OpenAPI 3.2 event stream the request body is an iterable of events, which `iterableBody` frames with one of them after dispatch.
// Either way every failure they can raise happens while the stream is being read, which is after the request was dispatched, so it surfaces as fetch's own rejection, which the result reports as a network failure.
//
// Field values are checked, never escaped. SSE defines no escape for a line terminator inside a
// field, so a value carrying one cannot be represented at all — refusing it is the only option
// that does not silently reframe the stream into different events than the caller wrote. An `id`
// carrying U+0000 is refused for the same reason one layer up: a conforming parser ignores that
// field entirely, so the stream's last event id would silently disagree with what was sent.
// A source that throws on close is telling us about its own cleanup, not about the failure being
// reported; swallowing it keeps the caller's error intact.
const IGNORE_ITERATOR_CLOSE_FAILURE = (): void => {};

const SSE_UNFRAMABLE = /[\r\n]/u;
// A plain string rather than a character class: a NUL inside a regex literal is a lint error,
// and this check is a membership test, not a pattern.
const SSE_NUL = "\u0000";

function sseField(name: "event" | "id", value: string): string {
  if (SSE_UNFRAMABLE.test(value) || (name === "id" && value.includes(SSE_NUL))) {
    throw new TypeError(`SSE ${name} field carries a character that cannot be framed`);
  }
  return `${name}: ${value}\n`;
}

/** The `event`, `id` and `retry` lines that precede an event's data, in that order. */
function sseFieldLines(event: {
  readonly event?: string;
  readonly id?: string;
  readonly retry?: number;
}): string {
  let frame = "";
  if (event.event !== undefined) {
    frame += sseField("event", event.event);
  }
  if (event.id !== undefined) {
    frame += sseField("id", event.id);
  }
  if (event.retry !== undefined) {
    if (!Number.isSafeInteger(event.retry) || event.retry < 0) {
      throw new TypeError("SSE retry field must be a non-negative safe integer");
    }
    frame += `retry: ${String(event.retry)}\n`;
  }
  return frame;
}

function encodeSseFrame<TData>(
  event: SseEvent<TData>,
  item: ((value: unknown) => unknown) | undefined,
): string {
  const data = JSON.stringify(item === undefined ? event.data : item(event.data));
  if (data === undefined) {
    throw new TypeError("SSE event data is not JSON-serializable");
  }
  return `${sseFieldLines(event)}data: ${data}\n\n`;
}

// A text event's `id` is a string, or the scalar its item schema types it as, written as the text the receiving side decodes back by that schema; no receiver reads `NaN` or an infinity back as the number it was.
function sseIdText(value: unknown): string {
  if (typeof value === "string") {
    return value;
  }
  if (typeof value === "number" && !Number.isFinite(value)) {
    throw new TypeError("SSE id field must be a finite number");
  }
  if (typeof value === "number" || typeof value === "boolean" || typeof value === "bigint") {
    return String(value);
  }
  throw new TypeError("SSE id field must be a string, number, boolean or bigint");
}

// A text event arrives untyped, so each member is checked before it is framed and a fresh event is built from the checked members only.
function sseTextEventOf(value: unknown): SseEvent<string> {
  if (
    typeof value !== "object" ||
    value === null ||
    !("data" in value) ||
    typeof value.data !== "string"
  ) {
    throw new TypeError("SSE text event data must be a string");
  }
  const event: SseEvent<string> = { data: value.data };
  if ("event" in value && value.event !== undefined) {
    if (typeof value.event !== "string") {
      throw new TypeError("SSE event field must be a string");
    }
    event.event = value.event;
  }
  if ("id" in value && value.id !== undefined) {
    event.id = sseIdText(value.id);
  }
  if ("retry" in value && value.retry !== undefined) {
    if (typeof value.retry !== "number") {
      throw new TypeError("SSE retry field must be a non-negative safe integer");
    }
    event.retry = value.retry;
  }
  return event;
}

function encodeSseTextFrame(value: unknown): string {
  const event = sseTextEventOf(value);
  // Each LF in the text starts another `data` line, which the parser joins back with LF.
  // A CR is a line terminator to the parser too and would come back as an LF, so it cannot round-trip.
  if (event.data.includes("\r")) {
    throw new TypeError("SSE text data carries a CR, which cannot be framed");
  }
  let lines = "";
  for (const line of event.data.split("\n")) {
    lines += `data: ${line}\n`;
  }
  return `${sseFieldLines(event)}${lines}\n`;
}

// `yield*` over a synchronous iterable forwards `return` to it, so cancelling closes a synchronous source as it closes an asynchronous one.
async function* sseFromSync<T>(events: Iterable<T>): AsyncGenerator<T> {
  yield* events;
}

/** Frames typed events as a `text/event-stream` byte stream, with each event's data written as JSON, after running `item` on it when given. */
export function encodeSseEvents<TData>(
  events: AsyncIterable<SseEvent<TData>> | Iterable<SseEvent<TData>>,
  item?: (value: unknown) => unknown,
): ReadableStream<Uint8Array> {
  return sseFrameStream(events, (event) => encodeSseFrame(event, item));
}

/**
 * Frames events as a `text/event-stream` byte stream, with each event's data written as its raw text.
 * The data must be a string; each LF in it becomes another `data` line, and a CR is refused because it cannot round-trip.
 */
export function encodeSseTextEvents(
  events: AsyncIterable<unknown> | Iterable<unknown>,
): ReadableStream<Uint8Array> {
  return sseFrameStream(events, encodeSseTextFrame);
}

function sseFrameStream<T>(
  events: AsyncIterable<T> | Iterable<T>,
  frameOf: (event: T) => string,
): ReadableStream<Uint8Array> {
  const encoder = new TextEncoder();
  // Taken here rather than in `start`, which would leave `pull` with an `undefined` case that the streams contract says can never happen — `start` always runs first — and therefore a branch no test could ever reach.
  const iterator =
    Symbol.asyncIterator in events ? events[Symbol.asyncIterator]() : sseFromSync(events);
  return new ReadableStream<Uint8Array>({
    async pull(controller) {
      const step = await iterator.next();
      if (step.done === true) {
        controller.close();
        return;
      }
      let frame: string;
      try {
        frame = frameOf(step.value);
      } catch (cause) {
        // Erroring the stream does not run `cancel`, so without this the source iterable is never
        // returned and a generator's own cleanup — a `finally`, an open handle — is held for as
        // long as the caller's scope lives. The original failure is what the reader must see, so
        // the close is best-effort and never replaces it.
        // Run inside a promise, so a `return` that throws synchronously or returns a non-promise cannot replace the failure either.
        await Promise.resolve()
          .then(() => iterator.return?.(cause))
          .catch(IGNORE_ITERATOR_CLOSE_FAILURE);
        throw cause;
      }
      controller.enqueue(encoder.encode(frame));
    },
    async cancel(reason: unknown) {
      // Cancellation has to reach the source iterable, or a generator holding a resource keeps it
      // for as long as the caller's own scope lives.
      await iterator.return?.(reason);
    },
    // No read-ahead, so the first event is taken from the source only when the body is first read.
  }, { highWaterMark: 0 });
}
//#endregion

//#region oxs:helper:stream-raw
// The raw response byte stream, reached only through the response descriptor for the same reason
// the multipart and SSE response decoders are: a client whose operations declare no streaming
// response links none of this. `oxs:helper:sse-decode` is never selected without this region, and
// uses `saturatingAdd`, `abortCancel` and this `StreamFailure` import rather than restating them —
// which is also why the import lives here and not there: this region can be selected alone, that
// one cannot.
import type { StreamFailure } from "./result.ts";

/**
 * One step of stream progress, pinned at `Number.MAX_SAFE_INTEGER`. Both stream counters report
 * `min(actual, MAX_SAFE_INTEGER)`, so a stream that outruns the representable range holds the
 * ceiling instead of drifting into an imprecise float — and never fails or alters the stream.
 */
export function saturatingAdd(total: number, step: number): number {
  const sum = total + step;
  return sum > Number.MAX_SAFE_INTEGER ? Number.MAX_SAFE_INTEGER : sum;
}

// Caller cancellation has to reach a read that may never settle on its own, and cancelling the
// upstream reader is what settles it: a cancelled read resolves as done, so both consumers below
// re-check `signal.aborted` right after every read instead of racing a promise. Racing would attach
// one reaction per chunk to a promise that never settles on a healthy stream — unbounded growth on
// exactly the long-lived streams this exists for. `release` drops the listener once the stream is
// done with it.
type StreamAbort = { readonly release: () => void };

// The teardown for a signal that was already aborted when the stream started: no listener was ever
// registered, so there is nothing to drop.
const NO_ABORT_LISTENER = (): void => {};

// Cancelling a body that has already failed rejects with that same failure. Every cancel here is
// part of tearing the stream down, so that rejection is dropped rather than left to surface as an
// unhandled rejection or to replace the failure actually being reported.
const IGNORE_CANCEL_FAILURE = (): void => {};

function abortCancel(
  signal: AbortSignal,
  reader: ReadableStreamDefaultReader<Uint8Array>,
): StreamAbort {
  if (signal.aborted) {
    void reader.cancel(signal.reason).catch(IGNORE_CANCEL_FAILURE);
    return { release: NO_ABORT_LISTENER };
  }
  const onAbort = (): void => {
    void reader.cancel(signal.reason).catch(IGNORE_CANCEL_FAILURE);
  };
  signal.addEventListener("abort", onAbort, { once: true });
  return {
    release: (): void => {
      signal.removeEventListener("abort", onAbort);
    },
  };
}

// What a stream decoder's generator shares with the iterator wrapping it: the reader once the generator has taken it, and whether `return()` or `throw()` has asked it to stop.
type StreamReturnState = {
  reader: ReadableStreamDefaultReader<Uint8Array> | null;
  stopped: boolean;
};

/**
 * Wraps a stream decoder's generator so that `return()` and `throw()` settle even while a `next()` is still waiting on the body.
 * A generator queues either call behind a pending `next()`, so on a stalled body both would wait for more bytes; marking the generator `stopped` and cancelling the reader first settles the pending read, the generator ends there without judging the end that read reports, and the queued call then completes.
 * That end cannot be told from one the body reached in the same tick, so a final record only the end of the body completes is not delivered and a body cut short is not reported.
 * A read that had already returned a chunk is still decoded, so the pending `next()` receives the first item the chunk completes, or rejects if the chunk does not decode, and the queued call lands at that `yield`.
 * A `return()` or `throw()` before the first `next()` cancels nothing, because the generator has not taken its reader yet.
 * Like the generator it stands in for, the wrapper is its own async iterable and, where the host has `Symbol.asyncDispose`, disposes by calling `return()` and resolving `undefined`.
 */
function cancelOnReturn(
  start: (state: StreamReturnState) => AsyncGenerator,
): AsyncIterator<unknown> & AsyncIterable<unknown> {
  const state: StreamReturnState = { reader: null, stopped: false };
  const generator = start(state);
  // The host's `Symbol.asyncDispose`, or `undefined` on a host without explicit resource management; read by name so the module compiles against a lib that does not declare it, and here rather than at module level so a bundle that never wraps a stream drops the lookup.
  const asyncDispose: unknown = Reflect.get(Symbol, "asyncDispose");
  const halt = (): void => {
    state.stopped = true;
    if (state.reader !== null) {
      void state.reader.cancel().catch(IGNORE_CANCEL_FAILURE);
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

/**
 * Passes an upstream response body through chunk for chunk, counting the bytes successfully read so
 * a mid-stream failure can report how far the caller got. An upstream read failure errors the
 * stream with a `StreamFailure`; caller cancellation cancels the upstream body and errors with the
 * signal's own abort reason, never with a synthesized failure.
 */
export function readRawStream(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
): ReadableStream<Uint8Array> {
  const reader = body.getReader();
  const abort = abortCancel(signal, reader);
  let bytesRead = 0;
  return new ReadableStream<Uint8Array>({
    async pull(controller) {
      let step: ReadableStreamReadResult<Uint8Array>;
      try {
        step = await reader.read();
      } catch (cause) {
        abort.release();
        // A read rejected by the caller's own cancellation is a cancellation, not a stream
        // failure — the host decides whether an aborted in-flight read resolves as done or
        // rejects, and the reported reason must not depend on which.
        if (signal.aborted) {
          controller.error(signal.reason);
          return;
        }
        void reader.cancel(cause).catch(IGNORE_CANCEL_FAILURE);
        const failure: StreamFailure = { kind: "raw", bytesRead, cause };
        controller.error(failure);
        return;
      }
      // Before the done check: cancelling on abort is what settles the read, so an aborted stream
      // arrives here as a completed one and must error with the caller's reason, not close.
      if (signal.aborted) {
        abort.release();
        controller.error(signal.reason);
        return;
      }
      if (step.done) {
        abort.release();
        controller.close();
        return;
      }
      bytesRead = saturatingAdd(bytesRead, step.value.byteLength);
      controller.enqueue(step.value);
    },
    cancel(reason: unknown) {
      abort.release();
      // Cancelling an already-errored stream rejects with its stored error, and this cancel runs on the ordinary teardown path — a `break` out of a `for await`, a `pipeTo` without `preventCancel`.
      // That rejection is the bare upstream cause rather than the failure envelope this module exists to provide, so it is swallowed, as the SSE teardown swallows it.
      // Not awaited: the body may be one branch of a teed response (a `fetch` wrapper that clones it), whose cancel settles only once the other branch is cancelled too, and the consumer's cancel would wait on it.
      void reader.cancel(reason).catch(IGNORE_CANCEL_FAILURE);
    },
    // No read-ahead: upstream is read only for a read the consumer has asked for. With the default
    // of 1 the stream pulls again as soon as a chunk is handed over, and an upstream failure on that
    // pull errors the stream before the consumer's `break` — the break then rejects with a failure
    // the consumer never read, and whether it does depends on the host's microtask scheduling.
  }, { highWaterMark: 0 });
}
//#endregion
