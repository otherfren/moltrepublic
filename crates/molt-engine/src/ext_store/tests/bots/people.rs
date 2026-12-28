// SPDX-License-Identifier: GPL-3.0-or-later

//! Lists of people: colleagues a member typed for a `teams` bot, and the
//! customers a bridge exported.

use molt_core::consulate::bots::{customers, ImportState};
use molt_core::consulate::desk::{BotView, BotsView, ImportPerson, ImportStep, ImportView};
use molt_core::consulate::door::{ContactResult, EventResult, ReportResult};
use molt_core::consulate::export::{Export, Exported, FORMAT};
use molt_core::consulate::VoidReason;
use molt_core::ext_store::bots::list_root;
use molt_core::{Command, MoltError, ProposalId, Reply as Told};

use super::bridge::Bridge;
use super::desk::no;
use super::*;
use crate::check::Caller;

const DESK: &str = "00000000000000c7";
const TENANT: &str = "0a0a0a0a-0000-4000-8000-000000000001";
const ACCOUNT: &str = "0a0a0a0a-0000-4000-8000-000000000001/0b0b0b0b-0000-4000-8000-000000000002";
const KEPT: [u8; 32] = [8; 32];
const ANN: u32 = 10;
const BEA: u32 = 11;

fn oid(n: u32) -> String {
    format!("0c0c0c0c-0000-4000-8000-{n:012x}")
}

fn chat_of(n: u32) -> String {
    context_id(&KEPT, "teams", ACCOUNT, &format!("{TENANT}/{}", oid(n)))
}

fn who(n: u32) -> String {
    customer_id(DESK, &chat_of(n))
}

fn add(lines: &[String]) -> Command {
    Command::ConsulateCustomersAdd { bot: DESK.into(), addresses: vec![], people: lines.to_vec() }
}

fn line(n: u32, name: &str) -> String {
    format!("{} {name}", oid(n))
}

impl Town {
    /// A town with a `teams` bot beside the other.
    fn working(names: &[&str], m: u8) -> (Self, Bridge) {
        let (mut t, b) = Self::served_by(names, m);
        let bot = BotSet { bot: DESK.into(), rev: 1, provider: "teams".into(), account: ACCOUNT.into(), context: context_commitment(&KEPT), ..t.bot() };
        t.w.commit(val(ConsulateOp::BotSet(bot)));
        let mut s = BotSecret { bot: DESK.into(), secret: MemberSecret(hex::encode(KEPT)), by: "a".into(), at: t.w.now, sig: String::new() };
        s.sig = t.w.sign("a", &s.signed_bytes(&t.w.rid()));
        t.put("a", vec![BotRecord::Secret(s)]).expect("kept");
        t.w.finalize();
        t.live(3);
        (t, b)
    }

    fn put_up(&mut self, lines: &[String]) -> u64 {
        let Ok(Told::Proposed { id, .. }) = self.ask("a", Caller::Seat, add(lines)) else { panic!("a card") };
        self.live(3);
        id.0
    }

    fn yes(&mut self, name: &str, id: u64) -> Result<Told, MoltError> {
        let got = self.ask(name, Caller::Seat, Command::Approve { proposal: ProposalId(id), note: None });
        self.talk();
        got
    }

    fn sees(&mut self, name: &str, by: Caller) -> BotsView {
        let Ok(Told::ConsulateBots(v)) = self.ask(name, by, Command::ConsulateBots) else { panic!("the bots") };
        *v
    }

    fn list_at(&mut self, name: &str, by: Caller) -> ImportView {
        self.sees(name, by).imports.into_iter().next().expect("a list")
    }

    fn desk_at(&mut self, name: &str) -> BotView {
        self.sees(name, Caller::Seat).bots.into_iter().find(|b| b.bot == DESK).expect("the bot")
    }

    fn in_at(&mut self, name: &str) -> usize {
        customers(&self.w.st(name).chain.consulate.group).values().filter(|(_, c)| c.bot == DESK).count()
    }

