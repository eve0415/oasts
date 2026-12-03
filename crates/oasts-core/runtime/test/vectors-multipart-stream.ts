// Frozen streaming multipart vectors. NEVER regenerate these from implementation output: every expected value is hand-written from the cited text and from the buffered splitter's rules, and the implementation is written to satisfy them, never the reverse.
//
// One set of vectors drives both copies of the streaming scanner: the client runtime's (`serialize.ts`) and the MSW runtime's, so the two copies are pinned to the same bytes.
// Each decode vector is replayed whole, split into two chunks at every byte offset, as one-byte chunks and at its own chunking, and every replay must give the same outcome; where the outcome is `parts`, the buffered splitter must also give the same encapsulations.
//
// Sources, with the clauses the vectors below depend on:
//
//   RFC 2046 section 5.1.1 (the multipart body grammar):
//     A delimiter is CRLF, "--" and the boundary; the CRLF before it "is conceptually attached to the boundary", so it is not part of the preceding body part.
//     The close delimiter is the delimiter followed by "--"; "transport-padding" (linear whitespace) may follow a delimiter before its CRLF.
//     The preamble before the first delimiter and the epilogue after the close delimiter are to be ignored.
//     A body part is its header fields, a blank line and its body; a part with no header fields starts with the blank line.
//     The boundary may contain a space, and the example message there uses the boundary "simple boundary".
//
//   The buffered splitter on main, whose rules these vectors restate rather than tighten (a receiver takes what a server sends):
//     A delimiter is "--" and the boundary at the start of the body or immediately after an LF, so an LF without its CR also ends a line, and "--boundary" after any other byte, a CR included, is body content.
//     After the boundary, "--" closes the body; otherwise SP, HTAB and CR are skipped up to an LF, and any other byte, a lone "-" included, is trailing data.
//     An encapsulation runs from the byte after that LF to the "-" that starts the next delimiter, and loses at most one trailing LF and then at most one trailing CR.
//     So the byte right after a delimiter line can itself start the next delimiter, which yields an empty encapsulation.
//
//   RFC 9110 section 5.5 and RFC 9112 section 5.2 (header fields), as the buffered part-header reader applies them:
//     Field names fold to lowercase and values are trimmed; the first of two fields with one name is kept; a line with no colon (an obs-fold continuation) is malformed, while a continuation line that carries a colon is read as a field of its own.
//
//   OpenAPI 3.2.1 section 4.14.3.1.1: `itemSchema` "MUST be applied to each item in the stream independently", so each part is one item.
//   OpenAPI 3.2.1 section 4.14.3.2: `maxLength` may bound a binary stream, in octets.
//   OpenAPI 3.2.1 section 4.14.5.2: a multipart media type other than `multipart/form-data` is modelled as an array with one item per part, in order.
//   OpenAPI 3.2.1 sections 4.15.4.8 and 4.15.4.9: a streamed `multipart/mixed` of images, and a streamed `multipart/byteranges` whose parts carry a required `Content-Range`.
//
// Oasts bounds, which no cited text sets (both fixed, neither configurable):
//   The header block of a part is the bytes before the blank line that ends its header fields, each field's own line break included and the blank line excluded; more than 16384 bytes fails the stream.
//   The body of a part, after its trailing line break is dropped, may hold at most the stream's limit: 67108864 bytes, or a binary item schema's `maxLength`; more fails the stream.
//   Both are checked while bytes arrive, so a part that never ends cannot grow without bound, and the outcome is the same for every chunking.

import type { PositionalResponsePartPlan } from "../serialize.ts";
import type { PositionalPartPlan } from "../transport.ts";

const encoder = new TextEncoder();

/** UTF-8 bytes of `text`. Chunk boundaries are exactly where an author splits these calls. */
const u8 = (text: string): readonly number[] => Array.from(encoder.encode(text));

/** A decoded binary item, as the decoder yields it. */
const bytes = (text: string): Uint8Array => encoder.encode(text);

/** The part body bound a stream takes when its item schema sets no `maxLength`: 64 MiB. */
export const MULTIPART_STREAM_DEFAULT_LIMIT = 67108864;

/** The header block bound of every part. */
export const MULTIPART_STREAM_HEADER_LIMIT = 16384;

/** One framed part: its header fields as the part-header reader returns them, in order, and its body. */
export type MultipartStreamPart = {
  readonly headers: readonly (readonly [string, string])[];
  readonly body: readonly number[];
};

