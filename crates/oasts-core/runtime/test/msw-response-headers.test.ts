// The response headers a generated handler's resolver supplies: `respondWith` writes each declared one by the kind the client reads it back as, beside the Content-Type it sets itself, and refuses a value no reader could read back.

import assert from "node:assert/strict";
import { describe, test } from "node:test";

import {
  respondWith,
  type ResponseHeaderDescriptors,
  type ResponsePayload,
} from "../msw-runtime.ts";

const PAYLOADS = {
  "application/json": "json",
  "multipart/mixed": {
    kind: "multipart-stream",
    media: "multipart/mixed",
    part: {
      naming: { kind: "unnamed" },
      wrapper: false,
      payload: "text",
      contentType: { kind: "fixed", value: "text/plain" },
    },
  },
} as const satisfies Record<string, ResponsePayload>;

const HEADERS = {
  "200": [
    { name: "X-Rate", required: true, kind: "text" },
    { name: "X-Tags", required: false, kind: "list" },
    { name: "X-Meta", required: false, kind: "json" },
  ],
  "204": [{ name: "X-Trace", required: true, kind: "text" }],
  "4XX": [{ name: "X-Reason", required: false, kind: "text" }],
  "201": [
    { name: "X-Count", required: false, kind: "json", encode: (value) => ({ encoded: value }) },
  ],
} as const satisfies ResponseHeaderDescriptors;

function json(match: number | string, supplied: unknown): Response {
  return respondWith(
    200,
    "application/json",
    { ok: true },
    PAYLOADS,
    undefined,
    match,
    HEADERS,
    supplied,
  );
}

function written(response: Response): [string, string][] {
  return [...response.headers];
}

