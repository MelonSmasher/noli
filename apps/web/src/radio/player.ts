// Adapted from NousResearch/hermes-agent desktop radio (MIT). See LICENSE.hermes-agent.
import {
  PRESETS,
  sameStation,
  uniqueStations,
  validStation,
  type ArtistLookupHost,
  type RadioNetwork,
  type RadioStorage,
  type Station,
} from "./core";
import {
  DICTATION_RECORDING_EVENT,
  dictationRecording as dictationRecordingNow,
} from "./dictation";

export type RadioStatus = "paused" | "connecting" | "live" | "error" | "elsewhere";
/** `activity` when the stream cannot be read for levels (no CORS, or WebKit). */
export type RadioMeterMode = "levels" | "activity";

export interface RadioPlayerState {
  readonly station: Station;
  readonly favorites: readonly Station[];
  readonly status: RadioStatus;
  readonly volume: number;
  readonly meterMode: RadioMeterMode;
}

export interface RadioPlayer {
  state(): RadioPlayerState;
  play(station?: Station, analyse?: boolean): Promise<void>;
  stop(nextStatus?: RadioStatus): void;
  toggle(): void;
  next(): void;
  setVolume(value: number): void;
  mute(): void;
  favorite(station: Station): void;
  /** Latest levels across `columns`, zero while nothing is playing. */
  waveform(columns: number): number[];
  dispose(): void;
}

export interface RadioPlayerContext {
  readonly storage: RadioStorage;
  readonly onChange: (state: RadioPlayerState) => void;
}

const PLAYBACK_CHANNEL = "noli:radio:playback";
const CONNECT_TIMEOUT_MS = 15_000;
// A gain that jumps in one sample clicks; every change ramps, the duck quickly, the restore slowly.
const DUCK_MS = 150;
const RESTORE_MS = 3000;
const ADJUST_MS = 40;
const DEFAULT_VOLUME = 25;

function duckedVolume(volume: number, recording: boolean): number {
  return recording ? (Math.min(volume, 50) / 100) * 0.2 : volume / 100;
}

