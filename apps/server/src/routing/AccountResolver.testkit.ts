import type { AccountRecord, ServerProvider } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ProviderRegistryMock from "../provider/testUtils/providerRegistryMock.ts";

/** What the account resolver reads: these accounts, and these provider snapshots. */
export const layerAccounts = (
  accounts: ReadonlyArray<AccountRecord> = [],
  providers: ReadonlyArray<ServerProvider> = [],
) =>
  Layer.merge(
    Layer.mock(AccountStore.AccountStore)({ list: Effect.succeed(accounts) }),
    ProviderRegistryMock.layer(providers),
  );
