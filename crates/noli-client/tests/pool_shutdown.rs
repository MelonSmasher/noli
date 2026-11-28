//! Terminal consumer admission and pending delivery on the real Pool.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use futures_util::FutureExt;
use noli_client::{
    BundledServers, ClientInfo, ConnectOptions, MeshClient, Pool, PoolConfig, Registry, THIS_DEVICE,
};
use noli_ui_api::StreamRequest;

fn start_pool(root: &Path) -> Arc<Pool> {
    Pool::start(
        Registry::load(root.join("machines.json")).unwrap(),
        PoolConfig {
            // These tests need the real consumer lifecycle, not a running server.
            bundles: Arc::new(BundledServers::new(root.join("missing-bundles"))),
            options: ConnectOptions::new(ClientInfo { name: "pool-shutdown-test".into(), version: "0".into(), device: "test".into(), kind: None }),
            local_server_dir: root.join("server"),
            local_data_dir: root.join("data"),
            mesh: MeshClient::new(root.join("mesh.sock")),
        },
        Arc::new(|_| {}),
    )
}

async fn shutdown(pool: &Pool) {
    tokio::time::timeout(Duration::from_secs(5), pool.shutdown())
        .await
        .expect("pool shutdown did not finish");
}

fn assert_no_consumer(pool: &Pool, label: &str) {
    // Poll once so the pre-fix indefinitely pending reader fails without a delay.
    assert_eq!(pool.next_batch(label, 0).now_or_never(), Some(None));
    assert!(pool.delivery(label).is_none(), "shutdown recreated an outbox");
}

#[derive(Default)]
struct WakeSignal(AtomicBool);

impl Wake for WakeSignal {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn shutdown_before_attach_cannot_create_a_delivery_slot() {
    let directory = tempfile::tempdir().unwrap();
    let pool = start_pool(directory.path());
    shutdown(&pool).await;

    // Synchronous native commands also call attach outside the Tokio runtime.
    let late = Arc::clone(&pool);
    std::thread::spawn(move || late.attach("late-window"))
        .join()
        .expect("attach panicked");
    assert_no_consumer(&pool, "late-window");
}

#[tokio::test]
async fn shutdown_wakes_a_pending_next_batch_and_removes_its_slot() {
    let directory = tempfile::tempdir().unwrap();
    let pool = start_pool(directory.path());
    pool.attach("main");
    assert!(pool.delivery("main").is_some());

    let signal = Arc::new(WakeSignal::default());
    let waker = Waker::from(Arc::clone(&signal));
    let mut context = Context::from_waker(&waker);
    let mut next = std::pin::pin!(pool.next_batch("main", 0));
    assert!(next.as_mut().poll(&mut context).is_pending());
    assert!(!signal.0.load(Ordering::SeqCst));

    shutdown(&pool).await;

    assert!(signal.0.load(Ordering::SeqCst), "pending reader was not woken");
    assert!(matches!(next.as_mut().poll(&mut context), Poll::Ready(None)));
    assert_no_consumer(&pool, "main");
}

#[tokio::test]
async fn repeated_shutdown_and_post_stop_attach_remain_terminal() {
    let directory = tempfile::tempdir().unwrap();
    let pool = start_pool(directory.path());
    pool.attach("main");
    pool.open("main", THIS_DEVICE, StreamRequest::Shell { after: None })
        .unwrap();
    shutdown(&pool).await;

    for _ in 0..3 {
        for label in ["main", "new-window"] {
            pool.attach(label);
            assert_no_consumer(&pool, label);
            let error = pool
                .open(label, THIS_DEVICE, StreamRequest::Shell { after: None })
                .unwrap_err();
            assert_eq!(error.code, "client.stopped");
        }
        shutdown(&pool).await;
        assert_no_consumer(&pool, "main");
        assert_no_consumer(&pool, "new-window");
    }
}

#[tokio::test]
async fn ordinary_reattach_closes_the_old_reader_but_keeps_the_new_slot() {
    let directory = tempfile::tempdir().unwrap();
    let pool = start_pool(directory.path());
    pool.attach("main");
    let mut old = std::pin::pin!(pool.next_batch("main", 0));
    assert!(futures_util::poll!(old.as_mut()).is_pending());

    pool.attach("main");
    assert!(matches!(futures_util::poll!(old.as_mut()), Poll::Ready(None)));
    assert!(pool.delivery("main").is_some());
    let mut replacement = std::pin::pin!(pool.next_batch("main", 0));
    assert!(futures_util::poll!(replacement.as_mut()).is_pending());

    shutdown(&pool).await;
    assert!(matches!(
        futures_util::poll!(replacement.as_mut()),
        Poll::Ready(None)
    ));
    assert_no_consumer(&pool, "main");
}
