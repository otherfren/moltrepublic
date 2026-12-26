// SPDX-License-Identifier: GPL-3.0-or-later

//! What an agent is shown of a client's text before and after the check.

use molt_core::check::{CheckItem, CheckResult, CheckState};
use molt_core::consulate::view::{ItemRow, ListQuery};
use molt_core::{ChannelRef, ChatMessage, Command, EventEnvelope, MessageId, ProposalId, Reply, UiSnapshot};

use super::*;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];
pub(super) const MARK: &str = "zebra-marker";
/// Who neither checks nor releases.
pub(super) const STRANGERS: [Caller; 3] = [Caller::Internal, Caller::Read, Caller::Checker];
/// Every caller that is not the window.
pub(super) const OTHERS: [Caller; 4] = [Caller::Internal, Caller::Seat, Caller::Read, Caller::Checker];

impl State {
    /// `cmd` as `caller` gives it.
    pub(super) fn ask(&mut self, caller: Caller, cmd: Command) -> Result<Reply, molt_core::MoltError> {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        self.deferred_reply = Some(tx);
        self.caller = caller;
        let r = self.handle(cmd);
        self.caller = Caller::Internal;
        if self.deferred_reply.take().is_some() || !self.check.file.is_busy() {
            return r;
        }
        self.check_settle(true);
        rx.try_recv().expect("an answer")
    }
}

impl World {
    /// The marker in text, JSON and idempotency key.
    pub(super) fn marked(&mut self, via: &str, n: u32) -> String {
        let (rid, key) = (self.rid(), self.key.id().to_string());
        let idem = format!("{MARK}-{n}");
        let salt = self.key.request_salt(&rid, &idem);
        let text = Some(ExtText(format!("{MARK} text {n}")));
        let json = Some(ExtText(format!("{{\"a\":\"{MARK} json\"}}")));
        let id = request_id(&rid, &key, &idem, None, &salt, &content_digest(text.as_ref(), json.as_ref(), &[]));
        let key_sig = self.key.sign_request(&rid, &id);
        let r = Request { id: id.clone(), key, gen: 1, idem: ExtText(idem), about: None, salt, text, json, files: vec![], key_sig };
        let epoch = self.st(via).consulate_mode().rev;
        let intake = self.intake(&id, via, self.now, epoch);
        self.st(via).ext_put_local(vec![ExtRecord::Request(r), intake]).expect("taken in");
        id
    }

    pub(super) fn rows(&mut self, name: &str, caller: Caller, search: &str) -> Vec<ItemRow> {
        let query = ListQuery { search: search.to_string(), ..ListQuery::default() };
        match self.st(name).ask(caller, Command::ConsulateList { query }).expect("a list") {
            Reply::ConsulateList(v) => v.rows,
            other => panic!("{other:?}"),
        }
    }
}

