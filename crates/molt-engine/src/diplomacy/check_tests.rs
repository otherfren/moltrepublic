// SPDX-License-Identifier: GPL-3.0-or-later

//! What an agent sees of a partner's words before and after the check.

use std::collections::BTreeSet;

use molt_core::check::{CheckItem, CheckResult, CheckState};
use molt_core::diplomacy::{Folder, MessageView};
use molt_core::ext_store::Book;
use molt_core::{
    ChannelRef, ChatMessage, Command, EventEnvelope, FileMeta, MessageId, MoltError, ProposalFilter, ProposalId, ProposalState, Reply, Surface, WorkspaceEvent,
};
use serde_json::json;

use super::contact_tests::{connect, connected, Dao};
use super::drive_tests::{runtime, Desk};
use super::message_tests::{arm, peer, put_up, rows_of, say, talk, woke};
use crate::ext_store::shelf::hash_of;
use crate::{Caller, State};

pub(super) const MARK: &str = "zebra-marker";
pub(super) const AGENTS: [Caller; 4] = [Caller::Internal, Caller::Seat, Caller::Read, Caller::Checker];

pub(super) fn ask(d: &mut Dao, caller: Caller, cmd: Command) -> Result<Reply, MoltError> {
    let st = d.seat();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    st.deferred_reply = Some(tx);
    st.caller = caller;
    let r = st.handle(cmd);
    st.caller = Caller::Internal;
    if st.deferred_reply.take().is_some() || !st.check.file.is_busy() {
        return r;
    }
    st.check_settle(true);
    rx.try_recv().expect("an answer")
}

pub(super) fn body(r: Result<Reply, MoltError>) -> String {
    r.map_or_else(|e| e.to_string(), |r| serde_json::to_string(&r).expect("json"))
}

pub(super) fn set_up(d: &mut Dao) {
    let st = d.seat();
    st.mcp_ports.store(1, std::sync::atomic::Ordering::SeqCst);
    let s = &mut st.session.settings;
    s.consulate_check = true;
    s.mcp_token = "s".repeat(32);
    s.mcp_check_token = "k".repeat(32);
    s.consulate_check_command = "true".to_string();
    d.pass(10);
}

pub(super) fn next(d: &mut Dao) -> Option<CheckItem> {
    match ask(d, Caller::Checker, Command::CheckNext).expect("a reply") {
        Reply::CheckItem { item } => item.map(|i| *i),
        other => panic!("{other:?}"),
    }
}

pub(super) fn judge(d: &mut Dao, i: &CheckItem, result: CheckResult) {
    ask(d, Caller::Checker, Command::CheckSubmit { store: i.store, id: i.id.clone(), digest: i.digest.clone(), result }).expect("taken");
}

/// Everything that waits gets `result`; how many it were.
pub(super) fn judge_all(d: &mut Dao, result: CheckResult) -> usize {
    let mut n = 0;
    while let Some(i) = next(d) {
        judge(d, &i, result);
        n += 1;
    }
    n
}

fn list(d: &mut Dao, caller: Caller, search: &str) -> Vec<MessageView> {
    let q = Command::DiplomacyList { folder: Folder::Inbox, peer: None, search: search.to_string(), oldest_first: false, around: None, page: 0 };
    match ask(d, caller, q).expect("a list") {
        Reply::DiplomacyList(v) => v.rows,
        other => panic!("{other:?}"),
    }
}

pub(super) fn is_unread(d: &mut Dao, id: &str) -> bool {
    d.seat().dip.ext.open.as_ref().and_then(|o| o.shelf.root(&hash_of(id))).is_some_and(|e| e.life.unread)
}

pub(super) fn state_of(d: &mut Dao, id: &str) -> CheckState {
    let rows = list(d, Caller::Seat, "");
    rows.iter().find(|r| r.id == id).expect("listed").precheck.check.expect("a state")
}

/// Two partners, a message with the marker at `b`, and an open reply to it.
pub(super) fn asked() -> (Dao, Dao, String) {
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    set_up(&mut b);
    say(&mut a, &format!("{MARK} hello"));
    talk(&mut a, &mut b, 3);
    let id = rows_of(&b, 0, Folder::Inbox).remove(0).id;
    (a, b, id)
}

pub(super) fn patch(id: u64) -> ChannelRef {
    ChannelRef::Patch { id: ProposalId(id) }
}

fn land(d: &mut Dao, n: u8, msg: ChatMessage) {
    let env = EventEnvelope { prev_seq: 0, seq: 9_000 + u64::from(n), ts: msg.ts, by: "b".to_string(), body: WorkspaceEvent::Chat(msg) };
    d.seat().apply(&env);
}

pub(super) fn discuss(d: &mut Dao, n: u8, channel: ChannelRef, text: &str) {
    land(d, n, ChatMessage::text(MessageId([n; 16]), "b", text, crate::now_secs()).with_channel(channel));
}

