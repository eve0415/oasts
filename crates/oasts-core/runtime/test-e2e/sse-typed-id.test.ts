// An OpenAPI 3.2 text-data event whose item schema types its `id` yields that `id` decoded by its schema: a number under the default representation, checked as one when response validation is on, and an int64 read by its digits as a bigint under `types.integer: bigint`.
// An MSW resolver supplies the `id` as the schema types it, and the kernel writes it as the text the client decodes back.
//
// Generated modules cross the dynamic-import boundary as `unknown` and are narrowed with the harness guards, so no generated symbol is imported at type-check time.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { constants } from "node:fs";
import { access, mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import type { ModuleHooks } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { pathToFileURL } from "node:url";

import { getResponse, HttpHandler } from "msw";

import {
  registerGeneratedTsResolution,
  requiredFunction,
  requiredRecord,
  type ExportedFunction,
} from "./harness.ts";

const repoRoot = path.resolve(import.meta.dirname, "../../../..");
const binary = path.join(repoRoot, "target/debug/oasts");
const BASE_URL = "https://counters.example.test";

const DOCUMENT = `openapi: 3.2.0
info:
  title: Counters
  version: 1.0.0
servers:
  - url: ${BASE_URL}
paths:
  /counters:
    get:
      operationId: watchCounters
      responses:
        '200':
          description: One counter per event, numbered by its id.
          content:
            text/event-stream:
              itemSchema:
                type: object
                required: [data]
                properties:
                  data:
                    type: string
                  id:
                    type: integer
                    format: int64
`;

const CONFIGS = {
  number: { artifacts: "  types: true\n  client: true\n  msw: true\n", extra: "" },
  validated: {
    artifacts: "  types: true\n  client: true\n  validators: true\n",
    extra: "",
  },
  bigint: { artifacts: "  types: true\n  client: true\n", extra: "types:\n  integer: bigint\n" },
} as const;

type Variant = keyof typeof CONFIGS;

function config(variant: Variant): string {
  const { artifacts, extra } = CONFIGS[variant];
  const validation =
    variant === "validated"
      ? "validation:\n  engine: generated\n  response: true\n  unchecked: allow\n"
      : 'validation:\n  engine: "off"\n  unchecked: allow\n';
  return `schemaVersion: 1\ninput:\n  path: ./openapi.yaml\noutput: ./generated\nartifacts:\n${artifacts}${extra}${validation}`;
}

let temporaryRoot: string;
let generatedHooks: ModuleHooks | undefined;
const loaded = new Map<string, ExportedFunction>();

function exported(key: string): ExportedFunction {
  const found = loaded.get(key);
  assert.ok(found !== undefined, `${key} is generated before the tests`);
  return found;
}

before(async () => {
  await access(binary, constants.X_OK);
  temporaryRoot = await mkdtemp(path.join(tmpdir(), "oasts-sse-typed-id-e2e-"));
  await symlink(
    path.join(repoRoot, "crates/oasts-core/runtime/node_modules"),
    path.join(temporaryRoot, "node_modules"),
  );
  generatedHooks = registerGeneratedTsResolution(pathToFileURL(temporaryRoot).href);
  for (const variant of ["number", "validated", "bigint"] as const satisfies Variant[]) {
    const root = path.join(temporaryRoot, variant);
    await mkdir(root);
    await writeFile(path.join(root, "openapi.yaml"), DOCUMENT);
    await writeFile(path.join(root, "oasts.yaml"), config(variant));
    execFileSync(binary, ["generate", "--config", "oasts.yaml"], { cwd: root, stdio: "pipe" });
    const load = async (file: string): Promise<unknown> =>
      import(pathToFileURL(path.join(root, "generated", file)).href);
    loaded.set(
      `${variant}.transport`,
      requiredFunction(await load("runtime/transport.ts"), "createTransport"),
    );
    loaded.set(
      `${variant}.watchCounters`,
      requiredFunction(await load("client/operations/watchcounters.ts"), "watchCounters"),
    );
    if (variant === "number") {
      loaded.set(
        "number.handler",
        requiredFunction(await load("msw/handlers/watchcounters.ts"), "watchCountersHandler"),
      );
    }
  }
});

after(async () => {
  generatedHooks?.deregister();
  await rm(temporaryRoot, { recursive: true, force: true });
});

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return typeof value === "object" && value !== null && Symbol.asyncIterator in value;
}

