// A multipart part carried as text whose schema admits a number or a boolean beside a closed set of strings, an `enum` or a format such as `date-time`, decodes a text spelling the scalar as that scalar and any other text as its string.
// A string literal that itself spells a number, here `"5"`, keeps its string reading, and the text `null` never decodes, as no text part's does.
// The client reads such parts from a response by name in every OpenAPI version, and by position and streamed in 3.2, and the generated MSW handler reads them from the request the client sends.
// The 3.2 stream is also generated under the `date` representation, where a number part stays a number and a date-time part converts to a `Date`.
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
  requiredFunction,
  requiredRecord,
  type ExportedFunction,
  type ScriptedChunk,
} from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");
const BOUNDARY = "scalar-or-string-boundary";
const MSW_BASE = "https://levels.test";
const INSTANT = Date.UTC(2024, 0, 2, 3, 4, 5);

type Version = "3.0" | "3.1" | "3.2";

const VERSIONS = ["3.0", "3.1", "3.2"] as const satisfies Version[];

const COMPONENTS = `
    Levels:
      type: object
      properties:
        level:
          $ref: '#/components/schemas/Level'
        when:
          $ref: '#/components/schemas/When'
        flag:
          $ref: '#/components/schemas/Flag'
    Level:
      anyOf:
        - type: number
        - type: string
          enum:
            - "5"
            - auto
    When:
      anyOf:
        - type: integer
        - type: string
          format: date-time
    Flag:
      anyOf:
        - type: boolean
        - type: string
          enum:
            - "off"`;

function document(version: Version): string {
  const positional =
    version === "3.2"
      ? `
  /positional:
    get:
      operationId: receivePositional
      responses:
        '200':
          description: A level and a flag, by position.
          content:
            multipart/mixed:
              schema:
                type: array
                prefixItems:
                  - $ref: '#/components/schemas/Level'
                  - $ref: '#/components/schemas/Flag'
                items: false`
      : "";
  return `openapi: ${version}.0
info:
  title: Scalar or closed string parts
  version: 1.0.0
paths:
  /send:
    post:
      operationId: sendLevels
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              $ref: '#/components/schemas/Levels'
      responses:
        '204':
          description: Received.
  /receive:
    get:
      operationId: receiveLevels
      responses:
        '200':
          description: Levels by name.
          content:
            multipart/form-data:
              schema:
                $ref: '#/components/schemas/Levels'${positional}
components:
  schemas:${COMPONENTS}
`;
}

const STREAM_DOCUMENT = `openapi: 3.2.0
info:
  title: Streamed numbers or date-times
  version: 1.0.0
paths:
  /stream:
    get:
      operationId: streamWhen
      responses:
        '200':
          description: A number or a date-time per part.
          content:
            multipart/mixed:
              itemSchema:
                anyOf:
                  - type: integer
                  - type: string
                    format: date-time
`;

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

