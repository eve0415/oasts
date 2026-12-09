import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { decodeMultipartStream, encodeMultipartStream, type MultipartPart } from "../serialize.ts";
import {
  createTransport,
  discriminatedBody,
  execute,
  jsonBody,
  multipartStreamBody,
  positionalMultipartBody,
  type MultipartStreamEncoder,
  type OperationDescriptor,
  type PositionalPartPlan,
  type SerializedBody,
} from "../transport.ts";
import {
  DEFAULT_SLOT,
  MULTIPART_STREAM_DEFAULT_LIMIT,
  MULTIPART_STREAM_ENCODE_VECTORS,
  type MultipartStreamEncodeVector,
} from "./vectors-multipart-stream.ts";

const ENCODER = new TextEncoder();
const DECODER = new TextDecoder();
const NOT_YET_ASSIGNED = (): void => {};
const NEVER_SETTLES = new Promise<never>(() => {});
// A teardown that waits on a cancel which never settles fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;

const BINARY_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "binary",
  contentType: { kind: "fixed", value: "image/jpeg" },
} as const satisfies PositionalPartPlan;

const JSON_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "json",
  contentType: { kind: "fixed", value: "application/json" },
} as const satisfies PositionalPartPlan;

const BYTE_RANGE_PART = {
  naming: { kind: "unnamed" },
  wrapper: true,
  headers: [{ name: "Content-Range", required: true }],
  payload: "binary",
  contentType: { kind: "fixed", value: "video/mp4" },
} as const satisfies PositionalPartPlan;

function rawJson(text: string): unknown {
  const make = JSON.rawJSON;
  assert.ok(make !== undefined);
  return make(text);
}

/** The stream encoder under a fixed boundary, whatever boundary the wrapper drew. */
function fixedBoundary(boundary: string): MultipartStreamEncoder {
  return (parts) => encodeMultipartStream(parts, boundary);
}

function streamOf(serialized: SerializedBody): ReadableStream<Uint8Array> {
  assert.ok(serialized.body instanceof ReadableStream);
  return serialized.body;
}

async function bytesOf(stream: ReadableStream<Uint8Array>): Promise<Uint8Array> {
  const chunks: Uint8Array[] = [];
  for await (const chunk of stream) {
    chunks.push(chunk);
  }
  const all = new Uint8Array(chunks.reduce((length, chunk) => length + chunk.length, 0));
  let offset = 0;
  for (const chunk of chunks) {
    all.set(chunk, offset);
    offset += chunk.length;
  }
  return all;
}

async function textOf(stream: ReadableStream<Uint8Array>): Promise<string> {
  return DECODER.decode(await bytesOf(stream));
}

async function* fromArray<T>(values: readonly T[]): AsyncGenerator<T> {
  yield* values;
}

/** The vector's parts as a synchronous and as an asynchronous source. */
function sources(
  vector: MultipartStreamEncodeVector,
): readonly (readonly [string, Iterable<unknown> | AsyncIterable<unknown>])[] {
  return [
    ["an iterable", vector.parts],
    ["an async iterable", fromArray(vector.parts)],
  ];
}

type Observed = {
  readonly source: AsyncIterable<unknown>;
  readonly nexts: () => number;
  readonly returns: () => number;
};

// A source that counts the items taken from it and the times it is closed.
function observed(values: readonly unknown[]): Observed {
  let nexts = 0;
  let returns = 0;
  const iterator: AsyncIterator<unknown> = {
    async next() {
      nexts += 1;
      return nexts > values.length
        ? { done: true, value: undefined }
        : { done: false, value: values[nexts - 1] };
    },
    async return() {
      returns += 1;
      return { done: true, value: undefined };
    },
  };
  return {
    source: { [Symbol.asyncIterator]: () => iterator },
    nexts: () => nexts,
    returns: () => returns,
  };
}

function boundaryOf(contentType: string | null): string {
  const match = /; boundary=(.*)$/u.exec(contentType ?? "");
  assert.ok(match !== null, `no boundary in ${String(contentType)}`);
  return match[1] ?? "";
}

