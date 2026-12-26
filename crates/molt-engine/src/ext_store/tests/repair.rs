// SPDX-License-Identifier: GPL-3.0-or-later

//! Seats that missed something, and one that says different things to
//! different seats.

use super::messages::send as message_vote;
use super::*;

const ABCD: [&str; 4] = ["a", "b", "c", "d"];
const ABCDE: [&str; 5] = ["a", "b", "c", "d", "e"];

impl World {
    pub(super) fn up(&mut self, name: &str, on: bool) {
        let i = self.at(name);
        self.seats[i].up = on;
    }

    /// A seat that was away appends the blocks it missed.
    fn follow(&mut self, name: &str) {
        let blocks = self.b.blocks.clone();
        let st = self.st(name);
        let head = st.chain.head.as_ref().map_or(0, |h| h.height);
        for b in blocks.into_iter().filter(|b| b.height > head) {
            st.receive_block(b);
        }
    }

    fn held(&mut self, name: &str, id: &str) -> bool {
        self.st(name).ext.open.as_ref().is_some_and(|o| o.shelf.root(&hash_of(id)).is_some())
    }

    fn put(&mut self, name: &str, rec: ExtRecord) {
        self.st(name).ext_put_local(vec![rec]).expect("kept");
    }

    /// Runs until `done`; how long it took.
    fn until(&mut self, max: u64, mut done: impl FnMut(&mut Self) -> bool) -> u64 {
        let from = self.now;
        while !done(self) {
            assert!(self.now - from < max, "not within {max} s");
            self.run(1);
        }
        self.now - from
    }

    fn kind(&mut self, name: &str, id: &str) -> Option<ClosedKind> {
        self.closed(name, id).map(|c| c.kind)
    }

    /// The seats hold the same, and one alone has seen it end.
    fn one_alone(&mut self, id: &str) -> bool {
        let e = |w: &mut Self, s: &str| w.open(s).shelf.root(&hash_of(id)).map(|e| (e.digest(), e.life.closed.map(|c| c.kind)));
        let all: Vec<_> = ABCD.iter().map(|s| e(self, s)).collect();
        let ended: Vec<_> = all.iter().flatten().filter_map(|(_, kind)| *kind).collect();
        all.iter().all(|x| x.as_ref().map(|x| &x.0) == all[0].as_ref().map(|x| &x.0))
            && matches!(ended[..], [ClosedKind::Off | ClosedKind::Withdrawn])
    }

    /// The seats hold the same, and those that closed it as off had done so
    /// before e's intake came.
    fn split_by_off(&mut self, id: &str) -> bool {
        let id = hash_of(id);
        let of_e = |r: &ExtRecord| matches!(r, ExtRecord::Intake(i) if i.via == "e");
        let mut rows = BTreeSet::new();
        ABCD.iter().all(|s| {
            let Some(e) = self.open(s).shelf.root(&id) else { return false };
            rows.insert(e.digest());
            let inert = e.records().find(|h| of_e(&h.rec)).map(|h| h.inert);
            rows.len() == 1
                && match e.life.closed.map(|c| c.kind) {
                    None => inert == Some(false),
                    Some(ClosedKind::Off) => inert == Some(true),
                    Some(_) => false,
                }
        })
    }

    /// The counters say what counting again says.
    fn counted(&mut self, name: &str) {
        let o = self.open(name);
        assert_eq!(o.shelf.meters(), o.shelf.recount(), "{name}");
        let [kept, counted] = o.shelf.open_counts();
        assert_eq!(kept, counted, "{name}");
    }
}

fn is_part(f: &[u8]) -> bool {
    matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_)))
}

// --- what an off closed --------------------------------------------------------

#[test]
fn a_seat_cannot_raise_the_epoch_it_vouched_with() {
    let mut w = World::new(&ABC);
    let id = w.submit("c", "one", "text");
    let note = w.write("c", 1);
    w.run(5);
    w.commit(mode(1, "off", 1));
    w.run(3);
    w.commit(mode(2, "on", 1));
    w.run(70);
    let again = w.intake(&id, "c", 5, 2);
    let mut copy = w.message("c", 1, None, 2);
    copy.at = 5;
    copy.sig = w.sign("c", &copy.signed_bytes(&w.rid()));
    w.send("c", "a", &[again, ExtRecord::Message(copy)]);
    w.run(70);
    assert_eq!((w.kind("a", &id), w.kind("a", &note)), (Some(ClosedKind::Off), Some(ClosedKind::Off)));
    let vote = discard(&w, &id);
    assert_eq!(w.st("a").ext_sign_blocker(&vote), Some(Why::RequestClosed));
}

