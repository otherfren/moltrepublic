//! The bots' book: what comes in, in which order, how long it stays and what
//! a hold does.

use molt_core::chain::CONSULATE_BOTS_FEATURE;
use molt_core::consulate::bots::{BotSet, BotState, Closes, CustomerLimits, CustomerSet, CustomerState, InviteSet, Machine, Reply};
use molt_core::consulate::bridge::{code_hash, context_commitment, context_id, customer_id, Contact, Event, Redemption, Report, Step};
use molt_core::consulate::{ConsulateOp, KeyText};
use molt_core::ext_store::bots::{
    customer_root, held_until, redemption_root, BotRecord, BotSecret, ByMachine, EventRecord, Hold, Note, ReplyText, Said,
    HOLD_MAX_SECS, REDEMPTION_SECS,
};
use molt_core::ext_store::MemberSecret;
use molt_storage::derive_identity_key;

use super::super::bots::{Bots, End, Life};
use super::super::shelf::{json_len, ROOTS_MAX};
use super::*;

const BOT: &str = "00000000000000b1";
const SECRET: [u8; 32] = [7; 32];
const DAY: u64 = 86_400;

type Machinery = (molt_storage::SigningKey, String);

/// Seats with one bot and one customer.
struct Town {
    w: World,
    machine: Machinery,
    /// The seat whose chain the helpers below read.
    lead: usize,
    /// How many events the seats told each other: a hole in their numbers
    /// would be waited for.
    told: u64,
}

fn val(op: ConsulateOp) -> Value {
    serde_json::to_value(op).expect("payload")
}

fn x(s: &str) -> ExtText {
    ExtText(s.to_string())
}

fn chat(n: u64) -> String {
    context_id(&SECRET, "telegram", "1001", &n.to_string())
}

fn person(n: u64) -> String {
    customer_id(BOT, &chat(n))
}

fn code(n: u8) -> [u8; 32] {
    [n; 32]
}

fn invite_of(n: u8) -> String {
    format!("{:016x}", 0xd0 + u64::from(n))
}

fn accepted(part: u32) -> Step {
    Step::Accepted { part, reference: (40 + part).to_string() }
}

fn begun(parts: usize) -> Step {
    Step::Begun { parts: vec!["0a".repeat(32); parts] }
}

impl Town {
    fn new() -> Self {
        let mut t = Self::cold();
        t.run(5);
        t
    }

    fn cold() -> Self {
        Self::cold_of(&ABC, 2)
    }

