//! What a seat shows, signs, keeps and drops follows from the records it
//! holds and from the chain, never from the order they came in: random plays,
//! dealt to every seat in another order, with sweeps, restarts, side branches
//! and long pauses between.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bots::{closed_event, customer_of};
use molt_core::consulate::decision_of;
use molt_core::ext_store::bots::{delivery, DeliveryState};

use super::*;

/// The next number of a play; the same for the same seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).expect("small") % n
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Move {
    Event,
    ManyContents,
    ManyIntakes,
    Reply,
    Report,
    ManyReports,
    Discard,
    Customer,
    OffAndOn,
    Hold,
    Notes,
    Contact,
    Secret,
    SecondBot,
    EndSecondBot,
}

use Move::*;

const ALL: &[Move] = &[
    Event, Event, Event, ManyContents, ManyIntakes, Reply, Reply, Report, Report, ManyReports, Discard, Customer, OffAndOn,
    Hold, Notes, Contact, Secret, SecondBot, EndSecondBot,
];

const SECOND: &str = "00000000000000b2";

struct Play {
    t: Town,
    dice: Dice,
    moves: &'static [Move],
    /// What each seat has still to get, and from which round on.
    due: Vec<Vec<(usize, BotRecord)>>,
    /// Blocks each seat has.
    at: Vec<usize>,
    round: usize,
    said: u32,
    events: Vec<EventRecord>,
    /// Replies on the chain, or displaced from it.
    replies: Vec<ReplyText>,
    /// What each seat is asked to sign in the end.
    votes: Vec<(ReplyText, Vec<EventRecord>)>,
}

impl Play {
    fn new(seed: u64, moves: &'static [Move]) -> Self {
        let mut t = Town::new();
        t.lead = 2;
        t.admit(2);
        t.run(1);
        let at = vec![t.w.b.blocks.len(); 3];
        let dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        Self { t, dice, moves, due: vec![Vec::new(); 3], at, round: 0, said: 0, events: vec![], replies: vec![], votes: vec![] }
    }

    /// Hands a record to every seat, some rounds later to some.
    fn tell(&mut self, r: &BotRecord) {
        for i in 0..3 {
            let late = if self.dice.one_in(3) { self.dice.below(4) } else { 0 };
            self.due[i].push((self.round + late, r.clone()));
        }
    }

    fn commit(&mut self, op: ConsulateOp) {
        self.commit_as(op, None);
    }

    fn commit_as(&mut self, op: ConsulateOp, id: Option<u64>) {
        self.t.w.next += 1;
        let id = id.unwrap_or(self.t.w.next);
        let block = self.t.w.b.commit(applied(id, val(op)), &ABC[..2]);
        self.t.w.seats[2].st.receive_block(block);
        self.at[2] += 1;
    }

    fn group(&self) -> &[(u64, Value)] {
        &self.t.w.seats[2].st.chain.consulate.group
    }

    fn is_open(&self, e: &EventRecord) -> bool {
        let id = e.event.said.id();
        let c = customer_of(self.group(), &e.event.said.customer).map(|(_, c)| c);
        c.is_some_and(|c| c.gen == e.event.said.gen && c.state == CustomerState::Active)
            && closed_event(self.group(), &id).is_none()
            && decision_of(self.group(), &id).is_none()
    }

    fn open_events(&self, n: u64) -> Vec<EventRecord> {
        self.events.iter().filter(|e| e.event.said.customer == person(n) && self.is_open(e)).cloned().collect()
    }

    fn is_active(&self, n: u64) -> bool {
        self.t.set(n).state == CustomerState::Active
    }

