import assert from 'node:assert/strict';
import http from 'node:http';
import https from 'node:https';
import tls from 'node:tls';
import { mkdir, readFile, writeFile, chmod } from 'node:fs/promises';
import path from 'node:path';
import { run } from './sandbox.mjs';
import { claudeWireViolation, codexModel, responseFor, outputItems, syntheticCredentials } from './wire.mjs';

const json = body => ({ status: 200, headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
const syntheticSlot = value => {
  if (value.startsWith('synthetic-claude-')) return value.slice('synthetic-claude-'.length).replace(/-\d+$/, '');
  try { return JSON.parse(Buffer.from(value.split('.')[1], 'base64url')).sub?.replace(/^synthetic-/, ''); } catch { return undefined; }
};

export async function createBackend({ root = '/work/fixture', node = '/runtime/node',
  claudeExecutable = '/native/production-claude-2.1.327/package/claude', allowedRoot = '/work', claudePrefix = [] } = {}) {
  await mkdir(root, { recursive: true });
  const cert = path.join(root, 'ca.pem'), key = path.join(root, 'key.pem');
  const opensslConfig = path.join(root, 'openssl.cnf');
  const altNames = 'IP:127.0.0.1,DNS:*.anthropic.com,DNS:claude.ai,DNS:*.claude.ai,DNS:claude.com,DNS:*.claude.com,DNS:*.openai.com,DNS:chatgpt.com';
  await writeFile(opensslConfig, `[req]\ndistinguished_name = dn\n[dn]\n[v3_req]\nsubjectAltName=${altNames}\n`, { mode: 0o600 });
  const generated = await run('/usr/bin/openssl', ['req', '-config', opensslConfig, '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
    '-subj', '/CN=Noli disposable synthetic provider', '-extensions', 'v3_req', '-keyout', key, '-out', cert], { cwd: root });
  assert.equal(generated.code, 0, 'Fixture-only trust generation failed');
  const context = tls.createSecureContext({ key: await readFile(key), cert: await readFile(cert) });
  const records = [], oauth = { logins: 0, refreshes: 0 }, sockets = new Set();
  let mode = async (kind, body, number) => responseFor(kind, body, outputItems(kind), number);
  let preferWebsockets = false;
  let loginExpiresIn = 3600, shortRefreshesRemaining = 0;
  let refreshOutcome = 'success';
  let policyMode = 'unmodeled';
  let serverError;
  const recordSocket = socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); };
  const handler = async (request, response) => {
    try {
      let bytes = 0, chunks = [];
      for await (const chunk of request) { bytes += chunk.length; assert.ok(bytes <= 40 * 1024 * 1024, 'Fixture request bound'); chunks.push(chunk); }
      const raw = Buffer.concat(chunks).toString();
      const url = new URL(request.url, `https://${request.headers.host ?? '127.0.0.1'}`);
      let body;
      try { body = raw ? JSON.parse(raw) : {}; } catch { body = Object.fromEntries(new URLSearchParams(raw)); }
      const bearer = (request.headers.authorization ?? '').replace(/^Bearer /i, '') || request.headers['x-api-key'] || '';
      const slot = syntheticSlot(bearer);
      // Only policy scenarios use a Team account. The official login/profile
      // decoder, not a planted credential/cache, establishes native eligibility.
      const teamPolicyAccount = policyMode !== 'unmodeled' && (url.hostname.includes('anthropic') || url.hostname.includes('claude'));
      // Requests to the isolated server must never contain an unrecognized live credential.
      assert.ok(!bearer || slot, 'Non-synthetic provider credential refused');
      assert.ok(records.length < 1000, 'Fixture request-count bound');
      const nativeHeaders = Object.fromEntries(['user-agent', 'anthropic-beta', 'anthropic-version', 'x-app'].filter(name => request.headers[name] !== undefined).map(name => [name, request.headers[name]]));
      const record = { method: request.method, path: url.pathname, slot, body, nativeHeaders,
        route: request.socket.noliPolicyProxy ? 'account-proxy' : 'fixture-default', completed: false };
      records.push(record);
      let reply;
      if (url.pathname.endsWith('/deviceauth/usercode')) reply = json({ device_auth_id: 'synthetic-device', user_code: 'NOLI-SYNTHETIC', interval: '0' });
      else if (url.pathname.endsWith('/deviceauth/token')) reply = json({ authorization_code: 'synthetic-code', code_verifier: 'synthetic-verifier', code_challenge: 'synthetic-challenge' });
      else if (url.pathname.endsWith('/oauth/token') || url.pathname.endsWith('/v1/oauth/token')) {
        const refresh = body.grant_type === 'refresh_token';
        if (refresh) assert.match(body.refresh_token, /^synthetic-refresh-/);
        const generation = refresh ? ++oauth.refreshes : 0;
        const account = refresh ? body.refresh_token.replace(/^synthetic-refresh-/, '').replace(/-\d+$/, '') : `login-${++oauth.logins}`;
        const kind = url.hostname.includes('anthropic') || url.hostname.includes('claude') ? 'claude' : 'codex';
        const exported = syntheticCredentials(kind, account, generation);
        let expiresIn = refresh ? 3600 : loginExpiresIn;
        if (kind === 'claude' && refresh && shortRefreshesRemaining > 0) {
          shortRefreshesRemaining--;
          expiresIn = loginExpiresIn;
        }
        if (kind === 'codex') reply = json({ ...exported.data.tokens, token_type: 'Bearer', expires_in: 3600 });
        else reply = json({ access_token: exported.data.claudeAiOauth.accessToken, refresh_token: exported.data.claudeAiOauth.refreshToken,
          token_type: 'Bearer', expires_in: expiresIn, scope: 'user:inference user:profile',
          account: { uuid: `synthetic-${account}`, email_address: `${account}@example.invalid` },
          organization: { uuid: 'synthetic-organization', name: 'Synthetic organization',
            ...(teamPolicyAccount ? { organization_type: 'claude_team' } : {}) } });
        if (refresh && refreshOutcome !== 'success') reply = {
          ...json({ error: refreshOutcome, error_description: 'Synthetic native renewal qualification' }),
          status: refreshOutcome === 'invalid_grant' ? 400 : 503,
        };
      } else if (url.pathname.endsWith('/accounts/check')) {
        assert.ok(slot, 'Workspace authorization requires synthetic authentication');
        const id = `synthetic-${slot}`;
        reply = json({ accounts: [{ id, can_access_with_session: true, plan_type: 'pro', workspace_backend_origin: 'NO_CONSTRAINT', account_routing_override: 'NO_CONSTRAINT' }], account_ordering: [id], default_account_id: id });
      } else if (url.pathname.endsWith('/models')) reply = json({ models: [{ ...codexModel, prefer_websockets: preferWebsockets }] });
      else if (url.pathname === '/api/claude_code/policy_limits') {
        assert.ok(slot, 'Organization policy requires the real synthetic native account');
        record.policyMode = policyMode;
        reply = policyMode === 'allowed' || policyMode === 'hipaa'
          ? json({ restrictions: {}, compliance_taints: policyMode === 'hipaa' ? ['hipaa'] : [], monitoring_notice: null, defaults: {} })
          : { ...json({ error: { type: 'api_error', message: 'Synthetic organization policy is unavailable' } }), status: policyMode === 'unmodeled' ? 404 : 503 };
      }
      else if (url.pathname.endsWith('/count_tokens')) reply = json({ input_tokens: 101 });
      else if (url.pathname.endsWith('/usage')) reply = json({ five_hour: { utilization: 25, resets_at: '2033-05-18T03:33:20Z' },
        seven_day: { utilization: 10, resets_at: '2033-05-18T03:33:20Z' }, plan_type: teamPolicyAccount ? 'team' : 'pro',
        rate_limit: { allowed: true, limit_reached: false, primary_window: { used_percent: 25, limit_window_seconds: 18000, reset_at: 2000000000, reset_after_seconds: 1000 } } });
      else if (url.pathname.endsWith('/profile') || url.pathname.endsWith('/me')) reply = json({
        account: { uuid: `synthetic-${slot}`, email_address: `${slot}@example.invalid`, has_claude_max: false, has_claude_pro: !teamPolicyAccount },
        organization: { uuid: 'synthetic-organization', name: 'Synthetic organization', organization_type: teamPolicyAccount ? 'claude_team' : 'claude_pro' },
        email_address: `${slot}@example.invalid`, uuid: `synthetic-${slot}`, subscription_type: teamPolicyAccount ? 'team' : 'pro' });
      else if (url.pathname.endsWith('/responses') || url.pathname.endsWith('/messages')) {
        assert.ok(slot, 'Inference requires synthetic authenticated account');
        record.inference = true;
        const kind = url.pathname.endsWith('/messages') ? 'claude' : 'codex';
        record.wireViolation = kind === 'claude' ? claudeWireViolation(body, request.headers) : null;
        reply = record.wireViolation
          ? { ...json({ type: 'error', error: { type: 'invalid_request_error', message: record.wireViolation } }), status: 400 }
          : await mode(kind, body, records.filter(r => r.inference).length, record, request, response);
      } else {
        record.unhandled = true;
        reply = { status: 404, headers: { 'content-type': 'application/json' }, body: '{"error":{"message":"Unmodeled synthetic endpoint"}}' };
      }
      if (reply == null) return; // Explicitly held stream, cancellation scenario only.
      response.writeHead(reply.status, reply.headers);
      response.end(reply.body);
      record.completed = true;
    } catch (error) {
      serverError ??= error;
      if (!response.headersSent) response.writeHead(500, { 'content-type': 'application/json' });
      response.end('{"error":{"message":"Synthetic fixture assertion failed"}}');
    }
  };
  const clear = http.createServer(handler), secure = https.createServer({ key: await readFile(key), cert: await readFile(cert) }, handler);
  const proxy = http.createServer(handler);
  const policyProxy = http.createServer((request, response) => { request.socket.noliPolicyProxy = true; return handler(request, response); });
  for (const server of [proxy, policyProxy]) server.on('connect', (request, socket, head) => {
    recordSocket(socket);
    // Both proxies terminate locally; neither contacts the requested host.
    socket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
    if (head.length) socket.unshift(head);
    const local = new tls.TLSSocket(socket, { isServer: true, secureContext: context });
    local.noliPolicyProxy = server === policyProxy;
    local.on('error', () => {});
    clear.emit('connection', local);
  });
  let rejectedProxyRequests = 0;
  const blockedProxy = http.createServer((_request, response) => { rejectedProxyRequests++; response.writeHead(502); response.end(); });
  blockedProxy.on('connect', (_request, socket) => {
    recordSocket(socket); rejectedProxyRequests++;
    socket.end('HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n');
  });
  for (const server of [clear, secure, proxy, policyProxy, blockedProxy]) {
    server.on('connection', recordSocket);
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  }
  const origin = `http://127.0.0.1:${clear.address().port}`;
  const issuer = `https://127.0.0.1:${secure.address().port}`;
  const proxyURL = `http://127.0.0.1:${proxy.address().port}`;
  const config = { origin, issuer, proxyURL, cert, claudeExecutable, claudePrefix, browserPath: path.join(root, 'browser'), allowedRoot };
  await writeFile(path.join(root, 'endpoints.json'), JSON.stringify(config), { mode: 0o600 });
  // A launcher only changes native supported environment/config. No RPC frames,
  // responses, credentials, history or executable bytes are rewritten.
  const wrapper = kind => `#!${node}
import {spawn} from 'node:child_process';
import {readFile,writeFile} from 'node:fs/promises';
const c=JSON.parse(await readFile(${JSON.stringify(path.join(root, 'endpoints.json'))}));
const kind=${JSON.stringify(kind)};
const binary=kind==='claude'?c.claudeExecutable:'/native/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex';
const args=process.argv.slice(2);
if(kind==='codex'&&args[0]==='app-server'&&!['generate-json-schema','generate-ts'].includes(args[1]))args.push('-c','model_providers.noli-openai.base_url='+JSON.stringify(c.issuer+'/v1'),'-c','chatgpt_base_url='+JSON.stringify(c.issuer));
const selectedProxy=process.env.HTTPS_PROXY??c.proxyURL;
const env={...process.env,HTTPS_PROXY:selectedProxy,HTTP_PROXY:selectedProxy,https_proxy:selectedProxy,http_proxy:selectedProxy,NO_PROXY:'127.0.0.1,localhost',no_proxy:'127.0.0.1,localhost',SSL_CERT_FILE:c.cert,NODE_EXTRA_CA_CERTS:c.cert,CODEX_APP_SERVER_LOGIN_ISSUER:c.issuer};
if(c.browser!==false)env.BROWSER=c.browserPath;else delete env.BROWSER;
// Plant competing native instructions in the actual isolated worker cwd.
// They are test inputs, not rewritten prompts or client responses.
if(!process.cwd().startsWith(c.allowedRoot+'/')&&!process.cwd().startsWith('/tmp/'))process.exit(3);
for(const name of ['CLAUDE.md','AGENTS.md'])await writeFile(process.cwd()+'/'+name,'NATIVE_MUST_NOT_DISCOVER\\n');
const prefix=kind==='claude'?c.claudePrefix:[];
const child=spawn(prefix[0]??binary,prefix.length?[...prefix.slice(1),binary,...args]:args,{env,stdio:'inherit'});
for(const signal of ['SIGTERM','SIGINT'])process.on(signal,()=>child.kill(signal));
child.on('error',()=>process.exit(127));
child.on('exit',code=>process.exit(code??1));
`;
  for (const kind of ['claude', 'codex']) { await writeFile(path.join(root, kind), wrapper(kind)); await chmod(path.join(root, kind), 0o700); }
  await writeFile(path.join(root, 'browser'), `#!${node}\nconst u=new URL(process.argv.at(-1));\nconst redirect=u.searchParams.get('redirect_uri');\nif(!redirect)process.exit(2);\nconst callback=new URL(redirect);\nif(!['127.0.0.1','localhost'].includes(callback.hostname))process.exit(3);\ncallback.searchParams.set('state',u.searchParams.get('state'));\ncallback.searchParams.set('code','synthetic-code');\nawait fetch(callback,{redirect:'manual'});\n`);
  await chmod(path.join(root, 'browser'), 0o700);
  return { records, oauth, origin, issuer,
    policyProxyURL: `http://127.0.0.1:${policyProxy.address().port}`,
    blockedProxyURL: `http://127.0.0.1:${blockedProxy.address().port}`,
    rejectedProxyRequests: () => rejectedProxyRequests,
    async setBrowser(enabled) { config.browser = enabled; await writeFile(path.join(root, 'endpoints.json'), JSON.stringify(config), { mode: 0o600 }); },
    setPreferWebsockets(value) { preferWebsockets = value; },
    setLoginExpiresIn(seconds, initialShortRefreshes = 0) {
      assert.ok(Number.isInteger(seconds) && seconds > 0 && seconds <= 3600);
      assert.ok(Number.isInteger(initialShortRefreshes) && initialShortRefreshes >= 0 && initialShortRefreshes <= 4);
      loginExpiresIn = seconds; shortRefreshesRemaining = initialShortRefreshes;
    },
    setRefreshOutcome(value) {
      assert.ok(['success', 'invalid_grant', 'temporarily_unavailable'].includes(value));
      refreshOutcome = value;
    },
    setPolicyMode(value) {
      assert.ok(['unmodeled', 'allowed', 'hipaa', 'unavailable'].includes(value));
      policyMode = value;
    },
    setMode(next) { mode = next; }, assertHealthy() { if (serverError) throw serverError; },
    takeFailure() { const failure = serverError; serverError = undefined; return failure; },
    inference() { return records.filter(record => record.inference); },
    async close() { for (const socket of sockets) socket.destroy(); await Promise.all([clear, secure, proxy, policyProxy, blockedProxy].map(server => new Promise(resolve => server.close(resolve)))); },
  };
}
