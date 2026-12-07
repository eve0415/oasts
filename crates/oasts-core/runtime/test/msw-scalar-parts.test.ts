import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  decodeMultipartStreamBody,
  projectRequestBody,
  type MultipartFieldDescriptor,
  type MultipartStreamPartDescriptor,
  type MultipartValueDescriptor,
  type PositionalPartsDescriptor,
  type RequestBodyDescriptor,
  type RequestBodyMediaDescriptor,
} from "../msw-project.ts";
import {
  encodeMultipartStreamResponse,
  OastsHandlerError,
  type MultipartStreamPartDescriptor as StreamResponsePart,
  type ScalarPartKind,
} from "../msw-runtime.ts";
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
const SOURCE = {
  logicalSourceId: "openapi.yaml",
  jsonPointer: "/paths/~1counts/post/requestBody",
} as const;
const MEDIA_SOURCE = {
  logicalSourceId: "openapi.yaml",
  jsonPointer: "/paths/~1counts/post/requestBody/content/multipart~1form-data",
} as const;

type Part = {
  readonly headers: readonly string[];
  readonly body: string | readonly number[];
};

// A multipart body framed at boundary `b`, one encapsulation (header lines, blank line, body) per part.
function framed(parts: readonly Part[]): Uint8Array<ArrayBuffer> {
  const chunks: Uint8Array[] = [];
  for (const part of parts) {
    const head = part.headers.length === 0 ? "\r\n" : `${part.headers.join("\r\n")}\r\n\r\n`;
    chunks.push(ENCODER.encode(`--b\r\n${head}`));
    chunks.push(
      typeof part.body === "string" ? ENCODER.encode(part.body) : Uint8Array.from(part.body),
    );
    chunks.push(ENCODER.encode("\r\n"));
  }
  chunks.push(ENCODER.encode("--b--"));
  const joined = new Uint8Array(chunks.reduce((total, chunk) => total + chunk.length, 0));
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.length;
  }
  return joined;
}

function formPart(name: string, body: Part["body"], contentType?: string): Part {
  const headers = [`Content-Disposition: form-data; name="${name}"`];
  if (contentType !== undefined) {
    headers.push(`Content-Type: ${contentType}`);
  }
  return { headers, body };
}

