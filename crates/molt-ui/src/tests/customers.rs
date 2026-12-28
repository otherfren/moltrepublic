// SPDX-License-Identifier: GPL-3.0-or-later
//! The customers' list and conversation, without a window.

use std::collections::BTreeMap;

use molt_core::check::{CheckState, Checked};
use molt_core::consulate::bots::{BotState, Closes, CustomerLimits, CustomerState};
use molt_core::consulate::desk::{BotView, BotsView, CustomerItem, CustomerView, EventContent, EventView, NoteView, Outside, ReplyView, SeatsHave};
use molt_core::consulate::door::Stop;
use molt_core::ext_store::bots::{DeliveryState, PartResult};
use molt_core::ext_store::ExtText;

use crate::customers::{CustomersUi, Empty, Entry, Question, Views};
use crate::i18n::Lexicon;

fn conversation(l: &Lexicon, v: &CustomerView) -> Vec<Entry> {
    crate::customers::conversation(l, v, false)
}

pub(super) const BOT: &str = "00000000000000b1";

pub(super) fn outside(text: Option<&str>) -> Outside {
    Outside { untrusted: true, text: text.map(Into::into), ..Outside::default() }
}

pub(super) fn customer(n: u64, name: &str) -> CustomerItem {
    CustomerItem {
        address: None,
        listed_name: None,
        customer: format!("{n:016x}"),
        bot: BOT.into(),
        gen: 1,
        state: CustomerState::Active,
        limits: CustomerLimits::default(),
        pending: false,
        held_until: None,
        reachable: Some(true),
        open: 0,
        last_at: Some(1_000 + n),
        checked: Checked::default(),
        external: Some(Outside { name: Some(name.into()), username: Some("ann_example".into()), ..outside(None) }),
    }
}

pub(super) fn event(m: u32, at: u64, text: Option<&str>) -> EventView {
    let content = EventContent { digest: format!("d{m}"), omitted: None, omitted_why: None, checked: Checked::default(), external: Some(outside(text)) };
    EventView {
        event: format!("e{m}"),
        gen: 1,
        at,
        provider_event: format!("m:{m}"),
        edits: None,
        open: true,
        conflict: false,
        contents: vec![content],
    }
}

pub(super) fn reply(n: u32, at: u64, text: &str) -> ReplyView {
    ReplyView {
        reply: format!("r{n}"),
        by: "alice".into(),
        at,
        closes: Vec::new(),
        card: None,
        decided: true,
        until: None,
        state: DeliveryState::Waiting,
        stop: None,
        seats: None,
        parts: None,
        results: BTreeMap::new(),
        contradicted: false,
        said_ended: None,
        withheld: false,
        check_id: None,
        text: Some(text.into()),
        files: Vec::new(),
    }
}

pub(super) fn view(events: Vec<EventView>, replies: Vec<ReplyView>) -> CustomerView {
    CustomerView { row: customer(1, "Ann"), notes: Vec::new(), events, replies }
}

pub(super) fn bots(names: &[&str]) -> BotsView {
    let bot = |(n, name): (usize, &&str)| BotView {
        bot: format!("{:016x}", 0xb1 + n),
        provider: "telegram".into(),
        account: "1".into(),
        name: (*name).into(),
        state: BotState::On,
        rests: false,
        machine: None,
        has_secret: true,
        customers: 1,
        last_contact: None,
        too_old_for_lists: Vec::new(),
    };
    BotsView { synced: true, bots: names.iter().enumerate().map(bot).collect(), invites: Vec::new(), imports: Vec::new() }
}

/// The card of a vote on a list says to which bot, and who.
#[test]
fn the_card_of_a_list_names_the_bot_and_the_people() {
    use molt_core::consulate::bots::ImportSet;
    use molt_core::consulate::desk::ImportStep;
    let l = Lexicon::of(0);
    let list = super::bots::list(ImportStep::Voting, true, &[("ann@example.org", false)]);
    let set = ImportSet { import: list.import.clone(), bot: BOT.into(), digest: "0f".repeat(32), count: 1 };
    let mut v = bots(&["Desk"]);
    v.imports = vec![list];
    let of = |v: Option<&BotsView>| crate::customers::import_notes(&l, v, &set);
    assert_eq!(of(Some(&v)), ("To the bot Desk · Telegram · 1\nann@example.org".to_string(), false));
    assert_eq!(of(None), ("To the bot #00000000\nThe list is not on this seat yet".to_string(), true));
}

