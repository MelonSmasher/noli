import { type EditorId, MESH_SSH_EDITOR_IDS } from "@noli/contracts";
import { assert, it } from "@effect/vitest";

import { remoteEditorArgs } from "./MeshEditorLaunch.ts";

it("opens a paired machine's folder over its SSH alias in each remote-SSH editor", () => {
  const remote = (editor: EditorId) =>
    remoteEditorArgs({ editor, host: "noli-build-box", path: "/home/me/my project#1" });
  for (const editor of ["vscode", "vscode-insiders", "cursor"] as const) {
    assert.deepEqual(remote(editor), [
      "--new-window",
      "--remote",
      "ssh-remote+noli-build-box",
      "/home/me/my project#1",
    ]);
  }
  assert.deepEqual(remote("zed"), ["ssh://noli-build-box/home/me/my%20project%231"]);
  // Every editor offered for a remote workspace can open one; any other is never offered.
  for (const editor of MESH_SSH_EDITOR_IDS) assert.isDefined(remote(editor));
  assert.isUndefined(remote("idea"));
});

it("opens a paired machine's file at a line, unless its path holds a numeric segment", () => {
  const remote = (path: string) =>
    remoteEditorArgs({
      editor: "cursor",
      host: "noli-build-box",
      path,
      position: { line: 12, column: 3 },
    });
  assert.deepEqual(remote("/srv/app/main.ts"), [
    "--new-window",
    "--remote",
    "ssh-remote+noli-build-box",
    "--goto",
    "/srv/app/main.ts:12:3",
  ]);
  assert.deepEqual(remote("/srv/logs/run:2026"), [
    "--new-window",
    "--remote",
    "ssh-remote+noli-build-box",
    "/srv/logs/run:2026",
  ]);
  assert.deepEqual(
    remoteEditorArgs({
      editor: "zed",
      host: "noli-build-box",
      path: "/srv/app/main.ts",
      position: { line: 12 },
    }),
    ["ssh://noli-build-box/srv/app/main.ts"],
  );
});
