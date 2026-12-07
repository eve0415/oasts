import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { TransformError } from "../result.ts";
import {
  decodeMultipartResponse,
  decodePositionalMultipartResponse,
  type MultipartResponsePartShape,
  type PositionalResponsePartPlan,
} from "../serialize.ts";
import {
  decodeInt64,
  losslessInt64,
  losslessInt64Reviver,
  withLosslessJson,
} from "../transform-runtime.ts";
import {
  createTransport,
  execute,
  type ExecutionResult,
  type OperationDescriptor,
  type ResponseMediaDecoder,
} from "../transport.ts";
import { isDocumented } from "./result-narrowing.ts";

const POINTER = {
  logicalSourceId: "workspace/openapi.yaml",
  jsonPointer: "/components/schemas/Counter/properties/n",
};
// `n` is an int64 and `x` a plain `type: number`, so only `n` may come back exact.
const COUNTER = '{"n":9007199254740993,"x":12345678901234567890}';
const DECODED = { n: 9007199254740993n, x: 12345678901234567000 };
const WIRE: MultipartResponsePartShape = { payload: "wire", repeated: false };

// The failure an assertion reports, with every bigint spelled out, since `JSON.stringify` refuses one.
function described(value: unknown): string {
  return JSON.stringify(value, (_key, member: unknown) =>
    typeof member === "bigint" ? `${member}n` : member,
  );
}

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

// What a generated `check…Part{k}` does for `{ n: int64, x: number }`: revive the exact token at `n` from the lossless value, then decode, so `x` keeps its plain parse.
// Every call's lossless value is recorded, so a test can see what the decoder handed it.
function counterHook(seen: unknown[] = []): (data: unknown, lossless: unknown) => unknown {
  return (data, lossless) => {
    seen.push(lossless);
    if (!isRecord(data)) {
      throw new TransformError({
        direction: "response",
        code: "invalid-wire-value",
        sourcePointer: POINTER,
        applicationPath: [],
        cause: data,
      });
    }
    const n = withLosslessJson(lossless, () => losslessInt64(["n"]));
    if (typeof n !== "number" && typeof n !== "bigint") {
      throw new TypeError("no integer at n");
    }
    return { n: decodeInt64(n, POINTER, ["n"]), x: data.x };
  };
}

// The hook of a part whose schema is the int64 itself.
function scalarHook(seen: unknown[]): (data: unknown, lossless: unknown) => unknown {
  return (data, lossless) => {
    seen.push(data);
    const n = withLosslessJson(lossless, () => losslessInt64([]));
    if (typeof n !== "number" && typeof n !== "bigint") {
      throw new TypeError("no integer");
    }
    return decodeInt64(n, POINTER, []);
  };
}

function operation(media: string, decoder: ResponseMediaDecoder): OperationDescriptor {
  return {
    operationId: "readTally",
    method: "GET",
    path: [[{ kind: "literal", text: "/tally" }]],
    params: [],
    body: null,
    accept: null,
    credentialHeaders: [],
    security: null,
    responses: [
      {
        match: "200",
        kind: "exact",
        status: 200,
        bodyless: false,
        media: [[media, decoder]],
        hasContentTypeDiscriminant: false,
      },
    ],
    baseUrl: { kind: "literal", value: "https://example.test" },
    fetchDefaults: {},
  };
}

async function respond(
  contentType: string,
  body: string,
  decoder: ResponseMediaDecoder,
): Promise<ExecutionResult> {
  const transport = createTransport({
    fetch: async (): Promise<Response> =>
      new Response(body, { headers: { "Content-Type": contentType } }),
  });
  return execute(transport, operation(contentType.split(";")[0] ?? "", decoder), {});
}

async function decoded(
  contentType: string,
  body: string,
  decoder: ResponseMediaDecoder,
): Promise<unknown> {
  const result = await respond(contentType, body, decoder);
  assert.ok(isDocumented(result) && result.ok, described(result));
  return isDocumented(result) && result.ok ? result.data : undefined;
}

function multipart(boundary: string, parts: readonly string[]): string {
  return `${parts.map((part) => `--${boundary}\r\n${part}\r\n`).join("")}--${boundary}--`;
}

function formPart(name: string, contentType: string, body: string): string {
  return `Content-Disposition: form-data; name="${name}"\r\nContent-Type: ${contentType}\r\n\r\n${body}`;
}

