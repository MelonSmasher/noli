// @ts-nocheck
// Adapted from NousResearch/hermes-agent desktop radio (MIT). See packages/presentation/src/radio/LICENSE.
import { writable, get } from "svelte/store";
import { PRESETS, sameStation, uniqueStations, validStation, type ArtistLookupHost, type RadioNetwork, type RadioStorage, type Station } from '@melonsmasher/noli-presentation/radio';
import { streamSamples, nativeSamplesAvailable, SAMPLE_JITTER_MS } from './stream-samples';
import { createDesktopPlayback } from './playback';
function atom(value) { const store = writable(value); return { ...store, get: () => get(store) }; }
const ID = 'radio'

/** A player value the UI reads and subscribes to. */
export interface RadioAtom<T> { get(): T; subscribe(run: (value: T) => void): () => void }

/** The radio player's UI contract. */
export interface RadioPlayer {
  station: RadioAtom<Station>; favorites: RadioAtom<Station[]>; status: RadioAtom<string>; volume: RadioAtom<number>; open: RadioAtom<boolean>;
  meterMode: RadioAtom<string>; sampleFreshness: RadioAtom<string>; samplingError: RadioAtom<string>;
  setVisualizationVisible(visible: boolean): void; refreshSampleFreshness(): string;
  play(station?: Station, analyse?: boolean): Promise<void>; stop(nextStatus?: string): void; toggle(): void; next(): void; setVolume(value: number): void; mute(): void; favorite(station: Station): void;
  /** Latest levels across `columns`, zero while nothing fresh is playing. */
  waveform(columns: number): number[];
}

/** What a player needs from its host: device storage and a teardown hook. */
export interface RadioPlayerContext { storage: RadioStorage; onDispose(cleanup: () => void): void }

