import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

import * as ServerConfig from "../config.ts";
import * as AntigravityInstallation from "./AntigravityInstallation.ts";
import { makeAntigravityRefresh } from "./antigravityRefresh.ts";
import { decodeAntigravityCredential, encodeAntigravityCredential } from "./antigravitySignIn.ts";

const ACCOUNT = AccountId.make("8c3d4e5f-6a7b-4c8d-9e0f-1a2b3c4d5e6f");
const RECORD = encodeAntigravityCredential({
  token: {
    access_token: "access-1",
    refresh_token: "refresh-1",
    expiry: "2099-01-01T00:00:00Z",
    token_type: "Bearer",
  },
  id_token_email: "person@example.com",
});

// A stand-in for `agy usage --json`: it renews only a token marked expired, as the client does.
const renewingClient = (renewed: string) =>
  [
    "#!/bin/sh",
    'token="$HOME/.gemini/antigravity-cli/antigravity-oauth-token"',
    `[ "$1 $2" = "usage --json" ] || exit 9`,
    `grep -q '"refresh_token":"refresh-1"' "$token" || exit 8`,
    `grep -q '"expires_in":0' "$token" || exit 7`,
    `printf '%s' '${renewed}' > "$token"`,
    `printf '%s' '{"status":"SUCCESS"}'`,
    "",
  ].join("\n");

const refreshWith = Effect.fn("refreshWith")(function* (client: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const root = yield* fs.makeTempDirectoryScoped({ prefix: "noli-agy-refresh-" });
  const executablePath = path.join(root, "agy");
  yield* fs.writeFileString(executablePath, client);
  yield* fs.chmod(executablePath, 0o755);
  const installation = Layer.succeed(
    AntigravityInstallation.AntigravityInstallation,
    AntigravityInstallation.AntigravityInstallation.of({
      resolve: () => Effect.succeed({ executablePath, version: "1.5.22" }),
      acquire: () => Effect.succeed({ executablePath, version: "1.5.22" }),
      compatibility: () => Effect.undefined,
    }),
  );
  const config = yield* ServerConfig.ServerConfig;
  const refresher = yield* makeAntigravityRefresh.pipe(Effect.provide(installation));
  const result = yield* refresher
    .refresh({ accountId: ACCOUNT, credential: RECORD })
    .pipe(Effect.result);
  const profile = path.join(config.stateDir, "providers", "antigravity", "refresh", ACCOUNT);
  return { refresher, result, profileLeft: yield* fs.exists(profile) };
});

const layer = ServerConfig.layerTest(process.cwd(), { prefix: "noli-agy-refresh-config-" }).pipe(
  Layer.provideMerge(NodeServices.layer),
);

// The fake client is a POSIX shell script.
describe("Antigravity refresh", () => {
  it.layer(layer)((it) => {
    it.effect("proves the rotation and returns the renewed record with its refresh token", () =>
      Effect.gen(function* () {
        if (yield* HostProcess.isWindows) return;
        const { refresher, result, profileLeft } = yield* refreshWith(
          renewingClient(
            JSON.stringify({
              token: { access_token: "access-2", expiry: "2099-06-01T00:00:00Z" },
              id_token_email: "person@example.com",
            }),
          ),
        );
        expect(result._tag).toBe("Success");
        if (result._tag !== "Success") return;
        const renewed = decodeAntigravityCredential(result.success);
        expect(renewed?.token.access_token).toBe("access-2");
        // The client kept the grant, so the record keeps the refresh token it had.
        expect(renewed?.token.refresh_token).toBe("refresh-1");
        expect(renewed?.id_token_email).toBe("person@example.com");
        expect(refresher.expiresAt(result.success)).toBe(Date.parse("2099-06-01T00:00:00Z"));
        expect(profileLeft).toBe(false);
      }).pipe(Effect.scoped),
    );

    it.effect.each([
      {
        name: "an unchanged token as transient",
        client: "#!/bin/sh\nexit 0\n",
        reason: "transient",
      },
      {
        name: "a refused grant as rejected",
        client: "#!/bin/sh\necho 'Error: invalid_grant. Please sign in again.' >&2\nexit 1\n",
        reason: "rejected",
      },
    ])("reports $name", ({ client, reason }) =>
      Effect.gen(function* () {
        if (yield* HostProcess.isWindows) return;
        const { result, profileLeft } = yield* refreshWith(client);
        expect(result._tag).toBe("Failure");
        if (result._tag === "Failure") expect(result.failure.reason).toBe(reason);
        expect(profileLeft).toBe(false);
      }).pipe(Effect.scoped),
    );

    it.effect("refreshes only records that hold a refresh token", () =>
      Effect.gen(function* () {
        const { refresher } = yield* refreshWith("#!/bin/sh\nexit 0\n");
        const accessOnly = encodeAntigravityCredential({
          token: { access_token: "access-1", expiry: "2099-01-01T00:00:00Z" },
        });
        expect(refresher.expiresAt(RECORD)).toBe(Date.parse("2099-01-01T00:00:00Z"));
        expect(refresher.expiresAt(accessOnly)).toBeNull();
      }).pipe(Effect.scoped),
    );
  });
});
