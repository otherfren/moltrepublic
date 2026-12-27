// SPDX-License-Identifier: GPL-3.0-or-later
//! Diplomacy's view model: no window.

use molt_core::check::Checked;
use molt_core::diplomacy::*;
use molt_core::ext_store::ExtText;
use molt_core::{ProposalState, ProposalView, Surface};
use serde_json::Value;

use crate::diplomacy::*;
use crate::i18n::Lexicon;
use crate::surfaces::{proposal_row, ProposalRowData};

pub(super) const PEER: &str = "aaaaaaaaaaaaaaaa";
pub(super) const OTHER: &str = "bbbbbbbbbbbbbbbb";

pub(super) fn hex(n: u32) -> String {
    format!("{n:064x}")
}

pub(super) fn value(op: DiplomacyOp) -> Value {
    let v = serde_json::to_value(op).expect("json");
    if let Err(e) = check(&v) {
        panic!("fixture: {e}");
    }
    v
}

pub(super) fn contact_op(peer: &str, rev: u32, pk: u32, name: &str) -> Value {
    value(DiplomacyOp::Contact(Contact {
        peer: peer.to_string(),
        rev,
        pk: hex(pk),
        name: name.to_string(),
        nonce: hex(9),
        relays: vec!["wss://relay.example".to_string()],
    }))
}

pub(super) fn message_op(id: u32, reply_to: Option<u32>) -> Value {
    value(DiplomacyOp::Message(Message {
        id: hex(id),
        peer: PEER.to_string(),
        reply_to: reply_to.map(hex),
        version: hex(100 + id),
        epoch: 0,
    }))
}

pub(super) fn key_init(gen: u32, reason: KeyReason) -> Value {
    value(DiplomacyOp::KeyInit(KeyInit { gen, reason }))
}

pub(super) fn outside(name: &str) -> Outside {
    Outside { untrusted: true, name: name.to_string(), desc: "we trade".to_string() }
}

pub(super) fn contact(peer: &str, name: &str, state: ContactState) -> ContactView {
    ContactView {
        peer: peer.to_string(),
        name: name.to_string(),
        state,
        checked: molt_core::diplomacy::StateCheck::Done,
        talk: None,
        fingerprint: fingerprint(&hex(2)),
        new_fingerprints: Vec::new(),
        knows_old_key: false,
        our_fingerprint: None,
        takes_files: false,
        mode_said: None,
        logo: false,
        limit: Some(LIMIT_DEFAULT),
        limit_ours: None,
        limit_theirs: None,
        relays: vec!["wss://relay.example".to_string()],
        rev: 1,
        cards: vec![CardRelays { fingerprint: fingerprint(&hex(2)), common: vec!["wss://relay.example".to_string()], others: OtherRelays::default() }],
        vote: None,
        external: Some(outside(name)),
        precheck: Checked::default(),
    }
}

pub(super) fn draft(id: &str, name: &str) -> DraftView {
    DraftView {
        draft: id.to_string(),
        imported: true,
        fingerprint: fingerprint(&hex(3)),
        our_fingerprint: None,
        common: vec!["wss://relay.example".to_string()],
        others: OtherRelays::default(),
        vote: None,
        external: outside(name),
        precheck: Checked::default(),
    }
}

pub(super) fn book(contacts: Vec<ContactView>, drafts: Vec<DraftView>) -> ContactsView {
    ContactsView { mode: ModeValue::On, key: Some(hex(1)), own_fingerprint: Some(fingerprint(&hex(1))), old_fingerprint: None, key_trouble: None, key_shares: None, key_run: None, waits: vec![], synced: true, card: true, logo: false, logo_unfit: false, logo_waits: None, links: 0, drafts, contacts }
}

/// A message of the partner's.
pub(super) fn inbound(n: u32, text: &str) -> MessageView {
    MessageView {
        id: hex(n),
        peer: PEER.to_string(),
        state: MessageState::Received,
        at: 1_700_000_000,
        by: None,
        reply_to: None,
        answered: false,
        other_reply: false,
        unconfirmed_since: None,
        waits: vec![],
        text: None,
        json: None,
        files: vec![],
        external: Some(OutsideText { untrusted: true, text: Some(ExtText(text.to_string())), json: None }),
        precheck: Checked::default(),
    }
}

pub(super) fn ours(n: u32, state: MessageState, text: &str) -> MessageView {
    MessageView { state, by: Some("carol".into()), text: Some(ExtText(text.to_string())), external: None, ..inbound(n, "") }
}

pub(super) fn page(rows: Vec<MessageView>, page: usize, pages: usize) -> MessagesView {
    MessagesView { mode: ModeValue::On, synced: true, total: 120, page, pages, rows }
}

pub(super) fn vote(id: u64, payload: Value) -> ProposalView {
    serde_json::from_value(serde_json::json!({
        "id": id, "surface": "diplomacy", "state": "proposed", "approvals": 1, "threshold": 2, "payload": payload,
    }))
    .expect("vote")
}

pub(super) fn facts(contacts: Vec<ContactView>, drafts: Vec<DraftView>, group: Vec<Value>) -> Facts {
    Facts {
        mode: Some(ModeValue::On),
        book: Some(book(contacts, drafts)),
        group: group.into_iter().zip(50..).map(|(v, id)| (id, v)).collect(),
        ..Facts::default()
    }
}

fn dressed(lang: i32, p: &ProposalView, f: &Facts) -> ProposalRowData {
    let mut row = proposal_row(lang, p);
    dress(lang, &mut row, p, f);
    row
}

fn state(f: Facts) -> DiplomacyUi {
    DiplomacyUi {
        facts: f,
        seats: Seats { m: 2, all: vec![("alice".into(), true), ("bob".into(), false), ("carol".into(), false)] },
        view: "inbox".into(),
        ..DiplomacyUi::default()
    }
}

/// D12: the number is computed here from the key in the card, whatever the
/// proposer typed or a draft says.
#[test]
fn a_contact_card_shows_the_fingerprint_this_seat_computed() {
    let f = facts(vec![], vec![draft("d", "Harbour")], vec![]);
    let row = dressed(0, &vote(5, contact_op(PEER, 1, 3, "Our port")), &f);
    assert_eq!(row.dip.fingerprint, fingerprint(&hex(3)));
    assert_eq!(row.dip.claims, "Calls itself Harbour\nwe trade");
    assert_eq!((row.text.as_str(), row.blocked.as_str(), row.notes_bad), ("Contact Our port", "", false));

    // a key nobody here has met
    let row = dressed(0, &vote(5, contact_op(PEER, 1, 4, "Harbour")), &f);
    assert_eq!(row.dip.fingerprint, fingerprint(&hex(4)));
    assert_eq!(row.dip.claims, "");
    assert!(row.notes_bad && row.notes.starts_with("This seat knows no partner with this key"), "{}", row.notes);
}

