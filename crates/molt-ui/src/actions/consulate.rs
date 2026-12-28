// SPDX-License-Identifier: GPL-3.0-or-later
//! The Consulate pane's wiring: its UI-local state lives here on the UI
//! thread; every push and every answer re-renders the `Consulate` global.

use std::cell::RefCell;

use molt_core::consulate::view::{ListQuery, Tile};
use molt_core::consulate::{KeyLimits, Limits, ModeValue};
use molt_core::ext_store::{Book, ExtFile, Role};
use molt_core::{Command, MoltError, Reply};
use molt_engine::WalletHandle;
use slint::{ComponentHandle, Model, ModelRc};

use super::ext_files::{self, Draft, Target};
use crate::app::Ctx;
use crate::consulate::compare::Compared;
use crate::consulate::versions::Comparison;
use crate::consulate::keys::{entry_lines, key_with, KeyQuery, WayIn, KEY_PAGE, VAULT_KIND};
use crate::consulate::{
    pick_of, Empty, Place, dao_limits, is_gone, key_name, key_row, mode_index, number, range, row, short, sort_of, thread_key, tile_of, way_of,
    AnswerDraft, ConsulateUi, Failed, Secret, ToVault, Views,
};
use crate::dialog::Sent;
use crate::i18n::error_toast;
use crate::models::{proposal_row_eq, sync_model, sync_rows, sync_strings};
use crate::surfaces::{to_proposal_row, ProposalRowData, SurfacesBundle};
use crate::{AppWindow, Consulate, ConsulateHint, ConsulateLine, ConsulateKeyEntry, ConsulateVersionRow, ProgressStep, ProposalRow, Strings, WikiState};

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

/// The session is in `workspace`: what belongs to another republic leaves the
/// screen now, not once the surfaces were read.
pub(crate) fn enter_workspace(ui: &AppWindow, workspace: &str) {
    with(|st| st.session = Some(workspace.to_string()));
    if enter(ui, workspace) {
        render(ui);
    }
}

fn enter(ui: &AppWindow, workspace: &str) -> bool {
    if with(|st| st.workspace == workspace) {
        return restore(ui);
    }
    let left = place(ui);
    let g = ui.global::<Consulate>();
    let pending = with(|st| st.dialogs.busy() || st.dialogs.restored()).then(|| {
        let fields = draft(ui);
        with(|st| st.dialogs.snapshot(fields))
    });
    with(|st| {
        // A second switch before the cards arrive must leave the parked draft alone.
        if !st.workspace.is_empty() && !st.places.contains_key(&st.workspace) {
            let kind = g.get_compose();
            let writing = kind == 3 || (matches!(kind, 1 | 2) && !st.about.is_empty());
            let answer = writing.then(|| AnswerDraft {
                kind,
                fixed: g.get_compose_key_fixed(),
                pending,
                request: st.about.clone(),
                key: if kind == 3 {
                    st.send_key(g.get_compose_key()).cloned().unwrap_or_default()
                } else {
                    st.about_key.clone()
                },
                text: g.get_compose_text().to_string(),
                json: g.get_compose_json().to_string(),
            });
            if answer.is_none() {
                ext_files::drop_consulate(&st.workspace);
            }
            st.places.insert(st.workspace.clone(), (left, answer));
        }
        st.enter(workspace);
    });
    reset(ui);
    restore(ui);
    true
}

fn restore(ui: &AppWindow) -> bool {
    if !ui.global::<WikiState>().get_cards_current() {
        return false;
    }
    let g = ui.global::<Consulate>();
    if let Some((p, answer)) = with(|st| st.places.remove(&st.workspace)) {
        put(ui, p);
        if let Some(draft) = answer {
            if draft.kind == 3 {
                with(|st| st.send_ids = vec![draft.key.clone()]);
            }
            open_writer(ui, draft.kind, draft.request, draft.key);
            if let Some(sent) = draft.pending {
                with(|st| st.dialogs.restore(&sent));
            }
            if draft.fixed {
                g.set_compose_title(ui.global::<Strings>().get_cs_follow_up());
                g.set_compose_key_fixed(true);
            }
            g.set_compose_text(draft.text.into());
            g.set_compose_json(draft.json.into());
        }
        return true;
    }
    false
}

/// The mirror's entry: the switch, the open cards and who can be reached.
pub(crate) fn apply(ui: &AppWindow, b: &SurfacesBundle) {
    let g = ui.global::<Consulate>();
    let mode = b.org_stats.consulate_mode;
    g.set_offered(molt_core::chain::CONSULATE_READY);
    g.set_bots_offered(molt_core::chain::CONSULATE_BOTS_READY);
    if with(|st| st.session.as_ref().is_some_and(|s| *s != b.workspace)) {
        return;
    }
    with(|st| st.lang = b.lang);
    enter(ui, &b.workspace);
    with(|st| {
        st.mode = mode;
        st.threshold = b.org_stats.threshold;
        st.reachable = b.members.iter().filter(|m| m.name == b.member || m.state == 0).count();
        st.key_facts = b.key_facts.clone();
        st.pending = b.surfaces.iter().find(|s| s.key == "consulate").map(|s| s.pending.clone()).unwrap_or_default();
    });
    render(ui);
    if g.get_compose() == 3 || (mode.is_some_and(|m| m != ModeValue::Off) && ui.get_selected_surface() == "consulate") {
        g.invoke_refresh();
    }
}

fn clear_filters(g: &Consulate<'_>) {
    g.set_search("".into());
    g.set_filter(0);
    g.set_task(0);
    g.set_ended(0);
    g.set_key_index(0);
    g.set_way(0);
}

