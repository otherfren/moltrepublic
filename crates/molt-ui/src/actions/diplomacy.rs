// SPDX-License-Identifier: GPL-3.0-or-later
//! The Diplomacy pane's wiring: its UI-local state lives here on the UI
//! thread; every push and every answer re-renders the `Diplomacy` global.

use std::cell::RefCell;
use std::future::Future;

use molt_core::diplomacy::{History, KeyReason, ModeValue, LIMIT_BYTES};
use molt_core::ext_store::{Book, ExtText, MemberSecret};
use molt_core::{Command, MoltError, Reply};
use slint::{ComponentHandle, Model as _};

use super::ext_files::{self, Draft, Target};
use crate::app::Ctx;
use crate::consulate::{mode_index, number};
use crate::dialog::Sent;
use crate::diplomacy::{can_end, is_dead, meant, puts_up, read_book, Basis, DiplomacyUi, MessageDraft, Query, Seats, Spot, Views, HISTORY, NEW_CONTACT, OUTBOX, RELAYS, RENAME, TALK};
use crate::ext_files::picture;
use crate::i18n::error_toast;
use crate::images::DecodedImage;
use crate::labels::unix_now;
use crate::models::{proposal_row_eq, sync_model, sync_rows, sync_strings};
use crate::surfaces::{to_proposal_row, SurfacesBundle};
use crate::{AppWindow, Diplomacy, DiplomacyTalk, Strings};


thread_local! {
    static STATE: RefCell<DiplomacyUi> = RefCell::new(DiplomacyUi::default());
}

/// Run `f` on the pane's state.
pub(crate) fn with<R>(f: impl FnOnce(&mut DiplomacyUi) -> R) -> R {
    STATE.with_borrow_mut(f)
}

/// What a refresh asks for.
pub(crate) struct Ask {
    gen: u64,
    workspace: String,
    at: Option<usize>,
    query: Query,
    selected: String,
}

impl Ask {
    #[cfg(test)]
    pub(crate) fn selected(&self) -> &str {
        &self.selected
    }

    pub(crate) fn of(st: &DiplomacyUi) -> Ask {
        let (query, selected) = st.spot().map(|s| (s.query.clone(), s.selected.clone())).unwrap_or_default();
        Ask { gen: st.asked, workspace: st.workspace.clone(), at: st.at(), query, selected }
    }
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
        return false;
    }
    put_by(&ui.global::<Diplomacy>());
    with(|st| st.enter(workspace));
    reset(ui);
    true
}

/// The mirror's entry: the switch, the partners, the open cards and who can
/// be reached.
pub(crate) fn apply(ui: &AppWindow, b: &SurfacesBundle) {
    let g = ui.global::<Diplomacy>();
    g.set_offered(molt_core::diplomacy::DIPLOMACY_READY);
    // of the republic left, still on its way
    if with(|st| st.session.as_ref().is_some_and(|s| *s != b.workspace)) {
        return;
    }
    enter(ui, &b.workspace);
    with(|st| {
        st.lang = b.lang;
        let mut facts = b.diplomacy.clone();
        let (read_at, book) = (facts.read_at, facts.book.take());
        if facts.mode.is_some_and(|m| m != ModeValue::Off) {
            (facts.read_at, facts.book) = (st.facts.read_at, st.facts.book.take());
            st.facts = facts;
            st.take_book(read_at, book);
        } else {
            (st.facts, st.book_failed) = (facts, false);
            (st.facts.read_at, st.facts.book) = (read_at, book);
        }
        st.seats = Seats {
            m: b.org_stats.threshold,
            all: b.members.iter().map(|m| (m.name.clone(), m.name == b.member || m.state == 0)).collect(),
        };
        st.pending = b.surfaces.iter().find(|s| s.key == "diplomacy").map(|s| s.pending.clone()).unwrap_or_default();
    });
    recheck(ui);
    let shown = ui.get_selected_surface() == "diplomacy";
    if shown {
        enter_view(ui, &ui.get_selected_view());
    }
    render(ui);
    if shown && b.diplomacy.mode.is_some_and(|m| m != ModeValue::Off) {
        g.invoke_refresh();
    }
}

/// The dialog that asks whether to release a text; reached by hand alone, like
/// the Consulate's.
const RELEASE: i32 = 17;

/// What the open dialog rests on changed: a comparison starts over with what is
/// there now, an end is not proposed.
fn recheck(ui: &AppWindow) {
    let g = &ui.global::<Diplomacy>();
    let form = g.get_form();
    // nothing is left to release
    if form == RELEASE && !with(|st| st.dialogs.busy() || st.undecided(&st.about)) {
        return outdated(ui, true);
    }
    // what is under way was checked on its way out
    if !(form == 5 || puts_up(form)) || with(|st| st.dialogs.busy()) {
        return;
    }
    let Some((was, now)) = with(|st| {
        let was = st.basis.clone()?;
        let now = was.now(st.facts.book.as_ref()?);
        Some((was, now))
    }) else {
        return;
    };
    if now.as_ref() != Some(&was) {
        let Some(now) = now.filter(|now| form != 5 && now.same_contact(&was)) else { return outdated(ui, true) };
        if !now.same_but_vote(&was) {
            let numbers = (&now.fingerprint, &now.new) != (&was.fingerprint, &was.new);
            g.set_form_print("".into());
            g.set_form_note(with(|st| if numbers && !matches!(form, RENAME | RELAYS) { st.lex().dp_fp_changed } else { st.lex().dp_look_again }).into());
        }
        with(|st| st.basis = Some(now));
    }
    print_typed(g);
}

/// What the open dialog on a contact offers, and what stands in its way.
fn show_choice(g: &Diplomacy<'_>, st: &DiplomacyUi) {
    let (name, typed) = (g.get_form_name(), g.get_form_print());
    sync_rows(&g.get_form_relays(), st.relay_rows(&typed), |m| g.set_form_relays(m));
    g.set_form_block(st.form_block(&name, &typed).into());
    g.set_form_voted(st.basis.as_ref().is_some_and(Basis::voted));
}

fn print_typed(g: &Diplomacy<'_>) {
    let typed = g.get_form_print();
    let (line, fits) = with(|st| st.fit(&typed));
    g.set_form_fit(line.into());
    g.set_form_fits(fits);
    with(|st| show_choice(g, st));
}

