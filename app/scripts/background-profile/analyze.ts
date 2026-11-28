#!/usr/bin/env bun
// Tabular measurements + sampled CPU attribution. Reads only harness JSON.
export {};
interface CpuNode { id: number; callFrame: { functionName: string; url: string }; children?: number[] }
interface CpuProfile { nodes: CpuNode[]; samples?: number[]; timeDeltas?: number[] }
function record(value: unknown): value is Record<string, unknown> { return typeof value === 'object' && value !== null && !Array.isArray(value); }
function field(value: unknown, name: string): unknown { return record(value) ? value[name] : undefined; }
function cpuProfile(value: unknown): value is CpuProfile { return record(value) && Array.isArray(value.nodes) && value.nodes.every(node => record(node) && typeof node.id === 'number' && record(node.callFrame) && typeof node.callFrame.functionName === 'string' && typeof node.callFrame.url === 'string'); }
function cpuSummary(profile: CpuProfile) {
  const self = new Map<number, number>(), inclusive = new Map<number, number>(), parent = new Map<number, number>();
  for (const node of profile.nodes) for (const child of node.children ?? []) parent.set(child, node.id);
  for (let i = 0; i < (profile.samples?.length ?? 0); i++) {
    let id: number | undefined = profile.samples?.[i]; const ms = (profile.timeDeltas?.[i] ?? 1000) / 1000;
    if (id === undefined) continue;
    self.set(id, (self.get(id) ?? 0) + ms);
    while (id !== undefined) { inclusive.set(id, (inclusive.get(id) ?? 0) + ms); id = parent.get(id); }
  }
  return profile.nodes.map(node => ({ function: node.callFrame.functionName || '(anonymous)', url: node.callFrame.url.split('/').at(-1), selfMs: self.get(node.id) ?? 0, inclusiveMs: inclusive.get(node.id) ?? 0 })).sort((a, b) => b.selfMs - a.selfMs).slice(0, 20);
}
for (const filename of process.argv.slice(2)) {
  const document: unknown = JSON.parse(await Bun.file(filename).text());
  const entries = field(document, 'results');
  if (!Array.isArray(entries)) throw new Error(`Invalid harness output ${filename}`);
  const rows = [];
  for (const entry of entries) for (const name of ['stationary', 'interaction', 'scroll']) {
    const phase = field(entry, name), report = field(phase, 'report');
    if (!record(report)) continue;
    const counters = field(report, 'counters');
    rows.push({ file: filename.split('/').at(-1), run: field(entry, 'run'), scenario: field(entry, 'scenario'), mode: field(entry, 'mode'), phase: name, summaries: field(field(report, 'summary'), 'sourceRows'), hz: field(field(report, 'summary'), 'envelopeHz'), frameP95: field(field(report, 'frames'), 'p95'), frameMax: field(field(report, 'frames'), 'max'), longTasks: field(field(report, 'longTasks'), 'count'), longTaskMs: field(field(report, 'longTasks'), 'total'), parses: field(report, 'actualMarkdownParses'), inbox: field(counters, 'store.inbox'), visible: field(counters, 'sidebar.visible'), active: field(counters, 'sidebar.active'), inputP95: field(field(report, 'inputToFrame'), 'p95'), clickP95: field(field(report, 'clickToFrame'), 'p95') });
    const profile = field(phase, 'cpuProfile');
    if (cpuProfile(profile)) console.log(JSON.stringify({ filename, scenario: field(entry, 'scenario'), mode: field(entry, 'mode'), phase: name, cpu: cpuSummary(profile) }));
  }
  console.table(rows);
}