function createPlayer(ctx: RadioPlayerContext): RadioPlayer {
  const saved = ctx.storage.get('local.favorites', [])
  const favorites = atom(uniqueStations(Array.isArray(saved) ? saved.filter(validStation) : []))
  const previous = ctx.storage.get('local.station', null)
  const station = atom(validStation(previous) ? previous : PRESETS[0])
  const storedVolume = ctx.storage.get('local.volume', 25)
  const volume = atom(Number.isFinite(storedVolume) ? Math.max(0, Math.min(100, storedVolume)) : 25)
  let dictationRecording = false
  // Duck output only; keep the selected/persisted volume and live stream intact.
  let playbackVolume = volume.get() / 100
  let volumeFade = null
  function applyVolume(target, fade = false) {
    clearTimeout(volumeFade)
    const initial = playbackVolume
    const started = performance.now()
    const update = () => {
      const progress = fade && (audio || desktop) ? Math.min(1, (performance.now() - started) / 3000) : 1
      playbackVolume = progress === 1 ? target : initial + (target - initial) * progress
      if (output) output.gain.value = playbackVolume
      else if (audio) audio.volume = playbackVolume
      if (desktop) desktop.volume(playbackVolume)
      volumeFade = progress < 1 ? setTimeout(update, 25) : null
    }
    update()
  }
  const status = atom('paused')
  const meterMode = atom('levels')
  const sampleFreshness = atom('waiting')
  const samplingError = atom('')
  const plainStreams = new Set()
  const open = atom(false)
  let audio = null
  let audioContext = null
  let source = null
  let analyser = null
  let output = null
  const waveformData = new Float32Array(2048)
  const webkit = /AppleWebKit/.test(navigator.userAgent) && !/Chrome|Chromium/.test(navigator.userAgent)
  const nativeMeter = nativeSamplesAvailable()
  let sampleRequest = null
  let decodedSamples = null
  let decodedRate = 48000
  let decodedAt = 0
  let sampleTimer = null
  let samplingFailed = false
  let visualizationVisible = true
  let desiredSamples = null
  let sampleOperation = null
  const desktop = nativeMeter ? createDesktopPlayback(value => {
    if (disposed) return
    if (value === 'live') {
      clearTimeout(timeout); playGeneration = generation; status.set('live')
      const token = generation
      startSamples(station.get(), () => !disposed && generation === token)
    } else if (value === 'paused' || value === 'elsewhere' || value === 'error' || value === 'audio-unavailable') {
      stopSamples(); status.set(value)
      if (value === 'elsewhere' || value === 'error' || value === 'audio-unavailable') playGeneration = -1
    } else { stopSamples(); status.set(value) }
  }) : null
  function stopSamples() {
    clearTimeout(sampleTimer)
    desiredSamples = null
    sampleRequest?.abort()
    decodedSamples = null
  }
  function startSamples(next, current) {
    if (!nativeMeter || !visualizationVisible || samplingFailed || !current()) return
    desiredSamples = { next, current }
    void pumpSamples()
  }
  async function pumpSamples() {
    if (sampleOperation) return
    sampleOperation = true
    try {
      while (desiredSamples && visualizationVisible && !samplingFailed) {
        const { next, current } = desiredSamples
        desiredSamples = null
        if (!current() || status.get() !== 'live') continue
        const request = new AbortController()
        sampleRequest = request
        sampleFreshness.set('waiting')
        const valid = () => current() && sampleRequest === request && !request.signal.aborted
        const fail = error => {
          if (!valid()) return
          samplingFailed = true
          samplingError.set(error instanceof Error ? error.message : 'Radio visualization stream ended.')
          stopSamples()
          sampleFreshness.set('unavailable')
        }
        const arm = () => {
          clearTimeout(sampleTimer)
          sampleTimer = setTimeout(() => fail(new Error('Radio visualization samples timed out.')), 15000)
        }
        arm()
        try {
          await streamSamples(next.url, request.signal, (samples, rate, age) => {
            if (!valid()) return
            decodedSamples = samples; decodedRate = rate; decodedAt = performance.now() - age
            sampleFreshness.set('fresh')
            arm()
          })
          fail()
        } catch (error) { fail(error) }
        finally { clearTimeout(sampleTimer); if (sampleRequest === request) sampleRequest = null }
      }
    } finally { sampleOperation = null }
  }
  function setVisualizationVisible(visible) {
    if (visualizationVisible === visible) return
    visualizationVisible = visible
    if (!visible) { stopSamples(); sampleFreshness.set(samplingFailed ? 'unavailable' : 'suspended') }
    else if (status.get() === 'live') {
      const token = generation
      startSamples(station.get(), () => !disposed && generation === token)
    }
  }
  function refreshSampleFreshness() {
    if (nativeMeter && decodedSamples && visualizationVisible && !samplingFailed) {
      sampleFreshness.set(performance.now() - decodedAt > SAMPLE_JITTER_MS ? 'stale' : 'fresh')
    }
    return sampleFreshness.get()
  }
  let generation = 0
  let playGeneration = -1
  let timeout = null
  let disposed = false
  let lastVolume = volume.get() || 25
  const bus = new BroadcastChannel('noli:radio:playback')
  const windowId = crypto.randomUUID()

  function stop(nextStatus = 'paused') {
    generation++
    clearTimeout(timeout)
    stopSamples()
    desktop?.stop()
    source?.disconnect()
    analyser?.disconnect()
    output?.disconnect()
    output = null
    source = null
    analyser = null
    if (audioContext?.state === 'running') void audioContext.suspend()
    if (audio) {
      audio.pause()
      audio.removeAttribute('src')
      audio.load()
      audio.remove()
      audio = null
    }
    status.set(nextStatus)
  }

  async function play(next = station.get(), analyse = true) {
    if (disposed || !validStation(next)) return
    stop()
    const token = generation
    samplingFailed = false
    samplingError.set('')
    sampleFreshness.set(visualizationVisible ? 'waiting' : 'suspended')
    station.set(next)
    ctx.storage.set('local.station', next)
    status.set('connecting')
    bus.postMessage({ type: 'play', sender: windowId })
    if (desktop) {
      meterMode.set('levels')
      desktop.start(next.url, playbackVolume)
      return
    }
    const element = new Audio()
    audio = element
    element.dataset.noliRadioAudio = 'true'
    element.hidden = true
    element.preload = 'none'
    // Desktop playback needs no CORS permission; native decoding supplies
    // visualization independently. Browser-only playback uses its analyser.
    const metered = !nativeMeter && !webkit && analyse && !plainStreams.has(next.url)
    meterMode.set(nativeMeter || metered ? 'levels' : 'activity')
    if (!nativeMeter) sampleFreshness.set(metered ? 'fresh' : 'unavailable')
    if (metered) element.crossOrigin = 'anonymous'
    element.volume = metered ? 1 : playbackVolume
    document.body.append(element)
    const current = () => !disposed && token === generation
    const fail = () => {
      if (!current()) return
      if (metered) {
        plainStreams.add(next.url)
        void play(next, false)
      } else stop('error')
    }
    element.addEventListener('playing', () => {
      if (current()) {
        clearTimeout(timeout); playGeneration = token; status.set('live')
        startSamples(next, current)
      }
    })
    // Browser/media controls can pause the element outside our buttons.
    // Reflect that state instead of showing a frozen trace as live playback.
    // Non-destructive: an external controller (macOS media keys, a dictation
    // tool pausing audio to listen) may resume the same element afterwards,
    // so the stream must survive. The plugin's own Pause control stays
    // destructive — toggle() advances the generation first, so the pause
    // event it triggers fails the current() guard and still runs stop().
    element.addEventListener('pause', () => {
      if (current() && element.paused && !element.ended) {
        stopSamples()
        status.set('paused')
      }
    })
    element.addEventListener('waiting', () => {
      if (current()) { status.set('connecting'); clearTimeout(timeout); timeout = setTimeout(fail, 15000) }
    })
    element.addEventListener('error', fail)
    element.addEventListener('ended', fail)
    timeout = setTimeout(fail, 15000)
    element.src = next.url
    try {
      if (metered) {
        audioContext ??= new AudioContext()
        analyser = audioContext.createAnalyser()
        analyser.fftSize = waveformData.length
        source = audioContext.createMediaElementSource(element)
        output = audioContext.createGain()
        output.gain.value = playbackVolume
        source.connect(analyser)
        analyser.connect(output)
        output.connect(audioContext.destination)
        await audioContext.resume()
        if (!current()) return
      }
      await element.play()
    } catch { fail() }
  }

  function toggle() {
    if (status.get() === 'live' || status.get() === 'connecting') stop()
    else if (!resume()) void play()
  }

  // Dictation tools (Fluid Voice) pause the stream to hear the microphone,
  // then deliver the transcript as a paste-like insertion into the focused
  // field. No media-session resume event ever follows, so the only
  // renderer-visible "dictation is done" signal is the text itself arriving
  // in the composer. On that signal the plugin resumes the preserved stream.
  // Never resumed on window focus — that would override an intentional pause.
  // Returns false when the stream is not intact (fresh start, the plugin's
  // own destructive Pause, a stop from another window), so callers can fall
  // back to a full reconnect.
  function resume() {
    if (disposed || (!audio && !desktop) || generation !== playGeneration || status.get() !== 'paused') return false
    const token = generation
    status.set('connecting')
    if (desktop) { desktop.resume(); return true }
    void audio
      .play()
      .then(() => {
        if (!disposed && token === generation) { clearTimeout(timeout); status.set('live') }
      })
      .catch(() => {
        if (!disposed && token === generation) stop('error')
      })
    return true
  }

  function next() {
    const queue = uniqueStations([...favorites.get(), ...PRESETS, station.get()])
    const index = queue.findIndex(item => sameStation(item, station.get()))
    void play(queue[(index + 1) % queue.length])
  }

  function setVolume(value) {
    const nextVolume = Math.max(0, Math.min(100, value))
    volume.set(nextVolume)
    applyVolume(dictationRecording ? Math.min(nextVolume, 50) / 100 * .2 : nextVolume / 100)
    ctx.storage.set('local.volume', nextVolume)
  }

  function mute() {
    if (volume.get()) { lastVolume = volume.get(); setVolume(0) }
    else setVolume(lastVolume)
  }

  function favorite(item) {
    const current = favorites.get()
    const nextFavorites = current.some(value => sameStation(value, item)) ? current.filter(value => !sameStation(value, item)) : [...current, item]
    favorites.set(nextFavorites)
    ctx.storage.set('local.favorites', nextFavorites)
  }

  bus.onmessage = event => {
    if (event.data?.type === 'play' && event.data.sender !== windowId) stop('elsewhere')
  }

  // Dictation completion: Fluid Voice delivers the transcript as a paste into
  // the focused editable field (its Electron delivery path is a guarded ⌘V,
  // a real DOM paste event). resume() no-ops unless the stream was paused
  // externally and is still intact, so ordinary pastes while stopped, errored
  // or intentionally paused (the plugin's own Pause is destructive) do nothing.
  const onTextInserted = event => {
    const target = event.target
    const editable = target instanceof HTMLTextAreaElement
      || target instanceof HTMLInputElement
      || (target instanceof HTMLElement && target.isContentEditable)
    if (editable) void resume()
  }
  document.addEventListener('paste', onTextInserted)
  const onDictationRecording = event => {
    const recording = event.detail === true
    if (recording === dictationRecording) return
    dictationRecording = recording
    applyVolume(recording ? Math.min(volume.get(), 50) / 100 * .2 : volume.get() / 100, !recording)
  }
  window.addEventListener('noli:dictation-recording', onDictationRecording)
  function waveform(columns) {
    if (status.get() !== 'live') return Array(columns).fill(0)
    if (nativeMeter) {
      if (!decodedSamples || refreshSampleFreshness() !== 'fresh') return Array(columns).fill(0)
      const elapsed = Math.floor((performance.now() - decodedAt) * decodedRate / 1000)
      const start = Math.min(elapsed, Math.max(0, decodedSamples.length - waveformData.length))
      waveformData.fill(0)
      waveformData.set(decodedSamples.subarray(start, start + waveformData.length))
    } else {
      if (!analyser) return Array(columns).fill(0)
      analyser.getFloatTimeDomainData(waveformData)
    }
    // A short, rising-edge-triggered trace reads like an oscilloscope rather
    // than unrelated frequency bars. Fixed gain leaves silence genuinely flat.
    const span = Math.floor((nativeMeter ? decodedRate : audioContext.sampleRate) * .004)
    let start = 0
    for (let i = 1; i < waveformData.length - span; i++) {
      if (waveformData[i - 1] < 0 && waveformData[i] >= 0) { start = i; break }
    }
    return Array.from({ length: columns }, (_, x) => {
      const from = start + Math.floor(x * span / columns)
      const to = start + Math.floor((x + 1) * span / columns)
      let sum = 0
      for (let i = from; i < to; i++) sum += waveformData[i]
      return Math.max(-1, Math.min(1, sum / Math.max(1, to - from) * 2))
    })
  }

  ctx.onDispose(() => {
    disposed = true
    clearTimeout(volumeFade)
    document.removeEventListener('paste', onTextInserted)
    window.removeEventListener('noli:dictation-recording', onDictationRecording)
    stop()
    desktop?.dispose()
    bus.close()
    if (audioContext) void audioContext.close()
  })
  return { station, favorites, volume, status, meterMode, sampleFreshness, samplingError, setVisualizationVisible, refreshSampleFreshness, open, play, stop, toggle, next, setVolume, mute, favorite, waveform }
}

/** Desktop network for station search and track metadata. */
const radioNetwork: RadioNetwork = {
  fetch: (url, init) => fetch(url, init),
  setTimeout: (run, ms) => setTimeout(run, ms),
  clearTimeout: handle => clearTimeout(handle),
}

/** Artist lookups hold one lock across desktop windows while pacing MusicBrainz. */
function artistLookup(storage: RadioStorage): ArtistLookupHost {
  return { ...radioNetwork, storage, lock: (name, signal, task) => navigator.locks.request(name, { signal }, task) }
}

export { createPlayer, radioNetwork, artistLookup };
