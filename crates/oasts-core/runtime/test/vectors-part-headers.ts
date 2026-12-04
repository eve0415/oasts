// Frozen multipart part-header vectors. NEVER regenerate these from implementation output: every expected value is hand-written from the cited text, and the implementations are written to satisfy them, never the reverse.
//
// Each vector is a `multipart/form-data` body under the boundary `b` with one part, whose body is `x` and whose Content-Type is `text/plain`.
// The MSW runtime reads it as a request decoded by name, by position and streamed, under a text part named `name` that may carry a filename; the client runtime reads it as a `multipart/form-data` response.
//
// Sources, with the clauses the vectors below depend on:
//
//   RFC 2046 section 5.1.1, as the client's buffered part-header reader applies it: a header line ends at an LF, with or without the CR before it, and the blank line that ends the header fields is an LF or a CR LF.

const encoder = new TextEncoder();

/** The bytes of the given text, as UTF-8, and raw bytes, in order. */
const u8 = (...chunks: readonly (string | readonly number[])[]): readonly number[] =>
  chunks.flatMap((chunk) => (typeof chunk === "string" ? [...encoder.encode(chunk)] : chunk));

export type PartHeaderOutcome =
  /** The body decodes to this object of the part's name and its text. */
  | { readonly kind: "decoded"; readonly value: Readonly<Record<string, string>> }
  /** The part is refused, with this message as the cause of the failure. */
  | { readonly kind: "refused"; readonly message: string | RegExp };

export type PartHeaderVector = {
  readonly cite: string;
  readonly description: string;
  /** The part name the reader declares. */
  readonly name: string;
  readonly body: readonly number[];
  /** The outcome in both runtimes, unless `client` gives the client's own. */
  readonly outcome: PartHeaderOutcome;
  readonly client?: PartHeaderOutcome;
};

export const PART_HEADER_VECTORS: readonly PartHeaderVector[] = [
  {
    cite: "RFC 2046 section 5.1.1",
    description:
      "a header line holding only a UTF-8 byte order mark is a malformed field, not the blank line",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n',
      [0xef, 0xbb, 0xbf],
      "\r\nX-Trace: 1\r\n\r\nx\r\n--b--",
    ),
    // MSW's buffered and streamed readers word this refusal differently.
    outcome: { kind: "refused", message: /^multipart part header (?:field )?is malformed$/u },
    client: { kind: "refused", message: "multipart part header field is malformed" },
  },
  {
    cite: "RFC 2046 section 5.1.1",
    description: "CR LF line breaks throughout",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 2046 section 5.1.1",
    description: "bare LF line breaks throughout, the header lines included",
    name: "note",
    body: u8(
      '--b\nContent-Disposition: form-data; name="note"\nContent-Type: text/plain\n\nx\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 2046 section 5.1.1",
    description:
      "header lines ending in a bare LF between CR LF delimiter lines, the blank line a CR LF",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\nContent-Type: text/plain\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
];
