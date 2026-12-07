// Type-level assertions for the OpenAPI 3.2 sequential media types this fixture declares: JSON Lines, JSON text sequences and server-sent events, as responses and as request bodies, including a Media Type Object shared by reference.
// The file has no runtime behavior and is typechecked only after the emitter writes the sibling `../generated`, `../generated-msw` and `../generated-msw-date` trees.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { Notice } from "../generated/types/components/notice.js";
import type { Counter } from "../generated/types/components/counter.js";
import type { Counter as MswCounter } from "../generated-msw/types/components/counter.js";
import type { PublishCountersInput } from "../generated/client/operations/publishcounters.js";
import type { WatchCountersResponse200 } from "../generated/types/operations/watchcounters.js";
import type { WatchCountersResponse } from "../generated-msw/msw/handlers/watchcounters.js";
import type { Tick, TickWire } from "../generated/types/components/tick.js";
import type { TickEventResponse } from "../generated/types/components/tickevent.js";
import type { SseEvent } from "../generated/types/stream.js";
import type { Tick as MswTick } from "../generated-msw/types/components/tick.js";
import type { SseEvent as MswSseEvent } from "../generated-msw/types/stream.js";
import type { ExportTicksResponse200 } from "../generated/types/operations/exportticks.js";
import type { PublishMessagesRequest } from "../generated/types/operations/publishmessages.js";
import type { PublishTicksRequest } from "../generated/types/operations/publishticks.js";
import type { UploadTicksRequest } from "../generated/types/operations/uploadticks.js";
import type {
  WatchEnvelopedTicksResponse200,
  WatchEnvelopedTicksResponse200Envelope,
} from "../generated/types/operations/watchenvelopedticks.js";
import type { WatchFeedResponse200 } from "../generated/types/operations/watchfeed.js";
import type { WatchLegacyFeedResponse200 } from "../generated/types/operations/watchlegacyfeed.js";
import type { WatchMessagesResponse200 } from "../generated/types/operations/watchmessages.js";
import type { WatchNoticesResponse200 } from "../generated/types/operations/watchnotices.js";
import type { WatchTicksResponse200 } from "../generated/types/operations/watchticks.js";
import type { PublishMessagesInput } from "../generated/client/operations/publishmessages.js";
import type { PublishTicksInput } from "../generated/client/operations/publishticks.js";
import type { UploadTicksInput } from "../generated/client/operations/uploadticks.js";
import type { WatchFeedResult } from "../generated/client/operations/watchfeed.js";
import type { WatchTicksResult } from "../generated/client/operations/watchticks.js";
import type { ExportTicksResponse } from "../generated-msw/msw/handlers/exportticks.js";
import type { UploadTicksResolverInput } from "../generated-msw/msw/handlers/uploadticks.js";
import type { WatchMessagesResponse } from "../generated-msw/msw/handlers/watchmessages.js";
import type { WatchTicksResponse } from "../generated-msw/msw/handlers/watchticks.js";
import type { StampWire as MswDateStampWire } from "../generated-msw-date/types/components/stamp.js";
import type { WatchStampsResponse as MswDateWatchStampsResponse } from "../generated-msw-date/msw/handlers/watchstamps.js";

// Invariant type equality: true only when A and B are mutually assignable in both variance positions.
// One-way assignability would let a too-wide declared type pass silently.
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// 1. A JSON sequence response is the items themselves, each in its application form: typed by `itemSchema`, by an array `schema`'s `items`, and through a referenced Media Type Object alike.
type AssertJsonLines = Expect<Equal<WatchFeedResponse200, AsyncIterable<Tick>>>;
type AssertNdjsonArraySchema = Expect<Equal<WatchLegacyFeedResponse200, AsyncIterable<Tick>>>;
type AssertJsonSeq = Expect<Equal<WatchNoticesResponse200, AsyncIterable<Notice>>>;
type AssertReferencedResponse = Expect<Equal<ExportTicksResponse200, AsyncIterable<Tick>>>;

// 2. A JSON-data event stream yields events whose `data` is the decoded `contentSchema`; a text-data one yields the event object its schema describes.
type AssertSseJson = Expect<Equal<WatchTicksResponse200, AsyncIterable<SseEvent<Tick>>>>;
// An event schema reached by `$ref` reads the same way, and is declared beside the stream in the response form its check uses.
type AssertSseJsonReferenced = Expect<
  Equal<WatchEnvelopedTicksResponse200, AsyncIterable<SseEvent<Tick>>>
>;
type AssertSseEnvelope = Expect<Equal<WatchEnvelopedTicksResponse200Envelope, TickEventResponse>>;
type AssertSseText = Expect<
  Equal<WatchMessagesResponse200, AsyncIterable<{ data: string; event?: string }>>
>;

// 3. The client hands back the same stream on the success branch.
type AssertFeedData = Expect<
  Equal<Extract<WatchFeedResult, { ok: true }>["data"], AsyncIterable<Tick>>
