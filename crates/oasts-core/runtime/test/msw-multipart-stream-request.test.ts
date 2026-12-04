import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  createMultipartBodyFramer,
  decodeMultipartStreamBody,
  multipartStreamPartHeaders,
  projectRequestBody,
  splitMultipartBody,
  type MultipartStreamPartDescriptor,
  type RequestBodyDescriptor,
} from "../msw-project.ts";
import { OastsHandlerError } from "../msw-runtime.ts";
import { encodeMultipartStream } from "../serialize.ts";
import { multipartStreamBody, type PositionalPartPlan } from "../transport.ts";
import {
  MULTIPART_STREAM_DECODE_VECTORS,
  MULTIPART_STREAM_DEFAULT_LIMIT,
  MULTIPART_STREAM_INCREMENTAL,
  type MultipartStreamDecodeVector,
} from "./vectors-multipart-stream.ts";
import { PART_HEADER_VECTORS, type PartHeaderVector } from "./vectors-part-headers.ts";

const ENCODER = new TextEncoder();
const COMPLETED = Symbol("completed");
const NEVER_SETTLES = new Promise<never>(() => {});
// The bodies these tests read never end, so an implementation that reads past what it needs fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;
const GATE_NOT_SET = (): void => {};
const SOURCE = { logicalSourceId: "openapi.yaml", jsonPointer: "/paths/~1upload/post" } as const;
const BODY_SOURCE = {
  logicalSourceId: "openapi.yaml",
  jsonPointer: "/paths/~1upload/post/requestBody",
} as const;
// The messages of the part-header reader, which a vector's `cause` names when the reader refuses a part.
const HEADER_READER_MESSAGES: readonly string[] = [
  "multipart part has no header terminator",
  "multipart part header field is malformed",
];

const IMAGE_PART = {
  naming: { kind: "unnamed" },
  payload: "binary",
  contentType: { kind: "fixed", value: "image/jpeg" },
} as const satisfies MultipartStreamPartDescriptor;

const BYTE_RANGE_PART = {
  naming: { kind: "unnamed" },
  payload: "binary",
  contentType: { kind: "fixed", value: "video/mp4" },
  headers: [
    { name: "Content-Range", required: true },
    { name: "X-Note", required: false },
  ],
} as const satisfies MultipartStreamPartDescriptor;

const NOTE_PART = {
  naming: { kind: "named", name: "note" },
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
} as const satisfies MultipartStreamPartDescriptor;

function bytesOf(chunks: readonly (readonly number[])[]): number[] {
  return chunks.flatMap((chunk) => [...chunk]);
}

/** The given chunking, the whole body, a split at every byte offset and one-byte chunks. */
function chunkingsOf(own: readonly (readonly number[])[]): (readonly (readonly number[])[])[] {
  const all = bytesOf(own);
  const replays: (readonly (readonly number[])[])[] = [own, [all], all.map((byte) => [byte])];
  for (let offset = 1; offset < all.length; offset += 1) {
    replays.push([all.slice(0, offset), all.slice(offset)]);
  }
  return replays;
}

function bodyOf(chunks: readonly (readonly number[])[]): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(Uint8Array.from(chunk));
      }
      controller.close();
    },
  });
}

type Framed = {
  readonly encapsulations: readonly Uint8Array[];
  readonly error: unknown;
  readonly closed: boolean;
};

function frame(
  vector: MultipartStreamDecodeVector,
  chunks: readonly (readonly number[])[],
): Framed {
  const framer = createMultipartBodyFramer(
    vector.boundary,
    vector.limit ?? MULTIPART_STREAM_DEFAULT_LIMIT,
  );
  const encapsulations: Uint8Array[] = [];
  try {
    for (const chunk of chunks) {
      encapsulations.push(...framer.push(Uint8Array.from(chunk)));
    }
    encapsulations.push(...framer.finish());
  } catch (error: unknown) {
    return { encapsulations, error, closed: framer.closed };
  }
  return { encapsulations, error: COMPLETED, closed: framer.closed };
}

