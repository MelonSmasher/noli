import { join } from "node:path";

/** No service directories: a private bus must not activate the user's portals. */
export function privateBusConfig(socket: string): string {
  const escaped = socket.replaceAll("&", "&amp;").replaceAll('"', "&quot;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
  return `<busconfig><type>session</type><listen>unix:path=${escaped}</listen><auth>EXTERNAL</auth><policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>\n`;
}

export function linuxScratchEnvironment(scratch: string): Record<string, string> {
  return {
    PATH: "/usr/bin:/bin", LANG: "C.UTF-8",
    HOME: join(scratch, "home"),
    XDG_DATA_HOME: join(scratch, "home/.local/share"),
    XDG_CONFIG_HOME: join(scratch, "home/.config"),
    XDG_CACHE_HOME: join(scratch, "home/.cache"),
    XDG_STATE_HOME: join(scratch, "home/.local/state"),
    XDG_RUNTIME_DIR: join(scratch, "runtime"),
    TMPDIR: join(scratch, "tmp"),
    NOLI_DATA_DIR: join(scratch, "data"),
    NOLI_SERVER_DIR: join(scratch, "srv"),
    NOLI_SECRET_STORE: "file",
    NO_AT_BRIDGE: "1", GTK_A11Y: "none",
    // No personal PulseAudio/PipeWire server, and no playback to speakers.
    PULSE_SERVER: `unix:${join(scratch, "no-audio.sock")}`,
    ALSA_CONFIG_PATH: join(scratch, "alsa.conf"),
  };
}

/** HOME alone does not redirect macOS shared WebKit/Keychain locations. */
export function macScratchSandbox(home: string): string {
  return `(version 1)\n(allow default)\n(deny file-read* file-write* (subpath ${JSON.stringify(home)}))\n`;
}

/** The sandbox also denies the app's own bundle when it lives under the real home. */
export function insideDirectory(path: string, directory: string): boolean {
  const root = directory.replace(/\/+$/, "");
  return path === root || path.startsWith(`${root}/`);
}
