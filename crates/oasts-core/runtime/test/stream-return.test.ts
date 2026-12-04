import assert from "node:assert/strict";
import { createServer } from "node:http";
import { describe, test } from "node:test";

import { decodeJsonSequence, decodeMultipartStream, decodeSseStream } from "../serialize.ts";
import { isAsyncDisposable, isAsyncIterable } from "./async-iteration.ts";
import { DEFAULT_SLOT, MULTIPART_STREAM_DEFAULT_LIMIT } from "./vectors-multipart-stream.ts";

const ENCODER = new TextEncoder();
// A `return()` queued behind a read that never settles fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;
const RETURNED = "stopped by the consumer";
const ABORTED = "aborted by the caller";

type Decoder = {
  readonly name: string;
  readonly decode: (
    body: ReadableStream<Uint8Array>,
    signal?: AbortSignal,
  ) => AsyncIterable<unknown>;
  // One complete item followed by the start of another, which only more bytes or the end of the body would complete.
  readonly chunk: string;
  readonly first: unknown;
  // A chunk that completes exactly the first item, and chunks that, after it, complete exactly the second item, the second and third items, and no item at all.
  readonly head: string;
  readonly tail: string;
  readonly pair: string;
  readonly partial: string;
  readonly second: unknown;
  // The stream failure the decoder reports for a body that fails with `cause` after yielding its first item.
  readonly failure: (cause: unknown) => unknown;
  // A whole body of two items, ended as the decoder expects, and the items it decodes to.
  readonly complete: string;
  readonly items: readonly unknown[];
};

