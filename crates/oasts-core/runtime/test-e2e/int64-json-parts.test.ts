// Under `types.integer: bigint`, a JSON part or sequence item that carries an int64 crosses the wire by its exact digits: sent as `9007199254740993`, never `9007199254740992`, and received as the bigint those digits spell while a `type: number` sibling keeps rounding as a number.
// The positions are multipart parts by name, by position, streamed and nested, JSON Lines, JSON text sequence and server-sent events, and an SSE text event that types its `id` as an int64.
// A request that hands a number where the schema has an int64 never leaves the client.
//
// Generated modules cross the dynamic-import boundary as `unknown` and are narrowed with the harness guards, so no generated symbol is imported at type-check time.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, cp, mkdtemp, rm, symlink } from "node:fs/promises";
import type { ModuleHooks } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { pathToFileURL } from "node:url";

import {
  registerGeneratedTsResolution,
  requiredFunction,
  requiredRecord,
  type ExportedFunction,
} from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");
const fixtureSource = path.join(repoRoot, "fixtures/int64-transform-3.2");
const BASE_URL = "https://int64.example.test";
const BOUNDARY = "int64-json-boundary";

const ENTRY_TEXT = '{"id":9007199254740993,"ratio":12345678901234567890}';
const NEXT_TEXT = '{"id":-9223372036854775808,"ratio":1.5}';
const ENTRY = { id: 9007199254740993n, ratio: 12345678901234567000 };
const NEXT = { id: -9223372036854775808n, ratio: 1.5 };
const SENT_TEXT = '{"id":9007199254740993}';
const SENT = { id: 9007199254740993n };

const VARIANTS = [
  { key: "off", directory: "generated" },
  { key: "validated", directory: "generated-validated" },
] as const;
type Variant = (typeof VARIANTS)[number]["key"];

const OPERATIONS = [
  ["readLedger", "readledger"],
  ["readBatch", "readbatch"],
  ["watchEntries", "watchentries"],
  ["sendBatch", "sendbatch"],
  ["sendEntries", "sendentries"],
  ["sendDeliveries", "senddeliveries"],
  ["sendNotices", "sendnotices"],
  ["sendPings", "sendpings"],
  ["sendForm", "sendform"],
] as const;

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
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-int64-json-parts-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  generatedHooks = registerGeneratedTsResolution(pathToFileURL(temporaryRoot).href);
  const fixtureRoot = path.join(temporaryRoot, "fixture");
  await cp(fixtureSource, fixtureRoot, { recursive: true });
  for (const { directory } of VARIANTS) {
    await rm(path.join(fixtureRoot, directory), { recursive: true, force: true });
  }
  execFileSync(binary, ["generate", "--config", "oasts.yaml"], { cwd: fixtureRoot, stdio: "pipe" });
  execFileSync(binary, ["generate", "--config", "oasts-validated.yaml"], {
    cwd: fixtureRoot,
    stdio: "pipe",
  });
  for (const { key, directory } of VARIANTS) {
    const load = async (file: string): Promise<unknown> =>
      import(pathToFileURL(path.join(fixtureRoot, directory, file)).href);
    loaded.set(
      `${key}.transport`,
      requiredFunction(await load("runtime/transport.ts"), "createTransport"),
    );
    for (const [name, file] of OPERATIONS) {
      loaded.set(
        `${key}.${name}`,
        requiredFunction(await load(`client/operations/${file}.ts`), name),
      );
    }
  }
});

after(async () => {
  generatedHooks?.deregister();
  await rm(temporaryRoot, { recursive: true, force: true });
});

type Sent = {
  readonly method: string;
  readonly url: string;
  readonly contentType: string | null;
  readonly text: string;
};

// A `fetch` that records every request's bytes and answers each with `respond()`.
function fakeFetch(respond: () => Response): {
  readonly fetch: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;
  readonly sent: Sent[];
} {
  const sent: Sent[] = [];
  return {
    sent,
    fetch: async (input, init) => {
      const request = new Request(input, init);
      sent.push({
        method: request.method,
        url: request.url,
        contentType: request.headers.get("content-type"),
        text: await request.text(),
      });
      return respond();
    },
  };
}

