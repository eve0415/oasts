import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  projectParameter,
  projectRequestBody,
  validMultipartBoundary,
  type MultipartFieldDescriptor,
  type RequestBodyDescriptor,
  type UrlencodedFieldDescriptor,
} from "../msw-project.ts";
import { OastsHandlerError } from "../msw-runtime.ts";
import { encodeMultipart } from "../serialize.ts";
import {
  binaryBody,
  discriminatedBody,
  jsonBody,
  multipartBody,
  textBody,
  urlencodedBody,
} from "../transport.ts";
import { MULTIPART_BOUNDARY_VECTORS } from "./vectors-multipart-boundary.ts";
import {
  PART_MATRIX_CELLS,
  PART_MATRIX_POLICIES,
  partMatrixBody,
  partMatrixCellName,
} from "./vectors-part-media-matrix.ts";

const BODY_SOURCE = {
  logicalSourceId: "$single",
  jsonPointer: "/paths/~1items/post/requestBody",
} as const;
const MEDIA_SOURCE = {
  logicalSourceId: "$single",
  jsonPointer: "/paths/~1items/post/requestBody/content/application~1json",
} as const;
const STRING_SHAPE = { kind: "string" } as const;
const STRING_ARRAY_SHAPE = { kind: "array", items: STRING_SHAPE } as const;
const OBJECT_SHAPE = {
  kind: "object",
  properties: { first: { required: true, shape: STRING_SHAPE } },
  additional: false,
} as const;

const JSON_DESCRIPTOR = {
  required: true,
  discriminated: false,
  sourcePointer: BODY_SOURCE,
  media: [{ media: "application/json", kind: "json", sourcePointer: MEDIA_SOURCE }],
} satisfies RequestBodyDescriptor & { readonly required: true };

const TEXT_DESCRIPTOR = {
  required: true,
  discriminated: false,
  sourcePointer: BODY_SOURCE,
  media: [{ media: "text/plain", kind: "text", sourcePointer: MEDIA_SOURCE }],
} satisfies RequestBodyDescriptor & { readonly required: true };

const BINARY_DESCRIPTOR = {
  required: true,
  discriminated: false,
  sourcePointer: BODY_SOURCE,
  media: [{ media: "application/octet-stream", kind: "binary", sourcePointer: MEDIA_SOURCE }],
} satisfies RequestBodyDescriptor & { readonly required: true };

const URLENCODED_DESCRIPTOR = {
  required: true,
  discriminated: false,
  sourcePointer: BODY_SOURCE,
  media: [
    {
      media: "application/x-www-form-urlencoded",
      kind: "urlencoded",
      sourcePointer: MEDIA_SOURCE,
      fields: [
        {
          name: "name",
          required: true,
          sourcePointer: MEDIA_SOURCE,
          decoder: "style",
          helper: "query-form-explode",
          shape: STRING_SHAPE,
        },
        {
          name: "tags",
          required: false,
          sourcePointer: MEDIA_SOURCE,
          decoder: "style",
          helper: "query-form-explode",
          shape: STRING_ARRAY_SHAPE,
        },
      ],
    },
  ],
} satisfies RequestBodyDescriptor & { readonly required: true };

const MULTIPART_DESCRIPTOR = {
  required: true,
  discriminated: false,
  sourcePointer: BODY_SOURCE,
  media: [
    {
      media: "multipart/form-data",
      kind: "multipart",
      sourcePointer: MEDIA_SOURCE,
      fields: [
        {
          name: "meta",
          required: true,
          sourcePointer: MEDIA_SOURCE,
          repeated: false,
          payload: "json",
          contentType: { kind: "fixed", value: "application/json" },
          filename: false,
        },
        {
          name: "file",
          required: true,
          sourcePointer: MEDIA_SOURCE,
          repeated: false,
          payload: "binary",
          contentType: { kind: "fixed", value: "application/octet-stream" },
          filename: true,
        },
      ],
    },
  ],
} satisfies RequestBodyDescriptor & { readonly required: true };

async function encodedRequest(
  encode: (
    input: unknown,
  ) => Promise<{ readonly body: BodyInit | null; readonly contentType: string | null }>,
  input: unknown,
): Promise<Request> {
  const encoded = await encode(input);
  if (encoded.body === null || encoded.contentType === null) {
    throw new TypeError("body encoder returned an empty body");
  }
  return new Request("https://api.test/items", {
    method: "POST",
    headers: { "Content-Type": encoded.contentType },
    body: encoded.body,
  });
}

function streamRequest(contentType: string, body: ReadableStream<Uint8Array>): Request {
  // Fetch requires `duplex` with a stream body; the DOM lib's RequestInit does not declare it, so
  // it travels on a wider object rather than through a fresh literal's excess-property check.
  const init = {
    method: "POST",
    headers: { "Content-Type": contentType },
    body,
    duplex: "half",
  } as const;
  return new Request("https://api.test/items", init);
}

function chunkStream(chunks: readonly Uint8Array[]): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(chunk);
      }
      controller.close();
    },
  });
}

function bodyRequest(contentType: string | null, body: BodyInit): Request {
  const headers = new Headers();
  if (contentType !== null) {
    headers.set("Content-Type", contentType);
  }
  return new Request("https://api.test/items", { method: "POST", headers, body });
}

function byteBody(bytes: Uint8Array): ArrayBuffer {
  return Uint8Array.from(bytes).buffer;
}

function multipartDescriptor(
  fields: readonly MultipartFieldDescriptor[],
): RequestBodyDescriptor & { readonly required: true } {
  return {
    required: true,
    discriminated: false,
    sourcePointer: BODY_SOURCE,
    media: [
      {
        media: "multipart/form-data",
        kind: "multipart",
        sourcePointer: MEDIA_SOURCE,
        fields,
      },
    ],
  };
}

function urlencodedDescriptor(
  fields: readonly UrlencodedFieldDescriptor[],
): RequestBodyDescriptor & { readonly required: true } {
  return {
    required: true,
    discriminated: false,
    sourcePointer: BODY_SOURCE,
    media: [
      {
        media: "application/x-www-form-urlencoded",
        kind: "urlencoded",
        sourcePointer: MEDIA_SOURCE,
        fields,
      },
    ],
  };
}

// A field whose part carries a single value; a nested part is built in full where a test needs one.
type MultipartValueField = Exclude<MultipartFieldDescriptor, { readonly payload: "multipart" }>;

function multipartField(overrides: Partial<MultipartValueField> = {}): MultipartValueField {
  return {
    name: "value",
    required: true,
    sourcePointer: MEDIA_SOURCE,
    repeated: false,
    payload: "text",
    contentType: { kind: "none" },
    filename: false,
    ...overrides,
  };
}

