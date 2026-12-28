// SPDX-License-Identifier: GPL-3.0-or-later
//! The Customers pane's wiring: its UI-local state lives here on the UI
//! thread; every push and every answer re-renders the `Customers` global.

use std::cell::RefCell;

use molt_core::consulate::bots::{CustomerLimits, CustomerState};
use molt_core::consulate::desk::CustomerView;
use molt_core::ext_store::{Book, ExtFile};
use molt_core::{Command, MoltError, Reply};
use molt_engine::WalletHandle;
use slint::{ComponentHandle, Model, ModelRc};

use super::ext_files::{self, Draft, Target};
use super::consulate::{go_chat, now, put_cards, rest_votes};
use crate::app::Ctx;
use crate::consulate::{number, thread_key};
use crate::customers::{is_gone, name_of, others, Body, CustomersUi, Entry, Question, Row, Subject, Views, Word};
use crate::dialog::Sent;
use crate::i18n::{error_toast, Lexicon};
use crate::models::{models_eq, patch_nested, sync_rows, sync_strings};
use crate::surfaces::SurfacesBundle;
use crate::{AppWindow, CustomerBody, CustomerEntry, CustomerNote, CustomerRow, CustomerWord, Customers, Strings};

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
        g.set_more(false);
        g.set_open(0);
        close_form(ui);
        render(ui);
    }
}

