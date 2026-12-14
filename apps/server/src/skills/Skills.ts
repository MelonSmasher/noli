/**
 * Skills on this machine: the bundled ones, the custom ones in `<stateDir>/skills/custom`, and
 * the ones the harnesses find on their own. Installs and removals are acknowledged once recorded
 * in `<stateDir>/skills/operations.json`; one executor then runs them in order. A restart turns
 * an unfinished operation into a failure and never replays it.
 */
import {
  type ServerProvider,
  type SkillDetail,
  SkillEntry,
  type SkillFile,
  type SkillFileEntry,
  type SkillInstallSource,
  SkillOperation,
  SkillsError,
  type SkillsState,
  type SkillsDetailInput,
  type SkillsFileInput,
  type SkillsInstallInput,
  type SkillsRemoveInput,
} from "@noli/contracts";
import { isSkillDisabled } from "@noli/shared/agentTools";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";

import { deletePendingAttachment } from "../assets/AttachmentUpload.ts";
import { resolveAttachmentPathById } from "../attachmentStore.ts";
import * as ServerConfig from "../config.ts";
import { listAgentTools } from "../mcp/resolveAgentTools.ts";
import { BUNDLED_SKILLS } from "../provider/bundledSkillTexts.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as Settings from "../serverSettings.ts";
import { type FetchedSkill, fetchSkillLink, type SkillFetchError } from "./SkillFetch.ts";
import {
  prepareSkill,
  SkillPrepareError,
  SKILL_DOCUMENT,
  SKILL_SOURCE_MAX_BYTES,
  skillFrontmatter,
} from "./SkillPrepare.ts";
import {
  customSkillsDirectory,
  readCustomSkillNames,
  renderSkills,
  skillsStateDirectory,
} from "./SkillRender.ts";

const MAX_ACTIVE = 8;
const MAX_RETAINED = 128;
const RETENTION_MS = 7 * 24 * 60 * 60 * 1000;
const MESSAGE_LIMIT = 512;
const DESCRIPTION_LIMIT = 1024;
const LISTED_NAME_LIMIT = 256;
const TEXT_LIMIT_BYTES = 1024 * 1024;
const FILE_LIST_LIMIT = 1000;
/** The drivers whose homes hold skills; their instances rescan after a change. */
const SKILL_DRIVERS: Record<string, true> = { claudeAgent: true, codex: true, antigravity: true };

const sameSkills = Schema.toEquivalence(Schema.Array(SkillEntry));

export const RESTART_MESSAGE = "Noli restarted before this finished. Try again.";

export interface SkillsOptions {
  /** Downloads a link into `destination`; tests serve their own. */
  readonly fetchLink: (
    url: string,
    destination: string,
  ) => Effect.Effect<FetchedSkill, SkillFetchError>;
}

export class Skills extends Context.Service<
  Skills,
  {
    /** The current skills and operations, then every change. */
    readonly state: Stream.Stream<SkillsState>;
    readonly detail: (input: SkillsDetailInput) => Effect.Effect<SkillDetail, SkillsError>;
    readonly file: (input: SkillsFileInput) => Effect.Effect<SkillFile, SkillsError>;
    /** Answers once the install is recorded; the work runs after. */
    readonly install: (input: SkillsInstallInput) => Effect.Effect<SkillOperation, SkillsError>;
    /** Answers once the removal is recorded; the work runs after. */
    readonly remove: (input: SkillsRemoveInput) => Effect.Effect<SkillOperation, SkillsError>;
  }
>()("noli/skills/Skills") {}

const Journal = Schema.fromJsonString(
  Schema.Struct({ version: Schema.Literal(1), operations: Schema.Array(SkillOperation) }),
);
const decodeJournal = Schema.decodeUnknownOption(Journal);
const encodeJournal = Schema.encodeSync(Journal);

type Intent =
  | { readonly kind: "install"; readonly source: SkillInstallSource }
  | { readonly kind: "remove"; readonly name: string };

const intentKey = (intent: Intent) =>
  intent.kind === "remove"
    ? `remove:${intent.name.toLowerCase()}`
    : intent.source._tag === "upload"
      ? `install:upload:${intent.source.attachmentId}`
      : `install:link:${intent.source.url}`;