/// The reply as an MCP client gets it.
pub(super) fn body(r: Result<Reply, molt_core::MoltError>) -> String {
    match r {
        Ok(r) => serde_json::to_string(&r).expect("json"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn an_unchecked_text_is_shown_to_the_window_alone() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    let read = || Command::ConsulateRead { id: id.clone() };
    let list = || Command::ConsulateList { query: ListQuery::default() };
    // a list shows the start of one part
    for (cmd, hits) in [(read(), 3), (list(), 2)] {
        assert_eq!(body(w.st("a").ask(Caller::Window, cmd.clone())).matches(MARK).count(), hits);
        for caller in OTHERS {
            let got = body(w.st("a").ask(caller, cmd.clone()));
            assert!(got.contains(&id) && !got.contains(MARK), "{caller:?} {got}");
        }
    }
    let row = w.rows("a", Caller::Seat, "").remove(0);
    assert_eq!((row.check, row.withheld), (Some(CheckState::NotSetUp), true));
    let seen = w.rows("a", Caller::Window, "").remove(0);
    assert_eq!((seen.check, seen.withheld), (Some(CheckState::NotSetUp), false));
    w.st("a").session.settings.consulate_check = false;
    let row = w.rows("a", Caller::Seat, MARK).remove(0);
    assert_eq!((row.check, row.withheld), (None, false), "switched off");
}

#[test]
fn search_says_nothing_about_a_withheld_text() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    assert_eq!(w.rows("a", Caller::Window, MARK).len(), 1);
    for caller in OTHERS {
        assert!(w.rows("a", caller, MARK).is_empty(), "{caller:?}");
        assert_eq!(w.rows("a", caller, &id[..12]).len(), 1, "ids are found");
    }
}

/// Nor do the counts.
#[test]
fn no_count_tells_of_a_withheld_text() {
    use molt_core::consulate::view::{ListView, Pick, Picks};
    let mut w = World::new(&ABC);
    w.marked("a", 1);
    w.run(3);
    let mut list = |caller: Caller, search: &str| -> ListView {
        let query = ListQuery { search: search.into(), pick: Some(Pick::NoAnswer), ..ListQuery::default() };
        match w.st("a").ask(caller, Command::ConsulateList { query }).expect("a list") {
            Reply::ConsulateList(v) => *v,
            other => panic!("{other:?}"),
        }
    };
    let one = Some(Picks { mine: 1, no_answer: 1, ..Picks::default() });
    assert_eq!(list(Caller::Window, MARK).picks, one);
    for caller in OTHERS {
        let (hit, none) = (list(caller, MARK), list(caller, "nowhere"));
        assert_eq!((hit.picks, hit.total, hit.tiles), (none.picks, none.total, none.tiles), "{caller:?}");
        assert_eq!(hit.picks, Some(Picks::default()));
        assert_eq!(list(caller, "").picks, one, "the row itself is no secret");
    }
}

impl World {
    /// `text` of seat `b` in `channel`, as it lands at `a`.
    pub(super) fn say(&mut self, n: u8, channel: ChannelRef, text: &str) -> MessageId {
        let (id, ts) = (MessageId([n; 16]), crate::now_secs());
        let body = WorkspaceEvent::Chat(ChatMessage::text(id, "b", text, ts).with_channel(channel));
        self.st("a").apply(&EventEnvelope { prev_seq: 0, seq: 500 + u64::from(n), ts, by: "b".to_string(), body });
        id
    }
}

pub(super) fn thread(id: &str) -> ChannelRef {
    ChannelRef::Topic { name: molt_core::board_view::request_topic(id) }
}

pub(super) fn chat(channel: Option<ChannelRef>) -> Command {
    Command::ReadState { surface: Surface::Chat, channel, view: None }
}

pub(super) fn receipted(st: &State, id: MessageId) -> bool {
    st.chat.iter().any(|m| m.id == id && m.read_by.contains("a"))
}

/// The thread and a card's discussion.
#[test]
fn what_is_said_of_a_withheld_request_is_withheld() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    let card = json!({ "op": "discard", "request": id, "key": w.key.id() });
    w.card("a", 70, &card);
    let patch = ChannelRef::Patch { id: ProposalId(70) };
    let said = [w.say(1, thread(&id), MARK), w.say(2, patch.clone(), MARK)];
    let free = w.say(3, ChannelRef::Group, "hello");
    for caller in OTHERS {
        for of in [None, Some(thread(&id)), Some(patch.clone())] {
            let got = body(w.st("a").ask(caller, chat(of)));
            assert!(!got.contains(MARK) && got.contains("\"withheld\":true"), "{caller:?} {got}");
        }
        w.st("a").ask(caller, Command::MarkRead { ids: said.to_vec() }).expect("acks");
    }
    assert!(!said.iter().any(|m| receipted(w.st("a"), *m)), "nobody read it");
    assert!(receipted(w.st("a"), free));
    let seen = body(w.st("a").ask(Caller::Window, chat(None)));
    assert!(seen.matches(MARK).count() == 2 && !seen.contains("withheld"), "{seen}");
    // the window reads the whole log at every beat: that is no member's look
    assert!(!said.iter().any(|m| receipted(w.st("a"), *m)));
    w.st("a").ask(Caller::Window, Command::MarkRead { ids: said.to_vec() }).expect("acks");
    assert!(said.iter().all(|m| receipted(w.st("a"), *m)));
}

