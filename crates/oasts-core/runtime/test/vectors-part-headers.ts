// Frozen multipart part-header vectors. NEVER regenerate these from implementation output: every expected value is hand-written from the cited text, and the implementations are written to satisfy them, never the reverse.
//
// Each vector is a `multipart/form-data` body under the boundary `b` with one part, whose body is `x` and whose Content-Type is `text/plain`.
// The MSW runtime reads it as a request decoded by name, by position and streamed, under a text part named `name` that may carry a filename; the client runtime reads it as a `multipart/form-data` response.
//
// Sources, with the clauses the vectors below depend on:
//
//   RFC 2046 section 5.1.1, as the client's buffered part-header reader applies it: a header line ends at an LF, with or without the CR before it, and the blank line that ends the header fields is an LF or a CR LF.
//   RFC 5322 section 2.2: "Header fields are lines beginning with a field name, followed by a colon", so a line with no colon, or one that starts with it, is malformed. A field whose name is not a token is still a field, and in form data one other than those RFC 7578 section 4.8 names is ignored.
//   RFC 7578 section 4.8: "The multipart/form-data media type does not support any MIME header fields in parts other than Content-Type, Content-Disposition, and (in limited circumstances) Content-Transfer-Encoding. Other header fields MUST NOT be included and MUST be ignored."
//   RFC 7578 section 4.2: each part "MUST contain a Content-Disposition header field". Where a part carries two, the client's part-header reader keeps the first of two fields with one name, so the first decides and the second is not read.
//   WHATWG Encoding, UTF-8 decode without fatal errors (what `new TextDecoder()` does): each malformed byte sequence in a header line decodes as one U+FFFD.
//   RFC 7578 section 4.2: the RFC 5987 encoding, "which would add a "filename*" parameter to the Content-Disposition header field, MUST NOT be used." MSW refuses such a part; the client reads only the `name` parameter of a response part, so it ignores `filename*`.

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
    outcome: { kind: "refused", message: "multipart part header field is malformed" },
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
  {
    cite: "RFC 7578 section 4.8",
    description: "an undeclared X-Trace field after Content-Type is ignored",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\nX-Trace: 1\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.8",
    description: "an undeclared field before Content-Disposition is ignored",
    name: "note",
    body: u8(
      '--b\r\nX-Trace: 1\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.8",
    description: "an undeclared field whose name holds a space is ignored",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nX Trace: 1\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.8",
    description: "an undeclared field whose name is not ASCII is ignored",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\n\u00DC: 1\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.8",
    description: "an undeclared field whose name is only whitespace is ignored",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\n : 1\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 5322 section 2.2",
    description: "a header line with no colon is a malformed field",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nX-Trace\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "refused", message: "multipart part header field is malformed" },
  },
  {
    cite: "RFC 5322 section 2.2",
    description: "a header line that starts with its colon is a malformed field",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\n: 1\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "refused", message: "multipart part header field is malformed" },
  },
  {
    cite: "RFC 7578 section 4.8",
    description: "a Content-Transfer-Encoding field is ignored",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: binary\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.8",
    description: "an undeclared field given twice is ignored both times",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nX-Trace: 1\r\nX-Trace: 2\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.2",
    description: "a filename* parameter",
    name: "note",
    body: u8(
      "--b\r\nContent-Disposition: form-data; name=\"note\"; filename*=UTF-8''a.txt\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--",
    ),
    outcome: { kind: "refused", message: "multipart Content-Disposition parameter is malformed" },
    client: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.2",
    description: "a filename* parameter after a filename parameter",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"; filename="a.txt"; filename*=UTF-8\'\'a.txt\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "refused", message: "multipart Content-Disposition parameter is malformed" },
    client: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.2",
    description: "the first of two Content-Disposition fields names the part",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nContent-Disposition: form-data; name="other"\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "RFC 7578 section 4.2",
    description: "a second Content-Disposition field that is not form-data is not read",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\nContent-Disposition: attachment\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "WHATWG Encoding",
    description: "a malformed byte in the name decodes as U+FFFD",
    name: "no\uFFFDte",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="no',
      [0xff],
      'te"\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { "no\uFFFDte": "x" } },
  },
  {
    cite: "WHATWG Encoding",
    description: "a malformed byte and a truncated sequence in the filename",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"; filename="a',
      [0xfe],
      "b",
      [0xe2, 0x82],
      '"\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--',
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
  {
    cite: "WHATWG Encoding",
    description: "a malformed byte at the end of an ignored field's line",
    name: "note",
    body: u8(
      '--b\r\nContent-Disposition: form-data; name="note"\r\nX-Trace: ',
      [0xc3],
      "\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--",
    ),
    outcome: { kind: "decoded", value: { note: "x" } },
  },
];
