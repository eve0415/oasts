import assert from "node:assert/strict";
import { test } from "node:test";
import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";

import { createMultipartBodyFramer } from "../msw-project.ts";
import { createMultipartFramer } from "../serialize.ts";

// Retained memory is read after a full collection, which this file asks V8 for itself, so it holds however the suite is run and needs no runner flag.
setFlagsFromString("--expose-gc");
const exposedGc: unknown = runInNewContext("gc");

function collectGarbage(): void {
  if (typeof exposedGc !== "function") {
    assert.fail("V8 exposed no gc function, so retained memory cannot be measured");
  }
  // Twice, because a single collection left the reading swinging by more than the bytes being measured.
  exposedGc();
  exposedGc();
}

const ENCODER = new TextEncoder();
const BOUNDARY = "oxb-0123456789abcdef0123456789abcdef";
const PART_HEADERS = "Content-Type: application/octet-stream\r\n\r\n";
const BODY_BYTES = 256 * 1024;
const BODY_BYTE = 0x61;
// A buffer that grows by doubling holds at most about twice what it keeps; a framer that keeps an object or a delimiter-sized buffer per chunk holds hundreds of bytes per byte.
const RETAINED_BYTES_PER_BODY_BYTE = 8;

type Framer = { push(chunk: Uint8Array): readonly Uint8Array[] };

// Feeds one part body a byte per chunk, each chunk a fresh array as a network reader delivers it, and returns the bytes retained per body byte while the part is still waiting for its delimiter, then the part the delimiter completes.
function retainedWhileInFlight(create: () => Framer): {
  readonly perBodyByte: number;
  readonly parts: readonly Uint8Array[];
} {
  collectGarbage();
  const before = process.memoryUsage();
  const framer = create();
  const early: Uint8Array[] = [...framer.push(ENCODER.encode(`--${BOUNDARY}\r\n${PART_HEADERS}`))];
  for (let sent = 0; sent < BODY_BYTES; sent += 1) {
    early.push(...framer.push(Uint8Array.of(BODY_BYTE)));
  }
  collectGarbage();
  const after = process.memoryUsage();
  const retained = after.heapUsed - before.heapUsed + (after.arrayBuffers - before.arrayBuffers);
  assert.deepEqual(early, []);
  const parts = framer.push(ENCODER.encode(`\r\n--${BOUNDARY}--`));
  return { perBodyByte: retained / BODY_BYTES, parts };
}

function assertWholePart(parts: readonly Uint8Array[]): void {
  assert.equal(parts.length, 1);
  const [part] = parts;
  const head = ENCODER.encode(PART_HEADERS);
  assert.equal(part.length, head.length + BODY_BYTES);
  assert.deepEqual(part.subarray(0, head.length), head);
  assert.equal(
    part.subarray(head.length).findIndex((byte) => byte !== BODY_BYTE),
    -1,
  );
}

test("the client framer retains a small multiple of a part dripped one byte per chunk", (t) => {
  const { perBodyByte, parts } = retainedWhileInFlight(() =>
    createMultipartFramer(BOUNDARY, 67108864),
  );
  t.diagnostic(`retained ${perBodyByte.toFixed(1)} bytes per body byte`);
  assert.ok(
    perBodyByte < RETAINED_BYTES_PER_BODY_BYTE,
    `retained ${perBodyByte.toFixed(1)} bytes per body byte`,
  );
  assertWholePart(parts);
});

test("the MSW request framer retains a small multiple of a part dripped one byte per chunk", (t) => {
  const { perBodyByte, parts } = retainedWhileInFlight(() =>
    createMultipartBodyFramer(BOUNDARY, 67108864),
  );
  t.diagnostic(`retained ${perBodyByte.toFixed(1)} bytes per body byte`);
  assert.ok(
    perBodyByte < RETAINED_BYTES_PER_BODY_BYTE,
    `retained ${perBodyByte.toFixed(1)} bytes per body byte`,
  );
  assertWholePart(parts);
});