describe("the multipart stream encode vectors", () => {
  for (const vector of MULTIPART_STREAM_ENCODE_VECTORS) {
    for (const [label, parts] of sources(vector)) {
      test(`${vector.description} (${label})`, async () => {
        const serialized = await multipartStreamBody(
          "multipart/mixed",
          vector.part,
          fixedBoundary(vector.boundary),
        )(parts);
        const body = streamOf(serialized);
        if (vector.outcome.kind === "bytes") {
          assert.equal(await textOf(body), vector.outcome.text);
        } else {
          await assert.rejects(textOf(body), vector.outcome.message);
        }
      });
    }
  }

  // The buffered positional encoder draws its boundary from the parts, so the stream encoder is given that same boundary and must write the same bytes.
  for (const vector of MULTIPART_STREAM_ENCODE_VECTORS) {
    if (vector.outcome.kind !== "bytes") {
      continue;
    }
    test(`${vector.description} matches the buffered positional encoder's bytes`, async () => {
      const buffered = await positionalMultipartBody(
        { prefix: [], rest: vector.part, required: 0 },
        "multipart/mixed",
      )(vector.parts);
      assert.ok(buffered.body instanceof Uint8Array);
      const boundary = boundaryOf(buffered.contentType);
      const streamed = await multipartStreamBody(
        "multipart/mixed",
        vector.part,
        fixedBoundary(boundary),
      )(vector.parts);
      assert.deepEqual(await bytesOf(streamOf(streamed)), buffered.body);
    });
  }
});

