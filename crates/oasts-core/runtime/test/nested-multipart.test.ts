import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { requestFailure } from "./result-narrowing.ts";
import {
  DecodeError,
  decodeMultipartResponse,
  decodePositionalMultipartResponse,
  type MultipartResponsePlan,
  type PositionalResponsePartPlan,
  type PositionalResponsePlan,
} from "../serialize.ts";
import {
  createTransport,
  execute,
  multipartBody,
  positionalMultipartBody,
  type BodyEncoder,
  type ExecutionResult,
  type MultipartFieldPlan,
  type OperationDescriptor,
  type PositionalMultipartPlan,
  type PositionalPartPlan,
} from "../transport.ts";
import { NESTED_BOUNDARY_VECTORS } from "./vectors-nested-boundary.ts";

const ENCODER = new TextEncoder();
const PNG = [0x89, 0x50, 0x4e, 0x47];

// Bytes as one string of code points 0 to 255, so a binary part compares as exactly the bytes sent.
function latin1(data: Uint8Array): string {
  return Buffer.from(data).toString("latin1");
}

function bytes(...chunks: readonly (string | readonly number[])[]): Uint8Array<ArrayBuffer> {
  const encoded = chunks.map((chunk) =>
    typeof chunk === "string" ? ENCODER.encode(chunk) : Uint8Array.from(chunk),
  );
  const joined = new Uint8Array(encoded.reduce((total, chunk) => total + chunk.length, 0));
  let offset = 0;
  for (const chunk of encoded) {
    joined.set(chunk, offset);
    offset += chunk.length;
  }
  return joined;
}

function operation(
  body: OperationDescriptor["body"],
  responses: OperationDescriptor["responses"] = [],
): OperationDescriptor {
  return {
    operationId: "bundle",
    method: "POST",
    path: [[{ kind: "literal", text: "/bundle" }]],
    params: [],
    body,
    accept: null,
    credentialHeaders: [],
    security: null,
    responses,
    baseUrl: { kind: "literal", value: "https://api.example.test" },
    fetchDefaults: {},
  };
}

async function sent(
  body: BodyEncoder,
  input: unknown,
): Promise<{ readonly contentType: string | null; readonly bytes: Uint8Array }> {
  let captured: Request | undefined;
  const transport = createTransport({
    fetch: async (request) => {
      captured = request;
      return new Response();
    },
  });
  await execute(transport, operation(body), { body: input });
  assert.ok(captured);
  return {
    contentType: captured.headers.get("content-type"),
    bytes: new Uint8Array(await captured.arrayBuffer()),
  };
}

async function encodeFailure(body: BodyEncoder, input: unknown): Promise<string> {
  const transport = createTransport({
    fetch: async () => {
      throw new Error("a request that fails to encode is never sent");
    },
  });
  const result: ExecutionResult | Response = await execute(transport, operation(body), {
    body: input,
  });
  assert.ok(!(result instanceof Response));
  const failure = requestFailure(result);
  assert.equal(failure.outcome, "request-encode");
  return failure.message;
}

const unnamed = { kind: "unnamed" } as const;
const fixed = (value: string) => ({ kind: "fixed", value }) as const;

const jsonPart: PositionalPartPlan = {
  naming: unnamed,
  payload: "json",
  contentType: fixed("application/json"),
  wrapper: false,
};

// OAS 3.2 §4.15.4.10, with its XML part's schema a string: a JSON array, then a nested multipart/mixed of XML, plain text and a PNG image.
const nestedParts: PositionalMultipartPlan = {
  prefix: [
    { naming: unnamed, payload: "text", contentType: fixed("application/xml"), wrapper: false },
    { naming: unnamed, payload: "text", contentType: fixed("text/plain"), wrapper: false },
    { naming: unnamed, payload: "binary", contentType: fixed("image/png"), wrapper: false },
  ],
  rest: null,
  required: 3,
};

