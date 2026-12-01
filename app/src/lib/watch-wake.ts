import type { TimelineBody } from "@melonsmasher/noli-contracts";

type Prompt = Extract<TimelineBody, { kind: "prompt" }>;
export type WatchWake = Extract<NonNullable<Prompt["origin"]>, { kind: "forge_watch" }>;
type WakeEvent = WatchWake["events"][number];

const CLASS_LABEL: Partial<Record<WakeEvent["class"], string>> = {
  ci_state: "CI changed",
  review_state: "Review changed",
  review_conflict: "Review conflict",
  comment: "New comment",
  attempt_state: "Task attempt changed",
};

/** The forge watch that started this prompt, if Noli rather than the human sent it. */
export function watchWake(body: TimelineBody): WatchWake | null {
  return body.kind === "prompt" && body.origin?.kind === "forge_watch" ? body.origin : null;
}

/** Text the human sent: a prompt Noli started on its own is never recall or navigation material. */
export function humanText(body: TimelineBody): string | null {
  if (body.kind === "user_message") return body.text;
  return body.kind === "prompt" && !body.origin ? body.text : null;
}

/** One readable status per delivered watch event; never the agent's wake envelope. */
export function watchWakeEvents(wake: WatchWake): { text: string; link: string | null }[] {
  return wake.events.map(event => ({
    text: event.summary || CLASS_LABEL[event.class] || event.class.replaceAll("_", " "),
    link: event.link && /^https?:\/\//i.test(event.link) ? event.link : null,
  }));
}

export function watchWakeText(wake: WatchWake): string {
  const events = watchWakeEvents(wake);
  return `Forge watch: ${events.length ? events.map(event => event.text).join("; ") : "update"}`;
}