    fn cold_of(names: &[&str], m: u8) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let guard = rt.enter();
        let mut b = Builder::new_with_features(names, m, &[BLOCK_V2_FEATURE], false);
        let signers = &names[..m.into()];
        b.commit_org(1, "set_features", CONSULATE_FEATURE, signers);
        b.commit_org(2, "set_features", CONSULATE_BOTS_FEATURE, signers);
        let key = ConsulateKey::draw().expect("random");
        let machine = derive_identity_key(&[1; 32], "machine");
        b.commit(applied(3, key_set(&key)), signers);
        let bot = BotSet {
            bot: BOT.into(),
            rev: 1,
            provider: "telegram".into(),
            account: "1001".into(),
            context: context_commitment(&SECRET),
            name: "Help".into(),
            state: BotState::On,
            machine: Some(Machine { key: key.id().to_string(), pk: machine.1.clone() }),
            past: vec![],
        };
        b.commit(applied(4, val(ConsulateOp::BotSet(bot))), signers);
        let seats = names.iter().map(|n| World::seat(&b, n, names)).collect();
        drop(guard);
        let mut t = Self { w: World { b, seats, key, now: T0, log: Vec::new(), next: 100, _rt: rt }, machine, lead: 0, told: 0 };
        for s in &mut t.w.seats {
            s.st.ext_bots.sent = Some(Vec::new());
            s.st.replica.as_mut().expect("a replica").rule_m = m;
        }
        t.admit(1);
        t
    }

    /// Lets chat `n` in by invitation `n`.
    fn admit(&mut self, n: u8) {
        self.invite(n);
        let group = &self.w.seats[self.lead].st.chain.consulate.group;
        let c = molt_core::consulate::bots::admission(group, &invite_of(n), &chat(n.into())).expect("the one");
        self.w.commit(val(ConsulateOp::CustomerSet(c)));
    }

    fn invite(&mut self, n: u8) {
        let limits = CustomerLimits { open: Some(3), ..CustomerLimits::default() };
        let i = InviteSet { invite: invite_of(n), bot: BOT.into(), code: code_hash(&code(n)), until: T0 + 1_000, second_vote: false, limits };
        self.w.commit(val(ConsulateOp::InviteSet(i)));
    }

    fn set(&self, n: u64) -> CustomerSet {
        molt_core::consulate::bots::customer_of(&self.w.seats[self.lead].st.chain.consulate.group, &person(n)).expect("a customer").1
    }

    /// A new API key: another machine has to bring one.
    fn another_key(&mut self) -> String {
        let key = ConsulateKey::draw().expect("random");
        self.w.commit(key_set(&key));
        let id = key.id().to_string();
        self.w.key = key;
        id
    }

    /// The next record of customer `n`.
    fn change(&mut self, n: u64, state: CustomerState) {
        let c = self.set(n);
        let back = c.state == CustomerState::Blocked && state == CustomerState::Active;
        let next = CustomerSet { rev: c.rev + 1, gen: c.gen + u32::from(back), state, ..c };
        self.w.commit(val(ConsulateOp::CustomerSet(next)));
    }

    fn bot(&self) -> BotSet {
        molt_core::consulate::bots::bot_of(&self.w.seats[self.lead].st.chain.consulate.group, BOT).expect("a bot")
    }

    fn beat_with(&mut self, mut wire: impl FnMut(&str, &str, &[u8]) -> bool) {
        self.w.now += 1;
        self.w.see();
        let now = self.w.now;
        let mut out = Vec::new();
        for s in self.w.seats.iter_mut().filter(|s| s.up) {
            // the note a deletion waits for
            s.st.check_settle(true);
            s.st.finish_book_writes();
            let now = now.saturating_add_signed(s.ahead);
            s.st.ext_tick(now);
            s.st.bots_tick(now);
            s.st.ext_send(now);
            for sent in [&mut s.st.ext.sent, &mut s.st.ext_bots.sent] {
                out.extend(sent.replace(Vec::new()).expect("a test wire").into_iter().map(|f| (s.name.clone(), f)));
            }
        }
        for (from, f) in &out {
            for s in self.w.seats.iter_mut().filter(|s| s.up && s.name != *from) {
                if wire(from, &s.name, f) {
                    s.st.cmd_net_ext_frame(from, f).expect("acks");
                }
            }
        }
    }

    fn run(&mut self, secs: u64) {
        for _ in 0..secs {
            self.beat_with(|_, _, _| true);
        }
    }

    fn skip(&mut self, secs: u64) {
        self.w.now += secs;
        self.run(3);
    }

    fn open(&mut self, name: &str) -> &mut Open<Bots> {
        self.w.st(name).ext_bots.open.as_mut().expect("open")
    }

    /// Why seat a does not sign `vote`.
    fn blocker(&mut self, vote: Value) -> Option<Why> {
        self.w.st("a").ext_sign_blocker(&vote)
    }

    fn records(&mut self, name: &str, root: &str) -> Vec<BotRecord> {
        let root = self.open(name).shelf.root(&hash_of(root));
        root.map(|e| e.records().map(|h| h.rec.clone()).collect()).unwrap_or_default()
    }

    fn life(&mut self, name: &str, root: &str) -> Option<Life> {
        self.open(name).shelf.root(&hash_of(root)).map(|e| e.life.clone())
    }

    fn closed(&mut self, name: &str, root: &str) -> Option<ClosedKind> {
        self.life(name, root).expect("held").closed.map(|c| c.kind)
    }

    fn tomb(&mut self, name: &str, root: &str) -> Option<End> {
        self.open(name).shelf.tomb(&hash_of(root)).map(|t| t.kind)
    }

    fn same_rows(&mut self) -> bool {
        let rows: Vec<_> = self.w.seats.iter().filter_map(|s| s.st.ext_bots.open.as_ref()).map(|o| o.shelf.rows()).collect();
        rows.windows(2).all(|w| w[0] == w[1]) && self.same_ends()
    }

    /// Whether every seat makes the same of what it holds.
    fn same_ends(&mut self) -> bool {
        let ends = ABC.map(|n| {
            let roots = self.open(n).shelf.roots().filter(|(_, e)| e.listed().next().is_some());
            let all: Vec<_> = roots.map(|(id, e)| (*id, e.life.closed.map(|c| c.kind))).collect();
            (all, self.held(n))
        });
        ends[0] == ends[1] && ends[1] == ends[2]
    }

    fn put(&mut self, name: &str, records: Vec<BotRecord>) -> Result<(), NotPut> {
        self.w.st(name).ext_put::<Bots>(records)
    }

    fn send(&mut self, from: &str, to: &str, records: &[BotRecord]) {
        let rid = self.w.rid();
        for r in records {
            let bytes = r.to_bytes();
            let hash = hash_of(&molt_core::ext_store::sha256_hex(&molt_core::ext_store::record_hash_bytes(&rid, &bytes)));
            for f in record_frames(Book::Bots, hash, &bytes).expect("fits") {
                self.w.st(to).cmd_net_ext_frame(from, &f).expect("acks");
            }
        }
    }

    fn by<T: Said>(&self, machine: &Machinery, said: T) -> ByMachine<T> {
        let sig = identity_sign(&machine.0, &said.bytes(&self.w.rid()));
        ByMachine { said, pk: machine.1.clone(), sig }
    }

    /// Message `m` of chat `n` in generation `gen`, as `machine` signs it.
    fn event_by(&self, machine: &Machinery, (n, gen, m): (u64, u32, u32), text: &str) -> EventRecord {
        let event = Event {
            bot: BOT.into(),
            customer: person(n),
            context_id: chat(n),
            gen,
            provider_event: format!("m:{m}"),
            at: T0 + u64::from(m),
            edits: None,
            reply_to: None,
            text: Some(x(text)),
            omitted: None,
            omitted_why: None,
            files: vec![],
        };
        EventRecord { digest: event.digest(&self.w.rid()), event: self.by(machine, event) }
    }

    fn event(&self, n: u64, m: u32, text: &str) -> EventRecord {
        self.event_by(&self.machine, (n, self.set(n).gen, m), text)
    }

    fn intake(&self, id: &str, via: &str) -> BotRecord {
        let epoch = self.w.seats[self.lead].st.consulate_mode().rev;
        let ExtRecord::Intake(i) = self.w.intake(id, via, self.w.now, epoch) else { panic!("an intake") };
        BotRecord::Intake(i)
    }

    /// An event taken in at `via`; its id.
    fn take_in(&mut self, via: &str, e: &EventRecord) -> String {
        let id = e.event.said.id();
        let intake = self.intake(&id, via);
        self.put(via, vec![BotRecord::Event(e.clone()), intake]).expect("taken in");
        id
    }

    fn draft(&self, by: &str, n: u64, text: &str) -> ReplyText {
        let c = self.set(n);
        let mut r = ReplyText {
            version: String::new(),
            bot: BOT.into(),
            customer: c.customer,
            gen: c.gen,
            closes: vec![],
            epoch: self.w.seats[self.lead].st.consulate_mode().rev,
            salt: "0b".repeat(32),
            text: Some(x(text)),
            files: vec![],
            by: by.into(),
            at: self.w.now,
            lists: self.w.seats.iter().find(|s| s.name == by).and_then(|s| s.st.bots_open().map(|o| s.st.bots_lists(o))).unwrap_or_default(),
            sig: String::new(),
        };
        r.version = r.derived_version(&self.w.rid());
        r.sig = self.w.sign(by, &r.signed_bytes(&self.w.rid()));
        r
    }

    /// The same with the events it answers.
    fn draft_on(&self, by: &str, n: u64, text: &str, events: &[&EventRecord]) -> ReplyText {
        let mut r = self.draft(by, n, text);
        r.closes = Self::closes(events);
        r.version = r.derived_version(&self.w.rid());
        r.sig = self.w.sign(by, &r.signed_bytes(&self.w.rid()));
        r
    }

    fn closes(events: &[&EventRecord]) -> Vec<Closes> {
        events.iter().map(|e| Closes { event: e.event.said.id(), digest: e.digest.clone() }).collect()
    }

    /// The vote on `draft` as an answer to `events`.
    fn reply(&self, draft: &ReplyText, events: &[&EventRecord], until: u64) -> Reply {
        let closes = Self::closes(events);
        Reply { customer: draft.customer.clone(), gen: draft.gen, version: draft.version.clone(), closes, until, after: vec![] }
    }

    fn report(&self, action: &str, at: u64, step: Step) -> BotRecord {
        BotRecord::Report(self.by(&self.machine, Report { bot: BOT.into(), action: action.into(), at, step }))
    }

    fn contact(&self, n: u64, at_ms: u64, name: &str) -> BotRecord {
        let c = Contact { bot: BOT.into(), customer: person(n), context: x(&n.to_string()), at_ms, reachable: true, name: x(name), username: None, home: None };
        BotRecord::Contact(self.by(&self.machine, c))
    }

    fn hold(&self, by: &str, rev: u32, (from, until): (u64, u64), off: bool) -> BotRecord {
        let mut h = Hold { customer: person(1), rev, from, until, off, by: by.into(), sig: String::new() };
        h.sig = self.w.sign(by, &h.signed_bytes(&self.w.rid()));
        BotRecord::Hold(h)
    }

    /// Until when `name` holds customer 1 back.
    fn held(&mut self, name: &str) -> Option<u64> {
        let (rev, now) = (self.set(1).rev, self.w.now);
        let all = self.records(name, &customer_root(&person(1)));
        held_until(all.iter().filter_map(|r| if let BotRecord::Hold(h) = r { Some(h) } else { None }), rev, now)
    }

    fn secret(&self, by: &str, secret: [u8; 32]) -> BotRecord {
        let mut s = BotSecret { bot: BOT.into(), secret: MemberSecret(hex::encode(secret)), by: by.into(), at: self.w.now, sig: String::new() };
        s.sig = self.w.sign(by, &s.signed_bytes(&self.w.rid()));
        BotRecord::Secret(s)
    }

    fn redemption(&self, op: &str, invite: u8, with: u8) -> BotRecord {
        let r = Redemption {
            bot: BOT.into(),
            op: op.repeat(32),
            invite: invite_of(invite),
            code: KeyText(hex::encode(code(with))),
            context: x(&invite.to_string()),
            gen: 1,
        };
        BotRecord::Redemption(self.by(&self.machine, r))
    }
}

