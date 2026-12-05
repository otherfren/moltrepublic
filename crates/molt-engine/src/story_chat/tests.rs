//! Robo-Scrum S6 (`docs_archive/robo_scrum/robo_scrum_plan.md` D2, §6): the story chat is the
//! reserved topic `story:<id>`, opened from the story, titled by the board.

use molt_core::board_fold::{short_id, GENERAL_BOARD_ID};
use molt_core::board_view::{story_topic, BoardView};
use molt_core::{
    ChainChange, ChannelInfo, ChannelRef, ChatMessage, Command, EventEnvelope, MessageId, MoltError, Reply, Surface,
    WorkspaceEvent,
};
use serde_json::{json, Value};

use crate::chain::test_support::{genesis_seat, Builder};

fn id(n: u32) -> String {
    format!("{n:08x}{}", "0".repeat(24))
}

fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

fn story(n: u32, title: &str) -> Value {
    json!({"act": "story_add", "id": id(n), "board": GENERAL_BOARD_ID, "title": title})
}

fn republic() -> Builder {
    Builder::new_with_features(&["a", "b", "c"], 2, &["quests"], false)
}

fn apply(b: &mut Builder, s: &mut crate::State, pid: u64, acts: Vec<Value>) {
    let block = b.commit(
        ChainChange::Applied { proposal_id: pid, surface: Surface::Quests, payload: pkg(acts) },
        &["a", "b"],
    );
    s.receive_block(block);
}

fn topic(n: u32) -> ChannelRef {
    ChannelRef::Topic { name: story_topic(&id(n)) }
}

fn open(s: &mut crate::State, n: u32) -> Result<ChannelInfo, MoltError> {
    match s.handle(Command::BoardStoryChat { story: id(n) })? {
        Reply::StoryChat { channel } => Ok(channel),
        other => panic!("unexpected: {other:?}"),
    }
}

fn say(s: &mut crate::State, channel: ChannelRef) -> Result<Reply, MoltError> {
    s.handle(Command::Chat { body: "hi".into(), quote: None, channel })
}

fn named(name: &str) -> ChannelRef {
    ChannelRef::Topic { name: name.into() }
}

fn channel(s: &crate::State, c: &ChannelRef) -> Option<ChannelInfo> {
    s.snapshot(Surface::Chat, None, None).channels.into_iter().find(|i| i.channel == *c)
}

fn board(s: &mut crate::State) -> BoardView {
    s.refresh_board_cache();
    serde_json::from_value(s.snapshot(Surface::Quests, None, None).board.expect("board")).expect("a BoardView")
}

fn chat_of(v: &BoardView, n: u32) -> Option<String> {
    v.stories.iter().find(|x| x.id == id(n)).expect("story").chat.clone()
}

fn fault(r: Result<impl std::fmt::Debug, MoltError>) -> String {
    match r {
        Err(MoltError::BadPayload(m)) => m,
        other => panic!("expected a refusal: {other:?}"),
    }
}

/// A peer's message landing through the wire door.
fn wire(s: &mut crate::State, seq: u64, channel: ChannelRef) {
    let msg = ChatMessage::text(MessageId([u8::try_from(seq).expect("small"); 16]), "a", "x", crate::now_secs())
        .with_channel(channel);
    let env = EventEnvelope { prev_seq: 0, seq, ts: 1, by: "a".to_string(), body: WorkspaceEvent::Chat(msg) };
    s.cmd_net_delivered("a".to_string(), env, None).expect("delivered");
}

#[test]
fn the_chat_opens_from_a_story_and_a_second_open_returns_the_same_thread() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(&mut b, &mut s, 1, vec![story(1, "one")]);

    let first = open(&mut s, 1).expect("opens");
    assert_eq!(first.channel, topic(1));
    assert_eq!((first.count, first.story.as_deref(), first.title.as_str()), (0, Some(id(1).as_str()), "one"));
    assert_eq!(chat_of(&board(&mut s), 1), None, "no thread before the first message");

    say(&mut s, topic(1)).expect("the first message creates the thread");
    let again = open(&mut s, 1).expect("opens again");
    assert_eq!((again.channel.clone(), again.count), (topic(1), 1));
    assert_eq!(channel(&s, &topic(1)).expect("listed"), again);
    assert_eq!(chat_of(&board(&mut s), 1), Some(topic(1).storage_key()));

    assert!(matches!(s.handle(Command::BoardStoryChat { story: id(9) }), Err(MoltError::BadPayload(_))));
    assert!(matches!(s.handle(Command::BoardStoryChat { story: "x".into() }), Err(MoltError::BadPayload(_))));
}

