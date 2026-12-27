// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **M2 keystones - the trickle sender** (`docs_archive/files/mirroring.md` §3.2):
//! one kind-447 event per tick, in the order top, manifest, data; a
//! persisted cursor resumes instead of restarting; the sender waits while
//! the group outbox has a frame pending or the hourly budget lacks
//! headroom; the daily byte cap stops it and a new day resumes it; a
//! `PieceWanted` range republishes exactly those pieces.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use molt_net::dial::Dialer;
use molt_net::file_plane::{manifest_of_reader, open_piece, Manifest, PIECE_PAYLOAD_LEN};
use molt_net::ritual_net::GroupChannel;
use molt_net::supervisor::{MemStateStore, StateStore};
use molt_net::trickle::{
    enqueue_publish, spawn_trickle, whole_series_ranges, TrickleConfig, PIECE_WIRE_BYTES,
};
use nostr_relay_builder::MockRelay;

fn dialer() -> Dialer {
    Dialer::resolve("none", "local", 0).expect("direct dialer")
}

const SEED: [u8; 32] = [7u8; 32];
const KEY: [u8; 32] = [42u8; 32];

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap_or(0)).collect()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
}

/// A three-piece file on disk: `(path, manifest)`.
fn three_pieces(tmp: &tempfile::TempDir) -> (std::path::PathBuf, Manifest) {
    let bytes = pattern(2 * PIECE_PAYLOAD_LEN + 1234);
    let path = tmp.path().join("three.bin");
    std::fs::write(&path, &bytes).expect("write");
    let (m, _) = manifest_of_reader(bytes.as_slice()).expect("manifest");
    assert_eq!(m.count, 3);
    (path, m)
}

fn job(path: &std::path::Path, m: &Manifest, ranges: Vec<(u32, u32)>) -> molt_core::PublishJob {
    molt_core::PublishJob {
        series: "aa01".to_string(),
        key: KEY.to_vec(),
        path: path.display().to_string(),
        count: m.count,
        size: m.size,
        root: m.root(),
        ranges,
        next: 0,
        started_at: unix_now(),
        stored: false,
        wiki_base: false,
        vault: None,
        ext: None,
        expires_at: None,
    }
}

fn config(interval: Duration, clock: Arc<AtomicU64>) -> TrickleConfig {
    TrickleConfig {
        interval,
        daily_bytes: u64::MAX,
        clock: Arc::new(move || clock.load(Ordering::SeqCst)),
    }
}

/// Collect `(index, arrival instant)` of every piece under `KEY` that a
/// fresh subscription sees within `budget`, in arrival order.
async fn arrivals(url: &str, budget: Duration) -> Vec<(u32, tokio::time::Instant)> {
    let chan = GroupChannel::new(dialer(), vec![url.to_string()], SEED);
    let mut sub = chan
        .subscribe_files_from(unix_now() - 60, 3)
        .await
        .expect("subscribes");
    let deadline = tokio::time::Instant::now() + budget;
    let mut out = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        if let molt_net::ritual_net::GroupRecv::Frame { content, .. } = sub.recv(left).await {
            if let Ok((index, _, _)) = open_piece(&KEY, &content) {
                out.push((index, tokio::time::Instant::now()));
            }
        }
    }
    out
}

/// The whole series drains ONE event per interval, top record first, then
/// the manifest chunk, then the data in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_series_drains_one_piece_per_tick_top_and_manifest_first() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let store = MemStateStore::new();
    let layout = Manifest::layout_for(m.count).expect("layout");
    store
        .update(|s| enqueue_publish(s, job(&path, &m, whole_series_ranges(layout))))
        .await;
    let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
    let (_busy_tx, busy) = tokio::sync::watch::channel(false);
    let interval = Duration::from_millis(300);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(chan, store.clone(), busy, config(interval, clock));
    handle.wake();
    let seen = arrivals(&url, Duration::from_secs(6)).await;
    let indices: Vec<u32> = seen.iter().map(|(i, _)| *i).collect();
    assert_eq!(indices, vec![layout.top, m.count, 0, 1, 2], "top, manifest, data");
    for pair in seen.windows(2) {
        let gap = pair[1].1.duration_since(pair[0].1);
        assert!(gap >= Duration::from_millis(200), "one event per tick, gap {gap:?}");
    }
    assert!(store.load().await.file_jobs.publish.is_empty(), "a drained job leaves the queue");
    handle.shutdown().await;
}

