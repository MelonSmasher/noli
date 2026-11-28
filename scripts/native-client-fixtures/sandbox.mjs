import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdir, mkdtemp, realpath, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createHash, randomUUID } from 'node:crypto';

export function macKeychainIdentity(root, username, storage) {
  assert.match(username, /^noli-k1-[a-f0-9-]+$/);
  const relative = path.relative(root, storage);
  assert.ok(relative && relative !== '..' && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative), 'Keychain operation outside owned profile');
  return { account: username, service: `Claude Code-credentials-${createHash('sha256').update(storage.normalize('NFC')).digest('hex').slice(0, 8)}` };
}

// Only exact services in this freshly generated profile's manifest may be
// removed. Never enumerate keychain items, change defaults or read passwords.
async function cleanupMacKeychain(root, username) {
  let stores;
  try { stores = JSON.parse(await readFile(path.join(root, 'owned-keychain.json'), 'utf8')); }
  catch (error) { if (error.code === 'ENOENT') return; throw error; }
  assert.ok(Array.isArray(stores) && stores.length <= 16);
  for (const storage of stores) {
    const item = macKeychainIdentity(root, username, storage);
    const result = await run('/usr/bin/security', ['delete-generic-password', '-a', item.account, '-s', item.service],
      { cwd: root, env: { PATH: '/usr/bin:/bin', HOME: root, USER: username }, timeout: 10000 });
    assert.ok(result.code === 0 || result.code === 44, 'Exact owned synthetic keychain cleanup failed; retain profile manifest');
  }
}

export async function isolateMacKeychain(args) {
  assert.equal(process.platform, 'darwin'); assert.equal(process.arch, 'arm64');
  const options = Object.fromEntries(args.map(arg => {
    assert.match(arg, /^--(?:mac-cli=\/|mac-sdk=\/|node=\/|mac-cli-sha256=[a-f0-9]{64}$|mac-sdk-sha256=[a-f0-9]{64}$)/);
    const split = arg.indexOf('='); return [arg.slice(2, split), arg.slice(split + 1)];
  }));
  for (const key of ['mac-cli', 'mac-sdk', 'node', 'mac-cli-sha256', 'mac-sdk-sha256']) assert.ok(options[key], `Missing --${key}`);
  for (const key of ['mac-cli', 'mac-sdk', 'node']) options[key] = await realpath(options[key]);
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), 'noli-k1-')));
  const username = `noli-k1-${randomUUID()}`;
  const hostUser = os.userInfo();
  const profile = path.join(root, 'network.sb');
  // All official-client descendants inherit this kernel network policy. The
  // only TLS interception is the disposable loopback provider; no CA is installed.
  const sourceRoot = fileURLToPath(new URL('../../', import.meta.url));
  await writeFile(profile, `(version 1)\n(allow default)\n(deny network*)\n(deny process-exec (literal "/usr/bin/open") (literal "/usr/bin/osascript"))\n(deny file-read-data file-write* (subpath ${JSON.stringify(hostUser.homedir)}))\n(allow file-read-data (subpath ${JSON.stringify(sourceRoot.replace(/\/$/, ''))}))\n(allow network-bind (local ip "localhost:*"))\n(allow network-inbound (local ip "localhost:*"))\n(allow network-outbound (remote ip "localhost:*"))\n`, { mode: 0o600 });
  const env = { PATH: '/usr/bin:/bin', HOME: root, TMPDIR: root, USER: username, NOLI_SYNTHETIC_MAC_ROOT: root };
  const hostEnv = { PATH: '/usr/bin:/bin', HOME: hostUser.homedir, USER: hostUser.username };
  const security = async (args, environment = env) => {
    const result = await run('/usr/bin/security', args, { cwd: root, env: environment, timeout: 10000, maxBytes: 64 * 1024 });
    assert.equal(result.code, 0, `Synthetic keychain ${args[0]} failed`);
    return result.stdout.trim();
  };
  const hostDefault = await security(['default-keychain', '-d', 'user'], hostEnv);
  const hostSearch = await security(['list-keychains', '-d', 'user'], hostEnv);
  const keychain = path.join(root, 'Library', 'Keychains', 'qualification.keychain-db');
  const keychains = [keychain, path.join(path.dirname(keychain), 'unrelated.keychain-db')], created = [];
  let hostCanaryRoot;
  try {
    hostCanaryRoot = await mkdtemp(path.join(hostUser.homedir, '.noli-k1-boundary-'));
    options.hostCanary = path.join(hostCanaryRoot, 'sentinel');
    await writeFile(options.hostCanary, 'synthetic host-boundary sentinel', { mode: 0o600, flag: 'wx' });
    await writeFile(path.join(root, 'selection.json'), JSON.stringify(options), { mode: 0o600 });
    // Security.framework resolves user preferences through HOME. Without this
    // directory, setting a private default returns success but does not persist.
    await mkdir(path.join(root, 'Library', 'Preferences'), { recursive: true, mode: 0o700 });
    await mkdir(path.dirname(keychain), { recursive: true, mode: 0o700 });
    for (const item of keychains) { await security(['create-keychain', '-p', randomUUID(), item]); created.push(item); }
    await security(['default-keychain', '-d', 'user', '-s', keychain]);
    await security(['list-keychains', '-d', 'user', '-s', ...keychains]);
    assert.equal(JSON.parse(await security(['default-keychain', '-d', 'user'])), keychain);
    assert.deepEqual((await security(['list-keychains', '-d', 'user'])).split('\n').map(line => JSON.parse(line.trim())), keychains);
    const script = fileURLToPath(new URL('../qualify-native-clients.mjs', import.meta.url));
    const result = await run('/usr/bin/sandbox-exec', ['-f', profile, options.node, script, '--mac-keychain-inside'], {
      cwd: root, env, timeout: 180000,
      onStdout: chunk => process.stdout.write(chunk),
    });
    if (result.code !== 0) {
      if (!result.stdout.trim()) {
        const diagnostic = result.stderr.match(/^(?:sandbox-exec:|Error(?: \[[A-Z_]+\])?:|SyntaxError:|TypeError:|AssertionError(?: \[[A-Z_]+\])?:)[^\n]{0,300}/m)?.[0];
        process.stderr.write(`Isolated macOS bootstrap: ${diagnostic ?? 'No safe diagnostic was produced'}\n`);
      }
      process.stderr.write('Isolated macOS K1 probe failed; native output withheld. No production credential operation was requested.\n');
    }
    process.exitCode = result.code === 0 ? 0 : 1;
  } finally {
    try {
      if (created.length) {
        await cleanupMacKeychain(root, username);
        for (const item of created.reverse()) await security(['delete-keychain', item]);
      }
    } finally {
      if (hostCanaryRoot) {
        assert.equal(await readFile(options.hostCanary, 'utf8'), 'synthetic host-boundary sentinel', 'Host boundary canary changed');
        await rm(hostCanaryRoot, { recursive: true, force: true });
      }
      assert.equal(await security(['default-keychain', '-d', 'user'], hostEnv), hostDefault, 'Host default keychain changed');
      assert.equal(await security(['list-keychains', '-d', 'user'], hostEnv), hostSearch, 'Host keychain search list changed');
    }
    await rm(root, { recursive: true, force: true });
  }
  if (!process.exitCode) console.log('macOS keychain qualification passed: disposable keychain removed; host keychain configuration unchanged');
}

