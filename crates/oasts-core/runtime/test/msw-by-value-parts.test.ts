// Multipart parts whose schema admits both a value with a text form and an object or array, in the MSW runtime: a request part decoded by its Content-Type under its text or JSON media, by name, by position and streamed, and a part of a streamed response sent under the media its value takes.

import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  decodeMultipartStreamBody,
  projectRequestBody,
  type MultipartFieldDescriptor,
  type MultipartStreamPartDescriptor,
  type PositionalPartsDescriptor,
  type RequestBodyDescriptor,
  type RequestBodyMediaDescriptor,
} from "../msw-project.ts";
import {
  encodeMultipartStreamResponse,
  OastsHandlerError,
  type MultipartStreamPartDescriptor as StreamResponsePart,
} from "../msw-runtime.ts";
import {
  BY_VALUE_RECEIVE_ACCEPTED,
  BY_VALUE_RECEIVE_REFUSED,
  BY_VALUE_SEND_ACCEPTED,
  BY_VALUE_SEND_REFUSED,
  PLAIN_OR_JSON,
  type ByValueMedia,
  type ByValueReceiveAccepted,
  type ByValueSendRefusal,
} from "./vectors-by-value-parts.ts";

const ENCODER = new TextEncoder();
const DECODER = new TextDecoder();
const SOURCE = {
  logicalSourceId: "openapi.yaml",
  jsonPointer: "/paths/~1parts/post/requestBody",
} as const;
const MEDIA_SOURCE = {
  logicalSourceId: "openapi.yaml",
  jsonPointer: "/paths/~1parts/post/requestBody/content/multipart~1form-data",
} as const;

type Part = { readonly headers: readonly string[]; readonly body: string };

// A multipart body framed at boundary `b`, one encapsulation (header lines, blank line, body) per part.
function framed(parts: readonly Part[]): Uint8Array<ArrayBuffer> {
  let text = "";
  for (const part of parts) {
    const head = part.headers.length === 0 ? "\r\n" : `${part.headers.join("\r\n")}\r\n\r\n`;
    text += `--b\r\n${head}${part.body}\r\n`;
  }
  return ENCODER.encode(`${text}--b--`);
}

function formPart(name: string, body: string, contentType: string | undefined): Part {
  const headers = [`Content-Disposition: form-data; name="${name}"`];
  if (contentType !== undefined) {
    headers.push(`Content-Type: ${contentType}`);
  }
  return { headers, body };
}

function request(media: string, parts: readonly Part[]): Request {
  return new Request("https://api.test/parts", {
    method: "POST",
    headers: { "Content-Type": `${media}; boundary=b` },
    body: framed(parts),
  });
}

function bodyDescriptor(
  media: RequestBodyMediaDescriptor,
): RequestBodyDescriptor & { readonly required: true } {
  return { required: true, discriminated: false, sourcePointer: SOURCE, media: [media] };
}

function byValueField(
  media: ByValueMedia,
  scalar: ByValueReceiveAccepted["scalar"],
): MultipartFieldDescriptor {
  return {
    name: "v",
    required: true,
    sourcePointer: MEDIA_SOURCE,
    repeated: false,
    filename: false,
    payload: "text",
    ...(scalar === undefined ? {} : { scalar }),
    contentType: { kind: "by-value", ...media },
  };
}

function projectOne(
  media: ByValueMedia,
  scalar: ByValueReceiveAccepted["scalar"],
  contentType: string | undefined,
  body: string,
): Promise<unknown> {
  return projectRequestBody(
    request("multipart/form-data", [formPart("v", body, contentType)]),
    bodyDescriptor({
      media: "multipart/form-data",
      kind: "multipart",
      sourcePointer: MEDIA_SOURCE,
      fields: [byValueField(media, scalar)],
    }),
  );
}