/// A persisted cursor at position 2 publishes only the rest - the data
/// pieces - never the top record and manifest again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_resumes_at_the_persisted_cursor() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let store = MemStateStore::new();
    let layout = Manifest::layout_for(m.count).expect("layout");
    let mut resumed = job(&path, &m, whole_series_ranges(layout));
    resumed.next = 2;
    store.update(|s| enqueue_publish(s, resumed)).await;
    let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
    let (_busy_tx, busy) = tokio::sync::watch::channel(false);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(20), clock));
    handle.wake();
    let seen = arrivals(&url, Duration::from_secs(3)).await;
    let indices: Vec<u32> = seen.iter().map(|(i, _)| *i).collect();
    assert_eq!(indices, vec![0, 1, 2]);
    handle.shutdown().await;
}

/// While the outbox has a frame pending, or the hour's resend budget has
/// less than two rounds of headroom, nothing is published; both gates
/// lifted, the series flows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sender_waits_for_the_outbox_and_the_budget_headroom() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let store = MemStateStore::new();
    let layout = Manifest::layout_for(m.count).expect("layout");
    store
        .update(|s| enqueue_publish(s, job(&path, &m, whole_series_ranges(layout))))
        .await;
    let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
    let (busy_tx, busy) = tokio::sync::watch::channel(true);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(20), clock));
    handle.wake();
    assert!(arrivals(&url, Duration::from_millis(600)).await.is_empty(), "outbox busy: silent");

    // the outbox went idle, but the budget is one round from spent
    let now = unix_now();
    store
        .update(|s| {
            s.group = Some(molt_core::GroupCursor {
                resend_rounds: 11,
                resend_window_start: now,
                ..Default::default()
            });
            true
        })
        .await;
    busy_tx.send_replace(false);
    handle.wake();
    assert!(arrivals(&url, Duration::from_millis(600)).await.is_empty(), "no headroom: silent");

    store
        .update(|s| {
            s.group = Some(molt_core::GroupCursor {
                resend_rounds: 10,
                resend_window_start: now,
                ..Default::default()
            });
            true
        })
        .await;
    handle.wake();
    let seen = arrivals(&url, Duration::from_secs(3)).await;
    assert_eq!(seen.len(), 5, "both gates lifted: the whole series");
    handle.shutdown().await;
}

/// The daily cap stops the sender after the first piece; the next UTC day
/// (the clock seam) resumes it, and the counter restarts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daily_cap_stops_the_sender_and_a_new_day_resumes_it() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let store = MemStateStore::new();
    let layout = Manifest::layout_for(m.count).expect("layout");
    store
        .update(|s| enqueue_publish(s, job(&path, &m, whole_series_ranges(layout))))
        .await;
    let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
    let (_busy_tx, busy) = tokio::sync::watch::channel(false);
    let start = unix_now();
    let clock = Arc::new(AtomicU64::new(start));
    let mut cfg = config(Duration::from_millis(20), clock.clone());
    cfg.daily_bytes = PIECE_WIRE_BYTES + 1;
    let handle = spawn_trickle(chan, store.clone(), busy, cfg);
    handle.wake();
    let seen = arrivals(&url, Duration::from_secs(1)).await;
    assert_eq!(seen.len(), 1, "one piece fits the day, the second does not");
    let jobs = store.load().await.file_jobs;
    assert_eq!(jobs.sent_bytes, PIECE_WIRE_BYTES);
    assert_eq!(jobs.publish[0].next, 1);

    clock.store(start + 86_400, Ordering::SeqCst);
    handle.wake();
    // a fresh subscription replays the day's stored events: the first
    // piece again, plus exactly one more
    let seen = arrivals(&url, Duration::from_secs(1)).await;
    let mut indices: Vec<u32> = seen.iter().map(|(i, _)| *i).collect();
    indices.sort_unstable();
    assert_eq!(indices, vec![m.count, layout.top], "a new day grants one more");
    assert_eq!(store.load().await.file_jobs.sent_bytes, PIECE_WIRE_BYTES, "the counter restarted");
    handle.shutdown().await;
}

/// A `PieceWanted` for the range (1, 1) republishes exactly data index 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wanted_range_republishes_exactly_those_pieces() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let store = MemStateStore::new();
    store.update(|s| enqueue_publish(s, job(&path, &m, vec![(1, 1)]))).await;
    let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
    let (_busy_tx, busy) = tokio::sync::watch::channel(false);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(20), clock));
    handle.wake();
    let seen = arrivals(&url, Duration::from_secs(2)).await;
    let indices: Vec<u32> = seen.iter().map(|(i, _)| *i).collect();
    assert_eq!(indices, vec![1]);
    handle.shutdown().await;
}

