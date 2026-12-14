// Lists every non-loopback destination the prototype's processes reached, from strace logs of
// both servers (and everything they spawned) plus, when present, a DNS capture (`dns.txt`, tcpdump
// text) for names. With `--allow <file>`, exits 1 when a destination is not on that list.
// Usage: node outbound.mjs <capture dir> [<destinations.json>] [--allow <allowed.json>]
import * as dns from "node:dns";
import * as fs from "node:fs";
import * as path from "node:path";

const args = process.argv.slice(2);
const allowAt = args.indexOf("--allow");
const allowFile = allowAt === -1 ? undefined : args.splice(allowAt, 2)[1];
if (allowAt !== -1 && allowFile === undefined) throw new Error("--allow needs a file");
const [dir, outFile] = args;
const isLoopback = (ip) => ip.startsWith("127.") || ip === "::1" || ip === "0.0.0.0" || ip === "::";

// DNS: correlate each response with its question by client address, port and query id.
const questions = new Map();
const names = new Map();
const dnsFile = path.join(dir, "dns.txt");
const dnsLines = fs.existsSync(dnsFile) ? fs.readFileSync(dnsFile, "utf8").split("\n") : [];
if (dnsLines.length === 0)
  console.log("no dns.txt in the capture: destinations are listed without names");
for (const line of dnsLines) {
  const query = line.match(
    /IP6? (\S+) > (\S+)\.53: (\d+)\+?(?: \[[^\]]*\])? (A|AAAA|HTTPS|SVCB|TXT|PTR|SRV)\? (\S+)/,
  );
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
// strace prints `-tt` (22:17:19.724088) or `-ttt` (1765491439.724088) timestamps.
const execLine = /^\d+<[^>]*> [\d:.]+ execve\("([^"]+)", \[(.*?)\], 0x/;
const callLine = /^(\d+)<([^>]*)> [\d:.]+ (connect|sendto|sendmsg|sendmmsg)\(/;
const networkCall = /\b(connect|sendto|sendmsg|sendmmsg)\(/;
let unparsed = 0;
for (const file of fs.readdirSync(dir).filter((name) => name.startsWith("strace-"))) {
  const env = file.replace(/^strace-|\.log$/g, "");
  for (const line of fs.readFileSync(path.join(dir, file), "utf8").split("\n")) {
    const started = line.match(execLine);
    if (started) {
      const program = path.basename(started[1]);
      if (!commands.has(program)) commands.set(program, new Set());
      commands.get(program).add(started[2].replaceAll('"', "").replaceAll(", ", " ").slice(0, 200));
    }
    const head = line.match(callLine);
    if (!head) {
      // A network call this parser cannot read would otherwise pass the gate unseen.
      if (networkCall.test(line) && !line.includes("<unfinished") && !line.includes("resumed>"))
        unparsed += 1;
      continue;
    }
    const [, , comm, call] = head;
    // Names this process asked the system resolver for (nss-resolve speaks JSON to systemd-resolved).
    for (const asked of line.matchAll(
      /ResolveHostname\\?",\\?"parameters\\?":\{\\?"name\\?":\\?"([^"\\]+)/g,
    )) {
      const key = `${env}|${comm}`;
      if (!dnsNames.has(key)) dnsNames.set(key, new Set());
      dnsNames.get(key).add(asked[1]);
    }
    for (const address of line.matchAll(
      /sa_family=AF_INET6?, sin6?_port=htons\((\d+)\)(?:, sin6_flowinfo=htonl\(\d+\))?, (?:sin_addr=inet_addr\("([^"]+)"\)|inet_pton\(AF_INET6, "([^"]+)")/g,
    )) {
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
    const group = grouped.get(groupKey) ?? {
      proto: row.proto,
      label,
      port: row.port,
      ips: new Set(),
      count: 0,
      unreachable: 0,
    };
    group.ips.add(row.ip);
    group.count += row.count;
    group.unreachable += row.unreachable;
    grouped.set(groupKey, group);
  }
  for (const group of [...grouped.values()].sort(
    (a, b) => a.label.localeCompare(b.label) || a.port - b.port,
  )) {
    const ips = [...group.ips];
    console.log(
      `  ${group.proto.padEnd(8)} ${group.label}:${group.port}  [${ips.slice(0, 4).join(", ")}${ips.length > 4 ? `, +${ips.length - 4} more` : ""}]  x${group.count}${group.unreachable ? ` (${group.unreachable} unreachable)` : ""}`,
    );
  }
}
const processes = new Set();
for (const file of fs.readdirSync(dir).filter((name) => name.startsWith("strace-"))) {
  for (const match of fs.readFileSync(path.join(dir, file), "utf8").matchAll(/^\d+<([^>]*)>/gm))
    processes.add(match[1]);
}
console.log(`\nprocesses traced: ${[...processes].sort().join(", ")}`);
if (outFile) {
  fs.writeFileSync(
    outFile,
    JSON.stringify(
      [...rows.values()].map((row) => ({ ...row, names: [...(names.get(row.ip) ?? [])] })),
      null,
      1,
    ),
  );
  console.log(`every destination written to ${outFile} (${rows.size} rows)`);
}
if (allowFile) {
  // A row is admitted when its process may reach anything, when process, address and port match
  // one listed destination, or when process and port match a listed host name whose addresses
  // (from the DNS capture, or looked up now) include the row's address.
  const allowed = JSON.parse(fs.readFileSync(allowFile, "utf8"));
  const anyDestination = new Set((allowed.anyDestination ?? []).map((entry) => entry.process));
  const destinations = new Set(
    (allowed.destinations ?? []).map(
      (entry) => `${entry.process}|${entry.ip.toLowerCase()}|${Number(entry.port)}`,
    ),
  );
  for (const entry of allowed.hosts ?? []) {
    const addresses = new Set(
      [...names].filter(([, hostNames]) => hostNames.has(entry.name)).map(([ip]) => ip),
    );
    const found = await dns.promises.lookup(entry.name, { all: true }).catch(() => []);
    for (const { address } of found) addresses.add(address);
    for (const ip of addresses) {
      destinations.add(`${entry.process}|${ip.toLowerCase()}|${Number(entry.port)}`);
    }
  }
  if (processes.size === 0 || unparsed > 0) {
    console.log(
      processes.size === 0
        ? `\nFAILED: ${dir} holds no strace log, so nothing was checked against ${allowFile}`
        : `\nFAILED: ${unparsed} network call line(s) in ${dir} could not be parsed`,
    );
    process.exit(1);
  }
  // glibc's getaddrinfo connects a UDP socket to each answer, port 0, to pick a source address
  // (RFC 6724). Nothing can be sent to port 0, so those rows are listed above but never refused.
  const refused = [...rows.values()].filter(
    (row) =>
      !(row.proto === "connect" && Number(row.port) === 0) &&
      !anyDestination.has(row.comm) &&
      !destinations.has(`${row.comm}|${row.ip.toLowerCase()}|${Number(row.port)}`),
  );
  for (const row of refused) {
    const label = [...(names.get(row.ip) ?? [])].join(",");
    console.log(
      `NOT ALLOWED: env ${row.env} ${row.comm} ${row.proto} ${row.ip}:${row.port}${label ? ` (${label})` : ""} x${row.count}`,
    );
  }
  if (refused.length > 0) {
    console.log(`\n${refused.length} destination(s) are not in ${allowFile}`);
    process.exit(1);
  }
  console.log(`every destination is allowed by ${allowFile}`);
}
