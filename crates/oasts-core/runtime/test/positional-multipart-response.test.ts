import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";

import {
  DecodeError,
  decodePositionalMultipartResponse,
  type PositionalResponsePartPlan,
  type PositionalResponsePlan,
} from "../serialize.ts";
import { createTransport, execute, type OperationDescriptor } from "../transport.ts";
import { JSON_TEXT_PART_MEDIA_VECTORS, PART_MEDIA_VECTORS } from "./vectors-part-media.ts";

const ENCODER = new TextEncoder();
const PNG = [0x89, 0x50, 0x4e, 0x47];
const PARAMETERS: readonly (readonly [string, string])[] = [["boundary", "b"]];

function bytes(...chunks: readonly (string | readonly number[])[]): Uint8Array<ArrayBuffer> {
  const encoded = chunks.map((chunk) =>
    typeof chunk === "string" ? ENCODER.encode(chunk) : Uint8Array.from(chunk),
  );
  const joined = new Uint8Array(encoded.reduce((total, chunk) => total + chunk.length, 0));
  let offset = 0;
  for (const chunk of encoded) {
    joined.set(chunk, offset);
    offset += chunk.length;
  }
  return joined;
}

const UNNAMED = { kind: "unnamed" } as const;
const JSON_PART: PositionalResponsePartPlan = { naming: UNNAMED, payload: "json" };
const BINARY_PART: PositionalResponsePartPlan = { naming: UNNAMED, payload: "binary" };
const TEXT_PART: PositionalResponsePartPlan = { naming: UNNAMED, payload: "text" };
const WIRE_PART: PositionalResponsePartPlan = { naming: UNNAMED, payload: "wire" };

// OAS 3.2 §4.15.4.6: a JSON metadata document, then the image it describes, then any further parts.
const READ_DOCUMENT: PositionalResponsePlan = {
  prefix: [JSON_PART, BINARY_PART],
  rest: WIRE_PART,
  required: 2,
};

function decode(body: Uint8Array, plan: PositionalResponsePlan): readonly unknown[] {
  return decodePositionalMultipartResponse(body, PARAMETERS, plan);
}

function decodeError(body: Uint8Array, plan: PositionalResponsePlan): DecodeError {
  let caught: unknown;
  try {
    decode(body, plan);
  } catch (error) {
    caught = error;
  }
  assert.ok(caught instanceof DecodeError);
  return caught;
}

// One encapsulation at boundary `b` carrying `"a"` under `contentType`, or under none.
function quotedPart(contentType: string | undefined): string {
  return contentType === undefined
    ? '--b\r\n\r\n"a"\r\n'
    : `--b\r\nContent-Type: ${contentType}\r\n\r\n"a"\r\n`;
}

