// Request validation of OpenAPI 3.2 multipart bodies ordered by position (fixtures/encoding-3.2), under both validation engines: a hole, a `null` element or a missing required element is an input the tuple type refuses, and the call still resolves rather than throwing from the check that reads through that element.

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
const fixtureSource = path.join(repoRoot, "fixtures/encoding-3.2");

const ZOD_CONFIG = `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated-zod
artifacts:
  types: true
  client: true
  zod: true
client:
  authEnforcement: types
validation:
  engine: zod
  request: true
  response: true
  unchecked: allow
`;

type Engine = "generated" | "zod";
type Client = {
  readonly createTransport: ExportedFunction;
  readonly operations: ReadonlyMap<string, ExportedFunction>;
};

const OPERATIONS = [
  "attachRecords",
  "publishPage",
  "sendTriple",
  "submitForm",
  "submitAttachments",
  "uploadAssets",
];
const meta = { author: "Ada Lovelace" };
const location = { "Content-Location": "https://encoding.example.test/index.html" };
const sent: string[] = [];
const clients = new Map<Engine, Client>();
let temporaryRoot: string;

async function loadClient(root: string): Promise<Client> {
  const operations = new Map<string, ExportedFunction>();
  for (const name of OPERATIONS) {
    const module: unknown = await import(
      pathToFileURL(path.join(root, `client/operations/${name.toLowerCase()}.ts`)).href
    );
    operations.set(name, requiredFunction(module, name));
  }
  const transportModule: unknown = await import(
    pathToFileURL(path.join(root, "runtime/transport.ts")).href
  );
  return { createTransport: requiredFunction(transportModule, "createTransport"), operations };
}

before(async () => {
  try {
    await access(binary, constants.X_OK);
  } catch {
    throw new Error(
      `positional validation E2E requires ${binary}; run \`cargo build -p oasts\` before this suite`,
    );
  }
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-positional-validation-e2e-"));
  const fixtureRoot = path.join(temporaryRoot, "encoding-3.2");
  await cp(fixtureSource, fixtureRoot, { recursive: true });
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(fixtureRoot, "node_modules"),
  );
  await writeFile(path.join(fixtureRoot, "oasts-zod.yaml"), ZOD_CONFIG);
  for (const config of ["oasts.yaml", "oasts-zod.yaml"]) {
    execFileSync(binary, ["generate", "--config", config], { cwd: fixtureRoot, stdio: "pipe" });
  }
  register(new URL("./resolve-generated.mjs", import.meta.url), {
    data: { generatedRootUrl: pathToFileURL(fixtureRoot).href },
  });
  clients.set("generated", await loadClient(path.join(fixtureRoot, "generated")));
  clients.set("zod", await loadClient(path.join(fixtureRoot, "generated-zod")));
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
    baseUrl: "https://encoding.example.test",
    fetch: async (request: Request) => {
      sent.push(request.url);
      return new Response(null, { status: 204 });
    },
  });
  return { ...requiredRecord(await operation(transport, { body }), `${name} result`) };
}

function issuePaths(result: Record<string, unknown>): unknown[] {
  const issues = result["issues"];
  assert.ok(Array.isArray(issues), JSON.stringify(result));
  return issues.map((entry: unknown) => requiredRecord(entry, "issue")["path"]);
}

// An array with a true hole (no own property) at `prefix.length`, followed by `last`.
function holed(prefix: readonly unknown[], last: unknown): unknown[] {
  const elements = [...prefix];
  elements[prefix.length + 1] = last;
  return elements;
}

// Each case is an input the tuple type refuses, read through the element by a wrapper's `body` or a named part's key, with the issue the generated engine reports there; the zod engine words its messages itself, so only its paths are compared.
const REFUSED: readonly {
  readonly name: string;
  readonly operation: string;
  readonly body: unknown;
  readonly issues: readonly {
    readonly message: string;
    readonly path: readonly (string | number)[];
  }[];
}[] = [
  {
    name: "a missing required named part",
    operation: "submitAttachments",
    body: [],
    issues: [{ message: "expected type object", path: ["body", 0, "meta"] }],
  },
  {
    name: "a null required wrapper",
    operation: "publishPage",
    body: [null],
    issues: [{ message: "expected type string", path: ["body", 0, "body"] }],
  },
  {
    name: "a hole among the named parts past the prefix",
    operation: "submitForm",
    body: holed([{ meta }, { file: new Blob(["png"]) }], { note: "kept" }),
    issues: [{ message: "expected type string", path: ["body", 2, "note"] }],
  },
  {
    name: "a null named part past the prefix",
    operation: "submitForm",
    body: [{ meta }, { file: new Blob(["png"]) }, { note: "kept" }, null],
    issues: [{ message: "expected type string", path: ["body", 3, "note"] }],
  },
];

// `minItems: 3` and `maxItems: 3` count the parts sent, whatever each part's own schema says, so too few or too many strings are refused at the body itself.
const COUNTED: readonly {
  readonly name: string;
  readonly body: readonly string[];
  readonly message: string;
}[] = [
  {
    name: "one part where three are required",
    body: ["a"],
    message: "fewer items than minItems 3",
  },
  {
    name: "four parts where three are allowed",
    body: ["a", "b", "c", "d"],
    message: "more items than maxItems 3",
  },
];

