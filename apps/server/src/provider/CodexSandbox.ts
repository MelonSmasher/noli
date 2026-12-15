import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { resolveRootCliCommand } from "../cli/invocation.ts";
import { usernsRestricted } from "../preview/PreviewBrowserHost.ts";

export const SETUP_SUBCOMMAND = "sandbox setup";
export const SYSTEM_BWRAP = "/usr/bin/bwrap";
export const APPARMOR_DIRECTORY = "/etc/apparmor.d";
export const APPARMOR_PROFILE_PATH = `${APPARMOR_DIRECTORY}/noli-bwrap`;

/**
 * The design of AppArmor's `bwrap-userns-restrict`: bwrap may create user namespaces with
 * capabilities to set them up, and everything it starts is stacked under a profile that denies
 * every capability, so bwrap cannot be used to step around the host's restriction.
 */
export const APPARMOR_PROFILE = `# Written by \`noli sandbox setup\`: lets bubblewrap build the sandbox Codex runs commands in,
# on hosts that restrict unprivileged user namespaces. Undo with \`noli sandbox setup --remove\`.
abi <abi/4.0>,
include <tunables/global>

profile noli_bwrap ${SYSTEM_BWRAP} flags=(attach_disconnected,mediate_deleted) {
  allow capability,
  allow file rwlkm /{**,},
  allow network,
  allow unix,
  allow ptrace,
  allow signal,
  allow mqueue,
  allow io_uring,
  allow userns,
  allow mount,
  allow umount,
  allow pivot_root,
  allow dbus,
  # bwrap sets no-new-privs, so its children are stacked rather than moved.
  allow pix /** -> &noli_bwrap//&noli_unpriv_bwrap,
}

profile noli_unpriv_bwrap flags=(attach_disconnected,mediate_deleted) {
  allow file rwlkm /{**,},
  allow network,
  allow unix,
  allow ptrace,
  allow signal,
  allow mqueue,
  allow io_uring,
  allow userns,
  allow mount,
  allow umount,
  allow pivot_root,
  allow dbus,
  allow pix /** -> &noli_unpriv_bwrap,
  audit deny capability,
}
`;

// A top-level profile header for the path in its literal, variable or alternation spelling. An
// indented exec rule such as `/usr/bin/bwrap rPx,` inside another profile attaches nothing.
const ATTACHES_TO_SYSTEM_BWRAP =
  /^(?:profile\s+\S+\s+)?(?:\/usr\/bin|@\{bin\}|\/\{,usr\/\}bin)\/bwrap(?:\s+[\w-]+=\([^)]*\))*\s*\{/m;

// The names AppArmor itself skips: dotfiles, editor backups and package-manager leftovers.
const IGNORED_PROFILE_NAME =
  /^\.|^README$|~$|\.(?:dpkg-\w+|rpmnew|rpmsave|pacnew|pacsave|orig|rej)$/;

/** Two profiles attached to one path make AppArmor refuse to run it, so only one may exist. */
export const profileAttachesToSystemBwrap = (content: string) =>
  ATTACHES_TO_SYSTEM_BWRAP.test(content);

/**
 * Top-level profile files other than Noli's that attach to `/usr/bin/bwrap`. The loaded list
 * names profiles but not the paths they attach to, so the files are read.
 */
export const otherSystemBwrapProfiles = Effect.gen(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const names = yield* fs.readDirectory(APPARMOR_DIRECTORY).pipe(Effect.orElseSucceed(() => []));
  const found: Array<string> = [];
  for (const name of names) {
    const file = path.join(APPARMOR_DIRECTORY, name);
    if (file === APPARMOR_PROFILE_PATH || IGNORED_PROFILE_NAME.test(name)) continue;
    // A profile linked from disable/ is not loaded.
    const disabled = path.join(APPARMOR_DIRECTORY, "disable", name);
    if (yield* fs.exists(disabled).pipe(Effect.orElseSucceed(() => false))) continue;
    const content = yield* fs.readFileString(file).pipe(Effect.orElseSucceed(() => ""));
    if (profileAttachesToSystemBwrap(content)) found.push(file);
  }
  return found;
}).pipe(Effect.withSpan("CodexSandbox.otherSystemBwrapProfiles"));

/** Codex's built-in read-only profile, so a configured full-access default cannot skip bwrap. */
export const PROBE_ARGS = ["sandbox", "-P", ":read-only", "--", "true"];

export class CodexSandboxBlockedError extends Schema.TaggedError<CodexSandboxBlockedError>()(
  "CodexSandboxBlockedError",
  {
    reason: Schema.Literals(["restricted", "shadowed"]),
    setupCommand: Schema.String,
    bwrapPath: Schema.optional(Schema.String),
  },
) {
  override get message(): string {
    switch (this.reason) {
      case "restricted":
        return `This host blocks the sandbox Codex runs commands in (AppArmor restricts user namespaces on Ubuntu 23.10+), so this agent cannot run any command. Run \`${this.setupCommand}\` on the host once, then try again.`;
      case "shadowed":
        return `Codex runs its sandbox with ${this.bwrapPath ?? "a bwrap"} found on PATH before ${SYSTEM_BWRAP}, and this host blocks it. \`${this.setupCommand}\` only allows ${SYSTEM_BWRAP}; remove the other bwrap from the Noli server's PATH, then try again.`;
    }
  }
}

