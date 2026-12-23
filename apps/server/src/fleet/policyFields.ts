import {
  ClientSettingsSchema,
  type FleetDesiredValue,
  type FleetOperation,
  FLEET_POLICY_DOMAIN,
  FLEET_PORTABLE_CLIENT_SETTINGS,
  FLEET_PORTABLE_SETTINGS,
  type FleetPortableSetting,
  type McpServerConfig,
  type McpServers,
  type McpServerVariable,
  ServerSettings,
  type TextGeneratorConfig,
  decodeFleetPolicyValue,
  decodeFleetTargetsValue,
  isFleetPolicyProfile,
  isMachineLocalMcpServer,
  isMachineLocalTextGenerator,
  portablePolicyValue,
  replicatedMcpServers,
  replicatedTextGenerators,
} from "@noli/contracts";
import * as Exit from "effect/Exit";
import * as Predicate from "effect/Predicate";
import * as Schema from "effect/Schema";

type SettingName = keyof typeof ServerSettings.fields;
type ClientSettingName = keyof typeof ClientSettingsSchema.fields;

export const PORTABLE_POLICY_FIELDS: ReadonlySet<SettingName> = new Set(FLEET_PORTABLE_SETTINGS);
const PORTABLE_CLIENT_FIELDS: ReadonlySet<ClientSettingName> = new Set(
  FLEET_PORTABLE_CLIENT_SETTINGS,
);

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

const isClientSettingName = (name: string): name is ClientSettingName =>
  Object.hasOwn(ClientSettingsSchema.fields, name);

export type PolicyFieldClass =
  | "portable"
  | "local_only"
  | "targets"
  | "client"
  | "client_targets"
  | "unknown";

/**
 * `unknown` is a well-formed pointer this version does not know: kept and forwarded, never applied
 * or authored here. `targets` is `/targets/<portable setting>`; `client` is `/client/<portable
 * client setting>` and `client_targets` its `/targets/client/<name>`. `undefined` is malformed.
 */
export const policyFieldClass = (field: string): PolicyFieldClass | undefined => {
  const parts = parsePolicyPointer(field);
  if (parts === undefined || encodePolicyPointer(parts) !== field) return undefined;
  const [name, setting, clientSetting] = parts;
  if (parts.length === 1 && name !== undefined && isSettingName(name)) {
    return PORTABLE_POLICY_FIELDS.has(name) ? "portable" : "local_only";
  }
  if (parts.length === 2 && name === "targets" && setting !== undefined && isSettingName(setting)) {
    return PORTABLE_POLICY_FIELDS.has(setting) ? "targets" : "local_only";
  }
  if (
    parts.length === 2 &&
    name === "client" &&
    setting !== undefined &&
    isClientSettingName(setting)
  ) {
    return PORTABLE_CLIENT_FIELDS.has(setting) ? "client" : "local_only";
  }
  if (
    parts.length === 3 &&
    name === "targets" &&
    setting === "client" &&
    clientSetting !== undefined &&
    isClientSettingName(clientSetting)
  ) {
    return PORTABLE_CLIENT_FIELDS.has(clientSetting) ? "client_targets" : "local_only";
  }
  return "unknown";
};

/** The client setting a `client` or `client_targets` field names. */
export const clientSettingOfField = (field: string): string | undefined => {
  const fieldClass = policyFieldClass(field);
  if (fieldClass !== "client" && fieldClass !== "client_targets") return undefined;
  return parsePolicyPointer(field)?.at(-1);
};

type SettingCodec = Schema.Codec<unknown, unknown>;

const hasUnsignableNumber = (value: unknown): boolean => {
  if (typeof value === "number") return !Number.isSafeInteger(value);
  if (Array.isArray(value)) return value.some(hasUnsignableNumber);
  return Predicate.isObject(value) && Object.values(value).some(hasUnsignableNumber);
};

const JSON_TEXT_KEY = "$json";

/**
 * The journal signs only safe integers, so a value holding any other number, such as a
 * fractional price or day count, travels as its JSON text in a one-key wrapper.
 */
const toJournal = (value: unknown): unknown =>
  hasUnsignableNumber(value) ? { [JSON_TEXT_KEY]: JSON.stringify(value) } : value;