export async function run(command, args, { env = {}, cwd = '/work', timeout = 120000, input, maxBytes = 8 * 1024 * 1024, onStdout } = {}) {
  const child = spawn(command, args, { cwd, env, stdio: ['pipe', 'pipe', 'pipe'], detached: true });
  let stdout = '', stderr = '', bytes = 0, timedOut = false, overflow = false;
  const stop = signal => { if (child.pid) { try { process.kill(-child.pid, signal); } catch (e) { if (e.code !== 'ESRCH') throw e; } } };
  const timer = setTimeout(() => { timedOut = true; stop('SIGTERM'); }, timeout);
  const killTimer = setTimeout(() => stop('SIGKILL'), timeout + 2000);
  child.stdout.on('data', chunk => { bytes += chunk.length; if (bytes > maxBytes) { overflow = true; stop('SIGKILL'); } else { stdout += chunk; onStdout?.(chunk); } });
  child.stderr.on('data', chunk => { bytes += chunk.length; if (bytes > maxBytes) { overflow = true; stop('SIGKILL'); } else stderr += chunk; });
  child.stdin.on('error', () => {});
  child.stdin.end(input);
  try {
    const code = await new Promise((resolve, reject) => { child.once('error', reject); child.once('close', resolve); });
    assert.ok(!timedOut, 'Subprocess deadline exceeded');
    assert.ok(!overflow, 'Subprocess output bound exceeded');
    return { code, stdout, stderr };
  } finally { clearTimeout(timer); clearTimeout(killTimer); }
}