function assertMessage(actual: unknown, expected: string | RegExp, label: string): void {
  assert.ok(actual instanceof TypeError, `${label}: ${String(actual)}`);
  if (typeof expected === "string") {
    assert.equal(actual.message, expected, label);
  } else {
    assert.match(actual.message, expected, label);
  }
}

function headersOf(encapsulation: Uint8Array): {
  readonly headers: readonly (readonly [string, string])[];
  readonly body: readonly number[];
} {
  const { headers, body } = multipartStreamPartHeaders(encapsulation);
  return { headers: [...headers], body: [...body] };
}

describe("the MSW streamed multipart framer and part-header reader against the shared decode vectors", () => {
  for (const vector of MULTIPART_STREAM_DECODE_VECTORS) {
    test(`${vector.cite}: ${vector.description}`, () => {
      const { outcome } = vector;
      const own = [...vector.chunks, ...(vector.unread ?? [])];
      const reference = frame(vector, own);
      for (const chunks of chunkingsOf(own)) {
        const label = `chunks ${JSON.stringify(chunks.map((chunk) => chunk.length))}`;
        assert.deepEqual(frame(vector, chunks), reference, label);
      }
      // The buffered splitter takes the whole body and frames it as the client's buffered splitter does; it has no bounds, so a vector refused only by a bound is the streamed framer's alone.
      const split = () => splitMultipartBody(Uint8Array.from(bytesOf(own)), vector.boundary);
      if (outcome.kind === "parts") {
        assert.equal(reference.error, COMPLETED);
        assert.equal(reference.closed, true);
        assert.deepEqual(reference.encapsulations.map(headersOf), outcome.parts);
        assert.deepEqual(split().map(headersOf), outcome.parts, "buffered splitter");
        return;
      }
      if (outcome.kind === "framing-error") {
        assert.equal(reference.encapsulations.length, outcome.partsYielded);
        assertMessage(reference.error, outcome.message, "framing error");
        if (typeof outcome.message === "string") {
          assert.throws(
            split,
            { name: "TypeError", message: outcome.message },
            "buffered splitter",
          );
        }
        return;
      }
      // A part that fails to decode is framed whole; only a part-header failure is the reader's.
      const failing = reference.encapsulations[outcome.partsYielded];
      assert.ok(failing !== undefined);
      for (const encapsulation of reference.encapsulations.slice(0, outcome.partsYielded)) {
        headersOf(encapsulation);
      }
      if (outcome.cause !== undefined && HEADER_READER_MESSAGES.includes(outcome.cause)) {
        assert.throws(() => headersOf(failing), { name: "TypeError", message: outcome.cause });
      } else {
        headersOf(failing);
      }
    });
  }
});

type Replay = { readonly items: unknown[]; readonly rejection: unknown };

async function replay(
  chunks: readonly (readonly number[])[],
  part: MultipartStreamPartDescriptor,
  limit = MULTIPART_STREAM_DEFAULT_LIMIT,
): Promise<Replay> {
  const items: unknown[] = [];
  try {
    for await (const item of decodeMultipartStreamBody(
      bodyOf(chunks),
      "frame",
      { part, limit },
      BODY_SOURCE,
    )) {
      items.push(item);
    }
  } catch (error: unknown) {
    return { items, rejection: error };
  }
  return { items, rejection: COMPLETED };
}

function assertHandlerError(actual: unknown, index: number, message: string, label: string): void {
  assert.ok(actual instanceof OastsHandlerError, `${label}: ${String(actual)}`);
  assert.equal(actual.code, "multipart-decode", label);
  assert.deepEqual(actual.applicationPath, ["body", index], label);
  assert.deepEqual(actual.sourcePointer, BODY_SOURCE, label);
  assert.ok(actual.cause instanceof TypeError, label);
  assert.equal(actual.cause.message, message, label);
}

const u8 = (text: string): number[] => [...ENCODER.encode(text)];

