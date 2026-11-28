import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { run } from './sandbox.mjs';

// Exercise the supervisor with an actual signal, not a fabricated exit result.
test('macOS qualifier fails and cleans up when its isolated child is killed', {
  skip: process.platform !== 'darwin' || process.arch !== 'arm64', timeout: 30000,
}, async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'noli-k1-signal-'));
  try {
    const executable = path.join(root, 'killed-child');
    const source = '#!/bin/sh\nprintf "qualification-child-root:%s\\n" "$HOME"\nkill -KILL $$\n';
    await writeFile(executable, source, { mode: 0o700 });
    const digest = createHash('sha256').update(source).digest('hex');
    const args = [`--mac-cli=${executable}`, `--mac-sdk=${executable}`, `--node=${executable}`,
      `--mac-cli-sha256=${digest}`, `--mac-sdk-sha256=${digest}`];
    const module = new URL('./sandbox.mjs', import.meta.url).href;
    const result = await run(process.execPath, ['--input-type=module', '-e',
      `import { isolateMacKeychain } from ${JSON.stringify(module)}; await isolateMacKeychain(${JSON.stringify(args)});`],
    { cwd: root, env: { PATH: '/usr/bin:/bin' }, timeout: 20000 });
    const isolatedRoot = result.stdout.match(/^qualification-child-root:(.+)$/m)?.[1];
    assert.ok(isolatedRoot, 'The isolated child must actually start before it is killed');
    await assert.rejects(stat(isolatedRoot), { code: 'ENOENT' });
    assert.equal(result.code, 1, 'A signaled qualifier cannot become a successful exit');
    assert.doesNotMatch(result.stdout, /macOS keychain qualification passed/);
    assert.match(result.stderr, /Isolated macOS K1 probe failed/);
    assert.doesNotMatch(result.stderr, /AssertionError|Error:/);
  } finally { await rm(root, { recursive: true, force: true }); }
});
