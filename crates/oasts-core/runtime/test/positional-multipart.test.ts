import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { requestFailure } from "./result-narrowing.ts";
import {
  createTransport,
  discriminatedBody,
  execute,
  positionalMultipartBody,
  type ExecutionResult,
  type OperationDescriptor,
  type PositionalMultipartPlan,
  type PositionalPartPlan,
} from "../transport.ts";

const UTF8_DECODER = new TextDecoder();

function operation(body: OperationDescriptor["body"]): OperationDescriptor {
  return {
    operationId: "upload",
    method: "POST",
    path: [[{ kind: "literal", text: "/upload" }]],
    params: [],
    body,
    accept: null,
    credentialHeaders: [],
    security: null,
    responses: [],
    baseUrl: { kind: "literal", value: "https://api.example.test" },
    fetchDefaults: {},
  };
}

async function sent(
  body: OperationDescriptor["body"],
  input: unknown,
): Promise<{
  readonly contentType: string | null;
  readonly text: string;
  readonly bytes: Uint8Array;
}> {
  let captured: Request | undefined;
  const transport = createTransport({
    fetch: async (request) => {
      captured = request;
      return new Response();
    },
  });
  await execute(transport, operation(body), { body: input });
  assert.ok(captured);
  const bytes = new Uint8Array(await captured.arrayBuffer());
  return {
    contentType: captured.headers.get("content-type"),
    text: UTF8_DECODER.decode(bytes),
    bytes,
  };
}

async function encodeFailure(body: OperationDescriptor["body"], input: unknown): Promise<string> {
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
  assert.ok(failure.cause instanceof TypeError, String(failure.cause));
  return failure.message;
}

const json: PositionalPartPlan = {
  naming: { kind: "unnamed" },
  payload: "json",
  contentType: { kind: "fixed", value: "application/json" },
  wrapper: false,
};

const text: PositionalPartPlan = {
  naming: { kind: "unnamed" },
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
  wrapper: false,
};

// OAS 3.2 §4.15.4.6: a JSON metadata part, then an image whose media the caller selects from `image/*`.
const orderedUnnamed: PositionalMultipartPlan = {
  prefix: [
    json,
    {
      naming: { kind: "unnamed" },
      payload: "binary",
      payloads: ["binary"],
      contentType: { kind: "selected", admitted: ["image/*"] },
      wrapper: true,
    },
  ],
  rest: null,
  required: 2,
};

const contentLocation = [{ name: "Content-Location", required: true }] as const;

// OAS 3.2 §4.15.4.7: the root HTML part, then resources of a selected media, each with a required Content-Location.
const orderedWithHeader: PositionalMultipartPlan = {
  prefix: [
    {
      naming: { kind: "unnamed" },
      payload: "text",
      contentType: { kind: "fixed", value: "text/html" },
      wrapper: true,
      headers: contentLocation,
    },
  ],
  rest: {
    naming: { kind: "unnamed" },
    payload: "text",
    payloads: ["text", "text", "text"],
    contentType: { kind: "selected", admitted: ["text/css", "text/javascript", "image/*"] },
    wrapper: true,
    headers: contentLocation,
  },
  required: 1,
};