function noContent(): Response {
  return new Response(null, { status: 204 });
}

async function call(
  variant: Variant,
  operation: string,
  input: unknown,
  respond: () => Response,
): Promise<{ readonly result: Readonly<Record<string, unknown>>; readonly sent: Sent[] }> {
  const { fetch, sent } = fakeFetch(respond);
  const transport = exported(`${variant}.transport`)({ baseUrl: BASE_URL, fetch });
  const result = requiredRecord(
    await exported(`${variant}.${operation}`)(transport, input),
    `${operation} result`,
  );
  return { result, sent };
}

type Part = {
  readonly name?: string;
  readonly contentType: string;
  readonly body: string;
};

function multipart(media: string, parts: readonly Part[]): Response {
  const body = parts
    .map(({ name, contentType, body: text }) => {
      const disposition =
        name === undefined ? "" : `Content-Disposition: form-data; name="${name}"\r\n`;
      return `--${BOUNDARY}\r\n${disposition}Content-Type: ${contentType}\r\n\r\n${text}\r\n`;
    })
    .join("");
  return new Response(`${body}--${BOUNDARY}--\r\n`, {
    headers: { "Content-Type": `${media}; boundary=${BOUNDARY}` },
  });
}

function textResponse(media: string, text: string): Response {
  return new Response(text, { headers: { "Content-Type": media } });
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return typeof value === "object" && value !== null && Symbol.asyncIterator in value;
}

async function drain(data: unknown): Promise<unknown[]> {
  assert.ok(isAsyncIterable(data), "a streamed response resolves an async iterable");
  const items: unknown[] = [];
  for await (const item of data) {
    items.push(item);
  }
  return items;
}

type WirePart = {
  readonly name: string | undefined;
  readonly contentType: string | undefined;
  readonly body: string;
};

// The parts of a multipart request body, each with its form-data name, media type and exact text.
function partsOf(contentType: string | null, text: string): WirePart[] {
  assert.ok(contentType !== null, "a multipart request carries a Content-Type");
  const boundary = /boundary=("?)([^";]+)\1/u.exec(contentType)?.[2];
  assert.ok(boundary !== undefined, `no boundary in ${contentType}`);
  const delimiter = `--${boundary}`;
  const closing = text.lastIndexOf(`${delimiter}--`);
  assert.ok(closing >= 0, "the body ends with the closing delimiter");
  return text
    .slice(0, closing)
    .split(`${delimiter}\r\n`)
    .slice(1)
    .map((chunk) => {
      const split = chunk.indexOf("\r\n\r\n");
      assert.ok(split >= 0, `a part has headers and a body: ${chunk}`);
      const headers = chunk.slice(0, split);
      const body = chunk.slice(split + 4).replace(/\r\n$/u, "");
      return {
        name: /name="([^"]*)"/u.exec(headers)?.[1],
        contentType: /^content-type: (.*)$/imu.exec(headers)?.[1],
        body,
      };
    });
}

function partTypeHeader(part: WirePart): string {
  assert.ok(part.contentType !== undefined, `part ${String(part.name)} carries a Content-Type`);
  return part.contentType;
}

