import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  encodeMultipartStreamResponse,
  respondWith,
  type MultipartStreamPartDescriptor,
  type ResponsePayload,
} from "../msw-runtime.ts";
import { decodeMultipartStream, type PositionalResponsePartPlan } from "../serialize.ts";
import type { PositionalPartPlan } from "../transport.ts";
import {
  MULTIPART_STREAM_DEFAULT_LIMIT,
  MULTIPART_STREAM_ENCODE_VECTORS,
} from "./vectors-multipart-stream.ts";
import { MULTIPART_BOUNDARY_VECTORS } from "./vectors-multipart-boundary.ts";

const ENCODER = new TextEncoder();
const DECODER = new TextDecoder();
const NEVER_SETTLES = new Promise<never>(() => {});
// A teardown that waits on a cancel which never settles fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;

const BINARY_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "binary",
  contentType: { kind: "fixed", value: "image/jpeg" },
} as const satisfies MultipartStreamPartDescriptor;

const BYTE_RANGE_PART = {
  naming: { kind: "unnamed" },
  wrapper: true,
  headers: [{ name: "Content-Range", required: true }],
  payload: "binary",
  contentType: { kind: "fixed", value: "video/mp4" },
} as const satisfies MultipartStreamPartDescriptor;

const TEXT_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "text",
  contentType: { kind: "fixed", value: "text/plain" },
} as const satisfies MultipartStreamPartDescriptor;

const PAYLOADS = {
  "multipart/mixed": { kind: "multipart-stream", media: "multipart/mixed", part: BINARY_PART },
  "multipart/byteranges": {
    kind: "multipart-stream",
    media: "multipart/byteranges",
    part: BYTE_RANGE_PART,
  },
  "multipart/related; boundary=declared": {
    kind: "multipart-stream",
    media: "multipart/related",
    part: TEXT_PART,
  },
} as const satisfies Record<string, ResponsePayload>;

// The client's request part plan of an encode vector is what the MSW encoder takes for a part that is not nested, which no vector is.
function descriptorOf(part: PositionalPartPlan): MultipartStreamPartDescriptor {
  if (part.payload === "multipart") {
    throw new TypeError("no encode vector nests a part");
  }
  return part;
}

async function* fromArray(values: readonly unknown[]): AsyncGenerator {
  yield* values;
}

async function textOf(stream: ReadableStream<Uint8Array>): Promise<string> {
  return DECODER.decode(await new Response(stream).arrayBuffer());
}

function encoded(
  part: MultipartStreamPartDescriptor,
  items: readonly unknown[],
  boundary = "frame",
): Promise<string> {
  return textOf(encodeMultipartStreamResponse(items, part, boundary));
}