export type MultipartStreamDecodeOutcome =
  /**
   * The close delimiter is reached: `parts` is what the framer emits, read by the part-header reader, and `items` what the decoder yields under the vector's slot.
   * Absent `items` means each part's body as bytes, which is what the default slot yields.
   */
  | {
      readonly kind: "parts";
      readonly parts: readonly MultipartStreamPart[];
      readonly items?: readonly unknown[];
    }
  /** The framer refuses the bytes after emitting `partsYielded` parts, and the decoder rejects after yielding as many items, with this message as the failure's cause. */
  | {
      readonly kind: "framing-error";
      readonly partsYielded: number;
      readonly message: string | RegExp;
    }
  /** The part at index `partsYielded` frames but does not decode under the slot, so the decoder rejects after yielding the parts before it; `cause` is the message of the error the decode error wraps, when it wraps one. */
  | {
      readonly kind: "part-error";
      readonly partsYielded: number;
      readonly message: string;
      readonly cause?: string;
    };

export type MultipartStreamDecodeVector = {
  readonly cite: string;
  readonly description: string;
  /** The `boundary` parameter of the received Content-Type. */
  readonly boundary: string;
  /** Bytes delivered to the decoder, one inner array per upstream chunk. */
  readonly chunks: readonly (readonly number[])[];
  /** Chunks the upstream holds after `chunks`, which the decoder must never read at the vector's own chunking: it has seen the close delimiter before them. Every other replay delivers them after `chunks`. */
  readonly unread?: readonly (readonly number[])[];
  /** The part body bound; absent means `MULTIPART_STREAM_DEFAULT_LIMIT`. */
  readonly limit?: number;
  /** The slot every part decodes under; absent means `DEFAULT_SLOT`. */
  readonly slot?: PositionalResponsePartPlan;
  readonly outcome: MultipartStreamDecodeOutcome;
};

/** An unconstrained binary item with no declared headers: each part decodes to its body bytes. */
export const DEFAULT_SLOT = {
  payload: "binary",
  naming: { kind: "unnamed" },
} as const satisfies PositionalResponsePartPlan;

const TEXT_SLOT = {
  payload: "text",
  naming: { kind: "unnamed" },
} as const satisfies PositionalResponsePartPlan;

// OpenAPI 3.2.1 section 4.15.4.9: `itemEncoding.headers` declares a required `Content-Range`.
const BYTE_RANGE_SLOT = {
  payload: "binary",
  naming: { kind: "unnamed" },
  headers: [{ name: "Content-Range", required: true }],
} as const satisfies PositionalResponsePartPlan;

// RFC 2046 section 5.1.1's example message, with CRLF line breaks; its first part has no header fields and its second ends with a line break of its own.
const RFC_2046_PREAMBLE =
  "This is the preamble.  It is to be ignored, though it\r\nis a handy place for composition agents to include an\r\nexplanatory note to non-MIME conformant readers.\r\n\r\n";
const RFC_2046_FIRST_BODY =
  "This is implicitly typed plain US-ASCII text.\r\nIt does NOT end with a linebreak.";
const RFC_2046_SECOND_BODY =
  "This is explicitly typed plain US-ASCII text.\r\nIt DOES end with a linebreak.\r\n";

// "X-Pad: " is 7 bytes, so a field line of 16384 bytes carries 16375 padding bytes before its CRLF, or 16376 before a bare LF, and one of 16385 bytes carries 16376 before its CRLF.
const PAD_FOR_16384_CRLF = "a".repeat(16375);
const PAD_FOR_16384_LF = "a".repeat(16376);
const PAD_FOR_16385_CRLF = "a".repeat(16376);
// Longer than any header block the bound admits, with no line break at all.
const PAD_UNTERMINATED = "a".repeat(20000);

