import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";

import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";

import {
  decodeSequenceBody,
  projectRequestBody,
  type RequestBodyDescriptor,
} from "../msw-project.ts";
import { OastsHandlerError, respondWith } from "../msw-runtime.ts";
import { encodeJsonLines } from "../serialize.ts";
import { createTransport, execute, iterableBody, type OperationDescriptor } from "../transport.ts";
import { isDocumented } from "./result-narrowing.ts";
import {
  SEQUENCE_DECODE_VECTORS,
  SEQUENCE_ENCODE_VECTORS,
  type SequenceFraming,
} from "./vectors-sequential.ts";

const ENCODER = new TextEncoder();
// A teardown that waits on a cancel which never settles fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;

const PAYLOADS = {
  "application/jsonl": "json-lines",
  "application/json-seq": "json-seq",
  "text/event-stream": "sse-json",
  "text/event-stream; charset=utf-8": "sse-text",
} as const;

const CONTENT_TYPES = {
  "json-lines": "application/jsonl",
  "json-seq": "application/json-seq",
  "sse-json": "text/event-stream",
  "sse-text": "text/event-stream; charset=utf-8",
} as const;

async function* fromArray(items: readonly unknown[]): AsyncGenerator {
  yield* items;
}

describe("respondWith sequence encode vectors", () => {
  for (const vector of SEQUENCE_ENCODE_VECTORS) {
    for (const [spelling, source] of [
      ["a synchronous iterable", (): Iterable<unknown> => vector.items],
      ["an asynchronous iterable", (): AsyncIterable<unknown> => fromArray(vector.items)],
    ] as const) {
      test(`${vector.cite}: ${vector.description} (${spelling})`, async () => {
        const contentType = CONTENT_TYPES[vector.encoding];
        const response = respondWith(200, contentType, source(), PAYLOADS);
        assert.equal(response.headers.get("Content-Type"), contentType);
        if (vector.outcome.kind === "bytes") {
          assert.equal(await response.text(), vector.outcome.text);
          return;
        }
        await assert.rejects(response.text(), vector.outcome.message);
      });
    }
  }
});

describe("respondWith sequential bodies", () => {
  test("a ReadableStream passes through untouched as pre-framed bytes", async () => {
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(ENCODER.encode("not reframed"));
        controller.close();
      },
    });
    const response = respondWith(200, "application/jsonl", stream, PAYLOADS);
    assert.equal(await response.text(), "not reframed");
  });

  test("an absent body is an empty response", async () => {
    assert.equal(await respondWith(200, "application/jsonl", undefined, PAYLOADS).text(), "");
    assert.equal(await respondWith(200, "application/json-seq", null, PAYLOADS).text(), "");
  });

  for (const [label, body] of [
    ["a string", "1\n"],
    ["a number", 1],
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
        () => respondWith(200, "application/jsonl", body, PAYLOADS),
        /must be an iterable of items or a ReadableStream/u,
      );
    });
  }

  for (const [label, item, message] of [
    ["an item that is not an object", 1, /event object with data/u],
    ["a null item", null, /event object with data/u],
    ["an event with no data", { event: "e" }, /event object with data/u],
    ["an event type that is not a string", { data: 1, event: 1 }, /event field must be a string/u],
    ["an event type carrying LF", { data: 1, event: "a\nb" }, /cannot be framed/u],
    ["an id carrying NUL", { data: 1, id: "a\u0000b" }, /cannot be framed/u],
    ["a retry that is not a number", { data: 1, retry: "1" }, /non-negative safe integer/u],
    ["a retry that is not an integer", { data: 1, retry: 1.5 }, /non-negative safe integer/u],
    ["a negative retry", { data: 1, retry: -1 }, /non-negative safe integer/u],
  ] as const) {
    test(`a JSON-data event: ${label} is refused`, async () => {
      const response = respondWith(200, "text/event-stream", [item], PAYLOADS);
      await assert.rejects(response.text(), message);
    });
  }

  test("an event type carrying NUL is framed, because only id is sensitive to it", async () => {
    const response = respondWith(
      200,
      "text/event-stream",
      [{ data: 1, event: "a\u0000b" }],
      PAYLOADS,
    );
    assert.equal(await response.text(), "event: a\u0000b\ndata: 1\n\n");
  });

  test("a text-data event writes an id its item schema types as a scalar as that scalar's text", async () => {
    const response = respondWith(
      200,
      "text/event-stream; charset=utf-8",
      [
        { data: "a", id: 42 },
        { data: "b", id: 9007199254740993n },
        { data: "c", id: false },
        { data: "d", id: "7" },
      ],
      PAYLOADS,
    );
    assert.equal(
      await response.text(),
      "id: 42\ndata: a\n\nid: 9007199254740993\ndata: b\n\nid: false\ndata: c\n\nid: 7\ndata: d\n\n",
    );
  });

  for (const [label, id, message] of [
    ["a NaN id", Number.NaN, /id field must be a finite number/u],
    ["an infinite id", Infinity, /id field must be a finite number/u],
    ["a null id", null, /id field must be a string, number, boolean or bigint/u],
    ["an object id", {}, /id field must be a string, number, boolean or bigint/u],
  ] as const) {
    test(`a text-data event: ${label} is refused`, async () => {
      const response = respondWith(
        200,
        "text/event-stream; charset=utf-8",
        [{ data: "x", id }],
        PAYLOADS,
      );
      await assert.rejects(response.text(), message);
    });
  }

  test("a JSON-data event keeps its id the string its envelope carries", async () => {
    const response = respondWith(200, "text/event-stream", [{ data: 1, id: 42 }], PAYLOADS);
    await assert.rejects(response.text(), /id field must be a string$/u);
  });

  test("optional members that are present but undefined are absent", async () => {
    const response = respondWith(
      200,
      "text/event-stream",
      [{ data: 1, event: undefined, id: undefined, retry: undefined }],
      PAYLOADS,
    );
    assert.equal(await response.text(), "data: 1\n\n");
  });
});

