// SPDX-License-Identifier: GPL-3.0-or-later

//! What only the replay of the log builds is in the snapshot too: that
//! covers the frames it came from.

use molt_core::{ChainBlock, EngineStateDump, FileMeta, MessageId, ProposalId, Surface, WorkspaceEvent};

use crate::chain::test_support::Builder;
use crate::State;

const OWN: MessageId = MessageId([3; 16]);
const THEIRS: MessageId = MessageId([4; 16]);

fn share(st: &mut State, id: MessageId, by: &str) {
    let mut msg = molt_core::ChatMessage::text(id, by, "a share", 100);
    msg.file = Some(FileMeta {
        name: "plan.pdf".to_string(),
        size: 9,
        kind: "PDF".to_string(),
        modified: 100,
        available: true,
        checksum: String::new(),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    record_at(st, by, 100, WorkspaceEvent::Chat(msg));
}

fn record_at(st: &mut State, by: &str, ts: u64, body: WorkspaceEvent) {
    let mut env = st.make_env(by.to_string(), body);
    env.ts = ts;
    st.record(env);
}

fn seat() -> (Builder, State, tempfile::TempDir, std::path::PathBuf) {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_restored("dora", &"ab".repeat(32), &["petra", "walter"]);
    let (mut st, tmp, dir) = super::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let block: ChainBlock = b.blocks.last().expect("a block").clone();
    record_at(&mut st, "petra", 500, WorkspaceEvent::Committed(block));
    share(&mut st, OWN, "walter");
    share(&mut st, THEIRS, "petra");
    record_at(&mut st, "walter", 600, WorkspaceEvent::FileServed { id: OWN, at: 600 });
    st.files.series.insert(THEIRS, 700);
    let payload = serde_json::json!({ "op": "set_description", "value": "one" });
    record_at(&mut st, "petra", 800, WorkspaceEvent::Proposed { id: ProposalId(9), surface: Surface::Organization, payload });
    (b, st, tmp, dir)
}

#[test]
fn a_clean_close_keeps_what_the_replay_built() {
    let (b, st, _tmp, dir) = seat();
    let height = b.blocks.last().expect("a block").height;
    let back = super::reopen_chain_signer(st, &dir, &b, "walter", true);
    assert_eq!(back.chain.block_ts.get(&height), Some(&500));
    assert_eq!(back.files.series.get(&OWN), Some(&600));
    assert_eq!(back.files.series.get(&THEIRS), None, "asked for anew, as after a replay");
    assert_eq!(back.wake.proposed_at.get(&9), Some(&800));
    assert!(back.restore_never_finished("dora", &"ab".repeat(32)));
}

/// An older file without the stamps.
#[test]
fn a_dump_without_the_stamps_loads_as_before() {
    let (_, st, _tmp, _dir) = seat();
    let mut json = serde_json::to_value(st.dump()).expect("json");
    for field in ["block_ts", "file_series", "proposed_at"] {
        assert!(json.as_object_mut().expect("an object").remove(field).is_some(), "{field}");
    }
    let old: EngineStateDump = serde_json::from_value(json.clone()).expect("an older file loads");
    let mut st = super::plain_state();
    st.restore_dump(old);
    assert!(st.chain.block_ts.is_empty() && st.files.series.is_empty() && st.wake.proposed_at.is_empty());
    let empty = serde_json::to_value(EngineStateDump::default()).expect("json");
    assert!(empty.get("block_ts").is_none() && empty.get("file_series").is_none() && empty.get("proposed_at").is_none());
}

#[test]
fn a_clock_correction_after_reopen_does_not_repeat_the_anchor() {
    let (b, mut st, _tmp, dir) = seat();
    let seat = ("dora".to_string(), "ab".repeat(32));
    st.recovery.seal_first_seats.insert(seat.clone());
    st.recovery.repushes.insert(seat.clone(), (1, 500));
    let mut back = super::reopen_chain_signer(st, &dir, &b, "walter", true);
    back.recovery.opened_at = 400;
    back.presence.clock_override = Some(1_100);
    back.chain_heal_tick();
    assert_eq!(back.recovery.repushes[&seat].0, 1);
    back.recovery.reopened = Some(tokio::time::Instant::now() - std::time::Duration::from_secs(600));
    back.presence.clock_override = Some(1_160);
    back.chain_heal_tick();
    assert_eq!(back.recovery.repushes[&seat].0, 2);
}

#[test]
fn the_reader_before_the_stamps_reads_a_populated_dump() {
    use molt_core::*;
    use serde_json::Value;
    use std::collections::BTreeMap;

    // Frozen at the parent of 0de187bd. Keep the old required fields and defaults.
    #[derive(serde::Deserialize, PartialEq, Debug)]
    struct OldDump {
        name: String,
        member: MemberId,
        rule_m: u8,
        roster: Vec<MemberId>,
        #[serde(default)]
        identities: Vec<MemberIdentity>,
        #[serde(default)]
        agenda: String,
        #[serde(default)]
        features: Option<Vec<String>>,
        #[serde(default)]
        republic_id: String,
        #[serde(default)]
        founded_ts: u64,
        chat: Vec<ChatMessage>,
        applied: BTreeMap<String, Vec<Value>>,
        #[serde(default)]
        applied_ids: BTreeMap<String, Vec<Option<u64>>>,
        proposals: BTreeMap<u64, ProposalRecord>,
        next_proposal_id: u64,
        #[serde(default)]
        chat_pruned: bool,
        #[serde(default)]
        chat_pruned_counts: BTreeMap<MemberId, u64>,
        #[serde(default)]
        votes: Vec<DumpedVote>,
        #[serde(default)]
        own_approvals: Vec<u64>,
        #[serde(default)]
        own_approval_digests: BTreeMap<u64, String>,
        #[serde(default)]
        heal_loops: Vec<HealLoop>,
        #[serde(default)]
        retired_proposals: Vec<u64>,
        #[serde(default)]
        anchor_first_seats: Vec<(MemberId, String)>,
        #[serde(default)]
        minted_tickets: Vec<String>,
        #[serde(default)]
        spent_attempts: Vec<String>,
        #[serde(default)]
        answered_attempts: Vec<String>,
        #[serde(default)]
        seal_first_seats: Vec<(MemberId, String)>,
        #[serde(default)]
        anchor_repushes: Vec<(MemberId, String, u32)>,
        #[serde(default)]
        restore_unfinished: Vec<MemberId>,
        #[serde(default)]
        rekey_ahead: Vec<MemberId>,
        #[serde(default)]
        rekey_ahead_for: Vec<(MemberId, String, bool)>,
        #[serde(default)]
        rekey_provisional: Vec<MemberId>,
        #[serde(default)]
        restore_interrupted: Vec<(MemberId, String)>,
        #[serde(default)]
        intents: Vec<DumpedVote>,
        #[serde(default)]
        parked_withdrawals: Vec<(u64, MemberId, u64)>,
        #[serde(default)]
        parked_stances: Vec<ParkedStance>,
        #[serde(default)]
        sealed_restores: Vec<(u64, ChainChange)>,
        #[serde(default)]
        rekeyed_anchors: Vec<(MemberId, String)>,
        #[serde(default)]
        rekeyed_before_join: Vec<(MemberId, String)>,
        #[serde(default)]
        restore_owed: Vec<(MemberId, u32, Vec<String>, bool)>,
        #[serde(default)]
        merge_steps: Vec<DumpedMergeStep>,
        #[serde(default)]
        sealed_runs: Vec<DumpedSealedRun>,
        #[serde(default)]
        last_own_ackable: u64,
        #[serde(default)]
        board_marks: board_marks::BoardMarks,
        #[serde(default)]
        own_mark_n: u64,
        #[serde(default)]
        marks_live: bool,
        #[serde(default)]
        restore_cards: Vec<(u64, MemberId, String)>,
        #[serde(default)]
        refused_restores: Vec<(MemberId, String)>,
    }

    let (_, st, _tmp, _dir) = seat();
    let mut json = serde_json::to_value(st.dump()).expect("json");
    let read = |json: &Value| serde_json::from_slice::<OldDump>(&serde_json::to_vec(json).expect("json")).expect("old reader");
    let full = read(&json);
    for field in ["block_ts", "file_series", "proposed_at"] {
        let stamps = json.as_object_mut().expect("object").remove(field).expect("present");
        assert!(stamps.as_array().is_some_and(|a| !a.is_empty()) || stamps.as_object().is_some_and(|o| !o.is_empty()));
    }
    assert_eq!(full, read(&json));
    assert_eq!(full.chat.len(), 2);
    assert!(full.proposals.contains_key(&9));
}

#[test]
fn a_replayed_future_stamp_does_not_hide_the_corrected_publication() {
    let (b, mut st, _tmp, dir) = seat();
    let now = crate::now_secs();
    for at in [now + 3600, now, now - 1] {
        record_at(&mut st, "walter", at, WorkspaceEvent::FileServed { id: OWN, at });
    }
    let back = super::reopen_chain_signer(st, &dir, &b, "walter", false);
    assert_eq!(back.files.series.get(&OWN), Some(&now));
}
