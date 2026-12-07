// Request validation of content-discriminated bodies, under both validation engines: each form or positional arm is checked under the media its wrapper names (fixtures/media-validation-3.1 and fixtures/encoding-3.2), and a required body that is left out or passed as `null` resolves with request-encode rather than throwing from a check that reads through it.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, cp, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { register } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, beforeEach, test } from "node:test";
import { pathToFileURL } from "node:url";

import { requiredFunction, requiredRecord, type ExportedFunction } from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");

// The fixture each operation comes from, with the extra client settings its own config carries.
const FIXTURES = [
  {
    name: "media-validation-3.1",
    clientExtra: "  baseUrl:\n    source: runtime\n",
    operations: ["submitAvatar", "submitCover", "submitProfile", "submitTagged", "submitTags"],
  },
  {
    name: "encoding-3.2",
    clientExtra: "",
    operations: ["sendBlob", "sendLabels", "sendParcel", "sendTriple"],
  },
] as const;

function zodConfig(clientExtra: string): string {
  return `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated-zod
artifacts:
  types: true
  client: true
  zod: true
client:
  authEnforcement: types
${clientExtra}validation:
  engine: zod
  request: true
  response: true
  unchecked: allow
`;
}

type Engine = "generated" | "zod";
type Client = {
  readonly createTransport: ExportedFunction;
  readonly operations: ReadonlyMap<string, ExportedFunction>;
};
type Sent = {
  readonly url: string;
  readonly contentType: string | null;
  readonly body: Uint8Array<ArrayBuffer>;
};
type Issue = { readonly message: string; readonly path: readonly (string | number)[] };

const BASE_URL = "https://discriminated.example.test";
const sent: Sent[] = [];
const clients = new Map<Engine, Client>();
let temporaryRoot: string;

async function loadClient(trees: readonly string[]): Promise<Client> {
  const operations = new Map<string, ExportedFunction>();
  let createTransport: ExportedFunction | undefined;
  for (const [index, fixture] of FIXTURES.entries()) {
    const root = trees[index];
    assert.ok(root, fixture.name);
    for (const name of fixture.operations) {
      const module: unknown = await import(
        pathToFileURL(path.join(root, `client/operations/${name.toLowerCase()}.ts`)).href
      );
      operations.set(name, requiredFunction(module, name));
    }
    const transportModule: unknown = await import(
      pathToFileURL(path.join(root, "runtime/transport.ts")).href
    );
    createTransport ??= requiredFunction(transportModule, "createTransport");
  }
  assert.ok(createTransport);
  return { createTransport, operations };
}

before(async () => {
  try {
    await access(binary, constants.X_OK);
  } catch {
    throw new Error(
      `discriminated validation E2E requires ${binary}; run \`cargo build -p oasts\` before this suite`,
    );
  }
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-discriminated-validation-e2e-"));
  for (const fixture of FIXTURES) {
    const fixtureRoot = path.join(temporaryRoot, fixture.name);
    await cp(path.join(repoRoot, "fixtures", fixture.name), fixtureRoot, { recursive: true });
    await symlink(
      path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
      path.join(fixtureRoot, "node_modules"),
    );
    await writeFile(path.join(fixtureRoot, "oasts-zod.yaml"), zodConfig(fixture.clientExtra));
    for (const config of ["oasts.yaml", "oasts-zod.yaml"]) {
      execFileSync(binary, ["generate", "--config", config], { cwd: fixtureRoot, stdio: "pipe" });
    }
  }
  register(new URL("./resolve-generated.mjs", import.meta.url), {
    data: { generatedRootUrl: pathToFileURL(temporaryRoot).href },
  });
  const trees = (output: string) =>
    FIXTURES.map((fixture) => path.join(temporaryRoot, fixture.name, output));
  clients.set("generated", await loadClient(trees("generated")));
  clients.set("zod", await loadClient(trees("generated-zod")));
});

beforeEach(() => {
  sent.length = 0;
});

