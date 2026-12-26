// SPDX-License-Identifier: GPL-3.0-or-later

//! Two books and the DAO key over one real send queue and a slow relay.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use molt_core::diplomacy::{Said, Statement, DIPLOMACY_FEATURE};
use molt_core::ext_store::{DipRecord, ExtRecord, ExtText, Inbound, Request};
use nostr_relay_builder::builder::{PolicyResult, RateLimit, RelayBuilder, WritePolicy};
use nostr_relay_builder::prelude::{BoxedFuture, Event};
use nostr_relay_builder::LocalRelay;

use super::drive_tests::Desk;
use super::Diplomacy;
use crate::ext_store::consulate::Consulate;
use crate::State;

const BEAT: Duration = Duration::from_millis(200);
/// Four frames a beat.
const PER_FRAME: Duration = Duration::from_millis(50);
const BEATS: u64 = 40;
/// More than the line carries.
const MANY: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum From {
    Consulate,
    Diplomacy,
    Key,
}

/// Takes its time for each frame and tells the senders apart by the size.
#[derive(Debug, Clone, Default)]
struct Slow(Arc<Mutex<Vec<(Instant, From)>>>);

impl WritePolicy for Slow {
    fn admit_event<'a>(&'a self, event: &'a Event, _: &'a SocketAddr) -> BoxedFuture<'a, PolicyResult> {
        Box::pin(async move {
            tokio::time::sleep(PER_FRAME).await;
            let from = match event.content.len() {
                0..=8_000 => From::Consulate,
                8_001..=20_000 => From::Key,
                _ => From::Diplomacy,
            };
            self.0.lock().expect("log").push((Instant::now(), from));
            PolicyResult::Accept
        })
    }
}

/// What a seat has to say.
#[derive(Default)]
struct Load {
    consulate: usize,
    diplomacy: usize,
    /// Key frames, on every so many beats.
    key: (usize, u64),
}

/// What of it the relay had, by sender.
#[derive(Debug)]
struct Got {
    count: usize,
    /// The longest time without one, in tenths of a beat.
    #[expect(dead_code, reason = "printed")]
    silence: u128,
    /// The longest way of a key frame from its beat to the relay, alike.
    #[expect(dead_code, reason = "printed")]
    late: u128,
    /// The most frames of the books that went before one.
    ahead: usize,
}

fn own_records(st: &mut State, load: &Load) {
    let sig = "0".repeat(128);
    st.with_ext::<Consulate, _>(|_, o| {
        let text = Some(ExtText("c".repeat(500)));
        let (id, key) = ("ab".repeat(32), "cd".repeat(8));
        let r = Request { id, key, gen: 1, idem: ExtText("i".into()), about: None, salt: "11".repeat(32), text, json: None, files: vec![], key_sig: sig.clone() };
        let rec = ExtRecord::Request(r);
        let hash = o.shelf.name(&rec);
        o.shelf.open_root(rec, "a", "", 3, true).expect("room");
        (0..load.consulate).for_each(|_| o.broadcast(hash));
    })
    .expect("the Consulate's book");
    st.with_ext::<Diplomacy, _>(|_, o| {
        let said = Said::Message { id: "ab".repeat(32), reply_to: None, content: "0".repeat(64) };
        let s = Statement::new(&"01".repeat(32), Some(&"02".repeat(32)), Some(&"03".repeat(32)), said).expect("message");
        let text = Some(ExtText("d".repeat(20_000)));
        let rec = DipRecord::Inbound(Inbound { stmt: hex::encode(s.to_bytes()), sig, new_sig: None, text, json: None, files: Vec::new(), key: None });
        let hash = o.shelf.name(&rec);
        o.shelf.open_root(rec, "a", "", 3, true).expect("room");
        (0..load.diplomacy).for_each(|_| o.broadcast(hash));
    })
    .expect("Diplomacy's book");
}

fn beat(st: &mut State, now: u64) {
    st.presence.clock_override = Some(now);
    st.ext_tick(now);
    st.dip_tick(now);
    st.dao_tick();
    st.ext_send(now);
}

