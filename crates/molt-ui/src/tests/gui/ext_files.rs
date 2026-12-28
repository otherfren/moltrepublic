// SPDX-License-Identifier: GPL-3.0-or-later
//! Files of requests, answers and messages in the window, headless.

use molt_core::check::CheckState;
use molt_core::consulate::view::{ItemState, Tile};
use molt_core::consulate::{KeyView, KeysView, Limits, ModeValue};
use molt_core::diplomacy::ContactState;
use molt_core::ext_store::{Book, ExtFile, ExtText, FileState, FileView, Role};
use molt_core::{Command, MoltError, Reply};

use super::super::consulate::{id, item_row, version, KEY};
use super::super::diplomacy as dp;
use super::consulate as cs;
use super::diplomacy as dips;
use super::*;
use crate::actions::ext_files::{self as xf, look, Seen};
use crate::actions::{consulate as cpane, diplomacy as dpane};
use crate::consulate::Views;
use crate::{Consulate, Diplomacy, ExtFiles};

fn sha(n: u32) -> String {
    format!("{n:064x}")
}

pub(super) fn file(n: u32, name: &str, size: u64) -> ExtFile {
    ExtFile { name: ExtText(name.into()), mime: ExtText("image/png".into()), size, sha256: sha(n) }
}

pub(super) fn seen(n: u32, name: &str, mime: &str, check: Option<CheckState>) -> FileView {
    FileView {
        name: Some(ExtText(name.into())),
        mime: Some(ExtText(mime.into())),
        size: 3_100_000,
        sha256: sha(n),
        state: FileState::Here,
        held: 3_100_000,
        secs_left: None,
        check,
        check_id: check.map(|_| sha(900 + n)),
    }
}

pub(super) fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(w, h, image::Rgba([200, 80, 40, 255]))).write_to(&mut out, image::ImageFormat::Png).expect("png");
    out.into_inner()
}

/// The request `n` with `files` of its client on screen.
fn request(files: Vec<FileView>) -> (AppWindow, Shown) {
    let (ui, shown) = cs::screen("requests", 0);
    xf::wire_local(&ui);
    xf::enter_workspace(&ui, "w");
    let mut row = item_row(1, ItemState::Waiting, Tile::Waiting);
    row.external.as_mut().expect("a request").files = files;
    ui.global::<Consulate>().invoke_select(id(1).into());
    cs::land(&ui, Views { keys: Some(keys(5_000_000)), ..cs::with_item(super::super::consulate::list(vec![row.clone()], 0, 1), row) });
    (ui, shown)
}

fn keys(bytes: u32) -> KeysView {
    KeysView {
        mode: molt_core::consulate::Mode { rev: 1, value: ModeValue::On, off_rev: 0 },
        settings: Default::default(),
        keys: vec![KeyView {
            key: KEY.to_string(),
            desc: "shop".to_string(),
            rev: 1,
            gen: 1,
            limits: molt_core::consulate::KeyLimits { bytes: Some(bytes), ..Default::default() },
            effective: Limits { bytes, ..Default::default() },
            stopped: false,
            overlap_until: None,
            to_reveal: false,
            open: 1,
        }],
        revoked: Vec::new(),
    }
}

/// The engine took `f` in for the open dialog.
fn attach(ui: &AppWindow, f: &ExtFile) {
    let t = xf::taking(ui).expect("a dialog takes files");
    assert_eq!(xf::coming(ui, &t, 1), 1);
    xf::taken(ui, &t, Ok(Reply::ExternalFile { file: f.clone() }));
}

fn attached(ui: &AppWindow) -> Vec<String> {
    ui.global::<ExtFiles>().get_attached().iter().map(|a| a.name.to_string()).collect()
}