/// A vote's note, as the vote itself files it.
#[test]
fn a_vote_note_on_a_withheld_request_is_withheld() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    let vote = w.answered(&id);
    let card = w.propose("b", &vote);
    let approve = Command::Approve { proposal: ProposalId(card), note: Some(format!("it says {MARK}")) };
    w.st("a").ask(Caller::Window, approve).expect("a vote");
    assert!(body(w.st("a").ask(Caller::Window, chat(None))).contains(MARK), "filed");
    for caller in OTHERS {
        let got = body(w.st("a").ask(caller, chat(None)));
        assert!(!got.contains(MARK) && got.contains("\"withheld\":true"), "{caller:?} {got}");
    }
    let item = w.next("a").expect("one");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert!(body(w.st("a").ask(Caller::Seat, chat(None))).contains(MARK));
}

/// What is said of a client as such may quote whatever it wrote.
#[test]
fn a_vote_on_a_key_goes_with_the_texts_of_its_client() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    w.card("a", 70, &json!({ "op": "key_revoke", "key": w.key.id() }));
    w.card("a", 71, &json!({ "op": "mode", "rev": 1, "value": "paused", "off_rev": 0 }));
    w.say(1, ChannelRef::Patch { id: ProposalId(70) }, MARK);
    w.say(2, ChannelRef::Patch { id: ProposalId(71) }, "of the switch");
    let shown = |w: &mut World| OTHERS.map(|c| body(w.st("a").ask(c, chat(None))).contains(MARK));
    assert!(shown(&mut w).iter().all(|s| !s));
    assert!(body(w.st("a").ask(Caller::Seat, chat(None))).contains("of the switch"));
    let item = w.next("a").expect("one");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert!(shown(&mut w).iter().all(|s| *s));
    // a later one is rejected, and goes
    let two = w.marked("a", 2);
    w.run(3);
    let item = w.next("a").expect("the other");
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    assert!(shown(&mut w).iter().all(|s| !s));
    let cancel = w.cancel(&two, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("kept");
    w.run(6);
    w.skip(super::RETENTION + 10);
    assert!(w.life("a", &two).is_none(), "gone");
    assert!(w.life("a", &id).is_some_and(|l| l.closed.is_none()) && w.state_of("a", &id) == CheckState::Ok);
    w.st("a").check_tick();
    assert!(shown(&mut w).iter().all(|s| !s), "it may be quoted there");
}

#[test]
fn a_thread_whose_request_is_not_held_is_withheld() {
    let mut w = World::new(&ABC);
    w.say(1, thread(&"f".repeat(64)), MARK);
    w.say(2, ChannelRef::Patch { id: ProposalId(999) }, MARK);
    assert!(!body(w.st("a").ask(Caller::Seat, chat(None))).contains(MARK));
    // other votes and topics are nobody's text
    w.st("a").proposals.insert(71, ProposalRecord::new(Surface::Organization, json!({ "op": "set_name", "value": "x" }), "b".into()));
    w.say(3, ChannelRef::Patch { id: ProposalId(71) }, "of a vote");
    w.say(4, ChannelRef::Topic { name: "plans".into() }, "of a topic");
    let got = body(w.st("a").ask(Caller::Seat, chat(None)));
    assert!(got.contains("of a vote") && got.contains("of a topic"), "{got}");
}

