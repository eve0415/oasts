// A `multipart/form-data` part whose schema admits only objects or arrays (perhaps null), or both a value with a text form and an object or array, is planned by its value.
// Where no `contentType` is declared, an object or array travels as `application/json` and a string, number or boolean as `text/plain`, on the request and on the response, in every OpenAPI version.
// A response part is read under its own Content-Type, which a 3.2 Encoding Object restricts to the media it lists plus `application/json`, and a 3.2 multipart stream plans each of its parts the same way.
// A request part admitting only objects whose Encoding Object declares `text/plain` is sent as `application/json`, and the MSW handler still reads one labelled `text/plain` as JSON.
// A part admitting a number and an object that lists only text media admits `application/json` beside them, so its caller names JSON for an object.
// A union admitting only an object or a list that lists text beside another media type is sent as JSON under that other media type, as an object is.
// One 3.2 and one 3.0 document carry every operation, generated once per version for the client and once for the MSW handlers.
//
// Generated modules cross the dynamic-import boundary as `unknown` and are narrowed with the harness guards, so no generated symbol is imported at type-check time.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { registerHooks, type ModuleHooks } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, beforeEach, test } from "node:test";
import { pathToFileURL } from "node:url";

import { getResponse, RequestHandler } from "msw";

import {
  createScriptedServer,
  requestHeader,
  requiredFunction,
  requiredRecord,
  type CapturedRequest,
  type ExportedFunction,
} from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");
const BOUNDARY = "by-value-boundary";
const MSW_BASE = "https://parts.test";

type Version = "3.2" | "3.0";

const VERSIONS = ["3.2", "3.0"] as const satisfies Version[];

const NULLABLE_OBJECT: Readonly<Record<Version, string>> = {
  "3.2": `
                    oneOf:
                      - $ref: '#/components/schemas/Obj'
                      - type: 'null'`,
  "3.0": `
                    allOf:
                      - $ref: '#/components/schemas/Obj'
                    nullable: true`,
};

const OPENAPI_VERSION: Readonly<Record<Version, string>> = { "3.2": "3.2.0", "3.0": "3.0.4" };

function partProperties(version: Version, indent: string): string {
  return `${indent}nullableObject:${NULLABLE_OBJECT[version].replaceAll("\n    ", `\n${indent}`)}
${indent}objectOrList:
${indent}  anyOf:
${indent}    - type: object
${indent}      properties:
${indent}        a:
${indent}          type: integer
${indent}    - type: array
${indent}      items:
${indent}        type: integer
${indent}mixed:
${indent}  anyOf:
${indent}    - type: integer
${indent}    - $ref: '#/components/schemas/Obj'`;
}

const RECEIVE_ENCODING = `
              encoding:
                listed:
                  contentType: text/plain, text/csv`;

const RECEIVE_EXTRA_PROPERTIES = `
                  listed:
                    anyOf:
                      - type: integer
                      - $ref: '#/components/schemas/Obj'
                  typeless:
                    enum:
                      - 1
                      - a: 1`;

// A request part admitting only objects, declared as text, which has no form for them, one admitting a number or an object, listed under text media only, and one admitting only an object or a list, listed under text and image media.
const SEND_META = `
                meta:
                  type: object
                  properties:
                    a:
                      type: string
                texts:
                  anyOf:
                    - type: integer
                    - $ref: '#/components/schemas/Obj'
                pictured:
                  $ref: '#/components/schemas/ObjOrList'
            encoding:
              meta:
                contentType: text/plain
              texts:
                contentType: text/plain, text/csv
              pictured:
                contentType: text/plain, image/png`;