export const MULTIPART_STREAM_DECODE_VECTORS: readonly MultipartStreamDecodeVector[] = [
  // 1
  {
    cite: "RFC 2046 section 5.1.1, OpenAPI 3.2.1 section 4.15.4.8",
    description: "Two parts with CRLF line breaks in one chunk are two items, in order.",
    boundary: "frame",
    chunks: [
      u8(
        "--frame\r\nContent-Type: image/jpeg\r\n\r\nJPEG1\r\n--frame\r\nContent-Type: image/jpeg\r\n\r\nJPEG22\r\n--frame--",
      ),
    ],
    outcome: {
      kind: "parts",
      parts: [
        { headers: [["content-type", "image/jpeg"]], body: u8("JPEG1") },
        { headers: [["content-type", "image/jpeg"]], body: u8("JPEG22") },
      ],
    },
  },
  // 2
  {
    cite: "RFC 2046 section 5.1.1",
    description:
      "The same bytes split between a header line's CR and LF, inside the CRLF and the dashes of a delimiter, inside the boundary, and between the two dashes of the close delimiter.",
    boundary: "frame",
    chunks: [
      u8("--frame\r\nContent-Type: image/jpeg\r"),
      u8("\n\r\nJPEG1\r\n-"),
      u8("-fra"),
      u8("me\r\nContent-Type: image/jpeg\r\n\r\nJPEG22\r\n--frame-"),
      u8("-"),
    ],
    outcome: {
      kind: "parts",
      parts: [
        { headers: [["content-type", "image/jpeg"]], body: u8("JPEG1") },
        { headers: [["content-type", "image/jpeg"]], body: u8("JPEG22") },
      ],
    },
  },
  // 3
  {
    cite: "Buffered splitter: an LF alone ends a line",
    description: "LF-only line breaks frame the same parts, a part with no header fields included.",
    boundary: "frame",
    chunks: [u8("--frame\nContent-Type: text/plain\n\nhello\n--frame\n\nworld\n--frame--")],
    outcome: {
      kind: "parts",
      parts: [
        { headers: [["content-type", "text/plain"]], body: u8("hello") },
        { headers: [], body: u8("world") },
      ],
    },
  },
  // 4
  {
    cite: "RFC 2046 section 5.1.1 (the example message)",
    description:
      "The preamble is dropped, and the epilogue after the close delimiter is never read: the reader is cancelled with it pending.",
    boundary: "simple boundary",
    chunks: [
      u8(
        `${RFC_2046_PREAMBLE}--simple boundary\r\n\r\n${RFC_2046_FIRST_BODY}\r\n--simple boundary\r\nContent-type: text/plain; charset=us-ascii\r\n\r\n${RFC_2046_SECOND_BODY}\r\n--simple boundary--`,
      ),
    ],
    unread: [u8("\r\n\r\nThis is the epilogue.  It is also to be ignored.\r\n")],
    slot: TEXT_SLOT,
    outcome: {
      kind: "parts",
      parts: [
        { headers: [], body: u8(RFC_2046_FIRST_BODY) },
        {
          headers: [["content-type", "text/plain; charset=us-ascii"]],
          body: u8(RFC_2046_SECOND_BODY),
        },
      ],
      items: [RFC_2046_FIRST_BODY, RFC_2046_SECOND_BODY],
    },
  },
  // 5
  {
    cite: "RFC 2046 section 5.1.1 (transport-padding)",
    description:
      "Spaces, tabs and CRs after a delimiter are skipped up to its LF, a chunk boundary inside them included.",
    boundary: "frame",
    chunks: [u8("--frame \t"), u8("\r"), u8("\n\r\nv\r\n--frame\t \r\n\r\nw\r\n--frame--")],
    outcome: {
      kind: "parts",
      parts: [
        { headers: [], body: u8("v") },
        { headers: [], body: u8("w") },
      ],
    },
  },
  // 5b
  {
    cite: "Buffered splitter: CR is padding",
    description: "A CR before the CR LF that ends a delimiter line is padding.",
    boundary: "frame",
    chunks: [u8("--frame\r\r\n\r\nv\r\n--frame--")],
    outcome: { kind: "parts", parts: [{ headers: [], body: u8("v") }] },
  },
  // 6
  {
    cite: "Buffered splitter: trailing data",
    description:
      "A boundary at a line start followed by a byte other than padding is trailing data, after the part before it.",
    boundary: "frame",
    chunks: [u8("--frame\r\n\r\na\r\n--framex\r\n\r\nb\r\n--frame--")],
    outcome: {
      kind: "framing-error",
      partsYielded: 1,
      message: "multipart boundary delimiter carries trailing data",
    },
  },
  // 6b
  {
    cite: "Buffered splitter: trailing data",
    description: "A CR followed by anything but padding or an LF is trailing data too.",
    boundary: "frame",
    chunks: [u8("--frame\r\n\r\na\r\n--frame\rX\n\r\nb\r\n--frame--")],
    outcome: {
      kind: "framing-error",
      partsYielded: 1,
      message: "multipart boundary delimiter carries trailing data",
    },
  },
  // 7
  {
    cite: "Buffered splitter: no closing delimiter",
    description: "A stream cut short inside a part fails after yielding the parts it completed.",
    boundary: "frame",
    chunks: [u8("--frame\r\n\r\na\r\n--frame\r\n\r\nbb")],
    outcome: {
      kind: "framing-error",
      partsYielded: 1,
      message: "multipart body has no closing boundary delimiter",
    },
  },
  // 7b
  {
    cite: "Buffered splitter: a delimiter starts a line",
    description:
      "A close delimiter with no line break before it is body content, so the stream never closes.",
    boundary: "frame",
    chunks: [u8("--frame\r\n\r\nbody--frame--")],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: "multipart body has no closing boundary delimiter",
    },
  },
  // 7c
  {
    cite: "Buffered splitter: no closing delimiter",
    description:
      "A stream that ends inside a partial delimiter never completed the part before it.",
    boundary: "frame",
    chunks: [u8("--frame\r\n\r\na\r\n--fra")],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: "multipart body has no closing boundary delimiter",
    },
  },
  // 8
  {
    cite: "Buffered splitter: no delimiter",
    description: "A body with no delimiter at a line start fails with no parts.",
    boundary: "frame",
    chunks: [u8("hello x--frame\r\n\r\na\r\n")],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: "multipart body has no boundary delimiter",
    },
  },
  // 8b
  {
    cite: "Buffered splitter: no delimiter",
    description: "A zero-byte body fails with no parts.",
    boundary: "frame",
    chunks: [],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: "multipart body has no boundary delimiter",
    },
  },
  // 8c
  {
    cite: "Buffered splitter: no delimiter",
    description: "A stream that ends inside a partial first delimiter has no delimiter.",
    boundary: "frame",
    chunks: [u8("preamble\r\n--fra")],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: "multipart body has no boundary delimiter",
    },
  },
  // 9
  {
    cite: "Buffered splitter: close delimiter",
    description: "A close delimiter alone is a body of no parts.",
    boundary: "frame",
    chunks: [u8("--frame--")],
    outcome: { kind: "parts", parts: [], items: [] },
  },
  // 10
  {
    cite: "Buffered splitter: a delimiter starts a line",
    description:
      "The boundary after an ordinary byte or after a CR without its LF is body content.",
    boundary: "frame",
    chunks: [u8("--frame\r\n\r\nax--frame\r--frame\r\n--frame--")],
    outcome: { kind: "parts", parts: [{ headers: [], body: u8("ax--frame\r--frame") }] },
  },
  // 11
  {
    cite: "Oasts bound: header block",
    description:
      "A header block of exactly 16384 bytes, its blank line a CR LF, is accepted: the blank line does not count.",
    boundary: "frame",
    chunks: [u8(`--frame\r\nX-Pad: ${PAD_FOR_16384_CRLF}\r\n\r\nok\r\n--frame--`)],
    outcome: {
      kind: "parts",
      parts: [{ headers: [["x-pad", PAD_FOR_16384_CRLF]], body: u8("ok") }],
    },
  },
  // 11b
  {
    cite: "Oasts bound: header block",
    description: "A header block of exactly 16384 bytes with LF-only line breaks is accepted.",
    boundary: "frame",
    chunks: [u8(`--frame\nX-Pad: ${PAD_FOR_16384_LF}\n\nok\n--frame--`)],
    outcome: {
      kind: "parts",
      parts: [{ headers: [["x-pad", PAD_FOR_16384_LF]], body: u8("ok") }],
    },
  },
  // 11c
  {
    cite: "Oasts bound: header block",
    description:
      "A header block of 16385 bytes fails the stream at its part, after the parts before it.",
    boundary: "frame",
    chunks: [
      u8(`--frame\r\n\r\nfirst\r\n--frame\r\nX-Pad: ${PAD_FOR_16385_CRLF}\r\n\r\nx\r\n--frame--`),
    ],
    outcome: {
      kind: "framing-error",
      partsYielded: 1,
      message: /part 1 headers exceed 16384 bytes/u,
    },
  },
  // 11d
  {
    cite: "Oasts bound: header block",
    description:
      "Header bytes that never reach a line break fail on the bound, not as a stream cut short.",
    boundary: "frame",
    chunks: [u8(`--frame\r\nX-Pad: ${PAD_UNTERMINATED}`)],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: /part 0 headers exceed 16384 bytes/u,
    },
  },
  // 11e
  {
    cite: "Oasts bound: header block",
    description:
      "A part longer than the bound with no blank line fails on the bound, not as a part with no header terminator.",
    boundary: "frame",
    chunks: [u8(`--frame\r\nX-Pad: ${PAD_UNTERMINATED}\r\n--frame--`)],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: /part 0 headers exceed 16384 bytes/u,
    },
  },
  // 11f
  {
    cite: "Oasts bound: header block",
    description:
      "A stream cut after a header block of exactly 16384 bytes and a line that is not empty fails on the bound: no empty line ends those 16386 bytes.",
    boundary: "frame",
    chunks: [u8(`--frame\r\nX-Pad: ${PAD_FOR_16384_CRLF}\r\n\rx`)],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: /part 0 headers exceed 16384 bytes/u,
    },
  },
  // 12
  {
    cite: "OpenAPI 3.2.1 section 4.14.3.2 (maxLength in octets)",
    description:
      "A body of exactly the limit is accepted, and only one trailing line break belongs to the delimiter.",
    boundary: "frame",
    limit: 4,
    chunks: [u8("--frame\r\n\r\nab\r\n\r\n--frame\r\n\r\nabcd\r\n--frame--")],
    outcome: {
      kind: "parts",
      parts: [
        { headers: [], body: u8("ab\r\n") },
        { headers: [], body: u8("abcd") },
      ],
    },
  },
  // 12b
  {
    cite: "OpenAPI 3.2.1 section 4.14.3.2 (maxLength in octets)",
    description: "A body one byte over the limit fails the stream at its part.",
    boundary: "frame",
    limit: 4,
    chunks: [u8("--frame\r\n\r\nabcd\r\n--frame\r\n\r\nabcde\r\n--frame--")],
    outcome: { kind: "framing-error", partsYielded: 1, message: /part 1 exceeds 4 bytes/u },
  },
  // 12c
  {
    cite: "OpenAPI 3.2.1 section 4.14.3.2 (maxLength in octets)",
    description:
      "A body one byte over the limit fails with an LF-only line break too, where only the end of the part shows it.",
    boundary: "frame",
    limit: 4,
    chunks: [u8("--frame\n\nabcde\n--frame--")],
    outcome: { kind: "framing-error", partsYielded: 0, message: /part 0 exceeds 4 bytes/u },
  },
  // 12d
  {
    cite: "OpenAPI 3.2.1 section 4.14.3.2 (maxLength in octets)",
    description: "A body that grows past the limit fails on the bound, not as a stream cut short.",
    boundary: "frame",
    limit: 4,
    chunks: [u8("--frame\r\n\r\nabcdefgh")],
    outcome: { kind: "framing-error", partsYielded: 0, message: /part 0 exceeds 4 bytes/u },
  },
  // 12e
  {
    cite: "OpenAPI 3.2.1 section 4.14.3.2 (maxLength in octets), buffered splitter: no closing delimiter",
    description:
      "A stream cut inside a delimiter is bounded without that delimiter and the line break before it, so a body of exactly the limit is cut short, not over the limit.",
    boundary: "frame",
    limit: 4,
    chunks: [u8("--frame\r\n\r\nabcd\r\n--fra")],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: "multipart body has no closing boundary delimiter",
    },
  },
  // 12f
  {
    cite: "OpenAPI 3.2.1 section 4.14.3.2 (maxLength in octets)",
    description: "A stream cut inside a delimiter after a body over the limit fails on the bound.",
    boundary: "frame",
    limit: 4,
    chunks: [u8("--frame\r\n\r\nabcde\r\n--fra")],
    outcome: { kind: "framing-error", partsYielded: 0, message: /part 0 exceeds 4 bytes/u },
  },
  // 13
  {
    cite: "RFC 9112 section 5.2 (obs-fold)",
    description: "A continuation line with no colon is a malformed header field.",
    boundary: "frame",
    chunks: [u8("--frame\r\nContent-Type: text/plain\r\n continued\r\n\r\nx\r\n--frame--")],
    outcome: {
      kind: "part-error",
      partsYielded: 0,
      message: "multipart response part 0 is malformed",
      cause: "multipart part header field is malformed",
    },
  },
  // 13b
  {
    cite: "RFC 9110 section 5.5, RFC 9112 section 5.2",
    description:
      "A continuation line with a colon is a field of its own, names fold to lowercase, and the first of two fields with one name is kept.",
    boundary: "frame",
    chunks: [
      u8(
        "--frame\r\nContent-Type: text/plain\r\n x: y\r\nCONTENT-TYPE: text/html\r\n\r\nx\r\n--frame--",
      ),
    ],
    outcome: {
      kind: "parts",
      parts: [
        {
          headers: [
            ["content-type", "text/plain"],
            ["x", "y"],
          ],
          body: u8("x"),
        },
      ],
    },
  },
  // 14
  {
    cite: "RFC 2046 section 5.1.1 (body-part)",
    description:
      "A part with header fields but no blank line has no header terminator once its trailing line break goes to the delimiter.",
    boundary: "frame",
    chunks: [u8("--frame\r\nContent-Type: text/plain\r\n--frame--")],
    outcome: {
      kind: "part-error",
      partsYielded: 0,
      message: "multipart response part 0 is malformed",
      cause: "multipart part has no header terminator",
    },
  },
  // 15
  {
    cite: "RFC 2046 section 5.1.1, UTF-8",
    description:
      "A text part whose two-byte and four-byte characters straddle chunk boundaries decodes as one string.",
    boundary: "frame",
    // U+00E9 is C3 A9 and U+1F600 is F0 9F 98 80 in UTF-8.
    chunks: [
      [...u8("--frame\r\nContent-Type: text/plain; charset=utf-8\r\n\r\ncaf"), 0xc3],
      [0xa9, ...u8(" "), 0xf0, 0x9f],
      [0x98, 0x80, ...u8("\r\n--frame--")],
    ],
    slot: TEXT_SLOT,
    outcome: {
      kind: "parts",
      parts: [
        {
          headers: [["content-type", "text/plain; charset=utf-8"]],
          body: [...u8("caf"), 0xc3, 0xa9, ...u8(" "), 0xf0, 0x9f, 0x98, 0x80],
        },
      ],
      items: ["café 😀"],
    },
  },
  // 16
  {
    cite: "OpenAPI 3.2.1 section 4.14.5.2, buffered positional decoder",
    description:
      "An unconstrained part decodes by its own Content-Type: a nested multipart part stays bytes, never split, and a JSON part is parsed.",
    boundary: "frame",
    chunks: [
      u8(
        '--frame\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\n\r\ninner\r\n--x--\r\n--frame\r\nContent-Type: application/json\r\n\r\n{"n":1}\r\n--frame--',
      ),
    ],
    slot: { payload: "wire", naming: { kind: "unnamed" } },
    outcome: {
      kind: "parts",
      parts: [
        {
          headers: [["content-type", "multipart/mixed; boundary=x"]],
          body: u8("--x\r\n\r\ninner\r\n--x--"),
        },
        { headers: [["content-type", "application/json"]], body: u8('{"n":1}') },
      ],
      items: [bytes("--x\r\n\r\ninner\r\n--x--"), { n: 1 }],
    },
  },
  // 17
  {
    cite: "OpenAPI 3.2.1 section 4.15.4.9",
    description:
      "A byte range part decodes to its bytes and its declared Content-Range, whatever the case of the received field name.",
    boundary: "frame",
    chunks: [
      u8(
        "--frame\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-3/8\r\n\r\nabcd\r\n--frame\r\nContent-Type: video/mp4\r\ncontent-range: bytes 4-7/8\r\n\r\nefgh\r\n--frame--",
      ),
    ],
    slot: BYTE_RANGE_SLOT,
    outcome: {
      kind: "parts",
      parts: [
        {
          headers: [
            ["content-type", "video/mp4"],
            ["content-range", "bytes 0-3/8"],
          ],
          body: u8("abcd"),
        },
        {
          headers: [
            ["content-type", "video/mp4"],
            ["content-range", "bytes 4-7/8"],
          ],
          body: u8("efgh"),
        },
      ],
      items: [
        { body: bytes("abcd"), headers: { "Content-Range": "bytes 0-3/8" } },
        { body: bytes("efgh"), headers: { "Content-Range": "bytes 4-7/8" } },
      ],
    },
  },
  // 17b
  {
    cite: "OpenAPI 3.2.1 section 4.15.4.9",
    description: "A byte range part without its required Content-Range fails the stream there.",
    boundary: "frame",
    chunks: [
      u8(
        "--frame\r\nContent-Range: bytes 0-3/8\r\n\r\nabcd\r\n--frame\r\nContent-Type: video/mp4\r\n\r\nefgh\r\n--frame--",
      ),
    ],
    slot: BYTE_RANGE_SLOT,
    outcome: {
      kind: "part-error",
      partsYielded: 1,
      message:
        "multipart response part 1 has no Content-Range header, which its Encoding Object requires",
    },
  },
  // 18
  {
    cite: "OpenAPI 3.2.1 section 4.14.5.3",
    description:
      "A form-data part whose name is not its item's property fails the stream there, after a part that has it.",
    boundary: "frame",
    chunks: [
      u8(
        '--frame\r\nContent-Disposition: form-data; name="note"\r\n\r\na\r\n--frame\r\nContent-Disposition: form-data; name="other"\r\n\r\nb\r\n--frame--',
      ),
    ],
    slot: { payload: "text", naming: { kind: "named", name: "note" } },
    outcome: {
      kind: "part-error",
      partsYielded: 1,
      message: 'multipart response part 1 is named "other", but its slot expects "note"',
    },
  },
  // 19
  {
    cite: "Buffered splitter: a delimiter right after a delimiter line",
    description:
      "A delimiter on the line right after another frames an empty encapsulation, which has no header terminator.",
    boundary: "frame",
    chunks: [u8("--frame\r\n--frame--")],
    outcome: {
      kind: "part-error",
      partsYielded: 0,
      message: "multipart response part 0 is malformed",
      cause: "multipart part has no header terminator",
    },
  },
  // 19b
  {
    cite: "Buffered splitter: a delimiter right after a delimiter line",
    description:
      "With a boundary holding a colon, the repeated delimiter line is still a delimiter, never a header field of the next part.",
    boundary: "a:b",
    chunks: [u8("--a:b\r\n--a:b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--a:b--")],
    outcome: {
      kind: "part-error",
      partsYielded: 0,
      message: "multipart response part 0 is malformed",
      cause: "multipart part has no header terminator",
    },
  },
  // 20
  {
    cite: "Buffered splitter: trailing data",
    description: "A single dash after the boundary at the end of the stream is trailing data.",
    boundary: "frame",
    chunks: [u8("--frame-")],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: "multipart boundary delimiter carries trailing data",
    },
  },
  // 20b
  {
    cite: "Buffered splitter: trailing data",
    description:
      "A dash and another byte after the boundary is trailing data, after the part before it.",
    boundary: "frame",
    chunks: [u8("--frame\r\n\r\na\r\n--frame-x\r\n--frame--")],
    outcome: {
      kind: "framing-error",
      partsYielded: 1,
      message: "multipart boundary delimiter carries trailing data",
    },
  },
  // 20c
  {
    cite: "Buffered splitter: inside a delimiter",
    description: "The end of the stream right after the boundary is inside a delimiter.",
    boundary: "frame",
    chunks: [u8("--frame")],
    outcome: {
      kind: "framing-error",
      partsYielded: 0,
      message: "multipart body ends inside a boundary delimiter",
    },
  },
  // 20d
  {
    cite: "Buffered splitter: inside a delimiter",
    description:
      "The end of the stream inside the padding after a boundary is inside a delimiter, after the part before it.",
    boundary: "frame",
    chunks: [u8("--frame\r\n\r\na\r\n--frame \r")],
    outcome: {
      kind: "framing-error",
      partsYielded: 1,
      message: "multipart body ends inside a boundary delimiter",
    },
  },
  // 21
  {
    cite: "Buffered splitter: one trailing line break",
    description:
      "With LF-only line breaks, a body ending in an LF keeps it: only the LF before the delimiter is dropped.",
    boundary: "frame",
    chunks: [u8("--frame\n\na\n\n--frame--")],
    outcome: { kind: "parts", parts: [{ headers: [], body: u8("a\n") }] },
  },
];

