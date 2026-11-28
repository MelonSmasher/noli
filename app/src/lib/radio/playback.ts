import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

type Status = 'live' | 'paused' | 'connecting' | 'error' | 'audio-unavailable' | 'elsewhere';
type Control = { action: 'start'; url: string; volume: number } | { action: 'stop' | 'resume' } | { action: 'volume'; volume: number };
type Event = { id: string; revision: number; status: Status };

/** One lifecycle command in flight, latest pending lifecycle/volume only. */
export function createDesktopPlayback(status: (value: Status) => void) {
  const id = crypto.randomUUID();
  let revision = 0;
  let disposed = false;
  let sending = false;
  let pending: { control: Control; revision: number } | null = null;
  let volume: number | null = null;
  let waiting = false;
  let cancelDeadline: (() => void) | null = null;
  function endWaiting() {
    waiting = false;
    cancelDeadline?.();
    cancelDeadline = null;
  }
  function startWaiting() {
    endWaiting();
    waiting = true;
    const current = revision;
    // The hidden media WebView can stall without firing its own timeout.
    // Diagnose once from the responsive conversation WebView instead.
    const timer = setTimeout(async () => {
      let result: Status | null = 'error';
      try { result = await invoke<Status | null>('radio_playback_timeout', { id, revision: current }); }
      catch { /* A failed diagnosis still ends the bounded startup wait. */ }
      if (disposed || current !== revision || !waiting) return;
      endWaiting();
      if (result) status(result);
    }, 15_000);
    cancelDeadline = () => clearTimeout(timer);
  }
  const ready = listen<Event>('noli://radio-playback', event => {
    if (disposed || event.payload.id !== id || event.payload.revision !== revision) return;
    if (event.payload.status === 'connecting') { if (!waiting) startWaiting(); }
    else endWaiting();
    status(event.payload.status);
  });
  async function flush() {
    if (sending) return;
    sending = true;
    try {
      await ready;
      while (pending || volume !== null) {
        const job = pending ?? { control: { action: 'volume' as const, volume: volume! }, revision };
        const { control, revision: current } = job;
        pending = null;
        if (control.action === 'volume') volume = null;
        try { await invoke('radio_playback_control', { id, revision: current, control }); }
        catch { if (!disposed && current === revision && !pending) { endWaiting(); status('error'); } }
      }
    } catch { if (!disposed) { endWaiting(); status('error'); } }
    finally { sending = false; }
  }
  const send = (control: Control) => {
    if (disposed) return;
    if (control.action === 'volume') {
      if (pending?.control.action === 'start') pending.control.volume = control.volume;
      else volume = control.volume;
    }
    else {
      pending = { control, revision: ++revision };
      // New starts already carry the latest volume; stop needs no volume.
      if (control.action === 'start' || control.action === 'stop') volume = null;
      if (control.action === 'start' || control.action === 'resume') startWaiting();
      else endWaiting();
    }
    void flush();
  };
  return {
    start: (url: string, value: number) => send({ action: 'start', url, volume: value }),
    stop: () => send({ action: 'stop' }),
    resume: () => send({ action: 'resume' }),
    volume: (value: number) => send({ action: 'volume', volume: value }),
    dispose() {
      send({ action: 'stop' });
      disposed = true;
      void ready.then(unlisten => unlisten(), () => {});
    },
  };
}
