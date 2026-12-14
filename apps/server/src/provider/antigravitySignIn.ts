/**
 * Google sign-in for Antigravity, ported from Noli's worker
 * (`.noli-prototype/reference/antigravity`, `login`, `usage` and `credentials`): the client's own
 * `login --no-browser` in the account's private home, then `usage --json` as the account check.
 * The client owns PKCE, the state and the token exchange; Noli never reads the pasted code.
 */
import { type ProviderInstanceId, ProviderSetupError } from "@noli/contracts";
import { collectUint8StreamText } from "@noli/provider-core/server/collectStreamText";
import type { ProviderCredentials } from "@noli/provider-core/server/ProviderHost";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import { resolveSpawnCommand } from "@noli/shared/shell";
import * as Clock from "effect/Clock";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import type * as AcpErrors from "effect-acp/errors";

import type { AntigravityCodeLogin } from "./AntigravityAuth.ts";

export interface AntigravitySignInTiming {
  /** How long the code prompt stays open, and with it the client's sign-in. */
  readonly codePromptMs: number;
  /** The account check repeats while Google asks for verification, until this long after start. */
  readonly budgetMs: number;
  readonly retryMs: number;
  readonly checkMs: number;
}

const DEFAULT_TIMING: AntigravitySignInTiming = {
  codePromptMs: 300_000,
  budgetMs: 540_000,
  retryMs: 5_000,
  checkMs: 20_000,
};

const MAX_TOKEN_BYTES = 64 * 1024;
const MAX_EMAIL_LENGTH = 256;

const Rest = [Schema.Record(Schema.String, Schema.Unknown)] as const;
/** The client's token file; fields Noli does not read are kept as written. */
const AntigravityTokenFile = Schema.StructWithRest(
  Schema.Struct({
    token: Schema.StructWithRest(
      Schema.Struct({
        access_token: Schema.String.check(Schema.isMinLength(1)),
        refresh_token: Schema.optionalKey(Schema.String),
        expiry: Schema.optionalKey(Schema.String),
      }),
      Rest,
    ),
    id_token_email: Schema.optionalKey(Schema.String),
  }),
  Rest,
);
export type AntigravityTokenFile = typeof AntigravityTokenFile.Type;
const decodeTokenFile = Schema.decodeUnknownOption(Schema.fromJsonString(AntigravityTokenFile));
/** The token file's JSON as the client reads it. */
export const encodeAntigravityTokenFile = Schema.encodeSync(
  Schema.fromJsonString(AntigravityTokenFile),
);
const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown));
const isUsageSuccess = Schema.is(Schema.Struct({ status: Schema.Literal("SUCCESS") }));
/** The vault copy: the token file's JSON as Noli's worker exported it. */
const AntigravityCredential = Schema.fromJsonString(
  Schema.Struct({ format: Schema.Literal("antigravity"), data: AntigravityTokenFile }),
);
const encodeCredential = Schema.encodeSync(AntigravityCredential);
const decodeCredential = Schema.decodeUnknownOption(AntigravityCredential);

/** The vault record's token file, or undefined when the bytes are not an Antigravity sign-in. */
export const decodeAntigravityCredential = (credential: Uint8Array) =>
  Option.getOrUndefined(decodeCredential(new TextDecoder().decode(credential)))?.data;

export const encodeAntigravityCredential = (data: AntigravityTokenFile) =>
  new TextEncoder().encode(encodeCredential({ format: "antigravity", data }));

/** A session's token file: the refresh token stays in the vault (plan §6.1, S9). */
export function antigravityAccessTokenText(data: AntigravityTokenFile) {
  const { refresh_token: _refreshToken, ...token } = data.token;
  return encodeAntigravityTokenFile({ ...data, token });
}

/** Writes the access-only token file for `data`, only when its content differs. */
export const writeAntigravityAccessToken = Effect.fn("writeAntigravityAccessToken")(function* (
  file: string,
  data: AntigravityTokenFile,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const contents = antigravityAccessTokenText(data);
  const current = yield* fs.readFileString(file).pipe(Effect.option);
  if (Option.isSome(current) && current.value === contents) return;
  yield* fs.makeDirectory(path.dirname(file), { recursive: true, mode: 0o700 });
  yield* writeFileStringAtomically({ filePath: file, contents });
});

/** Where `agy login` stores the sign-in for a `$HOME`; the token file is a client internal. */
export const antigravityHomeTokenPath = (path: Path.Path, home: string) =>
  path.join(home, ".gemini", "antigravity-cli", "antigravity-oauth-token");

/** The token file a session launches with, inside an instance's profile directory. */
export const antigravityLaunchTokenPath = (path: Path.Path, profileDirectory: string) =>
  path.join(profileDirectory, "antigravity-acp", "antigravity-oauth-token");