const STREAM_PATH = `
  /stream:
    get:
      operationId: streamParts
      responses:
        '200':
          description: Streamed.
          content:
            multipart/mixed:
              itemSchema:
                anyOf:
                  - type: integer
                  - $ref: '#/components/schemas/Obj'
  /stream-meta:
    get:
      operationId: streamMeta
      responses:
        '200':
          description: Streamed objects declared as text.
          content:
            multipart/mixed:
              itemSchema:
                $ref: '#/components/schemas/Obj'
              itemEncoding:
                contentType: text/plain
  /stream-listed:
    get:
      operationId: streamListed
      responses:
        '200':
          description: Streamed numbers and objects listed under text and image media.
          content:
            multipart/mixed:
              itemSchema:
                anyOf:
                  - type: integer
                  - $ref: '#/components/schemas/Obj'
              itemEncoding:
                contentType: text/plain, image/png
  /stream-pictured:
    get:
      operationId: streamPictured
      responses:
        '200':
          description: Streamed objects and lists listed under text and image media.
          content:
            multipart/mixed:
              itemSchema:
                $ref: '#/components/schemas/ObjOrList'
              itemEncoding:
                contentType: text/plain, image/png`;

function document(version: Version): string {
  return `openapi: ${OPENAPI_VERSION[version]}
info:
  title: Parts planned by value
  version: 1.0.0
paths:
  /send:
    post:
      operationId: sendParts
      requestBody:
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
${partProperties(version, "                ")}${SEND_META}
      responses:
        '204':
          description: Sent.
  /receive:
    get:
      operationId: receiveParts
      responses:
        '200':
          description: Received.
          content:
            multipart/form-data:
              schema:
                type: object
                properties:
${partProperties(version, "                  ")}${version === "3.2" ? RECEIVE_EXTRA_PROPERTIES + RECEIVE_ENCODING + STREAM_PATH : ""}
components:
  schemas:
    Obj:
      type: object
      properties:
        a:
          type: integer
    ObjOrList:
      anyOf:
        - $ref: '#/components/schemas/Obj'
        - type: array
          items:
            type: integer
`;
}

const CLIENT_CONFIG = `schemaVersion: 1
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

const MSW_CONFIG = `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated-msw
artifacts:
  types: true
  msw: true
