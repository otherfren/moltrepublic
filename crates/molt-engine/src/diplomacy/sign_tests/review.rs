// SPDX-License-Identifier: GPL-3.0-or-later

//! Signing over slow links and beside seats that say different things to each:
//! no honest seat is blamed, and the statement gets its signature.

use super::*;

fn fresh(w: &mut World, seat: usize) {
    let mut signer = Signer::new(u16::try_from(seat).expect("small"), u16::try_from(w.nodes.len()).expect("small"));
    signer.set_key(GEN, Some(copy(&w.keys[seat - 1])));
    w.nodes[seat - 1].signer = Some(signer);
}

/// The signer restarts between ask and package and hears the ask again
/// (its cursor or ratchet went back some seconds). Nobody lied.
#[test]
fn a_repeated_ask_after_a_restart_blames_nobody() {
    let mut w = World::new(2, 2, 6);
    let (_, _, own, ask) = w.rogue(2);
    w.deliver(1, 2, ask.clone());
    let named = BTreeMap::from([(1, w.commit_of(1)), (2, own)]);
    let package = DipFrame::Package(Package::new(&named).expect("a package").encode());
    fresh(&mut w, 1);
    w.now += 5;
    w.deliver(1, 2, ask);
    w.deliver(1, 2, package);
    assert!(w.nodes[0].faults.is_empty(), "an honest coordinator is left out for a day: {:?}", w.nodes[0].faults);
}

/// The same without a restart: the session is over, ask and package are
/// delivered twice.
#[test]
fn doubled_frames_blame_nobody() {
    let mut w = World::new(2, 2, 6);
    let (_, _, own, ask) = w.rogue(2);
    w.deliver(1, 2, ask.clone());
    let named = BTreeMap::from([(1, w.commit_of(1)), (2, own)]);
    let package = DipFrame::Package(Package::new(&named).expect("a package").encode());
    w.deliver(1, 2, package.clone());
    w.now += 301;
    w.with(1, |k, env| k.tick(env));
    w.deliver(1, 2, ask);
    w.deliver(1, 2, package);
    assert!(w.nodes[0].faults.is_empty(), "{:?}", w.nodes[0].faults);
}

/// A coordinator names seats 1 and 3 in two packages, one to each. Both
/// honest seats blame each other, nobody blames the liar.
#[test]
fn a_two_faced_coordinator_cannot_part_honest_seats() {
    let mut w = World::new(3, 4, 10);
    let (session, _, own, ask) = w.rogue(2);
    w.deliver(1, 2, ask.clone());
    w.deliver(3, 2, ask);
    let (a, b) = (w.commit_of(1), w.commit_of(3));
    let (_, other) = commit(&w.keys[1], session, b"we agree", &mut w.rng).expect("commits");
    let pack = |mine: Commitment| DipFrame::Package(Package::new(&BTreeMap::from([(1, a.clone()), (2, mine), (3, b.clone())])).expect("fits").encode());
    for n in &mut w.nodes { n.inbox.clear(); }
    w.deliver(1, 2, pack(own));
    w.deliver(3, 2, pack(other));
    let share = |w: &World, s: usize| w.nodes[s - 1].sent.iter().rev().find(|f| matches!(f, DipFrame::Share(_))).cloned().expect("a share");
    let (x, y) = (share(&w, 1), share(&w, 3));
    w.deliver(3, 1, x);
    w.deliver(1, 3, y);
    w.now += 301;
    for s in [1, 3] { w.with(s, |k, env| k.tick(env)); }
    assert!(!w.nodes[0].faults.iter().any(|(s, _)| *s == 3) && !w.nodes[2].faults.iter().any(|(s, _)| *s == 1));
}

