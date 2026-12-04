import assert from "node:assert/strict";
import { describe, test } from "node:test";

import type { SequenceStreamFailure } from "../result.ts";
import {
  createJsonLinesFramer,
  createJsonSeqFramer,
  decodeJsonSequence,
  decodeSseStream,
  encodeJsonLines,
  encodeJsonSeq,
  encodeSseEvents,
  encodeSseTextEvents,
  type SequenceFramer,
} from "../serialize.ts";
import {
  createTransport,
  execute,
  iterableBody,
  type BodyEncoder,
  type ExecutionResult,
  type OperationDescriptor,
  type ResponseMediaDecoder,
  type ResponsePlan,
} from "../transport.ts";
import { isDocumented } from "./result-narrowing.ts";
import {
  SEQUENCE_DECODE_VECTORS,
  SEQUENCE_ENCODE_VECTORS,
  type SequenceEncoding,
  type SequenceFraming,
} from "./vectors-sequential.ts";

const ENCODER = new TextEncoder();

// The placeholder a resolver variable holds until the promise executor that assigns it has run.
const NOT_YET_ASSIGNED = (): void => {};

const IGNORE_REJECTION = (): void => {};

// A teardown that waits on a cancel which never settles fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;

function framerFor(framing: SequenceFraming): SequenceFramer {
  return framing === "json-lines" ? createJsonLinesFramer() : createJsonSeqFramer();
}

function bodyOf(chunks: readonly (readonly number[] | string)[]): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(
          typeof chunk === "string" ? ENCODER.encode(chunk) : Uint8Array.from(chunk),
        );
      }
      controller.close();
    },
  });
}

async function collect(items: AsyncIterable<unknown>): Promise<unknown[]> {
  const seen: unknown[] = [];
  for await (const item of items) {
    seen.push(item);
  }
  return seen;
}

const COMPLETED = Symbol("completed");

async function rejectionOf(work: Promise<unknown>): Promise<unknown> {
  try {
    await work;
  } catch (error: unknown) {
    return error;
  }
  return COMPLETED;
}

function isSequenceFailure(value: unknown): value is SequenceStreamFailure {
  return (
    typeof value === "object" &&
    value !== null &&
    "kind" in value &&
    value.kind === "sequence" &&
    "itemsYielded" in value &&
    "cause" in value
  );
}

describe("sequence framing vectors", () => {
  for (const vector of SEQUENCE_DECODE_VECTORS) {
    test(`${vector.cite}: ${vector.description}`, () => {
      const framer = framerFor(vector.framing);
      const frame = (): string[] => {
        const records: string[] = [];
        for (const chunk of vector.chunks) {
          records.push(...framer.push(Uint8Array.from(chunk)));
        }
        records.push(...framer.finish());
        return records;
      };
      if (vector.outcome.kind === "framing-error") {
        assert.throws(frame, SyntaxError);
        return;
      }
      assert.deepEqual(frame(), vector.outcome.records);
    });
  }
});

describe("decodeJsonSequence vectors", () => {
  for (const vector of SEQUENCE_DECODE_VECTORS) {
    test(`${vector.cite}: ${vector.description}`, async () => {
      const skipped: string[] = [];
      const items = decodeJsonSequence(
        bodyOf(vector.chunks),
        new AbortController().signal,
        vector.framing,
        null,
        (record, cause) => {
          assert.ok(cause instanceof SyntaxError);
          skipped.push(record);
        },
      );
      if (vector.outcome.kind === "items") {
        assert.deepEqual(await collect(items), vector.outcome.items);
        assert.deepEqual(skipped, vector.outcome.skipped ?? []);
        return;
      }
      const failure = await rejectionOf(collect(items));
      assert.ok(isSequenceFailure(failure));
      assert.equal(failure.itemsYielded, vector.outcome.itemsYielded);
      assert.ok(failure.cause instanceof SyntaxError);
    });
  }
});

