import { OtlpHeadersFromString, OtlpProtocol } from "@noli/shared/observability";
import * as Config from "effect/Config";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Option from "effect/Option";

const trimNonEmptyOption = (value: string): Option.Option<string> => {
  const trimmed = value.trim();
  return trimmed.length > 0 ? Option.some(trimmed) : Option.none();
};

export const trimmedString = (name: string) =>
  Config.String(name).pipe(Config.option, Config.map(Option.flatMap(trimNonEmptyOption)));

const optionalBoolean = (name: string) =>
  Config.Boolean(name).pipe(Config.option, Config.map(Option.getOrElse(() => false)));

const commaSeparatedStrings = (name: string) =>
  trimmedString(name).pipe(
    Config.map(
      Option.match({
        onNone: () => [],
        onSome: (value) =>
          value
            .split(",")
            .map((entry) => entry.trim())
            .filter((entry) => entry.length > 0),
      }),
    ),
  );

const compactEnv = (env: Readonly<Record<string, string | undefined>>): Record<string, string> =>
  Object.fromEntries(
    Object.entries(env).filter((entry): entry is [string, string] => entry[1] !== undefined),
  );

export const DesktopConfig = Config.all({
  appDataDirectory: trimmedString("APPDATA"),
  xdgConfigHome: trimmedString("XDG_CONFIG_HOME"),
  xdgDataHome: trimmedString("XDG_DATA_HOME"),
  noliHome: trimmedString("NOLI_HOME"),
  devServerUrl: Config.URL("VITE_DEV_SERVER_URL").pipe(Config.option),
  /** Development only: its own profile, so side-by-side dev windows don't share one or its lock. */
  userDataDirectoryOverride: trimmedString("NOLI_DESKTOP_USER_DATA_DIR"),
  appUserModelIdOverride: trimmedString("NOLI_DESKTOP_APP_USER_MODEL_ID"),
  devRemoteNoliServerEntryPath: trimmedString("NOLI_DEV_REMOTE_NOLI_SERVER_ENTRY_PATH"),
  configuredBackendPort: Config.Port("NOLI_PORT").pipe(Config.option),
  commitHashOverride: trimmedString("NOLI_COMMIT_HASH"),
  desktopLanHostOverride: trimmedString("NOLI_DESKTOP_LAN_HOST"),
  desktopHttpsEndpointUrls: commaSeparatedStrings("NOLI_DESKTOP_HTTPS_ENDPOINTS"),
  otlpTracesUrl: trimmedString("NOLI_OTLP_TRACES_URL"),
  otlpMetricsUrl: trimmedString("NOLI_OTLP_METRICS_URL"),
  otlpLogsUrl: trimmedString("NOLI_OTLP_LOGS_URL"),
  otlpExportIntervalMs: Config.Int("NOLI_OTLP_EXPORT_INTERVAL_MS").pipe(Config.withDefault(10_000)),
  otlpHeaders: Config.schema(OtlpHeadersFromString, "NOLI_OTLP_HEADERS").pipe(Config.option),
  otlpProtocol: Config.schema(OtlpProtocol, "NOLI_OTLP_PROTOCOL").pipe(
    Config.withDefault("http/json"),
  ),
  desktopLauncherPath: trimmedString("NOLI_DESKTOP_LAUNCHER_PATH"),
  appImagePath: trimmedString("APPIMAGE"),
  disableAutoUpdate: optionalBoolean("NOLI_DISABLE_AUTO_UPDATE"),
  mockUpdates: optionalBoolean("NOLI_DESKTOP_MOCK_UPDATES"),
  mockUpdateServerPort: Config.Port("NOLI_DESKTOP_MOCK_UPDATE_SERVER_PORT").pipe(
    Config.withDefault(3000),
  ),
});

export const layerTest = (env: Readonly<Record<string, string | undefined>>) =>
  ConfigProvider.layer(ConfigProvider.fromEnv({ env: compactEnv(env) }));
