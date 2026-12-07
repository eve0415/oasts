import assert from "node:assert/strict";
import { test } from "node:test";

import { TransformError } from "../result.ts";
import type { OperationDescriptor, ResponseMediaDecoder } from "../transport.ts";

type JsonReviver = (
  key: string,
  value: unknown,
  context?: { readonly source?: unknown },
) => unknown;

const POINTER = {
  logicalSourceId: "workspace/openapi.yaml",
  jsonPointer: "/components/schemas/Counter/properties/n",
};

function operation(media: string, decoder: ResponseMediaDecoder): OperationDescriptor {
  return {
    operationId: "getCounter",
    method: "GET",
    path: [[{ kind: "literal", text: "/counter" }]],
    params: [],
    body: null,
    accept: null,
    credentialHeaders: [],
    security: null,
    responses: [
      {
        match: "200",
        kind: "exact",
        status: 200,
        bodyless: false,
        media: [[media, decoder]],
        hasContentTypeDiscriminant: false,
      },
    ],
    baseUrl: { kind: "literal", value: "https://example.test" },
    fetchDefaults: {},
  };
}

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    Symbol.asyncIterator in value &&
    typeof value[Symbol.asyncIterator] === "function"
  );
}

// A generated revive of `{ n: int64 }` faults natively on a body of the wrong shape, which `guarded` turns into a transform failure.
function reviveCounter(value: unknown): unknown {
  if (!isRecord(value) || typeof value.n !== "number") {
    throw new TransformError({
      direction: "response",
      code: "invalid-wire-value",
      sourcePointer: POINTER,
      applicationPath: [],
      cause: value,
    });
  }
  return value;
}

test("marked int64 JSON degrades independently when parse context is unavailable", async () => {
  const saved = Object.getOwnPropertyDescriptor(JSON, "parse");
  const nativeParse = JSON.parse;
  Object.defineProperty(JSON, "parse", {
    configurable: true,
    value: (text: string, reviver?: JsonReviver): unknown =>
      nativeParse(
        text,
        reviver === undefined
          ? undefined
          : (key: string, value: unknown): unknown => reviver(key, value),
      ),
  });
  try {
    // Imported only once `JSON.parse` withholds `context.source`, so the kernel's probe sees the runtime this test stands for.
    const { decodeJsonSequence } = await import("../serialize.ts");
    const { decodeInt64, losslessInt64, losslessInt64Reviver, withLosslessJson } =
      await import("../transform-runtime.ts");
    const { createTransport, execute } = await import("../transport.ts");
    assert.equal(losslessInt64Reviver, null);
    const respond = (body: string, contentType: string) =>
      createTransport({
        fetch: async (): Promise<Response> =>
          new Response(body, { headers: { "Content-Type": contentType } }),
      });
    const buffered = operation("application/json", {
      lossless: losslessInt64Reviver,
      revive: (value, lossless) => reviveCounter(lossless ?? value),
    });

    const result = await execute(
      respond('{"safe":42,"unsafe":12345678901234567890}', "application/json"),
      operation("application/json", {
        lossless: losslessInt64Reviver,
        revive: (_value, lossless) => lossless,
      }),
      {},
    );
    assert.equal(result.outcome, 200);
    assert.equal(result.ok, true);
    if (result.outcome === 200 && result.ok) {
      assert.deepEqual(result.data, {
        safe: 42,
        unsafe: Number("12345678901234567890"),
      });
    }

    // A body of the wrong shape reaches the generated decode and validation as it would with no reviver at all, rather than failing to decode.
    for (const [body, data] of [
      ["null", null],
      ['{"n":"x"}', { n: "x" }],
    ] as const) {
      const malformed = await execute(respond(body, "application/json"), buffered, {});
      assert.equal(malformed.outcome, 200);
      assert.equal(malformed.ok, true);
      assert.deepEqual(malformed.ok ? malformed.data : undefined, data);
    }

    // A stream hands the hook its plain parse as the lossless value, so the generated decode refuses the rounded unsafe int64 mid-stream.
    const stream = await execute(
      respond('{"n":1}\n{"n":9007199254740993}\n', "application/jsonl"),
      operation("application/jsonl", {
        sequence: decodeJsonSequence,
        framing: "json-lines",
        onItem: (data, lossless) => {
          const n =
            isRecord(data) && typeof data.n === "number"
              ? withLosslessJson(lossless, () => losslessInt64(["n"]))
              : 0;
          return { n: decodeInt64(n, POINTER, ["n"]) };
        },
        lossless: losslessInt64Reviver,
      }),
      {},
    );
    assert.equal(stream.outcome, 200);
    const items = stream.ok ? stream.data : undefined;
    assert.ok(isAsyncIterable(items));
    const received: unknown[] = [];
    await assert.rejects(
      (async () => {
        for await (const item of items) {
          received.push(item);
        }
      })(),
      (failure: unknown) => {
        assert.ok(isRecord(failure));
        assert.equal(failure.kind, "sequence");
        assert.equal(failure.itemsYielded, 1);
        assert.ok(failure.cause instanceof TransformError);
        assert.equal(failure.cause.code, "invalid-wire-value");
        assert.deepEqual(failure.cause.applicationPath, ["n"]);
        return true;
      },
    );
    assert.deepEqual(received, [{ n: 1n }]);
  } finally {
    if (saved === undefined) {
      Reflect.deleteProperty(JSON, "parse");
    } else {
      Object.defineProperty(JSON, "parse", saved);
    }
  }
});