/// Another republic: nothing typed or filtered here belongs to it. A secret
/// waits until its republic is open again.
fn reset(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    clear_filters(&g);
    g.set_desk(0);
    g.set_more(false);
    g.set_more_hints(false);
    g.set_key_marked("".into());
    g.set_keys_y(0.0);
    show_key_query(&g, &KeyQuery::default());
    g.set_sort("received".into());
    g.set_ascending(false);
    g.set_list_y(0.0);
    g.set_detail_y(0.0);
    g.set_answer_y(0.0);
    g.set_preview(false);
    g.set_channel("".into());
    with(|st| st.dialogs.leave());
    clear_dialogs(ui);
}

/// Only discard and success end the draft.
fn close_dialogs(ui: &AppWindow) {
    with(|st| ext_files::drop_consulate(&st.workspace));
    clear_dialogs(ui);
}

fn clear_dialogs(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    with(|st| st.dialogs.close());
    close_compose(&g);
    g.set_form(0);
    g.set_release_ask("".into());
    render_dialogs(&g);
    ext_files::refresh(ui);
}

/// What of the dialogs hangs on this pane's state.
fn render_dialogs(g: &Consulate<'_>) {
    with(|st| {
        g.set_busy(st.dialogs.busy());
        let s = st.secret();
        g.set_secret_label(s.map(|s| s.label.as_str()).unwrap_or_default().into());
        g.set_secret(s.map(|s| s.secret.0.as_str()).unwrap_or_default().into());
        let (way, name) = s.map_or((WayIn::Free, String::new()), |s| st.way_in(s));
        g.set_secret_replaces(st.key_facts.entries.iter().any(|e| e.mine && !e.open && e.name == name));
        g.set_secret_vault(name.into());
        g.set_secret_put(way as i32);
    });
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
        g.set_listed(st.counts().is_some());
        g.set_keyed(st.keys.is_some());
        g.set_stale(st.stale());
        g.set_item_failed(st.failed.item && st.item.is_none() && !st.retrying);
        g.set_item_stale(st.outdated());
        g.set_keys_failed(st.failed.keys && !(st.retrying && st.keys.is_none()));
        g.set_send_note(st.send_note().into());
        g.set_act_note(st.act_note().into());
        g.set_synced(st.synced());
        let tiles = st.counts().map(|v| v.tiles).unwrap_or_default();
        let n = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
        g.set_waiting(n(tiles.waiting));
        g.set_discussion(n(tiles.discussion));
        g.set_done(n(tiles.done));
        g.set_discarded(n(tiles.discarded));
        g.set_all(n(tiles.waiting + tiles.discussion + tiles.done + tiles.discarded + tiles.ended));
        let picks = st.counts().and_then(|v| v.picks);
        g.set_counted(picks.is_some());
        let picks = picks.unwrap_or_default();
        g.set_mine(n(picks.mine));
        g.set_owed(n(picks.my_vote));
        g.set_to_check(n(picks.check));
        g.set_unanswered(n(picks.no_answer));
        g.set_closed(n(picks.closed));
        let jumped = st.jumped.as_ref().map(|(key, _)| st.key_label(key));
        g.set_jumped(jumped.unwrap_or_default().into());
        let key = st.item.as_ref().map(|i| i.row.key.as_str());
        g.set_key_here(st.keys.iter().flat_map(|k| &k.keys).any(|k| Some(k.key.as_str()) == key));
        let shown = st.list.iter().filter(|_| empty == Empty::No);
        let rows = shown.flat_map(|v| &v.rows).map(|r| row(&l, r, st.threshold)).collect();
        sync_rows(&g.get_rows(), rows, |m| g.set_rows(m));
        g.set_page(st.answer().map_or(1, |v| n(v.page).saturating_add(1)));
        g.set_pages(st.answer().map_or(1, |v| n(v.pages)));
        g.set_range(st.answer().map(|v| range(&l, v)).unwrap_or_default().into());
        let (names, ids, at) = st.key_filter();
        sync_strings(&g.get_key_ids(), &ids, |m| g.set_key_ids(m));
        sync_strings(&g.get_key_names(), &names, |m| g.set_key_names(m));
        g.set_key_index(i32::try_from(at).unwrap_or(0));

        g.set_selected(st.selected.as_str().into());
        g.set_present(st.item.is_some());
        g.set_gone(st.gone);
        g.set_left(st.left().into());
        g.set_item(st.item_row());
        g.set_open(st.may_decide());
        g.set_via(st.via().into());
        g.set_about(st.refers().into());
        let (text, json) = st.body();
        g.set_text(text.into());
        g.set_json(json.into());
        g.set_hidden_chars(st.body_hides());
        sync_rows(&g.get_files(), st.files(), |m| g.set_files(m));
        sync_rows(&g.get_version_files(), st.version_files(), |m| g.set_version_files(m));
        sync_rows(&g.get_sees_files(), st.sees_files(), |m| g.set_sees_files(m));
        g.set_release(st.release().into());
        let v = st.shown();
        g.set_version_line(v.line.into());
        g.set_version_by(v.by.into());
        g.set_version_state(v.state.into());
        g.set_version_text(v.text.into());
        g.set_version_json(v.json.into());
        g.set_version_hidden_chars(v.hidden);
        g.set_version_loading(v.loading);
        let versions = st.version_rows();
        if replaced(&g.get_versions(), &versions, |v| v.id.clone()) {
            g.set_versions(ModelRc::new(slint::VecModel::from(versions)));
        } else {
            sync_rows(&g.get_versions(), versions, |m| g.set_versions(m));
        }
        g.set_answer_open(st.answer_open());
        render_compare(&g, st);
        let steps = st.steps().into_iter().map(|s| ProgressStep { label: s.label.into(), stand: s.stand as i32 }).collect();
        sync_rows(&g.get_steps(), steps, |m| g.set_steps(m));
        let hints = st.hints().into_iter().map(|h| ConsulateHint { text: h.text.into(), vote: h.vote, version: h.version.into() }).collect();
        sync_rows(&g.get_hints(), hints, |m| g.set_hints(m));
        let by_hand = std::mem::take(&mut st.by_hand);
        let moved = put_cards(&g.get_cards(), &st.cards(), |m| g.set_cards(m));
        rest = put_cards(&g.get_own_cards(), &st.own_cards(), |m| g.set_own_cards(m)) || moved;
        rest &= !by_hand;
        let (sees, text, json) = st.sees();
        g.set_sees(sees.into());
        g.set_sees_text(text.into());
        g.set_sees_json(json.into());
        g.set_sees_hidden_chars(st.sees_hides());

        let now = now();
        let page = st.key_page(now);
        let keys: Vec<_> = page.rows.iter().map(|k| key_row(&l, k, now, st.key_changed(k))).collect();
        let open = page.rows.iter().find(|k| k.key == st.key_open);
        let entries: Vec<_> = open.iter().flat_map(|k| entry_lines(&l, &st.key_facts, k)).collect();
        let entries = entries.into_iter().map(|e| ConsulateKeyEntry { id: e.id.into(), text: e.text.into(), old: e.old }).collect();
        sync_rows(&g.get_key_entries(), entries, |m| g.set_key_entries(m));
        g.set_key_open(st.key_open.as_str().into());
        g.set_key_page(i32::try_from(page.page + 1).unwrap_or(1));
        g.set_key_pages(i32::try_from(page.pages).unwrap_or(1));
        let from = page.page * KEY_PAGE;
        g.set_key_range(match page.hits {
            0 => "".into(),
            n => format!("{}-{} / {n}", from + 1, from + page.rows.len()).into(),
        });
        g.set_key_total(st.keys.as_ref().map_or(0, |k| i32::try_from(k.keys.len()).unwrap_or(i32::MAX)));
        let (room, full) = st.key_room();
        g.set_key_room(room.into());
        g.set_key_full(full.into());
        if replaced(&g.get_keys(), &keys, |k| k.id.clone()) {
            g.set_keys(ModelRc::new(slint::VecModel::from(keys)));
        } else {
            sync_rows(&g.get_keys(), keys, |m| g.set_keys(m));
        }
        let revoked = st.keys.as_ref().map_or(0, |k| k.revoked.len());
        g.set_revoked(if revoked == 0 { "".into() } else { l.cs_revoked_n.replacen("{}", &revoked.to_string(), 1).into() });
        g.set_dao_limits(st.keys.as_ref().map(|k| dao_limits(&l, k)).unwrap_or_default().into());
        // A missing choice stays visible and disabled until its own key returns.
        if matches!(g.get_compose(), 0 | 3) {
            let selected = st.send_key(g.get_compose_key()).cloned().filter(|_| g.get_compose() == 3);
            let known: Vec<_> = st.keys.iter().flat_map(|k| &k.keys).filter(|k| !k.stopped).collect();
            st.send_ids = known.iter().map(|k| k.key.clone()).collect();
            let mut names: Vec<_> = known.iter().map(|k| format!("{} · {}", k.key.get(..4).unwrap_or(&k.key), key_name(k))).collect();
            let index = selected.map(|key| st.send_ids.iter().position(|k| *k == key).unwrap_or_else(|| {
                names.push(short(&key));
                st.send_ids.push(key);
                st.send_ids.len() - 1
            }));
            sync_strings(&g.get_send_keys(), &names, |m| g.set_send_keys(m));
            if let Some(i) = index {
                g.set_compose_key(i32::try_from(i).unwrap_or(-1));
            }
        }
        let gone: Vec<_> = st.send_ids.iter().map(|id| !st.live_key(id)).collect();
        g.set_send_gone(ModelRc::new(slint::VecModel::from(gone)));
    });
    if rest {
        rest_votes(ui);
    }
    render_dialogs(&g);
    recheck_release(ui);
    ext_files::refresh(ui);
}

