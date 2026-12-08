import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  decodeSequenceBody,
  projectParameter,
  projectQuerystring,
  projectRequestBody,
  type JsonValueDecoder,
  type MultipartFieldDescriptor,
  type ParameterShape,
  type ProjectionContext,
  type RequestBodyDescriptor,
  type UrlencodedFieldDescriptor,
} from "../msw-project.ts";
import {
  OastsHandlerError,
  respondWith,
  type ResponseEncoders,
  type ResponsePayload,
} from "../msw-runtime.ts";
import {
  decodeInt64,
  encodeInt64,
  losslessInt64,
  losslessInt64Reviver,
  withLosslessJson,
} from "../transform-runtime.ts";

const SOURCE = { logicalSourceId: "workspace/openapi.yaml", jsonPointer: "/paths/~1counts/post" };
const MEDIA_SOURCE = {
  logicalSourceId: "workspace/openapi.yaml",
  jsonPointer: "/paths/~1counts/post/requestBody/content/application~1json",
};
const POINTER = {
  logicalSourceId: "workspace/openapi.yaml",
  jsonPointer: "/components/schemas/Counter/properties/n",
};
// `n` is an int64 and `x` a plain `type: number`, so only `n` may come back exact.
const COUNTER_TEXT = '{"n":9007199254740993,"x":12345678901234567890}';
const COUNTER = { n: 9007199254740993n, x: 12345678901234567000 };

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function counterOf(value: unknown): Readonly<Record<string, unknown>> {
  if (!isRecord(value)) {
    throw new TypeError("not a counter");
  }
  return value;
}

function int64Wire(value: unknown): number | bigint {
  if (typeof value !== "number" && typeof value !== "bigint") {
    throw new TypeError("not an integer");
  }
  return value;
}

// What a generated handler codec does for `{ n: int64, x: number }`: the revive reads the exact token at `n` alone, and the decode converts `n` to a bigint.
function counterDecoder(lossless: JsonValueDecoder["lossless"]): JsonValueDecoder {
  return {
    lossless,
    revive: (value, exact) =>
      withLosslessJson(exact, () => {
        const counter = counterOf(value);
        return { ...counter, n: typeof counter.n === "number" ? losslessInt64(["n"]) : counter.n };
      }),
    decode: (value) => {
      const counter = counterOf(value);
      return { ...counter, n: decodeInt64(int64Wire(counter.n), POINTER, ["n"]) };
    },
  };
}

const EXACT = counterDecoder(losslessInt64Reviver);
// A runtime whose `JSON.parse` gives a reviver no source text, where the handler passes `null`.
const DEGRADED = counterDecoder(null);

function jsonRequest(media: string, text: string): Request {
  return new Request("https://api.test/counts", {
    method: "POST",
    headers: { "Content-Type": media },
    body: text,
  });
}

function jsonDescriptor(
  decoder: JsonValueDecoder,
): RequestBodyDescriptor & { readonly required: true } {
  return {
    required: true,
    discriminated: false,
    sourcePointer: SOURCE,
    media: [
      { media: "application/json", kind: "json", sourcePointer: MEDIA_SOURCE, json: decoder },
    ],
  };
}

async function rejection(promise: Promise<unknown>): Promise<OastsHandlerError> {
  const error = await promise.then(
    () => undefined,
    (cause: unknown) => cause,
  );
  assert.ok(
    error instanceof OastsHandlerError,
    `expected an OastsHandlerError, got ${String(error)}`,
  );
  return error;
}

async function collect(items: AsyncIterable<unknown>): Promise<unknown[]> {
  const collected: unknown[] = [];
  for await (const item of items) {
    collected.push(item);
  }
  return collected;
}

function bodyOf(text: string): ReadableStream<Uint8Array> {
  return new Response(text).body ?? new ReadableStream();
}

