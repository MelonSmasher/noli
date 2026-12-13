import { expect, it } from "vite-plus/test";
import type { ReactNode } from "react";

import "~/index.css";
import { setAppearanceMode } from "~/hooks/useTheme";
import { render } from "../../../test/render";
import { NoliLogo } from "./NoliLogo";

const BODY = "rgb(221, 199, 161)";
const ACCENT = "rgb(169, 182, 101)";
const FAINT_ACCENT = "rgb(46, 46, 46)";

function Stage({ accent, children }: { accent: string; children: ReactNode }) {
  return (
    <div
      data-testid="stage"
      style={{
        backgroundColor: "rgb(40, 40, 40)",
        ["--noli-logo-body" as string]: BODY,
        ["--noli-logo-accent" as string]: accent,
      }}
    >
      {children}
    </div>
  );
}

function fills(root: Element) {
  return [...root.querySelectorAll("path, circle")].map((shape) => getComputedStyle(shape).fill);
}

it("names the wordmark when titled and hides it when decorative", async () => {
  await using screen = await render(
    <>
      <NoliLogo variant="wordmark" title="Noli" />
      <span data-testid="decorative">
        <NoliLogo variant="wordmark" />
      </span>
    </>,
  );

  await expect.element(screen.getByRole("img", { name: "Noli" })).toBeVisible();
  const decorative = screen.getByTestId("decorative").element().querySelector("svg");
  expect(decorative?.getAttribute("aria-hidden")).toBe("true");
  expect(decorative?.getAttribute("role")).toBeNull();
});

it("paints the trail dots and tittle with the accent", async () => {
  await using screen = await render(
    <Stage accent={ACCENT}>
      <NoliLogo variant="wordmark" title="Noli" />
    </Stage>,
  );

  expect(fills(screen.getByRole("img").element())).toEqual([BODY, ACCENT, ACCENT, ACCENT]);
});

it("paints the accent with the body color when it would vanish into the background", async () => {
  await using screen = await render(
    <Stage accent={FAINT_ACCENT}>
      <NoliLogo variant="wordmark" title="Noli" />
    </Stage>,
  );

  expect(fills(screen.getByRole("img").element())).toEqual([BODY, BODY, BODY, BODY]);
});

it("rechecks the accent when the appearance changes", async () => {
  await using screen = await render(
    <Stage accent={ACCENT}>
      <NoliLogo variant="wordmark" title="Noli" />
    </Stage>,
  );
  const logo = screen.getByRole("img").element();
  expect(fills(logo)).toEqual([BODY, ACCENT, ACCENT, ACCENT]);

  (screen.getByTestId("stage").element() as HTMLElement).style.cssText =
    `background-color: rgb(40, 40, 40); --noli-logo-body: ${BODY}; --noli-logo-accent: ${FAINT_ACCENT}`;
  using _appearance = {
    [Symbol.dispose]() {
      setAppearanceMode("system");
      localStorage.clear();
    },
  };
  setAppearanceMode("dark");

  expect(fills(logo)).toEqual([BODY, BODY, BODY, BODY]);
});

it("turns white over stage artwork", async () => {
  await using screen = await render(
    <Stage accent={ACCENT}>
      <NoliLogo variant="wordmark" title="Noli" tone="white" />
    </Stage>,
  );

  const white = "rgb(255, 255, 255)";
  expect(fills(screen.getByRole("img").element())).toEqual([white, white, white, white]);
});

it("streams the trail dots only while working, the far dot a quarter cycle behind", async () => {
  await using idle = await render(<NoliLogo variant="wordmark" title="Idle" />);
  expect(idle.getByRole("img").element().getAnimations({ subtree: true })).toEqual([]);

  await using working = await render(<NoliLogo variant="wordmark" title="Working" working />);
  const logo = working.getByRole("img", { name: "Working" }).element();
  const animations = logo.getAnimations({ subtree: true });
  expect(animations.map((animation) => (animation.effect as KeyframeEffect).target)).toEqual(
    [...logo.querySelectorAll("circle")].slice(0, 2),
  );
  expect(
    animations.map((animation) => Math.round(Number(animation.effect?.getTiming().delay))),
  ).toEqual([-800, -600]);
  expect(logo.getAttribute("aria-busy")).toBe("true");
});