function bundlePlan(nestedMedia: string): PositionalMultipartPlan {
  return {
    prefix: [
      jsonPart,
      {
        naming: unnamed,
        payload: "multipart",
        contentType: fixed(nestedMedia),
        wrapper: false,
        nested: nestedParts,
      },
    ],
    rest: null,
    required: 2,
  };
}

const bundleInput = [
  [1, 2],
  ["<a/>", "hi", Uint8Array.from(PNG)],
];

// Boundaries derived independently of this code, from the SHA-256 rule over the length-prefixed payloads, the nested body framed first.
const INNER = "oxb-811687d16490a601a9dc6e19";
const OUTER = "oxb-9e705c617abbe0056d04fd60";
const INNER_BODY =
  `--${INNER}\r\nContent-Type: application/xml\r\n\r\n<a/>\r\n` +
  `--${INNER}\r\nContent-Type: text/plain\r\n\r\nhi\r\n` +
  `--${INNER}\r\nContent-Type: image/png\r\n\r\n\u0089PNG\r\n--${INNER}--`;
const BUNDLE_BYTES =
  `--${OUTER}\r\nContent-Type: application/json\r\n\r\n[1,2]\r\n` +
  `--${OUTER}\r\nContent-Type: multipart/mixed; boundary=${INNER}\r\n\r\n${INNER_BODY}\r\n--${OUTER}--`;

// A wrapped part by name admitting JSON and a PNG image, with the payload each takes.
function jsonOrImage(payloads: readonly ("json" | "text" | "binary")[]): MultipartFieldPlan {
  return {
    name: "doc",
    required: true,
    repeated: false,
    wrapper: true,
    payload: "json",
    payloads,
    contentType: { kind: "selected", admitted: ["application/json", "image/png"] },
    filename: false,
  };
}