describe("MSW request JSON under the bigint integer representation", () => {
  test("a JSON body reads its int64 from the exact token and keeps a number sibling's plain parse", async () => {
    assert.deepEqual(
      await projectRequestBody(
        jsonRequest("application/json", COUNTER_TEXT),
        jsonDescriptor(EXACT),
      ),
      COUNTER,
    );
  });

  test("without a lossless reviver a safe int64 still decodes and an unsafe one is refused rather than rounded", async () => {
    assert.deepEqual(
      await projectRequestBody(
        jsonRequest("application/json", '{"n":5,"x":1.5}'),
        jsonDescriptor(DEGRADED),
      ),
      { n: 5n, x: 1.5 },
    );
    const error = await rejection(
      projectRequestBody(jsonRequest("application/json", COUNTER_TEXT), jsonDescriptor(DEGRADED)),
    );
    assert.equal(error.code, "body-decode");
  });

  test("each JSON Lines and JSON text sequence item converts on its own", async () => {
    const second = '{"n":-9223372036854775808,"x":1.5}';
    const expected = [COUNTER, { n: -9223372036854775808n, x: 1.5 }];
    assert.deepEqual(
      await collect(
        decodeSequenceBody(
          bodyOf(`${COUNTER_TEXT}\n${second}\n`),
          "json-lines",
          MEDIA_SOURCE,
          null,
          EXACT,
        ),
      ),
      expected,
    );
    const skipped: string[] = [];
    assert.deepEqual(
      await collect(
        decodeSequenceBody(
          bodyOf(`\u001e${COUNTER_TEXT}\n\u001e{not json\n\u001e${second}\n`),
          "json-seq",
          MEDIA_SOURCE,
          (record) => skipped.push(record),
          EXACT,
        ),
      ),
      expected,
    );
    assert.deepEqual(skipped, ["{not json"]);
  });

  test("a JSON text sequence record that parses but does not convert rejects instead of being skipped", async () => {
    const skipped: string[] = [];
    const error = await rejection(
      collect(
        decodeSequenceBody(
          bodyOf(`\u001e${COUNTER_TEXT}\n\u001e{"n":"9"}\n`),
          "json-seq",
          MEDIA_SOURCE,
          (record) => skipped.push(record),
          EXACT,
        ),
      ),
    );
    assert.equal(error.code, "body-decode");
    assert.deepEqual(skipped, []);
  });

  test("a urlencoded JSON field converts through its decoder while a text field reads its int64 by its digits", async () => {
    const fields = [
      {
        name: "counter",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "json",
        json: EXACT,
      },
      { name: "plain", required: true, sourcePointer: MEDIA_SOURCE, decoder: "json" },
      {
        name: "count",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "text",
        shape: { kind: "int64" },
      },
    ] as const satisfies readonly UrlencodedFieldDescriptor[];
    const request = new Request("https://api.test/counts", {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: `counter=${encodeURIComponent(COUNTER_TEXT)}&plain=${encodeURIComponent(COUNTER_TEXT)}&count=9007199254740993`,
    });
    assert.deepEqual(
      await projectRequestBody(request, {
        required: true,
        discriminated: false,
        sourcePointer: SOURCE,
        media: [
          {
            media: "application/x-www-form-urlencoded",
            kind: "urlencoded",
            sourcePointer: MEDIA_SOURCE,
            fields,
          },
        ],
      }),
      {
        counter: COUNTER,
        plain: { n: 9007199254740992, x: 12345678901234567000 },
        count: 9007199254740993n,
      },
    );
  });

  test("a JSON part converts through its decoder while a text part reads its int64 by its scalar", async () => {
    const fields = [
      {
        name: "counter",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        repeated: false,
        filename: false,
        payload: "json",
        json: EXACT,
        contentType: { kind: "fixed", value: "application/json" },
      },
      {
        name: "count",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        repeated: false,
        filename: false,
        payload: "text",
        scalar: "int64",
        contentType: { kind: "none" },
      },
    ] as const satisfies readonly MultipartFieldDescriptor[];
    const body =
      '--b\r\nContent-Disposition: form-data; name="counter"\r\nContent-Type: application/json\r\n\r\n' +
      `${COUNTER_TEXT}\r\n` +
      '--b\r\nContent-Disposition: form-data; name="count"\r\n\r\n9007199254740993\r\n--b--\r\n';
    const request = new Request("https://api.test/counts", {
      method: "POST",
      headers: { "Content-Type": "multipart/form-data; boundary=b" },
      body,
    });
    assert.deepEqual(
      await projectRequestBody(request, {
        required: true,
        discriminated: false,
        sourcePointer: SOURCE,
        media: [
          { media: "multipart/form-data", kind: "multipart", sourcePointer: MEDIA_SOURCE, fields },
        ],
      }),
      { counter: COUNTER, count: 9007199254740993n },
    );
  });
});

