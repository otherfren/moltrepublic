// SPDX-License-Identifier: GPL-3.0-or-later

//! What an agent sees of a partner's words before and after the check.

use std::collections::BTreeSet;

use molt_core::check::{CheckItem, CheckResult, CheckState};
use molt_core::diplomacy::{Folder, MessageView};
use molt_core::ext_store::Book;
use molt_core::{
    ChannelRef, ChatMessage, Command, EventEnvelope, FileMeta, MessageId, MoltError, ProposalFilter, ProposalId, Reply, Surface, WorkspaceEvent,
};
use serde_json::json;

use super::contact_tests::{connect, connected, Dao};
use super::drive_tests::{runtime, Desk};
use super::message_tests::{arm, peer, put_up, rows_of, say, talk, woke};
use crate::ext_store::shelf::hash_of;
use crate::{Caller, State};

const MARK: &str = "zebra-marker";
const AGENTS: [Caller; 4] = [Caller::Internal, Caller::Seat, Caller::Read, Caller::Checker];

fn ask(d: &mut Dao, caller: Caller, cmd: Command) -> Result<Reply, MoltError> {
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

fn body(r: Result<Reply, MoltError>) -> String {
    r.map_or_else(|e| e.to_string(), |r| serde_json::to_string(&r).expect("json"))
}

fn set_up(d: &mut Dao) {
    let st = d.seat();
    st.mcp_ports.store(1, std::sync::atomic::Ordering::SeqCst);
    let s = &mut st.session.settings;
    s.consulate_check = true;
    s.mcp_token = "s".repeat(32);
    s.mcp_check_token = "k".repeat(32);
    s.consulate_check_command = "true".to_string();
    d.pass(10);
}

fn next(d: &mut Dao) -> Option<CheckItem> {
    match ask(d, Caller::Checker, Command::CheckNext).expect("a reply") {
        Reply::CheckItem { item } => item.map(|i| *i),
        other => panic!("{other:?}"),
    }
}

fn judge(d: &mut Dao, i: &CheckItem, result: CheckResult) {
    ask(d, Caller::Checker, Command::CheckSubmit { store: i.store, id: i.id.clone(), digest: i.digest.clone(), result }).expect("taken");
}

/// Everything that waits gets `result`; how many it were.
fn judge_all(d: &mut Dao, result: CheckResult) -> usize {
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

fn is_unread(d: &mut Dao, id: &str) -> bool {
    d.seat().dip.ext.open.as_ref().and_then(|o| o.shelf.root(&hash_of(id))).is_some_and(|e| e.life.unread)
}

fn state_of(d: &mut Dao, id: &str) -> CheckState {
    let rows = list(d, Caller::Seat, "");
    rows.iter().find(|r| r.id == id).expect("listed").precheck.check.expect("a state")
}

/// Two partners, a message with the marker at `b`, and an open reply to it.
fn asked() -> (Dao, Dao, String) {
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    set_up(&mut b);
    say(&mut a, &format!("{MARK} hello"));
    talk(&mut a, &mut b, 3);
    let id = rows_of(&b, 0, Folder::Inbox).remove(0).id;
    (a, b, id)
}

fn patch(id: u64) -> ChannelRef {
    ChannelRef::Patch { id: ProposalId(id) }
}

fn land(d: &mut Dao, n: u8, msg: ChatMessage) {
    let env = EventEnvelope { prev_seq: 0, seq: 9_000 + u64::from(n), ts: msg.ts, by: "b".to_string(), body: WorkspaceEvent::Chat(msg) };
    d.seat().apply(&env);
}

fn discuss(d: &mut Dao, n: u8, channel: ChannelRef, text: &str) {
    land(d, n, ChatMessage::text(MessageId([n; 16]), "b", text, crate::now_secs()).with_channel(channel));
}

/// A file of seat `b` whose name quotes the partner.
fn share(d: &mut Dao, n: u8, channel: ChannelRef) {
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

fn proposals() -> Command {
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

/// What a partner calls itself is its text too, on every row that has it.
#[test]
fn a_partners_name_is_kept_until_it_passed() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new(MARK), Dao::new("Ben"));
    set_up(&mut b);
    let mut draft = b.import(&a.link());
    assert!(draft.precheck.withheld);
    draft.external.name = MARK.to_string();
    let read = |b: &mut Dao, who| body(ask(b, who, Command::DiplomacyContacts));
    assert!(read(&mut b, Caller::Window).contains(MARK));
    for who in AGENTS {
        let got = read(&mut b, who);
        assert!(!got.contains(MARK) && got.contains("\"untrusted\":true"), "{who:?} {got}");
    }
    b.propose(&draft);
    let votes = [
        proposals(),
        Command::ReadState { surface: Surface::Diplomacy, view: Some("proposed".into()), channel: None },
    ];
    for cmd in &votes {
        assert!(!body(ask(&mut b, Caller::Seat, cmd.clone())).contains(MARK), "{cmd:?}");
    }
    let item = next(&mut b).expect("its words");
    assert_eq!(item.store, Book::Diplomacy);
    judge(&mut b, &item, CheckResult::Rejected);
    assert!(!read(&mut b, Caller::Seat).contains(MARK));
    judge_all(&mut b, CheckResult::Rejected);
    // one word of a member is about the card and the name we gave it
    ask(&mut b, Caller::Seat, Command::CheckRelease { store: Book::Diplomacy, id: item.id }).expect("released");
    assert!(read(&mut b, Caller::Read).contains(MARK));
    assert!(body(ask(&mut b, Caller::Seat, proposals())).contains(MARK));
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
    let release = Command::CheckRelease { store: Book::Diplomacy, id: id.clone() };
    let again = Command::CheckAgain { store: Book::Diplomacy, id: id.clone() };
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
    ask(&mut b, Caller::Seat, Command::DiplomacyRead { id: id.clone() }).expect("read");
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
    b.seat().check = Default::default();
    b.seat().check_adopt(Ok(Some(file)));
    b.d.reopen();
    b.pass(30);
    set_up(&mut b);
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