`;

type Operations = {
  readonly createTransport: ExportedFunction;
  readonly sendParts: ExportedFunction;
  readonly receiveParts: ExportedFunction;
  readonly sendPartsHandler: ExportedFunction;
  readonly stream: StreamOperations | undefined;
};

type StreamOperations = {
  readonly streamParts: ExportedFunction;
  readonly streamPartsHandler: ExportedFunction;
  readonly streamMeta: ExportedFunction;
  readonly streamMetaHandler: ExportedFunction;
  readonly streamListed: ExportedFunction;
  readonly streamListedHandler: ExportedFunction;
  readonly streamPictured: ExportedFunction;
  readonly streamPicturedHandler: ExportedFunction;
};

const harness = createScriptedServer();
const { routes, requests, scriptRoute } = harness;
const operations = new Map<Version, Operations>();

let baseUrl: string;
let temporaryRoot: string;

function operationsFor(version: Version): Operations {
  const found = operations.get(version);
  assert.ok(found !== undefined, `the ${version} client is generated before the tests`);
  return found;
}

function streamOperations(): StreamOperations {
  const { stream } = operationsFor("3.2");
  assert.ok(stream !== undefined, "the 3.2 document declares the stream operation");
  return stream;
}

async function load(file: string): Promise<unknown> {
  return import(pathToFileURL(path.join(temporaryRoot, file)).href);
}

let generatedHooks: ModuleHooks | undefined;

// Generated modules import their siblings as `.js` while the files are `.ts`.
// `resolve-generated.mjs` keeps one module-level root that every suite registering it overwrites, so a suite that is not the last to register in a shared process loses its imports.
// An in-thread hook closes over this suite's own root instead.
function registerGeneratedTsResolution(rootUrl: string): ModuleHooks {
  const prefix = `${rootUrl}/`;
  return registerHooks({
    resolve(specifier, context, nextResolve) {
      const { parentURL } = context;
      const isGeneratedRelativeJs =
        parentURL !== undefined &&
        parentURL.startsWith(prefix) &&
        (specifier.startsWith("./") || specifier.startsWith("../")) &&
        specifier.endsWith(".js");
      if (!isGeneratedRelativeJs) {
        return nextResolve(specifier, context);
      }
      try {
        return nextResolve(specifier, context);
      } catch (originalError) {
        const typescriptSpecifier = `${specifier.slice(0, -3)}.ts`;
        if (!new URL(typescriptSpecifier, parentURL).href.startsWith(prefix)) {
          throw originalError;
        }
        try {
          return nextResolve(typescriptSpecifier, context);
        } catch {
          throw originalError;
        }
      }
    },
  });
}

before(async () => {
  await access(binary, constants.X_OK);
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-by-value-parts-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  generatedHooks = registerGeneratedTsResolution(pathToFileURL(temporaryRoot).href);
  for (const version of VERSIONS) {
    const root = path.join(temporaryRoot, `v${version}`);
    await mkdir(root);
    await writeFile(path.join(root, "openapi.yaml"), document(version));
    await writeFile(path.join(root, "oasts.yaml"), CLIENT_CONFIG);
    await writeFile(path.join(root, "oasts-msw.yaml"), MSW_CONFIG);
    for (const config of ["oasts.yaml", "oasts-msw.yaml"]) {
      execFileSync(binary, ["generate", "--config", config], { cwd: root, stdio: "pipe" });
    }
    const client = `v${version}/generated/client/operations`;
    operations.set(version, {
      createTransport: requiredFunction(
        await load(`v${version}/generated/runtime/transport.ts`),
        "createTransport",
      ),
      sendParts: requiredFunction(await load(`${client}/sendparts.ts`), "sendParts"),
      receiveParts: requiredFunction(await load(`${client}/receiveparts.ts`), "receiveParts"),
      sendPartsHandler: requiredFunction(
        await load(`v${version}/generated-msw/msw/handlers/sendparts.ts`),
        "sendPartsHandler",
      ),
      stream:
        version === "3.2"
          ? {
              streamParts: requiredFunction(await load(`${client}/streamparts.ts`), "streamParts"),
              streamPartsHandler: requiredFunction(
                await load(`v${version}/generated-msw/msw/handlers/streamparts.ts`),
                "streamPartsHandler",
              ),
              streamMeta: requiredFunction(await load(`${client}/streammeta.ts`), "streamMeta"),
              streamMetaHandler: requiredFunction(
                await load(`v${version}/generated-msw/msw/handlers/streammeta.ts`),
                "streamMetaHandler",
              ),
              streamListed: requiredFunction(
                await load(`${client}/streamlisted.ts`),
                "streamListed",
              ),
              streamListedHandler: requiredFunction(
                await load(`v${version}/generated-msw/msw/handlers/streamlisted.ts`),
                "streamListedHandler",
              ),
              streamPictured: requiredFunction(
                await load(`${client}/streampictured.ts`),
                "streamPictured",
              ),
              streamPicturedHandler: requiredFunction(
                await load(`v${version}/generated-msw/msw/handlers/streampictured.ts`),
                "streamPicturedHandler",
              ),
            }
          : undefined,
    });
  }
  baseUrl = await harness.start();
});

beforeEach(() => {
  routes.clear();
  requests.length = 0;
});

after(async () => {
  generatedHooks?.deregister();
  await harness.stop();
  await rm(temporaryRoot, { recursive: true, force: true });
});

type ParsedPart = {
  readonly name: string | undefined;
  readonly contentType: string | undefined;
  readonly body: string;
};

function headerValue(lines: readonly string[], name: string): string | undefined {
  const prefix = `${name.toLowerCase()}:`;
  const line = lines.find((candidate) => candidate.toLowerCase().startsWith(prefix));
  return line?.slice(prefix.length).trim();
}

function partName(disposition: string | undefined): string | undefined {
  return disposition === undefined ? undefined : /\bname="([^"]*)"/u.exec(disposition)?.[1];
}

// Splits a recorded multipart request into its parts, which the harness leaves as raw bytes.
function parseParts(request: CapturedRequest): ParsedPart[] {
  const contentType = requestHeader(request, "content-type");
  assert.ok(contentType !== undefined, "the request carries a Content-Type");
  const boundary = /boundary=("?)([^";]+)\1/u.exec(contentType)?.[2];
  assert.ok(boundary !== undefined, "the request Content-Type names a boundary");
  assert.ok(contentType.startsWith("multipart/form-data;"), contentType);
  const text = request.body.toString("utf8");
  const segments = text.split(`--${boundary}`);
  assert.equal(segments.shift(), "", "the body opens with the first delimiter");
  assert.equal(segments.pop(), "--", "the body closes with the close delimiter");
  return segments.map((segment) => {
    assert.ok(
      segment.startsWith("\r\n") && segment.endsWith("\r\n"),
      "a part sits on its own lines",
    );
    const inner = segment.slice(2, -2);
    const split = inner.indexOf("\r\n\r\n");
    assert.notEqual(split, -1, "a part separates its headers from its body");
    const lines = inner.slice(0, split).split("\r\n");
    return {
      name: partName(headerValue(lines, "content-disposition")),
      contentType: headerValue(lines, "content-type"),
      body: inner.slice(split + 4),
    };
  });
}

type ScriptedPart = {
  readonly name: string;
  readonly contentType: string | undefined;
  readonly body: string;
};

function scriptReceive(parts: readonly ScriptedPart[]): void {
  const body = parts.map((part) => {
    const contentType =
      part.contentType === undefined ? "" : `Content-Type: ${part.contentType}\r\n`;
    return `--${BOUNDARY}\r\nContent-Disposition: form-data; name="${part.name}"\r\n${contentType}\r\n${part.body}\r\n`;
  });
  scriptRoute("GET", "/receive", {
    status: 200,
    headers: [["Content-Type", `multipart/form-data; boundary=${BOUNDARY}`]],
    body: Buffer.from(`${body.join("")}--${BOUNDARY}--\r\n`),
  });
}

const SENT = { nullableObject: { a: 1 }, objectOrList: [1, 2] } as const;

for (const version of VERSIONS) {
  test(`${version}: the client sends an object part and a list part as application/json`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    scriptRoute("POST", "/send", { status: 204 });

    const result = requiredRecord(
      await sendParts(createTransport({ baseUrl }), { body: SENT }),
      "sendParts result",
    );

    assert.equal(result.outcome, 204);
    assert.equal(requests.length, 1);
    assert.deepEqual(parseParts(harness.requiredRequest(0)), [
      { name: "nullableObject", contentType: "application/json", body: '{"a":1}' },
      { name: "objectOrList", contentType: "application/json", body: "[1,2]" },
    ]);
  });

  test(`${version}: the client decodes object, list and null parts labelled application/json`, async () => {
    const { createTransport, receiveParts } = operationsFor(version);
    const transport = createTransport({ baseUrl });

    scriptReceive([
      { name: "nullableObject", contentType: "application/json", body: '{"a":1}' },
      { name: "objectOrList", contentType: "application/json", body: "[1,2]" },
    ]);
    const decoded = requiredRecord(await receiveParts(transport, {}), "receiveParts result");
    assert.equal(decoded.outcome, 200);
    assert.deepEqual(decoded.data, { nullableObject: { a: 1 }, objectOrList: [1, 2] });

    scriptReceive([{ name: "nullableObject", contentType: "application/json", body: "null" }]);
    const nulled = requiredRecord(await receiveParts(transport, {}), "null receiveParts result");
    assert.equal(nulled.outcome, 200);
    assert.deepEqual(nulled.data, { nullableObject: null });
  });

  test(`${version}: the generated MSW handler resolves the client's parts to decoded values`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    const bodies: unknown[] = [];
    const handler = recordingSendHandler(version, bodies);

    const result = await sendParts(createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) }), {
      body: SENT,
    });

    assert.equal(requiredRecord(result, "sendParts result").outcome, 204);
    assert.deepEqual(bodies, [{ nullableObject: { a: 1 }, objectOrList: [1, 2] }]);
  });
}