describe("nested multipart request part", () => {
  test("frames the spec's nested multipart/mixed example with a boundary of its own", async () => {
    const request = await sent(
      positionalMultipartBody(bundlePlan("multipart/mixed"), "multipart/mixed"),
      bundleInput,
    );
    assert.equal(request.contentType, `multipart/mixed; boundary=${OUTER}`);
    assert.equal(latin1(request.bytes), BUNDLE_BYTES);
  });

  test("drops a boundary the document declares on the nested media type", async () => {
    const request = await sent(
      positionalMultipartBody(bundlePlan("multipart/mixed; boundary=xyz"), "multipart/mixed"),
      bundleInput,
    );
    assert.equal(latin1(request.bytes), BUNDLE_BYTES);
  });

  test("nests each item of a repeated by-name field as a part of its own", async () => {
    const field: MultipartFieldPlan = {
      name: "bundle",
      required: true,
      repeated: true,
      wrapper: false,
      payload: "multipart",
      contentType: fixed("multipart/mixed"),
      nested: {
        prefix: [
          { naming: unnamed, payload: "text", contentType: fixed("text/plain"), wrapper: false },
        ],
        rest: null,
        required: 1,
      },
      filename: false,
    };
    const first = "oxb-3b196fd4907bedf51c3090e9";
    const second = "oxb-5c53585edd9ec296f5537f01";
    const form = "oxb-41c4b251339eaac0d13ca90f";
    const request = await sent(multipartBody([field]), { bundle: [["a"], ["b"]] });
    assert.equal(request.contentType, `multipart/form-data; boundary=${form}`);
    assert.equal(
      latin1(request.bytes),
      `--${form}\r\nContent-Disposition: form-data; name="bundle"\r\nContent-Type: multipart/mixed; boundary=${first}\r\n\r\n` +
        `--${first}\r\nContent-Type: text/plain\r\n\r\na\r\n--${first}--\r\n` +
        `--${form}\r\nContent-Disposition: form-data; name="bundle"\r\nContent-Type: multipart/mixed; boundary=${second}\r\n\r\n` +
        `--${second}\r\nContent-Type: text/plain\r\n\r\nb\r\n--${second}--\r\n--${form}--`,
    );
  });

  test("encodes an object value nested under multipart/form-data by name", async () => {
    const plan: PositionalMultipartPlan = {
      prefix: [
        {
          naming: unnamed,
          payload: "multipart",
          contentType: fixed("multipart/form-data"),
          wrapper: false,
          nested: [
            {
              name: "a",
              required: true,
              repeated: false,
              wrapper: false,
              payload: "text",
              contentType: fixed("text/plain"),
              filename: false,
            },
          ],
        },
      ],
      rest: null,
      required: 1,
    };
    const inner = "oxb-028f0df5b8596fbcd10c9720";
    const outer = "oxb-45ddd56431892729b7f5485b";
    const request = await sent(positionalMultipartBody(plan, "multipart/mixed"), [{ a: "x" }]);
    assert.equal(request.contentType, `multipart/mixed; boundary=${outer}`);
    assert.equal(
      latin1(request.bytes),
      `--${outer}\r\nContent-Type: multipart/form-data; boundary=${inner}\r\n\r\n` +
        `--${inner}\r\nContent-Disposition: form-data; name="a"\r\nContent-Type: text/plain\r\n\r\nx\r\n--${inner}--\r\n--${outer}--`,
    );
  });

  test("refuses an upload under the JSON media of a nested part by name mixing JSON and bytes, which a top-level part by name sends as JSON", async () => {
    const plan: PositionalMultipartPlan = {
      prefix: [
        {
          naming: unnamed,
          payload: "multipart",
          contentType: fixed("multipart/form-data"),
          wrapper: false,
          nested: [jsonOrImage(["json", "binary"])],
        },
      ],
      rest: null,
      required: 1,
    };
    assert.equal(
      await encodeFailure(positionalMultipartBody(plan, "multipart/mixed"), [
        { doc: { body: new Blob(["png"]), contentType: "application/json" } },
      ]),
      "multipart field doc takes an upload only under a byte media type, not under its JSON media type",
    );
    // A part by name whose media all take JSON keeps serializing what it is given, as it always has.
    const request = await sent(multipartBody([jsonOrImage(["json", "json"])]), {
      doc: { body: new Blob(["png"]), contentType: "application/json" },
    });
    const form = String(request.contentType).slice("multipart/form-data; boundary=".length);
    assert.equal(
      latin1(request.bytes),
      `--${form}\r\nContent-Disposition: form-data; name="doc"\r\nContent-Type: application/json\r\n\r\n{}\r\n--${form}--`,
    );
  });

  test("refuses a nested value of the wrong shape as request-encode", async () => {
    assert.equal(
      await encodeFailure(
        positionalMultipartBody(bundlePlan("multipart/mixed"), "multipart/mixed"),
        [[1], "not parts"],
      ),
      "positional multipart body must be an array",
    );
  });

  test("refuses a nested value with no part to send as request-encode", async () => {
    const optionalNested: PositionalMultipartPlan = {
      prefix: [
        jsonPart,
        {
          naming: unnamed,
          payload: "multipart",
          contentType: fixed("multipart/mixed"),
          wrapper: false,
          nested: { prefix: [jsonPart], rest: null, required: 0 },
        },
      ],
      rest: null,
      required: 2,
    };
    assert.equal(
      await encodeFailure(positionalMultipartBody(optionalNested, "multipart/mixed"), [[1], []]),
      "positional multipart body has no parts to send, and a multipart body needs at least one",
    );
  });
});

const unnamedSlot = (payload: "json" | "text" | "binary" | "wire"): PositionalResponsePartPlan => ({
  naming: unnamed,
  payload,
});

// The spec example as a response: the outer and the nested tuple are both open, so later parts decode by their own Content-Type.
const readBundle: PositionalResponsePlan = {
  prefix: [
    unnamedSlot("json"),
    {
      naming: unnamed,
      payload: "multipart",
      nested: {
        prefix: [unnamedSlot("text"), unnamedSlot("text"), unnamedSlot("binary")],
        rest: unnamedSlot("wire"),
        required: 3,
      },
    },
  ],
  rest: unnamedSlot("wire"),
  required: 2,
};