mod bridge;
mod calls;
mod check;
mod custody;
mod desk;
mod door;
mod ends;
mod examples;
mod files;
mod mail;
mod member_files;
mod order;
mod people;

/// Later than most tests, and as late as a seat signs.
const NEVER: u64 = T0 + 30 * DAY;

// --- events -----------------------------------------------------------------------

#[test]
fn one_event_at_two_doors_is_one() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    assert_eq!(t.take_in("b", &e), id);
    t.run(8);
    for name in ABC {
        let all = t.records(name, &id);
        let count = |f: fn(&BotRecord) -> bool| all.iter().filter(|r| f(r)).count();
        assert_eq!(count(|r| matches!(r, BotRecord::Event(_))), 1, "{name}");
        assert_eq!(count(|r| matches!(r, BotRecord::Intake(_))), 2, "{name}");
        assert_eq!(count(|r| matches!(r, BotRecord::Mark(m) if m.stored)), 3, "{name}");
    }
    assert!(t.same_rows());
    assert_eq!(t.w.open("a").shelf.roots().count(), 0, "no list of requests has it");
}

/// Both stay, and a reply names the one it answers.
#[test]
fn two_contents_under_one_id_both_stay() {
    let mut t = Town::new();
    let (one, two) = (t.event(1, 1, "one"), t.event(1, 1, "two"));
    let id = t.take_in("a", &one);
    assert_eq!(t.take_in("b", &two), id);
    t.run(8);
    for name in ABC {
        assert_eq!(t.records(name, &id).iter().filter(|r| matches!(r, BotRecord::Event(_))).count(), 2, "{name}");
    }
    assert!(t.same_rows());
    // no machine fills a root by itself
    for n in 0..10 {
        let more = t.event(1, 1, &format!("more {n}"));
        t.send("b", "a", &[BotRecord::Event(more)]);
    }
    assert_eq!(t.records("a", &id).iter().filter(|r| matches!(r, BotRecord::Event(_))).count(), 4);
}

/// A lost machine signed what it signed.
#[test]
fn every_machine_the_bot_had_is_heard() {
    let mut t = Town::new();
    let (first, second) = (t.machine.clone(), derive_identity_key(&[2; 32], "machine"));
    let late = t.event_by(&first, (1, 1, 1), "one");
    let new = t.event_by(&second, (1, 1, 2), "two");
    let strange = t.event_by(&derive_identity_key(&[3; 32], "machine"), (1, 1, 3), "three");
    let mut lied = late.clone();
    lied.event.pk.clone_from(&second.1);
    let send = |t: &mut Town, e: &EventRecord| {
        let i = t.intake(&e.event.said.id(), "b");
        t.send("b", "a", &[BotRecord::Event(e.clone()), i]);
        t.life("a", &e.event.said.id()).is_some()
    };
    assert!(!send(&mut t, &new), "not its machine yet");
    let mut bot = t.bot();
    bot.rev += 1;
    let next = Machine { key: t.another_key(), pk: second.1.clone() };
    (bot.past, bot.machine) = (bot.past_with(Some(&next)), Some(next));
    t.w.commit(val(ConsulateOp::BotSet(bot)));
    t.run(2);
    assert!(t.life("a", &new.event.said.id()).is_some(), "it waited for the vote");
    assert!(!send(&mut t, &strange) && !send(&mut t, &lied));
    assert!(send(&mut t, &late));
}

