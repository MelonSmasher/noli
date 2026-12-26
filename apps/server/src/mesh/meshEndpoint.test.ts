import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { claimMeshEndpoint, meshEndpointAddress, meshPipeName } from "./meshEndpoint.ts";

const KEY = "0123456789abcdef0123456789abcdef";

describe("the helper's named pipes on Windows", () => {
  // Mesh Core's own vectors (`internal/desktop/pipe_name_test.go`).
  it.each([
    ["/run/noli/mesh.sock", "c6a80d7a67c301c35f98375c0e769d2175b9ac1ddc0f502550b01f59673277dc"],
    [
      String.raw`C:\Users\noli\AppData\Local\Noli\server\mesh.sock`,
      "aa491d7e7cb33185c7ba27c4cf846df3fb832b441e526ad9d052d223b3483248",
    ],
  ])("%s", (endpoint, digest) => {
    expect(meshPipeName(endpoint, KEY)).toBe(`\\\\.\\pipe\\noli-${digest}-${KEY}`);
  });

  it.layer(NodeServices.layer)("key files", (it) => {
    it.effect("name the listener's pipe only while it is published", () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const endpoint = (yield* Path.Path).join(
          yield* fs.makeTempDirectoryScoped(),
          "mesh-ingress.sock",
        );
        const connectTo = meshEndpointAddress(endpoint).pipe(
          Effect.provideService(HostProcess.Platform, "win32"),
        );
        const refused = Effect.map(Effect.flip(connectTo), (error) => error._tag);
        const listener = claimMeshEndpoint("win32", endpoint);

        expect(yield* refused).toBe("MeshEndpointClosedError");
        listener.publish();
        // Exactly the key: Mesh Core refuses any other content.
        expect(yield* fs.readFileString(endpoint)).toMatch(/^[0-9a-f]{32}$/);
        expect(yield* connectTo).toBe(listener.address);
        listener.withdraw();
        expect(yield* refused).toBe("MeshEndpointClosedError");

        // The helper claims its own file empty and writes the key once it listens.
        for (const unusable of ["", KEY.toUpperCase(), `${KEY}0`]) {
          yield* fs.writeFileString(endpoint, unusable);
          expect(yield* refused).toBe("MeshEndpointClosedError");
        }
      }),
    );
  });
});