/// The mirror's entry.
pub(crate) fn apply(ui: &AppWindow, b: &SurfacesBundle) {
    // the session was here first: a bundle read before it is of another republic
    if with(|st| !st.workspace.is_empty() && st.workspace != b.workspace) {
        return;
    }
    enter_workspace(ui, &b.workspace);
    with(|st| {
        st.lang = b.lang;
        st.me = b.member.clone();
        st.pending = b.surfaces.iter().find(|s| s.key == "consulate").map(|s| s.pending.clone()).unwrap_or_default();
    });
    let g = ui.global::<Customers>();
    g.set_open(i32::try_from(b.customers_open).unwrap_or(i32::MAX));
    g.set_open_line(with(|st| st.lex()).bc_open_line.replacen("{}", &b.customers_open.to_string(), 1).into());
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
        outside: r.outside,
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

fn to_word(w: Word) -> CustomerWord {
    CustomerWord { id: w.id.into(), again: w.again }
}

fn to_body(old: Option<&CustomerBody>, b: Body, ticked: Option<&String>) -> CustomerBody {
    CustomerBody {
        head: b.head.into(),
        text: b.text.into(),
        omitted: b.omitted.into(),
        files: patch_nested(old.map(|o| &o.files), b.files, PartialEq::eq),
        hidden: b.hidden,
        check: b.check.into(),
        unseen: b.unseen,
        word: to_word(b.word),
        ticked: ticked == Some(&b.digest),
        digest: b.digest.into(),
    }
}

fn body_eq(a: &CustomerBody, b: &CustomerBody) -> bool {
    models_eq(&a.files, &b.files) && *a == CustomerBody { files: a.files.clone(), ..b.clone() }
}

/// `old`: the same entry as it is on screen.
fn to_entry(old: Option<&CustomerEntry>, e: Entry, ticked: Option<&String>) -> CustomerEntry {
    let was = old.map(|o| &o.bodies);
    let bodies = e.bodies.into_iter().enumerate().map(|(i, b)| to_body(was.and_then(|w| w.row_data(i)).as_ref(), b, ticked)).collect();
    CustomerEntry {
        id: e.id.into(),
        ours: e.ours,
        open: e.open,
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
    let mut rest = false;
    with(|st| {
        let l = st.lex();
        g.set_synced(st.synced);
        g.set_busy(st.dialogs.busy());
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
        g.set_word(to_word(about.word));
        g.set_phase(match st.one.as_ref().map(|v| v.row.state) {
            Some(CustomerState::Blocked) => 1,
            Some(CustomerState::Ended) => 2,
            _ => 0,
        });
        g.set_held(st.one.as_ref().is_some_and(|v| v.row.held_until.is_some_and(|t| t > now())));
        g.set_ticked(i32::try_from(st.ticked.len()).unwrap_or(i32::MAX));
        rest = put_cards(&g.get_cards(), &st.cards(), |m| g.set_cards(m));
        let notes = about.notes.into_iter().map(|(head, text, word)| CustomerNote { head: head.into(), text: text.into(), word: to_word(word) }).collect();
        sync_rows(&g.get_notes(), notes, |m| g.set_notes(m));
        let shown = g.get_entries();
        let entries = st.one.iter().flat_map(|v| st.talk(&l, v)).enumerate();
        let entries: Vec<_> = entries.map(|(i, e)| {
            let ticked = st.ticked.get(&e.id);
            to_entry(shown.row_data(i).filter(|o| o.id == e.id.as_str()).as_ref(), e, ticked)
        }).collect();
        // an entry that stays keeps its models: the derived comparison sees that
        sync_rows(&shown, entries, |m| g.set_entries(m));
    });
    if rest {
        rest_votes(ui);
    }
    recheck(ui);
}

/// The question whether to let a text through closes once nothing asks it.
fn recheck(ui: &AppWindow) {
    let g = ui.global::<Customers>();
    if g.get_form() == RELEASE && !g.get_busy() && !with(|st| st.asks(&st.about.id)) {
        close_form(ui);
        ui.invoke_show_toast_error(ui.global::<Strings>().get_cs_changed());
    }
}

const REPLY: i32 = 1;
const RELEASE: i32 = 9;
/// Hex digits of a customer's id; a message's has 64.
const CUSTOMER_ID: usize = 16;
/// Until when a reply may be begun, and how long a hold lasts, if nobody says.
const DAYS: &str = "7";
const HOLD_HOURS: &str = "24";

/// Everything the open dialog would send.
fn draft(ui: &AppWindow) -> Vec<String> {
    let g = ui.global::<Customers>();
    let fields = [
        g.get_form_text(), g.get_form_number(), g.get_form_open(), g.get_form_bytes(), g.get_form_min(), g.get_form_hour(),
    ];
    std::iter::once(g.get_form().to_string()).chain(fields.iter().map(ToString::to_string)).chain(files(ui).into_iter().map(|f| f.sha256)).collect()
}

/// What the files of an open reply go with; `None` = the dialog takes none.
pub(crate) fn file_target(ui: &AppWindow) -> Option<Target> {
    let g = ui.global::<Customers>();
    let beside = g.get_form_text().len() as u64;
    with(|st| {
        let to = Some(st.about.customer.clone()).filter(|c| g.get_form() == REPLY && !c.is_empty())?;
        let draft = Draft { workspace: st.workspace.clone(), store: Book::Bots, to, about: String::new() };
        Some(Target { draft, limit: None, takes: true, beside })
    })
}

fn files(ui: &AppWindow) -> Vec<ExtFile> {
    file_target(ui).map(|t| ext_files::of(&t.draft)).unwrap_or_default()
}

fn close_form(ui: &AppWindow) {
    let g = ui.global::<Customers>();
    with(|st| {
        st.dialogs.close();
        st.about = Subject::default();
    });
    g.set_form(0);
    g.set_form_text("".into());
    g.set_busy(false);
    ext_files::drop_of(Book::Bots);
    ext_files::refresh(ui);
}

fn with_others(l: &Lexicon, v: Option<&CustomerView>) -> String {
    let more = v.map(|v| others(l, v, "")).filter(|o| !o.is_empty());
    std::iter::once(l.bc_reply_none.to_string()).chain(more).collect::<Vec<_>>().join("\n")
}

/// Open dialog `form` on the chosen customer; `id`: the message or the text.
pub(crate) fn open_form(ui: &AppWindow, form: i32, id: &str) {
    let g = ui.global::<Customers>();
    if g.get_form() != 0 {
        return;
    }
    let show = |v: Option<u32>| -> slint::SharedString { v.map(|v| v.to_string()).unwrap_or_default().into() };
    let ready = with(|st| {
        let Some(about) = st.subject(id) else { return false };
        let Some(row) = st.one.as_ref().map(|v| v.row.clone()) else { return false };
        let l = st.lex();
        let (title, body) = match form {
            REPLY => (l.bc_reply, if about.answers.is_empty() { with_others(&l, st.one.as_ref()) } else { l.bc_closes.replacen("{}", &about.answers.len().to_string(), 1) }),
            2 => (l.bc_note, l.bc_note_hint.into()),
            3 => (l.bc_hold, l.bc_hold_body.into()),
            4 => (l.bc_block, l.bc_block_body.into()),
            5 => (l.bc_back, String::new()),
            6 => (l.bc_end, l.bc_end_body.into()),
            7 => (l.bc_limits, String::new()),
            8 => (l.cs_discard, String::new()),
            RELEASE => (l.cs_release_title, l.cs_release_body.into()),
            10 => (l.bc_hold_off, String::new()),
            _ => return false,
        };
        g.set_form_title(if form == RELEASE { title.into() } else { format!("{title}: {}", name_of(&row)).into() });
        g.set_form_about(body.into());
        g.set_form_text(if form == 2 { st.own_note().into() } else { "".into() });
        g.set_form_number(if form == 3 { HOLD_HOURS } else { DAYS }.into());
        g.set_form_open(show(row.limits.open));
        g.set_form_bytes(show(row.limits.bytes));
        g.set_form_min(show(row.limits.per_min));
        g.set_form_hour(show(row.limits.per_hour));
        st.about = about;
        st.dialogs.open();
        true
    });
    if ready {
        g.set_form_bad(false);
        g.set_form(form);
        ext_files::refresh(ui);
        render(ui);
    }
}

/// The open dialog as a command; `Err`: a field is no number.
pub(crate) fn form_command(ui: &AppWindow) -> Result<Command, ()> {
    let g = ui.global::<Customers>();
    let times = |by: u32| number(&g.get_form_number())?.filter(|n| *n > 0).and_then(|n| n.checked_mul(by)).ok_or(());
    let about = with(|st| st.about.clone());
    let customer = about.customer;
    let state = |state| Command::ConsulateCustomerSet { customer: customer.clone(), state: Some(state), limits: None };
    Ok(match g.get_form() {
        REPLY => {
            let (text, files) = (Some(g.get_form_text().to_string()).filter(|t| !t.trim().is_empty()), files(ui));
            if text.is_none() && files.is_empty() {
                return Err(());
            }
            Command::ConsulateReply { customer, closes: about.answers, text, files, valid_secs: Some(times(86_400)?) }
        }
        2 => Command::ConsulateNote { customer, text: g.get_form_text().to_string() },
        3 => Command::ConsulateHold { customer, secs: times(3_600)? },
        4 => state(CustomerState::Blocked),
        5 => state(CustomerState::Active),
        6 => state(CustomerState::Ended),
        7 => {
            let limits = CustomerLimits {
                open: number(&g.get_form_open())?,
                bytes: number(&g.get_form_bytes())?,
                per_min: number(&g.get_form_min())?,
                per_hour: number(&g.get_form_hour())?,
            };
            Command::ConsulateCustomerSet { customer, state: None, limits: Some(limits) }
        }
        8 => Command::ConsulateDiscard { request: about.id },
        RELEASE => {
            let (id, beside) = crate::diplomacy::meant(&about.id);
            Command::CheckRelease { store: Book::Bots, id, beside }
        }
        10 => Command::ConsulateHold { customer, secs: 0 },
        _ => return Err(()),
    })
}

/// What is on its way: from which republic and which opening.
pub(crate) struct Out {
    workspace: String,
    sent: Sent,
    /// Whose files went along.
    files: Option<Draft>,
}

/// `None` while the last one from here is still out.
pub(crate) fn sending(ui: &AppWindow) -> Option<Out> {
    let (draft, files) = (draft(ui), file_target(ui).map(|t| t.draft));
    let out = with(|st| Some(Out { files, workspace: st.workspace.clone(), sent: st.dialogs.send(draft)? }));
    render(ui);
    out
}

/// The engine's word: accepted closes the dialog that asked, unless it was
/// written in since; a refusal keeps it.
pub(crate) fn settled(ui: &AppWindow, out: &Out, cmd: &Command, res: Result<Reply, MoltError>) {
    let draft = draft(ui);
    let (own, here) = with(|st| (st.dialogs.answered(&out.sent, &draft), st.workspace == out.workspace));
    if !here {
        return;
    }
    if let Err(e) = res {
        if let Some(d) = &out.files {
            ext_files::refused(ui, d, &e);
        }
        render(ui);
        ui.invoke_show_toast_error(error_toast(ui, &e));
        return;
    }
    if own {
        close_form(ui);
    }
    if matches!(cmd, Command::ConsulateReply { .. }) {
        with(|st| st.ticked.clear());
    }
    let l = with(|st| st.lex());
    ui.invoke_show_toast(match cmd {
        Command::ConsulateNote { .. } => l.bc_saved.into(),
        Command::ConsulateHold { secs: 0, .. } => l.bc_hold_over.into(),
        Command::ConsulateHold { .. } => l.bc_held.into(),
        Command::CheckRelease { .. } => l.cs_released.into(),
        Command::CheckAgain { .. } => l.cs_asked_again.into(),
        _ => ui.global::<Strings>().get_toast_proposed(),
    });
    render(ui);
    ui.global::<Customers>().invoke_refresh();
}

fn send(cx: &Ctx, ui: &AppWindow, cmd: Command) {
    let Some(out) = sending(ui) else { return };
    let (w, weak) = (cx.wallet.at(&out.workspace), cx.reply_target());
    cx.rt.spawn(async move {
        let res = w.execute(cmd.clone()).await;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                settled(&ui, &out, &cmd, res);
            }
        });
    });
}

