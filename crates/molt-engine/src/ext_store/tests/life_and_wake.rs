// SPDX-License-Identifier: GPL-3.0-or-later

//! What follows a request outside the store: its thread, its votes' chats
//! and the wake reason `external`.

use molt_core::board_view::request_topic;
use molt_core::wake::WakeAction;
use molt_core::{ChannelInfo, ChannelRef, ChatKind, ChatMessage, Command, EventEnvelope, MessageId, ProposalId, ProposalState, ThreadOp};

use super::*;

const DAY: u64 = 86_400;
/// Older than any window.
const OLD: u64 = 100 * DAY;

fn topic(name: String) -> ChannelRef {
    ChannelRef::Topic { name }
}

fn patch(id: u64) -> ChannelRef {
    ChannelRef::Patch { id: ProposalId(id) }
}

/// A message `age` seconds old, applied as the log would.
fn land(st: &mut State, n: u8, age: u64, channel: ChannelRef, op: Option<ThreadOp>) -> MessageId {
    let (id, ts) = (MessageId([n; 16]), crate::now_secs() - age);
    let mut msg = ChatMessage::text(id, "a", "x", ts).with_channel(channel);
    if let Some(op) = op {
        msg = msg.with_kind(ChatKind::System).with_thread_op(op);
    }
    let seq = 500 + u64::from(n);
    st.apply(&EventEnvelope { prev_seq: 0, seq, ts, by: "a".to_string(), body: WorkspaceEvent::Chat(msg) });
    id
}

fn sees(st: &State, id: MessageId) -> bool {
    st.chat_visible().any(|m| m.id == id)
}

fn info(st: &State, channel: &ChannelRef) -> Option<ChannelInfo> {
    st.chat_channels().into_iter().find(|i| i.channel == *channel)
}

fn compact(st: &mut State) {
    let now = crate::now_secs();
    st.compact_chat_at(st.compaction_cutoff(now), now);
}

fn holds(st: &State, id: MessageId) -> bool {
    st.chat.iter().any(|m| m.id == id)
}

impl World {
    /// `name` runs a wake command for `on`, with no rest.
    pub(super) fn arm(&mut self, name: &str, on: &[&str]) {
        let st = self.st(name);
        // the wake alone; with the check on: tests/check.rs
        st.session.settings.consulate_check = false;
        st.session.active_workspace = "w-store".to_string();
        let s = &mut st.session.settings;
        s.poke_wake_command = "true".to_string();
        (s.wake_min_interval_secs, s.wake_external_min_interval_secs) = (0, 0);
        s.wake_on = on.iter().map(|r| (*r).to_string()).collect();
    }

    /// The wakes `name` fired since the last look.
    pub(super) fn wakes(&mut self, name: &str) -> Vec<String> {
        let st = self.st(name);
        for _ in 0..3 {
            crate::wake::await_idle(st);
            st.wake_tick();
        }
        crate::wake::await_idle(st);
        std::mem::take(&mut st.wake.log)
    }

    /// A card of `from` reaches the others.
    pub(super) fn propose(&mut self, from: &str, payload: &Value) -> u64 {
        self.next += 1;
        let id = self.next;
        for s in self.seats.iter_mut().filter(|s| s.up && s.name != from) {
            let body = WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Consulate, payload: payload.clone() };
            wire(&mut s.st, from, 2_000 + id, body);
            assert!(s.st.proposals.contains_key(&id), "{} took the card", s.name);
        }
        id
    }

    /// An answer to `id` stored by `a`; its vote's payload.
    pub(super) fn answered(&mut self, id: &str) -> Value {
        let c = self.content(id, "a", 1, "an answer");
        let version = c.version.clone();
        self.st("a").ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
        self.run(3);
        answer(self, id, &version)
    }

    fn withdraw(&mut self, id: &str) {
        let cancel = self.cancel(id, "a");
        self.st("a").ext_put_local(vec![cancel]).expect("kept");
        self.run(6);
    }

    /// Withdrawn, and past its retention.
    fn delete(&mut self, id: &str) {
        self.withdraw(id);
        self.skip(RETENTION + 10);
        for name in ABC {
            assert!(self.open(name).shelf.tomb(&hash_of(id)).is_some(), "{name}");
        }
    }
}

