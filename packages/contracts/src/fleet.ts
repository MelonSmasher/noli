import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

import type { McpServerConfig, McpServers, McpServerVariable } from "./agentTools.ts";
import { ForwardCompatibleOptional } from "./baseSchemas.ts";
import { EnvironmentMachineKind } from "./environment.ts";
import { ServerProviderUsageLimits } from "./providerUsageLimits.ts";
import type { ClientSettings, ServerSettings, TextGeneratorConfig } from "./settings.ts";

/**
 * Settings that mean the same on every machine. Every other setting is local-only: paths,
 * anything keyed by project, credentials and secret sources, proxies, headers and endpoints,
 * grants and approvals, and machine identity and hardware never enter the journal.
 */
export const FLEET_PORTABLE_SETTINGS = [
  "defaultModelSelection",
  "fallbackModelSelection",
  "accountRouting",
  "textGenerationModelSelection",
  "sourceControlWriterModelSelection",
  "reviewGuideModelSelection",
  "speechPostProcessingModelSelection",
  "favorites",
  "providerModelPreferences",
  "branchNamingMode",
  "branchNamePrefix",
  "branchNameInstructions",
  "threadTitleInstructions",
  "removeAgentCreditsOnMerge",
  "sourceControlWritingStyle",
  "pullRequestMergeMethod",
  "snoozeLimitedThreads",
  "autoResumeLimitedThreads",
  "onUsageLimit",
  "idleCompaction",
  "defaultRuntimeMode",
  "defaultThreadEnvMode",
  "newWorktreesStartFromOrigin",
  "reviewGuidesEnabled",
  "reviewGuideInstructions",
  "usageModelAliases",
  "agentInstructions",
  "mcpServers",
  "disabledSkills",
  "worktreeCleanup",
  "storageCleanup",
  "fastWorktreeCheckout",
  "worktreeSubmodules",
  "ghqCloneLayout",
  "defaultAutoPull",
  "responseStreamingMode",
  "continueThreadsAfterServerUpdate",
  "enableAgentBrowserAccess",
  "enablePreviewTunnel",
  "keepAwakeWhileAgentsWork",
  "sidebarAutoSettleAfterDays",
  "sidebarAutoSettleOnMerge",
  "sidebarAutoSettleKeepPullRequests",
  "snoozePresets",
  "hiddenThreadTags",
  "hideTaggedThreads",
  "threadGroupsEnabled",
  "autoEffortEnabled",
  "workflowsEnabled",
  "workflowSkippedRunsKept",
  "promptSuggestionsEnabled",
  "backgroundCompactionEnabled",
  "mcpGatewayEnabled",
  "disabledAgentMcpServers",
  "backgroundActivity",
  "backgroundActivityProfile",
  "automaticGitFetchInterval",
  "providerHealthRefreshInterval",
  "managedToolChecks",
  "defaultTheme",
  "defaultThemeSetAt",
  "defaultAppearance",
  "defaultAppearanceSetAt",
  "offeredSourceControlProviders",
  "forgeHostAccounts",
  "usageHistoryRetentionDays",
  "usagePriceOverrides",
  "accountPlanPrices",
  "usageModelFilter",
  "textGenerators",
] as const satisfies ReadonlyArray<keyof ServerSettings>;
export type FleetPortableSetting = (typeof FLEET_PORTABLE_SETTINGS)[number];

/**
 * Client preferences that mean the same on every device, carried as `/client/<name>` by the
 * primary server's journal. Every other client setting stays on the device: microphones, browser
 * profiles, OS permissions, per-device state, maps keyed by project or environment, and the legacy
 * copies of settings the server now owns.
 */
export const FLEET_PORTABLE_CLIENT_SETTINGS = [
  "notificationMode",
  "inAppNotificationsEnabled",
  "diffColorScheme",
  "chatWidth",
  "htmlPreviewWidth",
  "usageLimitsShowUsed",
  "composerEffortDisplay",
  "appearanceContrast",
  "panelAnimationDurationMs",
  "glassOpacity",
  "interfaceTexture",
  "browserDefaultViewport",
  "browserDefaultZoomFactor",
  "browserDefaultAppearance",
  "browserRecordingFrameRate",
  "browserRecordingShowKeyPresses",
  "browserRecordingShowMousePresses",
  "browserLinkTarget",
  "browserSearchEngine",
  "browserCustomSearchUrl",
  "browserAutoShowFloatingPreview",
  "confirmQuit",
  "confirmThreadArchive",
  "confirmTerminalClose",
  "confirmThreadDelete",
  "confirmThreadUnpin",
  "diffFilesCollapsed",
  "diffIgnoreWhitespace",
  "diffLayout",
  "environmentIdentificationMode",
  "fontSizeInterface",
  "fontSizePrompt",
  "fontSizeCode",
  "fontSizeTerminal",
  "fontFamilyCode",
  "fontFamilyComposer",
  "fontFamilySans",
  "fontFamilyTerminal",
  "fontSmoothing",
  "persistComposerContextStrip",
  "pullRequestLinksOpenInApp",
  "composerRichTextEnabled",
  "sendShortcut",
  "followUpBehavior",
  "sideThreadOpenTarget",
  "proactivePanelsEnabled",
  "showSkillsInSlashMenu",
  "boringSidebarEnabled",
  "boringSidebarMultilineRows",
  "threadPopoutWindowsEnabled",
  "toolCallVisibility",
  "screenReaderAnnouncements",
  "screenReaderWindowTitle",
  "statusBarEnabled",
  "threadDetailsUsageEnabled",
  "threadDetailsItems",
  "threadDetailsOrder",
  "sidebarRowLayout",
  "sidebarWorkingShelfEnabled",
  "sidebarProjectGroupingMode",
  "sidebarProjectSortOrder",
  "sidebarThreadSortOrder",
  "timestampFormat",
  "voiceShortcutMode",
  "readAloud",
  "speechLanguage",
  "speechTranslateToEnglish",
  "speechCustomWords",
  "speechSilenceFiltering",
  "speechStreaming",
  "speechRemoveFillerWords",
  "speechPostProcessingPrompt",
  "speechCorrectionWord",
  "language",
  "snapShotPlaySound",
  "snapShotSound",
  "snapShotFlash",
  "snapShotAnimations",
  "snapShotShortcut",
  "wordWrap",
  "mathRenderingEnabled",
  "loadBalancingEnabled",
] as const satisfies ReadonlyArray<keyof ClientSettings>;
export type FleetPortableClientSetting = (typeof FLEET_PORTABLE_CLIENT_SETTINGS)[number];