/// Blocked and back: what was written before belongs to a generation that is
/// over, also on a seat that has to fetch it again.
#[test]
fn an_old_generation_stays_closed() {
    let mut t = Town::new();
    let old = t.event(1, 1, "one");
    let id = t.take_in("a", &old);
    t.run(8);
    t.change(1, CustomerState::Blocked);
    t.run(2);
    assert_eq!(t.closed("b", &id), Some(ClosedKind::Revoked));
    t.change(1, CustomerState::Active);
    t.run(2);
    let again = t.event(1, 1, "one");
    assert!(again.event.said.id() != id, "the same message is another event");
    t.take_in("a", &again);
    let unseen = t.event_by(&t.machine, (1, 1, 2), "two");
    let i = t.intake(&unseen.event.said.id(), "a");
    assert_eq!(t.put("a", vec![BotRecord::Event(unseen), i]), Err(NotPut::Refused("generation")));
    let ahead = t.event_by(&t.machine, (1, 3, 2), "two");
    let i = t.intake(&ahead.event.said.id(), "b");
    t.send("b", "a", &[BotRecord::Event(ahead.clone()), i]);
    assert!(t.life("a", &ahead.event.said.id()).is_none(), "it waits for its block");
    let st = t.w.st("c");
    st.ext_bots.open = None;
    st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
    t.run(200);
    assert_eq!(t.closed("c", &id), Some(ClosedKind::Revoked));
    assert_eq!(t.closed("c", &again.event.said.id()), None);
}

/// Only while its block may go is a generation's end open to change: later
/// somebody new may count from 1 again.
#[test]
fn a_displaced_block_opens_the_events_again_until_it_is_final() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    t.run(8);
    let without = t.w.b.clone();
    t.change(1, CustomerState::Ended);
    t.run(2);
    assert_eq!(t.closed("a", &id), Some(ClosedKind::Revoked));
    let with = t.w.b.blocks.clone();
    t.w.st("a").adopt_chain(without.blocks.clone());
    t.run(2);
    assert_eq!(t.closed("a", &id), None);
    t.w.st("a").adopt_chain(with);
    t.w.finalize();
    t.run(2);
    assert!(t.life("a", &id).is_some_and(|l| l.is_sure()));
}

#[test]
fn off_closes_events_and_drafts() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    let d = t.draft("b", 1, "hello");
    t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    t.run(8);
    t.w.commit(mode(1, "off", 1));
    t.run(2);
    for name in ABC {
        assert_eq!(t.closed(name, &id), Some(ClosedKind::Off));
        assert_eq!(t.closed(name, &d.version), Some(ClosedKind::Off));
    }
}

/// A seat that lets a customer write too much is not followed without end,
/// and each customer has their own room.
#[test]
fn open_events_are_bounded_per_customer() {
    let mut t = Town::new();
    t.admit(2);
    t.run(1);
    let mut taken = [0, 0];
    for n in [1, 2] {
        for m in 0..10 {
            let e = t.event(n, m + 1, "one");
            let i = t.intake(&e.event.said.id(), "b");
            t.send("b", "a", &[BotRecord::Event(e.clone()), i]);
            taken[usize::try_from(n).expect("small") - 1] += u32::from(t.life("a", &e.event.said.id()).is_some());
        }
    }
    assert_eq!(taken, [6, 6], "twice the limit of three");
}

/// Two intakes of one seat that came before their event: the same one stays,
/// whichever came last.
#[test]
fn of_two_early_intakes_every_seat_keeps_the_same() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = e.event.said.id();
    let first = t.intake(&id, "b");
    t.run(5);
    let second = t.intake(&id, "b");
    assert_ne!(first, second);
    for (name, early) in [("a", [first.clone(), second.clone()]), ("c", [second, first])] {
        for i in early {
            t.send("b", name, &[i]);
        }
        t.send("b", name, &[BotRecord::Event(e.clone())]);
    }
    let kept = ["a", "c"].map(|name| t.records(name, &id).into_iter().filter(|r| matches!(r, BotRecord::Intake(_))).collect::<Vec<_>>());
    assert_eq!(kept[0].len(), 1);
    assert_eq!(kept[0], kept[1]);
}

// --- replies ----------------------------------------------------------------------

/// The events end with the block, the reply with its delivery, and both are
/// kept from then on.
#[test]
fn a_reply_is_kept_from_its_end_and_its_events_beside_it() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    let d = t.draft_on("b", 1, "hello", &[&e]);
    t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    t.run(8);
    t.w.commit(val(ConsulateOp::Reply(t.reply(&d, &[&e], NEVER))));
    t.run(3);
    assert_eq!(t.closed("c", &id), Some(ClosedKind::Answer));
    assert_eq!(t.closed("c", &d.version), None, "not delivered");
    t.skip(RETENTION + 100);
    t.run(62);
    assert!(t.life("c", &id).is_some(), "its reply has not left");
    for (at, step) in [(1, begun(2)), (2, accepted(0)), (3, Step::Uncertain { part: 1, reason: x("") })] {
        let r = t.report(&d.version, T0 + at, step);
        t.put("a", vec![r]).expect("kept");
    }
    t.run(8);
    assert_eq!(t.closed("c", &d.version), None, "in doubt");
    let r = t.report(&d.version, T0 + 9, accepted(1));
    t.put("a", vec![r]).expect("kept");
    t.run(8);
    for name in ABC {
        assert_eq!(t.closed(name, &d.version), Some(ClosedKind::Sent), "{name}");
    }
    t.skip(RETENTION - 100);
    t.run(62);
    assert!(t.life("c", &id).is_some() && t.life("c", &d.version).is_some());
    t.skip(200);
    t.run(62);
    assert_eq!(t.tomb("c", &id), Some(End::Event(ClosedKind::Answer)));
    assert_eq!(t.tomb("c", &d.version), Some(End::Reply { kind: ClosedKind::Sent, begun: true }));
}

/// Nothing begun and its time over: every seat sees it without the bridge. A
/// beginning in time that comes late opens it again.
#[test]
fn a_reply_expires_without_the_bridge() {
    let mut t = Town::new();
    let d = t.draft("b", 1, "hello");
    t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    t.run(3);
    let until = t.w.now + 100;
    t.w.commit(val(ConsulateOp::Reply(t.reply(&d, &[], until))));
    t.run(50);
    assert_eq!(t.closed("a", &d.version), None);
    t.skip(100);
    t.run(62);
    assert_eq!(t.closed("a", &d.version), Some(ClosedKind::Sent));
    let r = t.report(&d.version, T0, begun(1));
    t.put("a", vec![r]).expect("kept");
    t.run(3);
    assert_eq!(t.closed("a", &d.version), None);
}

