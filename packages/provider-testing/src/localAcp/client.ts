import { ProviderDriverKind } from "@t3tools/contracts";
import { defineProviderClient } from "@t3tools/provider-core/client";

import { LocalAcpSettings } from "./settings.ts";

export const localAcpClient = defineProviderClient({
  driverKind: ProviderDriverKind.make("localAcp"),
  label: "Local ACP (test)",
  settingsSchema: LocalAcpSettings,
  hasDefaultInstance: false,
});
