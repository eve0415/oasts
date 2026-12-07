import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { encodeJsonLines, encodeMultipartStream } from "../serialize.ts";
import {
  binaryBody,
  createTransport,
  discriminatedBody,
  execute,
  iterableBody,
  jsonBody,
  multipartBody,
  multipartStreamBody,
  optionalBody,
  positionalMultipartBody,
  streamBody,
  textBody,
  urlencodedBody,
  type BodyEncoder,
  type ExecutionResult,
  type OperationDescriptor,
  type PositionalPartPlan,
} from "../transport.ts";

const JSON_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "json",
  contentType: { kind: "fixed", value: "application/json" },
} as const satisfies PositionalPartPlan;

const TEXT_FIELD = {
  name: "f",
  required: true,
  repeated: false,
  wrapper: false,
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
  filename: false,
} as const;

type Kind = {
  readonly name: string;
  readonly encoder: BodyEncoder;
  // A value the encoder accepts, and the Content-Type it sends with it.
  readonly value: () => unknown;
  readonly contentType: RegExp;
};

const KINDS: readonly Kind[] = [
  {
    name: "JSON",
    encoder: jsonBody("application/json"),
    value: () => ({ a: 1 }),
    contentType: /^application\/json$/u,
  },
  {
    name: "text",
    encoder: textBody("text/plain"),
    value: () => "hi",
    contentType: /^text\/plain$/u,
  },
  {
    name: "binary",
    encoder: binaryBody("application/octet-stream"),
    value: () => new Uint8Array([1, 2]),
    contentType: /^application\/octet-stream$/u,
  },
  {
    name: "urlencoded",
    encoder: urlencodedBody("application/x-www-form-urlencoded", [
      { name: "a", required: true, style: "form", explode: true, allowReserved: false },
    ]),
    value: () => ({ a: "1" }),
    contentType: /^application\/x-www-form-urlencoded$/u,
  },
  {
    name: "multipart form-data",
    encoder: multipartBody([TEXT_FIELD]),
    value: () => ({ f: "v" }),
    contentType: /^multipart\/form-data; boundary=\S+$/u,
  },
  {
    name: "positional multipart",
    encoder: positionalMultipartBody(
      { prefix: [JSON_PART], rest: null, required: 1 },
      "multipart/mixed",
    ),
    value: () => [1],
    contentType: /^multipart\/mixed; boundary=\S+$/u,
  },
  {
    name: "content-discriminated",
    encoder: discriminatedBody([["application/json", jsonBody("application/json")]]),
    value: () => ({ contentType: "application/json", body: { a: 1 } }),
    contentType: /^application\/json$/u,
  },
  {
    name: "raw stream",
    encoder: streamBody("application/octet-stream"),
    value: () => new Blob(["x"]).stream(),
    contentType: /^application\/octet-stream$/u,
  },
  {
    name: "sequence",
    encoder: iterableBody("application/jsonl", encodeJsonLines),
    value: () => [1, 2],
    contentType: /^application\/jsonl$/u,
  },
  {
    name: "multipart sequence",
    encoder: multipartStreamBody("multipart/mixed", JSON_PART, encodeMultipartStream),
    value: () => [1],
    contentType: /^multipart\/mixed; boundary=\S+$/u,
  },
];

function operation(body: BodyEncoder): OperationDescriptor {
  return {
    operationId: "send",
    method: "POST",
    path: [[{ kind: "literal", text: "/resource" }]],
    params: [],
    body,
    accept: null,
    credentialHeaders: [],
    security: null,
    responses: [],
    baseUrl: { kind: "literal", value: "https://descriptor.example/api" },
    fetchDefaults: {},
  };
}

type Sent = { readonly requests: Request[]; readonly result: ExecutionResult };

async function send(body: BodyEncoder, input: Readonly<Record<string, unknown>>): Promise<Sent> {
  const requests: Request[] = [];
  const result = await execute(
    createTransport({
      fetch: async (request) => {
        requests.push(request);
        return new Response(null, { status: 204 });
      },
    }),
    operation(body),
    input,
  );
  return { requests, result };
}

describe("an omitted optional request body", () => {
  for (const kind of KINDS) {
    test(`${kind.name} sends no content and no Content-Type`, async () => {
      for (const input of [{}, { body: undefined }]) {
        const { requests, result } = await send(optionalBody(kind.encoder), input);
        assert.equal(requests.length, 1);
        assert.equal(requests[0]?.method, "POST");
        assert.equal(requests[0]?.body, null);
        assert.equal(requests[0]?.headers.has("content-type"), false);
        assert.notEqual(result.outcome, "request-encode");
      }
    });

    test(`${kind.name} sends a present value under its Content-Type`, async () => {
      const { requests } = await send(optionalBody(kind.encoder), { body: kind.value() });
      assert.equal(requests.length, 1);
      assert.match(requests[0]?.headers.get("content-type") ?? "", kind.contentType);
      assert.notEqual(requests[0]?.body, null);
    });
  }

  test("a JSON body sends null, 0, false and the empty string as values", async () => {
    const sent: (string | null)[] = [];
    for (const value of [null, 0, false, ""]) {
      const { requests } = await send(optionalBody(jsonBody("application/json")), { body: value });
      sent.push((await requests[0]?.text()) ?? null);
    }
    assert.deepEqual(sent, ["null", "0", "false", '""']);
  });

  test("a text body leaves the empty string as a value and refuses null", async () => {
    const { requests } = await send(optionalBody(textBody("text/plain")), { body: "" });
    assert.equal(requests[0]?.headers.get("content-type"), "text/plain");
    assert.equal(await requests[0]?.text(), "");

    const refused = await send(optionalBody(textBody("text/plain")), { body: null });
    assert.deepEqual(refused.requests, []);
    assert.equal(refused.result.outcome, "request-encode");
  });

  test("hands the selected media type through to the encoder", async () => {
    const serialized = await optionalBody(multipartBody([TEXT_FIELD]))(
      { f: "v" },
      "multipart/mixed",
    );
    assert.match(serialized.contentType ?? "", /^multipart\/mixed; boundary=\S+$/u);
  });
});

describe("a required request body left undefined", () => {
  for (const kind of KINDS) {
    test(`${kind.name} fails request-encode and sends nothing`, async () => {
      const { requests, result } = await send(kind.encoder, {});
      assert.deepEqual(requests, []);
      assert.equal(result.outcome, "request-encode");
      assert.ok(!result.ok && "message" in result);
      assert.equal(result.message, "required request body is missing");
    });
  }

  test("the body of a content-discriminated arm is required too", async () => {
    const { requests, result } = await send(
      discriminatedBody([["application/json", jsonBody("application/json")]]),
      { body: { contentType: "application/json" } },
    );
    assert.deepEqual(requests, []);
    assert.ok(!result.ok && "message" in result);
    assert.equal(result.message, "required request body is missing");
  });
});