/// c gives a seat that missed it the request with an intake of its own.
#[test]
fn an_off_holds_for_a_seat_that_missed_it() {
    for lost in [true, false] {
        let mut w = World::new(&ABCD);
        if !lost {
            w.up("a", false);
        }
        let id = w.submit("b", "one", "text");
        w.run(5);
        w.commit(mode(1, "off", 1));
        w.run(3);
        w.commit(mode(2, "on", 1));
        w.run(70);
        let fresh = w.intake(&id, "c", w.now, 2);
        if lost {
            w.lose_store("a");
        } else {
            w.follow("a");
            w.up("a", true);
        }
        w.beat_with(|_, _, _| false);
        let r = w.request("one", "text");
        w.send("c", "a", &[ExtRecord::Request(r), fresh]);
        assert!(w.held("a", &id));
        w.run(300);
        assert_eq!(w.kind("a", &id), Some(ClosedKind::Off), "lost: {lost}");
        assert_eq!(w.kind("b", &id), Some(ClosedKind::Off));
    }
}

/// Of three seats the one honest other is not enough to close it; the seat
/// that missed it signs nothing all the same.
#[test]
fn a_seat_that_missed_an_off_signs_nothing_on_it() {
    let mut w = World::new(&ABC);
    let id = w.submit("b", "one", "text");
    w.run(5);
    w.commit(mode(1, "off", 1));
    w.run(3);
    w.commit(mode(2, "on", 1));
    w.run(70);
    let (fresh, r) = (w.intake(&id, "c", w.now, 2), w.request("one", "text"));
    let n = w.mark("b", &id, "c").expect("a mark").n;
    w.lose_store("a");
    w.beat_with(|_, _, _| false);
    let open = w.signed_mark(&id, "c", n + 1_000, false, None);
    w.send("c", "a", &[ExtRecord::Request(r), fresh, open]);
    w.up("c", false);
    w.lose_store("c");
    w.until(600, |w| w.life("a", &id).is_some_and(|l| l.missed) && w.mark("a", &id, "b").is_some());
    w.up("c", true);
    w.until(600, |w| w.st("a").ext_synced());
    let vote = discard(&w, &id);
    assert_eq!(w.st("a").ext_sign_blocker(&vote), Some(Why::RequestClosed));
}

/// The others got the request only after the off, with a newer intake: the
/// records are the same, and which intake came first only c knows. A decision
/// ends it everywhere.
#[test]
fn a_seat_alone_with_an_off_keeps_it_until_the_decision() {
    let mut w = World::new(&ABCDE);
    for name in ["a", "b", "d", "e"] {
        w.up(name, false);
    }
    let id = w.submit("c", "one", "text");
    w.run(5);
    // e only signs, it hears nothing of c's store.
    w.up("e", true);
    w.commit(mode(1, "off", 1));
    w.up("e", false);
    w.run(3);
    w.up("e", true);
    w.commit(mode(2, "on", 1));
    w.up("e", false);
    w.run(70);
    let (r, fresh) = (w.request("one", "text"), w.intake(&id, "e", w.now, 2));
    for name in ["a", "b", "d"] {
        w.follow(name);
        w.up(name, true);
        w.send("e", name, &[ExtRecord::Request(r.clone()), fresh.clone()]);
    }
    w.run(2 * SUMMARY_SECS);
    let kinds = |w: &mut World| ABCD.map(|s| w.kind(s, &id));
    assert_eq!(kinds(&mut w), [None, None, Some(ClosedKind::Off), None]);
    assert!(w.split_by_off(&id));
    let end = discard(&w, &id);
    w.commit(end);
    w.run(2 * SUMMARY_SECS);
    assert_eq!(kinds(&mut w), [Some(ClosedKind::Discard); 4]);
}

// --- catching up ---------------------------------------------------------------

/// More requests closed than a seat may have open, and open ones among them.
#[test]
fn a_returning_seat_gets_everything_soon() {
    returning(11, &[(true, "cancel")]);
}

#[test]
#[ignore = "a minute"]
fn a_returning_seat_gets_a_long_absence_soon() {
    returning(40, &[(true, "discard"), (false, "discard"), (true, "cancel")]);
}

