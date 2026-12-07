// Multipart parts whose schema admits both a value with a text form and an object or array: sent under the media their value takes, an object or array as JSON and anything else as text, in every shape a client sends a part, and received by their Content-Type through a part selecting between the same two media.

import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { requestFailure } from "./result-narrowing.ts";
import {
  DecodeError,
  decodeMultipartResponse,
  encodeMultipartStream,
  type MultipartResponsePartPlan,
} from "../serialize.ts";
import {
  createTransport,
  execute,
  multipartBody,
  multipartStreamBody,
  positionalMultipartBody,
  type MultipartFieldPlan,
  type OperationDescriptor,
  type PositionalPartPlan,
} from "../transport.ts";
import {
  BY_VALUE_RECEIVE_ACCEPTED,
  BY_VALUE_RECEIVE_REFUSED,
  BY_VALUE_SEND_ACCEPTED,
  BY_VALUE_SEND_REFUSED,
  PLAIN_OR_JSON,
  type ByValueMedia,
  type ByValueReceiveRefused,
  type ByValueSendRefusal,
} from "./vectors-by-value-parts.ts";

const ENCODER = new TextEncoder();
const DECODER = new TextDecoder();

function operation(body: OperationDescriptor["body"]): OperationDescriptor {
  return {
    operationId: "byValueParts",
    method: "POST",
    path: [[{ kind: "literal", text: "/parts" }]],
    params: [],
    body,
    accept: null,
    credentialHeaders: [],
    security: null,
    responses: [],
    baseUrl: { kind: "literal", value: "https://api.example.test" },
    fetchDefaults: {},
  };
}

// The request body as sent, with the boundary the encoder drew replaced by `frame` and that of a nested body, if any, by `inner`.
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
  const outer = /; boundary=(.*)$/u.exec(captured.headers.get("content-type") ?? "")?.[1];
  assert.ok(outer !== undefined);
  let text = DECODER.decode(await captured.arrayBuffer()).replaceAll(outer, "frame");
  const inner = /boundary=([^\r\n;]+)\r\n/u.exec(text)?.[1];
  if (inner !== undefined) {
    text = text.replaceAll(inner, "inner");
  }
  return text;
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

function byValueField(
  name: string,
  media: ByValueMedia = PLAIN_OR_JSON,
  repeated = false,
): MultipartFieldPlan {
  return {
    name,
    required: true,
    repeated,
    wrapper: false,
    payload: "text",
    contentType: { kind: "by-value", ...media },
    filename: false,
  };
}

const BY_VALUE_SLOT = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "text",
  contentType: { kind: "by-value", text: "text/plain", json: "application/json" },
} as const satisfies PositionalPartPlan;

// What a by-name part `v` refuses each send refusal with; `null` and `undefined` reach a part only as an item of a repeated field, and are refused there before the part's media is chosen.
const NAMED_REFUSAL = {
  null: "multipart field v cannot be null",
  undefined: "multipart field v has no body",
  "non-finite": "text multipart fields require a finite number",
  bytes: "multipart field v takes no upload, since it is sent as text or JSON by its value",
} as const satisfies Record<ByValueSendRefusal, string>;

describe("the by-value part send vectors", () => {
  for (const vector of BY_VALUE_SEND_ACCEPTED) {
    test(`${vector.name} is sent under ${vector.contentType} as ${JSON.stringify(vector.body)}`, async () => {
      assert.equal(
        await sent(multipartBody([byValueField("v", vector.media)]), { v: vector.value }),
        `--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: ${vector.contentType}\r\n\r\n${vector.body}\r\n--frame--`,
      );
    });
  }

  for (const vector of BY_VALUE_SEND_REFUSED) {
    test(`${vector.name} is refused with request-encode`, async () => {
      assert.equal(
        await encodeFailure(multipartBody([byValueField("v", PLAIN_OR_JSON, true)]), {
          v: [vector.value],
        }),
        NAMED_REFUSAL[vector.refusal],
      );
    });
  }
});

