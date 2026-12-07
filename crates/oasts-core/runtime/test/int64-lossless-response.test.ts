import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  decodeJsonSequence,
  decodeMultipartStream,
  decodeSseStream,
  type PositionalResponsePartPlan,
} from "../serialize.ts";
import {
  decodeInt64,
  losslessInt64,
  losslessInt64Reviver,
  withLosslessJson,
} from "../transform-runtime.ts";
import {
  createTransport,
  execute,
  type OperationDescriptor,
  type ResponseMediaDecoder,
} from "../transport.ts";
import { isDocumented } from "./result-narrowing.ts";

const ENCODER = new TextEncoder();
const POINTER = {
  logicalSourceId: "workspace/openapi.yaml",
  jsonPointer: "/components/schemas/Counter/properties/n",
};
// `n` is an int64 and `x` a plain `type: number`, so only `n` may come back exact.
const ITEM = '{"n":9007199254740993,"x":12345678901234567890}';
const DECODED_ITEM = { n: 9007199254740993n, x: 12345678901234567000 };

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

function int64At(value: unknown, path: readonly (string | number)[]): bigint {
  if (typeof value !== "number" && typeof value !== "bigint") {
    throw new TypeError(`no integer at ${path.join("/")}`);
  }
  return decodeInt64(value, POINTER, path);
}

// What a generated revive-then-decode check does for `{ n: int64, x: number }` under `at`: the exact token is read only at `n`, so `x` keeps its plain parse.
function counterCheck(at: readonly string[]): (data: unknown, lossless?: unknown) => unknown {
  const read = (value: unknown, depth: number): Readonly<Record<string, unknown>> => {
    const key = at[depth];
    if (key === undefined) {
      if (!isRecord(value)) {
        throw new TypeError("not a counter");
      }
      return value;
    }
    const inner = isRecord(value) ? value[key] : undefined;
    return read(inner, depth + 1);
  };
  return (data, lossless) => {
    const counter = read(data, 0);
    const revived =
      typeof counter.n === "number"
        ? withLosslessJson(lossless, () => losslessInt64([...at, "n"]))
        : counter.n;
    return at.reduceRight<unknown>((inner, key) => ({ [key]: inner }), {
      n: int64At(revived, [...at, "n"]),
      x: counter.x,
    });
  };
}

// The check of an item whose schema is the int64 itself.
function scalarCheck(data: unknown, lossless?: unknown): unknown {
  return int64At(
    typeof data === "number" ? withLosslessJson(lossless, () => losslessInt64([])) : data,
    [],
  );
}

