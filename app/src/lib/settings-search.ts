import { tick } from "svelte";
import { SETTINGS_SECTIONS, type SettingsSection } from "./settings-sections";

/** One searchable setting: `id` is the element (a SettingsSection or SettingsRow) the result reveals. */
export type SettingsSearchItem = { id: string; title: string; section: SettingsSection; terms?: string };

const item = (section: SettingsSection, id: string, title: string, terms?: string): SettingsSearchItem => ({ id, title, section, terms });

/** Every searchable setting, in nav order. Ids match the `id` props in lib/components/settings. */
export const SETTINGS_SEARCH_ITEMS: SettingsSearchItem[] = [
  item("general", "advisor-auto-respond", "Respond to advisor feedback automatically", "advisor feedback auto the agent acts on new advisor feedback uses extra model requests"),
  item("general", "tool-issue-reporting", "Tool issue reporting", "privacy consent report telemetry"),
  item("general", "follow-up-behavior-row", "Follow-up behavior", "steer queue send while working"),
  item("general", "external-terminal", "External terminal", "iterm terminal vim neovim editor"),
  item("general", "radio-setting", "Radio", "music player sidebar"),
  item("appearance", "theme-row", "Theme", "color vs code evergruv"),
  item("appearance", "theme-style", "Style", "dark light system day night mode"),
  item("appearance", "open-vsx-themes", "Find themes on Open VSX", "install marketplace theme"),
  item("appearance", "chat-width-row", "Chat width", "comfortable wide full messages composer"),
  item("appearance", "working-shelf", "Working shelf", "sidebar section running subagents agents"),
  item("appearance", "waiting-shelf", "Waiting shelf", "sidebar section background ci review watch"),
  item("appearance", "terminal-font-row", "Terminal font family", "font nerd jetbrains mono"),
  item("appearance", "predictive-echo", "Predictive echo", "terminal latency typing prediction"),
  item("appearance", "shell-integration", "Shell integration", "zsh bash hook terminal"),
  item("dictation", "dictation-enabled", "Enable dictation", "speech voice transcription"),
  item("dictation", "dictation-model-row", "Speech model", "parakeet whisper model download"),
  item("dictation", "dictation-microphone-row", "Microphone", "audio input device"),
  item("dictation", "dictation-mode-row", "Recording behavior", "toggle push to talk"),
  item("dictation", "dictation-shortcut", "Dictation keyboard shortcut", "hotkey key chord"),
  item("dictation", "dictation-auto-send", "Send after dictation", "auto send"),
  item("dictation", "dictation-models", "Speech models", "delete disk space download"),
  item("machines", "machines", "Machines", "rename icon reconnect update agent plugin home"),
  item("mesh", "mesh", "Mesh", "noli mesh pair tailscale devices servers clients"),
  item("models", "models-routing", "Routing policy", "account selection your order default approval mode default effort fallback triggers return to primary keep conversations together prompt caching composer"),
  item("models", "models-roles", "Model routing", "roles main fast deep thinking review advisor council plan commit model fallback chain"),
  item("models", "effort-levels", "Effort levels", "thinking reasoning low medium high"),
  item("models", "model-availability", "All-model & provider availability", "disable provider models"),
  item("models", "models-context", "Context", "auto-compaction extended context context window fills premium long-context pricing"),
  item("models", "prewalk", "Prewalk", "enable prewalk planning model shared model OMP role native one-shot planning implementation handoff"),
  item("models", "auto-inference", "Auto Inference", "enable auto inference use auto inference by default for new threads adds Auto to the model dropdown existing threads unchanged judge frontier"),
  item("provider_accounts", "device-picker", "Device picker order", "sort hide models picker model visibility"),
  item("provider_accounts", "provider-models", "Provider models", "catalog disable model favorite routing availability"),
  item("provider_accounts", "models-accounts", "Providers", "models accounts subscription api key sign in provider quota"),
  item("provider_accounts", "claude-usage-checks", "Check Claude usage in the background", "background usage polling claude usage checks quota limits no quota data"),
  item("providers", "compatible-endpoints", "Compatible endpoint models", "openai compatible endpoint profile"),
  item("providers", "generation-preferences", "Generation preferences", "temperature sampling top p"),
  item("providers", "agent-runtime-machine", "Agent runtime", "oh my pi omp native settings"),
  item("providers", "omp-tab-behavior", "Agent behavior", "oh my pi omp reasoning planning context"),
  item("providers", "omp-tab-tools", "Tools & services", "oh my pi omp search web fetch"),
  item("providers", "omp-tab-knowledge", "Memory", "oh my pi omp hindsight remember"),
  item("skills", "skills", "Skills", "bundled custom registry auto-learn expertise upload archive install disable"),
  item("providers", "omp-tab-plugins", "Plugins", "oh my pi omp extensions"),
  item("providers", "omp-tab-runtime", "Oh My Pi runtime", "omp version update install"),
  item("providers", "omp-tab-advanced", "Advanced native settings", "oh my pi omp resources workflows sync"),
  item("source_control", "forge-accounts", "Forge accounts", "noli forge source control github gitlab sign in connect token"),
  item("source_control", "forge-repositories", "Repositories", "git remote connected project"),
  item("source_control", "pull-requests", "Pull & merge requests", "settle merged pull merge requests settle closed pull merge requests settle when a pull merge request merges settle when a pull merge request is closed keep threads up to date as reviews merge or close"),
  item("source_control", "status-refresh", "Status refresh", "refresh interval poll how often repositories git forge idle"),
  item("source_control", "new-threads", "New threads", "workspace worktree checkout submodules"),
  item("source_control", "default-workspace", "Default workspace", "worktree checkout"),
  item("source_control", "submodules", "Submodules", "submodule policy recursive top level skip"),
  item("models", "commit-messages", "Commit message model", "commit messages fast fallback"),
  item("source_control", "ci-inputs", "CI inputs", "pipeline variables workflow inputs"),
  item("source_control", "repository-coordinator", "Repository coordinator", "domain writer admission"),
  item("source_control", "worktree-cleanup", "Worktree cleanup", "clean orphaned worktrees delete inactive worktrees delete merged worktrees delete unchanged worktrees retention days"),
  item("source_control", "omp-git-tools", "OMP Git tools", "git guard native"),
  item("source_control", "default-project-folder", "Default project folder", "directory path developer"),
  item("tasks", "automatic-start", "Automatic start", "noli tasks dispatcher issues labels budget"),
  item("tasks", "settle-inactive-threads", "Settle inactive threads", "days without activity quiet move quiet threads to settled after a few days"),
  item("tasks", "dismiss-task-lists", "Dismiss finished task lists", "delay hide a completed agent task list after this delay"),
  item("tasks", "tasks-native", "Native task settings", "advanced omp"),
  item("storage", "artifacts-and-logs", "Artifacts and logs", "delete old browser artifacts delete old rotated logs retention days cleanup disk space"),
  item("archived", "archived-threads", "Archived threads", "restore delete history"),
  item("diagnostics", "diagnostics-capture", "Verbose metadata capture", "diagnostics logging"),
  item("diagnostics", "diagnostics-timeline", "Event timeline", "diagnostics events filter"),
  item("diagnostics", "diagnostics-report", "Redacted report", "export copy download json"),
];

