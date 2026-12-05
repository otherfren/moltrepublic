// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **Robo-Scrum S2 keystone** (`docs_archive/robo_scrum/robo_scrum_plan.md` §5): two real
//! engines of a 2-of-2 republic run board packages through the real
//! governance path. Both serve the same board, a package the fold voids is
//! void on both, and after a checkpoint cut the fold re-runs over the
//! archive plus the new blocks to the same board.

mod common;

use common::{adopt_relay, engine, read_session, wait_for};
use std::time::Duration;

use molt_core::board_fold::{StoryStatus, GENERAL_BOARD_ID};
use molt_core::board_marks::Mark;
use molt_core::board_view::BoardView;
use molt_core::{Command, Reply, Surface};
use molt_engine::WalletHandle;
use nostr_relay_builder::MockRelay;
use serde_json::{json, Value};

/// A real 2-of-2 republic with the board: `a` founds, `b` joins.
async fn found_pair(root: &std::path::Path, url: &str) -> (WalletHandle, WalletHandle) {
    let a = engine(&root.join("founder"));
    adopt_relay(&a, url).await;
    a.execute(Command::CreateStart {
        name: "a".to_string(),
        member: "a".to_string(),
        members: 2,
        threshold: 2,
        relays: Vec::new(),
    })
    .await
    .expect("create start");
    let s = wait_for(&a, "the seat link", |s| {
        !s.create.seats.is_empty()
            && molt_engine::FoundingInvite::parse(&s.create.seats[0].link).is_ok()
    })
    .await;
    let link = s.create.seats[0].link.clone();

    let b = engine(&root.join("member"));
    adopt_relay(&b, url).await;
    b.execute(Command::JoinStart {
        invite: link,
        member: "b".to_string(),
        relays: Vec::new(),
    })
    .await
    .expect("join start");
    wait_for(&a, "the join", |s| s.create.can_propose).await;
    a.execute(Command::CreatePropose {
        name: "a".to_string(),
        agenda: String::new(),
        features: vec!["quests".to_string()],
    })
    .await
    .expect("charter proposed");
    let seed = read_session(&a).await.create.seed.clone();
    a.execute(Command::ConfirmSeedBackup { phrase: seed })
        .await
        .expect("founder backup confirm");
    wait_for(&b, "the charter", |s| s.join.awaiting_ratify).await;
    b.execute(Command::JoinConfirmCharter).await.expect("ratify");
    let seed = read_session(&b).await.join.seed.clone();
    b.execute(Command::ConfirmSeedBackup { phrase: seed })
        .await
        .expect("joiner backup confirm");
    wait_for(&a, "the seal", |s| s.create.run.outcome == 1).await;
    a.execute(Command::CreateFinish).await.expect("create finish");
    wait_for(&b, "the join seal", |s| s.join.run.outcome == 1 && !s.join.sealed_id.is_empty()).await;
    b.execute(Command::JoinFinish).await.expect("join finish");
    wait_for(&b, "the joiner to enter", |s| {
        s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()
    })
    .await;
    (a, b)
}

/// `a` proposes; the reply's minted ids.
async fn propose(a: &WalletHandle, payload: Value) -> (u64, Vec<String>) {
    match a
        .execute(Command::Propose { surface: Surface::Quests, payload })
        .await
        .expect("propose")
    {
        Reply::Proposed { id, minted, .. } => (id.0, minted),
        other => panic!("unexpected: {other:?}"),
    }
}