describe("decodeJsonSequence skipped records", () => {
  const MALFORMED = "\u001e1\n\u001e{\n\u001e2\n";

  test("are skipped unreported when no callback is given", async () => {
    const items = decodeJsonSequence(
      bodyOf([MALFORMED]),
      new AbortController().signal,
      "json-seq",
      null,
    );
    assert.deepEqual(await collect(items), [1, 2]);
  });

  test("fail the stream when the callback throws", async () => {
    const refusal = new Error("too many skipped");
    const items = decodeJsonSequence(
      bodyOf([MALFORMED]),
      new AbortController().signal,
      "json-seq",
      null,
      () => {
        throw refusal;
      },
    );
    const failure = await rejectionOf(collect(items));
    assert.ok(isSequenceFailure(failure));
    assert.equal(failure.itemsYielded, 1);
    assert.equal(failure.cause, refusal);
  });

  test("exclude a record that parses but fails the item pipeline, which still fails the stream", async () => {
    const refusal = new Error("not an item");
    const skipped: string[] = [];
    const items = decodeJsonSequence(
      bodyOf(["\u001e1\n\u001e2\n"]),
      new AbortController().signal,
      "json-seq",
      (item: unknown) => {
        if (item === 2) {
          throw refusal;
        }
        return item;
      },
      (record) => {
        skipped.push(record);
      },
    );
    const failure = await rejectionOf(collect(items));
    assert.ok(isSequenceFailure(failure));
    assert.equal(failure.itemsYielded, 1);
    assert.equal(failure.cause, refusal);
    assert.deepEqual(skipped, []);
  });
});

// A source whose chunks, failure and end are driven from the test.
type ControlledSource = {
  readonly stream: ReadableStream<Uint8Array>;
  readonly push: (chunk: string) => void;
  readonly fail: (cause: unknown) => void;
  readonly cancelledWith: () => unknown;
};

const NOT_CANCELLED = Symbol("not cancelled");

function controlledSource(): ControlledSource {
  let controller: ReadableStreamDefaultController<Uint8Array> | null = null;
  let cancelled: unknown = NOT_CANCELLED;
  const stream = new ReadableStream<Uint8Array>({
    start(source) {
      controller = source;
    },
    cancel(reason: unknown) {
      cancelled = reason;
    },
  });
  const opened = (): ReadableStreamDefaultController<Uint8Array> => {
    assert.ok(controller !== null, "the source controller is captured during start");
    return controller;
  };
  return {
    stream,
    push: (chunk) => {
      opened().enqueue(ENCODER.encode(chunk));
    },
    fail: (cause) => {
      opened().error(cause);
    },
    cancelledWith: () => cancelled,
  };
}

/** Yields once the microtask queue has drained, so a pending read has really parked. */
async function settle(): Promise<void> {
  for (let turn = 0; turn < 4; turn += 1) {
    await Promise.resolve();
  }
}

