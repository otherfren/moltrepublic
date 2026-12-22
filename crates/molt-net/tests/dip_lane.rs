// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! The diplomacy lane against the local relay: what it dials, what a relay
//! sees, and that a flooded tag holds up nobody else.

mod common;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::proxy::Counting;
use molt_daokey::rand_core::{CryptoRng, Error, RngCore};
use molt_daokey::seal::{self, Assembly, InboxSecret, Mailbox};
use molt_net::dial::{Dialer, RelayGateKeeper};
use molt_net::dip_lane::{DipLane, Limits, Listener, Mail, Partner, Tags, EVENT_LEN};
use molt_net::kinds::KIND_DIPLOMACY;
use molt_net::relay_runtime::RelayRuntime;
use molt_net::ritual_net::{GroupChannel, GroupRecv};
use molt_net::NetError;
use nostr::{Filter, Kind};
use nostr_relay_builder::builder::{RateLimit, RelayBuilder};
use nostr_relay_builder::LocalRelay;
use tokio::sync::mpsc;

const BOUND: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(500);

struct OsRng;

impl RngCore for OsRng {
    fn next_u32(&mut self) -> u32 {
        unreachable!()
    }
    fn next_u64(&mut self) -> u64 {
        unreachable!()
    }
    fn fill_bytes(&mut self, dst: &mut [u8]) {
        getrandom::getrandom(dst).expect("random");
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Error> {
        self.fill_bytes(dst);
        Ok(())
    }
}

impl CryptoRng for OsRng {}

fn now() -> u64 {
    nostr::Timestamp::now().as_secs()
}

/// A relay without a rate limit, behind a proxy that counts sockets.
async fn relay() -> (LocalRelay, Counting) {
    let relay = LocalRelay::new(
        RelayBuilder::default().rate_limit(RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 }),
    );
    relay.run().await.expect("relay");
    let url = relay.url().await.to_string();
    let proxy = Counting::run(url.trim_start_matches("ws://").trim_end_matches('/').to_string()).await;
    (relay, proxy)
}

fn quick() -> Limits {
    Limits { burst: 5, every: Duration::from_millis(100), tick: Duration::from_millis(100) }
}

fn lane(keeper: &RelayGateKeeper) -> DipLane {
    DipLane::new(Dialer::direct(), keeper.gate()).with_limits(quick())
}

fn partner(id: &str, proxy: &Counting) -> Partner {
    Partner { id: id.into(), relays: vec![proxy.url()] }
}

fn mailbox(n: u8) -> Arc<Mailbox> {
    Arc::new(Mailbox::new(&[n; 32]))
}

fn tags(m: &Arc<Mailbox>) -> Tags {
    let m = m.clone();
    Arc::new(move |since, now| m.tags(since, now))
}

fn listen(lane: &DipLane, p: &Partner, m: &Arc<Mailbox>, out: &mpsc::Sender<Mail>) -> Listener {
    lane.listen(p.clone(), tags(m), now(), out.clone()).expect("listener")
}

async fn next(rx: &mut mpsc::Receiver<Mail>) -> Mail {
    tokio::time::timeout(BOUND, rx.recv()).await.expect("mail in time").expect("open")
}

fn junk(n: u8) -> Vec<u8> {
    vec![n; EVENT_LEN[0]]
}

#[test]
fn the_sizes_and_the_expiry_are_the_envelopes() {
    assert_eq!(EVENT_LEN, seal::EVENT_LEN);
    assert_eq!(molt_net::dip_lane::EXPIRY_SECS, seal::EXPIRY_SECS);
}

#[tokio::test]
async fn an_envelope_of_eight_parts_crosses_the_relay() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    let (tx, mut rx) = mpsc::channel(1);
    let _listener = listen(&lane, &p, &m, &tx);

    let inbox = InboxSecret::new(1, &[4; 32]);
    let envelope = vec![5; seal::MAX_ENVELOPE];
    let at = now();
    let events = seal::seal(inbox.public(), &m.tag(at), &envelope, &mut OsRng).expect("seal");
    lane.send(&p, &m.tag(at), at, &events).await.expect("send");

    let mut assembly = Assembly::default();
    let mut whole = None;
    while whole.is_none() {
        let mail = next(&mut rx).await;
        assert_eq!(mail.partner, "a");
        let part = seal::open(std::slice::from_ref(&inbox), &mail.tag, &mail.event).expect("open");
        whole = assembly.add(part, at).expect("part");
    }
    assert_eq!(whole, Some(envelope));
}