function bundleResponse(nestedContentType: string): Uint8Array<ArrayBuffer> {
  return bytes(
    "--out\r\nContent-Type: application/json\r\n\r\n[1,2]\r\n--out\r\n",
    nestedContentType,
    "\r\n\r\n--in\r\nContent-Type: application/xml\r\n\r\n<a/>\r\n--in\r\n\r\nhi\r\n--in\r\nContent-Type: image/png\r\n\r\n",
    PNG,
    "\r\n--in--\r\n--out--",
  );
}

describe("nested multipart response part", () => {
  test("decodes the spec's nested multipart/mixed example at the part's own boundary", () => {
    assert.deepEqual(
      decodePositionalMultipartResponse(
        bundleResponse('Content-Type: multipart/mixed; charset=utf-8; boundary="in"'),
        [["boundary", "out"]],
        readBundle,
      ),
      [
        [1, 2],
        ["<a/>", "hi", Uint8Array.from(PNG)],
      ],
    );
  });

  test("decodes a nested multipart/form-data part by name", () => {
    const plan: MultipartResponsePlan = {
      parts: [
        {
          name: "bundle",
          repeated: false,
          payload: "multipart",
          nested: {
            parts: [{ name: "a", payload: "text", repeated: false }],
            additional: { payload: "wire", repeated: false },
          },
        },
      ],
      additional: { payload: "wire", repeated: false },
    };
    const body = bytes(
      '--out\r\nContent-Disposition: form-data; name="bundle"\r\nContent-Type: multipart/form-data; boundary=in\r\n\r\n',
      '--in\r\nContent-Disposition: form-data; name="a"\r\n\r\nx\r\n--in--\r\n--out--',
    );
    assert.deepEqual(decodeMultipartResponse(body, [["boundary", "out"]], plan), {
      bundle: { a: "x" },
    });
  });

  for (const [label, header, reason] of [
    ["no Content-Type", "X-Note: none", "no Content-Type"],
    [
      "a Content-Type with no boundary",
      "Content-Type: multipart/mixed; charset; type=x",
      "no boundary",
    ],
    ["an empty boundary", 'Content-Type: multipart/mixed; boundary=""', "an empty boundary"],
    [
      "a boundary outside RFC 2046 bchars",
      'Content-Type: multipart/mixed; boundary="i@n"',
      "a commercial at is not a bchar",
    ],
  ] as const) {
    test(`refuses a nested part with ${label}`, () => {
      assert.throws(
        () =>
          decodePositionalMultipartResponse(
            bundleResponse(header),
            [["boundary", "out"]],
            readBundle,
          ),
        new DecodeError(
          "multipart part 1 is nested multipart, but its Content-Type has no valid boundary parameter",
        ),
        reason,
      );
    });
  }

  // One nested part holding one text part, decoded by position.
  const readOne: PositionalResponsePlan = {
    prefix: [
      {
        naming: unnamed,
        payload: "multipart",
        nested: { prefix: [unnamedSlot("text")], rest: null, required: 1 },
      },
    ],
    rest: null,
    required: 1,
  };
  for (const vector of NESTED_BOUNDARY_VECTORS) {
    test(`${vector.decoded ? "decodes" : "refuses"} a nested part with ${vector.description}, against the shared vector`, () => {
      const body = bytes(
        `--out\r\nContent-Type: ${vector.contentType}\r\n\r\n`,
        `--${vector.frame}\r\nContent-Type: text/plain\r\n\r\na\r\n--${vector.frame}--\r\n--out--`,
      );
      const decode = () => decodePositionalMultipartResponse(body, [["boundary", "out"]], readOne);
      if (vector.decoded) {
        assert.deepEqual(decode(), [["a"]]);
        return;
      }
      assert.throws(
        decode,
        new DecodeError(
          "multipart part 0 is nested multipart, but its Content-Type has no valid boundary parameter",
        ),
      );
    });
  }

  test("labels a nested body that does not match its nested plan, keeping the reason as the cause", () => {
    const body = bytes(
      "--out\r\nContent-Type: application/json\r\n\r\n[1,2]\r\n--out\r\nContent-Type: multipart/mixed; boundary=in\r\n\r\n--in\r\n\r\nhi\r\n--in--\r\n--out--",
    );
    assert.throws(
      () => decodePositionalMultipartResponse(body, [["boundary", "out"]], readBundle),
      (error: unknown) =>
        error instanceof DecodeError &&
        error.message ===
          "multipart part 1 is not the nested multipart body its Encoding Object declares" &&
        error.cause instanceof DecodeError &&
        error.cause.message ===
          "multipart response has too few parts: 1 of the 3 its schema requires",
    );
  });

  test("reports a nested part with no boundary as response-decode", async () => {
    const response = new Response(bundleResponse("Content-Type: multipart/mixed"), {
      status: 200,
      headers: { "Content-Type": "multipart/mixed; boundary=out" },
    });
    const descriptor = operation(null, [
      {
        match: "200",
        kind: "exact",
        status: 200,
        bodyless: false,
        media: [
          ["multipart/mixed", { decodeParts: decodePositionalMultipartResponse, plan: readBundle }],
        ],
        hasContentTypeDiscriminant: false,
      },
    ]);
    const result = await execute(createTransport({ fetch: async () => response }), descriptor, {});
    assert.equal(result.outcome, "response-decode");
    assert.ok(result.cause instanceof DecodeError);
    assert.equal(
      result.cause.message,
      "multipart part 1 is nested multipart, but its Content-Type has no valid boundary parameter",
    );
  });
});

