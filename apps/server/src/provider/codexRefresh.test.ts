import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Base64Url from "effect/encoding/Base64Url";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

import * as ServerConfig from "../config.ts";
import { decodeCodexCredential, encodeCodexCredential } from "./accountApiKey.ts";
import * as CodexInstallation from "./CodexInstallation.ts";
import { codexExpiresAt, makeCodexRefresh } from "./codexRefresh.ts";

const ACCOUNT = AccountId.make("2f1e0d9c-8b7a-4c6d-9e5f-4a3b2c1d0e9f");
const accessToken = (exp: number) =>
  `${Base64Url.encode('{"alg":"none"}')}.${Base64Url.encode(JSON.stringify({ exp }))}.sig`;
const BEFORE = accessToken(4_000_000_000);
const RENEWED = accessToken(4_000_900_000);
const RECORD = encodeCodexCredential({
  auth_mode: "chatgpt",
  OPENAI_API_KEY: null,
  tokens: {
    id_token: "id-token",
    access_token: BEFORE,
    refresh_token: "refresh-token-1",
    account_id: "account-1",
  },
  last_refresh: "2026-12-12T00:00:00Z",
});

const refreshWith = Effect.fn("refreshWith")(function* (scenario: "rotate" | "keep" | "signedOut") {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const root = yield* fs.makeTempDirectoryScoped({ prefix: "noli-codex-refresh-" });
  const executablePath = path.join(root, "codex");
  const peer = path.join(import.meta.dirname, "testFixtures", "codexRefreshMockPeer.mjs");
  // The refresher builds the client's env from scratch, so the script sets the mock's own.
  yield* fs.writeFileString(
    executablePath,
    [
      "#!/bin/sh",
      `NOLI_CODEX_REFRESH_SCENARIO=${scenario} NOLI_CODEX_RENEWED_ACCESS_TOKEN='${RENEWED}' exec "${process.execPath}" "${peer}" "$@"`,
      "",
    ].join("\n"),
  );
  yield* fs.chmod(executablePath, 0o755);
  const installation = Layer.succeed(
    CodexInstallation.CodexInstallation,
    CodexInstallation.CodexInstallation.of({
      resolve: () => Effect.succeed({ executablePath, version: "0.177.3" }),
      acquire: () => Effect.succeed({ executablePath, version: "0.177.3" }),
      compatibility: () => Effect.undefined,
    }),
  );
  const config = yield* ServerConfig.ServerConfig;
  const refresher = yield* makeCodexRefresh.pipe(Effect.provide(installation));
  const result = yield* refresher
    .refresh({ accountId: ACCOUNT, credential: RECORD })
    .pipe(Effect.result);
  const profile = path.join(config.stateDir, "providers", "codex", "refresh", ACCOUNT);
  return { refresher, result, profileLeft: yield* fs.exists(profile) };
});

const layer = ServerConfig.layerTest(process.cwd(), { prefix: "noli-codex-refresh-config-" }).pipe(
  Layer.provideMerge(NodeServices.layer),
);

describe("Codex refresh", () => {
  it("reads the access token's expiry from its JWT and skips a record it cannot renew", () => {
    expect(codexExpiresAt(RECORD)).toBe(4_000_000_000_000);
    const accessOnly = encodeCodexCredential({
      tokens: { access_token: BEFORE, refresh_token: "" },
    });
    expect(codexExpiresAt(accessOnly)).toBeNull();
  });

  // The fake client is a POSIX shell script.
  it.layer(layer)((it) => {
    it.effect("proves the rotation and returns the renewed record", () =>
      Effect.gen(function* () {
        if (yield* HostProcess.isWindows) return;
        const { refresher, result, profileLeft } = yield* refreshWith("rotate");
        expect(result._tag).toBe("Success");
        if (result._tag !== "Success") return;
        const renewed = decodeCodexCredential(result.success);
        expect(renewed?.tokens.access_token).toBe(RENEWED);
        expect(renewed?.tokens.refresh_token).toBe("refresh-token-2");
        expect(renewed?.["last_refresh"]).toBe("2026-12-12T00:00:00Z");
        expect(refresher.expiresAt(result.success)).toBe(4_000_900_000_000);
        expect(profileLeft).toBe(false);
      }).pipe(Effect.scoped),
    );

    it.effect("fails as transient when Codex answers without renewing", () =>
      Effect.gen(function* () {
        if (yield* HostProcess.isWindows) return;
        const { result, profileLeft } = yield* refreshWith("keep");
        expect(result._tag).toBe("Failure");
        if (result._tag === "Failure") expect(result.failure.reason).toBe("transient");
        expect(profileLeft).toBe(false);
      }).pipe(Effect.scoped),
    );

    it.effect("fails as rejected when Codex no longer reports the account", () =>
      Effect.gen(function* () {
        if (yield* HostProcess.isWindows) return;
        const { result } = yield* refreshWith("signedOut");
        expect(result._tag).toBe("Failure");
        if (result._tag === "Failure") expect(result.failure.reason).toBe("rejected");
      }).pipe(Effect.scoped),
    );
  });
});
