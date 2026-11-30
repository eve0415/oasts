// Type-level assertions for the OpenAPI 3.2 parameter forms this fixture declares: the querystring parameter location and the cookie parameter style.
// The file has no runtime behavior and is typechecked only after the emitter writes the sibling `../generated`, `../generated-msw` and `../generated-tanstack` trees.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { JsonFilter } from "../generated/types/components/jsonfilter.js";
import type { Rgb } from "../generated/types/components/rgb.js";
import type { SearchForm } from "../generated/types/components/searchform.js";
import type { SearchByFormRequest } from "../generated/types/operations/searchbyform.js";
import type { SearchByJsonRequest } from "../generated/types/operations/searchbyjson.js";
import type { SearchByTextRequest } from "../generated/types/operations/searchbytext.js";
import type { SearchByNullableTextRequest } from "../generated/types/operations/searchbynullabletext.js";
import type { SearchBySelectorRequest } from "../generated/types/operations/searchbyselector.js";
import type { GetPreferencesInput } from "../generated/client/operations/getpreferences.js";
import type { SearchByFormInput } from "../generated/client/operations/searchbyform.js";
import type { SearchByJsonInput } from "../generated/client/operations/searchbyjson.js";
import type { SearchByTextInput } from "../generated/client/operations/searchbytext.js";
import type { SearchByNullableTextInput } from "../generated/client/operations/searchbynullabletext.js";
import type { SearchBySelectorInput } from "../generated/client/operations/searchbyselector.js";
import type { SearchWithKeyInput } from "../generated/client/operations/searchwithkey.js";
import type { GetPreferencesResolverInput } from "../generated-msw/msw/handlers/getpreferences.js";
import type { SearchByFormResolverInput } from "../generated-msw/msw/handlers/searchbyform.js";
import type { SearchByJsonResolverInput } from "../generated-msw/msw/handlers/searchbyjson.js";
import type { SearchByTextResolverInput } from "../generated-msw/msw/handlers/searchbytext.js";
import type { SearchByNullableTextResolverInput } from "../generated-msw/msw/handlers/searchbynullabletext.js";
import type { SearchBySelectorResolverInput } from "../generated-msw/msw/handlers/searchbyselector.js";
import type { SearchByJsonQueryKey } from "../generated-tanstack/tanstack/operations/searchbyjson.js";
import type { SearchByTextQueryKey } from "../generated-tanstack/tanstack/operations/searchbytext.js";
import type { SearchBySelectorQueryKey } from "../generated-tanstack/tanstack/operations/searchbyselector.js";

// Invariant type equality: true only when A and B are mutually assignable in both variance positions.
// One-way assignability would let a too-wide declared type pass silently.
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// 1. The types artifact declares the querystring value itself under `querystring`, typed by its media schema, never under the parameter's name.
type AssertFormRequest = Expect<Equal<SearchByFormRequest, { querystring: SearchForm }>>;
type AssertJsonRequest = Expect<Equal<SearchByJsonRequest, { querystring?: JsonFilter }>>;
type AssertTextRequest = Expect<Equal<SearchByTextRequest, { querystring: string }>>;
// A query string is text and cannot carry a JSON null, so a text querystring is typed by the string part of its schema.
type AssertNullableTextRequest = Expect<
  Equal<SearchByNullableTextRequest, { querystring: string }>
>;
type AssertSelectorRequest = Expect<
  Equal<SearchBySelectorRequest, { querystring?: "name" | "price" }>
>;

// 2. The client input takes the same member: a form querystring as its planned fields, JSON as its schema, text as a string.
type AssertFormInput = Expect<
  Equal<
    SearchByFormInput,
    { querystring: { foo?: string; bar?: boolean; tags?: string[]; page?: number } }
  >
>;
type AssertJsonInput = Expect<Equal<SearchByJsonInput, { querystring?: JsonFilter }>>;
type AssertTextInput = Expect<Equal<SearchByTextInput, { querystring: string }>>;
type AssertNullableTextInput = Expect<Equal<SearchByNullableTextInput, { querystring: string }>>;
type AssertSelectorInput = Expect<
  Equal<SearchBySelectorInput, { querystring?: "name" | "price" }>
>;
type AssertKeyedInput = Expect<Equal<SearchWithKeyInput, { querystring?: { term?: string } }>>;

// 3. Cookie-style cookies keep their schema types: a primitive, an exploded array and an exploded object.
type AssertCookieInput = Expect<
  Equal<GetPreferencesInput, { cookie?: { theme?: string; color?: string[]; rgb?: Rgb } }>
>;

// 4. The MSW resolver receives the decoded querystring under the same name, absent only when the parameter is optional, and the cookie-style cookies projected by their schema.
type AssertFormResolver = Expect<Equal<SearchByFormResolverInput["querystring"], SearchForm>>;
type AssertJsonResolver = Expect<
  Equal<SearchByJsonResolverInput["querystring"], JsonFilter | undefined>
>;
type AssertTextResolver = Expect<Equal<SearchByTextResolverInput["querystring"], string>>;
type AssertNullableTextResolver = Expect<
  Equal<SearchByNullableTextResolverInput["querystring"], string>
>;
type AssertSelectorResolver = Expect<
  Equal<SearchBySelectorResolverInput["querystring"], "name" | "price" | undefined>
>;
type AssertCookieResolver = Expect<
  Equal<GetPreferencesResolverInput["cookies"]["color"], string[] | undefined>
>;

// 5. A querystring read keys on its value, so two calls that differ only in the querystring never share a cache entry.
type AssertJsonKey = Expect<
  Equal<
    SearchByJsonQueryKey,
    | readonly ["api", "json-search"]
    | readonly ["api", "json-search", { querystring: JsonFilter | undefined }]
  >
>;
type AssertTextKey = Expect<
  Equal<
    SearchByTextQueryKey,
    readonly ["api", "text-search"] | readonly ["api", "text-search", { querystring: string }]
  >
>;

type AssertSelectorKey = Expect<
  Equal<
    SearchBySelectorQueryKey,
    | readonly ["api", "selector-search"]
    | readonly ["api", "selector-search", { querystring: "name" | "price" | undefined }]
  >
>;

export type Assertions = [
  AssertFormRequest,
  AssertJsonRequest,
  AssertTextRequest,
  AssertNullableTextRequest,
  AssertSelectorRequest,
  AssertFormInput,
  AssertJsonInput,
  AssertTextInput,
  AssertNullableTextInput,
  AssertSelectorInput,
  AssertKeyedInput,
  AssertCookieInput,
  AssertFormResolver,
  AssertJsonResolver,
  AssertTextResolver,
  AssertNullableTextResolver,
  AssertSelectorResolver,
  AssertCookieResolver,
  AssertJsonKey,
  AssertTextKey,
  AssertSelectorKey,
];