/// The question whether to release a text closes once there is nothing to
/// release. One already sent has its own answer coming.
fn recheck_release(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    let asked = g.get_release_ask();
    if !asked.is_empty() && !g.get_busy() && undecided().as_deref() != Some(asked.as_str()) {
        ask_release(ui, "");
        ui.invoke_show_toast_error(ui.global::<Strings>().get_cs_changed());
    }
}

/// The text the open question is about, if it still waits for a member's word.
pub(crate) fn to_release(ui: &AppWindow) -> Option<String> {
    recheck_release(ui);
    Some(ui.global::<Consulate>().get_release_ask().to_string()).filter(|id| !id.is_empty())
}

/// Whether other things stand in the model than before. Patched in place, a
/// button pressed on one of them would be released on another.
fn replaced<T: 'static, K: PartialEq>(old: &ModelRc<T>, new: &[T], id: impl Fn(&T) -> K) -> bool {
    old.row_count() != new.len() || old.iter().zip(new).any(|(a, b)| id(&a) != id(b))
}

/// Whether votes that were on screen gave way to others.
pub(crate) fn put_cards(old: &ModelRc<ProposalRow>, cards: &[ProposalRowData], set: impl FnOnce(ModelRc<ProposalRow>)) -> bool {
    let cards: Vec<_> = cards.iter().map(to_proposal_row).collect();
    if !replaced(old, &cards, |c| c.id) {
        sync_model(old, cards, proposal_row_eq, set);
        return false;
    }
    let had = old.row_count() > 0;
    set(ModelRc::new(slint::VecModel::from(cards)));
    had
}