export function createPlayer(ctx: RadioPlayerContext): RadioPlayer {
  const saved = ctx.storage.get("local.favorites", []);
  const previous = ctx.storage.get("local.station", null);
  const storedVolume = ctx.storage.get("local.volume", DEFAULT_VOLUME);
  let state: RadioPlayerState = {
    station: validStation(previous) ? previous : PRESETS[0]!,
    favorites: uniqueStations(Array.isArray(saved) ? saved.filter(validStation) : []),
    status: "paused",
    volume:
      typeof storedVolume === "number" && Number.isFinite(storedVolume)
        ? Math.max(0, Math.min(100, storedVolume))
        : DEFAULT_VOLUME,
    meterMode: "levels",
  };
  const update = (patch: Partial<RadioPlayerState>) => {
    state = { ...state, ...patch };
    ctx.onChange(state);
  };

  let audio: HTMLAudioElement | null = null;
  let audioContext: AudioContext | null = null;
  let source: MediaElementAudioSourceNode | null = null;
  let analyser: AnalyserNode | null = null;
  let output: GainNode | null = null;
  const waveformData = new Float32Array(2048);
  const plainStreams = new Set<string>();
  const webkit =
    /AppleWebKit/.test(navigator.userAgent) && !/Chrome|Chromium/.test(navigator.userAgent);
  let generation = 0;
  let playGeneration = -1;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;
  let lastVolume = state.volume || DEFAULT_VOLUME;
  let dictationRecording = dictationRecordingNow();
  // Ducking changes only the output level; the chosen volume and the stream stay as they are.
  const initialLevel = duckedVolume(state.volume, dictationRecording);
  let fade = { from: initialLevel, to: initialLevel, started: 0, duration: 0 };
  let volumeFade: ReturnType<typeof setTimeout> | undefined;
  const bus = new BroadcastChannel(PLAYBACK_CHANNEL);
  // Any value unique to this window will do; `crypto.randomUUID` is missing over plain http.
  const sender = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;

  function playbackLevel(time = performance.now()) {
    const progress = fade.duration ? Math.min(1, (time - fade.started) / fade.duration) : 1;
    return progress === 1 ? fade.to : fade.from + (fade.to - fade.from) * progress;
  }

  // Web Audio ramps on the audio thread. A stream without CORS has only `audio.volume`, so a
  // timer steps it; steps every 16 ms are too small to hear.
  function renderVolume() {
    clearTimeout(volumeFade);
    const time = performance.now();
    const level = playbackLevel(time);
    const remaining = Math.max(0, fade.started + fade.duration - time) / 1000;
    if (output && audioContext) {
      const at = audioContext.currentTime;
      output.gain.cancelScheduledValues(at);
      // Holds the level from our own clock; the param's `value` can lag mid-ramp and snap back.
      output.gain.setValueAtTime(level, at);
      if (remaining) output.gain.linearRampToValueAtTime(fade.to, at + remaining);
    } else if (audio) {
      audio.volume = level;
      if (remaining) volumeFade = setTimeout(renderVolume, Math.min(16, remaining * 1000));
    }
  }

  function applyVolume(target: number, duration: number) {
    const started = performance.now();
    // A stalled timer leaves `audio.volume` behind the record; start from what is audible.
    const from = !output && audio ? audio.volume : playbackLevel(started);
    fade = { from, to: target, started, duration: audio ? duration : 0 };
    renderVolume();
  }

  function stop(nextStatus: RadioStatus = "paused") {
    generation++;
    clearTimeout(timeout);
    clearTimeout(volumeFade);
    source?.disconnect();
    analyser?.disconnect();
    output?.disconnect();
    output = null;
    source = null;
    analyser = null;
    if (audioContext?.state === "running") void audioContext.suspend();
    if (audio) {
      audio.pause();
      audio.removeAttribute("src");
      audio.load();
      audio.remove();
      audio = null;
    }
    update({ status: nextStatus });
  }

  async function play(next: Station = state.station, analyse = true) {
    if (disposed || !validStation(next)) return;
    stop();
    const token = generation;
    ctx.storage.set("local.station", next);
    // oxlint-disable-next-line unicorn/require-post-message-target-origin -- BroadcastChannel.postMessage takes no target origin
    bus.postMessage({ type: "play", sender });
    const element = new Audio();
    audio = element;
    element.dataset.noliRadioAudio = "true";
    element.hidden = true;
    element.preload = "none";
    // The analyser needs CORS; a stream that refuses it plays again without levels.
    const metered = !webkit && analyse && !plainStreams.has(next.url);
    update({ station: next, status: "connecting", meterMode: metered ? "levels" : "activity" });
    if (metered) element.crossOrigin = "anonymous";
    document.body.append(element);
    if (!metered) renderVolume();
    const current = () => !disposed && token === generation;
    const fail = () => {
      if (!current()) return;
      if (metered) {
        plainStreams.add(next.url);
        void play(next, false);
      } else stop("error");
    };
    element.addEventListener("playing", () => {
      if (!current()) return;
      clearTimeout(timeout);
      playGeneration = token;
      update({ status: "live" });
    });
    // Media keys or a dictation tool can pause the element; keep the stream so it can resume.
    // The radio's own Pause is destructive: it bumps the generation before pausing.
    element.addEventListener("pause", () => {
      if (current() && element.paused && !element.ended) update({ status: "paused" });
    });
    element.addEventListener("waiting", () => {
      if (!current()) return;
      update({ status: "connecting" });
      clearTimeout(timeout);
      timeout = setTimeout(fail, CONNECT_TIMEOUT_MS);
    });
    element.addEventListener("error", fail);
    element.addEventListener("ended", fail);
    timeout = setTimeout(fail, CONNECT_TIMEOUT_MS);
    element.src = next.url;
    try {
      if (metered) {
        audioContext ??= new AudioContext();
        analyser = audioContext.createAnalyser();
        analyser.fftSize = waveformData.length;
        source = audioContext.createMediaElementSource(element);
        output = audioContext.createGain();
        renderVolume();
        source.connect(analyser);
        analyser.connect(output);
        output.connect(audioContext.destination);
        await audioContext.resume();
        if (!current()) return;
        // The clock stood still while suspended; restart the ramp on the running one.
        renderVolume();
      }
      await element.play();
    } catch {
      fail();
    }
  }

  // Resumes a stream something else paused. False when it is not intact (never started, our own
  // Pause, or another window took over), so the caller reconnects instead.
  function resume(): boolean {
    if (disposed || !audio || generation !== playGeneration || state.status !== "paused")
      return false;
    const token = generation;
    update({ status: "connecting" });
    audio
      .play()
      .then(() => {
        if (!disposed && token === generation) {
          clearTimeout(timeout);
          update({ status: "live" });
        }
      })
      .catch(() => {
        if (!disposed && token === generation) stop("error");
      });
    return true;
  }

  function toggle() {
    if (state.status === "live" || state.status === "connecting") stop();
    else if (!resume()) void play();
  }

  function next() {
    const queue = uniqueStations([...state.favorites, ...PRESETS, state.station]);
    const index = queue.findIndex((item) => sameStation(item, state.station));
    void play(queue[(index + 1) % queue.length]);
  }

  function setVolume(value: number) {
    const volume = Math.max(0, Math.min(100, value));
    update({ volume });
    applyVolume(duckedVolume(volume, dictationRecording), ADJUST_MS);
    ctx.storage.set("local.volume", volume);
  }

  function mute() {
    if (state.volume) {
      lastVolume = state.volume;
      setVolume(0);
    } else setVolume(lastVolume);
  }

  function favorite(item: Station) {
    const favorites = state.favorites.some((value) => sameStation(value, item))
      ? state.favorites.filter((value) => !sameStation(value, item))
      : [...state.favorites, item];
    update({ favorites });
    ctx.storage.set("local.favorites", favorites);
  }

  bus.onmessage = (event: MessageEvent<{ type?: unknown; sender?: unknown } | null>) => {
    if (event.data?.type === "play" && event.data.sender !== sender) stop("elsewhere");
  };

  // Dictation tools pause the stream to listen, then deliver the transcript as a paste into the
  // focused field. That paste is the only sign dictation finished, so it resumes the stream.
  const onPaste = (event: Event) => {
    const target = event.target;
    if (
      target instanceof HTMLTextAreaElement ||
      target instanceof HTMLInputElement ||
      (target instanceof HTMLElement && target.isContentEditable)
    )
      resume();
  };
  const onDictationRecording = (event: Event) => {
    const recording = event instanceof CustomEvent && event.detail === true;
    if (recording === dictationRecording) return;
    dictationRecording = recording;
    applyVolume(duckedVolume(state.volume, recording), recording ? DUCK_MS : RESTORE_MS);
  };
  document.addEventListener("paste", onPaste);
  window.addEventListener(DICTATION_RECORDING_EVENT, onDictationRecording);

  function waveform(columns: number): number[] {
    if (state.status !== "live" || !analyser || !audioContext)
      return Array.from<number>({ length: columns }).fill(0);
    analyser.getFloatTimeDomainData(waveformData);
    // A short trace from a rising zero crossing reads like an oscilloscope; fixed gain keeps
    // silence flat.
    const span = Math.floor(audioContext.sampleRate * 0.004);
    let start = 0;
    for (let i = 1; i < waveformData.length - span; i++) {
      if (waveformData[i - 1]! < 0 && waveformData[i]! >= 0) {
        start = i;
        break;
      }
    }
    return Array.from({ length: columns }, (_, x) => {
      const from = start + Math.floor((x * span) / columns);
      const to = start + Math.floor(((x + 1) * span) / columns);
      let sum = 0;
      for (let i = from; i < to; i++) sum += waveformData[i]!;
      return Math.max(-1, Math.min(1, (sum / Math.max(1, to - from)) * 2));
    });
  }

  function dispose() {
    if (disposed) return;
    stop();
    disposed = true;
    document.removeEventListener("paste", onPaste);
    window.removeEventListener(DICTATION_RECORDING_EVENT, onDictationRecording);
    bus.close();
    if (audioContext) void audioContext.close();
  }

  return {
    state: () => state,
    play,
    stop,
    toggle,
    next,
    setVolume,
    mute,
    favorite,
    waveform,
    dispose,
  };
}

export const radioNetwork: RadioNetwork = {
  fetch: (url, init) => fetch(url, init),
  setTimeout: (run, ms) => setTimeout(run, ms),
  clearTimeout: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

/** Artist lookups hold one lock across windows while pacing MusicBrainz. */
export function artistLookup(storage: RadioStorage): ArtistLookupHost {
  return {
    ...radioNetwork,
    storage,
    lock: (name, signal, task) => {
      // Web Locks exist only in secure contexts; without them only this window paces itself.
      if (typeof navigator.locks === "undefined") {
        signal.throwIfAborted();
        return task();
      }
      return navigator.locks.request(name, { signal }, task);
    },
  };
}