/** How the view, conflicts and target sets name a client setting: `client/<name>`. */
export const fleetClientSettingName = <Name extends FleetPortableClientSetting>(name: Name) =>
  `client/${name}` as const;

const PORTABLE_URL_PROTOCOLS = new Set(["http:", "https:", "socks5:", "socks5h:"]);
// WHATWG URLs print every IPv4 host in dotted decimal and every IPv6 host in brackets.
const IPV4_HOST = /^\d{1,3}(?:\.\d{1,3}){3}$/;

const portableIpv4 = (address: string): boolean => {
  const [a = 0, b = 0] = address.split(".").map(Number);
  return !(
    a === 0 ||
    a === 10 ||
    a === 127 ||
    (a === 169 && b === 254) ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168)
  );
};

const portableIpv6 = (address: string): boolean => {
  const lower = address.toLowerCase();
  // WHATWG URLs print an IPv4-mapped address in hex: `::ffff:c0a8:1`.
  const mapped = /^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(lower);
  if (mapped?.[1] !== undefined && mapped[2] !== undefined) {
    const high = Number.parseInt(mapped[1], 16);
    const low = Number.parseInt(mapped[2], 16);
    return portableIpv4(`${high >> 8}.${high & 0xff}.${low >> 8}.${low & 0xff}`);
  }
  return !(
    lower === "::" ||
    lower === "::1" ||
    /^f[cd][0-9a-f]{0,2}:/.test(lower) ||
    /^fe[89ab][0-9a-f]?:/.test(lower)
  );
};

/** Whether an endpoint means the same thing on another machine: no userinfo, no private host. */
const portableEndpoint = (url: URL): boolean => {
  if (url.username !== "" || url.password !== "") return false;
  const host = url.hostname.replace(/\.$/, "");
  if (host === "") return false;
  if (host.startsWith("[")) return portableIpv6(host.slice(1, -1));
  if (IPV4_HOST.test(host)) return portableIpv4(host);
  return !(
    host === "localhost" ||
    host.endsWith(".localhost") ||
    host.endsWith(".local") ||
    !host.includes(".")
  );
};

/** Private network endpoints stay on this machine, even in a machine profile. */
export const portablePolicyValue = (value: unknown): boolean => {
  if (typeof value === "string") {
    if (!URL.canParse(value)) return true;
    const url = new URL(value);
    return !PORTABLE_URL_PROTOCOLS.has(url.protocol) || portableEndpoint(url);
  }
  if (Array.isArray(value)) return value.every(portablePolicyValue);
  if (typeof value === "object" && value !== null) {
    return Object.values(value).every(portablePolicyValue);
  }
  return true;
};

const replicatedVariable = (variable: McpServerVariable): McpServerVariable =>
  variable.sensitive
    ? { name: variable.name, value: "", sensitive: true }
    : { name: variable.name, value: variable.value, sensitive: false };

/** A server as the journal carries it: every sensitive value blank, so no secret replicates. */
const replicatedMcpServer = ({ machineOnly: _, ...config }: McpServerConfig): McpServerConfig => {
  const transport = config.transport;
  if (transport.type === "stdio") {
    return { ...config, transport: { ...transport, env: transport.env.map(replicatedVariable) } };
  }
  const secret = transport.oauth?.clientSecret;
  return {
    ...config,
    transport: {
      ...transport,
      headers: transport.headers.map(replicatedVariable),
      ...(transport.oauth === undefined
        ? {}
        : {
            oauth: {
              ...transport.oauth,
              ...(secret === undefined
                ? {}
                : {
                    clientSecret: secret.sensitive
                      ? { value: "", sensitive: true }
                      : { value: secret.value, sensitive: false },
                  }),
            },
          }),
    },
  };
};

/**
 * The private-endpoint rule for MCP servers: a server whose address, command line or any value
 * names a private network host, or a URL with credentials, means something else on another
 * machine, so it stays on this one and never enters the journal.
 */
export const isPrivateNetworkMcpServer = (config: McpServerConfig): boolean =>
  !portablePolicyValue(replicatedMcpServer(config));

/** A server that never enters the journal: the user kept it here, or its address only works here. */
export const isMachineLocalMcpServer = (config: McpServerConfig): boolean =>
  config.machineOnly === true || isPrivateNetworkMcpServer(config);

/** `mcpServers` as the journal carries it: machine-local servers left out, secrets blanked. */
export const replicatedMcpServers = (servers: McpServers): McpServers =>
  Object.fromEntries(
    Object.entries(servers).flatMap(([name, config]) =>
      isMachineLocalMcpServer(config) ? [] : [[name, replicatedMcpServer(config)] as const],
    ),
  );

/** A text generator whose endpoint names a private network host stays on this machine. */
export const isMachineLocalTextGenerator = (config: TextGeneratorConfig): boolean =>
  !portablePolicyValue({ ...config, apiKey: "" });

/** `textGenerators` as the journal carries it: machine-local generators left out, keys blanked. */
export const replicatedTextGenerators = (
  generators: ServerSettings["textGenerators"],
): ServerSettings["textGenerators"] =>
  Object.fromEntries(
    Object.entries(generators).flatMap(([id, config]) =>
      isMachineLocalTextGenerator(config) ? [] : [[id, { ...config, apiKey: "" }] as const],
    ),
  );

const missingSecret = (variable: {
  readonly value: string;
  readonly sensitive: boolean;
  readonly valueRedacted?: boolean | undefined;
}) => variable.sensitive && variable.value === "" && variable.valueRedacted !== true;

/**
 * The sensitive values a server has nothing stored for on this machine, such as a server another
 * machine shared without its secret. Agents here don't get the server until they are entered.
 */
export const mcpServerMissingSecrets = (config: McpServerConfig): ReadonlyArray<string> => {
  const transport = config.transport;
  if (transport.type === "stdio") {
    return transport.env.filter(missingSecret).map((variable) => variable.name);
  }
  const secret = transport.oauth?.clientSecret;
  return [
    ...transport.headers.filter(missingSecret).map((variable) => variable.name),
    ...(secret !== undefined && missingSecret(secret) ? ["clientSecret"] : []),
  ];
};