describe("positional multipart response", () => {
  test("decodes the ordered parts of the spec example, CRLF-delimited with a preamble and an epilogue", () => {
    const body = bytes(
      "This preamble is ignored.\r\n",
      "--b\r\nContent-Type: application/json\r\n\r\n",
      '{"author":"Ada","license":"CC0"}',
      "\r\n--b\r\nContent-Type: image/png\r\n\r\n",
      PNG,
      "\r\n--b--\r\nThis epilogue is ignored.\r\n",
    );

    assert.deepEqual(decode(body, READ_DOCUMENT), [
      { author: "Ada", license: "CC0" },
      Uint8Array.from(PNG),
    ]);
  });

  test("decodes LF-only delimiters and header lines", () => {
    const body = bytes(
      "--b\nContent-Type: application/json\n\n",
      "[1,2]",
      "\n--b\nContent-Type: image/png\n\n",
      PNG,
      "\n--b--",
    );

    assert.deepEqual(decode(body, READ_DOCUMENT), [[1, 2], Uint8Array.from(PNG)]);
  });

  test("decodes each rest part by its own Content-Type, and a nested multipart part to its raw bytes", () => {
    const nested = "--x\r\nContent-Type: text/plain\r\n\r\ninner\r\n--x--";
    const body = bytes(
      "--b\r\nContent-Type: application/json\r\n\r\nnull",
      "\r\n--b\r\nContent-Type: image/png\r\n\r\n",
      PNG,
      "\r\n--b\r\nContent-Type: text/plain\r\n\r\nnote",
      "\r\n--b\r\n\r\nno content type",
      '\r\n--b\r\nContent-Type: application/vnd.thing+json\r\n\r\n{"a":1}',
      "\r\n--b\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n",
      nested,
      "\r\n--b--",
    );

    assert.deepEqual(decode(body, READ_DOCUMENT), [
      null,
      Uint8Array.from(PNG),
      "note",
      "no content type",
      { a: 1 },
      ENCODER.encode("--x\r\nContent-Type: text/plain\r\n\r\ninner\r\n--x--"),
    ]);
  });

  test("decodes a text slot as text whatever its Content-Type says", () => {
    const body = bytes("--b\r\nContent-Type: application/json\r\n\r\n{}\r\n--b--");

    assert.deepEqual(decode(body, { prefix: [TEXT_PART], rest: null, required: 1 }), ["{}"]);
  });

  test("decodes a part whose media mix text and bytes by the media its Content-Type matches most narrowly", () => {
    // OAS 3.2 §4.15.4.7's resources, plus a JSON range and `*/*`, so every kind of match is reached.
    const mixed: PositionalResponsePartPlan = {
      naming: UNNAMED,
      payload: "selected",
      admitted: ["image/*", "text/css", "text/*", "image/png", "application/json", "*/*"],
      payloads: ["binary", "text", "text", "text", "json", "binary"],
    };
    const body = bytes(
      "--b\r\nContent-Type: text/css; charset=utf-8\r\n\r\np {}\r\n",
      "--b\r\nContent-Type: IMAGE/GIF\r\n\r\n",
      PNG,
      "\r\n--b\r\nContent-Type: image/png\r\n\r\npng as text\r\n",
      '--b\r\nContent-Type: application/json\r\n\r\n{"a":1}\r\n',
      "--b\r\n\r\nplain\r\n",
      "--b\r\nContent-Type: font/woff2\r\n\r\n",
      PNG,
      "\r\n--b\r\nContent-Type: nonsense\r\n\r\n",
      PNG,
      "\r\n--b--",
    );

    // An exact type beats its range in either order, a range beats `*/*`, and a part with no Content-Type is text/plain.
    assert.deepEqual(decode(body, { prefix: [], rest: mixed, required: 0 }), [
      "p {}",
      Uint8Array.from(PNG),
      "png as text",
      { a: 1 },
      "plain",
      Uint8Array.from(PNG),
      Uint8Array.from(PNG),
    ]);
  });

  for (const vector of PART_MEDIA_VECTORS) {
    test(`selects a mixed part's payload as the MSW decoder does: ${vector.cite}`, () => {
      const mixed: PositionalResponsePartPlan = {
        naming: UNNAMED,
        payload: "selected",
        admitted: vector.admitted,
        payloads: vector.payloads,
      };
      // Every part carries `1`, which decodes to a number as JSON, a string as text and one byte as bytes.
      const body = bytes(
        ...vector.parts.map(([contentType]) =>
          contentType === undefined
            ? "--b\r\n\r\n1\r\n"
            : `--b\r\nContent-Type: ${contentType}\r\n\r\n1\r\n`,
        ),
        "--b--",
      );
      const expected = { json: 1, text: "1", binary: Uint8Array.of(0x31) };

      assert.deepEqual(
        decode(body, { prefix: [], rest: mixed, required: 0 }),
        vector.parts.map(([, payload]) => expected[payload]),
      );
    });
  }

  for (const vector of JSON_TEXT_PART_MEDIA_VECTORS) {
    test(`decodes a part listed as JSON and text by its media as the MSW decoder does: ${vector.cite}`, () => {
      const listed: PositionalResponsePartPlan = {
        naming: UNNAMED,
        payload: "selected",
        admitted: vector.admitted,
        payloads: vector.payloads,
      };
      // Every part carries `"a"`, which is the string `a` as JSON and keeps its quotes as text.
      const expected = { json: "a", text: '"a"' };

      assert.deepEqual(
        decode(bytes(...vector.parts.map(([contentType]) => quotedPart(contentType)), "--b--"), {
          prefix: [],
          rest: listed,
          required: 0,
        }),
        vector.parts.map(([, payload]) => expected[payload]),
      );
      for (const contentType of vector.refused) {
        assert.equal(
          decodeError(bytes(quotedPart(contentType), "--b--"), {
            prefix: [],
            rest: listed,
            required: 0,
          }).message,
          "multipart part 0 has a Content-Type its Encoding Object does not declare",
          String(contentType),
        );
      }
    });
  }

  test("decodes a part whose Content-Type none of its media types admits as its raw bytes", () => {
    // §4.15.4.7's resources: a script sent as `application/javascript`, a part with no Content-Type, which is `text/plain`, and a malformed Content-Type each match none of the listed media.
    const mixed: PositionalResponsePartPlan = {
      naming: UNNAMED,
      payload: "selected",
      admitted: ["text/css", "text/javascript", "image/*"],
      payloads: ["text", "text", "binary"],
    };
    const body = bytes(
      "--b\r\nContent-Type: application/javascript; charset=utf-8\r\n\r\nf()\r\n",
      "--b\r\nContent-Type: text/plain\r\n\r\nplain\r\n",
      "--b\r\n\r\nbare\r\n",
      "--b\r\nContent-Type: imagery\r\n\r\n",
      PNG,
      "\r\n--b--",
    );

    assert.deepEqual(decode(body, { prefix: [], rest: mixed, required: 0 }), [
      Uint8Array.of(0x66, 0x28, 0x29),
      Uint8Array.of(0x70, 0x6c, 0x61, 0x69, 0x6e),
      Uint8Array.of(0x62, 0x61, 0x72, 0x65),
      Uint8Array.from(PNG),
    ]);
  });

  test("decodes a response with no parts past an empty prefix to an empty array", () => {
    assert.deepEqual(decode(bytes("--b--"), { prefix: [], rest: WIRE_PART, required: 0 }), []);
  });

  test("refuses fewer parts than the schema requires", () => {
    const body = bytes("--b\r\nContent-Type: application/json\r\n\r\n{}\r\n--b--");

    assert.equal(
      decodeError(body, READ_DOCUMENT).message,
      "multipart response has too few parts: 1 of the 2 its schema requires",
    );
  });

  test("refuses a part past a closed tuple", () => {
    const body = bytes("--b\r\n\r\none\r\n--b\r\n\r\ntwo\r\n--b--");

    assert.equal(
      decodeError(body, { prefix: [TEXT_PART], rest: null, required: 1 }).message,
      "multipart response part 1 is past the 1 its schema admits",
    );
  });

  test("labels a part whose JSON is malformed by its index", () => {
    const body = bytes("--b\r\n\r\nnull\r\n--b\r\n\r\n{\r\n--b--");

    assert.equal(
      decodeError(body, { prefix: [JSON_PART, JSON_PART], rest: null, required: 2 }).message,
      "multipart part 1 is not valid JSON",
    );
  });

  test("labels a malformed part by its index and keeps the reason as the cause", () => {
    const error = decodeError(bytes("--b\r\nno separator\r\n\r\nx\r\n--b--"), {
      prefix: [TEXT_PART],
      rest: null,
      required: 1,
    });

    assert.equal(error.message, "multipart response part 0 is malformed");
    assert.ok(error.cause instanceof DecodeError);
    assert.equal(error.cause.message, "multipart part header field is malformed");
  });

  test("refuses a body whose Content-Type carries no boundary", () => {
    assert.throws(
      () => decodePositionalMultipartResponse(bytes("--b--"), [], READ_DOCUMENT),
      (error) =>
        error instanceof DecodeError &&
        error.message === "multipart response Content-Type has no valid boundary parameter",
    );
  });

  test("refuses a body whose boundary ends in a space, which RFC 2046 does not allow", () => {
    assert.throws(
      () => decodePositionalMultipartResponse(bytes("--b --"), [["boundary", "b "]], READ_DOCUMENT),
      new DecodeError("multipart response Content-Type has no valid boundary parameter"),
    );
  });
});