function context(url: string): ProjectionContext {
  return { request: new Request(url) };
}

const HAS_ID = {
  kind: "object",
  properties: { id: { required: true, shape: { kind: "int64" } } },
  additional: true,
} as const;
const HAS_NAME = {
  kind: "object",
  properties: { name: { required: true, shape: { kind: "string" } } },
  additional: true,
} as const;
const HAS_IDS = {
  kind: "object",
  properties: { ids: { required: true, shape: { kind: "array", items: { kind: "int64" } } } },
  additional: true,
} as const;

// A reviver whose reading disagrees with the plain parse, which no real token's does, so the bigint a branch reads is not the value its sibling passes through.
function skewed(_key: string, value: unknown): unknown {
  if (typeof value === "number") {
    return BigInt(value) + 1n;
  }
  return typeof value === "string" && /^[0-9]+$/u.test(value) ? BigInt(value) : value;
}

function projectJson(
  shape: ParameterShape,
  text: string,
  lossless: JsonValueDecoder["lossless"] = losslessInt64Reviver,
): unknown {
  return projectParameter(context(`https://api.test/c?j=${encodeURIComponent(text)}`), {
    location: "query",
    name: "j",
    helper: "content-json-query",
    required: true,
    allowReserved: false,
    shape,
    lossless,
    sourcePointer: SOURCE,
    applicationPath: ["j"],
    queryParameterNames: ["j"],
  });
}

