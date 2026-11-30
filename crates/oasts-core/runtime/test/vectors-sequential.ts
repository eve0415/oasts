// Frozen sequential-media vectors. NEVER regenerate these from implementation output: every expected value is hand-written from the cited text, and the implementation is written to satisfy them, never the reverse.
//
// One set of vectors drives both copies of each framing: the client runtime's (`serialize.ts`) and the MSW runtime's (`msw-runtime.ts` for responses, `msw-project.ts` for request bodies), so the two copies are pinned to the same bytes.
//
// Sources, with the clauses the vectors below depend on:
//
//   JSON Lines (jsonlines.org) and NDJSON (github.com/ndjson/ndjson-spec): one JSON text per line, lines separated by LF, and a CRLF line ending is accepted because the CR is JSON whitespace.
//   The last line may lack its LF.
//   Oasts additionally skips a line that is empty or only JSON whitespace, which neither text admits as an item.
//
//   RFC 7464 (JSON text sequences):
//     Section 2.1: `JSON-sequence = *(1*RS possible-JSON)`, so every element starts with RS, and "Multiple consecutive RS octets do not denote empty sequence elements between them, and can be ignored."
//     Section 2.2: each JSON text in a sequence is preceded by RS and followed by LF.
//     Section 2.1: "If parsing of such an octet string as a UTF-8-encoded JSON text fails, the parser SHOULD nonetheless continue parsing the remainder of the sequence. The parser can report such failures to applications"
//     Section 2.3: a parser that meets a malformed JSON text skips to the next RS rather than abandoning the sequence.
//     Section 2.4: numbers, `true`, `false` and `null` are not self-delimited, and parsers "MUST drop" an element consisting of such a top-level value that is not followed by whitespace, since it may have been truncated.
//   Oasts skips a record that does not parse, a whitespace-only one included, and reports each one it skips; content other than whitespace before the first RS is still a decode failure.
//
//   OpenAPI 3.2.1 section 4.14.6.3 (Server-Sent Event Streams): the example event stream and the JSON Lines document the specification prints as its equivalent.
//   The printed event stream ends with `data: {"foo": 42}` and its LF but no blank line, and the WHATWG HTML event-stream parser discards an event the stream ends inside ("If the file ends in the middle of an event, before the final empty line, the incomplete event is not dispatched").
//   The printed bytes therefore dispatch two events, and the three events the specification describes need the final blank line its code block cannot show; both spellings are pinned below.

const encoder = new TextEncoder();

/** UTF-8 bytes of `text`. Chunk boundaries are exactly where an author splits these calls. */
const u8 = (text: string): readonly number[] => Array.from(encoder.encode(text));

// Spelled as an escape so this file carries no control bytes.
const RS = "\u001e";

export type SequenceFraming = "json-lines" | "json-seq";

export type SequenceDecodeOutcome =
  /**
   * The stream ends normally: `records` is what the framer emits, `items` what the decoder yields.
   * `skipped` is each JSON text sequence record that did not parse, in order, as the decoder reports it; absent means none.
   */
  | {
      readonly kind: "items";
      readonly records: readonly string[];
      readonly items: readonly unknown[];
      readonly skipped?: readonly string[];
    }
  /** A JSON Lines stream: the framer emits `records`, and the record at index `itemsYielded` is not JSON. */
  | {
      readonly kind: "malformed-record";
      readonly records: readonly string[];
      readonly itemsYielded: number;
    }
  /** The framer itself refuses the bytes, after `itemsYielded` items. */
  | { readonly kind: "framing-error"; readonly itemsYielded: number };

export type SequenceDecodeVector = {
  readonly cite: string;
  readonly description: string;
  readonly framing: SequenceFraming;
  /** Bytes delivered to the decoder, one inner array per upstream chunk. */
  readonly chunks: readonly (readonly number[])[];
  readonly outcome: SequenceDecodeOutcome;
};