/// The queue dedups by series: a whole-series job absorbs a later range
/// (the running job covers it), a range job merges with a range job, and
/// a whole-series job replaces a range job.
#[test]
fn the_publish_queue_dedups_by_series() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let layout = Manifest::layout_for(m.count).expect("layout");
    let mut s = molt_core::TransportState::default();
    assert!(enqueue_publish(&mut s, job(&path, &m, vec![(1, 1)])));
    assert!(enqueue_publish(&mut s, job(&path, &m, vec![(2, 2)])));
    assert_eq!(s.file_jobs.publish.len(), 1);
    assert_eq!(s.file_jobs.publish[0].ranges, vec![(1, 1), (2, 2)]);
    assert!(!enqueue_publish(&mut s, job(&path, &m, vec![(2, 2)])), "already queued");
    assert!(enqueue_publish(&mut s, job(&path, &m, whole_series_ranges(layout))));
    assert_eq!(s.file_jobs.publish.len(), 1);
    assert_eq!(s.file_jobs.publish[0].ranges, whole_series_ranges(layout));
    assert!(!enqueue_publish(&mut s, job(&path, &m, vec![(0, 0)])), "the whole job covers it");
    assert_eq!(whole_series_ranges(layout), vec![(layout.top, layout.top), (3, 3), (0, 2)]);
}

/// A store that holds one vault payload as `sid`.
#[derive(Clone)]
struct VaultStore {
    inner: MemStateStore,
    bytes: Arc<Vec<u8>>,
}

impl StateStore for VaultStore {
    async fn vault_piece(&self, file: &str, index: u32) -> Option<Vec<u8>> {
        if file != "sid" {
            return None;
        }
        let at = usize::try_from(index).ok()?.checked_mul(PIECE_PAYLOAD_LEN)?;
        let end = (at + PIECE_PAYLOAD_LEN).min(self.bytes.len());
        (at < self.bytes.len()).then(|| self.bytes[at..end].to_vec())
    }
    async fn load(&self) -> molt_core::TransportState {
        self.inner.load().await
    }
    async fn save(&self, state: molt_core::TransportState) {
        self.inner.save(state).await;
    }
}

/// **A vault payload job publishes its held pieces, and never a damaged
/// copy** (plan S3a): the pieces come out of the store's sealed payload,
/// and a copy whose bytes miss the committed hash drops the job unpublished.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vault_job_publishes_the_held_payload_and_never_a_damaged_one() {
    use sha2::Digest as _;
    let bytes = pattern(2 * PIECE_PAYLOAD_LEN + 40);
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let (m, _) = manifest_of_reader(bytes.as_slice()).expect("manifest");
    let layout = Manifest::layout_for(m.count).expect("layout");
    let vault_job = |hash: &str| molt_core::PublishJob {
        path: "sid".to_string(),
        root: String::new(),
        vault: Some(hash.to_string()),
        ext: None,
        ..job(std::path::Path::new(""), &m, whole_series_ranges(layout))
    };
    let damaged: Vec<u8> = bytes.iter().map(|b| b ^ 1).collect();
    for (held, expect) in [(bytes.clone(), vec![layout.top, m.count, 0, 1, 2]), (damaged, vec![])] {
        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let store = VaultStore { inner: MemStateStore::new(), bytes: Arc::new(held) };
        store.update(|s| enqueue_publish(s, vault_job(&hash))).await;
        let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
        let (_busy_tx, busy) = tokio::sync::watch::channel(false);
        let clock = Arc::new(AtomicU64::new(unix_now()));
        let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(20), clock));
        handle.wake();
        let seen = arrivals(&url, Duration::from_secs(2)).await;
        let indices: Vec<u32> = seen.iter().map(|(i, _)| *i).collect();
        assert_eq!(indices, expect);
        assert!(store.load().await.file_jobs.publish.is_empty(), "the job is done either way");
        handle.shutdown().await;
    }
}

/// A store that holds one folded vault base.
#[derive(Clone)]
struct VaultBaseStore {
    inner: MemStateStore,
    bytes: Arc<Vec<u8>>,
}

