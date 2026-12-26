//! Random plays over the seats' own exchange: frames are lost, seats are away
//! and compare when they are back, one loses its folder, gets an older copy of
//! it or stays away for good. No part goes twice, and the customer's next
//! reply goes out, at once or after a person ended the one before for a reason
//! the doors gave.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::wake::WhyHere;
use molt_net::ext_frames::ExtFrame;

use super::super::order::Dice;
use super::*;

const PARTS: u32 = 4;
const PLAYS: u64 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// Seat c loses its folder.
    Lost,
    /// Seat c gets a copy of before.
    OlderCopy,
    /// Seat a goes and never comes back.
    Gone,
    /// Both: a goes, and c loses its folder.
    GoneAndLost,
}

struct Runner {
    bridge: Bridge,
    began: BTreeMap<String, u64>,
    sent: BTreeSet<(String, u32)>,
    owes: Vec<(String, Step)>,
    lost: bool,
}

struct Play {
    t: Town,
    dice: Dice,
    runners: Vec<Runner>,
    sent: BTreeMap<(String, u32), usize>,
    /// Which machine had leave for a part, and after which reports of the seats'
    /// choice, whether it made use of it or not.
    leave: BTreeMap<(String, u32), (String, Vec<String>)>,
    /// Seat a is gone.
    gone: bool,
    /// The seats that hear only every third frame.
    deaf: BTreeSet<String>,
    /// The lists of seat a come through, and none of its records.
    mute: bool,
    copy: tempfile::TempDir,
}

fn is_up(t: &Town, name: &str) -> bool {
    t.w.seats.iter().any(|s| s.name == name && s.up)
}

impl Play {
    fn new(seed: u64) -> (Self, String) {
        let (mut t, bridge) = Town::served();
        let id = t.decided(1, "in parts", &[]);
        t.gate();
        t.lead = 1;
        let first = Runner { bridge, began: BTreeMap::new(), sent: BTreeSet::new(), owes: vec![], lost: false };
        let copy = tempfile::tempdir().expect("a place");
        (Self { t, dice: Dice::of(seed), runners: vec![first], sent: BTreeMap::new(), leave: BTreeMap::new(), gone: false, deaf: BTreeSet::new(), mute: false, copy }, id)
    }

