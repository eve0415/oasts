// What the client's response decoder and the MSW request decoder each make of one multipart part, under seven declared part policies and thirteen received part Content-Types, so the cells where the two runtimes disagree are written down rather than discovered. NEVER regenerate these from implementation output: every outcome is hand-derived from the rules cited below, separately for each runtime, and the implementations are written to satisfy them.
//
// Each cell is a `multipart/form-data` body under the boundary `b` with one part named `n`, whose body is the byte `5` and whose Content-Type is the received one, or absent.
// The client reads it as a response, the MSW runtime as a request, each under the part plan the compiler emits for the policy: P1 to P6 decode by name with an `integer` property schema, and P7 decodes by position, as array-modelled form data whose one slot is `{ n: {} }`, since only a part decoded by position or nested whose schema constrains nothing takes the plan that mixes text and byte media.
//
// Rules, with the clauses the outcomes depend on:
//
//   Client: a part planned with one payload (a fixed media, or the lone range `text/*`) is decoded by that payload whatever its Content-Type says. A part planned by its media takes the listed media whose type and subtype equal its Content-Type's, parameters dropped on both sides and case ignored, then a range of its type, then `*/*`, the first listed winning a tie; it reads a missing Content-Type as `text/plain` (RFC 7578 section 4.4) and reads anything else only as far as the essence before the first `;`, so a range or an unparsable Content-Type is matched as written. A part carrying a number that matches none is refused, and a part mixing text and bytes that matches none is its raw bytes.
//   MSW: every part takes the listed media by the same score, and reads a missing Content-Type as `text/plain`, but parses the Content-Type strictly (RFC 9110 section 8.3.1). Outside the part that mixes text and bytes, it refuses a Content-Type that does not parse, a received range (no part's own Content-Type can be one), and a type outside the declared set. The part that mixes text and bytes is its raw bytes when its Content-Type does not parse or matches none of its media, so it can differ from the client where the client's essence matches a media and the strict parse fails, such as `application/json; charset="utf-8` (unterminated); no received type below is such a case.
//   Both: the JSON payload parses `5` as 5 and the text payload converts `5` to 5 by the scalar rule of an `integer` schema, so only the byte payload decodes `5` differently, as the one byte 0x35.

import type { MultipartResponseContent } from "../serialize.ts";
import type { MultipartValueDescriptor } from "../msw-project.ts";

export type PartMatrixOutcome =
  /** The part decodes to the number 5, from JSON or from its converted text. */
  | { readonly kind: "decoded"; readonly value: number }
  /** The part decodes to its raw bytes. */
  | { readonly kind: "bytes"; readonly value: readonly number[] }
  /** The part, and so the whole body, is refused. */
  | { readonly kind: "refused" };

export type PartMatrixReason =
  | "client-checks-no-fixed-media"
  | "client-checks-no-lone-range"
  | "msw-refuses-a-received-range"
  | "msw-refuses-an-unparsable-type";

/** Why a cell's two outcomes differ. */
export const PART_MATRIX_REASONS = {
  "client-checks-no-fixed-media":
    "the client decodes a part with one fixed media whatever its Content-Type, while MSW refuses a type outside the declared set",
  "client-checks-no-lone-range":
    "the client plans a part whose only media is the range `text/*` as a text part and checks nothing, while MSW refuses a type outside that range",
  "msw-refuses-a-received-range":
    "MSW refuses a received range, which no part's own Content-Type can be, while the client matches it as written or never checks it",
  "msw-refuses-an-unparsable-type":
    "MSW refuses a Content-Type that does not parse, while the client reads only its essence or never checks it",
} as const satisfies Record<PartMatrixReason, string>;

export type PartMatrixPolicyId = "P1" | "P2" | "P3" | "P4" | "P5" | "P6" | "P7";

export type PartMatrixPolicy = {
  /** The part's Encoding Object `contentType`. */
  readonly declared: string;
  readonly framing: "by name" | "by position";
  /** The part plan the compiler emits for the client's response decoder. */
  readonly client: MultipartResponseContent;
  /** The part descriptor the compiler emits for the MSW request decoder. */
  readonly msw: MultipartValueDescriptor;
};