/// Runs the world with every frame `lag` to `lag + jitter` seconds under way.
fn slow(t: u16, n: u16, seed: u8, (lag, jitter): (u64, u64), skew: u64, secs: u64, all: bool) -> (Option<u64>, usize) {
    let mut w = World::new(t, n, seed);
    let mut air: Vec<(u64, usize, u16, DipFrame, u64)> = Vec::new();
    let begin = w.now;
    while w.now < begin + secs {
        for s in 1..=usize::from(n) {
            if w.now == begin + skew * u64::try_from(s - 1).expect("small") / 5 * 5 {
                w.with(s, |k, env| k.want(what(1), GEN, env));
            }
            w.with(s, |k, env| k.tick(env));
        }
        let (due, later): (Vec<_>, Vec<_>) = air.drain(..).partition(|f| f.0 <= w.now);
        air = later;
        for (_, to, from, f, sent) in due {
            w.with(to, |k, env| k.frame(from, f, sent, env));
        }
        for to in 1..=usize::from(n) {
            while let Some((from, f)) = w.nodes[to - 1].inbox.pop_front() {
                let j = if jitter == 0 { 0 } else { u64::from(w.rng.next_u32()) % (jitter + 1) };
                air.push((w.now + lag + j, to, from, f, w.now));
            }
        }
        let enough = if all { w.nodes.iter().all(|x| !x.signed.is_empty()) } else { !w.signed().is_empty() };
        if enough {
            return (Some(w.now - begin), w.nodes.iter().map(|x| x.faults.len()).sum());
        }
        w.now += 1;
    }
    (None, w.nodes.iter().map(|x| x.faults.len()).sum())
}

/// Every frame 30 s under way, or 15 to 45 s: each seat gets the signature.
#[test]
fn slow_relays_only_cost_time() {
    for (t, n) in [(2, 2), (3, 5), (5, 5)] {
        for (lag, jitter) in [(30, 0), (15, 30)] {
            let (done, faults) = slow(t, n, 1, (lag, jitter), 0, 3_600, true);
            assert!(done.is_some_and(|s| s <= 1_200) && faults == 0, "{t} of {n}, {lag}+{jitter} s: {done:?}");
        }
    }
}

/// Seats that ask one seat alone and never go on do not hold all its places.
#[test]
fn private_asks_do_not_hold_every_place() {
    let mut w = World::new(5, 9, 14);
    let honest = 9;
    let mut joined = 0;
    for _ in 0..60 {
        for of in 2..=5 {
            let (_, _, _, ask) = w.rogue(of);
            w.deliver(1, of, ask);
        }
        let before = w.nodes[0].sent.len();
        let (_, _, _, ask) = w.rogue(honest);
        w.deliver(1, honest, ask);
        joined += usize::from(w.nodes[0].sent.len() > before);
        w.now += 301;
        w.with(1, |k, env| k.tick(env));
    }
    assert!(joined > 0, "never in 60 sessions of an honest coordinator");
}

/// Clocks differ and seats learn of the statement minutes apart.
#[test]
fn seats_that_start_apart_still_sign() {
    for (t, n) in [(2, 2), (3, 5)] {
        for skew in [45, 400] {
            assert!(slow(t, n, 1, (2, 3), skew, 6 * 3_600, false).0.is_some(), "{t} of {n}, {skew} s apart");
        }
    }
}

/// More statements than a seat works on at once: the rest is asked for again.
#[test]
fn statements_worked_on_are_bounded() {
    let mut w = World::idle(2, 2, 6);
    let all = u8::try_from(JOBS_MAX).expect("small") + 3;
    for n in &mut w.nodes {
        n.knows = (1..=all).map(|i| (what(i), vec![i])).collect();
    }
    (1..=all).for_each(|i| w.want(i));
    for _ in 0..40 {
        w.settle();
        w.pass(60);
    }
    assert_eq!(w.signed().len(), JOBS_MAX);
    (1..=all).filter(|i| *i > all - 3).for_each(|i| w.want(i));
    w.pass(600);
    assert_eq!(w.signed().len(), JOBS_MAX + 3);
}