/** Signed into every operation; a different tag can never verify, so there is no interop with other replicas. */
const FLEET_REPLICA_TAG = "noli.fleet.replica.v1";
export const FLEET_PROTOCOL = 1;
export const FLEET_MAX_AUTHORS = 1024;
export const FLEET_MAX_PAGE_OPS = 256;
export const FLEET_MAX_PAGE_BYTES = 1024 * 1024;
const MAX_KEY_BYTES = 1024;
/** Sequences stay exact in JavaScript numbers and in SQLite integers. */
const MAX_SEQ = Number.MAX_SAFE_INTEGER;
/** Deep nesting would overflow the recursive canonical encoder; settings never come close. */
const MAX_JSON_DEPTH = 64;

/**
 * Policy, accounts, secrets and usage replicate in this version; skills is a reserved wire name.
 * `fleet.members` carries each machine's statement of whom it shares with, so sharing passes on.
 */
const FLEET_DOMAINS = [
  "fleet.policy",
  "fleet.accounts",
  "fleet.secrets",
  "fleet.usage",
  "fleet.skills",
  "fleet.members",
] as const;
export const FleetDomain = Schema.Literals(FLEET_DOMAINS);
export type FleetDomain = typeof FleetDomain.Type;
export const FLEET_POLICY_DOMAIN: FleetDomain = "fleet.policy";
/** Account records; their credentials travel in `fleet.secrets`. Shared only by explicit grant. */
export const FLEET_ACCOUNTS_DOMAIN: FleetDomain = "fleet.accounts";
/** Sealing keys, sealed credentials, refresh leases and recipient vetoes. Never granted by default. */
export const FLEET_SECRETS_DOMAIN: FleetDomain = "fleet.secrets";
/** Per-turn usage ledger rows, append-only. Shared only by explicit grant. */
export const FLEET_USAGE_DOMAIN: FleetDomain = "fleet.usage";
/** The domains a person shares, each with its own switch per paired machine. */
export const FLEET_ACTIVE_DOMAINS: ReadonlyArray<FleetDomain> = [
  FLEET_POLICY_DOMAIN,
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_SECRETS_DOMAIN,
  FLEET_USAGE_DOMAIN,
];
/**
 * Each machine's signed statement of the machines it shares each domain with. It has no switch:
 * it goes to every paired machine that shares any domain, and only to one that advertised the
 * `members` capability, since older codecs refuse the domain's name.
 */
export const FLEET_MEMBERS_DOMAIN: FleetDomain = "fleet.members";
/** Every domain the journal replicates. */
export const FLEET_REPLICATED_DOMAINS: ReadonlyArray<FleetDomain> = [
  ...FLEET_ACTIVE_DOMAINS,
  FLEET_MEMBERS_DOMAIN,
];

const isFleetDomainName = (value: string): value is FleetDomain =>
  (FLEET_DOMAINS as ReadonlyArray<string>).includes(value);

const utf8 = new TextEncoder();
const utf8ByteLength = (value: string): number => utf8.encode(value).byteLength;

const IDENTIFIER_PATTERN = /^[A-Za-z0-9._-]{1,256}$/;

const FleetIdentifier = Schema.String.check(
  Schema.isPattern(IDENTIFIER_PATTERN, { expected: "a fleet identifier" }),
);
const FleetSeq = Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: MAX_SEQ }));
const FleetDomainKey = Schema.String.check(
  Schema.makeFilter((value: string) => isFleetDomainName(value), { expected: "a fleet domain" }),
);

export const FleetFrontier = Schema.Record(FleetIdentifier, FleetSeq).check(
  Schema.isMaxProperties(FLEET_MAX_AUTHORS),
);
export type FleetFrontier = typeof FleetFrontier.Type;
export const FleetDomainFrontiers = Schema.Record(FleetDomainKey, FleetFrontier);
export type FleetDomainFrontiers = { readonly [Domain in FleetDomain]?: FleetFrontier };
export const FleetDomainAuthors = Schema.Record(
  FleetDomainKey,
  Schema.Array(FleetIdentifier).check(Schema.isMaxLength(FLEET_MAX_AUTHORS), Schema.isUnique()),
);
export type FleetDomainAuthors = { readonly [Domain in FleetDomain]?: ReadonlyArray<string> };

/** Thrown for a value canonical JSON cannot represent; signing and sizing both refuse it. */
export class FleetCanonicalJsonError extends Schema.TaggedError<FleetCanonicalJsonError>()(
  "FleetCanonicalJsonError",
  { reason: Schema.String },
) {}

// UTF-8 byte order equals code point order; JavaScript's default sort compares UTF-16 units.
const compareCodePoints = (left: string, right: string): number => {
  let leftIndex = 0;
  let rightIndex = 0;
  while (leftIndex < left.length && rightIndex < right.length) {
    const a = left.codePointAt(leftIndex)!;
    const b = right.codePointAt(rightIndex)!;
    if (a !== b) return a - b;
    leftIndex += a > 0xffff ? 2 : 1;
    rightIndex += b > 0xffff ? 2 : 1;
  }
  return left.length - leftIndex - (right.length - rightIndex);
};

const LONE_SURROGATE = /\p{Surrogate}/u;

const encodeCanonical = (value: unknown, depth: number): string => {
  if (depth > MAX_JSON_DEPTH) {
    throw new FleetCanonicalJsonError({ reason: "JSON nesting is too deep." });
  }
  if (value === null) return "null";
  switch (typeof value) {
    case "boolean":
      return value ? "true" : "false";
    case "number":
      if (!Number.isSafeInteger(value)) {
        throw new FleetCanonicalJsonError({ reason: "Only safe integers are allowed." });
      }
      return Object.is(value, -0) ? "0" : String(value);
    case "string":
      if (LONE_SURROGATE.test(value)) {
        throw new FleetCanonicalJsonError({ reason: "Strings must be valid Unicode." });
      }
      return JSON.stringify(value);
    case "object": {
      if (Array.isArray(value)) {
        return `[${value.map((item) => encodeCanonical(item, depth + 1)).join(",")}]`;
      }
      const prototype = Object.getPrototypeOf(value);
      if (prototype !== Object.prototype && prototype !== null) {
        throw new FleetCanonicalJsonError({ reason: "Only plain objects are allowed." });
      }
      const record = value as Record<string, unknown>;
      const keys = Object.keys(record).sort(compareCodePoints);
      return `{${keys
        .map((key) => {
          if (record[key] === undefined) {
            throw new FleetCanonicalJsonError({ reason: "Undefined is not a JSON value." });
          }
          return `${encodeCanonical(key, depth + 1)}:${encodeCanonical(record[key], depth + 1)}`;
        })
        .join(",")}}`;
    }
    default:
      throw new FleetCanonicalJsonError({ reason: `${typeof value} is not a JSON value.` });
  }
};

