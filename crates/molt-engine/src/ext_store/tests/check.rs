// SPDX-License-Identifier: GPL-3.0-or-later

//! What an agent is shown of a client's text before and after the check.

use molt_core::check::CheckState;
use molt_core::consulate::view::{ItemRow, ListQuery};
use molt_core::{ChannelRef, ChatMessage, Command, EventEnvelope, MessageId, ProposalId, Reply, UiSnapshot};

use super::*;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];
const MARK: &str = "zebra-marker";
/// Every caller that is not the window.
const OTHERS: [Caller; 4] = [Caller::Internal, Caller::Seat, Caller::Read, Caller::Checker];

impl State {
    /// `cmd` as `caller` gives it.
    pub(super) fn ask(&mut self, caller: Caller, cmd: Command) -> Result<Reply, molt_core::MoltError> {
        self.caller = caller;
        let r = self.dispatch(cmd);
        self.caller = Caller::Internal;
        r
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

fn chat(channel: Option<ChannelRef>) -> Command {
    Command::ReadState { surface: Surface::Chat, channel, view: None }
}

fn receipted(st: &State, id: MessageId) -> bool {
    st.chat.iter().any(|m| m.id == id && m.read_by.contains("a"))
}

/// The thread, a card's discussion and a vote note, which is a message there.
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
    assert!(said.iter().all(|m| receipted(w.st("a"), *m)));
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
