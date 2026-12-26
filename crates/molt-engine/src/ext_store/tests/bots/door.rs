//! A bridge at the doors of the DAO: admission, intake, delivery.

use molt_core::consulate::bridge::PARTS_MAX;
use molt_core::consulate::bots::{ImportAdmit, ImportSet, ImportState, Imported, InviteEnd};
use molt_core::consulate::door::{ActionView, AdmissionState as A, BridgeRefusal as No, ContactResult, EventResult as E, ReportResult, ReportTold, Stop};
use molt_core::consulate::export::{Export, Exported, FORMAT};
use molt_core::consulate::desk::SeatsHave;
use molt_core::ext_store::bots::{report_name, DeliveryState, PartResult, LIST_PART_BYTES};
use molt_core::wake::WakeAction;
use molt_core::{Command, MoltError, Reply as Told, SupersededKind};

use crate::ext_store::bots::{delivery_by, seats_stop};

use super::bridge::{Bridge, Mood};
use super::*;

mod former;
mod leave;
mod plays;

/// The gate for a block that is not final.
const GATE: u64 = 660;

impl Town {
    /// A town whose bridge may call: the secret is in the store.
    pub(super) fn served() -> (Self, Bridge) {
        Self::served_by(&ABC, 2)
    }

    pub(super) fn served_by(names: &[&str], m: u8) -> (Self, Bridge) {
        let mut t = Self::cold_of(names, m);
        t.run(5);
        let s = t.secret("a", SECRET);
        t.put("a", vec![s]).expect("kept");
        t.w.finalize();
        t.run(5);
        let b = Bridge::of(&t);
        (t, b)
    }

    /// One other seat shows its head to each: enough to serve, not to be final.
    pub(super) fn meet(&mut self) {
        let now = self.w.now;
        self.w.next += 1;
        let seq = 100_000 + self.w.next;
        for s in &mut self.w.seats {
            let other = if s.name == "a" { "b" } else { "a" };
            let now = s.sets_clock(now);
            let st = &mut s.st;
            let (h, hash) = st.chain.head.as_ref().map(|h| (h.height, h.hash.clone())).expect("a head");
            st.chain.peer_on_branch.insert(other.into(), (seq, h, hash, now));
        }
    }

    /// Cards, votes and blocks reach every seat that is up.
    pub(super) fn talk(&mut self) {
        // one seat shows no head to each: no block becomes final by itself
        let far = |n: &str| if n == "b" || n == "a" { "c" } else { "b" };
        let shown: Vec<_> = self.w.seats.iter().map(|s| s.st.chain.peer_on_branch.get(far(&s.name)).cloned()).collect();
        for _ in 0..64 {
            let mut out = Vec::new();
            for s in self.w.seats.iter_mut().filter(|s| s.up) {
                out.extend(std::mem::take(&mut s.st.chain.lock.outbox).into_iter().map(|e| (s.name.clone(), e)));
            }
            if out.is_empty() {
                break;
            }
            for (from, e) in out {
                // the heads the seats tell each other have numbers of their own
                self.told += 1;
                let seq = 1_000 + self.told;
                for s in self.w.seats.iter_mut().filter(|s| s.up && s.name != from) {
                    let e = molt_core::EventEnvelope { prev_seq: 0, seq, ..e.clone() };
                    s.st.cmd_net_delivered(from.clone(), e, None).expect("acks");
                }
            }
        }
        for (s, was) in self.w.seats.iter_mut().zip(shown) {
            let of = far(&s.name).to_string();
            match was {
                Some(was) => s.st.chain.peer_on_branch.insert(of, was),
                None => s.st.chain.peer_on_branch.remove(&of),
            };
        }
        let ids = self.w.seats.iter().flat_map(|s| s.st.proposals.keys().copied());
        self.w.next = ids.max().unwrap_or(0).max(self.w.next);
        let i = self.lead;
        self.stand_on(&self.w.seats[i].st.chain.blocks.clone());
        self.meet();
    }

    fn stand_on(&mut self, blocks: &[molt_core::ChainBlock]) {
        self.w.b.blocks = blocks.to_vec();
        let i = self.lead;
        self.w.b.head_hash.clone_from(&self.w.seats[i].st.chain.head.as_ref().expect("a head").hash);
    }

    /// Another branch wins over what came after `without`.
    pub(super) fn displace(&mut self, without: &[molt_core::ChainBlock]) {
        for s in &mut self.w.seats {
            s.st.adopt_chain(without.to_vec());
        }
        self.stand_on(without);
        self.w.commit(key_set(&ConsulateKey::draw().expect("random")));
        self.live(3);
    }

    /// Seconds in which the seats do everything they do by themselves.
    pub(super) fn live(&mut self, secs: u64) {
        for _ in 0..secs {
            self.run(1);
            self.talk();
        }
    }

    /// Time enough for a block to count, without being final.
    pub(super) fn gate(&mut self) {
        // in steps no seat takes for having been away
        for _ in 0..=GATE / 30 {
            self.w.now += 29;
            self.live(1);
        }
    }

    pub(super) fn st(&mut self, name: &str) -> &mut State {
        self.meet();
        self.w.st(name)
    }

    pub(super) fn invite_by(&mut self, n: u8, until: u64, second_vote: bool) {
        let limits = CustomerLimits::default();
        let i = InviteSet { invite: invite_of(n), bot: BOT.into(), code: code_hash(&code(n)), until, second_vote, limits };
        self.w.commit(val(ConsulateOp::InviteSet(i)));
        self.live(1);
    }

    fn open_cards(&mut self, name: &str, op: &str) -> Vec<u64> {
        let st = self.w.st(name);
        let is = |p: &ProposalRecord| p.state == ProposalState::Proposed && p.payload.get("op").and_then(Value::as_str) == Some(op);
        st.proposals.iter().filter(|(_, p)| is(p)).map(|(id, _)| *id).collect()
    }

    /// A reply written at b to `events`, voted and applied; its id.
    pub(super) fn decided(&mut self, n: u64, text: &str, events: &[&str]) -> String {
        let id = self.propose(n, text, events);
        self.w.st("c").cmd_approve(ProposalId(id), None).expect("signs");
        self.talk();
        assert!(self.open_cards("a", "reply").is_empty(), "it seals");
        let group = &self.w.st("a").chain.consulate.group;
        let last = molt_core::consulate::bots::replies(group).pop().expect("a reply").1.version;
        self.live(4);
        last
    }

    fn propose(&mut self, n: u64, text: &str, events: &[&str]) -> u64 {
        self.live(5);
        let events: Vec<(String, Option<String>)> = events.iter().map(|e| ((*e).to_string(), None)).collect();
        let until = self.w.now + 5 * DAY;
        let put = self.w.st("b").bots_answer(&person(n), &events, (Some(text.into()), vec![]), until).expect("put up");
        self.live(5);
        let Told::Proposed { id, .. } = put else { panic!("a card") };
        id.0
    }
}

use molt_core::ProposalId;

fn view(b: &Bridge, t: &mut Town, id: &str) -> ActionView {
    b.action(t.st("a"), id).expect("an action")
}

// --- admission --------------------------------------------------------------------

/// Nobody votes, and the person counts once their block does.
#[test]
fn a_code_lets_one_person_in() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    let r = Bridge::redemption("0a", 2, 2, 2);
    assert_eq!(b.redeem(t.st("a"), r.clone()), Ok(A::Pending));
    t.live(6);
    assert_eq!(t.set(2).state, CustomerState::Active, "the seats signed it");
    for name in ABC {
        assert_eq!(b.redeem(t.st(name), r.clone()), Ok(A::Pending), "{name}: it may be displaced");
        assert_eq!(b.customers(t.st(name)).len(), 1, "{name}");
        let e = b.event(2, 1, 1, "hello");
        assert_eq!(b.events(t.st(name), vec![e]), Ok(vec![E::UnknownCustomer]), "{name}");
    }
    t.gate();
    for name in ABC {
        assert_eq!(b.redeem(t.st(name), r.clone()), Ok(A::Admitted { generation: 1 }), "{name}");
        assert_eq!(b.customers(t.st(name)).len(), 2, "{name}");
    }
    let rows = t.st("c").bridge_customers(&b.key, BOT, "").expect("told");
    assert_eq!(rows.iter().find(|c| c.customer == person(2)).and_then(|c| c.context_id.clone()), Some(chat(2)));
    // the same call id with something else in it
    assert_eq!(b.redeem(t.st("a"), Bridge::redemption("0a", 2, 2, 3)), Err(No::OpReused));
}

/// Two accounts showed one code: no seat signs by itself, the members choose,
/// and the other hears so at whichever door.
#[test]
fn of_two_with_one_code_the_members_let_one_in() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    let (one, two) = (Bridge::redemption("0a", 2, 2, 2), Bridge::redemption("0b", 2, 2, 3));
    assert_eq!(b.redeem(t.st("a"), one.clone()), Ok(A::Pending));
    assert_eq!(b.redeem(t.st("b"), two.clone()), Ok(A::Pending));
    t.live(200);
    assert_eq!(molt_core::consulate::bots::customers(&t.w.st("a").chain.consulate.group).len(), 1);
    let cards = t.open_cards("c", "customer_set");
    assert_eq!(cards.len(), 2);
    assert!(!cards.iter().any(|id| { let st = t.w.st("c"); st.admits_by_itself(&st.proposals[id].payload) }));
    t.w.st("c").cmd_approve(ProposalId(cards[0]), None).expect("signs");
    t.talk();
    t.live(5);
    assert_eq!(b.redeem(t.st("c"), one.clone()), Ok(A::Pending));
    assert_eq!(b.redeem(t.st("c"), two.clone()), Ok(A::Pending));
    t.gate();
    for name in ABC {
        let mut both = [b.redeem(t.st(name), one.clone()), b.redeem(t.st(name), two.clone())];
        both.sort_by_key(|r| *r != Ok(A::Admitted { generation: 1 }));
        assert_eq!(both, [Ok(A::Admitted { generation: 1 }), Ok(A::Used)], "{name}");
    }
    assert!(t.open_cards("a", "customer_set").is_empty(), "the loser's card is closed");
}

/// Whoever is in stays in, and the second invitation is there for somebody
/// else.
#[test]
fn a_customer_uses_no_second_invitation() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    assert_eq!(b.redeem(t.st("a"), Bridge::redemption("0a", 2, 2, 1)), Ok(A::Admitted { generation: 1 }));
    t.live(5);
    assert_eq!(b.redeem(t.st("b"), Bridge::redemption("0b", 2, 2, 2)), Ok(A::Pending));
    t.live(6);
    assert_eq!(t.set(2).gen, 1);
}

