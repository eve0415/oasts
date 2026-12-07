import assert from "node:assert/strict";
import { test } from "node:test";

test("int64 wire validation accepts no raw JSON value where raw JSON is unavailable", async () => {
  const saved = Object.getOwnPropertyDescriptor(JSON, "isRawJSON");
  Object.defineProperty(JSON, "isRawJSON", { value: undefined, configurable: true });
  try {
    const validators = await import("../validators-runtime.ts");
    const zod = await import("../zod-runtime.ts");

    for (const int64WireValue of [validators.int64WireValue, zod.int64WireValue]) {
      assert.equal(int64WireValue({ rawJSON: "42" }), null);
      assert.equal(int64WireValue(42), 42n);
      assert.equal(int64WireValue(9_007_199_254_740_993n), 9_007_199_254_740_993n);
    }
  } finally {
    if (saved === undefined) {
      Reflect.deleteProperty(JSON, "isRawJSON");
    } else {
      Object.defineProperty(JSON, "isRawJSON", saved);
    }
  }
});
