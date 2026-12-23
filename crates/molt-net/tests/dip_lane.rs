// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! The diplomacy lane against the local relay: what it dials, what a relay
//! sees, and that a flooded tag holds up nobody else.

mod common;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::proxy::{Counting, Cuttable};
use futures_util::{SinkExt as _, StreamExt as _};
use molt_daokey::rand_core::{CryptoRng, Error, RngCore};
use molt_daokey::seal::{self, Assembly, InboxSecret, Mailbox};
use molt_net::dial::{Dialer, RelayGateKeeper};
use molt_net::dip_lane::{DipLane, Limits, Listener, Mail, Partner, Proves, Rate, Tags, EVENT_LEN, MAX_EVENTS};
use molt_net::kinds::KIND_DIPLOMACY;
use molt_net::relay_runtime::RelayRuntime;
use molt_net::ritual_net::{GroupChannel, GroupRecv};
use molt_net::NetError;
use nostr::{Filter, Kind};
use nostr_relay_builder::builder::{RateLimit, RelayBuilder};
use nostr_relay_builder::LocalRelay;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::{accept_async, client_async};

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
    Limits {
        partner: Rate { burst: 5, every: Duration::from_millis(100) },
        tick: Duration::from_millis(100),
        ..Limits::default()
    }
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

fn proves(m: &Arc<Mailbox>) -> Proves {
    let m = m.clone();
    Arc::new(move |tag, author, event, proof| m.proves(tag, author, event, proof))
}

async fn send(lane: &DipLane, p: &Partner, m: &Arc<Mailbox>, tag: &[u8; 32], events: &[Vec<u8>]) -> Result<(), NetError> {
    let m = m.clone();
    lane.send(p, tag, now(), events, &move |tag, author, event| m.prove(tag, author, event).ok()).await
}

fn listen(lane: &DipLane, p: &Partner, m: &Arc<Mailbox>, out: &mpsc::Sender<Mail>) -> Listener {
    lane.listen(p.clone(), tags(m), proves(m), now(), out.clone()).expect("listener")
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
    assert_eq!(molt_net::dip_lane::SKEW_SECS, seal::SKEW_SECS);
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
    send(&lane, &p, &m, &m.tag(at), &events).await.expect("send");

    let mut assembly = Assembly::default();
    let mut whole = None;
    while whole.is_none() {
        let mail = next(&mut rx).await;
        assert_eq!(mail.partner, "a");
        let part = seal::open(std::slice::from_ref(&inbox), &mail.tag, &mail.event).expect("open");
        whole = assembly.add(part, at).expect("part");
    }
    assert_eq!(whole, Some(envelope.into()));
}

#[tokio::test]
async fn an_import_dials_nothing() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    let (tx, mut rx) = mpsc::channel(1);
    let _listener = listen(&lane, &p, &m, &tx);
    let at = now();
    let sent = send(&lane, &p, &m, &m.tag(at), &[junk(1)]).await;
    assert!(sent.is_err(), "sent to an unconfirmed relay");
    tokio::time::sleep(QUIET).await;
    assert_eq!(proxy.accepts(), 0, "an unconfirmed relay was dialed");

    // the user's confirmation starts it, and its withdrawal ends it
    keeper.set(&[proxy.url()]);
    proxy.wait_accepts(1).await;
    send(&lane, &p, &m, &m.tag(at), &[junk(1)]).await.expect("send");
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
        assert!(matches!(lane.listen(p.clone(), tags(&mailbox(1)), proves(&mailbox(1)), 0, tx.clone()), Err(NetError::Framing(_))));
        assert!(matches!(send(&lane, &p, &mailbox(1), &[1; 32], &[]).await, Err(NetError::Framing(_))));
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
        send(&lane, p, &m[i], &m[i].tag(at), &[junk(1), junk(2)]).await.expect("send");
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
        send(&lane, &p, &m, &m.tag(at), &events).await.expect("send");
    }
    let seen = RelayRuntime::new(Dialer::direct(), vec![proxy.url()]);
    let mut seen = seen.subscribe(Filter::new().kind(Kind::Custom(KIND_DIPLOMACY))).await.expect("onlooker");
    let (mut authors, mut sizes) = (BTreeSet::new(), Vec::new());
    for _ in 0..5 {
        let e = seen.recv(BOUND).await.expect("event");
        let tags: Vec<_> = e.tags.iter().map(|t| t.as_slice().to_vec()).collect();
        let expiry = (e.created_at.as_secs() + seal::EXPIRY_SECS).to_string();
        assert_eq!(tags, [vec!["h".to_string(), hex::encode(m.tag(at))], vec!["expiration".to_string(), expiry]]);
        assert!((at..at + 5).contains(&e.created_at.as_secs()));
        authors.insert(e.pubkey);
        sizes.push(e.content.len());
    }
    assert_eq!(authors.len(), 5, "every event has a key of its own");
    sizes.sort_unstable();
    assert_eq!(sizes, [5_572, 21_956, 54_724, 54_724, 54_724]);
}