const LABELS = Object.fromEntries(SETTINGS_SECTIONS.map(section => [section.id, section.label])) as Record<SettingsSection, string>;
export const sectionLabel = (section: SettingsSection) => LABELS[section];

const normalize = (text: string) => text.toLowerCase().replace(/[^a-z0-9]+/g, " ").trim();

/**
 * Settings whose title, section or terms contain every word of the query, best first: an exact
 * title, then a title prefix, a title phrase, every word in the title, then a phrase anywhere.
 */
export function searchSettings(query: string, items: readonly SettingsSearchItem[] = SETTINGS_SEARCH_ITEMS): SettingsSearchItem[] {
  const needle = normalize(query);
  if (!needle) return [];
  const words = needle.split(" ");
  return items.flatMap((candidate, index) => {
    const title = normalize(candidate.title);
    const fields = [title, normalize(LABELS[candidate.section]), normalize(candidate.terms ?? "")];
    if (!words.every(word => fields.some(field => field.includes(word)))) return [];
    const rank = title === needle ? 5 : title.startsWith(needle) ? 4 : title.includes(needle) ? 3
      : words.every(word => title.includes(word)) ? 2 : fields.some(field => field.includes(needle)) ? 1 : 0;
    return [{ candidate, index, rank }];
  }).sort((a, b) => b.rank - a.rank || a.index - b.index).map(({ candidate }) => candidate);
}