fn returning(many: usize, cases: &[(bool, &str)]) {
    for (lost, how) in cases.iter().copied() {
        let mut w = World::new(&ABC);
        if how == "discard" {
            w.up("c", false);
        }
        for n in 0..many {
            let id = w.submit("b", &format!("r{n}"), "text");
            w.run(2);
            if how == "discard" {
                let d = discard(&w, &id);
                w.commit(d);
            } else {
                let c = w.cancel(&id, "b");
                w.put("b", c);
            }
            w.until(10, |w| w.closed("a", &id).is_some());
        }
        w.up("c", false);
        let open: Vec<String> = (0..3).map(|n| w.submit("b", &format!("open{n}"), "text")).collect();
        w.run(20);
        w.follow("c");
        if lost {
            w.lose_store("c");
        }
        w.up("c", true);
        if lost {
            w.until(300, |w| w.st("c").ext_synced());
            assert_eq!(w.open("c").shelf.roots().count(), many + 3, "{how}: synced says so");
        }
        w.until(300, |w| w.open("c").shelf.roots().count() == many + 3);
        assert!(open.iter().all(|id| w.held("c", id)));
        w.run(130);
        assert!(w.same_rows(), "{how}");
        w.counted("c");
    }
}

/// c has filled its own places at a and hands it another request there as
/// its own.
#[test]
fn no_room_for_one_seats_request_leaves_anothers() {
    let mut w = World::new(&ABC);
    for n in 0..10 {
        let r = w.request(&format!("flood{n}"), "text");
        let i = w.intake(&r.id, "c", w.now, 0);
        w.send("c", "a", &[ExtRecord::Request(r), i]);
    }
    w.run(2);
    let id = w.submit("b", "real", "text");
    for _ in 0..4 {
        w.beat_with(|_, to, _| to != "a");
    }
    let (r, i) = (w.request("real", "text"), w.intake(&id, "c", w.now, 0));
    w.send("c", "a", &[ExtRecord::Request(r), i]);
    assert!(!w.held("a", &id));
    assert_eq!(w.open("a").full.len(), 1);
    // b's next listing, not the end of the refusal
    let i = w.at("c");
    let took = {
        let from = w.now;
        while !w.held("a", &id) {
            assert!(w.now - from < SUMMARY_SECS + 60);
            w.beat_with(|from, _, _| from != "c");
        }
        w.now - from
    };
    assert!(w.seats[i].up && took < FULL_SECS);
}

/// c's frames reach all but d.
#[test]
fn an_asker_that_misses_one_server_gets_another() {
    let mut w = World::new(&ABCD);
    w.up("d", false);
    for r in 0..8 {
        w.submit(["a", "b"][r % 2], &format!("r{r}"), "text");
    }
    w.run(30);
    w.up("d", true);
    w.restart("d");
    let from = w.now;
    while !w.st("d").ext.open.as_ref().is_some_and(|o| o.shelf.roots().count() == 8) {
        assert!(w.now - from < 600, "d waits for c");
        w.beat_with(|from, to, _| !(from == "c" && to == "d"));
    }
}

/// c's store went, and with it the note of what it signed; the request
/// comes back only after the catch-up.
#[test]
fn a_request_that_never_came_counts_as_signed() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    w.lose_store("c");
    let mut t = 0;
    while t == 0 || !w.st("c").ext_synced() {
        assert!(t < 3_600);
        w.beat_with(|_, to, f| to != "c" || !is_part(f));
        t += 1;
    }
    assert!(!w.held("c", &id));
    // it survives a restart
    w.beat_with(|_, to, _| to != "c");
    w.beat_with(|_, to, _| to != "c");
    w.restart("c");
    w.beat_with(|_, to, _| to != "c");
    let cancel = w.cancel(&id, "a");
    w.put("a", cancel);
    w.until(2 * 3_600, |w| w.mark("c", &id, "c").is_some());
    w.run(5);
    assert!(w.life("c", &id).expect("held").caught);
    assert!(!w.mark("c", &id, "c").expect("a mark").ack, "its signature may live");
    w.commit(json!({ "op": "key_revoke", "key": format!("{:016x}", 7) }));
    w.finalize();
    w.run(65);
    assert!(w.open("c").shelf.meta.given_up.is_empty());
}

// --- after the end -------------------------------------------------------------