impl StateStore for VaultBaseStore {
    async fn vault_base_piece(&self, index: u32) -> Option<Vec<u8>> {
        let at = usize::try_from(index).ok()?.checked_mul(PIECE_PAYLOAD_LEN)?;
        let end = (at + PIECE_PAYLOAD_LEN).min(self.bytes.len());
        (at < self.bytes.len()).then(|| self.bytes[at..end].to_vec())
    }
    async fn vault_piece(&self, _file: &str, _index: u32) -> Option<Vec<u8>> {
        None
    }
    async fn load(&self) -> molt_core::TransportState {
        self.inner.load().await
    }
    async fn save(&self, state: molt_core::TransportState) {
        self.inner.save(state).await;
    }
}

/// **A vault base job (no file name) publishes the held base**, and a copy
/// that misses the commitment drops the job unpublished (vault S5).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vault_base_job_publishes_the_held_base_and_never_a_damaged_one() {
    use sha2::Digest as _;
    let bytes = pattern(PIECE_PAYLOAD_LEN + 7);
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let (m, _) = manifest_of_reader(bytes.as_slice()).expect("manifest");
    let layout = Manifest::layout_for(m.count).expect("layout");
    let base_job = molt_core::PublishJob {
        path: String::new(),
        root: String::new(),
        vault: Some(hash.clone()),
        ext: None,
        ..job(std::path::Path::new(""), &m, whole_series_ranges(layout))
    };
    let damaged: Vec<u8> = bytes.iter().map(|b| b ^ 1).collect();
    for (held, expect) in [(bytes.clone(), vec![layout.top, m.count, 0, 1]), (damaged, vec![])] {
        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let store = VaultBaseStore { inner: MemStateStore::new(), bytes: Arc::new(held) };
        store.update(|s| enqueue_publish(s, base_job.clone())).await;
        let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
        let (_busy_tx, busy) = tokio::sync::watch::channel(false);
        let clock = Arc::new(AtomicU64::new(unix_now()));
        let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(20), clock));
        handle.wake();
        let seen = arrivals(&url, Duration::from_secs(2)).await;
        let indices: Vec<u32> = seen.iter().map(|(i, _)| *i).collect();
        assert_eq!(indices, expect);
        assert!(store.load().await.file_jobs.publish.is_empty(), "the job is done either way");
        handle.shutdown().await;
    }
}

/// A store that holds one file of a record from outside.
#[derive(Clone)]
struct ExtStore {
    inner: MemStateStore,
    of: molt_core::ExtSource,
    bytes: Arc<Vec<u8>>,
}

impl StateStore for ExtStore {
    async fn ext_piece(&self, of: &molt_core::ExtSource, size: u64, index: u32) -> Option<Vec<u8>> {
        let at = usize::try_from(index).ok()?.checked_mul(PIECE_PAYLOAD_LEN)?;
        let end = (at + PIECE_PAYLOAD_LEN).min(self.bytes.len());
        let here = *of == self.of && u64::try_from(self.bytes.len()).ok() == Some(size) && at < self.bytes.len();
        here.then(|| self.bytes[at..end].to_vec())
    }
    async fn load(&self) -> molt_core::TransportState {
        self.inner.load().await
    }
    async fn save(&self, state: molt_core::TransportState) {
        self.inner.save(state).await;
    }
}

/// A file of a record goes out as its series; one that is damaged or went with
/// its record does not, and its job goes too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_from_outside_goes_out_and_not_once_it_is_gone() {
    use sha2::Digest as _;
    let bytes = pattern(PIECE_PAYLOAD_LEN + 7);
    let sha256 = hex::encode(sha2::Sha256::digest(&bytes));
    let of = molt_core::ExtSource { book: molt_core::ext_store::Book::Diplomacy, file: "f".to_string(), sha256, owner: String::new(), part: false };
    let (m, _) = manifest_of_reader(bytes.as_slice()).expect("manifest");
    let layout = Manifest::layout_for(m.count).expect("layout");
    let file_job = molt_core::PublishJob {
        path: String::new(),
        root: String::new(),
        ext: Some(of.clone()),
        ..job(std::path::Path::new(""), &m, whole_series_ranges(layout))
    };
    let damaged: Vec<u8> = bytes.iter().map(|b| b ^ 1).collect();
    for (held, expect) in [(bytes.clone(), vec![layout.top, m.count, 0, 1]), (damaged, vec![]), (Vec::new(), vec![])] {
        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let store = ExtStore { inner: MemStateStore::new(), of: of.clone(), bytes: Arc::new(held) };
        store.update(|s| enqueue_publish(s, file_job.clone())).await;
        let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
        let (_busy_tx, busy) = tokio::sync::watch::channel(false);
        let clock = Arc::new(AtomicU64::new(unix_now()));
        let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(20), clock));
        handle.wake();
        let indices: Vec<u32> = arrivals(&url, Duration::from_secs(2)).await.iter().map(|(i, _)| *i).collect();
        assert_eq!(indices, expect);
        assert!(store.load().await.file_jobs.publish.is_empty());
        handle.shutdown().await;
    }
}

