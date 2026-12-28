// SPDX-License-Identifier: GPL-3.0-or-later

//! N2 (`docs_archive/transport/nostr_n2_plan.md` §2): the pool runtime over
//! [`RelayWs`] — publish with ≥1-OK semantics today; subscriptions, cursors,
//! dedup, the EOSE gate and connection supervision land with the later plan
//! steps. The relay list ALWAYS arrives from `molt_core::relay::dialable`
//! (ADR-0004) — this module never reads the pool or decides dial policy.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use nostr::filter::MatchEventOptions;
use nostr::{ClientMessage, Event, EventId, Filter, JsonUtil, RelayMessage, SubscriptionId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, Mutex, OwnedSemaphorePermit, Semaphore};

use crate::dial::{Dialer, RelayGate};
use crate::relay_ws::{dial_maybe_tls, RecvFail, RelayWs};
// A (re)connect completes inside `RelayTimeouts::connect`: dial and TLS
// carry their own deadlines, but the WS upgrade itself would otherwise wait
// forever on a relay that accepts bytes and never answers (review finding,
// HIGH). Publishing bounds the dial and the EVENT → OK round-trip
// separately - one shared bound cut a slow onion dial off every time.
use crate::timeouts::RelayTimeouts;
use crate::NetError;

/// A subscription reader's INBOUND idle bound: with a keepalive Ping every
/// [`KEEPALIVE`] a healthy relay ponges, so a relay from which not one frame
/// arrived for this long is dead even if our writes still "succeed" (dropped
/// Tor circuit behind a live SOCKS proxy) — cut and reconnect. Measured on
/// [`RelayWs::idle_for`] (received frames only): armed by anything else the
/// bound can never fire, and an inbound-dead node stays deaf for good.
const SUB_IDLE_TIMEOUT: Duration = Duration::from_secs(150);

/// Idle interval after which the reader pings the relay, so a silently
/// dropped flow surfaces in seconds rather than at the idle bound.
const KEEPALIVE: Duration = Duration::from_secs(45);

/// How long a session must live for the reconnect backoff to reset.
const HEALTHY_SESSION: Duration = Duration::from_secs(30);

/// Dedup ring FLOOR: enough for the WP4a-horizon backlog of a busy
/// republic, bounded so a hostile relay cannot balloon memory. The ring is
/// sized at least to the history bound (+ live headroom): the fan-in
/// channel is sized on the assumption that relay-count copies of a replay
/// collapse to one, which only holds while the ring covers the whole
/// replay — a smaller ring let a second relay's copies pass as fresh and
/// park its reader on a full channel with its EOSE unread (review
/// 2026-08-25).
const DEDUP_CAP: usize = 4096;

/// Re-subscribe overlap: `since = cursor − OVERLAP`, the full NIP-59
/// timestamp-tweak width — without it, offline gift-wraps are permanently
/// skipped (MDK port #2, `mdk_evaluation.md` §2.2).
const CURSOR_OVERLAP: u64 = 172_800;

/// The publish budget applied while no NIP-11 cap is known: the smallest
/// `max_message_length` measured on public relays (nos.lol, N0 2026-07-30).
/// Conservative — refuse rather than let one relay accept what another
/// silently drops (the §7 wire-size cliff).
///
/// **Public because it bounds what may ENTER the chain**, not merely what
/// may leave it: a payload that cannot become a publishable 445 wedges the
/// outbox at the envelope carrying it (the cursor holds, deliberately, so a
/// transient relay failure loses nothing — and a permanent one then never
/// clears). The honest place to refuse it is where the user can still act,
/// which is the propose path in molt-engine, and that needs this number.
pub const DEFAULT_SIZE_BUDGET: u64 = molt_core::relay::SIZE_BUDGET;

/// Ceiling a relay-advertised frame cap may raise the budget to: this
/// client's own hard WebSocket read limit — a budget above it would let
/// the node publish frames it could never read back on subscribe.
#[allow(clippy::as_conversions)] // usize → u64 is lossless
pub const MAX_SANE_RELAY_CAP: u64 = crate::relay_ws::MAX_WS_MESSAGE as u64;

/// Sanity-bound a relay-advertised NIP-11 `max_message_length` BEFORE it
/// may drive any budget (relay_topology_plan §7, carried from N2): a
/// lying relay must never zero or shrink the publish budget. `None` =
/// not usable (below the floor the pool already requires for admission —
/// a probed cap may only ever RAISE the budget); above the ceiling it
/// clamps (a generous relay is not misbehaving). The probe itself stays
/// an honest reporter — sanitize at the consumption site, so refusal
/// messages can still quote the raw number.
pub fn sane_relay_cap(cap: u64) -> Option<u64> {
    if cap < DEFAULT_SIZE_BUDGET {
        return None;
    }
    Some(cap.min(MAX_SANE_RELAY_CAP))
}

/// Bound on a NIP-11 response we are willing to read.
const NIP11_MAX_RESPONSE: usize = 64 * 1024;

/// How one publish went, per relay — ≥1 accepted relay makes the publish a
/// success, but the failures are always REPORTED, never hidden (concept
/// §11 N2: no silent partial).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PublishReport {
    /// Relays that accepted the event (or already had it — see
    /// [`counts_as_published`]).
    pub accepted: Vec<String>,
    /// Relays that did not, with the honest reason.
    pub failed: Vec<(String, String)>,
}

/// NIP-01 outcome → did this event land on this relay? An `OK:false` whose
/// message starts with `duplicate:` means the relay ALREADY HOLDS the event —
/// for the delivery guarantee that IS "published", and treating it as an
/// error would make every rewind-resend look like a failure (MDK port #3,
/// `mdk_evaluation.md` §2.2).
fn counts_as_published(status: bool, message: &str) -> bool {
    status || message.starts_with("duplicate:")
}

/// The relay-pool runtime: everything the engine-facing transport will drive
/// (publish now; subscribe/cursor/health in later N2 steps).
#[derive(Clone)]
pub struct RelayRuntime {
    dialer: Dialer,
    /// Normalized relay URLs, in priority order — the output of
    /// `molt_core::relay::dialable(...)`, never a raw pool.
    urls: Vec<String>,
    /// Per-relay resume cursor: the max CLAMPED `created_at` delivered by
    /// that relay. What a reopen persists and reseeds ([`Self::with_cursors`]).
    cursors: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    /// The pool-wide publish size budget (bytes of the serialized event):
    /// the SMALLEST configured relay's NIP-11 `max_message_length`, or the
    /// conservative floor when unknown. `None` = not probed yet — publishes
    /// then apply [`DEFAULT_SIZE_BUDGET`].
    size_budget: Option<u64>,
    /// Per-relay connection state, written by the subscription supervisors.
    health: Arc<Mutex<std::collections::HashMap<String, RelayHealth>>>,
    /// Why a relay last went `Down` mid-replay, beside `health`.
    down_reasons: Arc<Mutex<std::collections::HashMap<String, RelayDownReason>>>,
    /// Stored-event bound per REQ (see [`MAX_STORED_EVENTS_PER_REQ`]);
    /// `None` = no cut-off (the file plane: its REQ replays every file's
    /// pieces under the day's tag, no per-series number is right).
    history_bound: Option<usize>,
    /// The fan-in channel's capacity; `None` = sized to hold a whole
    /// bounded replay (the 445 legs gate on EOSE before their first recv).
    channel_capacity: Option<usize>,
    /// The fan-in queue's byte budget ([`FAN_IN_BYTES_MAX`]).
    fan_in_bytes: usize,
    /// Reconnect backoff (initial, cap) — overridable for tests.
    backoff: (Duration, Duration),
    /// Subscription (keepalive interval, idle bound) — overridable for
    /// tests; defaults [`KEEPALIVE`] / [`SUB_IDLE_TIMEOUT`].
    sub_timing: (Duration, Duration),
    /// NIP-42 identity for the SUBSCRIBE connections (the per-republic
    /// transport anchor). Publishing never authenticates — an authenticated
    /// publish channel would link every ephemeral-key event to the member
    /// (`mdk_evaluation.md` §5, concept §7.5).
    auth_keys: Option<nostr::Keys>,
    /// Connect and publish deadlines (the config's; tests pin their own).
    timeouts: RelayTimeouts,
    /// Where an unfinished page walk is kept, under this subscription key.
    walks: Option<(WalkBook, String)>,
}

/// Per relay URL, the unfinished stored-replay walk of one subscription
/// identity (`delivery_guarantee.md` §23): shared by every resubscribe of
/// it, seeded from and saved to `TransportState::relay_walks` by the owner.
#[derive(Clone, Debug)]
pub struct WalkBook {
    walks: Arc<std::sync::Mutex<std::collections::BTreeMap<String, molt_core::RelayWalk>>>,
    changed: Arc<tokio::sync::watch::Sender<u64>>,
    // The live subscription spans window rolls. Overlapping readers count together.
    listening: Arc<std::sync::Mutex<(usize, u64)>>,
}

struct Listening(Arc<std::sync::Mutex<(usize, u64)>>);

impl Drop for Listening {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.0 -= 1;
        if state.0 == 0 {
            state.1 += 1;
        }
    }
}

impl Default for WalkBook {
    fn default() -> Self {
        Self::new()
    }
}

impl WalkBook {
    /// An empty book.
    pub fn new() -> Self {
        Self { walks: Arc::default(), changed: Arc::new(tokio::sync::watch::channel(0).0), listening: Arc::default() }
    }

    pub(crate) fn interruptions(&self) -> (bool, u64) {
        let (up, cuts) = *self.listening.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (up != 0, cuts)
    }

    fn connected(&self) -> Listening {
        self.listening.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0 += 1;
        Listening(self.listening.clone())
    }

    /// The walks now - what the owner persists.
    pub fn snapshot(&self) -> std::collections::BTreeMap<String, molt_core::RelayWalk> {
        self.walks.lock().map(|w| w.clone()).unwrap_or_default()
    }

    /// Adopt persisted walks for relays this book holds none for.
    pub fn seed(&self, walks: std::collections::BTreeMap<String, molt_core::RelayWalk>) {
        if let Ok(mut held) = self.walks.lock() {
            for (url, walk) in walks {
                held.entry(url).or_insert(walk);
            }
        }
    }

    /// Ticks whenever a walk is stored or dropped.
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn get(&self, url: &str) -> Option<molt_core::RelayWalk> {
        self.walks.lock().ok().and_then(|w| w.get(url).cloned())
    }

    fn put(&self, url: &str, walk: molt_core::RelayWalk) {
        let fresh = self.walks.lock().is_ok_and(|mut w| w.insert(url.to_string(), walk.clone()) != Some(walk));
        if fresh {
            self.changed.send_modify(|n| *n += 1);
        }
    }

    fn forget(&self, url: &str) {
        if self.walks.lock().is_ok_and(|mut w| w.remove(url).is_some()) {
            self.changed.send_modify(|n| *n += 1);
        }
    }

    /// Drop every walk of a relay outside `urls` (withdrawn from the pool).
    fn retain(&self, urls: &[String]) {
        let dropped = self.walks.lock().is_ok_and(|mut w| {
            let before = w.len();
            w.retain(|u, _| urls.contains(u));
            w.len() != before
        });
        if dropped {
            self.changed.send_modify(|n| *n += 1);
        }
    }
}

// manual: the auth keys hold a SECRET key — never in Debug output
impl std::fmt::Debug for RelayRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayRuntime")
            .field("urls", &self.urls)
            .field("size_budget", &self.size_budget)
            .field("backoff", &self.backoff)
            .field("auth", &self.auth_keys.is_some())
            .finish_non_exhaustive()
    }
}

/// One relay's connection state as the supervisors see it — the seed of the
/// N5 `net_health` relay model ("relays, not members").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayHealth {
    /// Connected, subscription live.
    Up,
    /// Between sessions — a (re)connect attempt is running.
    Connecting,
    /// The last attempt failed; the supervisor is backing off.
    Down,
}

/// Why a relay's supervisor last took it `Down` mid-replay; cleared when a
/// replay completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayDownReason {
    /// A page hit the stored-event bound; the next page follows.
    ReplayBound,
    /// A page did not move back in time; retried after the long backoff.
    ReplayStuck,
}

impl RelayDownReason {
    /// The stable diagnostic token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReplayBound => "replay_bound",
            Self::ReplayStuck => "replay_stuck",
        }
    }
}

/// How many STORED events one relay may replay for a single REQ; past it the
/// replay continues in pages backwards with `until`.
///
/// Counted pre-EOSE only; live traffic is unbounded, which is what buzz's
/// "500 historical events per filter" actually means. Ours is an order of
/// magnitude higher because one of our REQs legitimately spans several past
/// h-windows (`GroupChannel::subscribe_since`) — a bound tight enough to catch
/// a chat flood would silently truncate a real catch-up, and a member quietly
/// missing history it believes it has is worse than a flood that announces
/// itself. An active group's relay does exceed it, hence the paging.
pub const MAX_STORED_EVENTS_PER_REQ: usize = 5_000;

/// The fan-in capacity of a FILE subscription: small on purpose, so a
/// fast relay's replay parks on `send` and never buffers a series in
/// RAM - the fetcher, not the channel, holds the pieces (on disk).
pub const FILE_SUB_CAPACITY: usize = 32;

/// Bytes of undelivered events one subscription queues before its readers
/// wait for the consumer: a full hold of largest honest frames, and far
/// above one event ([`MAX_SANE_RELAY_CAP`]).
const FAN_IN_BYTES_MAX: usize = 64 * 1024 * 1024;

/// What a queued event counts against the byte budget: its strings plus a
/// flat charge per tag and entry, so many tiny tags are not free.
fn queued_cost(event: &Event) -> usize {
    let tags: usize =
        event.tags.iter().map(|t| 64 + t.as_slice().iter().map(|s| s.len() + 32).sum::<usize>()).sum();
    event.content.len() + tags + 512
}

impl RelayRuntime {
    /// A runtime over the CURRENTLY dialable relays. An empty list is legal
    /// (a fresh install) — every operation then fails typed, and connects to
    /// nothing, silently (ADR-0004).
    pub fn new(dialer: Dialer, urls: Vec<String>) -> Self {
        // The dial PLAN, once, before anything is attempted. Without it an
        // operator cannot tell "Tor is broken" from "this node was never
        // going to dial anything" — and an empty pool connects to nothing by
        // design, which looks identical to a failure from the outside.
        if urls.is_empty() {
            tracing::warn!(via = %dialer.route(), "no dialable relay — nothing will be contacted");
        } else {
            tracing::info!(relays = urls.len(), via = %dialer.route(), targets = %urls.join(" "), "relay runtime");
        }
        Self {
            dialer,
            urls,
            cursors: Arc::new(Mutex::new(std::collections::HashMap::new())),
            size_budget: None,
            health: Arc::new(Mutex::new(std::collections::HashMap::new())),
            down_reasons: Arc::new(Mutex::new(std::collections::HashMap::new())),
            backoff: (Duration::from_secs(1), Duration::from_secs(60)),
            auth_keys: None,
            history_bound: Some(MAX_STORED_EVENTS_PER_REQ),
            channel_capacity: None,
            fan_in_bytes: FAN_IN_BYTES_MAX,
            sub_timing: (KEEPALIVE, SUB_IDLE_TIMEOUT),
            timeouts: RelayTimeouts::configured(),
            walks: None,
        }
    }