describe("MSW int64 parameters under the bigint integer representation", () => {
  test("a text parameter decodes the bigint its digits spell and refuses any other integer text", () => {
    const descriptor = {
      location: "query",
      name: "cursor",
      helper: "query-form-explode",
      required: true,
      allowReserved: false,
      shape: { kind: "int64" },
      sourcePointer: SOURCE,
      applicationPath: ["cursor"],
      queryParameterNames: ["cursor"],
    } as const;
    assert.equal(
      projectParameter(context("https://api.test/c?cursor=-9223372036854775808"), descriptor),
      -9223372036854775808n,
    );
    for (const text of ["1.0", "+1", "1e3", "0x10", ""]) {
      assert.throws(
        () => projectParameter(context(`https://api.test/c?cursor=${text}`), descriptor),
        (error) => error instanceof OastsHandlerError && error.code === "parameter-decode",
        text,
      );
    }
  });

  test("a JSON parameter walks its lossless parse in step and reads it only at an int64", () => {
    const descriptor = {
      location: "query",
      name: "filter",
      helper: "content-json-query",
      required: true,
      allowReserved: false,
      shape: {
        kind: "object",
        properties: {
          n: { required: true, shape: { kind: "int64" } },
          list: { required: true, shape: { kind: "array", items: { kind: "int64" } } },
          x: { required: true, shape: { kind: "number" } },
        },
        additional: false,
      },
      lossless: losslessInt64Reviver,
      sourcePointer: SOURCE,
      applicationPath: ["filter"],
      queryParameterNames: ["filter"],
    } as const;
    const text = encodeURIComponent(
      '{"n":9007199254740993,"list":[7,-9223372036854775808],"x":12345678901234567890}',
    );
    assert.deepEqual(projectParameter(context(`https://api.test/c?filter=${text}`), descriptor), {
      n: 9007199254740993n,
      list: [7n, -9223372036854775808n],
      x: 12345678901234567000,
    });
  });

  test("a JSON int64 with no lossless parse decodes a safe integer and refuses one the parse rounded or a fraction", () => {
    const descriptor = {
      location: "query",
      name: "n",
      helper: "content-json-query",
      required: true,
      allowReserved: false,
      shape: { kind: "int64" },
      lossless: null,
      sourcePointer: SOURCE,
      applicationPath: ["n"],
      queryParameterNames: ["n"],
    } as const;
    assert.equal(projectParameter(context("https://api.test/c?n=42"), descriptor), 42n);
    for (const text of ["9007199254740993", "1.5", '"1"']) {
      assert.throws(
        () =>
          projectParameter(context(`https://api.test/c?n=${encodeURIComponent(text)}`), descriptor),
        (error) => error instanceof OastsHandlerError && error.code === "parameter-decode",
        text,
      );
    }
  });

  test("an intersection keeps the bigint a branch declares where another branch passes the member through", () => {
    for (const variants of [
      [HAS_ID, HAS_NAME],
      [HAS_NAME, HAS_ID],
    ]) {
      const shape = { kind: "intersection", variants } as const;
      assert.deepEqual(projectJson(shape, '{"name":"a","id":9007199254740993}'), {
        name: "a",
        id: 9007199254740993n,
      });
      assert.deepEqual(projectJson(shape, '{"name":"a","id":5}'), { name: "a", id: 5n });
    }
    assert.deepEqual(
      projectJson(
        { kind: "intersection", variants: [HAS_NAME, HAS_IDS] },
        '{"name":"a","ids":[5,-9223372036854775808]}',
      ),
      { name: "a", ids: [5n, -9223372036854775808n] },
    );
  });

  test("a union of an int64 and a number decodes an integer as the bigint and a fraction as the number", () => {
    const shape = { kind: "union", variants: [{ kind: "number" }, { kind: "int64" }] } as const;
    assert.equal(projectJson(shape, "9007199254740993"), 9007199254740993n);
    assert.equal(projectJson(shape, "1.5"), 1.5);
  });

  test("branches whose bigint and number describe different values stay distinct", () => {
    for (const [shape, text] of [
      [{ kind: "intersection", variants: [HAS_ID, HAS_NAME] }, '{"name":"a","id":5}'],
      [{ kind: "intersection", variants: [HAS_NAME, HAS_IDS] }, '{"name":"a","ids":[5]}'],
      [{ kind: "union", variants: [{ kind: "number" }, { kind: "int64" }] }, "5"],
      [{ kind: "union", variants: [{ kind: "int64" }, { kind: "unknown" }] }, '"5"'],
    ] as const) {
      assert.throws(
        () => projectJson(shape, text, skewed),
        (error) => error instanceof OastsHandlerError && error.code === "parameter-decode",
        text,
      );
    }
  });

  test("a JSON querystring parses its int64 losslessly", () => {
    const search = encodeURIComponent('{"n":9007199254740993}');
    assert.deepEqual(
      projectQuerystring(new Request(`https://api.test/c?${search}`), {
        kind: "json",
        required: true,
        sourcePointer: SOURCE,
        applicationPath: [],
        shape: {
          kind: "object",
          properties: { n: { required: true, shape: { kind: "int64" } } },
          additional: false,
        },
        lossless: losslessInt64Reviver,
      }),
      { n: 9007199254740993n },
    );
  });
});

// What a generated response codec does for `{ n: int64 }`: the bigint becomes the raw JSON digits `JSON.stringify` writes.
function encodeCounter(value: unknown): unknown {
  const counter = counterOf(value);
  if (typeof counter.n !== "bigint") {
    throw new TypeError("not an application counter");
  }
  return { ...counter, n: encodeInt64(counter.n, POINTER, ["n"]) };
}