#[test]
fn an_ordinary_topic_cannot_take_a_story_name() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(&mut b, &mut s, 1, vec![story(1, "one")]);
    for odd in ["story:plan", "Story: plan", " STORY:x", &format!("story:{}", "AB".repeat(16))] {
        assert_eq!(fault(say(&mut s, named(odd))), "reserved topic name", "{odd}");
    }
    assert_eq!(fault(say(&mut s, topic(2))), "unknown story");
    say(&mut s, named("stories")).expect("an ordinary name");
    say(&mut s, topic(1)).expect("the story's own topic");
}

#[test]
fn a_story_topic_from_the_wire_is_ordinary_when_its_id_names_no_story() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(&mut b, &mut s, 1, vec![story(1, "one")]);
    wire(&mut s, 1, topic(2));
    wire(&mut s, 2, named("story:plan"));
    wire(&mut s, 3, topic(1));

    let stray = channel(&s, &topic(2)).expect("accepted like any topic");
    assert_eq!((stray.story, stray.title), (None, short_id(&id(2))));
    let odd = channel(&s, &named("story:plan")).expect("accepted like any topic");
    assert_eq!((odd.story, odd.title.as_str()), (None, ""));
    let own = channel(&s, &topic(1)).expect("the story chat");
    assert_eq!((own.story.as_deref(), own.title.as_str()), (Some(id(1).as_str()), "one"));
    say(&mut s, named("story:plan")).expect("an existing thread takes a reply");
}

#[test]
fn the_title_follows_the_story() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(&mut b, &mut s, 1, vec![story(1, "one")]);
    say(&mut s, topic(1)).expect("speech");
    apply(&mut b, &mut s, 2, vec![json!({"act": "story_set", "id": id(1), "fields": {"title": "two"}})]);
    assert_eq!(channel(&s, &topic(1)).expect("listed").title, "two");
}

#[test]
fn a_closed_story_keeps_its_thread_but_opens_no_new_one() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(&mut b, &mut s, 1, vec![story(1, "one"), story(2, "two")]);
    say(&mut s, topic(1)).expect("speech");
    apply(
        &mut b,
        &mut s,
        2,
        vec![
            json!({"act": "story_close", "id": id(1), "verdict": "discarded"}),
            json!({"act": "story_close", "id": id(2), "verdict": "discarded"}),
        ],
    );
    assert_eq!(open(&mut s, 1).expect("still readable").count, 1);
    say(&mut s, topic(1)).expect("the thread lives on its own lifecycle");
    assert_eq!(fault(open(&mut s, 2)), "story closed");
    assert_eq!(fault(say(&mut s, topic(2))), "story closed");
}

#[test]
fn a_removed_story_leaves_its_thread_ordinary_and_a_reused_id_inherits_nothing() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(&mut b, &mut s, 1, vec![story(1, "one")]);
    say(&mut s, topic(1)).expect("speech");
    apply(&mut b, &mut s, 2, vec![json!({"act": "story_remove", "id": id(1)})]);
    let left = channel(&s, &topic(1)).expect("the thread stays as an ordinary topic");
    assert_eq!((left.story, left.title), (None, short_id(&id(1))));
    assert_eq!(fault(open(&mut s, 1)), "unknown story");

    apply(&mut b, &mut s, 3, vec![story(1, "reused")]);
    assert_eq!(chat_of(&board(&mut s), 1), None, "the reused id has no chat");
    let left = channel(&s, &topic(1)).expect("listed");
    assert_eq!((left.story, left.title), (None, short_id(&id(1))), "the old thread is not the new story's");
    assert_eq!(fault(open(&mut s, 1)), "story chat unavailable");

    // a refold reaches the same verdict
    s.board_cache = None;
    assert_eq!(chat_of(&board(&mut s), 1), None);
}

#[test]
fn a_removed_board_takes_its_story_chats_along() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(
        &mut b,
        &mut s,
        1,
        vec![
            json!({"act": "board_add", "id": id(5), "title": "b", "state": "planning"}),
            json!({"act": "story_add", "id": id(1), "board": id(5), "title": "one"}),
        ],
    );
    say(&mut s, topic(1)).expect("speech");
    apply(&mut b, &mut s, 2, vec![json!({"act": "board_remove", "id": id(5)})]);
    apply(&mut b, &mut s, 3, vec![story(1, "reused")]);
    assert_eq!(channel(&s, &topic(1)).expect("listed").story, None);
    assert_eq!(fault(open(&mut s, 1)), "story chat unavailable");
}

fn forget(s: &mut crate::State, c: &ChannelRef) {
    let ChannelRef::Topic { name } = c else { panic!("a topic") };
    s.handle(Command::ThreadForget { name: name.clone() }).expect("forgotten");
}

