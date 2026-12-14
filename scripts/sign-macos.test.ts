import { expect, it } from "vite-plus/test";

import { MESH_HELPER_IDENTIFIER, withMeshHelperIdentity } from "./sign-macos.ts";

it("signs only the bundled Mesh helper under its own identifier with the hardened runtime", () => {
  const options = withMeshHelperIdentity({
    app: "/build/Noli.app",
    optionsForFile: () => ({ entitlements: "/inherit.plist", additionalArguments: ["--deep"] }),
  });
  const context = { platform: "darwin" } as const;

  expect(
    options.optionsForFile?.("/build/Noli.app/Contents/Resources/mesh/noli-mesh", context),
  ).toEqual({
    entitlements: "/inherit.plist",
    hardenedRuntime: true,
    additionalArguments: ["--deep", "--identifier", MESH_HELPER_IDENTIFIER],
  });
  expect(options.optionsForFile?.("/build/Noli.app/Contents/MacOS/Noli", context)).toEqual({
    entitlements: "/inherit.plist",
    additionalArguments: ["--deep"],
  });
});