const ALL: [&str; 11] = molt_core::wake::WAKE_REASONS;
const INSIDE: [&str; 4] = ["poked", "vote_pending", "board", "wait_due"];

// --- threads -----------------------------------------------------------------

#[test]
fn a_request_thread_outlives_the_silence_window() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let vote = w.answered(&id);
    let card = w.propose("a", &vote);
    let own = w.propose("a", &mode(1, "off", 1));
    let st = w.st("b");
    let thread = topic(request_topic(&id));
    let talk = land(st, 1, OLD, thread.clone(), None);
    let closed = land(st, 2, OLD - 1, thread.clone(), Some(ThreadOp::Close));
    let voted = land(st, 3, OLD, patch(card), None);
    let others = [land(st, 4, OLD, topic("plan".into()), None), land(st, 5, OLD, patch(own), None), land(st, 6, OLD, ChannelRef::Group, None)];
    compact(st);
    for m in [talk, closed, voted] {
        assert!(sees(st, m) && holds(st, m), "{m} stays");
    }
    for m in others {
        assert!(!sees(st, m) && !holds(st, m), "{m} ages as ever");
    }
    let i = info(st, &thread).expect("listed");
    assert_eq!((i.count, i.closed, i.expires_at, i.complete_since), (2, false, 0, 0), "a close line closes nothing");
    assert_eq!(i.title, format!("#{} · {}", &id[..8], &w.key.id()[..4]), "ids, not the client's words");
}

#[test]
fn a_thread_and_its_vote_chats_go_with_the_request() {
    let mut w = World::new(&ABC);
    let (id, other) = (w.submit("a", "one", "text"), w.submit("a", "two", "text"));
    w.run(6);
    let now = w.now;
    let st = w.st("b");
    for (n, request) in [(70, &id), (71, &other)] {
        let vote = json!({ "op": "discard", "request": request });
        let mut p = ProposalRecord::new(Surface::Consulate, vote, "a".into());
        (p.state, p.declined_at) = (ProposalState::Rejected, 1);
        st.proposals.insert(n, p);
    }
    // a message of the republic's own names itself
    let message = json!({ "op": "message", "id": id });
    st.proposals.insert(72, ProposalRecord::new(Surface::Consulate, message, "a".into()));
    let gone = [land(st, 1, 5, topic(request_topic(&id)), None), land(st, 2, 5, patch(70), None), land(st, 3, 5, patch(72), None)];
    let kept = [land(st, 4, 5, topic(request_topic(&other)), None), land(st, 5, 5, patch(71), None)];
    assert_eq!(st.retire_decided_cards(u64::MAX, now), 0, "a held request keeps its rejected cards");
    // the daily round just ran
    w.st("b").compacted_at = now + RETENTION;
    w.delete(&id);
    let now = w.now;
    let st = w.st("b");
    assert!(st.compaction_due(now), "the disk follows at the next beat");
    for m in gone {
        assert!(!sees(st, m) && holds(st, m), "out of the view at once");
    }
    assert_eq!(st.retire_decided_cards(u64::MAX, now), 0, "the card still ties its chat to the request");
    compact(st);
    assert!(gone.iter().all(|m| !holds(st, *m)), "and off the disk without a grace");
    assert_eq!(st.retire_decided_cards(u64::MAX, now), 2, "the message's card was closed with it");
    assert!(kept.iter().all(|m| sees(st, *m) && holds(st, *m)) && st.proposals.contains_key(&71));
}