#[test]
fn drafts_and_the_answer_go_with_the_request() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    let c = w.content(&id, "a", 1, &format!("you wrote {MARK}"));
    let version = c.version.clone();
    w.st("a").ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
    w.run(3);
    let payload = json!({ "op": "answer", "request": id, "key": w.key.id(), "version": version });
    w.commit(payload);
    w.finalize();
    w.run(400);
    let life = w.life("a", &id).expect("held");
    assert!(life.let_out && life.closed.is_some_and(|c| c.kind == ClosedKind::Answer), "the answer is out: {life:?}");
    let read = Command::ConsulateRead { id: id.clone() };
    let seen = body(w.st("a").ask(Caller::Window, read.clone()));
    assert_eq!(seen.matches(MARK).count(), 4, "request and draft: {seen}");
    for caller in OTHERS {
        assert!(!body(w.st("a").ask(caller, read.clone())).contains(MARK), "{caller:?}");
    }
}

/// A message about a request stands and falls with it; one about nothing
/// holds no client's words.
#[test]
fn a_message_goes_with_the_request_it_is_about() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    let (about, free) = (w.write_about("a", 1, Some(&id)), w.write("a", 2));
    w.run(3);
    w.say(1, thread(&about), MARK);
    let row = |w: &mut World, id: &str| w.rows("a", Caller::Seat, id).remove(0);
    assert!(row(&mut w, &about).withheld && row(&mut w, &about).preview.is_none());
    assert!(!row(&mut w, &free).withheld && row(&mut w, &free).preview.is_some());
    assert!(!body(w.st("a").ask(Caller::Seat, chat(None))).contains(MARK));
}

/// The channel may have changed since the rows were drawn: each line goes by
/// its own message.
#[test]
fn the_windows_last_lines_go_by_their_messages() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    let (held, free) = (w.say(1, thread(&id), MARK), w.say(2, ChannelRef::Group, "hello"));
    let snapshot = UiSnapshot {
        channel: "group".into(),
        chat_last: vec![MARK.into(), "hello".into(), "a system line".into(), MARK.into()],
        chat_last_ids: vec![held.to_string(), free.to_string(), String::new(), "0".repeat(32)],
        ..UiSnapshot::default()
    };
    w.st("a").ask(Caller::Window, Command::UiPublish { snapshot: snapshot.clone() }).expect("acks");
    for caller in OTHERS {
        let Ok(Reply::UiState { snapshot: Some(s) }) = w.st("a").ask(caller, Command::ReadUiState) else { panic!("a snapshot") };
        assert_eq!((s.chat_last, s.chat_withheld), (vec![String::new(), "hello".into(), "a system line".into(), String::new()], 2));
    }
    assert!(body(w.st("a").ask(Caller::Window, Command::ReadUiState)).contains(MARK));
    // rows nobody named
    let unnamed = UiSnapshot { chat_last_ids: Vec::new(), ..snapshot };
    w.st("a").ask(Caller::Window, Command::UiPublish { snapshot: unnamed }).expect("acks");
    assert!(!body(w.st("a").ask(Caller::Seat, Command::ReadUiState)).contains(MARK));
}

// --- the verdict ---------------------------------------------------------------

impl World {
    /// `name` has a checker.
    pub(super) fn set_up(&mut self, name: &str) {
        self.st(name).mcp_ports.store(1, std::sync::atomic::Ordering::SeqCst);
        let s = &mut self.st(name).session.settings;
        s.mcp_token = "s".repeat(32);
        s.mcp_check_token = "k".repeat(32);
        s.consulate_check_command = "true".to_string();
    }

    /// Time passes with a beat every ten seconds.
    pub(super) fn pass_secs(&mut self, secs: u64) {
        for _ in 0..secs / 10 {
            self.now += 9;
            self.run(1);
        }
    }

    pub(super) fn next(&mut self, name: &str) -> Option<CheckItem> {
        match self.st(name).ask(Caller::Checker, Command::CheckNext).expect("a reply") {
            Reply::CheckItem { item } => item.map(|i| *i),
            other => panic!("{other:?}"),
        }
    }

    pub(super) fn submit_word(&mut self, name: &str, i: &CheckItem, result: CheckResult) -> Result<Reply, molt_core::MoltError> {
        let cmd = Command::CheckSubmit { store: i.store, id: i.id.clone(), digest: i.digest.clone(), result };
        self.st(name).ask(Caller::Checker, cmd)
    }

