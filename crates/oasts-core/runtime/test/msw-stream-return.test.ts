import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { decodeMultipartStreamBody, decodeSequenceBody } from "../msw-project.ts";
import { isAsyncDisposable, isAsyncIterable } from "./async-iteration.ts";
import { MULTIPART_STREAM_DEFAULT_LIMIT } from "./vectors-multipart-stream.ts";

const ENCODER = new TextEncoder();
// A `return()` queued behind a read that never settles fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;
const RETURNED = "stopped by the resolver";
const BODY_SOURCE = {
  logicalSourceId: "openapi.yaml",
  jsonPointer: "/paths/~1upload/post/requestBody",
} as const;

type Decoder = {
  readonly name: string;
  readonly decode: (body: ReadableStream<Uint8Array>) => AsyncIterable<unknown>;
  // One complete item followed by the start of another, which only more bytes or the end of the body would complete.
  readonly chunk: string;
  readonly first: unknown;
  // A chunk that completes exactly the first item, and chunks that, after it, complete exactly the second item and the second and third items.
  readonly head: string;
  readonly tail: string;
  readonly pair: string;
  readonly second: unknown;
  // A whole body of two items, ended as the decoder expects, and the items it decodes to.
  readonly complete: string;
  readonly items: readonly unknown[];
};

// Each trailing fragment is one the decoder would act on if a cancel-induced end were taken for the end of the body: the JSON Lines and multipart ones fail, and the JSON text sequence one is a whole value that only its terminator is missing, so it would be yielded.
const DECODERS: readonly Decoder[] = [
  {
    name: "decodeSequenceBody (JSON Lines)",
    decode: (body) => decodeSequenceBody(body, "json-lines", BODY_SOURCE),
    chunk: '{"a":1}\n{"b"',
    first: { a: 1 },
    head: '{"a":1}\n',
    tail: '{"b":2}\n',
    pair: '{"b":2}\n{"c":3}\n',
    second: { b: 2 },
    complete: '{"a":1}\n{"b":2}\n',
    items: [{ a: 1 }, { b: 2 }],
  },
  {
    name: "decodeSequenceBody (JSON text sequence)",
    decode: (body) => decodeSequenceBody(body, "json-seq", BODY_SOURCE),
    chunk: '\u001e{"a":1}\n\u001e{"b":2}',
    first: { a: 1 },
    // A record ends at the record separator that starts the next one.
    head: '\u001e{"a":1}\n\u001e',
    tail: '{"b":2}\n\u001e',
    pair: '{"b":2}\n\u001e{"c":3}\n\u001e',
    second: { b: 2 },
    complete: '\u001e{"a":1}\n\u001e{"b":2}\n',
    items: [{ a: 1 }, { b: 2 }],
  },
  {
    name: "decodeMultipartStreamBody",
    decode: (body) =>
      decodeMultipartStreamBody(
        body,
        "frame",
        {
          part: {
            naming: { kind: "unnamed" },
            payload: "binary",
            contentType: { kind: "fixed", value: "image/jpeg" },
          },
          limit: MULTIPART_STREAM_DEFAULT_LIMIT,
        },
        BODY_SOURCE,
      ),
    chunk:
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame\r\nContent-Type: image/jpeg\r\n\r\nb",
    first: ENCODER.encode("a"),
    // A part ends at the delimiter after it.
    head: "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame\r\n",
    tail: "Content-Type: image/jpeg\r\n\r\nb\r\n--frame\r\n",
    pair: "Content-Type: image/jpeg\r\n\r\nb\r\n--frame\r\nContent-Type: image/jpeg\r\n\r\nc\r\n--frame\r\n",
    second: ENCODER.encode("b"),
    complete:
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame\r\nContent-Type: image/jpeg\r\n\r\nb\r\n--frame--\r\n",
    items: [ENCODER.encode("a"), ENCODER.encode("b")],
  },
];

type StalledSource = {
  readonly stream: ReadableStream<Uint8Array>;
  readonly cancelled: unknown[];
  // Delivers one more chunk, settling a read that is waiting for it.
  readonly enqueue: (chunk: string) => void;
};

/** A body that delivers its chunks and then neither ends nor fails unless more are enqueued, logging every cancel reason it receives. */
function stalledSource(...chunks: string[]): StalledSource {
  const cancelled: unknown[] = [];
  let source: ReadableStreamDefaultController<Uint8Array> | null = null;
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      source = controller;
      for (const chunk of chunks) {
        controller.enqueue(ENCODER.encode(chunk));
      }
    },
    cancel(reason: unknown) {
      cancelled.push(reason);
    },
  });
  const enqueue = (chunk: string): void => {
    assert.ok(source !== null);
    source.enqueue(ENCODER.encode(chunk));
  };
  return { stream, cancelled, enqueue };
}