/// Displaced before it began, its events are open as before; displaced after,
/// it keeps its reports.
#[test]
fn a_displaced_reply_keeps_what_was_done() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    let d = t.draft_on("b", 1, "hello", &[&e]);
    t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    t.run(8);
    let without = t.w.b.clone();
    t.w.commit(val(ConsulateOp::Reply(t.reply(&d, &[&e], NEVER))));
    t.run(3);
    let r = t.report(&d.version, T0, begun(1));
    t.put("a", vec![r]).expect("kept");
    t.w.st("a").adopt_chain(without.blocks.clone());
    t.run(3);
    assert_eq!(t.closed("a", &id), None, "open again");
    assert_eq!(t.closed("a", &d.version), None);
    t.skip(2 * DAY);
    t.run(62);
    assert_eq!(t.closed("a", &d.version), None, "begun: no draft without a card");
    let r = t.report(&d.version, T0, accepted(0));
    t.put("a", vec![r]).expect("kept");
    t.run(2);
    assert_eq!(t.closed("a", &d.version), Some(ClosedKind::Sent));
}

/// Blocked before it began nothing is sent; what is under way goes on to its
/// end.
#[test]
fn a_block_stops_what_was_not_begun() {
    let mut t = Town::new();
    let (first, second) = (t.draft("b", 1, "one"), t.draft("b", 1, "two"));
    for d in [&first, &second] {
        t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
        t.run(4);
        t.w.commit(val(ConsulateOp::Reply(t.reply(d, &[], NEVER))));
    }
    let r = t.report(&first.version, T0, begun(1));
    t.put("a", vec![r]).expect("kept");
    t.run(4);
    t.change(1, CustomerState::Blocked);
    t.run(4);
    assert_eq!(t.closed("c", &second.version), Some(ClosedKind::Revoked));
    assert_eq!(t.closed("c", &first.version), None);
    let r = t.report(&first.version, T0, accepted(0));
    t.put("a", vec![r]).expect("kept");
    t.run(4);
    assert_eq!(t.closed("c", &first.version), Some(ClosedKind::Sent));
}

#[test]
fn a_draft_without_a_card_goes() {
    let mut t = Town::new();
    let d = t.draft("b", 1, "hello");
    t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    t.run(3);
    t.skip(DAY - 100);
    t.run(62);
    assert_eq!(t.closed("a", &d.version), None);
    t.skip(200);
    t.run(62);
    assert_eq!(t.tomb("a", &d.version), Some(End::Reply { kind: ClosedKind::Dropped, begun: false }));
}

/// A bridge that lost the answer reports again: the first stays, at every
/// seat, and a report needs its reply.
#[test]
fn a_repeated_report_changes_nothing() {
    let mut t = Town::new();
    let d = t.draft("b", 1, "hello");
    let r = t.report(&d.version, T0 + 5, accepted(0));
    assert_eq!(t.put("a", vec![r.clone()]), Err(NotPut::Incomplete), "no such reply");
    t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    t.run(4);
    t.put("a", vec![r]).expect("kept");
    let again = t.report(&d.version, T0 + 50, accepted(0));
    assert_eq!(t.put("a", vec![again.clone()]), Err(NotPut::Incomplete), "known, and the first stays");
    assert_eq!(t.put("b", vec![again]), Ok(()), "the first is still on its way there");
    t.run(8);
    for name in ABC {
        let at: Vec<u64> =
            t.records(name, &d.version).iter().filter_map(|r| if let BotRecord::Report(r) = r { Some(r.said.at) } else { None }).collect();
        assert_eq!(at, [T0 + 5], "{name}");
    }
}

// --- customers --------------------------------------------------------------------

#[test]
fn the_newest_contact_stays() {
    let mut t = Town::new();
    let secret = t.secret("a", SECRET);
    t.put("a", vec![secret]).expect("kept");
    t.run(5);
    let (new, old) = (t.contact(1, T0 * 1_000 + 5, "new"), t.contact(1, T0 * 1_000 + 4, "old"));
    t.put("a", vec![new.clone()]).expect("kept");
    t.send("b", "c", &[old]);
    t.run(8);
    let root = customer_root(&person(1));
    for name in ABC {
        assert_eq!(t.records(name, &root), std::slice::from_ref(&new), "{name}");
    }
    let BotRecord::Contact(c) = t.contact(1, T0 * 1_000 + 9, "liar") else { panic!("a contact") };
    let foreign = BotRecord::Contact(t.by(&t.machine, Contact { context: x("2"), ..c.said }));
    assert_eq!(t.put("a", vec![foreign]), Err(NotPut::Refused("another customer")));
    let far = t.contact(1, (T0 + 3 * DAY) * 1_000, "far");
    assert_eq!(t.put("a", vec![far]), Err(NotPut::Refused("clock")), "it would stay for good");
}

/// Gone one retention period after the customer, and never revived by a peer;
/// taken in again once they are back.
#[test]
fn a_contact_goes_with_its_customer() {
    let mut t = Town::new();
    let c = t.contact(1, T0 * 1_000, "one");
    assert_eq!(t.put("a", vec![c.clone()]), Err(NotPut::Incomplete), "nobody can tell whose it is");
    let s = t.secret("a", SECRET);
    t.put("a", vec![s]).expect("kept");
    let mut n = Note { customer: person(1), text: x("the baker"), by: "b".into(), at: T0, sig: String::new() };
    n.sig = t.w.sign("b", &n.signed_bytes(&t.w.rid()));
    t.put("a", vec![c.clone()]).expect("kept");
    t.put("b", vec![BotRecord::Note(n)]).expect("kept");
    t.run(5);
    t.change(1, CustomerState::Blocked);
    t.skip(RETENTION + 100);
    t.run(62);
    let root = customer_root(&person(1));
    assert_eq!(t.records("c", &root).len(), 2, "blocked: still known");
    t.change(1, CustomerState::Ended);
    t.run(2);
    t.skip(RETENTION - 100);
    t.run(62);
    assert_eq!(t.records("c", &root).len(), 2);
    t.skip(200);
    t.run(62);
    assert_eq!(t.tomb("c", &root), Some(End::Customer));
    t.send("b", "c", &[c]);
    assert!(t.records("c", &root).is_empty());
    let (rev, gen) = (t.set(1).rev + 1, t.set(1).gen + 1);
    t.invite(3);
    let back = CustomerSet { rev, gen, state: CustomerState::Active, invite: Some(invite_of(3)), ..t.set(1) };
    t.w.commit(val(ConsulateOp::CustomerSet(back)));
    t.run(2);
    let new = t.contact(1, T0 * 1_000 + 1, "two");
    t.put("a", vec![new.clone()]).expect("kept");
    t.run(8);
    assert_eq!(t.records("c", &root), [new]);
}

