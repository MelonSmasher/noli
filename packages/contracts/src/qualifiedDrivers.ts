/**
 * Drivers Noli registers and offers. Upstream's other drivers stay in the tree but out of every
 * registry, picker and scanner, and a driver upstream adds later stays out until it is named here.
 */
export const QUALIFIED_DRIVERS = ["claudeAgent", "codex", "antigravity", "opencode"] as const;
export type QualifiedDriver = (typeof QUALIFIED_DRIVERS)[number];

/** Test-only drivers, registered only while test drivers are enabled. */
export const DEV_DRIVERS = ["localAcp"] as const;
export type DevDriver = (typeof DEV_DRIVERS)[number];

export const isQualifiedDriver = (kind: string): kind is QualifiedDriver =>
  (QUALIFIED_DRIVERS as ReadonlyArray<string>).includes(kind);

type DriverEntry = { readonly driverKind: string } | { readonly kind: string };

/** The entries whose driver is qualified, in their original order. */
export const qualifiedOnly = <T extends DriverEntry>(list: ReadonlyArray<T>): Array<T> =>
  list.filter((entry) => isQualifiedDriver("driverKind" in entry ? entry.driverKind : entry.kind));