function request(media: string, parts: readonly Part[]): Request {
  return new Request("https://api.test/counts", {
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

function formDescriptor(
  fields: readonly MultipartFieldDescriptor[],
): RequestBodyDescriptor & { readonly required: true } {
  return bodyDescriptor({
    media: "multipart/form-data",
    kind: "multipart",
    sourcePointer: MEDIA_SOURCE,
    fields,
  });
}

function positionalDescriptor(
  parts: PositionalPartsDescriptor,
  media = "multipart/mixed",
): RequestBodyDescriptor & { readonly required: true } {
  return bodyDescriptor({
    media,
    kind: "multipart-positional",
    sourcePointer: MEDIA_SOURCE,
    parts,
  });
}

function scalarField(
  name: string,
  scalar: ScalarPartKind,
  overrides: Partial<MultipartValueDescriptor> & { readonly repeated?: boolean } = {},
): MultipartFieldDescriptor {
  return {
    name,
    required: true,
    sourcePointer: MEDIA_SOURCE,
    repeated: false,
    filename: false,
    payload: "text",
    scalar,
    contentType: { kind: "none" },
    ...overrides,
  };
}

// A form-data part named `outer` whose body is a form-data body of its own, holding the one part `count`.
function nested(count: string): Part {
  return {
    headers: [
      'Content-Disposition: form-data; name="outer"',
      "Content-Type: multipart/form-data; boundary=inner",
    ],
    body: `--inner\r\nContent-Disposition: form-data; name="count"\r\n\r\n${count}\r\n--inner--`,
  };
}

// The refusal a buffered body raises: `multipart-decode` at the body, as every buffered part failure is, with the reason its cause gives.
async function refused(
  project: () => Promise<unknown>,
  message: string,
  cause?: string,
): Promise<void> {
  await assert.rejects(project, (error: unknown) => {
    assert.ok(error instanceof OastsHandlerError);
    assert.equal(error.code, "multipart-decode");
    assert.deepEqual(error.applicationPath, ["body"]);
    assert.deepEqual(error.sourcePointer, MEDIA_SOURCE);
    assert.ok(error.cause instanceof TypeError);
    assert.equal(error.cause.message, message);
    if (cause !== undefined) {
      assert.ok(error.cause.cause instanceof TypeError);
      assert.equal(error.cause.cause.message, cause);
    }
    return true;
  });
}

// The single member of a decoded body, compared with `Object.is` so `-0` is told from `0`.
function assertMember(decoded: unknown, name: string, expected: unknown): void {
  assert.ok(typeof decoded === "object" && decoded !== null && name in decoded);
  assert.deepEqual(Object.keys(decoded), [name]);
  const actual: unknown = Reflect.get(decoded, name);
  assert.ok(Object.is(actual, expected), `${String(actual)} is not ${String(expected)}`);
}

describe("MSW request parts against the shared scalar vectors", () => {
  for (const vector of SCALAR_RECEIVE_ACCEPTED) {
    test(`a ${vectorKind(vector)} part ${JSON.stringify(vector.text)} decodes to ${vectorValue(vector.value)}`, async () => {
      const decoded = await projectRequestBody(
        request("multipart/form-data", [formPart("count", vector.text)]),
        formDescriptor([scalarField("count", vector.kind, { literals: vector.literals })]),
      );
      assertMember(decoded, "count", vector.value);
    });
  }

  for (const vector of SCALAR_RECEIVE_REFUSED) {
    test(`a ${vectorKind(vector)} part ${JSON.stringify(vector.text)} is refused`, async () => {
      await refused(
        () =>
          projectRequestBody(
            request("multipart/form-data", [formPart("count", vector.text)]),
            formDescriptor([scalarField("count", vector.kind, { literals: vector.literals })]),
          ),
        `multipart part count is not the ${vector.kind} text its schema declares`,
      );
    });
  }

  for (const vector of SCALAR_RECEIVE_NEVER) {
    test(`a never part ${JSON.stringify(vector.text)} is refused`, async () => {
      await refused(
        () =>
          projectRequestBody(
            request("multipart/form-data", [formPart("count", vector.text)]),
            formDescriptor([scalarField("count", vector.kind)]),
          ),
        "multipart part count admits no value a text part decodes to",
      );
    });
  }
});

describe("MSW request parts carrying a scalar, by shape", () => {
  test("a part with no scalar kind keeps its text, and a fixed text/plain part converts", async () => {
    const decoded = await projectRequestBody(
      request("multipart/form-data", [
        formPart("label", "007"),
        formPart("ratio", "2.5", "text/plain"),
      ]),
      formDescriptor([
        {
          name: "label",
          required: true,
          sourcePointer: MEDIA_SOURCE,
          repeated: false,
          filename: false,
          payload: "text",
          contentType: { kind: "none" },
        },
        scalarField("ratio", "number", { contentType: { kind: "fixed", value: "text/plain" } }),
      ]),
    );
    assert.deepEqual(decoded, { label: "007", ratio: 2.5 });
  });

  test("every value of a repeated part converts, and one unconvertible value refuses the body", async () => {
    const fields = [scalarField("flags", "boolean", { repeated: true })];
    assert.deepEqual(
      await projectRequestBody(
        request("multipart/form-data", [formPart("flags", "true"), formPart("flags", "false")]),
        formDescriptor(fields),
      ),
      { flags: [true, false] },
    );
    await refused(
      () =>
        projectRequestBody(
          request("multipart/form-data", [formPart("flags", "true"), formPart("flags", "yes")]),
          formDescriptor(fields),
        ),
      "multipart part flags is not the boolean text its schema declares",
    );
  });

  test("a per-media part converts its text entry only, and a JSON or byte payload ignores the kind", async () => {
    const fields = [
      scalarField("count", "number", {
        payloads: ["json", "text"],
        contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
      }),
      scalarField("raw", "number", {
        payload: "binary",
        contentType: { kind: "fixed", value: "application/octet-stream" },
      }),
    ];
    const raw = formPart("raw", [0x31, 0x32], "application/octet-stream");
    assert.deepEqual(
      await projectRequestBody(
        request("multipart/form-data", [formPart("count", "7", "text/plain"), raw]),
        formDescriptor(fields),
      ),
      { count: 7, raw: Uint8Array.of(0x31, 0x32) },
    );
    assert.deepEqual(
      await projectRequestBody(
        request("multipart/form-data", [formPart("count", '"x"', "application/json"), raw]),
        formDescriptor(fields),
      ),
      { count: "x", raw: Uint8Array.of(0x31, 0x32) },
    );
    await refused(
      () =>
        projectRequestBody(
          request("multipart/form-data", [formPart("count", "x", "text/plain"), raw]),
          formDescriptor(fields),
        ),
      "multipart part count is not the number text its schema declares",
    );
  });

  test("the text is read after its UTF-8 decode, which drops a leading byte order mark", async () => {
    assert.deepEqual(
      await projectRequestBody(
        request("multipart/form-data", [formPart("count", [0xef, 0xbb, 0xbf, 0x31])]),
        formDescriptor([scalarField("count", "number")]),
      ),
      { count: 1 },
    );
  });

  test("parts decoded by position convert under their slot's kind, and a failure names the part's index", async () => {
    const parts = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "text",
          scalar: "number",
          contentType: { kind: "fixed", value: "text/plain" },
        },
      ],
      required: 1,
      rest: {
        naming: { kind: "unnamed" },
        payload: "text",
        scalar: "boolean",
        contentType: { kind: "none" },
      },
      closed: false,
    } as const satisfies PositionalPartsDescriptor;
    const decoded = await projectRequestBody(
      request("multipart/mixed", [
        { headers: ["Content-Type: text/plain"], body: "-0" },
        { headers: [], body: "true" },
        { headers: [], body: "false" },
      ]),
      positionalDescriptor(parts),
    );
    assert.ok(Array.isArray(decoded));
    assert.equal(decoded.length, 3);
    assert.ok(Object.is(decoded[0], -0));
    assert.deepEqual(decoded.slice(1), [true, false]);
    await refused(
      () =>
        projectRequestBody(
          request("multipart/mixed", [
            { headers: ["Content-Type: text/plain"], body: "3" },
            { headers: [], body: "1" },
          ]),
          positionalDescriptor(parts),
        ),
      "multipart part 1 is not the boolean text its schema declares",
    );
  });

  test("a part of array-modelled form data converts to the member its name keys", async () => {
    const parts = {
      prefix: [
        {
          naming: { kind: "named", name: "count" },
          payload: "text",
          scalar: "number|boolean",
          contentType: { kind: "none" },
        },
      ],
      required: 1,
      rest: {
        naming: { kind: "caller" },
        payload: "text",
        scalar: "number",
        contentType: { kind: "none" },
      },
      closed: false,
    } as const satisfies PositionalPartsDescriptor;
    assert.deepEqual(
      await projectRequestBody(
        request("multipart/form-data", [formPart("count", "false"), formPart("size", "1e3")]),
        positionalDescriptor(parts, "multipart/form-data"),
      ),
      [{ count: false }, { size: 1000 }],
    );
    await refused(
      () =>
        projectRequestBody(
          request("multipart/form-data", [formPart("count", "1"), formPart("size", "true")]),
          positionalDescriptor(parts, "multipart/form-data"),
        ),
      "multipart part 1 is not the number text its schema declares",
    );
  });

  test("the parts of a nested part convert, and a failure among them refuses the outer part", async () => {
    const fields = [
      {
        name: "outer",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        repeated: false,
        filename: false,
        payload: "multipart",
        contentType: { kind: "fixed", value: "multipart/form-data" },
        nested: [scalarField("count", "number")],
      },
    ] as const satisfies MultipartFieldDescriptor[];
    assert.deepEqual(
      await projectRequestBody(
        request("multipart/form-data", [nested("5")]),
        formDescriptor(fields),
      ),
      { outer: { count: 5 } },
    );
    await refused(
      () =>
        projectRequestBody(
          request("multipart/form-data", [nested("five")]),
          formDescriptor(fields),
        ),
      "multipart part outer is not the nested multipart body its Encoding Object declares",
      "multipart part count is not the number text its schema declares",
    );
  });
});

