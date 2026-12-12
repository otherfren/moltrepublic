// SPDX-License-Identifier: GPL-3.0-or-later

//! The wiki search switch and the agent tools
//! (`docs_archive/wiki/wiki_search.md` §5-§7).

use super::support::*;
use crate::chain::test_support::Builder;
use molt_core::{Command, Event, MoltError, Reply, WikiReadItem, WikiRelationFilter, WikiSearchOptions};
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
        options: None,
    }
}

fn rich(query: &str, options: WikiSearchOptions) -> Command {
    Command::WikiSearch {
        query: query.to_string(),
        tags: Vec::new(),
        kind: None,
        folder: None,
        props: Vec::new(),
        limit: 0,
        cursor: 0,
        options: Some(options),
    }
}

const PAGE: &str = "# A\nintro\n## One\nzwei eins drei\n## Two\nvier\n";

/// A stored seat with `a.md` (PAGE), `b.md` linking to it under `part_of`,
/// `c.md` in English; the agent switch as given.
fn seat(agent: bool) -> (crate::State, tempfile::TempDir) {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", PAGE, &["petra", "walter"]);
    b.commit_wiki(2, "b.md", "---\npart_of: \"[[a.md]]\"\n---\n# B\neins\n", &["petra", "walter"]);
    b.commit_wiki(3, "c.md", "# C\nThe meeting decides by voting, every member gets one vote in it.\n", &["petra", "walter"]);
    b.commit_wiki(4, "d.md", "€€\n", &["petra", "walter"]);
    let (mut st, tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter"]);
    st.session.settings.wiki_agent_search = agent;
    let _ = st.handle(search("eins")).expect("the first read builds");
    (st, tmp)
}

fn hits(r: Reply) -> (Vec<molt_core::WikiHit>, Option<String>) {
    match r {
        Reply::WikiSearch { hits, page_cursor, .. } => (hits, page_cursor),
        other => panic!("unexpected: {other:?}"),
    }
}

fn sections(r: Reply) -> Vec<molt_core::WikiSectionText> {
    match r {
        Reply::WikiSections { sections, .. } => sections,
        other => panic!("unexpected: {other:?}"),
    }
}

fn item(path: &str, heading: &[&str], bytes: Option<[u64; 2]>) -> WikiReadItem {
    WikiReadItem { path: path.to_string(), heading: heading.iter().map(|h| (*h).to_string()).collect(), bytes }
}

#[test]
fn with_the_switch_off_the_options_and_reads_are_refused_and_plain_search_works() {
    let (mut st, _tmp) = seat(false);
    assert!(matches!(st.handle(rich("eins", WikiSearchOptions::default())), Err(MoltError::AgentSearchOff)));
    assert!(matches!(
        st.handle(Command::WikiRead { item: item("a.md", &[], None), max_bytes: 0 }),
        Err(MoltError::AgentSearchOff)
    ));
    assert!(matches!(
        st.handle(Command::WikiReadMany { items: vec![item("a.md", &[], None)], max_bytes: 0 }),
        Err(MoltError::AgentSearchOff)
    ));
    let (found, cursor) = hits(st.handle(search("eins")).expect("plain"));
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|h| h.section.is_none() && h.why.is_none() && h.snippets.is_empty()));
    assert!(cursor.is_none());
    let wire = serde_json::to_value(&found[0]).expect("json");
    assert_eq!(wire.as_object().map(serde_json::Map::len), Some(4), "the older shape: {wire}");
}

#[test]
fn a_hit_names_its_section_its_matches_and_why() {
    let (mut st, _tmp) = seat(true);
    let (found, _) = hits(st.handle(rich("eins", WikiSearchOptions::default())).expect("search"));
    let a = found.iter().find(|h| h.path == "a.md").expect("a.md");
    let sec = a.section.as_ref().expect("section");
    assert_eq!(sec.heading, vec!["A".to_string(), "One".to_string()]);
    let range = usize::try_from(sec.bytes[0]).expect("small")..usize::try_from(sec.bytes[1]).expect("small");
    assert_eq!(&PAGE[range], "## One\nzwei eins drei\n");
    let s = &a.snippets[0];
    let [x, y] = s.offsets[0];
    assert_eq!(&s.text[usize::try_from(x).expect("small")..usize::try_from(y).expect("small")], "eins");
    assert!(a.why.as_ref().is_some_and(|w| w.terms.keys().any(|k| k.starts_with("body_"))));
}

#[test]
fn the_options_narrow_and_a_model_mode_is_refused() {
    let (mut st, _tmp) = seat(true);
    let only = |st: &mut crate::State, o: WikiSearchOptions| -> Vec<String> {
        hits(st.handle(rich("eins", o)).expect("search")).0.into_iter().map(|h| h.path).collect()
    };
    let rel = WikiRelationFilter { target: "a.md".to_string(), predicate: Some("part_of".to_string()) };
    assert_eq!(only(&mut st, WikiSearchOptions { relation: Some(rel), ..Default::default() }), vec!["b.md"]);
    let other = WikiRelationFilter { target: "a.md".to_string(), predicate: Some("cites".to_string()) };
    assert!(only(&mut st, WikiSearchOptions { relation: Some(other), ..Default::default() }).is_empty());
    assert!(only(&mut st, WikiSearchOptions { fields: vec!["title".to_string()], ..Default::default() }).is_empty());
    let found = hits(st.handle(rich("voting", WikiSearchOptions { lang: Some("en".to_string()), ..Default::default() })).expect("en")).0;
    assert_eq!(found.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(), vec!["c.md"]);
    assert_eq!(found[0].lang.as_deref(), Some("en"));
    for mode in ["semantic", "hybrid"] {
        let e = st.handle(rich("eins", WikiSearchOptions { mode: Some(mode.to_string()), ..Default::default() }));
        assert!(matches!(&e, Err(MoltError::BadPayload(m)) if m == "no model on this seat"), "{e:?}");
    }
    assert!(st.handle(rich("eins", WikiSearchOptions { fields: vec!["nope".to_string()], ..Default::default() })).is_err());
}

