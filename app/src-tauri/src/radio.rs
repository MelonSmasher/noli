//! Native radio analysis only: decoded PCM is never sent to an audio device.
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Seek, SeekFrom},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex};
use symphonia::core::{
    codecs::{
        audio::{AudioDecoder, AudioDecoderOptions},
        registry::CodecRegistry,
    },
    common::Limit,
    errors::Error,
    formats::{FormatOptions, TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
};
use tauri::Manager;

const READ_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_JOBS: usize = 4;
const BLOCK_BYTES: usize = 16 * 1024;
// Cap data consumed while probing or assembling one packet. Ogg continuation
// pages otherwise permit arbitrarily large partial packets in the demuxer.
const MAX_PACKET_INPUT: usize = 2 * 1024 * 1024;
const MAX_HTTP_CHUNK: usize = 256 * 1024;

#[derive(Debug, Default)]
pub struct Cancellation {
    stopped: AtomicBool,
    lock: Mutex<()>,
    wake: Condvar,
    notify: tokio::sync::Notify,
}
impl Cancellation {
    pub fn cancel(&self) {
        let _guard = self.lock.lock();
        self.stopped.store(true, Ordering::Release);
        self.wake.notify_all();
        self.notify.notify_waiters();
    }
    pub fn is_cancelled(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    fn wait_until(&self, deadline: Instant) -> bool {
        let mut guard = self.lock.lock();
        while !self.is_cancelled() {
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            self.wake.wait_for(&mut guard, deadline - now);
        }
        false
    }
    async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

// Version 1: 40-byte LE header (magic, kind, rate, count, age ms,
// native wait ms, sequence), followed by f32 LE PCM or UTF-8 error text.
const HEADER_BYTES: usize = 40;
const MAGIC: u32 = 0x314c4f4e;
#[derive(Debug)]
enum Frame {
    Samples {
        samples: Vec<f32>,
        rate: u32,
        captured: Instant,
        sequence: u64,
    },
    Ended,
    Error(String),
    Stopped,
}
impl Frame {
    fn encode(self, waited: Duration) -> Vec<u8> {
        let (kind, rate, count, age, sequence, samples, error) = match self {
            Self::Samples {
                samples,
                rate,
                captured,
                sequence,
            } => (
                1_u32,
                rate,
                samples.len(),
                captured.elapsed().as_secs_f64() * 1000.0,
                sequence,
                samples,
                None,
            ),
            Self::Ended => (2, 0, 0, 0.0, 0, Vec::new(), None),
            Self::Error(message) => (3, 0, 0, 0.0, 0, Vec::new(), Some(message)),
            Self::Stopped => (4, 0, 0, 0.0, 0, Vec::new(), None),
        };
        let payload_len = error.as_ref().map_or(count * 4, String::len);
        let mut bytes = Vec::with_capacity(HEADER_BYTES + payload_len);
        bytes.extend_from_slice(&MAGIC.to_le_bytes());
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(count as u32).to_le_bytes());
        bytes.extend_from_slice(&age.to_le_bytes());
        bytes.extend_from_slice(&(waited.as_secs_f64() * 1000.0).to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        if let Some(message) = error {
            bytes.extend_from_slice(message.as_bytes());
        }
        bytes
    }
}

#[derive(Debug, Default)]
struct Job {
    cancel: Arc<Cancellation>,
    latest: Mutex<Option<Frame>>,
    changed: tokio::sync::Notify,
    reading: AtomicBool,
}
impl Job {
    fn publish(&self, frame: Frame) -> bool {
        let mut latest = self.latest.lock();
        if self.cancel.is_cancelled() || matches!(*latest, Some(Frame::Ended | Frame::Error(_))) {
            return false;
        }
        *latest = Some(frame);
        self.changed.notify_one();
        true
    }
    async fn read(&self) -> Result<Vec<u8>, String> {
        if self.reading.swap(true, Ordering::AcqRel) {
            return Err("Radio sample read is already active.".into());
        }
        struct Guard<'a>(&'a AtomicBool);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = Guard(&self.reading);
        let started = Instant::now();
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.cancel.is_cancelled() {
                return Ok(Frame::Stopped.encode(started.elapsed()));
            }
            let frame = self.latest.lock().take();
            if let Some(frame) = frame {
                return Ok(frame.encode(started.elapsed()));
            }
            tokio::select! { _ = changed => {}, _ = self.cancel.cancelled() => {} }
        }
    }
}

type Key = (String, String);
#[derive(Debug, Default)]
struct Jobs {
    active: HashMap<Key, Arc<Job>>,
    // Stops can arrive before start. Bound tombstones; callers also stop after
    // a cancelled start resolves, so eviction cannot leave a persistent job.
    stopped: VecDeque<Key>,
    closed: bool,
}
#[derive(Debug, Default)]
pub struct RadioState(Mutex<Jobs>);
impl RadioState {
    fn start(&self, key: Key) -> Result<Option<Arc<Job>>, String> {
        let mut jobs = self.0.lock();
        if jobs.closed {
            return Err("Radio sampling is shutting down.".into());
        }
        if let Some(index) = jobs.stopped.iter().position(|item| item == &key) {
            jobs.stopped.remove(index);
            return Ok(None);
        }
        if jobs.active.contains_key(&key) {
            return Err("Radio sampling ID is already active.".into());
        }
        if jobs.active.len() >= MAX_JOBS {
            return Err("Too many radio sampling jobs.".into());
        }
        let job = Arc::new(Job::default());
        jobs.active.insert(key, job.clone());
        Ok(Some(job))
    }
    fn stop(&self, key: Key) {
        let mut jobs = self.0.lock();
        if let Some(job) = jobs.active.remove(&key) {
            job.cancel.cancel();
        } else if !jobs.stopped.contains(&key) {
            if jobs.stopped.len() == 128 {
                jobs.stopped.pop_front();
            }
            jobs.stopped.push_back(key);
        }
    }
    fn get(&self, key: &Key) -> Result<Arc<Job>, String> {
        self.0
            .lock()
            .active
            .get(key)
            .cloned()
            .ok_or_else(|| "Radio sampling job is unavailable.".into())
    }
    pub fn stop_window(&self, window: &str) {
        let mut jobs = self.0.lock();
        jobs.active.retain(|(label, _), job| {
            if label == window {
                job.cancel.cancel();
                false
            } else {
                true
            }
        });
        jobs.stopped.retain(|(label, _)| label != window);
    }
    pub fn shutdown(&self) {
        let mut jobs = self.0.lock();
        jobs.closed = true;
        for job in jobs.active.values() {
            job.cancel.cancel();
        }
        jobs.stopped.clear();
    }
}

fn validate_url(url: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "Invalid radio stream URL.".to_string())?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("Radio streams require HTTPS without URL credentials.".into());
    }
    Ok(parsed)
}

