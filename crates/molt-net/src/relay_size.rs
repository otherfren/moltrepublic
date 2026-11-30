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
    /// The relay refused a frame for its size (or closed on it).
    Refused,
}

impl CapSource {
    /// `nip11` or `refused`.
    pub fn as_str(self) -> &'static str {
        match self {
            CapSource::Nip11 => "nip11",
            CapSource::Refused => "refused",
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

#[derive(Default)]
struct Known {
    nip11: Option<u64>,
    /// Smallest message refused for its size.
    refused: Option<u64>,
    landed: u64,
    nip11_asked: bool,
}

impl Known {
    fn cap(&self) -> Option<RelayCap> {
        // a bound the relay's own landings disprove does not stand
        let nip11 = self.nip11.filter(|c| *c >= self.landed).map(|bytes| RelayCap { bytes, source: CapSource::Nip11 });
        let refused = self
            .refused
            .filter(|r| *r > self.landed)
            .map(|r| RelayCap { bytes: r.saturating_sub(1), source: CapSource::Refused });
        match (nip11, refused) {
            (Some(a), Some(b)) => Some(if b.bytes < a.bytes { b } else { a }),
            (a, b) => a.or(b),
        }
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

/// Does a relay's text (an `OK false` reason or a NOTICE) say the event
/// was too large? strfry: `invalid: event too large: N`; nostr-rs-relay:
/// `event exceeded max size`, `message too large (N > M)`.
pub fn is_size_reason(text: &str) -> bool {
    const SIZE: &[&str] = &["too large", "too big", "too long", "exceeded max size", "max size", "maximum size", "size limit", "exceeds the maximum"];
    let t = text.to_ascii_lowercase();
    if t.starts_with("rate-limited:") || t.starts_with("duplicate:") || t.starts_with("auth-required:") {
        return false;
    }
    SIZE.iter().any(|s| t.contains(s))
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
        k.nip11_asked = true;
        k.nip11 = cap;
    });
}

/// `true` once: the caller asks the relay's NIP-11 document now.
pub(crate) fn claim_nip11(url: &str) -> bool {
    with(url, |k| !std::mem::replace(&mut k.nip11_asked, true)).unwrap_or(false)
}

/// The relay took a message of `wire` bytes.
pub fn record_landed(url: &str, wire: u64) {
    with(url, |k| {
        k.landed = k.landed.max(wire);
        if k.refused.is_some_and(|r| r <= wire) {
            k.refused = None;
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
        for m in ["error: database is locked", "invalid: bad signature", "rate-limited: too long a burst", "duplicate: too large", ""] {
            assert!(!is_size_reason(m), "{m}");
        }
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
