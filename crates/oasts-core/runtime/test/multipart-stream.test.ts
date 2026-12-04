import assert from "node:assert/strict";
import { describe, test } from "node:test";

import type { SequenceStreamFailure } from "../result.ts";
import {
  createMultipartFramer,
  DecodeError,
  decodeMultipartStream,
  decodePositionalMultipartResponse,
  type PositionalResponsePartPlan,
} from "../serialize.ts";
import {
  createTransport,
  execute,
  type ExecutionResult,
  type MultipartStreamPlan,
  type OperationDescriptor,
  type ResponsePlan,
} from "../transport.ts";
import { isDocumented } from "./result-narrowing.ts";
import {
  DEFAULT_SLOT,
  MULTIPART_STREAM_DECODE_VECTORS,
  MULTIPART_STREAM_DEFAULT_LIMIT,
  MULTIPART_STREAM_HEADER_LIMIT,
  MULTIPART_STREAM_INCREMENTAL,
  type MultipartStreamDecodeVector,
} from "./vectors-multipart-stream.ts";

const ENCODER = new TextEncoder();
const COMPLETED = Symbol("completed");
const NEVER_SETTLES = new Promise<never>(() => {});
const GATE_NOT_SET = (): void => {};
// The bodies these tests read never end, so an implementation that waits for the end fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;

function bytesOf(chunks: readonly (readonly number[])[]): number[] {
  return chunks.flatMap((chunk) => [...chunk]);
}