    /// Keep this subscription's unfinished page walks in `book` under
    /// `key`, so a resubscribe with the same key resumes them. A caller
    /// may share a key only between filters whose every event the tail
    /// after the walk re-reads (`delivery_guarantee.md` §23).
    #[must_use]
    pub fn with_walks(self, book: WalkBook, key: impl Into<String>) -> Self {
        Self { walks: Some((book, key.into())), ..self }
    }

    /// Override the connect and publish deadlines (tests use milliseconds).
    #[must_use]
    pub fn with_timeouts(self, timeouts: RelayTimeouts) -> Self {
        Self { timeouts, ..self }
    }

    /// Provide the NIP-42 identity for subscribe connections (the transport
    /// anchor). Without it, an auth-required relay simply never syncs —
    /// honestly visible via [`Subscription::synced`] and `health()`.
    #[must_use]
    pub fn with_auth_keys(self, keys: Option<nostr::Keys>) -> Self {
        Self { auth_keys: keys, ..self }
    }

    /// Override the reconnect backoff (tests use milliseconds).
    #[must_use]
    pub fn with_backoff(self, initial: Duration, cap: Duration) -> Self {
        Self { backoff: (initial, cap), ..self }
    }

    /// Override the subscription keepalive interval and idle bound
    /// ([`KEEPALIVE`], [`SUB_IDLE_TIMEOUT`] — tests use milliseconds).
    #[must_use]
    pub fn with_sub_timing(self, keepalive: Duration, idle: Duration) -> Self {
        Self { sub_timing: (keepalive, idle), ..self }
    }

    /// Override [`MAX_STORED_EVENTS_PER_REQ`] (tests use a small number — a
    /// test that had to publish five thousand events to reach the real bound
    /// would be measuring the relay, not the bound).
    #[must_use]
    pub fn with_history_bound(self, bound: usize) -> Self {
        Self { history_bound: Some(bound), ..self }
    }

    /// No stored-event cut-off at all - for a REQ whose replay legitimately
    /// spans thousands of events (the file plane). Pair it with a small
    /// [`Self::with_channel_capacity`]: without the bound the channel is
    /// the only thing that keeps a replay out of RAM.
    #[must_use]
    pub fn without_history_bound(self) -> Self {
        Self { history_bound: None, ..self }
    }

    /// The fan-in channel's capacity (default: a whole bounded replay).
    #[must_use]
    pub fn with_channel_capacity(self, capacity: usize) -> Self {
        Self { channel_capacity: Some(capacity), ..self }
    }

    /// Override the fan-in queue's byte budget (tests use kilobytes).
    #[must_use]
    pub fn with_fan_in_bytes(self, bytes: usize) -> Self {
        Self { fan_in_bytes: bytes, ..self }
    }

    /// What [`Self::subscribe`] sizes its fan-in channel to.
    pub fn channel_capacity(&self) -> usize {
        self.channel_capacity
            .unwrap_or_else(|| self.history_bound.map_or(DEDUP_CAP, |b| b.saturating_add(64)))
    }

    /// The supervisors' per-relay connection state — the honest input for
    /// "relay status" surfaces (N5). Empty until a subscription runs.
    pub async fn health(&self) -> std::collections::HashMap<String, RelayHealth> {
        self.health.lock().await.clone()
    }

    /// Why each relay last went `Down` mid-replay (see [`RelayDownReason`]).
    pub async fn down_reasons(&self) -> std::collections::HashMap<String, RelayDownReason> {
        self.down_reasons.lock().await.clone()
    }

    /// Override the publish size budget (tests, or the engine after probing
    /// every relay's NIP-11 via [`probe_nip11_max_message`] and taking the
    /// minimum). `None` keeps the conservative [`DEFAULT_SIZE_BUDGET`].
    #[must_use]
    pub fn with_size_budget(self, budget: Option<u64>) -> Self {
        Self { size_budget: budget, ..self }
    }

    /// Reseed the per-relay cursors (the reopen path — cursors come from the
    /// persisted transport state).
    #[must_use]
    pub fn with_cursors(self, cursors: std::collections::HashMap<String, u64>) -> Self {
        Self { cursors: Arc::new(Mutex::new(cursors)), ..self }
    }

    /// The current per-relay cursors — what a close persists.
    pub async fn cursors(&self) -> std::collections::HashMap<String, u64> {
        self.cursors.lock().await.clone()
    }

    /// Publish one signed event to EVERY relay concurrently. Success iff at
    /// least one relay accepted (or already held) it; the per-relay outcomes
    /// ride in the report, except a relay still busy [`PUBLISH_GRACE`] after
    /// the first accept - its attempt runs on and logs its own failure.
    pub async fn publish(&self, event: &Event) -> Result<PublishReport, NetError> {
        publish_gate(self.urls.is_empty(), self.size_budget, event)?;
        let timeouts = self.timeouts;
        let attempts = self
            .urls
            .iter()
            .map(|url| {
                let dialer = self.dialer.clone();
                let event = event.clone();
                let target = url.clone();
                let task = tokio::spawn(async move {
                    publish_one(&dialer, &target, &event, timeouts).await
                });
                (url.clone(), task)
            })
            .collect();
        // the shared ≥1-OK reduction (the persistent pool uses it too)
        gather_publish(attempts).await
    }
}

/// The bounded first-seen event-id ring behind the subscription fan-in:
/// relay-count copies collapse to ONE delivery.
struct DedupRing {
    seen: HashSet<EventId>,
    order: VecDeque<EventId>,
    cap: usize,
}

impl DedupRing {
    fn with_capacity(cap: usize) -> Self {
        Self { seen: HashSet::new(), order: VecDeque::new(), cap }
    }

    /// `true` iff this id was not seen before (and is now recorded).
    fn fresh(&mut self, id: EventId) -> bool {
        if !self.seen.insert(id) {
            return false;
        }
        self.order.push_back(id);
        if self.order.len() > self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
            }
        }
        true
    }
}

/// A pooled subscription: one filter, every relay, ONE deduplicated stream
/// out.
///
/// **Dedup horizon.** The ring holds the last [`DEDUP_CAP`] event ids, so
/// relay-count copies collapse within that window; a republic with more
/// events than that inside the 48 h resubscribe overlap can see an evicted
/// id re-delivered after a reconnect. That is within the at-least-once
/// contract (`docs_archive/transport/delivery_guarantee.md`) — but the envelope
/// layer above MUST stay idempotent and must not read this stream as
/// exactly-once.
///
/// **Teardown.** Dropping aborts the per-relay supervisors. The only
/// outbound frames they own are subscription-scoped (the REQ and a NIP-42
/// AUTH), so losing them on teardown is lossless by construction — the
/// drain rule that governs the delivery path does not apply here.
pub struct Subscription {
    rx: mpsc::Receiver<Fan>,
    /// Where a walk lands once the consumer took the page before it.
    walks: Option<WalkBook>,
    readers: Vec<tokio::task::JoinHandle<()>>,
    /// How many relays actually accepted the REQ — the EOSE gate's
    /// denominator (a dead relay never joined, so it cannot wedge the gate).
    connected: usize,
    /// How many of them finished their stored-events replay.
    eose: tokio::sync::watch::Receiver<usize>,
    /// How many of them answered the REQ at all, and how many relays that
    /// came up after the subscribe did.
    answered: tokio::sync::watch::Receiver<(usize, usize)>,
    /// Which relays are mid stored-replay, and how far the consumer read.
    replay: Arc<ReplayGauge>,
    received: u64,
    /// Shared health map + this subscription's relays, so teardown can clear
    /// the entries instead of leaving a stale `Up` behind (review finding).
    health: Arc<Mutex<std::collections::HashMap<String, RelayHealth>>>,
    down_reasons: Arc<Mutex<std::collections::HashMap<String, RelayDownReason>>>,
    urls: Vec<String>,
    /// Relays down only between two replay pages.
    paging: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl Subscription {
    /// Whether at least one relay finished its stored-events replay, now.
    pub fn replayed(&self) -> bool {
        *self.eose.borrow() > 0
    }

    /// Whether every relay is connected, has ended its stored replay, and the
    /// consumer has read all of it: nothing older is still to come.
    pub fn read_whole(&self) -> bool {
        let every = self.replay.ended.lock().is_ok_and(|e| self.urls.iter().all(|u| e.contains(u)));
        every && !self.replaying()
    }

    /// The next deduplicated event, or `None` if nothing arrived within
    /// `timeout` (also `None` once every reader has ended and the buffer is
    /// drained).
    pub async fn recv(&mut self, timeout: Duration) -> Option<Event> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, self.rx.recv()).await.ok().flatten()? {
                Fan::Event(event, _room) => {
                    self.received += 1;
                    return Some(event);
                }
                Fan::Walk(url, walk) => {
                    if let Some(book) = &self.walks {
                        match walk {
                            Some(walk) => book.put(&url, walk),
                            None => book.forget(&url),
                        }
                    }
                }
            }
        }
    }

    /// Whether a stored replay is still coming in: a relay has not ended
    /// its replay (EOSE, or given up as stuck), or the consumer has not yet
    /// read what was queued up to such an end. Re-arms with every
    /// reconnect's replay.
    pub fn replaying(&self) -> bool {
        self.replay.open() || self.received < self.replay.drained_at()
    }

    /// Wait until EVERY connected relay sent EOSE (MDK port #6) — only then
    /// is the stored backlog complete. `false` on timeout.
    pub async fn synced(&mut self, timeout: Duration) -> bool {
        self.sync_state(timeout).await.full()
    }

    /// `Some(reason)` while NO relay connection is up — the subscription is
    /// deaf right now (the supervisors keep reconnecting, so this is
    /// advisory, never terminal). `None` while at least one relay is `Up`.
    /// The channel itself never closes (reconnect supervisors hold the
    /// senders), so this health read is the only honest deafness signal.
    pub async fn deaf(&self) -> Option<String> {
        let paging = self.paging.lock().map(|p| p.clone()).unwrap_or_default();
        let health = self.health.lock().await;
        let up = self
            .urls
            .iter()
            .filter(|u| matches!(health.get(*u), Some(RelayHealth::Up)) || paging.contains(*u))
            .count();
        (up == 0).then(|| {
            format!("no live relay connection (0 of {} up, reconnecting)", self.urls.len())
        })
    }

    /// How many relays actually replayed, out of how many accepted the REQ.
    ///
    /// `synced()` collapses "none replayed" and "some replayed" into one
    /// `false`, which is the difference between a provisioning FAILURE and a
    /// warning: a single lagging relay in a healthy pool must not kill a
    /// founding, but a pool where NOTHING is readable must not be proceeded
    /// through blind.
    ///
    /// The end of a replay longer than one page arrives only behind a
    /// consumer (the pages after the first wait on the channel): a caller
    /// that must not read first gates on [`Self::read_state`] instead.
    pub async fn sync_state(&mut self, timeout: Duration) -> SyncState {
        let synced = wait_count(&mut self.eose, self.connected, timeout).await;
        SyncState { synced, connected: self.connected }
    }

    /// Wait until every connected relay ANSWERED the REQ (a stored event or
    /// its EOSE) - readable, whether or not anything was consumed yet.
    pub async fn read_state(&mut self, timeout: Duration) -> ReadState {
        let need = self.connected;
        let (answered, late) = wait_until(&mut self.answered, |(a, _)| *a >= need, timeout).await;
        ReadState { answered, late, connected: self.connected }
    }

    /// [`Self::read_state`], returning at the first relay's answer - a
    /// relay that came up after the subscribe counts here.
    pub async fn first_read(&mut self, timeout: Duration) -> ReadState {
        let (answered, late) = wait_until(&mut self.answered, |(a, l)| a + l >= 1, timeout).await;
        ReadState { answered, late, connected: self.connected }
    }
}

/// Wait until the counter reaches `need`; its value at return.
async fn wait_count(rx: &mut tokio::sync::watch::Receiver<usize>, need: usize, timeout: Duration) -> usize {
    wait_until(rx, |n| *n >= need, timeout).await
}

/// Wait until `done` holds for the watched value; the value at return.
async fn wait_until<T: Copy>(
    rx: &mut tokio::sync::watch::Receiver<T>,
    done: impl Fn(&T) -> bool,
    timeout: Duration,
) -> T {
    let deadline = tokio::time::Instant::now() + timeout;
    while !done(&rx.borrow()) {
        // timeout, or every sender gone without reaching the count
        if !matches!(tokio::time::timeout_at(deadline, rx.changed()).await, Ok(Ok(()))) {
            break;
        }
    }
    let n = *rx.borrow();
    n
}

/// How many relays proved readable ([`Subscription::read_state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadState {
    /// Relays that answered the REQ: a stored event or EOSE.
    pub answered: usize,
    /// Relays down at the subscribe that answered after coming up: outside
    /// the denominator, so they never make [`Self::full`] true.
    pub late: usize,
    /// Relays that accepted the REQ at all.
    pub connected: usize,
}

impl ReadState {
    /// At least one relay is readable.
    pub fn any(&self) -> bool {
        self.answered + self.late > 0
    }

    /// Every relay that accepted the REQ answered.
    pub fn full(&self) -> bool {
        self.answered >= self.connected
    }
}

/// How much of a subscription is proven readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncState {
    /// Relays that replayed their stored events (sent EOSE).
    pub synced: usize,
    /// Relays that accepted the REQ at all.
    pub connected: usize,
}

impl SyncState {
    /// At least one relay is proven readable — the ≥1 rule, mirroring the
    /// pool's ≥1-OK publish semantics. Below this, nothing may proceed.
    pub fn any(&self) -> bool {
        self.synced > 0
    }

    /// Every relay that accepted the REQ replayed.
    pub fn full(&self) -> bool {
        self.synced >= self.connected
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        for reader in &self.readers {
            reader.abort();
        }
        // …and drop the health entries with them: a torn-down subscription
        // has no connections, so reporting `Up` would be a stale lie to the
        // N5 relay-status surface. `try_lock` keeps Drop non-blocking; the
        // supervisors are already aborted either way.
        if let Ok(mut health) = self.health.try_lock() {
            for url in &self.urls {
                health.remove(url);
            }
        }
        if let Ok(mut reasons) = self.down_reasons.try_lock() {
            for url in &self.urls {
                reasons.remove(url);
            }
        }
    }
}

