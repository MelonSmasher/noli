import type { TimelineBody } from "@melonsmasher/noli-contracts";

type Prompt = Extract<TimelineBody, { kind: "prompt" }>;
export type WatchWake = Extract<NonNullable<Prompt["origin"]>, { kind: "forge_watch" }>;

/** The forge watch that started this prompt, if Noli rather than the human sent it. */
export function watchWake(body: TimelineBody): WatchWake | null {
  return body.kind === "prompt" && body.origin?.kind === "forge_watch" ? body.origin : null;
}

/** Text the human sent: a prompt Noli started on its own is never recall material. */
export function humanText(body: TimelineBody): string | null {
  if (body.kind === "user_message") return body.text;
  return body.kind === "prompt" && !body.origin ? body.text : null;
}

/** Events a wake row names before its disclosure (as `TurnOrigin::status`). */
export const SHOWN_WAKE_EVENTS = 3;

/** One readable status per watch event, with its web page when it is one. */
export function watchWakeEvents(wake: WatchWake): { text: string; link: string | null }[] {
  return wake.events.map(event => ({
    text: event.summary || event.class.replaceAll("_", " "),
    link: event.link && /^https?:\/\//i.test(event.link) ? event.link : null,
  }));
}
