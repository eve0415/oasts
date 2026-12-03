// End-to-end coverage of the generated MSW handlers: the showcase fixture is generated, its
// handler factories are loaded, and they are registered in a real `setupServer` and driven with
// real `fetch` calls. Nothing here stubs MSW — the point is to prove the emitted matcher and the
// emitted `respond` behave under the library the artifact targets, not under our idea of it.
//
// Generated modules cross the dynamic-import boundary as `unknown` and are narrowed with the
// harness guards, so no generated symbol is imported at type-check time and no `as`/`any`/`!` is
// needed.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, cp, mkdir, mkdtemp, symlink, writeFile } from "node:fs/promises";
import { register } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { pathToFileURL } from "node:url";

import { getResponse, http, HttpResponse, passthrough, RequestHandler } from "msw";
import { setupServer } from "msw/node";

import { encodeMultipart } from "../serialize.ts";
import { requiredFunction, requiredRecord, type ExportedFunction } from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");
const fixtureSource = path.join(repoRoot, "fixtures/msw-showcase-3.1");
const emptyPathFixtureSource = path.join(repoRoot, "fixtures/msw-empty-path-3.1");
const transformFixtureSource = path.join(repoRoot, "fixtures/transform-msw-3.1");
const rulesFixtureSource = path.join(repoRoot, "fixtures/rules-3.2");
const methodsFixtureSource = path.join(repoRoot, "fixtures/methods-3.2");

const BASE = "https://api.test/v1";

let getPetMockHandler: ExportedFunction;
let headHealthMockHandler: ExportedFunction;
let getReportMockHandler: ExportedFunction;
let createPetMockHandler: ExportedFunction;
let uploadMultipartMockHandler: ExportedFunction;
let getEmptyMatrixHandler: ExportedFunction;
let getOddLiteralHandler: ExportedFunction;
let getLiteralOnlyHandler: ExportedFunction;
let getUserCommentsHandler: ExportedFunction;
let getRepoIssuesHandler: ExportedFunction;
let getLatestEventHandler: ExportedFunction;
let getLatestEvent: ExportedFunction;
let createTransformTransport: ExportedFunction;
let getReservedPetHandler: ExportedFunction;
let getReservedPet: ExportedFunction;
let createReservedTransport: ExportedFunction;
// The methods fixture's client and handler exports, by export name.
const methodExports = new Map<string, ExportedFunction>();
let readFramesHandler: ExportedFunction;
let readFrames: ExportedFunction;
let createFramesTransport: ExportedFunction;

// An OpenAPI 3.2 response streamed one image part at a time (§4.15.4.8), declared under a boundary the server never uses.
const MULTIPART_STREAM_DOCUMENT = {
  openapi: "3.2.0",
  info: { title: "frames", version: "1" },
  servers: [{ url: "https://api.test/v1" }],
  paths: {
    "/frames": {
      get: {
        operationId: "readFrames",
        responses: {
          "200": {
            description: "each frame as it is captured",
            content: {
              "multipart/mixed; boundary=declared": {
                itemSchema: {},
                itemEncoding: { contentType: "image/png" },
              },
            },
          },
        },
      },
    },
  },
};
const MULTIPART_STREAM_CONFIG = [
  "schemaVersion: 1",
  "input:",
  "  path: ./openapi.yaml",
  "output: ./generated-msw",
  "artifacts:",
  "  types: true",
  "  client: true",
  "  msw: true",
  "client:",
  "  authEnforcement: types",
  "  baseUrl:",
  "    source: runtime",
  "validation:",
  "  engine: 'off'",
  "  unchecked: allow",
  "",
].join("\n");

// Registered last, so it only answers when no generated handler matched. That makes "did our
// matcher match?" an observable fact rather than an inference from an unhandled-request warning.
const fellThrough = http.all(/^https:\/\/(?:api|other|staging)\.test\//u, () =>
  HttpResponse.text("fell-through", { status: 599 }),
);

const server = setupServer();

