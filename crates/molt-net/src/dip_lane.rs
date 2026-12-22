// SPDX-License-Identifier: GPL-3.0-or-later

//! The diplomacy lane: sealed kind-448 events to and from partner DAOs.
//! Nothing in the product uses it yet.
//!
//! It opens its own sockets, on circuits of their own per partner and
//! direction ([`Dialer::isolated`]), with a fresh key for every event and
//! subscription. Which relay may be dialed, and how, is the pool's rule
//! (`docs_archive/transport/relay_pool.md` §3): the gate is not optional here.
//!
//! The lane never sees plaintext. Anyone can write to a tag, so each partner
//! has its own subscription, queue and pace: what floods one tag waits there.
//! An event has the one allowed shape and size before it is decoded; opening
//! it is the caller's, and must not run on the engine's actor.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nostr::{Alphabet, Event, EventBuilder, Filter, Keys, Kind, SingleLetterTag, Tag, Timestamp};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::dial::{Dialer, RelayGate};
use crate::envelope::{decode_base64, encode_base64, parse_445_tags};
use crate::kinds::KIND_DIPLOMACY;
use crate::relay_runtime::{PublishPool, RelayRuntime, Subscription};
use crate::ritual_net::now_secs;
use crate::timeouts::RelayTimeouts;
use crate::NetError;

/// The only lengths a sealed event has (`molt_daokey::seal::EVENT_LEN`).
pub const EVENT_LEN: [usize; 3] = [4_145, 16_433, 41_009];
/// How long a relay is asked to keep an event.
pub const EXPIRY_SECS: u64 = 14 * 86_400;
/// The most relays of one partner.
pub const MAX_RELAYS: usize = 4;

/// Events and bytes one partner's subscription holds in RAM.
const QUEUE_EVENTS: usize = 16;
const QUEUE_BYTES: usize = 1024 * 1024;
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_LAST: Duration = Duration::from_secs(300);

/// How fast one partner's tag is read. More is not dropped: it waits on the
/// relay's side of the socket.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Events read at once after a quiet time.
    pub burst: u32,
    /// The time per event after that.
    pub every: Duration,
    /// How often a quiet listener looks for a day change.
    pub tick: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self { burst: 128, every: Duration::from_millis(125), tick: Duration::from_secs(30) }
    }
}

/// The tags to listen on for mail since the first time, at the second (unix
/// seconds), oldest first: `molt_daokey::seal::Mailbox::tags`.
pub type Tags = Arc<dyn Fn(u64, u64) -> Vec<[u8; 32]> + Send + Sync>;

/// A partner as the lane knows it. Making one dials nothing.
#[derive(Debug, Clone)]
pub struct Partner {
    /// Our own name for it; no relay sees it.
    pub id: String,
    /// Its relays, at most [`MAX_RELAYS`].
    pub relays: Vec<String>,
}

/// A sealed event of the right shape, from anybody.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    /// The partner whose tag it came under.
    pub partner: String,
    /// That tag.
    pub tag: [u8; 32],
    /// The sealed event, one of [`EVENT_LEN`].
    pub event: Vec<u8>,
}

/// The lane of one republic.
#[derive(Debug, Clone)]
pub struct DipLane {
    dialer: Dialer,
    timeouts: RelayTimeouts,
    limits: Limits,
}

impl DipLane {
    /// Under the engine's relay consent. Dials nothing.
    #[must_use]
    pub fn new(dialer: Dialer, gate: RelayGate) -> Self {
        Self { dialer: dialer.with_gate(gate), timeouts: RelayTimeouts::configured(), limits: Limits::default() }
    }

    /// Other limits (tests).
    #[must_use]
    pub fn with_limits(self, limits: Limits) -> Self {
        Self { limits, ..self }
    }

    /// Other deadlines (tests).
    #[must_use]
    pub fn with_timeouts(self, timeouts: RelayTimeouts) -> Self {
        Self { timeouts, ..self }
    }

    // apart, or a relay links our mailbox with the partner's
    fn dialer_for(&self, direction: &str, partner: &Partner) -> Dialer {
        self.dialer.isolated(&format!("diplomacy-{direction}:{}", partner.id))
    }

    /// Publishes sealed events under the partner's `tag` of `now`, in order,
    /// each to at least one relay.
    pub async fn send(&self, partner: &Partner, tag: &[u8; 32], now: u64, events: &[Vec<u8>]) -> Result<(), NetError> {
        few_relays(partner)?;
        let events = events.iter().map(|e| event(tag, now, e)).collect::<Result<Vec<_>, _>>()?;
        let pool = PublishPool::new(self.dialer_for("out", partner), partner.relays.clone()).with_timeouts(self.timeouts);
        for e in &events {
            pool.publish(e).await?;
        }
        Ok(())
    }

