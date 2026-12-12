// SPDX-License-Identifier: GPL-3.0-or-later

//! Meaning search (`docs_archive/wiki/wiki_search.md` §4-§7) over the
//! fixture model of `wiki_index::semantic::fixture`.

use super::support::*;
use super::wiki_agent_tests::search;
use crate::chain::test_support::Builder;
use crate::wiki_index::semantic::{self, fixture, Loaded, Vectors};
use crate::wiki_meaning::{stage_model, stage_vectors, ModelState};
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
    let (st, tmp, models, _) = seat_and_chain();
    (st, tmp, models)
}

/// [`seat`] with its chain, to apply more patches.
fn seat_and_chain() -> (crate::State, tempfile::TempDir, tempfile::TempDir, Builder) {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "# A\nglim\n", &["petra", "walter"]);
    b.commit_wiki(2, "f/b.md", "---\ntags: [t]\n---\n# B\nvosh\n", &["petra", "walter"]);
    b.commit_wiki(3, "c.md", "# C\nbrix\n", &["petra", "walter"]);
    let (mut st, tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter"]);
    st.session.settings.wiki_agent_search = true;
    let _ = st.handle(search("glim")).expect("the first read builds");
    let models = tempfile::tempdir().expect("models");
    fixture::write(models.path());
    (st, tmp, models, b)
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

fn loaded(dir: &std::path::Path) -> Loaded {
    semantic::load(semantic::verify(dir, &semantic::pins()).expect("verified")).expect("loaded")
}

fn net_model(st: &mut crate::State, generation: u64, loading: bool) {
    st.handle(Command::NetWikiModel { generation, loading }).expect("internal");
}

#[test]
fn a_late_check_of_an_older_folder_is_not_the_answer() {
    let (mut st, _tmp, models) = seat();
    let slot = st.meaning.staging.clone();
    // folder A's check is generation 1, folder B's is 2 and finishes first
    st.meaning.generation = 2;
    st.meaning.state = ModelState::Checking;
    stage_model(&slot, 2, Ok(loaded(models.path())));
    stage_model(&slot, 1, Ok(loaded(models.path())));
    net_model(&mut st, 2, false);
    net_model(&mut st, 1, false);
    assert_eq!(model(&mut st).state, "ready");
}

#[test]
fn a_check_whose_folder_was_cleared_leaves_nothing_parked() {
    let (mut st, _tmp, models) = seat();
    let slot = st.meaning.staging.clone();
    st.meaning.generation = 1;
    st.meaning.state = ModelState::Loading;
    st.handle(Command::PatchSettings { patch: json!({ "wiki_model_dir": "" }) }).expect("clear");
    stage_model(&slot, 1, Ok(loaded(models.path())));
    net_model(&mut st, 1, false);
    assert!(slot.lock().expect("slot").is_none(), "the dropped check's model stays parked");
    assert_eq!(model(&mut st).state, "none");
}

#[test]
fn a_late_vectors_build_does_not_replace_a_newer_one() {
    let (mut st, _tmp, models) = seat();
    choose(&mut st, models.path(), true);
    let model = st.meaning_model().expect("ready");
    let tree = st.wiki_tree().expect("tree");
    let at = st.vectors_stamp();
    let slot = st.meaning.vectors_staging.clone();
    stage_vectors(&slot, 2, at, Vectors::build(&model.model, &tree));
    stage_vectors(&slot, 1, (at.0.wrapping_sub(1), at.1), Vectors::build(&model.model, &tree));
    st.handle(Command::NetWikiVectorsReady { epoch: at.0, generation: at.1 }).expect("internal");
    assert!(st.meaning.vectors.is_some(), "the newer build was overwritten");
}

#[test]
fn vectors_built_before_an_unnamed_wiki_change_are_not_installed() {
    let (mut st, _tmp, models) = seat();
    choose(&mut st, models.path(), true);
    let model = st.meaning_model().expect("ready");
    let at = st.vectors_stamp();
    st.meaning.building = Some(at);
    let slot = st.meaning.vectors_staging.clone();
    stage_vectors(&slot, 1, at, Vectors::build(&model.model, &st.wiki_tree().expect("tree")));
    st.note_wiki_change(None);
    st.handle(Command::NetWikiVectorsReady { epoch: at.0, generation: at.1 }).expect("internal");
    assert!(st.meaning.vectors.is_none(), "vectors of the earlier tree came back");
}

#[test]
fn a_hand_edited_model_folder_is_checked_on_reload() {
    let (mut st, _tmp, models) = seat();
    let reload = |st: &mut crate::State, dir: &str| {
        let mut settings = st.session.settings.clone();
        settings.wiki_model_dir = dir.to_string();
        let (language, theme) = (st.session.language.clone(), st.session.theme.clone());
        st.handle(Command::ReloadSettings { settings, language, theme }).expect("reload");
    };
    reload(&mut st, &models.path().display().to_string());
    assert_eq!(model(&mut st).state, "ready");
    reload(&mut st, "");
    assert_eq!(model(&mut st).state, "none");
}

#[test]
fn a_relative_model_folder_is_refused() {
    let (mut st, _tmp, _models) = seat();
    st.handle(Command::PatchSettings { patch: json!({ "wiki_model_dir": "models" }) }).expect("patch");
    let m = model(&mut st);
    assert_eq!((m.state.as_str(), m.reason.as_str()), ("failed", "not an absolute path"));
}

#[test]
fn every_mode_refuses_an_oversized_query() {
    let (mut st, _tmp, models) = seat();
    choose(&mut st, models.path(), true);
    let long = "glim ".repeat(400);
    for m in ["semantic", "hybrid"] {
        let e = st.handle(mode(&long, m));
        assert!(matches!(&e, Err(MoltError::BadPayload(t)) if t.contains("too long")), "{m}: {e:?}");
    }
}

/// A channel standing in for the actor: what the engine sends itself is
/// handled here, in order.
fn attach(st: &mut crate::State) -> (tokio::sync::mpsc::Sender<crate::Envelope>, tokio::sync::mpsc::Receiver<crate::Envelope>) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    st.cmd_tx = tx.downgrade();
    (tx, rx)
}