const truncate = (text: string, limit: number) =>
  text.length > limit ? `${text.slice(0, limit - 1)}…` : text;

const isActive = (operation: SkillOperation) =>
  operation.state === "pending" || operation.state === "running";

/** Unfinished ones stay; finished ones go after seven days or past the newest 128. */
function retained(operations: ReadonlyArray<SkillOperation>, now: number) {
  let kept = 0;
  return operations.filter((operation) => {
    if (isActive(operation)) return true;
    if ((operation.finishedAt ?? operation.startedAt) < now - RETENTION_MS) return false;
    kept += 1;
    return kept <= MAX_RETAINED - operations.filter(isActive).length;
  });
}

const failureMessage = (cause: unknown) =>
  truncate(
    cause instanceof Error && cause.message !== "" ? cause.message : "The skill change failed.",
    MESSAGE_LIMIT,
  );

const BUNDLED = BUNDLED_SKILLS.map((skill) => ({
  ...skill,
  description: skillFrontmatter(skill.contents).description,
}));
const bundledNamed = (name: string) =>
  BUNDLED.find((skill) => skill.name.toLowerCase() === name.toLowerCase());

/** Text when the bytes are UTF-8 without NUL; null for anything else. */
const asText = (bytes: Uint8Array) => {
  if (bytes.includes(0)) return null;
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
};

/** `/`-separated segments of a relative path, or null when it could leave its folder. */
const relativeSegments = (raw: string) => {
  if (raw === "" || raw.startsWith("/") || raw.includes("\\") || raw.includes("\0")) return null;
  const segments = raw.split("/");
  return segments.every((segment) => segment !== "" && segment !== "." && segment !== "..")
    ? segments
    : null;
};

interface CustomSkill {
  readonly name: string;
  readonly description?: string;
}

interface Located {
  readonly entry: SkillEntry;
  /** Null for a bundled skill, which lives in the server. */
  readonly folder: string | null;
  readonly bundledContents?: string;
}