export type SearchKeyResult = { active: number; action: "none" | "move" | "choose" | "clear" | "leave" };

/** The search box's keys: arrows move (wrapping), Enter chooses, Escape clears, then leaves the box. */
export function searchKey(key: string, query: string, active: number, count: number): SearchKeyResult {
  if (key === "Escape") return { active: 0, action: query ? "clear" : "leave" };
  if (!count) return { active: 0, action: "none" };
  if (key === "ArrowDown") return { active: (active + 1) % count, action: "move" };
  if (key === "ArrowUp") return { active: (active - 1 + count) % count, action: "move" };
  if (key === "Home") return { active: 0, action: "move" };
  if (key === "End") return { active: count - 1, action: "move" };
  if (key === "Enter") return { active, action: "choose" };
  return { active, action: "none" };
}

type ShortcutEvent = Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey" | "defaultPrevented" | "isComposing"> & { target: EventTarget | null };

/**
 * `/` (outside a text field) and ⌘F or Ctrl+F open settings search. Neither fires inside a dialog
 * or menu, where the keys belong to that surface, nor while a shortcut recorder is capturing
 * (`data-keybinding-capture`, such as Dictation's): it takes any chord as its new shortcut.
 */
export function isSearchShortcut(event: ShortcutEvent): boolean {
  if (event.defaultPrevented || event.isComposing || event.altKey) return false;
  const find = event.key.toLowerCase() === "f" && (event.metaKey || event.ctrlKey) && !event.shiftKey;
  const slash = event.key === "/" && !event.metaKey && !event.ctrlKey;
  if (!find && !slash) return false;
  const target = event.target as { tagName?: string; isContentEditable?: boolean; closest?: (selector: string) => unknown } | null;
  if (slash && target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || target.isContentEditable)) return false;
  return !target?.closest?.('dialog, [role="dialog"], [role="menu"], [role="listbox"]:not(#settings-search-results), [data-keybinding-capture]');
}

/**
 * Shows a search result: scrolls its row or section into view, focuses it and pulses it once.
 * The section must already be selected; rows that load asynchronously are waited for briefly.
 */
export async function revealSettingsTarget(id: string): Promise<boolean> {
  await tick();
  let target: HTMLElement | null = null;
  for (let frame = 0; frame < 60 && !(target = document.getElementById(id)); frame++) {
    const { promise, resolve } = Promise.withResolvers<void>();
    requestAnimationFrame(() => resolve());
    await promise;
  }
  if (!target) return false;
  const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
  // A tab result opens its tab; everything else is only focused.
  if (target.getAttribute("role") === "tab") target.click();
  if (!target.hasAttribute("tabindex")) target.setAttribute("tabindex", "-1");
  target.scrollIntoView({ block: "center", behavior: reduced ? "auto" : "smooth" });
  target.focus({ preventScroll: true });
  target.classList.remove("settings-search-target");
  if (!reduced) {
    void target.offsetWidth;
    target.classList.add("settings-search-target");
    target.addEventListener("blur", () => target.classList.remove("settings-search-target"), { once: true });
  }
  return true;
}