/// Hostile seats up to t-1 with valid keys, different to each seat, and
/// honest seats that restart. No honest seat is blamed, one text, and a
/// signature once the storm is over.
#[test]
fn storm() {
    let (mut late, mut blamed) = (Vec::new(), Vec::new());
    for seed in 0..6_u8 {
        let (t, n) = (3, 5);
        let hostile = [2_usize, 4];
        let mut w = World::new(t, n, seed);
        w.loss = 10;
        w.want(1);
        let mut old: Vec<(usize, u16, DipFrame)> = Vec::new();
        let mut nonces: Vec<(usize, Hash, molt_daokey::OnceNonce, Commitment)> = Vec::new();
        let mut commits: BTreeMap<Hash, BTreeMap<u16, Commitment>> = BTreeMap::new();
        for _ in 0..200 {
            w.now += 5;
            for of in hostile {
                w.nodes[of - 1].mute = true;
                let to = [1, 3, 5][usize::try_from(w.rng.next_u32()).expect("fits") % 3];
                match w.rng.next_u32() % 5 {
                    0 => {
                        let (id, nonce, own, ask) = w.rogue(of);
                        commits.entry(id).or_default().insert(u16::try_from(of).expect("small"), own.clone());
                        nonces.push((of, id, nonce, own));
                        for to in [1, 3, 5] { if w.rng.next_u32() % 4 != 0 { w.deliver(to, of, ask.clone()); } }
                    }
                    1 | 2 => {
                        // a package from what it has, others to each
                        let mine = commits.iter().rfind(|(id, c)| usize::from(u16::from_le_bytes([id[30], id[31]])) == of && c.len() >= 3);
                        if let Some((_, c)) = mine {
                            let me = u16::try_from(of).expect("small");
                            let mut named: BTreeMap<_, _> = c.iter().filter(|(s, _)| **s == me || **s == u16::try_from(to).expect("small")).map(|(k, v)| (*k, v.clone())).collect();
                            for (k, v) in c { if named.len() < 3 { named.insert(*k, v.clone()); } }
                            if let Ok(p) = Package::new(&named) { w.deliver(to, of, DipFrame::Package(p.encode())); }
                        }
                    }
                    3 if !old.is_empty() => {
                        let at = usize::try_from(w.rng.next_u32()).expect("fits") % old.len();
                        let f = old[at].2.clone();
                        w.deliver(to, of, f);
                    }
                    _ => {}
                }
            }
            for s in 1..=5 {
                for f in w.nodes[s - 1].sent.drain(..).collect::<Vec<_>>() {
                    if let DipFrame::Commit(b) = &f {
                        let c = Commitment::decode(b).expect("good");
                        commits.entry(*c.session()).or_default().insert(u16::try_from(s).expect("small"), c);
                    }
                    old.push((s, 0, f));
                }
            }
            (1..=5).for_each(|s| w.with(s, |k, env| k.tick(env)));
            w.settle();
        }
        for s in [1, 3, 5] {
            for (who, why) in &w.nodes[s - 1].faults {
                if !hostile.contains(&usize::from(*who)) { blamed.push((seed, s, *who, *why)); }
            }
        }
        if w.signed().is_empty() {
            w.pass(7_200);
            if w.signed().is_empty() { late.push(seed); }
        }
    }
    assert!(blamed.is_empty() && late.is_empty(), "blamed {blamed:?}, late {late:?}");
}

/// `hostile` seats never send a share. In sessions of their own they give each
/// honest seat a package that no other seat has, so all look late to all.
/// Returns when it was signed, and the most sessions with a hostile seat that
/// one honest seat led.
fn held_up(t: u16, hostile: &[usize], n: u16, seed: u8) -> (Option<u64>, usize) {
    let mut w = World::idle(t, n, seed);
    let honest: Vec<usize> = (1..=usize::from(n)).filter(|s| !hostile.contains(s)).collect();
    let small = |s: usize| u16::try_from(s).expect("small");
    for h in hostile {
        w.nodes[h - 1].mute = true;
    }
    let s = what(seed);
    w.nodes.iter_mut().for_each(|x| drop(x.knows.insert(s, b"we agree".to_vec())));
    w.want(seed);
    let begin = w.now;
    let wasted = |w: &World| {
        let bad = |f: &&DipFrame| {
            let DipFrame::Package(b) = f else { return false };
            Package::decode(b).is_ok_and(|p| p.seats().any(|x| hostile.contains(&usize::from(x))))
        };
        honest.iter().map(|x| w.nodes[x - 1].sent.iter().filter(bad).count()).max().unwrap_or(0)
    };
    for round in 0.. {
        if w.now >= begin + 3 * 3_600 {
            break;
        }
        if round % 25 == 0 {
            let h = hostile[round / 25 % hostile.len()];
            let (session, _, _, ask) = w.rogue(h);
            let DipFrame::Ask(mut ask) = ask else { unreachable!() };
            ask.reference = s.reference;
            for v in honest.iter().copied() {
                w.deliver(v, h, DipFrame::Ask(ask.clone()));
                let own = w.commit_of(v);
                if *own.session() != session {
                    continue;
                }
                let mut named = BTreeMap::from([(small(v), own)]);
                for o in honest.iter().cycle().skip_while(|x| **x != v).skip(1).take(usize::from(t) - 1) {
                    let (_, junk) = commit(&w.keys[o - 1], session, b"we agree", &mut w.rng).expect("commits");
                    named.insert(small(*o), junk);
                }
                w.deliver(v, h, DipFrame::Package(Package::new(&named).expect("package").encode()));
            }
        }
        w.pass(5);
        if honest.iter().any(|x| !w.nodes[x - 1].signed.is_empty()) {
            return (Some(w.now - begin), wasted(&w));
        }
    }
    (None, wasted(&w))
}

