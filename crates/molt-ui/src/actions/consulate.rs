// SPDX-License-Identifier: GPL-3.0-or-later
//! The Consulate pane's wiring: its UI-local state lives here on the UI
//! thread; every push and every answer re-renders the `Consulate` global.

use std::cell::RefCell;

use molt_core::consulate::view::ListQuery;
use molt_core::consulate::{KeyLimits, Limits, ModeValue};
use molt_core::ext_store::{Book, Role};
use molt_core::{Command, MoltError, Reply};
use molt_engine::WalletHandle;
use slint::{ComponentHandle, Model};

use crate::app::Ctx;
use crate::consulate::{
    asks_member, Empty, dao_limits, is_gone, key_name, key_row, mode_index, number, range, row, short, sort_of, thread_key, tile_of, way_of,
    ConsulateUi, Failed, Views,
};
use crate::i18n::error_toast;
use crate::models::{proposal_row_eq, sync_model, sync_rows, sync_strings};
use crate::surfaces::{to_proposal_row, SurfacesBundle};
use crate::{AppWindow, Consulate, Strings};

const HOUR: u32 = 3_600;
/// The second click of a pair must not reach the vote that moved up.
const VOTES_REST: std::time::Duration = std::time::Duration::from_millis(500);

thread_local! {
    static STATE: RefCell<ConsulateUi> = RefCell::new(ConsulateUi::default());
}

/// Run `f` on the pane's state.
pub(crate) fn with<R>(f: impl FnOnce(&mut ConsulateUi) -> R) -> R {
    STATE.with_borrow_mut(f)
}

/// What a refresh asks for.
pub(crate) struct Ask {
    gen: u64,
    workspace: String,
    query: ListQuery,
    selected: String,
}

/// The mirror's entry: the switch, the open cards and who can be reached.
pub(crate) fn apply(ui: &AppWindow, b: &SurfacesBundle) {
    let g = ui.global::<Consulate>();
    let mode = b.org_stats.consulate_mode;
    g.set_offered(molt_core::chain::CONSULATE_READY);
    let entered = with(|st| {
        st.lang = b.lang;
        let entered = st.enter(&b.workspace);
        st.mode = mode;
        st.threshold = b.org_stats.threshold;
        st.reachable = b.members.iter().filter(|m| m.name == b.member || m.state == 0).count();
        st.pending = b.surfaces.iter().find(|s| s.key == "consulate").map(|s| s.pending.clone()).unwrap_or_default();
        entered
    });
    if entered {
        reset(ui);
    }
    render(ui);
    if mode.is_some_and(|m| m != ModeValue::Off) && ui.get_selected_surface() == "consulate" {
        g.invoke_refresh();
    }
}

/// Another republic: nothing typed or filtered here belongs to it. A secret
/// on screen stays - it cannot be shown again.
fn reset(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    g.set_search("".into());
    g.set_filter(0);
    g.set_way(0);
    g.set_my_vote(false);
    g.set_sort("received".into());
    g.set_ascending(false);
    g.set_list_y(0.0);
    g.set_detail_y(0.0);
    g.set_preview(false);
    g.set_channel("".into());
    g.set_busy(false);
    close_compose(&g);
    g.set_form(0);
    g.set_release_ask("".into());
}

