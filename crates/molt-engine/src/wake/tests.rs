//! Wake keystones (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.4).

use molt_core::wake::WakeAction;
use molt_core::{ChainChange, ChannelRef, Command, MoltError, Surface};
use serde_json::{json, Value};

use crate::chain::test_support::{genesis_seat, Builder};

/// Mon 2026-10-12, 12:00 UTC.
const NOON: u64 = 1_791_806_400;

fn tid(n: u32) -> String {
    format!("{n:08x}{}", "0".repeat(24))
}

fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "task_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

/// The board the tests use; no board exists by default.
const G: &str = "000000b0000000000000000000000000";

fn board() -> Value {
    json!({"act": "board_add", "id": G, "title": "g", "state": "planning"})
}

fn task(n: u32, board: &str) -> Value {
    json!({"act": "task_add", "id": tid(n), "board": board, "title": "a"})
}

fn run(board: &str) -> Value {
    json!({"act": "board_set", "id": board, "fields": {"state": "execution"}})
}

fn republic() -> Builder {
    Builder::new_with_features(&["mara", "walter", "bot"], 2, &["quests"], false)
}

fn commit(b: &mut Builder, id: u64, payload: Value) -> molt_core::ChainBlock {
    b.commit(
        ChainChange::Applied {
            proposal_id: id,
            surface: Surface::Quests,
            payload,
        },
        &["mara", "walter"],
    )
}

/// A seat with a wake command and no rest between wakes.
fn seat(member: &str, b: &Builder, at: u64) -> crate::State {
    let mut s = genesis_seat(member, b, b.blocks.clone());
    s.session.active_workspace = "ws".to_string();
    s.presence.clock_override = Some(at);
    s.session.settings.poke_wake_command = "true".to_string();
    s.session.settings.wake_min_interval_secs = 0;
    s
}

/// Tick until the running wake was handed back.
fn settle(s: &mut crate::State) {
    super::await_idle(s);
    s.wake_tick();
}

#[test]
fn a_trigger_during_a_running_wake_fires_once_after_it_with_both_reasons() {
    let dir = tempfile::tempdir().expect("tmp");
    let hold = dir.path().join("hold");
    let marker = dir.path().join("marker");
    std::fs::write(&hold, b"").expect("hold");
    let mut s = crate::tests::plain_state();
    s.presence.clock_override = Some(NOON);
    s.session.settings.wake_min_interval_secs = 0;
    s.session.settings.poke_wake_command = format!(
        "echo \"$MOLT_WAKE_REASON $MOLT_WAKE_ACTIONS\" >> '{}'; while [ -e '{}' ]; do sleep 0.02; done",
        marker.display(),
        hold.display()
    );
    s.wake_trigger("vote_pending", "peer-1");
    assert_eq!(s.wake.log, ["vote_pending"]);
    s.wake_trigger("poked", "peer-1");
    s.wake_trigger("board", "");
    s.wake_trigger("poked", "peer-2");
    s.wake_tick();
    assert_eq!(s.wake.log.len(), 1, "nothing fires beside a running wake");

    std::fs::remove_file(&hold).expect("release");
    settle(&mut s);
    assert_eq!(s.wake.log, ["vote_pending", "board,poked"], "one wake, sorted reasons");
    settle(&mut s);
    assert_eq!(s.wake.log.len(), 2, "and only one");
    let lines = std::fs::read_to_string(&marker).expect("marker");
    assert_eq!(lines.lines().collect::<Vec<_>>(), ["vote_pending 0", "board,poked 0"]);
}

#[test]
fn the_interval_is_honoured_for_every_reason() {
    let mut s = crate::tests::plain_state();
    s.session.settings.poke_wake_command = "true".to_string();
    s.presence.clock_override = Some(NOON);
    s.wake_trigger("board", "");
    settle(&mut s);
    s.presence.clock_override = Some(NOON + 100);
    s.wake_trigger("poked", "peer-1");
    s.presence.clock_override = Some(NOON + 299);
    s.wake_tick();
    assert_eq!(s.wake.log, ["board"], "default rest: 300 s");
    s.presence.clock_override = Some(NOON + 300);
    s.wake_tick();
    assert_eq!(s.wake.log, ["board", "poked"]);
}

#[test]
fn wake_on_switches_a_reason_off() {
    let mut s = crate::tests::plain_state();
    s.session.settings.poke_wake_command = "true".to_string();
    s.session.settings.wake_on = vec!["poked".to_string()];
    s.wake_trigger("board", "");
    s.wake_tick();
    assert!(s.wake.log.is_empty());
    s.wake_trigger("poked", "peer-1");
    assert_eq!(s.wake.log, ["poked"]);
}