/// A forgotten thread is still alive: a post brings it back, as on any topic.
#[test]
fn a_forgotten_live_thread_takes_a_post_like_any_topic() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(&mut b, &mut s, 1, vec![story(1, "one")]);
    say(&mut s, topic(1)).expect("speech");
    apply(&mut b, &mut s, 2, vec![json!({"act": "story_close", "id": id(1), "verdict": "done"})]);
    forget(&mut s, &topic(1));
    assert!(channel(&s, &topic(1)).is_none(), "forgotten here");
    assert_eq!(open(&mut s, 1).expect("the live thread opens").channel, topic(1));
    say(&mut s, topic(1)).expect("the closed story's live thread takes a post");
    assert_eq!(channel(&s, &topic(1)).expect("back").count, 1, "only the newer message");

    wire(&mut s, 1, named("story:plan"));
    forget(&mut s, &named("story:plan"));
    say(&mut s, named("story:plan")).expect("a forgotten wire topic comes back");
}

#[test]
fn the_share_door_refuses_a_reserved_name_and_rechecks_at_the_post() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(&mut b, &mut s, 1, vec![story(1, "one")]);
    let share = |channel| Command::ShareFile { path: "/nonexistent/a.txt".into(), channel };
    assert_eq!(fault(s.handle(share(named("Story: x")))), "reserved topic name");
    assert_eq!(fault(s.handle(share(topic(2)))), "unknown story");

    // closed while the hash ran: the post refuses instead of opening a thread
    apply(&mut b, &mut s, 2, vec![json!({"act": "story_close", "id": id(1), "verdict": "done"})]);
    let posted = s.cmd_net_file_shared(
        "a.txt".into(),
        3,
        "TXT".into(),
        1,
        "ab".repeat(32),
        "/nonexistent/a.txt".into(),
        topic(1),
        MessageId([7; 16]),
        (String::new(), 0, String::new()),
    );
    assert_eq!(fault(posted), "story closed");
    assert!(channel(&s, &topic(1)).is_none(), "no thread opened");
}

#[test]
fn an_uppercase_id_opens_and_a_cased_prefix_is_refused() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    let hex = "ab".repeat(16);
    apply(&mut b, &mut s, 1, vec![json!({"act": "story_add", "id": hex, "board": GENERAL_BOARD_ID, "title": "x"})]);
    let opened = s.handle(Command::BoardStoryChat { story: hex.to_uppercase() }).expect("opens");
    assert!(matches!(opened, Reply::StoryChat { channel } if channel.channel == named(&format!("story:{hex}"))));
    assert_eq!(fault(say(&mut s, named(&format!("Story:{hex}")))), "reserved topic name");
}

#[test]
fn a_voided_removal_marks_nothing_gone() {
    let mut b = republic();
    let mut s = genesis_seat("b", &b, b.blocks.clone());
    apply(
        &mut b,
        &mut s,
        1,
        vec![json!({"act": "board_add", "id": id(5), "title": "b", "state": "planning"}), story(1, "one"),
            json!({"act": "story_add", "id": id(2), "board": id(5), "title": "two"})],
    );
    let unknown = json!({"act": "story_close", "id": id(99), "verdict": "done"});
    apply(&mut b, &mut s, 2, vec![json!({"act": "story_remove", "id": id(1)}), unknown.clone()]);
    apply(&mut b, &mut s, 3, vec![json!({"act": "board_remove", "id": id(5)}), unknown]);
    s.refresh_board_cache();
    assert!(s.board_void(2).is_some() && s.board_void(3).is_some(), "both void");
    assert!(s.board_state().gone.is_empty());
    open(&mut s, 1).expect("one keeps its chat");
    open(&mut s, 2).expect("two keeps its chat");
}

/// The removal is remembered by a real refold after a reopen, from the
/// log and from the snapshot alike.
#[test]
fn a_reused_id_stays_without_a_chat_across_a_reopen() {
    let mut b = republic();
    for (pid, acts) in [
        (1, vec![story(1, "one")]),
        (2, vec![json!({"act": "story_remove", "id": id(1)})]),
        (3, vec![story(1, "reused")]),
    ] {
        b.commit(ChainChange::Applied { proposal_id: pid, surface: Surface::Quests, payload: pkg(acts) }, &["a", "b"]);
    }
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "b", &["a", "b", "c"]);
    for snapshot in [false, true] {
        s = crate::tests::reopen_chain_signer(s, &dir, &b, "b", snapshot);
        assert_eq!(board(&mut s).stories.len(), 1, "the reused story is on the board");
        assert_eq!(fault(open(&mut s, 1)), "story chat unavailable", "snapshot {snapshot}");
    }
}