before(async () => {
  try {
    await access(binary, constants.X_OK);
  } catch {
    throw new Error(`msw E2E requires ${binary}; run \`cargo build -p oasts\` before this suite`);
  }

  const temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-msw-e2e-"));
  const fixtureRoot = path.join(temporaryRoot, "msw-showcase-3.1");
  const emptyPathFixtureRoot = path.join(temporaryRoot, "msw-empty-path-3.1");
  const transformFixtureRoot = path.join(temporaryRoot, "transform-msw-3.1");
  const rulesFixtureRoot = path.join(temporaryRoot, "rules-3.2");
  const methodsFixtureRoot = path.join(temporaryRoot, "methods-3.2");
  await cp(fixtureSource, fixtureRoot, { recursive: true });
  await cp(emptyPathFixtureSource, emptyPathFixtureRoot, { recursive: true });
  await cp(transformFixtureSource, transformFixtureRoot, { recursive: true });
  await cp(rulesFixtureSource, rulesFixtureRoot, { recursive: true });
  await cp(methodsFixtureSource, methodsFixtureRoot, { recursive: true });
  execFileSync(binary, ["generate", "--config", "oasts-msw.yaml"], {
    cwd: fixtureRoot,
    stdio: "pipe",
  });
  execFileSync(binary, ["generate", "--config", "oasts-msw.yaml"], {
    cwd: emptyPathFixtureRoot,
    stdio: "pipe",
  });
  execFileSync(binary, ["generate", "--config", "oasts-msw.yaml"], {
    cwd: transformFixtureRoot,
    stdio: "pipe",
  });
  execFileSync(binary, ["generate", "--config", "oasts-msw.yaml"], {
    cwd: rulesFixtureRoot,
    stdio: "pipe",
  });
  execFileSync(binary, ["generate", "--config", "oasts-msw.yaml"], {
    cwd: methodsFixtureRoot,
    stdio: "pipe",
  });
  const multipartStreamRoot = path.join(temporaryRoot, "multipart-stream-3.2");
  await mkdir(multipartStreamRoot);
  // JSON is YAML, so the document is written as it is declared above.
  await writeFile(
    path.join(multipartStreamRoot, "openapi.yaml"),
    JSON.stringify(MULTIPART_STREAM_DOCUMENT),
  );
  await writeFile(path.join(multipartStreamRoot, "oasts-msw.yaml"), MULTIPART_STREAM_CONFIG);
  execFileSync(binary, ["generate", "--config", "oasts-msw.yaml"], {
    cwd: multipartStreamRoot,
    stdio: "pipe",
  });
  // Emitted handlers import `msw` bare, the way a consumer's would. Nothing resolves that from a
  // temp directory, so the runtime workspace's install is linked in beside the generated tree.
  const fixtureModules = path.join(fixtureRoot, "node_modules");
  try {
    await access(fixtureModules);
  } catch {
    await symlink(path.resolve(import.meta.dirname, "../node_modules"), fixtureModules, "dir");
  }
  const generatedRoot = path.join(fixtureRoot, "generated-msw");
  const emptyPathGeneratedRoot = path.join(emptyPathFixtureRoot, "generated-msw");
  const transformGeneratedRoot = path.join(transformFixtureRoot, "generated-msw");
  await cp(emptyPathGeneratedRoot, path.join(generatedRoot, "empty-path"), { recursive: true });
  await cp(transformGeneratedRoot, path.join(generatedRoot, "transform"), { recursive: true });
  await cp(path.join(rulesFixtureRoot, "generated-msw"), path.join(generatedRoot, "rules"), {
    recursive: true,
  });
  await cp(path.join(methodsFixtureRoot, "generated-msw"), path.join(generatedRoot, "methods"), {
    recursive: true,
  });
  await cp(
    path.join(multipartStreamRoot, "generated-msw"),
    path.join(generatedRoot, "multipart-stream"),
    { recursive: true },
  );

  register(new URL("./resolve-generated.mjs", import.meta.url), {
    data: { generatedRootUrl: pathToFileURL(generatedRoot).href },
  });
  const load = async (base: string): Promise<unknown> =>
    import(pathToFileURL(path.join(generatedRoot, `msw/handlers/${base}.ts`)).href);

  getPetMockHandler = requiredFunction(await load("getpetmock"), "getPetMockHandler");
  headHealthMockHandler = requiredFunction(await load("headhealthmock"), "headHealthMockHandler");
  getReportMockHandler = requiredFunction(await load("getreportmock"), "getReportMockHandler");
  createPetMockHandler = requiredFunction(await load("createpetmock"), "createPetMockHandler");
  uploadMultipartMockHandler = requiredFunction(
    await load("uploadmultipartmock"),
    "uploadMultipartMockHandler",
  );
  const loadEmptyPath = async (base: string): Promise<unknown> =>
    import(pathToFileURL(path.join(generatedRoot, `empty-path/msw/handlers/${base}.ts`)).href);
  getEmptyMatrixHandler = requiredFunction(
    await loadEmptyPath("getemptymatrix"),
    "getEmptyMatrixHandler",
  );
  getOddLiteralHandler = requiredFunction(
    await loadEmptyPath("getoddliteral"),
    "getOddLiteralHandler",
  );
  getLiteralOnlyHandler = requiredFunction(
    await loadEmptyPath("getliteralonly"),
    "getLiteralOnlyHandler",
  );
  getUserCommentsHandler = requiredFunction(
    await loadEmptyPath("getusercomments"),
    "getUserCommentsHandler",
  );
  getRepoIssuesHandler = requiredFunction(
    await loadEmptyPath("getrepoissues"),
    "getRepoIssuesHandler",
  );
  getLatestEventHandler = requiredFunction(
    await import(
      pathToFileURL(path.join(generatedRoot, "transform/msw/handlers/getlatestevent.ts")).href
    ),
    "getLatestEventHandler",
  );
  getLatestEvent = requiredFunction(
    await import(
      pathToFileURL(path.join(generatedRoot, "transform/client/operations/getlatestevent.ts")).href
    ),
    "getLatestEvent",
  );
  createTransformTransport = requiredFunction(
    await import(pathToFileURL(path.join(generatedRoot, "transform/runtime/transport.ts")).href),
    "createTransport",
  );
  const loadMethods = async (module: string, names: readonly string[]): Promise<void> => {
    const loaded: unknown = await import(
      pathToFileURL(path.join(generatedRoot, `methods/${module}.ts`)).href
    );
    for (const name of names) {
      methodExports.set(name, requiredFunction(loaded, name));
    }
  };
  await loadMethods("runtime/transport", ["createTransport"]);
  for (const operation of [
    "listItems",
    "searchItems",
    "queryItem",
    "copyItems",
    "purgeItemsByItemId",
    "xPurgeItemsByItemId",
  ]) {
    await loadMethods(`client/operations/${operation.toLowerCase()}`, [operation]);
    await loadMethods(`msw/handlers/${operation.toLowerCase()}`, [`${operation}Handler`]);
  }
  // Operations whose methods MSW cannot mock still get a client function.
  for (const operation of ["traceLocks", "connectLocks", "patchDrafts", "method7061746368Drafts"]) {
    await loadMethods(`client/operations/${operation.toLowerCase()}`, [operation]);
  }

  const loadRules = async (relative: string): Promise<unknown> =>
    import(pathToFileURL(path.join(generatedRoot, "rules", relative)).href);
  getReservedPetHandler = requiredFunction(
    await loadRules("msw/handlers/getpet.ts"),
    "getPetHandler",
  );
  getReservedPet = requiredFunction(await loadRules("client/operations/getpet.ts"), "getPet");
  createReservedTransport = requiredFunction(
    await loadRules("runtime/transport.ts"),
    "createTransport",
  );

  const loadMultipartStream = async (relative: string): Promise<unknown> =>
    import(pathToFileURL(path.join(generatedRoot, "multipart-stream", relative)).href);
  readFramesHandler = requiredFunction(
    await loadMultipartStream("msw/handlers/readframes.ts"),
    "readFramesHandler",
  );
  readFrames = requiredFunction(
    await loadMultipartStream("client/operations/readframes.ts"),
    "readFrames",
  );
  createFramesTransport = requiredFunction(
    await loadMultipartStream("runtime/transport.ts"),
    "createTransport",
  );

  server.listen({ onUnhandledFrame: "bypass" });
});