/// Every raw kind-447 event the relay holds within `budget`.
async fn raw_pieces(url: &str, budget: Duration) -> Vec<nostr::Event> {
    let rt = molt_net::relay_runtime::RelayRuntime::new(dialer(), vec![url.to_string()]);
    let mut sub = rt
        .subscribe(nostr::Filter::new().kind(nostr::Kind::Custom(molt_net::kinds::KIND_FILE_CHUNK)))
        .await
        .expect("subscribes");
    let deadline = tokio::time::Instant::now() + budget;
    let mut out = Vec::new();
    while let Some(left) = deadline.checked_duration_since(tokio::time::Instant::now()) {
        if let Some(e) = sub.recv(left.min(Duration::from_millis(200))).await {
            out.push(e);
        }
    }
    out
}

fn expiration_of(e: &nostr::Event) -> Option<u64> {
    e.tags
        .iter()
        .map(|t| t.as_slice())
        .find(|t| t.first().map(String::as_str) == Some("expiration"))
        .and_then(|t| t.get(1)?.parse().ok())
}

/// **A temporary share's pieces carry its deadline to the relays**
/// (`docs_archive/chat/chat_threads_lifecycle.md` §8.1), and a job whose share already
/// expired is dropped instead of published - a relay would refuse it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_temporary_share_tells_the_relays_its_deadline() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let layout = Manifest::layout_for(m.count).expect("layout");
    let store = MemStateStore::new();
    let deadline = unix_now() + 3_600;
    let mut temporary = job(&path, &m, whole_series_ranges(layout));
    temporary.expires_at = Some(deadline);
    store.update(|s| enqueue_publish(s, temporary)).await;
    let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
    let (_busy_tx, busy) = tokio::sync::watch::channel(false);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(100), clock));
    handle.wake();
    let seen = raw_pieces(&url, Duration::from_secs(3)).await;
    assert_eq!(seen.len(), 5, "top, manifest and three data pieces");
    assert!(seen.iter().all(|e| expiration_of(e) == Some(deadline)), "every piece names the deadline");

    let mut expired = job(&path, &m, whole_series_ranges(layout));
    expired.series = "bb02".to_string();
    expired.expires_at = Some(unix_now() - 10);
    store.update(|s| enqueue_publish(s, expired)).await;
    handle.wake();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(store.load().await.file_jobs.publish.is_empty(), "the expired job left the queue");
    assert_eq!(raw_pieces(&url, Duration::from_secs(1)).await.len(), 5, "nothing more was published");
    handle.shutdown().await;
}

fn vault_base_range(bytes: &[u8], ranges: Vec<(u32, u32)>) -> molt_core::PublishJob {
    use sha2::Digest as _;
    let (m, _) = manifest_of_reader(bytes).expect("manifest");
    molt_core::PublishJob {
        path: String::new(),
        root: String::new(),
        vault: Some(hex::encode(sha2::Sha256::digest(bytes))),
        ext: None,
        ..job(std::path::Path::new(""), &m, ranges)
    }
}

async fn arrivals_owned(url: String, budget: Duration) -> Vec<(u32, tokio::time::Instant)> {
    arrivals(&url, budget).await
}

/// F2: **a wanted base range gets its share while first-offer rounds keep
/// the outbox busy without a pause** (the field: 101 minutes of nothing).
/// Every second tick is its turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wanted_base_range_gets_its_share_while_the_outbox_never_idles() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let bytes = pattern(2 * PIECE_PAYLOAD_LEN + 9);
    let store = VaultBaseStore { inner: MemStateStore::new(), bytes: Arc::new(bytes.clone()) };
    store.update(|s| enqueue_publish(s, vault_base_range(&bytes, vec![(0, 2)]))).await;
    let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
    let (_busy_tx, busy) = tokio::sync::watch::channel(true);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(20), clock));
    handle.wake();
    let seen = arrivals(&url, Duration::from_secs(3)).await;
    let indices: Vec<u32> = seen.iter().map(|(i, _)| *i).collect();
    assert_eq!(indices, vec![0, 1, 2], "the range went out past the busy outbox");
    assert!(store.load().await.file_jobs.publish.is_empty());
    handle.shutdown().await;
}