/**
 * The one encoding every signed or sized fleet value uses: object keys sorted by UTF-8 bytes at
 * every depth, safe integers only, no whitespace. Throws `FleetCanonicalJsonError` otherwise.
 */
export const canonicalJson = (value: unknown): string => encodeCanonical(value, 0);

const isCanonicalJsonValue = (value: unknown): boolean => {
  try {
    canonicalJson(value);
    return true;
  } catch {
    return false;
  }
};

const CanonicalJson = Schema.Json.check(
  Schema.makeFilter((value) => isCanonicalJsonValue(value), {
    expected: "JSON with safe integers only",
  }),
);

export const FleetOpId = Schema.Struct({ author: FleetIdentifier, seq: FleetSeq });
export type FleetOpId = typeof FleetOpId.Type;

/** Standard base64 with padding of a 64-byte Ed25519 signature. */
const FleetSignature = Schema.String.check(Schema.isPattern(/^[A-Za-z0-9+/]{86}==$/));

const FleetKey = Schema.String.check(
  Schema.makeFilter((value: string) => value.length > 0 && utf8ByteLength(value) <= MAX_KEY_BYTES, {
    expected: `a key of 1 to ${MAX_KEY_BYTES} bytes`,
  }),
);

const UnsignedFields = {
  id: FleetOpId,
  group: FleetIdentifier,
  domain: FleetDomain,
  key: FleetKey,
  payload: CanonicalJson,
  context: FleetFrontier,
};

// An author's own context entry names its previous operation, so it is always below its own seq.
const ownContextBelowSeq = Schema.makeFilter(
  (op: { readonly id: FleetOpId; readonly context: FleetFrontier }) =>
    (op.context[op.id.author] ?? 0) < op.id.seq,
  { expected: "a context entry for its own author below its sequence" },
);

export const FleetUnsignedOperation = Schema.Struct(UnsignedFields).check(ownContextBelowSeq);
export type FleetUnsignedOperation = typeof FleetUnsignedOperation.Type;

export const FleetOperation = Schema.Struct({
  ...UnsignedFields,
  signature: FleetSignature,
}).check(ownContextBelowSeq);
export type FleetOperation = typeof FleetOperation.Type;

/** The exact bytes an operation's signature covers: the 7-element tagged tuple, canonically encoded. */
export const fleetSignableBytes = (op: FleetUnsignedOperation): Uint8Array =>
  utf8.encode(
    canonicalJson([
      FLEET_REPLICA_TAG,
      { author: op.id.author, seq: op.id.seq },
      op.group,
      op.domain,
      op.key,
      op.payload,
      op.context,
    ]),
  );

export const fleetEncodedLength = (op: FleetOperation): number => utf8ByteLength(canonicalJson(op));

/** Per domain, a page holds at most 256 operations and 1 MiB as a JSON array. */
export const fleetPageWithinLimits = (operations: ReadonlyArray<FleetOperation>): boolean => {
  const sizes = new Map<FleetDomain, { count: number; bytes: number }>();
  for (const op of operations) {
    const size = sizes.get(op.domain) ?? { count: 0, bytes: 2 };
    size.bytes += fleetEncodedLength(op) + (size.count > 0 ? 1 : 0);
    size.count += 1;
    if (size.count > FLEET_MAX_PAGE_OPS || size.bytes > FLEET_MAX_PAGE_BYTES) return false;
    sizes.set(op.domain, size);
  }
  return true;
};

export const FleetEnvelope = Schema.Struct({
  protocol: Schema.Literal(FLEET_PROTOCOL),
  group: FleetIdentifier,
  sender: FleetIdentifier,
  frontier: FleetDomainFrontiers,
  /** Original authors the sender accepts per offered domain; authenticated by the transport. */
  authors: FleetDomainAuthors,
  operations: Schema.Array(FleetOperation),
  more: Schema.Boolean,
}).check(
  Schema.makeFilter(
    (envelope) => {
      const offered = Object.keys(envelope.frontier).sort();
      const authors = Object.keys(envelope.authors).sort();
      return offered.length === authors.length && offered.every((key, i) => key === authors[i]);
    },
    { expected: "the same domains in frontier and authors" },
  ),
  Schema.makeFilter((envelope) => fleetPageWithinLimits(envelope.operations), {
    expected: `at most ${FLEET_MAX_PAGE_OPS} operations and ${FLEET_MAX_PAGE_BYTES} bytes per domain`,
  }),
);
export type FleetEnvelope = typeof FleetEnvelope.Type;

const PROFILE_PATTERN = /^(?:fleet|machine:[A-Za-z0-9._-]{1,256})$/;
/** `fleet`, or `machine:<author>` for a value one machine applies. */
const FleetPolicyProfile = Schema.String.check(Schema.isPattern(PROFILE_PATTERN));
export const isFleetPolicyProfile = (value: string): boolean => PROFILE_PATTERN.test(value);

export const FleetDesiredValue = Schema.Union([
  Schema.Struct({ mode: Schema.Literal("set"), value: CanonicalJson }),
  Schema.Struct({ mode: Schema.Literal("default") }),
  Schema.Struct({ mode: Schema.Literal("inherit") }),
]);
export type FleetDesiredValue = typeof FleetDesiredValue.Type;

export const FleetPolicyValue = Schema.Struct({
  profile: FleetPolicyProfile,
  desired: FleetDesiredValue,
});
export type FleetPolicyValue = typeof FleetPolicyValue.Type;

/** Concurrent heads for one field; they stay until a user picks one, never resolved by last writer. */
export const FleetPolicyConflict = Schema.Struct({
  profile: FleetPolicyProfile,
  field: Schema.String,
  candidates: Schema.Array(FleetOperation),
});
export type FleetPolicyConflict = typeof FleetPolicyConflict.Type;