/// A file of seat `b` whose name quotes the partner.
pub(super) fn share(d: &mut Dao, n: u8, channel: ChannelRef) {
    let mut msg = ChatMessage::text(MessageId([n; 16]), "b", "", crate::now_secs()).with_channel(channel);
    msg.file = Some(FileMeta {
        name: format!("{MARK}.pdf"),
        size: 3,
        kind: "PDF".to_string(),
        modified: 100,
        available: true,
        checksum: "ab".repeat(32),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    land(d, n, msg);
}

pub(super) fn proposals() -> Command {
    Command::ListProposals { filter: ProposalFilter::All, limit: 100, cursor: None, with_texts: true, surface: None }
}

/// Every way an agent reads what a partner wrote, or what was said of it.
fn doors(b: &mut Dao, id: &str) -> Vec<Command> {
    let peer = peer(b);
    let vote = b.seat().proposals.iter().find(|(_, p)| p.payload["op"] == "message" && !p.payload["reply_to"].is_null()).map(|(id, _)| *id);
    let mut out: Vec<Command> = [Folder::Inbox, Folder::Outbox, Folder::History]
        .into_iter()
        .map(|folder| Command::DiplomacyList { folder, peer: (folder == Folder::History).then(|| peer.clone()), search: String::new(), oldest_first: false, around: None, page: 0 })
        .collect();
    out.push(Command::DiplomacyList { folder: Folder::Inbox, peer: None, search: MARK.into(), oldest_first: false, around: None, page: 0 });
    out.push(Command::DiplomacyRead { id: id.to_string() });
    out.push(Command::DiplomacyContacts);
    out.extend([Command::ReadActions, proposals(), Command::ReadUploads, Command::ReadChain, Command::ReadSession, Command::Status]);
    if let Some(vote) = vote {
        out.push(Command::ReadState { surface: Surface::Chat, view: None, channel: Some(patch(vote)) });
        out.push(Command::ReadProposal { id: vote });
    }
    out.push(Command::ReadState { surface: Surface::Chat, view: None, channel: None });
    out.push(Command::ReadState { surface: Surface::Diplomacy, view: None, channel: None });
    out
}

#[test]
fn no_read_path_carries_a_partners_words_before_they_passed() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    let card = put_up(&mut b, &format!("Thanks for the {MARK}"), Some(&id));
    assert!(!card["reply_to"].is_null());
    let vote = b.seat().proposals.iter().find(|(_, p)| p.payload["op"] == "message").map(|(id, _)| *id).expect("a card");
    discuss(&mut b, 1, patch(vote), &format!("it says {MARK}"));
    share(&mut b, 2, patch(vote));
    let doors = doors(&mut b, &id);
    let shown = |b: &mut Dao, who: Caller| doors.iter().map(|c| body(ask(b, who, c.clone())).contains(MARK)).collect::<Vec<_>>();
    for who in AGENTS {
        for cmd in &doors {
            let got = body(ask(&mut b, who, cmd.clone()));
            assert!(!got.contains(MARK), "{who:?} {cmd:?}: {got}");
        }
        assert!(list(&mut b, who, MARK).is_empty(), "a hit tells of it");
        let row = list(&mut b, who, "").remove(0);
        assert!(row.precheck.withheld && row.external.as_ref().is_some_and(|e| e.untrusted && e.text.is_none()), "{row:?}");
        assert!(is_unread(&mut b, &id), "its reader saw nothing");
    }
    assert_eq!(state_of(&mut b, &id), CheckState::Waiting);
    let before = shown(&mut b, Caller::Window);
    assert!(before[0] && before[4], "members read everything: {before:?}");

    assert!(judge_all(&mut b, CheckResult::Ok) >= 2, "the message and the partner's name");
    for who in AGENTS {
        let row = list(&mut b, who, MARK).remove(0);
        assert!(!row.precheck.withheld && row.external.is_some_and(|e| e.untrusted && e.text.is_some()));
        assert_eq!(shown(&mut b, who), shown(&mut b, Caller::Window), "{who:?}");
    }
}

/// `a` calls itself Ada, with a description; `b` voted on another name.
pub(super) fn renamed(name: &str) -> (Dao, Dao) {
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": format!("{MARK} pier"), "logo": false }));
    a.pass(300);
    set_up(&mut b);
    let mut draft = b.import(&a.link());
    assert!(draft.precheck.withheld);
    draft.external.name = name.to_string();
    let vote = b.propose(&draft);
    b.decide(vote);
    b.pass(10);
    (a, b)
}

/// Puts another name for the contact up for a vote.
pub(super) fn rename(b: &mut Dao, name: &str) {
    let mut c = serde_json::to_value(&b.seat().dip_contacts()[0].1).expect("json");
    (c["op"], c["name"]) = (json!("contact"), json!(name));
    c["rev"] = json!(c["rev"].as_u64().expect("rev") + 1);
    b.seat().propose_payload(Surface::Diplomacy, c).expect("put up");
}

pub(super) fn contact(b: &mut Dao, who: Caller) -> molt_core::diplomacy::ContactView {
    match ask(b, who, Command::DiplomacyContacts).expect("a book") {
        Reply::DiplomacyContacts(v) => v.contacts[0].clone(),
        other => panic!("{other:?}"),
    }
}

pub(super) fn words_state(b: &mut Dao, id: &str) -> CheckState {
    b.seat().check_state(&(Book::Diplomacy, hash_of(id)), true)
}

/// The card and the name we voted on are two texts; what a member says is
/// about those it saw, not about what is proposed beside them.
#[test]
fn a_release_covers_what_was_shown_together() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b) = renamed(&format!("{MARK} one"));
    rename(&mut b, &format!("{MARK} two"));
    b.pass(10);
    assert_eq!(judge_all(&mut b, CheckResult::Rejected), 3, "three texts");
    let row = contact(&mut b, Caller::Seat);
    assert!(row.precheck.withheld && !format!("{:?}{}", row.external, row.name).contains(MARK));
    let (id, beside) = (row.precheck.check_id.expect("an id"), row.precheck.check_beside.expect("two of them"));
    let third = b.seat().check.file.kept.partner_texts.keys().find(|k| **k != id && **k != beside).expect("the third").clone();
    let release = |id: &str, beside: Option<&str>| Command::CheckRelease { store: Book::Diplomacy, id: id.to_string(), beside: beside.map(str::to_string) };
    let again = Command::CheckAgain { store: Book::Diplomacy, id: id.clone(), beside: Some(beside.clone()) };
    // of two that never stood in one row, neither
    assert!(ask(&mut b, Caller::Window, release(&id, Some(&third))).is_err());
    assert_eq!(words_state(&mut b, &id), CheckState::Rejected);
    ask(&mut b, Caller::Window, again).expect("again");
    assert_eq!([&id, &beside, &third].map(|i| words_state(&mut b, i)), [CheckState::Waiting, CheckState::Waiting, CheckState::Rejected]);
    assert_eq!(judge_all(&mut b, CheckResult::Rejected), 2);
    ask(&mut b, Caller::Seat, release(&id, None)).expect("one");
    assert_eq!([&id, &beside, &third].map(|i| words_state(&mut b, i)), [CheckState::Released, CheckState::Rejected, CheckState::Rejected]);
    ask(&mut b, Caller::Seat, Command::CheckRelease { store: Book::Diplomacy, id: beside.clone(), beside: None }).expect("the other");
    assert_eq!(words_state(&mut b, &third), CheckState::Rejected);
    let row = contact(&mut b, Caller::Read);
    assert!(row.name.contains(MARK) && row.external.expect("a card").desc.contains(MARK));
}