/// Everything a per-relay supervisor needs — shared across relays and
/// reconnect sessions.
struct SubShared {
    dialer: Dialer,
    filter: Filter,
    tx: mpsc::Sender<Fan>,
    /// Free bytes of the fan-in queue, and how many there are in all.
    room: (Arc<Semaphore>, usize),
    dedup: Arc<Mutex<DedupRing>>,
    cursors: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    eose_tx: Arc<tokio::sync::watch::Sender<usize>>,
    /// Gated relays that answered the REQ at all (a stored event or EOSE).
    answered_tx: Arc<tokio::sync::watch::Sender<(usize, usize)>>,
    replay: Arc<ReplayGauge>,
    health: Arc<Mutex<std::collections::HashMap<String, RelayHealth>>>,
    down_reasons: Arc<Mutex<std::collections::HashMap<String, RelayDownReason>>>,
    backoff: (Duration, Duration),
    auth_keys: Option<nostr::Keys>,
    history_bound: Option<usize>,
    /// (keepalive interval, idle bound) — see [`KEEPALIVE`] / [`SUB_IDLE_TIMEOUT`].
    sub_timing: (Duration, Duration),
    /// The (re)connect deadline.
    connect_timeout: Duration,
    walks: Option<(WalkBook, String)>,
    paging: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl RelayRuntime {
    /// Subscribe the SAME filter on every relay and fan the deliveries into
    /// one deduplicated stream. Each relay gets a SUPERVISOR: on session
    /// loss it goes `Down` in `health()`, reconnects with backoff, and
    /// RE-SUBSCRIBES from the current cursor (minus the overlap) — the
    /// dedup ring absorbs the overlap redeliveries. Succeeds if at least
    /// one relay accepted the initial REQ; a relay that only comes alive
    /// later is picked up by its supervisor but stays outside the EOSE
    /// sync-gate denominator.
    pub async fn subscribe(&self, filter: Filter) -> Result<Subscription, NetError> {
        if self.urls.is_empty() {
            return Err(NetError::Unreachable(
                "no dialable relay - the pool is empty or gated".into(),
            ));
        }
        // The channel must hold the WHOLE bounded stored replay without a
        // consumer: the ritual legs gate on `sync_state` BEFORE their first
        // recv, and a replay larger than the channel would park the reader
        // on a full `send` with the EOSE still unread behind it — the gate
        // then times out against a healthy relay, and forever, because the
        // backlog only grows (found 2026-08-17, recovery rerun). The bound
        // makes it one page (+ some live headroom); a replay of several
        // pages needs a consumer to reach its EOSE, which is why the ritual
        // gates wait on `read_state`, never on the EOSE (findings R11).
        let (tx, rx) = mpsc::channel(self.channel_capacity().max(1));
        let (eose_tx, eose_rx) = tokio::sync::watch::channel(0usize);
        let (answered_tx, answered_rx) = tokio::sync::watch::channel((0usize, 0usize));
        let replay = Arc::new(ReplayGauge::default());
        let shared = Arc::new(SubShared {
            dialer: self.dialer.clone(),
            filter,
            tx,
            room: (Arc::new(Semaphore::new(self.fan_in_bytes)), self.fan_in_bytes),
            dedup: Arc::new(Mutex::new(DedupRing::with_capacity(
                self.history_bound
                    .map_or(DEDUP_CAP, |b| b.saturating_add(64).max(DEDUP_CAP)),
            ))),
            cursors: self.cursors.clone(),
            eose_tx: Arc::new(eose_tx),
            answered_tx: Arc::new(answered_tx),
            replay: replay.clone(),
            health: self.health.clone(),
            down_reasons: self.down_reasons.clone(),
            backoff: self.backoff,
            auth_keys: self.auth_keys.clone(),
            history_bound: self.history_bound,
            sub_timing: self.sub_timing,
            connect_timeout: self.timeouts.connect,
            walks: self.walks.clone(),
            paging: Arc::default(),
        });
        if let Some((book, _)) = &self.walks {
            book.retain(&self.urls);
        }
        let mut walks = Vec::with_capacity(self.urls.len());
        for url in &self.urls {
            walks.push(resume_walk(&shared, url).await);
        }
        // the FIRST connects run CONCURRENTLY and bounded: sequentially, one
        // relay that accepts TCP but never answers the WS upgrade would wedge
        // subscribe() — and with it the engine task driving it (review
        // finding, HIGH)
        let firsts = futures_util::future::join_all(self.urls.iter().zip(&walks).map(|(url, walk)| {
            let shared = shared.clone();
            let via = crate::relay_ws::dialer_for(&self.dialer, url).route();
            async move {
                let began = tokio::time::Instant::now();
                // every outcome is reported: a node that reached no relay must
                // say why, in the log and in the error
                match tokio::time::timeout(shared.connect_timeout, connect_and_req(&shared, url, walk)).await {
                    Ok(Ok(ws)) => {
                        tracing::info!(
                            relay = %url, via = %via,
                            ms = began.elapsed().as_millis(),
                            "relay connected"
                        );
                        Ok(ws)
                    }
                    Ok(Err(NetError::Withdrawn)) => Err(format!("{url}: relay withdrawn")),
                    Ok(Err(e)) => {
                        tracing::warn!(relay = %url, via = %via, error = %e, "relay connect failed");
                        Err(format!("{url} via {via}: {}", relay_reason(&e.to_string())))
                    }
                    Err(_) => {
                        tracing::warn!(
                            relay = %url, via = %via,
                            after_s = shared.connect_timeout.as_secs(),
                            "relay connect timed out"
                        );
                        Err(format!("{url} via {via}: timed out"))
                    }
                }
            }
        }))
        .await;

        let mut supervisors = Vec::new();
        // the EOSE gate's denominator is exactly the set of relays whose
        // FIRST connect succeeded — and only those relays may count toward
        // it, or a late-arriving relay's EOSE would satisfy a gate it was
        // never part of and synced() would lie (review finding, HIGH)
        let mut gated: Vec<String> = Vec::new();
        let mut failures: Vec<String> = Vec::new();
        for ((url, first), walk) in self.urls.iter().zip(firsts).zip(walks) {
            let first = first.map_err(|why| failures.push(why)).ok();
            let up = first.is_some();
            if up {
                gated.push(url.clone());
            }
            shared
                .health
                .lock()
                .await
                .insert(url.clone(), if up { RelayHealth::Up } else { RelayHealth::Down });
            let shared = shared.clone();
            let url = url.clone();
            let counts = up;
            let listening = shared.walks.as_ref().filter(|_| up).map(|(book, _)| book.connected());
            supervisors.push(tokio::spawn(supervise(shared, url, first, counts, walk, listening)));
        }
        if gated.is_empty() {
            // abort before returning: a dropped JoinHandle DETACHES, and a
            // detached supervisor would redial a dead relay forever and keep
            // writing health for a subscription that does not exist (review
            // finding, HIGH)
            for s in supervisors {
                s.abort();
            }
            if self.urls.iter().all(|u| self.dialer.check_gate(u).is_err()) {
                return Err(NetError::Withdrawn);
            }
            // the per-relay reasons are already on WARN above; this line ties
            // them together so the operator sees the verdict, not just N
            // individual complaints
            tracing::warn!(
                tried = self.urls.len(),
                via = %self.dialer.route(),
                "no relay accepted the subscription"
            );
            // ", " not "; ": the net-health reason splits its parts on "; "
            return Err(NetError::Unreachable(format!(
                "no relay accepted the subscription: {}",
                failures.join(", ")
            )));
        }
        Ok(Subscription {
            rx,
            walks: self.walks.as_ref().map(|(book, _)| book.clone()),
            readers: supervisors,
            connected: gated.len(),
            eose: eose_rx,
            answered: answered_rx,
            replay,
            received: 0,
            health: self.health.clone(),
            down_reasons: self.down_reasons.clone(),
            urls: self.urls.clone(),
            paging: shared.paging.clone(),
        })
    }
}

/// Connect one relay and place the REQ, resuming from the CURRENT cursor
/// widened by the overlap — the write-side clamp keeps that honest against
/// future-dated events (concept §4.3).
async fn connect_and_req(shared: &SubShared, url: &str, replay: &Replay) -> Result<RelayWs, NetError> {
    let mut ws = RelayWs::connect(&shared.dialer, url).await?;
    // ONE subscription id per session: the post-AUTH re-placement reuses it
    // (NIP-01 overwrites a REQ by id), so the pre-auth subscription is not
    // left open delivering every event a second time (review finding)
    let sub_id = SubscriptionId::generate();
    place_req(shared, url, &mut ws, &sub_id, replay).await?;
    ws.set_subscription(sub_id);
    Ok(ws)
}

/// A relay whose replay makes no progress this many rounds in a row is not
/// read again by this subscription.
const MAX_STUCK_ROUNDS: u32 = 3;

/// A stored answer smaller than this is the whole replay: no relay in use
/// answers a REQ without `limit` with fewer (eventstore's SQL backends 100,
/// strfry 500), so a small replay costs no second REQ.
const TRUSTED_EOSE_BELOW: usize = 50;

/// Seconds a page's `until` reaches past the oldest event read, so a relay
/// treating `until` as exclusive still repeats that second (dedup absorbs it).
const PAGE_OVERLAP: u64 = 1;

/// One relay's stored replay, carried across sessions until its end: the
/// cursor stays put meanwhile, since relays replay newest first and a cut
/// replay would otherwise resume past what it never read (C7).
#[derive(Debug, Default)]
struct Replay {
    /// The current page's upper bound; `None` on the first page.
    until: Option<u64>,
    /// Newest clamped `created_at` read in this replay.
    newest: Option<u64>,
    /// After a paged replay: the live tail, from the cursor less the
    /// overlap, not bounded.
    tail: bool,
}

/// Where a replay goes on after a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextPage {
    /// Moved back in time: on with this `until`.
    Below(u64),
    /// A page inside one second: on with this `until`, below that second.
    Skip(u64),
    /// Nothing verified, or nothing left below.
    Nothing,
    /// The page came back newer than its `until`: the relay ignores it.
    Ignored,
}

/// The one paging rule; every step is strictly downwards.
fn next_page(oldest: Option<u64>, until: Option<u64>) -> NextPage {
    let Some(oldest) = oldest else { return NextPage::Nothing };
    let next = oldest.saturating_add(PAGE_OVERLAP);
    match until {
        Some(prev) if oldest > prev => NextPage::Ignored,
        Some(0) => NextPage::Nothing,
        Some(prev) if next >= prev => NextPage::Skip(prev - 1),
        _ => NextPage::Below(next),
    }
}

/// The page a session is reading.
struct Page {
    /// Its subscription; an EOSE of another one says nothing about it.
    id: SubscriptionId,
    /// The open-ended subscription of this session, if one is placed: it
    /// carries what is published while the pages below it are read.
    live: Option<SubscriptionId>,
    /// Stored events so far, and the oldest verified one.
    stored: usize,
    oldest: Option<u64>,
    /// The second a page did not get below.
    dense: Option<u64>,
    /// Part of the tail after a walk: not bounded, or it would page forever.
    tail: bool,
    /// Events since this page's REQ under any other id: a page already
    /// left, or one the relay made up.
    strays: usize,
    /// The REQ, or the page's last event, plus the wait for the consumer.
    at: tokio::time::Instant,
}

impl Page {
    fn new(id: SubscriptionId, replay: &Replay) -> Self {
        let live = replay.until.is_none().then(|| id.clone());
        Self { id, live, stored: 0, oldest: None, dense: None, tail: replay.tail, strays: 0, at: tokio::time::Instant::now() }
    }

    /// Whether it is read beside the live subscription.
    fn beside(&self) -> bool {
        self.live.as_ref().is_some_and(|l| *l != self.id)
    }

    /// Ask for `replay`'s next page on the same connection, under a new id.
    async fn turn(&mut self, shared: &SubShared, url: &str, ws: &mut RelayWs, replay: &Replay) -> Result<(), NetError> {
        self.leave(ws).await?;
        self.id = SubscriptionId::generate();
        self.restart();
        place_req(shared, url, ws, &self.id, replay).await
    }

    /// Close the page's subscription unless it is the live one.
    async fn leave(&mut self, ws: &mut RelayWs) -> Result<(), NetError> {
        if self.live.as_ref() != Some(&self.id) {
            ws.send(ClientMessage::close(self.id.clone())).await?;
        }
        Ok(())
    }

    fn restart(&mut self) {
        self.stored = 0;
        self.strays = 0;
        self.oldest = None;
        self.at = tokio::time::Instant::now();
    }
}

/// The `since` of a REQ to `url`. The resume cursor applies to an
/// OPEN-ENDED subscription only: a caller that fixed its own time window (a
/// multi-window catch-up) must not have it narrowed on a reconnect (review T5).
async fn since_of(shared: &SubShared, url: &str) -> Option<nostr::Timestamp> {
    if shared.filter.since.is_some() {
        return shared.filter.since;
    }
    let cursor = shared.cursors.lock().await.get(url).copied()?;
    Some(nostr::Timestamp::from_secs(cursor.saturating_sub(CURSOR_OVERLAP)))
}

/// Place (or re-place, after a NIP-42 handshake) the subscription REQ.
async fn place_req(
    shared: &SubShared,
    url: &str,
    ws: &mut RelayWs,
    sub_id: &SubscriptionId,
    replay: &Replay,
) -> Result<(), NetError> {
    let mut relay_filter = shared.filter.clone();
    if let Some(since) = since_of(shared, url).await {
        relay_filter = relay_filter.since(since);
    }
    if let Some(until) = replay.until {
        let until = relay_filter.until.map_or(until, |u| u.as_secs().min(until));
        relay_filter = relay_filter.until(nostr::Timestamp::from_secs(until));
    }
    tracing::debug!(relay = %url, filter = %nostr::JsonUtil::as_json(&relay_filter), "placing REQ");
    ws.send(ClientMessage::req(sub_id.clone(), vec![relay_filter]))
        .await
}

/// The walk to resume on `url`: the stored one if it still fits, else page
/// 1 (a misfit is dropped - re-reading is safe, skipping is not).
async fn resume_walk(shared: &SubShared, url: &str) -> Replay {
    let Some((book, key)) = &shared.walks else { return Replay::default() };
    let Some(walk) = book.get(url) else { return Replay::default() };
    let cursor = shared.cursors.lock().await.get(url).copied();
    if walk_fits(&walk, key, cursor) {
        tracing::info!(relay = %url, until = walk.until, "relay_walk=resumed");
        if let Ok(mut n) = WALKS_RESUMED.lock() {
            *n.entry(url.to_string()).or_default() += 1;
        }
        return Replay { until: Some(walk.until), newest: walk.newest, tail: false };
    }
    tracing::info!(relay = %url, until = walk.until, "relay_walk=discarded");
    book.forget(url);
    Replay::default()
}

static WALKS_RESUMED: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Test seam: how often a stored walk was resumed on `url` in this process.
#[doc(hidden)]
pub fn __walks_resumed(url: &str) -> u64 {
    WALKS_RESUMED.lock().map_or(0, |n| n.get(url).copied().unwrap_or(0))
}

/// A stored walk resumes only under its own key and cursor, and only if
/// its `until` lies within what it read.
fn walk_fits(walk: &molt_core::RelayWalk, key: &str, cursor: Option<u64>) -> bool {
    walk.key == key
        && walk.since == cursor
        && walk.newest.is_some_and(|n| walk.until <= n.saturating_add(PAGE_OVERLAP))
}

/// What the fan-in channel carries: an event, or a walk change that lands
/// in the book only once the consumer took everything queued before it.
#[derive(Debug)]
enum Fan {
    /// The permit frees the event's share of the byte budget.
    Event(Event, OwnedSemaphorePermit),
    Walk(String, Option<molt_core::RelayWalk>),
}

/// Queue `url`'s walk after a page, or its drop once the replay ended;
/// `false` once the consumer is gone.
async fn record_walk(shared: &SubShared, url: &str, replay: &Replay) -> bool {
    let Some((_, key)) = &shared.walks else { return true };
    let walk = match replay.until {
        Some(until) if !replay.tail => {
            let since = shared.cursors.lock().await.get(url).copied();
            Some(molt_core::RelayWalk { key: key.clone(), since, until, newest: replay.newest })
        }
        _ => None,
    };
    shared.tx.send(Fan::Walk(url.to_string(), walk)).await.is_ok()
}