// Only this launcher runs outside the network/mount namespace. No profile,
// production trust store, credential, socket or application data is mounted.
export async function isolate(args) {
  assert.equal(process.platform, 'linux', 'Qualification requires Linux bubblewrap; run on the disposable bombus lab');
  const options = Object.fromEntries(args.map(arg => {
    assert.match(arg, /^--(?:(?:lab|omp|server-test-bin|node|bridge|bun)=\/|case=[a-z0-9-]+$)/, 'Use absolute artifact paths and an optional hyphenated --case prefix');
    const split = arg.indexOf('='); return [arg.slice(2, split), arg.slice(split + 1)];
  }));
  for (const name of ['lab', 'omp', 'server-test-bin', 'node', 'bridge', 'bun']) assert.ok(options[name], `Missing --${name}`);
  const repo = await realpath(fileURLToPath(new URL('../..', import.meta.url)));
  const lab = await realpath(options.lab), omp = await realpath(options.omp), node = await realpath(options.node);
  const server = await realpath(options['server-test-bin']);
  const bridge = await realpath(options.bridge), bun = await realpath(options.bun);
  const work = await mkdtemp(path.join(os.tmpdir(), 'noli-native-qualification-'));
  try {
    await writeFile(path.join(work, 'hosts'), '127.0.0.1 localhost\n::1 localhost\n', { mode: 0o600 });
    await writeFile(path.join(work, 'nsswitch.conf'), 'hosts: files\n', { mode: 0o600 });
    const command = [
      '--unshare-all', '--die-with-parent', '--new-session', '--clearenv',
      '--ro-bind', '/usr', '/usr', '--symlink', 'usr/bin', '/bin', '--symlink', 'usr/lib', '/lib',
      '--ro-bind', '/lib64', '/lib64', '--proc', '/proc', '--dev', '/dev', '--tmpfs', '/tmp', '--tmpfs', '/run',
      '--dir', '/etc', '--ro-bind', '/etc/ld.so.cache', '/etc/ld.so.cache',
      '--ro-bind', '/etc/passwd', '/etc/passwd', '--ro-bind', '/etc/group', '/etc/group',
      '--ro-bind', path.join(work, 'hosts'), '/etc/hosts',
      '--ro-bind', path.join(work, 'nsswitch.conf'), '/etc/nsswitch.conf',
      '--dir', '/runtime', '--ro-bind', node, '/runtime/node', '--ro-bind', omp, '/runtime/omp',
      '--ro-bind', server, '/runtime/server-tests', '--ro-bind', lab, '/native', '--ro-bind', repo, '/checkout',
      '--ro-bind', bridge, '/bridge', '--ro-bind', bun, '/runtime/bun',
      '--bind', work, '/work', '--chdir', '/work', '--setenv', 'HOME', '/work/home',
      '--setenv', 'PATH', '/runtime:/usr/bin:/bin', '--setenv', 'NOLI_SYNTHETIC_NAMESPACE', '1',
      ...(options.case ? ['--setenv', 'NOLI_NATIVE_QUALIFICATION_CASE', options.case] : []),
      '/runtime/node', '/checkout/scripts/qualify-native-clients.mjs', '--inside',
    ];
    // Inherit neither shell rc nor provider environment; bubblewrap clears even this.
    const result = await run('/usr/bin/bwrap', command, { cwd: work, env: { PATH: '/usr/bin:/bin' }, timeout: 600000,
      onStdout: chunk => process.stdout.write(chunk) });
    if (result.code !== 0 && !result.stdout.trim()) {
      // No scenario started, so this is fixture/module bootstrap rather than
      // native-client stderr. Retain one bounded diagnostic, never its raw log.
      const diagnostic = result.stderr.match(/^(?:Error(?: \[[A-Z_]+\])?|SyntaxError|ReferenceError|TypeError|AssertionError(?: \[[A-Z_]+\])?): [^\n]{0,400}/m)?.[0];
      process.stderr.write(`Native fixture bootstrap: ${diagnostic ?? 'No bootstrap diagnostic was produced'}\n`);
    }
    if (result.code !== 0) process.stderr.write('Isolated native qualification failed; no production configuration was mounted.\n');
    process.exitCode = result.code === 0 ? 0 : 1;
  } finally { await rm(work, { recursive: true, force: true }); }
}

export async function requireNamespace() {
  assert.equal(process.env.NOLI_SYNTHETIC_NAMESPACE, '1');
  assert.equal(process.env.HOME, '/work/home');
  const route = await readFile('/proc/net/route', 'utf8');
  assert.ok(!route.split('\n').slice(1).some(line => line.trim() && !line.startsWith('lo\t')), 'External network interface is forbidden');
  const mounts = await readFile('/proc/self/mountinfo', 'utf8');
  assert.ok(!mounts.includes('docker.sock') && !mounts.includes('/run/user/'), 'Live service sockets are forbidden');
}
