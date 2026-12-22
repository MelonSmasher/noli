const failures = {
  invalid_encrypted_content: {
    message:
      "Codex could not verify this session's encrypted conversation history. Send another message to continue in a fresh session with the visible conversation history.",
  },
};

function unwrapError(value: unknown): unknown {
  if (typeof value === "string") {
    try {
      value = JSON.parse(value);
    } catch {
      return value;
    }
  }
  return typeof value === "object" && value !== null && "error" in value ? value.error : value;
}

function isKnownCode(value: unknown): value is keyof typeof failures {
  return typeof value === "string" && Object.hasOwn(failures, value);
}

function knownCode(value: unknown) {
  const error = unwrapError(value);
  const code = typeof error === "object" && error !== null && "code" in error ? error.code : error;
  return isKnownCode(code) ? code : undefined;
}

/** Codex keeps a rejected audio input in its native thread, so every later turn there fails too. */
export function isCodexRejectedAudioInput(failure: { code: string | null; message: string }) {
  return failure.code === "badRequest" && failure.message.includes("The audio input is too long");
}

/** A Codex service failure Noli explains in its own words, by the code inside Codex's error. */
export function classifyCodexManagedError(value: unknown) {
  const error = unwrapError(value);
  const messages =
    typeof error === "string"
      ? [error]
      : typeof error === "object" && error !== null
        ? [
            "message" in error ? error.message : null,
            "additionalDetails" in error ? error.additionalDetails : null,
          ].filter((message): message is string => typeof message === "string")
        : [];
  const code = knownCode(error) ?? messages.map(knownCode).find((code) => code !== undefined);
  return code === undefined ? undefined : { ...failures[code], code };
}