describe("a by-value part sent", () => {
  test("by name refuses a null field before its media is chosen", async () => {
    assert.equal(
      await encodeFailure(multipartBody([byValueField("v")]), { v: null }),
      "multipart field v cannot be null",
    );
  });

  test("by name as each item of a repeated field, each under the media its own value takes", async () => {
    assert.equal(
      await sent(multipartBody([byValueField("v", PLAIN_OR_JSON, true)]), {
        v: [5, { a: 1 }, "x", [2]],
      }),
      [
        '--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: text/plain\r\n\r\n5',
        '--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: application/json\r\n\r\n{"a":1}',
        '--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: text/plain\r\n\r\nx',
        '--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: application/json\r\n\r\n[2]',
        "--frame--",
      ].join("\r\n"),
    );
  });

  // A part wrapped for its headers is sent by its body's value, so a `contentType` in the wrapper selects nothing.
  test("by position, and as the body of a wrapper whose headers are written beside it", async () => {
    const body = positionalMultipartBody(
      {
        prefix: [
          BY_VALUE_SLOT,
          { ...BY_VALUE_SLOT, wrapper: true, headers: [{ name: "X-Seq", required: true }] },
          { ...BY_VALUE_SLOT, wrapper: true, headers: [{ name: "X-Seq", required: true }] },
        ],
        rest: BY_VALUE_SLOT,
        required: 1,
      },
      "multipart/mixed",
    );
    assert.equal(
      await sent(body, [
        { a: 1 },
        { body: 2, contentType: "application/json", headers: { "X-Seq": 1 } },
        { body: [true], contentType: "text/plain", headers: { "X-Seq": 2 } },
        "x",
      ]),
      [
        '--frame\r\nContent-Type: application/json\r\n\r\n{"a":1}',
        "--frame\r\nContent-Type: text/plain\r\nX-Seq: 1\r\n\r\n2",
        "--frame\r\nContent-Type: application/json\r\nX-Seq: 2\r\n\r\n[true]",
        "--frame\r\nContent-Type: text/plain\r\n\r\nx",
        "--frame--",
      ].join("\r\n"),
    );
    assert.equal(
      await encodeFailure(body, [5, { body: Uint8Array.of(1), headers: { "X-Seq": 1 } }]),
      "positional multipart part 1 takes no upload, since it is sent as text or JSON by its value",
    );
    assert.equal(
      await encodeFailure(body, [5, { headers: { "X-Seq": 1 } }]),
      "positional multipart part 1 has no body",
    );
    assert.equal(
      await encodeFailure(body, [Number.NaN]),
      "text multipart fields require a finite number",
    );
  });

  test("as a part of a stream, which bytes error after the parts before it", async () => {
    let closed = 0;
    async function* source(): AsyncGenerator {
      try {
        yield 5;
        yield { a: 1 };
        yield new Blob(["{}"]);
      } finally {
        closed += 1;
      }
    }
    const serialized = await multipartStreamBody("multipart/mixed", BY_VALUE_SLOT, (parts) =>
      encodeMultipartStream(parts, "frame"),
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
      '--frame\r\nContent-Type: text/plain\r\n\r\n5\r\n--frame\r\nContent-Type: application/json\r\n\r\n{"a":1}\r\n--frame',
    );
    assert.ok(failure instanceof TypeError);
    assert.equal(
      failure.message,
      "positional multipart part 2 takes no upload, since it is sent as text or JSON by its value",
    );
    assert.equal(closed, 1);
  });

  test("as a part of a nested multipart part", async () => {
    const outer = {
      name: "outer",
      required: true,
      repeated: false,
      wrapper: false,
      filename: false,
      payload: "multipart",
      contentType: { kind: "fixed", value: "multipart/form-data" },
      nested: [byValueField("v"), byValueField("w")],
    } as const satisfies MultipartFieldPlan;
    assert.equal(
      await sent(multipartBody([outer]), { outer: { v: { a: 1 }, w: false } }),
      [
        '--frame\r\nContent-Disposition: form-data; name="outer"\r\nContent-Type: multipart/form-data; boundary=inner\r\n',
        '--inner\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: application/json\r\n\r\n{"a":1}',
        '--inner\r\nContent-Disposition: form-data; name="w"\r\nContent-Type: text/plain\r\n\r\nfalse',
        "--inner--",
        "--frame--",
      ].join("\r\n"),
    );
  });
});

type WirePart = { readonly headers: readonly string[]; readonly body: string };

function wire(parts: readonly WirePart[]): Uint8Array<ArrayBuffer> {
  let text = "";
  for (const part of parts) {
    text += `--frame\r\n${part.headers.map((header) => `${header}\r\n`).join("")}\r\n${part.body}\r\n`;
  }
  return ENCODER.encode(`${text}--frame--`);
}

// The `selected` part a by-value response part is planned as: its text media, then its JSON one.
function selectedPart(
  media: ByValueMedia,
  scalar: ByValueReceiveRefused["scalar"],
): MultipartResponsePartPlan {
  return {
    name: "v",
    payload: "selected",
    admitted: [media.text, media.json],
    payloads: ["text", "json"],
    ...(scalar === undefined ? {} : { scalar }),
    repeated: false,
  };
}

function decodeOne(
  media: ByValueMedia,
  scalar: ByValueReceiveRefused["scalar"],
  contentType: string | undefined,
  body: string,
): unknown {
  const headers = ['Content-Disposition: form-data; name="v"'];
  if (contentType !== undefined) {
    headers.push(`Content-Type: ${contentType}`);
  }
  return decodeMultipartResponse(wire([{ headers, body }]), [["boundary", "frame"]], {
    parts: [selectedPart(media, scalar)],
    additional: { payload: "wire", repeated: false },
  }).v;
}

function receiveRefusal(vector: ByValueReceiveRefused): string {
  if (vector.refusal === "scalar") {
    return `multipart part "v" is not the ${String(vector.scalar)} text its schema declares`;
  }
  return vector.refusal === "json"
    ? 'multipart part "v" is not valid JSON'
    : 'multipart part "v" has a Content-Type its Encoding Object does not declare';
}

describe("the by-value part receive vectors, through a part selecting its text or JSON media", () => {
  for (const vector of BY_VALUE_RECEIVE_ACCEPTED) {
    test(`${String(vector.contentType)} ${JSON.stringify(vector.body)} under ${vector.media.text} decodes to ${JSON.stringify(vector.value)}`, () => {
      assert.deepStrictEqual(
        decodeOne(vector.media, vector.scalar, vector.contentType, vector.body),
        vector.value,
      );
    });
  }

  for (const vector of BY_VALUE_RECEIVE_REFUSED) {
    test(`${String(vector.contentType)} ${JSON.stringify(vector.body)} under ${vector.media.text} fails to decode`, () => {
      assert.throws(
        () => decodeOne(vector.media, vector.scalar, vector.contentType, vector.body),
        (error: unknown) => {
          assert.ok(error instanceof DecodeError, String(error));
          assert.equal(error.message, receiveRefusal(vector));
          return true;
        },
      );
    });
  }
});