    /// Listens for one partner until the [`Listener`] is dropped, waiting for
    /// the relays' consent where it is missing. `since`: everything before is
    /// already stored. All partners may share `out`; each has at most one
    /// event waiting for it.
    pub fn listen(&self, partner: Partner, tags: Tags, since: u64, out: mpsc::Sender<Mail>) -> Result<Listener, NetError> {
        few_relays(&partner)?;
        let read_to = Arc::new(AtomicU64::new(since));
        let task = tokio::spawn(run(self.clone(), partner, tags, read_to.clone(), out));
        Ok(Listener { task, read_to })
    }

    async fn subscribe(&self, partner: &Partner, tags: &[[u8; 32]]) -> Result<Subscription, NetError> {
        let filter = Filter::new()
            .kind(Kind::Custom(KIND_DIPLOMACY))
            .custom_tags(SingleLetterTag::lowercase(Alphabet::H), tags.iter().map(hex::encode));
        RelayRuntime::new(self.dialer_for("in", partner), partner.relays.clone())
            .with_auth_keys(Some(Keys::generate()))
            .with_timeouts(self.timeouts)
            .with_channel_capacity(QUEUE_EVENTS)
            .with_fan_in_bytes(QUEUE_BYTES)
            .subscribe(filter)
            .await
    }
}

fn few_relays(partner: &Partner) -> Result<(), NetError> {
    if (1..=MAX_RELAYS).contains(&partner.relays.len()) {
        Ok(())
    } else {
        Err(NetError::Framing(format!("a partner has 1 to {MAX_RELAYS} relays")))
    }
}

fn event(tag: &[u8; 32], now: u64, sealed: &[u8]) -> Result<Event, NetError> {
    if !EVENT_LEN.contains(&sealed.len()) {
        return Err(NetError::Framing("sealed event size".into()));
    }
    let h = Tag::parse(["h", hex::encode(tag).as_str()]).map_err(|e| NetError::Framing(format!("h tag: {e}")))?;
    EventBuilder::new(Kind::Custom(KIND_DIPLOMACY), encode_base64(sealed))
        .tag(h)
        .tag(Tag::expiration(Timestamp::from_secs(now.saturating_add(EXPIRY_SECS))))
        .custom_created_at(Timestamp::from_secs(now))
        .sign_with_keys(&Keys::generate())
        .map_err(|e| NetError::Crypto(format!("signing the event: {e}")))
}

/// The tag and the sealed bytes, if the event has the one shape [`event`]
/// makes. Length before decoding.
fn sealed_of(event: &Event, tags: &[[u8; 32]]) -> Option<([u8; 32], Vec<u8>)> {
    let raw: Vec<Vec<String>> = event.tags.iter().take(3).map(|t| t.as_slice().to_vec()).collect();
    let (h, expiration) = parse_445_tags(&raw).ok()?;
    expiration?;
    let tag = tags.iter().find(|t| hex::encode(t) == h)?;
    if !EVENT_LEN.iter().any(|n| n.div_ceil(3) * 4 == event.content.len()) {
        return None;
    }
    let sealed = decode_base64(&event.content).ok()?;
    EVENT_LEN.contains(&sealed.len()).then_some((*tag, sealed))
}

/// A running listener; dropping it closes its sockets.
#[derive(Debug)]
pub struct Listener {
    task: tokio::task::JoinHandle<()>,
    read_to: Arc<AtomicU64>,
}