#[test]
fn a_request_thread_opens_on_a_held_request_and_is_nobodys_to_close() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _in = rt.enter();
    let name = request_topic(&id);
    let send = |st: &mut State, name: &str| {
        st.handle(Command::Chat { body: "hm".into(), quote: None, channel: topic(name.to_string()) }).map_err(|e| e.to_string())
    };
    let st = w.st("b");
    assert_eq!(st.request_thread(&id).expect("named").count, 0);
    for (bad, why) in [
        (request_topic(&"0".repeat(64)), "unknown request"),
        ("request:x".to_string(), "reserved topic name"),
        (name.to_uppercase(), "reserved topic name"),
    ] {
        assert!(send(st, &bad).expect_err("refused").contains(why), "{bad}");
    }
    send(st, &name).expect("a held request");
    assert_eq!(st.request_thread(&id).expect("there").count, 1);
    for cmd in [
        Command::ThreadClose { name: name.clone() },
        Command::ThreadReopen { name: name.clone() },
        Command::ThreadForget { name: name.clone() },
    ] {
        assert!(st.handle(cmd).expect_err("refused").to_string().contains("ends with the request"));
    }
    drop(rt);
    w.delete(&id);
    let st = w.st("b");
    assert!(send(st, &name).expect_err("refused").contains("request deleted"));
    assert!(st.request_thread(&id).is_err());
}

/// A message is a root like a request: draft thread and vote chat go with it.
#[test]
fn a_message_has_a_thread_of_its_own() {
    let mut w = World::new(&ABC);
    let id = w.write("a", 1);
    w.run(6);
    let vote = messages::send(&w, &id);
    let card = w.propose("a", &vote);
    let st = w.st("b");
    let channel = match st.dispatch(Command::ConsulateThread { request: id.clone() }).expect("named") {
        molt_core::Reply::TaskChat { channel } => channel,
        other => panic!("{other:?}"),
    };
    assert_eq!((channel.channel, channel.count), (topic(request_topic(&id)), 0));
    let said = [land(st, 1, OLD, topic(request_topic(&id)), None), land(st, 2, OLD, patch(card), None)];
    assert!(said.iter().all(|m| sees(st, *m)), "older than the window, and kept");
    let other = format!("{}{}", &id[..32], "0".repeat(32));
    for bad in [other, id.to_uppercase(), id[..32].to_string(), String::new()] {
        assert!(st.dispatch(Command::ConsulateThread { request: bad.clone() }).is_err(), "{bad}");
    }
    // its card voted down, it is dropped
    for name in ["b", "c"] {
        w.st(name).proposals.get_mut(&card).expect("card").state = ProposalState::Rejected;
    }
    w.skip(2 * DAY);
    w.skip(RETENTION + 10);
    let st = w.st("b");
    assert!(st.ext.open.as_ref().expect("open").shelf.root(&hash_of(&id)).is_none(), "gone");
    assert!(said.iter().all(|m| !sees(st, *m)));
    assert!(st.dispatch(Command::ConsulateThread { request: id }).is_err());
}

#[test]
fn a_share_lives_with_the_thread_it_is_in() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let st = w.st("b");
    let share = land(st, 1, OLD, topic(request_topic(&id)), None);
    let plain = land(st, 2, OLD, topic("plan".into()), None);
    let fresh = land(st, 3, 5, topic(request_topic(&id)), None);
    assert!(!st.share_expired(&share) && st.share_expired(&plain));
    w.delete(&id);
    let st = w.st("b");
    assert!(st.share_expired(&share) && st.share_expired(&fresh));
}

