import {
  type FleetOperation,
  FLEET_POLICY_DOMAIN,
  FLEET_PORTABLE_SETTINGS,
  type McpServerConfig,
  type McpServers,
  type McpServerVariable,
  ServerSettings,
  decodeFleetPolicyValue,
  isFleetPolicyProfile,
  isMachineLocalMcpServer,
  portablePolicyValue,
  replicatedMcpServers,
} from "@noli/contracts";
import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

type SettingName = keyof typeof ServerSettings.fields;

export const PORTABLE_POLICY_FIELDS: ReadonlySet<SettingName> = new Set(FLEET_PORTABLE_SETTINGS);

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
  const name = field.slice(1) as SettingName;
  // MCP servers replicate without their secrets and without servers on a private network.
  const replicated =
    name === "mcpServers" && value !== undefined
      ? replicatedMcpServers(value as McpServers)
      : value;
  const encoded = portableCodecs.get(name)?.encode(replicated);
  return encoded !== undefined && Exit.isSuccess(encoded) ? encoded.value : undefined;
};

const withLocalSecrets = (
  variables: ReadonlyArray<McpServerVariable>,
  local: ReadonlyArray<McpServerVariable> | undefined,
) =>
  variables.map((variable) =>
    variable.sensitive && variable.value === ""
      ? (local?.find((own) => own.sensitive && own.name === variable.name) ?? variable)
      : variable,
  );

/** A replicated server with the secrets this machine holds for its own server of that name. */
const withLocalServerSecrets = (
  replicated: McpServerConfig,
  local: McpServerConfig | undefined,
): McpServerConfig => {
  const transport = replicated.transport;
  const own = local?.transport.type === transport.type ? local.transport : undefined;
  if (transport.type === "stdio") {
    const env = own?.type === "stdio" ? own.env : undefined;
    return {
      ...replicated,
      transport: { ...transport, env: withLocalSecrets(transport.env, env) },
    };
  }
  const ownHttp = own?.type === "http" ? own : undefined;
  const secret = transport.oauth?.clientSecret;
  const ownSecret = ownHttp?.oauth?.clientSecret;
  return {
    ...replicated,
    transport: {
      ...transport,
      headers: withLocalSecrets(transport.headers, ownHttp?.headers),
      ...(transport.oauth === undefined ||
      secret === undefined ||
      !secret.sensitive ||
      secret.value !== "" ||
      ownSecret?.sensitive !== true
        ? {}
        : { oauth: { ...transport.oauth, clientSecret: ownSecret } }),
    },
  };
};

/**
 * `mcpServers` as this machine uses it: the replicated servers, with the secrets this machine
 * stores for them, plus this machine's own servers on a private network, which never replicate.
 * Settings.json keeps every server, so a secret typed here has a stored entry to belong to.
 */
export const overlayReplicatedMcpServers = (
  local: McpServers,
  replicated: McpServers,
): McpServers => {
  const result: Record<string, McpServerConfig> = {};
  for (const [name, config] of Object.entries(replicated)) {
    const own = Object.hasOwn(local, name) ? local[name] : undefined;
    if (own !== undefined && isMachineLocalMcpServer(own)) continue;
    result[name] = withLocalServerSecrets(config, own);
  }
  for (const [name, config] of Object.entries(local)) {
    if (isMachineLocalMcpServer(config)) result[name] = config;
  }
  return result as McpServers;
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
