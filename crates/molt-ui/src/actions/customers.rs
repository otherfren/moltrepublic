// SPDX-License-Identifier: GPL-3.0-or-later
//! The Customers pane's wiring: its UI-local state lives here on the UI
//! thread; every push and every answer re-renders the `Customers` global.

use std::cell::RefCell;

use molt_core::{Command, Reply};
use molt_engine::WalletHandle;
use slint::{ComponentHandle, Model, ModelRc};

use super::consulate::now;
use crate::app::Ctx;
use crate::consulate::is_gone;
use crate::customers::{conversation, Body, CustomersUi, Entry, Question, Row, Views};
use crate::models::{models_eq, patch_nested, sync_rows, sync_strings};
use crate::surfaces::SurfacesBundle;
use crate::{AppWindow, CustomerBody, CustomerEntry, CustomerNote, CustomerRow, Customers};

thread_local! {
    static STATE: RefCell<CustomersUi> = RefCell::new(CustomersUi::default());
}

/// Run `f` on the pane's state.
pub(crate) fn with<R>(f: impl FnOnce(&mut CustomersUi) -> R) -> R {
    STATE.with_borrow_mut(f)
}

/// What a refresh asks for.
pub(crate) struct Ask {
    gen: u64,
    workspace: String,
    question: Question,
    selected: String,
}

/// Nothing of another republic stays on screen.
pub(crate) fn enter_workspace(ui: &AppWindow, workspace: &str) {
    if with(|st| st.enter(workspace)) {
        let g = ui.global::<Customers>();
        g.set_search("".into());
        g.set_bot_index(0);
        g.set_list_y(0.0);
        g.set_talk_y(0.0);
        render(ui);
    }
}

/// The mirror's entry.
pub(crate) fn apply(ui: &AppWindow, b: &SurfacesBundle) {
    // the session was here first: a bundle read before it is of another republic
    if with(|st| !st.workspace.is_empty() && st.workspace != b.workspace) {
        return;
    }
    with(|st| st.lang = b.lang);
    enter_workspace(ui, &b.workspace);
    render(ui);
    if ui.get_selected_surface() == "consulate" && ui.get_selected_view() == "customers" {
        ui.global::<Customers>().invoke_refresh();
    }
}

fn to_row(r: Row) -> CustomerRow {
    CustomerRow {
        id: r.id.into(),
        name: r.name.into(),
        under: r.under.into(),
        state: r.state.into(),
        tone: r.tone,
        open: r.open.into(),
        at: r.at.into(),
        unseen: r.unseen,
    }
}

fn texts(old: Option<&ModelRc<slint::SharedString>>, new: Vec<String>) -> ModelRc<slint::SharedString> {
    patch_nested(old, new.into_iter().map(Into::into).collect(), PartialEq::eq)
}

fn to_body(old: Option<&CustomerBody>, b: Body) -> CustomerBody {
    CustomerBody {
        head: b.head.into(),
        text: b.text.into(),
        omitted: b.omitted.into(),
        files: texts(old.map(|o| &o.files), b.files),
        hidden: b.hidden,
        check: b.check.into(),
        unseen: b.unseen,
    }
}

fn body_eq(a: &CustomerBody, b: &CustomerBody) -> bool {
    models_eq(&a.files, &b.files) && *a == CustomerBody { files: a.files.clone(), ..b.clone() }
}

/// `old`: the same entry as it is on screen.
fn to_entry(old: Option<&CustomerEntry>, e: Entry) -> CustomerEntry {
    let was = old.map(|o| &o.bodies);
    let bodies = e.bodies.into_iter().enumerate().map(|(i, b)| to_body(was.and_then(|w| w.row_data(i)).as_ref(), b)).collect();
    CustomerEntry {
        id: e.id.into(),
        ours: e.ours,
        head: e.head.into(),
        state: e.state.into(),
        tone: e.tone,
        notes: texts(old.map(|o| &o.notes), e.notes),
        bodies: patch_nested(was, bodies, body_eq),
    }
}

