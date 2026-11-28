//! Run: cargo run -p noli-app --example radio_samples -- <HTTPS URL> ...
//! Prints statistics, never stream URLs; uses no webview or speakers.
use noli_app_lib::radio::{Cancellation, stream_url};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let urls: Vec<_> = std::env::args().skip(1).collect();
    if urls.is_empty() {
        return Err("Supply one or more HTTPS MP3, AAC, Ogg or FLAC stream URLs.".into());
    }
    for (index, url) in urls.into_iter().enumerate() {
        let cancel = Arc::new(Cancellation::default());
        let timeout_cancel = cancel.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            timeout_cancel.cancel();
        });
        let count = Arc::new(AtomicUsize::new(0));
        let nonzero = Arc::new(AtomicBool::new(false));
        let signal_seen = nonzero.clone();
        let seen = count.clone();
        let stop = cancel.clone();
        let result = stream_url(&url, cancel, move |samples, rate| {
            let peak = samples
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
            if peak > 0.00001 {
                signal_seen.store(true, Ordering::Relaxed);
            }
            let block = seen.fetch_add(1, Ordering::Relaxed) + 1;
            println!(
                "stream {} block {block}: {} mono samples, {rate} Hz, peak {peak:.5}",
                index + 1,
                samples.len()
            );
            if block == 8 {
                stop.cancel();
            }
            true
        })
        .await;
        timer.abort();
        result?;
        if count.load(Ordering::Relaxed) == 0 {
            return Err("Stream produced no PCM within 20 seconds.".into());
        }
        if !nonzero.load(Ordering::Relaxed) {
            return Err("Stream produced only silent PCM.".into());
        }
        // Exercise external cancellation while the decoder is network-bound or paced.
        let cancel = Arc::new(Cancellation::default());
        let stop = cancel.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.cancel();
        });
        let start = Instant::now();
        let result = stream_url(&url, cancel.clone(), |_, _| true).await;
        timer.await?;
        if !cancel.is_cancelled() || start.elapsed() > Duration::from_secs(2) {
            return Err("Radio cancellation failed to finish promptly.".into());
        }
        result?;
        println!(
            "stream {} cancellation completed in {:?}",
            index + 1,
            start.elapsed()
        );
    }
    Ok(())
}
