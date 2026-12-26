import { runAtomCommand } from "@noli/client-runtime/state/runtime";
import {
  ClientSettingsSchema,
  type EnvironmentId,
  FLEET_PORTABLE_CLIENT_SETTINGS,
  type FleetPortableClientSetting,
  type FleetSetClientSettingsInput,
  type FleetView,
  fleetClientSettingName,
  fleetViewCapable,
} from "@noli/contracts";
import {
  type ClientSettings,
  type ClientSettingsPatch,
  DEFAULT_CLIENT_SETTINGS,
} from "@noli/contracts/settings";
import * as Equal from "effect/Equal";
import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";
import { AsyncResult, Atom } from "effect/reactivity";

import {
  readLocalStorageValue,
  subscribeLocalStorageKey,
  writeLocalStorageValue,
} from "~/hooks/useLocalStorage";
import {
  getClientSettings,
  isClientSettingsHydrated,
  persistClientSettingsUpdate,
  subscribeClientSettings,
  subscribeClientSettingsHydration,
} from "~/hooks/useSettings";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import { primaryEnvironmentIdAtom } from "~/state/primaryEnvironment";
import { fleet, fleetViewAtomFor } from "./fleet";

export const FLEET_CLIENT_PINS_STORAGE_KEY = "noli:client-settings-pins:v1";

export const FleetClientPins = Schema.Struct({
  /** Shared client settings this device keeps at its own value instead of the fleet's. */
  pinned: Schema.Array(Schema.String),
  /** Fleet groups this device already offered its own values to. */
  published: Schema.Array(Schema.String),
});
export type FleetClientPins = typeof FleetClientPins.Type;

export const NO_FLEET_CLIENT_PINS: FleetClientPins = { pinned: [], published: [] };

const readPins = () =>
  readLocalStorageValue(FLEET_CLIENT_PINS_STORAGE_KEY, NO_FLEET_CLIENT_PINS, FleetClientPins);

const updatePins = (update: (current: FleetClientPins) => FleetClientPins) =>
  writeLocalStorageValue(
    FLEET_CLIENT_PINS_STORAGE_KEY,
    update,
    NO_FLEET_CLIENT_PINS,
    FleetClientPins,
  );

/** Keeps this device's own value for `settings`, or lets the fleet's apply again. */
export function setClientSettingsPinned(
  settings: readonly FleetPortableClientSetting[],
  pinned: boolean,
): void {
  updatePins((current) => ({
    ...current,
    pinned: pinned
      ? [...new Set([...current.pinned, ...settings])].toSorted()
      : current.pinned.filter((name) => !settings.some((setting) => setting === name)),
  }));
}

const PORTABLE: ReadonlySet<string> = new Set(FLEET_PORTABLE_CLIENT_SETTINGS);

const decoders = new Map(
  FLEET_PORTABLE_CLIENT_SETTINGS.map((name) => [
    name,
    Schema.decodeUnknownExit(ClientSettingsSchema.fields[name] as Schema.Codec<unknown, unknown>),
  ]),
);

export type FleetClientValues = ReadonlyMap<FleetPortableClientSetting, unknown>;

/** The client settings the fleet sets for this machine, decoded here; a value that does not decode is left out. */
export function fleetClientValues(view: FleetView): FleetClientValues {
  const values = new Map<FleetPortableClientSetting, unknown>();
  for (const { setting, value } of view.clientSettings ?? []) {
    const decode = PORTABLE.has(setting)
      ? decoders.get(setting as FleetPortableClientSetting)
      : undefined;
    if (decode === undefined) continue;
    const name = setting as FleetPortableClientSetting;
    if (value === undefined) {
      values.set(name, DEFAULT_CLIENT_SETTINGS[name]);
      continue;
    }
    const decoded = decode(value);
    if (Exit.isSuccess(decoded)) values.set(name, decoded.value);
  }
  return values;
}

/**
 * The stored client settings as this device uses them: the fleet's values over them, except the
 * settings this device pinned. Written through to storage, so desktop main reads the same.
 */
export function fleetClientWriteThrough(
  stored: ClientSettings,
  values: FleetClientValues,
  pinned: ReadonlySet<string>,
): ClientSettingsPatch {
  const patch: Record<string, unknown> = {};
  for (const [setting, value] of values) {
    if (!pinned.has(setting) && !Equal.equals(stored[setting], value)) patch[setting] = value;
  }
  return patch as ClientSettingsPatch;
}

type ClientSettingEdits = FleetSetClientSettingsInput["edits"];

const editOf = (settings: ClientSettings, setting: FleetPortableClientSetting) => ({
  setting,
  value: settings[setting] as Schema.Json,
});

