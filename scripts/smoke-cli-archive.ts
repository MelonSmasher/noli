#!/usr/bin/env node
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Path from "effect/Path";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { Command, Flag } from "effect/cli";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import * as NetService from "@noli/shared/Net";
import * as HostProcess from "@noli/shared/HostProcess";
import { windowsSystemTar } from "./lib/windows-tar.ts";
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http";

export class CliArchiveSmokeError extends Schema.TaggedError<CliArchiveSmokeError>()(
  "CliArchiveSmokeError",
  { step: Schema.String, detail: Schema.String },
) {
  override get message(): string {
    return `CLI archive smoke test failed while ${this.step}: ${this.detail}`;
  }
}

const collect = <E>(stream: Stream.Stream<Uint8Array, E>) =>
  stream.pipe(
    Stream.decodeText(),
    Stream.runFold(
      () => "",
      (acc, chunk) => acc + chunk,
    ),
  );

const runExecutable = Effect.fn("runExecutable")(function* (
  executable: string,
  args: ReadonlyArray<string>,
  cwd: string,
  // Isolate system Node and inherited launcher context from the archive smoke check.
  env: Record<string, string> = { PATH: "", HOME: cwd, USERPROFILE: cwd, TMPDIR: cwd, TEMP: cwd },
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const child = yield* spawner.spawn(
    ChildProcess.make(executable, args, { cwd, env, extendEnv: false }),
  );
  const [stdout, stderr, exitCode] = yield* Effect.all(
    [collect(child.stdout), collect(child.stderr), child.exitCode.pipe(Effect.map(Number))],
    { concurrency: "unbounded" },
  );
  return { stdout, stderr, exitCode };
});

