//! The members' commands on bots and customers, as the window and a seat's
//! key give them.

use molt_core::consulate::bots::{invite_fate, InviteFate};
use molt_core::check::CheckResult;
use molt_core::consulate::desk::{Answers, BotsView, CustomerView, CustomersView};
use molt_core::consulate::door::{AdmissionState as A, EventResult as E};
use molt_core::consulate::VoidReason;
use molt_core::ext_store::bots::DeliveryState;
use molt_core::{Command, MoltError, Reply as Told};

use super::*;
use crate::check::Caller;

type Got = Result<Told, MoltError>;

impl Town {
    pub(super) fn ask(&mut self, name: &str, by: Caller, cmd: Command) -> Got {
        self.meet();
        self.w.st(name).ask(by, cmd)
    }

    /// Puts it up at a and lets c sign.
    pub(super) fn voted(&mut self, cmd: Command) {
        let Ok(Told::Proposed { id, .. }) = self.ask("a", Caller::Seat, cmd) else { panic!("a card") };
        self.live(2);
        self.ask("c", Caller::Seat, Command::Approve { proposal: id, note: None }).expect("signs");
        self.live(2);
        self.w.finalize();
        self.run(2);
    }

    fn bots(&mut self, name: &str) -> BotsView {
        let Ok(Told::ConsulateBots(v)) = self.ask(name, Caller::Seat, Command::ConsulateBots) else { panic!("the bots") };
        *v
    }

    pub(super) fn customer(&mut self, by: Caller, n: u64) -> CustomerView {
        let ask = Command::ConsulateCustomer { customer: person(n) };
        let Ok(Told::ConsulateCustomer(v)) = self.ask("a", by, ask) else { panic!("a customer") };
        *v
    }

    fn machine_of(&self) -> Machine {
        Machine { key: self.w.key.id().to_string(), pk: self.machine.1.clone() }
    }
}

pub(super) fn no(got: &Got) -> Why {
    match got {
        Err(MoltError::Consulate(why)) => why.clone(),
        other => panic!("not refused: {other:?}"),
    }
}

fn edit(bot: &str) -> (String, Option<String>, Option<BotState>, Option<Machine>) {
    (bot.to_string(), None, None, None)
}

fn change((bot, name, state, machine): (String, Option<String>, Option<BotState>, Option<Machine>)) -> Command {
    Command::ConsulateBotEdit { bot, name, state, machine }
}

/// A bot voted in works at once: every seat holds its secret, and its bridge
/// is told of it. It is paused, renamed, given to another bridge and ended by
/// votes.
#[test]
fn a_bot_is_set_up_by_one_vote() {
    let (mut t, _) = Town::served();
    let machine = Some(t.machine_of());
    let made = Command::ConsulateBotCreate { provider: "telegram".into(), account: "2002".into(), name: " Two ".into(), machine };
    t.voted(made.clone());
    for name in ABC {
        let v = t.bots(name);
        let two = v.bots.iter().find(|b| b.account == "2002").expect("applied");
        assert_eq!((two.name.as_str(), two.state, two.has_secret, two.rests), ("Two", BotState::On, true, false), "{name}");
    }
    let bot = t.bots("a").bots.into_iter().find(|b| b.account == "2002").expect("it").bot;
    let key = t.w.key.id().to_string();
    let told = t.st("b").bridge_bots(&key).expect("told").bots;
    assert!(told.iter().find(|b| b.bot == bot).expect("both").secret.is_some());
    assert_eq!(no(&t.ask("a", Caller::Seat, made)), Why::Void(VoidReason::AccountTaken));

    assert_eq!(no(&t.ask("a", Caller::Seat, change(edit(&bot)))), Why::NoChange);
    t.voted(change((bot.clone(), Some("Three".into()), Some(BotState::Paused), None)));
    let other = Machine { key: t.machine_of().key, pk: derive_identity_key(&[2; 32], "machine").1 };
    let same_key = change((bot.clone(), None, Some(BotState::On), Some(other.clone())));
    assert_eq!(no(&t.ask("a", Caller::Seat, same_key)), Why::Void(VoidReason::MachineKeyUsed));
    let other = Machine { key: t.another_key(), ..other };
    t.voted(change((bot.clone(), None, Some(BotState::On), Some(other.clone()))));
    let now = t.bots("c").bots.into_iter().find(|b| b.bot == bot).expect("it");
    assert_eq!((now.name.as_str(), now.state, now.machine), ("Three", BotState::On, Some(other)));
    t.voted(change((bot.clone(), None, Some(BotState::Ended), None)));
    assert_eq!(no(&t.ask("a", Caller::Seat, change(edit(&bot)))), Why::Void(VoidReason::BotEnded));
}