#[test]
fn a_chat_read_answers_the_poke_through_every_door() {
    let b = republic();
    let doors = [
        Command::MarkRead { ids: Vec::new() },
        Command::MarkChannelRead { read_mark: None, channel: ChannelRef::default(), up_to: String::new() },
        Command::ReadState {
            surface: Surface::Chat,
            channel: None,
            view: Some("unread".to_string()),
        },
    ];
    for door in doors {
        let mut walter = seat("walter", &b, NOON);
        walter.session.settings.poke_enabled = true;
        let me = walter.member();
        walter.receive_poke("mara", &me);
        let bad = Command::MarkChannelRead { read_mark: None, channel: ChannelRef::default(), up_to: "zz".to_string() };
        assert!(walter.handle(bad).is_err());
        assert_eq!(walter.read_actions().len(), 1, "a refused read answers nothing");
        let name = format!("{door:?}");
        walter.handle(door).expect("read");
        assert!(walter.read_actions().is_empty(), "{name}");
    }
}

#[test]
fn a_repeated_line_folds_into_one_with_a_count() {
    let b = republic();
    let mut walter = seat("walter", &b, NOON);
    walter.session.settings.wake_chat_lines = true;
    assert!(walter.note_line("poked by mara"));
    assert!(walter.note_line("wake: exit 0"));
    assert!(walter.note_line("poked by mara"));
    assert!(walter.note_line("poked by ivo"));
    assert!(walter.note_line("poked by mara"));
    let bodies: Vec<String> = walter.wake.lines.iter().map(|m| m.body.clone()).collect();
    assert_eq!(bodies, ["wake: exit 0", "poked by ivo", "poked by mara (3x)"], "the newest moves last");
}

#[test]
fn test_wake_runs_the_command_past_wake_on_and_reports_its_exit() {
    let mut s = crate::tests::plain_state();
    assert!(matches!(s.cmd_test_wake(None), Err(MoltError::Settings(_))), "no command");
    s.session.settings.poke_wake_command = "exit 3".to_string();
    s.session.settings.wake_on = Vec::new();
    s.wake_trigger("board", "");
    s.cmd_test_wake(None).expect("test wake");
    assert_eq!(s.wake.log, ["test"]);
    assert_eq!(s.session.wake_test, "started");
    settle(&mut s);
    assert_eq!(s.session.wake_test, "exit 3");

    s.wake.set_running(true);
    s.cmd_test_wake(None).expect("test wake");
    assert_eq!(s.session.wake_test, "waiting");
    s.wake.set_running(false);
    s.wake_tick();
    assert_eq!(s.wake.log, ["test", "test"], "past the interval too");
}

#[test]
fn coalescing_keeps_the_poker() {
    let dir = tempfile::tempdir().expect("tmp");
    let hold = dir.path().join("hold");
    let marker = dir.path().join("marker");
    std::fs::write(&hold, b"").expect("hold");
    let mut s = crate::tests::plain_state();
    s.presence.clock_override = Some(NOON);
    s.session.settings.wake_min_interval_secs = 0;
    s.session.settings.poke_wake_command = format!(
        "echo \"$MOLT_WAKE_REASON by=$MOLT_WAKE_BY\" >> '{}'; while [ -e '{}' ]; do sleep 0.02; done",
        marker.display(),
        hold.display()
    );
    s.wake_trigger("board", "");
    s.wake_trigger("poked", "peer-1");
    s.wake_trigger("board", "");
    s.wake_trigger("wait_due", "");
    std::fs::remove_file(&hold).expect("release");
    settle(&mut s);
    settle(&mut s);
    let lines = std::fs::read_to_string(&marker).expect("marker");
    assert_eq!(lines.lines().collect::<Vec<_>>(), ["board by=", "board,poked,wait_due by=peer-1"]);
}

#[test]
fn the_rest_counts_from_the_end_of_the_last_wake() {
    let dir = tempfile::tempdir().expect("tmp");
    let hold = dir.path().join("hold");
    std::fs::write(&hold, b"").expect("hold");
    let mut s = crate::tests::plain_state();
    s.presence.clock_override = Some(NOON);
    s.session.settings.wake_min_interval_secs = 300;
    s.session.settings.poke_wake_command =
        format!("while [ -e '{}' ]; do sleep 0.02; done", hold.display());
    s.wake_trigger("board", "");
    s.presence.clock_override = Some(NOON + 400);
    s.wake_trigger("poked", "peer-1");
    std::fs::remove_file(&hold).expect("release");
    settle(&mut s);
    assert_eq!(s.wake.log, ["board"], "a long run is no rest");
    s.presence.clock_override = Some(NOON + 699);
    s.wake_tick();
    assert_eq!(s.wake.log, ["board"]);
    s.presence.clock_override = Some(NOON + 700);
    s.wake_tick();
    assert_eq!(s.wake.log, ["board", "poked"]);
}

#[test]
fn a_plain_chat_read_like_the_gui_mirror_keeps_the_poke() {
    let b = republic();
    let mut walter = seat("walter", &b, NOON);
    walter.session.settings.poke_enabled = true;
    let me = walter.member();
    walter.receive_poke("mara", &me);
    walter
        .handle(Command::ReadState { surface: Surface::Chat, channel: None, view: None })
        .expect("read");
    assert_eq!(walter.read_actions().len(), 1);
}