/** The most machines one target set leaves out; a fleet never comes close. */
export const FLEET_MAX_TARGET_EXCLUSIONS = 64;

const FleetTargetExclusions = Schema.Array(FleetIdentifier).check(
  Schema.isMaxLength(FLEET_MAX_TARGET_EXCLUSIONS),
);

/**
 * `/targets/<setting>` in the fleet profile: the machines, by fleet author, that skip the fleet's
 * value for that setting. Sorted and unique, so two machines choosing the same set agree.
 */
export const FleetTargetsValue = Schema.Struct({
  except: FleetTargetExclusions.check(
    Schema.makeFilter(
      (except) => except.every((author, index) => index === 0 || except[index - 1]! < author),
      { expected: "machines sorted without repeats" },
    ),
  ),
});
export type FleetTargetsValue = typeof FleetTargetsValue.Type;

// Version 1 codecs refuse unknown properties at every depth.
const closed = { onExcessProperty: "error" } as const;
export const decodeFleetOperation = Schema.decodeUnknownExit(FleetOperation, closed);
export const decodeFleetEnvelope = Schema.decodeUnknownExit(FleetEnvelope, closed);
export const decodeFleetPolicyValue = Schema.decodeUnknownExit(FleetPolicyValue, closed);
export const decodeFleetTargetsValue = Schema.decodeUnknownExit(FleetTargetsValue, closed);

const UsageText = Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(256));
const UsageCount = Schema.NullOr(
  Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_SEQ })),
);
const UsageMillis = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_SEQ }));

/**
 * One `fleet.usage` operation, keyed `turn.<turnId>`: a ledger row as its origin pinned it, never
 * repriced. Ids and counters only, no prompts, replies or credentials. Costs are integer micros
 * because the journal signs integers only. The origin is the operation's author.
 */
export const FleetUsageValue = Schema.Struct({
  turnId: UsageText,
  threadId: UsageText,
  runId: UsageText,
  projectId: Schema.NullOr(UsageText),
  accountId: Schema.NullOr(UsageText),
  driver: Schema.NullOr(UsageText),
  providerInstanceId: UsageText,
  model: UsageText,
  models: Schema.NullOr(Schema.Array(UsageText).check(Schema.isMaxLength(32))),
  status: UsageText,
  startedAtMs: Schema.NullOr(UsageMillis),
  finishedAtMs: UsageMillis,
  tokens: Schema.Struct({
    uncachedInput: UsageCount,
    cachedInput: UsageCount,
    cacheWrite: UsageCount,
    output: UsageCount,
    reasoning: UsageCount,
  }),
  usageStatus: Schema.Literals(["complete", "partial", "unavailable"]),
  reportedCostMicros: UsageCount,
  reportedCurrency: Schema.NullOr(UsageText),
  costMicros: UsageCount,
  costPartial: Schema.Boolean,
  priceCardId: Schema.NullOr(UsageText),
  costKind: Schema.NullOr(Schema.Literals(["subscription_equiv", "api_estimate"])),
});
export type FleetUsageValue = typeof FleetUsageValue.Type;
export const decodeFleetUsageValue = Schema.decodeUnknownExit(FleetUsageValue, closed);

const FLEET_USAGE_KEY_PREFIX = "turn.";
export const fleetUsageKey = (turnId: string) => `${FLEET_USAGE_KEY_PREFIX}${turnId}`;

/** The value of a `fleet.usage` operation, or undefined when its key does not name its turn. */
export const fleetUsageValueOf = (
  op: Pick<FleetOperation, "key" | "payload">,
): FleetUsageValue | undefined => {
  const value = decodeFleetUsageValue(op.payload);
  return Exit.isSuccess(value) && op.key === fleetUsageKey(value.value.turnId)
    ? value.value
    : undefined;
};

/** The ingress-only route a paired server answers for a controller holding `control_fleet_sync`. */
export const FLEET_REPLICA_PATH = "/api/mesh/replica";
/** The group two machines adopt when neither belongs to one yet. */
export const FLEET_DEFAULT_GROUP = "fleet.paired.v1";
/** One page per replicated domain plus room for the frame around it, checked before decoding. */
export const FLEET_REPLICA_MAX_BODY_BYTES =
  (FLEET_REPLICATED_DOMAINS.length + 1) * FLEET_MAX_PAGE_BYTES;

/** The one key of a `fleet.members` operation; each author's latest statement replaces the last. */
export const FLEET_MEMBERS_KEY = "statement";
/** The longest machine name a statement carries; it is only shown. */
export const FLEET_MEMBER_NAME_MAX = 256;
/** The most machines one statement names; no machine pairs with nearly this many. */
export const FLEET_MEMBERS_MAX = 256;

/**
 * A machine the author shares with directly: its raw Ed25519 fleet key in standard base64, the
 * name the author knows it by, and the domains the author grants it. Domains are open strings, so
 * a newer machine naming a domain this version lacks is still read; unknown ones are ignored.
 */
export const FleetMembersEntry = Schema.Struct({
  publicKey: Schema.String.check(Schema.isPattern(/^[A-Za-z0-9+/]{43}=$/)),
  name: Schema.String.check(Schema.isMaxLength(FLEET_MEMBER_NAME_MAX)),
  domains: Schema.Array(Schema.String.check(Schema.isMaxLength(64))).check(
    Schema.isMinLength(1),
    Schema.isMaxLength(16),
    Schema.isUnique(),
  ),
});
export type FleetMembersEntry = typeof FleetMembersEntry.Type;

/**
 * A `fleet.members` payload: the machines the author pairs with and the gated capabilities it
 * understands, so machines that reach it only through others know what it can take. `machine` is
 * the icon the author shows for itself, written only once every machine holding statements
 * advertised `members.machine`. It is an open string, so a kind this version lacks is still read.
 */
export const FleetMembersStatement = Schema.Struct({
  members: Schema.Array(FleetMembersEntry).check(Schema.isMaxLength(FLEET_MEMBERS_MAX)),
  capabilities: Schema.Array(Schema.String.check(Schema.isMaxLength(64))).check(
    Schema.isMaxLength(64),
    Schema.isUnique(),
  ),
  machine: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(64))),
});
export type FleetMembersStatement = typeof FleetMembersStatement.Type;
const decodeFleetMembersStatement = Schema.decodeUnknownExit(FleetMembersStatement, closed);

