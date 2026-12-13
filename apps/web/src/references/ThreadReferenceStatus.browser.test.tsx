import type { ThreadReferenceState } from "@noli/contracts";
import { expect, it } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../test/render";
import { ThreadReferenceStatusView } from "./ThreadReferenceStatus";

it("asks for the reference's state only when its details open, and revokes it", async () => {
  const asked: Array<PromiseWithResolvers<ThreadReferenceState>> = [];
  const revokes: Array<PromiseWithResolvers<boolean>> = [];
  await using screen = await render(
    <ThreadReferenceStatusView
      loadState={() => {
        const answer = Promise.withResolvers<ThreadReferenceState>();
        asked.push(answer);
        return answer.promise;
      }}
      revoke={() => {
        const answer = Promise.withResolvers<boolean>();
        revokes.push(answer);
        return answer.promise;
      }}
    />,
  );
  expect(asked).toHaveLength(0);

  await userEvent.click(screen.getByRole("button", { name: "Live access" }));
  expect(asked).toHaveLength(1);
  asked[0]!.resolve("active");
  await expect.element(page.getByText("Live read access is available")).toBeVisible();

  await userEvent.click(page.getByRole("button", { name: "Revoke live access" }));
  await expect.element(page.getByRole("button", { name: "Revoking…" })).toBeDisabled();
  revokes[0]!.resolve(true);
  await expect.element(page.getByText("Live access was revoked")).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Revoke live access" }))
    .not.toBeInTheDocument();
  // Revoking answers the state itself, without asking again.
  expect(asked).toHaveLength(1);
});