#[test]
fn a_redemption_that_cannot_pass_is_told_so() {
    let (mut t, b) = Town::served();
    t.invite_by(2, t.w.now + 500, false);
    t.invite_by(3, T0 + 5 * DAY, false);
    let redeem = |t: &mut Town, op: &str, invite, with, n| b.redeem(t.st("a"), Bridge::redemption(op, invite, with, n));
    assert_eq!(redeem(&mut t, "0a", 2, 3, 2), Ok(A::WrongCode));
    assert_eq!(redeem(&mut t, "0b", 9, 9, 2), Ok(A::WrongCode), "no such invitation");
    t.change(1, CustomerState::Blocked);
    assert_eq!(redeem(&mut t, "0c", 3, 3, 1), Ok(A::Blocked));
    t.w.commit(val(ConsulateOp::InviteEnd(InviteEnd { invite: invite_of(3) })));
    assert_eq!(redeem(&mut t, "0d", 3, 3, 2), Ok(A::Pending), "its end may be displaced");
    t.w.finalize();
    assert_eq!(redeem(&mut t, "0d", 3, 3, 2), Ok(A::Ended));
    t.skip(500);
    assert_eq!(redeem(&mut t, "0e", 2, 2, 2), Ok(A::Expired));
    assert_eq!(redeem(&mut t, "0f", 1, 1, 2), Ok(A::Used));
    let stored = t.open("a").shelf.roots().filter(|(_, e)| e.records().any(|h| matches!(h.rec, BotRecord::Redemption(_)))).count();
    assert_eq!(stored, 0, "none was open to it");
}

/// With a second vote the card asks the members, the drafting seat's too.
#[test]
fn a_second_vote_asks_the_members() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, true);
    let r = Bridge::redemption("0a", 2, 2, 2);
    b.redeem(t.st("a"), r.clone()).expect("told");
    t.live(8);
    let card = t.open_cards("c", "customer_set");
    assert_eq!(card.len(), 1);
    for name in ABC {
        assert_eq!(t.w.st(name).chain_approval_count(card[0]), 0, "{name}: nobody voted");
    }
    for name in ["b", "c"] {
        t.w.st(name).cmd_decline(ProposalId(card[0]), None).expect("declines");
        t.talk();
    }
    t.live(200);
    assert!(t.open_cards("a", "customer_set").is_empty(), "nor put up again");
    assert_eq!(b.redeem(t.st("a"), r), Ok(A::Declined));
}

#[test]
fn a_second_vote_that_passes_admits() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, true);
    b.redeem(t.st("a"), Bridge::redemption("0a", 2, 2, 2)).expect("told");
    t.live(8);
    let card = t.open_cards("c", "customer_set");
    for name in ["b", "c"] {
        t.w.st(name).cmd_approve(ProposalId(card[0]), None).expect("signs");
        t.talk();
    }
    assert_eq!(t.set(2).state, CustomerState::Active);
}

/// The door that took it is gone: another seat drafts.
#[test]
fn an_admission_does_not_hang_on_one_seat() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    b.redeem(t.st("a"), Bridge::redemption("0a", 2, 2, 2)).expect("told");
    // it reaches the others, and no card does
    t.w.st("a").chain.lock.outbox.clear();
    t.run(1);
    t.w.st("a").chain.lock.outbox.clear();
    t.w.seats[0].up = false;
    t.lead = 1;
    t.live(5);
    assert!(t.open_cards("b", "customer_set").is_empty());
    t.live(240);
    assert_eq!(t.set(2).state, CustomerState::Active);
}

/// Exactly one operation follows from a redemption; no other is signed, by
/// nobody.
#[test]
fn no_other_admission_is_signed() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, true);
    let one = molt_core::consulate::bots::admission(&t.w.st("a").chain.consulate.group, &invite_of(2), &chat(2)).expect("the one");
    let vote = |c: &CustomerSet| val(ConsulateOp::CustomerSet(c.clone()));
    assert_eq!(t.blocker(vote(&one)), Some(Why::NothingAsks), "nobody showed the code");
    b.redeem(t.st("a"), Bridge::redemption("0a", 2, 2, 2)).expect("told");
    assert_eq!(t.blocker(vote(&one)), None);
    let other = CustomerSet { customer: person(3), ..one.clone() };
    assert_eq!(t.blocker(vote(&other)), Some(Why::NothingAsks));
    let bot = BotSet { rev: 2, state: BotState::Paused, ..t.bot() };
    t.w.commit(val(ConsulateOp::BotSet(bot)));
    assert_eq!(t.blocker(vote(&one)), Some(Why::BotRests));
    t.w.now = T0 + 6 * DAY;
    t.w.see();
    assert_eq!(t.blocker(vote(&one)), Some(Why::TooLate));
}

/// Two invitations redeemed before either decided: after an end the one left
/// over brings nobody back.
#[test]
fn a_redemption_is_for_one_generation() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    t.invite_by(3, T0 + 5 * DAY, false);
    let (one, two) = (Bridge::redemption("0a", 2, 2, 2), Bridge::redemption("0b", 3, 3, 2));
    for name in ["a", "b"] {
        // neither knows of the other's yet
        let r = if name == "a" { one.clone() } else { two.clone() };
        assert_eq!(b.redeem(t.st(name), r), Ok(A::Pending));
    }
    t.live(200);
    t.gate();
    assert_eq!((t.set(2).gen, t.set(2).state), (1, CustomerState::Active));
    t.change(2, CustomerState::Ended);
    t.live(200);
    t.gate();
    assert_eq!((t.set(2).gen, t.set(2).state), (1, CustomerState::Ended), "ended is ended");
    assert!(b.customers(t.st("a")).contains(&(person(2), 1, CustomerState::Ended)), "the bridge has the number");
    let used = |r: &Redemption| t.w.seats[0].st.chain.consulate.group.iter().any(|(_, p)| p["op"] == "invite_closed" && p["invite"] == r.invite.as_str());
    let (used, left) = if used(&one) { (one, two) } else { (two, one) };
    assert_eq!(b.redeem(t.st("a"), used), Ok(A::Used));
    let before = t.open("a").shelf.rows();
    assert_eq!(b.redeem(t.st("a"), left.clone()), Err(No::WrongGen { gen: 2 }));
    assert_eq!(b.redeem(t.st("a"), Redemption { op: "0c".repeat(32), gen: 3, ..left.clone() }), Err(No::WrongGen { gen: 2 }));
    assert_eq!(b.redeem(t.st("a"), Redemption { op: "0d".repeat(32), gen: 2, ..Bridge::redemption("0d", 3, 3, 7) }), if left.invite == invite_of(3) { Err(No::WrongGen { gen: 1 }) } else { Ok(A::Used) });
    assert_eq!(t.open("a").shelf.rows(), before, "nothing is stored");
    // the code still in hand, with the right number
    assert_eq!(b.redeem(t.st("a"), Redemption { op: "0e".repeat(32), gen: 2, ..left }), Ok(A::Pending));
    t.live(6);
    assert_eq!((t.set(2).gen, t.set(2).state), (2, CustomerState::Active));
}

/// A machine that lost its bot lets nobody in with what it brought before.
#[test]
fn a_former_machine_lets_nobody_in() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    let bot = BotSet { rev: 2, state: BotState::Paused, ..t.bot() };
    t.w.commit(val(ConsulateOp::BotSet(bot)));
    let r = Bridge::redemption("0a", 2, 2, 2);
    assert_eq!(b.redeem(t.st("a"), r.clone()), Ok(A::Pending));
    t.live(5);
    let machine = derive_identity_key(&[2; 32], "machine");
    let bot = t.bot();
    let run = Machine { key: t.another_key(), pk: machine.1.clone() };
    t.w.commit(val(ConsulateOp::BotSet(BotSet { rev: 3, state: BotState::On, past: bot.past_with(Some(&run)), machine: Some(run), ..bot })));
    let one = molt_core::consulate::bots::admission(&t.w.st("a").chain.consulate.group, &invite_of(2), &chat(2)).expect("the one");
    t.live(200);
    assert!(t.open_cards("a", "customer_set").is_empty(), "nobody drafts");
    assert_eq!(t.blocker(val(ConsulateOp::CustomerSet(one))), Some(Why::NothingAsks), "nor signs");
    let new = Bridge { machine, ..Bridge::of(&t) };
    assert_eq!(new.redeem(t.st("b"), r), Ok(A::Pending));
    t.live(6);
    assert_eq!(t.set(2).state, CustomerState::Active, "the present one's word does");
}

/// The same account may ask twice.
#[test]
fn a_code_shown_twice_by_one_account_lets_it_in() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    b.redeem(t.st("a"), Bridge::redemption("0a", 2, 2, 2)).expect("told");
    b.redeem(t.st("b"), Bridge::redemption("0b", 2, 2, 2)).expect("told");
    t.live(8);
    assert_eq!(t.set(2).state, CustomerState::Active);
}

/// Two contents under one operation id: nobody can tell which was meant.
#[test]
fn a_reused_operation_id_lets_nobody_in() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    t.invite_by(3, T0 + 5 * DAY, false);
    let (one, two) = (Bridge::redemption("0a", 2, 2, 2), Bridge::redemption("0a", 3, 3, 3));
    assert_eq!(b.redeem(t.st("a"), one.clone()), Ok(A::Pending));
    assert_eq!(b.redeem(t.st("a"), two.clone()), Err(No::OpReused));
    t.live(200);
    assert!(t.open_cards("a", "customer_set").is_empty());
    for (invite, n) in [(2, 2), (3, 3)] {
        let c = molt_core::consulate::bots::admission(&t.w.st("a").chain.consulate.group, &invite_of(invite), &chat(n)).expect("the one");
        assert_eq!(t.blocker(val(ConsulateOp::CustomerSet(c))), Some(Why::NothingAsks));
    }
    for name in ABC {
        assert_eq!(b.redeem(t.st(name), one.clone()), Err(No::OpReused), "{name}");
        assert_eq!(b.redeem(t.st(name), two.clone()), Err(No::OpReused), "{name}");
        let root = molt_core::ext_store::bots::redemption_root(BOT, &one.op);
        assert_eq!(t.records(name, &root).len(), 2, "{name}: the members see both");
    }
}

/// The ten minutes hold for an end too, without a word on its being final.
#[test]
fn an_ended_invitation_reads_so_after_ten_minutes() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    t.w.commit(val(ConsulateOp::InviteEnd(InviteEnd { invite: invite_of(2) })));
    t.live(1);
    let r = Bridge::redemption("0a", 2, 2, 2);
    assert_eq!(b.redeem(t.st("a"), r.clone()), Ok(A::Pending));
    t.gate();
    let height = t.w.st("a").chain.head.as_ref().expect("a head").height;
    assert!(!t.w.st("a").is_final(height));
    assert_eq!(b.redeem(t.st("a"), r), Ok(A::Ended));
}

/// Its card comes back with the invitation, and the votes on it.
#[test]
fn an_admission_card_opens_again() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, true);
    b.redeem(t.st("a"), Bridge::redemption("0a", 2, 2, 2)).expect("told");
    t.live(8);
    let card = t.open_cards("a", "customer_set")[0];
    t.w.st("b").cmd_approve(ProposalId(card), None).expect("signs");
    t.talk();
    let without = t.w.st("a").chain.blocks.clone();
    t.w.commit(val(ConsulateOp::InviteEnd(InviteEnd { invite: invite_of(2) })));
    t.live(2);
    assert_eq!(t.w.st("a").proposals[&card].state, ProposalState::Rejected);
    t.displace(&without);
    t.live(5);
    for name in ABC {
        assert_eq!(t.open_cards(name, "customer_set"), [card], "{name}");
    }
}

