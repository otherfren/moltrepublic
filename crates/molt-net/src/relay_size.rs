// SPDX-License-Identifier: GPL-3.0-or-later
//! Each relay's event-size cap as this process learned it, and the large
//! frames part of the pool refused for size (`relay_pool.md` §5.3). Knowledge
//! and a warning only: one accepting relay still counts as delivered.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

/// Frames at least this large are tracked for a partial landing, and the
/// first one to a relay asks its NIP-11 document.
pub const LARGE_FRAME: u64 = 16 * 1024;

/// A size claim below this is not credible (a lying or broken relay); it
/// would only make every frame look oversized.
const MIN_CREDIBLE_CAP: u64 = 4 * 1024;

/// Where a cap came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapSource {
    /// The relay's NIP-11 `limitation`.
    Nip11,
    /// The relay refused a frame for its size.
    Refused,
    /// A fresh socket died on a large frame, twice ([`record_closed`]).
    Closed,
}

impl CapSource {
    /// `nip11`, `refused` or `closed`.
    pub fn as_str(self) -> &'static str {
        match self {
            CapSource::Nip11 => "nip11",
            CapSource::Refused => "refused",
            CapSource::Closed => "closed",
        }
    }
}

/// A relay's cap: the largest `["EVENT",…]` message, in bytes, it is known
/// or believed to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayCap {
    /// Bytes of the whole WebSocket message.
    pub bytes: u64,
    /// Its evidence.
    pub source: CapSource,
}

/// Two deaths on a large frame further apart than this are two accidents.
const STRIKE_WINDOW_SECS: u64 = 600;

#[derive(Default)]
struct Known {
    nip11: Option<u64>,
    /// Smallest message refused for its size.
    refused: Option<u64>,
    /// Smallest message a fresh socket died on, once confirmed.
    closed: Option<u64>,
    strikes: u32,
    strike_min: u64,
    strike_at: u64,
    landed: u64,
    nip11_done: bool,
    nip11_inflight: bool,
    nip11_failures: u32,
    nip11_retry_at: u64,
}

impl Known {
    fn cap(&self) -> Option<RelayCap> {
        // a bound the relay's own landings disprove does not stand
        let below = |b: Option<u64>, source| b.filter(|r| *r > self.landed).map(|r| RelayCap { bytes: r.saturating_sub(1), source });
        [
            self.nip11.filter(|c| *c >= self.landed).map(|bytes| RelayCap { bytes, source: CapSource::Nip11 }),
            below(self.refused, CapSource::Refused),
            below(self.closed, CapSource::Closed),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|c| c.bytes)
    }
}

fn known() -> &'static Mutex<HashMap<String, Known>> {
    static KNOWN: OnceLock<Mutex<HashMap<String, Known>>> = OnceLock::new();
    KNOWN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn with<T>(url: &str, f: impl FnOnce(&mut Known) -> T) -> Option<T> {
    let mut all = known().lock().ok()?;
    Some(f(all.entry(url.to_string()).or_default()))
}

/// Phrases relays use for an event or message over their size limit.
const SIZE_PHRASES: &[&str] = &[
    "event too large",
    "event too big",
    "message too large",
    "message too big",
    "payload too large",
    "frame too large",
    "content too large",
    "exceeded max size",
    "exceeds max size",
    "exceeded maximum size",
    "exceeds maximum size",
    "exceeds the maximum size",
    "max event size",
    "max message size",
    "maximum event size",
    "maximum message size",
];

/// Does a relay's text (an `OK false` reason or a NOTICE) say the event
/// was too large? strfry: `invalid: event too large: N`; nostr-rs-relay:
/// `event exceeded max size`, `message too large (N > M)`.
pub fn is_size_reason(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    if t.starts_with("rate-limited:") || t.starts_with("duplicate:") || t.starts_with("auth-required:") {
        return false;
    }
    SIZE_PHRASES.iter().any(|s| t.contains(s))
}