describe("positional multipart response part headers", () => {
  const PAGE: PositionalResponsePlan = {
    prefix: [
      {
        naming: UNNAMED,
        payload: "text",
        headers: [
          { name: "Content-Location", required: true },
          { name: "X-Revision", required: false },
        ],
      },
    ],
    rest: null,
    required: 1,
  };

  test("surfaces the declared headers as received, and leaves an absent optional one out", () => {
    const body = bytes(
      "--b\r\nContent-Type: text/html\r\ncontent-location:  https://example.com/a.html \r\nX-Other: dropped\r\n\r\n<p>a</p>\r\n--b--",
    );

    const [part] = decode(body, PAGE);

    assert.deepEqual(part, {
      body: "<p>a</p>",
      headers: { "Content-Location": "https://example.com/a.html" },
    });
  });

  test("surfaces an optional header that is present", () => {
    const body = bytes(
      "--b\r\nContent-Location: https://example.com/a.html\r\nX-Revision: 7\r\n\r\nx\r\n--b--",
    );

    assert.deepEqual(decode(body, PAGE), [
      {
        body: "x",
        headers: { "Content-Location": "https://example.com/a.html", "X-Revision": "7" },
      },
    ]);
  });

  test("refuses a part missing a required header", () => {
    const body = bytes("--b\r\nX-Revision: 7\r\n\r\nx\r\n--b--");

    assert.equal(
      decodeError(body, PAGE).message,
      "multipart response part 0 has no Content-Location header, which its Encoding Object requires",
    );
  });

  test("defines a header named __proto__ as an own member", () => {
    const body = bytes("--b\r\n__proto__: polluted\r\n\r\nx\r\n--b--");

    const [part] = decode(body, {
      prefix: [
        { naming: UNNAMED, payload: "text", headers: [{ name: "__proto__", required: true }] },
      ],
      rest: null,
      required: 1,
    });

    assert.ok(typeof part === "object" && part !== null && "headers" in part);
    const headers = part.headers;
    assert.ok(typeof headers === "object" && headers !== null);
    assert.equal(Object.getPrototypeOf(headers), Object.prototype);
    assert.deepEqual(Object.getOwnPropertyDescriptor(headers, "__proto__"), {
      value: "polluted",
      enumerable: true,
      writable: true,
      configurable: true,
    });
  });
});