after(() => {
  server.close();
});

/**
 * Narrows a factory's return, which crosses the dynamic-import boundary as `unknown`.
 *
 * `instanceof` rather than a structural check: MSW's handler type is nominal, so a shape test
 * would need a cast to satisfy `server.use`, and the point of this suite is that the generated
 * factories really do produce MSW handlers.
 */
function asHandler(value: unknown): RequestHandler {
  if (!(value instanceof RequestHandler)) {
    throw new TypeError("a handler factory must return an MSW request handler");
  }
  return value;
}

function use(...handlers: unknown[]): void {
  server.resetHandlers();
  // The fall-through catch-all is always last: MSW resolves first match wins.
  server.use(...handlers.map(asHandler), fellThrough);
}

async function expectBodyError(
  factory: ExportedFunction,
  request: Request,
  code: string,
  applicationPath: readonly string[] | null,
): Promise<void> {
  let resolverCalled = false;
  let handlerError: Error | undefined;
  const captureError = ({ error }: { readonly error: Error }): void => {
    handlerError = error;
  };
  server.events.on("unhandledException", captureError);
  const originalConsoleError = console.error;
  console.error = () => undefined;
  try {
    use(
      factory(() => {
        resolverCalled = true;
        return undefined;
      }),
    );
    const response = await fetch(request);
    assert.equal(response.status, 500);
  } finally {
    console.error = originalConsoleError;
    server.events.removeListener("unhandledException", captureError);
  }

  assert.equal(resolverCalled, false);
  assert.ok(handlerError instanceof Error);
  const error = requiredRecord(handlerError, "handler error");
  assert.equal(error["name"], "OastsHandlerError");
  assert.equal(error["code"], code);
  assert.deepEqual(error["applicationPath"], applicationPath);
}

test("a documented JSON response carries its declared content type", async () => {
  use(
    getPetMockHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({
        match: 200,
        status: 200,
        contentType: "application/json",
        body: { id: 7, name: "Bella" },
      });
    }),
  );

  const response = await fetch(`${BASE}/pets/7`);
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "application/json");
  assert.deepEqual(await response.json(), { id: 7, name: "Bella" });
});

test("MSW application dates round-trip through the wire into generated client dates", async () => {
  const occurredAt = new Date("2024-03-01T12:00:00.000Z");
  use(
    getLatestEventHandler(
      (input: unknown) => {
        const respond = requiredFunction(input, "respond");
        return respond({
          match: 200,
          status: 200,
          contentType: "application/json",
          body: { id: "e1", occurredAt },
        });
      },
      { baseUrl: BASE },
    ),
  );

  const wireResponse = await fetch(`${BASE}/events/latest`);
  const wireBody = requiredRecord(await wireResponse.json(), "wire response");
  assert.equal(wireBody.occurredAt, occurredAt.toISOString());

  const transport = createTransformTransport({ baseUrl: BASE });
  const result = requiredRecord(await getLatestEvent(transport, {}), "getLatestEvent result");
  const data = requiredRecord(result.data, "getLatestEvent data");
  assert.ok(data.occurredAt instanceof Date, "occurredAt should decode to a Date");
  assert.equal(data.occurredAt.getTime(), occurredAt.getTime());
});

