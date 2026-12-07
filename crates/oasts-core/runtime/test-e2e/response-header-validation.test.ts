// Response validation of schema-style headers through a generated client: a header arrives as wire text, so each validator reads that text by the scalar its schema declares (a number, a boolean, an int64 under `integer: bigint`, the comma-separated items of an array) before applying the schema's own constraints.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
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

const DOCUMENT = `openapi: 3.1.0
info: { title: Response header text, version: 1.0.0 }
paths:
  /probe:
    get:
      operationId: probe
      responses:
        '200':
          description: ok
          headers:
            X-Count: { schema: { type: integer, format: int64 } }
            X-Int: { schema: { type: integer } }
            X-Limit: { schema: { type: integer, minimum: 1, maximum: 100 } }
            X-Level: { schema: { type: integer, enum: [1, 2, 3] } }
            X-Ratio: { schema: { type: number } }
            X-Flag: { schema: { type: boolean } }
            X-Ns: { schema: { type: array, items: { type: number } } }
            X-Words: { schema: { type: array, items: { type: string, minLength: 2 } } }
            X-Ids: { schema: { type: array, items: { type: integer, format: int64 } } }
            X-Mode: { schema: { anyOf: [{ type: number }, { type: string, enum: [auto] }] } }
            X-Name: { schema: { type: string, minLength: 2 } }
            X-Code: { schema: { type: string, enum: ['1', '2'] } }
            X-Id: { schema: { $ref: '#/components/schemas/Id' } }
            X-Required: { required: true, schema: { type: number } }
components:
  schemas:
    Id: { type: integer, format: int64 }
`;

type Engine = "generated" | "zod";
type Representation = "number" | "bigint";

const VARIANTS = [
  { engine: "generated", integer: "number" },
  { engine: "generated", integer: "bigint" },
  { engine: "zod", integer: "number" },
  { engine: "zod", integer: "bigint" },
] as const satisfies { engine: Engine; integer: Representation }[];

function config(engine: Engine, integer: Representation): string {
  return `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated-${engine}-${integer}
artifacts:
  types: true
  client: true
  ${engine === "zod" ? "zod" : "validators"}: true
client:
  baseUrl:
    source: runtime
types:
  integer: ${integer}
validation:
  engine: ${engine}
  request: true
  response: true
  unchecked: allow
`;
}

type Probe = {
  readonly integer: Representation;
  readonly engine: Engine;
  readonly createTransport: ExportedFunction;
  readonly probe: ExportedFunction;
};

let temporaryRoot: string;
const probes: Probe[] = [];

before(async () => {
  try {
    await access(binary, constants.X_OK);
  } catch {
    throw new Error(
      `response header validation E2E requires ${binary}; run \`cargo build -p oasts\` before this suite`,
    );
  }
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-response-header-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  await writeFile(path.join(temporaryRoot, "openapi.yaml"), DOCUMENT);
  const hooks = registerGeneratedTsResolution(pathToFileURL(temporaryRoot).href);
  try {
    await loadVariants();
  } finally {
    hooks.deregister();
  }
});

async function loadVariants(): Promise<void> {
  for (const { engine, integer } of VARIANTS) {
    const configName = `oasts-${engine}-${integer}.yaml`;
    await writeFile(path.join(temporaryRoot, configName), config(engine, integer));
    execFileSync(binary, ["generate", "--config", configName], {
      cwd: temporaryRoot,
      stdio: "pipe",
    });
    const generatedRoot = path.join(temporaryRoot, `generated-${engine}-${integer}`);
    const operationModule: unknown = await import(
      pathToFileURL(path.join(generatedRoot, "client/operations/probe.ts")).href
    );
    const transportModule: unknown = await import(
      pathToFileURL(path.join(generatedRoot, "runtime/transport.ts")).href
    );
    probes.push({
      engine,
      integer,
      probe: requiredFunction(operationModule, "probe"),
      createTransport: requiredFunction(transportModule, "createTransport"),
    });
  }
}