/// A milestone's action.
fn step(ui: &AppWindow, act: &str) {
    let g = ui.global::<Diplomacy>();
    let view = |v: &str| ui.invoke_select_view("diplomacy".into(), v.into());
    match act.split_once(':').unwrap_or((act, "")) {
        ("vote", _) => {
            // from a dialog too
            if g.get_form() != 0 {
                put_by(&g);
                close_form(ui);
            }
            view("proposals");
        }
        ("dao", _) => {
            g.set_tab(1);
            view("contacts");
        }
        ("pick", id) => show_partner(ui, id),
        ("form", n) => open_form(ui, n.parse().unwrap_or_default(), ""),
        ("link", _) => g.invoke_make_link(),
        ("import", _) => open_form(ui, 1, ""),
        ("write", to) => open_form(ui, 13, to),
        ("book", _) => {
            g.set_tab(0);
            view("contacts");
        }
        ("reset", _) => reset_filter(ui),
        ("retry", _) => {
            with(|st| {
                st.book_failed = false;
                if let Some(s) = st.spot_mut() {
                    (s.failed, s.item_failed) = (false, false);
                }
            });
            render(ui);
            g.invoke_refresh();
        }
        _ => {}
    }
}

/// The address book at this partner or draft.
fn show_partner(ui: &AppWindow, id: &str) {
    ui.global::<Diplomacy>().set_tab(0);
    pick(ui, id);
    ui.invoke_select_view("diplomacy".into(), "contacts".into());
}

/// Another republic: nothing typed or filtered here belongs to it.
fn reset(ui: &AppWindow) {
    let g = ui.global::<Diplomacy>();
    g.set_tab(0);
    g.set_hints_open(false);
    g.set_book_y(0.0);
    g.set_partner_y(0.0);
    g.set_talks_y(0.0);
    g.set_channel("".into());
    close_form(ui);
    show_spot(&g);
}

/// Remembers where the list on screen stands.
fn leave(g: &Diplomacy<'_>) {
    with(|st| {
        if let Some(s) = st.spot_mut() {
            (s.list_y, s.detail_y) = (g.get_list_y(), g.get_detail_y());
        }
    });
}

/// Puts the filter and the scroll of the list now on screen there.
fn show_spot(g: &Diplomacy<'_>) {
    with(|st| {
        let none = Spot::default();
        let s = st.spot().unwrap_or(&none);
        g.set_search(s.query.search.as_str().into());
        g.set_oldest_first(s.query.oldest_first);
        g.set_list_y(s.list_y);
        g.set_detail_y(s.detail_y);
    });
}

/// The nav shows `view`; a history lies only over the view it came from.
fn enter_view(ui: &AppWindow, view: &str) -> bool {
    if with(|st| st.view == view) {
        return false;
    }
    let g = ui.global::<Diplomacy>();
    leave(&g);
    with(|st| {
        st.view = view.to_string();
        st.in_history = false;
    });
    show_spot(&g);
    true
}

pub(crate) fn entered(ui: &AppWindow, view: &str) {
    // the pane on its way out sees the next surface's view
    if ui.get_selected_surface() == "diplomacy" && enter_view(ui, view) {
        render(ui);
        ui.global::<Diplomacy>().invoke_refresh();
    }
}