/// A seat that starts again answers no bridge before it compared its store.
#[test]
fn a_seat_that_was_away_compares_first() {
    let (mut t, b) = Town::served();
    t.invite_by(2, T0 + 5 * DAY, false);
    let id = t.decided(1, "hello", &[]);
    t.gate();
    assert_eq!(b.report(t.st("a"), &id, begun(1)), Ok(ReportResult::Stored));
    t.live(5);
    let now = t.w.now;
    let st = t.w.st("c");
    assert_eq!(st.with_ext::<Bots, _>(|st, o| st.ext_write(o, now)), Some(true));
    t.w.seats[2].up = false;
    assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    t.live(5);
    t.w.seats[2].up = true;
    t.w.st("c").ext_bots.open = None;
    let now = t.w.now;
    t.st("c").ext_beat::<Bots>(now);
    assert!(t.open("c").shelf.meta.synced, "by the disk it is");
    assert_eq!(b.action(t.st("c"), &id), Err(No::NotSynced));
    t.live(190);
    assert_eq!(view(&b, &mut t, &id).state, DeliveryState::Done);
    assert_eq!(b.action(t.st("c"), &id).map(|v| v.state), Ok(DeliveryState::Done));
    // lacking nothing it asks too, and does not wait for the next list
    let now = t.w.now;
    assert_eq!(t.w.st("c").with_ext::<Bots, _>(|st, o| st.ext_write(o, now)), Some(true));
    t.w.st("c").ext_bots.open = None;
    t.st("c").ext_beat::<Bots>(now);
    assert_eq!(b.action(t.st("c"), &id), Err(No::NotSynced));
    t.live(10);
    assert_eq!(b.action(t.st("c"), &id).map(|v| v.state), Ok(DeliveryState::Done));
}

// --- intake -----------------------------------------------------------------------

#[test]
fn an_event_is_told_what_became_of_it() {
    let (mut t, b) = Town::served();
    let send = |t: &mut Town, at: &str, all: Vec<Event>| b.events(t.st(at), all).expect("told");
    let (one, two) = (b.event(1, 1, 1, "one"), b.event(1, 1, 1, "two"));
    assert_eq!(send(&mut t, "a", vec![one.clone()]), [E::Stored]);
    assert_eq!(send(&mut t, "a", vec![one.clone(), two.clone()]), [E::Duplicate, E::Conflict]);
    t.live(5);
    assert_eq!(send(&mut t, "b", vec![one.clone(), two.clone()]), [E::Duplicate, E::Duplicate]);
    let unknown = b.event(7, 1, 1, "one");
    assert_eq!(send(&mut t, "a", vec![unknown, b.event(1, 2, 2, "ahead")]), [E::UnknownCustomer; 2]);
    let file = molt_core::ext_store::ExtFile { name: x("a.txt"), mime: x("text/plain"), size: 1, sha256: "0a".repeat(32) };
    let with = Event { files: vec![file], ..b.event(1, 1, 3, "see") };
    assert_eq!(send(&mut t, "a", vec![with, b.event(1, 1, 4, "after")]), [E::FileMissing, E::AfterEarlier]);
    // a second message, then the customer's three are open
    assert_eq!(send(&mut t, "a", vec![b.event(1, 1, 5, "x"), b.event(1, 1, 6, "x")]), [E::Stored; 2]);
    let full = send(&mut t, "a", vec![b.event(1, 1, 7, "x"), b.event(1, 1, 8, "x")]);
    assert!(matches!(full[..], [E::Limit { .. }, E::AfterEarlier]), "{full:?}");
    assert_eq!(send(&mut t, "a", vec![one]), [E::Duplicate], "a repeat costs nothing");
}

#[test]
fn a_customer_has_limits_of_their_own() {
    let (mut t, b) = Town::served();
    let c = t.set(1);
    let limits = CustomerLimits { open: Some(100), bytes: Some(1_024), per_min: Some(2), per_hour: Some(3) };
    t.w.commit(val(ConsulateOp::CustomerSet(CustomerSet { rev: c.rev + 1, limits, ..c })));
    let send = |t: &mut Town, m| b.events(t.st("a"), vec![b.event(1, 1, m, "x")]).expect("told")[0];
    assert_eq!(b.events(t.st("a"), vec![b.event(1, 1, 90, &"x".repeat(1_025)), b.event(1, 1, 91, "x")]), Ok(vec![E::TooLarge, E::Stored]));
    assert_eq!(send(&mut t, 2), E::Stored);
    let E::Limit { retry_after } = send(&mut t, 3) else { panic!("a third in a minute") };
    assert!((50..=60).contains(&retry_after), "{retry_after}");
    t.skip(60);
    assert_eq!(send(&mut t, 3), E::Stored);
    t.skip(60);
    let E::Limit { retry_after } = send(&mut t, 4) else { panic!("a fourth in an hour") };
    assert!(retry_after > 3_000, "{retry_after}");
}

/// A block, a return and a seat that starts from nothing: what was written
/// before does not come in under the new generation.
#[test]
fn an_old_generation_is_not_taken_in() {
    let (mut t, b) = Town::served();
    t.change(1, CustomerState::Blocked);
    assert_eq!(b.events(t.st("a"), vec![b.event(1, 1, 1, "one")]), Ok(vec![E::StaleGeneration]));
    t.change(1, CustomerState::Active);
    t.gate();
    let st = t.w.st("c");
    st.ext_bots.open = None;
    st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
    // it knows nobody for how long the others waited
    t.live(200);
    assert!(b.customers(t.st("c")).is_empty());
    t.gate();
    for name in ["a", "c"] {
        let both = vec![b.event(1, 1, 1, "one"), b.event(1, 2, 1, "one")];
        assert_eq!(b.events(t.st(name), both).expect("told")[0], E::StaleGeneration, "{name}");
        t.live(5);
    }
    assert_eq!(b.customers(t.st("c")), [(person(1), 2, CustomerState::Active)]);
}

#[test]
fn a_hold_stops_at_every_door_until_its_end() {
    let (mut t, b) = Town::served();
    t.w.st("b").bots_hold(&person(1), Some(1_000)).expect("held");
    let until = t.w.now + 1_000;
    t.live(5);
    assert_eq!(b.events(t.st("a"), vec![b.event(1, 1, 1, "x"), b.event(1, 1, 2, "x")]), Ok(vec![E::Held { until }, E::AfterEarlier]));
    let row = t.st("c").bridge_customers(&b.key, BOT, "").expect("told").remove(0);
    assert_eq!(row.held_until, Some(until));
    // c was away and hears of a hold that is over
    let h = t.hold("a", t.set(1).rev, (t.w.now - 500, t.w.now - 1), false);
    t.w.st("b").bots_hold(&person(1), None).expect("ended");
    t.live(5);
    t.send("a", "c", &[h]);
    assert_eq!(b.events(t.st("c"), vec![b.event(1, 1, 1, "x")]), Ok(vec![E::Stored]));
    assert!(t.w.st("b").bots_hold(&person(1), Some(1_000)).is_err(), "one per member and record");
}

#[test]
fn a_resting_bot_takes_nothing() {
    let (mut t, b) = Town::served();
    let bot = BotSet { rev: 2, state: BotState::Paused, ..t.bot() };
    t.w.commit(val(ConsulateOp::BotSet(bot)));
    assert_eq!(b.events(t.st("a"), vec![b.event(1, 1, 1, "x")]), Ok(vec![E::Paused]));
    assert_eq!(t.st("a").bridge_bots(&b.key).expect("told").bots[0].state, BotState::Paused);
}

/// A bridge has its own bots and speaks with its present machine.
#[test]
fn a_bridge_gets_only_its_own_bots() {
    let (mut t, b) = Town::served();
    let other = ConsulateKey::draw().expect("random");
    t.w.commit(key_set(&other));
    let id = other.id().to_string();
    let mine = Bridge { key: id.clone(), ..Bridge::of(&t) };
    let call = |t: &mut Town, b: &Bridge| b.events(t.st("a"), vec![b.event(1, 1, 1, "x")]);
    assert_eq!(call(&mut t, &mine), Err(No::NoBridge));
    let machine = derive_identity_key(&[4; 32], "machine");
    let second = "00000000000000b2";
    let run = Machine { key: id.clone(), pk: machine.1.clone() };
    let bot = BotSet { bot: second.into(), account: "1002".into(), machine: Some(run), ..t.bot() };
    t.w.commit(val(ConsulateOp::BotSet(bot)));
    assert_eq!(call(&mut t, &mine), Err(No::NotYourBot));
    assert_eq!(t.st("a").bridge_customers(&id, BOT, ""), Err(No::NotYourBot));
    assert_eq!(t.st("a").bridge_actions(&id, BOT, None), Err(No::NotYourBot));
    assert_eq!(t.st("a").bridge_bots(&id).expect("told").bots.iter().map(|b| b.bot.as_str()).collect::<Vec<_>>(), [second]);
    let strange = Bridge { machine, ..Bridge::of(&t) };
    assert_eq!(call(&mut t, &strange), Err(No::Machine));
    assert_eq!(call(&mut t, &b), Ok(vec![E::Stored]));
}

#[test]
fn a_contact_is_the_newest() {
    let (mut t, b) = Town::served();
    let c = |at_ms, name: &str| Contact { bot: BOT.into(), customer: person(1), context: x("1"), at_ms, reachable: true, name: x(name), username: None, home: None };
    let now = t.w.now * 1_000;
    assert_eq!(b.contact(t.st("a"), c(now, "one")), Ok(ContactResult::Stored));
    assert_eq!(b.contact(t.st("a"), c(now, "one")), Ok(ContactResult::Stored), "a repeat");
    assert_eq!(b.contact(t.st("a"), c(now - 1, "old")), Ok(ContactResult::Outdated { at_ms: now }));
    assert_eq!(b.contact(t.st("a"), c(now + 700_000, "far")), Err(No::Ahead));
    let nobody = Contact { customer: person(9), context: x("9"), ..c(now, "x") };
    assert_eq!(b.contact(t.st("a"), nobody), Err(No::UnknownCustomer));
    let wrong = Contact { context: x("2"), ..c(now + 1, "x") };
    assert!(matches!(b.contact(t.st("a"), wrong), Err(No::Malformed { .. })));
}

/// What came closed takes none of the places for what is open.
#[test]
fn a_closed_event_needs_no_place() {
    let (mut t, _) = Town::served();
    let old = t.event(1, 40, "old");
    t.w.commit(discard(&t.w, &old.event.said.id()));
    let id = old.event.said.id();
    // b let in as many as a seat follows a peer to
    for m in 1..=6 {
        let e = t.event(1, m, "x");
        let i = t.intake(&e.event.said.id(), "b");
        t.send("b", "c", &[BotRecord::Event(e), i]);
    }
    let i = t.intake(&id, "b");
    t.send("b", "c", &[BotRecord::Event(old), i]);
    assert_eq!(t.closed("c", &id), Some(ClosedKind::Discard));
    let more = t.event(1, 41, "x");
    let i = t.intake(&more.event.said.id(), "b");
    t.send("b", "c", &[BotRecord::Event(more.clone()), i]);
    assert!(t.life("c", &more.event.said.id()).is_none(), "the places are taken");
}