// The refusal a buffered body raises: `multipart-decode` at the body, caused by a `TypeError` with the given message, or by the `SyntaxError` `JSON.parse` words itself when the message is `null`.
async function refused(project: () => Promise<unknown>, message: string | null): Promise<void> {
  await assert.rejects(project, (error: unknown) => {
    assert.ok(error instanceof OastsHandlerError);
    assert.equal(error.code, "multipart-decode");
    assert.deepEqual(error.applicationPath, ["body"]);
    assert.deepEqual(error.sourcePointer, MEDIA_SOURCE);
    if (message === null) {
      assert.ok(error.cause instanceof SyntaxError, String(error.cause));
    } else {
      assert.ok(error.cause instanceof TypeError, String(error.cause));
      assert.equal(error.cause.message, message);
    }
    return true;
  });
}

describe("MSW request parts against the shared by-value vectors", () => {
  for (const vector of BY_VALUE_RECEIVE_ACCEPTED) {
    test(`${String(vector.contentType)} ${JSON.stringify(vector.body)} under ${vector.media.text} decodes to ${JSON.stringify(vector.value)}`, async () => {
      assert.deepStrictEqual(
        await projectOne(vector.media, vector.scalar, vector.contentType, vector.body),
        { v: vector.value },
      );
    });
  }

  for (const vector of BY_VALUE_RECEIVE_REFUSED) {
    test(`${String(vector.contentType)} ${JSON.stringify(vector.body)} under ${vector.media.text} is refused`, async () => {
      await refused(
        () => projectOne(vector.media, vector.scalar, vector.contentType, vector.body),
        vector.refusal === "scalar"
          ? `multipart part v is not the ${String(vector.scalar)} text its schema declares`
          : vector.refusal === "json"
            ? null
            : "multipart part Content-Type matches no declared media type",
      );
    });
  }
});

const BY_VALUE_PART = {
  naming: { kind: "unnamed" },
  payload: "text",
  scalar: "number",
  contentType: { kind: "by-value", text: "text/plain", json: "application/json" },
} as const satisfies MultipartStreamPartDescriptor;

function streamOf(bytes: Uint8Array): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(bytes);
      controller.close();
    },
  });
}

describe("an MSW request part decoded by its value's media, by shape", () => {
  test("by position, each part under the media its Content-Type names", async () => {
    const parts = {
      prefix: [BY_VALUE_PART],
      required: 1,
      rest: BY_VALUE_PART,
      closed: false,
    } as const satisfies PositionalPartsDescriptor;
    const descriptor = bodyDescriptor({
      media: "multipart/mixed",
      kind: "multipart-positional",
      sourcePointer: MEDIA_SOURCE,
      parts,
    });
    assert.deepStrictEqual(
      await projectRequestBody(
        request("multipart/mixed", [
          { headers: ["Content-Type: application/json"], body: '{"a":1}' },
          { headers: ["Content-Type: text/plain"], body: "5" },
          { headers: [], body: "-1.5" },
        ]),
        descriptor,
      ),
      [{ a: 1 }, 5, -1.5],
    );
    await refused(
      () =>
        projectRequestBody(
          request("multipart/mixed", [{ headers: ["Content-Type: application/xml"], body: "5" }]),
          descriptor,
        ),
      "multipart part Content-Type matches no declared media type",
    );
  });

  test("streamed, each part under the media its Content-Type names, and one matching neither fails the stream after the parts before it", async () => {
    const items: unknown[] = [];
    let failure: unknown;
    try {
      for await (const item of decodeMultipartStreamBody(
        streamOf(
          framed([
            { headers: ["Content-Type: application/json"], body: "[1]" },
            { headers: [], body: "2" },
            { headers: ["Content-Type: image/png"], body: "3" },
          ]),
        ),
        "b",
        { part: BY_VALUE_PART, limit: 1024 },
        MEDIA_SOURCE,
      )) {
        items.push(item);
      }
    } catch (error: unknown) {
      failure = error;
    }
    assert.deepStrictEqual(items, [[1], 2]);
    assert.ok(failure instanceof OastsHandlerError);
    assert.equal(failure.code, "multipart-decode");
    assert.deepEqual(failure.applicationPath, ["body", 2]);
    assert.ok(failure.cause instanceof TypeError);
    assert.equal(
      failure.cause.message,
      "multipart part Content-Type matches no declared media type",
    );
  });
});