/**
 * The first chunk of a stream whose next read never settles: the decoder must yield `item` from it alone, since the delimiter after it completes the part.
 * A decoder that waits for the close delimiter, or for the end of the stream, never yields.
 */
export const MULTIPART_STREAM_INCREMENTAL = {
  boundary: "frame",
  first: u8("--frame\r\nContent-Type: image/jpeg\r\n\r\nfirst\r\n--frame"),
  item: bytes("first"),
} as const;

export type MultipartStreamEncodeVector = {
  readonly cite: string;
  readonly description: string;
  /** The boundary the encoder is given, so the bytes are fixed. */
  readonly boundary: string;
  /** The slot every part is encoded under, as the buffered positional encoder takes it for a rest-only body. */
  readonly part: PositionalPartPlan;
  readonly parts: readonly unknown[];
  readonly outcome:
    | { readonly kind: "bytes"; readonly text: string }
    | { readonly kind: "refused"; readonly message: RegExp };
};

const JSON_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "json",
  contentType: { kind: "fixed", value: "application/json" },
} as const satisfies PositionalPartPlan;

// OpenAPI 3.2.1 section 4.15.4.9's item, as a request part: the caller supplies `{ body, headers }`.
const BYTE_RANGE_PART = {
  naming: { kind: "unnamed" },
  wrapper: true,
  headers: [{ name: "Content-Range", required: true }],
  payload: "binary",
  contentType: { kind: "fixed", value: "video/mp4" },
} as const satisfies PositionalPartPlan;

