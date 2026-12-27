// SPDX-License-Identifier: GPL-3.0-or-later

//! The trickle sender (`docs_archive/files/mirroring.md` §3.2): ONE queue of
//! publish jobs per runtime, persisted in `TransportState` so a restart
//! resumes at the cursor, drained one kind-447 event per interval - and
//! only while the group outbox is idle, the hour's resend budget keeps two
//! rounds of headroom (chat and governance first) and the day's byte cap
//! is not spent. A job names a series and the piece ranges to publish:
//! the whole series on the first `FileWanted`, exactly the missed pieces
//! on a `PieceWanted`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use molt_core::{PublishJob, TransportState};
use tokio::sync::{watch, Notify};

use crate::file_plane::{
    expected_slice_len, frame_piece, manifest_of_reader, outer_key, publish_content_paced,
    publish_piece_paced, read_full, transient_publish_error, Manifest, SeriesLayout,
    PIECE_PAYLOAD_LEN,
};
use crate::ritual_net::GroupChannel;
use crate::supervisor::StateStore;
use crate::NetError;

/// What one published piece costs on the wire: the sealed block (nonce +
/// AEAD tag) base64'd - what the daily cap counts. Pinned; the unit test
/// derives it from the block geometry.
pub const PIECE_WIRE_BYTES: u64 = 58_720;

/// Resend rounds the hour must still hold before a piece may go out.
const BUDGET_HEADROOM: u32 = 2;

/// Queued range entries per series before a further want is refused (it
/// repeats later); a whole-series job needs three.
const MAX_JOB_RANGES: usize = 256;

/// The sender's pace and budget. `clock` is the BUDGET clock (the day the
/// byte counter belongs to) - a test seam; the wire stamp is always now.
pub struct TrickleConfig {
    /// Time between two pieces.
    pub interval: Duration,
    /// Piece bytes per UTC day.
    pub daily_bytes: u64,
    /// Unix seconds for the daily counter.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl TrickleConfig {
    /// Production: `interval_secs` (at least 1) and `daily_bytes`.
    #[must_use]
    pub fn new(interval_secs: u64, daily_bytes: u64) -> TrickleConfig {
        TrickleConfig {
            interval: Duration::from_secs(interval_secs.max(1)),
            daily_bytes,
            clock: Arc::new(crate::ritual_net::now_secs),
        }
    }
}

/// Per series being published: pieces out of the queued ones and the gate
/// holding the next (`docs_archive/files/download_progress.md` §4.3).
pub type TrickleStatus = Arc<std::sync::Mutex<HashMap<String, molt_core::ServeView>>>;

/// A running trickle sender.
pub struct TrickleHandle {
    status: TrickleStatus,
    wake: Arc<Notify>,
    stop: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
    paused: Arc<std::sync::atomic::AtomicBool>,
}

impl TrickleHandle {
    /// Publish nothing while paused (a muted seat); resuming wakes the loop.
    pub fn set_paused(&self, paused: bool) {
        let was = self.paused.swap(paused, std::sync::atomic::Ordering::SeqCst);
        if was && !paused {
            self.wake();
        }
    }

    /// Something was enqueued (or a gate lifted): look now, not at the
    /// next interval.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// What each queued share series stands at.
    #[must_use]
    pub fn status(&self) -> HashMap<String, molt_core::ServeView> {
        self.status.lock().map(|m| m.clone()).unwrap_or_default()
    }

    /// The wake signal, for a task that enqueues off the actor.
    #[must_use]
    pub fn waker(&self) -> Arc<Notify> {
        self.wake.clone()
    }