/// The door a bridge calls knows when it called, the other seats when it last
/// brought something; a new bridge starts without a contact.
#[test]
fn a_bot_says_when_its_bridge_was_last_heard_of() {
    use molt_core::consulate::desk::LastContact;
    let (mut t, b) = Town::served();
    let last = |t: &mut Town, name: &str| t.bots(name).bots.into_iter().find(|b| b.bot == BOT).expect("it").last_contact;
    assert_eq!((last(&mut t, "a"), last(&mut t, "b")), (None, None));
    b.events(t.st("a"), vec![b.event(1, 1, 1, "hello?")]).expect("told");
    let brought = t.w.now;
    t.live(100);
    b.actions(t.st("a"));
    let called = t.w.now;
    t.live(5);
    assert_eq!(last(&mut t, "a"), Some(LastContact { at: called, here: true }));
    assert_eq!(last(&mut t, "b"), Some(LastContact { at: brought, here: false }), "a mere question reaches one door");
    // nothing of it is on the disk
    t.w.st("a").bots_door = Default::default();
    assert_eq!(last(&mut t, "a"), Some(LastContact { at: brought, here: false }));
    // a bridge's clock ahead of ours tells no time to come
    let at_ms = (t.w.now + 300) * 1_000;
    let c = Contact { bot: BOT.into(), customer: person(1), context: x("1"), at_ms, reachable: true, name: x(""), username: None, home: None };
    b.contact(t.st("c"), c).expect("told");
    let now = t.w.now;
    assert_eq!(last(&mut t, "c"), Some(LastContact { at: now, here: true }));
    t.live(5);
    let now = t.w.now;
    assert_eq!(last(&mut t, "b"), Some(LastContact { at: now, here: false }));

    let other = Machine { key: t.another_key(), pk: derive_identity_key(&[2; 32], "machine").1 };
    t.voted(change((BOT.into(), None, None, Some(other))));
    assert_eq!((last(&mut t, "a"), last(&mut t, "b")), (None, None));
}

/// The code of an invitation is shown once, at the seat that proposed it,
/// after the vote; it lets its customer in. One voted down is erased.
#[test]
fn an_invitation_shows_its_code_once() {
    let (mut t, b) = Town::served();
    let ask = || Command::ConsulateInviteCreate { bot: BOT.into(), valid_secs: None, second_vote: false, limits: CustomerLimits::default() };
    let Ok(Told::Proposed { id, .. }) = t.ask("a", Caller::Seat, ask()) else { panic!("a card") };
    let p = t.w.st("a").proposals[&id.0].payload.clone();
    let invite = p["invite"].as_str().expect("its id").to_string();
    let reveal = Command::ConsulateInviteReveal { invite: invite.clone() };
    assert_eq!(no(&t.ask("a", Caller::Seat, reveal.clone())), Why::VoteOpen);
    t.live(2);
    t.ask("c", Caller::Seat, Command::Approve { proposal: id, note: None }).expect("signs");
    t.live(2);
    t.w.finalize();
    t.run(2);
    assert_eq!(no(&t.ask("b", Caller::Seat, reveal.clone())), Why::NoCode, "another seat has none");
    assert!(t.bots("a").invites.iter().any(|i| i.invite == invite && i.to_reveal));
    let Ok(Told::ConsulateInvite { bot, secret }) = t.ask("a", Caller::Seat, reveal.clone()) else { panic!("the code") };
    assert_eq!((bot.as_str(), secret.0.len()), (BOT, 64));
    assert_eq!(no(&t.ask("a", Caller::Seat, reveal)), Why::NoCode);
    assert!(t.bots("a").invites.iter().any(|i| i.invite == invite && !i.to_reveal));

    let r = Redemption { bot: BOT.into(), op: "0a".repeat(32), invite: invite.clone(), code: secret, context: x("7"), gen: 1 };
    assert_eq!(b.redeem(t.st("b"), r.clone()), Ok(A::Pending));
    t.live(5);
    t.w.finalize();
    t.run(2);
    assert_eq!(b.redeem(t.st("b"), r), Ok(A::Admitted { generation: 1 }));

    let Ok(Told::Proposed { id, .. }) = t.ask("a", Caller::Seat, ask()) else { panic!("a card") };
    let invite = t.w.st("a").proposals[&id.0].payload["invite"].as_str().expect("its id").to_string();
    t.ask("a", Caller::Seat, Command::Withdraw { proposal: id, note: None }).expect("taken back");
    assert_eq!(no(&t.ask("a", Caller::Seat, Command::ConsulateInviteReveal { invite })), Why::NoCode);
    t.invite_by(9, t.w.now + 1_000, false);
    t.voted(Command::ConsulateInviteEnd { invite: invite_of(9) });
    let group = &t.w.st("c").chain.consulate.group;
    assert_eq!(invite_fate(group, &invite_of(9)), InviteFate::Ended);
}