    fn step(&mut self, m: Move) {
        let n = u64::try_from(self.dice.below(2) + 1).expect("small");
        match m {
            Event | ManyContents | ManyIntakes => self.new_event(n, m),
            Reply => {
                let mut open = self.open_events(n);
                if !self.is_active(n) {
                    return;
                }
                open.truncate(self.dice.below(3));
                self.said += 1;
                let d = self.t.draft_on("b", n, &format!("reply {}", self.said), &open.iter().collect::<Vec<_>>());
                self.tell(&BotRecord::Reply(d.clone()));
                let until = if self.dice.one_in(3) { self.t.w.now + 1_000 } else { NEVER };
                let r = self.t.reply(&d, &open.iter().collect::<Vec<_>>(), until);
                self.commit(ConsulateOp::Reply(r));
                self.replies.push(d);
            }
            Report | ManyReports => {
                let Some(d) = self.replies.last().cloned() else { return };
                let steps = match (m, self.dice.below(4)) {
                    (ManyReports, _) => (1..=6).map(begun).collect(),
                    (_, 0) => vec![begun(2), accepted(0)],
                    (_, 1) => vec![begun(1), accepted(0)],
                    (_, 2) => vec![begun(1)],
                    _ => vec![begun(2), accepted(0), accepted(2)],
                };
                for (i, step) in (1..).zip(steps) {
                    let r = self.t.report(&d.version, T0 + i, step);
                    self.tell(&r);
                }
            }
            Discard => {
                let open = self.open_events(n);
                if let Some(e) = open.first() {
                    let d = molt_core::consulate::Discard { request: e.event.said.id(), key: self.t.w.key.id().to_string() };
                    self.commit(ConsulateOp::Discard(d));
                }
            }
            Customer => self.change_customer(n),
            OffAndOn => {
                let rev = self.t.w.seats[2].st.consulate_mode().rev;
                for (rev, value) in [(rev + 1, "off"), (rev + 2, "on")] {
                    let off = if value == "off" { rev } else { rev - 1 };
                    let op = molt_core::consulate::check(&mode(rev, value, off)).expect("a mode");
                    self.commit(op);
                }
            }
            Hold => {
                let (rev, now) = (self.t.set(1).rev, self.t.w.now);
                let h = self.t.hold("b", rev, (now, now + HOLD_MAX_SECS), false);
                self.tell(&h);
            }
            Notes => {
                let same = "n".repeat(130);
                for end in ["one", "two"] {
                    let text = x(&format!("{same}{end}"));
                    let mut note = Note { customer: person(n), text, by: "b".into(), at: T0 + self.t.w.next, sig: String::new() };
                    note.sig = self.t.w.sign("b", &note.signed_bytes(&self.t.w.rid()));
                    self.tell(&BotRecord::Note(note));
                }
            }
            Contact => {
                let at_ms = self.t.w.now * 1_000;
                let good = self.t.contact(n, at_ms, "one");
                self.tell(&good);
                let BotRecord::Contact(c) = self.t.contact(n, at_ms + 5, "liar") else { panic!("a contact") };
                let said = molt_core::consulate::bridge::Contact { context: x("9"), ..c.said };
                let liar = BotRecord::Contact(self.t.by(&self.t.machine, said));
                self.tell(&liar);
            }
            Secret => {
                let s = self.t.secret("a", SECRET);
                self.tell(&s);
            }
            SecondBot => self.second_bot(),
            EndSecondBot => {
                let bot = molt_core::consulate::bots::bot_of(self.group(), SECOND).filter(|b| b.state != BotState::Ended);
                if let Some(b) = bot {
                    self.commit(ConsulateOp::BotSet(BotSet { rev: b.rev + 1, state: BotState::Ended, ..b }));
                }
            }
        }
    }

    fn new_event(&mut self, n: u64, m: Move) {
        if !self.is_active(n) || self.open_events(n).len() >= 5 {
            return;
        }
        self.said += 1;
        let count = if m == ManyContents { 6 } else { 1 };
        let mine: Vec<EventRecord> = (0..count).map(|i| self.t.event(n, self.said, &format!("words {i}"))).collect();
        for e in &mine {
            self.tell(&BotRecord::Event(e.clone()));
        }
        let id = mine[0].event.said.id();
        self.events.push(mine[self.dice.below(count)].clone());
        let via = ABC[self.dice.below(3)];
        for _ in 0..if m == ManyIntakes { 3 } else { 1 } {
            let i = self.t.intake(&id, via);
            self.t.w.now += 1;
            self.tell(&i);
        }
        if m == ManyIntakes && self.dice.one_in(2) {
            self.step(OffAndOn);
            let i = self.t.intake(&id, via);
            self.tell(&i);
        }
    }