describe("decodeJsonSequence", () => {
  test("runs the per-item pipeline on each decoded item and yields what it returns", async () => {
    const seen: unknown[] = [];
    const items = decodeJsonSequence(
      bodyOf(['{"n":1}\n{"n":2}\n']),
      new AbortController().signal,
      "json-lines",
      (item: unknown) => {
        seen.push(item);
        return { checked: item };
      },
    );

    assert.deepEqual(await collect(items), [{ checked: { n: 1 } }, { checked: { n: 2 } }]);
    assert.deepEqual(seen, [{ n: 1 }, { n: 2 }]);
  });

  test("a per-item pipeline failure reports the items already yielded and its own cause", async () => {
    const cause = new TypeError("item 3 is not acceptable");
    const items = decodeJsonSequence(
      bodyOf(["\u001e1\n\u001e2\n\u001e3\n"]),
      new AbortController().signal,
      "json-seq",
      (item: unknown) => {
        if (item === 3) {
          throw cause;
        }
        return item;
      },
    );

    const failure = await rejectionOf(collect(items));
    assert.ok(isSequenceFailure(failure));
    assert.equal(failure.itemsYielded, 2);
    assert.equal(failure.cause, cause);
  });

  test("an upstream read failure is a sequence failure carrying the progress", async () => {
    const source = controlledSource();
    const items = decodeJsonSequence(
      source.stream,
      new AbortController().signal,
      "json-lines",
      null,
    );
    source.push("1\n2\n");
    const pending = rejectionOf(collect(items));
    await settle();
    const cause = new Error("upstream died");
    source.fail(cause);

    const failure = await pending;
    assert.ok(isSequenceFailure(failure));
    assert.equal(failure.itemsYielded, 2);
    assert.equal(failure.cause, cause);
  });

  test("caller cancellation rejects with the signal's own reason and cancels the body", async () => {
    const source = controlledSource();
    const controller = new AbortController();
    const items = decodeJsonSequence(source.stream, controller.signal, "json-lines", null);
    const pending = rejectionOf(collect(items));
    await settle();
    const reason = new Error("caller went away");
    controller.abort(reason);

    assert.equal(await pending, reason);
    assert.equal(source.cancelledWith(), reason);
  });

  test("an already-aborted signal rejects with its reason", async () => {
    const source = controlledSource();
    const reason = new Error("aborted before iteration");
    const items = decodeJsonSequence(source.stream, AbortSignal.abort(reason), "json-seq", null);

    assert.equal(await rejectionOf(collect(items)), reason);
  });

  test("a read rejected while the signal is aborted is the abort reason, not a failure", async () => {
    const controller = new AbortController();
    const body = new ReadableStream<Uint8Array>({
      start(source) {
        source.enqueue(ENCODER.encode("1\n"));
      },
      pull(source) {
        source.error(new Error("upstream broke"));
      },
    });
    const iterator = decodeJsonSequence(body, controller.signal, "json-lines", null)[
      Symbol.asyncIterator
    ]();
    assert.deepEqual(await iterator.next(), { done: false, value: 1 });
    controller.abort("caller stopped");

    assert.equal(await rejectionOf(iterator.next()), "caller stopped");
  });

  test("a caller that aborts mid-chunk stops receiving items already framed from it", async () => {
    const controller = new AbortController();
    const seen: unknown[] = [];
    const outcome = await rejectionOf(
      (async () => {
        for await (const item of decodeJsonSequence(
          bodyOf(["1\n2\n3\n"]),
          controller.signal,
          "json-lines",
          null,
        )) {
          seen.push(item);
          controller.abort("caller stop");
        }
      })(),
    );

    assert.deepEqual(seen, [1]);
    assert.equal(outcome, "caller stop");
  });

  test("the iterable is single-consumer", async () => {
    const items = decodeJsonSequence(
      bodyOf(["1\n"]),
      new AbortController().signal,
      "json-lines",
      null,
    );
    assert.deepEqual(await collect(items), [1]);

    assert.throws(() => items[Symbol.asyncIterator](), /consumed once/u);
  });

  test("breaking out of a for-await cancels the underlying reader", async () => {
    const source = controlledSource();
    source.push("1\n2\n");
    for await (const item of decodeJsonSequence(
      source.stream,
      new AbortController().signal,
      "json-lines",
      null,
    )) {
      assert.equal(item, 1);
      break;
    }

    assert.equal(source.cancelledWith(), undefined);
  });

  test(
    "breaking out of a branch of a teed body ends the iteration, though its cancel never settles",
    NEVER_HANGS,
    async () => {
      // One branch of a teed body, as a `fetch` wrapper that clones the response hands the client: cancelling it settles only once the other branch, never read here, is cancelled too.
      const source = controlledSource();
      source.push("1\n2\n");
      const [read, kept] = source.stream.tee();
      const seen: unknown[] = [];
      for await (const item of decodeJsonSequence(
        read,
        new AbortController().signal,
        "json-lines",
        null,
      )) {
        seen.push(item);
        break;
      }
      assert.deepEqual(seen, [1]);
      assert.equal(source.cancelledWith(), NOT_CANCELLED);
      // The body is cancelled once both branches are, with both reasons: the decoder's own cancel of its branch, then this one.
      await kept.cancel("done");
      assert.deepEqual(source.cancelledWith(), [undefined, "done"]);
    },
  );

  test(
    "a failure on a branch of a teed body reaches the loop, though its cancel never settles",
    NEVER_HANGS,
    async () => {
      // The source stays open: a tee settles a branch's cancel once its source closes or errors, which would hide a teardown that waits on it.
      const source = controlledSource();
      source.push('{"a":1}\nnope\n');
      const [read, kept] = source.stream.tee();
      const seen: unknown[] = [];
      const failure = await rejectionOf(
        (async () => {
          for await (const item of decodeJsonSequence(
            read,
            new AbortController().signal,
            "json-lines",
            null,
          )) {
            seen.push(item);
          }
        })(),
      );
      assert.deepEqual(seen, [{ a: 1 }]);
      assert.ok(isSequenceFailure(failure));
      assert.equal(failure.itemsYielded, 1);
      assert.ok(failure.cause instanceof SyntaxError);
      assert.equal(source.cancelledWith(), NOT_CANCELLED);
      await kept.cancel("done");
      assert.deepEqual(source.cancelledWith(), [undefined, "done"]);
    },
  );
});

async function readAll(stream: ReadableStream<Uint8Array>): Promise<string> {
  const decoder = new TextDecoder();
  let text = "";
  for await (const chunk of stream) {
    text += decoder.decode(chunk, { stream: true });
  }
  return text + decoder.decode();
}

const ENCODERS = {
  "json-lines": encodeJsonLines,
  "json-seq": encodeJsonSeq,
  "sse-json": encodeSseEvents,
  "sse-text": encodeSseTextEvents,
} as const satisfies Record<SequenceEncoding, (items: never) => ReadableStream<Uint8Array>>;

