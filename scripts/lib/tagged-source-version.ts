export const releasePackageFiles = [
  "apps/server/package.json",
  "apps/desktop/package.json",
  "apps/web/package.json",
  "packages/contracts/package.json",
] as const;

/**
 * Noli's own version line, never upstream's tags: `NOLI_RELEASE_VERSION`, else the manifest.
 * Server, web and desktop must all resolve here or the client and server versions differ.
 * `_repoRoot` is unused; it stays so upstream's vite configs, which pass it, merge unchanged.
 */
export function resolveTaggedSourceVersion(
  _repoRoot: string,
  manifestVersion: string,
  environment: Readonly<Record<string, string | undefined>> = process.env,
): string {
  return environment.NOLI_RELEASE_VERSION?.trim() || manifestVersion;
}
