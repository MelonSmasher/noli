import type { AccountRecord, ServerProvider } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ProviderRegistryMock from "../provider/testUtils/providerRegistryMock.ts";
import * as AccountResolver from "./AccountResolver.ts";

/** What the account resolver reads: these accounts, read again on each call, and these provider snapshots. */
export const layerAccounts = (
  accounts: ReadonlyArray<AccountRecord> = [],
  providers: ReadonlyArray<ServerProvider> = [],
) =>
  Layer.merge(
    Layer.mock(AccountStore.AccountStore)({ list: Effect.sync(() => [...accounts]) }),
    ProviderRegistryMock.layer(providers),
  );

/** Every selection names a registered instance, so none is "any account" and each passes through. */
export const layerPinned = Layer.mock(AccountResolver.AccountResolver)({
  resolve: (input) => Effect.succeed({ selection: input.selection }),
});