/// Block, return and end are votes, a hold is one member's at once.
#[test]
fn a_customer_is_held_blocked_and_ended() {
    let (mut t, _) = Town::served();
    let set = |state| Command::ConsulateCustomerSet { customer: person(1), state: Some(state), limits: None };
    let hold = |secs| Command::ConsulateHold { customer: person(1), secs };
    t.ask("a", Caller::Seat, hold(600)).expect("held");
    let until = t.customer(Caller::Seat, 1).row.held_until;
    assert_eq!(until, Some(t.w.now + 600));
    t.ask("a", Caller::Seat, hold(0)).expect("ended");
    assert_eq!(t.customer(Caller::Seat, 1).row.held_until, None);

    assert_eq!(no(&t.ask("a", Caller::Seat, set(CustomerState::Active))), Why::NoChange);
    t.voted(set(CustomerState::Blocked));
    assert_eq!((t.set(1).state, t.set(1).gen), (CustomerState::Blocked, 1));
    t.voted(set(CustomerState::Active));
    assert_eq!((t.set(1).state, t.set(1).gen), (CustomerState::Active, 2));
    let limits = CustomerLimits { open: Some(9), ..CustomerLimits::default() };
    t.voted(Command::ConsulateCustomerSet { customer: person(1), state: None, limits: Some(limits) });
    assert_eq!(t.set(1).limits, limits);
    t.voted(set(CustomerState::Ended));
    assert_eq!(no(&t.ask("a", Caller::Seat, set(CustomerState::Active))), Why::Void(VoidReason::CustomerEnded));
}

/// A customer's message is read, answered by a vote and followed to its end;
/// another is discarded. The chat itself is named to no member.
#[test]
fn a_customer_is_answered() {
    let (mut t, mut b) = Town::served();
    let at_ms = t.w.now * 1_000;
    let c = Contact {
        bot: BOT.into(),
        customer: person(1),
        context: x("1"),
        at_ms,
        reachable: true,
        name: x("Ann Example"),
        username: Some(x("ann_example")),
        home: Some(x("firm-7")),
    };
    b.contact(t.st("a"), c).expect("kept");
    let (one, two) = (b.event(1, 1, 1, "a question"), b.event(1, 1, 2, "never mind"));
    assert_eq!(b.events(t.st("a"), vec![one.clone(), two.clone()]), Ok(vec![E::Stored, E::Stored]));
    t.live(3);
    t.w.st("a").session.settings.consulate_check = false;
    let v = t.customer(Caller::Seat, 1);
    let names = v.row.external.as_ref().expect("read");
    assert_eq!((names.name.as_deref(), names.username.as_deref(), names.untrusted), (Some("Ann Example"), Some("ann_example"), true));
    assert_eq!(names.home.as_deref(), Some("firm-7"));
    let found = |t: &mut Town, what: &str| {
        let ask = Command::ConsulateCustomers { bot: None, after: None, search: what.into() };
        matches!(t.ask("a", Caller::Seat, ask), Ok(Told::ConsulateCustomers(v)) if v.rows.len() == 1)
    };
    assert!(found(&mut t, "FIRM-7") && !found(&mut t, "firm-8"));
    assert_eq!((v.row.open, v.row.reachable, v.row.checked.withheld), (2, Some(true), false));
    let texts: Vec<_> = v.events.iter().map(|e| e.contents[0].external.as_ref().and_then(|x| x.text.clone())).collect();
    assert_eq!(texts, [Some("a question".to_string()), Some("never mind".to_string())]);
    let json = serde_json::to_string(&v).expect("json");
    assert!(!json.contains(&chat(1)) && !json.contains("\"context\""), "{json}");
    assert!(!format!("{v:?}").contains("Ann"), "a log line names nobody");

    let closes = vec![Answers { event: one.id(), digest: None }];
    t.voted(Command::ConsulateReply { customer: person(1), closes, text: Some("an answer".into()), files: vec![], valid_secs: None });
    t.voted(Command::ConsulateDiscard { request: two.id() });
    let v = t.customer(Caller::Seat, 1);
    assert_eq!((v.row.open, v.events.iter().any(|e| e.open)), (0, false));
    let r = &v.replies[0];
    assert_eq!((r.text.as_deref(), r.decided, r.state, r.stop), (Some("an answer"), true, DeliveryState::Waiting, None));
    let id = r.reply.clone();
    b.deliver(&mut t, "a", &id, 1).expect("sent");
    assert_eq!(t.customer(Caller::Seat, 1).replies[0].state, DeliveryState::Done);
}

