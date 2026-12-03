#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use noli_gateway::{ledger::store::GatewayStore, store::StoreError};
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}, mpsc};
use parking_lot::{Condvar, Mutex};
use std::time::Duration;

fn db(error: rusqlite::Error) -> StoreError { StoreError::Database(error.to_string()) }
fn setup() -> (tempfile::TempDir, Arc<GatewayStore>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    store.write_blocking(|db| { db.execute_batch("CREATE TABLE probe(value INTEGER NOT NULL); INSERT INTO probe VALUES(1)").map_err(db_error) }).unwrap();
    (dir, store)
}
fn db_error(error: rusqlite::Error) -> StoreError { db(error) }
fn value(store: &GatewayStore) -> i64 {
    store.read_blocking(|db| db.query_row("SELECT value FROM probe", [], |row| row.get(0)).map_err(db_error)).unwrap()
}

#[test]
fn policy_cache_tracks_typed_arbitrary_and_rolled_back_writes() {
    let (_dir, store) = setup();
    let initial = store.policy().unwrap();
    let committed = store.set_policy(initial.revision, initial.policy).unwrap();
    assert_eq!(store.policy().unwrap(), committed);
    store.write_blocking(|db| { db.execute("UPDATE policies SET revision=revision+1", []).map_err(db_error)?; Ok(()) }).unwrap();
    assert_eq!(store.policy_revision(), committed.revision + 1);
    let before = store.policy().unwrap();
    let revision = store.revision();
    store.write_blocking(|db| {
        let tx = db.transaction().map_err(db_error)?;
        tx.execute("UPDATE policies SET revision=revision+50", []).map_err(db_error)?;
        tx.rollback().map_err(db_error)
    }).unwrap();
    assert_eq!(store.policy().unwrap(), before);
    assert_eq!(store.revision(), revision);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readers_see_commits_not_uncommitted_writer_work_and_do_not_queue() {
    let (_dir, store) = setup();
    let (started, entered) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let writer = store.clone();
    let task = tokio::spawn(async move { writer.write(move |db| {
        let tx = db.transaction().map_err(db_error)?;
        tx.execute("UPDATE probe SET value=2", []).map_err(db_error)?;
        started.send(()).unwrap();
        proceed.recv_timeout(Duration::from_secs(10)).unwrap();
        tx.commit().map_err(db_error)
    }).await });
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(store.queue_depth(), 1);
    let read = tokio::time::timeout(Duration::from_secs(2), store.read(|db| db.query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0)).map_err(db_error))).await.unwrap().unwrap();
    assert_eq!(read, 1);
    release.send(()).unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(value(&store), 2);
    assert_eq!(store.queue_depth(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_queued_write_never_executes() {
    let (_dir, store) = setup();
    let (started, entered) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let writer = store.clone();
    let blocked = tokio::spawn(async move { writer.write(move |_| {
        started.send(()).unwrap();
        proceed.recv_timeout(Duration::from_secs(10)).unwrap();
        Ok(())
    }).await });
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    let mut cancelled = Box::pin(store.write(|db| { db.execute("UPDATE probe SET value=9", []).map_err(db_error)?; Ok(()) }));
    assert!(futures::poll!(cancelled.as_mut()).is_pending());
    assert_eq!(store.queue_depth(), 2);
    drop(cancelled);
    release.send(()).unwrap();
    blocked.await.unwrap().unwrap();
    store.write(|_| Ok(())).await.unwrap();
    assert_eq!(value(&store), 1);
    assert_eq!(store.queue_depth(), 0);
}

#[test]
fn usage_revision_tracks_only_committed_usage_changes() {
    let (_dir, store) = setup();
    let before = store.usage_revision();
    let receiver = store.subscribe_usage_revision();
    store.write_blocking(|db| { db.execute("UPDATE probe SET value=2", []).map_err(db_error)?; Ok(()) }).unwrap();
    assert_eq!(store.usage_revision(), before);
    store.write_blocking(|db| {
        let tx = db.transaction().map_err(db_error)?;
        tx.execute("INSERT INTO usage_hourly(hour_ms,dimensions,totals) VALUES(0,'x','{}')", []).map_err(db_error)?;
        tx.rollback().map_err(db_error)
    }).unwrap();
    assert_eq!(store.usage_revision(), before);
    assert!(!receiver.has_changed().unwrap());
    store.write_blocking(|db| { db.execute("INSERT INTO usage_hourly(hour_ms,dimensions,totals) VALUES(0,'x','{}')", []).map_err(db_error)?; Ok(()) }).unwrap();
    assert_eq!(store.usage_revision(), before + 1);
    assert!(receiver.has_changed().unwrap());
}

#[test]
fn account_revision_tracks_only_committed_account_view_changes() {
    use noli_gateway::{accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope}, auth::SecretRef, ids::{AccountId, MachineId}, provider::{Channel, ProviderFamily}};
    let (_dir, store) = setup();
    let id = AccountId::new("account");
    let record = AccountRecord {
        id: id.clone(), secret: SecretRef::for_account(&id), family: ProviderFamily::OpenAi,
        channel: Channel::ApiKey { workspace_id: None }, label: "Test".into(), plan: None, state: AccountState::Ready,
        origin: MachineId::new("test"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0,
    };
    let receiver = store.subscribe_account_revision();
    let before = store.account_revision();
    store.write_blocking(|db| { db.execute("UPDATE probe SET value=2", []).map_err(db_error)?; Ok(()) }).unwrap();
    store.write_blocking(|db| { db.execute("INSERT INTO usage_hourly(hour_ms,dimensions,totals) VALUES(0,'x','{}')", []).map_err(db_error)?; Ok(()) }).unwrap();
    assert_eq!(store.account_revision(), before, "unrelated and usage writes do not wake account views");
    assert!(!receiver.has_changed().unwrap());
    store.upsert(record.clone()).unwrap();
    assert_eq!(store.account_revision(), before + 1);
    store.upsert(record).unwrap();
    assert_eq!(store.account_revision(), before + 1, "an identical upsert writes nothing");
    store.write_blocking(|db| {
        let tx = db.transaction().map_err(db_error)?;
        tx.execute("INSERT INTO quota_window_absence(account_id,window,observed_ms) VALUES('account','5h',1)", []).map_err(db_error)?;
        tx.rollback().map_err(db_error)
    }).unwrap();
    assert_eq!(store.account_revision(), before + 1, "rolled back writes do not count");
    store.write_blocking(|db| { db.execute("INSERT INTO quota_window_absence(account_id,window,observed_ms) VALUES('account','5h',1)", []).map_err(db_error)?; Ok(()) }).unwrap();
    assert_eq!(store.account_revision(), before + 2);
    assert!(receiver.has_changed().unwrap());
    let policy = store.policy().unwrap();
    store.set_policy(policy.revision, policy.policy).unwrap();
    assert_eq!(store.account_revision(), before + 3, "per-account policy rules are account view inputs");
}

#[test]
fn reader_pool_is_bounded_and_recovers_errors_transactions_and_panics() {
    let (_dir, store) = setup();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (entered, starts) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let gate = gate.clone(); let running = running.clone(); let peak = peak.clone(); let entered = entered.clone(); let store = &store;
            scope.spawn(move || store.read_blocking(|_| {
                let count = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(count, Ordering::SeqCst);
                entered.send(()).unwrap();
                let (lock, changed) = &*gate;
                let mut released = lock.lock();
                while !*released { changed.wait(&mut released); }
                running.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            }).unwrap());
        }
        for _ in 0..4 { starts.recv_timeout(Duration::from_secs(10)).unwrap(); }
        assert!(starts.try_recv().is_err());
        let (lock, changed) = &*gate;
        *lock.lock() = true;
        changed.notify_all();
    });
    assert_eq!(peak.load(Ordering::SeqCst), 4);
    assert!(store.read_blocking(|db| db.execute("UPDATE probe SET value=9", []).map_err(db_error)).is_err());
    assert!(store.read_blocking::<()>(|db| { db.execute_batch("BEGIN; SELECT * FROM probe").map_err(db_error)?; Err(StoreError::Closed) }).is_err());
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.read_blocking::<()>(|_| panic!("reader panic")))).is_err());
    assert_eq!(value(&store), 1);
}