#[test]
fn an_answer_goes_out_with_its_files_alone() {
    let (ui, _shown) = request(vec![]);
    let g = ui.global::<ExtFiles>();
    cpane::write(&ui, 1);
    assert!(cpane::compose_command(&ui).is_none(), "nothing written");
    let t = xf::taking(&ui).expect("takes files");
    match t.command("/tmp/a.png".into()) {
        Command::ExternalFileAdd { store: Book::Consulate, to, .. } => assert_eq!(to, KEY),
        other => panic!("{other:?}"),
    }
    assert_eq!(xf::coming(&ui, &t, 1), 1);
    assert!(!g.get_ready(), "one is still taken in");
    xf::taken(&ui, &t, Ok(Reply::ExternalFile { file: file(1, "a.png", 3_100_000) }));
    attach(&ui, &file(2, "b.png", 1_000));
    assert_eq!((attached(&ui), g.get_ready()), (vec!["a.png".to_string(), "b.png".into()], true));
    assert_eq!(g.get_sum(), "2 of 8 files, 3.2 MB of 5 MB");
    g.invoke_detach(sha(1).into());
    match cpane::compose_command(&ui) {
        Some(Command::ConsulateAnswer { role: Role::Answer, text: None, json: None, files, .. }) => assert_eq!(files, vec![file(2, "b.png", 1_000)]),
        other => panic!("{other:?}"),
    }
    // the next answer starts without them
    let out = cpane::sending(&ui).expect("sent");
    cpane::settled(&ui, &out, Ok(Reply::Ack), "".into());
    cpane::write(&ui, 1);
    assert_eq!(attached(&ui), Vec::<String>::new());
}

#[test]
fn the_limit_and_the_number_of_files_are_kept() {
    let (ui, _shown) = request(vec![]);
    let g = ui.global::<ExtFiles>();
    cpane::write(&ui, 1);
    attach(&ui, &file(1, "big.png", 5_000_001));
    assert!(g.get_over() && !g.get_ready(), "more than the key takes");
    g.invoke_detach(sha(1).into());
    (0..7).for_each(|n| attach(&ui, &file(n, &format!("{n}.png"), 10)));
    let t = xf::taking(&ui).expect("one more");
    assert_eq!(xf::coming(&ui, &t, 3), 1, "eight in all");
    assert!(g.get_full() && xf::taking(&ui).is_none());
    xf::taken(&ui, &t, Err(MoltError::BadPayload("x".into())));
    assert!(!g.get_full() && g.get_ready(), "a refused one leaves its place");
}

#[test]
fn a_file_taken_in_too_late_goes_nowhere() {
    let (ui, _shown) = request(vec![]);
    cpane::write(&ui, 1);
    let t = xf::taking(&ui).expect("takes files");
    xf::coming(&ui, &t, 1);
    ui.global::<Consulate>().invoke_close_compose();
    cpane::write(&ui, 1);
    xf::taken(&ui, &t, Ok(Reply::ExternalFile { file: file(1, "late.png", 10) }));
    assert_eq!(attached(&ui), Vec::<String>::new());
    assert!(ui.global::<ExtFiles>().get_ready());
}

/// The engine keeps an upload for an hour.
#[test]
fn an_expired_upload_is_attached_again_and_the_text_stays() {
    let (ui, _shown) = request(vec![]);
    let g = ui.global::<Consulate>();
    cpane::write(&ui, 1);
    g.set_compose_text("yes".into());
    attach(&ui, &file(1, "a.png", 10));
    let out = cpane::sending(&ui).expect("sent");
    cpane::settled(&ui, &out, Err(MoltError::Consulate(molt_core::consulate::ConsulateRefusal::FileMissing)), "".into());
    let x = ui.global::<ExtFiles>();
    let row = x.get_attached().row_data(0).expect("still listed");
    assert_eq!((g.get_compose_text().as_str(), row.gone, row.info.as_str()), ("yes", true, "Upload expired - attach again"));
    assert!(!x.get_ready());
    attach(&ui, &file(1, "a.png", 10));
    assert!(x.get_ready(), "the same one again");
}

/// What is on screen behind the dialog may leave; its files may not.
#[test]
fn an_answers_files_outlast_the_entry_on_screen() {
    let (ui, _shown) = request(vec![]);
    cpane::write(&ui, 1);
    ui.global::<Consulate>().set_compose_text("see the file".into());
    attach(&ui, &file(1, "a.png", 10));
    cs::land(&ui, Views { list: Some(super::super::consulate::list(vec![], 0, 1)), item: Some(Err(())), ..Views::default() });
    match cpane::compose_command(&ui) {
        Some(Command::ConsulateAnswer { files, .. }) => assert_eq!(files.len(), 1),
        other => panic!("{other:?}"),
    }
    assert_eq!(attached(&ui), ["a.png"]);
}