#[test]
fn vote_actions_come_in_a_stable_order() {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board()]));
    let mut mara = seat("mara", &b, NOON);
    let mut walter = seat("walter", &b, NOON);
    let mut ids = Vec::new();
    for n in 0..12u32 {
        let pid = crate::chain::test_support::propose(
            &mut mara,
            Surface::Quests,
            pkg(vec![task(100 + n, G)]),
        );
        let card = mara.proposals.get(&pid).cloned().expect("card");
        walter.proposals.insert(pid, card);
        walter.wake.proposed_at.insert(pid, NOON - 100 + u64::from(n % 3));
        ids.push(pid);
    }
    let mut want: Vec<(u64, u64)> = ids
        .iter()
        .map(|id| (walter.wake.proposed_at[id], *id))
        .collect();
    want.sort_unstable();
    let got: Vec<(u64, u64)> = walter
        .read_actions()
        .into_iter()
        .filter_map(|a| match a {
            WakeAction::Vote { proposal, since, .. } => Some((since, proposal)),
            _ => None,
        })
        .collect();
    assert_eq!(got, want);
}

#[test]
fn a_re_anchor_on_a_served_cut_refolds_the_board() {
    use crate::chain::{checkpoint_state, checkpoint_state_hash};
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), run(g), task(1, g)]));
    let blob = checkpoint_state(&b.blocks, 1).expect("state@1");
    let anchor = b.seal(
        2,
        ChainChange::Checkpoint { upto: 1, state_hash: checkpoint_state_hash(&blob) },
        &["mara", "walter"],
    );
    b.push(anchor.clone());
    let block = commit(&mut b, 3, pkg(vec![task(2, g)]));
    let mut bot = genesis_seat("bot", &b, b.blocks[..1].to_vec());
    bot.session.active_workspace = "ws".to_string();
    bot.presence.clock_override = Some(NOON);
    bot.receive_checkpoint_blob("mara", blob);
    bot.receive_block(block);
    bot.receive_block(anchor);
    assert_eq!(bot.chain.head.as_ref().expect("head").height, 3, "re-anchored");
    let tasks: Vec<String> = bot
        .read_actions()
        .into_iter()
        .filter_map(|a| match a {
            WakeAction::Task { task, .. } => Some(task),
            _ => None,
        })
        .collect();
    assert_eq!(tasks, [tid(1), tid(2)]);
}

fn set_state(board: &str, state: &str) -> Value {
    json!({"act": "board_set", "id": board, "fields": {"state": state}})
}

fn wait(n: u32, board: &str, at: &str) -> Value {
    json!({"act": "task_add", "id": tid(n), "board": board, "title": "w", "at": at})
}

/// 2026-10-12T14:00 UTC, two hours after NOON.
const AT: &str = "2026-10-12T14:00";
const AT_SECS: u64 = NOON + 7200;

/// A seat that receives `block` live and settles its wake.
fn woken_by(b: &Builder, block: &molt_core::ChainBlock) -> Vec<String> {
    let mut s = seat("walter", b, NOON);
    s.receive_block(block.clone());
    settle(&mut s);
    std::mem::take(&mut s.wake.log)
}

#[test]
fn each_voted_board_event_wakes_board_once_and_nothing_else_does() {
    let g = G;
    let mut b = republic();
    let started = commit(&mut b, 1, pkg(vec![board(), set_state(g, "execution")]));
    assert_eq!(woken_by(&republic(), &started), ["board"], "a board enters execution");

    let at_one = b.clone();
    let arrived = commit(&mut b, 2, pkg(vec![task(1, g), task(2, g)]));
    assert_eq!(woken_by(&at_one, &arrived), ["board"], "two tasks arrive: one wake");

    let add = json!({"act": "board_add", "id": tid(9), "title": "b", "state": "planning"});
    let at_two = b.clone();
    let quiet = commit(&mut b, 3, pkg(vec![add, task(3, &tid(9))]));
    assert!(woken_by(&at_two, &quiet).is_empty(), "onto a planning board");

    let at_three = b.clone();
    let moved = commit(&mut b, 4, pkg(vec![json!({"act": "task_move", "id": tid(3), "board": g})]));
    assert_eq!(woken_by(&at_three, &moved), ["board"], "a task moved onto a running board");

    let at_four = b.clone();
    let edit = json!({"act": "task_set", "id": tid(1), "fields": {"title": "b"}});
    let close = json!({"act": "task_close", "id": tid(2), "verdict": "done"});
    let edited = commit(&mut b, 5, pkg(vec![edit, close]));
    assert!(woken_by(&at_four, &edited).is_empty(), "a changed or closed task");

    let at_five = b.clone();
    let stopped = commit(&mut b, 6, pkg(vec![set_state(g, "planning")]));
    assert_eq!(woken_by(&at_five, &stopped), ["board"], "back to planning");
}