#[test]
fn the_cursor_pages_and_is_refused_once_the_index_moved() {
    let (mut st, _tmp) = seat(true);
    let one = |cursor: Option<String>| Command::WikiSearch {
        query: "eins".to_string(),
        tags: Vec::new(),
        kind: None,
        folder: None,
        props: Vec::new(),
        limit: 1,
        cursor: 0,
        options: Some(WikiSearchOptions { cursor, ..Default::default() }),
    };
    let (first, next) = hits(st.handle(one(None)).expect("page 1"));
    let next = next.expect("a second page");
    let (second, last) = hits(st.handle(one(Some(next.clone()))).expect("page 2"));
    assert_ne!(first[0].path, second[0].path);
    assert!(last.is_none());
    let (rev, at) = next.split_once(':').expect("rev:offset");
    let moved = format!("{rev}9:{at}");
    let e = st.handle(one(Some(moved)));
    assert!(matches!(&e, Err(MoltError::BadPayload(m)) if m.contains("index moved")), "{e:?}");
}

#[test]
fn a_read_returns_a_section_a_range_or_the_document_under_its_cap() {
    let (mut st, _tmp) = seat(true);
    let read = |st: &mut crate::State, it: WikiReadItem, cap: u32| {
        sections(st.handle(Command::WikiRead { item: it, max_bytes: cap }).expect("read")).remove(0)
    };
    let a = read(&mut st, item("a.md", &["A"], None), 0);
    assert_eq!(a.text.trim_end(), PAGE.trim_end(), "a heading reads with its subsections");
    let one = read(&mut st, item("a.md", &["One"], None), 0);
    assert_eq!(one.text, "## One\nzwei eins drei\n");
    assert_eq!(one.heading, vec!["A".to_string(), "One".to_string()]);
    let r = read(&mut st, item("a.md", &[], Some(one.bytes)), 0);
    assert_eq!(r.text, one.text);
    let cut = read(&mut st, item("a.md", &[], None), 5);
    assert!(cut.truncated && cut.text == "# A\ni" && cut.bytes == [0, 5]);
    // a cap below one character still advances
    let euro = read(&mut st, item("d.md", &[], None), 1);
    assert!(euro.truncated && euro.text == "€" && euro.bytes == [0, 3], "{euro:?}");
    assert!(st.handle(Command::WikiRead { item: item("zz.md", &[], None), max_bytes: 0 }).is_err());
    assert!(st.handle(Command::WikiRead { item: item("a.md", &["Nope"], None), max_bytes: 0 }).is_err());
}

#[test]
fn a_read_of_many_shares_one_cap_and_reports_per_item() {
    let (mut st, _tmp) = seat(true);
    let got = sections(
        st.handle(Command::WikiReadMany {
            items: vec![item("a.md", &["One"], None), item("zz.md", &[], None), item("b.md", &[], None)],
            max_bytes: 30,
        })
        .expect("many"),
    );
    assert_eq!(got.len(), 3);
    assert_eq!(got[0].text, "## One\nzwei eins drei\n");
    assert!(!got[1].error.is_empty() && got[1].text.is_empty());
    assert!(got[2].truncated && got[0].text.len() + got[2].text.len() == 30);
    let too_many = vec![item("a.md", &[], None); molt_core::WIKI_READ_MANY_ITEMS + 1];
    assert!(st.handle(Command::WikiReadMany { items: too_many, max_bytes: 0 }).is_err());
}

/// D3: no other seat can tell. Both switches, a model folder, a hybrid
/// search and a built index leave no envelope, no capability, no mirror declaration change,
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

    let models = tempfile::tempdir().expect("models");
    crate::wiki_index::semantic::fixture::write(models.path());
    let model_files = files_under(models.path());
    st.handle(Command::PatchSettings {
        patch: json!({ "wiki_agent_search": true, "wiki_semantic": true,
            "wiki_model_dir": models.path().display().to_string() }),
    })
    .expect("patch");
    // the first read starts the build (inline here) and says so
    let _ = st.handle(search("eins")).expect("search");
    match st.handle(search("eins")).expect("search") {
        Reply::WikiSearch { hits, .. } => assert_eq!(hits.len(), 1),
        other => panic!("unexpected: {other:?}"),
    }
    let hybrid = rich("eins", WikiSearchOptions { mode: Some("hybrid".to_string()), ..Default::default() });
    match st.handle(hybrid).expect("hybrid") {
        Reply::WikiSearch { hits, .. } => assert_eq!(hits.len(), 1),
        other => panic!("unexpected: {other:?}"),
    }
    assert!(st.meaning.vectors.is_some(), "the vectors were built");
    assert_eq!(files_under(models.path()), model_files, "the model folder is only read");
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