test("a second media entry on the same status selects its own content type", async () => {
  use(
    getPetMockHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({ match: 200, status: 200, contentType: "text/plain", body: "Bella" });
    }),
  );

  const response = await fetch(`${BASE}/pets/7`);
  assert.equal(response.headers.get("content-type"), "text/plain");
  assert.equal(await response.text(), "Bella");
});

test("a no-payload branch sends zero bytes and no content type", async () => {
  use(
    getPetMockHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({ match: 204, status: 204 });
    }),
  );

  const response = await fetch(`${BASE}/pets/7`);
  assert.equal(response.status, 204);
  assert.equal(response.headers.get("content-type"), null);
  assert.equal((await response.arrayBuffer()).byteLength, 0);
});

test("a bodyless operation answers without a body", async () => {
  use(
    headHealthMockHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({ match: 200, status: 200 });
    }),
  );

  const response = await fetch(`${BASE}/health`, { method: "HEAD" });
  assert.equal(response.status, 200);
  assert.equal((await response.arrayBuffer()).byteLength, 0);
});

test("generated resolvers receive decoded JSON and multipart bodies", async () => {
  use(
    createPetMockHandler((input: unknown) => {
      const fields = requiredRecord(input, "resolver input");
      assert.deepEqual(requiredRecord(fields["body"], "JSON body"), { name: "Bella" });
      const respond = requiredFunction(fields, "respond");
      return respond({
        match: 201,
        status: 201,
        contentType: "application/json",
        body: { id: 7, name: "Bella" },
      });
    }),
  );
  const created = await fetch(`${BASE}/pets`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name: "Bella" }),
  });
  assert.equal(created.status, 201);

  const multipart = await encodeMultipart([
    {
      name: "meta",
      contentType: "application/json",
      payload: new TextEncoder().encode(JSON.stringify({ name: "Bella" })),
    },
    {
      name: "file",
      contentType: "application/octet-stream",
      filename: "photo.bin",
      payload: Uint8Array.of(0, 127, 255),
    },
  ]);
  use(
    uploadMultipartMockHandler((input: unknown) => {
      const fields = requiredRecord(input, "resolver input");
      const body = requiredRecord(fields["body"], "multipart body");
      assert.deepEqual(requiredRecord(body["meta"], "meta part"), { name: "Bella" });
      assert.deepEqual(body["file"], Uint8Array.of(0, 127, 255));
      const respond = requiredFunction(fields, "respond");
      return respond({
        match: 200,
        status: 200,
        contentType: "application/json",
        body: { id: 7, name: "Bella" },
      });
    }),
  );
  const multipartBody = new ArrayBuffer(multipart.body.length);
  new Uint8Array(multipartBody).set(multipart.body);
  const uploaded = await fetch(`${BASE}/uploads`, {
    method: "POST",
    headers: { "Content-Type": multipart.contentTypeHeader },
    body: multipartBody,
  });
  assert.equal(uploaded.status, 200);
});

test("malformed request bodies never reach the generated resolver", async () => {
  await expectBodyError(
    createPetMockHandler,
    new Request(`${BASE}/pets`, { method: "POST" }),
    "body-missing",
    null,
  );
  await expectBodyError(
    createPetMockHandler,
    new Request(`${BASE}/pets`, {
      method: "POST",
      body: Uint8Array.of(1),
    }),
    "content-type-mismatch",
    null,
  );
  await expectBodyError(
    createPetMockHandler,
    new Request(`${BASE}/pets`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: "{",
    }),
    "body-decode",
    ["body"],
  );
  await expectBodyError(
    uploadMultipartMockHandler,
    new Request(`${BASE}/uploads`, {
      method: "POST",
      headers: { "Content-Type": "multipart/form-data; boundary=broken" },
      body: "not multipart",
    }),
    "multipart-decode",
    ["body"],
  );
});

test("a range branch answers on any status inside it", async () => {
  use(
    getPetMockHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({
        match: "4XX",
        status: 404,
        contentType: "application/json",
        body: { message: "gone" },
      });
    }),
  );

  const response = await fetch(`${BASE}/pets/7`);
  assert.equal(response.status, 404);
  assert.deepEqual(await response.json(), { message: "gone" });
});

test("binary responses reach the wire as the exact bytes", async () => {
  use(
    getReportMockHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({
        match: 200,
        status: 200,
        contentType: "application/octet-stream",
        body: Uint8Array.of(0, 127, 255),
      });
    }),
  );

  const response = await fetch(`${BASE}/reports/.a.b`);
  assert.equal(response.headers.get("content-type"), "application/octet-stream");
  assert.deepEqual(new Uint8Array(await response.arrayBuffer()), Uint8Array.of(0, 127, 255));
});