/// What a partner calls itself is its text too, on every row that has it.
#[test]
fn a_partners_name_is_kept_until_it_passed() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": format!("{MARK} pier"), "logo": false }));
    a.pass(300);
    set_up(&mut b);
    let mut draft = b.import(&a.link());
    draft.external.name = "amber-marker".to_string();
    let has = |b: &mut Dao, who, cmd: Command| {
        let got = body(ask(b, who, cmd));
        [MARK, "amber-marker"].map(|m| got.contains(m))
    };
    assert_eq!(has(&mut b, Caller::Window, Command::DiplomacyContacts), [true, false]);
    for who in AGENTS {
        let got = body(ask(&mut b, who, Command::DiplomacyContacts));
        assert!(!got.contains(MARK) && got.contains("\"untrusted\":true"), "{who:?} {got}");
    }
    b.propose(&draft);
    let votes = [proposals(), Command::ReadState { surface: Surface::Diplomacy, view: Some("proposed".into()), channel: None }];
    for cmd in &votes {
        assert_eq!(has(&mut b, Caller::Seat, cmd.clone()), [false, false], "{cmd:?}");
    }
    // each passes for itself
    while let Some(i) = next(&mut b) {
        let ours = i.json.as_ref().is_some_and(|j| j.0.contains("amber-marker"));
        judge(&mut b, &i, if ours { CheckResult::Ok } else { CheckResult::Rejected });
    }
    assert_eq!(has(&mut b, Caller::Read, Command::DiplomacyContacts), [false, false]);
    assert_eq!(has(&mut b, Caller::Seat, proposals()), [false, true]);
    judge_all(&mut b, CheckResult::Ok);
}