function streamOf(bytes: Uint8Array): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(bytes);
      controller.close();
    },
  });
}

describe("a streamed MSW request body of scalar parts", () => {
  const part = {
    naming: { kind: "unnamed" },
    payload: "text",
    scalar: "number|boolean",
    contentType: { kind: "none" },
    headers: [{ name: "X-Seq", required: false }],
  } as const satisfies MultipartStreamPartDescriptor;

  test("each part body converts, its headers stay the strings received, and an unconvertible part fails the stream after the parts before it", async () => {
    const items: unknown[] = [];
    let failure: unknown;
    try {
      for await (const item of decodeMultipartStreamBody(
        streamOf(
          framed([
            { headers: ["X-Seq: 1"], body: "1.5" },
            { headers: [], body: "true" },
            { headers: ["X-Seq: 3"], body: "null" },
          ]),
        ),
        "b",
        { part, limit: 1024 },
        MEDIA_SOURCE,
      )) {
        items.push(item);
      }
    } catch (error: unknown) {
      failure = error;
    }
    assert.deepEqual(items, [
      { body: 1.5, headers: { "X-Seq": "1" } },
      { body: true, headers: {} },
    ]);
    assert.ok(failure instanceof OastsHandlerError);
    assert.equal(failure.code, "multipart-decode");
    assert.deepEqual(failure.applicationPath, ["body", 2]);
    assert.deepEqual(failure.sourcePointer, MEDIA_SOURCE);
    assert.ok(failure.cause instanceof TypeError);
    assert.equal(
      failure.cause.message,
      "multipart part 2 is not the number|boolean text its schema declares",
    );
  });
});

