// SPDX-License-Identifier: GPL-3.0-or-later
//! The wiring of the `ExtFiles` global: files that go with what a dialog
//! writes, and the preview, saving and release of one on screen.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use molt_core::ext_store::{clean_file_name, files_bytes, Book, ExtFile, FILES_BYTES_MAX, FILES_MAX};
use molt_core::{Command, MoltError, Reply};
use slint::ComponentHandle;

use crate::app::Ctx;
use crate::consulate::one_line;
use crate::ext_files::{marked, picture, size, sum_line, FileKey, IMAGE_CAP, TEXT_CAP};
use crate::i18n::{error_toast, Lexicon};
use crate::images::DecodedImage;
use crate::{AppWindow, ExtAttached, ExtFileRow, ExtFiles};

/// How long the engine keeps a file for the draft that names it.
const KEPT: Duration = Duration::from_secs(3_600);

/// What the files of the open dialog go with.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Draft {
    pub(crate) workspace: String,
    pub(crate) store: Book,
    /// The API key, partner or customer: the engine keeps a file for this one
    /// alone.
    pub(crate) to: String,
    pub(crate) about: String,
}

/// The open dialog's draft, and what its recipient takes.
pub(crate) struct Target {
    pub(crate) draft: Draft,
    pub(crate) limit: Option<u64>,
    pub(crate) takes: bool,
    /// Bytes of text and JSON written.
    pub(crate) beside: u64,
}

struct Kept {
    file: ExtFile,
    at: Instant,
    gone: bool,
}

impl Kept {
    fn is_gone(&self) -> bool {
        self.gone || self.at.elapsed() >= KEPT
    }
}

#[derive(Default)]
struct State {
    workspace: String,
    lang: i32,
    kept: BTreeMap<Draft, Vec<Kept>>,
    draft: Option<Draft>,
    /// Counts the drafts that came on screen: a file taken in for another one
    /// is dropped.
    opening: u64,
    coming: usize,
    /// The row a question is about.
    asked: Option<ExtFileRow>,
    /// Counts the previews: a late one is dropped.
    view: u64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(f)
}

fn lex() -> Lexicon {
    Lexicon::of(with(|st| st.lang))
}

/// The session is in `workspace`: no file of another republic stays on screen.
pub(crate) fn enter_workspace(ui: &AppWindow, workspace: &str) {
    if with(|st| std::mem::replace(&mut st.workspace, workspace.to_string()) != workspace) {
        close_ask(ui);
        close_view(ui);
        refresh(ui);
    }
}

fn target(ui: &AppWindow) -> Option<Target> {
    super::consulate::file_target(ui).or_else(|| super::diplomacy::file_target(ui)).or_else(|| super::customers::file_target(ui))
}

/// Shows the files of the draft that is on screen now.
pub(crate) fn refresh(ui: &AppWindow) {
    let (g, t) = (ui.global::<ExtFiles>(), target(ui));
    with(|st| {
        st.lang = ui.get_lang_index();
        let l = Lexicon::of(st.lang);
        let draft = t.as_ref().map(|t| t.draft.clone());
        if st.draft != draft {
            (st.draft, st.coming) = (draft, 0);
            st.opening += 1;
        }
        let none = Vec::new();
        let kept = st.draft.as_ref().and_then(|d| st.kept.get(d)).unwrap_or(&none);
        let rows: Vec<_> = kept
            .iter()
            .map(|k| ExtAttached {
                key: k.file.sha256.as_str().into(),
                name: one_line(&k.file.name.0).into(),
                info: if k.is_gone() { l.xf_expired.to_string() } else { size(k.file.size) }.into(),
                gone: k.is_gone(),
            })
            .collect();
        let files: Vec<ExtFile> = kept.iter().map(|k| k.file.clone()).collect();
        let limit = t.as_ref().and_then(|t| t.limit);
        let sum = files_bytes(&files).saturating_add(t.as_ref().map_or(0, |t| t.beside));
        g.set_over(sum > limit.unwrap_or(FILES_BYTES_MAX).min(FILES_BYTES_MAX));
        g.set_gone(kept.iter().any(Kept::is_gone));
        g.set_full(kept.len() + st.coming >= FILES_MAX);
        g.set_sum(if files.is_empty() { String::new() } else { sum_line(&l, &files, limit) }.into());
        g.set_no_files(t.as_ref().is_some_and(|t| !t.takes));
        g.set_coming(st.coming > 0);
        g.set_addressed(t.is_some());
        crate::models::sync_rows(&g.get_attached(), rows, |m| g.set_attached(m));
    });
}