test("an empty exploded matrix path matches and projects the empty collection", async () => {
  use(
    getEmptyMatrixHandler((input: unknown) => {
      const params = requiredRecord(requiredRecord(input, "resolver input")["params"], "params");
      assert.deepEqual(params["p"], []);
      const respond = requiredFunction(input, "respond");
      return respond({ match: 204, status: 204 });
    }),
  );

  const response = await fetch(`${BASE}/items/`);
  assert.equal(response.status, 204);
});

test("a literal with matcher syntax, a space and non-ASCII matches as written", async () => {
  use(
    getOddLiteralHandler((input: unknown) => {
      const params = requiredRecord(requiredRecord(input, "resolver input")["params"], "params");
      assert.equal(params["id"], "x");
      const respond = requiredFunction(input, "respond");
      return respond({ match: 204, status: 204 });
    }),
  );

  // The URL parser sends the space and the é percent-encoded; `:`, `*` and `[` go raw.
  const matched = await fetch(`${BASE}/odd/a:b*c[ éx`);
  assert.equal(matched.status, 204);
});

test("a literal-only path matches its literal and nothing the matcher syntax would admit", async () => {
  // No parameter, so no template re-check: MSW's pattern alone decides.
  use(
    getLiteralOnlyHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({ match: 204, status: 204 });
    }),
  );

  const matched = await fetch(`${BASE}/literal/a:b*c[ é`);
  assert.equal(matched.status, 204);

  // Read as a parameter and a wildcard, `:b` and `*` would admit this.
  const decoy = await fetch(`${BASE}/literal/aQRc[ é`);
  assert.equal(decoy.status, 599);
});

test("a parameter in a segment that is not the last one matches", async () => {
  use(
    getUserCommentsHandler((input: unknown) => {
      const params = requiredRecord(requiredRecord(input, "resolver input")["params"], "params");
      const respond = requiredFunction(input, "respond");
      return params["id"] === "1" ? respond({ match: 204, status: 204 }) : undefined;
    }),
    getRepoIssuesHandler((input: unknown) => {
      const params = requiredRecord(requiredRecord(input, "resolver input")["params"], "params");
      const respond = requiredFunction(input, "respond");
      return params["owner"] === "o" && params["repo"] === "r"
        ? respond({ match: 204, status: 204 })
        : undefined;
    }),
  );

  assert.equal((await fetch(`${BASE}/users/1.json/comments`)).status, 204);
  assert.equal((await fetch(`${BASE}/repos/o-r/issues`)).status, 204);
  // The template still decides: a missing suffix or a deeper path falls through.
  assert.equal((await fetch(`${BASE}/users/1.json`)).status, 599);
  assert.equal((await fetch(`${BASE}/users/a/b.json/comments`)).status, 599);
});

test("origin is enforced: the same path on another host is not intercepted", async () => {
  use(
    getPetMockHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({ match: 204, status: 204 });
    }),
  );

  const matched = await fetch(`${BASE}/pets/7`);
  assert.equal(matched.status, 204);

  // Same path, different origin. Two APIs mocked in one suite must never answer for each other.
  const other = await fetch("https://other.test/v1/pets/7");
  assert.equal(other.status, 599);
  assert.equal(await other.text(), "fell-through");
});

test("a baseUrl override moves the whole matcher", async () => {
  use(
    getPetMockHandler(
      (input: unknown) => {
        const respond = requiredFunction(input, "respond");
        return respond({ match: 204, status: 204 });
      },
      { baseUrl: "https://staging.test/v2" },
    ),
  );

  const overridden = await fetch("https://staging.test/v2/pets/7");
  assert.equal(overridden.status, 204);

  const original = await fetch(`${BASE}/pets/7`);
  assert.equal(original.status, 599);
});

test("returning nothing falls through to the next handler", async () => {
  use(getPetMockHandler(() => undefined));

  const response = await fetch(`${BASE}/pets/7`);
  assert.equal(response.status, 599);
});

const recordPathname =
  (pathnames: string[]) =>
  ({ request }: { readonly request: Request }): void => {
    pathnames.push(new URL(request.url).pathname);
  };

// A near miss must reach MSW's unhandled-request strategy, as it did when the pattern itself was exact.
// No catch-all is registered here, and the server runs the strict strategy, so nothing reaches the network.
test("a request no operation's exact template admits is unhandled, not passed through", async () => {
  const unhandled: string[] = [];
  const matched: string[] = [];
  const recordUnhandled = recordPathname(unhandled);
  const recordMatched = recordPathname(matched);
  let resolverCalls = 0;
  const resolver = (input: unknown): unknown => {
    resolverCalls += 1;
    return requiredFunction(input, "respond")({ match: 204, status: 204 });
  };
  server.close();
  server.listen({ onUnhandledFrame: "error" });
  server.events.on("request:unhandled", recordUnhandled);
  server.events.on("request:match", recordMatched);
  const originalConsoleError = console.error;
  console.error = () => undefined;
  try {
    // With arguments, `resetHandlers` would replace the server's initial handlers for every later test.
    server.resetHandlers();
    server.use(asHandler(getPetMockHandler(resolver)), asHandler(getUserCommentsHandler(resolver)));
    for (const nearMiss of ["/pets/1/photos", "/users/a/b.json/comments"]) {
      await assert.rejects(fetch(`${BASE}${nearMiss}`), TypeError);
    }
    assert.equal((await fetch(`${BASE}/pets/1`)).status, 204);
  } finally {
    console.error = originalConsoleError;
    server.events.removeListener("request:unhandled", recordUnhandled);
    server.events.removeListener("request:match", recordMatched);
    server.resetHandlers();
    server.close();
    server.listen({ onUnhandledFrame: "bypass" });
  }

  // The server's initial handler set is still empty, so no later test inherits these handlers.
  assert.deepEqual(server.listHandlers(), []);
  assert.deepEqual(unhandled, ["/v1/pets/1/photos", "/v1/users/a/b.json/comments"]);
  assert.deepEqual(matched, ["/v1/pets/1"]);
  assert.equal(resolverCalls, 1);
});

