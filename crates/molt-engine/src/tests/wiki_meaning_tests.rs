// SPDX-License-Identifier: GPL-3.0-or-later

//! Meaning search (`docs_archive/wiki/wiki_search.md` §4-§7) over the
//! fixture model of `wiki_index::semantic::fixture`.

use super::support::*;
use super::wiki_agent_tests::search;
use crate::chain::test_support::Builder;
use crate::wiki_index::semantic::fixture;
use molt_core::{Command, MoltError, Reply, WikiModelState, WikiSearchOptions};
use serde_json::json;

fn mode(query: &str, mode: &str) -> Command {
    with(query, mode, Vec::new(), None)
}

fn with(query: &str, mode: &str, tags: Vec<String>, folder: Option<String>) -> Command {
    Command::WikiSearch {
        query: query.to_string(),
        tags,
        kind: None,
        folder,
        props: Vec::new(),
        limit: 0,
        cursor: 0,
        options: Some(WikiSearchOptions { mode: Some(mode.to_string()), ..Default::default() }),
    }
}

fn paths(r: Result<Reply, MoltError>) -> Vec<String> {
    match r.expect("search") {
        Reply::WikiSearch { hits, .. } => hits.into_iter().map(|h| h.path).collect(),
        other => panic!("unexpected: {other:?}"),
    }
}

fn model(st: &mut crate::State) -> WikiModelState {
    match st.handle(Command::ReadSession).expect("session") {
        Reply::Session(v) => v.wiki_search.model,
        other => panic!("unexpected: {other:?}"),
    }
}

/// `a.md` says `glim`, `b.md` (tagged, in `f/`) says `vosh`, which means
/// the same, `c.md` says `brix`.
fn seat() -> (crate::State, tempfile::TempDir, tempfile::TempDir) {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "# A\nglim\n", &["petra", "walter"]);
    b.commit_wiki(2, "f/b.md", "---\ntags: [t]\n---\n# B\nvosh\n", &["petra", "walter"]);
    b.commit_wiki(3, "c.md", "# C\nbrix\n", &["petra", "walter"]);
    let (mut st, tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter"]);
    st.session.settings.wiki_agent_search = true;
    let _ = st.handle(search("glim")).expect("the first read builds");
    let models = tempfile::tempdir().expect("models");
    fixture::write(models.path());
    (st, tmp, models)
}

fn choose(st: &mut crate::State, dir: &std::path::Path, semantic: bool) {
    st.handle(Command::PatchSettings {
        patch: json!({ "wiki_semantic": semantic, "wiki_model_dir": dir.display().to_string() }),
    })
    .expect("patch");
}

#[test]
fn a_chosen_folder_is_checked_and_its_state_is_readable() {
    let (mut st, _tmp, models) = seat();
    assert_eq!(model(&mut st), WikiModelState { state: "none".into(), ..Default::default() });
    choose(&mut st, models.path(), false);
    let ready = model(&mut st);
    assert_eq!((ready.state.as_str(), ready.name.as_str()), ("ready", "fixture-4d"), "{ready:?}");
    assert_eq!(ready.dir, models.path().display().to_string());

    let empty = tempfile::tempdir().expect("empty");
    choose(&mut st, empty.path(), false);
    let failed = model(&mut st);
    assert_eq!((failed.state.as_str(), failed.reason.as_str()), ("failed", "tokenizer.json missing"));
    std::fs::copy(models.path().join("tokenizer.json"), empty.path().join("tokenizer.json")).expect("copy");
    std::fs::write(empty.path().join("model.safetensors"), b"x").expect("write");
    choose(&mut st, empty.path(), false);
    assert!(model(&mut st).reason.starts_with("not a supported model: model.safetensors "), "names the file");

    st.handle(Command::PatchSettings { patch: json!({ "wiki_model_dir": "" }) }).expect("clear");
    assert_eq!(model(&mut st).state, "none");
}

