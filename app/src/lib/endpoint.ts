// Syntax check for custom endpoints; credential scope is an explicit user choice.

export function validEndpoint(raw: string): boolean {
  try {
    const url = new URL(raw);
    return (url.protocol === "http:" || url.protocol === "https:") && !!url.hostname;
  } catch {
    return false;
  }
}