test("a by-id handler registered first leaves the list path to the list handler", async () => {
  let byIdCalls = 0;
  use(
    getPetMockHandler((input: unknown) => {
      byIdCalls += 1;
      const respond = requiredFunction(input, "respond");
      return respond({ match: 204, status: 204 });
    }),
    http.get(`${BASE}/pets`, () => HttpResponse.text("list")),
  );

  const list = await fetch(`${BASE}/pets`);
  assert.equal(list.status, 200);
  assert.equal(await list.text(), "list");
  assert.equal(byIdCalls, 0);

  const byId = await fetch(`${BASE}/pets/7`);
  assert.equal(byId.status, 204);
  assert.equal(byIdCalls, 1);
});

test("passthrough survives the wrapper", async () => {
  use(getPetMockHandler(() => passthrough()));

  // passthrough performs the request for real, so it reaches the catch-all's absence rather than
  // the catch-all itself; asserting it does not throw and does not answer 204 is the point.
  const response = await fetch(`${BASE}/pets/7`).catch(() => "network");
  assert.notEqual(response, 204);
});

test("a generator resolver answers a different branch per call", async () => {
  // MSW's own sequencing convention, which the wrapper must not block: this is how a test says
  // "first call succeeds, second one 404s" without registering two handlers.
  use(
    getPetMockHandler(function* (input: unknown) {
      const respond = requiredFunction(input, "respond");
      yield respond({
        match: 200,
        status: 200,
        contentType: "application/json",
        body: { id: 1, name: "first" },
      });
      yield respond({
        match: "4XX",
        status: 404,
        contentType: "application/json",
        body: { message: "second" },
      });
    }),
  );

  const first = await fetch(`${BASE}/pets/1`);
  assert.equal(first.status, 200);
  assert.deepEqual(await first.json(), { id: 1, name: "first" });

  const second = await fetch(`${BASE}/pets/1`);
  assert.equal(second.status, 404);
  assert.deepEqual(await second.json(), { message: "second" });
});

test("a later registered handler overrides an earlier one, as server.use promises", async () => {
  use(
    getPetMockHandler((input: unknown) => {
      const respond = requiredFunction(input, "respond");
      return respond({ match: 204, status: 204 });
    }),
  );
  server.use(
    asHandler(
      getPetMockHandler((input: unknown) => {
        const respond = requiredFunction(input, "respond");
        return respond({
          match: 200,
          status: 200,
          contentType: "application/json",
          body: { id: 2, name: "override" },
        });
      }),
    ),
  );

  const response = await fetch(`${BASE}/pets/2`);
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { id: 2, name: "override" });
});

test("an OpenAPI 3.2 reserved path and cookie value reaches the resolver exactly as the client sent it", async () => {
  // Every reserved character a path segment admits, and every one a cookie value admits.
  const petId = ":@!$&'()*+,;=";
  const session = ":/?#[]@!$&'()*+=";
  let seen: Readonly<Record<string, unknown>> | undefined;
  use(
    getReservedPetHandler(
      (input: unknown) => {
        const resolverInput = requiredRecord(input, "resolver input");
        const request = resolverInput["request"];
        assert.ok(request instanceof Request);
        seen = {
          pathname: new URL(request.url).pathname,
          cookie: request.headers.get("cookie"),
          params: resolverInput["params"],
          cookies: resolverInput["cookies"],
        };
        const respond = requiredFunction(input, "respond");
        return respond({ match: 404, status: 404 });
      },
      { baseUrl: BASE },
    ),
  );

  const transport = createReservedTransport({ baseUrl: BASE });
  const result = requiredRecord(
    await getReservedPet(transport, { path: { petId }, cookie: { session } }),
    "getPet result",
  );
  // The reserved characters crossed the wire raw, and the handler decoded what the client meant.
  assert.deepEqual(seen, {
    pathname: "/v1/pets/:@!$&'()*+,;=",
    cookie: "session=:/?#[]@!$&'()*+=",
    params: { petId },
    cookies: { session },
  });
  assert.equal(result["outcome"], 404);
});

