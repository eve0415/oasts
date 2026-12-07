// Multipart parts carried as text whose schema admits a number, a boolean or both and no string: sent as the text `String` writes for the value, and received converted to the scalar by the plan's `scalar` kind, in every shape a client sends or receives a text part.

import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { requestFailure, responseFailure } from "./result-narrowing.ts";
import {
  DecodeError,
  decodeMultipartResponse,
  decodeMultipartStream,
  decodePositionalMultipartResponse,
  encodeMultipartStream,
  type MultipartResponsePartPlan,
  type MultipartResponsePartShape,
  type PositionalResponsePartPlan,
} from "../serialize.ts";
import {
  createTransport,
  execute,
  multipartBody,
  multipartStreamBody,
  positionalMultipartBody,
  type ExecutionResult,
  type MultipartFieldPlan,
  type OperationDescriptor,
  type PositionalPartPlan,
} from "../transport.ts";
import {
  SCALAR_RECEIVE_ACCEPTED,
  SCALAR_RECEIVE_NEVER,
  SCALAR_RECEIVE_REFUSED,
  SCALAR_SEND_ACCEPTED,
  SCALAR_SEND_REFUSED,
  vectorKind,
  vectorValue,
} from "./vectors-scalar-parts.ts";

const ENCODER = new TextEncoder();
const DECODER = new TextDecoder();
const BOUNDARY = "frame";

function operation(
  body: OperationDescriptor["body"],
  responses: OperationDescriptor["responses"] = [],
): OperationDescriptor {
  return {
    operationId: "scalarParts",
    method: "POST",
    path: [[{ kind: "literal", text: "/parts" }]],
    params: [],
    body,
    accept: responses.length === 0 ? null : "multipart/form-data",
    credentialHeaders: [],
    security: null,
    responses,
    baseUrl: { kind: "literal", value: "https://api.example.test" },
    fetchDefaults: {},
  };
}

// The request body as sent, with the boundary the encoder drew replaced by `frame`.
async function sent(body: OperationDescriptor["body"], input: unknown): Promise<string> {
  let captured: Request | undefined;
  const transport = createTransport({
    fetch: async (request) => {
      captured = request;
      return new Response();
    },
  });
  const result = await execute(transport, operation(body), { body: input });
  assert.ok(captured, `nothing was sent: ${String(result.outcome)}`);
  const match = /; boundary=(.*)$/u.exec(captured.headers.get("content-type") ?? "");
  assert.ok(match !== null);
  const boundary = match[1] ?? "";
  return DECODER.decode(await captured.arrayBuffer()).replaceAll(boundary, BOUNDARY);
}

// The message of the request-encode failure an input raises, before anything is sent.
async function encodeFailure(body: OperationDescriptor["body"], input: unknown): Promise<string> {
  const transport = createTransport({
    fetch: async () => {
      throw new Error("a request that fails to encode is never sent");
    },
  });
  const failure = requestFailure(await execute(transport, operation(body), { body: input }));
  if (failure.outcome !== "request-encode") {
    assert.fail(`expected request-encode, received ${failure.outcome}`);
  }
  return failure.message;
}

function textField(
  overrides: Partial<Exclude<MultipartFieldPlan, { readonly payload: "multipart" }>> = {},
): MultipartFieldPlan {
  return {
    name: "count",
    required: true,
    repeated: false,
    wrapper: false,
    payload: "text",
    contentType: { kind: "none" },
    filename: false,
    ...overrides,
  };
}

const TEXT_SLOT = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
} as const satisfies PositionalPartPlan;

type WirePart = { readonly headers: readonly string[]; readonly body: string };

function wire(parts: readonly WirePart[], boundary: string = BOUNDARY): Uint8Array<ArrayBuffer> {
  let text = "";
  for (const part of parts) {
    text += `--${boundary}\r\n${part.headers.map((header) => `${header}\r\n`).join("")}\r\n${part.body}\r\n`;
  }
  return ENCODER.encode(`${text}--${boundary}--`);
}

function named(name: string, body: string): WirePart {
  return { headers: [`Content-Disposition: form-data; name="${name}"`], body };
}

// A `picked` part with the given headers after its Content-Disposition.
function picked(headers: readonly string[], body: string): WirePart {
  return { headers: ['Content-Disposition: form-data; name="picked"', ...headers], body };
}