/** A body that delivers one chunk and then ends. */
function closedSource(chunk: string): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(ENCODER.encode(chunk));
      controller.close();
    },
  });
}

/** Starts a `next()` and confirms, a macrotask later, that it is still waiting on the body. */
async function parkedNext(
  iterator: AsyncIterator<unknown>,
): Promise<{ readonly result: Promise<IteratorResult<unknown>> }> {
  let settled = false;
  const result = iterator.next();
  const mark = (): void => {
    settled = true;
  };
  // Both outcomes are marked here, so a rejection still reaches the test through `result` rather than as an unhandled one.
  void result.then(mark, mark);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(settled, false, "the second next() waits on the stalled body");
  return { result };
}

describe("return() on an MSW request body decoder", () => {
  for (const decoder of DECODERS) {
    test(
      `${decoder.name}: while a read is pending, cancels the body and settles both calls`,
      NEVER_HANGS,
      async () => {
        const source = stalledSource(decoder.chunk);
        const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = await parkedNext(iterator);
        assert.ok(iterator.return !== undefined);
        const returned = iterator.return(RETURNED);
        assert.deepEqual(await Promise.all([pending.result, returned]), [
          { done: true, value: undefined },
          { done: true, value: RETURNED },
        ]);
        assert.deepEqual(source.cancelled, [undefined]);
      },
    );

    test(
      `${decoder.name}: on a branch of a teed body, while a read is pending, settles though the branch's cancel never does`,
      NEVER_HANGS,
      async () => {
        // MSW hands a resolver one branch of a teed request body, and the other branch nobody reads keeps the cancel from settling.
        const source = stalledSource(decoder.chunk);
        const [read, kept] = source.stream.tee();
        const iterator = decoder.decode(read)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = await parkedNext(iterator);
        assert.ok(iterator.return !== undefined);
        const returned = iterator.return(RETURNED);
        assert.deepEqual(await Promise.all([pending.result, returned]), [
          { done: true, value: undefined },
          { done: true, value: RETURNED },
        ]);
        assert.deepEqual(source.cancelled, []);
        // The body is cancelled once both branches are, with both reasons: the decoder's cancel of its branch, then this one.
        await kept.cancel("done");
        assert.deepEqual(source.cancelled, [[undefined, "done"]]);
      },
    );

    test(
      `${decoder.name}: a chunk already read when return() is called still yields its item`,
      NEVER_HANGS,
      async () => {
        // The second chunk is queued, so the second read takes it at once and has it before return() cancels the body.
        const source = stalledSource(decoder.head, decoder.tail);
        const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = iterator.next();
        assert.ok(iterator.return !== undefined);
        const returned = iterator.return();
        assert.deepEqual(await Promise.all([pending, returned]), [
          { done: false, value: decoder.second },
          { done: true, value: undefined },
        ]);
        assert.deepEqual(source.cancelled, [undefined]);
        assert.deepEqual(await iterator.next(), { done: true, value: undefined });
      },
    );

    test(
      `${decoder.name}: a chunk of two items arriving under a pending next() yields the first, and return() ends the stream there`,
      NEVER_HANGS,
      async () => {
        const source = stalledSource(decoder.head);
        const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = await parkedNext(iterator);
        source.enqueue(decoder.pair);
        assert.ok(iterator.return !== undefined);
        const returned = iterator.return(RETURNED);
        assert.deepEqual(await Promise.all([pending.result, returned]), [
          { done: false, value: decoder.second },
          { done: true, value: RETURNED },
        ]);
        assert.deepEqual(source.cancelled, [undefined]);
        assert.deepEqual(await iterator.next(), { done: true, value: undefined });
      },
    );

    test(`${decoder.name}: before the first next(), leaves the body untouched`, async () => {
      const source = stalledSource(decoder.chunk);
      const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
      assert.ok(iterator.return !== undefined);
      assert.deepEqual(await iterator.return(RETURNED), { done: true, value: RETURNED });
      assert.equal(source.stream.locked, false);
      assert.deepEqual(source.cancelled, []);
      assert.deepEqual(await iterator.next(), { done: true, value: undefined });
    });

    test(`${decoder.name}: throw() rejects with its error and cancels the body`, async () => {
      const source = stalledSource(decoder.chunk);
      const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
      assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
      const error = new Error("resolver failed");
      assert.ok(iterator.throw !== undefined);
      await assert.rejects(iterator.throw(error), (thrown: unknown) => thrown === error);
      assert.deepEqual(source.cancelled, [undefined]);
    });

    test(
      `${decoder.name}: throw() while a read is pending cancels the body, settles the pending next() as done and rejects with its error`,
      NEVER_HANGS,
      async () => {
        const source = stalledSource(decoder.chunk);
        const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = await parkedNext(iterator);
        const error = new Error("resolver failed");
        assert.ok(iterator.throw !== undefined);
        const thrown = iterator.throw(error);
        assert.deepEqual(await pending.result, { done: true, value: undefined });
        await assert.rejects(thrown, (reason: unknown) => reason === error);
        assert.deepEqual(source.cancelled, [undefined]);
      },
    );

    test(
      `${decoder.name}: throw() with a chunk already read yields its item and rejects at that item`,
      NEVER_HANGS,
      async () => {
        const source = stalledSource(decoder.head, decoder.tail);
        const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = iterator.next();
        const error = new Error("resolver failed");
        assert.ok(iterator.throw !== undefined);
        const thrown = iterator.throw(error);
        assert.deepEqual(await pending, { done: false, value: decoder.second });
        await assert.rejects(thrown, (reason: unknown) => reason === error);
        assert.deepEqual(source.cancelled, [undefined]);
        assert.deepEqual(await iterator.next(), { done: true, value: undefined });
      },
    );

    test(`${decoder.name}: throw() before the first next() rejects with its error and leaves the body untouched`, async () => {
      const source = stalledSource(decoder.chunk);
      const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
      const error = new Error("resolver failed");
      assert.ok(iterator.throw !== undefined);
      await assert.rejects(iterator.throw(error), (reason: unknown) => reason === error);
      assert.equal(source.stream.locked, false);
      assert.deepEqual(source.cancelled, []);
    });
  }

  test("decodeSequenceBody stays its own iterator, so asking for it again resumes rather than fails", async () => {
    const items = decodeSequenceBody(stalledSource("1\n2\n").stream, "json-lines", BODY_SOURCE);
    assert.deepEqual(await items[Symbol.asyncIterator]().next(), { done: false, value: 1 });
    assert.deepEqual(await items[Symbol.asyncIterator]().next(), { done: false, value: 2 });
  });
});