test("an OpenAPI 3.2 reserved path and cookie value sends a pre-encoded triple unchanged and the resolver reads its character", async () => {
  let seen: Readonly<Record<string, unknown>> | undefined;
  use(
    getReservedPetHandler(
      (input: unknown) => {
        const resolverInput = requiredRecord(input, "resolver input");
        const request = resolverInput["request"];
        assert.ok(request instanceof Request);
        seen = {
          pathname: new URL(request.url).pathname,
          cookie: request.headers.get("cookie"),
          params: resolverInput["params"],
          cookies: resolverInput["cookies"],
        };
        const respond = requiredFunction(input, "respond");
        return respond({ match: 404, status: 404 });
      },
      { baseUrl: BASE },
    ),
  );

  const transport = createReservedTransport({ baseUrl: BASE });
  const result = requiredRecord(
    await getReservedPet(transport, { path: { petId: "a%2Fb%" }, cookie: { session: "a%2Cb" } }),
    "getPet result",
  );
  assert.deepEqual(seen, {
    pathname: "/v1/pets/a%2Fb%25",
    cookie: "session=a%2Cb",
    params: { petId: "a/b%" },
    cookies: { session: "a,b" },
  });
  assert.equal(result["outcome"], 404);
});

function methodExport(name: string): ExportedFunction {
  const value = methodExports.get(name);
  if (value === undefined) {
    throw new Error(`methods fixture export ${name} was not loaded`);
  }
  return value;
}

test("a QUERY request reaches the generated QUERY handler with its body, not the GET on its path", async () => {
  const seen: string[] = [];
  use(
    methodExport("listItemsHandler")(
      (input: unknown) => {
        seen.push("GET handler");
        return requiredFunction(
          input,
          "respond",
        )({
          match: 200,
          status: 200,
          contentType: "application/json",
          body: [],
        });
      },
      { baseUrl: BASE },
    ),
    methodExport("searchItemsHandler")(
      (input: unknown) => {
        const request = requiredRecord(input, "resolver input").request;
        if (!(request instanceof Request)) {
          throw new TypeError("resolver input must carry the request");
        }
        const body = requiredRecord(requiredRecord(input, "resolver input").body, "query body");
        seen.push(`${request.method} ${JSON.stringify(body)}`);
        return requiredFunction(
          input,
          "respond",
        )({
          match: 200,
          status: 200,
          contentType: "application/json",
          body: [{ id: "i1", name: String(body.term) }],
        });
      },
      { baseUrl: BASE },
    ),
  );

  const transport = methodExport("createTransport")({ baseUrl: BASE });
  const result = requiredRecord(
    await methodExport("searchItems")(transport, { body: { term: "lamp", limit: 2 } }),
    "searchItems result",
  );
  assert.equal(result.ok, true);
  assert.deepEqual(result.data, [{ id: "i1", name: "lamp" }]);
  assert.deepEqual(seen, ['QUERY {"term":"lamp","limit":2}']);
});

test("a templated QUERY matches its exact path template", async () => {
  use(
    methodExport("queryItemHandler")(
      (input: unknown) => {
        const record = requiredRecord(input, "resolver input");
        const pathParameters = requiredRecord(record.params, "path parameters");
        const body = requiredRecord(record.body, "query body");
        return requiredFunction(
          input,
          "respond",
        )({
          match: 200,
          status: 200,
          contentType: "application/json",
          body: { id: String(pathParameters.itemId), name: String(body.term) },
        });
      },
      { baseUrl: BASE },
    ),
  );

  const transport = methodExport("createTransport")({ baseUrl: BASE });
  const result = requiredRecord(
    await methodExport("queryItem")(transport, { path: { itemId: "i9" }, body: { term: "desk" } }),
    "queryItem result",
  );
  assert.equal(result.ok, true);
  assert.deepEqual(result.data, { id: "i9", name: "desk" });
  const miss = await fetch(`${BASE}/items/i9/extra`, { method: "QUERY", body: "{}" });
  assert.equal(miss.status, 599);
});

function recordingResolver(seen: string[], status: 201 | 204) {
  return (input: unknown) => {
    const request = requiredRecord(input, "resolver input").request;
    if (!(request instanceof Request)) {
      throw new TypeError("resolver input must carry the request");
    }
    seen.push(request.method);
    return requiredFunction(
      input,
      "respond",
    )(
      status === 201
        ? {
            match: 201,
            status: 201,
            contentType: "application/json",
            body: { id: "copy", name: request.headers.get("Destination") ?? "" },
          }
        : { match: 204, status: 204 },
    );
  };
}

test("a custom method Node can parse is sent and intercepted with its declared spelling", async () => {
  const seen: string[] = [];
  use(methodExport("copyItemsHandler")(recordingResolver(seen, 201), { baseUrl: BASE }));

  const transport = methodExport("createTransport")({ baseUrl: BASE });
  const copied = requiredRecord(
    await methodExport("copyItems")(transport, { header: { Destination: "shelf" } }),
    "copyItems result",
  );
  assert.deepEqual(copied.data, { id: "copy", name: "shelf" });
  assert.deepEqual(seen, ["COPY"]);
});

