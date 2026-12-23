// SPDX-License-Identifier: GPL-3.0-or-later

//! The diplomacy lane: sealed kind-448 events to and from partner DAOs.
//! Nothing in the product uses it yet.
//!
//! It opens its own sockets, on circuits of their own per partner and
//! direction ([`Dialer::isolated`]), with a fresh key for every event and
//! subscription. Which relay may be dialed, and how, is the pool's rule
//! (`docs_archive/transport/relay_pool.md` §3): the gate is not optional here.
//!
//! The lane never sees plaintext. Anyone can write to a tag, so an event
//! carries a proof that its author knows the mailbox's secret. Without one it
//! is dropped and costs the partner nothing but its place in the stream; with
//! one it is read at that partner's own pace. Opening it is the caller's, and
//! must not run on the engine's actor.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nostr::{Alphabet, Event, EventBuilder, EventId, Filter, Keys, Kind, SingleLetterTag, Tag, Timestamp};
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
/// The proof behind it.
const PROOF_LEN: usize = 32;
/// How long a relay is asked to keep an event.
pub const EXPIRY_SECS: u64 = 14 * 86_400;
/// How far two clocks may be apart (`molt_daokey::seal::SKEW_SECS`).
pub const SKEW_SECS: u64 = 3_600;
/// The most relays of one partner.
pub const MAX_RELAYS: usize = 4;

/// Events and bytes one partner's subscription holds in RAM.
const QUEUE_EVENTS: usize = 16;
const QUEUE_BYTES: usize = 1024 * 1024;
/// The most events of one sending: `molt_daokey::seal::MAX_PARTS`.
pub const MAX_EVENTS: usize = 8;
/// Ids of proven events kept, so a relay repeating one costs no pace.
const SEEN: usize = 1024;
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_LAST: Duration = Duration::from_secs(300);

/// A rate of events.
#[derive(Debug, Clone, Copy)]
pub struct Rate {
    /// Events read at once after a quiet time.
    pub burst: u32,
    /// The time per event after that.
    pub every: Duration,
}

/// How fast one partner's tag is read. More waits on the relay's side of the
/// socket.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Events with a proof.
    pub partner: Rate,
    /// Everything else, read only to be dropped. Above this rate the
    /// partner's mail behind it is late, or left out by the relay until the
    /// partner sends it again.
    pub strangers: Rate,
    /// How often a quiet listener looks for a day change.
    pub tick: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            partner: Rate { burst: 128, every: Duration::from_millis(125) },
            strangers: Rate { burst: 5_000, every: Duration::from_millis(1) },
            tick: Duration::from_secs(30),
        }
    }
}

/// The tags to listen on for mail since the first time, at the second (unix
/// seconds), oldest first: `molt_daokey::seal::Mailbox::tags`.
pub type Tags = Arc<dyn Fn(u64, u64) -> Vec<[u8; 32]> + Send + Sync>;

/// The proof for tag, author key and sealed event: `Mailbox::prove`.
pub type Prove = dyn Fn(&[u8; 32], &[u8; 32], &[u8]) -> Option<[u8; 32]> + Send + Sync;
/// Whether a proof holds for them: `Mailbox::proves`.
pub type Proves = Arc<dyn Fn(&[u8; 32], &[u8; 32], &[u8], &[u8; 32]) -> bool + Send + Sync>;

/// A partner as the lane knows it. Making one dials nothing.
#[derive(Debug, Clone)]
pub struct Partner {
    /// Our own name for it; no relay sees it.
    pub id: String,
    /// Its relays, at most [`MAX_RELAYS`].
    pub relays: Vec<String>,
}