function decodeNamed(
  parts: readonly MultipartResponsePartPlan[],
  bytes: Uint8Array,
  additional: MultipartResponsePartShape = { payload: "wire", repeated: false },
): Readonly<Record<string, unknown>> {
  return decodeMultipartResponse(bytes, [["boundary", BOUNDARY]], { parts, additional });
}

// The message of the DecodeError a decode throws.
function decodeFailure(decode: () => unknown): string {
  let message = "";
  assert.throws(decode, (error: unknown) => {
    assert.ok(error instanceof DecodeError, String(error));
    message = error.message;
    return true;
  });
  return message;
}

function streamOf(bytes: Uint8Array<ArrayBuffer>): ReadableStream<Uint8Array> {
  return new Blob([bytes]).stream();
}

// The items a streamed response yields before it ends, and what it rejects with if it fails.
async function streamed(
  slot: PositionalResponsePartPlan,
  bytes: Uint8Array<ArrayBuffer>,
  onItem: ((item: unknown) => unknown) | null,
): Promise<{ readonly items: readonly unknown[]; readonly failure: unknown }> {
  const items: unknown[] = [];
  try {
    for await (const item of decodeMultipartStream(
      streamOf(bytes),
      new AbortController().signal,
      [["boundary", BOUNDARY]],
      { slot, limit: 1024 },
      onItem,
    )) {
      items.push(item);
    }
  } catch (failure) {
    return { items, failure };
  }
  return { items, failure: undefined };
}

describe("the scalar part send vectors", () => {
  for (const vector of SCALAR_SEND_ACCEPTED) {
    test(`${typeof vector.value} ${String(vector.value)} is sent as the text ${JSON.stringify(vector.text)}`, async () => {
      assert.equal(
        await sent(multipartBody([textField()]), { count: vector.value }),
        `--frame\r\nContent-Disposition: form-data; name="count"\r\n\r\n${vector.text}\r\n--frame--`,
      );
    });
  }

  for (const vector of SCALAR_SEND_REFUSED) {
    test(`${String(vector.value)} is refused with request-encode`, async () => {
      // A null part is refused before its payload is written, as every shape refuses it.
      assert.equal(
        await encodeFailure(multipartBody([textField()]), { count: vector.value }),
        vector.value === null
          ? "multipart field count cannot be null"
          : "text multipart fields require a finite number",
      );
    });
  }
});

