import { existsSync } from "node:fs";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import type { Subprocess } from "bun";

export interface LinuxAudio {
  child: Subprocess;
  environment: Record<string, string>;
  stop(): Promise<void>;
}

/** A real media clock, with no hardware modules, desktop bus or user sockets. */
export function linuxAudioConfiguration(scratch: string) {
  const socket = join(scratch, "audio.sock");
  // PulseAudio's startup script has its own token syntax. mkdtemp roots used by
  // native.ts are simple paths; reject delimiters instead of interpolating them.
  if (!/^\/[a-zA-Z0-9_./-]+$/.test(socket)) throw new Error("Private audio requires a simple absolute scratch path");
  return {
    environment: {
      HOME: join(scratch, "home"),
      XDG_CONFIG_HOME: join(scratch, "home/.config"),
      XDG_DATA_HOME: join(scratch, "home/.local/share"),
      XDG_CACHE_HOME: join(scratch, "home/.cache"),
      XDG_STATE_HOME: join(scratch, "home/.local/state"),
      XDG_RUNTIME_DIR: join(scratch, "runtime"),
      TMPDIR: join(scratch, "tmp"),
      PULSE_SERVER: `unix:${socket}`,
      PULSE_SINK: "noli_qualification",
      PULSE_COOKIE: join(scratch, "audio.cookie"),
      PULSE_CLIENTCONFIG: join(scratch, "pulse-client.conf"),
      ALSA_CONFIG_PATH: join(scratch, "alsa.conf"),
    },
    script: `.fail\nload-module module-native-protocol-unix socket=${socket} auth-cookie=${join(scratch, "audio.cookie")}\nload-module module-null-sink sink_name=noli_qualification channels=2 rate=48000\nset-default-sink noli_qualification\n`,
    client: "autospawn = no\nenable-shm = no\n",
    alsa: "pcm.!default { type null }\nctl.!default { type hw card -1 }\n",
    socket,
  };
}

export async function startLinuxAudio(scratch: string): Promise<LinuxAudio> {
  const executable = Bun.which("pulseaudio"), pactl = Bun.which("pactl");
  if (!executable || !pactl) throw new Error("Linux native qualification requires pulseaudio and pactl on PATH for private null-output playback");
  const configuration = linuxAudioConfiguration(scratch);
  for (const key of ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "TMPDIR"] as const) {
    await mkdir(configuration.environment[key], { recursive: true, mode: 0o700 });
  }
  const script = join(scratch, "audio.pa");
  await writeFile(script, configuration.script, { mode: 0o600 });
  await writeFile(configuration.environment.PULSE_CLIENTCONFIG, configuration.client, { mode: 0o600 });
  await writeFile(configuration.environment.ALSA_CONFIG_PATH, configuration.alsa, { mode: 0o600 });
  const environment = { PATH: "/usr/bin:/bin", LANG: "C.UTF-8", ...configuration.environment };
  const child = Bun.spawn([executable, "-n", `--file=${script}`, "--daemonize=no", "--use-pid-file=no", "--exit-idle-time=-1", "--disable-shm=yes", "--disallow-module-loading=yes", "--log-level=error", "--log-target=stderr"], { env: environment, stdin: "ignore", stdout: "ignore", stderr: "pipe" });
  let errors = "";
  const diagnostics = (async () => {
    const decoder = new TextDecoder();
    for await (const chunk of child.stderr) errors = (errors + decoder.decode(chunk, { stream: true })).slice(-4096);
  })();
  async function stop() {
    let forced = false;
    if (child.exitCode === null && child.signalCode === null) {
      child.kill("SIGTERM");
      const timer = setTimeout(() => {
        if (child.exitCode === null && child.signalCode === null) { forced = true; child.kill("SIGKILL"); }
      }, 5000);
      try { await child.exited; } finally { clearTimeout(timer); }
    }
    await child.exited;
    await diagnostics;
    if (forced) throw new Error("Private null audio did not finish normal shutdown");
  }
  try {
    const deadline = Date.now() + 10_000;
    while (!existsSync(configuration.socket)) {
      if (child.exitCode !== null || child.signalCode !== null || Date.now() >= deadline) throw new Error(`Private null audio did not start: ${errors}`);
      await Bun.sleep(50);
    }
    const probe = Bun.spawn([pactl, "--format=json", "list", "sinks"], { env: environment, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
    const timer = setTimeout(() => { if (probe.exitCode === null && probe.signalCode === null) probe.kill("SIGKILL"); }, Math.max(1, deadline - Date.now()));
    try {
      const [output, failure, code] = await Promise.all([new Response(probe.stdout).text(), new Response(probe.stderr).text(), probe.exited]);
      if (code !== 0) throw new Error(`Private null audio handshake failed: ${failure.slice(-4096)}`);
      const sinks: unknown = JSON.parse(output);
      if (!Array.isArray(sinks) || sinks.length !== 1) throw new Error("Private audio must expose exactly the qualification null sink");
      const sink: unknown = sinks[0];
      if (!sink || typeof sink !== "object" || !("name" in sink) || sink.name !== "noli_qualification" || !("driver" in sink) || sink.driver !== "module-null-sink.c") throw new Error("Private audio must expose exactly the qualification null sink");
    } finally { clearTimeout(timer); }
    return { child, environment: configuration.environment, stop };
  } catch (error) {
    await stop();
    throw error;
  }
}