/** The vector's own chunking, the whole body, a split at every byte offset and one-byte chunks. */
function chunkings(vector: MultipartStreamDecodeVector): (readonly (readonly number[])[])[] {
  const all = bytesOf([...vector.chunks, ...(vector.unread ?? [])]);
  const replays: (readonly (readonly number[])[])[] = [
    [...vector.chunks, ...(vector.unread ?? [])],
    [all],
    all.map((byte) => [byte]),
  ];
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

function planOf(
  vector: MultipartStreamDecodeVector,
  slot?: PositionalResponsePartPlan,
): MultipartStreamPlan {
  return {
    slot: slot ?? vector.slot ?? DEFAULT_SLOT,
    limit: vector.limit ?? MULTIPART_STREAM_DEFAULT_LIMIT,
  };
}

type Replay = { readonly items: unknown[]; readonly rejection: unknown };

async function replay(
  vector: MultipartStreamDecodeVector,
  chunks: readonly (readonly number[])[],
  slot?: PositionalResponsePartPlan,
): Promise<Replay> {
  const items: unknown[] = [];
  const parts = decodeMultipartStream(
    bodyOf(chunks),
    new AbortController().signal,
    [["boundary", vector.boundary]],
    planOf(vector, slot),
    null,
  );
  try {
    for await (const item of parts) {
      items.push(item);
    }
  } catch (error: unknown) {
    return { items, rejection: error };
  }
  return { items, rejection: COMPLETED };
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
  const framer = createMultipartFramer(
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

function isSequenceFailure(value: unknown): value is SequenceStreamFailure {
  return (
    typeof value === "object" &&
    value !== null &&
    "kind" in value &&
    value.kind === "sequence" &&
    "itemsYielded" in value &&
    typeof value.itemsYielded === "number" &&
    "cause" in value
  );
}

function assertMessage(actual: unknown, expected: string | RegExp, label: string): void {
  assert.ok(actual instanceof DecodeError, `${label}: ${String(actual)}`);
  if (typeof expected === "string") {
    assert.equal(actual.message, expected, label);
  } else {
    assert.match(actual.message, expected, label);
  }
}

// A slot that surfaces every header field a vector's parts carry, so a decoded part shows what the part-header reader returned for it.
function headerProbe(vector: MultipartStreamDecodeVector): PositionalResponsePartPlan {
  const names = new Set<string>();
  if (vector.outcome.kind === "parts") {
    for (const part of vector.outcome.parts) {
      for (const [name] of part.headers) {
        names.add(name);
      }
    }
  }
  return {
    payload: "binary",
    naming: { kind: "unnamed" },
    headers: [...names].map((name) => ({ name, required: false })),
  };
}

describe("streamed multipart vectors in every chunking", () => {
  for (const vector of MULTIPART_STREAM_DECODE_VECTORS) {
    test(`${vector.cite}: ${vector.description}`, async () => {
      const { outcome } = vector;
      const replays = chunkings(vector);
      // The vector's own chunking frames the reference encapsulations, which the header probe and the buffered differential below tie to the hand-written parts; every other chunking must frame the same bytes.
      const reference = frame(vector, [...vector.chunks, ...(vector.unread ?? [])]);
      for (const chunks of replays) {
        const label = `chunks ${JSON.stringify(chunks.map((chunk) => chunk.length))}`;
        const framed = frame(vector, chunks);
        assert.deepEqual(framed, reference, label);
        const decoded = await replay(vector, chunks);
        if (outcome.kind === "parts") {
          assert.equal(framed.encapsulations.length, outcome.parts.length, label);
          assert.equal(framed.error, COMPLETED, label);
          assert.equal(framed.closed, true, label);
          assert.equal(decoded.rejection, COMPLETED, label);
          assert.deepEqual(
            decoded.items,
            outcome.items ?? outcome.parts.map((part) => Uint8Array.from(part.body)),
            label,
          );
          continue;
        }
        if (outcome.kind === "framing-error") {
          assert.equal(framed.encapsulations.length, outcome.partsYielded, label);
          assertMessage(framed.error, outcome.message, label);
        } else {
          // The framer completes the part that fails to decode.
          assert.ok(framed.encapsulations.length > outcome.partsYielded, label);
        }
        assert.equal(decoded.items.length, outcome.partsYielded, label);
        assert.ok(isSequenceFailure(decoded.rejection), label);
        assert.equal(decoded.rejection.itemsYielded, outcome.partsYielded, label);
        assertMessage(decoded.rejection.cause, outcome.message, label);
        if (outcome.kind === "part-error" && outcome.cause !== undefined) {
          const { cause } = decoded.rejection;
          assert.ok(cause instanceof Error, label);
          assertMessage(cause.cause, outcome.cause, label);
        }
      }
      // The buffered splitter refuses a body the streamed framer refuses, with the same message; it has no bounds, so a vector refused only by a bound is the streamed framer's alone.
      if (outcome.kind === "framing-error" && typeof outcome.message === "string") {
        assert.throws(
          () =>
            decodePositionalMultipartResponse(
              Uint8Array.from(bytesOf([...vector.chunks, ...(vector.unread ?? [])])),
              [["boundary", vector.boundary]],
              { prefix: [], rest: DEFAULT_SLOT, required: 0 },
            ),
          new DecodeError(outcome.message),
          "buffered splitter",
        );
      }
      if (outcome.kind !== "parts") {
        return;
      }
      // Each part's header fields and body, as the part-header reader returns them.
      const probed = await replay(
        vector,
        vector.chunks.concat(vector.unread ?? []),
        headerProbe(vector),
      );
      assert.equal(probed.rejection, COMPLETED);
      assert.deepEqual(
        probed.items,
        outcome.parts.map((part) => ({
          body: Uint8Array.from(part.body),
          headers: Object.fromEntries(part.headers),
        })),
      );
      // The buffered splitter frames the same encapsulations from the whole body.
      assert.deepEqual(
        decodePositionalMultipartResponse(
          Uint8Array.from(bytesOf([...vector.chunks, ...(vector.unread ?? [])])),
          [["boundary", vector.boundary]],
          { prefix: [], rest: DEFAULT_SLOT, required: 0 },
        ),
        outcome.parts.map((part) => Uint8Array.from(part.body)),
      );
    });
  }
});

type PullLog = { pulls: number; cancelled: unknown[] };

// A body that hands out one chunk per read and only when read, then `tail` for every later read, recording each read and each cancel.
function pulledBody(
  chunks: readonly (readonly number[])[],
  tail: "close" | "never",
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
        await NEVER_SETTLES;
      },
      cancel(reason) {
        log.cancelled.push(reason);
      },
    },
    { highWaterMark: 0 },
  );
}