/// The list says how many messages wait at all, whatever page or search was
/// asked for, and a customer is found by one of their messages.
#[test]
fn a_message_leads_to_its_customer() {
    let (mut t, b) = Town::served();
    t.admit(2);
    t.live(2);
    let (one, two) = (b.event(1, 1, 1, "a question"), b.event(1, 1, 2, "another"));
    assert_eq!(b.events(t.st("a"), vec![one.clone(), two]), Ok(vec![E::Stored, E::Stored]));
    t.live(3);
    for (search, rows) in [("", 2), (&person(2), 1)] {
        let ask = Command::ConsulateCustomers { bot: None, after: None, search: search.into() };
        let Ok(Told::ConsulateCustomers(v)) = t.ask("a", Caller::Seat, ask) else { panic!("rows") };
        assert_eq!((v.rows.len(), v.open), (rows, 2));
    }
    let ask = Command::ConsulateCustomer { customer: one.id() };
    assert!(matches!(t.ask("a", Caller::Seat, ask), Ok(Told::ConsulateCustomer(v)) if v.row.customer == person(1)));
    for no_such in ["0".repeat(64), one.id()[..63].to_string()] {
        let why = no(&t.ask("a", Caller::Seat, Command::ConsulateCustomer { customer: no_such }));
        assert!(matches!(why, Why::Void(_)), "{why:?}");
    }
}

/// How long a reply may wait is asked before anything is written.
#[test]
fn a_reply_waits_no_longer_than_seats_sign() {
    let (mut t, _) = Town::served();
    let ask = |secs| Command::ConsulateReply { customer: person(1), closes: vec![], text: Some("x".into()), files: vec![], valid_secs: Some(secs) };
    let most = u32::try_from(molt_core::consulate::door::REPLY_WAIT_MAX).expect("fits");
    let before = t.open("a").shelf.roots().count();
    for secs in [0, most + 1, u32::MAX] {
        let why = no(&t.ask("a", Caller::Seat, ask(secs)));
        assert!(matches!(&why, Why::Malformed(m) if m.starts_with("valid_secs")), "{why:?}");
    }
    assert_eq!(t.open("a").shelf.roots().count(), before);
    t.voted(ask(most));
}