type ClosableSource = {
  readonly iterable: AsyncIterable<unknown> | Iterable<unknown>;
  readonly returned: () => unknown;
};

const NOT_RETURNED = Symbol("not returned");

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

describe("respondWith sequential teardown", () => {
  for (const kind of ["sync", "async"] as const) {
    test(`cancelling the body returns a ${kind} source`, async () => {
      const source = closableSource(kind, 1);
      const response = respondWith(200, "application/jsonl", source.iterable, PAYLOADS);
      assert.ok(response.body !== null);
      const reader = response.body.getReader();
      await reader.read();
      await reader.cancel("done reading");

      assert.equal(source.returned(), "done reading");
    });

    test(`an item that cannot be framed still closes a ${kind} source`, async () => {
      const source = closableSource(kind, undefined);
      const response = respondWith(200, "application/json-seq", source.iterable, PAYLOADS);
      await assert.rejects(response.text(), /not JSON-serializable/u);

      assert.notEqual(source.returned(), NOT_RETURNED);
    });
  }

  test("a source that throws while closing does not replace the failure being reported", async () => {
    const items: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: () => Promise.resolve({ done: false, value: undefined }),
        return: () => Promise.reject(new Error("cleanup exploded")),
      }),
    };
    await assert.rejects(
      respondWith(200, "application/jsonl", items, PAYLOADS).text(),
      /not JSON-serializable/u,
    );
  });

  test("a source whose return throws synchronously does not replace the failure", async () => {
    const items: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: () => Promise.resolve({ done: false, value: undefined }),
        return: () => {
          throw new Error("cleanup exploded synchronously");
        },
      }),
    };
    await assert.rejects(
      respondWith(200, "application/jsonl", items, PAYLOADS).text(),
      /not JSON-serializable/u,
    );
  });

  test("a source with no return method is neither closed on failure nor on cancel", async () => {
    const failing: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: () => Promise.resolve({ done: false, value: undefined }),
      }),
    };
    await assert.rejects(
      respondWith(200, "application/jsonl", failing, PAYLOADS).text(),
      /not JSON-serializable/u,
    );

    const endless: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({ next: () => Promise.resolve({ done: false, value: 1 }) }),
    };
    const body = respondWith(200, "application/jsonl", endless, PAYLOADS).body;
    assert.ok(body !== null);
    const reader = body.getReader();
    await reader.read();
    await reader.cancel("done reading");
  });
});

const BODY_SOURCE = {
  logicalSourceId: "$single",
  jsonPointer: "/paths/~1items/post/requestBody",
} as const;

