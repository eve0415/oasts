// Frozen nested multipart boundary vectors. NEVER regenerate these from implementation output: every verdict is read off the cited text by hand.
//
// Each vector is the Content-Type of a part declared as a nested multipart body, whose own body is framed by `--` and `frame` around one text part holding `a`.
// The MSW runtime reads it as a request part decoded by position; the client runtime reads it as a part of a multipart response decoded by position.
//
// Sources:
//
//   RFC 2046 section 5.1.1: the boundary of a multipart body is the `boundary` parameter of its own Content-Type, 1 to 70 characters from `bchars`, not ending in a space.
//   RFC 9110 section 5.6.6: "Parameter names are case-insensitive", so `Boundary` and `BOUNDARY` name the one `boundary` parameter, and a Content-Type that gives it twice, with equal values or not, does not say which boundary frames the body, so the part is refused.

export type NestedBoundaryVector = {
  readonly description: string;
  readonly contentType: string;
  /** The boundary the nested body is framed with. */
  readonly frame: string;
  /** Whether both runtimes decode the nested body to its one part, `a`, or refuse the part. */
  readonly decoded: boolean;
};

export const NESTED_BOUNDARY_VECTORS: readonly NestedBoundaryVector[] = [
  {
    description: "one boundary",
    contentType: "multipart/mixed; boundary=in",
    frame: "in",
    decoded: true,
  },
  {
    description: "one boundary whose parameter name is not lowercase",
    contentType: "multipart/mixed; Boundary=in",
    frame: "in",
    decoded: true,
  },
  {
    description: "one quoted boundary beside another parameter",
    contentType: 'multipart/mixed; charset=utf-8; boundary="in"',
    frame: "in",
    decoded: true,
  },
  {
    description: "one boundary RFC 2046 does not allow",
    contentType: 'multipart/mixed; boundary="a@b"',
    frame: "a@b",
    decoded: false,
  },
  {
    description: "two boundaries, the body framed by the first",
    contentType: "multipart/mixed; boundary=in; boundary=zz",
    frame: "in",
    decoded: false,
  },
  {
    description: "two boundaries, the body framed by the second",
    contentType: "multipart/mixed; boundary=zz; boundary=in",
    frame: "in",
    decoded: false,
  },
  {
    description: "the same boundary twice",
    contentType: "multipart/mixed; boundary=in; boundary=in",
    frame: "in",
    decoded: false,
  },
  {
    description: "the same boundary twice under names that differ only in case",
    contentType: "multipart/mixed; Boundary=in; BOUNDARY=in",
    frame: "in",
    decoded: false,
  },
  {
    description: "an empty boundary before an allowed one",
    contentType: 'multipart/mixed; boundary=""; boundary=in',
    frame: "in",
    decoded: false,
  },
  {
    description: "a boundary RFC 2046 does not allow before an allowed one",
    contentType: 'multipart/mixed; boundary="a@b"; boundary=in',
    frame: "in",
    decoded: false,
  },
];
