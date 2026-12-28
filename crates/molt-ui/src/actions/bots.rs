// SPDX-License-Identifier: GPL-3.0-or-later
//! The Bots pane's wiring: its UI-local state lives here on the UI thread;
//! every push and every answer re-renders the `Bots` global.

use std::cell::RefCell;

use molt_core::consulate::bots::{BotState, CustomerLimits, Machine};
use molt_core::{Command, MoltError, Reply};
use slint::{ComponentHandle, Model};

use crate::app::Ctx;
use crate::bots::{BotsUi, Code, Row, Views, OFFERED, PROVIDERS, TEAMS};
use crate::consulate::number;
use crate::customers::fill;
use crate::dialog::Sent;
use crate::i18n::error_toast;
use crate::models::{patch_nested, sync_rows, sync_strings};
use crate::surfaces::SurfacesBundle;
use crate::{AppWindow, BotImport, BotInvite, BotRow, Bots, Consulate, Strings};

const CREATE: i32 = 1;
const RENAME: i32 = 2;
const BRIDGE: i32 = 3;
const PAUSE: i32 = 4;
const RESUME: i32 = 5;
const END: i32 = 6;
const INVITE: i32 = 7;
const INVITE_END: i32 = 8;
const ADD: i32 = 9;
const PEOPLE: i32 = 10;
const IMPORT: i32 = 11;
/// How long an invitation lets somebody in, if nobody says.
const DAYS: &str = "7";
/// Suggested for a bridge's key: a message with its files.
const FILES_BYTES: &str = "5000000";

thread_local! {
    static STATE: RefCell<BotsUi> = RefCell::new(BotsUi::default());
}

/// Run `f` on the pane's state.
pub(crate) fn with<R>(f: impl FnOnce(&mut BotsUi) -> R) -> R {
    STATE.with_borrow_mut(f)
}

/// Nothing of another republic stays on screen.
pub(crate) fn enter_workspace(ui: &AppWindow, workspace: &str) {
    if with(|st| st.enter(workspace)) {
        ui.global::<Bots>().set_list_y(0.0);
        ui.global::<Bots>().set_more("".into());
        close_form(ui);
    }
}

/// The mirror's entry.
pub(crate) fn apply(ui: &AppWindow, b: &SurfacesBundle) {
    // the session was here first: a bundle read before it is of another republic
    if with(|st| !st.workspace.is_empty() && st.workspace != b.workspace) {
        return;
    }
    enter_workspace(ui, &b.workspace);
    with(|st| st.lang = b.lang);
    render(ui);
    if ui.get_selected_surface() == "consulate" && ui.get_selected_view() == "bots" {
        ui.global::<Bots>().invoke_refresh();
    }
}

fn to_row(old: Option<&BotRow>, r: Row) -> BotRow {
    let invites = r.invites.into_iter().map(|i| BotInvite { id: i.id.into(), line: i.line.into(), to_reveal: i.to_reveal }).collect();
    let imports = r.imports.into_iter().map(|i| BotImport { id: i.id.into(), line: i.line.into(), addresses: i.addresses.into(), warns: i.warns }).collect();
    BotRow {
        id: r.id.into(),
        name: r.name.into(),
        under: r.under.into(),
        state: r.state.into(),
        tone: r.tone,
        phase: r.phase,
        bridge: r.bridge.into(),
        contact: r.contact.into(),
        files: r.files.into(),
        raise: r.raise.into(),
        lacks: r.lacks.into(),
        invites: patch_nested(old.map(|o| &o.invites), invites, PartialEq::eq),
        imports: patch_nested(old.map(|o| &o.imports), imports, PartialEq::eq),
        mail: r.mail,
        team: r.team,
    }
}

/// Re-render the global from the state.
pub(crate) fn render(ui: &AppWindow) {
    let g = ui.global::<Bots>();
    with(|st| {
        g.set_synced(st.bots.as_ref().is_some_and(|b| b.synced));
        g.set_busy(st.dialogs.busy());
        g.set_revealing(st.revealing.is_some());
        g.set_empty(match &st.bots {
            None if st.failed => 2,
            None => 1,
            Some(b) if !b.bots.is_empty() => 0,
            Some(b) if !b.synced => 3,
            Some(_) => 5,
        });
        g.set_stale(st.failed && st.bots.is_some());
        let shown = g.get_rows();
        let rows: Vec<_> = st.rows().into_iter().enumerate().map(|(i, r)| to_row(shown.row_data(i).filter(|o| o.id == r.id.as_str()).as_ref(), r)).collect();
        sync_rows(&shown, rows, |m| g.set_rows(m));
        let code = st.code();
        g.set_code(code.map(|c| c.code.0.as_str()).unwrap_or_default().into());
        g.set_code_bot(code.map(|c| c.bot.as_str()).unwrap_or_default().into());
        g.set_code_link(code.is_some_and(|c| c.telegram));
    });
}

