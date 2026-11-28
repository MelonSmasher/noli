import { expect, test } from "bun:test";
import { providerError } from "./provider-error";

const cause = "All credentials for model claude-opus-5-5 are cooling down (last error: rate_limit_error: This request would exceed your account's rate limit. Please try again later.)";
test("duplicated OMP cooldown diagnostic becomes one explanation with a retry duration", () => {
  expect(providerError(`429 ${cause} retry-after-ms=1223000 ${cause} (type=model_cooldown)`)).toEqual({
    title: "Model temporarily unavailable",
    message: "All credentials for claude-opus-5-5 are cooling down. The provider's rate limit was reached.",
    retry: "Provider retry delay: 20m 23s.",
  });
});
test("unknown errors stay available unchanged and cooldown need not imply a rate limit", () => {
  expect(providerError("Connection reset by peer")).toBeNull();
  expect(providerError("All credentials for model p/m are cooling down")).toEqual({ title: "Model temporarily unavailable", message: "All credentials for p/m are cooling down.", retry: null });
});
test("retry durations round up, carry hours, and omit invalid delays", () => {
  expect(providerError("429 retry-after-ms=1")?.retry).toBe("Provider retry delay: 1s.");
  expect(providerError("rate_limit_error retry-after-ms=3600000")?.retry).toBe("Provider retry delay: 1h.");
  expect(providerError("429 retry-after-ms=0")?.retry).toBeNull();
  expect(providerError("429 retry-after-ms=99999999999999999999999")?.retry).toBeNull();
});