async fn pump_until(st: &mut crate::State, rx: &mut tokio::sync::mpsc::Receiver<crate::Envelope>, done: impl Fn(&crate::State) -> bool) {
    while !done(st) {
        let env = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("the engine answered itself")
            .expect("open");
        let _ = st.handle(env.cmd);
    }
}

fn building(r: Result<Reply, MoltError>) -> (bool, Vec<String>) {
    match r.expect("search") {
        Reply::WikiSearch { hits, index_building, .. } => (index_building, hits.into_iter().map(|h| h.path).collect()),
        other => panic!("unexpected: {other:?}"),
    }
}

fn page(b: &mut Builder, id: u64, path: &str, body: &str) -> molt_core::ChainBlock {
    b.commit_wiki(id, path, body, &["petra", "walter"]);
    b.blocks.last().expect("the block").clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_vectors_follow_applied_patches() {
    let (mut st, _tmp, models, mut b) = seat_and_chain();
    let (_tx, mut rx) = attach(&mut st);
    choose(&mut st, models.path(), true);
    pump_until(&mut st, &mut rx, |st| matches!(st.meaning.state, ModelState::Ready(_))).await;
    assert!(building(st.handle(mode("glim", "semantic"))).0, "the first read builds off the actor");
    pump_until(&mut st, &mut rx, |st| st.meaning.vectors.is_some()).await;

    // one page: re-embedded on the actor, the read answers at once
    st.receive_block_from("petra", page(&mut b, 4, "d.md", "# D\nvosh\n"));
    let (busy, hits) = building(st.handle(mode("glim", "semantic")));
    assert!(!busy && hits.contains(&"d.md".to_string()), "{hits:?}");

    // many pages: rebuilt off the actor
    for i in 0..40u64 {
        st.receive_block_from("petra", page(&mut b, 5 + i, &format!("m/{i}.md"), "# M\nglim\n"));
    }
    assert!(building(st.handle(mode("glim", "semantic"))).0, "a big change re-embeds off the actor");
    pump_until(&mut st, &mut rx, |st| st.meaning.vectors.is_some()).await;
    let (busy, hits) = building(st.handle(mode("glim", "semantic")));
    assert!(!busy && hits.contains(&"m/39.md".to_string()), "{hits:?}");
}

fn sockets() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .expect("procfs")
        .flatten()
        .filter(|e| std::fs::read_link(e.path()).is_ok_and(|t| t.to_string_lossy().starts_with("socket:")))
        .count()
}

/// D1, behaviourally: the real check, load and meaning search open no
/// socket. The embedding closure's pin (`tests/embedding_c_free_guard.rs`)
/// is the proof; this is the supplement. Runs alone in a child process so
/// no other test's sockets count.
#[test]
fn loading_a_model_and_searching_by_meaning_opens_no_socket() {
    const ALONE: &str = "MOLT_TEST_ALONE";
    let name = "tests::wiki_meaning_tests::loading_a_model_and_searching_by_meaning_opens_no_socket";
    if std::env::var_os(ALONE).is_none() {
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([name, "--exact", "--nocapture", "--test-threads=1"])
            .env(ALONE, "1")
            .output()
            .expect("child runs");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&out.stderr));
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    rt.block_on(async {
        let (mut st, _tmp, models) = seat();
        let (_tx, mut rx) = attach(&mut st);
        let before = sockets();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let peak = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(before));
        let sampler = {
            let (stop, peak) = (stop.clone(), peak.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    peak.fetch_max(sockets(), std::sync::atomic::Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
            })
        };
        choose(&mut st, models.path(), true);
        assert_eq!(model(&mut st).state, "checking");
        pump_until(&mut st, &mut rx, |st| matches!(st.meaning.state, ModelState::Ready(_))).await;
        let _ = st.handle(mode("glim", "hybrid"));
        pump_until(&mut st, &mut rx, |st| st.meaning.vectors.is_some()).await;
        assert_eq!(paths(st.handle(mode("glim", "hybrid")))[..2], ["a.md", "f/b.md"]);
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        sampler.join().expect("sampler");
        assert_eq!(peak.load(std::sync::atomic::Ordering::SeqCst), before, "a socket opened");
    });
}
