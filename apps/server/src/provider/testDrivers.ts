import { LocalAcpDriver, type LocalAcpDriverEnv } from "@noli/provider-testing/localAcp/server";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import type { AnyProviderDriver } from "@noli/provider-core/server/driver";

import * as ServerConfig from "../config.ts";

export type TestDriversEnv = LocalAcpDriverEnv;

/** Drivers that exist for dev replay and e2e scenarios; production servers never build them. */
export const TEST_DRIVERS: ReadonlyArray<AnyProviderDriver<TestDriversEnv>> = [LocalAcpDriver];

/** Test drivers are built when the server runs from source in dev, or with `NOLI_TEST_DRIVERS=1`. */
export const testDriversEnabled = Effect.gen(function* () {
  const config = yield* ServerConfig.ServerConfig;
  return (
    config.devUrl !== undefined || (yield* HostProcess.Environment).NOLI_TEST_DRIVERS === "1"
  );
});
