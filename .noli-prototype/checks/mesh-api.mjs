// Drives the fork's own Mesh HTTP API on two running environments (A controls B).
// Usage: node mesh-api.mjs <pair|route|revoke|helper-stop|fleet> ; env A on :3811, env B on :3812.
import { execFileSync } from "node:child_process";
import * as fs from "node:fs";
import * as path from "node:path";

const ROOT = path.resolve(import.meta.dirname, "../..");
const ENV = {
  a: { url: "http://127.0.0.1:3811", base: path.join(ROOT, ".noli-prototype/envs/a") },
  b: { url: "http://127.0.0.1:3812", base: path.join(ROOT, ".noli-prototype/envs/b") },
};
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const assert = (condition, message) => {
  if (!condition) throw new Error(`ASSERTION FAILED: ${message}`);
  console.log(`  ok: ${message}`);
};

// A route's session is granted (bearerToken) or refused with updateRequired (the version handshake).
const granted = (route) => {
  assert(
    route?.session?._tag === "granted",
    `the route's Mesh session is granted (${JSON.stringify(route?.session?._tag ?? route?.session)})`,
  );
  return { ...route, bearerToken: route.session.bearerToken };
};

// The env's helper: the one noli-mesh descendant of the server that owns the env's port, never a
// process found by name.
function helperPid(side) {
  const port = new URL(ENV[side].url).port;
  const owners = execFileSync("ss", ["-H", "-ltnp", `sport = :${port}`], { encoding: "utf8" });
  const servers = [...new Set([...owners.matchAll(/pid=(\d+)/g)].map((m) => Number(m[1])))];
  assert(servers.length === 1, `one process owns ${side.toUpperCase()}'s port ${port}`);
  // A process may exit while it is being read; it then has no children and no name.
  const read = (file) => {
    try {
      return fs.readFileSync(file, "utf8");
    } catch {
      return "";
    }
  };
  const children = (pid) => {
    let tasks = [];
    try {
      tasks = fs.readdirSync(`/proc/${pid}/task`);
    } catch {}
    return tasks
      .flatMap((task) => read(`/proc/${pid}/task/${task}/children`).split(/\s+/).filter(Boolean))
      .map(Number);
  };
  const helpers = [];
  for (const queue = [servers[0]]; queue.length > 0;) {
    const pid = queue.shift();
    for (const child of children(pid)) {
      queue.push(child);
      const comm = read(`/proc/${child}/comm`).trim();
      const cmdline = read(`/proc/${child}/cmdline`).replaceAll("\0", " ");
      if (comm === "noli-mesh" && cmdline.includes(`--state-dir ${ENV[side].base}/userdata/mesh`))
        helpers.push(child);
    }
  }
  assert(helpers.length === 1, `${side.toUpperCase()}'s server runs one Mesh helper (${helpers})`);
  return helpers[0];
}

const tokens = {};
function localToken(env) {
  tokens[env] ??= execFileSync(
    process.execPath,
    [
      path.join(ROOT, "apps/server/dist/bin.mjs"),
      "auth",
      "session",
      "issue",
      "--base-dir",
      ENV[env].base,
      "--token-only",
      "--label",
      "mesh-check",
      "--ttl",
      "10m",
    ],
    { encoding: "utf8", env: { ...process.env, DO_NOT_TRACK: "1" } },
  )
    .trim()
    .split("\n")
    .at(-1);
  return tokens[env];
}
async function api(env, method, route, body) {
  const response = await fetch(`${ENV[env].url}${route}`, {
    method,
    headers: {
      authorization: `Bearer ${localToken(env)}`,
      ...(body ? { "content-type": "application/json" } : {}),
    },
    ...(body ? { body: JSON.stringify(body) } : {}),
  });
  const text = await response.text();
  let json;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = text;
  }
  return { status: response.status, json };
}
const status = async (env) => (await api(env, "GET", "/api/mesh/status")).json;
const command = (env, body) => api(env, "POST", "/api/mesh/command", body);