/// Until the store knows what the others hold, a thread is not judged.
#[test]
fn a_store_not_caught_up_drops_no_thread() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let talk = land(w.st("b"), 1, OLD, topic(request_topic(&id)), None);
    let stray = land(w.st("b"), 2, OLD, topic(request_topic(&"1".repeat(64))), None);
    let st = w.st("b");
    assert!(sees(st, talk) && !sees(st, stray), "a thread of nothing known ages");
    w.lose_store("b");
    let st = w.st("b");
    compact(st);
    assert!(sees(st, talk) && sees(st, stray));
    w.run(130);
    let st = w.st("b");
    assert!(st.ext_synced());
    assert!(sees(st, talk) && !sees(st, stray));
    let i = info(st, &topic(request_topic(&id))).expect("listed");
    assert!(i.complete_since >= T0, "it may lack what was said before");
}

// --- the wake ----------------------------------------------------------------

#[test]
fn an_external_vote_wakes_no_seat_without_it() {
    let mut w = World::new(&ABC);
    w.arm("b", &INSIDE);
    w.arm("c", &ALL);
    let id = w.submit("a", "one", "text");
    w.run(6);
    assert!(w.wakes("b").is_empty());
    assert_eq!(w.wakes("c"), ["external"], "a new request");
    let since = w.life("c", &id).expect("held").since;
    assert!(w.st("b").read_actions().is_empty());
    assert_eq!(w.st("c").read_actions(), [WakeAction::Request { request: id.clone(), customer: None, since }]);

    let vote = w.answered(&id);
    let card = w.propose("a", &vote);
    assert!(w.wakes("b").is_empty(), "nor a vote on it");
    w.st("b").maybe_wake_pending("open");
    assert!(w.wakes("b").is_empty(), "nor at the next start");
    assert!(w.st("b").read_actions().is_empty());
    assert_eq!(w.wakes("c"), ["external"]);
    let listed = w.st("c").read_actions();
    assert!(matches!(listed[..], [WakeAction::Vote { proposal, external: true, .. }] if proposal == card), "{listed:?}");

    // the republic's own business is an ordinary vote
    w.propose("a", &mode(1, "off", 1));
    assert_eq!((w.wakes("b"), w.wakes("c")), (vec!["vote_pending".to_string()], vec!["vote_pending".to_string()]));
}

#[test]
fn a_withdrawal_wakes_and_a_repeat_does_not() {
    let mut w = World::new(&["a", "b", "c", "d"]);
    w.arm("b", &ALL);
    // two asleep: nobody settles the withdrawal
    for name in ["c", "d"] {
        let i = w.at(name);
        w.seats[i].up = false;
    }
    let id = w.submit("a", "one", "text");
    w.run(6);
    assert_eq!(w.wakes("b"), ["external"]);
    let (r, intake) = (w.request("one", "text"), w.intake(&id, "a", w.now, 0));
    w.send("a", "b", &[ExtRecord::Request(r), intake]);
    let vote = w.answered(&id);
    w.run(130);
    assert!(w.wakes("b").is_empty(), "neither a repeat nor an answer's text");
    w.propose("a", &vote);
    assert_eq!(w.wakes("b"), ["external"]);
    w.withdraw(&id);
    assert!(w.life("b", &id).expect("held").closed.is_none());
    assert_eq!(w.wakes("b"), ["external"], "the withdrawal");
    let listed = w.st("b").read_actions();
    assert!(listed.iter().any(|a| matches!(a, WakeAction::Request { .. })), "{listed:?}");
}

#[test]
fn what_is_caught_up_or_closed_wakes_nobody() {
    let mut w = World::new(&ABC);
    w.arm("c", &ALL);
    let id = w.submit("a", "one", "text");
    let done = w.submit("a", "two", "text");
    w.run(6);
    assert_eq!(w.wakes("c"), ["external"]);
    // an empty store fills
    w.lose_store("c");
    w.run(130);
    assert!(w.st("c").ext_synced() && w.life("c", &id).is_some());
    assert!(w.wakes("c").is_empty(), "caught up");
    // an answered request that arrives late
    let i = w.at("c");
    w.seats[i].up = false;
    let late = w.submit("a", "three", "text");
    w.run(6);
    w.seats[i].up = true;
    let payload = discard(&w, &late);
    w.commit(payload);
    w.run(SUMMARY_SECS + 100);
    assert!(w.life("c", &late).expect("held").closed.is_some());
    assert!(w.wakes("c").is_empty(), "it came closed");
    // a vote on a closed request
    let payload = discard(&w, &done);
    w.commit(payload);
    w.run(3);
    w.propose("a", &answer(&w, &done, &"2".repeat(64)));
    assert!(w.wakes("c").is_empty(), "nothing to decide");
}