type DecodeCase = {
  readonly description: string;
  readonly chunks: readonly (readonly number[])[];
  readonly part: MultipartStreamPartDescriptor;
  readonly limit?: number;
  readonly items: readonly unknown[];
  readonly failure?: { readonly index: number; readonly message: string };
};

// OpenAPI 3.2.1 sections 4.15.4.8 and 4.15.4.9 as requests, and array-modelled form data (section 4.14.5.3); every expected value is written by hand.
const DECODE_CASES: readonly DecodeCase[] = [
  {
    description: "images, each part its bytes, with a preamble, padding and an epilogue",
    chunks: [
      u8("preamble\r\n--frame \t\r\nContent-Type: image/jpeg\r\n\r\nJPEG1\r\n--fr"),
      u8("ame\nContent-Type: image/jpeg\n\nJPEG22\n--frame--epilogue"),
    ],
    part: IMAGE_PART,
    items: [ENCODER.encode("JPEG1"), ENCODER.encode("JPEG22")],
  },
  {
    description:
      "byte ranges, each its bytes and its declared headers as received, whatever their case",
    chunks: [
      u8(
        "--frame\r\nContent-Type: video/mp4\r\ncontent-range: bytes 0-3/8\r\nX-Other: 1\r\n\r\nabcd\r\n--frame\r\nContent-Type: video/mp4\r\nContent-Range:  bytes 4-7/8 \r\nX-Note: last\r\n\r\nefgh\r\n--frame--",
      ),
    ],
    part: BYTE_RANGE_PART,
    items: [
      { body: ENCODER.encode("abcd"), headers: { "Content-Range": "bytes 0-3/8" } },
      {
        body: ENCODER.encode("efgh"),
        headers: { "Content-Range": "bytes 4-7/8", "X-Note": "last" },
      },
    ],
  },
  {
    description: "a byte range without its required Content-Range fails the stream at its index",
    chunks: [
      u8(
        "--frame\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-3/8\r\n\r\nabcd\r\n--frame\r\nContent-Type: video/mp4\r\n\r\nefgh\r\n--frame--",
      ),
    ],
    part: BYTE_RANGE_PART,
    items: [{ body: ENCODER.encode("abcd"), headers: { "Content-Range": "bytes 0-3/8" } }],
    failure: {
      index: 1,
      message: "multipart part 1 has no Content-Range header, which its Encoding Object requires",
    },
  },
  {
    description: "a part under another media type fails the stream at its index",
    chunks: [u8("--frame\r\nContent-Type: image/png\r\n\r\nPNG\r\n--frame--")],
    part: IMAGE_PART,
    items: [],
    failure: { index: 0, message: "multipart part 0 has the wrong Content-Type" },
  },
  {
    description:
      "form-data parts, each the one-member object its name keys, decoded as UTF-8 text across chunks",
    chunks: [
      [
        ...u8(
          '--frame\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\ncaf',
        ),
        0xc3,
      ],
      [
        0xa9,
        ...u8(
          "\r\n--frame\r\nContent-Disposition: form-data; name=note\r\nContent-Type: text/plain\r\n\r\nb\r\n--frame--",
        ),
      ],
    ],
    part: NOTE_PART,
    items: [{ note: "café" }, { note: "b" }],
  },
  {
    description: "a form-data part under another name fails the stream at its index",
    chunks: [
      u8(
        '--frame\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\na\r\n--frame\r\nContent-Disposition: form-data; name="other"\r\nContent-Type: text/plain\r\n\r\nb\r\n--frame--',
      ),
    ],
    part: NOTE_PART,
    items: [{ note: "a" }],
    failure: { index: 1, message: 'multipart part 1 is not named "note"' },
  },
  {
    description: "a form-data part with a header form data does not carry fails the stream",
    chunks: [
      u8(
        '--frame\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\nX-Extra: 1\r\n\r\na\r\n--frame--',
      ),
    ],
    part: NOTE_PART,
    items: [],
    failure: { index: 0, message: "multipart part carries unsupported header x-extra" },
  },
  {
    description: "a form-data part with a filename its slot does not take fails the stream",
    chunks: [
      u8(
        '--frame\r\nContent-Disposition: form-data; name="note"; filename="n.txt"\r\nContent-Type: text/plain\r\n\r\na\r\n--frame--',
      ),
    ],
    part: NOTE_PART,
    items: [],
    failure: { index: 0, message: "multipart part 0 carries an unexpected filename" },
  },
  {
    description: "a part body over the descriptor's limit fails the stream at that part",
    chunks: [
      u8(
        "--frame\r\nContent-Type: image/jpeg\r\n\r\nabcd\r\n--frame\r\nContent-Type: image/jpeg\r\n\r\nabcde\r\n--frame--",
      ),
    ],
    part: IMAGE_PART,
    limit: 4,
    items: [ENCODER.encode("abcd")],
    failure: { index: 1, message: "multipart part 1 exceeds 4 bytes" },
  },
  {
    description:
      "trailing data after a delimiter fails the stream at the part it would have started",
    chunks: [u8("--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame-x\r\n--frame--")],
    part: IMAGE_PART,
    items: [ENCODER.encode("a")],
    failure: { index: 1, message: "multipart boundary delimiter carries trailing data" },
  },
  {
    description: "a stream cut short fails at the part it could not complete",
    chunks: [
      u8(
        "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame\r\nContent-Type: image/jpeg\r\n\r\nb",
      ),
    ],
    part: IMAGE_PART,
    items: [ENCODER.encode("a")],
    failure: { index: 1, message: "multipart body has no closing boundary delimiter" },
  },
  {
    description: "a part the header reader refuses fails the stream at its index",
    chunks: [u8("--frame\r\nContent-Type image/jpeg\r\n\r\na\r\n--frame--")],
    part: IMAGE_PART,
    items: [],
    failure: { index: 0, message: "multipart part header field is malformed" },
  },
];