    fn change_customer(&mut self, n: u64) {
        let c = self.t.set(n);
        let end = self.dice.one_in(3);
        let state = match c.state {
            CustomerState::Active if end => CustomerState::Ended,
            CustomerState::Active if self.dice.one_in(3) => CustomerState::Active,
            CustomerState::Active => CustomerState::Blocked,
            CustomerState::Blocked => CustomerState::Active,
            CustomerState::Ended => {
                self.said += 1;
                let invite = format!("{:016x}", 0xe000 + u64::from(self.said));
                let limits = c.limits;
                let code = code_hash(&[u8::try_from(self.said % 200).expect("small"); 32]);
                self.commit(ConsulateOp::InviteSet(InviteSet {
                    invite: invite.clone(), bot: BOT.into(), code, until: T0 + 1_000, second_vote: false, limits,
                }));
                if let Ok(c) = molt_core::consulate::bots::admission(self.group(), &invite, &chat(n)) {
                    self.commit(ConsulateOp::CustomerSet(c));
                }
                return;
            }
        };
        let back = c.state == CustomerState::Blocked && state == CustomerState::Active;
        self.commit(ConsulateOp::CustomerSet(CustomerSet { rev: c.rev + 1, gen: c.gen + u32::from(back), state, ..c }));
    }

    /// Two cards on one bot, each with its secret; one of them passes.
    fn second_bot(&mut self) {
        if molt_core::consulate::bots::bot_of(self.group(), SECOND).is_some() {
            return;
        }
        let wins = u64::try_from(self.dice.below(2)).expect("small");
        for i in 0..2_u64 {
            let raw = [20 + u8::try_from(i).expect("small"); 32];
            let bot = BotSet { bot: SECOND.into(), account: "1002".into(), context: context_commitment(&raw), rev: 1, past: vec![], ..self.t.bot() };
            for name in ABC {
                self.t.w.card(name, 5_000 + i, &val(ConsulateOp::BotSet(bot.clone())));
            }
            let mut s = BotSecret { bot: SECOND.into(), secret: MemberSecret(hex::encode(raw)), by: "a".into(), at: T0 + i, sig: String::new() };
            s.sig = self.t.w.sign("a", &s.signed_bytes(&self.t.w.rid()));
            self.tell(&BotRecord::Secret(s));
        }
        // the secrets are on the table before the vote
        self.deal();
        let raw = [20 + u8::try_from(wins).expect("small"); 32];
        let bot = BotSet { bot: SECOND.into(), account: "1002".into(), context: context_commitment(&raw), rev: 1, past: vec![], ..self.t.bot() };
        self.commit_as(ConsulateOp::BotSet(bot), Some(5_000 + wins));
    }

    /// What nobody voted for on the way that stays.
    fn side_branch(&mut self) -> Vec<molt_core::ChainBlock> {
        let mut b = self.t.w.b.clone();
        let n = u64::try_from(self.dice.below(2) + 1).expect("small");
        let c = self.t.set(n);
        let op = match self.dice.below(3) {
            0 if self.is_active(n) => {
                let open = self.open_events(n);
                self.said += 1;
                let d = self.t.draft_on("b", n, &format!("aside {}", self.said), &open.iter().collect::<Vec<_>>());
                self.tell(&BotRecord::Reply(d.clone()));
                let r = self.t.report(&d.version, T0, begun(1));
                self.tell(&r);
                let op = self.t.reply(&d, &open.iter().collect::<Vec<_>>(), NEVER);
                self.replies.push(d);
                ConsulateOp::Reply(op)
            }
            1 => {
                // another machine for a while, and what it says meanwhile
                let other = derive_identity_key(&[9; 32], "machine");
                let mut bot = self.t.bot();
                let next = Machine { key: self.t.w.key.id().to_string(), pk: other.1.clone() };
                (bot.rev, bot.past) = (bot.rev + 1, bot.past_with(Some(&next)));
                bot.machine = Some(next);
                self.said += 1;
                let e = self.t.event_by(&other, (n, c.gen, self.said), "aside");
                let i = self.t.intake(&e.event.said.id(), "b");
                self.tell(&BotRecord::Event(e));
                self.tell(&i);
                ConsulateOp::BotSet(bot)
            }
            _ => ConsulateOp::CustomerSet(CustomerSet { rev: c.rev + 1, state: CustomerState::Ended, ..c }),
        };
        self.t.w.next += 1;
        b.commit(applied(self.t.w.next, val(op)), &ABC[..2]);
        b.blocks
    }