fn render_compare(g: &Consulate<'_>, st: &mut ConsulateUi) {
    let names = st.pair_names();
    let lines = |c: &Compared| -> Vec<ConsulateLine> {
        c.lines.iter().map(|l| ConsulateLine { text: l.text.as_str().into(), tone: l.tone }).collect()
    };
    g.set_comparing(st.pair.is_some());
    sync_strings(&g.get_cmp_names(), &names, |m| g.set_cmp_names(m));
    let side = |n: usize| {
        let id = st.pair.as_ref().map(|p| p[n].as_str()).unwrap_or_default();
        let at = st.pair_ids.iter().position(|v| v == id).and_then(|at| i32::try_from(at).ok()).unwrap_or(0);
        (at, ConsulateVersionRow { id: id.into(), name: st.version_name(id).into(), ..Default::default() })
    };
    let ((a, one), (b, two)) = (side(0), side(1));
    g.set_cmp_a(a);
    g.set_cmp_b(b);
    g.set_cmp_one(one);
    g.set_cmp_two(two);
    let none = Comparison::default();
    let c = st.compared().unwrap_or(&none);
    g.set_cmp_loading(!c.whole);
    let all = [&c.text, &c.json, &c.files];
    g.set_cmp_same(all.iter().all(|c| c.same));
    g.set_cmp_cut(all.iter().any(|c| c.cut));
    g.set_cmp_hidden(all.iter().any(|c| c.hidden));
    sync_rows(&g.get_cmp_files(), lines(&c.files), |m| g.set_cmp_files(m));
    sync_rows(&g.get_cmp_text(), lines(&c.text), |m| g.set_cmp_text(m));
    sync_rows(&g.get_cmp_json(), lines(&c.json), |m| g.set_cmp_json(m));
}

