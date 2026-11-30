// Type-level assertions for the OpenAPI 3.2 HTTP methods this fixture declares: the fixed `query` method and the `additionalOperations` map. The file has no runtime behavior and is typechecked only after the emitter writes the sibling `../generated`, `../generated-msw` and `../generated-tanstack` trees.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { HttpHandler } from "msw";

import type { CopyItemsCallbacks } from "../generated/types/callbacks/index.js";
import type { Filter } from "../generated/types/components/filter.js";
import type { Item } from "../generated/types/components/item.js";
import type { Webhooks } from "../generated/types/webhooks/index.js";
import type { SearchItemsInput } from "../generated/client/operations/searchitems.js";
import type { connectLocks } from "../generated/client/operations/connectlocks.js";
import type { method4C4F434BLocks } from "../generated/client/operations/method4c4f434blocks.js";
import type { method6C6F636BLocks } from "../generated/client/operations/method6c6f636blocks.js";
import type { method7061746368Drafts } from "../generated/client/operations/method7061746368drafts.js";
import type { patchDrafts } from "../generated/client/operations/patchdrafts.js";
import { copyItemsHandler } from "../generated-msw/msw/handlers/copyitems.js";
import { httpHandler, type HttpResponse } from "../generated-msw/msw/handlers/http.js";
import { methodHandler } from "../generated-msw/msw/handlers/method.js";
import { pathTemplateHandler } from "../generated-msw/msw/handlers/pathtemplate.js";
import { purgeItemsByItemIdHandler } from "../generated-msw/msw/handlers/purgeitemsbyitemid.js";
import { queryItemHandler } from "../generated-msw/msw/handlers/queryitem.js";
import {
  searchItemsHandler,
  type SearchItemsResolverInput,
} from "../generated-msw/msw/handlers/searchitems.js";
import { xPurgeItemsByItemIdHandler } from "../generated-msw/msw/handlers/xpurgeitemsbyitemid.js";
import type { paths } from "../generated-msw/msw/paths.js";
import type { ListItemsQueryKey } from "../generated-tanstack/tanstack/operations/listitems.js";
import type { QueryItemQueryKey } from "../generated-tanstack/tanstack/operations/queryitem.js";
import {
  searchItemsQuery,
  type SearchItemsQueryKey,
} from "../generated-tanstack/tanstack/operations/searchitems.js";
import { copyItemsMutation } from "../generated-tanstack/tanstack/operations/copyitems.js";
import { xPurgeItemsByItemIdMutation } from "../generated-tanstack/tanstack/operations/xpurgeitemsbyitemid.js";
import { method7061746368DraftsMutation } from "../generated-tanstack/tanstack/operations/method7061746368drafts.js";
import { patchDraftsMutation } from "../generated-tanstack/tanstack/operations/patchdrafts.js";

// Invariant type equality: true only when A and B are mutually assignable in both variance positions. One-way assignability would let a too-wide declared type pass silently.
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// 1. Method keys carry the spelling each method is sent with: a fixed method is its lowercase field name, an additionalOperations key is written as declared, quoted where it has to be.
type AssertCollectionMethods = Expect<Equal<keyof paths["/items"], "get" | "query" | "COPY">>;
type AssertItemMethods = Expect<
  Equal<keyof paths["/items/{itemId}"], "get" | "query" | "purge" | "X-PURGE">
>;
type AssertLockMethods = Expect<
  Equal<keyof paths["/locks"], "trace" | "CONNECT" | "LOCK" | "lock">
>;
// A key spelled exactly like a fixed field is a method of its own, keyed apart from the fixed one so both keep a member.
type AssertDraftMethods = Expect<
  Equal<keyof paths["/drafts"], "patch" | "additionalOperations/patch">
>;
type AssertWebhookMethod = Expect<Equal<keyof Webhooks["itemChanged"], "NOTIFY">>;
type AssertCallbackMethod = Expect<
  Equal<keyof CopyItemsCallbacks["onCopied"]["{$request.header.Destination}"], "query">
>;
type AssertWebhookBody = Expect<
  Equal<Webhooks["itemChanged"]["NOTIFY"]["request"]["body"], Item>
>;

// 2. QUERY carries a request body, on the client and in the handler's projected input.
type AssertQueryInputBody = Expect<Equal<SearchItemsInput["body"], Filter>>;
type AssertQueryHandlerBody = Expect<Equal<SearchItemsResolverInput["body"], Filter>>;