for (const { key: variant } of VARIANTS) {
  test(`${variant}: a multipart response by name decodes its JSON part with the int64 exact and the number sibling rounded`, async () => {
    const { result } = await call(variant, "readLedger", {}, () =>
      multipart("multipart/form-data", [
        { name: "entry", contentType: "application/json", body: ENTRY_TEXT },
        { name: "count", contentType: "text/plain", body: "9007199254740993" },
      ]),
    );
    assert.equal(result.outcome, 200);
    assert.deepEqual(result.data, { entry: ENTRY, count: 9007199254740993n });
  });

  test(`${variant}: a multipart response by position decodes its JSON parts, the prefix and the rest alike`, async () => {
    const { result } = await call(variant, "readBatch", {}, () =>
      multipart("multipart/mixed", [
        { contentType: "application/json", body: ENTRY_TEXT },
        { contentType: "application/json", body: ENTRY_TEXT },
        { contentType: "application/json", body: NEXT_TEXT },
      ]),
    );
    assert.equal(result.outcome, 200);
    assert.deepEqual(result.data, [ENTRY, ENTRY, NEXT]);
  });

  const streams = [
    [
      "multipart stream",
      "multipart/mixed",
      () =>
        multipart("multipart/mixed", [
          { contentType: "application/json", body: ENTRY_TEXT },
          { contentType: "application/json", body: NEXT_TEXT },
        ]),
      [ENTRY, NEXT],
    ],
    [
      "JSON Lines",
      "application/jsonl",
      () => textResponse("application/jsonl", `${ENTRY_TEXT}\n${NEXT_TEXT}\n`),
      [ENTRY, NEXT],
    ],
    [
      "JSON text sequence",
      "application/json-seq",
      () => textResponse("application/json-seq", `\u001e${ENTRY_TEXT}\n\u001e${NEXT_TEXT}\n`),
      [ENTRY, NEXT],
    ],
    [
      "server-sent events",
      "text/event-stream",
      () => textResponse("text/event-stream", `data: ${ENTRY_TEXT}\n\ndata: ${NEXT_TEXT}\n\n`),
      [{ data: ENTRY }, { data: NEXT }],
    ],
  ] as const;
  for (const [label, media, respond, expected] of streams) {
    test(`${variant}: ${label} yield each JSON item with the int64 exact and the number sibling rounded`, async () => {
      const { result } = await call(variant, "watchEntries", {}, respond);
      assert.equal(result.outcome, 200);
      assert.equal(result.contentType, media);
      assert.deepEqual(await drain(result.data), expected);
    });
  }

  test(`${variant}: positional request parts send the int64 digits`, async () => {
    const { result, sent } = await call(
      variant,
      "sendBatch",
      { body: [SENT, SENT, SENT] },
      noContent,
    );
    assert.equal(result.outcome, 204);
    assert.equal(sent.length, 1);
    const [request] = sent;
    assert.ok(request !== undefined);
    assert.deepEqual(
      partsOf(request.contentType, request.text).map(({ contentType, body }) => ({
        contentType,
        body,
      })),
      [
        { contentType: "application/json", body: SENT_TEXT },
        { contentType: "application/json", body: SENT_TEXT },
        { contentType: "application/json", body: SENT_TEXT },
      ],
    );
  });

  test(`${variant}: JSON Lines request items send the int64 digits`, async () => {
    const { result, sent } = await call(variant, "sendEntries", { body: [SENT, SENT] }, noContent);
    assert.equal(result.outcome, 204);
    assert.deepEqual(
      sent.map(({ method, contentType, text }) => ({ method, contentType, text })),
      [{ method: "POST", contentType: "application/jsonl", text: `${SENT_TEXT}\n${SENT_TEXT}\n` }],
    );
  });

  test(`${variant}: multipart stream request parts send the int64 digits`, async () => {
    const { result, sent } = await call(
      variant,
      "sendDeliveries",
      { body: [SENT, SENT] },
      noContent,
    );
    assert.equal(result.outcome, 204);
    assert.equal(sent.length, 1);
    const [request] = sent;
    assert.ok(request !== undefined);
    assert.deepEqual(
      partsOf(request.contentType, request.text).map(({ contentType, body }) => ({
        contentType,
        body,
      })),
      [
        { contentType: "application/json", body: SENT_TEXT },
        { contentType: "application/json", body: SENT_TEXT },
      ],
    );
  });

  test(`${variant}: SSE JSON request events send the int64 digits in data`, async () => {
    const { result, sent } = await call(
      variant,
      "sendNotices",
      { body: [{ data: SENT }, { data: SENT }] },
      noContent,
    );
    assert.equal(result.outcome, 204);
    assert.deepEqual(
      sent.map(({ contentType, text }) => ({ contentType, text })),
      [
        {
          contentType: "text/event-stream",
          text: `data: ${SENT_TEXT}\n\ndata: ${SENT_TEXT}\n\n`,
        },
      ],
    );
  });

  test(`${variant}: an SSE text request event sends its int64 id as digits`, async () => {
    const { result, sent } = await call(
      variant,
      "sendPings",
      { body: [{ data: "ping", id: 9007199254740993n }] },
      noContent,
    );
    assert.equal(result.outcome, 204);
    assert.deepEqual(
      sent.map(({ contentType, text }) => ({ contentType, text })),
      [{ contentType: "text/event-stream", text: "id: 9007199254740993\ndata: ping\n\n" }],
    );
  });

  test(`${variant}: a form sends a by-value int64 as text, a listed field and a nested part by their media`, async () => {
    const { result, sent } = await call(
      variant,
      "sendForm",
      {
        body: {
          ref: 9007199254740993n,
          listed: { body: SENT, contentType: "application/json" },
          inner: { entry: SENT, count: 9007199254740993n },
        },
      },
      noContent,
    );
    assert.equal(result.outcome, 204);
    assert.equal(sent.length, 1);
    const [request] = sent;
    assert.ok(request !== undefined);
    const parts = partsOf(request.contentType, request.text);
    assert.deepEqual(
      parts.map(({ name, contentType, body }) => ({
        name,
        contentType: name === "inner" ? "multipart/form-data" : contentType,
        body: name === "inner" ? "" : body,
      })),
      [
        { name: "ref", contentType: "text/plain", body: "9007199254740993" },
        { name: "listed", contentType: "application/json", body: SENT_TEXT },
        { name: "inner", contentType: "multipart/form-data", body: "" },
      ],
    );
    const inner = parts.find(({ name }) => name === "inner");
    assert.ok(inner !== undefined);
    assert.deepEqual(partsOf(partTypeHeader(inner), inner.body), [
      { name: "entry", contentType: "application/json", body: SENT_TEXT },
      { name: "count", contentType: "text/plain", body: "9007199254740993" },
    ]);
  });

  test(`${variant}: a form sends a by-value object as JSON and a listed int64 as text`, async () => {
    const { result, sent } = await call(
      variant,
      "sendForm",
      {
        body: {
          ref: SENT,
          listed: { body: 9007199254740993n, contentType: "text/plain" },
        },
      },
      noContent,
    );
    assert.equal(result.outcome, 204);
    const [request] = sent;
    assert.ok(request !== undefined);
    assert.deepEqual(partsOf(request.contentType, request.text), [
      { name: "ref", contentType: "application/json", body: SENT_TEXT },
      { name: "listed", contentType: "text/plain", body: "9007199254740993" },
    ]);
  });
}