#[test]
fn a_new_key_of_a_known_partner_warns() {
    let mut known = contact(PEER, "Harbour", ContactState::VerifyAgain);
    known.new_fingerprints = vec![fingerprint(&hex(3))];
    let f = facts(vec![known], vec![], vec![contact_op(PEER, 1, 2, "Harbour")]);
    let row = dressed(0, &vote(5, contact_op(PEER, 2, 3, "Harbour")), &f);
    assert!(row.notes_bad && row.notes.starts_with("New key of a known partner"), "{}", row.notes);
    assert_eq!(row.dip.claims, "Calls itself Harbour\nwe trade");
    let row = dressed(0, &vote(5, contact_op(PEER, 2, 2, "Harbour")), &f);
    assert!(!row.notes_bad, "other relays only");
}

/// The card shows the one number voted on, and that it was not the only one.
#[test]
fn a_new_key_among_several_says_so() {
    let mut known = contact(PEER, "Harbour", ContactState::VerifyAgain);
    known.new_fingerprints = [3, 4, 5].map(|n| fingerprint(&hex(n))).to_vec();
    let mut f = facts(vec![known], vec![], vec![contact_op(PEER, 1, 2, "Harbour")]);
    for (lang, note) in [
        (0, "Other new numbers: 2 - approve only the one the partner reads out"),
        (1, "Weitere neue Nummern: 2 - nur der zustimmen, die der Partner vorliest"),
    ] {
        let row = dressed(lang, &vote(5, contact_op(PEER, 2, 4, "Harbour")), &f);
        assert_eq!(row.dip.fingerprint, fingerprint(&hex(4)));
        assert!(row.notes_bad && row.notes.lines().any(|l| l == note), "{}", row.notes);
        let row = dressed(lang, &vote(5, contact_op(PEER, 2, 2, "Harbour")), &f);
        assert!(!row.notes.contains(note), "no new key is voted on");
    }
    if let Some(b) = f.book.as_mut() {
        b.contacts[0].new_fingerprints.truncate(1);
    }
    let row = dressed(0, &vote(5, contact_op(PEER, 2, 3, "Harbour")), &f);
    assert!(!row.notes.contains("Other new numbers"), "{}", row.notes);
}

/// A card without its text would be a vote on nothing.
#[test]
fn a_message_card_shows_the_voted_text_or_takes_no_approval() {
    let mut f = facts(vec![contact(PEER, "Harbour", ContactState::Active)], vec![], vec![contact_op(PEER, 1, 2, "Harbour")]);
    let p = vote(7, message_op(1, Some(8)));
    let row = dressed(0, &p, &f);
    assert_eq!((row.text.as_str(), row.blocked.as_str()), ("Reply to Harbour", "Text not here yet"));
    assert_eq!(row.request, "", "in no list before it is decided");
    let cancel = vote(8, value(DiplomacyOp::Cancel(CancelMessage { id: hex(1) })));
    assert_eq!(dressed(0, &cancel, &f).request, hex(1));
    f.said.insert(7, crate::diplomacy::Said { text: "yes".into(), json: "{}".into(), original: "may we?".into(), ..Default::default() });
    let row = dressed(0, &p, &f);
    assert_eq!((row.dip.text.as_str(), row.dip.json.as_str(), row.dip.original.as_str()), ("yes", "{}", "may we?"));
    assert_eq!(row.blocked, "");
}

/// What is signed and sent holds more than the card can show.
#[test]
fn a_message_card_says_when_characters_are_not_shown() {
    use crate::diplomacy::Said;
    let mut json = ours(1, MessageState::Proposed, "yes");
    json.json = Some(ExtText("{\"a\":\"b\u{200b}\"}".into()));
    let (yes, asked) = (ours(1, MessageState::Proposed, "y\u{202e}es"), inbound(8, "may\u{feff} we?"));
    let clean = ours(1, MessageState::Proposed, "one\n\ttwo äß 🙂");
    let p = vote(7, message_op(1, Some(8)));
    for (m, answered, want) in [
        (&yes, None, (true, false)),
        (&json, None, (true, false)),
        (&clean, Some(&asked), (false, true)),
        (&clean, Some(&clean), (false, false)),
    ] {
        let mut f = facts(vec![], vec![], vec![contact_op(PEER, 1, 2, "Harbour")]);
        f.said.insert(7, Said::of(&crate::i18n::Lexicon::en(), m, answered));
        let row = dressed(0, &p, &f);
        assert_eq!((row.dip.hidden, row.dip.outside_hidden), want, "{m:?}");
    }
}

#[test]
fn a_profile_card_says_when_characters_are_not_shown() {
    let f = facts(vec![], vec![], vec![]);
    for (desc, want) in [("we lo\u{200b}ad", true), ("we load\r\nand sail", false)] {
        let p = vote(8, value(DiplomacyOp::Profile(Profile { rev: 1, name: "Port".into(), desc: desc.into(), logo: false })));
        assert_eq!(dressed(0, &p, &f).dip.hidden, want, "{desc:?}");
    }
}

#[test]
fn a_second_reply_is_warned_about() {
    let mut f = facts(vec![], vec![], vec![contact_op(PEER, 1, 2, "Harbour")]);
    for (other_reply, want) in [(true, "Eine andere Antwort ist schon angenommen"), (false, "")] {
        let m = MessageView { other_reply, ..ours(2, MessageState::Proposed, "yes") };
        f.said.insert(7, crate::diplomacy::Said::of(&crate::i18n::Lexicon::en(), &m, None));
        let row = dressed(1, &vote(7, message_op(2, Some(8))), &f);
        assert_eq!((row.notes.as_str(), row.notes_bad), (want, other_reply));
    }
}