describe("the iterator an MSW request body decoder returns", () => {
  for (const decoder of DECODERS) {
    test(`${decoder.name}: Array.fromAsync over the iterator yields every item`, async () => {
      const iterator = decoder.decode(closedSource(decoder.complete))[Symbol.asyncIterator]();
      assert.deepEqual(await Array.fromAsync(iterator), decoder.items);
    });

    test(`${decoder.name}: for await over the iterator yields every item`, async () => {
      const iterator = decoder.decode(closedSource(decoder.complete))[Symbol.asyncIterator]();
      assert.ok(isAsyncIterable(iterator), "the iterator is async iterable");
      const items: unknown[] = [];
      for await (const item of iterator) {
        items.push(item);
      }
      assert.deepEqual(items, decoder.items);
    });

    test(`${decoder.name}: the iterator's [Symbol.asyncIterator]() returns the iterator`, () => {
      const iterator = decoder.decode(closedSource(decoder.complete))[Symbol.asyncIterator]();
      assert.ok(isAsyncIterable(iterator), "the iterator is async iterable");
      assert.equal(iterator[Symbol.asyncIterator](), iterator);
    });

    test(`${decoder.name}: await using after one item cancels the body`, NEVER_HANGS, async () => {
      const source = stalledSource(decoder.chunk);
      const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
      assert.ok(isAsyncDisposable(iterator), "the iterator is async disposable");
      {
        await using disposable = iterator;
        assert.deepEqual(await disposable.next(), { done: false, value: decoder.first });
      }
      assert.deepEqual(source.cancelled, [undefined]);
      assert.deepEqual(await iterator.next(), { done: true, value: undefined });
    });

    test(
      `${decoder.name}: [Symbol.asyncDispose]() while a read is pending cancels the body and resolves undefined`,
      NEVER_HANGS,
      async () => {
        const source = stalledSource(decoder.chunk);
        const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = await parkedNext(iterator);
        assert.ok(isAsyncDisposable(iterator), "the iterator is async disposable");
        const disposed = iterator[Symbol.asyncDispose]();
        assert.deepEqual(await Promise.all([pending.result, disposed]), [
          { done: true, value: undefined },
          undefined,
        ]);
        assert.deepEqual(source.cancelled, [undefined]);
      },
    );
  }
});