/// Re-render the global from the state.
pub(crate) fn render(ui: &AppWindow) {
    let g = ui.global::<Customers>();
    with(|st| {
        let l = st.lex();
        g.set_empty(st.empty() as i32);
        g.set_stale(st.list_failed && st.list.is_some());
        sync_rows(&g.get_rows(), st.rows(now()).into_iter().map(to_row).collect(), |m| g.set_rows(m));
        g.set_page(i32::try_from(st.shown_page() + 1).unwrap_or(1));
        g.set_pages(i32::try_from(st.pages()).unwrap_or(1));
        let (names, ids) = st.bot_filter();
        sync_strings(&g.get_bot_names(), &names, |m| g.set_bot_names(m));
        g.set_bot_index(ids.iter().position(|id| *id == st.question.bot).and_then(|i| i32::try_from(i).ok()).unwrap_or(0));

        g.set_selected(st.selected.as_str().into());
        g.set_present(st.one.is_some());
        g.set_gone(st.gone);
        g.set_item_failed(st.one_failed);
        let head = st.one.as_ref().map(|v| (to_row(st.row(&l, &v.row, now())), st.about(&l, v)));
        let (row, about) = head.unwrap_or_default();
        g.set_item(row);
        g.set_home(about.home.into());
        g.set_check(about.check.into());
        let notes = about.notes.into_iter().map(|(head, text)| CustomerNote { head: head.into(), text: text.into() }).collect();
        sync_rows(&g.get_notes(), notes, |m| g.set_notes(m));
        let shown = g.get_entries();
        let entries = st.one.iter().flat_map(|v| conversation(&l, v)).enumerate();
        let entries: Vec<_> = entries.map(|(i, e)| to_entry(shown.row_data(i).filter(|o| o.id == e.id.as_str()).as_ref(), e)).collect();
        // an entry that stays keeps its models: the derived comparison sees that
        sync_rows(&shown, entries, |m| g.set_entries(m));
    });
}

/// The next refresh's question.
pub(crate) fn ask() -> Ask {
    with(|st| {
        st.asked += 1;
        Ask { gen: st.asked, workspace: st.workspace.clone(), question: st.question.clone(), selected: st.selected.clone() }
    })
}

/// Take a refresh's answer and render it.
pub(crate) fn land(ui: &AppWindow, a: &Ask, v: Views) {
    if with(|st| st.workspace == a.workspace && st.land(a.gen, &a.question, &a.selected, v)) {
        render(ui);
    }
}

async fn read(w: &WalletHandle, a: &Ask) -> Views {
    let mut out = Views::default();
    if let Ok(Reply::ConsulateBots(v)) = w.execute(Command::ConsulateBots).await {
        out.bots = Some(*v);
    }
    let (mut rows, mut after) = (Vec::new(), None);
    out.list = loop {
        let page = Command::ConsulateCustomers { bot: a.question.bot.clone(), after, search: a.question.search.clone() };
        let Ok(Reply::ConsulateCustomers(v)) = w.execute(page).await else { break None };
        out.synced = v.synced;
        rows.extend(v.rows);
        after = v.next;
        if after.is_none() {
            break Some(rows);
        }
    };
    if !a.selected.is_empty() {
        out.one = match w.execute(Command::ConsulateCustomer { customer: a.selected.clone() }).await {
            Ok(Reply::ConsulateCustomer(v)) => Some(Ok(*v)),
            Err(e) if is_gone(&e) => Some(Err(())),
            _ => None,
        };
    }
    out
}

/// The search or the bot changed.
fn asked(ui: &AppWindow) {
    let g = ui.global::<Customers>();
    with(|st| {
        let (_, ids) = st.bot_filter();
        let bot = usize::try_from(g.get_bot_index()).ok().and_then(|i| ids.get(i)).cloned().flatten();
        st.want(Question { bot, search: g.get_search().to_string() });
    });
    g.set_list_y(0.0);
    render(ui);
    g.invoke_refresh();
}

fn reset(ui: &AppWindow) {
    let g = ui.global::<Customers>();
    g.set_search("".into());
    g.set_bot_index(0);
    asked(ui);
}

fn select(ui: &AppWindow, id: &str) {
    if with(|st| st.select(id)) {
        ui.global::<Customers>().set_talk_y(0.0);
    }
    render(ui);
    ui.global::<Customers>().invoke_refresh();
}

fn turn(ui: &AppWindow, by: i32) {
    let by = isize::try_from(by).unwrap_or(0);
    with(|st| st.page = st.shown_page().saturating_add_signed(by).min(st.pages() - 1));
    ui.global::<Customers>().set_list_y(0.0);
    render(ui);
}

/// The callbacks that stay in the window.
pub(crate) fn wire_local(ui: &AppWindow) {
    let g = ui.global::<Customers>();
    let weak = ui.as_weak();
    let on = move |f: fn(&AppWindow)| {
        let weak = weak.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&ui);
            }
        }
    };
    g.on_asked(on(asked));
    g.on_reset(on(reset));
    let weak = ui.as_weak();
    g.on_select(move |id| {
        if let Some(ui) = weak.upgrade() {
            select(&ui, &id);
        }
    });
    let weak = ui.as_weak();
    g.on_turn(move |by| {
        if let Some(ui) = weak.upgrade() {
            turn(&ui, by);
        }
    });
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    wire_local(ui);
    let cx = ctx.clone();
    ui.global::<Customers>().on_refresh(move || {
        let (a, w, to) = (ask(), cx.wallet.clone(), cx.weak.clone());
        let w = w.at(&a.workspace);
        cx.rt.spawn(async move {
            let v = read(&w, &a).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = to.upgrade() {
                    land(&ui, &a, v);
                }
            });
        });
    });
}
