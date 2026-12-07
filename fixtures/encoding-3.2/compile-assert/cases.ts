// Type-level assertions for the OpenAPI 3.2 multipart bodies this fixture orders by position: unnamed parts (§4.15.4.6), parts with a required header (§4.15.4.7), nested multipart (§4.15.4.10), multipart/form-data modelled as an array, and responses whose schema says nothing about their parts.
// The file has no runtime behavior and is typechecked only after the emitter writes the sibling `../generated`, `../generated-msw` and `../generated-tanstack` trees.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { Metadata } from "../generated/types/components/metadata.js";
import type { Metadata as MswMetadata } from "../generated-msw/types/components/metadata.js";
import type { ReadDocumentResponse200 } from "../generated/types/operations/readdocument.js";
import type { UploadDocumentRequest } from "../generated/types/operations/uploaddocument.js";
import type { ClosedPartsInput } from "../generated/client/operations/closedparts.js";
import type { PublishPageInput } from "../generated/client/operations/publishpage.js";
import type { ReadBundleResult } from "../generated/client/operations/readbundle.js";
import type { ReadDocumentResult } from "../generated/client/operations/readdocument.js";
import type { ReadFormResult } from "../generated/client/operations/readform.js";
import type { ReadMixedResult } from "../generated/client/operations/readmixed.js";
import type { ReadPageResult } from "../generated/client/operations/readpage.js";
import type { ReadTailResult } from "../generated/client/operations/readtail.js";
import type { ReadTalliesResult } from "../generated/client/operations/readtallies.js";
import type { SendBundleInput } from "../generated/client/operations/sendbundle.js";
import type { SendDigestInput } from "../generated/client/operations/senddigest.js";
import type { SendNotesInput } from "../generated/client/operations/sendnotes.js";
import type { SendRemarksInput } from "../generated/client/operations/sendremarks.js";
import type { SendTripleInput } from "../generated/client/operations/sendtriple.js";
import type { SubmitArchiveInput } from "../generated/client/operations/submitarchive.js";
import type { SubmitAttachmentsInput } from "../generated/client/operations/submitattachments.js";
import type { SubmitFormInput } from "../generated/client/operations/submitform.js";
import type { UploadAssetsInput } from "../generated/client/operations/uploadassets.js";
import type { UploadAvatarInput } from "../generated/client/operations/uploadavatar.js";
import type { UploadDocumentInput } from "../generated/client/operations/uploaddocument.js";
import type { ClosedPartsResolverInput } from "../generated-msw/msw/handlers/closedparts.js";
import type { PublishPageResolverInput } from "../generated-msw/msw/handlers/publishpage.js";
import type { SendBundleResolverInput } from "../generated-msw/msw/handlers/sendbundle.js";
import type { SendDigestResolverInput } from "../generated-msw/msw/handlers/senddigest.js";
import type { SendRemarksResolverInput } from "../generated-msw/msw/handlers/sendremarks.js";
import type { SendTalliesResolverInput } from "../generated-msw/msw/handlers/sendtallies.js";
import type { SubmitArchiveResolverInput } from "../generated-msw/msw/handlers/submitarchive.js";
import type { SubmitAttachmentsResolverInput } from "../generated-msw/msw/handlers/submitattachments.js";
import type { SubmitFormResolverInput } from "../generated-msw/msw/handlers/submitform.js";
import type { UploadAssetsResolverInput } from "../generated-msw/msw/handlers/uploadassets.js";
import type { UploadDocumentResolverInput } from "../generated-msw/msw/handlers/uploaddocument.js";
import type { Metadata as TanstackMetadata } from "../generated-tanstack/types/components/metadata.js";
import type { ReadDocumentQueryData } from "../generated-tanstack/tanstack/operations/readdocument.js";

// Invariant type equality: true only when A and B are mutually assignable in both variance positions.
// One-way assignability would let a too-wide declared type pass silently.
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// 1. A request body ordered by position is a tuple, one element per part.
// An unconstrained part with a byte-only Content-Type is an upload, and a range (`image/*`) makes the caller name the concrete type it sends.
type AssertUploadDocumentInput = Expect<
  Equal<UploadDocumentInput["body"], [Metadata, { body: Blob | File; contentType: string }]>
>;
// Declared part headers wrap the value; a header whose schema is `false` must not be sent, so `Content-ID` is absent.
// The `anyOf` of a string and an always-passing schema constrains nothing, so each part past the root takes the payload of the media the caller picks: a string for CSS or JavaScript, and an upload for an image, whose concrete type the caller names from `image/*`.
type PageAsset =
  | { body: string; contentType: "text/css" | "text/javascript"; headers: { "Content-Location": string } }
  | { body: Blob | File; contentType: `image/${string}`; headers: { "Content-Location": string } };