/// Between the look and the word another card came in.
#[test]
fn a_release_of_our_name_leaves_a_new_card_alone() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    set_up(&mut b);
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": "a pier", "logo": false }));
    talk(&mut a, &mut b, 6);
    judge_all(&mut b, CheckResult::Rejected);
    let seen = contact(&mut b, Caller::Window).precheck;
    a.decide(json!({ "op": "profile", "rev": 3, "name": "Ada II", "desc": "", "logo": false }));
    talk(&mut a, &mut b, 6);
    judge_all(&mut b, CheckResult::Rejected);
    let now = contact(&mut b, Caller::Window).precheck;
    assert_ne!(now, seen, "another pair");
    let both = Command::CheckRelease { store: Book::Diplomacy, id: seen.check_id.clone().expect("an id"), beside: seen.check_beside.clone() };
    assert!(ask(&mut b, Caller::Window, both).is_err());
    let ours = [now.check_id.clone(), now.check_beside.clone()].into_iter().flatten().find(|i| [&seen.check_id, &seen.check_beside].contains(&&Some(i.clone()))).expect("our name");
    ask(&mut b, Caller::Window, Command::CheckRelease { store: Book::Diplomacy, id: ours, beside: None }).expect("released");
    let row = contact(&mut b, Caller::Seat);
    assert!(row.precheck.withheld && !format!("{:?}", row.external).contains("Ada II"), "{row:?}");
}

/// Whether agents read `text`, said by a member in the discussion of a vote.
pub(super) fn read_by_agents(b: &mut Dao, text: &str) -> bool {
    let of = |b: &mut Dao, who| body(ask(b, who, Command::ReadState { surface: Surface::Chat, view: None, channel: None })).contains(text);
    assert!(of(b, Caller::Window));
    let got = AGENTS.map(|who| of(b, who));
    assert!(got.iter().all(|g| *g == got[0]), "{got:?}");
    got[0]
}

/// The number of the newest vote.
pub(super) fn newest(b: &mut Dao) -> u64 {
    b.seat().proposals.keys().copied().max().expect("a vote")
}

/// What is said of a partner as such may quote whatever it wrote.
#[test]
fn a_vote_on_a_partner_goes_with_all_its_texts() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to.clone(), 2_000).expect("put up");
    let limit = newest(&mut b);
    b.seat().propose_payload(Surface::Diplomacy, json!({ "op": "separate", "peer": to, "history": "delete" })).expect("put up");
    let separate = newest(&mut b);
    b.seat().propose_payload(Surface::Diplomacy, json!({ "op": "profile", "rev": 2, "name": "Ben", "desc": "", "logo": false })).expect("put up");
    let own = newest(&mut b);
    for (n, (vote, text)) in (20..).zip([(limit, "of-the-limit"), (separate, "of-the-end"), (own, "of-ourselves")]) {
        discuss(&mut b, n, patch(vote), text);
    }
    share(&mut b, 30, patch(separate));
    let all = |b: &mut Dao| [read_by_agents(b, "of-the-limit"), read_by_agents(b, "of-the-end"), body(ask(b, Caller::Seat, Command::ReadUploads)).contains(MARK)];
    assert_eq!(all(&mut b), [false; 3]);
    assert!(read_by_agents(&mut b, "of-ourselves"));
    while let Some(i) = next(&mut b) {
        judge(&mut b, &i, if i.id == id { CheckResult::Rejected } else { CheckResult::Ok });
    }
    assert_eq!(all(&mut b), [false; 3], "one is enough");
    // the text goes, what was said of it stays
    let vote = b.seat().proposals[&separate].payload.clone();
    b.decide(vote);
    b.pass(600);
    b.seat().check_tick();
    assert!(b.seat().dip_texts_held().expect("caught up").iter().all(|t| hex::encode(t) != id));
    assert_eq!(all(&mut b), [false; 3], "it may be quoted there");
}

#[test]
fn a_vote_on_a_partner_is_read_once_all_passed() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, _) = asked();
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to.clone(), 2_000).expect("put up");
    let limit = newest(&mut b);
    discuss(&mut b, 20, patch(limit), "of-the-limit");
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    judge_all(&mut b, CheckResult::Ok);
    assert!(read_by_agents(&mut b, "of-the-limit"));
}

/// A vote on the name, relays or key of a partner we have is one on the
/// partner: what is said there may quote whatever it wrote.
#[test]
fn a_new_name_of_a_partner_is_talked_of_like_the_partner() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    rename(&mut b, "Harbour");
    b.pass(10);
    let vote = newest(&mut b);
    discuss(&mut b, 20, patch(vote), "of-the-name");
    while let Some(i) = next(&mut b) {
        judge(&mut b, &i, if i.id == id { CheckResult::Rejected } else { CheckResult::Ok });
    }
    assert!(!read_by_agents(&mut b, "of-the-name"), "its message did not pass");
    assert!(body(ask(&mut b, Caller::Seat, proposals())).contains("Harbour"), "the card's own name did");
    ask(&mut b, Caller::Seat, Command::CheckRelease { store: Book::Diplomacy, id, beside: None }).expect("released");
    assert!(read_by_agents(&mut b, "of-the-name"));
}

