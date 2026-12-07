import assert from "node:assert/strict";
import { test } from "node:test";

test("no value is a genuine raw JSON value where the runtime cannot tell one", async () => {
  const saved = Object.getOwnPropertyDescriptor(JSON, "isRawJSON");
  Object.defineProperty(JSON, "isRawJSON", { value: undefined, configurable: true });
  try {
    const { isRawJsonValue } = await import("../transform-runtime.ts");

    assert.equal(isRawJsonValue(JSON.rawJSON?.("9007199254740993")), false);
    assert.equal(isRawJsonValue({ rawJSON: "9007199254740993" }), false);
  } finally {
    if (saved === undefined) {
      Reflect.deleteProperty(JSON, "isRawJSON");
    } else {
      Object.defineProperty(JSON, "isRawJSON", saved);
    }
  }
});