    pub(super) fn state_of(&mut self, name: &str, id: &str) -> CheckState {
        self.rows(name, Caller::Seat, id).remove(0).check.expect("a state")
    }

    pub(super) fn release(&mut self, name: &str, caller: Caller, id: &str) -> Result<Reply, molt_core::MoltError> {
        self.st(name).ask(caller, Command::CheckRelease { store: Book::Consulate, id: id.to_string(), beside: None })
    }
}

#[test]
fn the_checker_gets_each_text_and_its_word_opens_it() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let first = w.marked("a", 1);
    w.run(3);
    let second = w.marked("a", 2);
    w.run(3);
    w.say(1, thread(&first), MARK);
    assert_eq!(w.state_of("a", &first), CheckState::Waiting);
    let one = w.next("a").expect("the oldest");
    assert_eq!((one.store, one.id.as_str()), (Book::Consulate, first.as_str()));
    assert_eq!(one.text.as_ref().map(|t| t.0.as_str()), Some("zebra-marker text 1"));
    assert_eq!(one.json.as_ref().map(|t| t.0.as_str()), Some("{\"a\":\"zebra-marker json\"}"));
    assert_eq!(one.idempotency_key.as_ref().map(|t| t.0.as_str()), Some("zebra-marker-1"));
    let two = w.next("a").expect("the other");
    assert_eq!(two.id, second);
    assert_eq!(w.next("a"), None, "each goes out once");
    w.submit_word("a", &one, CheckResult::Ok).expect("taken");
    w.submit_word("a", &two, CheckResult::Rejected).expect("taken");
    assert_eq!((w.state_of("a", &first), w.state_of("a", &second)), (CheckState::Ok, CheckState::Rejected));
    let read = |id: &str| Command::ConsulateRead { id: id.to_string() };
    for caller in OTHERS {
        assert_eq!(body(w.st("a").ask(caller, read(&first))).matches(MARK).count(), 3, "{caller:?}");
        assert!(!body(w.st("a").ask(caller, read(&second))).contains(MARK), "{caller:?}");
        assert!(body(w.st("a").ask(caller, chat(None))).contains(MARK), "what was said of the first");
        assert_eq!(w.rows("a", caller, MARK).len(), 1);
    }
    // this seat's word alone
    assert!(w.rows("b", Caller::Seat, &first).remove(0).withheld);
    w.pass_secs(300);
    assert_eq!(w.next("a"), None, "none is left");
}

#[test]
fn a_word_counts_for_the_content_it_was_given_on() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let (one, two) = (w.marked("a", 1), w.marked("a", 2));
    w.run(3);
    let (x, y) = (w.next("a").expect("one"), w.next("a").expect("two"));
    let mixed = CheckItem { digest: y.digest.clone(), ..x.clone() };
    let nowhere = CheckItem { id: "f".repeat(64), ..x.clone() };
    let elsewhere = CheckItem { store: Book::Diplomacy, ..x.clone() };
    let upper = CheckItem { id: x.id.to_uppercase(), ..x.clone() };
    let empty = CheckItem { digest: String::new(), ..x.clone() };
    for bad in [mixed, nowhere, elsewhere, upper, empty] {
        assert!(w.submit_word("a", &bad, CheckResult::Ok).is_err());
    }
    for id in [&one, &two] {
        assert_eq!(w.state_of("a", id), CheckState::Waiting);
    }
    w.submit_word("a", &x, CheckResult::Rejected).expect("taken");
    assert!(w.submit_word("a", &x, CheckResult::Ok).is_err(), "said already");
    assert_eq!(w.state_of("a", &x.id), CheckState::Rejected);
}

