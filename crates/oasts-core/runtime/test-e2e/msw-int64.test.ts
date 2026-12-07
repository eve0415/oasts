// End-to-end coverage of the generated MSW handlers under the bigint integer representation: the generated client sends each request to a generated handler through MSW's `getResponse`, so the int64 a client encodes is the one the handler decodes, and the one a resolver answers with is the one the client decodes.
//
// Every int64 here is one a binary64 rounds, so only the exact path returns it, and each `type: number` sibling stays a number however many digits it carries.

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
const BASE_URL = "https://int64.example.test";
// 2^60 + 2, which a binary64 rounds to 2^60; even, because the 3.1 counter declares `multipleOf: 2`.
const EXACT = 1_152_921_504_606_846_978n;
const LOWEST = -9_223_372_036_854_775_808n;
// A `type: number` value a binary64 rounds, written as text so the source states the digits the client sends.
const AMOUNT = Number("12345678901234567890");

const FIXTURES = {
  counters: {
    source: "int64-transform-3.1",
    operations: [
      "recordCounter",
      "readCounter",
      "readContentCounter",
      "submitCounterForm",
      "submitCounterMultipart",
    ],
  },
  entries: {
    source: "int64-transform-3.2",
    operations: [
      "putAccount",
      "sendEntries",
      "sendBatch",
      "sendDeliveries",
      "sendNestedForm",
      "watchEntries",
    ],
  },
} as const;
type Fixture = keyof typeof FIXTURES;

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
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-msw-int64-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  generatedHooks = registerGeneratedTsResolution(pathToFileURL(temporaryRoot).href);
  for (const [fixture, { source, operations }] of Object.entries(FIXTURES)) {
    const fixtureRoot = path.join(temporaryRoot, fixture);
    await cp(path.join(repoRoot, "fixtures", source), fixtureRoot, { recursive: true });
    await rm(path.join(fixtureRoot, "generated-msw"), { recursive: true, force: true });
    execFileSync(binary, ["generate", "--config", "oasts-msw.yaml"], {
      cwd: fixtureRoot,
      stdio: "pipe",
    });
    const load = async (file: string): Promise<unknown> =>
      import(pathToFileURL(path.join(fixtureRoot, "generated-msw", file)).href);
    loaded.set(
      `${fixture}.transport`,
      requiredFunction(await load("runtime/transport.ts"), "createTransport"),
    );
    for (const name of operations) {
      const file = name.toLowerCase();
      loaded.set(
        `${fixture}.${name}`,
        requiredFunction(await load(`client/operations/${file}.ts`), name),
      );
      loaded.set(
        `${fixture}.${name}Handler`,
        requiredFunction(await load(`msw/handlers/${file}.ts`), `${name}Handler`),
      );
    }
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

function respondOf(input: unknown): ExportedFunction {
  return requiredFunction(input, "respond");
}

// Calls `operation` through the generated client, whose `fetch` is answered by the generated handler alone.
async function roundTrip(
  fixture: Fixture,
  operation: string,
  input: unknown,
  resolver: (input: unknown) => unknown,
): Promise<Readonly<Record<string, unknown>>> {
  const handlers = [
    asHandler(exported(`${fixture}.${operation}Handler`)(resolver, { baseUrl: BASE_URL })),
  ];
  const fetch = async (request: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const response = await getResponse(handlers, new Request(request, init));
    assert.ok(response !== undefined, `the ${operation} handler matches the client's request`);
    return response;
  };
  const transport = exported(`${fixture}.transport`)({ baseUrl: BASE_URL, fetch });
  return requiredRecord(
    await exported(`${fixture}.${operation}`)(transport, input),
    `${operation} result`,
  );
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return typeof value === "object" && value !== null && Symbol.asyncIterator in value;
}

async function drain(value: unknown): Promise<unknown[]> {
  assert.ok(isAsyncIterable(value), "a streamed body is an async iterable");
  const items: unknown[] = [];
  for await (const item of value) {
    items.push(item);
  }
  return items;
}

function noContent(input: unknown): unknown {
  return respondOf(input)({ match: 204, status: 204 });
}

test("a JSON request body decodes its int64 exactly and a JSON response encodes it as its digits", async () => {
  let received: unknown;
  const result = await roundTrip(
    "counters",
    "recordCounter",
    { body: { id: EXACT, amount: AMOUNT } },
    (input) => {
      received = requiredRecord(input, "resolver input").body;
      return respondOf(input)({
        match: 201,
        status: 201,
        contentType: "application/json",
        body: { id: LOWEST, amount: AMOUNT },
      });
    },
  );
  assert.deepEqual(received, { id: EXACT, amount: 12_345_678_901_234_567_000 });
  assert.equal(result.outcome, 201);
  assert.deepEqual(result.data, { id: LOWEST, amount: 12_345_678_901_234_567_000 });
});

test("path, query and header parameters project an int64 from its digits", async () => {
  let received: unknown;
  const result = await roundTrip(
    "counters",
    "readCounter",
    { path: { id: EXACT }, query: { cursor: LOWEST }, header: { "X-Trace": EXACT } },
    (input) => {
      const { params, query, headers } = requiredRecord(input, "resolver input");
      received = { params, query, headers };
      return noContent(input);
    },
  );
  assert.equal(result.outcome, 204);
  assert.deepEqual(received, {
    params: { id: EXACT },
    query: { cursor: LOWEST },
    headers: { "X-Trace": EXACT },
  });
});

test("a JSON-content query parameter parses its int64 losslessly", async () => {
  let received: unknown;
  const result = await roundTrip(
    "counters",
    "readContentCounter",
    { query: { filter: EXACT } },
    (input) => {
      received = requiredRecord(input, "resolver input").query;
      return noContent(input);
    },
  );
  assert.equal(result.outcome, 204);
  assert.deepEqual(received, { filter: EXACT });
});

for (const operation of ["submitCounterForm", "submitCounterMultipart"]) {
  test(`${operation}: a text field decodes its int64 from its digits`, async () => {
    let received: unknown;
    const result = await roundTrip(
      "counters",
      operation,
      { body: { id: EXACT, amount: 1.5 } },
      (input) => {
        received = requiredRecord(input, "resolver input").body;
        return noContent(input);
      },
    );
    assert.equal(result.outcome, 204);
    assert.deepEqual(received, { id: EXACT, amount: 1.5 });
  });
}

test("a component's request twin decodes without its read-only member and its response twin encodes without its write-only one", async () => {
  let received: unknown;
  const result = await roundTrip(
    "entries",
    "putAccount",
    { body: { secret: EXACT, balance: LOWEST } },
    (input) => {
      received = requiredRecord(input, "resolver input").body;
      return respondOf(input)({
        match: 200,
        status: 200,
        contentType: "application/json",
        body: { id: EXACT, balance: LOWEST },
      });
    },
  );
  assert.deepEqual(received, { secret: EXACT, balance: LOWEST });
  assert.equal(result.outcome, 200);
  assert.deepEqual(result.data, { id: EXACT, balance: LOWEST });
});

test("JSON Lines request items, positional parts and a part stream each decode their int64 exactly", async () => {
  const entry = { id: EXACT, ratio: AMOUNT };
  const decoded = { id: EXACT, ratio: 12_345_678_901_234_567_000 };
  const next = { id: LOWEST };
  for (const [operation, body, read] of [
    ["sendEntries", [entry, next], drain],
    ["sendDeliveries", [entry, next], drain],
    ["sendBatch", [entry, next, next], async (value: unknown) => value],
  ] as const) {
    let received: unknown;
    const result = await roundTrip("entries", operation, { body }, async (input) => {
      received = await read(requiredRecord(input, "resolver input").body);
      return noContent(input);
    });
    assert.equal(result.outcome, 204, operation);
    assert.deepEqual(
      received,
      operation === "sendBatch" ? [decoded, next, next] : [decoded, next],
      operation,
    );
  }
});

for (const contentType of ["application/json", "text/plain"]) {
  test(`a ${contentType} part selected among its media, a text part and a nested JSON part decode their int64 exactly`, async () => {
    let received: unknown;
    const inner = { entry: { id: LOWEST, ratio: 1.5 }, count: EXACT };
    const result = await roundTrip(
      "entries",
      "sendNestedForm",
      { body: { listed: { body: EXACT, contentType }, inner } },
      (input) => {
        received = requiredRecord(input, "resolver input").body;
        return noContent(input);
      },
    );
    assert.equal(result.outcome, 204);
    assert.deepEqual(received, { listed: EXACT, inner });
  });
}

for (const [media, items, expected] of [
  [
    "multipart/mixed",
    [{ id: EXACT, ratio: AMOUNT }, { id: LOWEST }],
    [{ id: EXACT, ratio: 12_345_678_901_234_567_000 }, { id: LOWEST }],
  ],
  ["application/jsonl", [{ id: EXACT }, { id: LOWEST }], [{ id: EXACT }, { id: LOWEST }]],
  ["application/json-seq", [{ id: EXACT }, { id: LOWEST }], [{ id: EXACT }, { id: LOWEST }]],
  [
    "text/event-stream",
    [{ data: { id: EXACT } }, { data: { id: LOWEST }, id: "2" }],
    [{ data: { id: EXACT } }, { data: { id: LOWEST }, id: "2" }],
  ],
] as const) {
  test(`a ${media} response encodes each item's int64 as its digits`, async () => {
    const result = await roundTrip("entries", "watchEntries", {}, (input) =>
      respondOf(input)({ match: 200, status: 200, contentType: media, body: items }),
    );
    assert.equal(result.outcome, 200);
    assert.equal(result.contentType, media);
    assert.deepEqual(await drain(result.data), expected);
  });
}
