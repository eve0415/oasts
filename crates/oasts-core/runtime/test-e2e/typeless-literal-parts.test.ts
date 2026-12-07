// A multipart part whose schema is an `enum` or `const` with no `type` is planned in OpenAPI 3.1 and 3.2 as OpenAPI 3.0 plans it, by the JSON types of its values.
// A set of numbers or booleans is sent as `text/plain` with no filename and decodes to the number or boolean, a set mixing numbers and strings decodes a string literal spelling a number as that string, and a set of objects is sent and decoded as JSON.
// A set mixing a value with a text form and an object or array is sent by its value, `text/plain` or `application/json`, and decodes by the part's own Content-Type.
// A `const: null` part stays an upload, sent as its bytes under `application/octet-stream` with the file's name, and a typeless string set with `contentEncoding` is sent as `application/octet-stream` text with no filename.
// The same rules hold for parts by name on the request and the response, for the client and the generated MSW handlers, and in 3.2 for parts by position and for `itemSchema` streams both ways.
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
const BOUNDARY = "typeless-literal-boundary";
const MSW_BASE = "https://literals.test";
const UPLOAD = [0x72, 0x61, 0x77] as const;

type Version = "3.1" | "3.2";

const VERSIONS = ["3.1", "3.2"] as const satisfies Version[];

const LITERALS = `
    Literals:
      type: object
      properties:
        num:
          enum:
            - 1
            - 2
        flag:
          const: true
        mix:
          enum:
            - 1
            - a
            - "5"
        nullable:
          enum:
            - 1
            - null
        obj:
          enum:
            - a: 1
        objmix:
          enum:
            - 1
            - a: 1
        all:
          enum:
            - null
            - true
            - 1
            - x
            - []
            - {}
        nullonly:
          const: null
        encoded:
          enum:
            - aGk=
          contentEncoding: base64`;

const STREAM_PATHS = `
  /stream:
    get:
      operationId: streamMixed
      responses:
        '200':
          description: A number or an object per part.
          content:
            multipart/mixed:
              itemSchema:
                $ref: '#/components/schemas/NumberOrObject'
    post:
      operationId: sendMixedStream
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema:
              $ref: '#/components/schemas/NumberOrObject'
      responses:
        '204':
          description: Received.
  /stream-numbers:
    get:
      operationId: streamNumbers
      responses:
        '200':
          description: A number per part.
          content:
            multipart/mixed:
              itemSchema:
                $ref: '#/components/schemas/Numbers'
    post:
      operationId: sendNumberStream
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema:
              $ref: '#/components/schemas/Numbers'
      responses:
        '204':
          description: Received.
  /positional:
    post:
      operationId: sendPositional
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems:
                - $ref: '#/components/schemas/Numbers'
                - enum:
                    - a: 1
              items: false
      responses:
        '204':
          description: Received.`;

const STREAM_COMPONENTS = `
    NumberOrObject:
      enum:
        - 1
        - a: 1
    Numbers:
      enum:
        - 1
        - 2`;