/// Of several receipts by one seat the first counts, however they came.
#[test]
fn receipts_that_waited_are_held_against_each_other() {
    for backwards in [false, true] {
        let (mut t, _) = Town::served();
        let e = t.event(1, 1, "one");
        let id = e.event.said.id();
        let epoch = t.w.st("b").consulate_mode().rev;
        let mut all: Vec<BotRecord> = [5, 4, 3].iter().map(|ago| match t.w.intake(&id, "b", t.w.now - ago, epoch) {
            ExtRecord::Intake(i) => BotRecord::Intake(i),
            _ => panic!("an intake"),
        }).collect();
        let first = all[0].clone();
        if backwards {
            all.reverse();
        }
        t.send("b", "c", &all);
        t.send("b", "c", &[BotRecord::Event(e)]);
        let kept: Vec<BotRecord> = t.open("c").shelf.root(&hash_of(&id)).expect("open").records().map(|h| h.rec.clone()).filter(|r| matches!(r, BotRecord::Intake(_))).collect();
        assert_eq!(kept, [first], "backwards: {backwards}");
    }
}

/// A bridge that lost its store learns from the DAO what it signs with and
/// where each customer is; no log shows the chat.
#[test]
fn a_bridge_without_its_store_finds_its_customers() {
    let (mut t, b) = Town::served();
    assert_eq!(t.st("a").bridge_bots(&b.key).expect("told").republic, t.w.rid());
    let row = |t: &mut Town, name: &str| t.st(name).bridge_customers(&b.key, BOT, "").expect("told").remove(0);
    assert_eq!(row(&mut t, "a").context, None, "no contact yet");
    let c = Contact { bot: BOT.into(), customer: person(1), context: x("1"), at_ms: t.w.now * 1_000, reachable: true, name: x("one"), username: None, home: None };
    b.contact(t.st("a"), c).expect("kept");
    t.live(5);
    for name in ABC {
        let r = row(&mut t, name);
        assert_eq!((r.context.as_ref(), r.context_id.as_ref()), (Some(&x("1")), Some(&chat(1))), "{name}");
        assert!(format!("{r:?}").contains("context: Some(<1 bytes>)"), "{r:?}");
    }
}

// --- delivery ---------------------------------------------------------------------

#[test]
fn a_reply_goes_out_once_its_block_counts() {
    let (mut t, mut b) = Town::served();
    let e = b.event(1, 1, 1, "hello?");
    b.events(t.st("a"), vec![e.clone()]).expect("told");
    let id = t.decided(1, "hello", &[&e.id()]);
    assert_eq!(b.action(t.st("a"), &id), Err(No::NotFound), "it may be displaced");
    assert!(b.actions(t.st("a")).is_empty());
    assert_eq!(b.report(t.st("a"), &id, begun(1)), Err(No::NotFound));
    t.gate();
    assert_eq!(b.actions(t.st("a")).len(), 1);
    let v = view(&b, &mut t, &id);
    assert_eq!((v.stop, v.text, v.state), (None, Some(x("hello")), DeliveryState::Waiting));
    b.deliver(&mut t, "a", &id, 2).expect("delivered");
    assert_eq!(b.sent, [(id.clone(), 0), (id.clone(), 1)]);
    let v = view(&b, &mut t, &id);
    assert_eq!((v.stop, v.text, v.state), (Some(Stop::Ended), None, DeliveryState::Done));
    t.live(5);
    assert!(b.actions(t.st("c")).is_empty());
}

/// While a fork is open no time counts.
#[test]
fn the_gate_stands_still_while_the_consulate_rests() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    let rev = t.w.st("a").consulate_mode().rev;
    t.w.commit(mode(rev + 1, "paused", 0));
    assert_eq!(t.w.st("a").release_held(), Some("paused"));
    t.gate();
    t.w.commit(mode(rev + 2, "on", 0));
    t.live(5);
    assert_eq!(b.action(t.st("a"), &id), Err(No::NotFound));
    t.gate();
    assert_eq!(view(&b, &mut t, &id).stop, None);
}

/// Each report follows from the one before, so one part at most is in doubt.
#[test]
fn reports_come_in_their_order() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let report = |t: &mut Town, step| b.report(t.st("a"), &id, step);
    assert_eq!(report(&mut t, accepted(0)), Err(No::NotBegun));
    assert_eq!(report(&mut t, begun(3)), Ok(ReportResult::Stored));
    assert_eq!(report(&mut t, begun(3)), Ok(ReportResult::Duplicate));
    assert_eq!(report(&mut t, accepted(1)), Err(No::PartBefore { part: 0 }));
    assert_eq!(report(&mut t, accepted(0)), Ok(ReportResult::Stored));
    assert_eq!(report(&mut t, Step::Refused { part: 0, reason: x("no") }), Ok(ReportResult::Contradicts));
    assert!(matches!(report(&mut t, accepted(3)), Err(No::Malformed { .. })));
    assert_eq!(report(&mut t, Step::Uncertain { part: 1, reason: x("") }), Ok(ReportResult::Stored));
    let v = view(&b, &mut t, &id);
    assert_eq!((v.stop, v.state, v.contradicted), (Some(Stop::Uncertain), DeliveryState::Uncertain, true));
    assert_eq!(report(&mut t, Step::Done), Err(No::PartBefore { part: 2 }));
    // the operator found it
    assert_eq!(report(&mut t, accepted(1)), Ok(ReportResult::Stored));
    assert_eq!(view(&b, &mut t, &id).next, Some(2));
    assert_eq!(report(&mut t, accepted(2)), Ok(ReportResult::Stored));
    assert_eq!(report(&mut t, Step::Done), Ok(ReportResult::Stored));
    assert_eq!(view(&b, &mut t, &id).state, DeliveryState::Done);
}

/// Which result holds follows from the contents, in either order.
#[test]
fn a_result_holds_whenever_it_comes() {
    let refused = || Step::Refused { part: 0, reason: x("no") };
    let unsure = || Step::Uncertain { part: 0, reason: x("") };
    // the first of each pair holds
    for (one, two, is_yes) in [(accepted(0), refused(), true), (accepted(0), unsure(), true), (refused(), unsure(), false)] {
        for steps in [[one.clone(), two.clone()], [two.clone(), one.clone()]] {
            let (mut t, b) = Town::served();
            let id = t.decided(1, "hello", &[]);
            t.gate();
            b.report(t.st("a"), &id, begun(2)).expect("begun");
            for step in steps {
                b.report(t.st("a"), &id, step).expect("kept");
                t.live(3);
            }
            for name in ABC {
                let v = b.action(t.st(name), &id).expect("an action");
                let holds = if is_yes { matches!(v.results[&0], PartResult::Accepted { .. }) } else { matches!(v.results[&0], PartResult::Refused { .. }) };
                assert!(holds, "{name}: {:?}", v.results);
                assert_eq!(v.next, Some(1), "{name}");
            }
        }
    }
}

/// One of three seats has it.
const ONE: Option<Stop> = Some(Stop::Seats { have: 1, need: 2 });

impl Town {
    pub(super) fn up(&mut self, names: &str) {
        for s in &mut self.w.seats {
            s.up = names.contains(&s.name);
        }
    }

    /// Seat `name` loses its store and is level again.
    fn forgets(&mut self, name: &str) {
        let st = self.w.st(name);
        st.ext_bots.open = None;
        st.active.as_ref().expect("active").handle.reset_ext_blocking(Book::Bots).expect("reset");
        self.live(200);
        assert!(self.open(name).level && self.open(name).shelf.meta.synced);
    }

    /// What seat `name` vouches for, as `at` has it.
    fn vouches(&mut self, at: &str, name: &str, id: &str) -> Vec<String> {
        let mark = |r: BotRecord| if let BotRecord::Mark(m) = r { (m.by == name).then_some(m.released) } else { None };
        self.records(at, id).into_iter().find_map(mark).unwrap_or_default()
    }

    /// The bridge's machine is another from now on.
    fn takes_over(&mut self) -> Bridge {
        let bot = self.bot();
        let machine = derive_identity_key(&[2 + u8::try_from(bot.past.len()).expect("few"); 32], "machine");
        let run = Machine { key: self.another_key(), pk: machine.1.clone() };
        self.runs(run);
        Bridge { machine, ..Bridge::of(self) }
    }

    /// The bot's machine is `run` from now on; it may have been before.
    fn runs(&mut self, run: Machine) {
        let bot = self.bot();
        self.w.commit(val(ConsulateOp::BotSet(BotSet { rev: bot.rev + 1, past: bot.past_with(Some(&run)), machine: Some(run), ..bot })));
        self.live(3);
    }
}

fn waiting(t: &mut Town) -> Vec<WakeAction> {
    let all = t.st("a").read_actions();
    all.into_iter().filter(|a| matches!(a, WakeAction::WaitingForSeats { .. })).collect()
}

/// No part leaves before more than half of the seats have what comes before
/// it: the beginning, then each result.
#[test]
fn a_part_waits_for_more_than_half_of_the_seats() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let at = t.w.now;
    t.w.arm("a", &["external"]);
    for (step, next) in [(begun(3), 0), (accepted(0), 1), (Step::Refused { part: 1, reason: x("no") }, 2)] {
        t.up("a");
        assert_eq!(b.report_told(t.st("a"), &id, at, step.clone()), Ok(ReportTold { result: ReportResult::Stored, stop: ONE }));
        t.live(5);
        let v = view(&b, &mut t, &id);
        assert_eq!((v.stop, v.next, v.text), (ONE, Some(next), None));
        assert_eq!(b.actions(t.st("a"))[0].stop, ONE);
        assert_eq!(waiting(&mut t), [WakeAction::WaitingForSeats { reply: id.clone(), have: 1, need: 2, since: at, why_here: None }]);
        assert!(t.w.wakes("a").is_empty(), "nobody can vote on it");
        t.w.arm("a", &["vote"]);
        assert!(waiting(&mut t).is_empty(), "only for who asked to hear of it");
        t.w.arm("a", &["external"]);
        assert_eq!(b.report_told(t.st("a"), &id, at, step), Ok(ReportTold { result: ReportResult::Duplicate, stop: ONE }));
        t.up("ab");
        t.live(70);
        let v = view(&b, &mut t, &id);
        assert_eq!((v.stop, v.next, v.text), (None, Some(next), Some(x("hello"))));
        assert_eq!(v.begun.map(|b| b.at), Some(at));
        assert!(waiting(&mut t).is_empty());
    }
    t.up("a");
    assert_eq!(b.report_told(t.st("a"), &id, at, accepted(2)), Ok(ReportTold { result: ReportResult::Stored, stop: Some(Stop::Ended) }));
}

/// The longest waiting is told first, and nothing before the store was
/// compared: others may know of it.
#[test]
fn the_longest_waiting_is_first() {
    let (mut t, b) = Town::served();
    t.admit(2);
    t.live(2);
    let ids = [t.decided(1, "one", &[]), t.decided(2, "two", &[])];
    t.gate();
    t.up("a");
    for (i, later) in [(0, 5), (1, 0)] {
        let at = t.w.now - 10 + later;
        assert_eq!(b.report_told(t.st("a"), &ids[i], at, begun(1)), Ok(ReportTold { result: ReportResult::Stored, stop: ONE }));
    }
    t.live(2);
    let told = |t: &mut Town| t.st("a").bots_waiting_for_seats().into_iter().map(|w| w.version).collect::<Vec<_>>();
    assert_eq!(told(&mut t), [ids[1].clone(), ids[0].clone()]);
    let o = t.open("a");
    let was = (o.shelf.meta.synced, o.met);
    (o.shelf.meta.synced, o.met) = (false, false);
    assert!(told(&mut t).is_empty());
    let o = t.open("a");
    (o.shelf.meta.synced, o.met) = was;
    assert_eq!(told(&mut t).len(), 2);
}