// Each trailing fragment is one the decoder would act on if a cancel-induced end were taken for the end of the body: the JSON Lines and multipart ones fail, and the JSON text sequence one is a whole value that only its terminator is missing, so it would be yielded.
// SSE never flushes a frame at the end of the body, so its row cannot tell the two ends apart.
const DECODERS: readonly Decoder[] = [
  {
    name: "decodeJsonSequence (JSON Lines)",
    decode: (body, signal = new AbortController().signal) =>
      decodeJsonSequence(body, signal, "json-lines", null),
    chunk: '{"a":1}\n{"b"',
    first: { a: 1 },
    head: '{"a":1}\n',
    tail: '{"b":2}\n',
    pair: '{"b":2}\n{"c":3}\n',
    partial: '{"b"',
    second: { b: 2 },
    failure: (cause) => ({ kind: "sequence", itemsYielded: 1, cause }),
    complete: '{"a":1}\n{"b":2}\n',
    items: [{ a: 1 }, { b: 2 }],
  },
  {
    name: "decodeJsonSequence (JSON text sequence)",
    decode: (body, signal = new AbortController().signal) =>
      decodeJsonSequence(body, signal, "json-seq", null),
    chunk: '\u001e{"a":1}\n\u001e{"b":2}',
    first: { a: 1 },
    // A record ends at the record separator that starts the next one.
    head: '\u001e{"a":1}\n\u001e',
    tail: '{"b":2}\n\u001e',
    pair: '{"b":2}\n\u001e{"c":3}\n\u001e',
    partial: '{"b":2}\n',
    second: { b: 2 },
    failure: (cause) => ({ kind: "sequence", itemsYielded: 1, cause }),
    complete: '\u001e{"a":1}\n\u001e{"b":2}\n',
    items: [{ a: 1 }, { b: 2 }],
  },
  {
    name: "decodeSseStream",
    decode: (body, signal = new AbortController().signal) => decodeSseStream(body, signal, null),
    chunk: "data: 1\n\ndata: 2",
    first: { data: 1 },
    head: "data: 1\n\n",
    tail: "data: 2\n\n",
    pair: "data: 2\n\ndata: 3\n\n",
    partial: "data: 2",
    second: { data: 2 },
    failure: (cause) => ({ kind: "sse", eventsYielded: 1, cause }),
    complete: "data: 1\n\ndata: 2\n\n",
    items: [{ data: 1 }, { data: 2 }],
  },
  {
    name: "decodeMultipartStream",
    decode: (body, signal = new AbortController().signal) =>
      decodeMultipartStream(
        body,
        signal,
        [["boundary", "b"]],
        { slot: DEFAULT_SLOT, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
        null,
      ),
    chunk: "--b\r\n\r\none\r\n--b\r\n\r\ntw",
    first: ENCODER.encode("one"),
    // A part ends at the delimiter after it, and each of these parts has an empty header block.
    head: "--b\r\n\r\none\r\n--b\r\n",
    tail: "\r\ntwo\r\n--b\r\n",
    pair: "\r\ntwo\r\n--b\r\n\r\nthree\r\n--b\r\n",
    partial: "\r\ntw",
    second: ENCODER.encode("two"),
    failure: (cause) => ({ kind: "sequence", itemsYielded: 1, cause }),
    complete: "--b\r\n\r\none\r\n--b\r\n\r\ntwo\r\n--b--\r\n",
    items: [ENCODER.encode("one"), ENCODER.encode("two")],
  },
];

type StalledSource = {
  readonly stream: ReadableStream<Uint8Array>;
  readonly cancelled: unknown[];
  // Delivers one more chunk, settling a read that is waiting for it.
  readonly enqueue: (chunk: string) => void;
  // Errors the body, rejecting a read that is waiting on it.
  readonly fail: (reason: unknown) => void;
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
  const fail = (reason: unknown): void => {
    assert.ok(source !== null);
    source.error(reason);
  };
  return { stream, cancelled, enqueue, fail };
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

    for (const order of ["abort, then return()", "return(), then abort"] as const) {
      // The cancel reason the body receives is that of whichever came first.
      const cancelledWith = order === "abort, then return()" ? ABORTED : undefined;
      const stopBoth = (
        controller: AbortController,
        iterator: AsyncIterator<unknown>,
      ): Promise<IteratorResult<unknown>> => {
        assert.ok(iterator.return !== undefined);
        if (order === "abort, then return()") {
          controller.abort(ABORTED);
          return iterator.return(RETURNED);
        }
        const returned = iterator.return(RETURNED);
        controller.abort(ABORTED);
        return returned;
      };

      test(
        `${decoder.name}: ${order} in the tick a chunk of two items arrives yields the first, never the abort reason`,
        NEVER_HANGS,
        async () => {
          const controller = new AbortController();
          const source = stalledSource(decoder.head);
          const iterator = decoder.decode(source.stream, controller.signal)[Symbol.asyncIterator]();
          assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
          const pending = await parkedNext(iterator);
          source.enqueue(decoder.pair);
          const returned = stopBoth(controller, iterator);
          assert.deepEqual(await Promise.all([pending.result, returned]), [
            { done: false, value: decoder.second },
            { done: true, value: RETURNED },
          ]);
          assert.deepEqual(source.cancelled, [cancelledWith]);
          assert.deepEqual(await iterator.next(), { done: true, value: undefined });
        },
      );

      test(
        `${decoder.name}: ${order} in the tick a chunk completing no item arrives settles as done, never the abort reason`,
        NEVER_HANGS,
        async () => {
          const controller = new AbortController();
          const source = stalledSource(decoder.head);
          const iterator = decoder.decode(source.stream, controller.signal)[Symbol.asyncIterator]();
          assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
          const pending = await parkedNext(iterator);
          source.enqueue(decoder.partial);
          const returned = stopBoth(controller, iterator);
          assert.deepEqual(await Promise.all([pending.result, returned]), [
            { done: true, value: undefined },
            { done: true, value: RETURNED },
          ]);
          assert.deepEqual(source.cancelled, [cancelledWith]);
        },
      );
    }

    test(
      `${decoder.name}: a body failing in the same tick as return() while a read is pending rejects the pending next() with the stream failure`,
      NEVER_HANGS,
      async () => {
        const source = stalledSource(decoder.head);
        const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = await parkedNext(iterator);
        const cause = new Error("upstream broke");
        source.fail(cause);
        assert.ok(iterator.return !== undefined);
        const settled = await Promise.allSettled([pending.result, iterator.return()]);
        assert.deepEqual(settled, [
          { status: "rejected", reason: decoder.failure(cause) },
          { status: "fulfilled", value: { done: true, value: undefined } },
        ]);
        const [failed] = settled;
        assert.ok(
          failed.status === "rejected" &&
            typeof failed.reason === "object" &&
            failed.reason !== null &&
            "cause" in failed.reason &&
            failed.reason.cause === cause,
          "the stream failure carries the body's own error",
        );
        assert.deepEqual(await iterator.next(), { done: true, value: undefined });
      },
    );

    test(
      `${decoder.name}: a body failing in the same tick as throw() while a read is pending rejects the pending next() with the stream failure`,
      NEVER_HANGS,
      async () => {
        const source = stalledSource(decoder.head);
        const iterator = decoder.decode(source.stream)[Symbol.asyncIterator]();
        assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
        const pending = await parkedNext(iterator);
        const cause = new Error("upstream broke");
        const error = new Error("consumer failed");
        source.fail(cause);
        assert.ok(iterator.throw !== undefined);
        const settled = await Promise.allSettled([pending.result, iterator.throw(error)]);
        assert.deepEqual(settled, [
          { status: "rejected", reason: decoder.failure(cause) },
          { status: "rejected", reason: error },
        ]);
        const [failed, thrown] = settled;
        assert.ok(
          failed.status === "rejected" &&
            typeof failed.reason === "object" &&
            failed.reason !== null &&
            "cause" in failed.reason &&
            failed.reason.cause === cause,
          "the stream failure carries the body's own error",
        );
        assert.ok(
          thrown.status === "rejected" && thrown.reason === error,
          "throw() rejects with its own error",
        );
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
      const error = new Error("consumer failed");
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
        const error = new Error("consumer failed");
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
        const error = new Error("consumer failed");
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
      const error = new Error("consumer failed");
      assert.ok(iterator.throw !== undefined);
      await assert.rejects(iterator.throw(error), (reason: unknown) => reason === error);
      assert.equal(source.stream.locked, false);
      assert.deepEqual(source.cancelled, []);
    });
  }
});