#[test]
fn only_the_checker_checks_and_only_the_seat_releases() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    let item = w.next("a").expect("one");
    for caller in [Caller::Internal, Caller::Window, Caller::Seat, Caller::Read] {
        let submit = Command::CheckSubmit { store: item.store, id: id.clone(), digest: item.digest.clone(), result: CheckResult::Ok };
        for cmd in [Command::CheckNext, submit] {
            let got = body(w.st("a").ask(caller, cmd));
            assert!(got.contains("only the checker's key") && !got.contains(MARK), "{caller:?} {got}");
        }
    }
    assert!(w.release("a", Caller::Window, &id).is_err(), "it still waits");
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    for caller in STRANGERS {
        let got = body(w.release("a", caller, &id));
        assert!(got.contains("only the window or the seat key") && !got.contains(MARK), "{caller:?} {got}");
    }
    assert_eq!(w.state_of("a", &id), CheckState::Rejected);
    w.release("a", Caller::Window, &id).expect("released");
    assert_eq!(w.state_of("a", &id), CheckState::Released);
    assert!(body(w.st("a").ask(Caller::Seat, Command::ConsulateRead { id: id.clone() })).contains(MARK));
    assert!(w.submit_word("a", &item, CheckResult::Rejected).is_err(), "the member's word stands");
    assert_eq!(w.state_of("a", &id), CheckState::Released);
    assert!(w.release("a", Caller::Window, &id).is_err(), "nothing left to release");
    assert!(w.rows("b", Caller::Seat, &id).remove(0).withheld, "on this seat only");
}

/// The agent's word is the member's, under the same conditions and for this
/// seat alone. The answer is no text; the ordinary read has it afterwards.
#[test]
fn the_seat_key_releases_like_the_window() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    assert!(w.release("a", Caller::Seat, &id).is_err(), "it still waits");
    let item = w.next("a").expect("one");
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    w.again("a", Caller::Seat, &id).expect("asked again");
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    let item = w.next("a").expect("one");
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    assert!(matches!(w.release("a", Caller::Seat, &id), Ok(Reply::Ack)));
    assert_eq!(w.state_of("a", &id), CheckState::Released);
    assert!(body(w.st("a").ask(Caller::Seat, Command::ConsulateRead { id: id.clone() })).contains(MARK));
    assert!(w.release("a", Caller::Seat, &id).is_err() && w.again("a", Caller::Seat, &id).is_err(), "nothing left to do");
    assert!(w.rows("b", Caller::Seat, &id).remove(0).withheld, "on this seat only");
}

/// Which surface let a text through is on record, the text is not.
#[test]
fn the_log_names_the_surface_that_released() {
    let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let sink = out.clone();
    let sub = tracing_subscriber::fmt().with_ansi(false).with_writer(move || Sink(sink.clone())).finish();
    // with one subscriber alive, a parallel test's thread can switch a log
    // line off for this one
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::subscriber::with_default(sub, || {
        for (caller, surface) in [(Caller::Window, "window"), (Caller::Seat, "mcp")] {
            let mut w = World::new(&ABC);
            w.set_up("a");
            let id = w.marked("a", 1);
            w.run(3);
            for again in [true, false] {
                let item = w.next("a").expect("one");
                w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
                let done = if again { w.again("a", caller, &id) } else { w.release("a", caller, &id) };
                done.expect("done");
            }
            let log = String::from_utf8(std::mem::take(&mut *out.lock().expect("lock"))).expect("utf8");
            for word in ["asked_again", "released"] {
                let line = log.lines().find(|l| l.contains(&format!("check={word}"))).unwrap_or_else(|| panic!("{word}: {log}"));
                assert!(line.contains(&format!("by=\"{surface}\"")) && line.contains(&id), "{line}");
            }
            assert!(!log.contains(MARK));
        }
    });
}