/// A version on its way when the request closed.
#[test]
fn a_version_after_the_end_is_kept_and_not_shown() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let c = w.content(&id, "b", 1, "answer");
    let version = c.version.clone();
    let without = w.b.clone();
    w.put("b", ExtRecord::Content(c));
    let end = discard(&w, &id);
    w.commit(end);
    for _ in 0..3 {
        w.beat_with(|from, _, _| from != "b");
    }
    w.until(SUMMARY_SECS + 130, World::same_rows);
    let shown = |w: &mut World, name: &str| {
        super::super::consulate::contents(w.open(name).shelf.root(&hash_of(&id)).expect("held")).count()
    };
    assert_eq!((shown(&mut w, "a"), shown(&mut w, "b")), (0, 1));
    w.restart("a");
    w.run(2);
    assert_eq!(shown(&mut w, "a"), 0, "nor after a restart");
    w.log.clear();
    w.run(2 * 3_600);
    let summaries = w.log.iter().filter(|(_, f)| matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Summary(_)))).count();
    assert!(summaries <= 27, "one per seat and quarter of an hour: {summaries}");
    // a new one is not taken in here
    let late = w.content(&id, "a", 2, "late");
    assert_eq!(w.st("a").ext_put_local(vec![ExtRecord::Content(late)]), Err(Why::RequestClosed));
    // the end is displaced: it counts again
    w.st("a").adopt_chain(without.blocks.clone());
    w.run(2);
    assert_eq!((w.kind("a", &id), shown(&mut w, "a")), (None, 1));
    let vote = answer(&w, &id, &version);
    assert_eq!(w.st("a").ext_sign_blocker(&vote), None);
}

/// Seats see the withdrawal and the off in different orders.
#[test]
fn seats_agree_on_the_end() {
    let mut w = World::new(&ABCD);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let cancel = w.cancel(&id, "a");
    w.put("a", cancel);
    // d hears nothing of it before the off
    for _ in 0..6 {
        w.beat_with(|_, to, _| to != "d");
    }
    assert_eq!(w.kind("a", &id), Some(ClosedKind::Withdrawn));
    w.commit(mode(1, "off", 1));
    w.beat_with(|_, _, _| false);
    w.beat_with(|_, _, _| false);
    assert_eq!(w.kind("d", &id), Some(ClosedKind::Off));
    let at = w.closed("d", &id).expect("closed").at;
    w.run(SUMMARY_SECS + 60);
    for name in ABCD {
        assert_eq!(w.kind(name, &id), Some(ClosedKind::Withdrawn), "{name}");
    }
    assert_eq!(w.closed("d", &id).expect("closed").at, at, "its time runs on");
    assert!(w.same_rows());
}

/// e agrees to a withdrawal, shows it to some, and takes it back.
#[test]
fn a_withdrawal_that_enough_seats_saw_holds_for_all() {
    let mut w = World::new(&ABCDE);
    w.up("e", false);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let vote = discard(&w, &id);
    assert!(w.st("d").ext_note_signed(9, &applied(9, vote)), "d agrees to no withdrawal");
    let cancel = w.cancel(&id, "a");
    w.put("a", cancel);
    w.run(10);
    let yes = w.signed_mark(&id, "e", 1, true, None);
    let no = w.signed_mark(&id, "e", 2, false, None);
    for s in ["a", "b"] {
        w.send("e", s, std::slice::from_ref(&yes));
    }
    w.beat_with(|_, _, _| false);
    w.beat_with(|_, _, _| false);
    assert_eq!(ABCD.map(|s| w.kind(s, &id)), [Some(ClosedKind::Withdrawn), Some(ClosedKind::Withdrawn), None, None]);
    for s in ABCD {
        w.send("e", s, std::slice::from_ref(&no));
    }
    w.run(SUMMARY_SECS + 60);
    assert_eq!(ABCD.map(|s| w.kind(s, &id)), [Some(ClosedKind::Withdrawn); 4]);
}

// --- the gate --------------------------------------------------------------------

