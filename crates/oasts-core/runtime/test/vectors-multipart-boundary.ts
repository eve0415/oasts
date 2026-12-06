// Frozen multipart boundary vectors. NEVER regenerate these from implementation output: every verdict is read off the grammar below by hand.
//
// One set of vectors drives both runtimes: the client's `validMultipartBoundary` (`serialize.ts`), through the buffered response decoder, and the MSW runtime's (`msw-runtime.ts`), called directly, since the MSW media-type parser refuses some of these values in a quoted parameter before the boundary rule sees them.
//
// RFC 2046 section 5.1.1:
//   boundary := 0*69<bchars> bcharsnospace
//   bchars := bcharsnospace / " "
//   bcharsnospace := DIGIT / ALPHA / "'" / "(" / ")" / "+" / "_" / "," / "-" / "." / "/" / ":" / "=" / "?"
// So a boundary is 1 to 70 characters, each a digit, an ASCII letter, a space or one of the 12 punctuation characters above, and its last character is not a space.
// The boundary is the parameter's value after any quoting is undone, so `boundary="a b"` carries the boundary `a b`.

export type MultipartBoundaryVector = {
  readonly description: string;
  readonly boundary: string;
  readonly valid: boolean;
};

export const MULTIPART_BOUNDARY_VECTORS: readonly MultipartBoundaryVector[] = [
  { description: "one character, the shortest", boundary: "a", valid: true },
  { description: "70 characters, the longest", boundary: "a".repeat(70), valid: true },
  { description: "digits and letters of both cases", boundary: "09azAZ", valid: true },
  { description: "an inner space", boundary: "simple boundary", valid: true },
  { description: "a leading space", boundary: " a", valid: true },
  { description: "an apostrophe", boundary: "a'b", valid: true },
  { description: "an opening parenthesis", boundary: "a(b", valid: true },
  { description: "a closing parenthesis", boundary: "a)b", valid: true },
  { description: "a plus sign", boundary: "a+b", valid: true },
  { description: "an underscore", boundary: "a_b", valid: true },
  { description: "a comma", boundary: "a,b", valid: true },
  { description: "a hyphen", boundary: "a-b", valid: true },
  { description: "a full stop", boundary: "a.b", valid: true },
  { description: "a solidus", boundary: "a/b", valid: true },
  { description: "a colon", boundary: "a:b", valid: true },
  { description: "an equals sign", boundary: "a=b", valid: true },
  { description: "a question mark", boundary: "a?b", valid: true },
  { description: "empty", boundary: "", valid: false },
  { description: "71 characters, one past the longest", boundary: "a".repeat(71), valid: false },
  { description: "a trailing space", boundary: "a ", valid: false },
  { description: "a space alone, which is also a trailing space", boundary: " ", valid: false },
  { description: "a commercial at, outside bchars", boundary: "a@b", valid: false },
  { description: "a quotation mark, outside bchars", boundary: 'a"b', valid: false },
  { description: "a non-ASCII letter, outside bchars", boundary: "aéb", valid: false },
  { description: "a horizontal tab, outside bchars", boundary: "a\tb", valid: false },
];
