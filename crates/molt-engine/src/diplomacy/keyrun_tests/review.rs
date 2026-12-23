// SPDX-License-Identifier: GPL-3.0-or-later

//! What holds whatever happens: a share once attested stays, honest seats meet
//! in one run, and none of them is blamed.

use super::*;

fn call(w: &mut World, seat: usize, f: impl FnOnce(&mut KeyRuns, &Env<'_>) -> Vec<Out>) {
    let outs = w.with(seat, f).unwrap_or_default();
    w.carry(seat, outs);
}

fn whys(w: &World, seat: usize) -> Vec<Why> {
    w.nodes[seat - 1].notes.iter().map(|n| n.why).collect()
}

/// Seat 1 attested, then one write of collected frames fails. The key
/// becomes final: its share must survive.
#[test]
fn a_failed_frame_write_keeps_an_attested_share() {
    // which write of seat 1 is the first one after its Held step
    let mut plain = World::new(3, 2, 4);
    plain.finish(1);
    let total = plain.nodes[0].writes;
    for on_disk in [false, true] {
        let mut hit = false;
        for at in 1..=total {
            let mut w = World::new(3, 2, 4);
            // World::new already ran the first write of seat 1
            w.nodes[0].fail = Some((at.max(w.nodes[0].writes + 1), on_disk));
            for _ in 0..12 {
                w.pass(600);
            }
            let Some(r) = w.record() else { continue };
            let run = w.run_of(&r).hash();
            if w.nodes[0].disk.step(&run) != 3 || !whys(&w, 1).contains(&Why::Store) {
                continue;
            }
            hit = true;
            call(&mut w, 1, |k, env| k.key_final(1, run, env));
            let kept = w.nodes[0].disk.slots.contains_key(&run) || w.nodes[0].shares.contains_key(&1);
            assert!(kept, "write {at} failed (on disk: {on_disk}): the share of the final key is erased, notes {:?}", whys(&w, 1));
        }
        assert!(hit, "never exercised");
    }
}

/// The chain is applied block by block: the next vote is told before the
/// key that it follows.
#[test]
fn the_next_vote_before_key_final_keeps_the_share() {
    let mut w = World::new(3, 2, 7);
    let r = w.finish(1);
    let run = w.run_of(&r).hash();
    call(&mut w, 1, |k, env| k.vote(Some(Vote { init: 9, gen: 2 }), env));
    call(&mut w, 1, |k, env| k.key_final(1, run, env));
    assert!(w.nodes[0].shares.contains_key(&1), "{:?}", whys(&w, 1));
}

/// The workspace folder is restored from an older backup: the chain shows
/// an older vote while it catches up; the store beside it is the newest.
#[test]
fn a_lagging_chain_keeps_an_attested_share() {
    let mut w = World::new(3, 2, 7);
    let r = w.finish(1);
    let run = w.run_of(&r).hash();
    w.nodes[0].disk.unconfirmed = true;
    w.open(1, Past::default());
    call(&mut w, 1, |k, env| k.vote(Some(Vote { init: 1, gen: 1 }), env));
    call(&mut w, 1, |k, env| k.vote(Some(VOTE), env));
    call(&mut w, 1, |k, env| k.key_final(1, run, env));
    assert!(w.nodes[0].shares.contains_key(&1), "{:?}", whys(&w, 1));
}

/// The disk goes back from Held to Fixed: same seed, same transcript, so
/// the seat can redo the step and need not throw the share away.
#[test]
fn a_seat_set_back_behind_its_attestation_recovers_it() {
    let mut w = World::new(3, 2, 13);
    let mut fixed = None;
    // stop seat 1 right after its Fixed write
    for at in 1..12 {
        let mut t = World::new(3, 2, 13);
        t.nodes[0].crash = Some((t.nodes[0].writes + at, true));
        t.pass(900);
        let d = t.nodes[0].disk.clone();
        if d.slots.keys().any(|r| d.step(r) == 2) {
            fixed = Some(at);
            w = t;
            break;
        }
    }
    assert!(fixed.is_some());
    let old = w.nodes[0].disk.clone();
    let run = *old.slots.keys().next().expect("one");
    w.nodes[0].crash = None;
    w.boot(1, Past::default());
    let r = w.finish(8);
    assert_eq!(w.run_of(&r).hash(), run);
    // the record is up; now the disk is set back
    w.nodes[0].disk = old;
    w.boot(1, Past::default());
    w.pass(3_700);
    call(&mut w, 1, |k, env| k.key_final(1, run, env));
    assert!(w.nodes[0].shares.contains_key(&1), "{:?}", whys(&w, 1));
}

/// As K3, but a peer's hourly beat comes before its frames.
#[test]
fn the_peers_beat_comes_first() {
    for at in 1..12 {
        let mut w = World::new(3, 2, 13);
        w.nodes[0].crash = Some((w.nodes[0].writes + at, true));
        w.pass(900);
        let old = w.nodes[0].disk.clone();
        let Some(run) = old.slots.keys().copied().find(|r| old.step(r) == 2) else { continue };
        w.nodes[0].crash = None;
        w.boot(1, Past::default());
        let r = w.finish(8);
        assert_eq!(w.run_of(&r).hash(), run);
        w.down(1);
        w.nodes[0].disk = old;
        w.now += 3_700;
        let outs = w.with(2, |k, env| k.tick(env)).expect("up");
        let beat = outs.into_iter().find_map(|o| if let Out::Send(f @ DipFrame::Beat(_)) = o { Some(f) } else { None }).expect("a beat");
        w.boot(1, Past::default());
        w.hear(1, 2, &beat);
        w.pass(3_700);
        call(&mut w, 1, |k, env| k.key_final(1, run, env));
        assert!(w.nodes[0].shares.contains_key(&1), "{:?}", whys(&w, 1));
        return;
    }
    panic!("never at step 2");
}

/// Seat 3 is away, seat 1 starts over (the cap is 16 closed runs).
#[test]
fn honest_seats_meet_after_every_start_over() {
    let mut w = World::new(3, 2, 9);
    w.down(3);
    for i in 1..=14 {
        call(&mut w, 1, |k, env| k.start_over(env));
        w.pass(3_900);
        let at = [w.current(1), w.current(2)];
        assert!(at[0].is_some() && at[0] == at[1], "apart after start over {i}: notes {:?} {:?}", whys(&w, 1), whys(&w, 2));
    }
}

/// A finished run is voted on before a member may start over; four that were
/// turned down are all one vote carries.
#[test]
fn a_finished_key_is_voted_on_first() {
    let mut w = World::new(2, 2, 9);
    w.pass(1_200);
    for _ in 1..=4 {
        assert!(w.record().is_some());
        let run = w.current(1);
        call(&mut w, 1, |k, env| k.start_over(env));
        assert_eq!((w.current(1), whys(&w, 1).pop()), (run, Some(Why::Carded)));
        w.nodes.iter_mut().for_each(|n| n.records.clear());
        call(&mut w, 1, |k, env| k.start_over(env));
        // or the other seat puts the record up again
        w.settle();
        assert_ne!(w.current(1), run);
        w.pass(1_200);
    }
    assert!(w.record().is_none() && whys(&w, 1).contains(&Why::NewVote));
    assert_eq!(w.nodes[0].disk.slots.len(), 4, "and every share stays");
}

fn junk(i: u8) -> DaoSlot {
    DaoSlot { run: [i; 32], generation: 1, is_final: false, stage: molt_storage::DaoStage::Dealing, bytes: vec![i; 9].into() }
}

/// What this build cannot read stays, and a run that finds no room beside it
/// does not start.
#[test]
fn no_slot_goes_for_room() {
    for n in [7, 8] {
        let mut w = World::new(2, 2, 9);
        w.nodes[0] = Node::default();
        w.nodes[0].disk.slots = (1..=n).map(|i| ([i; 32], junk(i))).collect();
        w.boot(1, Past::default());
        w.pass(3_600);
        assert_eq!(w.record().is_some(), n == 7);
        assert_eq!(whys(&w, 1).iter().filter(|w| **w == Why::NoRoom).count(), usize::from(n == 8));
        assert!((1..=n).all(|i| w.nodes[0].disk.slots.contains_key(&[i; 32])));
    }
}

/// The step no longer reads, but the share in it does.
#[test]
fn a_share_outlives_the_step_it_was_stored_in() {
    let mut w = World::new(3, 2, 7);
    let r = w.finish(1);
    let run = w.run_of(&r).hash();
    let slot = w.nodes[0].disk.slots.get_mut(&run).expect("held");
    slot.bytes = other_seed(&slot.bytes).into();
    assert!(stage_of(&slot.bytes).is_none());
    let mut keys = w.nodes[0].disk.load();
    keys.slots.push(junk(1));
    assert_eq!(runs_to_keep(&keys), [run]);
    let old = w.nodes[0].disk.clone();
    for later in [true, false] {
        w.nodes[0] = Node { disk: old.clone(), ..Node::default() };
        if later {
            w.boot(1, Past::default());
            assert!(whys(&w, 1).contains(&Why::Unreadable) && w.nodes[0].disk.slots.contains_key(&run));
            call(&mut w, 1, |k, env| k.key_final(1, run, env));
        } else {
            w.boot(1, Past { current: Some((1, run)), handover: None });
        }
        let share = w.nodes[0].shares.get(&1).expect("a share");
        assert_eq!(hex::encode(share.group().key()), r.key());
        assert!(!whys(&w, 1).contains(&Why::NoShare));
    }
}

/// The next key is final while the share of the one before is being written.
#[test]
fn two_keys_become_final_in_a_row() {
    let mut w = World::new(3, 2, 7);
    let r = w.finish(1);
    let run = w.run_of(&r).hash();
    let mut outs = w.with(1, |k, env| k.key_final(1, run, env)).expect("up");
    outs.extend(w.with(1, |k, env| k.key_final(2, [2; 32], env)).expect("up"));
    w.carry(1, outs);
    assert!(w.nodes[0].shares.contains_key(&1) && w.nodes[0].disk.slots.contains_key(&run));
}

/// A run the others may know more of is joined only after time on a relay.
#[test]
fn listening_begins_with_the_first_relay() {
    let mut w = World::new(3, 2, 9);
    w.down(3);
    w.nodes[1] = Node::default();
    w.heard = None;
    w.boot(2, Past::default());
    w.pass(7_200);
    assert_eq!(w.current(2), None);
    w.heard = Some(w.now);
    w.pass(270);
    assert_eq!(w.current(2), None);
    w.pass(60);
    assert_eq!(w.current(2), w.current(1));
}

/// Seat 3 starts over while the others are away; they come back each time.
#[test]
fn the_follow_cap_does_not_part_honest_seats() {
    let mut w = World::new(3, 2, 9);
    for i in 1..=6 {
        w.down(1);
        w.down(2);
        call(&mut w, 3, |k, env| k.start_over(env));
        w.pass(300);
        w.nodes.iter_mut().for_each(|n| n.records.clear());
        w.boot(2, Past::default());
        w.pass(900);
        w.boot(1, Past::default());
        w.pass(8 * 3_600);
        let at = [1, 2, 3].map(|s| w.current(s).map(|c| c[0]));
        assert!(at[0] == at[1] && at[1] == at[2], "apart for 8 h after start over {i}: {at:?} {:?}", whys(&w, 3));
    }
}

/// Nine seats that were alone when they started, back one after another.
#[test]
fn nine_seats_come_back_one_by_one() {
    let mut w = World::new(9, 5, 9);
    (1..=9).for_each(|s| w.nodes[s - 1] = Node::default());
    // alone, each starts its own
    for s in (1..=9).rev() {
        w.boot(s, Past::default());
        w.pass(630);
        assert!(w.current(s).is_some());
        w.down(s);
        w.nodes.iter_mut().for_each(|n| n.inbox.clear());
    }
    for s in (1..=9).rev() {
        w.boot(s, Past::default());
        w.pass(420);
    }
    w.pass(6 * 3_600);
    let at: BTreeSet<_> = (1..=9).map(|s| w.current(s)).collect();
    assert_eq!(at.len(), 1, "{:?}", whys(&w, 9));
}

/// Seat `n` lost its store. Seats are up `up` seconds at a time, one after
/// the other or with an overlap, each time a new process; mail waits for them.
fn rarely(n: usize, lost: bool, overlap: u64, seed: u8) -> Option<usize> {
    let mut w = World::new(n, 2, seed);
    (1..=n).for_each(|s| w.down(s));
    w.mailbox = true;
    if lost {
        w.nodes[n - 1] = Node { disk: Disk { lost: true, ..Disk::default() }, ..Node::default() };
    }
    let mut prev: Option<usize> = None;
    for day in 0..80 {
        let s = day % n + 1;
        w.boot(s, Past::default());
        w.pass(overlap.max(30));
        if let Some(p) = prev {
            w.down(p);
        }
        w.pass(900);
        if w.record().is_some() {
            return Some(day);
        }
        prev = Some(s);
    }
    None
}

#[test]
fn a_seat_that_lost_its_store_converges_without_meeting() {
    let mut bad = Vec::new();
    for n in [2, 3] {
        for overlap in [0, 120] {
            for lost in [false, true] {
                let done = rarely(n, lost, overlap, 3);
                if done.is_none() {
                    bad.push((n, lost, overlap));
                }
            }
        }
    }
    assert!(bad.is_empty(), "no key after 80 sessions: {bad:?}");
}

/// K7: `open` before the chain can name a run (`env.run` gives `None`).
#[test]
fn a_run_the_chain_cannot_name_yet_is_kept() {
    let mut w = World::new(3, 2, 7);
    let r = w.finish(1);
    let run = w.run_of(&r).hash();
    let keys = w.nodes[0].disk.load();
    w.nodes[0].machine = Some(KeyRuns::new(1, 3));
    call(&mut w, 1, |k, env| k.open(keys, Past::default(), &Env { run: &|_, _| None, ..*env }));
    assert!(w.nodes[0].disk.slots.contains_key(&run), "{:?}", whys(&w, 1));
}

/// As K6 in random order.
#[test]
fn random_sessions() {
    storms("random sessions", 0..4, |seed| {
        let n = 3;
        let mut w = World::new(n, 2, seed);
        (1..=n).for_each(|s| w.down(s));
        w.mailbox = true;
        let loser = 1 + usize::from(seed) % n;
        w.nodes[loser - 1] = Node { disk: Disk { lost: true, ..Disk::default() }, ..Node::default() };
        for _ in 0..60 {
            let s = 1 + usize::try_from(w.rng.next_u32()).expect("fits") % n;
            w.boot(s, Past::default());
            w.pass(600);
            if w.record().is_some() { return "key"; }
            w.down(s);
        }
        let worn = w.nodes.iter().any(|n| n.notes.iter().any(|x| x.why == Why::NewVote));
        if worn { "worn" } else { "no key" }
    });
}

// --- random -----------------------------------------------------------------

struct Hostile {
    seat: usize,
    heard: Vec<Vec<u8>>,
    deals: BTreeMap<Hash, Vec<molt_daokey::dkg::Dealing>>,
}

impl Hostile {
    /// Sends one seat something it likes.
    fn act(&mut self, w: &mut World) {
        let to = 1 + usize::try_from(w.rng.next_u32()).expect("fits") % w.nodes.len();
        if to == self.seat {
            return;
        }
        let from = u16::try_from(self.seat).expect("small");
        let start = w.nodes[to - 1].machine.as_ref().and_then(KeyRuns::start);
        let run = w.current(to);
        let seen = |w: &mut World, run: Hash, n: usize| {
            let mut rows = vec![molt_net::dip_frames::SeenRow::default(); n];
            for r in &mut rows {
                if w.chance(20) { w.rng.fill_bytes(&mut r.round1); }
                if w.chance(20) { w.rng.fill_bytes(&mut r.transcript); }
                r.attested = w.chance(20);
            }
            Some(molt_net::dip_frames::Seen { run, rows })
        };
        let mut salt = [0; 32];
        w.rng.fill_bytes(&mut salt);
        let n = w.nodes.len();
        let base = KeyBeat { init: 2, gen: 1, challenge: None, closed: BTreeSet::new(), start: None, seen: None };
        let frame = match w.rng.next_u32() % 12 {
            // a start, sometimes the best
            0 => DipFrame::Beat(KeyBeat {
                start: Some(KeyStart { starter: u16::try_from(w.rng.next_u32() % 4 + 1).expect("small"), salt, fresh: BTreeMap::new() }),
                ..base
            }),
            1 => DipFrame::Beat(KeyBeat { closed: run.into_iter().collect(), ..base }),
            2 => DipFrame::Beat(KeyBeat { challenge: Some(salt), start, seen: run.and_then(|r| seen(w, r, n)), ..base }),
            // two first rounds, each to somebody
            3..=7 => {
                let (Some(run), Some(start)) = (run, start) else { return };
                let full = w.chain.diplomacy_run(2, 1, run_nonce(VOTE, &start)).expect("a run");
                let sk = w.b.keys[self.seat - 1].1.clone();
                let sign = |m: &[u8]| <[u8; 64]>::try_from(hex::decode(molt_storage::identity_sign(&sk, m)).expect("hex")).expect("64");
                let which = usize::from(w.chance(30));
                let mut deal = || molt_daokey::dkg::Dealing::start(full.clone(), from, &mut w.rng, sign).expect("deals").stored();
                let two = self.deals.entry(run).or_insert_with(|| vec![deal(), deal()]);
                DipFrame::Round1(run, two[which].round1())
            }
            // an old frame of anybody, as its own
            _ => {
                let Some(b) = (!self.heard.is_empty()).then(|| self.heard[usize::try_from(w.rng.next_u32()).expect("fits") % self.heard.len()].clone()) else { return };
                DipFrame::from_frame(&b).expect("a frame")
            }
        };
        w.nodes[to - 1].inbox.push_back((from, frame.to_frame().expect("fits")));
    }
}

/// Seats go down, crash, find the store busy or failing; some disks go back or
/// away; hostile seats speak beside their own machine. Whatever happens: one
/// first round and one transcript per run, and who attested has its share.
fn storm(n: usize, m: u8, seed: u8, hostile: &[usize], restores: bool) -> &'static str {
    let mut w = World::new(n, m, seed);
    (w.loss, w.double, w.busy) = (15, 20, 10);
    let mut bad: Vec<Hostile> = hostile.iter().map(|s| Hostile { seat: *s, heard: Vec::new(), deals: BTreeMap::new() }).collect();
    let mut touched: BTreeSet<usize> = hostile.iter().copied().collect();
    let mut old: Vec<Disk> = w.nodes.iter().map(|n| n.disk.clone()).collect();
    for step in 0..60 {
        let calm = step > 160;
        for s in 1..=n {
            if !w.up(s) {
                if w.chance(40) || calm {
                    w.boot(s, Past::default());
                }
                continue;
            }
            if calm {
                if w.nodes[s - 1].fail.take().is_some() || w.nodes[s - 1].crash.take().is_some() {
                    w.boot(s, Past::default());
                }
                continue;
            }
            if w.chance(5) { w.down(s); }
            if w.chance(5) { w.nodes[s - 1].crash = Some((w.nodes[s - 1].writes + 1, w.rng.next_u32() % 2 == 0)); }
            if w.chance(5) { old[s - 1] = w.nodes[s - 1].disk.clone(); }
            if restores && w.chance(2) && !hostile.contains(&s) {
                touched.insert(s);
                w.nodes[s - 1].disk = if w.chance(50) { old[s - 1].clone() } else { Disk { lost: true, ..Disk::default() } };
                w.boot(s, Past::default());
            }
        }
        for h in &mut bad {
            let inbox: Vec<_> = w.nodes[h.seat - 1].inbox.iter().map(|(_, b)| b.clone()).collect();
            h.heard.extend(inbox);
            if !calm && step % 6 == 0 { (0..3).for_each(|_| h.act(&mut w)); }
        }
        w.pass(if calm { 600 } else { 120 });
        for (i, node) in w.nodes.iter().enumerate().filter(|(i, _)| !hostile.contains(&(i + 1))) {
            assert!(node.dealt.values().all(|t| t.len() == 1), "seed {seed} seat {} dealt under two transcripts, restored {}", i + 1, touched.contains(&(i + 1)));
            assert!(node.said.values().all(|t| t.len() == 1), "seed {seed} seat {} sent two first rounds, restored {}", i + 1, touched.contains(&(i + 1)));
            // blame
            for note in node.notes.iter().filter(|n| !matches!(n.why, Why::TwoRound1) || !restores) {
                assert!(note.seats.iter().all(|s| hostile.contains(&usize::from(*s))), "seed {seed}: honest seat blamed: {note:?}");
            }
        }
        if let Some(r) = w.record() {
            let run = w.run_of(&r).hash();
            for s in 1..=n {
                if touched.contains(&s) { continue; }
                assert_eq!(w.nodes[s - 1].disk.step(&run), 3, "seed {seed} seat {s} attested and has no share");
            }
            for s in 1..=n {
                if !w.up(s) { w.boot(s, Past::default()); }
                w.busy = 0;
                w.nodes[s - 1].crash = None;
                call(&mut w, s, |k, env| k.key_final(1, run, env));
                if touched.contains(&s) { continue; }
                let share = w.nodes[s - 1].shares.get(&1).unwrap_or_else(|| panic!("seed {seed} seat {s} lost its share: {:?}", w.nodes[s - 1].notes));
                assert_eq!(hex::encode(share.group().key()), r.key());
            }
            return "key";
        }
    }
    let worn = w.nodes.iter().any(|n| n.notes.iter().any(|x| x.why == Why::NewVote));
    if worn { return "worn"; }
    let at: BTreeSet<_> = (1..=n).map(|s| w.current(s)).collect();
    if at.len() == 1 { "stuck in one run" } else { "apart" }
}

