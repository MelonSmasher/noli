import type { ReactNode } from "react";
import { describe, expect, it } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../test/render";
import { MeshPairingHintRow } from "./MeshPairingHint";

const ID = "a".repeat(64);

function Row(props: {
  title: ReactNode;
  description: ReactNode;
  control: ReactNode;
  children?: ReactNode;
}) {
  return (
    <div>
      <h3>{props.title}</h3>
      <p>{props.description}</p>
      {props.control}
      {props.children}
    </div>
  );
}

describe("Pair a phone", () => {
  it("shows a code naming this machine on request, and hides it again", async () => {
    await using _screen = await render(<MeshPairingHintRow instanceId={ID} row={Row} />);
    const code = page.getByRole("img", { name: "Pairing code for Noli Mobile" });
    await expect.element(code).not.toBeInTheDocument();
    await page.getByRole("button", { name: "Show code" }).click();
    await expect.element(code).toBeVisible();
    await expect.element(page.getByText(/^Valid until /)).toBeVisible();
    await page.getByRole("button", { name: "Hide code" }).click();
    await expect.element(code).not.toBeInTheDocument();
  });
});