fn measure(what: &str, load: &Load) -> BTreeMap<From, Got> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let log = Slow::default();
    let builder = RelayBuilder::default().rate_limit(RateLimit { max_reqs: 500, notes_per_minute: 100_000 });
    let relay = LocalRelay::new(builder.write_policy(log.clone()));
    let url = rt.block_on(async {
        relay.run().await.expect("relay");
        relay.url().await.to_string()
    });
    let mut d = Desk::new(&[&format!("consulate {DIPLOMACY_FEATURE}")]);
    let mut now = d.now;
    let st = &mut d.seats[0].0;
    (st.dao.sent, st.dip.ext.sent) = (None, None);
    crate::net::attach_group(st, &url, false);
    let mut next = || {
        now += 1;
        now
    };
    for _ in 0..3 {
        beat(st, next());
        std::thread::sleep(BEAT);
    }
    own_records(st, load);
    let start = Instant::now();
    log.0.lock().expect("log").clear();
    let (mut asked, mut nth) = (Vec::new(), 0_u8);
    for i in 0..BEATS {
        if load.key.1 > 0 && i % load.key.1 == 0 {
            for _ in 0..load.key.0 {
                nth = nth.wrapping_add(1);
                st.dao_say(nth, 7_000);
                asked.push(Instant::now());
            }
        }
        beat(st, next());
        std::thread::sleep((start + BEAT * u32::try_from(i + 1).expect("few")).saturating_duration_since(Instant::now()));
    }
    let end = Instant::now();
    let seen = std::mem::take(&mut *log.0.lock().expect("log"));
    let tenths = |d: Duration| d.as_millis() * 10 / BEAT.as_millis();
    let got = [From::Consulate, From::Diplomacy, From::Key].into_iter().map(|from| {
        let at: Vec<Instant> = seen.iter().filter(|(_, f)| *f == from).map(|(at, _)| *at).collect();
        let ends = std::iter::once(start).chain(at.iter().copied()).zip(at.iter().copied().chain([end]));
        let silence = ends.map(|(a, b)| tenths(b.saturating_duration_since(a))).max().unwrap_or(0);
        let waits = asked.iter().zip(&at).filter(|_| from == From::Key);
        let late = waits.map(|(a, b)| tenths(b.saturating_duration_since(*a))).max().unwrap_or(0);
        let books = |a: &Instant, b: &Instant| seen.iter().filter(|(at, f)| *f != From::Key && at > a && at < b).count();
        let waits = asked.iter().zip(&at).filter(|_| from == From::Key);
        let ahead = waits.map(|(a, b)| books(a, b)).max().unwrap_or(0);
        (from, Got { count: at.len(), silence, late, ahead })
    });
    let got: BTreeMap<From, Got> = got.collect();
    println!("{what}: {got:?}");
    got
}

/// One book's backlog takes no more than half while the other has something.
#[test]
fn two_books_share_the_line() {
    let got = measure("both books busy", &Load { consulate: MANY, diplomacy: MANY, key: (0, 0) });
    let (c, d) = (&got[&From::Consulate], &got[&From::Diplomacy]);
    assert!(c.count.abs_diff(d.count) <= 12 && c.count > 12, "{got:?}");
}

/// A key frame waits for the eight of the books at most.
#[test]
fn the_books_do_not_hold_up_a_signature() {
    let got = measure("both books busy, a key frame on every second beat", &Load { consulate: MANY, diplomacy: MANY, key: (1, 2) });
    let key = &got[&From::Key];
    // and for one more that the relay has already
    assert!(key.count > 5 && key.ahead <= 9, "{got:?}");
}

/// Nor do many key frames silence the books.
#[test]
fn the_dao_key_leaves_the_books_their_places() {
    let got = measure("eight key frames a beat", &Load { consulate: MANY, diplomacy: MANY, key: (8, 1) });
    assert!(got[&From::Consulate].count > 1 && got[&From::Diplomacy].count > 1, "{got:?}");
}

/// Eight frames a beat for both, and one in five seconds while votes and
/// blocks fight for the relays.
#[test]
fn both_books_have_one_budget() {
    let rt = super::drive_tests::runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[&format!("consulate {DIPLOMACY_FEATURE}")]);
    let now = d.now;
    let st = &mut d.seats[0].0;
    st.ext.sent = Some(Vec::new());
    let of = |st: &mut State, from: u64, secs: u64| {
        let mut sent = [0, 0];
        for i in from..from + secs {
            beat(st, now + i);
            sent[0] += st.ext.sent.replace(Vec::new()).expect("a test wire").len();
            sent[1] += st.dip.ext.sent.replace(Vec::new()).expect("a test wire").len();
        }
        sent
    };
    of(st, 1, 3);
    own_records(st, &Load { consulate: MANY, diplomacy: MANY, ..Load::default() });
    assert_eq!(of(st, 4, 5), [20, 20]);
    st.ext.congested = true;
    assert_eq!(of(st, 9, 4), [0, 0]);
    assert_eq!(of(st, 13, 20), [2, 2]);
    st.ext.congested = false;
    assert_eq!(of(st, 33, 1), [4, 4]);
    // what the relays refused slows both
    (st.ext.failed, st.dip.ext.failed) = (1, 1);
    assert_eq!(of(st, 34, 5), [0, 0]);
    let slow = of(st, 39, 4);
    assert_eq!(slow, [2, 2], "one a beat");
    // alone, a book has it all
    let mut d = Desk::new(&[&format!("consulate {DIPLOMACY_FEATURE}")]);
    let st = &mut d.seats[0].0;
    st.ext.sent = Some(Vec::new());
    of(st, 1, 3);
    own_records(st, &Load { diplomacy: MANY, ..Load::default() });
    assert_eq!(of(st, 4, 5), [0, 40]);
}
