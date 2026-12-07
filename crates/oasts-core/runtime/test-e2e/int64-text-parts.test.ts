// Under `types.integer: bigint`, a multipart response part carried as text whose number is an int64 decodes to the bigint its digits spell, by name, by position and streamed, so an integer past 2^53 arrives exact.
// Its text must be an integer of the JSON number token, `-?(0|[1-9][0-9]*)`: the texts `BigInt` reads leniently and the number tokens that are no integer fail with response-decode, and no decoder checks the int64 range.
// Beside a boolean or a closed set of strings the int64 takes the number's place, an int64 `enum` or `const` and a typeless literal set stay numbers, and under the `date` representation a streamed int64 or date-time part yields a bigint or a `Date`.
//
// Generated modules cross the dynamic-import boundary as `unknown` and are narrowed with the harness guards, so no generated symbol is imported at type-check time.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, cp, mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { registerHooks, type ModuleHooks } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { pathToFileURL } from "node:url";

import { requiredFunction, requiredRecord, type ExportedFunction } from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");
const fixtureSource = path.join(repoRoot, "fixtures/int64-transform-3.2");
const BOUNDARY = "int64-text-boundary";
const BASE_URL = "https://int64.example.test";

const STREAM_DOCUMENT = `openapi: 3.2.0
info:
  title: Streamed int64 text parts
  version: 1.0.0
servers:
  - url: https://ticks.example.test
paths:
  /ticks:
    get:
      operationId: watchTicks
      responses:
        '200':
          description: One int64 per part.
          content:
            multipart/mixed:
              itemSchema:
                type: integer
                format: int64
`;

const STREAM_CONFIG = `schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated
artifacts:
  types: true
  client: true
client:
  authEnforcement: types
types:
  integer: bigint
validation:
  engine: "off"
  unchecked: allow
`;

type Part = {
  readonly name?: string;
  readonly body: string;
};

let temporaryRoot: string;
let generatedHooks: ModuleHooks | undefined;
const loaded = new Map<string, ExportedFunction>();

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

function exported(key: string): ExportedFunction {
  const found = loaded.get(key);
  assert.ok(found !== undefined, `${key} is generated before the tests`);
  return found;
}

before(async () => {
  await access(binary, constants.X_OK);
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-int64-text-parts-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  generatedHooks = registerGeneratedTsResolution(pathToFileURL(temporaryRoot).href);
  const fixtureRoot = path.join(temporaryRoot, "fixture");
  await cp(fixtureSource, fixtureRoot, { recursive: true });
  await rm(path.join(fixtureRoot, "generated"), { recursive: true, force: true });
  await rm(path.join(fixtureRoot, "generated-validated"), { recursive: true, force: true });
  generate(fixtureRoot, "oasts.yaml");
  generate(fixtureRoot, "oasts-validated.yaml");
  const streamRoot = path.join(temporaryRoot, "stream");
  await mkdir(streamRoot);
  await writeFile(path.join(streamRoot, "openapi.yaml"), STREAM_DOCUMENT);
  await writeFile(path.join(streamRoot, "oasts.yaml"), STREAM_CONFIG);
  generate(streamRoot, "oasts.yaml");
  for (const [key, file, name] of [
    ["transport", "fixture/generated/runtime/transport.ts", "createTransport"],
    ["readTally", "fixture/generated/client/operations/readtally.ts", "readTally"],
    ["readExtras", "fixture/generated/client/operations/readextras.ts", "readExtras"],
    ["readWindow", "fixture/generated/client/operations/readwindow.ts", "readWindow"],
    ["watchMarks", "fixture/generated/client/operations/watchmarks.ts", "watchMarks"],
    ["watchFlags", "fixture/generated/client/operations/watchflags.ts", "watchFlags"],
    ["watchReadings", "fixture/generated/client/operations/watchreadings.ts", "watchReadings"],
    ["validatedTransport", "fixture/generated-validated/runtime/transport.ts", "createTransport"],
    [
      "validatedWatchMarks",
      "fixture/generated-validated/client/operations/watchmarks.ts",
      "watchMarks",
    ],
    ["streamTransport", "stream/generated/runtime/transport.ts", "createTransport"],
    ["watchTicks", "stream/generated/client/operations/watchticks.ts", "watchTicks"],
  ] as const) {
    loaded.set(key, requiredFunction(await load(file), name));
  }
});