/// The next refresh's question.
pub(crate) fn ask() -> (u64, String) {
    with(|st| {
        st.asked += 1;
        (st.asked, st.workspace.clone())
    })
}

/// Take a refresh's answer and render it.
pub(crate) fn land(ui: &AppWindow, (gen, workspace): &(u64, String), v: Views) {
    if with(|st| st.workspace == *workspace && st.land(*gen, v)) {
        render(ui);
    }
}

/// Everything the open dialog would send.
fn draft(g: &Bots<'_>) -> Vec<String> {
    let mut out = vec![g.get_form().to_string(), g.get_form_provider().to_string(), g.get_form_key().to_string(), g.get_form_second().to_string()];
    let fields = [
        g.get_form_name(), g.get_form_account(), g.get_form_pk(), g.get_form_days(), g.get_form_open(), g.get_form_bytes(), g.get_form_min(),
        g.get_form_hour(), g.get_form_addresses(), g.get_form_tenant(), g.get_form_path(),
    ];
    out.extend(fields.iter().map(ToString::to_string));
    out
}

fn close_form(ui: &AppWindow) {
    with(|st| {
        st.dialogs.close();
        st.about.clear();
    });
    let g = ui.global::<Bots>();
    g.set_form(0);
    for clear in [Bots::set_form_name, Bots::set_form_account, Bots::set_form_pk, Bots::set_form_addresses, Bots::set_form_tenant, Bots::set_form_path] {
        clear(&g, "".into());
    }
    render(ui);
}

/// Open dialog `form` on bot `id`, or on an invitation.
pub(crate) fn open_form(ui: &AppWindow, form: i32, id: &str) {
    let g = ui.global::<Bots>();
    if g.get_form() != 0 {
        return;
    }
    let ready = with(|st| {
        let l = st.lex();
        let bot = st.bot(id).cloned();
        let name = bot.as_ref().map(|b| b.name.clone()).unwrap_or_default();
        let (title, body) = match form {
            CREATE => (l.bo_new, String::new()),
            RENAME => (l.bo_rename, String::new()),
            BRIDGE => (l.bo_bridge, l.bo_bridge_body.into()),
            PAUSE => (l.bo_pause, l.bo_pause_body.into()),
            RESUME => (l.bo_resume, String::new()),
            END => (l.bo_end, l.bo_end_body.into()),
            INVITE => (l.bo_invite, l.bo_invite_body.into()),
            INVITE_END => (l.bo_invite_end, String::new()),
            ADD => (l.bo_add, l.bo_add_body.into()),
            PEOPLE => (l.bo_people, l.bo_people_body.into()),
            IMPORT => (l.bo_import, l.bo_import_body.into()),
            _ => return false,
        };
        if bot.is_none() && !matches!(form, CREATE | INVITE_END) {
            return false;
        }
        g.set_form_title(if name.is_empty() { title.into() } else { format!("{title}: {name}").into() });
        g.set_form_about(body.into());
        let old = bot.as_ref().filter(|_| form == PEOPLE).map(|b| b.too_old_for_lists.join(", ")).filter(|o| !o.is_empty());
        g.set_form_warning(old.map(|o| fill(l.bo_too_old, &o)).unwrap_or_default().into());
        g.set_form_name(name.into());
        let (mut names, mut ids) = st.key_choice();
        if form == CREATE {
            names.insert(0, l.bo_later.into());
            ids.insert(0, String::new());
        }
        let machine = bot.and_then(|b| b.machine);
        let at = machine.as_ref().and_then(|m| ids.iter().position(|k| *k == m.key)).unwrap_or(0);
        g.set_form_key(i32::try_from(at).unwrap_or(0));
        g.set_form_pk(machine.map(|m| m.pk).unwrap_or_default().into());
        st.key_ids = ids;
        sync_strings(&g.get_form_keys(), &names, |m| g.set_form_keys(m));
        st.about = id.to_string();
        st.dialogs.open();
        true
    });
    if !ready {
        return;
    }
    g.set_form_provider(0);
    let offered: Vec<_> = PROVIDERS.iter().take(OFFERED).map(|p| p.1.to_string()).collect();
    sync_strings(&g.get_form_providers(), &offered, |m| g.set_form_providers(m));
    g.set_form_second(false);
    g.set_form_days(DAYS.into());
    for clear in [Bots::set_form_open, Bots::set_form_bytes, Bots::set_form_min, Bots::set_form_hour] {
        clear(&g, "".into());
    }
    g.set_form_bad(false);
    g.set_form(form);
    render(ui);
}

