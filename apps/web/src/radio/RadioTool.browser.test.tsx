import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { AppAtomRegistryProvider } from "~/rpc/atomRegistry";
import { render } from "../../test/render";
import { SidebarMenu, SidebarProvider } from "../components/ui/sidebar";
import { RadioTool } from "./RadioTool";

const KEY = "noli.radio.enabled";

function setRadioEnabled(value: boolean) {
  localStorage.setItem(KEY, JSON.stringify(value));
  window.dispatchEvent(new StorageEvent("storage", { key: KEY }));
}

/** Turns the radio setting off and removes it when the test ends. */
function radioSetting(): Disposable {
  return {
    [Symbol.dispose]() {
      setRadioEnabled(false);
      localStorage.removeItem(KEY);
    },
  };
}

/** Station search fails as if offline, so no test reaches the network. */
function offlineSearch(): Disposable {
  vi.stubGlobal("fetch", async () => {
    throw new TypeError("offline");
  });
  return {
    [Symbol.dispose]() {
      vi.unstubAllGlobals();
    },
  };
}

const tool = (
  <AppAtomRegistryProvider>
    <SidebarProvider>
      <SidebarMenu>
        <RadioTool />
      </SidebarMenu>
    </SidebarProvider>
  </AppAtomRegistryProvider>
);

describe("RadioTool", () => {
  it("shows nothing until enabled, and enabling it does not start playback", async () => {
    using _setting = radioSetting();
    await page.viewport(1280, 800);
    await using screen = await render(tool, { router: false /* no routes involved */ });
    const button = screen.getByRole("button", { name: "Radio" });
    await expect.element(button).not.toBeInTheDocument();

    setRadioEnabled(true);
    await expect.element(button).toBeVisible();
    expect(document.querySelector("audio")).toBeNull();

    setRadioEnabled(false);
    await expect.element(button).not.toBeInTheDocument();
  });

  it("opens the station picker, reports a failed search and closes on Escape", async () => {
    using _setting = radioSetting();
    using _offline = offlineSearch();
    await page.viewport(1280, 800);
    setRadioEnabled(true);
    await using screen = await render(tool, { router: false /* no routes involved */ });
    await userEvent.click(screen.getByRole("button", { name: "Radio" }));

    const picker = page.getByRole("dialog", { name: "Radio station picker" });
    await expect.element(picker).toBeVisible();
    await expect
      .element(picker.getByRole("button", { name: "Play station: Chillsynth" }))
      .toBeVisible();
    await expect.element(picker.getByRole("button", { name: "Play radio" })).toBeVisible();
    expect(document.querySelector("audio")).toBeNull();

    await userEvent.type(picker.getByRole("searchbox", { name: "Find a station" }), "zzz");
    await expect
      .element(picker.getByText("Station search is unavailable. Presets still work."))
      .toBeVisible();

    await userEvent.keyboard("{Escape}");
    await expect.element(picker).not.toBeInTheDocument();
  });
});