/// The queue needs no state of its own; a verdict outlives a restart and
/// goes with its request.
#[test]
fn verdict_and_queue_survive_a_restart_and_go_with_the_request() {
    let mut w = World::new(&ABC);
    let (one, two) = (w.marked("a", 1), w.marked("a", 2));
    w.run(3);
    w.set_up("a");
    let x = w.next("a").expect("it was there before the check was set up");
    w.submit_word("a", &x, CheckResult::Ok).expect("taken");
    w.reopen("a");
    let left = if x.id == one { &two } else { &one };
    assert_eq!((w.state_of("a", &x.id), w.state_of("a", left)), (CheckState::Ok, CheckState::Waiting));
    w.pass_secs(200);
    assert_eq!(w.next("a").map(|i| i.id).as_ref(), Some(left));
    // a lost store fills up from the others; the verdict is in no store
    w.lose_store("a");
    w.run(130);
    assert_eq!(w.state_of("a", &x.id), CheckState::Ok);
    assert_eq!(w.state_of("b", &x.id), CheckState::NotSetUp);
    for id in [&one, &two] {
        let payload = json!({ "op": "discard", "request": id, "key": w.key.id() });
        w.commit(payload);
    }
    w.run(3);
    assert_eq!(w.next("a"), None, "closed ones wait for nothing");
    assert_eq!(w.state_of("a", left), CheckState::NotChecked);
    assert!(w.release("a", Caller::Window, left).is_err());
    w.finalize();
    w.pass_secs(400);
    w.skip(RETENTION + 10);
    w.run(10);
    assert!(w.rows("a", Caller::Window, "").is_empty(), "deleted");
}

#[test]
fn no_frame_and_no_block_carries_a_verdict() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    let x = w.next("a").expect("one");
    w.submit_word("a", &x, CheckResult::Ok).expect("taken");
    w.run(SUMMARY_SECS + 100);
    w.lose_store("b");
    w.run(130);
    assert!(w.st("b").check.file.kept.text(&(Book::Consulate, hash_of(&x.id))).is_none());
    assert!(w.same_rows(), "it moves no digest the seats compare");
    let has = |bytes: &[u8]| [x.digest.as_bytes(), &hex::decode(&x.digest).expect("hex")[..]].iter().any(|d| bytes.windows(d.len()).any(|b| b == *d));
    assert!(!w.log.iter().any(|(_, f)| has(f)));
    assert!(!has(serde_json::to_string(&w.b.blocks).expect("json").as_bytes()));
}

// --- the runner ----------------------------------------------------------------

impl World {
    /// Beats of the runner until nothing more begins at this moment; the runs
    /// begun.
    pub(super) fn checks(&mut self, name: &str) -> usize {
        let now = self.now;
        let st = self.st(name);
        st.presence.clock_override = Some(now);
        let before = st.check.runner.runs;
        for _ in 0..4 {
            st.check_tick();
            st.check.runner.await_idle();
        }
        st.check_tick();
        st.check.runner.runs - before
    }
}

#[test]
fn a_text_runs_the_checker_and_a_failure_pauses_longer_each_time() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    assert_eq!(w.checks("a"), 0, "nothing set up");
    w.set_up("a");
    // it ends well and says nothing
    assert_eq!(w.checks("a"), 1);
    assert_eq!(w.state_of("a", &id), CheckState::Failed);
    assert!(w.rows("a", Caller::Seat, &id).remove(0).withheld);
    for pause in [60, 120, 240, 480, 960, 1_920, 3_600, 3_600] {
        w.now += pause - 1;
        assert_eq!(w.checks("a"), 0, "{pause}");
        w.now += 1;
        assert_eq!(w.checks("a"), 1, "{pause}");
    }
    // a word ends it
    w.now += 3_600;
    w.run(1);
    let item = w.next("a").expect("served again");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    w.now += 10_000;
    assert_eq!(w.checks("a"), 0, "nothing waits");
    let second = w.marked("a", 2);
    w.run(3);
    assert_eq!(w.checks("a"), 1, "at once: the pause went with the word");
    // a changed command is tried at once
    w.st("a").note_check_settings();
    w.st("a").session.settings.consulate_check_command = "false".to_string();
    w.st("a").note_check_settings();
    assert_eq!(w.checks("a"), 1);
    w.release("a", Caller::Window, &second).expect("a failed one can be released");
    w.now += 10_000;
    assert_eq!(w.checks("a"), 0);
}

