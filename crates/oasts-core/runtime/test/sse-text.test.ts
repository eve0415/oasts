import assert from "node:assert/strict";
import { describe, test } from "node:test";

import type { StreamFailure } from "../result.ts";
import {
  decodeSseEventId,
  decodeSseStream,
  encodeSseEvents,
  encodeSseTextEvents,
  type ScalarPartKind,
} from "../serialize.ts";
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
  test("writes an id its item schema types as a scalar as the text that scalar is", async () => {
    assert.equal(
      await readAll(
        encodeSseTextEvents([
          { data: "a", id: 42 },
          { data: "b", id: 9007199254740993n },
          { data: "c", id: true },
          { data: "d", id: -1.5 },
        ]),
      ),
      "id: 42\ndata: a\n\nid: 9007199254740993\ndata: b\n\nid: true\ndata: c\n\nid: -1.5\ndata: d\n\n",
    );
  });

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
    ["a null id", { data: "x", id: null }, /id field must be a string, number, boolean or bigint/u],
    [
      "an object id",
      { data: "x", id: {} },
      /id field must be a string, number, boolean or bigint/u,
    ],
    ["a NaN id", { data: "x", id: Number.NaN }, /id field must be a finite number/u],
    ["an infinite id", { data: "x", id: -Infinity }, /id field must be a finite number/u],
    ["an id carrying LF", { data: "x", id: "1\n2" }, /cannot be framed/u],
    ["a retry that is not a number", { data: "x", retry: "10" }, /non-negative safe integer/u],
    ["an event type carrying CR", { data: "x", event: "a\rb" }, /cannot be framed/u],
  ] as const) {
    test(`${label} is refused`, async () => {
      await assert.rejects(readAll(encodeSseTextEvents([item])), message);
    });
  }
});

async function decodedIds(
  text: string,
  scalar: ScalarPartKind,
  literals?: readonly string[],
): Promise<unknown[]> {
  return collect(
    decodeSseStream(
      bodyOf([text]),
      new AbortController().signal,
      decodeSseEventId(null, scalar, literals),
      "text",
    ),
  );
}

describe("decodeSseEventId", () => {
  test("each event's id decodes from the last event ID string, which persists, resets and skips a NUL id", async () => {
    assert.deepEqual(
      await decodedIds(
        "id: 42\ndata: a\n\ndata: b\n\nid:\ndata: c\n\nid: 7\n\ndata: d\n\nid: 8\u0000\ndata: e\n\n",
        "number",
      ),
      [
        { data: "a", id: 42 },
        // No `id` line: the event carries the id the earlier one set.
        { data: "b", id: 42 },
        // An empty `id` resets the last event ID, so the event carries none rather than `0`.
        { data: "c" },
        // An id-only block dispatches nothing but sets the id later events carry.
        { data: "d", id: 7 },
        // An `id` carrying NUL is ignored, leaving the earlier id.
        { data: "e", id: 7 },
      ],
    );
  });

  for (const [scalar, text, literals, expected] of [
    ["number", "-1.5e2", undefined, -150],
    ["int64", "9007199254740993", undefined, 9007199254740993n],
    ["int64", "-9223372036854775809", undefined, -9223372036854775809n],
    ["boolean", "false", undefined, false],
    ["number|boolean", "true", undefined, true],
    ["int64|boolean", "12", undefined, 12n],
    ["number|string", "5", ["5"], "5"],
    ["number|string", "6", ["5"], 6],
    ["number|string", "auto", ["5"], "auto"],
    ["int64|string", "auto", undefined, "auto"],
    ["boolean|string", "true", ["true"], "true"],
    ["number|boolean|string", "false", undefined, false],
    ["int64|boolean|string", "x", undefined, "x"],
  ] as const) {
    test(`a ${scalar} id decodes ${JSON.stringify(text)}`, async () => {
      assert.deepEqual(await decodedIds(`id: ${text}\ndata: x\n\n`, scalar, literals), [
        { data: "x", id: expected },
      ]);
    });
  }

  for (const [scalar, text] of [
    ["number", "007"],
    ["number", "+1"],
    ["number", "0x1f"],
    ["number", " 1"],
    ["number", "1e999"],
    ["number", "abc"],
    ["int64", "1.5"],
    ["int64", "1e3"],
    ["int64", "007"],
    ["boolean", "1"],
    ["boolean", "True"],
    ["number|string", "null"],
  ] as const) {
    test(`a ${scalar} id refuses ${JSON.stringify(text)}, failing the stream after the events already yielded`, async () => {
      const yielded: unknown[] = [];
      const failure = await rejectionOf(
        (async () => {
          for await (const event of decodeSseStream(
            bodyOf([`data: ok\n\nid: ${text}\ndata: bad\n\n`]),
            new AbortController().signal,
            decodeSseEventId(null, scalar),
            "text",
          )) {
            yielded.push(event);
          }
        })(),
      );
      assert.deepEqual(yielded, [{ data: "ok" }]);
      assert.ok(isSseFailure(failure), "the failure is the sse arm of StreamFailure");
      assert.equal(failure.eventsYielded, 1);
      assert.ok(failure.cause instanceof SyntaxError);
      assert.match(
        failure.cause.message,
        new RegExp(`id field is not the ${scalar.replace("|", "\\|")} text`, "u"),
      );
    });
  }

  test("a never id refuses every text", async () => {
    const failure = await rejectionOf(decodedIds("id: 1\ndata: x\n\n", "never"));
    assert.ok(isSseFailure(failure));
    assert.ok(failure.cause instanceof SyntaxError);
    assert.match(failure.cause.message, /admits no value/u);
  });

  test("the event's pipeline receives the decoded id and its return value is the item", async () => {
    const seen: unknown[] = [];
    const events = decodeSseStream(
      bodyOf(["id: 3\ndata: x\n\n"]),
      new AbortController().signal,
      decodeSseEventId((event: unknown) => {
        seen.push(event);
        return "converted";
      }, "int64"),
      "text",
    );
    assert.deepEqual(await collect(events), ["converted"]);
    assert.deepEqual(seen, [{ data: "x", id: 3n }]);
  });

  test("a value that carries no string id passes to the pipeline unchanged", () => {
    const decode = decodeSseEventId(null, "number");
    const event = { data: "x", id: 4 };
    assert.equal(decode(event), event);
    assert.equal(decode(null), null);
  });
});