/// The open dialog as a command; `Err`: a field is no number.
pub(crate) fn form_command(g: &Bots<'_>) -> Result<Command, ()> {
    let (bot, key) = with(|st| {
        let key = usize::try_from(g.get_form_key()).ok().and_then(|i| st.key_ids.get(i)).cloned();
        (st.about.clone(), key.filter(|k| !k.is_empty()))
    });
    let machine = key.map(|key| Machine { key, pk: g.get_form_pk().trim().to_string() });
    let edit = |name, state, machine| Command::ConsulateBotEdit { bot: bot.clone(), name, state, machine };
    Ok(match g.get_form() {
        CREATE => {
            let provider = usize::try_from(g.get_form_provider()).ok().and_then(|i| PROVIDERS.get(i)).ok_or(())?.0;
            let (mut account, name) = (g.get_form_account().trim().to_string(), g.get_form_name().to_string());
            if provider == TEAMS {
                account = format!("{}/{account}", g.get_form_tenant().trim()).to_ascii_lowercase();
            }
            Command::ConsulateBotCreate { provider: provider.into(), account, name, machine }
        }
        RENAME => edit(Some(g.get_form_name().to_string()), None, None),
        BRIDGE => edit(None, None, Some(machine.ok_or(())?)),
        PAUSE => edit(None, Some(BotState::Paused), None),
        RESUME => edit(None, Some(BotState::On), None),
        END => edit(None, Some(BotState::Ended), None),
        INVITE => {
            let days = number(&g.get_form_days())?.filter(|n| *n > 0).and_then(|n| n.checked_mul(86_400)).ok_or(())?;
            let limits = CustomerLimits {
                open: number(&g.get_form_open())?,
                bytes: number(&g.get_form_bytes())?,
                per_min: number(&g.get_form_min())?,
                per_hour: number(&g.get_form_hour())?,
            };
            Command::ConsulateInviteCreate { bot, valid_secs: Some(days), second_vote: g.get_form_second(), limits }
        }
        INVITE_END => Command::ConsulateInviteEnd { invite: bot },
        ADD => {
            let text = g.get_form_addresses();
            let addresses = text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')).filter(|a| !a.is_empty());
            Command::ConsulateCustomersAdd { bot, addresses: addresses.map(Into::into).collect(), people: Vec::new() }
        }
        // the engine names a wrong line by its number: none is left out here
        PEOPLE => Command::ConsulateCustomersAdd { bot, addresses: Vec::new(), people: g.get_form_addresses().lines().map(Into::into).collect() },
        IMPORT => Command::ConsulateCustomersImport { bot, path: g.get_form_path().trim().to_string() },
        _ => return Err(()),
    })
}

/// What is on its way: from which republic and which opening.
pub(crate) struct Out {
    workspace: String,
    sent: Sent,
}

/// `None` while the last one from here is still out.
pub(crate) fn sending(ui: &AppWindow) -> Option<Out> {
    let draft = draft(&ui.global::<Bots>());
    let out = with(|st| Some(Out { workspace: st.workspace.clone(), sent: st.dialogs.send(draft)? }));
    render(ui);
    out
}

/// The engine's word: accepted closes the dialog that asked, unless it was
/// written in since; a refusal keeps it.
pub(crate) fn settled(ui: &AppWindow, out: &Out, res: Result<Reply, MoltError>) {
    let draft = draft(&ui.global::<Bots>());
    let (own, here) = with(|st| (st.dialogs.answered(&out.sent, &draft), st.workspace == out.workspace));
    if !here {
        return;
    }
    match res {
        Ok(_) => {
            if own {
                close_form(ui);
            }
            ui.invoke_show_toast(ui.global::<Strings>().get_toast_proposed());
        }
        Err(e) => ui.invoke_show_toast_error(error_toast(ui, &e)),
    }
    render(ui);
}

/// Whether the code of `invite` may be asked for now: one at a time, and not
/// while one waits to be copied. The republic.
pub(crate) fn revealing(invite: &str) -> Option<String> {
    with(|st| {
        if st.revealing.is_some() || st.code().is_some() {
            return None;
        }
        st.revealing = Some(invite.to_string());
        Some(st.workspace.clone())
    })
}

/// The one-time code of `workspace`. It is kept until the member closes its
/// dialog, in its own republic.
pub(crate) fn show_code(ui: &AppWindow, workspace: &str, res: Result<Reply, MoltError>) {
    let here = with(|st| {
        let here = st.workspace == workspace;
        if here {
            st.revealing = None;
        }
        here
    });
    match res {
        Ok(Reply::ConsulateInvite { bot, secret }) => {
            with(|st| {
                let of = if here { st.bot(&bot).cloned() } else { None };
                let (name, telegram) = of.map_or((bot, false), |b| (b.name, b.provider == PROVIDERS[0].0));
                st.codes.push(Code { workspace: workspace.to_string(), bot: name, telegram, code: secret });
            });
            if !here {
                ui.invoke_show_toast(ui.global::<Strings>().get_cs_secret_waits());
            }
        }
        Err(e) if here => ui.invoke_show_toast_error(error_toast(ui, &e)),
        _ => {}
    }
    render(ui);
}