/// A vote names a version of its own kind, under the request's own key.
#[test]
fn a_vote_fits_what_it_names() {
    let mut w = World::new(&ABC);
    let other = ConsulateKey::draw().expect("random");
    w.commit(key_set(&other));
    let id = w.submit("a", "one", "text");
    w.run(5);
    let mut plan = w.content(&id, "b", 1, "internal plan");
    plan.role = Role::Approach;
    plan.version = plan.derived_version(&w.rid());
    plan.sig = w.sign("b", &plan.signed_bytes(&w.rid()));
    let good = w.content(&id, "b", 2, "answer");
    let (approach, version) = (plan.version.clone(), good.version.clone());
    w.put("b", ExtRecord::Content(plan));
    w.put("b", ExtRecord::Content(good));
    w.run(5);
    let vote = |op: &str, key: &str, v: &str| json!({ "op": op, "request": id, "key": key, "version": v });
    let own = w.key.id().to_string();
    let a = w.st("a");
    assert_eq!(a.ext_sign_blocker(&vote("answer", &own, &version)), None);
    assert_eq!(a.ext_sign_blocker(&vote("approach", &own, &approach)), None);
    assert_eq!(a.ext_sign_blocker(&vote("answer", &own, &approach)), Some(Why::VersionUnknown));
    assert_eq!(a.ext_sign_blocker(&vote("approach", &own, &version)), Some(Why::VersionUnknown));
    assert_eq!(a.ext_sign_blocker(&vote("answer", other.id(), &version)), Some(Why::RequestUnknown));
    let foreign = json!({ "op": "discard", "request": id, "key": other.id() });
    assert_eq!(a.ext_sign_blocker(&foreign), Some(Why::RequestUnknown));
}

// --- at random -------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn n(&mut self, m: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % m
    }

    fn pick<'a, T>(&mut self, of: &'a [T]) -> Option<&'a T> {
        let n = self.n(u64::try_from(of.len()).ok()?.max(1));
        of.get(usize::try_from(n).ok()?)
    }
}

/// One record of e's making, to one seat.
fn hostile(w: &mut World, g: &mut Rng, ids: &[String], n: usize, rev: u32) {
    let to = *g.pick(&ABCD).expect("a seat");
    if !w.seats[w.at(to)].up {
        return;
    }
    let Some(id) = g.pick(ids).cloned() else { return };
    let epoch = u32::try_from(g.n(u64::from(rev) + 2)).expect("small");
    let at = [0, w.now, w.now + 9_999][usize::try_from(g.n(3)).expect("small")];
    let kinds = [ClosedKind::Off, ClosedKind::Withdrawn, ClosedKind::Discard, ClosedKind::Revoked];
    let closed = g.pick(&kinds).filter(|_| at > 0).map(|k| Closed { kind: *k, at });
    let records = match g.n(8) {
        0 | 1 => vec![w.intake(&id, "e", at, epoch)],
        2 | 3 => vec![w.signed_mark(&id, "e", g.n(9), at == 0, closed)],
        4 => vec![ExtRecord::Content(w.content(&id, "e", n % 6, "e's"))],
        5 => {
            let r = w.request(&format!("e{}", g.n(3)), "text");
            let i = w.intake(&r.id, "e", at, epoch);
            vec![ExtRecord::Request(r), i]
        }
        6 => {
            let rows: BTreeMap<Hash, RowDigest> = (0..40).map(|i| (shelf_id("z", g.n(1_000) + i), [1u8; 16])).collect();
            for f in summary_frames(BOOK, w.now * 2, &rows).expect("fits") {
                w.st(to).cmd_net_ext_frame("e", &f).expect("acks");
            }
            vec![]
        }
        _ => {
            let ids = ids.iter().take(32).map(|i| hash_of(i)).collect();
            let f = want_frame(BOOK, &ids, &BTreeSet::new()).expect("fits");
            w.st(to).cmd_net_ext_frame("e", &f).expect("acks");
            vec![]
        }
    };
    if w.st(to).ext.open.is_some() {
        w.send("e", to, &records);
    }
}

/// What the seats still disagree on.
fn differences(w: &mut World, ids: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for id in ids {
        let kinds: Vec<_> = ABCD.iter().map(|s| w.life(s, id).map(|l| l.closed.map(|c| c.kind))).collect();
        let rows: Vec<_> = ABCD.iter().map(|s| w.open(s).shelf.root(&hash_of(id)).map(|e| e.digest())).collect();
        if kinds.windows(2).any(|p| p[0] != p[1]) || rows.windows(2).any(|p| p[0] != p[1]) {
            let slots: Vec<Vec<u8>> = ABCD
                .iter()
                .map(|s| w.open(s).shelf.root(&hash_of(id)).map_or(vec![], |e| e.records().map(|h| h.rec.slot().0).collect()))
                .collect();
            out.push(format!("{} {kinds:?} {slots:?}", &id[..6]));
        }
    }
    out
}

