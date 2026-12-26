// oxlint-disable effecttsgo/node-builtin-import -- the Windows tools run through a reference, so that callers need no process spawner.
import * as NodeChildProcess from "node:child_process";

import * as HostProcess from "@noli/shared/HostProcess";
import { windowsSystem32Path } from "@noli/shared/windowsSystem";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Schema from "effect/Schema";

const TOOL_TIMEOUT_MS = 15_000;

class WindowsToolError extends Schema.TaggedError<WindowsToolError>()("WindowsToolError", {
  tool: Schema.Literals(["whoami.exe", "icacls.exe"]),
  cause: Schema.optional(Schema.Defect()),
}) {
  override get message(): string {
    return `${this.tool} did not finish.`;
  }
}

type RunWindowsTool = (
  tool: WindowsToolError["tool"],
  args: ReadonlyArray<string>,
) => Effect.Effect<string, WindowsToolError>;

/** Runs a System32 tool and answers what it printed. */
export const WindowsTool = Context.Reference<RunWindowsTool>(
  "noli/ownerOnlyDirectory/WindowsTool",
  {
    defaultValue: () => (tool, args) =>
      Effect.flatMap(HostProcess.Environment, (env) =>
        Effect.callback<string, WindowsToolError>((resume) => {
          const child = NodeChildProcess.execFile(
            windowsSystem32Path(env, tool),
            [...args],
            { windowsHide: true, timeout: TOOL_TIMEOUT_MS },
            (cause, stdout) =>
              resume(
                cause === null
                  ? Effect.succeed(stdout)
                  : Effect.fail(new WindowsToolError({ tool, cause })),
              ),
          );
          return Effect.sync(() => child.kill());
        }),
      ),
  },
);

// A process's user never changes.
const userSids = new WeakMap<RunWindowsTool, string>();

const currentUserSid = Effect.fnUntraced(function* (run: RunWindowsTool) {
  const known = userSids.get(run);
  if (known !== undefined) return known;
  // `"machine\user","S-1-5-21-…"`; the name may hold any character, a SID only these.
  const sid = /"(S-1-[0-9-]+)"\s*$/.exec(yield* run("whoami.exe", ["/user", "/fo", "csv", "/nh"]));
  if (sid === null) return yield* new WindowsToolError({ tool: "whoami.exe" });
  userSids.set(run, sid[1]!);
  return sid[1]!;
});

/** The SID of the user this process runs as, on Windows. */
export const windowsUserSid = Effect.flatMap(WindowsTool, currentUserSid);

/**
 * The Windows half of `makeOwnerOnly`, raising its failure: for a directory whose privacy is all
 * that guards what goes in.
 */
export const claimWindowsDirectory = Effect.fn("ownerOnlyDirectory.claimWindowsDirectory")(
  function* (directory: string) {
    const run = yield* WindowsTool;
    const sid = yield* currentUserSid(run);
    yield* run("icacls.exe", [directory, "/inheritance:r", "/grant:r", `*${sid}:(OI)(CI)F`]);
    // A directory made by an elevated process belongs to Administrators until this.
    yield* run("icacls.exe", [directory, "/setowner", `*${sid}`]);
  },
);

/**
 * Closes an existing directory to every other account. Windows ignores mode bits, so there it
 * becomes this user's own, with a protected ACL for them that everything inside inherits: what Mesh
 * Core requires. Only the system and administrators, who can open any file, may stay on it. A failure
 * is logged, not raised: the default home is already private, and a volume may have no ACLs.
 */
export const makeOwnerOnly = Effect.fn("ownerOnlyDirectory.makeOwnerOnly")(function* (
  directory: string,
) {
  if (!(yield* HostProcess.isWindows)) {
    const fileSystem = yield* FileSystem.FileSystem;
    return yield* fileSystem.chmod(directory, 0o700);
  }
  yield* claimWindowsDirectory(directory).pipe(
    Effect.catch((cause) =>
      Effect.logWarning("Could not make a directory private to this user", { directory, cause }),
    ),
  );
});