/** The statement of a `fleet.members` operation, or undefined when it is not one. */
export const fleetMembersStatementOf = (
  op: Pick<FleetOperation, "domain" | "key" | "payload">,
): FleetMembersStatement | undefined => {
  if (op.domain !== FLEET_MEMBERS_DOMAIN || op.key !== FLEET_MEMBERS_KEY) return undefined;
  const value = decodeFleetMembersStatement(op.payload);
  return Exit.isSuccess(value) ? value.value : undefined;
};

/** A machine's raw Ed25519 fleet key in standard base64, and the group it belongs to, if any. */
export const FleetBootstrap = Schema.Struct({
  publicKey: Schema.String.check(Schema.isPattern(/^[A-Za-z0-9+/]{43}=$/)),
  group: Schema.NullOr(FleetIdentifier),
});
export type FleetBootstrap = typeof FleetBootstrap.Type;

const FleetWatch = Schema.Struct({
  revision: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_SEQ })),
});

/**
 * Operations an older machine would mishandle: written only once every member holding the domain
 * advertised the capability, and never sent to a peer that did not.
 */
export const FLEET_GATED_CAPABILITIES = [
  "targets",
  "client",
  "accounts.endpoint",
  "accounts.endpoint.windows",
  "usage",
  "members",
  "usage.readings",
  "members.machine",
] as const;
export const FleetGatedCapability = Schema.Literals(FLEET_GATED_CAPABILITIES);
export type FleetGatedCapability = typeof FleetGatedCapability.Type;

/** The capabilities a peer must have advertised to receive this operation. */
export const fleetOperationCapabilities = (
  op: Pick<FleetOperation, "domain" | "key" | "payload">,
): ReadonlyArray<FleetGatedCapability> => {
  if (op.domain === FLEET_POLICY_DOMAIN) {
    if (op.key.startsWith("/targets/client/")) return ["targets", "client"];
    if (op.key.startsWith("/targets/")) return ["targets"];
    if (op.key.startsWith("/client/")) return ["client"];
    return [];
  }
  if (op.domain === FLEET_USAGE_DOMAIN) return ["usage"];
  if (op.domain === FLEET_MEMBERS_DOMAIN) {
    const payload = op.payload as { readonly machine?: unknown } | null;
    return typeof payload === "object" && payload !== null && Object.hasOwn(payload, "machine")
      ? ["members", "members.machine"]
      : ["members"];
  }
  if (op.domain !== FLEET_ACCOUNTS_DOMAIN) return [];
  // Journal operations were validated on the way in: an accounts payload is an upsert or a withdrawal.
  const payload = op.payload as {
    readonly op?: unknown;
    readonly account?: { readonly endpoint?: unknown } | null;
  };
  if (
    payload.op !== "upsert" ||
    typeof payload.account !== "object" ||
    payload.account === null ||
    !Object.hasOwn(payload.account, "endpoint")
  ) {
    return [];
  }
  const { endpoint } = payload.account;
  return typeof endpoint === "object" &&
    endpoint !== null &&
    Object.hasOwn(endpoint, "contextWindows")
    ? ["accounts.endpoint", "accounts.endpoint.windows"]
    : ["accounts.endpoint"];
};

/** How an account's usage reader last fared: it read, was refused, or cannot read at all. */
export const FleetUsageReadingStatus = Schema.Literals([
  "ok",
  "failed",
  "unsupported",
  "needs_sign_in",
  "incapable",
]);
export type FleetUsageReadingStatus = typeof FleetUsageReadingStatus.Type;

const FleetReadingTime = Schema.Int.check(
  Schema.isBetween({ minimum: 0, maximum: Number.MAX_SAFE_INTEGER }),
);
const FleetDemandSeq = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_SEQ }));

/**
 * One fleet account's usage limits as its machines share them, outside the journal: one record
 * per account, replaced as it changes. Each part merges on its own, so a later failure never
 * hides an earlier success: the reader claim by epoch, the observation and the attempt by their
 * author's clock then author, and demand and its answers by each asking machine's highest number.
 */
export const FleetUsageReading = Schema.Struct({
  accountId: FleetIdentifier,
  /** The machine that reads the account, once one took it over; until then its lease holder. */
  reader: Schema.optionalKey(Schema.Struct({ holder: FleetIdentifier, epoch: FleetSeq })),
  /** The last reading made. */
  observation: Schema.optionalKey(
    Schema.Struct({
      author: FleetIdentifier,
      at: FleetReadingTime,
      limits: ServerProviderUsageLimits,
      label: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(256))),
    }),
  ),
  /** The reader's latest attempt, read or not: its liveness and the reason it could not read. */
  attempt: Schema.optionalKey(
    Schema.Struct({
      author: FleetIdentifier,
      at: FleetReadingTime,
      status: FleetUsageReadingStatus,
    }),
  ),
  /** Machines asking for a fresher reading; `urgent` is the highest demand that skips the wait. */
  demand: Schema.optionalKey(
    Schema.Record(FleetIdentifier, Schema.Struct({ seq: FleetDemandSeq, urgent: FleetDemandSeq })),
  ),
  /** Each asking machine's highest demand a reading has answered. */
  answered: Schema.optionalKey(Schema.Record(FleetIdentifier, FleetDemandSeq)),
});
export type FleetUsageReading = typeof FleetUsageReading.Type;

export const FLEET_MAX_READINGS = 256;

/** Each side's version of every account it shares, and the readings whose version differs. */
const FleetReadings = Schema.Struct({
  versions: Schema.Record(FleetIdentifier, Schema.String.check(Schema.isMaxLength(4096))),
  records: Schema.Array(FleetUsageReading).check(Schema.isMaxLength(FLEET_MAX_READINGS)),
});
export type FleetReadings = typeof FleetReadings.Type;

/** One frame per request; the single key names it. */
export const FleetReplicaRequest = Schema.Union([
  Schema.Struct({ bootstrap: FleetBootstrap }),
  /** `gated` is sent only to a server whose answer advertised capabilities; older servers refuse it. */
  Schema.Struct({
    policy_capabilities: Schema.Literal(1),
    gated: Schema.optional(Schema.Array(Schema.String)),
  }),
  Schema.Struct({ envelope: FleetEnvelope }),
  /** Answered once the server's journal changed past `revision`, or unchanged after a while. */
  Schema.Struct({ watch: FleetWatch }),
  /** Sent only to a peer that advertised `usage.readings`. */
  Schema.Struct({ readings: FleetReadings }),
]);
export type FleetReplicaRequest = typeof FleetReplicaRequest.Type;