const smokeCliArchive = Effect.fn("smokeCliArchive")(function* (input: {
  readonly archive: string;
  readonly expectVersion: string;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const platform = yield* HostProcess.Platform;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const scratch = yield* fs.makeTempDirectory({ prefix: "noli-cli-smoke-" });
  // Windows can briefly retain executable locks; cleanup retries but must not fail a successful smoke check.
  yield* Effect.addFinalizer(() =>
    fs.remove(scratch, { recursive: true }).pipe(
      Effect.retry({ times: 10, schedule: Schedule.spaced("500 millis") }),
      Effect.catch((error) =>
        Effect.logWarning(`[cli-smoke] could not remove ${scratch}: ${error.message}`),
      ),
    ),
  );

  // Windows bsdtar reads zip; Git Bash's GNU tar does not.
  const tar = platform === "win32" ? windowsSystemTar() : "tar";
  const extract = yield* spawner
    .spawn(ChildProcess.make(tar, ["-xf", input.archive, "-C", scratch]))
    .pipe(Effect.flatMap((child) => child.exitCode));
  if (Number(extract) !== 0) {
    return yield* new CliArchiveSmokeError({
      step: "extracting the archive",
      detail: `tar exited with ${String(extract)}`,
    });
  }
  const [root] = yield* fs.readDirectory(scratch);
  if (root === undefined) {
    return yield* new CliArchiveSmokeError({
      step: "extracting the archive",
      detail: "the archive was empty",
    });
  }
  const contentDir = path.join(scratch, root);
  const executable = path.join(contentDir, platform === "win32" ? "noli.exe" : "noli");
  const meshHelper = path.join(contentDir, platform === "win32" ? "noli-mesh.exe" : "noli-mesh");
  const installer = path.join(contentDir, "install.sh");
  const bundledLibatomic = path.join(contentDir, "lib/libatomic.so.1");
  for (const required of [
    executable,
    meshHelper,
    path.join(contentDir, "LICENSE"),
    path.join(contentDir, "NOTICE"),
    path.join(contentDir, "mesh/LICENSE"),
    path.join(contentDir, "mesh/notices"),
    path.join(contentDir, "client/index.html"),
    path.join(contentDir, "client/.vite/manifest.json"),
    ...(platform === "linux" ? [bundledLibatomic, `${bundledLibatomic}.LICENSE`] : []),
    ...(platform === "win32" ? [] : [installer]),
  ]) {
    if (!(yield* fs.exists(required))) {
      return yield* new CliArchiveSmokeError({
        step: "checking the archive layout",
        detail: `missing ${path.relative(contentDir, required)}`,
      });
    }
  }
  if (platform !== "win32") {
    for (const required of [meshHelper, installer]) {
      if (((yield* fs.stat(required)).mode & 0o111) === 0) {
        return yield* new CliArchiveSmokeError({
          step: "checking the archive layout",
          detail: `${path.relative(contentDir, required)} is not executable`,
        });
      }
    }
  }

  // The runner has libatomic installed; fresh Ubuntu servers do not.
  if (platform === "linux") {
    const ldd = yield* spawner.string(ChildProcess.make("ldd", [executable]));
    // Older glibc prints the path as given, newer prints it resolved; compare both resolved.
    const loaded = /libatomic\.so\.1 => (\/.*) \(0x[0-9a-f]+\)/.exec(ldd)?.[1];
    if (
      loaded === undefined ||
      (yield* fs.realPath(loaded)) !== (yield* fs.realPath(bundledLibatomic))
    ) {
      return yield* new CliArchiveSmokeError({
        step: "checking that noli loads the bundled libatomic",
        detail: ldd,
      });
    }
  }

  const version = yield* runExecutable(executable, ["--version"], contentDir);
  if (version.exitCode !== 0 || !version.stdout.includes(input.expectVersion)) {
    return yield* new CliArchiveSmokeError({
      step: "running --version",
      detail: `exit ${String(version.exitCode)}\n${version.stdout}${version.stderr}`,
    });
  }

  const home = path.join(scratch, "home");
  yield* fs.makeDirectory(home);
  // install.sh lays out ~/.local in this temp HOME; the service step needs a user session.
  const installedExecutable = path.join(home, ".local/bin/noli");
  if (platform !== "win32") {
    const install = yield* runExecutable("/bin/sh", [installer], contentDir, {
      PATH: "/usr/bin:/bin",
      HOME: home,
      TMPDIR: scratch,
      NOLI_INSTALL_SKIP_SERVICE: "1",
    });
    if (install.exitCode !== 0) {
      return yield* new CliArchiveSmokeError({
        step: "running install.sh",
        detail: `exit ${String(install.exitCode)}\n${install.stdout}${install.stderr}`,
      });
    }
    const installedVersion = yield* runExecutable(installedExecutable, ["--version"], home);
    if (installedVersion.exitCode !== 0 || !installedVersion.stdout.includes(input.expectVersion)) {
      return yield* new CliArchiveSmokeError({
        step: "running --version through ~/.local/bin/noli",
        detail: `exit ${String(installedVersion.exitCode)}\n${installedVersion.stdout}${installedVersion.stderr}`,
      });
    }
  }
  const served = platform === "win32" ? executable : installedExecutable;

  const net = yield* NetService.NetService;
  const port = yield* net.findAvailablePort(47700);
  const server = yield* spawner.spawn(
    ChildProcess.make(served, ["serve", "--port", String(port), "--no-browser"], {
      cwd: home,
      env: {
        PATH: "",
        HOME: home,
        USERPROFILE: home,
        TMPDIR: scratch,
        TEMP: scratch,
        NOLI_HOME: home,
      },
      extendEnv: false,
    }),
  );
  let serverOutput = "";
  const output = yield* Effect.forkScoped(
    Effect.forEach(
      [server.stdout, server.stderr],
      (stream) =>
        stream.pipe(
          Stream.decodeText(),
          Stream.runForEach((chunk) =>
            Effect.sync(() => {
              serverOutput += chunk;
            }),
          ),
        ),
      { concurrency: "unbounded" },
    ),
  );
  const httpClient = yield* HttpClient.HttpClient;
  // Probes can hang during server initialization; bound each request.
  const probe = httpClient.execute(HttpClientRequest.get(`http://127.0.0.1:${String(port)}/`)).pipe(
    Effect.map((response) => response.status === 200),
    Effect.timeout(Duration.seconds(2)),
    Effect.orElseSucceed(() => false),
  );
  const pollUntil = Effect.fn("smokeCliArchive.pollUntil")(function* (
    done: Effect.Effect<boolean>,
    seconds: number,
  ) {
    return yield* Effect.gen(function* () {
      while (!(yield* done)) {
        yield* Effect.sleep(Duration.millis(250));
      }
      return true;
    }).pipe(
      Effect.timeout(Duration.seconds(seconds)),
      Effect.orElseSucceed(() => false),
    );
  });
  const ready = yield* pollUntil(probe, 30);
  // The server finds the helper beside its own executable, as it will once installed.
  const meshStarted =
    ready &&
    (yield* pollUntil(
      Effect.sync(() => serverOutput.includes("Noli Mesh helper started")),
      10,
    ));
  yield* server.kill({ killSignal: "SIGTERM" }).pipe(Effect.ignore);
  yield* server.exitCode.pipe(Effect.timeout(Duration.seconds(10)), Effect.ignore);
  yield* Fiber.join(output).pipe(Effect.timeout(Duration.seconds(5)), Effect.ignore);
  if (!ready) {
    return yield* new CliArchiveSmokeError({
      step: `serving from ${path.relative(scratch, served)}`,
      detail: `no 200 from / within 30s\n${serverOutput}`,
    });
  }
  if (!meshStarted) {
    return yield* new CliArchiveSmokeError({
      step: `starting the Mesh helper from ${path.relative(scratch, served)}`,
      detail: `no "Noli Mesh helper started" within 10s\n${serverOutput}`,
    });
  }
  yield* Effect.log(
    `[cli-smoke] ${root}: --version passed${platform === "win32" ? "" : ", install.sh installed it into a temp HOME"}, serve answered on ${String(port)} and started noli-mesh.`,
  );
});

const command = Command.make(
  "smoke-cli-archive",
  {
    archive: Flag.String("archive"),
    expectVersion: Flag.String("expect-version"),
  },
  (input) => smokeCliArchive(input).pipe(Effect.scoped),
).pipe(Command.withDescription("Extract a CLI archive and run its executable."));

if (import.meta.main) {
  Command.run(command, { version: "0.0.0" }).pipe(
    Effect.provide(
      Layer.mergeAll(
        Logger.layer([Logger.consolePretty()]),
        NodeServices.layer,
        NetService.layer,
        FetchHttpClient.layer,
      ),
    ),
    NodeRuntime.runMain,
  );
}