/// A seat that kept its share back from this one is asked for last, whatever
/// others make it believe: at most one wasted session per hostile seat.
#[test]
fn hostile_seats_cannot_hold_a_statement_up() {
    let cases = [(2, &[2_usize][..], 3), (3, &[2, 4][..], 5), (4, &[1, 3, 5][..], 7), (5, &[1, 3, 5, 7][..], 9)];
    std::thread::scope(|sc| {
        for (t, hostile, n) in cases {
            for seed in 10..18 {
                sc.spawn(move || {
                    let (done, wasted) = held_up(t, hostile, n, seed);
                    let bound = u64::from(n) * 1_050 + 300;
                    assert!(done.is_some_and(|s| s <= bound), "{t} of {n}, seed {seed}: {done:?}");
                    assert!(wasted <= hostile.len(), "{t} of {n}, seed {seed}: {wasted} sessions");
                });
            }
        }
    });
}

/// Four seats that lead and never go on hold no place an honest one needs.
#[test]
fn an_honest_coordinator_always_gets_a_place() {
    let mut w = World::new(5, 9, 14);
    for _ in 0..3 {
        // it failed last
        let (_, _, _, ask) = w.rogue(9);
        w.deliver(1, 9, ask);
        w.now += 200;
        for of in 2..=8 {
            let (_, _, _, ask) = w.rogue(of);
            w.deliver(1, of, ask);
        }
        w.now += 101;
        w.with(1, |k, env| k.tick(env));
        let before = w.nodes[0].sent.len();
        let (_, _, _, ask) = w.rogue(9);
        w.deliver(1, 9, ask);
        assert_eq!(w.nodes[0].sent.len(), before + 1);
        w.now += 301;
        w.with(1, |k, env| k.tick(env));
    }
}

/// A coordinator that asks anew has given its older session up, though this
/// seat still waits in it. Asked too soon, it answers the newest ask later.
#[test]
fn a_new_ask_replaces_the_older_one() {
    let mut w = World::new(2, 3, 6);
    let ids: Vec<Hash> = (0..3)
        .map(|_| {
            let (session, _, _, ask) = w.rogue(2);
            w.deliver(1, 2, ask);
            session
        })
        .collect();
    let answered = |w: &World| {
        let commits = w.nodes[0].sent.iter().filter_map(|f| if let DipFrame::Commit(b) = f { Commitment::decode(b).ok() } else { None });
        commits.map(|c| *c.session()).collect::<Vec<_>>()
    };
    assert_eq!(answered(&w), ids[..1]);
    w.now += 20;
    w.with(1, |k, env| k.tick(env));
    assert_eq!(answered(&w), [ids[0], ids[2]]);
    assert_eq!(w.nodes[0].signer.as_ref().map(Signer::open), Some(1));
}