const MEDIA_SOURCE = {
  logicalSourceId: "$single",
  jsonPointer: "/paths/~1items/post/requestBody/content/application~1jsonl",
} as const;

function chunkedBody(chunks: readonly (readonly number[])[]): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(Uint8Array.from(chunk));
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

/** The items received before the iteration rejected, and what it rejected with. */
async function collectUntilFailure(
  items: AsyncIterable<unknown>,
): Promise<{ readonly seen: unknown[]; readonly failure: unknown }> {
  const seen: unknown[] = [];
  try {
    for await (const item of items) {
      seen.push(item);
    }
  } catch (failure: unknown) {
    return { seen, failure };
  }
  return { seen, failure: undefined };
}

function assertBodyDecodeFailure(failure: unknown, cause: unknown = SyntaxError): void {
  assert.ok(failure instanceof OastsHandlerError);
  assert.equal(failure.code, "body-decode");
  assert.deepEqual(failure.sourcePointer, MEDIA_SOURCE);
  assert.deepEqual(failure.applicationPath, ["body"]);
  if (typeof cause === "function") {
    assert.ok(failure.cause instanceof cause);
  } else {
    assert.equal(failure.cause, cause);
  }
}

describe("decodeSequenceBody vectors", () => {
  // Driven through a stream whose chunks the test controls: a Request may re-chunk its body, which would leave the chunk-boundary vectors untested.
  for (const vector of SEQUENCE_DECODE_VECTORS) {
    test(`${vector.cite}: ${vector.description}`, async () => {
      const skipped: string[] = [];
      const items = decodeSequenceBody(
        chunkedBody(vector.chunks),
        vector.framing,
        MEDIA_SOURCE,
        (record, cause) => {
          assert.ok(cause instanceof SyntaxError);
          skipped.push(record);
        },
      );
      const { seen, failure } = await collectUntilFailure(items);
      if (vector.outcome.kind === "items") {
        assert.equal(failure, undefined);
        assert.deepEqual(seen, vector.outcome.items);
        assert.deepEqual(skipped, vector.outcome.skipped ?? []);
        return;
      }
      assert.equal(seen.length, vector.outcome.itemsYielded);
      assertBodyDecodeFailure(failure);
    });
  }
});