async function multipartRequest(
  fields: readonly MultipartFieldDescriptor[],
  parts: Parameters<typeof encodeMultipart>[0],
): Promise<{
  readonly request: Request;
  readonly descriptor: RequestBodyDescriptor & { readonly required: true };
}> {
  const encoded = await encodeMultipart(parts);
  return {
    request: bodyRequest(encoded.contentTypeHeader, byteBody(encoded.body)),
    descriptor: multipartDescriptor(fields),
  };
}

describe("MSW request body projection round trips", () => {
  test("JSON uses the real JSON body encoder", async () => {
    const value = { name: "Ada", active: true };
    const request = await encodedRequest(jsonBody("application/json"), value);
    assert.deepEqual(await projectRequestBody<typeof value>(request, JSON_DESCRIPTOR), value);
  });

  test("text uses the real text body encoder", async () => {
    const value = "hello, 世界";
    const request = await encodedRequest(textBody("text/plain"), value);
    assert.equal(await projectRequestBody<string>(request, TEXT_DESCRIPTOR), value);
  });

  test("binary uses the real binary body encoder", async () => {
    const value = Uint8Array.of(0, 127, 255);
    const request = await encodedRequest(binaryBody("application/octet-stream"), value);
    assert.deepEqual(await projectRequestBody<Uint8Array>(request, BINARY_DESCRIPTOR), value);
  });

  test("form-urlencoded correlates repeated fields and percent-decodes values", async () => {
    const value = { name: "Ada & Bob", tags: ["red blue", "green"] };
    const request = await encodedRequest(
      urlencodedBody("application/x-www-form-urlencoded", [
        { name: "name", required: true, style: "form", explode: true, allowReserved: false },
        { name: "tags", required: false, style: "form", explode: true, allowReserved: false },
      ]),
      value,
    );
    assert.deepEqual(await projectRequestBody<typeof value>(request, URLENCODED_DESCRIPTOR), value);
  });

  test("form-urlencoded inverts JSON, text and every admitted style", async () => {
    const value = {
      json: { active: true },
      text: ["red", "blue"],
      spaced: ["a", "b"],
      piped: ["c", "d"],
      deep: { first: "Ada" },
      exploded: { first: "Grace" },
    };
    const request = await encodedRequest(
      urlencodedBody("application/x-www-form-urlencoded", [
        { name: "json", required: true, payloads: ["json"] },
        { name: "text", required: true, payloads: ["text"] },
        { name: "spaced", required: true, style: "spaceDelimited", explode: false },
        { name: "piped", required: true, style: "pipeDelimited", explode: false },
        { name: "deep", required: true, style: "deepObject", explode: true },
        { name: "exploded", required: true, style: "form", explode: true },
      ]),
      value,
    );
    const descriptor = urlencodedDescriptor([
      { name: "json", required: true, sourcePointer: MEDIA_SOURCE, decoder: "json" },
      {
        name: "text",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "text",
        shape: STRING_ARRAY_SHAPE,
      },
      {
        name: "spaced",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "style",
        helper: "query-space-delimited",
        shape: STRING_ARRAY_SHAPE,
      },
      {
        name: "piped",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "style",
        helper: "query-pipe-delimited",
        shape: STRING_ARRAY_SHAPE,
      },
      {
        name: "deep",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "style",
        helper: "query-deep-object-extended",
        shape: OBJECT_SHAPE,
      },
      {
        name: "exploded",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "style",
        helper: "query-form-explode",
        shape: OBJECT_SHAPE,
      },
    ]);
    assert.deepEqual(await projectRequestBody<typeof value>(request, descriptor), value);
  });

  test("multipart validates and decodes JSON and binary parts", async () => {
    const value = { meta: { name: "Ada" }, file: Uint8Array.of(0, 10, 255) };
    const request = await encodedRequest(
      multipartBody([
        {
          name: "meta",
          required: true,
          repeated: false,
          wrapper: false,
          payload: "json",
          contentType: { kind: "fixed", value: "application/json" },
          filename: false,
        },
        {
          name: "file",
          required: true,
          repeated: false,
          wrapper: false,
          payload: "binary",
          contentType: { kind: "fixed", value: "application/octet-stream" },
          filename: true,
        },
      ]),
      value,
    );
    assert.deepEqual(await projectRequestBody<typeof value>(request, MULTIPART_DESCRIPTOR), value);
  });

  test("a multipart key declaring a boundary accepts the boundary the client encoder sends", async () => {
    // The client always sends its own boundary, so a `boundary` on the declared key must not take part in matching.
    const fields = [
      {
        name: "meta",
        required: true,
        repeated: false,
        wrapper: false,
        payload: "json",
        contentType: { kind: "fixed", value: "application/json" },
        filename: false,
      },
      {
        name: "file",
        required: true,
        repeated: false,
        wrapper: false,
        payload: "binary",
        contentType: { kind: "fixed", value: "application/octet-stream" },
        filename: true,
      },
    ] as const;
    const value = { meta: { name: "Ada" }, file: Uint8Array.of(0, 10, 255) };
    const declared = "multipart/form-data;boundary=abc";
    const media = { ...MULTIPART_DESCRIPTOR.media[0], media: declared };

    const single = await encodedRequest(multipartBody(fields, declared), value);
    assert.match(single.headers.get("content-type") ?? "", /^multipart\/form-data; boundary=oxb-/u);
    assert.deepEqual(
      await projectRequestBody<typeof value>(single, { ...MULTIPART_DESCRIPTOR, media: [media] }),
      value,
    );

    const discriminated = await encodedRequest(
      discriminatedBody([
        ["application/json", jsonBody("application/json")],
        [declared, multipartBody(fields)],
      ]),
      { contentType: declared, body: value },
    );
    assert.deepEqual(
      await projectRequestBody<{ contentType: string; body: typeof value }>(discriminated, {
        ...MULTIPART_DESCRIPTOR,
        discriminated: true,
        media: [{ media: "application/json", kind: "json", sourcePointer: MEDIA_SOURCE }, media],
      }),
      { contentType: declared, body: value },
    );
  });

  test("a single multipart key with a parameter matches the request its encoder sends", async () => {
    const fields = [
      {
        name: "note",
        required: true,
        repeated: false,
        wrapper: false,
        payload: "text",
        contentType: { kind: "fixed", value: "text/plain" },
        filename: false,
      },
    ] as const;
    const declared = "multipart/form-data;charset=utf-8";
    const request = await encodedRequest(multipartBody(fields, declared), { note: "hi" });
    assert.match(
      request.headers.get("content-type") ?? "",
      /^multipart\/form-data; charset=utf-8; boundary=oxb-[0-9a-f]{24}$/u,
    );
    const note = multipartField({
      name: "note",
      contentType: { kind: "fixed", value: "text/plain" },
    });
    const descriptor = {
      required: true,
      discriminated: false,
      sourcePointer: BODY_SOURCE,
      media: [{ media: declared, kind: "multipart", sourcePointer: MEDIA_SOURCE, fields: [note] }],
    } satisfies RequestBodyDescriptor & { readonly required: true };
    assert.deepEqual(await projectRequestBody<{ note: string }>(request, descriptor), {
      note: "hi",
    });
  });

  test("the sent media chooses a discriminated exact or range arm", async () => {
    const descriptor = {
      required: true,
      discriminated: true,
      sourcePointer: BODY_SOURCE,
      media: [
        { media: "*/*", kind: "binary", sourcePointer: MEDIA_SOURCE },
        { media: "application/*", kind: "text", sourcePointer: MEDIA_SOURCE },
        { media: "application/json;charset=utf-8", kind: "json", sourcePointer: MEDIA_SOURCE },
      ],
    } satisfies RequestBodyDescriptor & { readonly required: true };
    const value = { selected: true };
    const request = await encodedRequest(jsonBody("Application/JSON; Charset=UTF-8"), value);
    assert.deepEqual(
      await projectRequestBody<{ contentType: string; body: typeof value }>(request, descriptor),
      { contentType: "application/json;charset=utf-8", body: value },
    );

    const ranged = await encodedRequest(textBody("application/custom; version=2"), "range");
    assert.deepEqual(
      await projectRequestBody<{ contentType: string; body: string }>(ranged, descriptor),
      { contentType: "application/custom;version=2", body: "range" },
    );
  });

  test("media matching canonicalizes quoted parameters", async () => {
    const descriptor = {
      required: true,
      discriminated: true,
      sourcePointer: BODY_SOURCE,
      media: [
        { media: "application/*", kind: "text", sourcePointer: MEDIA_SOURCE },
        {
          media: 'application/json;charset=utf-8;profile="a;b\\\"c"',
          kind: "json",
          sourcePointer: MEDIA_SOURCE,
        },
      ],
    } satisfies RequestBodyDescriptor & { readonly required: true };
    const request = bodyRequest(
      'Application/JSON; profile="a;b\\\"c"; Charset="UTF-8"',
      '{"ok":true}',
    );
    assert.deepEqual(
      await projectRequestBody<{ contentType: string; body: { readonly ok: boolean } }>(
        request,
        descriptor,
      ),
      {
        contentType: 'application/json;charset=utf-8;profile="a;b\\\"c"',
        body: { ok: true },
      },
    );

    const ranged = bodyRequest("application/custom", "text");
    assert.deepEqual(
      await projectRequestBody<{ contentType: string; body: string }>(ranged, descriptor),
      { contentType: "application/custom", body: "text" },
    );
  });

  test("multipart selected media and repeated parts follow their field plan", async () => {
    const field = multipartField({
      name: "values",
      repeated: true,
      payload: "binary",
      payloads: ["binary", "text", "json"],
      contentType: {
        kind: "selected",
        admitted: ["*/*", "application/*", "application/json"],
      },
    });
    const encoded = await multipartRequest(
      [field],
      [
        { name: "values", contentType: "application/json", payload: new TextEncoder().encode("1") },
        {
          name: "values",
          contentType: "application/custom",
          payload: new TextEncoder().encode("two"),
        },
      ],
    );
    assert.deepEqual(await projectRequestBody(encoded.request, encoded.descriptor), {
      values: [1, "two"],
    });
  });

  test("an absent optional body projects to undefined without requiring Content-Type", async () => {
    const descriptor = {
      ...JSON_DESCRIPTOR,
      required: false,
    } satisfies RequestBodyDescriptor & { readonly required: false };
    assert.equal(
      await projectRequestBody<unknown>(new Request("https://api.test/items"), descriptor),
      undefined,
    );
  });

  // msw 3 hands a POST sent without a body to the resolver as a present, zero-byte stream with no
  // Content-Type, where msw 2 handed it `null`.
  test("a zero-byte body without a Content-Type is absent, and stays readable", async () => {
    const required = bodyRequest(null, new Uint8Array());
    await expectBlocked("body-missing", () => projectRequestBody(required, JSON_DESCRIPTOR), null);
    assert.equal(required.bodyUsed, false);

    const optional = bodyRequest(null, new Uint8Array());
    assert.equal(
      await projectRequestBody<unknown>(optional, { ...JSON_DESCRIPTOR, required: false }),
      undefined,
    );
    assert.equal(optional.bodyUsed, false);
  });

  // msw 3 also keeps a Content-Type the bodiless request named, so a request with no body and one
  // with an empty body arrive identical.
  test("a zero-byte JSON or multipart body is absent even with its media type", async () => {
    const optionalJson = bodyRequest("application/json", "");
    assert.equal(
      await projectRequestBody<unknown>(optionalJson, { ...JSON_DESCRIPTOR, required: false }),
      undefined,
    );
    assert.equal(optionalJson.bodyUsed, false);
    await expectBlocked(
      "body-missing",
      () => projectRequestBody(bodyRequest("application/json", ""), JSON_DESCRIPTOR),
      null,
    );
    await expectBlocked(
      "body-missing",
      () =>
        projectRequestBody(
          bodyRequest("multipart/form-data;boundary=b", ""),
          multipartDescriptor([]),
        ),
      null,
    );
  });

  // msw 3 delivers a bodiless `fetch` naming a Content-Type this way, which msw 2 handed a `null` body without reading its Content-Type.
  test("a zero-byte body naming an undeclared media type is absent", async () => {
    const optional = bodyRequest("application/json", "");
    assert.equal(
      await projectRequestBody<unknown>(optional, { ...TEXT_DESCRIPTOR, required: false }),
      undefined,
    );
    assert.equal(optional.bodyUsed, false);
    await expectBlocked(
      "body-missing",
      () => projectRequestBody(bodyRequest("application/json", ""), TEXT_DESCRIPTOR),
      null,
    );
    // One byte under the same header is still a mismatch.
    await expectBlocked(
      "content-type-mismatch",
      () => projectRequestBody(bodyRequest("application/json", "x"), TEXT_DESCRIPTOR),
      null,
    );
  });

  test("a zero-byte text or binary body is the empty value of its media", async () => {
    assert.equal(await projectRequestBody(bodyRequest("text/plain", ""), TEXT_DESCRIPTOR), "");
    assert.deepEqual(
      await projectRequestBody(
        bodyRequest("application/octet-stream", new Uint8Array()),
        BINARY_DESCRIPTOR,
      ),
      new Uint8Array(),
    );
  });

  test("emptiness is decided by the first non-empty chunk, and the whole body still decodes", async () => {
    const encoder = new TextEncoder();
    assert.deepEqual(
      await projectRequestBody(
        streamRequest(
          "application/json",
          chunkStream([new Uint8Array(), encoder.encode("[1,"), encoder.encode("2]")]),
        ),
        JSON_DESCRIPTOR,
      ),
      [1, 2],
    );
    await expectBlocked(
      "body-missing",
      () =>
        projectRequestBody(
          streamRequest("application/json", chunkStream([new Uint8Array(), new Uint8Array()])),
          JSON_DESCRIPTOR,
        ),
      null,
    );
  });

  test("a body stream that errors is a body-decode error", async () => {
    const failing = streamRequest(
      "application/json",
      new ReadableStream<Uint8Array>({
        pull(controller) {
          controller.error(new TypeError("connection reset"));
        },
      }),
    );
    await expectBlocked("body-decode", () => projectRequestBody(failing, JSON_DESCRIPTOR), [
      "body",
    ]);
  });

  test("a consumed zero-byte body without a Content-Type is a content-type mismatch", async () => {
    const consumed = bodyRequest(null, new Uint8Array());
    await consumed.arrayBuffer();
    await expectBlocked("content-type-mismatch", () =>
      projectRequestBody(consumed, JSON_DESCRIPTOR),
    );
  });
});