/// Re-render the global from the state.
pub(crate) fn render(ui: &AppWindow) {
    let g = ui.global::<Diplomacy>();
    let now = unix_now();
    with(|st| {
        let l = st.lex();
        let n = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
        g.set_mode(mode_index(st.facts.mode));
        form_whys(&g, st);
        show_choice(&g, st);
        g.set_synced(st.synced());
        g.set_key_loss(st.facts.loss(st.lang, (st.seats.m, st.seats.all.len())).into());
        let talking = st.at() == Some(TALK);
        g.set_talking(talking);
        g.set_talk(st.talks.peer.as_str().into());
        let talks = st.talk_rows(now);
        g.set_talk_row(talks.iter().find(|t| t.id == st.talks.peer.as_str()).cloned().unwrap_or_else(|| DiplomacyTalk {
            name: st.facts.name_of(&st.talks.peer).into(),
            ..DiplomacyTalk::default()
        }));
        sync_rows(&g.get_talks(), talks, |m| g.set_talks(m));
        g.set_news(talking && st.spot().is_some_and(|s| s.news));
        g.set_write_why(st.write_why(st.spot().and_then(|s| s.query.peer.as_deref())).into());
        let empty = st.empty();
        g.set_empty(empty.text.into());
        g.set_empty_label(empty.label.into());
        g.set_empty_act(empty.act.into());
        g.set_empty_steps(empty.steps);
        g.set_stale(st.spot().is_some_and(|s| s.failed && s.list.as_ref().is_some_and(|v| !v.rows.is_empty())));
        g.set_item_failed(st.spot().is_some_and(|s| s.item_failed));
        g.set_booked(st.facts.book.is_some());
        g.set_book_failed(st.book_failed);
        g.set_unread(match st.unread.len() {
            0 => "".into(),
            1 => l.dp_unread_1.into(),
            n => l.dp_unread_n.replacen("{}", &n.to_string(), 1).into(),
        });
        let hints = st.hints();
        g.set_more_hints(l.dp_more_hints.replacen("{}", &hints.len().saturating_sub(1).to_string(), 1).into());
        sync_strings(&g.get_hints(), &hints, |m| g.set_hints(m));
        sync_strings(&g.get_key_waits(), &st.key_waits(), |m| g.set_key_waits(m));
        sync_strings(&g.get_settling(), &st.facts.settling, |m| g.set_settling(m));

        g.set_history(st.in_history);
        let peer = st.spots[HISTORY].query.peer.as_deref().unwrap_or_default();
        g.set_history_title(l.dp_history_with.replacen("{}", &st.facts.name_of(peer), 1).into());
        g.set_history_peer(peer.into());
        let (names, ids, at) = st.partners();
        sync_strings(&g.get_partner_ids(), &ids, |m| g.set_partner_ids(m));
        sync_strings(&g.get_partner_names(), &names, |m| g.set_partner_names(m));
        g.set_partner_index(n(at));
        let list = st.spot().and_then(|s| s.list.as_ref());
        g.set_loaded(list.is_some());
        let rows = list.iter().flat_map(|v| &v.rows).map(|m| st.row(m, now)).collect();
        sync_rows(&g.get_rows(), rows, |m| g.set_rows(m));
        g.set_page(list.map_or(1, |v| n(v.page).saturating_add(1)));
        g.set_pages(list.map_or(1, |v| n(v.pages)));
        g.set_range(st.range().into());

        let spot = st.spot();
        let item = spot.and_then(|s| s.item.as_ref());
        g.set_selected(spot.map(|s| s.selected.as_str()).unwrap_or_default().into());
        g.set_present(item.is_some());
        g.set_trouble(spot.map(|s| s.trouble.as_str()).unwrap_or_default().into());
        g.set_item(item.map(|m| st.row(m, now)).unwrap_or_default());
        let (stages, next, waits) = st.progress();
        sync_rows(&g.get_stages(), stages, |m| g.set_stages(m));
        g.set_next(next.into());
        g.set_dead_end(st.dead_end().into());
        sync_strings(&g.get_item_waits(), &waits, |m| g.set_item_waits(m));
        g.set_by(item.and_then(|m| m.by.as_deref()).unwrap_or_default().into());
        g.set_answers(item.and_then(|m| m.reply_to.as_deref()).unwrap_or_default().into());
        let (text, json) = st.body();
        g.set_text(text.into());
        g.set_json(json.into());
        g.set_hidden_chars(st.body_hides());
        sync_rows(&g.get_files(), st.files(), |m| g.set_files(m));
        g.set_reply_why(item.map_or("", |m| st.write_why(Some(&m.peer))).into());
        g.set_form_answered(st.answers_again());
        g.set_can_cancel(st.can_cancel());
        let cards = st.cards().iter().map(to_proposal_row).collect();
        sync_model(&g.get_cards(), cards, proposal_row_eq, |m| g.set_cards(m));

        sync_rows(&g.get_contacts(), st.contacts(), |m| g.set_contacts(m));
        g.set_setup(st.setup().into());
        sync_rows(&g.get_steps(), st.steps(), |m| g.set_steps(m));
        g.set_links(st.links().into());
        let chosen = st.chosen();
        g.set_chosen(st.chosen.as_str().into());
        g.set_chosen_present(chosen.is_some());
        let c = chosen.unwrap_or_default();
        g.set_partner(c.row);
        g.set_claims(c.claims.into());
        g.set_claims_hidden_chars(c.claims_hidden);
        sync_rows(&g.get_prints(), c.prints, |m| g.set_prints(m));
        g.set_many_prints(c.many);
        let (number, why) = c.read_out.unwrap_or_default();
        g.set_read_out(number);
        g.set_read_out_why(why.into());
        sync_strings(&g.get_notes(), &c.notes, |m| g.set_notes(m));
        sync_strings(&g.get_limit_notes(), &c.limit_notes, |m| g.set_limit_notes(m));
        g.set_relays(c.relays.into());
        g.set_no_relay(c.no_relay);
        g.set_limit(c.limit.into());
        g.set_can_write(c.can_write);
        g.set_can_verify(c.can_verify);
        g.set_can_limit(c.can_limit);
        g.set_can_end(c.can_end);
        g.set_unlisted(c.unlisted);
        g.set_dead(c.dead);
        g.set_can_anew(c.can_anew);
        g.set_can_purge(c.can_purge);
        g.set_name_why(c.name_why.into());
        g.set_relays_why(c.relays_why.into());
        g.set_voted(c.voted);

        st.own_key();
        let link = st.talks.links.first();
        g.set_link(link.map(|i| i.link.0.as_str()).unwrap_or_default().into());
        g.set_link_print(link.map(|i| i.print.as_str()).unwrap_or_default().into());
        g.set_link_renewed(link.is_some_and(|i| st.renewed(i)));
        g.set_own_print(st.facts.book.as_ref().and_then(|b| b.own_fingerprint.as_deref()).unwrap_or_default().into());
        g.set_old_print(st.facts.book.as_ref().and_then(|b| b.old_fingerprint.as_deref()).unwrap_or_default().into());
        let key = st.key();
        g.set_key_line(key.line.into());
        g.set_key_bad(key.bad);
        g.set_key_running(key.running);
        g.set_key_trouble(key.trouble.into());
        g.set_key_create(key.create.is_some());
        g.set_key_renew(key.can_renew);
        g.set_key_fault(key.fault.into());
        g.set_key_shares(key.shares.into());
        sync_rows(&g.get_seats(), st.seat_rows(), |m| g.set_seats(m));
        let (name, desc) = st.profile();
        g.set_profile_name(name.into());
        g.set_profile_desc(desc.into());
        g.set_profile_hidden_chars(st.profile_hides());
        g.set_profile_logo(st.shows_logo());
        g.set_profile_logo_note(st.logo_note().into());
    });
    ext_files::refresh(ui);
}

/// The next refresh's question.
pub(crate) fn ask(ui: &AppWindow) -> Ask {
    let end = at_end(ui);
    with(|st| {
        if let Some(s) = st.spot_mut().filter(|_| end.is_some()) {
            if s.to_end || end == Some(true) {
                s.follow = true;
                s.query.page = usize::MAX;
            } else {
                s.hold();
                s.follow = false;
            }
        }
        st.asked += 1;
        Ask::of(st)
    })
}

/// Take a refresh's answer and render it.
pub(crate) fn land(ui: &AppWindow, a: &Ask, v: Views) {
    if at_end(ui) == Some(false) {
        with(|st| st.spot_mut().map(Spot::hold));
    }
    let (landed, jump) = with(|st| if st.workspace == a.workspace { st.land(a.gen, a.at, &a.query, &a.selected, v) } else { (false, false) });
    if !landed {
        return;
    }
    recheck(ui);
    render(ui);
    if with(|st| st.spot_mut().is_some_and(|s| std::mem::take(&mut s.again))) {
        ui.global::<Diplomacy>().invoke_refresh();
    }
    if jump {
        reveal(ui);
    } else if with(|st| st.at() == Some(TALK) && st.spot().is_some_and(|s| s.follow && !s.failed)) {
        show_end(ui);
    }
}

/// Whether the conversation on screen stands at its last message; `None` =
/// none does.
fn at_end(ui: &AppWindow) -> Option<bool> {
    let g = ui.global::<Diplomacy>();
    with(|st| {
        let s = st.spot().filter(|_| st.at() == Some(TALK))?;
        let Some(v) = s.list.as_ref() else { return Some(s.to_end) };
        let all = height(ui, v.rows.len());
        // a turned page is not here yet
        let here = s.query.page >= v.page;
        Some(here && v.page + 1 >= v.pages && g.get_list_room() - g.get_list_y() + height(ui, 1) / 2.0 >= all)
    })
}

fn height(ui: &AppWindow, rows: usize) -> f32 {
    // no list has 2^24 rows
    #[allow(clippy::cast_precision_loss)]
    let rows = rows as f32;
    rows * ui.global::<Diplomacy>().get_row_h()
}