#[test]
fn every_vote_has_a_title_in_both_languages() {
    let group = vec![(1, contact_op(PEER, 1, 2, "Harbour")), (2, message_op(1, None))];
    let mode = |v| value(DiplomacyOp::Mode(Mode { rev: 2, value: v, off_rev: u32::from(v == ModeValue::Off) * 2 }));
    let all = [
        key_init(1, KeyReason::First),
        key_init(2, KeyReason::Planned),
        key_init(2, KeyReason::Compromise),
        value(DiplomacyOp::Profile(Profile { rev: 1, name: "a".into(), desc: "b".into(), logo: false })),
        mode(ModeValue::On),
        mode(ModeValue::Paused),
        mode(ModeValue::Off),
        contact_op(OTHER, 1, 4, "Mill"),
        value(DiplomacyOp::Limit(Limit { peer: PEER.into(), rev: 1, bytes: 2_000_000, was: LIMIT_DEFAULT, saw: 0 })),
        message_op(3, None),
        message_op(3, Some(4)),
        value(DiplomacyOp::Cancel(CancelMessage { id: hex(1) })),
        value(DiplomacyOp::Separate(Separate { peer: PEER.into(), history: History::Keep })),
        value(DiplomacyOp::Purge(Purge { peer: PEER.into() })),
    ];
    let mut seen = std::collections::BTreeSet::new();
    for v in &all {
        let (en, de) = (op_title(0, v, &group).expect("en"), op_title(1, v, &group).expect("de"));
        assert!(!en.contains("{}") && !de.contains("{}"), "{en} {de}");
        assert!(seen.insert(en.clone()), "{en} twice");
        if check(v).is_ok_and(|op| !matches!(op, DiplomacyOp::Contact(_) | DiplomacyOp::KeySet(_))) {
            assert_ne!(en, de);
        }
    }
    assert!(seen.contains("Take back the message to Harbour"), "{seen:?}");
    assert_eq!(op_title(0, &serde_json::json!({"op": "set_name", "value": "a"}), &group), None);
    let notes = |v| op_notes(0, v, &group);
    assert_eq!(notes(&all[5]), ("Paused - no message goes out\nPartners are told".to_string(), false));
    assert_eq!(notes(&all[6]), ("Undelivered messages are cancelled\nPartners are told".to_string(), true));
}

/// What the vote changes, not only what it leaves.
#[test]
fn a_contact_vote_names_what_it_changes() {
    let (one, two, three) = ("wss://one.example", "wss://two.example", "wss://three.example");
    let op = |rev, pk, name: &str, relays: &[&str]| {
        let mut v = contact_op(PEER, rev, pk, name);
        v["relays"] = serde_json::json!(relays);
        v
    };
    let group = vec![(1, op(1, 2, "Harbour", &[one, two]))];
    let notes = |lang, v: &Value| op_notes(lang, v, &group);
    assert_eq!(notes(0, &op(2, 2, "Tower", &[one, two])), ("Name: Harbour → Tower".to_string(), false));
    let moved = op(2, 2, "Harbour", &[two, three]);
    assert_eq!(notes(0, &moved), (format!("Relay added: {three}\nRelay removed: {one}"), false));
    assert_eq!(notes(1, &moved), (format!("Relay hinzugefügt: {three}\nRelay entfernt: {one}"), false));
    let (key, bad) = notes(0, &op(2, 3, "Harbour", &[two]));
    assert!(bad && key.ends_with(&format!("\nRelay removed: {one}\nRelays: {two}")), "{key}");
    assert_eq!(op_notes(0, &op(1, 2, "Harbour", &[one, two]), &[]), (format!("Relays: {one}, {two}"), false));
    // only their order
    assert_eq!(notes(0, &op(2, 2, "Harbour", &[two, one])), (format!("Relays: {two}, {one}"), false));
}

/// The Consulate's switch has the same payload.
#[test]
fn a_switch_vote_names_its_own_surface() {
    use crate::surfaces::title_on;
    let on = value(DiplomacyOp::Mode(Mode { rev: 3, value: ModeValue::On, off_rev: 2 }));
    assert_eq!(title_on(0, "diplomacy", &on), "Diplomacy: switch on");
    assert_eq!(title_on(0, "consulate", &on), "Consulate: switch on");
    assert_eq!(proposal_row(1, &vote(5, on)).text, "Diplomatie: einschalten");
    assert_eq!(title_on(0, "organization", &serde_json::json!({"op": "set_name"})), "Rename");
}

#[test]
fn a_moot_vote_says_why_in_german() {
    let mut p = vote(5, contact_op(PEER, 1, 3, "a"));
    p.surface = Surface::Diplomacy;
    p.moot = Some(DiplomacyRefusal::Void(VoidReason::KeyTaken).to_string());
    assert_eq!(proposal_row(1, &p).blocked_tip, "Schlüssel schon vergeben");
    assert_eq!(proposal_row(0, &p).blocked_tip, p.moot.clone().unwrap_or_default());
}

#[test]
fn a_message_says_how_it_stands() {
    let mut st = state(facts(vec![contact(PEER, "Harbour", ContactState::Active)], vec![], vec![contact_op(PEER, 1, 2, "Harbour")]));
    let now = 1_700_200_000;
    let r = st.row(&ours(1, MessageState::Signing, "a"), now);
    assert_eq!((r.state.as_str(), r.tone, r.partner.as_str()), ("Waiting for signers - 1 online, 2 needed", 1, "Harbour"));
    let mut stand = |s, checked| {
        let c = &mut st.facts.book.as_mut().expect("book").contacts[0];
        (c.state, c.checked) = (s, checked);
        [MessageState::Settling, MessageState::Signing, MessageState::Held].map(|state| {
            let r = st.row(&ours(1, state, "a"), now);
            (r.state.to_string(), r.tone)
        })
    };
    for r in stand(ContactState::Relink, StateCheck::Done) {
        assert_eq!((r.0.as_str(), r.1), ("Cannot be sent - connect anew", 4));
    }
    for r in stand(ContactState::Relink, StateCheck::Running) {
        assert_eq!((r.0.as_str(), r.1), ("Connection is being checked", 1));
    }
    for lost in [ContactState::Relink, ContactState::WaitingPartner] {
        for r in stand(lost, StateCheck::Unknown) {
            assert_eq!((r.0.as_str(), r.1), ("Connection uncertain", 1));
        }
    }
    assert!(stand(ContactState::Active, StateCheck::Running).iter().all(|r| r.1 != 4), "it goes out later");
    let row = |m: &MessageView| st.row(m, now);
    let mut sent = ours(1, MessageState::Sending, "a");
    sent.unconfirmed_since = Some(now - 60);
    assert_eq!(row(&sent).state.as_str(), "Sending", "a receipt takes a while");
    sent.unconfirmed_since = Some(now - 90_000);
    assert!(row(&sent).state.starts_with("Unconfirmed since 20"), "{}", row(&sent).state);
    let r = row(&inbound(2, "one\u{202E}\n two"));
    assert_eq!((r.text.as_str(), r.outgoing), ("one two", false));
}