export const PART_MATRIX_POLICIES = {
  P1: {
    declared: "application/json",
    framing: "by name",
    client: { payload: "json" },
    msw: { payload: "json", contentType: { kind: "fixed", value: "application/json" } },
  },
  P2: {
    declared: "text/plain",
    framing: "by name",
    client: { payload: "text", scalar: "number" },
    msw: { payload: "text", scalar: "number", contentType: { kind: "fixed", value: "text/plain" } },
  },
  P3: {
    declared: "application/json, text/plain",
    framing: "by name",
    client: {
      payload: "selected",
      admitted: ["application/json", "text/plain"],
      payloads: ["json", "text"],
      scalar: "number",
    },
    msw: {
      payload: "json",
      scalar: "number",
      contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
      payloads: ["json", "text"],
    },
  },
  P4: {
    declared: "application/json; charset=utf-8, text/plain",
    framing: "by name",
    client: {
      payload: "selected",
      admitted: ["application/json; charset=utf-8", "text/plain"],
      payloads: ["json", "text"],
      scalar: "number",
    },
    msw: {
      payload: "json",
      scalar: "number",
      contentType: {
        kind: "selected",
        admitted: ["application/json; charset=utf-8", "text/plain"],
      },
      payloads: ["json", "text"],
    },
  },
  P5: {
    declared: "application/json, */*",
    framing: "by name",
    client: {
      payload: "selected",
      admitted: ["application/json", "*/*"],
      payloads: ["json", "text"],
      scalar: "number",
    },
    msw: {
      payload: "json",
      scalar: "number",
      contentType: { kind: "selected", admitted: ["application/json", "*/*"] },
      payloads: ["json", "text"],
    },
  },
  P6: {
    declared: "text/*",
    framing: "by name",
    client: { payload: "text", scalar: "number" },
    msw: {
      payload: "text",
      scalar: "number",
      contentType: { kind: "selected", admitted: ["text/*"] },
      payloads: ["text"],
    },
  },
  P7: {
    declared: "application/json, application/octet-stream",
    framing: "by position",
    client: {
      payload: "selected",
      admitted: ["application/json", "application/octet-stream"],
      payloads: ["json", "binary"],
    },
    msw: {
      payload: "json",
      contentType: { kind: "selected", admitted: ["application/json", "application/octet-stream"] },
      payloads: ["json", "binary"],
    },
  },
} as const satisfies Record<PartMatrixPolicyId, PartMatrixPolicy>;

/** The received part Content-Types, `undefined` for a part sent without one. */
export const PART_MATRIX_RECEIVED = [
  undefined,
  "application/json",
  "application/json; charset=utf-8",
  "APPLICATION/JSON",
  "application/json;",
  "text/plain",
  "text/plain; charset=utf-8",
  "text/csv",
  "application/xml",
  "application/octet-stream",
  "text/*",
  "*/*",
  "application/",
] as const;

export type PartMatrixCell = {
  readonly policy: PartMatrixPolicyId;
  readonly received: (typeof PART_MATRIX_RECEIVED)[number];
  readonly client: PartMatrixOutcome;
  readonly msw: PartMatrixOutcome;
  /** Present exactly where the two outcomes differ. */
  readonly differs?: PartMatrixReason;
};

const FIVE = { kind: "decoded", value: 5 } as const;
const BYTES = { kind: "bytes", value: [0x35] } as const;
const REFUSED = { kind: "refused" } as const;

