const WORKING_KEY = "noli.sidebar.workingShelf";
const WAITING_KEY = "noli.sidebar.waitingShelf";

/** The sidebar's optional Working and Waiting shelves. Both are on unless turned off on this device. */
class SidebarPreferences {
  working = $state(true);
  waiting = $state(true);

  init(): () => void {
    const load = () => {
      try { this.working = localStorage.getItem(WORKING_KEY) !== "off"; }
      catch { this.working = true; }
      try { this.waiting = localStorage.getItem(WAITING_KEY) !== "off"; }
      catch { this.waiting = true; }
    };
    load();
    const sync = (event: StorageEvent) => { if (event.key === WORKING_KEY || event.key === WAITING_KEY || event.key === null) load(); };
    window.addEventListener("storage", sync);
    return () => window.removeEventListener("storage", sync);
  }

  setWorking(on: boolean) {
    this.working = on;
    remember(WORKING_KEY, on);
  }

  setWaiting(on: boolean) {
    this.waiting = on;
    remember(WAITING_KEY, on);
  }
}

function remember(key: string, on: boolean) {
  try {
    if (on) localStorage.removeItem(key);
    else localStorage.setItem(key, "off");
  } catch { /* Session preference works without storage. */ }
}

export const sidebarPreferences = new SidebarPreferences();