#[test]
fn every_wait_reads_in_both_languages() {
    use WaitReason as W;
    let mut seen = std::collections::BTreeSet::new();
    for lang in [0, 1] {
        for why in [W::Heads, W::Store, W::Behind, W::Fork, W::Relay, W::KeyFinal, W::KeyStart] {
            let mut f = facts(vec![], vec![], vec![]);
            if let Some(b) = f.book.as_mut() {
                b.waits = vec![WaitView { why, seats: vec![], secs: None }];
            }
            let mut st = state(f);
            st.lang = lang;
            let (all, key) = (st.waits(), st.key_waits());
            let line = all.iter().chain(&key).next().expect("a line").clone();
            assert_eq!((all.len() + key.len(), key.len() == 1), (1, matches!(why, W::KeyFinal | W::KeyStart)), "{line}");
            assert!(!line.contains(['{', '\u{2014}']) && line.len() > 8 && seen.insert(line.clone()), "{line}");
        }
    }
}

/// One seat of one can never sign: the DAO key needs two.
#[test]
fn signing_needs_two_seats_even_where_one_decides() {
    let mut st = state(facts(vec![], vec![], vec![]));
    st.seats = Seats { m: 1, all: vec![("alice".into(), true), ("bob".into(), true)] };
    assert_eq!(st.row(&ours(1, MessageState::Signing, "a"), 0).state.as_str(), "Waiting for signers - 2 online, 2 needed");
}

#[test]
fn only_what_can_still_be_stopped_is_taken_back() {
    use MessageState as S;
    for (s, can) in [
        (S::Received, false), (S::Proposed, false), (S::Settling, true), (S::Signing, true), (S::Sending, true),
        (S::Held, true), (S::Delivered, false), (S::Cancelled, false),
    ] {
        let mut st = state(facts(vec![], vec![], vec![]));
        st.spots[INBOX].item = Some(ours(1, s, "a"));
        assert_eq!(st.can_cancel(), can, "{s:?}");
        st.facts.open.push(value(DiplomacyOp::Cancel(CancelMessage { id: hex(1) })));
        assert!(!st.can_cancel(), "the vote is open");
    }
}

#[test]
fn a_contact_offers_what_its_state_allows() {
    use ContactState as C;
    let chosen = |c: ContactView, group: Vec<Value>| {
        let mut st = state(facts(vec![c], vec![], group));
        st.chosen = PEER.into();
        st.chosen().expect("chosen")
    };
    for (s, write, verify, end) in [
        (C::Settling, false, false, true),
        (C::WaitingPartner, false, false, true),
        (C::Active, true, false, true),
        (C::VerifyAgain, false, true, true),
        (C::Relink, false, false, true),
        (C::EndedByPartner, false, false, true),
        (C::Separated, false, false, false),
    ] {
        let c = chosen(contact(PEER, "a", s), vec![]);
        assert_eq!((c.can_write, c.can_verify, c.can_end, c.can_purge), (write, verify, end, false), "{s:?}");
    }
    let ended = |history| value(DiplomacyOp::Separate(Separate { peer: PEER.into(), history }));
    let gone = || contact(PEER, "a", C::Separated);
    assert!(chosen(gone(), vec![ended(History::Keep)]).can_purge);
    assert!(!chosen(gone(), vec![ended(History::Delete)]).can_purge);
    let purge = value(DiplomacyOp::Purge(Purge { peer: PEER.into() }));
    assert!(!chosen(gone(), vec![ended(History::Keep), purge]).can_purge);
}

#[test]
fn a_contact_lists_every_fingerprint_and_both_votes_on_the_limit() {
    let mut c = contact(PEER, "Harbour", ContactState::VerifyAgain);
    c.new_fingerprints = vec!["1 2".into()];
    (c.limit_ours, c.limit_theirs) = (Some(2_000_000), Some(1_500_000));
    c.external = Some(outside("Mill"));
    let mut st = state(facts(vec![c], vec![], vec![]));
    st.chosen = PEER.into();
    let c = st.chosen().expect("chosen");
    assert_eq!(c.prints.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["Number of its previous key", "Number of its new key"]);
    assert_eq!(c.limit_notes, ["We proposed 2 MB", "Harbour proposes a limit of 1.5 MB"]);
    assert_eq!((c.limit.as_str(), c.claims.as_str()), ("5 MB", "Now calls itself Mill\nwe trade"));
}

/// Only a word: what can be done with the contact stays.
#[test]
fn a_partner_that_says_it_is_paused_or_off_is_shown_so() {
    use molt_core::diplomacy::ModeValue;
    let with = |said| {
        let mut st = state(facts(vec![ContactView { mode_said: said, ..contact(PEER, "Harbour", ContactState::Active) }], vec![], vec![]));
        st.chosen = PEER.into();
        st.chosen().expect("chosen")
    };
    let none = with(None);
    assert!(none.notes.is_empty());
    for (said, note) in [(ModeValue::Paused, "Paused, by its own word"), (ModeValue::Off, "Switched off, by its own word")] {
        let c = with(Some(said));
        assert_eq!(c.notes, [note]);
        assert_eq!((c.can_write, c.can_limit, c.can_end), (none.can_write, none.can_limit, none.can_end));
        assert!(c.can_write);
    }
}

#[test]
fn an_ended_contact_shows_no_limit() {
    let mut c = contact(PEER, "Harbour", ContactState::EndedByPartner);
    c.limit = None;
    let mut st = state(facts(vec![c], vec![], vec![]));
    st.chosen = PEER.into();
    assert_eq!(st.chosen().expect("chosen").limit, "");
}

#[test]
fn a_partners_words_say_when_characters_are_not_shown() {
    for (desc, want) in [("we tr\u{200b}ade", true), ("we trade\r\n", false)] {
        let (mut c, mut d) = (contact(PEER, "Harbour", ContactState::Active), draft("d", "Tower"));
        d.external.desc = desc.into();
        c.external = Some(d.external.clone());
        let mut st = state(facts(vec![c], vec![d], vec![]));
        for chosen in [PEER, "d"] {
            st.chosen = chosen.into();
            assert_eq!(st.chosen().expect("chosen").claims_hidden, want, "{chosen} {desc:?}");
        }
        let card = dressed(0, &vote(5, contact_op(OTHER, 1, 3, "Tower")), &st.facts);
        assert_eq!((card.dip.claims.as_str(), card.dip.outside_hidden), ("Calls itself Tower\nwe trade", want));
    }
}

#[test]
fn a_draft_without_a_common_relay_is_no_proposal() {
    let mut d = draft("d", "Harbour");
    d.common.clear();
    let mut st = state(facts(vec![], vec![d], vec![]));
    st.chosen = "d".into();
    let c = st.chosen().expect("chosen");
    assert!(c.no_relay && !c.can_verify && c.row.draft);
}

