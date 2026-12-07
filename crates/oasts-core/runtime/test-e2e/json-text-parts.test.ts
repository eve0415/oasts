// Drives generated clients against a real node:http server for an OpenAPI 3.2 response part whose
// schema admits a string and whose Encoding Object lists both `application/json` and `text/plain`.
// The part's own Content-Type then says how it parses (§4.15.4.1): `"abc"` under JSON is the string
// `abc`, and under text/plain it is the five characters with their quotes. The document is written
// inline so each operation isolates one place a part can sit: by name, by position, or streamed.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { register } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, beforeEach, test } from "node:test";
import { pathToFileURL } from "node:url";

import {
  createScriptedServer,
  requiredFunction,
  requiredRecord,
  type ExportedFunction,
  type ScriptedChunk,
} from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");
const BOUNDARY = "json-text-boundary";
const INSTANT = Date.UTC(2024, 0, 2, 3, 4, 5);

const OPENAPI = `openapi: 3.2.0
info:
  title: JSON or text parts
  version: 1.0.0
paths:
  /by-name:
    get:
      operationId: getByName
      responses:
        '200':
          description: One string part chosen by name.
          content:
            multipart/form-data:
              schema:
                type: object
                required:
                  - word
                properties:
                  word:
                    type: string
              encoding:
                word:
                  contentType: application/json, text/plain
  /by-position:
    get:
      operationId: getByPosition
      responses:
        '200':
          description: Two string parts chosen by position.
          content:
            multipart/mixed:
              schema:
                type: array
                prefixItems:
                  - type: string
                  - type: string
                items: false
              prefixEncoding:
                - contentType: application/json, text/plain
                - contentType: application/json, text/plain
  /stream:
    get:
      operationId: streamInstants
      responses:
        '200':
          description: Date-time parts as they arrive.
          content:
            multipart/mixed:
              itemSchema:
                type: string
                format: date-time
              itemEncoding:
                contentType: application/json, text/plain
`;

const PLAIN_CONFIG = `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated
artifacts:
  types: true
  client: true
validation:
  engine: "off"
  request: false
  response: false
  unchecked: allow
`;

const DATE_CONFIG = `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated-date
artifacts:
  types: true
  client: true
  validators: true
types:
  dateTime: date
validation:
  engine: generated
  request: true
  response: true
  unchecked: allow
`;

const harness = createScriptedServer();
const { routes, requests, scriptRoute } = harness;

let baseUrl: string;
let temporaryRoot: string;
let createTransport: ExportedFunction;
let getByName: ExportedFunction;
let getByPosition: ExportedFunction;

type DateClient = {
  readonly streamInstants: ExportedFunction;
  readonly createTransport: ExportedFunction;
};

// Generated on first use, so a generation failure for the streamed operation fails only the tests
// that stream, not the buffered ones that never touch this tree.
let dateClientPromise: Promise<DateClient> | undefined;

type Part = {
  readonly name?: string;
  readonly contentType?: string;
  readonly body: string;
};

function partBytes(part: Part): Buffer {
  const headers: string[] = [];
  if (part.name !== undefined) {
    headers.push(`Content-Disposition: form-data; name="${part.name}"`);
  }
  if (part.contentType !== undefined) {
    headers.push(`Content-Type: ${part.contentType}`);
  }
  const head = headers.length === 0 ? "" : `${headers.join("\r\n")}\r\n`;
  return Buffer.from(`--${BOUNDARY}\r\n${head}\r\n${part.body}\r\n`);
}

function closeBytes(): Buffer {
  return Buffer.from(`--${BOUNDARY}--\r\n`);
}

function scriptBuffered(url: string, subtype: string, parts: readonly Part[]): void {
  scriptRoute("GET", url, {
    status: 200,
    headers: [["Content-Type", `multipart/${subtype}; boundary=${BOUNDARY}`]],
    body: Buffer.concat([...parts.map(partBytes), closeBytes()]),
  });
}

function scriptStreamed(url: string, parts: readonly Part[]): void {
  const chunks: ScriptedChunk[] = [
    ...parts.map((part): ScriptedChunk => ({ bytes: partBytes(part) })),
    { bytes: closeBytes() },
  ];
  scriptRoute("GET", url, {
    status: 200,
    headers: [["Content-Type", `multipart/mixed; boundary=${BOUNDARY}`]],
    chunks,
  });
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return typeof value === "object" && value !== null && Symbol.asyncIterator in value;
}

function asyncIterable(value: unknown): AsyncIterable<unknown> {
  assert.ok(isAsyncIterable(value), "a streamed multipart response resolves an async iterable");
  return value;
}

async function drain(
  events: AsyncIterable<unknown>,
): Promise<{ readonly items: unknown[]; readonly failure: unknown }> {
  const items: unknown[] = [];
  try {
    for await (const event of events) {
      items.push(event);
    }
  } catch (failure) {
    return { items, failure };
  }
  return { items, failure: undefined };
}

async function load(root: string, file: string): Promise<unknown> {
  return import(pathToFileURL(path.join(root, file)).href);
}

async function dateClient(): Promise<DateClient> {
  assert.ok(dateClientPromise !== undefined, "the date client is generated before the tests");
  return dateClientPromise;
}