/// Re-render the global from the state.
pub(crate) fn render(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    let mut rest = false;
    with(|st| {
        let l = st.lex();
        g.set_mode(mode_index(st.mode));
        let empty = st.empty();
        g.set_empty(empty as i32);
        g.set_listed(st.list.is_some());
        g.set_keyed(st.keys.is_some());
        g.set_stale(st.stale());
        g.set_item_failed(st.failed.item && st.item.is_none());
        g.set_keys_failed(st.failed.keys);
        g.set_send_note(st.send_note().into());
        g.set_act_note(st.act_note().into());
        g.set_synced(st.synced());
        g.set_unreachable(st.reachable < st.threshold);
        let tiles = st.list.as_ref().map(|v| v.tiles).unwrap_or_default();
        let n = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
        g.set_waiting(n(tiles.waiting));
        g.set_discussion(n(tiles.discussion));
        g.set_done(n(tiles.done));
        g.set_discarded(n(tiles.discarded));
        let shown = st.list.iter().filter(|_| empty == Empty::No);
        let rows = shown.flat_map(|v| &v.rows).map(|r| row(&l, r, st.threshold)).collect();
        sync_rows(&g.get_rows(), rows, |m| g.set_rows(m));
        g.set_page(st.list.as_ref().map_or(1, |v| n(v.page).saturating_add(1)));
        g.set_pages(st.list.as_ref().map_or(1, |v| n(v.pages)));
        g.set_range(st.list.as_ref().map(|v| range(&l, v)).unwrap_or_default().into());
        let (names, _, at) = st.key_filter();
        sync_strings(&g.get_key_names(), &names, |m| g.set_key_names(m));
        g.set_key_index(i32::try_from(at).unwrap_or(0));

        g.set_selected(st.selected.as_str().into());
        g.set_present(st.item.is_some());
        g.set_gone(st.gone);
        g.set_left(st.left().into());
        g.set_item(st.item.as_ref().map(|i| row(&l, &i.row, st.threshold)).unwrap_or_default());
        g.set_open(st.may_decide());
        g.set_via(st.via().into());
        g.set_about(st.refers().into());
        let (text, json) = st.body();
        g.set_text(text.into());
        g.set_json(json.into());
        g.set_hidden_chars(st.body_hides());
        g.set_release(st.release().into());
        let v = st.shown();
        g.set_version_line(v.line.into());
        g.set_version_by(v.by.into());
        g.set_version_state(v.state.into());
        g.set_version_text(v.text.into());
        g.set_version_json(v.json.into());
        g.set_version_hidden_chars(v.hidden);
        g.set_version_loading(v.loading);
        g.set_version_prev(v.older);
        g.set_version_next(v.newer);
        let cards: Vec<_> = st.cards().iter().map(to_proposal_row).collect();
        let by_hand = std::mem::take(&mut st.by_hand);
        if replaced(&g.get_cards(), &cards, |c| c.id) {
            rest = !by_hand && g.get_cards().row_count() > 0;
            g.set_cards(slint::ModelRc::new(slint::VecModel::from(cards)));
        } else {
            sync_model(&g.get_cards(), cards, proposal_row_eq, |m| g.set_cards(m));
        }
        let (sees, text, json) = st.sees();
        g.set_sees(sees.into());
        g.set_sees_text(text.into());
        g.set_sees_json(json.into());
        g.set_sees_hidden_chars(st.sees_hides());

        let keys: Vec<_> = st.keys.iter().flat_map(|k| &k.keys).map(|k| key_row(&l, k)).collect();
        if replaced(&g.get_keys(), &keys, |k| k.id.clone()) {
            g.set_keys(slint::ModelRc::new(slint::VecModel::from(keys)));
        } else {
            sync_rows(&g.get_keys(), keys, |m| g.set_keys(m));
        }
        let revoked = st.keys.as_ref().map_or(0, |k| k.revoked.len());
        g.set_revoked(if revoked == 0 { "".into() } else { l.cs_revoked_n.replacen("{}", &revoked.to_string(), 1).into() });
        g.set_dao_limits(st.keys.as_ref().map(|k| dao_limits(&l, k)).unwrap_or_default().into());
        // the open dialog keeps the choice it was opened with
        if g.get_compose() == 0 {
            let known: Vec<_> = st.keys.iter().flat_map(|k| &k.keys).filter(|k| !k.stopped).collect();
            st.send_ids = known.iter().map(|k| k.key.clone()).collect();
            let names: Vec<String> = known.iter().map(|k| format!("{} · {}", k.key.get(..4).unwrap_or(&k.key), key_name(k))).collect();
            sync_strings(&g.get_send_keys(), &names, |m| g.set_send_keys(m));
        }
    });
    if rest {
        rest_votes(ui);
    }
    let asked = g.get_release_ask();
    if !asked.is_empty() && undecided().as_deref() != Some(asked.as_str()) {
        g.set_release_ask("".into());
        ui.invoke_show_toast_error(ui.global::<Strings>().get_cs_changed());
    }
}