describe("multipartStreamBody", () => {
  test("draws a random oxb- boundary of 32 hex digits, frames under it and sends it in the Content-Type", async () => {
    let given = "";
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      JSON_PART,
      (parts, boundary) => {
        given = boundary;
        return encodeMultipartStream(parts, boundary);
      },
    )([1]);
    assert.match(given, /^oxb-[0-9a-f]{32}$/u);
    assert.equal(serialized.contentType, `multipart/mixed; boundary=${given}`);
    assert.equal(
      await textOf(streamOf(serialized)),
      `--${given}\r\nContent-Type: application/json\r\n\r\n1\r\n--${given}--`,
    );
  });

  test("draws a different boundary for every body", async () => {
    const encode = multipartStreamBody("multipart/mixed", JSON_PART, encodeMultipartStream);
    const first = boundaryOf((await encode([1])).contentType);
    const second = boundaryOf((await encode([1])).contentType);
    assert.notEqual(first, second);
  });

  test("pairs the body with duplex and keeps the declared media type's other parameters", async () => {
    const serialized = await multipartStreamBody(
      'multipart/related; type="text/html"',
      JSON_PART,
      encodeMultipartStream,
    )([1]);
    assert.equal(serialized.duplex, "half");
    assert.match(
      serialized.contentType ?? "",
      /^multipart\/related; type="text\/html"; boundary=oxb-[0-9a-f]{32}$/u,
    );
  });

  test("sends the selected media type with its own boundary in place of a declared one", async () => {
    const encode = discriminatedBody([
      ["application/json", jsonBody("application/json")],
      ["multipart/*", multipartStreamBody("multipart/mixed", JSON_PART, encodeMultipartStream)],
    ]);
    const serialized = await encode({
      contentType: "multipart/related; boundary=declared",
      body: [1],
    });
    const boundary = boundaryOf(serialized.contentType);
    assert.match(boundary, /^oxb-[0-9a-f]{32}$/u);
    assert.equal(serialized.contentType, `multipart/related; boundary=${boundary}`);
    assert.equal(serialized.duplex, "half");
    assert.ok(serialized.release !== undefined);
    assert.equal(
      await textOf(streamOf(serialized)),
      `--${boundary}\r\nContent-Type: application/json\r\n\r\n1\r\n--${boundary}--`,
    );
  });

  test("takes no part from the source until the body is read, then one part per read", async () => {
    const source = observed([ENCODER.encode("a"), new Blob(["b"])]);
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      BINARY_PART,
      fixedBoundary("frame"),
    )(source.source);
    assert.equal(source.nexts(), 0);
    const reader = streamOf(serialized).getReader();
    const first = await reader.read();
    assert.equal(source.nexts(), 1);
    assert.equal(
      DECODER.decode(first.value),
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame",
    );
    const second = await reader.read();
    assert.equal(source.nexts(), 2);
    assert.equal(DECODER.decode(second.value), "\r\nContent-Type: image/jpeg\r\n\r\nb\r\n--frame");
    const last = await reader.read();
    assert.equal(DECODER.decode(last.value), "--");
    assert.deepEqual(await reader.read(), { done: true, value: undefined });
  });

  test("a part goes out with the delimiter that ends it, before the source yields the next part", async () => {
    let taken = 0;
    const source: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: async () => {
          taken += 1;
          return taken === 1 ? { done: false, value: ENCODER.encode("a") } : NEVER_SETTLES;
        },
      }),
    };
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      BINARY_PART,
      fixedBoundary("frame"),
    )(source);
    const reader = streamOf(serialized).getReader();
    const first = await reader.read();
    assert.equal(
      DECODER.decode(first.value),
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame",
    );
    assert.equal(taken, 1);
    await reader.cancel();
  });

  test("a refused part leaves the delimiter ending the part before it on the wire", async () => {
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      BYTE_RANGE_PART,
      fixedBoundary("frame"),
    )([
      { body: ENCODER.encode("a"), headers: { "Content-Range": "bytes 0-0/2" } },
      { body: ENCODER.encode("b"), headers: {} },
    ]);
    const reader = streamOf(serialized).getReader();
    const first = await reader.read();
    assert.equal(
      DECODER.decode(first.value),
      "--frame\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-0/2\r\n\r\na\r\n--frame",
    );
    await assert.rejects(reader.read(), /part 1 is missing required header Content-Range/u);
  });

  test("cancelling the body closes the source, even while a part is still awaited", async () => {
    let reason: unknown = NOT_YET_ASSIGNED;
    const source: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: () => NEVER_SETTLES,
        return: async (given?: unknown) => {
          reason = given;
          return { done: true, value: undefined };
        },
      }),
    };
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      JSON_PART,
      fixedBoundary("frame"),
    )(source);
    const reader = streamOf(serialized).getReader();
    const pending = reader.read();
    await reader.cancel("stop");
    assert.equal(reason, "stop");
    assert.deepEqual(await pending, { done: true, value: undefined });
  });

  test("release closes a source that was never read", async () => {
    const source = observed([1]);
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      JSON_PART,
      fixedBoundary("frame"),
    )(source.source);
    assert.ok(serialized.release !== undefined);
    serialized.release();
    assert.equal(source.returns(), 1);
    assert.equal(source.nexts(), 0);
  });

  for (const [label, parts, plan, message] of [
    [
      "a part missing its required header",
      [{ body: ENCODER.encode("abcd"), headers: {} }],
      BYTE_RANGE_PART,
      /missing required header Content-Range/u,
    ],
    [
      "a second part missing its required header",
      [
        { body: ENCODER.encode("abcd"), headers: { "Content-Range": "bytes 0-3/8" } },
        { body: ENCODER.encode("efgh"), headers: {} },
      ],
      BYTE_RANGE_PART,
      /^TypeError: multipart stream part 1 is missing required header Content-Range$/u,
    ],
    [
      "a part whose header is a raw JSON value",
      [{ body: ENCODER.encode("abcd"), headers: { "Content-Range": rawJson("9007199254740993") } }],
      BYTE_RANGE_PART,
      /^TypeError: multipart stream part 0 header Content-Range must be a string, number, boolean or bigint$/u,
    ],
    ["a null part", [null], JSON_PART, /cannot be null/u],
    [
      "a part whose header value has an LF",
      [{ body: ENCODER.encode("abcd"), headers: { "Content-Range": "a\nb" } }],
      BYTE_RANGE_PART,
      /control character/u,
    ],
    [
      "a part carrying the boundary",
      ["xframey"],
      JSON_PART,
      /part 0 carries the boundary "frame"/u,
    ],
    [
      "a second part carrying the boundary",
      [1, "--frame"],
      JSON_PART,
      /part 1 carries the boundary "frame"/u,
    ],
  ] as const) {
    test(`${label} errors the body and closes the source once`, async () => {
      const source = observed(parts);
      const serialized = await multipartStreamBody(
        "multipart/mixed",
        plan,
        fixedBoundary("frame"),
      )(source.source);
      await assert.rejects(textOf(streamOf(serialized)), message);
      assert.equal(source.returns(), 1);
    });
  }

  test("a refused part errors the body even when closing the source fails", async () => {
    const source: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: async () => ({ done: false, value: null }),
        return: () => Promise.reject(new Error("cleanup failed")),
      }),
    };
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      JSON_PART,
      fixedBoundary("frame"),
    )(source);
    await assert.rejects(textOf(streamOf(serialized)), /cannot be null/u);
  });

  test("an empty source errors the body, since a multipart body needs a part", async () => {
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      JSON_PART,
      fixedBoundary("frame"),
    )([]);
    await assert.rejects(
      textOf(streamOf(serialized)),
      /no parts to send, and a multipart body needs at least one/u,
    );
  });

  test("a part sent under a range that matches a multipart type names the boundary of its body", async () => {
    const ranged = {
      naming: { kind: "unnamed" },
      wrapper: true,
      payload: "text",
      contentType: { kind: "selected", admitted: ["text/plain", "multipart/*"] },
      payloads: ["text", "text"],
    } as const satisfies PositionalPartPlan;
    const send = async (contentType: string) =>
      textOf(
        streamOf(
          await multipartStreamBody(
            "multipart/mixed",
            ranged,
            fixedBoundary("frame"),
          )([{ body: "--in--", contentType }]),
        ),
      );
    assert.equal(
      await send("multipart/related; boundary=in"),
      "--frame\r\nContent-Type: multipart/related; boundary=in\r\n\r\n--in--\r\n--frame--",
    );
    assert.equal(
      await send("text/plain"),
      "--frame\r\nContent-Type: text/plain\r\n\r\n--in--\r\n--frame--",
    );
    for (const contentType of ["multipart/related", 'multipart/related; boundary="a@b"']) {
      await assert.rejects(
        send(contentType),
        new TypeError("contentType must name a valid boundary of the multipart body it carries"),
        contentType,
      );
    }
  });

  for (const [label, input] of [
    ["a string", "--frame--"],
    ["null", null],
    ["a plain object", { body: 1 }],
  ] as const) {
    test(`${label} is refused`, () => {
      assert.throws(
        () => multipartStreamBody("multipart/mixed", JSON_PART, encodeMultipartStream)(input),
        /^TypeError: multipart stream body must be an iterable of parts$/u,
      );
    });
  }
});