/** A local change to shared settings that are not pinned, for the fleet; values it already has are left out. */
export function localClientSettingEdits(
  previous: ClientSettings,
  next: ClientSettings,
  values: FleetClientValues,
  pinned: ReadonlySet<string>,
): ClientSettingEdits {
  return FLEET_PORTABLE_CLIENT_SETTINGS.filter(
    (setting) =>
      !pinned.has(setting) &&
      !Equal.equals(previous[setting], next[setting]) &&
      !(values.has(setting) && Equal.equals(values.get(setting), next[setting])),
  ).map((setting) => editOf(next, setting));
}

/**
 * What this device offers when sharing starts: its changed shared settings that the fleet holds no
 * value or conflict for yet. Settings another machine already set, and pinned ones, stay as they are.
 */
export function firstEnableClientSettingEdits(
  stored: ClientSettings,
  view: FleetView,
  pinned: ReadonlySet<string>,
): ClientSettingEdits {
  const held = new Set([
    ...(view.fleetSettings ?? []),
    ...view.conflicts
      .filter((conflict) => conflict.scope === "fleet")
      .map((conflict) => conflict.setting),
  ]);
  return FLEET_PORTABLE_CLIENT_SETTINGS.filter(
    (setting) =>
      !pinned.has(setting) &&
      !held.has(fleetClientSettingName(setting)) &&
      !Equal.equals(stored[setting], DEFAULT_CLIENT_SETTINGS[setting]),
  ).map((setting) => editOf(stored, setting));
}

/** Settings rows, by search id, that edit shared client settings. */
const CLIENT_SETTING_ROWS: Readonly<Record<string, readonly FleetPortableClientSetting[]>> = {
  "thread-notifications": ["notificationMode"],
  "in-app-notifications": ["inAppNotificationsEnabled"],
  "diff-color-scheme": ["diffColorScheme"],
  "chat-width": ["chatWidth"],
  "html-preview-width": ["htmlPreviewWidth"],
  "usage-limits-show-used": ["usageLimitsShowUsed"],
  "effort-display": ["composerEffortDisplay"],
  "setting-appearance-contrast": ["appearanceContrast"],
  "panel-animations": ["panelAnimationDurationMs"],
  "setting-glass-opacity": ["glassOpacity"],
  "interface-texture": ["interfaceTexture"],
  "browser-default-viewport": ["browserDefaultViewport"],
  "browser-default-zoom": ["browserDefaultZoomFactor"],
  "browser-default-appearance": ["browserDefaultAppearance"],
  "browser-recording-frame-rate": ["browserRecordingFrameRate"],
  "browser-recording-key-presses": ["browserRecordingShowKeyPresses"],
  "browser-recording-mouse-presses": ["browserRecordingShowMousePresses"],
  "browser-link-target": ["browserLinkTarget"],
  "browser-search-engine": ["browserSearchEngine", "browserCustomSearchUrl"],
  "browser-auto-show-floating-preview": ["browserAutoShowFloatingPreview"],
  "quit-confirmation": ["confirmQuit"],
  "archive-confirmation": ["confirmThreadArchive"],
  "terminal-close-confirmation": ["confirmTerminalClose"],
  "delete-confirmation": ["confirmThreadDelete"],
  "unpin-confirmation": ["confirmThreadUnpin"],
  "default-diff-file-state": ["diffFilesCollapsed"],
  "hide-whitespace-changes": ["diffIgnoreWhitespace"],
  "diff-layout": ["diffLayout"],
  "environment-identification": ["environmentIdentificationMode"],
  "interface-font": ["fontFamilySans", "fontSizeInterface"],
  "prompt-font": ["fontFamilyComposer", "fontSizePrompt"],
  "code-font": ["fontFamilyCode", "fontSizeCode"],
  "terminal-font": ["fontFamilyTerminal", "fontSizeTerminal"],
  "font-smoothing": ["fontSmoothing"],
  "composer-context": ["persistComposerContextStrip"],
  "pull-request-links-open-in-app": ["pullRequestLinksOpenInApp"],
  "composer-rich-text": ["composerRichTextEnabled"],
  "send-shortcut": ["sendShortcut"],
  "follow-up-behavior": ["followUpBehavior"],
  "side-thread-open-target": ["sideThreadOpenTarget"],
  "proactive-panels": ["proactivePanelsEnabled"],
  "skills-in-slash-menu": ["showSkillsInSlashMenu"],
  "boring-sidebar": ["boringSidebarEnabled"],
  "boring-sidebar-multiline": ["boringSidebarMultilineRows"],
  "thread-popout-windows": ["threadPopoutWindowsEnabled"],
  "tool-call-visibility": ["toolCallVisibility"],
  "screen-reader-announcements": ["screenReaderAnnouncements"],
  "screen-reader-window-title": ["screenReaderWindowTitle"],
  "status-bar": ["statusBarEnabled"],
  "thread-details-items": ["threadDetailsItems", "threadDetailsOrder", "threadDetailsUsageEnabled"],
  "sidebar-row-layout": ["sidebarRowLayout"],
  "working-shelf": ["sidebarWorkingShelfEnabled"],
  "project-grouping": ["sidebarProjectGroupingMode"],
  "project-order": ["sidebarProjectSortOrder"],
  "time-format": ["timestampFormat"],
  "dictation-shortcut-mode": ["voiceShortcutMode"],
  "speech-language": ["speechLanguage"],
  "speech-dictionary": ["speechCustomWords"],
  "speech-silence-filtering": ["speechSilenceFiltering"],
  "speech-streaming": ["speechStreaming"],
  "remove-filler-words": ["speechRemoveFillerWords"],
  "speech-correction-word": ["speechCorrectionWord"],
  language: ["language"],
  "snap-shot-shortcut": ["snapShotShortcut"],
  "snap-shot-sound": ["snapShotSound", "snapShotPlaySound"],
  "snap-shot-flash": ["snapShotFlash"],
  "snap-shot-animations": ["snapShotAnimations"],
};

