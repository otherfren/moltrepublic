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

/// Both ways: a file without the fields, and a program that does not know them.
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