#[tauri::command]
pub fn radio_samples_start(window: tauri::Window, id: String, url: String) -> Result<(), String> {
    validate_url(&url)?;
    if id.is_empty() || id.len() > 128 {
        return Err("Invalid radio sampling ID.".into());
    }
    let key = (window.label().to_owned(), id);
    let Some(job) = window.state::<RadioState>().start(key)? else {
        return Ok(());
    };
    tauri::async_runtime::spawn(async move {
        let producer = job.clone();
        let mut sequence = 0;
        let result = stream_url(&url, job.cancel.clone(), move |samples, rate| {
            sequence += 1;
            producer.publish(Frame::Samples {
                samples,
                rate,
                captured: Instant::now(),
                sequence,
            })
        })
        .await;
        if !job.cancel.is_cancelled() {
            job.publish(match result {
                Ok(()) => Frame::Ended,
                Err(message) => Frame::Error(message),
            });
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn radio_samples_read(
    window: tauri::Window,
    id: String,
) -> Result<tauri::ipc::Response, String> {
    let job = window
        .state::<RadioState>()
        .get(&(window.label().to_owned(), id))?;
    job.read().await.map(tauri::ipc::Response::new)
}

#[tauri::command]
pub fn radio_samples_stop(window: tauri::Window, id: String) {
    if id.len() <= 128 {
        window
            .state::<RadioState>()
            .stop((window.label().to_owned(), id));
    }
}

#[derive(Debug)]
struct StreamSource {
    receiver: tokio::sync::mpsc::Receiver<Result<Vec<u8>, String>>,
    current: Vec<u8>,
    offset: usize,
    cancel: Arc<Cancellation>,
}
impl Read for StreamSource {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.cancel.is_cancelled() {
            return Ok(0);
        }
        while self.offset == self.current.len() {
            match self.receiver.blocking_recv() {
                Some(Ok(bytes)) => {
                    self.current = bytes;
                    self.offset = 0;
                }
                Some(Err(message)) => return Err(io::Error::other(message)),
                None => return Ok(0),
            }
            if self.cancel.is_cancelled() {
                return Ok(0);
            }
        }
        let len = output.len().min(self.current.len() - self.offset);
        output[..len].copy_from_slice(&self.current[self.offset..self.offset + len]);
        self.offset += len;
        Ok(len)
    }
}
impl Seek for StreamSource {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Radio streams cannot seek",
        ))
    }
}
impl MediaSource for StreamSource {
    fn is_seekable(&self) -> bool {
        false
    }
    fn byte_len(&self) -> Option<u64> {
        None
    }
}

