import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { requestFailure } from "./result-narrowing.ts";
import {
  authAlternatives,
  createTransport,
  execute,
  jsonQuerystring,
  queryKeyCredential,
  serializedQuerystring,
  textQuerystring,
  urlencodedQuerystring,
  type AuthResolver,
  type ExecutionResult,
  type OperationDescriptor,
  type QuerystringEncoder,
} from "../transport.ts";

const BASE = "https://api.querystring.test/v1";

function operation(
  encode: QuerystringEncoder,
  options: {
    readonly required?: boolean;
    readonly security?: AuthResolver;
  } = {},
): OperationDescriptor {
  return {
    operationId: "searchItems",
    method: "GET",
    path: [[{ kind: "literal", text: "/items" }]],
    params: [],
    querystring: { required: options.required ?? false, encode },
    body: null,
    accept: null,
    credentialHeaders: [],
    security: options.security ?? null,
    responses: [],
    baseUrl: { kind: "literal", value: BASE },
    fetchDefaults: {},
  };
}

async function sentUrl(
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  auth?: Readonly<Record<string, string>>,
): Promise<{ readonly url: string | undefined; readonly result: ExecutionResult }> {
  let url: string | undefined;
  const transport = createTransport({
    fetch: async (request) => {
      url = request.url;
      return new Response(null, { status: 204 });
    },
  });
  const result = await execute(
    transport,
    descriptor,
    input,
    auth === undefined ? undefined : { auth },
  );
  return { url, result };
}

const metadata = urlencodedQuerystring([
  { name: "foo", required: false },
  { name: "bar", required: false },
  { name: "tags", required: false, style: "form", explode: false },
  { name: "page", required: true },
]);

describe("querystring parameters", () => {
  test("a form-urlencoded querystring is the whole query, encoded as a urlencoded body is", async () => {
    // OAS 3.2 §4.12.8's form querystring example, with the space sent as %20 rather than `+` (§4.12.4 accepts either) and `+` itself encoded.
    const { url } = await sentUrl(operation(metadata), {
      querystring: { foo: "a + b", bar: true, tags: ["x", "y"], page: 2 },
    });
    assert.equal(url, `${BASE}/items?foo=a%20%2B%20b&bar=true&tags=x,y&page=2`);
  });

  test("a form field named like an Object.prototype member is absent when left out", async () => {
    const form = urlencodedQuerystring([
      { name: "constructor", required: false },
      { name: "toString", required: false },
      { name: "term", required: false },
    ]);
    const omitted = await sentUrl(operation(form), { querystring: { term: "x" } });
    assert.equal(omitted.url, `${BASE}/items?term=x`);
    const sent = await sentUrl(operation(form), { querystring: { constructor: "c", term: "x" } });
    assert.equal(sent.url, `${BASE}/items?constructor=c&term=x`);
  });

  test("a form-urlencoded querystring refuses a missing required field and a non-object value", async () => {
    for (const querystring of [{ foo: "a" }, "page=2", null]) {
      const { url, result } = await sentUrl(operation(metadata), { querystring });
      assert.equal(url, undefined);
      assert.equal(requestFailure(result).outcome, "request-encode");
    }
  });

  test("a JSON querystring percent-encodes the JSON text with no name", async () => {
    // OAS 3.2 §4.12.8's JSON querystring example, byte for byte.
    const { url } = await sentUrl(operation(jsonQuerystring), {
      querystring: { numbers: [1, 2], flag: null },
    });
    assert.equal(url, `${BASE}/items?%7B%22numbers%22%3A%5B1%2C2%5D%2C%22flag%22%3Anull%7D`);
    assert.throws(() => jsonQuerystring(undefined), TypeError);
  });

  test("a text querystring keeps what a query can hold and encodes the rest", () => {
    assert.equal(textQuerystring("a=1&b=x/y?z:@!$()*+,;"), "a=1&b=x/y?z:@!$()*+,;");
    // The URL setter percent-encodes `'` in an http(s) query (WHATWG URL, special-query percent-encode set), so the encoder does it first.
    assert.equal(textQuerystring("it's"), "it%27s");
    assert.equal(textQuerystring("a b#c[d]"), "a%20b%23c%5Bd%5D");
    // A percent-encoded triple passes through; a bare `%` does not start one.
    assert.equal(textQuerystring("%20%2b%zz%"), "%20%2b%25zz%25");
    assert.equal(textQuerystring("é"), "%C3%A9");
    assert.throws(() => textQuerystring(42), TypeError);
  });

  test("a text querystring is sent exactly as the encoder writes it", async () => {
    const text = "a=1&b=x/y?z:@!$'()*+,;&c=%41";
    const encoded = "a=1&b=x/y?z:@!$%27()*+,;&c=%41";
    assert.equal(textQuerystring(text), encoded);
    const { url } = await sentUrl(operation(textQuerystring), { querystring: text });
    assert.equal(url, `${BASE}/items?${encoded}`);
  });

  test("a text querystring refuses null, which no query string can carry", async () => {
    const { url, result } = await sentUrl(operation(textQuerystring), { querystring: null });
    assert.equal(url, undefined);
    assert.equal(requestFailure(result).outcome, "request-encode");
    assert.equal(
      (await sentUrl(operation(textQuerystring), { querystring: "null" })).url,
      `${BASE}/items?null`,
    );
  });

  test("a text querystring that starts with ? keeps it", async () => {
    const { url } = await sentUrl(operation(textQuerystring), { querystring: "?a=1" });
    assert.equal(url, `${BASE}/items??a=1`);
  });

  test("a caller-serialized querystring is percent-encoded as one component", () => {
    // OAS 3.2 §4.12.8's application/jsonpath example.
    assert.equal(serializedQuerystring("$.a.b[1:1]"), "%24.a.b%5B1%3A1%5D");
    assert.throws(() => serializedQuerystring({}), TypeError);
  });

  test("an absent optional or empty querystring sends no query", async () => {
    const absent = await sentUrl(operation(textQuerystring), {});
    assert.equal(absent.url, `${BASE}/items`);
    const empty = await sentUrl(operation(metadata), { querystring: { page: 1, foo: undefined } });
    assert.equal(empty.url, `${BASE}/items?page=1`);
    const nothing = await sentUrl(operation(textQuerystring), { querystring: "" });
    assert.equal(nothing.url, `${BASE}/items`);
  });

  test("an absent required querystring is an encode failure", async () => {
    const { url, result } = await sentUrl(operation(textQuerystring, { required: true }), {});
    assert.equal(url, undefined);
    assert.equal(requestFailure(result).outcome, "request-encode");
  });

  test("a query API key is appended after the querystring, and refused when a field holds its name", async () => {
    const security = authAlternatives([
      [{ name: "key", apply: queryKeyCredential, param: "api_key", scopes: [] }],
    ]);
    const form = urlencodedQuerystring([
      { name: "foo", required: false },
      { name: "api_key", required: false },
    ]);
    const sent = await sentUrl(
      operation(form, { security }),
      { querystring: { foo: "x" } },
      { key: "k" },
    );
    assert.equal(sent.url, `${BASE}/items?foo=x&api_key=k`);
    const clash = await sentUrl(
      operation(form, { security }),
      { querystring: { foo: "x", api_key: "mine" } },
      { key: "k" },
    );
    assert.equal(clash.url, undefined);
    assert.equal(clash.result.outcome, "auth");
  });
});