/// A sealed event of the right shape, from somebody who knows the mailbox.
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
    /// each to at least one relay. One sending is 1 to [`MAX_EVENTS`] events.
    pub async fn send(
        &self,
        partner: &Partner,
        tag: &[u8; 32],
        now: u64,
        events: &[Vec<u8>],
        prove: &Prove,
    ) -> Result<(), NetError> {
        few_relays(partner)?;
        if !(1..=MAX_EVENTS).contains(&events.len()) {
            return Err(NetError::Framing(format!("a sending has 1 to {MAX_EVENTS} events")));
        }
        let events = events.iter().map(|e| event(tag, now, e, prove)).collect::<Result<Vec<_>, _>>()?;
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
    pub fn listen(
        &self,
        partner: Partner,
        tags: Tags,
        proves: Proves,
        since: u64,
        out: mpsc::Sender<Mail>,
    ) -> Result<Listener, NetError> {
        few_relays(&partner)?;
        let read_to = Arc::new(AtomicU64::new(since));
        let task = tokio::spawn(run(self.clone(), partner, (tags, proves), read_to.clone(), out));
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

fn event(tag: &[u8; 32], now: u64, sealed: &[u8], prove: &Prove) -> Result<Event, NetError> {
    if !EVENT_LEN.contains(&sealed.len()) {
        return Err(NetError::Framing("sealed event size".into()));
    }
    let h = Tag::parse(["h", hex::encode(tag).as_str()]).map_err(|e| NetError::Framing(format!("h tag: {e}")))?;
    let keys = Keys::generate();
    let proof = prove(tag, keys.public_key().as_bytes(), sealed).ok_or_else(|| NetError::Crypto("no proof".into()))?;
    EventBuilder::new(Kind::Custom(KIND_DIPLOMACY), encode_base64(&[sealed, &proof].concat()))
        .tag(h)
        .tag(Tag::expiration(Timestamp::from_secs(now.saturating_add(EXPIRY_SECS))))
        .custom_created_at(Timestamp::from_secs(now))
        .sign_with_keys(&keys)
        .map_err(|e| NetError::Crypto(format!("signing the event: {e}")))
}

/// The tag and the sealed bytes, if the event has the one shape [`event`]
/// makes and its proof holds. Length before decoding.
fn sealed_of(event: &Event, tags: &[[u8; 32]], proves: &Proves, now: u64) -> Option<([u8; 32], Vec<u8>)> {
    let raw: Vec<Vec<String>> = event.tags.iter().take(3).map(|t| t.as_slice().to_vec()).collect();
    let (h, expiration) = parse_445_tags(&raw).ok()?;
    // a relay may keep an event for longer; the clocks may be apart either way
    let created = event.created_at.as_secs();
    let expires = expiration?;
    if expires.saturating_add(SKEW_SECS) <= now || created > now.saturating_add(SKEW_SECS) || created.checked_add(EXPIRY_SECS)? != expires {
        return None;
    }
    let tag = tags.iter().find(|t| hex::encode(t) == h)?;
    if !EVENT_LEN.iter().any(|n| (n + PROOF_LEN).div_ceil(3) * 4 == event.content.len()) {
        return None;
    }
    let mut sealed = decode_base64(&event.content).ok()?;
    let proof = <[u8; PROOF_LEN]>::try_from(sealed.split_off(sealed.len().checked_sub(PROOF_LEN)?)).ok()?;
    let holds = EVENT_LEN.contains(&sealed.len()) && proves(tag, event.pubkey.as_bytes(), &sealed, &proof);
    holds.then_some((*tag, sealed))
}

/// A running listener; dropping it closes its sockets.
#[derive(Debug)]
pub struct Listener {
    task: tokio::task::JoinHandle<()>,
    read_to: Arc<AtomicU64>,
}

impl Listener {
    /// Everything the partner's relays had until then was handed out: `since`
    /// for the next listener, once the caller has stored it. It stands still
    /// while one of them is out of reach or the newest tag has no subscription.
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
    rate: Rate,
}

impl Pace {
    fn new(rate: Rate) -> Self {
        Self { due: Instant::now(), rate }
    }

    async fn take(&mut self) {
        let now = Instant::now();
        self.due = self.due.max(now) + self.rate.every;
        let over = self.due.duration_since(now).saturating_sub(self.rate.every * self.rate.burst);
        tokio::time::sleep(over).await;
    }
}

async fn run(
    lane: DipLane,
    partner: Partner,
    (tags, proves): (Tags, Proves),
    read_to: Arc<AtomicU64>,
    out: mpsc::Sender<Mail>,
) {
    let (mut pace, mut strangers) = (Pace::new(lane.limits.partner), Pace::new(lane.limits.strangers));
    let mut seen: VecDeque<EventId> = VecDeque::new();
    let mut retry = RETRY_FIRST;
    let mut retry_at = Instant::now();
    let mut live: Option<(Subscription, Vec<[u8; 32]>)> = None;
    loop {
        let now = now_secs();
        let want = tags(read_to.load(Ordering::SeqCst), now);
        let newest = want.last().copied();
        let stale = live.as_ref().map_or(true, |(_, have)| have.last() != newest.as_ref());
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
                let mail = sealed_of(&event, have, &proves, now_secs()).filter(|_| !seen.contains(&event.id));
                let Some((tag, sealed)) = mail else {
                    strangers.take().await;
                    continue;
                };
                if seen.len() >= SEEN {
                    seen.pop_front();
                }
                seen.push_back(event.id);
                pace.take().await;
                if out.send(Mail { partner: partner.id.clone(), tag, event: sealed }).await.is_err() {
                    return;
                }
            }
            None if asked.elapsed() < lane.limits.tick => {
                // every relay was given up: place it anew
                live = None;
                retry_at = Instant::now() + retry;
                retry = (retry * 2).min(RETRY_LAST);
            }
            None => {
                // without the newest tag's mail nothing was read to now
                if sub.read_whole() && have.last() == newest.as_ref() {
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
        let mut pace = Pace::new(Rate { burst: 5, every: Duration::from_secs(1) });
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
        let prove = |_: &[u8; 32], author: &[u8; 32], _: &[u8]| Some(*author);
        let proves: Proves = Arc::new(|_, author, _, proof| author == proof);
        let good = event(&tag, now, &sealed, &prove).expect("event");
        assert_eq!(sealed_of(&good, &[tag], &proves, now), Some((tag, sealed.clone())));
        assert!(sealed_of(&good, &[[8; 32]], &proves, now).is_none(), "not asked for");
        let nobody: Proves = Arc::new(|_, _, _, _| false);
        assert!(sealed_of(&good, &[tag], &nobody, now).is_none(), "no proof");
        assert!(event(&tag, now, &sealed[1..], &prove).is_err());
        assert!(event(&tag, now, &sealed, &|_, _, _| None).is_err());

        // from here on every proof holds: only the shape is judged
        let proves: Proves = Arc::new(|_, _, _, _| true);
        let sealed = vec![1; EVENT_LEN[0] + PROOF_LEN];

        let h = hex::encode(tag);
        let expiry = (now + EXPIRY_SECS).to_string();
        let made = |tags: &[&[&str]], content: String| {
            let tags = tags.iter().map(|t| Tag::parse(t.iter().copied()).expect("tag"));
            EventBuilder::new(Kind::Custom(KIND_DIPLOMACY), content)
                .custom_created_at(Timestamp::from_secs(now))
                .tags(tags)
                .sign_with_keys(&Keys::generate())
                .expect("sign")
        };
        let body = encode_base64(&sealed);
        let refused = [
            ("wrong lifetime", made(&[&["h", &h], &["expiration", &(now + EXPIRY_SECS + 1).to_string()]], body.clone())),
            ("no expiration", made(&[&["h", &h]], body.clone())),
            ("two h", made(&[&["h", &h], &["h", &h], &["expiration", &expiry]], body.clone())),
            ("a third tag", made(&[&["h", &h], &["expiration", &expiry], &["p", &h]], body.clone())),
            ("upper case", made(&[&["h", &h.to_uppercase()], &["expiration", &expiry]], body.clone())),
            ("a byte less", made(&[&["h", &h], &["expiration", &expiry]], encode_base64(&sealed[1..]))),
            ("four more characters", made(&[&["h", &h], &["expiration", &expiry]], format!("{body}AAAA"))),
            ("no base64", made(&[&["h", &h], &["expiration", &expiry]], "!".repeat(body.len()))),
            ("nothing", made(&[&["h", &h], &["expiration", &expiry]], String::new())),
        ];
        for (what, e) in &refused {
            assert!(sealed_of(e, &[tag], &proves, now).is_none(), "{what}");
        }
        let plain = made(&[&["h", &h], &["expiration", &expiry]], body);
        assert!(sealed_of(&plain, &[tag], &proves, now).is_some());
        assert!(sealed_of(&good, &[tag], &proves, now + EXPIRY_SECS + SKEW_SECS - 1).is_some());
        assert!(sealed_of(&good, &[tag], &proves, now + EXPIRY_SECS + SKEW_SECS).is_none());
        assert!(sealed_of(&good, &[tag], &proves, now - SKEW_SECS).is_some());
        assert!(sealed_of(&good, &[tag], &proves, now - SKEW_SECS - 1).is_none());
    }
}