/// Bridge and door are lost right after the beginning. Without a majority
/// nothing had left, and a new machine sends all of it; with one, the part
/// is in doubt.
#[test]
fn a_lost_door_doubles_no_part() {
    for known in [false, true] {
        let (mut t, mut old) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        t.up(if known { "ab" } else { "a" });
        old.mood = Mood::Silent;
        let went = old.deliver(&mut t, "a", &id, 2);
        assert_eq!((went.is_ok(), old.sent.len()), (known, usize::from(known)));
        t.up("bc");
        let mut new = t.takes_over();
        let went = new.deliver(&mut t, "b", &id, 2);
        if known {
            assert_eq!(went, Err(No::Stopped { stop: Stop::Uncertain }));
            assert!(new.sent.is_empty());
            continue;
        }
        went.expect("nothing had left");
        // what the lost door had stored changes nothing any more
        t.up("abc");
        let blocks = t.w.st("b").chain.blocks.clone();
        t.w.st("a").adopt_chain(blocks);
        t.live(200);
        for name in ABC {
            let v = b_view(&new, &mut t, name, &id);
            assert_eq!((v.state, v.begun.map(|b| b.machine)), (DeliveryState::Done, Some(new.machine.1.clone())), "{name}");
        }
        assert_eq!(new.sent, [(id.clone(), 0), (id, 1)]);
    }
}

/// The earlier machine's beginning turns up after the new one's got leave: it
/// sent nothing on it, so nothing is in doubt.
#[test]
fn a_beginning_without_leave_raises_no_doubt() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.up("a");
    assert_eq!(old.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    t.up("bc");
    let mut new = t.takes_over();
    let at = t.w.now;
    assert_eq!(new.report_of(t.st("b"), &id, at, begun(2)), Ok(ReportResult::Stored));
    new.own.insert(id.clone(), at);
    t.live(3);
    t.up("abc");
    let blocks = t.w.st("b").chain.blocks.clone();
    t.w.st("a").adopt_chain(blocks);
    // the next lists tell
    (0..2).for_each(|_| t.gate());
    for name in ABC {
        let v = b_view(&new, &mut t, name, &id);
        assert_eq!((v.stop, v.state, v.contradicted), (None, DeliveryState::Begun, true), "{name}");
    }
    new.deliver(&mut t, "c", &id, 2).expect("all of it");
    assert_eq!(new.sent, [(id.clone(), 0), (id, 1)]);
}

fn b_view(b: &Bridge, t: &mut Town, name: &str, id: &str) -> ActionView {
    b.action(t.st(name), id).expect("an action")
}

/// The word on a part is known to the lost door alone: the next part had no
/// leave, and goes once after the operator's word.
#[test]
fn a_result_only_the_door_knew_doubles_no_part() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    assert_eq!(old.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    t.up("a");
    assert_eq!(old.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    assert_eq!(view(&old, &mut t, &id).stop, ONE);
    t.up("bc");
    let mut new = t.takes_over();
    assert_eq!(new.deliver(&mut t, "b", &id, 2), Err(No::Stopped { stop: Stop::Uncertain }));
    assert_eq!(new.report(t.st("b"), &id, accepted(0)), Ok(ReportResult::Stored));
    new.deliver(&mut t, "b", &id, 2).expect("the rest");
    assert_eq!(new.sent, [(id, 1)]);
}

/// Two copies of one bridge: the seats name one beginning, and the other copy
/// hears that it is not its own.
#[test]
fn of_two_copies_of_a_bridge_one_sends() {
    let (mut t, mut one) = Town::served();
    let mut two = Bridge::of(&t);
    let id = t.decided(1, "hello", &[]);
    t.gate();
    one.mood = Mood::Silent;
    one.deliver(&mut t, "a", &id, 2).expect("the first part");
    t.live(1);
    let at = t.w.now;
    let told = Ok(ReportTold { result: ReportResult::Contradicts, stop: Some(Stop::Contradicts) });
    assert_eq!(two.report_told(t.st("b"), &id, at, begun(2)), told);
    two.own.insert(id.clone(), at);
    t.live(3);
    assert_eq!(two.deliver(&mut t, "b", &id, 2), Err(No::Stopped { stop: Stop::Contradicts }));
    one.report(t.st("a"), &id, accepted(0)).expect("told");
    one.mood = Mood::Takes;
    one.deliver(&mut t, "a", &id, 2).expect("the rest");
    assert_eq!((one.sent.len(), two.sent.len()), (2, 0));
}

/// The first beginning a seat holds stays the one it names: past a restart
/// before or after its mark went out, and when the mark is made anew.
#[test]
fn a_seat_names_one_beginning_for_good() {
    for early in [true, false] {
        let (mut t, b) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        t.up("a");
        let now = t.w.now;
        assert_eq!(b.report_of(t.st("a"), &id, now, begun(2)), Ok(ReportResult::Stored));
        let first = t.vouches("a", "a", &id);
        assert_eq!(first.len(), 1, "with the answer");
        if !early {
            t.up("ab");
            t.live(3);
            assert_eq!(t.vouches("b", "a", &id), first);
            t.up("a");
        }
        // as a crash leaves it: nothing more is written
        t.w.st("a").ext_bots.open = None;
        t.live(1);
        // one of before, and by another machine: it would win any comparison
        let r = BotRecord::Report(b.sign(Report { bot: BOT.into(), action: id.clone(), at: now - 50, step: begun(1) }));
        t.send("b", "a", &[r]);
        t.live(70);
        assert_eq!(t.vouches("a", "a", &id), first);
        t.up("ac");
        t.live(200);
        assert_eq!(t.vouches("c", "a", &id), first);
        b.report(t.st("a"), &id, Step::Cancelled).expect("ended");
        t.live(5);
        let mark = t.records("c", &id).into_iter().find_map(|r| if let BotRecord::Mark(m) = r { (m.by == "a").then_some(m) } else { None });
        assert!(mark.is_some_and(|m| m.closed.is_some() && m.released == first), "a new mark");
    }
}

/// A seat that lost its memory may have named another beginning: it names
/// none for what was decided before, and serves for what comes after.
#[test]
fn a_seat_without_its_memory_names_nothing_of_before() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.forgets("c");
    t.gate();
    let next = t.decided(1, "more", &[]);
    t.gate();
    t.up("ac");
    assert_eq!(b.report(t.st("a"), &id, begun(1)), Ok(ReportResult::Stored));
    t.live(70);
    assert!(t.vouches("a", "c", &id).is_empty());
    assert_eq!(view(&b, &mut t, &id).stop, ONE);
    // and one it did name comes back to it
    t.up("abc");
    t.live(70);
    let named = t.vouches("a", "b", &id);
    assert_eq!(named.len(), 1);
    t.forgets("b");
    assert_eq!(t.vouches("b", "b", &id), named);
    assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    t.up("ac");
    assert_eq!(b.report(t.st("a"), &next, begun(1)), Ok(ReportResult::Stored));
    t.live(3);
    assert_eq!(view(&b, &mut t, &next).stop, None);
}

/// The time of a beginning is looked at each time, also of one that is here.
#[test]
fn a_repeated_beginning_has_to_have_a_time_too() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let at = t.w.now + 300;
    assert_eq!(b.report_of(t.st("a"), &id, at, begun(1)), Ok(ReportResult::Stored));
    assert_eq!(b.report_of(t.st("a"), &id, at, begun(1)), Ok(ReportResult::Duplicate));
    let i = t.w.at("a");
    t.w.seats[i].ahead = -3_600;
    assert_eq!(b.report_of(t.st("a"), &id, at, begun(1)), Err(molt_core::consulate::door::BridgeRefusal::Ahead));
    t.w.seats[i].ahead = 0;
    assert_eq!(b.report_of(t.st("a"), &id, at, begun(1)), Ok(ReportResult::Duplicate));
}

/// Two seats name two beginnings and the third is away: a person is asked, and
/// reads that a seat is missing.
#[test]
fn a_seat_that_is_away_stands_beside_the_doubt() {
    let (mut t, old) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.up("a");
    old.report(t.st("a"), &id, begun(2)).expect("begun");
    t.up("bc");
    let new = t.takes_over();
    t.up("b");
    new.report(t.st("b"), &id, begun(2)).expect("begun");
    let blocks = t.w.st("b").chain.blocks.clone();
    t.w.st("a").adopt_chain(blocks);
    t.up("ab");
    t.live(65);
    for name in ["a", "b"] {
        t.meet();
        let ask = Command::ConsulateCustomer { customer: person(1) };
        let Ok(Told::ConsulateCustomer(v)) = t.w.st(name).ask(crate::check::Caller::Window, ask) else { panic!("a customer") };
        let r = &v.replies[0];
        assert_eq!((r.stop.as_ref(), r.seats), (Some(&Stop::Contradicts), Some(SeatsHave { have: 1, need: 2 })), "{name}");
    }
}

/// Where the seats left cannot make a majority any more, waiting ends: also
/// at a door that has their marks and not the reports these name.
#[test]
fn seats_that_can_never_agree_are_no_wait() {
    let (_, b) = Town::served();
    let report = |step| BotRecord::Report(b.sign(Report { bot: BOT.into(), action: "ac".repeat(32), at: T0, step }));
    let name = |r: &BotRecord| if let BotRecord::Report(r) = r { report_name(r) } else { panic!("a report") };
    let mark = |by: &str, released: &[&str]| {
        let released = released.iter().map(ToString::to_string).collect();
        BotRecord::Mark(Mark { request: "ac".repeat(32), by: by.into(), n: 1, stored: true, ack: false, closed: None, released, sig: String::new() })
    };
    let (first, result) = (report(begun(2)), report(accepted(0)));
    let (one, sent) = (name(&first), name(&result));
    let stop = |reports: &[&BotRecord], marks: &[BotRecord], n: usize| {
        let recs: Vec<&BotRecord> = reports.iter().copied().chain(marks).collect();
        let seats = ABC[..n].iter().map(ToString::to_string).collect();
        seats_stop(&recs, &seats, &delivery_by(&recs, &seats, Some(&b.machine.1)), Some(&b.machine.1)).map(|s| s.0)
    };
    let split = [mark("a", &[&one]), mark("b", &["another"])];
    assert_eq!(stop(&[&first], &split, 3), Some(Stop::Seats { have: 1, need: 2 }), "the third may");
    assert_eq!(stop(&[&first], &split, 2), Some(Stop::Contradicts));
    // of a former machine a person is asked, and told whether a seat may still help
    for (n, away) in [(3, Some(SeatsHave { have: 1, need: 2 })), (2, None)] {
        let recs: Vec<&BotRecord> = std::iter::once(&first).chain(&split).collect();
        let seats = ABC[..n].iter().map(ToString::to_string).collect();
        let d = delivery_by(&recs, &seats, Some(&b.machine.1));
        assert_eq!(seats_stop(&recs, &seats, &d, Some("another machine")), Some((Stop::Contradicts, away)));
    }
    let split = [mark("a", &[&one, &sent]), mark("b", &[&one, "another"])];
    assert_eq!(stop(&[&first, &result], &split, 3), Some(Stop::Seats { have: 1, need: 2 }));
    assert_eq!(stop(&[&first, &result], &split, 2), Some(Stop::Uncertain));
    // the last part a `begun` can name, too
    let last = u32::try_from(PARTS_MAX).expect("few") - 1;
    let first = report(begun(PARTS_MAX));
    let results: Vec<BotRecord> = (0..=last).map(|p| report(accepted(p))).collect();
    let all: Vec<String> = std::iter::once(&first).chain(&results).map(name).collect();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    let other = [&all[..all.len() - 1], &["another"]].concat();
    let recs: Vec<&BotRecord> = std::iter::once(&first).chain(&results).collect();
    assert_eq!(stop(&recs, &[mark("a", &all), mark("b", &other)], 3), Some(Stop::Seats { have: 1, need: 2 }));
    assert_eq!(stop(&recs, &[mark("a", &all), mark("b", &other)], 2), Some(Stop::Uncertain));
}