export interface AntigravityToken {
  /** The whole token file, refresh token included when the file holds one. */
  readonly data: AntigravityTokenFile;
  readonly email: string | undefined;
}

/** The token file at `file`, or undefined when it is missing, oversized or not a sign-in. */
export const readAntigravityToken = Effect.fn("readAntigravityToken")(function* (file: string) {
  const fs = yield* FileSystem.FileSystem;
  const raw = yield* fs.readFileString(file).pipe(Effect.option);
  if (Option.isNone(raw) || raw.value.length > MAX_TOKEN_BYTES) return undefined;
  const data = decodeTokenFile(raw.value);
  if (Option.isNone(data)) return undefined;
  const email = data.value.id_token_email?.trim();
  return {
    data: data.value,
    email: email && email.length <= MAX_EMAIL_LENGTH ? email : undefined,
  } satisfies AntigravityToken;
});

/**
 * Google's account-verification link, the only URL taken from the client's diagnostics. Undefined
 * when the output is not an eligibility failure; null when it is one without a usable link.
 */
export function antigravityVerificationUrl(output: string): string | null | undefined {
  if (!/Eligibility check failed/.test(output)) return undefined;
  for (const match of output.matchAll(/https:\/\/[^\s<>"']+/g)) {
    const url = URL.parse(match[0]);
    if (
      url?.protocol === "https:" &&
      url.hostname === "accounts.google.com" &&
      url.username === "" &&
      url.password === "" &&
      url.href.length <= 4_096
    ) {
      return url.href;
    }
  }
  return null;
}

export const startAntigravityCodeLogin = Effect.fn("startAntigravityCodeLogin")(function* (input: {
  readonly instanceId: ProviderInstanceId;
  readonly executablePath: string;
  /** The account's private home: the client keeps its sign-in under it. */
  readonly home: string;
  /** Built by `antigravityCliEnvironment` for `home`. */
  readonly environment: NodeJS.ProcessEnv;
  /** Where the current ACP launch reads the account's token file. */
  readonly launchTokenPath: string;
  /** The account's vault entry; absent for an instance no account owns. */
  readonly vault: ProviderCredentials | undefined;
  readonly onAuthorizationUrl: (url: string) => Effect.Effect<void, AcpErrors.AcpError>;
  /** Google wants the account verified; the check repeats until `expiresAtMillis`. */
  readonly onVerificationUrl: (url: string, expiresAtMillis: number) => Effect.Effect<void>;
  readonly timing?: Partial<AntigravitySignInTiming>;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const timing = { ...DEFAULT_TIMING, ...input.timing };
  const failed = (detail: string, cause?: unknown) =>
    new ProviderSetupError({ instanceId: input.instanceId, operation: "start", detail, cause });
  const started = yield* Clock.currentTimeMillis;
  const tokenPath = antigravityHomeTokenPath(path, input.home);
  // `completed` runs after this returns, outside the caller's services.
  const readToken = readAntigravityToken(tokenPath).pipe(
    Effect.provideService(FileSystem.FileSystem, fs),
  );
  const spawnCli = (args: ReadonlyArray<string>, stdin: "pipe" | "ignore") =>
    resolveSpawnCommand(input.executablePath, args, { env: input.environment }).pipe(
      Effect.flatMap((resolved) =>
        spawner.spawn(
          ChildProcess.make(resolved.command, resolved.args, {
            cwd: input.home,
            env: input.environment,
            extendEnv: false,
            shell: resolved.shell,
            stdin,
          }),
        ),
      ),
    );

  // A token left by an earlier sign-in must not pass for this one.
  yield* Effect.gen(function* () {
    yield* fs.makeDirectory(path.dirname(tokenPath), { recursive: true, mode: 0o700 });
    yield* fs.remove(tokenPath, { force: true });
  }).pipe(
    Effect.mapError((cause) => failed("Could not prepare the Antigravity sign-in profile.", cause)),
  );
  const child = yield* spawnCli(["login", "--no-browser"], "pipe").pipe(
    Effect.mapError((cause) => failed("Could not start Antigravity sign-in.", cause)),
  );
  const code = yield* Deferred.make<string>();
  yield* Stream.fromEffect(Deferred.await(code)).pipe(
    Stream.map((response) => `${response}\n`),
    Stream.encodeText,
    Stream.run(child.stdin),
    Effect.ignore,
    Effect.forkScoped,
  );
  // Only the Google authorization link is shown; the prompt after it has no line end.
  const output = yield* child.stdout.pipe(
    Stream.decodeText(),
    Stream.splitLines,
    Stream.map((line) => line.trim()),
    Stream.runForEach((line) =>
      line.startsWith("https://accounts.google.com/")
        ? input.onAuthorizationUrl(line)
        : Effect.void,
    ),
    Effect.forkScoped,
  );
  yield* Stream.runDrain(child.stderr).pipe(Effect.ignore, Effect.forkScoped);

  const login = Effect.gen(function* () {
    // Stdout closes when the process exits, or this fails first on an unusable link.
    yield* Fiber.join(output).pipe(
      Effect.mapError((cause) =>
        failed("Antigravity returned an invalid Google sign-in link.", cause),
      ),
    );
    const exitCode = yield* child.exitCode.pipe(
      Effect.mapError((cause) => failed("Antigravity sign-in stopped unexpectedly.", cause)),
    );
    if (Number(exitCode) !== 0) {
      return yield* failed("Antigravity could not finish Google sign-in. Start sign-in again.");
    }
  }).pipe(
    Effect.timeoutOrElse({
      duration: timing.codePromptMs,
      orElse: () => Effect.fail(failed("Google sign-in expired. Start sign-in again.")),
    }),
  );

  const usage = spawnCli(["usage", "--json"], "ignore").pipe(
    Effect.flatMap((process) =>
      Effect.all(
        [
          collectUint8StreamText({ stream: process.stdout, maxBytes: 256 * 1024 }),
          collectUint8StreamText({ stream: process.stderr, maxBytes: 16 * 1024 }),
          process.exitCode,
        ],
        { concurrency: "unbounded" },
      ),
    ),
    Effect.scoped,
    Effect.mapError((cause) =>
      failed("Antigravity could not check this Google account. Start sign-in again.", cause),
    ),
    Effect.timeoutOrElse({
      duration: timing.checkMs,
      orElse: () =>
        Effect.fail(failed("Antigravity did not finish its account check. Start sign-in again.")),
    }),
  );

  // A new Google account may first have to be verified for Antigravity: its link goes to the same
  // sign-in instead of saving an account that cannot be used.
  const checkAccount = Effect.gen(function* () {
    const deadline = started + timing.budgetMs;
    let announced: string | undefined;
    for (;;) {
      const [stdout, stderr, exitCode] = yield* usage;
      if (Number(exitCode) === 0) {
        if (decodeJson(stdout.text.trim()).pipe(Option.exists(isUsageSuccess))) return;
        return yield* failed(
          "Antigravity could not check this Google account. Start sign-in again.",
        );
      }
      const link = antigravityVerificationUrl(stderr.text);
      if (link === undefined) {
        return yield* failed(
          /sign in/i.test(stderr.text)
            ? "Antigravity sign-in did not complete. Start sign-in again."
            : "Antigravity could not check this Google account. Start sign-in again.",
        );
      }
      if (link === null) {
        return yield* failed("Google requires this account to be verified for Antigravity.");
      }
      // Stop while one more read would still start inside the budget.
      if ((yield* Clock.currentTimeMillis) + timing.retryMs >= deadline) {
        return yield* failed(
          "Google did not confirm this account for Antigravity in time. Start sign-in again.",
        );
      }
      if (announced !== link) {
        announced = link;
        yield* input.onVerificationUrl(link, deadline);
      }
      yield* Effect.sleep(timing.retryMs);
    }
  });

  const store = Effect.fn("startAntigravityCodeLogin.store")(function* (token: AntigravityToken) {
    if (input.vault !== undefined) {
      yield* input.vault
        .set(encodeAntigravityCredential(token.data), { signIn: true })
        .pipe(
          Effect.mapError((cause) =>
            failed("Could not save the Antigravity sign-in to this server's vault.", cause),
          ),
        );
    }
    yield* writeAntigravityAccessToken(input.launchTokenPath, token.data).pipe(
      Effect.provideService(FileSystem.FileSystem, fs),
      Effect.provideService(Path.Path, path),
      Effect.mapError((cause) => failed("Could not save the Antigravity sign-in.", cause)),
    );
  });

  const completed = Effect.gen(function* () {
    yield* login;
    if ((yield* readToken) === undefined) {
      return yield* failed("Antigravity sign-in did not complete. Start sign-in again.");
    }
    yield* checkAccount;
    // The check may have renewed the token, so the stored copy is read after it.
    const token = yield* readToken;
    if (token === undefined) {
      return yield* failed("Antigravity sign-in did not complete. Start sign-in again.");
    }
    yield* store(token);
    // The vault is the sign-in's only durable home, so the client's own copy goes either way.
  }).pipe(Effect.ensuring(fs.remove(tokenPath, { force: true }).pipe(Effect.ignore)));

  return {
    submit: (response: string) => Deferred.succeed(code, response).pipe(Effect.asVoid),
    completed,
  } satisfies AntigravityCodeLogin;
});