/// A stored seat holding `b`'s chain on disk, its wake armed.
fn stored(b: &Builder) -> (crate::State, tempfile::TempDir, std::path::PathBuf) {
    let (mut s, tmp, dir) = crate::tests::stored_chain_signer(b, "walter", &["mara", "walter", "bot"]);
    assert!(s.persist_chain_now(), "the chain on disk");
    arm(&mut s);
    (s, tmp, dir)
}

fn arm(s: &mut crate::State) {
    s.session.active_workspace = "ws".to_string();
    s.session.settings.poke_wake_command = "true".to_string();
    s.session.settings.wake_min_interval_secs = 0;
}

/// Close `s`, then the real open of its workspace on a fresh node whose
/// wake was armed before the open.
pub(crate) fn reopened(s: crate::State, tmp: &tempfile::TempDir, dir: &std::path::Path, at: u64) -> crate::State {
    if let Some(active) = s.active.as_ref() {
        active.handle.clone().close(None);
    }
    drop(s);
    let id = molt_storage::read_manifest(dir).expect("manifest").workspace.id;
    let mut back = crate::tests::plain_state();
    back.session.settings.workspace_dir = tmp.path().display().to_string();
    back.presence.clock_override = Some(at);
    arm(&mut back);
    back.open_stored_workspace(&id).expect("reopen");
    back
}

#[test]
fn a_reopen_fires_no_board_wake() {
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), set_state(g, "execution"), task(1, g)]));
    commit(&mut b, 2, pkg(vec![task(2, g)]));
    let (s, tmp, dir) = stored(&b);
    let mut back = reopened(s, &tmp, &dir, NOON);
    assert_eq!(back.board_read().tasks.len(), 2, "the board is back");
    back.wake_tick();
    settle(&mut back);
    assert!(!back.wake.log.iter().any(|r| r.contains("board")), "{:?}", back.wake.log);
}

#[test]
fn a_void_board_package_fires_nothing() {
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), run(g)]));
    let at_one = b.clone();
    // a task onto an unknown board voids the whole package, start included
    let void = commit(&mut b, 2, pkg(vec![task(1, g), task(2, &tid(99))]));
    let mut s = seat("walter", &at_one, NOON);
    s.receive_block(void);
    settle(&mut s);
    assert!(s.board_void(2).is_some(), "the package is void");
    assert!(s.wake.log.is_empty(), "{:?}", s.wake.log);
}

/// Two branches of `(proposal, package)` from the same genesis; the second
/// is rebuilt with other filler until it wins the fork (R1), so the loser
/// holds the first.
fn losing_first(first: &[(u64, Value)], second: impl Fn(u32) -> Vec<(u64, Value)>) -> (Builder, Builder) {
    let base = republic();
    let mut a = base.clone();
    for (id, p) in first {
        commit(&mut a, *id, p.clone());
    }
    for n in 0..200u32 {
        let mut c = base.clone();
        for (id, p) in second(n) {
            commit(&mut c, id, p);
        }
        let rid = &base.republic_id;
        if crate::chain::block_hash(rid, &c.blocks[1]) < crate::chain::block_hash(rid, &a.blocks[1]) {
            return (c, a);
        }
    }
    panic!("no winning variant");
}

/// The loser switches onto `win`, its blocks newest first; its wake log.
fn switch(win: &Builder, lose: &Builder) -> (Vec<String>, usize) {
    let mut s = seat("walter", lose, NOON);
    s.refresh_board_cache();
    crate::board::FOLD_STEPS.with(|c| c.set(0));
    for blk in win.blocks[1..].iter().rev() {
        s.receive_block_from("mara", blk.clone());
    }
    assert_eq!(s.chain.blocks, win.blocks, "switched");
    let steps = crate::board::FOLD_STEPS.with(std::cell::Cell::get);
    settle(&mut s);
    (std::mem::take(&mut s.wake.log), steps)
}

fn planning_board(n: u32) -> Value {
    pkg(vec![json!({"act": "board_add", "id": tid(n), "title": "b", "state": "planning"})])
}

#[test]
fn a_branch_switch_wakes_once_on_the_net_board_change() {
    let g = G;
    let start = pkg(vec![board(), run(g)]);
    // both branches hold the same start package: no net change, no wake
    let (win, lose) = losing_first(&[(1, start.clone()), (2, planning_board(8))], |n| {
        vec![(3, planning_board(1000 + n)), (1, start.clone())]
    });
    assert!(woken(&switch(&win, &lose).0).is_empty(), "a shared start");
    // the winner holds the board but drops the start: the switch reads as a stop
    let (win, lose) = losing_first(&[(1, start.clone())], |n| {
        let other = json!({"act": "board_add", "id": tid(1000 + n), "title": "b", "state": "planning"});
        vec![(3, pkg(vec![board(), other]))]
    });
    assert_eq!(woken(&switch(&win, &lose).0), ["board"], "a dropped start");
}

/// The board reasons in a wake log.
fn woken(log: &[String]) -> Vec<String> {
    log.iter().filter(|r| r.contains("board")).cloned().collect()
}

