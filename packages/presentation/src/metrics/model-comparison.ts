import type { ModelComparison, ModelComparisonPair } from "@melonsmasher/noli-contracts";

// Derivations and the request lifecycle behind the cost-against-intelligence view.
// The comparison itself is computed server-side (`models.comparison`); nothing here
// re-ranks or filters pairs.

export type CostScale = "linear" | "log";

export function comparisonPairKey(pair: ModelComparisonPair): string {
  return `${pair.model}\0${pair.effort}\0${pair.record_id}`;
}

export interface ComparisonOverview {
  /** Pairs on the best-value line, in server order. */
  frontier: ModelComparisonPair[];
  /** Highest intelligence; cheaper wins a tie, then the earlier pair. */
  smartest: ModelComparisonPair | null;
  /** Cheapest pair on the best-value line; the earlier pair wins a tie. */
  cheapest: ModelComparisonPair | null;
}

export function comparisonOverview(pairs: readonly ModelComparisonPair[]): ComparisonOverview {
  const frontier = pairs.filter(pair => pair.frontier);
  const smartest = pairs.reduce<ModelComparisonPair | null>((best, pair) => !best || pair.intelligence_milli > best.intelligence_milli || pair.intelligence_milli === best.intelligence_milli && pair.cost_per_task_micros < best.cost_per_task_micros ? pair : best, null);
  const cheapest = frontier.reduce<ModelComparisonPair | null>((best, pair) => !best || pair.cost_per_task_micros < best.cost_per_task_micros ? pair : best, null);
  return { frontier, smartest, cheapest };
}

export interface ComparisonSelection {
  /** Index of the selected pair, or 0 when the selection is gone (the roving focus target). */
  index: number;
  selected: ModelComparisonPair | null;
  /** The hovered pair, else the selected one: what the detail panel shows. */
  inspected: ModelComparisonPair | null;
}

export function comparisonSelection(pairs: readonly ModelComparisonPair[], selectedKey: string | null, hoverKey: string | null): ComparisonSelection {
  const index = Math.max(0, pairs.findIndex(pair => comparisonPairKey(pair) === selectedKey));
  const selected = pairs[index] ?? null;
  return { index, selected, inspected: pairs.find(pair => comparisonPairKey(pair) === hoverKey) ?? selected };
}

/** A stable colour per model: models sorted by id, spaced by the golden angle. */
export function comparisonModelColors(pairs: readonly ModelComparisonPair[]): Map<string, string> {
  return new Map([...new Set(pairs.map(pair => pair.model))].sort().map((model, index) => [model, `hsl(${index * 137.508 % 360} 62% 58%)`]));
}

/** The catalog's provider for a model, else the `provider/` prefix of its id. */
export function comparisonProvider(model: string, catalogProviders: ReadonlyMap<string, string | undefined>): string | undefined {
  return catalogProviders.get(model) ?? (model.includes("/") ? model.slice(0, model.indexOf("/")) : undefined);
}

export function comparisonEffort(value: string, labels: Readonly<Record<string, string>>): string {
  return labels[value] ?? value.replaceAll("_", " ");
}

export function comparisonScore(intelligenceMilli: number): string {
  return (intelligenceMilli / 1000).toLocaleString(undefined, { maximumFractionDigits: 3 });
}

export function comparisonDollars(value: number): string {
  return new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: value > 0 && value < 0.01 ? 6 : 4 }).format(value);
}

export function comparisonCost(micros: number): string {
  return comparisonDollars(micros / 1_000_000);
}

export function describeComparisonPair(pair: ModelComparisonPair, effortLabels: Readonly<Record<string, string>>): string {
  return `${pair.name}, ${comparisonEffort(pair.effort, effortLabels)} effort: ${comparisonCost(pair.cost_per_task_micros)} per benchmark task, intelligence ${comparisonScore(pair.intelligence_milli)}, ${pair.frontier ? "on the best-value line" : "off the best-value line"}${pair.judge_candidate ? ", on Judge's shortlist" : ""}`;
}

