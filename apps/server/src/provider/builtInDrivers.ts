import { AcpRegistryDriver, type AcpRegistryDriverEnv } from "@noli/provider-acp-registry/server";
import { qualifiedOnly } from "@noli/contracts";
import { AntigravityDriver, type AntigravityDriverEnv } from "./Drivers/AntigravityDriver.ts";
import { ClaudeDriver, type ClaudeDriverEnv } from "./Drivers/ClaudeDriver.ts";
import { CodexDriver, type CodexDriverEnv } from "./Drivers/CodexDriver.ts";
import { CursorDriver, type CursorDriverEnv } from "@noli/provider-cursor/server";
import { FxDriver, type FxDriverEnv } from "@noli/provider-fx/server";
import { OpenCodeDriver, type OpenCodeDriverEnv } from "@noli/provider-opencode/server";
import { MuseDriver, type MuseDriverEnv } from "@noli/provider-muse/server";
import { PiDriver, type PiDriverEnv } from "@noli/provider-pi/server";
import type { AnyProviderDriver, ProviderUsageReaderEnv } from "@noli/provider-core/server/driver";
import { KiroDriver, type KiroDriverEnv } from "@noli/provider-kiro/server";

export type BuiltInDriversEnv =
  | AcpRegistryDriverEnv
  | AntigravityDriverEnv
  | ClaudeDriverEnv
  | CodexDriverEnv
  | CursorDriverEnv
  | FxDriverEnv
  | KiroDriverEnv
  | OpenCodeDriverEnv
  | PiDriverEnv
  | MuseDriverEnv;

export const BUILT_IN_DRIVERS: ReadonlyArray<AnyProviderDriver<BuiltInDriversEnv>> = qualifiedOnly([
  CodexDriver,
  ClaudeDriver,
  CursorDriver,
  FxDriver,
  OpenCodeDriver,
  AntigravityDriver,
  KiroDriver,
  PiDriver,
  MuseDriver,
  AcpRegistryDriver,
]);

export type BuiltInUsageReadersEnv =
  | ProviderUsageReaderEnv<typeof ClaudeDriver>
  | ProviderUsageReaderEnv<typeof CodexDriver>
  | ProviderUsageReaderEnv<typeof OpenCodeDriver>
  | ProviderUsageReaderEnv<typeof AntigravityDriver>
  | ProviderUsageReaderEnv<typeof CursorDriver>
  | ProviderUsageReaderEnv<typeof PiDriver>
  | ProviderUsageReaderEnv<typeof MuseDriver>;

/** Order matters: aggregation keeps the first duplicate record. */
export const BUILT_IN_USAGE_DRIVERS: ReadonlyArray<
  AnyProviderDriver<BuiltInDriversEnv, BuiltInUsageReadersEnv>
> = qualifiedOnly([
  ClaudeDriver,
  CodexDriver,
  PiDriver,
  OpenCodeDriver,
  MuseDriver,
  AntigravityDriver,
  CursorDriver,
]);