struct BoundedSource {
    source: Box<dyn MediaSource>,
    remaining: Arc<AtomicUsize>,
}
impl Read for BoundedSource {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let available = self.remaining.load(Ordering::Relaxed);
        if available == 0 {
            return Err(io::Error::other(
                "Radio packet input exceeds supported limits",
            ));
        }
        let len = available.min(output.len());
        let read = self.source.read(&mut output[..len])?;
        self.remaining.fetch_sub(read, Ordering::Relaxed);
        Ok(read)
    }
}
impl Seek for BoundedSource {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Radio streams cannot seek",
        ))
    }
}
impl MediaSource for BoundedSource {
    fn is_seekable(&self) -> bool {
        false
    }
    fn byte_len(&self) -> Option<u64> {
        None
    }
}

fn audio_decoder(
    format: &dyn symphonia::core::formats::FormatReader,
) -> Result<(u32, Box<dyn AudioDecoder>), String> {
    static CODECS: LazyLock<CodecRegistry> = LazyLock::new(|| {
        let mut codecs = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut codecs);
        codecs.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();
        codecs
    });
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| "Radio stream has no audio track.".to_string())?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or_else(|| "Radio stream has no audio track.".to_string())?;
    let decoder = CODECS
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|_| "Unsupported radio audio codec.".to_string())?;
    Ok((track.id, decoder))
}