describe("positional multipart request body", () => {
  test("sends the parts of an ordered, unnamed multipart body in order, with no Content-Disposition", async () => {
    const request = await sent(positionalMultipartBody(orderedUnnamed, "multipart/mixed"), [
      { author: "Ada" },
      { body: Uint8Array.of(0x89, 0x50, 0x4e, 0x47), contentType: "image/png" },
    ]);

    assert.equal(request.contentType, "multipart/mixed; boundary=oxb-aef4da523b343efd24ea12b3");
    assert.deepEqual(
      request.bytes,
      Uint8Array.from([
        ...new TextEncoder().encode(
          '--oxb-aef4da523b343efd24ea12b3\r\nContent-Type: application/json\r\n\r\n{"author":"Ada"}\r\n--oxb-aef4da523b343efd24ea12b3\r\nContent-Type: image/png\r\n\r\n',
        ),
        0x89,
        0x50,
        0x4e,
        0x47,
        ...new TextEncoder().encode("\r\n--oxb-aef4da523b343efd24ea12b3--"),
      ]),
    );
  });

  test("writes each part's declared headers after its Content-Type", async () => {
    const request = await sent(
      positionalMultipartBody(orderedWithHeader, 'multipart/related;type="text/html"'),
      [
        { body: "<html/>", headers: { "Content-Location": "https://example.test/index.html" } },
        {
          body: "p{}",
          contentType: "text/css",
          headers: { "Content-Location": "https://example.test/site.css" },
        },
      ],
    );

    assert.equal(
      request.contentType,
      'multipart/related; type="text/html"; boundary=oxb-9f3d11e51c5098c20cb28908',
    );
    assert.equal(
      request.text,
      "--oxb-9f3d11e51c5098c20cb28908\r\nContent-Type: text/html\r\nContent-Location: https://example.test/index.html\r\n\r\n<html/>\r\n" +
        "--oxb-9f3d11e51c5098c20cb28908\r\nContent-Type: text/css\r\nContent-Location: https://example.test/site.css\r\n\r\np{}\r\n" +
        "--oxb-9f3d11e51c5098c20cb28908--",
    );
  });

  test("sends no trailing absent part and refuses an absent part before a present one", async () => {
    const optional: PositionalMultipartPlan = { prefix: [text, text], rest: null, required: 0 };
    const body = positionalMultipartBody(optional, "multipart/mixed");

    const trailing = await sent(body, ["a", undefined]);
    assert.equal(
      trailing.text,
      "--oxb-3b196fd4907bedf51c3090e9\r\nContent-Type: text/plain\r\n\r\na\r\n--oxb-3b196fd4907bedf51c3090e9--",
    );
    assert.equal(
      await encodeFailure(body, [undefined, "b"]),
      "positional multipart part 0 is missing but part 1 is present",
    );
    // A hole in a sparse array is an absent part too.
    const sparse: unknown[] = [];
    sparse[1] = "b";
    assert.equal(
      await encodeFailure(body, sparse),
      "positional multipart part 0 is missing but part 1 is present",
    );
  });

  test("refuses a body that is not an array or has too few or too many parts", async () => {
    const closed = positionalMultipartBody(
      { prefix: [text, text], rest: null, required: 1 },
      "multipart/mixed",
    );
    assert.equal(
      await encodeFailure(closed, { 0: "a" }),
      "positional multipart body must be an array",
    );
    assert.equal(
      await encodeFailure(closed, []),
      "positional multipart body has 0 parts, fewer than the 1 it requires",
    );
    assert.equal(
      await encodeFailure(closed, ["a", "b", "c"]),
      "positional multipart body takes at most 2 parts, got 3",
    );
    assert.equal(await encodeFailure(closed, [null]), "positional multipart part 0 cannot be null");
  });

  test("sends every part past the prefix with the rest's plan", async () => {
    const request = await sent(
      positionalMultipartBody({ prefix: [text], rest: json, required: 1 }, "multipart/mixed"),
      ["a", 1, [2]],
    );
    assert.equal(
      request.text,
      "--oxb-6b7c40ef5c70bd7e3b7b34cc\r\nContent-Type: text/plain\r\n\r\na\r\n" +
        "--oxb-6b7c40ef5c70bd7e3b7b34cc\r\nContent-Type: application/json\r\n\r\n1\r\n" +
        "--oxb-6b7c40ef5c70bd7e3b7b34cc\r\nContent-Type: application/json\r\n\r\n[2]\r\n" +
        "--oxb-6b7c40ef5c70bd7e3b7b34cc--",
    );
  });

  test("refuses a wrapper that is not an object or carries no body", async () => {
    const body = positionalMultipartBody(orderedWithHeader, "multipart/related");
    assert.equal(
      await encodeFailure(body, ["<html/>"]),
      "positional multipart part 0 wrapper must be an object",
    );
    // An array is not a wrapper object either.
    assert.equal(
      await encodeFailure(body, [["<html/>"]]),
      "positional multipart part 0 wrapper must be an object",
    );
    assert.equal(
      await encodeFailure(body, [{ headers: { "Content-Location": "https://example.test/" } }]),
      "positional multipart part 0 has no body",
    );
  });

  test("reads only the declared part headers, in plan order", async () => {
    const plan: PositionalMultipartPlan = {
      prefix: [
        {
          ...text,
          wrapper: true,
          headers: [
            { name: "X-Count", required: false },
            { name: "X-Flag", required: false },
            { name: "X-Big", required: false },
            { name: "X-Absent", required: false },
            { name: "X-Tab", required: true },
          ],
        },
      ],
      rest: null,
      required: 1,
    };
    // An inherited or undeclared member is never sent, and a header value may hold a horizontal tab.
    const headers = Object.assign(Object.create({ "X-Absent": "inherited" }), {
      "X-Tab": "a\tb",
      "X-Undeclared": "x",
      "X-Big": 9007199254740993n,
      "X-Flag": false,
      "X-Count": 3,
    });
    const request = await sent(positionalMultipartBody(plan, "multipart/mixed"), [
      { body: "v", headers },
    ]);
    assert.equal(
      request.text,
      "--oxb-748cddcf29a285378d5ed89a\r\nContent-Type: text/plain\r\nX-Count: 3\r\nX-Flag: false\r\nX-Big: 9007199254740993\r\nX-Tab: a\tb\r\n\r\nv\r\n--oxb-748cddcf29a285378d5ed89a--",
    );
  });

  test("refuses a missing required header, a header value that is not a primitive, and a headers member that is not an object", async () => {
    const body = positionalMultipartBody(orderedWithHeader, "multipart/related");
    assert.equal(
      await encodeFailure(body, [{ body: "<html/>" }]),
      "positional multipart part 0 is missing required header Content-Location",
    );
    assert.equal(
      await encodeFailure(body, [
        { body: "<html/>", headers: { "Content-Location": { href: "x" } } },
      ]),
      "positional multipart part 0 header Content-Location must be a string, number, boolean or bigint",
    );
    assert.equal(
      await encodeFailure(body, [{ body: "<html/>", headers: "Content-Location: x" }]),
      "positional multipart part 0 headers must be an object",
    );
  });

  // A part header value is caller input written into the body's header block, so a line break in it would start a header or a part of the caller's choosing.
  test("refuses a part header value holding a control character other than a horizontal tab", async () => {
    const body = positionalMultipartBody(orderedWithHeader, "multipart/related");
    for (const value of [
      "https://example.test/\r\nContent-Type: text/evil",
      "https://example.test/\nX: y",
      "https://example.test/\r",
      "a\u0000b",
      "a\u0008b",
      "a\u001fb",
      "a\u007fb",
    ]) {
      assert.equal(
        await encodeFailure(body, [{ body: "<html/>", headers: { "Content-Location": value } }]),
        "multipart part header Content-Location value contains a control character",
        JSON.stringify(value),
      );
    }
  });

  test("refuses a part header name that is not a token", async () => {
    const plan: PositionalMultipartPlan = {
      prefix: [{ ...text, wrapper: true, headers: [{ name: "X-A: b\r\nX-C", required: true }] }],
      rest: null,
      required: 1,
    };
    assert.equal(
      await encodeFailure(positionalMultipartBody(plan, "multipart/mixed"), [
        { body: "v", headers: { "X-A: b\r\nX-C": "d" } },
      ]),
      'multipart part header name "X-A: b\\r\\nX-C" is not a token',
    );
  });

  test("sends a fixed media type whatever contentType the wrapper carries", async () => {
    const request = await sent(positionalMultipartBody(orderedWithHeader, "multipart/related"), [
      {
        body: "<html/>",
        contentType: "text/evil",
        headers: { "Content-Location": "https://example.test/index.html" },
      },
    ]);
    assert.ok(request.text.includes("\r\nContent-Type: text/html\r\n"), request.text);
    assert.ok(!request.text.includes("text/evil"), request.text);
  });

  test("selects the payload kind of the selected media type", async () => {
    const plan: PositionalMultipartPlan = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "text",
          payloads: ["text", "json"],
          contentType: { kind: "selected", admitted: ["text/plain", "application/json"] },
          wrapper: true,
        },
      ],
      rest: null,
      required: 1,
    };
    const request = await sent(positionalMultipartBody(plan, "multipart/mixed"), [
      { body: { a: 1 }, contentType: "application/json" },
    ]);
    assert.equal(
      request.text,
      '--oxb-37b3e6066c98ad57f90d4c84\r\nContent-Type: application/json\r\n\r\n{"a":1}\r\n--oxb-37b3e6066c98ad57f90d4c84--',
    );
    // A plan with no per-media payload kinds takes its one payload kind, and one missing the selected index refuses the part.
    const single = await sent(
      positionalMultipartBody(
        { prefix: [{ ...plan.prefix[0], payloads: undefined }], rest: null, required: 1 },
        "multipart/mixed",
      ),
      [{ body: "s", contentType: "application/json" }],
    );
    assert.ok(single.text.includes("Content-Type: application/json\r\n\r\ns\r\n"), single.text);
    assert.equal(
      await encodeFailure(
        positionalMultipartBody(
          { prefix: [{ ...plan.prefix[0], payloads: ["text"] }], rest: null, required: 1 },
          "multipart/mixed",
        ),
        [{ body: "s", contentType: "application/json" }],
      ),
      "positional multipart part 0 has no payload kind for the selected media type",
    );
  });

  test("writes a part with no header field as its blank line and body", async () => {
    const request = await sent(
      positionalMultipartBody(
        {
          prefix: [
            {
              naming: { kind: "unnamed" },
              payload: "text",
              contentType: { kind: "none" },
              wrapper: false,
            },
          ],
          rest: null,
          required: 1,
        },
        "multipart/mixed",
      ),
      ["raw"],
    );
    assert.equal(
      request.text,
      "--oxb-8272ae9709c2192df38947e4\r\n\r\nraw\r\n--oxb-8272ae9709c2192df38947e4--",
    );
  });

  test("sends exactly one boundary, the one its bytes use, whatever boundary the declared or selected type carries", async () => {
    const plan: PositionalMultipartPlan = { prefix: [json], rest: null, required: 1 };
    const declared = await sent(positionalMultipartBody(plan, "multipart/mixed;boundary=abc"), [
      "a",
    ]);
    assert.equal(declared.contentType, "multipart/mixed; boundary=oxb-7a89129190f75b26278822ff");
    assert.ok(declared.text.startsWith("--oxb-7a89129190f75b26278822ff\r\n"), declared.text);

    const selected = await sent(
      discriminatedBody([
        [
          "multipart/mixed; charset=utf-8; boundary=abc",
          positionalMultipartBody(plan, "multipart/mixed;boundary=abc;charset=utf-8"),
        ],
        ["multipart/related", positionalMultipartBody(plan, "multipart/related")],
      ]),
      { contentType: "multipart/mixed; charset=utf-8; boundary=abc", body: ["a"] },
    );
    assert.equal(
      selected.contentType,
      "multipart/mixed; charset=utf-8; boundary=oxb-7a89129190f75b26278822ff",
    );
    assert.ok(selected.text.startsWith("--oxb-7a89129190f75b26278822ff\r\n"), selected.text);

    // The encoder frames the media type a content-discriminated body selects, not the one it was declared with.
    const encoded = await positionalMultipartBody(plan, "multipart/mixed")(
      ["a"],
      "multipart/related; type=x",
    );
    assert.equal(
      encoded.contentType,
      "multipart/related; type=x; boundary=oxb-7a89129190f75b26278822ff",
    );
  });
});
