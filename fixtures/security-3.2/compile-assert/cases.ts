// Type-level assertions for the OpenAPI 3.2 security changes this fixture declares: the device authorization flow's scopes, and security requirements keyed by URI references.
// The deprecated API key's `@deprecated` marker is documentation only and is asserted on the emitted text instead.
// The file has no runtime behavior and is typechecked only after the emitter writes the sibling `../generated` tree.
//
// Imports use `.js` suffixes because emit.importExtension resolves to `.js` over the on-disk `.ts`.

import type { Transport } from "../generated/runtime/transport.js";
import type { DocumentAuthProviders } from "../generated/client/auth.js";
import { listDevices } from "../generated/client/operations/listdevices.js";
import { listPartners } from "../generated/client/operations/listpartners.js";
import { renameDevice } from "../generated/client/operations/renamedevice.js";

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

// The fragment key names the component `deviceAuth`, and the relative key names `partnerToken` in `schemes.yaml`, which takes its component name there.
export type AssertSchemeNames = Expect<
  Equal<keyof DocumentAuthProviders, "deviceAuth" | "legacyKey" | "partnerToken">
>;

// The device authorization flow's scopes join the client credentials flow's: `offline_access` is declared only by the device flow and required by no operation.
export type AssertDeviceFlowScopes = Expect<
  Equal<
    Parameters<DocumentAuthProviders["deviceAuth"]>[0]["scopes"],
    readonly ("write:devices" | "read:devices" | "offline_access")[]
  >
>;

declare const tDevice: Transport<"deviceAuth">;
declare const tPartner: Transport<"partnerToken">;
declare const tBoth: Transport<"deviceAuth" | "partnerToken">;

// A requirement keyed by a fragment URI is satisfied by the component it names.
export function fragmentKeySatisfied(): void {
  void listDevices(tDevice, {});
  // @ts-expect-error The transport proves only partnerToken, so the deviceAuth credential is required.
  void listDevices(tPartner, {});
}

// A requirement keyed by a relative URI into another document is satisfied by the scheme it reaches there.
export function externalKeySatisfied(): void {
  void listPartners(tPartner, {});
  // @ts-expect-error The transport proves only deviceAuth, so the partnerToken credential is required.
  void listPartners(tDevice, {});
}

// An operation requiring both schemes needs both.
export function bothKeysRequired(): void {
  void renameDevice(tBoth, { path: { id: "d1" }, body: { id: "d1" } });
  // @ts-expect-error The transport proves only deviceAuth, so the partnerToken credential is required.
  void renameDevice(tDevice, { path: { id: "d1" }, body: { id: "d1" } });
  void renameDevice(tDevice, { path: { id: "d1" }, body: { id: "d1" } }, { auth: { partnerToken: "t" } });
}