describe("decodeSequenceBody", () => {
  const MALFORMED = Array.from(ENCODER.encode("\u001e1\n\u001e{\n\u001e2\n"));

  test("a JSON text sequence record that does not parse is skipped unreported when no callback is given", async () => {
    const items = decodeSequenceBody(chunkedBody([MALFORMED]), "json-seq", MEDIA_SOURCE);
    assert.deepEqual(await collect(items), [1, 2]);
  });

  test("a skip callback that throws fails the iteration with body-decode", async () => {
    const refusal = new Error("too many skipped");
    const { seen, failure } = await collectUntilFailure(
      decodeSequenceBody(chunkedBody([MALFORMED]), "json-seq", MEDIA_SOURCE, () => {
        throw refusal;
      }),
    );
    assert.deepEqual(seen, [1]);
    assertBodyDecodeFailure(failure, refusal);
  });

  test("a null body is a sequence of no items", async () => {
    assert.deepEqual(await collect(decodeSequenceBody(null, "json-lines", MEDIA_SOURCE)), []);
  });

  test("a body another reader holds is a body-decode failure", async () => {
    const body = chunkedBody([[0x31, 0x0a]]);
    body.getReader();
    const { failure } = await collectUntilFailure(
      decodeSequenceBody(body, "json-seq", MEDIA_SOURCE),
    );
    assertBodyDecodeFailure(failure, TypeError);
  });

  test("a read failure is a body-decode failure carrying the read's cause", async () => {
    const cause = new Error("socket died");
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(ENCODER.encode("1\n"));
      },
      pull(controller) {
        controller.error(cause);
      },
    });
    const { seen, failure } = await collectUntilFailure(
      decodeSequenceBody(body, "json-lines", MEDIA_SOURCE),
    );
    assert.deepEqual(seen, [1]);
    assertBodyDecodeFailure(failure, cause);
  });

  test("bytes that are not UTF-8 decode as U+FFFD, a character split across chunks intact", async () => {
    // `"<FF>"`, then `"é"` with its two UTF-8 bytes (C3 A9) in separate chunks, then `"<C3>"` with no continuation byte.
    const body = chunkedBody([
      [0x22, 0xff, 0x22, 0x0a, 0x22, 0xc3],
      [0xa9, 0x22, 0x0a, 0x22, 0xc3, 0x22, 0x0a],
    ]);
    assert.deepEqual(await collect(decodeSequenceBody(body, "json-lines", MEDIA_SOURCE)), [
      "\ufffd",
      "\u00e9",
      "\ufffd",
    ]);
  });

  test("breaking out of the iteration cancels the body", async () => {
    let cancelled = false;
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(ENCODER.encode("1\n2\n"));
      },
      cancel() {
        cancelled = true;
      },
    });
    for await (const item of decodeSequenceBody(body, "json-lines", MEDIA_SOURCE)) {
      assert.equal(item, 1);
      break;
    }
    assert.equal(cancelled, true);
  });

  test(
    "breaking out of a branch of a teed body ends the iteration, though its cancel never settles",
    NEVER_HANGS,
    async () => {
      // MSW hands a resolver one branch of a teed request body, and the other branch nobody reads keeps the cancel from settling.
      const cancelled: unknown[] = [];
      const [read, kept] = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(ENCODER.encode("1\n2\n"));
        },
        cancel(reason) {
          cancelled.push(reason);
        },
      }).tee();
      const seen: unknown[] = [];
      for await (const item of decodeSequenceBody(read, "json-lines", MEDIA_SOURCE)) {
        seen.push(item);
        break;
      }
      assert.deepEqual(seen, [1]);
      assert.deepEqual(cancelled, []);
      // The body is cancelled once both branches are, with both reasons: the decoder's own cancel of its branch, then this one.
      await kept.cancel("done");
      assert.deepEqual(cancelled, [[undefined, "done"]]);
    },
  );

  test(
    "a failure on a branch of a teed body reaches the resolver, though its cancel never settles",
    NEVER_HANGS,
    async () => {
      // The source stays open: a tee settles a branch's cancel once its source closes or errors, which would hide a teardown that waits on it.
      const cancelled: unknown[] = [];
      const [read, kept] = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(ENCODER.encode('{"a":1}\nnope\n'));
        },
        cancel(reason) {
          cancelled.push(reason);
        },
      }).tee();
      const { seen, failure } = await collectUntilFailure(
        decodeSequenceBody(read, "json-lines", MEDIA_SOURCE),
      );
      assert.deepEqual(seen, [{ a: 1 }]);
      assertBodyDecodeFailure(failure);
      assert.deepEqual(cancelled, []);
      await kept.cancel("done");
      assert.deepEqual(cancelled, [[undefined, "done"]]);
    },
  );
});

function sequenceDescriptor(
  framing: SequenceFraming,
  media: string,
): RequestBodyDescriptor & { readonly required: true } {
  return {
    required: true,
    discriminated: false,
    sourcePointer: BODY_SOURCE,
    media: [{ media, kind: framing, sourcePointer: MEDIA_SOURCE }],
  };
}

function assertItems(value: unknown): asserts value is AsyncIterable<unknown> {
  assert.ok(typeof value === "object" && value !== null && Symbol.asyncIterator in value);
}

function sequenceRequest(contentType: string, body: string): Request {
  return new Request("https://api.test/items", {
    method: "POST",
    headers: { "Content-Type": contentType },
    body,
  });
}

describe("projectRequestBody with a sequential body", () => {
  test("a JSON Lines body projects onto its decoded items", async () => {
    const body = await projectRequestBody(
      sequenceRequest("application/jsonl", '{"a":1}\n2\n'),
      sequenceDescriptor("json-lines", "application/jsonl"),
    );
    assertItems(body);
    assert.deepEqual(await collect(body), [{ a: 1 }, 2]);
  });

  test("a JSON text sequence body projects onto its decoded items", async () => {
    const body = await projectRequestBody(
      sequenceRequest("application/geo+json-seq", '\u001e{"type":"Point"}\n'),
      sequenceDescriptor("json-seq", "application/geo+json-seq"),
    );
    assertItems(body);
    assert.deepEqual(await collect(body), [{ type: "Point" }]);
  });

  test("a zero-byte body is a sequence of no items, not a missing body", async () => {
    const body = await projectRequestBody(
      sequenceRequest("application/jsonl", ""),
      sequenceDescriptor("json-lines", "application/jsonl"),
    );
    assertItems(body);
    assert.deepEqual(await collect(body), []);
  });

  test("a malformed item rejects the iteration with a body-decode error", async () => {
    const body = await projectRequestBody(
      sequenceRequest("application/jsonl", "1\nnope\n"),
      sequenceDescriptor("json-lines", "application/jsonl"),
    );
    assertItems(body);
    const { seen, failure } = await collectUntilFailure(body);
    assert.deepEqual(seen, [1]);
    assertBodyDecodeFailure(failure);
  });
});