/// Mark `url` as down only until its next page's connect resolves.
fn set_paging(shared: &SubShared, url: &str, on: bool) {
    if let Ok(mut p) = shared.paging.lock() {
        if on {
            p.insert(url.to_string());
        } else {
            p.remove(url);
        }
    }
}

/// Move a relay's resume cursor forward to `stamp` (already clamped to now).
async fn advance_cursor(shared: &SubShared, url: &str, stamp: u64) {
    let mut c = shared.cursors.lock().await;
    let entry = c.entry(url.to_string()).or_insert(0);
    *entry = (*entry).max(stamp);
}

/// One relay's supervisor: read the live session until it dies, then
/// backoff-reconnect-resubscribe forever (the Subscription's drop aborts
/// us — pure inbound, the sanctioned abort). The EOSE gate is counted at
/// most ONCE per relay across all sessions, so a reconnect cannot inflate
/// the denominator's numerator.
async fn supervise(
    shared: Arc<SubShared>,
    url: String,
    first: Option<RelayWs>,
    counts_toward_eose: bool,
    mut replay: Replay,
    mut listening: Option<Listening>,
) {
    let (initial, cap) = shared.backoff;
    let mut backoff = initial;
    let mut session = first;
    // relays that were down at subscribe time are NOT in the gate's
    // denominator, so they must never increment its numerator either
    let mut eose_counted = !counts_toward_eose;
    // a late relay answers into its own count: `first_read` sees it,
    // `full()` does not
    let mut answer = Answer { counted: false, late: !counts_toward_eose };
    let mut stuck_rounds: u32 = 0;
    // the route this relay actually takes (a Local relay is dialed direct
    // even under Tor, §10.14) — the single most useful field when an
    // operator says "Tor runs but the client will not connect"
    let via = crate::relay_ws::dialer_for(&shared.dialer, &url).route();
    // attempts since the last connect; a failure is loud at 1, 2, 4, 8 ...
    // and for a reason this streak has not warned yet
    let mut attempt: u32 = 0;
    let mut warned: std::collections::HashSet<String> = std::collections::HashSet::new();
    loop {
        let ws = match session.take() {
            Some(ws) => ws,
            None => {
                attempt += 1;
                shared.health.lock().await.insert(url.clone(), RelayHealth::Connecting);
                let began = tokio::time::Instant::now();
                let outcome =
                    tokio::time::timeout(shared.connect_timeout, connect_and_req(&shared, &url, &replay)).await;
                if !matches!(outcome, Ok(Ok(_))) {
                    listening.take();
                }
                set_paging(&shared, &url, false);
                // NEVER discard the reason. This arm used to be a bare `_`,
                // so every connect failure — proxy refused, TLS rejected, WS
                // upgrade 4xx, auth required — vanished and the loop retried
                // forever in silence. That silence IS the bug an operator
                // reports as "it just says it cannot connect".
                match outcome {
                    Ok(Ok(ws)) => {
                        tracing::info!(
                            relay = %url, via = %via, attempt,
                            ms = began.elapsed().as_millis(),
                            "relay connected"
                        );
                        attempt = 0;
                        warned.clear();
                        ws
                    }
                    // parked until consent returns: no timer, no dial
                    Ok(Err(NetError::Withdrawn)) => {
                        shared.health.lock().await.insert(url.clone(), RelayHealth::Down);
                        tracing::info!(relay = %url, "relay withdrawn - parked");
                        replay = Replay::default();
                        if !record_walk(&shared, &url, &replay).await {
                            return;
                        }
                        if !shared.dialer.until_any_allowed(std::slice::from_ref(&url)).await {
                            return;
                        }
                        backoff = initial;
                        attempt = 0;
                        warned.clear();
                        continue;
                    }
                    Ok(Err(e)) => {
                        shared.health.lock().await.insert(url.clone(), RelayHealth::Down);
                        let reason = e.to_string();
                        if !loud_attempt(attempt, &reason, &mut warned) {
                            tracing::debug!(
                                relay = %url, via = %via, attempt,
                                retry_in_ms = backoff.as_millis(), error = %reason,
                                "relay connect failed again"
                            );
                        } else {
                            tracing::warn!(
                                relay = %url, via = %via, attempt,
                                retry_in_ms = backoff.as_millis(), error = %reason,
                                "relay connect failed"
                            );
                        }
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(cap);
                        continue;
                    }
                    Err(_) => {
                        shared.health.lock().await.insert(url.clone(), RelayHealth::Down);
                        // the error arm's thinning: a blackholed relay is the
                        // most common PERMANENT failure and lands here
                        if !loud_attempt(attempt, "timed out", &mut warned) {
                            tracing::debug!(
                                relay = %url, via = %via, attempt,
                                after_s = shared.connect_timeout.as_secs(),
                                retry_in_ms = backoff.as_millis(),
                                "relay connect timed out again"
                            );
                        } else {
                            tracing::warn!(
                                relay = %url, via = %via, attempt,
                                after_s = shared.connect_timeout.as_secs(),
                                retry_in_ms = backoff.as_millis(),
                                "relay connect timed out"
                            );
                        }
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(cap);
                        continue;
                    }
                }
            }
        };
        if let Some((book, _)) = &shared.walks {
            listening.get_or_insert_with(|| book.connected());
        }
        shared.health.lock().await.insert(url.clone(), RelayHealth::Up);
        let started = tokio::time::Instant::now();
        let end = read_session(&shared, &url, ws, (&mut eose_counted, &mut answer), &mut replay).await;
        // A planned page turn still counts as up until the next dial fails.
        if !matches!(end, SessionEnd::Paged) {
            listening.take();
        }
        match end {
            SessionEnd::ConsumerGone => return, // nothing left to supervise
            // a dead relay replays again on its reconnect; meanwhile it
            // holds nothing up
            SessionEnd::Died => {
                shared.replay.lost(&url);
                shared.replay.end(&url);
            }
            SessionEnd::Paged => {
                if !record_walk(&shared, &url, &replay).await {
                    return;
                }
                // the next page follows promptly; the backoff is for failures
                set_paging(&shared, &url, true);
                shared.health.lock().await.insert(url.clone(), RelayHealth::Down);
                shared.down_reasons.lock().await.insert(url.clone(), RelayDownReason::ReplayBound);
                tokio::time::sleep(initial).await;
                continue;
            }
            SessionEnd::Stuck => {
                if !record_walk(&shared, &url, &replay).await {
                    return;
                }
                shared.health.lock().await.insert(url.clone(), RelayHealth::Down);
                shared.down_reasons.lock().await.insert(url.clone(), RelayDownReason::ReplayStuck);
                stuck_rounds += 1;
                if stuck_rounds >= MAX_STUCK_ROUNDS {
                    tracing::warn!(relay = %url, rounds = stuck_rounds, "relay replay stuck - not read again");
                    shared.replay.end(&url);
                    return;
                }
                tokio::time::sleep(cap).await;
                continue;
            }
        }
        // reset the backoff only after a session that LIVED: a relay that
        // accepts and drops immediately (dead backend, ban) would otherwise
        // pin us at the initial delay forever, hammering it (review finding)
        if started.elapsed() >= HEALTHY_SESSION {
            backoff = initial;
        }
        shared.health.lock().await.insert(url.clone(), RelayHealth::Down);
        // a session that dies instantly, over and over, is the signature of a
        // relay that accepts then bans; say so instead of only going Down. A
        // session that lived and dropped (a Tor circuit reset) is routine.
        if started.elapsed() >= HEALTHY_SESSION {
            tracing::info!(
                relay = %url, via = %via,
                lived_s = started.elapsed().as_secs(),
                retry_in_s = backoff.as_secs(),
                "relay session ended"
            );
        } else {
            tracing::warn!(
                relay = %url, via = %via,
                lived_s = started.elapsed().as_secs(),
                retry_in_s = backoff.as_secs(),
                "relay session ended"
            );
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(cap);
    }
}

/// Whether a failed redial warns: at a doubling attempt, or for a reason
/// not warned yet in this streak (two alternating texts warn once each).
fn loud_attempt(attempt: u32, reason: &str, warned: &mut std::collections::HashSet<String>) -> bool {
    let fresh = !warned.contains(reason);
    let loud = attempt.is_power_of_two() || fresh;
    if loud && fresh {
        warned.insert(reason.to_string());
    }
    loud
}

/// Whether a relay's first answer was counted, and into which count.
struct Answer {
    counted: bool,
    late: bool,
}

/// Count this relay's first answer toward [`Subscription::read_state`].
fn count_answer(shared: &SubShared, answer: &mut Answer) {
    if !answer.counted {
        answer.counted = true;
        let late = answer.late;
        shared.answered_tx.send_modify(|(gated, after)| if late { *after += 1 } else { *gated += 1 });
    }
}

/// Per subscription: the relays mid stored-replay, the events queued so
/// far, and the queue position the last ended replay reached.
#[derive(Debug, Default)]
struct ReplayGauge {
    open: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The relays connected now that ended their replay themselves.
    ended: std::sync::Mutex<std::collections::HashSet<String>>,
    sent: std::sync::atomic::AtomicU64,
    drained: std::sync::atomic::AtomicU64,
}

impl ReplayGauge {
    fn open(&self) -> bool {
        self.open.lock().is_ok_and(|o| !o.is_empty())
    }

    fn drained_at(&self) -> u64 {
        self.drained.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn begin(&self, url: &str) {
        self.lost(url);
        if let Ok(mut o) = self.open.lock() {
            o.insert(url.to_string());
        }
    }

    /// `url` sent its end of stored events; after [`Self::end`], so whoever
    /// sees it sees the queue position too.
    fn ended(&self, url: &str) {
        if let Ok(mut e) = self.ended.lock() {
            e.insert(url.to_string());
        }
    }

    fn lost(&self, url: &str) {
        if let Ok(mut e) = self.ended.lock() {
            e.remove(url);
        }
    }

    /// `url`'s replay ended (or is given up): everything queued so far
    /// belongs to the replay the consumer must read first.
    fn end(&self, url: &str) {
        if let Ok(mut o) = self.open.lock() {
            o.remove(url);
        }
        let sent = self.sent.load(std::sync::atomic::Ordering::SeqCst);
        self.drained.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
    }
}

/// How one session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionEnd {
    /// The consumer dropped the stream: stop supervising.
    ConsumerGone,
    /// The connection died: reconnect with backoff.
    Died,
    /// A page hit the stored-event bound: place the next one.
    Paged,
    /// A page did not move back in time: retry after the cap.
    Stuck,
}

/// The stored replay is read: the cursor moves, the walk is dropped. `true`
/// with the live subscription open; otherwise the tail is placed first.
async fn end_replay(
    shared: &SubShared,
    url: &str,
    ws: &mut RelayWs,
    eose_counted: &mut bool,
    replay: &mut Replay,
    page: &mut Page,
) -> Result<bool, SessionEnd> {
    if let Some(newest) = replay.newest {
        advance_cursor(shared, url, newest).await;
    }
    *replay = Replay::default();
    if !record_walk(shared, url, replay).await {
        return Err(SessionEnd::ConsumerGone);
    }
    shared.down_reasons.lock().await.remove(url);
    if !*eose_counted {
        *eose_counted = true;
        shared.eose_tx.send_modify(|n| *n += 1);
    }
    page.dense = None;
    if let Some(live) = page.live.clone() {
        page.leave(ws).await.map_err(|_| SessionEnd::Died)?;
        page.id = live;
        page.tail = false;
        shared.replay.end(url);
        shared.replay.ended(url);
        return Ok(true);
    }
    // the pages carried an `until`, so no live event can arrive: place the
    // REQ from the cursor on
    replay.tail = true;
    page.tail = true;
    page.turn(shared, url, ws, replay).await.map_err(|_| SessionEnd::Died)?;
    page.live = Some(page.id.clone());
    ws.set_subscription(page.id.clone());
    Ok(false)
}

/// Drain one session; `replay` carries the stored replay across sessions.
async fn read_session(
    shared: &SubShared,
    url: &str,
    mut ws: RelayWs,
    (eose_counted, answer_counted): (&mut bool, &mut Answer),
    replay: &mut Replay,
) -> SessionEnd {
    let (keepalive, idle_bound) = shared.sub_timing;
    let mut last_ping = tokio::time::Instant::now();
    let mut pending_auth: Option<nostr::EventId> = None;
    // the stored replay runs until its last page's EOSE; after it the stream
    // is live group traffic, bounded by the group itself, and never counted
    let mut replaying = true;
    shared.replay.begin(url);
    let mut page = Page::new(ws.subscription().cloned().unwrap_or_else(SubscriptionId::generate), replay);
    loop {
        // no answer to a page, though the relay answers our pings
        if replaying && (page.beside() || page.live.is_none()) && page.at.elapsed() >= idle_bound {
            tracing::warn!(relay = %url, until = ?replay.until, "relay left a replay page unanswered");
            if !page.tail {
                return SessionEnd::Died;
            }
            match end_replay(shared, url, &mut ws, eose_counted, replay, &mut page).await {
                Ok(over) => replaying = !over,
                Err(end) => return end,
            }
        }
        // keepalive: a flow silently dropped by a NAT/middlebox otherwise
        // reads as a healthy-but-quiet connection until the idle bound
        if last_ping.elapsed() >= keepalive {
            if ws.ping().await.is_err() {
                return SessionEnd::Died;
            }
            last_ping = tokio::time::Instant::now();
        }
        match ws.recv(keepalive.min(idle_bound)).await {
            Ok(RelayMessage::Event { event, subscription_id }) => {
                let of_page = *subscription_id == page.id;
                // one REQ may replay at most the bound (buzz B3): past it the
                // session ends and the next page continues below the oldest
                // event read, so a full relay is read whole (C6) and a relay
                // replaying one page forever is caught by its progress
                if replaying && !of_page && page.live.as_ref() != Some(&*subscription_id) {
                    page.strays += 1;
                    if shared.history_bound.is_some_and(|bound| page.strays > bound) {
                        tracing::warn!(relay = %url, got = page.strays, "relay sends under foreign subscription ids");
                        return SessionEnd::Died;
                    }
                }
                if replaying && of_page {
                    page.stored += 1;
                    page.at = tokio::time::Instant::now();
                    if !page.tail && shared.history_bound.is_some_and(|bound| page.stored > bound) {
                        let next = match next_page(page.oldest, replay.until) {
                            NextPage::Below(next) => next,
                            NextPage::Skip(next) => {
                                // more than a page in one second: skip the
                                // rest of that second rather than stall on it
                                tracing::warn!(relay = %url, second = next + 1, "relay replay skipped one second");
                                replay.until = Some(next);
                                return SessionEnd::Paged;
                            }
                            NextPage::Nothing | NextPage::Ignored => {
                                tracing::warn!(
                                    relay = %url, reason = RelayDownReason::ReplayStuck.as_str(),
                                    got = page.stored, until = ?replay.until, "relay replay stuck"
                                );
                                *replay = Replay::default();
                                return SessionEnd::Stuck;
                            }
                        };
                        tracing::info!(
                            relay = %url, reason = RelayDownReason::ReplayBound.as_str(),
                            got = page.stored, until = next, "relay replay paged"
                        );
                        replay.until = Some(next);
                        return SessionEnd::Paged;
                    }
                }
                // a relay may send anything: only what was asked for is
                // looked at, let alone queued
                if !shared.filter.match_event(&event, MatchEventOptions::new()) {
                    tracing::debug!(relay = %url, kind = event.kind.as_u16(), "relay_event=unasked");
                    continue;
                }
                // VERIFY BEFORE TRUSTING (review 2026-07-31, HIGH): the id
                // and signature arrive verbatim from an untrusted relay
                // (`RelayMessage::from_json` verifies NOTHING). Without this
                // check a single pool relay could SUPPRESS any event it can
                // name: send garbage carrying that event's id, the dedup ring
                // records the id, and the honest relay's real copy is then
                // dropped as a duplicate — multi-relay redundancy defeated.
                if event.verify().is_err() {
                    continue;
                }
                // before the send below, which parks on a full channel
                count_answer(shared, answer_counted);
                // this relay DELIVERED the event, so its cursor advances
                // (duplicates included) — but never past LOCAL NOW: the skew
                // margin bounds what we ACCEPT, never the resume point, or a
                // +1h event would eat an hour of the NIP-59 overlap. A stored
                // replay moves it only at its EOSE (C7).
                let now = nostr::Timestamp::now().as_secs();
                let created = event.created_at.as_secs();
                let stamp = created.min(now);
                if replaying {
                    replay.newest = Some(replay.newest.map_or(stamp, |n| n.max(stamp)));
                    if of_page {
                        page.oldest = Some(page.oldest.map_or(created, |o| o.min(created)));
                    }
                } else {
                    advance_cursor(shared, url, stamp).await;
                }
                let fresh = shared.dedup.lock().await.fresh(event.id);
                let parked = tokio::time::Instant::now();
                if fresh {
                    // waits for the consumer like a full channel does
                    let (free, all) = &shared.room;
                    let cost = u32::try_from(queued_cost(&event).min(*all)).unwrap_or(u32::MAX);
                    let Ok(room) = free.clone().acquire_many_owned(cost).await else {
                        return SessionEnd::ConsumerGone;
                    };
                    if shared.tx.send(Fan::Event(event.into_owned(), room)).await.is_err() {
                        return SessionEnd::ConsumerGone;
                    }
                    shared.replay.sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                // the wait for the consumer is not the relay's silence
                page.at += parked.elapsed();
            }
            Ok(RelayMessage::EndOfStoredEvents(id)) => {
                tracing::debug!(relay = %url, counted = !*eose_counted, got = page.stored, until = ?replay.until, "relay sent EOSE");
                count_answer(shared, answer_counted);
                if !replaying || *id != page.id {
                    continue;
                }
                if let Some(second) = page.dense.filter(|d| page.oldest.is_some_and(|o| o < *d)) {
                    tracing::warn!(relay = %url, second, "relay replay skipped one second");
                    page.dense = None;
                }
                // a relay caps a REQ at its own page size and says EOSE all
                // the same: only a page that brings nothing older is the end
                let next = if page.stored < TRUSTED_EOSE_BELOW {
                    None
                } else {
                    match next_page(page.oldest, replay.until) {
                        NextPage::Below(next) => Some(next),
                        NextPage::Skip(next) => {
                            // asked for that second itself and not below it
                            page.dense = page.oldest.filter(|o| replay.until == Some(*o));
                            Some(next)
                        }
                        NextPage::Nothing => None,
                        NextPage::Ignored => {
                            tracing::warn!(relay = %url, until = ?replay.until, "relay ignores until - replay ends here");
                            None
                        }
                    }
                };
                let since = since_of(shared, url).await.map_or(0, |s| s.as_secs());
                if let Some(next) = next.filter(|n| *n >= since) {
                    replay.until = Some(next);
                    replay.tail = false;
                    if !record_walk(shared, url, replay).await {
                        return SessionEnd::ConsumerGone;
                    }
                    if page.turn(shared, url, &mut ws, replay).await.is_err() {
                        return SessionEnd::Died;
                    }
                    continue;
                }
                match end_replay(shared, url, &mut ws, eose_counted, replay, &mut page).await {
                    Ok(over) => replaying = !over,
                    Err(end) => return end,
                }
            }
            Ok(RelayMessage::Auth { challenge }) => {
                // NIP-42 on the subscribe connection: answer with the
                // transport anchor and RE-PLACE the REQ under the SAME
                // subscription id (the relay refused the pre-auth one).
                // Without keys we stay connected and honestly unsynced —
                // the caller sees it via synced().
                let Some(keys) = &shared.auth_keys else { continue };
                let auth_event = nostr::RelayUrl::parse(url).ok().and_then(|relay_url| {
                    nostr::EventBuilder::auth(challenge.as_ref(), relay_url)
                        .sign_with_keys(keys)
                        .ok()
                });
                let Some(auth_event) = auth_event else { continue };
                let auth_id = auth_event.id;
                if ws.send(ClientMessage::auth(auth_event)).await.is_err() {
                    return SessionEnd::Died;
                }
                pending_auth = Some(auth_id);
                if page.beside() {
                    if page.leave(&mut ws).await.is_err() {
                        return SessionEnd::Died;
                    }
                    page.id = page.live.clone().unwrap_or(page.id);
                    replay.until = None;
                    page.dense = None;
                }
                if place_req(shared, url, &mut ws, &page.id, replay).await.is_err() {
                    return SessionEnd::Died;
                }
                // the re-placed REQ replays from scratch: so does the count
                replaying = true;
                shared.replay.begin(url);
                page.restart();
            }
            // the relay's verdict on OUR auth event: a rejection would
            // otherwise leave a connected-but-never-syncing session with no
            // reason anywhere (review finding)
            Ok(RelayMessage::Ok { event_id, status, message })
                if pending_auth == Some(event_id) =>
            {
                pending_auth = None;
                if !status {
                    tracing::warn!(relay = %url, reason = %relay_reason(&message), "NIP-42 auth rejected");
                    return SessionEnd::Died;
                }
            }
            // the relay ENDED our subscription. `auth-required:` is the
            // NIP-42 handshake asking us to authenticate — the AUTH
            // challenge follows on the same connection and the REQ is
            // re-placed there, so the session lives. Any OTHER reason
            // (rate limit, bad filter, subscription quota) leaves a live
            // but useless connection: treat it as session death so the
            // supervisor backs off and retries instead of parking until
            // the idle bound (review finding).
            Ok(RelayMessage::Closed { message, subscription_id }) => {
                if *subscription_id != page.id && page.live.as_ref() != Some(&*subscription_id) {
                    continue; // a page already left
                }
                if !message.starts_with("auth-required:") {
                    let refusal = crate::relay_refusal::classify(&message);
                    // an empty reason is a served ids-filter ending, no refusal
                    if !message.is_empty() && crate::relay_refusal::record(url, refusal) {
                        tracing::warn!(relay = %url, shape = refusal.shape, reason = %relay_reason(&message), "relay closed the subscription");
                    } else {
                        tracing::debug!(relay = %url, shape = refusal.shape, reason = %relay_reason(&message), "relay closed the subscription");
                    }
                    // a relay taking one subscription would refuse the tail's
                    // page after every reconnect
                    if replaying && page.beside() && page.tail && *subscription_id == page.id {
                        match end_replay(shared, url, &mut ws, eose_counted, replay, &mut page).await {
                            Ok(over) => replaying = !over,
                            Err(end) => return end,
                        }
                        continue;
                    }
                    return SessionEnd::Died;
                }
            }
            // OK for other events / NOTICE etc. — not subscription traffic
            Ok(other) => {
                tracing::debug!(relay = %url, msg = ?other, "relay frame (non-subscription)");
            }
            // a frame that is not NIP-01 says nothing about the connection —
            // skip it, and do NOT re-arm the keepalive clock with it (a relay
            // dribbling junk would otherwise hold the idle bound open forever)
            Err(RecvFail::Framing(e)) => {
                tracing::debug!(relay = %url, error = %e, "relay frame skipped");
            }
            // the connection is GONE: reading it again can only fail again,
            // and a ping on a dead stream still returns Ok (the bytes go into
            // the OS buffer), so pinging here is a hot loop that never
            // reconnects. End the session and let the supervisor redial.
            Err(RecvFail::Dead(e)) => {
                // the supervisor's "relay session ended" is the one verdict line
                tracing::debug!(relay = %url, error = %e, "relay connection died");
                return SessionEnd::Died;
            }
            // a timeout is just the keepalive window elapsing — ping and
            // keep reading, unless the RELAY has been silent past the idle
            // bound. The verdict must come from `idle_for` (time since the
            // last RECEIVED frame): a ping SEND "succeeds" into the OS
            // buffer even on a half-dead flow (dropped Tor circuit behind a
            // live SOCKS proxy), so a clock re-armed by our own pings never
            // expires and the node stays inbound-deaf for good (live
            // incident 2026-08-09 §2, field rerun 2026-08-17).
            Err(RecvFail::TimedOut) => {
                if ws.idle_for() >= idle_bound {
                    tracing::warn!(
                        relay = %url,
                        idle_s = ws.idle_for().as_secs(),
                        "relay sent nothing past the idle bound — reconnecting"
                    );
                    return SessionEnd::Died;
                }
                if ws.ping().await.is_err() {
                    return SessionEnd::Died;
                }
                last_ping = tokio::time::Instant::now();
            }
        }
    }
}

/// The retention phase's bound — a probe that hangs is worse than one that
/// fails (B4). The connect and publish phases use the configured
/// [`RelayTimeouts`]: a slow onion dial is not an unreachable relay.
const PROBE_PHASE_TIMEOUT: Duration = Duration::from_secs(10);

/// The NIP-11 phase's own, SHORTER bound: it is best-effort metadata (an
/// unanswered GET keeps the conservative default budget), and a relay that
/// speaks only WS never answers the HTTP probe at all — every second here
/// is paid on every single confirm.
const PROBE_NIP11_TIMEOUT: Duration = Duration::from_secs(3);

/// The relay probe's outcome (B4). `Unreachable` and `Unusable` are
/// DIFFERENT verdicts on purpose: a relay that answered and is wrong (no
/// kind 445, no retention, tiny frame cap) can never serve the group and is
/// refused for good; one we cannot reach right now (down, or onion while
/// Tor is off) simply cannot be JUDGED — the caller decides what an
/// unverified relay may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeVerdict {
    /// Answered every question correctly.
    Usable,
    /// Could not be reached at all — no judgement, with the dial reason.
    Unreachable(String),
    /// Answered, and disqualified itself — with the ONE reason.
    Unusable(String),
}

/// B4 — the relay probe (`docs_archive/reviews/buzz_followups.md`): the four
/// questions a relay must answer before it may be trusted, ONE verdict,
/// one reason. Every phase is bounded.
///
/// 0. **Reachability**: one bare WS connect. Failure ends the probe as
///    [`ProbeVerdict::Unreachable`] — everything after this point is a
///    judgement about a relay that provably answered.
/// 1. **Frame cap** (best-effort NIP-11): a cap below
///    [`DEFAULT_SIZE_BUDGET`] would truncate a checkpoint serve mid-ritual —
///    refused by name. A relay without a NIP-11 answer keeps the
///    conservative default, exactly like the production publish path.
/// 2. **Accepts kind 445** — the group's entire traffic — probed with one
///    tiny throwaway under an ephemeral key. The same key answers a NIP-42
///    READ challenge on the fetch-back; publishing stays unauthenticated by
///    design (mdk_eval §5), so a relay demanding WRITE auth is refused with
///    its own reason.
/// 3. **Retention**: the event must be fetchable back moments later — a
///    relay that drops immediately could never carry a join ritual.
pub async fn probe_relay(dialer: &Dialer, url: &str) -> ProbeVerdict {
    match probe_relay_inner(dialer, url).await {
        Ok(()) => ProbeVerdict::Usable,
        Err(v) => v,
    }
}

async fn probe_relay_inner(dialer: &Dialer, url: &str) -> Result<(), ProbeVerdict> {
    let timeouts = RelayTimeouts::configured();
    // phase 0 — reachability: everything after this is a judgement
    match tokio::time::timeout(timeouts.connect, crate::relay_ws::RelayWs::connect(dialer, url))
        .await
    {
        Err(_) => {
            return Err(ProbeVerdict::Unreachable("the connect timed out".to_string()));
        }
        Ok(Err(e)) => return Err(ProbeVerdict::Unreachable(e.to_string())),
        Ok(Ok(_ws)) => {}
    }
    // phase 1 — the frame cap, best-effort (an Err keeps the default budget)
    if let Ok(Ok(Some(cap))) =
        tokio::time::timeout(PROBE_NIP11_TIMEOUT, probe_nip11_max_message(dialer, url)).await
    {
        if cap < DEFAULT_SIZE_BUDGET {
            return Err(ProbeVerdict::Unusable(format!(
                "frame cap {cap} B is below the {DEFAULT_SIZE_BUDGET} B the group needs"
            )));
        }
    }
    // phase 2 — one throwaway kind-445 under an ephemeral key
    let keys = nostr::Keys::generate();
    let h = format!("{:x}", md5ish(&keys));
    let event = nostr::EventBuilder::new(nostr::Kind::Custom(crate::kinds::KIND_GROUP), "cHJvYmU")
        .tag(nostr::Tag::parse(["h", h.as_str()]).map_err(|e| {
            ProbeVerdict::Unusable(format!("building the probe tag: {e}"))
        })?)
        .sign_with_keys(&keys)
        .map_err(|e| ProbeVerdict::Unusable(format!("signing the probe event: {e}")))?;
    let runtime = RelayRuntime::new(dialer.clone(), vec![url.to_string()])
        .with_auth_keys(Some(keys))
        .with_backoff(Duration::from_millis(200), Duration::from_secs(1));
    // phase 0 PROVED reachability, so a publish that comes back refused —
    // whether as a report or as a total-failure error — is the relay's own
    // JUDGEMENT about kind 445, not an outage
    // the runtime bounds dial and OK itself, so its own timeout fires first;
    // this only guards against a runtime that stopped bounding them
    let report = tokio::time::timeout(
        timeouts.connect + timeouts.publish + Duration::from_secs(1),
        runtime.publish(&event),
    )
    .await
    .map_err(|_| ProbeVerdict::Unreachable("the publish probe timed out".to_string()))
    .and_then(|r| r.map_err(|e| ProbeVerdict::Unusable(format!("does not accept kind 445: {e}"))))?;
    if report.accepted.is_empty() {
        let reason = report
            .failed
            .first()
            .map(|(_, r)| r.clone())
            .unwrap_or_else(|| "refused the probe event".to_string());
        return Err(ProbeVerdict::Unusable(format!("does not accept kind 445: {reason}")));
    }
    // phase 3 — retention: the event must come back
    let mut sub = runtime
        .subscribe(Filter::new().id(event.id))
        .await
        .map_err(|e| ProbeVerdict::Unreachable(format!("subscribe: {e}")))?;
    let got = tokio::time::timeout(PROBE_PHASE_TIMEOUT, async {
        loop {
            match sub.recv(Duration::from_millis(500)).await {
                Some(ev) if ev.id == event.id => break true,
                Some(_) => continue,
                None if sub.synced(Duration::from_millis(1)).await => {
                    // EOSE without our event: ask once more after a beat —
                    // some relays index asynchronously
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                None => {}
            }
        }
    })
    .await
    .unwrap_or(false);
    if !got {
        return Err(ProbeVerdict::Unusable(
            "does not retain events - a join ritual could never complete on it".to_string(),
        ));
    }
    Ok(())
}

/// A cheap deterministic-per-key probe tag (NOT a hash function — just 32
/// hex chars derived from the ephemeral pubkey so concurrent probes never
/// share a tag).
fn md5ish(keys: &nostr::Keys) -> u128 {
    let pk = keys.public_key().to_bytes();
    let mut v = [0u8; 16];
    v.copy_from_slice(&pk[..16]);
    u128::from_le_bytes(v)
}

/// Probe a relay's NIP-11 information document — one HTTP/1.1 GET with the
/// `application/nostr+json` Accept header over the SAME fail-closed dial
/// path the WS connection uses (never a second HTTP client stack; the
/// response head is parsed with `httparse`, already in the tree via
/// tungstenite). Returns the advertised `max_message_length`; `Ok(None)` =
/// the relay answered but names no cap. On `Err` the caller keeps the
/// conservative [`DEFAULT_SIZE_BUDGET`]. A `wss://` probe rides the same
/// rustls-rustcrypto TLS over the same dialed stream as the WS connection.
pub async fn probe_nip11_max_message(
    dialer: &Dialer,
    ws_url: &str,
) -> Result<Option<u64>, NetError> {
    dialer.check_gate(ws_url)?;
    match dialer.gate.clone() {
        // like `RelayWs::connect`: a withdrawal drops the request in flight
        Some(mut gate) => tokio::select! {
            biased;
            () = gate.withdrawn(ws_url) => Err(NetError::Withdrawn),
            r = nip11_max_message(dialer, ws_url) => r,
        },
        None => nip11_max_message(dialer, ws_url).await,
    }
}

async fn nip11_max_message(dialer: &Dialer, ws_url: &str) -> Result<Option<u64>, NetError> {
    let (host, port, tls) = crate::relay_ws::relay_dial_coords(ws_url)?;
    let mut stream = dial_maybe_tls(
        &crate::relay_ws::dialer_for(dialer, ws_url),
        &host,
        port,
        tls,
    )
    .await?;
    let request = format!(
        "GET / HTTP/1.1\r\nhost: {host}\r\naccept: application/nostr+json\r\nconnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| NetError::Unreachable(format!("nip11 {ws_url}: {e}")))?;
    // read to EOF, bounded
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .map_err(|_| NetError::Unreachable(format!("nip11 {ws_url}: timed out")))?
            .map_err(|e| NetError::Unreachable(format!("nip11 {ws_url}: {e}")))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > NIP11_MAX_RESPONSE {
            return Err(NetError::Framing(format!("nip11 {ws_url}: response too large")));
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut response = httparse::Response::new(&mut headers);
    let body_start = match response
        .parse(&raw)
        .map_err(|e| NetError::Framing(format!("nip11 {ws_url}: bad http: {e}")))?
    {
        httparse::Status::Complete(n) => n,
        httparse::Status::Partial => {
            return Err(NetError::Framing(format!("nip11 {ws_url}: truncated response")))
        }
    };
    if response.code != Some(200) {
        return Err(NetError::Unreachable(format!(
            "nip11 {ws_url}: http {:?}",
            response.code
        )));
    }
    let doc: serde_json::Value = serde_json::from_slice(&raw[body_start..])
        .map_err(|e| NetError::Framing(format!("nip11 {ws_url}: bad json: {e}")))?;
    // `limitation` through nostr's type; a value out of range for it
    // anywhere in that object must not cost the two caps
    let positive = |v: Option<i32>| v.and_then(|n| u64::try_from(n).ok());
    let (max_message, max_content) = match doc.get("limitation").map(|l| {
        serde_json::from_value::<nostr::nips::nip11::Limitation>(l.clone())
    }) {
        Some(Ok(l)) => (positive(l.max_message_length), positive(l.max_content_length)),
        None => (None, None),
        Some(Err(_)) => (
            doc.pointer("/limitation/max_message_length").and_then(serde_json::Value::as_u64),
            doc.pointer("/limitation/max_content_length").and_then(serde_json::Value::as_u64),
        ),
    };
    crate::relay_size::record_nip11(ws_url, max_message, max_content);
    Ok(max_message)
}

/// A PERSISTENT, UNAUTHENTICATED publish channel (live incident
/// 2026-08-09 §3): one long-lived connection per relay, reused across
/// publishes, redialed only when it broke — the per-frame fresh dial
/// (Tor circuit + WS + TLS ≈ 2 s) is what let resend rounds starve fresh
/// sends. Deliberately NOT the NIP-42-authenticated subscribe session:
/// an authenticated publish channel would link every ephemeral-key event
/// to the member (§7.5). A relay can already group the frames by their
/// `h` tag; what this channel must never leak is WHO.
///
/// Concurrency: publishers (outbox, ack task, file plane) serialize PER
/// RELAY — the slot lock is held across one send→OK round-trip so
/// interleaved OKs can never be attributed to the wrong event; distinct
/// relays still publish in parallel.
#[derive(Clone)]
pub struct PublishPool {
    dialer: Dialer,
    /// (url, its connection slot) — urls are fixed at construction; a pool
    /// change builds a new channel and thereby a new pool.
    conns: Arc<Vec<(String, Arc<tokio::sync::Mutex<PoolSlot>>)>>,
    size_budget: Option<u64>,
    /// The fresh dial's bound and the EVENT → OK bound, kept apart: one
    /// shared bound cut a slow onion dial off on every attempt.
    timeouts: RelayTimeouts,
    /// Latched by [`Self::close`]; a publish task outlives its caller.
    closed: Arc<std::sync::atomic::AtomicBool>,
    misses: Arc<crate::relay_size::SizeMisses>,
    /// When each relay last failed to take an event, a retried one included.
    missed: Arc<Vec<std::sync::Mutex<Option<tokio::time::Instant>>>>,
}

/// One relay's kept connection plus its BREAKER: a relay that timed out is
/// not asked again until `down_until` — `publish()` waits for every relay,
/// so one stalled relay otherwise capped the whole node at one event per
/// two timeouts, on every publish, with nothing remembering the last one
/// (review 2026-08-25 T2). A relay VERDICT over a live socket never trips
/// it; only a broken transport or a missing OK does.
#[derive(Default)]
struct PoolSlot {
    ws: Option<RelayWs>,
    down_until: Option<tokio::time::Instant>,
    failures: u32,
    /// Transient refusals in a row, and when the next send may go: the
    /// relay is live but busy, so this delays sends without the breaker.
    busy: u32,
    busy_until: Option<tokio::time::Instant>,
    /// Closes the kept socket at a withdrawal: an idle one has no reader
    /// that would notice.
    watcher: Option<tokio::task::AbortHandle>,
    /// Publishes skipped while the breaker was open, logged once when it
    /// closes.
    skipped: u32,
}

impl Drop for PoolSlot {
    fn drop(&mut self) {
        if let Some(w) = self.watcher.take() {
            w.abort();
        }
    }
}

impl PoolSlot {
    /// Keep `ws`, closed by the gate's withdrawal of `url`.
    fn keep(slot: &Arc<tokio::sync::Mutex<PoolSlot>>, guard: &mut PoolSlot, ws: RelayWs, gate: Option<RelayGate>, url: &str) {
        guard.ws = Some(ws);
        if let Some(w) = guard.watcher.take() {
            w.abort();
        }
        let Some(mut gate) = gate else {
            return;
        };
        let (weak, url) = (Arc::downgrade(slot), url.to_string());
        guard.watcher = Some(
            tokio::spawn(async move {
                gate.withdrawn(&url).await;
                if let Some(slot) = weak.upgrade() {
                    slot.lock().await.ws = None;
                }
            })
            .abort_handle(),
        );
    }

    /// Record a transport failure: drop the socket, back off exponentially
    /// (1 s … 60 s).
    fn tripped(&mut self) {
        self.ws = None;
        self.failures = self.failures.saturating_add(1);
        self.down_until = Some(tokio::time::Instant::now() + breaker_delay(self.failures));
    }

    /// The breaker closes: the publishes it skipped meanwhile.
    fn healthy(&mut self) -> u32 {
        self.failures = 0;
        self.down_until = None;
        std::mem::take(&mut self.skipped)
    }
}

/// The breaker's delay after `n` consecutive failures: 1 s doubling to 60 s.
fn breaker_delay(n: u32) -> Duration {
    let secs = 1u64 << n.saturating_sub(1).min(6);
    Duration::from_secs(secs.min(60))
}

// manual: RelayWs holds no secrets, but Debug on a live socket is noise
impl std::fmt::Debug for PublishPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishPool")
            .field("relays", &self.conns.len())
            .finish_non_exhaustive()
    }
}

impl PublishPool {
    /// A pool over `urls`. Connections are dialed lazily on the first
    /// publish and kept until they break.
    pub fn new(dialer: Dialer, urls: Vec<String>) -> Self {
        if !urls.is_empty() {
            tracing::info!(
                relays = urls.len(),
                via = %dialer.route(),
                "persistent publish channel"
            );
        }
        Self {
            dialer,
            missed: Arc::new(urls.iter().map(|_| std::sync::Mutex::default()).collect()),
            conns: Arc::new(
                urls.into_iter()
                    .map(|u| (u, Arc::new(tokio::sync::Mutex::new(PoolSlot::default()))))
                    .collect(),
            ),
            size_budget: None,
            timeouts: RelayTimeouts::configured(),
            closed: Arc::default(),
            misses: Arc::default(),
        }
    }

    /// The large frames only part of this pool took (`relay_size`).
    pub fn size_misses(&self) -> crate::relay_size::SizeMissView {
        self.misses.view()
    }

    /// Whether every relay failed to take an event within the last `window`.
    pub fn congested(&self, window: Duration) -> bool {
        let lately = |m: &std::sync::Mutex<Option<tokio::time::Instant>>| {
            m.lock().is_ok_and(|at| at.is_some_and(|at| at.elapsed() < window))
        };
        !self.missed.is_empty() && self.missed.iter().all(lately)
    }

    /// Override the connect and publish deadlines (tests use milliseconds).
    #[must_use]
    pub fn with_timeouts(mut self, timeouts: RelayTimeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    /// Stop every clone from publishing: a publish already in flight dials
    /// no fresh socket, and one that connects after sends nothing.
    pub fn close(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Publish one signed event to EVERY relay concurrently over the kept
    /// connections — the same ≥1-OK semantics, grace and size gate as
    /// [`RelayRuntime::publish`].
    pub async fn publish(&self, event: &Event) -> Result<PublishReport, NetError> {
        let wire = publish_gate(self.conns.is_empty(), self.size_budget, event)?;
        if self.is_closed() {
            return Err(NetError::Unreachable("publish channel closed".into()));
        }
        let timeouts = self.timeouts;
        let attempts = (0..self.conns.len())
            .map(|i| {
                let conns = self.conns.clone();
                let dialer = self.dialer.clone();
                let event = event.clone();
                let closed = self.closed.clone();
                let misses = self.misses.clone();
                let missed = self.missed.clone();
                let task = tokio::spawn(async move {
                    let url = &conns[i].0;
                    if wire >= crate::relay_size::LARGE_FRAME && crate::relay_size::claim_nip11(url) {
                        tokio::spawn(learn_nip11(dialer.clone(), url.clone()));
                    }
                    let verdict = Self::publish_pooled(&dialer, &conns[i], &missed[i], &event, wire, timeouts, &closed).await;
                    learn_size(&misses, url, &event, wire, &verdict);
                    verdict
                });
                (self.conns[i].0.clone(), task)
            })
            .collect();
        gather_publish(attempts).await
    }

    /// [`Self::publish_once`], asked again while the relay answers with a
    /// transient refusal ([`retry_refusal`]). The backoff is the relay's,
    /// shared across events (a landing resets it), so the next event waits
    /// out the remainder instead of starting at 1 s. The slot is free while
    /// anyone waits: a busy relay must not hold every other frame behind one.
    async fn publish_pooled(
        dialer: &Dialer,
        (url, slot): &(String, Arc<tokio::sync::Mutex<PoolSlot>>),
        missed: &std::sync::Mutex<Option<tokio::time::Instant>>,
        event: &Event,
        wire: u64,
        timeouts: RelayTimeouts,
        closed: &std::sync::atomic::AtomicBool,
    ) -> Result<(), NetError> {
        let began = tokio::time::Instant::now();
        let note = || {
            if let Ok(mut at) = missed.lock() {
                *at = Some(tokio::time::Instant::now());
            }
        };
        let mut retries: u32 = 0;
        loop {
            let busy_until = slot.lock().await.busy_until;
            if let Some(until) = busy_until {
                if until >= began + timeouts.publish {
                    note();
                    return Err(NetError::Refused { reason: "backing off".into(), shape: "busy", transient: true });
                }
                tokio::time::sleep_until(until).await;
            }
            let verdict = Self::publish_once(dialer, url, slot, event, wire, timeouts, closed).await;
            if verdict.is_err() {
                note();
            }
            let delay = {
                let mut guard = slot.lock().await;
                match &verdict {
                    Ok(()) => {
                        guard.busy = 0;
                        guard.busy_until = None;
                        breaker_delay(1)
                    }
                    Err(NetError::Refused { transient: true, .. }) => {
                        guard.busy = guard.busy.saturating_add(1);
                        let delay = breaker_delay(guard.busy);
                        guard.busy_until = Some(tokio::time::Instant::now() + delay);
                        delay
                    }
                    _ => breaker_delay(1),
                }
            };
            if !retry_refusal(url, &verdict, began, delay, retries, timeouts.publish) {
                return verdict;
            }
            retries = retries.saturating_add(1);
        }
    }

    /// One relay: try the kept connection; if the TRANSPORT broke (send or
    /// recv failed — an idle-closed socket looks like this), drop it and
    /// dial fresh exactly once. A missing OK trips the breaker instead. A relay's VERDICT (refusal, auth demand)
    /// is a real answer over a live socket — it never redials.
    async fn publish_once(
        dialer: &Dialer,
        url: &str,
        slot: &Arc<tokio::sync::Mutex<PoolSlot>>,
        event: &Event,
        wire: u64,
        timeouts: RelayTimeouts,
        closed: &std::sync::atomic::AtomicBool,
    ) -> Result<(), NetError> {
        let shut = || closed.load(std::sync::atomic::Ordering::SeqCst);
        let mut guard = slot.lock().await;
        if shut() {
            guard.ws = None;
            return Err(NetError::Unreachable("publish channel closed".into()));
        }
        if let Some(until) = guard.down_until {
            if tokio::time::Instant::now() < until {
                guard.skipped = guard.skipped.saturating_add(1);
                return Err(NetError::Unreachable(BACKING_OFF.into()));
            }
        }
        let size_notice = large_for(url, wire);
        if let Some(ws) = guard.ws.as_mut() {
            match send_and_await_ok(ws, event, timeouts.publish, size_notice).await {
                Ok(verdict) => {
                    resumed(url, guard.healthy());
                    return verdict;
                }
                // the OK never came: a relay that holds a live socket and
                // stays mute gets the breaker, not a fresh dial on top -
                // dial + round-trip after a full round-trip stacked to
                // minutes per publish once the deadlines grew
                Err(RecvFail::TimedOut) => {
                    guard.tripped();
                    return Err(RecvFail::TimedOut.into_error());
                }
                // the transport broke (an idle-closed socket): dial fresh
                Err(_) => {
                    guard.ws = None;
                }
            }
        }
        let outcome = async {
            if shut() {
                return Err(NetError::Unreachable("publish channel closed".into()));
            }
            let mut ws = connect_bounded(dialer, url, timeouts.connect).await?;
            if shut() {
                return Err(NetError::Unreachable("publish channel closed".into()));
            }
            match send_and_await_ok(&mut ws, event, timeouts.publish, size_notice).await {
                Ok(verdict) => Ok((Some(ws), verdict)),
                // one death may be a collapsed circuit or a restart: the
                // breaker as before; the second is the relay's cap
                Err(RecvFail::Dead(e)) if size_notice => {
                    if crate::relay_size::record_closed(url, wire) {
                        Ok((None, Err(closed_too_large(&e))))
                    } else {
                        Err(e)
                    }
                }
                Err(e) => Err(e.into_error()),
            }
        }
        .await;
        match outcome {
            Ok((ws, verdict)) => {
                // keep the live socket — a refusal verdict still proves it works
                match ws {
                    Some(ws) => PoolSlot::keep(slot, &mut guard, ws, dialer.gate.clone(), url),
                    None => guard.ws = None,
                }
                resumed(url, guard.healthy());
                verdict
            }
            // consent, not the relay, decides: no breaker, so consent given
            // again dials at once
            Err(NetError::Withdrawn) => {
                guard.ws = None;
                Err(NetError::Withdrawn)
            }
            Err(e) => {
                guard.tripped();
                Err(e)
            }
        }
    }
}

/// A frame large enough that this relay's size verdict may be about it:
/// at least [`crate::relay_size::LARGE_FRAME`] and larger than anything it
/// took. Only then does a size NOTICE or a socket death count; khatru and
/// strfry's frame limit close instead of answering.
fn large_for(url: &str, wire: u64) -> bool {
    wire >= crate::relay_size::LARGE_FRAME && wire > crate::relay_size::largest_landed(url)
}

/// The reason of a size verdict read from a closed socket.
const CLOSED_REASON: &str = "too large: closed";

fn closed_too_large(e: &NetError) -> NetError {
    NetError::Refused {
        reason: format!("{CLOSED_REASON} ({e})"),
        shape: crate::relay_refusal::TOO_LARGE,
        transient: false,
    }
}

/// Record what one relay's verdict on a frame of `wire` bytes teaches.
fn learn_size(misses: &crate::relay_size::SizeMisses, url: &str, event: &Event, wire: u64, verdict: &Result<(), NetError>) {
    use crate::relay_size::{record_landed, record_too_large, Outcome};
    let outcome = match verdict {
        Ok(()) => {
            record_landed(url, wire);
            Outcome::Landed
        }
        Err(NetError::Refused { shape, reason, .. }) if *shape == crate::relay_refusal::TOO_LARGE => {
            if !reason.starts_with(CLOSED_REASON) {
                record_too_large(url, wire);
            }
            tracing::info!(relay = %url, bytes = wire, cap = crate::relay_size::cap(url).map_or(0, |c| c.bytes), "relay_size_refused");
            Outcome::TooLarge
        }
        Err(_) => Outcome::Other,
    };
    misses.note(event.id.to_bytes(), wire, url, outcome);
}

/// Ask a relay's NIP-11 document in the background; it records itself.
async fn learn_nip11(dialer: Dialer, url: String) {
    match tokio::time::timeout(PROBE_NIP11_TIMEOUT, probe_nip11_max_message(&dialer, &url)).await {
        Ok(Ok(_)) => return,
        Ok(Err(e)) => tracing::debug!(relay = %url, error = %e, "nip11 not read"),
        Err(_) => tracing::debug!(relay = %url, "nip11 timed out"),
    }
    crate::relay_size::nip11_failed(&url);
}

/// Send EVENT and await the OK for THIS event id on an already-connected
/// socket. `Err` = the transport broke (caller drops the socket); `Ok`
/// carries the relay's verdict (accepted / refused — a live answer).
///
/// `timeout` bounds the whole round-trip, the send included: a relay that
/// stops reading must not hold the send open past it either.
async fn send_and_await_ok(
    ws: &mut RelayWs,
    event: &Event,
    timeout: Duration,
    size_notice: bool,
) -> Result<Result<(), NetError>, RecvFail> {
    let deadline = tokio::time::Instant::now() + timeout;
    match tokio::time::timeout_at(deadline, ws.send(ClientMessage::event(event.clone()))).await {
        Err(_) => return Err(RecvFail::TimedOut),
        Ok(Err(e)) => return Err(RecvFail::Dead(e)),
        Ok(Ok(())) => {}
    }
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match ws.recv(left).await? {
            // nostr-rs-relay answers an oversize event with a NOTICE and no
            // OK; the slot lock makes it this event's, if it is large
            RelayMessage::Notice(message) if size_notice && crate::relay_size::is_size_reason(&message) => {
                return Ok(Err(NetError::Refused {
                    reason: relay_reason(&message),
                    shape: crate::relay_refusal::TOO_LARGE,
                    transient: false,
                }));
            }
            RelayMessage::Ok { event_id, status, message } if event_id == event.id => {
                return Ok(if counts_as_published(status, &message) {
                    Ok(())
                } else if message.starts_with("auth-required:") {
                    // deliberate: the publish path NEVER authenticates —
                    // an authed publish channel would link every
                    // ephemeral-key event to the member (§7.5)
                    Err(NetError::Unreachable(format!(
                        "relay requires AUTH to publish - refused to link the publish key: {}", relay_reason(&message)
                    )))
                } else {
                    let refusal = crate::relay_refusal::classify(&message);
                    Err(NetError::Refused {
                        reason: relay_reason(&message),
                        shape: refusal.shape,
                        transient: refusal.class == crate::relay_refusal::RefusalClass::Transient,
                    })
                });
            }
            // frames for other events / notices are not our OK
            _ => {}
        }
    }
}

/// A relay's verdict on one attempt: `true` = a TRANSIENT refusal, ask
/// again after `delay` (the breaker's schedule, [`breaker_delay`]) while
/// that stays within one `timeout` of the first send, so a relay that
/// always errors costs one publish deadline per event. Every refusal is
/// counted (`relay_refusal`); the first of a shape per relay per hour
/// reaches WARN.
fn retry_refusal(
    url: &str,
    verdict: &Result<(), NetError>,
    began: tokio::time::Instant,
    delay: Duration,
    retries: u32,
    timeout: Duration,
) -> bool {
    use crate::relay_refusal::{record, Refusal, RefusalClass};
    let Err(NetError::Refused { reason, shape, transient }) = verdict else {
        return false;
    };
    let class = if *transient { RefusalClass::Transient } else { RefusalClass::Permanent };
    let first = record(url, Refusal { class, shape });
    if *transient && began.elapsed() + delay < timeout {
        tracing::debug!(relay = %url, shape, retry_in_ms = delay.as_millis(), reason = %reason, "relay refused - retrying");
        return true;
    }
    if first {
        tracing::warn!(relay = %url, shape, retries, reason = %reason, "relay refused the event");
    } else {
        tracing::debug!(relay = %url, shape, retries, reason = %reason, "relay refused the event");
    }
    false
}

/// A relay-supplied reason, made safe for a log line or an error shown to
/// the operator: control characters (a forged log line) replaced, the
/// length capped (a 900 KiB OK message is not a reason).
fn relay_reason(message: &str) -> String {
    message
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(RELAY_REASON_MAX_CHARS)
        .collect()
}

/// Longest relay-supplied reason that reaches a log line or an error.
const RELAY_REASON_MAX_CHARS: usize = 200;

/// How long a publish still waits for the other relays once one accepted.
/// A slow relay keeps its attempt (it runs on, in its own task, and its
/// outcome is logged), but the caller - the outbox, the ack task, a ritual
/// step - no longer waits out its deadline.
const PUBLISH_GRACE: Duration = Duration::from_secs(2);

/// Bound on the closing handshake of a one-shot publish connection.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// Collect the per-relay publish tasks: every outcome until the first
/// accept, then [`PUBLISH_GRACE`] more; whatever is still running is left
/// to finish on its own and logs its failure then.
async fn gather_publish(
    attempts: Vec<(String, tokio::task::JoinHandle<Result<(), NetError>>)>,
) -> Result<PublishReport, NetError> {
    use futures_util::stream::{FuturesUnordered, StreamExt};
    let mut pending: FuturesUnordered<_> = attempts
        .into_iter()
        .map(|(url, task)| async move {
            let outcome = task
                .await
                .unwrap_or_else(|e| Err(NetError::Unreachable(format!("publish task: {e}"))));
            (url, outcome)
        })
        .collect();
    let mut report = PublishReport::default();
    let mut withdrawn = 0usize;
    let mut grace_until: Option<tokio::time::Instant> = None;
    loop {
        let next = match grace_until {
            None => pending.next().await,
            Some(until) => match tokio::time::timeout_at(until, pending.next()).await {
                Ok(next) => next,
                Err(_) => break,
            },
        };
        let Some((url, outcome)) = next else { break };
        match outcome {
            Ok(()) => {
                report.accepted.push(url);
                grace_until.get_or_insert_with(|| tokio::time::Instant::now() + PUBLISH_GRACE);
            }
            Err(e) => {
                warn_unless_refused(&url, &e);
                withdrawn += usize::from(matches!(e, NetError::Withdrawn));
                report.failed.push((url, e.to_string()));
            }
        }
    }
    // typed, so a retry loop waits for consent instead of a timer
    if report.accepted.is_empty() && withdrawn > 0 && withdrawn == report.failed.len() {
        return Err(NetError::Withdrawn);
    }
    if !pending.is_empty() {
        tracing::debug!(relays = pending.len(), "publish continues in the background");
        tokio::spawn(async move {
            while let Some((url, outcome)) = pending.next().await {
                if let Err(e) = outcome {
                    warn_unless_refused(&url, &e);
                }
            }
        });
    }
    finish_publish_report(report)
}

/// A publish the open breaker skipped: counted, logged when it closes.
const BACKING_OFF: &str = "backing off";

/// The breaker closed after skipping publishes: one line for the episode.
fn resumed(url: &str, skipped: u32) {
    if skipped > 0 {
        tracing::info!(relay = %url, skipped, "relay_resumed");
    }
}

/// One relay's failed attempt; a refusal was logged where it was counted.
fn warn_unless_refused(url: &str, e: &NetError) {
    match e {
        NetError::Refused { .. } => {}
        NetError::Unreachable(m) if m == BACKING_OFF => tracing::debug!(relay = %url, "publish skipped: backing off"),
        NetError::Withdrawn => tracing::debug!(relay = %url, "publish skipped: relay withdrawn"),
        _ => tracing::warn!(relay = %url, error = %e, "publish rejected"),
    }
}

/// The gate both publish paths apply BEFORE any relay sees the event.
fn publish_gate(no_relays: bool, size_budget: Option<u64>, event: &Event) -> Result<u64, NetError> {
    if no_relays {
        return Err(NetError::Unreachable(
            "no dialable relay - the pool is empty or gated".into(),
        ));
    }
    // the size budget gates BEFORE any relay sees the event: one relay
    // accepting what another drops is the §7 wire-size cliff (a cursor
    // advances past an event a smaller relay never stored)
    let budget = size_budget.unwrap_or(DEFAULT_SIZE_BUDGET);
    // NIP-11's cap bounds the WEBSOCKET MESSAGE, not the event JSON —
    // measure what actually goes on the wire, `["EVENT",{…}]` framing
    // included, or an event exactly at the cap ships a frame over it
    // (review finding)
    let size = u64::try_from(ClientMessage::event(event.clone()).as_json().len())
        .unwrap_or(u64::MAX);
    if size > budget {
        return Err(NetError::Framing(format!(
            "event of {size} bytes exceeds the smallest relay cap ({budget} bytes)"
        )));
    }
    Ok(size)
}

/// The shared ≥1-OK reduction: log per-relay failures, fail typed when
/// NOTHING accepted, warn on a partial landing.
fn finish_publish_report(report: PublishReport) -> Result<PublishReport, NetError> {
    if report.accepted.is_empty() {
        let mut reasons: Vec<&str> = Vec::new();
        for (_, e) in &report.failed {
            let r = e.as_str();
            if !reasons.contains(&r) {
                reasons.push(r);
            }
        }
        return Err(NetError::Unreachable(format!(
            "no relay accepted the event ({} tried): {}",
            report.failed.len(),
            reasons.join("; ")
        )));
    }
    if !report.failed.is_empty() {
        tracing::warn!(
            accepted = report.accepted.len(),
            failed = report.failed.len(),
            "publish landed on part of the pool"
        );
    }
    Ok(report)
}

/// A relay connect (dial + TLS + WS upgrade) bounded by `timeout`.
async fn connect_bounded(dialer: &Dialer, url: &str, timeout: Duration) -> Result<RelayWs, NetError> {
    tokio::time::timeout(timeout, RelayWs::connect(dialer, url))
        .await
        .unwrap_or_else(|_| Err(NetError::Unreachable("connect timed out".into())))
}

/// One relay, one publish: connect, EVENT, await the OK for THIS event id
/// (asked again on the same socket after a transient refusal).
async fn publish_one(
    dialer: &Dialer,
    url: &str,
    event: &Event,
    timeouts: RelayTimeouts,
) -> Result<(), NetError> {
    let mut ws = connect_bounded(dialer, url, timeouts.connect).await?;
    let began = tokio::time::Instant::now();
    let mut retries: u32 = 0;
    let wire = u64::try_from(ClientMessage::event(event.clone()).as_json().len()).unwrap_or(u64::MAX);
    let size_notice = large_for(url, wire);
    let verdict = loop {
        let verdict = send_and_await_ok(&mut ws, event, timeouts.publish, size_notice)
            .await
            .map_err(RecvFail::into_error)?;
        let delay = breaker_delay(retries.saturating_add(1));
        if !retry_refusal(url, &verdict, began, delay, retries, timeouts.publish) {
            break verdict;
        }
        tokio::time::sleep(delay).await;
        retries = retries.saturating_add(1);
    };
    // a relay that stops reading must not hold the close open
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, ws.close()).await;
    verdict
}

#[cfg(test)]
mod tests {
    /// F4: an open breaker counts the publishes it skips and hands the
    /// count over once, when it closes - one line per episode, not one per
    /// publish (the field: 1,313 WARN lines for hourly stalls).
    #[test]
    fn a_breaker_episode_reports_its_skips_once() {
        let mut slot = super::PoolSlot::default();
        slot.tripped();
        slot.skipped = 3;
        assert_eq!(slot.healthy(), 3);
        assert_eq!(slot.healthy(), 0, "the next episode starts at zero");
    }

    /// F4 through `publish_once`: a failed dial trips the breaker, each
    /// publish while it is open counts, and the success that closes it takes
    /// the count.
    #[tokio::test]
    async fn an_open_breaker_counts_its_skips_and_a_success_takes_the_count() {
        use futures_util::{SinkExt, StreamExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            // the first dial is dropped: the breaker trips
            let Ok((sock, _)) = listener.accept().await else { return };
            drop(sock);
            let Ok((sock, _)) = listener.accept().await else { return };
            let mut ws = tokio_tungstenite::accept_async(sock).await.expect("ws");
            while let Some(Ok(msg)) = ws.next().await {
                let v: serde_json::Value = serde_json::from_str(msg.to_text().expect("text")).expect("json");
                let id = v[1]["id"].as_str().expect("event id").to_string();
                let ok = serde_json::json!(["OK", id, true, ""]).to_string();
                ws.send(tokio_tungstenite::tungstenite::Message::text(ok)).await.expect("ok");
            }
        });
        let pool = super::PublishPool::new(crate::dial::Dialer::direct(), vec![url.clone()]);
        let timeouts = crate::timeouts::RelayTimeouts { connect: Duration::from_secs(5), publish: Duration::from_secs(5) };
        let keys = nostr::Keys::generate();
        let event = nostr::EventBuilder::new(nostr::Kind::Custom(crate::kinds::KIND_GROUP), "a")
            .sign_with_keys(&keys)
            .expect("sign");
        let slot = &pool.conns[0].1;
        let closed = std::sync::atomic::AtomicBool::new(false);
        let once = || super::PublishPool::publish_once(&pool.dialer, &url, slot, &event, 0, timeouts, &closed);
        assert!(once().await.is_err(), "the dropped dial fails");
        tokio::time::pause();
        for _ in 0..2 {
            assert!(matches!(once().await, Err(NetError::Unreachable(m)) if m == super::BACKING_OFF));
        }
        assert_eq!(slot.lock().await.skipped, 2);
        tokio::time::advance(super::breaker_delay(1) + Duration::from_millis(1)).await;
        tokio::time::resume();
        once().await.expect("the breaker closed on a success");
        assert_eq!(slot.lock().await.skipped, 0, "the next episode starts at zero");
    }

    /// A relay's reason never forges a log line or bloats an error.
    #[test]
    fn a_relay_reason_is_flat_and_bounded() {
        let hostile = format!("blocked:\n2026 WARN forged=line{}", "x".repeat(1000));
        let r = super::relay_reason(&hostile);
        assert!(!r.contains('\n'));
        assert_eq!(r.chars().count(), super::RELAY_REASON_MAX_CHARS);
    }

    /// **One stalled relay does not hold the pool hostage.** A relay that
    /// accepts the socket and never answers cost every publish two
    /// timeouts (kept socket, then fresh dial) — the breaker skips it
    /// until its backoff ends, and the live relay's answer is the
    /// publish's answer.
    #[tokio::test]
    async fn a_stalled_relay_does_not_hold_the_pool_hostage() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let live = relay.url().await.to_string();
        // a black hole: accepts, reads, never answers
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let hole = format!("ws://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await {
                        if n == 0 {
                            break;
                        }
                    }
                });
            }
        });
        let pool = super::PublishPool::new(
            crate::dial::Dialer::direct(),
            vec![live.clone(), hole.clone()],
        )
        .with_timeouts(crate::timeouts::RelayTimeouts {
            connect: Duration::from_millis(300),
            publish: Duration::from_millis(300),
        });
        let keys = nostr::Keys::generate();
        let event = |n: &str| {
            nostr::EventBuilder::new(nostr::Kind::Custom(crate::kinds::KIND_GROUP), n)
                .sign_with_keys(&keys)
                .expect("sign")
        };
        let first = pool.publish(&event("one")).await.expect("the live relay accepted");
        assert_eq!(first.accepted, vec![live.clone()]);
        assert!(first.failed.iter().any(|(u, e)| *u == hole && e.contains("timed out")));

        let started = tokio::time::Instant::now();
        let second = pool.publish(&event("two")).await.expect("still accepted");
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "the stalled relay is skipped, not waited for: {:?}",
            started.elapsed()
        );
        assert_eq!(second.accepted, vec![live]);
        assert!(second.failed.iter().any(|(u, e)| *u == hole && e.contains("backing off")));
    }

    /// A proxy in front of `target` that holds every new connection for
    /// `delay` before forwarding: a relay whose dial is slow (an onion
    /// rendezvous) but which answers fine once connected.
    async fn slow_dial(target: String, delay: Duration) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        let target = target.trim_start_matches("ws://").trim_end_matches('/').to_string();
        tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                let target = target.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    if let Ok(mut out) = tokio::net::TcpStream::connect(&target).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut out).await;
                    }
                });
            }
        });
        url
    }

    /// **A slow dial is not a dead relay.** The publish bound used to cover
    /// dial + EVENT + OK at once: a relay whose dial took longer (an onion
    /// at 12 s against 10 s, live node 2026-11-13) was cut mid-dial on
    /// every attempt and never received a publish, while the subscription
    /// to the same relay connected fine. The dial has its own, longer bound.
    #[tokio::test]
    async fn a_slow_dial_still_publishes() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let slow = slow_dial(relay.url().await.to_string(), Duration::from_millis(600)).await;
        let keys = nostr::Keys::generate();
        let event = nostr::EventBuilder::new(nostr::Kind::Custom(crate::kinds::KIND_GROUP), "a")
            .sign_with_keys(&keys)
            .expect("sign");
        let timeouts = crate::timeouts::RelayTimeouts {
            connect: Duration::from_secs(5),
            publish: Duration::from_millis(300),
        };

        let pool = super::PublishPool::new(crate::dial::Dialer::direct(), vec![slow.clone()])
            .with_timeouts(timeouts);
        let report = pool.publish(&event).await.expect("the slow relay accepted (pool)");
        assert_eq!(report.accepted, vec![slow.clone()]);

        let rt = super::RelayRuntime::new(crate::dial::Dialer::direct(), vec![slow.clone()])
            .with_timeouts(timeouts);
        let report = rt.publish(&event).await.expect("the slow relay accepted (one-shot)");
        assert_eq!(report.accepted, vec![slow]);
    }

    /// **A slow relay does not hold the publish.** With long deadlines, a
    /// publish that waited for every relay waited for the slowest dial: the
    /// outbox and the ack task stalled behind it. Once one relay accepted,
    /// the publish returns after the grace; the slow dial runs on and its
    /// socket serves the next publish.
    #[tokio::test]
    async fn a_slow_relay_does_not_hold_the_publish() {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let live = relay.url().await.to_string();
        let slow = slow_dial(live.clone(), PUBLISH_GRACE + Duration::from_secs(2)).await;
        let keys = nostr::Keys::generate();
        let event = |n: &str| {
            nostr::EventBuilder::new(nostr::Kind::Custom(crate::kinds::KIND_GROUP), n)
                .sign_with_keys(&keys)
                .expect("sign")
        };
        let pool = super::PublishPool::new(crate::dial::Dialer::direct(), vec![live.clone(), slow.clone()])
            .with_timeouts(crate::timeouts::RelayTimeouts {
                connect: Duration::from_secs(20),
                publish: Duration::from_secs(5),
            });
        let started = tokio::time::Instant::now();
        let first = pool.publish(&event("one")).await.expect("the live relay accepted");
        assert!(
            started.elapsed() < PUBLISH_GRACE + Duration::from_secs(1),
            "the publish waited for the slow dial: {:?}",
            started.elapsed()
        );
        assert_eq!(first.accepted, vec![live.clone()]);

        // the dial was not abandoned: once it lands, the next publish rides it
        tokio::time::sleep(Duration::from_secs(3)).await;
        let second = pool.publish(&event("two")).await.expect("accepted");
        assert_eq!(second.accepted.len(), 2, "{second:?}");
    }

    /// A relay that answers `busy` for the first `n` events, then takes them.
    async fn busy_at_first(n: usize) -> String {
        use futures_util::{SinkExt, StreamExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(sock).await.expect("ws");
            let mut seen = 0;
            while let Some(Ok(msg)) = ws.next().await {
                let v: serde_json::Value = serde_json::from_str(msg.to_text().expect("text")).expect("json");
                let id = v[1]["id"].as_str().expect("event id").to_string();
                seen += 1;
                let ok = serde_json::json!(["OK", id, seen > n, if seen > n { "" } else { "rate-limited: slow down" }]);
                ws.send(tokio_tungstenite::tungstenite::Message::text(ok.to_string())).await.expect("ok");
            }
        });
        url
    }

    /// A refusal the pool retried by itself still shows, for a while, and
    /// only when no relay took events freely meanwhile.
    #[tokio::test]
    async fn a_retried_refusal_shows_as_congestion() {
        let keys = nostr::Keys::generate();
        let event = nostr::EventBuilder::new(nostr::Kind::Custom(crate::kinds::KIND_GROUP), "a")
            .sign_with_keys(&keys)
            .expect("sign");
        let window = Duration::from_secs(10);
        let alone = super::PublishPool::new(crate::dial::Dialer::direct(), vec![busy_at_first(1).await]);
        assert!(!alone.congested(window), "nothing sent yet");
        alone.publish(&event).await.expect("taken at the second try");
        assert!(alone.congested(window));
        assert!(!alone.congested(Duration::ZERO), "it passes");
        let urls = vec![busy_at_first(1).await, busy_at_first(0).await];
        let beside = super::PublishPool::new(crate::dial::Dialer::direct(), urls);
        let report = beside.publish(&event).await.expect("taken");
        assert_eq!(report.accepted.len(), 2, "{report:?}");
        assert!(!beside.congested(window), "one relay is free");
    }

    /// **A closed pool dials nothing, not even for a publish in flight.**
    /// The per-relay publish outlives the runtime that started it; its kept
    /// socket breaking after the relay was withdrawn made it dial fresh
    /// (`relay_pool.md` §3 rule 3).
    #[tokio::test]
    async fn a_closed_pool_does_not_redial_for_a_publish_in_flight() {
        use futures_util::{SinkExt, StreamExt};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        let accepts = Arc::new(AtomicUsize::new(0));
        let (in_flight, in_flight_rx) = tokio::sync::oneshot::channel::<()>();
        let (break_tx, break_rx) = tokio::sync::oneshot::channel::<()>();
        let counted = accepts.clone();
        tokio::spawn(async move {
            let ok_for = |msg: &tokio_tungstenite::tungstenite::Message| {
                let v: serde_json::Value = serde_json::from_str(msg.to_text().expect("text")).expect("json");
                let id = v[1]["id"].as_str().expect("event id").to_string();
                tokio_tungstenite::tungstenite::Message::text(serde_json::json!(["OK", id, true, ""]).to_string())
            };
            let Ok((sock, _)) = listener.accept().await else { return };
            counted.fetch_add(1, Ordering::SeqCst);
            let mut ws = tokio_tungstenite::accept_async(sock).await.expect("ws");
            let first = ws.next().await.expect("one").expect("frame");
            ws.send(ok_for(&first)).await.expect("ok");
            let _second = ws.next().await.expect("two").expect("frame");
            let _ = in_flight.send(());
            let _ = break_rx.await;
            drop(ws);
            while let Ok((sock, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(sock);
            }
        });
        let pool = super::PublishPool::new(crate::dial::Dialer::direct(), vec![url.clone()]).with_timeouts(
            crate::timeouts::RelayTimeouts { connect: Duration::from_secs(5), publish: Duration::from_secs(5) },
        );
        let keys = nostr::Keys::generate();
        let event = |n: &str| {
            nostr::EventBuilder::new(nostr::Kind::Custom(crate::kinds::KIND_GROUP), n)
                .sign_with_keys(&keys)
                .expect("sign")
        };
        pool.publish(&event("one")).await.expect("accepted over a fresh socket");
        let two = event("two");
        let flying = {
            let pool = pool.clone();
            tokio::spawn(async move { pool.publish(&two).await })
        };
        in_flight_rx.await.expect("the second event reached the kept socket");
        pool.close();
        break_tx.send(()).expect("break the kept socket");
        let outcome = flying.await.expect("publish task");
        assert!(outcome.is_err(), "{outcome:?}");
        assert_eq!(accepts.load(Ordering::SeqCst), 1, "the closed pool dialed the withdrawn relay again");
        assert!(pool.publish(&event("three")).await.is_err());
        assert_eq!(accepts.load(Ordering::SeqCst), 1, "a closed pool takes no new publish");
    }

    /// A failed subscribe names each relay, its route and its reason: a
    /// clearnet relay that refuses Tor exits otherwise reads as plain
    /// "unreachable".
    #[tokio::test]
    async fn a_failed_subscribe_names_relay_route_and_reason() {
        let dead = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            l.local_addr().expect("addr").port()
        };
        let url = "wss://relay.invalid".to_string();
        for (dialer, via) in [
            (crate::dial::Dialer::direct(), "via direct"),
            (
                crate::dial::Dialer::resolve("tor", "local", dead).expect("socks"),
                "via socks5://127.0.0.1:",
            ),
        ] {
            let rt = super::RelayRuntime::new(dialer, vec![url.clone()]);
            let Err(e) = rt.subscribe(nostr::Filter::new()).await else {
                panic!("nothing is reachable");
            };
            let e = e.to_string();
            assert!(e.contains("no relay accepted the subscription: wss://relay.invalid "), "{e}");
            assert!(e.contains(via), "{e}");
            assert!(!e.contains('\n') && !e.contains("; "), "{e}");
        }
    }

    /// A file subscription runs without a stored-event cut-off and with a
    /// channel that holds a handful of events, not a series: the reader
    /// parks on a full channel instead of buffering a 1 GB replay.
    #[test]
    fn a_file_subscription_is_unbounded_but_backpressured() {
        let rt = super::RelayRuntime::new(crate::dial::Dialer::direct(), vec![]);
        assert_eq!(rt.channel_capacity(), super::MAX_STORED_EVENTS_PER_REQ + 64);
        let files = rt.without_history_bound().with_channel_capacity(super::FILE_SUB_CAPACITY);
        assert_eq!(files.history_bound, None);
        assert_eq!(files.channel_capacity(), super::FILE_SUB_CAPACITY);
    }

    /// The ring must cover a whole replay of the history bound, or a second
    /// relay's copies of the earliest events pass as fresh.
    #[test]
    fn the_dedup_ring_covers_the_history_bound() {
        // the production bound: a full replay of it must stay remembered
        let bound = super::MAX_STORED_EVENTS_PER_REQ;
        let rt = super::RelayRuntime::new(crate::dial::Dialer::direct(), vec![]);
        let cap = rt.history_bound.unwrap_or(0).saturating_add(64).max(super::DEDUP_CAP);
        let ids: Vec<nostr::EventId> = (0..bound)
            .map(|i| {
                let mut b = [0u8; 32];
                b[..8].copy_from_slice(&u64::try_from(i).unwrap_or(0).to_le_bytes());
                nostr::EventId::from_byte_array(b)
            })
            .collect();
        let mut ring = super::DedupRing::with_capacity(cap);
        for id in &ids {
            assert!(ring.fresh(*id));
        }
        assert!(!ring.fresh(ids[0]), "the first id of a full replay is still remembered");
        // the old fixed ring forgot it — a second relay's copy passed as fresh
        let mut old = super::DedupRing::with_capacity(super::DEDUP_CAP);
        for id in &ids {
            old.fresh(*id);
        }
        assert!(old.fresh(ids[0]), "the floor-sized ring is exactly what the bug was");
    }

    use super::*;

    /// The `duplicate:` rule pinned as a pure function, independent of any
    /// relay implementation's actual duplicate behavior.
    #[test]
    fn duplicate_ok_false_counts_as_published() {
        assert!(counts_as_published(true, ""));
        assert!(counts_as_published(false, "duplicate: already have this event"));
        assert!(!counts_as_published(false, "blocked: spam"));
        assert!(!counts_as_published(false, "invalid: bad sig"));
        // the prefix is exact — a message merely CONTAINING the word is a refusal
        assert!(!counts_as_published(false, "error: duplicate elsewhere"));
    }
}