/// The relay's NIP-11 `limitation`: `max_message_length` bounds the whole
/// message; `max_content_length` the content, which rides inside it.
pub fn record_nip11(url: &str, max_message_length: Option<u64>, max_content_length: Option<u64>) {
    let from_content = max_content_length.map(|c| c.saturating_add(crate::envelope::EVENT_FRAME_OVERHEAD_BYTES));
    let cap = match (max_message_length, from_content) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
    .filter(|c| *c >= MIN_CREDIBLE_CAP);
    with(url, |k| {
        k.nip11_done = true;
        k.nip11_inflight = false;
        k.nip11 = cap;
    });
}

/// `true` = the caller asks the relay's NIP-11 document now: once read,
/// never again; after a failure not before its backoff.
pub(crate) fn claim_nip11(url: &str) -> bool {
    claim_nip11_at(url, now_secs())
}

fn claim_nip11_at(url: &str, now: u64) -> bool {
    with(url, |k| {
        if k.nip11_done || k.nip11_inflight || now < k.nip11_retry_at {
            return false;
        }
        k.nip11_inflight = true;
        true
    })
    .unwrap_or(false)
}

/// The NIP-11 read failed: asked again after 1 min, doubling to 1 h.
pub(crate) fn nip11_failed(url: &str) {
    nip11_failed_at(url, now_secs());
}

fn nip11_failed_at(url: &str, now: u64) {
    with(url, |k| {
        k.nip11_inflight = false;
        k.nip11_failures = k.nip11_failures.saturating_add(1);
        let backoff = (60u64 << k.nip11_failures.saturating_sub(1).min(6)).min(3_600);
        k.nip11_retry_at = now.saturating_add(backoff);
    });
}

/// The relay took a message of `wire` bytes.
pub fn record_landed(url: &str, wire: u64) {
    with(url, |k| {
        k.landed = k.landed.max(wire);
        if k.refused.is_some_and(|r| r <= wire) {
            k.refused = None;
        }
        if k.closed.is_some_and(|r| r <= wire) {
            k.closed = None;
        }
        if k.strikes > 0 && k.strike_min <= wire {
            k.strikes = 0;
        }
    });
}

/// The relay refused a message of `wire` bytes for its size.
pub fn record_too_large(url: &str, wire: u64) {
    if wire < MIN_CREDIBLE_CAP {
        return;
    }
    with(url, |k| k.refused = Some(k.refused.map_or(wire, |r| r.min(wire))));
}

/// A fresh socket died on a message of `wire` bytes. `true` = the second
/// such death within [`STRIKE_WINDOW_SECS`]: a cap, not a collapsed circuit.
pub fn record_closed(url: &str, wire: u64) -> bool {
    record_closed_at(url, wire, now_secs())
}

fn record_closed_at(url: &str, wire: u64, now: u64) -> bool {
    if wire < MIN_CREDIBLE_CAP {
        return false;
    }
    with(url, |k| {
        if k.strikes == 0 || now.saturating_sub(k.strike_at) > STRIKE_WINDOW_SECS {
            k.strikes = 0;
            k.strike_min = wire;
        }
        k.strikes = k.strikes.saturating_add(1);
        k.strike_min = k.strike_min.min(wire);
        k.strike_at = now;
        if k.strikes < 2 {
            return false;
        }
        k.closed = Some(k.closed.map_or(k.strike_min, |c| c.min(k.strike_min)));
        true
    })
    .unwrap_or(false)
}

/// Forget everything about `url` (tests reusing a port).
#[doc(hidden)]
pub fn __forget(url: &str) {
    if let Ok(mut all) = known().lock() {
        all.remove(url);
    }
}

/// The largest message this relay took in this process.
pub fn largest_landed(url: &str) -> u64 {
    known().lock().ok().and_then(|all| all.get(url).map(|k| k.landed)).unwrap_or(0)
}

/// This relay's cap, if known.
pub fn cap(url: &str) -> Option<RelayCap> {
    known().lock().ok()?.get(url)?.cap()
}