impl Listener {
    /// Everything a relay had until then was handed out: `since` for the next
    /// listener, once the caller has stored it.
    #[must_use]
    pub fn read_to(&self) -> u64 {
        self.read_to.load(Ordering::SeqCst)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Pace {
    due: Instant,
    limits: Limits,
}

impl Pace {
    fn new(limits: Limits) -> Self {
        Self { due: Instant::now(), limits }
    }

    async fn take(&mut self) {
        let now = Instant::now();
        self.due = self.due.max(now) + self.limits.every;
        let over = self.due.duration_since(now).saturating_sub(self.limits.every * self.limits.burst);
        tokio::time::sleep(over).await;
    }
}

async fn run(lane: DipLane, partner: Partner, tags: Tags, read_to: Arc<AtomicU64>, out: mpsc::Sender<Mail>) {
    let mut pace = Pace::new(lane.limits);
    let mut retry = RETRY_FIRST;
    let mut retry_at = Instant::now();
    let mut live: Option<(Subscription, Vec<[u8; 32]>)> = None;
    loop {
        let now = now_secs();
        let want = tags(read_to.load(Ordering::SeqCst), now);
        let stale = live.as_ref().map_or(true, |(_, have)| have.last() != want.last());
        if stale && Instant::now() >= retry_at {
            match lane.subscribe(&partner, &want).await {
                // what the old one had queued is still on the relay
                Ok(sub) => {
                    live = Some((sub, want));
                    retry = RETRY_FIRST;
                }
                Err(NetError::Withdrawn) if live.is_none() => {
                    if !lane.dialer.until_any_allowed(&partner.relays).await {
                        return;
                    }
                    continue;
                }
                Err(e) => {
                    tracing::debug!(retry_in_s = retry.as_secs(), error = %e, "diplomacy listener not placed");
                    retry_at = Instant::now() + retry;
                    retry = (retry * 2).min(RETRY_LAST);
                }
            }
        }
        let Some((sub, have)) = live.as_mut() else {
            tokio::time::sleep_until(retry_at).await;
            continue;
        };
        let asked = Instant::now();
        match sub.recv(lane.limits.tick).await {
            Some(event) => {
                // also for what is thrown away: it was verified
                pace.take().await;
                if let Some((tag, event)) = sealed_of(&event, have) {
                    if out.send(Mail { partner: partner.id.clone(), tag, event }).await.is_err() {
                        return;
                    }
                }
            }
            None if asked.elapsed() < lane.limits.tick => {
                // every relay was given up: place it anew
                live = None;
                retry_at = Instant::now() + retry;
                retry = (retry * 2).min(RETRY_LAST);
            }
            None => {
                if sub.replayed() && !sub.replaying() && sub.deaf().await.is_none() {
                    read_to.fetch_max(now, Ordering::SeqCst);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_tag_is_read_at_its_pace_after_a_burst() {
        let limits = Limits { burst: 5, every: Duration::from_secs(1), ..Limits::default() };
        let mut pace = Pace::new(limits);
        let start = Instant::now();
        for _ in 0..5 {
            pace.take().await;
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
        for _ in 0..10 {
            pace.take().await;
        }
        assert_eq!(start.elapsed(), Duration::from_secs(10));
        // a long quiet earns one burst, not more
        tokio::time::sleep(Duration::from_secs(1_000)).await;
        let start = Instant::now();
        for _ in 0..6 {
            pace.take().await;
        }
        assert_eq!(start.elapsed(), Duration::from_secs(1));
    }

    #[test]
    fn only_the_one_shape_is_read() {
        let (tag, now) = ([0xab; 32], 1_800_000_000);
        let sealed = vec![1; EVENT_LEN[0]];
        let good = event(&tag, now, &sealed).expect("event");
        assert_eq!(sealed_of(&good, &[tag]), Some((tag, sealed.clone())));
        assert_eq!(sealed_of(&good, &[[8; 32]]), None, "not asked for");
        assert!(event(&tag, now, &sealed[1..]).is_err());

        let h = hex::encode(tag);
        let made = |tags: &[&[&str]], content: String| {
            let tags = tags.iter().map(|t| Tag::parse(t.iter().copied()).expect("tag"));
            EventBuilder::new(Kind::Custom(KIND_DIPLOMACY), content).tags(tags).sign_with_keys(&Keys::generate()).expect("sign")
        };
        let body = encode_base64(&sealed);
        let refused = [
            ("no expiration", made(&[&["h", &h]], body.clone())),
            ("two h", made(&[&["h", &h], &["h", &h], &["expiration", "9"]], body.clone())),
            ("a third tag", made(&[&["h", &h], &["expiration", "9"], &["p", &h]], body.clone())),
            ("upper case", made(&[&["h", &h.to_uppercase()], &["expiration", "9"]], body.clone())),
            ("a byte less", made(&[&["h", &h], &["expiration", "9"]], encode_base64(&sealed[1..]))),
            ("four more characters", made(&[&["h", &h], &["expiration", "9"]], format!("{body}AAAA"))),
            ("no base64", made(&[&["h", &h], &["expiration", "9"]], "!".repeat(body.len()))),
            ("nothing", made(&[&["h", &h], &["expiration", "9"]], String::new())),
        ];
        for (what, e) in &refused {
            assert!(sealed_of(e, &[tag]).is_none(), "{what}");
        }
        let plain = made(&[&["h", &h], &["expiration", "9"]], body);
        assert!(sealed_of(&plain, &[tag]).is_some());
    }
}