function named(
  parts: readonly (MultipartResponsePartShape & { readonly name: string })[],
  additional: MultipartResponsePartShape = WIRE,
): ResponseMediaDecoder {
  return {
    decode: decodeMultipartResponse,
    plan: { parts, additional },
    lossless: losslessInt64Reviver,
  };
}

function positional(
  prefix: readonly PositionalResponsePartPlan[],
  rest: PositionalResponsePartPlan | null,
): ResponseMediaDecoder {
  return {
    decodeParts: decodePositionalMultipartResponse,
    plan: { prefix, rest, required: prefix.length },
    lossless: losslessInt64Reviver,
  };
}

describe("a JSON part of a buffered multipart response decodes its int64 from its exact token", () => {
  test("a named part, whose hook gets the plain parse and the lossless parse", async () => {
    const seen: unknown[] = [];
    assert.deepEqual(
      await decoded(
        "multipart/form-data; boundary=b",
        multipart("b", [
          formPart("doc", "application/json", COUNTER),
          formPart("label", "text/plain", "hi"),
        ]),
        named([
          { name: "doc", payload: "json", repeated: false, hook: counterHook(seen) },
          { name: "label", payload: "text", repeated: false },
        ]),
      ),
      { doc: DECODED, label: "hi" },
    );
    assert.deepEqual(seen, [{ n: 9007199254740993n, x: 12345678901234567890n }]);
  });

  test("a part repeated by name runs its hook once per occurrence", async () => {
    const seen: unknown[] = [];
    assert.deepEqual(
      await decoded(
        "multipart/form-data; boundary=b",
        multipart("b", [
          formPart("docs", "application/json", COUNTER),
          formPart("docs", "application/json", '{"n":-9007199254740995,"x":1}'),
        ]),
        named([{ name: "docs", payload: "json", repeated: true, hook: counterHook(seen) }]),
      ),
      { docs: [DECODED, { n: -9007199254740995n, x: 1 }] },
    );
    assert.equal(seen.length, 2);
  });

  test("a part naming no declared property decodes under the hook of `additional`", async () => {
    assert.deepEqual(
      await decoded(
        "multipart/form-data; boundary=b",
        multipart("b", [formPart("zzz", "application/json", COUNTER)]),
        named([], { payload: "json", repeated: false, hook: counterHook() }),
      ),
      { zzz: DECODED },
    );
  });

  test("a positional prefix and rest part, the hook running before a form-data name or declared headers wrap the value", async () => {
    assert.deepEqual(
      await decoded(
        "multipart/form-data; boundary=b",
        multipart("b", [
          formPart("doc", "application/json", COUNTER),
          `Content-Disposition: form-data; name="any"\r\nContent-Type: application/json\r\n\r\n{"n":9007199254740997,"x":3}`,
        ]),
        positional(
          [{ naming: { kind: "named", name: "doc" }, payload: "json", hook: counterHook() }],
          { naming: { kind: "caller" }, payload: "json", hook: counterHook() },
        ),
      ),
      [{ doc: DECODED }, { any: { n: 9007199254740997n, x: 3 } }],
    );
    assert.deepEqual(
      await decoded(
        "multipart/mixed; boundary=b",
        multipart("b", [`Content-Type: application/json\r\nX-Rev: 3\r\n\r\n${COUNTER}`]),
        positional(
          [
            {
              naming: { kind: "unnamed" },
              payload: "json",
              headers: [{ name: "X-Rev", required: true }],
              hook: counterHook(),
            },
          ],
          null,
        ),
      ),
      [{ body: DECODED, headers: { "X-Rev": "3" } }],
    );
  });

  test("a nested part's JSON part is parsed again with the entry's reviver", async () => {
    const inner = multipart("c", [
      formPart("inner", "application/json", COUNTER),
      formPart("t", "text/plain", "hey"),
    ]);
    assert.deepEqual(
      await decoded(
        "multipart/mixed; boundary=b",
        multipart("b", [`Content-Type: multipart/form-data; boundary=c\r\n\r\n${inner}`]),
        positional(
          [
            {
              naming: { kind: "unnamed" },
              payload: "multipart",
              nested: {
                parts: [
                  { name: "inner", payload: "json", repeated: false, hook: counterHook() },
                  { name: "t", payload: "text", repeated: false },
                ],
                additional: WIRE,
              },
            },
          ],
          null,
        ),
      ),
      [{ inner: DECODED, t: "hey" }],
    );
  });

  test("a selected part runs its hook under its JSON media only, and its text media reads the digits", async () => {
    const seen: unknown[] = [];
    const either: MultipartResponsePartShape & { readonly name: string } = {
      name: "either",
      payload: "selected",
      admitted: ["application/json", "text/plain"],
      payloads: ["json", "text"],
      scalar: "int64",
      repeated: true,
      hook: scalarHook(seen),
    };
    assert.deepEqual(
      await decoded(
        "multipart/form-data; boundary=b",
        multipart("b", [
          formPart("either", "application/json", "9007199254740993"),
          formPart("either", "text/plain", "9007199254740995"),
        ]),
        named([either]),
      ),
      { either: [9007199254740993n, 9007199254740995n] },
    );
    assert.deepEqual(seen, [9007199254740992]);
  });

  test("a part decoded as text never runs a hook", async () => {
    const seen: unknown[] = [];
    assert.deepEqual(
      await decoded(
        "multipart/form-data; boundary=b",
        multipart("b", [formPart("label", "text/plain", "9007199254740993")]),
        named([{ name: "label", payload: "text", repeated: false, hook: scalarHook(seen) }]),
      ),
      { label: "9007199254740993" },
    );
    assert.deepEqual(seen, []);
  });

  test("an entry carrying no reviver hands the hook the plain parse as its lossless value", async () => {
    const seen: unknown[] = [];
    assert.deepEqual(
      await decoded(
        "multipart/form-data; boundary=b",
        multipart("b", [formPart("doc", "application/json", '{"n":42,"x":12345678901234567890}')]),
        {
          decode: decodeMultipartResponse,
          plan: {
            parts: [{ name: "doc", payload: "json", repeated: false, hook: counterHook(seen) }],
            additional: WIRE,
          },
        },
      ),
      { doc: { n: 42n, x: 12345678901234567000 } },
    );
    assert.deepEqual(seen, [{ n: 42, x: 12345678901234567000 }]);
  });
});

