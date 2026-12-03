// Type-level assertions for the OpenAPI 3.2 multipart media this fixture streams part by part through `itemSchema`: the streaming multipart example (§4.15.4.8), the streaming byte ranges example (§4.15.4.9), a streamed request body whose parts carry a required header, a multipart/form-data stream, and a response key that declares its own boundary.
// The file has no runtime behavior and is typechecked only after the emitter writes the sibling `../generated` and `../generated-msw` trees.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { ReadPreviewsResult } from "../generated/client/operations/readpreviews.js";
import type { ReadRangesResult } from "../generated/client/operations/readranges.js";
import type { StreamFormInput, StreamFormResult } from "../generated/client/operations/streamform.js";
import type { UploadFramesInput } from "../generated/client/operations/uploadframes.js";
import type { WatchCameraResult } from "../generated/client/operations/watchcamera.js";
import type { ReadRangesResponse206 } from "../generated/types/operations/readranges.js";
import type { StreamFormRequest, StreamFormResponse200 } from "../generated/types/operations/streamform.js";
import type { UploadFramesRequest } from "../generated/types/operations/uploadframes.js";
import type { WatchCameraResponse200 } from "../generated/types/operations/watchcamera.js";
import type { ReadPreviewsResponse } from "../generated-msw/msw/handlers/readpreviews.js";
import type { ReadRangesResponse } from "../generated-msw/msw/handlers/readranges.js";
import type {
  StreamFormResolverInput,
  StreamFormResponse,
} from "../generated-msw/msw/handlers/streamform.js";
import type { UploadFramesResolverInput } from "../generated-msw/msw/handlers/uploadframes.js";
import type { WatchCameraResponse } from "../generated-msw/msw/handlers/watchcamera.js";

// Invariant type equality: true only when A and B are mutually assignable in both variance positions.
// One-way assignability would let a too-wide declared type pass silently.
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// 1. A streamed response is the parts themselves, each yielded as it arrives.
// An unconstrained part whose only media is a byte media type is its bytes.
type AssertCameraData = Expect<
  Equal<Extract<WatchCameraResult, { ok: true }>["data"], AsyncIterable<Uint8Array>>
>;
// A part with declared headers is wrapped with them, and a required header is a required key.
type AssertRangesData = Expect<
  Equal<
    Extract<ReadRangesResult, { ok: true }>["data"],
    AsyncIterable<{ body: Uint8Array; headers: { "Content-Range": string } }>
  >
>;
// A form-data part is a one-member object keyed by its Content-Disposition name.
type AssertFormData = Expect<
  Equal<Extract<StreamFormResult, { ok: true }>["data"], AsyncIterable<{ note: string }>>
>;
// A text part checked by its item schema is its text.
type AssertPreviewsData = Expect<
  Equal<Extract<ReadPreviewsResult, { ok: true }>["data"], AsyncIterable<string>>
>;

// 2. A streamed request body takes the parts from an async or a sync iterable, each in the input form a part ordered by position takes.
type Frame = { body: Blob | File; headers: { "X-Frame-Index": string } };
type AssertFramesInput = Expect<
  Equal<UploadFramesInput["body"], AsyncIterable<Frame> | Iterable<Frame>>
>;
type AssertFormInput = Expect<
  Equal<StreamFormInput["body"], AsyncIterable<{ note: string }> | Iterable<{ note: string }>>
>;
declare const frameStream: ReadableStream<Frame>;
// A ReadableStream of parts is an async iterable of them under the DOM library's async iteration declarations, and the client reads it as a source of parts.
export const sendsAStreamOfFrames: UploadFramesInput["body"] = frameStream;
declare const frame: Blob;
export const sendsFrames: UploadFramesInput["body"] = [
  { body: frame, headers: { "X-Frame-Index": "0" } },
];
// @ts-expect-error Each frame declares X-Frame-Index as required, so a part without it must not type-check.
export const sendsAFrameWithoutItsIndex: UploadFramesInput["body"] = [{ body: frame, headers: {} }];

// 3. An MSW resolver receives a streamed request body as the decoded parts, byte parts as their bytes.
type AssertFramesResolver = Expect<
  Equal<
    UploadFramesResolverInput["body"],
    AsyncIterable<{ body: Uint8Array; headers: { "X-Frame-Index": string } }>
  >
>;
type AssertFormResolver = Expect<
  Equal<StreamFormResolverInput["body"], AsyncIterable<{ note: string }>>
>;

// 4. An MSW handler answers a streamed response with the parts, which the kernel frames under a boundary of its own.
type AssertCameraHandlerBody = Expect<
  Equal<WatchCameraResponse["body"], AsyncIterable<Uint8Array> | Iterable<Uint8Array>>
>;
type Range = { body: Uint8Array; headers: { "Content-Range": string } };
type AssertRangesHandlerBody = Expect<
  Equal<ReadRangesResponse["body"], AsyncIterable<Range> | Iterable<Range>>
>;
type AssertFormHandlerBody = Expect<
  Equal<StreamFormResponse["body"], AsyncIterable<{ note: string }> | Iterable<{ note: string }>>
>;
// The handler keeps the declared key, which selects the framing plan and is never sent as written.
type AssertPreviewsHandler = Expect<
  Equal<
    ReadPreviewsResponse,
    {
      match: 200;
      status: 200;
      contentType: "multipart/mixed;boundary=preview";
      body: AsyncIterable<string> | Iterable<string>;
    }
  >
>;

// 5. The types artifact represents a streamed multipart request body as `unknown`, and a streamed multipart response as an async iterable of `unknown` parts.
type AssertFramesRequest = Expect<Equal<UploadFramesRequest["body"], unknown>>;
type AssertFormRequest = Expect<Equal<StreamFormRequest["body"], unknown>>;
type AssertCameraResponse = Expect<Equal<WatchCameraResponse200, AsyncIterable<unknown>>>;
type AssertRangesResponse = Expect<Equal<ReadRangesResponse206, AsyncIterable<unknown>>>;
type AssertFormResponse = Expect<Equal<StreamFormResponse200, AsyncIterable<unknown>>>;