    fn sweep(&mut self, i: usize) {
        let now = self.t.w.now;
        let st = &mut self.t.w.seats[i].st;
        st.ext_tick(now);
        st.ext_beat::<Bots>(now);
    }

    fn restart(&mut self, i: usize) {
        let now = self.t.w.now;
        let st = &mut self.t.w.seats[i].st;
        assert_eq!(st.with_ext::<Bots, _>(|st, o| st.ext_write(o, now)), Some(true));
        st.ext_bots.open = None;
        self.sweep(i);
    }

    /// Gives one seat one record that is due.
    fn deliver(&mut self, i: usize) {
        let due: Vec<usize> = self.due[i].iter().enumerate().filter(|(_, (r, _))| *r <= self.round).map(|(n, _)| n).collect();
        if !due.is_empty() {
            let (_, r) = self.due[i].swap_remove(due[self.dice.below(due.len())]);
            // no door says "stored" to a report without its reply: it comes again
            let id = hash_of(&r.root());
            let shelf = &self.t.open(ABC[i]).shelf;
            if matches!(r, BotRecord::Report(_)) && shelf.root(&id).is_none() && shelf.tomb(&id).is_none() {
                return self.due[i].push((self.round + 1, r));
            }
            self.t.send(ABC[(i + 1) % 3], ABC[i], &[r]);
        }
    }

    /// Every seat gets the blocks and the records that are due, each in its
    /// own order.
    fn deal(&mut self) {
        self.deal_with(None);
    }

    fn deal_with(&mut self, side: Option<Vec<molt_core::ChainBlock>>) {
        let main = self.t.w.b.blocks.clone();
        loop {
            let behind = |p: &Self, i: usize| p.at[i] < main.len() || p.due[i].iter().any(|(r, _)| *r <= p.round);
            let left: Vec<usize> = (0..3).filter(|i| behind(self, *i)).collect();
            if left.is_empty() {
                break;
            }
            let i = left[self.dice.below(left.len())];
            self.t.w.now += 1;
            self.t.w.see();
            match self.dice.below(12) {
                0..=5 => self.deliver(i),
                6..=7 if self.at[i] < main.len() => {
                    self.t.w.seats[i].st.receive_block(main[self.at[i]].clone());
                    self.at[i] += 1;
                }
                8 => self.restart(i),
                9 => {
                    if let Some(side) = side.clone().filter(|s| i != 2 && self.at[i] < s.len()) {
                        self.t.w.seats[i].st.adopt_chain(side);
                        self.sweep(i);
                        for _ in 0..self.dice.below(4) {
                            self.deliver(i);
                        }
                        self.sweep(i);
                        self.t.w.seats[i].st.adopt_chain(main[..self.at[i]].to_vec());
                    }
                }
                _ => self.sweep(i),
            }
        }
        for i in 0..3 {
            self.sweep(i);
        }
    }

    fn rounds(&mut self, n: usize) {
        for _ in 0..n {
            let side = if self.dice.one_in(2) { Some(self.side_branch()) } else { None };
            for _ in 0..=self.dice.below(4) {
                let m = self.moves[self.dice.below(self.moves.len())];
                self.step(m);
            }
            self.deal_with(side);
            if self.dice.one_in(2) {
                self.t.w.finalize();
                self.t.w.now += 61;
                (0..3).for_each(|i| self.sweep(i));
            }
            if self.dice.one_in(5) {
                self.t.w.now += RETENTION + 100;
                for _ in 0..3 {
                    self.t.w.now += 61;
                    self.t.w.see();
                    (0..3).for_each(|i| self.sweep(i));
                }
            }
            self.round += 1;
        }
        for _ in 0..4 {
            self.round += 100;
            self.deal();
        }
        self.t.w.finalize();
    }