fn show_end(ui: &AppWindow) {
    let g = ui.global::<Diplomacy>();
    let rows = with(|st| st.spot().and_then(|s| s.list.as_ref()).map_or(0, |v| v.rows.len()));
    g.set_list_y(-(height(ui, rows) - g.get_list_room()).max(0.0));
    let y = g.get_list_y();
    with(|st| {
        if let Some(s) = st.spot_mut() {
            s.end_y = Some(y);
        }
    });
}

/// The pager came or went: what stood at the end still does.
fn resized(ui: &AppWindow) {
    let y = ui.global::<Diplomacy>().get_list_y();
    if with(|st| st.at() == Some(TALK) && st.spot().is_some_and(|s| s.follow && s.end_y == Some(y))) {
        show_end(ui);
    }
}

/// Scrolls the selected row into view.
fn reveal(ui: &AppWindow) {
    let g = ui.global::<Diplomacy>();
    let found = with(|st| {
        let s = st.spot()?;
        let rows = &s.list.as_ref()?.rows;
        Some((rows.iter().position(|m| m.id == s.selected)?, rows.len()))
    });
    let Some((at, rows)) = found else { return };
    let (top, all) = (height(ui, at.saturating_sub(2)), height(ui, rows));
    g.set_list_y(-top.min((all - g.get_list_room()).max(0.0)));
}

/// As many reads for one partner as for a hundred.
pub(crate) async fn read<F>(a: &Ask, exec: impl Fn(Command) -> F) -> Views
where
    F: Future<Output = Result<Reply, MoltError>>,
{
    let mut v = Views::default();
    if let Some(at) = a.at {
        // first: reading it takes its mark off
        if !a.selected.is_empty() {
            v.item = match exec(Command::DiplomacyRead { id: a.selected.clone() }).await {
                Ok(Reply::DiplomacyMessage(m)) => Some(Ok(*m)),
                Err(e) => Some(Err(e)),
                _ => None,
            };
        }
        let q = a.query.clone();
        let list = Command::DiplomacyList {
            folder: DiplomacyUi::folder(at),
            peer: q.peer,
            search: q.search,
            oldest_first: q.oldest_first,
            around: q.around,
            page: q.page,
        };
        match exec(list).await {
            Ok(Reply::DiplomacyList(m)) => v.list = Some(*m),
            _ => v.failed = true,
        }
    }
    (v.read_at, v.book, v.unread) = read_book(exec, true).await;
    v.book_failed = v.book.is_none();
    v
}

/// The filter row changed: the first page of the new question.
pub(crate) fn asked(ui: &AppWindow) {
    let g = ui.global::<Diplomacy>();
    g.set_list_y(0.0);
    with(|st| {
        let (_, ids, _) = st.partners();
        let picked = usize::try_from(g.get_partner_index()).ok().and_then(|i| ids.get(i)).filter(|p| !p.is_empty()).cloned();
        let talk = st.at() == Some(TALK);
        let history = st.in_history || talk;
        if let Some(s) = st.spot_mut() {
            (s.to_end, s.known) = (talk, 0);
            if !history && s.query.peer != picked {
                // nothing of the last partner's stands under another name
                choose(s, "");
                (s.list, s.detail_y) = (None, 0.0);
            }
            s.query = Query {
                peer: if history { s.query.peer.take() } else { picked },
                search: g.get_search().to_string(),
                oldest_first: talk || g.get_oldest_first(),
                around: None,
                page: 0,
            };
        }
    });
    g.set_detail_y(with(|st| st.spot().map_or(0.0, |s| s.detail_y)));
    render(ui);
    g.invoke_refresh();
}

/// Turn the page by `by`.
pub(crate) fn turn(ui: &AppWindow, by: i32) {
    let moved = with(|st| {
        let Some(s) = st.spot_mut() else { return false };
        // from the page on screen: the engine clamps one past the end
        let (at, last) = s.list.as_ref().map_or((0, 0), |v| (v.page, v.pages.saturating_sub(1)));
        let to = if by < 0 { at.saturating_sub(1) } else { (at + 1).min(last) };
        s.query.around = None;
        std::mem::replace(&mut s.query.page, to) != to
    });
    if moved {
        let g = ui.global::<Diplomacy>();
        g.set_list_y(0.0);
        g.invoke_refresh();
    }
}

fn choose(s: &mut Spot, id: &str) {
    s.selected = id.to_string();
    (s.item, s.trouble, s.item_failed) = (None, String::new(), false);
}

pub(crate) fn select(ui: &AppWindow, id: &str) {
    let changed = with(|st| {
        let Some(s) = st.spot_mut().filter(|s| s.selected != id) else { return false };
        choose(s, id);
        true
    });
    if changed {
        let g = ui.global::<Diplomacy>();
        g.set_detail_y(0.0);
        render(ui);
        g.invoke_refresh();
    }
}

/// The conversation with `peer` as it was left, at its end at first; "" goes
/// back to the list.
pub(crate) fn open_talk(ui: &AppWindow, peer: &str) {
    let g = ui.global::<Diplomacy>();
    leave(&g);
    with(|st| {
        st.talks.peer = peer.to_string();
        if !peer.is_empty() {
            st.talks.spots.entry(peer.to_string()).or_insert_with(|| Spot {
                query: Query { peer: Some(peer.to_string()), oldest_first: true, ..Query::default() },
                to_end: true,
                ..Spot::default()
            });
        }
    });
    show_spot(&g);
    render(ui);
    g.invoke_refresh();
}

fn to_end(ui: &AppWindow) {
    with(|st| {
        if let Some(s) = st.spot_mut() {
            s.to_end = true;
        }
    });
    ui.global::<Diplomacy>().invoke_refresh();
}

/// Drops the search and the filter; the order stays.
fn reset_filter(ui: &AppWindow) {
    let g = ui.global::<Diplomacy>();
    g.set_search("".into());
    g.set_partner_index(0);
    asked(ui);
}

/// The conversation with `peer`, at a message of it.
pub(crate) fn open_history(ui: &AppWindow, peer: &str, at: &str) {
    let g = ui.global::<Diplomacy>();
    leave(&g);
    with(|st| {
        let peer = if peer.is_empty() { st.spot().and_then(|s| s.item.as_ref()).map(|m| m.peer.clone()) } else { Some(peer.to_string()) };
        let Some(peer) = peer else { return };
        let around = (!at.is_empty()).then(|| at.to_string());
        let mut s = Spot { query: Query { peer: Some(peer), around, ..Query::default() }, ..Spot::default() };
        choose(&mut s, at);
        st.spots[HISTORY] = s;
        st.in_history = true;
    });
    show_spot(&g);
    render(ui);
    g.invoke_refresh();
}