async fn fetch(
    url: &str,
    sender: tokio::sync::mpsc::Sender<Result<Vec<u8>, String>>,
    cancel: Arc<Cancellation>,
) -> Result<(), String> {
    let url = validate_url(url)?;
    static CLIENT: LazyLock<Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
        reqwest::Client::builder()
            .connect_timeout(READ_TIMEOUT)
            // Listen.Moe requires an explicit User-Agent.
            .user_agent(concat!("Noli/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 || validate_url(attempt.url().as_str()).is_err() {
                    attempt.error("Unsafe radio redirect")
                } else {
                    attempt.follow()
                }
            }))
            .build()
    });
    let client = CLIENT
        .as_ref()
        .map_err(|_| "Could not create radio HTTP client.".to_string())?;
    let mut response = tokio::time::timeout(
        READ_TIMEOUT,
        client.get(url).header("Icy-MetaData", "0").send(),
    )
    .await
    .map_err(|_| "Radio connection timed out.".to_string())?
    .map_err(|_| "Could not connect to radio stream.".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "Radio server returned HTTP {}.",
            response.status().as_u16()
        ));
    }
    loop {
        let chunk = tokio::time::timeout(READ_TIMEOUT, response.chunk())
            .await
            .map_err(|_| "Radio stream read timed out.".to_string())?
            .map_err(|_| "Radio stream read failed.".to_string())?;
        let Some(chunk) = chunk else {
            return Ok(());
        };
        if chunk.len() > MAX_HTTP_CHUNK {
            return Err("Radio HTTP chunk exceeds supported limits.".into());
        }
        for block in chunk.chunks(BLOCK_BYTES) {
            if cancel.is_cancelled() {
                return Ok(());
            }
            if sender.send(Ok(block.to_vec())).await.is_err() {
                return Ok(());
            }
        }
    }
}

/// Runs the same paced decoder as the desktop commands, without a webview.
/// Returning false from `emit` stops analysis. Playback is never performed.
pub async fn stream_url<F>(url: &str, cancel: Arc<Cancellation>, emit: F) -> Result<(), String>
where
    F: FnMut(Vec<f32>, u32) -> bool + Send + 'static,
{
    validate_url(url)?;
    let (sender, receiver) = tokio::sync::mpsc::channel(2);
    let source = StreamSource {
        receiver,
        current: Vec::new(),
        offset: 0,
        cancel: cancel.clone(),
    };
    let decoder_cancel = cancel.clone();
    let mut decoder =
        tokio::task::spawn_blocking(move || decode_source(Box::new(source), &decoder_cancel, emit));
    let network_error = Mutex::new(None);
    let network = async {
        tokio::select! {
            _ = cancel.cancelled() => {},
            result = fetch(url, sender.clone(), cancel.clone()) => {
                if let Err(message) = result {
                    *network_error.lock() = Some(message.clone());
                    let _ = sender.send(Err(message)).await;
                }
            }
        }
        drop(sender);
    };
    tokio::pin!(network);
    let result = tokio::select! {
        result = &mut decoder => result,
        _ = &mut network => decoder.await,
    };
    // Dropping the network future closes the bounded pipe, including on decoder
    // errors or a disconnected channel. External cancellation is not changed.
    if cancel.is_cancelled() {
        return Ok(());
    }
    if let Some(message) = network_error.lock().take() {
        return Err(message);
    }
    result.map_err(|_| "Radio decoder stopped unexpectedly.".to_string())?
}