// bwrap's own words when AppArmor keeps it from setting up a user namespace, in both the system
// and Codex's bundled builds. Other bwrap errors (a command it cannot exec, a kernel without user
// namespaces, a nesting limit) are nothing setup can fix.
const NAMESPACE_DENIED =
  /bwrap: (?:loopback: Failed RTM_NEWADDR|setting up uid map|No permissions to create (?:a )?new namespace|Can't mount proc)/;

const resolveOnPath = Effect.fn("CodexSandbox.resolveOnPath")(function* (
  name: string,
  environment: Readonly<Record<string, string | undefined>>,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  // Probed only on Linux hosts.
  for (const directory of (environment.PATH ?? "").split(":")) {
    if (directory === "") continue;
    const candidate = path.join(directory, name);
    if (yield* fs.exists(candidate).pipe(Effect.orElseSucceed(() => false))) {
      return yield* fs.realPath(candidate).pipe(Effect.orElseSucceed(() => candidate));
    }
  }
  return undefined;
});

const runProbe = Effect.fn("CodexSandbox.runProbe")(function* (input: {
  readonly binaryPath: string;
  readonly environment: Readonly<Record<string, string | undefined>>;
}) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const outcome = yield* Effect.scoped(
    Effect.gen(function* () {
      const handle = yield* spawner.spawn(
        ChildProcess.make(input.binaryPath, PROBE_ARGS, {
          env: input.environment,
          stdin: "ignore",
        }),
      );
      const [output, exitCode] = yield* Effect.all(
        [handle.all.pipe(Stream.decodeText(), Stream.mkString), handle.exitCode],
        { concurrency: "unbounded" },
      );
      return { output, exitCode: Number(exitCode) };
    }),
  ).pipe(
    Effect.timeout("15 seconds"),
    Effect.orElseSucceed(() => undefined),
  );
  if (outcome !== undefined && outcome.exitCode === 0) return undefined;
  // Only bwrap's denied namespace is sure. A slow cold start, a spawn error or another failure,
  // such as a Codex that names its flags differently, lets the turn run, unremembered.
  if (outcome === undefined || !NAMESPACE_DENIED.test(outcome.output)) return INCONCLUSIVE;
  const setupCommand = yield* resolveRootCliCommand(SETUP_SUBCOMMAND);
  // With no bwrap on PATH Codex uses its bundled copy; setup installs the system one.
  const bwrapPath = yield* resolveOnPath("bwrap", input.environment);
  return bwrapPath === undefined || bwrapPath === SYSTEM_BWRAP
    ? new CodexSandboxBlockedError({ reason: "restricted", setupCommand })
    : new CodexSandboxBlockedError({ reason: "shadowed", setupCommand, bwrapPath });
});

const INCONCLUSIVE = "inconclusive";
type ProbeResult = CodexSandboxBlockedError | typeof INCONCLUSIVE | undefined;
type ProbeServices = ChildProcessSpawner.ChildProcessSpawner | FileSystem.FileSystem | Path.Path;

/**
 * Asks Codex itself, so its own bwrap choice is tested. A pass is kept per binary, PATH and Codex
 * home, which pick the bwrap; a failure is not, so a setup run elsewhere counts on the next turn.
 * Concurrent asks share one run, which outlives an interrupted asker.
 */
export const makeSandboxProbe = Effect.gen(function* () {
  const services = yield* Effect.context<ProbeServices>();
  const passed = new Set<string>();
  const inFlight = new Map<string, Deferred.Deferred<ProbeResult>>();
  return Effect.fn("CodexSandbox.probe")(function* (input: {
    readonly binaryPath: string;
    readonly environment: Readonly<Record<string, string | undefined>>;
  }) {
    const key = [input.binaryPath, input.environment.PATH, input.environment.CODEX_HOME].join("\0");
    if (passed.has(key)) return undefined;
    if (!(yield* usernsRestricted.pipe(Effect.provide(services)))) return undefined;
    const pending = inFlight.get(key);
    if (pending !== undefined) return orPass(yield* Deferred.await(pending));
    const done = yield* Deferred.make<ProbeResult>();
    inFlight.set(key, done);
    yield* runProbe(input).pipe(
      Effect.provide(services),
      Effect.exit,
      Effect.flatMap((exit) =>
        Effect.sync(() => {
          inFlight.delete(key);
          if (Exit.isSuccess(exit) && exit.value === undefined) passed.add(key);
        }).pipe(Effect.andThen(Deferred.done(done, exit))),
      ),
      Effect.forkDetach,
    );
    return orPass(yield* Deferred.await(done));
  });
});

const orPass = (result: ProbeResult) => (result === INCONCLUSIVE ? undefined : result);

export type SandboxProbe = Effect.Success<typeof makeSandboxProbe>;