    fn live(&mut self, secs: usize) {
        for _ in 0..secs {
            let (deaf, mute, dice) = (&self.deaf, self.mute, &mut self.dice);
            let is_record = |f: &[u8]| matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_)));
            self.t.beat_with(|from, to, f| !(mute && from == "a" && is_record(f)) && (!deaf.contains(to) || dice.one_in(3)));
            self.t.talk();
        }
    }

    fn up(&self) -> Vec<&'static str> {
        ABC.into_iter().filter(|n| is_up(&self.t, n)).collect()
    }

    fn dir(&self) -> std::path::PathBuf {
        self.t.w.seats[2].dir.join(Book::Bots.as_str())
    }

    fn keep_copy(&mut self) {
        let now = self.t.w.now;
        let st = &mut self.t.w.seats[2].st;
        if st.with_ext::<Bots, _>(|st, o| st.ext_write(o, now)) == Some(true) {
            copy_all(&self.dir(), self.copy.path());
        }
    }

    fn all_up(&mut self) {
        let blocks = self.t.w.seats.iter().find(|s| s.up).expect("one").st.chain.blocks.clone();
        self.deaf.clear();
        for s in self.t.w.seats.iter_mut().filter(|s| !(s.up || self.gone && s.name == "a")) {
            s.st.adopt_chain(blocks.clone());
            s.up = true;
        }
    }

    fn strikes(&mut self, fault: Fault) {
        self.all_up();
        match fault {
            Fault::Gone => {
                self.t.up("bc");
                self.gone = true;
            }
            Fault::Lost | Fault::GoneAndLost => {
                if fault == Fault::GoneAndLost {
                    self.t.up("bc");
                    self.gone = true;
                }
                let st = &mut self.t.w.seats[2].st;
                st.ext_bots.open = None;
                st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
            }
            Fault::OlderCopy => {
                self.set_back();
                // whoever knows better is heard, that is asked of the operator
                self.live(5);
            }
        }
    }

    fn set_back(&mut self) {
        let st = &mut self.t.w.seats[2].st;
        assert_eq!(st.with_ext::<Bots, _>(|st, o| st.ext_write(o, st.presence_now())), Some(true));
        st.ext_bots.open = None;
        std::fs::remove_dir_all(self.dir()).expect("gone");
        copy_all(self.copy.path(), &self.dir());
    }

    /// Seats a and c named a beginning and its first part is out. Then c gets
    /// an older copy, b knows no more than that, and what a has takes its
    /// time: the next machine comes first.
    fn opens_with_an_older_copy(&mut self, id: &str) -> Option<String> {
        self.keep_copy();
        self.t.up("ac");
        for _ in 0..2 {
            assert_eq!(self.act("a", id), None);
            self.live(3);
        }
        assert_eq!(self.sent.len(), 1, "the first part is out");
        self.t.lead = 0;
        self.runners[0].lost = true;
        let bridge = self.t.takes_over(&self.runners[0].bridge);
        self.runners.push(Runner { bridge, began: BTreeMap::new(), sent: BTreeSet::new(), owes: vec![], lost: false });
        self.set_back();
        self.all_up();
        self.t.lead = 1;
        self.mute = true;
        let mut wrong = None;
        for _ in 0..40 {
            self.live(1);
            wrong = wrong.or_else(|| self.act("c", id)).or_else(|| self.act("b", id));
        }
        self.mute = false;
        self.live(100);
        wrong
    }

    /// The runner the chain names.
    fn present(&mut self) -> usize {
        let group = &self.t.w.seats[1].st.chain.consulate.group;
        let pk = molt_core::consulate::bots::bot_of(group, BOT).and_then(|b| b.machine).expect("one").pk;
        self.runners.iter().position(|r| r.bridge.machine.1 == pk).expect("one of them")
    }

    /// The beginning and the result before `part`, as most seats name them.
    fn before(&mut self, name: &str, id: &str, part: u32) -> Vec<String> {
        let marks: Vec<Vec<String>> = ABC.into_iter().map(|by| self.t.vouches(name, by, id)).collect();
        let most = |place: usize| {
            let named: Vec<&String> = marks.iter().filter_map(|m| m.get(place)).collect();
            named.iter().find(|x| named.iter().filter(|y| y == x).count() >= 2).map(|x| (*x).clone())
        };
        [0, usize::try_from(part).expect("few")].into_iter().map(|place| most(place).expect("no leave without it")).collect()
    }

    /// The present machine looks at the door of `name` and does what the
    /// contract says; `Some`: a part went twice.
    fn act(&mut self, name: &str, id: &str) -> Option<String> {
        let n = self.present();
        let v = self.runners[n].bridge.action(self.t.st(name), id).ok()?;
        let now = self.t.w.now;
        let pk = self.runners[n].bridge.machine.1.clone();
        if let ActionView { stop: None, next: Some(part), begun: Some(_), .. } = &v {
            let is = (pk, self.before(name, id, *part));
            let was = self.leave.entry((id.to_string(), *part)).or_insert_with(|| is.clone());
            if *was != is {
                return Some(format!("leave for part {part} to {was:?} and at {name} to {is:?}"));
            }
        }
        let r = &mut self.runners[n];
        match v {
            ActionView { stop: None, begun: None, .. } => {
                let at = *r.began.entry(id.to_string()).or_insert(now);
                drop(r.bridge.report_of(self.t.st(name), id, at, begun(usize::try_from(PARTS).expect("few"))));
            }
            ActionView { stop: None, next: Some(part), begun: Some(by), .. } => {
                let is_other = by.machine == r.bridge.machine.1 && r.began.get(id) != Some(&by.at);
                if is_other || !r.sent.insert((id.to_string(), part)) {
                    return None;
                }
                r.owes.push((id.to_string(), accepted(part)));
                let other = self.sent.insert((id.to_string(), part), n)?;
                return Some(format!("part {part} by machine {other} and by machine {n} at {name}"));
            }
            ActionView { stop: Some(Stop::Uncertain), results, .. } => {
                let part = (0..PARTS).find(|p| !matches!(results.get(p), Some(PartResult::Accepted { .. } | PartResult::Refused { .. })))?;
                let key = (id.to_string(), part);
                if r.sent.contains(&key) {
                    return None;
                }
                let step = if self.sent.contains_key(&key) { accepted(part) } else { Step::Refused { part, reason: x("not there") } };
                drop(r.bridge.report(self.t.st(name), id, step));
            }
            _ => {}
        }
        None
    }

    fn tell(&mut self, n: usize, name: &str) {
        let Some((id, step)) = self.runners[n].owes.first().cloned().filter(|_| !self.runners[n].lost) else { return };
        if self.runners[n].bridge.report(self.t.st(name), &id, step).is_ok() {
            self.runners[n].owes.remove(0);
        } else if let Some(at) = self.runners[n].began.get(&id).copied() {
            drop(self.runners[n].bridge.report_of(self.t.st(name), &id, at, begun(usize::try_from(PARTS).expect("few"))));
        }
    }

    fn new_machine(&mut self) {
        self.all_up();
        self.live(2);
        let n = self.present();
        // one of before comes back with its disk
        let before = (0..self.runners.len()).rev().find(|i| *i != n && !self.runners[*i].lost);
        if let Some(back) = before.filter(|_| self.dice.one_in(2)) {
            let b = &self.runners[back].bridge;
            let run = Machine { key: b.key.clone(), pk: b.machine.1.clone() };
            return self.t.runs(run);
        }
        self.runners[n].lost = self.dice.one_in(2);
        let bridge = self.t.takes_over(&self.runners[n].bridge);
        self.runners.push(Runner { bridge, began: BTreeMap::new(), sent: BTreeSet::new(), owes: vec![], lost: false });
    }

    fn step(&mut self, id: &str) -> Option<String> {
        let up = self.up();
        let name = up[self.dice.below(up.len())];
        match self.dice.below(20) {
            0..=8 => return self.act(name, id),
            9..=11 => {
                let n = self.dice.below(self.runners.len());
                self.tell(n, name);
            }
            12 if self.runners.len() < 4 && self.dice.one_in(2) => self.new_machine(),
            // a clock is set, by hours
            13 if self.dice.one_in(3) => {
                let seat = self.dice.below(3);
                self.t.w.seats[seat].ahead = [0, 0, 10_000, -10_000, 40_000, -40_000][self.dice.below(6)];
            }
            13 if !self.gone && up.len() == 3 => {
                let away = self.dice.below(3);
                self.t.w.seats[away].up = false;
            }
            14 | 15 => self.all_up(),
            16 => {
                self.deaf.insert(name.to_string());
            }
            _ => {
                let secs = 1 + self.dice.below(40);
                self.live(secs);
            }
        }
        self.live(1);
        None
    }

    /// Everybody but who is gone hears the others: the reply gets to its end.
    fn ends(&mut self, id: &str) -> Option<String> {
        self.all_up();
        self.t.w.seats.iter_mut().for_each(|s| s.ahead = 0);
        let up = self.up();
        for round in 0..40 {
            for name in &up {
                if let Some(why) = self.act(name, id) {
                    return Some(why);
                }
                self.live(2);
                let n = self.present();
                (0..2).for_each(|_| self.tell(n, name));
                self.live(2);
            }
            let n = self.present();
            let views: Vec<ActionView> = up.iter().filter_map(|name| self.runners[n].bridge.action(self.t.st(name), id).ok()).collect();
            // the door of a store that never caught up stays shut
            if !views.is_empty() && views.iter().all(|v| v.state.is_ended()) {
                return None;
            }
            if round < 30 {
                self.live(10);
                continue;
            }
            // a person looks, and ends it for a reason a door gives
            let able = up.iter().filter(|name| self.t.st(name).bots_why_here(id) != Some(WhyHere::MemoryLost)).count();
            let forgot = able < 2;
            let reason = views.iter().any(|v| matches!(v.stop, Some(Stop::Contradicts | Stop::Uncertain)));
            if !forgot && !reason {
                return Some(format!("no end and no reason, {able} able: {:?}", views.iter().map(|v| (v.stop, v.next)).collect::<Vec<_>>()));
            }
            for name in &up {
                drop(self.runners[n].bridge.report(self.t.st(name), id, Step::Cancelled));
            }
            self.live(10);
        }
        Some("no end".to_string())
    }

    /// One seat that is up writes the customer's next reply, another votes.
    fn next(&mut self) -> Result<String, String> {
        self.live(100);
        let up = self.up();
        let by = self.dice.below(up.len());
        let (by, other) = (up[by], up[(by + 1) % up.len()]);
        let mut why = String::new();
        for _ in 0..40 {
            let until = self.t.w.now + 5 * DAY;
            match self.t.w.st(by).bots_answer(&person(1), &[], "the next", until) {
                Ok(Told::Proposed { id, .. }) => {
                    let last = self.t.w.st(by).proposals[&id.0].payload["version"].as_str().expect("a version").to_string();
                    self.live(100);
                    self.t.w.st(other).cmd_approve(id, None).map_err(|e| format!("{other} does not sign: {e}"))?;
                    self.live(5);
                    let is_on = |t: &mut Town| molt_core::consulate::bots::replies(&t.w.st(by).chain.consulate.group).iter().any(|r| r.1.version == last);
                    if !is_on(&mut self.t) {
                        return Err(format!("no block at {by}"));
                    }
                    self.t.gate();
                    return Ok(last);
                }
                Ok(told) => panic!("{told:?}"),
                Err(e) => why = e.to_string(),
            }
            self.live(30);
        }
        Err(format!("{by} cannot write: {why}"))
    }
}

