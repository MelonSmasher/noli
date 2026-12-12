import * as NodeNet from "node:net";

import {
  type FleetDesiredValue,
  type FleetOperation,
  FLEET_POLICY_DOMAIN,
  ServerSettings,
  decodeFleetPolicyValue,
  isFleetPolicyProfile,
} from "@noli/contracts";
import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

type SettingName = keyof typeof ServerSettings.fields;

/**
 * Settings that mean the same on every machine. Every other known setting is local-only: paths,
 * anything keyed by project, credentials and secret sources, proxies, headers and endpoints,
 * grants and approvals, and machine identity and hardware never enter the journal.
 */
export const PORTABLE_POLICY_FIELDS: ReadonlySet<SettingName> = new Set<SettingName>([
  "defaultModelSelection",
  "fallbackModelSelection",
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
  "idleCompaction",
  "defaultRuntimeMode",
  "defaultThreadEnvMode",
  "newWorktreesStartFromOrigin",
  "reviewGuidesEnabled",
  "reviewGuideInstructions",
  "usageModelAliases",
]);

const MODEL_SELECTION_FIELDS: ReadonlySet<SettingName> = new Set<SettingName>([
  "defaultModelSelection",
  "fallbackModelSelection",
  "textGenerationModelSelection",
  "sourceControlWriterModelSelection",
  "reviewGuideModelSelection",
  "speechPostProcessingModelSelection",
]);

const MAX_POINTER_PARTS = 3;
const MAX_POINTER_PART_BYTES = 512;

/** RFC 6901 parts of `/a/b~1c`; `undefined` unless 1 to 3 non-empty parts of at most 512 bytes. */
export const parsePolicyPointer = (field: string): ReadonlyArray<string> | undefined => {
  if (!field.startsWith("/")) return undefined;
  const parts = field
    .slice(1)
    .split("/")
    .map((part) => part.replaceAll("~1", "/").replaceAll("~0", "~"));
  return parts.length <= MAX_POINTER_PARTS &&
    parts.every((part) => part.length > 0 && Buffer.byteLength(part) <= MAX_POINTER_PART_BYTES)
    ? parts
    : undefined;
};

export const encodePolicyPointer = (parts: ReadonlyArray<string>): string =>
  `/${parts.map((part) => part.replaceAll("~", "~0").replaceAll("/", "~1")).join("/")}`;

const isSettingName = (name: string): name is SettingName =>
  Object.hasOwn(ServerSettings.fields, name);

export type PolicyFieldClass = "portable" | "local_only" | "unknown";

/**
 * `unknown` is a well-formed canonical pointer this version does not know, such as a setting a
 * newer machine added: its operations are kept and forwarded, never applied or authored here.
 * `undefined` is a malformed or non-canonical pointer.
 */
export const policyFieldClass = (field: string): PolicyFieldClass | undefined => {
  const parts = parsePolicyPointer(field);
  if (parts === undefined || encodePolicyPointer(parts) !== field) return undefined;
  const [name] = parts;
  if (parts.length === 1 && name !== undefined && isSettingName(name)) {
    return PORTABLE_POLICY_FIELDS.has(name) ? "portable" : "local_only";
  }
  return "unknown";
};

const PORTABLE_URL_PROTOCOLS = new Set(["http:", "https:", "socks5:", "socks5h:"]);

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
  const host = url.hostname.replace(/\.$/, "").replace(/^\[|\]$/g, "");
  if (host === "") return false;
  const version = NodeNet.isIP(host);
  if (version === 4) return portableIpv4(host);
  if (version === 6) return portableIpv6(host);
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

type SettingCodec = Schema.Codec<unknown, unknown>;

const portableCodecs = new Map(
  [...PORTABLE_POLICY_FIELDS].map((name) => {
    const codec = ServerSettings.fields[name] as SettingCodec;
    return [
      name,
      { decode: Schema.decodeUnknownExit(codec), encode: Schema.encodeUnknownExit(codec) },
    ];
  }),
);

const settingValueValid = (name: SettingName, value: unknown): boolean => {
  const codec = portableCodecs.get(name);
  return codec !== undefined && Exit.isSuccess(codec.decode(value));
};

/** A portable setting's value as the journal carries it; `undefined` when it has no JSON form. */
export const encodePolicySetting = (field: string, value: unknown): unknown => {
  const encoded = portableCodecs.get(field.slice(1) as SettingName)?.encode(value);
  return encoded !== undefined && Exit.isSuccess(encoded) ? encoded.value : undefined;
};

/** A replicated value as this machine's setting; `undefined` when it does not decode here. */
export const decodePolicySetting = (
  field: string,
  value: unknown,
): { readonly value: unknown } | undefined => {
  const decoded = portableCodecs.get(field.slice(1) as SettingName)?.decode(value);
  return decoded !== undefined && Exit.isSuccess(decoded) ? { value: decoded.value } : undefined;
};

/**
 * The replicated shape check for one policy operation. A known field must be portable, canonical
 * and decode as its setting; an unknown field is checked for profile and portability only.
 */
export const validPolicyOperation = (
  op: Pick<FleetOperation, "domain" | "key" | "payload">,
): boolean => {
  if (op.domain !== FLEET_POLICY_DOMAIN) return false;
  const value = decodeFleetPolicyValue(op.payload);
  if (Exit.isFailure(value) || !isFleetPolicyProfile(value.value.profile)) return false;
  const desired = value.value.desired;
  if (desired.mode === "set" && !portablePolicyValue(desired.value)) return false;
  const fieldClass = policyFieldClass(op.key);
  if (fieldClass === "unknown") return true;
  if (fieldClass !== "portable") return false;
  return desired.mode !== "set" || settingValueValid(op.key.slice(1) as SettingName, desired.value);
};

/** Instance ids a portable value names: model selections, favorites and per-instance preferences. */
const policyInstanceIds = (field: string, value: unknown): ReadonlyArray<string> => {
  const name = field.slice(1) as SettingName;
  if (typeof value !== "object" || value === null) return [];
  if (MODEL_SELECTION_FIELDS.has(name) && !Array.isArray(value)) {
    const id =
      "instanceId" in value ? value.instanceId : "provider" in value ? value.provider : undefined;
    return typeof id === "string" ? [id] : [];
  }
  if (name === "favorites" && Array.isArray(value)) {
    return value.flatMap((favorite: unknown) =>
      typeof favorite === "object" &&
      favorite !== null &&
      "provider" in favorite &&
      typeof favorite.provider === "string"
        ? [favorite.provider]
        : [],
    );
  }
  if (name === "providerModelPreferences" && !Array.isArray(value)) return Object.keys(value);
  return [];
};

/**
 * Whether this machine applies a replicated value now, or keeps it like an unknown field. Instance
 * ids are machine-local until accounts derive them, so a value naming a missing instance waits.
 */
export const policyApplication = (
  field: string,
  desired: FleetDesiredValue,
  localInstanceIds: ReadonlySet<string>,
): "apply" | "keep" => {
  if (policyFieldClass(field) !== "portable") return "keep";
  if (desired.mode !== "set") return "apply";
  return policyInstanceIds(field, desired.value).every((id) => localInstanceIds.has(id))
    ? "apply"
    : "keep";
};
