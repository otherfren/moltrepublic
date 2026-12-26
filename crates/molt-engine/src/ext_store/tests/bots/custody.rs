//! No part goes twice, and nothing waits for good: random plays with one reply
//! and honest bridges, one machine after another. A machine writes down what it sends and tells the truth,
//! is lost with what it knew, or comes back with it; the seats lose blocks and
//! get them back, delete, stop between two writes and hear marks of before.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::door::{ActionView, Stop};
use molt_core::ext_store::bots::{report_name, DeliveryState, PartResult};
use molt_core::ChainBlock;

use super::bridge::Bridge;
use super::order::Dice;
use super::*;

const PARTS: u32 = 12;
const PLAYS: u64 = 24;

/// What may happen beside the bridges and the doors.
#[derive(Debug, Clone, Copy, Default)]
struct Ways {
    /// The reply's generation goes from a seat's chain and comes back.
    branch: bool,
    /// So long that the seat deletes the reply.
    long: bool,
    /// A seat stops with only what it had written.
    crash: bool,
}

/// One machine of the bot, as its own disk has it.
struct Runner {
    key: String,
    machine: Machinery,
    began: Option<u64>,
    sent: BTreeSet<u32>,
    /// What it did and told nobody yet.
    owes: Vec<Step>,
    /// Never heard of again.
    lost: bool,
    /// Seconds its clock is ahead.
    ahead: u64,
}

struct Play {
    /// The id of an API key for each machine to come.
    keys: Vec<String>,
    t: Town,
    dice: Dice,
    ways: Ways,
    id: String,
    main: Vec<ChainBlock>,
    /// The chain without the reply's generation.
    without: Vec<ChainBlock>,
    /// Blocks of the main chain each seat has; `None`: it is on the other.
    at: Vec<Option<usize>>,
    draft: BotRecord,
    /// The bot as the main chain has it.
    bot: BotSet,
    runners: Vec<Runner>,
    /// Which of them sent each part.
    sent: BTreeMap<u32, usize>,
    /// Marks that left their seats.
    marks: Vec<BotRecord>,
    aged: u32,
    /// One in so many times a seat hears another.
    quiet: usize,
}

/// Some plays open as the fault once came about: chance alone seldom does.
fn fixed(ways: Ways, seed: u64) -> bool {
    !ways.crash && seed % 4 == 0
}

impl Play {
    fn new(seed: u64, ways: Ways) -> Self {
        let mut t = Town::new();
        // one for each machine
        let mut keys = vec![t.w.key.id().to_string()];
        for _ in 0..7 {
            let key = ConsulateKey::draw().expect("random");
            t.w.commit(key_set(&key));
            keys.push(key.id().to_string());
        }
        let without = t.w.b.blocks.clone();
        t.change(1, CustomerState::Blocked);
        t.change(1, CustomerState::Active);
        let d = t.draft("b", 1, "in parts");
        let op = t.reply(&d, &[], NEVER);
        t.w.commit(val(ConsulateOp::Reply(op)));
        for (from, to) in [("b", "a"), ("a", "b"), ("b", "c")] {
            t.send(from, to, &[BotRecord::Reply(d.clone())]);
        }
        t.w.finalize();
        t.run(5);
        let main = t.w.b.blocks.clone();
        let first = Runner { key: keys[0].clone(), machine: t.machine.clone(), began: None, sent: BTreeSet::new(), owes: vec![], lost: false, ahead: 100 };
        let mut dice = Dice::of(seed);
        let (quiet, soon) = (1 + dice.below(4), dice.one_in(2));
        let mut p = Self {
            bot: t.bot(), quiet, dice, ways, id: d.version.clone(), at: vec![Some(main.len()); 3], main, without, draft: BotRecord::Reply(d),
            runners: vec![first], sent: BTreeMap::new(), marks: vec![], aged: 0, keys, t,
        };
        if soon && !fixed(ways, seed) {
            p.new_machine();
        }
        p
    }