#[test]
fn the_pinned_list_is_data_with_the_current_state() {
    let (mut st, _tmp, models) = seat();
    choose(&mut st, models.path(), false);
    match st.handle(Command::WikiModels).expect("models") {
        Reply::WikiModels { models: list, current } => {
            let blink = list.iter().find(|m| m.name == "blink-multilingual-64M").expect("blink");
            assert_eq!(blink.source, "huggingface.co/minishlab/blink-multilingual-64M");
            assert_eq!(blink.files.iter().filter(|f| f.name == "tokenizer.json").count(), 2);
            assert!(blink.files.iter().any(|f| f.name == "model.safetensors" && f.bytes == 256_000_088));
            assert_eq!(current.state, "ready");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn meaning_needs_a_ready_model_and_the_switch() {
    let (mut st, _tmp, models) = seat();
    let e = st.handle(mode("glim", "hybrid"));
    assert!(matches!(&e, Err(MoltError::BadPayload(m)) if m == "no model on this seat"), "{e:?}");
    choose(&mut st, models.path(), false);
    let e = st.handle(mode("glim", "semantic"));
    assert!(matches!(&e, Err(MoltError::BadPayload(m)) if m == "meaning search is off: [wiki] semantic"), "{e:?}");
    st.session.settings.wiki_agent_search = false;
    st.session.settings.wiki_semantic = true;
    assert!(matches!(st.handle(mode("glim", "hybrid")), Err(MoltError::AgentSearchOff)));
}

#[test]
fn hybrid_finds_the_other_word_for_the_same_thing() {
    let (mut st, _tmp, models) = seat();
    choose(&mut st, models.path(), true);
    assert_eq!(paths(st.handle(mode("glim", "lexical"))), ["a.md"]);
    // the vectors build on the first meaning read (inline in this harness)
    let hybrid = paths(st.handle(mode("glim", "hybrid")));
    assert_eq!(hybrid[..2], ["a.md", "f/b.md"], "{hybrid:?}");
    let semantic = paths(st.handle(mode("vosh", "semantic")));
    assert_eq!(semantic[..2], ["f/b.md", "a.md"], "the exact word first, its twin next: {semantic:?}");
    match st.handle(mode("glim", "hybrid")).expect("hybrid") {
        Reply::WikiSearch { hits, index_building, .. } => {
            assert!(!index_building);
            let b = hits.iter().find(|h| h.path == "f/b.md").expect("b");
            let why = b.why.as_ref().expect("why");
            assert!(why.terms.is_empty() && why.semantic_rank == Some(2), "{why:?}");
            let sec = b.section.as_ref().expect("section");
            assert_eq!(sec.heading, vec!["B".to_string()]);
            assert_eq!(b.title.as_deref(), Some("B"));
            assert!(b.snippet.contains("vosh"), "{}", b.snippet);
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(paths(st.handle(mode("", "hybrid"))).is_empty(), "an empty query finds nothing");
}

#[test]
fn filters_apply_before_the_fusion() {
    let (mut st, _tmp, models) = seat();
    choose(&mut st, models.path(), true);
    let _ = st.handle(mode("glim", "hybrid"));
    assert_eq!(paths(st.handle(with("glim", "hybrid", vec!["t".into()], None))), ["f/b.md"]);
    assert_eq!(paths(st.handle(with("glim", "semantic", Vec::new(), Some("f".into())))), ["f/b.md"]);
    assert!(paths(st.handle(with("glim", "semantic", vec!["none".into()], None))).is_empty());
}

#[test]
fn an_older_client_without_mode_sees_today_s_shape() {
    let (mut st, _tmp, models) = seat();
    choose(&mut st, models.path(), true);
    match st.handle(search("glim")).expect("plain") {
        Reply::WikiSearch { hits, page_cursor, .. } => {
            assert_eq!(hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(), ["a.md"], "word search only");
            let wire = serde_json::to_value(&hits[0]).expect("json");
            assert_eq!(wire.as_object().map(serde_json::Map::len), Some(4), "{wire}");
            assert!(page_cursor.is_none());
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn a_new_folder_drops_the_old_model_and_its_vectors() {
    let (mut st, _tmp, models) = seat();
    choose(&mut st, models.path(), true);
    let _ = st.handle(mode("glim", "hybrid"));
    assert!(st.meaning.vectors.is_some());
    let empty = tempfile::tempdir().expect("empty");
    choose(&mut st, empty.path(), true);
    assert!(st.meaning.vectors.is_none());
    let e = st.handle(mode("glim", "hybrid"));
    assert!(matches!(&e, Err(MoltError::BadPayload(m)) if m == "no model on this seat"), "{e:?}");
}