#[test]
fn files_for_a_partner_outlast_an_unread_book() {
    let mut there = dp::contact(dp::PEER, "Harbour", ContactState::Active);
    there.takes_files = true;
    let (ui, _shown) = dips::screen_with("inbox", 0, dp::facts(vec![there], vec![], vec![dp::contact_op(dp::PEER, 1, 2, "Harbour")]));
    xf::wire_local(&ui);
    xf::enter_workspace(&ui, "w");
    dpane::open_form(&ui, 13, dp::PEER);
    attach(&ui, &file(1, "a.png", 10));
    let takes = |yes| {
        dpane::with(|st| st.facts.book.as_mut().expect("a book").contacts[0].takes_files = yes);
        dpane::render(&ui);
        ui.global::<ExtFiles>().get_ready()
    };
    assert_eq!((takes(false), takes(true)), (false, true), "as the partner says now");
    dpane::with(|st| st.facts.book = None);
    dpane::render(&ui);
    match dpane::form_command(&ui) {
        Ok(Command::DiplomacyMessage { files, .. }) => assert_eq!(files.len(), 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_partners_files_stay_with_that_partner() {
    let mut there = dp::contact(dp::PEER, "Harbour", ContactState::Active);
    there.takes_files = true;
    let old = dp::contact(dp::OTHER, "Mill", ContactState::Active);
    let f = dp::facts(vec![there, old], vec![], vec![dp::contact_op(dp::PEER, 1, 2, "Harbour"), dp::contact_op(dp::OTHER, 1, 4, "Mill")]);
    let (ui, _shown) = dips::screen_with("inbox", 0, f);
    xf::wire_local(&ui);
    xf::enter_workspace(&ui, "w");
    let (g, x) = (ui.global::<Diplomacy>(), ui.global::<ExtFiles>());
    dpane::open_form(&ui, 13, "");
    assert!(!x.get_addressed() && xf::taking(&ui).is_none(), "to nobody yet");
    let to = |name: &str| {
        let at = g.get_form_names().iter().position(|n| n.starts_with(name)).expect("offered");
        g.set_form_pick(i32::try_from(at).expect("few"));
        g.invoke_recipient_picked();
    };
    to("Harbour");
    attach(&ui, &file(1, "a.png", 10));
    match dpane::form_command(&ui) {
        Ok(Command::DiplomacyMessage { peer, text: None, json: None, files, .. }) => assert_eq!((peer.as_str(), files.len()), (dp::PEER, 1)),
        other => panic!("{other:?}"),
    }
    to("Mill");
    assert_eq!((attached(&ui).len(), x.get_no_files()), (0, true), "its build takes none");
    assert!(xf::taking(&ui).is_none());
    to("Harbour");
    assert_eq!(attached(&ui), ["a.png"]);
    g.invoke_close_form();
    dpane::open_form(&ui, 13, dp::PEER);
    assert_eq!(attached(&ui), ["a.png"], "a draft keeps them");
}

#[test]
fn a_line_says_how_its_file_stands() {
    let l = crate::i18n::Lexicon::en();
    let of = |ours| crate::ext_files::Owner { store: Book::Consulate, id: "r", version: None, ours };
    let row = |f: FileView, ours: bool| crate::ext_files::rows(&l, of(ours), &[f]).remove(0);
    let here = |check| row(seen(1, "a.png", "image/png", check), false);
    let ok = here(Some(CheckState::Ok));
    assert_eq!((ok.asks, ok.unseen, ok.release, ok.again, ok.save, ok.kind), (false, false, false, false, true, 1));
    let bad = here(Some(CheckState::Rejected));
    assert_eq!((bad.asks, bad.unseen, bad.release, bad.again), (true, true, true, true));
    let blind = here(Some(CheckState::NotCheckable));
    assert_eq!((blind.asks, blind.release, blind.again), (true, true, false));
    assert_eq!(blind.check, "Check: cannot read this file - release it by hand");
    let waiting = here(Some(CheckState::Waiting));
    assert_eq!((waiting.asks, waiting.release), (true, false));
    let off = here(None);
    assert_eq!((off.asks, off.unseen, off.release), (true, false, false));
    let own = row(seen(1, "a.png", "image/png", None), true);
    assert_eq!((own.asks, own.check.as_str(), own.save), (false, "", true));

    let way = |secs_left, state, held| row(FileView { state, held, secs_left, size: 5_000_000, ..seen(1, "a", "image/png", None) }, false);
    let r = way(Some(1_150), FileState::UnderWay, 3_100_000);
    assert_eq!((r.state.as_str(), r.moving, r.save, r.kind), ("Under way: 3.1 MB of 5 MB (about 20 min)", true, false, 0));
    assert_eq!(way(None, FileState::UnderWay, 0).state, "Under way: 0 B of 5 MB");
    assert_eq!(way(None, FileState::UnderWay, 4_999_999).state, "Under way: 4.9 MB of 5 MB");
    assert_eq!(way(Some(20_000), FileState::UnderWay, 0).state, "Under way: 0 B of 5 MB (about 6 h)");
    let r = way(None, FileState::NoRoom, 0);
    assert_eq!((r.state.as_str(), r.no_room, r.moving), ("No room on this seat", true, false));

    // only what a preview can show in bounds
    let kind = |mime: &str, size| row(FileView { size, held: size, ..seen(1, "a", mime, None) }, true).kind;
    assert_eq!([kind("image/svg+xml", 9), kind("text/html", 9), kind("image/gif", 9), kind("application/pdf", 9)], [0; 4]);
    assert_eq!([kind("text/plain; charset=utf-8", 65_536), kind("text/plain", 65_537)], [2, 0]);
    assert_eq!([kind("image/webp", 10_000_000), kind("image/webp", 10_000_001)], [1, 0]);
    // a name that hides something says so
    let odd = row(seen(1, "a\u{202E}gnp.exe", "image/png", None), false);
    assert_eq!((odd.name.as_str(), odd.hidden), ("agnp.exe", true));
}

#[test]
fn a_preview_shows_marks_and_bounded_images() {
    let Seen::Text(text, true) = look(2, "a\u{202E}b\u{0}c\nd".as_bytes()) else { panic!("text with marks") };
    assert_eq!(text, "a[U+202E]b[U+0000]c\nd");
    assert!(matches!(look(2, b"plain\r\n"), Seen::Text(t, false) if t == "plain\n"));
    let Seen::Image(i) = look(1, &png(3_000, 10)) else { panic!("an image") };
    assert!(i.width <= 2_048, "{}", i.width);
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"/>"#;
    assert!(matches!(look(1, svg), Seen::Nothing), "never drawn from outside");
    assert!(matches!(look(1, &png(9_000, 1)), Seen::Nothing), "too wide");
}

#[test]
fn a_late_preview_lands_nowhere() {
    let (ui, _shown) = request(vec![seen(1, "a.png", "image/png", Some(CheckState::Ok))]);
    let x = ui.global::<ExtFiles>();
    let row = || ui.global::<Consulate>().get_files().row_data(0).expect("a file");
    let v = xf::viewing(&ui, &row()).expect("previewable");
    assert!(matches!(v.cmd, Command::ReadExternalFile { cap: 10_000_000, .. }));
    assert_eq!(x.get_view(), 1);
    x.invoke_close_view();
    xf::seen(&ui, &v, look(1, &png(4, 4)));
    assert_eq!(x.get_view(), 0, "its dialog is closed");
    let v = xf::viewing(&ui, &row()).expect("previewable");
    xf::enter_workspace(&ui, "other");
    xf::seen(&ui, &v, look(1, &png(4, 4)));
    assert_eq!((x.get_view(), x.get_view_name().as_str()), (0, ""), "another republic");
}

#[test]
fn a_question_about_a_file_closes_with_its_republic() {
    let (ui, _shown) = request(vec![seen(1, "a.png", "image/png", Some(CheckState::Rejected))]);
    let x = ui.global::<ExtFiles>();
    x.set_ask(2);
    xf::enter_workspace(&ui, "w");
    assert_eq!(x.get_ask(), 2, "the same one");
    xf::enter_workspace(&ui, "other");
    assert_eq!(x.get_ask(), 0);
}

#[test]
fn a_file_is_saved_beside_what_is_there() {
    let (ui, _shown) = request(vec![seen(1, "../../x\u{202E}/a.png", "image/png", Some(CheckState::Ok))]);
    let row = ui.global::<Consulate>().get_files().row_data(0).expect("a file");
    let name = xf::offered(&row.name);
    assert!(!name.contains('/') && !name.starts_with('.') && !name.contains('\u{202E}'), "{name}");
    let dir = tempfile::tempdir().expect("dir");
    let dest = dir.path().join("a.png");
    match xf::save_command(&row, &dest) {
        Ok(Command::ExternalFileSave { store: Book::Consulate, id: r, version: None, sha256, dest: Some(d) }) => {
            assert_eq!((r, sha256, d), (id(1), sha(1), dest.display().to_string()));
        }
        other => panic!("{other:?}"),
    }
    std::fs::write(&dest, "mine").expect("written");
    assert_eq!(xf::save_command(&row, &dest).expect_err("taken"), "There is a file of that name - choose another");
}

/// The vote stays shut until every file is here, and says so.
#[test]
fn a_vote_waits_for_the_files() {
    let (ui, _shown) = request(vec![]);
    let row = item_row(1, ItemState::Vote, Tile::Discussion);
    let put = |state| {
        let mut v = cs::with_item(super::super::consulate::list(vec![row.clone()], 0, 1), row.clone());
        if let Some(Ok(i)) = &mut v.item {
            i.versions = vec![molt_core::consulate::view::VersionView { files: vec![FileView { state, ..seen(1, "a.png", "image/png", None) }], ..version("v1", Role::Answer, None) }];
        }
        cs::land(&ui, v);
        let g = ui.global::<Consulate>();
        (g.get_cards().row_data(0).expect("the vote").blocked.to_string(), g.get_version_loading(), g.get_version_files().row_count())
    };
    assert_eq!(put(FileState::UnderWay), ("Files still under way".to_string(), false, 1));
    assert_eq!(put(FileState::Here), (String::new(), false, 1));
}

/// Agents read the window's state: no name from outside stands in it.
#[test]
fn the_windows_state_names_no_file() {
    let (ui, _shown) = request(vec![seen(1, "SECRETNAME.png", "image/png", Some(CheckState::Rejected))]);
    let x = ui.global::<ExtFiles>();
    let row = ui.global::<Consulate>().get_files().row_data(0).expect("a file");
    x.invoke_ask_preview(row.clone());
    let v = xf::viewing(&ui, &row).expect("previewable");
    xf::seen(&ui, &v, look(2, b"SECRETNAME"));
    assert!(x.get_ask_title().contains("SECRETNAME"));
    let s = serde_json::to_string(&crate::mirror::build_ui_snapshot(&ui)).expect("json");
    assert!(!s.contains("SECRETNAME"), "{s}");
    for l in [crate::i18n::Lexicon::en(), crate::i18n::Lexicon::de()] {
        assert!([l.xf_saved, l.xf_failed, l.xf_exists].iter().all(|t| !t.contains('{')));
    }
}

#[test]
fn the_profile_says_how_the_logo_stands() {
    let profile = |logo| dp::value(molt_core::diplomacy::DiplomacyOp::Profile(molt_core::diplomacy::Profile { rev: 1, name: "Our port".into(), desc: "".into(), logo }));
    let shows = |logo: bool, unfit: bool, waits: Option<&str>| {
        let mut f = dp::facts(vec![dp::contact(dp::PEER, "Harbour", ContactState::Active)], vec![], vec![profile(logo)]);
        let b = f.book.as_mut().expect("a book");
        (b.logo, b.logo_unfit, b.logo_waits) = (logo, unfit, waits.map(str::to_string));
        let (ui, _shown) = dips::screen_with("partners", 0, f);
        let g = ui.global::<Diplomacy>();
        let note = g.get_profile_logo_note().to_string();
        dpane::open_form(&ui, 7, "");
        let open = g.get_form_logo();
        g.set_form_logo(!open);
        let Ok(Command::DiplomacyProfile { logo: Some(sent), .. }) = dpane::form_command(&ui) else { panic!("a profile") };
        (note, open, sent)
    };
    assert_eq!(shows(false, false, None), (String::new(), false, true));
    assert_eq!(shows(true, false, Some("bob")), ("Logo not shown yet, older build: bob".into(), true, false));
    assert_eq!(shows(true, true, None).0, "Logo not shown: over 200 KB or no PNG, JPEG or WebP");
}

#[test]
fn a_partners_logo_stands_beside_its_name() {
    let mut c = dp::contact(dp::PEER, "Harbour", ContactState::Active);
    c.logo = true;
    let (ui, _shown) = dips::screen_with("partners", 0, dp::facts(vec![c], vec![], vec![dp::contact_op(dp::PEER, 1, 2, "Harbour")]));
    let g = ui.global::<Diplomacy>();
    assert_eq!(dpane::with(|st| st.logos_due()), [dp::PEER]);
    assert!(dpane::with(|st| st.logos_due()).is_empty(), "not again at once");
    let logo = || crate::ext_files::picture(&png(64, 32));
    dpane::logo_here(&ui, "elsewhere", dp::PEER, logo());
    assert!(!g.get_contacts().row_data(0).expect("a partner").has_logo, "of another republic");
    dpane::logo_here(&ui, "w", dp::PEER, logo());
    let row = g.get_contacts().row_data(0).expect("a partner");
    assert!(row.has_logo && row.name.contains("Harbour"));
    dpane::pick(&ui, dp::PEER);
    assert!(g.get_partner().has_logo && g.get_prints().row_count() > 0, "its number stays");
}

#[test]
fn the_space_for_files_is_a_setting() {
    use crate::settings::gb_field;
    assert_eq!(gb_field("2.14", 2_147_483_648), 2_147_483_648, "untouched keeps its bytes");
    assert_eq!((gb_field("5", 1), gb_field("0,5", 1), gb_field("x", 7), gb_field("", 7)), (5_000_000_000, 500_000_000, 7, 7));
}

#[cfg(feature = "live-preview")]
mod drawn {
    use super::*;
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};

    fn button(ui: &AppWindow, label: &str) -> ElementHandle {
        ElementHandle::find_by_accessible_label(ui, label)
            .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .last()
            .unwrap_or_else(|| panic!("no button {label}"))
    }

    /// Nothing is read before the word of the member, for exactly this file.
    #[test]
    fn preview_and_release_ask_first() {
        let (ui, _shown) = request(vec![
            seen(1, "first.png", "image/png", Some(CheckState::Rejected)),
            seen(2, "second.png", "image/png", Some(CheckState::NotCheckable)),
        ]);
        ui.window().set_size(slint::PhysicalSize::new(1400, 2400));
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(400));
        let x = ui.global::<ExtFiles>();
        let read = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let r = read.clone();
        x.on_preview(move |f| r.borrow_mut().push(f.name.to_string()));
        button(&ui, "Preview…").invoke_accessible_default_action();
        assert_eq!((x.get_ask(), x.get_ask_title().as_str()), (1, "Preview: second.png"));
        assert!(x.get_ask_body().contains("cannot read this file") && read.borrow().is_empty());
        x.invoke_close_ask();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(400));
        button(&ui, "Release file…").invoke_accessible_default_action();
        assert_eq!((x.get_ask(), x.get_ask_title().as_str()), (2, "Release file: second.png"));
        assert!(x.get_ask_body().contains("this seat only"));
        let row = ui.global::<Consulate>().get_files().row_data(1).expect("the second");
        match xf::word(&row, true) {
            Some(Command::CheckRelease { store: Book::Consulate, id, beside: None }) => assert_eq!(id, sha(902)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn what_is_typed_counts_against_the_same_limit() {
        let (ui, _shown) = request(vec![]);
        cpane::write(&ui, 1);
        attach(&ui, &file(1, "a.png", 4_999_990));
        let x = ui.global::<ExtFiles>();
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(400));
        assert!(!x.get_over());
        ui.global::<Consulate>().set_compose_text("twenty characters ok".into());
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(400));
        assert!(x.get_over() && !x.get_ready());
    }

    /// The longest name, the smallest window, the largest font.
    #[test]
    fn a_long_name_stays_in_the_window() {
        let long = "a-very-long-file-name-".repeat(11);
        let (ui, _shown) = request(vec![seen(1, &long, "image/png", Some(CheckState::Rejected))]);
        let t = ui.global::<Theme>();
        t.set_fs_app(21.0);
        t.set_fs_nav(20.0);
        ui.window().set_size(slint::PhysicalSize::new(990, 600));
        cpane::write(&ui, 1);
        attach(&ui, &file(1, &long, 10));
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(400));
        for (label, height) in [("Remove", 600), ("Attach files…", 1200)] {
            ui.window().set_size(slint::PhysicalSize::new(990, height));
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(400));
            let b = button(&ui, label);
            let (x, w) = (b.absolute_position().x, b.size().width);
            assert!(x >= 0.0 && x + w <= 990.0, "{label} {x}+{w}");
        }
    }
}