// The cause chain of a stream failure carries the transform error the item codec threw.
function causedByTransformError(failure: unknown): boolean {
  let cause = failure;
  while (typeof cause === "object" && cause !== null) {
    if (cause instanceof Error && cause.name === "TransformError") {
      return true;
    }
    cause = "cause" in cause ? cause.cause : undefined;
  }
  return false;
}

// A number where the schema has an int64 cannot take the exact-digits path and nothing is sent.
// With validation on, the generated validator refuses it first, which another suite covers.
for (const [label, operation, input] of [
  ["a positional part", "sendBatch", { body: [{ id: 5 }] }],
  [
    "a by-name part",
    "sendForm",
    { body: { listed: { body: { id: 5 }, contentType: "application/json" } } },
  ],
  ["a nested part", "sendForm", { body: { inner: { entry: { id: 5 } } } }],
] as const) {
  test(`off: a buffered request with a number in ${label} where the schema has an int64 is request-transform and sends nothing`, async () => {
    const { result, sent } = await call("off", operation, input, noContent);
    assert.equal(result.outcome, "request-transform");
    assert.deepEqual(sent, []);
  });
}

for (const [label, operation, input] of [
  ["a JSON Lines item", "sendEntries", { body: [{ id: 5 }] }],
  ["a multipart stream part", "sendDeliveries", { body: [{ id: 5 }] }],
  ["an SSE JSON event", "sendNotices", { body: [{ data: { id: 5 } }] }],
] as const) {
  test(`off: a streamed request with a number in ${label} where the schema has an int64 errors the body as a network failure`, async () => {
    const { result, sent } = await call("off", operation, input, noContent);
    assert.equal(result.outcome, "network");
    assert.ok(causedByTransformError(result.cause), "the failure carries a TransformError");
    assert.deepEqual(sent, []);
  });
}