after(async () => {
  await rm(temporaryRoot, { recursive: true, force: true });
});

async function call(engine: Engine, name: string, body: unknown): Promise<Record<string, unknown>> {
  const client = clients.get(engine);
  assert.ok(client, engine);
  const operation = client.operations.get(name);
  assert.ok(operation, name);
  const transport = client.createTransport({
    baseUrl: BASE_URL,
    fetch: async (request: Request) => {
      sent.push({
        url: request.url,
        contentType: request.headers.get("content-type"),
        body: new Uint8Array(await request.arrayBuffer()),
      });
      return new Response(null, { status: 204 });
    },
  });
  return { ...requiredRecord(await operation(transport, { body }), `${name} result`) };
}

// The generated engine's issues are compared whole; the zod engine words its messages itself, so only its paths are compared.
function assertIssues(engine: Engine, result: Record<string, unknown>, issues: readonly Issue[]) {
  assert.equal(result["outcome"], "request-validation", JSON.stringify(result));
  if (engine === "generated") {
    assert.deepEqual(result["issues"], issues);
    return;
  }
  const reported = result["issues"];
  assert.ok(Array.isArray(reported), JSON.stringify(result));
  assert.deepEqual(
    reported.map((entry: unknown) => requiredRecord(entry, "issue")["path"]),
    issues.map((entry) => entry.path),
  );
}

function onlySent(): Sent {
  assert.equal(sent.length, 1, JSON.stringify(sent.map((request) => request.url)));
  const [request] = sent;
  assert.ok(request);
  return request;
}

async function formEntries(request: Sent): Promise<[string, string][]> {
  assert.match(request.contentType ?? "", /^multipart\/form-data; boundary=/u);
  const form = await new Response(request.body, {
    headers: { "content-type": request.contentType ?? "" },
  }).formData();
  const entries: [string, string][] = [];
  for (const [name, value] of form) {
    entries.push([name, typeof value === "string" ? value : `${value.name}:${await value.text()}`]);
  }
  return entries;
}

// Each part of a multipart body of the given media: the name its Content-Disposition gives it (empty when it has none), the Content-Type it was sent under, and its payload.
function multipartParts(request: Sent, media: string): [string, string, string][] {
  const boundary = /^([^;]+); boundary=(.+)$/u.exec(request.contentType ?? "");
  assert.equal(boundary?.[1], media, String(request.contentType));
  const text = new TextDecoder().decode(request.body);
  const segments = text.split(`--${boundary?.[2]}`);
  assert.equal(segments.at(-1), "--");
  return segments.slice(1, -1).map((segment) => {
    const split = segment.indexOf("\r\n\r\n");
    const headers = segment.slice(0, split);
    const name = /\r\ncontent-disposition: form-data; name="([^"]*)"/iu.exec(headers)?.[1] ?? "";
    const contentType = /\r\ncontent-type: ([^\r]+)/iu.exec(headers)?.[1] ?? "";
    return [name, contentType, segment.slice(split + 4, -2)];
  });
}

const png = () => new File(["png"], "portrait.png");