fn decode_source<F>(
    source: Box<dyn MediaSource>,
    cancel: &Cancellation,
    mut emit: F,
) -> Result<(), String>
where
    F: FnMut(Vec<f32>, u32) -> bool,
{
    if cancel.is_cancelled() {
        return Ok(());
    }
    let remaining = Arc::new(AtomicUsize::new(MAX_PACKET_INPUT));
    let source = BoundedSource {
        source,
        remaining: remaining.clone(),
    };
    let stream = MediaSourceStream::new(
        Box::new(source),
        MediaSourceStreamOptions {
            buffer_len: 64 * 1024,
        },
    );
    let metadata = MetadataOptions::default()
        .limit_tag_bytes(Limit::Maximum(64 * 1024))
        .limit_visual_bytes(Limit::Maximum(0));
    let mut format = symphonia::default::get_probe()
        .probe(&Hint::new(), stream, FormatOptions::default(), metadata)
        .map_err(|_| "Unsupported or unreadable radio format.".to_string())?;
    let (mut track_id, mut decoder) = audio_decoder(format.as_ref())?;
    let mut converted = Vec::<f32>::new();
    let mut mono = Vec::new();
    let mut sample_rate = 0;
    let mut deadline = Instant::now();
    loop {
        if cancel.is_cancelled() {
            return Ok(());
        }
        remaining.store(MAX_PACKET_INPUT, Ordering::Relaxed);
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => {
                if mono.len() >= 2048 && cancel.wait_until(deadline) {
                    emit(mono, sample_rate);
                }
                return Ok(());
            }
            Err(Error::ResetRequired) => {
                (track_id, decoder) = audio_decoder(format.as_ref())?;
                converted.clear();
                mono.clear();
                sample_rate = 0;
                deadline = Instant::now();
                continue;
            }
            Err(_) => return Err("Radio stream could not be decoded.".into()),
        };
        if packet.track_id != track_id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(audio) => audio,
            Err(Error::DecodeError(_)) => continue,
            Err(_) => return Err("Radio audio decoding failed.".into()),
        };
        let spec = audio.spec();
        let channels = spec.channels().count();
        if spec.rate() < 8_000
            || spec.rate() > 384_000
            || channels == 0
            || channels > 32
            || audio.capacity() > 262_144
        {
            return Err("Radio audio exceeds supported limits.".into());
        }
        if sample_rate != spec.rate() {
            mono.clear();
            sample_rate = spec.rate();
            deadline = Instant::now();
        }
        audio.copy_to_vec_interleaved(&mut converted);
        let block_frames = ((sample_rate / 4) as usize).max(2048);
        for frame in converted.chunks_exact(channels) {
            let value = frame.iter().copied().sum::<f32>() / channels as f32;
            mono.push(if value.is_finite() {
                value.clamp(-1.0, 1.0)
            } else {
                0.0
            });
            if mono.len() == block_frames {
                if !cancel.wait_until(deadline) {
                    return Ok(());
                }
                if !emit(
                    std::mem::replace(&mut mono, Vec::with_capacity(block_frames)),
                    sample_rate,
                ) {
                    return Ok(());
                }
                deadline = next_deadline(
                    deadline,
                    Instant::now(),
                    Duration::from_secs_f64(block_frames as f64 / sample_rate as f64),
                );
            }
        }
    }
}
// Preserve the phase through normal callback/decoder cost. Re-anchor after a
// stall leaves less than half a period, rather than delivering catch-up bursts.
fn next_deadline(previous: Instant, now: Instant, period: Duration) -> Instant {
    let next = previous + period;
    if next.saturating_duration_since(now) < period / 2 {
        now + period
    } else {
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stalled_consumer_gets_only_latest_and_terminal_failure() {
        let job = Job::default();
        for sequence in 1..=100 {
            assert!(job.publish(Frame::Samples {
                samples: vec![sequence as f32 / 100.0],
                rate: 48000,
                captured: Instant::now(),
                sequence
            }));
        }
        let bytes = job.read().await.unwrap();
        assert_eq!(u64::from_le_bytes(bytes[32..40].try_into().unwrap()), 100);
        assert_eq!(f32::from_le_bytes(bytes[40..44].try_into().unwrap()), 1.0);
        assert!(job.latest.lock().is_none());
        assert!(job.publish(Frame::Error("Decoder failed".into())));
        assert!(!job.publish(Frame::Samples {
            samples: vec![0.5],
            rate: 48000,
            captured: Instant::now(),
            sequence: 101
        }));
        let bytes = job.read().await.unwrap();
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 3);
        assert_eq!(&bytes[40..], b"Decoder failed");
    }
    #[tokio::test]
    async fn cancellation_wakes_read_and_rejects_competing_waiters() {
        let job = Arc::new(Job::default());
        let reader = job.clone();
        let task = tokio::spawn(async move { reader.read().await.unwrap() });
        tokio::task::yield_now().await;
        assert!(job.read().await.is_err());
        job.cancel.cancel();
        let bytes = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 4);
        assert!(!job.reading.load(Ordering::Acquire));
        tokio::time::timeout(Duration::from_secs(1), job.cancel.cancelled())
            .await
            .unwrap();
    }
    #[test]
    fn monotonic_phase_absorbs_cost_and_reanchors_without_bursts() {
        let origin = Instant::now();
        let period = Duration::from_millis(250);
        let mut deadline = origin;
        for index in 1..1000 {
            deadline = next_deadline(deadline, deadline + Duration::from_millis(10), period);
            assert_eq!(deadline, origin + period * index);
        }
        let delayed = deadline + period * 3;
        assert_eq!(next_deadline(deadline, delayed, period), delayed + period);
    }
    #[test]
    fn retained_jobs_are_bounded_and_reads_are_window_scoped() {
        let state = RadioState::default();
        for index in 0..MAX_JOBS {
            state.start(("owner".into(), index.to_string())).unwrap();
        }
        assert!(state.start(("other".into(), "excess".into())).is_err());
        assert!(state.get(&("other".into(), "0".into())).is_err());
        state.stop(("other".into(), "0".into()));
        assert!(
            !state
                .get(&("owner".into(), "0".into()))
                .unwrap()
                .cancel
                .is_cancelled()
        );
        state.stop(("owner".into(), "0".into()));
        assert!(state.start(("other".into(), "replacement".into())).is_ok());
    }
    #[test]
    fn unsupported_stream_and_unsafe_urls_fail_explicitly() {
        let result = decode_source(
            Box::new(std::io::Cursor::new(b"not an audio stream")),
            &Cancellation::default(),
            |_, _| panic!("unsupported stream emitted PCM"),
        );
        assert_eq!(
            result.unwrap_err(),
            "Unsupported or unreadable radio format."
        );
        for url in [
            "http://example.com/stream",
            "https://user:password@example.com/stream",
            "not a URL",
        ] {
            assert!(validate_url(url).is_err());
        }
    }
    #[test]
    fn cancellation_interrupts_pacing() {
        let cancel = Arc::new(Cancellation::default());
        let worker = cancel.clone();
        let thread =
            std::thread::spawn(move || worker.wait_until(Instant::now() + Duration::from_secs(30)));
        cancel.cancel();
        assert!(!thread.join().unwrap());
    }
    #[test]
    fn stops_are_window_scoped_and_handle_start_races() {
        let state = RadioState::default();
        let first = ("first".into(), "stream".into());
        let second = ("second".into(), "stream".into());
        state.stop(first.clone());
        let live = state.start(second.clone()).unwrap().unwrap();
        assert!(state.start(first.clone()).unwrap().is_none());
        let first_live = state.start(first).unwrap().unwrap();
        state.stop_window("first");
        assert!(first_live.cancel.is_cancelled());
        assert!(!live.cancel.is_cancelled());
        state.shutdown();
        assert!(live.cancel.is_cancelled());
        assert!(state.start(("third".into(), "stream".into())).is_err());
    }
    #[test]
    fn decoder_stops_after_callback_cancellation() {
        let cancel = Cancellation::default();
        let mut blocks = 0;
        let fixture = include_bytes!("../tests/fixtures/tone.mp3").as_slice();
        decode_source(Box::new(std::io::Cursor::new(fixture)), &cancel, |_, _| {
            blocks += 1;
            cancel.cancel();
            true
        })
        .unwrap();
        assert_eq!(blocks, 1);
    }
    #[test]
    fn chained_ogg_rebuilds_decoder_for_changed_sample_rate() {
        let mut fixture = include_bytes!("../tests/fixtures/tone.ogg").to_vec();
        fixture.extend_from_slice(include_bytes!("../tests/fixtures/tone-48000.ogg"));
        let cancel = Cancellation::default();
        let mut rates = Vec::new();
        decode_source(
            Box::new(std::io::Cursor::new(fixture)),
            &cancel,
            |samples, rate| {
                assert!(samples.len() >= 2048);
                assert!(samples.iter().any(|value| value.abs() > 0.01));
                if rates.last() != Some(&rate) {
                    rates.push(rate);
                }
                true
            },
        )
        .unwrap();
        assert_eq!(rates, vec![44_100, 48_000]);
    }
    #[test]
    fn input_budget_rejects_packet_growth_until_reset() {
        let remaining = Arc::new(AtomicUsize::new(8));
        let mut source = BoundedSource {
            source: Box::new(std::io::Cursor::new(vec![7; 32])),
            remaining: remaining.clone(),
        };
        let mut bytes = [0; 16];
        assert_eq!(source.read(&mut bytes).unwrap(), 8);
        assert!(source.read(&mut bytes).is_err());
        remaining.store(8, Ordering::Relaxed);
        assert_eq!(source.read(&mut bytes).unwrap(), 8);
        assert_eq!(&bytes[..8], &[7; 8]);
    }
    #[test]
    fn mpeg2_aac_frames_decode_the_same_pcm_as_mpeg4() {
        let original = include_bytes!("../tests/fixtures/tone.aac").as_slice();
        let mut mpeg2 = original.to_vec();
        let mut offset = 0;
        while offset < mpeg2.len() {
            assert_eq!(&mpeg2[offset..offset + 2], &[0xff, 0xf1]);
            let length = (usize::from(mpeg2[offset + 3] & 3) << 11)
                | (usize::from(mpeg2[offset + 4]) << 3)
                | usize::from(mpeg2[offset + 5] >> 5);
            assert!(length >= 7 && offset + length <= mpeg2.len());
            mpeg2[offset + 1] |= 8;
            offset += length;
        }
        let decode = |bytes: Vec<u8>| {
            let mut pcm = Vec::new();
            decode_source(
                Box::new(std::io::Cursor::new(bytes)),
                &Cancellation::default(),
                |samples, rate| {
                    assert_eq!(rate, 44_100);
                    pcm.extend(samples);
                    false
                },
            )
            .unwrap();
            assert!(pcm.iter().any(|sample: &f32| sample.abs() > 0.01));
            pcm
        };
        assert_eq!(decode(original.to_vec()), decode(mpeg2));
    }

    #[test]
    fn opus_decodes_and_survives_chained_codec_changes() {
        // Generated 440 Hz, 48 kHz stereo sine, 0.6 s, libopus at 64 kbit/s.
        let opus = include_bytes!("../tests/fixtures/tone.opus").as_slice();
        let vorbis = include_bytes!("../tests/fixtures/tone.ogg").as_slice();
        let mut fixture = opus.to_vec();
        fixture.extend_from_slice(vorbis);
        fixture.extend_from_slice(opus);
        let mut rates = Vec::new();
        decode_source(
            Box::new(std::io::Cursor::new(fixture)),
            &Cancellation::default(),
            |samples, rate| {
                assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
                assert!(samples.iter().any(|s| s.abs() > 0.01));
                if rates.last() != Some(&rate) {
                    rates.push(rate);
                }
                true
            },
        )
        .unwrap();
        assert_eq!(rates, vec![48_000, 44_100, 48_000]);
    }

    #[test]
    fn decodes_real_radio_formats_to_nonzero_mono_pcm() {
        for fixture in [
            include_bytes!("../tests/fixtures/tone.mp3").as_slice(),
            include_bytes!("../tests/fixtures/tone.aac").as_slice(),
            include_bytes!("../tests/fixtures/tone.ogg").as_slice(),
            include_bytes!("../tests/fixtures/tone.flac").as_slice(),
        ] {
            let cancel = Cancellation::default();
            let mut seen = false;
            decode_source(
                Box::new(std::io::Cursor::new(fixture)),
                &cancel,
                |samples, rate| {
                    assert_eq!(rate, 44_100);
                    assert!(
                        samples
                            .iter()
                            .all(|value| value.is_finite() && value.abs() <= 1.0)
                    );
                    assert!(samples.iter().any(|value| value.abs() > 0.01));
                    seen = true;
                    false
                },
            )
            .unwrap();
            assert!(seen);
        }
    }
}
