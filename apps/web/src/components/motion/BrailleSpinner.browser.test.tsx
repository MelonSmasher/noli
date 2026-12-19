import { describe, expect, it, vi } from "vite-plus/test";
import { cdp } from "vite-plus/test/browser";

import "~/index.css";
import { BRAILLE_DOTS, type LitDot } from "@noli/shared/brand/braille";
import { SPINNER_FRAMES } from "@noli/shared/brand/spinner";
import { render } from "../../../test/render";
import { Spinner } from "../ui/spinner";
import { BrailleSpinner } from "./BrailleSpinner";

/** The dot centres a computed mask image draws, as "cx,cy" pairs. */
const maskDots = (element: Element) =>
  [
    ...decodeURIComponent(getComputedStyle(element).maskImage).matchAll(
      /<circle cx="([\d.]+)" cy="([\d.]+)"/g,
    ),
  ].map((match) => `${match[1]},${match[2]}`);

const frameDots = (lit: readonly LitDot[]) =>
  BRAILLE_DOTS.filter(({ dot }) => lit.some((entry) => entry.dot === dot)).map(
    ({ cx, cy }) => `${cx},${cy}`,
  );

describe("braille spinner", () => {
  it("announces loading and swaps round-dot mask frames in steps while on screen", async () => {
    await using screen = await render(
      <div style={{ color: "rgb(1, 2, 3)" }}>
        <Spinner size="md" />
        <BrailleSpinner running aria-hidden data-testid="running" className="size-3" />
      </div>,
    );
    const spinner = screen.getByRole("status", { name: "Loading" });
    await expect.element(spinner).toBeVisible();
    const element = spinner.element();
    const style = getComputedStyle(element);
    expect([style.animationName, style.animationDuration, style.animationTimingFunction]).toEqual([
      "braille-spinner",
      "0.8s",
      "steps(1)",
    ]);
    expect(style.backgroundColor).toBe("rgb(1, 2, 3)");
    expect(element.getBoundingClientRect().height).toBe(16);
    expect(maskDots(element)).toEqual(frameDots(SPINNER_FRAMES[0]!));
    expect(getComputedStyle(screen.getByTestId("running").element()).animationDuration).toBe("1s");
    await vi.waitFor(() => expect(getComputedStyle(element).animationPlayState).toBe("running"));
  });

  it("pauses while the document is hidden and while scrolled out of view", async () => {
    let visibility: DocumentVisibilityState = "visible";
    using _visibility = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);
    await using screen = await render(
      <div>
        <Spinner size="md" data-testid="shown" />
        <div className="fixed top-[200vh]">
          <Spinner size="md" data-testid="offscreen" />
        </div>
      </div>,
    );
    const shown = screen.getByTestId("shown").element();
    const offscreen = screen.getByTestId("offscreen").element();
    await vi.waitFor(() => expect(getComputedStyle(shown).animationPlayState).toBe("running"));
    expect(getComputedStyle(offscreen).animationPlayState).toBe("paused");

    visibility = "hidden";
    document.dispatchEvent(new Event("visibilitychange"));
    expect(getComputedStyle(shown).animationPlayState).toBe("paused");

    visibility = "visible";
    document.dispatchEvent(new Event("visibilitychange"));
    expect(getComputedStyle(shown).animationPlayState).toBe("running");
  });

  it("holds the first frame still under reduced motion", async () => {
    await cdp().send("Emulation.setEmulatedMedia", {
      features: [{ name: "prefers-reduced-motion", value: "reduce" }],
    });
    try {
      await using screen = await render(<Spinner size="md" />);
      const spinner = screen.getByRole("status", { name: "Loading" });
      await expect.element(spinner).toBeVisible();
      const element = spinner.element();
      expect(getComputedStyle(element).animationName).toBe("none");
      expect(maskDots(element)).toEqual(frameDots(SPINNER_FRAMES[0]!));
    } finally {
      await cdp().send("Emulation.setEmulatedMedia", { features: [] });
    }
  });
});