const TWO_PARTS = [...ENCODER.encode("--b\r\n\r\none\r\n--b\r\n\r\ntwo\r\n--b--")];
const PLAN: MultipartStreamPlan = { slot: DEFAULT_SLOT, limit: MULTIPART_STREAM_DEFAULT_LIMIT };

async function rejectionOf(work: Promise<unknown>): Promise<unknown> {
  try {
    await work;
  } catch (error: unknown) {
    return error;
  }
  return COMPLETED;
}

describe("streamed multipart decoding", () => {
  test(
    "the close delimiter ends the stream and cancels the reader with the epilogue still unread",
    NEVER_HANGS,
    async () => {
      const vector = MULTIPART_STREAM_DECODE_VECTORS.find(
        (candidate) => candidate.unread !== undefined,
      );
      assert.ok(vector !== undefined && vector.unread !== undefined);
      const log: PullLog = { pulls: 0, cancelled: [] };
      const items: unknown[] = [];
      for await (const item of decodeMultipartStream(
        pulledBody([...vector.chunks, ...vector.unread], "never", log),
        new AbortController().signal,
        [["boundary", vector.boundary]],
        planOf(vector),
        null,
      )) {
        items.push(item);
      }
      assert.equal(items.length, 2);
      assert.equal(log.pulls, vector.chunks.length);
      assert.deepEqual(log.cancelled, [undefined]);
    },
  );

  test(
    "the close delimiter ends the stream even where cancelling the body never settles",
    NEVER_HANGS,
    async () => {
      // One branch of a teed body, as a `fetch` wrapper that clones the response hands the client: cancelling it settles only once the other branch, never read here, is cancelled too.
      const log: PullLog = { pulls: 0, cancelled: [] };
      const [read, kept] = pulledBody([TWO_PARTS], "never", log).tee();
      const items: unknown[] = [];
      for await (const item of decodeMultipartStream(
        read,
        new AbortController().signal,
        [["boundary", "b"]],
        PLAN,
        null,
      )) {
        items.push(item);
      }
      assert.deepEqual(items, [ENCODER.encode("one"), ENCODER.encode("two")]);
      assert.deepEqual(log.cancelled, []);
      // The body is cancelled once both branches are, with both reasons: the decoder's own cancel of its branch, then this one.
      await kept.cancel("done");
      assert.deepEqual(log.cancelled, [[undefined, "done"]]);
    },
  );

  test(
    "a framing error on a branch of a teed body reaches the loop, though its cancel never settles",
    NEVER_HANGS,
    async () => {
      // The body stays open: a tee settles a branch's cancel once its source closes or errors, which would hide a teardown that waits on it.
      const log: PullLog = { pulls: 0, cancelled: [] };
      const [read, kept] = pulledBody(
        [[...ENCODER.encode("--b\r\n\r\none\r\n--b")], [...ENCODER.encode("x")]],
        "never",
        log,
      ).tee();
      const items: unknown[] = [];
      const rejection = await rejectionOf(
        (async () => {
          for await (const item of decodeMultipartStream(
            read,
            new AbortController().signal,
            [["boundary", "b"]],
            PLAN,
            null,
          )) {
            items.push(item);
          }
        })(),
      );
      assert.deepEqual(items, [ENCODER.encode("one")]);
      assert.ok(isSequenceFailure(rejection));
      assert.equal(rejection.itemsYielded, 1);
      assertMessage(
        rejection.cause,
        "multipart boundary delimiter carries trailing data",
        "teed body",
      );
      assert.deepEqual(log.cancelled, []);
      await kept.cancel("done");
      assert.deepEqual(log.cancelled, [[undefined, "done"]]);
    },
  );

  test("a part is yielded as soon as the delimiter after it arrives", NEVER_HANGS, async () => {
    const log: PullLog = { pulls: 0, cancelled: [] };
    let resolve: (message: string) => void = GATE_NOT_SET;
    const secondRead = new Promise<string>((settle) => {
      resolve = settle;
    });
    const body = new ReadableStream<Uint8Array>(
      {
        async pull(controller) {
          log.pulls += 1;
          if (log.pulls === 1) {
            controller.enqueue(Uint8Array.from(MULTIPART_STREAM_INCREMENTAL.first));
            return;
          }
          resolve("the decoder read past the first part before yielding it");
          await NEVER_SETTLES;
        },
      },
      { highWaterMark: 0 },
    );
    const iterator = decodeMultipartStream(
      body,
      new AbortController().signal,
      [["boundary", MULTIPART_STREAM_INCREMENTAL.boundary]],
      PLAN,
      null,
    )[Symbol.asyncIterator]();
    const first = await Promise.race([iterator.next(), secondRead]);
    assert.deepEqual(first, { done: false, value: MULTIPART_STREAM_INCREMENTAL.item });
  });

  test("a break after the first part cancels the reader", async () => {
    const log: PullLog = { pulls: 0, cancelled: [] };
    for await (const item of decodeMultipartStream(
      pulledBody([TWO_PARTS], "close", log),
      new AbortController().signal,
      [["boundary", "b"]],
      PLAN,
      null,
    )) {
      assert.deepEqual(item, ENCODER.encode("one"));
      break;
    }
    assert.equal(log.pulls, 1);
    assert.deepEqual(log.cancelled, [undefined]);
  });

  test("an abort rejects with the signal's own reason, even inside a chunk that holds more parts", async () => {
    const controller = new AbortController();
    const reason = new Error("caller stopped");
    const seen: unknown[] = [];
    const rejection = await rejectionOf(
      (async () => {
        for await (const item of decodeMultipartStream(
          bodyOf([TWO_PARTS]),
          controller.signal,
          [["boundary", "b"]],
          PLAN,
          null,
        )) {
          seen.push(item);
          controller.abort(reason);
        }
      })(),
    );
    assert.equal(rejection, reason);
    assert.deepEqual(seen, [ENCODER.encode("one")]);
  });

  test("an abort after the last part of a chunk rejects with the signal's reason, whatever follows the part", async () => {
    for (const text of ["--b\r\n\r\none\r\n--b--", "--b\r\n\r\none\r\n--bx"]) {
      const controller = new AbortController();
      const reason = new Error("caller stopped");
      const seen: unknown[] = [];
      const rejection = await rejectionOf(
        (async () => {
          for await (const item of decodeMultipartStream(
            bodyOf([[...ENCODER.encode(text)]]),
            controller.signal,
            [["boundary", "b"]],
            PLAN,
            null,
          )) {
            seen.push(item);
            controller.abort(reason);
          }
        })(),
      );
      assert.equal(rejection, reason, text);
      assert.deepEqual(seen, [ENCODER.encode("one")], text);
    }
  });

  test("an abort during a pending read rejects with the signal's reason", NEVER_HANGS, async () => {
    const controller = new AbortController();
    const reason = new Error("caller stopped");
    const log: PullLog = { pulls: 0, cancelled: [] };
    const iterator = decodeMultipartStream(
      pulledBody([], "never", log),
      controller.signal,
      [["boundary", "b"]],
      PLAN,
      null,
    )[Symbol.asyncIterator]();
    const next = iterator.next();
    controller.abort(reason);
    assert.equal(await rejectionOf(next), reason);
    assert.deepEqual(log.cancelled, [reason]);
  });

  test("an already aborted signal rejects before any part", async () => {
    const controller = new AbortController();
    const reason = new Error("aborted first");
    controller.abort(reason);
    const iterator = decodeMultipartStream(
      bodyOf([TWO_PARTS]),
      controller.signal,
      [["boundary", "b"]],
      PLAN,
      null,
    )[Symbol.asyncIterator]();
    assert.equal(await rejectionOf(iterator.next()), reason);
  });

  test("a read that rejects with an abort in flight reports the abort, not a stream failure", async () => {
    const controller = new AbortController();
    const reason = new Error("caller stopped");
    // The host decides whether a cancel racing a read resolves it as done or rejects it; this body rejects the pending read and then the caller aborts, before the decoder sees the rejection.
    const body = new ReadableStream<Uint8Array>(
      {
        pull(stream) {
          stream.error(new Error("the connection reset"));
          controller.abort(reason);
        },
      },
      { highWaterMark: 0 },
    );
    const iterator = decodeMultipartStream(
      body,
      controller.signal,
      [["boundary", "b"]],
      PLAN,
      null,
    )[Symbol.asyncIterator]();
    assert.equal(await rejectionOf(iterator.next()), reason);
  });

  test("a read failure rejects with a stream failure after the parts already yielded", async () => {
    const cause = new Error("the connection reset");
    let reads = 0;
    const body = new ReadableStream<Uint8Array>(
      {
        pull(controller) {
          reads += 1;
          if (reads === 1) {
            controller.enqueue(ENCODER.encode("--b\r\n\r\none\r\n--b\r\n"));
            return;
          }
          controller.error(cause);
        },
      },
      { highWaterMark: 0 },
    );
    const items: unknown[] = [];
    const rejection = await rejectionOf(
      (async () => {
        for await (const item of decodeMultipartStream(
          body,
          new AbortController().signal,
          [["boundary", "b"]],
          PLAN,
          null,
        )) {
          items.push(item);
        }
      })(),
    );
    assert.deepEqual(items, [ENCODER.encode("one")]);
    assert.deepEqual(rejection, { kind: "sequence", itemsYielded: 1, cause });
  });

  test("the per-part check runs on the value before its declared headers wrap it, and its result is the item", async () => {
    const checked: unknown[] = [];
    const items: unknown[] = [];
    for await (const item of decodeMultipartStream(
      bodyOf([
        [
          ...ENCODER.encode(
            '--b\r\nContent-Type: application/json\r\nX-Id: 7\r\n\r\n{"n":1}\r\n--b--',
          ),
        ],
      ]),
      new AbortController().signal,
      [["boundary", "b"]],
      {
        slot: {
          payload: "json",
          naming: { kind: "unnamed" },
          headers: [{ name: "X-Id", required: true }],
        },
        limit: 64,
      },
      (value: unknown) => {
        checked.push(value);
        return { checked: value };
      },
    )) {
      items.push(item);
    }
    assert.deepEqual(checked, [{ n: 1 }]);
    assert.deepEqual(items, [{ body: { checked: { n: 1 } }, headers: { "X-Id": "7" } }]);
  });

  test("a form-data part is checked as the one-member object its item schema describes", async () => {
    const checked: unknown[] = [];
    const items: unknown[] = [];
    for await (const item of decodeMultipartStream(
      bodyOf([
        [
          ...ENCODER.encode(
            '--b\r\nContent-Disposition: form-data; name="note"\r\n\r\nhi\r\n--b--',
          ),
        ],
      ]),
      new AbortController().signal,
      [["boundary", "b"]],
      { slot: { payload: "text", naming: { kind: "named", name: "note" } }, limit: 64 },
      (value: unknown) => {
        checked.push(value);
        return value;
      },
    )) {
      items.push(item);
    }
    assert.deepEqual(checked, [{ note: "hi" }]);
    assert.deepEqual(items, [{ note: "hi" }]);
  });

  test("a per-part check that throws rejects with a stream failure carrying its error", async () => {
    const issue = new Error("not a valid part");
    const items: unknown[] = [];
    const rejection = await rejectionOf(
      (async () => {
        for await (const item of decodeMultipartStream(
          bodyOf([TWO_PARTS]),
          new AbortController().signal,
          [["boundary", "b"]],
          PLAN,
          (value: unknown) => {
            if (items.length === 1) {
              throw issue;
            }
            return value;
          },
        )) {
          items.push(item);
        }
      })(),
    );
    assert.deepEqual(items, [ENCODER.encode("one")]);
    assert.deepEqual(rejection, { kind: "sequence", itemsYielded: 1, cause: issue });
  });

  test("a framing error in a later chunk rejects after the parts of the earlier ones", async () => {
    const items: unknown[] = [];
    const rejection = await rejectionOf(
      (async () => {
        for await (const item of decodeMultipartStream(
          bodyOf([[...ENCODER.encode("--b\r\n\r\none\r\n--b")], [...ENCODER.encode("x")]]),
          new AbortController().signal,
          [["boundary", "b"]],
          PLAN,
          null,
        )) {
          items.push(item);
        }
      })(),
    );
    assert.deepEqual(items, [ENCODER.encode("one")]);
    assert.ok(isSequenceFailure(rejection));
    assert.equal(rejection.itemsYielded, 1);
    assertMessage(
      rejection.cause,
      "multipart boundary delimiter carries trailing data",
      "later chunk",
    );
  });

  test(
    "a framing error does not wait for another chunk once the parts before it are yielded",
    NEVER_HANGS,
    async () => {
      const log: PullLog = { pulls: 0, cancelled: [] };
      const rejection = await rejectionOf(
        (async () => {
          for await (const item of decodeMultipartStream(
            pulledBody([[...ENCODER.encode("--b\r\n\r\none\r\n--bx")]], "never", log),
            new AbortController().signal,
            [["boundary", "b"]],
            PLAN,
            null,
          )) {
            assert.deepEqual(item, ENCODER.encode("one"));
          }
        })(),
      );
      assert.ok(isSequenceFailure(rejection));
      assert.equal(rejection.itemsYielded, 1);
      assert.equal(log.pulls, 1);
    },
  );

  test(
    "a part that grows past a bound fails without waiting for the end of the stream",
    NEVER_HANGS,
    async () => {
      const cases = [
        {
          chunk: "--b\r\n\r\nabcdefghij",
          message: "multipart part 0 exceeds 4 bytes",
        },
        {
          chunk: `--b\r\nX-Pad: ${"a".repeat(MULTIPART_STREAM_HEADER_LIMIT)}`,
          message: "multipart part 0 headers exceed 16384 bytes",
        },
      ];
      for (const { chunk, message } of cases) {
        const log: PullLog = { pulls: 0, cancelled: [] };
        const iterator = decodeMultipartStream(
          pulledBody([[...ENCODER.encode(chunk)]], "never", log),
          new AbortController().signal,
          [["boundary", "b"]],
          { slot: DEFAULT_SLOT, limit: 4 },
          null,
        )[Symbol.asyncIterator]();
        const rejection = await rejectionOf(iterator.next());
        assert.ok(isSequenceFailure(rejection), message);
        assert.equal(rejection.itemsYielded, 0, message);
        assertMessage(rejection.cause, message, message);
        assert.equal(log.pulls, 1, message);
      }
    },
  );

  test("a stream cut inside a delimiter is bounded without that delimiter and its line break", () => {
    // A header block of exactly the bound: the field name and its separator, the value, and the CR LF that ends the line.
    const header = `X-Pad: ${"a".repeat(MULTIPART_STREAM_HEADER_LIMIT - 9)}\r\n`;
    const cases = [
      ["--b\r\n\r\nabcd\r\n--", "multipart body has no closing boundary delimiter"],
      ["--b\r\n\r\nabcd\r\n-", "multipart body has no closing boundary delimiter"],
      ["--b\n\nabcd\n--", "multipart body has no closing boundary delimiter"],
      ["--b\r\n\r\nabcde\r\n--", "multipart part 0 exceeds 4 bytes"],
      ["--b\r\n\r\nabcd-", "multipart part 0 exceeds 4 bytes"],
      [`--b\r\n${header}\r\n--`, "multipart body has no closing boundary delimiter"],
      [`--b\r\n${header}\rx`, "multipart part 0 headers exceed 16384 bytes"],
    ] as const;
    for (const [text, message] of cases) {
      const bytes = ENCODER.encode(text);
      for (const chunks of [[bytes], [...bytes].map((byte) => Uint8Array.of(byte))]) {
        const framer = createMultipartFramer("b", 4);
        const completed = chunks.flatMap((chunk) => framer.push(chunk));
        assert.deepEqual(completed, [], text);
        assertMessage(
          rejectionOfSync(() => framer.finish()),
          message,
          text,
        );
      }
    }
  });

  test("a framer that failed keeps throwing the same error", () => {
    const framer = createMultipartFramer("b", MULTIPART_STREAM_DEFAULT_LIMIT);
    assert.deepEqual(framer.push(ENCODER.encode("--b\r\n\r\none\r\n--bx")), [
      ENCODER.encode("\r\none"),
    ]);
    assert.equal(framer.failed, true);
    const first = rejectionOfSync(() => framer.push(ENCODER.encode("more")));
    assertMessage(first, "multipart boundary delimiter carries trailing data", "push");
    assert.equal(
      rejectionOfSync(() => framer.finish()),
      first,
    );
  });

  test("a header block one byte over the bound fails even once its empty line has arrived", () => {
    // LF-only line breaks put the empty line of a 16385-byte header block inside the bytes the framer scans.
    const head = `--b\nX-Pad: ${"a".repeat(MULTIPART_STREAM_HEADER_LIMIT - 7)}\n\nbody`;
    for (const chunk of [`${head}\n--b--`, head]) {
      const framer = createMultipartFramer("b", MULTIPART_STREAM_DEFAULT_LIMIT);
      assert.deepEqual(framer.push(ENCODER.encode(chunk)), []);
      assert.equal(framer.failed, true);
      assertMessage(
        rejectionOfSync(() => framer.finish()),
        "multipart part 0 headers exceed 16384 bytes",
        chunk.slice(-6),
      );
    }
    const framer = createMultipartFramer("b", MULTIPART_STREAM_DEFAULT_LIMIT);
    assert.equal(
      framer.push(
        ENCODER.encode(
          `--b\nX-Pad: ${"a".repeat(MULTIPART_STREAM_HEADER_LIMIT - 8)}\n\nbody\n--b--`,
        ),
      ).length,
      1,
    );
  });

  test("a closed framer ignores the epilogue and finishes with nothing more", () => {
    const framer = createMultipartFramer("b", MULTIPART_STREAM_DEFAULT_LIMIT);
    assert.deepEqual(framer.push(ENCODER.encode("--b--")), []);
    assert.equal(framer.closed, true);
    assert.deepEqual(framer.push(ENCODER.encode("\r\n--b\r\nanything")), []);
    assert.deepEqual(framer.finish(), []);
    assert.equal(framer.failed, false);
  });

  test("the iterable is single-consumer", () => {
    const parts = decodeMultipartStream(
      bodyOf([TWO_PARTS]),
      new AbortController().signal,
      [["boundary", "b"]],
      PLAN,
      null,
    );
    parts[Symbol.asyncIterator]();
    assert.throws(() => parts[Symbol.asyncIterator](), TypeError);
  });

  test("a missing or empty boundary parameter throws before the body is read", () => {
    for (const parameters of [[], [["boundary", ""]]] satisfies (readonly (readonly [
      string,
      string,
    ])[])[]) {
      const log: PullLog = { pulls: 0, cancelled: [] };
      assert.throws(
        () =>
          decodeMultipartStream(
            pulledBody([TWO_PARTS], "close", log),
            new AbortController().signal,
            parameters,
            PLAN,
            null,
          ),
        (error: unknown) => {
          assertMessage(
            error,
            "multipart response Content-Type has no valid boundary parameter",
            "boundary",
          );
          return true;
        },
      );
      assert.equal(log.pulls, 0);
    }
  });
});