function operation(media: string, decoder: ResponseMediaDecoder): OperationDescriptor {
  return {
    operationId: "watchCounter",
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

async function items(
  contentType: string,
  body: string,
  decoder: ResponseMediaDecoder,
): Promise<unknown[]> {
  const transport = createTransport({
    fetch: async (): Promise<Response> =>
      new Response(ENCODER.encode(body), { headers: { "Content-Type": contentType } }),
  });
  const result = await execute(transport, operation(contentType.split(";")[0] ?? "", decoder), {});
  assert.ok(isDocumented(result) && result.ok);
  const data: unknown = isDocumented(result) && result.ok ? result.data : undefined;
  assert.ok(isAsyncIterable(data));
  const collected: unknown[] = [];
  for await (const item of data) {
    collected.push(item);
  }
  return collected;
}

function multipart(parts: readonly string[]): string {
  return `${parts.map((part) => `--b\r\n${part}\r\n`).join("")}--b--`;
}

function streamDecoder(
  slot: PositionalResponsePartPlan,
  onItem: (data: unknown, lossless?: unknown) => unknown,
): ResponseMediaDecoder {
  return {
    multipartStream: decodeMultipartStream,
    plan: { slot, limit: 1024 },
    onItem,
    lossless: losslessInt64Reviver,
  };
}

describe("an int64 item of a streamed response decodes from its exact token", () => {
  test("the runtime's JSON.parse gives the reviver its source text", () => {
    assert.equal(typeof losslessInt64Reviver, "function");
  });

  test("a JSON Lines item", async () => {
    assert.deepEqual(
      await items("application/jsonl", `${ITEM}\n{"n":1,"x":2}\n`, {
        sequence: decodeJsonSequence,
        framing: "json-lines",
        onItem: counterCheck([]),
        lossless: losslessInt64Reviver,
      }),
      [DECODED_ITEM, { n: 1n, x: 2 }],
    );
  });

  test("a JSON text sequence item", async () => {
    assert.deepEqual(
      await items("application/json-seq", `\u001e${ITEM}\n`, {
        sequence: decodeJsonSequence,
        framing: "json-seq",
        onItem: counterCheck([]),
        lossless: losslessInt64Reviver,
      }),
      [DECODED_ITEM],
    );
  });

  test("SSE JSON data", async () => {
    assert.deepEqual(
      await items("text/event-stream", `id: 7\ndata: ${ITEM}\n\n`, {
        sse: decodeSseStream,
        onEvent: counterCheck([]),
        lossless: losslessInt64Reviver,
      }),
      [{ data: DECODED_ITEM, id: "7" }],
    );
  });

  test("an unnamed JSON part of a multipart stream", async () => {
    assert.deepEqual(
      await items(
        "multipart/mixed; boundary=b",
        multipart([`Content-Type: application/json\r\n\r\n${ITEM}`]),
        streamDecoder({ naming: { kind: "unnamed" }, payload: "json" }, counterCheck([])),
      ),
      [DECODED_ITEM],
    );
  });

  test("a named form-data JSON part, wrapped in its member for both parses", async () => {
    assert.deepEqual(
      await items(
        "multipart/form-data; boundary=b",
        multipart([
          `Content-Disposition: form-data; name="doc"\r\nContent-Type: application/json\r\n\r\n${ITEM}`,
        ]),
        streamDecoder(
          { naming: { kind: "named", name: "doc" }, payload: "json" },
          counterCheck(["doc"]),
        ),
      ),
      [{ doc: DECODED_ITEM }],
    );
  });

  test("a selected part under its JSON media and under its text media", async () => {
    assert.deepEqual(
      await items(
        "multipart/mixed; boundary=b",
        multipart([
          "Content-Type: application/json\r\n\r\n9007199254740993",
          "Content-Type: text/plain\r\n\r\n9007199254740995",
        ]),
        streamDecoder(
          {
            naming: { kind: "unnamed" },
            payload: "selected",
            admitted: ["application/json", "text/plain"],
            payloads: ["json", "text"],
            scalar: "int64",
          },
          scalarCheck,
        ),
      ),
      [9007199254740993n, 9007199254740995n],
    );
  });

  test("a part's headers wrap the checked item after the check, and its lossless value carries none", async () => {
    const seen: unknown[] = [];
    assert.deepEqual(
      await items(
        "multipart/mixed; boundary=b",
        multipart([`Content-Type: application/json\r\nX-Rev: 3\r\n\r\n${ITEM}`]),
        streamDecoder(
          {
            naming: { kind: "unnamed" },
            payload: "json",
            headers: [{ name: "X-Rev", required: true }],
          },
          (data, lossless) => {
            seen.push(lossless);
            return counterCheck([])(data, lossless);
          },
        ),
      ),
      [{ body: DECODED_ITEM, headers: { "X-Rev": "3" } }],
    );
    assert.deepEqual(seen, [{ n: 9007199254740993n, x: 12345678901234567890n }]);
  });
});

describe("a streamed entry whose reviver is null or absent", () => {
  test("a null reviver hands the hook the plain parse as its lossless value", async () => {
    const calls: unknown[][] = [];
    const record = (...args: unknown[]): unknown => {
      calls.push(args);
      return args[0];
    };
    await items("application/jsonl", '{"n":1}\n', {
      sequence: decodeJsonSequence,
      framing: "json-lines",
      onItem: record,
      lossless: null,
    });
    await items("text/event-stream", 'data: {"n":2}\n\n', {
      sse: decodeSseStream,
      onEvent: record,
      lossless: null,
    });
    await items(
      "multipart/form-data; boundary=b",
      multipart([
        'Content-Disposition: form-data; name="doc"\r\nContent-Type: application/json\r\n\r\n{"n":3}',
      ]),
      {
        multipartStream: decodeMultipartStream,
        plan: { slot: { naming: { kind: "named", name: "doc" }, payload: "json" }, limit: 1024 },
        onItem: record,
        lossless: null,
      },
    );
    assert.deepEqual(calls, [
      [{ n: 1 }, { n: 1 }],
      [{ n: 2 }, { n: 2 }],
      [{ doc: { n: 3 } }, { doc: { n: 3 } }],
    ]);
  });

  test("an absent reviver calls the hook with the item alone", async () => {
    const calls: unknown[][] = [];
    const record = (...args: unknown[]): unknown => {
      calls.push(args);
      return args[0];
    };
    await items("application/jsonl", '{"n":9007199254740993}\n', {
      sequence: decodeJsonSequence,
      framing: "json-lines",
      onItem: record,
    });
    await items("text/event-stream", 'data: {"n":9007199254740993}\n\n', {
      sse: decodeSseStream,
      onEvent: record,
    });
    await items(
      "multipart/form-data; boundary=b",
      multipart([
        'Content-Disposition: form-data; name="doc"\r\nContent-Type: application/json\r\n\r\n{"n":9007199254740993}',
      ]),
      {
        multipartStream: decodeMultipartStream,
        plan: { slot: { naming: { kind: "named", name: "doc" }, payload: "json" }, limit: 1024 },
        onItem: record,
      },
    );
    assert.deepEqual(calls, [
      [{ n: 9007199254740992 }],
      [{ n: 9007199254740992 }],
      [{ doc: { n: 9007199254740992 } }],
    ]);
  });

  test("SSE text data is never parsed, so the reviver changes nothing", async () => {
    const calls: unknown[][] = [];
    assert.deepEqual(
      await items("text/event-stream", "data: 9007199254740993\n\n", {
        sse: decodeSseStream,
        onEvent: (...args: unknown[]) => {
          calls.push(args);
          return args[0];
        },
        data: "text",
        lossless: losslessInt64Reviver,
      }),
      [{ data: "9007199254740993" }],
    );
    assert.deepEqual(calls, [[{ data: "9007199254740993" }]]);
  });
});

async function decoded(body: string, decoder: ResponseMediaDecoder): Promise<unknown> {
  const transport = createTransport({
    fetch: async (): Promise<Response> =>
      new Response(body, { headers: { "Content-Type": "application/json" } }),
  });
  const result = await execute(transport, operation("application/json", decoder), {});
  assert.ok(isDocumented(result) && result.ok);
  return isDocumented(result) && result.ok ? result.data : undefined;
}

function tagged(_key: string, value: unknown): unknown {
  return typeof value === "number" ? `tagged ${value}` : value;
}

describe("a buffered JSON body an int64 reaches", () => {
  test("parses again with the descriptor's own reviver", async () => {
    assert.deepEqual(
      await decoded('{"n":1}', {
        lossless: tagged,
        revive: (value, lossless) => ({ value, lossless }),
      }),
      { value: { n: 1 }, lossless: { n: "tagged 1" } },
    );
  });

  test("skips the revive when the reviver is null", async () => {
    assert.deepEqual(
      await decoded('{"n":12345678901234567890}', {
        lossless: null,
        revive: () => {
          throw new Error("revive ran");
        },
      }),
      { n: 12345678901234567000 },
    );
  });
});