    /// The import of `path` as the actor runs it, both times.
    fn imports(&mut self, by: Caller, bot: &str, path: &str) -> Result<Told, MoltError> {
        let rt = self.w._rt.handle().clone();
        let _on = rt.enter();
        self.meet();
        let (engine, mut queue) = tokio::sync::mpsc::channel(1);
        let (reply, mut hear) = tokio::sync::oneshot::channel();
        let st = self.w.st("a");
        (st.cmd_tx, st.deferred_reply, st.caller) = (engine.downgrade(), Some(reply), by);
        st.by = (by == Caller::Seat).then(|| crate::Admission::new("k", 0));
        let r = st.handle(Command::ConsulateCustomersImport { bot: bot.into(), path: path.into() });
        st.caller = Caller::Internal;
        if st.deferred_reply.take().is_some() {
            return r;
        }
        drop(engine);
        let Some(env) = self.w._rt.block_on(queue.recv()) else { return hear.try_recv().expect("an answer") };
        let st = self.w.st("a");
        assert_eq!((env.caller, env.by.is_some()), (by, by == Caller::Seat));
        (st.beside, st.caller) = (env.beside, env.caller);
        let r = st.handle(env.cmd);
        (st.beside, st.caller) = (None, Caller::Internal);
        r
    }
}

/// One vote lets the colleagues in, and the first thing one of them writes is
/// taken: no invitation, no code.
#[test]
fn one_vote_lets_the_colleagues_in() {
    let (mut t, b) = Town::working(&ABC, 2);
    let all: Vec<String> = (0..70).map(|n| line(ANN + n, &format!("Person {n}"))).collect();
    let id = t.put_up(&all);
    t.yes("c", id).expect("signs");
    t.live(20);
    for name in ABC {
        assert_eq!(t.in_at(name), 70, "{name}: two parts, one vote");
        assert!(t.w.st(name).proposals.values().all(|p| p.state != ProposalState::Proposed), "{name}");
    }
    t.gate();
    let rows = t.st("a").bridge_customers(&b.key, DESK, "").expect("told");
    let ann = rows.iter().find(|r| r.customer == who(ANN)).expect("told of her");
    assert_eq!((ann.context.as_ref(), ann.context_id.as_ref()), (None, None), "the bridge knows them by the id when they write");
    let write = || Command::ConsulateReply { customer: who(ANN), closes: vec![], text: Some("hello".into()), files: vec![], valid_secs: None };
    assert_eq!(no(&t.ask("a", Caller::Seat, write())), Why::Malformed("they have not written yet".into()));
    let hello = Event { bot: DESK.into(), customer: who(ANN), context_id: chat_of(ANN), ..b.event(1, 1, 1, "hello?") };
    assert_eq!(b.events(t.st("a"), vec![hello]), Ok(vec![EventResult::Stored]));
    assert!(matches!(t.ask("a", Caller::Seat, write()), Ok(Told::Proposed { .. })), "now there is a conversation");
}