function rejectionOfSync(work: () => unknown): unknown {
  try {
    work();
  } catch (error: unknown) {
    return error;
  }
  return COMPLETED;
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    Symbol.asyncIterator in value &&
    typeof value[Symbol.asyncIterator] === "function"
  );
}

function streamOperation(key: string): OperationDescriptor {
  const media: ResponsePlan["media"] = [
    [key, { multipartStream: decodeMultipartStream, plan: PLAN, onItem: null }],
  ];
  return {
    operationId: "watchParts",
    method: "GET",
    path: [[{ kind: "literal", text: "/parts" }]],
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
        media,
        hasContentTypeDiscriminant: false,
      },
    ],
    baseUrl: { kind: "literal", value: "https://example.com/api" },
    fetchDefaults: {},
  };
}

async function callWith(response: Response, key = "multipart/mixed"): Promise<ExecutionResult> {
  return execute(createTransport({ fetch: async () => response }), streamOperation(key), {});
}

describe("streamed multipart response branches", () => {
  test("the branch resolves with the parts, framed at the boundary of the received Content-Type", async () => {
    const result = await callWith(
      new Response(Uint8Array.from(TWO_PARTS), {
        headers: { "Content-Type": "multipart/mixed; boundary=b" },
      }),
    );
    assert.ok(isDocumented(result));
    assert.ok(result.ok);
    const data = result.data;
    assert.ok(isAsyncIterable(data));
    const items: unknown[] = [];
    for await (const item of data) {
      items.push(item);
    }
    assert.deepEqual(items, [ENCODER.encode("one"), ENCODER.encode("two")]);
  });

  test("a stream keyed without the declared boundary decodes parts framed under the server's own boundary", async () => {
    // The key the compiler emits for `multipart/mixed; boundary=declared`, and the boundary an MSW handler frames its parts under.
    const boundary = "oxb-0123456789abcdef0123456789abcdef";
    const result = await callWith(
      new Response(
        ENCODER.encode(`--${boundary}\r\n\r\none\r\n--${boundary}\r\n\r\ntwo\r\n--${boundary}--`),
        {
          headers: { "Content-Type": `multipart/mixed; boundary=${boundary}` },
        },
      ),
      "multipart/mixed",
    );
    assert.ok(
      result.outcome !== "response-decode",
      result.outcome === "response-decode" ? result.message : "",
    );
    assert.ok(isDocumented(result));
    assert.ok(result.ok);
    const data = result.data;
    assert.ok(isAsyncIterable(data));
    const items: unknown[] = [];
    for await (const item of data) {
      items.push(item);
    }
    assert.deepEqual(items, [ENCODER.encode("one"), ENCODER.encode("two")]);
  });

  test("a response without a boundary is a response-decode failure and its body is cancelled", async () => {
    const log: PullLog = { pulls: 0, cancelled: [] };
    const result = await callWith(
      new Response(pulledBody([TWO_PARTS], "close", log), {
        headers: { "Content-Type": "multipart/mixed" },
      }),
    );
    assert.equal(result.outcome, "response-decode");
    assert.ok(result.outcome === "response-decode");
    assert.equal(result.message, "response body decoding failed for multipart/mixed");
    assertMessage(
      result.cause,
      "multipart response Content-Type has no valid boundary parameter",
      "transport",
    );
    assert.equal(log.pulls, 0);
    assert.equal(log.cancelled.length, 1);
  });

  test("a response whose boundary is outside RFC 2046 bchars is a response-decode failure and its body is cancelled unread", async () => {
    const log: PullLog = { pulls: 0, cancelled: [] };
    const result = await callWith(
      new Response(pulledBody([TWO_PARTS], "close", log), {
        headers: { "Content-Type": 'multipart/mixed; boundary="fr@me"' },
      }),
    );
    assert.ok(result.outcome === "response-decode");
    assert.equal(result.message, "response body decoding failed for multipart/mixed");
    assertMessage(
      result.cause,
      "multipart response Content-Type has no valid boundary parameter",
      "transport",
    );
    assert.equal(log.pulls, 0);
    assert.equal(log.cancelled.length, 1);
  });

  test("a body whose cancel rejects still gives the response-decode failure", async () => {
    const body = new ReadableStream<Uint8Array>({
      cancel() {
        throw new Error("the connection is already gone");
      },
    });
    const result = await callWith(
      new Response(body, { headers: { "Content-Type": "multipart/mixed" } }),
    );
    assert.ok(result.outcome === "response-decode");
    assertMessage(
      result.cause,
      "multipart response Content-Type has no valid boundary parameter",
      "cancel rejects",
    );
  });
});
