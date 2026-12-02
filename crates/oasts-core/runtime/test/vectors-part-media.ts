// Which declared media a multipart part whose media mix text and bytes is decoded under, shared by the client's response decoder and the MSW request decoder so both sides choose the same payload for the same part. Expected payloads are hand-derived from the rule, never recorded from either implementation: the declared media whose type and subtype equal the part's Content-Type (its parameters aside, since every media of one type and subtype takes the same payload), then a range of its type, then `*/*`, the first declared winning a tie; a part with no Content-Type is `text/plain` (RFC 2046 §5.1), and a part matching none of them is its raw bytes.

export type PartMediaVector = {
  readonly cite: string;
  readonly admitted: readonly string[];
  readonly payloads: readonly ("json" | "text" | "binary")[];
  // Each part's Content-Type, `undefined` for a part sent without one, and the payload it decodes to.
  readonly parts: readonly (readonly [string | undefined, "json" | "text" | "binary"])[];
};

export const PART_MEDIA_VECTORS: readonly PartMediaVector[] = [
  {
    cite: "a declared charset other than the one sent still selects that media's payload",
    admitted: ["text/plain; charset=utf-8", "image/png"],
    payloads: ["text", "binary"],
    parts: [
      ["text/plain; charset=latin1", "text"],
      ["text/plain; charset=utf-8", "text"],
      ['TEXT/PLAIN; Charset="UTF-8"', "text"],
      ["text/plain", "text"],
      [undefined, "text"],
      ["image/png; x=1", "binary"],
      ["application/json", "binary"],
    ],
  },
  {
    cite: "a type and subtype with other parameters beat a range of that type, a range beats `*/*` in any order, and a malformed declared media matches nothing",
    admitted: ["not a media type", "*/*", "application/*", "application/json; profile=a"],
    payloads: ["json", "text", "binary", "json"],
    parts: [
      ["application/json; profile=b", "json"],
      ["application/json", "json"],
      ["application/xml", "binary"],
      ["font/woff2", "text"],
    ],
  },
];