// Joins the generated client to a generated handler through MSW's own `getResponse`, which is how a browser's service worker hands a request to the same handlers.
// No server is started: `setupServer` patches the global fetch, and closing it would restore that fetch under every other suite that shares the process.
function serve(handler: unknown): (request: Request) => Promise<Response> {
  assert.ok(handler instanceof RequestHandler, "the factory returns an MSW request handler");
  return async (request) =>
    (await getResponse([handler], request)) ?? new Response("unhandled", { status: 599 });
}

// A `sendParts` handler that records each resolved body and answers 204.
function recordingSendHandler(version: Version, bodies: unknown[]): unknown {
  return operationsFor(version).sendPartsHandler(
    (input: unknown) => {
      bodies.push(requiredRecord(input, "resolver input")["body"]);
      return requiredFunction(input, "respond")({ match: 204, status: 204 });
    },
    { baseUrl: MSW_BASE },
  );
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return typeof value === "object" && value !== null && Symbol.asyncIterator in value;
}

function framedRequest(part: string, name = "mixed"): string {
  return `--${BOUNDARY}\r\nContent-Disposition: form-data; name="${name}"\r\n${part}\r\n--${BOUNDARY}--\r\n`;
}

// Posts one hand-framed part to a generated handler and answers its status.
async function postFramed(handler: unknown, part: string, name: string): Promise<number> {
  const response = await serve(handler)(
    new Request(`${MSW_BASE}/send`, {
      method: "POST",
      headers: { "Content-Type": `multipart/form-data; boundary=${BOUNDARY}` },
      body: framedRequest(part, name),
    }),
  );
  return response.status;
}