describe("a scalar text part sent", () => {
  test("refuses a Blob under a text media", async () => {
    assert.equal(
      await encodeFailure(multipartBody([textField()]), { count: new Blob(["1"]) }),
      "text multipart fields require a string, number, boolean or bigint",
    );
  });

  test("by name as each item of a repeated field", async () => {
    assert.equal(
      await sent(multipartBody([textField({ repeated: true })]), { count: [1, true, "x", 2n] }),
      [
        '--frame\r\nContent-Disposition: form-data; name="count"\r\n\r\n1',
        '--frame\r\nContent-Disposition: form-data; name="count"\r\n\r\ntrue',
        '--frame\r\nContent-Disposition: form-data; name="count"\r\n\r\nx',
        '--frame\r\nContent-Disposition: form-data; name="count"\r\n\r\n2',
        "--frame--",
      ].join("\r\n"),
    );
  });

  // A text entry of a per-media list sends the scalar, and refuses a non-finite one; a JSON entry still writes `NaN` as JSON does, so the refusal follows the text payload rather than the value.
  test("by name under the text entry of a per-media list", async () => {
    const field = textField({
      wrapper: true,
      payload: "json",
      payloads: ["json", "text"],
      contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
    });
    assert.equal(
      await sent(multipartBody([field]), { count: { body: 2.5, contentType: "text/plain" } }),
      '--frame\r\nContent-Disposition: form-data; name="count"\r\nContent-Type: text/plain\r\n\r\n2.5\r\n--frame--',
    );
    assert.equal(
      await encodeFailure(multipartBody([field]), {
        count: { body: Number.NaN, contentType: "text/plain" },
      }),
      "text multipart fields require a finite number",
    );
    assert.equal(
      await sent(multipartBody([field]), {
        count: { body: Number.NaN, contentType: "application/json" },
      }),
      '--frame\r\nContent-Disposition: form-data; name="count"\r\nContent-Type: application/json\r\n\r\nnull\r\n--frame--',
    );
  });

  test("by position, and as the body of a wrapper whose header is written beside it", async () => {
    const body = positionalMultipartBody(
      {
        prefix: [
          TEXT_SLOT,
          {
            ...TEXT_SLOT,
            wrapper: true,
            headers: [{ name: "X-Count", required: true }],
          },
        ],
        rest: TEXT_SLOT,
        required: 1,
      },
      "multipart/mixed",
    );
    assert.equal(
      await sent(body, [1.5, { body: false, headers: { "X-Count": 3 } }, 7n]),
      [
        "--frame\r\nContent-Type: text/plain\r\n\r\n1.5",
        "--frame\r\nContent-Type: text/plain\r\nX-Count: 3\r\n\r\nfalse",
        "--frame\r\nContent-Type: text/plain\r\n\r\n7",
        "--frame--",
      ].join("\r\n"),
    );
    assert.equal(
      await encodeFailure(body, [Number.NEGATIVE_INFINITY]),
      "text multipart fields require a finite number",
    );
  });

  test("as a part of a stream, which a non-finite number errors after the parts before it", async () => {
    let closed = 0;
    async function* source(): AsyncGenerator {
      try {
        yield 1;
        yield false;
        yield Number.NaN;
      } finally {
        closed += 1;
      }
    }
    const serialized = await multipartStreamBody("multipart/mixed", TEXT_SLOT, (parts) =>
      encodeMultipartStream(parts, BOUNDARY),
    )(source());
    assert.ok(serialized.body instanceof ReadableStream);
    const reader = serialized.body.getReader();
    let text = "";
    let failure: unknown;
    for (;;) {
      try {
        const step = await reader.read();
        if (step.done) {
          break;
        }
        text += DECODER.decode(step.value);
      } catch (error) {
        failure = error;
        break;
      }
    }
    assert.equal(
      text,
      "--frame\r\nContent-Type: text/plain\r\n\r\n1\r\n--frame\r\nContent-Type: text/plain\r\n\r\nfalse\r\n--frame",
    );
    assert.ok(failure instanceof TypeError);
    assert.equal(failure.message, "text multipart fields require a finite number");
    assert.equal(closed, 1);
  });
});

// A `picked` part admitting a number or the strings `"5"` and `auto`, listed as JSON and text.
const LEVEL_PICKED = {
  name: "picked",
  payload: "selected",
  admitted: ["application/json", "text/plain"],
  payloads: ["json", "text"],
  scalar: "number|string",
  literals: ["5"],
  repeated: false,
} as const satisfies MultipartResponsePartPlan;

// The `picked` value one part decodes to under `LEVEL_PICKED`.
function decodeLevel(contentType: string, body: string): unknown {
  return decodeNamed([LEVEL_PICKED], wire([picked([`Content-Type: ${contentType}`], body)]))[
    "picked"
  ];
}

describe("a part admitting a number or a closed set of strings listed as JSON and text", () => {
  test("keeps a listed literal as its string under text, converts any other number, and parses JSON", () => {
    assert.deepEqual(
      [
        decodeLevel("text/plain", "5"),
        decodeLevel("text/plain", "7"),
        decodeLevel("text/plain", "auto"),
        decodeLevel("application/json", "5"),
        decodeLevel("application/json", '"5"'),
      ],
      ["5", 7, "auto", 5, "5"],
    );
  });
});