    /// The seats compare what they hold until nobody lacks anything.
    fn exchange(&mut self) {
        for n in [1, 2] {
            if self.is_active(n) {
                for e in self.events.clone().iter().filter(|e| e.event.said.customer == person(n)).rev().take(4) {
                    let d = self.t.draft_on("b", n, "the last word", &[e]);
                    self.votes.push((d, vec![e.clone()]));
                }
            }
        }
        for (d, _) in self.votes.clone() {
            (0..3).for_each(|i| self.t.send(ABC[(i + 1) % 3], ABC[i], &[BotRecord::Reply(d.clone())]));
        }
        for _ in 0..8 {
            self.t.skip(901);
            self.t.run(25);
            if self.differs().is_none() {
                return;
            }
        }
    }

    /// What `name` makes of each root.
    fn view(&mut self, name: &str) -> BTreeMap<Hash, Shown> {
        let rid = self.t.w.rid();
        let now = self.t.w.now;
        self.t.open(name).shelf.roots().filter_map(|(id, e)| {
            let records: Vec<&BotRecord> = e.records().filter(|h| !h.inert).map(|h| &h.rec).collect();
            let reports = records.iter().filter_map(|r| if let BotRecord::Report(r) = r { Some(&r.said) } else { None });
            let shown = Shown {
                delivery: delivery(reports).state(u64::MAX, now),
                closed: e.life.closed.map(|c| c.kind),
                records: records
                    .iter()
                    .filter(|r| !matches!(r, BotRecord::Mark(_)))
                    .map(|r| molt_core::ext_store::sha256_hex(&molt_core::ext_store::record_hash_bytes(&rid, &r.to_bytes())) + &format!("{r:?}")[..5])
                    .collect(),
            };
            // put aside: the chain does not vouch for any of it
            let aside = records.is_empty() && e.records().next().is_some();
            (!aside).then_some((*id, shown))
        }).collect()
    }