>;
type AssertTicksData = Expect<
  Equal<Extract<WatchTicksResult, { ok: true }>["data"], AsyncIterable<SseEvent<Tick>>>
>;

// 4. A sequential request body takes the items on the wire surface, since nothing converts them after dispatch, or bytes the caller already framed.
type AssertUploadRequest = Expect<
  Equal<
    UploadTicksRequest["body"],
    ReadableStream<Uint8Array> | AsyncIterable<TickWire> | Iterable<TickWire>
  >
>;
type AssertUploadInput = Expect<Equal<UploadTicksInput["body"], UploadTicksRequest["body"]>>;
type AssertPublishRequest = Expect<
  Equal<
    PublishTicksRequest["body"],
    | ReadableStream<Uint8Array>
    | AsyncIterable<SseEvent<TickWire>>
    | Iterable<SseEvent<TickWire>>
  >
>;
type AssertPublishInput = Expect<Equal<PublishTicksInput["body"], PublishTicksRequest["body"]>>;

// A text-data event also takes the event shape the frame encoder requires, so an event without a string `data` does not type-check even where the event schema leaves `data` optional.
type SseTextEventShape = { data: string; event?: string; id?: string; retry?: number };
type PublishedMessage = { data?: string; event?: string } & SseTextEventShape;
type AssertPublishMessagesRequest = Expect<
  Equal<
    PublishMessagesRequest["body"],
    ReadableStream<Uint8Array> | AsyncIterable<PublishedMessage> | Iterable<PublishedMessage>
  >
>;
type AssertPublishMessagesInput = Expect<
  Equal<PublishMessagesInput["body"], PublishMessagesRequest["body"]>
>;
export const sendsTextEvents: PublishMessagesInput["body"] = [{ data: "hi", event: "note" }];
// @ts-expect-error An event with no `data` is refused by the encoder, so it must not type-check.
export const sendsAnEventWithoutData: PublishMessagesInput["body"] = [{}];

// 5. An MSW resolver receives a JSON Lines request body as its decoded items, and returns a sequential response as items the kernel frames or as bytes it framed itself.
// The MSW tree is generated under the default string date/time representation, so it has its own `Tick` and `SseEvent`.
type AssertUploadResolver = Expect<
  Equal<UploadTicksResolverInput["body"], AsyncIterable<MswTick>>
>;
type AssertExportHandlerBody = Expect<
  Equal<
    ExportTicksResponse["body"],
    ReadableStream<Uint8Array> | AsyncIterable<MswTick> | Iterable<MswTick>
  >
>;
type AssertTicksHandlerBody = Expect<
  Equal<
    WatchTicksResponse["body"],
    ReadableStream<Uint8Array> | AsyncIterable<MswSseEvent<MswTick>> | Iterable<MswSseEvent<MswTick>>
  >
>;
type AssertMessagesHandlerBody = Expect<
  Equal<
    WatchMessagesResponse["body"],
    | ReadableStream<Uint8Array>
    | AsyncIterable<{ data: string; event?: string } & SseTextEventShape>
    | Iterable<{ data: string; event?: string } & SseTextEventShape>
  >
>;

// 6. Under a date/time representation, a resolver supplies a text-data event in its wire form, because the kernel writes each field as raw text with no conversion.
type AssertStampsHandlerBody = Expect<
  Equal<
    MswDateWatchStampsResponse["body"],
    | ReadableStream<Uint8Array>
    | AsyncIterable<MswDateStampWire & SseTextEventShape>
    | Iterable<MswDateStampWire & SseTextEventShape>
  >
>;

// 7. A text-data event whose item schema types its `id` yields that `id` as the schema types it, and a sender, the client or an MSW resolver, supplies it so rather than as a string.
type TypedIdEventShape = {
  data: string;
  event?: string;
  id?: string | number | boolean | bigint;
  retry?: number;
};
type AssertTypedIdEvent = Expect<Equal<WatchCountersResponse200, AsyncIterable<Counter>>>;
type AssertTypedIdNumber = Expect<Equal<Counter["id"], number | undefined>>;
export const publishesANumberedEvent: PublishCountersInput["body"] = [{ data: "x", id: 7 }];
// @ts-expect-error A typed `id` takes the number, not its text.
export const publishesATextId: PublishCountersInput["body"] = [{ data: "x", id: "7" }];
// @ts-expect-error Nor `null`, which its schema admits but no event text carries.
export const publishesANullId: PublishCountersInput["body"] = [{ data: "x", id: null }];
type AssertTypedIdHandlerBody = Expect<
  Equal<
    WatchCountersResponse["body"],
    | ReadableStream<Uint8Array>
    | AsyncIterable<MswCounter & TypedIdEventShape>
    | Iterable<MswCounter & TypedIdEventShape>
  >
>;