// Under `setupServer` MSW reads each request back through Node's HTTP parser, which knows only the uppercase methods in `http.METHODS`, so `purge` and `X-PURGE` never reach a handler there. The generated client and handlers are joined through MSW's own `getResponse` instead, which is how a browser's service worker hands a request to the same handlers.
test("lowercase and hyphenated custom methods reach their handlers with the spelling they are sent in", async () => {
  const seen: string[] = [];
  const handlers = [
    methodExport("purgeItemsByItemIdHandler")(recordingResolver(seen, 204), { baseUrl: BASE }),
    methodExport("xPurgeItemsByItemIdHandler")(recordingResolver(seen, 204), { baseUrl: BASE }),
  ].map(asHandler);
  const sent: string[] = [];
  const transport = methodExport("createTransport")({
    baseUrl: BASE,
    fetch: async (request: Request) => {
      sent.push(request.method);
      return (await getResponse(handlers, request)) ?? new Response("unhandled", { status: 599 });
    },
  });
  for (const operation of ["purgeItemsByItemId", "xPurgeItemsByItemId"]) {
    const result = requiredRecord(
      await methodExport(operation)(transport, { path: { itemId: "i1" } }),
      `${operation} result`,
    );
    assert.equal(result.outcome, 204, operation);
  }
  assert.deepEqual(sent, ["purge", "X-PURGE"]);
  assert.deepEqual(seen, ["purge", "X-PURGE"]);
});

// Fetch uppercases only DELETE, GET, HEAD, OPTIONS, POST and PUT, so a lowercase `patch` key goes out as written and stays apart from the fixed `patch` field, which is sent as `PATCH`.
test("a lowercase patch key is sent as written beside the fixed patch", async () => {
  const sent: string[] = [];
  const transport = methodExport("createTransport")({
    baseUrl: BASE,
    fetch: async (request: Request) => {
      sent.push(request.method);
      return new Response(null, { status: 204 });
    },
  });
  for (const operation of ["patchDrafts", "method7061746368Drafts"]) {
    const result = requiredRecord(
      await methodExport(operation)(transport, {}),
      `${operation} result`,
    );
    assert.equal(result["outcome"], 204, operation);
  }
  assert.deepEqual(sent, ["PATCH", "patch"]);
});

// Fetch forbids `TRACE`, `CONNECT` and `TRACK`, so `new Request` refuses them before anything is sent, and the client reports a request it could not encode rather than throwing; the generated MSW tree has no handler for either.
test("a CONNECT operation fails to encode in the client exactly as a TRACE one does", async () => {
  const sent: string[] = [];
  const transport = methodExport("createTransport")({
    baseUrl: BASE,
    fetch: async (request: Request) => {
      sent.push(request.method);
      return new Response(null, { status: 204 });
    },
  });
  for (const [operation, method] of [
    ["traceLocks", "TRACE"],
    ["connectLocks", "CONNECT"],
  ] as const) {
    const result = requiredRecord(
      await methodExport(operation)(transport, {}),
      `${operation} result`,
    );
    assert.equal(result["ok"], false, operation);
    assert.equal(result["outcome"], "request-encode", operation);
    assert.match(String(result["message"]), new RegExp(`'${method}'`, "u"), operation);
    assert.ok(result["cause"] instanceof TypeError, operation);
  }
  assert.deepEqual(sent, []);
});

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    Symbol.asyncIterator in value &&
    typeof value[Symbol.asyncIterator] === "function"
  );
}

test("an OpenAPI 3.2 multipart stream a resolver answers as a ReadableStream of parts reaches the generated client part by part", async () => {
  const encoder = new TextEncoder();
  let pulls = 0;
  const frames = new ReadableStream<Uint8Array>(
    {
      pull(controller) {
        pulls += 1;
        if (pulls === 1) {
          controller.enqueue(encoder.encode("frame one"));
        } else if (pulls === 2) {
          controller.enqueue(encoder.encode("frame two"));
        } else {
          controller.close();
        }
      },
    },
    { highWaterMark: 0 },
  );
  // Safari ships no async iteration of streams, so the handler must read this one through its reader.
  Object.defineProperty(frames, Symbol.asyncIterator, {
    value: () => {
      throw new TypeError("this stream cannot be async-iterated");
    },
  });
  let accept: string | null = null;
  use(
    readFramesHandler(
      (input: unknown) => {
        const request = requiredRecord(input, "resolver input")["request"];
        assert.ok(request instanceof Request);
        accept = request.headers.get("accept");
        const respond = requiredFunction(input, "respond");
        return respond({
          match: 200,
          status: 200,
          contentType: "multipart/mixed;boundary=declared",
          body: frames,
        });
      },
      { baseUrl: BASE },
    ),
  );

  const result = requiredRecord(
    await readFrames(createFramesTransport({ baseUrl: BASE })),
    "readFrames result",
  );
  assert.equal(result["outcome"], 200);
  // The client asks for the stream without the boundary it was declared under, since the server frames it under its own.
  assert.equal(accept, "multipart/mixed");
  const data = result["data"];
  assert.ok(isAsyncIterable(data));
  const parts: string[] = [];
  const decoder = new TextDecoder();
  for await (const part of data) {
    assert.ok(part instanceof Uint8Array);
    parts.push(decoder.decode(part));
  }
  assert.deepEqual(parts, ["frame one", "frame two"]);
  assert.equal(pulls, 3);
});