// The byte grammar is the buffered encoder's: "--" boundary CRLF, then each part's header lines, a blank line and its payload, with CRLF "--" boundary CRLF between parts and CRLF "--" boundary "--" at the end, no preamble and no trailing bytes.
// A part with no header field is its blank line and its payload.
export const MULTIPART_STREAM_ENCODE_VECTORS: readonly MultipartStreamEncodeVector[] = [
  {
    cite: "RFC 2046 section 5.1.1, OpenAPI 3.2.1 section 4.14.5.2",
    description: "Each JSON item is one part carrying its JSON text, in order.",
    boundary: "frame",
    part: JSON_PART,
    parts: [{ a: 1 }, [2], "three"],
    outcome: {
      kind: "bytes",
      text:
        '--frame\r\nContent-Type: application/json\r\n\r\n{"a":1}' +
        "\r\n--frame\r\nContent-Type: application/json\r\n\r\n[2]" +
        '\r\n--frame\r\nContent-Type: application/json\r\n\r\n"three"' +
        "\r\n--frame--",
    },
  },
  {
    cite: "RFC 2046 section 5.1.1",
    description: "A text item is written as it is, its own line breaks included.",
    boundary: "frame",
    part: {
      naming: { kind: "unnamed" },
      wrapper: false,
      payload: "text",
      contentType: { kind: "fixed", value: "text/plain" },
    },
    parts: ["a", "b\r\nc"],
    outcome: {
      kind: "bytes",
      text:
        "--frame\r\nContent-Type: text/plain\r\n\r\na" +
        "\r\n--frame\r\nContent-Type: text/plain\r\n\r\nb\r\nc" +
        "\r\n--frame--",
    },
  },
  {
    cite: "OpenAPI 3.2.1 section 4.15.4.8",
    description: "A binary item is its bytes, from a Uint8Array or a Blob alike.",
    boundary: "frame",
    part: {
      naming: { kind: "unnamed" },
      wrapper: false,
      payload: "binary",
      contentType: { kind: "fixed", value: "image/jpeg" },
    },
    parts: [bytes("JPEG1"), new Blob(["JPEG2"])],
    outcome: {
      kind: "bytes",
      text:
        "--frame\r\nContent-Type: image/jpeg\r\n\r\nJPEG1" +
        "\r\n--frame\r\nContent-Type: image/jpeg\r\n\r\nJPEG2" +
        "\r\n--frame--",
    },
  },
  {
    cite: "RFC 2046 section 5.1.1 (body-part)",
    description: "A part with no header field starts with its blank line.",
    boundary: "frame",
    part: {
      naming: { kind: "unnamed" },
      wrapper: false,
      payload: "binary",
      contentType: { kind: "none" },
    },
    parts: [bytes("x")],
    outcome: { kind: "bytes", text: "--frame\r\n\r\nx\r\n--frame--" },
  },
  {
    cite: "OpenAPI 3.2.1 section 4.15.4.9",
    description: "Declared part headers follow the Content-Type, in declaration order.",
    boundary: "frame",
    part: BYTE_RANGE_PART,
    parts: [
      { body: bytes("abcd"), headers: { "Content-Range": "bytes 0-3/8" } },
      { body: bytes("efgh"), headers: { "Content-Range": "bytes 4-7/8" } },
    ],
    outcome: {
      kind: "bytes",
      text:
        "--frame\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-3/8\r\n\r\nabcd" +
        "\r\n--frame\r\nContent-Type: video/mp4\r\nContent-Range: bytes 4-7/8\r\n\r\nefgh" +
        "\r\n--frame--",
    },
  },
  {
    cite: "OpenAPI 3.2.1 section 4.15.4.9",
    description: "A part without its required header is refused.",
    boundary: "frame",
    part: BYTE_RANGE_PART,
    parts: [{ body: bytes("abcd"), headers: {} }],
    outcome: { kind: "refused", message: /missing required header Content-Range/u },
  },
  {
    cite: "RFC 9110 section 5.5",
    description: "A header value with an LF would end the field and is refused.",
    boundary: "frame",
    part: BYTE_RANGE_PART,
    parts: [{ body: bytes("abcd"), headers: { "Content-Range": "bytes 0-3/8\nX-Injected: 1" } }],
    outcome: { kind: "refused", message: /control character/u },
  },
  {
    cite: "RFC 2046 section 5.1.1 (the boundary must not occur in an encapsulated part)",
    description: "A part whose body carries the boundary is refused.",
    boundary: "frame",
    part: JSON_PART,
    parts: [{ a: 1 }, "x\r\n--frame--"],
    outcome: { kind: "refused", message: /boundary/u },
  },
  {
    cite: "RFC 2046 section 5.1.1 (the boundary must not occur in an encapsulated part)",
    description: "A part whose header value carries the boundary is refused.",
    boundary: "frame",
    part: BYTE_RANGE_PART,
    parts: [{ body: bytes("abcd"), headers: { "Content-Range": "bytes --frame" } }],
    outcome: { kind: "refused", message: /boundary/u },
  },
  {
    cite: "Buffered encoder: the boundary must not occur anywhere in an encapsulated part",
    description:
      "A part carrying the bare boundary string, with no dashes before it, is refused as the buffered encoder's collision check would.",
    boundary: "frame",
    part: JSON_PART,
    parts: ["xframey"],
    outcome: { kind: "refused", message: /boundary/u },
  },
  {
    cite: "RFC 2046 section 5.1.1 (a multipart body has one or more body parts)",
    description: "No parts at all is refused, as a buffered body of no parts is.",
    boundary: "frame",
    part: JSON_PART,
    parts: [],
    outcome: { kind: "refused", message: /at least one/u },
  },
];