function encodeWith(
  encoding: SequenceEncoding,
  items: AsyncIterable<unknown> | Iterable<unknown>,
): ReadableStream<Uint8Array> {
  // `encodeSseEvents` names its item type, and the vectors' items are untyped data, so it is reached through the same bivariant encoder type `iterableBody` takes.
  return iterableEncoder(ENCODERS[encoding])(items);
}

type EncoderHost = {
  encode(items: AsyncIterable<unknown> | Iterable<unknown>): ReadableStream<Uint8Array>;
};

function iterableEncoder(encode: EncoderHost["encode"]): EncoderHost["encode"] {
  return encode;
}

async function* fromArray(items: readonly unknown[]): AsyncGenerator {
  yield* items;
}

describe("sequence encode vectors", () => {
  for (const vector of SEQUENCE_ENCODE_VECTORS) {
    for (const [spelling, source] of [
      ["a synchronous iterable", (): Iterable<unknown> => vector.items],
      ["an asynchronous iterable", (): AsyncIterable<unknown> => fromArray(vector.items)],
    ] as const) {
      test(`${vector.cite}: ${vector.description} (${spelling})`, async () => {
        const stream = encodeWith(vector.encoding, source());
        if (vector.outcome.kind === "bytes") {
          assert.equal(await readAll(stream), vector.outcome.text);
          return;
        }
        await assert.rejects(readAll(stream), vector.outcome.message);
      });
    }
  }
});

type ClosableSource = {
  readonly iterable: AsyncIterable<unknown> | Iterable<unknown>;
  readonly returned: () => unknown;
};

const NOT_RETURNED = Symbol("not returned");

/** A source yielding `value` forever, which records what its `return` was called with. */
function closableSource(kind: "sync" | "async", value: unknown): ClosableSource {
  let returned: unknown = NOT_RETURNED;
  const iterable =
    kind === "async"
      ? {
          [Symbol.asyncIterator]: (): AsyncIterator<unknown> => ({
            next: () => Promise.resolve({ done: false, value }),
            return: (reason: unknown) => {
              returned = reason;
              return Promise.resolve({ done: true, value: undefined });
            },
          }),
        }
      : {
          [Symbol.iterator]: (): Iterator<unknown> => ({
            next: () => ({ done: false, value }),
            return: (reason: unknown) => {
              returned = reason;
              return { done: true, value: undefined };
            },
          }),
        };
  return { iterable, returned: () => returned };
}

describe("sequence encoder teardown", () => {
  for (const encoding of ["json-lines", "json-seq"] as const) {
    for (const kind of ["sync", "async"] as const) {
      test(`${encoding}: cancelling the stream returns a ${kind} source`, async () => {
        const source = closableSource(kind, 1);
        const reader = encodeWith(encoding, source.iterable).getReader();
        await reader.read();
        await reader.cancel("done reading");

        assert.equal(source.returned(), "done reading");
      });

      test(`${encoding}: an item that cannot be encoded still closes a ${kind} source`, async () => {
        const source = closableSource(kind, undefined);
        await assert.rejects(
          readAll(encodeWith(encoding, source.iterable)),
          /not JSON-serializable/u,
        );

        assert.notEqual(source.returned(), NOT_RETURNED);
      });
    }
  }

  test("a source that throws while closing does not replace the failure being reported", async () => {
    const items: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: () => Promise.resolve({ done: false, value: undefined }),
        return: () => Promise.reject(new Error("cleanup exploded")),
      }),
    };

    await assert.rejects(readAll(encodeJsonLines(items)), /not JSON-serializable/u);
  });

  // Each value is one its encoder cannot write: an item JSON cannot represent, and an event whose data JSON cannot represent.
  for (const [encoding, value] of [
    ["json-lines", undefined],
    ["sse-json", { data: undefined }],
  ] as const) {
    test(`${encoding}: a source whose return throws synchronously does not replace the failure`, async () => {
      const items: AsyncIterable<unknown> = {
        [Symbol.asyncIterator]: () => ({
          next: () => Promise.resolve({ done: false, value }),
          return: () => {
            throw new Error("cleanup exploded synchronously");
          },
        }),
      };

      await assert.rejects(readAll(encodeWith(encoding, items)), /not JSON-serializable/u);
    });
  }

  test("a source with no return method is neither closed on failure nor on cancel", async () => {
    const items: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: () => Promise.resolve({ done: false, value: undefined }),
      }),
    };
    await assert.rejects(readAll(encodeJsonSeq(items)), /not JSON-serializable/u);

    const endless: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({ next: () => Promise.resolve({ done: false, value: 1 }) }),
    };
    const reader = encodeJsonSeq(endless).getReader();
    await reader.read();
    await reader.cancel("done reading");
  });
});