// The JSON Lines document OpenAPI 3.2.1 section 4.14.6.3 prints, byte for byte, including its final LF.
const SPEC_JSON_LINES =
  '{"event": "addString", "data": "This data is formatted\\nacross two lines", "retry": 5}\n' +
  '{"event": "addInt64", "data": "1234"}\n' +
  '{"event": "addJSON", "data": "{\\"foo\\": 42}"}\n';

/** The three items, as the specification's JSON Lines equivalent spells them. */
export const SPEC_SSE_ITEMS: readonly unknown[] = [
  { event: "addString", data: "This data is formatted\nacross two lines", retry: 5 },
  { event: "addInt64", data: "1234" },
  { event: "addJSON", data: '{"foo": 42}' },
];

export const SEQUENCE_DECODE_VECTORS: readonly SequenceDecodeVector[] = [
  // --- JSON Lines ------------------------------------------------------------------------------
  {
    cite: "JSON Lines",
    description: "Each LF-terminated line is one JSON value of any type.",
    framing: "json-lines",
    chunks: [u8('{"a":1}\n[2]\n"three"\n4\nnull\n')],
    outcome: {
      kind: "items",
      records: ['{"a":1}', "[2]", '"three"', "4", "null"],
      items: [{ a: 1 }, [2], "three", 4, null],
    },
  },
  {
    cite: "JSON Lines",
    description: "A final line with no LF is an item once the stream ends.",
    framing: "json-lines",
    chunks: [u8('1\n{"last":true}')],
    outcome: { kind: "items", records: ["1", '{"last":true}'], items: [1, { last: true }] },
  },
  {
    cite: "JSON Lines",
    description:
      "A CRLF line end leaves the CR in the record, where JSON.parse reads it as whitespace.",
    framing: "json-lines",
    chunks: [u8('{"a":1}\r\n{"b":2}\r\n')],
    outcome: { kind: "items", records: ['{"a":1}\r', '{"b":2}\r'], items: [{ a: 1 }, { b: 2 }] },
  },
  {
    cite: "Oasts convention over JSON Lines",
    description:
      "Empty and whitespace-only lines carry no item, including a whitespace-only final line with no LF.",
    framing: "json-lines",
    chunks: [u8("\n1\n\n \t\r\n2\n   ")],
    outcome: { kind: "items", records: ["1", "2"], items: [1, 2] },
  },
  {
    cite: "JSON Lines, UTF-8",
    description:
      "A two-byte and a four-byte character each split across chunk boundaries decode as one character each.",
    framing: "json-lines",
    // U+00E9 is C3 A9 and U+1F600 is F0 9F 98 80 in UTF-8.
    chunks: [
      [...u8('"caf'), 0xc3],
      [0xa9, ...u8('"\n"'), 0xf0],
      [0x9f, 0x98],
      [0x80, ...u8('"\n')],
    ],
    outcome: { kind: "items", records: ['"café"', '"😀"'], items: ["café", "😀"] },
  },
  {
    cite: "JSON Lines",
    description: "A line split across chunks is one record, and a chunk may end exactly at an LF.",
    framing: "json-lines",
    chunks: [u8('{"na'), u8('me":"ada"}\n{"x"'), u8(":1}\n"), u8("2\n")],
    outcome: {
      kind: "items",
      records: ['{"name":"ada"}', '{"x":1}', "2"],
      items: [{ name: "ada" }, { x: 1 }, 2],
    },
  },
  {
    cite: "OpenAPI 3.2.1 section 4.14.6.3",
    description:
      "The JSON Lines document the specification prints decodes to its three event objects.",
    framing: "json-lines",
    chunks: [u8(SPEC_JSON_LINES)],
    outcome: {
      kind: "items",
      records: [
        '{"event": "addString", "data": "This data is formatted\\nacross two lines", "retry": 5}',
        '{"event": "addInt64", "data": "1234"}',
        '{"event": "addJSON", "data": "{\\"foo\\": 42}"}',
      ],
      items: SPEC_SSE_ITEMS,
    },
  },
  {
    cite: "NDJSON",
    description: "The NDJSON specification's own example frames exactly as JSON Lines does.",
    framing: "json-lines",
    chunks: [
      u8(
        '{"some":"thing"}\n{"foo":17,"bar":false,"quux":true}\n{"may":{"include":"nested","objects":["and","arrays"]}}\n',
      ),
    ],
    outcome: {
      kind: "items",
      records: [
        '{"some":"thing"}',
        '{"foo":17,"bar":false,"quux":true}',
        '{"may":{"include":"nested","objects":["and","arrays"]}}',
      ],
      items: [
        { some: "thing" },
        { foo: 17, bar: false, quux: true },
        { may: { include: "nested", objects: ["and", "arrays"] } },
      ],
    },
  },
  {
    cite: "JSON Lines",
    description: "A line that is not JSON fails after the items before it were yielded.",
    framing: "json-lines",
    chunks: [u8("1\nnope\n3\n")],
    outcome: { kind: "malformed-record", records: ["1", "nope", "3"], itemsYielded: 1 },
  },
  {
    cite: "JSON Lines",
    description: "An empty body is a sequence of no items.",
    framing: "json-lines",
    chunks: [],
    outcome: { kind: "items", records: [], items: [] },
  },

  // --- JSON text sequences (RFC 7464) ----------------------------------------------------------
  {
    cite: "RFC 7464 section 2.2",
    description: "Each record is RS, one JSON text and LF, and the LF is not part of the value.",
    framing: "json-seq",
    chunks: [u8(`${RS}{"a":1}\n${RS}[2]\n${RS}"three"\n`)],
    outcome: {
      kind: "items",
      records: ['{"a":1}', "[2]", '"three"'],
      items: [{ a: 1 }, [2], "three"],
    },
  },
  {
    cite: "RFC 7464 section 2.1",
    description: "Consecutive RS octets denote no empty elements between them.",
    framing: "json-seq",
    chunks: [u8(`${RS}${RS}1\n${RS}${RS}${RS}2\n${RS}`)],
    outcome: { kind: "items", records: ["1", "2"], items: [1, 2] },
  },
  {
    cite: "RFC 7464 section 2.2",
    description:
      "Exactly one trailing LF is stripped from a record; a second stays as JSON whitespace.",
    framing: "json-seq",
    chunks: [u8(`${RS}"x"\n\n`)],
    outcome: { kind: "items", records: ['"x"\n'], items: ["x"] },
  },
  {
    cite: "RFC 7464 section 2.1",
    description: "A record split across chunks is one record, including an RS that ends a chunk.",
    framing: "json-seq",
    chunks: [u8(`${RS}{"na`), u8(`me":"ada"}\n${RS}`), u8("2\n")],
    outcome: { kind: "items", records: ['{"name":"ada"}', "2"], items: [{ name: "ada" }, 2] },
  },
  {
    cite: "RFC 7464 section 2.1, UTF-8",
    description: "A multi-byte character split across a chunk boundary decodes as one character.",
    framing: "json-seq",
    chunks: [
      [...u8(`${RS}"`), 0xc3],
      [0xa9, ...u8('"\n')],
    ],
    outcome: { kind: "items", records: ['"é"'], items: ["é"] },
  },
  {
    cite: "RFC 7464 section 2.1",
    description: "Whitespace before the first RS is tolerated and carries no element.",
    framing: "json-seq",
    chunks: [u8(` \r\n\t${RS}1\n`)],
    outcome: { kind: "items", records: ["1"], items: [1] },
  },
  {
    cite: "RFC 7464 section 2.1",
    description: "Content other than whitespace before the first RS is not a JSON text sequence.",
    framing: "json-seq",
    chunks: [u8(`x${RS}1\n`)],
    outcome: { kind: "framing-error", itemsYielded: 0 },
  },
  {
    cite: "RFC 7464 section 2.1",
    description: "Garbage in a later chunk, before any RS has arrived, is refused when it arrives.",
    framing: "json-seq",
    chunks: [u8(" \n"), u8("garbage")],
    outcome: { kind: "framing-error", itemsYielded: 0 },
  },
  {
    cite: "RFC 7464 sections 2.1 and 2.3",
    description: "A record that does not parse is skipped, and the items after it still arrive.",
    framing: "json-seq",
    chunks: [u8(`${RS}1\n${RS}{"a":\n${RS}3\n`)],
    outcome: { kind: "items", records: ["1", '{"a":', "3"], items: [1, 3], skipped: ['{"a":'] },
  },
  {
    cite: "RFC 7464 sections 2.1 and 2.3",
    description: "A record cut off by the next RS before its value closed is skipped.",
    framing: "json-seq",
    chunks: [u8(`${RS}{"a"${RS}{"b":1}\n`)],
    outcome: { kind: "items", records: ['{"a"', '{"b":1}'], items: [{ b: 1 }], skipped: ['{"a"'] },
  },
  {
    cite: "RFC 7464 sections 2.1 and 2.3",
    description:
      "A whitespace-only record is an element that is not a JSON text: it fails to parse and is skipped.",
    framing: "json-seq",
    chunks: [u8(`${RS}{"a":1}\n${RS} \n${RS}{"b":2}\n`)],
    outcome: {
      kind: "items",
      records: ['{"a":1}', " ", '{"b":2}'],
      items: [{ a: 1 }, { b: 2 }],
      skipped: [" "],
    },
  },
  {
    cite: "RFC 7464 sections 2.1 and 2.3",
    description: "A record that is only its LF is empty once the LF is stripped, and is skipped.",
    framing: "json-seq",
    chunks: [u8(`${RS}\n${RS}1\n`)],
    outcome: { kind: "items", records: ["", "1"], items: [1], skipped: [""] },
  },
  {
    cite: "RFC 7464 section 2.4",
    description:
      "A top-level number, or a literal or a prefix of one, with no whitespace after it may be truncated and is dropped, mid-stream as at the end.",
    framing: "json-seq",
    chunks: [u8(`${RS}123${RS}"ok"\n${RS}-${RS}fals${RS}1\n${RS}true`)],
    outcome: { kind: "items", records: ['"ok"', "1"], items: ["ok", 1] },
  },
  {
    cite: "RFC 7464 section 2.4",
    description:
      "Only a number or a literal can be truncated: a record that starts like no JSON value is malformed and reported as skipped, not silently dropped, even with no whitespace after it.",
    framing: "json-seq",
    chunks: [u8(`${RS}1\n${RS}bogus${RS}2\n`)],
    outcome: { kind: "items", records: ["1", "bogus", "2"], items: [1, 2], skipped: ["bogus"] },
  },
  {
    cite: "RFC 7464 section 2.4",
    description:
      "A record that is no prefix of true, false or null is malformed and reported as skipped, not a truncated literal.",
    framing: "json-seq",
    chunks: [u8(`${RS}nope`)],
    outcome: { kind: "items", records: ["nope"], items: [], skipped: ["nope"] },
  },
  {
    cite: "RFC 7464 section 2.4",
    description:
      "An object, array or string is self-delimited and kept at the end of the stream without its LF.",
    framing: "json-seq",
    chunks: [u8(`${RS}null\n${RS}{"a":1}`)],
    outcome: { kind: "items", records: ["null", '{"a":1}'], items: [null, { a: 1 }] },
  },
  {
    cite: "RFC 7464 section 2.1",
    description: "An empty body is a sequence of no items.",
    framing: "json-seq",
    chunks: [],
    outcome: { kind: "items", records: [], items: [] },
  },
];

