<script lang="ts">
  import { slide } from "svelte/transition";
  import type { TaskListItem, ThreadPresentationState } from "@melonsmasher/noli-contracts";
  import type { TodoTask } from "@melonsmasher/noli-presentation/timeline";
  import Icon from "./Icon.svelte";
  import TaskGlyph from "./TaskGlyph.svelte";
  import { taskDismissal } from "$lib/task-dismissal";
  import { store } from "$lib/store.svelte";

  let { tasks, machineId, bindingId, presentation, ondismiss, offline = false }: {
    tasks: TodoTask[];
    machineId: string;
    bindingId: string;
    presentation: ThreadPresentationState;
    ondismiss: (bindingId: string, tasks: TaskListItem[]) => Promise<unknown>;
    /** The machine is away: the last known list stays readable; dismissal waits for reconnect. */
    offline?: boolean;
  } = $props();
  let expanded = $state(false);
  let dismissing = $state(false);
  const listItems = $derived(tasks.map(({ phase, text }) => ({ phase, text })));
  const listIdentity = $derived(JSON.stringify(listItems));
  const dismissed = $derived((presentation.dismissed_task_lists ?? []).some(list => list.binding_id === bindingId && JSON.stringify(list.tasks) === listIdentity));
  async function dismiss() {
    if (dismissing || offline) return;
    dismissing = true;
    try { await ondismiss(bindingId, listItems); }
    finally { dismissing = false; }
  }
  let selected = $state(0);
  const completed = $derived(tasks.filter(task => task.status === "completed").length);
  const abandoned = $derived(tasks.filter(task => task.status === "abandoned").length);
  const finished = $derived(tasks.length > 0 && completed + abandoned === tasks.length);
  const current = $derived.by(() => {
    const active = tasks.findIndex(task => task.status === "in_progress");
    if (active >= 0) return active;
    const pending = tasks.findIndex(task => task.status !== "completed" && task.status !== "abandoned");
    return pending >= 0 ? pending : Math.max(0, tasks.length - 1);
  });
  // Follow native progress; browsing another task never changes the agent's list.
  $effect(() => { selected = current; });
  const page = $derived(tasks[Math.min(selected, tasks.length - 1)]);
  const statusLabel = (task: TodoTask) => task.status === "completed" ? "Completed" : task.status === "abandoned" ? "Abandoned" : task.status === "in_progress" ? "In progress" : task.status === "blocked" ? "Blocked" : "To do";
  const duration = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 160;
  // Hiding the dock never clears OMP's tasks; status updates retain dismissal.
  $effect(() => {
    listIdentity;
    const isFinished = finished;
    bindingId;
    expanded = false;
    if (!isFinished) return;
    const timer = setTimeout(() => { expanded = false; }, 5_000);
    return () => clearTimeout(timer);
  });
  $effect(() => {
    const settings = store.settings[machineId];
    const remaining = taskDismissal.remaining(JSON.stringify([machineId, bindingId, listIdentity]), finished, settings?.task_dismissal?.seconds ?? 120);
    if (!settings || dismissed || offline || remaining === null) return;
    // Use the same durable server-side dismissal as the manual action.
    const timer = setTimeout(() => { void dismiss(); }, remaining);
    return () => clearTimeout(timer);
  });
</script>