/// The bot pays for a reply's files, the engine keeps them for its customer.
#[test]
fn a_reply_goes_out_with_its_files() {
    use crate::actions::customers as cu;
    let (ui, _shown) = super::customers::screen();
    xf::wire_local(&ui);
    xf::enter_workspace(&ui, "w");
    let (g, x) = (ui.global::<crate::Customers>(), ui.global::<ExtFiles>());
    let customer = super::customers::chosen(&ui);
    g.invoke_open_form(2, "".into());
    assert!(xf::taking(&ui).is_none(), "a note takes none");
    g.invoke_close_form();
    g.invoke_open_form(1, "".into());
    assert!(cu::form_command(&ui).is_err(), "nothing written");
    match xf::taking(&ui).expect("a reply takes files").command("/tmp/a.png".into()) {
        Command::ExternalFileAdd { store: Book::Bots, to, .. } => assert_eq!(to, customer),
        other => panic!("{other:?}"),
    }
    let f = file(1, "a.png", 10);
    attach(&ui, &f);
    assert_eq!((attached(&ui), x.get_ready()), (vec!["a.png".to_string()], true));
    let cmd = cu::form_command(&ui).expect("files alone are enough");
    assert!(matches!(&cmd, Command::ConsulateReply { text: None, files, .. } if *files == vec![f.clone()]), "{cmd:?}");
    // the engine let go of it: it is attached again, the text stays
    g.set_form_text("here".into());
    let out = cu::sending(&ui).expect("out");
    cu::settled(&ui, &out, &cmd, Err(MoltError::Consulate(molt_core::consulate::ConsulateRefusal::FileMissing)));
    assert_eq!((g.get_form(), g.get_form_text().as_str(), x.get_gone(), x.get_ready()), (1, "here", true, false));
    attach(&ui, &f);
    let out = cu::sending(&ui).expect("out");
    cu::settled(&ui, &out, &cmd, Ok(Reply::Ack));
    g.invoke_open_form(1, "".into());
    assert_eq!(attached(&ui), Vec::<String>::new(), "the next one starts without");
}