describe("iterableBody", () => {
  test("frames an iterable with the given encoder and pairs it with duplex", async () => {
    const serialized = await iterableBody("application/jsonl", encodeJsonLines)([{ a: 1 }, 2]);
    assert.equal(serialized.contentType, "application/jsonl");
    assert.equal(serialized.duplex, "half");
    assert.ok(serialized.body instanceof ReadableStream);
    assert.equal(await readAll(serialized.body), '{"a":1}\n2\n');
  });

  test("passes a ReadableStream through untouched as pre-framed bytes", async () => {
    const stream = bodyOf(["already framed"]);
    const serialized = await iterableBody("application/json-seq", encodeJsonSeq)(stream);
    assert.equal(serialized.body, stream);
    assert.equal(serialized.duplex, "half");
  });

  test("accepts an asynchronous iterable", async () => {
    const serialized = await iterableBody(
      "text/event-stream",
      encodeSseTextEvents,
    )(fromArray([{ data: "hi" }]));
    assert.ok(serialized.body instanceof ReadableStream);
    assert.equal(await readAll(serialized.body), "data: hi\n\n");
  });

  test("release closes a synchronous source that was never read, and the body then ends empty", async () => {
    let returns = 0;
    const source: Iterable<number> = {
      [Symbol.iterator]: () => ({
        next: () => ({ done: false, value: 1 }),
        return: () => {
          returns += 1;
          return { done: true, value: undefined };
        },
      }),
    };
    const serialized = await iterableBody("application/jsonl", encodeJsonLines)(source);
    assert.ok(serialized.body instanceof ReadableStream);
    assert.ok(serialized.release !== undefined);
    serialized.release();
    assert.equal(returns, 1);
    assert.equal(await readAll(serialized.body), "");
    serialized.release();
    assert.equal(returns, 1);
  });

  test("release swallows a source whose return throws", async () => {
    let returns = 0;
    const source: Iterable<number> = {
      [Symbol.iterator]: () => ({
        next: () => ({ done: false, value: 1 }),
        return: () => {
          returns += 1;
          throw new Error("cleanup failed");
        },
      }),
    };
    const serialized = await iterableBody("application/jsonl", encodeJsonLines)(source);
    assert.ok(serialized.release !== undefined);
    serialized.release();
    assert.equal(returns, 1);
    // An unhandled rejection would fail the run once it surfaces.
    await new Promise((resolve) => setImmediate(resolve));
  });

  test("a synchronous source's promised items are awaited before they are framed", async () => {
    const serialized = await iterableBody(
      "application/jsonl",
      encodeJsonLines,
    )([Promise.resolve({ a: 1 }), { b: 2 }]);
    assert.ok(serialized.body instanceof ReadableStream);
    assert.equal(await readAll(serialized.body), '{"a":1}\n{"b":2}\n');
  });

  test("a synchronous source's rejected item errors the body and closes the source", async () => {
    const refusal = new Error("no item");
    let returns = 0;
    const rejected = Promise.reject(refusal);
    // Handled here, so the rejection is observed only through the body.
    rejected.catch(IGNORE_REJECTION);
    let nexts = 0;
    const source: Iterable<unknown> = {
      [Symbol.iterator]: () => ({
        next: () => {
          nexts += 1;
          return nexts === 1 ? { done: false, value: rejected } : { done: true, value: undefined };
        },
        return: () => {
          returns += 1;
          return { done: true, value: undefined };
        },
      }),
    };
    const serialized = await iterableBody("application/jsonl", encodeJsonLines)(source);
    assert.ok(serialized.body instanceof ReadableStream);
    await assert.rejects(readAll(serialized.body), refusal);
    assert.equal(returns, 1);
  });

  test("an item that arrives after release is dropped", async () => {
    let deliver: (step: IteratorResult<unknown>) => void = NOT_YET_ASSIGNED;
    let returns = 0;
    const source: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: () =>
          new Promise<IteratorResult<unknown>>((resolve) => {
            deliver = resolve;
          }),
        return: async () => {
          returns += 1;
          return { done: true, value: undefined };
        },
      }),
    };
    const serialized = await iterableBody("application/jsonl", encodeJsonLines)(source);
    assert.ok(serialized.body instanceof ReadableStream);
    assert.ok(serialized.release !== undefined);
    const reader = serialized.body.getReader();
    const read = reader.read();
    serialized.release();
    deliver({ done: false, value: "late" });
    assert.deepEqual(await read, { done: true, value: undefined });
    assert.equal(returns, 1);
  });

  test("cancelling the body closes the source once, and release after it is a no-op", async () => {
    let returns = 0;
    const source: Iterable<number> = {
      [Symbol.iterator]: () => ({
        next: () => ({ done: false, value: 1 }),
        return: () => {
          returns += 1;
          return { done: true, value: undefined };
        },
      }),
    };
    const serialized = await iterableBody("application/jsonl", encodeJsonLines)(source);
    assert.ok(serialized.body instanceof ReadableStream);
    assert.ok(serialized.release !== undefined);
    await serialized.body.cancel("stop");
    assert.equal(returns, 1);
    serialized.release();
    assert.equal(returns, 1);
  });

  test("release tolerates a source with no return method", async () => {
    const serialized = await iterableBody("application/jsonl", encodeJsonLines)([1, 2]);
    assert.ok(serialized.release !== undefined);
    serialized.release();
    assert.ok(serialized.body instanceof ReadableStream);
    assert.equal(await readAll(serialized.body), "");
  });

  test("a caller's stream carries no release", async () => {
    const serialized = await iterableBody("application/jsonl", encodeJsonLines)(bodyOf(["x"]));
    assert.equal(serialized.release, undefined);
  });

  for (const [label, input] of [
    ["a string", "1\n2\n"],
    ["a number", 1],
    ["null", null],
    ["a plain object", { data: "x" }],
    ["an object whose iterator key is not a function", { [Symbol.iterator]: 1 }],
    ["an object whose async iterator key is not a function", { [Symbol.asyncIterator]: 1 }],
    [
      "an object whose async iterator key is undefined beside a sync iterator",
      { [Symbol.asyncIterator]: undefined, [Symbol.iterator]: [][Symbol.iterator] },
    ],
  ] as const) {
    test(`${label} is refused`, () => {
      assert.throws(
        () => iterableBody("application/jsonl", encodeJsonLines)(input),
        /must be an iterable of items or a ReadableStream/u,
      );
    });
  }
});