type StallingServer = AsyncDisposable & { readonly url: string };

/** A local HTTP server that answers every request by writing `head`, flushed, and then neither ends nor fails the response. */
async function stallingServer(head: string): Promise<StallingServer> {
  const server = createServer((_request, response) => {
    response.writeHead(200);
    response.write(head);
  });
  await new Promise<void>((resolve) => {
    server.listen(0, "127.0.0.1", resolve);
  });
  const address = server.address();
  assert.ok(typeof address === "object" && address !== null);
  return {
    url: `http://127.0.0.1:${address.port}/`,
    async [Symbol.asyncDispose]() {
      // The stalled response keeps its connection open, which `close()` alone would wait on forever.
      server.closeAllConnections();
      await new Promise((resolve) => {
        server.close(resolve);
      });
    },
  };
}

describe("return() and an abort in the same tick on a fetch response", () => {
  for (const decoder of DECODERS) {
    for (const order of ["abort, then return()", "return(), then abort"] as const) {
      test(
        `${decoder.name}: ${order} while a read is pending settles both calls as done`,
        NEVER_HANGS,
        async () => {
          // Abort first: `fetch` registered its own abort listener before the decoder's, so it errors the response body before the decoder's listener cancels it, the pending read rejects, and the guard on a rejected read lets the stop win over the abort.
          // `return()` first: its cancel closes the body before the abort lands, so the pending read resolves as done, and the stop is checked before the abort, so the stream ends there rather than rejecting with the abort reason.
          await using server = await stallingServer(decoder.head);
          const controller = new AbortController();
          const response = await fetch(server.url, { signal: controller.signal });
          assert.ok(response.body !== null);
          const iterator = decoder.decode(response.body, controller.signal)[Symbol.asyncIterator]();
          assert.deepEqual(await iterator.next(), { done: false, value: decoder.first });
          const pending = await parkedNext(iterator);
          assert.ok(iterator.return !== undefined);
          let returned: Promise<IteratorResult<unknown>>;
          if (order === "abort, then return()") {
            controller.abort(ABORTED);
            returned = iterator.return();
          } else {
            returned = iterator.return();
            controller.abort(ABORTED);
          }
          assert.deepEqual(await Promise.all([pending.result, returned]), [
            { done: true, value: undefined },
            { done: true, value: undefined },
          ]);
        },
      );
    }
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