pub(super) fn landed(list: Vec<CustomerItem>, one: Option<CustomerView>) -> Views {
    Views { bots: Some(bots(&["Desk"])), list: Some(list), synced: true, one: one.map(Ok) }
}

/// Messages in the messenger's order, a reply after what was there when it
/// was written.
#[test]
fn a_reply_stands_after_what_it_could_answer() {
    let v = view(vec![event(1, 10, Some("one")), event(2, 30, Some("two"))], vec![reply(1, 20, "first"), reply(2, 40, "second")]);
    let ids: Vec<String> = conversation(&Lexicon::en(), &v).into_iter().map(|e| e.id).collect();
    assert_eq!(ids, ["e1", "r1", "e2", "r2"]);
}

/// What the bridge or the customer left out stands as a phrase, in both
/// languages, never as the protocol's word.
#[test]
fn what_is_missing_is_said_in_words() {
    let l = Lexicon::en();
    let line = |l: &Lexicon, omitted: &str, why: Option<&str>| {
        let mut e = event(1, 10, None);
        (e.contents[0].omitted, e.contents[0].omitted_why) = (Some(omitted.into()), why.map(Into::into));
        conversation(l, &view(vec![e], Vec::new())).remove(0).bodies.remove(0).omitted
    };
    assert_eq!(line(&l, "document", Some("too_large")), "File not brought along: too large");
    assert_eq!(line(&l, "card", None), "Card not brought along");
    assert_eq!(line(&l, "deleted", None), "Deleted by the customer");
    for l in [&l, &Lexicon::de()] {
        for word in molt_core::consulate::bridge::OMITTED {
            for why in molt_core::consulate::bridge::OMITTED_WHY {
                let said = line(l, word, Some(why));
                assert!(!said.is_empty() && !said.contains('_') && !said.contains("{}"), "{word} {why}: {said}");
            }
        }
    }
}

/// Two contents under one id stand beside each other, and an edit says that it
/// is one.
#[test]
fn two_contents_are_both_shown() {
    let mut e = event(1, 10, Some("one"));
    e.contents.push(event(1, 10, Some("other")).contents.remove(0));
    (e.conflict, e.edits) = (true, Some("m:7".into()));
    let l = Lexicon::en();
    let shown = conversation(&l, &view(vec![e], Vec::new())).remove(0);
    let bodies: Vec<(&str, &str)> = shown.bodies.iter().map(|b| (b.head.as_str(), b.text.as_str())).collect();
    assert_eq!(bodies, [("Version 1", "one"), ("Version 2", "other")]);
    assert_eq!(shown.notes, [l.bc_edited, l.bc_conflict]);
}

/// A reply says how far it is, what holds it up and why a part was refused.
#[test]
fn a_reply_says_what_holds_it_up() {
    let l = Lexicon::en();
    let of = |r: ReplyView| {
        let e = conversation(&l, &view(Vec::new(), vec![r])).remove(0);
        (e.state, e.notes)
    };
    let refused = PartResult::Refused { reason: ExtText("too big\nfor it".into()) };
    let mut r = reply(1, 10, "x");
    (r.state, r.parts, r.closes) = (DeliveryState::Done, Some(2), vec![Closes { event: "e1".into(), digest: "d1".into() }]);
    r.results = BTreeMap::from([(0, PartResult::Accepted { reference: "7".into() }), (1, refused)]);
    assert_eq!(of(r.clone()), ("1 of 2 parts sent".into(), vec!["Messages answered: 1".to_string(), "Part 2 refused: too big for it".into()]));
    (r.state, r.stop, r.seats, r.closes) = (DeliveryState::Begun, Some(Stop::Contradicts), Some(SeatsHave { have: 1, need: 2 }), Vec::new());
    r.results.clear();
    assert_eq!(of(r.clone()).1, [l.bc_stop_contradicts, "Known to 1 of 2 members needed"]);
    // the vote is all there is to say of one that is not decided
    (r.decided, r.card) = (false, Some(5));
    assert_eq!(of(r), (l.bc_rp_vote.into(), Vec::new()));
}