// Each case is an arm past its schema, with every issue the generated engine reports for it; an optional field left out reports nothing.
const REFUSED: readonly {
  readonly name: string;
  readonly operation: string;
  readonly body: unknown;
  readonly issues: readonly Issue[];
}[] = [
  {
    name: "a form-data arm past both of its field limits",
    operation: "submitProfile",
    body: {
      contentType: "multipart/form-data",
      body: { name: "abcd", nickname: "x", portrait: png() },
    },
    issues: [
      { message: "longer than maxLength 3", path: ["body", "body", "name"] },
      { message: "shorter than minLength 2", path: ["body", "body", "nickname"] },
    ],
  },
  {
    name: "a form-data arm past its name limit with its optional field left out",
    operation: "submitProfile",
    body: { contentType: "multipart/form-data", body: { name: "abcd" } },
    issues: [{ message: "longer than maxLength 3", path: ["body", "body", "name"] }],
  },
  {
    name: "a urlencoded arm past both of its field limits",
    operation: "submitProfile",
    body: { contentType: "application/x-www-form-urlencoded", body: { name: "abcd", city: "x" } },
    issues: [
      { message: "longer than maxLength 3", path: ["body", "body", "name"] },
      { message: "shorter than minLength 2", path: ["body", "body", "city"] },
    ],
  },
  {
    name: "a urlencoded arm past its name limit with its optional field left out",
    operation: "submitProfile",
    body: { contentType: "application/x-www-form-urlencoded", body: { name: "abcd" } },
    issues: [{ message: "longer than maxLength 3", path: ["body", "body", "name"] }],
  },
  {
    name: "a positional arm with a long leading part, a short trailing part and five parts",
    operation: "sendParcel",
    body: { contentType: "multipart/mixed", body: ["abcd", "ok", "x", "yy", "zz"] },
    issues: [
      { message: "longer than maxLength 3", path: ["body", "body", 0] },
      { message: "shorter than minLength 2", path: ["body", "body", 2] },
      { message: "more items than maxItems 4", path: ["body", "body"] },
    ],
  },
];

// A body left out reaches the encoder's own presence check, and a `null` one the encoder's check of its shape; neither throws from request validation.
const MISSING: readonly {
  readonly name: string;
  readonly operation: string;
  readonly body: unknown;
  readonly message: string;
}[] = [
  {
    name: "a required discriminated body left out",
    operation: "submitProfile",
    body: undefined,
    message: "required request body is missing",
  },
  {
    name: "a required discriminated body with a positional arm left out",
    operation: "sendParcel",
    body: undefined,
    message: "required request body is missing",
  },
  {
    name: "a required form body left out",
    operation: "submitAvatar",
    body: undefined,
    message: "required request body is missing",
  },
  {
    name: "a required positional body left out",
    operation: "sendTriple",
    body: undefined,
    message: "required request body is missing",
  },
  {
    name: "a required discriminated body passed as null",
    operation: "submitProfile",
    body: null,
    message: "content-discriminated body requires a wrapper",
  },
  {
    name: "a required discriminated body with a positional arm passed as null",
    operation: "sendParcel",
    body: null,
    message: "content-discriminated body requires a wrapper",
  },
  {
    name: "a required form body passed as null",
    operation: "submitAvatar",
    body: null,
    message: "multipart body must be an object",
  },
  {
    name: "a required positional body passed as null",
    operation: "sendTriple",
    body: null,
    message: "positional multipart body must be an array",
  },
  {
    name: "an optional positional body passed as null",
    operation: "sendLabels",
    body: null,
    message: "positional multipart body must be an array",
  },
  {
    name: "a form-data wrapper whose body is null",
    operation: "submitProfile",
    body: { contentType: "multipart/form-data", body: null },
    message: "multipart body must be an object",
  },
  {
    name: "a urlencoded wrapper whose body is null",
    operation: "submitProfile",
    body: { contentType: "application/x-www-form-urlencoded", body: null },
    message: "form-urlencoded body must be an object",
  },
  {
    name: "a positional wrapper whose body is null",
    operation: "sendParcel",
    body: { contentType: "multipart/mixed", body: null },
    message: "positional multipart body must be an array",
  },
];

// A required repeated field whose parts each pick their media is a list of wrappers, read item by item; a missing or `null` list, or a `null` item, is reported rather than read through. Each case runs as the body's only media and under the form arm of a discriminated body.
const REPEATED: readonly {
  readonly name: string;
  readonly tags: { readonly tags?: unknown };
  readonly issue: { readonly message: string; readonly at: readonly (string | number)[] };
}[] = [
  {
    name: "a missing repeated wrapped field",
    tags: {},
    issue: { message: "expected type array", at: ["tags"] },
  },
  {
    name: "a null repeated wrapped field",
    tags: { tags: null },
    issue: { message: "expected type array", at: ["tags"] },
  },
  {
    name: "a null item of a repeated wrapped field",
    tags: { tags: [null] },
    issue: { message: "expected type string", at: ["tags", 0] },
  },
];