export type SseTextDecodeVector = {
  readonly cite: string;
  readonly description: string;
  readonly data: "json" | "text";
  readonly chunks: readonly (readonly number[])[];
  /** What the decoder yields with no per-event hook. */
  readonly items: readonly unknown[];
};

// The event stream OpenAPI 3.2.1 section 4.14.6.3 prints, byte for byte: it ends with the LF after its last data line and no blank line.
const SPEC_EVENT_STREAM =
  "event: addString\n" +
  "data: This data is formatted\n" +
  "data: across two lines\n" +
  "retry: 5\n" +
  "\n" +
  "event: addInt64\n" +
  "data: 1234\n" +
  "unknownField: this is ignored\n" +
  "\n" +
  ": This is a comment\n" +
  "event: addJSON\n" +
  'data: {"foo": 42}\n';

export const SSE_TEXT_DECODE_VECTORS: readonly SseTextDecodeVector[] = [
  {
    cite: "OpenAPI 3.2.1 section 4.14.6.3, WHATWG HTML event-stream parsing",
    description:
      "The specification's example with its final blank line decodes in text mode to exactly the JSON Lines equivalent the specification prints.",
    data: "text",
    chunks: [u8(`${SPEC_EVENT_STREAM}\n`)],
    items: SPEC_SSE_ITEMS,
  },
  {
    cite: "OpenAPI 3.2.1 section 4.14.6.3, WHATWG HTML event-stream parsing",
    description:
      "The example's printed bytes end inside the third event, which the parser discards at end of stream.",
    data: "text",
    chunks: [u8(SPEC_EVENT_STREAM)],
    items: SPEC_SSE_ITEMS.slice(0, 2),
  },
  {
    cite: "OpenAPI 3.2.1 section 4.14.4",
    description: "In text mode data that looks like JSON stays its raw field text.",
    data: "text",
    chunks: [u8("id: 9\ndata: [1, 2]\n\n")],
    items: [{ data: "[1, 2]", id: "9" }],
  },
  {
    cite: "OpenAPI 3.2.1 section 4.14.4",
    description: "In JSON mode an event's data is decoded as a JSON document.",
    data: "json",
    chunks: [u8('event: addJSON\ndata: {"foo": 42}\n\n')],
    items: [{ event: "addJSON", data: { foo: 42 } }],
  },
];