/// A colleague has the name of the voted list until the bridge tells of them,
/// however long that takes; the bridge hears nothing of it.
#[test]
fn a_listed_colleague_has_a_name_before_they_write() {
    let (mut t, b) = Town::working(&ABC, 2);
    let id = t.put_up(&[line(ANN, "Ann Example"), line(BEA, "Bea Example")]);
    let digest = t.w.st("a").proposals[&id].payload["digest"].as_str().expect("its digest").to_string();
    let root = list_root(DESK, &digest);
    t.yes("c", id).expect("signs");
    t.live(20);
    t.w.finalize();
    for _ in 0..3 {
        t.skip(DAY);
        t.run(62);
    }
    t.w.st("c").session.settings.consulate_check = true;
    let found = |t: &mut Town, name: &str, by: Caller, search: &str| {
        let ask = Command::ConsulateCustomers { bot: Some(DESK.into()), after: None, search: search.into() };
        let Ok(Told::ConsulateCustomers(v)) = t.ask(name, by, ask) else { panic!("the customers") };
        v.rows.into_iter().map(|r| (r.customer, r.listed_name)).collect::<Vec<_>>()
    };
    let ann = (who(ANN), Some("Ann Example".to_string()));
    for (name, by) in [("a", Caller::Window), ("b", Caller::Seat), ("c", Caller::Seat)] {
        assert_eq!(found(&mut t, name, by, "").len(), 2);
        assert_eq!(found(&mut t, name, by, "ann ex"), std::slice::from_ref(&ann), "{name}");
    }
    t.gate();
    let rows = t.st("a").bridge_customers(&b.key, DESK, "").expect("told");
    assert!(rows.iter().all(|r| r.context.is_none()), "the bridge brings the chat along");

    for n in [ANN, BEA] {
        let context = x(&format!("{TENANT}/{}", oid(n)));
        let c = b.sign(Contact { bot: DESK.into(), customer: who(n), context, at_ms: 1, reachable: true, name: x("Said"), username: None, home: None });
        assert_eq!(t.st("a").bridge_contact(&b.key, c), Ok(ContactResult::Stored));
    }
    t.live(3);
    assert_eq!(found(&mut t, "b", Caller::Window, "ann ex"), [], "their own word replaces the list");
    t.run(62);
    t.skip(DAY + 100);
    t.run(62);
    assert_eq!(t.tomb("b", &root), Some(End::List), "and the list goes");
}

/// Every seat shows who is meant: the name the author gave and the id beside it,
/// to a member and to their agent alike.
#[test]
fn the_voters_see_name_and_id() {
    let (mut t, _) = Town::working(&ABC, 2);
    let id = t.put_up(&[line(BEA, "bea Example"), line(ANN, "Ann Example")]);
    t.w.st("c").session.settings.consulate_check = true;
    for (name, by) in [("a", Caller::Window), ("b", Caller::Seat), ("c", Caller::Seat)] {
        let v = t.list_at(name, by);
        assert_eq!((v.step, v.card, v.count, v.held, v.withheld, v.bot.as_str()), (ImportStep::Voting, Some(id), 2, true, false, DESK));
        let one = |n: u32, name: &str| ImportPerson { customer: who(n), id: Some(oid(n)), name: name.into(), username: None, known: false, state: None };
        assert_eq!(v.people, [one(ANN, "Ann Example"), one(BEA, "bea Example")], "{name}");
        assert!(v.addresses.is_empty());
    }
}

#[test]
fn a_wrong_line_is_refused_before_the_vote() {
    let (mut t, _) = Town::working(&ABC, 2);
    let refused = |t: &mut Town, all: &[String]| no(&t.ask("a", Caller::Window, add(all)));
    let other = format!("0d0d0d0d-0000-4000-8000-000000000003/{} Bea", oid(BEA));
    let why = Why::Malformed("line 2: of another organisation than the bot".into());
    assert_eq!(refused(&mut t, &[line(ANN, "Ann"), other]), why);
    assert_eq!(refused(&mut t, &[line(ANN, "")]), Why::Malformed("line 1: no name".into()));
    let to = |bot: &str, addresses: &[&str], people: Vec<String>| {
        Command::ConsulateCustomersAdd { bot: bot.into(), addresses: addresses.iter().map(|a| (*a).to_string()).collect(), people }
    };
    for (cmd, why) in [
        (to(DESK, &["ann@example.org"], vec![]), "addresses: only for an email bot"),
        (to(BOT, &[], vec![line(ANN, "Ann")]), "people: only for a teams bot"),
        (to(BOT, &[], vec![]), "this messenger takes no typed list"),
        (to(DESK, &[], vec![]), "people: 1 to 1024"),
    ] {
        assert_eq!(no(&t.ask("a", Caller::Seat, cmd)), Why::Malformed(why.into()));
    }
    // a list some other program put up
    let mut list = Export::of_people(ACCOUNT, &[line(ANN, "Ann")], &[1; 32], T0).expect("a list");
    list.customers[0].context = x(&format!("0d0d0d0d-0000-4000-8000-000000000003/{}", oid(ANN)));
    list.digest = list.computed_digest();
    assert!(t.w.st("b").bots_put_list(DESK, &serde_json::to_vec(&list).expect("json")).is_err());
    assert!(t.sees("a", Caller::Seat).imports.is_empty());

    let id = t.put_up(&[line(ANN, "Ann")]);
    t.yes("c", id).expect("signs");
    t.live(10);
    let again = refused(&mut t, &[line(BEA, "Bea"), String::new(), line(ANN, "Ann")]);
    assert_eq!(again, Why::Malformed("known already, leave out line 3".into()));
}