#[test]
fn a_customers_file_is_found_again_by_its_message() {
    use super::super::customers::{customer, event, landed, reply, view};
    use crate::actions::customers as cu;
    let (ui, _shown) = super::customers::screen();
    let customer_id = super::customers::chosen(&ui);
    let mut said = event(1, 10, Some("see this"));
    said.contents[0].external.as_mut().expect("read").files = vec![seen(1, "a.png", "image/png", Some(CheckState::Rejected))];
    let mut ours = reply(1, 20, "and this");
    ours.files = vec![seen(2, "b.png", "image/png", None)];
    cu::land(&ui, &cu::ask(), landed(vec![customer(1, "Ann")], Some(view(vec![said], vec![ours]))));
    let entries = ui.global::<crate::Customers>().get_entries();
    assert_eq!(ui.global::<crate::Customers>().get_selected().as_str(), customer_id);
    let row = |n: usize| entries.row_data(n).expect("an entry").bodies.row_data(0).expect("a content").files.row_data(0).expect("a file");
    let (theirs, ours) = (row(0), row(1));
    assert_eq!((theirs.asks, theirs.unseen, theirs.release, theirs.again), (true, true, true, true));
    assert_eq!((ours.asks, ours.check.as_str(), ours.save, ours.release), (false, "", true, false));
    for (row, of, n) in [(&theirs, "e1", 1), (&ours, "r1", 2)] {
        match xf::save_command(row, std::path::Path::new("/nowhere/a.png")) {
            Ok(Command::ExternalFileSave { store: Book::Bots, id, version: None, sha256, .. }) => assert_eq!((id.as_str(), sha256), (of, sha(n))),
            other => panic!("{other:?}"),
        }
    }
    match xf::word(&theirs, true) {
        Some(Command::CheckRelease { store: Book::Bots, id, beside: None }) => assert_eq!(id, sha(901)),
        other => panic!("{other:?}"),
    }
    assert!(xf::word(&ours, true).is_none());
}