const step = process.argv[2] ?? "route";
const a = await status("a");
const b = await status("b");
console.log(
  `A ${a.name} ${a.instanceId.slice(0, 8)} ${a.state} | B ${b.name} ${b.instanceId.slice(0, 8)} ${b.state}`,
);
assert(a.available && a.state === "online", "A's helper is online");
assert(b.available && b.state === "online", "B's helper is online");

// A asks to pair with B, B approves with `role`, A confirms. B must have discovered A first for
// `control_fleet_sync`: fleet sync is only offered to a server this machine found.
async function pairAtoB(role = "control") {
  // Discovery is a fresh scan; right after a revoke or a helper restart B can be missing briefly.
  let peer;
  for (let i = 0; i < 15 && !peer?.online; i++) {
    if (i > 0) await sleep(1000);
    const discovered = (await command("a", { _tag: "discover" })).json;
    peer = discovered.peers.find((candidate) => candidate.instanceId === b.instanceId);
  }
  assert(peer !== undefined && peer.online, `A discovers B as "${peer?.name}"`);
  const started = await command("a", { _tag: "startPairing", peerId: peer.peerId });
  assert(started.status === 200, "A starts pairing");
  const outgoing = started.json.pairings.find(
    (p) => p.direction === "outgoing" && p.instanceId === b.instanceId && p.state === "pending",
  );
  let incoming;
  for (let i = 0; i < 40 && !incoming; i++) {
    await sleep(250);
    incoming = (await status("b")).pairings.find((p) => p.requestId === outgoing.requestId);
  }
  assert(
    incoming?.direction === "incoming" && incoming.state === "pending",
    "B shows the incoming request",
  );
  assert(
    incoming.code === outgoing.code && /^[0-9a-f]{4}(-[0-9a-f]{4}){3}$/.test(outgoing.code),
    `both sides computed the same comparison code ${outgoing.code}`,
  );
  const approved = await command("b", {
    _tag: "approvePairing",
    requestId: outgoing.requestId,
    ...(role === "control" ? {} : { role }),
  });
  assert(
    approved.status === 200,
    `B approves as ${role} (${approved.status} ${approved.json?.detail ?? ""})`,
  );
  for (let i = 0; i < 40; i++) {
    await sleep(250);
    if (
      (await status("a")).pairings.find((p) => p.requestId === outgoing.requestId)?.state ===
      "approved"
    )
      break;
  }
  assert(
    (await command("a", { _tag: "confirmPairing", requestId: outgoing.requestId })).status === 200,
    "A confirms",
  );
  await sleep(500);
  assert(
    (await status("a")).servers.some((s) => s.instanceId === b.instanceId),
    "A lists B as a paired server",
  );
  const controller = (await status("b")).controllers.find((c) => c.controllerId === a.instanceId);
  assert(controller?.role === role, `B lists A as a controller with role ${controller?.role}`);
}

// One unary call over the server's RPC WebSocket (Effect RPC, JSON frames), as a client makes it.
async function rpc(env, tag, payload) {
  const { ticket } = (await api(env, "POST", "/api/auth/websocket-ticket/rpc")).json ?? {};
  assert(typeof ticket === "string", `${env.toUpperCase()} issues an RPC WebSocket ticket`);
  const socket = new WebSocket(
    `${ENV[env].url.replace(/^http/, "ws")}/ws?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`,
  );
  try {
    return await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`${tag} got no answer in 20 s`)), 20_000);
      socket.addEventListener("error", () => reject(new Error(`${tag}: the WebSocket failed`)));
      socket.addEventListener("open", () =>
        socket.send(JSON.stringify({ _tag: "Request", id: "1", tag, payload, headers: [] })),
      );
      socket.addEventListener("message", (event) => {
        const parsed = JSON.parse(String(event.data));
        for (const message of Array.isArray(parsed) ? parsed : [parsed]) {
          if (message._tag !== "Exit" || String(message.requestId) !== "1") continue;
          clearTimeout(timer);
          if (message.exit._tag === "Success") resolve(message.exit.value);
          else reject(new Error(`${tag} failed: ${JSON.stringify(message.exit).slice(0, 300)}`));
        }
      });
    });
  } finally {
    socket.close();
  }
}
const prefixOf = async (env) => (await rpc(env, "server.getSettings", {})).branchNamePrefix;
const setPrefix = (env, value) =>
  rpc(env, "server.updateSettings", { patch: { branchNamePrefix: value } });
