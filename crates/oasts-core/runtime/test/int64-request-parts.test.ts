// Request parts and sequence items an int64 reaches: each carries the codec its slot was planned with, which the runtime runs on the value just before `JSON.stringify` writes it, so the exact digits go out, while a part sent as text keeps writing a `bigint` as `String` does.

import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { TransformError } from "../result.ts";
import {
  encodeJsonLines,
  encodeJsonSeq,
  encodeMultipartStream,
  encodeSseEvents,
} from "../serialize.ts";
import { encodeInt64 } from "../transform-runtime.ts";
import {
  createTransport,
  execute,
  iterableBody,
  multipartBody,
  multipartStreamBody,
  positionalMultipartBody,
  type ExecutionResult,
  type OperationDescriptor,
  type PositionalPartPlan,
} from "../transport.ts";

const DECODER = new TextDecoder();
const N = 9007199254740993n;
const POINTER = {
  logicalSourceId: "workspace/openapi.yaml",
  jsonPointer: "/components/schemas/Counter/properties/n",
};

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

// What a generated codec does for `{ n: int64 }`: a value that is not a `bigint` at `n` is refused as the transform kernel refuses it.
function encodeCounter(value: unknown): unknown {
  if (!isRecord(value)) {
    throw new TypeError("not a counter");
  }
  const n = value.n;
  if (typeof n !== "bigint") {
    throw new TransformError({
      direction: "request",
      code: "invalid-application-value",
      sourcePointer: POINTER,
      applicationPath: ["n"],
      cause: n,
    });
  }
  return { ...value, n: encodeInt64(n, POINTER, ["n"]) };
}

// What a generated codec does for `anyOf: [int64, { n: int64 }]`.
function encodeChoice(value: unknown): unknown {
  return typeof value === "bigint" ? encodeInt64(value, POINTER, []) : encodeCounter(value);
}

function operation(body: OperationDescriptor["body"]): OperationDescriptor {
  return {
    operationId: "sendCounters",
    method: "POST",
    path: [[{ kind: "literal", text: "/counters" }]],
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

// The request body as sent, with the outer boundary replaced by `frame` and a nested one by `inner`.
async function sent(body: OperationDescriptor["body"], input: unknown): Promise<string> {
  let captured: string | undefined;
  let contentType = "";
  const transport = createTransport({
    fetch: async (request) => {
      contentType = request.headers.get("content-type") ?? "";
      captured = DECODER.decode(await request.arrayBuffer());
      return new Response();
    },
  });
  const result = await execute(transport, operation(body), { body: input });
  assert.ok(captured !== undefined, `nothing was sent: ${String(result.outcome)}`);
  const outer = /; boundary=(.*)$/u.exec(contentType)?.[1];
  let text = outer === undefined ? captured : captured.replaceAll(outer, "frame");
  const inner = /boundary=([^\r\n;]+)\r\n/u.exec(text)?.[1];
  if (inner !== undefined) {
    text = text.replaceAll(inner, "inner");
  }
  return text;
}

// The result of a call whose body the fake fetch reads in full.
async function outcome(
  body: OperationDescriptor["body"],
  input: unknown,
): Promise<ExecutionResult> {
  const transport = createTransport({
    fetch: async (request) => {
      await request.arrayBuffer();
      return new Response();
    },
  });
  return execute(transport, operation(body), { body: input });
}

const JSON_SLOT = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "json",
  contentType: { kind: "fixed", value: "application/json" },
  encode: encodeCounter,
} as const satisfies PositionalPartPlan;

const TEXT_SLOT = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
} as const satisfies PositionalPartPlan;

const FIELD = { required: true, repeated: false, wrapper: false, filename: false } as const;

// One part of a listed field, sent under `contentType`.
function listedPart(contentType: string, text: string): string {
  return `--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: ${contentType}\r\n\r\n${text}\r\n--frame--`;
}