#[tokio::test]
async fn an_import_dials_nothing() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    let (tx, mut rx) = mpsc::channel(1);
    let _listener = listen(&lane, &p, &m, &tx);
    let at = now();
    let sent = lane.send(&p, &m.tag(at), at, &[junk(1)]).await;
    assert!(sent.is_err(), "sent to an unconfirmed relay");
    tokio::time::sleep(QUIET).await;
    assert_eq!(proxy.accepts(), 0, "an unconfirmed relay was dialed");

    // the user's confirmation starts it, and its withdrawal ends it
    keeper.set(&[proxy.url()]);
    proxy.wait_accepts(1).await;
    lane.send(&p, &m.tag(at), at, &[junk(1)]).await.expect("send");
    assert_eq!(next(&mut rx).await.event, junk(1));
    keeper.set(&[]);
    proxy.wait_closes(2).await;
    let before = proxy.accepts();
    tokio::time::sleep(QUIET).await;
    assert_eq!(proxy.accepts(), before, "a withdrawn relay was dialed");
}

#[tokio::test]
async fn a_partner_has_one_to_four_relays() {
    let lane = lane(&RelayGateKeeper::default());
    let (tx, _rx) = mpsc::channel(1);
    for n in [0, 5] {
        let p = Partner { id: "a".into(), relays: (0..n).map(|i| format!("wss://{i}.example.test")).collect() };
        assert!(matches!(lane.listen(p.clone(), tags(&mailbox(1)), 0, tx.clone()), Err(NetError::Framing(_))));
        assert!(matches!(lane.send(&p, &[1; 32], 0, &[]).await, Err(NetError::Framing(_))));
    }
}

#[tokio::test]
async fn the_lane_shares_no_socket_with_the_group() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let group = GroupChannel::new(Dialer::direct().with_gate(keeper.gate()), vec![proxy.url()], [9; 32]);
    let _sub = group.subscribe().await.expect("group");
    group.publish_frame(&[8; 32], b"frame").await.expect("frame");
    assert_eq!(proxy.accepts(), 2);

    let (lane, m) = (lane(&keeper), [mailbox(1), mailbox(2)]);
    let (tx, mut rx) = mpsc::channel(1);
    let ps = [partner("a", &proxy), partner("b", &proxy)];
    let _listeners = [listen(&lane, &ps[0], &m[0], &tx), listen(&lane, &ps[1], &m[1], &tx)];
    proxy.wait_accepts(4).await;
    for (i, p) in ps.iter().enumerate() {
        let at = now();
        lane.send(p, &m[i].tag(at), at, &[junk(1), junk(2)]).await.expect("send");
        assert_eq!([next(&mut rx).await.partner, next(&mut rx).await.partner], [p.id.clone(), p.id.clone()]);
    }
    // per partner one socket to listen and one per sending
    assert_eq!(proxy.accepts(), 6);
}

#[tokio::test]
async fn a_relay_sees_kind_size_tag_and_time_only() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    let at = now();
    let inbox = InboxSecret::new(1, &[4; 32]);
    for len in [1, 5_000, 90_000] {
        let events = seal::seal(inbox.public(), &m.tag(at), &vec![5; len], &mut OsRng).expect("seal");
        lane.send(&p, &m.tag(at), at, &events).await.expect("send");
    }
    let seen = RelayRuntime::new(Dialer::direct(), vec![proxy.url()]);
    let mut seen = seen.subscribe(Filter::new().kind(Kind::Custom(KIND_DIPLOMACY))).await.expect("onlooker");
    let (mut authors, mut sizes) = (BTreeSet::new(), Vec::new());
    for _ in 0..5 {
        let e = seen.recv(BOUND).await.expect("event");
        let tags: Vec<_> = e.tags.iter().map(|t| t.as_slice().to_vec()).collect();
        let expiry = (at + seal::EXPIRY_SECS).to_string();
        assert_eq!(tags, [vec!["h".to_string(), hex::encode(m.tag(at))], vec!["expiration".to_string(), expiry]]);
        assert_eq!(e.created_at.as_secs(), at);
        authors.insert(e.pubkey);
        sizes.push(e.content.len());
    }
    assert_eq!(authors.len(), 5, "every event has a key of its own");
    sizes.sort_unstable();
    assert_eq!(sizes, [5_528, 21_912, 54_680, 54_680, 54_680]);
}

/// Writes to `tag` as a stranger would, without end.
fn flood(url: String, tag: [u8; 32]) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let keeper = RelayGateKeeper::default();
        keeper.set(std::slice::from_ref(&url));
        let lane = DipLane::new(Dialer::direct(), keeper.gate());
        let p = Partner { id: "stranger".into(), relays: vec![url] };
        loop {
            let events: Vec<_> = (0..20).map(junk).collect();
            let _ = lane.send(&p, &tag, now(), &events).await;
        }
    })
}

