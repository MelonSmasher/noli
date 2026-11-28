import { isTauri } from "@tauri-apps/api/core";
import { listEditors, openEditor } from "./api";
import { orderedEditors, type EditorInfo } from "./editors";
import { toasts } from "./toasts.svelte";

const STORAGE_KEY = "noli.last-editor";
class Editors {
  catalog = $state<EditorInfo[]>([]);
  lastUsed = $state<string | null>(null);
  preferredTerminal = $state<string | null>(null);
  setTerminal(id: string): void {
    this.preferredTerminal = id || null;
    try { if (id) localStorage.setItem("noli.terminal", id); else localStorage.removeItem("noli.terminal"); } catch { /* Session-only preference. */ }
  }
  loading = $state(false);
  launching = $state(false);
  error = $state<string | null>(null);

  init(): () => void {
    try { this.lastUsed = localStorage.getItem(STORAGE_KEY); } catch { /* Session-only preference. */ }
    try { this.preferredTerminal = localStorage.getItem("noli.terminal"); } catch { /* Session-only preference. */ }
    if (isTauri()) void this.refresh();
    const focus = () => { if (isTauri()) void this.refresh(); };
    const storage = (event: StorageEvent) => {
      if (event.key === "noli.terminal" || event.key === null) {
        try { this.preferredTerminal = localStorage.getItem("noli.terminal"); } catch { /* Session-only preference. */ }
      }
      if (event.key === STORAGE_KEY || event.key === null) {
        try { this.lastUsed = localStorage.getItem(STORAGE_KEY); } catch { /* Session-only preference. */ }
      }
    };
    window.addEventListener("focus", focus);
    window.addEventListener("storage", storage);
    return () => { window.removeEventListener("focus", focus); window.removeEventListener("storage", storage); };
  }

  async refresh(): Promise<void> {
    if (this.loading) return;
    this.loading = true;
    try { this.catalog = await listEditors(); this.error = null; }
    catch (error) { this.error = error instanceof Error ? error.message : String(error); }
    finally { this.loading = false; }
  }

  available(remote: boolean, remoteEditors: string[] = []): EditorInfo[] {
    return orderedEditors(this.catalog, this.lastUsed, remote, remoteEditors);
  }

  async open(editor: EditorInfo, machineId: string, path: string): Promise<boolean> {
    if (this.launching) return false;
    this.launching = true;
    try {
      await openEditor(machineId, editor.id, path, this.preferredTerminal);
      this.lastUsed = editor.id;
      try { localStorage.setItem(STORAGE_KEY, editor.id); } catch { /* Session-only preference. */ }
      return true;
    } catch (error) { toasts.error(error, `Open in ${editor.name}`); return false; }
    finally { this.launching = false; }
  }
}
export const editors = new Editors();