// A hook's conversion failure surfaces as the response-transform a JSON body's codec reports.
function assertTransformFailure(result: ExecutionResult): void {
  assert.equal(result.outcome, "response-transform", described(result));
  assert.ok(result.outcome === "response-transform" && result.error instanceof TransformError);
  assert.equal(
    result.outcome === "response-transform" ? result.error.code : undefined,
    "invalid-wire-value",
  );
}

describe("a hook that cannot convert its part", () => {
  test("fails the response as response-transform, by name and by position", async () => {
    assertTransformFailure(
      await respond(
        "multipart/form-data; boundary=b",
        multipart("b", [formPart("doc", "application/json", "null")]),
        named([{ name: "doc", payload: "json", repeated: false, hook: counterHook() }]),
      ),
    );
    assertTransformFailure(
      await respond(
        "multipart/mixed; boundary=b",
        multipart("b", [`Content-Type: application/json\r\n\r\n[1]`]),
        positional([], { naming: { kind: "unnamed" }, payload: "json", hook: counterHook() }),
      ),
    );
  });

  test("inside a nested part, fails as response-transform rather than as a malformed nested body", async () => {
    const inner = multipart("c", [formPart("inner", "application/json", "null")]);
    assertTransformFailure(
      await respond(
        "multipart/mixed; boundary=b",
        multipart("b", [`Content-Type: multipart/form-data; boundary=c\r\n\r\n${inner}`]),
        positional(
          [
            {
              naming: { kind: "unnamed" },
              payload: "multipart",
              nested: {
                parts: [{ name: "inner", payload: "json", repeated: false, hook: counterHook() }],
                additional: WIRE,
              },
            },
          ],
          null,
        ),
      ),
    );
  });

  test("while a part that is not JSON at all still fails as response-decode", async () => {
    const result = await respond(
      "multipart/form-data; boundary=b",
      multipart("b", [formPart("doc", "application/json", "{")]),
      named([{ name: "doc", payload: "json", repeated: false, hook: counterHook() }]),
    );
    assert.equal(result.outcome, "response-decode");
  });
});