// Reads every item a streamed multipart response resolves.
async function streamedItems(data: unknown): Promise<unknown[]> {
  assert.ok(isAsyncIterable(data), "a streamed multipart response resolves an async iterable");
  const items: unknown[] = [];
  for await (const item of data) {
    items.push(item);
  }
  return items;
}

for (const version of VERSIONS) {
  test(`${version}: a part admitting a number and an object is sent as text/plain or application/json by its value`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    const transport = createTransport({ baseUrl });
    scriptRoute("POST", "/send", { status: 204 });

    const number = requiredRecord(await sendParts(transport, { body: { mixed: 5 } }), "number");
    const object = requiredRecord(
      await sendParts(transport, { body: { mixed: { a: 1 } } }),
      "object",
    );

    assert.equal(number.outcome, 204);
    assert.equal(object.outcome, 204);
    assert.equal(requests.length, 2);
    assert.deepEqual(parseParts(harness.requiredRequest(0)), [
      { name: "mixed", contentType: "text/plain", body: "5" },
    ]);
    assert.deepEqual(parseParts(harness.requiredRequest(1)), [
      { name: "mixed", contentType: "application/json", body: '{"a":1}' },
    ]);
  });

  test(`${version}: a null for a part admitting a number and an object fails with request-encode and sends nothing`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    scriptRoute("POST", "/send", { status: 204 });

    const result = requiredRecord(
      await sendParts(createTransport({ baseUrl }), { body: { mixed: null } }),
      "null result",
    );

    assert.equal(result.outcome, "request-encode");
    assert.equal(requests.length, 0);
  });

  test(`${version}: a response part admitting a number and an object decodes by its own Content-Type`, async () => {
    const { createTransport, receiveParts } = operationsFor(version);
    const transport = createTransport({ baseUrl });
    const cases = [
      { label: "text/plain", contentType: "text/plain", body: "5", expected: 5 },
      {
        label: "application/json",
        contentType: "application/json",
        body: '{"a":1}',
        expected: { a: 1 },
      },
      { label: "no Content-Type", contentType: undefined, body: "7", expected: 7 },
    ] as const;

    for (const { label, contentType, body, expected } of cases) {
      scriptReceive([{ name: "mixed", contentType, body }]);
      const result = requiredRecord(await receiveParts(transport, {}), label);
      assert.equal(result.outcome, 200, label);
      assert.deepEqual(result.data, { mixed: expected }, label);
    }

    scriptReceive([{ name: "mixed", contentType: "image/png", body: "5" }]);
    const unlisted = requiredRecord(await receiveParts(transport, {}), "image/png");
    assert.equal(unlisted.outcome, "response-decode");
  });

  test(`${version}: the generated MSW handler resolves a number part and an object part to their values`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    const bodies: unknown[] = [];
    const handler = recordingSendHandler(version, bodies);

    const transport = createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) });
    for (const mixed of [5, { a: 1 }]) {
      const result = requiredRecord(await sendParts(transport, { body: { mixed } }), "result");
      assert.equal(result.outcome, 204);
    }

    assert.deepEqual(bodies, [{ mixed: 5 }, { mixed: { a: 1 } }]);
  });

  test(`${version}: the generated MSW handler decodes hand-framed parts by their Content-Type`, async () => {
    const bodies: unknown[] = [];
    const handler = recordingSendHandler(version, bodies);
    const cases = [
      { label: "application/json", part: 'Content-Type: application/json\r\n\r\n{"a":1}' },
      { label: "no Content-Type", part: "\r\n5" },
    ] as const;

    for (const { label, part } of cases) {
      const response = await serve(handler)(
        new Request(`${MSW_BASE}/send`, {
          method: "POST",
          headers: { "Content-Type": `multipart/form-data; boundary=${BOUNDARY}` },
          body: framedRequest(part),
        }),
      );
      assert.equal(response.status, 204, label);
    }

    assert.deepEqual(bodies, [{ mixed: { a: 1 } }, { mixed: 5 }]);
  });
}