/// Every relay with a known cap.
pub fn caps() -> HashMap<String, RelayCap> {
    let Ok(all) = known().lock() else { return HashMap::new() };
    all.iter().filter_map(|(u, k)| Some((u.clone(), k.cap()?))).collect()
}

/// How one relay's attempt at a large frame ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Landed,
    TooLarge,
    Other,
}

/// A large frame some relay took and another refused for its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialFrame {
    /// Message bytes.
    pub bytes: u64,
    /// When it was first published (unix seconds).
    pub at: u64,
    /// Relays that took it.
    pub landed: Vec<String>,
    /// Relays that refused it for its size.
    pub missed: Vec<String>,
}

/// A publish pool's partial landings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SizeMissView {
    /// Frames that landed on part of the pool only, since the pool started.
    pub total: u64,
    /// The latest of them, newest last.
    pub recent: Vec<PartialFrame>,
    /// Per relay: frames it refused for size while another took them.
    pub per_relay: HashMap<String, u64>,
}

const TRACKED: usize = 64;
const RECENT: usize = 16;

struct Tracked {
    id: [u8; 32],
    frame: PartialFrame,
    counted: bool,
}

/// One publish pool's record of large frames ([`SizeMissView`]).
#[derive(Default)]
pub struct SizeMisses {
    inner: Mutex<Log>,
}

#[derive(Default)]
struct Log {
    tracked: VecDeque<Tracked>,
    total: u64,
    per_relay: HashMap<String, u64>,
    recent: VecDeque<([u8; 32], PartialFrame)>,
}

impl std::fmt::Debug for SizeMisses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SizeMisses").finish_non_exhaustive()
    }
}

impl SizeMisses {
    /// One relay's outcome for a frame of `wire` bytes.
    pub(crate) fn note(&self, id: [u8; 32], wire: u64, url: &str, outcome: Outcome) {
        if wire < LARGE_FRAME || outcome == Outcome::Other {
            return;
        }
        let Ok(mut log) = self.inner.lock() else { return };
        let log = &mut *log;
        if !log.tracked.iter().any(|t| t.id == id) {
            if log.tracked.len() >= TRACKED {
                log.tracked.pop_front();
            }
            let frame = PartialFrame { bytes: wire, at: now_secs(), landed: Vec::new(), missed: Vec::new() };
            log.tracked.push_back(Tracked { id, frame, counted: false });
        }
        let Some(t) = log.tracked.iter_mut().find(|t| t.id == id) else { return };
        let list = if outcome == Outcome::Landed { &mut t.frame.landed } else { &mut t.frame.missed };
        if list.iter().any(|u| u == url) {
            return;
        }
        list.push(url.to_string());
        if t.frame.landed.is_empty() || t.frame.missed.is_empty() {
            return;
        }
        let missed: Vec<String> = match (t.counted, outcome) {
            (false, _) => t.frame.missed.clone(),
            (true, Outcome::TooLarge) => vec![url.to_string()],
            (true, _) => Vec::new(),
        };
        if !t.counted {
            log.total = log.total.saturating_add(1);
        }
        t.counted = true;
        let frame = t.frame.clone();
        for u in missed {
            *log.per_relay.entry(u).or_default() += 1;
        }
        match log.recent.iter_mut().find(|(i, _)| *i == id) {
            Some((_, f)) => *f = frame,
            None => {
                if log.recent.len() >= RECENT {
                    log.recent.pop_front();
                }
                log.recent.push_back((id, frame));
            }
        }
    }

