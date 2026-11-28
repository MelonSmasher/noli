import budgets from "./budgets.json";

export interface OpeningWindow {
  clickToFrameMs: number[];
  longTasks: number[];
  frames: { count: number; p95: number; max: number; over50ms: number };
}
export interface QualificationCheck {
  name: string;
  value: number | boolean | null;
  budget: number | boolean;
  pass: boolean;
}

/** Each history opening is judged independently, never diluted by typing. */
export function openingChecks(openings: (OpeningWindow | null)[]): QualificationCheck[] {
  const complete = openings.every(open => open !== null && open.clickToFrameMs.length > 0 && open.frames.count > 1);
  const clicks = Math.max(0, ...openings.flatMap(open => open?.clickToFrameMs ?? []));
  const frames = Math.max(0, ...openings.map(open => open?.frames.p95 ?? 0));
  const tasks = Math.max(0, ...openings.map(open => open?.longTasks.filter(ms => ms > budgets.longTaskMs).length ?? 0));
  return [
    { name: "opening samples complete", value: complete, budget: true, pass: complete },
    { name: "worst opening click-to-frame ms", value: clicks, budget: budgets.inputToPaintP95Ms, pass: clicks < budgets.inputToPaintP95Ms },
    { name: "worst opening p95 frame interval ms", value: frames, budget: budgets.frameIntervalP95Ms, pass: frames < budgets.frameIntervalP95Ms },
    { name: `worst opening long tasks >${budgets.longTaskMs} ms`, value: tasks, budget: budgets.maxLongTasksOverBudget, pass: tasks <= budgets.maxLongTasksOverBudget },
  ];
}

export interface NativeSampling {
  error?: unknown;
  startup?: { error?: unknown; signal?: string; pollIntervalMs?: number; setupMsBeforeSpawn?: number };
  idleError?: unknown;
  sampling?: { expected: number; completed: number };
}
/** Startup, idle and every requested interval are required for qualification. */
export function nativeFailures(report: NativeSampling): string[] {
  const failures: string[] = [];
  if (report.error) failures.push(String(report.error));
  if (report.startup?.error) failures.push(String(report.startup.error));
  if (report.idleError) failures.push(String(report.idleError));
  if (!report.sampling || report.sampling.completed !== report.sampling.expected) failures.push("incomplete idle sampling");
  return failures;
}
export interface NativePhaseWindow {
  ordinary: boolean;
  inputSamples: number;
  inputP95Ms: number | null;
  draftChanged: boolean;
  frameSamples: number;
  frameP95Ms: number | null;
  longTasks: number[] | null;
  frameGaps: number[];
  mainThread: { samples: number; dispatchP95Ms: number | null; dispatchMaxMs: number; commandSamples: number; commandMaxMs: number; dropped: number };
  markdown: { markdown: Record<string, number> };
  queue: { samples: number; maxPendingBytes: number; maxUnackedBytes: number; maxOldestMs: number };
}
/** WebKit uses measured frame gaps when Long Tasks API entries are unavailable. */
export function nativePhaseChecks(window: NativePhaseWindow, options: { input?: boolean; hidden?: boolean; historical?: boolean }): QualificationCheck[] {
  const complete = window.frameSamples > 1 && window.queue.samples > 0 && (!options.input || window.inputSamples > 0);
  const tasks = window.longTasks === null
    ? window.frameGaps.filter(ms => ms > budgets.longTaskMs).reduce((sum, ms) => sum + Math.floor(ms / budgets.longTaskMs), 0)
    : window.longTasks.filter(ms => ms > budgets.longTaskMs).length;
  const checks: QualificationCheck[] = [
    { name: "native phase samples complete", value: complete, budget: true, pass: complete },
    { name: "native composer edits applied", value: !options.input || window.draftChanged, budget: true, pass: !options.input || window.draftChanged },
    { name: "native queue pending bytes", value: window.queue.maxPendingBytes, budget: budgets.delivery.pendingBytes, pass: window.queue.maxPendingBytes <= budgets.delivery.pendingBytes },
    { name: "native queued event age ms", value: window.queue.maxOldestMs, budget: budgets.delivery.maxEventAgeMs, pass: window.queue.maxOldestMs <= budgets.delivery.maxEventAgeMs },
  ];
  if (window.ordinary) {
    // One event larger than BATCH_BYTES is admitted alone by design (delivery.rs);
    // only the separately reported one-off phase may hold a single oversized frame.
    checks.push({ name: "native queue unacknowledged bytes", value: window.queue.maxUnackedBytes, budget: budgets.delivery.batchBytes, pass: window.queue.maxUnackedBytes <= budgets.delivery.batchBytes });
    checks.push({ name: "native p95 frame interval ms", value: window.frameP95Ms, budget: budgets.frameIntervalP95Ms, pass: window.frameP95Ms !== null && window.frameP95Ms < budgets.frameIntervalP95Ms });
    checks.push({ name: window.longTasks === null ? `native frame-gap ${budgets.longTaskMs}ms quanta (conservative WebKit task proxy)` : `native long tasks >${budgets.longTaskMs} ms`, value: tasks, budget: budgets.maxLongTasksOverBudget, pass: tasks <= budgets.maxLongTasksOverBudget });
    checks.push({ name: "shell main-loop samples complete", value: window.mainThread.samples, budget: 1, pass: window.mainThread.samples > 1 && window.mainThread.dropped === 0 });
    checks.push({ name: "shell main-loop p95 dispatch ms", value: window.mainThread.dispatchP95Ms, budget: budgets.inputToPaintP95Ms, pass: window.mainThread.dispatchP95Ms !== null && window.mainThread.dispatchP95Ms < budgets.inputToPaintP95Ms });
    checks.push({ name: "shell main-loop maximum dispatch ms", value: window.mainThread.dispatchMaxMs, budget: budgets.longTaskMs, pass: window.mainThread.dispatchMaxMs <= budgets.longTaskMs });
    checks.push({ name: "shell synchronous invoke samples complete", value: window.mainThread.commandSamples, budget: 1, pass: window.mainThread.commandSamples > 0 });
    checks.push({ name: "shell maximum synchronous invoke ms", value: window.mainThread.commandMaxMs, budget: budgets.longTaskMs, pass: window.mainThread.commandMaxMs <= budgets.longTaskMs });
    if (options.input) checks.push({ name: "native p95 input-to-frame ms", value: window.inputP95Ms, budget: budgets.inputToPaintP95Ms, pass: window.inputP95Ms !== null && window.inputP95Ms < budgets.inputToPaintP95Ms });
  }
  if (options.hidden || options.historical) {
    const parses = Object.values(window.markdown.markdown).reduce((sum, count) => sum + count, 0);
    checks.push({ name: options.hidden ? "hidden Markdown parses" : "unrelated historical Markdown parses", value: parses, budget: 0, pass: parses === 0 });
  }
  return checks;
}