test("3.2: a response part whose Encoding Object lists text media decodes under those and application/json", async () => {
  const { createTransport, receiveParts } = operationsFor("3.2");
  const transport = createTransport({ baseUrl });
  const cases = [
    { name: "listed", contentType: "text/csv", body: "5", expected: 5 },
    { name: "listed", contentType: "application/json", body: '{"a":1}', expected: { a: 1 } },
    { name: "typeless", contentType: "text/plain", body: "1", expected: 1 },
    { name: "typeless", contentType: "application/json", body: '{"a":1}', expected: { a: 1 } },
  ] as const;

  for (const { name, contentType, body, expected } of cases) {
    const label = `${name} as ${contentType}`;
    scriptReceive([{ name, contentType, body }]);
    const result = requiredRecord(await receiveParts(transport, {}), label);
    assert.equal(result.outcome, 200, label);
    assert.deepEqual(result.data, { [name]: expected }, label);
  }
});

test("3.2: a multipart stream of numbers and objects resolves from MSW to the client part by part", async () => {
  const { createTransport } = operationsFor("3.2");
  const { streamParts, streamPartsHandler } = streamOperations();
  const handler = streamPartsHandler(
    (input: unknown) =>
      requiredFunction(
        input,
        "respond",
      )({
        match: 200,
        status: 200,
        contentType: "multipart/mixed",
        body: [5, { a: 1 }],
      }),
    { baseUrl: MSW_BASE },
  );

  const served = serve(handler);
  const result = requiredRecord(
    await streamParts(createTransport({ baseUrl: MSW_BASE, fetch: served }), {}),
    "streamParts result",
  );
  assert.equal(result.outcome, 200);
  const data = result.data;
  assert.ok(isAsyncIterable(data), "a streamed multipart response resolves an async iterable");
  const items: unknown[] = [];
  for await (const item of data) {
    items.push(item);
  }
  const raw = await (await served(new Request(`${MSW_BASE}/stream`))).text();

  assert.deepEqual(items, [5, { a: 1 }]);
  assert.match(raw, /content-type: text\/plain\r\n\r\n5\r\n/iu);
  assert.match(raw, /content-type: application\/json\r\n\r\n\{"a":1\}\r\n/iu);
});

