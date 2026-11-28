import type { NoticeLevel } from "@melonsmasher/noli-contracts";
import { UiError } from "./api";

export interface ToastAction {
  label: string;
  run: () => void | Promise<void>;
}

export interface Toast {
  id: number;
  level: NoticeLevel;
  message: string;
  /** Small secondary line, e.g. an error class/code. */
  detail?: string;
  action?: ToastAction;
}

const AUTO_DISMISS_MS: Record<NoticeLevel, number> = {
  info: 5000,
  warning: 8000,
  error: 10000,
};

class ToastStore {
  items = $state<Toast[]>([]);
  #next = 1;
  #timers = new Map<number, number>();

  push(toast: Omit<Toast, "id">): number {
    const id = this.#next++;
    this.items.push({ ...toast, id });
    // Toasts with an action stay until the user acts or dismisses.
    if (!toast.action) {
      this.#timers.set(
        id,
        window.setTimeout(() => this.dismiss(id), AUTO_DISMISS_MS[toast.level]),
      );
    }
    return id;
  }

  dismiss(id: number): void {
    clearTimeout(this.#timers.get(id));
    this.#timers.delete(id);
    const idx = this.items.findIndex((t) => t.id === id);
    if (idx >= 0) this.items.splice(idx, 1);
  }

  /** Shows a failed call (or anything else thrown) as a toast. */
  error(err: unknown, context?: string): void {
    if (err instanceof UiError) {
      this.push({
        level: "error",
        message: context ? `${context}: ${err.message}` : err.message,
        detail: `${err.class}/${err.code}`,
      });
      return;
    }
    const message = err instanceof Error ? err.message : String(err);
    this.push({ level: "error", message: context ? `${context}: ${message}` : message });
  }
}

export const toasts = new ToastStore();