after(async () => {
  await rm(temporaryRoot, { recursive: true, force: true });
});

async function call(
  variant: Probe,
  headers: Readonly<Record<string, string>>,
): Promise<Record<string, unknown>> {
  const transport = variant.createTransport({
    baseUrl: "https://headers.example.test",
    fetch: async () =>
      new Response(null, { status: 200, headers: { "X-Required": "1", ...headers } }),
  });
  return requiredRecord(await variant.probe(transport, {}), "probe result");
}

function issuePaths(result: Record<string, unknown>): string {
  return JSON.stringify(result["issues"]);
}

function eachVariant(
  name: string,
  body: (variant: Probe) => Promise<void>,
  only?: Representation,
): void {
  for (const { engine, integer } of VARIANTS) {
    if (only !== undefined && only !== integer) {
      continue;
    }
    test(`${name} (${engine}, integer ${integer})`, async () => {
      const variant = probes.find((probe) => probe.engine === engine && probe.integer === integer);
      assert.ok(variant !== undefined, "variant generated");
      await body(variant);
    });
  }
}

eachVariant("a header spelling its schema's scalar validates", async (variant) => {
  const result = await call(variant, {
    "X-Count": "42",
    "X-Int": "-7",
    "X-Limit": "100",
    "X-Level": "2",
    "X-Ratio": "1.5",
    "X-Flag": "false",
    "X-Ns": "1,2.5,-3e2",
    "X-Mode": "2.5",
    "X-Name": "ab",
    "X-Code": "1",
    "X-Id": "7",
  });
  assert.equal(result["ok"], true, JSON.stringify(result));
  assert.equal(result["outcome"], 200);
});

eachVariant("an absent optional header and an empty array header validate", async (variant) => {
  const bare = await call(variant, {});
  assert.equal(bare["ok"], true, JSON.stringify(bare));
  const empty = await call(variant, { "X-Ns": "" });
  assert.equal(empty["ok"], true, JSON.stringify(empty));
});

eachVariant("an int64 header past the safe range validates by its digits", async (variant) => {
  const result = await call(variant, {
    "X-Count": "9007199254740993",
    "X-Ids": "1,9007199254740993",
    "X-Id": "9223372036854775807",
  });
  assert.equal(result["ok"], true, JSON.stringify(result));
});

eachVariant("a boolean header spells true or false and nothing else", async (variant) => {
  for (const text of ["true", "false"]) {
    const accepted = await call(variant, { "X-Flag": text });
    assert.equal(accepted["ok"], true, `${text}: ${JSON.stringify(accepted)}`);
  }
  for (const text of ["1", "True", "yes", "0"]) {
    const refused = await call(variant, { "X-Flag": text });
    assert.equal(refused["outcome"], "response-validation", text);
    assert.match(issuePaths(refused), /X-Flag/u);
  }
});

eachVariant("a number header takes the JSON number grammar and nothing else", async (variant) => {
  for (const text of ["abc", "", "0x10", "1.", ".5", "+1", "01", "NaN", "Infinity", "1,5"]) {
    const refused = await call(variant, { "X-Ratio": text });
    assert.equal(refused["outcome"], "response-validation", JSON.stringify(text));
    assert.match(issuePaths(refused), /X-Ratio/u);
  }
});

eachVariant("an integer header refuses a fraction and applies its bounds", async (variant) => {
  for (const [name, text] of [
    ["X-Int", "1.5"],
    ["X-Count", "1.5"],
    ["X-Limit", "0"],
    ["X-Limit", "101"],
    ["X-Level", "4"],
  ] as const) {
    const refused = await call(variant, { [name]: text });
    assert.equal(refused["outcome"], "response-validation", `${name}: ${text}`);
    assert.match(issuePaths(refused), new RegExp(name, "u"));
  }
});