/// Characters a text hides are left out and said to be there.
#[test]
fn a_customers_text_hides_nothing() {
    let v = view(vec![event(1, 10, Some("a\u{202E}b"))], Vec::new());
    let body = conversation(&Lexicon::en(), &v).remove(0).bodies.remove(0);
    assert_eq!((body.text.as_str(), body.hidden), ("ab", true));
}

#[test]
fn the_list_starts_with_open_messages() {
    let mut st = CustomersUi::default();
    assert_eq!(st.empty(), Empty::Loading);
    st.asked = 1;
    let (mut left, mut mail) = (customer(3, ""), customer(2, "Bea"));
    left.reachable = Some(false);
    left.external = None;
    mail.open = 2;
    mail.external = Some(Outside { username: Some("bea@firm.example".into()), ..outside(None) });
    st.land(1, &Question::default(), "", landed(vec![customer(1, "Ann"), mail, left], None));
    let rows = st.rows(0);
    let said: Vec<(&str, &str, &str)> = rows.iter().map(|r| (r.name.as_str(), r.state.as_str(), r.open.as_str())).collect();
    assert_eq!(said, [("bea@firm.example", "", "2 open"), ("#00000000", "Left the bot", ""), ("Ann", "", "")]);
    assert_eq!(rows[2].under, "@ann_example · Desk");
}

/// A late answer changes nothing, and one to another question no row.
#[test]
fn an_older_answer_is_dropped() {
    let mut st = CustomersUi { asked: 2, ..CustomersUi::default() };
    let q = Question::default();
    assert!(st.land(2, &q, "", landed(vec![customer(1, "Ann")], None)));
    assert!(!st.land(1, &q, "", landed(Vec::new(), None)));
    st.want(Question { search: "bea".into(), ..q.clone() });
    assert!(st.land(3, &q, "", landed(vec![customer(1, "Ann")], None)));
    assert_eq!(st.empty(), Empty::Loading);
}

/// Who may see what: the note and the organisation of the chosen one.
#[test]
fn a_withheld_note_says_so() {
    let mut v = view(Vec::new(), Vec::new());
    let note = |text: Option<&str>| NoteView { by: "bob".into(), at: 0, text: text.map(Into::into), withheld: text.is_none(), check_id: None };
    v.notes = vec![note(Some("pays late")), note(None)];
    v.row.checked.check = Some(CheckState::Rejected);
    if let Some(x) = v.row.external.as_mut() {
        x.home = Some("firm-7".into());
    }
    let l = Lexicon::en();
    let about = CustomersUi::default().about(&l, &v);
    let texts: Vec<&str> = about.notes.iter().map(|n| n.1.as_str()).collect();
    assert_eq!((about.home.as_str(), texts), ("firm-7", vec!["pays late", l.cs_unseen]));
    assert!(about.check.contains(l.cs_unseen_note));
}

/// A member's word goes to the text that did not pass, and to nothing else.
#[test]
fn only_what_did_not_pass_asks_a_member() {
    let mut e = event(1, 10, Some("one"));
    let c = &mut e.contents[0];
    c.checked = Checked { check: Some(CheckState::Rejected), check_again: true, ..Checked::default() };
    let mut r = reply(1, 20, "on it");
    r.check_id = Some("q1".into());
    let mut st = CustomersUi { one: Some(view(vec![e, event(2, 30, Some("two"))], vec![r])), ..CustomersUi::default() };
    let words = |st: &CustomersUi| conversation(&st.lex(), st.one.as_ref().expect("one")).into_iter().map(|e| (e.bodies[0].word.id.clone(), e.bodies[0].word.again)).collect::<Vec<_>>();
    assert_eq!(words(&st), [("d1".to_string(), true), ("q1".into(), false), (String::new(), false)]);
    assert!(st.asks("d1") && st.asks("q1") && !st.asks("d2") && !st.asks(""));
    if let Some(v) = st.one.as_mut() {
        v.events[0].contents[0].checked.check = Some(CheckState::Released);
    }
    assert!(!st.asks("d1"));
}

