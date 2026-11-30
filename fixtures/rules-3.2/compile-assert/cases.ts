// Type-level assertions for the OpenAPI 3.2 rule changes this fixture exercises. The file has no
// runtime behavior and is typechecked only after the emitter writes the sibling `../generated`
// tree.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { GetPetResult } from "../generated/client/operations/getpet.js";
import type { PutAlbumInput } from "../generated/client/operations/putalbum.js";
import type { Cat } from "../generated/types/components/cat.js";
import type { Dog } from "../generated/types/components/dog.js";
import type { OtherPet } from "../generated/types/components/otherpet.js";
import type { Pet } from "../generated/types/components/pet.js";
import type { GetPetResponse404 } from "../generated/types/operations/getpet.js";

// Invariant type equality: true only when A and B are mutually assignable in both variance
// positions. One-way assignability would let a too-wide declared type pass silently.
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// 1. A 3.2 response may omit `description`: the 404 that declares only a `summary` still types its
//    bodyless response and keeps its own result arm.
type Assert404HasNoBody = Expect<Equal<GetPetResponse404, null>>;
type Assert404Arm = Expect<
  Equal<Extract<GetPetResult, { outcome: 404 }>["status"], 404>
>;

// 5. `defaultMapping` makes OtherPet a member of the union without a tag of its own: the union is
//    exactly the three branches, and a `cat` tag still selects Cat alone among the tagged members.
type AssertPetMembers = Expect<Equal<Pet, Cat | Dog | OtherPet>>;
type AssertCatTagSelectsCat = Expect<Equal<Extract<Pet, { petType: "cat" }>, Cat>>;
type AssertDefaultIsUntagged = Expect<Equal<Exclude<Pet, Cat | Dog>, OtherPet>>;

// 8. In 3.2 an array inside a multipart part defaults to application/json, so an array of binary
//    string arrays is sent as JSON text per item rather than flattened into file uploads.
type AssertPagesAreJsonArrays = Expect<
  Equal<PutAlbumInput["body"]["pages"], string[][] | undefined>
>;
type AssertGridIsNumberMatrix = Expect<Equal<PutAlbumInput["body"]["grid"], number[][]>>;

export type Assertions = [
  Assert404HasNoBody,
  Assert404Arm,
  AssertPetMembers,
  AssertCatTagSelectsCat,
  AssertDefaultIsUntagged,
  AssertPagesAreJsonArrays,
  AssertGridIsNumberMatrix,
];