export interface ComparisonChartTick {
  x: number;
  y: number;
  /** Intelligence at this horizontal grid line. */
  intelligence: string;
  /** Dollars at this vertical position on the cost axis. */
  cost: string;
}

export interface ComparisonChart {
  width: number;
  height: number;
  left: number;
  right: number;
  top: number;
  bottom: number;
  ticks: ComparisonChartTick[];
  /** Polyline through the best-value pairs, cheapest first. */
  frontierPoints: string;
  /** Wide enough to label best-value points. */
  pointLabels: boolean;
  x(pair: ModelComparisonPair): number;
  y(pair: ModelComparisonPair): number;
  /** The label would overflow the right edge, so it ends at the point instead. */
  labelEnd(pair: ModelComparisonPair): boolean;
}

const HEIGHT = 380, LEFT = 54, RIGHT = 28, TOP = 30, BOTTOM = 58;

// Finer than 1/2/5 so the most expensive option lands near the right edge, not mid-chart.
function tightStep(value: number): number {
  const power = 10 ** Math.floor(Math.log10(value));
  return ([1, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].find(step => step * power >= value) ?? 10) * power;
}
function niceStep(value: number): number {
  const power = 10 ** Math.floor(Math.log10(value));
  const fraction = value / power;
  return (fraction <= 1 ? 1 : fraction <= 2 ? 2 : fraction <= 5 ? 5 : 10) * power;
}

/** Scatter geometry: cost per task (linear or log1p) across, intelligence up, for a plot `width` pixels wide. */
export function comparisonChart(pairs: readonly ModelComparisonPair[], width: number, costScale: CostScale): ComparisonChart {
  const steps = width < 440 ? 3 : 5;
  const xStep = tightStep(Math.max(0.000001, ...pairs.map(pair => pair.cost_per_task_micros / 1_000_000)) * 1.08 / steps);
  const xMax = xStep * steps;
  const logCostMax = Math.log1p(xMax);
  const minIntelligence = pairs.length ? Math.min(...pairs.map(pair => pair.intelligence_milli / 1000)) : 0;
  const maxIntelligence = pairs.length ? Math.max(...pairs.map(pair => pair.intelligence_milli / 1000)) : 1;
  const yStep = niceStep(Math.max(1, maxIntelligence - minIntelligence) * 1.25 / steps);
  const yMin = pairs.length ? Math.max(0, Math.floor((minIntelligence - yStep * 0.5) / yStep) * yStep) : 0;
  const yMax = pairs.length ? Math.max(yMin + yStep * steps, Math.ceil(maxIntelligence / yStep) * yStep) : 1;
  const x = (pair: ModelComparisonPair) => LEFT + (costScale === "log" ? Math.log1p(pair.cost_per_task_micros / 1_000_000) / logCostMax : pair.cost_per_task_micros / 1_000_000 / xMax) * (width - LEFT - RIGHT);
  const y = (pair: ModelComparisonPair) => HEIGHT - BOTTOM - (pair.intelligence_milli / 1000 - yMin) / (yMax - yMin) * (HEIGHT - TOP - BOTTOM);
  const ticks = Array.from({ length: steps + 1 }, (_, index): ComparisonChartTick => ({
    x: LEFT + index / steps * (width - LEFT - RIGHT),
    y: HEIGHT - BOTTOM - index / steps * (HEIGHT - TOP - BOTTOM),
    intelligence: (yMin + index / steps * (yMax - yMin)).toLocaleString(undefined, { maximumFractionDigits: 2 }),
    cost: comparisonDollars(index === 0 ? 0 : costScale === "log" ? Math.expm1(index / steps * logCostMax) : index * xStep),
  }));
  const frontierPoints = pairs.filter(pair => pair.frontier)
    .sort((a, b) => a.cost_per_task_micros - b.cost_per_task_micros || a.intelligence_milli - b.intelligence_milli)
    .map(pair => `${x(pair)},${y(pair)}`).join(" ");
  return {
    width, height: HEIGHT, left: LEFT, right: RIGHT, top: TOP, bottom: BOTTOM, ticks, frontierPoints,
    pointLabels: width >= 440, x, y, labelEnd: pair => x(pair) > width - 170,
  };
}