/// While the check is on, no key reads what a customer wrote, calls themselves
/// or was answered; the window does.
#[test]
fn a_seats_key_reads_no_unchecked_text() {
    let (mut t, b) = Town::served();
    let c = Contact {
        bot: BOT.into(),
        customer: person(1),
        context: x("1"),
        at_ms: t.w.now * 1_000,
        reachable: true,
        name: x("SENTINEL"),
        username: None,
        home: Some(x("SENTINEL")),
    };
    b.contact(t.st("a"), c).expect("kept");
    let one = b.event(1, 1, 1, "SENTINEL");
    b.events(t.st("a"), vec![one.clone()]).expect("taken");
    t.live(2);
    let closes = vec![Answers { event: one.id(), digest: None }];
    for (closes, text) in [(closes, "on SENTINEL"), (vec![], "of SENTINEL")] {
        t.voted(Command::ConsulateReply { customer: person(1), closes, text: Some(text.into()), files: vec![], valid_secs: None });
    }
    t.w.st("a").session.settings.consulate_check = true;
    for by in [Caller::Seat, Caller::Internal] {
        let v = t.customer(by, 1);
        assert!(v.row.checked.withheld && v.events[0].contents[0].checked.withheld && v.replies.iter().all(|r| r.withheld));
        let Ok(Told::ConsulateCustomers(rows)) = t.ask("a", by, Command::ConsulateCustomers { bot: None, after: None, search: String::new() }) else { panic!("rows") };
        let rows: CustomersView = *rows;
        let json = format!("{}{}", serde_json::to_string(&v).expect("json"), serde_json::to_string(&rows).expect("json"));
        assert!(!json.contains("SENTINEL"), "{json}");
    }
    let json = serde_json::to_string(&t.customer(Caller::Window, 1)).expect("json");
    assert_eq!(json.matches("SENTINEL").count(), 5, "{json}");
}

/// Nothing checks what the messenger says to a part: the window alone reads it.
#[test]
fn a_messengers_reason_is_for_the_window() {
    let (mut t, b) = Town::served();
    t.w.st("a").session.settings.consulate_check = true;
    let id = t.decided(1, "hello", &[]);
    t.gate();
    b.report(t.st("a"), &id, begun(1)).expect("begun");
    b.report(t.st("a"), &id, Step::Refused { part: 0, reason: x("SENTINEL") }).expect("told");
    for (by, said) in [(Caller::Seat, ""), (Caller::Window, "SENTINEL")] {
        let r = t.customer(by, 1).replies.remove(0);
        assert_eq!(r.results.get(&0), Some(&molt_core::ext_store::bots::PartResult::Refused { reason: x(said) }), "{by:?}");
    }
}

/// The messenger's ids are its words as well: nothing checks them. The machine
/// is told them back.
#[test]
fn a_messengers_ids_are_for_the_window() {
    let (mut t, b) = Town::served();
    t.w.st("a").session.settings.consulate_check = true;
    let one = b.event(1, 1, 1, "hello");
    let two = Event { provider_event: "e:1:100:2".into(), edits: Some(one.id()), ..b.event(1, 1, 2, "again") };
    b.events(t.st("a"), vec![one.clone(), two.clone()]).expect("taken");
    let id = t.decided(1, "hello", &[]);
    t.gate();
    b.report(t.st("a"), &id, begun(1)).expect("begun");
    b.report(t.st("a"), &id, accepted(0)).expect("told");
    for (by, shown) in [(Caller::Seat, false), (Caller::Internal, false), (Caller::Window, true)] {
        let mut v = t.customer(by, 1);
        let or = |s: &str| if shown { s.to_string() } else { String::new() };
        let ids: Vec<_> = v.events.iter().map(|e| (e.provider_event.clone(), e.edits.clone())).collect();
        assert_eq!(ids, [(or(&one.provider_event), None), (or(&two.provider_event), Some(one.id()))], "{by:?}");
        let r = v.replies.remove(0);
        assert_eq!(r.results.get(&0), Some(&molt_core::ext_store::bots::PartResult::Accepted { reference: or("40") }), "{by:?}");
    }
    let told = b.action(t.st("a"), &id).expect("an action");
    assert_eq!(told.results.get(&0), Some(&molt_core::ext_store::bots::PartResult::Accepted { reference: "40".into() }));
}

/// A reply may quote anything of its customer: it is read, like the talk on
/// its card, once all of theirs passed.
#[test]
fn a_reply_is_read_once_all_its_customer_wrote_passed() {
    let (mut t, b) = Town::checked();
    let first = t.wrote(&b, 1, "one");
    assert_eq!(t.judge(CheckResult::Ok).len(), 1);
    t.voted(Command::ConsulateReply { customer: person(1), closes: vec![Answers { event: first, digest: None }], text: Some("to one".into()), files: vec![], valid_secs: None });
    let shown = |t: &mut Town| t.customer(Caller::Seat, 1).replies[0].text.clone();
    assert_eq!(shown(&mut t).as_deref(), Some("to one"));
    t.wrote(&b, 2, "two");
    assert_eq!(shown(&mut t), None);
    assert_eq!(t.customer(Caller::Window, 1).replies[0].text.as_deref(), Some("to one"));
    t.judge(CheckResult::Ok);
    assert_eq!(shown(&mut t).as_deref(), Some("to one"));
}