for (const version of VERSIONS) {
  test(`${version}: an object part declared text/plain is sent as application/json`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    scriptRoute("POST", "/send", { status: 204 });

    const result = requiredRecord(
      await sendParts(createTransport({ baseUrl }), { body: { meta: { a: "x" } } }),
      "sendParts result",
    );

    assert.equal(result.outcome, 204);
    assert.equal(requests.length, 1);
    assert.deepEqual(parseParts(harness.requiredRequest(0)), [
      { name: "meta", contentType: "application/json", body: '{"a":"x"}' },
    ]);
  });

  test(`${version}: the generated MSW handler decodes an object part declared text/plain as JSON under either label`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    const bodies: unknown[] = [];
    const handler = recordingSendHandler(version, bodies);

    const sent = await sendParts(createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) }), {
      body: { meta: { a: "x" } },
    });
    const labelled = await postFramed(handler, 'Content-Type: text/plain\r\n\r\n{"a":"x"}', "meta");
    const unlabelled = await postFramed(handler, '\r\n{"a":"y"}', "meta");
    await assert.rejects(
      postFramed(handler, 'Content-Type: text/csv\r\n\r\n{"a":"z"}', "meta"),
      (error: unknown) => requiredRecord(error, "handler error")["code"] === "multipart-decode",
    );

    assert.equal(requiredRecord(sent, "sendParts result").outcome, 204);
    assert.equal(labelled, 204);
    assert.equal(unlabelled, 204);
    assert.deepEqual(bodies, [{ meta: { a: "x" } }, { meta: { a: "x" } }, { meta: { a: "y" } }]);
  });
}

test("3.2: a multipart stream of objects declared text/plain is sent by MSW as application/json and reaches the client", async () => {
  const { createTransport } = operationsFor("3.2");
  const { streamMeta, streamMetaHandler } = streamOperations();
  const handler = streamMetaHandler(
    (input: unknown) =>
      requiredFunction(
        input,
        "respond",
      )({
        match: 200,
        status: 200,
        contentType: "multipart/mixed",
        body: [{ a: 1 }, { a: 2 }],
      }),
    { baseUrl: MSW_BASE },
  );

  const served = serve(handler);
  const result = requiredRecord(
    await streamMeta(createTransport({ baseUrl: MSW_BASE, fetch: served }), {}),
    "streamMeta result",
  );
  assert.equal(result.outcome, 200);
  const items = await streamedItems(result.data);
  const raw = await (await served(new Request(`${MSW_BASE}/stream-meta`))).text();

  assert.deepEqual(items, [{ a: 1 }, { a: 2 }]);
  assert.match(raw, /content-type: application\/json\r\n\r\n\{"a":1\}\r\n/iu);
  assert.doesNotMatch(raw, /text\/plain/iu);
});

test("3.2: a multipart stream listing text and image media reaches the client as MSW sends each part", async () => {
  const { createTransport } = operationsFor("3.2");
  const { streamListed, streamListedHandler } = streamOperations();
  const handler = streamListedHandler(
    (input: unknown) =>
      requiredFunction(
        input,
        "respond",
      )({
        match: 200,
        status: 200,
        contentType: "multipart/mixed",
        body: [
          { contentType: "image/png", body: 5 },
          { contentType: "application/json", body: { a: 1 } },
        ],
      }),
    { baseUrl: MSW_BASE },
  );

  const served = serve(handler);
  const result = requiredRecord(
    await streamListed(createTransport({ baseUrl: MSW_BASE, fetch: served }), {}),
    "streamListed result",
  );
  assert.equal(result.outcome, 200);
  const items = await streamedItems(result.data);
  const raw = await (await served(new Request(`${MSW_BASE}/stream-listed`))).text();

  assert.deepEqual(items, [5, { a: 1 }]);
  assert.match(raw, /content-type: image\/png\r\n\r\n5\r\n/iu);
  assert.match(raw, /content-type: application\/json\r\n\r\n\{"a":1\}\r\n/iu);
});