// What the client's stream decoder yields for the bytes the MSW encoder writes for `items`.
async function readBack(
  part: MultipartStreamPartDescriptor,
  items: readonly unknown[],
  slot: PositionalResponsePartPlan,
): Promise<unknown[]> {
  const decoded: unknown[] = [];
  for await (const item of decodeMultipartStream(
    encodeMultipartStreamResponse(items, part, "b"),
    new AbortController().signal,
    [["boundary", "b"]],
    { slot, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
    null,
  )) {
    decoded.push(item);
  }
  return decoded;
}

type Observed = {
  readonly source: AsyncIterable<unknown>;
  readonly log: { nexts: number; returned: unknown[] };
};

// A source that records each `next` and each `return`, and whose `next` never settles past `values`.
function observed(values: readonly unknown[]): Observed {
  const log = { nexts: 0, returned: [] as unknown[] };
  const iterator: AsyncIterator<unknown> = {
    async next() {
      const value = values[log.nexts];
      log.nexts += 1;
      if (log.nexts > values.length) {
        return NEVER_SETTLES;
      }
      return { done: false, value };
    },
    async return(reason?: unknown) {
      log.returned.push(reason);
      return { done: true, value: undefined };
    },
  };
  return { source: { [Symbol.asyncIterator]: () => iterator }, log };
}

describe("the MSW multipart stream encoder against the shared encode vectors", () => {
  for (const vector of MULTIPART_STREAM_ENCODE_VECTORS) {
    for (const [spelling, source] of [
      ["a synchronous iterable", (): Iterable<unknown> => vector.parts],
      ["an asynchronous iterable", (): AsyncIterable<unknown> => fromArray(vector.parts)],
    ] as const) {
      test(`${vector.cite}: ${vector.description} (${spelling})`, async () => {
        const stream = encodeMultipartStreamResponse(
          source(),
          descriptorOf(vector.part),
          vector.boundary,
        );
        if (vector.outcome.kind === "bytes") {
          assert.equal(await textOf(stream), vector.outcome.text);
          return;
        }
        await assert.rejects(textOf(stream), vector.outcome.message);
      });
    }
  }
});

describe("respondWith a multipart stream", () => {
  test("frames the parts under a random oxb- boundary that the Content-Type carries", async () => {
    const first = respondWith(200, "multipart/mixed", [ENCODER.encode("JPEG1")], PAYLOADS);
    const second = respondWith(200, "multipart/mixed", [ENCODER.encode("JPEG1")], PAYLOADS);
    const contentType = first.headers.get("Content-Type") ?? "";
    const match = /^multipart\/mixed; boundary=(oxb-[0-9a-f]{32})$/u.exec(contentType);
    assert.ok(match !== null, contentType);
    const boundary = match[1];
    assert.notEqual(second.headers.get("Content-Type"), contentType);
    assert.equal(first.status, 200);
    assert.equal(
      await first.text(),
      `--${boundary}\r\nContent-Type: image/jpeg\r\n\r\nJPEG1\r\n--${boundary}--`,
    );
  });

  test("sends a declared boundary nowhere: the media the payload names takes its own", () => {
    const response = respondWith(206, "multipart/related; boundary=declared", ["a"], PAYLOADS);
    assert.match(
      response.headers.get("Content-Type") ?? "",
      /^multipart\/related; boundary=oxb-[0-9a-f]{32}$/u,
    );
    assert.equal(response.status, 206);
  });

  test("bytes are refused, since their boundary would not be the one sent", () => {
    assert.throws(
      () => respondWith(200, "multipart/mixed", ENCODER.encode("--x\r\n\r\na\r\n--x--"), PAYLOADS),
      /must be an iterable of parts, not bytes already framed/u,
    );
  });

  for (const [label, body] of [
    ["null", null],
    ["undefined", undefined],
    ["a string", "parts"],
  ] as const) {
    test(`a body that is ${label} is refused`, () => {
      assert.throws(
        () => respondWith(200, "multipart/mixed", body, PAYLOADS),
        /^TypeError: a multipart stream response body must be an iterable of parts$/u,
      );
    });
  }

  test("the client's stream decoder reads back what a handler sends", async () => {
    const response = respondWith(
      206,
      "multipart/byteranges",
      fromArray([
        { body: ENCODER.encode("abcd"), headers: { "Content-Range": "bytes 0-3/8" } },
        { body: ENCODER.encode("efgh"), headers: { "Content-Range": "bytes 4-7/8" } },
      ]),
      PAYLOADS,
    );
    const boundary = /boundary=(.*)$/u.exec(response.headers.get("Content-Type") ?? "")?.[1];
    assert.ok(boundary !== undefined && response.body !== null);
    const slot = {
      payload: "binary",
      naming: { kind: "unnamed" },
      headers: [{ name: "Content-Range", required: true }],
    } as const satisfies PositionalResponsePartPlan;
    const items: unknown[] = [];
    for await (const item of decodeMultipartStream(
      response.body,
      new AbortController().signal,
      [["boundary", boundary]],
      { slot, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
      null,
    )) {
      items.push(item);
    }
    assert.deepEqual(items, [
      { body: ENCODER.encode("abcd"), headers: { "Content-Range": "bytes 0-3/8" } },
      { body: ENCODER.encode("efgh"), headers: { "Content-Range": "bytes 4-7/8" } },
    ]);
  });

  test("the client's stream decoder reads back form-data parts and JSON parts", async () => {
    const formPart = {
      naming: { kind: "named", name: "note" },
      wrapper: false,
      payload: "text",
      contentType: { kind: "fixed", value: "text/plain" },
    } as const satisfies MultipartStreamPartDescriptor;
    const jsonPart = {
      naming: { kind: "unnamed" },
      wrapper: false,
      payload: "json",
      contentType: { kind: "fixed", value: "application/json" },
    } as const satisfies MultipartStreamPartDescriptor;
    assert.deepEqual(
      await readBack(formPart, [{ note: "x" }, { note: "y\r\nz" }], {
        payload: "text",
        naming: { kind: "named", name: "note" },
      }),
      [{ note: "x" }, { note: "y\r\nz" }],
    );
    assert.deepEqual(
      await readBack(jsonPart, [{ a: [1] }, "two"], {
        payload: "json",
        naming: { kind: "unnamed" },
      }),
      [{ a: [1] }, "two"],
    );
  });
});

describe("the MSW multipart stream encoder", () => {
  test("takes no item from the source before the body is read, and one per read", async () => {
    const { source, log } = observed([ENCODER.encode("a"), ENCODER.encode("b")]);
    const reader = encodeMultipartStreamResponse(source, BINARY_PART, "frame").getReader();
    await Promise.resolve();
    assert.equal(log.nexts, 0);
    const first = await reader.read();
    assert.equal(
      DECODER.decode(first.value),
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame",
    );
    assert.equal(log.nexts, 1);
    const second = await reader.read();
    assert.equal(DECODER.decode(second.value), "\r\nContent-Type: image/jpeg\r\n\r\nb\r\n--frame");
    assert.equal(log.nexts, 2);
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
    const reader = encodeMultipartStreamResponse(source, BINARY_PART, "frame").getReader();
    const first = await reader.read();
    assert.equal(
      DECODER.decode(first.value),
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame",
    );
    assert.equal(taken, 1);
    await reader.cancel();
  });

  test("a refused part leaves the delimiter ending the part before it on the wire", async () => {
    const { source } = observed([
      { body: ENCODER.encode("a"), headers: { "Content-Range": "bytes 0-0/2" } },
      { body: ENCODER.encode("b"), headers: {} },
    ]);
    const reader = encodeMultipartStreamResponse(source, BYTE_RANGE_PART, "frame").getReader();
    assert.equal(
      DECODER.decode((await reader.read()).value),
      "--frame\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-0/2\r\n\r\na\r\n--frame",
    );
    await assert.rejects(reader.read(), /part 1 is missing required header Content-Range/u);
  });

  test("cancelling the body closes the source with the reason", async () => {
    const { source, log } = observed([ENCODER.encode("a")]);
    const reader = encodeMultipartStreamResponse(source, BINARY_PART, "frame").getReader();
    await reader.read();
    await reader.cancel("gone");
    assert.deepEqual(log.returned, ["gone"]);
  });

  test("a refused part closes the source once and errors the body after the parts before it", async () => {
    const { source, log } = observed([
      { body: ENCODER.encode("a"), headers: { "Content-Range": "bytes 0-0/2" } },
      { body: ENCODER.encode("b"), headers: {} },
    ]);
    const reader = encodeMultipartStreamResponse(source, BYTE_RANGE_PART, "frame").getReader();
    assert.equal(
      DECODER.decode((await reader.read()).value),
      "--frame\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-0/2\r\n\r\na\r\n--frame",
    );
    await assert.rejects(reader.read(), /part 1 is missing required header Content-Range/u);
    assert.equal(log.returned.length, 1);
    assert.match(String(log.returned[0]), /missing required header/u);
  });

  test("a source whose return throws, or that has none, still reports the refusal", async () => {
    const throwing: Iterator<unknown> = {
      next: () => ({ done: false, value: null }),
      return: () => {
        throw new Error("cleanup failed");
      },
    };
    await assert.rejects(
      textOf(
        encodeMultipartStreamResponse({ [Symbol.iterator]: () => throwing }, BINARY_PART, "b"),
      ),
      /^TypeError: multipart stream part 0 cannot be null or undefined$/u,
    );
    const bare = { next: async () => ({ done: false, value: undefined }) };
    await assert.rejects(
      textOf(
        encodeMultipartStreamResponse({ [Symbol.asyncIterator]: () => bare }, BINARY_PART, "b"),
      ),
      /part 0 cannot be null or undefined/u,
    );
    await encodeMultipartStreamResponse({ [Symbol.asyncIterator]: () => bare }, BINARY_PART, "b")
      .getReader()
      .cancel("no return to call");
  });

  test("a part is its bytes from a Uint8Array, an ArrayBuffer or a Blob, and nothing else", async () => {
    assert.equal(
      await encoded(BINARY_PART, [ENCODER.encode("a").buffer, new Blob(["b"])]),
      "--frame\r\nContent-Type: image/jpeg\r\n\r\na\r\n--frame\r\nContent-Type: image/jpeg\r\n\r\nb\r\n--frame--",
    );
    await assert.rejects(encoded(BINARY_PART, ["text"]), /part 0 must be bytes/u);
  });

  test("a text part takes a string, a finite number, a boolean or a bigint, and a JSON part what JSON.stringify writes", async () => {
    assert.equal(
      await encoded(TEXT_PART, [12n, 1]),
      "--frame\r\nContent-Type: text/plain\r\n\r\n12\r\n--frame\r\nContent-Type: text/plain\r\n\r\n1\r\n--frame--",
    );
    await assert.rejects(
      encoded(TEXT_PART, [new Blob(["1"])]),
      /^TypeError: multipart stream part 0 must be a string, number, boolean or bigint$/u,
    );
    await assert.rejects(
      encoded(TEXT_PART, [Number.NaN]),
      /^TypeError: multipart stream part 0 must be a finite number$/u,
    );
    const json = {
      naming: { kind: "unnamed" },
      wrapper: false,
      payload: "json",
      contentType: { kind: "fixed", value: "application/json" },
    } as const satisfies MultipartStreamPartDescriptor;
    await assert.rejects(encoded(json, [() => 1]), /part 0 is not JSON-serializable/u);
  });

  test("a wrapper must be an object carrying a body", async () => {
    await assert.rejects(encoded(BYTE_RANGE_PART, ["abcd"]), /part 0 wrapper must be an object/u);
    await assert.rejects(
      encoded(BYTE_RANGE_PART, [{ headers: { "Content-Range": "x" } }]),
      /part 0 has no body/u,
    );
  });

  test("declared headers are read as own members, in declaration order, as their string form", async () => {
    const part = {
      naming: { kind: "unnamed" },
      wrapper: true,
      headers: [
        { name: "X-Count", required: false },
        { name: "X-Flag", required: false },
        { name: "X-Absent", required: false },
      ],
      payload: "text",
      contentType: { kind: "none" },
    } as const satisfies MultipartStreamPartDescriptor;
    assert.equal(
      await encoded(part, [
        { body: "a", headers: { "X-Flag": true, "X-Count": 3 } },
        { body: "b", headers: Object.create({ "X-Count": 4 }) },
        { body: "c" },
      ]),
      "--frame\r\nX-Count: 3\r\nX-Flag: true\r\n\r\na\r\n--frame\r\n\r\nb\r\n--frame\r\n\r\nc\r\n--frame--",
    );
    await assert.rejects(
      encoded(part, [{ body: "a", headers: "X-Count: 3" }]),
      /part 0 headers must be an object/u,
    );
    await assert.rejects(
      encoded(part, [{ body: "a", headers: { "X-Count": { n: 3 } } }]),
      /part 0 header X-Count must be a string, number, boolean or bigint/u,
    );
    assert.equal(
      await encoded(part, [
        { body: "a", headers: { "X-Count": -0, "X-Flag": 1e21 } },
        { body: "b", headers: { "X-Count": 9007199254740993n } },
      ]),
      "--frame\r\nX-Count: 0\r\nX-Flag: 1e+21\r\n\r\na\r\n--frame\r\nX-Count: 9007199254740993\r\n\r\nb\r\n--frame--",
    );
    for (const value of [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
      await assert.rejects(
        encoded(part, [{ body: "a" }, { body: "b", headers: { "X-Count": value } }]),
        new TypeError("multipart stream part 1 header X-Count must be a finite number"),
      );
    }
    const badName = {
      ...part,
      headers: [{ name: "X Count", required: true }],
    } as const satisfies MultipartStreamPartDescriptor;
    await assert.rejects(
      encoded(badName, [{ body: "a", headers: { "X Count": "1" } }]),
      /part 0 header name "X Count" is not a token/u,
    );
    // A horizontal tab is the one control character a field value may hold (RFC 9110 §5.5).
    assert.equal(
      await encoded(part, [{ body: "a", headers: { "X-Count": "1\t2" } }]),
      "--frame\r\nX-Count: 1\t2\r\n\r\na\r\n--frame--",
    );
    await assert.rejects(
      encoded(part, [{ body: "a", headers: { "X-Count": "1\u007f" } }]),
      /header X-Count value contains a control character/u,
    );
  });
});

describe("MSW multipart stream parts of array-modelled form data", () => {
  const named = {
    naming: { kind: "named", name: "file" },
    wrapper: true,
    filename: true,
    payload: "binary",
    contentType: { kind: "fixed", value: "image/png" },
  } as const satisfies MultipartStreamPartDescriptor;
  const caller = {
    naming: { kind: "caller" },
    wrapper: false,
    payload: "text",
    contentType: { kind: "fixed", value: "text/plain" },
  } as const satisfies MultipartStreamPartDescriptor;

  test("a named part is written under its name, with the filename the item gives, its File's, or blob for a Blob or bytes", async () => {
    assert.equal(
      await encoded(named, [
        { file: { body: ENCODER.encode("a"), filename: 'a "b"\\é.png' } },
        { file: { body: new File(["c"], "c.png") } },
        { file: { body: ENCODER.encode("d") } },
        { file: { body: new Blob(["e"]) } },
        { file: { body: new Blob(["f"]), filename: "f.png" } },
      ]),
      '--frame\r\nContent-Disposition: form-data; name="file"; filename="a %22b%22%5C%C3%A9.png"\r\nContent-Type: image/png\r\n\r\na' +
        '\r\n--frame\r\nContent-Disposition: form-data; name="file"; filename="c.png"\r\nContent-Type: image/png\r\n\r\nc' +
        '\r\n--frame\r\nContent-Disposition: form-data; name="file"; filename="blob"\r\nContent-Type: image/png\r\n\r\nd' +
        '\r\n--frame\r\nContent-Disposition: form-data; name="file"; filename="blob"\r\nContent-Type: image/png\r\n\r\ne' +
        '\r\n--frame\r\nContent-Disposition: form-data; name="file"; filename="f.png"\r\nContent-Type: image/png\r\n\r\nf' +
        "\r\n--frame--",
    );
    await assert.rejects(
      encoded(named, [{ file: { body: ENCODER.encode("a"), filename: 1 } }]),
      /part 0 filename must be a string/u,
    );
  });

  test("a text payload of a part that may carry a filename writes none, and bytes under its byte media write blob", async () => {
    const mixed = {
      naming: { kind: "named", name: "attachment" },
      wrapper: true,
      filename: true,
      payload: "text",
      payloads: ["text", "binary"],
      contentType: { kind: "selected", admitted: ["text/plain", "image/png"] },
    } as const satisfies MultipartStreamPartDescriptor;
    assert.equal(
      await encoded(mixed, [
        { attachment: { body: "a", contentType: "text/plain" } },
        { attachment: { body: new Blob(["b"]), contentType: "image/png" } },
      ]),
      '--frame\r\nContent-Disposition: form-data; name="attachment"\r\nContent-Type: text/plain\r\n\r\na' +
        '\r\n--frame\r\nContent-Disposition: form-data; name="attachment"; filename="blob"\r\nContent-Type: image/png\r\n\r\nb' +
        "\r\n--frame--",
    );
  });

  test("a part that sends no filename writes none, whatever its File is called", async () => {
    const unnamedFile = {
      ...named,
      filename: false,
    } as const satisfies MultipartStreamPartDescriptor;
    assert.equal(
      await encoded(unnamedFile, [{ file: { body: new File(["c"], "c.png") } }]),
      '--frame\r\nContent-Disposition: form-data; name="file"\r\nContent-Type: image/png\r\n\r\nc\r\n--frame--',
    );
  });

  test("a caller-named part takes the one member the item has, its quotes and backslashes escaped", async () => {
    assert.equal(
      await encoded(caller, [{ 'a"b\\c': "x" }]),
      '--frame\r\nContent-Disposition: form-data; name="a\\"b\\\\c"\r\nContent-Type: text/plain\r\n\r\nx\r\n--frame--',
    );
  });

  for (const [label, item, message] of [
    ["a string", "x", /part 0 must be an object with one member, which names the part/u],
    ["two members", { a: "x", b: "y" }, /part 0 must have exactly one member.*it has 2/u],
    ["no member", {}, /it has 0/u],
    ["a symbol key", { [Symbol("s")]: "x" }, /part 0 is keyed by a symbol/u],
    [
      "a name with a C1 control",
      { "a\u0085": "x" },
      /part 0 has a name that contains a control character/u,
    ],
    [
      "a name with a C0 control",
      { "a\nb": "x" },
      /part 0 has a name that contains a control character/u,
    ],
  ] as const) {
    test(`an item of ${label} is refused`, async () => {
      await assert.rejects(encoded(caller, [item]), message);
    });
  }

  test("a named part's member must carry the declared name", async () => {
    await assert.rejects(
      encoded(named, [{ other: { body: ENCODER.encode("a") } }]),
      /part 0 must be named "file", not "other"/u,
    );
  });
});

describe("MSW multipart stream parts whose resolver selects the media", () => {
  const selected = {
    naming: { kind: "unnamed" },
    wrapper: true,
    payload: "text",
    payloads: ["text", "binary", "json", "binary"],
    contentType: {
      kind: "selected",
      admitted: ["text/plain; charset=utf-8", "image/*", "application/json", "*/*"],
    },
  } as const satisfies MultipartStreamPartDescriptor;

  test("each selection is matched exactly, then by range, then by */*, and written in its canonical form", async () => {
    assert.equal(
      await encoded(selected, [
        { body: "a", contentType: 'Text/Plain; Charset="UTF-8"' },
        { body: ENCODER.encode("b"), contentType: "image/png" },
        { body: { c: 1 }, contentType: "application/json" },
        { body: ENCODER.encode("d"), contentType: 'video/mp4; codecs="avc1 mp4a"' },
      ]),
      "--frame\r\nContent-Type: text/plain; charset=utf-8\r\n\r\na" +
        "\r\n--frame\r\nContent-Type: image/png\r\n\r\nb" +
        '\r\n--frame\r\nContent-Type: application/json\r\n\r\n{"c":1}' +
        '\r\n--frame\r\nContent-Type: video/mp4; codecs="avc1 mp4a"\r\n\r\nd' +
        "\r\n--frame--",
    );
  });

  test("a parameter the admitted media does not carry falls to the next tier", async () => {
    const textOnly = {
      ...selected,
      payloads: ["text"],
      contentType: { kind: "selected", admitted: ["text/plain"] },
    } as const satisfies MultipartStreamPartDescriptor;
    await assert.rejects(
      encoded(textOnly, [{ body: "a", contentType: "text/plain; charset=utf-8" }]),
      /part 0 contentType does not match an admitted media type/u,
    );
  });

  for (const [label, contentType, message] of [
    ["no selection", undefined, /part 0 requires a contentType selection/u],
    ["a malformed one", "text", /part 0 contentType must be a well-formed concrete media type/u],
    ["a range", "image/*", /must be a well-formed concrete media type/u],
    ["a wildcard type", "*/*", /must be a well-formed concrete media type/u],
  ] as const) {
    test(`${label} is refused`, async () => {
      await assert.rejects(encoded(selected, [{ body: "a", contentType }]), message);
    });
  }

  test("bytes under a JSON media of a part that also takes bytes are refused", async () => {
    await assert.rejects(
      encoded(selected, [{ body: ENCODER.encode("a"), contentType: "application/json" }]),
      /part 0 takes bytes only under a byte media type/u,
    );
    await assert.rejects(
      encoded(selected, [{ body: new Blob(["a"]), contentType: "application/json" }]),
      /part 0 takes bytes only under a byte media type/u,
    );
  });

  test("a JSON part whose media take no bytes serializes whatever it is given", async () => {
    const jsonOnly = {
      ...selected,
      payload: "json",
      payloads: ["json"],
      contentType: { kind: "selected", admitted: ["application/json"] },
    } as const satisfies MultipartStreamPartDescriptor;
    assert.equal(
      await encoded(jsonOnly, [{ body: ENCODER.encode("a"), contentType: "application/json" }]),
      '--frame\r\nContent-Type: application/json\r\n\r\n{"0":97}\r\n--frame--',
    );
  });

  test("a selection with no payload kind for its media is refused", async () => {
    const short = {
      ...selected,
      payloads: ["text"],
      contentType: { kind: "selected", admitted: ["text/plain", "image/png"] },
    } as const satisfies MultipartStreamPartDescriptor;
    await assert.rejects(
      encoded(short, [{ body: ENCODER.encode("a"), contentType: "image/png" }]),
      /part 0 has no payload kind for the selected media type/u,
    );
  });

  test("a part without payloads takes its one payload under every selection", async () => {
    const single = {
      naming: { kind: "unnamed" },
      wrapper: true,
      payload: "binary",
      contentType: { kind: "selected", admitted: ["image/png", "not a media type"] },
    } as const satisfies MultipartStreamPartDescriptor;
    assert.equal(
      await encoded(single, [{ body: ENCODER.encode("a"), contentType: "image/png" }]),
      "--frame\r\nContent-Type: image/png\r\n\r\na\r\n--frame--",
    );
  });

  test("a media whose resolver frames a multipart body of its own must name that body's boundary, which takes no part in matching", async () => {
    const framed = {
      naming: { kind: "unnamed" },
      wrapper: true,
      payload: "binary",
      payloads: ["binary"],
      contentType: {
        kind: "selected",
        admitted: ["multipart/mixed; boundary=declared"],
        callerBoundary: [true],
      },
    } as const satisfies MultipartStreamPartDescriptor;
    assert.equal(
      await encoded(framed, [
        { body: ENCODER.encode("--in--"), contentType: "multipart/mixed; boundary=in" },
      ]),
      "--frame\r\nContent-Type: multipart/mixed; boundary=in\r\n\r\n--in--\r\n--frame--",
    );
    await assert.rejects(
      encoded(framed, [{ body: ENCODER.encode("--in--"), contentType: "multipart/mixed" }]),
      new TypeError(
        "multipart stream part 0 contentType must name a valid boundary of the multipart body it carries",
      ),
    );
  });

  test("a media whose resolver frames a multipart body of its own takes only a boundary RFC 2046 allows, against the shared boundary vectors", async () => {
    const framed = {
      naming: { kind: "unnamed" },
      wrapper: true,
      payload: "binary",
      payloads: ["binary"],
      contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] },
    } as const satisfies MultipartStreamPartDescriptor;
    for (const vector of MULTIPART_BOUNDARY_VECTORS) {
      // Quoted, so the media-type parser reads every vector's boundary, an inner space included; a value it still cannot read is refused before the boundary rule sees it.
      const quoted = vector.boundary.replaceAll(/["\\]/gu, "\\$&");
      const contentType = `multipart/mixed; boundary="${quoted}"`;
      const sent = encoded(framed, [{ body: ENCODER.encode("x"), contentType }]);
      if (vector.valid) {
        assert.match(
          await sent,
          /^--frame\r\nContent-Type: multipart\/mixed; boundary=/u,
          vector.description,
        );
        continue;
      }
      await assert.rejects(
        sent,
        (error: unknown) =>
          error instanceof TypeError &&
          [
            "multipart stream part 0 contentType must name a valid boundary of the multipart body it carries",
            "multipart stream part 0 contentType must be a well-formed concrete media type",
          ].includes(error.message),
        vector.description,
      );
    }
  });

  test("a multipart type a resolver names under a range or `*/*` must name the boundary of its body, against the shared boundary vectors", async () => {
    for (const part of [
      rangedStreamPart("multipart/*", "text"),
      rangedStreamPart("*/*", "binary"),
    ]) {
      const body = part.payload === "text" ? "x" : ENCODER.encode("x");
      const admitted = part.contentType.admitted[0];
      for (const vector of MULTIPART_BOUNDARY_VECTORS) {
        // Quoted, so the media-type parser reads every vector's boundary, an inner space included; a value it still cannot read is refused before the boundary rule sees it.
        const quoted = vector.boundary.replaceAll(/["\\]/gu, "\\$&");
        const contentType = `multipart/related; boundary="${quoted}"`;
        const sent = encoded(part, [{ body, contentType }]);
        if (vector.valid) {
          assert.match(
            await sent,
            /^--frame\r\nContent-Type: multipart\/related; boundary=/u,
            `${admitted}: ${vector.description}`,
          );
          continue;
        }
        await assert.rejects(
          sent,
          (error: unknown) =>
            error instanceof TypeError &&
            [
              "multipart stream part 0 contentType must name a valid boundary of the multipart body it carries",
              "multipart stream part 0 contentType must be a well-formed concrete media type",
            ].includes(error.message),
          `${admitted}: ${vector.description}`,
        );
      }
      await assert.rejects(
        encoded(part, [{ body, contentType: "multipart/related" }]),
        new TypeError(
          "multipart stream part 0 contentType must name a valid boundary of the multipart body it carries",
        ),
        admitted,
      );
    }
    // A type that is not multipart needs no boundary under `*/*`, and an exact match of a concrete multipart media the part does not mark takes the type as declared.
    assert.equal(
      await encoded(rangedStreamPart("*/*", "binary"), [
        { body: ENCODER.encode("x"), contentType: "application/octet-stream" },
      ]),
      "--frame\r\nContent-Type: application/octet-stream\r\n\r\nx\r\n--frame--",
    );
    const unmarked = {
      naming: { kind: "unnamed" },
      wrapper: true,
      payload: "text",
      payloads: ["text", "text"],
      contentType: { kind: "selected", admitted: ["multipart/mixed", "multipart/*"] },
    } as const satisfies MultipartStreamPartDescriptor;
    assert.equal(
      await encoded(unmarked, [{ body: "x", contentType: "multipart/mixed" }]),
      "--frame\r\nContent-Type: multipart/mixed\r\n\r\nx\r\n--frame--",
    );
  });
});

/** A streamed part a resolver selects under the one media `admitted`, carried as `payload`. */
const rangedStreamPart = (admitted: string, payload: "text" | "binary") =>
  ({
    naming: { kind: "unnamed" },
    wrapper: true,
    payload,
    payloads: [payload],
    contentType: { kind: "selected", admitted: [admitted] },
  }) as const satisfies MultipartStreamPartDescriptor;

type PulledStream = {
  readonly stream: ReadableStream<unknown>;
  readonly pulls: () => number;
  readonly cancelled: () => readonly unknown[];
};

// A stream of `values` that counts its pulls and records its cancel reasons, then closes, or errors with `failure`.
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

// The body a handler answers with, and the boundary its Content-Type names.
function answered(response: Response): { body: ReadableStream<Uint8Array>; boundary: string } {
  const match = /^multipart\/mixed; boundary=(oxb-[0-9a-f]{32})$/u.exec(
    response.headers.get("Content-Type") ?? "",
  );
  assert.ok(match !== null && response.body !== null);
  return { body: response.body, boundary: match[1] };
}

describe("a ReadableStream of parts as a streamed multipart response body", () => {
  test("frames each chunk as one part, with the bytes the same parts give as an iterable", async () => {
    const fromStream = answered(
      respondWith(
        200,
        "multipart/mixed",
        pulled([ENCODER.encode("a"), ENCODER.encode("b")]).stream,
        PAYLOADS,
      ),
    );
    assert.equal(
      await textOf(fromStream.body),
      `--${fromStream.boundary}\r\nContent-Type: image/jpeg\r\n\r\na\r\n--${fromStream.boundary}\r\nContent-Type: image/jpeg\r\n\r\nb\r\n--${fromStream.boundary}--`,
    );
    const fromIterable = answered(
      respondWith(200, "multipart/mixed", [ENCODER.encode("a"), ENCODER.encode("b")], PAYLOADS),
    );
    assert.equal(
      await textOf(fromIterable.body),
      `--${fromIterable.boundary}\r\nContent-Type: image/jpeg\r\n\r\na\r\n--${fromIterable.boundary}\r\nContent-Type: image/jpeg\r\n\r\nb\r\n--${fromIterable.boundary}--`,
    );
  });

  test("is read through its reader, so a stream that cannot be async-iterated still answers", async () => {
    const { stream } = pulled([ENCODER.encode("a")]);
    // A browser that ships no async iteration of streams.
    Object.defineProperty(stream, Symbol.asyncIterator, {
      value: () => {
        throw new TypeError("this stream cannot be async-iterated");
      },
    });
    const { body, boundary } = answered(respondWith(200, "multipart/mixed", stream, PAYLOADS));
    assert.equal(
      await textOf(body),
      `--${boundary}\r\nContent-Type: image/jpeg\r\n\r\na\r\n--${boundary}--`,
    );
  });

  test("reads no chunk before the body is read, and one per read", async () => {
    const { stream, pulls } = pulled([ENCODER.encode("a"), ENCODER.encode("b")]);
    const { body, boundary } = answered(respondWith(200, "multipart/mixed", stream, PAYLOADS));
    const reader = body.getReader();
    await Promise.resolve();
    assert.equal(pulls(), 0);
    const first = await reader.read();
    assert.equal(
      DECODER.decode(first.value),
      `--${boundary}\r\nContent-Type: image/jpeg\r\n\r\na\r\n--${boundary}`,
    );
    assert.equal(pulls(), 1);
    const second = await reader.read();
    assert.equal(
      DECODER.decode(second.value),
      `\r\nContent-Type: image/jpeg\r\n\r\nb\r\n--${boundary}`,
    );
    assert.equal(pulls(), 2);
  });

  test("cancelling the body cancels the stream with the reason", async () => {
    const { stream, cancelled } = pulled([ENCODER.encode("a"), ENCODER.encode("b")]);
    const reader = answered(respondWith(200, "multipart/mixed", stream, PAYLOADS)).body.getReader();
    await reader.read();
    await reader.cancel("gone");
    assert.deepEqual(cancelled(), ["gone"]);
  });

  test("a stream that errors errors the body after the parts before it", async () => {
    const { stream } = pulled([ENCODER.encode("a")], new Error("camera gone"));
    const { body, boundary } = answered(respondWith(200, "multipart/mixed", stream, PAYLOADS));
    const reader = body.getReader();
    assert.equal(
      DECODER.decode((await reader.read()).value),
      `--${boundary}\r\nContent-Type: image/jpeg\r\n\r\na\r\n--${boundary}`,
    );
    await assert.rejects(reader.read(), /camera gone/u);
  });

  test("a refused part cancels the stream with the refusal and errors the body after the parts before it", async () => {
    const { stream, cancelled } = pulled([ENCODER.encode("a"), null, ENCODER.encode("c")]);
    const reader = answered(respondWith(200, "multipart/mixed", stream, PAYLOADS)).body.getReader();
    await reader.read();
    await assert.rejects(
      reader.read(),
      /^TypeError: multipart stream part 1 cannot be null or undefined$/u,
    );
    assert.equal(cancelled().length, 1);
    assert.match(
      String(cancelled()[0]),
      /^TypeError: multipart stream part 1 cannot be null or undefined$/u,
    );
  });

  test("cancelling the body of a stream that already errored settles without a stray rejection", async () => {
    const stream = new ReadableStream<unknown>({
      start(controller) {
        controller.error(new Error("camera gone"));
      },
    });
    const { body } = answered(respondWith(200, "multipart/mixed", stream, PAYLOADS));
    assert.equal(await body.cancel("stop"), undefined);
    // Cancelling an errored stream rejects with its error, which nothing waits on, so it would surface as an unhandled rejection by the next macrotask.
    await new Promise((resolve) => setImmediate(resolve));
  });

  test(
    "a refused part errors the body even where cancelling a teed stream's branch never settles",
    NEVER_HANGS,
    async () => {
      // A resolver that keeps a branch of its own stream and answers with the other: cancelling the answered branch settles only once the kept one, never read here, is cancelled too.
      const { stream, cancelled } = pulled([
        ENCODER.encode("a"),
        null,
        ENCODER.encode("c"),
        ENCODER.encode("d"),
      ]);
      const [answeredWith, kept] = stream.tee();
      const { body, boundary } = answered(
        respondWith(200, "multipart/mixed", answeredWith, PAYLOADS),
      );
      const reader = body.getReader();
      assert.equal(
        DECODER.decode((await reader.read()).value),
        `--${boundary}\r\nContent-Type: image/jpeg\r\n\r\na\r\n--${boundary}`,
      );
      await assert.rejects(
        reader.read(),
        /^TypeError: multipart stream part 1 cannot be null or undefined$/u,
      );
      assert.deepEqual(cancelled(), []);
      // The stream is cancelled once both branches are, with both reasons: the refusal for the answered branch, then this one.
      await kept.cancel("done");
      assert.deepEqual(cancelled(), [
        [new TypeError("multipart stream part 1 cannot be null or undefined"), "done"],
      ]);
    },
  );

  test("a stream another reader holds fails the call that returns it", () => {
    const { stream } = pulled([ENCODER.encode("a")]);
    stream.getReader();
    assert.throws(() => respondWith(200, "multipart/mixed", stream, PAYLOADS), TypeError);
  });
});