describe("MSW streamed multipart request bodies in every chunking", () => {
  for (const decodeCase of DECODE_CASES) {
    test(decodeCase.description, async () => {
      for (const chunks of chunkingsOf(decodeCase.chunks)) {
        const label = `chunks ${JSON.stringify(chunks.map((chunk) => chunk.length))}`;
        const { items, rejection } = await replay(chunks, decodeCase.part, decodeCase.limit);
        assert.deepEqual(items, decodeCase.items, label);
        if (decodeCase.failure === undefined) {
          assert.equal(rejection, COMPLETED, label);
        } else {
          assertHandlerError(
            rejection,
            decodeCase.failure.index,
            decodeCase.failure.message,
            label,
          );
        }
      }
    });
  }
});

type PullLog = { pulls: number; cancelled: unknown[] };

// A body that hands out one chunk per read and only when read, then `tail` for every later read, recording each read and each cancel.
function pulledBody(
  chunks: readonly (readonly number[])[],
  tail: "close" | "never" | "error",
  log: PullLog,
): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>(
    {
      async pull(controller) {
        const chunk = chunks[log.pulls];
        log.pulls += 1;
        if (chunk !== undefined) {
          controller.enqueue(Uint8Array.from(chunk));
          return;
        }
        if (tail === "close") {
          controller.close();
          return;
        }
        if (tail === "error") {
          throw new TypeError("connection reset");
        }
        await NEVER_SETTLES;
      },
      cancel(reason) {
        log.cancelled.push(reason);
      },
    },
    { highWaterMark: 0 },
  );
}

const TWO_IMAGES = [
  u8("--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame\r\n"),
  u8("Content-Type: image/jpeg\r\n\r\nb\r\n--frame--"),
];