// A text part never decodes to `null`: a part whose schema admits only null or nothing carries the kind `never`, which refuses every text, while a JSON media beside it still parses `null`.
describe("an MSW request part whose schema admits no value a text part decodes to", () => {
  test("under a list mixing JSON and text, parses JSON null and refuses the text", async () => {
    const field = scalarField("gone", "never", {
      payload: "json",
      payloads: ["json", "text"],
      contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
    });
    const decoded = await projectRequestBody(
      request("multipart/form-data", [formPart("gone", "null", "application/json")]),
      formDescriptor([field]),
    );
    assertMember(decoded, "gone", null);
    await refused(
      () =>
        projectRequestBody(
          request("multipart/form-data", [formPart("gone", "null", "text/plain")]),
          formDescriptor([field]),
        ),
      "multipart part gone admits no value a text part decodes to",
    );
  });

  test("streamed, fails the stream at its first part with the part's path", async () => {
    const items: unknown[] = [];
    let failure: unknown;
    try {
      for await (const item of decodeMultipartStreamBody(
        streamOf(
          framed([
            { headers: [], body: "null" },
            { headers: [], body: "null" },
          ]),
        ),
        "b",
        {
          part: {
            naming: { kind: "unnamed" },
            payload: "text",
            scalar: "never",
            contentType: { kind: "none" },
            headers: [],
          },
          limit: 1024,
        },
        MEDIA_SOURCE,
      )) {
        items.push(item);
      }
    } catch (error: unknown) {
      failure = error;
    }
    assert.deepEqual(items, []);
    assert.ok(failure instanceof OastsHandlerError);
    assert.equal(failure.code, "multipart-decode");
    assert.deepEqual(failure.applicationPath, ["body", 0]);
    assert.deepEqual(failure.sourcePointer, MEDIA_SOURCE);
    assert.ok(failure.cause instanceof TypeError);
    assert.equal(failure.cause.message, "multipart part 0 admits no value a text part decodes to");
  });
});

const DECODER = new TextDecoder();

const TEXT_RESPONSE_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
} as const satisfies StreamResponsePart;

async function sent(part: StreamResponsePart, items: Iterable<unknown>): Promise<string> {
  return DECODER.decode(
    await new Response(encodeMultipartStreamResponse(items, part, "frame")).arrayBuffer(),
  );
}

