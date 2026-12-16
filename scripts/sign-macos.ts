import { sign as signApplication, type SignOptions } from "@electron/osx-sign";

const MESH_HELPER_SUFFIX = "/Contents/Resources/mesh/noli-mesh";
export const MESH_HELPER_IDENTIFIER = "codes.noli.mesh";

/** Signs the bundled Mesh helper under its own identifier with the hardened runtime, as Noli did. */
export function withMeshHelperIdentity(options: SignOptions): SignOptions {
  const optionsForFile = options.optionsForFile;
  return {
    ...options,
    optionsForFile: (filePath, context) => {
      const fileOptions = optionsForFile?.(filePath, context) ?? {};
      if (!filePath.endsWith(MESH_HELPER_SUFFIX)) return fileOptions;
      return {
        ...fileOptions,
        hardenedRuntime: true,
        additionalArguments: [
          ...(fileOptions.additionalArguments ?? []),
          "--identifier",
          MESH_HELPER_IDENTIFIER,
        ],
      };
    },
  };
}

export default async function sign(options: SignOptions): Promise<void> {
  await signApplication({ ...withMeshHelperIdentity(options), batchCodesignCalls: true });
}
