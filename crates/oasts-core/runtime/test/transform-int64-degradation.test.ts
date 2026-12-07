import assert from "node:assert/strict";
import { test } from "node:test";

import { TransformError } from "../result.ts";

const POINTER = {
  logicalSourceId: "workspace/openapi.yaml",
  jsonPointer: "/components/schemas/Counter/properties/id",
};
const PATH: readonly (string | number)[] = ["body", "id"];

test("int64 encoding degrades independently when raw JSON is unavailable", async () => {
  const saved = Object.getOwnPropertyDescriptor(JSON, "rawJSON");
  const savedIs = Object.getOwnPropertyDescriptor(JSON, "isRawJSON");
  Object.defineProperty(JSON, "rawJSON", { value: undefined, configurable: true });
  Object.defineProperty(JSON, "isRawJSON", { value: undefined, configurable: true });
  try {
    const { decodeInt64, encodeInt64 } = await import("../transform-runtime.ts");

    assert.equal(encodeInt64(42n, POINTER, PATH), 42);
    assert.throws(
      () => encodeInt64(12_345_678_901_234_567_890n, POINTER, PATH),
      (error: unknown) => {
        assert.ok(error instanceof TransformError);
        assert.equal(error.direction, "request");
        assert.equal(error.code, "invalid-application-value");
        assert.deepEqual(error.sourcePointer, POINTER);
        assert.deepEqual(error.applicationPath, PATH);
        return true;
      },
    );
    // A runtime without raw JSON makes no genuine raw JSON value, so a record shaped like one is refused.
    assert.throws(
      () => Reflect.apply(decodeInt64, undefined, [{ rawJSON: "42" }, POINTER, PATH]),
      (error: unknown) => {
        assert.ok(error instanceof TransformError);
        assert.equal(error.direction, "response");
        assert.equal(error.code, "invalid-wire-value");
        return true;
      },
    );
    assert.equal(decodeInt64(42, POINTER, PATH), 42n);
  } finally {
    for (const [key, descriptor] of [
      ["rawJSON", saved],
      ["isRawJSON", savedIs],
    ] as const) {
      if (descriptor === undefined) {
        Reflect.deleteProperty(JSON, key);
      } else {
        Object.defineProperty(JSON, key, descriptor);
      }
    }
  }
});