#[test]
fn the_key_says_whom_it_waits_for() {
    let mut f = facts(vec![], vec![], vec![]);
    if let Some(b) = f.book.as_mut() {
        b.key = None;
    }
    let mut st = state(f);
    let k = st.key();
    assert_eq!((k.line.as_str(), k.create, k.running), ("No key yet", Some(KeyReason::First), false));
    st.facts.open.push(key_init(1, KeyReason::First));
    assert_eq!(st.key().create, None, "the vote is open");
    st.facts.open.clear();
    st.facts.group.push((9, key_init(1, KeyReason::First)));
    let k = st.key();
    assert_eq!((k.line.as_str(), k.create), ("Key being created - missing: bob, carol", None), "offline");
    assert!(k.running && !k.can_renew);
    if let Some(b) = st.facts.book.as_mut() {
        b.key_trouble = Some(KeyTrouble::NoRoom);
    }
    assert_eq!(st.key().trouble, "Old unfinished keys take all the room");
}

/// A key vote is decided and this is how far its key is.
pub(super) fn making(run: KeyRunView) -> Facts {
    let mut f = facts(vec![], vec![], vec![key_init(1, KeyReason::First)]);
    if let Some(b) = f.book.as_mut() {
        (b.key, b.key_run) = (None, Some(run));
    }
    f
}

pub(super) fn run(joined: &[&str], attested: &[&str], failed: Option<(KeyRunFault, &[&str])>, stuck: bool) -> KeyRunView {
    let names = |n: &[&str]| n.iter().map(|n| n.to_string()).collect();
    let failed = failed.map(|(why, seats)| KeyRunFailure { why, seats: names(seats) });
    KeyRunView { gen: 1, joined: names(joined), attested: names(attested), vote: None, failed, stuck }
}

#[test]
fn the_key_run_names_who_is_missing_and_who_was_at_fault() {
    use KeyRunFault as K;
    let bad = Some((K::BadShare, &["bob"][..]));
    for (r, line, fault, again) in [
        (run(&["alice"], &[], None, false), "Key being created - missing: bob, carol", "", false),
        (run(&["alice", "bob", "carol"], &["carol"], None, false), "Key being created - not confirmed by: alice, bob", "", false),
        (run(&["alice", "bob", "carol"], &["alice", "bob", "carol"], None, false), "Key being created", "", false),
        (run(&[], &[], None, false), "Key being created", "", false),
        (run(&[], &[], bad, false), "Key being created", "Last attempt failed, another follows: invalid share - bob", false),
        (run(&["alice"], &[], bad, false), "Key being created - missing: bob, carol", "Last attempt failed: invalid share - bob", false),
        (run(&[], &[], bad, true), "Key not created", "Last attempt failed: invalid share - bob", true),
        (run(&[], &[], None, true), "Key not created", "", true),
        (run(&[], &[], Some((K::TooLarge, &[])), true), "Key not created", "Last attempt failed: too many seats for one key", false),
    ] {
        let mut st = state(making(r.clone()));
        let k = st.key();
        assert_eq!((k.line.as_str(), k.fault.as_str(), k.create.is_some()), (line, fault, again), "{r:?}");
        assert!(k.running);
        // what this seat has to end first is no matter for a vote
        if let Some(b) = st.facts.book.as_mut() {
            b.key_trouble = Some(KeyTrouble::NoRoom);
        }
        let k = st.key();
        assert_eq!((k.fault.as_str(), k.create), (fault, None));
    }
    let mut full = making(run(&[], &[], Some((K::NoRoom, &[])), true));
    if let Some(b) = full.book.as_mut() {
        b.key_trouble = Some(KeyTrouble::NoRoom);
    }
    assert_eq!(state(full).key().fault, "", "said once");
    let mut old = run(&["alice"], &[], bad, true);
    old.gen = 7;
    assert_eq!(state(making(old)).key().line, "Key being created - missing: bob, carol", "another vote's");
}

pub(super) fn key_set() -> Value {
    value(DiplomacyOp::KeySet(DaoKeySet { gen: 1, init: 1, run: hex(1), transcript: hex(2), dao: vec![hex(3), hex(4)], attest: vec!["ab".repeat(64)] }))
}

pub(super) const LOSS: [[&str; 2]; 2] = [
    ["This seat's share of the DAO key is lost - a new key needs every seat", "Signing ends at once - every partner must be connected anew"],
    ["Der Anteil dieses Sitzes am DAO-Schlüssel geht verloren - ein neuer Schlüssel braucht alle Sitze", "Signieren endet sofort - jeder Partner muss neu verbunden werden"],
];

/// D: a lost seat costs a share of the key, where there is one.
#[test]
fn a_restore_vote_says_what_it_costs_the_dao_key() {
    let note = |lang: i32, group: Vec<Value>, rule, op: &str, sole_files| {
        let mut p = vote(5, serde_json::json!({ "op": op, "member": "bob" }));
        (p.surface, p.sole_files) = (Surface::Organization, sole_files);
        let mut row = proposal_row(lang, &p);
        warn_restore(&mut row, &p, &facts(vec![], vec![], group).loss(lang, rule));
        (row.notes, row.notes_bad)
    };
    let quiet = (String::new(), false);
    for (lang, [lost, all]) in [0, 1].into_iter().zip(LOSS) {
        assert_eq!(note(lang, vec![key_set()], (2, 3), "restore_member", 0), (lost.to_string(), true));
        for rule in [(3, 3), (1, 2)] {
            assert_eq!(note(lang, vec![key_set()], rule, "restore_member", 0), (format!("{lost}\n{all}"), true));
        }
        assert_eq!(note(lang, vec![], (3, 3), "restore_member", 0), quiet, "no key");
        assert_eq!(note(lang, vec![key_set()], (3, 3), "set_name", 0), quiet);
        let given_up = vec![key_set(), key_init(2, KeyReason::Compromise)];
        assert_eq!(note(lang, given_up, (3, 3), "restore_member", 0), quiet);
    }
    let both = note(0, vec![key_set()], (2, 3), "restore_member", 1).0;
    assert_eq!(both, format!("{}\n1 persistent file only on bob", LOSS[0][0]));
}