#[test]
fn a_hold_stops_at_every_seat_and_ends() {
    let mut t = Town::new();
    let now = t.w.now;
    let h = t.hold("b", 1, (now, now + 100), false);
    t.put("b", vec![h]).expect("kept");
    t.run(5);
    for name in ABC {
        assert_eq!(t.held(name), Some(now + 100), "{name}");
    }
    // a second one adds no time
    let more = t.hold("b", 1, (now + 50, now + 50 + HOLD_MAX_SECS), false);
    t.send("b", "a", &[more]);
    assert_eq!(t.held("a"), Some(now + 100));
    t.skip(100);
    assert_eq!(t.held("a"), None, "over by itself");
    let c = t.hold("c", 1, (t.w.now, t.w.now + 100), false);
    let off = t.hold("c", 1, (t.w.now, t.w.now + 100), true);
    t.put("c", vec![c.clone()]).expect("kept");
    t.run(5);
    assert!(t.held("a").is_some());
    t.put("c", vec![off]).expect("kept");
    t.run(5);
    t.send("c", "a", &[c]);
    assert_eq!(t.held("a"), None, "taken back for good");
}

/// Every vote on the customer ends it, and a displaced one gives it back.
#[test]
fn a_hold_ends_with_the_next_record() {
    let mut t = Town::new();
    let now = t.w.now;
    let h = t.hold("b", 1, (now, now + 1_000), false);
    t.put("b", vec![h.clone()]).expect("kept");
    t.run(5);
    let without = t.w.b.clone();
    t.change(1, CustomerState::Active);
    t.run(2);
    assert_eq!(t.held("a"), None);
    let root = customer_root(&person(1));
    assert_eq!(t.records("a", &root).len(), 1, "the block may go");
    let with = t.w.b.blocks.clone();
    t.w.st("a").adopt_chain(without.blocks);
    t.run(2);
    assert_eq!(t.records("a", &root).len(), 1);
    t.w.st("a").adopt_chain(with);
    t.w.finalize();
    t.run(65);
    assert!(t.records("a", &root).is_empty());
    t.send("b", "a", &[h]);
    assert!(t.records("a", &root).is_empty());
    let early = t.hold("b", 3, (now, now + 1_000), false);
    assert_eq!(t.put("b", vec![early]), Err(NotPut::Incomplete), "no such record yet");
}

// --- bots -------------------------------------------------------------------------

#[test]
fn a_redemption_needs_the_code_and_stays_thirty_days() {
    let mut t = Town::new();
    t.invite(5);
    let (good, bad) = (t.redemption("0c", 5, 5), t.redemption("0d", 5, 6));
    assert_eq!(t.put("a", vec![bad]), Err(NotPut::Refused("code")));
    t.put("a", vec![good]).expect("kept");
    t.run(5);
    let root = redemption_root(BOT, &"0c".repeat(32));
    assert_eq!(t.records("c", &root).len(), 1);
    // the bridge asks again after the invitation was used
    let late = t.redemption("0e", 1, 1);
    t.put("a", vec![late]).expect("kept");
    t.skip(REDEMPTION_SECS - 100);
    t.run(62);
    assert_eq!(t.records("c", &root).len(), 1);
    t.skip(200);
    t.run(62);
    assert_eq!(t.tomb("c", &root), Some(End::Redemption));
}

#[test]
fn a_bots_secret_fits_its_record_and_ends_with_it() {
    let mut t = Town::new();
    let (wrong, right) = (t.secret("a", [8; 32]), t.secret("a", SECRET));
    assert_eq!(t.put("a", vec![wrong]), Err(NotPut::Refused("another secret")));
    t.put("a", vec![right]).expect("kept");
    t.run(5);
    let root = molt_core::ext_store::bots::bot_root(BOT);
    assert_eq!(t.records("c", &root).len(), 1);
    let bot = BotSet { rev: 2, state: BotState::Ended, ..t.bot() };
    t.w.commit(val(ConsulateOp::BotSet(bot)));
    t.run(2);
    assert_eq!(t.records("c", &root).len(), 1, "its end may be displaced");
    t.w.finalize();
    t.run(62);
    assert_eq!(t.records("c", &root).len(), 1, "as long as the contacts it vouches for");
    t.skip(RETENTION);
    t.run(62);
    assert_eq!(t.tomb("c", &root), Some(End::Bot));
}

/// The members hold a secret before they vote on the bot it is for.
#[test]
fn a_secret_may_come_with_the_card() {
    let mut t = Town::new();
    let bot = BotSet { bot: "00000000000000b2".into(), account: "1002".into(), context: context_commitment(&[9; 32]), ..t.bot() };
    let mut s = BotSecret { bot: bot.bot.clone(), secret: MemberSecret(hex::encode([9; 32])), by: "a".into(), at: T0, sig: String::new() };
    s.sig = t.w.sign("a", &s.signed_bytes(&t.w.rid()));
    let s = BotRecord::Secret(s);
    assert_eq!(t.put("a", vec![s.clone()]), Err(NotPut::Incomplete));
    t.w.card("a", 90, &val(ConsulateOp::BotSet(bot)));
    t.put("a", vec![s]).expect("kept");
}

// --- the store ----------------------------------------------------------------------