export interface ComparisonViewState {
  /** The last answer, kept on screen while a refresh is pending. */
  comparison: ModelComparison | null;
  /** The machine that produced `comparison`; "" when there is none. */
  answeredMachine: string;
  loading: boolean;
  /** The machine's server predates `models.comparison`. */
  unavailable: boolean;
  error: string;
  selectedKey: string | null;
  hoverKey: string | null;
}

/** The machine the view shows right now. */
export interface ComparisonTarget { machineId: string; connected: boolean }

export interface ComparisonLoaderHost {
  target(): ComparisonTarget;
  /** Ask `machineId` for `models.comparison`. */
  request(machineId: string): Promise<ModelComparison>;
  /** The failure means the server cannot compare models at all, rather than this request failing. */
  unavailable(failure: unknown): boolean;
  /** Receives every new state; the previous state object is never mutated. */
  publish(state: ComparisonViewState): void;
}

/** What the view shows: only a connected machine's own answer. */
export function visibleComparison(state: ComparisonViewState, target: ComparisonTarget): ModelComparison | null {
  return target.connected && state.answeredMachine === target.machineId ? state.comparison : null;
}

/**
 * One view's comparison requests. A newer request, a machine change or a disconnect
 * supersedes every earlier response; a refresh of the same machine keeps the previous
 * answer and selection visible until its replacement arrives.
 */
export class ComparisonLoader {
  #generation = 0;
  #state: ComparisonViewState = { comparison: null, answeredMachine: "", loading: false, unavailable: false, error: "", selectedKey: null, hoverKey: null };
  readonly #host: ComparisonLoaderHost;

  constructor(host: ComparisonLoaderHost) { this.#host = host; }

  get state(): ComparisonViewState { return this.#state; }

  #set(patch: Partial<ComparisonViewState>): void {
    this.#state = { ...this.#state, ...patch };
    this.#host.publish(this.#state);
  }

  /** Something the comparison depends on changed (machine, connection, policy, accounts, catalogs, explicit refresh). */
  invalidate(): void {
    const { machineId, connected } = this.#host.target();
    this.#generation++;
    const cleared = !connected || this.#state.answeredMachine !== machineId ? { comparison: null, answeredMachine: "", selectedKey: null, hoverKey: null } : {};
    this.#set({ ...cleared, error: "", unavailable: false, loading: false });
    if (connected) void this.load(machineId);
  }

  /** The view stopped watching its inputs; responses still in flight are dropped. */
  release(): void { this.#generation++; }

  async load(machineId: string = this.#host.target().machineId): Promise<void> {
    const request = ++this.#generation;
    this.#set({ loading: true, error: "", unavailable: false });
    const current = () => {
      const target = this.#host.target();
      return request === this.#generation && machineId === target.machineId && target.connected;
    };
    try {
      const next = await this.#host.request(machineId);
      if (!current()) return;
      const { selectedKey } = this.#state;
      const kept = next.pairs.some(pair => comparisonPairKey(pair) === selectedKey);
      this.#set({ comparison: next, answeredMachine: machineId, unavailable: false, selectedKey: kept ? selectedKey : next.pairs[0] ? comparisonPairKey(next.pairs[0]) : null, hoverKey: null });
    } catch (failure) {
      if (!current()) return;
      const unavailable = this.#host.unavailable(failure);
      this.#set({ comparison: null, answeredMachine: "", unavailable, error: unavailable ? "" : failure instanceof Error ? failure.message : String(failure) });
    } finally {
      if (request === this.#generation && machineId === this.#host.target().machineId) this.#set({ loading: false });
    }
  }

  select(pair: ModelComparisonPair): void { this.#set({ selectedKey: comparisonPairKey(pair), hoverKey: null }); }

  hover(pair: ModelComparisonPair | null): void { this.#set({ hoverKey: pair && comparisonPairKey(pair) }); }
}
