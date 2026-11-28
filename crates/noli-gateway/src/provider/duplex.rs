//! Bounded client-to-upstream steering. One active attempt owns reads and the
//! adapter's existing socket owner owns every write. Frames are never replayed.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use tokio::sync::{Mutex, mpsc};

/// Listener end of a single request's client-frame channel.
#[derive(Clone)]
pub struct ClientFrameSink(mpsc::Sender<Bytes>);

/// Attempt end. Clones share one queue, not a broadcast/replay buffer.
#[derive(Clone)]
pub struct ClientFrames {
    receiver: Arc<Mutex<mpsc::Receiver<Bytes>>>,
    consumed: Arc<AtomicBool>,
}

impl std::fmt::Debug for ClientFrameSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientFrameSink").finish_non_exhaustive()
    }
}
impl std::fmt::Debug for ClientFrames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientFrames")
            .field("consumed", &self.consumed())
            .finish_non_exhaustive()
    }
}

impl ClientFrames {
    /// One queued frame bounds memory and applies explicit listener backpressure.
    pub fn channel() -> (ClientFrameSink, Self) {
        let (sender, receiver) = mpsc::channel(1);
        (
            ClientFrameSink(sender),
            Self {
                receiver: Arc::new(Mutex::new(receiver)),
                consumed: Arc::new(AtomicBool::new(false)),
            },
        )
    }

    /// Cancellation-safe read by the single active upstream socket owner.
    pub async fn recv(&self) -> Option<Bytes> {
        let frame = self.receiver.lock().await.recv().await;
        if frame.is_some() {
            // Once handed to the transport, failure is ambiguous. Never replay
            // the request on another account even if no response byte arrived.
            self.consumed.store(true, Ordering::Release);
        }
        frame
    }

    /// Whether steering has crossed the transport handoff boundary.
    pub fn consumed(&self) -> bool {
        self.consumed.load(Ordering::Acquire)
    }
}

impl ClientFrameSink {
    /// Queue without blocking reads from the response side of the same socket.
    /// A full queue is rejected rather than buffering an unbounded conversation.
    pub fn try_send(&self, frame: Bytes) -> Result<(), mpsc::error::TrySendError<Bytes>> {
        self.0.try_send(frame)
    }

    /// Waits for room, preserving order. Fails only once the attempt ended.
    pub async fn send(&self, frame: Bytes) -> Result<(), mpsc::error::SendError<Bytes>> {
        self.0.send(frame).await
    }
}