function responsePlan(media: ResponsePlan["media"]): ResponsePlan {
  return {
    match: "200",
    kind: "exact",
    status: 200,
    bodyless: false,
    media,
    hasContentTypeDiscriminant: false,
  };
}

function operation(overrides: Partial<OperationDescriptor>): OperationDescriptor {
  return {
    operationId: "sequenceOperation",
    method: "GET",
    path: [[{ kind: "literal", text: "/items" }]],
    params: [],
    body: null,
    accept: null,
    credentialHeaders: [],
    security: null,
    responses: [],
    baseUrl: { kind: "literal", value: "https://example.com/api" },
    fetchDefaults: {},
    ...overrides,
  };
}

async function callWith(
  response: Response,
  media: ResponsePlan["media"],
): Promise<ExecutionResult> {
  return execute(
    createTransport({ fetch: async () => response }),
    operation({ responses: [responsePlan(media)] }),
    {},
  );
}

function assertItems(value: unknown): asserts value is AsyncIterable<unknown> {
  assert.ok(typeof value === "object" && value !== null && Symbol.asyncIterator in value);
}

describe("sequential response branches", () => {
  test("a JSON Lines branch resolves with the decoded items in data", async () => {
    const result = await callWith(
      new Response('{"n":1}\n{"n":2}\n', { headers: { "Content-Type": "application/jsonl" } }),
      [
        [
          "application/jsonl",
          {
            sequence: decodeJsonSequence,
            framing: "json-lines",
            onItem: (item: unknown) => ({ item }),
          },
        ],
      ],
    );

    assert.ok(isDocumented(result));
    assert.ok(result.ok);
    assertItems(result.data);
    assert.deepEqual(await collect(result.data), [{ item: { n: 1 } }, { item: { n: 2 } }]);
  });

  test("a JSON text sequence branch frames with the descriptor's own framing", async () => {
    const result = await callWith(
      new Response("\u001e1\n\u001e2\n", { headers: { "Content-Type": "application/json-seq" } }),
      [
        [
          "application/json-seq",
          { sequence: decodeJsonSequence, framing: "json-seq", onItem: null },
        ],
      ],
    );

    assert.ok(isDocumented(result));
    assert.ok(result.ok);
    assertItems(result.data);
    assert.deepEqual(await collect(result.data), [1, 2]);
  });

  test("a text-data event-stream branch hands the hook the whole framed event", async () => {
    const result = await callWith(
      new Response("event: tick\ndata: [1, 2]\n\n", {
        headers: { "Content-Type": "text/event-stream" },
      }),
      [
        [
          "text/event-stream",
          { sse: decodeSseStream, onEvent: (event: unknown) => ({ event }), data: "text" },
        ],
      ],
    );

    assert.ok(isDocumented(result));
    assert.ok(result.ok);
    assertItems(result.data);
    assert.deepEqual(await collect(result.data), [{ event: { event: "tick", data: "[1, 2]" } }]);
  });

  test("a JSON-data event-stream branch runs the envelope check before decoding", async () => {
    const frames: unknown[] = [];
    const result = await callWith(
      new Response("event: tick\ndata: [1, 2]\n\n", {
        headers: { "Content-Type": "text/event-stream" },
      }),
      [
        [
          "text/event-stream",
          {
            sse: decodeSseStream,
            onEvent: null,
            onFrame: (event: unknown) => {
              frames.push(event);
            },
          },
        ],
      ],
    );

    assert.ok(isDocumented(result));
    assert.ok(result.ok);
    assertItems(result.data);
    assert.deepEqual(await collect(result.data), [{ event: "tick", data: [1, 2] }]);
    assert.deepEqual(frames, [{ event: "tick", data: "[1, 2]" }]);
  });
});