/// Whether other things stand in the model than before. Patched in place, a
/// button pressed on one of them would be released on another.
fn replaced<T: 'static, K: PartialEq>(old: &slint::ModelRc<T>, new: &[T], id: impl Fn(&T) -> K) -> bool {
    old.row_count() != new.len() || old.iter().zip(new).any(|(a, b)| id(&a) != id(b))
}

fn rest_votes(ui: &AppWindow) {
    thread_local!(static REST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    let this = REST.get().wrapping_add(1);
    REST.set(this);
    ui.global::<Consulate>().set_votes_rest(true);
    let weak = ui.as_weak();
    slint::Timer::single_shot(VOTES_REST, move || {
        if let Some(ui) = weak.upgrade().filter(|_| REST.get() == this) {
            ui.global::<Consulate>().set_votes_rest(false);
        }
    });
}

/// The next refresh's question, from the filter as it stands on screen.
pub(crate) fn ask() -> Ask {
    with(|st| {
        st.asked += 1;
        Ask { gen: st.asked, workspace: st.workspace.clone(), query: st.query.clone(), selected: st.selected.clone() }
    })
}

/// Take a refresh's answer and render it.
pub(crate) fn land(ui: &AppWindow, a: &Ask, v: Views) {
    if with(|st| st.workspace == a.workspace && st.land(a.gen, &a.query, &a.selected, v)) {
        render(ui);
    }
}

async fn read(w: &WalletHandle, a: &Ask) -> Views {
    let list = match w.execute(Command::ConsulateList { query: a.query.clone() }).await {
        Ok(Reply::ConsulateList(v)) => Some(*v),
        _ => None,
    };
    let mut failed = Failed { list: list.is_none(), ..Failed::default() };
    let item = if a.selected.is_empty() {
        None
    } else {
        match w.execute(Command::ConsulateRead { id: a.selected.clone() }).await {
            Ok(Reply::ConsulateItem(v)) => Some(Ok(*v)),
            Err(e) if is_gone(&e) => Some(Err(())),
            _ => {
                failed.item = true;
                None
            }
        }
    };
    let keys = match w.execute(Command::ConsulateKeys).await {
        Ok(Reply::ConsulateKeys(v)) => Some(*v),
        _ => None,
    };
    failed.keys = keys.is_none();
    Views { list, item, keys, failed }
}

/// The filter row changed: the first page of the new question.
pub(crate) fn asked(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    with(|st| {
        let (_, ids, _) = st.key_filter();
        let key = usize::try_from(g.get_key_index()).ok().and_then(|i| ids.get(i)).filter(|k| !k.is_empty()).cloned();
        st.query = ListQuery {
            filter: tile_of(g.get_filter()),
            key,
            my_vote: g.get_my_vote(),
            pick: None,
            direction: way_of(g.get_way()),
            search: g.get_search().to_string(),
            sort: sort_of(&g.get_sort()),
            ascending: g.get_ascending(),
            page: 0,
            page_size: 0,
        };
    });
    g.set_list_y(0.0);
    render(ui);
    g.invoke_refresh();
}

/// Everything again, in the order it was sorted.
pub(crate) fn reset_filters(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    g.set_search("".into());
    g.set_filter(0);
    g.set_key_index(0);
    g.set_way(0);
    g.set_my_vote(false);
    asked(ui);
}

/// Ask again after a read that failed.
fn retry(ui: &AppWindow) {
    with(|st| st.failed = Failed::default());
    render(ui);
    ui.global::<Consulate>().invoke_refresh();
}

/// Turn the page by `by`.
pub(crate) fn turn(ui: &AppWindow, by: i32) {
    let moved = with(|st| {
        // from the page on screen: the engine clamps one past the end
        let (at, last) = st.list.as_ref().map_or((0, 0), |v| (v.page, v.pages.saturating_sub(1)));
        let to = at.saturating_add_signed(by).min(last);
        std::mem::replace(&mut st.query.page, to) != to
    });
    if moved {
        let g = ui.global::<Consulate>();
        g.set_list_y(0.0);
        g.invoke_refresh();
    }
}

pub(crate) fn select(ui: &AppWindow, id: &str) {
    let changed = with(|st| {
        let changed = st.selected != id;
        st.select(id);
        st.by_hand = changed;
        changed
    });
    if !changed {
        return;
    }
    let g = ui.global::<Consulate>();
    g.set_detail_y(0.0);
    g.set_preview(false);
    render(ui);
    g.invoke_refresh();
}

/// Open the chat on `channel`; it offers the way back.
fn go_chat(ui: &AppWindow, channel: &str, label: Option<String>) {
    ui.global::<Consulate>().set_channel(channel.into());
    ui.invoke_select_view("chat".into(), "today".into());
    ui.invoke_select_channel(channel.into());
    if let Some(label) = label {
        ui.set_selected_channel_label(label.into());
    }
}

/// Back to the list as it was left.
pub(crate) fn back(ui: &AppWindow) {
    ui.global::<Consulate>().set_channel("".into());
    ui.invoke_select_view("consulate".into(), "requests".into());
}

fn close_compose(g: &Consulate<'_>) {
    g.set_compose(0);
    g.set_compose_text("".into());
    g.set_compose_json("".into());
    g.set_compose_about("".into());
    g.set_compose_key_fixed(false);
}

/// Open the writing dialog: 1 answer, 2 approach, 3 message, 4 discard.
pub(crate) fn write(ui: &AppWindow, kind: i32) {
    let g = ui.global::<Consulate>();
    let s = ui.global::<Strings>();
    if g.get_compose() != 0 {
        return;
    }
    let id = with(|st| {
        st.about = if kind == 3 { String::new() } else { st.selected.clone() };
        st.about.clone()
    });
    if kind != 3 && id.is_empty() {
        return;
    }
    close_compose(&g);
    g.set_compose_title(match kind {
        1 => s.get_cs_propose_answer(),
        2 => s.get_cs_propose_approach(),
        4 => s.get_cs_discard(),
        _ => s.get_cs_new_message(),
    });
    g.set_compose_about(if kind == 3 { "".into() } else { short(&id).into() });
    g.set_compose_key(0);
    g.set_compose(kind);
}

/// A message that refers to the selected request, under its key.
pub(crate) fn follow_up(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    let found = with(|st| {
        let row = &st.item.as_ref()?.row;
        let at = st.send_ids.iter().position(|k| *k == row.key)?;
        Some((row.id.clone(), at))
    });
    let Some((id, at)) = found else {
        let gone = MoltError::Consulate(molt_core::consulate::ConsulateRefusal::KeyStopped);
        ui.invoke_show_toast_error(error_toast(ui, &gone));
        return;
    };
    write(ui, 3);
    g.set_compose_title(ui.global::<Strings>().get_cs_follow_up());
    g.set_compose_about(short(&id).into());
    g.set_compose_key(i32::try_from(at).unwrap_or(0));
    g.set_compose_key_fixed(true);
    with(|st| st.about = id);
}

/// The writing dialog as a command.
pub(crate) fn compose_command(g: &Consulate<'_>) -> Option<Command> {
    let part = |t: slint::SharedString| (!t.trim().is_empty()).then(|| t.to_string());
    let (text, json) = (part(g.get_compose_text()), part(g.get_compose_json()));
    let written = text.is_some() || json.is_some();
    with(|st| {
        let request = st.about.clone();
        match g.get_compose() {
            1 | 2 if written && !request.is_empty() => {
                let role = if g.get_compose() == 1 { Role::Answer } else { Role::Approach };
                Some(Command::ConsulateAnswer { request, role, text, json })
            }
            3 if written => {
                let key = st.send_ids.get(usize::try_from(g.get_compose_key()).ok()?)?.clone();
                Some(Command::ConsulateSend { key, about: (!request.is_empty()).then_some(request), text, json })
            }
            4 if !request.is_empty() => Some(Command::ConsulateDiscard { request }),
            _ => None,
        }
    })
}

/// Fill a key or limits dialog and open it.
pub(crate) fn open_form(ui: &AppWindow, form: i32, key: &str) {
    let g = ui.global::<Consulate>();
    let show = |v: Option<u32>| -> slint::SharedString { v.map(|v| v.to_string()).unwrap_or_default().into() };
    let ready = with(|st| {
        let found = st.keys.as_ref().and_then(|v| v.keys.iter().find(|k| k.key == key));
        if matches!(form, 2..=4) && found.is_none() {
            return false;
        }
        let limits = match (form, st.keys.as_ref()) {
            (5, None) => return false,
            (5, Some(v)) => {
                let l = &v.settings.limits;
                KeyLimits {
                    open: Some(l.open),
                    bytes: Some(l.bytes),
                    per_min: Some(l.per_min),
                    per_hour: Some(l.per_hour),
                    polls_per_min: Some(l.polls_per_min),
                }
            }
            _ => found.map(|k| k.limits).unwrap_or_default(),
        };
        g.set_form_desc(found.map(|k| k.desc.as_str()).unwrap_or_default().into());
        g.set_form_name(found.map(|k| format!("{} · {}", k.key.get(..4).unwrap_or(&k.key), key_name(k))).unwrap_or_default().into());
        g.set_form_open(show(limits.open));
        g.set_form_bytes(show(limits.bytes));
        g.set_form_min(show(limits.per_min));
        g.set_form_hour(show(limits.per_hour));
        g.set_form_polls(show(limits.polls_per_min));
        let secs = match (form, st.keys.as_ref()) {
            (5, Some(v)) => v.settings.retention_secs,
            _ => molt_core::consulate::OVERLAP_DEFAULT_SECS,
        };
        g.set_form_hours(show(Some(secs / HOUR)));
        true
    });
    if ready {
        g.set_form_key(key.into());
        g.set_form_bad(false);
        g.set_form(form);
    }
}

/// The key or limits dialog as a command; `Err` = a field is no number.
pub(crate) fn form_command(g: &Consulate<'_>) -> Result<Command, ()> {
    let key = g.get_form_key().to_string();
    let limits = || -> Result<KeyLimits, ()> {
        Ok(KeyLimits {
            open: number(&g.get_form_open())?,
            bytes: number(&g.get_form_bytes())?,
            per_min: number(&g.get_form_min())?,
            per_hour: number(&g.get_form_hour())?,
            polls_per_min: number(&g.get_form_polls())?,
        })
    };
    let hours = || number(&g.get_form_hours())?.and_then(|h| h.checked_mul(HOUR)).ok_or(());
    let desc = g.get_form_desc().to_string();
    Ok(match g.get_form() {
        1 => Command::ConsulateKeyCreate { desc, limits: limits()? },
        2 => Command::ConsulateKeyEdit { key, desc: Some(desc), limits: Some(limits()?) },
        3 => Command::ConsulateKeyRenew { key, overlap_secs: Some(hours()?) },
        4 => Command::ConsulateKeyRevoke { key },
        5 => {
            let l = limits()?;
            let all = Limits {
                open: l.open.ok_or(())?,
                bytes: l.bytes.ok_or(())?,
                per_min: l.per_min.ok_or(())?,
                per_hour: l.per_hour.ok_or(())?,
                polls_per_min: l.polls_per_min.ok_or(())?,
            };
            // a stored value that is no whole hour stays unless it was edited
            let hours = hours()?;
            let was = with(|st| st.keys.as_ref().map(|v| v.settings.retention_secs));
            Command::ConsulateSettings { limits: Some(all), retention_secs: (was.map(|w| w / HOUR) != Some(hours / HOUR)).then_some(hours) }
        }
        6 => Command::ConsulateMode { value: ModeValue::Off },
        _ => return Err(()),
    })
}

/// The engine's word on a dialog of `workspace`: accepted closes it, a
/// refusal keeps what was typed.
pub(crate) fn settled(ui: &AppWindow, workspace: &str, sent: (i32, i32), res: Result<Reply, MoltError>) {
    let g = ui.global::<Consulate>();
    if with(|st| st.workspace != workspace) {
        return;
    }
    g.set_busy(false);
    match res {
        Ok(_) => {
            // only the dialog that asked, not one opened since
            if (g.get_compose(), g.get_form()) == sent {
                close_compose(&g);
                g.set_form(0);
            }
            ui.invoke_show_toast(ui.global::<Strings>().get_toast_proposed());
            render(ui);
        }
        Err(e) => ui.invoke_show_toast_error(error_toast(ui, &e)),
    }
}

/// The one-time key; what is no key changes nothing.
pub(crate) fn show_secret(ui: &AppWindow, reply: Reply) {
    let Reply::ConsulateKey { key, secret } = reply else { return };
    let g = ui.global::<Consulate>();
    let name = with(|st| st.keys.as_ref().and_then(|v| v.keys.iter().find(|k| k.key == key).map(key_name)));
    g.set_form_name(format!("{} · {}", key.get(..4).unwrap_or(&key), name.unwrap_or_default()).into());
    g.set_secret(secret.0.as_str().into());
}

/// Send a dialog's command; one at a time.
fn send(cx: &Ctx, ui: &AppWindow, cmd: Command) {
    let g = ui.global::<Consulate>();
    if g.get_busy() {
        return;
    }
    g.set_busy(true);
    let sent = (g.get_compose(), g.get_form());
    let (w, weak, workspace) = (cx.wallet.clone(), cx.weak.clone(), with(|st| st.workspace.clone()));
    cx.rt.spawn(async move {
        let res = w.execute(cmd).await;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                settled(&ui, &workspace, sent, res);
            }
        });
    });
}