// The transport always hands the encoder a closable iterator; a source of the caller's own may have no `return` at all.
function withoutReturn(parts: readonly MultipartPart[]): AsyncIterable<MultipartPart> {
  let index = 0;
  return {
    [Symbol.asyncIterator]: () => ({
      next: async () => {
        index += 1;
        return index > parts.length
          ? { done: true, value: undefined }
          : { done: false, value: parts[index - 1] ?? { payload: new Uint8Array() } };
      },
    }),
  };
}

describe("encodeMultipartStream", () => {
  test("frames a source with no return method", async () => {
    const body = encodeMultipartStream(withoutReturn([{ payload: ENCODER.encode("a") }]), "frame");
    assert.equal(await textOf(body), "--frame\r\n\r\na\r\n--frame--");
  });

  test("cancels a source with no return method", async () => {
    const body = encodeMultipartStream(withoutReturn([{ payload: ENCODER.encode("a") }]), "frame");
    await body.cancel("stop");
  });

  test("errors on a colliding part of a source with no return method", async () => {
    const body = encodeMultipartStream(
      withoutReturn([{ payload: ENCODER.encode("frame") }]),
      "frame",
    );
    await assert.rejects(textOf(body), /part 0 carries the boundary/u);
  });

  test("keeps the collision as the failure when the source's return throws synchronously", async () => {
    const source: AsyncIterable<MultipartPart> = {
      [Symbol.asyncIterator]: () => ({
        next: async () => ({ done: false, value: { payload: ENCODER.encode("frame") } }),
        return: () => {
          throw new Error("cleanup failed");
        },
      }),
    };
    await assert.rejects(
      textOf(encodeMultipartStream(source, "frame")),
      /part 0 carries the boundary/u,
    );
  });
});