/** The shared client settings a settings row edits; `undefined` for any other row. */
export const fleetClientSettingsOfRow = (
  rowId: string | undefined,
): readonly FleetPortableClientSetting[] | undefined =>
  rowId !== undefined && Object.hasOwn(CLIENT_SETTING_ROWS, rowId)
    ? CLIENT_SETTING_ROWS[rowId]
    : undefined;

interface FleetClientTarget {
  readonly environmentId: EnvironmentId;
  readonly group: string;
  readonly view: FleetView;
}

const fleetClientTargetAtom = Atom.make((get): FleetClientTarget | null => {
  const environmentId = get(primaryEnvironmentIdAtom);
  if (environmentId === null) return null;
  const view = AsyncResult.getOrElse(get(fleetViewAtomFor(environmentId)), () => null);
  const group = view?.status.group ?? null;
  return view === null || group === null ? null : { environmentId, group, view };
}).pipe(Atom.withLabel("web-fleet-client-settings-target"));

/**
 * Client settings follow the fleet through the primary server: its values reach stored settings
 * unless pinned, and a local change to a shared setting that is not pinned goes to the fleet.
 */
export function startFleetClientSettings(): () => void {
  // The settings last seen after hydration; a change from them is a local edit.
  let previous: ClientSettings | null = null;
  let publishing: string | null = null;

  const share = (environmentId: EnvironmentId, edits: ClientSettingEdits) =>
    runAtomCommand(appAtomRegistry, fleet.setClientSettings, {
      environmentId,
      input: { edits },
    });

  const applyFleet = () => {
    if (!isClientSettingsHydrated()) return;
    const target = appAtomRegistry.get(fleetClientTargetAtom);
    if (target === null) return;
    const pins = readPins();
    const pinned = new Set(pins.pinned);
    const { environmentId, group, view } = target;
    if (
      fleetViewCapable(view, "client") &&
      publishing !== group &&
      !pins.published.includes(group)
    ) {
      publishing = group;
      const edits = firstEnableClientSettingEdits(getClientSettings(), view, pinned);
      void (edits.length === 0 ? Promise.resolve(null) : share(environmentId, edits)).then(
        (result) => {
          publishing = null;
          if (result === null || result._tag === "Success") {
            updatePins((current) => ({ ...current, published: [...current.published, group] }));
          }
        },
      );
    }
    const values = fleetClientValues(view);
    if (Object.keys(fleetClientWriteThrough(getClientSettings(), values, pinned)).length === 0) {
      return;
    }
    void persistClientSettingsUpdate((current) => ({
      ...current,
      ...fleetClientWriteThrough(current, values, pinned),
    }));
  };

  const shareLocalChange = () => {
    if (!isClientSettingsHydrated()) {
      previous = null;
      return;
    }
    const next = getClientSettings();
    const before = previous;
    previous = next;
    if (before === null || before === next) return;
    const target = appAtomRegistry.get(fleetClientTargetAtom);
    if (target === null || !fleetViewCapable(target.view, "client")) return;
    const edits = localClientSettingEdits(
      before,
      next,
      fleetClientValues(target.view),
      new Set(readPins().pinned),
    );
    if (edits.length > 0) void share(target.environmentId, edits);
  };

  const hydrated = () => {
    previous = isClientSettingsHydrated() ? getClientSettings() : null;
    applyFleet();
  };

  const unsubscribes = [
    appAtomRegistry.subscribe(fleetClientTargetAtom, applyFleet),
    subscribeClientSettings(shareLocalChange),
    subscribeClientSettingsHydration(hydrated),
    subscribeLocalStorageKey(FLEET_CLIENT_PINS_STORAGE_KEY, applyFleet),
  ];
  hydrated();
  return () => {
    for (const unsubscribe of unsubscribes) unsubscribe();
  };
}