#[test]
fn each_seat_shows_its_step() {
    let steps = |r: KeyRunView| -> Vec<(String, i32)> {
        state(making(r)).seat_rows().iter().map(|s| (s.step.to_string(), s.tone)).collect()
    };
    let s = |t: &str, n| (t.to_string(), n);
    assert_eq!(steps(run(&["alice", "bob"], &["alice"], None, false)), [s("confirmed", 3), s("joined", 2), s("missing", 1)]);
    assert_eq!(steps(run(&[], &[], None, false)), [s("", 3), s("", 1), s("", 1)], "between two attempts");
}

#[test]
fn every_reason_reads_in_both_languages() {
    use KeyRunFault as K;
    let all = [
        K::TwoFirstSteps, K::BadFirstStep, K::BadShare, K::Disagree, K::Void, K::Forgotten, K::NoRandom, K::TooLarge,
        K::TooManyRuns, K::NoRoom, K::Displaced,
    ];
    let mut seen = std::collections::BTreeSet::new();
    for lang in [0, 1] {
        for why in all {
            let mut st = state(making(run(&[], &[], Some((why, &[])), true)));
            st.lang = lang;
            let line = st.key().fault;
            let start = ["Last attempt failed: ", "Letzter Versuch gescheitert: "][usize::from(lang == 1)];
            assert!(line.strip_prefix(start).is_some_and(|w| w.len() > 8), "{line}");
            assert!(seen.insert(line), "{why:?} twice");
        }
    }
}

#[test]
fn few_known_shares_are_warned_about() {
    let shares = |own, known, needed| {
        let mut f = facts(vec![], vec![], vec![]);
        if let Some(b) = f.book.as_mut() {
            b.key_shares = Some(KeyShares { own, known, needed });
        }
        let mut st = state(f);
        st.seats.all = ["alice", "bob", "carol", "dave", "erin"].map(|n| (n.to_string(), false)).to_vec();
        st.key().shares
    };
    assert_eq!(shares(true, 5, 3), "");
    assert_eq!(shares(true, 5, 5), "", "every seat has one");
    assert_eq!(shares(true, 4, 2), "");
    assert_eq!(shares(true, 4, 3), "4 of 5 seats known to hold a share - 3 needed");
    assert_eq!(shares(true, 2, 3), "2 of 5 seats known to hold a share - 3 needed");
    assert_eq!(shares(false, 4, 2), "This seat holds no share");
    assert_eq!(shares(false, 1, 2), "This seat holds no share\n1 of 5 seats known to hold a share - 2 needed");
}

#[test]
fn a_refresh_lands_only_for_the_question_on_screen() {
    let mut st = state(facts(vec![], vec![], vec![]));
    let none = Query::default();
    let list = |n| Views { list: Some(page(vec![inbound(n, "a")], 0, 1)), ..Views::default() };
    assert_eq!(st.land(2, Some(INBOX), &none, "", list(1)), (true, false));
    assert_eq!(st.land(1, Some(INBOX), &none, "", list(2)), (false, false), "older");
    assert_eq!(st.land(3, Some(OUTBOX), &none, "", list(2)), (false, false), "another list");
    st.spots[INBOX].query.around = Some(hex(7));
    assert_eq!(st.land(4, Some(INBOX), &none, "", list(2)), (true, false));
    assert!(st.spots[INBOX].list.as_ref().is_some_and(|v| v.rows[0].id == hex(1)), "another question");
    let q = st.spots[INBOX].query.clone();
    let v = Views { list: Some(page(vec![inbound(7, "a")], 2, 3)), ..Views::default() };
    assert_eq!(st.land(5, Some(INBOX), &q, "", v), (true, true));
    assert_eq!((st.spots[INBOX].query.page, st.spots[INBOX].query.around.clone()), (2, None), "the page it found");
}

#[test]
fn a_message_without_its_text_says_so() {
    let mut st = state(facts(vec![], vec![], vec![]));
    st.spots[INBOX].selected = hex(1);
    let refused = |r| Views { item: Some(Err(molt_core::MoltError::Diplomacy(r))), ..Views::default() };
    let none = Query::default();
    st.land(1, Some(INBOX), &none, &hex(1), refused(DiplomacyRefusal::NoContent));
    assert_eq!(st.spots[INBOX].trouble, "Text not here yet");
    st.land(2, Some(INBOX), &none, &hex(1), refused(DiplomacyRefusal::Void(VoidReason::UnknownMessage)));
    assert_eq!(st.spots[INBOX].trouble, "No longer here");
}

#[test]
fn what_waits_for_finality_has_a_title() {
    use molt_core::{EffectWaiting, GatedEffect as E};
    let row = |effect, id: &str| EffectWaiting { effect, id: id.into(), height: 3 };
    let waits = waiting(&[row(E::DiplomacySend, "50"), row(E::Purse, "51"), row(E::DaoKey, "52"), row(E::DiplomacyErase, "x")]);
    assert_eq!(waits, [50, 52]);
    let f = facts(vec![], vec![], vec![contact_op(PEER, 1, 2, "Harbour"), message_op(1, None), key_init(1, KeyReason::First)]);
    assert_eq!(settling(0, &waits, &f.group), ["Contact Harbour", "Create the DAO key"]);
}

#[test]
fn a_size_reads_as_it_was_typed() {
    for (b, want) in [(5_000_000, "5 MB"), (1_500_000, "1.5 MB"), (1_234_000, "1234 KB"), (200_000, "200 KB"), (1_024, "1024 B")] {
        assert_eq!(size(b), want);
    }
}

#[test]
fn an_unknown_partner_has_a_number() {
    let f = Facts::default();
    assert_eq!(f.name_of(PEER), "#aaaaaaaa");
    assert_eq!(contact_word(&Lexicon::de(), ContactState::EndedByPartner).0, "Vom Partner beendet");
    assert_eq!(vote(1, message_op(1, None)).state, ProposalState::Proposed);
}

/// Each milestone as (state, note, action).
fn steps(f: &Facts) -> Vec<(i32, String, String)> {
    state(f.clone()).steps().iter().map(|s| (s.state, s.note.to_string(), s.act.to_string())).collect()
}

fn no_key() -> Facts {
    let mut f = facts(vec![], vec![], vec![]);
    if let Some(b) = f.book.as_mut() {
        (b.key, b.own_fingerprint, b.card) = (None, None, false);
    }
    f
}

fn profile_op() -> Value {
    value(DiplomacyOp::Profile(Profile { rev: 1, name: "Port".into(), desc: "b".into(), logo: false }))
}