/// Show customer `id`, or the one who wrote message `id`.
fn show(ui: &AppWindow, id: &str) {
    ui.invoke_select_view("consulate".into(), "customers".into());
    select(ui, id);
}

/// A vote's card was clicked. Whether it leads to a customer; the id of a
/// message may be a request's as well, so the engine is asked.
pub(crate) fn open_card(ui: &AppWindow, id: &str) -> bool {
    if id.len() == CUSTOMER_ID {
        show(ui, id);
        return true;
    }
    let bots = ui.get_surfaces().iter().any(|s| s.key == "consulate" && s.views.iter().any(|v| v.key == "customers"));
    if bots {
        ui.global::<Customers>().invoke_find(id.into());
    }
    false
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
        ui.global::<Customers>().set_more(false);
    }
    render(ui);
    ui.global::<Customers>().invoke_refresh();
}

fn tick(ui: &AppWindow, event: &str, digest: &str) {
    with(|st| st.tick(event, digest));
    render(ui);
}

fn discuss(ui: &AppWindow, event: &str) {
    let name = with(|st| st.one.as_ref().map(|v| name_of(&v.row)));
    if let Some(name) = name {
        go_chat(ui, &thread_key(event), Some(name));
        with(|st| st.talking = true);
    }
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
    g.on_close_form(on(|ui| {
        close_form(ui);
        render(ui);
    }));
    let weak = ui.as_weak();
    g.on_open_form(move |form, id| {
        if let Some(ui) = weak.upgrade() {
            open_form(&ui, form, &id);
        }
    });
    let weak = ui.as_weak();
    g.on_tick(move |event, digest| {
        if let Some(ui) = weak.upgrade() {
            tick(&ui, &event, &digest);
        }
    });
    let weak = ui.as_weak();
    g.on_discuss(move |event| {
        if let Some(ui) = weak.upgrade() {
            discuss(&ui, &event);
        }
    });
    let weak = ui.as_weak();
    g.on_discuss_card(move |id| {
        if let Some(ui) = weak.upgrade() {
            go_chat(&ui, &format!("patch:{id}"), None);
            with(|st| st.talking = true);
        }
    });
    g.on_reset(on(reset));
    g.on_go(on(|ui| ui.invoke_select_view("consulate".into(), "customers".into())));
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
    let g = ui.global::<Customers>();
    let cx = ctx.clone();
    g.on_confirm_form(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        let g = ui.global::<Customers>();
        recheck(&ui);
        if g.get_form() == 0 {
            return;
        }
        match form_command(&ui) {
            Ok(cmd) => send(&cx, &ui, cmd),
            Err(()) => g.set_form_bad(true),
        }
    });
    let cx = ctx.clone();
    g.on_check_again(move |id| {
        let Some(ui) = cx.weak.upgrade().filter(|_| with(|st| st.asks(&id))) else { return };
        let (id, beside) = crate::diplomacy::meant(&id);
        send(&cx, &ui, Command::CheckAgain { store: Book::Bots, id, beside });
    });
    let cx = ctx.clone();
    g.on_find(move |id| {
        let (workspace, id) = (with(|st| st.workspace.clone()), id.to_string());
        let (w, weak) = (cx.wallet.at(&workspace), cx.reply_target());
        cx.rt.spawn(async move {
            let Ok(Reply::ConsulateCustomer(v)) = w.execute(Command::ConsulateCustomer { customer: id }).await else { return };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade().filter(|_| with(|st| st.workspace == workspace)) {
                    show(&ui, &v.row.customer);
                }
            });
        });
    });
    let cx = ctx.clone();
    ui.global::<Customers>().on_refresh(move || {
        let (a, w, to) = (ask(), cx.wallet.clone(), cx.reply_target());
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