/// A seat of v0.2.2 cannot read a list of colleagues. It does not sign, takes
/// nothing for wrong and follows the blocks the others make; after its update
/// it reads the next list and votes on it.
#[test]
fn a_seat_that_cannot_read_the_list_follows() {
    let names = ["a", "b", "c", "d"];
    let (mut t, _) = Town::working(&names, 2);
    assert_eq!(t.desk_at("a").too_old_for_lists, Vec::<String>::new(), "nobody said what they run");
    for (seat, build) in [("b", "0.2.3"), ("c", "0.2.2"), ("d", "0.2.1")] {
        t.w.st("a").note_seat_build(&seat.to_string(), build);
    }
    assert_eq!(t.desk_at("a").too_old_for_lists, ["c", "d"], "the proposer sees it before the vote");
    assert!(t.sees("a", Caller::Seat).bots.iter().all(|b| b.bot == DESK || b.too_old_for_lists.is_empty()), "other lists it reads");

    t.w.st("d").bots_door.v022 = true;
    let id = t.put_up(&[line(ANN, "Ann")]);
    let card = t.w.st("d").proposals[&id].payload.clone();
    assert_eq!(t.w.st("d").ext_sign_blocker(&card), Some(Why::ContentAwaited));
    drop(t.yes("d", id));
    let v = t.list_at("d", Caller::Window);
    assert_eq!((v.step, v.held, v.count, v.people.len()), (ImportStep::Voting, false, 1, 0));
    assert_eq!(t.w.st("a").proposals[&id].state, ProposalState::Proposed, "it did not sign");
    t.yes("b", id).expect("signs");
    t.live(20);
    for name in names {
        assert_eq!(t.in_at(name), 1, "{name}");
        assert_eq!(t.w.st(name).chain.head.as_ref().map(|h| h.hash.clone()), t.w.st("a").chain.head.as_ref().map(|h| h.hash.clone()), "{name}");
        assert!(t.w.st(name).proposals.values().all(|p| p.state != ProposalState::Rejected), "{name}: nothing was wrong");
    }

    let id = t.put_up(&[line(BEA, "Bea")]);
    assert!(!t.list_at("d", Caller::Window).held);
    // a new build starts with nothing in memory
    t.w.st("d").bots_door = Default::default();
    t.w.st("d").bots_lists_read.borrow_mut().clear();
    let v = t.list_at("d", Caller::Window);
    assert_eq!((v.held, v.people[0].name.as_str()), (true, "Bea"));
    t.yes("d", id).expect("signs");
    t.live(20);
    assert_eq!((t.in_at("a"), t.in_at("d")), (2, 2));
}

/// The DAO holds 1,024 customers over all bots: who proposes more hears it at once.
#[test]
fn a_list_beyond_the_room_is_refused_before_the_vote() {
    let (mut t, _) = Town::working(&ABC, 2);
    let many = |from: u32, n: u32| (from..from + n).map(|n| line(n, "P")).collect::<Vec<_>>();
    // one came by an invitation
    let full = no(&t.ask("a", Caller::Seat, add(&many(100, 1_024))));
    assert_eq!(full, Why::Void(VoidReason::TooManyCustomers));
    let id = t.put_up(&many(100, 1_023));
    t.yes("c", id).expect("there is room for these");
}

// --- a bridge's file --------------------------------------------------------------