async function expectBlocked(
  code: OastsHandlerError["code"],
  project: () => unknown,
  applicationPath?: OastsHandlerError["applicationPath"],
): Promise<void> {
  let resolverCalled = false;
  await assert.rejects(
    async () => {
      await project();
      resolverCalled = true;
    },
    (error: unknown) => {
      assert.ok(error instanceof OastsHandlerError);
      assert.equal(error.code, code);
      if (applicationPath !== undefined) {
        assert.deepEqual(error.applicationPath, applicationPath);
      }
      return true;
    },
  );
  assert.equal(resolverCalled, false);
}

describe("MSW malformed request bodies", () => {
  test("every handler error code blocks the resolver", async () => {
    await expectBlocked("parameter-decode", () =>
      projectParameter(
        {
          request: new Request("https://api.test/items/not-an-integer"),
          pathParameters: { id: "not-an-integer" },
        },
        {
          location: "path",
          name: "id",
          helper: "path-simple",
          required: true,
          shape: { kind: "integer" },
          sourcePointer: BODY_SOURCE,
          applicationPath: ["id"],
          queryParameterNames: [],
        },
      ),
    );

    await expectBlocked(
      "content-type-mismatch",
      () => projectRequestBody(bodyRequest("image/png", Uint8Array.of(1)), JSON_DESCRIPTOR),
      null,
    );

    await expectBlocked(
      "body-decode",
      () => projectRequestBody(bodyRequest("application/json", "{"), JSON_DESCRIPTOR),
      ["body"],
    );

    await expectBlocked(
      "multipart-decode",
      () =>
        projectRequestBody(
          bodyRequest("multipart/form-data; boundary=broken", "not multipart"),
          MULTIPART_DESCRIPTOR,
        ),
      ["body"],
    );

    await expectBlocked(
      "body-missing",
      () => projectRequestBody(new Request("https://api.test/items"), JSON_DESCRIPTOR),
      null,
    );
  });

  test("bytes that are not UTF-8 decode as U+FFFD, as Fetch's text() and json() decode them", async () => {
    assert.equal(
      await projectRequestBody(
        bodyRequest("text/plain", byteBody(Uint8Array.of(0x61, 0xff, 0x62))),
        TEXT_DESCRIPTOR,
      ),
      "a\ufffdb",
    );
    // `{"a":"<C3>"}`: a lead byte with no continuation byte after it.
    assert.deepEqual(
      await projectRequestBody(
        bodyRequest(
          "application/json",
          byteBody(Uint8Array.of(0x7b, 0x22, 0x61, 0x22, 0x3a, 0x22, 0xc3, 0x22, 0x7d)),
        ),
        JSON_DESCRIPTOR,
      ),
      { a: "\ufffd" },
    );
  });

  test("a buffered multipart part decodes bytes that are not UTF-8 as U+FFFD, in its headers and its text", async () => {
    const encoder = new TextEncoder();
    const body = Uint8Array.from([
      ...encoder.encode(
        '--b\r\nContent-Disposition: form-data; name="meta"\r\nContent-Type: application/json\r\n\r\n{"n":"',
      ),
      0xff,
      ...encoder.encode('"}\r\n--b\r\nContent-Disposition: form-data; name="file"; filename="'),
      0xfe,
      ...encoder.encode('.bin"\r\nContent-Type: application/octet-stream\r\n\r\n'),
      0x01,
      ...encoder.encode("\r\n--b--"),
    ]);
    assert.deepEqual(
      await projectRequestBody(
        bodyRequest("multipart/form-data; boundary=b", byteBody(body)),
        MULTIPART_DESCRIPTOR,
      ),
      { meta: { n: "\ufffd" }, file: Uint8Array.of(0x01) },
    );
  });

  test("a consumed binary body is a body-decode error", async () => {
    const consumed = new Request("https://api.test/items", {
      method: "POST",
      headers: { "Content-Type": "application/octet-stream" },
      body: Uint8Array.of(1),
    });
    await consumed.arrayBuffer();
    await expectBlocked("body-decode", () => projectRequestBody(consumed, BINARY_DESCRIPTOR));
  });

  test("a body locked by another reader is a body-decode error", async () => {
    const locked = bodyRequest("text/plain", "x");
    const stream = locked.body;
    assert.ok(stream !== null);
    stream.getReader();
    assert.equal(locked.bodyUsed, false);
    await expectBlocked("body-decode", () => projectRequestBody(locked, TEXT_DESCRIPTOR), ["body"]);
  });

  test("missing, non-concrete and unmatched media are content-type mismatches", async () => {
    await expectBlocked("content-type-mismatch", () =>
      projectRequestBody(bodyRequest(null, byteBody(Uint8Array.of(1))), JSON_DESCRIPTOR),
    );
    for (const contentType of ["application", "application/", "application/*", "text/plain"]) {
      await expectBlocked("content-type-mismatch", () =>
        projectRequestBody(bodyRequest(contentType, "{}"), JSON_DESCRIPTOR),
      );
    }
    // A declared parameter received with another value, a value in another case, or not at all, still matches nothing.
    for (const contentType of [
      "application/json;profile=actual",
      "application/json;profile=Declared",
      "application/json;charset=utf-8",
    ]) {
      await expectBlocked("content-type-mismatch", () =>
        projectRequestBody(bodyRequest(contentType, "{}"), {
          ...JSON_DESCRIPTOR,
          media: [
            {
              ...JSON_DESCRIPTOR.media[0],
              media: "application/json;profile=declared",
            },
          ],
        }),
      );
    }
  });

  // RFC 9110 §12.5.1, as the client ranks a response Content-Type: a declared key applies when every parameter it declares is received with the same value, and the key declaring more of them wins.
  test("a received Content-Type matches a declared key whose parameters it carries, whatever else it carries", async () => {
    for (const contentType of [
      "application/json; charset=utf-8",
      "application/json; profile=x; charset=utf-8",
    ]) {
      assert.deepEqual(
        await projectRequestBody(bodyRequest(contentType, '{"a":1}'), JSON_DESCRIPTOR),
        { a: 1 },
        contentType,
      );
    }
    const profiled = {
      ...JSON_DESCRIPTOR,
      media: [
        { media: "application/json;profile=declared", kind: "json", sourcePointer: MEDIA_SOURCE },
      ],
    } satisfies RequestBodyDescriptor & { readonly required: true };
    // Parameter names compare in any case and a charset value is case-insensitive, as the parser lowercases both.
    for (const contentType of [
      "application/json; PROFILE=declared; charset=utf-8",
      'application/json; charset="UTF-8"; profile="declared"',
    ]) {
      assert.deepEqual(
        await projectRequestBody(bodyRequest(contentType, '{"a":1}'), profiled),
        { a: 1 },
        contentType,
      );
    }
    const multipart = {
      required: true,
      discriminated: false,
      sourcePointer: BODY_SOURCE,
      media: [
        {
          media: "multipart/form-data;boundary=declared;charset=utf-8",
          kind: "multipart",
          sourcePointer: MEDIA_SOURCE,
          fields: [multipartField()],
        },
      ],
    } satisfies RequestBodyDescriptor & { readonly required: true };
    assert.deepEqual(
      await projectRequestBody(
        bodyRequest(
          "multipart/form-data; charset=utf-8; boundary=b; x=1",
          "--b\r\nContent-Disposition: form-data; name=value\r\n\r\nx\r\n--b--",
        ),
        multipart,
      ),
      { value: "x" },
    );
    await expectBlocked("content-type-mismatch", () =>
      projectRequestBody(
        bodyRequest(
          "multipart/form-data; boundary=b",
          "--b\r\nContent-Disposition: form-data; name=value\r\n\r\nx\r\n--b--",
        ),
        multipart,
      ),
    );
  });

  test("the declared key with the most parameters a received Content-Type carries wins, the first declared winning a tie", async () => {
    const descriptor = {
      required: true,
      discriminated: true,
      sourcePointer: BODY_SOURCE,
      media: [
        { media: "application/json", kind: "json", sourcePointer: MEDIA_SOURCE },
        { media: "application/json;a=1", kind: "text", sourcePointer: MEDIA_SOURCE },
        { media: "application/json;a=1;b=1", kind: "text", sourcePointer: MEDIA_SOURCE },
        { media: "application/json;b=1", kind: "json", sourcePointer: MEDIA_SOURCE },
        { media: "application/json;c=1", kind: "text", sourcePointer: MEDIA_SOURCE },
      ],
    } satisfies RequestBodyDescriptor & { readonly required: true };
    const cases = [
      ["application/json; charset=utf-8", { contentType: "application/json", body: { n: 1 } }],
      ["application/json; a=1; x=2", { contentType: "application/json;a=1", body: '{"n":1}' }],
      [
        "application/json; b=1; a=1; c=1",
        { contentType: "application/json;a=1;b=1", body: '{"n":1}' },
      ],
      ["application/json; c=1; b=1", { contentType: "application/json;b=1", body: { n: 1 } }],
    ] as const;
    for (const [contentType, expected] of cases) {
      assert.deepEqual(
        await projectRequestBody(bodyRequest(contentType, '{"n":1}'), descriptor),
        expected,
        contentType,
      );
    }
  });

  test("a received Content-Type matches past its empty parameter slots", async () => {
    // RFC 9110 §5.6.6: a `;` slot may hold no parameter, so these slots leave only `charset` to compare.
    const descriptor = {
      ...JSON_DESCRIPTOR,
      media: [
        { media: "application/json;charset=utf-8", kind: "json", sourcePointer: MEDIA_SOURCE },
      ],
    } satisfies RequestBodyDescriptor & { readonly required: true };
    assert.deepEqual(
      await projectRequestBody(
        bodyRequest("application/json;;charset=UTF-8;", '{"a":1}'),
        descriptor,
      ),
      { a: 1 },
    );
  });

  test("malformed declared media are ignored when another declaration matches", async () => {
    const malformed = [
      "application",
      "application/",
      "application/json ",
      "application/json; =x",
      "application/json;p",
      "application/json;p=",
      'application/json;p="unterminated',
      'application/json;p="escape\\',
      "application/json;p=x;p=y",
      "application/json;p=\u007f",
      'application/json;p="bad\u0001value"',
    ];
    for (const media of malformed) {
      const descriptor = {
        ...JSON_DESCRIPTOR,
        media: [{ media, kind: "text", sourcePointer: MEDIA_SOURCE }, ...JSON_DESCRIPTOR.media],
      } satisfies RequestBodyDescriptor & { readonly required: true };
      assert.deepEqual(
        await projectRequestBody(bodyRequest("application/json", "{}"), descriptor),
        {},
      );
    }
  });

  test("a range discriminant preserves parameters that need quoting and stable sorting", async () => {
    const descriptor = {
      required: true,
      discriminated: true,
      sourcePointer: BODY_SOURCE,
      media: [{ media: "application/*", kind: "text", sourcePointer: MEDIA_SOURCE }],
    } satisfies RequestBodyDescriptor & { readonly required: true };
    const request = bodyRequest('application/custom; aa=z; profile="a b\\\"c"; a=z', "value");
    assert.deepEqual(await projectRequestBody(request, descriptor), {
      contentType: 'application/custom;a=z;aa=z;profile="a b\\\"c"',
      body: "value",
    });
  });

  test("form-urlencoded rejects missing, ambiguous and undeclared pairs", async () => {
    const required = {
      name: "value",
      required: true,
      sourcePointer: MEDIA_SOURCE,
      decoder: "style",
      helper: "query-form-explode",
      shape: STRING_SHAPE,
    } as const;
    for (const body of ["", "value", "other=x", "value=a&value=b"]) {
      await expectBlocked("body-decode", () =>
        projectRequestBody(
          bodyRequest("application/x-www-form-urlencoded", body),
          urlencodedDescriptor([required]),
        ),
      );
    }
    await expectBlocked("body-decode", () =>
      projectRequestBody(
        bodyRequest("application/x-www-form-urlencoded", "other=x"),
        urlencodedDescriptor([{ ...required, required: false }]),
      ),
    );

    const openObject = {
      kind: "object",
      properties: {},
      additional: true,
    } as const;
    const ambiguous = urlencodedDescriptor([
      {
        name: "left",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "style",
        helper: "query-form-explode",
        shape: openObject,
      },
      {
        name: "right",
        required: true,
        sourcePointer: MEDIA_SOURCE,
        decoder: "style",
        helper: "query-form-explode",
        shape: openObject,
      },
    ]);
    await expectBlocked("body-decode", () =>
      projectRequestBody(
        bodyRequest("application/x-www-form-urlencoded", "unknown=value"),
        ambiguous,
      ),
    );
  });

  test("form-urlencoded correlation follows nullable, union and intersection shapes", async () => {
    const variants = [
      { kind: "nullable", value: OBJECT_SHAPE },
      { kind: "union", variants: [OBJECT_SHAPE, OBJECT_SHAPE] },
      { kind: "intersection", variants: [OBJECT_SHAPE] },
    ] as const;
    for (const shape of variants) {
      const descriptor = urlencodedDescriptor([
        {
          name: "value",
          required: true,
          sourcePointer: MEDIA_SOURCE,
          decoder: "style",
          helper: "query-form-explode",
          shape,
        },
      ]);
      assert.deepEqual(
        await projectRequestBody(
          bodyRequest("application/x-www-form-urlencoded", "first=Ada"),
          descriptor,
        ),
        { value: { first: "Ada" } },
      );
    }
  });

  test("body descriptors reject fields from the other form encoding", async () => {
    await expectBlocked("body-decode", () =>
      projectRequestBody(bodyRequest("application/x-www-form-urlencoded", "value=x"), {
        ...URLENCODED_DESCRIPTOR,
        media: [{ ...URLENCODED_DESCRIPTOR.media[0], fields: [multipartField()] }],
      }),
    );
    const encoded = await encodeMultipart([
      { name: "value", payload: new TextEncoder().encode("x") },
    ]);
    await expectBlocked("multipart-decode", () =>
      projectRequestBody(bodyRequest(encoded.contentTypeHeader, byteBody(encoded.body)), {
        ...MULTIPART_DESCRIPTOR,
        media: [
          { ...MULTIPART_DESCRIPTOR.media[0], fields: URLENCODED_DESCRIPTOR.media[0].fields },
        ],
      }),
    );
  });

  test("form body descriptors default an omitted field table to empty", async () => {
    assert.deepEqual(
      await projectRequestBody(bodyRequest("application/x-www-form-urlencoded", ""), {
        ...URLENCODED_DESCRIPTOR,
        media: [
          {
            media: "application/x-www-form-urlencoded",
            kind: "urlencoded",
            sourcePointer: MEDIA_SOURCE,
          },
        ],
      }),
      {},
    );
    assert.deepEqual(
      await projectRequestBody(bodyRequest("multipart/form-data;boundary=b", "--b--"), {
        ...MULTIPART_DESCRIPTOR,
        media: [
          {
            media: "multipart/form-data",
            kind: "multipart",
            sourcePointer: MEDIA_SOURCE,
          },
        ],
      }),
      {},
    );
  });

  test("an optional JSON form field can be absent", async () => {
    assert.deepEqual(
      await projectRequestBody(
        bodyRequest("application/x-www-form-urlencoded", ""),
        urlencodedDescriptor([
          {
            name: "value",
            required: false,
            sourcePointer: MEDIA_SOURCE,
            decoder: "json",
          },
        ]),
      ),
      {},
    );
  });

  test("multipart accepts escaped names, optional fields and an empty body", async () => {
    const escapedName = 'a"b\\c';
    const escaped = await multipartRequest(
      [multipartField({ name: escapedName })],
      [{ name: escapedName, payload: new TextEncoder().encode("value") }],
    );
    assert.deepEqual(await projectRequestBody(escaped.request, escaped.descriptor), {
      [escapedName]: "value",
    });

    const optional = multipartDescriptor([multipartField({ required: false })]);
    assert.deepEqual(
      await projectRequestBody(bodyRequest("multipart/form-data;boundary=b", "--b--"), optional),
      {},
    );
  });

  test("multipart boundary vectors", () => {
    for (const vector of MULTIPART_BOUNDARY_VECTORS) {
      assert.equal(validMultipartBoundary(vector.boundary), vector.valid, vector.description);
    }
  });

  test("multipart reads a quoted boundary as its unquoted value, an inner space included", async () => {
    assert.deepEqual(
      await projectRequestBody(
        bodyRequest(
          'multipart/form-data; boundary="simple boundary"',
          '--simple boundary\r\nContent-Disposition: form-data; name="value"\r\n\r\nhello\r\n--simple boundary--',
        ),
        multipartDescriptor([multipartField()]),
      ),
      { value: "hello" },
    );
  });

  test("multipart rejects invalid boundaries and framing", async () => {
    const descriptor = multipartDescriptor([]);
    const cases = [
      ["multipart/form-data", "--b--"],
      ['multipart/form-data;boundary=""', "----"],
      [`multipart/form-data;boundary=${"a".repeat(71)}`, "--a--"],
      ['multipart/form-data;boundary="bad["', "--bad[--"],
      ['multipart/form-data;boundary="bad "', "--bad --"],
      ["multipart/form-data;boundary=boundary", "-"],
      ["multipart/form-data;boundary=b", "--b\n"],
      ["multipart/form-data;boundary=b", "--b\r\npart"],
      ["multipart/form-data;boundary=b", "--b\r\n\r\n\r\n--bnext"],
      ["multipart/form-data;boundary=b", "--b-"],
      ["multipart/form-data;boundary=b", "--b\r\n\r\n--b--"],
      ["multipart/form-data;boundary=b", "--b \t"],
    ] as const;
    for (const [contentType, body] of cases) {
      await expectBlocked("multipart-decode", () =>
        projectRequestBody(bodyRequest(contentType, body), descriptor),
      );
    }
  });

  // RFC 2046 §5.1.1 makes the preamble and the epilogue ignorable and allows transport padding after a delimiter, and a delimiter line may end in a bare LF, as the client's buffered splitter reads a response.
  test("multipart skips a preamble and an epilogue and takes transport padding and bare LF delimiter lines", async () => {
    const descriptor = multipartDescriptor([multipartField()]);
    const cases = [
      ["--b--trailing", {}, multipartDescriptor([])],
      [
        "--b\r\nContent-Disposition: form-data; name=value\r\n\r\nx\r\n--b--trailing",
        { value: "x" },
      ],
      [
        "preamble\r\n--b\r\nContent-Disposition: form-data; name=value\r\n\r\nx\r\n--b--\r\nepilogue\r\n",
        { value: "x" },
      ],
      [
        "--b \t\r\nContent-Disposition: form-data; name=value\r\n\r\nx\r\n--b--\r\n",
        { value: "x" },
      ],
      ["--b\nContent-Disposition: form-data; name=value\r\n\r\nx\n--b--", { value: "x" }],
      ["--b\r\nContent-Disposition: form-data; name=value\r\n\r\n\r\n--b--", { value: "" }],
    ] as const;
    for (const [body, expected, override] of cases) {
      assert.deepEqual(
        await projectRequestBody(
          bodyRequest("multipart/form-data;boundary=b", body),
          override ?? descriptor,
        ),
        expected,
        JSON.stringify(body),
      );
    }
  });

  test("multipart frames a part with no header fields and an empty body", async () => {
    const descriptor = {
      required: true,
      discriminated: false,
      sourcePointer: BODY_SOURCE,
      media: [
        {
          media: "multipart/mixed",
          kind: "multipart-positional",
          sourcePointer: MEDIA_SOURCE,
          parts: {
            prefix: [],
            required: 0,
            rest: { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "none" } },
            closed: false,
          },
        },
      ],
    } as const satisfies RequestBodyDescriptor;
    assert.deepEqual(
      await projectRequestBody(
        bodyRequest("multipart/mixed;boundary=b", "--b\r\n\r\n\r\n--b--trailing"),
        descriptor,
      ),
      [""],
    );
  });

  test("multipart decodes a FormData body as Fetch serializes it", async () => {
    const form = new FormData();
    form.append("value", "hello");
    form.append("file", new Blob([Uint8Array.of(1, 2, 3)]), "a.bin");
    const request = new Request("https://api.test/items", { method: "POST", body: form });
    assert.deepEqual(
      await projectRequestBody(
        request,
        multipartDescriptor([
          multipartField(),
          multipartField({
            name: "file",
            payload: "binary",
            filename: true,
            contentType: { kind: "fixed", value: "application/octet-stream" },
          }),
        ]),
      ),
      { value: "hello", file: Uint8Array.of(1, 2, 3) },
    );
  });

  test("multipart validates declared names and repetitions", async () => {
    const undeclared = await encodeMultipart([
      { name: "other", payload: new TextEncoder().encode("x") },
    ]);
    await expectBlocked("multipart-decode", () =>
      projectRequestBody(
        bodyRequest(undeclared.contentTypeHeader, byteBody(undeclared.body)),
        multipartDescriptor([multipartField()]),
      ),
    );

    const repeated = await encodeMultipart([
      { name: "value", payload: new TextEncoder().encode("x") },
      { name: "value", payload: new TextEncoder().encode("y") },
    ]);
    await expectBlocked("multipart-decode", () =>
      projectRequestBody(
        bodyRequest(repeated.contentTypeHeader, byteBody(repeated.body)),
        multipartDescriptor([multipartField()]),
      ),
    );

    await expectBlocked("multipart-decode", () =>
      projectRequestBody(
        bodyRequest("multipart/form-data;boundary=b", "--b--"),
        multipartDescriptor([multipartField()]),
      ),
    );
  });

  test("multipart validates every part header", async () => {
    const malformedHeaders = [
      "Broken",
      ": value",
      "Content-Type: text/plain",
      "Content-Disposition: attachment; name=value",
      "Content-Disposition: form-data; bad=value",
      "Content-Disposition: form-data; name=value; name=again",
      "Content-Disposition: form-data; filename=file",
      'Content-Disposition: form-data; name="unterminated',
      'Content-Disposition: form-data; name="value"junk',
      "Content-Disposition: form-data; name=bad value",
      'Content-Disposition: form-data; name="bad\u0001value"',
    ];
    for (const headers of malformedHeaders) {
      const body = `--b\r\n${headers}\r\n\r\nx\r\n--b--`;
      await expectBlocked("multipart-decode", () =>
        projectRequestBody(
          bodyRequest("multipart/form-data;boundary=b", body),
          multipartDescriptor([multipartField()]),
        ),
      );
    }
    await expectBlocked("multipart-decode", () =>
      projectRequestBody(
        bodyRequest(
          "multipart/form-data;boundary=b",
          "--b\r\nContent-Disposition: form-data; name=value\r\n--b--",
        ),
        multipartDescriptor([multipartField()]),
      ),
    );
  });

  test("multipart validates filename and fixed Content-Type policies", async () => {
    const cases: readonly {
      readonly field: MultipartFieldDescriptor;
      readonly part: Parameters<typeof encodeMultipart>[0][number];
    }[] = [
      {
        field: multipartField(),
        part: { name: "value", filename: "file.txt", payload: new TextEncoder().encode("x") },
      },
      {
        field: multipartField(),
        part: { name: "value", contentType: "text/plain", payload: new TextEncoder().encode("x") },
      },
      {
        field: multipartField({ contentType: { kind: "fixed", value: "text/plain" } }),
        part: {
          name: "value",
          contentType: "application/json",
          payload: new TextEncoder().encode("x"),
        },
      },
      {
        field: multipartField({ contentType: { kind: "fixed", value: "bad" } }),
        part: { name: "value", contentType: "text/plain", payload: new TextEncoder().encode("x") },
      },
    ];
    for (const value of cases) {
      const encoded = await multipartRequest([value.field], [value.part]);
      await expectBlocked("multipart-decode", () =>
        projectRequestBody(encoded.request, encoded.descriptor),
      );
    }
  });

  test("multipart matches a part declared as a multipart media type whatever parameters it carries", async () => {
    // A nested multipart part arrives with the boundary its sender chose, which no declared media type names.
    const nested = multipartField({
      payload: "binary",
      contentType: { kind: "fixed", value: "multipart/mixed" },
    });
    const accepted = await multipartRequest(
      [nested],
      [
        {
          name: "value",
          contentType: "multipart/mixed; boundary=inner",
          payload: new Uint8Array([0x2d]),
        },
      ],
    );
    assert.deepEqual(await projectRequestBody(accepted.request, accepted.descriptor), {
      value: new Uint8Array([0x2d]),
    });
    // Nor do its other parameters take part in matching, as on the client.
    const related = multipartField({
      payload: "binary",
      contentType: { kind: "fixed", value: "multipart/related; type=page" },
    });
    const other = await multipartRequest(
      [related],
      [
        {
          name: "value",
          contentType: "multipart/related; boundary=inner",
          payload: new Uint8Array([0x2d]),
        },
      ],
    );
    assert.deepEqual(await projectRequestBody(other.request, other.descriptor), {
      value: new Uint8Array([0x2d]),
    });
  });

  // RFC 7578 §4.4 makes a part's Content-Type default to text/plain, and a part's media are matched by type and subtype alone, as the client matches a response part.
  test("multipart reads a part with no Content-Type as text/plain and matches a part's media whatever their parameters", async () => {
    const fixed = multipartField({ contentType: { kind: "fixed", value: "text/plain" } });
    const selected = multipartField({
      payload: "json",
      scalar: "number",
      contentType: { kind: "selected", admitted: ["application/json", "text/plain"] },
      payloads: ["json", "text"],
    });
    const charset = multipartField({
      payload: "json",
      scalar: "number",
      contentType: {
        kind: "selected",
        admitted: ["application/json; charset=utf-8", "text/plain"],
      },
      payloads: ["json", "text"],
    });
    const anything = multipartField({
      payload: "json",
      scalar: "number",
      contentType: { kind: "selected", admitted: ["application/json", "*/*"] },
      payloads: ["json", "text"],
    });
    // A JSON string body tells the two payloads apart: the JSON one reads `"5"` as a string, and the text one refuses it as no number.
    const cases = [
      [fixed, undefined, "x", "x"],
      [fixed, "text/plain; charset=latin1", "x", "x"],
      [fixed, "TEXT/PLAIN;", "x", "x"],
      [selected, undefined, "5", 5],
      [selected, "application/json; charset=utf-8", '"5"', "5"],
      [selected, "text/plain; charset=utf-8", "5", 5],
      [charset, "application/json", '"5"', "5"],
      [anything, "application/json; charset=utf-8", '"5"', "5"],
    ] as const;
    for (const [field, contentType, body, expected] of cases) {
      const header = contentType === undefined ? "" : `Content-Type: ${contentType}\r\n`;
      assert.deepEqual(
        await projectRequestBody(
          bodyRequest(
            "multipart/form-data; boundary=b",
            `--b\r\nContent-Disposition: form-data; name=value\r\n${header}\r\n${body}\r\n--b--`,
          ),
          multipartDescriptor([field]),
        ),
        { value: expected },
        `${contentType ?? "no Content-Type"} ${body}`,
      );
    }
    await assert.rejects(
      projectRequestBody(
        bodyRequest(
          "multipart/form-data; boundary=b",
          '--b\r\nContent-Disposition: form-data; name=value\r\n\r\n"5"\r\n--b--',
        ),
        multipartDescriptor([selected]),
      ),
      (error: unknown) => {
        assert.ok(error instanceof OastsHandlerError);
        assert.equal(error.code, "multipart-decode");
        assert.ok(error.cause instanceof TypeError);
        assert.equal(
          error.cause.message,
          "multipart part value is not the number text its schema declares",
        );
        return true;
      },
    );
  });

  test("multipart validates selected per-part media and payload plans", async () => {
    const selected = multipartField({
      contentType: { kind: "selected", admitted: ["text/plain"] },
      payloads: ["text"],
    });
    const cases = [
      { field: selected, contentType: "*/*" },
      { field: selected, contentType: "application/json" },
      {
        field: multipartField({
          contentType: { kind: "selected", admitted: ["bad", "text/plain"] },
          payloads: ["text"],
        }),
        contentType: "text/plain",
      },
    ] as const;
    for (const value of cases) {
      const part = {
        name: "value",
        payload: new TextEncoder().encode("x"),
        ...(value.contentType === undefined ? {} : { contentType: value.contentType }),
      };
      const encoded = await multipartRequest([value.field], [part]);
      await expectBlocked("multipart-decode", () =>
        projectRequestBody(encoded.request, encoded.descriptor),
      );
    }

    const ranged = multipartField({
      contentType: { kind: "selected", admitted: ["text/*"] },
      payloads: ["text"],
    });
    const encoded = await multipartRequest(
      [ranged],
      [{ name: "value", contentType: "text/plain", payload: new TextEncoder().encode("text") }],
    );
    assert.deepEqual(await projectRequestBody(encoded.request, encoded.descriptor), {
      value: "text",
    });
  });
});

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    Symbol.asyncIterator in value &&
    typeof value[Symbol.asyncIterator] === "function"
  );
}