/// The relays of a card that are not ours too are the partner's words.
#[test]
fn relays_of_a_card_are_read_once_it_passed() {
    const THEIRS: &str = "wss://zebra-marker.example";
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let relays = [super::review_tests::RELAY.to_string(), THEIRS.to_string()];
    a.d.all(|st| {
        for seat in super::drive_tests::ABC {
            st.chain.member_relays.insert(seat.to_string(), relays.to_vec());
        }
    });
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": "a pier", "logo": false }));
    a.pass(900);
    set_up(&mut b);
    let mut draft = b.import(&a.link());
    draft.external.name = "Harbour".to_string();
    let others = |b: &mut Dao, who| match ask(b, who, Command::DiplomacyContacts).expect("a book") {
        Reply::DiplomacyContacts(v) => v.drafts.first().map(|d| d.others.clone()).or_else(|| Some(v.contacts[0].cards[0].others.clone())).expect("relays"),
        other => panic!("{other:?}"),
    };
    assert_eq!(others(&mut b, Caller::Window).urls, [THEIRS]);
    for who in AGENTS {
        let o = others(&mut b, who);
        assert_eq!((o.count, o.urls.len(), o.untrusted), (1, 0, false), "{who:?}");
    }
    let item = next(&mut b).expect("the card");
    assert!(item.json.as_ref().is_some_and(|j| j.0.contains(THEIRS)), "the checker sees them");
    judge(&mut b, &item, CheckResult::Ok);
    let vote = b.propose(&draft);
    for open in [true, false] {
        for who in AGENTS {
            let o = others(&mut b, who);
            assert!(o.untrusted && o.urls == [THEIRS], "{who:?} {o:?}");
        }
        if open {
            b.decide(vote.clone());
        }
    }
}

/// What was said before words went that never passed may quote them, under
/// whatever key the partner writes.
#[test]
fn a_new_key_of_a_partner_keeps_what_its_words_left() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    set_up(&mut b);
    judge_all(&mut b, CheckResult::Rejected);
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to, 2_000).expect("put up");
    let vote = newest(&mut b);
    discuss(&mut b, 20, patch(vote), "of-the-old-card");
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada II", "desc": "", "logo": false }));
    talk(&mut a, &mut b, 6);
    super::rekey_tests::renew(&mut a, 2);
    talk(&mut a, &mut b, 6);
    let old = b.seat().dip_contacts()[0].1.pk.clone();
    super::rekey_tests::verify(&mut b);
    talk(&mut a, &mut b, 6);
    // the vote by which it became a partner is over
    b.seat().proposals.values_mut().filter(|p| p.payload["pk"] == old.as_str()).for_each(|p| p.state = ProposalState::Rejected);
    b.pass(10);
    judge_all(&mut b, CheckResult::Ok);
    assert!(!read_by_agents(&mut b, "of-the-old-card"));
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to, 3_000).expect("put up");
    let vote = newest(&mut b);
    discuss(&mut b, 21, patch(vote), "of-the-new-key");
    assert!(read_by_agents(&mut b, "of-the-new-key"), "all it wrote since passed");
}

/// A name that is only proposed stands with its own check on the vote.
#[test]
fn a_proposed_name_says_how_it_stands() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b) = renamed("Harbour");
    judge_all(&mut b, CheckResult::Ok);
    rename(&mut b, &format!("{MARK} two"));
    b.pass(10);
    assert_eq!(judge_all(&mut b, CheckResult::Rejected), 1);
    assert_eq!(contact(&mut b, Caller::Seat).name, "Harbour");
    let card = |b: &mut Dao, who| match ask(b, who, proposals()).expect("cards") {
        Reply::Proposals { proposals, .. } => proposals.into_iter().filter(|p| p.payload["op"] == "contact").max_by_key(|p| p.id.0).expect("the vote"),
        other => panic!("{other:?}"),
    };
    for who in AGENTS {
        let p = card(&mut b, who);
        assert!(!body(ask(&mut b, who, proposals())).contains(MARK));
        assert!(p.precheck.check == Some(CheckState::Rejected) && p.precheck.withheld, "{who:?} {:?}", p.precheck);
    }
    let p = card(&mut b, Caller::Window).precheck;
    assert!(p.check == Some(CheckState::Rejected) && p.check_again && !p.withheld);
    let id = p.check_id.expect("an id");
    ask(&mut b, Caller::Seat, Command::CheckAgain { store: Book::Diplomacy, id: id.clone(), beside: None }).expect("again");
    assert_eq!(judge_all(&mut b, CheckResult::Rejected), 1);
    ask(&mut b, Caller::Seat, Command::CheckRelease { store: Book::Diplomacy, id, beside: None }).expect("released");
    let p = card(&mut b, Caller::Seat);
    assert!(p.precheck.check == Some(CheckState::Released) && p.payload["name"].as_str().is_some_and(|n| n.contains(MARK)));
}