{#if !dismissed}
<section class="todo-dock" aria-label="Agent tasks">
  <header>
    {#if !expanded && page}
      <div class="current-task" class:done={page.status === "completed"} class:active={page.status === "in_progress"} class:blocked={page.status === "blocked"} aria-live="polite" aria-atomic="true">
        {@render taskMark(page)}
        <button class="current-text" type="button" aria-expanded={expanded} data-tooltip="Show task details" onclick={() => expanded = true}>{page.text}</button>
      </div>
    {:else}
      <span class="list-label">{finished ? abandoned > 0 ? "Task list finished" : "Tasks complete" : "Task list"}</span>
    {/if}
    {#if tasks.length}
    <nav class="pages" aria-label={`Task progress: ${completed} of ${tasks.length} completed`}>
      {#each tasks as task, index (index)}
        <button class="task-button" class:done={task.status === "completed"} class:abandoned={task.status === "abandoned"} class:active={task.status === "in_progress"} class:blocked={task.status === "blocked"} type="button" aria-current={task.status === "in_progress" ? "step" : undefined} aria-pressed={index === selected} aria-label={`Task ${index + 1}: ${task.text} — ${statusLabel(task)}`} data-tooltip={`Task ${index + 1} · ${statusLabel(task)}`} onclick={() => { selected = index; expanded = false; }}>
          {@render taskMark(task)}
        </button>
      {/each}
    </nav>
    {/if}
    <button class="expand" type="button" aria-expanded={expanded} aria-label={expanded ? "Show current task" : "Show all tasks"} data-tooltip={expanded ? "Show current task" : "Show all tasks"} onclick={() => expanded = !expanded}><Icon name="list" size={14} /><span class="chevron" class:expanded><Icon name="chevron" size={12} /></span></button>
    <button class="dismiss" type="button" aria-label="Dismiss tasks" data-tooltip={offline ? "Dismiss when the machine reconnects" : "Dismiss tasks"} disabled={dismissing || offline} aria-busy={dismissing} onclick={dismiss}><Icon name="x" size={14} /></button>
  </header>
  {#snippet taskMark(task: TodoTask)}
    <span class="task-mark"><TaskGlyph status={task.status} label={statusLabel(task)} /></span>
  {/snippet}
  {#snippet taskDetails(task: TodoTask)}
    {@render taskMark(task)}
    <div class="task-content">
      <span class="task-text">{task.text}</span>
      {#if task.reason}<span class="reason">{task.reason}</span>{/if}
    </div>
    {#if task.status === "in_progress" || task.status === "blocked" || task.status === "abandoned"}<span class="task-status">{statusLabel(task)}</span>{/if}
  {/snippet}
  {#if expanded}
    <div transition:slide={{ duration: duration() }}>
      <ol class="checklist">
        {#each tasks as task, index (index)}
          <li class:done={task.status === "completed"} class:abandoned={task.status === "abandoned"} class:active={task.status === "in_progress"} class:blocked={task.status === "blocked"} aria-current={task.status === "in_progress" ? "step" : undefined}>
            {#if task.phase && task.phase !== tasks[index - 1]?.phase}<div class="phase"><span>{task.phase}</span><span class="phase-line"></span></div>{/if}
            <div class="task-row">{@render taskDetails(task)}</div>
          </li>
        {/each}
      </ol>
    </div>
  {/if}
</section>
{/if}

<style>
  .todo-dock { position: relative; margin: 0 14px -22px; padding: 5px 12px 27px; border: 1px solid var(--composer-border); border-bottom: 0; border-radius: 18px 18px 0 0; background: color-mix(in srgb, var(--composer-bg) 70%, var(--bg)); font-size: var(--fs-sm); }
  header { display: flex; align-items: center; gap: 8px; min-width: 0; height: 28px; }
  .current-task { display: flex; flex: 1; align-items: center; gap: 8px; min-width: 0; }
  .current-text { padding: 0; border: 0; background: transparent; font: inherit; text-align: left; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text); }
  .list-label { flex: 1; min-width: 0; color: var(--text-2); white-space: nowrap; }
  .dismiss, .expand { display: flex; flex: 0 0 auto; align-items: center; justify-content: center; height: 28px; padding: 6px; border: 0; border-radius: 7px; background: transparent; color: var(--muted); }
  .dismiss:hover, .expand:hover { background: var(--panel-hover); color: var(--text); }
  .expand { gap: 4px; }
  .chevron { display: flex; transform: rotate(90deg); transition: transform 160ms ease; }
  .chevron.expanded { transform: rotate(-90deg); }
  .task-row { display: grid; grid-template-columns: 20px minmax(0, 1fr) auto; align-items: start; column-gap: 10px; padding: 7px 9px; border-radius: 8px; }
  .task-content { display: flex; flex-direction: column; gap: 4px; min-width: 0; }
  .phase { display: flex; align-items: center; gap: 10px; padding: 10px 9px 5px; color: var(--muted); font-size: var(--fs-xs); font-weight: 600; }
  .phase > span:first-child { min-width: 0; overflow-wrap: anywhere; }
  li:first-child .phase { padding-top: 3px; }
  .phase-line { flex: 1; min-width: 16px; height: 1px; background: var(--composer-border); }
  .task-text { color: var(--text); line-height: 1.5; overflow-wrap: anywhere; }
  .reason { color: var(--warn); font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  .task-mark { display: flex; flex: 0 0 20px; width: 20px; height: 20px; align-items: center; justify-content: center; }
  .done .task-text, .abandoned .task-text { color: var(--text-2); }
  .abandoned .task-text { text-decoration: line-through; text-decoration-color: var(--faint); }
  .active .task-row { background: var(--accent-soft); }
  .task-status { align-self: start; margin-top: 1px; padding: 0 6px; border-radius: 4px; color: var(--muted); font-size: 10px; line-height: 17px; white-space: nowrap; }
  .active .task-status { color: var(--accent); }
  .blocked .task-status { color: var(--warn); background: var(--warn-soft); }
  /* The strip reads as one braille meter: filled cells done, the live cell dancing, baselines waiting. */
  .pages { display: flex; flex: 0 1 auto; align-items: center; min-width: 18px; max-width: min(32%, 220px); overflow-x: auto; scrollbar-width: none; }
  .task-button { position: relative; display: flex; flex: 0 0 20px; justify-content: center; align-items: center; width: 20px; height: 28px; padding: 0; border: 0; border-radius: 5px; background: transparent; }
  .task-button:hover { background: var(--panel-hover); }
  .task-button[aria-pressed="true"]::after { content: ""; position: absolute; left: 5px; right: 5px; bottom: 1px; height: 2px; border-radius: 1px; background: currentColor; color: var(--text-2); opacity: .55; }
  .checklist { display: grid; gap: 2px; list-style: none; padding: 7px 0 3px; margin: 4px 0 0; border-top: 1px solid var(--composer-border); max-height: min(32vh, 280px); overflow-y: auto; scrollbar-width: thin; scrollbar-gutter: stable; }
  button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .current-text:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; border-radius: 2px; }
  @media (max-width: 600px) { .todo-dock { margin-inline: 8px; padding-inline: 10px; } header { gap: 4px; } .current-task { gap: 5px; } .expand { gap: 2px; padding-inline: 4px; } .task-row { column-gap: 8px; padding-inline: 6px; } .task-status { grid-column: 2; justify-self: start; margin-top: 3px; padding-left: 0; } .phase { padding-inline: 6px; } }
  @media (prefers-reduced-motion: reduce) { .chevron { transition: none; } }
</style>
