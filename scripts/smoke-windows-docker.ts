#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/effect-fn-opportunity -- drives the real docker CLI as a separate process, prepares files on the host's disk, and stubs whole services.
/**
 * Checks Noli's Docker guard against a real engine with Docker's own CLI, for Windows and its
 * containers; it also runs where Docker runs on a Mac or Linux. The engine client and the
 * per-thread endpoint are the server's, and every question the guard asks is declined.
 */
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { EnvironmentId, ProjectId, ThreadId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as References from "effect/References";
import * as Schema from "effect/Schema";
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeTls from "node:tls";

import * as DockerApprovals from "../apps/server/src/docker/DockerApprovals.ts";
import { DockerCli } from "../apps/server/src/docker/DockerDialStdio.ts";
import * as DockerEngine from "../apps/server/src/docker/DockerEngine.ts";
import * as DockerInventory from "../apps/server/src/docker/DockerInventory.ts";
import * as DockerProxy from "../apps/server/src/docker/DockerProxy.ts";
import * as DockerResources from "../apps/server/src/docker/DockerResources.ts";
import { dockerStatsReading } from "../apps/server/src/docker/DockerStats.ts";
import * as DockerVolumeFiles from "../apps/server/src/docker/DockerVolumeFiles.ts";
import * as ServerEnvironment from "../apps/server/src/environment/ServerEnvironment.ts";
import * as ProjectionStore from "../apps/server/src/orchestration-v2/ProjectionStore.ts";
import * as ProjectStore from "../apps/server/src/orchestration-v2/ProjectStore.ts";
import * as SqlitePersistence from "../apps/server/src/persistence/Sqlite.ts";
import * as ServerSettings from "../apps/server/src/serverSettings.ts";

class DockerSmokeError extends Schema.TaggedError<DockerSmokeError>()("DockerSmokeError", {
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}

const COMMAND_TIMEOUT = Duration.seconds(45);
const run = NodeCrypto.randomBytes(4).toString("hex");
const projectId = ProjectId.make(`smoke-${run}`);
const threadA = ThreadId.make(`smoke-a-${run}`);
const threadB = ThreadId.make(`smoke-b-${run}`);
const environmentId = EnvironmentId.make(`smoke-${run}`);

interface Ran {
  readonly code: number | null;
  readonly out: string;
}
interface CommandOptions {
  readonly env?: NodeJS.ProcessEnv;
  /** Written to its stdin, which then ends. */
  readonly input?: string;
  readonly cwd?: string;
}

/** Runs a program to its end, and stops it when that never comes. */
const execute = (file: string, args: ReadonlyArray<string>, options: CommandOptions = {}) =>
  Effect.suspend(() => {
    let out = "";
    return Effect.callback<Ran>((resume) => {
      const child = NodeChildProcess.spawn(file, [...args], {
        stdio: "pipe",
        windowsHide: true,
        ...(options.env === undefined ? {} : { env: options.env }),
        ...(options.cwd === undefined ? {} : { cwd: options.cwd }),
      });
      const collect = (chunk: Buffer) => void (out += chunk.toString("utf8"));
      child.stdout.on("data", collect);
      child.stderr.on("data", collect);
      child.stdin.on("error", () => undefined);
      child.once("error", (error) => resume(Effect.succeed({ code: null, out: error.message })));
      child.once("close", (code) => resume(Effect.sync(() => ({ code, out: out.trim() }))));
      child.stdin.end(options.input ?? "");
      return Effect.sync(() => child.kill());
    }).pipe(
      Effect.timeoutOption(COMMAND_TIMEOUT),
      Effect.map(
        Option.getOrElse((): Ran => ({ code: null, out: `${out.trim()} (it never ended)` })),
      ),
    );
  });

const skip = (name: string, why: string) =>
  Effect.sync(() => void process.stdout.write(`skip  ${name}: ${why}\n`));

const results: Array<{ readonly name: string; readonly problem: string | null }> = [];
/** One check, which answers null when it passes, else what went wrong. */
const check = Effect.fnUntraced(function* <E, R>(
  name: string,
  body: Effect.Effect<string | null, E, R>,
) {
  const [took, problem] = yield* body.pipe(
    Effect.catchCause((cause) => Effect.succeed(Cause.pretty(cause))),
    Effect.timed,
  );
  results.push({ name, problem });
  process.stdout.write(
    problem === null
      ? `ok    ${name} (${Duration.toSeconds(took).toFixed(1)} s)\n`
      : `FAIL  ${name}\n      ${problem}\n`,
  );
});

const passes =
  (...texts: ReadonlyArray<string>) =>
  (ran: Ran) =>
    ran.code === 0 && texts.every((text) => ran.out.includes(text))
      ? null
      : `exit ${ran.code}, wanted 0 and ${texts.join(", ") || "nothing more"}: ${ran.out}`;
/** Refused by Noli itself: an error of Docker's own would hide a guard that let it through. */
const refuses = (text: string) => (ran: Ran) =>
  ran.code !== 0 && ran.out.includes("Noli:") && ran.out.includes(text)
    ? null
    : `exit ${ran.code}, wanted Noli to refuse with "${text}": ${ran.out}`;
const isKeptOut = (answer: string) =>
  answer.includes("HTTP/1.") ? `it was let in: ${answer}` : null;

/** What the endpoint answers a client that takes any server, or why it says nothing. */
const knock = (port: number, keys: NodeTls.SecureContextOptions) =>
  Effect.callback<string>((resume) => {
    const socket = NodeTls.connect({
      host: "127.0.0.1",
      port,
      rejectUnauthorized: false,
      ...keys,
    });
    let answer = "";
    socket.on("data", (chunk) => {
      answer += chunk.toString("latin1");
      if (answer.includes("\r\n\r\n")) socket.destroy();
    });
    socket.once("error", (error) => (answer += error.message));
    socket.once("close", () => resume(Effect.sync(() => answer)));
    socket.write("GET /_ping HTTP/1.1\r\nHost: docker\r\n\r\n");
    return Effect.sync(() => socket.destroy());
  }).pipe(
    Effect.timeoutOption("10 seconds"),
    Effect.map(Option.getOrElse(() => "nothing for 10 s")),
  );

/** The server's own guard; only what the rest of the server would answer is a stand-in. */
const guard = (projectRoot: string, asked: Array<string>) =>
  DockerProxy.layer.pipe(
    Layer.provide(
      Layer.succeed(
        DockerApprovals.DockerApprovals,
        DockerApprovals.DockerApprovals.of({
          ask: (input) =>
            Effect.sync(() => {
              const wants = input.detail.breaks.join("; ") || input.detail.operation;
              asked.push(wants);
              return { kind: "refused", message: `Noli: declined: ${wants}` } as const;
            }),
          askCodex: () => Effect.die("unused"),
          answer: () => Effect.die("unused"),
          closeThread: () => Effect.void,
          notice: () => Effect.void,
        }),
      ),
    ),
    Layer.provideMerge(DockerVolumeFiles.layer),
    Layer.provideMerge(DockerInventory.layer),
    Layer.provideMerge(
      DockerResources.layer.pipe(Layer.provideMerge(SqlitePersistence.layerMemory)),
    ),
    Layer.provideMerge(DockerEngine.layer),
    Layer.provide(
      Layer.mergeAll(
        Layer.succeed(ProjectionStore.ProjectionStoreV2, {
          getThreadShell: (threadId: ThreadId) =>
            Effect.succeed(
              threadId === threadA || threadId === threadB
                ? { projectId, worktreePath: null, runtimeMode: "approval-required" }
                : null,
            ),
          findThread: () => Effect.succeed(null),
          getThreadWorktreePaths: () => Effect.succeed([]),
        } as unknown as ProjectionStore.ProjectionStoreV2["Service"]),
        Layer.succeed(ProjectStore.ProjectStoreV2, {
          get: () => Effect.succeedSome({ workspaceRoot: projectRoot }),
        } as unknown as ProjectStore.ProjectStoreV2["Service"]),
        Layer.succeed(
          ServerEnvironment.ServerEnvironment,
          ServerEnvironment.ServerEnvironment.of({
            getEnvironmentId: Effect.succeed(environmentId),
            getDescriptor: Effect.die("unused"),
          }),
        ),
      ),
    ),
    Layer.provideMerge(ServerSettings.ServerSettingsService.layerTest()),
  );

/** The smallest Windows image whose build the host can run as a process; Alpine elsewhere. */
const wantedImages = (windowsContainers: boolean) => {
  if (!windowsContainers) return ["alpine:3", "alpine:latest"];
  const build = Number(NodeOS.release().split(".")[2]);
  const channel = build >= 26_100 ? "ltsc2025" : build >= 20_348 ? "ltsc2022" : "ltsc2019";
  return [
    `mcr.microsoft.com/windows/nanoserver:${channel}`,
    `mcr.microsoft.com/windows/servercore:${channel}`,
  ];
};

const smoke = Effect.fn("smokeWindowsDocker")(function* () {
  const windowsHost = yield* HostProcess.isWindows;
  const environment = yield* HostProcess.Environment;
  // Windows keeps a folder's access list on what containers mount, so not the user's own Temp.
  const base = windowsHost ? `${environment.SystemDrive ?? "C:"}\\` : NodeOS.tmpdir();
  const scratch = NodePath.join(base, `noli-docker-smoke-${run}`);
  const project = NodePath.join(scratch, "project");
  const outside = NodePath.join(scratch, "outside");
  const wayOut = NodePath.join(project, "way-out");
  yield* Effect.acquireRelease(
    Effect.promise(async () => {
      await NodeFSP.mkdir(project, { recursive: true });
      await NodeFSP.mkdir(outside);
      await NodeFSP.writeFile(NodePath.join(project, "hello.txt"), "from the project\n");
      await NodeFSP.symlink(outside, wayOut, "junction");
    }),
    () => Effect.promise(() => NodeFSP.rm(scratch, { recursive: true, force: true })),
  );

  const findCli = yield* DockerCli;
  const cli = windowsHost ? yield* Effect.promise(() => findCli(environment)) : "docker";
  if (cli === null) return yield* new DockerSmokeError({ detail: "docker.exe was not found." });

  const asked: Array<string> = [];
  const services = yield* Layer.build(guard(project, asked));
  const engine = Context.get(services, DockerEngine.DockerEngine);
  const { selected, candidates } = yield* engine.discover("");
  if (selected === null) return yield* new DockerSmokeError({ detail: "No Docker engine found." });
  const docker = yield* engine.connect(selected);
  const { windowsContainers } = docker;
  process.stdout.write(
    `Docker ${docker.info.serverVersion}, ${docker.info.operatingSystem}, ${windowsContainers ? "Windows" : "Linux"} containers\n` +
      `at ${selected.socketPath}, one of ${candidates.length} found; CLI ${cli}\n\n`,
  );

  const proxy = Context.get(services, DockerProxy.DockerProxy);
  const hold = (threadId: ThreadId) =>
    proxy.hold(threadId, "smoke").pipe(
      Effect.map((binding) => binding?.environment),
      Effect.filterOrFail(
        (given) => given !== undefined,
        () => new DockerSmokeError({ detail: "A thread got no Docker endpoint." }),
      ),
    );
  const givenA = yield* hold(threadA);
  const givenB = yield* hold(threadB);
  const inherited = Object.fromEntries(
    Object.entries(environment).filter(([name]) => !name.toUpperCase().startsWith("DOCKER_")),
  );
  const as =
    (given: Readonly<Record<string, string>>) =>
    (args: ReadonlyArray<string>, options: Omit<CommandOptions, "env"> = {}) =>
      execute(cli, args, { env: { ...inherited, ...given }, ...options });
  const asA = as(givenA);
  const asB = as(givenB);

  const container = `noli-smoke-${run}`;
  const volume = `noli-smoke-data-${run}`;
  const built = `noli-smoke-built-${run}`;
  // With the engine's own client, whatever the guard thinks of it.
  yield* Effect.addFinalizer(() =>
    Effect.gen(function* () {
      const label = encodeURIComponent(`{"label":["codes.noli.environment=${environmentId}"]}`);
      const list = (path: string) =>
        docker.get("smoke cleanup", path).pipe(
          Effect.map(
            (found) => (Array.isArray(found) ? found : []) as ReadonlyArray<{ Id: string }>,
          ),
          Effect.orElseSucceed((): ReadonlyArray<{ Id: string }> => []),
        );
      const remove = (path: string) =>
        docker.send("smoke cleanup", "DELETE", path).pipe(Effect.ignore);
      const containers = yield* list(`/containers/json?all=1&filters=${label}`);
      for (const id of [...containers.map(({ Id }) => Id), container])
        yield* remove(`/containers/${id}?force=1&v=1`);
      const networks = yield* list(`/networks?filters=${label}`);
      for (const { Id } of networks) yield* remove(`/networks/${Id}`);
      yield* remove(`/volumes/${volume}`);
      yield* remove(`/images/${built}`);
      if (givenA.DOCKER_CERT_PATH === undefined) return;
      const keys = NodePath.dirname(NodePath.dirname(givenA.DOCKER_CERT_PATH));
      yield* Effect.promise(() => NodeFSP.rm(keys, { recursive: true, force: true }));
    }),
  );

  const shell = (line: string) => (windowsContainers ? ["cmd", "/c", line] : ["sh", "-c", line]);
  const user = windowsContainers ? ["--user", "ContainerAdministrator"] : [];
  const inside = (name: string) => (windowsContainers ? `C:\\${name}` : `/${name}`);
  const show = (path: string) => shell(`${windowsContainers ? "type" : "cat"} ${path}`);

  const images = wantedImages(windowsContainers);
  let image = images[0]!;
  yield* check(
    "an image is there, or the guard pulls it",
    Effect.gen(function* () {
      for (const candidate of images) {
        const { code } = yield* asA(["image", "inspect", "--format", "{{.Id}}", candidate]);
        if (code !== 0) continue;
        image = candidate;
        return null;
      }
      return passes()(yield* asA(["pull", "--quiet", image]));
    }),
  );
  const runs = (args: ReadonlyArray<string>, command: ReadonlyArray<string>) =>
    asA(["run", "--rm", ...args, image, ...command]);

  yield* check(
    "docker version",
    Effect.map(
      asA(["version", "--format", "{{.Server.Os}}"]),
      passes(windowsContainers ? "windows" : "linux"),
    ),
  );
  yield* check("docker ps", Effect.map(asA(["ps", "--all"]), passes("CONTAINER ID")));
  // This shell stops only once its input ends, so an end that is lost leaves it running.
  const typing = windowsContainers ? ["cmd", "/q"] : ["sh"];
  const input = `echo noli-heard-this${windowsContainers ? "\r\n" : "\n"}`;
  yield* Effect.all(
    [
      check("docker run", Effect.map(runs([], shell("echo noli-ran")), passes("noli-ran"))),
      check(
        "docker run gives the command's exit code",
        Effect.map(runs([], shell("exit 7")), ({ code, out }) =>
          code === 7 ? null : `exit ${code}: ${out}`,
        ),
      ),
      check(
        "docker run -i, whose input ends",
        Effect.map(
          asA(["run", "--rm", "-i", image, ...typing], { input }),
          passes("noli-heard-this"),
        ),
      ),
    ],
    { concurrency: "unbounded", discard: true },
  );

  yield* check(
    "docker run -d",
    Effect.map(
      asA([
        "run",
        "--detach",
        "--name",
        container,
        image,
        // The smallest Windows image has no `sleep`, and a Windows engine logs nothing from a tty.
        ...(windowsContainers
          ? ["cmd", "/c", "echo noli-started & ping -n 600 127.0.0.1 >nul"]
          : shell("echo noli-started; sleep 600")),
      ]),
      passes(),
    ),
  );
  yield* check(
    "docker logs",
    Effect.gen(function* () {
      for (let attempt = 0; attempt < 20; attempt += 1) {
        const ran = yield* asA(["logs", container]);
        if (ran.code !== 0 || ran.out.includes("noli-started")) return passes("noli-started")(ran);
        yield* Effect.sleep("250 millis");
      }
      return "the log stayed empty";
    }),
  );
  yield* check(
    "docker exec",
    Effect.map(asA(["exec", container, ...shell("echo noli-inside")]), passes("noli-inside")),
  );
  yield* check(
    "docker exec -i, whose input ends",
    Effect.map(asA(["exec", "-i", container, ...typing], { input }), passes("noli-heard-this")),
  );
  yield* check(
    "docker stats, and Noli's own reading of them",
    Effect.gen(function* () {
      const ran = yield* asA(["stats", "--no-stream", "--format", "{{.Name}}", container]);
      if (ran.code !== 0 || !ran.out.includes(container)) return passes(container)(ran);
      const reading = dockerStatsReading(
        yield* docker.get("stats", `/containers/${container}/stats?stream=false`),
      );
      return reading !== null && reading.memoryBytes > 0 && reading.cpus > 0
        ? null
        : `Noli read cpus ${reading?.cpus}, memory ${reading?.memoryBytes}`;
    }),
  );
  // Run by an agent in Noli, the engine is that thread's own guard, which drops the label this
  // one knows its volumes by.
  const guarded = environment.NOLI_THREAD_ID !== undefined;
  yield* guarded
    ? skip("a named volume", "this engine is itself a Noli thread's endpoint")
    : check(
        "a named volume keeps what one container wrote for the next",
        Effect.gen(function* () {
          const note = `${inside("data")}${windowsContainers ? "\\" : "/"}note.txt`;
          const mount = [...user, "-v", `${volume}:${inside("data")}`];
          const wrote = yield* runs(mount, shell(`echo noli-kept> ${note}`));
          return passes()(wrote) ?? passes("noli-kept")(yield* runs(mount, show(note)));
        }),
      );

  const app = inside("app");
  const hello = show(`${app}${windowsContainers ? "\\" : "/"}hello.txt`);
  const mounting = (source: string) => runs([...user, "-v", `${source}:${app}`], hello);
  yield* check(
    "the project's folder is mounted unasked",
    Effect.gen(function* () {
      const before = asked.length;
      const ran = yield* mounting(project);
      return asked.length > before
        ? `it asked to ${asked.at(-1)}`
        : passes("from the project")(ran);
    }),
  );
  const isOutside = refuses("from outside the project");
  yield* check("a folder outside the project is refused", Effect.map(mounting(outside), isOutside));
  yield* check(
    "a link in the project that leads outside is refused",
    Effect.map(mounting(wayOut), isOutside),
  );
  if (windowsHost) {
    const handsOver = refuses("can hand over the Docker engine");
    const spelled = `/${project[0]!.toLowerCase()}${project.slice(2).replaceAll("\\", "/")}`;
    yield* check(
      `the project's folder as Git Bash spells it, ${spelled}, is mounted`,
      Effect.map(mounting(spelled), passes("from the project")),
    );
    yield* check(
      "a short name for a folder outside is refused",
      Effect.map(mounting("C:\\PROGRA~1"), isOutside),
    );
    const pipe = "\\\\.\\pipe\\docker_engine";
    for (const spelling of [pipe, "//./pipe/docker_engine"]) {
      yield* check(
        `the engine's pipe as ${spelling} is refused`,
        Effect.map(runs(["-v", `${spelling}:${pipe}`], shell("echo no")), handsOver),
      );
    }
    yield* check(
      "the engine's pipe as an npipe mount is refused",
      Effect.map(
        runs(["--mount", `type=npipe,source=${pipe},target=${pipe}`], shell("echo no")),
        handsOver,
      ),
    );
    yield* check(
      "the engine's pipe by a network path is refused",
      Effect.map(
        runs(["-v", `\\\\localhost\\pipe\\docker_engine:${app}`], shell("echo no")),
        refuses("network or device path"),
      ),
    );
  }
  yield* check(
    "Docker's socket in its own virtual machine is refused",
    Effect.map(
      runs(["-v", "/var/run/docker.sock:/var/run/docker.sock"], shell("echo no")),
      refuses("the Docker engine's socket"),
    ),
  );
  yield* windowsContainers
    ? check(
        "a published port, which Windows containers open to every address, is refused",
        Effect.map(runs(["-p", "80"], shell("echo no")), refuses("every address")),
      )
    : check(
        "a published port is bound to this machine",
        Effect.map(runs(["-p", "80"], shell("echo noli-ran")), passes("noli-ran")),
      );

  const isAnothers = refuses(`belongs to thread ${threadA}`);
  yield* check(
    "another thread can't run a command in the container",
    Effect.map(asB(["exec", container, ...shell("echo no")]), isAnothers),
  );
  yield* check(
    "another thread can't remove the container",
    Effect.map(asB(["rm", "--force", container]), isAnothers),
  );
  if (windowsHost) {
    const port = Number(new URL(givenA.DOCKER_HOST!).port);
    const keysOf = (given: Readonly<Record<string, string>>) =>
      Effect.promise(async () => ({
        cert: await NodeFSP.readFile(NodePath.join(given.DOCKER_CERT_PATH!, "cert.pem")),
        key: await NodeFSP.readFile(NodePath.join(given.DOCKER_CERT_PATH!, "key.pem")),
      }));
    yield* check(
      "the thread's key opens its endpoint",
      Effect.map(
        Effect.flatMap(keysOf(givenA), (keys) => knock(port, keys)),
        (answer) => (answer.includes(" 200 OK") ? null : `it answered ${answer}`),
      ),
    );
    yield* check(
      "another thread's key doesn't",
      Effect.map(
        Effect.flatMap(keysOf(givenB), (keys) => knock(port, keys)),
        isKeptOut,
      ),
    );
    yield* check("no key at all doesn't", Effect.map(knock(port, {}), isKeptOut));
    yield* check(
      "no other account can read the thread's key",
      Effect.map(
        execute("icacls.exe", [NodePath.join(givenA.DOCKER_CERT_PATH!, "key.pem")]),
        ({ code, out }) => {
          // The system and administrators keep theirs: they can open any file on the machine.
          const allowed = out
            .split(/\r?\n/)
            .filter((line) => /:\(.*\)\s*$/.test(line))
            .filter((line) => !/(?:NT AUTHORITY\\SYSTEM|BUILTIN\\Administrators):/.test(line));
          return code === 0 && allowed.length === 1 ? null : out;
        },
      ),
    );
  }

  if ((yield* asA(["compose", "version"])).code === 0) {
    yield* check(
      "docker compose up, then down",
      Effect.gen(function* () {
        const cwd = NodePath.join(project, `compose-${run}`);
        const command = shell("echo noli-composed")
          .map((word) => `"${word}"`)
          .join(", ");
        yield* Effect.promise(async () => {
          await NodeFSP.mkdir(cwd);
          await NodeFSP.writeFile(
            NodePath.join(cwd, "compose.yaml"),
            `services:\n  job:\n    image: ${image}\n    command: [${command}]\n    volumes: ['./:${app}']\n`,
          );
        });
        const up = yield* asA(["compose", "up"], { cwd });
        const down = yield* asA(["compose", "down"], { cwd });
        return passes("noli-composed")(up) ?? passes()(down);
      }),
    );
  } else yield* skip("docker compose", "not installed");
  yield* check(
    "docker build",
    Effect.gen(function* () {
      const cwd = NodePath.join(project, `build-${run}`);
      yield* Effect.promise(async () => {
        await NodeFSP.mkdir(cwd);
        await NodeFSP.writeFile(
          NodePath.join(cwd, "Dockerfile"),
          `FROM ${image}\nLABEL codes.example.smoke=${run}\n`,
        );
      });
      const ran = yield* asA(["build", "--tag", built, "."], { cwd });
      if (ran.code !== 0) return passes()(ran);
      const labels = ["image", "inspect", "--format", "{{json .Config.Labels}}", built];
      return passes(run)(yield* asA(labels));
    }),
  );

  yield* check(
    "the thread removes its own container",
    Effect.map(asA(["rm", "--force", container]), passes(container)),
  );
  if (guarded) return;
  yield* check(
    "Noli lists the volume as the thread's",
    Effect.map(Context.get(services, DockerInventory.DockerInventory).view, ({ entries }) => {
      const owner = entries.get(DockerInventory.dockerEntryKey("volume", volume))?.owner;
      return owner?.kind === "thread" && owner.threadId === threadA
        ? null
        : `its owner is ${owner?.kind ?? "nobody: it isn't listed"}`;
    }),
  );
});

const main = Effect.gen(function* () {
  const [took] = yield* Effect.timed(Effect.scoped(smoke()));
  const failed = results.filter(({ problem }) => problem !== null);
  process.stdout.write(
    `\n${results.length - failed.length} of ${results.length} passed in ${Duration.toSeconds(took).toFixed(0)} s\n`,
  );
  if (failed.length > 0) {
    return yield* new DockerSmokeError({
      detail: `Failed: ${failed.map(({ name }) => name).join("; ")}`,
    });
  }
});

if (import.meta.main) {
  main.pipe(
    Effect.provideService(References.MinimumLogLevel, "Warn"),
    Effect.provide(NodeServices.layer),
    NodeRuntime.runMain,
  );
}
