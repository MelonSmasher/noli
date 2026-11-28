// Classify explicit wait operations, never elapsed time, silence, or intent text.
export function isTaskWait(name: string, args: unknown): boolean {
  const tool = name.split(/[.:/]/).at(-1);
  if (tool === "wait" || tool === "wait_for_completion") return true;
  if (tool !== "bash" && tool !== "shell" && tool !== "exec") return false;
  if (!args || typeof args !== "object" || Array.isArray(args)) return false;
  const command = (args as Record<string, unknown>).command;
  if (typeof command !== "string") return false;
  const words = command.replace(/^[\t\n\v\f\r ]+|[\t\n\v\f\r ]+$/g, "").split(/[\t\n\v\f\r ]+/);
  if (!words.every(word => /^[A-Za-z0-9_./=:-]+$/.test(word))) return false;
  if (words[0] === "gh" && words[1] === "run" && words[2] === "watch") return true;
  if (words[0] === "glab" && words[1] === "ci" && words[2] === "status" && words[3] === "--live") return true;
  return words.length === 2 && words[0] === "sleep" && /^\d+(?:\.\d+)?[smh]?$/.test(words[1]!);
}
