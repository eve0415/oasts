// An int64 schema's bounds and multipleOf compare exactly under `types.integer: bigint`, in both validation engines: a bound past 2^53 must not round to the nearest binary64, and a fractional bound still compares by its value.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { register } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { pathToFileURL } from "node:url";

import { requiredRecord } from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");

const SPEC = `openapi: 3.1.0
info:
  title: Int64 bounds
  version: 1.0.0
paths:
  /bounds:
    post:
      operationId: sendBounds
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Bounds'
      responses:
        '204':
          description: Accepted.
components:
  schemas:
    Bounds:
      type: object
      properties:
        min:
          type: integer
          format: int64
          minimum: 9007199254740993
        max:
          type: integer
          format: int64
          maximum: 9007199254740993
        xmin:
          type: integer
          format: int64
          exclusiveMinimum: 9007199254740993
        xmax:
          type: integer
          format: int64
          exclusiveMaximum: 9007199254740993
        mul:
          type: integer
          format: int64
          multipleOf: 9007199254740993
        fraction:
          type: integer
          format: int64
          minimum: 1.5
          multipleOf: 0.5
`;

function config(engine: "generated" | "zod"): string {
  return `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./out-${engine}
artifacts:
  types: true
  client: true
  ${engine === "zod" ? "zod" : "validators"}: true
client:
  authEnforcement: types
  baseUrl:
    source: runtime
types:
  integer: bigint
validation:
  engine: ${engine}
  request: true
  unchecked: allow
`;
}

const BOUND = 9_007_199_254_740_993n;

// Each row is one property and the values it must accept (true) or reject (false), against the bound's exact value.
const CASES = [
  [
    "min",
    [
      [BOUND - 1n, false],
      [BOUND, true],
      [BOUND + 1n, true],
    ],
  ],
  [
    "max",
    [
      [BOUND - 1n, true],
      [BOUND, true],
      [BOUND + 1n, false],
    ],
  ],
  [
    "xmin",
    [
      [BOUND - 1n, false],
      [BOUND, false],
      [BOUND + 1n, true],
    ],
  ],
  [
    "xmax",
    [
      [BOUND - 1n, true],
      [BOUND, false],
      [BOUND + 1n, false],
    ],
  ],
  [
    "mul",
    [
      [0n, true],
      [BOUND, true],
      [2n * BOUND, true],
      [BOUND + 1n, false],
      [BOUND - 1n, false],
    ],
  ],
  [
    "fraction",
    [
      [1n, false],
      [2n, true],
      [3n, true],
    ],
  ],
] as const satisfies (readonly [string, readonly (readonly [bigint, boolean])[]])[];

type Validate = (value: unknown) => unknown;

let temporaryRoot: string;
const validators = new Map<"generated" | "zod", Validate>();

async function load(engine: "generated" | "zod"): Promise<Validate> {
  const file =
    engine === "zod"
      ? `out-zod/zod/components/bounds.ts`
      : `out-generated/validators/components/bounds.ts`;
  const module: unknown = await import(pathToFileURL(path.join(temporaryRoot, file)).href);
  const exported = requiredRecord(module, "module")[
    engine === "zod" ? "boundsSchema" : "boundsValidator"
  ];
  const standard = requiredRecord(exported, "schema")["~standard"];
  const validate = requiredRecord(standard, "standard")["validate"];
  assert.equal(typeof validate, "function");
  return (value) => (typeof validate === "function" ? validate(value) : undefined);
}

before(async () => {
  await access(binary, constants.X_OK);
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-int64-bounds-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  await writeFile(path.join(temporaryRoot, "openapi.yaml"), SPEC);
  for (const engine of ["generated", "zod"] as const) {
    const configFile = `oasts-${engine}.yaml`;
    await writeFile(path.join(temporaryRoot, configFile), config(engine));
    execFileSync(binary, ["generate", "--config", configFile], {
      cwd: temporaryRoot,
      stdio: "pipe",
    });
  }
  register(new URL("./resolve-generated.mjs", import.meta.url), {
    data: { generatedRootUrl: pathToFileURL(temporaryRoot).href },
  });
  for (const engine of ["generated", "zod"] as const) {
    validators.set(engine, await load(engine));
  }
});

after(async () => {
  await rm(temporaryRoot, { recursive: true, force: true });
});

for (const engine of ["generated", "zod"] as const) {
  for (const [property, values] of CASES) {
    test(`${engine} engine: ${property} compares exactly`, async () => {
      const validate = validators.get(engine);
      assert.ok(validate);
      for (const [value, accepted] of values) {
        const result = requiredRecord(await validate({ [property]: value }), "result");
        assert.equal(
          result["issues"] === undefined,
          accepted,
          `${property} ${value}: ${JSON.stringify(result, (_key, entry) => (typeof entry === "bigint" ? `${entry}n` : entry))}`,
        );
      }
    });
  }
}
