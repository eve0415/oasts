// A number written as text, in a parameter, a urlencoded field or a part header, is the text `String` gives it, and `NaN`, `Infinity` and `-Infinity` are refused, as a text multipart part refuses them; a JSON position keeps writing them as `null`.

import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { requestFailure } from "./result-narrowing.ts";
import {
  encodeMultipartStream,
  serializeContentJsonQuery,
  serializeCookieForm,
  serializeCookieStyle,
  serializeHeaderSimple,
  serializePathSimple,
  serializeQueryDeepObject,
  serializeQueryFormExplode,
} from "../serialize.ts";
import {
  createTransport,
  execute,
  jsonBody,
  multipartStreamBody,
  positionalMultipartBody,
  urlencodedBody,
  urlencodedQuerystring,
  type BodyEncoder,
  type ExecutionResult,
  type OperationDescriptor,
  type ParamPlan,
  type PositionalPartPlan,
} from "../transport.ts";

const BASE = "https://api.example.test";
const NON_FINITE = [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY] as const;

function operation(
  extra: {
    readonly params?: readonly ParamPlan[];
    readonly body?: BodyEncoder;
    readonly querystring?: OperationDescriptor["querystring"];
  } = {},
): OperationDescriptor {
  const params = extra.params ?? [];
  return {
    operationId: "nonFinite",
    method: "POST",
    path: params.some((plan) => plan.location === "path")
      ? [
          [
            { kind: "literal", text: "/items/" },
            { kind: "param", name: "id" },
          ],
        ]
      : [[{ kind: "literal", text: "/items" }]],
    params,
    ...(extra.querystring === undefined ? {} : { querystring: extra.querystring }),
    body: extra.body ?? null,
    accept: null,
    credentialHeaders: [],
    security: null,
    responses: [],
    baseUrl: { kind: "literal", value: BASE },
    fetchDefaults: {},
  };
}

type Sent = {
  readonly result: ExecutionResult;
  readonly requests: readonly {
    readonly url: string;
    readonly headers: Headers;
    readonly body: string;
  }[];
};

async function sent(
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
): Promise<Sent> {
  const requests: Sent["requests"][number][] = [];
  const result = await execute(
    createTransport({
      fetch: async (request: Request) => {
        requests.push({ url: request.url, headers: request.headers, body: await request.text() });
        return new Response(null, { status: 204 });
      },
    }),
    descriptor,
    input,
  );
  return { result, requests };
}

async function refusal(
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
): Promise<string> {
  const { result, requests } = await sent(descriptor, input);
  assert.equal(requests.length, 0);
  const failure = requestFailure(result);
  assert.ok(failure.outcome === "request-encode");
  return failure.message;
}

const PATH = {
  name: "id",
  location: "path",
  required: true,
  allowReserved: false,
  serialize: serializePathSimple,
} as const satisfies ParamPlan;
const QUERY = {
  name: "q",
  location: "query",
  required: false,
  allowReserved: false,
  serialize: serializeQueryFormExplode,
} as const satisfies ParamPlan;
const DEEP = {
  name: "dob",
  location: "query",
  required: false,
  allowReserved: false,
  serialize: serializeQueryDeepObject,
} as const satisfies ParamPlan;
const HEADER = {
  name: "X-N",
  location: "header",
  required: false,
  allowReserved: false,
  serialize: serializeHeaderSimple,
} as const satisfies ParamPlan;
const COOKIE = {
  name: "ck",
  location: "cookie",
  required: false,
  allowReserved: false,
  serialize: serializeCookieForm,
} as const satisfies ParamPlan;
const COOKIE_STYLE = {
  name: "cs",
  location: "cookie",
  required: false,
  allowReserved: false,
  serialize: serializeCookieStyle,
} as const satisfies ParamPlan;
const CONTENT = {
  name: "meta",
  location: "query",
  required: false,
  allowReserved: false,
  serialize: serializeContentJsonQuery,
  content: true,
} as const satisfies ParamPlan;

