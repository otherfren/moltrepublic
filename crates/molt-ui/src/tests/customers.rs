// SPDX-License-Identifier: GPL-3.0-or-later
//! The customers' list and conversation, without a window.

use std::collections::BTreeMap;

use molt_core::check::{CheckState, Checked};
use molt_core::consulate::bots::{BotState, Closes, CustomerLimits, CustomerState};
use molt_core::consulate::desk::{BotView, BotsView, CustomerItem, CustomerView, EventContent, EventView, NoteView, Outside, ReplyView, SeatsHave};
use molt_core::consulate::door::Stop;
use molt_core::ext_store::bots::{DeliveryState, PartResult};
use molt_core::ext_store::ExtText;

use crate::customers::{conversation, CustomersUi, Empty, Question, Views};
use crate::i18n::Lexicon;

pub(super) const BOT: &str = "00000000000000b1";

pub(super) fn outside(text: Option<&str>) -> Outside {
    Outside { untrusted: true, text: text.map(Into::into), ..Outside::default() }
}

pub(super) fn customer(n: u64, name: &str) -> CustomerItem {
    CustomerItem {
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
    };
    BotsView { synced: true, bots: names.iter().enumerate().map(bot).collect(), invites: Vec::new() }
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
    assert_eq!(of(r.clone()), ("1 of 2 parts sent".into(), vec!["Answers 1".to_string(), "Part 2 refused: too big for it".into()]));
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