async function waitPrefix(env, value) {
  const started = Date.now();
  let seen;
  for (let i = 0; i < 60; i++) {
    seen = await prefixOf(env);
    if (seen === value) break;
    await sleep(500);
  }
  assert(
    seen === value,
    `${env.toUpperCase()} shows branchNamePrefix "${value}" after ${Math.round((Date.now() - started) / 1000)} s (saw "${seen}")`,
  );
}
async function revokeA() {
  assert(
    (await command("b", { _tag: "revokeController", controllerId: a.instanceId })).status === 200,
    "B revokes A's grant",
  );
  await sleep(500);
}

if (step === "pair") await pairAtoB();

if (step === "fleet") {
  // Re-pair A with fleet sync, edit a harmless portable setting on each side, then restore.
  const original = { a: await prefixOf("a"), b: await prefixOf("b") };
  await revokeA();
  const seen = (await command("b", { _tag: "discover" })).json;
  assert(
    seen.peers.some((peer) => peer.instanceId === a.instanceId),
    "B discovers A, so it may grant fleet sync",
  );
  await pairAtoB("control_fleet_sync");
  try {
    const fromA = `fleet-check-a-${Date.now().toString(36)}`;
    await setPrefix("a", fromA);
    await waitPrefix("b", fromA);
    const fromB = `fleet-check-b-${Date.now().toString(36)}`;
    await setPrefix("b", fromB);
    await waitPrefix("a", fromB);
    await setPrefix("a", original.a);
    await waitPrefix("b", original.a);
    if (original.b !== original.a)
      console.log(
        `  note: B's own prefix was "${original.b}"; while synced it now shows A's "${original.a}"`,
      );
  } finally {
    await revokeA();
    await pairAtoB("control");
  }
}