/// The selected request, if a member's word on its check is asked for.
fn undecided() -> Option<String> {
    with(|st| {
        let row = &st.item.as_ref()?.row;
        asks_member(row).then(|| row.id.clone())
    })
}

/// The member's word on the selected text. Reached by hand alone: no
/// `ui_action` verb leads here (`docs_archive/security/mcp-security.md`).
fn on_check(cx: &Ctx, ui: &AppWindow, cmd: Command, done: fn(&Strings<'_>) -> slint::SharedString) {
    let g = ui.global::<Consulate>();
    if g.get_busy() {
        return;
    }
    g.set_busy(true);
    let (w, weak, workspace) = (cx.wallet.clone(), cx.weak.clone(), with(|st| st.workspace.clone()));
    cx.rt.spawn(async move {
        let res = w.execute(cmd).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if with(|st| st.workspace != workspace) {
                return;
            }
            let g = ui.global::<Consulate>();
            g.set_busy(false);
            match res {
                Ok(_) => {
                    g.set_release_ask("".into());
                    ui.invoke_show_toast(done(&ui.global::<Strings>()));
                    g.invoke_refresh();
                }
                Err(e) => ui.invoke_show_toast_error(error_toast(&ui, &e)),
            }
        });
    });
}

/// The callbacks that stay in the window.
pub(crate) fn wire_local(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    fn on(ui: &AppWindow, f: impl Fn(&AppWindow) + 'static) -> impl Fn() + 'static {
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&ui);
            }
        }
    }
    g.on_asked(on(ui, asked));
    g.on_reset(on(ui, reset_filters));
    g.on_retry(on(ui, retry));
    g.on_manage_keys(on(ui, |ui| ui.invoke_select_view("consulate".into(), "keys".into())));
    g.on_back(on(ui, back));
    g.on_follow_up(on(ui, follow_up));
    g.on_close_compose(on(ui, |ui| {
        close_compose(&ui.global::<Consulate>());
        render(ui);
    }));
    g.on_ask_release(on(ui, |ui| ui.global::<Consulate>().set_release_ask(undecided().unwrap_or_default().into())));
    g.on_close_form(on(ui, |ui| ui.global::<Consulate>().set_form(0)));
    g.on_close_secret(on(ui, |ui| ui.global::<Consulate>().set_secret("".into())));
    g.on_discuss(on(ui, |ui| {
        let found = with(|st| st.item.as_ref().map(|i| (i.row.id.clone(), i.row.key.clone())));
        if let Some((id, key)) = found {
            go_chat(ui, &thread_key(&id), Some(format!("{} · {}", short(&id), key.get(..4).unwrap_or(&key))));
        }
    }));
    let weak = ui.as_weak();
    g.on_discuss_card(move |id| {
        if let Some(ui) = weak.upgrade() {
            go_chat(&ui, &format!("patch:{id}"), None);
        }
    });
    let weak = ui.as_weak();
    g.on_tile(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let g = ui.global::<Consulate>();
        g.set_filter(if g.get_filter() == i { 0 } else { i });
        asked(&ui);
    });
    let weak = ui.as_weak();
    g.on_sort_by(move |by| {
        let Some(ui) = weak.upgrade() else { return };
        let g = ui.global::<Consulate>();
        g.set_ascending(g.get_sort() == by && !g.get_ascending());
        g.set_sort(by);
        asked(&ui);
    });
    let weak = ui.as_weak();
    g.on_turn(move |by| {
        if let Some(ui) = weak.upgrade() {
            turn(&ui, by);
        }
    });
    let weak = ui.as_weak();
    g.on_select(move |id| {
        if let Some(ui) = weak.upgrade() {
            select(&ui, &id);
        }
    });
    let weak = ui.as_weak();
    g.on_open_card(move |id| {
        if let Some(ui) = weak.upgrade() {
            select(&ui, &id);
            ui.invoke_select_view("consulate".into(), "requests".into());
        }
    });
    let weak = ui.as_weak();
    g.on_version(move |by| {
        if let Some(ui) = weak.upgrade() {
            with(|st| {
                st.step_version(by);
                st.by_hand = true;
            });
            render(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_write(move |kind| {
        if let Some(ui) = weak.upgrade() {
            write(&ui, kind);
        }
    });
    let weak = ui.as_weak();
    g.on_open_form(move |form, key| {
        if let Some(ui) = weak.upgrade() {
            open_form(&ui, form, &key);
        }
    });
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    wire_local(ui);
    let g = ui.global::<Consulate>();
    g.set_offered(molt_core::chain::CONSULATE_READY);
    let cx = ctx.clone();
    g.on_refresh(move || {
        let (a, w, weak) = (ask(), cx.wallet.clone(), cx.weak.clone());
        cx.rt.spawn(async move {
            let v = read(&w, &a).await;
            let to = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = to.upgrade() {
                    land(&ui, &a, v);
                }
            });
            // the pass before published the rows as they were
            crate::mirror::publish_ui_state(&w, &weak).await;
        });
    });
    let cx = ctx.clone();
    g.on_submit(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        if let Some(cmd) = compose_command(&ui.global::<Consulate>()) {
            send(&cx, &ui, cmd);
        }
    });
    let cx = ctx.clone();
    g.on_check_again(move || {
        let (Some(ui), Some(id)) = (cx.weak.upgrade(), undecided()) else { return };
        on_check(&cx, &ui, Command::CheckAgain { store: Book::Consulate, id }, |s| s.get_cs_asked_again());
    });
    let cx = ctx.clone();
    g.on_confirm_release(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        // the one the dialog was opened for
        let id = ui.global::<Consulate>().get_release_ask().to_string();
        if !id.is_empty() {
            on_check(&cx, &ui, Command::CheckRelease { store: Book::Consulate, id }, |s| s.get_cs_released());
        }
    });
    let cx = ctx.clone();
    g.on_confirm_form(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        let g = ui.global::<Consulate>();
        match form_command(&g) {
            Ok(cmd) => send(&cx, &ui, cmd),
            Err(()) => g.set_form_bad(true),
        }
    });
    let cx = ctx.clone();
    g.on_set_mode(move |to| {
        let Some(ui) = cx.weak.upgrade() else { return };
        send(&cx, &ui, Command::ConsulateMode { value: if to == 2 { ModeValue::Paused } else { ModeValue::On } });
    });
    let cx = ctx.clone();
    g.on_reveal(move |key| {
        let (w, weak, key) = (cx.wallet.clone(), cx.weak.clone(), key.to_string());
        cx.rt.spawn(async move {
            let res = w.execute(Command::ConsulateKeyReveal { key }).await;
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match res {
                    Ok(reply) => {
                        show_secret(&ui, reply);
                        ui.global::<Consulate>().invoke_refresh();
                    }
                    Err(e) => ui.invoke_show_toast_error(error_toast(&ui, &e)),
                }
            });
        });
    });
}