const PAYLOADS = {
  "application/json": "json",
  "application/jsonl": "json-lines",
  "application/json-seq": "json-seq",
  "text/event-stream": "sse-json",
  "multipart/mixed": {
    kind: "multipart-stream",
    media: "multipart/mixed",
    part: {
      naming: { kind: "unnamed" },
      wrapper: true,
      payload: "json",
      contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
      payloads: ["json", "text"],
    },
  },
} as const satisfies Record<string, ResponsePayload>;

const ENCODERS = {
  "200": {
    "application/json": encodeCounter,
    "application/jsonl": encodeCounter,
    "application/json-seq": encodeCounter,
    "text/event-stream": encodeCounter,
    "multipart/mixed": encodeCounter,
  },
} satisfies ResponseEncoders;

const BIG = { n: 9007199254740993n };
const BIG_TEXT = '{"n":9007199254740993}';

describe("MSW responses under the bigint integer representation", () => {
  test("a JSON body and each sequence item encode their int64 as its digits", async () => {
    const cases = [
      ["application/json", BIG, BIG_TEXT],
      ["application/jsonl", [BIG, BIG], `${BIG_TEXT}\n${BIG_TEXT}\n`],
      ["application/json-seq", [BIG], `\u001e${BIG_TEXT}\n`],
      ["text/event-stream", [{ data: BIG, id: "1" }], `id: 1\ndata: ${BIG_TEXT}\n\n`],
    ] as const;
    for (const [media, body, wire] of cases) {
      assert.equal(
        await respondWith(200, media, body, PAYLOADS, ENCODERS, 200).text(),
        wire,
        media,
      );
    }
  });

  test("a multipart stream part sent as JSON encodes its int64, and one sent as text is written as it is", async () => {
    let encoded = 0;
    const counting = {
      "200": {
        "multipart/mixed": (value: unknown): unknown => {
          encoded += 1;
          return encodeCounter(value);
        },
      },
    } satisfies ResponseEncoders;
    const response = respondWith(
      200,
      "multipart/mixed",
      [
        { contentType: "application/json", body: BIG },
        { contentType: "text/plain", body: "9007199254740993" },
      ],
      PAYLOADS,
      counting,
      200,
    );
    const text = await response.text();
    const boundary = /boundary=(.+)$/u.exec(response.headers.get("Content-Type") ?? "")?.[1];
    assert.ok(boundary !== undefined);
    assert.equal(
      text,
      `--${boundary}\r\nContent-Type: application/json\r\n\r\n${BIG_TEXT}\r\n` +
        `--${boundary}\r\nContent-Type: text/plain\r\n\r\n9007199254740993\r\n--${boundary}--`,
    );
    assert.equal(encoded, 1);
  });

  test("an encoder applies only to the response key and content type it is declared for", async () => {
    let applied = "";
    const marking =
      (label: string) =>
      (value: unknown): unknown => {
        applied = label;
        return value;
      };
    const encoders = {
      "200": { "application/json": marking("200 json"), "application/jsonl": marking("200 jsonl") },
      "201": { "application/json": marking("201 json") },
    } satisfies ResponseEncoders;
    const plain = { n: 1 };
    for (const [status, media, match, expected] of [
      [201, "application/json", 201, "201 json"],
      [200, "application/jsonl", 200, "200 jsonl"],
      [200, "application/json", "2XX", ""],
      [200, "application/json-seq", 200, ""],
      [200, "application/json", undefined, ""],
    ] as const) {
      applied = "";
      const body = media === "application/json" ? plain : [plain];
      await respondWith(status, media, body, PAYLOADS, encoders, match).text();
      assert.equal(applied, expected, `${String(match)} ${media}`);
    }
    applied = "";
    assert.equal(await respondWith(200, "application/json", plain, PAYLOADS).text(), '{"n":1}');
    assert.equal(applied, "");
  });

  test("a bigint no encoder reaches still fails to serialize rather than being written lossily", () => {
    assert.throws(() => respondWith(200, "application/json", BIG, PAYLOADS), TypeError);
  });
});