// The same field as the body's only media and under a discriminated body's form arm: how to wrap its form, and where its issues start.
const TAGGED: readonly {
  readonly label: string;
  readonly operation: string;
  readonly url: string;
  readonly wrap: (form: unknown) => unknown;
  readonly root: readonly string[];
}[] = [
  {
    label: "as the only media",
    operation: "submitTags",
    url: `${BASE_URL}/tags`,
    wrap: (form) => form,
    root: ["body"],
  },
  {
    label: "under a form arm",
    operation: "submitTagged",
    url: `${BASE_URL}/tagged`,
    wrap: (form) => ({ contentType: "multipart/form-data", body: form }),
    root: ["body", "body"],
  },
];

for (const engine of ["generated", "zod"] as const) {
  for (const refused of REFUSED) {
    test(`${engine}: ${refused.name} resolves with request-validation at its fields`, async () => {
      const result = await call(engine, refused.operation, refused.body);
      assertIssues(engine, result, refused.issues);
      assert.deepEqual(sent, []);
    });
  }

  // The same name, one character past `maxLength`, is refused under every object arm and sent under the text arm, whose schema the client does not check.
  test(`${engine}: the check follows the media the wrapper names`, async () => {
    for (const contentType of [
      "application/json",
      "multipart/form-data",
      "application/x-www-form-urlencoded",
    ]) {
      const result = await call(engine, "submitProfile", { contentType, body: { name: "abcd" } });
      assertIssues(engine, result, [
        { message: "longer than maxLength 3", path: ["body", "body", "name"] },
      ]);
    }
    assert.deepEqual(sent, []);
    const result = await call(engine, "submitProfile", { contentType: "text/plain", body: "abcd" });
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    const request = onlySent();
    assert.equal(request.url, `${BASE_URL}/profiles`);
    assert.equal(request.contentType, "text/plain");
    assert.equal(new TextDecoder().decode(request.body), "abcd");
  });

  test(`${engine}: a form-data arm within its limits is sent, and one character more is refused`, async () => {
    const refused = await call(engine, "submitProfile", {
      contentType: "multipart/form-data",
      body: { name: "Adam", nickname: "Al" },
    });
    assertIssues(engine, refused, [
      { message: "longer than maxLength 3", path: ["body", "body", "name"] },
    ]);
    assert.deepEqual(sent, []);
    const result = await call(engine, "submitProfile", {
      contentType: "multipart/form-data",
      body: { name: "Ada", nickname: "Al", portrait: png() },
    });
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    const request = onlySent();
    assert.equal(request.url, `${BASE_URL}/profiles`);
    assert.deepEqual(await formEntries(request), [
      ["name", "Ada"],
      ["nickname", "Al"],
      ["portrait", "portrait.png:png"],
    ]);
  });

  test(`${engine}: a urlencoded arm within its limits is sent, and one character more is refused`, async () => {
    const refused = await call(engine, "submitProfile", {
      contentType: "application/x-www-form-urlencoded",
      body: { name: "Adam", city: "Oslo" },
    });
    assertIssues(engine, refused, [
      { message: "longer than maxLength 3", path: ["body", "body", "name"] },
    ]);
    assert.deepEqual(sent, []);
    const result = await call(engine, "submitProfile", {
      contentType: "application/x-www-form-urlencoded",
      body: { name: "Ada", city: "Oslo" },
    });
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    const request = onlySent();
    assert.equal(request.url, `${BASE_URL}/profiles`);
    assert.equal(request.contentType, "application/x-www-form-urlencoded");
    assert.equal(new TextDecoder().decode(request.body), "name=Ada&city=Oslo");
  });

  test(`${engine}: a positional arm of four parts is sent, and a fifth part is refused`, async () => {
    const refused = await call(engine, "sendParcel", {
      contentType: "multipart/mixed",
      body: ["Ada", "Bob", "cc", "dd", "ee"],
    });
    assertIssues(engine, refused, [
      { message: "more items than maxItems 4", path: ["body", "body"] },
    ]);
    assert.deepEqual(sent, []);
    const result = await call(engine, "sendParcel", {
      contentType: "multipart/mixed",
      body: ["Ada", "Bob", "cc", "dd"],
    });
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    const request = onlySent();
    assert.equal(request.url, `${BASE_URL}/parcels`);
    assert.deepEqual(multipartParts(request, "multipart/mixed"), [
      ["", "text/plain", "Ada"],
      ["", "text/plain", "Bob"],
      ["", "text/plain", "cc"],
      ["", "text/plain", "dd"],
    ]);
  });

  // Beside a media range every arm's contentType is a plain string, so a form or positional arm is sent as the caller gives it; the JSON arm is still checked.
  test(`${engine}: a form arm beside an image range is sent unchecked, and its JSON arm is checked`, async () => {
    const refused = await call(engine, "submitCover", {
      contentType: "application/json",
      body: { caption: "abcd" },
    });
    assertIssues(engine, refused, [
      { message: "longer than maxLength 3", path: ["body", "body", "caption"] },
    ]);
    assert.deepEqual(sent, []);
    const result = await call(engine, "submitCover", {
      contentType: "multipart/form-data",
      body: { caption: "abcd" },
    });
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    const request = onlySent();
    assert.equal(request.url, `${BASE_URL}/covers`);
    assert.deepEqual(await formEntries(request), [["caption", "abcd"]]);
  });

  test(`${engine}: a positional arm beside a range of every media is sent unchecked, and its JSON arm is checked`, async () => {
    const refused = await call(engine, "sendBlob", {
      contentType: "application/json",
      body: { label: "abcd" },
    });
    assertIssues(engine, refused, [
      { message: "longer than maxLength 3", path: ["body", "body", "label"] },
    ]);
    assert.deepEqual(sent, []);
    const result = await call(engine, "sendBlob", {
      contentType: "multipart/mixed",
      body: ["abcd", "x"],
    });
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    const request = onlySent();
    assert.equal(request.url, `${BASE_URL}/blobs`);
    assert.deepEqual(multipartParts(request, "multipart/mixed"), [
      ["", "text/plain", "abcd"],
      ["", "text/plain", "x"],
    ]);
  });

  for (const tagged of TAGGED) {
    for (const repeated of REPEATED) {
      test(`${engine}: ${repeated.name} ${tagged.label} resolves with request-validation`, async () => {
        const result = await call(engine, tagged.operation, tagged.wrap(repeated.tags));
        assertIssues(engine, result, [
          { message: repeated.issue.message, path: [...tagged.root, ...repeated.issue.at] },
        ]);
        assert.deepEqual(sent, []);
      });
    }

    test(`${engine}: a list of wrapped parts ${tagged.label} is sent, each under the media it names`, async () => {
      const result = await call(
        engine,
        tagged.operation,
        tagged.wrap({
          tags: [
            { body: "ab", contentType: "text/plain" },
            { body: "c,d", contentType: "text/csv" },
          ],
        }),
      );
      assert.equal(result["outcome"], 204, JSON.stringify(result));
      const request = onlySent();
      assert.equal(request.url, tagged.url);
      assert.deepEqual(multipartParts(request, "multipart/form-data"), [
        ["tags", "text/plain", "ab"],
        ["tags", "text/csv", "c,d"],
      ]);
    });
  }

  for (const missing of MISSING) {
    test(`${engine}: ${missing.name} resolves with request-encode`, async () => {
      const result = await call(engine, missing.operation, missing.body);
      assert.equal(result["outcome"], "request-encode", JSON.stringify(result));
      assert.equal(result["message"], missing.message);
      assert.deepEqual(sent, []);
    });
  }
}
