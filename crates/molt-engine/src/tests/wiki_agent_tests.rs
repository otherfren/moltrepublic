// SPDX-License-Identifier: GPL-3.0-or-later

//! The wiki search switch and the agent tools
//! (`docs_archive/wiki/wiki_search.md` §5-§7).

use super::support::*;
use crate::chain::test_support::Builder;
use molt_core::{Command, Event, MoltError, Reply};
use serde_json::json;

fn files_under(dir: &std::path::Path) -> std::collections::BTreeSet<std::path::PathBuf> {
    let mut out = std::collections::BTreeSet::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                todo.push(p);
            } else {
                out.insert(p);
            }
        }
    }
    out
}

pub(super) fn search(query: &str) -> Command {
    Command::WikiSearch {
        query: query.to_string(),
        tags: Vec::new(),
        kind: None,
        folder: None,
        props: Vec::new(),
        limit: 0,
        cursor: 0,
    }
}

/// D3: no other seat can tell. Both switches, a model folder and a built
/// index leave no envelope, no capability, no mirror declaration change,
/// no file in the workspace and no event but the session's own.
#[test]
fn the_switches_and_the_index_leave_no_trace_another_seat_could_see() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "eins zwei", &["petra", "walter"]);
    let (mut st, _tmp, dir) = stored_chain_signer(&b, "walter", &["petra", "walter"]);
    let mut events = st.subscribe_events();
    let seq = st.next_seq;
    let caps = st.active.as_ref().map(|a| a.prefs.seat_caps.clone());
    let mirror = serde_json::to_value(&st.files.mirror).expect("mirror");
    let files = files_under(&dir);

    st.handle(Command::PatchSettings {
        patch: json!({ "wiki_agent_search": true, "wiki_semantic": true, "wiki_model_dir": "/m" }),
    })
    .expect("patch");
    // the first read starts the build (inline here) and says so
    let _ = st.handle(search("eins")).expect("search");
    match st.handle(search("eins")).expect("search") {
        Reply::WikiSearch { hits, .. } => assert_eq!(hits.len(), 1),
        other => panic!("unexpected: {other:?}"),
    }
    st.handle(Command::PatchSettings { patch: json!({ "wiki_agent_search": false, "wiki_semantic": false }) })
        .expect("patch off");

    assert_eq!(st.next_seq, seq, "an envelope was recorded");
    assert_eq!(st.active.as_ref().map(|a| a.prefs.seat_caps.clone()), caps);
    assert_eq!(serde_json::to_value(&st.files.mirror).expect("mirror"), mirror);
    assert_eq!(files_under(&dir), files, "a file appeared in the workspace");
    while let Ok(ev) = events.try_recv() {
        assert!(matches!(ev, Event::SessionChanged { .. }), "{ev:?}");
    }
}

#[test]
fn the_refusal_names_the_key() {
    assert_eq!(MoltError::AgentSearchOff.to_string(), "agent search is off: [wiki] agent_search");
}
