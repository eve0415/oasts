// Type-level assertions for the OpenAPI 3.2 camera fleet showcase: one or two generated types for each 3.2 feature the document uses, each against a type written out here by hand.
// The file has no runtime behavior and is typechecked only after the emitter writes the sibling `../generated`, `../generated-msw` and `../generated-tanstack` trees.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { DocumentAuthProviders } from "../generated/client/auth.js";
import type { GetCameraInput, GetCameraResult } from "../generated/client/operations/getcamera.js";
import type { GetPreferencesInput } from "../generated/client/operations/getpreferences.js";
import type { ListCamerasCallArgs } from "../generated/client/operations/listcameras.js";
import type { ReadSnapshotResult } from "../generated/client/operations/readsnapshot.js";
import type { RebootCameraCallArgs } from "../generated/client/operations/rebootcamera.js";
import type { SearchCamerasInput } from "../generated/client/operations/searchcameras.js";
import type { SubmitReportInput } from "../generated/client/operations/submitreport.js";
import type { UploadBundleInput } from "../generated/client/operations/uploadbundle.js";
import type { UploadNotesInput } from "../generated/client/operations/uploadnotes.js";
import type { UploadSnapshotInput } from "../generated/client/operations/uploadsnapshot.js";
import type { WatchFramesResult } from "../generated/client/operations/watchframes.js";
import type { AuthProvider, CallOptions } from "../generated/runtime/transport.js";
import type { RebootCameraCallbacks } from "../generated/types/callbacks/index.js";
import type { Camera } from "../generated/types/components/camera.js";
import type { CameraEvent } from "../generated/types/components/cameraevent.js";
import type { CameraFilter } from "../generated/types/components/camerafilter.js";
import type { CaptureMetadata } from "../generated/types/components/capturemetadata.js";
import type { GetCameraResponse404 } from "../generated/types/operations/getcamera.js";
import type { ReadAuditResponse200 } from "../generated/types/operations/readaudit.js";
import type { SearchCamerasRequest } from "../generated/types/operations/searchcameras.js";
import type { UploadTelemetryRequest } from "../generated/types/operations/uploadtelemetry.js";
import type { WatchEventsResponse200 } from "../generated/types/operations/watchevents.js";
import type { WatchTelemetryResponse200 } from "../generated/types/operations/watchtelemetry.js";
import type { Webhooks } from "../generated/types/webhooks/index.js";
import type { GetPreferencesResolverInput } from "../generated-msw/msw/handlers/getpreferences.js";
import type { SearchCamerasResolverInput } from "../generated-msw/msw/handlers/searchcameras.js";
import type { UploadBundleResolverInput } from "../generated-msw/msw/handlers/uploadbundle.js";
import type { UploadTelemetryResolverInput } from "../generated-msw/msw/handlers/uploadtelemetry.js";
import type { paths } from "../generated-msw/msw/paths.js";
import type { RebootCameraMutationKey } from "../generated-tanstack/tanstack/operations/rebootcamera.js";
import type { SearchCamerasQueryKey } from "../generated-tanstack/tanstack/operations/searchcameras.js";

// Invariant type equality: true only when A and B are mutually assignable in both variance positions.
// One-way assignability would let a too-wide declared type pass silently.
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// 1. Document-level fields: the absolute `$self`, the 3.2 dialect and the XML `nodeType` change nothing a component declares.
type AssertCamera = Expect<Equal<Camera, { id: string; name: string; online?: boolean }>>;

// 2. Responses and discriminators: a response with a `summary` and no `description` is still a documented, bodyless outcome; a `defaultMapping` target stays a member of the union; response `encoding` types each named part, and an array of arrays takes the default contentType.
type AssertBodylessNotFound = Expect<Equal<GetCameraResponse404, null>>;
type AssertNotFoundOutcome = Expect<
  Equal<Extract<GetCameraResult, { outcome: 404 }>["status"], 404>
>;
type AssertCameraEvent = Expect<
  Equal<
    CameraEvent,
    | { kind: "online"; cameraId: string }
    | { kind: "offline"; cameraId: string; reason?: string }
    | { kind?: string; cameraId: string }
  >
>;
type AssertSnapshotParts = Expect<
  Equal<
    Extract<ReadSnapshotResult, { ok: true }>["data"],
    { caption: string; exposure?: number; histogram?: number[][]; [key: string]: unknown }
  >
>;
// `allowReserved` on a path parameter and a form-style cookie changes how they are written, never their types.
type AssertCameraInput = Expect<
  Equal<GetCameraInput, { path: { cameraId: string }; cookie?: { session?: string } }>
>;

// 3. HTTP methods: QUERY and an additionalOperations key on paths, a custom method on a webhook and QUERY on a callback.
type AssertCollectionMethods = Expect<Equal<keyof paths["/cameras"], "get" | "query">>;
type AssertCameraMethods = Expect<Equal<keyof paths["/cameras/{cameraId}"], "get" | "REBOOT">>;
type AssertWebhookMethod = Expect<Equal<keyof Webhooks["cameraChanged"], "NOTIFY">>;
type AssertWebhookBody = Expect<
  Equal<Webhooks["cameraChanged"]["NOTIFY"]["request"]["body"], Camera>
>;
type AssertCallbackMethod = Expect<
  Equal<keyof RebootCameraCallbacks["onRebooted"]["{$request.header.X-Callback-Url}"], "query">