/// What was handed out before the workspace was opened anew counts for
/// nothing: the same words may stand in another DAO.
#[test]
fn a_word_counts_only_for_the_opening_it_was_asked_in() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b) = renamed("Harbour");
    let item = next(&mut b).expect("one");
    b.seat().check.reset_workspace();
    b.pass(10);
    let late = Command::CheckSubmit { store: item.store, id: item.id.clone(), digest: item.digest.clone(), result: CheckResult::Ok };
    assert!(ask(&mut b, Caller::Checker, late).is_err());
    assert_eq!(words_state(&mut b, &item.id), CheckState::Waiting);
    judge_all(&mut b, CheckResult::Ok);
    assert_eq!(words_state(&mut b, &item.id), CheckState::Ok);
}

/// Another vote that waits does not make every text that passed a wake.
#[test]
fn a_text_wakes_for_what_it_opens_only() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    arm(&mut b, 0, &["external"]);
    let mut later = Vec::new();
    while let Some(i) = next(&mut b) {
        if i.id == id { judge(&mut b, &i, CheckResult::Ok) } else { later.push(i) }
    }
    put_up(&mut b, "a reply", Some(&id));
    // as if another seat had put it up
    b.seat().chain.pending_sigs.clear();
    let vote = b.seat().proposals.keys().copied().max().expect("a vote");
    assert!(b.seat().external_vote_waits(vote));
    ask(&mut b, Caller::Seat, Command::DiplomacyRead { id: id.clone() }).expect("read");
    let told = b.seat().owed();
    b.seat().note_told(&told);
    assert!(!later.is_empty());
    for i in &later {
        judge(&mut b, i, CheckResult::Ok);
        assert!(b.seat().check.file.kept.partner_texts[&i.id].owed);
    }
    assert!(b.seat().owed().is_empty(), "{:?}", b.seat().owed().len());
}

/// The clients that share the day are those the queue is made of.
#[test]
fn an_ended_contact_whose_name_waits_is_a_client() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b) = renamed("Harbour");
    let mut c = b.seat().dip_contacts()[0].1.clone();
    let peer = c.peer.clone();
    b.decide(json!({ "op": "separate", "peer": peer, "history": "keep" }));
    (c.peer, c.nonce, c.rev, c.name) = ("ab".repeat(8), "cd".repeat(32), 1, "another".to_string());
    let mut again = serde_json::to_value(&c).expect("json");
    again["op"] = json!("contact");
    b.decide(again);
    b.pass(10);
    let queue = |b: &mut Dao| b.seat().dip_texts().into_values().map(|t| t.client).collect::<BTreeSet<_>>();
    assert_eq!(queue(&mut b).len(), 2);
    assert_eq!(b.seat().dip_check_clients(), 2);
    judge_all(&mut b, CheckResult::Ok);
    assert_eq!(b.seat().dip_check_clients(), 1, "it says nothing any more");
}

/// What was said of a partner may quote a card that another one took the place
/// of before anything looked at it.
#[test]
fn a_card_replaced_at_once_is_not_forgotten() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    set_up(&mut b);
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to, 2_000).expect("put up");
    let vote = newest(&mut b);
    discuss(&mut b, 20, patch(vote), "of-the-old-card");
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada II", "desc": "", "logo": false }));
    talk(&mut a, &mut b, 6);
    assert_eq!(contact(&mut b, Caller::Window).external.expect("a card").name, "Ada II");
    judge_all(&mut b, CheckResult::Ok);
    assert!(!read_by_agents(&mut b, "of-the-old-card"));
}

#[test]
fn a_rejected_message_is_released_by_the_window_or_the_seat() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    while let Some(i) = next(&mut b) {
        let bad = i.id == id;
        judge(&mut b, &i, if bad { CheckResult::Rejected } else { CheckResult::Ok });
    }
    assert_eq!(state_of(&mut b, &id), CheckState::Rejected);
    let release = Command::CheckRelease { store: Book::Diplomacy, id: id.clone(), beside: None };
    let again = Command::CheckAgain { store: Book::Diplomacy, id: id.clone(), beside: None };
    for who in [Caller::Internal, Caller::Read, Caller::Checker] {
        for cmd in [&release, &again] {
            assert!(body(ask(&mut b, who, cmd.clone())).contains("only the window or the seat key"));
        }
    }
    assert_eq!(body(ask(&mut b, Caller::Seat, again)), body(Ok(Reply::Ack)));
    assert_eq!(state_of(&mut b, &id), CheckState::Waiting);
    let item = next(&mut b).expect("again");
    judge(&mut b, &item, CheckResult::Rejected);
    assert_eq!(body(ask(&mut b, Caller::Seat, release)), body(Ok(Reply::Ack)), "no text");
    assert_eq!(state_of(&mut b, &id), CheckState::Released);
    assert!(body(ask(&mut b, Caller::Read, Command::DiplomacyRead { id })).contains(MARK));
}