for (const engine of ["generated", "zod"] as const) {
  for (const counted of COUNTED) {
    test(`${engine}: ${counted.name} resolves with request-validation at the body`, async () => {
      const result = await call(engine, "sendTriple", counted.body);
      assert.equal(result["outcome"], "request-validation", JSON.stringify(result));
      if (engine === "generated") {
        assert.deepEqual(result["issues"], [{ message: counted.message, path: ["body"] }]);
      } else {
        assert.deepEqual(issuePaths(result), [["body"]]);
      }
      assert.deepEqual(sent, []);
    });
  }

  test(`${engine}: three parts satisfy the part count`, async () => {
    const result = await call(engine, "sendTriple", ["a", "b", "c"]);
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    assert.deepEqual(sent, ["https://encoding.example.test/triples"]);
  });

  for (const refused of REFUSED) {
    test(`${engine}: ${refused.name} resolves with request-validation at its path`, async () => {
      const result = await call(engine, refused.operation, refused.body);
      assert.equal(result["outcome"], "request-validation", JSON.stringify(result));
      if (engine === "generated") {
        assert.deepEqual(result["issues"], refused.issues);
      } else {
        assert.deepEqual(
          issuePaths(result),
          refused.issues.map((entry) => entry.path),
        );
      }
      assert.deepEqual(sent, []);
    });
  }

  // A part whose media mix text and bytes is checked for its text alone: `minProperties` passes a stylesheet and would refuse a `Blob`, an object with no own properties, so a PNG image under its byte media is sent unchecked.
  test(`${engine}: a part sent under its byte media skips the check its text media takes`, async () => {
    const result = await call(engine, "uploadAssets", [
      { body: "p {}", contentType: "text/css" },
      { body: new Blob([Uint8Array.of(0x89, 0x50, 0x4e, 0x47)]), contentType: "image/png" },
    ]);
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    assert.deepEqual(sent, ["https://encoding.example.test/pages/assets"]);
  });

  // The skip follows the media the caller names, as the encoder matches it, not the value: a `Blob` named as a stylesheet is checked, and refused by `minProperties` under the generated engine, while the zod engine admits it and the encoder refuses a `Blob` under a text media.
  test(`${engine}: an upload sent under a text media is checked against the part's schema`, async () => {
    const result = await call(engine, "uploadAssets", [
      { body: "p {}", contentType: "text/css" },
      { body: new Blob([Uint8Array.of(0x89, 0x50, 0x4e, 0x47)]), contentType: "text/css" },
    ]);
    if (engine === "generated") {
      assert.equal(result["outcome"], "request-validation", JSON.stringify(result));
      assert.deepEqual(result["issues"], [
        { message: "fewer properties than minProperties 1", path: ["body", 1, "body"] },
      ]);
    } else {
      assert.equal(result["outcome"], "request-encode", JSON.stringify(result));
      assert.equal(
        result["message"],
        "text multipart fields require a string, number, boolean or bigint",
      );
    }
    assert.deepEqual(sent, []);
  });

  // Under a JSON media an upload is checked too, and the encoder refuses one the check admits rather than sending it as `{}`.
  test(`${engine}: an upload sent under a JSON media is checked and never sent as JSON`, async () => {
    const result = await call(engine, "attachRecords", [
      { body: "", contentType: "text/plain" },
      { body: new Blob([Uint8Array.of(0x89, 0x50, 0x4e, 0x47)]), contentType: "application/json" },
    ]);
    if (engine === "generated") {
      assert.equal(result["outcome"], "request-validation", JSON.stringify(result));
      assert.deepEqual(result["issues"], [
        { message: "fewer properties than minProperties 1", path: ["body", 1, "body"] },
      ]);
    } else {
      assert.equal(result["outcome"], "request-encode", JSON.stringify(result));
      assert.equal(
        result["message"],
        "positional multipart part 1 takes an upload only under a byte media type, not under its JSON media type",
      );
    }
    assert.deepEqual(sent, []);
  });

  // A media named in another case is the image it names, so the upload is sent unchecked.
  test(`${engine}: an upload sent under a byte media named in another case skips the check`, async () => {
    const result = await call(engine, "attachRecords", [
      { body: "", contentType: "text/plain" },
      { body: new Blob([Uint8Array.of(0x89, 0x50, 0x4e, 0x47)]), contentType: "IMAGE/PNG" },
    ]);
    assert.equal(result["outcome"], 204, JSON.stringify(result));
    assert.deepEqual(sent, ["https://encoding.example.test/pages/records"]);
  });

  // The rest slot's schema admits any value (`anyOf` with an always-passing branch), so its check reports nothing and the encoder refuses the hole.
  test(`${engine}: a hole the rest slot's check admits resolves with request-encode`, async () => {
    const result = await call(
      engine,
      "publishPage",
      holed([{ body: "<p>hi</p>", headers: location }], {
        body: "p {}",
        contentType: "text/css",
        headers: location,
      }),
    );
    assert.equal(result["outcome"], "request-encode", JSON.stringify(result));
    assert.equal(result["message"], "positional multipart part 1 is missing but part 2 is present");
    assert.deepEqual(sent, []);
  });
}