function responsePart(media: ByValueMedia): StreamResponsePart {
  return {
    naming: { kind: "unnamed" },
    wrapper: false,
    payload: "text",
    contentType: { kind: "by-value", ...media },
  };
}

async function sent(part: StreamResponsePart, items: Iterable<unknown>): Promise<string> {
  return DECODER.decode(
    await new Response(encodeMultipartStreamResponse(items, part, "frame")).arrayBuffer(),
  );
}

const STREAM_REFUSAL = {
  null: "multipart stream part 0 cannot be null or undefined",
  undefined: "multipart stream part 0 cannot be null or undefined",
  "non-finite": "multipart stream part 0 must be a finite number",
  bytes: "multipart stream part 0 takes no bytes, since it is sent as text or JSON by its value",
} as const satisfies Record<ByValueSendRefusal, string>;

describe("MSW multipart stream response parts against the shared by-value vectors", () => {
  for (const vector of BY_VALUE_SEND_ACCEPTED) {
    test(`${vector.name} is sent under ${vector.contentType} as ${JSON.stringify(vector.body)}`, async () => {
      assert.equal(
        await sent(responsePart(vector.media), [vector.value]),
        `--frame\r\nContent-Type: ${vector.contentType}\r\n\r\n${vector.body}\r\n--frame--`,
      );
    });
  }

  for (const vector of BY_VALUE_SEND_REFUSED) {
    test(`${vector.name} is refused`, async () => {
      await assert.rejects(
        sent(responsePart(PLAIN_OR_JSON), [vector.value]),
        new TypeError(STREAM_REFUSAL[vector.refusal]),
      );
    });
  }
});

describe("an MSW multipart stream response part sent by its value's media, by shape", () => {
  test("a named part sends each item under the media its value takes", async () => {
    const part = {
      naming: { kind: "named", name: "v" },
      wrapper: false,
      payload: "text",
      contentType: { kind: "by-value", text: "text/plain", json: "application/json" },
    } as const satisfies StreamResponsePart;
    assert.equal(
      await sent(part, [{ v: { a: 1 } }, { v: 2 }]),
      '--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: application/json\r\n\r\n{"a":1}\r\n--frame\r\nContent-Disposition: form-data; name="v"\r\nContent-Type: text/plain\r\n\r\n2\r\n--frame--',
    );
  });

  // A part wrapped for its headers is sent by its body's value, so a `contentType` in the wrapper selects nothing.
  test("a wrapped part sends its body by its value and its headers beside it", async () => {
    const part = {
      naming: { kind: "unnamed" },
      wrapper: true,
      headers: [{ name: "X-Seq", required: true }],
      payload: "text",
      contentType: { kind: "by-value", text: "text/plain", json: "application/json" },
    } as const satisfies StreamResponsePart;
    assert.equal(
      await sent(part, [
        { body: 2, contentType: "application/json", headers: { "X-Seq": 1 } },
        { body: { a: 1 }, contentType: "text/plain", headers: { "X-Seq": 2 } },
      ]),
      '--frame\r\nContent-Type: text/plain\r\nX-Seq: 1\r\n\r\n2\r\n--frame\r\nContent-Type: application/json\r\nX-Seq: 2\r\n\r\n{"a":1}\r\n--frame--',
    );
    await assert.rejects(
      sent(part, [{ headers: { "X-Seq": 1 } }]),
      new TypeError("multipart stream part 0 has no body"),
    );
    await assert.rejects(
      sent(part, [{ body: Uint8Array.of(1), headers: { "X-Seq": 1 } }]),
      new TypeError(
        "multipart stream part 0 takes no bytes, since it is sent as text or JSON by its value",
      ),
    );
  });
});