describe("nested multipart round trip", () => {
  // Two nested levels: the second part of the body nests a multipart/mixed whose second part nests another.
  const leaf: PositionalMultipartPlan = {
    prefix: [
      { naming: unnamed, payload: "text", contentType: fixed("text/plain"), wrapper: false },
      { naming: unnamed, payload: "binary", contentType: fixed("image/png"), wrapper: false },
    ],
    rest: null,
    required: 2,
  };
  const middle: PositionalMultipartPlan = {
    prefix: [
      jsonPart,
      {
        naming: unnamed,
        payload: "multipart",
        contentType: fixed("multipart/mixed"),
        wrapper: false,
        nested: leaf,
      },
    ],
    rest: null,
    required: 2,
  };
  const request: PositionalMultipartPlan = {
    prefix: [
      jsonPart,
      {
        naming: unnamed,
        payload: "multipart",
        contentType: fixed("multipart/mixed"),
        wrapper: false,
        nested: middle,
      },
    ],
    rest: null,
    required: 2,
  };
  const response: PositionalResponsePlan = {
    prefix: [
      unnamedSlot("json"),
      {
        naming: unnamed,
        payload: "multipart",
        nested: {
          prefix: [
            unnamedSlot("json"),
            {
              naming: unnamed,
              payload: "multipart",
              nested: {
                prefix: [unnamedSlot("text"), unnamedSlot("binary")],
                rest: null,
                required: 2,
              },
            },
          ],
          rest: null,
          required: 2,
        },
      },
    ],
    rest: null,
    required: 2,
  };

  test("decodes a two-level nested body to the value it was encoded from", async () => {
    const value = [
      { id: 7 },
      [
        ["x", 1],
        ["leaf", Uint8Array.from(PNG)],
      ],
    ];
    const encoded = await sent(positionalMultipartBody(request, "multipart/mixed"), value);
    const boundary = encoded.contentType?.split("boundary=")[1];
    assert.ok(boundary !== undefined);
    assert.deepEqual(
      decodePositionalMultipartResponse(encoded.bytes, [["boundary", boundary]], response),
      value,
    );
  });
});
