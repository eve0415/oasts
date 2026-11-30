// Type-level assertions for the OpenAPI 3.2 HTTP methods this fixture declares: the fixed `query` method and the `additionalOperations` map. The file has no runtime behavior and is typechecked only after the emitter writes the sibling `../generated`, `../generated-msw` and `../generated-tanstack` trees.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { HttpHandler } from "msw";

import type { CopyItemsCallbacks } from "../generated/types/callbacks/index.js";
import type { Filter } from "../generated/types/components/filter.js";
import type { Item } from "../generated/types/components/item.js";
import type { Webhooks } from "../generated/types/webhooks/index.js";
import type { SearchItemsInput } from "../generated/client/operations/searchitems.js";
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

// Invariant type equality: true only when A and B are mutually assignable in both variance positions. One-way assignability would let a too-wide declared type pass silently.
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// 1. Method keys carry the spelling each method is sent with: a fixed method is its lowercase field name, an additionalOperations key is written as declared, quoted where it has to be.
type AssertCollectionMethods = Expect<Equal<keyof paths["/items"], "get" | "query" | "COPY">>;
type AssertItemMethods = Expect<
  Equal<keyof paths["/items/{itemId}"], "get" | "query" | "purge" | "X-PURGE">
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

// 3. Every method gets an MSW handler, QUERY and the custom methods included.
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

// 4. An operation may take the name of a helper its handler module imports: these modules compile, and each export is the operation's own.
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

// 5. QUERY is a read: a query descriptor whose key puts the body after a `["QUERY"]` element, so it can never equal the GET key on the same path. GET keys are untouched.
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

// 6. Custom methods promise neither safety nor idempotence, so they stay mutations.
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

export type {
  AssertCallbackMethod,
  AssertCollectionMethods,
  AssertCopyMutationKey,
  AssertHandlers,
  AssertItemMethods,
  AssertListKey,
  AssertNoCopyQuery,
  AssertPurgeMutationKey,
  AssertQueryHandlerBody,
  AssertQueryInputBody,
  AssertQueryItemMarker,
  AssertSearchKey,
  AssertSearchResolves,
  AssertShadowingHandlers,
  AssertShadowingResponse,
  AssertWebhookBody,
  AssertWebhookMethod,
};