// The MSW half of the shared part media matrix: the one part named `n` read as a request under the descriptor the compiler emits for each policy, by name, by position and streamed, which must all give the cell's MSW outcome, since every one of those paths decodes a part through the same matcher.
function mswPartMatrixValues(
  policy: (typeof PART_MATRIX_POLICIES)[keyof typeof PART_MATRIX_POLICIES],
  received: string | undefined,
): readonly (readonly [string, () => Promise<unknown>])[] {
  const slot = { naming: { kind: "named", name: "n" }, filename: true, ...policy.msw } as const;
  const media = (
    kind: "multipart" | "multipart-positional" | "multipart-stream",
  ): RequestBodyDescriptor & { readonly required: true } => ({
    required: true,
    discriminated: false,
    sourcePointer: BODY_SOURCE,
    media: [
      {
        media: "multipart/form-data",
        kind,
        sourcePointer: MEDIA_SOURCE,
        ...(kind === "multipart"
          ? {
              fields: [
                {
                  name: "n",
                  required: false,
                  sourcePointer: MEDIA_SOURCE,
                  repeated: false,
                  filename: false,
                  ...policy.msw,
                },
              ],
            }
          : kind === "multipart-positional"
            ? { parts: { prefix: [slot], rest: null, closed: true, required: 1 } }
            : { part: slot, limit: 100 }),
      },
    ],
  });
  const project = (kind: "multipart" | "multipart-positional" | "multipart-stream") =>
    projectRequestBody(
      bodyRequest("multipart/form-data; boundary=b", byteBody(partMatrixBody(received))),
      media(kind),
    );
  return [
    ["by name", () => project("multipart")],
    ["by position", () => project("multipart-positional")],
    [
      "streamed",
      async () => {
        const items: unknown = await project("multipart-stream");
        assert.ok(isAsyncIterable(items));
        const values: unknown[] = [];
        for await (const item of items) {
          values.push(item);
        }
        return values;
      },
    ],
  ];
}

describe("MSW against the shared part media matrix", () => {
  for (const cell of PART_MATRIX_CELLS) {
    test(partMatrixCellName(cell), async () => {
      const expected = cell.msw;
      for (const [path, result] of mswPartMatrixValues(
        PART_MATRIX_POLICIES[cell.policy],
        cell.received,
      )) {
        if (expected.kind === "refused") {
          await assert.rejects(result, (error: unknown) => {
            assert.ok(error instanceof OastsHandlerError, path);
            assert.equal(error.code, "multipart-decode", path);
            return true;
          });
          continue;
        }
        const value = expected.kind === "bytes" ? Uint8Array.from(expected.value) : expected.value;
        assert.deepEqual(await result(), path === "by name" ? { n: value } : [{ n: value }], path);
      }
    });
  }
});