/// Without a checker everything of a partner stays kept, and says why; what
/// was there before the switch too.
#[test]
fn without_a_checker_it_is_not_checked() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    let s = &mut b.seat().session.settings;
    s.mcp_check_token = String::new();
    s.consulate_check_command = String::new();
    assert_eq!(state_of(&mut b, &id), CheckState::NotSetUp);
    assert!(!body(ask(&mut b, Caller::Seat, Command::DiplomacyRead { id: id.clone() })).contains(MARK));
    b.seat().session.settings.consulate_check = false;
    assert!(body(ask(&mut b, Caller::Seat, Command::DiplomacyRead { id })).contains(MARK), "switched off");
}

/// An agent is woken for what it may read, also when a member was first.
#[test]
fn a_partners_message_wakes_after_it_passed() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    arm(&mut b, 0, &["external"]);
    assert!(woke(&mut b, 0).is_empty());
    let news = |b: &mut Dao| body(ask(b, Caller::Seat, Command::ReadActions));
    assert!(!news(&mut b).contains(&id));
    assert!(body(ask(&mut b, Caller::Window, Command::ReadActions)).contains(&id), "the window marks it unread");
    ask(&mut b, Caller::Window, Command::DiplomacyRead { id: id.clone() }).expect("read");
    assert!(!is_unread(&mut b, &id));
    judge_all(&mut b, CheckResult::Ok);
    b.pass(10);
    assert_eq!(woke(&mut b, 0), ["external"]);
    assert!(news(&mut b).contains(&id));
    ask(&mut b, Caller::Window, Command::DiplomacyRead { id: id.clone() }).expect("read");
    assert!(news(&mut b).contains(&id), "the window read it, no agent did");
    ask(&mut b, Caller::Seat, Command::DiplomacyRead { id: id.clone() }).expect("read");
    assert!(!news(&mut b).contains(&id));
}

/// The workspace is closed and opened as the node does it.
pub(super) fn reopen(b: &mut Dao) {
    reopen_with(b, |_| ());
}

/// `meanwhile` changes the closed workspace.
pub(super) fn reopen_with(b: &mut Dao, meanwhile: impl FnOnce(&std::path::Path)) {
    let (mut st, tmp) = b.d.seats.remove(0);
    assert!(st.persist_chain_now());
    let dir = st.active.as_ref().expect("open").dir.clone();
    let relays = st.chain.member_relays.clone();
    st.active.as_ref().expect("open").handle.clone().close(None);
    meanwhile(&dir);
    let mut back = crate::wake::tests::reopened(st, &tmp, &dir, b.d.now);
    back.chain.member_relays = relays;
    super::drive_tests::still(&mut back);
    b.d.seats.insert(0, (back, tmp));
    b.pass(30);
    set_up(b);
}

/// The same the other way round: it passed before the member opened it.
#[test]
fn a_member_that_reads_first_leaves_the_agent_its_news() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    arm(&mut b, 0, &["external"]);
    let news = |b: &mut Dao| body(ask(b, Caller::Seat, Command::ReadActions));
    judge_all(&mut b, CheckResult::Ok);
    b.pass(10);
    assert!(news(&mut b).contains(&id));
    for _ in 0..2 {
        ask(&mut b, Caller::Window, Command::DiplomacyRead { id: id.clone() }).expect("read");
        assert!(news(&mut b).contains(&id), "no agent read it");
    }
    ask(&mut b, Caller::Seat, Command::DiplomacyRead { id: id.clone() }).expect("read");
    ask(&mut b, Caller::Window, Command::DiplomacyRead { id: id.clone() }).expect("read");
    assert!(!news(&mut b).contains(&id));
}

/// A verdict outlives a restart, and goes with its text.
#[test]
fn a_verdict_is_kept_as_long_as_its_message() {
    let rt = runtime();
    let _guard = rt.enter();
    let (_a, mut b, id) = asked();
    judge_all(&mut b, CheckResult::Ok);
    assert_eq!(state_of(&mut b, &id), CheckState::Ok);
    let file = serde_json::to_vec(&b.seat().check.file.kept).expect("json");
    assert!(!String::from_utf8_lossy(&file).contains(MARK), "no text beside the store");
    drop(file);
    reopen(&mut b);
    assert_eq!(state_of(&mut b, &id), CheckState::Ok);
    assert!(next(&mut b).is_none());
    let to = peer(&mut b);
    b.decide(json!({ "op": "separate", "peer": to, "history": "delete" }));
    b.pass(600);
    b.seat().check_tick();
    assert!(!b.seat().check.file.kept.partner_texts.contains_key(&id));
}