export const FleetRefusal = Schema.Literals([
  "not_member",
  "key_changed",
  "group_mismatch",
  "invalid",
  "recovering",
]);
export type FleetRefusal = typeof FleetRefusal.Type;

export const FleetReplicaResponse = Schema.Union([
  Schema.Struct({ bootstrap: FleetBootstrap }),
  /** The capabilities this server understands, from `FLEET_GATED_CAPABILITIES`; empty before them. */
  Schema.Struct({ policy_capabilities: Schema.Literal(1), gated: Schema.Array(Schema.String) }),
  Schema.Struct({ envelope: FleetEnvelope }),
  Schema.Struct({ watch: FleetWatch }),
  Schema.Struct({ readings: FleetReadings }),
  Schema.Struct({ refused: FleetRefusal }),
]);
export type FleetReplicaResponse = typeof FleetReplicaResponse.Type;

export const decodeFleetReplicaRequestJson = Schema.decodeUnknownExit(
  Schema.fromJsonString(FleetReplicaRequest),
  closed,
);
export const decodeFleetReplicaResponseJson = Schema.decodeUnknownExit(
  Schema.fromJsonString(FleetReplicaResponse),
  closed,
);

/** Why a peer is not replicating, beyond the server's own refusals. */
export const FleetPeerProblem = Schema.Literals([
  ...FleetRefusal.literals,
  "not_allowed",
  "probe_failed",
  "unreachable",
]);
export type FleetPeerProblem = typeof FleetPeerProblem.Type;

const EXCLUDING_PROBLEMS: Partial<Record<FleetPeerProblem, true>> = {
  not_allowed: true,
  probe_failed: true,
  group_mismatch: true,
  key_changed: true,
};
/** Peers that refused this machine, or failed the capability probe, are not fleet members. */
export const fleetPeerProblemExcludes = (problem: FleetPeerProblem): boolean =>
  EXCLUDING_PROBLEMS[problem] === true;

export const FleetPeerStatus = Schema.Struct({
  /** `server.<instanceId>` for a server this machine dials, `controller.<id>` for one that dials it. */
  transport: Schema.String,
  direction: Schema.Literals(["server", "controller"]),
  name: Schema.String,
  /** The peer's fleet author once its key is pinned. */
  author: Schema.NullOr(Schema.String),
  problem: Schema.NullOr(FleetPeerProblem),
  /** While `key_changed`: the author of the key waiting for approval, so approving names it. */
  pendingAuthor: Schema.optional(Schema.String),
  lastExchangeMs: Schema.NullOr(Schema.Number),
  /**
   * The domains this machine shares that the peer shares back, as of the last exchange. Absent
   * while unknown: before a first exchange, or from an older server.
   */
  offers: Schema.optional(Schema.Array(FleetDomain)),
  /**
   * Machines whose accounts the peer holds that reach this machine neither directly nor passed on:
   * one side runs an older version, or this machine keeps that machine out itself.
   */
  unpairedAccountSources: Schema.optional(Schema.Number),
});
export type FleetPeerStatus = typeof FleetPeerStatus.Type;

/** A machine this one is not paired with, whose sharing reaches it through a paired one. */
export const FleetRelayedPeer = Schema.Struct({
  author: Schema.String,
  /** As the machine that vouched for it names it. */
  name: Schema.String,
  /** The transport of the paired machine it reaches this one through. */
  via: Schema.String,
  domains: Schema.Array(FleetDomain),
  /** The icon it shows for itself, once its statement named one. */
  machine: ForwardCompatibleOptional(EnvironmentMachineKind),
});
export type FleetRelayedPeer = typeof FleetRelayedPeer.Type;

export const FleetSyncStatus = Schema.Struct({
  /** Null while this machine has never joined a fleet. */
  group: Schema.NullOr(Schema.String),
  /** This machine lost its journal and signs nothing until peers return its history. */
  recovering: Schema.Boolean,
  peers: Schema.Array(FleetPeerStatus),
  /** Machines whose sharing reaches this one only through paired machines; absent from older servers. */
  relayed: Schema.optional(Schema.Array(FleetRelayedPeer)),
});
export type FleetSyncStatus = typeof FleetSyncStatus.Type;

export const FleetDomainGrant = Schema.Struct({
  transport: Schema.String,
  domain: FleetDomain,
  granted: Schema.Boolean,
});
export type FleetDomainGrant = typeof FleetDomainGrant.Type;

export const FleetConflictCandidate = Schema.Struct({
  author: Schema.String,
  seq: Schema.Number,
  /** The machine that chose it; null for this machine. */
  machine: Schema.NullOr(Schema.String),
  desired: FleetDesiredValue,
});
export type FleetConflictCandidate = typeof FleetConflictCandidate.Type;

export const FleetConflictView = Schema.Struct({
  /** `fleet`, or `machine` for this machine's own profile. */
  scope: Schema.Literals(["fleet", "machine"]),
  /** The setting's name, such as `branchNamePrefix`, or `targets/branchNamePrefix` for its machines. */
  setting: Schema.String,
  candidates: Schema.Array(FleetConflictCandidate),
});
export type FleetConflictView = typeof FleetConflictView.Type;

