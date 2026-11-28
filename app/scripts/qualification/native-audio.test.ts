import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { linuxAudioConfiguration, startLinuxAudio, type LinuxAudio } from "./native-audio";

test("private Linux audio has only an authenticated Unix endpoint and a null sink", () => {
  const configuration = linuxAudioConfiguration("/tmp/noli-audio-test");
  expect(configuration.environment.PULSE_SERVER).toBe("unix:/tmp/noli-audio-test/audio.sock");
  expect(configuration.environment.PULSE_SINK).toBe("noli_qualification");
  for (const [key, value] of Object.entries(configuration.environment)) {
    if (key !== "PULSE_SINK" && key !== "PULSE_SERVER") expect(value).toStartWith("/tmp/noli-audio-test/");
  }
  expect(configuration.script.split("\n").filter(line => line.startsWith("load-module "))).toEqual([
    "load-module module-native-protocol-unix socket=/tmp/noli-audio-test/audio.sock auth-cookie=/tmp/noli-audio-test/audio.cookie",
    "load-module module-null-sink sink_name=noli_qualification channels=2 rate=48000",
  ]);
  expect(configuration.client).toContain("autospawn = no");
  expect(configuration.alsa).toBe("pcm.!default { type null }\nctl.!default { type hw card -1 }\n");
  expect(configuration.script).not.toMatch(/module-(udev|alsa|jack|bluetooth|native-protocol-tcp)|include|auth-anonymous/);
  for (const path of ["relative", "/tmp/line\nbreak", "/tmp/with space", '/tmp/quote"']) expect(() => linuxAudioConfiguration(path)).toThrow();
});

test.skipIf(process.platform !== "linux")("private null output accepts real media and stops its owned daemon", async () => {
  const scratch = await mkdtemp(join(tmpdir(), "noli-audio-test-"));
  let audio: LinuxAudio | null = null;
  try {
    audio = await startLinuxAudio(scratch);
    const media = Bun.spawn(["gst-launch-1.0", "-q", "audiotestsrc", "num-buffers=10", "!", "audioconvert", "!", "pulsesink"], { env: { PATH: "/usr/bin:/bin", ...audio.environment }, stdout: "ignore", stderr: "pipe" });
    // A real GStreamer subprocess needs a wall-clock kill deadline, not fake time.
    const timeout = setTimeout(() => { if (media.exitCode === null && media.signalCode === null) media.kill("SIGKILL"); }, 10_000);
    try {
      const [failure, code] = await Promise.all([new Response(media.stderr).text(), media.exited]);
      expect(failure).toBe("");
      expect(code).toBe(0);
    } finally { clearTimeout(timeout); }
    await audio.stop();
    expect(audio.child.signalCode === "SIGTERM" || audio.child.exitCode === 0).toBe(true);
  } finally {
    if (audio) await audio.stop();
    await rm(scratch, { recursive: true, force: true });
  }
}, 30_000);