/** The value a `toJournal` wrapper holds; `undefined` for anything else. */
const fromJournalText = (value: unknown): { readonly value: unknown } | undefined => {
  if (!Predicate.isObject(value) || Object.keys(value).length !== 1) return undefined;
  const text = value[JSON_TEXT_KEY];
  if (typeof text !== "string") return undefined;
  try {
    return { value: JSON.parse(text) };
  } catch {
    return undefined;
  }
};

interface JournalCodec {
  readonly decode: (value: unknown) => Exit.Exit<unknown, Schema.SchemaError>;
  readonly encode: (value: unknown) => Exit.Exit<unknown, Schema.SchemaError>;
  /** The setting's own JSON form of a journal value, without the text wrapper. */
  readonly unwrap: (value: unknown) => unknown;
}

const journalCodec = (codec: SettingCodec): JournalCodec => {
  const decode = Schema.decodeUnknownExit(codec);
  const encode = Schema.encodeUnknownExit(codec);
  // A setting whose own value looks like a wrapper still decodes as itself.
  const unwrap = (value: unknown): unknown => {
    const wrapped = fromJournalText(value);
    return wrapped !== undefined && Exit.isSuccess(decode(wrapped.value)) ? wrapped.value : value;
  };
  return {
    decode: (value) => decode(unwrap(value)),
    encode: (value) => Exit.map(encode(value), toJournal),
    unwrap,
  };
};

const portableCodecs = new Map(
  [...PORTABLE_POLICY_FIELDS].map((name) => [
    name,
    journalCodec(ServerSettings.fields[name] as SettingCodec),
  ]),
);

const clientCodecs = new Map<string, JournalCodec>(
  [...PORTABLE_CLIENT_FIELDS].map((name) => [
    name,
    journalCodec(ClientSettingsSchema.fields[name] as SettingCodec),
  ]),
);

const settingValueValid = (name: SettingName, value: unknown): boolean => {
  const codec = portableCodecs.get(name);
  return codec !== undefined && Exit.isSuccess(codec.decode(value));
};

/** A client setting's JSON value as the journal carries it; `undefined` when it does not decode. */
export const encodeClientPolicySetting = (name: string, value: unknown): unknown =>
  clientPolicyJson(name, value) === undefined ? undefined : toJournal(value);

/**
 * A replicated client value as clients store it, the client setting's JSON form; `undefined`
 * when it does not decode as that setting here.
 */
export const clientPolicyJson = (
  name: string,
  value: unknown,
): { readonly value: unknown } | undefined => {
  const codec = clientCodecs.get(name);
  if (codec === undefined) return undefined;
  const json = codec.unwrap(value);
  return Exit.isSuccess(codec.decode(json)) ? { value: json } : undefined;
};

/**
 * Settings whose journal form leaves out their secrets and their private-network entries;
 * settings.json keeps the whole value, so a secret typed here has a stored entry to belong to.
 */
export const LOCAL_PART_POLICY_FIELDS: ReadonlySet<string> = new Set([
  "mcpServers",
  "textGenerators",
]);

const journalForm = (name: SettingName, value: unknown): unknown => {
  if (value === undefined) return value;
  if (name === "mcpServers") return replicatedMcpServers(value as McpServers);
  if (name === "textGenerators") {
    return replicatedTextGenerators(value as ServerSettings["textGenerators"]);
  }
  return value;
};

/** A portable setting's value as the journal carries it; `undefined` when it has no JSON form. */
export const encodePolicySetting = (field: string, value: unknown): unknown => {
  const name = field.slice(1) as SettingName;
  const encoded = portableCodecs.get(name)?.encode(journalForm(name, value));
  return encoded !== undefined && Exit.isSuccess(encoded) ? encoded.value : undefined;
};

/** Settings read together: a theme or appearance is compared with when it was set. */
const POLICY_SCOPE_PAIRS: Readonly<Record<string, FleetPortableSetting>> = {
  defaultTheme: "defaultThemeSetAt",
  defaultThemeSetAt: "defaultTheme",
  defaultAppearance: "defaultAppearanceSetAt",
  defaultAppearanceSetAt: "defaultAppearance",
};