#[test]
fn the_way_to_the_first_partner_is_derived_from_what_is_there() {
    let at = |f: &Facts, n: usize| {
        let (state, note, act) = steps(f).remove(n);
        (state, note.is_empty(), act)
    };
    let mut f = no_key();
    assert_eq!(steps(&f).iter().map(|s| s.0).collect::<Vec<_>>(), [1, 2, 2, 2]);
    assert_eq!((at(&f, 0).2.as_str(), at(&f, 1).2.as_str()), ("form:8", "form:7"));
    assert_eq!((at(&f, 2), at(&f, 3)), ((2, true, String::new()), (2, true, String::new())));
    f.open = vec![key_init(1, KeyReason::First), profile_op()];
    assert_eq!((at(&f, 0).2.as_str(), at(&f, 1).2.as_str()), ("vote", "vote"));
    f.open.clear();
    f.group = vec![(1, key_init(1, KeyReason::First)), (2, profile_op())];
    let (_, line, act) = steps(&f).remove(0);
    assert_eq!((line.as_str(), act.as_str()), ("Key being created - missing: bob, carol", "dao"));
    if let Some(b) = f.book.as_mut() {
        b.key = Some(hex(1));
    }
    f.group.push((3, key_set()));
    let all = steps(&f);
    assert_eq!(all.iter().map(|s| s.0).collect::<Vec<_>>(), [0, 0, 1, 2]);
    assert_eq!(all[2].1, "The seats sign it by themselves - 1 online, 2 needed", "no seat is named: who signed is not known");
    if let Some(b) = f.book.as_mut() {
        b.card = true;
    }
    assert_eq!(at(&f, 3), (1, false, "link".into()));
    f.mode = Some(ModeValue::Paused);
    assert_eq!(steps(&f)[3].1, "Paused - no message goes out");
    f.mode = Some(ModeValue::Off);
    assert!(steps(&f).is_empty());
    assert!(steps(&Facts::default()).is_empty(), "nothing is known yet");
}

#[test]
fn a_partner_on_the_way_is_the_next_step_and_an_active_one_ends_the_list() {
    use ContactState as C;
    let group = || vec![profile_op(), key_set()];
    let last = |f: &Facts| steps(f).pop().map(|(_, note, act)| (note, act)).unwrap_or_default();
    let mut d = draft("d1", "Lighthouse");
    let f = facts(vec![], vec![d.clone()], group());
    assert_eq!(last(&f), ("Compare the number and propose: Lighthouse".into(), "pick:d1".into()));
    d.common.clear();
    let mut f = facts(vec![], vec![d], group());
    assert_eq!(last(&f), ("Lighthouse - No common relay".into(), "pick:d1".into()));
    f.open = vec![contact_op(PEER, 1, 3, "Lighthouse")];
    assert_eq!(last(&f).1, "vote");
    for (s, note) in [(C::Settling, "Harbour - Decided - not final yet"), (C::WaitingPartner, "Harbour - Waiting for the partner's approval")] {
        assert_eq!(last(&facts(vec![contact(PEER, "Harbour", s)], vec![], group())), (note.into(), format!("pick:{PEER}")));
    }
    for s in [C::Active, C::VerifyAgain, C::Relink, C::EndedByPartner, C::Separated] {
        let mut f = facts(vec![contact(PEER, "Harbour", s)], vec![], group());
        assert!(steps(&f).is_empty(), "{s:?}");
        if let Some(b) = f.book.as_mut() {
            b.card = false;
        }
        assert_eq!(steps(&f).len(), 1, "only what is missing again");
    }
}

#[test]
fn a_typed_number_is_named_for_what_it_is() {
    let mut c = contact(PEER, "Harbour", ContactState::VerifyAgain);
    c.new_fingerprints = [3, 4].map(|n| fingerprint(&hex(n))).to_vec();
    c.our_fingerprint = Some(fingerprint(&hex(9)));
    let mut st = state(facts(vec![c], vec![draft("d1", "Mill")], vec![]));
    for (about, n, want) in [
        (PEER, 3, ("Matches the partner's key", true)),
        (PEER, 4, ("Matches the partner's key", true)),
        (PEER, 2, ("That is the number of its previous key", false)),
        (PEER, 1, ("That is our own number", false)),
        (PEER, 9, ("That is our own number", false)),
        (PEER, 7, ("Matches no number of this partner", false)),
        ("d1", 3, ("Matches the partner's key", true)),
        ("d1", 2, ("Matches no number of this partner", false)),
    ] {
        st.about = about.into();
        let (line, fits) = st.fit(&fingerprint(&hex(n)).replace(' ', "-"));
        assert_eq!((line.as_str(), fits), want, "{about} {n}");
    }
    assert_eq!(st.fit("123"), (String::new(), false), "still being typed");
}

#[test]
fn every_state_of_a_message_has_its_step() {
    use MessageState as S;
    let mut st = state(facts(vec![], vec![], vec![]));
    let mut show = |m: MessageView| {
        st.spots[INBOX].item = Some(m);
        let (stages, next, _) = st.progress();
        (stages.iter().map(|s| s.state).collect::<Vec<_>>(), next)
    };
    for (s, marks, next) in [
        (S::Proposed, vec![1, 2, 2, 2, 2], ""),
        (S::Settling, vec![0, 1, 2, 2, 2], "Goes out by itself once the decision is final"),
        (S::Signing, vec![0, 0, 1, 2, 2], "Goes on once enough seats are online"),
        (S::Sending, vec![0, 0, 0, 1, 2], "Sent again until the partner confirms it"),
        (S::Delivered, vec![0, 0, 0, 0, 0], ""),
        (S::Held, vec![0, 0, 3, 2], "Goes on once Diplomacy is resumed"),
        (S::Cancelled, vec![], "Is not sent any more"),
        (S::Received, vec![], ""),
    ] {
        assert_eq!(show(ours(1, s, "a")), (marks, next), "{s:?}");
    }
    // only a receipt makes it delivered, however long it is under way
    let mut late = ours(1, S::Sending, "a");
    late.unconfirmed_since = Some(1);
    assert_eq!(show(late).0, [0, 0, 0, 1, 2]);
    // a dead connection stops it where it stands
    for (s, marks) in [(S::Settling, vec![0, 3, 2, 2, 2]), (S::Signing, vec![0, 0, 3, 2, 2])] {
        let mut st = state(facts(vec![contact(PEER, "Harbour", ContactState::Relink)], vec![], vec![]));
        st.spots[INBOX].item = Some(ours(1, s, "a"));
        let (stages, next, _) = st.progress();
        assert_eq!((stages.iter().map(|s| s.state).collect::<Vec<_>>(), next), (marks, ""));
        assert_eq!(st.dead_end(), PEER);
    }
}