if (step === "pair" || step === "route") {
  const opened = await api("a", "POST", "/api/mesh/route", { instanceId: b.instanceId });
  assert(
    opened.status === 200 && opened.json.httpBaseUrl.startsWith("http://127.0.0.1:"),
    `A opens a route to B (${opened.status} ${JSON.stringify(opened.json).slice(0, 90)})`,
  );
  const { httpBaseUrl, bearerToken } = granted(opened.json);
  // The descriptor moved to /.well-known/noli/ with the rename; older builds serve /.well-known/t3/.
  const described = await fetch(`${httpBaseUrl}/.well-known/noli/environment`);
  const descriptor = await (
    described.ok ? described : await fetch(`${httpBaseUrl}/.well-known/t3/environment`)
  ).json();
  assert(descriptor.label === b.name, `the route answers as B's environment "${descriptor.label}"`);
  const session = await (
    await fetch(`${httpBaseUrl}/api/auth/session`, {
      headers: { authorization: `Bearer ${bearerToken}` },
    })
  ).json();
  assert(
    session.authenticated === true,
    "B accepts the session it issued for A's Mesh identity, with no pairing code",
  );
  const anonymous = await (await fetch(`${httpBaseUrl}/api/auth/session`)).json();
  assert(
    anonymous.authenticated === false,
    "the route alone is not a credential: no token, no session",
  );
  const foreign = await (
    await fetch(`${httpBaseUrl}/api/auth/session`, {
      headers: { authorization: `Bearer ${localToken("b")}` },
    })
  ).json();
  assert(foreign.authenticated === false, "B's own local token is refused on the Mesh ingress");
  const offIngress = await (
    await fetch(`${ENV.b.url}/api/auth/session`, {
      headers: { authorization: `Bearer ${bearerToken}` },
    })
  ).json();
  assert(
    offIngress.authenticated === false,
    "the Mesh session is refused on B's loopback listener",
  );
  for (const [method, route] of [
    ["GET", "/"],
    ["POST", "/oauth/token"],
    ["POST", "/api/auth/browser-session"],
    ["POST", "/api/auth/pairing-token"],
  ]) {
    const response = await fetch(`${httpBaseUrl}${route}`, {
      method,
      headers: { authorization: `Bearer ${bearerToken}` },
    });
    assert(
      response.status === 404,
      `B's ${method} ${route} does not exist for a Mesh controller (${response.status})`,
    );
  }
  // /mcp is open at the ingress for peer-link sessions only (plan 5.2); the controller's own
  // Mesh session is refused there.
  const mcp = await fetch(`${httpBaseUrl}/mcp`, {
    headers: { authorization: `Bearer ${bearerToken}` },
  });
  assert(
    mcp.status === 401 || mcp.status === 403,
    `B's GET /mcp refuses a Mesh controller's own session (${mcp.status})`,
  );
  const management = await fetch(`${httpBaseUrl}/api/mesh/status`, {
    headers: { authorization: `Bearer ${bearerToken}` },
  });
  assert(management.status === 401, "a Mesh controller cannot manage B's Mesh");
  const direct = await fetch(`${ENV.b.url}/api/mesh/session`, { method: "POST" });
  assert(direct.status === 404, "the session bootstrap does not exist off the ingress");
  const sessions = execFileSync(
    process.execPath,
    [
      path.join(ROOT, "apps/server/dist/bin.mjs"),
      "auth",
      "session",
      "list",
      "--base-dir",
      ENV.b.base,
      "--json",
    ],
    { encoding: "utf8" },
  );
  assert(
    sessions.includes(`mesh:${a.instanceId}`),
    "B's session list holds one session for subject mesh:<A's controller id>",
  );
}

