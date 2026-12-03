import assert from "node:assert/strict";
import { after, afterEach, before, describe, test } from "node:test";

import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";

import {
  projectRequestBody,
  type MultipartStreamPartDescriptor as RequestPartDescriptor,
  type RequestBodyDescriptor,
} from "../msw-project.ts";
import {
  respondWith,
  type MultipartStreamPartDescriptor as ResponsePartDescriptor,
  type ResponsePayload,
} from "../msw-runtime.ts";
import { decodeMultipartStream, encodeMultipartStream } from "../serialize.ts";
import {
  createTransport,
  execute,
  multipartStreamBody,
  type OperationDescriptor,
  type PositionalPartPlan,
} from "../transport.ts";
import { isDocumented } from "./result-narrowing.ts";
import { DEFAULT_SLOT, MULTIPART_STREAM_DEFAULT_LIMIT } from "./vectors-multipart-stream.ts";

const ENCODER = new TextEncoder();
// Each producer below waits for the other side to receive a part before it sends the next, so a framing that holds a part back until the next one deadlocks, and fails on this bound instead of hanging the run.
const NEVER_HANGS = { timeout: 10_000 } as const;
const GATE_NOT_SET = (): void => {};
const BASE = "https://example.com/api";

const CLIENT_BINARY_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "binary",
  contentType: { kind: "fixed", value: "image/jpeg" },
} as const satisfies PositionalPartPlan;

const RESPONSE_PART = {
  naming: { kind: "unnamed" },
  wrapper: false,
  payload: "binary",
  contentType: { kind: "fixed", value: "image/jpeg" },
} as const satisfies ResponsePartDescriptor;

const REQUEST_PART = {
  naming: { kind: "unnamed" },
  payload: "binary",
  contentType: { kind: "fixed", value: "image/jpeg" },
} as const satisfies RequestPartDescriptor;

const PAYLOADS = {
  "multipart/mixed": {
    kind: "multipart-stream",
    media: "multipart/mixed",
    part: RESPONSE_PART,
  },
} as const satisfies Record<string, ResponsePayload>;

const REQUEST_DESCRIPTOR = {
  required: true,
  discriminated: false,
  sourcePointer: { logicalSourceId: "openapi.yaml", jsonPointer: "/paths/~1images/post" },
  media: [
    {
      media: "multipart/mixed",
      kind: "multipart-stream",
      sourcePointer: {
        logicalSourceId: "openapi.yaml",
        jsonPointer: "/paths/~1images/post/requestBody",
      },
      part: REQUEST_PART,
      limit: MULTIPART_STREAM_DEFAULT_LIMIT,
    },
  ],
} as const satisfies RequestBodyDescriptor;

// The key carries no boundary, as the compiler emits it for a stream, so the client frames by whatever boundary the handler chose.
const WATCH_PARTS: OperationDescriptor = {
  operationId: "watchParts",
  method: "GET",
  path: [[{ kind: "literal", text: "/parts" }]],
  params: [],
  body: null,
  accept: null,
  credentialHeaders: [],
  security: null,
  responses: [
    {
      match: "200",
      kind: "exact",
      status: 200,
      bodyless: false,
      media: [
        [
          "multipart/mixed",
          {
            multipartStream: decodeMultipartStream,
            plan: { slot: DEFAULT_SLOT, limit: MULTIPART_STREAM_DEFAULT_LIMIT },
            onItem: null,
          },
        ],
      ],
      hasContentTypeDiscriminant: false,
    },
  ],
  baseUrl: { kind: "literal", value: BASE },
  fetchDefaults: {},
};

const UPLOAD: OperationDescriptor = {
  operationId: "upload",
  method: "POST",
  path: [[{ kind: "literal", text: "/images" }]],
  params: [],
  body: multipartStreamBody("multipart/mixed", CLIENT_BINARY_PART, encodeMultipartStream),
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
  baseUrl: { kind: "literal", value: BASE },
  fetchDefaults: {},
};

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    Symbol.asyncIterator in value &&
    typeof value[Symbol.asyncIterator] === "function"
  );
}

type Gate = { readonly opened: Promise<void>; readonly open: () => void };

function gate(): Gate {
  let open = GATE_NOT_SET;
  const opened = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { opened, open };
}

// Yields the first part, then the second only once the other side has received the first and opened `firstTaken`.
async function* pausing(firstTaken: Gate): AsyncGenerator<Uint8Array> {
  yield ENCODER.encode("one");
  await firstTaken.opened;
  yield ENCODER.encode("two");
}

// No `fetch` is passed, so the transport reaches the global one MSW patches at call time.
const transport = createTransport({});
const server = setupServer();

describe("a streamed multipart producer that pauses between parts, over setupServer", () => {
  before(() => {
    server.listen({ onUnhandledFrame: "error" });
  });

  afterEach(() => {
    server.resetHandlers();
  });

  after(() => {
    server.close();
  });

  test(
    "a handler's next part waits until the client has taken the one before it",
    NEVER_HANGS,
    async () => {
      const firstTaken = gate();
      server.use(
        http.get(`${BASE}/parts`, () =>
          respondWith(200, "multipart/mixed", pausing(firstTaken), PAYLOADS),
        ),
      );
      const result = await execute(transport, WATCH_PARTS, {});
      assert.ok(isDocumented(result));
      assert.ok(result.ok);
      const data = result.data;
      assert.ok(isAsyncIterable(data));
      const parts: unknown[] = [];
      for await (const part of data) {
        parts.push(part);
        firstTaken.open();
      }
      assert.deepEqual(parts, [ENCODER.encode("one"), ENCODER.encode("two")]);
    },
  );

  test(
    "a client's next part waits until the handler has taken the one before it",
    NEVER_HANGS,
    async () => {
      const firstTaken = gate();
      const received: unknown[] = [];
      let handlerFailure: unknown = null;
      server.use(
        http.post(`${BASE}/images`, async ({ request }) => {
          try {
            const parts = await projectRequestBody(request, REQUEST_DESCRIPTOR);
            assert.ok(isAsyncIterable(parts));
            for await (const part of parts) {
              received.push(part);
              firstTaken.open();
            }
          } catch (error: unknown) {
            handlerFailure = error;
          }
          return new HttpResponse(null, { status: 204 });
        }),
      );
      const result = await execute(transport, UPLOAD, { body: pausing(firstTaken) });
      assert.equal(handlerFailure, null);
      assert.deepEqual(received, [ENCODER.encode("one"), ENCODER.encode("two")]);
      assert.ok(isDocumented(result));
      assert.ok(result.ok);
      assert.equal(result.status, 204);
    },
  );
});