/// Back to the list, or the address book, as it was left.
pub(crate) fn close_history(ui: &AppWindow) {
    let g = ui.global::<Diplomacy>();
    with(|st| st.in_history = false);
    show_spot(&g);
    render(ui);
    g.invoke_refresh();
}

/// A vote's message in the outbox.
pub(crate) fn open_card(ui: &AppWindow, id: &str) {
    enter_view(ui, "outbox");
    with(|st| {
        st.in_history = false;
        let s = &mut st.spots[OUTBOX];
        s.query = Query { around: Some(id.to_string()), ..Query::default() };
        choose(s, id);
    });
    show_spot(&ui.global::<Diplomacy>());
    render(ui);
    ui.invoke_select_view("diplomacy".into(), "outbox".into());
    ui.global::<Diplomacy>().invoke_refresh();
}

/// The vote's chat; it offers the way back.
fn discuss(ui: &AppWindow, id: i32) {
    let channel = format!("patch:{id}");
    ui.global::<Diplomacy>().set_channel(channel.as_str().into());
    ui.invoke_select_view("chat".into(), "today".into());
    ui.invoke_select_channel(channel.into());
}

/// Back from the chat to where it was opened.
pub(crate) fn back(ui: &AppWindow) {
    ui.global::<Diplomacy>().set_channel("".into());
    ui.invoke_select_view("diplomacy".into(), with(|st| st.view.clone()).into());
}

pub(crate) fn pick(ui: &AppWindow, id: &str) {
    if with(|st| std::mem::replace(&mut st.chosen, id.to_string()) != id) {
        ui.global::<Diplomacy>().set_partner_y(0.0);
        render(ui);
    }
}

/// Keeps what was written for its partner, and only for that one.
fn put_by(g: &Diplomacy<'_>) {
    if g.get_form() != 13 {
        return;
    }
    let (text, json) = (g.get_form_text().to_string(), g.get_form_json().to_string());
    with(|st| {
        let Some(of) = st.draft_of.clone() else { return };
        let written = (of, (text, json));
        let empty = written.1 == Default::default()
            && ext_files::of(&file_draft(&st.workspace, written.0.clone())).is_empty();
        if empty || st.consumed.as_ref() == Some(&written) {
            st.talks.drafts.remove(&written.0);
        } else if !st.talks.drafts.get(&written.0).is_some_and(|d| d.draft == written.1) {
            st.talks.drafts.insert(written.0, st.dialogs.snapshot(written.1));
        }
    });
}

/// Another recipient was chosen: what was written stays with the one before,
/// or goes along if there was none.
fn recipient(ui: &AppWindow) {
    let g = &ui.global::<Diplomacy>();
    if g.get_form() != 13 {
        return;
    }
    put_by(g);
    let typed = (g.get_form_text().to_string(), g.get_form_json().to_string());
    let there = with(|st| {
        let to = usize::try_from(g.get_form_pick()).ok().and_then(|i| st.write_to.get(i)).cloned()?;
        st.readdress(&to, typed)
    });
    if let Some(((text, json), apart)) = there {
        g.set_form_text(text.into());
        g.set_form_json(json.into());
        g.set_form_note(if apart { with(|st| st.lex().dp_json_apart) } else { "" }.into());
    }
    ext_files::refresh(ui);
}

fn close_form(ui: &AppWindow) {
    let g = &ui.global::<Diplomacy>();
    g.set_form(0);
    for set in [
        Diplomacy::set_form_title,
        Diplomacy::set_form_body,
        Diplomacy::set_form_claims,
        Diplomacy::set_form_name,
        Diplomacy::set_form_print,
        Diplomacy::set_form_fit,
        Diplomacy::set_form_note,
        Diplomacy::set_form_text,
        Diplomacy::set_form_json,
        Diplomacy::set_form_number,
    ] {
        set(g, "".into());
    }
    g.set_form_pick(0);
    g.set_form_fixed(false);
    g.set_form_pick_first(false);
    g.set_form_bad(false);
    g.set_form_answered(false);
    g.set_form_logo(false);
    with(|st| {
        st.about.clear();
        st.basis = None;
        st.relay_picks.clear();
        st.draft_of = None;
        st.dialogs.close();
        st.consumed = None;
        show_choice(g, st);
    });
    g.set_busy(with(|st| st.dialogs.busy()));
    ext_files::refresh(ui);
}

/// Whom the open dialog's files go to; `None` = nobody yet.
pub(crate) fn file_target(ui: &AppWindow) -> Option<Target> {
    let g = ui.global::<Diplomacy>();
    if g.get_form() != 13 {
        return None;
    }
    let beside = [g.get_form_text(), g.get_form_json()].iter().map(|t| t.len() as u64).sum();
    with(|st| {
        let (peer, about) = st.draft_of.clone().filter(|(peer, _)| !peer.is_empty())?;
        // unread, the book says nothing against them; the engine does
        let c = st.facts.book.iter().flat_map(|b| &b.contacts).find(|c| c.peer == peer);
        let (limit, takes) = c.map_or((None, true), |c| (c.limit.map(u64::from), c.takes_files));
        Some(Target { draft: file_draft(&st.workspace, (peer, about)), limit, takes, beside })
    })
}

fn file_draft(workspace: &str, (to, about): (String, String)) -> Draft {
    Draft { workspace: workspace.to_string(), store: Book::Diplomacy, to, about }
}

/// Why nothing can go to a recipient the writing dialog offers.
fn form_whys(g: &Diplomacy<'_>, st: &DiplomacyUi) {
    let whys: Vec<String> = st.write_to.iter().map(|p| if p.is_empty() { "" } else { st.write_why(Some(p)) }.to_string()).collect();
    sync_strings(&g.get_form_whys(), &whys, |m| g.set_form_whys(m));
}