fn storms(name: &str, seeds: std::ops::Range<u8>, f: impl Fn(u8) -> &'static str + Sync) {
    let all = std::sync::Mutex::new(BTreeMap::<String, Vec<u8>>::new());
    let seeds: Vec<u8> = seeds.collect();
    for some in seeds.chunks(8) {
        std::thread::scope(|s| {
            for seed in some {
                let (all, f) = (&all, &f);
                s.spawn(move || {
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(*seed)));
                    let what = match r {
                        Ok(w) => w.to_string(),
                        Err(e) => format!("PANIC {}", e.downcast_ref::<String>().cloned().unwrap_or_default()),
                    };
                    all.lock().expect("lock").entry(what).or_default().push(*seed);
                });
            }
        });
    }
    let all = all.into_inner().expect("lock");
    assert!(all.keys().eq(["key"]), "{name}: {all:?}");
}

#[test]
fn storm_honest() { storms("honest n=3", 0..6, |s| storm(3, 2, s, &[], false)); }
#[test]
fn storm_two() { storms("honest n=2", 0..6, |s| storm(2, 2, s, &[], false)); }
#[test]
fn storm_restores() { storms("restores n=4", 0..6, |s| storm(4, 3, s, &[], true)); }
#[test]
fn storm_hostile() { storms("hostile n=4", 0..6, |s| storm(4, 3, s, &[2], false)); }
#[test]
fn storm_two_hostile() { storms("two hostile n=5", 0..4, |s| storm(5, 3, s, &[1, 4], false)); }