/// A reply answers the content that was ticked, and nothing that is closed by
/// now or came anew under the id.
#[test]
fn a_tick_holds_what_was_shown() {
    let mut two = event(2, 20, Some("two"));
    two.contents.push(event(9, 20, Some("other")).contents.remove(0));
    let id = customer(1, "").customer;
    let mut st = CustomersUi { selected: id.clone(), ..CustomersUi::default() };
    let q = Question::default();
    st.land(1, &q, &id, landed(Vec::new(), Some(view(vec![event(1, 10, Some("one")), two.clone()], Vec::new()))));
    for (event, digest) in [("e1", "d1"), ("e2", "d2"), ("e2", "d9"), ("e7", "d7")] {
        st.tick(event, digest);
    }
    let answers = |st: &CustomersUi| st.subject("").expect("one").answers.into_iter().map(|a| (a.event, a.digest.expect("named"))).collect::<Vec<_>>();
    assert_eq!(answers(&st), [("e1".to_string(), "d1".to_string()), ("e2".into(), "d9".into())]);
    let mut one = event(1, 10, Some("one"));
    one.open = false;
    st.land(2, &q, &id, landed(Vec::new(), Some(view(vec![one, two], Vec::new()))));
    assert_eq!(answers(&st), [("e2".to_string(), "d9".to_string())]);
    st.tick("e2", "d9");
    assert!(answers(&st).is_empty());
}

/// Every vote on a bot has words of its own, in both languages.
#[test]
fn every_vote_on_a_bot_has_a_title() {
    use molt_core::consulate::bots::{BotSet, CustomerSet, ImportAdmit, ImportSet, ImportState, Imported, InviteEnd, InviteSet, Reply};
    use molt_core::consulate::ConsulateOp as Op;
    let who = customer(1, "").customer;
    let bot = |state| Op::BotSet(BotSet { bot: BOT.into(), rev: 2, provider: "telegram".into(), account: "1001".into(), context: "0a".repeat(32), name: "Desk".into(), state, machine: None, past: vec![] });
    let set = |rev, state| Op::CustomerSet(CustomerSet { customer: who.clone(), bot: BOT.into(), rev, gen: 1, state, limits: CustomerLimits::default(), invite: Some("0c".repeat(8)) });
    let ops = [
        bot(BotState::On),
        bot(BotState::Paused),
        bot(BotState::Ended),
        Op::InviteSet(InviteSet { invite: "0c".repeat(8), bot: BOT.into(), code: "0d".repeat(32), until: 5, second_vote: true, limits: CustomerLimits::default() }),
        Op::InviteEnd(InviteEnd { invite: "0c".repeat(8) }),
        set(1, CustomerState::Active),
        set(2, CustomerState::Blocked),
        set(2, CustomerState::Ended),
        Op::ImportSet(ImportSet { import: "0e".repeat(8), bot: BOT.into(), digest: "0f".repeat(32), count: 3 }),
        Op::ImportAdmit(ImportAdmit { import: "0e".repeat(8), bot: BOT.into(), part: 0, customers: vec![Imported { customer: who.clone(), state: ImportState::Active }] }),
        Op::Reply(Reply { customer: who.clone(), gen: 1, version: "0a".repeat(32), closes: vec![], until: 5, after: vec![] }),
    ];
    for op in &ops {
        let v = serde_json::to_value(op).expect("json");
        for lang in [0, 1] {
            let title = crate::consulate::op_title(lang, &v).unwrap_or_else(|| panic!("{op:?}"));
            assert!(!title.contains("{}") && !title.contains('_'), "{title}");
        }
        let root = crate::consulate::root_of(&v);
        assert_eq!(root.is_some(), matches!(op, Op::CustomerSet(_) | Op::Reply(_)), "{op:?}");
    }
}