/// Fill a dialog and open it; `about` is a partner, a draft or a message.
pub(crate) fn open_form(ui: &AppWindow, form: i32, about: &str) {
    let g = ui.global::<Diplomacy>();
    if g.get_form() != 0 || (form == 13 && !ui.global::<crate::WikiState>().get_cards_current()) {
        return;
    }
    close_form(ui);
    let ready = with(|st| {
        let l = st.lex();
        let name = st.facts.name_of(about);
        let set = |title: &str, body: &str| {
            g.set_form_title(title.into());
            g.set_form_body(body.into());
        };
        match form {
            1 => set(l.dp_link_import, ""),
            2 => {
                let Some(d) = st.draft(about) else { return false };
                set(l.dp_propose_contact, "");
                g.set_form_claims(l.dp_calls.replacen("{}", &crate::consulate::one_line(&d.external.name), 1).into());
            }
            3 => set(l.dp_verify, &name),
            4 => set(l.dp_limit, &name),
            5 => {
                let Some(c) = st.contact(about).filter(|c| can_end(c)) else { return false };
                let dead = is_dead(c);
                let (title, body) = if dead { (l.dp_check_conn, l.dp_check_body) } else { (l.dp_end, l.dp_end_body) };
                set(&format!("{title} - {name}"), body);
            }
            6 => set(&format!("{} - {name}", l.dp_delete), l.dp_delete_body),
            7 => {
                set(l.dp_profile, "");
                let (name, desc) = st.profile();
                g.set_form_name(name.into());
                g.set_form_text(desc.into());
                g.set_form_logo(st.shows_logo());
            }
            8 => set(if st.key().running { l.dp_key_again } else { l.dp_key_create }, l.dp_key_open),
            9 => set(l.dp_key_renew, l.dp_key_open),
            10 => set(l.dp_key_stolen, l.dp_key_stolen_body),
            11 => set(l.dp_key_restart, l.dp_key_restart_body),
            12 => set(l.dp_t_off, l.dp_off_body),
            13 => {
                // `about`: "" = to whom is still open, a partner, or the message answered
                let answered = st.spot().and_then(|s| s.item.as_ref()).filter(|m| m.id == about).map(|m| (m.peer.clone(), crate::diplomacy::start_of(m)));
                // whose messages are shown names the partner, or being the only one
                let named = || {
                    let shown = st.spot().and_then(|s| s.query.peer.clone());
                    shown.or_else(|| st.recipients(None).0.into_iter().next().filter(|p| !p.is_empty()))
                };
                let to = answered.as_ref().map(|(p, _)| p.clone()).or(Some(about.to_string()).filter(|a| !a.is_empty())).or_else(named);
                let (ids, names) = st.recipients(to.as_deref());
                if ids.is_empty() {
                    return false;
                }
                sync_strings(&g.get_form_names(), &names, |m| g.set_form_names(m));
                g.set_form_pick_first(ids.len() > 1);
                g.set_form_fixed(to.is_some());
                let name = if to.is_some() { names[0].as_str() } else { "" };
                match &answered {
                    Some((_, said)) => {
                        set(l.dp_reply, name);
                        g.set_form_claims(format!("{}: {said}", l.dp_partner_wrote).into());
                    }
                    None => set(l.dp_new_message, name),
                }
                st.write_to = ids;
                form_whys(&g, st);
                let of = (to.unwrap_or_default(), if answered.is_some() { about.to_string() } else { String::new() });
                if let Some(Sent { draft: (text, json), .. }) = st.talks.drafts.get(&of) {
                    g.set_form_text(text.as_str().into());
                    g.set_form_json(json.as_str().into());
                }
                st.draft_of = Some(of);
            }
            RENAME | RELAYS => {
                if !st.can_edit(about, form) {
                    return false;
                }
                let (title, body) = if form == RENAME { (l.dp_name_propose, l.dp_name_body) } else { (l.dp_relays_propose, l.dp_relays_body) };
                set(&format!("{title} - {name}"), body);
                if let Some(c) = st.contact(about).filter(|_| form == RENAME) {
                    g.set_form_name(c.name.as_str().into());
                }
            }
            14 => set(l.dp_take_back, st.spot().and_then(|s| s.item.as_ref()).map(crate::diplomacy::start_of).unwrap_or_default().as_str()),
            RELEASE => {
                if !st.undecided(about) {
                    return false;
                }
                set(l.cs_release_title, l.cs_release_body);
            }
            _ => return false,
        }
        st.about = about.to_string();
        st.basis = st.facts.book.as_ref().and_then(|b| Basis::of(b, about, form));
        g.set_form_answered(st.answers_again());
        true
    });
    if ready {
        with(|st| st.dialogs.open());
        g.set_busy(false);
        with(|st| show_choice(&g, st));
        g.set_form(form);
        ext_files::refresh(ui);
    }
}

/// The dialog as a command; `Err` = a field is no usable number.
pub(crate) fn form_command(ui: &AppWindow) -> Result<Command, ()> {
    let g = &ui.global::<Diplomacy>();
    let files = file_target(ui).map(|t| ext_files::of(&t.draft)).unwrap_or_default();
    let part = |t: slint::SharedString| (!t.trim().is_empty()).then(|| ExtText(t.to_string()));
    with(|st| {
        let about = st.about.clone();
        Ok(match g.get_form() {
            1 => Command::DiplomacyLinkImport { link: MemberSecret(g.get_form_text().trim().to_string()) },
            form if puts_up(form) => {
                let b = st.basis.as_ref().ok_or(())?;
                let typed = g.get_form_print().to_string();
                Command::DiplomacyContactPropose {
                    draft: about,
                    // these two change no key: it is the one voted on before
                    fingerprint: if matches!(form, RENAME | RELAYS) { b.fingerprint.clone() } else { typed.clone() },
                    name: matches!(form, NEW_CONTACT | RENAME).then(|| g.get_form_name().trim().to_string()),
                    // none would stand for all of them
                    relays: if form == RENAME { b.relays.clone() } else { st.relays_on(&typed) },
                    rev: b.rev(),
                }
            }
            4 => {
                let kb = number(&g.get_form_number())?.ok_or(())?;
                let bytes = kb.checked_mul(1_000).filter(|b| LIMIT_BYTES.contains(b)).ok_or(())?;
                Command::DiplomacyLimit { peer: about, bytes }
            }
            5 => {
                let history = if g.get_form_pick() == 1 { History::Delete } else { History::Keep };
                Command::DiplomacySeparate { peer: about, history }
            }
            6 => Command::DiplomacyPurge { peer: about },
            7 => Command::DiplomacyProfile { name: g.get_form_name().trim().to_string(), desc: g.get_form_text().trim().to_string(), logo: Some(g.get_form_logo()) },
            8 => Command::DiplomacyKeyInit { reason: st.key().create.ok_or(())? },
            9 => Command::DiplomacyKeyInit { reason: KeyReason::Planned },
            10 => Command::DiplomacyKeyInit { reason: KeyReason::Compromise },
            11 => Command::DiplomacyKeyRestart { confirm: true },
            12 => Command::DiplomacyMode { value: ModeValue::Off },
            13 => {
                let peer = usize::try_from(g.get_form_pick()).ok().and_then(|i| st.write_to.get(i)).filter(|p| !p.is_empty()).ok_or(())?.clone();
                let reply_to = (!about.is_empty() && !st.write_to.contains(&about)).then_some(about);
                Command::DiplomacyMessage { peer, text: part(g.get_form_text()), json: part(g.get_form_json()), files, reply_to }
            }
            14 => Command::DiplomacyCancel { id: about },
            RELEASE => {
                let (id, beside) = meant(&about);
                Command::CheckRelease { store: Book::Diplomacy, id, beside }
            }
            _ => return Err(()),
        })
    })
}