describe("an int64 request part sent as JSON writes its exact digits", () => {
  test("a positional JSON part runs its codec, and a text part beside it writes the bigint's digits", async () => {
    const body = positionalMultipartBody(
      { prefix: [JSON_SLOT, TEXT_SLOT], rest: JSON_SLOT, required: 2 },
      "multipart/mixed",
    );
    assert.equal(
      await sent(body, [{ n: N }, N, { n: 1n }]),
      '--frame\r\nContent-Type: application/json\r\n\r\n{"n":9007199254740993}\r\n--frame\r\nContent-Type: text/plain\r\n\r\n9007199254740993\r\n--frame\r\nContent-Type: application/json\r\n\r\n{"n":1}\r\n--frame--',
    );
  });

  test("a streamed JSON part runs its codec", async () => {
    const body = multipartStreamBody("multipart/mixed", JSON_SLOT, encodeMultipartStream);
    assert.equal(
      await sent(body, [{ n: N }]),
      '--frame\r\nContent-Type: application/json\r\n\r\n{"n":9007199254740993}\r\n--frame--',
    );
  });

  test("a part by value runs its codec only when its value is sent as JSON", async () => {
    const body = multipartBody([
      {
        name: "v",
        ...FIELD,
        payload: "text",
        contentType: { kind: "by-value", text: "text/plain", json: "application/json" },
        encode: encodeChoice,
      },
    ]);
    assert.equal(
      await sent(body, { v: N }),
      '--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: text/plain\r\n\r\n9007199254740993\r\n--frame--',
    );
    assert.equal(
      await sent(body, { v: { n: N } }),
      '--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: application/json\r\n\r\n{"n":9007199254740993}\r\n--frame--',
    );
  });

  test("a part listing JSON beside text runs its codec only under the JSON media the caller selects", async () => {
    const body = multipartBody([
      {
        name: "v",
        ...FIELD,
        wrapper: true,
        payload: "json",
        contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
        payloads: ["json", "text"],
        encode: encodeChoice,
      },
    ]);
    assert.equal(
      await sent(body, { v: { body: N, contentType: "text/plain" } }),
      listedPart("text/plain", "9007199254740993"),
    );
    assert.equal(
      await sent(body, { v: { body: N, contentType: "application/json" } }),
      listedPart("application/json", "9007199254740993"),
    );
    assert.equal(
      await sent(body, { v: { body: { n: N }, contentType: "application/json" } }),
      listedPart("application/json", '{"n":9007199254740993}'),
    );
  });

  test("a nested JSON field and a nested positional JSON slot run their codecs", async () => {
    const body = multipartBody([
      {
        name: "named",
        ...FIELD,
        payload: "multipart",
        contentType: { kind: "fixed", value: "multipart/form-data" },
        nested: [
          {
            name: "a",
            ...FIELD,
            payload: "json",
            contentType: { kind: "fixed", value: "application/json" },
            encode: encodeCounter,
          },
          {
            name: "t",
            ...FIELD,
            payload: "text",
            contentType: { kind: "fixed", value: "text/plain" },
          },
        ],
      },
    ]);
    assert.equal(
      await sent(body, { named: { a: { n: N }, t: N } }),
      '--frame\r\nContent-Disposition: form-data; name="named"\r\nContent-Type: multipart/form-data; boundary=inner\r\n\r\n--inner\r\nContent-Disposition: form-data; name="a"\r\nContent-Type: application/json\r\n\r\n{"n":9007199254740993}\r\n--inner\r\nContent-Disposition: form-data; name="t"\r\nContent-Type: text/plain\r\n\r\n9007199254740993\r\n--inner--\r\n--frame--',
    );
    const positional = multipartBody([
      {
        name: "pos",
        ...FIELD,
        payload: "multipart",
        contentType: { kind: "fixed", value: "multipart/mixed" },
        nested: { prefix: [JSON_SLOT], rest: null, required: 1 },
      },
    ]);
    assert.equal(
      await sent(positional, { pos: [{ n: N }] }),
      '--frame\r\nContent-Disposition: form-data; name="pos"\r\nContent-Type: multipart/mixed; boundary=inner\r\n\r\n--inner\r\nContent-Type: application/json\r\n\r\n{"n":9007199254740993}\r\n--inner--\r\n--frame--',
    );
  });
});

describe("an int64 sequence item writes its exact digits", () => {
  test("a JSON Lines item", async () => {
    assert.equal(
      await sent(iterableBody("application/jsonl", encodeJsonLines, encodeCounter), [{ n: N }]),
      '{"n":9007199254740993}\n',
    );
  });

  test("a JSON text sequence item", async () => {
    assert.equal(
      await sent(iterableBody("application/json-seq", encodeJsonSeq, encodeCounter), [{ n: N }]),
      '\u001e{"n":9007199254740993}\n',
    );
  });

  test("an SSE JSON event's data, and nothing else of the event", async () => {
    assert.equal(
      await sent(iterableBody("text/event-stream", encodeSseEvents, encodeCounter), [
        { data: { n: N }, id: "7" },
      ]),
      'id: 7\ndata: {"n":9007199254740993}\n\n',
    );
  });
});

describe("a value a part or item codec refuses", () => {
  test("fails a buffered body as request-transform, with the codec's error", async () => {
    const result = await outcome(
      positionalMultipartBody({ prefix: [JSON_SLOT], rest: null, required: 1 }, "multipart/mixed"),
      [{ n: 1 }],
    );
    assert.equal(result.outcome, "request-transform");
    assert.ok("error" in result && result.error instanceof TransformError);
    assert.deepEqual(result.error.applicationPath, ["n"]);
    assert.equal(result.error.cause, 1);
  });

  test("leaves any other failure of a buffered body request-encode", async () => {
    const result = await outcome(
      positionalMultipartBody({ prefix: [JSON_SLOT], rest: null, required: 1 }, "multipart/mixed"),
      [[N]],
    );
    assert.equal(result.outcome, "request-encode");
    assert.ok("message" in result);
    assert.equal(result.message, "not a counter");
  });

  test("errors a streamed body, which surfaces as network", async () => {
    for (const body of [
      iterableBody("application/jsonl", encodeJsonLines, encodeCounter),
      multipartStreamBody("multipart/mixed", JSON_SLOT, encodeMultipartStream),
    ]) {
      const result = await outcome(body, [{ n: 1 }]);
      assert.equal(result.outcome, "network");
    }
  });
});