/// F2: **a waiting seat's base goes faster while the outbox is idle** -
/// at a fifth of the interval; a mirrored file keeps the interval.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wanted_base_range_goes_at_the_faster_pace_and_a_file_does_not() {
    let interval = Duration::from_millis(500);
    let spread = |seen: &[(u32, tokio::time::Instant)]| seen.last().expect("last").1 - seen.first().expect("first").1;
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let bytes = pattern(3 * PIECE_PAYLOAD_LEN);
    let store = VaultBaseStore { inner: MemStateStore::new(), bytes: Arc::new(bytes.clone()) };
    store.update(|s| enqueue_publish(s, vault_base_range(&bytes, vec![(0, 2)]))).await;
    let watching = tokio::spawn(arrivals_owned(url.clone(), Duration::from_secs(4)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_busy_tx, busy) = tokio::sync::watch::channel(false);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(GroupChannel::new(dialer(), vec![url], SEED), store, busy, config(interval, clock));
    handle.wake();
    let seen = watching.await.expect("watch");
    assert_eq!(seen.len(), 3);
    assert!(spread(&seen) < interval, "the base went at the file pace: {:?}", spread(&seen));
    handle.shutdown().await;

    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let store = MemStateStore::new();
    store.update(|s| enqueue_publish(s, job(&path, &m, vec![(0, 2)]))).await;
    let watching = tokio::spawn(arrivals_owned(url.clone(), Duration::from_secs(4)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_busy_tx, busy) = tokio::sync::watch::channel(false);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(GroupChannel::new(dialer(), vec![url], SEED), store, busy, config(interval, clock));
    handle.wake();
    let seen = watching.await.expect("watch");
    assert_eq!(seen.len(), 3);
    assert!(spread(&seen) >= interval, "a file left its pace: {:?}", spread(&seen));
    handle.shutdown().await;
}

/// However often and in whatever ranges pieces are asked for, a job holds
/// each of the series once: what waits keeps its place, the rest follows.
#[test]
fn a_job_never_holds_more_pieces_than_its_series() {
    use molt_net::trickle::{index_at, job_total};
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let of = |s: &molt_core::TransportState| {
        let j = &s.file_jobs.publish[0];
        (j.next..).map_while(|p| index_at(&j.ranges, p)).collect::<Vec<u32>>()
    };
    let mut s = molt_core::TransportState::default();
    assert!(enqueue_publish(&mut s, job(&path, &m, vec![(0, 4); 64])));
    assert_eq!(of(&s), [0, 1, 2, 3, 4]);
    s.file_jobs.publish[0].next = 2;
    assert!(!enqueue_publish(&mut s, job(&path, &m, vec![(2, 4), (3, 3)])), "all of it waits");
    for ranges in [vec![(1, 4)], vec![(0, 3), (0, 4)], vec![(4, 4), (0, 0), (0, 1)]] {
        enqueue_publish(&mut s, job(&path, &m, ranges));
        assert!(job_total(&s.file_jobs.publish[0].ranges) <= 5);
    }
    assert_eq!(of(&s), [2, 3, 4, 1, 0]);
}

/// A job an earlier build left on the disk with pieces named twice goes out
/// once from where it stood.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stored_job_is_merged_when_the_sender_starts() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (path, m) = three_pieces(&tmp);
    let store = MemStateStore::new();
    let mut old = job(&path, &m, vec![(0, 2), (1, 2), (0, 1), (0, 2)]);
    old.next = 1;
    store
        .update(|s| {
            s.file_jobs.publish.push(old);
            true
        })
        .await;
    let chan = GroupChannel::new(dialer(), vec![url.clone()], SEED);
    let (_busy_tx, busy) = tokio::sync::watch::channel(false);
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let handle = spawn_trickle(chan, store.clone(), busy, config(Duration::from_millis(20), clock));
    handle.wake();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(store.load().await.file_jobs.publish.is_empty());
    assert_eq!(store.load().await.file_jobs.sent_bytes, 3 * PIECE_WIRE_BYTES);
    handle.shutdown().await;
}