async function generateDateClient(): Promise<DateClient> {
  execFileSync(binary, ["generate", "--config", "oasts-date.yaml"], {
    cwd: temporaryRoot,
    stdio: "pipe",
  });
  const dateRoot = path.join(temporaryRoot, "generated-date");
  return {
    streamInstants: requiredFunction(
      await load(dateRoot, "client/operations/streaminstants.ts"),
      "streamInstants",
    ),
    createTransport: requiredFunction(
      await load(dateRoot, "runtime/transport.ts"),
      "createTransport",
    ),
  };
}

before(async () => {
  await access(binary, constants.X_OK);
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-json-text-parts-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  await writeFile(path.join(temporaryRoot, "openapi.yaml"), OPENAPI);
  await writeFile(path.join(temporaryRoot, "oasts.yaml"), PLAIN_CONFIG);
  await writeFile(path.join(temporaryRoot, "oasts-date.yaml"), DATE_CONFIG);
  execFileSync(binary, ["generate", "--config", "oasts.yaml"], {
    cwd: temporaryRoot,
    stdio: "pipe",
  });
  const plainRoot = path.join(temporaryRoot, "generated");

  register(new URL("./resolve-generated.mjs", import.meta.url), {
    data: { generatedRootUrl: pathToFileURL(temporaryRoot).href },
  });
  getByName = requiredFunction(
    await load(plainRoot, "client/operations/getbyname.ts"),
    "getByName",
  );
  getByPosition = requiredFunction(
    await load(plainRoot, "client/operations/getbyposition.ts"),
    "getByPosition",
  );
  createTransport = requiredFunction(
    await load(plainRoot, "runtime/transport.ts"),
    "createTransport",
  );
  // Generated and imported here, while this suite's root is the one the resolve hook holds, and awaited without failing the hook, so a refused generation fails only the tests that stream dates.
  const date = generateDateClient();
  await date.catch(() => undefined);
  dateClientPromise = date;
  baseUrl = await harness.start();
});

beforeEach(() => {
  routes.clear();
  requests.length = 0;
});

after(async () => {
  await harness.stop();
  await rm(temporaryRoot, { recursive: true, force: true });
});

test("a part by name decodes by its own Content-Type: JSON parses, text/plain keeps its quotes", async () => {
  const transport = createTransport({ baseUrl });
  const cases = [
    { label: "application/json", part: { contentType: "application/json" }, expected: "abc" },
    { label: "text/plain", part: { contentType: "text/plain" }, expected: '"abc"' },
    { label: "no Content-Type", part: {}, expected: '"abc"' },
  ] as const;

  for (const { label, part, expected } of cases) {
    scriptBuffered("/by-name", "form-data", [{ name: "word", body: '"abc"', ...part }]);
    const result = requiredRecord(await getByName(transport, {}), `${label} result`);
    assert.equal(result.outcome, 200, label);
    assert.deepEqual(result.data, { word: expected }, label);
  }
});

test("a part by name under a Content-Type the encoding does not list fails with response-decode", async () => {
  scriptBuffered("/by-name", "form-data", [
    { name: "word", contentType: "application/xml", body: "<word>abc</word>" },
  ]);

  const result = requiredRecord(await getByName(createTransport({ baseUrl }), {}), "xml result");

  assert.equal(result.ok, false);
  assert.equal(result.outcome, "response-decode");
});

test("parts by position decode by their own Content-Type, so one body yields the unquoted and the quoted string", async () => {
  scriptBuffered("/by-position", "mixed", [
    { contentType: "application/json", body: '"a"' },
    { contentType: "text/plain", body: '"a"' },
  ]);

  const result = requiredRecord(
    await getByPosition(createTransport({ baseUrl }), {}),
    "by-position result",
  );

  assert.equal(result.outcome, 200);
  assert.deepEqual(result.data, ["a", '"a"']);
});

test("streamed date-time parts convert to Dates whether they arrive as JSON or as text", async () => {
  scriptStreamed("/stream", [
    { contentType: "application/json", body: '"2024-01-02T03:04:05Z"' },
    { contentType: "text/plain", body: "2024-01-02T03:04:05Z" },
  ]);

  const client = await dateClient();

  const result = requiredRecord(
    await client.streamInstants(client.createTransport({ baseUrl }), {}),
    "stream result",
  );
  assert.equal(result.ok, true);
  const { items, failure } = await drain(asyncIterable(result.data));

  assert.equal(failure, undefined);
  assert.deepEqual(items, [new Date(INSTANT), new Date(INSTANT)]);
});

test("a streamed part that is not a date-time fails the iteration after the parts before it", async () => {
  const notDateTimes = [
    { label: "a JSON string", part: { contentType: "application/json", body: '"nope"' } },
    { label: "a text part", part: { contentType: "text/plain", body: "nope" } },
  ] as const;

  const client = await dateClient();

  for (const { label, part } of notDateTimes) {
    scriptStreamed("/stream", [
      { contentType: "application/json", body: '"2024-01-02T03:04:05Z"' },
      part,
    ]);
    const result = requiredRecord(
      await client.streamInstants(client.createTransport({ baseUrl }), {}),
      `${label} result`,
    );
    assert.equal(result.ok, true, label);
    const { items, failure } = await drain(asyncIterable(result.data));

    assert.deepEqual(items, [new Date(INSTANT)], label);
    const sequenceFailure = requiredRecord(failure, `${label} failure`);
    assert.equal(sequenceFailure.kind, "sequence", label);
    assert.equal(sequenceFailure.itemsYielded, 1, label);
  }
});