fn exported(account: &str) -> Export {
    let one = |context: &str, name: &str, username: Option<&str>, state| Exported {
        context: x(context),
        state,
        reachable: true,
        name: x(name),
        username: username.map(x),
    };
    let mut list = Export {
        format: FORMAT.into(),
        salt: "0a".repeat(32),
        provider: "telegram".into(),
        account: account.into(),
        made_at: T0,
        customers: vec![one("71", "Zoe", Some("zoe_example"), ImportState::Active), one("72", "", None, ImportState::Blocked)],
        digest: String::new(),
    };
    list.digest = list.computed_digest();
    list
}

/// The customers of a bot that ran with an API key come over by one vote on the
/// bridge's file, blocked ones blocked; one of them is answered by the new way.
#[test]
fn a_bridges_file_becomes_its_customers() {
    let (mut t, mut b) = Town::served();
    let tmp = tempfile::tempdir().expect("tmp");
    let at = |n: &str| tmp.path().join(n).to_string_lossy().into_owned();
    std::fs::write(at("list.json"), serde_json::to_vec_pretty(&exported("1001")).expect("json")).expect("written");
    let Ok(Told::Proposed { id, .. }) = t.imports(Caller::Seat, BOT, &at("list.json")) else { panic!("a card") };
    t.live(3);

    let own = |n: u64, name: &str, username: Option<&str>, state| ImportPerson {
        customer: person(n), id: None, name: name.into(), username: username.map(Into::into), known: false, state,
    };
    let v = t.list_at("c", Caller::Window);
    assert_eq!((v.count, v.blocked, v.people), (2, 1, vec![own(72, "", None, Some(ImportState::Blocked)), own(71, "Zoe", Some("zoe_example"), None)]));
    // customers named themselves, and nothing checks this list
    t.w.st("c").session.settings.consulate_check = true;
    let v = t.list_at("c", Caller::Seat);
    assert_eq!((v.held, v.withheld, v.people.len(), v.count, v.blocked), (true, true, 0, 2, 1));
    t.w.st("c").session.settings.consulate_check = false;

    t.yes("c", id.0).expect("signs");
    t.live(10);
    t.gate();
    let all = b.customers(t.st("a"));
    assert!(all.contains(&(person(71), 1, CustomerState::Active)) && all.contains(&(person(72), 1, CustomerState::Blocked)), "{all:?}");
    assert_eq!(b.events(t.st("a"), vec![b.event(71, 1, 5, "still me")]), Ok(vec![EventResult::Stored]));
    assert_ne!(b.events(t.st("a"), vec![b.event(72, 1, 6, "me too")]), Ok(vec![EventResult::Stored]));
    t.live(2);
    let until = t.w.now + DAY;
    let put = t.w.st("a").bots_answer(&person(71), &[], (Some("welcome over".into()), vec![]), until).expect("put up");
    let Told::Proposed { id, .. } = put else { panic!("a card") };
    let version = t.w.st("a").proposals[&id.0].payload["version"].as_str().expect("its id").to_string();
    t.live(3);
    t.yes("c", id.0).expect("signs");
    t.gate();
    b.deliver(&mut t, "a", &version, 1).expect("sent");
    assert_eq!(b.sent, [(version.clone(), 0)]);
    assert_eq!(b.report(t.st("a"), &version, Step::Done), Ok(ReportResult::Stored));
}