describe("the scalar part receive vectors", () => {
  for (const vector of SCALAR_RECEIVE_ACCEPTED) {
    test(`${vectorKind(vector)} ${JSON.stringify(vector.text)} decodes to ${vectorValue(vector.value)}`, () => {
      const decoded = decodeNamed(
        [
          {
            name: "value",
            payload: "text",
            scalar: vector.kind,
            literals: vector.literals,
            repeated: false,
          },
        ],
        wire([named("value", vector.text)]),
      );
      assert.ok(Object.is(decoded.value, vector.value), `decoded ${String(decoded.value)}`);
    });
  }

  for (const vector of SCALAR_RECEIVE_REFUSED) {
    test(`${vectorKind(vector)} ${JSON.stringify(vector.text)} fails to decode`, () => {
      const message = decodeFailure(() =>
        decodeNamed(
          [
            {
              name: "value",
              payload: "text",
              scalar: vector.kind,
              literals: vector.literals,
              repeated: false,
            },
          ],
          wire([named("value", vector.text)]),
        ),
      );
      assert.equal(
        message,
        `multipart part "value" is not the ${vector.kind} text its schema declares`,
      );
    });
  }

  for (const vector of SCALAR_RECEIVE_NEVER) {
    test(`never ${JSON.stringify(vector.text)} fails to decode`, () => {
      const message = decodeFailure(() =>
        decodeNamed(
          [
            {
              name: "value",
              payload: "text",
              scalar: vector.kind,
              repeated: false,
            },
          ],
          wire([named("value", vector.text)]),
        ),
      );
      assert.equal(message, 'multipart part "value" admits no value a text part decodes to');
    });
  }
});