/// A seat set back to an older copy of its store named a beginning that copy
/// does not know: it names no other before it heard its own mark again.
#[test]
fn a_seat_set_back_hears_first_what_it_named() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let now = t.w.now;
    let dir = t.w.seats.iter().find(|s| s.name == "c").expect("a seat").dir.join(Book::Bots.as_str());
    let copy = tempfile::tempdir().expect("a place");
    let st = t.w.st("c");
    assert_eq!(st.with_ext::<Bots, _>(|st, o| st.ext_write(o, now)), Some(true));
    copy_all(&dir, copy.path());
    assert_eq!(b.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    t.live(3);
    let named = t.vouches("a", "c", &id);
    assert_eq!(named.len(), 1);

    t.up("c");
    t.w.st("c").ext_bots.open = None;
    std::fs::remove_dir_all(&dir).expect("gone");
    copy_all(copy.path(), &dir);
    t.live(1);
    assert!(t.vouches("c", "c", &id).is_empty(), "the old copy");
    let r = BotRecord::Report(b.sign(Report { bot: BOT.into(), action: id.clone(), at: now - 50, step: begun(1) }));
    t.send("b", "c", &[r]);
    t.live(70);
    assert!(t.vouches("c", "c", &id).is_empty());
    t.up("abc");
    t.live(200);
    assert_eq!(t.vouches("c", "c", &id), named);
}

fn copy_all(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).expect("a place");
    for e in std::fs::read_dir(from).expect("a folder") {
        let e = e.expect("an entry");
        let to = to.join(e.file_name());
        if e.path().is_dir() { copy_all(&e.path(), &to) } else { std::fs::copy(e.path(), to).map(|_| ()).expect("copied") }
    }
}