#[test]
fn the_most_urgent_reason_comes_first() {
    use WaitReason as W;
    let wait = |why| WaitView { why, seats: vec![], secs: None };
    let mut f = facts(vec![], vec![], vec![]);
    f.mode = Some(ModeValue::Paused);
    if let Some(b) = f.book.as_mut() {
        b.waits = [W::Heads, W::Behind, W::Relay].map(wait).to_vec();
    }
    let mut st = state(f);
    st.spots[INBOX].list = Some(MessagesView { synced: false, ..page(vec![], 0, 1) });
    let l = Lexicon::en();
    assert_eq!(st.hints(), [l.dp_paused, l.dp_w_relay, l.dp_w_behind, l.dp_w_heads, l.cs_unsynced]);
    // a message says only what is not said above it
    let mut m = ours(1, MessageState::Signing, "a");
    m.waits = vec![wait(W::Relay)];
    st.spots[INBOX].item = Some(m.clone());
    assert!(st.progress().2.is_empty());
    m.waits = vec![wait(W::Fork)];
    st.spots[INBOX].item = Some(m);
    assert_eq!(st.progress().2, [l.dp_w_fork]);
}

/// An end is advised only once this seat knows what the others do, and offered
/// unless that is still being found out.
#[test]
fn an_unchecked_connection_is_neither_dead_nor_ended() {
    use {ContactState as C, StateCheck as K};
    for (state_, checked, word, end, dead) in [
        (C::Relink, K::Unknown, "Connection uncertain", true, false),
        (C::Relink, K::Running, "Connection is being checked", false, false),
        (C::Relink, K::Done, "Partner does not know our new key", true, true),
        (C::WaitingPartner, K::Unknown, "Connection uncertain", true, false),
        (C::WaitingPartner, K::Running, "Waiting for the partner's approval", false, false),
        (C::WaitingPartner, K::Done, "Waiting for the partner's approval", true, false),
        (C::Active, K::Unknown, "Active", true, false),
        (C::Active, K::Done, "Active", true, false),
        (C::Separated, K::Done, "Ended by us", false, false),
    ] {
        let mut c = contact(PEER, "Harbour", state_);
        c.checked = checked;
        let mut st = state(facts(vec![c], vec![], vec![]));
        st.chosen = PEER.into();
        let got = st.chosen().expect("chosen");
        assert_eq!((got.row.state.as_str(), got.can_end, got.dead), (word, end, dead), "{state_:?} {checked:?}");
        let note = match word {
            "Connection uncertain" => vec!["This seat cannot tell whether the connection still works."],
            _ if dead => vec!["End this connection, then connect anew"],
            _ => vec![],
        };
        assert_eq!(got.notes, note, "{state_:?} {checked:?}");
        if state_ == C::WaitingPartner {
            st.facts.mode = Some(ModeValue::On);
            let steps = st.steps();
            assert_eq!(steps.last().expect("partner step").note.as_str(), format!("Harbour - {word}"));
        }
        assert_eq!(st.contacts()[0].state.as_str(), word, "row and details");
        assert_eq!(can_end(st.contact(PEER).expect("known")), end);
    }
    for (checked, unlisted) in [(K::Unknown, false), (K::Running, false), (K::Done, true)] {
        let mut c = contact(PEER, "Harbour", C::VerifyAgain);
        (c.checked, c.new_fingerprints) = (checked, vec!["1".into(), "2".into()]);
        let mut st = state(facts(vec![c], vec![], vec![]));
        st.chosen = PEER.into();
        let got = st.chosen().expect("chosen");
        assert_eq!((got.many, got.unlisted), (true, unlisted));
    }
}

#[test]
fn conversations_stand_by_their_last_message() {
    use ContactState as C;
    let talk = |peer: &str, name: &str, state, last: Option<(u32, u64)>| {
        let last = last.map(|(n, at)| MessageView { at, peer: peer.into(), ..ours(n, MessageState::Sending, "a") });
        ContactView { talk: Some(TalkView { last, unread: usize::from(peer == "02") * 3 }), ..contact(peer, name, state) }
    };
    let all = vec![
        talk("01", "Quiet", C::Active, None),
        talk("02", "Early", C::Active, Some((2, 10))),
        talk("03", "Same", C::Active, Some((3, 20))),
        talk("04", "Same", C::Active, Some((4, 20))),
        talk("05", "Gone", C::Separated, None),
        talk("06", "Kept", C::Separated, Some((6, 5))),
        contact("07", "Unknown", C::Active),
    ];
    let mut st = state(facts(all.clone(), vec![], vec![]));
    let rows = st.talk_rows(100);
    assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["04", "03", "02", "06", "01", "07"]);
    assert_eq!(rows.iter().map(|r| r.state.as_str()).collect::<Vec<_>>(), ["Sending", "Sending", "Sending", "Ended by us", "Active", "Active"]);
    assert_eq!(rows.iter().map(|r| r.unread.as_str()).collect::<Vec<_>>(), ["", "", "3", "", "", ""]);
    assert_ne!(rows[0].name, rows[1].name, "two partners of one name");
    st.facts.book.as_mut().expect("book").contacts.reverse();
    assert_eq!(st.talk_rows(100), rows, "whatever order they come in");
}

/// Previews open nothing, and many partners cost no more reads than one.
#[test]
fn the_overview_reads_no_message_and_asks_once() {
    let asked = |n: u32| {
        let peers = (0..n).map(|k| contact(&format!("{k:016x}"), "a", ContactState::Active)).collect();
        let mut st = state(facts(peers, vec![], vec![]));
        st.view = "talks".into();
        let log = std::cell::RefCell::new(Vec::new());
        let ask = crate::actions::diplomacy::Ask::of(&st);
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
        let v = rt.block_on(crate::actions::diplomacy::read(&ask, |cmd| {
            let name: &'static str = (&cmd).into();
            log.borrow_mut().push(name);
            async move { Err::<molt_core::Reply, _>(molt_core::MoltError::Engine("a".into())) }
        }));
        assert!(v.book_failed);
        log.into_inner()
    };
    assert_eq!(asked(1), ["diplomacy_contacts", "read_actions"]);
    assert_eq!(asked(64), asked(1));
}

#[test]
fn votes_name_two_partners_of_one_name_apart() {
    let group = vec![(1, contact_op(PEER, 1, 2, "Harbour")), (2, contact_op(OTHER, 1, 4, "Harbour"))];
    assert_eq!(op_title(0, &message_op(1, None), &group).as_deref(), Some("Message to Harbour #aaaaaaaa"));
    assert_eq!(op_title(0, &message_op(1, None), &group[..1]).as_deref(), Some("Message to Harbour"));
}