test("a JSON part of a buffered multipart response keeps a safe int64 and refuses an unsafe one when parse context is unavailable", async () => {
  const saved = Object.getOwnPropertyDescriptor(JSON, "parse");
  const nativeParse = JSON.parse;
  Object.defineProperty(JSON, "parse", {
    configurable: true,
    value: (text: string, reviver?: JsonReviver): unknown =>
      nativeParse(
        text,
        reviver === undefined
          ? undefined
          : (key: string, value: unknown): unknown => reviver(key, value),
      ),
  });
  try {
    // Imported only once `JSON.parse` withholds `context.source`, so the kernel's probe sees the runtime this test stands for.
    const { decodeMultipartResponse } = await import("../serialize.ts");
    const { decodeInt64, losslessInt64, losslessInt64Reviver, withLosslessJson } =
      await import("../transform-runtime.ts");
    const { createTransport, execute } = await import("../transport.ts");
    assert.equal(losslessInt64Reviver, null);
    const seen: unknown[] = [];
    const decoder: ResponseMediaDecoder = {
      decode: decodeMultipartResponse,
      plan: {
        parts: [
          {
            name: "doc",
            payload: "json",
            repeated: false,
            hook: (data, lossless) => {
              seen.push(lossless);
              const n =
                isRecord(data) && typeof data.n === "number"
                  ? withLosslessJson(lossless, () => losslessInt64(["n"]))
                  : 0;
              return { n: decodeInt64(n, POINTER, ["n"]) };
            },
          },
        ],
        additional: { payload: "wire", repeated: false },
      },
      lossless: losslessInt64Reviver,
    };
    const respond = (n: string) =>
      execute(
        createTransport({
          fetch: async (): Promise<Response> =>
            new Response(
              `--b\r\nContent-Disposition: form-data; name="doc"\r\nContent-Type: application/json\r\n\r\n{"n":${n}}\r\n--b--`,
              { headers: { "Content-Type": "multipart/form-data; boundary=b" } },
            ),
        }),
        operation("multipart/form-data", decoder),
        {},
      );

    const safe = await respond("42");
    assert.equal(safe.outcome, 200);
    assert.deepEqual(safe.ok ? safe.data : undefined, { doc: { n: 42n } });
    assert.deepEqual(seen, [{ n: 42 }]);

    const unsafe = await respond("9007199254740993");
    assert.equal(unsafe.outcome, "response-transform");
    assert.ok(unsafe.outcome === "response-transform" && unsafe.error instanceof TransformError);
    assert.equal(
      unsafe.outcome === "response-transform" ? unsafe.error.code : undefined,
      "invalid-wire-value",
    );
    assert.deepEqual(
      unsafe.outcome === "response-transform" ? unsafe.error.applicationPath : undefined,
      ["n"],
    );
  } finally {
    if (saved === undefined) {
      Reflect.deleteProperty(JSON, "parse");
    } else {
      Object.defineProperty(JSON, "parse", saved);
    }
  }
});
