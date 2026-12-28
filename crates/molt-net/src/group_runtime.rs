// SPDX-License-Identifier: GPL-3.0-or-later

//! **N5.2 — the kind-445 group runtime.**
//!
//! The Nostr twin of [`crate::supervisor::spawn`], and a NEW function rather
//! than a parameterization of it: that one is bound to `T: Transport` and
//! `Vec<PeerLink>`, and a relay group has neither. What it DOES reuse is the
//! engine seam verbatim — the same `OutboxLog` / `StateStore` / `EngineSink`
//! triple and the same wakeup watch, so the engine wires a Nostr workspace the
//! way it already wires a mesh one.
//!
//! Two tasks, and their shutdown is deliberately asymmetric:
//!
//! - the **outbox** reads the log from the broadcast cursor, MLS-frames each
//!   own envelope and publishes it as one 445 that reaches every member. It is
//!   DRAINED on shutdown, never aborted — aborting between seal and relay-OK
//!   drops the frame silently, which is the failure the delivery guarantee
//!   exists to prevent;
//! - the **inbox** is pure inbound and IS aborted, the sanctioned abort.
//!
//! What N5.2 does not do: acks, rewind, resend. The cursor and the floor
//! helpers are shaped so N5.3 lights them up by SENDING rather than by
//! reshaping anything.

use std::time::Duration;

use molt_core::{EventEnvelope, MemberId, TransportState};
use tokio::sync::{mpsc, watch};

use crate::ritual_net::{GroupChannel, GroupRecv};
use crate::mls::MlsError;
use crate::supervisor::{EngineSink, MlsChannel, MlsDecode, OutboxLog, StateStore};

/// How long the inbox waits per receive slice — short enough that a stopped
/// runtime dies promptly, long enough to stay quiet.
const RECV_SLICE: Duration = Duration::from_secs(5);

/// Publish attempts before the outbox gives up on an envelope for this round
/// and holds the cursor where it is.
const PUBLISH_ATTEMPTS: u32 = 3;

/// First stall backoff: how long an unacked tail waits before it is re-offered.
const RESEND_AFTER_SECS: u64 = 10;

/// Ceiling of the doubling stall backoff.
const RESEND_MAX_BACKOFF_SECS: u64 = 600;

/// Fruitless rewinds before the stall is reported loudly. Not a stop — the
/// resends keep going at the cap.
const RESEND_GIVEUP_ROUNDS: u32 = 8;

/// Clock skew a live frame's stamp may carry against our subscription start.
const LIVE_SKEW_SECS: u64 = 120;

/// Control frames awaiting publication before further ones are dropped:
/// a paged mirror status must fit whole (mirroring §3.4), a poke is worth
/// one attempt anyway.
const CONTROL_QUEUE: usize = 64;
/// How many of them may be bulk ([`GroupHandle::publish_bulk`]).
const BULK_QUEUED: usize = 8;
/// A bulk frame's place, and who waits to hear that a relay took it.
struct Bulk {
    _place: tokio::sync::OwnedSemaphorePermit,
    taken: tokio::sync::oneshot::Sender<()>,
}
/// A control frame, with its place when it is bulk.
type Control = (Vec<u8>, Option<Bulk>);

/// Re-offer rounds after a runtime start that go out even to peers the
/// engine calls silent: a fresh node's stamps come from its last session,
/// and a quiet live listener only proves itself by acking a round.
const OPEN_ROUNDS: u32 = 2;

/// Per asker: at most `GAP_MAX_SEQS` re-published frames per window, and a
/// seq re-published once is refused for [`GAP_RESEND_REFUSE`].
const GAP_ANSWER_EVERY: Duration = Duration::from_secs(10);

/// How long a seq re-published to one asker is not re-published to it again.
pub const GAP_RESEND_REFUSE: Duration = Duration::from_secs(60);

/// Per asker: one range listing per this long.
const GAP_LIST_EVERY: Duration = Duration::from_secs(5);

/// Re-published frames per turn before the next asker is served.
const GAP_TURN_FRAMES: usize = 16;

/// A turn's re-published frames in flight at once: all of them. The budgets
/// above already bound a turn; publishing them one by one paid a relay
/// round-trip and the slowest relay's grace per frame.
const GAP_TURN_PUBLISHES: usize = GAP_TURN_FRAMES;

/// Re-published gap frames per minute, all askers together.
pub const GAP_FRAMES_PER_MIN: usize = 384;

/// Test seam: envelopes re-published by gap answers in this process.
static GAP_REPUBLISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Test seam: how many envelopes gap answers re-published in this process.
#[doc(hidden)]
pub fn __gap_republished() -> u64 {
    GAP_REPUBLISHED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Test seam: gap wants that reached an answering runtime in this process.
static GAP_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Test seam: NAMED gap wants (a listing ask is none) that reached an
/// answering runtime in this process.
static GAP_NAMED_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Test seam: how many gap wants reached an answering runtime in this
/// process.
#[doc(hidden)]
pub fn __gap_asked() -> u64 {
    GAP_ASKED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Test seam: how many NAMED gap wants reached an answering runtime in
/// this process.
#[doc(hidden)]
pub fn __gap_named_asked() -> u64 {
    GAP_NAMED_ASKED.load(std::sync::atomic::Ordering::SeqCst)
}

/// What one asker wants answered, coalesced: a flood overwrites only its
/// own entry.
#[derive(Debug, Default)]
struct GapAsk {
    /// The lowest named seqs: served lowest first, they move the asker's
    /// frontier.
    seqs: std::collections::BTreeSet<u64>,
    /// The lowest seq of the newest want that `seqs` leaves out, served
    /// first in the next turn: else a seq named above a full queue is
    /// dropped on every ask.
    reserved: Option<u64>,
    range: Option<(u64, u64)>,
}

impl GapAsk {
    /// A new want: its seqs join the lowest, its lowest left out is reserved.
    fn name(&mut self, want: Vec<u64>) {
        self.keep(want.iter().copied());
        if let Some(s) = want.into_iter().filter(|s| !self.seqs.contains(s)).min() {
            self.reserved = Some(s);
        }
    }

    /// Older seqs (a turn's remainder): only the lowest stay. A reserved
    /// seq lies above a full base, so none of them displaces it.
    fn keep(&mut self, older: impl IntoIterator<Item = u64>) {
        self.seqs.extend(older);
        while self.seqs.len() > crate::gap::GAP_MAX_SEQS - 1 {
            self.seqs.pop_last();
        }
    }

    /// One turn of at most `room` frames: the reserved seq, the lowest
    /// (ascending), and the rest.
    fn split(self, room: usize, servable: impl Fn(u64) -> bool) -> (Option<u64>, Vec<u64>, Vec<u64>) {
        let reserved = self.reserved.filter(|r| room > 0 && servable(*r));
        let mut base: Vec<u64> = self.seqs.into_iter().filter(|s| servable(*s)).collect();
        let later = base.split_off(room.saturating_sub(usize::from(reserved.is_some())).min(base.len()));
        (reserved, base, later)
    }
}

/// A turn's seqs to answer, ascending, and the log reads that cover them:
/// the lowest within one window below their highest (one under it is
/// unknown here, not absent - the asker asks again), the reserved seq in
/// that read or, beyond it, its own.
fn turn_reads(reserved: Option<u64>, base: &[u64]) -> (Vec<u64>, Vec<(u64, u64)>) {
    let (mut serve, mut reads) = (Vec::new(), Vec::new());
    if let (Some(&lo), Some(&hi)) = (base.first(), base.last()) {
        let start = lo.max(hi.saturating_sub(crate::gap::GAP_RANGE_MAX));
        serve.extend(base.iter().copied().filter(|s| *s >= start));
        reads.push((start, hi));
    }
    if let Some(r) = reserved {
        match reads.first_mut() {
            Some((start, hi)) if r <= start.saturating_add(crate::gap::GAP_RANGE_MAX) => *hi = (*hi).max(r),
            _ => reads.push((r, r)),
        }
        serve.push(r);
    }
    serve.sort_unstable();
    (serve, reads)
}

/// How many seqs, and the lowest and highest, for one log field set.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SeqSpan {
    n: usize,
    lo: u64,
    hi: u64,
}

impl SeqSpan {
    fn of(seqs: impl IntoIterator<Item = u64>) -> SeqSpan {
        seqs.into_iter().fold(SeqSpan::default(), |s, q| SeqSpan {
            n: s.n + 1,
            lo: if s.n == 0 { q } else { s.lo.min(q) },
            hi: s.hi.max(q),
        })
    }
}

/// Where every seq of one gap turn's ask went.
#[derive(Debug, Default, PartialEq, Eq)]
struct GapTurnReport {
    asked: SeqSpan,
    resent: SeqSpan,
    gone: SeqSpan,
    refused: SeqSpan,
    failed: SeqSpan,
    beyond: SeqSpan,
    cut: SeqSpan,
}

impl GapTurnReport {
    fn of(asked: &[u64], cursor: u64, refused: impl Fn(u64) -> bool, resent: &[u64], gone: &[u64], failed: &[u64]) -> GapTurnReport {
        let done = |s: &u64| resent.contains(s) || gone.contains(s) || failed.contains(s);
        let rest = || asked.iter().copied().filter(|s| !done(s));
        GapTurnReport {
            asked: SeqSpan::of(asked.iter().copied()),
            resent: SeqSpan::of(resent.iter().copied()),
            gone: SeqSpan::of(gone.iter().copied()),
            failed: SeqSpan::of(failed.iter().copied()),
            beyond: SeqSpan::of(rest().filter(|s| *s > cursor)),
            refused: SeqSpan::of(rest().filter(|s| *s <= cursor && refused(*s))),
            cut: SeqSpan::of(rest().filter(|s| *s <= cursor && !refused(*s))),
        }
    }

    fn log(&self, to: &MemberId) {
        let (a, r, g, x, f, b, c) = (self.asked, self.resent, self.gone, self.refused, self.failed, self.beyond, self.cut);
        macro_rules! line {
            ($level:ident, $msg:literal) => {
                tracing::$level!(
                    %to,
                    resent = r.n, resent_lo = r.lo, resent_hi = r.hi,
                    gone = g.n, gone_lo = g.lo, gone_hi = g.hi,
                    asked = a.n, asked_lo = a.lo, asked_hi = a.hi,
                    refused = x.n, refused_lo = x.lo, refused_hi = x.hi,
                    cut = c.n, cut_lo = c.lo, cut_hi = c.hi,
                    failed = f.n, beyond = b.n,
                    $msg
                )
            };
        }
        // a turn that served nothing repeats every ask: not worth an INFO
        if r.n + g.n > 0 {
            line!(info, "gap_answered");
        } else if a.n > 0 {
            line!(debug, "gap_unanswered");
        }
    }
}

/// The pending gap asks, one entry per asker, served round-robin.
#[derive(Debug, Default)]
struct GapAsks {
    pending: std::sync::Mutex<std::collections::BTreeMap<MemberId, GapAsk>>,
    wake: tokio::sync::Notify,
}

impl GapAsks {
    /// Seqs a turn did not serve, never displacing the reserved one. A
    /// want that landed meanwhile reserves its lowest seq above them, or
    /// it waits behind them and meets a spent window.
    fn requeue(&self, to: &MemberId, later: Vec<u64>) {
        if let Ok(mut p) = self.pending.lock() {
            let ask = p.entry(to.clone()).or_default();
            let top = later.iter().max().copied();
            let landed = top.and_then(|t| ask.seqs.range((std::ops::Bound::Excluded(t), std::ops::Bound::Unbounded)).next().copied());
            ask.keep(later);
            if let Some(r) = landed {
                // the slot lies above the base (`turn_reads`): the rest of
                // that want is asked again
                ask.seqs.retain(|s| *s < r);
                ask.reserved = Some(r);
            }
        }
        self.wake.notify_one();
    }
}

/// Test seam: ms slept before each listing answer and each re-published
/// gap frame (`0` = production).
static GAP_LIST_DELAY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static GAP_RESEND_DELAY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Test seam: a slow answering sender - every listing answer and every
/// re-published gap frame of every runtime in this process waits this long.
#[doc(hidden)]
pub fn __set_gap_delays(listing: Duration, resend: Duration) {
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    GAP_LIST_DELAY_MS.store(ms(listing), std::sync::atomic::Ordering::SeqCst);
    GAP_RESEND_DELAY_MS.store(ms(resend), std::sync::atomic::Ordering::SeqCst);
}

async fn gap_delay(ms: &std::sync::atomic::AtomicU64) {
    let ms = ms.load(std::sync::atomic::Ordering::SeqCst);
    if ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

/// Test seam for the stall backoff, packed ms `first << 32 | cap` (`0` =
/// production).
static RESEND_BACKOFF_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Test seam: the stall backoff's first delay and ceiling for every runtime
/// configured afterwards in this process.
#[doc(hidden)]
pub fn __set_resend_backoff(first: Duration, cap: Duration) {
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX).min(0xffff_ffff);
    RESEND_BACKOFF_MS.store((ms(first) << 32) | ms(cap), std::sync::atomic::Ordering::SeqCst);
}

/// Test seam: the members whose outbox sleeps through every wakeup until
/// its stop (a close then finds the whole tail unread).
static HOLD_OUTBOX: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Test seam: hold `member`'s outbox asleep until its stop, or release it.
#[doc(hidden)]
pub fn __hold_outbox(member: &str, hold: bool) {
    if let Ok(mut held) = HOLD_OUTBOX.lock() {
        if hold {
            held.insert(member.to_string());
        } else {
            held.remove(member);
        }
    }
}

fn outbox_held(member: &str) -> bool {
    HOLD_OUTBOX.lock().is_ok_and(|h| h.contains(member))
}

/// Test seam: the members whose stored replay never ends.
static ENDLESS_REPLAY: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Test seam: `member`'s health reads `replaying` for as long as this is set.
#[doc(hidden)]
pub fn __set_endless_replay(member: &str, on: bool) {
    if let Ok(mut m) = ENDLESS_REPLAY.lock() {
        if on {
            m.insert(member.to_string());
        } else {
            m.remove(member);
        }
    }
}

fn endless_replay(member: &str) -> bool {
    ENDLESS_REPLAY.lock().is_ok_and(|m| m.contains(member))
}

/// A round publishes at most this many envelopes between two cursor saves:
/// a hard kill re-offers no more than these at the next start.
pub const CURSOR_SAVE_EVERY: u64 = 32;

/// The `send_failed` reason while this node's own log cannot be read.
pub const OWN_LOG_UNREADABLE: &str = "own log unreadable";

/// The close publishes at most this many never-offered envelopes; the rest
/// is owed from the saved cursor at the next start (§12).
pub const CLOSE_FIRST_OFFERS_MAX: u64 = 64;

/// Test seams: per member, ms before each outbox publish, and the count of
/// envelopes its outbox published (round or close).
static OUTBOX_DELAY_MS: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
static OUTBOX_PUBLISHED: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Test seam: `member`'s outbox waits `ms` before each publish.
#[doc(hidden)]
pub fn __set_outbox_delay(member: &str, ms: u64) {
    if let Ok(mut m) = OUTBOX_DELAY_MS.lock() {
        m.insert(member.to_string(), ms);
    }
}

/// Test seam: envelopes `member`'s outbox published in this process.
#[doc(hidden)]
pub fn __outbox_published(member: &str) -> u64 {
    OUTBOX_PUBLISHED.lock().map_or(0, |m| m.get(member).copied().unwrap_or(0))
}

async fn outbox_seam_delay(member: &str) {
    let ms = OUTBOX_DELAY_MS.lock().map_or(0, |m| m.get(member).copied().unwrap_or(0));
    if ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

fn count_published(member: &str) {
    if let Ok(mut m) = OUTBOX_PUBLISHED.lock() {
        *m.entry(member.to_string()).or_insert(0) += 1;
    }
}

fn resend_backoff() -> (Duration, Duration) {
    match RESEND_BACKOFF_MS.load(std::sync::atomic::Ordering::SeqCst) {
        0 => (Duration::from_secs(RESEND_AFTER_SECS), Duration::from_secs(RESEND_MAX_BACKOFF_SECS)),
        v => (Duration::from_millis(v >> 32), Duration::from_millis(v & 0xffff_ffff)),
    }
}

/// Who the outbox may re-offer to, as the engine sees it. The default
/// (nobody silent, not locked out) holds until the engine's first verdict.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutboxReach {
    /// Peers not heard within the engine's silence window.
    pub silent: std::collections::BTreeSet<MemberId>,
    /// This seat concluded it is locked out of the group.
    pub locked_out: bool,
    /// The chain anchors this seat on another device: nothing goes out,
    /// not even a first offer, an ack, a control frame or a gap answer.
    pub muted: bool,
    /// Peers on a build whose window never reads a hole as accepted
    /// (v0.1.6 and later): their floors do not bound fresh frames.
    pub fresh_safe: std::collections::BTreeSet<MemberId>,
}

/// Resend rounds allowed per hour.
///
/// A broadcast resend costs one publish per relay and every member re-reads
/// it, so an unbounded stall loop is an amplifier pointed at the whole
/// republic. PERSISTED with the cursor, unlike the in-memory backoff: a crash
/// loop must not buy itself a fresh budget on every start.
const RESEND_ROUNDS_PER_HOUR: u32 = 12;

/// One node's group-runtime configuration.
#[derive(Debug, Clone)]
pub struct GroupNetConfig {
    /// This node's own handle — the outbox publishes exactly its own events.
    pub member: MemberId,
    /// The roster minus self: whose floors the guarantee tracks (N5.3).
    pub members: Vec<MemberId>,
    /// First retry delay after a failed publish.
    pub retry_base: Duration,
    /// Retry ceiling.
    pub retry_cap: Duration,
    /// First stall backoff before an unacked tail is re-offered.
    pub resend_after: Duration,
    /// Ceiling of the stall backoff.
    pub resend_cap: Duration,
    /// Unix seconds this device joined the group by a restore's Welcome;
    /// 0 = not restored.
    pub joined_at: u64,
    /// Start muted ([`OutboxReach::muted`]), before the engine's first verdict.
    pub muted: bool,
}

impl GroupNetConfig {
    /// Production timings.
    #[must_use]
    pub fn new(member: MemberId, members: Vec<MemberId>) -> Self {
        let (resend_after, resend_cap) = resend_backoff();
        Self {
            member,
            members,
            retry_base: Duration::from_secs(1),
            retry_cap: Duration::from_secs(120),
            resend_after,
            resend_cap,
            joined_at: 0,
            muted: false,
        }
    }

    /// The same, for a device restored into the group at `joined_at`.
    #[must_use]
    pub fn joined_at(mut self, joined_at: u64) -> Self {
        self.joined_at = joined_at;
        self
    }

    /// The same, starting muted.
    #[must_use]
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Millisecond publish retries for tests (the stall backoff stays).
    #[must_use]
    pub fn fast(member: MemberId, members: Vec<MemberId>) -> Self {
        Self {
            retry_base: Duration::from_millis(20),
            retry_cap: Duration::from_millis(200),
            ..Self::new(member, members)
        }
    }

    /// The same, with its own stall backoff.
    #[must_use]
    pub fn with_resend(mut self, first: Duration, cap: Duration) -> Self {
        self.resend_after = first;
        self.resend_cap = cap;
        self
    }
}

/// What the runtime is doing, for the operator surface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupHealth {
    /// The 445 subscription is placed and readable.
    pub subscribed: bool,
    /// Why the channel cannot be heard, while it cannot be.
    pub deaf: Option<String>,
    /// Frames no held exporter secret could open — older than the ring, gone
    /// for good. Counted rather than folded into a plain skip: past the ring
    /// the loss is permanent, and silence about it is the dishonesty §10.4
    /// (G4) names.
    pub opaque_frames: u64,
    /// Of `opaque_frames`, those stamped after the subscription opened: live
    /// traffic this seat cannot read. Older ones are history it never held
    /// keys for (a rejoiner's day window), not a loss.
    pub live_opaque: u64,
    /// Of `opaque_frames`, those a restored device dates before its own
    /// join: never its keys, not a loss (gap 22).
    pub before_join: u64,
    /// The subscription's first stored-events replay has not finished.
    pub catching_up: bool,
    /// A stored replay - the first or a reconnect's - is still coming in
    /// and not yet read through.
    pub replaying: bool,
    /// This seat is behind the group's key: live frames it cannot read
    /// stood past one resend round while its own frames went unacked.
    pub mls_behind: bool,
}

/// A running group runtime.
pub struct GroupHandle {
    /// A `watch`, NOT a `Notify`: the stop must LATCH. `notify_waiters` wakes
    /// only tasks parked at that instant, so a handle dropped in the same
    /// synchronous stretch that built it (the recovery path did) signalled
    /// into the void and left an orphaned outbox publishing every frame twice.
    stop: watch::Sender<bool>,
    /// Set by [`Self::close`] before the stop: the outbox takes its final pass.
    drain: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The latest claim sheet awaiting publication. FULL STATE, so a newer
    /// sheet supersedes an unsent one by construction — no queue to drain and
    /// no coalescing logic to get wrong.
    acks: watch::Sender<Option<QueuedAck>>,
    /// A sheet did not leave.
    ack_lost: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Control frames awaiting publication (pokes, piece wants). An mpsc,
    /// NOT a watch: they are events, not state — two nudges at two members
    /// must both go out, so a newer one may never supersede an unsent one.
    /// Bounded and dropped-when-full, because each is worth exactly one
    /// best-effort attempt.
    controls: mpsc::Sender<Control>,
    /// The places of the bulk frames among them.
    bulk: std::sync::Arc<tokio::sync::Semaphore>,
    /// Control frames no relay took.
    controls_failed: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Gap wants addressed at this node, awaiting their answer.
    gaps: std::sync::Arc<GapAsks>,
    /// The engine's latest verdict on who can be reached: state, so a watch.
    reach: watch::Sender<OutboxReach>,
    /// Whether the outbox is mid-pass with own frames to publish - what
    /// the file trickle yields to (mirroring §3.2).
    busy: watch::Receiver<bool>,
    outbox: Option<tokio::task::JoinHandle<()>>,
    inbox: Option<tokio::task::JoinHandle<()>>,
    ack: Option<tokio::task::JoinHandle<()>>,
    poke: Option<tokio::task::JoinHandle<()>>,
    gap: Option<tokio::task::JoinHandle<()>>,
    /// Its clones outlive the tasks; [`Self::withdraw`] closes them all.
    channel: GroupChannel,
}

impl GroupHandle {
    /// Any live relay and the number of times the last one went away.
    pub fn reception(&self) -> (bool, u64) {
        self.channel.walk_book().interruptions()
    }

    /// The large frames only part of the pool took (`relay_size`).
    pub fn size_misses(&self) -> crate::relay_size::SizeMissView {
        self.channel.size_misses()
    }

    /// Signal both tasks, then AWAIT the outbox so an in-flight publish
    /// finishes. Drain-don't-abort applies to the outbox only; the inbox is
    /// pure inbound and is aborted.
    pub async fn shutdown(mut self) {
        let _ = self.stop.send(true);
        self.join().await;
    }

    /// A clean close: the outbox reads the log once more from its cursor
    /// and offers every own envelope it finds before it exits - each to
    /// every relay once, ending at the first one no relay took. A
    /// withdrawn channel publishes nothing. The caller has stopped
    /// recording, and nothing in the final pass calls back into it.
    pub async fn close(mut self) {
        // a muted seat closes without its final pass
        let drain = !self.reach.borrow().muted;
        self.drain.store(drain, std::sync::atomic::Ordering::SeqCst);
        let _ = self.stop.send(true);
        self.join().await;
    }

    async fn join(&mut self) {
        if let Some(inbox) = self.inbox.take() {
            inbox.abort();
        }
        if let Some(outbox) = self.outbox.take() {
            let _ = outbox.await;
        }
        // the ack task is outbound too — drained, not aborted
        if let Some(ack) = self.ack.take() {
            let _ = ack.await;
        }
        // the poke task is outbound as well; its sender lives on this handle,
        // so dropping it ends the loop on its own
        if let Some(poke) = self.poke.take() {
            let _ = poke.await;
        }
        if let Some(gap) = self.gap.take() {
            let _ = gap.await;
        }
    }

    /// Queue a targeted resend of `seqs` for `to` (delivery guarantee
    /// §10); `false` = dropped, the queue is full - the asker asks again.
    pub fn answer_gap(&self, to: MemberId, seqs: Vec<u64>, range: Option<(u64, u64)>) -> bool {
        if self.muted() {
            return false;
        }
        GAP_ASKED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if !seqs.is_empty() {
            GAP_NAMED_ASKED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let Ok(mut pending) = self.gaps.pending.lock() else { return false };
        let ask = pending.entry(to).or_default();
        ask.name(seqs);
        if range.is_some() {
            ask.range = range;
        }
        drop(pending);
        self.gaps.wake.notify_one();
        true
    }

    /// Queue the latest claim sheet for publication.
    ///
    /// Synchronous and non-blocking: the engine actor never awaits, and the
    /// sheet is full state, so dropping an unsent one in favour of a newer one
    /// loses nothing. It leaves only while the group stands `on` the branch
    /// its windows were read at: a re-key resets one of them.
    pub fn publish_ack(&self, ack: crate::group_ack::GroupAck, on: crate::GroupBranch) {
        if !self.muted() {
            let _ = self.acks.send(Some((ack, on)));
        }
    }

    /// Whether a sheet did not leave since the last call: the next one goes
    /// out although it says the same.
    pub fn take_ack_lost(&self) -> bool {
        self.ack_lost.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Test seam: the sheet queued last.
    #[doc(hidden)]
    pub fn __queued_ack(&self) -> Option<crate::group_ack::GroupAck> {
        self.acks.borrow().as_ref().map(|(ack, _)| ack.clone())
    }

    /// `member`'s window was reset: a sheet still queued must not claim the
    /// old one.
    pub fn retract_claim(&self, member: &MemberId) {
        self.acks.send_if_modified(|sheet| {
            if let Some((ack, _)) = sheet {
                ack.claims.remove(member);
            }
            false
        });
    }

    /// The last verdict muted this seat: every publish is dropped.
    fn muted(&self) -> bool {
        self.reach.borrow().muted
    }

    /// Queue one poke for publication (best-effort, non-blocking).
    ///
    /// `try_send`, so the engine actor never awaits and a full queue drops
    /// the nudge instead of applying backpressure to the actor. Losing a
    /// poke is the designed failure mode: it is a nudge, not a message.
    pub fn publish_poke(&self, poke: crate::poke::Poke) {
        self.publish_control(poke.to_frame());
    }

    /// Queue one control-frame plaintext for publication (best-effort,
    /// non-blocking, like a poke); `false` = dropped, the queue is full or
    /// closed.
    pub fn publish_control(&self, frame: Vec<u8>) -> bool {
        self.queue_control(frame, None)
    }

    fn queue_control(&self, frame: Vec<u8>, bulk: Option<Bulk>) -> bool {
        if self.muted() {
            tracing::debug!("muted - control frame dropped");
            return false;
        }
        let queued = self.controls.try_send((frame, bulk)).is_ok();
        if !queued {
            tracing::debug!("the control queue is full or closed - frame dropped");
        }
        queued
    }

    /// The same for a sender of many: at most [`BULK_QUEUED`] of its frames
    /// wait or are on their way, so a slow relay shows before more follow.
    /// `None`: not queued. The receiver hears once a relay took this frame, and
    /// is closed if none did, also when the runtime ends first.
    #[must_use]
    pub fn publish_bulk(&self, frame: Vec<u8>) -> Option<tokio::sync::oneshot::Receiver<()>> {
        let place = self.bulk.clone().try_acquire_owned().ok()?;
        let (taken, hears) = tokio::sync::oneshot::channel();
        self.queue_control(frame, Some(Bulk { _place: place, taken })).then_some(hears)
    }

    /// How many bulk frames may follow now.
    #[must_use]
    pub fn bulk_room(&self) -> usize {
        self.control_room().min(self.bulk.available_permits())
    }

    /// How many control frames the queue still takes; 0 when muted.
    #[must_use]
    pub fn control_room(&self) -> usize {
        if self.muted() {
            return 0;
        }
        self.controls.capacity()
    }

    /// How many control frames no relay has taken so far: a sender of many
    /// slows down when it grows.
    #[must_use]
    pub fn controls_failed(&self) -> u64 {
        self.controls_failed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether own events wait to go out or no relay took one freely within
    /// `window`: what can wait yields.
    #[must_use]
    pub fn congested(&self, window: Duration) -> bool {
        *self.busy.borrow() || self.channel.congested(window)
    }

    /// Hand the outbox the engine's reach verdict; `true` when it changed.
    pub fn set_reach(&self, reach: OutboxReach) -> bool {
        self.reach.send_if_modified(|r| {
            let changed = *r != reach;
            *r = reach;
            changed
        })
    }

    /// Close the channel for every clone: the relays were withdrawn
    /// (`relay_pool.md` §3 rule 3). A plain drop drains instead.
    pub fn withdraw(&self) {
        self.channel.close();
    }

    /// The verdict last handed over.
    #[must_use]
    pub fn reach(&self) -> OutboxReach {
        self.reach.borrow().clone()
    }

    /// Whether the last verdict called `member` silent.
    #[must_use]
    pub fn reach_silent(&self, member: &str) -> bool {
        self.reach.borrow().silent.contains(member)
    }

    /// The outbox's pending flag: `true` while a pass publishes own frames.
    #[must_use]
    pub fn outbox_busy(&self) -> watch::Receiver<bool> {
        self.busy.clone()
    }
}

impl Drop for GroupHandle {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(inbox) = self.inbox.take() {
            inbox.abort();
        }
    }
}

/// `Some(min acked_floor)` over the configured members that have ever acked;
/// `None` when nobody has.
///
/// This is §4.1's "resends publish ONCE at the min acked_floor across
/// members" — one publish, and every receiver's own `AcceptedWindow` dedups
/// what it already holds. In N5.2 nobody acks, so it is `None` and the cursor
/// keeps exactly plain-cursor behaviour.
#[must_use]
pub(crate) fn group_floor(state: &TransportState, cfg: &GroupNetConfig) -> Option<u64> {
    cfg.members
        .iter()
        .filter_map(|m| state.outbound.get(m))
        .filter(|c| c.ack_seen)
        .map(|c| c.acked_floor)
        .min()
}

/// Rewind the broadcast cursor to the proven floor.
///
/// The twin of `supervisor::rewind_unacked`, which walks `outbound` with
/// PER-PEER semantics and must never run here: on a broadcast channel there is
/// one publish position, and rewinding it per peer would republish the tail
/// once per member.
#[cfg(test)]
pub(crate) fn rewind_group(state: &mut TransportState, cfg: &GroupNetConfig) {
    let Some(floor) = group_floor(state, cfg) else {
        return; // nobody has ever acked — nothing is proven, so nothing rewinds
    };
    rewind_group_to(state, floor);
}

/// Pull the broadcast cursor back to `floor`, never forward.
fn rewind_group_to(state: &mut TransportState, floor: u64) {
    let mut cur = state.group.unwrap_or_default();
    if floor < cur.log_seq {
        cur.offered = cur.offered.max(cur.log_seq);
        cur.log_seq = floor;
        state.group = Some(cur);
    }
}

/// A peer's last usable claim sheet about this seat, and its floor then.
#[derive(Debug, Clone)]
struct PeerSheet {
    at: u64,
    window: molt_core::AcceptedWindow,
    floor: u64,
}

impl PeerSheet {
    /// Only what the floor proves or the window marks; below the window is
    /// not proof (§25).
    fn holds(&self, seq: u64) -> bool {
        seq <= self.floor
            || (seq.saturating_add(molt_core::ACCEPT_WINDOW_BITS) >= self.window.high && self.window.is_accepted(seq))
    }

    /// The sheet holding exactly what both hold, stamped as `self`.
    fn intersect(&self, other: &PeerSheet) -> PeerSheet {
        let low = if self.floor <= other.floor { self } else { other };
        let floor = low.floor;
        // above the lower floor only that sheet's window can hold anything
        let from = floor.saturating_add(1).max(low.window.high.saturating_sub(molt_core::ACCEPT_WINDOW_BITS));
        let mut window = molt_core::AcceptedWindow::default();
        for seq in (from..=low.window.high).filter(|s| self.holds(*s) && other.holds(*s)) {
            window.accept(seq);
        }
        PeerSheet { at: self.at, window, floor }
    }
}

/// The last usable sheet per peer (delivery guarantee §25), shared by the
/// inbox that applies sheets and the outbox that re-offers. Memory only.
#[derive(Debug, Clone, Default)]
struct Sheets(std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<MemberId, PeerSheet>>>);

impl Sheets {
    /// A newer sheet replaces the held one; an older-or-equal one narrows it
    /// to what both hold, as it may postdate a regression its clock hides.
    fn note(&self, from: &MemberId, at: u64, window: &molt_core::AcceptedWindow, floor: u64) {
        let Ok(mut map) = self.0.lock() else { return };
        // an older build's sheets cannot be ordered at all
        if at == 0 {
            map.remove(from);
            return;
        }
        let new = PeerSheet { at, window: window.for_sheet(), floor };
        let kept = match map.remove(from) {
            Some(held) if held.at >= at => held.intersect(&new),
            _ => new,
        };
        map.insert(from.clone(), kept);
    }

    fn forget(&self, from: &MemberId) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(from);
        }
    }

    /// Whether some peer of `peers` lacks `seq`; one without a sheet lacks
    /// everything.
    fn lacked(&self, peers: &std::collections::BTreeSet<MemberId>, seq: u64) -> bool {
        let Ok(map) = self.0.lock() else { return true };
        peers.iter().any(|p| map.get(p).map_or(true, |s| !s.holds(seq)))
    }
}

/// The running re-offer round: the offered mark it began at, and whom it
/// re-offers to (`None` = everyone, the whole walk).
#[derive(Debug, Default)]
struct Round {
    from: Option<u64>,
    peers: Option<std::collections::BTreeSet<MemberId>>,
    sheets: Sheets,
}

impl Round {
    fn walked(&mut self) {
        self.from = None;
        self.peers = None;
    }

    /// Whether the rewound walk re-offers `seq`.
    fn re_offers(&self, seq: u64) -> bool {
        self.peers.as_ref().map_or(true, |p| self.sheets.lacked(p, seq))
    }
}

/// Whom a granted round re-offers to: the peers it may reach that are owed
/// or never acked. `None` (everyone) when that is nobody.
fn round_audience(
    state: &TransportState,
    cfg: &GroupNetConfig,
    envs: &[EventEnvelope],
    reach: &OutboxReach,
    open: bool,
) -> Option<std::collections::BTreeSet<MemberId>> {
    let owed = owed_floors(state, cfg, envs);
    let peers: std::collections::BTreeSet<MemberId> = cfg
        .members
        .iter()
        .filter(|m| open || !reach.silent.contains(*m))
        .filter(|m| owed.iter().any(|(o, _)| o == m) || state.outbound.get(*m).map_or(true, |c| !c.ack_seen))
        .cloned()
        .collect();
    (!peers.is_empty()).then_some(peers)
}

/// The acked floor this node holds per peer that ever acked, and the
/// seats pinning the floor of an unacknowledged tail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AckFloors {
    /// Peer -> acked floor (a log position of this node).
    pub floors: std::collections::BTreeMap<MemberId, u64>,
    /// The heard owed seats whose own floor stood through
    /// `PIN_MARK_ROUNDS` re-offer rounds.
    pub pinning: Vec<MemberId>,
}

/// The peers still owed an own-ackable envelope of `envs`, with their floors.
fn owed_floors<'a>(state: &TransportState, cfg: &'a GroupNetConfig, envs: &[EventEnvelope]) -> Vec<(&'a MemberId, u64)> {
    cfg.members
        .iter()
        // a peer that stayed ahead through every give-up round is left
        // alone until a plausible sheet of it ends the episode
        .filter_map(|m| {
            state
                .outbound
                .get(m)
                .filter(|c| c.ack_seen && !(c.ack_ahead && c.ahead_rounds >= RESEND_GIVEUP_ROUNDS))
                .map(|c| (m, c.acked_floor))
        })
        .filter(|(_, f)| envs.iter().any(|e| e.seq > *f && crate::supervisor::own_ackable(&cfg.member, e)))
        .collect()
}

/// [`owed_floors`], owned.
fn owed_now(state: &TransportState, cfg: &GroupNetConfig, envs: &[EventEnvelope]) -> Vec<(MemberId, u64)> {
    owed_floors(state, cfg, envs).into_iter().map(|(m, f)| (m.clone(), f)).collect()
}

/// Rounds a heard, owed seat's own floor must stand before status marks it.
const PIN_MARK_ROUNDS: u32 = 3;

/// The floors of the peers that ever acked.
fn acked_floors(state: &TransportState, cfg: &GroupNetConfig) -> std::collections::BTreeMap<MemberId, u64> {
    cfg.members
        .iter()
        .filter_map(|m| state.outbound.get(m).filter(|c| c.ack_seen).map(|c| (m.clone(), c.acked_floor)))
        .collect()
}

/// The floor a re-offer round rewinds to: the lowest among the peers still
/// owed an own-ackable envelope of `envs` that the round may reach (all of
/// them during the open rounds). `Ok(None)` = nobody is owed any more,
/// `Err` = a quiet round.
fn reachable_floor(
    state: &TransportState,
    cfg: &GroupNetConfig,
    envs: &[EventEnvelope],
    reach: &OutboxReach,
    open: bool,
) -> Result<Option<u64>, Quiet> {
    let owed = owed_floors(state, cfg, envs);
    if owed.is_empty() {
        return Ok(None);
    }
    if reach.locked_out {
        return Err(Quiet::LockedOut);
    }
    owed.iter()
        .filter(|(m, _)| open || !reach.silent.contains(*m))
        .map(|(_, f)| *f)
        .min()
        .map(Some)
        .ok_or(Quiet::PeersSilent)
}

/// Start a node's kind-445 group runtime.
#[allow(clippy::too_many_arguments)]
pub fn spawn_group<L, S, K>(
    channel: GroupChannel,
    mls: MlsChannel,
    cfg: GroupNetConfig,
    log: L,
    store: S,
    sink: K,
    wakeup: watch::Receiver<u64>,
    health: watch::Sender<GroupHealth>,
) -> GroupHandle
where
    L: OutboxLog,
    S: StateStore,
    K: EngineSink,
{
    // the running group's frames ask the relays to let them go after three
    // days (`docs_archive/chat/chat_threads_lifecycle.md` §8.1) - the ritual that made
    // the group publishes without a deadline, a joiner may read it late
    let channel = channel.with_group_expiry();
    let (stop, stop_rx) = watch::channel(false);
    let drain = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (log2, store2) = (log.clone(), store.clone());
    let (acks, acks_rx) = watch::channel(None);
    // the ack-wake (§3.1a): an applied claim sheet can create the outbox's
    // own-ackable tail out of thin air — a rejoiner's FIRST sheet latches
    // evidence at floor 0 — and the log-append wakeup by definition never
    // fires for it. `Notify` over a channel because it has no closed state
    // (a deaf inbox must not stop the outbox), and `notify_one` over
    // `notify_waiters` because it LATCHES: a sheet applied while the outbox
    // is mid-pass must not be missed.
    let ack_wake = std::sync::Arc::new(tokio::sync::Notify::new());
    // a THIRD task: an ack must not queue behind `publish_with_backoff`, whose
    // chain runs three attempts up to the retry cap. Head-of-line blocking the
    // guarantee's own feedback behind the traffic it is meant to prove is how
    // a stall becomes permanent.
    let ack_lost = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ack = tokio::spawn(ack_loop(
        channel.clone(),
        mls.clone(),
        acks_rx,
        ack_lost.clone(),
        stop_rx.clone(),
    ));
    // a FOURTH task, for the same reason the ack has its own: a nudge must
    // not queue behind the outbox's retry chain, and the outbox must not
    // wait for a nudge
    let (controls, controls_rx) = mpsc::channel(CONTROL_QUEUE);
    let controls_failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let poke = tokio::spawn(control_loop(
        channel.clone(),
        mls.clone(),
        controls_rx,
        controls_failed.clone(),
        stop_rx.clone(),
    ));
    // a FIFTH: a targeted resend answers in seconds, never behind the
    // outbox's pass or its hourly budget (delivery guarantee §10)
    let gaps = std::sync::Arc::new(GapAsks::default());
    let gap = tokio::spawn(gap_loop(
        channel.clone(),
        mls.clone(),
        cfg.member.clone(),
        log.clone(),
        store.clone(),
        gaps.clone(),
        stop_rx.clone(),
    ));
    let (busy_tx, busy) = watch::channel(false);
    let (reach, reach_rx) = watch::channel(OutboxReach { muted: cfg.muted, ..OutboxReach::default() });
    let sheets = Sheets::default();
    let outbox = tokio::spawn(outbox_loop(
        channel.clone(),
        mls.clone(),
        cfg.clone(),
        log,
        store,
        sink.clone(),
        wakeup,
        ack_wake.clone(),
        reach_rx,
        busy_tx,
        sheets.clone(),
        stop_rx.clone(),
        drain.clone(),
    ));
    let inbox = tokio::spawn(inbox_loop(
        channel.clone(),
        mls,
        log2,
        store2,
        cfg.member.clone(),
        cfg.joined_at,
        sink,
        health,
        ack_wake,
        sheets,
        stop_rx,
        cfg.resend_after,
        (cfg.retry_base, cfg.retry_cap),
    ));
    GroupHandle {
        stop,
        drain,
        acks,
        ack_lost,
        controls,
        bulk: std::sync::Arc::new(tokio::sync::Semaphore::new(BULK_QUEUED)),
        controls_failed,
        gaps,
        reach,
        busy,
        outbox: Some(outbox),
        inbox: Some(inbox),
        ack: Some(ack),
        poke: Some(poke),
        gap: Some(gap),
        channel,
    }
}

/// Answer gap wants, one asker per turn: a range want gets the listing of
/// this node's own seqs in the span (nothing re-published); named seqs are
/// re-published as fresh frames and answered `resent`/`gone`. Seqs never
/// offered are the outbox's and left out. Bounded per asker (frames
/// per window, per-seq refusal, listings) and in all (frames per minute).
async fn gap_loop<L: OutboxLog, S: StateStore>(
    channel: GroupChannel,
    mls: MlsChannel,
    me: MemberId,
    log: L,
    store: S,
    asks: std::sync::Arc<GapAsks>,
    mut stop: watch::Receiver<bool>,
) {
    use futures_util::stream::StreamExt;
    type Instant = tokio::time::Instant;
    // per asker: window start + frames in it, per-seq refusals, last listing
    let mut window: std::collections::HashMap<MemberId, (Instant, usize)> = std::collections::HashMap::new();
    let mut refused: std::collections::HashMap<(MemberId, u64), Instant> = std::collections::HashMap::new();
    let mut listed: std::collections::HashMap<MemberId, Instant> = std::collections::HashMap::new();
    let mut minute: (Instant, usize) = (Instant::now(), 0);
    let mut last: Option<MemberId> = None;
    loop {
        // a close awaits this task: a long queue must not hold it
        if *stop.borrow() {
            return;
        }
        let next = asks.pending.lock().ok().and_then(|mut p| {
            let key = last
                .as_ref()
                .and_then(|l| p.range::<MemberId, _>((std::ops::Bound::Excluded(l), std::ops::Bound::Unbounded)).next())
                .or_else(|| p.iter().next())
                .map(|(k, _)| k.clone())?;
            p.remove(&key).map(|a| (key, a))
        });
        let Some((to, mut ask)) = next else {
            tokio::select! {
                () = asks.wake.notified() => continue,
                _ = stop.changed() => return,
            }
        };
        last = Some(to.clone());
        let now = Instant::now();
        refused.retain(|_, t| now.duration_since(*t) < GAP_RESEND_REFUSE);
        // what was ever offered, not the rewound cursor: a round below it
        // re-offers in log order, and the asker must not wait for it
        let cursor = store.load().await.group.map_or(0, |g| g.log_seq.max(g.offered));
        if let Some((after, upto)) = ask.range.take() {
            if listed.get(&to).map_or(true, |t| now.duration_since(*t) >= GAP_LIST_EVERY) {
                listed.insert(to.clone(), now);
                let upto = upto.min(cursor).min(after.saturating_add(crate::gap::GAP_RANGE_MAX));
                if let Some(listing) = gap_listing(&log, &me, after, upto).await {
                    tracing::debug!(%to, after, through = listing.through, own = listing.own.len(), "gap_listed");
                    gap_delay(&GAP_LIST_DELAY_MS).await;
                    publish_gap_answer(&channel, &mls, crate::gap::GapAnswer::listing(me.clone(), to.clone(), listing)).await;
                }
            }
        }
        let w = window.entry(to.clone()).or_insert((now, 0));
        if now.duration_since(w.0) >= GAP_ANSWER_EVERY {
            *w = (now, 0);
        }
        if now.duration_since(minute.0) >= Duration::from_secs(60) {
            minute = (now, 0);
        }
        let room = crate::gap::GAP_MAX_SEQS
            .saturating_sub(w.1)
            .min(GAP_TURN_FRAMES)
            .min(GAP_FRAMES_PER_MIN.saturating_sub(minute.1));
        let asked: Vec<u64> = ask.reserved.iter().chain(ask.seqs.iter()).copied().collect();
        let refused_now = |s: u64| refused.contains_key(&(to.clone(), s));
        let refused_asked: Vec<u64> = asked.iter().copied().filter(|s| refused_now(*s)).collect();
        let (reserved, base, later) = ask.split(room, |s| s <= cursor && !refused_now(s));
        // cut by the turn: back into the queue behind the other askers; cut
        // by a budget: dropped, the asker asks again
        if !later.is_empty() && room == GAP_TURN_FRAMES {
            asks.requeue(&to, later);
        }
        let (serve, reads) = turn_reads(reserved, &base);
        let (found, gone) = turn_lookup(&log, &me, &serve, reads).await;
        let mut resent = Vec::new();
        let mut failed = Vec::new();
        // MLS encryption is stateful: frame in seq order, then publish
        let mut frames = Vec::with_capacity(found.len());
        for env in &found {
            let seq = env.seq;
            let Some(frame) = mls.group_frame(env) else {
                if mls.evicted() {
                    return;
                }
                failed.push(seq);
                continue;
            };
            GAP_REPUBLISHED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            w.1 += 1;
            minute.1 += 1;
            gap_delay(&GAP_RESEND_DELAY_MS).await;
            frames.push((seq, frame));
        }
        let mut published = futures_util::stream::iter(frames)
            .map(|(seq, frame)| {
                let channel = &channel;
                async move { (seq, channel.publish_frame(&frame.exporter, &frame.ciphertext).await) }
            })
            .buffer_unordered(GAP_TURN_PUBLISHES);
        while let Some((seq, outcome)) = published.next().await {
            match outcome {
                Ok((_, report)) if !report.accepted.is_empty() => {
                    // a seq no relay took stays askable
                    refused.insert((to.clone(), seq), now);
                    resent.push(seq);
                }
                Ok(_) => {
                    failed.push(seq);
                    tracing::debug!(%to, seq, "gap resend accepted by no relay");
                }
                Err(e) => {
                    failed.push(seq);
                    tracing::debug!(%to, seq, error = %e, "gap resend failed");
                }
            }
        }
        resent.sort_unstable();
        GapTurnReport::of(&asked, cursor, |s| refused_asked.contains(&s), &resent, &gone, &failed).log(&to);
        if resent.is_empty() && gone.is_empty() {
            continue;
        }
        publish_gap_answer(&channel, &mls, crate::gap::GapAnswer::new(me.clone(), to, resent, gone)).await;
    }
}

/// A range want's listing of this node's own seqs in `after..=upto`;
/// `None` when the log read failed: the asker asks again.
async fn gap_listing<L: OutboxLog>(log: &L, me: &MemberId, after: u64, upto: u64) -> Option<crate::gap::GapListing> {
    if upto <= after {
        // nothing above the asker's frontier: say so, or its open probe
        // keeps asking
        return Some(crate::gap::GapListing { after, through: after, own: Vec::new() });
    }
    let Ok(envs) = log.read_range(after + 1, upto).await else {
        tracing::debug!(after, upto, "gap_list_unread");
        return None;
    };
    let mut own: Vec<u64> = envs.iter().filter(|e| crate::supervisor::own_ackable(me, e)).map(|e| e.seq).collect();
    let through = if own.len() > crate::gap::GAP_LIST_MAX {
        own.truncate(crate::gap::GAP_LIST_MAX);
        own.last().copied().unwrap_or(upto)
    } else {
        upto
    };
    Some(crate::gap::GapListing { after, through, own })
}

/// A turn's own envelopes, in seq order, and the seqs gone. A seq no
/// successful read covered is neither: `gone` is final for the asker.
async fn turn_lookup<L: OutboxLog>(
    log: &L,
    me: &MemberId,
    serve: &[u64],
    reads: Vec<(u64, u64)>,
) -> (Vec<EventEnvelope>, Vec<u64>) {
    let (mut envs, mut read, mut unread) = (Vec::new(), Vec::new(), Vec::new());
    for (from, upto) in reads {
        match log.read_range(from, upto).await {
            Ok(got) => {
                envs.extend(got);
                read.push(from..=upto);
            }
            Err(_) => unread.push(from..=upto),
        }
    }
    if !unread.is_empty() {
        tracing::debug!(unread = ?unread, "gap_want_unread");
    }
    envs.sort_by_key(|e| e.seq);
    let (mut found, mut gone) = (Vec::new(), Vec::new());
    for &seq in serve {
        match envs.binary_search_by_key(&seq, |e| e.seq).ok().and_then(|i| envs.get(i)) {
            Some(e) if crate::supervisor::own_ackable(me, e) => found.push(e.clone()),
            _ if read.iter().any(|r| r.contains(&seq)) && !unread.iter().any(|r| r.contains(&seq)) => gone.push(seq),
            _ => {}
        }
    }
    (found, gone)
}

async fn publish_gap_answer(channel: &GroupChannel, mls: &MlsChannel, ans: crate::gap::GapAnswer) {
    let Some(frame) = mls.group_control_frame(&ans.to_frame()) else { return };
    if let Err(e) = channel.publish_frame(&frame.exporter, &frame.ciphertext).await {
        tracing::debug!(error = %e, "publishing a gap answer failed");
    }
}

/// Publish control frames (pokes, piece wants) as they are handed over.
/// One attempt each, no retry chain: a nudge that could not go out now is
/// stale by the time a retry would land, and the sender can always ask
/// again.
async fn control_loop(
    channel: GroupChannel,
    mls: MlsChannel,
    mut rx: mpsc::Receiver<Control>,
    failed: std::sync::Arc<std::sync::atomic::AtomicU64>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        // a bulk frame keeps its place until a relay took it
        let (plaintext, bulk) = tokio::select! {
            got = rx.recv() => match got {
                Some(c) => c,
                None => return, // the handle is gone
            },
            _ = stop.changed() => return,
        };
        let Some(frame) = mls.group_control_frame(&plaintext) else {
            if mls.evicted() {
                return;
            }
            failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if mls.reserve_refused() {
                continue;
            }
            tracing::error!("framing a control frame failed - skipped");
            continue;
        };
        if let Err(e) = channel.publish_frame(&frame.exporter, &frame.ciphertext).await {
            failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::warn!(error = %e, "publishing a control frame failed");
        } else if let Some(bulk) = bulk {
            let _ = bulk.taken.send(());
        }
    }
}

/// Apply one peer's claim sheet to our own outbound bookkeeping.
///
/// Two rules, and both exist because getting them wrong turns a small frame
/// into a republic-wide republish:
///
/// 1. a sheet that says nothing ABOUT US proves nothing — it must not latch
///    `ack_seen`, because a "proven" floor of zero would then make the
///    outbox rewind to the start of the log on a peer's mere silence. The
///    test of that rule is `window_for(me)`, and nothing else: a sheet that
///    DOES speak about us is evidence the peer is listening, whatever floor
///    it implies. (Requiring a non-zero floor as well is what stranded a
///    REJOINER, whose honest floor is 0 — it entered the broadcast
///    mid-stream and never saw the early events — so no rewind ever
///    republished the frames its catch-up was waiting on: §3.1a.)
/// 2. the window we receive from `from` is in OUR seq space, because it
///    describes OUR events. The window we SEND about `from` is in THEIRS.
///    The two directions are mirror images and the inversion compiles.
///
/// `Some(floor)` = the sheet was applied: the peer's floor after it (§25).
async fn apply_group_ack<L: OutboxLog, S: StateStore>(
    log: &L,
    store: &S,
    me: &MemberId,
    from: &MemberId,
    ack: &crate::group_ack::GroupAck,
) -> Option<u64> {
    let Some(window) = ack.window_for(me) else {
        return None; // silence, not a claim of zero
    };
    let held = store.load().await.outbound.get(from).copied().unwrap_or_default();
    let old = held.acked_floor;
    // only the tail from the claimed high is read: nothing there means the
    // claim is beyond our log; an unread log decides nothing
    if window.high > old {
        match log.read_from(window.high).await {
            Ok(tail) if tail.is_empty() => {
                refuse_ack_ahead(log, store, from, window.high).await;
                return None;
            }
            Ok(_) => {}
            Err(_) => {
                tracing::debug!(%from, window_high = window.high, "ack_unread");
                return None;
            }
        }
    }
    // an open episode ends only on a sheet below the stale high: one at or
    // above it may be that same stale window, now overtaken by this log
    if held.ack_ahead && held.ahead_high != 0 && window.high >= held.ahead_high {
        tracing::debug!(%from, window_high = window.high, ahead_high = held.ahead_high, "ack_ahead_held");
        return None;
    }
    let Ok(envs) = log.read_from(old.saturating_add(1)).await else {
        tracing::debug!(%from, window_high = window.high, "ack_unread");
        return None;
    };
    // only a sheet written after the one that set the floor can contradict it
    let regressing = ack.at > held.ack_at
        && (window.high < held.ack_high || (held.ack_high == 0 && window.high < old));
    if regressing {
        match rewind_regressed(log, store, me, from, ack.at, window, old).await {
            Ok(None) => {}
            Ok(Some(floor)) => return Some(floor),
            Err(_) => return None,
        }
    }
    let floor = crate::supervisor::advance_acked_floor(me, &envs, window, old);
    tracing::debug!(
        me = %me,
        %from,
        old,
        floor,
        window_high = window.high,
        "group ack applied"
    );
    // a peer that spoke about our events AND still trails our publish
    // cursor is a proven lagging LISTENER: latch the heal evidence — it
    // buys the outbox one budget-free round when the hourly allowance is
    // already burned (a recovered incarnation must not wait out the
    // refill: live incident 2026-08-09 §2). A caught-up peer's sheet
    // proves nothing to heal, and saving is conditional — most sheets in
    // steady state change nothing worth a state write.
    let mut now_floor = floor;
    store
        .update(|state| {
            let mut changed = false;
            let mut group = state.group.unwrap_or_default();
            if floor < group.log_seq && !group.heal_evidence {
                group.heal_evidence = true;
                changed = true;
            }
            state.group = Some(group);
            let cursor = state.outbound.entry(from.clone()).or_default();
            if cursor.ack_ahead {
                cursor.ack_ahead = false;
                cursor.ahead_rounds = 0;
                cursor.ahead_high = 0;
                changed = true;
            }
            // only ever forward: another sheet may have moved it meanwhile
            if floor > cursor.acked_floor {
                cursor.acked_floor = floor;
                cursor.ack_seen = true;
                cursor.ack_high = window.high;
                cursor.ack_at = cursor.ack_at.max(ack.at);
                if cursor.regressed_from != 0 && floor >= cursor.regressed_from {
                    cursor.regressed_from = 0;
                }
                changed = true;
            } else if !cursor.ack_seen {
                // no progress — but the peer is listening. Latch without
                // moving the floor; the floor stays honest (0 = nothing
                // proven) and the rewind can now reach back to what this
                // peer is actually missing.
                cursor.ack_seen = true;
                changed = true;
            }
            now_floor = cursor.acked_floor;
            changed
        })
        .await;
    Some(now_floor)
}

/// A sheet written after the one that set the floor no longer holds what
/// that one acked (the peer's window was reset, or regressed across a hard
/// stop): the floor falls to what this sheet proves, never below the log,
/// and the stall rounds re-offer the rest. `Some(floor)` = rewound; `None`
/// = no contradiction; an unread log moves nothing.
async fn rewind_regressed<L: OutboxLog, S: StateStore>(
    log: &L,
    store: &S,
    me: &MemberId,
    from: &MemberId,
    at: u64,
    window: &molt_core::AcceptedWindow,
    old: u64,
) -> Result<Option<u64>, crate::LogUnreadable> {
    // below the window the sheet reads every seq as accepted
    let base = window.high.saturating_sub(molt_core::ACCEPT_WINDOW_BITS + 1);
    let envs = log.read_range(base.saturating_add(1), old).await?;
    let Some(first) = envs.first().map(|e| e.seq) else { return Ok(None) };
    let start = base.max(first.saturating_sub(1));
    let floor = crate::supervisor::advance_acked_floor(me, &envs, window, start);
    if floor >= old {
        return Ok(None);
    }
    // positions the peer lacks that compaction already dropped: gone
    let within = (base + 1..first.min(window.high.saturating_add(1))).filter(|s| !window.is_accepted(*s)).count();
    let compacted = u64::try_from(within)
        .unwrap_or(u64::MAX)
        .saturating_add(first.saturating_sub(1).saturating_sub(window.high.max(base)));
    let mut first_episode = false;
    store
        .update(|state| {
            let cursor = state.outbound.entry(from.clone()).or_default();
            first_episode = cursor.regressed_from == 0;
            if first_episode {
                cursor.regressed_from = old;
            }
            cursor.acked_floor = floor;
            cursor.ack_seen = true;
            cursor.ack_high = window.high;
            cursor.ack_at = at;
            let mut group = state.group.unwrap_or_default();
            group.heal_evidence |= floor < group.log_seq;
            state.group = Some(group);
            true
        })
        .await;
    if first_episode {
        tracing::warn!(%from, reported = window.high, floor = old, compacted, "ack_regressed");
    } else {
        tracing::debug!(%from, reported = window.high, floor = old, rewound = floor, "ack_regressed");
    }
    Ok(Some(floor))
}

/// A sheet acking seqs above our own log: either the peer holds a previous
/// incarnation's window of this seat (it missed the restore), or this log
/// is behind what the peer really has (an older export imported). The
/// floor falls to 0 once so the stall rounds re-offer everything; after
/// [`RESEND_GIVEUP_ROUNDS`] such rounds the peer is no longer re-offered
/// to (`reachable_floor`) until a plausible sheet ends the episode. No
/// verdict while the own high cannot be read.
async fn refuse_ack_ahead<L: OutboxLog, S: StateStore>(log: &L, store: &S, from: &MemberId, window_high: u64) {
    let held = store.load().await.outbound.get(from).copied().unwrap_or_default();
    if held.ack_ahead {
        tracing::debug!(%from, window_high, "ack_ahead");
        return;
    }
    let Ok(tail) = log.read_from(held.acked_floor.saturating_add(1)).await else {
        tracing::debug!(%from, window_high, "ack_unread");
        return;
    };
    let own_high = tail.last().map_or(held.acked_floor, |e| e.seq);
    store
        .update(|state| {
            let cursor = state.outbound.entry(from.clone()).or_default();
            cursor.ack_ahead = true;
            cursor.ahead_rounds = 0;
            cursor.ahead_high = window_high;
            cursor.acked_floor = 0;
            cursor.ack_seen = true;
            let mut group = state.group.unwrap_or_default();
            group.heal_evidence |= group.log_seq > 0;
            state.group = Some(group);
            true
        })
        .await;
    tracing::warn!(%from, window_high, own_high, "ack_ahead");
}

type QueuedAck = (crate::group_ack::GroupAck, crate::GroupBranch);

/// Publish claim sheets as they are handed over.
async fn ack_loop(
    channel: GroupChannel,
    mls: MlsChannel,
    mut rx: watch::Receiver<Option<QueuedAck>>,
    lost: std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut stop: watch::Receiver<bool>,
) {
    // a sheet no relay took: the SAME bytes until it says something new, or
    // every try would spend an own generation
    let mut kept: Option<(QueuedAck, crate::supervisor::GroupFrame)> = None;
    loop {
        tokio::select! {
            r = rx.changed() => {
                if r.is_err() {
                    return;
                }
            }
            _ = stop.changed() => return,
        }
        let Some((ack, on)) = rx.borrow_and_update().clone() else {
            continue;
        };
        let again = kept.take().filter(|((was, at), _)| *at == on && was.says_the_same(&ack) && mls.stands_on(on));
        let framed = again.map(|(_, frame)| frame).or_else(|| mls.group_control_frame_on(&ack.to_frame(), on));
        let Some(frame) = framed else {
            if mls.evicted() {
                return;
            }
            lost.store(true, std::sync::atomic::Ordering::SeqCst);
            if mls.reserve_refused() || !mls.stands_on(on) {
                continue;
            }
            tracing::error!("framing a group ack failed — skipped");
            continue;
        };
        // ONE publish, no retry chain: the sheet is full state, and the
        // engine queues the next one, by then maybe a newer
        if let Err(e) = channel.publish_frame(&frame.exporter, &frame.ciphertext).await {
            kept = Some(((ack, on), frame));
            lost.store(true, std::sync::atomic::Ordering::SeqCst);
            tracing::warn!(error = %e, "publishing a group ack failed");
        }
    }
}

/// Why a frame did not go out.
#[derive(Debug)]
enum PublishStall {
    /// Every attempt failed, but the cause can clear by itself — a relay is
    /// down, a dial timed out, the pool is momentarily empty. Retrying is
    /// the right answer, and the outbox holds its cursor meanwhile.
    Transient,
    /// The frame can **never** be published as it stands: it was refused
    /// locally, before any relay was contacted, by a check whose verdict does
    /// not depend on anything outside this process. Retrying is futile by
    /// construction, so the honest move is to report the real reason at once.
    Permanent(String),
    /// The runtime was told to stop.
    Stopped,
}

/// Is this refusal one that retrying cannot change?
///
/// [`NetError::Framing`] is documented as "always a local bug, never a remote
/// condition" — the over-budget publish gate raises it, and so does a
/// malformed `h` tag. [`NetError::Crypto`] (sealing, signing) is local for
/// the same reason. Everything else describes the world outside this process
/// and may well look different in a second.
pub(crate) fn permanent_refusal(e: &crate::NetError) -> Option<String> {
    match e {
        crate::NetError::Framing(_) | crate::NetError::Crypto(_) => Some(e.to_string()),
        _ => None,
    }
}

/// A sink call that gives way to the stop: a closing engine awaits the
/// outbox and answers no command until it has ended.
async fn tell(stop: &watch::Receiver<bool>, call: impl std::future::Future<Output = ()>) {
    let mut stop = stop.clone();
    tokio::select! {
        () = call => {}
        _ = stop.wait_for(|s| *s) => {}
    }
}

/// Why one publish found no taker.
#[derive(Debug)]
enum Refused {
    /// Every relay answered, none accepted.
    None,
    Error(crate::NetError),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::None => f.write_str("no relay accepted"),
            Refused::Error(e) => write!(f, "{e}"),
        }
    }
}

/// One publish of `frame` to every relay, each bounded by the transport's
/// connect and publish timeouts.
async fn publish_once(channel: &GroupChannel, frame: &crate::supervisor::GroupFrame) -> Result<(), Refused> {
    let published = match frame.stamp {
        // a commit rides its ORIGINAL stamp on every resend (M8)
        Some(at) => channel.publish_frame_at(&frame.exporter, &frame.ciphertext, at).await,
        None => channel.publish_frame(&frame.exporter, &frame.ciphertext).await,
    };
    match published {
        Ok((_stamp, report)) if !report.accepted.is_empty() => Ok(()),
        Ok(_) => Err(Refused::None),
        Err(e) => Err(Refused::Error(e)),
    }
}

/// Publish one framed envelope, retrying a relay-side refusal on a backoff.
async fn publish_with_backoff(
    channel: &GroupChannel,
    frame: &crate::supervisor::GroupFrame,
    cfg: &GroupNetConfig,
    stop: &mut watch::Receiver<bool>,
) -> Result<(), PublishStall> {
    let mut delay = cfg.retry_base;
    for attempt in 1..=PUBLISH_ATTEMPTS {
        // the SAME bytes across relay retries inside one attempt chain: a relay
        // NAK is not a peer rejection, and re-encrypting would burn a ratchet
        // generation for nothing. A REWIND re-frames instead (N5.3).
        match publish_once(channel, frame).await {
            Ok(()) => return Ok(()),
            Err(Refused::None) => {
                tracing::warn!("no relay accepted a group frame — retrying");
            }
            Err(Refused::Error(e)) => {
                if let Some(why) = permanent_refusal(&e) {
                    // no backoff: this answer is the same in a second and in
                    // an hour, and the delay only postpones the diagnosis
                    return Err(PublishStall::Permanent(why));
                }
                tracing::warn!(error = %e, "publishing a group frame failed");
            }
        }
        // the delay separates attempts — none after the last one
        if attempt == PUBLISH_ATTEMPTS {
            break;
        }
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            _ = stop.changed() => return Err(PublishStall::Stopped),
        }
        delay = (delay * 2).min(cfg.retry_cap);
    }
    Err(PublishStall::Transient)
}

/// Advance the persisted broadcast cursor to `published_through` (never
/// backwards, never when nothing went out).
async fn persist_cursor<S: StateStore>(store: &S, start: u64, published_through: u64) {
    if published_through <= start {
        return;
    }
    store
        .update(|state| {
            let mut cur = state.group.unwrap_or_default();
            if published_through > cur.log_seq {
                cur.log_seq = published_through;
                cur.offered = cur.offered.max(published_through);
                state.group = Some(cur);
                true
            } else {
                false
            }
        })
        .await;
}

/// The stall clock's verdict on one fired round.
#[derive(Debug)]
enum StallRound {
    /// No floor is proven any more — nothing to re-offer.
    NoFloor,
    /// The hourly budget is spent and no heal evidence buys a round; the
    /// floor and the peers owed the tail.
    Spent(u64, Vec<MemberId>),
    /// Nobody owed the tail can be reached.
    Quiet(Quiet),
    /// A round was granted (`heal` = the evidence-driven one) and the
    /// cursor rewound to the floor.
    Granted { floor: u64, heal: bool },
}

/// Decide one stall round on `state`: the floor it rewinds to and the
/// budget it spends - and count it against every ack-ahead peer.
fn plan_round(
    state: &mut TransportState,
    cfg: &GroupNetConfig,
    envs: &[EventEnvelope],
    reach: &OutboxReach,
    open: bool,
    now: u64,
) -> StallRound {
    let f = match reachable_floor(state, cfg, envs, reach, open) {
        Ok(Some(f)) => f,
        Ok(None) => return StallRound::NoFloor,
        Err(q) => return StallRound::Quiet(q),
    };
    let mut cur = state.group.unwrap_or_default();
    let heal = if consume_resend_round(&mut cur, now) {
        false
    } else if consume_heal_round(&mut cur, now) {
        // spent — but fresh evidence of a lagging listener (a claim sheet
        // since the last round) buys the one heal round
        true
    } else {
        let cursor = cur.log_seq;
        let owed = cfg
            .members
            .iter()
            .filter(|m| state.outbound.get(*m).is_some_and(|c| c.ack_seen && c.acked_floor < cursor))
            .cloned()
            .collect();
        return StallRound::Spent(f, owed);
    };
    state.group = Some(cur); // the consumed budget
    for c in state.outbound.values_mut().filter(|c| c.ack_ahead) {
        c.ahead_rounds = c.ahead_rounds.saturating_add(1);
    }
    rewind_group_to(state, f);
    StallRound::Granted { floor: f, heal }
}

/// A doubling delay: starts at [`RESEND_AFTER_SECS`], doubles per
/// escalation, capped at [`RESEND_MAX_BACKOFF_SECS`]; a reset returns it to
/// the start. Pure — the loop owns the clocks. Two live in the outbox, and
/// they are deliberately separate (review M6): the held-frame retry and the
/// stall clock must not inflate or reset each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Backoff {
    cur: Duration,
    first: Duration,
    cap: Duration,
}

impl Backoff {
    const fn new() -> Backoff {
        Backoff::with(Duration::from_secs(RESEND_AFTER_SECS), Duration::from_secs(RESEND_MAX_BACKOFF_SECS))
    }

    const fn with(first: Duration, cap: Duration) -> Backoff {
        Backoff { cur: first, first, cap }
    }

    fn reset(&mut self) {
        self.cur = self.first;
    }

    /// Double toward the ceiling; returns the new delay in seconds.
    fn escalate(&mut self) -> u64 {
        self.cur = self.cur.saturating_mul(2).min(self.cap);
        self.secs()
    }

    fn secs(&self) -> u64 {
        self.cur.as_secs()
    }

    fn delay(&self) -> Duration {
        self.cur
    }
}

/// The outbox's held-frame state: a publish chain that ran dry holds the
/// cursor at the failed envelope. `reported` = the surface was told
/// (`send_failed`), and the engine lifts that flag on `send_ok` and on
/// nothing else, so the first success afterwards owes it (field
/// 2026-08-24: "Reconnecting… no relay accepted the frame" long after the
/// relays were back). `permanent` = a local, deterministic refusal: reported
/// like an outage but never retried on the timer (the answer is the same
/// in an hour, and every retry re-frames the envelope — a ratchet
/// generation per try). Its own escalation, not the stall clock's (M6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeldFrame {
    reported: bool,
    permanent: bool,
    backoff: Backoff,
    /// The own log could not be read (and the surface was told).
    unreadable: bool,
}

impl HeldFrame {
    const fn new() -> HeldFrame {
        HeldFrame {
            reported: false,
            permanent: false,
            backoff: Backoff::new(),
            unreadable: false,
        }
    }

    /// A publish went through: the hold is over. `true` when the surface
    /// is owed a `send_ok` (a failure had been reported).
    fn published(&mut self) -> bool {
        let owed = self.reported;
        self.reported = false;
        self.permanent = false;
        self.backoff.reset();
        owed
    }

    /// A publish chain ran dry (and the surface was told).
    fn failed(&mut self, permanent: bool) {
        self.reported = true;
        self.permanent = permanent;
    }

    /// The own log read failed: the cursor stays, and the surface hears it
    /// once per episode.
    async fn log_unreadable<K: EngineSink>(&mut self, cfg: &GroupNetConfig, sink: &K, stop: &watch::Receiver<bool>) -> PassOutcome {
        if !std::mem::replace(&mut self.unreadable, true) {
            tracing::warn!(me = %cfg.member, "outbox=log_unreadable");
            tell(stop, sink.send_failed(&cfg.member, OWN_LOG_UNREADABLE)).await;
        }
        PassOutcome::ReadFailed
    }

    /// The own log read again: the report is cleared.
    async fn log_readable<K: EngineSink>(&mut self, cfg: &GroupNetConfig, sink: &K, stop: &watch::Receiver<bool>) {
        if std::mem::take(&mut self.unreadable) {
            tracing::info!(me = %cfg.member, "outbox=log_readable");
            tell(stop, sink.send_ok(&cfg.member)).await;
        }
    }

    /// Is the held-frame timer armed? Only for a reported TRANSIENT hold.
    fn retry_armed(&self) -> bool {
        self.reported && !self.permanent
    }

    /// The timer's delay, capped at the retry ceiling so a relay outage is
    /// re-tried at least every `retry_cap`.
    fn retry_in(&self, retry_cap: Duration) -> Duration {
        self.backoff.delay().min(retry_cap)
    }
}

/// The stall clock: when the proven floor last moved and how hard the
/// outbox is backing off. ANCHORED (`since`), not recomputed per iteration:
/// traffic must not starve the timer — a chatty republic would otherwise
/// never resend.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StallClock {
    last_floor: Option<u64>,
    backoff: Backoff,
    rounds_without_progress: u32,
    /// The stall was reported on the health surface (G4).
    reported: bool,
    since: Option<tokio::time::Instant>,
    /// Rounds that went out since this runtime started.
    granted: u32,
    /// The last round was skipped: nobody owed can be reached.
    quiet: Option<Quiet>,
    /// The owed seats last reported with a spent budget.
    spent_told: Vec<MemberId>,
    /// A spent budget holds the tail (logged on its edges only).
    holding: bool,
    /// The seats the loud warning currently names.
    blamed: Vec<MemberId>,
    /// Where the last granted round's walk ends, and when it was granted.
    round_end: Option<u64>,
    round_at: Option<tokio::time::Instant>,
    /// Per heard owed seat: its floor at the last round and how many
    /// rounds in a row it stood there.
    stood: std::collections::BTreeMap<MemberId, (u64, u32)>,
}

/// Why a round was skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quiet {
    /// Every peer still owed the tail is silent.
    PeersSilent,
    /// This seat concluded it is locked out.
    LockedOut,
}

impl Quiet {
    fn reason(self) -> &'static str {
        match self {
            Quiet::PeersSilent => "peers_silent",
            Quiet::LockedOut => "locked_out",
        }
    }
}

impl StallClock {
    #[cfg(test)]
    const fn new() -> StallClock {
        StallClock::with(Backoff::new())
    }

    const fn with(backoff: Backoff) -> StallClock {
        StallClock {
            last_floor: None,
            backoff,
            rounds_without_progress: 0,
            reported: false,
            since: None,
            granted: 0,
            quiet: None,
            spent_told: Vec::new(),
            holding: false,
            blamed: Vec::new(),
            round_end: None,
            round_at: None,
            stood: std::collections::BTreeMap::new(),
        }
    }

    /// The republic's proven floor after a pass. `None < Some(_)` for
    /// Options, which is what is wanted: the first real floor de-escalates
    /// from "nothing proven", and a floor that REGRESSES (a peer whose
    /// window persistence lost a beat) does not — the guarantee only ever
    /// counts forward progress as progress. A floor short of the last
    /// round's end is that round still being acknowledged: the ladder
    /// keeps its step and restarts its wait from `now`; only a floor past
    /// the end resets it. Returns `true` when a reported stall must now be
    /// cleared on the surface.
    fn observe_floor(&mut self, floor: Option<u64>, now: tokio::time::Instant) -> bool {
        if floor <= self.last_floor {
            return false;
        }
        self.last_floor = floor;
        if self.round_end.is_some_and(|end| floor < Some(end)) {
            // at most one extra step per round, and never past the ceiling
            if let (Some(_), Some(round_at)) = (self.since, self.round_at) {
                let step = self.backoff.delay();
                let extra = step.min(self.backoff.cap.saturating_sub(step));
                self.since = Some(now.min(round_at + extra));
            }
        } else {
            self.round_end = None;
            self.backoff.reset();
        }
        self.rounds_without_progress = 0;
        std::mem::take(&mut self.reported)
    }

    /// A granted round re-offers up to `end`.
    fn walked_to(&mut self, end: u64, now: tokio::time::Instant) {
        self.round_end = Some(end);
        self.round_at = Some(now);
    }

    fn disarm(&mut self) {
        self.since = None;
    }

    fn armed(&self) -> bool {
        self.since.is_some()
    }

    /// Keep (or set) the anchor and return the deadline it implies.
    fn deadline(&mut self, now: tokio::time::Instant) -> tokio::time::Instant {
        *self.since.get_or_insert(now) + self.backoff.delay()
    }

    /// Escalate and re-anchor at `now` — after a spent OR a granted round
    /// (a stale anchor past its deadline would fire on every iteration: a
    /// hot loop of loads, log reads and warnings for the rest of the hour).
    fn escalate(&mut self, now: tokio::time::Instant) {
        self.backoff.escalate();
        self.since = Some(now);
    }

    /// A round fired: count, per heard owed seat, the rounds its own floor
    /// stood. A silent seat, a moved floor or a paid-off tail start over.
    fn observe_stand(&mut self, owed: Vec<(MemberId, u64)>, reach: &OutboxReach) {
        let stood = std::mem::take(&mut self.stood);
        if reach.locked_out {
            return;
        }
        self.stood = owed
            .into_iter()
            .filter(|(m, _)| !reach.silent.contains(m))
            .map(|(m, f)| {
                let n = stood.get(&m).filter(|(was, _)| *was == f).map_or(1, |(_, n)| n.saturating_add(1));
                (m, (f, n))
            })
            .collect();
    }

    /// The heard seats still owed at the floor that stood `rounds` rounds.
    fn pinning(
        &self,
        state: &TransportState,
        cfg: &GroupNetConfig,
        envs: &[EventEnvelope],
        reach: &OutboxReach,
        rounds: u32,
    ) -> Vec<MemberId> {
        if reach.locked_out {
            return Vec::new();
        }
        owed_floors(state, cfg, envs)
            .into_iter()
            .filter(|(m, f)| {
                !reach.silent.contains(*m) && self.stood.get(*m).is_some_and(|(was, n)| was == f && *n >= rounds)
            })
            .map(|(m, _)| m.clone())
            .collect()
    }

    /// A granted round is one more without progress. `true` exactly once:
    /// when the give-up count is reached and the stall is not yet reported
    /// (loud, honest, and NOT a stop — the resends keep trying at the cap).
    fn round_granted(&mut self) -> bool {
        self.rounds_without_progress = self.rounds_without_progress.saturating_add(1);
        if self.rounds_without_progress >= RESEND_GIVEUP_ROUNDS && !self.reported {
            self.reported = true;
            return true;
        }
        false
    }
}

/// What the outbox does after a publish pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// Nothing to re-offer: sleep on a wakeup, a claim sheet, a stop, or the
    /// held-frame timer.
    Idle,
    /// An own-ackable tail sits above a proven floor: run the stall clock.
    Stall,
}

/// The stall decision. Resend ONLY when somebody has proven something AND
/// we have an own ackable envelope above that floor (`tail`) — and never on
/// a PERMANENT hold, even above a proven floor: the stall clock would
/// otherwise rewind and re-fail it every round (a resend round and a
/// ratchet generation per frame, for nothing); it waits for an append.
fn stall_decision(tail: bool, held: &HeldFrame) -> Action {
    if !tail || held.permanent {
        Action::Idle
    } else {
        Action::Stall
    }
}

/// How one publish pass ended.
#[derive(Debug)]
enum PassOutcome {
    /// Every own envelope of the batch went out (or was skipped as
    /// unframeable); the cursor advanced past the batch.
    Done,
    /// A publish chain ran dry: the cursor holds at the failed envelope,
    /// the surface was told.
    Held,
    /// The runtime was told to stop; what went out before is persisted.
    Stopped,
    /// The log read failed or came back short of the walk's end: retried
    /// on the held-frame timer, no round spent.
    ReadFailed,
}

/// One publish pass: read the log from the broadcast cursor, MLS-frame and
/// publish every own envelope, persist the cursor. A rewound cursor walks
/// the re-offers in log order, and before each one up to
/// [`FRESH_RUN_MAX`] never-offered envelopes go out (delivery guarantee
/// §18).
///
/// NO rewind here. It sat at the loop top through N5.2, where it was inert
/// because nothing ever acked — N5.3's acks made it live, and a rewind on
/// every wakeup re-publishes the whole unacked tail on every appended
/// envelope, with the hourly budget gating only the persisted write
/// downstream. The budget must ration the PUBLISH, so the rewind happens
/// exactly once per granted round, in the stall clock.
#[allow(clippy::too_many_arguments)]
async fn publish_pass<L, S, K>(
    channel: &GroupChannel,
    mls: &MlsChannel,
    cfg: &GroupNetConfig,
    log: &L,
    store: &S,
    sink: &K,
    held: &mut HeldFrame,
    busy: &watch::Sender<bool>,
    wakeup: &mut watch::Receiver<u64>,
    round: &mut Round,
    reach: &watch::Receiver<OutboxReach>,
    stop: &mut watch::Receiver<bool>,
) -> PassOutcome
where
    L: OutboxLog,
    S: StateStore,
    K: EngineSink,
{
    let state = store.load().await;
    let cur = state.group.unwrap_or_default();
    let start = cur.log_seq;
    let offered = cur.offered.max(start);
    let batch = match log.read_from(start + 1).await {
        Ok(batch) => batch,
        Err(_) => return held.log_unreadable(cfg, sink, stop).await,
    };
    held.log_readable(cfg, sink, stop).await;
    // the flag the file trickle yields to: own envelopes never offered
    // before are going out - a re-offer is background (F2) - lowered at
    // every exit
    let first_offers = |batch: &[EventEnvelope], above: u64| batch.iter().any(|e| e.by == cfg.member && e.seq > above);
    let outcome = if start == offered {
        let _ = busy.send_replace(first_offers(&batch, offered));
        let mut through = start;
        let done = publish_batch(channel, mls, cfg, store, sink, held, stop, start, offered, u64::MAX, batch, &mut through, None::<&mut Fresh<'_, L>>, None).await;
        if matches!(done, PassOutcome::Done) {
            round.walked();
        }
        done
    } else if batch.is_empty() {
        // the log ends below what was offered: nothing walked, nothing moves
        tracing::warn!(me = %cfg.member, from = start + 1, offered, "outbox=read_empty");
        PassOutcome::ReadFailed
    } else {
        // what this round already offered first is not re-offered in it
        let since = *round.from.get_or_insert(offered);
        let (tail, above): (Vec<_>, Vec<_>) = batch.into_iter().partition(|e| e.seq <= offered);
        let reached = !above.is_empty() || tail.last().is_some_and(|e| e.seq >= offered);
        let _ = busy.send_replace(false);
        let mut fresh = Fresh {
            log,
            wakeup,
            busy,
            queue: above.into(),
            through: offered,
            blocked: false,
            woken: false,
            ahead: 0,
            reach: reach.clone(),
        };
        let mut through = start;
        match publish_batch(channel, mls, cfg, store, sink, held, stop, start, offered, since, tail, &mut through, Some(&mut fresh), Some(&*round))
            .await
        {
            // a short read: the tail was not walked to its end
            PassOutcome::Done if !reached => PassOutcome::ReadFailed,
            PassOutcome::Done => {
                // the tail is through: everything up to the fresh mark was
                // offered, and what is left goes in log order
                let from = fresh.through;
                persist_cursor(store, start, from).await;
                let Ok(rest) = log.read_from(from + 1).await else {
                    return held.log_unreadable(cfg, sink, stop).await;
                };
                let _ = busy.send_replace(first_offers(&rest, from));
                let mut through = from;
                let done = publish_batch(channel, mls, cfg, store, sink, held, stop, from, from, u64::MAX, rest, &mut through, None::<&mut Fresh<'_, L>>, None).await;
                if matches!(done, PassOutcome::Done) {
                    round.walked();
                }
                done
            }
            // what the run queued off a wakeup is still owed a pass
            other => {
                if fresh.woken {
                    fresh.wakeup.mark_changed();
                }
                other
            }
        }
    };
    let _ = busy.send_replace(false);
    outcome
}

/// A rewound pass publishes at most this many never-offered envelopes
/// before each re-offer: a fresh frame waits for at most one re-offer, and
/// any stream of fresh frames leaves the tail one re-offer per run.
const FRESH_RUN_MAX: usize = 32;

/// A fresh envelope goes ahead of the walk only this far above the lowest
/// floor of a peer on an older build: such a receiver's frontier is at
/// least its floor, so it never accepts a seq a window above a hole it
/// still misses (its window reads everything below
/// `high - ACCEPT_WINDOW_BITS` as accepted, and its ack sheet says so).
pub const FRESH_AHEAD_MAX: u64 = molt_core::ACCEPT_WINDOW_BITS * 5 / 8;

/// Test seam: `true` = no bound at all (every receiver treated as safe).
static FRESH_AHEAD_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Test seam: switch the fresh-frame bound off for every runtime.
#[doc(hidden)]
pub fn __set_fresh_ahead_off(off: bool) {
    FRESH_AHEAD_OFF.store(off, std::sync::atomic::Ordering::SeqCst);
}

/// The highest fresh seq that may go ahead of the walk: the lowest floor
/// among the peers not known safe, plus [`FRESH_AHEAD_MAX`]. A peer that
/// never acked counts at 0.
fn fresh_bound(state: &TransportState, cfg: &GroupNetConfig, safe: &std::collections::BTreeSet<MemberId>) -> u64 {
    if FRESH_AHEAD_OFF.load(std::sync::atomic::Ordering::SeqCst) {
        return u64::MAX;
    }
    cfg.members
        .iter()
        .filter(|m| !safe.contains(*m))
        .map(|m| state.outbound.get(m).filter(|c| c.ack_seen).map_or(0, |c| c.acked_floor))
        .min()
        .map_or(u64::MAX, |f| f.saturating_add(FRESH_AHEAD_MAX))
}

/// Test seam for [`FRESH_RUN_MAX`] (`usize::MAX` = production; `0` = the
/// tail-first order before §18).
static FRESH_RUN_SEAM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

/// Test seam: how many fresh envelopes a rewound pass puts before each re-offer.
#[doc(hidden)]
pub fn __set_fresh_run_max(n: Option<usize>) {
    FRESH_RUN_SEAM.store(n.unwrap_or(usize::MAX), std::sync::atomic::Ordering::SeqCst);
}

fn fresh_run_max() -> usize {
    match FRESH_RUN_SEAM.load(std::sync::atomic::Ordering::SeqCst) {
        usize::MAX => FRESH_RUN_MAX,
        n => n,
    }
}

/// The never-offered envelopes of a rewound pass, published ahead of the
/// re-offers.
struct Fresh<'a, L> {
    log: &'a L,
    wakeup: &'a mut watch::Receiver<u64>,
    busy: &'a watch::Sender<bool>,
    queue: std::collections::VecDeque<EventEnvelope>,
    /// Every envelope at or below it was offered at least once.
    through: u64,
    /// A first offer failed: the rest of them follow the tail in log order.
    blocked: bool,
    /// A wakeup was consumed here.
    woken: bool,
    /// Fresh seqs up to here may go ahead (from the floor last read).
    ahead: u64,
    /// Which peers do not bound fresh frames.
    reach: watch::Receiver<OutboxReach>,
}

impl<L: OutboxLog> Fresh<'_, L> {
    /// Publish up to [`FRESH_RUN_MAX`] of them, after reading what was
    /// recorded since; `Err` ends the pass. A failed publish is not reported
    /// here: the same envelope is published again after the tail, and that
    /// attempt reports.
    #[allow(clippy::too_many_arguments)]
    async fn run<S: StateStore, K: EngineSink>(
        &mut self,
        channel: &GroupChannel,
        mls: &MlsChannel,
        cfg: &GroupNetConfig,
        store: &S,
        sink: &K,
        held: &mut HeldFrame,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<(), PassOutcome> {
        if self.blocked {
            return Ok(());
        }
        if self.wakeup.has_changed().unwrap_or(false) {
            self.wakeup.borrow_and_update();
            self.woken = true;
            let from = self.queue.back().map_or(self.through, |e| e.seq) + 1;
            // unread: the walk's end reads it again
            if let Ok(more) = self.log.read_from(from).await {
                self.queue.extend(more);
            }
        }
        let (mut sent, mut saved) = (0usize, self.through);
        let max = fresh_run_max();
        let learned = self.reach.has_changed().unwrap_or(false);
        if learned || self.queue.front().is_some_and(|e| e.seq > self.ahead) {
            let safe = self.reach.borrow_and_update().fresh_safe.clone();
            self.ahead = fresh_bound(&store.load().await, cfg, &safe);
        }
        while sent < max {
            if !self.queue.front().is_some_and(|e| e.seq <= self.ahead) {
                break;
            }
            let Some(env) = self.queue.pop_front() else { break };
            if env.by != cfg.member {
                self.through = env.seq;
                continue;
            }
            if *stop.borrow() {
                self.queue.push_front(env);
                persist_offered(store, self.through).await;
                return Err(PassOutcome::Stopped);
            }
            let _ = self.busy.send_replace(true);
            match publish_one(channel, mls, cfg, sink, held, stop, &env).await {
                Ok(published) => {
                    sent += usize::from(published);
                    self.through = env.seq;
                    if self.through - saved >= CURSOR_SAVE_EVERY {
                        persist_offered(store, self.through).await;
                        saved = self.through;
                    }
                }
                Err(OneFail::Evicted | OneFail::Stopped) => {
                    persist_offered(store, self.through).await;
                    return Err(PassOutcome::Stopped);
                }
                Err(OneFail::Reserve | OneFail::Stall(_)) => {
                    self.queue.push_front(env);
                    self.blocked = true;
                    break;
                }
            }
        }
        if self.through > saved {
            persist_offered(store, self.through).await;
        }
        let _ = self.busy.send_replace(false);
        Ok(())
    }
}

/// Why one envelope did not go out.
enum OneFail {
    Evicted,
    /// The disk refused the generation's reservation.
    Reserve,
    Stopped,
    Stall(PublishStall),
}

/// Frame and publish one own envelope. `Ok(false)` = a local framing error,
/// skipped (it is not resendable).
async fn publish_one<K: EngineSink>(
    channel: &GroupChannel,
    mls: &MlsChannel,
    cfg: &GroupNetConfig,
    sink: &K,
    held: &mut HeldFrame,
    stop: &mut watch::Receiver<bool>,
    env: &EventEnvelope,
) -> Result<bool, OneFail> {
    let Some(frame) = mls.group_frame(env) else {
        // evicted: nothing this node frames can be read; hold the cursor
        if mls.evicted() {
            return Err(OneFail::Evicted);
        }
        if mls.reserve_refused() {
            return Err(OneFail::Reserve);
        }
        tracing::error!(seq = env.seq, "MLS-framing a group frame failed — skipped");
        return Ok(false);
    };
    outbox_seam_delay(&cfg.member).await;
    match publish_with_backoff(channel, &frame, cfg, stop).await {
        Ok(()) => {
            tracing::debug!(me = %cfg.member, seq = env.seq, "group frame published");
            count_published(&cfg.member);
            if held.published() {
                // the backoff exit — the channel publishes again
                tell(stop, sink.send_ok(&cfg.member)).await;
            }
            Ok(true)
        }
        Err(PublishStall::Stopped) => Err(OneFail::Stopped),
        Err(stall) => Err(OneFail::Stall(stall)),
    }
}

/// The body of [`publish_pass`]: every own envelope of `batch` in order,
/// each re-offer after a run of `fresh` ones.
#[allow(clippy::too_many_arguments)]
async fn publish_batch<L, S, K>(
    channel: &GroupChannel,
    mls: &MlsChannel,
    cfg: &GroupNetConfig,
    store: &S,
    sink: &K,
    held: &mut HeldFrame,
    stop: &mut watch::Receiver<bool>,
    start: u64,
    offered: u64,
    reoffer_through: u64,
    batch: Vec<EventEnvelope>,
    published_through: &mut u64,
    mut fresh: Option<&mut Fresh<'_, L>>,
    round: Option<&Round>,
) -> PassOutcome
where
    L: OutboxLog,
    S: StateStore,
    K: EngineSink,
{
    let mut saved = start;
    let mut since_save = 0u64;
    for env in batch {
        // a stop ends the round between envelopes: the close must not wait
        // for a backlog (§12)
        if *stop.borrow() {
            persist_cursor(store, start, *published_through).await;
            return PassOutcome::Stopped;
        }
        // AUTHOR, not `crosses_wire` — the same filter the queue outbox
        // uses. It matters more than it looks: the genesis `Founded` is
        // self-authored on every node, so seq 1 must ride the wire or the
        // receiver never accepts it and every later own event parks on
        // `prev_seq = 1` until the give-up timer.
        if env.by != cfg.member
            || resend_skips(&env, offered)
            || env.seq > reoffer_through
            || (env.seq <= offered && round.is_some_and(|r| !r.re_offers(env.seq)))
        {
            *published_through = env.seq;
            continue;
        }
        if let Some(f) = fresh.as_deref_mut() {
            if let Err(out) = f.run(channel, mls, cfg, store, sink, held, stop).await {
                persist_cursor(store, start, *published_through).await;
                return out;
            }
        }
        match publish_one(channel, mls, cfg, sink, held, stop, &env).await {
            Ok(published) => {
                *published_through = env.seq;
                since_save += u64::from(published);
                if since_save >= CURSOR_SAVE_EVERY {
                    persist_cursor(store, saved, *published_through).await;
                    saved = *published_through;
                    since_save = 0;
                }
            }
            Err(OneFail::Evicted | OneFail::Stopped) => {
                // drain, don't discard: the frames that went out before the
                // stop stay published (review M9)
                persist_cursor(store, start, *published_through).await;
                return PassOutcome::Stopped;
            }
            // the disk refused the generation's reservation: hold, retry
            Err(OneFail::Reserve) => {
                held.failed(false);
                persist_cursor(store, start, *published_through).await;
                return PassOutcome::Held;
            }
            // hold the cursor exactly here in EVERY failure case: nothing
            // recovers a skipped envelope, so advancing past an
            // unpublished one would lose it permanently. What differs is
            // only what the operator is told.
            Err(OneFail::Stall(stall)) => {
                let permanent = matches!(stall, PublishStall::Permanent(_));
                let reason = match stall {
                    // a wedge, not an outage: the node writes nothing more
                    // until this envelope can go out, across restarts.
                    // Loud, and naming the real cause — the propose-time
                    // size gate (`molt-engine/proposals.rs`) is what keeps
                    // this unreachable in the first place
                    PublishStall::Permanent(why) => {
                        tracing::error!(
                            seq = env.seq,
                            reason = %why,
                            "a group frame can never be published — the outbox holds here"
                        );
                        why
                    }
                    _ => "no relay accepted the frame".to_string(),
                };
                tell(stop, sink.send_failed(&cfg.member, &reason)).await;
                held.failed(permanent);
                persist_cursor(store, start, *published_through).await;
                return PassOutcome::Held;
            }
        }
    }
    persist_cursor(store, start, *published_through).await;
    PassOutcome::Done
}

/// Read the log from the broadcast cursor and publish this node's own
/// events; between passes, run the stall clock over the proven floor
/// (delivery guarantee §4.4) and the held-frame timer.
#[allow(clippy::too_many_arguments)]
async fn outbox_loop<L, S, K>(
    channel: GroupChannel,
    mls: MlsChannel,
    cfg: GroupNetConfig,
    log: L,
    store: S,
    sink: K,
    wakeup: watch::Receiver<u64>,
    ack_wake: std::sync::Arc<tokio::sync::Notify>,
    reach: watch::Receiver<OutboxReach>,
    busy: watch::Sender<bool>,
    sheets: Sheets,
    stop: watch::Receiver<bool>,
    drain: std::sync::Arc<std::sync::atomic::AtomicBool>,
) where
    L: OutboxLog,
    S: StateStore,
    K: EngineSink,
{
    let stopped = outbox_passes(&channel, &mls, &cfg, &log, &store, &sink, wakeup, ack_wake, reach, &busy, sheets, stop).await;
    if stopped && drain.load(std::sync::atomic::Ordering::SeqCst) {
        final_pass(&channel, &mls, &cfg, &log, &store).await;
    }
}

/// The close's last pass (delivery guarantee §12): the own envelopes above
/// the cursor that no round ever offered, at most
/// [`CLOSE_FIRST_OFFERS_MAX`] of them, each to every relay once; it ends at
/// the first one no relay took. A resend round's remainder is not
/// re-offered here: it is owed from the saved cursor at the next start. No
/// sink call: the engine awaits this task and answers nothing meanwhile.
async fn final_pass<L: OutboxLog, S: StateStore>(
    channel: &GroupChannel,
    mls: &MlsChannel,
    cfg: &GroupNetConfig,
    log: &L,
    store: &S,
) {
    if mls.evicted() {
        return;
    }
    let cur = store.load().await.group.unwrap_or_default();
    let start = cur.log_seq;
    let offered = cur.offered.max(start);
    // the cursor moves only while nothing owed lies behind it
    let mut through = start;
    let mut contiguous = true;
    let (mut sent, mut left) = (0u64, 0u64);
    let mut held = None;
    let mut unreserved = false;
    let Ok(envs) = log.read_from(start + 1).await else {
        tracing::warn!(me = %cfg.member, reason = OWN_LOG_UNREADABLE, "outbox=closed");
        return;
    };
    for env in envs {
        if env.by != cfg.member {
            if contiguous {
                through = env.seq;
            }
            continue;
        }
        if env.seq <= offered || sent >= CLOSE_FIRST_OFFERS_MAX || held.is_some() || unreserved {
            contiguous = false;
            left += 1;
            continue;
        }
        let Some(frame) = mls.group_frame(&env) else {
            if mls.evicted() {
                break;
            }
            // unreserved: owed from the cursor at the next start, and no
            // later first offer may raise `offered` over it
            if mls.reserve_refused() {
                contiguous = false;
                unreserved = true;
                left += 1;
                continue;
            }
            if contiguous {
                through = env.seq;
            }
            continue;
        };
        outbox_seam_delay(&cfg.member).await;
        match publish_once(channel, &frame).await {
            Ok(()) => {
                count_published(&cfg.member);
                sent += 1;
                if contiguous {
                    // per envelope: a pass cut short keeps what went out
                    persist_cursor(store, through, env.seq).await;
                    through = env.seq;
                } else {
                    persist_offered(store, env.seq).await;
                }
            }
            Err(why) => {
                held = Some((env.seq, why));
                contiguous = false;
                left += 1;
            }
        }
    }
    persist_cursor(store, start, through).await;
    match held {
        Some((seq, why)) => tracing::warn!(me = %cfg.member, sent, left, held_at = seq, error = %why, "outbox=closed"),
        None => tracing::info!(me = %cfg.member, sent, left, "outbox=closed"),
    }
}

/// Raise the never-offered mark alone (a first offer above an owed gap).
async fn persist_offered<S: StateStore>(store: &S, seq: u64) {
    store
        .update(|state| {
            let mut cur = state.group.unwrap_or_default();
            if seq > cur.offered.max(cur.log_seq) {
                cur.offered = seq;
                state.group = Some(cur);
                true
            } else {
                false
            }
        })
        .await;
}

/// A rewound round re-offers only what a peer is owed: a served checkpoint
/// part goes out again only when recorded afresh (F3). A commit is
/// re-offered - a laggard needs it - and the dark lock frames keep their own rules.
fn resend_skips(env: &EventEnvelope, offered: u64) -> bool {
    env.seq <= offered && matches!(env.body, molt_core::WorkspaceEvent::CheckpointServedPart { .. })
}

/// The publish loop; `true` when it ended on the stop signal.
#[allow(clippy::too_many_arguments)]
async fn outbox_passes<L, S, K>(
    channel: &GroupChannel,
    mls: &MlsChannel,
    cfg: &GroupNetConfig,
    log: &L,
    store: &S,
    sink: &K,
    mut wakeup: watch::Receiver<u64>,
    ack_wake: std::sync::Arc<tokio::sync::Notify>,
    mut reach: watch::Receiver<OutboxReach>,
    busy: &watch::Sender<bool>,
    sheets: Sheets,
    mut stop: watch::Receiver<bool>,
) -> bool
where
    L: OutboxLog,
    S: StateStore,
    K: EngineSink,
{
    let mut stall = StallClock::with(Backoff::with(cfg.resend_after, cfg.resend_cap));
    let mut held = HeldFrame::new();
    let mut told_floors: Option<AckFloors> = None;
    let mut reoffer = Round { sheets, ..Round::default() };
    loop {
        // an evicted seat publishes nothing: no pass, no re-offer
        if mls.evicted() {
            tracing::debug!(me = %cfg.member, "outbox=stopped reason=evicted");
            return false;
        }
        if outbox_held(&cfg.member) {
            return stop.wait_for(|s| *s).await.is_ok() || *stop.borrow();
        }
        if reach.borrow().muted {
            tracing::debug!(me = %cfg.member, "outbox=muted");
            tokio::select! {
                r = reach.wait_for(|r| !r.muted) => {
                    if r.is_err() {
                        return false;
                    }
                }
                _ = stop.changed() => return true,
            }
            continue;
        }
        match publish_pass(channel, mls, cfg, log, store, sink, &mut held, busy, &mut wakeup, &mut reoffer, &reach, &mut stop).await {
            PassOutcome::Stopped => return !mls.evicted(),
            PassOutcome::Held => stall.disarm(),
            PassOutcome::Done => {}
            PassOutcome::ReadFailed => {
                tokio::select! {
                    () = tokio::time::sleep(held.retry_in(cfg.retry_cap)) => {}
                    _ = stop.changed() => return true,
                }
                held.backoff.escalate();
                continue;
            }
        }
        // --- the stall clock -------------------------------------------------
        let state = store.load().await;
        let floor = group_floor(&state, cfg);
        let cursor = state.group.unwrap_or_default().log_seq;
        if stall.observe_floor(floor, tokio::time::Instant::now()) {
            // the republic confirmed progress — clear the report on the
            // members it was raised against (naming this node would have
            // the surface blame the operator's own seat for a peer that
            // stopped acking)
            for m in cfg.members.iter().filter(|m| !stall.blamed.contains(m)) {
                tell(&stop, sink.send_ok(m)).await;
            }
        }
        // "cursor > floor" alone is not an own-ackable tail: the broadcast
        // cursor walks over FOREIGN envelopes too, and a member that mostly
        // listens would sit permanently above a frozen floor — reporting
        // "deliveries keep going unacknowledged" on a perfectly healthy
        // republic. The mesh learned this as its own-ackable span guard;
        // this is the same rule.
        let envs = match floor {
            Some(f) if cursor > f => log.read_from(f + 1).await,
            _ => Ok(Vec::new()),
        };
        let envs = match envs {
            Ok(envs) => envs,
            // unknown, not idle: retried like a failed walk
            Err(_) => {
                held.log_unreadable(cfg, sink, &stop).await;
                tokio::select! {
                    () = tokio::time::sleep(held.retry_in(cfg.retry_cap)) => {}
                    _ = stop.changed() => return true,
                }
                held.backoff.escalate();
                continue;
            }
        };
        let tail = envs.iter().any(|e| crate::supervisor::own_ackable(&cfg.member, e));
        // blame follows each seat's OWN floor: one that stood through the
        // rounds while heard and owed; a silent seat never blames another
        let (marks, named) = {
            let r = reach.borrow();
            (
                stall.pinning(&state, cfg, &envs, &r, PIN_MARK_ROUNDS),
                stall.pinning(&state, cfg, &envs, &r, RESEND_GIVEUP_ROUNDS),
            )
        };
        let report = AckFloors { floors: acked_floors(&state, cfg), pinning: marks };
        if told_floors.as_ref() != Some(&report) {
            tell(&stop, sink.ack_floors(&report)).await;
            told_floors = Some(report);
        }
        for m in named.iter().filter(|m| !stall.blamed.contains(m)) {
            tell(&stop, sink.send_failed(m, "not acknowledging deliveries - still resending")).await;
        }
        for m in stall.blamed.iter().filter(|m| !named.contains(m)) {
            tell(&stop, sink.send_ok(m)).await;
        }
        stall.blamed = named;
        if stall_decision(tail, &held) == Action::Idle {
            stall.quiet = None;
            tracing::debug!(
                me = %cfg.member,
                ?floor,
                cursor,
                "outbox idle — no own-ackable tail; sleeping on wakeup"
            );
            stall.disarm();
            if !tail {
                end_hold(&mut stall, cfg, sink, &stop, "acked").await;
            }
            // a HELD frame (the publish chain ran dry) below any proven floor
            // has no stall clock to bring it back: without its own timer it
            // waited for the next own append — on a quiet seat, never. The
            // same escalation as the stall clock, capped at the retry ceiling
            // so a relay outage is re-tried at least every `retry_cap`; the
            // first success resets it. No rewind, no resend budget: this is
            // the same pass continuing, not a re-offer of proven frames.
            let retry_in = held.retry_in(cfg.retry_cap);
            let retry_armed = held.retry_armed();
            tokio::select! {
                r = wakeup.changed() => {
                    if r.is_err() {
                        return false;
                    }
                }
                // an applied claim sheet can flip `tail` without any append —
                // re-evaluate (§3.1a: the rejoiner's first sheet at floor 0)
                () = ack_wake.notified() => {}
                _ = stop.changed() => return true,
                () = tokio::time::sleep(retry_in), if retry_armed => {
                    let backoff_secs = held.backoff.escalate();
                    tracing::info!(me = %cfg.member, backoff_secs, "held frame - retrying the publish");
                }
            }
            continue;
        }
        tracing::debug!(
            me = %cfg.member,
            ?floor,
            cursor,
            backoff_secs = stall.backoff.secs(),
            armed = stall.armed(),
            "outbox tail unacked — stall clock running"
        );
        let deadline = stall.deadline(tokio::time::Instant::now());
        let quiet = stall.quiet.is_some();
        let (fired, by_event) = tokio::select! {
            r = wakeup.changed() => {
                if r.is_err() {
                    return false;
                }
                (false, false) // new work first; the stall clock keeps running
            }
            // a floor advance de-escalates at the loop top; the anchored
            // clock is kept by `deadline`, so a sheet can never starve it
            () = ack_wake.notified() => (false, false),
            // a quiet stall resumes the moment the engine hears an owed peer
            r = reach.changed(), if quiet => {
                if r.is_err() {
                    return false;
                }
                (true, true)
            }
            _ = stop.changed() => return true,
            () = tokio::time::sleep_until(deadline) => (true, false),
        };
        if !fired {
            continue;
        }
        let reach_now = reach.borrow_and_update().clone();
        if reach_now.muted {
            continue;
        }
        let open = stall.granted < OPEN_ROUNDS;
        // decide and rewind as ONE state step (M7): the floor may have moved
        // during a sleep of up to ten minutes — rewinding to a stale
        // snapshot would re-offer what has since been confirmed — and a
        // claim sheet landing between a load and a save was lost before.
        // Every group frame is a FRESH encryption (`group_frame` bypasses
        // the fan-out cache), so there is no stale-ciphertext eviction to do
        // and no resend epoch to bump — a relay-level duplicate dedups at
        // each receiver's AcceptedWindow. Through `rewind_group_to`, not by
        // assignment: one definition of "pull the broadcast cursor back",
        // and it is the one the unit tests pin. The floor is the lowest
        // among the owed peers this round may reach (`reachable_floor`).
        let mut round = StallRound::NoFloor;
        let mut owed = Vec::new();
        let now_wall = wall_secs();
        let mut walk_end = 0;
        let mut audience = None;
        store
            .update(|state| {
                owed = owed_now(state, cfg, &envs);
                audience = round_audience(state, cfg, &envs, &reach_now, open);
                walk_end = state.group.map_or(0, |g| g.log_seq.max(g.offered));
                round = plan_round(state, cfg, &envs, &reach_now, open, now_wall);
                matches!(round, StallRound::Granted { .. })
            })
            .await;
        let f = match round {
            StallRound::NoFloor => {
                end_hold(&mut stall, cfg, sink, &stop, "acked").await;
                stall.stood.clear();
                stall.disarm();
                continue;
            }
            // nobody owed can be reached: no publish, no budget. The ladder
            // and the loud count go on, so `send_failed` stays reachable.
            StallRound::Quiet(_) if by_event => continue,
            StallRound::Quiet(q) => {
                if stall.quiet == Some(q) {
                    tracing::debug!(me = %cfg.member, reason = q.reason(), "outbox=quiet");
                } else {
                    tracing::info!(me = %cfg.member, reason = q.reason(), ?floor, cursor, "outbox=quiet");
                }
                stall.quiet = Some(q);
                stall.observe_stand(owed, &reach_now);
                let _ = stall.round_granted();
                stall.escalate(tokio::time::Instant::now());
                continue;
            }
            StallRound::Spent(f, owed) => {
                note_hold(&cfg.member, |h| h.spent += 1);
                if !std::mem::replace(&mut stall.holding, true) {
                    note_hold(&cfg.member, |h| h.began += 1);
                    tracing::warn!(me = %cfg.member, floor = f, owed = ?owed, "outbox=resend_held");
                }
                if stall.spent_told != owed {
                    tell(&stop, sink.resend_held(&owed)).await;
                    stall.spent_told = owed;
                }
                stall.escalate(tokio::time::Instant::now());
                continue;
            }
            StallRound::Granted { floor, heal } => {
                end_hold(&mut stall, cfg, sink, &stop, if heal { "heal_round" } else { "round" }).await;
                if let Some(q) = stall.quiet.take() {
                    tracing::info!(me = %cfg.member, was = q.reason(), floor, "outbox=resumed");
                }
                stall.granted = stall.granted.saturating_add(1);
                stall.walked_to(walk_end, tokio::time::Instant::now());
                reoffer.from = None;
                reoffer.peers = audience;
                if heal {
                    tracing::info!(
                        floor,
                        "budget spent, but a listener proved itself lagging — heal round"
                    );
                }
                floor
            }
        };
        stall.observe_stand(owed, &reach_now);
        let _ = stall.round_granted();
        // routine until the give-up count; from there on it is the loud one
        if stall.rounds_without_progress >= RESEND_GIVEUP_ROUNDS {
            tracing::warn!(
                floor = f,
                cursor,
                attempt = stall.rounds_without_progress,
                "unacknowledged deliveries — re-offering the tail"
            );
        } else {
            tracing::info!(
                floor = f,
                cursor,
                attempt = stall.rounds_without_progress,
                "unacknowledged deliveries — re-offering the tail"
            );
        }
        stall.escalate(tokio::time::Instant::now());
    }
}

/// Per member: the spent holds begun and ended, and the stall ticks that
/// found the budget spent.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoldSeam {
    /// Holds begun.
    pub began: u64,
    /// Holds ended.
    pub ended: u64,
    /// Stall ticks that found the budget spent.
    pub spent: u64,
}

static HOLD_SEAM: std::sync::Mutex<std::collections::BTreeMap<String, HoldSeam>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Test seam: `member`'s spent holds so far in this process.
#[doc(hidden)]
pub fn __resend_hold(member: &str) -> HoldSeam {
    HOLD_SEAM.lock().map_or(HoldSeam::default(), |m| m.get(member).copied().unwrap_or_default())
}

fn note_hold(member: &str, f: impl FnOnce(&mut HoldSeam)) {
    if let Ok(mut m) = HOLD_SEAM.lock() {
        f(m.entry(member.to_string()).or_default());
    }
}

/// A spent hold is over: one line, and the held note cleared.
async fn end_hold<K: EngineSink>(stall: &mut StallClock, cfg: &GroupNetConfig, sink: &K, stop: &watch::Receiver<bool>, via: &str) {
    if std::mem::take(&mut stall.holding) {
        note_hold(&cfg.member, |h| h.ended += 1);
        tracing::info!(me = %cfg.member, via, "outbox=resend_held_cleared");
    }
    if !std::mem::take(&mut stall.spent_told).is_empty() {
        tell(stop, sink.resend_held(&[])).await;
    }
}

/// Wall-clock seconds.
///
/// Deliberately NOT `ritual_net::now_secs`, which follows the h-window test
/// shift: this budget rations real traffic at real relays, and a test that
/// moves the window clock must not thereby buy itself resend rounds.
fn wall_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Take one round from this hour's SHARED publish budget. `false` = spent.
///
/// Persisted with the cursor on purpose: an in-memory budget hands a crash
/// loop a fresh allowance on every start, and the thing being rationed is a
/// publish that every member of the republic then re-reads. Shared by the
/// resend rounds AND the file-plane series publishes (`file_transfer_nostr.md`
/// §5.4: one series = one round — no second budget to reason about), which is
/// why it is `pub`: [`crate::file_plane::publish_series_metered`] consumes it.
pub fn consume_resend_round(cur: &mut molt_core::GroupCursor, now: u64) -> bool {
    roll_resend_window(cur, now);
    if cur.resend_rounds >= RESEND_ROUNDS_PER_HOUR {
        return false;
    }
    cur.resend_rounds = cur.resend_rounds.saturating_add(1);
    // the round republishes the whole tail — whatever evidence prompted it
    // is served by it
    cur.heal_evidence = false;
    true
}

/// Take the ONE evidence-driven round this hour grants past a spent budget
/// (live incident 2026-08-09 §2): a claim sheet that spoke about our events
/// proved a listening, still-lagging peer — typically a recovered
/// incarnation — and holding its heal behind the hourly refill read as
/// permanent deafness in the field. Bounded: the sheet latch buys at most
/// one extra round per window, a blind stall loop buys nothing.
pub(crate) fn consume_heal_round(cur: &mut molt_core::GroupCursor, now: u64) -> bool {
    roll_resend_window(cur, now);
    if !cur.heal_evidence || cur.heal_rounds > 0 {
        return false;
    }
    cur.heal_evidence = false;
    cur.heal_rounds = 1;
    true
}

/// Rounds the hour still holds - what the file trickle keeps free for
/// chat and governance (`docs_archive/files/mirroring.md` §3.2). Pure: a rolled
/// window reads as the full allowance without being written.
#[must_use]
pub fn resend_headroom(cur: &molt_core::GroupCursor, now: u64) -> u32 {
    let mut cur = *cur;
    roll_resend_window(&mut cur, now);
    RESEND_ROUNDS_PER_HOUR.saturating_sub(cur.resend_rounds)
}

fn roll_resend_window(cur: &mut molt_core::GroupCursor, now: u64) {
    if now.saturating_sub(cur.resend_window_start) >= 3_600 {
        cur.resend_window_start = now;
        cur.resend_rounds = 0;
        cur.heal_rounds = 0;
    }
}

/// What one inbound frame turned into.
#[derive(Debug)]
enum Ingest {
    Delivered,
    /// No held exporter secret opened the outer layer: the frame predates this
    /// node's ring. Permanent, and counted.
    Opaque,
    /// A peer's claim sheet — its floor over OUR events, already applied.
    Acked,
    /// Decoded but carried nothing to deliver (a replay, a proposal).
    Nothing,
    /// Encrypted at an epoch this node has not reached — its commit is still
    /// in flight. **Held, never dropped**: on a broadcast channel the commit
    /// and the frames encrypted after it race, and the loser is ordinary.
    FutureEpoch,
    /// A commit merged and the epoch advanced — whatever is being held may
    /// decode now. Carries the members the commit re-admitted (their accept
    /// windows must be forgotten BEFORE the hold is retried — the frames in
    /// the hold are the new incarnation's).
    EpochAdvanced(Vec<MemberId>),
    /// A commit removed this node's own leaf; the engine was told.
    Evicted,
    /// The engine is gone.
    EngineGone,
}

/// Frames held awaiting the commit that unlocks them.
///
/// Bounded for the same reason the mesh's reorder buffer is: a peer that
/// never sends the commit would otherwise pin memory for the session. Excess
/// is dropped back onto the delivery guarantee's re-offer, which is where an
/// unbounded hold's contents would have to come from anyway.
const EPOCH_HOLD_MAX: usize = 512;

/// …and by bytes: a full hold of frames at the pool's size budget.
const EPOCH_HOLD_BYTES_MAX: usize = 64 * 1024 * 1024;

/// The held frames `(sealed content, created_at)`, oldest first.
#[derive(Default)]
struct EpochHold {
    frames: Vec<(String, u64)>,
}

impl EpochHold {
    /// Hold one more frame; the stamps of the oldest ones evicted for it.
    fn push(&mut self, content: String, at: u64, max_bytes: usize) -> Vec<u64> {
        self.frames.push((content, at));
        let mut bytes: usize = self.frames.iter().map(|(c, _)| c.len()).sum();
        let mut over = self.frames.len().saturating_sub(EPOCH_HOLD_MAX);
        for (i, (content, _)) in self.frames.iter().enumerate() {
            if i >= over && bytes <= max_bytes {
                break;
            }
            bytes -= content.len();
            over = over.max(i + 1);
        }
        self.frames.drain(..over).map(|(_, at)| at).collect()
    }
}

/// A bounded ring of recently CONSUMED ciphertext hashes (live-incident
/// 2026-08-15): relays re-deliver frames across subscription overlaps and
/// resend rounds, the envelope seq sits INSIDE the ciphertext, and a
/// second MLS decrypt of a consumed frame can only ever end in openmls's
/// SecretReuseError storm — so exact duplicates turn around BEFORE the
/// ratchet is asked. Only consumed outcomes enter the ring: a held
/// FutureEpoch/Opaque frame must stay retryable.
pub(crate) struct SeenCiphertexts {
    order: std::collections::VecDeque<[u8; 32]>,
    set: std::collections::HashSet<[u8; 32]>,
}

impl SeenCiphertexts {
    const CAP: usize = 4096;

    pub(crate) fn new() -> Self {
        SeenCiphertexts {
            order: std::collections::VecDeque::new(),
            set: std::collections::HashSet::new(),
        }
    }

    fn hash(content: &str) -> [u8; 32] {
        use sha2::Digest;
        sha2::Sha256::digest(content.as_bytes()).into()
    }

    pub(crate) fn seen(&self, content: &str) -> bool {
        self.set.contains(&Self::hash(content))
    }

    pub(crate) fn note(&mut self, content: &str) {
        let h = Self::hash(content);
        if self.set.insert(h) {
            self.order.push_back(h);
            if self.order.len() > Self::CAP {
                if let Some(old) = self.order.pop_front() {
                    self.set.remove(&old);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn ingest_one<L: OutboxLog, S: StateStore, K: EngineSink>(
    mls: &MlsChannel,
    log: &L,
    store: &S,
    sink: &K,
    me: &MemberId,
    seen: &mut SeenCiphertexts,
    sheets: &Sheets,
    (content, created_at): (&str, u64),
) -> Ingest {
    // an exact re-delivery of a frame this node already consumed: turn
    // around before the ratchet is asked (a second decrypt is a wasted
    // `MlsError::Stale` round)
    if seen.seen(content) {
        tracing::debug!(me = %me, "dropping an exact re-delivery of a consumed frame");
        return Ingest::Nothing;
    }
    let secrets = mls.exporter_secrets();
    let wire = match crate::envelope::open_outer(&secrets, content) {
        Ok(w) => w,
        // not even the shape of a frame: nothing a later key could open,
        // so it must not take a hold slot from an honest frame (review M10)
        Err(crate::envelope::EnvelopeError::Shape(_)) => {
            tracing::debug!(me = %me, "dropping a malformed 445 frame");
            return Ingest::Nothing;
        }
        Err(_) => return Ingest::Opaque,
    };
    // the carrier stamp stays out of MLS: it is publisher-chosen, and the
    // concurrent-commit order is the digest alone (audit #9)
    let outcome = mls.decode(&wire);
    // consumed outcomes enter the dedup ring — their re-delivery can never
    // decode again. Held ones (FutureEpoch/Opaque) must stay retryable and
    // do NOT. Commit outcomes (EpochAdvanced) stay out DELIBERATELY even
    // though their decrypt is spent: the concurrent-commit tiebreak (N3 §1)
    // may rewind one epoch and must be able to re-see the winning commit —
    // a ring hit there would swallow it.
    if matches!(
        outcome,
        MlsDecode::Deliver(..)
            | MlsDecode::Ack(..)
            | MlsDecode::GroupAck(..)
            | MlsDecode::Poke(..)
            | MlsDecode::PieceWanted(..)
            | MlsDecode::Gap(..)
            | MlsDecode::MirrorDecl(..)
            | MlsDecode::MirrorStatus(..)
            | MlsDecode::MirrorWho(..)
            | MlsDecode::Vault(..)
            | MlsDecode::Wallet(..)
            | MlsDecode::Ext(..)
            | MlsDecode::Dip(..)
            | MlsDecode::Discard
            | MlsDecode::Failed(_)
    ) {
        seen.note(content);
    }
    match outcome {
        MlsDecode::Deliver(from, env) => {
            sink.peer_seen(&from).await;
            tracing::debug!(me = %me, %from, seq = env.seq, "group frame delivered to engine");
            if sink.deliver(&from, *env).await.is_err() {
                return Ingest::EngineGone;
            }
            Ingest::Delivered
        }
        // a broadcast ack rides the same channel as everything else and is
        // recognised by its own tag inside the MLS plaintext
        // a MESH ack on a broadcast channel: authenticated, but subject-less,
        // so there is nothing here that can be applied to anyone in
        // particular. Presence only.
        MlsDecode::Ack(from, _win) => {
            sink.peer_seen(&from).await;
            Ingest::Nothing
        }
        MlsDecode::GroupAck(from, ack) => {
            sink.peer_seen(&from).await;
            // `by` is SELF-DESCRIPTION; the MLS credential is the
            // authentication. A mismatch is a routing bug or a forgery
            // attempt, and either way the sheet is not actionable.
            if ack.by != from {
                tracing::warn!(%from, claimed = %ack.by, "a group ack disowns its sender — dropped");
                return Ingest::Nothing;
            }
            // before the claims: a sheet silent about this seat still tells it
            if ack.chain_seq > 0 {
                sink.peer_chain_seq(&from, ack.chain_seq).await;
            }
            match (apply_group_ack(log, store, me, &from, &ack).await, ack.window_for(me)) {
                (Some(floor), Some(window)) => sheets.note(&from, ack.at, window, floor),
                _ => sheets.forget(&from),
            }
            Ingest::Acked
        }
        MlsDecode::Poke(from, poke) => {
            sink.peer_seen(&from).await;
            // `by` is SELF-DESCRIPTION, the MLS credential is the
            // authentication — the same rule the claim sheet follows
            if poke.by != from {
                tracing::warn!(%from, claimed = %poke.by, "a poke disowns its sender - dropped");
                return Ingest::Nothing;
            }
            sink.poked(&from, &poke.to).await;
            Ingest::Nothing
        }
        MlsDecode::PieceWanted(from, want) => {
            sink.peer_seen(&from).await;
            if want.by != from {
                tracing::warn!(%from, claimed = %want.by, "a piece want disowns its sender - dropped");
                return Ingest::Nothing;
            }
            sink.piece_wanted(&from, &want).await;
            Ingest::Nothing
        }
        MlsDecode::Gap(from, frame) => {
            sink.peer_seen(&from).await;
            if *frame.by() != from {
                tracing::warn!(%from, claimed = %frame.by(), "a gap frame disowns its sender - dropped");
                return Ingest::Nothing;
            }
            sink.gap_frame(&from, &frame).await;
            Ingest::Nothing
        }
        MlsDecode::MirrorDecl(from, decl) => {
            sink.peer_seen(&from).await;
            if decl.by != from {
                tracing::warn!(%from, claimed = %decl.by, "a mirror declaration disowns its sender - dropped");
                return Ingest::Nothing;
            }
            sink.mirror_decl(&from, &decl).await;
            Ingest::Nothing
        }
        MlsDecode::MirrorStatus(from, status) => {
            sink.peer_seen(&from).await;
            if status.by != from {
                tracing::warn!(%from, claimed = %status.by, "a mirror status disowns its sender - dropped");
                return Ingest::Nothing;
            }
            sink.mirror_status(&from, &status).await;
            Ingest::Nothing
        }
        MlsDecode::MirrorWho(from) => {
            sink.peer_seen(&from).await;
            sink.mirror_who(&from).await;
            Ingest::Nothing
        }
        MlsDecode::Vault(from, frame) => {
            sink.peer_seen(&from).await;
            if *frame.by() != from {
                tracing::warn!(%from, claimed = %frame.by(), "a vault frame disowns its sender - dropped");
                return Ingest::Nothing;
            }
            sink.vault_frame(&from, &frame).await;
            Ingest::Nothing
        }
        MlsDecode::Wallet(from, frame) => {
            sink.peer_seen(&from).await;
            sink.wallet_frame(&from, &frame).await;
            Ingest::Nothing
        }
        MlsDecode::Ext(from, frame) => {
            sink.peer_seen(&from).await;
            sink.ext_frame(&from, *frame).await;
            Ingest::Nothing
        }
        MlsDecode::Dip(from, frame) => {
            sink.peer_seen(&from).await;
            sink.dip_frame(&from, *frame, created_at).await;
            Ingest::Nothing
        }
        // the two arms the mesh supervisor implements and this loop did not:
        // both used to fall into a catch-all `Nothing`, which held nothing and
        // retried nothing, so a frame arriving ahead of its commit was DROPPED
        MlsDecode::FutureEpoch => Ingest::FutureEpoch,
        MlsDecode::EpochAdvanced(readmitted) => Ingest::EpochAdvanced(readmitted),
        MlsDecode::Evicted(by) => {
            tracing::warn!(me = %me, %by, "seat_evicted");
            sink.evicted(&by).await;
            Ingest::Evicted
        }
        MlsDecode::Discard => Ingest::Nothing,
        // relays replay the whole day window on every subscribe, and a
        // publisher hears its own frames back: both routine, neither the
        // operator's business. Anything else is the ONE line for a frame
        // this seat cannot read.
        MlsDecode::Failed(MlsError::Stale(reason)) => {
            tracing::debug!(me = %me, reason, "dropping a stale group frame");
            Ingest::Nothing
        }
        MlsDecode::Failed(MlsError::OwnEcho) => Ingest::Nothing,
        MlsDecode::Failed(e) => {
            tracing::warn!(me = %me, error = %e, "dropping an undecryptable group frame");
            Ingest::Nothing
        }
    }
}

/// Re-offer every held frame after an epoch advance, **in hold order**, and
/// repeatedly while progress is made — a held commit can unlock further held
/// frames, so one pass is not enough. Returns the stamps of the frames that
/// stayed permanently unreadable, for the operator counters.
///
/// Each frame keeps its carrier `created_at` for the live/history split of
/// the loss counters only.
///
/// **A frame still opaque after an advance is opaque for good.** That is the
/// eviction rule, and it is what keeps the hold from growing without bound:
/// if the frame had been from an epoch AHEAD of us, the advance we just made
/// is exactly what would have opened it.
#[allow(clippy::too_many_arguments)]
async fn retry_epoch_hold<L: OutboxLog, S: StateStore, K: EngineSink>(
    mls: &MlsChannel,
    log: &L,
    store: &S,
    sink: &K,
    me: &MemberId,
    seen: &mut SeenCiphertexts,
    sheets: &Sheets,
    hold: &mut Vec<(String, u64)>,
) -> Result<Vec<u64>, ()> {
    let mut ingest = GroupHeldIngest { mls, log, store, sink, me, seen, sheets };
    crate::epoch_hold::drain_until_no_progress(hold, &mut ingest)
        .await
        .map(|lost| lost.into_iter().map(|(_, at)| at).collect())
}

/// How the 445 inbox ingests one held frame (the group runtime's half of
/// [`crate::epoch_hold::drain_until_no_progress`]).
struct GroupHeldIngest<'a, L, S, K> {
    mls: &'a MlsChannel,
    log: &'a L,
    store: &'a S,
    sink: &'a K,
    me: &'a MemberId,
    seen: &'a mut SeenCiphertexts,
    sheets: &'a Sheets,
}

impl<L: OutboxLog, S: StateStore, K: EngineSink> crate::epoch_hold::HeldIngest<(String, u64)>
    for GroupHeldIngest<'_, L, S, K>
{
    async fn ingest(&mut self, item: &mut (String, u64)) -> crate::epoch_hold::Held {
        use crate::epoch_hold::Held;
        match ingest_one(self.mls, self.log, self.store, self.sink, self.me, self.seen, self.sheets, (&item.0, item.1)).await {
            Ingest::EngineGone | Ingest::Evicted => Held::Stop,
            Ingest::FutureEpoch => Held::Still,
            Ingest::Opaque => Held::Opaque,
            // a held COMMIT merged during the retry: forget the
            // re-admitted members' windows before their held frames
            // (later in this very pass) are delivered
            Ingest::EpochAdvanced(readmitted) => {
                for m in &readmitted {
                    self.sheets.forget(m);
                    self.sink.rekeyed(m).await;
                }
                Held::Progress
            }
            Ingest::Delivered | Ingest::Acked | Ingest::Nothing => Held::Progress,
        }
    }
}

/// `mls_behind`'s second half: an own frame went out that no peer's ack
/// covers. A floor is a log position that moves only with an ack, so the
/// entries above it may all be the peers' own.
async fn own_frames_unacked<L: OutboxLog, S: StateStore>(log: &L, store: &S, me: &MemberId) -> bool {
    let state = store.load().await;
    let offered = state.group.map_or(0, |g| g.offered);
    let floor = state.outbound.values().map(|c| c.acked_floor).max().unwrap_or(0);
    if floor >= offered {
        return false;
    }
    log.read_range(floor.saturating_add(1), offered)
        .await
        .is_ok_and(|tail| tail.iter().any(|e| crate::supervisor::own_ackable(me, e)))
}

/// **The winner echo** (`rekey_binding_plan.md` §4.1): a contest this seat
/// decided re-publishes the winning commit once per session on its own
/// relays, sealed under the contested epoch at the triggering frame's stamp
/// (its `h` window, see [`echo_stamp`]). A copy is a no-op wherever the winner already merged,
/// so it only moves a winner across relays a bridging seat reaches.
fn echo_winners(mls: &MlsChannel, channel: &GroupChannel, at: u64, echoed: &mut std::collections::HashSet<[u8; 32]>) {
    for echo in mls.take_echoes() {
        if !echoed.insert(crate::mls::commit_digest(&echo.commit)) {
            continue;
        }
        tracing::info!(epoch = echo.epoch, at, "commit_echo=published");
        let at = echo_stamp(at, crate::ritual_net::now_secs());
        let channel = channel.clone();
        tokio::spawn(async move {
            if let Err(e) = channel.publish_frame_at(&echo.exporter, &echo.commit, at).await {
                tracing::debug!(epoch = echo.epoch, error = %e, "commit_echo=unsent");
            }
        });
    }
}

/// The stamp of an echo: the triggering frame's, which its publisher chose,
/// only while it names the current window and is not ahead of this clock.
fn echo_stamp(at: u64, now: u64) -> u64 {
    let same_window = at / crate::envelope::H_WINDOW == now / crate::envelope::H_WINDOW;
    if same_window && at <= now {
        at
    } else {
        now
    }
}

/// Gap 22: stamped before this device's restore join (`joined_at`, 0 = not
/// restored), so sealed under a key it never held.
fn before_join(joined_at: u64, at: u64) -> bool {
    at < joined_at
}

/// Persist the live subscription's page walks (§23), supervisor-owned.
async fn save_walks<S: StateStore>(store: &S, walks: std::collections::BTreeMap<String, molt_core::RelayWalk>) {
    store
        .update(move |s| {
            let changed = s.relay_walks != walks;
            s.relay_walks = walks;
            changed
        })
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn inbox_loop<L: OutboxLog, S: StateStore, K: EngineSink>(
    channel: GroupChannel,
    mls: MlsChannel,
    log: L,
    store: S,
    me: MemberId,
    joined_at: u64,
    sink: K,
    health: watch::Sender<GroupHealth>,
    ack_wake: std::sync::Arc<tokio::sync::Notify>,
    sheets: Sheets,
    mut stop: watch::Receiver<bool>,
    resend_after: Duration,
    retry: (Duration, Duration),
) {
    let walks = channel.walk_book();
    walks.seed(store.load().await.relay_walks);
    let mut walk_changes = walks.changes();
    let mut wait = retry.0;
    let mut sub = loop {
        match channel.subscribe().await {
            Ok(s) => {
                tracing::debug!(me = %me, "group inbox subscribed");
                break s;
            }
            Err(e) => {
                tracing::warn!(me = %me, error = %e, retry_in_ms = wait.as_millis(), "group_inbox=deaf");
                let _ = health.send(GroupHealth { deaf: Some(e.to_string()), ..GroupHealth::default() });
            }
        }
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            _ = stop.changed() => return,
        }
        wait = (wait * 2).min(retry.1);
    };
    // an opaque frame stamped before this is history, not a live loss
    let opened_at = crate::ritual_net::now_secs();
    let live = |at: u64| at.saturating_add(LIVE_SKEW_SECS) >= opened_at;
    let mut state = GroupHealth {
        subscribed: true,
        deaf: None,
        opaque_frames: 0,
        live_opaque: 0,
        before_join: 0,
        catching_up: true,
        replaying: true,
        mls_behind: false,
    };
    let _ = health.send(state.clone());
    // frames whose commit has not arrived yet — see `retry_epoch_hold`
    let mut hold = EpochHold::default();
    // exact-duplicate turnaround (relay re-deliveries) — runtime-only
    let mut seen = SeenCiphertexts::new();
    // winners this session already echoed
    let mut echoed = std::collections::HashSet::new();
    // gap 12: the first live unreadable frame since a peer's frame last
    // opened (never cleared by the hold, which may keep junk for good), and
    // the epoch a sheet last opened at: only a seat a peer acked at its own
    // epoch, or a restored one at its first, can tell "behind" from junk
    let mut unread_since: Option<tokio::time::Instant> = None;
    let joined_epoch = mls.epoch();
    let mut acked_at_epoch: Option<u64> = None;
    loop {
        if walk_changes.has_changed().unwrap_or(false) {
            walk_changes.borrow_and_update();
            save_walks(&store, walks.snapshot()).await;
        }
        if state.catching_up && sub.replayed() {
            state.catching_up = false;
            let _ = health.send(state.clone());
        }
        let replaying = sub.replaying() || endless_replay(&me);
        if state.replaying != replaying {
            state.replaying = replaying;
            let _ = health.send(state.clone());
        }
        if hold.frames.iter().any(|(_, at)| live(*at)) {
            if !state.mls_behind
                && unread_since.is_some_and(|at| at.elapsed() >= resend_after)
                && (acked_at_epoch == Some(mls.epoch()) || (joined_at > 0 && joined_epoch == mls.epoch()))
                && own_frames_unacked(&log, &store, &me).await
            {
                state.mls_behind = true;
                let _ = health.send(state.clone());
                tracing::warn!(me = %me, "mls_behind");
            }
        } else if state.mls_behind {
            state.mls_behind = false;
            let _ = health.send(state.clone());
        }
        let recv = tokio::select! {
            r = sub.recv(RECV_SLICE) => r,
            _ = stop.changed() => return,
        };
        match recv {
            GroupRecv::Frame { content, created_at } => {
                if state.deaf.take().is_some() {
                    let _ = health.send(state.clone());
                }
                match ingest_one(&mls, &log, &store, &sink, &me, &mut seen, &sheets, (&content, created_at)).await {
                    // nothing of this group decrypts here any more
                    Ingest::EngineGone | Ingest::Evicted => return,
                    // NOT counted yet, and not dropped. On 445 the epoch shows
                    // up at the OUTER layer, not at the MLS decode: a frame
                    // sealed under an exporter we have not derived yet is
                    // simply unopenable, so "newer than us" and "older than
                    // the ring" arrive as the SAME answer. Holding it costs
                    // one retry after the next commit merges, and that retry
                    // is what tells the two apart.
                    Ingest::Opaque | Ingest::FutureEpoch => {
                        if live(created_at) {
                            unread_since.get_or_insert_with(tokio::time::Instant::now);
                        }
                        // evict the OLDEST held frames, never the new
                        // arrival: a hold saturated with a laggard's
                        // stale frames must not crowd out the one
                        // commit that would heal this node
                        // (detached_reattach.md §2.4)
                        for at in hold.push(content, created_at, EPOCH_HOLD_BYTES_MAX) {
                            state.opaque_frames += 1;
                            if before_join(joined_at, at) {
                                state.before_join += 1;
                            } else if live(at) {
                                state.live_opaque += 1;
                            }
                            let _ = health.send(state.clone());
                            // sampled: a backlog storm otherwise logs per
                            // frame, several times a second, for minutes
                            if state.opaque_frames % 256 == 1 {
                                tracing::debug!(
                                    held = hold.frames.len(),
                                    dropped = state.opaque_frames,
                                    "epoch hold is full — evicting oldest unopenable frames (sampled)"
                                );
                            }
                        }
                    }
                    Ingest::EpochAdvanced(readmitted) => {
                        unread_since = None;
                        // BEFORE the hold retry: the held frames are the new
                        // incarnation's — its window must be gone first
                        for m in &readmitted {
                            sheets.forget(m);
                            sink.rekeyed(m).await;
                        }
                        match retry_epoch_hold(&mls, &log, &store, &sink, &me, &mut seen, &sheets, &mut hold.frames).await {
                            Err(()) => return,
                            Ok(lost) if lost.is_empty() => {}
                            Ok(lost) => {
                                let n = |k: usize| u64::try_from(k).unwrap_or(u64::MAX);
                                let early = |at: u64| before_join(joined_at, at);
                                state.opaque_frames += n(lost.len());
                                state.before_join += n(lost.iter().filter(|at| early(**at)).count());
                                state.live_opaque += n(lost.iter().filter(|at| !early(**at) && live(**at)).count());
                                let _ = health.send(state.clone());
                            }
                        }
                        // a drained hold may have applied a sheet
                        ack_wake.notify_one();
                    }
                    Ingest::Acked => {
                        unread_since = None;
                        acked_at_epoch = Some(mls.epoch());
                        if state.mls_behind {
                            state.mls_behind = false;
                            let _ = health.send(state.clone());
                        }
                        ack_wake.notify_one();
                    }
                    Ingest::Delivered => unread_since = None,
                    Ingest::Nothing => {}
                }
                echo_winners(&mls, &channel, created_at, &mut echoed);
            }
            // a contest decided off this loop's last frame still echoes
            GroupRecv::Idle => {
                // a quiet relay that is up again ends the deafness
                if state.deaf.take().is_some() {
                    tracing::info!(me = %me, "group inbox hears again");
                    let _ = health.send(state.clone());
                }
                echo_winners(&mls, &channel, crate::ritual_net::now_secs(), &mut echoed);
            }
            GroupRecv::Deaf(why) => {
                if state.deaf.as_deref() != Some(why.as_str()) {
                    tracing::warn!(me = %me, why = %why, "group inbox went deaf");
                    state.deaf = Some(why);
                    let _ = health.send(state.clone());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use molt_core::OutboundCursor;

    fn cfg() -> GroupNetConfig {
        GroupNetConfig::fast("walter".into(), vec!["petra".into(), "zoe".into()])
    }

    /// A sink that collects delivered envelopes and nothing else.
    #[derive(Clone, Default)]
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<molt_core::EventEnvelope>>>);
    impl EngineSink for Sink {
        async fn deliver(
            &self,
            _from: &MemberId,
            env: molt_core::EventEnvelope,
        ) -> Result<(), crate::NetError> {
            self.0.lock().expect("sink").push(env);
            Ok(())
        }
        async fn peer_seen(&self, _m: &MemberId) {}
        async fn send_failed(&self, _m: &MemberId, _r: &str) {}
    }

    /// A sink that drops everything.
    #[derive(Clone)]
    struct NullSink;
    impl EngineSink for NullSink {
        async fn deliver(
            &self,
            _from: &MemberId,
            _env: molt_core::EventEnvelope,
        ) -> Result<(), crate::NetError> {
            Ok(())
        }
        async fn peer_seen(&self, _m: &MemberId) {}
        async fn send_failed(&self, _m: &MemberId, _r: &str) {}
    }

    /// The exact-duplicate turnaround (live-incident 2026-08-15): a
    /// CONSUMED frame's re-delivery is seen, an un-noted frame is not,
    /// and the ring evicts oldest-first at its cap — so a re-delivery
    /// storm can never reach the ratchet, while held (never-noted)
    /// frames stay retryable by construction.
    #[test]
    fn seen_ciphertexts_dedup_consumed_frames_and_evict_oldest() {
        let mut seen = SeenCiphertexts::new();
        assert!(!seen.seen("frame-1"));
        seen.note("frame-1");
        assert!(seen.seen("frame-1"), "a consumed frame turns around");
        assert!(!seen.seen("frame-2"), "an unseen frame passes");
        seen.note("frame-1");
        // fill past the cap: the oldest leaves, the newest stays
        for i in 0..SeenCiphertexts::CAP {
            seen.note(&format!("bulk-{i}"));
        }
        assert!(!seen.seen("frame-1"), "the oldest evicts at the cap");
        assert!(seen.seen(&format!("bulk-{}", SeenCiphertexts::CAP - 1)));
    }

    /// **A publish that can never succeed is not retried, and says so.**
    ///
    /// `RelayRuntime::publish` refuses an over-budget event LOCALLY, before
    /// any relay is contacted — the verdict is deterministic, so the outbox's
    /// three attempts and their backoff buy nothing but delay before the same
    /// answer. The reason mattered more than the delay: a permanent local
    /// refusal reported as "no relay accepted the frame" sends an operator
    /// hunting for a relay outage that does not exist.
    ///
    /// The relay URL here is never dialed — the size gate fires first — which
    /// is exactly the property under test.
    ///
    /// Time is PAUSED, so the elapsed reading counts backoff sleeps and
    /// nothing else. Wall-clock would measure the real CPU cost of sealing a
    /// 256 KiB frame in a debug build (~90 ms) and drown the signal.
    #[tokio::test(start_paused = true)]
    async fn a_locally_refused_frame_is_not_retried() {
        let channel = crate::ritual_net::GroupChannel::new(
            crate::dial::Dialer::direct(),
            vec!["ws://127.0.0.1:1".to_string()],
            [7u8; 32],
        );
        let cfg = cfg();
        // comfortably past DEFAULT_SIZE_BUDGET once base64 has had its way
        let frame = crate::supervisor::GroupFrame {
            ciphertext: vec![0x5au8; 256 * 1024],
            exporter: [3u8; 32],
            stamp: None,
        };
        let (_stop_tx, mut stop) = watch::channel(false);

        let started = tokio::time::Instant::now();
        let outcome = publish_with_backoff(&channel, &frame, &cfg, &mut stop).await;
        let elapsed = started.elapsed();

        let Err(PublishStall::Permanent(why)) = outcome else {
            panic!("an over-budget frame must be a PERMANENT refusal, got {outcome:?}");
        };
        assert!(
            why.contains("exceeds"),
            "the reason must name the actual cause, not a relay condition: {why}"
        );
        assert!(
            elapsed < cfg.retry_base,
            "the refusal took {elapsed:?} — it was retried on a backoff that cannot \
             change a locally deterministic verdict"
        );
    }

    /// A relay that is merely unreachable is the opposite case and must keep
    /// its retries: that verdict CAN change on its own.
    #[tokio::test]
    async fn an_empty_pool_stays_a_transient_stall() {
        let channel = crate::ritual_net::GroupChannel::new(
            crate::dial::Dialer::direct(),
            Vec::new(),
            [7u8; 32],
        );
        let frame = crate::supervisor::GroupFrame {
            ciphertext: vec![0u8; 32],
            exporter: [3u8; 32],
            stamp: None,
        };
        let (_stop_tx, mut stop) = watch::channel(false);
        let outcome = publish_with_backoff(&channel, &frame, &cfg(), &mut stop).await;
        assert!(
            matches!(outcome, Err(PublishStall::Transient)),
            "an empty pool can refill — it must not be classed permanent: {outcome:?}"
        );
    }

    /// M8: a commit recorded with its carrier stamp is framed for a
    /// publish AT that stamp — the resend keys identically to the original.
    #[test]
    fn a_commits_frame_carries_its_recorded_stamp() {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        let mut walter = MlsMember::new(&SigningKey::from_bytes(&[1u8; 32]), "walter").expect("w");
        walter.create_group().expect("group");
        let chan = MlsChannel::new(walter);
        let env = |body: molt_core::WorkspaceEvent| molt_core::EventEnvelope {
            prev_seq: 0,
            seq: 1,
            ts: 1,
            by: "walter".to_string(),
            body,
        };
        let plain = chan.group_frame(&env(molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(
            molt_core::MessageId([1u8; 16]),
            "walter",
            "x",
            1,
        ))));
        assert_eq!(plain.expect("frame").stamp, None, "an application frame is stamped now");
        let commit = chan
            .group_frame(&env(molt_core::WorkspaceEvent::MlsCommit { commit: "00".to_string(), stamp: 1234 }));
        // a junk commit does not frame (no epoch to seal under) — only the
        // stamp plumbing is under test, so read it off the event directly
        assert!(commit.is_none() || commit.map(|f| f.stamp) == Some(Some(1234)));
    }

    /// **A commit RESEND stays sealed at its OWN epoch
    /// (`detached_reattach.md` §7).** Sealing resends "one epoch back"
    /// stranded every laggard ≥2 epochs behind: after a second commit, the
    /// first commit's re-offer wore an exporter its laggard never had, and
    /// the guarantee's repair path could not repair. The ring now labels
    /// each retained exporter with its epoch and a re-framed commit picks
    /// the label its own bytes name.
    #[tokio::test]
    async fn a_resent_commit_stays_sealed_at_its_own_epoch() {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut alice = MlsMember::new(&key(11), "alice").expect("alice");
        let bob = MlsMember::new(&key(12), "bob").expect("bob");
        let cara = MlsMember::new(&key(13), "cara").expect("cara");
        alice.create_group().expect("group");
        let _welcome = alice
            .add_members(&[
                bob.key_package().expect("bob kp"),
                cara.key_package().expect("cara kp"),
            ])
            .expect("add")
            .expect("a welcome");
        // the exporter of the epoch C1 will be MADE at — every laggard still
        // on this epoch holds exactly this secret
        let e_c1 = alice.exporter_secret().expect("pre-C1 exporter");
        let cara2 = MlsMember::new(&key(14), "cara").expect("cara's 2nd device");
        let (c1, _w1) = alice
            .restore_member("cara", &cara2.key_package().expect("kp"))
            .expect("re-key 1");
        let e_c2 = alice.exporter_secret().expect("pre-C2 exporter");
        let cara3 = MlsMember::new(&key(15), "cara").expect("cara's 3rd device");
        let (c2, _w2) = alice
            .restore_member("cara", &cara3.key_package().expect("kp"))
            .expect("re-key 2");
        assert_ne!(e_c1, e_c2, "two epochs, two exporters");

        let env = |seq: u64, body: molt_core::WorkspaceEvent| molt_core::EventEnvelope {
            prev_seq: seq - 1,
            seq,
            ts: 1_751_000_000,
            by: "alice".to_string(),
            body,
        };
        let chan = crate::supervisor::MlsChannel::new(alice);
        let f1 = chan
            .group_frame(&env(2, molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(&c1), stamp: 0 }))
            .expect("frame C1");
        assert_eq!(
            f1.exporter, e_c1,
            "a re-framed C1 is sealed under C1's OWN epoch — its laggards can strip it"
        );
        let f2 = chan
            .group_frame(&env(3, molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(&c2), stamp: 0 }))
            .expect("frame C2");
        assert_eq!(f2.exporter, e_c2, "…and C2 under C2's");
    }

    /// **A frame that arrives ahead of its commit is held, not dropped.**
    ///
    /// A recovery re-key is the first thing in this product that puts an MLS
    /// commit on the group channel, and on a broadcast channel the commit and
    /// the frames encrypted after it race. `ingest_one` used to route both
    /// `FutureEpoch` and `EpochAdvanced` into a catch-all `Nothing`: nothing
    /// was held, nothing retried, so the loser of that race was lost.
    ///
    /// The order here is the whole test — the application frame is published
    /// BEFORE the commit that makes it decodable. Publish them the other way
    /// round and it passes with the hold absent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_frame_ahead_of_its_commit_is_held_until_the_commit_lands() {
        use nostr_relay_builder::MockRelay;

        let (alice, bob, commit) = alice_rekeys_cara();

        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let seed = [7u8; 32];
        let alice_chan = crate::ritual_net::GroupChannel::new(
            crate::dial::Dialer::direct(),
            vec![url.clone()],
            seed,
        );
        let alice_mls = MlsChannel::new(alice);

        let env = |seq: u64, body: molt_core::WorkspaceEvent| molt_core::EventEnvelope {
            prev_seq: 0,
            seq,
            ts: 1_751_000_000,
            by: "alice".to_string(),
            body,
        };
        let msg = env(
            1,
            molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage {
                id: molt_core::MessageId([9u8; 16]),
                from: "alice".to_string(),
                body: "spoken past the commit".to_string(),
                ts: 1_751_000_000,
                quote: None,
                quote_id: None,
                channel: molt_core::ChannelRef::Group,
                kind: molt_core::ChatKind::User,
                reactions: std::collections::BTreeMap::new(),
                deleted_by: None,
                file: None,
                thread_op: None,
                operator: None,
                read_by: std::collections::BTreeSet::new(),
            }),
        );
        // encrypted at the NEW epoch — alice merged her own commit already
        let after = alice_mls.group_frame(&msg).expect("frame after the commit");
        let commit_frame = alice_mls
            .group_frame(&env(2, molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(&commit), stamp: 0 }))
            .expect("commit frame");

        let sink = Sink::default();
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let bob_chan =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], seed);
        let handle = spawn_group(
            bob_chan,
            MlsChannel::new(bob),
            GroupNetConfig::fast("bob".into(), vec!["alice".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            sink.clone(),
            wake_rx,
            health_tx,
        );
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;

        // THE ORDER IS THE TEST: the message first, its commit second
        alice_chan
            .publish_frame(&after.exporter, &after.ciphertext)
            .await
            .expect("publish the future-epoch message");
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(
            sink.0.lock().expect("sink").is_empty(),
            "it must NOT be deliverable before its commit — otherwise this \
             test proves nothing about holding it"
        );

        alice_chan
            .publish_frame(&commit_frame.exporter, &commit_frame.ciphertext)
            .await
            .expect("publish the commit");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if !sink.0.lock().expect("sink").is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the held frame was never re-offered after the commit merged"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        handle.shutdown().await;
    }

    /// **B2: an evicted runtime tells the engine and goes quiet.** Alice
    /// re-keys bob's seat for another device; bob's running runtime merges
    /// the commit, reports `evicted(alice)`, and its outbox publishes
    /// nothing after that - a later own envelope stays unpublished.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_evicted_runtime_reports_it_and_publishes_nothing() {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        use nostr_relay_builder::MockRelay;

        #[derive(Clone, Default)]
        struct EvictSink(std::sync::Arc<std::sync::Mutex<Vec<MemberId>>>);
        impl EngineSink for EvictSink {
            async fn deliver(&self, _f: &MemberId, _e: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
                Ok(())
            }
            async fn peer_seen(&self, _m: &MemberId) {}
            async fn send_failed(&self, _m: &MemberId, _r: &str) {}
            async fn evicted(&self, by: &MemberId) {
                self.0.lock().expect("sink").push(by.clone());
            }
        }

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut alice = MlsMember::new(&key(1), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(2), "bob").expect("bob");
        alice.create_group().expect("group");
        let welcome = alice
            .add_members(&[bob.key_package().expect("kp")])
            .expect("add")
            .expect("welcome");
        bob.join_from_welcome(&welcome).expect("bob joins");
        let (commit, _w) = alice
            .restore_member("bob", &MlsMember::new(&key(2), "bob").expect("bob2").key_package().expect("kp"))
            .expect("re-key bob");
        let alice_mls = MlsChannel::new(alice);
        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let seed = [7u8; 32];
        let alice_chan =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], seed);

        let bob_mls = MlsChannel::new(bob);
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        let sink = EvictSink::default();
        let (wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], seed),
            bob_mls.clone(),
            GroupNetConfig::fast("bob".into(), vec!["alice".into()]),
            log.clone(),
            store.clone(),
            sink.clone(),
            wake_rx,
            health_tx,
        );
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let commit_frame = alice_mls
            .group_frame(&molt_core::EventEnvelope {
                prev_seq: 0,
                seq: 1,
                ts: 1_751_000_000,
                by: "alice".to_string(),
                body: molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(&commit), stamp: 0 },
            })
            .expect("commit frame");
        alice_chan
            .publish_frame(&commit_frame.exporter, &commit_frame.ciphertext)
            .await
            .expect("publish the commit");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while sink.0.lock().expect("sink").is_empty() {
            assert!(tokio::time::Instant::now() < deadline, "the eviction never reached the sink");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(*sink.0.lock().expect("sink"), vec!["alice".to_string()]);
        assert!(bob_mls.evicted());

        log.push(molt_core::EventEnvelope { by: "bob".to_string(), ..walter_event(1) });
        let _ = wake.send(1);
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert_eq!(
            store.load().await.group.unwrap_or_default().log_seq,
            0,
            "nothing was published after the eviction"
        );
        assert!(handle.outbox.as_ref().is_some_and(tokio::task::JoinHandle::is_finished), "the outbox stopped");
        handle.shutdown().await;
    }

    /// **G4 (N5.4): a frame still opaque after an epoch advance is COUNTED,
    /// not silently dropped.** "Older than the exporter ring" and "newer
    /// than us" arrive as the same answer on 445 — an unopenable outer
    /// layer — and the retry after the next commit merges is what tells
    /// them apart: what the advance did not open is opaque for good. That
    /// permanent loss must reach the health surface (`opaque_frames`),
    /// because the engine's net_health fold is downstream of exactly this
    /// counter and silence here would read as delivery.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_frame_still_opaque_after_the_advance_is_counted_as_lost() {
        let h = one_opaque_frame(false).await;
        assert!(h.live_opaque >= 1, "a frame stamped after the subscription opened is a live loss");
    }

    /// A rejoiner's day window: an opaque frame stamped before the
    /// subscription opened is history this seat never held keys for -
    /// counted, but not a live loss.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_opaque_frame_from_before_the_subscription_is_history() {
        let h = one_opaque_frame(true).await;
        assert_eq!(h.live_opaque, 0, "history is not a live loss");
    }

    /// Gap 22: a restored device counts a frame stamped before its join as
    /// before this device, not as unreadable.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_restored_device_counts_pre_join_frames_as_before_this_device() {
        let now = crate::ritual_net::now_secs();
        let h = opaque_frames_at(now - 5, &[now - 30], Some(now), 1).await;
        assert_eq!((h.before_join, h.live_opaque), (1, 0), "{h:?}");
    }

    /// A losing branch keeps advancing: its frames are stamped after the
    /// join, so they stay unreadable however late its next commit is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_restored_device_counts_frames_after_its_join_as_unreadable() {
        let now = crate::ritual_net::now_secs();
        let h = opaque_frames_at(now - 60, &[now], Some(now + 150), 1).await;
        assert_eq!((h.before_join, h.live_opaque), (0, 1), "{h:?}");
    }

    /// A device that was not restored counts exactly as before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_device_that_was_not_restored_counts_as_before() {
        let now = crate::ritual_net::now_secs();
        let h = opaque_frames_at(0, &[now - 30], Some(now + 150), 1).await;
        assert_eq!((h.before_join, h.live_opaque), (0, 1), "{h:?}");
    }

    /// The hold is bounded by count and by bytes; the oldest frames go.
    #[test]
    fn the_epoch_hold_evicts_its_oldest_frames_by_count_and_by_bytes() {
        let mut hold = EpochHold::default();
        for at in 0..4 {
            assert!(hold.push("x".repeat(25), at, 100).is_empty(), "exactly the budget fits");
        }
        assert_eq!(hold.push("x".repeat(30), 4, 100), vec![0, 1]);
        assert_eq!(hold.push("x".repeat(200), 5, 100), vec![2, 3, 4, 5], "no frame outgrows the budget");
        assert!(hold.frames.is_empty());
        for at in 0..512 {
            assert!(hold.push("x".into(), at, usize::MAX).is_empty());
        }
        assert_eq!(hold.push("x".into(), 512, usize::MAX), vec![0]);
        assert_eq!(hold.frames.len(), EPOCH_HOLD_MAX);
    }

    /// A frame evicted from the hold is owed, not lost: the sender's fresh
    /// resend is delivered once the commit arrived.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_frame_evicted_from_the_hold_comes_back_with_the_resend() {
        let (alice, bob, commit) = alice_rekeys_cara();
        let (_relay, url) = roomy_relay().await;
        let seed = [7u8; 32];
        let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], seed);
        let alice_chan = chan();
        let alice_mls = MlsChannel::new(alice);
        let env = |seq: u64, body| molt_core::EventEnvelope { prev_seq: 0, seq, ts: 1_751_000_000, by: "alice".into(), body };
        let commit = alice_mls
            .group_frame(&env(1, molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(&commit), stamp: 0 }))
            .expect("commit frame");
        let chat = env(
            2,
            molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(
                molt_core::MessageId([2; 16]),
                "alice",
                "owed",
                1_751_000_000,
            )),
        );
        let sink = Sink::default();
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, mut health_rx) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            chan(),
            MlsChannel::new(bob),
            GroupNetConfig::fast("bob".into(), vec!["alice".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            sink.clone(),
            wake_rx,
            health_tx,
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
        let first = alice_mls.group_frame(&chat).expect("ahead of the commit");
        alice_chan.publish_frame(&first.exporter, &first.ciphertext).await.expect("publish");
        tokio::time::sleep(Duration::from_millis(300)).await;
        for i in 0..EPOCH_HOLD_MAX {
            let body = [u8::try_from(i % 251).expect("small"); 64];
            alice_chan.publish_frame(&[9u8; 32], &body).await.expect("filler");
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while health_rx.borrow_and_update().opaque_frames == 0 {
            assert!(tokio::time::Instant::now() < deadline, "nothing was evicted");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        alice_chan.publish_frame(&commit.exporter, &commit.ciphertext).await.expect("publish the commit");
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(sink.0.lock().expect("sink").is_empty(), "the held copy was the evicted one");
        let again = alice_mls.group_frame(&chat).expect("resend");
        alice_chan.publish_frame(&again.exporter, &again.ciphertext).await.expect("publish the resend");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while sink.0.lock().expect("sink").iter().all(|e| e.seq != 2) {
            assert!(tokio::time::Instant::now() < deadline, "the resend was not delivered");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        handle.shutdown().await;
    }

    /// Pre-join frames pushed out of a full hold are before this device too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn pre_join_frames_evicted_from_a_full_hold_are_before_this_device() {
        let now = crate::ritual_net::now_secs();
        let frames = vec![now - 30; EPOCH_HOLD_MAX + 3];
        let h = opaque_frames_at(now - 5, &frames, None, 3).await;
        assert_eq!((h.before_join, h.live_opaque), (h.opaque_frames, 0), "{h:?}");
    }

    /// An echo lands in the window the seats listen to, whatever stamp the
    /// triggering frame carried.
    #[test]
    fn an_echo_is_stamped_inside_the_current_window() {
        let day = crate::envelope::H_WINDOW;
        let now = 20_000 * day + 600;
        assert_eq!(echo_stamp(now - 60, now), now - 60, "the frame's own stamp");
        for at in [0, now - 601, now + 1, now + day, u64::MAX] {
            assert_eq!(echo_stamp(at, now), now, "stamp {at}");
        }
    }

    /// The join time is the boundary itself; 0 dates nothing before it.
    #[test]
    fn the_join_time_is_the_boundary() {
        assert!(before_join(1_000, 999));
        assert!(!before_join(1_000, 1_000));
        assert!(!before_join(0, 0));
    }

    /// Bob (joined by Welcome; restored at `joined_at`, 0 = not restored)
    /// subscribes and meets frames no epoch opens stamped `frames`, then
    /// the commit stamped `commit_at` whose retry proves them lost; waits
    /// for `counted` lost frames.
    async fn opaque_frames_at(joined_at: u64, frames: &[u64], commit_at: Option<u64>, counted: u64) -> GroupHealth {
        let (alice, bob, commit) = alice_rekeys_cara();
        let (_relay, url) = roomy_relay().await;
        let seed = [7u8; 32];
        let alice_chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], seed);
        let commit_frame = MlsChannel::new(alice)
            .group_frame(&molt_core::EventEnvelope {
                prev_seq: 0,
                seq: 1,
                ts: 1_751_000_000,
                by: "alice".to_string(),
                body: molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(&commit), stamp: 0 },
            })
            .expect("commit frame");
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, mut health_rx) = watch::channel(GroupHealth::default());
        let bob_chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], seed);
        let handle = spawn_group(
            bob_chan,
            MlsChannel::new(bob),
            GroupNetConfig::fast("bob".into(), vec!["alice".into()]).joined_at(joined_at),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            Sink::default(),
            wake_rx,
            health_tx,
        );
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        for (i, at) in frames.iter().enumerate() {
            let body = [u8::try_from(i % 251).expect("small"); 64];
            alice_chan.publish_frame_at(&[9u8; 32], &body, *at).await.expect("publish an alien frame");
        }
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        if let Some(at) = commit_at {
            alice_chan
                .publish_frame_at(&commit_frame.exporter, &commit_frame.ciphertext, at)
                .await
                .expect("publish the commit");
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        while health_rx.borrow_and_update().opaque_frames < counted {
            assert!(tokio::time::Instant::now() < deadline, "the opaque frames were never counted");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let h = health_rx.borrow().clone();
        handle.shutdown().await;
        h
    }

    /// **The 445 carrier stamp never picks the commit winner** (audit #9,
    /// decided 2026-10-11). Two concurrent commits reach a bystander's
    /// runtime, the losing one under the EARLIER stamp and then once more
    /// re-published earlier still; the bystander must end on the
    /// lower-digest commit in either arrival order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_carrier_stamp_never_picks_the_commit_winner() {
        for loser_first in [true, false] {
            carrier_race(loser_first).await;
        }
    }

    async fn carrier_race(loser_first: bool) {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        use nostr_relay_builder::MockRelay;
        use sha2::Digest as _;

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut alice = MlsMember::new(&key(21), "alice").expect("alice");
        let mut bob = MlsMember::new(&key(22), "bob").expect("bob");
        let mut cara = MlsMember::new(&key(23), "cara").expect("cara");
        let dave = MlsMember::new(&key(24), "dave").expect("dave");
        let erin = MlsMember::new(&key(25), "erin").expect("erin");
        alice.create_group().expect("group");
        let welcome = alice
            .add_members(&[
                bob.key_package().expect("kp"),
                cara.key_package().expect("kp"),
                dave.key_package().expect("kp"),
                erin.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("a welcome");
        bob.join_from_welcome(&welcome).expect("bob joins");
        cara.join_from_welcome(&welcome).expect("cara joins");
        let dave2 = MlsMember::new(&key(24), "dave").expect("dave2");
        let erin2 = MlsMember::new(&key(25), "erin").expect("erin2");
        let (commit_a, _) = alice
            .restore_member("dave", &dave2.key_package().expect("kp"))
            .expect("alice re-keys dave");
        let (commit_c, _) = cara
            .restore_member("erin", &erin2.key_package().expect("kp"))
            .expect("cara re-keys erin");
        let (alice, cara) = (MlsChannel::new(alice), MlsChannel::new(cara));
        let a_wins = sha2::Sha256::digest(&commit_a) < sha2::Sha256::digest(&commit_c);
        let ((winner, w_commit, w_name), (loser, l_commit)) = if a_wins {
            ((&alice, &commit_a, "alice"), (&cara, &commit_c))
        } else {
            ((&cara, &commit_c, "cara"), (&alice, &commit_a))
        };
        let env = |by: &str, body: molt_core::WorkspaceEvent| molt_core::EventEnvelope {
            prev_seq: 0,
            seq: 1,
            ts: 1_751_000_000,
            by: by.to_string(),
            body,
        };
        let now = crate::ritual_net::now_secs();
        let commit_frame = |chan: &MlsChannel, by: &str, c: &[u8], stamp: u64| {
            chan.group_frame(&env(by, molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(c), stamp }))
                .expect("commit frame")
        };
        let w_frame = commit_frame(winner, w_name, w_commit, now - 10);
        let l_frame = commit_frame(loser, "loser", l_commit, now - 20);
        let probe = winner
            .group_frame(&env(
                w_name,
                molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(
                    molt_core::MessageId([3u8; 16]),
                    w_name,
                    "one group",
                    1,
                )),
            ))
            .expect("probe frame");

        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let seed = [8u8; 32];
        let pub_chan =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], seed);
        let sink = Sink::default();
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let bob_chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], seed);
        let handle = spawn_group(
            bob_chan,
            MlsChannel::new(bob),
            GroupNetConfig::fast("bob".into(), vec!["alice".into(), "cara".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            sink.clone(),
            wake_rx,
            health_tx,
        );
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;

        let order = if loser_first {
            [(&l_frame, now - 20), (&w_frame, now - 10), (&l_frame, now - 40)]
        } else {
            [(&w_frame, now - 10), (&l_frame, now - 20), (&l_frame, now - 40)]
        };
        for (frame, stamp) in order {
            pub_chan
                .publish_frame_at(&frame.exporter, &frame.ciphertext, stamp)
                .await
                .expect("publish a commit");
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
        pub_chan
            .publish_frame(&probe.exporter, &probe.ciphertext)
            .await
            .expect("publish the probe");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if !sink.0.lock().expect("sink").is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "loser_first={loser_first}: bob is not on the lower-digest branch"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        handle.shutdown().await;
    }

    /// **The winner echo keystone** (`rekey_binding_plan.md` §4.1, R6): two
    /// re-keys of one seat at one epoch. Petra merged walter's X and reads
    /// relay A only; sara's K_S, the lower digest, sits on relay B only.
    /// Walter reads both: he rewinds onto K_S and echoes it on his relays, so
    /// petra ends on K_S too. Without the echo nothing carries K_S to A.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_winner_crosses_to_a_seat_only_a_bridging_seat_reaches() {
        use crate::mls::{CommitKey, MlsMember};
        use ed25519_dalek::SigningKey;
        use nostr_relay_builder::MockRelay;

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(31), "walter").expect("walter");
        let mut petra = MlsMember::new(&key(32), "petra").expect("petra");
        let mut sara = MlsMember::new(&key(33), "sara").expect("sara");
        let dora = MlsMember::new(&key(34), "dora").expect("dora");
        walter.create_group().expect("group");
        let welcome = walter
            .add_members(&[
                petra.key_package().expect("kp"),
                sara.key_package().expect("kp"),
                dora.key_package().expect("kp"),
            ])
            .expect("add")
            .expect("a welcome");
        petra.join_from_welcome(&welcome).expect("petra joins");
        sara.join_from_welcome(&welcome).expect("sara joins");
        let at = walter.epoch();
        let exporter_at = walter.exporter_secret().expect("exporter");
        // drawn anew together until sara's is the lower one, every other time
        let (walter_at, sara_at) = (walter.snapshot().expect("snapshot"), sara.snapshot().expect("snapshot"));
        let draw = |at: &[u8]| {
            let mut m = MlsMember::restore(at).expect("restore");
            let kp = MlsMember::new(&key(34), "dora").expect("d").key_package().expect("kp");
            let (commit, _) = m.restore_member("dora", &kp).expect("re-keys dora");
            (m, commit)
        };
        let ((walter, x), (sara, k_s)) = std::iter::repeat_with(|| (draw(&walter_at), draw(&sara_at)))
            .find(|(w, s)| CommitKey::new(&s.1) < CommitKey::new(&w.1))
            .expect("endless");
        assert!(matches!(petra.decrypt(&x), Ok(crate::mls::MlsIncoming::Commit { .. })), "petra on X");
        assert_eq!(walter.epoch(), at + 1);

        let relay_a = MockRelay::run().await.expect("relay a");
        let relay_b = MockRelay::run().await.expect("relay b");
        let (url_a, url_b) = (relay_a.url().await.to_string(), relay_b.url().await.to_string());
        let seed = [9u8; 32];
        let chan = |urls: Vec<String>| crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), urls, seed);
        let petra = std::sync::Arc::new(std::sync::Mutex::new(petra));
        let walter = std::sync::Arc::new(std::sync::Mutex::new(walter));
        let mut handles = Vec::new();
        for (me, mls, urls) in [
            ("walter", walter.clone(), vec![url_a.clone(), url_b.clone()]),
            ("petra", petra.clone(), vec![url_a.clone()]),
        ] {
            let (_wake, wake_rx) = watch::channel(0u64);
            let (health_tx, _health) = watch::channel(GroupHealth::default());
            handles.push(spawn_group(
                chan(urls),
                MlsChannel::from_shared(mls),
                GroupNetConfig::fast(me.into(), vec!["walter".into(), "petra".into(), "sara".into()]),
                crate::MemLog::default(),
                crate::MemStateStore::default(),
                NullSink,
                wake_rx,
                health_tx,
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        chan(vec![url_b])
            .publish_frame(&exporter_at, &k_s)
            .await
            .expect("sara publishes K_S on b");
        let want = sara.exporter_secret().expect("sara's exporter");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while petra.lock().expect("petra").exporter_secret().ok() != Some(want) {
            assert!(tokio::time::Instant::now() < deadline, "petra stayed on X: nobody carried K_S to relay a");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        // the echoes came back to both: no-ops, nobody moved past K_S
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        for seat in [&walter, &petra] {
            let m = seat.lock().expect("seat");
            assert_eq!((m.epoch(), m.exporter_secret().ok()), (at + 1, Some(want)), "{}", m.name());
        }
        for h in handles {
            h.shutdown().await;
        }
    }

    /// Walter and petra in one group with zoe (who never runs), on `url`:
    /// walter's runtime with a 300 ms resend round, petra's member shared.
    struct BehindPair {
        walter: GroupHandle,
        walter_log: crate::MemLog,
        store: crate::MemStateStore,
        wake: watch::Sender<u64>,
        health: watch::Receiver<GroupHealth>,
        petra: std::sync::Arc<std::sync::Mutex<crate::mls::MlsMember>>,
    }

    impl BehindPair {
        fn branch(&self) -> crate::GroupBranch {
            self.petra.lock().expect("petra").branch()
        }
    }

    fn behind_pair(url: &str) -> BehindPair {
        behind_pair_with(url, 300, 0)
    }

    /// `joined_at`: walter's restore join, 0 = not restored.
    fn behind_pair_with(url: &str, resend_ms: u64, joined_at: u64) -> BehindPair {
        use crate::mls::MlsMember;
        let key = |s: u8| ed25519_dalek::SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(51), "walter").expect("walter");
        let petra = MlsMember::new(&key(52), "petra").expect("petra");
        let zoe = MlsMember::new(&key(53), "zoe").expect("zoe");
        walter.create_group().expect("group");
        let welcome = walter
            .add_members(&[petra.key_package().expect("kp"), zoe.key_package().expect("kp")])
            .expect("add")
            .expect("a welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");
        let walter_log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        let (wake, wake_rx) = watch::channel(0u64);
        let (health_tx, health) = watch::channel(GroupHealth::default());
        let walter = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.to_string()], [7u8; 32]),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into(), "zoe".into()])
                .joined_at(joined_at)
                .with_resend(std::time::Duration::from_millis(resend_ms), std::time::Duration::from_secs(5)),
            walter_log.clone(),
            store.clone(),
            NullSink,
            wake_rx,
            health_tx,
        );
        BehindPair { walter, walter_log, store, wake, health, petra: std::sync::Arc::new(std::sync::Mutex::new(petra)) }
    }

    fn spawn_petra(
        url: &str,
        petra: &std::sync::Arc<std::sync::Mutex<crate::mls::MlsMember>>,
    ) -> (GroupHandle, watch::Sender<u64>) {
        let (wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.to_string()], [7u8; 32]),
            MlsChannel::from_shared(petra.clone()),
            GroupNetConfig::fast("petra".into(), vec!["walter".into(), "zoe".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            NullSink,
            wake_rx,
            health_tx,
        );
        (handle, wake)
    }

    async fn behind_is(health: &watch::Receiver<GroupHealth>, want: bool, secs: u64, what: &str) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
        while health.borrow().mls_behind != want {
            assert!(tokio::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Walter publishes his event `seq`.
    fn walter_sends(pair: &BehindPair, seq: u64) {
        pair.walter_log.push(walter_event(seq));
        pair.wake.send_modify(|n| *n += 1);
    }

    /// **`mls_behind` is the real thing** (gap 12): petra acked walter at
    /// this epoch, then re-keyed without him and speaks at the next one.
    /// Walter, his frames unacked, holds hers past a resend round: behind.
    /// The missed commit opens the frame and clears it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn mls_behind_rises_on_a_missed_commit_and_clears_with_it() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair(&url);
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        walter_sends(&pair, 1);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.publish_ack(sheet_at(1_000, 1..=1), pair.branch());
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.shutdown().await;
        let zoe_kp = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[53; 32]), "zoe")
            .expect("zoe")
            .key_package()
            .expect("kp");
        let (commit, _w) = pair.petra.lock().expect("petra").restore_member("zoe", &zoe_kp).expect("petra re-keys zoe");
        let petra = MlsChannel::from_shared(pair.petra.clone());
        let commit_frame = petra
            .group_frame(&molt_core::EventEnvelope {
                prev_seq: 0,
                seq: 1,
                ts: 1_751_000_000,
                by: "petra".to_string(),
                body: molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(&commit), stamp: 0 },
            })
            .expect("commit frame");
        let chat = petra.group_frame(&molt_core::EventEnvelope { by: "petra".to_string(), ..walter_event(2) }).expect("chat");
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);
        chan.publish_frame(&chat.exporter, &chat.ciphertext).await.expect("petra speaks at the next epoch");
        walter_sends(&pair, 2);
        behind_is(&pair.health, true, 15, "walter never read as behind").await;
        chan.publish_frame(&commit_frame.exporter, &commit_frame.ciphertext).await.expect("the commit");
        behind_is(&pair.health, false, 15, "the commit opened the frame, yet behind stayed").await;
        pair.walter.shutdown().await;
    }

    /// **A junk frame alone online is no lag:** nobody acked at this epoch,
    /// so walter's unacked frames say nothing about his key.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_junk_frame_alone_online_is_not_mls_behind() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair(&url);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        walter_sends(&pair, 1);
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]);
        chan.publish_frame(&[9u8; 32], &[0x5au8; 64]).await.expect("the junk frame");
        // the cursor reaches the store on its save interval
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        assert!(!pair.health.borrow().mls_behind, "a junk frame alone raised mls_behind");
        pair.walter.shutdown().await;
    }

    /// A sheet leaves only on the branch its windows were read at, and one
    /// that did not leave is told, also when no relay took it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sheet_that_did_not_leave_is_told() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair(&url);
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        let pause = || tokio::time::sleep(std::time::Duration::from_secs(2));
        pause().await;
        let before = pair.branch();
        petra_rt.publish_ack(sheet_at(1_000, 1..=1), before);
        pause().await;
        assert!(!petra_rt.take_ack_lost(), "it left");
        let zoe = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[53; 32]), "zoe").expect("zoe");
        pair.petra.lock().expect("petra").restore_member("zoe", &zoe.key_package().expect("kp")).expect("re-key");
        petra_rt.publish_ack(sheet_at(1_001, 1..=1), before);
        pause().await;
        assert!(petra_rt.take_ack_lost(), "read before the re-key");
        assert!(!petra_rt.take_ack_lost(), "told once");
        petra_rt.shutdown().await;
        let (petra_rt, _pw) = spawn_petra("ws://127.0.0.1:9", &pair.petra);
        petra_rt.publish_ack(sheet_at(1_002, 1..=1), pair.branch());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        while !petra_rt.take_ack_lost() {
            assert!(tokio::time::Instant::now() < deadline, "no relay took it");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        petra_rt.shutdown().await;
        pair.walter.shutdown().await;
    }

    /// A sheet said again while no relay takes it costs one own generation,
    /// a changed one another; it leaves with the first try a relay takes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sheet_said_again_is_not_encrypted_again() {
        let (url, up, _relay) = flaky_relay().await;
        let pair = behind_pair(&url);
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        let sent = || pair.petra.lock().expect("petra").own_generation();
        let before = sent();
        let say = |at: u64, through: u64| {
            petra_rt.publish_ack(sheet_at(at, 1..=through), pair.branch());
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
            let rt = &petra_rt;
            async move {
                while !rt.take_ack_lost() {
                    assert!(tokio::time::Instant::now() < deadline, "never told");
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }
        };
        for at in 0..20 {
            say(1_000 + at, 1).await;
        }
        assert_eq!(sent() - before, 1);
        say(1_020, 2).await;
        assert_eq!(sent() - before, 2);
        up.store(true, std::sync::atomic::Ordering::SeqCst);
        // walter listens again, or he would not see it live
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        walter_sends(&pair, 1);
        walter_sends(&pair, 2);
        petra_rt.publish_ack(sheet_at(1_021, 1..=2), pair.branch());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        while pair.store.load().await.outbound.get("petra").map_or(0, |c| c.acked_floor) < 2 {
            assert!(tokio::time::Instant::now() < deadline, "walter never read it");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(!petra_rt.take_ack_lost(), "it left");
        assert_eq!(sent() - before, 2);
        petra_rt.publish_ack(sheet_at(1_022, 1..=2), pair.branch());
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        assert_eq!(sent() - before, 3, "one that left is not sent twice");
        petra_rt.shutdown().await;
        pair.walter.shutdown().await;
    }

    /// **A quiet seat is no lag** (gap 12, both halves): petra acked walter
    /// at this epoch and went away; a frame stands unreadable, but walter
    /// sent nothing since, so nothing of his goes unacked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_quiet_seat_with_an_unreadable_frame_is_not_mls_behind() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair(&url);
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        walter_sends(&pair, 1);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.publish_ack(sheet_at(1_000, 1..=1), pair.branch());
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.shutdown().await;
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]);
        chan.publish_frame(&[9u8; 32], &[0x5au8; 64]).await.expect("the unreadable frame");
        // the cursor reaches the store on its save interval
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        assert!(!pair.health.borrow().mls_behind, "a quiet seat read as behind");
        pair.walter.shutdown().await;
    }

    /// Walter, acked at this epoch by petra who then left, holds an
    /// unreadable frame; the log ends with entries of petra's, after his own
    /// unacked one if `own_unacked`. What the health says a resend round and a
    /// cursor save later.
    async fn behind_with_foreign_entries(own_unacked: bool) -> bool {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair(&url);
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        walter_sends(&pair, 1);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.publish_ack(sheet_at(1_000, 1..=1), pair.branch());
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.shutdown().await;
        if own_unacked {
            walter_sends(&pair, 2);
        }
        for seq in 3..=5 {
            pair.walter_log.push(molt_core::EventEnvelope { by: "petra".to_string(), ..walter_event(seq) });
        }
        pair.wake.send_modify(|n| *n += 1);
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]);
        chan.publish_frame(&[9u8; 32], &[0x5au8; 64]).await.expect("the unreadable frame");
        // the cursor reaches the store on its save interval
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let behind = pair.health.borrow().mls_behind;
        pair.walter.shutdown().await;
        behind
    }

    /// **A quiet group is no lag:** peers' entries above the acked floor are
    /// nothing walter sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn foreign_entries_above_the_acked_floor_are_not_mls_behind() {
        assert!(!behind_with_foreign_entries(false).await, "peers' entries counted as walter's unacked frames");
    }

    /// The same log with one own frame unacked below them: behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_own_unacked_frame_below_foreign_entries_is_mls_behind() {
        assert!(behind_with_foreign_entries(true).await, "a seat truly behind said nothing");
    }

    /// **An ack clears it:** petra acked, went away, a junk frame stands
    /// and walter's frames go unacked (behind); petra comes back and acks:
    /// walter holds the group's key, so the flag clears with the junk held.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_peer_ack_clears_mls_behind() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair(&url);
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        walter_sends(&pair, 1);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.publish_ack(sheet_at(1_000, 1..=1), pair.branch());
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.shutdown().await;
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);
        chan.publish_frame(&[9u8; 32], &[0x5au8; 64]).await.expect("the junk frame");
        walter_sends(&pair, 2);
        behind_is(&pair.health, true, 15, "unacked with a peer heard before: behind").await;
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        petra_rt.publish_ack(sheet_at(2_000, 1..=2), pair.branch());
        behind_is(&pair.health, false, 20, "petra's ack never cleared it").await;
        petra_rt.shutdown().await;
        pair.walter.shutdown().await;
    }

    /// **One ack is no pass for good:** petra acks while a junk frame
    /// stands, then goes away; frames walter cannot read keep coming and his
    /// own go unacked: behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_ack_beside_a_held_frame_does_not_silence_mls_behind() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair(&url);
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        walter_sends(&pair, 1);
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]);
        chan.publish_frame(&[9u8; 32], &[0x5au8; 64]).await.expect("the first junk frame");
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.publish_ack(sheet_at(1_000, 1..=1), pair.branch());
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.shutdown().await;
        assert!(!pair.health.borrow().mls_behind, "petra acked");
        walter_sends(&pair, 2);
        chan.publish_frame(&[9u8; 32], &[0x5bu8; 64]).await.expect("the next one");
        behind_is(&pair.health, true, 15, "the old ack silenced it").await;
        pair.walter.shutdown().await;
    }

    /// **A seat that opens a peer's frames is not behind**, though a junk
    /// frame stands and its own frames go unacked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_seat_that_reads_a_peer_is_not_mls_behind() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair_with(&url, 3_000, 0);
        let (petra_rt, _pw) = spawn_petra(&url, &pair.petra);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        walter_sends(&pair, 1);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.publish_ack(sheet_at(1_000, 1..=1), pair.branch());
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        petra_rt.shutdown().await;
        let chat = MlsChannel::from_shared(pair.petra.clone())
            .group_frame(&molt_core::EventEnvelope { by: "petra".to_string(), ..walter_event(1) })
            .expect("chat");
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]);
        walter_sends(&pair, 2);
        chan.publish_frame(&[9u8; 32], &[0x5au8; 64]).await.expect("the junk frame");
        chan.publish_frame(&chat.exporter, &chat.ciphertext).await.expect("petra speaks");
        // past a resend round and the cursor's save interval
        tokio::time::sleep(std::time::Duration::from_secs(12)).await;
        assert!(!pair.health.borrow().mls_behind, "a seat reading its peer read as behind");
        pair.walter.shutdown().await;
    }

    /// **A restored device no peer ever acked** at the epoch it joined says
    /// so once frames it cannot read stand past a resend round.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_restored_device_never_acked_is_mls_behind() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let pair = behind_pair_with(&url, 300, 1);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        walter_sends(&pair, 1);
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]);
        chan.publish_frame(&[9u8; 32], &[0x5au8; 64]).await.expect("an unreadable frame");
        behind_is(&pair.health, true, 15, "the stranded device said nothing").await;
        pair.walter.shutdown().await;
    }

    /// Bob's runtime meets one frame no epoch opens, then the commit whose
    /// retry proves it lost; `historic` publishes that frame before bob
    /// subscribes, stamped ten minutes back.
    async fn one_opaque_frame(historic: bool) -> GroupHealth {
        use nostr_relay_builder::MockRelay;

        let (alice, bob, commit) = alice_rekeys_cara();

        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let seed = [7u8; 32];
        let alice_chan = crate::ritual_net::GroupChannel::new(
            crate::dial::Dialer::direct(),
            vec![url.clone()],
            seed,
        );
        let alice_mls = MlsChannel::new(alice);
        let commit_frame = alice_mls
            .group_frame(&molt_core::EventEnvelope {
                prev_seq: 0,
                seq: 1,
                ts: 1_751_000_000,
                by: "alice".to_string(),
                body: molt_core::WorkspaceEvent::MlsCommit { commit: hex::encode(&commit), stamp: 0 },
            })
            .expect("commit frame");

        if historic {
            alice_chan
                .publish_frame_at(&[9u8; 32], &[0x5au8; 64], crate::ritual_net::now_secs() - 600)
                .await
                .expect("publish the historic alien frame");
        }
        let sink = Sink::default();
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, mut health_rx) = watch::channel(GroupHealth::default());
        let bob_chan =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], seed);
        let handle = spawn_group(
            bob_chan,
            MlsChannel::new(bob),
            GroupNetConfig::fast("bob".into(), vec!["alice".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            sink,
            wake_rx,
            health_tx,
        );
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;

        // a frame under an exporter NO group epoch ever derives: unopenable
        // now, unopenable after any advance — the laggard-past-the-ring shape
        if !historic {
            alice_chan
                .publish_frame(&[9u8; 32], &[0x5au8; 64])
                .await
                .expect("publish the alien frame");
        }
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        // …then the commit that advances bob's epoch and triggers the retry
        alice_chan
            .publish_frame(&commit_frame.exporter, &commit_frame.ciphertext)
            .await
            .expect("publish the commit");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if health_rx.borrow_and_update().opaque_frames >= 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the permanently opaque frame was never counted as lost"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let h = health_rx.borrow().clone();
        handle.shutdown().await;
        h
    }

    /// The first replay reads as catching up until the relay is through it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_first_replay_reads_as_catching_up_until_the_relay_is_through() {
        use nostr_relay_builder::builder::{PolicyResult, QueryPolicy, RelayBuilder};
        use nostr_relay_builder::prelude::{BoxedFuture, Filter};

        #[derive(Debug)]
        struct SlowReq;
        impl QueryPolicy for SlowReq {
            fn admit_query<'a>(
                &'a self,
                _query: &'a Filter,
                _addr: &'a std::net::SocketAddr,
            ) -> BoxedFuture<'a, PolicyResult> {
                Box::pin(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    PolicyResult::Accept
                })
            }
        }
        let relay = nostr_relay_builder::LocalRelay::new(RelayBuilder::default().query_policy(SlowReq));
        relay.run().await.expect("relay");
        let url = relay.url().await.to_string();
        let mut alice = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]), "alice")
            .expect("alice");
        alice.create_group().expect("group");
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, mut health_rx) = watch::channel(GroupHealth::default());
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]);
        let handle = spawn_group(
            chan,
            MlsChannel::new(alice),
            GroupNetConfig::fast("alice".into(), Vec::new()),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            NullSink,
            wake_rx,
            health_tx,
        );
        health_rx.changed().await.expect("the first health report");
        assert!(health_rx.borrow_and_update().catching_up, "a fresh subscription is catching up");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        while health_rx.borrow_and_update().catching_up {
            assert!(tokio::time::Instant::now() < deadline, "the replay never finished");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        handle.shutdown().await;
    }

    /// §23: the inbox resumes the persisted page walk and saves its end -
    /// a walk the relay finishes leaves the stored state.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_inbox_resumes_and_saves_the_persisted_page_walk() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let mut alice = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]), "alice")
            .expect("alice");
        alice.create_group().expect("group");
        let store = crate::MemStateStore::default();
        let now = crate::ritual_net::now_secs();
        let walk = molt_core::RelayWalk { key: "445-live-v1".into(), since: None, until: now - 60, newest: Some(now - 30) };
        let mut seeded = TransportState::default();
        seeded.relay_walks.insert(url.clone(), walk);
        seeded.relay_walks.insert("ws://gone.example".into(), molt_core::RelayWalk::default());
        store.save(seeded).await;
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);
        let handle = spawn_group(
            chan,
            MlsChannel::new(alice),
            GroupNetConfig::fast("alice".into(), Vec::new()),
            crate::MemLog::default(),
            store.clone(),
            NullSink,
            wake_rx,
            health_tx,
        );
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !store.load().await.relay_walks.is_empty() {
            assert!(tokio::time::Instant::now() < deadline, "{:?}", store.load().await.relay_walks);
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(crate::relay_runtime::__walks_resumed(&url), 1, "the stored walk was not resumed");
        handle.shutdown().await;
    }

    /// **A stop sent before the tasks first poll must still stop them.**
    ///
    /// The stop rode a `Notify`, and `notify_waiters` wakes only tasks parked
    /// on it AT THAT MOMENT — it does not latch. An engine that builds a
    /// runtime and replaces or shuts it down within the same synchronous
    /// stretch (the recovery path did exactly that) signalled into the void:
    /// the loops had never polled yet, the wake was lost, and the ORPHANED
    /// outbox kept publishing next to its replacement — every group frame of
    /// the rejoiner went out twice.
    ///
    /// On a current-thread runtime the race is deterministic: nothing spawned
    /// has run before `shutdown()` is called, so a signal that does not latch
    /// is GUARANTEED lost — and `shutdown()`, which awaits the outbox, never
    /// returns.
    #[tokio::test(start_paused = true)]
    async fn a_stop_sent_before_the_tasks_first_poll_still_stops_them() {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        let mls = MlsMember::new(&SigningKey::from_bytes(&[9u8; 32]), "walter").expect("mls");
        let channel = crate::ritual_net::GroupChannel::new(
            crate::dial::Dialer::direct(),
            vec!["ws://127.0.0.1:1".to_string()],
            [7u8; 32],
        );
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            channel,
            MlsChannel::from_shared(std::sync::Arc::new(std::sync::Mutex::new(mls))),
            cfg(),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            NullSink,
            wake_rx,
            health_tx,
        );
        // nothing spawned has polled yet — this IS the lost-wakeup window
        let done =
            tokio::time::timeout(std::time::Duration::from_secs(30), handle.shutdown()).await;
        assert!(
            done.is_ok(),
            "the stop was sent before the loops first polled and was lost — \
             the outbox never exits"
        );
    }

    /// The relay accepts a runtime's channel sees after its handle is gone.
    async fn accepts_after_drop(withdraw: bool) -> usize {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        let accepts = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = accepts.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(sock);
            }
        });
        let mls = MlsMember::new(&SigningKey::from_bytes(&[9u8; 32]), "walter").expect("mls");
        let channel = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]);
        let kept = channel.clone();
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            channel,
            MlsChannel::from_shared(std::sync::Arc::new(std::sync::Mutex::new(mls))),
            cfg(),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            NullSink,
            wake_rx,
            health_tx,
        );
        if withdraw {
            handle.withdraw();
        }
        drop(handle);
        // the stub relay hangs up, so the publish fails either way
        let _ = kept.publish_frame(&[0u8; 32], b"frame").await;
        accepts.load(Ordering::SeqCst)
    }

    /// **A withdrawn runtime's channel dials nothing more.** A clone of its
    /// channel (a publish in flight, the file trickle) outlives the handle.
    #[tokio::test]
    async fn a_withdrawn_runtime_closes_its_publish_channel() {
        assert_eq!(accepts_after_drop(true).await, 0, "the withdrawn runtime's channel dialed the relay");
    }

    /// **A runtime dropped without a withdrawal drains.** A clean close or
    /// an added relay drops the handle too; the frame between seal and
    /// relay OK still goes out.
    #[tokio::test]
    async fn a_dropped_runtime_still_publishes_its_in_flight_frame() {
        assert_eq!(accepts_after_drop(false).await, 1, "a plain drop closed the channel");
    }

    /// `who`'s runtime over `url` with `n` own events in the log, its
    /// outbox held asleep from the start (it never reads the log itself).
    fn held_seat(who: &str, url: String, n: u64) -> (GroupHandle, crate::MemStateStore) {
        held_seat_on(crate::dial::Dialer::direct(), who, url, n)
    }

    fn held_seat_on(dialer: crate::dial::Dialer, who: &str, url: String, n: u64) -> (GroupHandle, crate::MemStateStore) {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        __hold_outbox(who, true);
        let mut m = MlsMember::new(&SigningKey::from_bytes(&[5u8; 32]), who).expect("mls");
        m.create_group().expect("group");
        let log = crate::MemLog::default();
        for seq in 1..=n {
            let mut env = walter_event(seq);
            env.by = who.to_string();
            log.push(env);
        }
        let store = crate::MemStateStore::default();
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(dialer, vec![url], [7u8; 32]),
            MlsChannel::new(m),
            GroupNetConfig::fast(who.into(), vec!["petra".into()]),
            log,
            store.clone(),
            NullSink,
            wake_rx,
            health_tx,
        );
        (handle, store)
    }

    async fn cursor(store: &crate::MemStateStore) -> u64 {
        store.load().await.group.unwrap_or_default().log_seq
    }

    /// `who`'s running runtime over `url`, `n` own events in the log, the
    /// cursor seeded from `store`.
    fn seat_on_store(who: &str, url: String, n: u64, store: crate::MemStateStore) -> (GroupHandle, crate::MemLog) {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        let mut m = MlsMember::new(&SigningKey::from_bytes(&[5u8; 32]), who).expect("mls");
        m.create_group().expect("group");
        let log = crate::MemLog::default();
        for seq in 1..=n {
            let mut env = walter_event(seq);
            env.by = who.to_string();
            log.push(env);
        }
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]),
            MlsChannel::new(m),
            GroupNetConfig::fast(who.into(), vec!["petra".into()]),
            log.clone(),
            store,
            NullSink,
            wake_rx,
            health_tx,
        );
        (handle, log)
    }

    /// A relay without the 60-notes-per-minute default.
    async fn roomy_relay() -> (nostr_relay_builder::LocalRelay, String) {
        let relay = nostr_relay_builder::LocalRelay::new(nostr_relay_builder::RelayBuilder::default().rate_limit(
            nostr_relay_builder::builder::RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 },
        ));
        relay.run().await.expect("relay");
        let url = relay.url().await.to_string();
        (relay, url)
    }

    async fn published_reaches(who: &str, n: u64) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        while __outbox_published(who) < n {
            assert!(tokio::time::Instant::now() < deadline, "{who} published {}", __outbox_published(who));
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// F1: **the close does not wait for a backlog.** A round over thousands
    /// of own envelopes is running when the close begins: it ends within
    /// the envelope in flight plus the bounded first-offer tail, the cursor
    /// on disk covers every envelope that went out, and the next start
    /// publishes only the rest - nothing twice.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_close_mid_backlog_returns_after_the_bounded_tail_and_the_restart_republishes_nothing() {
        const N: u64 = 3_000;
        let (_relay, url) = roomy_relay().await;
        __set_outbox_delay("bruno", 5);
        let store = crate::MemStateStore::default();
        let (handle, _log) = seat_on_store("bruno", url.clone(), N, store.clone());
        published_reaches("bruno", 40).await;
        let at_close = __outbox_published("bruno");
        handle.close().await;
        let closed = __outbox_published("bruno");
        assert!(closed < N, "the close waited for the whole backlog");
        assert!(closed - at_close <= 2 + CLOSE_FIRST_OFFERS_MAX, "the close sent {} past its start", closed - at_close);
        assert_eq!(cursor(&store).await, closed, "the cursor misses envelopes that went out");
        __set_outbox_delay("bruno", 0);
        let (again, _log) = seat_on_store("bruno", url, N, store.clone());
        published_reaches("bruno", N).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(__outbox_published("bruno"), N, "the restart republished what had gone out");
        again.shutdown().await;
    }

    /// F2: **a resend round is background.** The trickle yields only to a
    /// round with own envelopes never offered; a rewound remainder below
    /// `offered` keeps the flag down.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_a_first_offer_round_raises_the_busy_flag() {
        for (who, offered, busy) in [("rena", 400u64, false), ("rudi", 0, true)] {
            let (_relay, url) = roomy_relay().await;
            __set_outbox_delay(who, 5);
            let store = crate::MemStateStore::default();
            store
                .update(|s| {
                    s.group = Some(molt_core::GroupCursor { offered, ..Default::default() });
                    true
                })
                .await;
            let (handle, _log) = seat_on_store(who, url, 300, store);
            published_reaches(who, 20).await;
            assert_eq!(*handle.busy.borrow(), busy, "{who}: offered {offered}");
            handle.shutdown().await;
        }
    }

    /// F3: **a rewind does not replay a served checkpoint part**: it is
    /// re-sent only when recorded afresh. A first offer still publishes it.
    #[test]
    fn a_resend_round_skips_served_parts_and_a_first_offer_does_not() {
        let part = molt_core::EventEnvelope {
            body: molt_core::WorkspaceEvent::CheckpointServedPart { blob_hash: "aa".into(), index: 0, total: 1, data: String::new() },
            ..walter_event(5)
        };
        assert!(resend_skips(&part, 9), "rewound: skipped");
        assert!(!resend_skips(&part, 4), "never offered: published");
        let commit = molt_core::EventEnvelope {
            body: molt_core::WorkspaceEvent::MlsCommit { commit: "00".into(), stamp: 0 },
            ..walter_event(5)
        };
        assert!(!resend_skips(&commit, 9), "a commit is re-offered");
        assert!(!resend_skips(&walter_event(5), 9), "chat is owed");
    }

    /// F3 through the real pass: a rewound round (`log_seq` 4, `offered` 9)
    /// skips the served part it offered before and publishes the one above.
    #[tokio::test]
    async fn a_rewound_pass_publishes_past_a_served_part_and_moves_the_cursor_over_it() {
        use crate::mls::{MlsIncoming, MlsMember};
        use ed25519_dalek::SigningKey;
        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(1), "walter").expect("walter");
        let mut petra = MlsMember::new(&key(2), "petra").expect("petra");
        walter.create_group().expect("group");
        let welcome = walter.add_members(&[petra.key_package().expect("kp")]).expect("add").expect("a welcome");
        petra.join_from_welcome(&welcome).expect("petra joins");
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let part = |seq: u64| molt_core::EventEnvelope {
            body: molt_core::WorkspaceEvent::CheckpointServedPart { blob_hash: "aa".into(), index: 0, total: 1, data: String::new() },
            ..walter_event(seq)
        };
        let log = crate::MemLog::default();
        for seq in 1..=10u64 {
            let mut env = match seq {
                5 | 10 => part(seq),
                _ => walter_event(seq),
            };
            if !matches!(seq, 5 | 6 | 10) {
                env.by = "petra".into();
            }
            log.push(env);
        }
        let store = crate::MemStateStore::default();
        store
            .update(|s| {
                s.group = Some(molt_core::GroupCursor { log_seq: 4, offered: 9, ..Default::default() });
                true
            })
            .await;
        let channel =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![relay.url().await.to_string()], [7u8; 32]);
        let cfg = GroupNetConfig::fast("walter".into(), vec!["petra".into()]);
        let (busy, _busy_rx) = watch::channel(false);
        let (_stop_tx, mut stop) = watch::channel(false);
        let (_wake_tx, mut wake) = watch::channel(0u64);
        let mut held = HeldFrame::new();
        let outcome =
            publish_pass(&channel, &MlsChannel::new(walter), &cfg, &log, &store, &NullSink, &mut held, &busy, &mut wake, &mut Round::default(), &watch::channel(OutboxReach::default()).1, &mut stop).await;
        assert!(matches!(outcome, PassOutcome::Done), "{outcome:?}");
        assert_eq!(cursor(&store).await, 10);
        // what reached the relay, read back as petra
        let mut sub = channel.subscribe().await.expect("subscribe");
        let secret = petra.exporter_secret().expect("exporter");
        let mut published = Vec::new();
        while let GroupRecv::Frame { content, .. } = sub.recv(std::time::Duration::from_secs(1)).await {
            let wire = crate::envelope::open_outer(&[secret], &content).expect("outer");
            let MlsIncoming::Application { plaintext, .. } = petra.decrypt(&wire).expect("decrypt") else {
                panic!("not an application frame");
            };
            let env: molt_core::EventEnvelope = serde_json::from_slice(&plaintext).expect("envelope");
            published.push(env.seq);
        }
        // the relay serves in its own order
        published.sort_unstable();
        assert_eq!(published, [6, 10]);
    }

    /// F1: **a hard kill loses at most a save interval.** While a round runs,
    /// the saved cursor never lags the published envelopes by more than
    /// [`CURSOR_SAVE_EVERY`].
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_cursor_on_disk_trails_a_running_round_by_at_most_the_save_interval() {
        let (_relay, url) = roomy_relay().await;
        __set_outbox_delay("berta", 2);
        let store = crate::MemStateStore::default();
        let (handle, _log) = seat_on_store("berta", url, 600, store.clone());
        let mut looks = 0;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
        while __outbox_published("berta") < 500 {
            assert!(tokio::time::Instant::now() < deadline, "the round stalled at {}", __outbox_published("berta"));
            let published = __outbox_published("berta");
            let saved = cursor(&store).await;
            assert!(published.saturating_sub(saved) <= CURSOR_SAVE_EVERY, "published {published}, saved {saved}");
            looks += 1;
            tokio::time::sleep(std::time::Duration::from_millis(7)).await;
        }
        assert!(looks > 10);
        handle.shutdown().await;
    }

    /// F1: **a resend round's remainder is not the close's.** The cursor was
    /// rewound below envelopes already offered: the close publishes only
    /// the ones never offered and leaves the cursor where the owed gap
    /// starts.
    #[tokio::test]
    async fn the_close_offers_only_what_was_never_offered() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let store = crate::MemStateStore::default();
        store
            .update(|s| {
                s.group = Some(molt_core::GroupCursor { log_seq: 10, offered: 50, ..Default::default() });
                true
            })
            .await;
        __hold_outbox("bodo", true);
        let (handle, _log) = seat_on_store("bodo", relay.url().await.to_string(), 53, store.clone());
        handle.close().await;
        assert_eq!(__outbox_published("bodo"), 3, "the rewound remainder went out at the close");
        let cur = store.load().await.group.unwrap_or_default();
        assert_eq!((cur.log_seq, cur.offered), (10, 53));
    }

    /// F1: **the close's first-offer tail is bounded by a count.**
    #[tokio::test]
    async fn the_close_offers_at_most_its_bound() {
        let (_relay, url) = roomy_relay().await;
        let (handle, store) = held_seat("bella", url, 200);
        handle.close().await;
        assert_eq!(__outbox_published("bella"), CLOSE_FIRST_OFFERS_MAX);
        assert_eq!(cursor(&store).await, CLOSE_FIRST_OFFERS_MAX, "the rest is owed from the cursor");
    }

    /// **A clean close publishes what was recorded before it.** The outbox
    /// slept through every append (the seam); the close's final pass reads
    /// the log from the cursor and every own envelope gets a relay OK.
    #[tokio::test]
    async fn a_clean_close_publishes_the_tail_the_outbox_never_read() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let (handle, store) = held_seat("wilma", relay.url().await.to_string(), 5);
        handle.close().await;
        assert_eq!(cursor(&store).await, 5, "the close left recorded envelopes unpublished");
    }

    /// Counter-test: a stop without the close's pass leaves the tail for
    /// the next start.
    #[tokio::test]
    async fn a_plain_shutdown_takes_no_final_pass() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let (handle, store) = held_seat("wendy", relay.url().await.to_string(), 5);
        handle.shutdown().await;
        assert_eq!(cursor(&store).await, 0);
    }

    /// **A publish in flight at the close, then the final pass.** The first
    /// envelope's publish is stuck in the relay's handshake when four more
    /// are recorded and the close begins; the outbox finishes that publish
    /// and the pass sends the four.
    #[tokio::test]
    async fn a_publish_in_flight_at_the_close_is_finished_and_the_pass_sends_the_rest() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let upstream = relay.url().await.to_string().trim_start_matches("ws://").trim_end_matches('/').to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        let (open, dialed) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let (gate, count) = (open.clone(), dialed.clone());
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let (gate, upstream) = (gate.clone(), upstream.clone());
                tokio::spawn(async move {
                    while !gate.load(Ordering::SeqCst) {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    if let Ok(mut server) = tokio::net::TcpStream::connect(&upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });
        let mut m = MlsMember::new(&SigningKey::from_bytes(&[5u8; 32]), "wotan").expect("mls");
        m.create_group().expect("group");
        let log = crate::MemLog::default();
        let mine = |seq: u64| {
            let mut env = walter_event(seq);
            env.by = "wotan".to_string();
            env
        };
        log.push(mine(1));
        let store = crate::MemStateStore::default();
        let (wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]),
            MlsChannel::new(m),
            GroupNetConfig::fast("wotan".into(), vec!["petra".into()]),
            log.clone(),
            store.clone(),
            NullSink,
            wake_rx,
            health_tx,
        );
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while dialed.load(Ordering::SeqCst) == 0 {
            assert!(tokio::time::Instant::now() < deadline, "the first publish never dialed");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // from here the outbox reads nothing more on its own
        __hold_outbox("wotan", true);
        for seq in 2..=5 {
            log.push(mine(seq));
        }
        let _ = wake.send(5);
        let closing = tokio::spawn(handle.close());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        open.store(true, Ordering::SeqCst);
        closing.await.expect("close");
        assert_eq!(cursor(&store).await, 5, "the in-flight publish or the pass after it was lost");
    }

    /// **A withdrawn channel's close dials nothing.** A bound, not the
    /// pass: it holds without the final pass too.
    #[tokio::test]
    async fn a_withdrawn_close_publishes_nothing() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        let accepts = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = accepts.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(sock);
            }
        });
        let (handle, store) = held_seat("wren", url, 3);
        handle.withdraw();
        handle.close().await;
        assert_eq!(accepts.load(Ordering::SeqCst), 0, "a withdrawn close dialed the relay");
        assert_eq!(cursor(&store).await, 0);
    }

    /// **A relay withdrawn at the gate counts as refused** (a bound; it
    /// holds without the final pass too): the close
    /// waits for no consent, publishes nothing and keeps the cursor.
    #[tokio::test]
    async fn a_gate_withdrawn_relay_ends_the_close_at_once() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let keeper = crate::dial::RelayGateKeeper::default();
        let dialer = crate::dial::Dialer::direct().with_gate(keeper.gate());
        let (handle, store) = held_seat_on(dialer, "wiebke", relay.url().await.to_string(), 3);
        let done = tokio::time::timeout(std::time::Duration::from_secs(30), handle.close()).await;
        assert!(done.is_ok(), "the close waited for consent");
        assert_eq!(cursor(&store).await, 0);
    }

    /// A bound (it holds without the final pass too): **a relay that never
    /// answers holds the close for the transport
    /// bounds of ONE attempt, not longer.** The first envelope no relay
    /// took ends the pass; the cursor stays for the next start.
    #[tokio::test(start_paused = true)]
    async fn an_unanswering_relay_holds_the_close_for_one_attempt_only() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            let mut kept = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                kept.push(sock);
            }
        });
        let (handle, store) = held_seat("wanda", url, 5);
        let bounds = crate::timeouts::RelayTimeouts::configured();
        let began = tokio::time::Instant::now();
        handle.close().await;
        let took = began.elapsed();
        assert!(
            took <= bounds.connect + bounds.publish,
            "the close waited {took:?} on one dead relay"
        );
        assert_eq!(cursor(&store).await, 0);
    }

    /// **A fresh incarnation's claim sheet is EVIDENCE, even at floor 0.**
    ///
    /// A rejoiner enters the broadcast mid-stream: it never saw the
    /// sender's early events, so its claim sheet computes a floor of 0 —
    /// truthfully, nothing is proven delivered. `apply_group_ack` then hit
    /// its `floor == old && old > 0` arm and latched NOTHING, so
    /// `group_floor` stayed `None`, the rewind never ran, and the frames
    /// the rejoiner is missing were never republished. It parked its
    /// catch-up on a predecessor that could not arrive and sat there until
    /// the 900 s pathology valve — the §3.1a race, measured 1 run in 4.
    ///
    /// The rule the guard exists for is "a sheet that says NOTHING about us
    /// proves nothing" — and that case is the `window_for(me).is_none()`
    /// early return, not this one. A sheet that DOES speak about us is
    /// evidence the peer is listening, whatever floor it implies.
    #[tokio::test]
    async fn a_fresh_incarnations_sheet_counts_as_evidence_at_floor_zero() {
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        // three own events; the peer accepted only the LAST one (it joined
        // the broadcast after 1 and 2 were published)
        for seq in 1..=3u64 {
            log.push(walter_event(seq));
        }
        let mut window = molt_core::AcceptedWindow::default();
        assert!(window.accept(3), "the rejoiner accepted only the newest");
        let ack = crate::group_ack::GroupAck::new(
            "petra".to_string(),
            std::collections::BTreeMap::from([("walter".to_string(), window)]),
        );

        apply_group_ack(&log, &store, &"walter".to_string(), &"petra".to_string(), &ack).await;

        let state = <crate::MemStateStore as StateStore>::load(&store).await;
        let cursor = state.outbound.get("petra").expect("the sheet spoke about us");
        assert!(
            cursor.ack_seen,
            "a sheet that speaks about us is evidence - without the latch the \
             rewind never runs and the rejoiner's missing frames are never resent"
        );
        assert_eq!(cursor.acked_floor, 0, "…and the floor stays honest: nothing is proven");
        // …which is what makes the rewind reach back and republish the span
        let cfg = GroupNetConfig::fast("walter".into(), vec!["petra".into()]);
        assert_eq!(group_floor(&state, &cfg), Some(0));
    }

    /// **…and the evidence must WAKE the outbox (§3.1a, the losing run).**
    ///
    /// The latch above is inert if nobody re-reads it: the outbox evaluates
    /// its own-ackable tail and — at `floor=None` — goes to sleep on the
    /// log-append wakeup. A rejoiner's FIRST claim sheet arrives moments
    /// later, creates the tail evidence out of thin air, and by definition
    /// never appends to the log. In a quiet republic nothing else does
    /// either, so the stall clock never arms, no rewind republishes the span
    /// the rejoiner's catch-up parked on, and the park sits until its 900 s
    /// valve. This is the capstone's 1-in-4 losing interleaving, made
    /// deterministic: the sheet is sent only after the outbox is provably
    /// idle.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_claim_sheet_wakes_the_idle_outbox() {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        use nostr_relay_builder::MockRelay;

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(1), "walter").expect("walter");
        let petra = MlsMember::new(&key(2), "petra").expect("petra");
        walter.create_group().expect("group");
        let welcome = walter
            .add_members(&[petra.key_package().expect("kp")])
            .expect("add")
            .expect("a welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");

        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let seed = [7u8; 32];
        let chan = |u: &str| {
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![u.into()], seed)
        };

        // walter: two own events already in the log, nobody has ever acked
        let log = crate::MemLog::default();
        for seq in 1..=2u64 {
            log.push(walter_event(seq));
        }
        let (_wake_w, wake_w_rx) = watch::channel(0u64);
        let (health_w, _hw) = watch::channel(GroupHealth::default());
        let walter_handle = spawn_group(
            chan(&url),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()]),
            log,
            crate::MemStateStore::default(),
            Sink::default(),
            wake_w_rx,
            health_w,
        );

        // petra: a receiving runtime (no engine, so nothing acks by itself);
        // keep an MlsChannel clone to frame her claim sheet by hand
        let petra_mls = MlsChannel::new(petra);
        let sink = Sink::default();
        let (_wake_p, wake_p_rx) = watch::channel(0u64);
        let (health_p, _hp) = watch::channel(GroupHealth::default());
        let petra_handle = spawn_group(
            chan(&url),
            petra_mls.clone(),
            GroupNetConfig::fast("petra".into(), vec!["walter".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            sink.clone(),
            wake_p_rx,
            health_p,
        );

        // both published events land on petra…
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while sink.0.lock().expect("sink").len() < 2 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "walter's initial publishes never arrived"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // …and walter's outbox finishes its pass and goes idle (floor=None)
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        // the rejoiner-shaped sheet: it speaks about walter, but proves only
        // the NEWEST event — seq 1 stays own-ackable above floor 0
        let mut window = molt_core::AcceptedWindow::default();
        assert!(window.accept(2), "petra accepted only the newest");
        let ack = crate::group_ack::GroupAck::new(
            "petra".to_string(),
            std::collections::BTreeMap::from([("walter".to_string(), window)]),
        );
        let frame = petra_mls
            .group_control_frame(&ack.to_frame())
            .expect("ack frame");
        chan(&url)
            .publish_frame(&frame.exporter, &frame.ciphertext)
            .await
            .expect("publish the sheet");

        // the sheet must wake the outbox, arm the stall clock, and re-offer
        // what it lacks within one RESEND_AFTER_SECS round — without any append
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(RESEND_AFTER_SECS + 8);
        while sink.0.lock().expect("sink").len() < 3 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the claim sheet latched evidence but nothing woke the outbox — \
                 the rewind never republished the span the rejoiner is missing"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(sink.0.lock().expect("sink")[2].seq, 1, "the re-offer is the seq the sheet lacks");
        walter_handle.shutdown().await;
        petra_handle.shutdown().await;
    }

    /// The counter-case the guard exists for, unchanged: a sheet that says
    /// NOTHING about us proves nothing and must not latch — else a silent
    /// peer's floor of zero rewinds the whole log for everyone.
    #[tokio::test]
    async fn a_sheet_that_is_silent_about_us_still_proves_nothing() {
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        let ack = crate::group_ack::GroupAck::new(
            "petra".to_string(),
            std::collections::BTreeMap::from([(
                "zoe".to_string(),
                molt_core::AcceptedWindow::default(),
            )]),
        );
        apply_group_ack(&log, &store, &"walter".to_string(), &"petra".to_string(), &ack).await;
        let state = <crate::MemStateStore as StateStore>::load(&store).await;
        assert!(
            state.outbound.get("petra").is_none_or(|c| !c.ack_seen),
            "silence about us is not evidence about us"
        );
    }

    #[derive(Clone, Default)]
    struct LogBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log buffer").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
        type Writer = LogBuf;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// This thread's log, sure to hear every line. While there is one
    /// subscriber alone, tracing asks the thread that first reaches a line
    /// whether anybody listens, and keeps its no for all threads.
    fn heard() -> (LogBuf, tracing::subscriber::DefaultGuard) {
        static SECOND: std::sync::LazyLock<tracing::Dispatch> = std::sync::LazyLock::new(|| tracing::Dispatch::new(tracing_subscriber::registry()));
        std::sync::LazyLock::force(&SECOND);
        let buf = LogBuf::default();
        let log = tracing_subscriber::fmt().with_writer(buf.clone()).with_ansi(false).without_time().finish();
        (buf, tracing::subscriber::set_default(log))
    }

    /// Red alone in its process without the second subscriber.
    #[test]
    fn a_line_another_thread_reached_first_is_heard() {
        let line = || tracing::warn!("reached before");
        let (buf, _guard) = heard();
        std::thread::spawn(line).join().expect("ran");
        line();
        let logs = String::from_utf8_lossy(&buf.0.lock().expect("log buffer")).into_owned();
        assert!(logs.contains("reached before"), "{logs}");
    }

    /// A restored seat: a sheet acking seqs above its own log describes its
    /// previous incarnation. It proves nothing: the floor falls back to the
    /// start, so the outbox re-offers everything, with one WARN per episode.
    #[tokio::test]
    async fn a_sheet_acking_above_the_own_log_is_refused_and_rewinds_the_peer() {
        let (buf, _guard) = heard();
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        for seq in 1..=10u64 {
            log.push(walter_event(seq));
        }
        // an older build already believed the stale sheet
        store
            .update(|st| {
                st.outbound.insert("petra".into(), OutboundCursor { acked_floor: 10, ack_seen: true, ..Default::default() });
                true
            })
            .await;
        let stale = |high: u64| {
            let mut w = molt_core::AcceptedWindow::default();
            assert!(w.accept(high));
            crate::group_ack::GroupAck::new("petra".to_string(), std::collections::BTreeMap::from([("walter".to_string(), w)]))
        };
        let (me, from) = ("walter".to_string(), "petra".to_string());
        apply_group_ack(&log, &store, &me, &from, &stale(6_000)).await;
        apply_group_ack(&log, &store, &me, &from, &stale(6_001)).await;
        let cursor = <crate::MemStateStore as StateStore>::load(&store).await.outbound["petra"];
        assert_eq!((cursor.acked_floor, cursor.ack_seen), (0, true), "the tail is owed again");
        let logged = String::from_utf8_lossy(&buf.0.lock().expect("log buffer")).to_string();
        assert_eq!(logged.matches("ack_ahead").count(), 1, "one WARN per episode: {logged}");
        assert!(logged.contains("window_high=6000 own_high=10"), "{logged}");

        // counter: a sheet within the own log advances the floor and ends
        // the episode
        let mut w = molt_core::AcceptedWindow::default();
        for seq in 1..=4u64 {
            assert!(w.accept(seq));
        }
        let ack = crate::group_ack::GroupAck::new("petra".to_string(), std::collections::BTreeMap::from([("walter".to_string(), w)]));
        apply_group_ack(&log, &store, &me, &from, &ack).await;
        let cursor = <crate::MemStateStore as StateStore>::load(&store).await.outbound["petra"];
        assert_eq!(cursor.acked_floor, 4);
        assert!(!cursor.ack_ahead);
        apply_group_ack(&log, &store, &me, &from, &stale(6_000)).await;
        let logged = String::from_utf8_lossy(&buf.0.lock().expect("log buffer")).to_string();
        assert_eq!(logged.matches("ack_ahead").count(), 2, "a new episode warns again");
    }

    fn sheet_at(at: u64, accepted: std::ops::RangeInclusive<u64>) -> crate::group_ack::GroupAck {
        let mut w = molt_core::AcceptedWindow::default();
        for seq in accepted {
            assert!(w.accept(seq));
        }
        let mut ack =
            crate::group_ack::GroupAck::new("petra".to_string(), std::collections::BTreeMap::from([("walter".to_string(), w)]));
        ack.at = at;
        ack
    }

    /// Walter's log 1..=10, all acked by petra's sheet stamped 1000.
    async fn acked_through_ten() -> (crate::MemLog, crate::MemStateStore) {
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        for seq in 1..=10u64 {
            log.push(walter_event(seq));
        }
        apply_group_ack(&log, &store, &"walter".to_string(), &"petra".to_string(), &sheet_at(1_000, 1..=10)).await;
        (log, store)
    }

    async fn petra_cursor(store: &crate::MemStateStore) -> OutboundCursor {
        <crate::MemStateStore as StateStore>::load(store).await.outbound["petra"]
    }

    /// A newer sheet that no longer holds what an earlier one acked (the
    /// peer's window was reset, or regressed across a hard stop): the floor
    /// falls back to what this sheet proves, so the stall rounds re-offer
    /// the rest. One WARN per episode; the episode ends once the floor is
    /// back. The resend budget is untouched.
    #[tokio::test]
    async fn a_newer_sheet_below_the_floor_rewinds_once_per_episode() {
        let (buf, _guard) = heard();
        let (log, store) = acked_through_ten().await;
        assert_eq!(petra_cursor(&store).await.acked_floor, 10);
        let budget = <crate::MemStateStore as StateStore>::load(&store).await.group.unwrap_or_default();
        let (me, from) = ("walter".to_string(), "petra".to_string());
        for i in 0..50u64 {
            apply_group_ack(&log, &store, &me, &from, &sheet_at(2_000 + i, 1..=4)).await;
        }
        let cursor = petra_cursor(&store).await;
        assert_eq!((cursor.acked_floor, cursor.ack_seen), (4, true), "seqs 5..=10 are owed again");
        let logged = String::from_utf8_lossy(&buf.0.lock().expect("log buffer")).to_string();
        assert_eq!(logged.matches("WARN").count(), 1, "one WARN per episode: {logged}");
        assert!(logged.contains("ack_regressed") && logged.contains("reported=4 floor=10"), "{logged}");
        let group = <crate::MemStateStore as StateStore>::load(&store).await.group.unwrap_or_default();
        assert_eq!(
            (group.resend_rounds, group.resend_window_start, group.heal_rounds),
            (budget.resend_rounds, budget.resend_window_start, budget.heal_rounds),
            "a rewind spends and refills no budget: the rounds stay at {RESEND_ROUNDS_PER_HOUR}/h plus one heal"
        );
        // the tail landed: the episode ends, a later regression warns again
        apply_group_ack(&log, &store, &me, &from, &sheet_at(3_000, 1..=10)).await;
        let cursor = petra_cursor(&store).await;
        assert_eq!((cursor.acked_floor, cursor.regressed_from), (10, 0));
        apply_group_ack(&log, &store, &me, &from, &sheet_at(4_000, 1..=2)).await;
        let logged = String::from_utf8_lossy(&buf.0.lock().expect("log buffer")).to_string();
        assert_eq!(logged.matches("WARN").count(), 2, "{logged}");
    }

    /// A log that records where each read started.
    #[derive(Clone, Default)]
    struct CountingLog(crate::MemLog, std::sync::Arc<std::sync::Mutex<Vec<u64>>>);

    impl OutboxLog for CountingLog {
        async fn read_from(&self, from_seq: u64) -> crate::LogRead {
            self.1.lock().expect("reads").push(from_seq);
            self.0.read_from(from_seq).await
        }
    }

    /// While a peer stays ahead, its sheets read only the log's tail from
    /// the claimed high - never the whole log every few seconds - and once
    /// the give-up rounds re-offered to it in vain it is no longer owed a
    /// round until a plausible sheet of it arrives: no timer decides.
    #[tokio::test]
    async fn an_ack_ahead_episode_reads_the_tail_only_and_stops_after_the_give_up_rounds() {
        let log = CountingLog::default();
        let store = crate::MemStateStore::default();
        for seq in 1..=10u64 {
            log.0.push(walter_event(seq));
        }
        let (me, from) = ("walter".to_string(), "petra".to_string());
        apply_group_ack(&log, &store, &me, &from, &sheet_at(1, 6_000..=6_000)).await;
        assert_eq!(petra_cursor(&store).await.acked_floor, 0, "the tail is re-offered");
        log.1.lock().expect("reads").clear();
        for i in 1..20u64 {
            apply_group_ack(&log, &store, &me, &from, &sheet_at(1 + i, 6_000..=6_000)).await;
        }
        let reads = log.1.lock().expect("reads").clone();
        assert!(reads.iter().all(|r| *r == 6_000), "a stale sheet read more than the tail: {reads:?}");
        let envs = log.0.read_from(1).await.expect("read");
        let cfg = GroupNetConfig::fast("walter".into(), vec!["petra".into()]);
        let reach = OutboxReach::default();
        let mut st = <crate::MemStateStore as StateStore>::load(&store).await;
        let t0 = 1_700_000_000;
        for round in 0..RESEND_GIVEUP_ROUNDS {
            let planned = plan_round(&mut st, &cfg, &envs, &reach, false, t0 + 3_600 * u64::from(round));
            assert!(matches!(planned, StallRound::Granted { floor: 0, .. }), "round {round}: {planned:?}");
        }
        assert_eq!(st.outbound["petra"].ahead_rounds, RESEND_GIVEUP_ROUNDS, "every round counted");
        assert!(
            matches!(plan_round(&mut st, &cfg, &envs, &reach, false, t0 + 3_600 * 99), StallRound::NoFloor),
            "left alone after the give-up rounds"
        );
        // a plausible sheet ends the episode and the peer is owed again
        store.update(|s| { *s = st.clone(); true }).await;
        apply_group_ack(&log, &store, &me, &from, &sheet_at(200, 1..=4)).await;
        let cursor = petra_cursor(&store).await;
        assert_eq!((cursor.ack_ahead, cursor.ahead_rounds, cursor.acked_floor), (false, 0, 4));
    }

    /// A peer that held this seat's previous incarnation keeps sending the
    /// same frozen sheet; once this log has grown past that stale high the
    /// sheet looks plausible, but it ends nothing - acking below it would
    /// mark frames the peer never had. Only a sheet below the stale high
    /// (the peer reset its window) ends the episode.
    #[tokio::test]
    async fn a_frozen_stale_sheet_does_not_end_the_episode_once_the_log_passes_it() {
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        for seq in 1..=10u64 {
            log.push(walter_event(seq));
        }
        let (me, from) = ("walter".to_string(), "petra".to_string());
        apply_group_ack(&log, &store, &me, &from, &sheet_at(1, 3..=12)).await;
        assert!(petra_cursor(&store).await.ack_ahead);
        for seq in 11..=20u64 {
            log.push(walter_event(seq));
        }
        apply_group_ack(&log, &store, &me, &from, &sheet_at(2, 3..=12)).await;
        apply_group_ack(&log, &store, &me, &from, &sheet_at(3, 3..=15)).await;
        let cursor = petra_cursor(&store).await;
        assert_eq!((cursor.ack_ahead, cursor.acked_floor), (true, 0), "the stale window marked nothing acked");
        apply_group_ack(&log, &store, &me, &from, &sheet_at(4, 1..=5)).await;
        let cursor = petra_cursor(&store).await;
        assert_eq!((cursor.ack_ahead, cursor.acked_floor), (false, 5), "a reset window's sheet ends it");
    }

    /// A cursor a development build wrote mid-episode carries no stale high:
    /// a plausible sheet still ends that episode.
    #[tokio::test]
    async fn a_dev_cursor_without_a_stale_high_ends_on_a_plausible_sheet() {
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        for seq in 1..=10u64 {
            log.push(walter_event(seq));
        }
        store
            .update(|st| {
                st.outbound.insert("petra".into(), OutboundCursor { ack_ahead: true, ack_seen: true, ..Default::default() });
                true
            })
            .await;
        apply_group_ack(&log, &store, &"walter".to_string(), &"petra".to_string(), &sheet_at(1, 1..=4)).await;
        let cursor = petra_cursor(&store).await;
        assert_eq!((cursor.ack_ahead, cursor.acked_floor), (false, 4));
    }

    /// The seq at `high - 1024` is still an explicit bit of the window; only
    /// below it does the sheet read every seq as accepted.
    #[tokio::test]
    async fn a_rewind_reads_the_last_explicit_bit_as_unacked() {
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        for seq in 1..=1_100u64 {
            log.push(walter_event(seq));
        }
        store
            .update(|st| {
                st.outbound.insert(
                    "petra".into(),
                    OutboundCursor { acked_floor: 1_100, ack_seen: true, ack_high: 1_101, ack_at: 1, ..Default::default() },
                );
                true
            })
            .await;
        apply_group_ack(&log, &store, &"walter".to_string(), &"petra".to_string(), &sheet_at(2, 1_100..=1_100)).await;
        let edge = 1_100 - molt_core::ACCEPT_WINDOW_BITS;
        assert_eq!(petra_cursor(&store).await.acked_floor, edge - 1, "seq {edge} is an explicit, unset bit");
    }

    /// A late older sheet, or one from a build that stamps nothing, proves
    /// nothing about now: the floor stays.
    #[tokio::test]
    async fn a_late_older_or_unstamped_sheet_does_not_rewind() {
        let (log, store) = acked_through_ten().await;
        let (me, from) = ("walter".to_string(), "petra".to_string());
        apply_group_ack(&log, &store, &me, &from, &sheet_at(999, 1..=4)).await;
        apply_group_ack(&log, &store, &me, &from, &sheet_at(1_000, 1..=4)).await;
        apply_group_ack(&log, &store, &me, &from, &sheet_at(0, 1..=4)).await;
        assert_eq!(petra_cursor(&store).await.acked_floor, 10);
    }

    /// What compaction already dropped cannot be re-offered: the floor goes
    /// no lower than the log reaches, and the gone positions are logged once.
    #[tokio::test]
    async fn a_rewind_below_the_compacted_log_counts_what_is_gone() {
        let (buf, _guard) = heard();
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        for seq in 6..=10u64 {
            log.push(walter_event(seq));
        }
        store
            .update(|st| {
                st.outbound.insert(
                    "petra".into(),
                    OutboundCursor { acked_floor: 10, ack_seen: true, ack_high: 10, ack_at: 1_000, ..Default::default() },
                );
                true
            })
            .await;
        let (me, from) = ("walter".to_string(), "petra".to_string());
        apply_group_ack(&log, &store, &me, &from, &sheet_at(2_000, 1..=2)).await;
        apply_group_ack(&log, &store, &me, &from, &sheet_at(2_001, 1..=2)).await;
        assert_eq!(petra_cursor(&store).await.acked_floor, 5, "nothing below the log to re-offer");
        let logged = String::from_utf8_lossy(&buf.0.lock().expect("log buffer")).to_string();
        assert_eq!(logged.matches("compacted=3").count(), 1, "{logged}");
    }

    /// With nobody acking, the floor is unknown and the cursor does not move.
    ///
    /// This is the N5.2 shape: the rewind exists and is inert, so N5.3 lights
    /// it up by SENDING acks rather than by reshaping the outbox.
    #[test]
    fn an_unacked_group_never_rewinds() {
        let mut st = TransportState {
            group: Some(molt_core::GroupCursor { log_seq: 9, ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(group_floor(&st, &cfg()), None);
        rewind_group(&mut st, &cfg());
        assert_eq!(st.group.expect("cursor").log_seq, 9, "nothing proven, nothing rewound");
    }

    /// The floor is the MINIMUM over acking members — one lagging member holds
    /// the whole broadcast back, which is the point: one publish serves all.
    #[test]
    fn the_group_floor_is_the_slowest_acking_member() {
        let mut st = TransportState {
            group: Some(molt_core::GroupCursor { log_seq: 9, ..Default::default() }),
            ..Default::default()
        };
        st.outbound.insert(
            "petra".into(),
            OutboundCursor { acked_floor: 7, ack_seen: true, ..Default::default() },
        );
        st.outbound.insert(
            "zoe".into(),
            OutboundCursor { acked_floor: 4, ack_seen: true, ..Default::default() },
        );
        // …and a member who never acked is NOT counted as a floor of zero:
        // absence of evidence is not evidence of loss
        st.outbound.insert(
            "quentin".into(),
            OutboundCursor { acked_floor: 0, ack_seen: false, ..Default::default() },
        );
        assert_eq!(group_floor(&st, &cfg()), Some(4));
        rewind_group(&mut st, &cfg());
        assert_eq!(st.group.expect("cursor").log_seq, 4);
    }

    /// The hourly budget is spent, then refilled by the clock — not by a
    /// restart.
    ///
    /// A broadcast resend is one publish that every member re-reads, so an
    /// unbounded stall loop is an amplifier pointed at the whole republic.
    /// The counter lives WITH the cursor for exactly that reason: an
    /// in-memory budget would hand a crash loop a fresh allowance on every
    /// start, which is the shape a stall loop already has.
    #[test]
    fn the_resend_budget_is_spent_by_rounds_and_refilled_by_the_clock() {
        let mut cur = molt_core::GroupCursor::default();
        let t0 = 1_700_000_000;
        for i in 0..RESEND_ROUNDS_PER_HOUR {
            assert!(consume_resend_round(&mut cur, t0), "round {i} must be allowed");
        }
        assert!(!consume_resend_round(&mut cur, t0), "the budget is spent");
        // …still spent a minute later — the window is an hour, not a nap
        assert!(!consume_resend_round(&mut cur, t0 + 60));
        // …and a RESTART does not refill it: the counter is on the persisted
        // cursor, so this is the same state a reopened workspace loads
        let mut reloaded = cur;
        assert!(!consume_resend_round(&mut reloaded, t0 + 60));
        // the clock does
        assert!(consume_resend_round(&mut reloaded, t0 + 3_600));
        assert_eq!(reloaded.resend_rounds, 1, "a fresh window starts at one");
    }

    /// A spent budget names the peers still owed the tail, for the
    /// operator's health surface.
    #[tokio::test]
    async fn a_spent_budget_names_the_peers_owed_the_tail() {
        let log = crate::MemLog::default();
        for seq in 1..=10u64 {
            log.push(walter_event(seq));
        }
        let envs = log.read_from(1).await.expect("read");
        let cfg = GroupNetConfig::fast("walter".into(), vec!["petra".into(), "vera".into()]);
        let mut st = TransportState::default();
        let t0 = 1_700_000_000;
        let mut cur = molt_core::GroupCursor { log_seq: 10, ..Default::default() };
        while consume_resend_round(&mut cur, t0) {}
        st.group = Some(cur);
        st.outbound.insert("petra".into(), molt_core::OutboundCursor { acked_floor: 4, ack_seen: true, ..Default::default() });
        st.outbound.insert("vera".into(), molt_core::OutboundCursor { acked_floor: 10, ack_seen: true, ..Default::default() });
        let planned = plan_round(&mut st, &cfg, &envs, &OutboxReach::default(), true, t0 + 60);
        assert!(matches!(&planned, StallRound::Spent(4, owed) if owed == &vec!["petra".to_string()]), "{planned:?}");
    }

    /// A spent hold is one edge in and one out, however often the stall
    /// clock fires and the floor moves meanwhile; a tail acked while held
    /// clears the held note.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_spent_hold_logs_its_edges_only_and_clears_when_the_tail_is_acked() {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        #[derive(Clone, Default)]
        struct Held(std::sync::Arc<std::sync::Mutex<Vec<Vec<MemberId>>>>);
        impl EngineSink for Held {
            async fn deliver(&self, _f: &MemberId, _e: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
                Ok(())
            }
            async fn peer_seen(&self, _m: &MemberId) {}
            async fn send_failed(&self, _m: &MemberId, _r: &str) {}
            async fn resend_held(&self, owed: &[MemberId]) {
                self.0.lock().expect("held").push(owed.to_vec());
            }
        }

        async fn until(what: &str, patience: Duration, done: impl Fn() -> bool) {
            let deadline = tokio::time::Instant::now() + patience;
            while !done() {
                assert!(tokio::time::Instant::now() < deadline, "{what}: {:?}", __resend_hold(WHO));
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        const WHO: &str = "holger";
        let (first, cap) = (Duration::from_millis(50), Duration::from_millis(100));
        // generous against scheduling: a hundred ladder steps at the cap
        let patience = cap * 100;
        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut sender = MlsMember::new(&key(1), WHO).expect("sender");
        let petra = MlsMember::new(&key(2), "petra").expect("petra");
        sender.create_group().expect("group");
        let welcome = sender.add_members(&[petra.key_package().expect("kp")]).expect("add").expect("welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");
        let petra = MlsChannel::new(petra);
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);

        let log = crate::MemLog::default();
        for seq in 1..=3u64 {
            log.push(molt_core::EventEnvelope { by: WHO.into(), ..walter_event(seq) });
        }
        let store = crate::MemStateStore::default();
        store
            .update(|st| {
                let mut cur = molt_core::GroupCursor { log_seq: 3, offered: 3, ..Default::default() };
                while consume_resend_round(&mut cur, wall_secs()) {}
                cur.heal_rounds = 1;
                st.group = Some(cur);
                st.outbound.insert("petra".into(), OutboundCursor { ack_seen: true, ..Default::default() });
                true
            })
            .await;
        let held = Held::default();
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health, _h) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            chan(),
            MlsChannel::new(sender),
            GroupNetConfig::fast(WHO.into(), vec!["petra".into()]).with_resend(first, cap),
            log,
            store.clone(),
            held.clone(),
            wake_rx,
            health,
        );
        let sheet = |through: u64| {
            let mut w = molt_core::AcceptedWindow::default();
            for seq in 1..=through {
                assert!(w.accept(seq));
            }
            let mut ack =
                crate::group_ack::GroupAck::new("petra".into(), std::collections::BTreeMap::from([(WHO.to_string(), w)]));
            ack.at = 1_000 + through;
            let frame = petra.group_control_frame(&ack.to_frame()).expect("sheet");
            async move {
                chan().publish_frame(&frame.exporter, &frame.ciphertext).await.expect("publish the sheet");
            }
        };
        let floor_is = |want: u64| {
            let store = store.clone();
            async move {
                let deadline = tokio::time::Instant::now() + patience;
                while petra_cursor(&store).await.acked_floor != want {
                    assert!(tokio::time::Instant::now() < deadline, "the floor never reached {want}");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        };
        until("the spent budget never held the tail", patience, || __resend_hold(WHO).spent >= 1).await;
        // the floor moves while the budget stays spent: the clock fires again
        for through in 1..=2 {
            sheet(through).await;
            floor_is(through).await;
            let ticks = __resend_hold(WHO).spent;
            until("the clock stopped firing", patience, || __resend_hold(WHO).spent >= ticks + 2).await;
        }
        let edges = __resend_hold(WHO);
        assert_eq!((edges.began, edges.ended), (1, 0), "{edges:?}");
        assert_eq!(held.0.lock().expect("held").clone(), vec![vec!["petra".to_string()]]);

        sheet(3).await;
        floor_is(3).await;
        until("the paid-off tail never ended the hold", patience, || __resend_hold(WHO).ended >= 1).await;
        let edges = __resend_hold(WHO);
        assert_eq!((edges.began, edges.ended), (1, 1), "{edges:?}");
        // the edge is counted before the sink hears of it
        until("the held note was never cleared", patience, || held.0.lock().expect("held").len() >= 2).await;
        assert_eq!(held.0.lock().expect("held").clone(), vec![vec!["petra".to_string()], Vec::new()]);
        handle.shutdown().await;
    }

    /// **Evidence of a lagging listener grants ONE heal round past a spent
    /// budget** (live incident 2026-08-09 §2, the budget audit).
    ///
    /// The field sequence: a dead peer burns all 12 rounds; the peer then
    /// RECOVERS and its fresh incarnation sends claim sheets that prove it
    /// is alive and still missing the tail — but the budget is spent, so
    /// the healing resend waits out the hour and the user reads the node
    /// as permanently deaf. A sheet is EVIDENCE, not a blind retry; it
    /// buys exactly one extra round per hour window.
    #[test]
    fn a_claim_sheet_grants_one_heal_round_past_a_spent_budget() {
        let mut cur = molt_core::GroupCursor::default();
        let t0 = 1_700_000_000;
        for _ in 0..RESEND_ROUNDS_PER_HOUR {
            assert!(consume_resend_round(&mut cur, t0));
        }
        assert!(!consume_resend_round(&mut cur, t0), "the budget is spent");
        // no evidence -> no heal round
        assert!(!consume_heal_round(&mut cur, t0));
        // a claim sheet arrived (apply_group_ack latches this)
        cur.heal_evidence = true;
        assert!(consume_heal_round(&mut cur, t0), "evidence buys ONE round");
        // …and only one: fresh evidence inside the same window is held
        cur.heal_evidence = true;
        assert!(!consume_heal_round(&mut cur, t0));
        // the clock refills everything, heal allowance included: burn the
        // fresh window, then a NEW sheet arrives (a normal round clears the
        // latch on purpose - it just served the evidence)
        for _ in 0..RESEND_ROUNDS_PER_HOUR {
            assert!(consume_resend_round(&mut cur, t0 + 3_600));
        }
        cur.heal_evidence = true;
        assert!(consume_heal_round(&mut cur, t0 + 3_600), "a fresh window heals again");
    }

    /// A round the normal budget still covers SERVES the evidence — the
    /// heal allowance stays in reserve for the spent case only.
    #[test]
    fn a_normal_resend_round_clears_the_heal_evidence() {
        let mut cur =
            molt_core::GroupCursor { heal_evidence: true, ..Default::default() };
        assert!(consume_resend_round(&mut cur, 1_700_000_000));
        assert!(!cur.heal_evidence, "the round just republished the tail");
    }

    /// `apply_group_ack` latches the heal evidence only for a sheet whose
    /// peer still TRAILS our publish cursor — that is what a re-recovered
    /// incarnation's sheets look like (their floor cannot advance past
    /// what the old incarnation already proved). A caught-up peer's sheet
    /// and silence about us both latch nothing (review 2026-08-15: an
    /// over-eager latch let a healthy peer's ack re-arm the heal round
    /// against a peer that provably is not listening).
    #[tokio::test]
    async fn only_a_lagging_peers_sheet_latches_heal_evidence() {
        let log = crate::MemLog::default();
        let store = crate::MemStateStore::default();
        for seq in 1..=3u64 {
            log.push(walter_event(seq));
        }
        // the publish cursor stands at 3; petra's window proves only seq 1
        {
            let mut st = <crate::MemStateStore as StateStore>::load(&store).await;
            st.group = Some(molt_core::GroupCursor { log_seq: 3, ..Default::default() });
            <crate::MemStateStore as StateStore>::save(&store, st).await;
        }
        let mut window = molt_core::AcceptedWindow::default();
        assert!(window.accept(1));
        let ack = crate::group_ack::GroupAck::new(
            "petra".to_string(),
            std::collections::BTreeMap::from([("walter".to_string(), window)]),
        );
        apply_group_ack(&log, &store, &"walter".to_string(), &"petra".to_string(), &ack).await;
        let state = <crate::MemStateStore as StateStore>::load(&store).await;
        assert!(
            state.group.unwrap_or_default().heal_evidence,
            "a lagging listener's sheet is heal evidence"
        );

        // a CAUGHT-UP peer's sheet proves nothing to heal
        let store2 = crate::MemStateStore::default();
        {
            let mut st = <crate::MemStateStore as StateStore>::load(&store2).await;
            st.group = Some(molt_core::GroupCursor { log_seq: 3, ..Default::default() });
            <crate::MemStateStore as StateStore>::save(&store2, st).await;
        }
        let mut caught_up = molt_core::AcceptedWindow::default();
        for seq in 1..=3u64 {
            assert!(caught_up.accept(seq));
        }
        let ack2 = crate::group_ack::GroupAck::new(
            "petra".to_string(),
            std::collections::BTreeMap::from([("walter".to_string(), caught_up)]),
        );
        apply_group_ack(&log, &store2, &"walter".to_string(), &"petra".to_string(), &ack2).await;
        let state2 = <crate::MemStateStore as StateStore>::load(&store2).await;
        assert!(
            !state2.group.unwrap_or_default().heal_evidence,
            "a caught-up peer buys no heal round"
        );

        // silence (a sheet about OTHER members only) latches nothing
        let store3 = crate::MemStateStore::default();
        let ack3 = crate::group_ack::GroupAck::new(
            "petra".to_string(),
            std::collections::BTreeMap::from([(
                "zoe".to_string(),
                molt_core::AcceptedWindow::default(),
            )]),
        );
        apply_group_ack(&log, &store3, &"walter".to_string(), &"petra".to_string(), &ack3).await;
        let state3 = <crate::MemStateStore as StateStore>::load(&store3).await;
        assert!(
            !state3.group.unwrap_or_default().heal_evidence,
            "silence about us proves nothing and buys nothing"
        );
    }

    /// A floor at or above the cursor never pushes it forward.
    /// The doubling delay: 10 → 20 → … → 600 and no further; a reset
    /// returns to the start.
    #[test]
    fn a_backoff_doubles_to_the_ceiling_and_resets() {
        let mut b = Backoff::new();
        assert_eq!(b.secs(), RESEND_AFTER_SECS);
        assert_eq!(b.escalate(), 20);
        assert_eq!(b.escalate(), 40);
        for _ in 0..10 {
            b.escalate();
        }
        assert_eq!(b.secs(), RESEND_MAX_BACKOFF_SECS, "capped");
        assert_eq!(b.delay(), Duration::from_secs(RESEND_MAX_BACKOFF_SECS));
        b.reset();
        assert_eq!(b.secs(), RESEND_AFTER_SECS);
    }

    /// M6: a transient hold arms the held-frame timer, a permanent one
    /// never does; the first publish afterwards owes exactly one `send_ok`
    /// and resets the escalation.
    #[test]
    fn a_held_frame_arms_the_timer_for_a_transient_refusal_only() {
        let mut held = HeldFrame::new();
        assert!(!held.retry_armed(), "nothing held, nothing armed");
        assert!(!held.published(), "no report, no send_ok owed");

        held.failed(false);
        assert!(held.retry_armed(), "a transient hold retries on the timer");
        held.backoff.escalate();
        assert_eq!(held.retry_in(Duration::from_secs(5)), Duration::from_secs(5), "capped at retry_cap");
        assert_eq!(held.retry_in(Duration::from_secs(60)), Duration::from_secs(20));
        assert!(held.published(), "the first success owes the send_ok");
        assert!(!held.published(), "…once");
        assert_eq!(held.backoff.secs(), RESEND_AFTER_SECS, "a success resets the escalation");

        held.failed(true);
        assert!(!held.retry_armed(), "a permanent refusal never arms the timer");
        assert_eq!(stall_decision(true, &held), Action::Idle, "…and idles even above a proven floor");
        assert!(held.published());
        assert!(!held.permanent, "a success clears the permanent hold");
    }

    /// The stall decision: an own-ackable tail above a proven floor runs
    /// the clock; no tail idles.
    #[test]
    fn the_stall_decision_needs_an_own_ackable_tail() {
        let held = HeldFrame::new();
        assert_eq!(stall_decision(false, &held), Action::Idle);
        assert_eq!(stall_decision(true, &held), Action::Stall);
    }

    /// The stall clock de-escalates on FORWARD floor progress only, clears
    /// a reported stall exactly then, and reports once at the give-up count.
    #[test]
    fn the_stall_clock_counts_forward_progress_only_and_reports_once() {
        let mut clock = StallClock::new();
        clock.observe_floor(None, tokio::time::Instant::now());
        assert_eq!(clock.last_floor, None, "nothing proven yet");
        clock.observe_floor(Some(3), tokio::time::Instant::now());
        assert_eq!(clock.last_floor, Some(3), "the first real floor is progress");
        clock.observe_floor(Some(2), tokio::time::Instant::now());
        assert_eq!(clock.last_floor, Some(3), "a regressing floor is not");

        let mut reported = 0;
        for _ in 0..RESEND_GIVEUP_ROUNDS + 3 {
            if clock.round_granted() {
                reported += 1;
            }
            clock.escalate(tokio::time::Instant::now());
        }
        assert_eq!(reported, 1, "reported exactly once, at the give-up count");
        assert!(clock.armed());
        assert_eq!(clock.backoff.secs(), RESEND_MAX_BACKOFF_SECS);

        assert!(clock.observe_floor(Some(4), tokio::time::Instant::now()), "progress clears the report…");
        assert_eq!(clock.rounds_without_progress, 0);
        assert_eq!(clock.backoff.secs(), RESEND_AFTER_SECS, "…and de-escalates entirely");
        assert!(!clock.observe_floor(Some(5), tokio::time::Instant::now()), "…and there is nothing left to clear");
        clock.disarm();
        assert!(!clock.armed());
    }

    #[test]
    fn a_rewind_only_ever_moves_backwards() {
        let mut st = TransportState {
            group: Some(molt_core::GroupCursor { log_seq: 3, ..Default::default() }),
            ..Default::default()
        };
        st.outbound.insert(
            "petra".into(),
            OutboundCursor { acked_floor: 11, ack_seen: true, ..Default::default() },
        );
        st.outbound.insert(
            "zoe".into(),
            OutboundCursor { acked_floor: 11, ack_seen: true, ..Default::default() },
        );
        rewind_group(&mut st, &cfg());
        assert_eq!(
            st.group.expect("cursor").log_seq,
            3,
            "a rewind is a rewind — it must never advance the send position"
        );
    }

    /// `(member, None)` = send_ok, `(member, Some(reason))` = send_failed.
    type Signals = Vec<(String, Option<String>)>;

    /// A sink that records the backoff signals and nothing else.
    #[derive(Clone, Default)]
    struct SignalSink(std::sync::Arc<std::sync::Mutex<Signals>>);
    impl EngineSink for SignalSink {
        async fn deliver(
            &self,
            _from: &MemberId,
            _env: molt_core::EventEnvelope,
        ) -> Result<(), crate::NetError> {
            Ok(())
        }
        async fn peer_seen(&self, _m: &MemberId) {}
        async fn send_failed(&self, m: &MemberId, r: &str) {
            self.0
                .lock()
                .expect("sink")
                .push((m.clone(), Some(r.to_string())));
        }
        async fn send_ok(&self, m: &MemberId) {
            self.0.lock().expect("sink").push((m.clone(), None));
        }
    }

    impl SignalSink {
        async fn wait_for(&self, ok: bool, what: &str) {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
            loop {
                let seen = self.0.lock().expect("sink").clone();
                if seen.iter().any(|(m, r)| m == "walter" && r.is_none() == ok) {
                    return;
                }
                assert!(tokio::time::Instant::now() < deadline, "{what}: {seen:?}");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }

    /// A MockRelay behind a proxy the test flips: down (every connection
    /// dropped at once → a transient stall) or up (bytes piped through).
    /// Returns the proxy URL, the up-flag, and the relay to keep alive.
    async fn flaky_relay() -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        nostr_relay_builder::MockRelay,
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let upstream = relay
            .url()
            .await
            .to_string()
            .trim_start_matches("ws://")
            .trim_end_matches('/')
            .to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("proxy");
        let url = format!("ws://{}", listener.local_addr().expect("proxy addr"));
        let up = std::sync::Arc::new(AtomicBool::new(false));
        let flag = up.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    return;
                };
                if !flag.load(Ordering::SeqCst) {
                    drop(client);
                    continue;
                }
                let upstream = upstream.clone();
                let flag = flag.clone();
                tokio::spawn(async move {
                    if let Ok(mut server) = tokio::net::TcpStream::connect(&upstream).await {
                        let down = async {
                            while flag.load(Ordering::SeqCst) {
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            }
                        };
                        tokio::select! {
                            _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
                            () = down => {}
                        }
                    }
                });
            }
        });
        (url, up, relay)
    }

    /// alice, bob (joined) and the commit by which alice re-keyed cara's seat
    /// onto a fresh device.
    fn alice_rekeys_cara() -> (crate::mls::MlsMember, crate::mls::MlsMember, Vec<u8>) {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut alice = MlsMember::new(&key(1), "alice").expect("alice");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        let cara = MlsMember::new(&key(3), "cara").expect("cara");
        alice.create_group().expect("group");
        let welcome = alice
            .add_members(&[
                bob.key_package().expect("bob kp"),
                cara.key_package().expect("cara kp"),
            ])
            .expect("add")
            .expect("a welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");
        let cara2 = MlsMember::new(&key(4), "cara").expect("cara's fresh device");

        // alice re-keys cara's seat: this is the RECOVERY shape, and it is the
        // only API that hands the commit out for someone else to merge
        let (commit, _w) = alice
            .restore_member("cara", &cara2.key_package().expect("kp"))
            .expect("re-key");
        drop(cara);
        (alice, bob, commit)
    }

    fn walter_event(seq: u64) -> molt_core::EventEnvelope {
        molt_core::EventEnvelope {
            prev_seq: seq.saturating_sub(1),
            seq,
            ts: 1_751_000_000 + seq,
            by: "walter".to_string(),
            body: molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(
                molt_core::MessageId([u8::try_from(seq).unwrap_or(0); 16]),
                "walter",
                "x",
                1_751_000_000,
            )),
        }
    }

    /// Walter alone in a group, one own event in the log, publishing at
    /// `url`; nobody has ever acked (floor `None`).
    fn spawn_walter(
        url: String,
        log: crate::MemLog,
        sink: SignalSink,
        wake_rx: watch::Receiver<u64>,
    ) -> GroupHandle {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        let mut walter =
            MlsMember::new(&SigningKey::from_bytes(&[1u8; 32]), "walter").expect("walter");
        walter.create_group().expect("group");
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()]),
            log,
            crate::MemStateStore::default(),
            sink,
            wake_rx,
            health_tx,
        )
    }

    /// Field 2026-12-10: a seat restarted while no relay answered and
    /// stayed without a 445 subscription for hours.
    #[tokio::test]
    async fn a_start_without_a_relay_subscribes_once_one_answers() {
        use crate::mls::MlsMember;
        use std::sync::atomic::Ordering;
        let (url, up, _relay) = flaky_relay().await;
        let mut walter = MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1u8; 32]), "walter").expect("walter");
        walter.create_group().expect("group");
        let (health_tx, mut health) = watch::channel(GroupHealth::default());
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            SignalSink::default(),
            wake_rx,
            health_tx,
        );
        let wait = std::time::Duration::from_secs(15);
        tokio::time::timeout(wait, health.wait_for(|h| h.deaf.is_some()))
            .await
            .expect("the failed subscription was never reported")
            .expect("health");
        up.store(true, Ordering::SeqCst);
        tokio::time::timeout(wait, health.wait_for(|h| h.subscribed && h.deaf.is_none()))
            .await
            .expect("the relay is back and nothing subscribed again")
            .expect("health");
        handle.shutdown().await;
    }

    /// v0.1.10 acceptance: a standing subscription whose only relay went
    /// away kept reading healthy.
    #[tokio::test]
    async fn a_standing_subscription_that_loses_its_only_relay_reads_deaf() {
        use crate::mls::MlsMember;
        use std::sync::atomic::Ordering;
        let (url, up, _relay) = flaky_relay().await;
        up.store(true, Ordering::SeqCst);
        let mut walter = MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1u8; 32]), "walter").expect("walter");
        walter.create_group().expect("group");
        let (health_tx, mut health) = watch::channel(GroupHealth::default());
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            SignalSink::default(),
            wake_rx,
            health_tx,
        );
        let wait = std::time::Duration::from_secs(20);
        tokio::time::timeout(wait, health.wait_for(|h| h.subscribed && h.deaf.is_none()))
            .await
            .expect("never subscribed")
            .expect("health");
        up.store(false, Ordering::SeqCst);
        tokio::time::timeout(wait, health.wait_for(|h| h.subscribed && h.deaf.is_some()))
            .await
            .expect("the lost relay was never reported")
            .expect("health");
        up.store(true, Ordering::SeqCst);
        tokio::time::timeout(wait, health.wait_for(|h| h.subscribed && h.deaf.is_none()))
            .await
            .expect("the relay is back and the inbox still reads deaf")
            .expect("health");
        handle.shutdown().await;
    }

    /// **A publish that works again lifts the send-failed flag.**
    ///
    /// Field 2026-08-24: a restored seat's re-offer hit a relay outage
    /// (both relays timed out), the outbox raised `send_failed` — and kept
    /// the surface amber ("Reconnecting… no relay accepted the frame") long
    /// after the next publish had gone through, because nothing ever sent
    /// the matching `send_ok`. The engine clears the stuck flag on exactly
    /// that signal, so the outbox owes it on the first success after a
    /// reported failure.
    #[tokio::test]
    async fn a_publish_that_works_again_lifts_the_send_failed_flag() {
        use std::sync::atomic::Ordering;
        let (url, up, _relay) = flaky_relay().await;
        let log = crate::MemLog::default();
        log.push(walter_event(1));
        let sink = SignalSink::default();
        let (wake_tx, wake_rx) = watch::channel(0u64);
        let handle = spawn_walter(url, log.clone(), sink.clone(), wake_rx);

        // the relay is down: the retry chain runs dry and the outbox says so
        sink.wait_for(false, "the outage was never reported").await;

        // the relay is back; the next append wakes the outbox, which
        // republishes the held frame and the new one
        up.store(true, Ordering::SeqCst);
        log.push(walter_event(2));
        wake_tx.send(2).expect("wake");
        sink.wait_for(
            true,
            "the publish went through but nothing lifted the send-failed flag — \
             the surface stays amber for ever",
        )
        .await;
        handle.shutdown().await;
    }

    /// **A PERMANENT refusal does not arm the held-frame timer.**
    ///
    /// The timer exists for outages. A frame refused locally (over the
    /// size budget, unsealable) answers the same in a second and in an
    /// hour; retrying it re-frames the envelope (one ratchet generation per
    /// try) and logs an error every round for nothing. It waits for an
    /// append or the operator — the ERROR line already names it.
    #[tokio::test]
    async fn a_permanent_refusal_does_not_arm_the_held_frame_timer() {
        use std::sync::atomic::Ordering;
        let (url, up, _relay) = flaky_relay().await;
        up.store(true, Ordering::SeqCst);
        let log = crate::MemLog::default();
        let mut huge = walter_event(1);
        huge.body = molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(
            molt_core::MessageId([1u8; 16]),
            "walter",
            "x".repeat(256 * 1024),
            1_751_000_000,
        ));
        log.push(huge);
        let sink = SignalSink::default();
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        let handle = spawn_walter(url, log, sink.clone(), wake_rx);

        sink.wait_for(false, "the refusal was never reported").await;
        // five retry ceilings later the outbox must still have said it ONCE
        tokio::time::sleep(std::time::Duration::from_millis(1_000)).await;
        let failures = sink
            .0
            .lock()
            .expect("sink")
            .iter()
            .filter(|(_, r)| r.is_some())
            .count();
        assert_eq!(failures, 1, "a permanent refusal is retried on a timer");
        handle.shutdown().await;
    }

    /// **A held frame retries by itself, before anyone has acked.**
    ///
    /// The stall clock only runs above a PROVEN floor, and a seat whose
    /// publishes fail before any peer ever acked it has none — the
    /// held envelope then waited for the next own append, which on a
    /// quiet seat is never. A transient outage must be retried on a clock,
    /// not on the operator typing something.
    #[tokio::test]
    async fn a_held_frame_retries_by_itself_before_anyone_acks() {
        use std::sync::atomic::Ordering;
        let (url, up, _relay) = flaky_relay().await;
        let log = crate::MemLog::default();
        log.push(walter_event(1));
        let sink = SignalSink::default();
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        let handle = spawn_walter(url, log, sink.clone(), wake_rx);

        sink.wait_for(false, "the outage was never reported").await;
        up.store(true, Ordering::SeqCst);
        // NO append, NO ack: the outbox must come back on its own
        sink.wait_for(
            true,
            "the relay is back but the held frame waits for an append that never comes",
        )
        .await;
        handle.shutdown().await;
    }

    /// **A vault frame speaks only for its MLS sender** (plan S3a, 1.3.4):
    /// alice's frame claiming `by = cara` is dropped; her own goes through.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_vault_frame_whose_by_is_not_the_sender_is_dropped() {
        use crate::mls::MlsMember;
        use crate::vault_frames::{VaultAskFrame, VaultFrame, VAULT_V};
        use ed25519_dalek::SigningKey;
        use nostr_relay_builder::MockRelay;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Sink(
            Arc<Mutex<Vec<(MemberId, VaultFrame)>>>,
            Arc<Mutex<Vec<(MemberId, crate::ext_frames::ExtFrame)>>>,
            Arc<Mutex<Vec<(MemberId, crate::dip_frames::DipFrame)>>>,
        );
        impl EngineSink for Sink {
            async fn deliver(
                &self,
                _from: &MemberId,
                _env: molt_core::EventEnvelope,
            ) -> Result<(), crate::NetError> {
                Ok(())
            }
            async fn peer_seen(&self, _m: &MemberId) {}
            async fn send_failed(&self, _m: &MemberId, _r: &str) {}
            async fn vault_frame(&self, member: &MemberId, frame: &VaultFrame) {
                self.0.lock().expect("sink").push((member.clone(), frame.clone()));
            }
            async fn ext_frame(&self, member: &MemberId, frame: crate::ext_frames::ExtFrame) {
                self.1.lock().expect("sink").push((member.clone(), frame));
            }
            async fn dip_frame(&self, member: &MemberId, frame: crate::dip_frames::DipFrame, at: u64) {
                assert!(at > 0, "the carrier's stamp comes along");
                self.2.lock().expect("sink").push((member.clone(), frame));
            }
        }

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut alice = MlsMember::new(&key(1), "alice").expect("alice");
        let bob = MlsMember::new(&key(2), "bob").expect("bob");
        alice.create_group().expect("group");
        let welcome = alice
            .add_members(&[bob.key_package().expect("bob kp")])
            .expect("add")
            .expect("a welcome");
        let mut bob = bob;
        bob.join_from_welcome(&welcome).expect("bob joins");

        let relay = MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let seed = [7u8; 32];
        let alice_chan =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], seed);
        let alice_mls = MlsChannel::new(alice);
        let ask = |by: &str, id: char| {
            VaultFrame::Ask(VaultAskFrame {
                v: VAULT_V,
                by: by.to_string(),
                grant_id: std::iter::repeat_n(id, 64).collect(),
            })
        };

        let sink = Sink::default();
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health_tx, _health) = watch::channel(GroupHealth::default());
        let bob_chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], seed);
        let handle = spawn_group(
            bob_chan,
            MlsChannel::new(bob),
            GroupNetConfig::fast("bob".into(), vec!["alice".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            sink.clone(),
            wake_rx,
            health_tx,
        );
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;

        let ext = crate::ext_frames::want_frame(
            molt_core::ext_store::Book::Consulate,
            &[[1; 32]].into(),
            &std::collections::BTreeSet::new(),
        )
        .expect("fits");
        let round1 = crate::dip_frames::DipFrame::Round1([1; 32], vec![2; 9]);
        let dip = round1.to_frame().expect("fits");
        for frame in [ext.clone(), dip, ask("cara", 'a').to_frame(), ask("alice", 'b').to_frame()] {
            let sealed = alice_mls.group_control_frame(&frame).expect("sealed");
            alice_chan
                .publish_frame(&sealed.exporter, &sealed.ciphertext)
                .await
                .expect("publish");
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while sink.0.lock().expect("sink").is_empty() {
            assert!(tokio::time::Instant::now() < deadline, "the honest vault frame never arrived");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let got = sink.0.lock().expect("sink").clone();
        assert_eq!(got, vec![("alice".to_string(), ask("alice", 'b'))], "only the honest frame passes");
        let want = crate::ext_frames::ExtFrame::from_frame(&ext).expect("parses");
        assert_eq!(*sink.1.lock().expect("sink"), vec![("alice".to_string(), want)], "a store frame arrives too");
        assert_eq!(*sink.2.lock().expect("sink"), vec![("alice".to_string(), round1)], "and one of the DAO key");
        handle.shutdown().await;
    }

    /// Walter (two own events, both owed to petra and zoe, who acked once at
    /// floor 0) and petra as a listener that never acks; zoe never runs.
    /// Petra's deliveries count walter's group frames: every re-offer is a
    /// fresh encryption.
    async fn trio(first: Duration, cap: Duration) -> Trio {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(1), "walter").expect("walter");
        let petra = MlsMember::new(&key(2), "petra").expect("petra");
        let zoe = MlsMember::new(&key(3), "zoe").expect("zoe");
        walter.create_group().expect("group");
        let welcome = walter
            .add_members(&[petra.key_package().expect("kp"), zoe.key_package().expect("kp")])
            .expect("add")
            .expect("a welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");

        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let chan = |u: &str| {
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![u.into()], [7u8; 32])
        };

        let log = crate::MemLog::default();
        for seq in 1..=2u64 {
            log.push(walter_event(seq));
        }
        let store = crate::MemStateStore::default();
        store
            .update(|st| {
                for m in ["petra", "zoe"] {
                    st.outbound.insert(m.into(), OutboundCursor { ack_seen: true, ..Default::default() });
                }
                true
            })
            .await;
        let (wake_w, wake_w_rx) = watch::channel(0u64);
        let (health_w, _hw) = watch::channel(GroupHealth::default());
        let walter_handle = spawn_group(
            chan(&url),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into(), "zoe".into()]).with_resend(first, cap),
            log.clone(),
            store,
            NullSink,
            wake_w_rx,
            health_w,
        );

        let sink = Sink::default();
        let (wake_p, wake_p_rx) = watch::channel(0u64);
        let (health_p, _hp) = watch::channel(GroupHealth::default());
        let petra_handle = spawn_group(
            chan(&url),
            MlsChannel::new(petra),
            GroupNetConfig::fast("petra".into(), vec!["walter".into(), "zoe".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            sink.clone(),
            wake_p_rx,
            health_p,
        );
        Trio { walter: walter_handle, petra: petra_handle, sink, _keep: (relay, wake_w, wake_p, log) }
    }

    struct Trio {
        walter: GroupHandle,
        petra: GroupHandle,
        sink: Sink,
        _keep: (nostr_relay_builder::MockRelay, watch::Sender<u64>, watch::Sender<u64>, crate::MemLog),
    }

    fn count(sink: &Sink) -> usize {
        sink.0.lock().expect("sink").len()
    }

    fn silent(names: &[&str]) -> OutboxReach {
        OutboxReach { silent: names.iter().map(|n| (*n).to_string()).collect(), ..OutboxReach::default() }
    }

    /// A round rewinds to the lowest floor it may reach: zoe (silent) pins
    /// the floor at 1, petra (heard) at 3, so the round starts at 3 - and
    /// the open rounds still reach back to zoe.
    #[test]
    fn a_round_rewinds_only_as_far_as_a_reachable_peer() {
        let mut st = TransportState::default();
        st.outbound.insert("zoe".into(), OutboundCursor { acked_floor: 1, ack_seen: true, ..Default::default() });
        st.outbound.insert("petra".into(), OutboundCursor { acked_floor: 3, ack_seen: true, ..Default::default() });
        let envs: Vec<_> = (2..=5).map(walter_event).collect();
        let reach = silent(&["zoe"]);
        assert_eq!(reachable_floor(&st, &cfg(), &envs, &reach, false), Ok(Some(3)));
        assert_eq!(reachable_floor(&st, &cfg(), &envs, &reach, true), Ok(Some(1)));
        assert_eq!(
            reachable_floor(&st, &cfg(), &envs, &silent(&["zoe", "petra"]), false),
            Err(Quiet::PeersSilent)
        );
        let locked = OutboxReach { locked_out: true, ..Default::default() };
        assert_eq!(reachable_floor(&st, &cfg(), &envs, &locked, true), Err(Quiet::LockedOut));
        st.outbound.insert("zoe".into(), OutboundCursor { acked_floor: 5, ack_seen: true, ..Default::default() });
        st.outbound.insert("petra".into(), OutboundCursor { acked_floor: 5, ack_seen: true, ..Default::default() });
        assert_eq!(reachable_floor(&st, &cfg(), &envs, &locked, false), Ok(None), "nobody owed");
    }

    /// The first pass plus the open rounds, two frames each.
    fn opening() -> usize {
        2 + 2 * usize::try_from(OPEN_ROUNDS).expect("small")
    }

    /// **Nobody owed is listening: the re-offers stop, and resume on the
    /// event.** Field: a seat re-offered its whole tail every ten minutes,
    /// for ever, to peers that were gone or split.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_silent_peer_gets_no_re_offers_until_it_is_heard() {
        let Trio { walter, petra, sink, _keep } = trio(Duration::from_millis(50), Duration::from_secs(30)).await;
        walter.set_reach(silent(&["petra", "zoe"]));
        // rounds fire at ~0.05, 0.15, 0.35, 0.75, 1.55, 3.15 s
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(count(&sink), opening(), "after the open rounds nothing is re-offered to silent peers");

        // petra is heard again; the next natural round would be ~1.3 s away
        walter.set_reach(silent(&["zoe"]));
        let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
        while count(&sink) < opening() + 2 {
            assert!(tokio::time::Instant::now() < deadline, "the heard peer was not re-offered on the event");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        walter.shutdown().await;
        petra.shutdown().await;
    }

    /// Case (b): one peer gone for good, one heard but slow. The slow one
    /// keeps getting its resends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_heard_slow_peer_keeps_its_resends_beside_a_silent_one() {
        let Trio { walter, petra, sink, _keep } = trio(Duration::from_millis(50), Duration::from_millis(200)).await;
        walter.set_reach(silent(&["zoe"]));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(count(&sink) >= opening() + 8, "the heard peer's resends stopped: {}", count(&sink));
        walter.shutdown().await;
        petra.shutdown().await;
    }

    /// H1: a named ask wider than one window. The sender reads one window
    /// below its highest seq; a seq under that read is unknown to it, not
    /// absent - it is neither resent nor answered `gone` (it was, and the
    /// asker gave the seq up for good).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_seq_below_the_read_window_is_never_answered_gone() {
        use crate::gap::{GapAnswer, GapFrame};
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        #[derive(Clone, Default)]
        struct Cap(std::sync::Arc<std::sync::Mutex<(Vec<u64>, Vec<GapAnswer>)>>);
        impl EngineSink for Cap {
            async fn deliver(&self, _f: &MemberId, env: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
                self.0.lock().expect("cap").0.push(env.seq);
                Ok(())
            }
            async fn peer_seen(&self, _m: &MemberId) {}
            async fn send_failed(&self, _m: &MemberId, _r: &str) {}
            async fn gap_frame(&self, _m: &MemberId, frame: &GapFrame) {
                if let GapFrame::Answer(a) = frame {
                    self.0.lock().expect("cap").1.push(a.clone());
                }
            }
        }

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(1), "walter").expect("walter");
        let petra = MlsMember::new(&key(2), "petra").expect("petra");
        walter.create_group().expect("group");
        let welcome = walter.add_members(&[petra.key_package().expect("kp")]).expect("add").expect("welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");
        // without the 60-notes-per-minute default: a hundred frames here
        let relay = nostr_relay_builder::LocalRelay::new(nostr_relay_builder::RelayBuilder::default().rate_limit(
            nostr_relay_builder::builder::RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 },
        ));
        relay.run().await.expect("relay");
        let url = relay.url().await.to_string();
        let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);

        let log = crate::MemLog::default();
        for seq in 1..=1_100 {
            log.push(walter_event(seq));
        }
        let (_ww, wake_w) = watch::channel(0u64);
        let (hw, _hw) = watch::channel(GroupHealth::default());
        let walter = spawn_group(
            chan(),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()])
                .with_resend(Duration::from_secs(600), Duration::from_secs(600)),
            log,
            crate::MemStateStore::default(),
            NullSink,
            wake_w,
            hw,
        );
        let cap = Cap::default();
        let (_wp, wake_p) = watch::channel(0u64);
        let (hp, _hp) = watch::channel(GroupHealth::default());
        let petra = spawn_group(
            chan(),
            MlsChannel::new(petra),
            GroupNetConfig::fast("petra".into(), vec!["walter".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            cap.clone(),
            wake_p,
            hp,
        );
        let wait = |n_seqs: usize, n_answers: usize| {
            let cap = cap.clone();
            async move {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                loop {
                    let (s, a) = cap.0.lock().expect("cap").clone();
                    if s.len() >= n_seqs && a.len() >= n_answers {
                        return (s, a);
                    }
                    assert!(tokio::time::Instant::now() < deadline, "got {s:?} {a:?}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        };
        // the outbox's first pass is not what this test reads
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while cap.0.lock().expect("cap").0.len() < 1_100 {
            assert!(tokio::time::Instant::now() < deadline, "the first pass never landed");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(walter.answer_gap("petra".into(), vec![5, 1_100], None));
        let (_, answers) = wait(0, 1).await;
        assert_eq!(answers[0].resent, vec![1_100], "the seq in the read is resent");
        assert!(answers[0].gone.is_empty(), "a seq below the read is not gone: {:?}", answers[0].gone);
        walter.shutdown().await;
        petra.shutdown().await;
        drop(relay);
    }

    /// Re-review 3: a refused reservation holds the outbox cursor; nothing
    /// is skipped as a framing error, and the frames go out once the disk
    /// takes the reservation again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_reservation_holds_the_outbox_cursor() {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        #[derive(Clone, Default)]
        struct Seen(std::sync::Arc<std::sync::Mutex<Vec<u64>>>);
        impl EngineSink for Seen {
            async fn deliver(&self, _f: &MemberId, e: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
                self.0.lock().expect("seen").push(e.seq);
                Ok(())
            }
            async fn peer_seen(&self, _m: &MemberId) {}
            async fn send_failed(&self, _m: &MemberId, _r: &str) {}
        }

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(1), "walter").expect("walter");
        let petra = MlsMember::new(&key(2), "petra").expect("petra");
        walter.create_group().expect("group");
        let welcome = walter.add_members(&[petra.key_package().expect("kp")]).expect("add").expect("welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");
        let disk_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ok = disk_ok.clone();
        walter.reserve_own_sends(
            crate::mls::OwnMarks::new(),
            Box::new(move |_: &crate::mls::OwnMarks| ok.load(std::sync::atomic::Ordering::SeqCst)),
        );
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);
        let seen = Seen::default();
        let (_wp, wake_p) = watch::channel(0u64);
        let (hp, _hp) = watch::channel(GroupHealth::default());
        let petra = spawn_group(
            chan(),
            MlsChannel::new(petra),
            GroupNetConfig::fast("petra".into(), vec!["walter".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            seen.clone(),
            wake_p,
            hp,
        );
        let log = crate::MemLog::default();
        for seq in 1..=5 {
            log.push(walter_event(seq));
        }
        let store = crate::MemStateStore::default();
        let (_ww, wake_w) = watch::channel(0u64);
        let (hw, _hw) = watch::channel(GroupHealth::default());
        let walter = spawn_group(
            chan(),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()])
                .with_resend(Duration::from_secs(600), Duration::from_secs(600)),
            log,
            store.clone(),
            NullSink,
            wake_w,
            hw,
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(store.load().await.group.unwrap_or_default().log_seq, 0, "the cursor holds");
        assert!(seen.0.lock().expect("seen").is_empty(), "nothing went out unreserved");
        disk_ok.store(true, std::sync::atomic::Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while seen.0.lock().expect("seen").len() < 5 {
            assert!(tokio::time::Instant::now() < deadline, "the held frames never went out");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(*seen.0.lock().expect("seen"), vec![1, 2, 3, 4, 5], "every envelope, none skipped");
        walter.shutdown().await;
        petra.shutdown().await;
    }

    /// D2 Q1-B: a sheet's `chain_seq` reaches the engine as its sender's,
    /// even when the sheet says nothing about this seat; a sheet without
    /// one (an older writer) hands nothing over.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sheets_chain_seq_reaches_the_engine() {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        #[derive(Clone, Default)]
        struct Seqs(std::sync::Arc<std::sync::Mutex<Vec<(MemberId, u64)>>>);
        impl EngineSink for Seqs {
            async fn deliver(&self, _f: &MemberId, _e: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
                Ok(())
            }
            async fn peer_seen(&self, _m: &MemberId) {}
            async fn send_failed(&self, _m: &MemberId, _r: &str) {}
            async fn peer_chain_seq(&self, m: &MemberId, seq: u64) {
                self.0.lock().expect("seqs").push((m.clone(), seq));
            }
        }

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(1), "walter").expect("walter");
        let petra = MlsMember::new(&key(2), "petra").expect("petra");
        walter.create_group().expect("group");
        let welcome = walter.add_members(&[petra.key_package().expect("kp")]).expect("add").expect("welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");
        let petra = MlsChannel::new(petra);
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);
        let seqs = Seqs::default();
        let (_ww, wake_w) = watch::channel(0u64);
        let (hw, _hw) = watch::channel(GroupHealth::default());
        let walter = spawn_group(
            chan(),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            seqs.clone(),
            wake_w,
            hw,
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
        for chain_seq in [0, 41] {
            let mut ack = crate::group_ack::GroupAck::new("petra".into(), std::collections::BTreeMap::new());
            ack.chain_seq = chain_seq;
            let frame = petra.group_control_frame(&ack.to_frame()).expect("sheet");
            chan().publish_frame(&frame.exporter, &frame.ciphertext).await.expect("publish the sheet");
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while seqs.0.lock().expect("seqs").is_empty() {
            assert!(tokio::time::Instant::now() < deadline, "the chain seq never reached the engine");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(*seqs.0.lock().expect("seqs"), vec![("petra".to_string(), 41)], "a zero was handed over");
        walter.shutdown().await;
    }

    /// A gap want is answered with exactly the missing own frames, fresh,
    /// past any budget; a seq that is not an own envelope is answered
    /// `gone`, one past the publish cursor is left to the outbox, and a
    /// second want inside the debounce gets nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_gap_want_is_answered_with_exactly_the_missing_frames() {
        use crate::gap::{GapAnswer, GapFrame};
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        #[derive(Clone, Default)]
        struct Cap(std::sync::Arc<std::sync::Mutex<(Vec<u64>, Vec<GapAnswer>)>>);
        impl EngineSink for Cap {
            async fn deliver(&self, _f: &MemberId, env: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
                self.0.lock().expect("cap").0.push(env.seq);
                Ok(())
            }
            async fn peer_seen(&self, _m: &MemberId) {}
            async fn send_failed(&self, _m: &MemberId, _r: &str) {}
            async fn gap_frame(&self, _m: &MemberId, frame: &GapFrame) {
                if let GapFrame::Answer(a) = frame {
                    self.0.lock().expect("cap").1.push(a.clone());
                }
            }
        }

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(1), "walter").expect("walter");
        let petra = MlsMember::new(&key(2), "petra").expect("petra");
        walter.create_group().expect("group");
        let welcome = walter.add_members(&[petra.key_package().expect("kp")]).expect("add").expect("welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");
        // without the 60-notes-per-minute default: a hundred frames here
        let relay = nostr_relay_builder::LocalRelay::new(nostr_relay_builder::RelayBuilder::default().rate_limit(
            nostr_relay_builder::builder::RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 },
        ));
        relay.run().await.expect("relay");
        let url = relay.url().await.to_string();
        let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);

        let log = crate::MemLog::default();
        log.push(walter_event(1));
        log.push(molt_core::EventEnvelope { by: "zoe".into(), prev_seq: 0, ..walter_event(2) });
        for seq in 3..=100 {
            log.push(walter_event(seq));
        }
        let (_ww, wake_w) = watch::channel(0u64);
        let (hw, _hw) = watch::channel(GroupHealth::default());
        let walter = spawn_group(
            chan(),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()])
                .with_resend(Duration::from_secs(600), Duration::from_secs(600)),
            log,
            crate::MemStateStore::default(),
            NullSink,
            wake_w,
            hw,
        );
        let cap = Cap::default();
        let (_wp, wake_p) = watch::channel(0u64);
        let (hp, _hp) = watch::channel(GroupHealth::default());
        let petra = spawn_group(
            chan(),
            MlsChannel::new(petra),
            GroupNetConfig::fast("petra".into(), vec!["walter".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            cap.clone(),
            wake_p,
            hp,
        );
        let wait = |n_seqs: usize, n_answers: usize| {
            let cap = cap.clone();
            async move {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                loop {
                    let (s, a) = cap.0.lock().expect("cap").clone();
                    if s.len() >= n_seqs && a.len() >= n_answers {
                        return (s, a);
                    }
                    assert!(tokio::time::Instant::now() < deadline, "got {s:?} {a:?}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        };
        let first: Vec<u64> = std::iter::once(1).chain(3..=100).collect();
        // a stored replay arrives newest first: the first pass has no order
        let (mut seqs, _) = wait(99, 0).await;
        seqs.sort_unstable();
        assert_eq!(seqs, first, "the first pass");

        // seq 1 again, 2 is not walter's, 999 is past the cursor
        assert!(walter.answer_gap("petra".into(), vec![1, 2, 999], None));
        let (seqs, answers) = wait(100, 1).await;
        assert_eq!(seqs[99..], [1], "exactly seq 1 again");
        assert_eq!(answers[0], GapAnswer::new("walter".into(), "petra".into(), vec![1], vec![2]));

        // seq 1 is refused for a while; 3 is not. The answer follows the
        // re-publications, so a re-published 1 would be here by then.
        assert!(walter.answer_gap("petra".into(), vec![1, 3], None));
        let (seqs, answers) = wait(101, 2).await;
        assert_eq!(seqs[100..], [3], "seq 1 is not re-published twice: {seqs:?}");
        assert_eq!(answers[1].resent, vec![3]);

        // a range want is listed, nothing re-published
        assert!(walter.answer_gap("petra".into(), Vec::new(), Some((0, 10))));
        let (seqs, answers) = wait(101, 3).await;
        let listing = answers[2].listing.clone().expect("a listing");
        assert_eq!((listing.after, listing.through, listing.own), (0, 10, vec![1, 3, 4, 5, 6, 7, 8, 9, 10]));
        assert_eq!(seqs.len(), 101, "a listing re-publishes nothing");

        // the per-asker budget: 64 frames per window, two spent already
        assert!(walter.answer_gap("petra".into(), (4..=70).collect(), None));
        let resent = |a: &[GapAnswer]| a.iter().map(|x| x.resent.len()).sum::<usize>();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while resent(&cap.0.lock().expect("cap").1) < 64 {
            assert!(tokio::time::Instant::now() < deadline, "the budget's frames never all came");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(walter.answer_gap("petra".into(), vec![80], None));
        tokio::time::sleep(Duration::from_secs(2)).await;
        let (seqs, answers) = cap.0.lock().expect("cap").clone();
        assert_eq!(resent(&answers), 64, "the window's budget holds: {answers:?}");
        assert_eq!(seqs.iter().filter(|s| **s == 80).count(), 1, "past the budget nothing goes out");
        walter.shutdown().await;
        petra.shutdown().await;
        drop(relay);
    }

    /// The asker names its lowest seqs first and a high one later, while
    /// more than a queue of lower ones is outstanding: the high one is
    /// served (it was dropped on every ask), and a flood of wants still
    /// gets no more than the window's 64 frames.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_named_seq_above_a_full_queue_is_served_inside_the_budget() {
        use crate::gap::{GapAnswer, GapFrame};
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;

        #[derive(Clone, Default)]
        struct Cap(std::sync::Arc<std::sync::Mutex<(Vec<u64>, Vec<GapAnswer>)>>);
        impl EngineSink for Cap {
            async fn deliver(&self, _f: &MemberId, env: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
                self.0.lock().expect("cap").0.push(env.seq);
                Ok(())
            }
            async fn peer_seen(&self, _m: &MemberId) {}
            async fn send_failed(&self, _m: &MemberId, _r: &str) {}
            async fn gap_frame(&self, _m: &MemberId, frame: &GapFrame) {
                if let GapFrame::Answer(a) = frame {
                    self.0.lock().expect("cap").1.push(a.clone());
                }
            }
        }

        let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
        let mut walter = MlsMember::new(&key(1), "walter").expect("walter");
        let petra = MlsMember::new(&key(2), "petra").expect("petra");
        walter.create_group().expect("group");
        let welcome = walter.add_members(&[petra.key_package().expect("kp")]).expect("add").expect("welcome");
        let mut petra = petra;
        petra.join_from_welcome(&welcome).expect("petra joins");
        let relay = nostr_relay_builder::LocalRelay::new(nostr_relay_builder::RelayBuilder::default().rate_limit(
            nostr_relay_builder::builder::RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 },
        ));
        relay.run().await.expect("relay");
        let url = relay.url().await.to_string();
        let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);

        let log = crate::MemLog::default();
        for seq in 1..=400 {
            log.push(walter_event(seq));
        }
        let (_ww, wake_w) = watch::channel(0u64);
        let (hw, _hw) = watch::channel(GroupHealth::default());
        let walter = spawn_group(
            chan(),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into()])
                .with_resend(Duration::from_secs(600), Duration::from_secs(600)),
            log,
            crate::MemStateStore::default(),
            NullSink,
            wake_w,
            hw,
        );
        let cap = Cap::default();
        let (_wp, wake_p) = watch::channel(0u64);
        let (hp, _hp) = watch::channel(GroupHealth::default());
        let petra = spawn_group(
            chan(),
            MlsChannel::new(petra),
            GroupNetConfig::fast("petra".into(), vec!["walter".into()]),
            crate::MemLog::default(),
            crate::MemStateStore::default(),
            cap.clone(),
            wake_p,
            hp,
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while cap.0.lock().expect("cap").0.len() < 400 {
            assert!(tokio::time::Instant::now() < deadline, "the first pass never landed");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let asked = tokio::time::Instant::now();
        assert!(walter.answer_gap("petra".into(), (1..=64).collect(), None));
        assert!(walter.answer_gap("petra".into(), (65..=128).collect(), None));
        assert!(walter.answer_gap("petra".into(), vec![302], None));
        let resent = |a: &[GapAnswer]| a.iter().flat_map(|x| x.resent.clone()).collect::<Vec<u64>>();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        // a want that lands while a turn is out joins the lowest and can meet
        // a spent window: the asker names it again, as its 10 s re-ask does
        let mut named = tokio::time::Instant::now();
        while !resent(&cap.0.lock().expect("cap").1).contains(&302) {
            assert!(tokio::time::Instant::now() < deadline, "the named high seq was never served");
            if named.elapsed() >= Duration::from_secs(10) {
                named = tokio::time::Instant::now();
                assert!(walter.answer_gap("petra".into(), vec![302], None));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(walter.answer_gap("petra".into(), (129..=192).collect(), None));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (_, answers) = cap.0.lock().expect("cap").clone();
        let resent = resent(&answers);
        // a slow run may span more than one budget window
        let windows = usize::try_from(asked.elapsed().as_secs() / GAP_ANSWER_EVERY.as_secs() + 1).expect("windows");
        assert!(resent.len() <= 64 * windows, "the budget holds: {} in {windows} windows", resent.len());
        walter.shutdown().await;
        petra.shutdown().await;
        drop(relay);
    }

    /// Every seq a turn was asked lands in exactly one bucket of its log
    /// line: re-published, gone, refused, failed, never offered, or cut.
    #[test]
    fn a_gap_turn_report_accounts_for_every_asked_seq() {
        let span = |n, lo, hi| SeqSpan { n, lo, hi };
        let r = GapTurnReport::of(&[13, 3, 5, 7, 9, 11, 2000], 1000, |s| s == 5, &[3, 9], &[7], &[11]);
        assert_eq!(r.asked, span(7, 3, 2000));
        assert_eq!(r.resent, span(2, 3, 9));
        assert_eq!(r.gone, span(1, 7, 7));
        assert_eq!(r.refused, span(1, 5, 5));
        assert_eq!(r.failed, span(1, 11, 11));
        assert_eq!(r.beyond, span(1, 2000, 2000));
        assert_eq!(r.cut, span(1, 13, 13));
        assert_eq!(SeqSpan::of([]), span(0, 0, 0));
    }

    /// A gap queue as the sender's loop drives it.
    trait GapQueue: Default {
        fn name(&mut self, want: Vec<u64>);
        fn keep(&mut self, later: Vec<u64>);
        fn split(self, room: usize, servable: impl Fn(u64) -> bool) -> (Vec<u64>, Vec<u64>);
    }

    impl GapQueue for GapAsk {
        fn name(&mut self, want: Vec<u64>) {
            GapAsk::name(self, want);
        }
        fn keep(&mut self, later: Vec<u64>) {
            GapAsk::keep(self, later);
        }
        fn split(self, room: usize, servable: impl Fn(u64) -> bool) -> (Vec<u64>, Vec<u64>) {
            let (reserved, base, later) = GapAsk::split(self, room, servable);
            (turn_reads(reserved, &base).0, later)
        }
    }

    /// One turn as `gap_loop` takes it: the seqs answered, the log reads,
    /// the remainder. Every answered seq is read, no read is wider than a
    /// window, no seq is answered twice.
    fn gap_turn(q: GapAsk, room: usize, servable: impl Fn(u64) -> bool) -> (Vec<u64>, Vec<(u64, u64)>, Vec<u64>) {
        let (reserved, base, later) = q.split(room, servable);
        let (serve, reads) = turn_reads(reserved, &base);
        assert!(serve.windows(2).all(|w| w[0] < w[1]), "a seq answered twice: {serve:?}");
        assert!(reads.iter().all(|(a, b)| a <= b && b - a <= crate::gap::GAP_RANGE_MAX), "too wide: {reads:?}");
        assert!(serve.iter().all(|s| reads.iter().any(|(a, b)| a <= s && s <= b)), "unread: {serve:?} {reads:?}");
        (serve, reads, later)
    }

    /// The v0.1.4 queue: the lowest 64, a remainder kept whole.
    #[derive(Default)]
    struct LowestFirst(std::collections::BTreeSet<u64>);

    impl GapQueue for LowestFirst {
        fn name(&mut self, want: Vec<u64>) {
            self.0.extend(want);
            while self.0.len() > crate::gap::GAP_MAX_SEQS {
                self.0.pop_last();
            }
        }
        fn keep(&mut self, later: Vec<u64>) {
            self.0.extend(later);
        }
        fn split(self, room: usize, servable: impl Fn(u64) -> bool) -> (Vec<u64>, Vec<u64>) {
            let mut now: Vec<u64> = self.0.into_iter().filter(|s| servable(*s)).collect();
            let later = now.split_off(room.min(now.len()));
            (now, later)
        }
    }

    /// One asker short of `1..=n`, one sender re-publishing a frame per
    /// `frame_ms`, in 100 ms steps: the asker names per 1 s tick its
    /// lowest seqs missing 2 s and not named for 10 s (at most 64); the
    /// sender's turns and budgets are `gap_loop`'s. The asker's contiguous
    /// prefix at `at_ms`, and the turns taken.
    fn gap_queue_run<Q: GapQueue>(n: u64, frame_ms: u64, at_ms: u64) -> (u64, u64) {
        let mut asked: std::collections::BTreeMap<u64, Option<u64>> = (1..=n).map(|s| (s, None)).collect();
        let mut landed = std::collections::BTreeSet::new();
        let mut serving = std::collections::VecDeque::new();
        let mut queue: Option<Q> = None;
        let (mut window, mut minute) = ((0u64, 0usize), (0u64, 0usize));
        let mut refused: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
        let (mut busy_until, mut turns) = (0u64, 0u64);
        for t in (0..=at_ms).step_by(100) {
            while serving.front().is_some_and(|(at, _)| *at <= t) {
                let Some((_, s)) = serving.pop_front() else { break };
                landed.insert(s);
                asked.remove(&s);
            }
            if t % 1_000 == 0 && t >= 2_000 {
                let want: Vec<u64> = asked
                    .iter()
                    .filter(|(_, a)| a.map_or(true, |a| t - a >= 10_000))
                    .map(|(s, _)| *s)
                    .take(crate::gap::GAP_MAX_SEQS)
                    .collect();
                for s in &want {
                    asked.insert(*s, Some(t));
                }
                if !want.is_empty() {
                    queue.get_or_insert_with(Q::default).name(want);
                }
            }
            if t < busy_until {
                continue;
            }
            let Some(q) = queue.take() else { continue };
            turns += 1;
            if t - window.0 >= 10_000 {
                window = (t, 0);
            }
            if t - minute.0 >= 60_000 {
                minute = (t, 0);
            }
            refused.retain(|_, at| t - *at < 60_000);
            let room = (crate::gap::GAP_MAX_SEQS - window.1).min(GAP_TURN_FRAMES).min(GAP_FRAMES_PER_MIN - minute.1);
            let (now, later) = q.split(room, |s| !refused.contains_key(&s));
            if !later.is_empty() && room == GAP_TURN_FRAMES {
                queue.get_or_insert_with(Q::default).keep(later);
            }
            let mut at = t;
            for s in now {
                refused.insert(s, t);
                at += frame_ms;
                serving.push_back((at, s));
                window.1 += 1;
                minute.1 += 1;
            }
            busy_until = at;
        }
        let frontier = (1..).take_while(|s| landed.contains(s)).count();
        (u64::try_from(frontier).expect("frontier"), turns)
    }

    /// Lowest first keeps the frontier moving: a long tail from a slow
    /// sender is served in order, the reserve costing at most a frame per
    /// turn against the v0.1.4 queue.
    #[test]
    fn a_long_tail_moves_the_frontier_as_lowest_first_does() {
        for (n, frame_ms) in [(200, 1_000), (500, 300), (1_000, 100)] {
            let (old, _) = gap_queue_run::<LowestFirst>(n, frame_ms, 60_000);
            let (new, turns) = gap_queue_run::<GapAsk>(n, frame_ms, 60_000);
            eprintln!("n={n} frame_ms={frame_ms} frontier_60s lowest_first={old} reserve={new} turns={turns}");
            assert!(new + turns >= old, "n={n} frame_ms={frame_ms}: frontier {new} after {turns} turns, lowest first {old}");
        }
    }

    /// (g): a want that lands while its asker's turn is out reserves its
    /// lowest seq the turn's remainder pushes out of the queue.
    #[test]
    fn a_want_landing_during_a_turn_is_reserved_on_requeue() {
        let asks = GapAsks::default();
        let to: MemberId = "petra".into();
        let mut q = GapAsk::default();
        q.name((1..=200).collect());
        let (_, _, later) = gap_turn(q, GAP_TURN_FRAMES, |_| true);
        asks.pending.lock().expect("asks").entry(to.clone()).or_default().name(vec![500, 501]);
        asks.requeue(&to, later);
        let q = asks.pending.lock().expect("asks").remove(&to).expect("queued");
        assert_eq!(q.reserved, Some(500), "{q:?}");
        assert!(q.seqs.iter().all(|s| *s < 500), "the reserved seq lies above the base: {q:?}");
        let (now, _, _) = gap_turn(q, GAP_TURN_FRAMES, |_| true);
        assert!(now.contains(&500), "the next turn serves it: {now:?}");
    }

    /// A want above a full queue whose lower seqs the sender never serves:
    /// its lowest left-out seq is served each next turn - the v0.1.4 queue
    /// dropped it on every ask.
    #[test]
    fn a_seq_named_above_a_full_queue_is_served_within_bounded_turns() {
        let above = |q: &GapAsk| q.reserved.map_or(true, |r| q.seqs.iter().all(|s| *s < r));
        let mut high: std::collections::BTreeSet<u64> = (300..=303).collect();
        let mut q = GapAsk::default();
        for _ in 0..4 {
            q.name((1..=64).collect());
            q.name(high.iter().copied().collect());
            assert!(above(&q), "the reserved seq lies above the base: {q:?}");
            let (now, _, later) = gap_turn(std::mem::take(&mut q), GAP_TURN_FRAMES, |s| s >= 300);
            q.keep(later);
            for s in now {
                high.remove(&s);
            }
        }
        assert!(high.is_empty(), "never served: {high:?}");

        let mut q = GapAsk::default();
        q.name((1..=64).collect());
        q.name((65..=128).collect());
        q.name(vec![302]);
        q.keep(129..=200);
        q.keep(vec![302, 5]);
        assert!(above(&q), "the reserved seq lies above the base: {q:?}");
        assert_eq!(q.seqs.len() + usize::from(q.reserved.is_some()), crate::gap::GAP_MAX_SEQS, "one want long");
        let (now, _, _) = gap_turn(q, GAP_TURN_FRAMES, |_| true);
        assert!(now.contains(&302) && now.contains(&1), "the next turn serves it beside the lowest: {now:?}");

        // a want whose lowest is queued already reserves what it leaves out
        let mut q = GapAsk::default();
        q.name((1..=64).collect());
        q.name(vec![5, 400]);
        assert_eq!(q.reserved, Some(400));
        assert!(above(&q), "the reserved seq lies above the base: {q:?}");
        gap_turn(q, GAP_TURN_FRAMES, |_| true);
    }

    /// Stale low seqs and a new want far above them every turn: the low
    /// slice keeps its own read and is answered, the reserved seq is read
    /// on its own - one wide read answered only the reserved seq.
    #[test]
    fn a_reserved_seq_far_above_the_lowest_is_read_on_its_own() {
        let mut q = GapAsk::default();
        let mut answered = std::collections::BTreeSet::new();
        for turn in 0..4u64 {
            q.name((1..=63).collect());
            q.name(vec![5_000 + turn]);
            let (now, reads, later) = gap_turn(std::mem::take(&mut q), GAP_TURN_FRAMES, |_| true);
            assert!(now.contains(&(5_000 + turn)), "the reserved seq: {now:?}");
            assert_eq!(reads.len(), 2, "two reads: {reads:?}");
            answered.extend(now);
            q.keep(later);
        }
        assert!((1..=15).all(|s| answered.contains(&s)), "the low slice is answered: {answered:?}");
    }

    /// A seat that concluded it is locked out re-offers nothing, not even
    /// the open rounds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_locked_out_seat_re_offers_nothing() {
        let Trio { walter, petra, sink, _keep } = trio(Duration::from_millis(50), Duration::from_millis(200)).await;
        walter.set_reach(OutboxReach { locked_out: true, ..OutboxReach::default() });
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(count(&sink), 2, "only the first pass went out");
        walter.set_reach(OutboxReach::default());
        let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
        while count(&sink) < 4 {
            assert!(tokio::time::Instant::now() < deadline, "the lifted lock-out did not resume the re-offer");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        walter.shutdown().await;
        petra.shutdown().await;
    }

    /// N3: a muted seat publishes nothing - no first offer of a new event,
    /// no re-offer, no control frame, no gap answer - and resumes unmuted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_muted_seat_publishes_nothing_until_unmuted() {
        let Trio { walter, petra, sink, _keep } = trio(Duration::from_millis(50), Duration::from_millis(200)).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while count(&sink) < 2 {
            assert!(tokio::time::Instant::now() < deadline, "the first pass never arrived");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        walter.set_reach(OutboxReach { muted: true, ..OutboxReach::default() });
        // a round already granted may still land
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = count(&sink);
        _keep.3.push(walter_event(3));
        let _ = _keep.1.send(3);
        assert!(!walter.publish_control(b"x".to_vec()), "a control frame is dropped");
        assert_eq!(walter.control_room(), 0);
        assert!(!walter.answer_gap("petra".into(), vec![1], None), "a gap answer is dropped");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(count(&sink), before, "nothing went out while muted");
        walter.set_reach(OutboxReach::default());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while count(&sink) <= before {
            assert!(tokio::time::Instant::now() < deadline, "unmuting did not resume the outbox");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        walter.shutdown().await;
        petra.shutdown().await;
    }

    /// A sender of many has eight frames under way at once, everybody else
    /// the whole queue; what went out makes room.
    #[tokio::test]
    async fn bulk_frames_leave_the_queue_to_others() {
        let Trio { walter, petra, _keep, .. } = trio(Duration::from_millis(50), Duration::from_millis(200)).await;
        // one thread: nothing leaves the queue before the next await
        let taken: Vec<_> = (0..BULK_QUEUED).map(|_| walter.publish_bulk(b"x".to_vec()).expect("a place")).collect();
        assert_eq!(walter.bulk_room(), 0);
        assert!(walter.publish_bulk(b"x".to_vec()).is_none(), "a ninth waits");
        assert!(walter.publish_control(b"y".to_vec()), "nobody else is limited");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while walter.bulk_room() < BULK_QUEUED {
            assert!(tokio::time::Instant::now() < deadline, "room {}", walter.bulk_room());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for t in taken {
            assert_eq!(t.await, Ok(()), "a relay took it");
        }
        let left = walter.publish_bulk(b"z".to_vec()).expect("a place");
        walter.withdraw();
        walter.shutdown().await;
        assert!(left.await.is_err(), "it ended with its runtime");
        petra.shutdown().await;
    }

    /// A seat pins the tail only while its OWN floor stands across rounds
    /// in which it was heard and owed; a moving floor, silence, a lockout
    /// or a paid-off tail restart the count. A silent seat blames nobody.
    #[test]
    fn a_seat_pins_only_while_its_own_floor_stands_heard_and_owed() {
        let mut st = TransportState::default();
        let cur = |f| OutboundCursor { acked_floor: f, ack_seen: true, ..Default::default() };
        st.outbound.insert("petra".into(), cur(0));
        st.outbound.insert("zoe".into(), cur(1));
        let envs: Vec<_> = (1..=5).map(walter_event).collect();
        let cfg = GroupNetConfig::fast("walter".into(), vec!["petra".into(), "zoe".into(), "olaf".into()]);
        let reach = silent(&["petra"]);
        let mut clock = StallClock::new();
        let pins = |c: &StallClock, st: &TransportState, r: &OutboxReach, n| c.pinning(st, &cfg, &envs, r, n);
        clock.observe_stand(owed_now(&st, &cfg, &envs), &reach);
        assert!(pins(&clock, &st, &reach, 2).is_empty(), "one round proves nothing");
        clock.observe_stand(owed_now(&st, &cfg, &envs), &reach);
        assert_eq!(pins(&clock, &st, &reach, 2), vec!["zoe".to_string()], "the silent petra is not blamed");
        st.outbound.insert("zoe".into(), cur(3));
        assert!(pins(&clock, &st, &reach, 2).is_empty(), "a moved floor clears at once");
        clock.observe_stand(owed_now(&st, &cfg, &envs), &reach);
        assert!(pins(&clock, &st, &reach, 2).is_empty(), "and the count starts again");
        clock.observe_stand(owed_now(&st, &cfg, &envs), &OutboxReach::default());
        clock.observe_stand(owed_now(&st, &cfg, &envs), &OutboxReach::default());
        assert_eq!(pins(&clock, &st, &OutboxReach::default(), 2), vec!["petra".to_string(), "zoe".to_string()]);
        let locked = OutboxReach { locked_out: true, ..OutboxReach::default() };
        assert!(pins(&clock, &st, &locked, 2).is_empty(), "a locked-out seat blames nobody");

        // the status mark: a floor that moves between every two rounds is
        // never marked; one that stood through more than one round is
        let mut clock = StallClock::new();
        let none = OutboxReach::default();
        for f in 0..4 {
            st.outbound.insert("zoe".into(), cur(f));
            clock.observe_stand(owed_now(&st, &cfg, &envs), &none);
            assert!(!pins(&clock, &st, &none, PIN_MARK_ROUNDS).contains(&"zoe".to_string()), "a returning seat");
        }
        clock.observe_stand(owed_now(&st, &cfg, &envs), &none);
        assert!(!pins(&clock, &st, &none, PIN_MARK_ROUNDS).contains(&"zoe".to_string()), "one round stood");
        clock.observe_stand(owed_now(&st, &cfg, &envs), &none);
        assert!(pins(&clock, &st, &none, PIN_MARK_ROUNDS).contains(&"zoe".to_string()), "two rounds stood");
        st.outbound.insert("petra".into(), cur(5));
        st.outbound.insert("zoe".into(), cur(5));
        assert!(pins(&clock, &st, &OutboxReach::default(), 2).is_empty(), "nobody owed");
    }

    /// Signals, the last report, every seat ever marked.
    type Blames = (Signals, Option<AckFloors>, Vec<MemberId>);
    #[derive(Clone, Default)]
    struct BlameSink(std::sync::Arc<std::sync::Mutex<Blames>>);
    impl EngineSink for BlameSink {
        async fn deliver(&self, _f: &MemberId, _e: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
            Ok(())
        }
        async fn peer_seen(&self, _m: &MemberId) {}
        async fn send_failed(&self, m: &MemberId, r: &str) {
            self.0.lock().expect("sink").0.push((m.clone(), Some(r.to_string())));
        }
        async fn send_ok(&self, m: &MemberId) {
            self.0.lock().expect("sink").0.push((m.clone(), None));
        }
        async fn ack_floors(&self, floors: &AckFloors) {
            let mut g = self.0.lock().expect("sink");
            g.2.extend(floors.pinning.iter().cloned());
            g.1 = Some(floors.clone());
        }
    }

    impl BlameSink {
        fn failed(&self) -> Vec<String> {
            let seen = self.0.lock().expect("sink").0.clone();
            let mut out: Vec<String> = seen.iter().filter(|(_, r)| r.is_some()).map(|(m, _)| m.clone()).collect();
            out.dedup();
            out
        }

        fn floors(&self) -> Option<AckFloors> {
            self.0.lock().expect("sink").1.clone()
        }

        fn ever_marked(&self, m: &str) -> bool {
            self.0.lock().expect("sink").2.iter().any(|p| p == m)
        }

        async fn until(&self, what: &str, ok: impl Fn(&BlameSink) -> bool) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            while !ok(self) {
                assert!(tokio::time::Instant::now() < deadline, "{what}: {:?}", self.0.lock().expect("sink").0);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// Walter alone in the group with two own events; petra and zoe at the
    /// given floors, olaf an older build that never acked.
    async fn stuck_trio(
        floors: [(&str, u64); 2],
        sink: BlameSink,
    ) -> (GroupHandle, crate::MemStateStore, watch::Sender<u64>, nostr_relay_builder::MockRelay) {
        let (h, st, w, r, _log) = stuck_trio_with(floors, sink, Duration::from_millis(10), Duration::from_millis(40)).await;
        (h, st, w, r)
    }

    async fn stuck_trio_with(
        floors: [(&str, u64); 2],
        sink: BlameSink,
        first: Duration,
        cap: Duration,
    ) -> (GroupHandle, crate::MemStateStore, watch::Sender<u64>, nostr_relay_builder::MockRelay, crate::MemLog) {
        use crate::mls::MlsMember;
        use ed25519_dalek::SigningKey;
        let mut walter = MlsMember::new(&SigningKey::from_bytes(&[1u8; 32]), "walter").expect("walter");
        walter.create_group().expect("group");
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let log = crate::MemLog::default();
        for seq in 1..=2u64 {
            log.push(walter_event(seq));
        }
        let store = crate::MemStateStore::default();
        store
            .update(|st| {
                for (m, f) in floors {
                    st.outbound.insert(m.into(), OutboundCursor { acked_floor: f, ack_seen: true, ..Default::default() });
                }
                true
            })
            .await;
        let (wake, wake_rx) = watch::channel(0u64);
        let (health, _h) = watch::channel(GroupHealth::default());
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]),
            MlsChannel::new(walter),
            GroupNetConfig::fast("walter".into(), vec!["petra".into(), "zoe".into(), "olaf".into()])
                .with_resend(first, cap),
            log.clone(),
            store.clone(),
            sink,
            wake_rx,
            health,
        );
        (handle, store, wake, relay, log)
    }

    /// **The loud warning names the seat that pins the floor, and only it.**
    /// Field: one stuck peer, and the warning went out for every member.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_give_up_warning_names_only_the_seat_that_pins_the_floor() {
        let sink = BlameSink::default();
        let (walter, store, wake, _relay) = stuck_trio([("petra", 0), ("zoe", 2)], sink.clone()).await;
        sink.until("petra was never named", |s| !s.failed().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(sink.failed(), vec!["petra".to_string()], "zoe acked past the tail, olaf never acked");
        let floors = sink.floors().expect("a floor report");
        assert_eq!(floors.pinning, vec!["petra".to_string()]);
        assert_eq!(floors.floors.get("petra"), Some(&0));
        assert_eq!(floors.floors.get("zoe"), Some(&2));
        assert_eq!(floors.floors.get("olaf"), None, "a seat that never acked has no floor");

        // petra acks again: the mark and the warning clear
        store
            .update(|st| {
                if let Some(c) = st.outbound.get_mut("petra") {
                    c.acked_floor = 2;
                }
                true
            })
            .await;
        let _ = wake.send(1);
        sink.until("petra's warning never cleared", |s| {
            s.0.lock().expect("sink").0.iter().any(|(m, r)| m == "petra" && r.is_none())
        })
        .await;
        sink.until("the mark never cleared", |s| s.floors().is_some_and(|f| f.pinning.is_empty())).await;
        walter.shutdown().await;
    }

    /// A silent seat below the floor is not blamed; the heard seat that
    /// pins the round's floor is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_silent_seat_is_not_blamed_for_the_floor() {
        let sink = BlameSink::default();
        let (walter, _store, _wake, _relay) = stuck_trio([("petra", 0), ("zoe", 1)], sink.clone()).await;
        walter.set_reach(silent(&["petra"]));
        sink.until("zoe was never named", |s| !s.failed().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(sink.failed(), vec!["zoe".to_string()]);
        assert_eq!(sink.floors().expect("report").pinning, vec!["zoe".to_string()]);
        walter.shutdown().await;
    }

    async fn set_floor(store: &crate::MemStateStore, m: &str, f: u64) {
        store
            .update(|st| {
                if let Some(c) = st.outbound.get_mut(m) {
                    c.acked_floor = f;
                }
                true
            })
            .await;
    }

    /// Review 2026-11-29: a silent seat holds the group floor for days and
    /// a healthy seat acks every own message within moments. The healthy
    /// seat is never warned and never marked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_healthy_seat_is_never_blamed_beside_a_silent_one() {
        let sink = BlameSink::default();
        let (walter, store, wake, _relay, log) =
            stuck_trio_with([("petra", 0), ("zoe", 2)], sink.clone(), Duration::from_millis(100), Duration::from_millis(200))
                .await;
        walter.set_reach(silent(&["petra"]));
        for seq in 3..=42u64 {
            log.push(walter_event(seq));
            let _ = wake.send(seq);
            tokio::time::sleep(Duration::from_millis(20)).await;
            set_floor(&store, "zoe", seq).await;
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        assert!(sink.failed().is_empty(), "{:?}", sink.0.lock().expect("sink").0);
        assert!(!sink.ever_marked("zoe") && !sink.ever_marked("petra"));
        walter.shutdown().await;
    }

    /// A returning seat working through its backlog moves its floor every
    /// round: it is not shown as not acknowledging.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_returning_seat_with_a_moving_floor_is_not_marked() {
        let sink = BlameSink::default();
        let (walter, store, _wake, _relay, log) =
            stuck_trio_with([("petra", 0), ("zoe", 60)], sink.clone(), Duration::from_millis(20), Duration::from_millis(40))
                .await;
        for seq in 3..=60u64 {
            log.push(walter_event(seq));
        }
        for f in 1..=60u64 {
            set_floor(&store, "petra", f).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(sink.failed().is_empty(), "{:?}", sink.0.lock().expect("sink").0);
        assert!(!sink.ever_marked("petra"));
        walter.shutdown().await;
    }

    /// Nobody ever acked (older builds only): no floor, no round, nobody
    /// named - the plain cursor behaviour.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn seats_that_never_ack_are_never_named() {
        let sink = BlameSink::default();
        let (walter, _store, _wake, _relay) = stuck_trio([("x", 0), ("y", 0)], sink.clone()).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(sink.failed().is_empty());
        assert!(sink.floors().is_none_or(|f| f.floors.is_empty() && f.pinning.is_empty()));
        walter.shutdown().await;
    }

    /// What petra received from the sender, in arrival order, and the gap
    /// answers addressed to her.
    #[derive(Clone, Default)]
    struct Arrivals(std::sync::Arc<std::sync::Mutex<(Vec<u64>, Vec<crate::gap::GapAnswer>)>>);
    impl EngineSink for Arrivals {
        async fn deliver(&self, _f: &MemberId, env: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
            self.0.lock().expect("arrivals").0.push(env.seq);
            Ok(())
        }
        async fn peer_seen(&self, _m: &MemberId) {}
        async fn send_failed(&self, _m: &MemberId, _r: &str) {}
        async fn gap_frame(&self, _m: &MemberId, frame: &crate::gap::GapFrame) {
            if let crate::gap::GapFrame::Answer(a) = frame {
                self.0.lock().expect("arrivals").1.push(a.clone());
            }
        }
    }

    impl Arrivals {
        fn seqs(&self) -> Vec<u64> {
            self.0.lock().expect("arrivals").0.clone()
        }
        fn answers(&self) -> Vec<crate::gap::GapAnswer> {
            self.0.lock().expect("arrivals").1.clone()
        }
        async fn until(&self, what: &str, secs: u64, done: impl Fn(&[u64]) -> bool) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
            while !done(&self.seqs()) {
                assert!(tokio::time::Instant::now() < deadline, "{what}: {} arrived", self.seqs().len());
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    /// `who` with `n` own envelopes and the cursor `(log_seq, offered)`
    /// (nothing at the relay yet), owed to petra at floor 0: its first stall
    /// round re-offers the whole tail. Petra listens and never acks.
    struct TailPair {
        who: String,
        sender: GroupHandle,
        petra: GroupHandle,
        arrivals: Arrivals,
        log: crate::MemLog,
        next: std::sync::atomic::AtomicU64,
        wake: watch::Sender<u64>,
        _relay: nostr_relay_builder::LocalRelay,
    }

    impl TailPair {
        async fn new(who: &str, n: u64, cursor: (u64, u64)) -> TailPair {
            let (relay, url) = roomy_relay().await;
            Self::over(who, n, cursor, (relay, url.clone()), vec![url]).await
        }

        /// [`Self::new`] at petra's `relay`, the sender publishing to `relays`.
        async fn over(
            who: &str,
            n: u64,
            cursor: (u64, u64),
            (relay, url): (nostr_relay_builder::LocalRelay, String),
            relays: Vec<String>,
        ) -> TailPair {
            use crate::mls::MlsMember;
            use ed25519_dalek::SigningKey;
            let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
            let mut sender = MlsMember::new(&key(1), who).expect("sender");
            let petra = MlsMember::new(&key(2), "petra").expect("petra");
            sender.create_group().expect("group");
            let welcome = sender.add_members(&[petra.key_package().expect("kp")]).expect("add").expect("welcome");
            let mut petra = petra;
            petra.join_from_welcome(&welcome).expect("petra joins");
            let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);
            let sender_chan = crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), relays, [7u8; 32]);
            let log = crate::MemLog::default();
            for seq in 1..=n {
                log.push(molt_core::EventEnvelope { by: who.to_string(), ..walter_event(seq) });
            }
            let store = crate::MemStateStore::default();
            store
                .update(|st| {
                    st.group = Some(molt_core::GroupCursor { log_seq: cursor.0, offered: cursor.1, ..Default::default() });
                    st.outbound.insert("petra".into(), OutboundCursor { ack_seen: true, ..Default::default() });
                    true
                })
                .await;
            let arrivals = Arrivals::default();
            let (_wp, wake_p) = watch::channel(0u64);
            let (hp, _hp) = watch::channel(GroupHealth::default());
            let petra = spawn_group(
                chan(),
                MlsChannel::new(petra),
                GroupNetConfig::fast("petra".into(), vec![who.into()]),
                crate::MemLog::default(),
                crate::MemStateStore::default(),
                arrivals.clone(),
                wake_p,
                hp,
            );
            // petra subscribes before anything goes out
            tokio::time::sleep(Duration::from_millis(400)).await;
            let (wake, wake_rx) = watch::channel(0u64);
            let (hw, _hw) = watch::channel(GroupHealth::default());
            let sender = spawn_group(
                sender_chan,
                MlsChannel::new(sender),
                GroupNetConfig::fast(who.into(), vec!["petra".into()])
                    .with_resend(Duration::from_millis(50), Duration::from_secs(600)),
                log.clone(),
                store,
                NullSink,
                wake_rx,
                hw,
            );
            TailPair {
                who: who.to_string(),
                sender,
                petra,
                arrivals,
                log,
                next: std::sync::atomic::AtomicU64::new(n + 1),
                wake,
                _relay: relay,
            }
        }

        /// Record one more own envelope and wake the outbox.
        fn record(&self) -> u64 {
            let seq = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.log.push(molt_core::EventEnvelope { by: self.who.clone(), ..walter_event(seq) });
            self.wake.send_modify(|w| *w += 1);
            seq
        }

        async fn shutdown(self) {
            self.sender.shutdown().await;
            self.petra.shutdown().await;
        }
    }

    /// (d) **A fresh frame does not wait for a re-offered tail.** A round
    /// re-offers a 200-envelope tail; an envelope recorded mid-round goes
    /// out before the rest of the tail - within one re-offer - and the tail
    /// still completes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_fresh_frame_goes_out_before_a_long_owed_tail() {
        const N: u64 = 200;
        __set_outbox_delay("frida", 20);
        let pair = TailPair::new("frida", N, (N, N)).await;
        pair.arrivals.until("the round never started", 30, |s| s.len() >= 30).await;
        let fresh = pair.record();
        // the sender's own count: petra's arrivals lag behind it under load
        let before = usize::try_from(__outbox_published("frida")).expect("count");
        pair.arrivals.until("the fresh frame never arrived", 60, |s| s.contains(&fresh)).await;
        let at = pair.arrivals.seqs().iter().position(|s| *s == fresh).expect("arrived");
        __set_outbox_delay("frida", 0);
        pair.arrivals.until("the tail never completed", 60, |s| (1..=N).all(|q| s.contains(&q))).await;
        let waited = at.saturating_sub(before);
        eprintln!("fresh_after_reoffers={waited} tail={N}");
        assert!(waited <= 1, "the fresh frame waited for {waited} re-offers");
        pair.shutdown().await;
    }

    /// (d) **The tail still moves under a steady stream of fresh frames**
    /// recorded faster than the outbox publishes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_tail_moves_under_a_steady_stream_of_fresh_frames() {
        const N: u64 = 20;
        __set_outbox_delay("stella", 2);
        let pair = std::sync::Arc::new(TailPair::new("stella", N, (N, N)).await);
        let stream = {
            let pair = pair.clone();
            tokio::spawn(async move {
                loop {
                    pair.record();
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
        };
        pair.arrivals.until("the tail starved", 120, |s| (1..=N).all(|q| s.contains(&q))).await;
        stream.abort();
        let _ = stream.await;
        assert!(pair.arrivals.seqs().iter().any(|s| *s > N), "no fresh frame went out beside the tail");
        __set_outbox_delay("stella", 0);
        let pair = std::sync::Arc::into_inner(pair).expect("the stream is gone");
        pair.shutdown().await;
    }

    /// A TCP forward to a relay whose answers arrive `delay` late; `cut`
    /// drops every live forward and refuses new ones until `restore`.
    struct Pipe {
        url: String,
        on: std::sync::Arc<std::sync::atomic::AtomicBool>,
        live: std::sync::Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    }

    impl Pipe {
        async fn run(relay_url: &str, delay: Duration) -> Pipe {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let target = relay_url.trim_start_matches("ws://").trim_end_matches('/').to_string();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let url = format!("ws://{}", listener.local_addr().expect("addr"));
            let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let live = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let (on2, live2) = (on.clone(), live.clone());
            tokio::spawn(async move {
                while let Ok((inbound, _)) = listener.accept().await {
                    if !on2.load(std::sync::atomic::Ordering::SeqCst) {
                        continue;
                    }
                    let target = target.clone();
                    let forward = tokio::spawn(async move {
                        let Ok(outbound) = tokio::net::TcpStream::connect(&target).await else { return };
                        let (mut ir, mut iw) = inbound.into_split();
                        let (mut or, mut ow) = outbound.into_split();
                        let (tx, mut rx) = mpsc::unbounded_channel::<(tokio::time::Instant, Vec<u8>)>();
                        let down = async move {
                            let mut b = [0u8; 16384];
                            while let Ok(n @ 1..) = or.read(&mut b).await {
                                if tx.send((tokio::time::Instant::now() + delay, b[..n].to_vec())).is_err() {
                                    break;
                                }
                            }
                        };
                        let late = async move {
                            while let Some((at, bytes)) = rx.recv().await {
                                tokio::time::sleep_until(at).await;
                                if iw.write_all(&bytes).await.is_err() {
                                    break;
                                }
                            }
                        };
                        tokio::select! {
                            _ = tokio::io::copy(&mut ir, &mut ow) => {}
                            () = async { tokio::join!(down, late); } => {}
                        }
                    });
                    live2.lock().expect("live").push(forward);
                }
            });
            Pipe { url, on, live }
        }

        fn cut(&self) {
            self.on.store(false, std::sync::atomic::Ordering::SeqCst);
            for f in self.live.lock().expect("live").drain(..) {
                f.abort();
            }
        }

        fn restore(&self) {
            self.on.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl TailPair {
        async fn answered(&self, n: usize, secs: u64) -> Vec<crate::gap::GapAnswer> {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
            loop {
                let answers = self.arrivals.answers();
                if answers.len() >= n {
                    return answers;
                }
                assert!(tokio::time::Instant::now() < deadline, "{} answers: {answers:?}", answers.len());
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// A turn's 16 re-published frames go out at once: beside a relay that
    /// answers 3 s late, each publish waits out the 2 s grace, and a turn
    /// costs about one grace, not sixteen. The bounds hold: no answer
    /// carries more than a turn, no seq goes twice.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_gap_turn_publishes_its_frames_concurrently_within_the_bounds() {
        __hold_outbox("hanna", true);
        let (_slow_relay, slow_url) = roomy_relay().await;
        let slow = Pipe::run(&slow_url, Duration::from_secs(3)).await;
        let (relay, url) = roomy_relay().await;
        let relays = vec![url.clone(), slow.url.clone()];
        let pair = TailPair::over("hanna", 80, (80, 80), (relay, url), relays).await;
        let asked = tokio::time::Instant::now();
        assert!(pair.sender.answer_gap("petra".into(), (1..=16).collect(), None));
        let answers = pair.answered(1, 60).await;
        let took = asked.elapsed();
        assert_eq!(answers[0].resent, (1..=16).collect::<Vec<u64>>());
        eprintln!("turn_of_16={took:?}");
        assert!(took < Duration::from_secs(10), "a turn of 16 took {took:?}");

        assert!(pair.sender.answer_gap("petra".into(), (17..=80).collect(), None));
        let answers = pair.answered(5, 90).await;
        assert!(answers.iter().all(|a| a.resent.len() <= GAP_TURN_FRAMES), "{answers:?}");
        let resent: Vec<u64> = answers.iter().flat_map(|a| a.resent.clone()).collect();
        let unique: std::collections::BTreeSet<u64> = resent.iter().copied().collect();
        assert_eq!(unique.len(), resent.len(), "a seq went twice: {resent:?}");
        assert_eq!(unique, (1..=80).collect(), "every asked seq once");
        __hold_outbox("hanna", false);
        pair.shutdown().await;
        drop(slow);
    }

    /// A re-publish no relay took is not answered `resent` and stays
    /// askable: the next ask inside the refusal window serves it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failed_gap_publish_is_not_resent_and_stays_askable() {
        __hold_outbox("ines", true);
        let (relay, url) = roomy_relay().await;
        let pipe = Pipe::run(&url, Duration::ZERO).await;
        let pair = TailPair::over("ines", 10, (10, 10), (relay, url), vec![pipe.url.clone()]).await;
        pipe.cut();
        assert!(pair.sender.answer_gap("petra".into(), vec![5], None));
        // the failed dial trips the pool's breaker for 1 s
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(pair.arrivals.answers().is_empty(), "{:?}", pair.arrivals.answers());
        pipe.restore();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(pair.sender.answer_gap("petra".into(), vec![5], None));
        let answers = pair.answered(1, 15).await;
        assert_eq!(answers[0].resent, vec![5], "{answers:?}");
        assert_eq!(pair.arrivals.seqs(), vec![5]);
        __hold_outbox("ines", false);
        pair.shutdown().await;
    }

    /// (d) **A gap want is bounded by what was offered, not by the rewound
    /// cursor**: a seq above the cursor but offered before is resent; one
    /// never offered stays the outbox's.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_gap_want_above_the_rewound_cursor_is_served() {
        __hold_outbox("gustav", true);
        let pair = TailPair::new("gustav", 60, (10, 50)).await;
        assert!(pair.sender.answer_gap("petra".into(), vec![30, 55], None));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while pair.arrivals.answers().is_empty() {
            assert!(tokio::time::Instant::now() < deadline, "no gap answer: {:?}", pair.arrivals.seqs());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let answer = pair.arrivals.answers().remove(0);
        assert_eq!((answer.resent, answer.gone), (vec![30], Vec::<u64>::new()));
        assert_eq!(pair.arrivals.seqs(), vec![30]);
        __hold_outbox("gustav", false);
        pair.shutdown().await;
    }

    /// (d) A first offer that can never go out does not keep a rewound
    /// pass from re-offering the tail; the pass then holds at it, reported.
    #[tokio::test]
    async fn a_fresh_frame_refused_for_good_leaves_the_tail_walk_and_holds_after_it() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let mut walter = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]), "walter").expect("mls");
        walter.create_group().expect("group");
        let log = crate::MemLog::default();
        for seq in 1..=3u64 {
            log.push(walter_event(seq));
        }
        let mut big = walter_event(4);
        big.body = molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(
            molt_core::MessageId([4; 16]),
            "walter",
            "x".repeat(256 * 1024),
            1_751_000_000,
        ));
        log.push(big);
        let store = crate::MemStateStore::default();
        store
            .update(|s| {
                s.group = Some(molt_core::GroupCursor { log_seq: 0, offered: 3, ..Default::default() });
                true
            })
            .await;
        let channel =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![relay.url().await.to_string()], [7u8; 32]);
        let cfg = GroupNetConfig::fast("walter".into(), vec!["petra".into()]);
        let (busy, _busy_rx) = watch::channel(false);
        let (_stop_tx, mut stop) = watch::channel(false);
        let (_wake_tx, mut wake) = watch::channel(0u64);
        let mut held = HeldFrame::new();
        let sink = SignalSink::default();
        let outcome = publish_pass(&channel, &MlsChannel::new(walter), &cfg, &log, &store, &sink, &mut held, &busy, &mut wake, &mut Round::default(), &watch::channel(OutboxReach::default()).1, &mut stop).await;
        assert!(matches!(outcome, PassOutcome::Held), "{outcome:?}");
        assert!(held.permanent, "the refusal is reported as permanent");
        let cur = store.load().await.group.unwrap_or_default();
        assert_eq!((cur.log_seq, cur.offered), (3, 3), "the tail went out, the refused first offer did not");
        assert_eq!(sink.0.lock().expect("sink").iter().filter(|(_, r)| r.is_some()).count(), 1, "reported once");
    }

    /// (d) A pass that queued fresh envelopes on a wakeup and then held at a
    /// re-offer leaves the wakeup marked: the queued ones are not left to
    /// the stall clock.
    #[tokio::test]
    async fn a_held_rewound_pass_keeps_the_wakeup_of_what_it_queued() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let mut walter = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]), "walter").expect("mls");
        walter.create_group().expect("group");
        let log = crate::MemLog::default();
        log.push(walter_event(1));
        let mut big = walter_event(2);
        big.body = molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(
            molt_core::MessageId([2; 16]),
            "walter",
            "x".repeat(256 * 1024),
            1_751_000_000,
        ));
        log.push(big);
        let store = crate::MemStateStore::default();
        store
            .update(|s| {
                s.group = Some(molt_core::GroupCursor { log_seq: 0, offered: 2, ..Default::default() });
                true
            })
            .await;
        let channel =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![relay.url().await.to_string()], [7u8; 32]);
        let cfg = GroupNetConfig::fast("walter".into(), vec!["petra".into()]);
        let (busy, _busy_rx) = watch::channel(false);
        let (_stop_tx, mut stop) = watch::channel(false);
        let (wake_tx, mut wake) = watch::channel(0u64);
        let mls = MlsChannel::new(walter);
        let mut held = HeldFrame::new();
        let last = 2 + 2 * u64::try_from(FRESH_RUN_MAX).expect("small") + 4;
        for seq in 3..=last {
            log.push(walter_event(seq));
        }
        wake_tx.send_modify(|w| *w += 1);
        let outcome = publish_pass(&channel, &mls, &cfg, &log, &store, &NullSink, &mut held, &busy, &mut wake, &mut Round::default(), &watch::channel(OutboxReach::default()).1, &mut stop).await;
        assert!(matches!(outcome, PassOutcome::Held), "{outcome:?}");
        let cur = store.load().await.group.unwrap_or_default();
        assert_eq!(cur.log_seq, 1, "the tail holds at the refused re-offer");
        assert!(cur.offered < last, "some fresh ones are still queued: {cur:?}");
        assert!(wake.has_changed().expect("open"), "the queued fresh envelopes lost their wakeup");
    }

    /// A log whose reads fail: the next one only (`fail_next`), or every
    /// read reaching a damaged tail from `bad` on (0 = none), as a frame
    /// that no longer authenticates fails every read past it.
    #[derive(Clone, Default)]
    struct FlakyLog {
        log: crate::MemLog,
        fail_next: std::sync::Arc<std::sync::atomic::AtomicBool>,
        bad: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    impl FlakyLog {
        fn damaged(log: crate::MemLog, bad: u64) -> FlakyLog {
            FlakyLog { log, bad: std::sync::Arc::new(bad.into()), ..Default::default() }
        }
    }

    impl OutboxLog for FlakyLog {
        async fn read_from(&self, from_seq: u64) -> crate::LogRead {
            self.read_range(from_seq, u64::MAX).await
        }

        async fn read_range(&self, from_seq: u64, to_seq: u64) -> crate::LogRead {
            if self.fail_next.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return Err(crate::LogUnreadable);
            }
            let all = self.log.read_from(0).await?;
            let bad = self.bad.load(std::sync::atomic::Ordering::SeqCst);
            let end = all.last().map_or(0, |e| e.seq);
            if bad != 0 && to_seq >= bad && from_seq <= end {
                return Err(crate::LogUnreadable);
            }
            Ok(all.into_iter().filter(|e| (from_seq..=to_seq).contains(&e.seq)).collect())
        }
    }

    /// One pass of `who` over `log` from the cursor `(log_seq, offered)`,
    /// with `round` as the running round; the cursor after.
    async fn one_pass(
        who: &str,
        log: &impl OutboxLog,
        cursor: (u64, u64),
        round: &mut Round,
    ) -> (PassOutcome, molt_core::GroupCursor) {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let mut m = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]), who).expect("mls");
        m.create_group().expect("group");
        let store = crate::MemStateStore::default();
        store
            .update(|s| {
                s.group = Some(molt_core::GroupCursor { log_seq: cursor.0, offered: cursor.1, ..Default::default() });
                true
            })
            .await;
        let channel =
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![relay.url().await.to_string()], [7u8; 32]);
        let cfg = GroupNetConfig::fast(who.into(), vec!["petra".into()]);
        let (busy, _busy_rx) = watch::channel(false);
        let (_stop_tx, mut stop) = watch::channel(false);
        let (_wake_tx, mut wake) = watch::channel(0u64);
        let mut held = HeldFrame::new();
        let outcome = publish_pass(
            &channel,
            &MlsChannel::new(m),
            &cfg,
            log,
            &store,
            &NullSink,
            &mut held,
            &busy,
            &mut wake,
            round,
            &watch::channel(OutboxReach::default()).1,
            &mut stop,
        )
        .await;
        (outcome, store.load().await.group.unwrap_or_default())
    }

    fn own_log(who: &str, n: u64) -> crate::MemLog {
        let log = crate::MemLog::default();
        for seq in 1..=n {
            log.push(molt_core::EventEnvelope { by: who.into(), ..walter_event(seq) });
        }
        log
    }

    /// (d) A rewound pass whose log read fails walks nothing and moves no
    /// cursor: the round is not counted as walked.
    #[tokio::test]
    async fn a_failed_log_read_does_not_count_a_rewound_round_as_walked() {
        let log = FlakyLog { log: own_log("rolf", 5), ..Default::default() };
        log.fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
        let (outcome, cur) = one_pass("rolf", &log, (0, 5), &mut Round::default()).await;
        assert!(matches!(outcome, PassOutcome::ReadFailed), "{outcome:?}");
        assert_eq!((cur.log_seq, cur.offered), (0, 5), "the cursor jumped over an unwalked tail");
        assert_eq!(__outbox_published("rolf"), 0);
        // the next read works: the whole tail is re-offered
        let (_, cur) = one_pass("rolf", &log, (0, 5), &mut Round::default()).await;
        assert_eq!((cur.log_seq, __outbox_published("rolf")), (5, 5));
    }

    /// (d) What a round first offered is not re-offered in the same round:
    /// a pass after a held one walks only what the round began owing.
    #[tokio::test]
    async fn a_round_does_not_re_offer_what_it_first_offered() {
        let log = own_log("rita", 5);
        let mut round = Round { from: Some(2), ..Round::default() };
        let (outcome, cur) = one_pass("rita", &log, (0, 5), &mut round).await;
        assert!(matches!(outcome, PassOutcome::Done), "{outcome:?}");
        assert_eq!(cur.log_seq, 5);
        assert_eq!(__outbox_published("rita"), 2, "3..=5 went out in this round already");
        assert_eq!(round.from, None, "a walked round ends its mark");
        // a rewound pass opens the mark at the offered it starts from
        let _ = one_pass("rita", &FlakyLog { log: own_log("rita", 5), ..Default::default() }, (3, 5), &mut Round::default()).await;
        assert_eq!(__outbox_published("rita"), 4);
    }

    /// (d) A fresh frame never goes out more than [`FRESH_AHEAD_MAX`]
    /// above the lowest acked floor: petra acks nothing (floor 0), so one
    /// recorded at 1,001 waits for the walk, however far the walk is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_fresh_frame_never_goes_ahead_a_window_above_the_lowest_floor() {
        const N: u64 = 1_000;
        __set_outbox_delay("fenja", 2);
        let pair = TailPair::new("fenja", N, (N, N)).await;
        pair.arrivals.until("the round never started", 30, |s| s.len() >= 10).await;
        let fresh = pair.record();
        assert!(fresh > FRESH_AHEAD_MAX);
        pair.arrivals.until("the fresh frame never arrived", 120, |s| s.contains(&fresh)).await;
        let seqs = pair.arrivals.seqs();
        let at = seqs.iter().position(|s| *s == fresh).expect("arrived");
        __set_outbox_delay("fenja", 0);
        assert!((1..=N).all(|q| seqs[..at].contains(&q)), "{fresh} went out ahead of the walk");
        pair.shutdown().await;
    }

    /// (h) One owed peer and its stall clock over an hour of virtual
    /// seconds at the production ladder and budget: `acks(round, at, first,
    /// from)` answers the floor the peer has acked `at` seconds after the
    /// start of round `round` (1-based) and `first` seconds after the first
    /// round, given the floor `from` at that round. Returns
    /// the second of each granted round, the spent ticks, and the second
    /// the tail was paid off.
    fn ladder_run(tail: u64, acks: impl Fn(u32, u64, u64, u64) -> u64) -> (Vec<u64>, u32, Option<u64>) {
        let base = tokio::time::Instant::now();
        let at = |t: u64| base + Duration::from_secs(t);
        let wall0 = 1_700_000_000;
        let mut clock = StallClock::with(Backoff::new());
        let mut cur = molt_core::GroupCursor::default();
        let (mut rounds, mut spent): (Vec<u64>, u32) = (Vec::new(), 0);
        let mut floor = 0u64;
        let mut round_floor = 0u64;
        clock.observe_floor(Some(0), at(0));
        for t in 0..3_600u64 {
            if let Some(&start) = rounds.last() {
                let acked = acks(u32::try_from(rounds.len()).expect("few"), t - start, t - rounds[0], round_floor).min(tail);
                if acked > floor {
                    floor = acked;
                    clock.observe_floor(Some(floor), at(t));
                }
            }
            if floor >= tail {
                return (rounds, spent, Some(t));
            }
            if at(t) >= clock.deadline(at(t)) {
                if consume_resend_round(&mut cur, wall0 + t) {
                    rounds.push(t);
                    round_floor = floor;
                    clock.walked_to(tail, at(t));
                    let _ = clock.round_granted();
                } else {
                    spent += 1;
                }
                clock.escalate(at(t));
            }
        }
        (rounds, spent, None)
    }

    /// (h) A peer that acks a quarter of what each round brings, 5 s after
    /// it: the floor moves short of the round's end every round. Before,
    /// every move reset the ladder to its first step: a round every
    /// `RESEND_AFTER_SECS`, the hourly budget gone in about two minutes.
    #[test]
    fn a_peer_acking_a_quarter_of_each_round_does_not_spend_the_hour_in_minutes() {
        const TAIL: u64 = 110;
        let (rounds, spent, paid) = ladder_run(TAIL, |_, since, _, from| {
            if since >= 5 { from + (TAIL - from).div_ceil(4) } else { from }
        });
        eprintln!("quarter rounds={} at={rounds:?} spent_ticks={spent} paid={paid:?}", rounds.len());
        assert_eq!(spent, 0, "the budget was spent: rounds at {rounds:?}");
        assert!(rounds.len() < usize::try_from(RESEND_ROUNDS_PER_HOUR).expect("small"));
        // each round still comes, one ladder step after the last move
        assert!(rounds.windows(2).all(|w| w[1] - w[0] <= RESEND_MAX_BACKOFF_SECS + 5), "{rounds:?}");
    }

    /// (h) A peer that acks steadily but slowly (a rate-limited relay): a
    /// quarter of the tail every 15 s, 60 s in all. The deferral is bounded
    /// to one extra step per round, so the walk costs two rounds, not one
    /// per partial ack.
    #[test]
    fn a_slow_steady_acker_costs_one_round_per_walk() {
        const TAIL: u64 = 110;
        let (rounds, spent, paid) = ladder_run(TAIL, |_, _, first, _| (first / 15) * TAIL.div_ceil(4));
        eprintln!("steady rounds={} at={rounds:?} paid={paid:?}", rounds.len());
        assert_eq!((rounds.len(), spent), (2, 0), "{rounds:?}");
        assert!(paid.is_some());
    }

    /// (h) A peer that acks part of a round and then nothing: the next
    /// round comes within one ladder step of the last move, never later.
    #[test]
    fn a_peer_that_acks_part_and_stops_still_gets_the_next_round() {
        const TAIL: u64 = 110;
        let (rounds, _, _) = ladder_run(TAIL, |round, since, _, from| if round == 1 && since >= 5 { from + 30 } else { from });
        eprintln!("stopped rounds at={rounds:?}");
        let [first, second, ..] = rounds[..] else { panic!("no second round: {rounds:?}") };
        // the move came 5 s into round 1; the ladder stood at its second step
        assert!(second <= first + 5 + 2 * RESEND_AFTER_SECS, "{rounds:?}");
    }

    /// (h) A healthy peer acks the whole round at once: the tail is paid
    /// with one round and the ladder starts over at its first step.
    #[test]
    fn a_healthy_peer_pays_the_tail_with_one_round_and_resets_the_ladder() {
        const TAIL: u64 = 110;
        let (rounds, spent, paid) = ladder_run(TAIL, |_, since, _, _| if since >= 2 { TAIL } else { 0 });
        assert_eq!((rounds.len(), spent), (1, 0));
        assert_eq!(paid, Some(rounds[0] + 2));
        let mut clock = StallClock::with(Backoff::new());
        let now = tokio::time::Instant::now();
        clock.observe_floor(Some(0), now);
        let _ = clock.deadline(now);
        clock.walked_to(TAIL, now);
        clock.escalate(now);
        clock.observe_floor(Some(TAIL), now);
        assert_eq!(clock.backoff.secs(), RESEND_AFTER_SECS, "a paid round resets the ladder");
    }

    fn safe(names: &[&str]) -> OutboxReach {
        OutboxReach { fresh_safe: names.iter().map(|n| (*n).to_string()).collect(), ..OutboxReach::default() }
    }

    /// The tail frames that arrived before `fresh` and went out after the
    /// sender had published `sent`: counted on the sender's side, so a
    /// receiver lagging under load inflates nothing. One round walks the
    /// tail in log order: its `k`-th publish is seq `k`.
    fn reoffers_before(arrivals: &[u64], fresh: u64, sent: u64) -> usize {
        let at = arrivals.iter().position(|s| *s == fresh).expect("arrived");
        arrivals[..at].iter().filter(|s| **s > sent && **s < fresh).count()
    }

    /// (d) A seat whose build keeps a hole from reading as accepted
    /// (v0.1.6) does not bound fresh frames, however far behind it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_far_behind_seat_on_a_safe_build_does_not_hold_fresh_frames_back() {
        const N: u64 = 1_000;
        __set_outbox_delay("sina", 5);
        let pair = TailPair::new("sina", N, (N, N)).await;
        assert!(pair.sender.set_reach(safe(&["petra"])));
        pair.arrivals.until("the round never started", 30, |s| s.len() >= 10).await;
        let sent = __outbox_published("sina");
        let fresh = pair.record();
        pair.arrivals.until("the fresh frame never arrived", 60, |s| s.contains(&fresh)).await;
        __set_outbox_delay("sina", 0);
        let waited = reoffers_before(&pair.arrivals.seqs(), fresh, sent);
        assert!(waited <= 3, "the fresh frame waited for {waited} re-offers");
        pair.shutdown().await;
    }

    /// (d) A build learned mid-walk updates the bound at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_build_learned_mid_walk_lets_fresh_frames_go_first() {
        const N: u64 = 1_000;
        __set_outbox_delay("lea", 5);
        let pair = TailPair::new("lea", N, (N, N)).await;
        pair.arrivals.until("the round never started", 30, |s| s.len() >= 10).await;
        let fresh = pair.record();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!pair.arrivals.seqs().contains(&fresh), "an unknown build bounds fresh frames");
        let sent = __outbox_published("lea");
        assert!(pair.sender.set_reach(safe(&["petra"])));
        pair.arrivals.until("the fresh frame never arrived", 60, |s| s.contains(&fresh)).await;
        __set_outbox_delay("lea", 0);
        let waited = reoffers_before(&pair.arrivals.seqs(), fresh, sent);
        assert!(waited <= 3, "the fresh frame waited for {waited} re-offers");
        pair.shutdown().await;
    }

    /// (h) The lowest seat creeps up one frame per 9 s, below every step,
    /// while another seat stands still: rounds keep coming at most one
    /// extra step apart, and the standing seat is marked after
    /// [`PIN_MARK_ROUNDS`] rounds.
    #[test]
    fn a_creeping_floor_never_holds_off_the_rounds_for_a_standing_seat() {
        const END: u64 = 10_000;
        let base = tokio::time::Instant::now();
        let at = |t: u64| base + Duration::from_secs(t);
        let mut clock = StallClock::with(Backoff::new());
        let (mut creeper, stander) = (0u64, 5_000u64);
        let mut rounds: Vec<u64> = Vec::new();
        let mut steps: Vec<u64> = Vec::new();
        clock.observe_floor(Some(0), at(0));
        for t in 0..3_600u64 {
            if !rounds.is_empty() && t % 9 == 0 {
                creeper += 1;
                clock.observe_floor(Some(creeper), at(t));
            }
            if at(t) >= clock.deadline(at(t)) {
                rounds.push(t);
                clock.walked_to(END, at(t));
                clock.escalate(at(t));
                steps.push(clock.backoff.secs());
                clock.observe_stand(
                    vec![("cora".to_string(), creeper), ("stan".to_string(), stander)],
                    &OutboxReach::default(),
                );
            }
        }
        eprintln!("creeping rounds={} at={rounds:?}", rounds.len());
        assert!(rounds.len() >= 6, "the creeping floor held the rounds off: {rounds:?}");
        for (i, w) in rounds.windows(2).enumerate() {
            let step = steps[i];
            let bound = (2 * step).min(RESEND_MAX_BACKOFF_SECS).max(step);
            assert!(w[1] - w[0] <= bound, "round {} came {} s after the last, bound {bound}", i + 1, w[1] - w[0]);
        }
        assert!(clock.stood.get("stan").is_some_and(|(_, n)| *n >= PIN_MARK_ROUNDS), "{:?}", clock.stood);
    }

    /// Item 4: a rewound walk whose log read failed is retried on the
    /// held-frame timer, not at the next stall round, and spends no round.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_read_is_retried_without_a_round() {
        let (_relay, url) = roomy_relay().await;
        let mut m = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]), "rabea").expect("mls");
        m.create_group().expect("group");
        let log = FlakyLog { log: own_log("rabea", 5), ..Default::default() };
        log.fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
        let store = crate::MemStateStore::default();
        store
            .update(|st| {
                st.group = Some(molt_core::GroupCursor { log_seq: 0, offered: 5, ..Default::default() });
                st.outbound.insert("petra".into(), OutboundCursor { ack_seen: true, ..Default::default() });
                true
            })
            .await;
        let (_wake, wake_rx) = watch::channel(0u64);
        let (health, _h) = watch::channel(GroupHealth::default());
        let cfg = GroupNetConfig::fast("rabea".into(), vec!["petra".into()])
            .with_resend(Duration::from_secs(RESEND_MAX_BACKOFF_SECS), Duration::from_secs(RESEND_MAX_BACKOFF_SECS));
        let retry = cfg.retry_cap;
        let handle = spawn_group(
            crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url], [7u8; 32]),
            MlsChannel::new(m),
            cfg,
            log,
            store.clone(),
            NullSink,
            wake_rx,
            health,
        );
        let deadline = tokio::time::Instant::now() + retry * 50;
        while __outbox_published("rabea") < 5 {
            assert!(tokio::time::Instant::now() < deadline, "the walk waited for a stall round");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let cur = store.load().await.group.unwrap_or_default();
        assert_eq!((cur.log_seq, cur.resend_rounds), (5, 0));
        handle.shutdown().await;
    }

    /// (l) A want whose read fails is unknown: neither resent nor `gone`,
    /// also beside a read that worked. A seq that is not an own envelope
    /// is still `gone`.
    #[tokio::test]
    async fn an_unreadable_want_is_never_answered_gone() {
        let me = "walter".to_string();
        let mem = own_log("walter", 6);
        mem.push(molt_core::EventEnvelope { by: "zoe".into(), ..walter_event(7) });
        let seqs = |found: Vec<molt_core::EventEnvelope>| found.iter().map(|e| e.seq).collect::<Vec<_>>();
        let damaged = FlakyLog::damaged(mem.clone(), 4);
        let (found, gone) = turn_lookup(&damaged, &me, &[2, 5], vec![(2, 5)]).await;
        assert!(found.is_empty() && gone.is_empty(), "{:?} {gone:?}", seqs(found));
        let (found, gone) = turn_lookup(&damaged, &me, &[2, 5], vec![(2, 2), (5, 5)]).await;
        assert_eq!((seqs(found), gone), (vec![2], vec![]), "the unreadable read turned gone");
        let readable = FlakyLog { log: mem, ..Default::default() };
        let (found, gone) = turn_lookup(&readable, &me, &[3, 7, 9], vec![(3, 9)]).await;
        assert_eq!((seqs(found), gone), (vec![3], vec![7, 9]));
    }

    /// (l) A range want over an unreadable span gets no listing: "no own
    /// seqs" is final for the asker.
    #[tokio::test]
    async fn an_unreadable_range_is_not_listed() {
        let me = "walter".to_string();
        assert_eq!(gap_listing(&FlakyLog::damaged(own_log("walter", 6), 4), &me, 0, 6).await, None);
        let listing = gap_listing(&FlakyLog { log: own_log("walter", 6), ..Default::default() }, &me, 0, 6).await;
        assert_eq!(listing.map(|l| l.own), Some(vec![1, 2, 3, 4, 5, 6]));
    }

    /// (l) While the own log cannot be read a peer's sheet is not refused
    /// as ahead and moves no floor; once readable, one really ahead is.
    #[tokio::test]
    async fn an_unreadable_log_refuses_no_sheet_as_ahead() {
        let log = FlakyLog::damaged(own_log("walter", 10), 6);
        let store = crate::MemStateStore::default();
        store
            .update(|s| {
                s.outbound.insert(
                    "petra".into(),
                    OutboundCursor { acked_floor: 4, ack_seen: true, ack_high: 4, ack_at: 1, ..Default::default() },
                );
                true
            })
            .await;
        let (me, from) = ("walter".to_string(), "petra".to_string());
        apply_group_ack(&log, &store, &me, &from, &sheet_at(2, 1..=10)).await;
        apply_group_ack(&log, &store, &me, &from, &sheet_at(3, 1..=12)).await;
        apply_group_ack(&log, &store, &me, &from, &sheet_at(4, 1..=2)).await;
        let cur = petra_cursor(&store).await;
        assert_eq!((cur.ack_ahead, cur.acked_floor), (false, 4), "{cur:?}");
        log.bad.store(0, std::sync::atomic::Ordering::SeqCst);
        apply_group_ack(&log, &store, &me, &from, &sheet_at(5, 1..=12)).await;
        let cur = petra_cursor(&store).await;
        assert_eq!((cur.ack_ahead, cur.acked_floor), (true, 0), "{cur:?}");
    }

    /// What the outbox told the engine: `(member, reason)`, `ok` for a
    /// `send_ok`.
    #[derive(Clone, Default)]
    struct Told(std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>);

    impl EngineSink for Told {
        async fn deliver(&self, _f: &MemberId, _e: molt_core::EventEnvelope) -> Result<(), crate::NetError> {
            Ok(())
        }
        async fn peer_seen(&self, _m: &MemberId) {}
        async fn send_failed(&self, m: &MemberId, r: &str) {
            self.0.lock().expect("told").push((m.clone(), r.to_string()));
        }
        async fn send_ok(&self, m: &MemberId) {
            self.0.lock().expect("told").push((m.clone(), "ok".to_string()));
        }
    }

    /// (l) An unreadable own log is loud, not idle: the outbox names it,
    /// keeps its cursor, retries on its own, and clears the report once
    /// the log reads again - from a walked cursor and a rewound one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreadable_own_log_is_loud_and_holds_the_cursor() {
        let (_relay, url) = roomy_relay().await;
        for (who, offered) in [("uwe", 0u64), ("ulla", 5)] {
            let mut m = crate::mls::MlsMember::new(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]), who).expect("mls");
            m.create_group().expect("group");
            let log = FlakyLog::damaged(own_log(who, 5), 1);
            let store = crate::MemStateStore::default();
            store
                .update(|st| {
                    st.group = Some(molt_core::GroupCursor { log_seq: 0, offered, ..Default::default() });
                    st.outbound.insert("petra".into(), OutboundCursor { ack_seen: true, ..Default::default() });
                    true
                })
                .await;
            let (_wake, wake_rx) = watch::channel(0u64);
            let (health, _h) = watch::channel(GroupHealth::default());
            let cfg = GroupNetConfig::fast(who.into(), vec!["petra".into()]);
            let retry = cfg.retry_cap;
            let told = Told::default();
            let handle = spawn_group(
                crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]),
                MlsChannel::new(m),
                cfg,
                log.clone(),
                store.clone(),
                told.clone(),
                wake_rx,
                health,
            );
            let unreadable = (who.to_string(), OWN_LOG_UNREADABLE.to_string());
            let deadline = tokio::time::Instant::now() + retry * 50;
            while !told.0.lock().expect("told").contains(&unreadable) {
                assert!(tokio::time::Instant::now() < deadline, "{who}: silent on an unreadable log");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(__outbox_published(who), 0);
            assert_eq!(store.load().await.group.unwrap_or_default().log_seq, 0, "{who}: the cursor moved");
            log.bad.store(0, std::sync::atomic::Ordering::SeqCst);
            let deadline = tokio::time::Instant::now() + retry * 50;
            while __outbox_published(who) < 5 {
                assert!(tokio::time::Instant::now() < deadline, "{who}: no retry once readable");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let told = told.0.lock().expect("told").clone();
            let at = told.iter().position(|t| *t == unreadable).expect("told");
            assert!(told[at..].contains(&(who.to_string(), "ok".to_string())), "{who}: never cleared: {told:?}");
            handle.shutdown().await;
        }
    }

    /// (e) `who` with `n` own envelopes, all offered once, and `peers`
    /// listening on their own runtimes; `members` is whom the sender owes.
    /// Nobody has acked, so the outbox idles until a sheet arrives.
    struct Lagging {
        who: String,
        n: u64,
        sender: GroupHandle,
        store: crate::MemStateStore,
        peers: Vec<(GroupHandle, Arrivals)>,
        branch: crate::GroupBranch,
        _keep: (nostr_relay_builder::LocalRelay, Vec<watch::Sender<u64>>),
    }

    impl Lagging {
        async fn new(who: &str, n: u64, peers: &[&str], members: &[&str]) -> Lagging {
            use crate::mls::MlsMember;
            use ed25519_dalek::SigningKey;
            let key = |s: u8| SigningKey::from_bytes(&[s; 32]);
            let mut sender = MlsMember::new(&key(1), who).expect("sender");
            sender.create_group().expect("group");
            let mut joined: Vec<MlsMember> = (0u8..)
                .zip(peers)
                .map(|(i, p)| MlsMember::new(&key(2 + i), p).expect("peer"))
                .collect();
            let kps: Vec<_> = joined.iter().map(|m| m.key_package().expect("kp")).collect();
            let welcome = sender.add_members(&kps).expect("add").expect("welcome");
            for m in &mut joined {
                m.join_from_welcome(&welcome).expect("joins");
            }
            let branch = joined[0].branch();
            let (relay, url) = roomy_relay().await;
            let chan = || crate::ritual_net::GroupChannel::new(crate::dial::Dialer::direct(), vec![url.clone()], [7u8; 32]);
            let log = crate::MemLog::default();
            for seq in 1..=n {
                log.push(molt_core::EventEnvelope { by: who.to_string(), ..walter_event(seq) });
            }
            let store = crate::MemStateStore::default();
            store
                .update(|st| {
                    st.group = Some(molt_core::GroupCursor { log_seq: n, offered: n, ..Default::default() });
                    true
                })
                .await;
            let mut wakes = Vec::new();
            let peers = joined
                .into_iter()
                .zip(peers)
                .map(|(m, p)| {
                    let arrivals = Arrivals::default();
                    let (w, wake) = watch::channel(0u64);
                    wakes.push(w);
                    let (h, _h) = watch::channel(GroupHealth::default());
                    let handle = spawn_group(
                        chan(),
                        MlsChannel::new(m),
                        GroupNetConfig::fast((*p).into(), vec![who.into()]),
                        crate::MemLog::default(),
                        crate::MemStateStore::default(),
                        arrivals.clone(),
                        wake,
                        h,
                    );
                    (handle, arrivals)
                })
                .collect();
            tokio::time::sleep(Duration::from_millis(400)).await;
            let (w, wake) = watch::channel(0u64);
            wakes.push(w);
            let (h, _h) = watch::channel(GroupHealth::default());
            let sender = spawn_group(
                chan(),
                MlsChannel::new(sender),
                GroupNetConfig::fast(who.into(), members.iter().map(|m| (*m).to_string()).collect())
                    .with_resend(Duration::from_secs(1), Duration::from_secs(600)),
                log,
                store.clone(),
                NullSink,
                wake,
                h,
            );
            tokio::time::sleep(Duration::from_millis(400)).await;
            Lagging { who: who.to_string(), n, sender, store, peers, branch, _keep: (relay, wakes) }
        }

        /// Peer `i` (`name`) claims every own seq of the sender but `holes`.
        fn claim(&self, i: usize, name: &str, holes: &[u64]) {
            self.claim_at(i, name, holes, None);
        }

        /// As `claim`, stamped `at` (default now); returns the stamp.
        fn claim_at(&self, i: usize, name: &str, holes: &[u64], at: Option<u64>) -> u64 {
            let mut w = molt_core::AcceptedWindow::default();
            for s in (1..=self.n).filter(|s| !holes.contains(s)) {
                w.accept(s);
            }
            let claims = std::collections::BTreeMap::from([(self.who.clone(), w)]);
            let mut ack = crate::group_ack::GroupAck::new(name.into(), claims);
            if let Some(at) = at {
                ack.at = at;
            }
            let stamp = ack.at;
            self.peers[i].0.publish_ack(ack, self.branch);
            stamp
        }

        async fn floor_is(&self, peer: &str, want: u64) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            loop {
                let c = self.store.load().await.outbound.get(peer).copied().unwrap_or_default();
                if c.ack_seen && c.acked_floor == want {
                    return;
                }
                assert!(tokio::time::Instant::now() < deadline, "{peer}'s floor never reached {want}: {c:?}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        async fn shutdown(self) {
            self.sender.shutdown().await;
            for (p, _) in self.peers {
                p.shutdown().await;
            }
        }
    }

    /// (e) **Keystone: a round re-offers only what the peer lacks.** Petra
    /// holds 295 of 300 owed envelopes; the round publishes exactly the 5
    /// scattered holes, and once she holds them the floor reaches the end.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_round_re_offers_only_the_scattered_seqs_a_peer_lacks() {
        let holes = [17, 90, 151, 222, 288];
        let lag = Lagging::new("erik", 300, &["petra"], &["petra"]).await;
        lag.claim(0, "petra", &holes);
        lag.floor_is("petra", 16).await;
        lag.peers[0].1.until("the holes never arrived", 30, |s| holes.iter().all(|h| s.contains(h))).await;
        lag.claim(0, "petra", &[]);
        lag.floor_is("petra", 300).await;
        // every publish arrives (duplicates too), however many rounds ran
        let published = || usize::try_from(__outbox_published("erik")).expect("count");
        lag.peers[0].1.until("a publish never arrived", 30, |s| s.len() >= published()).await;
        let seen = lag.peers[0].1.seqs();
        assert_eq!(seen.len(), published());
        assert!(seen.iter().all(|s| holes.contains(s)), "a held envelope was re-offered: {seen:?}");
        lag.shutdown().await;
    }

    /// (e) **Two lagging peers with different holes get the union**, one
    /// publish each: petra lacks 40, 120, 200; zoe lacks 77, 120, 250.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_lagging_peers_get_the_union_of_what_they_lack() {
        let union = [40, 77, 120, 200, 250];
        let lag = Lagging::new("elsa", 300, &["petra", "zoe"], &["petra", "zoe"]).await;
        lag.claim(0, "petra", &[40, 120, 200]);
        lag.claim(1, "zoe", &[77, 120, 250]);
        lag.floor_is("petra", 39).await;
        lag.floor_is("zoe", 76).await;
        for (i, (_, arrivals)) in lag.peers.iter().enumerate() {
            arrivals.until("the union never arrived", 30, |s| union.iter().all(|u| s.contains(u))).await;
            let seen = arrivals.seqs();
            assert!(seen.iter().all(|s| union.contains(s)), "peer {i} got more than the union: {seen:?}");
        }
        assert_eq!(__outbox_published("elsa"), 5);
        lag.shutdown().await;
    }

    /// (e) **A peer without a sheet gets the whole tail**: zoe never acked
    /// (an older build) and is heard, so petra's sheet narrows nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_peer_without_a_sheet_gets_the_whole_tail() {
        let lag = Lagging::new("emil", 300, &["petra"], &["petra", "zoe"]).await;
        lag.claim(0, "petra", &[17, 90]);
        lag.floor_is("petra", 16).await;
        lag.peers[0].1.until("the whole tail never arrived", 30, |s| (17..=300).all(|q| s.contains(&q))).await;
        let first: std::collections::BTreeSet<u64> = lag.peers[0].1.seqs()[..284].iter().copied().collect();
        assert_eq!(first, (17..=300).collect(), "the first round was not the whole tail");
        lag.shutdown().await;
    }

    /// (e) A sheet silent about the sender (its window was reset) leaves no
    /// usable sheet: the next round re-offers the whole tail again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_peer_whose_window_was_reset_gets_the_whole_tail_again() {
        let lag = Lagging::new("enno", 120, &["petra"], &["petra"]).await;
        lag.claim(0, "petra", &[30, 60]);
        lag.floor_is("petra", 29).await;
        lag.peers[0].1.until("the holes never arrived", 30, |s| s.contains(&30) && s.contains(&60)).await;
        lag.peers[0].0.publish_ack(crate::group_ack::GroupAck::new("petra".into(), std::collections::BTreeMap::new()), lag.branch);
        lag.peers[0].1.until("the whole tail never came back", 30, |s| (30..=120).all(|q| s.contains(&q))).await;
        lag.shutdown().await;
    }

    /// (e) A sheet holds what its floor proves and its window marks; below
    /// the window, above the floor, a seq counts as lacking. The union lacks
    /// what any peer lacks, a peer without a sheet everything.
    #[test]
    fn a_sheet_holds_only_what_it_marks_above_the_floor() {
        let mut w = molt_core::AcceptedWindow::default();
        for seq in (1_990..=2_000).filter(|s| *s != 1_995) {
            w.accept(seq);
        }
        let sheet = PeerSheet { at: 1, window: w.clone(), floor: 900 };
        assert!(sheet.holds(800), "below the floor");
        assert!(!sheet.holds(950), "below the window, above the floor");
        assert!(sheet.holds(1_990) && sheet.holds(2_000));
        assert!(!sheet.holds(1_995) && !sheet.holds(2_001));

        let sheets = Sheets::default();
        let (petra, zoe) = ("petra".to_string(), "zoe".to_string());
        sheets.note(&petra, 1, &w, 900);
        let only_petra = std::collections::BTreeSet::from([petra.clone()]);
        let both = std::collections::BTreeSet::from([petra.clone(), zoe.clone()]);
        assert!(!sheets.lacked(&only_petra, 1_990));
        assert!(sheets.lacked(&both, 1_990), "zoe has no sheet");
        let mut wz = molt_core::AcceptedWindow::default();
        wz.accept(1_990);
        sheets.note(&zoe, 1, &wz, 1_000);
        assert!(!sheets.lacked(&both, 1_990));
        assert!(sheets.lacked(&both, 1_991), "zoe lacks it");
        assert!(sheets.lacked(&both, 1_995), "petra lacks it");
        let round = Round { peers: Some(both), sheets, ..Round::default() };
        assert!(!round.re_offers(1_990) && round.re_offers(1_995));
        assert!(Round::default().re_offers(1_990), "no audience: the whole walk");
    }

    /// (e) An older-or-equal sheet holds only what both sheets hold; a
    /// sheet without a stamp is not kept.
    #[test]
    fn an_older_sheet_narrows_the_held_one_to_what_both_hold() {
        let petra = "petra".to_string();
        let peers = std::collections::BTreeSet::from([petra.clone()]);
        let window = |seqs: &[u64]| {
            let mut w = molt_core::AcceptedWindow::default();
            for s in seqs {
                w.accept(*s);
            }
            w
        };
        let sheets = Sheets::default();
        sheets.note(&petra, 10, &window(&[995, 996, 1_000]), 3);
        sheets.note(&petra, 10, &window(&[995, 997, 1_000]), 2);
        let lacks = |s: u64| sheets.lacked(&peers, s);
        assert!(!lacks(2) && lacks(3), "the lower floor");
        assert!(!lacks(995) && !lacks(1_000));
        assert!(lacks(996) && lacks(997), "held by one sheet only");
        sheets.note(&petra, 9, &window(&[995]), 0);
        assert!(!lacks(995) && lacks(2) && lacks(1_000));
        sheets.note(&petra, 11, &window(&[996, 997]), 0);
        assert!(!lacks(996) && !lacks(997) && lacks(995), "a newer sheet replaces");
        sheets.note(&petra, 0, &window(&[996, 997]), 999);
        assert!(lacks(996) && lacks(1), "an unstamped sheet");
    }

    /// (e) M1: a peer whose clock went back sends sheets stamped before
    /// the held one; one lacking a seq the held one names brings it back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_older_stamped_sheet_lacking_a_seq_brings_it_back() {
        let lag = Lagging::new("ebba", 120, &["petra"], &["petra"]).await;
        let first = lag.claim_at(0, "petra", &[30], None);
        lag.floor_is("petra", 29).await;
        lag.peers[0].1.until("30 never arrived", 30, |s| s.contains(&30)).await;
        lag.claim_at(0, "petra", &[30, 60], Some(first.saturating_sub(60_000)));
        lag.peers[0].1.until("60 never came back", 30, |s| s.contains(&60)).await;
        lag.shutdown().await;
    }

    /// (e) A silent sheet and an `ack_ahead` verdict leave no sheet to keep.
    #[tokio::test]
    async fn a_sheet_is_kept_only_while_it_is_the_newest_usable_one() {
        let petra = "petra".to_string();
        let peers = std::collections::BTreeSet::from([petra.clone()]);
        let sheets = Sheets::default();
        let mut w = molt_core::AcceptedWindow::default();
        w.accept(5);
        sheets.note(&petra, 10, &w, 0);
        sheets.note(&petra, 9, &molt_core::AcceptedWindow::default(), 0);
        assert!(sheets.lacked(&peers, 5), "an older sheet lacking 5 was ignored");
        sheets.note(&petra, 11, &w, 0);
        assert!(!sheets.lacked(&peers, 5));
        sheets.forget(&petra);
        assert!(sheets.lacked(&peers, 5));

        let (log, store) = acked_through_ten().await;
        let (me, from) = ("walter".to_string(), petra.clone());
        assert_eq!(apply_group_ack(&log, &store, &me, &from, &sheet_at(2_000, 1..=10)).await, Some(10));
        let silent = crate::group_ack::GroupAck::new(petra.clone(), std::collections::BTreeMap::new());
        assert_eq!(apply_group_ack(&log, &store, &me, &from, &silent).await, None);
        assert_eq!(apply_group_ack(&log, &store, &me, &from, &sheet_at(3_000, 1..=40)).await, None, "ack_ahead");
    }
}