describe("a sequential request body reaches fetch framed", () => {
  test("an iterable body is framed by its encoder and sent with its content type", async () => {
    let sent: Request | undefined;
    await execute(
      createTransport({
        fetch: async (request: Request) => {
          sent = request;
          return new Response(null, { status: 204 });
        },
      }),
      operation({
        method: "POST",
        body: iterableBody("application/json-seq", encodeJsonSeq),
        responses: [{ ...responsePlan([]), match: "204", status: 204, bodyless: true }],
      }),
      { body: [{ a: 1 }, "b"] },
    );

    assert.ok(sent !== undefined);
    assert.equal(sent.headers.get("Content-Type"), "application/json-seq");
    assert.equal(await sent.text(), '\u001e{"a":1}\n\u001e"b"\n');
  });

  test("a body that is not iterable is a request-encode failure", async () => {
    const result = await execute(
      createTransport({ fetch: async () => new Response(null, { status: 204 }) }),
      operation({
        method: "POST",
        body: iterableBody("application/jsonl", encodeJsonLines),
        responses: [{ ...responsePlan([]), match: "204", status: 204, bodyless: true }],
      }),
      { body: 42 },
    );

    assert.equal(result.ok, false);
    assert.ok("outcome" in result && result.outcome === "request-encode");
  });
});

// The caller's items, counting each `next` and `return` the client makes on them.
type ObservedSource = {
  readonly items: AsyncIterable<unknown>;
  readonly nexts: () => number;
  readonly returns: () => number;
};

function observedSource(values: readonly unknown[]): ObservedSource {
  let nexts = 0;
  let returns = 0;
  let index = 0;
  const iterator: AsyncIterator<unknown> = {
    async next() {
      nexts += 1;
      const value = values[index];
      index += 1;
      return index > values.length ? { done: true, value: undefined } : { done: false, value };
    },
    async return() {
      returns += 1;
      return { done: true, value: undefined };
    },
  };
  return {
    items: { [Symbol.asyncIterator]: () => iterator },
    nexts: () => nexts,
    returns: () => returns,
  };
}

const NO_CONTENT = { ...responsePlan([]), match: "204", status: 204, bodyless: true };

function sequenceUpload(): OperationDescriptor {
  return operation({
    method: "POST",
    body: iterableBody("application/jsonl", encodeJsonLines),
    responses: [NO_CONTENT],
  });
}