/// Who is late is said, once an hour.
#[test]
fn a_late_seat_is_named_once_an_hour() {
    let mut w = World::new(2, 2, 6);
    w.nodes[1].mute = true;
    w.want(1);
    w.pass(4 * 3_600);
    let at: Vec<u64> = w.nodes[0].late.iter().map(|(seat, at)| { assert_eq!(*seat, 2); *at }).collect();
    assert!((2..=4).contains(&at.len()) && at.windows(2).all(|p| p[1] - p[0] >= 3_600), "{at:?}");
}

/// 3 of 4. `y` commits, `x` was away when the ask went out. Before the ask is
/// repeated for `x`, `y` may start anew and lose its nonce.
fn after_the_second_ask(restarts: bool) -> (u64, Vec<(u16, u64)>, usize) {
    let mut w = World::new(3, 4, 18);
    let lead = w.first_in_line();
    let others: Vec<usize> = (1..=4).filter(|s| *s != lead).collect();
    let (y, x, z) = (others[0], others[1], others[2]);
    w.nodes[x - 1].signer = None;
    w.nodes[z - 1].signer = None;
    w.stale = true;
    w.with(lead, |k, env| k.want(what(1), GEN, env));
    w.with(y, |k, env| k.want(what(1), GEN, env));
    w.settle();
    w.pass(40);
    if restarts {
        fresh(&mut w, y);
        w.with(y, |k, env| k.want(what(1), GEN, env));
    }
    fresh(&mut w, x);
    w.with(x, |k, env| k.want(what(1), GEN, env));
    let back = w.now;
    while w.signed().is_empty() && w.now < back + 3_000 {
        w.pass(5);
    }
    (w.now - back, w.nodes[lead - 1].late.clone(), w.nodes.iter().map(|n| n.faults.len()).sum())
}

#[test]
fn a_seat_that_started_anew_answers_the_repeated_ask() {
    let (without, with) = (after_the_second_ask(false), after_the_second_ask(true));
    println!("(seconds, late, faults): {without:?}, with a restart {with:?}");
    assert_eq!(with.2, 0, "nobody is blamed");
    assert!(with.0 <= without.0 + 30 && with.1.is_empty(), "{with:?}");
}

/// Three of three: a seat commits, starts anew and commits again before the
/// package. The older commitment may come last, as relays replay, and twice.
/// With a clock that went back it is taken for the newer one: that costs time,
/// but its nonce is gone, so nothing is signed with it and nobody is at fault.
#[test]
fn an_older_commitment_that_comes_last_costs_time_at_most() {
    for (replayed, clock_back) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut w = World::new(3, 3, 6);
        let lead = w.first_in_line();
        let (y, x) = (lead % 3 + 1, (lead + 1) % 3 + 1);
        w.with(lead, |k, env| k.want(what(1), GEN, env));
        let ask = w.nodes[y - 1].inbox.iter().map(|(_, f)| f.clone()).find(|f| matches!(f, DipFrame::Ask(_))).expect("an ask");
        w.nodes.iter_mut().for_each(|n| n.inbox.clear());
        w.deliver(y, lead, ask.clone());
        let old = (w.commit_of(y), if clock_back { w.now + 100 } else { w.now });
        fresh(&mut w, y);
        w.now += 10;
        w.deliver(y, lead, ask.clone());
        let new = (w.commit_of(y), w.now);
        assert_ne!(old.0, new.0);
        w.nodes.iter_mut().for_each(|n| n.inbox.clear());
        let order = if replayed { [&new, &old, &new, &old] } else { [&old, &new, &old, &new] };
        for (c, at) in order {
            w.deliver_sent(lead, y, DipFrame::Commit(c.encode()), *at);
        }
        w.deliver(x, lead, ask);
        w.settle();
        assert_eq!((w.shares_sent(y), w.signed().len()), if clock_back { (0, 0) } else { (1, 1) }, "replayed: {replayed}");
        let from = w.now;
        w.want(1);
        while w.signed().is_empty() && w.now < from + 1_000 {
            w.pass(5);
        }
        println!("replayed: {replayed}, clock back: {clock_back}: signed after {} s", w.now - from);
        assert_eq!(w.signed().len(), 1);
        assert!(w.nodes.iter().all(|n| n.faults.is_empty()));
    }
}