/// Nobody hears whether a mail arrived.
#[test]
fn a_mail_is_only_handed_over() {
    let mut r = reply(1, 10, "x");
    r.state = DeliveryState::Done;
    let v = view(Vec::new(), vec![r]);
    let mut st = CustomersUi { bots: Some(bots(&["Desk"])), ..CustomersUi::default() };
    let said = |st: &CustomersUi| st.talk(&st.lex(), &v).remove(0).state;
    assert_eq!(said(&st), "Sent");
    if let Some(b) = st.bots.as_mut() {
        b.bots[0].provider = "email".into();
    }
    assert_eq!(said(&st), "Handed to the mail server");
}

/// The address the members gave is who a mail contact is, until the bridge
/// tells more.
#[test]
fn a_mail_contact_goes_by_the_address() {
    let st = CustomersUi { bots: Some(bots(&["Desk"])), ..CustomersUi::default() };
    let mut c = CustomerItem { external: None, address: Some("ann@example.org".into()), ..customer(1, "") };
    let row = st.row(&st.lex(), &c, 0);
    assert_eq!((row.name.as_str(), row.under.as_str(), row.outside), ("ann@example.org", "Desk", false));
    c.external = Some(Outside { name: Some("Ann".into()), ..outside(None) });
    let row = st.row(&st.lex(), &c, 0);
    assert_eq!((row.name.as_str(), row.under.as_str(), row.outside), ("Ann", "ann@example.org · Desk", true));
}

/// A colleague is who the voted list says until they write.
#[test]
fn a_listed_colleague_goes_by_the_name_on_the_list() {
    let st = CustomersUi { bots: Some(bots(&["Desk"])), ..CustomersUi::default() };
    let c = CustomerItem { external: None, listed_name: Some("Ann Example".into()), ..customer(1, "") };
    let row = st.row(&st.lex(), &c, 0);
    assert_eq!((row.name.as_str(), row.under.as_str(), row.outside), ("Ann Example", "Desk", false));
}

/// The same may go out twice in other words: a voter is told of the others.
#[test]
fn a_reply_names_what_else_goes_to_its_customer() {
    use crate::customers::others;
    let l = Lexicon::en();
    let mut rs = vec![reply(1, 10, "a"), reply(2, 20, "b"), reply(3, 30, "c"), reply(4, 40, "d"), reply(5, 50, "e")];
    (rs[0].decided, rs[0].card) = (false, Some(7));
    rs[1].state = DeliveryState::Done;
    rs[2].state = DeliveryState::Done;
    rs[3].state = DeliveryState::Cancelled;
    rs[4].decided = false;
    let v = view(Vec::new(), rs);
    let last = crate::labels::stamp_label(30);
    assert_eq!(others(&l, &v, ""), format!("Other messages to this customer: 1 open, 2 sent, the last one written {last}"));
    assert_eq!(others(&l, &v, "r1"), format!("Other messages to this customer: 2 sent, the last one written {last}"));
    assert_eq!(others(&l, &view(Vec::new(), vec![reply(6, 1, "f")]), ""), "Other messages to this customer: 1 under way");
    assert_eq!(others(&l, &view(Vec::new(), vec![reply(6, 1, "f")]), "r6"), "");
}

/// Members decide on the list; its parts the seats sign alone, and a no still
/// ends one.
#[test]
fn a_part_of_a_list_asks_nobody_for_a_yes() {
    use molt_core::consulate::bots::{ImportAdmit, ImportSet, ImportState, Imported};
    use molt_core::consulate::ConsulateOp as Op;
    let who = customer(1, "").customer;
    let of = |op: Op| {
        let mut p = super::channels::view_of(1, "x", molt_core::ProposalState::Proposed);
        (p.surface, p.payload) = (molt_core::Surface::Consulate, serde_json::to_value(op).expect("json"));
        crate::surfaces::proposal_row(0, &p).blocked == "The seats sign by themselves"
    };
    assert!(of(Op::ImportAdmit(ImportAdmit { import: "0e".repeat(8), bot: BOT.into(), part: 0, customers: vec![Imported { customer: who, state: ImportState::Active }] })));
    assert!(!of(Op::ImportSet(ImportSet { import: "0e".repeat(8), bot: BOT.into(), digest: "0f".repeat(32), count: 3 })));
}