/** Everything Settings shows about fleet sync, pushed whole on each change; it stays small. */
export const FleetView = Schema.Struct({
  status: FleetSyncStatus,
  /** Per peer transport and domain; a peer with no row yet is offered the default grants. */
  grants: Schema.Array(FleetDomainGrant),
  conflicts: Schema.Array(FleetConflictView),
  /** Replicated settings this machine keeps for itself instead of the fleet's value. */
  machineSettings: Schema.Array(Schema.String),
  /** This machine's fleet author, as `targets` and `overrides` name machines. */
  author: Schema.optional(Schema.String),
  /** Settings whose fleet value skips some machines; every other fleet value applies everywhere. */
  targets: Schema.optional(
    Schema.Array(Schema.Struct({ setting: Schema.String, except: Schema.Array(Schema.String) })),
  ),
  /** Replicated settings machines keep for themselves, this one included. */
  overrides: Schema.optional(
    Schema.Array(Schema.Struct({ setting: Schema.String, machines: Schema.Array(Schema.String) })),
  ),
  /** Settings the fleet agrees on a value for. */
  fleetSettings: Schema.optional(Schema.Array(Schema.String)),
  /** The gated policy paths this machine may author now. */
  capabilities: Schema.optional(Schema.Struct({ targets: Schema.Boolean, client: Schema.Boolean })),
  /**
   * The client settings the fleet sets for this machine, decoded from the journal; no value means
   * the default. A client that keeps its own value for one ignores it.
   */
  clientSettings: Schema.optional(
    Schema.Array(Schema.Struct({ setting: Schema.String, value: Schema.optionalKey(Schema.Json) })),
  ),
});
export type FleetView = typeof FleetView.Type;

/** Whether this machine may author a gated policy path now; an older server's view says no. */
export const fleetViewCapable = (view: FleetView, capability: "targets" | "client"): boolean =>
  view.capabilities?.[capability] === true;

/** Where the value a setting shows on this machine comes from. */
export type FleetSettingProvenance =
  | "default"
  | "local-file"
  | "fleet"
  | "not-applied"
  | "override"
  | "conflict"
  | "managed";

/**
 * Computed from the view, never stored. `managed` is whether a managed policy locks the setting;
 * `changed` is whether the value shown differs from the default, which tells this machine's own
 * file value from the default when no fleet layer applies.
 */
export const fleetSettingProvenance = (
  view: FleetView,
  setting: string,
  here: { readonly managed: boolean; readonly changed: boolean },
): FleetSettingProvenance => {
  if (here.managed) return "managed";
  const conflicted = (scope: "fleet" | "machine", name: string) =>
    view.conflicts.some((conflict) => conflict.scope === scope && conflict.setting === name);
  if (conflicted("machine", setting)) return "conflict";
  if (view.machineSettings.includes(setting)) return "override";
  const author = view.author;
  if (
    author !== undefined &&
    view.targets?.some((target) => target.setting === setting && target.except.includes(author))
  ) {
    return "not-applied";
  }
  if (conflicted("fleet", setting) || conflicted("fleet", `targets/${setting}`)) return "conflict";
  if (view.fleetSettings?.includes(setting) === true) return "fleet";
  return here.changed ? "local-file" : "default";
};

export const FleetSetGrantInput = Schema.Struct({
  transport: Schema.String,
  domain: FleetDomain,
  granted: Schema.Boolean,
});
export type FleetSetGrantInput = typeof FleetSetGrantInput.Type;

export const FleetResolveConflictInput = Schema.Struct({
  scope: Schema.Literals(["fleet", "machine"]),
  setting: Schema.String,
  author: Schema.String,
  seq: Schema.Number,
});
export type FleetResolveConflictInput = typeof FleetResolveConflictInput.Type;

export const FleetApproveKeyInput = Schema.Struct({
  transport: Schema.String,
  /** The waiting key's author the approver was shown; a different key waiting now is refused. */
  pendingAuthor: Schema.optional(Schema.String),
});

/**
 * The Mesh machine a fleet transport reaches. A machine paired both ways is reached as
 * `server.<id>` and `controller.<id>`; both name one machine with one key and one set of grants.
 */
export const fleetMachineIdOf = (transport: string): string | undefined => {
  for (const prefix of ["server.", "controller."]) {
    if (transport.startsWith(prefix) && transport.length > prefix.length) {
      return transport.slice(prefix.length);
    }
  }
  return undefined;
};

/** Every transport that can reach the machine `transport` reaches, itself included. */
export const fleetMachineTransports = (transport: string): ReadonlyArray<string> => {
  const machine = fleetMachineIdOf(transport);
  return machine === undefined ? [transport] : [`server.${machine}`, `controller.${machine}`];
};

export const FleetSetScopeInput = Schema.Struct({
  setting: Schema.Literals(FLEET_PORTABLE_SETTINGS),
  scope: Schema.Literals(["fleet", "machine"]),
});
export type FleetSetScopeInput = typeof FleetSetScopeInput.Type;

/** A replicated setting by name, or a client setting as `client/<name>`. */
const FleetTargetSetting = Schema.Union([
  Schema.Literals(FLEET_PORTABLE_SETTINGS),
  Schema.Literals(FLEET_PORTABLE_CLIENT_SETTINGS.map(fleetClientSettingName)),
]);

/** The machines, by fleet author, that skip the fleet's value for `setting`; empty for every machine. */
export const FleetSetTargetsInput = Schema.Struct({
  setting: FleetTargetSetting,
  except: FleetTargetExclusions,
});
export type FleetSetTargetsInput = typeof FleetSetTargetsInput.Type;

/**
 * Client settings shared from this client: each goes to the fleet, or to this machine's own
 * profile where it keeps its own value or the fleet's skips it. No value means the default.
 */
export const FleetSetClientSettingsInput = Schema.Struct({
  edits: Schema.Array(
    Schema.Struct({
      setting: Schema.Literals(FLEET_PORTABLE_CLIENT_SETTINGS),
      value: Schema.optionalKey(Schema.Json),
    }),
  ).check(Schema.isMaxLength(FLEET_PORTABLE_CLIENT_SETTINGS.length)),
});
export type FleetSetClientSettingsInput = typeof FleetSetClientSettingsInput.Type;

export class FleetRpcError extends Schema.TaggedError<FleetRpcError>()(
  "FleetRpcError",
  {
    reason: Schema.Literals(["not_member", "unknown_peer", "invalid", "recovering", "storage"]),
    /** With `invalid`: a member holding the domain has not advertised this capability yet. */
    capability: Schema.optional(FleetGatedCapability),
  },
  { httpApiStatus: 409 },
) {
  override get message(): string {
    switch (this.reason) {
      case "not_member":
        return "That machine is not syncing with this one.";
      case "unknown_peer":
        return "That machine has no changed key to approve.";
      case "recovering":
        return "This machine is recovering its fleet history from its peers; try again shortly.";
      case "storage":
        return "The fleet journal could not be read or written.";
      default:
        return this.capability === undefined
          ? "That fleet change is not valid."
          : "A paired machine needs updating before this can be shared.";
    }
  }
}