    fn bridge(&self, n: usize) -> Bridge {
        Bridge { key: self.runners[n].key.clone(), machine: self.runners[n].machine.clone(), ..Bridge::of(&self.t) }
    }

    fn sweep(&mut self, i: usize) {
        self.t.meet();
        let now = self.t.w.now;
        let st = &mut self.t.w.seats[i].st;
        st.ext_tick(now);
        st.ext_beat::<Bots>(now);
        // no store of a play is set back: there is nothing to compare, and the
        // next beat looks at everything
        let o = self.t.open(ABC[i]);
        (o.level, o.met, o.swept_at) = (true, true, 0);
        self.t.w.seats[i].st.ext_beat::<Bots>(now);
        let o = self.t.open(ABC[i]);
        (o.level, o.met) = (true, true);
    }

    fn write(&mut self, i: usize) {
        let now = self.t.w.now;
        assert_eq!(self.t.w.seats[i].st.with_ext::<Bots, _>(|st, o| st.ext_write(o, now)), Some(true));
        let own = |r: &BotRecord| matches!(r, BotRecord::Mark(m) if m.by == ABC[i]);
        let new: Vec<BotRecord> = self.t.records(ABC[i], &self.id).into_iter().filter(own).filter(|r| !self.marks.contains(r)).collect();
        self.marks.extend(new);
    }

    /// The machine that runs the bot by the chain of seat `i`.
    fn present(&self, i: usize) -> usize {
        let group = &self.t.w.seats[i].st.chain.consulate.group;
        let pk = molt_core::consulate::bots::bot_of(group, BOT).and_then(|b| b.machine).expect("one").pk;
        self.runners.iter().position(|r| r.machine.1 == pk).expect("one of them")
    }

    /// The bridge whose machine runs the bot looks at the door of seat `i` and
    /// does what the contract says. `Some`: a part went twice.
    fn act(&mut self, i: usize) -> Option<String> {
        self.t.meet();
        let n = self.present(i);
        let (b, now) = (self.bridge(n), self.t.w.now);
        let Ok(v) = b.action(self.t.w.st(ABC[i]), &self.id) else { return None };
        self.write(i);
        match v {
            ActionView { stop: None, begun: None, .. } => {
                let ahead = self.runners[n].ahead;
                let at = *self.runners[n].began.get_or_insert(now + ahead);
                drop(b.report_of(self.t.w.st(ABC[i]), &self.id, at, begun(usize::try_from(PARTS).expect("few"))));
            }
            ActionView { stop: None, next: Some(part), begun: Some(by), .. } => {
                let r = &mut self.runners[n];
                if by.machine == r.machine.1 && r.began != Some(by.at) || !r.sent.insert(part) {
                    return None;
                }
                r.owes.push(if self.dice.one_in(6) { Step::Refused { part, reason: x("no") } } else { accepted(part) });
                if let Some(other) = self.sent.insert(part, n) {
                    return Some(format!("part {part} by machine {other} and by machine {n} at {}", ABC[i]));
                }
            }
            // the operator looks, at the bot's present bridge
            ActionView { stop: Some(Stop::Uncertain), results, .. } => {
                let part = (0..PARTS).find(|p| !matches!(results.get(p), Some(PartResult::Accepted { .. } | PartResult::Refused { .. })))?;
                if self.runners[n].sent.contains(&part) {
                    return None;
                }
                let step = if self.sent.contains_key(&part) { accepted(part) } else { Step::Refused { part, reason: x("not there") } };
                drop(b.report(self.t.w.st(ABC[i]), &self.id, step));
            }
            _ => {}
        }
        None
    }

    /// Some machine, of now or before, tells at seat `i` what it did.
    fn tell(&mut self, i: usize) {
        let n = self.dice.below(self.runners.len());
        if self.runners[n].lost {
            return;
        }
        self.t.meet();
        let b = self.bridge(n);
        let r = &self.runners[n];
        if let Some(at) = r.began.filter(|_| r.owes.is_empty() || self.dice.one_in(4)) {
            drop(b.report_of(self.t.w.st(ABC[i]), &self.id, at, begun(usize::try_from(PARTS).expect("few"))));
        } else if let Some(step) = self.runners[n].owes.first().cloned() {
            if b.report(self.t.w.st(ABC[i]), &self.id, step).is_ok() {
                self.runners[n].owes.remove(0);
            }
        }
        self.write(i);
    }