async function drain(
  variant: Variant,
  respond: () => Promise<Response>,
): Promise<{ readonly events: unknown[]; readonly failure: unknown }> {
  const transport = exported(`${variant}.transport`)({ baseUrl: BASE_URL, fetch: respond });
  const result = requiredRecord(
    await exported(`${variant}.watchCounters`)(transport, {}),
    "watchCounters result",
  );
  assert.equal(result.outcome, 200);
  assert.ok(isAsyncIterable(result.data), "an event stream resolves an async iterable");
  const events: unknown[] = [];
  try {
    for await (const event of result.data) {
      events.push(event);
    }
  } catch (failure) {
    return { events, failure };
  }
  return { events, failure: undefined };
}

function eventStream(text: string): () => Promise<Response> {
  return async () => new Response(text, { headers: { "Content-Type": "text/event-stream" } });
}

const STREAM = "id: 42\ndata: a\n\ndata: b\n\nid:\ndata: c\n\nid: 7\ndata: d\n\n";

for (const variant of ["number", "validated"] as const) {
  test(`${variant}: each event's id is the number its text spells, kept by later events and reset by an empty id`, async () => {
    assert.deepEqual(await drain(variant, eventStream(STREAM)), {
      events: [{ data: "a", id: 42 }, { data: "b", id: 42 }, { data: "c" }, { data: "d", id: 7 }],
      failure: undefined,
    });
  });
}

test("bigint: an int64 id decodes to the bigint its digits spell", async () => {
  assert.deepEqual(
    await drain("bigint", eventStream("id: 9007199254740993\ndata: a\n\ndata: b\n\n")),
    {
      events: [
        { data: "a", id: 9007199254740993n },
        { data: "b", id: 9007199254740993n },
      ],
      failure: undefined,
    },
  );
});

for (const variant of ["number", "validated", "bigint"] as const) {
  test(`${variant}: an id that is not the number its schema declares fails the stream after the events already yielded`, async () => {
    const { events, failure } = await drain(
      variant,
      eventStream("id: 1\ndata: a\n\nid: 1.5x\ndata: b\n\n"),
    );
    assert.deepEqual(events, [{ data: "a", id: variant === "bigint" ? 1n : 1 }]);
    const record = requiredRecord(failure, "stream failure");
    assert.equal(record.kind, "sse");
    assert.equal(record.eventsYielded, 1);
    assert.ok(record.cause instanceof SyntaxError, `cause: ${String(record.cause)}`);
    assert.match(record.cause.message, /^SSE id field is not the (number|int64) text/u);
  });
}

test("an MSW resolver supplies the id as a number, which the client decodes back", async () => {
  const handler = exported("number.handler")(({ respond }: { respond: ExportedFunction }) =>
    respond({
      match: 200,
      status: 200,
      contentType: "text/event-stream",
      body: [
        { data: "a", id: 42 },
        { data: "b", id: 9007199254740991 },
      ],
    }),
  );
  assert.ok(handler instanceof HttpHandler, "the generated factory returns an MSW handler");
  const handlers = [handler];
  assert.deepEqual(
    await drain("number", async () => {
      const response = await getResponse(handlers, new Request(`${BASE_URL}/counters`));
      assert.ok(response !== undefined, "the handler answers the request");
      return response;
    }),
    {
      events: [
        { data: "a", id: 42 },
        { data: "b", id: 9007199254740991 },
      ],
      failure: undefined,
    },
  );
});