/// What a dialog rested on is otherwise by now: nothing is proposed. `open`:
/// it is the one on screen.
fn outdated(ui: &AppWindow, open: bool) {
    if open {
        close_form(ui);
    }
    ui.invoke_show_toast_error(with(|st| st.lex().dp_changed).into());
}

/// The open dialog, ready to send.
pub(crate) struct Sending {
    pub(crate) cmd: Command,
    /// Asked again right before the command goes out.
    basis: Option<Basis>,
    form: i32,
    sent: Sent,
    workspace: String,
    /// Whose draft it sends, and that draft.
    draft: Option<((String, String), MessageDraft)>,
    opening: crate::node::Opening,
}

/// The dialog was confirmed; `None` = a field is wrong, or one is under way.
pub(crate) fn confirm(ui: &AppWindow) -> Option<Sending> {
    let g = ui.global::<Diplomacy>();
    if with(|st| !st.form_block(&g.get_form_name(), &g.get_form_print()).is_empty()) {
        return None;
    }
    match form_command(ui) {
        Ok(cmd) => sending(ui, cmd),
        Err(()) => {
            g.set_form_bad(true);
            None
        }
    }
}

fn fields(ui: &AppWindow) -> Vec<String> {
    let g = ui.global::<Diplomacy>();
    let files = file_target(ui).map(|t| ext_files::of(&t.draft)).unwrap_or_default();
    let texts = [g.get_form_text(), g.get_form_json(), g.get_form_name(), g.get_form_print(), g.get_form_number()];
    let relays = g.get_form_relays().iter().filter(|r| r.on).map(|r| r.url.to_string()).collect::<Vec<_>>().join(" ");
    texts.iter().map(|t| t.to_string()).chain([g.get_form_pick().to_string(), relays, g.get_form_logo().to_string()]).chain(files.into_iter().map(|f| f.sha256)).collect()
}

fn sending(ui: &AppWindow, cmd: Command) -> Option<Sending> {
    let g = &ui.global::<Diplomacy>();
    let fields = fields(ui);
    let sent = with(|st| st.dialogs.send(fields))?;
    g.set_busy(true);
    let rests = matches!(cmd, Command::DiplomacySeparate { .. } | Command::DiplomacyContactPropose { .. });
    let written = (g.get_form_text().to_string(), g.get_form_json().to_string());
    Some(with(|st| Sending {
        cmd,
        basis: st.basis.clone().filter(|_| rests),
        form: g.get_form(),
        sent,
        workspace: st.workspace.clone(),
        opening: crate::node::Opening::of(ui),
        draft: st.draft_of.clone().map(|of| {
            let draft = st.dialogs.snapshot(written);
            st.talks.drafts.insert(of.clone(), draft.clone());
            (of, draft)
        }),
    }))
}

/// `None`: what the dialog showed is otherwise by now.
pub(crate) async fn run<F>(s: &Sending, exec: impl Fn(Command) -> F) -> Option<Result<Reply, MoltError>>
where
    F: Future<Output = Result<Reply, MoltError>>,
{
    if let Some(b) = &s.basis {
        match exec(Command::DiplomacyContacts).await {
            Ok(Reply::DiplomacyContacts(now)) if b.stands(&now) => {}
            Ok(_) => return None,
            Err(e) => return Some(Err(e)),
        }
    }
    Some(exec(s.cmd.clone()).await)
}

/// The engine's word on what a dialog sent. Accepted closes that dialog, unless
/// it was written in since; a refusal keeps what was typed.
pub(crate) fn answered(ui: &AppWindow, s: &Sending, res: Option<Result<Reply, MoltError>>) {
    let fields = fields(ui);
    let here = s.opening.finish_draft(ui, || {
        if let (Some(Ok(_)), Some((of, sent))) = (&res, &s.draft) {
            with(|st| st.drop_draft(&s.workspace, of, sent));
            if let Command::DiplomacyMessage { files, .. } = &s.cmd {
                ext_files::gone_out(&file_draft(&s.workspace, of.clone()), files);
            }
        }
    });
    if !here || with(|st| st.workspace != s.workspace) {
        return;
    }
    let g = ui.global::<Diplomacy>();
    let (own, close) = with(|st| (st.dialogs.shows(&s.sent), st.dialogs.answered(&s.sent, &fields)));
    if let (Some(Err(e)), Some((of, _))) = (&res, &s.draft) {
        ext_files::refused(ui, &file_draft(&s.workspace, of.clone()), e);
    }
    g.set_busy(with(|st| st.dialogs.busy()));
    if own {
        put_by(&g);
    }
    match res {
        None => outdated(ui, own),
        Some(Ok(reply)) => {
            if close {
                close_form(ui);
            }
            match reply {
                Reply::DiplomacyDraft(d) if close => show_partner(ui, &d.draft),
                Reply::DiplomacyDraft(_) => ui.invoke_show_toast(with(|st| st.lex().dp_link_imported).into()),
                _ if s.form == 11 => {}
                _ if matches!(s.cmd, Command::CheckRelease { .. } | Command::CheckAgain { .. }) => {
                    let l = with(|st| st.lex());
                    let again = matches!(s.cmd, Command::CheckAgain { .. });
                    ui.invoke_show_toast(if again { l.cs_asked_again } else { l.cs_released }.into());
                    g.invoke_refresh();
                }
                _ => ui.invoke_show_toast(ui.global::<Strings>().get_toast_proposed()),
            }
            render(ui);
        }
        Some(Err(e)) => {
            ui.invoke_show_toast_error(error_toast(ui, &e));
            recheck(ui);
        }
    }
}

/// A new link, shown in its own republic only.
pub(crate) fn issue(ui: &AppWindow, workspace: &str, link: &MemberSecret, print: &str) {
    if with(|st| st.issue(workspace, link.clone(), print.to_string())) {
        render(ui);
    } else {
        ui.invoke_show_toast(with(|st| st.lex().dp_link_elsewhere).into());
    }
}

/// A partner's logo is here; `None` = it is none any more.
pub(crate) fn logo_here(ui: &AppWindow, workspace: &str, peer: &str, logo: Option<DecodedImage>) {
    let there = with(|st| {
        let slot = st.logos.get_mut(peer).filter(|_| st.workspace == workspace)?;
        slot.1 = logo.map(DecodedImage::into_image);
        Some(())
    });
    if there.is_some() {
        render(ui);
    }
}

