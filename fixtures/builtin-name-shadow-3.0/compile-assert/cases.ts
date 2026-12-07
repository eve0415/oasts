// Typechecked after the emitter generates the sibling `../generated` tree.
//
// The document declares components named after TypeScript's global generics and after the
// identifiers the client emitter injects. The point of this fixture is that all of it is legal
// OpenAPI and none of it is renamed on the way out: the emitters keep clear of the collision, the
// document keeps its names.

import type { Promise as PromiseComponent } from "../generated/types/components/promise.js";
import type { Record as RecordComponent } from "../generated/types/components/record.js";
import type { RecordHolder } from "../generated/types/components/recordholder.js";
import type { Transport as TransportComponent } from "../generated/types/components/transport.js";
import { probePromise } from "../generated/client/operations/probepromise.js";
import { createTransport } from "../generated/runtime/transport.js";
import type { FormUint8ArrayResult } from "../generated/client/operations/formuint8array.js";
import type { SendUint8ArrayInput } from "../generated/client/operations/senduint8array.js";
import type { UploadBlobInput } from "../generated/client/operations/uploadblob.js";
import type { UploadFileInput } from "../generated/client/operations/uploadfile.js";
import type { FormUint8ArrayResolverInput } from "../generated-msw/msw/handlers/formuint8array.js";
import type {
  SendUint8ArrayResolverInput,
  SendUint8ArrayResponse,
} from "../generated-msw/msw/handlers/senduint8array.js";

// The document's names survive. A fix that reserved `Record`/`Promise` and renamed the components
// out of the way would fail here, which is the reason it is pinned rather than assumed.
// Known and deliberately not pinned here: the document also declares a component named `Issue`,
// which the validators artifact exports as `Issue2` while the types artifact still exports it as
// `Issue`. That divergence is `reserve_names` running inside the terminal validators emitter, after
// the types emitter has already written its files — a separate defect from the shadowing this
// fixture guards. What this fixture pins for `Issue` is only that the client operation module no
// longer lands a duplicate declaration (TS2300), not that the two artifacts agree on the name.
export function componentsKeepTheirNames(
  record: RecordComponent,
  promise: PromiseComponent,
  transport: TransportComponent,
): [RecordComponent, PromiseComponent, TransportComponent] {
  return [record, promise, transport];
}

// `RecordHolder` merges declared properties with an index signature. That is the shape the types
// emitter used to render as `... & Record<string, string>`, which resolved to the component above
// instead of the built-in.
export function indexSignatureStillAcceptsExtraKeys(holder: RecordHolder): string | undefined {
  // Reading an undeclared key only typechecks while the index-signature half of the intersection
  // is still an index signature. Had `Record<string, string>` resolved to the `Record` component,
  // the half would be that object type and this would not compile.
  return holder["any-extension-key"];
}

// The operation module names `Promise<...>` in its own signature while importing a component
// called `Promise`. The built-in has to be the one that wins, or `await` here does not typecheck.
export async function operationStillReturnsAPromise(): Promise<string> {
  const result = await probePromise(
    createTransport({ baseUrl: "https://api.example.test/v1" }),
    { query: { mode: "alpha" }, body: { id: "x" } },
  );
  return result.outcome === 200 ? result.data.id : "failed";
}

// These modules import a component named after a global the module itself types a value with: the
// bytes of a binary body or part and the client's upload handles. The global has to be the one the
// module names, so the built-in values below typecheck; were the import left unaliased, each would
// be the component, a string enum, and every assignment here would fail.
const bytes = new Uint8Array([1, 2]);
export const sentBytes: SendUint8ArrayInput["body"] = bytes;
export const uploadedBlob: UploadBlobInput["body"]["file"] = new Blob([bytes]);
export const uploadedFile: UploadFileInput["body"]["file"] = new File([bytes], "f.bin");
// A `File` is a `Blob`, so the assignment above passes under either reading; only the type itself tells the global from the component.
export const uploadIsAFileHandle: [UploadFileInput["body"]["file"]] extends [Blob | File]
  ? true
  : false = true;
export function decodedBytes(result: FormUint8ArrayResult): Uint8Array | undefined {
  return result.outcome === 200 ? result.data.file : undefined;
}
export function receivedBytes(input: SendUint8ArrayResolverInput): Uint8Array {
  return input.body;
}
export function receivedPart(input: FormUint8ArrayResolverInput): Uint8Array {
  return input.body.file;
}
export const respondedBytes: SendUint8ArrayResponse = {
  match: 200,
  status: 200,
  contentType: "application/octet-stream",
  body: bytes,
};