eachVariant(
  "an int64 header past the int64 range is refused",
  async (variant) => {
    const refused = await call(variant, { "X-Count": "9223372036854775808" });
    assert.equal(refused["outcome"], "response-validation");
    assert.match(issuePaths(refused), /X-Count/u);
  },
  "bigint",
);

eachVariant("an array header is checked item by item", async (variant) => {
  for (const text of ["1,x", "1,2,x", "x", "1;2", "1 2", "1,2 3"]) {
    const refused = await call(variant, { "X-Ns": text });
    assert.equal(refused["outcome"], "response-validation", JSON.stringify(text));
    assert.match(issuePaths(refused), /X-Ns/u);
  }
});

eachVariant(
  "an array header read as an HTTP list ignores spacing and empty elements",
  async (variant) => {
    for (const text of ["1, 2", "1 ,2", "1,\t2", "1,,2", "1,", ",1", " 1 , 2 ,"]) {
      const accepted = await call(variant, { "X-Ns": text });
      assert.equal(accepted["ok"], true, `${JSON.stringify(text)}: ${JSON.stringify(accepted)}`);
    }
    const twice = variant.createTransport({
      baseUrl: "https://headers.example.test",
      fetch: async () => {
        const headers = new Headers({ "X-Required": "1" });
        headers.append("X-Ns", "1");
        headers.append("X-Ns", "2.5");
        return new Response(null, { status: 200, headers });
      },
    });
    const result = requiredRecord(await variant.probe(twice, {}), "probe result");
    assert.equal(result["ok"], true, JSON.stringify(result));
  },
);

eachVariant("a scalar header sent twice is two values and is refused", async (variant) => {
  const twice = variant.createTransport({
    baseUrl: "https://headers.example.test",
    fetch: async () => {
      const headers = new Headers({ "X-Required": "1" });
      headers.append("X-Ratio", "1");
      headers.append("X-Ratio", "2");
      return new Response(null, { status: 200, headers });
    },
  });
  const result = requiredRecord(await variant.probe(twice, {}), "probe result");
  assert.equal(result["outcome"], "response-validation");
  assert.match(issuePaths(result), /X-Ratio/u);
});

eachVariant(
  "a list of strings is trimmed and drops empty elements like any other list",
  async (variant) => {
    const accepted = await call(variant, { "X-Words": "ab, cd,,ef" });
    assert.equal(accepted["ok"], true, JSON.stringify(accepted));
    const refused = await call(variant, { "X-Words": "ab, c" });
    assert.equal(refused["outcome"], "response-validation");
    assert.match(issuePaths(refused), /X-Words/u);
  },
);

eachVariant("a number or closed string header reads a number as a number", async (variant) => {
  for (const text of ["auto", "3"]) {
    const accepted = await call(variant, { "X-Mode": text });
    assert.equal(accepted["ok"], true, `${text}: ${JSON.stringify(accepted)}`);
  }
  const refused = await call(variant, { "X-Mode": "fast" });
  assert.equal(refused["outcome"], "response-validation");
  assert.match(issuePaths(refused), /X-Mode/u);
});

eachVariant("a string header is checked as the text it is", async (variant) => {
  const accepted = await call(variant, { "X-Name": "12", "X-Code": "2" });
  assert.equal(accepted["ok"], true, JSON.stringify(accepted));
  const refused = await call(variant, { "X-Name": "1" });
  assert.equal(refused["outcome"], "response-validation");
  assert.match(issuePaths(refused), /X-Name/u);
});

eachVariant("a missing required header still fails", async (variant) => {
  const transport = variant.createTransport({
    baseUrl: "https://headers.example.test",
    fetch: async () => new Response(null, { status: 200 }),
  });
  const result = requiredRecord(await variant.probe(transport, {}), "probe result");
  assert.equal(result["outcome"], "response-validation");
  assert.match(issuePaths(result), /X-Required/u);
});