function document(version: Version): string {
  return `openapi: ${version}.0
info:
  title: Typeless enum and const parts
  version: 1.0.0
paths:
  /send:
    post:
      operationId: sendLiterals
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              $ref: '#/components/schemas/Literals'
      responses:
        '204':
          description: Received.
  /receive:
    get:
      operationId: receiveLiterals
      responses:
        '200':
          description: Literals by name.
          content:
            multipart/form-data:
              schema:
                $ref: '#/components/schemas/Literals'${version === "3.2" ? STREAM_PATHS : ""}
components:
  schemas:${LITERALS}${version === "3.2" ? STREAM_COMPONENTS : ""}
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
  readonly sendLiterals: ExportedFunction;
  readonly receiveLiterals: ExportedFunction;
  readonly sendLiteralsHandler: ExportedFunction;
};

type StreamOperations = {
  readonly streamMixed: ExportedFunction;
  readonly streamMixedHandler: ExportedFunction;
  readonly sendMixedStream: ExportedFunction;
  readonly sendMixedStreamHandler: ExportedFunction;
  readonly streamNumbers: ExportedFunction;
  readonly streamNumbersHandler: ExportedFunction;
  readonly sendNumberStream: ExportedFunction;
  readonly sendNumberStreamHandler: ExportedFunction;
  readonly sendPositional: ExportedFunction;
  readonly sendPositionalHandler: ExportedFunction;
};

const harness = createScriptedServer();
const { routes, requests, scriptRoute } = harness;
const operations = new Map<Version, Operations>();

let baseUrl: string;
let temporaryRoot: string;
let streamOperations: StreamOperations | undefined;
let generatedHooks: ModuleHooks | undefined;

function operationsFor(version: Version): Operations {
  const found = operations.get(version);
  assert.ok(found !== undefined, `the ${version} client is generated before the tests`);
  return found;
}

function streams(): StreamOperations {
  assert.ok(streamOperations !== undefined, "the 3.2 document declares the stream operations");
  return streamOperations;
}

async function load(file: string): Promise<unknown> {
  return import(pathToFileURL(path.join(temporaryRoot, file)).href);
}

// Generated modules import their siblings as `.js` while the files are `.ts`; an in-thread hook closes over this suite's own root, so suites sharing the process keep their own.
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

async function loadPair(
  version: Version,
  module: string,
  name: string,
): Promise<readonly [ExportedFunction, ExportedFunction]> {
  return [
    requiredFunction(await load(`v${version}/generated/client/operations/${module}.ts`), name),
    requiredFunction(
      await load(`v${version}/generated-msw/msw/handlers/${module}.ts`),
      `${name}Handler`,
    ),
  ];
}

before(async () => {
  await access(binary, constants.X_OK);
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-typeless-literal-parts-e2e-"));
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
    const [sendLiterals, sendLiteralsHandler] = await loadPair(
      version,
      "sendliterals",
      "sendLiterals",
    );
    operations.set(version, {
      createTransport: requiredFunction(
        await load(`v${version}/generated/runtime/transport.ts`),
        "createTransport",
      ),
      sendLiterals,
      receiveLiterals: requiredFunction(
        await load(`v${version}/generated/client/operations/receiveliterals.ts`),
        "receiveLiterals",
      ),
      sendLiteralsHandler,
    });
  }
  const [streamMixed, streamMixedHandler] = await loadPair("3.2", "streammixed", "streamMixed");
  const [sendMixedStream, sendMixedStreamHandler] = await loadPair(
    "3.2",
    "sendmixedstream",
    "sendMixedStream",
  );
  const [streamNumbers, streamNumbersHandler] = await loadPair(
    "3.2",
    "streamnumbers",
    "streamNumbers",
  );
  const [sendNumberStream, sendNumberStreamHandler] = await loadPair(
    "3.2",
    "sendnumberstream",
    "sendNumberStream",
  );
  const [sendPositional, sendPositionalHandler] = await loadPair(
    "3.2",
    "sendpositional",
    "sendPositional",
  );
  streamOperations = {
    streamMixed,
    streamMixedHandler,
    sendMixedStream,
    sendMixedStreamHandler,
    streamNumbers,
    streamNumbersHandler,
    sendNumberStream,
    sendNumberStreamHandler,
    sendPositional,
    sendPositionalHandler,
  };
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
  readonly filename: boolean;
  readonly body: string;
};

function headerValue(lines: readonly string[], name: string): string | undefined {
  const prefix = `${name.toLowerCase()}:`;
  const line = lines.find((candidate) => candidate.toLowerCase().startsWith(prefix));
  return line?.slice(prefix.length).trim();
}

// Splits a recorded multipart request into its parts, which the harness leaves as raw bytes.
function parseParts(request: CapturedRequest, media: string): ParsedPart[] {
  const contentType = requestHeader(request, "content-type");
  assert.ok(contentType !== undefined, "the request carries a Content-Type");
  assert.ok(contentType.startsWith(`${media};`), contentType);
  const boundary = /boundary=("?)([^";]+)\1/u.exec(contentType)?.[2];
  assert.ok(boundary !== undefined, "the request Content-Type names a boundary");
  const segments = request.body.toString("utf8").split(`--${boundary}`);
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
    const disposition = headerValue(lines, "content-disposition");
    return {
      name: disposition === undefined ? undefined : /\bname="([^"]*)"/u.exec(disposition)?.[1],
      contentType: headerValue(lines, "content-type"),
      filename: disposition !== undefined && /\bfilename=/u.test(disposition),
      body: inner.slice(split + 4),
    };
  });
}

function text(name: string | undefined, body: string): ParsedPart {
  return { name, contentType: "text/plain", filename: false, body };
}

function json(name: string | undefined, body: string): ParsedPart {
  return { name, contentType: "application/json", filename: false, body };
}

type ScriptedPart = {
  readonly name: string;
  readonly contentType: string;
  readonly body: string;
};

function scriptReceive(parts: readonly ScriptedPart[]): void {
  const body = parts.map(
    (part) =>
      `--${BOUNDARY}\r\nContent-Disposition: form-data; name="${part.name}"\r\nContent-Type: ${part.contentType}\r\n\r\n${part.body}\r\n`,
  );
  scriptRoute("GET", "/receive", {
    status: 200,
    headers: [["Content-Type", `multipart/form-data; boundary=${BOUNDARY}`]],
    body: Buffer.from(`${body.join("")}--${BOUNDARY}--\r\n`),
  });
}

// Joins the generated client to a generated handler through MSW's own `getResponse`, which is how a browser's service worker hands a request to the same handlers.
function serve(handler: unknown): (request: Request) => Promise<Response> {
  assert.ok(handler instanceof RequestHandler, "the factory returns an MSW request handler");
  return async (request) =>
    (await getResponse([handler], request)) ?? new Response("unhandled", { status: 599 });
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return typeof value === "object" && value !== null && Symbol.asyncIterator in value;
}

// Reads every item a streamed multipart body or response resolves.
async function streamedItems(data: unknown): Promise<unknown[]> {
  assert.ok(isAsyncIterable(data), "a multipart stream resolves an async iterable");
  const items: unknown[] = [];
  for await (const item of data) {
    items.push(item);
  }
  return items;
}

// A handler that records each resolved request body, reading a streamed one to its end first, and answers 204.
function recordingHandler(
  factory: ExportedFunction,
  bodies: unknown[],
  streamed: boolean,
): unknown {
  return factory(
    async (input: unknown) => {
      const body = requiredRecord(input, "resolver input")["body"];
      bodies.push(streamed ? await streamedItems(body) : body);
      return requiredFunction(input, "respond")({ match: 204, status: 204 });
    },
    { baseUrl: MSW_BASE },
  );
}

// A handler whose resolver streams `items` as a 200 `multipart/mixed` response.
function streamingHandler(factory: ExportedFunction, items: readonly unknown[]): unknown {
  return factory(
    (input: unknown) =>
      requiredFunction(
        input,
        "respond",
      )({ match: 200, status: 200, contentType: "multipart/mixed", body: items }),
    { baseUrl: MSW_BASE },
  );
}

// A named `File`, since an upload part sends a filename only when its value carries a name.
function uploadFile(): File {
  return new File([new Uint8Array(UPLOAD)], "upload.bin");
}

// Each body exercises a different value of the sets admitting more than one kind, so a part planned by its first value alone, or by one JSON type for the whole set, differs from the expected parts.
function sentBodies(): readonly Readonly<Record<string, unknown>>[] {
  return [
    {
      num: 1,
      flag: true,
      mix: "5",
      obj: { a: 1 },
      objmix: 1,
      all: {},
      nullonly: uploadFile(),
    },
    { num: 2, mix: 1, objmix: { a: 1 }, all: 1, encoded: "aGk=" },
    { mix: "a", all: true },
  ];
}

for (const version of VERSIONS) {
  test(`${version}: the client sends each typeless enum and const part under the media of its value`, async () => {
    const { createTransport, sendLiterals } = operationsFor(version);
    const transport = createTransport({ baseUrl });
    scriptRoute("POST", "/send", { status: 204 });

    for (const body of sentBodies()) {
      const result = requiredRecord(await sendLiterals(transport, { body }), "sendLiterals result");
      assert.equal(result.outcome, 204);
    }

    assert.equal(requests.length, 3);
    assert.deepEqual(parseParts(harness.requiredRequest(0), "multipart/form-data"), [
      text("num", "1"),
      text("flag", "true"),
      text("mix", "5"),
      json("obj", '{"a":1}'),
      text("objmix", "1"),
      json("all", "{}"),
      {
        name: "nullonly",
        contentType: "application/octet-stream",
        filename: true,
        body: "raw",
      },
    ]);
    assert.deepEqual(parseParts(harness.requiredRequest(1), "multipart/form-data"), [
      text("num", "2"),
      text("mix", "1"),
      json("objmix", '{"a":1}'),
      text("all", "1"),
      { name: "encoded", contentType: "application/octet-stream", filename: false, body: "aGk=" },
    ]);
    assert.deepEqual(parseParts(harness.requiredRequest(2), "multipart/form-data"), [
      text("mix", "a"),
      text("all", "true"),
    ]);
  });

  test(`${version}: a part admitting a number and null sends the number as text and refuses null with request-encode`, async () => {
    const { createTransport, sendLiterals } = operationsFor(version);
    const transport = createTransport({ baseUrl });
    scriptRoute("POST", "/send", { status: 204 });

    const number = requiredRecord(
      await sendLiterals(transport, { body: { nullable: 1 } }),
      "number result",
    );
    const refused = requiredRecord(
      await sendLiterals(transport, { body: { nullable: null } }),
      "null result",
    );

    assert.equal(number.outcome, 204);
    assert.equal(refused.outcome, "request-encode");
    assert.equal(requests.length, 1);
    assert.deepEqual(parseParts(harness.requiredRequest(0), "multipart/form-data"), [
      text("nullable", "1"),
    ]);
  });

  test(`${version}: the generated MSW handler resolves each typeless part the client sends to the value it was sent as`, async () => {
    const { createTransport, sendLiterals, sendLiteralsHandler } = operationsFor(version);
    const bodies: unknown[] = [];
    const handler = recordingHandler(sendLiteralsHandler, bodies, false);
    const transport = createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) });

    for (const body of sentBodies()) {
      const result = requiredRecord(await sendLiterals(transport, { body }), "sendLiterals result");
      assert.equal(result.outcome, 204);
    }

    assert.equal(bodies.length, 3);
    const [first, second, third] = bodies;
    const { nullonly, ...values } = requiredRecord(first, "first body");
    assert.ok(nullonly instanceof Uint8Array, "a const: null part resolves to its bytes");
    assert.deepEqual([...nullonly], UPLOAD);
    assert.deepEqual(values, { num: 1, flag: true, mix: "5", obj: { a: 1 }, objmix: 1, all: {} });
    assert.deepEqual(second, { num: 2, mix: 1, objmix: { a: 1 }, all: 1, encoded: "aGk=" });
    assert.deepEqual(third, { mix: "a", all: true });
  });

  test(`${version}: the client decodes typeless response parts by name by their values' JSON types`, async () => {
    const { createTransport, receiveLiterals } = operationsFor(version);
    const transport = createTransport({ baseUrl });
    const cases = [
      {
        parts: [
          { name: "num", contentType: "text/plain", body: "2" },
          { name: "flag", contentType: "text/plain", body: "true" },
          { name: "mix", contentType: "text/plain", body: "5" },
          { name: "nullable", contentType: "text/plain", body: "1" },
          { name: "obj", contentType: "application/json", body: '{"a":1}' },
          { name: "objmix", contentType: "text/plain", body: "1" },
          { name: "all", contentType: "application/json", body: "[]" },
        ],
        expected: { num: 2, flag: true, mix: "5", nullable: 1, obj: { a: 1 }, objmix: 1, all: [] },
      },
      {
        parts: [
          { name: "mix", contentType: "text/plain", body: "1" },
          { name: "objmix", contentType: "application/json", body: '{"a":1}' },
          { name: "all", contentType: "text/plain", body: "x" },
        ],
        expected: { mix: 1, objmix: { a: 1 }, all: "x" },
      },
      {
        parts: [
          { name: "mix", contentType: "text/plain", body: "a" },
          { name: "all", contentType: "text/plain", body: "true" },
        ],
        expected: { mix: "a", all: true },
      },
    ] as const;

    for (const [index, { parts, expected }] of cases.entries()) {
      scriptReceive(parts);
      const result = requiredRecord(await receiveLiterals(transport, {}), `case ${index}`);
      assert.equal(result.outcome, 200, `case ${index}`);
      assert.deepEqual(result.data, expected, `case ${index}`);
    }
  });

  test(`${version}: a response part admitting a number and null whose text is null fails with response-decode`, async () => {
    const { createTransport, receiveLiterals } = operationsFor(version);
    scriptReceive([{ name: "nullable", contentType: "text/plain", body: "null" }]);

    const result = requiredRecord(
      await receiveLiterals(createTransport({ baseUrl }), {}),
      "receiveLiterals result",
    );

    assert.equal(result.outcome, "response-decode");
  });
}