const DATE_CONFIG = `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated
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

type Operations = {
  readonly createTransport: ExportedFunction;
  readonly sendLevels: ExportedFunction;
  readonly receiveLevels: ExportedFunction;
  readonly sendLevelsHandler: ExportedFunction;
  readonly receivePositional: ExportedFunction | undefined;
};

type StreamClient = {
  readonly createTransport: ExportedFunction;
  readonly streamWhen: ExportedFunction;
};

const harness = createScriptedServer();
const { routes, requests, scriptRoute } = harness;
const operations = new Map<Version, Operations>();

let baseUrl: string;
let temporaryRoot: string;
let streamClient: StreamClient | undefined;
let generatedHooks: ModuleHooks | undefined;

function operationsFor(version: Version): Operations {
  const found = operations.get(version);
  assert.ok(found !== undefined, `the ${version} client is generated before the tests`);
  return found;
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

function generate(root: string, config: string): void {
  execFileSync(binary, ["generate", "--config", config], { cwd: root, stdio: "pipe" });
}

before(async () => {
  await access(binary, constants.X_OK);
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-scalar-or-string-parts-e2e-"));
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
    generate(root, "oasts.yaml");
    generate(root, "oasts-msw.yaml");
    const client = `v${version}/generated/client/operations`;
    operations.set(version, {
      createTransport: requiredFunction(
        await load(`v${version}/generated/runtime/transport.ts`),
        "createTransport",
      ),
      sendLevels: requiredFunction(await load(`${client}/sendlevels.ts`), "sendLevels"),
      receiveLevels: requiredFunction(await load(`${client}/receivelevels.ts`), "receiveLevels"),
      sendLevelsHandler: requiredFunction(
        await load(`v${version}/generated-msw/msw/handlers/sendlevels.ts`),
        "sendLevelsHandler",
      ),
      receivePositional:
        version === "3.2"
          ? requiredFunction(await load(`${client}/receivepositional.ts`), "receivePositional")
          : undefined,
    });
  }
  const streamRoot = path.join(temporaryRoot, "stream");
  await mkdir(streamRoot);
  await writeFile(path.join(streamRoot, "openapi.yaml"), STREAM_DOCUMENT);
  await writeFile(path.join(streamRoot, "oasts.yaml"), DATE_CONFIG);
  generate(streamRoot, "oasts.yaml");
  streamClient = {
    createTransport: requiredFunction(
      await load("stream/generated/runtime/transport.ts"),
      "createTransport",
    ),
    streamWhen: requiredFunction(
      await load("stream/generated/client/operations/streamwhen.ts"),
      "streamWhen",
    ),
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

type NamedPart = {
  readonly name: string;
  readonly body: string;
};

function partBytes(head: string, body: string): Buffer {
  return Buffer.from(`--${BOUNDARY}\r\n${head}\r\n${body}\r\n`);
}

function closeBytes(): Buffer {
  return Buffer.from(`--${BOUNDARY}--\r\n`);
}

function scriptNamed(parts: readonly NamedPart[]): void {
  scriptRoute("GET", "/receive", {
    status: 200,
    headers: [["Content-Type", `multipart/form-data; boundary=${BOUNDARY}`]],
    body: Buffer.concat([
      ...parts.map((part) =>
        partBytes(
          `Content-Disposition: form-data; name="${part.name}"\r\nContent-Type: text/plain\r\n`,
          part.body,
        ),
      ),
      closeBytes(),
    ]),
  });
}

function textPart(body: string): Buffer {
  return partBytes("Content-Type: text/plain\r\n", body);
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

async function drain(
  data: unknown,
): Promise<{ readonly items: unknown[]; readonly failure: unknown }> {
  assert.ok(isAsyncIterable(data), "a streamed multipart response resolves an async iterable");
  const items: unknown[] = [];
  try {
    for await (const item of data) {
      items.push(item);
    }
  } catch (failure) {
    return { items, failure };
  }
  return { items, failure: undefined };
}

for (const version of VERSIONS) {
  test(`${version}: a response part by name decodes a scalar's text to the scalar and any other text to its string`, async () => {
    const { createTransport, receiveLevels } = operationsFor(version);
    const transport = createTransport({ baseUrl });
    const cases = [
      {
        parts: [
          { name: "level", body: "7" },
          { name: "when", body: "12" },
          { name: "flag", body: "true" },
        ],
        expected: { level: 7, when: 12, flag: true },
      },
      {
        parts: [
          { name: "level", body: "5" },
          { name: "when", body: "2024-01-02T03:04:05Z" },
          { name: "flag", body: "off" },
        ],
        expected: { level: "5", when: "2024-01-02T03:04:05Z", flag: "off" },
      },
      {
        parts: [
          { name: "level", body: "auto" },
          { name: "when", body: "-0" },
          { name: "flag", body: "false" },
        ],
        expected: { level: "auto", when: -0, flag: false },
      },
    ] as const;

    for (const { parts, expected } of cases) {
      scriptNamed(parts);
      const result = requiredRecord(await receiveLevels(transport, {}), "receiveLevels result");
      assert.equal(result.outcome, 200);
      assert.deepEqual(result.data, expected);
    }
  });

  test(`${version}: a response part by name whose text is null fails with response-decode`, async () => {
    const { createTransport, receiveLevels } = operationsFor(version);
    scriptNamed([{ name: "level", body: "null" }]);

    const result = requiredRecord(
      await receiveLevels(createTransport({ baseUrl }), {}),
      "receiveLevels result",
    );

    assert.equal(result.outcome, "response-decode");
  });

  test(`${version}: the generated MSW handler reads each part the client sends as the value it was sent as`, async () => {
    const { createTransport, sendLevels, sendLevelsHandler } = operationsFor(version);
    const bodies: unknown[] = [];
    const handler = sendLevelsHandler(
      (input: unknown) => {
        bodies.push(requiredRecord(input, "resolver input")["body"]);
        return requiredFunction(input, "respond")({ match: 204, status: 204 });
      },
      { baseUrl: MSW_BASE },
    );
    const transport = createTransport({ baseUrl: MSW_BASE, fetch: serve(handler) });
    const sent = [
      { level: 7, when: 12, flag: true },
      { level: "5", when: "2024-01-02T03:04:05Z", flag: "off" },
      { level: "auto", when: 0, flag: false },
    ] as const;

    for (const body of sent) {
      const result = requiredRecord(await sendLevels(transport, { body }), "sendLevels result");
      assert.equal(result.outcome, 204);
    }

    assert.deepEqual(bodies, sent);
  });
}

test("3.2: response parts by position decode as the parts by name do", async () => {
  const { createTransport, receivePositional } = operationsFor("3.2");
  assert.ok(receivePositional !== undefined);
  const transport = createTransport({ baseUrl });
  const cases = [
    { bodies: ["7", "off"], expected: [7, "off"] },
    { bodies: ["5", "true"], expected: ["5", true] },
  ] as const;

  for (const { bodies, expected } of cases) {
    scriptRoute("GET", "/positional", {
      status: 200,
      headers: [["Content-Type", `multipart/mixed; boundary=${BOUNDARY}`]],
      body: Buffer.concat([...bodies.map(textPart), closeBytes()]),
    });
    const result = requiredRecord(await receivePositional(transport, {}), "positional result");
    assert.equal(result.outcome, 200);
    assert.deepEqual(result.data, expected);
  }
});

test("3.2: a stream under the date representation yields a number part as a number and a date-time part as a Date", async () => {
  assert.ok(streamClient !== undefined);
  const chunks: ScriptedChunk[] = [
    { bytes: textPart("5") },
    { bytes: textPart("2024-01-02T03:04:05Z") },
    { bytes: closeBytes() },
  ];
  scriptRoute("GET", "/stream", {
    status: 200,
    headers: [["Content-Type", `multipart/mixed; boundary=${BOUNDARY}`]],
    chunks,
  });

  const result = requiredRecord(
    await streamClient.streamWhen(streamClient.createTransport({ baseUrl }), {}),
    "stream result",
  );

  assert.equal(result.ok, true);
  const { items, failure } = await drain(result.data);
  assert.equal(failure, undefined);
  assert.equal(items.length, 2);
  const [number, instant] = items;
  assert.equal(number, 5);
  assert.ok(instant instanceof Date);
  assert.equal(instant.getTime(), INSTANT);
});