#[test]
fn no_run_while_switched_off_or_without_a_key() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    w.st("a").session.settings.consulate_check = false;
    assert_eq!(w.checks("a"), 0);
    w.st("a").session.settings.consulate_check = true;
    w.st("a").session.settings.mcp_token = "k".repeat(32);
    assert_eq!(w.checks("a"), 0, "the key is another group's too");
}

#[test]
fn one_run_at_a_time_and_each_text_once_per_run() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.st("a").session.settings.consulate_check_command = "sleep 0.4".to_string();
    let (one, two) = (w.marked("a", 1), w.marked("a", 2));
    w.run(3);
    w.st("a").check_tick();
    let first = w.next("a").expect("one").id;
    w.now += 1_000;
    w.st("a").presence.clock_override = Some(T0 + 1_000);
    w.st("a").check_tick();
    w.st("a").check_tick();
    assert_eq!(w.st("a").check.runner.runs, 1);
    let item = w.next("a").expect("the other");
    assert_ne!(item.id, first);
    assert_eq!(w.next("a"), None, "each once, however long it takes");
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    w.st("a").check.runner.await_idle();
    w.st("a").check_tick();
    // the run was of use: only the one it left open waits
    assert_eq!(w.state_of("a", &first), CheckState::Failed);
    assert_eq!(w.state_of("a", if first == one { &two } else { &one }), CheckState::Rejected);
    assert_eq!(w.st("a").check.runner.runs, 1, "its own pause holds");
    // the next text does not wait for it and goes out before it
    let third = w.marked("a", 3);
    w.run(3);
    w.st("a").check_tick();
    assert_eq!(w.st("a").check.runner.runs, 2);
    assert_eq!(w.next("a").map(|i| i.id), Some(third));
    assert_eq!(w.next("a"), None, "the first rests");
    w.st("a").check.runner.await_idle();
}

/// A flood of new texts does not keep a broken checker running.
#[test]
fn a_run_without_a_word_holds_the_next_text_up_too() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    assert_eq!(w.checks("a"), 1);
    w.marked("a", 2);
    w.run(3);
    assert_eq!(w.checks("a"), 0);
    w.now += 60;
    assert_eq!(w.checks("a"), 1);
}

/// A run that began for another workspace says nothing about this one.
#[test]
fn a_run_left_behind_fails_nothing() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.st("a").session.settings.consulate_check_command = "sleep 0.2".to_string();
    let id = w.marked("a", 1);
    w.run(3);
    w.st("a").check_tick();
    w.st("a").check.reset_workspace();
    w.st("a").check.runner.await_idle();
    w.st("a").check_tick();
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    assert_eq!(w.st("a").check.runner.runs, 2, "and the next one begins");
    w.st("a").check.runner.await_idle();
}

/// The agent is woken for what it may read, and for nothing before.
#[test]
fn the_agent_wakes_after_ok() {
    let mut w = World::new(&ABC);
    w.arm("a", &["external", "vote_pending"]);
    w.st("a").session.settings.consulate_check = true;
    w.set_up("a");
    w.check_beat("a");
    let id = w.marked("a", 1);
    w.run(6);
    assert!(w.wakes("a").is_empty() && w.st("a").read_actions().is_empty());
    let vote = w.answered(&id);
    w.propose("b", &vote);
    assert!(w.wakes("a").is_empty() && w.st("a").read_actions().is_empty(), "nor for a vote on it");
    let item = w.next("a").expect("one");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_eq!(w.wakes("a"), ["external"]);
    assert_eq!(w.st("a").read_actions().len(), 1);

    let bad = w.marked("a", 2);
    w.run(6);
    let item = w.next("a").expect("two");
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    assert!(w.wakes("a").is_empty());
    w.release("a", Caller::Window, &bad).expect("released");
    assert_eq!(w.wakes("a"), ["external"], "a member let it through");

    w.marked("a", 3);
    w.run(6);
    assert!(w.wakes("a").is_empty());
    w.st("a").note_check_settings();
    w.st("a").session.settings.consulate_check = false;
    w.st("a").note_check_settings();
    assert_eq!(w.wakes("a"), ["external"], "switched off");
}
