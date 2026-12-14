import { describe, expect, it } from "vite-plus/test";
import type { FleetView } from "@noli/contracts";
import { type ClientSettings, DEFAULT_CLIENT_SETTINGS } from "@noli/contracts/settings";

import {
  firstEnableClientSettingEdits,
  fleetClientValues,
  fleetClientWriteThrough,
  localClientSettingEdits,
} from "./fleetClientSettings";

const viewWith = (overrides: Partial<FleetView>): FleetView => ({
  status: { group: "fleet.paired.v1", recovering: false, peers: [] },
  grants: [],
  conflicts: [],
  machineSettings: [],
  capabilities: { targets: true, client: true },
  ...overrides,
});

const stored: ClientSettings = {
  ...DEFAULT_CLIENT_SETTINGS,
  confirmQuit: "direct",
  chatWidth: "wide",
  diffLayout: "split",
  wordWrap: false,
  voiceMicrophone: "usb-mic",
};

const applied = (
  settings: ClientSettings,
  view: FleetView,
  pinned: ReadonlySet<string>,
): ClientSettings => ({
  ...settings,
  ...fleetClientWriteThrough(settings, fleetClientValues(view), pinned),
});

describe("fleet client settings", () => {
  it("keeps a pinned setting through a fleet change", () => {
    const pinned = new Set(["confirmQuit"]);
    const first = applied(
      stored,
      viewWith({
        clientSettings: [
          { setting: "confirmQuit", value: "double-click" },
          { setting: "diffLayout", value: "stacked" },
        ],
      }),
      pinned,
    );
    const second = applied(
      first,
      viewWith({
        clientSettings: [
          { setting: "confirmQuit", value: "hold" },
          { setting: "diffLayout", value: "split" },
        ],
      }),
      pinned,
    );
    expect([first.confirmQuit, first.diffLayout]).toEqual(["direct", "stacked"]);
    expect([second.confirmQuit, second.diffLayout]).toEqual(["direct", "split"]);
  });

  it("writes unpinned fleet values into the stored settings, defaults included", () => {
    const view = viewWith({
      clientSettings: [
        { setting: "browserDefaultZoomFactor", value: 1.25 },
        { setting: "chatWidth" },
        { setting: "confirmQuit", value: "double-click" },
        // Not a value of the setting, and a device setting: both left alone.
        { setting: "diffLayout", value: "sideways" },
        { setting: "voiceMicrophone", value: "other-mic" },
      ],
    });
    expect(fleetClientWriteThrough(stored, fleetClientValues(view), new Set())).toEqual({
      browserDefaultZoomFactor: 1.25,
      chatWidth: DEFAULT_CLIENT_SETTINGS.chatWidth,
      confirmQuit: "double-click",
    });
    // Already in effect: nothing to write.
    const settled = applied(stored, view, new Set());
    expect(fleetClientWriteThrough(settled, fleetClientValues(view), new Set())).toEqual({});
  });

  it("shares a local change only for unpinned shared settings the fleet does not already hold", () => {
    const view = viewWith({ clientSettings: [{ setting: "chatWidth", value: "full" }] });
    const next: ClientSettings = {
      ...stored,
      chatWidth: "full",
      confirmQuit: "double-click",
      diffLayout: "stacked",
      voiceMicrophone: "other-mic",
    };
    expect(
      localClientSettingEdits(stored, next, fleetClientValues(view), new Set(["diffLayout"])),
    ).toEqual([{ setting: "confirmQuit", value: "double-click" }]);
  });

  it("offers on first enable only changed settings the fleet holds nothing for", () => {
    const view = viewWith({
      fleetSettings: ["client/confirmQuit", "branchNamePrefix"],
      conflicts: [{ scope: "fleet", setting: "client/chatWidth", candidates: [] }],
    });
    expect(firstEnableClientSettingEdits(stored, view, new Set(["wordWrap"]))).toEqual([
      { setting: "diffLayout", value: "split" },
    ]);
  });
});
