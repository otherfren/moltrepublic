//! What a seat shows, signs, keeps and drops follows from the records it
//! holds and from the chain, never from the order they came in: random plays,
//! dealt to every seat in another order, with sweeps, restarts, side branches
//! and long pauses between.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bots::{closed_event, customer_of};
use molt_core::consulate::bridge as bridge_said;
use molt_core::consulate::decision_of;
use molt_core::consulate::door::{ActionView, BridgeRefusal, Stop};
use molt_core::ext_store::bots::{place_of, report_name, DeliveryState};
use molt_core::ext_store::Mark;

use crate::ext_store::bots::delivery_by;

use super::bridge::Bridge;
use super::*;

/// The next number of a play; the same for the same seed.
pub(super) struct Dice(u64);

impl Dice {
    pub(super) fn of(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub(super) fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).expect("small") % n
    }

    pub(super) fn one_in(&mut self, n: usize) -> bool {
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
    SecondContact,
    EndSecondBot,
    /// A final block about a customer whose reply is on its way, and the
    /// beginning heard only then.
    LateBegun,
    Invite,
    /// Somebody gives a code: for the generation that is next, for another,
    /// or two people under one operation.
    Redeem,
    Admit,
    NewMachine,
}

use Move::*;

const ALL: &[Move] = &[
    Event, Event, Event, ManyContents, ManyIntakes, Reply, Reply, Report, Report, ManyReports, Discard, Customer, OffAndOn,
    Hold, Notes, Contact, Secret, SecondBot, SecondContact, EndSecondBot, LateBegun,
    Invite, Redeem, Admit, NewMachine,
];

const SECOND: &str = "00000000000000b2";

/// The secret card `i` on the second bot names.
fn second_secret(i: u64) -> [u8; 32] {
    [20 + u8::try_from(i).expect("small"); 32]
}

/// The two machines the bot has by turns.
fn machine(i: u8) -> Machinery {
    derive_identity_key(&[i; 32], "machine")
}

fn second_chat(i: u64) -> String {
    context_id(&second_secret(i), "telegram", "1002", "1")
}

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
    /// Everything somebody said, in one order.
    told: Vec<BotRecord>,
    /// Which card on the second bot passed.
    wins: u64,
    /// What each seat is asked to sign in the end.
    votes: Vec<(ReplyText, Vec<EventRecord>)>,
    /// Open invitations and their codes.
    invites: Vec<(String, [u8; 32])>,
    redeemed: Vec<Redemption>,
    /// Which beginning of a reply, and which word on the part before, a door
    /// once let go on.
    leaves: BTreeMap<(String, u32), Leave>,
    /// The API key of each machine.
    keys: [ConsulateKey; 2],
}

/// Who sends, the machine and time of the beginning, and the report on the
/// part before.
type Leave = (String, (String, u64), Option<String>);

impl Play {
    fn new(seed: u64, moves: &'static [Move]) -> Self {
        let mut t = Town::new();
        t.lead = 2;
        t.admit(2);
        t.run(1);
        let first = ConsulateKey::parse(&t.w.key.to_text()).expect("a key");
        t.another_key();
        let keys = [first, std::mem::replace(&mut t.w.key, ConsulateKey::draw().expect("random"))];
        t.w.key = ConsulateKey::parse(&keys[0].to_text()).expect("a key");
        let at = vec![t.w.b.blocks.len(); 3];
        let dice = Dice::of(seed);
        let mut p = Self {
            t, dice, moves, due: vec![Vec::new(); 3], at, round: 0, said: 0, events: vec![], replies: vec![], told: vec![], wins: 0,
            votes: vec![], invites: vec![], redeemed: vec![], leaves: BTreeMap::new(), keys,
        };
        if moves.contains(&Redeem) {
            let s = p.t.secret("a", SECRET);
            p.tell(&s);
        }
        p
    }

    fn with_its_key(&self, m: &Machinery) -> Machine {
        Machine { key: self.keys[usize::from(m.1 != machine(1).1)].id().to_string(), pk: m.1.clone() }
    }

    fn present(&self) -> Option<String> {
        molt_core::consulate::bots::bot_of(self.group(), BOT).and_then(|b| b.machine).map(|m| m.pk)
    }

    /// Hands a record to every seat, some rounds later to some.
    fn tell(&mut self, r: &BotRecord) {
        self.tell_after(r, 0);
    }