if (step === "revoke") {
  const { httpBaseUrl, bearerToken } = granted(
    (await api("a", "POST", "/api/mesh/route", { instanceId: b.instanceId })).json,
  );
  const before = await (
    await fetch(`${httpBaseUrl}/api/auth/session`, {
      headers: { authorization: `Bearer ${bearerToken}` },
    })
  ).json();
  assert(before.authenticated === true, "before revoking, A's session on B works");
  assert(
    (await command("b", { _tag: "revokeController", controllerId: a.instanceId })).status === 200,
    "B revokes A's grant",
  );
  await sleep(500);
  const reopened = await api("a", "POST", "/api/mesh/route", { instanceId: b.instanceId });
  assert(
    reopened.status === 409 && reopened.json?.reason === "denied",
    `A's next route is refused as denied: "${reopened.json?.detail}"`,
  );
  const after = await fetch(`${httpBaseUrl}/api/auth/session`, {
    headers: { authorization: `Bearer ${bearerToken}` },
  }).then(
    // A dial the helper now denies answers 403 with plain text from MeshForward.
    async (r) => (r.status === 403 ? { status: 403, detail: await r.text() } : r.json()),
    (error) => ({ failed: error.cause?.code ?? error.message }),
  );
  assert(
    after.authenticated !== true,
    `the old route no longer reaches B (${JSON.stringify(after).slice(0, 80)})`,
  );
  const sessions = execFileSync(
    process.execPath,
    [
      path.join(ROOT, "apps/server/dist/bin.mjs"),
      "auth",
      "session",
      "list",
      "--base-dir",
      ENV.b.base,
      "--json",
    ],
    { encoding: "utf8" },
  );
  assert(!sessions.includes(`mesh:${a.instanceId}`), "B's session for A's Mesh identity is gone");
}
if (step === "helper-stop") {
  // node mesh-api.mjs helper-stop <a|b>: stops that side's helper while a socket is open.
  const side = process.argv[3] ?? "a";
  const { httpBaseUrl, wsBaseUrl, bearerToken } = granted(
    (await api("a", "POST", "/api/mesh/route", { instanceId: b.instanceId })).json,
  );
  const auth = { authorization: `Bearer ${bearerToken}` };
  const ticket = await (
    await fetch(`${httpBaseUrl}/api/auth/websocket-ticket/rpc`, { method: "POST", headers: auth })
  ).json();
  const socket = new WebSocket(
    `${wsBaseUrl}/ws?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket.ticket)}`,
  );
  const opened = await new Promise((resolve) => {
    socket.addEventListener("open", () => resolve(true));
    socket.addEventListener("error", () => resolve(false));
  });
  assert(opened, "A holds an open RPC WebSocket to B through the Mesh route");
  const closed = new Promise((resolve) =>
    socket.addEventListener("close", () => resolve(Date.now())),
  );
  const pid = helperPid(side);
  const stoppedAt = Date.now();
  process.kill(pid, "SIGTERM");
  const running = () => {
    try {
      return !/^\d+ \(.*\) Z /.test(fs.readFileSync(`/proc/${pid}/stat`, "utf8"));
    } catch {
      return false;
    }
  };
  for (let i = 0; i < 100 && running(); i++) await sleep(100);
  assert(
    !running(),
    `${side.toUpperCase()}'s helper exited ${Date.now() - stoppedAt} ms after SIGTERM`,
  );
  // Probe before waiting for the socket: B's server restarts its helper after 5 s, and a socket
  // that only notices the stop on its next ping could outlast that, so a later probe races it.
  const during = await fetch(`${httpBaseUrl}/api/auth/session`, {
    headers: auth,
    signal: AbortSignal.timeout(3000),
  }).then(
    (r) => r.status,
    (error) => error.cause?.code ?? error.name,
  );
  assert(during !== 200, `with the helper stopped, the route carries nothing (${during})`);
  const down = await status(side);
  assert(
    down.available === false || down.state !== "online",
    `${side.toUpperCase()} reports Mesh as ${down.available ? down.state : "unavailable"}`,
  );
  // Ping as the client does (packages/client-runtime/src/rpc/session.ts: every 5 s). A flow the
  // dead helper held then fails on the next write; without traffic it can stay half-open.
  const pinger = setInterval(() => {
    if (socket.readyState === WebSocket.OPEN) socket.send('{"_tag":"Ping"}');
  }, 5000);
  const closedAt = await Promise.race([closed, sleep(30000).then(() => null)]);
  clearInterval(pinger);
  assert(
    closedAt !== null,
    closedAt === null
      ? `the WebSocket closed within 30 s after ${side.toUpperCase()}'s helper (pid ${pid}) stopped`
      : `the WebSocket closed ${closedAt - stoppedAt} ms after ${side.toUpperCase()}'s helper (pid ${pid}) stopped`,
  );
  const refused = await api("a", "POST", "/api/mesh/route", { instanceId: b.instanceId });
  // B's own server restarts its helper after 5 s, so on that side this can already succeed.
  if (side === "a")
    assert(
      refused.status === 409,
      `A cannot open a route meanwhile (409 ${refused.json?.reason}: ${refused.json?.detail})`,
    );
  else
    console.log(
      `  note: A's route attempt ${Date.now() - stoppedAt} ms after the stop answered ${refused.status} ${refused.json?.detail ?? ""}`,
    );
  let back = null;
  for (let i = 0; i < 60 && back === null; i++) {
    await sleep(1000);
    const again = await api("a", "POST", "/api/mesh/route", { instanceId: b.instanceId });
    if (again.status === 200) back = Date.now();
  }
  assert(
    back !== null,
    `the server restarted its helper and the route works again ${Math.round((back - stoppedAt) / 1000)} s after the stop`,
  );
}
console.log(`mesh api check passed: ${step}`);