fn close_code(ui: &AppWindow) {
    with(|st| {
        if let Some(at) = st.codes.iter().position(|c| c.workspace == st.workspace) {
            st.codes.remove(at);
        }
    });
    render(ui);
}

/// A key of its own for a bridge, with room for files.
fn new_key(ui: &AppWindow) {
    super::consulate::open_form(ui, 1, "");
    let g = ui.global::<Consulate>();
    if g.get_form() == 1 {
        g.set_form_desc(with(|st| st.lex()).bo_key_desc.into());
        g.set_form_bytes(FILES_BYTES.into());
    }
}

/// The limits of `key`, with room for files suggested.
fn raise(ui: &AppWindow, key: &str) {
    // the other pane may not have read the keys yet
    let keys = with(|st| st.keys.clone());
    super::consulate::with(|c| c.keys = keys);
    super::consulate::open_form(ui, 2, key);
    let g = ui.global::<Consulate>();
    if g.get_form() == 2 && g.get_form_key() == key {
        g.set_form_bytes(FILES_BYTES.into());
    }
}

/// The callbacks that stay in the window.
pub(crate) fn wire_local(ui: &AppWindow) {
    let g = ui.global::<Bots>();
    let weak = ui.as_weak();
    let on = move |f: fn(&AppWindow)| {
        let weak = weak.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&ui);
            }
        }
    };
    g.on_close_form(on(close_form));
    g.on_close_code(on(close_code));
    g.on_new_key(on(new_key));
    let weak = ui.as_weak();
    g.on_raise(move |key| {
        if let Some(ui) = weak.upgrade() {
            raise(&ui, &key);
        }
    });
    let weak = ui.as_weak();
    g.on_open_form(move |form, id| {
        if let Some(ui) = weak.upgrade() {
            open_form(&ui, form, &id);
        }
    });
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    wire_local(ui);
    let g = ui.global::<Bots>();
    let cx = ctx.clone();
    g.on_refresh(move || {
        let asked = ask();
        let (w, weak) = (cx.wallet.at(&asked.1), cx.reply_target());
        cx.rt.spawn(async move {
            let mut v = Views::default();
            if let Ok(Reply::ConsulateBots(b)) = w.execute(Command::ConsulateBots).await {
                v.bots = Some(*b);
            }
            if let Ok(Reply::ConsulateKeys(k)) = w.execute(Command::ConsulateKeys).await {
                v.keys = Some(*k);
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    land(&ui, &asked, v);
                }
            });
        });
    });
    let cx = ctx.clone();
    g.on_confirm_form(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        let Ok(cmd) = form_command(&ui.global::<Bots>()) else {
            ui.global::<Bots>().set_form_bad(true);
            return;
        };
        let Some(out) = sending(&ui) else { return };
        let (w, weak) = (cx.wallet.at(&out.workspace), cx.reply_target());
        cx.rt.spawn(async move {
            let res = w.execute(cmd).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    settled(&ui, &out, res);
                    ui.global::<Bots>().invoke_refresh();
                }
            });
        });
    });
    let cx = ctx.clone();
    g.on_pick_list(move || {
        let weak = cx.weak.clone();
        let Some(seq) = weak.upgrade().map(|ui| ui.get_pick_seq()) else { return };
        cx.rt.spawn(async move {
            let Some(file) = rfd::AsyncFileDialog::new().add_filter("JSON", &["json"]).pick_file().await else { return };
            let path = file.path().display().to_string();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(g) = crate::app::picked_for(&weak, seq).as_ref().map(|ui| ui.global::<Bots>()).filter(|g| g.get_form() == IMPORT) {
                    g.set_form_path(path.into());
                }
            });
        });
    });
    let cx = ctx.clone();
    g.on_reveal(move |invite| {
        let (Some(ui), Some(workspace)) = (cx.weak.upgrade(), revealing(&invite)) else { return };
        render(&ui);
        let (w, weak) = (cx.wallet.at(&workspace), cx.reply_target());
        cx.rt.spawn(async move {
            let res = w.execute(Command::ConsulateInviteReveal { invite: invite.to_string() }).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.unless_reopened() {
                    show_code(&ui, &workspace, res);
                    ui.global::<Bots>().invoke_refresh();
                }
            });
        });
    });
}