export const PART_MATRIX_CELLS: readonly PartMatrixCell[] = [
  {
    policy: "P1",
    received: undefined,
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  { policy: "P1", received: "application/json", client: FIVE, msw: FIVE },
  { policy: "P1", received: "application/json; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P1", received: "APPLICATION/JSON", client: FIVE, msw: FIVE },
  { policy: "P1", received: "application/json;", client: FIVE, msw: FIVE },
  {
    policy: "P1",
    received: "text/plain",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P1",
    received: "text/plain; charset=utf-8",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P1",
    received: "text/csv",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P1",
    received: "application/xml",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P1",
    received: "application/octet-stream",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P1",
    received: "text/*",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-a-received-range",
  },
  {
    policy: "P1",
    received: "*/*",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-a-received-range",
  },
  {
    policy: "P1",
    received: "application/",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-an-unparsable-type",
  },

  { policy: "P2", received: undefined, client: FIVE, msw: FIVE },
  {
    policy: "P2",
    received: "application/json",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P2",
    received: "application/json; charset=utf-8",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P2",
    received: "APPLICATION/JSON",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P2",
    received: "application/json;",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  { policy: "P2", received: "text/plain", client: FIVE, msw: FIVE },
  { policy: "P2", received: "text/plain; charset=utf-8", client: FIVE, msw: FIVE },
  {
    policy: "P2",
    received: "text/csv",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P2",
    received: "application/xml",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P2",
    received: "application/octet-stream",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-fixed-media",
  },
  {
    policy: "P2",
    received: "text/*",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-a-received-range",
  },
  {
    policy: "P2",
    received: "*/*",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-a-received-range",
  },
  {
    policy: "P2",
    received: "application/",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-an-unparsable-type",
  },

  { policy: "P3", received: undefined, client: FIVE, msw: FIVE },
  { policy: "P3", received: "application/json", client: FIVE, msw: FIVE },
  { policy: "P3", received: "application/json; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P3", received: "APPLICATION/JSON", client: FIVE, msw: FIVE },
  { policy: "P3", received: "application/json;", client: FIVE, msw: FIVE },
  { policy: "P3", received: "text/plain", client: FIVE, msw: FIVE },
  { policy: "P3", received: "text/plain; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P3", received: "text/csv", client: REFUSED, msw: REFUSED },
  { policy: "P3", received: "application/xml", client: REFUSED, msw: REFUSED },
  { policy: "P3", received: "application/octet-stream", client: REFUSED, msw: REFUSED },
  { policy: "P3", received: "text/*", client: REFUSED, msw: REFUSED },
  { policy: "P3", received: "*/*", client: REFUSED, msw: REFUSED },
  { policy: "P3", received: "application/", client: REFUSED, msw: REFUSED },

  { policy: "P4", received: undefined, client: FIVE, msw: FIVE },
  { policy: "P4", received: "application/json", client: FIVE, msw: FIVE },
  { policy: "P4", received: "application/json; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P4", received: "APPLICATION/JSON", client: FIVE, msw: FIVE },
  { policy: "P4", received: "application/json;", client: FIVE, msw: FIVE },
  { policy: "P4", received: "text/plain", client: FIVE, msw: FIVE },
  { policy: "P4", received: "text/plain; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P4", received: "text/csv", client: REFUSED, msw: REFUSED },
  { policy: "P4", received: "application/xml", client: REFUSED, msw: REFUSED },
  { policy: "P4", received: "application/octet-stream", client: REFUSED, msw: REFUSED },
  { policy: "P4", received: "text/*", client: REFUSED, msw: REFUSED },
  { policy: "P4", received: "*/*", client: REFUSED, msw: REFUSED },
  { policy: "P4", received: "application/", client: REFUSED, msw: REFUSED },

  { policy: "P5", received: undefined, client: FIVE, msw: FIVE },
  { policy: "P5", received: "application/json", client: FIVE, msw: FIVE },
  { policy: "P5", received: "application/json; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P5", received: "APPLICATION/JSON", client: FIVE, msw: FIVE },
  { policy: "P5", received: "application/json;", client: FIVE, msw: FIVE },
  { policy: "P5", received: "text/plain", client: FIVE, msw: FIVE },
  { policy: "P5", received: "text/plain; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P5", received: "text/csv", client: FIVE, msw: FIVE },
  { policy: "P5", received: "application/xml", client: FIVE, msw: FIVE },
  { policy: "P5", received: "application/octet-stream", client: FIVE, msw: FIVE },
  {
    policy: "P5",
    received: "text/*",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-a-received-range",
  },
  {
    policy: "P5",
    received: "*/*",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-a-received-range",
  },
  {
    policy: "P5",
    received: "application/",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-an-unparsable-type",
  },

  { policy: "P6", received: undefined, client: FIVE, msw: FIVE },
  {
    policy: "P6",
    received: "application/json",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-lone-range",
  },
  {
    policy: "P6",
    received: "application/json; charset=utf-8",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-lone-range",
  },
  {
    policy: "P6",
    received: "APPLICATION/JSON",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-lone-range",
  },
  {
    policy: "P6",
    received: "application/json;",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-lone-range",
  },
  { policy: "P6", received: "text/plain", client: FIVE, msw: FIVE },
  { policy: "P6", received: "text/plain; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P6", received: "text/csv", client: FIVE, msw: FIVE },
  {
    policy: "P6",
    received: "application/xml",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-lone-range",
  },
  {
    policy: "P6",
    received: "application/octet-stream",
    client: FIVE,
    msw: REFUSED,
    differs: "client-checks-no-lone-range",
  },
  {
    policy: "P6",
    received: "text/*",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-a-received-range",
  },
  {
    policy: "P6",
    received: "*/*",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-a-received-range",
  },
  {
    policy: "P6",
    received: "application/",
    client: FIVE,
    msw: REFUSED,
    differs: "msw-refuses-an-unparsable-type",
  },

  { policy: "P7", received: undefined, client: BYTES, msw: BYTES },
  { policy: "P7", received: "application/json", client: FIVE, msw: FIVE },
  { policy: "P7", received: "application/json; charset=utf-8", client: FIVE, msw: FIVE },
  { policy: "P7", received: "APPLICATION/JSON", client: FIVE, msw: FIVE },
  { policy: "P7", received: "application/json;", client: FIVE, msw: FIVE },
  { policy: "P7", received: "text/plain", client: BYTES, msw: BYTES },
  { policy: "P7", received: "text/plain; charset=utf-8", client: BYTES, msw: BYTES },
  { policy: "P7", received: "text/csv", client: BYTES, msw: BYTES },
  { policy: "P7", received: "application/xml", client: BYTES, msw: BYTES },
  { policy: "P7", received: "application/octet-stream", client: BYTES, msw: BYTES },
  { policy: "P7", received: "text/*", client: BYTES, msw: BYTES },
  { policy: "P7", received: "*/*", client: BYTES, msw: BYTES },
  { policy: "P7", received: "application/", client: BYTES, msw: BYTES },
];

const ENCODER = new TextEncoder();

/** The cell's body: one part named `n` carrying `5` under the boundary `b`. */
export function partMatrixBody(received: string | undefined): Uint8Array<ArrayBuffer> {
  const contentType = received === undefined ? "" : `Content-Type: ${received}\r\n`;
  return ENCODER.encode(
    `--b\r\nContent-Disposition: form-data; name="n"\r\n${contentType}\r\n5\r\n--b--`,
  );
}

/** The cell's name in a test report. */
export function partMatrixCellName(cell: PartMatrixCell): string {
  const policy = PART_MATRIX_POLICIES[cell.policy];
  return `${cell.policy} (${policy.declared}) receiving ${cell.received ?? "no Content-Type"}`;
}