#[test]
fn switch_keeps_the_answers_files_until_discard() {
    let (ui, _shown) = request(vec![]);
    cpane::write(&ui, 1);
    attach(&ui, &file(1, "a.png", 10));
    cpane::enter_workspace(&ui, "other");
    assert!(attached(&ui).is_empty());
    cpane::enter_workspace(&ui, "w");
    assert_eq!(attached(&ui), ["a.png"]);
    ui.global::<Consulate>().invoke_close_compose();
    cpane::write(&ui, 1);
    assert!(attached(&ui).is_empty());
}

#[test]
fn review_messages_return_with_files_and_the_same_key_by_id() {
    for follow in [false, true] {
        let (ui, _shown) = request(vec![]);
        let g = ui.global::<Consulate>();
        if follow {
            g.invoke_follow_up();
        } else {
            cpane::write(&ui, 3);
        }
        g.set_compose_text("draft".into());
        g.set_compose_json("{}".into());
        attach(&ui, &file(1, "a.png", 10));
        cpane::enter_workspace(&ui, "other");
        assert_eq!(g.get_compose(), 0);
        cpane::enter_workspace(&ui, "w");
        assert_eq!(g.get_compose(), 3);
        assert!(cpane::compose_command(&ui).is_none());
        let mut list = keys(5_000_000);
        let mut other = list.keys[0].clone();
        other.key = sha(99);
        list.keys.insert(0, other);
        list.keys[1].stopped = true;
        cs::land(&ui, Views { keys: Some(list.clone()), ..Default::default() });
        assert!(cpane::compose_command(&ui).is_none());
        list.keys[1].stopped = false;
        cs::land(&ui, Views { keys: Some(list), ..Default::default() });
        assert_eq!(g.get_compose_key_fixed(), follow);
        assert_eq!(attached(&ui), ["a.png"]);
        assert!(matches!(cpane::compose_command(&ui),
            Some(Command::ConsulateSend { key, about, text: Some(text), json: Some(json), files })
            if key == KEY && about == follow.then(|| id(1)) && text == "draft" && json == "{}" && files.len() == 1));
        g.invoke_close_compose();
        cpane::enter_workspace(&ui, "other");
        cpane::enter_workspace(&ui, "w");
        assert_eq!(g.get_compose(), 0);
    }
}