    /// Seat `i` gets some of what another one holds, in any order.
    fn gossip(&mut self, i: usize, all: bool) {
        let from = (i + 1 + self.dice.below(2)) % 3;
        self.gossip_from(from, i, all);
    }

    fn gossip_from(&mut self, from: usize, i: usize, all: bool) {
        self.write(from);
        let mut held = self.t.records(ABC[from], &self.id);
        while !held.is_empty() {
            let r = held.swap_remove(self.dice.below(held.len()));
            if all || self.dice.one_in(2) {
                self.t.send(ABC[from], ABC[i], &[r]);
            }
        }
    }

    fn new_machine(&mut self) {
        let n = u8::try_from(self.runners.len()).expect("few");
        let machine = derive_identity_key(&[100 + n; 32], "machine");
        let key = self.keys[usize::from(n)].clone();
        let run = Machine { key: key.clone(), pk: machine.1.clone() };
        let bot = &self.bot;
        let set = BotSet { rev: bot.rev + 1, past: bot.past_with(Some(&run)), machine: Some(run), ..bot.clone() };
        self.bot = set.clone();
        self.t.w.next += 1;
        let next = self.t.w.next;
        self.t.w.b.commit(applied(next, val(ConsulateOp::BotSet(set))), &ABC[..2]);
        self.main = self.t.w.b.blocks.clone();
        let gone = self.dice.one_in(2);
        self.runners.last_mut().expect("one before").lost = gone;
        let ahead = u64::try_from(self.dice.below(100)).expect("few");
        self.runners.push(Runner { key, machine, began: None, sent: BTreeSet::new(), owes: vec![], lost: false, ahead });
    }

    fn stand(&mut self, i: usize, at: Option<usize>) {
        let blocks = at.map_or_else(|| self.without.clone(), |n| self.main[..n].to_vec());
        self.t.w.seats[i].st.adopt_chain(blocks);
        self.at[i] = at;
        self.sweep(i);
    }

    /// Seats a and b named a beginning, and its first part is out. Then b loses
    /// the block for a while, hears an old mark of its own, and after that of
    /// the next machine's beginning, at c.
    fn opens_with_a_branch(&mut self) -> Option<String> {
        self.sweep(1);
        self.write(1);
        let old = self.marks.iter().find(|m| matches!(m, BotRecord::Mark(m) if m.by == "b")).cloned();
        assert!(old.is_some(), "a mark of before");
        let mut wrong = self.act(0);
        self.tells(0, 1);
        self.tells(1, 0);
        wrong = wrong.or_else(|| self.act(0));
        assert!(self.sent.contains_key(&0), "the first part is out");
        self.new_machine();
        self.runners[1].ahead = 0;
        [0, 2].into_iter().for_each(|i| self.stand(i, Some(self.main.len())));
        wrong = wrong.or_else(|| self.act(2));
        self.sweep(2);
        self.write(2);
        self.stand(1, None);
        self.t.send("c", "b", &old.into_iter().collect::<Vec<_>>());
        // the block and the other beginning come in one go
        self.t.w.seats[1].st.adopt_chain(self.main.clone());
        self.at[1] = Some(self.main.len());
        let held = self.t.records("c", &self.id);
        self.t.send("c", "b", &held);
        self.settles();
        self.tells(1, 2);
        wrong.or_else(|| self.act(2))
    }

    /// The start of what each seat names, as seat a has it.
    fn named(&mut self) -> Vec<(String, Vec<String>)> {
        let short = |m: Mark| (m.by, m.released.iter().map(|n| n[..4].to_string()).collect());
        self.t.records("a", &self.id).into_iter().filter_map(|r| if let BotRecord::Mark(m) = r { Some(short(m)) } else { None }).collect()
    }