#[test]
fn a_branch_switch_folds_the_board_once_not_per_block() {
    let g = G;
    let k = 8u32;
    let acts = |i: u32, t: u32| if i == 0 { vec![board(), task(t, g)] } else { vec![task(t, g)] };
    let mine: Vec<(u64, Value)> = (0..k).map(|i| (u64::from(i) + 1, pkg(acts(i, i)))).collect();
    let (win, lose) = losing_first(&mine, |n| {
        (0..k).map(|i| (u64::from(i) + 100, pkg(acts(i, 1000 + n * 100 + i)))).collect()
    });
    let (_, steps) = switch(&win, &lose);
    let k = usize::try_from(k).expect("small");
    assert!(steps <= 2 * k, "{steps} fold steps for a switch of {k} packages");
}

#[test]
fn an_unadopted_chain_prunes_no_fired_key() {
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), run(g), wait(1, g, AT)]));
    let key = format!("wait:{}@{AT}", tid(1));
    let mut bad = b.blocks.clone();
    bad[1].sigs.clear();
    // an open whose stored chain does not verify: nothing projected
    let mut s = genesis_seat("walter", &b, bad);
    arm(&mut s);
    s.presence.clock_override = Some(AT_SECS + 60);
    assert!(s.chain.head.is_none(), "the chain is refused");
    s.wake.adopt_fired(vec![key.clone()]);
    s.wake_tick();
    assert_eq!(s.wake.fired.iter().cloned().collect::<Vec<_>>(), std::slice::from_ref(&key), "kept");
    for blk in &b.blocks {
        s.receive_block(blk.clone());
    }
    assert_eq!(s.chain.blocks, b.blocks, "caught up");
    settle(&mut s);
    s.wake_tick();
    settle(&mut s);
    assert!(!s.wake.log.iter().any(|r| r.contains("wait_due")), "{:?}", s.wake.log);
}

#[test]
fn a_due_time_conditional_waits_for_an_armed_wake() {
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), run(g), wait(1, g, AT)]));
    let mut s = seat("walter", &b, AT_SECS);
    s.session.settings.wake_on = vec!["poked".to_string()];
    s.wake_tick();
    assert!(s.wake.fired.is_empty(), "wait_due off: nothing consumed");
    s.session.settings.wake_on = vec!["wait_due".to_string()];
    s.session.settings.poke_wake_command = String::new();
    s.wake_tick();
    assert!(s.wake.fired.is_empty(), "no command: nothing consumed");
    s.session.settings.poke_wake_command = "true".to_string();
    s.wake_tick();
    assert_eq!(s.wake.log, ["wait_due"]);
}

#[test]
fn a_re_anchor_on_a_served_cut_wakes_like_the_live_path() {
    use crate::chain::{checkpoint_state, checkpoint_state_hash};
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), run(g), task(1, g)]));
    let blob = checkpoint_state(&b.blocks, 1).expect("state@1");
    let anchor = b.seal(
        2,
        ChainChange::Checkpoint { upto: 1, state_hash: checkpoint_state_hash(&blob) },
        &["mara", "walter"],
    );
    b.push(anchor.clone());
    let edit = commit(&mut b, 3, pkg(vec![json!({"act": "task_set", "id": tid(1), "fields": {"title": "b"}})]));
    let arrive = commit(&mut b, 4, pkg(vec![task(2, g)]));
    for (suffix, want) in [(vec![edit.clone()], &[][..]), (vec![edit, arrive], &["board"][..])] {
        let mut bot = genesis_seat("bot", &b, b.blocks[..1].to_vec());
        bot.session.active_workspace = "ws".to_string();
        bot.presence.clock_override = Some(NOON);
        bot.session.settings.poke_wake_command = "true".to_string();
        bot.session.settings.wake_min_interval_secs = 0;
        bot.receive_checkpoint_blob("mara", blob.clone());
        for block in suffix.iter().rev() {
            bot.receive_block(block.clone());
        }
        bot.receive_block(anchor.clone());
        let head = suffix.last().expect("suffix").height;
        assert_eq!(bot.chain.head.as_ref().expect("head").height, head, "re-anchored");
        settle(&mut bot);
        assert_eq!(bot.wake.log, want, "{head}");
    }
}

#[test]
fn wait_due_fires_at_its_time_once_across_a_restart() {
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), run(g), wait(1, g, AT)]));
    let (mut s, tmp, dir) = stored(&b);
    s.presence.clock_override = Some(AT_SECS - 1);
    s.wake_tick();
    assert!(s.wake.log.is_empty(), "not before");
    s.presence.clock_override = Some(AT_SECS);
    s.wake_tick();
    assert_eq!(s.wake.log, ["wait_due"]);
    s.presence.clock_override = Some(AT_SECS + 60);
    settle(&mut s);
    s.wake_tick();
    assert_eq!(s.wake.log, ["wait_due"], "once");

    let mut back = reopened(s, &tmp, &dir, AT_SECS + 120);
    let key = format!("wait:{}@{AT}", tid(1));
    assert_eq!(back.wake.fired.iter().cloned().collect::<Vec<_>>(), [key], "read from board_wakes.json");
    back.wake_tick();
    settle(&mut back);
    assert!(!back.wake.log.iter().any(|r| r.contains("wait_due")), "{:?}", back.wake.log);
}