/// Aborts the flood with the test.
struct Flood(tokio::task::JoinHandle<()>);

impl Drop for Flood {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flood_on_one_tag_starves_no_other_partner() {
    let (relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, a, b) = (lane(&keeper), mailbox(1), mailbox(2));
    let _flood = Flood(flood(relay.url().await.to_string(), a.tag(now())));
    tokio::time::sleep(QUIET).await;
    // one shared, minimal queue
    let (tx, mut rx) = mpsc::channel(1);
    let (pa, pb) = (partner("a", &proxy), partner("b", &proxy));
    let _listeners = [listen(&lane, &pa, &a, &tx), listen(&lane, &pb, &b, &tx)];
    while next(&mut rx).await.partner != "a" {}

    let start = Instant::now();
    let mut flooded = 0;
    for n in 0..10 {
        let at = now();
        lane.send(&pb, &b.tag(at), at, &[junk(100 + n)]).await.expect("send");
        loop {
            let mail = next(&mut rx).await;
            if mail.partner == "b" {
                assert_eq!(mail.event, junk(100 + n));
                break;
            }
            flooded += 1;
        }
    }
    let took = start.elapsed();
    assert!(took < Duration::from_secs(10), "partner b waited {took:?}");
    // burst 5, then one in 100 ms
    let most = 6 + took.as_millis() / 100;
    assert!(flooded <= most, "{flooded} of the flood in {took:?}");
    assert!(flooded > 0, "the flood was on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flood_on_a_tag_holds_up_no_group_frame() {
    let (relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, a) = (lane(&keeper), mailbox(1));
    let _flood = Flood(flood(relay.url().await.to_string(), a.tag(now())));
    // nobody takes the mail: its queues are full
    let (tx, mut rx) = mpsc::channel(1);
    let _listener = listen(&lane, &partner("a", &proxy), &a, &tx);
    next(&mut rx).await;
    tokio::time::sleep(QUIET).await;

    let group = GroupChannel::new(Dialer::direct().with_gate(keeper.gate()), vec![proxy.url()], [9; 32]);
    let mut sub = group.subscribe().await.expect("group");
    let start = Instant::now();
    for n in 0..10u8 {
        group.publish_frame(&[8; 32], &[n]).await.expect("frame");
        let got = sub.recv(BOUND).await;
        assert!(matches!(got, GroupRecv::Frame { .. }), "frame {n}");
    }
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

#[tokio::test]
async fn the_day_change_loses_nothing() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    // the listener's clock: 90 minutes before midnight
    let midnight = 1_800_057_600;
    let clock = Arc::new(AtomicU64::new(midnight - 5_400));
    let listens: Tags = {
        let (m, clock) = (m.clone(), clock.clone());
        Arc::new(move |_, _| {
            let t = clock.load(Ordering::SeqCst);
            m.tags(t, t)
        })
    };
    let (tx, mut rx) = mpsc::channel(4);
    let _listener = lane.listen(p.clone(), listens, 0, tx).expect("listener");
    let old = m.tag(midnight - 1);
    let new = m.tag(midnight);
    lane.send(&p, &old, now(), &[junk(1)]).await.expect("send");
    assert_eq!(next(&mut rx).await.event, junk(1));

    // a sender an hour ahead is in the next day already: heard once we are
    // an hour from it, without a restart
    lane.send(&p, &new, now(), &[junk(2)]).await.expect("send");
    assert!(tokio::time::timeout(QUIET, rx.recv()).await.is_err(), "not listened for yet");
    clock.store(midnight - 3_600, Ordering::SeqCst);
    let mut got = BTreeSet::new();
    while !got.contains(&junk(2)) {
        got.insert(next(&mut rx).await.event);
    }
    // and one an hour behind is still heard after midnight
    clock.store(midnight + 3_599, Ordering::SeqCst);
    lane.send(&p, &old, now(), &[junk(3)]).await.expect("send");
    while !got.contains(&junk(3)) {
        got.insert(next(&mut rx).await.event);
    }
}

#[tokio::test]
async fn mail_from_before_the_start_is_read_and_the_reading_point_moves() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    let at = now();
    let three_days_ago = m.tag(at - 3 * 86_400);
    lane.send(&p, &three_days_ago, at, &[junk(1)]).await.expect("send");
    let (tx, mut rx) = mpsc::channel(1);
    let since = at - 3 * 86_400;
    let listener = lane.listen(p, tags(&m), since, tx).expect("listener");
    assert_eq!(listener.read_to(), since);
    let mail = next(&mut rx).await;
    assert_eq!((mail.tag, mail.event), (three_days_ago, junk(1)));
    tokio::time::timeout(BOUND, async {
        while listener.read_to() < at {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("read to the end");
}