    /// The first machine is lost with part 0, the second told the operator's
    /// word on it and is lost with part 1; the third looks.
    fn opens_with_three_machines(&mut self) -> Option<String> {
        let mut wrong = self.act(0);
        self.shares();
        for _ in 0..2 {
            wrong = wrong.or_else(|| self.act(0));
            self.new_machine();
            (0..3).for_each(|i| self.stand(i, Some(self.main.len())));
            self.settles();
            // the word on what is in doubt
            wrong = wrong.or_else(|| self.act(0));
            self.shares();
        }
        assert!(self.sent.len() >= 2, "both are out");
        wrong.or_else(|| self.act(0))
    }

    fn reports_at(&mut self, i: usize) -> BTreeSet<String> {
        self.t.records(ABC[i], &self.id).into_iter().filter_map(|r| if let BotRecord::Report(r) = r { Some(report_name(&r)) } else { None }).collect()
    }

    fn shares(&mut self) {
        for (from, to) in [(0, 1), (1, 2), (2, 1), (1, 0)] {
            self.tells(from, to);
        }
    }

    /// Everything seat `from` holds of the reply reaches seat `to`.
    fn tells(&mut self, from: usize, to: usize) {
        self.sweep(from);
        self.write(from);
        let held = self.t.records(ABC[from], &self.id);
        self.t.send(ABC[from], ABC[to], &held);
    }

    fn step(&mut self) -> Option<String> {
        let i = self.dice.below(3);
        self.t.w.now += 1;
        self.t.w.see();
        match self.dice.below(20) {
            0..=6 => return self.act(i),
            7..=9 => self.tell(i),
            10..=13 if self.dice.one_in(self.quiet) => self.gossip(i, false),
            15 if !self.marks.is_empty() => {
                let late = self.marks[self.dice.below(self.marks.len())].clone();
                self.t.send(ABC[(i + 1) % 3], ABC[i], &[late]);
            }
            // best while the one before is in the middle of a part
            16 if self.runners.len() < 7 && (self.dice.one_in(4) || self.runners.last().is_some_and(|r| !r.owes.is_empty())) => self.new_machine(),
            13 | 14 | 17 => {
                if let Some(at) = self.at[i].filter(|n| *n < self.main.len()) {
                    self.stand(i, Some(at + 1));
                }
                self.settles();
            }
            18 if self.ways.branch => match self.at[i] {
                Some(_) if self.dice.one_in(2) => {
                    self.stand(i, None);
                    let others = [(i + 1) % 3, (i + 2) % 3];
                    for j in others {
                        self.tells(i, j);
                        self.write(j);
                    }
                    let kept = self.reports_at(i);
                    let holds = |p: &mut Self, j: usize| p.at[j].is_some() && kept.is_subset(&p.reports_at(j));
                    if self.ways.long && self.aged < 6 && others.into_iter().any(|j| holds(self, j)) {
                        self.aged += 1;
                        for secs in [61, RETENTION, 61] {
                            self.t.w.now += secs;
                            self.t.w.see();
                            self.sweep(i);
                        }
                        assert_eq!(self.t.life(ABC[i], &self.id), None, "deleted");
                    }
                }
                Some(_) => {}
                None => self.comes_back(i),
            },
            19 if self.ways.crash => {
                self.t.w.seats[i].st.ext_bots.open = None;
                self.sweep(i);
            }
            _ => self.sweep(i),
        }
        None
    }

    /// A final block, once every seat is at the head.
    fn settles(&mut self) {
        if self.at.iter().all(|at| *at == Some(self.main.len())) {
            self.t.w.finalize();
        }
    }

    fn comes_back(&mut self, i: usize) {
        self.stand(i, Some(self.main.len()));
        let draft = self.draft.clone();
        self.t.send(ABC[(i + 1) % 3], ABC[i], &[draft]);
        self.sweep(i);
    }

