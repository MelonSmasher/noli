import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

import * as MeshPresence from "./MeshPresence.ts";

/** A real presence record in a temporary directory, removed with the layer. */
export const layerTemp = Layer.unwrap(
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const dir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-mesh-presence-" });
    return MeshPresence.layerAt(path.join(dir, "mesh-presence.json"));
  }),
).pipe(Layer.provide(NodeServices.layer));