describe("MSW multipart stream response parts against the shared scalar vectors", () => {
  for (const vector of SCALAR_SEND_ACCEPTED) {
    test(`a text part body ${typeof vector.value} ${String(vector.value)} is sent as ${JSON.stringify(vector.text)}`, async () => {
      assert.equal(
        await sent(TEXT_RESPONSE_PART, [vector.value]),
        `--frame\r\nContent-Type: text/plain\r\n\r\n${vector.text}\r\n--frame--`,
      );
    });
  }

  for (const vector of SCALAR_SEND_REFUSED) {
    test(`a text part body ${String(vector.value)} is refused`, async () => {
      await assert.rejects(
        sent(TEXT_RESPONSE_PART, [vector.value]),
        new TypeError(
          vector.value === null
            ? "multipart stream part 0 cannot be null or undefined"
            : "multipart stream part 0 must be a finite number",
        ),
      );
    });
  }
});

describe("MSW multipart stream response parts carrying a scalar, by shape", () => {
  test("a text part refuses a Blob, an object and a symbol", async () => {
    for (const body of [new Blob(["1"]), { value: 1 }, Symbol("1")]) {
      await assert.rejects(
        sent(TEXT_RESPONSE_PART, [body]),
        new TypeError("multipart stream part 0 must be a string, number, boolean or bigint"),
      );
    }
  });

  test("a named part sends its scalar under its name", async () => {
    const part = {
      naming: { kind: "named", name: "ready" },
      wrapper: false,
      payload: "text",
      contentType: { kind: "none" },
    } as const satisfies StreamResponsePart;
    assert.equal(
      await sent(part, [{ ready: true }, { ready: false }]),
      '--frame\r\nContent-Disposition: form-data; name="ready"\r\n\r\ntrue\r\n--frame\r\nContent-Disposition: form-data; name="ready"\r\n\r\nfalse\r\n--frame--',
    );
  });

  test("a wrapped part sends its body and its headers as their string forms", async () => {
    const part = {
      naming: { kind: "unnamed" },
      wrapper: true,
      headers: [{ name: "X-Seq", required: true }],
      payload: "text",
      contentType: { kind: "none" },
    } as const satisfies StreamResponsePart;
    assert.equal(
      await sent(part, [{ body: -0, headers: { "X-Seq": 1 } }]),
      "--frame\r\nX-Seq: 1\r\n\r\n0\r\n--frame--",
    );
    await assert.rejects(
      sent(part, [{ body: Number.POSITIVE_INFINITY, headers: { "X-Seq": 1 } }]),
      new TypeError("multipart stream part 0 must be a finite number"),
    );
  });

  test("a per-media part refuses a non-finite number under its text media only", async () => {
    const part = {
      naming: { kind: "unnamed" },
      wrapper: true,
      payload: "json",
      payloads: ["json", "text"],
      contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
    } as const satisfies StreamResponsePart;
    assert.equal(
      await sent(part, [
        { body: 7, contentType: "text/plain" },
        { body: Number.NaN, contentType: "application/json" },
      ]),
      "--frame\r\nContent-Type: text/plain\r\n\r\n7\r\n--frame\r\nContent-Type: application/json\r\n\r\nnull\r\n--frame--",
    );
    await assert.rejects(
      sent(part, [{ body: Number.NaN, contentType: "text/plain" }]),
      new TypeError("multipart stream part 0 must be a finite number"),
    );
  });

  test("a refused part errors the body after the parts before it and closes the source once", async () => {
    const returned: unknown[] = [];
    const values = [1, false, Number.NEGATIVE_INFINITY];
    let next = 0;
    const source: Iterable<unknown> = {
      [Symbol.iterator]: () => ({
        next: () => {
          const value = values[next];
          next += 1;
          return { done: false, value };
        },
        return: (reason?: unknown) => {
          returned.push(reason);
          return { done: true, value: undefined };
        },
      }),
    };
    const reader = encodeMultipartStreamResponse(source, TEXT_RESPONSE_PART, "frame").getReader();
    assert.equal(
      DECODER.decode((await reader.read()).value),
      "--frame\r\nContent-Type: text/plain\r\n\r\n1\r\n--frame",
    );
    assert.equal(
      DECODER.decode((await reader.read()).value),
      "\r\nContent-Type: text/plain\r\n\r\nfalse\r\n--frame",
    );
    await assert.rejects(
      reader.read(),
      new TypeError("multipart stream part 2 must be a finite number"),
    );
    assert.deepEqual(returned, [new TypeError("multipart stream part 2 must be a finite number")]);
  });
});
