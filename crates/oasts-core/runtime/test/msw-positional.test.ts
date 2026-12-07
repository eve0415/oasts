import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  projectRequestBody,
  type MultipartFieldDescriptor,
  type PositionalPartDescriptor,
  type PositionalPartsDescriptor,
  type RequestBodyDescriptor,
  type RequestBodyMediaDescriptor,
} from "../msw-project.ts";
import { OastsHandlerError } from "../msw-runtime.ts";
import {
  multipartBody,
  positionalMultipartBody,
  type BodyEncoder,
  type PositionalMultipartPlan,
} from "../transport.ts";
import { JSON_TEXT_PART_MEDIA_VECTORS, PART_MEDIA_VECTORS } from "./vectors-part-media.ts";
import { NESTED_BOUNDARY_VECTORS } from "./vectors-nested-boundary.ts";

const SOURCE = {
  logicalSourceId: "$single",
  jsonPointer: "/paths/~1bundle/post/requestBody",
} as const;
const PNG = [0x89, 0x50, 0x4e, 0x47];
const ENCODER = new TextEncoder();

function bytes(...chunks: readonly (string | readonly number[])[]): Uint8Array<ArrayBuffer> {
  const pieces = chunks.map((chunk) =>
    typeof chunk === "string" ? ENCODER.encode(chunk) : Uint8Array.from(chunk),
  );
  const joined = new Uint8Array(pieces.reduce((total, chunk) => total + chunk.length, 0));
  let offset = 0;
  for (const chunk of pieces) {
    joined.set(chunk, offset);
    offset += chunk.length;
  }
  return joined;
}

function descriptor(
  parts: PositionalPartsDescriptor,
  media = "multipart/mixed",
): RequestBodyDescriptor & { readonly required: true } {
  return {
    required: true,
    discriminated: false,
    sourcePointer: SOURCE,
    media: [{ media, kind: "multipart-positional", sourcePointer: SOURCE, parts }],
  };
}

async function encoded(encode: BodyEncoder, input: unknown): Promise<Request> {
  const body = await encode(input);
  assert.ok(body.body !== null && body.contentType !== null);
  return new Request("https://api.test/bundle", {
    method: "POST",
    headers: { "Content-Type": body.contentType },
    body: body.body,
  });
}

function handBuilt(contentType: string, body: Uint8Array<ArrayBuffer>): Request {
  return new Request("https://api.test/bundle", {
    method: "POST",
    headers: { "Content-Type": contentType },
    body,
  });
}

type Encapsulation = readonly (string | readonly number[])[];

// A positional body framed at boundary `b`, one encapsulation (headers, blank line, body) per part.
function framed(...encapsulations: readonly Encapsulation[]): Request {
  return framedAs("multipart/mixed", ...encapsulations);
}

function framedAs(media: string, ...encapsulations: readonly Encapsulation[]): Request {
  const chunks: (string | readonly number[])[] = [];
  for (const encapsulation of encapsulations) {
    chunks.push("--b\r\n", ...encapsulation, "\r\n");
  }
  chunks.push("--b--");
  return handBuilt(`${media}; boundary=b`, bytes(...chunks));
}

// One encapsulation carrying `"a"` under `contentType`, or under none.
function quotedPart(contentType: string | undefined): Encapsulation {
  return contentType === undefined
    ? ["\r\n", '"a"']
    : [`Content-Type: ${contentType}\r\n\r\n`, '"a"'];
}

// The handler error a refused body raises, its code `multipart-decode`, and the reason its cause gives.
async function refused(
  request: Request,
  body: RequestBodyDescriptor & { readonly required: true },
  reason: RegExp,
): Promise<void> {
  await assert.rejects(
    () => projectRequestBody(request, body),
    (error: unknown) => {
      assert.ok(error instanceof OastsHandlerError);
      assert.equal(error.code, "multipart-decode");
      assert.deepEqual(error.applicationPath, ["body"]);
      assert.ok(error.cause instanceof TypeError);
      assert.match(error.cause.message, reason);
      return true;
    },
  );
}