    /// Stop after the piece in flight - drained, never aborted.
    pub async fn shutdown(mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for TrickleHandle {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// The publish order of a whole series: the top record, the manifest
/// chunks, the data - as inclusive ranges.
#[must_use]
pub fn whole_series_ranges(layout: SeriesLayout) -> Vec<(u32, u32)> {
    let mut out = vec![(layout.top, layout.top)];
    if layout.chunks > 0 {
        out.push((layout.count, layout.top - 1));
    }
    if layout.count > 0 {
        out.push((0, layout.count - 1));
    }
    out
}

/// Pieces a job's ranges cover.
#[must_use]
pub fn job_total(ranges: &[(u32, u32)]) -> u64 {
    ranges
        .iter()
        .map(|(lo, hi)| u64::from(hi.saturating_sub(*lo)) + 1)
        .sum()
}

/// The piece index at `position` of the concatenated ranges.
#[must_use]
pub fn index_at(ranges: &[(u32, u32)], position: u32) -> Option<u32> {
    let mut left = u64::from(position);
    for (lo, hi) in ranges {
        let len = u64::from(hi.saturating_sub(*lo)) + 1;
        if left < len {
            return u32::try_from(u64::from(*lo) + left).ok();
        }
        left -= len;
    }
    None
}

fn is_whole(job: &PublishJob) -> bool {
    Manifest::layout_for(job.count).is_some_and(|l| whole_series_ranges(l) == job.ranges)
}

/// `ranges` up to `top`, sorted, each piece once.
#[must_use]
pub fn merged_ranges(ranges: &[(u32, u32)], top: u32) -> Vec<(u32, u32)> {
    let mut sorted: Vec<(u32, u32)> = ranges.iter().copied().filter(|(lo, hi)| lo <= hi && *hi <= top).collect();
    sorted.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (lo, hi) in sorted {
        match out.last_mut() {
            Some((_, last)) if lo <= last.saturating_add(1) => *last = hi.max(*last),
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// Appends to `out` what of `ranges` it does not have, in the order given.
fn add_new(out: &mut Vec<(u32, u32)>, ranges: &[(u32, u32)]) {
    for &(mut lo, hi) in ranges {
        let mut have: Vec<(u32, u32)> = out.iter().copied().filter(|(a, b)| *a <= hi && *b >= lo).collect();
        have.sort_unstable();
        for (a, b) in have {
            if lo < a {
                out.push((lo, a - 1));
            }
            lo = lo.max(b.saturating_add(1));
        }
        if lo <= hi {
            out.push((lo, hi));
        }
    }
}

/// What `job` still has to send, each piece once, in its order.
fn waiting(job: &PublishJob) -> Vec<(u32, u32)> {
    let mut sent = job.next;
    let mut rest = Vec::new();
    for (lo, hi) in job.ranges.iter().copied().filter(|(lo, hi)| lo <= hi) {
        let from = lo.saturating_add(sent);
        sent = sent.saturating_sub((hi - lo).saturating_add(1));
        if from <= hi {
            rest.push((from, hi));
        }
    }
    let mut out = Vec::new();
    add_new(&mut out, &rest);
    out
}

/// Jobs of an earlier build may name pieces more than once.
fn merge_stored(state: &mut TransportState) -> bool {
    let mut changed = false;
    for job in &mut state.file_jobs.publish {
        let mut once = Vec::new();
        add_new(&mut once, &job.ranges);
        if job_total(&once) != job_total(&job.ranges) {
            (job.ranges, job.next, changed) = (waiting(job), 0, true);
        }
    }
    changed
}

/// Queue `job`: one entry per series - a whole-series job replaces or
/// absorbs a range job, range jobs merge: what waits stays ahead, and no
/// piece waits twice. `false` = nothing new was queued.
pub fn enqueue_publish(state: &mut TransportState, mut job: PublishJob) -> bool {
    let Some(existing) = state
        .file_jobs
        .publish
        .iter_mut()
        .find(|j| j.series == job.series)
    else {
        if !is_whole(&job) {
            job.ranges = waiting(&job);
            job.next = 0;
        }
        state.file_jobs.publish.push(job);
        return true;
    };
    if is_whole(existing) {
        return false;
    }
    if let (Some(old), Some(new)) = (existing.ext.as_mut(), job.ext.as_ref()) {
        // whole by now
        old.part &= new.part;
    }
    if is_whole(&job) {
        *existing = job;
        return true;
    }
    let old = waiting(existing);
    let mut all = old.clone();
    add_new(&mut all, &job.ranges);
    if all.len() == old.len() || all.len() > MAX_JOB_RANGES {
        return false;
    }
    (existing.ranges, existing.next) = (all, 0);
    true
}

/// A seat waits for this job to do anything at all: a wanted range of the
/// folded wiki base or of a vault payload or base.
fn priority(job: &PublishJob) -> bool {
    !is_whole(job) && (job.wiki_base || job.vault.is_some())
}

/// While a first-offer round holds the outbox, a waiting priority job still
/// publishes on every this-many-th tick.
pub const PRIORITY_SHARE_EVERY: u32 = 2;

/// A priority job with the outbox idle goes at this fraction of the
/// interval (the budget and the daily cap still apply per piece).
pub const PRIORITY_PACE_DIV: u32 = 5;

fn kind_of(job: &PublishJob) -> &'static str {
    if job.wiki_base {
        "wiki"
    } else {
        "vault"
    }
}

/// Start the sender. `busy` is the group outbox's first-offer flag.
pub fn spawn_trickle<S: StateStore>(
    chan: GroupChannel,
    store: S,
    busy: watch::Receiver<bool>,
    cfg: TrickleConfig,
) -> TrickleHandle {
    let wake = Arc::new(Notify::new());
    let status = TrickleStatus::default();
    let (stop, stop_rx) = watch::channel(false);
    let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let task = tokio::spawn(trickle_loop(chan, store, busy, cfg, wake.clone(), stop_rx, status.clone(), paused.clone()));
    TrickleHandle { status, wake, stop, task: Some(task), paused }
}

/// Why the loop did not publish this tick.
enum Hold {
    /// Nothing queued: wait for a wake only.
    Idle,
    /// A gate is closed: try again next interval.
    Gated,
    /// A refusal: back off.
    Failed,
}

#[allow(clippy::too_many_arguments)]
async fn trickle_loop<S: StateStore>(
    chan: GroupChannel,
    store: S,
    busy: watch::Receiver<bool>,
    cfg: TrickleConfig,
    wake: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
    status: TrickleStatus,
    paused: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut manifests: HashMap<String, Manifest> = HashMap::new();
    let mut idle = false;
    let mut backoff = 0u32;
    let mut order = Order::default();
    let mut turn = Turn::default();
    store.update(merge_stored).await;
    loop {
        let mut delay = cfg.interval.saturating_mul(1u32 << backoff.min(6));
        if turn.fast && backoff == 0 {
            delay = cfg.interval / PRIORITY_PACE_DIV;
        }
        tokio::select! {
            _ = stop.changed() => return,
            () = wake.notified() => {}
            () = tokio::time::sleep(delay), if !idle => {}
        }
        if *stop.borrow() {
            return;
        }
        if paused.load(std::sync::atomic::Ordering::SeqCst) {
            idle = true;
            continue;
        }
        match tick(&chan, &store, &busy, &cfg, &mut manifests, &mut order, &status, &mut turn).await {
            Ok(()) => {
                idle = false;
                backoff = 0;
            }
            Err(Hold::Idle) => {
                idle = true;
                turn.fast = false;
            }
            Err(Hold::Gated) => idle = false,
            Err(Hold::Failed) => {
                idle = false;
                backoff = backoff.saturating_add(1);
            }
        }
    }
}

/// The loop's memory between ticks: the share counter, the pace, and the
/// last state logged per priority series.
#[derive(Default)]
struct Turn {
    gated: u32,
    fast: bool,
    logged: HashMap<String, String>,
}

/// How many turns out of so many go to the classes behind the first one with
/// work: one, and of those again one to the classes behind the next.
const LATER_EVERY: u32 = 4;

/// Who goes first: what a seat waits for to do anything at all; vault payloads
/// and the pieces somebody asked for; whole files of records from outside; the
/// other whole series.
fn class_of(job: &PublishJob) -> usize {
    if priority(job) {
        0
    } else if job.vault.is_some() || !is_whole(job) {
        1
    } else if job.ext.is_some() {
        2
    } else {
        3
    }
}

/// Whose job it is: of files from outside, their key or partner.
fn owner_of(job: &PublishJob) -> &str {
    job.ext.as_ref().map(|e| e.owner.as_str()).filter(|o| !o.is_empty()).unwrap_or(&job.series)
}

/// Whose turn it is.
#[derive(Default)]
struct Order {
    turn: u32,
    /// The turn each owner and each series had last, or came in, by class: one
    /// with work in two of them loses no place in the one behind.
    owners: HashMap<(usize, String), u64>,
    series: HashMap<(usize, String), u64>,
    picks: u64,
}

impl Order {
    /// The unfinished job this tick serves; in a class each owner in turn, and
    /// each job of an owner. `first`: only the first class can go out now.
    fn pick(&mut self, jobs: &[PublishJob], first: bool) -> Option<PublishJob> {
        let mut classes: [Vec<&PublishJob>; 4] = Default::default();
        for j in jobs.iter().filter(|j| u64::from(j.next) < job_total(&j.ranges)) {
            classes[class_of(j)].push(j);
        }
        let mut open = classes.iter().enumerate().filter(|(_, c)| !c.is_empty()).peekable();
        let mut turn = self.turn;
        let (class, group) = loop {
            let c = open.next()?;
            if open.peek().is_none() || turn % LATER_EVERY != LATER_EVERY - 1 || (first && c.0 == 0) {
                break c;
            }
            turn /= LATER_EVERY;
        };
        if !(first && class == 0) {
            self.turn = self.turn.wrapping_add(1);
        }
        self.owners.retain(|(_, o), _| jobs.iter().any(|j| owner_of(j) == o));
        self.series.retain(|(_, s), _| jobs.iter().any(|j| j.series == *s));
        // a new one comes before the one just served, and after all others that wait
        let new = (2 * self.picks).saturating_sub(1);
        for j in group {
            self.owners.entry((class, owner_of(j).to_string())).or_insert(new);
            self.series.entry((class, j.series.clone())).or_insert(new);
        }
        let of = |map: &HashMap<(usize, String), u64>, name: &str| map.get(&(class, name.to_string())).copied();
        let last = |j: &PublishJob| (of(&self.owners, owner_of(j)), of(&self.series, &j.series));
        let job = (*group.iter().min_by_key(|j| last(j))?).clone();
        self.picks += 1;
        self.owners.insert((class, owner_of(&job).to_string()), 2 * self.picks);
        self.series.insert((class, job.series.clone()), 2 * self.picks);
        Some(job)
    }
}

/// One tick: publish the next piece of the job the round-robin names, or
/// say why not.
#[allow(clippy::too_many_arguments)]
async fn tick<S: StateStore>(
    chan: &GroupChannel,
    store: &S,
    busy: &watch::Receiver<bool>,
    cfg: &TrickleConfig,
    manifests: &mut HashMap<String, Manifest>,
    order: &mut Order,
    status: &TrickleStatus,
    turn: &mut Turn,
) -> Result<(), Hold> {
    let state = store.load().await;
    note_status(status, &state.file_jobs.publish);
    let Some(job) = order.pick(&state.file_jobs.publish, *busy.borrow()) else {
        return Err(Hold::Idle);
    };
    let first = priority(&job);
    // a first-offer round has the outbox, but a waiting seat gets its turn
    let share = first && turn.gated + 1 >= PRIORITY_SHARE_EVERY;
    let out = tick_job(chan, store, busy, cfg, manifests, &state, job.clone(), share).await;
    if first {
        note_turn(turn, &job, &out, &state, busy, cfg);
    } else {
        // another's turn slows down nobody who waits
        turn.fast &= out.is_ok() && state.file_jobs.publish.iter().any(priority);
    }
    if let Ok(mut map) = status.lock() {
        if let Some(v) = map.get_mut(&job.series) {
            match &out {
                Ok(()) => {
                    v.published = v.published.saturating_add(1).min(v.of);
                    v.gate.clear();
                }
                Err(Hold::Gated) => v.gate = gate_of(&job, &state, busy, cfg).to_string(),
                Err(_) => v.gate.clear(),
            }
            v.at = crate::ritual_net::now_secs();
        }
    }
    out
}

/// A priority job's tick: the share counter, the pace, and one INFO line
/// per state change (`base=serving|waiting|served`).
fn note_turn(
    turn: &mut Turn,
    job: &PublishJob,
    out: &Result<(), Hold>,
    state: &TransportState,
    busy: &watch::Receiver<bool>,
    cfg: &TrickleConfig,
) {
    let of = job_total(&job.ranges);
    let now_state = match out {
        Ok(()) => {
            turn.gated = 0;
            turn.fast = !*busy.borrow();
            if u64::from(job.next) + 1 >= of {
                "served".to_string()
            } else {
                "serving".to_string()
            }
        }
        Err(Hold::Gated) => {
            turn.gated = turn.gated.saturating_add(1);
            turn.fast = false;
            format!("waiting gate={}", gate_of(job, state, busy, cfg))
        }
        Err(_) => {
            turn.fast = false;
            return;
        }
    };
    if turn.logged.get(&job.series) == Some(&now_state) {
        return;
    }
    let kind = kind_of(job);
    match now_state.as_str() {
        "served" => {
            tracing::info!(kind, series = %job.series, pieces = of, "base=served");
            turn.logged.remove(&job.series);
            return;
        }
        "serving" => tracing::info!(kind, series = %job.series, pieces = job.next + 1, of, "base=serving"),
        _ => tracing::info!(kind, series = %job.series, gate = gate_of(job, state, busy, cfg), "base=waiting"),
    }
    turn.logged.insert(job.series.clone(), now_state);
}

/// The snapshot of the series queued: shares, and the held bases and
/// vault payloads a seat waits for.
fn note_status(status: &TrickleStatus, jobs: &[PublishJob]) {
    let Ok(mut map) = status.lock() else {
        return;
    };
    map.retain(|series, _| jobs.iter().any(|j| &j.series == series));
    for j in jobs {
        let v = map.entry(j.series.clone()).or_default();
        v.published = j.next;
        v.of = u32::try_from(job_total(&j.ranges)).unwrap_or(u32::MAX);
    }
}

/// Which gate holds `job` now: `outbox`, `budget` or `daily`.
fn gate_of(job: &PublishJob, state: &TransportState, busy: &watch::Receiver<bool>, cfg: &TrickleConfig) -> &'static str {
    let _ = job;
    if *busy.borrow() {
        return "outbox";
    }
    let now = (cfg.clock)();
    if crate::group_runtime::resend_headroom(&state.group.unwrap_or_default(), now) < BUDGET_HEADROOM {
        return "budget";
    }
    "daily"
}

/// [`tick`] for the job the round-robin picked; `share`: its turn past a
/// first-offer round.
#[allow(clippy::too_many_arguments)]
async fn tick_job<S: StateStore>(
    chan: &GroupChannel,
    store: &S,
    busy: &watch::Receiver<bool>,
    cfg: &TrickleConfig,
    manifests: &mut HashMap<String, Manifest>,
    state: &TransportState,
    job: PublishJob,
    share: bool,
) -> Result<(), Hold> {
    // a temporary share's pieces carry its deadline to the relays (§8.1);
    // past it nobody serves or accepts the download, and a relay would
    // refuse an already expired event - the job is done
    let file_chan;
    let chan = match job.expires_at {
        Some(at) if at <= crate::ritual_net::now_secs() => {
            drop_job(store, job.series.clone(), "the share expired".into()).await;
            return Err(Hold::Failed);
        }
        Some(at) => {
            file_chan = chan.with_file_expiry(at);
            &file_chan
        }
        None => chan,
    };
    if *busy.borrow() && !share {
        tracing::debug!(series = %job.series, gate = "outbox", "file trickle: waiting");
        return Err(Hold::Gated);
    }
    let now = (cfg.clock)();
    if crate::group_runtime::resend_headroom(&state.group.unwrap_or_default(), now) < BUDGET_HEADROOM {
        tracing::debug!(series = %job.series, gate = "budget", "file trickle: waiting");
        return Err(Hold::Gated);
    }
    let day = now / 86_400;
    let sent = if state.file_jobs.sent_day == day {
        state.file_jobs.sent_bytes
    } else {
        0
    };
    if sent.saturating_add(PIECE_WIRE_BYTES) > cfg.daily_bytes {
        tracing::debug!(series = %job.series, gate = "daily", "file trickle: waiting");
        return Err(Hold::Gated);
    }
    let series = job.series.clone();
    // a mirror's stored piece: verified when it was stored, published as is
    if job.stored {
        let Some(index) = index_at(&job.ranges, job.next) else {
            drop_job(store, series.clone(), "malformed job".into()).await;
            return Err(Hold::Failed);
        };
        let path = std::path::Path::new(&job.path).join(index.to_string());
        let content = match tokio::task::spawn_blocking(move || std::fs::read_to_string(&path)).await {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                drop_job(store, series.clone(), format!("reading stored piece {index}: {e}")).await;
                return Err(Hold::Failed);
            }
            Err(e) => {
                drop_job(store, series.clone(), format!("piece task: {e}")).await;
                return Err(Hold::Failed);
            }
        };
        return match publish_content_paced(chan, &content, crate::ritual_net::now_secs()).await {
            Ok(_) => {
                advance(store, &job, day).await;
                tracing::debug!(series = %job.series, index, "file trickle: stored piece published");
                Ok(())
            }
            Err(e) => {
                tracing::debug!(series = %job.series, index, error = %e, "file trickle: stored piece held");
                Err(Hold::Failed)
            }
        };
    }
    // a vault payload (S3a) or the folded vault base (S5): read out of the
    // sealed store, checked against its hash
    if let Some(hash) = job.vault.as_deref() {
        // no file name: the base
        let source = if job.path.is_empty() {
            HeldSource::VaultBase { hash }
        } else {
            HeldSource::Vault { file: &job.path, hash }
        };
        return publish_held_piece(chan, store, &job, manifests, day, source).await;
    }
    if let Some(of) = job.ext.as_ref().filter(|of| of.part) {
        return publish_part_piece(chan, store, &job, day, of).await;
    }
    if let Some(of) = &job.ext {
        return publish_held_piece(chan, store, &job, manifests, day, HeldSource::File { of, size: job.size }).await;
    }
    // K6: this holder's own folded wiki base. Every piece is decrypted
    // from the sealed file for exactly this publish - the knowledge base
    // never exists in plaintext on disk, the way a shared file does.
    if job.wiki_base {
        return publish_held_piece(chan, store, &job, manifests, day, HeldSource::WikiBase).await;
    }
    let manifest = match manifests.get(&job.series) {
        Some(m) => m.clone(),
        None => {
            let path = std::path::PathBuf::from(&job.path);
            let built = tokio::task::spawn_blocking(move || {
                std::fs::File::open(&path).and_then(manifest_of_reader)
            })
            .await;
            match built {
                Ok(Ok((m, _))) if m.root() == job.root && m.count == job.count => {
                    manifests.insert(job.series.clone(), m.clone());
                    m
                }
                Ok(Ok(_)) => {
                    drop_job(store, series.clone(), "the file changed since it was shared".into()).await;
                    return Err(Hold::Failed);
                }
                Ok(Err(e)) => {
                    drop_job(store, series.clone(), format!("reading the shared file: {e}")).await;
                    return Err(Hold::Failed);
                }
                Err(e) => {
                    drop_job(store, series.clone(), format!("manifest task: {e}")).await;
                    return Err(Hold::Failed);
                }
            }
        }
    };
    let (Some(index), Ok(key)) = (
        index_at(&job.ranges, job.next),
        <[u8; 32]>::try_from(job.key.as_slice()),
    ) else {
        drop_job(store, series.clone(), "malformed job".into()).await;
        return Err(Hold::Failed);
    };
    let framed = {
        let job = job.clone();
        tokio::task::spawn_blocking(move || piece_bytes(&job, &manifest, index)).await
    };
    let framed = match framed {
        Ok(Ok(f)) => f,
        Ok(Err(e)) => {
            manifests.remove(&job.series);
            drop_job(store, series.clone(), e.to_string()).await;
            return Err(Hold::Failed);
        }
        Err(e) => {
            drop_job(store, series.clone(), format!("piece task: {e}")).await;
            return Err(Hold::Failed);
        }
    };
    let stamp = crate::ritual_net::now_secs();
    match publish_piece_paced(chan, &outer_key(&key), &framed, stamp).await {
        Ok(_) => {
            advance(store, &job, day).await;
            tracing::debug!(series = %job.series, index, "file trickle: piece published");
            Ok(())
        }
        Err(e) => {
            if transient_publish_error(&e) {
                tracing::debug!(series = %job.series, index, error = %e, "file trickle: piece held");
            } else {
                tracing::warn!(series = %job.series, index, error = %e, "file trickle: piece refused");
            }
            Err(Hold::Failed)
        }
    }
}

/// Where a held-source job reads its pieces: the sealed stores the
/// trickle decrypts one piece at a time, never a plaintext file.
enum HeldSource<'a> {
    /// The folded wiki base (K6).
    WikiBase,
    /// A vault payload: the sink's file name and the committed hash.
    Vault { file: &'a str, hash: &'a str },
    /// The folded vault base and its commitment.
    VaultBase { hash: &'a str },
    /// A file of a record from outside.
    File { of: &'a molt_core::ExtSource, size: u64 },
}

impl HeldSource<'_> {
    async fn piece<S: StateStore>(&self, store: &S, index: u32) -> Option<Vec<u8>> {
        match self {
            HeldSource::WikiBase => store.wiki_base_piece(index).await,
            HeldSource::Vault { file, .. } => store.vault_piece(file, index).await,
            HeldSource::VaultBase { .. } => store.vault_base_piece(index).await,
            HeldSource::File { of, size } => store.ext_piece(of, *size, index).await,
        }
    }
}

/// One piece of a held source (the folded wiki base, a vault payload).
/// The manifest is built once from the holder's own sealed copy and cached
/// like any other series'; a source that is not here yet HOLDS the job
/// rather than dropping it, because the very next cut or fetch may bring it.
/// A file goes with its record: its job goes too, and who still wants it asks.
async fn publish_held_piece<S: StateStore>(
    chan: &GroupChannel,
    store: &S,
    job: &PublishJob,
    manifests: &mut HashMap<String, Manifest>,
    day: u64,
    source: HeldSource<'_>,
) -> Result<(), Hold> {
    let series = job.series.clone();
    let manifest = match manifests.get(&series) {
        Some(m) => m.clone(),
        None => {
            let mut hashes = Vec::new();
            let mut size = 0u64;
            let mut whole = sha2::Sha256::new();
            for i in 0..job.count {
                let Some(piece) = source.piece(store, i).await else {
                    if matches!(source, HeldSource::File { .. }) {
                        drop_job(store, series, "the file is gone".into()).await;
                        return Err(Hold::Failed);
                    }
                    tracing::debug!(series = %series, gate = "not held", "file trickle: waiting");
                    return Err(Hold::Gated);
                };
                size = size.saturating_add(u64::try_from(piece.len()).unwrap_or(0));
                whole.update(&piece);
                hashes.push(<[u8; 32]>::from(sha2::Sha256::digest(&piece)));
            }
            let m = Manifest { count: job.count, size, hashes };
            // no root to compare: the source IS this holder's own copy, so
            // the root would be a self-comparison. The size is what catches
            // a store that moved under the job, and the FETCHER checks the
            // assembled bytes against the chain's commitment.
            if m.size != job.size {
                drop_job(store, series, "the held source moved since the job was queued".into()).await;
                return Err(Hold::Failed);
            }
            // a vault payload's hash is known here, so a damaged copy is
            // never published under it
            let named = match source {
                HeldSource::WikiBase => None,
                HeldSource::Vault { hash, .. } | HeldSource::VaultBase { hash } => Some(hash),
                HeldSource::File { of, .. } => Some(of.sha256.as_str()),
            };
            if let Some(hash) = named {
                if hex::encode(whole.finalize()) != hash {
                    drop_job(store, series, "the held source does not match its hash".into()).await;
                    return Err(Hold::Failed);
                }
            }
            manifests.insert(job.series.clone(), m.clone());
            m
        }
    };
    let (Some(index), Ok(key)) = (
        index_at(&job.ranges, job.next),
        <[u8; 32]>::try_from(job.key.as_slice()),
    ) else {
        drop_job(store, series, "malformed job".into()).await;
        return Err(Hold::Failed);
    };
    let framed = match meta_piece(&manifest, index) {
        Ok(Some(meta)) => meta,
        Ok(None) => {
            let Some(slice) = source.piece(store, index).await else {
                if matches!(source, HeldSource::File { .. }) {
                    manifests.remove(&series);
                    drop_job(store, series, "the file is gone".into()).await;
                    return Err(Hold::Failed);
                }
                return Err(Hold::Gated);
            };
            match frame_piece(index, manifest.count, &slice) {
                Ok(f) => f,
                Err(e) => {
                    drop_job(store, series, e.to_string()).await;
                    return Err(Hold::Failed);
                }
            }
        }
        Err(e) => {
            manifests.remove(&series);
            drop_job(store, series, e.to_string()).await;
            return Err(Hold::Failed);
        }
    };
    let stamp = crate::ritual_net::now_secs();
    match publish_piece_paced(chan, &outer_key(&key), &framed, stamp).await {
        Ok(_) => {
            advance(store, job, day).await;
            tracing::debug!(series = %series, index, "file trickle: held piece published");
            Ok(())
        }
        Err(e) => {
            tracing::debug!(series = %series, index, error = %e, "file trickle: held piece held");
            Err(Hold::Failed)
        }
    }
}

/// One piece of a file that is not whole here: whoever asked checks the file
/// as a whole.
async fn publish_part_piece<S: StateStore>(
    chan: &GroupChannel,
    store: &S,
    job: &PublishJob,
    day: u64,
    of: &molt_core::ExtSource,
) -> Result<(), Hold> {
    let place = index_at(&job.ranges, job.next).filter(|i| *i < job.count).zip(<[u8; 32]>::try_from(job.key.as_slice()).ok());
    let Some((index, key)) = place else {
        drop_job(store, job.series.clone(), "malformed job".into()).await;
        return Err(Hold::Failed);
    };
    let framed = match store.ext_piece(of, job.size, index).await {
        Some(slice) => frame_piece(index, job.count, &slice).ok(),
        None => None,
    };
    let Some(framed) = framed else {
        drop_job(store, job.series.clone(), "the piece is gone".into()).await;
        return Err(Hold::Failed);
    };
    match publish_piece_paced(chan, &outer_key(&key), &framed, crate::ritual_net::now_secs()).await {
        Ok(_) => {
            advance(store, job, day).await;
            Ok(())
        }
        Err(e) => {
            tracing::debug!(series = %job.series, index, error = %e, "file trickle: held piece held");
            Err(Hold::Failed)
        }
    }
}

/// One piece went out: the day's counter and the job's cursor advance, a
/// finished job leaves the queue.
async fn advance<S: StateStore>(store: &S, job: &PublishJob, day: u64) {
    store
        .update(|s| {
            if s.file_jobs.sent_day != day {
                s.file_jobs.sent_day = day;
                s.file_jobs.sent_bytes = 0;
            }
            s.file_jobs.sent_bytes = s.file_jobs.sent_bytes.saturating_add(PIECE_WIRE_BYTES);
            if let Some(j) = s.file_jobs.publish.iter_mut().find(|j| j.series == job.series) {
                j.next = j.next.saturating_add(1);
            }
            s.file_jobs
                .publish
                .retain(|j| u64::from(j.next) < job_total(&j.ranges));
            true
        })
        .await;
}

/// Forget a job that can never complete (the file changed or is gone).
async fn drop_job<S: StateStore>(store: &S, series: String, why: String) {
    tracing::warn!(series = %series, reason = %why, "file trickle: dropping the job");
    store
        .update(|s| {
            let before = s.file_jobs.publish.len();
            s.file_jobs.publish.retain(|j| j.series != series);
            before != s.file_jobs.publish.len()
        })
        .await;
}

/// The framed piece at `index` when it is NOT a data slice: the top
/// record or a manifest chunk. `None` means "this is a data slice", which
/// every source answers its own way.
fn meta_piece(manifest: &Manifest, index: u32) -> Result<Option<Vec<u8>>, NetError> {
    let layout = Manifest::layout_for(manifest.count)
        .ok_or_else(|| NetError::Framing("the series exceeds the largest layout".into()))?;
    if index == layout.top {
        return frame_piece(index, manifest.count, &manifest.top_bytes()).map(Some);
    }
    if index > layout.top {
        return Err(NetError::Framing(format!("piece {index} is outside the series")));
    }
    if index >= manifest.count {
        return frame_piece(index, manifest.count, &manifest.chunk(index - manifest.count)).map(Some);
    }
    Ok(None)
}

/// The framed piece at `index`: a data slice read at its offset and
/// checked against the manifest (a changed file is refused), a manifest
/// chunk, or the top record.
fn piece_bytes(job: &PublishJob, manifest: &Manifest, index: u32) -> Result<Vec<u8>, NetError> {
    use std::io::Seek as _;
    if let Some(meta) = meta_piece(manifest, index)? {
        return Ok(meta);
    }
    let want_len = expected_slice_len(index, manifest.count, manifest.size)
        .ok_or_else(|| NetError::Framing("slice geometry".into()))?;
    let mut file = std::fs::File::open(&job.path)
        .map_err(|e| NetError::Framing(format!("opening the shared file: {e}")))?;
    let offset = u64::from(index)
        .checked_mul(u64::try_from(PIECE_PAYLOAD_LEN).unwrap_or(u64::MAX))
        .ok_or_else(|| NetError::Framing("slice offset".into()))?;
    file.seek(std::io::SeekFrom::Start(offset))
        .map_err(|e| NetError::Framing(format!("seeking the shared file: {e}")))?;
    let mut buf = vec![0u8; want_len];
    let n = read_full(&mut file, &mut buf)
        .map_err(|e| NetError::Framing(format!("reading the shared file: {e}")))?;
    let slice = &buf[..n];
    let want = manifest
        .hashes
        .get(usize::try_from(index).unwrap_or(usize::MAX))
        .ok_or_else(|| NetError::Framing("manifest shorter than its count".into()))?;
    if n != want_len || <[u8; 32]>::from(sha2::Sha256::digest(slice)) != *want {
        return Err(NetError::Framing(format!(
            "slice {index} no longer matches the share - the file changed"
        )));
    }
    frame_piece(index, manifest.count, slice)
}

use sha2::Digest as _;

#[cfg(test)]
mod tests {
    use super::*;

    /// A range job goes before a whole-series job; whole jobs take turns.
    #[test]
    fn the_pick_serves_ranges_first_and_whole_jobs_in_turn() {
        let job = |series: &str, ranges: Vec<(u32, u32)>| PublishJob {
            series: series.into(),
            key: vec![0; 32],
            path: String::new(),
            count: 3,
            size: 3,
            root: String::new(),
            ranges,
            next: 0,
            started_at: 0,
            stored: false,
            wiki_base: false,
            vault: None,
            ext: None,
            expires_at: None,
        };
        let whole = whole_series_ranges(Manifest::layout_for(3).expect("layout"));
        let jobs = vec![job("a", whole.clone()), job("b", vec![(1, 1)]), job("c", whole)];
        assert_eq!(pick_job(&jobs, None).map(|j| j.series), Some("b".into()), "the range job first");
        let wholes = vec![jobs[0].clone(), jobs[2].clone()];
        assert_eq!(pick_job(&wholes, None).map(|j| j.series), Some("a".into()));
        assert_eq!(pick_job(&wholes, Some("a")).map(|j| j.series), Some("c".into()));
        assert_eq!(pick_job(&wholes, Some("c")).map(|j| j.series), Some("a".into()), "round-robin");
        assert!(pick_job(&[], None).is_none());
        // F2: a wanted base range goes ahead of a mirrored file's range
        let base = PublishJob { wiki_base: true, ..job("d", vec![(0, 0)]) };
        let ranged = vec![job("b", vec![(1, 1)]), base];
        assert_eq!(pick_job(&ranged, Some("d")).map(|j| j.series), Some("d".into()), "the base first");
        // a file from outside goes ahead of whole mirrors, behind the base and
        // what somebody asked for
        let ext = |j: PublishJob| PublishJob {
            ext: Some(molt_core::ExtSource { book: molt_core::ext_store::Book::Consulate, file: String::new(), sha256: String::new(), owner: String::new(), part: false }),
            ..j
        };
        let first = ext(PublishJob { ranges: whole_series_ranges(Manifest::layout_for(3).expect("layout")), ..job("e", vec![]) });
        let mirrors = vec![job("b", vec![(1, 1)]), first.clone()];
        assert_eq!(pick_job(&mirrors, Some("e")).map(|j| j.series), Some("b".into()));
        let wholes = vec![jobs[0].clone(), first.clone()];
        assert_eq!(pick_job(&wholes, Some("e")).map(|j| j.series), Some("e".into()));
        let wanted = vec![first.clone(), ext(job("f", vec![(1, 1)]))];
        assert_eq!(pick_job(&wanted, Some("f")).map(|j| j.series), Some("f".into()), "a wanted piece first");
        assert_eq!(pick_job(&[ranged[1].clone(), first], None).map(|j| j.series), Some("d".into()));
    }

    /// The first pick after `last`.
    fn pick_job(jobs: &[PublishJob], last: Option<&str>) -> Option<PublishJob> {
        let last: HashMap<(usize, String), u64> = last.into_iter().flat_map(|l| (0..4).map(move |class| ((class, l.to_string()), 2))).collect();
        Order { owners: last.clone(), series: last, picks: 1, turn: 0 }.pick(jobs, false)
    }

    /// So many turns of these jobs, none of which ends.
    fn turns(jobs: &[PublishJob], n: usize) -> HashMap<String, usize> {
        let (mut out, mut order) = (HashMap::new(), Order::default());
        for _ in 0..n {
            let job = order.pick(jobs, false).expect("a job");
            *out.entry(job.series).or_default() += 1;
        }
        out
    }

    /// A vault payload and wanted pieces go ahead of whole files from outside,
    /// and every job gets on.
    #[test]
    fn no_job_starves_and_nobody_waits_behind_files_from_outside() {
        let whole = || whole_series_ranges(Manifest::layout_for(3).expect("layout"));
        let job = |series: &str, ranges: Vec<(u32, u32)>| PublishJob {
            series: series.into(),
            key: vec![0; 32],
            path: String::new(),
            count: 3,
            size: 3,
            root: String::new(),
            ranges,
            next: 0,
            started_at: 0,
            stored: false,
            wiki_base: false,
            vault: None,
            ext: None,
            expires_at: None,
        };
        let ext = |j: PublishJob| PublishJob {
            ext: Some(molt_core::ExtSource { book: molt_core::ext_store::Book::Consulate, file: String::new(), sha256: String::new(), owner: String::new(), part: false }),
            ..j
        };
        let vault = PublishJob { vault: Some("h".into()), ..job("vault", whole()) };
        let base = PublishJob { wiki_base: true, ..job("base", vec![(0, 0)]) };
        let jobs = [ext(job("e1", whole())), ext(job("e2", whole())), job("mirror", whole()), vault, job("wanted", vec![(1, 1)])];
        let got = turns(&jobs, 256);
        for name in ["e1", "e2", "mirror"] {
            assert!(got.get(name).is_some_and(|n| *n > 0), "{name} starves: {got:?}");
            assert!(got[name] < got["vault"] && got[name] < got["wanted"], "{name} goes first: {got:?}");
        }
        assert!(got["vault"] + got["wanted"] >= 190, "{got:?}");
        let got = turns(&[ext(job("e", vec![(1, 1)])), base, job("mirror", whole())], 256);
        assert!(got["base"] >= 190 && got.len() == 3, "{got:?}");
        // beside a first-offer round only the first class goes out
        let mut order = Order { turn: LATER_EVERY - 1, ..Order::default() };
        let base = PublishJob { wiki_base: true, ..job("base", vec![(0, 0)]) };
        assert_eq!(order.pick(&[job("mirror", whole()), base], true).map(|j| j.series), Some("base".into()));
    }

    /// Files from outside go out in turn by whose they are, then by file; a
    /// piece somebody asked for goes first, whoever's it is.
    #[test]
    fn one_owners_files_do_not_hold_up_anothers() {
        let whole = || whole_series_ranges(Manifest::layout_for(3).expect("layout"));
        let job = |series: String, owner: &str, ranges: Vec<(u32, u32)>| PublishJob {
            series,
            key: vec![0; 32],
            path: String::new(),
            count: 3,
            size: 3,
            root: String::new(),
            ranges,
            next: 0,
            started_at: 0,
            stored: false,
            wiki_base: false,
            vault: None,
            ext: Some(molt_core::ExtSource {
                book: molt_core::ext_store::Book::Consulate,
                file: String::new(),
                sha256: String::new(),
                owner: owner.into(),
                part: false,
            }),
            expires_at: None,
        };
        for ranges in [whole(), vec![(1, 1)]] {
            let mut jobs: Vec<_> = (0..20).map(|i| job(format!("a{i}"), "a", ranges.clone())).collect();
            jobs.push(job("b".into(), "b", ranges.clone()));
            jobs.push(job("c".into(), "c", ranges));
            let got = turns(&jobs, 120);
            assert_eq!((got["b"], got["c"]), (40, 40), "{got:?}");
            assert!((0..20).all(|i| got[&format!("a{i}")] == 2), "each file in turn: {got:?}");
        }
        let jobs = [job("a".into(), "a", whole()), job("b".into(), "b", whole()), job("asked".into(), "a", vec![(1, 1)])];
        let got = turns(&jobs, 80);
        assert!(got["asked"] >= 55, "{got:?}");
        // one owner in both classes, and more is asked for all the time
        let mut order = Order::default();
        let mut got = HashMap::new();
        for i in 0..400 {
            let asked = job(format!("asked{i}"), "a", vec![(1, 1)]);
            let jobs = [asked, job("a".into(), "a", whole()), job("b".into(), "b", whole()), job("c".into(), "b", whole())];
            let picked = order.pick(&jobs, false).expect("work").series;
            *got.entry(if picked.starts_with("asked") { "asked".to_string() } else { picked }).or_insert(0u32) += 1;
        }
        assert_eq!((got["asked"], got.get("a"), got.get("b"), got.get("c")), (300, Some(&50), Some(&25), Some(&25)));
        // one owner's new files, and new owners, keep coming
        for new_owners in [false, true] {
            let (mut order, mut old) = (Order::default(), 0);
            for i in 0..100 {
                let owner = if new_owners { format!("o{i}") } else { "a".to_string() };
                let jobs = [job(format!("n{i}"), &owner, whole()), job("old".into(), "a", whole())];
                old += usize::from(order.pick(&jobs, false).expect("work").series == "old");
            }
            assert!(old >= 40, "{old} of 100");
        }
    }

    /// The range walk: positions map onto indices in range order.
    #[test]
    fn positions_walk_the_ranges_in_order() {
        let ranges = vec![(9, 9), (3, 4), (0, 2)];
        assert_eq!(job_total(&ranges), 6);
        let walked: Vec<Option<u32>> = (0..7).map(|p| index_at(&ranges, p)).collect();
        assert_eq!(walked, vec![Some(9), Some(3), Some(4), Some(0), Some(1), Some(2), None]);
        let sealed = (crate::file_plane::PIECE_HEADER_LEN + PIECE_PAYLOAD_LEN + 12 + 16).div_ceil(3) * 4;
        assert_eq!(u64::try_from(sealed).expect("fits"), PIECE_WIRE_BYTES);
    }
}