/// Aborted with the test.
struct Flood(tokio::task::JoinHandle<()>, Arc<AtomicU64>);

impl Drop for Flood {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Writes to `tag` without end, at most 400 a second, proving `m`'s nonce.
fn flood(url: String, tag: [u8; 32], m: Arc<Mailbox>) -> Flood {
    let sent = Arc::new(AtomicU64::new(0));
    let count = sent.clone();
    let task = tokio::spawn(async move {
        let keeper = RelayGateKeeper::default();
        keeper.set(std::slice::from_ref(&url));
        let lane = DipLane::new(Dialer::direct(), keeper.gate());
        let p = Partner { id: "flood".into(), relays: vec![url] };
        loop {
            let events: Vec<_> = (0..8).map(junk).collect();
            if send(&lane, &p, &m, &tag, &events).await.is_ok() {
                count.fetch_add(8, Ordering::SeqCst);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    Flood(task, sent)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_strangers_flood_costs_the_partner_no_pace() {
    let (relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    // knows the tag from the relay, not the nonce
    let flood = flood(relay.url().await.to_string(), m.tag(now()), mailbox(66));
    tokio::time::sleep(QUIET).await;
    let (tx, mut rx) = mpsc::channel(1);
    let _listener = listen(&lane, &p, &m, &tx);
    let (mut slowest, began, before) = (Duration::ZERO, Instant::now(), flood.1.load(Ordering::SeqCst));
    // more than the partner's burst, at no more than its rate
    for n in 0..20 {
        let at = now();
        let start = Instant::now();
        send(&lane, &p, &m, &m.tag(at), &[junk(100 + n)]).await.expect("send");
        assert_eq!(next(&mut rx).await.event, junk(100 + n), "only the partner's mail comes through");
        slowest = slowest.max(start.elapsed());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(slowest < Duration::from_secs(2), "{slowest:?}");
    let strangers = u128::from(flood.1.load(Ordering::SeqCst) - before);
    let partners = 5 + began.elapsed().as_millis() / 100;
    assert!(strangers > partners, "the flood alone would have used up the pace: {strangers} of {partners}");
}

#[tokio::test]
async fn a_captured_event_is_worth_nothing_to_others() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    let at = now();
    let (today, yesterday) = (m.tag(at), m.tag(at - 86_400));
    let (tx, mut rx) = mpsc::channel(4);
    let _listener = lane.listen(p.clone(), tags(&m), proves(&m), at - 86_400, tx).expect("listener");
    send(&lane, &p, &m, &yesterday, &[junk(1)]).await.expect("send");
    assert_eq!(next(&mut rx).await.event, junk(1));

    let seen = RelayRuntime::new(Dialer::direct(), vec![proxy.url()]);
    let mut seen = seen.subscribe(Filter::new().kind(Kind::Custom(KIND_DIPLOMACY))).await.expect("onlooker");
    let captured = seen.recv(BOUND).await.expect("event");
    let raw = molt_net::envelope::decode_base64(&captured.content).expect("base64");
    let (sealed, proof) = raw.split_at(EVENT_LEN[0]);
    let proof = <[u8; 32]>::try_from(proof).expect("proof");
    // the same bytes under a new author, for the old day and for today
    for tag in [yesterday, today] {
        lane.send(&p, &tag, at, &[sealed.to_vec()], &move |_, _, _| Some(proof)).await.expect("send");
    }
    send(&lane, &p, &m, &today, &[junk(2)]).await.expect("send");
    assert_eq!(next(&mut rx).await.event, junk(2), "the copies were dropped");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partner_that_floods_starves_no_other() {
    let (relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, a, b) = (lane(&keeper), mailbox(1), mailbox(2));
    let _flood = flood(relay.url().await.to_string(), a.tag(now()), a.clone());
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
        send(&lane, &pb, &b, &b.tag(at), &[junk(100 + n)]).await.expect("send");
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
async fn no_flood_holds_up_a_group_frame() {
    let (relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, a, b) = (lane(&keeper), mailbox(1), mailbox(2));
    let url = relay.url().await.to_string();
    let _floods = [flood(url.clone(), a.tag(now()), mailbox(66)), flood(url, b.tag(now()), b.clone())];
    // the stranger is read and dropped; of the partner nobody takes the mail
    let (tx, mut rx) = mpsc::channel(1);
    let _listeners = [listen(&lane, &partner("a", &proxy), &a, &tx), listen(&lane, &partner("b", &proxy), &b, &tx)];
    assert_eq!(next(&mut rx).await.partner, "b");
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
    let _listener = lane.listen(p.clone(), listens, proves(&m), 0, tx).expect("listener");
    let old = m.tag(midnight - 1);
    let new = m.tag(midnight);
    send(&lane, &p, &m, &old, &[junk(1)]).await.expect("send");
    assert_eq!(next(&mut rx).await.event, junk(1));

    // a sender an hour ahead is in the next day already: heard once we are
    // an hour from it, without a restart
    send(&lane, &p, &m, &new, &[junk(2)]).await.expect("send");
    assert!(tokio::time::timeout(QUIET, rx.recv()).await.is_err(), "not listened for yet");
    clock.store(midnight - 3_600, Ordering::SeqCst);
    // the first one is on the new subscription too, but was handed out
    assert_eq!(next(&mut rx).await.event, junk(2));
    // and one an hour behind is still heard after midnight
    clock.store(midnight + 3_599, Ordering::SeqCst);
    send(&lane, &p, &m, &old, &[junk(3)]).await.expect("send");
    assert_eq!(next(&mut rx).await.event, junk(3));
}

#[tokio::test]
async fn mail_from_before_the_start_is_read_and_the_reading_point_moves() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    let at = now();
    let three_days_ago = m.tag(at - 3 * 86_400);
    send(&lane, &p, &m, &three_days_ago, &[junk(1)]).await.expect("send");
    let (tx, mut rx) = mpsc::channel(1);
    let since = at - 3 * 86_400;
    let listener = lane.listen(p, tags(&m), proves(&m), since, tx).expect("listener");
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

async fn read_past(listener: &Listener, at: u64) {
    tokio::time::timeout(BOUND, async {
        while listener.read_to() < at {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the reading point moves");
}

/// In front of `relay`, keeps back every end of stored events until released.
async fn without_end(relay: String) -> (String, watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("ws://{}", listener.local_addr().expect("addr"));
    let (release, released) = watch::channel(false);
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (relay, mut released) = (relay.clone(), released.clone());
            tokio::spawn(async move {
                let up = TcpStream::connect(relay.trim_start_matches("ws://").trim_end_matches('/')).await.expect("relay");
                let (mut up, _) = client_async(relay, up).await.expect("relay");
                let mut down = accept_async(tcp).await.expect("client");
                let mut end = None;
                loop {
                    tokio::select! {
                        Some(Ok(m)) = down.next() => up.send(m).await.expect("up"),
                        Some(Ok(m)) = up.next() => {
                            if m.to_text().is_ok_and(|t| t.starts_with("[\"EOSE\"")) {
                                end = Some(m);
                            } else if down.send(m).await.is_err() {
                                return;
                            }
                        }
                        true = async { released.wait_for(|r| *r).await.is_ok() }, if end.is_some() => {
                            down.send(end.take().expect("held")).await.expect("down");
                        }
                        else => return,
                    }
                }
            });
        }
    });
    (url, release)
}

#[tokio::test]
async fn the_reading_point_waits_for_the_end_of_the_stored_mail() {
    let (relay, _proxy) = relay().await;
    let (url, release) = without_end(relay.url().await.to_string()).await;
    let keeper = RelayGateKeeper::default();
    keeper.set(std::slice::from_ref(&url));
    let (lane, p, m) = (lane(&keeper), Partner { id: "a".into(), relays: vec![url] }, mailbox(1));
    let (at, since) = (now(), now() - 3 * 86_400);
    let (tx, mut rx) = mpsc::channel(1);
    let listener = lane.listen(p.clone(), tags(&m), proves(&m), since, tx).expect("listener");
    send(&lane, &p, &m, &m.tag(at), &[junk(1)]).await.expect("send");
    assert_eq!(next(&mut rx).await.event, junk(1));
    tokio::time::sleep(QUIET).await;
    assert_eq!(listener.read_to(), since);
    release.send_replace(true);
    read_past(&listener, at).await;
}

#[tokio::test]
async fn the_reading_point_waits_for_every_relay_of_the_partner() {
    let (_near, proxy) = relay().await;
    let (far, _) = relay().await;
    let far = far.url().await.to_string();
    let cut = Cuttable::run(far.trim_start_matches("ws://").trim_end_matches('/').to_string()).await;
    let through = format!("ws://127.0.0.1:{}", cut.port);
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url(), through.clone(), far.clone()]);
    let (lane, m) = (lane(&keeper), mailbox(1));
    let p = Partner { id: "a".into(), relays: vec![proxy.url(), through] };
    let only_far = Partner { id: "a".into(), relays: vec![far] };
    let (at, since) = (now(), now() - 3 * 86_400);
    let old = m.tag(since);

    // the far relay is down and has mail nobody else has
    cut.cut().await;
    send(&lane, &only_far, &m, &old, &[junk(2)]).await.expect("send");
    let (tx, mut rx) = mpsc::channel(4);
    let start = |since| lane.listen(p.clone(), tags(&m), proves(&m), since, tx.clone()).expect("listener");
    let listener = start(since);
    send(&lane, &partner("a", &proxy), &m, &m.tag(at), &[junk(1)]).await.expect("send");
    assert_eq!(next(&mut rx).await.event, junk(1));
    tokio::time::sleep(QUIET).await;
    let read_to = listener.read_to();
    drop(listener);

    // the next start finds it
    cut.restore();
    let listener = start(read_to);
    let mut got = vec![next(&mut rx).await.event, next(&mut rx).await.event];
    got.sort();
    assert_eq!(got, [junk(1), junk(2)]);
    read_past(&listener, at).await;

    // a relay lost later stops it again, until it is back
    cut.cut().await;
    tokio::time::sleep(QUIET).await;
    let stopped = listener.read_to();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(listener.read_to(), stopped);
    cut.restore();
    read_past(&listener, stopped + 2).await;
}

#[tokio::test]
async fn one_sending_is_one_to_eight_events() {
    let (_relay, proxy) = relay().await;
    let keeper = RelayGateKeeper::default();
    keeper.set(&[proxy.url()]);
    let (lane, p, m) = (lane(&keeper), partner("a", &proxy), mailbox(1));
    assert_eq!(MAX_EVENTS, usize::from(molt_daokey::seal::MAX_PARTS));
    for n in [0, 9] {
        let events: Vec<_> = (0..n).map(junk).collect();
        assert!(matches!(send(&lane, &p, &m, &m.tag(now()), &events).await, Err(NetError::Framing(_))), "{n}");
    }
    assert_eq!(proxy.accepts(), 0);
}

#[tokio::test]
async fn the_reading_point_waits_for_a_subscription_with_the_newest_tag() {
    let (relay, _proxy) = relay().await;
    let url = relay.url().await.to_string();
    let cut = Cuttable::run(url.trim_start_matches("ws://").trim_end_matches('/').to_string()).await;
    let through = format!("ws://127.0.0.1:{}", cut.port);
    let keeper = RelayGateKeeper::default();
    keeper.set(std::slice::from_ref(&through));
    let (lane, p, m) = (lane(&keeper), Partner { id: "a".into(), relays: vec![through] }, mailbox(1));
    let ahead = Arc::new(AtomicU64::new(0));
    let listens: Tags = {
        let (m, ahead) = (m.clone(), ahead.clone());
        Arc::new(move |since, now| m.tags(since, now + ahead.load(Ordering::SeqCst)))
    };
    let (tx, _rx) = mpsc::channel(4);
    let at = now();
    let listener = lane.listen(p, listens, proves(&m), at - 86_400, tx).expect("listener");
    read_past(&listener, at).await;

    // a new day whose subscription cannot be placed; the old one lives on
    cut.refuse();
    ahead.store(86_400, Ordering::SeqCst);
    tokio::time::sleep(QUIET).await;
    let stopped = listener.read_to();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(listener.read_to(), stopped);
    cut.restore();
    read_past(&listener, stopped + 3).await;
}