export const make = Effect.fn("Skills.make")(function* (options: SkillsOptions) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const config = yield* ServerConfig.ServerConfig;
  const settings = yield* Settings.ServerSettingsService;
  const providers = yield* ProviderRegistry.ProviderRegistry;
  const scope = yield* Effect.scope;
  const services = yield* Effect.context<FileSystem.FileSystem | Path.Path>();
  const stateDir = config.stateDir;
  const skillsDir = skillsStateDirectory(path, stateDir);
  const store = customSkillsDirectory(path, stateDir);
  const journalPath = path.join(skillsDir, "operations.json");

  const journalLock = yield* Semaphore.make(1);
  const listLock = yield* Semaphore.make(1);
  const renderLock = yield* Semaphore.make(1);
  const queue = yield* Queue.unbounded<string>();
  const intents = new Map<string, { readonly intent: Intent; readonly key: string }>();
  let sequence = 0;
  let custom: ReadonlyArray<CustomSkill> = [];

  const writeJournal = (operations: ReadonlyArray<SkillOperation>) =>
    writeFileStringAtomically({
      filePath: journalPath,
      contents: encodeJournal({ version: 1, operations }),
    }).pipe(Effect.provide(services));

  // A restart ends whatever was unfinished, visibly; nothing is replayed.
  const startedAt = yield* Clock.currentTimeMillis;
  const journalText = yield* fs
    .readFileString(journalPath)
    .pipe(Effect.orElseSucceed((): string | null => null));
  const decoded = journalText === null ? null : decodeJournal(journalText);
  if (decoded?._tag === "None") {
    yield* Effect.logWarning("The skills operations journal could not be read; starting empty.");
  }
  const loaded = decoded?._tag === "Some" ? decoded.value.operations : [];
  const recovered = retained(
    loaded.map((operation): SkillOperation =>
      isActive(operation)
        ? { ...operation, state: "failed", message: RESTART_MESSAGE, finishedAt: startedAt }
        : operation,
    ),
    startedAt,
  );
  if (journalText !== null && (decoded?._tag !== "Some" || loaded.some(isActive))) {
    yield* writeJournal(recovered).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not record the skills interrupted by the restart", cause),
      ),
    );
  }

  const state = yield* SubscriptionRef.make<SkillsState>({ skills: [], operations: recovered });
  const operationsNow = SubscriptionRef.get(state).pipe(Effect.map((value) => value.operations));

  const reloadCustom = Effect.gen(function* () {
    const names = yield* readCustomSkillNames(stateDir);
    const loaded: Array<CustomSkill> = [];
    for (const name of names) {
      const text = yield* fs
        .readFileString(path.join(store, name, SKILL_DOCUMENT))
        .pipe(Effect.orElseSucceed(() => ""));
      const { description } = skillFrontmatter(text);
      loaded.push({ name, ...(description === undefined ? {} : { description }) });
    }
    custom = loaded;
  });

  const describe = (description: string | undefined) =>
    description === undefined ? {} : { description: truncate(description, DESCRIPTION_LIMIT) };

  const listSkills = (current: ReadonlyArray<ServerProvider>, disabled: ReadonlyArray<string>) =>
    settings.getSettings.pipe(
      Effect.map((value) => {
        const found = new Map(
          listAgentTools({
            settings: { ...value, disabledSkills: [...disabled] },
            projectId: null,
            overrides: undefined,
            providers: current,
          }).skills.map((skill) => [skill.name.toLowerCase(), skill]),
        );
        const take = (name: string) => {
          const skill = found.get(name.toLowerCase());
          found.delete(name.toLowerCase());
          return skill?.providers ?? [];
        };
        const entries: Array<SkillEntry> = [];
        for (const skill of BUNDLED) {
          entries.push({
            name: skill.name,
            ...describe(skill.description),
            source: "bundled",
            providers: take(skill.name),
            enabled: !isSkillDisabled(disabled, skill.name),
            removable: false,
          });
        }
        for (const skill of custom) {
          if (bundledNamed(skill.name) !== undefined) continue;
          entries.push({
            name: skill.name,
            ...describe(skill.description),
            source: "custom",
            providers: take(skill.name),
            enabled: !isSkillDisabled(disabled, skill.name),
            removable: true,
          });
        }
        for (const skill of found.values()) {
          if (skill.name.length > LISTED_NAME_LIMIT) continue;
          entries.push({
            name: skill.name,
            ...describe(skill.description),
            source: "provider",
            providers: skill.providers,
            enabled: skill.enabled,
            removable: false,
          });
        }
        return entries.toSorted((left, right) => left.name.localeCompare(right.name));
      }),
    );

  const disabledNow = settings.getSettings.pipe(
    Effect.map((value) => value.disabledSkills),
    Effect.orElseSucceed((): ReadonlyArray<string> => []),
  );

  const refreshList = listLock.withPermits(1)(
    Effect.gen(function* () {
      const current = yield* providers.getProviders;
      const disabled = yield* disabledNow;
      const skills = yield* listSkills(current, disabled);
      const before = (yield* SubscriptionRef.get(state)).skills;
      if (sameSkills(before, skills)) return;
      yield* SubscriptionRef.update(state, (value) => ({ ...value, skills }));
    }).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not list this machine's skills", cause),
      ),
    ),
  );

  const render = (disabled: ReadonlyArray<string>) =>
    renderLock.withPermits(1)(
      renderSkills(stateDir, disabled).pipe(
        Effect.provide(services),
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not write the skills into the managed homes", cause),
        ),
      ),
    );

  /** Applies `change` to the operations, records it, then publishes it. */
  const updateOperations = (
    change: (operations: ReadonlyArray<SkillOperation>) => ReadonlyArray<SkillOperation>,
  ) =>
    journalLock.withPermits(1)(
      Effect.gen(function* () {
        const now = yield* Clock.currentTimeMillis;
        const operations = retained(change(yield* operationsNow), now);
        yield* writeJournal(operations);
        yield* SubscriptionRef.update(state, (value) => ({ ...value, operations }));
      }),
    );

  const patchOperation = (id: string, patch: Partial<SkillOperation>) =>
    updateOperations((operations) =>
      operations.map((operation) => (operation.id === id ? { ...operation, ...patch } : operation)),
    ).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not record a skill operation's progress", cause),
      ),
    );

  const accept = Effect.fn("Skills.accept")(function* (
    intent: Intent,
    operationId: string | undefined,
    validate: Effect.Effect<void, SkillsError>,
  ) {
    const key = intentKey(intent);
    return yield* journalLock.withPermits(1)(
      Effect.gen(function* () {
        const operations = yield* operationsNow;
        const repeated = operations.find(
          (operation) =>
            (operationId !== undefined && operation.id === operationId) ||
            (isActive(operation) && intents.get(operation.id)?.key === key),
        );
        if (repeated !== undefined) return repeated;
        yield* validate;
        if (operations.filter(isActive).length >= MAX_ACTIVE) {
          return yield* new SkillsError({ code: "busy" });
        }
        const now = yield* Clock.currentTimeMillis;
        const operation: SkillOperation = {
          id: operationId ?? `${now.toString(36)}-${(++sequence).toString(36)}`,
          kind: intent.kind,
          name: intent.kind === "remove" ? intent.name : null,
          state: "pending",
          message: null,
          startedAt: now,
          finishedAt: null,
        };
        const next = retained([operation, ...operations], now);
        yield* writeJournal(next).pipe(Effect.orDie);
        intents.set(operation.id, { intent, key });
        yield* SubscriptionRef.update(state, (value) => ({ ...value, operations: next }));
        yield* Queue.offer(queue, operation.id);
        return operation;
      }),
    );
  });

  const attachmentPath = (attachmentId: string) =>
    Effect.sync(() =>
      resolveAttachmentPathById({ attachmentsDir: config.attachmentsDir, attachmentId }),
    );

  const installWork = Effect.fn("Skills.installWork")(function* (
    id: string,
    source: SkillInstallSource,
  ) {
    const stageRoot = path.join(skillsDir, "stage");
    yield* fs.makeDirectory(stageRoot, { recursive: true, mode: 0o700 });
    const stage = yield* fs.makeTempDirectory({ directory: stageRoot, prefix: "install-" });
    return yield* Effect.gen(function* () {
      const fetched =
        source._tag === "upload"
          ? yield* attachmentPath(source.attachmentId).pipe(
              Effect.flatMap((file) =>
                file === null
                  ? Effect.fail(new SkillsError({ code: "upload_missing" }))
                  : Effect.succeed({
                      file,
                      names: [source.fileName],
                      contentDisposition: null,
                    }),
              ),
            )
          : yield* options.fetchLink(source.url, path.join(stage, "download")).pipe(
              Effect.map((result) => ({
                file: path.join(stage, "download"),
                names: result.chain,
                contentDisposition: result.contentDisposition,
              })),
            );
      const work = path.join(stage, "work");
      yield* fs.makeDirectory(work, { mode: 0o700 });
      const prepared = yield* prepareSkill({ ...fetched, workDirectory: work });
      yield* patchOperation(id, { name: prepared.name });
      if (bundledNamed(prepared.name) !== undefined) {
        return yield* new SkillsError({ code: "bundled", skill: prepared.name });
      }
      const existing = yield* readCustomSkillNames(stateDir);
      if (existing.some((name) => name.toLowerCase() === prepared.name.toLowerCase())) {
        return yield* new SkillPrepareError({
          message: `A custom skill named ${prepared.name} is already installed. Delete it first to replace it.`,
        });
      }
      yield* fs.makeDirectory(store, { recursive: true, mode: 0o700 });
      yield* fs.rename(prepared.directory, path.join(store, prepared.name));
    }).pipe(
      Effect.ensuring(fs.remove(stage, { recursive: true, force: true }).pipe(Effect.ignore)),
      Effect.ensuring(
        source._tag === "upload"
          ? deletePendingAttachment(source.attachmentId).pipe(
              Effect.provideService(ServerConfig.ServerConfig, config),
              Effect.provide(services),
              Effect.ignore,
            )
          : Effect.void,
      ),
    );
  });

  const removeWork = Effect.fn("Skills.removeWork")(function* (name: string) {
    const existing = yield* readCustomSkillNames(stateDir);
    const actual = existing.find((entry) => entry.toLowerCase() === name.toLowerCase());
    if (actual === undefined) return yield* new SkillsError({ code: "not_found", skill: name });
    yield* fs.remove(path.join(store, actual), { recursive: true });
  });

  const refreshProviders = providers.getProviders.pipe(
    Effect.flatMap((current) =>
      Effect.forEach(
        current.filter((provider) => SKILL_DRIVERS[provider.driver] === true),
        (provider) => providers.refreshInstance(provider.instanceId),
        { discard: true },
      ),
    ),
  );

  const runOperation = Effect.fn("Skills.runOperation")(function* (id: string) {
    const recorded = intents.get(id);
    if (recorded === undefined) return;
    yield* patchOperation(id, { state: "running" });
    const { intent } = recorded;
    const exit = yield* Effect.exit(
      intent.kind === "install" ? installWork(id, intent.source) : removeWork(intent.name),
    );
    // The list and the homes are current before the operation reads as finished.
    if (Exit.isSuccess(exit)) {
      yield* reloadCustom.pipe(Effect.ignore);
      yield* render(yield* disabledNow);
      yield* refreshList;
    }
    const now = yield* Clock.currentTimeMillis;
    yield* patchOperation(
      id,
      Exit.isSuccess(exit)
        ? { state: "succeeded", message: null, finishedAt: now }
        : {
            state: "failed",
            message: failureMessage(Exit.isFailure(exit) ? Cause.squash(exit.cause) : null),
            finishedAt: now,
          },
    );
    intents.delete(id);
    if (Exit.isSuccess(exit)) yield* refreshProviders.pipe(Effect.forkIn(scope));
  });

  const install: Skills["Service"]["install"] = Effect.fn("Skills.install")(function* (input) {
    const source = input.source;
    return yield* accept(
      { kind: "install", source },
      input.operationId,
      source._tag === "upload"
        ? attachmentPath(source.attachmentId).pipe(
            Effect.flatMap((file) =>
              file === null
                ? Effect.fail(new SkillsError({ code: "upload_missing" }))
                : Effect.void,
            ),
          )
        : Effect.void,
    );
  });

  const remove: Skills["Service"]["remove"] = Effect.fn("Skills.remove")(function* (input) {
    return yield* accept(
      { kind: "remove", name: input.name },
      input.operationId,
      Effect.gen(function* () {
        if (bundledNamed(input.name) !== undefined) {
          return yield* new SkillsError({ code: "bundled", skill: input.name });
        }
        if (!custom.some((skill) => skill.name.toLowerCase() === input.name.toLowerCase())) {
          return yield* new SkillsError({ code: "not_found", skill: input.name });
        }
      }),
    );
  });

  const locate = Effect.fn("Skills.locate")(function* (name: string) {
    const entry = (yield* SubscriptionRef.get(state)).skills.find(
      (skill) => skill.name.toLowerCase() === name.toLowerCase(),
    );
    if (entry === undefined) return yield* new SkillsError({ code: "not_found", skill: name });
    if (entry.source === "bundled") {
      return {
        entry,
        folder: null,
        bundledContents: bundledNamed(entry.name)!.contents,
      } satisfies Located;
    }
    if (entry.source === "custom") {
      return { entry, folder: path.join(store, entry.name) } satisfies Located;
    }
    const current = yield* providers.getProviders;
    const skill = current
      .flatMap((provider) => provider.skills)
      .find((candidate) => candidate.name.toLowerCase() === entry.name.toLowerCase());
    if (skill === undefined) return yield* new SkillsError({ code: "not_found", skill: name });
    const folder =
      path.basename(skill.path) === SKILL_DOCUMENT ? path.dirname(skill.path) : skill.path;
    return { entry, folder } satisfies Located;
  });

  const notFound = (name: string) => () => new SkillsError({ code: "not_found", skill: name });

  const readText = (file: string, size: number) =>
    size > TEXT_LIMIT_BYTES
      ? Effect.succeed(null)
      : fs.readFile(file).pipe(
          Effect.map(asText),
          Effect.orElseSucceed(() => null),
        );

  const listFiles = Effect.fn("Skills.listFiles")(function* (folder: string) {
    const names = yield* fs.readDirectory(folder, { recursive: true });
    const files: Array<SkillFileEntry> = [];
    for (const name of names.toSorted()) {
      if (files.length >= FILE_LIST_LIMIT) break;
      const info = yield* fs.lstat(path.join(folder, name)).pipe(Effect.option);
      if (info._tag === "Some" && info.value.type === "File") {
        files.push({ path: name.split(path.sep).join("/"), size: Number(info.value.size) });
      }
    }
    return files;
  });

  const detail: Skills["Service"]["detail"] = Effect.fn("Skills.detail")(function* (input) {
    const located = yield* locate(input.name);
    if (located.bundledContents !== undefined) {
      return {
        entry: located.entry,
        document: located.bundledContents,
        files: [
          { path: SKILL_DOCUMENT, size: new TextEncoder().encode(located.bundledContents).length },
        ],
      };
    }
    const folder = located.folder!;
    const files = yield* listFiles(folder).pipe(Effect.mapError(notFound(input.name)));
    const document = files.find((file) => file.path === SKILL_DOCUMENT);
    return {
      entry: located.entry,
      document:
        document === undefined
          ? null
          : yield* readText(path.join(folder, SKILL_DOCUMENT), document.size),
      files,
    };
  });

  const file: Skills["Service"]["file"] = Effect.fn("Skills.file")(function* (input) {
    const located = yield* locate(input.name);
    const segments = relativeSegments(input.path);
    const missing = notFound(input.name);
    if (segments === null) return yield* missing();
    if (located.bundledContents !== undefined) {
      if (input.path !== SKILL_DOCUMENT) return yield* missing();
      const size = new TextEncoder().encode(located.bundledContents).length;
      return {
        path: input.path,
        size,
        text: size > TEXT_LIMIT_BYTES ? null : located.bundledContents,
      };
    }
    // Real paths, so a link inside a harness's skill folder cannot reach outside it.
    const root = yield* fs.realPath(located.folder!).pipe(Effect.mapError(missing));
    const target = yield* fs.realPath(path.join(root, ...segments)).pipe(Effect.mapError(missing));
    if (!target.startsWith(`${root}${path.sep}`)) return yield* missing();
    const info = yield* fs.stat(target).pipe(Effect.mapError(missing));
    if (info.type !== "File") return yield* missing();
    const size = Number(info.size);
    return { path: input.path, size, text: yield* readText(target, size) };
  });

  yield* reloadCustom.pipe(Effect.ignore);
  yield* refreshList;

  // Renders at startup and whenever the disabled skills change, as bundled skills always were.
  const settingsChanges = yield* settings.subscribeChanges;
  yield* Stream.concat(
    Stream.fromEffect(disabledNow),
    settingsChanges.pipe(Stream.map((current) => current.disabledSkills)),
  ).pipe(
    Stream.changesWith(
      (left, right) => left.length === right.length && left.every((name, i) => name === right[i]),
    ),
    Stream.runForEach((disabled) => render(disabled).pipe(Effect.andThen(refreshList))),
    Effect.forkIn(scope),
  );
  yield* providers.streamChanges.pipe(
    Stream.runForEach(() => refreshList),
    Effect.forkIn(scope),
  );
  yield* Queue.take(queue).pipe(Effect.flatMap(runOperation), Effect.forever, Effect.forkIn(scope));

  return Skills.of({
    state: SubscriptionRef.changes(state),
    detail,
    file,
    install,
    remove,
  });
});

export const DEFAULT_SKILLS_OPTIONS: SkillsOptions = {
  fetchLink: (url, destination) =>
    fetchSkillLink(url, destination, { maxBytes: SKILL_SOURCE_MAX_BYTES }),
};

export const layer = Layer.effect(Skills, make(DEFAULT_SKILLS_OPTIONS));