describe("a parameter", () => {
  test("refuses a non-finite number as its value, as an array item and as an object member, in every location", async () => {
    for (const value of NON_FINITE) {
      assert.equal(
        await refusal(operation({ params: [PATH] }), { path: { id: value } }),
        "parameter id requires a finite number",
      );
      assert.equal(
        await refusal(operation({ params: [QUERY] }), { query: { q: value } }),
        "parameter q requires a finite number",
      );
      assert.equal(
        await refusal(operation({ params: [QUERY] }), { query: { q: ["a", 1n, 2, value] } }),
        "parameter q requires a finite number",
      );
      assert.equal(
        await refusal(operation({ params: [DEEP] }), { query: { dob: { a: 1, n: value } } }),
        "parameter dob requires a finite number",
      );
      assert.equal(
        await refusal(operation({ params: [HEADER] }), { header: { "X-N": value } }),
        "parameter X-N requires a finite number",
      );
      assert.equal(
        await refusal(operation({ params: [COOKIE] }), { cookie: { ck: value } }),
        "parameter ck requires a finite number",
      );
      assert.equal(
        await refusal(operation({ params: [COOKIE_STYLE] }), { cookie: { cs: [1, value] } }),
        "parameter cs requires a finite number",
      );
    }
  });

  test("keeps writing a finite number, a bigint and -0 as String writes them", async () => {
    const { result, requests } = await sent(
      operation({ params: [PATH, QUERY, DEEP, HEADER, COOKIE, COOKIE_STYLE] }),
      {
        path: { id: -0 },
        query: { q: [1e21, 9007199254740993n, 1.5], dob: { n: -0 } },
        header: { "X-N": 1e21 },
        cookie: { ck: 9007199254740993n, cs: [2, -0] },
      },
    );
    assert.equal(result.outcome, "unmatched");
    assert.deepEqual(
      requests.map((request) => [
        request.url,
        request.headers.get("x-n"),
        request.headers.get("cookie"),
      ]),
      [
        [
          `${BASE}/items/0?q=1e%2B21&q=9007199254740993&q=1.5&dob[n]=0`,
          "1e+21",
          "ck=9007199254740993; cs=2; cs=0",
        ],
      ],
    );
  });

  test("with JSON content keeps writing a non-finite number as null", async () => {
    const { requests } = await sent(operation({ params: [CONTENT] }), {
      query: { meta: { n: Number.NaN } },
    });
    assert.deepEqual(
      requests.map((request) => request.url),
      [`${BASE}/items?meta=%7B%22n%22%3Anull%7D`],
    );
  });
});

describe("a urlencoded field", () => {
  const body = urlencodedBody("application/x-www-form-urlencoded", [
    { name: "n", required: false },
    { name: "ns", required: false, style: "form", explode: false },
    {
      name: "t",
      required: false,
      payloads: ["json", "text"],
      contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
    },
    { name: "j", required: false, payloads: ["json"] },
  ]);

  test("refuses a non-finite number in a body and in a form querystring, scalar or item, under a text payload", async () => {
    const querystring = {
      required: true,
      encode: urlencodedQuerystring([{ name: "page", required: true }]),
    };
    for (const value of NON_FINITE) {
      assert.equal(
        await refusal(operation({ body }), { body: { n: value } }),
        "form field n requires a finite number",
      );
      assert.equal(
        await refusal(operation({ body }), { body: { ns: [1, value] } }),
        "form field ns requires a finite number",
      );
      assert.equal(
        await refusal(operation({ body }), {
          body: { t: { body: value, contentType: "text/plain" } },
        }),
        "form field t requires a finite number",
      );
      assert.equal(
        await refusal(operation({ querystring }), { querystring: { page: value } }),
        "form field page requires a finite number",
      );
    }
  });

  test("keeps writing finite numbers as text and a non-finite number under JSON as null", async () => {
    const { requests } = await sent(operation({ body }), {
      body: {
        n: -0,
        ns: [1e21, 7n],
        t: { body: Number.NaN, contentType: "application/json" },
        j: { x: Number.POSITIVE_INFINITY },
      },
    });
    assert.deepEqual(
      requests.map((request) => request.body),
      ["n=0&ns=1e%2B21,7&t=null&j=%7B%22x%22%3Anull%7D"],
    );
  });
});

