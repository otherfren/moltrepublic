//! Robo-Scrum S6 (`docs/06_robo_scrum.md` D2, §6): the story chat is the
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