/** The four framings an encoder writes, named as the MSW response payload kinds name them. */
export type SequenceEncoding = "json-lines" | "json-seq" | "sse-json" | "sse-text";

export type SequenceEncodeVector = {
  readonly cite: string;
  readonly description: string;
  readonly encoding: SequenceEncoding;
  readonly items: readonly unknown[];
  readonly outcome:
    | { readonly kind: "bytes"; readonly text: string }
    | { readonly kind: "refused"; readonly message: RegExp };
};

export const SEQUENCE_ENCODE_VECTORS: readonly SequenceEncodeVector[] = [
  {
    cite: "JSON Lines",
    description: "Each item is its JSON text followed by LF.",
    encoding: "json-lines",
    items: [{ a: 1 }, [2], "three", 4, null],
    outcome: { kind: "bytes", text: '{"a":1}\n[2]\n"three"\n4\nnull\n' },
  },
  {
    cite: "RFC 7464 section 2.2",
    description: "Each item is RS, its JSON text and LF.",
    encoding: "json-seq",
    items: [{ a: 1 }, [2], "three", 4, null],
    outcome: {
      kind: "bytes",
      text: `${RS}{"a":1}\n${RS}[2]\n${RS}"three"\n${RS}4\n${RS}null\n`,
    },
  },
  {
    cite: "JSON Lines",
    description: "No items is no bytes.",
    encoding: "json-lines",
    items: [],
    outcome: { kind: "bytes", text: "" },
  },
  {
    cite: "WHATWG HTML event-stream format",
    description:
      "A JSON-data event writes event, id and retry before its data, which is JSON text.",
    encoding: "sse-json",
    items: [
      { data: { foo: 42 }, event: "addJSON" },
      { data: 1, id: "7", retry: 0 },
    ],
    outcome: {
      kind: "bytes",
      text: 'event: addJSON\ndata: {"foo":42}\n\nid: 7\nretry: 0\ndata: 1\n\n',
    },
  },
  {
    cite: "OpenAPI 3.2.1 section 4.14.6.3, WHATWG HTML event-stream format",
    description:
      "The specification's three events in text mode: data with an LF becomes two data lines, and data that looks like JSON is written as it is.",
    encoding: "sse-text",
    items: SPEC_SSE_ITEMS,
    outcome: {
      kind: "bytes",
      text:
        "event: addString\nretry: 5\ndata: This data is formatted\ndata: across two lines\n\n" +
        "event: addInt64\ndata: 1234\n\n" +
        'event: addJSON\ndata: {"foo": 42}\n\n',
    },
  },
  {
    cite: "WHATWG HTML event-stream format",
    description:
      "Empty text data is one empty data line, which the parser dispatches as an empty string.",
    encoding: "sse-text",
    items: [{ data: "" }, { data: "a\n" }],
    outcome: { kind: "bytes", text: "data: \n\ndata: a\ndata: \n\n" },
  },
  {
    cite: "JSON Lines",
    description: "An item JSON.stringify cannot represent is refused.",
    encoding: "json-lines",
    items: [1, undefined],
    outcome: { kind: "refused", message: /not JSON-serializable/u },
  },
  {
    cite: "RFC 7464 section 2.2",
    description: "An item JSON.stringify cannot represent is refused.",
    encoding: "json-seq",
    items: [() => 1],
    outcome: { kind: "refused", message: /not JSON-serializable/u },
  },
  {
    cite: "JSON Lines",
    description: "An item JSON.stringify throws on is refused with that error.",
    encoding: "json-lines",
    items: [{ id: 1n }],
    outcome: { kind: "refused", message: /BigInt/u },
  },
  {
    cite: "WHATWG HTML event-stream format",
    description: "JSON event data JSON.stringify cannot represent is refused.",
    encoding: "sse-json",
    items: [{ data: undefined }],
    outcome: { kind: "refused", message: /not JSON-serializable/u },
  },
  {
    cite: "WHATWG HTML event-stream format, line endings",
    description:
      "Text data carrying a CR cannot round-trip, because the parser reads the CR as a line end.",
    encoding: "sse-text",
    items: [{ data: "a\rb" }],
    outcome: { kind: "refused", message: /CR, which cannot be framed/u },
  },
  {
    cite: "OpenAPI 3.2.1 section 4.14.4",
    description: "Text data that is not a string is refused.",
    encoding: "sse-text",
    items: [{ data: 42 }],
    outcome: { kind: "refused", message: /data must be a string/u },
  },
  {
    cite: "OpenAPI 3.2.1 section 4.14.4",
    description:
      "A text event with no data is refused, which is why a request body's text events are typed with a required string data.",
    encoding: "sse-text",
    items: [{}],
    // The client encoder and the MSW kernel word the refusal differently.
    outcome: { kind: "refused", message: /data must be a string|event object with data/u },
  },
  {
    cite: "WHATWG HTML event-stream format",
    description:
      "A text event's id carrying an LF cannot be framed, exactly as for a JSON-data event.",
    encoding: "sse-text",
    items: [{ data: "x", id: "a\nb" }],
    outcome: { kind: "refused", message: /cannot be framed/u },
  },
  {
    cite: "WHATWG HTML event-stream format",
    description:
      "A text event's retry must be a non-negative safe integer, exactly as for a JSON-data event.",
    encoding: "sse-text",
    items: [{ data: "x", retry: -1 }],
    outcome: { kind: "refused", message: /non-negative safe integer/u },
  },
];