// §4.15.4.6: a JSON metadata part, then an image whose media the caller picks.
const DOCUMENT_PLAN = {
  prefix: [
    {
      naming: { kind: "unnamed" },
      payload: "json",
      contentType: { kind: "fixed", value: "application/json" },
      wrapper: false,
    },
    {
      naming: { kind: "unnamed" },
      payload: "binary",
      contentType: { kind: "selected", admitted: ["image/png", "image/jpeg"] },
      payloads: ["binary", "binary"],
      wrapper: true,
    },
  ],
  rest: null,
  required: 2,
} as const satisfies PositionalMultipartPlan;

const DOCUMENT_PARTS = {
  prefix: [
    {
      naming: { kind: "unnamed" },
      payload: "json",
      contentType: { kind: "fixed", value: "application/json" },
    },
    {
      naming: { kind: "unnamed" },
      payload: "binary",
      contentType: { kind: "selected", admitted: ["image/png", "image/jpeg"] },
      payloads: ["binary", "binary"],
    },
  ],
  rest: null,
  closed: true,
  required: 2,
} as const satisfies PositionalPartsDescriptor;

const TEXT_SLOT = {
  naming: { kind: "unnamed" },
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
} as const satisfies PositionalPartDescriptor;

describe("MSW request bodies ordered by position", () => {
  test("decodes the parts the client encoder sends into the array they were encoded from", async () => {
    const request = await encoded(positionalMultipartBody(DOCUMENT_PLAN, "multipart/mixed"), [
      { id: 7, title: "cover" },
      { body: new Blob([Uint8Array.from(PNG)]), contentType: "image/jpeg" },
    ]);
    assert.deepEqual(await projectRequestBody(request, descriptor(DOCUMENT_PARTS)), [
      { id: 7, title: "cover" },
      Uint8Array.from(PNG),
    ]);
  });

  test("decodes each part of a list mixing text and bytes by the media it was sent under", async () => {
    // §4.15.4.7's resources: the client sends a stylesheet as text and an image as its bytes, and the handler receives a string and the bytes, the PNG signature's CR LF and SUB intact.
    const png = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    const asset = {
      naming: { kind: "unnamed" },
      payload: "text",
      contentType: { kind: "selected", admitted: ["text/css", "text/javascript", "image/*"] },
      payloads: ["text", "text", "binary"],
    } as const satisfies PositionalPartDescriptor;
    const request = await encoded(
      positionalMultipartBody(
        { prefix: [], rest: { ...asset, wrapper: true }, required: 0 },
        "multipart/related",
      ),
      [
        { body: "p {}", contentType: "text/css" },
        { body: new Blob([Uint8Array.from(png)]), contentType: "image/png" },
      ],
    );
    assert.deepEqual(
      await projectRequestBody(
        request,
        descriptor({ prefix: [], rest: asset, closed: false, required: 0 }, "multipart/related"),
      ),
      ["p {}", Uint8Array.from(png)],
    );
  });

  for (const vector of PART_MEDIA_VECTORS) {
    test(`selects a mixed part's payload as the client decoder does: ${vector.cite}`, async () => {
      const asset = {
        naming: { kind: "unnamed" },
        payload: "text",
        contentType: { kind: "selected", admitted: vector.admitted },
        payloads: vector.payloads,
      } as const satisfies PositionalPartDescriptor;
      // Every part carries `1`, which decodes to a number as JSON, a string as text and one byte as bytes.
      const request = framedAs(
        "multipart/mixed",
        ...vector.parts.map(([contentType]): Encapsulation =>
          contentType === undefined ? ["\r\n", "1"] : [`Content-Type: ${contentType}\r\n\r\n`, "1"],
        ),
      );
      const expected = { json: 1, text: "1", binary: Uint8Array.of(0x31) };

      assert.deepEqual(
        await projectRequestBody(
          request,
          descriptor({ prefix: [], rest: asset, closed: false, required: 0 }),
        ),
        vector.parts.map(([, payload]) => expected[payload]),
      );
    });
  }

  for (const vector of JSON_TEXT_PART_MEDIA_VECTORS) {
    test(`decodes a part listed as JSON and text by its media as the client decoder does: ${vector.cite}`, async () => {
      const listed = {
        naming: { kind: "unnamed" },
        payload: "text",
        contentType: { kind: "selected", admitted: vector.admitted },
        payloads: vector.payloads,
      } as const satisfies PositionalPartDescriptor;
      const body = descriptor({ prefix: [], rest: listed, closed: false, required: 0 });
      // Every part carries `"a"`, which is the string `a` as JSON and keeps its quotes as text.
      const expected = { json: "a", text: '"a"' };

      assert.deepEqual(
        await projectRequestBody(
          framedAs(
            "multipart/mixed",
            ...vector.parts.map(([contentType]) => quotedPart(contentType)),
          ),
          body,
        ),
        vector.parts.map(([, payload]) => expected[payload]),
      );
      for (const contentType of vector.refused) {
        await refused(
          framed(quotedPart(contentType)),
          body,
          /^multipart part Content-Type matches no declared media type$/u,
        );
      }
    });
  }

  test("decodes a part mixing text and bytes whose Content-Type none of its media admits as its raw bytes", async () => {
    // §4.15.4.7's resources sent by another client: a script as `application/javascript`, a part with no Content-Type, which is `text/plain`, and a malformed Content-Type match none of the listed media, while a part named by the image range is its bytes too and a stylesheet still decodes as text.
    const asset = {
      naming: { kind: "unnamed" },
      payload: "text",
      contentType: { kind: "selected", admitted: ["text/css", "text/javascript", "image/*"] },
      payloads: ["text", "text", "binary"],
    } as const satisfies PositionalPartDescriptor;
    const request = framedAs(
      "multipart/related",
      ["Content-Type: application/javascript; charset=utf-8\r\n\r\n", "f()"],
      ["Content-Type: text/plain\r\n\r\n", "plain"],
      ["\r\n", "bare"],
      ["Content-Type: image/*\r\n\r\n", "star"],
      ["Content-Type: imagery\r\n\r\n", PNG],
      ["Content-Type: text/css\r\n\r\n", "p {}"],
    );
    assert.deepEqual(
      await projectRequestBody(
        request,
        descriptor({ prefix: [], rest: asset, closed: false, required: 0 }, "multipart/related"),
      ),
      [
        Uint8Array.of(0x66, 0x28, 0x29),
        Uint8Array.of(0x70, 0x6c, 0x61, 0x69, 0x6e),
        Uint8Array.of(0x62, 0x61, 0x72, 0x65),
        Uint8Array.of(0x73, 0x74, 0x61, 0x72),
        Uint8Array.from(PNG),
        "p {}",
      ],
    );
    // A part with no Content-Type is the `text/plain` a list naming it decodes as text.
    const note = {
      ...asset,
      contentType: { kind: "selected", admitted: ["text/plain", "image/png"] },
      payloads: ["text", "binary"],
    } as const satisfies PositionalPartDescriptor;
    assert.deepEqual(
      await projectRequestBody(
        framed(["\r\n", "bare"]),
        descriptor({ prefix: [note], rest: null, closed: true, required: 1 }),
      ),
      ["bare"],
    );
  });

  test("still refuses an unadmitted Content-Type on a part whose media all take text, a missing one reading as text/plain", async () => {
    const styles = {
      naming: { kind: "unnamed" },
      payload: "text",
      contentType: { kind: "selected", admitted: ["text/css", "text/javascript"] },
      payloads: ["text", "text"],
    } as const satisfies PositionalPartDescriptor;
    const body = descriptor({ prefix: [styles], rest: null, closed: true, required: 1 });
    await refused(
      framed(["Content-Type: application/javascript\r\n\r\n", "f()"]),
      body,
      /^multipart part Content-Type matches no declared media type$/u,
    );
    await refused(
      framed(["\r\n", "f()"]),
      body,
      /^multipart part Content-Type matches no declared media type$/u,
    );
  });

  test("matches a declared boundary key whatever boundary the client encoder sends", async () => {
    const declared = "multipart/mixed; boundary=xyz";
    const request = await encoded(positionalMultipartBody(DOCUMENT_PLAN, declared), [
      { id: 1 },
      { body: new Blob([Uint8Array.of(1, 2)]), contentType: "image/png" },
    ]);
    assert.match(request.headers.get("content-type") ?? "", /^multipart\/mixed; boundary=oxb-/u);
    assert.deepEqual(await projectRequestBody(request, descriptor(DOCUMENT_PARTS, declared)), [
      { id: 1 },
      Uint8Array.of(1, 2),
    ]);
  });

  test("delivers a part's value without the headers the sender adds, whichever they are", async () => {
    // §4.15.4.7: every part carries a Content-Location the client sends from its wrapper.
    const plan = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "text",
          contentType: { kind: "fixed", value: "text/html" },
          wrapper: true,
          headers: [{ name: "Content-Location", required: true }],
        },
      ],
      rest: {
        naming: { kind: "unnamed" },
        payload: "text",
        contentType: { kind: "fixed", value: "text/css" },
        wrapper: true,
        headers: [{ name: "Content-Location", required: true }],
      },
      required: 1,
    } as const satisfies PositionalMultipartPlan;
    const parts = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "text",
          contentType: { kind: "fixed", value: "text/html" },
        },
      ],
      rest: {
        naming: { kind: "unnamed" },
        payload: "text",
        contentType: { kind: "fixed", value: "text/css" },
      },
      closed: false,
      required: 1,
    } as const satisfies PositionalPartsDescriptor;
    const request = await encoded(positionalMultipartBody(plan, "multipart/related"), [
      { body: "<p>hi</p>", headers: { "Content-Location": "/index.html" } },
      { body: "p {}", headers: { "Content-Location": "/a.css" } },
      { body: "a {}", headers: { "Content-Location": "/b.css" } },
    ]);
    assert.deepEqual(await projectRequestBody(request, descriptor(parts, "multipart/related")), [
      "<p>hi</p>",
      "p {}",
      "a {}",
    ]);

    const extra = framed(
      [
        "Content-Disposition: attachment; filename=page.html\r\nX-Anything: 1\r\nX-Anything: 2\r\nContent-Type: text/html\r\n\r\n",
        "<b/>",
      ],
      ["\r\n", "plain"],
    );
    const untyped = {
      prefix: [TEXT_SLOT],
      rest: { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "none" } },
      closed: false,
      required: 0,
    } as const satisfies PositionalPartsDescriptor;
    assert.deepEqual(
      await projectRequestBody(
        extra,
        descriptor({
          ...untyped,
          prefix: [{ ...TEXT_SLOT, contentType: { kind: "fixed", value: "text/html" } }],
        }),
      ),
      ["<b/>", "plain"],
    );
  });

  test("decodes array-modelled form data into one-member objects named by their parts", async () => {
    const plan = {
      prefix: [
        {
          naming: { kind: "named", name: "meta" },
          payload: "json",
          contentType: { kind: "fixed", value: "application/json" },
          wrapper: false,
        },
        {
          naming: { kind: "named", name: "file" },
          payload: "binary",
          contentType: { kind: "fixed", value: "image/png" },
          wrapper: false,
          filename: true,
        },
      ],
      rest: {
        naming: { kind: "caller" },
        payload: "text",
        contentType: { kind: "none" },
        wrapper: false,
      },
      required: 2,
    } as const satisfies PositionalMultipartPlan;
    const parts = {
      prefix: [
        {
          naming: { kind: "named", name: "meta" },
          payload: "json",
          contentType: { kind: "fixed", value: "application/json" },
        },
        {
          naming: { kind: "named", name: "file" },
          payload: "binary",
          contentType: { kind: "fixed", value: "image/png" },
          filename: true,
        },
      ],
      rest: { naming: { kind: "caller" }, payload: "text", contentType: { kind: "none" } },
      closed: false,
      required: 2,
    } as const satisfies PositionalPartsDescriptor;
    const proto: Record<string, unknown> = {};
    Object.defineProperty(proto, "__proto__", { value: "polluted", enumerable: true });
    const request = await encoded(positionalMultipartBody(plan, "multipart/form-data"), [
      { meta: { id: 3 } },
      { file: new File([Uint8Array.from(PNG)], "a.png") },
      { note: "first" },
      proto,
    ]);
    const decoded = await projectRequestBody<readonly unknown[]>(
      request,
      descriptor(parts, "multipart/form-data"),
    );
    const expected: Record<string, unknown> = {};
    Object.defineProperty(expected, "__proto__", {
      value: "polluted",
      enumerable: true,
      writable: true,
      configurable: true,
    });
    assert.deepEqual(decoded, [
      { meta: { id: 3 } },
      { file: Uint8Array.from(PNG) },
      { note: "first" },
      expected,
    ]);
    const last = decoded[3];
    assert.ok(typeof last === "object" && last !== null);
    assert.equal(Object.getPrototypeOf(last), Object.prototype);
    assert.deepEqual(Object.getOwnPropertyNames(last), ["__proto__"]);
  });

  test("decodes a nested part by its nested parts at the boundary its own Content-Type carries", async () => {
    // §4.15.4.10: a JSON part, then a nested multipart/mixed body of two text parts and an image.
    const plan = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "json",
          contentType: { kind: "fixed", value: "application/json" },
          wrapper: false,
        },
        {
          naming: { kind: "unnamed" },
          payload: "multipart",
          contentType: { kind: "fixed", value: "multipart/mixed; boundary=xyz" },
          wrapper: false,
          nested: {
            prefix: [
              {
                naming: { kind: "unnamed" },
                payload: "text",
                contentType: { kind: "fixed", value: "text/plain" },
                wrapper: false,
              },
              {
                naming: { kind: "unnamed" },
                payload: "binary",
                contentType: { kind: "fixed", value: "image/png" },
                wrapper: false,
              },
            ],
            rest: null,
            required: 2,
          },
        },
      ],
      rest: null,
      required: 2,
    } as const satisfies PositionalMultipartPlan;
    const parts = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "json",
          contentType: { kind: "fixed", value: "application/json" },
        },
        {
          naming: { kind: "unnamed" },
          payload: "multipart",
          contentType: { kind: "fixed", value: "multipart/mixed; boundary=xyz" },
          nested: {
            prefix: [
              TEXT_SLOT,
              {
                naming: { kind: "unnamed" },
                payload: "binary",
                contentType: { kind: "fixed", value: "image/png" },
              },
            ],
            rest: null,
            closed: true,
            required: 2,
          },
        },
      ],
      rest: null,
      closed: true,
      required: 2,
    } as const satisfies PositionalPartsDescriptor;
    const request = await encoded(positionalMultipartBody(plan, "multipart/mixed"), [
      [1, 2],
      ["leaf", new Blob([Uint8Array.from(PNG)])],
    ]);
    assert.deepEqual(await projectRequestBody(request, descriptor(parts)), [
      [1, 2],
      ["leaf", Uint8Array.from(PNG)],
    ]);
  });

  test("decodes a nested part whatever parameters its Content-Type carries besides its boundary, and in any case", async () => {
    const parts = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "multipart",
          contentType: { kind: "fixed", value: "multipart/mixed" },
          nested: { prefix: [TEXT_SLOT], rest: null, closed: true, required: 1 },
        },
      ],
      rest: null,
      closed: true,
      required: 1,
    } as const satisfies PositionalPartsDescriptor;
    for (const contentType of [
      "multipart/mixed; boundary=in; charset=utf-8",
      "MULTIPART/MIXED; boundary=in",
    ]) {
      assert.deepEqual(
        await projectRequestBody(
          framed([
            `Content-Type: ${contentType}\r\n\r\n`,
            "--in\r\nContent-Type: text/plain\r\n\r\na\r\n--in--",
          ]),
          descriptor(parts),
        ),
        [["a"]],
        contentType,
      );
    }
  });

  for (const vector of NESTED_BOUNDARY_VECTORS) {
    test(`${vector.decoded ? "decodes" : "refuses"} a nested part with ${vector.description}, against the shared vector`, async () => {
      const parts = {
        prefix: [
          {
            naming: { kind: "unnamed" },
            payload: "multipart",
            contentType: { kind: "fixed", value: "multipart/mixed" },
            nested: { prefix: [TEXT_SLOT], rest: null, closed: true, required: 1 },
          },
        ],
        rest: null,
        closed: true,
        required: 1,
      } as const satisfies PositionalPartsDescriptor;
      const request = framed([
        `Content-Type: ${vector.contentType}\r\n\r\n`,
        `--${vector.frame}\r\nContent-Type: text/plain\r\n\r\na\r\n--${vector.frame}--`,
      ]);
      if (vector.decoded) {
        assert.deepEqual(await projectRequestBody(request, descriptor(parts)), [["a"]]);
        return;
      }
      await refused(
        request,
        descriptor(parts),
        /^multipart part 0 (?:has the wrong Content-Type|is not the nested multipart body its Encoding Object declares)$/u,
      );
    });
  }

  test("decodes a nested part of a body decoded by name into the object its nested fields make up", async () => {
    const nested = [
      {
        name: "a",
        required: true,
        repeated: false,
        wrapper: false,
        payload: "text",
        contentType: { kind: "none" },
        filename: false,
      },
    ] as const;
    const encode = multipartBody([
      {
        name: "bundle",
        required: true,
        repeated: false,
        wrapper: false,
        payload: "multipart",
        contentType: { kind: "fixed", value: "multipart/form-data" },
        filename: false,
        nested: {
          prefix: [
            {
              naming: { kind: "unnamed" },
              payload: "text",
              contentType: { kind: "fixed", value: "text/plain" },
              wrapper: false,
            },
          ],
          rest: null,
          required: 1,
        },
      },
      {
        name: "form",
        required: true,
        repeated: false,
        wrapper: false,
        payload: "multipart",
        contentType: { kind: "fixed", value: "multipart/form-data" },
        filename: false,
        nested,
      },
    ]);
    const fields = [
      {
        name: "bundle",
        required: true,
        sourcePointer: SOURCE,
        repeated: false,
        payload: "multipart",
        contentType: { kind: "fixed", value: "multipart/form-data" },
        filename: false,
        nested: { prefix: [TEXT_SLOT], rest: null, closed: true, required: 1 },
      },
      {
        name: "form",
        required: true,
        sourcePointer: SOURCE,
        repeated: false,
        payload: "multipart",
        contentType: { kind: "fixed", value: "multipart/form-data" },
        filename: false,
        nested: [
          {
            name: "a",
            required: true,
            sourcePointer: SOURCE,
            repeated: false,
            payload: "text",
            contentType: { kind: "none" },
            filename: false,
          },
        ],
      },
    ] as const satisfies readonly MultipartFieldDescriptor[];
    const media = {
      media: "multipart/form-data",
      kind: "multipart",
      sourcePointer: SOURCE,
      fields,
    } as const satisfies RequestBodyMediaDescriptor;
    const request = await encoded(encode, { bundle: ["x"], form: { a: "y" } });
    assert.deepEqual(
      await projectRequestBody(request, {
        required: true,
        discriminated: false,
        sourcePointer: SOURCE,
        media: [media],
      }),
      { bundle: ["x"], form: { a: "y" } },
    );
  });

  test("keeps a part declared under a multipart media type but not nested as its bytes", async () => {
    const parts = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "binary",
          contentType: { kind: "fixed", value: "multipart/mixed" },
        },
      ],
      rest: null,
      closed: true,
      required: 1,
    } as const satisfies PositionalPartsDescriptor;
    const request = framed(["Content-Type: multipart/mixed; boundary=in\r\n\r\n", "--in--"]);
    assert.deepEqual(await projectRequestBody(request, descriptor(parts)), [bytes("--in--")]);
  });

  test("decodes a part whose sender names the boundary of its multipart body as its bytes, whatever its parameters are", async () => {
    const plan = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "binary",
          contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] },
          payloads: ["binary"],
          wrapper: true,
        },
        {
          naming: { kind: "unnamed" },
          payload: "binary",
          contentType: {
            kind: "selected",
            admitted: ['multipart/related; type="text/html"'],
            callerBoundary: [true],
          },
          payloads: ["binary"],
          wrapper: true,
        },
      ],
      rest: null,
      required: 2,
    } as const satisfies PositionalMultipartPlan;
    const parts = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "binary",
          contentType: { kind: "selected", admitted: ["multipart/mixed"] },
          payloads: ["binary"],
        },
        {
          naming: { kind: "unnamed" },
          payload: "binary",
          contentType: {
            kind: "selected",
            admitted: ['multipart/related; type="text/html"'],
          },
          payloads: ["binary"],
        },
      ],
      rest: null,
      closed: true,
      required: 2,
    } as const satisfies PositionalPartsDescriptor;
    const request = await encoded(positionalMultipartBody(plan, "multipart/mixed"), [
      { body: new Blob(["--in--"]), contentType: "multipart/mixed; boundary=in" },
      { body: new Blob(["--x--"]), contentType: 'multipart/related; boundary=x; type="text/html"' },
    ]);
    assert.deepEqual(await projectRequestBody(request, descriptor(parts)), [
      bytes("--in--"),
      bytes("--x--"),
    ]);
    // A parameter other than the boundary takes no part in matching either, as on the client.
    assert.deepEqual(
      await projectRequestBody(
        framed(
          ["Content-Type: multipart/mixed; boundary=in\r\n\r\n", "--in--"],
          ['Content-Type: multipart/related; boundary=x; type="text/plain"\r\n\r\n', "--x--"],
        ),
        descriptor(parts),
      ),
      [bytes("--in--"), bytes("--x--")],
    );
    // Nor does it for a selected multipart media its sender does not frame, such as one declared before OpenAPI 3.2.
    const declared = {
      prefix: [
        {
          naming: { kind: "unnamed" },
          payload: "binary",
          contentType: { kind: "selected", admitted: ["multipart/mixed", "image/png"] },
          payloads: ["binary", "binary"],
        },
      ],
      rest: null,
      closed: true,
      required: 1,
    } as const satisfies PositionalPartsDescriptor;
    for (const contentType of ["multipart/mixed; boundary=in", "multipart/mixed"]) {
      assert.deepEqual(
        await projectRequestBody(
          framed([`Content-Type: ${contentType}\r\n\r\n`, "--in--"]),
          descriptor(declared),
        ),
        [bytes("--in--")],
        contentType,
      );
    }
  });

  test("an empty body is absent, since a multipart body has no closing delimiter to parse", async () => {
    await assert.rejects(
      () =>
        projectRequestBody(
          handBuilt("multipart/mixed; boundary=b", bytes()),
          descriptor(DOCUMENT_PARTS),
        ),
      (error: unknown) => error instanceof OastsHandlerError && error.code === "body-missing",
    );
  });
});

