// Final Chromium campaign only. Load this module in the real Noli app after
// opening the disposable native scenario thread. No fixture mount or fake store.
import { store } from "../src/lib/store.svelte";
import { snapshotFieldSides } from "@melonsmasher/noli-presentation/timeline";

function require(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

export function snapshotDisclosure(input: { threadId: string; attemptId: string; sequence: number }): HTMLDetailsElement {
  require(store.open?.snapshot.thread.id === input.threadId, "Open the actual native scenario thread first");
  const item = store.timeline.find(item => item.body.kind === "task_snapshot"
    && item.body.change.notice.attempt_id === input.attemptId && item.body.change.notice.sequence === input.sequence);
  require(item, "The server-backed timeline has no requested snapshot change");
  const row = document.querySelector<HTMLElement>(`[data-row-id="${CSS.escape(item.id)}"]`);
  require(row, "Navigate the real conversation to the requested snapshot row before qualification");
  const details = row.querySelector<HTMLDetailsElement>("details.issue-change");
  require(details, "The real thread did not render its snapshot diff component");
  return details;
}

export function assertSnapshotThread(input: {
  threadId: string;
  attemptId: string;
  sequence: number;
  instructions: string;
  narrow?: boolean;
  keyboardFocus?: boolean;
}) {
  const details = snapshotDisclosure(input);
  require(details.open, "Open the disclosure with real browser keyboard input before qualification");
  const item = store.timeline.find(item => item.body.kind === "task_snapshot"
    && item.body.change.notice.attempt_id === input.attemptId && item.body.change.notice.sequence === input.sequence);
  require(item?.body.kind === "task_snapshot", "The actual native change disappeared");
  const change = item.body.change;
  require(store.timeline.some(item => item.body.kind === "prompt" && item.body.text === input.instructions), "Trusted user instructions changed in the actual server-backed thread");
  require(!details.querySelector("script, iframe, object, embed"), "Provider markup created an executable DOM element");
  require(details.textContent?.includes("Your instructions are unchanged."), "The external-context distinction is missing");

  for (const field of change.fields) {
    const expected = snapshotFieldSides(field);
    const section = details.querySelector<HTMLElement>(`section[aria-label="${CSS.escape(`${expected.label} changed`)}"]`);
    require(section, `The actual thread omitted ${expected.label}`);
    for (const side of ["before", "after"] as const) {
      const container = section.querySelector<HTMLElement>(`.${side}`);
      require(container, `${expected.label} has no ${side} value`);
      const value = expected[side];
      if (value.values?.length) {
        const actual = [...container.querySelectorAll("li pre")].map(node => node.textContent);
        require(JSON.stringify(actual) === JSON.stringify(value.values), `${expected.label} ${side} metadata was truncated or changed`);
      } else if (value.absence) {
        require(container.querySelector(".absence")?.textContent === (value.absence === "not_set" ? "Not set" : "Empty"), `${expected.label} ${side} lost null/empty semantics`);
      } else {
        require(container.querySelector("pre")?.textContent === value.text, `${expected.label} ${side} text is not exact escaped provider content`);
      }
    }
  }
  const summary = details.querySelector<HTMLElement>(":scope > summary");
  require(summary, "The disclosure has no native keyboard control");
  if (input.keyboardFocus) {
    require(document.activeElement === summary, "Real keyboard focus is not on the snapshot disclosure");
    const style = getComputedStyle(summary);
    require(style.outlineStyle !== "none" && parseFloat(style.outlineWidth) > 0, "Keyboard focus has no visible outline");
  }
  if (input.narrow) {
    require(window.innerWidth <= 600, "Use an actual narrow browser viewport");
    require(details.scrollWidth <= details.clientWidth + 1, "The snapshot disclosure overflows horizontally");
    for (const sides of details.querySelectorAll<HTMLElement>(".sides")) {
      require(getComputedStyle(sides).gridTemplateColumns.trim().split(/\s+/).length === 1, "Before/after values do not stack at narrow width");
    }
  }
  return { threadId: input.threadId, attemptId: input.attemptId, sequence: input.sequence,
    fields: change.fields.map(field => field.field), nativeBindingId: store.open?.snapshot.thread.binding_id,
    viewport: { width: window.innerWidth, height: window.innerHeight }, escaped: true, instructionsRetained: true };
}