for (const version of VERSIONS) {
  test(`${version}: a part listing only text media sends an object the caller names application/json for`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    const transport = createTransport({ baseUrl });
    scriptRoute("POST", "/send", { status: 204 });

    const object = requiredRecord(
      await sendParts(transport, {
        body: { texts: { contentType: "application/json", body: { a: 1 } } },
      }),
      "object",
    );
    const number = requiredRecord(
      await sendParts(transport, { body: { texts: { contentType: "text/csv", body: 5 } } }),
      "number",
    );

    assert.equal(object.outcome, 204);
    assert.equal(number.outcome, 204);
    assert.equal(requests.length, 2);
    assert.deepEqual(parseParts(harness.requiredRequest(0)), [
      { name: "texts", contentType: "application/json", body: '{"a":1}' },
    ]);
    assert.deepEqual(parseParts(harness.requiredRequest(1)), [
      { name: "texts", contentType: "text/csv", body: "5" },
    ]);
  });

  test(`${version}: the generated MSW handler resolves a listed part to the number or the object it carries`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    const bodies: unknown[] = [];
    const handler = recordingSendHandler(version, bodies);
    const transport = createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) });

    for (const texts of [
      { contentType: "text/csv", body: 5 },
      { contentType: "application/json", body: { a: 1 } },
    ]) {
      const result = requiredRecord(await sendParts(transport, { body: { texts } }), "result");
      assert.equal(result.outcome, 204);
    }

    assert.deepEqual(bodies, [{ texts: 5 }, { texts: { a: 1 } }]);
  });
}

for (const version of VERSIONS) {
  test(`${version}: a part admitting only an object or a list, listed under text and image media, is sent as JSON under image/png`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    const transport = createTransport({ baseUrl });
    scriptRoute("POST", "/send", { status: 204 });

    const object = requiredRecord(
      await sendParts(transport, { body: { pictured: { a: 1 } } }),
      "object",
    );
    const list = requiredRecord(await sendParts(transport, { body: { pictured: [1, 2] } }), "list");

    assert.equal(object.outcome, 204);
    assert.equal(list.outcome, 204);
    assert.equal(requests.length, 2);
    assert.deepEqual(parseParts(harness.requiredRequest(0)), [
      { name: "pictured", contentType: "image/png", body: '{"a":1}' },
    ]);
    assert.deepEqual(parseParts(harness.requiredRequest(1)), [
      { name: "pictured", contentType: "image/png", body: "[1,2]" },
    ]);
  });

  test(`${version}: the generated MSW handler resolves a part admitting only an object or a list to the value under image/png`, async () => {
    const { createTransport, sendParts } = operationsFor(version);
    const bodies: unknown[] = [];
    const handler = recordingSendHandler(version, bodies);
    const transport = createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) });

    for (const pictured of [{ a: 1 }, [1, 2]]) {
      const result = requiredRecord(await sendParts(transport, { body: { pictured } }), "result");
      assert.equal(result.outcome, 204);
    }
    const framedObject = await postFramed(
      handler,
      'Content-Type: image/png\r\n\r\n{"a":2}',
      "pictured",
    );
    const framedList = await postFramed(handler, "Content-Type: image/png\r\n\r\n[3]", "pictured");

    assert.equal(framedObject, 204);
    assert.equal(framedList, 204);
    assert.deepEqual(bodies, [
      { pictured: { a: 1 } },
      { pictured: [1, 2] },
      { pictured: { a: 2 } },
      { pictured: [3] },
    ]);
  });
}

test("3.2: a multipart stream of objects and lists listed under text and image media is sent by MSW as JSON under image/png and reaches the client", async () => {
  const { createTransport } = operationsFor("3.2");
  const { streamPictured, streamPicturedHandler } = streamOperations();
  const handler = streamPicturedHandler(
    (input: unknown) =>
      requiredFunction(
        input,
        "respond",
      )({
        match: 200,
        status: 200,
        contentType: "multipart/mixed",
        body: [{ a: 1 }, [1, 2]],
      }),
    { baseUrl: MSW_BASE },
  );

  const served = serve(handler);
  const result = requiredRecord(
    await streamPictured(createTransport({ baseUrl: MSW_BASE, fetch: served }), {}),
    "streamPictured result",
  );
  assert.equal(result.outcome, 200);
  const items = await streamedItems(result.data);
  const raw = await (await served(new Request(`${MSW_BASE}/stream-pictured`))).text();

  assert.deepEqual(items, [{ a: 1 }, [1, 2]]);
  assert.match(raw, /content-type: image\/png\r\n\r\n\{"a":1\}\r\n/iu);
  assert.match(raw, /content-type: image\/png\r\n\r\n\[1,2\]\r\n/iu);
});