/// The files a draft goes out with.
pub(crate) fn of(draft: &Draft) -> Vec<ExtFile> {
    with(|st| st.kept.get(draft).into_iter().flatten().map(|k| k.file.clone()).collect())
}

/// `files` went out from `draft`; one attached since stays.
pub(crate) fn gone_out(ui: &AppWindow, draft: &Draft, files: &[ExtFile]) {
    with(|st| {
        if let Some(kept) = st.kept.get_mut(draft) {
            kept.retain(|k| !files.contains(&k.file));
        }
    });
    refresh(ui);
}

/// A different republic may still have an answer with files attached.
pub(super) fn drop_consulate(workspace: &str) {
    with(|st| st.kept.retain(|d, _| d.store != Book::Consulate || d.workspace != workspace));
}

/// The files of `store`'s dialog do not outlive it.
pub(crate) fn drop_of(store: Book) {
    with(|st| st.kept.retain(|d, _| d.store != store));
}

/// The engine no longer has the files of `draft`: they are attached again, what
/// was written stays.
pub(crate) fn refused(ui: &AppWindow, draft: &Draft, e: &MoltError) {
    use molt_core::{consulate::ConsulateRefusal as C, diplomacy::DiplomacyRefusal as D};
    if matches!(e, MoltError::Consulate(C::FileMissing) | MoltError::Diplomacy(D::FileMissing)) {
        with(|st| st.kept.get_mut(draft).into_iter().flatten().for_each(|k| k.gone = true));
        refresh(ui);
    }
}

/// What a file is taken in for: `None` = no dialog takes one.
pub(crate) struct Taking {
    opening: u64,
    pub(crate) draft: Draft,
}

impl Taking {
    pub(crate) fn command(&self, path: String) -> Command {
        Command::ExternalFileAdd { store: self.draft.store, to: self.draft.to.clone(), path, name: None, mime: None }
    }
}

pub(crate) fn taking(ui: &AppWindow) -> Option<Taking> {
    let g = ui.global::<ExtFiles>();
    if g.get_full() || g.get_no_files() {
        return None;
    }
    with(|st| Some(Taking { opening: st.opening, draft: st.draft.clone()? }))
}

/// `n` files were chosen; how many of them there is a place for.
pub(crate) fn coming(ui: &AppWindow, t: &Taking, n: usize) -> usize {
    let n = with(|st| {
        if st.opening != t.opening {
            return 0;
        }
        let here = st.kept.get(&t.draft).map_or(0, Vec::len) + st.coming;
        let n = n.min(FILES_MAX.saturating_sub(here));
        st.coming += n;
        n
    });
    refresh(ui);
    n
}

/// One of them is in, or was refused.
pub(crate) fn taken(ui: &AppWindow, t: &Taking, res: Result<Reply, MoltError>) {
    let here = with(|st| {
        if st.opening != t.opening {
            return false;
        }
        st.coming = st.coming.saturating_sub(1);
        if let Ok(Reply::ExternalFile { file }) = &res {
            let kept = st.kept.entry(t.draft.clone()).or_default();
            kept.retain(|k| k.file.sha256 != file.sha256);
            kept.push(Kept { file: file.clone(), at: Instant::now(), gone: false });
        }
        true
    });
    if !here {
        return;
    }
    if let Err(e) = res {
        ui.invoke_show_toast_error(error_toast(ui, &e));
    }
    refresh(ui);
}

fn detach(ui: &AppWindow, sha256: &str) {
    with(|st| {
        if let Some(kept) = st.draft.as_ref().and_then(|d| st.kept.get_mut(d)) {
            kept.retain(|k| k.file.sha256 != sha256);
        }
    });
    refresh(ui);
}

fn ask(ui: &AppWindow, what: i32, row: ExtFileRow) {
    let g = ui.global::<ExtFiles>();
    let l = lex();
    g.set_ask_title(format!("{}: {}", if what == 1 { l.xf_preview } else { l.xf_release }.trim_end_matches('…'), row.name).into());
    g.set_ask_body(if what == 1 { l.xf_ask_body.replacen("{}", &row.check, 1) } else { l.xf_release_body.to_string() }.into());
    with(|st| st.asked = Some(row));
    g.set_ask(what);
}