    /// The first thing two seats disagree on.
    fn differs(&mut self) -> Option<String> {
        let views: Vec<_> = ABC.iter().map(|n| self.view(n)).collect();
        let ids: BTreeSet<Hash> = views.iter().flat_map(|v| v.keys().copied()).collect();
        for id in &ids {
            let name = hex::encode(id);
            for (i, j) in [(0, 1), (1, 2), (0, 2), (1, 0), (2, 1), (2, 0)] {
                let Some(one) = views[i].get(id) else { continue };
                let Some(two) = views[j].get(id) else {
                    let tomb = self.t.tomb(ABC[j], &name);
                    // what one dropped is at its end with the other
                    if matches!(tomb, Some(End::Reply { kind: ClosedKind::Dropped, .. })) || (tomb.is_some() && one.closed.is_some()) {
                        continue;
                    }
                    return Some(format!("{} has {} {one:?}, {} has {tomb:?}", ABC[i], &name[..8], ABC[j]));
                };
                if one != two {
                    return Some(format!("{}: {} {one:?} / {two:?}", ABC[i], &name[..8]));
                }
            }
        }
        for (i, name) in ABC.iter().enumerate() {
            for bot in [BOT, SECOND] {
                let chain = molt_core::consulate::bots::bot_of(self.group(), bot).filter(|b| b.state != BotState::Ended);
                let held = self.t.w.seats[i].st.with_ext::<Bots, _>(|st, o| st.bots_secret(o, bot)).flatten();
                if let (Some(b), Some(s)) = (chain, held) {
                    if context_commitment(&s) != b.context {
                        return Some(format!("{name}: the secret of another card"));
                    }
                }
            }
        }
        let held: Vec<_> = ABC.iter().map(|n| self.t.held(n)).collect();
        if held[0] != held[1] || held[1] != held[2] {
            return Some(format!("held {held:?}"));
        }
        let mut votes: Vec<Value> = self.votes.iter().map(|(d, on)| val(ConsulateOp::Reply(self.t.reply(d, &on.iter().collect::<Vec<_>>(), NEVER)))).collect();
        votes.extend(self.events.iter().map(|e| discard(&self.t.w, &e.event.said.id())));
        for vote in votes {
            let signs = ABC.map(|n| self.t.w.st(n).ext_sign_blocker(&vote));
            if signs.iter().any(Option::is_some) && signs.iter().any(Option::is_none) {
                return Some(format!("signs {signs:?} {vote}"));
            }
        }
        None
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Shown {
    delivery: DeliveryState,
    closed: Option<ClosedKind>,
    records: BTreeSet<String>,
}

fn play(seed: u64, moves: &'static [Move]) -> Option<String> {
    let mut p = Play::new(seed, moves);
    p.rounds(6);
    p.exchange();
    p.differs().map(|d| format!("seed {seed}: {d}"))
}

fn plays(moves: &'static [Move], seeds: std::ops::Range<u64>) {
    let all = seeds.end - seeds.start;
    let bad: Vec<String> = seeds.filter_map(|s| play(s, moves)).collect();
    assert!(bad.is_empty(), "{} of {all}\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn any_order_of_everything() {
    plays(ALL, 1..25);
}

#[test]
fn any_order_of_replies_and_their_delivery() {
    plays(&[Event, Reply, Reply, Report, Customer], 1..25);
}

#[test]
fn any_order_of_contents_and_reports() {
    plays(&[ManyContents, Reply, Report, ManyReports], 1..13);
}

#[test]
fn any_order_of_intakes_around_an_off() {
    plays(&[Event, ManyIntakes, OffAndOn, Discard], 1..13);
}

#[test]
fn any_order_of_what_is_known_of_a_customer() {
    plays(&[Hold, Notes, Customer, Contact, Secret], 1..13);
}

#[test]
fn any_order_of_secrets_and_the_end_of_a_bot() {
    plays(&[SecondBot, EndSecondBot, Secret, Contact], 1..9);
}

#[test]
fn any_order_of_many_answered_events() {
    plays(&[Event, Event, Event, Discard], 1..13);
}

/// An end that was final stays one, also once the chain has forgotten the
/// customer and somebody new counts from 1.
#[test]
fn a_final_end_outlives_the_chains_memory() {
    let mut p = Play::new(3, ALL);
    for _ in 0..3 {
        p.new_event(1, Event);
    }
    p.round = 100;
    p.deal();
    p.exchange();
    let c = p.t.set(1);
    p.commit(ConsulateOp::CustomerSet(CustomerSet { rev: c.rev + 1, state: CustomerState::Ended, ..c }));
    p.deal();
    p.t.w.finalize();
    p.t.w.now += 61;
    (0..3).for_each(|i| p.sweep(i));
    let events: Vec<String> = p.events.iter().map(|e| e.event.said.id()).collect();
    for s in &mut p.t.w.seats {
        s.st.chain.consulate.group.retain(|(_, e)| e["customer"] != person(1).as_str());
    }
    for step in [0, 1] {
        if step == 1 {
            p.t.w.next += 1;
            p.said = 77;
            p.t.invite(9);
            let c = molt_core::consulate::bots::admission(p.group(), &invite_of(9), &chat(1)).expect("somebody new");
            assert_eq!((c.rev, c.gen), (1, 1));
            p.t.w.commit(val(ConsulateOp::CustomerSet(c)));
        }
        p.t.w.now += 61;
        (0..3).for_each(|i| p.sweep(i));
        for name in ABC {
            for id in &events {
                assert_eq!(p.t.closed(name, id), Some(ClosedKind::Revoked), "{name}, step {step}");
                assert!(p.t.blocker(discard(&p.t.w, id)).is_some());
            }
        }
        p.restart(0);
    }
}
