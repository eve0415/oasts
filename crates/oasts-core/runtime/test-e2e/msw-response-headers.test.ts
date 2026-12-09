// End-to-end coverage of the response headers a generated MSW handler writes: the generated client, with response validation on, sends each request to a generated handler through MSW's `getResponse`, so the header text a resolver's value is written as is the text the client exposes and validates.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, cp, mkdtemp, rm, symlink } from "node:fs/promises";
import type { ModuleHooks } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { pathToFileURL } from "node:url";

import { getResponse, RequestHandler } from "msw";

import {
  registerGeneratedTsResolution,
  requiredFunction,
  requiredRecord,
  type ExportedFunction,
} from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");
const BASE_URL = "https://headers.example.test";
const OPERATIONS = ["getReport", "deleteReport"] as const;
type Operation = (typeof OPERATIONS)[number];

let temporaryRoot: string;
let generatedHooks: ModuleHooks | undefined;
const loaded = new Map<string, ExportedFunction>();

function exported(key: string): ExportedFunction {
  const found = loaded.get(key);
  assert.ok(found !== undefined, `${key} is generated before the tests`);
  return found;
}

before(async () => {
  await access(binary, constants.X_OK);
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-msw-response-headers-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  generatedHooks = registerGeneratedTsResolution(pathToFileURL(temporaryRoot).href);
  const fixtureRoot = path.join(temporaryRoot, "fixture");
  await cp(path.join(repoRoot, "fixtures/msw-response-headers-3.1"), fixtureRoot, {
    recursive: true,
  });
  await rm(path.join(fixtureRoot, "generated-msw"), { recursive: true, force: true });
  execFileSync(binary, ["generate", "--config", "oasts-msw.yaml"], {
    cwd: fixtureRoot,
    stdio: "pipe",
  });
  const load = async (file: string): Promise<unknown> =>
    import(pathToFileURL(path.join(fixtureRoot, "generated-msw", file)).href);
  loaded.set("transport", requiredFunction(await load("runtime/transport.ts"), "createTransport"));
  for (const name of OPERATIONS) {
    const file = name.toLowerCase();
    loaded.set(name, requiredFunction(await load(`client/operations/${file}.ts`), name));
    loaded.set(
      `${name}Handler`,
      requiredFunction(await load(`msw/handlers/${file}.ts`), `${name}Handler`),
    );
  }
});

after(async () => {
  generatedHooks?.deregister();
  await rm(temporaryRoot, { recursive: true, force: true });
});

// `instanceof` because MSW's handler type is nominal, and the point is that the factory really builds one.
function asHandler(value: unknown): RequestHandler {
  if (!(value instanceof RequestHandler)) {
    throw new TypeError("a handler factory must return an MSW request handler");
  }
  return value;
}

// Calls `operation` through the generated client, whose `fetch` is answered by the generated handler alone, with `response` as what the resolver responds with.
async function roundTrip(
  operation: Operation,
  response: Readonly<Record<string, unknown>>,
): Promise<{ result: Readonly<Record<string, unknown>>; headers: Headers }> {
  const handlers = [
    asHandler(
      exported(`${operation}Handler`)(
        (input: unknown) => requiredFunction(input, "respond")(response),
        { baseUrl: BASE_URL },
      ),
    ),
  ];
  const fetch = async (request: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const answered = await getResponse(handlers, new Request(request, init));
    assert.ok(answered !== undefined, `the ${operation} handler matches the client's request`);
    return answered;
  };
  const transport = exported("transport")({ baseUrl: BASE_URL, fetch });
  const result = requiredRecord(
    await exported(operation)(transport, { path: { id: "r-1" } }),
    `${operation} result`,
  );
  const meta = requiredRecord(result["meta"], `${operation} meta`);
  assert.ok(meta["headers"] instanceof Headers, "the client exposes the response headers");
  return { result, headers: meta["headers"] };
}

function report(headers: Readonly<Record<string, unknown>>): Readonly<Record<string, unknown>> {
  return {
    match: 200,
    status: 200,
    contentType: "application/json",
    body: { id: "r-1" },
    headers,
  };
}

test("every header kind a resolver supplies is written as the text the client reads and validates", async () => {
  const { result, headers } = await roundTrip(
    "getReport",
    report({
      "X-Rate-Limit": 40,
      "X-Tags": ["alpha", "beta"],
      // 2^53 + 1, which a binary64 rounds, so only the bigint's own digits validate as this value.
      "X-Total": 9_007_199_254_740_993n,
      "X-Generated-At": "2026-01-02T03:04:05Z",
      "X-Signature": "sha256=ab, cd",
      "X-Meta": { revision: 12n, owner: "ops" },
    }),
  );
  assert.equal(
    result["outcome"],
    200,
    JSON.stringify(result, (_, value) => String(value)),
  );
  assert.deepEqual(
    [...headers].filter(([name]) => name.startsWith("x-")),
    [
      ["x-generated-at", "2026-01-02T03:04:05Z"],
      ["x-meta", '{"revision":12,"owner":"ops"}'],
      ["x-rate-limit", "40"],
      ["x-signature", "sha256=ab, cd"],
      ["x-tags", "alpha,beta"],
      ["x-total", "9007199254740993"],
    ],
  );
});

test("an optional header the resolver leaves out is absent and the response still validates", async () => {
  const { result, headers } = await roundTrip("getReport", report({ "X-Rate-Limit": 0 }));
  assert.equal(result["outcome"], 200, JSON.stringify(result));
  assert.deepEqual(
    [...headers].filter(([name]) => name.startsWith("x-")),
    [["x-rate-limit", "0"]],
  );
});

test("a header value its schema rejects reaches the client, whose validation refuses it", async () => {
  const { result, headers } = await roundTrip("getReport", report({ "X-Rate-Limit": -1 }));
  assert.equal(headers.get("X-Rate-Limit"), "-1");
  assert.equal(result["outcome"], "response-validation");
  assert.deepEqual(result["issues"], [{ message: "less than minimum 0", path: ["X-Rate-Limit"] }]);
});

test("a range response writes the headers its key declares", async () => {
  const { result, headers } = await roundTrip("getReport", {
    match: "4XX",
    status: 404,
    contentType: "application/json",
    body: { title: "missing" },
    headers: { "X-Reason": "gone" },
  });
  assert.equal(result["outcome"], "4XX");
  assert.equal(headers.get("X-Reason"), "gone");
});

test("a no-content response writes its headers", async () => {
  const { result, headers } = await roundTrip("deleteReport", {
    match: 204,
    status: 204,
    headers: { "X-Request-Id": "req-7" },
  });
  assert.equal(result["outcome"], 204, JSON.stringify(result));
  assert.equal(headers.get("X-Request-Id"), "req-7");
});