describe("respondWith: declared response headers", () => {
  test("writes a text header as the string its value spells, for each scalar", () => {
    for (const [value, text] of [
      ["7", "7"],
      [1.5, "1.5"],
      [true, "true"],
      [9_007_199_254_740_993n, "9007199254740993"],
    ] as const) {
      assert.deepEqual(written(json(200, { "X-Rate": value })), [
        ["content-type", "application/json"],
        ["x-rate", text],
      ]);
    }
  });

  test("writes a list header as its items' texts joined by commas, the empty list as the empty text", () => {
    assert.equal(
      json(200, { "X-Rate": 1, "X-Tags": ["a", 2, false, 3n] }).headers.get("X-Tags"),
      "a,2,false,3",
    );
    assert.equal(json(200, { "X-Rate": 1, "X-Tags": [] }).headers.get("X-Tags"), "");
  });

  test("writes a JSON header as the JSON text of its value, through its encoder where it has one", () => {
    assert.equal(
      json(200, { "X-Rate": 1, "X-Meta": { id: "a", tags: ["b"] } }).headers.get("X-Meta"),
      '{"id":"a","tags":["b"]}',
    );
    assert.equal(json(201, { "X-Count": 3 }).headers.get("X-Count"), '{"encoded":3}');
  });

  test("writes the headers of a no-payload response", async () => {
    const response = respondWith(204, null, null, PAYLOADS, undefined, 204, HEADERS, {
      "X-Trace": "t-1",
    });
    assert.equal(response.status, 204);
    assert.deepEqual(written(response), [["x-trace", "t-1"]]);
    assert.equal(await response.text(), "");
  });

  test("writes the headers of a multipart stream beside the boundary it chooses", () => {
    const response = respondWith(200, "multipart/mixed", ["a"], PAYLOADS, undefined, 200, HEADERS, {
      "X-Rate": 2,
    });
    assert.match(response.headers.get("Content-Type") ?? "", /^multipart\/mixed; boundary=/u);
    assert.equal(response.headers.get("X-Rate"), "2");
  });

  test("looks a range or default response up by the key the resolver names", () => {
    assert.equal(
      respondWith(404, "application/json", {}, PAYLOADS, undefined, "4XX", HEADERS, {
        "X-Reason": "gone",
      }).headers.get("X-Reason"),
      "gone",
    );
  });

  test("writes only declared names, read as own members, and leaves an absent optional header out", () => {
    const inherited: Record<string, unknown> = Object.create({ "X-Tags": ["inherited"] });
    inherited["X-Rate"] = 1;
    inherited["X-Undeclared"] = "no";
    inherited["X-Meta"] = undefined;
    assert.deepEqual(written(json(200, inherited)), [
      ["content-type", "application/json"],
      ["x-rate", "1"],
    ]);
  });

  test("writes nothing for a response that declares no header, whatever the resolver supplies", () => {
    assert.deepEqual(written(json(500, "not an object")), [["content-type", "application/json"]]);
  });

  test("refuses a missing required header, an absent headers object included", () => {
    for (const supplied of [{}, { "X-Rate": undefined }, undefined]) {
      assert.throws(() => json(200, supplied), { name: "TypeError", message: /X-Rate/u });
    }
  });

  test("refuses headers that are not an object", () => {
    assert.throws(() => json(200, "X-Rate: 1"), {
      name: "TypeError",
      message: /must be an object/u,
    });
  });

  test("refuses a text header that is not a finite scalar", () => {
    for (const value of [{}, null, Number.NaN, Number.POSITIVE_INFINITY]) {
      assert.throws(() => json(200, { "X-Rate": value }), {
        name: "TypeError",
        message: /X-Rate/u,
      });
    }
  });

  test("refuses a list header that is not an array, or an item the client could not split back out", () => {
    for (const value of ["a,b", ["a,b"], [""], [" a"], ["a\t"], [null], [Number.NaN]]) {
      assert.throws(() => json(200, { "X-Rate": 1, "X-Tags": value }), {
        name: "TypeError",
        message: /X-Tags/u,
      });
    }
  });

  test("refuses a JSON header with no JSON text", () => {
    assert.throws(() => json(200, { "X-Rate": 1, "X-Meta": () => 1 }), {
      name: "TypeError",
      message: /X-Meta/u,
    });
  });

  test("refuses a text with a space or a tab at either end, which Headers would trim", () => {
    for (const value of [" a", "a ", "\ta", "a\t"]) {
      assert.throws(() => json(200, { "X-Rate": value }), {
        name: "TypeError",
        message: /X-Rate cannot start or end/u,
      });
    }
    assert.equal(json(200, { "X-Rate": "a b\tc" }).headers.get("X-Rate"), "a b\tc");
  });

  test("refuses a text carrying CR, LF, NUL or a character past U+00FF, which no header byte spells", () => {
    for (const value of ["a\rb", "a\nb", "a\u0000b", "\u0100", "日本", "\u{1f600}"]) {
      assert.throws(() => json(200, { "X-Rate": value }), {
        name: "TypeError",
        message: /X-Rate must not carry/u,
      });
    }
    assert.equal(json(200, { "X-Rate": "caf\u00e9" }).headers.get("X-Rate"), "caf\u00e9");
  });

  test("escapes every code unit past ~ in a JSON header, which JSON.parse reads back as it was", () => {
    const meta = { owner: "日本 caf\u00e9 \u007f \u{1f600}", id: "~" };
    const text = json(200, { "X-Rate": 1, "X-Meta": meta }).headers.get("X-Meta");
    assert.equal(text, '{"owner":"\\u65e5\\u672c caf\\u00e9 \\u007f \\ud83d\\ude00","id":"~"}');
    assert.deepEqual(JSON.parse(text ?? ""), meta);
  });

  test("reports an undeclared content type before any header it carries", () => {
    assert.throws(
      () => respondWith(200, "text/csv", "a", PAYLOADS, undefined, 200, HEADERS, "not an object"),
      { name: "TypeError", message: /content type text\/csv is not declared/u },
    );
  });
});