/// Neither a partner that writes without end nor an API key takes the other
/// store's half of the day, and all a partner writes counts for one client.
#[test]
fn a_flooding_partner_leaves_the_api_keys_their_half() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::of(Desk::new(&["diplomacy", "consulate"]), "Ben"));
    connect(&mut a, &mut b);
    talk(&mut a, &mut b, 2);
    set_up(&mut b);
    say(&mut a, "hello");
    talk(&mut a, &mut b, 3);
    let st = b.seat();
    let clients: BTreeSet<String> = st.dip_texts().into_values().map(|t| t.client).collect();
    assert_eq!(clients.len(), 1, "{clients:?}");
    let partner = clients.into_iter().next().expect("one");
    assert!(super::check::is_partner(&partner));
    let now = st.presence_now();
    let spent = |st: &mut State, who: &str, n: usize| {
        let share = st.wake.check_shares.entry(who.to_string()).or_default();
        (0..n).for_each(|_| *share = share.spend(now));
    };
    // alone it may have the day
    spent(st, &partner, 150);
    assert!(!st.check_due(now).is_empty());
    let key = "ab".repeat(8);
    st.chain.consulate.group.push((1, json!({ "op": "key_set", "key": key })));
    (0..3).for_each(|_| st.ext_tick(now));
    assert!(st.ext.open.is_some());
    assert!(st.check_due(now).is_empty(), "over its store's half");
    st.wake.check_shares.clear();
    spent(st, &key, 100);
    assert!(!st.check_due(now).is_empty(), "the keys' half is not the partner's");
}

/// With texts of both waiting, each store's go out until its half is used, and
/// the other's go on.
#[test]
fn both_stores_get_their_part_of_the_day() {
    use molt_core::ext_store::{content_digest, request_id, ExtRecord, ExtText, Intake, Request};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::of(Desk::new(&["diplomacy", "consulate"]), "Ben"));
    connect(&mut a, &mut b);
    talk(&mut a, &mut b, 2);
    let key = molt_storage::consulate_key::ConsulateKey::draw().expect("random");
    let set = json!({
        "op": "key_set", "key": key.id(), "rev": 1, "gen": 1, "pk": key.pk(), "past": [], "overlap_secs": 0, "desc": "",
        "limits": { "open": null, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null },
    });
    let st = b.seat();
    st.chain.consulate.group.push((1, set));
    let now = st.presence_now();
    (0..3).for_each(|_| st.ext_tick(now));
    st.ext.open.as_mut().expect("open").shelf.meta.synced = true;
    let rid = st.republic_id();
    for n in 0..3 {
        let idem = format!("request-{n}");
        let (salt, text) = (key.request_salt(&rid, &idem), Some(ExtText(format!("text {n}"))));
        let id = request_id(&rid, key.id(), &idem, None, &salt, &content_digest(text.as_ref(), None, &[]));
        let r = Request { key_sig: key.sign_request(&rid, &id), id: id.clone(), key: key.id().to_string(), gen: 1, idem: ExtText(idem), about: None, salt, text, json: None, files: vec![] };
        let mut i = Intake { request: id, via: st.member(), at: now, epoch: st.consulate_mode().rev, sig: String::new() };
        i.sig = molt_storage::identity_sign(st.identity_sk.as_ref().expect("a key"), &i.signed_bytes(&rid));
        st.ext_put_local(vec![ExtRecord::Request(r), ExtRecord::Intake(i)]).expect("taken in");
    }
    say(&mut a, "one");
    say(&mut a, "two");
    talk(&mut a, &mut b, 3);
    set_up(&mut b);
    let st = b.seat();
    let clients: BTreeSet<String> = st.dip_texts().into_values().map(|t| t.client).collect();
    let partner = clients.into_iter().next().expect("one");
    let now = st.presence_now();
    let left = |st: &State| [Book::Consulate, Book::Diplomacy].map(|b| st.check_due(now).iter().filter(|id| id.0 == b).count());
    assert!(left(st)[0] == 3 && left(st)[1] >= 2, "{:?}", left(st));
    st.note_check_settings();
    for (n, (who, other)) in [(partner.as_str(), 0), (key.id(), 1)].into_iter().enumerate() {
        let st = b.seat();
        // another command: nothing is out
        st.session.settings.consulate_check_command = format!("true {n}");
        st.note_check_settings();
        st.wake.check_shares.clear();
        let share = st.wake.check_shares.entry(who.to_string()).or_default();
        (0..99).for_each(|_| *share = share.spend(now));
        let mut out = [0, 0];
        while let Some(i) = next(&mut b) {
            out[usize::from(i.store == Book::Diplomacy)] += 1;
        }
        assert_eq!(out[1 - other], 1, "the last of its half");
        assert!(out[other] >= 2, "all of the other's: {out:?}");
    }
}