#[test]
fn a_file_that_fits_no_bot_is_refused_before_the_vote() {
    let (mut t, _) = Town::working(&ABC, 2);
    let tmp = tempfile::tempdir().expect("tmp");
    let at = |n: &str| tmp.path().join(n).to_string_lossy().into_owned();
    let write = |n: &str, bytes: &[u8]| std::fs::write(at(n), bytes).expect("written");
    write("list.json", &serde_json::to_vec(&exported("1001")).expect("json"));
    write("other.json", &serde_json::to_vec(&exported("1002")).expect("json"));
    write("no.json", b"{}");
    let mut forged = exported("1001");
    forged.customers[1].state = ImportState::Active;
    write("forged.json", &serde_json::to_vec(&forged).expect("json"));
    write("large.json", &vec![b' '; 2 * 1024 * 1024 + 1]);
    for (bot, file, why) in [
        (BOT, "other.json", "list: made for another bot"),
        (DESK, "list.json", "a teams bot's people are typed, not imported"),
        (BOT, "no.json", "list: line 1: not a customer export"),
        (BOT, "forged.json", "list: digest: does not fit"),
        (BOT, "large.json", "list: at most 2097152 bytes"),
    ] {
        assert_eq!(no(&t.imports(Caller::Window, bot, &at(file))), Why::Malformed(why.into()), "{file}");
    }
    let people = Export::of_people(ACCOUNT, &[line(ANN, "Ann")], &[1; 32], T0).expect("a list");
    write("people.json", &serde_json::to_vec(&people).expect("json"));
    let why = "a teams bot's people are typed, not imported".to_string();
    assert_eq!(no(&t.imports(Caller::Window, DESK, &at("people.json"))), Why::Malformed(why));
    assert!(t.imports(Caller::Window, BOT, &at("none")).expect_err("no file").to_string().contains("not readable"));
    assert_eq!(no(&t.imports(Caller::Window, "00000000000000ff", &at("list.json"))), Why::Void(VoidReason::UnknownBot));
    assert!(t.sees("a", Caller::Seat).imports.is_empty());
}

fn colleagues(t: &mut Town, search: &str) -> Vec<molt_core::consulate::desk::CustomerItem> {
    let cmd = Command::ConsulateCustomers { bot: Some(DESK.into()), after: None, search: search.into() };
    let Ok(Told::ConsulateCustomers(v)) = t.ask("b", Caller::Seat, cmd) else { panic!("the customers") };
    v.rows
}

#[test]
fn an_ended_colleague_loses_the_list_name_while_another_still_needs_it() {
    let (mut t, _) = Town::working(&ABC, 2);
    let id = t.put_up(&[line(ANN, "First"), line(BEA, "Second")]);
    t.yes("c", id).expect("signs");
    t.live(20);
    let c = customers(&t.w.st("a").chain.consulate.group).remove(&who(ANN)).expect("a customer").1;
    t.w.commit(val(ConsulateOp::CustomerSet(CustomerSet { rev: c.rev + 1, state: CustomerState::Ended, ..c })));
    t.live(3);
    assert_eq!(colleagues(&mut t, "Second").len(), 1);
    assert_eq!(colleagues(&mut t, "").len(), 2);
    assert!(colleagues(&mut t, "First").is_empty());
}

#[test]
fn only_the_admitting_list_names_a_colleague_and_stays() {
    let (mut t, _) = Town::working(&ABC, 2);
    let mut votes = [("a", "First"), ("b", "Second")].map(|(by, name)| {
        let Ok(Told::Proposed { id, .. }) = t.ask(by, Caller::Seat, add(&[line(ANN, name)])) else { panic!("a card") };
        t.live(3);
        let digest = t.w.st(by).proposals[&id.0].payload["digest"].as_str().expect("digest");
        (list_root(DESK, digest), id, by, name)
    });
    // The losing list comes first on the shelf.
    votes.sort_by(|a, b| a.0.cmp(&b.0));
    let [(lost, no, author, _), (kept, yes, _, name)] = votes;
    for seat in ABC.into_iter().filter(|s| *s != author) {
        t.w.st(seat).cmd_decline(no, None).expect("declines");
    }
    t.talk();
    t.yes("c", yes.0).expect("signs");
    t.live(20);
    let row = colleagues(&mut t, "").pop().expect("admitted");
    t.w.finalize();
    t.run(62);
    t.skip(DAY + 100);
    t.run(62);
    assert_eq!((row.listed_name.as_deref(), t.tomb("b", &lost)), (Some(name), Some(End::List)));
    assert!(t.life("b", &kept).is_some());
}