type AssertPublishPageInput = Expect<
  Equal<
    PublishPageInput["body"],
    [{ body: string; headers: { "Content-Location": string } }, ...PageAsset[]]
  >
>;
// A body whose every part is optional still takes at least one, since a multipart body has one or more parts.
type UploadAsset = { body: string; contentType: "text/css" } | { body: Blob | File; contentType: "image/png" };
type AssertUploadAssetsInput = Expect<Equal<UploadAssetsInput["body"], [UploadAsset, ...UploadAsset[]]>>;
type AssertSendNotesInput = Expect<Equal<SendNotesInput["body"], [string, ...string[]]>>;
// The encoder refuses a null part, so a nullable slot takes its schema's type without `null`.
type AssertSendRemarksInput = Expect<Equal<SendRemarksInput["body"], [string]>>;
// @ts-expect-error A part cannot be null.
export const nullRemark: SendRemarksInput["body"] = [null];
// `minItems: 3` requires three parts ahead of the open rest, whose upper bound request validation checks.
type AssertSendTripleInput = Expect<Equal<SendTripleInput["body"], [string, string, string, ...string[]]>>;
// `items: false` closes the tuple.
type AssertClosedPartsInput = Expect<Equal<ClosedPartsInput["body"], [string, Metadata]>>;
// A nested multipart/mixed part is the tuple of its own parts.
type AssertSendBundleInput = Expect<
  Equal<SendBundleInput["body"], [unknown[], [string, string, Blob | File]]>
>;
// A part carrying a multipart body oasts does not frame is the caller's bytes, under a `contentType` that names the boundary they were framed with.
type Digest = { body: Blob | File; contentType: `multipart/mixed; boundary=${string}` };
type AssertSendDigestInput = Expect<
  Equal<
    SendDigestInput["body"],
    [
      Digest,
      { body: string; contentType: "text/plain" } | Digest,
      { body: Blob | File; contentType: `multipart/related; type="text/html"; boundary=${string}` },
    ]
  >
>;
export const digest: SendDigestInput["body"][0] = {
  body: new Blob(["--b--"]),
  contentType: "multipart/mixed; boundary=b",
};
export const digestWithoutBoundary: SendDigestInput["body"][0] = {
  body: new Blob(["--b--"]),
  // @ts-expect-error The `contentType` of a multipart body oasts does not frame names its boundary.
  contentType: "multipart/mixed",
};
type AssertSubmitArchiveInput = Expect<
  Equal<
    SubmitArchiveInput["body"]["archive"],
    { body: Blob | File; contentType: `multipart/mixed; boundary=${string}`; filename?: string }
  >
>;

// A required part header cannot be left out.
export const pageWithLocation: PublishPageInput["body"] = [
  { body: "<p>hi</p>", headers: { "Content-Location": "https://encoding.example.test/index.html" } },
];
// @ts-expect-error The root part of the page declares Content-Location as required.
export const pageWithoutLocation: PublishPageInput["body"] = [{ body: "<p>hi</p>", headers: {} }];
// @ts-expect-error A multipart body has at least one part, even when its schema requires none.
export const noAssets: UploadAssetsInput["body"] = [];
// An image part names a concrete type within `image/*`, and a type from another top-level type is refused.
const assetLocation = { "Content-Location": "https://encoding.example.test/logo.svg" };
export const pageWithImage: PublishPageInput["body"] = [
  { body: "<p>hi</p>", headers: assetLocation },
  { body: new Blob(["<svg/>"]), contentType: "image/svg+xml", headers: assetLocation },
];
// @ts-expect-error `font/woff2` is not within the image part's `image/*` range.
export const pageWithFontAsImage: PublishPageInput["body"] = [
  { body: "<p>hi</p>", headers: assetLocation },
  { body: new Blob(["font"]), contentType: "font/woff2", headers: assetLocation },
];

// 2. multipart/form-data modelled as an array is a tuple of one-member objects, each keyed by its part's name; past the prefix, `items: {}` lets the caller name each part.
type AssertSubmitFormInput = Expect<
  Equal<SubmitFormInput["body"], [{ meta: Metadata }, { file: Blob | File }, ...{ note: string }[]]>
>;
type AssertSubmitAttachmentsInput = Expect<
  Equal<SubmitAttachmentsInput["body"], [{ meta: Metadata }, ...{ [name: string]: Blob | File }[]]>
>;
// By name, an unconstrained property with a byte-only Content-Type is an upload too.
type AssertUploadAvatarInput = Expect<Equal<UploadAvatarInput["body"]["avatar"], Blob | File>>;

// 3. A response ordered by position decodes to a tuple: an unconstrained part with a byte-only Content-Type is bytes, and the open rest decodes each further part by its own Content-Type.
type AssertReadDocumentData = Expect<
  Equal<Extract<ReadDocumentResult, { ok: true }>["data"], [Metadata, Uint8Array, ...unknown[]]>