/// `b` co-signs once the card reached it; the 2-of-2 seals it.
async fn approve(b: &WalletHandle, id: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while b
        .execute(Command::Approve {
            proposal: molt_core::ProposalId(id),
            note: None,
        })
        .await
        .is_err()
    {
        assert!(tokio::time::Instant::now() < deadline, "proposal {id} never reached b");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn snapshot(w: &WalletHandle) -> molt_core::SurfaceSnapshot {
    match w
        .execute(Command::ReadState {
            surface: Surface::Quests,
            channel: None,
            view: None,
        })
        .await
        .expect("read quests")
    {
        Reply::State(s) => s,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn board(w: &WalletHandle) -> BoardView {
    let v = snapshot(w).await.board.expect("the quests read carries the board");
    serde_json::from_value(v).expect("a BoardView")
}

/// Both seats' boards once both reached `rev`.
async fn boards_at(a: &WalletHandle, b: &WalletHandle, rev: u64) -> (BoardView, BoardView) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let (x, y) = (board(a).await, board(b).await);
        if x.rev == rev && y.rev == rev {
            return (x, y);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for rev {rev}: a {} b {}",
            x.rev,
            y.rev
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn pkg(summary: &str, base_rev: u64, acts: Value) -> Value {
    json!({"op": "board_ops", "summary": summary, "base_rev": base_rev, "acts": acts})
}

async fn void_of(w: &WalletHandle, id: u64) -> Option<String> {
    snapshot(w)
        .await
        .accepted
        .iter()
        .find(|p| p.id.0 == id)
        .and_then(|p| p.void.clone())
}

fn status(v: &BoardView, story: &str) -> StoryStatus {
    v.stories.iter().find(|s| s.id == story).expect("story").status
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_seats_share_the_board_and_its_voids_across_a_cut() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(&tmp.path().join("workspaces"), &url).await;
    let g = GENERAL_BOARD_ID;

    let (p1, minted) = propose(
        &a,
        pkg(
            "plan",
            0,
            json!([
                {"act": "board_set", "id": g, "fields": {"state": "execution"}},
                {"act": "story_add", "ref": "one", "board": g, "title": "one", "tasks": [{"title": "t"}]},
                {"act": "story_add", "board": g, "title": "two", "waits_for": ["@one"]}
            ]),
        ),
    )
    .await;
    let [one, _task, two] = <[String; 3]>::try_from(minted).expect("three minted ids");
    approve(&b, p1).await;
    let (x, y) = boards_at(&a, &b, 1).await;
    assert_eq!(x, y, "the board differs between the seats");
    assert_eq!(status(&x, &one), StoryStatus::InProgress);
    assert_eq!(status(&x, &two), StoryStatus::Waiting);

    // two cards that both apply now; sealed in order, the second voids
    let drop_two = pkg("drop two", 1, json!([{"act": "story_close", "id": two, "verdict": "discarded"}]));
    let (p2, _) = propose(&a, drop_two).await;
    let (p3, _) = propose(&a, pkg("rename two", 1, json!([{"act": "story_set", "id": two, "fields": {"title": "2"}}]))).await;
    approve(&b, p2).await;
    boards_at(&a, &b, 2).await;
    approve(&b, p3).await;
    let (x, y) = boards_at(&a, &b, 3).await;
    assert_eq!(x, y, "the void changed the boards differently");
    assert_eq!(status(&x, &two), StoryStatus::Discarded, "the void left two as it was");
    for w in [&a, &b] {
        let void = void_of(w, p3).await;
        assert!(void.as_deref().is_some_and(|r| r.contains("story closed")), "{void:?}");
        assert_eq!(void_of(w, p2).await, None);
    }
    let before = x;

    // the cut drops the blocks, never the board
    cut(&a, &b).await;
    let (x, y) = boards_at(&a, &b, 3).await;
    assert_eq!(x, before, "a's board moved at the cut");
    assert_eq!(y, before, "b's board moved at the cut");

    // the fold runs over the archive plus the new block
    let (p4, _) = propose(&a, pkg("one done", 3, json!([{"act": "story_close", "id": one, "verdict": "done"}]))).await;
    approve(&b, p4).await;
    let (x, y) = boards_at(&a, &b, 4).await;
    assert_eq!(x, y);
    assert_eq!(status(&x, &one), StoryStatus::Done);
    let p = x.boards.iter().find(|bd| bd.id == g).expect("general board").progress;
    assert_eq!((p.stories_done, p.stories, p.tasks_done, p.tasks), (1, 1, 1, 1));
}

async fn story_channel(w: &WalletHandle, name: &str) -> Option<molt_core::ChannelInfo> {
    match w
        .execute(Command::ReadState { surface: Surface::Chat, channel: None, view: None })
        .await
        .expect("read chat")
    {
        Reply::State(s) => s
            .channels
            .into_iter()
            .find(|c| c.channel == molt_core::ChannelRef::Topic { name: name.to_string() }),
        other => panic!("unexpected: {other:?}"),
    }
}

/// `w`'s listing of topic `name` once `pred` holds.
async fn story_channel_when(
    w: &WalletHandle,
    name: &str,
    pred: impl Fn(&molt_core::ChannelInfo) -> bool,
) -> molt_core::ChannelInfo {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(c) = story_channel(w, name).await.filter(|c| pred(c)) {
            return c;
        }
        assert!(tokio::time::Instant::now() < deadline, "{name}: {:?}", story_channel(w, name).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Robo-Scrum S6: a story chat opened and written on one seat is the same
/// story topic on the other, titled by the board there too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_story_chat_reaches_the_other_seat_titled_by_its_board() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(&tmp.path().join("workspaces"), &url).await;
    let g = GENERAL_BOARD_ID;
    let (p1, minted) = propose(&a, pkg("plan", 0, json!([{"act": "story_add", "board": g, "title": "one"}]))).await;
    let story = minted[0].clone();
    approve(&b, p1).await;
    boards_at(&a, &b, 1).await;

    let name = molt_core::board_view::story_topic(&story);
    let opened = match a.execute(Command::BoardStoryChat { story: story.clone() }).await.expect("open") {
        Reply::StoryChat { channel } => channel,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(opened.channel, molt_core::ChannelRef::Topic { name: name.clone() });
    a.execute(Command::Chat { body: "hi".into(), quote: None, channel: opened.channel.clone() })
        .await
        .expect("sent");
    let seen = story_channel_when(&b, &name, |c| c.count == 1).await;
    assert_eq!((seen.story.as_deref(), seen.title.as_str()), (Some(story.as_str()), "one"));
    assert_eq!(board(&b).await.stories[0].chat, Some(format!("topic:{name}")));

    let (p2, _) = propose(&a, pkg("rename", 1, json!([{"act": "story_set", "id": story, "fields": {"title": "two"}}]))).await;
    approve(&b, p2).await;
    story_channel_when(&b, &name, |c| c.title == "two").await;
    story_channel_when(&a, &name, |c| c.title == "two").await;

    // removed, then a cut: the fold re-runs over the archive and still
    // knows the id left, so a later story reusing it gets no chat
    let (p3, _) = propose(&a, pkg("drop", 2, json!([{"act": "story_remove", "id": story}]))).await;
    approve(&b, p3).await;
    boards_at(&a, &b, 3).await;
    cut(&a, &b).await;
    let (p4, _) = propose(&a, pkg("again", 3, json!([{"act": "story_add", "id": story, "board": g, "title": "again"}]))).await;
    approve(&b, p4).await;
    let (x, y) = boards_at(&a, &b, 4).await;
    for (w, v) in [(&a, x), (&b, y)] {
        assert_eq!((v.stories.len(), v.stories[0].chat.clone()), (1, None), "the reused id has no chat");
        let left = story_channel(w, &name).await.expect("the old thread stays a topic");
        assert_eq!(left.story, None);
        match w.execute(Command::BoardStoryChat { story: story.clone() }).await {
            Err(molt_core::MoltError::BadPayload(m)) => assert_eq!(m, "story chat unavailable"),
            other => panic!("unexpected: {other:?}"),
        }
    }
}

/// Both seats hold a checkpoint block.
async fn cut(a: &WalletHandle, b: &WalletHandle) {
    a.execute(Command::ProposeCheckpoint).await.expect("cut proposed");
    for w in [a, b] {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let cut = match w.execute(Command::ReadChain).await.expect("read chain") {
                Reply::Chain { blocks, .. } => blocks.iter().any(|v| v.kind == "checkpoint"),
                other => panic!("unexpected: {other:?}"),
            };
            if cut {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the cut never sealed");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

/// `w` marks `task` once every seat announced the capability.
async fn mark(w: &WalletHandle, task: &str, mark: Mark) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match w.execute(Command::MarkTask { task: task.to_string(), mark }).await {
            Ok(_) => return,
            Err(e) => {
                assert!(e.to_string().contains("marks need every seat"), "{e}");
                assert!(tokio::time::Instant::now() < deadline, "the capability never arrived");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// Wait until `w` shows exactly `want` on `task`.
async fn marks_on(w: &WalletHandle, task: &str, want: &[(&str, Mark)]) -> BoardView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let v = board(w).await;
        let got: Vec<(String, Mark)> = v
            .stories
            .iter()
            .flat_map(|s| &s.tasks)
            .filter(|t| t.id == task)
            .flat_map(|t| t.marks.iter().map(|m| (m.seat.clone(), m.mark)))
            .collect();
        if got.iter().map(|(s, m)| (s.as_str(), *m)).eq(want.iter().copied()) {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "marks on {task}: {got:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mark_crosses_to_the_other_seat_and_counts_on_both() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(&tmp.path().join("workspaces"), &url).await;
    let g = GENERAL_BOARD_ID;
    let (p1, minted) = propose(
        &a,
        pkg(
            "plan",
            0,
            json!([
                {"act": "board_set", "id": g, "fields": {"state": "execution"}},
                {"act": "story_add", "board": g, "title": "one", "tasks": [{"title": "t"}]}
            ]),
        ),
    )
    .await;
    let task = minted[1].clone();
    approve(&b, p1).await;
    boards_at(&a, &b, 1).await;

    mark(&a, &task, Mark::Done).await;
    for w in [&a, &b] {
        let v = marks_on(w, &task, &[("a", Mark::Done)]).await;
        let p = v.boards.iter().find(|x| x.id == g).expect("general board").progress;
        assert_eq!((p.tasks_done, p.tasks), (1, 1));
        assert!(v.stories[0].ready_to_close);
    }
    mark(&b, &task, Mark::Problem).await;
    for w in [&a, &b] {
        let v = marks_on(w, &task, &[("a", Mark::Done), ("b", Mark::Problem)]).await;
        assert!(v.boards.iter().find(|x| x.id == g).expect("general board").problem, "the red dot");
        assert_eq!(v.boards[0].progress.tasks_done, 0, "red beats green");
    }
    mark(&b, &task, Mark::None).await;
    marks_on(&a, &task, &[("a", Mark::Done)]).await;
}
