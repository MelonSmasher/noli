/**
 * A forge account's credential as the vault keeps it: spike S4's record, the account facts in
 * `account` and the secrets in `data`. Every machine that holds the account keeps the whole
 * record; what reaches a profile depends on the machine (port plan §7.3).
 */
import { AccountForgeKind, type AccountId } from "@noli/contracts";
import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import { parse as parseYaml } from "yaml";

import * as ProviderCredentialStore from "../provider/ProviderCredentialStore.ts";
import {
  type ForgeProfile,
  type ForgeProfileCredential,
  writeGhProfile,
  writeGlabProfile,
} from "./ForgeProfiles.ts";

export const ForgeCredentialRecord = Schema.Struct({
  kind: AccountForgeKind,
  /** `<kind>-<method>`, as S4 names it. */
  format: Schema.String,
  account: Schema.Struct({
    host: Schema.String,
    login: Schema.String,
    method: Schema.Literals(["device", "token"]),
    apiHost: Schema.optionalKey(Schema.String),
    apiProtocol: Schema.optionalKey(Schema.Literals(["https", "http"])),
    clientId: Schema.optionalKey(Schema.String),
    issuingClientId: Schema.optionalKey(Schema.String),
  }),
  data: Schema.Struct({
    accessToken: Schema.String,
    expiresAt: Schema.optionalKey(Schema.String),
    refreshToken: Schema.optionalKey(Schema.String),
    refreshExpiresAt: Schema.optionalKey(Schema.String),
  }),
  obtainedAt: Schema.String,
});
export type ForgeCredentialRecord = typeof ForgeCredentialRecord.Type;

const RecordJson = Schema.fromJsonString(ForgeCredentialRecord);
const encodeRecord = Schema.encodeSync(RecordJson);
const decodeRecord = Schema.decodeUnknownOption(RecordJson);

export const FORGE_TOOLS: Record<AccountForgeKind, ManagedCliTool> = {
  github: "gh",
  gitlab: "glab",
};

export const FORGE_NAMESPACES: Record<AccountForgeKind, string> = {
  github: ProviderCredentialStore.GITHUB_CREDENTIAL_NAMESPACE,
  gitlab: ProviderCredentialStore.GITLAB_CREDENTIAL_NAMESPACE,
};

/** The account's record, or none when the vault holds nothing readable for it. */
export const readForgeCredential = Effect.fn("ForgeCredential.read")(function* (
  accountId: AccountId,
  kind: AccountForgeKind,
) {
  const stored = yield* ProviderCredentialStore.readAccountCredential(
    accountId,
    FORGE_NAMESPACES[kind],
  );
  return Option.flatMap(stored, (bytes) => decodeRecord(new TextDecoder().decode(bytes))).pipe(
    Option.filter((record) => record.kind === kind),
  );
});

export const saveForgeCredential = Effect.fn("ForgeCredential.save")(function* (
  accountId: AccountId,
  record: ForgeCredentialRecord,
) {
  yield* ProviderCredentialStore.saveAccountCredential(
    accountId,
    FORGE_NAMESPACES[record.kind],
    new TextEncoder().encode(encodeRecord(record)),
  );
});

/**
 * What the profile gets: the pair only where `holdsPair` (the machine that refreshes it), the
 * access token everywhere else.
 */
export const forgeProfileCredential = (
  record: ForgeCredentialRecord,
  holdsPair: boolean,
): ForgeProfileCredential => {
  const { accessToken, expiresAt, refreshToken, refreshExpiresAt } = record.data;
  if (holdsPair && refreshToken !== undefined && expiresAt !== undefined) {
    return {
      kind: "pair",
      accessToken,
      expiresAt,
      refreshToken,
      ...(refreshExpiresAt === undefined ? {} : { refreshExpiresAt }),
    };
  }
  return { kind: "access", accessToken, ...(expiresAt === undefined ? {} : { expiresAt }) };
};

/** Writes the account's profile for its client from the vault record. */
export const writeForgeProfile = Effect.fn("ForgeCredential.writeProfile")(function* (
  profile: ForgeProfile,
  record: ForgeCredentialRecord,
  holdsPair: boolean,
) {
  const credential = forgeProfileCredential(record, holdsPair);
  const { host, login } = record.account;
  if (record.kind === "github") {
    yield* writeGhProfile(profile, { host, login }, credential);
    return;
  }
  yield* writeGlabProfile(
    profile,
    {
      host,
      login,
      ...(record.account.apiHost === undefined ? {} : { apiHost: record.account.apiHost }),
      ...(record.account.apiProtocol === undefined
        ? {}
        : { apiProtocol: record.account.apiProtocol }),
      ...(record.account.method === "device"
        ? {
            oauth: {
              ...(record.account.clientId === undefined
                ? {}
                : { clientId: record.account.clientId }),
              ...(record.account.issuingClientId === undefined
                ? {}
                : { issuingClientId: record.account.issuingClientId }),
            },
          }
        : {}),
    },
    credential,
  );
});