pub(crate) fn rest_votes(ui: &AppWindow) {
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
        // only now the list is as long as it was
        if let Some((list, detail)) = with(|st| if st.answered() { st.scroll.take() } else { None }) {
            let g = ui.global::<Consulate>();
            g.set_list_y(list);
            g.set_detail_y(detail);
        }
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

/// The next row of the page, or the one before; the first where none is chosen.
fn step_row(ui: &AppWindow, by: i32) {
    let g = ui.global::<Consulate>();
    let rows = g.get_rows();
    let selected = g.get_selected();
    let last = i32::try_from(rows.row_count()).unwrap_or(0) - 1;
    let here = rows.iter().position(|r| r.id == selected).and_then(|at| i32::try_from(at).ok());
    let at = here.map_or(0, |at| (at + by).clamp(0, last.max(0)));
    if let Some(row) = usize::try_from(at).ok().and_then(|at| rows.row_data(at)) {
        g.set_selected_at(at);
        g.invoke_select(row.id);
    }
}

/// The question the filters on screen ask. `keys` are the ids behind the key
/// filter's entries.
fn question(g: &Consulate<'_>, keys: &[String]) -> ListQuery {
    let desk = g.get_desk();
    ListQuery {
        // each view keeps its own choice; the others' rest meanwhile
        filter: match desk {
            1 => None,
            2 => [None, Some(Tile::Done), Some(Tile::Discarded), Some(Tile::Ended)].get(usize::try_from(g.get_ended()).unwrap_or(0)).copied().flatten(),
            _ => tile_of(g.get_filter()),
        },
        key: usize::try_from(g.get_key_index()).ok().and_then(|i| keys.get(i)).filter(|k| !k.is_empty()).cloned(),
        my_vote: false,
        pick: pick_of(desk, g.get_task()),
        direction: way_of(g.get_way()),
        search: g.get_search().to_string(),
        sort: sort_of(&g.get_sort()),
        ascending: g.get_ascending(),
        page: 0,
        page_size: 0,
    }
}

/// The filter row changed: the first page of the new question.
pub(crate) fn asked(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    with(|st| {
        let (_, ids, _) = st.key_filter();
        let query = question(&g, &ids);
        st.want(query);
        st.scroll = None;
        if st.jumped.as_ref().is_some_and(|(key, _)| st.query.key.as_ref() != Some(key)) {
            st.jumped = None;
        }
    });
    g.set_list_y(0.0);
    render(ui);
    g.invoke_refresh();
}

/// The pane as it stands.
fn place(ui: &AppWindow) -> Place {
    let g = ui.global::<Consulate>();
    with(|st| Place {
        desk: g.get_desk(),
        filter: g.get_filter(),
        task: g.get_task(),
        ended: g.get_ended(),
        way: g.get_way(),
        key: st.query.key.clone(),
        search: st.query.search.clone(),
        sort: g.get_sort().to_string(),
        ascending: g.get_ascending(),
        page: st.query.page,
        selected: st.selected.clone(),
        version: st.version.clone().filter(|_| st.picked),
        // not scrolled back yet: what was meant counts
        list_y: st.scroll.map_or(g.get_list_y(), |s| s.0),
        detail_y: st.scroll.map_or(g.get_detail_y(), |s| s.1),
        jumped: st.jumped.clone().map(Box::new),
        keys: st.key_query.clone(),
        key_open: st.key_open.clone(),
        keys_y: g.get_keys_y(),
    })
}

/// Back to `p`. The caller asks for the rows.
fn put(ui: &AppWindow, p: Place) {
    let g = ui.global::<Consulate>();
    g.set_desk(p.desk);
    g.set_filter(p.filter);
    g.set_task(p.task);
    g.set_ended(p.ended);
    g.set_way(p.way);
    g.set_search(p.search.into());
    g.set_sort(if p.sort.is_empty() { "received".into() } else { p.sort.into() });
    g.set_ascending(p.ascending);
    g.set_list_y(0.0);
    g.set_detail_y(0.0);
    g.set_answer_y(0.0);
    g.set_preview(false);
    g.set_more(false);
    g.set_more_hints(false);
    with(|st| {
        st.want(ListQuery { key: p.key, page: p.page, ..question(&g, &[]) });
        st.select(&p.selected);
        (st.picked, st.version) = (p.version.is_some(), p.version);
        st.scroll = Some((p.list_y, p.detail_y));
        st.jumped = p.jumped.map(|j| *j);
        (st.key_query, st.key_open) = (p.keys.clone(), p.key_open);
    });
    show_key_query(&g, &p.keys);
    g.set_keys_y(p.keys_y);
    render(ui);
}

/// All requests of one key, by its whole id: two may have the same name.
pub(crate) fn requests_of(ui: &AppWindow, key: &str) {
    ui.global::<Consulate>().set_key_marked("".into());
    let here = place(ui);
    let from = here.jumped.as_ref().map_or_else(|| here.clone(), |j| j.1.clone());
    put(ui, Place {
        key: Some(key.to_string()),
        sort: here.sort,
        ascending: here.ascending,
        keys: here.keys,
        key_open: here.key_open,
        keys_y: here.keys_y,
        jumped: Some(Box::new((key.to_string(), from))),
        ..Place::default()
    });
    ui.invoke_select_view("consulate".into(), "requests".into());
    ui.global::<Consulate>().invoke_refresh();
}

/// Where the member was before [`requests_of`].
fn jump_back(ui: &AppWindow) {
    if let Some((_, from)) = with(|st| st.jumped.take()) {
        put(ui, from);
        ui.global::<Consulate>().invoke_refresh();
    }
}

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn show_key_sort(g: &Consulate<'_>, by: &str) {
    g.set_key_sort(by.into());
    let at = g.get_key_sorts().iter().position(|s| s == by).unwrap_or(0);
    g.set_key_sort_at(i32::try_from(at).unwrap_or(0));
}

fn show_key_query(g: &Consulate<'_>, q: &KeyQuery) {
    g.set_key_search(q.search.as_str().into());
    g.set_key_state(q.state);
    show_key_sort(g, if q.sort.is_empty() { "name" } else { &q.sort });
    g.set_key_descending(q.descending);
}

/// The key table's search, filter or order changed: its first page.
fn asked_keys(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    let q = KeyQuery {
        search: g.get_key_search().to_string(),
        state: g.get_key_state(),
        sort: g.get_key_sort().to_string(),
        descending: g.get_key_descending(),
        page: 0,
    };
    with(|st| st.key_query = q);
    leave_key_page(ui);
}

/// Other rows come up: from the top, and nothing leads to one of them.
fn leave_key_page(ui: &AppWindow) {
    let g = ui.global::<Consulate>();
    g.set_key_marked("".into());
    g.set_keys_y(0.0);
    render(ui);
}

/// A secret on its way into the vault.
pub(crate) struct Deposit {
    pub(crate) workspace: String,
    key: String,
    gen: u32,
    cmd: Command,
}

/// The secret on screen as a deposit, taken once.
fn take_deposit() -> Option<Deposit> {
    with(|st| {
        let s = st.secret()?;
        let (way, name) = st.way_in(s);
        if name.is_empty() || !matches!(way, WayIn::Free | WayIn::Declined) {
            return None;
        }
        let text = molt_core::vault::SecretText(s.secret.0.clone());
        let cmd = Command::VaultSeal { name, kind: VAULT_KIND.to_string(), text };
        let out = Deposit { workspace: st.workspace.clone(), key: s.key.clone(), gen: s.gen, cmd };
        out.mark(st, ToVault::Sending);
        Some(out)
    })
}

impl Deposit {
    fn mark(&self, st: &mut ConsulateUi, to: ToVault) {
        if let Some(s) = st.secrets.iter_mut().find(|s| s.workspace == self.workspace && s.key == self.key && s.gen == self.gen) {
            s.vault = to;
        }
    }

    /// Propose it if the engine still has this secret at the key.
    pub(crate) async fn run<R>(&mut self, exec: impl Fn(Command) -> R) -> Result<ToVault, MoltError>
    where
        R: std::future::Future<Output = Result<Reply, MoltError>>,
    {
        let current = match exec(Command::ConsulateKeys).await? {
            Reply::ConsulateKeys(v) => key_with(&v, &self.key, self.gen).is_some(),
            _ => false,
        };
        if !current {
            return Ok(ToVault::Outdated);
        }
        match exec(std::mem::replace(&mut self.cmd, Command::ConsulateKeys)).await? {
            Reply::Proposed { id, .. } => Ok(ToVault::Proposed(id.0)),
            _ => Err(MoltError::Engine("vault: no proposal".into())),
        }
    }

    pub(crate) fn done(&self, ui: &AppWindow, res: Result<ToVault, MoltError>) {
        let to = *res.as_ref().unwrap_or(&ToVault::No);
        let here = with(|st| {
            self.mark(st, to);
            st.workspace == self.workspace
        });
        render_dialogs(&ui.global::<Consulate>());
        if let Some(e) = res.err().filter(|_| here) {
            ui.invoke_show_toast_error(error_toast(ui, &e));
        }
    }
}

/// `run` carries a deposit out and ends it with [`Deposit::done`].
pub(crate) fn wire_deposit(ui: &AppWindow, run: impl Fn(Deposit) + 'static) {
    let weak = ui.as_weak();
    ui.global::<Consulate>().on_put_secret(move || {
        let (Some(ui), Some(d)) = (weak.upgrade(), take_deposit()) else { return };
        render_dialogs(&ui.global::<Consulate>());
        run(d);
    });
}

/// The selected request's key, opened in the table.
fn key_of_item(ui: &AppWindow) {
    let Some(key) = with(|st| st.item.as_ref().map(|i| i.row.key.clone())) else { return };
    let g = ui.global::<Consulate>();
    let q = with(|st| {
        st.show_key(&key, now());
        st.key_query.clone()
    });
    show_key_query(&g, &q);
    g.set_key_marked(key.into());
    render(ui);
    ui.invoke_select_view("consulate".into(), "keys".into());
}

/// Everything again, in the order it was sorted.
pub(crate) fn reset_filters(ui: &AppWindow) {
    clear_filters(&ui.global::<Consulate>());
    asked(ui);
}

/// Ask again after a read that failed.
fn retry(ui: &AppWindow) {
    with(|st| st.retrying = true);
    render(ui);
    ui.global::<Consulate>().invoke_refresh();
}

/// Turn the page by `by`.
pub(crate) fn turn(ui: &AppWindow, by: i32) {
    let moved = with(|st| {
        // from the page on screen: the engine clamps one past the end
        let Some((at, last)) = st.answer().map(|v| (v.page, v.pages.saturating_sub(1))) else { return false };
        let page = at.saturating_add_signed(by).min(last);
        st.want(ListQuery { page, ..st.query.clone() })
    });
    if moved {
        let g = ui.global::<Consulate>();
        g.set_list_y(0.0);
        render(ui);
        g.invoke_refresh();
    }
}

pub(crate) fn select(ui: &AppWindow, id: &str) {
    let changed = with(|st| {
        let changed = st.selected != id;
        st.select(id);
        if changed {
            st.by_hand = true;
            st.scroll = st.scroll.map(|(list, _)| (list, 0.0));
        }
        changed
    });
    if !changed {
        return;
    }
    let g = ui.global::<Consulate>();
    g.set_detail_y(0.0);
    g.set_answer_y(0.0);
    g.set_preview(false);
    g.set_more(false);
    g.set_more_hints(false);
    render(ui);
    g.invoke_refresh();
}

/// Open the chat on `channel`; it offers the way back.
pub(crate) fn go_chat(ui: &AppWindow, channel: &str, label: Option<String>) {
    super::customers::with(|st| st.talking = false);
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
    let view = if super::customers::with(|st| std::mem::take(&mut st.talking)) { "customers" } else { "requests" };
    ui.invoke_select_view("consulate".into(), view.into());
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
    if g.get_compose() != 0 || (kind != 4 && !ui.global::<WikiState>().get_cards_current()) {
        return;
    }
    let id = if kind == 3 { String::new() } else { with(|st| st.selected.clone()) };
    if kind != 3 && id.is_empty() {
        return;
    }
    open_writer(ui, kind, id, String::new());
}

fn open_writer(ui: &AppWindow, kind: i32, id: String, key: String) {
    let g = ui.global::<Consulate>();
    let s = ui.global::<Strings>();
    with(|st| {
        st.about.clone_from(&id);
        st.about_key = key;
    });
    close_compose(&g);
    g.set_compose_title(match kind {
        1 => s.get_cs_propose_answer(),
        2 => s.get_cs_propose_approach(),
        4 => s.get_cs_discard(),
        _ => s.get_cs_new_message(),
    });
    g.set_compose_about(if id.is_empty() { "".into() } else { short(&id).into() });
    g.set_compose_key(0);
    g.set_compose(kind);
    opened(&g);
    ext_files::refresh(ui);
}

/// What the open dialog's files go with; `None` = it takes none.
pub(crate) fn file_target(ui: &AppWindow) -> Option<Target> {
    let g = ui.global::<Consulate>();
    let kind = g.get_compose();
    let beside = [g.get_compose_text(), g.get_compose_json()].iter().map(|t| t.len() as u64).sum();
    with(|st| {
        let (to, limit) = st.file_key(kind, g.get_compose_key())?;
        let draft = Draft { workspace: st.workspace.clone(), store: Book::Consulate, to, about: st.about.clone() };
        Some(Target { draft, limit, takes: true, beside })
    })
}

fn files(ui: &AppWindow) -> Vec<ExtFile> {
    file_target(ui).map(|t| ext_files::of(&t.draft)).unwrap_or_default()
}

/// Another dialog is on screen.
fn opened(g: &Consulate<'_>) {
    with(|st| st.dialogs.open());
    render_dialogs(g);
}

/// Everything the open dialog would send.
fn draft(ui: &AppWindow) -> Vec<String> {
    let g = &ui.global::<Consulate>();
    if matches!(g.get_compose(), 1..=3) {
        let mut out = vec![g.get_compose().to_string(), g.get_compose_text().into(), g.get_compose_json().into()];
        if g.get_compose() == 3 {
            out.push(with(|st| st.send_key(g.get_compose_key()).cloned().unwrap_or_default()));
        }
        out.extend(files(ui).into_iter().map(|f| f.sha256));
        return out;
    }
    let mut out = vec![g.get_compose().to_string(), g.get_form().to_string()];
    let fields = [
        g.get_form_key(), g.get_form_desc(), g.get_form_open(), g.get_form_bytes(),
        g.get_form_min(), g.get_form_hour(), g.get_form_polls(), g.get_form_hours(), g.get_release_ask(),
    ];
    out.extend(fields.iter().map(ToString::to_string));
    out
}

/// Open the question whether to release `id`; "" closes it.
fn ask_release(ui: &AppWindow, id: &str) {
    let g = ui.global::<Consulate>();
    g.set_release_ask(id.into());
    if id.is_empty() {
        with(|st| st.dialogs.close());
        render_dialogs(&g);
    } else {
        opened(&g);
    }
}

/// A message that refers to the selected request, under its key.
pub(crate) fn follow_up(ui: &AppWindow) {
    if !ui.global::<WikiState>().get_cards_current() {
        return;
    }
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
    ext_files::refresh(ui);
}

/// The writing dialog as a command.
pub(crate) fn compose_command(ui: &AppWindow) -> Option<Command> {
    let (g, files) = (ui.global::<Consulate>(), files(ui));
    let part = |t: slint::SharedString| (!t.trim().is_empty()).then(|| t.to_string());
    let (text, json) = (part(g.get_compose_text()), part(g.get_compose_json()));
    let written = text.is_some() || json.is_some() || !files.is_empty();
    with(|st| {
        let request = st.about.clone();
        match g.get_compose() {
            1 | 2 if written && !request.is_empty() => {
                let role = if g.get_compose() == 1 { Role::Answer } else { Role::Approach };
                Some(Command::ConsulateAnswer { request, role, text, json, files })
            }
            3 if written => {
                let key = st.send_key(g.get_compose_key()).filter(|id| st.live_key(id))?.clone();
                Some(Command::ConsulateSend { key, about: (!request.is_empty()).then_some(request), text, json, files })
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
        opened(&g);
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

/// What is on its way: from which republic and which opening.
pub(crate) struct Out {
    opening: crate::node::Opening,
    workspace: String,
    sent: Sent,
    /// Whose files went along.
    files: Option<Draft>,
}

/// `None` while the last one from here is still out.
pub(crate) fn sending(ui: &AppWindow) -> Option<Out> {
    let g = ui.global::<Consulate>();
    let (draft, files) = (draft(ui), file_target(ui).map(|t| t.draft));
    let out = with(|st| Some(Out {
        opening: crate::node::Opening::of(ui),
        workspace: st.workspace.clone(),
        sent: st.dialogs.send(draft)?,
        files,
    }));
    render_dialogs(&g);
    out
}

/// The engine's word: accepted closes the dialog that asked, if it still
/// holds what was sent; a refusal keeps it. Whether it was accepted here.
pub(crate) fn settled(ui: &AppWindow, out: &Out, res: Result<Reply, MoltError>, done: slint::SharedString) -> bool {
    let here = out.opening.finish_draft(ui, || {
        if res.is_err() {
            return;
        }
        with(|st| {
            if let Some((_, answer)) = st.places.get_mut(&out.workspace) {
                if answer.as_ref().and_then(|a| a.pending.as_ref()) == Some(&out.sent) {
                    *answer = None;
                    ext_files::drop_consulate(&out.workspace);
                }
            }
        });
        if with(|st| st.workspace == out.workspace && st.dialogs.restored()) {
            let current = draft(ui);
            if with(|st| st.dialogs.snapshot(current) == out.sent) {
                close_dialogs(ui);
            }
        }
    });
    if !here || !with(|st| st.workspace == out.workspace && st.dialogs.pending(&out.sent)) {
        return false;
    }
    let draft = draft(ui);
    let own = with(|st| st.dialogs.answered(&out.sent, &draft));
    render_dialogs(&ui.global::<Consulate>());
    match res {
        Ok(_) => {
            if own {
                close_dialogs(ui);
            }
            ui.invoke_show_toast(done);
            render(ui);
            true
        }
        Err(e) => {
            recheck_release(ui);
            if let Some(d) = &out.files {
                ext_files::refused(ui, d, &e);
            }
            ui.invoke_show_toast_error(error_toast(ui, &e));
            false
        }
    }
}

/// Whether the secret of `key` may be asked for now: one at a time, and not
/// while one waits to be copied. The republic, and which secret it is.
pub(crate) fn revealing(key: &str) -> Option<(String, u32)> {
    with(|st| {
        if !st.revealing.is_empty() || st.secret().is_some() {
            return None;
        }
        // the engine gives out the key's current secret only: were this older,
        // the secret counts as outdated, never the other way round
        let gen = st.keys.iter().flat_map(|v| &v.keys).find(|k| k.key == key)?.gen;
        st.revealing.insert(key.to_string());
        Some((st.workspace.clone(), gen))
    })
}

/// The one-time key of `workspace`; what is no key changes nothing. It is
/// kept until the member closes its dialog, in its own republic.
pub(crate) fn show_secret(ui: &AppWindow, workspace: &str, (asked, gen): (&str, u32), res: Result<Reply, MoltError>) {
    let here = with(|st| {
        let here = st.workspace == workspace;
        if here {
            st.revealing.remove(asked);
        }
        here
    });
    match res {
        Ok(Reply::ConsulateKey { key, secret }) => {
            with(|st| {
                let label = if here { st.key_label(&key) } else { key.get(..4).unwrap_or(&key).to_string() };
                st.secrets.push(Secret { workspace: workspace.to_string(), label, secret, key, gen, vault: ToVault::No });
            });
            render_dialogs(&ui.global::<Consulate>());
            if !here {
                ui.invoke_show_toast(ui.global::<Strings>().get_cs_secret_waits());
            }
        }
        Err(e) if here => ui.invoke_show_toast_error(error_toast(ui, &e)),
        _ => {}
    }
}

/// The member has the secret on screen; the next one comes up.
fn close_secret(ui: &AppWindow) {
    with(|st| {
        if let Some(at) = st.secrets.iter().position(|s| s.workspace == st.workspace) {
            st.secrets.remove(at);
        }
    });
    render_dialogs(&ui.global::<Consulate>());
}

/// Send a dialog's command; one at a time.
fn send(cx: &Ctx, ui: &AppWindow, cmd: Command) {
    let done = ui.global::<Strings>().get_toast_proposed();
    let Some(out) = sending(ui) else { return };
    let (w, weak) = (cx.wallet.at(&out.workspace), cx.weak.clone());
    cx.rt.spawn(async move {
        let res = w.execute(cmd).await;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                settled(&ui, &out, res, done);
            }
        });
    });
}

fn undecided() -> Option<String> {
    with(|st| st.undecided())
}

/// The member's word on the selected text. Reached by hand alone: no
/// `ui_action` verb leads here (`docs_archive/security/mcp-security.md`).
fn on_check(cx: &Ctx, ui: &AppWindow, cmd: Command, done: slint::SharedString) {
    let Some(out) = sending(ui) else { return };
    let (w, weak) = (cx.wallet.at(&out.workspace), cx.reply_target());
    cx.rt.spawn(async move {
        let res = w.execute(cmd).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if settled(&ui, &out, res, done) {
                ui.global::<Consulate>().invoke_refresh();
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
        close_dialogs(ui);
        render(ui);
    }));
    g.on_ask_release(on(ui, |ui| ask_release(ui, &undecided().unwrap_or_default())));
    g.on_close_release(on(ui, close_dialogs));
    g.on_close_form(on(ui, close_dialogs));
    g.on_close_secret(on(ui, close_secret));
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
            if super::customers::open_card(&ui, &id) {
                return;
            }
            select(&ui, &id);
            ui.invoke_select_view("consulate".into(), "requests".into());
        }
    });
    g.on_jump_back(on(ui, jump_back));
    g.on_key_of_item(on(ui, key_of_item));
    g.on_compare(on(ui, |ui| {
        with(ConsulateUi::open_compare);
        render(ui);
    }));
    g.on_close_compare(on(ui, |ui| {
        with(|st| (st.pair, st.by_hand) = (None, true));
        render(ui);
    }));
    let weak = ui.as_weak();
    g.on_compare_with(move |side, at| {
        if let (Some(ui), Ok(side), Ok(at)) = (weak.upgrade(), usize::try_from(side), usize::try_from(at)) {
            with(|st| st.compare_with(side, at));
            render(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_pick_version(move |id| {
        if let Some(ui) = weak.upgrade() {
            with(|st| st.pick_version(&id));
            render(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_step_row(move |by| {
        if let Some(ui) = weak.upgrade() {
            step_row(&ui, by);
        }
    });
    let weak = ui.as_weak();
    g.on_show_vote(move |id| {
        if let Some(ui) = weak.upgrade() {
            with(|st| st.pick_version(&id));
            render(&ui);
            // the vote comes up where the pointer is
            rest_votes(&ui);
            let g = ui.global::<Consulate>();
            g.set_to_votes(g.get_to_votes().wrapping_add(1));
        }
    });
    let weak = ui.as_weak();
    g.on_requests_of(move |key| {
        if let Some(ui) = weak.upgrade() {
            requests_of(&ui, &key);
        }
    });
    g.on_asked_keys(on(ui, asked_keys));
    let weak = ui.as_weak();
    g.on_sort_keys(move |by| {
        let Some(ui) = weak.upgrade() else { return };
        let g = ui.global::<Consulate>();
        g.set_key_descending(g.get_key_sort() == by && !g.get_key_descending());
        show_key_sort(&g, &by);
        asked_keys(&ui);
    });
    let weak = ui.as_weak();
    g.on_turn_keys(move |by| {
        let Some(ui) = weak.upgrade() else { return };
        with(|st| {
            let (at, last) = { let p = st.key_page(now()); (p.page, p.pages - 1) };
            st.key_query.page = at.saturating_add_signed(isize::try_from(by).unwrap_or(0)).min(last);
        });
        leave_key_page(&ui);
    });
    let weak = ui.as_weak();
    g.on_pick_key(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        with(|st| st.key_open = if st.key_open == key.as_str() { String::new() } else { key.to_string() });
        ui.global::<Consulate>().set_key_marked("".into());
        render(&ui);
    });
    let weak = ui.as_weak();
    g.on_vault_entry(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_vault_focus(id);
        ui.invoke_select_view("vault".into(), "secrets".into());
    });
    let weak = ui.as_weak();
    g.on_to_desk(move |desk| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<Consulate>().set_desk(desk);
            asked(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_to_task(move |task| {
        if let Some(ui) = weak.upgrade() {
            let g = ui.global::<Consulate>();
            g.set_task(if g.get_task() == task { 0 } else { task });
            asked(&ui);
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
    g.set_bots_offered(molt_core::chain::CONSULATE_BOTS_READY);
    let cx = ctx.clone();
    g.on_refresh(move || {
        let (a, cx) = (ask(), cx.clone());
        let (w, to) = (cx.wallet.at(&a.workspace), cx.reply_target());
        cx.rt.clone().spawn(async move {
            let v = read(&w, &a).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = to.upgrade() {
                    land(&ui, &a, v);
                }
            });
            // the pass before published the rows as they were
            cx.publish().await;
        });
    });
    let cx = ctx.clone();
    g.on_submit(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        if let Some(cmd) = compose_command(&ui) {
            send(&cx, &ui, cmd);
        }
    });
    let cx = ctx.clone();
    g.on_check_again(move || {
        let (Some(ui), Some(id)) = (cx.weak.upgrade(), undecided()) else { return };
        on_check(&cx, &ui, Command::CheckAgain { store: Book::Consulate, id, beside: None }, ui.global::<Strings>().get_cs_asked_again());
    });
    let cx = ctx.clone();
    g.on_confirm_release(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        if let Some(id) = to_release(&ui) {
            on_check(&cx, &ui, Command::CheckRelease { store: Book::Consulate, id, beside: None }, ui.global::<Strings>().get_cs_released());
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
        let Some((workspace, gen)) = revealing(&key) else { return };
        let (w, weak, key) = (cx.wallet.at(&workspace), cx.reply_target(), key.to_string());
        cx.rt.spawn(async move {
            let res = w.execute(Command::ConsulateKeyReveal { key: key.clone() }).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.unless_reopened() {
                    show_secret(&ui, &workspace, (&key, gen), res);
                    ui.global::<Consulate>().invoke_refresh();
                }
            });
        });
    });
    let cx = ctx.clone();
    wire_deposit(ui, move |mut d| {
        let (w, weak) = (cx.wallet.at(&d.workspace), cx.reply_target());
        cx.rt.spawn(async move {
            let res = d.run(|cmd| w.execute(cmd)).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.unless_reopened() {
                    d.done(&ui, res);
                    ui.global::<Consulate>().invoke_refresh();
                }
            });
        });
    });
}