pub(crate) fn close_ask(ui: &AppWindow) {
    with(|st| st.asked = None);
    ui.global::<ExtFiles>().set_ask(0);
}

pub(crate) fn close_view(ui: &AppWindow) {
    with(|st| st.view += 1);
    let g = ui.global::<ExtFiles>();
    g.set_view(0);
    g.set_view_image(slint::Image::default());
    g.set_view_text("".into());
    g.set_view_name("".into());
    g.set_view_marks(false);
}

/// What was read for a preview; decoded off the window's thread.
pub(crate) enum Seen {
    Image(DecodedImage),
    Text(String, bool),
    Nothing,
}

pub(crate) fn look(kind: i32, bytes: &[u8]) -> Seen {
    match kind {
        1 => picture(bytes).map_or(Seen::Nothing, Seen::Image),
        2 => {
            let (text, marks) = marked(bytes);
            Seen::Text(text, marks)
        }
        _ => Seen::Nothing,
    }
}

/// A preview on its way.
pub(crate) struct Viewing {
    view: u64,
    pub(crate) kind: i32,
    pub(crate) workspace: String,
    pub(crate) cmd: Command,
}

/// Opens the preview of `row`, empty until its bytes are here.
pub(crate) fn viewing(ui: &AppWindow, row: &ExtFileRow) -> Option<Viewing> {
    let key = FileKey::of(&row.key)?;
    if row.kind == 0 {
        return None;
    }
    close_view(ui);
    let g = ui.global::<ExtFiles>();
    g.set_view_name(row.name.clone());
    g.set_view(1);
    let cap = if row.kind == 1 { IMAGE_CAP } else { TEXT_CAP };
    let cmd = Command::ReadExternalFile { store: key.store, id: key.id, version: key.version, sha256: key.sha256, cap };
    Some(with(|st| Viewing { view: st.view, kind: row.kind, workspace: st.workspace.clone(), cmd }))
}

pub(crate) fn seen(ui: &AppWindow, v: &Viewing, seen: Seen) {
    if with(|st| st.view != v.view || st.workspace != v.workspace) {
        return;
    }
    let g = ui.global::<ExtFiles>();
    match seen {
        Seen::Image(i) => {
            g.set_view_image(i.into_image());
            g.set_view(2);
        }
        Seen::Text(text, marks) => {
            g.set_view_text(text.into());
            g.set_view_marks(marks);
            g.set_view(3);
        }
        Seen::Nothing => g.set_view(4),
    }
}

fn preview(cx: &Ctx, ui: &AppWindow, row: &ExtFileRow) {
    let Some(v) = viewing(ui, row) else { return };
    let (w, weak) = (cx.wallet.at(&v.workspace), cx.reply_target());
    cx.rt.spawn(async move {
        let got = match w.execute(v.cmd.clone()).await {
            Ok(Reply::UploadBytes { bytes }) => {
                let kind = v.kind;
                tokio::task::spawn_blocking(move || look(kind, &bytes)).await.unwrap_or(Seen::Nothing)
            }
            _ => Seen::Nothing,
        };
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                seen(&ui, &v, got);
            }
        });
    });
}

/// The word on a file's check, as a command.
pub(crate) fn word(row: &ExtFileRow, release: bool) -> Option<Command> {
    let key = FileKey::of(&row.key)?;
    let (store, id) = (key.store, key.check_id?);
    Some(if release { Command::CheckRelease { store, id, beside: None } } else { Command::CheckAgain { store, id, beside: None } })
}

/// The toast names no file: agents read toasts.
fn say(cx: &Ctx, workspace: String, cmd: Command, done: &'static str) {
    let (w, weak) = (cx.wallet.at(&workspace), cx.reply_target());
    cx.rt.spawn(async move {
        let res = w.execute(cmd).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade().filter(|_| with(|st| st.workspace == workspace)) else { return };
            match res {
                Ok(_) => ui.invoke_show_toast(done.into()),
                Err(MoltError::BadPayload(_)) => ui.invoke_show_toast_error(lex().xf_failed.into()),
                Err(e) => ui.invoke_show_toast_error(error_toast(&ui, &e)),
            }
            ui.global::<crate::Consulate>().invoke_refresh();
            ui.global::<crate::Diplomacy>().invoke_refresh();
            ui.global::<crate::Customers>().invoke_refresh();
        });
    });
}