describe("array-modelled multipart/form-data response", () => {
  const FORM: PositionalResponsePlan = {
    prefix: [
      { naming: { kind: "named", name: "meta" }, payload: "json" },
      { naming: { kind: "named", name: "file" }, payload: "binary" },
    ],
    rest: { naming: { kind: "caller" }, payload: "wire" },
    required: 2,
  };

  test("decodes each part to a one-member object named by its form-data name", () => {
    const body = bytes(
      '--b\r\nContent-Disposition: form-data; name="meta"\r\nContent-Type: application/json\r\n\r\n{"title":"t"}',
      '\r\n--b\r\nContent-Disposition: form-data; name="file"; filename="a.png"\r\nContent-Type: image/png\r\n\r\n',
      PNG,
      '\r\n--b\r\nContent-Disposition: form-data; name="note"\r\n\r\nhello',
      "\r\n--b\r\nContent-Disposition: form-data; name=other\r\nContent-Type: application/json\r\n\r\n[true]",
      "\r\n--b--",
    );

    assert.deepEqual(decode(body, FORM), [
      { meta: { title: "t" } },
      { file: Uint8Array.from(PNG) },
      { note: "hello" },
      { other: [true] },
    ]);
  });

  test("refuses a named part whose form-data name differs from its slot's", () => {
    const body = bytes(
      '--b\r\nContent-Disposition: form-data; name="meta"\r\n\r\n{}',
      '\r\n--b\r\nContent-Disposition: form-data; name="photo"\r\n\r\nx',
      "\r\n--b--",
    );

    assert.equal(
      decodeError(body, FORM).message,
      'multipart response part 1 is named "photo", but its slot expects "file"',
    );
  });

  test("refuses a named or caller-named part with no form-data name", () => {
    const named = decodeError(bytes("--b\r\nContent-Type: application/json\r\n\r\n{}\r\n--b--"), {
      prefix: [{ naming: { kind: "named", name: "meta" }, payload: "json" }],
      rest: null,
      required: 1,
    });
    const caller = decodeError(bytes("--b\r\nContent-Disposition: attachment\r\n\r\nx\r\n--b--"), {
      prefix: [],
      rest: { naming: { kind: "caller" }, payload: "text" },
      required: 0,
    });

    assert.equal(named.message, "multipart response part 0 is malformed");
    assert.ok(named.cause instanceof DecodeError);
    assert.equal(named.cause.message, "multipart part has no Content-Disposition header field");
    assert.equal(caller.message, "multipart response part 0 is malformed");
    assert.ok(caller.cause instanceof DecodeError);
    assert.equal(caller.cause.message, "multipart part is not a form-data disposition");
  });

  test("defines a caller-named part called __proto__ as an own member", () => {
    const body = bytes('--b\r\nContent-Disposition: form-data; name="__proto__"\r\n\r\nx\r\n--b--');

    const [part] = decode(body, {
      prefix: [],
      rest: { naming: { kind: "caller" }, payload: "text" },
      required: 0,
    });

    assert.ok(typeof part === "object" && part !== null);
    assert.equal(Object.getPrototypeOf(part), Object.prototype);
    assert.deepEqual(Object.getOwnPropertyDescriptor(part, "__proto__"), {
      value: "x",
      enumerable: true,
      writable: true,
      configurable: true,
    });
  });
});

