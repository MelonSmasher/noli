import {
  AuthAccessWriteScope,
  AuthOrchestrationOperateScope,
  type EditorId,
  EnvironmentAuthorizationError,
  EnvironmentId,
} from "@noli/contracts";
import * as Exit from "effect/Exit";
import * as Cause from "effect/Cause";
import { AsyncResult } from "effect/reactivity";
import { assert, beforeEach, expect, it, vi } from "vite-plus/test";

const state = vi.hoisted(() => ({
  allowed: new Set<string>(),
  run: vi.fn(),
  getPreference: vi.fn(),
  setPreference: vi.fn(),
  remote: { mode: "local-exec" } as
    | { mode: "local-exec" }
    | { mode: "mesh-ssh"; instanceId: string },
  meshEditors: [] as ReadonlyArray<string>,
  openOverMesh: vi.fn(),
}));

vi.mock("gt-react", async (importOriginal) => {
  const gt = await importOriginal<typeof import("gt-react")>();
  return { ...gt, useMessages: () => gt.mSource };
});
vi.mock("react", () => ({ useCallback: (callback: unknown) => callback }));
vi.mock("./state/shell", () => ({ shellEnvironment: { openInEditor: "openInEditor" } }));
vi.mock("./state/use-atom-command", () => ({ useAtomCommand: () => state.run }));
vi.mock("./state/session", () => ({
  readEnvironmentScope: (environmentId: string, scope: string) =>
    state.allowed.has(
      scope === AuthOrchestrationOperateScope ? environmentId : `${environmentId}:${scope}`,
    ),
}));
vi.mock("./state/environments", () => ({ readPrimaryEnvironmentId: () => "primary" }));
vi.mock("./remoteOpen", () => ({ useRemoteOpenState: () => state.remote }));
vi.mock("./mesh/remoteOpen", () => ({
  useOpenInEditors: (remote: typeof state.remote, editors: ReadonlyArray<EditorId>) =>
    remote.mode === "mesh-ssh" ? state.meshEditors : editors,
}));
vi.mock("./mesh/editor", () => ({ openOverMesh: state.openOverMesh }));
vi.mock("./hooks/useLocalStorage", () => ({
  getLocalStorageItem: state.getPreference,
  setLocalStorageItem: state.setPreference,
  useLocalStorage: vi.fn(),
}));

import { useOpenInPreferredEditor } from "./editorPreferences";

const primary = EnvironmentId.make("primary");
const secondary = EnvironmentId.make("secondary");

beforeEach(() => {
  state.allowed.clear();
  state.run.mockReset().mockResolvedValue(AsyncResult.success(undefined));
  state.getPreference.mockReset().mockReturnValue(null);
  state.setPreference.mockReset();
  state.remote = { mode: "local-exec" };
  state.meshEditors = [];
  state.openOverMesh.mockReset().mockResolvedValue(Exit.void);
});

it("does not use another environment's grant or change preferences when denied", async () => {
  state.allowed.add(primary);
  const open = useOpenInPreferredEditor(secondary, ["vscode"]);
  const result = await open("/work/readme.md");
  assert(result._tag === "Failure");
  const error = Cause.squash(result.cause);
  expect(error).toBeInstanceOf(EnvironmentAuthorizationError);
  expect(error).toMatchObject({ requiredScope: AuthOrchestrationOperateScope });
  expect(state.run).not.toHaveBeenCalled();
  expect(state.getPreference).not.toHaveBeenCalled();
  expect(state.setPreference).not.toHaveBeenCalled();
});

it.each([
  ["file:///work/read%20me.md", "/work/read me.md", {}],
  ["file:///work/report.txt:12#L5C3", "/work/report.txt:12", { line: 5, column: 3 }],
])(
  "sends a plain exact path for %s to compatible and older servers",
  async (uri, cwd, position) => {
    state.allowed.add(secondary);
    const open = useOpenInPreferredEditor(secondary, ["vscode"]);
    await open(uri);
    expect(state.run).toHaveBeenCalledExactlyOnceWith({
      environmentId: secondary,
      input: { cwd, position, editor: "vscode" },
    });
  },
);

it("keeps a numeric colon suffix in an exact plain path", async () => {
  state.allowed.add(secondary);
  const open = useOpenInPreferredEditor(secondary, ["vscode"]);
  await open("/work/report.txt:12", { exactPath: true });
  expect(state.run).toHaveBeenCalledExactlyOnceWith({
    environmentId: secondary,
    input: { cwd: "/work/report.txt:12", position: {}, editor: "vscode" },
  });
});

it("opens a saved Devin preference", async () => {
  state.allowed.add(secondary);
  state.getPreference.mockReturnValue("devin");
  const open = useOpenInPreferredEditor(secondary, ["devin", "vscode", "file-manager"]);
  expect(await open("/work")).toMatchObject({ _tag: "Success", value: "devin" });
  expect(state.run).toHaveBeenCalledExactlyOnceWith({
    environmentId: secondary,
    input: { cwd: "/work", editor: "devin" },
  });
});

it("opens a paired machine's file over Mesh only with this machine's access:write", async () => {
  state.remote = { mode: "mesh-ssh", instanceId: "build-box" };
  state.meshEditors = ["zed"];
  state.allowed.add(secondary);
  const open = useOpenInPreferredEditor(secondary, ["vscode"]);

  const denied = await open("/srv/app/main.ts:12:3");
  assert(denied._tag === "Failure");
  expect(Cause.squash(denied.cause)).toMatchObject({ requiredScope: AuthAccessWriteScope });
  expect(state.openOverMesh).not.toHaveBeenCalled();

  state.allowed.add(`${primary}:${AuthAccessWriteScope}`);
  expect(await open("/srv/app/main.ts:12:3")).toMatchObject({ _tag: "Success", value: "zed" });
  expect(state.openOverMesh).toHaveBeenCalledExactlyOnceWith({
    instanceId: "build-box",
    path: "/srv/app/main.ts",
    editor: "zed",
    position: { line: 12, column: 3 },
  });
  expect(state.run).not.toHaveBeenCalled();
});
