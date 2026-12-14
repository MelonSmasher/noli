import { assert, it } from "@effect/vitest";
import { classifyCodexManagedError } from "./CodexManagedErrors.ts";

it("reads a known code from structured errors and exact turn details", () => {
  const code = "invalid_encrypted_content";
  const response = { error: { code, message: "opaque dummy-sensitive" } };
  for (const value of [
    response,
    JSON.stringify(response),
    { message: "Provider stopped", additionalDetails: code },
    { message: "Provider stopped", additionalDetails: JSON.stringify(response) },
  ]) {
    const failure = classifyCodexManagedError(value);
    assert.strictEqual(failure?.code, code);
    assert.include(failure?.message, "encrypted conversation history");
  }
  assert.isUndefined(classifyCodexManagedError(undefined));
  assert.isUndefined(classifyCodexManagedError({ error: "unknown" }));
  assert.isUndefined(classifyCodexManagedError("subscription_sharing_usage_limit_exceeded"));
});