/// The seats name two beginnings and never agree: nothing goes out until the
/// bridge reports an end, which frees the customer's later replies.
#[test]
fn a_reply_begun_twice_stops() {
    let (mut t, mut b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    let next = t.decided(1, "more", &[]);
    t.forgets("c");
    t.gate();
    // neither door knows of the other
    assert_eq!(b.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    assert_eq!(b.report(t.st("b"), &id, begun(1)), Ok(ReportResult::Stored));
    t.live(5);
    for name in ABC {
        let v = b.action(t.st(name), &id).expect("an action");
        assert_eq!((v.stop, v.next, v.text, v.contradicted), (Some(Stop::Contradicts), None, None, true), "{name}");
        let both = t.records(name, &id).iter().filter(|r| matches!(r, BotRecord::Report(_))).count();
        assert_eq!(both, 2, "{name}: both stay");
        assert_eq!(b.report(t.st(name), &next, begun(1)), Err(No::Stopped { stop: Stop::Earlier }), "{name}");
    }
    assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    assert_eq!(view(&b, &mut t, &id).state, DeliveryState::Uncertain, "one of one or of two");
    assert_eq!(b.report(t.st("a"), &id, Step::Cancelled), Ok(ReportResult::Stored));
    t.live(3);
    b.deliver(&mut t, "a", &next, 1).expect("the later one is free");
}

/// What a machine of a branch that went said settles nothing: the present
/// one's word on the same is kept and contradicts nothing.
#[test]
fn a_displaced_machines_word_is_no_duplicate() {
    for same in [true, false] {
        let (mut t, b) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        assert_eq!(b.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
        t.live(3);
        let without = t.w.st("a").chain.blocks.clone();
        let machine = derive_identity_key(&[2; 32], "machine");
        let bot = t.bot();
        let run = Machine { key: t.another_key(), pk: machine.1.clone() };
        t.w.commit(val(ConsulateOp::BotSet(BotSet { rev: 2, past: bot.past_with(Some(&run)), machine: Some(run), ..bot })));
        t.live(3);
        let other = Bridge { machine, ..Bridge::of(&t) };
        let e = b.event(1, 1, 1, "one");
        let c = Contact { bot: BOT.into(), customer: person(1), context: x("1"), at_ms: t.w.now * 1_000, reachable: true, name: x("one"), username: None, home: None };
        assert_eq!(other.report(t.st("a"), &id, if same { accepted(0) } else { Step::Refused { part: 0, reason: x("no") } }), Ok(ReportResult::Stored));
        assert_eq!(other.events(t.st("a"), vec![e.clone()]), Ok(vec![E::Stored]));
        assert_eq!(other.contact(t.st("a"), c.clone()), Ok(ContactResult::Stored));
        t.live(3);
        t.displace(&without);
        t.live(62);
        // the seats named what the machine that went told of the first part
        let v = view(&b, &mut t, &id);
        assert_eq!((v.next, v.stop), (None, Some(Stop::Uncertain)));
        assert!(matches!(v.results.get(&0), Some(PartResult::Uncertain { .. })));
        assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
        t.live(100);
        for name in ABC {
            let v = b_view(&b, &mut t, name, &id);
            // the seats named the word that went: a person ends it
            assert_eq!((v.next, v.stop), (None, Some(Stop::Uncertain)), "{name}, same: {same}");
            assert!(matches!(v.results.get(&1), Some(PartResult::Uncertain { .. })), "{name}: the part in doubt is named");
            assert!(t.st(name).bots_waiting_for_seats().is_empty(), "{name}: it waits for a person, not for seats");
        }
        assert_eq!(b.events(t.st("a"), vec![e.clone()]), Ok(vec![E::Stored]));
        assert_eq!(b.contact(t.st("a"), c), Ok(ContactResult::Stored));
        t.live(3);
        assert!(t.life("c", &e.id()).is_some_and(|l| l.aside.is_none()));
        let held = |t: &mut Town| t.st("c").bridge_customers(&b.key, BOT, "").expect("told").remove(0).context;
        assert_eq!(held(&mut t), Some(x("1")));
    }
}

/// Once a later reply has begun an earlier one never does, whatever the clock
/// says.
#[test]
fn a_reply_that_was_overtaken_stays_expired() {
    let (mut t, mut b) = Town::served();
    let first = t.decided(1, "first", &[]);
    t.live(100);
    t.w.now += DAY;
    let second = t.decided(1, "second", &[]);
    t.gate();
    let real = t.w.now;
    t.w.now += 4 * DAY;
    t.w.see();
    t.live(62);
    assert_eq!(view(&b, &mut t, &first).state, DeliveryState::Expired);
    b.mood = Mood::Silent;
    b.deliver(&mut t, "a", &second, 2).expect("at its turn");
    t.live(3);
    // the clocks are set right
    t.w.now = real;
    t.w.see();
    t.live(62);
    for name in ABC {
        let v = b.action(t.st(name), &first).expect("an action");
        assert_eq!((v.stop, v.state), (Some(Stop::Ended), DeliveryState::Expired), "{name}");
        assert_eq!(b.report(t.st(name), &first, begun(1)), Err(No::Stopped { stop: Stop::Ended }), "{name}");
        assert_eq!(t.closed(name, &first), Some(ClosedKind::Sent), "{name}");
    }
    b.mood = Mood::Takes;
    b.deliver(&mut t, "a", &second, 2).expect("goes on");
}

/// A door that missed the beginning takes it by its own time, however late it
/// is told; `until` limits nothing that comes after it.
#[test]
fn a_beginning_told_again_late_counts() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    (t.w.seats[1].up, t.w.seats[2].up) = (false, false);
    let began = t.w.now;
    assert_eq!(b.report(t.st("a"), &id, begun(2)), Ok(ReportResult::Stored));
    t.live(1);
    (t.w.seats[0].up, t.w.seats[1].up, t.w.seats[2].up) = (false, true, true);
    t.w.now += 6 * DAY;
    t.live(190);
    let v = b.action(t.st("b"), &id).expect("an action");
    let until = v.until.expect("decided");
    assert_eq!((v.state, v.stop), (DeliveryState::Expired, Some(Stop::Ended)));
    let ended = Err(No::Stopped { stop: Stop::Ended });
    assert_eq!(b.report_of(t.st("b"), &id, until, begun(2)), ended);
    let far = t.w.now + 700;
    assert_eq!(b.report_of(t.st("b"), &id, far, begun(2)), Err(No::Ahead));
    assert_eq!(b.report_of(t.st("b"), &id, began, begun(2)), Ok(ReportResult::Stored));
    let v = b.action(t.st("b"), &id).expect("an action");
    assert_eq!((v.state, v.next), (DeliveryState::Begun, Some(0)));
    assert_eq!(b.report_of(t.st("b"), &id, began + 1, accepted(0)), Ok(ReportResult::Stored));
    assert_eq!(b.report_of(t.st("b"), &id, until + 5, accepted(1)), Ok(ReportResult::Stored));
    assert_eq!(b.action(t.st("b"), &id).map(|v| v.state), Ok(DeliveryState::Done));
    t.w.seats[0].up = true;
    t.live(190);
    assert_eq!(b.action(t.st("a"), &id).map(|v| v.state), Ok(DeliveryState::Done));
}

/// What the members decided since hinders sending, not what is told of a
/// reply another door knows as begun.
#[test]
fn what_was_begun_counts_whatever_stops_it_now() {
    for case in ["block", "hold", "pause"] {
        let (mut t, b) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        (t.w.seats[1].up, t.w.seats[2].up) = (false, false);
        let began = t.w.now;
        assert_eq!(b.report_told(t.st("a"), &id, began, begun(2)), Ok(ReportTold { result: ReportResult::Stored, stop: ONE }));
        t.live(1);
        (t.w.seats[0].up, t.w.seats[1].up, t.w.seats[2].up) = (false, true, true);
        match case {
            "block" => t.change(1, CustomerState::Blocked),
            "hold" => drop(t.w.st("b").bots_hold(&person(1), Some(1_000)).expect("held")),
            _ => drop(t.w.commit(val(ConsulateOp::BotSet(BotSet { rev: 2, state: BotState::Paused, ..t.bot() })))),
        }
        t.live(3);
        let stop = b.action(t.st("b"), &id).expect("an action").stop;
        let fits = match case {
            "block" => stop == Some(Stop::Ended),
            "hold" => matches!(stop, Some(Stop::Held { .. })),
            _ => stop == Some(Stop::Paused),
        };
        assert!(fits, "{case}: {stop:?}");
        // the block ended what this door knew as not begun
        let stop = if case == "block" { Some(Stop::GenerationOver) } else { stop };
        let stored = |stop| Ok(ReportTold { result: ReportResult::Stored, stop });
        // a stop that never goes away comes before the seats
        let first = if case == "block" { stop } else { ONE };
        assert_eq!(b.report_told(t.st("b"), &id, began, begun(2)), stored(first), "{case}");
        t.live(3);
        assert_eq!(b.report_told(t.st("b"), &id, began, accepted(0)), stored(first), "{case}");
        t.live(3);
        let v = b.action(t.st("b"), &id).expect("an action");
        assert_eq!((v.next, v.stop, v.text), (Some(1), stop, None), "{case}");
        assert_eq!(b.actions(t.st("b"))[0].stop, stop, "{case}");
        assert_eq!(b.report_told(t.st("b"), &id, began, accepted(1)), stored(Some(Stop::Ended)), "{case}");
        assert_eq!(b.action(t.st("b"), &id).map(|v| v.state), Ok(DeliveryState::Done), "{case}");
    }
}

/// A stop that never goes away leaves the bridge a way to end what it began.
#[test]
fn a_begun_reply_is_ended_under_a_lasting_stop() {
    for (blocked, end, is) in [
        (true, Step::Cancelled, DeliveryState::Cancelled),
        (true, Step::CustomerLeft, DeliveryState::CustomerLeft),
        (false, Step::Cancelled, DeliveryState::Cancelled),
        (false, Step::CustomerLeft, DeliveryState::CustomerLeft),
    ] {
        let (mut t, b) = Town::served();
        let without = t.w.st("a").chain.blocks.clone();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        b.report(t.st("a"), &id, begun(2)).expect("begun");
        t.live(3);
        let stop = if blocked { Stop::GenerationOver } else { Stop::Displaced };
        if blocked {
            t.change(1, CustomerState::Blocked);
            t.live(3);
        } else {
            t.displace(&without);
        }
        assert_eq!(b.actions(t.st("a"))[0].stop, Some(stop));
        let now = t.w.now;
        let told = |stop| Ok(ReportTold { result: ReportResult::Stored, stop: Some(stop) });
        assert_eq!(b.report_told(t.st("a"), &id, now, accepted(0)), told(stop));
        assert_eq!(b.report_told(t.st("a"), &id, now, end), told(Stop::Ended));
        assert_eq!(view(&b, &mut t, &id).state, is);
        assert!(b.actions(t.st("a")).is_empty());
    }
}

/// An end of the present machine needs no other seat: also while its beginning
/// still waits for them.
#[test]
fn a_reply_that_waits_for_seats_can_be_ended() {
    for sent in [false, true] {
        let (mut t, b) = Town::served();
        let id = t.decided(1, "hello", &[]);
        t.gate();
        t.up("a");
        let now = t.w.now;
        let told = |stop| Ok(ReportTold { result: ReportResult::Stored, stop });
        assert_eq!(b.report_told(t.st("a"), &id, now, begun(2)), told(ONE));
        if sent {
            assert_eq!(b.report_told(t.st("a"), &id, now, accepted(0)), told(ONE));
        }
        assert_eq!(b.report_told(t.st("a"), &id, now, Step::Cancelled), told(Some(Stop::Ended)));
        assert!(b.actions(t.st("a")).is_empty());
        t.up("abc");
        t.live(200);
        assert_eq!(view(&b, &mut t, &id).state, DeliveryState::Cancelled, "at every seat");
    }
}

/// The messenger links an answer to what it answers.
#[test]
fn a_reply_names_the_messages_it_answers() {
    let (mut t, b) = Town::served();
    let said = [b.event(1, 1, 1, "one"), b.event(1, 1, 2, "two")];
    b.events(t.st("a"), said.to_vec()).expect("told");
    t.live(5);
    let ids: Vec<String> = said.iter().map(|e| e.id()).collect();
    let id = t.decided(1, "hello", &[&ids[0], &ids[1]]);
    let more = t.decided(1, "more", &[]);
    t.gate();
    let names: Vec<String> = said.iter().map(|e| e.provider_event.clone()).collect();
    for name in ABC {
        let rows = b.actions(t.st(name));
        let row = |id: &str| rows.iter().find(|r| r.action == id).map(|r| r.answers.clone());
        assert_eq!((row(&id), row(&more)), (Some(names.clone()), Some(vec![])), "{name}");
        assert_eq!(b.action(t.st(name), &id).map(|v| v.answers), Ok(names.clone()), "{name}");
    }
}

/// One after the other, and a doubt holds the later one.
#[test]
fn a_customers_replies_keep_their_order() {
    let (mut t, mut b) = Town::served();
    let first = t.decided(1, "first", &[]);
    let second = t.decided(1, "second", &[]);
    t.gate();
    assert_eq!(b.actions(t.st("a")).iter().map(|a| a.action.clone()).collect::<Vec<_>>(), [first.clone(), second.clone()]);
    assert_eq!(b.deliver(&mut t, "a", &second, 1), Err(No::Stopped { stop: Stop::Earlier }));
    b.mood = Mood::Silent;
    b.deliver(&mut t, "a", &first, 1).expect("sent");
    b.report(t.st("a"), &first, Step::Uncertain { part: 0, reason: x("") }).expect("told");
    assert_eq!(b.report(t.st("a"), &second, begun(1)), Err(No::Stopped { stop: Stop::Earlier }));
    b.report(t.st("a"), &first, accepted(0)).expect("told");
    b.mood = Mood::Refuses;
    b.deliver(&mut t, "a", &second, 1).expect("refused, and at its end");
    assert_eq!(b.sent, [(first, 0), (second, 0)]);
}

/// A block while a part is under way: what is out is told, nothing more goes.
#[test]
fn a_block_stops_between_two_parts() {
    let (mut t, mut b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    b.mood = Mood::Silent;
    b.deliver(&mut t, "a", &id, 2).expect("the first is on its way");
    t.change(1, CustomerState::Blocked);
    t.live(3);
    assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    b.mood = Mood::Takes;
    assert_eq!(b.deliver(&mut t, "a", &id, 2), Err(No::Stopped { stop: Stop::GenerationOver }));
    assert_eq!(b.report(t.st("a"), &id, Step::Cancelled), Ok(ReportResult::Stored));
    assert_eq!(b.sent.len(), 1);
    t.live(5);
    assert_eq!(t.closed("c", &id), Some(ClosedKind::Sent));
}

#[test]
fn a_hold_stops_a_reply_and_lets_it_go() {
    let (mut t, mut b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.w.st("b").bots_hold(&person(1), Some(1_000)).expect("held");
    t.live(5);
    assert!(matches!(b.deliver(&mut t, "a", &id, 1), Err(No::Stopped { stop: Stop::Held { .. } })));
    t.skip(1_000);
    t.live(200);
    b.deliver(&mut t, "a", &id, 1).expect("over");
}

/// The machine changed between `begun` and `accepted`: the old one tells what
/// it did, begins nothing, and the new one goes on.
#[test]
fn a_new_machine_goes_on_where_the_old_one_stopped() {
    [true, false].into_iter().for_each(taken_over);
}

fn taken_over(by_the_operator: bool) {
    let (mut t, mut old) = Town::served();
    let (id, next) = (t.decided(1, "hello", &[]), t.decided(1, "more", &[]));
    t.gate();
    old.mood = Mood::Silent;
    old.deliver(&mut t, "a", &id, 2).expect("one part out");
    let machine = derive_identity_key(&[2; 32], "machine");
    let bot = t.bot();
    let run = Machine { key: t.another_key(), pk: machine.1.clone() };
    t.w.commit(val(ConsulateOp::BotSet(BotSet { rev: 2, past: bot.past_with(Some(&run)), machine: Some(run), ..bot })));
    t.live(3);
    let mut new = Bridge { machine, ..Bridge::of(&t) };
    new.mood = Mood::Takes;
    let v = view(&new, &mut t, &id);
    assert_eq!((v.stop, v.next, v.text, v.state), (Some(Stop::Uncertain), None, None, DeliveryState::Uncertain), "it may be out");
    assert!(matches!(v.results.get(&0), Some(PartResult::Uncertain { .. })));
    assert_eq!(new.deliver(&mut t, "a", &id, 2), Err(No::Stopped { stop: Stop::Uncertain }));
    assert!(new.sent.is_empty());
    if !by_the_operator {
        assert_eq!(old.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
        t.live(3);
        // no seat names what it tells now, so it got no leave for the next part
        assert_eq!(t.vouches("b", "b", &id).len(), 1);
        let v = view(&new, &mut t, &id);
        assert_eq!((v.stop, v.next), (Some(Stop::Uncertain), None));
        assert!(matches!(v.results.get(&0), Some(PartResult::Uncertain { .. })));
    }
    assert_eq!(new.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
    assert_eq!(old.report(t.st("a"), &next, begun(1)), Err(No::NotYourBot));
    assert_eq!(old.events(t.st("a"), vec![old.event(1, 1, 1, "x")]), Err(No::NoBridge));
    new.deliver(&mut t, "a", &id, 2).expect("the rest");
    new.deliver(&mut t, "a", &next, 1).expect("the next");
    assert_eq!(new.sent, [(id.clone(), 1), (next, 0)]);
    // a late word of the old one is still heard
    let late = if by_the_operator { ReportResult::Stored } else { ReportResult::Duplicate };
    assert_eq!(old.report(t.st("a"), &id, accepted(0)), Ok(late));
}

/// The time to begin it passed: every seat closes it, the bridge or not.
#[test]
fn a_reply_expires_without_the_bridge() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    t.skip(5 * DAY);
    t.live(62);
    for name in ABC {
        assert_eq!(t.closed(name, &id), Some(ClosedKind::Sent), "{name}");
        assert_eq!(b.report(t.st(name), &id, begun(1)), Err(No::Stopped { stop: Stop::Ended }), "{name}");
    }
}

#[test]
fn a_customer_who_left_ends_a_reply() {
    let (mut t, b) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    assert_eq!(b.report(t.st("a"), &id, Step::CustomerLeft), Ok(ReportResult::Stored));
    assert_eq!(view(&b, &mut t, &id).state, DeliveryState::CustomerLeft);
    assert!(b.actions(t.st("a")).is_empty());
}

/// Displaced before it began the reply is gone and its event open; after, it
/// goes no further, and the next answer names it by itself.
#[test]
fn a_displaced_reply_goes_no_further() {
    for begins in [false, true] {
        let (mut t, mut b) = Town::served();
        let e = b.event(1, 1, 1, "hello?");
        b.events(t.st("a"), vec![e.clone()]).expect("told");
        t.live(5);
        let without = t.w.st("a").chain.blocks.clone();
        let id = t.decided(1, "first", &[&e.id()]);
        t.gate();
        if begins {
            b.mood = Mood::Silent;
            b.deliver(&mut t, "a", &id, 2).expect("one part out");
            t.live(5);
        }
        t.displace(&without);
        let (events, until) = ([(e.id(), None)], t.w.now + DAY);
        if !begins {
            assert_eq!(b.action(t.st("a"), &id), Err(No::NotFound));
            // whatever the time it names
            for at in [t.w.now - 60, t.w.now] {
                assert_eq!(b.report_of(t.st("a"), &id, at, begun(2)), Err(No::NotFound));
            }
            assert_eq!(t.closed("a", &e.id()), None);
            continue;
        }
        let v = view(&b, &mut t, &id);
        assert_eq!((v.stop, v.until), (Some(Stop::Displaced), None));
        assert_eq!(b.report(t.st("a"), &id, accepted(0)), Ok(ReportResult::Stored));
        assert_eq!(b.report(t.st("a"), &id, Step::Cancelled), Ok(ReportResult::Stored));
        t.live(5);
        let Ok(Told::Proposed { id: card, .. }) = t.w.st("b").bots_answer(&person(1), &events, (Some("second".into()), vec![]), until) else { panic!("put up") };
        t.live(5);
        let payload = t.w.st("b").proposals[&card.0].payload.clone();
        assert_eq!(payload["after"], json!([id]));
        assert_eq!(t.blocker(payload), None);
    }
}

// --- cards and members ------------------------------------------------------------

/// A card follows what it is about: closed with its event, open again when
/// that end went.
#[test]
fn a_card_follows_its_event() {
    let (mut t, b) = Town::served();
    let e = b.event(1, 1, 1, "hello?");
    b.events(t.st("a"), vec![e.clone()]).expect("told");
    let card = t.propose(1, "hello", &[&e.id()]);
    let without = t.w.st("a").chain.blocks.clone();
    t.w.commit(discard(&t.w, &e.id()));
    t.live(2);
    let state = |t: &mut Town| {
        let p = &t.w.st("c").proposals[&card];
        (p.state, p.superseded_kind)
    };
    assert_eq!(state(&mut t), (ProposalState::Rejected, Some(SupersededKind::Conflict)));
    t.displace(&without);
    assert_eq!(state(&mut t).0, ProposalState::Proposed);
}

#[test]
fn a_reply_has_its_time() {
    let (mut t, _) = Town::served();
    let d = t.draft("b", 1, "hello");
    t.put("a", vec![BotRecord::Reply(d.clone())]).expect("kept");
    let vote = |t: &Town, until| val(ConsulateOp::Reply(t.reply(&d, &[], until)));
    assert_eq!(t.blocker(vote(&t, t.w.now)), Some(Why::TooLate));
    assert_eq!(t.blocker(vote(&t, t.w.now + 1)), None);
    assert!(matches!(t.blocker(vote(&t, t.w.now + 31 * DAY)), Some(Why::Malformed(_))));
}

/// A key a client works with cannot run a bot.
#[test]
fn a_key_in_use_runs_no_bot() {
    let mut t = Town::new();
    let key = t.w.key.id().to_string();
    let bot = BotSet { bot: "00000000000000b2".into(), account: "1002".into(), machine: Some(Machine { key, pk: "0c".repeat(32) }), ..t.bot() };
    let vote = val(ConsulateOp::BotSet(bot));
    assert_eq!(t.blocker(vote.clone()), None);
    t.w.submit("a", "one", "text");
    assert_eq!(t.blocker(vote), Some(Why::KeyInUse));
}

pub(super) fn export(n: u64, long: usize) -> Export {
    let one = |i: u64| Exported {
        context: x(&(1_000 + i).to_string()),
        state: if i % 5 == 0 { ImportState::Blocked } else { ImportState::Active },
        reachable: true,
        name: x(&"n".repeat(long)),
        username: None,
    };
    let mut list = Export {
        format: FORMAT.into(),
        salt: "0a".repeat(32),
        provider: "telegram".into(),
        account: "1001".into(),
        made_at: T0,
        customers: (0..n).map(one).collect(),
        digest: String::new(),
    };
    list.digest = list.computed_digest();
    list
}

/// A seat signs a part only if it is that part of the list everybody holds.
#[test]
fn an_import_is_held_against_the_list() {
    let (mut t, _) = Town::served();
    let list = export(100, 900);
    let set = ImportSet { import: "00000000000000e1".into(), bot: BOT.into(), digest: list.digest.clone(), count: 100 };
    assert_eq!(t.blocker(val(ConsulateOp::ImportSet(set.clone()))), Some(Why::ContentAwaited));
    let file = serde_json::to_vec(&list).expect("json");
    assert!(file.len() > LIST_PART_BYTES, "more than one record");
    assert_eq!(t.w.st("b").bots_put_list(BOT, &file).expect("kept"), list.digest);
    t.live(10);
    let fewer = ImportSet { count: 99, ..set.clone() };
    assert_eq!(t.blocker(val(ConsulateOp::ImportSet(fewer))), Some(Why::NotTheList));
    assert_eq!(t.blocker(val(ConsulateOp::ImportSet(set.clone()))), None);
    t.w.commit(val(ConsulateOp::ImportSet(set.clone())));
    let all: Vec<Imported> = list
        .customers
        .iter()
        .map(|c| Imported { customer: person(c.context.0.parse().expect("a number")), state: c.state })
        .collect();
    let part = |part: u32, customers: &[Imported]| {
        val(ConsulateOp::ImportAdmit(ImportAdmit { import: set.import.clone(), bot: BOT.into(), part, customers: customers.to_vec() }))
    };
    assert_eq!(t.blocker(part(0, &all[..64])), None);
    assert_eq!(t.blocker(part(1, &all[64..])), None);
    assert_eq!(t.blocker(part(0, &all[36..])), Some(Why::NotTheList));
    let mut wrong = all[..64].to_vec();
    wrong[3].state = ImportState::Blocked;
    assert_eq!(t.blocker(part(0, &wrong)), Some(Why::NotTheList));
    // an open import keeps its list, nothing else does
    let root = molt_core::ext_store::bots::list_root(BOT, &list.digest);
    t.skip(2 * DAY);
    t.run(62);
    assert!(t.life("a", &root).is_some());
    t.w.commit(part(0, &all[..64]));
    t.w.commit(part(1, &all[64..]));
    t.run(62);
    assert!(t.life("a", &root).is_some(), "a displaced block may need it again");
    t.skip(DAY + 100);
    t.run(62);
    assert_eq!(t.tomb("a", &root), Some(End::List));
}

// --- the wake ---------------------------------------------------------------------

#[test]
fn a_message_wakes_who_asked_for_it() {
    let (mut t, b) = Town::served();
    t.w.arm("b", &["external"]);
    assert!(t.w.wakes("b").is_empty());
    let e = b.event(1, 1, 1, "hello?");
    let customer = e.customer.clone();
    b.events(t.st("a"), vec![e]).expect("told");
    t.live(5);
    assert_eq!(t.w.wakes("b"), ["external"]);
    let named = |a: &WakeAction| matches!(a, WakeAction::Request { customer: Some(c), .. } if *c == customer);
    assert!(t.w.st("b").external_requests().iter().any(named), "the list says whose message it is");
    // with the check on nothing passed it
    t.w.arm("c", &["external"]);
    t.w.st("c").session.settings.consulate_check = true;
    b.events(t.st("a"), vec![b.event(1, 1, 2, "more")]).expect("told");
    t.live(5);
    assert!(t.w.wakes("c").is_empty());
}

/// A card that came before its text is listed, and wakes, once the text is
/// here; until then no vote is signed.
#[test]
fn a_card_waits_for_its_text() {
    let (mut t, _) = Town::served();
    t.live(5);
    t.w.arm("c", &["external"]);
    assert!(t.w.wakes("c").is_empty());
    let until = t.w.now + 5 * DAY;
    let put = t.w.st("b").bots_answer(&person(1), &[], (Some("hello".into()), vec![]), until).expect("put up");
    let Told::Proposed { id, .. } = put else { panic!("a card") };
    t.talk();
    let listed = |t: &mut Town| {
        let all = t.w.st("c").read_actions();
        all.iter().any(|a| matches!(a, molt_core::wake::WakeAction::Vote { proposal, .. } if *proposal == id.0))
    };
    assert_eq!(t.w.st("c").sign_blocker(id.0).as_deref(), Some("consulate: content still on its way"));
    assert!(!listed(&mut t) && t.w.wakes("c").is_empty());
    t.live(5);
    assert_eq!(t.w.st("c").sign_blocker(id.0), None);
    assert!(listed(&mut t));
    assert_eq!(t.w.wakes("c"), ["external"]);
}

/// Each customer's messages in the messenger's order, the customers by turns.
#[test]
fn no_customer_fills_the_list() {
    let (mut t, b) = Town::served();
    t.admit(2);
    t.w.finalize();
    t.w.arm("a", &["external"]);
    let c = t.set(1);
    let limits = CustomerLimits { open: Some(100), per_min: Some(1_000), per_hour: Some(1_000), ..c.limits };
    t.w.commit(val(ConsulateOp::CustomerSet(CustomerSet { rev: c.rev + 1, limits, ..c })));
    for from in [31, 1] {
        let some = (from..from + 30).map(|m| b.event(1, 1, m, "x")).collect();
        assert_eq!(b.events(t.st("a"), some), Ok(vec![E::Stored; 30]));
    }
    assert_eq!(b.events(t.st("a"), vec![b.event(2, 1, 99, "x")]), Ok(vec![E::Stored]));
    let listed: Vec<String> = t.w.st("a").external_requests().into_iter().filter_map(|a| if let WakeAction::Request { request, .. } = a { Some(request) } else { None }).collect();
    assert_eq!(listed.len(), 50);
    let other = b.event(2, 1, 99, "x").id();
    assert!(listed[..2].contains(&other), "the other customer has their turn");
    let first: Vec<String> = listed.into_iter().filter(|id| *id != other).collect();
    let order: Vec<String> = (1..50).map(|m| b.event(1, 1, m, "x").id()).collect();
    assert_eq!(first, order);
}

/// The door refuses what it cannot answer for.
#[test]
fn a_door_that_is_alone_is_silent() {
    let (mut t, b) = Town::served();
    t.skip(1_000);
    let st = t.w.st("a");
    st.chain.peer_on_branch.clear();
    assert_eq!(b.events(st, vec![b.event(1, 1, 1, "x")]), Err(No::NotSynced));
    let err = st.bots_answer("00000000000000ff", &[], (Some("x".into()), vec![]), T0 + DAY);
    assert!(matches!(err, Err(MoltError::Consulate(_))));
}

/// The machine changes between two parts: every seat names the present one,
/// to whoever asks.
#[test]
fn an_action_names_the_machine_of_now() {
    let (mut t, one) = Town::served();
    let id = t.decided(1, "hello", &[]);
    t.gate();
    let named = |b: &Bridge, t: &mut Town, name: &str| {
        let row = b.actions(t.st(name)).into_iter().find(|r| r.action == id).expect("listed").machine;
        assert_eq!(b_view(b, t, name, &id).machine, row);
        row
    };
    one.report(t.st("a"), &id, begun(2)).expect("begun");
    t.live(3);
    one.report(t.st("a"), &id, accepted(0)).expect("the first part");
    t.live(3);
    for name in ABC {
        assert_eq!(named(&one, &mut t, name), Some(one.machine.1.clone()), "{name}");
        assert_eq!(b_view(&one, &mut t, name, &id).next, Some(1));
    }
    let two = t.takes_over();
    for name in ABC {
        assert_eq!(named(&two, &mut t, name), Some(two.machine.1.clone()), "{name}");
    }
}