export function nativeFreshnessChecks(agesMs: readonly number[]): QualificationCheck[] {
  const complete = agesMs.length > 1 && agesMs.every(age => Number.isFinite(age) && age >= 0);
  const maximum = agesMs.length ? Math.max(...agesMs) : null;
  return [
    { name: "native producer-to-DOM samples complete", value: agesMs.length, budget: 2, pass: complete },
    { name: "native observed producer-to-DOM age ms", value: maximum, budget: budgets.delivery.maxEventAgeMs, pass: complete && maximum !== null && maximum <= budgets.delivery.maxEventAgeMs },
  ];
}

/** Gate WebView-to-native invoke time, not the external controller round trip. */
export function nativeServerReadChecks(invokeMs: readonly number[]): QualificationCheck[] {
  const complete = invokeMs.length >= 2 && invokeMs.every(ms => Number.isFinite(ms) && ms >= 0);
  const maximum = invokeMs.length ? Math.max(...invokeMs) : null;
  return [
    { name: "native in-page server-read samples complete", value: invokeMs.length, budget: 2, pass: complete },
    { name: "native in-page server-read maximum ms", value: maximum, budget: 100, pass: complete && maximum !== null && maximum < 100 },
  ];
}

export function nativeProducerMode(marker: string, afterTool: boolean, toolsDeclared: boolean): "summary" | "huge" | "log" | "stream" | "short" {
  if (!toolsDeclared) return "summary";
  if (marker.includes("QUALIFICATION-LARGE")) return "huge";
  if (marker.includes("QUALIFICATION-LOG") && !afterTool) return "log";
  if (marker.includes("QUALIFICATION-STREAM")) return "stream";
  return "short";
}