/// Lossy wire, outages, restarts, lost stores, votes; with `evil`, a fifth
/// seat that tells every seat something else.
fn random_run(seed: u64, evil: bool, steps: usize) -> Vec<String> {
    let mut g = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let names: &[&str] = if evil { &ABCDE } else { &ABCD };
    let mut w = World::new(names);
    if evil {
        w.up("e", false);
    }
    let (mut ids, mut rev, mut off_rev, mut state) = (Vec::<String>::new(), 0u32, 0u32, 0usize);
    for n in 0..steps {
        let who = *g.pick(&ABCD).expect("a seat");
        let on = w.seats[w.at(who)].up;
        let ready = on && w.st(who).ext_synced();
        let id = g.pick(&ids).cloned();
        match (g.n(12), id) {
            (0..=3, _) if ready && state != 2 => {
                let open = w.open(who).shelf.roots().filter(|(_, e)| e.life.closed.is_none()).count();
                if open < 5 {
                    ids.push(w.submit(who, &format!("r{n}"), "text"));
                }
            }
            (4 | 5, Some(id)) if ready && w.held(who, &id) => {
                let c = w.content(&id, who, n, "answer");
                drop(w.st(who).ext_put_local(vec![ExtRecord::Content(c)]));
            }
            (6, Some(id)) if ready && w.held(who, &id) => {
                let c = w.cancel(&id, who);
                drop(w.st(who).ext_put_local(vec![c]));
            }
            (7, Some(id)) => {
                let d = discard(&w, &id);
                w.commit(d);
            }
            (8, _) if g.n(3) == 0 => {
                rev += 1;
                state = usize::try_from(g.n(3)).expect("small");
                if state == 2 {
                    off_rev = rev;
                }
                w.commit(mode(rev, ["on", "paused", "off"][state], off_rev));
            }
            (9, _) if !on => {
                w.follow(who);
                w.up(who, true);
            }
            (9, _) if ABCD.iter().filter(|s| w.seats[w.at(s)].up).count() > 2 => w.up(who, false),
            (10, _) if on => w.restart(who),
            (11, _) if on && g.n(4) == 0 => w.lose_store(who),
            _ => {}
        }
        let (secs, loss) = (g.n(40) + 1, g.n(4));
        for _ in 0..secs {
            if evil && g.n(4) == 0 {
                hostile(&mut w, &mut g, &ids, n, rev);
            }
            w.beat_with(|_, _, _| g.n(8) >= loss);
        }
    }
    for who in ABCD {
        w.follow(who);
        w.up(who, true);
    }
    w.run(2 * 3_600);
    for s in ABCD {
        w.counted(s);
        assert!(w.st(s).ext_synced(), "seed {seed}: {s}");
    }
    // e can leave one seat alone with an end until the decision, not beyond
    let split: Vec<String> = ids.iter().filter(|id| evil && w.one_alone(id)).cloned().collect();
    if !split.is_empty() {
        println!("seed {seed}: {} alone", split.len());
        for id in &split {
            let d = discard(&w, id);
            w.commit(d);
        }
        w.run(2 * SUMMARY_SECS);
    }
    differences(&mut w, &ids)
}

#[test]
fn honest_seats_end_up_with_one_store() {
    assert_eq!(random_run(3, true, 20), Vec::<String>::new());
}

#[test]
#[ignore = "minutes"]
fn honest_seats_end_up_with_one_store_for_many_seeds() {
    let mut bad = Vec::new();
    for evil in [false, true] {
        for seed in 1..=60 {
            for d in random_run(seed, evil, 60) {
                bad.push(format!("evil {evil} seed {seed}: {d}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn a_message_that_missed_an_off_is_signed_by_nobody_who_missed_it() {
    let mut w = World::new(&ABC);
    let id = w.write("b", 1);
    w.run(5);
    w.commit(mode(1, "off", 1));
    w.run(3);
    w.commit(mode(2, "on", 1));
    w.run(3);
    w.lose_store("a");
    w.beat_with(|_, _, _| false);
    let copy = w.message("c", 1, None, 2);
    w.send("c", "a", &[ExtRecord::Message(copy)]);
    w.until(600, |w| w.st("a").ext_synced());
    let vote = message_vote(&w, &id);
    assert_eq!(w.st("a").ext_sign_blocker(&vote), Some(Why::MessageClosed));
}