/// The chain names the newest closings alone; what the store knows as closed,
/// or holds no longer, gets no second end.
#[test]
fn nothing_is_signed_on_an_event_the_store_knows_as_closed() {
    let mut t = Town::new();
    let (e, other) = (t.event(1, 1, "one"), t.event(1, 2, "two"));
    let (id, open) = (t.take_in("a", &e), t.take_in("a", &other));
    let unseen = t.event(1, 2, "other words");
    let on = |t: &Town, text: &str, e: &EventRecord| t.draft_on("b", 1, text, &[e]);
    let (first, blind) = (on(&t, "one", &e), on(&t, "one", &unseen));
    let (second, third) = (on(&t, "two", &e), on(&t, "two", &other));
    for d in [&first, &blind, &second, &third] {
        t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    }
    t.run(8);
    let vote = |t: &Town, d: &ReplyText, e: &EventRecord| val(ConsulateOp::Reply(t.reply(d, &[e], NEVER)));
    let discard = |t: &Town, id: &str| discard(&t.w, id);
    assert_eq!(t.blocker(vote(&t, &first, &e)), None);
    assert_eq!(t.blocker(discard(&t, &id)), None);
    assert_eq!(t.blocker(vote(&t, &blind, &unseen)), Some(Why::ContentAwaited));
    assert_eq!(t.blocker(vote(&t, &first, &other)), Some(Why::VersionUnknown), "not what was written for");
    t.w.commit(vote(&t, &first, &e));
    t.run(3);
    // as if 256 newer replies had come
    t.w.st("a").chain.consulate.group.retain(|(_, p)| p["op"] != "reply");
    assert_eq!(t.blocker(vote(&t, &second, &e)), Some(Why::RequestClosed));
    assert_eq!(t.blocker(discard(&t, &id)), Some(Why::RequestClosed));
    assert_eq!(t.blocker(vote(&t, &third, &other)), None);
    let nobody = t.event(1, 9, "nine");
    assert_eq!(t.blocker(discard(&t, &nobody.event.said.id())), Some(Why::ContentAwaited));
    assert!(t.life("a", &open).is_some());
}

/// Two open replies to one event: the block of the first leaves the other's
/// card open, unsigned and with its reason.
#[test]
fn a_second_reply_is_not_signed_again() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    t.take_in("a", &e);
    let drafts = ["one", "two"].map(|text| t.draft_on("b", 1, text, &[&e]));
    for d in &drafts {
        t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    }
    t.run(8);
    let votes = drafts.each_ref().map(|d| val(ConsulateOp::Reply(t.reply(d, &[&e], NEVER))));
    let first = t.w.next + 1;
    for (id, vote) in [(first, &votes[0]), (first + 1, &votes[1])] {
        t.w.card("a", id, vote);
        t.w.st("a").chain_sign_and_gossip_approval(id);
        assert!(t.w.st("a").own_signature_stands(id));
    }
    let [one, two] = votes;
    assert_eq!(t.w.commit(one), first);
    let a = t.w.st("a");
    assert_eq!(a.proposals[&(first + 1)].state, molt_core::ProposalState::Proposed, "the card stays");
    assert!(!a.own_signature_stands(first + 1));
    assert_eq!(a.view(first + 1, &a.proposals[&(first + 1)]).moot.as_deref(), Some("already decided"));
    t.w.commit(two);
    let a = t.w.st("a");
    assert_eq!(a.view(first + 1, &a.proposals[&(first + 1)]).void.as_deref(), Some("already decided"));
    let kept = molt_core::consulate::bots::replies(&a.chain.consulate.group);
    assert_eq!(kept.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [first]);
}

/// A reply that has not reached its end is never pushed off the chain.
#[test]
fn a_new_reply_waits_for_the_one_it_would_push_out() {
    let mut t = Town::new();
    let (old, new) = (t.draft("b", 1, "old"), t.draft("b", 1, "new"));
    t.put("b", vec![BotRecord::Reply(old.clone())]).expect("kept");
    t.run(4);
    t.w.commit(val(ConsulateOp::Reply(t.reply(&old, &[], NEVER))));
    t.put("b", vec![BotRecord::Reply(new.clone())]).expect("kept");
    t.run(4);
    let vote = val(ConsulateOp::Reply(t.reply(&new, &[], NEVER)));
    assert_eq!(t.blocker(vote.clone()), None);
    let fill = |t: &mut Town, count: u64, customer: &str| {
        let more = (0..count).map(|n| {
            let r = Reply { customer: customer.into(), gen: 1, version: format!("{n:064x}"), closes: vec![], until: NEVER, after: vec![] };
            (1_000 + n, val(ConsulateOp::Reply(r)))
        });
        t.w.st("a").chain.consulate.group.extend(more);
    };
    let before = t.w.st("a").chain.consulate.group.clone();
    fill(&mut t, 255, "00000000000000ff");
    assert_eq!(t.blocker(vote.clone()), Some(Why::Undelivered), "the old one would go");
    t.w.st("a").chain.consulate.group = before;
    fill(&mut t, 31, &person(1));
    assert_eq!(t.blocker(vote.clone()), Some(Why::Undelivered), "32 of one customer");
    for step in [begun(1), accepted(0)] {
        let r = t.report(&old.version, T0, step);
        t.put("a", vec![r]).expect("kept");
    }
    t.run(1);
    assert_eq!(t.blocker(vote.clone()), None);
}

/// A machine speaks for its own bot alone.
#[test]
fn a_machine_says_nothing_of_another_bots_customer() {
    let mut t = Town::new();
    let own = t.machine.clone();
    let other = derive_identity_key(&[4; 32], "machine");
    let machine = Machine { key: t.w.key.id().to_string(), pk: other.1.clone() };
    let bot = BotSet { bot: "00000000000000b2".into(), account: "1002".into(), machine: Some(machine), ..t.bot() };
    t.w.commit(val(ConsulateOp::BotSet(bot)));
    let good = t.event(1, 1, "one");
    for (machine, bot) in [(&other, BOT), (&other, "00000000000000b2"), (&own, "00000000000000b2")] {
        let event = Event { bot: bot.into(), ..good.event.said.clone() };
        let e = EventRecord { digest: event.digest(&t.w.rid()), event: t.by(machine, event) };
        let (id, i) = (e.event.said.id(), t.intake(&e.event.said.id(), "b"));
        // whichever comes first
        for records in [[BotRecord::Event(e.clone()), i.clone()], [i.clone(), BotRecord::Event(e.clone())]] {
            t.send("b", "a", &records);
            assert!(t.life("a", &id).is_none(), "{bot}");
        }
    }
    let d = t.draft("b", 1, "hello");
    t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    t.run(4);
    let r = Report { bot: "00000000000000b2".into(), action: d.version.clone(), at: T0, step: begun(1) };
    let r = BotRecord::Report(t.by(&other, r));
    assert_eq!(t.put("a", vec![r]), Err(NotPut::Refused("no reply of this bot")));
}