#[test]
fn a_time_conditional_on_a_planning_board_fires_when_the_board_starts() {
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), wait(1, g, AT)]));
    let mut s = seat("walter", &b, AT_SECS + 3600);
    s.wake_tick();
    assert!(s.wake.log.is_empty(), "planning");
    let started = commit(&mut b, 2, pkg(vec![run(g)]));
    s.receive_block(started);
    settle(&mut s);
    s.wake_tick();
    settle(&mut s);
    assert_eq!(s.wake.log, ["board", "wait_due"]);
}

#[test]
fn a_moved_at_fires_anew_and_dead_keys_go() {
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), run(g), wait(1, g, AT), wait(2, g, AT)]));
    let mut s = seat("walter", &b, AT_SECS);
    let legacy = format!("{}@{AT}", tid(7));
    s.wake.adopt_fired(vec![legacy.clone()]);
    s.wake_tick();
    assert_eq!(s.wake.log, ["wait_due"]);
    assert!(!s.wake.fired.contains(&legacy), "a Kanban-era key is pruned");
    assert_eq!(s.wake.fired.len(), 2);

    let later = "2026-10-12T15:00";
    let moved = json!({"act": "task_set", "id": tid(1), "fields": {"at": later}});
    let close = json!({"act": "task_close", "id": tid(2), "verdict": "done"});
    s.receive_block(commit(&mut b, 2, pkg(vec![moved, close])));
    settle(&mut s);
    s.wake.log.clear();
    s.wake_tick();
    assert!(s.wake.fired.is_empty(), "the old at and the closed one are gone");
    s.presence.clock_override = Some(AT_SECS + 3600);
    s.wake_tick();
    assert_eq!(s.wake.log, ["wait_due"], "the moved at fires anew");
    assert_eq!(s.wake.fired.iter().cloned().collect::<Vec<_>>(), [format!("wait:{}@{later}", tid(1))]);
}

#[test]
fn read_actions_lists_a_due_time_conditional_and_no_early_one() {
    let g = G;
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), run(g), wait(1, g, AT), wait(2, g, "2026-10-13T09:00"), task(3, g)]));
    let mut s = seat("walter", &b, AT_SECS);
    assert_eq!(
        s.read_actions(),
        [
            WakeAction::WaitDue { task: tid(1), board: g.to_string(), title: "w".into(), at: AT.into() },
            WakeAction::Task { task: tid(3), board: g.to_string(), title: "a".into() },
        ]
    );
}

