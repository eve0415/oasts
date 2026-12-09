import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { requestFailure } from "./result-narrowing.ts";
import { MULTIPART_BOUNDARY_VECTORS } from "./vectors-multipart-boundary.ts";
import {
  createTransport,
  discriminatedBody,
  execute,
  multipartBody,
  positionalMultipartBody,
  positionalPartValues,
  selectsUploadMedia,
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

// OAS 3.2 §4.15.4.7: the root HTML part, then resources of a selected media, each with a required Content-Location, whose stylesheets and scripts are text and whose images are bytes.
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
    payloads: ["text", "text", "binary"],
    contentType: { kind: "selected", admitted: ["text/css", "text/javascript", "image/*"] },
    wrapper: true,
    headers: contentLocation,
  },
  required: 1,
};

function location(path: string): { readonly "Content-Location": string } {
  return { "Content-Location": `https://example.test/${path}` };
}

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

  test("sends each part of a list mixing text and bytes with the payload of the media its caller names", async () => {
    const body = positionalMultipartBody(orderedWithHeader, 'multipart/related;type="text/html"');
    const request = await sent(body, [
      { body: "<html/>", headers: location("index.html") },
      { body: "p{}", contentType: "text/css", headers: location("site.css") },
      {
        body: new Blob([Uint8Array.of(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)]),
        contentType: "image/png",
        headers: location("logo.png"),
      },
    ]);
    const media = 'multipart/related; type="text/html"; boundary=';
    const contentType = String(request.contentType);
    assert.ok(contentType.startsWith(media), contentType);
    const boundary = contentType.slice(media.length);
    assert.deepEqual(
      request.bytes,
      Uint8Array.from([
        ...new TextEncoder().encode(
          `--${boundary}\r\nContent-Type: text/html\r\nContent-Location: https://example.test/index.html\r\n\r\n<html/>\r\n` +
            `--${boundary}\r\nContent-Type: text/css\r\nContent-Location: https://example.test/site.css\r\n\r\np{}\r\n` +
            `--${boundary}\r\nContent-Type: image/png\r\nContent-Location: https://example.test/logo.png\r\n\r\n`,
        ),
        0x89,
        0x50,
        0x4e,
        0x47,
        0x0d,
        0x0a,
        0x1a,
        0x0a,
        ...new TextEncoder().encode(`\r\n--${boundary}--`),
      ]),
    );
    // A string named as an image and bytes named as a stylesheet are each refused, before anything is sent.
    assert.equal(
      await encodeFailure(body, [
        { body: "<html/>", headers: location("index.html") },
        { body: "not bytes", contentType: "image/png", headers: location("logo.png") },
      ]),
      "binary multipart fields require Uint8Array, Blob, or File",
    );
    assert.equal(
      await encodeFailure(body, [
        { body: "<html/>", headers: location("index.html") },
        { body: new Blob(["p{}"]), contentType: "text/css", headers: location("site.css") },
      ]),
      "text multipart fields require a string, number, boolean or bigint",
    );
  });

  test("refuses an upload under the JSON media of a part mixing JSON and bytes, and sends it under the byte media", async () => {
    const plan: PositionalMultipartPlan = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "json",
          payloads: ["json", "binary"],
          contentType: { kind: "selected", admitted: ["application/json", "image/png"] },
          wrapper: true,
        },
      ],
      rest: null,
      required: 1,
    };
    const body = positionalMultipartBody(plan, "multipart/mixed");
    // JSON would write a Blob as `{}` and bytes as an object of their indices.
    for (const upload of [
      new Blob(["png"]),
      new File(["png"], "logo.png"),
      Uint8Array.of(0x89, 0x50),
    ]) {
      assert.equal(
        await encodeFailure(body, [{ body: upload, contentType: "application/json" }]),
        "positional multipart part 0 takes an upload only under a byte media type, not under its JSON media type",
      );
    }
    const value = await sent(body, [{ body: { pages: 2 }, contentType: "application/json" }]);
    const valueBoundary = String(value.contentType).slice("multipart/mixed; boundary=".length);
    assert.equal(
      value.text,
      `--${valueBoundary}\r\nContent-Type: application/json\r\n\r\n{"pages":2}\r\n--${valueBoundary}--`,
    );
    const upload = await sent(body, [{ body: new Blob(["png"]), contentType: "image/png" }]);
    const uploadBoundary = String(upload.contentType).slice("multipart/mixed; boundary=".length);
    assert.equal(
      upload.text,
      `--${uploadBoundary}\r\nContent-Type: image/png\r\n\r\npng\r\n--${uploadBoundary}--`,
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

  test("refuses a body with no part to send, which RFC 2046 §5.1.1 does not frame", async () => {
    const optional = positionalMultipartBody(
      { prefix: [text], rest: text, required: 0 },
      "multipart/mixed",
    );
    const message =
      "positional multipart body has no parts to send, and a multipart body needs at least one";

    assert.equal(await encodeFailure(optional, []), message);
    assert.equal(await encodeFailure(optional, [undefined, undefined]), message);
    assert.equal(
      (await sent(optional, ["a"])).text,
      "--oxb-3b196fd4907bedf51c3090e9\r\nContent-Type: text/plain\r\n\r\na\r\n--oxb-3b196fd4907bedf51c3090e9--",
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
    const part: Exclude<PositionalPartPlan, { readonly payload: "multipart" }> = {
      naming: { kind: "unnamed" },
      payload: "text",
      payloads: ["text", "json"],
      contentType: { kind: "selected", admitted: ["text/plain", "application/json"] },
      wrapper: true,
    };
    const plan: PositionalMultipartPlan = { prefix: [part], rest: null, required: 1 };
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
        { prefix: [{ ...part, payloads: undefined }], rest: null, required: 1 },
        "multipart/mixed",
      ),
      [{ body: "s", contentType: "application/json" }],
    );
    assert.ok(single.text.includes("Content-Type: application/json\r\n\r\ns\r\n"), single.text);
    assert.equal(
      await encodeFailure(
        positionalMultipartBody(
          { prefix: [{ ...part, payloads: ["text"] }], rest: null, required: 1 },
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

// Array-modelled `multipart/form-data` (OAS 3.2 §4.14.5.3): a JSON metadata part, an image upload, then parts the caller names.
const formByPosition: PositionalMultipartPlan = {
  prefix: [
    {
      naming: { kind: "named", name: "meta" },
      payload: "json",
      contentType: { kind: "fixed", value: "application/json" },
      wrapper: false,
    },
    {
      naming: { kind: "named", name: "file" },
      payload: "binary",
      contentType: { kind: "fixed", value: "image/png" },
      wrapper: false,
      filename: true,
    },
  ],
  rest: { ...text, naming: { kind: "caller" } },
  required: 2,
};

describe("array-modelled multipart/form-data request body", () => {
  test("names each part after its item's one member, escaping a caller's quote and backslash", async () => {
    const request = await sent(positionalMultipartBody(formByPosition, "multipart/form-data"), [
      { meta: { title: "T" } },
      { file: new File([Uint8Array.of(0x89, 0x50)], "a.png", { type: "image/png" }) },
      { 'say "hi"\\': "x" },
    ]);

    assert.equal(request.contentType, "multipart/form-data; boundary=oxb-9f1972bae71346f41f5dbb7f");
    assert.deepEqual(
      request.bytes,
      Uint8Array.from([
        ...new TextEncoder().encode(
          '--oxb-9f1972bae71346f41f5dbb7f\r\nContent-Disposition: form-data; name="meta"\r\nContent-Type: application/json\r\n\r\n{"title":"T"}\r\n' +
            '--oxb-9f1972bae71346f41f5dbb7f\r\nContent-Disposition: form-data; name="file"; filename="a.png"\r\nContent-Type: image/png\r\n\r\n',
        ),
        0x89,
        0x50,
        ...new TextEncoder().encode(
          '\r\n--oxb-9f1972bae71346f41f5dbb7f\r\nContent-Disposition: form-data; name="say \\"hi\\"\\\\"\r\nContent-Type: text/plain\r\n\r\nx\r\n' +
            "--oxb-9f1972bae71346f41f5dbb7f--",
        ),
      ]),
    );
  });

  test("takes a caller's part name from an own data member, __proto__ included", async () => {
    const callerOnly: PositionalMultipartPlan = {
      prefix: [],
      rest: formByPosition.rest,
      required: 0,
    };
    const request = await sent(
      positionalMultipartBody(callerOnly, "multipart/form-data"),
      JSON.parse('[{"__proto__":"v"}]'),
    );

    assert.equal(
      request.text,
      '--oxb-748cddcf29a285378d5ed89a\r\nContent-Disposition: form-data; name="__proto__"\r\nContent-Type: text/plain\r\n\r\nv\r\n--oxb-748cddcf29a285378d5ed89a--',
    );
  });

  test("sends a wrapper's filename and selected media, and blob for bytes that carry no name", async () => {
    const wrapped: PositionalMultipartPlan = {
      prefix: [
        {
          naming: { kind: "named", name: "photo" },
          payload: "binary",
          payloads: ["binary", "binary"],
          contentType: { kind: "selected", admitted: ["image/png", "image/jpeg"] },
          wrapper: true,
          filename: true,
        },
      ],
      rest: { ...text, naming: { kind: "named", name: "note" } },
      required: 1,
    };
    const body = positionalMultipartBody(wrapped, "multipart/form-data");

    const named = await sent(body, [
      { photo: { body: Uint8Array.of(1, 2), contentType: "image/jpeg", filename: "p.jpg" } },
      { note: "n" },
    ]);
    assert.equal(
      named.text,
      '--oxb-e419b368f161c3e0637337d9\r\nContent-Disposition: form-data; name="photo"; filename="p.jpg"\r\nContent-Type: image/jpeg\r\n\r\n\u0001\u0002\r\n' +
        '--oxb-e419b368f161c3e0637337d9\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\nn\r\n--oxb-e419b368f161c3e0637337d9--',
    );
    const unnamed = await sent(body, [
      { photo: { body: Uint8Array.of(1, 2), contentType: "image/jpeg" } },
      { note: "n" },
    ]);
    assert.equal(
      unnamed.text,
      '--oxb-e419b368f161c3e0637337d9\r\nContent-Disposition: form-data; name="photo"; filename="blob"\r\nContent-Type: image/jpeg\r\n\r\n\u0001\u0002\r\n' +
        '--oxb-e419b368f161c3e0637337d9\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\nn\r\n--oxb-e419b368f161c3e0637337d9--',
    );
    const blobbed = await sent(body, [
      { photo: { body: new Blob(["ab"]), contentType: "image/jpeg" } },
      { note: "n" },
    ]);
    assert.match(blobbed.text, /name="photo"; filename="blob"\r\n/u);
    const file = await sent(body, [
      { photo: { body: new File(["ab"], "p.jpg"), contentType: "image/jpeg" } },
      { note: "n" },
    ]);
    assert.match(file.text, /name="photo"; filename="p\.jpg"\r\n/u);
    assert.equal(
      await encodeFailure(body, [
        { photo: { body: Uint8Array.of(1), contentType: "image/png", filename: 7 } },
      ]),
      "positional multipart part 0 filename must be a string",
    );
  });

  test("refuses an item that is not an object with exactly one own enumerable member of the declared name", async () => {
    const body = positionalMultipartBody(formByPosition, "multipart/form-data");
    const file = { file: Uint8Array.of(1) };
    const hidden = Object.defineProperty({ other: 1 }, "meta", { value: 1, enumerable: false });

    assert.equal(
      await encodeFailure(body, ["meta", file]),
      "positional multipart part 0 must be an object with one member, which names the part",
    );
    assert.equal(
      await encodeFailure(body, [[{ title: "T" }], file]),
      "positional multipart part 0 must be an object with one member, which names the part",
    );
    assert.equal(
      await encodeFailure(body, [{}, file]),
      "positional multipart part 0 must have exactly one member, which names the part; it has 0",
    );
    // An inherited member is not the item's own.
    assert.equal(
      await encodeFailure(body, [Object.create({ meta: 1 }), file]),
      "positional multipart part 0 must have exactly one member, which names the part; it has 0",
    );
    assert.equal(
      await encodeFailure(body, [{ meta: 1, other: 2 }, file]),
      "positional multipart part 0 must have exactly one member, which names the part; it has 2",
    );
    // A non-enumerable member is not counted, so the one enumerable member must be the declared one.
    assert.equal(
      await encodeFailure(body, [hidden, file]),
      'positional multipart part 0 must be named "meta", not "other"',
    );
    assert.equal(
      await encodeFailure(body, [{ [Symbol("meta")]: 1 }, file]),
      "positional multipart part 0 is keyed by a symbol, which cannot name a part",
    );
    assert.equal(
      await encodeFailure(body, [{ meta: {} }, { file: undefined }]),
      "positional multipart part 1 has no body",
    );
  });

  test("refuses a caller's part name holding any control character, C1 controls included", async () => {
    const body = positionalMultipartBody(formByPosition, "multipart/form-data");
    for (const name of [
      "a\r\nb",
      "a\nb",
      "a\rb",
      "\u0000",
      "\u0008",
      "\u001f",
      "\u007f",
      "\u0085",
      "\u009f",
    ]) {
      assert.equal(
        await encodeFailure(body, [{ meta: {} }, { file: Uint8Array.of(1) }, { [name]: "x" }]),
        "positional multipart part 2 has a name that contains a control character",
      );
    }
  });
});

describe("a part carrying a multipart body oasts does not frame", () => {
  const framed = "--Ab\r\nContent-Type: text/plain\r\n\r\nhi\r\n--Ab--";
  const plan = {
    prefix: [
      {
        naming: { kind: "unnamed" },
        payload: "binary",
        contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] },
        payloads: ["binary"],
        wrapper: true,
      },
      {
        naming: { kind: "unnamed" },
        payload: "text",
        // The range arm takes text, so a byte body selected under it would be refused.
        contentType: {
          kind: "selected",
          admitted: ["text/plain", "multipart/mixed", "multipart/*"],
          callerBoundary: [false, true, false],
        },
        payloads: ["text", "binary", "text"],
        wrapper: true,
      },
    ],
    rest: null,
    required: 1,
  } as const satisfies PositionalMultipartPlan;
  const body = positionalMultipartBody(plan, "multipart/mixed");

  test("sends the caller's bytes under the Content-Type it names, boundary included", async () => {
    const request = await sent(body, [
      { body: new Blob([framed]), contentType: "multipart/Mixed; boundary=Ab" },
      { body: new Blob([framed]), contentType: 'multipart/mixed; boundary="Ab"' },
    ]);
    const media = "multipart/mixed; boundary=";
    const contentType = String(request.contentType);
    assert.ok(contentType.startsWith(media), contentType);
    const boundary = contentType.slice(media.length);
    assert.equal(
      request.text,
      `--${boundary}\r\nContent-Type: multipart/mixed; boundary=Ab\r\n\r\n${framed}\r\n` +
        `--${boundary}\r\nContent-Type: multipart/mixed; boundary=Ab\r\n\r\n${framed}\r\n` +
        `--${boundary}--`,
    );
  });

  test("refuses a Content-Type that names no boundary, an empty one, one RFC 2046 does not allow, or a parameter the media type does not declare", async () => {
    for (const [contentType, message] of [
      [
        "multipart/mixed",
        "contentType must name a valid boundary of the multipart body it carries",
      ],
      [
        'multipart/mixed; boundary=""',
        "contentType must name a valid boundary of the multipart body it carries",
      ],
      [
        'multipart/mixed; boundary="A@b"',
        "contentType must name a valid boundary of the multipart body it carries",
      ],
      [
        'multipart/mixed; boundary="Ab "',
        "contentType must name a valid boundary of the multipart body it carries",
      ],
      [
        'multipart/mixed; boundary="A\r\nb"',
        "contentType must be a well-formed concrete media type",
      ],
      [
        "multipart/mixed; boundary=Ab; charset=utf-8",
        "contentType does not match an admitted media type",
      ],
    ] as const) {
      assert.equal(
        await encodeFailure(body, [{ body: new Blob([framed]), contentType }]),
        message,
        contentType,
      );
    }
    // A list keeps the rule for its multipart arm alone.
    assert.equal(
      await encodeFailure(body, [
        { body: new Blob([framed]), contentType: "multipart/mixed; boundary=Ab" },
        { body: new Blob([framed]), contentType: "multipart/mixed" },
      ]),
      "contentType must name a valid boundary of the multipart body it carries",
    );
  });

  test("takes the caller's boundary for a part by name", async () => {
    const byName = multipartBody([
      {
        name: "archive",
        required: true,
        repeated: false,
        wrapper: true,
        payload: "binary",
        contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] },
        payloads: ["binary"],
        filename: false,
      },
    ]);
    const request = await sent(byName, {
      archive: { body: new Blob([framed]), contentType: "multipart/mixed; boundary=Ab" },
    });
    const media = "multipart/form-data; boundary=";
    const contentType = String(request.contentType);
    assert.ok(contentType.startsWith(media), contentType);
    const boundary = contentType.slice(media.length);
    assert.equal(
      request.text,
      `--${boundary}\r\nContent-Disposition: form-data; name="archive"\r\nContent-Type: multipart/mixed; boundary=Ab\r\n\r\n${framed}\r\n--${boundary}--`,
    );
    assert.equal(
      await encodeFailure(byName, {
        archive: { body: new Blob([framed]), contentType: "multipart/mixed" },
      }),
      "contentType must name a valid boundary of the multipart body it carries",
    );
  });
});

/** A plan of one positional part admitting `admitted`, each under `payload`. */
const rangedPlan = (admitted: readonly string[], payload: "text" | "binary") =>
  ({
    prefix: [
      {
        naming: { kind: "unnamed" },
        payload,
        contentType: { kind: "selected", admitted },
        payloads: admitted.map(() => payload),
        wrapper: true,
      },
    ],
    rest: null,
    required: 1,
  }) as const satisfies PositionalMultipartPlan;

describe("a multipart part sent under a range", () => {
  const framed = "--in--";

  test("names a boundary RFC 2046 allows under `multipart/*` and `*/*`, against the shared boundary vectors", async () => {
    for (const [plan, body] of [
      [rangedPlan(["text/plain", "multipart/*"], "text"), framed],
      [rangedPlan(["*/*"], "binary"), new Blob([framed])],
    ] as const) {
      const encoded = positionalMultipartBody(plan, "multipart/mixed");
      const admitted = plan.prefix[0].contentType.admitted.join(", ");
      for (const vector of MULTIPART_BOUNDARY_VECTORS) {
        // Quoted, so the media-type parser reads every vector's boundary, an inner space included; a value it still cannot read is refused before the boundary rule sees it.
        const quoted = vector.boundary.replaceAll(/["\\]/gu, "\\$&");
        const contentType = `multipart/related; boundary="${quoted}"`;
        if (vector.valid) {
          const request = await sent(encoded, [{ body, contentType }]);
          assert.match(
            request.text,
            /\r\nContent-Type: multipart\/related; boundary=/u,
            `${admitted}: ${vector.description}`,
          );
          continue;
        }
        assert.ok(
          [
            "contentType must name a valid boundary of the multipart body it carries",
            "contentType must be a well-formed concrete media type",
          ].includes(await encodeFailure(encoded, [{ body, contentType }])),
          `${admitted}: ${vector.description}`,
        );
      }
      assert.equal(
        await encodeFailure(encoded, [{ body, contentType: "multipart/related" }]),
        "contentType must name a valid boundary of the multipart body it carries",
        admitted,
      );
    }
  });

  test("still sends a type that is not multipart, and a concrete multipart media the part does not mark, as the caller names them", async () => {
    const anyType = positionalMultipartBody(rangedPlan(["*/*"], "binary"), "multipart/mixed");
    const request = await sent(anyType, [
      { body: new Blob([framed]), contentType: "application/octet-stream" },
    ]);
    assert.match(request.text, /\r\nContent-Type: application\/octet-stream\r\n\r\n--in--\r\n/u);
    // Before OpenAPI 3.2 a part that is not an upload keeps its declared multipart media type unmarked; the exact match wins over the range and takes no boundary.
    const unmarked = positionalMultipartBody(
      rangedPlan(["multipart/mixed", "multipart/*"], "text"),
      "multipart/mixed",
    );
    const bare = await sent(unmarked, [{ body: framed, contentType: "multipart/mixed" }]);
    assert.match(bare.text, /\r\nContent-Type: multipart\/mixed\r\n\r\n--in--\r\n/u);
    const fixed = multipartBody([
      {
        name: "archive",
        required: true,
        repeated: false,
        wrapper: false,
        payload: "text",
        contentType: { kind: "fixed", value: "multipart/mixed" },
        filename: false,
      },
    ]);
    const named = await sent(fixed, { archive: framed });
    assert.match(named.text, /\r\nContent-Type: multipart\/mixed\r\n\r\n--in--\r\n/u);
  });

  test("names the boundary for a part by name too", async () => {
    const byName = multipartBody([
      {
        name: "archive",
        required: true,
        repeated: false,
        wrapper: true,
        payload: "text",
        contentType: { kind: "selected", admitted: ["multipart/*"] },
        payloads: ["text"],
        filename: false,
      },
    ]);
    const request = await sent(byName, {
      archive: { body: framed, contentType: "multipart/related; boundary=in" },
    });
    assert.match(
      request.text,
      /\r\nContent-Type: multipart\/related; boundary=in\r\n\r\n--in--\r\n/u,
    );
    assert.equal(
      await encodeFailure(byName, {
        archive: { body: framed, contentType: "multipart/related" },
      }),
      "contentType must name a valid boundary of the multipart body it carries",
    );
  });
});

describe("selectsUploadMedia", () => {
  const admitted = ["text/css", "image/png", "image/*", "application/json"];
  const payloads = ["text", "binary", "binary", "json"] as const;

  // Matched as the encoder matches a caller's selection: its own type first, case-insensitively and without parameters it does not declare, then a range of its type.
  for (const [selected, expected] of [
    ["image/png", true],
    ["IMAGE/PNG", true],
    ["image/jpeg", true],
    ["text/css", false],
    ["application/json", false],
    ["text/javascript", false],
    ["image/*", false],
    ["not a media type", false],
    [undefined, false],
  ] as const) {
    test(`${String(selected)} ${expected ? "selects" : "does not select"} a byte media`, () => {
      assert.equal(selectsUploadMedia(selected, admitted, payloads), expected);
    });
  }

  test("matches a multipart arm whose caller names the boundary whatever boundary it names, and leaves the refusal of none to the encoder", () => {
    const multipart = ["text/plain", "multipart/mixed"];
    const kinds = ["text", "binary"] as const;
    assert.equal(
      selectsUploadMedia("multipart/mixed; boundary=Ab", multipart, kinds, [false, true]),
      true,
    );
    assert.equal(selectsUploadMedia("multipart/mixed", multipart, kinds, [false, true]), true);
    assert.equal(selectsUploadMedia("multipart/mixed; boundary=Ab", multipart, kinds), false);
  });
});

describe("positionalPartValues", () => {
  const blob = new Blob(["png"]);
  // A wrapped unnamed slot, a named slot, a named slot whose value is wrapped, then caller-named rest slots: the values are what each part carries, read through a non-object as `undefined`.
  const prefix = [
    { wrapped: true },
    { key: "meta", wrapped: false },
    { key: "file", wrapped: true },
  ] as const;
  const rest = { caller: true, wrapped: false } as const;

  test("reads each element's part value and leaves out the trailing holes the encoder does not send", () => {
    const meta = { author: "Ada" };
    assert.deepEqual(
      positionalPartValues(
        [
          { body: "a", contentType: "text/plain" },
          { meta },
          { file: { body: blob, contentType: "image/png" } },
          { note: "first" },
          { other: "second" },
          undefined,
          undefined,
        ],
        prefix,
        rest,
      ),
      ["a", meta, blob, "first", "second"],
    );
  });

  test("keeps a hole before a present element, and reads a malformed element as undefined", () => {
    assert.deepEqual(
      positionalPartValues(
        [undefined, "not an object", { file: "no wrapper" }, { a: 1, b: 2 }, null, { c: 3 }],
        prefix,
        rest,
      ),
      [undefined, undefined, undefined, undefined, undefined, 3],
    );
  });

  test("reads an element past a closed prefix as itself", () => {
    assert.deepEqual(positionalPartValues(["a", "b"], [{ wrapped: false }], null), ["a", "b"]);
    assert.deepEqual(positionalPartValues([undefined], [{ wrapped: false }], null), []);
  });
});
