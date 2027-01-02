// SPDX-License-Identifier: GPL-3.0-or-later
//! Wiki meaning search in the GUI: the Settings meaning row and explainer,
//! the bar's hybrid mode (`docs_archive/wiki/wiki_search.md` §5, §6).
//! Exercise the real loader with the engine's tiny, test-only model.

use super::*;
use crate::settings::{apply_wiki_models, meaning_on, wiki_meaning_line, wiki_model_cost, wiki_model_lines};
use crate::wiki_bridge::{hit_row, land_search, run_search, search_command};
use molt_core::{WikiModelState, WikiSearchView};

fn state(state: &str, name: &str, reason: &str) -> WikiModelState {
    WikiModelState { dir: "/m".into(), state: state.into(), name: name.into(), reason: reason.into() }
}

fn session(agent: bool, semantic: bool, model: &str) -> SessionView {
    let mut sv = SessionView::default();
    sv.settings.wiki_agent_search = agent;
    sv.settings.wiki_semantic = semantic;
    sv.wiki_search = WikiSearchView { model: state(model, "m", ""), ..WikiSearchView::default() };
    sv
}

fn session_ok(w: &WalletHandle, rt: &tokio::runtime::Runtime, until: impl Fn(&SessionView) -> bool) -> SessionView {
    for _ in 0..500 {
        if let Ok(Reply::Session(s)) = rt.block_on(w.execute(Command::ReadSession)) {
            if until(&s) {
                return *s;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the engine never reached the wanted session");
}

fn ctx(rt: &tokio::runtime::Runtime, w: &WalletHandle, ui: &AppWindow) -> Ctx {
    Ctx {
        rt: rt.handle().clone(),
        wallet: w.clone().into(),
        weak: ui.as_weak(),
        last_settings: Arc::new(Mutex::new(None)),
        chat_ui: Arc::new(Mutex::new(ChatUiState::default())),
    }
}

fn engine_models(w: &WalletHandle, rt: &tokio::runtime::Runtime) -> (Vec<molt_core::WikiModelInfo>, WikiModelState) {
    match rt.block_on(w.execute(Command::WikiModels)) {
        Ok(Reply::WikiModels { models, current }) => (models, current),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn the_meaning_row_says_each_state_in_one_line() {
    let line = |lang, s, n, r| wiki_meaning_line(lang, &state(s, n, r));
    assert_eq!(line(0, "none", "", ""), "off - no model");
    assert_eq!(line(1, "none", "", ""), "aus - kein Modell");
    assert_eq!(line(0, "checking", "", ""), "checking");
    assert_eq!(line(1, "checking", "", ""), "wird geprüft");
    assert_eq!(line(0, "loading", "", ""), "loading");
    assert_eq!(line(1, "loading", "", ""), "wird geladen");
    assert_eq!(line(0, "ready", "m-1", ""), "ready - m-1");
    assert_eq!(line(1, "ready", "m-1", ""), "bereit - m-1");
    let wrong = "not a supported model: model.safetensors 0123456789ab";
    assert_eq!(line(0, "failed", "", wrong), wrong);
    assert_eq!(line(1, "failed", "", wrong), "kein passendes Modell: model.safetensors 0123456789ab");
    assert_eq!(line(0, "failed", "", "tokenizer.json missing"), "tokenizer.json missing");
    assert_eq!(line(1, "failed", "", "tokenizer.json missing"), "tokenizer.json fehlt");
    assert_eq!(line(0, "failed", "", "cannot read the folder"), "cannot read the folder");
    assert_eq!(line(1, "failed", "", "cannot read the folder"), "Ordner nicht lesbar");
    assert_eq!(line(0, "failed", "", "cannot load the model"), "cannot load the model");
    assert_eq!(line(1, "failed", "", "cannot load the model"), "Modell nicht ladbar");
}

/// Without the switch, a ready model and Meaning on, the bar sends
/// exactly the command it always sent.
#[test]
fn the_bar_searches_by_meaning_only_with_switch_model_and_meaning_on() {
    for agent in [false, true] {
        for semantic in [false, true] {
            for model in ["none", "checking", "loading", "ready", "failed"] {
                let want = agent && semantic && model == "ready";
                assert_eq!(meaning_on(&session(agent, semantic, model)), want, "{agent} {semantic} {model}");
            }
        }
    }
    match search_command("garten", false) {
        Command::WikiSearch { query, tags, kind, folder, props, limit, cursor, options } => {
            assert_eq!((query.as_str(), limit, cursor), ("garten", 50, 0));
            assert!(tags.is_empty() && kind.is_none() && folder.is_none() && props.is_empty());
            assert!(options.is_none(), "the word search sends no options");
        }
        other => panic!("{other:?}"),
    }
    match search_command("garten", true) {
        Command::WikiSearch { options: Some(o), limit, .. } => {
            assert_eq!(o.mode.as_deref(), Some("hybrid"));
            assert_eq!(limit, 50);
            assert!(o.fields.is_empty() && o.relation.is_none() && o.lang.is_none() && o.cursor.is_none());
        }
        other => panic!("{other:?}"),
    }

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let chat_ui = Arc::new(Mutex::new(ChatUiState::default()));
    for (model, want) in [("loading", false), ("ready", true), ("none", false)] {
        crate::mirror::apply_session(&ui, &session(true, true, model), false, &chat_ui);
        assert_eq!(ui.global::<WikiState>().get_search_meaning(), want, "{model}");
    }
    crate::mirror::apply_session(&ui, &session(false, true, "ready"), false, &chat_ui);
    assert!(!ui.global::<WikiState>().get_search_meaning(), "the agent switch is off");
}

#[test]
fn a_hit_found_by_meaning_alone_is_marked_with_its_section() {
    let hit = |terms: &[&str], rank: Option<u32>| molt_core::WikiHit {
        path: "a.md".into(),
        title: Some("A".into()),
        score: 0.1,
        snippet: "eins".into(),
        section: Some(molt_core::WikiHitSection { heading: vec!["A".into(), "One".into()], bytes: [0, 4] }),
        lang: None,
        why: Some(molt_core::WikiWhy {
            terms: terms.iter().map(|t| ("body_de".to_string(), vec![(*t).to_string()])).collect(),
            semantic_rank: rank,
        }),
        snippets: Vec::new(),
    };
    let by_meaning = hit_row(hit(&[], Some(1)));
    assert!(by_meaning.meaning);
    assert_eq!(by_meaning.section.as_str(), "A > One");
    assert_eq!((by_meaning.path.as_str(), by_meaning.title.as_str(), by_meaning.snippet.as_str()), ("a.md", "A", "eins"));
    assert!(!hit_row(hit(&["eins"], Some(2))).meaning, "a word matched too");
    assert!(!hit_row(hit(&[], None)).meaning);
    let plain = molt_core::WikiHit { section: None, why: None, ..hit(&[], None) };
    assert_eq!(hit_row(plain), WikiHitRow { path: "a.md".into(), title: "A".into(), snippet: "eins".into(), ..WikiHitRow::default() });
}

fn page_patch() -> serde_json::Value {
    serde_json::json!({
        "op": "wiki_patch",
        "summary": "+1",
        "value": "diff --git a/alpha.md b/alpha.md\nnew file mode 100644\n--- /dev/null\n+++ b/alpha.md\n@@ -0,0 +1,3 @@\n+# Alpha\n+\n+Garten\n",
    })
}

/// The bar over a real engine: the word search as before, and a meaning
/// search the engine refuses (no model) falls back to it unchanged.
#[test]
fn the_bar_over_a_real_engine_finds_the_same_page_without_a_model() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    drop(chain_workspace_applied(tmp.path(), 2, &["a", "b"], false, &["memory"], &[(Surface::Memory, page_patch())]).0);
    let (w, _) = node_with_chat(tmp.path());
    let id = molt_storage::scan_workspaces(tmp.path()).first().map(|e| e.info().id).expect("on disk");
    rt.block_on(w.execute(Command::OpenWorkspace { id })).expect("opens");
    let search = |meaning| {
        for _ in 0..500 {
            let (rows, building) = rt.block_on(run_search(&w, "garten", meaning));
            if !building {
                return rows;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the index never finished");
    };
    let words = search(false);
    assert_eq!(words.len(), 1, "{words:?}");
    assert_eq!((words[0].path.as_str(), words[0].meaning), ("alpha.md", false));
    rt.block_on(w.execute(Command::PatchSettings {
        patch: serde_json::json!({ "wiki_agent_search": true, "wiki_semantic": true }),
    }))
    .expect("patch");
    assert_eq!(search(true), words, "no model: the word search answers");

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let g = ui.global::<WikiState>();
    g.set_search_query("garten".into());
    land_search(&ui, "garten", words.clone(), false);
    assert_eq!(g.get_search_hits().row_count(), 1);
    assert!(g.get_search_ran());
    land_search(&ui, "gart", Vec::new(), false);
    assert_eq!(g.get_search_hits().row_count(), 1, "a stale reply is dropped");
}

#[test]
fn the_window_loads_a_local_model_and_finds_a_semantic_only_hit() {
    i_slint_backend_testing::init_no_event_loop();
    let tmp = tempfile::tempdir().expect("tmp");
    let model = tempfile::tempdir().expect("model");
    let rt = rt();
    let _guard = rt.enter();
    let mut page = page_patch();
    page["value"] = page["value"]
        .as_str()
        .expect("diff")
        .replace("Garten", "vosh")
        .into();
    drop(
        chain_workspace_applied(
            tmp.path(),
            2,
            &["a", "b"],
            false,
            &["memory"],
            &[(Surface::Memory, page)],
        )
        .0,
    );
    let (w, _) = node_with_chat(tmp.path());
    let id = molt_storage::scan_workspaces(tmp.path())
        .first()
        .expect("workspace")
        .info()
        .id;
    rt.block_on(w.execute(Command::OpenWorkspace { id }))
        .expect("opens");
    rt.block_on(w.execute(Command::PatchSettings {
        patch: serde_json::json!({"wiki_agent_search":true,"wiki_semantic":true}),
    }))
    .expect("enable search");
    let ui = AppWindow::new().expect("window");
    let cx = ctx(&rt, &w, &ui);
    crate::actions::settings::wire(&ui, &cx);
    molt_engine::write_wiki_test_model(model.path());
    ui.invoke_wiki_model_chosen(model.path().display().to_string().into());
    let sv = session_ok(&w, &rt, |s| {
        matches!(s.wiki_search.model.state.as_str(), "ready" | "failed")
    });
    assert_eq!(
        sv.wiki_search.model.state, "ready",
        "{:?}",
        sv.wiki_search.model
    );
    crate::mirror::apply_session(&ui, &sv, false, &cx.chat_ui);
    let wiki = ui.global::<WikiState>();
    assert!(wiki.get_search_meaning());
    assert!(ui.get_wiki_meaning_line().contains("fixture-4d"));
    wiki.set_search_query("glim".into());
    let (hits, building) = rt.block_on(run_search(&w, "glim", wiki.get_search_meaning()));
    land_search(&ui, "glim", hits, building);
    let row = wiki
        .get_search_hits()
        .row_data(0)
        .expect("meaning hit without shared words");
    assert_eq!(row.path, "alpha.md");
    assert!(row.meaning);
}

/// A chosen folder reaches the engine; every failure the engine reports
/// renders in both languages, the file and hash kept as data.
#[test]
fn a_chosen_folder_reaches_the_engine_and_its_failure_renders() {
    i_slint_backend_testing::init_no_event_loop();
    let rt = rt();
    let _guard = rt.enter();
    let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    let cx = ctx(&rt, &w, &ui);
    crate::actions::settings::wire(&ui, &cx);
    let chose = |dir: &std::path::Path| {
        let dir = dir.display().to_string();
        ui.invoke_wiki_model_chosen(format!("  {dir} ").into());
        let sv = session_ok(&w, &rt, |s| s.wiki_search.model.dir == dir && s.wiki_search.model.state == "failed");
        crate::mirror::apply_session(&ui, &sv, false, &cx.chat_ui);
        sv
    };
    let empty = tempfile::tempdir().expect("empty");
    let sv = chose(empty.path());
    assert_eq!(sv.settings.wiki_model_dir, empty.path().display().to_string(), "the path is trimmed");
    assert_eq!(ui.get_wiki_meaning_line().as_str(), "tokenizer.json missing");
    assert!(!ui.get_wiki_model_ready());

    let junk = tempfile::tempdir().expect("junk");
    std::fs::write(junk.path().join("tokenizer.json"), b"{}").expect("write");
    std::fs::write(junk.path().join("model.safetensors"), b"x").expect("write");
    let sv = chose(junk.path());
    let reason = sv.wiki_search.model.reason.clone();
    let hash12 = reason.strip_prefix("not a supported model: model.safetensors ").expect("names the file");
    assert_eq!(hash12.len(), 12);
    assert_eq!(ui.get_wiki_meaning_line().as_str(), reason);
    crate::mirror::apply_session(&ui, &SessionView { language: "de".into(), ..sv }, false, &cx.chat_ui);
    assert_eq!(ui.get_wiki_meaning_line().as_str(), format!("kein passendes Modell: model.safetensors {hash12}"));

    let gone = junk.path().join("nope");
    chose(&gone);
    assert_eq!(ui.get_wiki_meaning_line().as_str(), "cannot read the folder");

    ui.invoke_wiki_semantic_toggled(true);
    session_ok(&w, &rt, |s| s.settings.wiki_semantic);
}

/// The ready / loading states come from the session view.
#[test]
fn the_session_states_render_in_the_meaning_row() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    let chat_ui = Arc::new(Mutex::new(ChatUiState::default()));
    let mut sv = session(true, false, "checking");
    crate::mirror::apply_session(&ui, &sv, false, &chat_ui);
    assert_eq!(ui.get_wiki_meaning_line().as_str(), "checking");
    assert!(!ui.get_wiki_model_ready());
    sv.wiki_search.model = state("ready", "m-1", "");
    crate::mirror::apply_session(&ui, &sv, false, &chat_ui);
    assert_eq!(ui.get_wiki_meaning_line().as_str(), "ready - m-1");
    assert!(ui.get_wiki_model_ready());
    assert_eq!(ui.get_wiki_model_dir().as_str(), "/m");
    assert!(!ui.get_wiki_semantic());
    sv.settings.wiki_semantic = true;
    sv.language = "de".into();
    crate::mirror::apply_session(&ui, &sv, false, &chat_ui);
    assert!(ui.get_wiki_semantic());
    assert_eq!(ui.get_wiki_meaning_line().as_str(), "bereit - m-1");
}

/// The explainer renders what `WikiModels` returns - nothing hard-coded.
#[test]
fn the_explainer_lists_what_the_engine_returns() {
    let rt = rt();
    let _guard = rt.enter();
    let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    let (models, current) = engine_models(&w, &rt);
    assert!(!models.is_empty());
    let lines = wiki_model_lines(&models);
    let mut at = 0;
    for (i, m) in models.iter().enumerate() {
        let head = &lines[at];
        assert_eq!((head.kind, head.text.as_str(), head.licence.as_str(), head.languages.as_str()), (0, m.name.as_str(), m.licence.as_str(), m.languages.as_str()));
        assert_eq!(head.recommended, i == 0, "the first listed is the recommended one");
        let mut by_name: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
        for f in &m.files {
            let e = by_name.entry(f.name.as_str()).or_default();
            *e = (*e).max(f.bytes);
        }
        let mb = by_name.values().sum::<u64>().div_ceil(1_000_000);
        assert_eq!(head.mb.as_str(), mb.to_string());
        let src = &lines[at + 1];
        assert_eq!((src.kind, src.text.as_str(), src.copy.as_str()), (1, m.source.as_str(), m.source.as_str()));
        for (j, f) in m.files.iter().enumerate() {
            let l = &lines[at + 2 + j];
            assert_eq!((l.kind, l.copy.as_str()), (2, f.sha256.as_str()));
            assert_eq!(l.text.as_str(), format!("{}  {}...", f.name, &f.sha256[..16]));
        }
        at += 2 + m.files.len();
        if i == 0 {
            assert_eq!(wiki_model_cost(0, &lines, &current), format!("Uses about {mb} MB of disk; in RAM about half that, briefly twice that while loading."));
            assert_eq!(wiki_model_cost(1, &lines, &current), format!("Braucht etwa {mb} MB Platte; im RAM etwa die Hälfte, beim Laden kurz das Doppelte."));
        }
    }
    assert_eq!(at, lines.len());
    let ready = WikiModelState { state: "ready".into(), name: models[models.len() - 1].name.clone(), ..current.clone() };
    let last = lines.iter().rfind(|l| l.kind == 0).expect("a model");
    assert!(wiki_model_cost(0, &lines, &ready).contains(&format!(" {} MB ", last.mb)));

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    apply_strings(&ui, 0);
    apply_wiki_models(&ui, &models, &current);
    let model = ui.get_wiki_model_lines();
    assert_eq!(model.row_count(), lines.len());
    assert_eq!(model.row_data(0).as_ref(), lines.first());
    assert_eq!(ui.get_wiki_model_cost().as_str(), wiki_model_cost(0, &lines, &current));
    let before = model.as_any().downcast_ref::<VecModel<WikiModelLine>>().map(|m| m as *const _);
    apply_wiki_models(&ui, &models, &current);
    let after = ui.get_wiki_model_lines();
    assert_eq!(before, after.as_any().downcast_ref::<VecModel<WikiModelLine>>().map(|m| m as *const _), "patched in place");
}

#[cfg(feature = "live-preview")]
mod rendered {
    use super::*;

    type Handle = i_slint_backend_testing::ElementHandle;

    fn labelled(ui: &AppWindow, wanted: &str) -> Vec<Handle> {
        Handle::find_by_element_type_name(ui, "Text")
            .filter(|t| t.size().height > 0.0 && t.accessible_label().is_some_and(|l| l == wanted))
            .collect()
    }

    fn button(ui: &AppWindow, label: &str) -> Vec<Handle> {
        Handle::find_by_element_id(ui, "AppButton::abtn-label")
            .filter(|e| e.size().height > 0.0 && e.accessible_label().is_some_and(|l| l == label))
            .collect()
    }

    fn frame() {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    }

    /// Settings > MCP, the meaning row collapsed.
    fn mcp_tab() -> (AppWindow, Shown) {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().expect("headless window");
        ui.set_screen(AppScreen::Settings);
        apply_strings(&ui, 0);
        ui.window().set_size(slint::PhysicalSize::new(1600, 1400));
        ui.set_set_tab(6);
        ui.set_wiki_meaning_line("off - no model".into());
        let shown = show_headless(&ui);
        frame();
        (ui, shown)
    }

    #[test]
    fn the_explainer_opens_lists_copies_and_closes_in_both_languages() {
        let rt = rt();
        let _guard = rt.enter();
        let w = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
        let (models, current) = engine_models(&w, &rt);
        let (ui, _shown) = mcp_tab();
        let wanted = Rc::new(RefCell::new(0));
        let seen = wanted.clone();
        ui.on_wiki_models_wanted(move || *seen.borrow_mut() += 1);
        let copied = Rc::new(RefCell::new(Vec::<String>::new()));
        let seen = copied.clone();
        ui.on_copy_text(move |t| seen.borrow_mut().push(t.to_string()));

        assert_eq!(labelled(&ui, "Meaning").len(), 1);
        assert_eq!(labelled(&ui, "off - no model").len(), 1);
        assert!(labelled(&ui, "Models that work").is_empty(), "collapsed");
        click(&ui, &button(&ui, "What is this?")[0]);
        frame();
        assert_eq!(*wanted.borrow(), 1, "opening asks the engine");
        apply_wiki_models(&ui, &models, &current);
        frame();
        for l in [
            "A model is a file that lets the search understand meaning.",
            "An English question then finds a German page.",
            "It stays on this computer; nobody else is affected.",
            "The app never downloads it. You get it yourself.",
            "Models that work",
            "1. Get model.safetensors and tokenizer.json.",
            "2. Put both in one folder.",
            "3. Choose the folder.",
            "4. Wait for \"ready\", then switch Meaning on.",
        ] {
            assert_eq!(labelled(&ui, l).len(), 1, "{l}");
        }
        assert_eq!(labelled(&ui, &models[0].source).len(), 1);
        assert_eq!(labelled(&ui, ui.get_wiki_model_cost().as_str()).len(), 1);
        let lines = wiki_model_lines(&models);
        let head = format!("{}   {} MB   {}   {} languages   (recommended)", models[0].name, lines[0].mb, models[0].licence, models[0].languages);
        assert_eq!(labelled(&ui, &head).len(), 1, "{head}");

        click(&ui, &button(&ui, "Copy address")[0]);
        click(&ui, &button(&ui, "Copy hash")[0]);
        assert_eq!(*copied.borrow(), [models[0].source.clone(), models[0].files[0].sha256.clone()]);
        assert_eq!(button(&ui, "Copy hash").len(), models.iter().map(|m| m.files.len()).sum::<usize>());

        apply_strings(&ui, 1);
        frame();
        for l in ["Bedeutung", "Passende Modelle", "3. Wähle den Ordner."] {
            assert_eq!(labelled(&ui, l).len(), 1, "{l}");
        }
        for b in ["Ausblenden", "Adresse kopieren", "Ordner wählen"] {
            assert!(!button(&ui, b).is_empty(), "{b}");
        }
        let head_de = format!("{}   {} MB   {}   {} Sprachen   (empfohlen)", models[0].name, lines[0].mb, models[0].licence, models[0].languages);
        assert_eq!(labelled(&ui, &head_de).len(), 1, "{head_de}");
        click(&ui, &button(&ui, "Ausblenden")[0]);
        frame();
        assert!(labelled(&ui, "Passende Modelle").is_empty(), "collapsed again");
        assert_eq!(button(&ui, "Was ist das?").len(), 1);
    }

    /// The folder is typed or pasted in the dialog; Browse is optional.
    #[test]
    fn a_typed_folder_path_leaves_the_dialog_for_the_engine() {
        let (ui, _shown) = mcp_tab();
        let chosen = Rc::new(RefCell::new(Vec::<String>::new()));
        let seen = chosen.clone();
        ui.on_wiki_model_chosen(move |d| seen.borrow_mut().push(d.to_string()));
        ui.set_wiki_model_dir("/old".into());
        click(&ui, &button(&ui, "What is this?")[0]);
        frame();
        click(&ui, &button(&ui, "Choose folder")[0]);
        frame();
        assert!(ui.get_wiki_model_modal_open());
        assert_eq!(ui.get_wiki_model_draft().as_str(), "/old", "the dialog starts at the chosen folder");
        assert_eq!(labelled(&ui, "The folder with model.safetensors and tokenizer.json.").len(), 1);
        ui.set_wiki_model_draft("/models/x".into());
        frame();
        click(&ui, &button(&ui, "Select")[0]);
        frame();
        assert!(!ui.get_wiki_model_modal_open());
        assert_eq!(*chosen.borrow(), ["/models/x"]);
    }

    /// The meaning check is greyed until the agent switch is on and a
    /// model is ready; a checked one can always be switched off.
    #[test]
    fn the_meaning_check_needs_the_agent_switch_and_a_ready_model() {
        let (ui, _shown) = mcp_tab();
        let toggled = Rc::new(RefCell::new(Vec::<bool>::new()));
        let seen = toggled.clone();
        ui.on_wiki_semantic_toggled(move |on| seen.borrow_mut().push(on));
        let check = || labelled(&ui, "Meaning")[0].clone();
        let status = labelled(&ui, "off - no model")[0].clone();
        let label_end = check().absolute_position().x + check().size().width;
        assert!(check().size().width > 0.0 && label_end <= status.absolute_position().x, "the label and the status line do not overlap");
        click(&ui, &check());
        ui.set_wiki_model_ready(true);
        frame();
        click(&ui, &check());
        assert!(toggled.borrow().is_empty(), "no agent switch: greyed");
        ui.set_wiki_agent_search(true);
        frame();
        click(&ui, &check());
        assert_eq!(*toggled.borrow(), [true]);
        ui.set_wiki_semantic(true); // the engine agreed
        ui.set_wiki_model_ready(false);
        ui.set_wiki_agent_search(false);
        frame();
        click(&ui, &check());
        assert_eq!(*toggled.borrow(), [true, false], "on can be switched off");
    }

    fn memory_pane() -> (AppWindow, Shown) {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().expect("headless window");
        apply_strings(&ui, 0);
        ui.set_screen(AppScreen::Main);
        ui.set_selected_surface("memory".into());
        ui.set_selected_view("brain".into());
        ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab { key: "memory".into(), ..SurfaceTab::default() }])));
        ui.window().set_size(slint::PhysicalSize::new(1400, 900));
        let shown = show_headless(&ui);
        frame();
        (ui, shown)
    }

    #[test]
    fn the_bar_names_its_meaning_mode_and_marks_a_meaning_hit() {
        let (ui, _shown) = memory_pane();
        let g = ui.global::<WikiState>();
        assert_eq!(labelled(&ui, "Search the wiki").len(), 1, "today's bar");
        assert!(labelled(&ui, "Search the wiki by words and meaning").is_empty());
        g.set_search_meaning(true);
        frame();
        assert_eq!(labelled(&ui, "Search the wiki by words and meaning").len(), 1);
        apply_strings(&ui, 1);
        frame();
        assert_eq!(labelled(&ui, "Wiki nach Wörtern und Bedeutung durchsuchen").len(), 1);
        apply_strings(&ui, 0);
        g.set_search_query("garten".into());
        let row = |path: &str, meaning: bool, section: &str| WikiHitRow {
            path: path.into(),
            title: path.into(),
            snippet: "s".into(),
            meaning,
            section: section.into(),
        };
        land_search(&ui, "garten", vec![row("a.md", true, "A > One"), row("b.md", false, "")], false);
        frame();
        assert_eq!(labelled(&ui, "by meaning - A > One").len(), 1);
        assert_eq!(labelled(&ui, "b.md").len(), 1);
        assert_eq!(Handle::find_by_element_type_name(&ui, "Text").filter(|t| t.accessible_label().is_some_and(|l| l.starts_with("by meaning"))).count(), 1, "the word hit carries no mark");
        apply_strings(&ui, 1);
        frame();
        assert_eq!(labelled(&ui, "nach Bedeutung - A > One").len(), 1);
    }
}