/** The settings a scope switch for `setting` moves, so a pair never splits across layers. */
export const policyScopeSettings = (setting: string): ReadonlyArray<string> => {
  const pair = Object.hasOwn(POLICY_SCOPE_PAIRS, setting) ? POLICY_SCOPE_PAIRS[setting] : undefined;
  return pair === undefined ? [setting] : [setting, pair];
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

/**
 * An encoded `mcpServers` list for one profile, with that profile's own entry for each name a
 * machine-local server hid here. The edit never showed those entries, so it must not remove them.
 */
export const withHiddenMcpServers = (
  before: McpServers,
  encoded: unknown,
  layer: FleetDesiredValue | undefined,
): unknown => {
  if (layer?.mode !== "set" || !Predicate.isObject(layer.value) || !Predicate.isObject(encoded)) {
    return encoded;
  }
  const hidden = Object.entries(layer.value).filter(
    ([name]) =>
      !Object.hasOwn(encoded, name) &&
      Object.hasOwn(before, name) &&
      isMachineLocalMcpServer(before[name]!),
  );
  return hidden.length === 0 ? encoded : { ...encoded, ...Object.fromEntries(hidden) };
};

/**
 * `textGenerators` as this machine uses it: the replicated generators, each with the key this
 * machine stores for its own generator of that id at the same endpoint, plus this machine's own
 * generators on a private network, which never replicate.
 */
const overlayReplicatedTextGenerators = (
  local: ServerSettings["textGenerators"],
  replicated: ServerSettings["textGenerators"],
): ServerSettings["textGenerators"] => {
  const result: Record<string, TextGeneratorConfig> = {};
  for (const [id, config] of Object.entries(replicated)) {
    const own = Object.hasOwn(local, id) ? local[id as keyof typeof local] : undefined;
    if (own !== undefined && isMachineLocalTextGenerator(own)) continue;
    result[id] =
      own !== undefined && config.apiKey === "" && own.baseUrl === config.baseUrl
        ? { ...config, apiKey: own.apiKey }
        : config;
  }
  for (const [id, config] of Object.entries(local)) {
    if (isMachineLocalTextGenerator(config)) result[id] = config;
  }
  return result as ServerSettings["textGenerators"];
};

/** A `LOCAL_PART_POLICY_FIELDS` value as this machine uses it, given its settings.json value. */
export const overlayLocalParts = (
  name: string,
  local: ServerSettings,
  replicated: unknown,
): unknown => {
  if (name === "mcpServers") {
    return overlayReplicatedMcpServers(local.mcpServers, replicated as McpServers);
  }
  if (name === "textGenerators") {
    return overlayReplicatedTextGenerators(
      local.textGenerators,
      replicated as ServerSettings["textGenerators"],
    );
  }
  return replicated;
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
 * The replicated shape check for one policy operation by `author`. A known field must be portable
 * and decode as its setting or client setting; a machine profile is written only by its machine;
 * a target set lives only in the fleet profile. An unknown field is checked for portability only.
 */
export const validPolicyOperation = (
  op: Pick<FleetOperation, "domain" | "key" | "payload">,
  author: string,
): boolean => {
  if (op.domain !== FLEET_POLICY_DOMAIN) return false;
  const value = decodeFleetPolicyValue(op.payload);
  if (Exit.isFailure(value) || !isFleetPolicyProfile(value.value.profile)) return false;
  const profile = value.value.profile;
  if (profile !== "fleet" && profile !== `machine:${author}`) return false;
  const desired = value.value.desired;
  if (
    desired.mode === "set" &&
    (!portablePolicyValue(desired.value) ||
      !portablePolicyValue(fromJournalText(desired.value)?.value))
  ) {
    return false;
  }
  const fieldClass = policyFieldClass(op.key);
  if (fieldClass === "unknown") return true;
  if (fieldClass === "targets" || fieldClass === "client_targets") {
    return (
      profile === "fleet" &&
      (desired.mode === "default" ||
        (desired.mode === "set" && Exit.isSuccess(decodeFleetTargetsValue(desired.value))))
    );
  }
  if (fieldClass === "client") {
    const name = clientSettingOfField(op.key);
    return (
      desired.mode !== "set" ||
      (name !== undefined && clientPolicyJson(name, desired.value) !== undefined)
    );
  }
  if (fieldClass !== "portable") return false;
  return desired.mode !== "set" || settingValueValid(op.key.slice(1) as SettingName, desired.value);
};
