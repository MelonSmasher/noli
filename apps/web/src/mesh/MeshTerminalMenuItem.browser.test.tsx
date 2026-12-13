import type { MeshOpenTerminalInput } from "@noli/contracts";
import { expect, it } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { Menu, MenuPopup, MenuTrigger } from "../components/ui/menu";
import type { RemoteOpenState } from "../remoteOpen";
import { MeshTerminalMenuItem } from "./MeshTerminalMenuItem";

const instanceId = "a".repeat(64);

function OpenMenu({
  remote,
  opened,
}: {
  readonly remote: RemoteOpenState;
  readonly opened: Array<MeshOpenTerminalInput>;
}) {
  return (
    <Menu>
      <MenuTrigger>Open in</MenuTrigger>
      <MenuPopup>
        <MeshTerminalMenuItem
          remote={remote}
          path="/srv/app"
          density="default"
          disabled={false}
          open={async (input) => {
            opened.push(input);
            return true;
          }}
        />
      </MenuPopup>
    </Menu>
  );
}

it("opens a terminal here in the paired machine's folder", async () => {
  const opened: Array<MeshOpenTerminalInput> = [];
  await using screen = await render(
    <OpenMenu remote={{ mode: "mesh-ssh", instanceId }} opened={opened} />,
    { router: false }, // no routes involved
  );
  await userEvent.click(screen.getByRole("button", { name: "Open in" }));
  await userEvent.click(page.getByRole("menuitem", { name: "Terminal" }));
  expect(opened).toEqual([{ instanceId, path: "/srv/app" }]);
});

it("offers no terminal for a workspace on this machine", async () => {
  await using screen = await render(<OpenMenu remote={{ mode: "local-exec" }} opened={[]} />, {
    router: false, // no routes involved
  });
  await userEvent.click(screen.getByRole("button", { name: "Open in" }));
  await expect.element(page.getByRole("menu")).toBeInTheDocument();
  await expect.element(page.getByRole("menuitem", { name: "Terminal" })).not.toBeInTheDocument();
});