const text = (value: unknown): string | undefined =>
  typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;

const field = (value: unknown, key: string): unknown =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>)[key] : undefined;

// A file the client left unparseable holds no sign-in.
const parseClientYaml = (contents: string): unknown => {
  try {
    return parseYaml(contents);
  } catch {
    return undefined;
  }
};

/** What a client's own sign-in left in a profile, before the login is confirmed. */
export interface ClientSignIn {
  readonly login: string | undefined;
  readonly account: Omit<ForgeCredentialRecord["account"], "host" | "login" | "method">;
  readonly data: ForgeCredentialRecord["data"];
}

/**
 * Reads the credential `gh auth login --insecure-storage` wrote to `hosts.yml`: the token under
 * the user, at the host, or as gh's refreshable pair. None when gh stored nothing for the host.
 */
export const readGhSignIn = (hostsYaml: string, host: string): ClientSignIn | undefined => {
  const entry = field(parseClientYaml(hostsYaml), host);
  const login = text(field(entry, "user"));
  const user = login === undefined ? undefined : field(field(entry, "users"), login);
  const refreshable =
    field(user, "refreshable_oauth_token") ?? field(entry, "refreshable_oauth_token");
  const accessToken =
    text(field(user, "oauth_token")) ??
    text(field(entry, "oauth_token")) ??
    text(field(refreshable, "access_token"));
  if (accessToken === undefined) return undefined;
  const refreshToken = text(field(refreshable, "refresh_token"));
  const expiresAt = text(field(refreshable, "expires_at"));
  const refreshExpiresAt = text(field(refreshable, "refresh_token_expires_at"));
  return {
    login,
    account: {},
    data: {
      accessToken,
      ...(expiresAt === undefined ? {} : { expiresAt }),
      ...(refreshToken === undefined ? {} : { refreshToken }),
      ...(refreshExpiresAt === undefined ? {} : { refreshExpiresAt }),
    },
  };
};

/**
 * Reads the credential `glab auth login --insecure-storage` wrote to `config.yml`: a token, and
 * for an OAuth sign-in its refresh token, expiry and client. None when glab stored no token.
 */
export const readGlabSignIn = (configYaml: string, host: string): ClientSignIn | undefined => {
  const entry = field(field(parseClientYaml(configYaml), "hosts"), host);
  const accessToken = text(field(entry, "token"));
  if (accessToken === undefined) return undefined;
  const apiHost = text(field(entry, "api_host"));
  const apiProtocol = text(field(entry, "api_protocol"));
  const clientId = text(field(entry, "client_id"));
  const issuingClientId = text(field(entry, "oauth2_issuing_client_id"));
  const refreshToken = text(field(entry, "oauth2_refresh_token"));
  const expiresAt = text(field(entry, "oauth2_expiry_date"));
  return {
    login: text(field(entry, "user")),
    account: {
      ...(apiHost === undefined ? {} : { apiHost }),
      ...(apiProtocol === "http" || apiProtocol === "https" ? { apiProtocol } : {}),
      ...(clientId === undefined ? {} : { clientId }),
      ...(issuingClientId === undefined ? {} : { issuingClientId }),
    },
    data: {
      accessToken,
      ...(expiresAt === undefined ? {} : { expiresAt }),
      ...(refreshToken === undefined ? {} : { refreshToken }),
    },
  };
};

/** The sign-in the client left in `profile` for `host`, if any. */
export const readClientSignIn = Effect.fn("ForgeCredential.readClientSignIn")(function* (
  profile: ForgeProfile,
  kind: AccountForgeKind,
  host: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const file =
    kind === "github" ? path.join(profile.gh, "hosts.yml") : path.join(profile.glab, "config.yml");
  const contents = yield* fs.readFileString(file).pipe(Effect.orElseSucceed(() => ""));
  if (contents.length === 0) return undefined;
  return kind === "github" ? readGhSignIn(contents, host) : readGlabSignIn(contents, host);
});