>;
// QUERY is a read whose key carries its querystring and body after a `["QUERY"]` element; the custom method stays a mutation.
type AssertSearchKey = Expect<
  Equal<
    SearchCamerasQueryKey,
    | readonly ["api", "cameras", readonly ["QUERY"]]
    | readonly [
        "api",
        "cameras",
        readonly ["QUERY"],
        { querystring: { page?: number; limit?: number } | undefined; body: CameraFilter },
      ]
  >
>;
type AssertRebootMutationKey = Expect<
  Equal<RebootCameraMutationKey, readonly ["api", "rebootCamera"]>
>;

// 4. Parameters: a form querystring beside a QUERY body, and a `style: cookie` array.
type AssertSearchRequest = Expect<
  Equal<
    SearchCamerasRequest,
    { querystring?: { page?: number; limit?: number }; body: { term: string; online?: boolean } }
  >
>;
type AssertSearchInput = Expect<
  Equal<
    SearchCamerasInput,
    { querystring?: { page?: number; limit?: number }; body: { term: string; online?: boolean } }
  >
>;
type AssertSearchResolver = Expect<
  Equal<
    [SearchCamerasResolverInput["querystring"], SearchCamerasResolverInput["body"]],
    [{ page?: number; limit?: number } | undefined, { term: string; online?: boolean }]
  >
>;
type AssertPreferencesInput = Expect<
  Equal<GetPreferencesInput, { cookie?: { layout?: string[] } }>
>;
type AssertPreferencesResolver = Expect<
  Equal<GetPreferencesResolverInput["cookies"]["layout"], string[] | undefined>
>;

// 5. Sequential media: JSON Lines through a referenced Media Type Object in both directions, a JSON text sequence, and server-sent events whose JSON `data` is the discriminated event.
type AssertTelemetryFeed = Expect<
  Equal<WatchTelemetryResponse200, AsyncIterable<{ seq: number; celsius: number }>>
>;
type AssertTelemetryUpload = Expect<
  Equal<
    UploadTelemetryRequest["body"],
    | ReadableStream<Uint8Array>
    | AsyncIterable<{ seq: number; celsius: number }>
    | Iterable<{ seq: number; celsius: number }>
  >
>;
type AssertTelemetryResolver = Expect<
  Equal<UploadTelemetryResolverInput["body"], AsyncIterable<{ seq: number; celsius: number }>>
>;
type AssertAudit = Expect<
  Equal<ReadAuditResponse200, AsyncIterable<{ actor: string; action: string }>>
>;
type AssertEvents = Expect<
  Equal<
    WatchEventsResponse200,
    AsyncIterable<{ data: CameraEvent; event?: string; id?: string; retry?: number }>
  >
>;

// 6. Multipart by position: `prefixEncoding` types a tuple, `itemEncoding` a rest of parts, a nested multipart part a tuple of its own, array-modelled form data a tuple of single-property objects, and a streamed multipart response an async iterable of part bytes.
type AssertSnapshotUpload = Expect<
  Equal<UploadSnapshotInput["body"], [{ takenAt: string; exposure?: number }, Blob | File]>
>;
type AssertNotes = Expect<Equal<UploadNotesInput["body"], [string, ...string[]]>>;
type AssertBundle = Expect<
  Equal<UploadBundleInput["body"], [CaptureMetadata, [string, Blob | File]]>
>;
type AssertBundleResolver = Expect<
  Equal<UploadBundleResolverInput["body"], [CaptureMetadata, [string, Uint8Array]]>
>;
type AssertReport = Expect<
  Equal<SubmitReportInput["body"], [{ meta: CaptureMetadata }, { photo: Blob | File }]>
>;
type AssertFrames = Expect<
  Equal<Extract<WatchFramesResult, { ok: true }>["data"], AsyncIterable<Uint8Array>>
>;

// 7. Security: the device authorization flow's scopes type the provider, and a requirement keyed by a URI reference to the scheme requires that scheme's credential like one keyed by its name.
type AssertProviders = Expect<
  Equal<
    DocumentAuthProviders,
    { deviceAuth: AuthProvider<"read:cameras" | "write:cameras">; legacyKey: AuthProvider }
  >
>;
type AssertUriKeyedRequirement = Expect<
  Equal<
    ListCamerasCallArgs<never>,
    [options: CallOptions & { auth: { readonly deviceAuth: string } }]
  >
>;
type AssertNameKeyedRequirement = Expect<
  Equal<
    [RebootCameraCallArgs<never>, RebootCameraCallArgs<"deviceAuth">],
    [[options: CallOptions & { auth: { readonly deviceAuth: string } }], [options?: CallOptions]]
  >
>;

export type {
  AssertAudit,
  AssertBodylessNotFound,
  AssertBundle,
  AssertBundleResolver,
  AssertCallbackMethod,
  AssertCamera,
  AssertCameraEvent,
  AssertCameraInput,
  AssertCameraMethods,
  AssertCollectionMethods,
  AssertEvents,
  AssertFrames,
  AssertNameKeyedRequirement,
  AssertNotes,
  AssertNotFoundOutcome,
  AssertPreferencesInput,
  AssertPreferencesResolver,
  AssertProviders,
  AssertRebootMutationKey,
  AssertReport,
  AssertSearchInput,
  AssertSearchKey,
  AssertSearchRequest,
  AssertSearchResolver,
  AssertSnapshotParts,
  AssertSnapshotUpload,
  AssertTelemetryFeed,
  AssertTelemetryResolver,
  AssertTelemetryUpload,
  AssertUriKeyedRequirement,
  AssertWebhookBody,
  AssertWebhookMethod,
};