test("3.2: the client streams a number and an object by their values and the MSW handler resolves them", async () => {
  const { createTransport } = operationsFor("3.2");
  const { sendMixedStream, sendMixedStreamHandler } = streams();
  scriptRoute("POST", "/stream", { status: 204 });
  const bodies: unknown[] = [];
  const handler = recordingHandler(sendMixedStreamHandler, bodies, true);

  const wire = requiredRecord(
    await sendMixedStream(createTransport({ baseUrl }), { body: [1, { a: 1 }] }),
    "wire result",
  );
  const mocked = requiredRecord(
    await sendMixedStream(createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) }), {
      body: [1, { a: 1 }],
    }),
    "MSW result",
  );

  assert.equal(wire.outcome, 204);
  assert.equal(mocked.outcome, 204);
  assert.deepEqual(parseParts(harness.requiredRequest(0), "multipart/mixed"), [
    text(undefined, "1"),
    json(undefined, '{"a":1}'),
  ]);
  assert.deepEqual(bodies, [[1, { a: 1 }]]);
});

test("3.2: the client streams a number set as text and the MSW handler resolves the numbers", async () => {
  const { createTransport } = operationsFor("3.2");
  const { sendNumberStream, sendNumberStreamHandler } = streams();
  scriptRoute("POST", "/stream-numbers", { status: 204 });
  const bodies: unknown[] = [];
  const handler = recordingHandler(sendNumberStreamHandler, bodies, true);

  const wire = requiredRecord(
    await sendNumberStream(createTransport({ baseUrl }), { body: [2, 1] }),
    "wire result",
  );
  const mocked = requiredRecord(
    await sendNumberStream(createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) }), {
      body: [2, 1],
    }),
    "MSW result",
  );

  assert.equal(wire.outcome, 204);
  assert.equal(mocked.outcome, 204);
  assert.deepEqual(parseParts(harness.requiredRequest(0), "multipart/mixed"), [
    text(undefined, "2"),
    text(undefined, "1"),
  ]);
  assert.deepEqual(bodies, [[2, 1]]);
});

