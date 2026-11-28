#!/usr/bin/env node
// Runs a prebuilt disposable Runtime suite under OS process tracing. This does
// not build, touch a live Noli database or substitute for packaged qualification.
import { spawn } from 'node:child_process';
import { access, mkdir, mkdtemp, readFile, readdir, writeFile } from 'node:fs/promises';
import { resolve, join, basename } from 'node:path';
import assert from 'node:assert/strict';

const [mode, ...args] = process.argv.slice(2);
function option(name) {
  const index = args.indexOf(name);
  assert(index >= 0 && args[index + 1], `Missing ${name}`);
  return resolve(args[index + 1]);
}
function processTrace(text) {
  const launches = text.split('\n').filter(line => /\bexecve(?:at)?\(/.test(line));
  assert(launches.length > 0, 'Trace contains no exec events; an empty trace is not proof.');
  const forbidden = launches.filter(line => /(?:["/\s])(?:gh|glab)(?:["\\\s,)]|$)/.test(line));
  assert.equal(forbidden.length, 0, `Forbidden forge CLI execution attempt:\n${forbidden.join('\n')}`);
  assert(launches.some(line => /(?:["/\s])git(?:["\\\s,)]|$)/.test(line)), 'Trace must include real local Git.');
  return { process_exec_events: launches.length, forge_cli_exec_events: forbidden.length };
}
async function run(command, arguments_, env) {
  return new Promise((accept, reject) => {
    const child = spawn(command, arguments_, { env, stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '', stderr = '';
    child.stdout.on('data', chunk => { stdout += chunk; process.stdout.write(chunk); });
    child.stderr.on('data', chunk => { stderr += chunk; process.stderr.write(chunk); });
    child.once('error', reject);
    child.once('close', code => accept({ code, stdout, stderr }));
  });
}
async function requestCounts(directory) {
  const counts = {};
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    let text;
    try { text = await readFile(join(directory, entry.name, 'provider-calls'), 'utf8'); }
    catch (error) { if (error.code === 'ENOENT') continue; throw error; }
    const rows = text.trim().split('\n').filter(Boolean);
    const byEndpoint = {};
    for (const row of rows) {
      const endpoint = row.split('?')[0];
      byEndpoint[endpoint] = (byEndpoint[endpoint] ?? 0) + 1;
    }
    counts[entry.name] = { requests: rows.length, by_endpoint: byEndpoint };
  }
  return counts;
}
if (mode === 'run' || mode === 'profile') {
  assert.equal(process.platform, 'linux', 'Use macOS dtruss externally, then audit its execve trace with audit --trace.');
  const binary = option('--binary');
  const evidence = option('--evidence');
  await mkdir(evidence, { recursive: true, mode: 0o700 });
  for (const directory of ['/usr/bin', '/bin']) {
    for (const tool of ['gh', 'glab']) {
      try { await access(join(directory, tool)); }
      catch (error) { if (error.code === 'ENOENT') continue; throw error; }
      throw new Error(`Qualification requires ${tool} absent from ${directory}; use an isolated qualification host.`);
    }
  }
  const filters = mode === 'profile' ? ['runtime::settlement_smoke_tests::native_cutover_profile::profile_native_eighteen_thread_workload'] : [
    'runtime::settlement_smoke_tests::',
    'worktrees::tests::merged_cleanup_requires_fresh_merged_pr_and_default_branch_ancestor',
    'project_icons::remote_change_tests::native_gitlab_avatar_cache_change_removal_disconnect_and_local_precedence',
  ];
  const reports = [];
  for (const [index, filter] of filters.entries()) {
    const trace = join(evidence, `process-${index}.trace`);
    const home = await mkdtemp(join(evidence, `home-${index}-`));
    const testArgs = mode === 'profile' ? ['--ignored', '--exact'] : [];
    const result = await run('strace', ['-f', '-qq', '-e', 'trace=process', '-o', trace, binary, filter, ...testArgs, '--nocapture', '--test-threads=1'], {
      PATH: '/usr/bin:/bin', HOME: home, XDG_CONFIG_HOME: join(home, 'config'), SHELL: '/bin/sh',
      GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: '/dev/null', GIT_TERMINAL_PROMPT: '0', LANG: 'C',
      ...(process.env.LD_LIBRARY_PATH ? { LD_LIBRARY_PATH: process.env.LD_LIBRARY_PATH } : {}),
      NOLI_CUTOVER_EVIDENCE_DIR: evidence,
    });
    await writeFile(join(evidence, `runtime-${index}.stdout`), result.stdout);
    await writeFile(join(evidence, `runtime-${index}.stderr`), result.stderr);
    assert.equal(result.code, 0, `Runtime scenario failed: ${filter}`);
    assert(!/running 0 tests/.test(result.stdout), `Scenario did not execute: ${filter}`);
    reports.push({ filter, ...processTrace(await readFile(trace, 'utf8')) });
  }
  const report = { binary: basename(binary), kind: 'deterministic-runtime-fixture', live_forge_qualified: false,
    packaged_qualified: false, process: reports, requests: await requestCounts(evidence) };
  await writeFile(join(evidence, 'native-cutover-runtime.json'), JSON.stringify(report, null, 2) + '\n');
  console.log('NATIVE_CUTOVER_RUNTIME_TRACE_OK');
} else if (mode === 'audit') {
  console.log(JSON.stringify(processTrace(await readFile(option('--trace'), 'utf8')), null, 2));
} else if (mode === 'compare') {
  const before = JSON.parse(await readFile(option('--before'), 'utf8'));
  const after = JSON.parse(await readFile(option('--after'), 'utf8'));
  const groups = capture => {
    assert.equal(capture.workload.length, 18, 'The exact baseline has eighteen threads.');
    const result = {};
    for (const row of capture.workload) {
      const key = `${row.repo}:${row.branch}`;
      result[key] = (result[key] ?? 0) + 1;
    }
    return result;
  };
  const expected = { 'shared:feature': 12, 'shared:other': 2, 'independent-a:feature': 2, 'independent-b:feature': 2 };
  assert.deepEqual(groups(before), expected);
  assert.deepEqual(groups(after), expected);
  const names = ['warm-followup', 'idle-62s', 'active-32-runtime-replies', 'external-merge-forced-refresh', 'quiet-lifecycle-warm-followup'];
  const comparison = names.map(name => {
    const left = before.phases.find(phase => phase.name === name);
    const right = after.phases.find(phase => phase.name === name);
    assert(left && right, `Missing exact primary phase ${name}`);
    if (name === 'idle-62s') assert(right.duration_ms >= 62000, 'Do not shorten the default-cadence idle capture.');
    assert(Number.isInteger(left.metrics.http) && Number.isInteger(right.metrics.http), 'HTTP counts must be observed integers.');
    return { name, before_http: left.metrics.http, after_http: right.metrics.http, delta_http: right.metrics.http - left.metrics.http };
  });
  console.log(JSON.stringify({ comparison, no_http_regression: comparison.every(phase => phase.delta_http <= 0) }, null, 2));
  assert(comparison.every(phase => phase.delta_http <= 0), 'Native request-count regression: retain raw evidence and investigate; do not call this qualified.');
} else {
  throw new Error('Usage: native-cutover-smoke.mjs run|profile --binary PREBUILT_TEST_BINARY --evidence DIR | audit --trace OS_TRACE | compare --before WORK42_FINAL_FEED --after NATIVE_WORK42_JSON');
}