fn write_script(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, body).expect("script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The wake lines the chat read serves, as `(kind, body)`.
fn chat_lines(s: &crate::State, channel: Option<&ChannelRef>) -> Vec<(String, String)> {
    s.applied_values(Surface::Chat, channel, None)
        .into_iter()
        .map(|(_, v)| {
            (
                v["kind"].as_str().unwrap_or("user").to_string(),
                v["body"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

pub(crate) fn capture<T>(run: impl FnOnce() -> T) -> (T, String) {
    #[derive(Clone, Default)]
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let sink = Sink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let out = crate::tests::with_log(subscriber, run);
    let logs = String::from_utf8(sink.0.lock().expect("lock").clone()).expect("utf8");
    (out, logs)
}

#[test]
fn the_test_wake_runs_the_draft_not_the_stored_command() {
    let mut s = crate::tests::plain_state();
    s.session.settings.poke_wake_command = "exit 3".to_string();
    s.cmd_test_wake(Some(" exit 5 ".to_string())).expect("draft");
    settle(&mut s);
    assert_eq!(s.session.wake_test, "exit 5");
    assert_eq!(s.session.settings.poke_wake_command, "exit 3", "a test stores nothing");
    assert_eq!(s.session.wake_last, "", "a test is no real wake");

    s.session.settings.poke_wake_command = String::new();
    s.cmd_test_wake(Some("exit 6".to_string())).expect("nothing stored yet");
    settle(&mut s);
    assert_eq!(s.session.wake_test, "exit 6");
    assert!(matches!(s.cmd_test_wake(Some("  ".to_string())), Err(MoltError::Settings(_))));
    assert!(matches!(s.cmd_test_wake(Some("a\nb".to_string())), Err(MoltError::Settings(_))));
}

#[test]
fn a_test_wake_leaves_the_other_reasons_to_the_stored_command() {
    let dir = tempfile::tempdir().expect("tmp");
    let marker = dir.path().join("marker");
    let mut s = crate::tests::plain_state();
    s.session.settings.wake_min_interval_secs = 0;
    s.session.settings.poke_wake_command =
        format!("echo \"stored $MOLT_WAKE_REASON\" >> '{}'", marker.display());
    s.wake.set_running(true);
    s.wake_trigger("board", "");
    s.cmd_test_wake(Some(format!("echo \"draft $MOLT_WAKE_REASON\" >> '{}'", marker.display())))
        .expect("draft");
    s.wake.set_running(false);
    s.wake_tick();
    settle(&mut s);
    settle(&mut s);
    let lines = std::fs::read_to_string(&marker).expect("marker");
    assert_eq!(lines.lines().collect::<Vec<_>>(), ["draft test", "stored board"]);
}

#[test]
fn a_failed_check_is_reported_and_nothing_runs() {
    let dir = tempfile::tempdir().expect("tmp");
    let script = dir.path().join("wake.sh");
    let marker = dir.path().join("marker");
    std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("script");
    let mut s = crate::tests::plain_state();
    s.cmd_test_wake(Some(script.display().to_string())).expect("test wake");
    settle(&mut s);
    assert_eq!(s.session.wake_test, "check failed");
    assert_eq!(s.session.wake_test_check, format!("not executable: {}", script.display()));
    assert!(!marker.exists(), "a refused command never ran");

    write_script(&script, &format!("#!/bin/sh\ntouch '{}'\n", marker.display()));
    s.cmd_test_wake(Some(script.display().to_string())).expect("test wake");
    assert_eq!(s.session.wake_test_check, "", "a new test starts clean");
    settle(&mut s);
    assert_eq!((s.session.wake_test.as_str(), s.session.wake_test_check.as_str()), ("exit 0", ""));
    assert!(marker.exists());
}

#[test]
fn the_test_wake_returns_the_stderr_tail() {
    let mut s = crate::tests::plain_state();
    s.cmd_test_wake(Some("echo one >&2; echo two >&2; echo out; exit 4".to_string())).expect("test");
    settle(&mut s);
    assert_eq!(s.session.wake_test, "exit 4");
    assert_eq!(s.session.wake_test_stderr, "one\ntwo");

    s.cmd_test_wake(Some("i=0; while [ $i -lt 400 ]; do echo \"line $i\" >&2; i=$((i+1)); done".to_string()))
        .expect("test");
    assert_eq!(s.session.wake_test_stderr, "");
    settle(&mut s);
    let tail: Vec<&str> = s.session.wake_test_stderr.lines().collect();
    assert_eq!(tail.len(), 8, "capped");
    assert_eq!(tail.last(), Some(&"line 399"));
}

#[test]
fn a_failed_real_wake_is_logged_and_noted() {
    let mut s = crate::tests::plain_state();
    s.session.settings.wake_min_interval_secs = 0;
    s.session.settings.poke_wake_command = "echo secret >&2; exit 7".to_string();
    let ((), logs) = capture(|| {
        s.wake_trigger("board", "");
        settle(&mut s);
    });
    assert_eq!(s.session.wake_last, "exit 7");
    let line = logs.lines().find(|l| l.contains("wake=failed")).expect("logged");
    assert!(line.contains("reason=board") && line.contains("exit=7"), "{line}");
    assert_eq!(s.session.wake_test, "", "no test ran");

    s.session.settings.poke_wake_command = "true".to_string();
    let ((), logs) = capture(|| {
        s.wake_trigger("board", "");
        settle(&mut s);
    });
    assert_eq!(s.session.wake_last, "", "a good wake clears the note");
    assert!(!logs.contains("wake=failed"), "{logs}");
}

#[test]
fn the_timeout_kills_the_script() {
    let dir = tempfile::tempdir().expect("tmp");
    let script = dir.path().join("wake.sh");
    let pid_file = dir.path().join("pid");
    write_script(
        &script,
        &format!("#!/bin/sh\necho $$ > '{}'\nwhile :; do sleep 0.05; done\n", pid_file.display()),
    );
    let mut s = crate::tests::plain_state();
    s.session.settings.wake_min_interval_secs = 0;
    s.session.settings.wake_timeout_secs = 1;
    s.session.settings.poke_wake_command = script.display().to_string();
    let started = std::time::Instant::now();
    let ((), logs) = capture(|| {
        s.wake_trigger("board", "");
        settle(&mut s);
    });
    assert!(started.elapsed() < std::time::Duration::from_secs(8), "the timeout ended it");
    assert_eq!(s.session.wake_last, "timeout");
    let line = logs.lines().find(|l| l.contains("wake=failed")).expect("logged");
    assert!(line.contains("exit=timeout"), "{line}");
    let pid = std::fs::read_to_string(&pid_file).expect("pid");
    let gone = !std::path::Path::new(&format!("/proc/{}", pid.trim())).exists();
    assert!(gone, "the script is still running");
}

#[test]
fn poke_and_test_wakes_leave_local_chat_lines_and_nothing_else_does() {
    let b = republic();
    let mut s = seat("walter", &b, NOON);
    s.session.settings.poke_enabled = true;
    let (seq, logged) = (s.next_seq, s.chat.len());
    s.wake_trigger("board", "");
    settle(&mut s);
    s.wake_trigger("vote_pending", "mara");
    settle(&mut s);
    assert!(chat_lines(&s, None).is_empty(), "board and votes write nothing");

    let me = s.member();
    s.receive_poke("mara", &me);
    let want: Vec<(String, String)> = ["poked by mara", "wake: poked by mara"]
        .iter()
        .map(|b| ("wake".to_string(), (*b).to_string()))
        .collect();
    assert_eq!(chat_lines(&s, None), want);
    settle(&mut s);
    s.cmd_test_wake(Some("exit 2".to_string())).expect("test");
    settle(&mut s);
    let want: Vec<(String, String)> =
        ["poked by mara", "wake: poked by mara", "wake: exit 0", "wake: test", "wake: exit 2"]
            .iter()
            .map(|b| ("wake".to_string(), (*b).to_string()))
            .collect();
    assert_eq!(chat_lines(&s, None), want);
    assert_eq!(chat_lines(&s, Some(&ChannelRef::Group)), want);
    assert!(chat_lines(&s, Some(&ChannelRef::Patch { id: molt_core::ProposalId(1) })).is_empty());
    let unread = s.applied_values(Surface::Chat, None, Some("unread"));
    assert!(unread.is_empty(), "own lines are never unread");

    // nothing was recorded: the log is the only way onto the wire
    assert_eq!((s.next_seq, s.chat.len()), (seq, logged));
    assert!(s.chat.iter().all(|m| m.kind != molt_core::ChatKind::Wake));
}

#[test]
fn a_poke_shows_in_the_chat_of_a_seat_without_a_wake_command() {
    let b = republic();
    let mut s = seat("walter", &b, NOON);
    s.session.settings.poke_enabled = true;
    s.session.settings.poke_wake_command = String::new();
    let me = s.member();
    s.receive_poke("mara", &me);
    assert_eq!(chat_lines(&s, None), [("wake".to_string(), "poked by mara".to_string())]);
    s.receive_poke("mara", &me);
    assert_eq!(chat_lines(&s, None).len(), 1, "the cooldown holds for the line too");
    s.receive_poke("mara", &"mara".to_string());
    assert_eq!(chat_lines(&s, None).len(), 1, "a poke for another seat writes nothing");
}

#[test]
fn the_switch_hides_the_wake_lines_past_ones_included() {
    let b = republic();
    let mut s = seat("walter", &b, NOON);
    s.cmd_test_wake(Some("true".to_string())).expect("test");
    settle(&mut s);
    assert_eq!(chat_lines(&s, None).len(), 2);
    s.session.settings.wake_chat_lines = false;
    assert!(chat_lines(&s, None).is_empty(), "past lines go too");
    s.cmd_test_wake(Some("true".to_string())).expect("test");
    settle(&mut s);
    assert!(chat_lines(&s, None).is_empty());
    s.session.settings.wake_chat_lines = true;
    let lines = chat_lines(&s, None);
    assert_eq!(lines.len(), 2, "hidden, not dropped: {lines:?}");
    assert!(lines.iter().all(|(_, body)| body.ends_with(" (2x)")), "{lines:?}");
}

#[test]
fn a_test_wake_line_names_the_failed_check() {
    let b = republic();
    let mut s = seat("walter", &b, NOON);
    s.cmd_test_wake(Some("no-such-wake-program-x".to_string())).expect("test");
    settle(&mut s);
    assert_eq!(
        chat_lines(&s, None).last().map(|l| l.1.clone()),
        Some("wake: check failed - not found on PATH".to_string())
    );
}

#[test]
fn workflow_clock_refreshes_the_board_and_wakes_only_subscribed_seats_once() {
    let mut b = republic();
    let mut template = json!({"op":"workflow","action":"publish","design":{
        "title":"Study","goal":"Compare","tasks":[{"key":"a","after":["start"],"title":"Read"}],"end":["a"]
    }});
    seat("mara", &b, NOON).prepare_board_proposal(&mut template).expect("design");
    commit(&mut b, 61, template);
    let mut run = json!({"op":"workflow","action":"start","source":61,"start":NOON+1,"target":NOON+2});
    seat("mara", &b, NOON).prepare_board_proposal(&mut run).expect("start");
    commit(&mut b, 62, run);
    let mut a = seat("mara", &b, NOON);
    let mut b = seat("walter", &b, NOON);
    a.session.settings.wake_on = vec!["workflow_active".into()];
    b.session.settings.wake_on = vec!["workflow_expired".into()];
    for s in [&mut a, &mut b] {
        s.wake_tick();
        assert!(s.wake.log.is_empty());
        let mut events = s.subscribe_events();
        s.presence.clock_override = Some(NOON+1);
        s.wake_tick();
        assert!(events.try_recv().is_ok(), "clock transition should reach the GUI");
        settle(s);
        s.presence.clock_override = Some(NOON+3);
        s.wake_tick();
        settle(s);
        s.wake_tick();
    }
    assert_eq!(a.wake.log, ["workflow_active"]);
    assert_eq!(b.wake.log, ["workflow_expired"]);
}
