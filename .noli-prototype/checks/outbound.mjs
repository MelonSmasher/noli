// Lists every non-loopback destination the prototype's processes reached, from strace logs of
// both servers (and everything they spawned) plus a DNS capture for names.
// Usage: node outbound.mjs <capture dir>
import * as fs from "node:fs";
import * as path from "node:path";

const dir = process.argv[2];
const isLoopback = (ip) => ip.startsWith("127.") || ip === "::1" || ip === "0.0.0.0" || ip === "::";

// DNS: correlate each response with its question by client address, port and query id.
const questions = new Map();
const names = new Map();
for (const line of fs.readFileSync(path.join(dir, "dns.txt"), "utf8").split("\n")) {
  const query = line.match(/IP6? (\S+) > (\S+)\.53: (\d+)\+?(?: \[[^\]]*\])? (A|AAAA|HTTPS|SVCB|TXT|PTR|SRV)\? (\S+)/);
  if (query) {
    questions.set(`${query[1]}|${query[3]}`, query[5].replace(/\.$/, ""));
    continue;
  }
  const answer = line.match(/IP6? (\S+)\.53 > (\S+): (\d+)\*?-?\|?\$? (\d+)\/\d+\/\d+ (.*)$/);
  if (!answer) continue;
  const name = questions.get(`${answer[2]}|${answer[3]}`);
  if (name === undefined) continue;
  for (const record of answer[5].matchAll(/\b(?:A|AAAA) ([0-9a-f.:]+)/g)) {
    const ip = record[1].replace(/[,.]$/, "");
    if (!names.has(ip)) names.set(ip, new Set());
    names.get(ip).add(name);
  }
}

const rows = new Map();
const dnsNames = new Map();
const commands = new Map();
for (const file of fs.readdirSync(dir).filter((name) => name.startsWith("strace-"))) {
  const env = file.replace(/^strace-|\.log$/g, "");
  for (const line of fs.readFileSync(path.join(dir, file), "utf8").split("\n")) {
    const started = line.match(/^\d+<[^>]*> [\d.]+ execve\("([^"]+)", \[(.*?)\], 0x/);
    if (started) {
      const program = path.basename(started[1]);
      if (!commands.has(program)) commands.set(program, new Set());
      commands.get(program).add(started[2].replaceAll('"', "").replaceAll(", ", " ").slice(0, 200));
    }
    const head = line.match(/^(\d+)<([^>]*)> [\d.]+ (connect|sendto|sendmsg|sendmmsg)\(/);
    if (!head) continue;
    const [, , comm, call] = head;
    // Names this process asked the system resolver for (nss-resolve speaks JSON to systemd-resolved).
    for (const asked of line.matchAll(/ResolveHostname\\?",\\?"parameters\\?":\{\\?"name\\?":\\?"([^"\\]+)/g)) {
      const key = `${env}|${comm}`;
      if (!dnsNames.has(key)) dnsNames.set(key, new Set());
      dnsNames.get(key).add(asked[1]);
    }
    for (const address of line.matchAll(/sa_family=AF_INET6?, sin6?_port=htons\((\d+)\)(?:, sin6_flowinfo=htonl\(\d+\))?, (?:sin_addr=inet_addr\("([^"]+)"\)|inet_pton\(AF_INET6, "([^"]+)")/g)) {
      const port = address[1];
      const ip = address[2] ?? address[3];
      if (isLoopback(ip)) continue;
      const failed = / = -1 (ENETUNREACH|EADDRNOTAVAIL|EAFNOSUPPORT)/.test(line);
      const proto = call === "connect" ? "connect" : "udp-send";
      const key = `${env}|${comm}|${proto}|${ip}|${port}`;
      const row = rows.get(key) ?? { env, comm, proto, ip, port, count: 0, unreachable: 0 };
      row.count += 1;
      if (failed) row.unreachable += 1;
      rows.set(key, row);
    }
  }
}

const byProcess = new Map();
for (const row of rows.values()) {
  const key = `${row.env}|${row.comm}`;
  if (!byProcess.has(key)) byProcess.set(key, []);
  byProcess.get(key).push(row);
}
for (const [key, list] of [...byProcess].sort()) {
  const [env, comm] = key.split("|");
  console.log(`\n## env ${env}: ${comm}`);
  for (const command of commands.get(comm) ?? []) console.log(`  ran as: ${command}`);
  const asked = dnsNames.get(key);
  if (asked) console.log(`  resolver lookups: ${[...asked].sort().join(", ")}`);
  // One line per destination host and port; the UDP fan-out of WireGuard is summarised.
  const grouped = new Map();
  for (const row of list) {
    const label = [...(names.get(row.ip) ?? [])].sort().join(",") || "(no DNS name seen)";
    const groupKey = `${row.proto}|${label}|${row.port}`;
    const group = grouped.get(groupKey) ?? { proto: row.proto, label, port: row.port, ips: new Set(), count: 0, unreachable: 0 };
    group.ips.add(row.ip);
    group.count += row.count;
    group.unreachable += row.unreachable;
    grouped.set(groupKey, group);
  }
  for (const group of [...grouped.values()].sort((a, b) => a.label.localeCompare(b.label) || a.port - b.port)) {
    const ips = [...group.ips];
    console.log(
      `  ${group.proto.padEnd(8)} ${group.label}:${group.port}  [${ips.slice(0, 4).join(", ")}${ips.length > 4 ? `, +${ips.length - 4} more` : ""}]  x${group.count}${group.unreachable ? ` (${group.unreachable} unreachable)` : ""}`,
    );
  }
}
const processes = new Set();
for (const file of fs.readdirSync(dir).filter((name) => name.startsWith("strace-"))) {
  for (const match of fs.readFileSync(path.join(dir, file), "utf8").matchAll(/^\d+<([^>]*)>/gm)) processes.add(match[1]);
}
console.log(`\nprocesses traced: ${[...processes].sort().join(", ")}`);
if (process.argv[3]) {
  fs.writeFileSync(process.argv[3], JSON.stringify([...rows.values()].map((row) => ({ ...row, names: [...(names.get(row.ip) ?? [])] })), null, 1));
  console.log(`every destination written to ${process.argv[3]} (${rows.size} rows)`);
}