describe("a sequential request body's item source", () => {
  test("is not read before dispatch, then is read by fetch", async () => {
    const source = observedSource([1, 2]);
    const seen: number[] = [];
    let sent = "";
    const result = await execute(
      createTransport({
        middleware: [
          {
            onRequest: () => {
              seen.push(source.nexts());
            },
          },
        ],
        fetch: async (request: Request) => {
          seen.push(source.nexts());
          sent = await request.text();
          return new Response(null, { status: 204 });
        },
      }),
      sequenceUpload(),
      { body: source.items },
    );

    assert.equal(result.ok, true);
    assert.deepEqual(seen, [0, 0]);
    assert.equal(sent, "1\n2\n");
    // The items ran out, so nothing had to be closed.
    assert.equal(source.returns(), 0);
  });

  test("is closed when the signal was aborted before dispatch", async () => {
    const source = observedSource([1]);
    const controller = new AbortController();
    controller.abort("stop");
    const result = await execute(
      createTransport({ fetch: async () => new Response(null, { status: 204 }) }),
      sequenceUpload(),
      { body: source.items },
      { signal: controller.signal },
    );

    assert.ok("outcome" in result && result.outcome === "aborted");
    assert.equal(source.nexts(), 0);
    assert.equal(source.returns(), 1);
  });

  test("is closed when request middleware throws", async () => {
    const source = observedSource([1]);
    const result = await execute(
      createTransport({
        middleware: [
          {
            onRequest: () => {
              throw new Error("refused");
            },
          },
        ],
        fetch: async () => new Response(null, { status: 204 }),
      }),
      sequenceUpload(),
      { body: source.items },
    );

    assert.ok("outcome" in result && result.outcome === "request-middleware");
    assert.equal(source.nexts(), 0);
    assert.equal(source.returns(), 1);
  });

  test("is closed when the request cannot be built after the body was encoded", async () => {
    const source = observedSource([1]);
    const result = await execute(
      createTransport({ fetch: async () => new Response(null, { status: 204 }) }),
      sequenceUpload(),
      { body: source.items },
      { headers: { "bad header": "x" } },
    );

    assert.ok("outcome" in result && result.outcome === "request-encode");
    assert.equal(source.returns(), 1);
  });

  test(
    "runs a generator's own cleanup when fetch rejects after reading part of the body",
    { timeout: 5000 },
    async () => {
      let cleaned: () => void = NOT_YET_ASSIGNED;
      const cleanup = new Promise<void>((resolve) => {
        cleaned = resolve;
      });
      async function* items(): AsyncGenerator<number> {
        try {
          yield 1;
          yield 2;
        } finally {
          cleaned();
        }
      }
      const result = await execute(
        createTransport({
          fetch: async (request: Request) => {
            const reader = request.body?.getReader();
            assert.ok(reader !== undefined);
            await reader.read();
            throw new TypeError("connection reset");
          },
        }),
        sequenceUpload(),
        { body: items() },
      );

      assert.ok("outcome" in result && result.outcome === "network");
      await cleanup;
    },
  );

  test("is left to fetch once fetch has completed", async () => {
    const source = observedSource([1, 2]);
    const result = await execute(
      createTransport({
        fetch: async (request: Request) => {
          const reader = request.body?.getReader();
          assert.ok(reader !== undefined);
          await reader.read();
          reader.releaseLock();
          return new Response(null, { status: 204 });
        },
      }),
      sequenceUpload(),
      { body: source.items },
    );

    assert.equal(result.ok, true);
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(source.returns(), 0);
  });

  test("a caller's own stream is never cancelled by the client", async () => {
    let cancelled = false;
    const stream = new ReadableStream<Uint8Array>({
      cancel() {
        cancelled = true;
      },
    });
    const result = await execute(
      createTransport({
        middleware: [
          {
            onRequest: () => {
              throw new Error("refused");
            },
          },
        ],
      }),
      sequenceUpload(),
      { body: stream },
    );

    assert.ok("outcome" in result && result.outcome === "request-middleware");
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(cancelled, false);
  });
});

// Type-level contract: the generated call sites take these exact spellings, so each must assign with no cast.
// Typed hooks name the wire type their schema declares, which only the bivariant hook parameters admit.
const GENERATED_BODY_ENCODERS = [
  iterableBody("application/jsonl", encodeJsonLines),
  iterableBody("application/json-seq", encodeJsonSeq),
  iterableBody("text/event-stream", encodeSseEvents),
  iterableBody("text/event-stream", encodeSseTextEvents),
] satisfies BodyEncoder[];

const GENERATED_RESPONSE_DECODERS = [
  { sequence: decodeJsonSequence, framing: "json-lines", onItem: null },
  {
    sequence: decodeJsonSequence,
    framing: "json-seq",
    onItem: (item: { readonly n: number }) => item.n,
  },
  { sse: decodeSseStream, onEvent: null, data: "text" },
  {
    sse: decodeSseStream,
    onEvent: (event: { readonly data: string }) => event.data,
    data: "text",
  },
  {
    sse: decodeSseStream,
    onEvent: (data: { readonly n: number }) => data.n,
    onFrame: (event: { readonly data: string }) => event.data.length,
  },
] satisfies ResponseMediaDecoder[];

describe("generated call-site spellings", () => {
  test("every body encoder and response decoder spelling is a value the transport accepts", () => {
    assert.equal(GENERATED_BODY_ENCODERS.length, 4);
    assert.equal(GENERATED_RESPONSE_DECODERS.length, 5);
  });
});