>;
// A query over that response resolves to the same tuple.
type AssertReadDocumentQueryData = Expect<
  Equal<ReadDocumentQueryData, [TanstackMetadata, Uint8Array, ...unknown[]]>
>;
type AssertReadBundleData = Expect<
  Equal<
    Extract<ReadBundleResult, { ok: true }>["data"],
    [unknown[], [string, string, Uint8Array, ...unknown[]], ...unknown[]]
  >
>;
// With no schema, or one that constrains nothing, every part is decoded by its own Content-Type.
type AssertReadMixedData = Expect<
  Equal<Extract<ReadMixedResult, { outcome: 200 }>["data"], unknown[]>
>;
type AssertReadMixedUnconstrainedData = Expect<
  Equal<Extract<ReadMixedResult, { outcome: 203 }>["data"], unknown[]>
>;
// A part whose Encoding Object declares headers decodes to its body and those headers, as received.
type AssertReadTailData = Expect<
  Equal<
    Extract<ReadTailResult, { ok: true }>["data"],
    [
      { body: string; headers: { "Content-Location": string; "X-Revision"?: string } },
      ...Metadata[],
    ]
  >
>;
// Each part past the root decodes by the media its Content-Type matches: CSS and JavaScript as text, and an image as bytes.
type AssertReadPageData = Expect<
  Equal<
    Extract<ReadPageResult, { ok: true }>["data"],
    [
      { body: string; headers: { "Content-Location": string } },
      ...{ body: string | Uint8Array; headers: { "Content-Location": string } }[],
    ]
  >
>;
type AssertReadFormData = Expect<
  Equal<
    Extract<ReadFormResult, { ok: true }>["data"],
    [{ meta: Metadata }, { file: Uint8Array }, ...{ note: string }[]]
  >
>;
// A part repeated by name decodes each item as a text part, which never decodes to `null`, so an array component admitting `null` beside it and in its items arrives as an array of its items without `null`.
type ReadTalliesData = Extract<ReadTalliesResult, { ok: true }>["data"];
type AssertReadTalliesNotes = Expect<Equal<ReadTalliesData["notes"], string[] | undefined>>;
type AssertReadTalliesCounts = Expect<Equal<ReadTalliesData["counts"], number[] | undefined>>;

// 4. An MSW resolver receives the decoded parts as a tuple, with bytes for an upload.
type AssertUploadDocumentResolver = Expect<
  Equal<UploadDocumentResolverInput["body"], [MswMetadata, Uint8Array]>
>;
// A part whose media mixes text and bytes arrives as a string or as bytes, by the media it was sent under.
type AssertPublishPageResolver = Expect<
  Equal<PublishPageResolverInput["body"], [string, ...(string | Uint8Array)[]]>
>;
type AssertUploadAssetsResolver = Expect<
  Equal<UploadAssetsResolverInput["body"], (string | Uint8Array)[]>
>;
type AssertClosedPartsResolver = Expect<
  Equal<ClosedPartsResolverInput["body"], [string, MswMetadata]>
>;
type AssertSendBundleResolver = Expect<
  Equal<SendBundleResolverInput["body"], [unknown[], [string, string, Uint8Array]]>
>;
// A part carrying a multipart body oasts does not frame arrives as its bytes, whatever boundary it was sent with.
type AssertSendDigestResolver = Expect<
  Equal<SendDigestResolverInput["body"], [Uint8Array, string | Uint8Array, Uint8Array]>
>;
type AssertSubmitArchiveResolver = Expect<
  Equal<SubmitArchiveResolverInput["body"], { archive: Uint8Array }>
>;
type AssertSubmitFormResolver = Expect<
  Equal<
    SubmitFormResolverInput["body"],
    [{ meta: MswMetadata }, { file: Uint8Array }, ...{ note: string }[]]
  >
>;
type AssertSubmitAttachmentsResolver = Expect<
  Equal<
    SubmitAttachmentsResolverInput["body"],
    [{ meta: MswMetadata }, ...{ [name: string]: Uint8Array }[]]
  >
>;
// A text part never decodes to `null`, so a nullable text slot arrives as its schema's type without it.
type AssertSendRemarksResolver = Expect<Equal<SendRemarksResolverInput["body"], [string]>>;
type AssertSendTalliesNotes = Expect<
  Equal<SendTalliesResolverInput["body"]["notes"], string[] | undefined>
>;
type AssertSendTalliesCounts = Expect<
  Equal<SendTalliesResolverInput["body"]["counts"], number[] | undefined>
>;

// 5. The types artifact represents a multipart payload as `unknown`.
type AssertUploadDocumentRequest = Expect<Equal<UploadDocumentRequest["body"], unknown>>;
type AssertReadDocumentResponse = Expect<Equal<ReadDocumentResponse200, unknown>>;