describe("positional multipart response transport wiring", () => {
  const descriptor: OperationDescriptor = {
    operationId: "readDocument",
    method: "GET",
    path: [[{ kind: "literal", text: "/document" }]],
    params: [],
    body: null,
    accept: "multipart/mixed",
    credentialHeaders: [],
    security: null,
    responses: [
      {
        match: "200",
        kind: "exact",
        status: 200,
        bodyless: false,
        media: [
          [
            "multipart/mixed",
            { decodeParts: decodePositionalMultipartResponse, plan: READ_DOCUMENT },
          ],
        ],
        hasContentTypeDiscriminant: false,
      },
    ],
    baseUrl: { kind: "literal", value: "https://example.com/api" },
    fetchDefaults: {},
  };

  test("reads the boundary from the received Content-Type", async () => {
    const response = new Response(
      bytes(
        "--oxb\r\nContent-Type: application/json\r\n\r\n1\r\n--oxb\r\n\r\n",
        PNG,
        "\r\n--oxb--",
      ),
      { status: 200, headers: { "Content-Type": 'multipart/mixed; boundary="oxb"' } },
    );

    const result = await execute(createTransport({ fetch: async () => response }), descriptor, {});

    assert.equal(result.ok, true);
    assert.deepEqual(result.data, [1, Uint8Array.from(PNG)]);
  });

  test("refuses a body under a boundary ending in a space without reading it, and cancels it", async () => {
    const cancelled: unknown[] = [];
    const endless = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(bytes("--oxb \r\n"));
      },
      cancel(reason) {
        cancelled.push(reason);
      },
    });
    const response = new Response(endless, {
      status: 200,
      headers: { "Content-Type": 'multipart/mixed; boundary="oxb "' },
    });

    // The body never ends, so a client that reads it before checking the boundary never returns.
    const result = await Promise.race([
      execute(createTransport({ fetch: async () => response }), descriptor, {}),
      delay(5_000, "still reading", { ref: false }),
    ]);

    assert.ok(typeof result !== "string" && result.outcome === "response-decode");
    assert.equal(result.message, "response body decoding failed for multipart/mixed");
    assert.ok(result.cause instanceof DecodeError);
    assert.equal(
      result.cause.message,
      "multipart response Content-Type has no valid boundary parameter",
    );
    assert.deepEqual(cancelled, [undefined]);
  });

  test("reports a body that does not match the schema as response-decode", async () => {
    const response = new Response(bytes("--oxb--"), {
      status: 200,
      headers: { "Content-Type": "multipart/mixed; boundary=oxb" },
    });

    const result = await execute(createTransport({ fetch: async () => response }), descriptor, {});

    assert.equal(result.outcome, "response-decode");
    assert.ok(result.cause instanceof DecodeError);
    assert.equal(
      result.cause.message,
      "multipart response has too few parts: 0 of the 2 its schema requires",
    );
  });
});