#[test]
fn the_daily_budget_holds() {
    let mut w = World::new(&ABC);
    w.arm("b", &ALL);
    w.st("b").session.settings.wake_external_daily_max = 2;
    let mut fired = 0;
    for n in 0..4 {
        w.submit("a", &format!("r{n}"), "text");
        w.run(6);
        fired += w.wakes("b").len();
        if n == 1 {
            // the count is on the disk, not only here
            let st = w.st("b");
            let keys: Vec<String> = st.wake.fired.iter().cloned().chain(st.wake.budget.key("external:")).collect();
            st.wake.reset_workspace();
            assert_eq!(st.wake.budget, Default::default());
            st.wake.adopt_fired(keys);
        }
    }
    assert_eq!(fired, 2);
    w.st("b").wake_trigger("board", "");
    assert_eq!(w.wakes("b"), ["board"], "other reasons fire");
    // T0 is 08:00 UTC
    w.skip(16 * 3_600);
    assert_eq!(w.wakes("b"), ["external"], "a new day");
}

#[test]
fn the_budget_survives_a_restart() {
    let mut w = World::new(&ABC);
    w.arm("b", &ALL);
    w.submit("a", "one", "text");
    w.run(6);
    assert_eq!(w.wakes("b"), ["external"]);
    let (i, now) = (w.at("b"), w.now);
    let spent = w.seats[i].st.wake.budget;
    assert_ne!(spent, Default::default());
    let st = std::mem::replace(&mut w.seats[i].st, crate::tests::plain_state());
    let _in = w._rt.enter();
    let back = crate::wake::tests::reopened(st, &w.seats[i]._tmp, &w.seats[i].dir, now);
    assert_eq!(back.wake.budget, spent);
    assert!(back.wake.fired.is_empty(), "no time conditional's key");
}

#[test]
fn external_rests_on_its_own() {
    let mut w = World::new(&ABC);
    w.arm("b", &ALL);
    w.st("b").session.settings.wake_external_min_interval_secs = 900;
    w.submit("a", "one", "text");
    w.run(6);
    assert_eq!(w.wakes("b"), ["external"]);
    let second = w.submit("a", "two", "text");
    w.run(6);
    w.st("b").wake_trigger("poked", "a");
    assert_eq!(w.wakes("b"), ["poked"], "the poke does not wait for it");
    w.skip(900);
    assert_eq!(w.wakes("b"), ["external"]);
    // what was dealt with meanwhile wakes nobody
    let third = w.submit("a", "three", "text");
    w.run(6);
    assert!(w.wakes("b").is_empty());
    for id in w.open("b").shelf.roots().map(|(id, _)| hex::encode(id)).collect::<Vec<_>>() {
        let payload = discard(&w, &id);
        w.commit(payload);
    }
    w.skip(900);
    assert!(w.closed("b", &second).is_some() && w.closed("b", &third).is_some());
    assert!(w.wakes("b").is_empty());
    // switched off while one waits
    w.submit("a", "four", "text");
    w.st("b").session.settings.wake_external_min_interval_secs = 100_000;
    w.run(6);
    assert!(w.wakes("b").is_empty());
    let s = &mut w.st("b").session.settings;
    s.wake_external_min_interval_secs = 0;
    s.wake_on = INSIDE.map(str::to_string).to_vec();
    assert!(w.wakes("b").is_empty(), "the member's word holds at once");
}
