import type { TodoPhase, TodoStatus } from "@melonsmasher/noli-contracts";

export type TodoTask = {
  phase: string;
  text: string;
  status: TodoStatus;
  reason?: string;
};

/** Keep the native ordering and statuses; never infer completion from tool prose. */
export function flattenTodos(phases: TodoPhase[]): TodoTask[] {
  return phases.flatMap(phase => phase.tasks.map(task => ({
    phase: phase.name,
    text: task.content,
    status: task.status,
    reason: task.blocker ?? undefined,
  })));
}