#[test]
fn switch_sent_files_leave_an_edited_diplomacy_draft() {
    let mut there = dp::contact(dp::PEER, "Harbour", ContactState::Active);
    there.takes_files = true;
    let (ui, _shown) = dips::screen_with("inbox", 0, dp::facts(vec![there], vec![], vec![dp::contact_op(dp::PEER, 1, 2, "Harbour")]));
    xf::wire_local(&ui);
    xf::enter_workspace(&ui, "w");
    let g = ui.global::<Diplomacy>();
    dpane::open_form(&ui, 13, dp::PEER);
    g.set_form_text("first".into());
    attach(&ui, &file(1, "sent.png", 10));
    let sent = dpane::confirm(&ui).expect("sent");
    g.set_form_text("second".into());
    attach(&ui, &file(2, "next.png", 10));
    let facts = dpane::with(|st| st.facts.clone());
    dpane::enter_workspace(&ui, "other");
    dpane::answered(&ui, &sent, Some(Ok(Reply::Ack)));
    dpane::enter_workspace(&ui, "w");
    dpane::with(|st| st.facts = facts);
    dpane::open_form(&ui, 13, dp::PEER);
    assert_eq!(g.get_form_text(), "second");
    assert_eq!(attached(&ui), ["next.png"]);
}