describe("a scalar text part received", () => {
  test("by name, as each item of a repeated part, and under additionalProperties", () => {
    const decoded = decodeNamed(
      [
        { name: "count", payload: "text", scalar: "number", repeated: false },
        { name: "flags", payload: "text", scalar: "boolean", repeated: true },
        { name: "label", payload: "text", repeated: false },
      ],
      wire([
        named("count", "3"),
        named("flags", "true"),
        named("label", "7"),
        named("flags", "false"),
        named("extra", "1e3"),
      ]),
      { payload: "text", scalar: "number|boolean", repeated: false },
    );
    assert.deepEqual(decoded, { count: 3, flags: [true, false], label: "7", extra: 1000 });
  });

  test("leaves a JSON or byte part as its payload decodes it, whatever its scalar kind", () => {
    const decoded = decodeNamed(
      [
        { name: "json", payload: "json", scalar: "boolean", repeated: false },
        { name: "bytes", payload: "binary", scalar: "number", repeated: false },
      ],
      wire([named("json", "1"), named("bytes", "2")]),
    );
    assert.equal(decoded.json, 1);
    assert.deepEqual(decoded.bytes, Uint8Array.of(0x32));
  });

  test("by position, named by form data, and as the body of a wrapper whose headers stay strings", () => {
    const decoded = decodePositionalMultipartResponse(
      wire([
        { headers: [], body: "-1.5" },
        named("ready", "true"),
        { headers: ["X-Count: 4"], body: "0" },
      ]),
      [["boundary", BOUNDARY]],
      {
        prefix: [
          { naming: { kind: "unnamed" }, payload: "text", scalar: "number" },
          { naming: { kind: "named", name: "ready" }, payload: "text", scalar: "boolean" },
        ],
        rest: {
          naming: { kind: "unnamed" },
          payload: "text",
          scalar: "number",
          headers: [{ name: "X-Count", required: true }],
        },
        required: 1,
      },
    );
    assert.deepEqual(decoded, [-1.5, { ready: true }, { body: 0, headers: { "X-Count": "4" } }]);
  });

  test("by position fails to decode a text that is not its scalar, naming the part's index", () => {
    const message = decodeFailure(() =>
      decodePositionalMultipartResponse(
        wire([{ headers: [], body: "yes" }]),
        [["boundary", BOUNDARY]],
        {
          prefix: [],
          rest: { naming: { kind: "unnamed" }, payload: "text", scalar: "boolean" },
          required: 0,
        },
      ),
    );
    assert.equal(message, "multipart part 0 is not the boolean text its schema declares");
  });

  test("as a part of a nested multipart part", () => {
    const inner = DECODER.decode(wire([named("total", "12")], "inner"));
    const decoded = decodeNamed(
      [
        {
          name: "summary",
          payload: "multipart",
          nested: {
            parts: [{ name: "total", payload: "text", scalar: "number", repeated: false }],
            additional: { payload: "wire", repeated: false },
          },
          repeated: false,
        },
      ],
      wire([
        {
          headers: [
            'Content-Disposition: form-data; name="summary"',
            "Content-Type: multipart/form-data; boundary=inner",
          ],
          body: inner,
        },
      ]),
    );
    assert.deepEqual(decoded, { summary: { total: 12 } });
  });

  // A part whose media mix JSON and text, as `application/json, text/plain` declares them: the JSON media is parsed whatever the scalar kind, and the text media converts by it.
  const PICKED = {
    name: "picked",
    payload: "selected",
    admitted: ["application/json", "text/plain"],
    payloads: ["json", "text"],
    scalar: "number",
    repeated: false,
  } as const satisfies MultipartResponsePartPlan;

  for (const [body, value] of [
    ["5", 5],
    [" 5", 5],
    ["5\n", 5],
    ["null", null],
    ['"5"', "5"],
  ] as const) {
    test(`under a JSON media of a list mixing JSON and text, parses ${JSON.stringify(body)} as JSON`, () => {
      const decoded = decodeNamed(
        [PICKED],
        wire([picked(["Content-Type: application/json"], body)]),
      );
      assert.deepEqual(decoded, { picked: value });
    });
  }

  test("under a text media of a list mixing JSON and text, converts the text by the scalar kind", () => {
    assert.deepEqual(decodeNamed([PICKED], wire([picked(["Content-Type: text/plain"], "5")])), {
      picked: 5,
    });
    for (const body of ["null", "x"]) {
      const message = decodeFailure(() =>
        decodeNamed([PICKED], wire([picked(["Content-Type: text/plain"], body)])),
      );
      assert.equal(message, 'multipart part "picked" is not the number text its schema declares');
    }
    // A part with no Content-Type is text/plain (RFC 7578 §4.4).
    assert.deepEqual(decodeNamed([PICKED], wire([picked([], "7")])), { picked: 7 });
  });

  test("under a Content-Type matching none of the media of a list mixing JSON and text, fails rather than keeping its bytes", () => {
    const message = decodeFailure(() =>
      decodeNamed([PICKED], wire([picked(["Content-Type: application/xml"], "5")])),
    );
    assert.equal(
      message,
      'multipart part "picked" has a Content-Type its Encoding Object does not declare',
    );
  });

  test("buffered through the transport, as the converted value or a response-decode failure", async () => {
    const descriptor = operation(null, [
      {
        match: "200",
        kind: "exact",
        status: 200,
        bodyless: false,
        media: [
          [
            "multipart/form-data",
            {
              decode: decodeMultipartResponse,
              plan: {
                parts: [{ name: "count", payload: "text", scalar: "number", repeated: false }],
                additional: { payload: "wire", repeated: false },
              },
            },
          ],
        ],
        hasContentTypeDiscriminant: false,
      },
    ]);
    async function call(count: string): Promise<ExecutionResult> {
      const response = new Response(wire([named("count", count)]), {
        status: 200,
        headers: { "Content-Type": `multipart/form-data; boundary=${BOUNDARY}` },
      });
      return execute(createTransport({ fetch: async () => response }), descriptor, {});
    }

    const decoded = await call("42");
    assert.equal(decoded.outcome, 200);
    assert.ok("data" in decoded);
    assert.deepEqual(decoded.data, { count: 42 });

    const failure = responseFailure(await call("4 2"));
    assert.equal(failure.outcome, "response-decode");
    assert.ok(failure.cause instanceof DecodeError);
    assert.equal(
      failure.cause.message,
      'multipart part "count" is not the number text its schema declares',
    );
  });

  const STREAM_SLOT = {
    naming: { kind: "unnamed" },
    payload: "text",
    scalar: "number",
    headers: [{ name: "X-Count", required: false }],
  } as const satisfies PositionalResponsePartPlan;

  const STREAM_PARTS = [
    { headers: [], body: "1" },
    { headers: ["X-Count: 2"], body: "2.5" },
    { headers: [], body: "two" },
    { headers: [], body: "4" },
  ];

  // The per-item check runs on the converted body before its headers wrap it, so a check that admits numbers alone passes the parts before the unconvertible one.
  for (const [label, onItem] of [
    ["with no per-item check", null],
    [
      "with a per-item check that admits numbers alone",
      (item: unknown): unknown => {
        if (typeof item !== "number") {
          throw new TypeError(`${String(item)} is not a number`);
        }
        return item;
      },
    ],
  ] as const) {
    test(`as a part of a stream ${label}, failing after the parts before an unconvertible one`, async () => {
      const { items, failure } = await streamed(STREAM_SLOT, wire(STREAM_PARTS), onItem);
      assert.deepEqual(items, [
        { body: 1, headers: {} },
        { body: 2.5, headers: { "X-Count": "2" } },
      ]);
      assert.ok(
        typeof failure === "object" &&
          failure !== null &&
          "kind" in failure &&
          "itemsYielded" in failure &&
          "cause" in failure,
      );
      assert.equal(failure.kind, "sequence");
      assert.equal(failure.itemsYielded, 2);
      assert.ok(failure.cause instanceof DecodeError);
      assert.equal(
        failure.cause.message,
        "multipart part 2 is not the number text its schema declares",
      );
    });
  }
});