describe("MSW streamed multipart request body reading", () => {
  test(
    "the epilogue is never read, and the body is cancelled at the close delimiter",
    NEVER_HANGS,
    async () => {
      const log: PullLog = { pulls: 0, cancelled: [] };
      const items: unknown[] = [];
      for await (const item of decodeMultipartStreamBody(
        pulledBody(TWO_IMAGES, "never", log),
        "frame",
        { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
        BODY_SOURCE,
      )) {
        items.push(item);
      }
      assert.deepEqual(items, [ENCODER.encode("a"), ENCODER.encode("b")]);
      assert.equal(log.pulls, 2);
      assert.equal(log.cancelled.length, 1);
    },
  );

  test(
    "the first part reaches the resolver before the next delimiter arrives, and a break cancels the body",
    NEVER_HANGS,
    async () => {
      const log: PullLog = { pulls: 0, cancelled: [] };
      const parts = decodeMultipartStreamBody(
        pulledBody([TWO_IMAGES[0] ?? []], "never", log),
        "frame",
        { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
        BODY_SOURCE,
      );
      for await (const item of parts) {
        assert.deepEqual(item, ENCODER.encode("a"));
        break;
      }
      assert.equal(log.pulls, 1);
      assert.equal(log.cancelled.length, 1);
    },
  );

  test("a part is yielded as soon as the delimiter after it arrives", NEVER_HANGS, async () => {
    let resolve: (message: string) => void = GATE_NOT_SET;
    const secondRead = new Promise<string>((settle) => {
      resolve = settle;
    });
    let pulls = 0;
    const body = new ReadableStream<Uint8Array>(
      {
        async pull(controller) {
          pulls += 1;
          if (pulls === 1) {
            controller.enqueue(Uint8Array.from(MULTIPART_STREAM_INCREMENTAL.first));
            return;
          }
          resolve("the decoder read past the first part before yielding it");
          await NEVER_SETTLES;
        },
      },
      { highWaterMark: 0 },
    );
    const iterator = decodeMultipartStreamBody(
      body,
      MULTIPART_STREAM_INCREMENTAL.boundary,
      { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
      BODY_SOURCE,
    )[Symbol.asyncIterator]();
    const first = await Promise.race([iterator.next(), secondRead]);
    assert.deepEqual(first, { done: false, value: MULTIPART_STREAM_INCREMENTAL.item });
  });

  test(
    "a framing error after a part fails the stream without waiting for another chunk",
    NEVER_HANGS,
    async () => {
      const log: PullLog = { pulls: 0, cancelled: [] };
      const items: unknown[] = [];
      await assert.rejects(
        (async () => {
          for await (const item of decodeMultipartStreamBody(
            pulledBody(
              [u8("--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame-x")],
              "never",
              log,
            ),
            "frame",
            { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
            BODY_SOURCE,
          )) {
            items.push(item);
          }
        })(),
        (error: unknown) => {
          assertHandlerError(
            error,
            1,
            "multipart boundary delimiter carries trailing data",
            "latched",
          );
          return true;
        },
      );
      assert.deepEqual(items, [ENCODER.encode("a")]);
      assert.equal(log.pulls, 1);
    },
  );

  test(
    "a part body over the limit fails the stream before its delimiter arrives",
    NEVER_HANGS,
    async () => {
      const log: PullLog = { pulls: 0, cancelled: [] };
      await assert.rejects(
        (async () => {
          for await (const item of decodeMultipartStreamBody(
            pulledBody(
              [u8("--frame\r\nContent-Type: image/jpeg\r\n\r\n0123456789abcdef")],
              "never",
              log,
            ),
            "frame",
            { part: IMAGE_PART, limit: 4 },
            BODY_SOURCE,
          )) {
            assert.fail(`no part completes: ${String(item)}`);
          }
        })(),
        (error: unknown) => {
          assertHandlerError(error, 0, "multipart part 0 exceeds 4 bytes", "incremental bound");
          return true;
        },
      );
      assert.equal(log.pulls, 1);
    },
  );

  test(
    "a branch of a teed body ends at the close delimiter and fails at a part, though its cancel never settles",
    NEVER_HANGS,
    async () => {
      // MSW reads a request body through one branch of a tee whose other branch nobody reads, so cancelling it never settles.
      const [ended] = pulledBody(TWO_IMAGES, "never", { pulls: 0, cancelled: [] }).tee();
      const items: unknown[] = [];
      for await (const item of decodeMultipartStreamBody(
        ended,
        "frame",
        { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
        BODY_SOURCE,
      )) {
        items.push(item);
      }
      assert.deepEqual(items, [ENCODER.encode("a"), ENCODER.encode("b")]);
      const [failed] = pulledBody(
        [u8("--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame-x")],
        "never",
        { pulls: 0, cancelled: [] },
      ).tee();
      await assert.rejects(
        (async () => {
          for await (const item of decodeMultipartStreamBody(
            failed,
            "frame",
            { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
            BODY_SOURCE,
          )) {
            assert.deepEqual(item, ENCODER.encode("a"));
          }
        })(),
        (error: unknown) => {
          assertHandlerError(
            error,
            1,
            "multipart boundary delimiter carries trailing data",
            "teed",
          );
          return true;
        },
      );
    },
  );

  test(
    "a part the header reader refuses on a branch of a teed body reaches the resolver, though its cancel never settles",
    NEVER_HANGS,
    async () => {
      // The body stays open: a tee settles a branch's cancel once its source closes or errors, which would hide a teardown that waits on it.
      const log: PullLog = { pulls: 0, cancelled: [] };
      const [read, kept] = pulledBody(
        [u8("--frame\r\nContent-Type image/jpeg\r\n\r\na\r\n--frame--")],
        "never",
        log,
      ).tee();
      const items: unknown[] = [];
      await assert.rejects(
        (async () => {
          for await (const item of decodeMultipartStreamBody(
            read,
            "frame",
            { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
            BODY_SOURCE,
          )) {
            items.push(item);
          }
        })(),
        (error: unknown) => {
          assertHandlerError(error, 0, "multipart part header field is malformed", "teed");
          return true;
        },
      );
      assert.deepEqual(items, []);
      assert.deepEqual(log.cancelled, []);
      await kept.cancel("done");
      assert.deepEqual(log.cancelled, [[undefined, "done"]]);
    },
  );

  test("a read failure fails the stream at the part it interrupted", async () => {
    const log: PullLog = { pulls: 0, cancelled: [] };
    const items: unknown[] = [];
    await assert.rejects(
      (async () => {
        for await (const item of decodeMultipartStreamBody(
          pulledBody([TWO_IMAGES[0] ?? []], "error", log),
          "frame",
          { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
          BODY_SOURCE,
        )) {
          items.push(item);
        }
      })(),
      (error: unknown) => {
        assertHandlerError(error, 1, "connection reset", "read failure");
        return true;
      },
    );
    assert.deepEqual(items, [ENCODER.encode("a")]);
  });

  test("the body can be iterated once", () => {
    const parts = decodeMultipartStreamBody(
      bodyOf(TWO_IMAGES),
      "frame",
      { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
      BODY_SOURCE,
    );
    parts[Symbol.asyncIterator]();
    assert.throws(() => parts[Symbol.asyncIterator](), /can only be consumed once/u);
  });

  test("an absent body is refused at once, and a locked one when it is first read", async () => {
    const plan = { part: IMAGE_PART, limit: MULTIPART_STREAM_DEFAULT_LIMIT } as const;
    assert.throws(
      () => decodeMultipartStreamBody(null, "frame", plan, BODY_SOURCE),
      /multipart stream body is absent/u,
    );
    const locked = bodyOf(TWO_IMAGES);
    locked.getReader();
    const iterator = decodeMultipartStreamBody(locked, "frame", plan, BODY_SOURCE)[
      Symbol.asyncIterator
    ]();
    await assert.rejects(iterator.next(), (error: unknown) => {
      assert.ok(error instanceof OastsHandlerError);
      assert.deepEqual(error.applicationPath, ["body", 0]);
      return true;
    });
  });
});

function streamDescriptor(
  part: MultipartStreamPartDescriptor,
): RequestBodyDescriptor & { readonly required: true } {
  return {
    required: true,
    discriminated: false,
    sourcePointer: SOURCE,
    media: [
      {
        media: "multipart/mixed",
        kind: "multipart-stream",
        sourcePointer: BODY_SOURCE,
        part,
        limit: 10,
      },
    ],
  };
}

function streamRequest(contentType: string, body: BodyInit | null): Request {
  return new Request("http://example.test/upload", {
    method: "POST",
    headers: { "Content-Type": contentType },
    body,
    ...(body instanceof ReadableStream ? { duplex: "half" } : {}),
  });
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    Symbol.asyncIterator in value &&
    typeof value[Symbol.asyncIterator] === "function"
  );
}

async function collected(items: unknown): Promise<unknown[]> {
  assert.ok(isAsyncIterable(items));
  const values: unknown[] = [];
  for await (const item of items) {
    values.push(item);
  }
  return values;
}

describe("projectRequestBody with a streamed multipart body", () => {
  test("selects the media whatever boundary the sender chose, and bounds parts by the descriptor's limit", async () => {
    const items = await projectRequestBody(
      streamRequest(
        "multipart/mixed; boundary=frame",
        bodyOf([u8("--frame\r\nContent-Type: image/jpeg\r\n\r\nshort\r\n--frame--")]),
      ),
      streamDescriptor(IMAGE_PART),
    );
    assert.deepEqual(await collected(items), [ENCODER.encode("short")]);
    const over = await projectRequestBody(
      streamRequest(
        "multipart/mixed; boundary=frame",
        bodyOf([u8("--frame\r\nContent-Type: image/jpeg\r\n\r\n0123456789A\r\n--frame--")]),
      ),
      streamDescriptor(IMAGE_PART),
    );
    await assert.rejects(collected(over), (error: unknown) => {
      assertHandlerError(error, 0, "multipart part 0 exceeds 10 bytes", "limit");
      return true;
    });
  });

  test("a Content-Type without a valid boundary fails before any part is read", async () => {
    for (const contentType of ["multipart/mixed", 'multipart/mixed; boundary="a b "']) {
      await assert.rejects(
        projectRequestBody(streamRequest(contentType, "--frame--"), streamDescriptor(IMAGE_PART)),
        (error: unknown) => {
          assert.ok(error instanceof OastsHandlerError);
          assert.equal(error.code, "multipart-decode");
          assert.deepEqual(error.applicationPath, ["body"]);
          assert.match(String(error.cause), /no valid boundary/u);
          return true;
        },
      );
    }
  });

  test("an empty body is no body at all, since a multipart body has a close delimiter", async () => {
    await assert.rejects(
      projectRequestBody(
        streamRequest("multipart/mixed; boundary=frame", ""),
        streamDescriptor(IMAGE_PART),
      ),
      (error: unknown) => {
        assert.ok(error instanceof OastsHandlerError);
        assert.equal(error.code, "body-missing");
        return true;
      },
    );
  });

  test("a descriptor without its part is refused as a decode failure", async () => {
    const descriptor = {
      required: true,
      discriminated: false,
      sourcePointer: SOURCE,
      media: [{ media: "multipart/mixed", kind: "multipart-stream", sourcePointer: BODY_SOURCE }],
    } as const satisfies RequestBodyDescriptor;
    await assert.rejects(
      projectRequestBody(streamRequest("multipart/mixed; boundary=frame", "--frame--"), descriptor),
      (error: unknown) => {
        assert.ok(error instanceof OastsHandlerError);
        assert.equal(error.code, "multipart-decode");
        assert.match(String(error.cause), /has no part/u);
        return true;
      },
    );
  });

  test("decodes the parts the client's stream encoder sends", async () => {
    const plan = {
      naming: { kind: "unnamed" },
      wrapper: true,
      headers: [{ name: "Content-Range", required: true }],
      payload: "binary",
      contentType: { kind: "fixed", value: "video/mp4" },
    } as const satisfies PositionalPartPlan;
    const sent = await multipartStreamBody(
      "multipart/mixed",
      plan,
      encodeMultipartStream,
    )(
      [
        { body: ENCODER.encode("abcd"), headers: { "Content-Range": "bytes 0-3/8" } },
        { body: new Blob(["efgh"]), headers: { "Content-Range": "bytes 4-7/8" } },
      ],
      undefined,
    );
    assert.ok(sent.body instanceof ReadableStream && sent.contentType !== null);
    const items = await projectRequestBody(
      streamRequest(sent.contentType, sent.body),
      streamDescriptor(BYTE_RANGE_PART),
    );
    assert.deepEqual(await collected(items), [
      { body: ENCODER.encode("abcd"), headers: { "Content-Range": "bytes 0-3/8" } },
      { body: ENCODER.encode("efgh"), headers: { "Content-Range": "bytes 4-7/8" } },
    ]);
  });
});

// Each part-header vector read as a request body decoded by name, by position and streamed, which must all give its outcome.
function partHeaderDescriptors(
  vector: PartHeaderVector,
): readonly (readonly [string, RequestBodyDescriptor & { readonly required: true }])[] {
  const value = {
    payload: "text",
    contentType: { kind: "fixed", value: "text/plain" },
  } as const;
  const slot = {
    naming: { kind: "named", name: vector.name },
    filename: true,
    ...value,
  } as const satisfies MultipartStreamPartDescriptor;
  const media = (
    kind: "multipart" | "multipart-positional" | "multipart-stream",
  ): RequestBodyDescriptor & { readonly required: true } => ({
    required: true,
    discriminated: false,
    sourcePointer: SOURCE,
    media: [
      {
        media: "multipart/form-data",
        kind,
        sourcePointer: BODY_SOURCE,
        ...(kind === "multipart"
          ? {
              fields: [
                {
                  name: vector.name,
                  required: true,
                  sourcePointer: BODY_SOURCE,
                  repeated: false,
                  filename: true,
                  ...value,
                },
              ],
            }
          : kind === "multipart-positional"
            ? { parts: { prefix: [slot], rest: null, closed: true, required: 1 } }
            : { part: slot, limit: 100 }),
      },
    ],
  });
  return [
    ["buffered by name", media("multipart")],
    ["buffered by position", media("multipart-positional")],
    ["streamed", media("multipart-stream")],
  ];
}

async function partHeaderResult(
  vector: PartHeaderVector,
  descriptor: RequestBodyDescriptor & { readonly required: true },
): Promise<unknown> {
  const projected = await projectRequestBody(
    streamRequest("multipart/form-data; boundary=b", Uint8Array.from(vector.body)),
    descriptor,
  );
  if (isAsyncIterable(projected)) {
    return collected(projected);
  }
  return projected;
}

describe("MSW part headers against the shared part-header vectors, buffered and streamed", () => {
  for (const vector of PART_HEADER_VECTORS) {
    test(`${vector.cite}: ${vector.description}`, async () => {
      for (const [path, descriptor] of partHeaderDescriptors(vector)) {
        const result = partHeaderResult(vector, descriptor);
        if (vector.outcome.kind === "decoded") {
          const expected =
            path === "buffered by name" ? vector.outcome.value : [vector.outcome.value];
          assert.deepEqual(await result, expected, path);
          continue;
        }
        const { message } = vector.outcome;
        await assert.rejects(result, (error: unknown) => {
          assert.ok(error instanceof OastsHandlerError, path);
          assert.equal(error.code, "multipart-decode", path);
          assert.ok(error.cause instanceof TypeError, path);
          if (typeof message === "string") {
            assert.equal(error.cause.message, message, path);
          } else {
            assert.match(error.cause.message, message, path);
          }
          return true;
        });
      }
    });
  }
});