    /// The pool's partial landings so far.
    pub fn view(&self) -> SizeMissView {
        let Ok(log) = self.inner.lock() else { return SizeMissView::default() };
        SizeMissView {
            total: log.total,
            recent: log.recent.iter().map(|(_, f)| f.clone()).collect(),
            per_relay: log.per_relay.clone(),
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_reasons_of_real_relays_are_read_as_size() {
        for m in ["invalid: event too large: 70000", "event exceeded max size", "message too large (90000 > 65536)", "blocked: event too big"] {
            assert!(is_size_reason(m), "{m}");
        }
        for m in ["invalid: event exceeds maximum size", "error: message too big", "blocked: max event size is 65536"] {
            assert!(is_size_reason(m), "{m}");
        }
        for m in [
            "error: database is locked",
            "error: query took too long",
            "error: result set too large",
            "invalid: tag value too long",
            "error: too many subscriptions, max size 20",
            "invalid: bad signature",
            "rate-limited: message too large a burst",
            "duplicate: event too large",
            "",
        ] {
            assert!(!is_size_reason(m), "{m}");
        }
        // a text that does not name the size keeps its class
        let r = crate::relay_refusal::classify("error: query took too long");
        assert_eq!(r.class, crate::relay_refusal::RefusalClass::Transient);
        assert_eq!(r.shape, "error");
    }

    #[test]
    fn one_death_on_a_large_frame_is_an_accident_two_are_a_cap() {
        let url = "ws://strikes.test";
        assert!(!record_closed_at(url, 60_000, 1_000), "the first death");
        assert!(cap(url).is_none());
        assert!(record_closed_at(url, 50_000, 1_100), "the second, within the window");
        assert_eq!(cap(url), Some(RelayCap { bytes: 49_999, source: CapSource::Closed }));
        let far = "ws://strikes-far.test";
        assert!(!record_closed_at(far, 60_000, 1_000));
        assert!(!record_closed_at(far, 60_000, 1_000 + STRIKE_WINDOW_SECS + 1), "too far apart");
        let healed = "ws://strikes-healed.test";
        assert!(!record_closed_at(healed, 60_000, 1_000));
        record_landed(healed, 60_000);
        assert!(!record_closed_at(healed, 60_000, 1_010), "a landing in between starts over");
    }

    #[test]
    fn a_failed_nip11_read_is_asked_again_after_its_backoff() {
        let url = "ws://nip11-retry.test";
        assert!(claim_nip11_at(url, 1_000));
        assert!(!claim_nip11_at(url, 1_000), "in flight");
        nip11_failed_at(url, 1_000);
        assert!(!claim_nip11_at(url, 1_059), "inside the backoff");
        assert!(claim_nip11_at(url, 1_060));
        nip11_failed_at(url, 1_060);
        assert!(!claim_nip11_at(url, 1_179), "the backoff doubled");
        assert!(claim_nip11_at(url, 1_180));
        record_nip11(url, Some(65_536), None);
        assert!(!claim_nip11_at(url, 99_999), "read once, never again");
    }

    #[test]
    fn a_landing_after_the_miss_still_flags_the_frame_once() {
        let m = SizeMisses::default();
        let id = [7u8; 32];
        m.note(id, LARGE_FRAME, "ws://a.test", Outcome::TooLarge);
        assert_eq!(m.view().total, 0, "nothing took it yet");
        m.note(id, LARGE_FRAME, "ws://b.test", Outcome::Landed);
        m.note(id, LARGE_FRAME, "ws://c.test", Outcome::Landed);
        let v = m.view();
        assert_eq!(v.total, 1);
        assert_eq!(v.recent.len(), 1, "{v:?}");
        assert_eq!(v.recent[0].landed.len(), 2);
        assert_eq!(v.per_relay.get("ws://a.test"), Some(&1));
        m.note([8u8; 32], LARGE_FRAME - 1, "ws://a.test", Outcome::TooLarge);
        assert_eq!(m.view().total, 1, "a small frame is not tracked");
    }

    #[test]
    fn an_incredible_claim_is_ignored() {
        record_nip11("ws://tiny.test", Some(10), None);
        assert!(cap("ws://tiny.test").is_none());
        record_too_large("ws://tiny2.test", 100);
        assert!(cap("ws://tiny2.test").is_none());
    }
}