    fn tell_after(&mut self, r: &BotRecord, rounds: usize) {
        self.told.push(r.clone());
        for i in 0..3 {
            let late = rounds + if self.dice.one_in(3) { self.dice.below(4) } else { 0 };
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
                    // now and then another copy of the bridge, or the other machine
                    let at = T0 + i + if self.dice.one_in(4) { 7 } else { 0 };
                    let r = self.t.report(&d.version, at, step);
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
                // often long after the contacts it decides about
                let rounds = self.dice.below(4);
                self.tell_after(&s, rounds);
            }
            SecondBot => self.second_bot(),
            SecondContact => {
                // by either secret; only the one that passed knows the person
                for i in 0..2 {
                    let at_ms = self.t.w.now * 1_000 + i;
                    let customer = customer_id(SECOND, &second_chat(i));
                    let c = molt_core::consulate::bridge::Contact {
                        bot: SECOND.into(), customer, context: x("1"), at_ms, reachable: true, name: x("one"), username: None, home: None,
                    };
                    let c = BotRecord::Contact(self.t.by(&self.t.machine, c));
                    self.tell(&c);
                }
            }
            LateBegun => {
                self.step(Reply);
                let Some(d) = self.replies.last().cloned() else { return };
                self.deal();
                let n = if d.customer == person(1) { 1 } else { 2 };
                if self.is_active(n) {
                    self.change_customer(n);
                    self.deal();
                    self.t.w.finalize();
                    self.t.w.now += 61;
                    let who = self.dice.below(3);
                    self.sweep(who);
                }
                for step in [begun(2), accepted(0)] {
                    let r = self.t.report(&d.version, T0, step);
                    let rounds = self.dice.below(3);
                    self.tell_after(&r, rounds);
                }
            }
            Invite => {
                self.said += 1;
                let (invite, code) = (format!("{:016x}", 0xf000 + u64::from(self.said)), [u8::try_from(self.said % 200).expect("small"); 32]);
                let until = if self.dice.one_in(3) { self.t.w.now + 200 } else { NEVER };
                self.commit(ConsulateOp::InviteSet(InviteSet {
                    invite: invite.clone(), bot: BOT.into(), code: code_hash(&code), until, second_vote: false, limits: CustomerLimits::default(),
                }));
                self.invites.push((invite, code));
            }
            Redeem => {
                if self.invites.is_empty() {
                    self.step(Invite);
                }
                let (invite, code) = self.invites[self.dice.below(self.invites.len())].clone();
                self.said += 1;
                let op = format!("{:064x}", self.said);
                for _ in 0..if self.dice.one_in(4) { 2 } else { 1 } {
                    let n = u64::try_from(self.dice.below(4) + 1).expect("small");
                    let next = self.next_gen(n);
                    let gen = match self.dice.below(5) {
                        0 => next + 1,
                        1 if next > 1 => next - 1,
                        _ => next,
                    };
                    let r = Redemption { bot: BOT.into(), op: op.clone(), invite: invite.clone(), code: KeyText(hex::encode(code)), context: x(&n.to_string()), gen };
                    self.tell(&BotRecord::Redemption(self.t.by(&self.t.machine, r.clone())));
                    self.redeemed.push(r);
                }
            }
            Admit => {
                let of = |r: &Redemption| self.admission(r);
                if let Some(c) = self.redeemed.iter().rev().find_map(of) {
                    self.commit(ConsulateOp::CustomerSet(c));
                }
            }
            NewMachine => {
                let bot = self.t.bot();
                let other = [machine(1), machine(9)].into_iter().find(|m| m.1 != self.t.machine.1).expect("two");
                let next = self.with_its_key(&other);
                self.commit(ConsulateOp::BotSet(BotSet { rev: bot.rev + 1, past: bot.past_with(Some(&next)), machine: Some(next), ..bot }));
                let key = &self.keys[usize::from(other.1 != machine(1).1)];
                self.t.w.key = ConsulateKey::parse(&key.to_text()).expect("a key");
                self.t.machine = other;
            }
            EndSecondBot => {
                let bot = molt_core::consulate::bots::bot_of(self.group(), SECOND).filter(|b| b.state != BotState::Ended);
                if let Some(b) = bot {
                    self.commit(ConsulateOp::BotSet(BotSet { rev: b.rev + 1, state: BotState::Ended, ..b }));
                }
            }
        }
    }

    fn next_gen(&self, n: u64) -> u32 {
        customer_of(self.group(), &person(n)).map_or(1, |(_, c)| c.gen + 1)
    }

    /// The one admission `r` asks for, if the chain allows it.
    fn admission(&self, r: &Redemption) -> Option<CustomerSet> {
        let n = r.context.0.parse().expect("a chat");
        let c = molt_core::consulate::bots::admission(self.group(), &r.invite, &chat(n)).ok()?;
        (c.gen == r.gen).then_some(c)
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
            let raw = second_secret(i);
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
        let raw = second_secret(wins);
        self.wins = wins;
        let bot = BotSet { bot: SECOND.into(), account: "1002".into(), context: context_commitment(&raw), rev: 1, past: vec![], ..self.t.bot() };
        self.commit_as(ConsulateOp::BotSet(bot), Some(5_000 + wins));
        let limits = CustomerLimits::default();
        let invite = InviteSet { invite: invite_of(200), bot: SECOND.into(), code: code_hash(&code(200)), until: NEVER, second_vote: false, limits };
        self.commit(ConsulateOp::InviteSet(invite));
        let c = molt_core::consulate::bots::admission(self.group(), &invite_of(200), &second_chat(wins)).expect("the one");
        self.commit(ConsulateOp::CustomerSet(c));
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
                let other = [machine(1), machine(9)].into_iter().find(|m| m.1 != self.t.machine.1).expect("two");
                let mut bot = self.t.bot();
                let next = self.with_its_key(&other);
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

    /// Seat `i` hears of the marks another one holds.
    fn marks_to(&mut self, i: usize) {
        let from = ABC[(i + 1 + self.dice.below(2)) % 3];
        for d in self.replies.clone().iter().rev().take(3) {
            let marks: Vec<BotRecord> = self.t.records(from, &d.version).into_iter().filter(|r| matches!(r, BotRecord::Mark(_))).collect();
            self.t.send(from, ABC[i], &marks);
        }
    }

    /// The first part two doors let go after different things: two bridges
    /// would both send it.
    fn leaves(&mut self) -> Option<String> {
        self.t.meet();
        let b = Bridge::of(&self.t);
        let seats: BTreeSet<String> = ABC.map(String::from).into();
        for (name, d) in ABC.iter().flat_map(|n| self.replies.clone().into_iter().map(move |d| (n, d))) {
            let Ok(ActionView { stop: None, next: Some(next), begun: Some(by), .. }) = b.action(self.t.w.st(name), &d.version) else { continue };
            let recs = self.t.records(name, &d.version);
            let recs: Vec<&BotRecord> = recs.iter().collect();
            let names = |place: usize| -> Vec<String> {
                let of = |m: &Mark| seats.contains(&m.by).then(|| m.released.get(place).cloned()).flatten();
                recs.iter().filter_map(|r| if let BotRecord::Mark(m) = r { of(m) } else { None }).collect()
            };
            let most = |place: usize| {
                let all = names(place);
                all.iter().find(|n| all.iter().filter(|x| x == n).count() >= 2).cloned()
            };
            if most(0).is_none() || (next > 0 && most(place_of(next - 1)).is_none()) {
                return Some(format!("{name} lets part {next} of {} go, known to one seat", &d.version[..8]));
            }
            let group = &self.t.w.st(name).chain.consulate.group;
            let sender = molt_core::consulate::bots::bot_of(group, BOT).and_then(|b| b.machine).expect("one").pk;
            let leave = (sender, (by.machine, by.at), next.checked_sub(1).and_then(|p| most(place_of(p))));
            let first = self.leaves.entry((d.version.clone(), next)).or_insert_with(|| leave.clone());
            if *first != leave {
                return Some(format!("part {next} of {} may go after {first:?} and after {leave:?}", &d.version[..8]));
            }
        }
        None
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
                10 => self.marks_to(i),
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

    fn rounds(&mut self, n: usize) -> Option<String> {
        for _ in 0..n {
            let side = if self.dice.one_in(2) { Some(self.side_branch()) } else { None };
            for _ in 0..=self.dice.below(4) {
                let m = self.moves[self.dice.below(self.moves.len())];
                self.step(m);
            }
            self.deal_with(side);
            (0..3).for_each(|i| self.marks_to(i));
            (0..3).for_each(|i| self.sweep(i));
            if let Some(why) = self.leaves() {
                return Some(why);
            }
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
        self.leaves()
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

    /// The first thing two doors disagree on, or one gets wrong going by
    /// what its seat holds.
    fn doors(&mut self) -> Option<String> {
        // long enough to compare after the last pause, and with heads of now
        self.t.meet();
        self.t.run(190);
        self.t.meet();
        let b = Bridge::of(&self.t);
        let now = self.t.w.now;
        for r in self.redeemed.clone() {
            let root = redemption_root(&r.bot, &r.op);
            // gone after its thirty days, which each seat counts from its own
            if ABC.iter().any(|n| self.t.open(n).shelf.root(&hash_of(&root)).is_none()) {
                continue;
            }
            if let Some(c) = self.admission(&r) {
                let vote = val(ConsulateOp::CustomerSet(c));
                let signs = ABC.map(|n| self.t.w.st(n).ext_sign_blocker(&vote));
                if signs.iter().any(Option::is_some) && signs.iter().any(Option::is_none) {
                    return Some(format!("admits {signs:?} {vote}"));
                }
                if signs[0].is_none() && !self.may_enter(&r, now) {
                    return Some(format!("nobody asks for {vote}"));
                }
            }
            let told = ABC.map(|n| b.redeem(self.t.w.st(n), r.clone()));
            if told[0] != told[1] || told[1] != told[2] {
                return Some(format!("redeemed {r:?}: {told:?}"));
            }
        }
        for d in self.replies.clone() {
            let views = ABC.map(|n| b.action(self.t.w.st(n), &d.version));
            // what one let go is at its end with the other
            let short = |v: &Result<ActionView, BridgeRefusal>| match v {
                Err(BridgeRefusal::NotFound) => "ended".to_string(),
                Ok(v) if v.stop == Some(Stop::Ended) => "ended".to_string(),
                Ok(v) => format!("{:?}", (v.state, v.stop.as_ref(), v.next, &v.parts, &v.results, v.contradicted, &v.begun)),
                Err(e) => format!("{e:?}"),
            };
            // two beginnings never end it where both came in time
            let twice = views.iter().flatten().any(|v| v.contradicted && !v.state.is_ended());
            let all = [short(&views[0]), short(&views[1]), short(&views[2])];
            if !twice && (all[0] != all[1] || all[1] != all[2]) {
                return Some(format!("action {} {all:?}", &d.version[..8]));
            }
            for (name, view) in ABC.iter().zip(&views) {
                if matches!(view, Ok(v) if v.stop.is_none()) {
                    if let Some(why) = self.may_not_go(name, &d) {
                        return Some(format!("{name} hands out {}: {why}", &d.version[..8]));
                    }
                }
            }
        }
        for name in ABC {
            for row in b.actions(self.t.w.st(name)) {
                let look = b.action(self.t.w.st(name), &row.action).map(|v| (v.state, v.stop));
                if look != Ok((row.state, row.stop)) {
                    return Some(format!("{name} lists {row:?}, and shows {look:?}"));
                }
            }
        }
        let lists = ABC.map(|n| b.customers(self.t.w.st(n)));
        (lists[0] != lists[1] || lists[1] != lists[2]).then(|| format!("customers {lists:?}"))
    }

    /// Whether seat a holds a redemption that asks for what `r` asks for, as
    /// the only content of its operation and by the machine of now.
    fn may_enter(&mut self, r: &Redemption, now: u64) -> bool {
        let pk = self.t.machine.1.clone();
        let open = molt_core::consulate::bots::open_invites(self.group()).into_iter().any(|i| i.invite == r.invite && now < i.until);
        let ops: BTreeSet<String> = self.redeemed.iter().map(|r| redemption_root(&r.bot, &r.op)).collect();
        open && ops.iter().any(|root| {
            let held: Vec<ByMachine<Redemption>> =
                self.t.records("a", root).into_iter().filter_map(|h| if let BotRecord::Redemption(h) = h { Some(h) } else { None }).collect();
            let asks = |h: &ByMachine<Redemption>| (&h.said.invite, &h.said.context, h.said.gen) == (&r.invite, &r.context, r.gen);
            held.iter().any(|h| h.pk == pk && asks(h)) && held.iter().all(asks)
        })
    }

    /// Why no door hands out reply `d`, going by the reports `name` holds.
    fn may_not_go(&mut self, name: &str, d: &ReplyText) -> Option<&'static str> {
        let reports = |p: &mut Self, v: &str| -> Vec<ByMachine<bridge_said::Report>> {
            p.t.records(name, v).into_iter().filter_map(|r| if let BotRecord::Report(r) = r { Some(r) } else { None }).collect()
        };
        let mine = reports(self, &d.version);
        let named: Vec<String> =
            self.t.records(name, &d.version).into_iter().filter_map(|r| if let BotRecord::Mark(m) = r { m.released.first().cloned() } else { None }).collect();
        let counts = named.iter().find(|n| named.iter().filter(|x| x == n).count() >= 2);
        let begins = |r: &&ByMachine<bridge_said::Report>| {
            matches!(r.said.step, Step::Begun { .. }) && counts.map_or(true, |n| *n == report_name(r))
        };
        let plans: BTreeSet<String> = mine.iter().filter(begins).map(|r| format!("{} {:?}", r.pk, r.said)).collect();
        if plans.len() > 1 {
            return Some("two beginnings");
        }
        let done = |pk: Option<&str>| -> BTreeSet<u32> {
            let of = mine.iter().filter(|r| pk.map_or(true, |pk| pk == r.pk));
            of.filter_map(|r| if let Step::Accepted { part, .. } | Step::Refused { part, .. } | Step::Uncertain { part, .. } = r.said.step { Some(part) } else { None }).collect()
        };
        let all = done(None);
        let next = (0..).find(|p| !all.contains(p)).expect("one");
        let former = mine.iter().filter(begins).filter(|r| r.pk != self.t.machine.1);
        if former.into_iter().any(|r| (0..next).all(|p| done(Some(&r.pk)).contains(&p))) {
            return Some("an earlier machine may have sent the next part");
        }
        let order: Vec<_> = molt_core::consulate::bots::replies(self.group()).into_iter().map(|(_, r)| r).collect();
        let at = order.iter().position(|r| r.version == d.version)?;
        let later: Vec<String> = order[at..].iter().skip(1).filter(|r| r.customer == d.customer).map(|r| r.version.clone()).collect();
        let overtaken = mine.is_empty() && later.iter().any(|v| !reports(self, v).is_empty());
        overtaken.then_some("a later one has begun")
    }

    /// Seat c forgets everything and hears it all at once, the secrets first,
    /// on the chain as it is: what the others hold may be no other than that.
    fn told_at_once(&mut self) {
        self.t.w.seats[2].st.ext_bots.open = None;
        let st = &self.t.w.seats[2].st;
        st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
        self.sweep(2);
        let rank = |r: &BotRecord| match r {
            BotRecord::Secret(_) => 0,
            BotRecord::Contact(_) | BotRecord::Event(_) | BotRecord::Reply(_) => 1,
            BotRecord::Mark(_) => 3,
            _ => 2,
        };
        let mut all = self.told.clone();
        for d in self.replies.clone() {
            all.extend(self.t.records("a", &d.version).into_iter().filter(|r| matches!(r, BotRecord::Mark(_))));
        }
        all.extend(self.votes.iter().map(|(d, _)| BotRecord::Reply(d.clone())));
        all.sort_by_key(rank);
        // what only counts once a mark names it is asked for again
        let reports: Vec<BotRecord> = all.iter().filter(|r| matches!(r, BotRecord::Report(_))).cloned().collect();
        for r in all.into_iter().chain(reports) {
            self.t.send("a", "c", &[r]);
        }
        self.sweep(2);
    }

    /// The contacts seat `name` holds of who stands: from when, and whether
    /// it is the one the bridge told.
    fn known(&mut self, name: &str) -> BTreeMap<String, (u64, bool)> {
        self.t.open(name).shelf.roots()
            .filter(|(_, e)| e.life.closed.is_none() && e.life.aside.is_none())
            .flat_map(|(_, e)| e.records().filter(|h| !h.inert).map(|h| &h.rec))
            .filter_map(|r| if let BotRecord::Contact(c) = r { Some(&c.said) } else { None })
            .map(|c| (c.customer.clone(), (c.at_ms, c.name == x("one"))))
            .collect()
    }

    /// What of a delivery is told: the parts and the end, by reply.
    fn delivered(&mut self, name: &str) -> BTreeMap<String, (DeliveryState, Option<ClosedKind>)> {
        let now = self.t.w.now;
        let seats: BTreeSet<String> = ABC.map(String::from).into();
        let present = self.present();
        // a report nobody vouches for says nothing of a draft
        let fitting = self.fitting(name);
        self.replies.clone().into_iter().filter_map(|d| {
            let e = self.t.open(name).shelf.root(&hash_of(&d.version)).filter(|e| e.life.aside.is_none())?;
            let recs = fitting.get(&hash_of(&d.version))?;
            let recs: Vec<&BotRecord> = recs.iter().collect();
            let state = delivery_by(&recs, &seats, present.as_deref()).state(u64::MAX, now);
            // one nobody began is judged by when it came
            (state != DeliveryState::Waiting).then(|| (d.version, (state, e.life.closed.map(|c| c.kind))))
        }).collect()
    }

    /// The records of each reply that `name` judges it by.
    fn fitting(&mut self, name: &str) -> BTreeMap<Hash, Vec<BotRecord>> {
        let ids: Vec<Hash> = self.replies.iter().map(|d| hash_of(&d.version)).collect();
        let all = self.t.st(name).with_ext::<Bots, _>(|st, o| {
            let f = st.bots_facts(0, BTreeMap::new(), st.presence_now());
            let of = |id: &Hash| o.shelf.root(id).map(|e| (*id, st.bots_fitting(&f, o, e).0.into_iter().cloned().collect()));
            ids.iter().filter_map(of).collect()
        });
        all.expect("open")
    }

    /// What `name` makes of each root.
    fn view(&mut self, name: &str) -> BTreeMap<Hash, Shown> {
        let rid = self.t.w.rid();
        let now = self.t.w.now;
        let seats: BTreeSet<String> = ABC.map(String::from).into();
        let present = self.present();
        self.t.open(name).shelf.roots().filter_map(|(id, e)| {
            let records: Vec<&BotRecord> = e.records().filter(|h| !h.inert).map(|h| &h.rec).collect();
            let told = delivery_by(&records, &seats, present.as_deref());
            let shown = Shown {
                twice: told.begun_twice,
                delivery: told.state(u64::MAX, now),
                former: records.iter().any(|r| matches!(r, BotRecord::Report(r) if present.as_ref() != Some(&r.pk))),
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
                    // and two beginnings never end it where both came in time
                    // nor does what a former machine told only one seat in time
                    let late = (one.twice || one.former) && matches!(tomb, Some(End::Reply { kind: ClosedKind::Sent, begun: true }));
                    if late || matches!(tomb, Some(End::Reply { kind: ClosedKind::Dropped, .. })) || (tomb.is_some() && one.closed.is_some()) {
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
    twice: bool,
    delivery: DeliveryState,
    /// A former machine told some of it.
    former: bool,
    closed: Option<ClosedKind>,
    records: BTreeSet<String>,
}

fn play(seed: u64, moves: &'static [Move]) -> Option<String> {
    let mut p = Play::new(seed, moves);
    let twice = p.rounds(6);
    p.exchange();
    let mut wrong = twice.or_else(|| p.differs());
    if wrong.is_none() && moves.contains(&Redeem) {
        wrong = p.doors();
    }
    if wrong.is_none() {
        let (known, delivered) = (p.known("a"), p.delivered("a"));
        p.told_at_once();
        let (known_c, delivered_c) = (p.known("c"), p.delivered("c"));
        // one that came while nobody could judge it is not here: a bridge
        // tells it again
        let wrong_one = |(w, (at, good)): &(&String, &(u64, bool))| !*good || known_c.get(*w).map_or(true, |(newest, _)| newest < at);
        if let Some((w, is)) = known.iter().find(wrong_one) {
            wrong = Some(format!("knows of {w} {is:?}, told at once {:?}", known_c.get(w)));
        }
        if let Some((w, _)) = known_c.iter().find(|(_, (_, good))| !good) {
            wrong = Some(format!("told at once a false one of {w}"));
        }
        // what a deleted here is no difference
        if let Some((v, d)) = delivered.iter().find(|(v, d)| delivered_c.get(*v) != Some(d)) {
            wrong = Some(format!("delivery {} {d:?}, told at once {:?}", &v[..8], delivered_c.get(v)));
        }
    }
    wrong.map(|d| format!("seed {seed}: {d}"))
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
    plays(&[Event, Reply, Reply, Report, Customer, LateBegun], 1..25);
}

#[test]
fn any_order_of_admissions() {
    plays(&[Invite, Redeem, Redeem, Redeem, Admit, Customer, NewMachine], 1..25);
}

#[test]
fn any_order_of_what_a_door_hands_out() {
    plays(&[Event, Reply, Reply, Report, Report, Hold, NewMachine, LateBegun, Redeem], 1..25);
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
    plays(&[Hold, Notes, Customer, Contact, Contact, Secret], 1..25);
}

#[test]
fn any_order_of_secrets_and_the_end_of_a_bot() {
    plays(&[SecondBot, SecondContact, SecondContact, EndSecondBot, Secret, Contact], 1..17);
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