describe("MSW request bodies ordered by position refuse", () => {
  const json = ["Content-Type: application/json\r\n\r\n", "{}"] as const;
  const png = ["Content-Type: image/png\r\n\r\n", PNG] as const;

  test("fewer parts than the body requires", async () => {
    await refused(
      framed(json),
      descriptor(DOCUMENT_PARTS),
      /^positional multipart body has 1 parts, fewer than the 2 it requires$/u,
    );
  });

  test("a part past a closed tuple", async () => {
    await refused(
      framed(json, png, png),
      descriptor(DOCUMENT_PARTS),
      /^positional multipart body takes at most 2 parts, got 3$/u,
    );
  });

  test("an unnamed part that repeats its Content-Type", async () => {
    await refused(
      framed(["Content-Type: application/json\r\nContent-Type: text/plain\r\n\r\n", "{}"], png),
      descriptor(DOCUMENT_PARTS),
      /^multipart part repeats header content-type$/u,
    );
  });

  test("a part whose Content-Type its slot does not admit", async () => {
    await refused(
      framed(json, ["Content-Type: image/gif\r\n\r\n", PNG]),
      descriptor(DOCUMENT_PARTS),
      /^multipart part Content-Type matches no declared media type$/u,
    );
    await refused(
      framed(["Content-Type: text/plain\r\n\r\n", "{}"], png),
      descriptor(DOCUMENT_PARTS),
      /^multipart part 0 has the wrong Content-Type$/u,
    );
  });

  const form = (
    slot: PositionalPartDescriptor,
  ): RequestBodyDescriptor & { readonly required: true } =>
    descriptor({ prefix: [slot], rest: null, closed: true, required: 1 }, "multipart/form-data");
  const named = {
    naming: { kind: "named", name: "meta" },
    payload: "text",
    contentType: { kind: "none" },
  } as const satisfies PositionalPartDescriptor;

  test("a named part of array-modelled form data under another name", async () => {
    await refused(
      framedAs("multipart/form-data", ['Content-Disposition: form-data; name="note"\r\n\r\n', "x"]),
      form(named),
      /^multipart part 0 is not named "meta"$/u,
    );
  });

  test("a part of array-modelled form data without a form-data disposition", async () => {
    await refused(
      framedAs("multipart/form-data", ["\r\n", "x"]),
      form(named),
      /^multipart part has no Content-Disposition header$/u,
    );
    await refused(
      framedAs("multipart/form-data", [
        'Content-Disposition: attachment; name="meta"\r\n\r\n',
        "x",
      ]),
      form({ ...named, naming: { kind: "caller" } }),
      /^multipart part is not form-data$/u,
    );
  });

  test("a filename on a part of array-modelled form data that takes none", async () => {
    await refused(
      framedAs("multipart/form-data", [
        'Content-Disposition: form-data; name="meta"; filename="a.txt"\r\n\r\n',
        "x",
      ]),
      form(named),
      /^multipart part 0 carries an unexpected filename$/u,
    );
  });

  const nestedSlot = {
    naming: { kind: "unnamed" },
    payload: "multipart",
    contentType: { kind: "fixed", value: "multipart/mixed" },
    nested: { prefix: [TEXT_SLOT], rest: null, closed: true, required: 1 },
  } as const satisfies PositionalPartDescriptor;
  const nestedBody = descriptor({ prefix: [nestedSlot], rest: null, closed: true, required: 1 });

  test("a nested part without the Content-Type its Encoding Object declares, a missing one reading as text/plain", async () => {
    await refused(
      framed(["\r\n", "--in--"]),
      nestedBody,
      /^multipart part 0 has the wrong Content-Type$/u,
    );
    for (const contentType of [
      "multipart/related; boundary=in",
      "multipart/*; boundary=in",
      "multipart/; boundary=in",
    ]) {
      await refused(
        framed([`Content-Type: ${contentType}\r\n\r\n`, "--in--"]),
        nestedBody,
        /^multipart part 0 has the wrong Content-Type$/u,
      );
    }
    await refused(
      framed(["Content-Type: multipart/mixed\r\n\r\n", "--in--"]),
      nestedBody,
      /^multipart part 0 is not the nested multipart body its Encoding Object declares$/u,
    );
  });

  test("a nested body that its nested parts do not describe, with the inner reason as its cause", async () => {
    await assert.rejects(
      () =>
        projectRequestBody(
          framed([
            "Content-Type: multipart/mixed; boundary=in\r\n\r\n",
            "--in\r\nContent-Type: text/plain\r\n\r\na\r\n--in\r\nContent-Type: text/plain\r\n\r\nb\r\n--in--",
          ]),
          nestedBody,
        ),
      (error: unknown) => {
        assert.ok(error instanceof OastsHandlerError);
        assert.equal(error.code, "multipart-decode");
        assert.ok(error.cause instanceof TypeError);
        assert.equal(
          error.cause.message,
          "multipart part 0 is not the nested multipart body its Encoding Object declares",
        );
        assert.ok(error.cause.cause instanceof TypeError);
        assert.equal(
          error.cause.cause.message,
          "positional multipart body takes at most 1 parts, got 2",
        );
        return true;
      },
    );
  });

  test("a descriptor that carries no parts", async () => {
    const media = {
      media: "multipart/mixed",
      kind: "multipart-positional",
      sourcePointer: SOURCE,
    } as const;
    await refused(
      framed(json),
      { required: true, discriminated: false, sourcePointer: SOURCE, media: [media] },
      /^positional multipart descriptor has no parts$/u,
    );
  });
});
