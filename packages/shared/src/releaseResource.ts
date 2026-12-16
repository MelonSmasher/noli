export type ReleaseChannel = "dev" | "stable" | "nightly" | "preview";

// Desktop PR preview builds are labeled separately for local observability.
export const releaseChannelOf = (version: string): ReleaseChannel =>
  /-nightly\.\d{8}\.\d+$/.test(version)
    ? "nightly"
    : /-(?:pr\.\d+\.\d+|preview\.\d{8}\.\d+)$/.test(version)
      ? "preview"
      : "stable";

// Effect lets code attributes beat OTEL_RESOURCE_ATTRIBUTES, so the operator value is applied here.
export const releaseResourceAttributes = (
  channel: ReleaseChannel,
  operatorAttributes: Readonly<Record<string, unknown>> = {},
) => {
  const operatorValue = (key: string) => {
    const value = operatorAttributes[key];
    return typeof value === "string" && value !== "" ? value : undefined;
  };
  return {
    "noli.release.channel": operatorValue("noli.release.channel") ?? channel,
    "deployment.environment.name":
      operatorValue("deployment.environment.name") ??
      (channel === "dev" ? "development" : channel === "preview" ? "staging" : "production"),
  };
};