test("3.2: an MSW stream of a number and an object reaches the client as those values", async () => {
  const { createTransport } = operationsFor("3.2");
  const { streamMixed, streamMixedHandler } = streams();
  const served = serve(streamingHandler(streamMixedHandler, [1, { a: 1 }]));

  const result = requiredRecord(
    await streamMixed(createTransport({ baseUrl: MSW_BASE, fetch: served }), {}),
    "streamMixed result",
  );
  assert.equal(result.outcome, 200);
  const items = await streamedItems(result.data);
  const raw = await (await served(new Request(`${MSW_BASE}/stream`))).text();

  assert.deepEqual(items, [1, { a: 1 }]);
  assert.match(raw, /content-type: text\/plain\r\n\r\n1\r\n/iu);
  assert.match(raw, /content-type: application\/json\r\n\r\n\{"a":1\}\r\n/iu);
});

test("3.2: an MSW stream of a number set reaches the client as numbers", async () => {
  const { createTransport } = operationsFor("3.2");
  const { streamNumbers, streamNumbersHandler } = streams();
  const served = serve(streamingHandler(streamNumbersHandler, [2, 1]));

  const result = requiredRecord(
    await streamNumbers(createTransport({ baseUrl: MSW_BASE, fetch: served }), {}),
    "streamNumbers result",
  );
  assert.equal(result.outcome, 200);
  const items = await streamedItems(result.data);
  const raw = await (await served(new Request(`${MSW_BASE}/stream-numbers`))).text();

  assert.deepEqual(items, [2, 1]);
  assert.match(raw, /content-type: text\/plain\r\n\r\n2\r\n/iu);
  assert.doesNotMatch(raw, /application\/octet-stream/iu);
});

test("3.2: parts by position of a number set and an object set go as text and JSON and the MSW handler resolves them", async () => {
  const { createTransport } = operationsFor("3.2");
  const { sendPositional, sendPositionalHandler } = streams();
  scriptRoute("POST", "/positional", { status: 204 });
  const bodies: unknown[] = [];
  const handler = recordingHandler(sendPositionalHandler, bodies, false);

  const wire = requiredRecord(
    await sendPositional(createTransport({ baseUrl }), { body: [2, { a: 1 }] }),
    "wire result",
  );
  const mocked = requiredRecord(
    await sendPositional(createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) }), {
      body: [2, { a: 1 }],
    }),
    "MSW result",
  );

  assert.equal(wire.outcome, 204);
  assert.equal(mocked.outcome, 204);
  assert.deepEqual(parseParts(harness.requiredRequest(0), "multipart/mixed"), [
    text(undefined, "2"),
    json(undefined, '{"a":1}'),
  ]);
  assert.deepEqual(bodies, [[2, { a: 1 }]]);
});