/** The native dictation_stop command resolves a DictationText object, not a string. */
export function nativeDictationStopSucceeded(value: Record<string, unknown>): boolean {
  const transcript = value.text;
  return value.pending === false && !value.error && transcript !== null && typeof transcript === "object" && "text" in transcript && typeof transcript.text === "string" && transcript.text.trim().length > 0;
}

/** Accepted commands alone do not prove that independent producers are running. */
export function nativeBackgroundChecks(control: { distinctWorkspaces: number; activeProducers: number; streamRequests: number }): QualificationCheck[] {
  return [
    { name: "native independent workspaces", value: control.distinctWorkspaces, budget: 10, pass: control.distinctWorkspaces === 10 },
    { name: "native simultaneous background producers", value: control.activeProducers, budget: 9, pass: control.activeProducers >= 9 },
    { name: "native upstream streaming requests", value: control.streamRequests, budget: 9, pass: control.streamRequests >= 9 },
  ];
}

/** Deterministic 4 MiB payload without triggering OMP's repeated-content guard. */
export function nativeHugeFixture(): string {
  return Array.from({ length: (4 << 20) / 64 }, (_, index) => new Bun.CryptoHasher("sha256").update(`noli-native-qualification-${index}`).digest("hex")).join("");
}


/** One output per absolute deadline; delays cannot terminate the workload early. */
export function scheduleToolOutput(updates: number, bytes: number, durationMs: number, emit: (output: string) => void, now: () => number = performance.now.bind(performance), timer: (run: () => void, delay: number) => unknown = setTimeout): Promise<void> {
  const line = "test result: ok. 412 passed; 0 failed; 3 ignored; finished in 2.31s\n";
  const full = line.repeat(Math.ceil(bytes / line.length)).slice(0, bytes);
  const start = now();
  const { promise, resolve } = Promise.withResolvers<void>();
  let step = 0;
  const run = () => {
    step++;
    emit(full.slice(0, Math.ceil(bytes * step / updates)));
    if (step === updates) resolve();
    else timer(run, Math.max(0, start + durationMs * (step + 1) / updates - now()));
  };
  timer(run, durationMs / updates);
  return promise;
}