/// The name the save dialog offers.
pub(crate) fn offered(name: &str) -> String {
    clean_file_name(name)
}

/// Where a file may go: nothing there is replaced.
pub(crate) fn save_command(row: &ExtFileRow, dest: &std::path::Path) -> Result<Command, &'static str> {
    let key = FileKey::of(&row.key).ok_or(lex().xf_failed)?;
    if std::fs::symlink_metadata(dest).is_ok() {
        return Err(lex().xf_exists);
    }
    let dest = Some(dest.display().to_string());
    Ok(Command::ExternalFileSave { store: key.store, id: key.id, version: key.version, sha256: key.sha256, dest })
}

fn save(cx: &Ctx, row: ExtFileRow) {
    let cx = cx.clone();
    let workspace = with(|st| st.workspace.clone());
    cx.rt.clone().spawn(async move {
        let picker = rfd::AsyncFileDialog::new().set_file_name(offered(&row.name));
        let Some(dest) = picker.save_file().await else { return };
        let _ = slint::invoke_from_event_loop(move || match save_command(&row, dest.path()) {
            Ok(cmd) => say(&cx, workspace, cmd, lex().xf_saved),
            Err(why) => {
                if let Some(ui) = cx.weak.upgrade() {
                    ui.invoke_show_toast_error(why.into());
                }
            }
        });
    });
}

fn attach(cx: &Ctx, ui: &AppWindow) {
    let Some(t) = taking(ui) else { return };
    let cx = cx.clone();
    cx.rt.clone().spawn(async move {
        let Some(files) = rfd::AsyncFileDialog::new().pick_files().await else { return };
        let paths: Vec<String> = files.iter().map(|f| f.path().display().to_string()).collect();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = cx.weak.upgrade() else { return };
            let n = coming(&ui, &t, paths.len());
            let (w, weak) = (cx.wallet.at(&t.draft.workspace), cx.reply_target());
            let t = std::sync::Arc::new(t);
            cx.rt.spawn(async move {
                for path in paths.into_iter().take(n) {
                    let res = w.execute(t.command(path)).await;
                    let (weak, t) = (weak.clone(), t.clone());
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            taken(&ui, &t, res);
                        }
                    });
                }
            });
        });
    });
}

/// The callbacks that stay in the window.
pub(crate) fn wire_local(ui: &AppWindow) {
    let g = ui.global::<ExtFiles>();
    let on = |f: fn(&AppWindow)| {
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&ui);
            }
        }
    };
    g.on_retarget(on(refresh));
    g.on_close_ask(on(close_ask));
    g.on_close_view(on(close_view));
    let weak = ui.as_weak();
    g.on_detach(move |sha| {
        if let Some(ui) = weak.upgrade() {
            detach(&ui, &sha);
        }
    });
    let weak = ui.as_weak();
    g.on_ask_release(move |row| {
        if let Some(ui) = weak.upgrade() {
            ask(&ui, 2, row);
        }
    });
    let weak = ui.as_weak();
    g.on_ask_preview(move |row| {
        if let Some(ui) = weak.upgrade() {
            ask(&ui, 1, row);
        }
    });
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    wire_local(ui);
    let g = ui.global::<ExtFiles>();
    let cx = ctx.clone();
    g.on_attach(move || {
        if let Some(ui) = cx.weak.upgrade() {
            attach(&cx, &ui);
        }
    });
    let cx = ctx.clone();
    g.on_preview(move |row| {
        if let Some(ui) = cx.weak.upgrade() {
            preview(&cx, &ui, &row);
        }
    });
    let cx = ctx.clone();
    g.on_save(move |row| save(&cx, row));
    let cx = ctx.clone();
    g.on_again(move |row| {
        if let Some(cmd) = word(&row, false) {
            say(&cx, with(|st| st.workspace.clone()), cmd, lex().cs_asked_again);
        }
    });
    let cx = ctx.clone();
    g.on_confirm_ask(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        let what = ui.global::<ExtFiles>().get_ask();
        let Some(row) = with(|st| st.asked.take()) else { return };
        close_ask(&ui);
        if what == 1 {
            preview(&cx, &ui, &row);
        } else if let Some(cmd) = word(&row, true) {
            say(&cx, with(|st| st.workspace.clone()), cmd, lex().cs_released);
        }
    });
}
