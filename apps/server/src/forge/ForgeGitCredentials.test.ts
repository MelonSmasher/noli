import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

import { layerManagedToolsTest } from "../managedTools/managedExecutable.testkit.ts";
import * as ProcessRunner from "../processRunner.ts";
import { GitCredentialHelpers, gitConfigEntriesEnv, reachesGitRemote } from "../vcs/VcsProcess.ts";
import * as ForgeGitCredentials from "./ForgeGitCredentials.ts";
import * as ForgeProfiles from "./ForgeProfiles.ts";

const ACCOUNT = AccountId.make("2b7e1c4d-5a6f-4e8b-9c0d-1e2f3a4b5c6d");

// Stands in for `gh auth git-credential`: answers from the profile it was pointed at, and from
// `GH_TOKEN` first, the way gh would if the server's token leaked through.
const FAKE_GH = `#!/bin/sh
[ "$1" = auth ] && [ "$2" = git-credential ] && [ "$3" = get ] || exit 0
cat >/dev/null
if [ -n "$GH_TOKEN" ]; then token="$GH_TOKEN"; else token="$(cat "$GH_CONFIG_DIR/token")"; fi
printf 'username=x-access-token\\npassword=%s\\n' "$token"
`;

describe("forgeGitCredentialConfig", () => {
  it("resets all inherited helpers when the configured host list is unavailable", () => {
    assert.deepStrictEqual(
      ForgeGitCredentials.forgeGitCredentialConfig([{ host: "", helper: "" }]),
      [["credential.helper", ""]],
    );
  });
  it.effect(
    "isolates the Origin credential helper and suppresses inherited helpers on lookup failure",
    () =>
      Effect.gen(function* () {
        const path = yield* Path.Path;
        const entries = (home: string | null | undefined) =>
          ForgeGitCredentials.forgeGitCredentialConfig(
            ForgeGitCredentials.originGitCredentials(path, home),
          );
        assert.deepStrictEqual(entries(undefined), []);
        assert.deepStrictEqual(entries(null), [
          ["credential.https://origin.cursor.com.helper", ""],
        ]);
        const config = entries("/profiles/work");
        assert.deepStrictEqual(config[0], entries(null)[0]);
        assert.include(config[1]?.[1] ?? "", "HOME='/profiles/work'");
        assert.include(config[1]?.[1] ?? "", "GIT_CONFIG_COUNT");
        // Git for Windows' `sh` splits PATH at colons, so a drive becomes a folder.
        const [, windows] = ForgeGitCredentials.originGitCredentials(
          path,
          "/profiles/work",
          "C:\\Users\\me\\managed\\origin\\current",
        )[0]!.helper.split(" PATH=");
        assert.isTrue(windows?.startsWith(`'/c/Users/me/managed/origin/current':"$PATH"`));
      }).pipe(Effect.provide(NodeServices.layer)),
  );
  it("resets and then sets each bound host's helper, and touches no other key", () => {
    assert.deepStrictEqual(
      ForgeGitCredentials.forgeGitCredentialConfig([
        { host: "github.com", helper: "!gh" },
        { host: "gitlab.example.com", helper: "!glab" },
      ]),
      [
        ["credential.https://github.com.helper", ""],
        ["credential.https://github.com.helper", "!gh"],
        ["credential.https://gitlab.example.com.helper", ""],
        ["credential.https://gitlab.example.com.helper", "!glab"],
      ],
    );
  });

  it("gives helpers to the git commands that reach a remote only", () => {
    assert.isTrue(reachesGitRemote(["push", "--", "origin", "main"]));
    assert.isTrue(reachesGitRemote(["-c", "core.fsmonitor=false", "-C", "/repo", "fetch"]));
    assert.isTrue(reachesGitRemote(["--git-dir", "/repo/.git", "ls-remote", "origin"]));
    assert.isFalse(reachesGitRemote(["status", "--porcelain"]));
    assert.isFalse(reachesGitRemote(["-c", "push.default=simple", "log"]));
  });
});

describe("the server's git credential helper", () => {
  it.effect("returns the bound token for the bound host and nothing for other hosts", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fs.makeTempDirectoryScoped({ prefix: "forge-git-credentials-" });
      const executable = path.join(root, "gh", "current", "gh");
      yield* fs.makeDirectory(path.dirname(executable), { recursive: true });
      yield* fs.writeFileString(executable, FAKE_GH, { mode: 0o755 });
      const profile = ForgeProfiles.forgeProfile(path, path.join(root, "state"), ACCOUNT);
      yield* ForgeProfiles.prepareForgeProfile(profile);
      yield* fs.writeFileString(path.join(profile.gh, "token"), "gho_bound");

      const helpers = yield* GitCredentialHelpers.pipe(
        Effect.provide(
          ForgeGitCredentials.layerServerGitCredentials.pipe(
            Layer.provide(
              Layer.mergeAll(
                Layer.succeed(ForgeProfiles.ForgeProfiles, {
                  bind: () => Effect.die("unused"),
                  boundHosts: () =>
                    Effect.succeed([
                      { host: "github.com", tool: "gh", accountId: ACCOUNT, profile },
                    ]),
                }),
                layerManagedToolsTest({ root }),
              ),
            ),
          ),
        ),
      );
      assert.isNotNull(helpers);
      const config = yield* helpers!(root);

      const processes = yield* ProcessRunner.ProcessRunner;
      const fill = (host: string) => {
        const env: NodeJS.ProcessEnv = {
          HOME: root,
          GIT_CONFIG_NOSYSTEM: "1",
          GIT_CONFIG_GLOBAL: "/dev/null",
          GIT_TERMINAL_PROMPT: "0",
          GH_TOKEN: "server-token",
        };
        // The user's own helper comes first, as one in their git config would.
        Object.assign(
          env,
          gitConfigEntriesEnv(
            env,
            [
              ["credential.helper", "!f() { echo username=owner; echo password=user-token; }; f"],
              ...config,
            ],
            "linux",
          ),
        );
        return processes
          .run({
            command: "git",
            args: ["credential", "fill"],
            cwd: root,
            env,
            stdin: `protocol=https\nhost=${host}\n\n`,
          })
          .pipe(
            Effect.map((output) => output.stdout),
            Effect.orElseSucceed(() => ""),
          );
      };

      const github = yield* fill("github.com");
      assert.include(github, "password=gho_bound");
      assert.notInclude(github, "user-token");
      // Another host never reaches the account's helper; the user's own still answers there.
      const other = yield* fill("gitlab.example.com");
      assert.include(other, "password=user-token");
      assert.notInclude(other, "gho_bound");
    }).pipe(
      Effect.scoped,
      Effect.provide(ProcessRunner.layer.pipe(Layer.provideMerge(NodeServices.layer))),
      Effect.provideService(HostProcess.Platform, "linux"),
    ),
  );
});