/// One note per member, for all of them; the newest counts, an empty one is
/// gone, and a clock set back changes nothing.
#[test]
fn a_member_notes_what_they_know_of_a_customer() {
    let (mut t, _) = Town::served();
    t.w.st("a").session.settings.consulate_check = false;
    let note = |t: &mut Town, by: &str, text: &str| t.ask(by, Caller::Seat, Command::ConsulateNote { customer: person(1), text: text.into() });
    let long = format!("the baker {}", "y".repeat(3_000));
    note(&mut t, "a", "first").expect("kept");
    assert_eq!(no(&note(&mut t, "a", " first ")), Why::NoChange);
    t.w.now -= 60;
    note(&mut t, "a", &long).expect("kept");
    note(&mut t, "b", "pays late").expect("kept");
    t.live(3);
    let read = |t: &mut Town| t.customer(Caller::Seat, 1).notes.into_iter().map(|n| (n.by, n.text.expect("read"))).collect::<Vec<_>>();
    let mut both = read(&mut t);
    both.sort();
    assert_eq!(both, [("a".into(), long), ("b".into(), "pays late".to_string())]);
    note(&mut t, "b", "").expect("taken back");
    assert_eq!(no(&note(&mut t, "b", "")), Why::NoChange);
    t.live(3);
    assert_eq!(read(&mut t).len(), 1);
    assert!(matches!(no(&note(&mut t, "a", &"y".repeat(4_097))), Why::Malformed(_)));
}

/// A customer is found by id, names and notes, but not by what the caller may
/// not read.
#[test]
fn a_search_tells_nothing_of_what_is_withheld() {
    let (mut t, b) = Town::checked();
    t.ask("a", Caller::Seat, Command::ConsulateNote { customer: person(1), text: format!("Bakes {}bread", "very good ".repeat(300)) }).expect("kept");
    let find = |t: &mut Town, by: Caller, search: &str| {
        let ask = Command::ConsulateCustomers { bot: None, after: None, search: search.into() };
        let Ok(Told::ConsulateCustomers(v)) = t.ask("a", by, ask) else { panic!("rows") };
        v.rows.iter().filter(|r| r.customer == person(1)).count()
    };
    assert_eq!((find(&mut t, Caller::Seat, "bREAD"), find(&mut t, Caller::Seat, "nobody")), (1, 0));
    t.calls_itself(&b, "SENTINEL");
    for (word, seat) in [("sentinel", 0), ("handle", 0), ("bread", 0), (person(1).as_str(), 1)] {
        assert_eq!((find(&mut t, Caller::Seat, word), find(&mut t, Caller::Window, word)), (seat, 1), "{word}");
    }
    let notes = t.customer(Caller::Seat, 1).notes;
    assert!(notes[0].withheld && notes[0].text.is_none());
    t.judge(CheckResult::Ok);
    for word in ["sentinel", "handle", "bread"] {
        assert_eq!(find(&mut t, Caller::Seat, word), 1, "{word}");
    }
}

/// Without the feature the commands say so.
#[test]
fn a_dao_without_bots_refuses_the_commands() {
    let mut w = World::new(&ABC);
    for cmd in [
        Command::ConsulateBots,
        Command::ConsulateCustomers { bot: None, after: None, search: String::new() },
        Command::ConsulateBotCreate { provider: "telegram".into(), account: "1".into(), name: "a".into(), machine: None },
        Command::ConsulateHold { customer: person(1), secs: 1 },
        Command::ConsulateInviteReveal { invite: invite_of(1) },
    ] {
        let got = w.st("a").ask(Caller::Seat, cmd);
        assert!(matches!(got, Err(MoltError::FeatureDisabled(CONSULATE_BOTS_FEATURE))), "{got:?}");
    }
}
