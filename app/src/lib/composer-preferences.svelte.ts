import type { FollowUpBehavior } from "./composer-queue";

const STORAGE_KEY = "noli.composer.followUpBehavior";
class ComposerPreferences {
  followUpBehavior = $state<FollowUpBehavior>("queue");

  init(): () => void {
    const load = () => {
      try { this.followUpBehavior = localStorage.getItem(STORAGE_KEY) === "steer" ? "steer" : "queue"; }
      catch { /* Session-only preference. */ }
    };
    load();
    const storage = (event: StorageEvent) => { if (event.key === STORAGE_KEY || event.key === null) load(); };
    window.addEventListener("storage", storage);
    return () => window.removeEventListener("storage", storage);
  }

  setFollowUpBehavior(value: string): void {
    this.followUpBehavior = value === "steer" ? "steer" : "queue";
    try { localStorage.setItem(STORAGE_KEY, this.followUpBehavior); } catch { /* Session-only preference. */ }
  }
}
export const composerPreferences = new ComposerPreferences();
