// Request validation of an OpenAPI 3.2 form-urlencoded querystring through a generated client: a field whose `encoding` admits several content types is passed as `{ body, contentType }`, so each field is checked on its own value rather than the querystring against its whole schema; without a wrapped field the whole value is checked, object-level keywords included.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, mkdtemp, rm, writeFile } from "node:fs/promises";
import { register } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { pathToFileURL } from "node:url";

import { requiredFunction, requiredRecord, type ExportedFunction } from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");

const DOCUMENT = `openapi: 3.2.0
info: { title: Wrapped querystring fields, version: 1.0.0 }
paths:
  /search:
    get:
      operationId: search
      parameters:
        - name: terms
          in: querystring
          required: true
          content:
            application/x-www-form-urlencoded:
              schema:
                type: object
                required: [term]
                properties:
                  term: { type: string, minLength: 2 }
                  note: { type: string, maxLength: 3 }
              encoding:
                note: { contentType: 'text/plain, application/json' }
      responses:
        '204': { description: ok }
  /plain:
    get:
      operationId: plain
      parameters:
        - name: filter
          in: querystring
          content:
            application/x-www-form-urlencoded:
              schema:
                type: object
                minProperties: 1
                properties:
                  a: { type: string }
      responses:
        '204': { description: ok }
`;

const CONFIG = `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated
artifacts:
  types: true
  client: true
  validators: true
client:
  baseUrl:
    source: runtime
validation:
  engine: generated
  request: true
  response: true
  unchecked: allow
`;

let temporaryRoot: string;
let createTransport: ExportedFunction;
let search: ExportedFunction;
let plain: ExportedFunction;
const sent: string[] = [];

before(async () => {
  try {
    await access(binary, constants.X_OK);
  } catch {
    throw new Error(
      `querystring validation E2E requires ${binary}; run \`cargo build -p oasts\` before this suite`,
    );
  }
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-querystring-validation-e2e-"));
  await writeFile(path.join(temporaryRoot, "openapi.yaml"), DOCUMENT);
  await writeFile(path.join(temporaryRoot, "oasts.yaml"), CONFIG);
  execFileSync(binary, ["generate", "--config", "oasts.yaml"], {
    cwd: temporaryRoot,
    stdio: "pipe",
  });
  const generatedRoot = path.join(temporaryRoot, "generated");
  register(new URL("./resolve-generated.mjs", import.meta.url), {
    data: { generatedRootUrl: pathToFileURL(generatedRoot).href },
  });
  const searchModule: unknown = await import(
    pathToFileURL(path.join(generatedRoot, "client/operations/search.ts")).href
  );
  const transportModule: unknown = await import(
    pathToFileURL(path.join(generatedRoot, "runtime/transport.ts")).href
  );
  search = requiredFunction(searchModule, "search");
  const plainModule: unknown = await import(
    pathToFileURL(path.join(generatedRoot, "client/operations/plain.ts")).href
  );
  plain = requiredFunction(plainModule, "plain");
  createTransport = requiredFunction(transportModule, "createTransport");
});

after(async () => {
  await rm(temporaryRoot, { recursive: true, force: true });
});

async function call(
  querystring: unknown,
  operation: ExportedFunction = search,
): Promise<Record<string, unknown>> {
  const transport = createTransport({
    baseUrl: "https://wrapped.example.test/v1",
    fetch: async (request: Request) => {
      sent.push(new URL(request.url).search);
      return new Response(null, { status: 204 });
    },
  });
  return requiredRecord(await operation(transport, { querystring }), "operation result");
}

test("a wrapped querystring field is validated on its body, not as the wrapper", async () => {
  sent.length = 0;
  const result = await call({ term: "ab", note: { body: "hi", contentType: "text/plain" } });
  assert.equal(result["ok"], true, JSON.stringify(result));
  assert.deepEqual(sent, ["?term=ab&note=hi"]);
});

test("each querystring field still fails request validation at its own path", async () => {
  sent.length = 0;
  const result = await call({ term: "a", note: { body: "long", contentType: "text/plain" } });
  assert.equal(result["outcome"], "request-validation");
  assert.deepEqual(result["issues"], [
    { message: "shorter than minLength 2", path: ["querystring", "term"] },
    { message: "longer than maxLength 3", path: ["querystring", "note", "body"] },
  ]);
  assert.deepEqual(sent, []);
});

test("a querystring with no wrapped field is still checked as one value", async () => {
  sent.length = 0;
  const result = await call({}, plain);
  assert.equal(result["outcome"], "request-validation");
  assert.deepEqual(result["issues"], [
    { message: "fewer properties than minProperties 1", path: ["querystring"] },
  ]);
  assert.deepEqual(sent, []);
});