// 3. Every method MSW can match gets a handler, QUERY and the custom methods included.
type AssertHandlers = Expect<
  Equal<
    [
      ReturnType<typeof searchItemsHandler>,
      ReturnType<typeof queryItemHandler>,
      ReturnType<typeof copyItemsHandler>,
      ReturnType<typeof purgeItemsByItemIdHandler>,
      ReturnType<typeof xPurgeItemsByItemIdHandler>,
    ],
    [HttpHandler, HttpHandler, HttpHandler, HttpHandler, HttpHandler]
  >
>;

// 4. A key Fetch forbids and keys that differ only by case still get a client function, and the case-only pair is told apart by spelling each method out in hex; MSW gets no handler for any of them.
type AssertUnmockableClients = Expect<
  Equal<
    [
      Awaited<ReturnType<typeof connectLocks>>["ok"],
      Awaited<ReturnType<typeof method4C4F434BLocks>>["ok"],
      Awaited<ReturnType<typeof method6C6F636BLocks>>["ok"],
    ],
    [boolean, boolean, boolean]
  >
>;

// 5. An operation may take the name of a helper its handler module imports: these modules compile, and each export is the operation's own.
type AssertShadowingHandlers = Expect<
  Equal<
    [
      ReturnType<typeof methodHandler>,
      ReturnType<typeof pathTemplateHandler>,
      ReturnType<typeof httpHandler>,
    ],
    [HttpHandler, HttpHandler, HttpHandler]
  >
>;
type AssertShadowingResponse = Expect<Equal<HttpResponse["status"], 200>>;

// 6. QUERY is a read: a query descriptor whose key puts the body after a `["QUERY"]` element, so it can never equal the GET key on the same path. GET keys are untouched.
type AssertListKey = Expect<Equal<ListItemsQueryKey, readonly ["api", "items"]>>;
type AssertSearchKey = Expect<
  Equal<
    SearchItemsQueryKey,
    | readonly ["api", "items", readonly ["QUERY"]]
    | readonly ["api", "items", readonly ["QUERY"], { body: Filter }]
  >
>;
type AssertQueryItemMarker = Expect<Equal<QueryItemQueryKey[3], readonly ["QUERY"]>>;
type AssertSearchResolves = Expect<
  Equal<Awaited<ReturnType<ReturnType<typeof searchItemsQuery>["queryFn"]>>, Item[]>
>;

// 7. Custom methods promise neither safety nor idempotence, so they stay mutations.
type AssertCopyMutationKey = Expect<
  Equal<ReturnType<typeof copyItemsMutation>["mutationKey"], readonly ["api", "copyItems"]>
>;
type AssertPurgeMutationKey = Expect<
  Equal<
    ReturnType<typeof xPurgeItemsByItemIdMutation>["mutationKey"],
    readonly ["api", "xPurgeItemsByItemId"]
  >
>;
type AssertNoCopyQuery = Expect<
  Equal<"queryKey" extends keyof ReturnType<typeof copyItemsMutation> ? true : false, false>
>;

// 8. A lowercase `patch` key beside the fixed `patch` field gets its own client function and mutation, under a spelled-out name that never takes the fixed method's; MSW gets no handler for either, since it matches methods case-insensitively.
type AssertDraftClients = Expect<
  Equal<
    [
      Awaited<ReturnType<typeof patchDrafts>>["ok"],
      Awaited<ReturnType<typeof method7061746368Drafts>>["ok"],
    ],
    [boolean, boolean]
  >
>;
type AssertDraftMutationKeys = Expect<
  Equal<
    [
      ReturnType<typeof patchDraftsMutation>["mutationKey"],
      ReturnType<typeof method7061746368DraftsMutation>["mutationKey"],
    ],
    [readonly ["api", "patchDrafts"], readonly ["api", "method7061746368Drafts"]]
  >
>;

export type {
  AssertCallbackMethod,
  AssertCollectionMethods,
  AssertCopyMutationKey,
  AssertDraftClients,
  AssertDraftMethods,
  AssertDraftMutationKeys,
  AssertHandlers,
  AssertItemMethods,
  AssertListKey,
  AssertLockMethods,
  AssertNoCopyQuery,
  AssertPurgeMutationKey,
  AssertQueryHandlerBody,
  AssertQueryInputBody,
  AssertQueryItemMarker,
  AssertSearchKey,
  AssertSearchResolves,
  AssertShadowingHandlers,
  AssertShadowingResponse,
  AssertUnmockableClients,
  AssertWebhookBody,
  AssertWebhookMethod,
};
