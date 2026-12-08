// Type-level assertions over what the Swagger 2.0 showcase converts to, typechecked only after the
// emitter writes the sibling `../generated-client` tree from `oasts-client.yaml`.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { DocumentAuthProviders } from "../generated-client/client/auth.js";
import type {
  ListPetsInput,
  ListPetsResult,
} from "../generated-client/client/operations/listpets.js";
import type { SearchPetsInput } from "../generated-client/client/operations/searchpets.js";
import type { UploadPhotoInput } from "../generated-client/client/operations/uploadphoto.js";
import type { Owner } from "../generated-client/types/components/owner.js";
import type { Pet, PetRequest } from "../generated-client/types/components/pet.js";
import type { AuthProvider } from "../generated-client/runtime/transport.js";

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// M7: `listPets` produces JSON, XML and `text/plain` from one schema. The XML media is omitted, so
// no arm carries it, and the text media is typed as a string beside the JSON arm.
type ListPets200 = Extract<ListPetsResult, { outcome: 200 }>;
type AssertJsonArm = Expect<
  Equal<Extract<ListPets200, { contentType: "application/json" }>["data"], Pet[]>
>;
type AssertTextArm = Expect<
  Equal<Extract<ListPets200, { contentType: "text/plain" }>["data"], string>
>;
type AssertNoXmlArm = Expect<
  Equal<Extract<ListPetsResult, { contentType: "application/xml" }>, never>
>;
type AssertMediaOf200 = Expect<
  Equal<ListPets200["contentType"], "application/json" | "text/plain">
>;

// M12: a `type: file` form field is base64 text in a urlencoded body and a binary part in a
// multipart one.
type AssertUrlencodedFile = Expect<
  Equal<SearchPetsInput["body"]["attachment"], string | undefined>
>;
type AssertMultipartFile = Expect<Equal<UploadPhotoInput["body"]["file"], Blob | File>>;

// M15: a `tsv` query parameter is a string the caller serializes; M13 keeps a delimited one an array.
type AssertCallerSerialized = Expect<Equal<ListPetsInput["query"]["colors"], string | undefined>>;
type AssertDelimitedArray = Expect<Equal<ListPetsInput["query"]["ids"], number[] | undefined>>;

// M38: `x-nullable: true` admits null.
type AssertNullable = Expect<Equal<Pet["nickname"], string | null | undefined>>;
type AssertNullableRef = Expect<Equal<Pet["owner"], Owner | null | undefined>>;

// M42: the readOnly `id` is absent from the request variant and present in the response one.
type AssertReadOnlyDropped = Expect<Equal<"id" extends keyof PetRequest ? true : false, false>>;
type AssertReadOnlyKept = Expect<Equal<Pet["id"], number | undefined>>;

// M36: the oauth2 scopes form a literal union, and an `x-` key inside `scopes` is not one of them.
type AssertScopes = Expect<
  Equal<DocumentAuthProviders["petsAuth"], AuthProvider<"read:pets" | "write:pets">>
>;