fn plays(fault: Fault) {
    let mut bad = Vec::new();
    let mut whole = 0;
    for seed in 1..=PLAYS {
        let (mut p, id) = Play::new(seed);
        let (copy, strike) = (p.dice.below(40), 40 + p.dice.below(40));
        p.keep_copy();
        let play = |p: &mut Play| -> Option<String> {
            // chance alone seldom does
            if fault == Fault::OlderCopy && seed % 4 == 0 {
                if let Some(why) = p.opens_with_an_older_copy(&id) {
                    return Some(why);
                }
            }
            for n in 0..120 {
                if n == copy {
                    p.keep_copy();
                }
                if n == strike {
                    p.strikes(fault);
                }
                if let Some(why) = p.step(&id) {
                    return Some(why);
                }
            }
            if let Some(why) = p.ends(&id) {
                return Some(why);
            }
            let next = match p.next() {
                Ok(next) => next,
                Err(why) => return Some(why),
            };
            if let Some(why) = p.ends(&next) {
                return Some(format!("the next one: {why}"));
            }
            let went = (0..PARTS).filter(|part| p.sent.contains_key(&(next.clone(), *part))).count();
            (went != usize::try_from(PARTS).expect("few")).then(|| format!("the next one: {went} parts"))
        };
        let why = play(&mut p);
        whole += usize::from((0..PARTS).all(|part| p.sent.contains_key(&(id.clone(), part))));
        bad.extend(why.map(|why| format!("seed {seed}: {why}")));
    }
    println!("{fault:?}: {whole} of {PLAYS} first replies whole");
    assert!(bad.is_empty(), "{} of {PLAYS}\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn a_lost_folder_sends_nothing_twice() {
    plays(Fault::Lost);
}

#[test]
fn an_older_copy_sends_nothing_twice() {
    plays(Fault::OlderCopy);
}

#[test]
fn a_seat_gone_for_good_holds_nothing_up() {
    plays(Fault::Gone);
}

#[test]
fn a_loss_beside_a_seat_gone_for_good_holds_nothing_up() {
    plays(Fault::GoneAndLost);
}