// A text part never decodes to `null`: a part whose schema admits only null or nothing carries the kind `never`, which refuses every text, while a JSON media beside it still parses `null`.
describe("a text part whose schema admits no value a text part decodes to", () => {
  test("by position fails to decode, naming the part's index, after the parts before it decoded", () => {
    const message = decodeFailure(() =>
      decodePositionalMultipartResponse(
        wire([
          { headers: [], body: "1" },
          { headers: [], body: "null" },
        ]),
        [["boundary", BOUNDARY]],
        {
          prefix: [
            { naming: { kind: "unnamed" }, payload: "text", scalar: "number" },
            { naming: { kind: "unnamed" }, payload: "text", scalar: "never" },
          ],
          rest: null,
          required: 2,
        },
      ),
    );
    assert.equal(message, "multipart part 1 admits no value a text part decodes to");
  });

  const NULL_PICKED = {
    name: "picked",
    payload: "selected",
    admitted: ["application/json", "text/plain"],
    payloads: ["json", "text"],
    scalar: "never",
    repeated: false,
  } as const satisfies MultipartResponsePartPlan;

  test("under a list mixing JSON and text, parses JSON null and refuses the text and an undeclared Content-Type", () => {
    assert.deepEqual(
      decodeNamed([NULL_PICKED], wire([picked(["Content-Type: application/json"], "null")])),
      { picked: null },
    );
    assert.equal(
      decodeFailure(() =>
        decodeNamed([NULL_PICKED], wire([picked(["Content-Type: text/plain"], "null")])),
      ),
      'multipart part "picked" admits no value a text part decodes to',
    );
    assert.equal(
      decodeFailure(() =>
        decodeNamed([NULL_PICKED], wire([picked(["Content-Type: application/xml"], "null")])),
      ),
      'multipart part "picked" has a Content-Type its Encoding Object does not declare',
    );
  });

  test("buffered through the transport, fails with response-decode", async () => {
    const descriptor = operation(null, [
      {
        match: "200",
        kind: "exact",
        status: 200,
        bodyless: false,
        media: [
          [
            "multipart/form-data",
            {
              decode: decodeMultipartResponse,
              plan: {
                parts: [{ name: "gone", payload: "text", scalar: "never", repeated: false }],
                additional: { payload: "wire", repeated: false },
              },
            },
          ],
        ],
        hasContentTypeDiscriminant: false,
      },
    ]);
    const response = new Response(wire([named("gone", "null")]), {
      status: 200,
      headers: { "Content-Type": `multipart/form-data; boundary=${BOUNDARY}` },
    });
    const failure = responseFailure(
      await execute(createTransport({ fetch: async () => response }), descriptor, {}),
    );
    assert.equal(failure.outcome, "response-decode");
    assert.ok(failure.cause instanceof DecodeError);
    assert.equal(
      failure.cause.message,
      'multipart part "gone" admits no value a text part decodes to',
    );
  });

  test("as a part of a stream, fails the iteration at its first part", async () => {
    const { items, failure } = await streamed(
      { naming: { kind: "unnamed" }, payload: "text", scalar: "never" },
      wire([
        { headers: [], body: "null" },
        { headers: [], body: "null" },
      ]),
      null,
    );
    assert.deepEqual(items, []);
    assert.ok(
      typeof failure === "object" &&
        failure !== null &&
        "kind" in failure &&
        "itemsYielded" in failure &&
        "cause" in failure,
    );
    assert.equal(failure.kind, "sequence");
    assert.equal(failure.itemsYielded, 0);
    assert.ok(failure.cause instanceof DecodeError);
    assert.equal(failure.cause.message, "multipart part 0 admits no value a text part decodes to");
  });
});