const UPLOAD_ITEMS: OperationDescriptor = {
  operationId: "uploadItems",
  method: "POST",
  path: [[{ kind: "literal", text: "/items" }]],
  params: [],
  body: iterableBody("application/jsonl", encodeJsonLines),
  accept: null,
  credentialHeaders: [],
  security: null,
  responses: [
    {
      match: "204",
      kind: "exact",
      status: 204,
      bodyless: true,
      media: [],
      hasContentTypeDiscriminant: false,
    },
  ],
  baseUrl: { kind: "literal", value: "https://api.test" },
  fetchDefaults: {},
};

const END_NOT_SET = (): void => {};

describe("a JSON Lines request body over setupServer", () => {
  // No `fetch` is passed, so the transport reaches the global one MSW patches at call time.
  const transport = createTransport({});
  const server = setupServer();

  before(() => {
    server.listen({ onUnhandledFrame: "error" });
  });

  after(() => {
    server.close();
  });

  test(
    "a resolver that breaks after the first item answers while the body is still open",
    NEVER_HANGS,
    async (t) => {
      // One complete line, then a body that ends only when the test is torn down.
      let end = END_NOT_SET;
      const ended = new Promise<void>((resolve) => {
        end = resolve;
      });
      t.after(() => {
        end();
      });
      const body = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(ENCODER.encode('{"a":1}\n'));
        },
        async pull(controller) {
          await ended;
          controller.close();
        },
      });
      const received: unknown[] = [];
      let handlerFailure: unknown = null;
      server.use(
        http.post("https://api.test/items", async ({ request }) => {
          try {
            const items = await projectRequestBody(
              request,
              sequenceDescriptor("json-lines", "application/jsonl"),
            );
            assertItems(items);
            for await (const item of items) {
              received.push(item);
              break;
            }
          } catch (error: unknown) {
            handlerFailure = error;
          }
          return new HttpResponse(null, { status: 204 });
        }),
      );
      const result = await execute(transport, UPLOAD_ITEMS, { body });
      assert.equal(handlerFailure, null);
      assert.deepEqual(received, [{ a: 1 }]);
      assert.ok(isDocumented(result));
      assert.ok(result.ok);
      assert.equal(result.status, 204);
    },
  );

  test(
    "a resolver whose body fails after the first item answers while the body is still open",
    NEVER_HANGS,
    async (t) => {
      // A good line and a bad one, then a body that ends only when the test is torn down, since a body that closed or errored would settle the cancel of MSW's teed branch.
      let end = END_NOT_SET;
      const ended = new Promise<void>((resolve) => {
        end = resolve;
      });
      t.after(() => {
        end();
      });
      const body = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(ENCODER.encode('{"a":1}\nnope\n'));
        },
        async pull(controller) {
          await ended;
          controller.close();
        },
      });
      let received: unknown[] = [];
      let handlerFailure: unknown = null;
      server.use(
        http.post("https://api.test/items", async ({ request }) => {
          const items = await projectRequestBody(
            request,
            sequenceDescriptor("json-lines", "application/jsonl"),
          );
          assertItems(items);
          ({ seen: received, failure: handlerFailure } = await collectUntilFailure(items));
          return new HttpResponse(null, { status: 204 });
        }),
      );
      const result = await execute(transport, UPLOAD_ITEMS, { body });
      assert.deepEqual(received, [{ a: 1 }]);
      assertBodyDecodeFailure(handlerFailure);
      assert.ok(isDocumented(result));
      assert.ok(result.ok);
      assert.equal(result.status, 204);
    },
  );
});