export interface ChildStats {
  outputCalls: number; outputBytes: number; rosterReads: number; rosterTicks: number;
  events: number; appendedSpans: number; appendedBytes: number; seededHistories: number; seededBytes: number;
  lifecycleEvents: number; lifecycleStarted: number; lifecycleFinished: number; lifecycleChildren: number;
  outputByAgent: Record<string, { calls: number; bytes: number }>;
}
export interface ChildWindow {
  stats: ChildStats;
  counters: Record<string, number>;
  selectedId?: string;
  selectedEvents: number;
}
export function childStatsDelta(after: ChildStats, before: ChildStats): ChildStats {
  const diff = { ...after, outputByAgent: {} as ChildStats["outputByAgent"] };
  for (const key of ["outputCalls", "outputBytes", "rosterReads", "rosterTicks", "events", "appendedSpans", "appendedBytes", "seededHistories", "seededBytes", "lifecycleEvents", "lifecycleStarted", "lifecycleFinished", "lifecycleChildren"] as const) diff[key] -= before[key];
  for (const [id, row] of Object.entries(after.outputByAgent)) diff.outputByAgent[id] = { calls: row.calls - (before.outputByAgent[id]?.calls ?? 0), bytes: row.bytes - (before.outputByAgent[id]?.bytes ?? 0) };
  return diff;
}
/** `fixture` is the scenario's synthetic roster: every child history is seeded at its full size. */
export function childOpeningChecks(stats: ChildStats, fixture: { agents: number; childHistoryKb: number }): QualificationCheck[] {
  return [
    { name: "child fixture cached histories", value: stats.seededHistories, budget: fixture.agents, pass: stats.seededHistories === fixture.agents && stats.seededBytes > fixture.agents * fixture.childHistoryKb * 1024 * 0.8 },
    { name: "unselected opening agents.output calls", value: stats.outputCalls, budget: budgets.children.openOutputCalls, pass: stats.outputCalls <= budgets.children.openOutputCalls },
    { name: "unselected opening agents.output bytes", value: stats.outputBytes, budget: budgets.children.openOutputBytes, pass: stats.outputBytes <= budgets.children.openOutputBytes },
  ];
}
/** Positive producer/read samples are mandatory; an idle or broken fixture cannot pass. */
export function childWindowChecks(window: ChildWindow, churn: boolean): QualificationCheck[] {
  const { stats, counters, selectedId, selectedEvents } = window;
  const complete = stats.rosterReads >= 2 && stats.rosterTicks >= 2 && (!churn || stats.events >= 24 && stats.appendedSpans === stats.events);
  const checks: QualificationCheck[] = [
    { name: "child producer and roster samples complete", value: complete, budget: true, pass: complete },
    { name: "progress-only child metadata writes", value: counters["children.saveMetadata"] ?? 0, budget: budgets.children.progressMetadataWrites, pass: (counters["children.saveMetadata"] ?? 0) === budgets.children.progressMetadataWrites },
  ];
  if (!selectedId) {
    checks.push({ name: "hidden child agents.output calls", value: stats.outputCalls, budget: budgets.children.hiddenOutputCalls, pass: stats.outputCalls === budgets.children.hiddenOutputCalls });
    const projects = (counters["history.project"] ?? 0) + (counters["history.update"] ?? 0);
    checks.push({ name: "progress-only history projections", value: projects, budget: budgets.children.progressHistoryProjects, pass: projects === budgets.children.progressHistoryProjects });
    for (const counter of ["children.loadHistory", "children.readHistory", "children.saveHistory"]) checks.push({ name: `hidden ${counter}`, value: counters[counter] ?? 0, budget: 0, pass: (counters[counter] ?? 0) === 0 });
  } else {
    const reads = stats.outputByAgent[selectedId]?.calls ?? 0;
    const hidden = Object.entries(stats.outputByAgent).filter(([id]) => id !== selectedId).reduce((sum, [, row]) => sum + row.calls, 0);
    const bytesPerEvent = selectedEvents > 0 ? stats.outputBytes / selectedEvents : null;
    checks.push({ name: "selected child incremental reads observed", value: reads, budget: 2, pass: reads >= 2 && selectedEvents >= 2 && (counters["children.readHistory"] ?? 0) >= 2 });
    checks.push({ name: "unselected siblings agents.output calls", value: hidden, budget: 0, pass: hidden === 0 });
    checks.push({ name: "selected child agents.output bytes per changed span", value: bytesPerEvent, budget: budgets.children.selectedBytesPerEvent, pass: bytesPerEvent !== null && bytesPerEvent > 0 && bytesPerEvent <= budgets.children.selectedBytesPerEvent });
  }
  return checks;
}

export function childPersistenceChecks(window: ChildWindow, windowMs: number): QualificationCheck[] {
  const writes = window.counters["children.saveHistory"] ?? 0;
  const limit = Math.ceil(windowMs / budgets.children.historyQuietMs) + 1;
  return [
    { name: "persistence burst exceeds quiet-window write allowance", value: window.selectedEvents, budget: limit + 1, pass: windowMs >= 11000 && window.selectedEvents > limit },
    { name: "selected child burst history saves", value: writes, budget: limit, pass: writes <= limit },
  ];
}

export function childLifecycleChecks(window: ChildWindow, windowMs: number): QualificationCheck[] {
  const { stats, counters } = window;
  const limit = Math.ceil(windowMs / budgets.children.metadataQuietMs) + 1;
  const complete = windowMs >= 11000 && stats.rosterReads >= 2 && stats.lifecycleEvents > limit && stats.lifecycleChildren >= 300 && stats.lifecycleStarted >= stats.lifecycleEvents && stats.lifecycleFinished >= stats.lifecycleEvents - 1;
  return [
    { name: "lifecycle producer samples complete", value: complete, budget: true, pass: complete },
    { name: "lifecycle history projections observed", value: counters["history.update"] ?? 0, budget: 2, pass: (counters["history.update"] ?? 0) >= 2 },
    { name: "lifecycle full history projections", value: counters["history.project"] ?? 0, budget: 0, pass: (counters["history.project"] ?? 0) === 0 },
    { name: "lifecycle child metadata saves", value: counters["children.saveMetadata"] ?? 0, budget: limit, pass: (counters["children.saveMetadata"] ?? 0) <= limit },
    { name: "lifecycle hidden child output calls", value: stats.outputCalls, budget: 0, pass: stats.outputCalls === 0 },
  ];
}
