import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { decodeJsonSequence, decodeMultipartStream, decodeSseStream } from "../serialize.ts";
import { isAsyncDisposable, isAsyncIterable } from "./async-iteration.ts";
import { DEFAULT_SLOT, MULTIPART_STREAM_DEFAULT_LIMIT } from "./vectors-multipart-stream.ts";

const ENCODER = new TextEncoder();
// A `return()` queued behind a read that never settles fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;
const RETURNED = "stopped by the consumer";

type Decoder = {
  readonly name: string;
  readonly decode: (body: ReadableStream<Uint8Array>) => AsyncIterable<unknown>;
  // One complete item followed by the start of another, which only more bytes or the end of the body would complete.
  readonly chunk: string;
  readonly first: unknown;
  // A whole body of two items, ended as the decoder expects, and the items it decodes to.
  readonly complete: string;
  readonly items: readonly unknown[];
};

// Each trailing fragment is one the decoder would act on if a cancel-induced end were taken for the end of the body: the JSON Lines and multipart ones fail, and the JSON text sequence one is a whole value that only its terminator is missing, so it would be yielded.
// SSE never flushes a frame at the end of the body, so its row cannot tell the two ends apart.
const DECODERS: readonly Decoder[] = [
  {
    name: "decodeJsonSequence (JSON Lines)",
    decode: (body) => decodeJsonSequence(body, new AbortController().signal, "json-lines", null),
    chunk: '{"a":1}\n{"b"',
    first: { a: 1 },
    complete: '{"a":1}\n{"b":2}\n',
    items: [{ a: 1 }, { b: 2 }],
  },
  {
    name: "decodeJsonSequence (JSON text sequence)",
    decode: (body) => decodeJsonSequence(body, new AbortController().signal, "json-seq", null),
    chunk: '\u001e{"a":1}\n\u001e{"b":2}',
    first: { a: 1 },
    complete: '\u001e{"a":1}\n\u001e{"b":2}\n',
    items: [{ a: 1 }, { b: 2 }],
  },
  {
    name: "decodeSseStream",
    decode: (body) => decodeSseStream(body, new AbortController().signal, null),
    chunk: "data: 1\n\ndata: 2",
    first: { data: 1 },
    complete: "data: 1\n\ndata: 2\n\n",
    items: [{ data: 1 }, { data: 2 }],
  },
  {
    name: "decodeMultipartStream",
    decode: (body) =>
      decodeMultipartStream(
        body,
        new AbortController().signal,
        [["boundary", "b"]],
        { slot: DEFAULT_SLOT, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
        null,
      ),
    chunk: "--b\r\n\r\none\r\n--b\r\n\r\ntw",
    first: ENCODER.encode("one"),
    complete: "--b\r\n\r\none\r\n--b\r\n\r\ntwo\r\n--b--\r\n",
    items: [ENCODER.encode("one"), ENCODER.encode("two")],
  },
];

type StalledSource = { readonly stream: ReadableStream<Uint8Array>; readonly cancelled: unknown[] };

/** A body that delivers one chunk and then neither ends nor fails, logging every cancel reason it receives. */
function stalledSource(chunk: string): StalledSource {
  const cancelled: unknown[] = [];
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(ENCODER.encode(chunk));
    },
    cancel(reason: unknown) {
      cancelled.push(reason);
    },
  });
  return { stream, cancelled };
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

describe("return() on a stream decoder", () => {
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
        // One branch of a teed body, as a `fetch` wrapper that clones the response hands the client: cancelling it settles only once the other branch, never read here, is cancelled too.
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
      const error = new Error("consumer failed");
      assert.ok(iterator.throw !== undefined);
      await assert.rejects(iterator.throw(error), (thrown: unknown) => thrown === error);
      assert.deepEqual(source.cancelled, [undefined]);
    });
  }
});

describe("the iterator a stream decoder returns", () => {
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