fn read_logos(cx: &Ctx) {
    let (workspace, due) = with(|st| (st.workspace.clone(), st.logos_due()));
    if due.is_empty() {
        return;
    }
    let (w, weak) = (cx.wallet.at(&workspace), cx.reply_target());
    cx.rt.spawn(async move {
        for peer in due {
            let logo = match w.execute(Command::ReadPartnerLogo { peer: peer.clone() }).await {
                Ok(Reply::UploadBytes { bytes }) => tokio::task::spawn_blocking(move || picture(&bytes)).await.ok().flatten(),
                _ => None,
            };
            let (weak, workspace) = (weak.clone(), workspace.clone());
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    logo_here(&ui, &workspace, &peer, logo);
                }
            });
        }
    });
}

/// Send a dialog's command; one at a time.
fn send(cx: &Ctx, s: Sending) {
    // the check before and the command after it in the same republic
    let (w, weak) = (cx.wallet.at(&s.workspace), cx.weak.clone());
    cx.rt.spawn(async move {
        let res = run(&s, |cmd| w.execute(cmd)).await;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                answered(&ui, &s, res);
            }
        });
    });
}

/// The callbacks that stay in the window.
pub(crate) fn wire_local(ui: &AppWindow) {
    let g = ui.global::<Diplomacy>();
    fn on<A>(ui: &AppWindow, f: impl Fn(&AppWindow, A) + 'static) -> impl Fn(A) + 'static {
        let weak = ui.as_weak();
        move |a| {
            if let Some(ui) = weak.upgrade() {
                f(&ui, a);
            }
        }
    }
    let f = on(ui, |ui, ()| asked(ui));
    g.on_asked(move || f(()));
    let f = on(ui, |ui, ()| back(ui));
    g.on_back(move || f(()));
    let f = on(ui, |ui, ()| close_history(ui));
    g.on_close_history(move || f(()));
    let f = on(ui, |ui, ()| {
        put_by(&ui.global::<Diplomacy>());
        close_form(ui);
        render(ui);
    });
    g.on_close_form(move || f(()));
    let f = on(ui, |ui, ()| print_typed(&ui.global::<Diplomacy>()));
    g.on_print_typed(move || f(()));
    let f = on(ui, |ui, ()| with(|st| show_choice(&ui.global::<Diplomacy>(), st)));
    g.on_form_edited(move || f(()));
    g.on_pick_relay(on(ui, |ui, url: slint::SharedString| {
        let g = &ui.global::<Diplomacy>();
        with(|st| {
            st.pick_relay(&url, &g.get_form_print());
            show_choice(g, st);
        });
    }));
    g.on_step(on(ui, |ui, act: slint::SharedString| step(ui, &act)));
    let f = on(ui, |ui, ()| recipient(ui));
    g.on_recipient_picked(move || f(()));
    let f = on(ui, |ui, ()| {
        with(|st| {
            if !st.talks.links.is_empty() {
                st.talks.links.remove(0);
            }
        });
        render(ui);
    });
    g.on_close_link(move || f(()));
    g.on_turn(on(ui, turn));
    g.on_open_talk(on(ui, |ui, peer: slint::SharedString| open_talk(ui, &peer)));
    let f = on(ui, |ui, ()| to_end(ui));
    g.on_to_end(move || f(()));
    let f = on(ui, |ui, ()| resized(ui));
    g.on_resized(move || f(()));
    g.on_discuss_card(on(ui, discuss));
    g.on_entered(on(ui, |ui, view: slint::SharedString| entered(ui, &view)));
    g.on_select(on(ui, |ui, id: slint::SharedString| select(ui, &id)));
    g.on_open_card(on(ui, |ui, id: slint::SharedString| open_card(ui, &id)));
    g.on_pick(on(ui, |ui, id: slint::SharedString| pick(ui, &id)));
    let f = on(ui, |ui, (peer, at): (slint::SharedString, slint::SharedString)| open_history(ui, &peer, &at));
    g.on_open_history(move |peer, at| f((peer, at)));
    let f = on(ui, |ui, (form, about): (i32, slint::SharedString)| open_form(ui, form, &about));
    g.on_open_form(move |form, about| f((form, about)));
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    wire_local(ui);
    let g = ui.global::<Diplomacy>();
    g.set_offered(molt_core::diplomacy::DIPLOMACY_READY);
    let cx = ctx.clone();
    g.on_refresh(move || {
        let Some(a) = cx.weak.upgrade().map(|ui| ask(&ui)) else { return };
        let (cx, cx2, w, to) = (cx.clone(), cx.clone(), cx.wallet.at(&a.workspace), cx.reply_target());
        cx.rt.clone().spawn(async move {
            let v = read(&a, |cmd| w.execute(cmd)).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = to.upgrade() {
                    land(&ui, &a, v);
                    read_logos(&cx2);
                }
            });
            // the pass before published the rows as they were
            cx.publish().await;
        });
    });
    let cx = ctx.clone();
    g.on_confirm_form(move || {
        let Some(ui) = cx.weak.upgrade() else { return };
        if let Some(s) = confirm(&ui) {
            send(&cx, s);
        }
    });
    let cx = ctx.clone();
    g.on_check_again(move |id| {
        let Some(ui) = cx.weak.upgrade().filter(|_| with(|st| st.undecided(&id))) else { return };
        let (id, beside) = meant(&id);
        if let Some(s) = sending(&ui, Command::CheckAgain { store: Book::Diplomacy, id, beside }) {
            send(&cx, s);
        }
    });
    let cx = ctx.clone();
    g.on_set_mode(move |to| {
        let Some(ui) = cx.weak.upgrade() else { return };
        let cmd = Command::DiplomacyMode { value: if to == 2 { ModeValue::Paused } else { ModeValue::On } };
        if let Some(s) = sending(&ui, cmd) {
            send(&cx, s);
        }
    });
    let cx = ctx.clone();
    g.on_make_link(move || {
        let workspace = with(|st| st.workspace.clone());
        let (w, weak) = (cx.wallet.at(&workspace), cx.reply_target());
        cx.rt.spawn(async move {
            let res = w.execute(Command::DiplomacyLinkCreate).await;
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match res {
                    Ok(Reply::DiplomacyLink { link }) => {
                        issue(&ui, &workspace, &link, &molt_engine::link_fingerprint(&link).unwrap_or_default());
                    }
                    Ok(_) => {}
                    Err(e) => ui.invoke_show_toast_error(error_toast(&ui, &e)),
                }
            });
        });
    });
}