/// What a bridge brings in is its bot's to pay, whoever's door it came
/// through, and none gets more than it leaves free.
#[test]
fn a_flooding_bot_leaves_room_for_the_members_and_the_others() {
    let mut t = Town::new();
    let secret = t.secret("a", SECRET);
    t.put("a", vec![secret]).expect("kept");
    let loads = |t: &mut Town| [format!("\0{BOT}"), "a".to_string(), "b".to_string()].map(|p| t.open("a").shelf.load_of(&p));
    let before = loads(&mut t);
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    let (c, r) = (t.contact(1, T0 * 1_000, "one"), t.redemption("0c", 1, 1));
    t.put("a", vec![c, r]).expect("kept");
    let after = loads(&mut t);
    assert_eq!(after[0].roots, before[0].roots + 3, "an event, a customer, a redemption");
    assert_eq!((after[1].roots, after[2].roots), (before[1].roots, before[2].roots));
    assert!(t.life("a", &id).is_some());
    let mut shelf = Shelf::<BotRecord, Life, End>::new(&t.w.rid());
    let mut fill = |payer: &str| {
        let mut taken = 0_u64;
        loop {
            let mut e = e.clone();
            e.event.said.provider_event = format!("m:{payer:?}{taken}");
            if shelf.open_paid(BotRecord::Event(e), payer, payer, 0, false).is_err() {
                return taken;
            }
            taken += 1;
        }
    };
    let (first, second, member) = (fill("\0one"), fill("\0two"), fill("b"));
    assert!(first <= ROOTS_MAX / 2 && second >= first / 2 - 1 && member >= second / 2 - 1, "{first} {second} {member}");
}

/// A restarted seat has what it had, and says the same of it.
#[test]
fn a_store_is_read_back_as_it_was() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    let d = t.draft_on("b", 1, "hello", &[&e]);
    t.put("b", vec![BotRecord::Reply(d.clone())]).expect("kept");
    let s = t.secret("a", SECRET);
    t.put("a", vec![s]).expect("kept");
    t.run(8);
    t.w.commit(val(ConsulateOp::Reply(t.reply(&d, &[&e], NEVER))));
    t.run(70);
    let (rows, life) = (t.open("a").shelf.rows(), t.life("a", &id));
    t.w.st("a").ext_bots.open = None;
    t.run(3);
    assert_eq!(t.open("a").shelf.rows(), rows);
    assert_eq!(t.life("a", &id), life);
    assert_eq!(t.closed("a", &id), Some(ClosedKind::Answer));
}

/// No customer's text is checked yet: with the check on, an agent hears
/// nothing said about them.
#[test]
fn talk_about_customers_is_kept_from_agents_while_texts_are_checked() {
    let mut t = Town::new();
    let e = t.event(1, 1, "one");
    let id = t.take_in("a", &e);
    let d = t.draft("b", 1, "hello");
    let votes = [
        val(ConsulateOp::Reply(t.reply(&d, &[&e], NEVER))),
        val(ConsulateOp::CustomerSet(CustomerSet { rev: 2, ..t.set(1) })),
        val(ConsulateOp::BotSet(BotSet { rev: 2, ..t.bot() })),
        discard(&t.w, &id),
    ];
    for (id, vote) in (900..).zip(&votes) {
        t.w.card("a", id, vote);
        let st = t.w.st("a");
        let channel = molt_core::ChannelRef::Patch { id: molt_core::ProposalId(id) };
        st.session.settings.consulate_check = false;
        assert!(!st.channel_kept_from_agents(&channel));
        st.session.settings.consulate_check = true;
        assert!(st.channel_kept_from_agents(&channel), "{vote}");
    }
}

#[test]
fn a_book_without_its_feature_stays_shut() {
    let mut w = World::new(&ABC);
    w.st("a").ext_beat::<Bots>(T0 + 100);
    assert!(w.st("a").ext_bots.open.is_none());
}

/// What the store counts for a root covers what it writes of it.
#[test]
fn a_root_counts_all_it_writes() {
    let t = Town::new();
    let long = "\"".repeat(200);
    let e = t.event(1, 1, &long);
    let id = e.event.said.id();
    let d = t.draft("b", 1, &long);
    let longest = Life::longest();
    assert!(json_len(&longest) <= <Life as super::super::shelf::RootLife>::LONGEST, "{}", json_len(&longest));
    let written = |shelf: &mut Shelf<BotRecord, Life, End>| {
        shelf.touch();
        let step = shelf.step().expect("json").build();
        shelf.stepped(true);
        u64::try_from(step.index.body.len() + step.index.records.iter().map(|r| r.len() + 3).sum::<usize>()).expect("small")
    };
    let of = |root: Vec<BotRecord>, small: u64| {
        let mut shelf = Shelf::<BotRecord, Life, End>::new("r");
        let empty = written(&mut shelf);
        let mut root = root.into_iter();
        let first = root.next().expect("one");
        let id = shelf.open_paid(first, &format!("\0{BOT}"), BOT, small, false).expect("room");
        for r in root {
            shelf.put(r, false).expect("room");
        }
        shelf.edit(&id, |l| *l = Life::longest());
        let (counts, writes) = (shelf.total().index, written(&mut shelf) - empty);
        assert!(writes <= counts, "writes {writes}, counts {counts}");
    };
    let marks = |id: &str| {
        let closed = Some(Closed { kind: ClosedKind::Withdrawn, at: 9_999_999_999 });
        ABC.iter().map(|by| if let ExtRecord::Mark(m) = t.w.signed_mark(id, by, u64::MAX, false, closed) { BotRecord::Mark(m) } else { panic!("a mark") }).collect::<Vec<_>>()
    };
    let small = |message| super::super::consulate::seats_cost(message, 3, 3);
    of([vec![BotRecord::Event(e), t.intake(&id, "a"), t.intake(&id, "b"), t.intake(&id, "c")], marks(&id)].concat(), small(false));
    let reports = [t.report(&d.version, T0, begun(9)), t.report(&d.version, T0, accepted(1))];
    of([vec![BotRecord::Reply(d.clone())], reports.to_vec(), marks(&d.version)].concat(), small(true));
    of(vec![t.contact(1, 1, &long), t.hold("a", 1, (1, 2), false), t.hold("b", 1, (1, 2), true)], 0);
    of(vec![t.secret("a", SECRET)], 0);
    of(vec![t.redemption("0c", 1, 1)], 0);
}