after(async () => {
  generatedHooks?.deregister();
  await rm(temporaryRoot, { recursive: true, force: true });
});

// A body of text parts, each named under `multipart/form-data` or unnamed under `multipart/mixed`.
function multipart(media: string, parts: readonly Part[]): Response {
  const body = parts
    .map(({ name, body: text }) => {
      const disposition =
        name === undefined ? "" : `Content-Disposition: form-data; name="${name}"\r\n`;
      return `--${BOUNDARY}\r\n${disposition}Content-Type: text/plain\r\n\r\n${text}\r\n`;
    })
    .join("");
  return new Response(`${body}--${BOUNDARY}--\r\n`, {
    headers: { "Content-Type": `${media}; boundary=${BOUNDARY}` },
  });
}

// A transport whose every request is answered with `response`.
function answering(transport: string, response: () => Response): unknown {
  return exported(transport)({ baseUrl: BASE_URL, fetch: async () => response() });
}

async function call(
  operation: string,
  transport: string,
  media: string,
  parts: readonly Part[],
): Promise<Readonly<Record<string, unknown>>> {
  return requiredRecord(
    await exported(operation)(
      answering(transport, () => multipart(media, parts)),
      {},
    ),
    `${operation} result`,
  );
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

// The message of the decode error a failed result or stream failure carries as its `cause`.
function decodeMessage(failure: unknown): string {
  let cause = failure;
  while (
    typeof cause === "object" &&
    cause !== null &&
    !(cause instanceof Error) &&
    "cause" in cause
  ) {
    cause = cause.cause;
  }
  assert.ok(cause instanceof Error, `no decode error in ${String(failure)}`);
  return cause.message;
}

test("by name, each int64 part decodes to the bigint its digits spell and a literal set stays a number", async () => {
  const exact = await call("readTally", "transport", "multipart/form-data", [
    { name: "count", body: "9007199254740993" },
    { name: "maybe", body: "-9223372036854775808" },
    { name: "flag", body: "true" },
    { name: "mode", body: "5" },
    { name: "any", body: "auto" },
    { name: "counts", body: "1" },
    { name: "counts", body: "9007199254740993" },
    { name: "level", body: "1" },
    { name: "typeless", body: "2" },
    { name: "plain", body: "9007199254740993" },
  ]);
  assert.equal(exact.outcome, 200);
  assert.deepEqual(exact.data, {
    count: 9007199254740993n,
    maybe: -9223372036854775808n,
    flag: true,
    // `"5"` is one of the part's strings, so it keeps its string reading.
    mode: "5",
    any: "auto",
    counts: [1n, 9007199254740993n],
    level: 1,
    typeless: 2,
    // An integer with no int64 format stays a number, rounded to the nearest double.
    plain: 9007199254740992,
  });

  const composites = await call("readTally", "transport", "multipart/form-data", [
    // One past the int64 range: no decoder checks the range.
    { name: "count", body: "9223372036854775808" },
    { name: "flag", body: "9007199254740993" },
    { name: "mode", body: "7" },
    { name: "any", body: "-0" },
  ]);
  assert.equal(composites.outcome, 200);
  assert.deepEqual(composites.data, {
    count: 9223372036854775808n,
    flag: 9007199254740993n,
    mode: 7n,
    any: 0n,
  });
});

test("by name, a text that is no integer of the JSON number token fails with response-decode", async () => {
  for (const text of ["", " 1 ", "+1", "007", "0x1f", "1.5", "1e3"]) {
    const result = await call("readTally", "transport", "multipart/form-data", [
      { name: "count", body: text },
    ]);
    assert.equal(result.outcome, "response-decode", JSON.stringify(text));
    assert.equal(
      decodeMessage(result),
      'multipart part "count" is not the int64 text its schema declares',
      JSON.stringify(text),
    );
  }
  // Beside a closed set of strings such a text is a string, as it is beside a number.
  const result = await call("readTally", "transport", "multipart/form-data", [
    { name: "count", body: "1" },
    { name: "mode", body: "1.5" },
  ]);
  assert.equal(result.outcome, 200);
  assert.deepEqual(result.data, { count: 1n, mode: "1.5" });
});

test("by name under a name the schema does not declare, and by position, each int64 part decodes to its bigint", async () => {
  const extras = await call("readExtras", "transport", "multipart/form-data", [
    { name: "a", body: "9007199254740993" },
    { name: "b", body: "-1" },
  ]);
  assert.equal(extras.outcome, 200);
  assert.deepEqual(extras.data, { a: 9007199254740993n, b: -1n });

  const window = await call("readWindow", "transport", "multipart/mixed", [
    { body: "9007199254740993" },
    { body: "2" },
    { body: "3" },
    { body: "-9007199254740993" },
  ]);
  assert.equal(window.outcome, 200);
  assert.deepEqual(window.data, [9007199254740993n, 2n, 3n, -9007199254740993n]);

  const refused = await call("readWindow", "transport", "multipart/mixed", [
    { body: "1" },
    { body: "2" },
    { body: "1e3" },
  ]);
  assert.equal(refused.outcome, "response-decode");
  assert.equal(
    decodeMessage(refused),
    "multipart part 2 is not the int64 text its schema declares",
  );
});

test("streamed, each int64 part yields its bigint, and a text that is no integer fails the iteration", async () => {
  const ticks = await call("watchTicks", "streamTransport", "multipart/mixed", [
    { body: "9007199254740993" },
    { body: "-1" },
    { body: "1.5" },
    { body: "4" },
  ]);
  assert.equal(ticks.outcome, 200);
  const { items, failure } = await drain(ticks.data);
  assert.deepEqual(items, [9007199254740993n, -1n]);
  const stream = requiredRecord(failure, "stream failure");
  assert.equal(stream.kind, "sequence");
  assert.equal(stream.itemsYielded, 2);
  assert.equal(decodeMessage(stream), "multipart part 2 is not the int64 text its schema declares");

  const marks = await call("watchMarks", "transport", "multipart/form-data", [
    { name: "mark", body: "9007199254740993" },
    { name: "mark", body: "9223372036854775808" },
  ]);
  assert.equal(marks.outcome, 200);
  assert.deepEqual(await drain(marks.data), {
    items: [{ mark: 9007199254740993n }, { mark: 9223372036854775808n }],
    failure: undefined,
  });
});

test("streamed under a union, each part yields the bigint, boolean or literal its text spells, and a text part carries no null", async () => {
  const flags = await call("watchFlags", "transport", "multipart/mixed", [
    { body: "9007199254740993" },
    { body: "true" },
    { body: "auto" },
    { body: "-0" },
  ]);
  assert.equal(flags.outcome, 200);
  assert.deepEqual(await drain(flags.data), {
    items: [9007199254740993n, true, "auto", 0n],
    failure: undefined,
  });

  const readings = await call("watchReadings", "transport", "multipart/mixed", [
    { body: "9007199254740993" },
    { body: "-1" },
    { body: "null" },
  ]);
  assert.equal(readings.outcome, 200);
  const { items, failure } = await drain(readings.data);
  assert.deepEqual(items, [9007199254740993n, -1n]);
  assert.equal(
    decodeMessage(requiredRecord(failure, "stream failure")),
    "multipart part 2 is not the int64 text its schema declares",
  );
});

test("streamed under generated validation, an int64 part past the int64 range fails its check", async () => {
  const marks = await call("validatedWatchMarks", "validatedTransport", "multipart/form-data", [
    { name: "mark", body: "9223372036854775807" },
    { name: "mark", body: "9223372036854775808" },
  ]);
  assert.equal(marks.outcome, 200);
  const { items, failure } = await drain(marks.data);
  assert.deepEqual(items, [{ mark: 9223372036854775807n }]);
  // The iteration fails with the validator's issue for that part, not with a decode error.
  const streamFailure = requiredRecord(failure, "stream failure");
  assert.equal(streamFailure.kind, "sequence");
  assert.equal(streamFailure.itemsYielded, 1);
  assert.ok(Array.isArray(streamFailure.cause), "the failure carries validation issues");
  assert.deepEqual(
    streamFailure.cause.map((issue: unknown) => requiredRecord(issue, "issue").path),
    [["mark"]],
  );
});