    /// Everybody is back and hears everything.
    fn meets(&mut self) {
        for i in 0..3 {
            self.comes_back(i);
        }
        self.settles();
        for _ in 0..3 {
            for i in 0..3 {
                // a store looks at everything once a minute
                self.t.w.now += 25;
                self.t.w.see();
                for from in [(i + 1) % 3, (i + 2) % 3] {
                    self.gossip_from(from, i, true);
                }
                self.sweep(i);
            }
        }
    }

    /// With every seat up the machine of now gets to an end, or a person is
    /// asked: none of it waits for a seat.
    fn ends(&mut self) -> Option<String> {
        for _ in 0..200 {
            self.meets();
            for i in 0..3 {
                if let Some(why) = self.act(i) {
                    return Some(why);
                }
            }
            self.meets();
            let n = self.present(0);
            while let Some(step) = self.runners[n].owes.first().cloned() {
                self.t.meet();
                let told = self.bridge(n).report(self.t.w.st("a"), &self.id, step);
                if told.is_err() {
                    return Some(format!("machine {n} may not tell what it did: {told:?}"));
                }
                self.runners[n].owes.remove(0);
            }
            self.meets();
            self.t.meet();
            let b = self.bridge(n);
            let views = ABC.map(|name| b.action(self.t.w.st(name), &self.id));
            if views.iter().any(Result::is_err) {
                return Some(format!("not at every door: {:?}", views.map(|v| v.err())));
            }
            let views = views.map(|v| v.expect("seen"));
            if views.iter().any(|v| (&v.state, &v.stop, &v.begun, &v.results) != (&views[0].state, &views[0].stop, &views[0].begun, &views[0].results)) {
                return Some(format!("the doors differ: {:?}", views.map(|v| (v.state, v.stop, v.next, v.begun.map(|b| (b.machine[..4].to_string(), b.at)), v.results))));
            }
            match &views[0] {
                v if v.state == DeliveryState::Done => return None,
                // two beginnings: a person ends it
                v if v.stop == Some(Stop::Contradicts) => return None,
                v if matches!(v.stop, Some(Stop::Seats { .. })) => return Some(format!("waits for seats: {:?} {:?} {:?}", v.stop, v.next, self.named())),
                // so do results the seats never agree on
                v if v.stop == Some(Stop::Uncertain) && v.next.is_some() => return None,
                _ => {}
            }
        }
        Some("no end".to_string())
    }
}

fn plays(ways: Ways) {
    let (mut bad, mut sent, mut done) = (Vec::new(), 0, 0);
    for seed in 1..=PLAYS {
        let mut p = Play::new(seed, ways);
        let opened = match (fixed(ways, seed), ways.branch) {
            (true, true) => p.opens_with_a_branch(),
            (true, false) => p.opens_with_three_machines(),
            _ => None,
        };
        let wrong = opened.or_else(|| (0..240).find_map(|_| p.step())).or_else(|| p.ends());
        done += usize::from(p.sent.len() == usize::try_from(PARTS).expect("few"));
        bad.extend(wrong.map(|why| format!("seed {seed}: {why}")));
        sent += p.sent.len();
    }
    println!("{ways:?}: {sent} parts went out, {done} replies whole, {} wrong", bad.len());
    assert!(bad.is_empty(), "{} of {PLAYS}\n{}", bad.len(), bad.join("\n"));
    assert!(sent >= 180, "{sent} parts went out: too few to show anything");
}

/// Whoever told the last result, the machine that may have gone on is asked.
#[test]
fn no_part_goes_twice_between_three_machines() {
    plays(Ways::default());
}

/// The reply is set aside and comes back, and marks of before with it.
#[test]
fn no_part_goes_twice_around_a_branch() {
    plays(Ways { branch: true, ..Ways::default() });
}

#[test]
fn no_part_goes_twice_after_a_deletion() {
    plays(Ways { branch: true, long: true, ..Ways::default() });
}

#[test]
fn no_part_goes_twice_after_a_crash() {
    plays(Ways { crash: true, ..Ways::default() });
}

#[test]
fn no_part_goes_twice_whatever_happens() {
    plays(Ways { branch: true, long: true, crash: true });
}