describe("a streamed multipart request body sent through the transport", () => {
  const NO_CONTENT = {
    match: "204",
    kind: "exact",
    status: 204,
    bodyless: true,
    media: [],
    hasContentTypeDiscriminant: false,
  } as const;

  function upload(plan: PositionalPartPlan): OperationDescriptor {
    return {
      operationId: "upload",
      method: "POST",
      path: [[{ kind: "literal", text: "/images" }]],
      params: [],
      body: multipartStreamBody("multipart/mixed", plan, encodeMultipartStream),
      accept: null,
      credentialHeaders: [],
      security: null,
      responses: [NO_CONTENT],
      baseUrl: { kind: "literal", value: "https://example.com/api" },
      fetchDefaults: {},
    };
  }

  test("is read by fetch and decodes part by part under the Content-Type it was sent with", async () => {
    const received: unknown[] = [];
    const result = await execute(
      createTransport({
        fetch: async (request: Request) => {
          assert.ok(request.body !== null);
          const contentType = request.headers.get("content-type") ?? "";
          const parts = decodeMultipartStream(
            request.body,
            new AbortController().signal,
            [["boundary", boundaryOf(contentType)]],
            { slot: DEFAULT_SLOT, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
            null,
          );
          for await (const part of parts) {
            received.push(part);
          }
          return new Response(null, { status: 204 });
        },
      }),
      upload(BINARY_PART),
      { body: fromArray([ENCODER.encode("JPEG1"), new Blob(["JPEG2"])]) },
    );
    assert.equal(result.ok, true);
    assert.deepEqual(received, [ENCODER.encode("JPEG1"), ENCODER.encode("JPEG2")]);
  });

  test("that fails mid-stream surfaces as a network failure", async () => {
    const result = await execute(
      createTransport({
        fetch: async (request: Request) => {
          assert.ok(request.body !== null);
          await bytesOf(request.body);
          return new Response(null, { status: 204 });
        },
      }),
      upload(BYTE_RANGE_PART),
      { body: [{ body: ENCODER.encode("abcd"), headers: {} }] },
    );
    assert.ok("outcome" in result && result.outcome === "network");
  });
});

/** The form-data stream body a source frames under the boundary `frame`, as text. */
async function sentText(
  plan: PositionalPartPlan,
  parts: Iterable<unknown> | AsyncIterable<unknown>,
): Promise<string> {
  const serialized = await multipartStreamBody(
    "multipart/form-data",
    plan,
    fixedBoundary("frame"),
  )(parts);
  return textOf(streamOf(serialized));
}

// OpenAPI 3.2.1 section 4.14.5.3: each item of a `multipart/form-data` stream is an object with one property, whose name populates the part's Content-Disposition name.
describe("a streamed multipart/form-data request body", () => {
  const NOTE_PART = {
    naming: { kind: "named", name: "note" },
    wrapper: false,
    payload: "text",
    contentType: { kind: "fixed", value: "text/plain" },
  } as const satisfies PositionalPartPlan;

  const CALLER_PART = {
    naming: { kind: "caller" },
    wrapper: false,
    payload: "text",
    contentType: { kind: "fixed", value: "text/plain" },
  } as const satisfies PositionalPartPlan;

  const FILE_PART = {
    naming: { kind: "named", name: "file" },
    wrapper: false,
    payload: "binary",
    contentType: { kind: "fixed", value: "image/png" },
    filename: true,
  } as const satisfies PositionalPartPlan;

  for (const [label, parts] of [
    ["an iterable", [{ note: "a" }, { note: "b" }]],
    ["an async iterable", fromArray([{ note: "a" }, { note: "b" }])],
  ] as const) {
    test(`names each part after its item's one property, from ${label}`, async () => {
      assert.equal(
        await sentText(NOTE_PART, parts),
        '--frame\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\na\r\n' +
          '--frame\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\nb\r\n--frame--',
      );
    });
  }

  test("names each part of a caller-named item after that item's one member", async () => {
    assert.equal(
      await sentText(CALLER_PART, [{ first: "x" }, { second: "y" }]),
      '--frame\r\nContent-Disposition: form-data; name="first"\r\nContent-Type: text/plain\r\n\r\nx\r\n' +
        '--frame\r\nContent-Disposition: form-data; name="second"\r\nContent-Type: text/plain\r\n\r\ny\r\n--frame--',
    );
  });

  test("gives a file part its file name, as a part named by form data does", async () => {
    assert.equal(
      await sentText(FILE_PART, [{ file: new File(["PNG"], "p.png") }]),
      '--frame\r\nContent-Disposition: form-data; name="file"; filename="p.png"\r\nContent-Type: image/png\r\n\r\nPNG\r\n--frame--',
    );
  });

  test("names a file part of a bare Blob blob", async () => {
    assert.equal(
      await sentText(FILE_PART, [{ file: new Blob(["PNG"]) }]),
      '--frame\r\nContent-Disposition: form-data; name="file"; filename="blob"\r\nContent-Type: image/png\r\n\r\nPNG\r\n--frame--',
    );
  });

  test("matches the buffered encoder of array-modelled form data, part for part", async () => {
    const parts = [{ note: "a" }, { note: "b" }];
    const buffered = await positionalMultipartBody(
      { prefix: [], rest: NOTE_PART, required: 0 },
      "multipart/form-data",
    )(parts);
    assert.ok(buffered.body instanceof Uint8Array);
    const streamed = await multipartStreamBody(
      "multipart/form-data",
      NOTE_PART,
      fixedBoundary(boundaryOf(buffered.contentType)),
    )(parts);
    assert.deepEqual(await bytesOf(streamOf(streamed)), buffered.body);
  });

  for (const [label, plan, parts, message] of [
    [
      "a second item named after another property",
      NOTE_PART,
      [{ note: "a" }, { other: "b" }],
      'multipart stream part 1 must be named "note", not "other"',
    ],
    [
      "a second caller-named item with two members",
      CALLER_PART,
      [{ first: "x" }, { second: "y", third: "z" }],
      "multipart stream part 1 must have exactly one member, which names the part; it has 2",
    ],
    [
      "an item that is no object",
      NOTE_PART,
      ["a"],
      "multipart stream part 0 must be an object with one member, which names the part",
    ],
  ] as const) {
    test(`${label} errors the body and closes the source once`, async () => {
      const source = observed(parts);
      const serialized = await multipartStreamBody(
        "multipart/form-data",
        plan,
        fixedBoundary("frame"),
      )(source.source);
      await assert.rejects(textOf(streamOf(serialized)), { message });
      assert.equal(source.returns(), 1);
    });
  }

  test("is read back part by part by the stream decoder of the same form data", async () => {
    const serialized = await multipartStreamBody(
      "multipart/form-data",
      NOTE_PART,
      fixedBoundary("frame"),
    )([{ note: "a" }, { note: "b" }]);
    const received: unknown[] = [];
    for await (const part of decodeMultipartStream(
      streamOf(serialized),
      new AbortController().signal,
      [["boundary", "frame"]],
      {
        slot: { payload: "text", naming: { kind: "named", name: "note" } },
        limit: MULTIPART_STREAM_DEFAULT_LIMIT,
      },
      null,
    )) {
      received.push(part);
    }
    assert.deepEqual(received, [{ note: "a" }, { note: "b" }]);
  });
});

type PulledStream = {
  readonly stream: ReadableStream<unknown>;
  readonly pulls: () => number;
  readonly cancelled: () => readonly unknown[];
};

// A stream that enqueues one of `values` per pull and none ahead of a read, then errors with `failure` if one is given, or closes.
function pulled(values: readonly unknown[], failure?: Error): PulledStream {
  let pulls = 0;
  const cancelled: unknown[] = [];
  const stream = new ReadableStream<unknown>(
    {
      pull(controller) {
        pulls += 1;
        if (pulls <= values.length) {
          controller.enqueue(values[pulls - 1]);
        } else if (failure === undefined) {
          controller.close();
        } else {
          controller.error(failure);
        }
      },
      cancel(reason) {
        cancelled.push(reason);
      },
    },
    { highWaterMark: 0 },
  );
  return { stream, pulls: () => pulls, cancelled: () => cancelled };
}

describe("a ReadableStream of parts as a streamed multipart request body", () => {
  test("frames each chunk as one part, with the bytes the same parts give as an iterable", async () => {
    const expected =
      '--frame\r\nContent-Type: application/json\r\n\r\n{"a":1}\r\n--frame\r\nContent-Type: application/json\r\n\r\n"two"\r\n--frame--';
    const encode = multipartStreamBody("multipart/mixed", JSON_PART, fixedBoundary("frame"));
    const fromStream = await encode(pulled([{ a: 1 }, "two"]).stream);
    assert.equal(await textOf(streamOf(fromStream)), expected);
    const fromIterable = await encode([{ a: 1 }, "two"]);
    assert.equal(await textOf(streamOf(fromIterable)), expected);
  });

  test("reads no chunk before the body is read, and one per read", async () => {
    const { stream, pulls } = pulled([ENCODER.encode("a"), ENCODER.encode("b")]);
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      BINARY_PART,
      fixedBoundary("frame"),
    )(stream);
    const reader = streamOf(serialized).getReader();
    await Promise.resolve();
    assert.equal(pulls(), 0);
    const first = await reader.read();
    assert.equal(
      DECODER.decode(first.value),
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame",
    );
    assert.equal(pulls(), 1);
    const second = await reader.read();
    assert.equal(DECODER.decode(second.value), "\r\nContent-Type: image/jpeg\r\n\r\nb\r\n--frame");
    assert.equal(pulls(), 2);
  });

  test("cancelling the body cancels the stream with the reason", async () => {
    const { stream, cancelled } = pulled([ENCODER.encode("a"), ENCODER.encode("b")]);
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      BINARY_PART,
      fixedBoundary("frame"),
    )(stream);
    const reader = streamOf(serialized).getReader();
    await reader.read();
    await reader.cancel("gone");
    assert.deepEqual(cancelled(), ["gone"]);
  });

  test("a stream that errors errors the body after the parts before it", async () => {
    const { stream } = pulled([ENCODER.encode("a")], new Error("camera gone"));
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      BINARY_PART,
      fixedBoundary("frame"),
    )(stream);
    const reader = streamOf(serialized).getReader();
    assert.equal(
      DECODER.decode((await reader.read()).value),
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame",
    );
    await assert.rejects(reader.read(), /camera gone/u);
  });

  test("cancelling the body of a stream that already errored settles without a stray rejection", async () => {
    const stream = new ReadableStream<unknown>({
      start(controller) {
        controller.error(new Error("camera gone"));
      },
    });
    const serialized = await multipartStreamBody(
      "multipart/mixed",
      BINARY_PART,
      fixedBoundary("frame"),
    )(stream);
    assert.equal(await streamOf(serialized).cancel("stop"), undefined);
    // Cancelling an errored stream rejects with its error, which nothing waits on, so it would surface as an unhandled rejection by the next macrotask.
    await new Promise((resolve) => setImmediate(resolve));
  });

  test(
    "a refused part errors the body even where cancelling a teed stream's branch never settles",
    NEVER_HANGS,
    async () => {
      // A caller that keeps a branch of its own stream and passes the other: cancelling the passed branch settles only once the kept one, never read here, is cancelled too.
      const { stream, cancelled } = pulled([
        ENCODER.encode("a"),
        null,
        ENCODER.encode("c"),
        ENCODER.encode("d"),
      ]);
      const [passed, kept] = stream.tee();
      const serialized = await multipartStreamBody(
        "multipart/mixed",
        BINARY_PART,
        fixedBoundary("frame"),
      )(passed);
      const reader = streamOf(serialized).getReader();
      assert.equal(
        DECODER.decode((await reader.read()).value),
        "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame",
      );
      await assert.rejects(reader.read(), /^TypeError: multipart stream part 1 cannot be null$/u);
      assert.deepEqual(cancelled(), []);
      // The stream is cancelled once both branches are, with both reasons: the refusal for the passed branch, then this one.
      await kept.cancel("done");
      assert.deepEqual(cancelled(), [
        [new TypeError("multipart stream part 1 cannot be null"), "done"],
      ]);
    },
  );
});