describe("a JSON body", () => {
  test("keeps writing a non-finite number as null", async () => {
    const { requests } = await sent(operation({ body: jsonBody("application/json") }), {
      body: { n: Number.NEGATIVE_INFINITY },
    });
    assert.deepEqual(
      requests.map((request) => request.body),
      ['{"n":null}'],
    );
  });
});

const HEADED_PART = {
  naming: { kind: "unnamed" },
  wrapper: true,
  headers: [{ name: "X-Idx", required: false }],
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
} as const satisfies PositionalPartPlan;

describe("a multipart part header", () => {
  test("by position refuses a non-finite number", async () => {
    const body = positionalMultipartBody(
      { prefix: [HEADED_PART], rest: HEADED_PART, required: 1 },
      "multipart/mixed",
    );
    for (const value of NON_FINITE) {
      assert.equal(
        await refusal(operation({ body }), {
          body: [
            { body: "a", headers: { "X-Idx": 1 } },
            { body: "b", headers: { "X-Idx": value } },
          ],
        }),
        "positional multipart part 1 header X-Idx must be a finite number",
      );
    }
  });

  test("by position keeps writing a finite number, a bigint and -0 as String writes them", async () => {
    const body = positionalMultipartBody(
      { prefix: [], rest: HEADED_PART, required: 0 },
      "multipart/mixed",
    );
    const { requests } = await sent(operation({ body }), {
      body: [
        { body: "a", headers: { "X-Idx": -0 } },
        { body: "b", headers: { "X-Idx": 1e21 } },
        { body: "c", headers: { "X-Idx": 9007199254740993n } },
      ],
    });
    const [request] = requests;
    assert.ok(request !== undefined);
    const boundary = /boundary=(.+)$/u.exec(request.headers.get("content-type") ?? "")?.[1];
    assert.equal(
      request.body,
      [
        `--${boundary}\r\nContent-Type: text/plain\r\nX-Idx: 0\r\n\r\na`,
        `--${boundary}\r\nContent-Type: text/plain\r\nX-Idx: 1e+21\r\n\r\nb`,
        `--${boundary}\r\nContent-Type: text/plain\r\nX-Idx: 9007199254740993\r\n\r\nc`,
        `--${boundary}--`,
      ].join("\r\n"),
    );
  });

  test("of a stream errors the body after the parts before it, ending the call as a network failure", async () => {
    const body = multipartStreamBody("multipart/mixed", HEADED_PART, (parts) =>
      encodeMultipartStream(parts, "frame"),
    );
    for (const value of NON_FINITE) {
      let received = "";
      const result = await execute(
        createTransport({
          fetch: async (request: Request) => {
            assert.ok(request.body !== null);
            const reader = request.body.getReader();
            const decoder = new TextDecoder();
            for (;;) {
              const step = await reader.read();
              if (step.done) {
                break;
              }
              received += decoder.decode(step.value);
            }
            return new Response(null, { status: 204 });
          },
        }),
        operation({ body }),
        {
          body: [
            { body: "a", headers: { "X-Idx": 1 } },
            { body: "b", headers: { "X-Idx": value } },
          ],
        },
      );
      assert.equal(received, "--frame\r\nContent-Type: text/plain\r\nX-Idx: 1\r\n\r\na\r\n--frame");
      const failure = requestFailure(result);
      assert.ok(failure.outcome === "network");
      assert.equal(
        failure.cause.message,
        "positional multipart part 1 header X-Idx must be a finite number",
      );
    }
  });
});
