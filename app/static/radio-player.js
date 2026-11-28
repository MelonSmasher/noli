// This page has no conversation state or app storage. Audible WebKit activation
// can block only this playback context. Status messages contain no audio data.
const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
let audio = null;
let owner = null;
let revision = 0;
let timeout = null;
let lastStatus = null;
const report = status => {
  if (!owner || lastStatus === status) return;
  lastStatus = status;
  void invoke('radio_playback_status', { event: { id: owner, revision, status } }).catch(() => {});
};
function release() {
  clearTimeout(timeout);
  if (audio) {
    audio.onplaying = audio.onpause = audio.onwaiting = audio.onerror = audio.onended = null;
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
    audio = null;
  }
}
window.noliRadioShutdown = () => { release(); owner = null; };
window.noliRadioControl = ({ id, revision: nextRevision, control }) => {
  if (owner === id && (nextRevision < revision || (nextRevision === revision && control.action !== 'volume'))) return;
  if (control.action !== 'start' && owner !== id) return;
  revision = nextRevision;
  lastStatus = null;
  if (control.action === 'start') {
    release();
    owner = id;
    const element = new Audio();
    audio = element;
    element.preload = 'none';
    element.volume = control.volume;
    const current = () => audio === element && owner === id;
    const fail = () => { if (current()) { release(); report('error'); } };
    const waiting = () => {
      if (!current()) return;
      report('connecting');
      clearTimeout(timeout);
      timeout = setTimeout(fail, 15000);
    };
    element.onplaying = () => { if (current()) { clearTimeout(timeout); report('live'); } };
    element.onpause = () => { if (current() && element.paused && !element.ended) { clearTimeout(timeout); report('paused'); } };
    element.onwaiting = waiting;
    element.onerror = element.onended = fail;
    // Keep the media element attached for WebKit's native media controls.
    document.body.replaceChildren(element);
    waiting();
    element.src = control.url;
    void element.play().catch(fail);
  } else if (control.action === 'stop') {
    release();
    report('paused');
  } else if (control.action === 'volume') {
    if (audio) audio.volume = control.volume;
  } else if (control.action === 'resume') {
    if (!audio) { report('error'); return; }
    const element = audio;
    report('connecting');
    clearTimeout(timeout);
    timeout = setTimeout(() => { if (audio === element) { release(); report('error'); } }, 15000);
    void element.play().catch(() => { if (audio === element) { release(); report('error'); } });
  }
};
void invoke('radio_playback_ready');
