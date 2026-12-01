import assert from "node:assert/strict";
import { describe, test } from "node:test";

import type { StreamFailure } from "../result.ts";
import { decodeSseStream, encodeSseEvents, encodeSseTextEvents } from "../serialize.ts";
import { SSE_TEXT_DECODE_VECTORS } from "./vectors-sequential.ts";

const ENCODER = new TextEncoder();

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

async function rejectionOf(work: Promise<unknown>): Promise<unknown> {
  try {
    await work;
  } catch (error: unknown) {
    return error;
  }
  return undefined;
}

function isSseFailure(value: unknown): value is Extract<StreamFailure, { kind: "sse" }> {
  return (
    typeof value === "object" &&
    value !== null &&
    "kind" in value &&
    value.kind === "sse" &&
    "eventsYielded" in value &&
    "cause" in value
  );
}

async function readAll(stream: ReadableStream<Uint8Array>): Promise<string> {
  const decoder = new TextDecoder();
  let text = "";
  for await (const chunk of stream) {
    text += decoder.decode(chunk, { stream: true });
  }
  return text + decoder.decode();
}

describe("event-stream data mode vectors", () => {
  for (const vector of SSE_TEXT_DECODE_VECTORS) {
    test(`${vector.cite}: ${vector.description}`, async () => {
      const events = decodeSseStream(
        bodyOf(vector.chunks),
        new AbortController().signal,
        null,
        vector.data,
      );
      assert.deepEqual(await collect(events), vector.items);
    });
  }
});

describe("decodeSseStream in text mode", () => {
  test("the hook receives the whole framed event and its return value is the item", async () => {
    const seen: unknown[] = [];
    const events = decodeSseStream(
      bodyOf(["event: a\ndata: 1\n\ndata: 2\n\n"]),
      new AbortController().signal,
      (event: unknown) => {
        seen.push(event);
        return { checked: event };
      },
      "text",
    );

    assert.deepEqual(await collect(events), [
      { checked: { event: "a", data: "1" } },
      { checked: { data: "2" } },
    ]);
    assert.deepEqual(seen, [{ event: "a", data: "1" }, { data: "2" }]);
  });

  test("a hook failure is an SSE stream failure counting the events already yielded", async () => {
    const cause = new TypeError("not an acceptable event");
    const events = decodeSseStream(
      bodyOf(["data: ok\n\ndata: bad\n\n"]),
      new AbortController().signal,
      (event: unknown) => {
        if (
          typeof event === "object" &&
          event !== null &&
          "data" in event &&
          event.data === "bad"
        ) {
          throw cause;
        }
        return event;
      },
      "text",
    );

    const failure = await rejectionOf(collect(events));
    assert.ok(isSseFailure(failure));
    assert.equal(failure.eventsYielded, 1);
    assert.equal(failure.cause, cause);
  });

  test("data that is not JSON is not a failure in text mode", async () => {
    const events = decodeSseStream(
      bodyOf(["data: not json\n\n"]),
      new AbortController().signal,
      null,
      "text",
    );
    assert.deepEqual(await collect(events), [{ data: "not json" }]);
  });
});

describe("decodeSseStream envelope check", () => {
  test("runs on the framed event with raw data, before JSON decoding and the per-event hook", async () => {
    const order: string[] = [];
    const events = decodeSseStream(
      bodyOf(["event: tick\ndata: [1]\n\n"]),
      new AbortController().signal,
      (data: unknown) => {
        order.push(`event ${JSON.stringify(data)}`);
        return data;
      },
      "json",
      (event) => {
        order.push(`frame ${JSON.stringify(event)}`);
      },
    );

    assert.deepEqual(await collect(events), [{ event: "tick", data: [1] }]);
    assert.deepEqual(order, ['frame {"data":"[1]","event":"tick"}', "event [1]"]);
  });

  test("its failure fails the stream before the data is decoded", async () => {
    const cause = new TypeError("the envelope is not acceptable");
    const events = decodeSseStream(
      // The second event's data is not JSON, so a decode before the envelope check would fail with a SyntaxError instead.
      bodyOf(["data: 1\n\nevent: bad\ndata: {\n\n"]),
      new AbortController().signal,
      null,
      "json",
      (event) => {
        if (event.event === "bad") {
          throw cause;
        }
      },
    );

    const failure = await rejectionOf(collect(events));
    assert.ok(isSseFailure(failure));
    assert.equal(failure.eventsYielded, 1);
    assert.equal(failure.cause, cause);
  });

  test("its return value is ignored, and it runs in text mode too", async () => {
    const frames: unknown[] = [];
    const events = decodeSseStream(
      bodyOf(["data: x\n\n"]),
      new AbortController().signal,
      null,
      "text",
      (event) => {
        frames.push(event);
        return "ignored";
      },
    );

    assert.deepEqual(await collect(events), [{ data: "x" }]);
    assert.deepEqual(frames, [{ data: "x" }]);
  });
});

describe("encodeSseEvents with a synchronous iterable", () => {
  test("frames an array of events", async () => {
    assert.equal(
      await readAll(encodeSseEvents<unknown>([{ data: { n: 1 } }, { data: 2, event: "e" }])),
      'data: {"n":1}\n\nevent: e\ndata: 2\n\n',
    );
  });

  test("cancelling the stream returns the synchronous source", async () => {
    let returned: unknown;
    const events: Iterable<{ data: number }> = {
      [Symbol.iterator]: () => ({
        next: () => ({ done: false, value: { data: 1 } }),
        return: (reason: unknown) => {
          returned = reason;
          return { done: true, value: undefined };
        },
      }),
    };
    const reader = encodeSseEvents(events).getReader();
    await reader.read();
    await reader.cancel("done reading");

    assert.equal(returned, "done reading");
  });
});

describe("encodeSseTextEvents", () => {
  test("writes event, id and retry before the data lines", async () => {
    assert.equal(
      await readAll(encodeSseTextEvents([{ data: "a\nb", event: "e", id: "7", retry: 10 }])),
      "event: e\nid: 7\nretry: 10\ndata: a\ndata: b\n\n",
    );
  });

  test("an optional member that is present but undefined is absent", async () => {
    assert.equal(
      await readAll(
        encodeSseTextEvents([{ data: "x", event: undefined, id: undefined, retry: undefined }]),
      ),
      "data: x\n\n",
    );
  });

  for (const [label, item, message] of [
    ["an item that is not an object", "data: x", /data must be a string/u],
    ["a null item", null, /data must be a string/u],
    ["an event with no data", { event: "e" }, /data must be a string/u],
    [
      "an event type that is not a string",
      { data: "x", event: 1 },
      /event field must be a string/u,
    ],
    ["an id that is not a string", { data: "x", id: 7 }, /id field must be a string/u],
    ["a retry that is not a number", { data: "x", retry: "10" }, /non-negative safe integer/u],
    ["an event type carrying CR", { data: "x", event: "a\rb" }, /cannot be framed/u],
  ] as const) {
    test(`${label} is refused`, async () => {
      await assert.rejects(readAll(encodeSseTextEvents([item])), message);
    });
  }
});
