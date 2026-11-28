export interface ProviderError {
  title: string;
  message: string;
  retry: string | null;
}

/** Presentation only: never discard or rewrite the native diagnostic. */
export function providerError(raw: string): ProviderError | null {
  const cooldown = /All credentials for model\s+([^\s]+)\s+are cooling down/i.exec(raw);
  const limited = /rate_limit_error|\brate limit\b|^\s*429\b/i.test(raw);
  if (!cooldown && !limited) return null;
  const milliseconds = /retry-after-ms\s*[=:]\s*(\d+)/i.exec(raw)?.[1];
  const seconds = milliseconds ? Math.ceil(Number(milliseconds) / 1000) : null;
  let retry: string | null = null;
  if (seconds !== null && Number.isSafeInteger(seconds) && seconds > 0) {
    const hours = Math.floor(seconds / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    const remainder = seconds % 60;
    const parts = [hours ? `${hours}h` : null, minutes ? `${minutes}m` : null, remainder ? `${remainder}s` : null].filter(Boolean);
    retry = `Provider retry delay: ${parts.join(" ")}.`;
  }
  return {
    title: cooldown ? "Model temporarily unavailable" : "Provider rate limit reached",
    message: cooldown ? `All credentials for ${cooldown[1]} are cooling down.${limited ? " The provider's rate limit was reached." : ""}` : "The provider's rate limit was reached.",
    retry,
  };
}
