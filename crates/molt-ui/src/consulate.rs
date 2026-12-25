// SPDX-License-Identifier: GPL-3.0-or-later
//! The Consulate on screen (`docs_archive/consulate/consulate.md`): from the engine's lists
//! to rows, the selected entry and the key cards. Pure; the window wiring is
//! `actions/consulate.rs`.

use molt_core::check::CheckState;
use molt_core::consulate::client::{ExternalAnswer, ExternalStatus};
use molt_core::consulate::view::{
    Direction, ItemRow, ItemState, ItemView, ListQuery, ListView, SortBy, Tile, VersionView, PAGE_DEFAULT,
};
use molt_core::consulate::{check, ConsulateOp, KeyLimits, KeyView, KeysView, Limits, ModeValue};
use molt_core::ext_store::Role;
use molt_core::{MoltError, ProposalState};
use serde_json::Value;

use crate::i18n::Lexicon;
use crate::labels::stamp_label;
use crate::surfaces::ProposalRowData;
use crate::{ConsulateKeyRow, ConsulateRow};

pub(crate) mod compare;

/// The start of a text a list row shows, characters.
const ROW_TEXT: usize = 200;

/// The answer to one refresh.
#[derive(Default)]
pub(crate) struct Views {
    pub(crate) list: Option<ListView>,
    /// `Err`: the selected entry is not held here any more.
    pub(crate) item: Option<Result<ItemView, ()>>,
    pub(crate) keys: Option<KeysView>,
    /// What was asked for and did not come.
    pub(crate) failed: Failed,
}

/// The reads that failed last.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Failed {
    pub(crate) list: bool,
    pub(crate) item: bool,
    pub(crate) keys: bool,
}

/// What stands where the list has no rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Empty {
    /// There are rows.
    No,
    Loading,
    Failed,
    /// This seat does not hold everything yet.
    Behind,
    NoHits,
    NoneMine,
    NoneClosed,
    NoKey,
    NoneYet,
}

/// The pane's UI-local state between pushes.
#[derive(Default)]
pub(crate) struct ConsulateUi {
    pub(crate) workspace: String,
    pub(crate) lang: i32,
    pub(crate) mode: Option<ModeValue>,
    pub(crate) query: ListQuery,
    /// The selected request or message.
    pub(crate) selected: String,
    /// The version on screen; a new one does not take its place.
    pub(crate) version: Option<String>,
    /// The member's own click brought up what the next render shows.
    pub(crate) by_hand: bool,
    pub(crate) list: Option<ListView>,
    /// The question `list` answers.
    pub(crate) listed: ListQuery,
    pub(crate) failed: Failed,
    pub(crate) item: Option<ItemView>,
    pub(crate) gone: bool,
    pub(crate) keys: Option<KeysView>,
    /// The open cards of the surface.
    pub(crate) pending: Vec<ProposalRowData>,
    pub(crate) threshold: usize,
    /// Seats that can be reached now, this one included.
    pub(crate) reachable: usize,
    /// Refreshes asked for, and the latest that landed.
    pub(crate) asked: u64,
    pub(crate) landed: u64,
    /// What the open dialog writes about, and its key choice.
    pub(crate) about: String,
    pub(crate) send_ids: Vec<String>,
}

/// Text from outside, or from another seat, as the window may draw it:
/// without control characters and what reorders or hides a line.
pub(crate) fn plain(text: &str) -> String {
    let all: Vec<char> = text.chars().collect();
    all.iter().enumerate().filter(|(i, _)| !dropped(&all, *i)).map(|(_, c)| *c).collect()
}

fn dropped(all: &[char], i: usize) -> bool {
    hidden(all[i]) || (matches!(all[i], '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}') && !presents(all, i))
}

/// A selector that asks for an emoji, or for its text form, where there is
/// one. Any other says nothing and could carry data.
fn presents(all: &[char], i: usize) -> bool {
    let Some(before) = i.checked_sub(1).map(|b| all[b]) else { return false };
    let keycap = matches!(before, '0'..='9' | '#' | '*') && all.get(i + 1) == Some(&'\u{20E3}');
    matches!(all[i], '\u{FE0E}' | '\u{FE0F}') && (keycap || emoji(before) || symbol(before))
}

/// Whether [`plain`] would show less than the text holds.
pub(crate) fn hides(text: &str) -> bool {
    let all: Vec<char> = text.chars().collect();
    (0..all.len()).any(|i| dropped(&all, i) && !harmless(&all, i))
}

/// A Windows line end, or the joiner inside one emoji: a warning about
/// these would teach to ignore it.
fn harmless(all: &[char], i: usize) -> bool {
    let next = all.get(i + 1).copied();
    match all[i] {
        '\r' => next == Some('\n'),
        '\u{200D}' => {
            let before = match &all[..i] {
                [rest @ .., '\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}'] => rest,
                before => before,
            };
            before.last().copied().is_some_and(emoji) && next.is_some_and(emoji)
        }
        _ => false,
    }
}

/// Characters outside [`emoji`]'s blocks that have an emoji form.
fn symbol(c: char) -> bool {
    matches!(c, '\u{A9}' | '\u{AE}' | '\u{203C}' | '\u{2049}' | '\u{2122}' | '\u{2139}' | '\u{2196}'..='\u{2199}'
        | '\u{21A9}' | '\u{21AA}' | '\u{231A}' | '\u{231B}' | '\u{2328}' | '\u{23CF}' | '\u{23E9}'..='\u{23F3}'
        | '\u{23F8}'..='\u{23FA}' | '\u{24C2}' | '\u{25AA}' | '\u{25AB}' | '\u{25B6}' | '\u{25C0}' | '\u{25FB}'..='\u{25FE}'
        | '\u{2934}' | '\u{2935}' | '\u{3030}' | '\u{303D}' | '\u{3297}' | '\u{3299}' | '\u{1F004}' | '\u{1F0CF}'
        | '\u{1F170}' | '\u{1F171}' | '\u{1F17E}' | '\u{1F17F}' | '\u{1F18E}' | '\u{1F191}'..='\u{1F19A}'
        | '\u{1F201}' | '\u{1F202}' | '\u{1F21A}' | '\u{1F22F}' | '\u{1F232}'..='\u{1F23A}' | '\u{1F250}' | '\u{1F251}')
}

/// The blocks joined emoji are made of, without skin tones, digits and
/// flag letters.
fn emoji(c: char) -> bool {
    matches!(c, '\u{2194}' | '\u{2195}' | '\u{2600}'..='\u{27BF}' | '\u{2B00}'..='\u{2BFF}' | '\u{1F300}'..='\u{1F3FA}'
        | '\u{1F400}'..='\u{1F64F}' | '\u{1F680}'..='\u{1F6FF}' | '\u{1F7E0}'..='\u{1F7EB}' | '\u{1F900}'..='\u{1F9FF}'
        | '\u{1FA70}'..='\u{1FAFF}')
}

fn hidden(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c, '\u{AD}' | '\u{61C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}')
}

pub(crate) fn one_line(text: &str) -> String {
    let start: String = text.chars().take(ROW_TEXT * 2).collect();
    plain(&start).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(ROW_TEXT).collect()
}

/// `#` and the first eight digits.
pub(crate) fn short(id: &str) -> String {
    format!("#{}", id.get(..8).unwrap_or(id))
}

fn key_short(key: &str) -> &str {
    key.get(..4).unwrap_or(key)
}

/// The chat channel of a request's or message's thread.
pub(crate) fn thread_key(id: &str) -> String {
    format!("topic:{}", molt_core::board_view::request_topic(id))
}

/// The feature row: 0 not enabled, 1 on, 2 paused, 3 off.
pub(crate) fn mode_index(mode: Option<ModeValue>) -> i32 {
    match mode {
        None => 0,
        Some(ModeValue::On) => 1,
        Some(ModeValue::Paused) => 2,
        Some(ModeValue::Off) => 3,
    }
}

pub(crate) fn tile_of(i: i32) -> Option<Tile> {
    [Tile::Waiting, Tile::Discussion, Tile::Done, Tile::Discarded, Tile::Ended].get(usize::try_from(i).ok()?.checked_sub(1)?).copied()
}

pub(crate) fn way_of(i: i32) -> Option<Direction> {
    match i {
        1 => Some(Direction::In),
        2 => Some(Direction::Out),
        _ => None,
    }
}

pub(crate) fn sort_of(name: &str) -> SortBy {
    match name {
        "activity" => SortBy::Activity,
        "key" => SortBy::Key,
        "state" => SortBy::State,
        _ => SortBy::Received,
    }
}

/// A state's word and tone (0 quiet, 1 waits, 2 running, 3 good, 4 bad).
fn state_word(l: &Lexicon, s: ItemState) -> (&'static str, i32) {
    match s {
        ItemState::Waiting => (l.cs_waiting, 1),
        ItemState::Discussion => (l.cs_st_discussion, 2),
        ItemState::Vote => (l.cs_st_vote, 2),
        ItemState::Decided => (l.cs_st_decided, 2),
        ItemState::Answered => (l.cs_st_answered, 3),
        ItemState::Sent => (l.cs_st_sent, 3),
        ItemState::Fetched => (l.cs_st_fetched, 3),
        ItemState::Discarded => (l.cs_discarded, 0),
        ItemState::Withdrawn => (l.cs_st_withdrawn, 0),
        ItemState::Revoked => (l.cs_st_revoked, 4),
        ItemState::Dropped => (l.cs_st_dropped, 4),
    }
}

/// How the text stands with the check, and what this seat's agent sees of it.
fn check_line(l: &Lexicon, r: &ItemRow) -> String {
    let incoming = r.direction == Direction::In;
    let word = check_word(l, r);
    match r.check {
        Some(CheckState::Released) if incoming => word.to_string(),
        Some(c) if !c.passes() => format!("{word} - {}", l.cs_unseen_note),
        // our own words: the check says nothing of them
        _ if !incoming => String::new(),
        _ => format!("{word} - {}", l.cs_seen_note),
    }
}

fn check_word(l: &Lexicon, r: &ItemRow) -> &'static str {
    match r.check {
        None => l.cs_ck_off,
        Some(CheckState::Waiting) => l.cs_ck_waiting,
        Some(CheckState::Ok) => l.cs_ck_ok,
        Some(CheckState::Rejected) => l.cs_ck_rejected,
        Some(CheckState::Failed) if r.check_stopped => l.cs_ck_stopped,
        Some(CheckState::Failed) => l.cs_ck_failed,
        Some(CheckState::NotChecked) => l.cs_ck_unchecked,
        Some(CheckState::NotSetUp) => l.cs_ck_not_set_up,
        Some(CheckState::Released) => l.cs_ck_released,
    }
}

/// A request the check did not let through: a member may release it here.
pub(crate) fn asks_member(r: &ItemRow) -> bool {
    r.direction == Direction::In && matches!(r.check, Some(CheckState::Rejected | CheckState::Failed))
}

/// Likewise have it checked again: the checker gets open requests only.
fn may_check_again(r: &ItemRow) -> bool {
    asks_member(r) && is_open(r.state)
}

fn is_open(s: ItemState) -> bool {
    matches!(s, ItemState::Waiting | ItemState::Discussion | ItemState::Vote)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

fn fill(template: &str, value: &str) -> String {
    template.replacen("{}", value, 1)
}

pub(crate) fn row(l: &Lexicon, r: &ItemRow, threshold: usize) -> ConsulateRow {
    let (word, tone) = state_word(l, r.state);
    let state = match r.approvals {
        Some(n) if r.state == ItemState::Vote => format!("{word} · {n}/{threshold}"),
        _ => word.to_string(),
    };
    let said = r.external.as_ref().and_then(|e| e.text.as_ref().or(e.json.as_ref())).or(r.preview.as_ref());
    let note = if r.withdrawal { l.cs_withdrawal } else if r.revised { l.cs_revised } else { "" };
    ConsulateRow {
        id: r.id.as_str().into(),
        short: short(&r.id).into(),
        outgoing: r.direction == Direction::Out,
        text: said.map(|t| one_line(t)).unwrap_or_default().into(),
        key: key_short(&r.key).into(),
        key_name: one_line(first_line(&r.key_desc)).into(),
        state: state.into(),
        tone,
        note: note.into(),
        check: check_line(l, r).into(),
        unseen: r.check.is_some_and(|c| !c.passes()),
        may_release: asks_member(r),
        may_check_again: may_check_again(r),
        vote_missing: r.my_vote_missing,
        received: stamp_label(r.received_at).into(),
        active: if r.messages == 0 { "-".into() } else { format!("{} · {}", stamp_label(r.active_at), r.messages).into() },
    }
}

/// `1-50 of 120`.
pub(crate) fn range(l: &Lexicon, v: &ListView) -> String {
    let first = v.page.saturating_mul(PAGE_DEFAULT).saturating_add(1);
    let last = first.saturating_add(u32::try_from(v.rows.len()).unwrap_or(u32::MAX)).saturating_sub(1);
    l.cs_range.replace("{a}", &first.to_string()).replace("{b}", &last.to_string()).replace("{n}", &v.total.to_string())
}

/// Whether the filter still takes the entry. The search is the engine's.
pub(crate) fn in_filter(q: &ListQuery, r: &ItemRow) -> bool {
    !q.filter.is_some_and(|t| r.tile != t)
        && !q.key.as_ref().is_some_and(|k| r.key != *k)
        && !q.direction.is_some_and(|d| r.direction != d)
        && (!q.my_vote || r.my_vote_missing)
}

fn limits_line(l: &Lexicon, v: &Limits) -> String {
    [(l.cs_l_open, v.open), (l.cs_l_bytes, v.bytes), (l.cs_l_min, v.per_min), (l.cs_l_hour, v.per_hour), (l.cs_l_polls, v.polls_per_min)]
        .map(|(name, n)| format!("{name} {n}"))
        .join(" · ")
}

/// A key's own limits, only those it has.
fn own_limits(l: &Lexicon, v: &KeyLimits) -> String {
    [(l.cs_l_open, v.open), (l.cs_l_bytes, v.bytes), (l.cs_l_min, v.per_min), (l.cs_l_hour, v.per_hour), (l.cs_l_polls, v.polls_per_min)]
        .iter()
        .filter_map(|(name, n)| n.map(|n| format!("{name} {n}")))
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(crate) fn key_name(k: &KeyView) -> String {
    one_line(first_line(&k.desc))
}

pub(crate) fn key_row(l: &Lexicon, k: &KeyView) -> ConsulateKeyRow {
    let rest = k.desc.split_once('\n').map(|(_, rest)| rest.trim()).unwrap_or_default();
    let note = if k.stopped {
        l.cs_stopped.to_string()
    } else {
        k.overlap_until.map(|t| fill(l.cs_overlap, &stamp_label(t))).unwrap_or_default()
    };
    ConsulateKeyRow {
        id: k.key.as_str().into(),
        short: key_short(&k.key).into(),
        name: key_name(k).into(),
        desc: plain(rest).into(),
        open: l.cs_open_of.replace("{a}", &k.open.to_string()).replace("{b}", &k.effective.open.to_string()).into(),
        full: k.open >= k.effective.open,
        limits: limits_line(l, &k.effective).into(),
        own: k.limits != KeyLimits::default(),
        note: note.into(),
        to_reveal: k.to_reveal,
    }
}

pub(crate) fn dao_limits(l: &Lexicon, v: &KeysView) -> String {
    format!("{} · {} {}", limits_line(l, &v.settings.limits), l.cs_keep_hours, v.settings.retention_secs / 3600)
}

/// One version on screen.
#[derive(Default)]
pub(crate) struct Shown {
    pub(crate) line: String,
    pub(crate) by: String,
    pub(crate) state: String,
    pub(crate) text: String,
    pub(crate) json: String,
    /// Text or JSON holds characters not shown.
    pub(crate) hidden: bool,
    pub(crate) loading: bool,
    pub(crate) older: bool,
    pub(crate) newer: bool,
}

fn any_hides(parts: [&Option<String>; 2]) -> bool {
    parts.into_iter().flatten().any(|t| hides(t))
}

fn loading(v: &VersionView) -> bool {
    v.text.is_none() && v.json.is_none()
}

/// The version to show first: the decision, else what waits for this seat's
/// vote, else what is up for a vote, else the newest.
fn leading(v: &ItemView) -> Option<String> {
    let open = |c: &&molt_core::consulate::view::CardView| c.state == ProposalState::Proposed;
    let decided = v.versions.iter().find(|x| x.decided).map(|x| x.version.clone());
    decided
        .or_else(|| v.cards.iter().filter(open).filter(|c| c.my_vote_missing).find_map(|c| c.version.clone()))
        .or_else(|| v.cards.iter().rev().filter(open).find_map(|c| c.version.clone()))
        .or_else(|| v.versions.last().map(|x| x.version.clone()))
}

impl ConsulateUi {
    pub(crate) fn lex(&self) -> Lexicon {
        Lexicon::of(self.lang)
    }

    pub(crate) fn synced(&self) -> bool {
        !self.list.as_ref().is_some_and(|v| !v.synced)
    }

    /// Another republic starts over.
    pub(crate) fn enter(&mut self, workspace: &str) -> bool {
        if self.workspace == workspace {
            return false;
        }
        *self = ConsulateUi {
            workspace: workspace.to_string(),
            lang: self.lang,
            asked: self.asked,
            landed: self.asked,
            ..ConsulateUi::default()
        };
        true
    }

    pub(crate) fn select(&mut self, id: &str) {
        if self.selected == id {
            return;
        }
        self.selected = id.to_string();
        (self.item, self.version, self.gone, self.failed.item) = (None, None, false, false);
    }

    /// Takes the answer to refresh `gen`, unless a later one is here or the
    /// question has changed.
    pub(crate) fn land(&mut self, gen: u64, query: &ListQuery, selected: &str, v: Views) -> bool {
        if gen <= self.landed || *query != self.query {
            return false;
        }
        self.landed = gen;
        self.failed.list = v.failed.list;
        if let Some(list) = v.list {
            (self.list, self.listed) = (Some(list), query.clone());
        }
        self.failed.keys = v.failed.keys;
        if let Some(keys) = v.keys {
            self.keys = Some(keys);
        }
        if selected == self.selected {
            self.failed.item = v.failed.item;
            match v.item {
                Some(Ok(item)) => {
                    let has = |id: &String| item.versions.iter().any(|x| x.version == *id);
                    let decided = item.versions.iter().find(|x| x.decided).map(|x| x.version.clone());
                    let shows_draft = decided.is_some() && self.item.as_ref().is_some_and(|i| i.versions.iter().all(|x| !x.decided));
                    if !self.version.as_ref().is_some_and(has) || shows_draft {
                        self.version = leading(&item);
                    }
                    (self.item, self.gone) = (Some(item), false);
                }
                Some(Err(())) => (self.item, self.version, self.gone) = (None, None, true),
                None => {}
            }
        }
        true
    }

    /// Whether the rows held are the answer to what is asked now.
    fn answered(&self) -> bool {
        self.list.is_some() && self.listed == self.query
    }

    pub(crate) fn empty(&self) -> Empty {
        let Some(list) = self.list.as_ref() else {
            return if self.failed.list { Empty::Failed } else { Empty::Loading };
        };
        if !self.answered() && self.failed.list {
            return Empty::Failed;
        }
        if !list.rows.is_empty() {
            return Empty::No;
        }
        let q = &self.query;
        if !self.answered() {
            Empty::Loading
        } else if !list.synced {
            Empty::Behind
        } else if q.filter.is_some() || q.key.is_some() || q.my_vote || q.direction.is_some() || !q.search.trim().is_empty() {
            Empty::NoHits
        } else if self.keys.as_ref().is_some_and(|k| k.keys.iter().all(|k| k.stopped)) {
            Empty::NoKey
        } else {
            Empty::NoneYet
        }
    }

    /// The rows are those of an earlier read.
    pub(crate) fn stale(&self) -> bool {
        self.failed.list && self.empty() == Empty::No
    }

    /// Why a message cannot be proposed, or will wait ("" = neither).
    pub(crate) fn send_note(&self) -> &'static str {
        let l = self.lex();
        match self.keys.as_ref() {
            _ if !self.synced() => l.cs_not_synced,
            Some(k) if k.keys.iter().all(|k| k.stopped) => l.cs_no_send_key,
            _ => self.act_note(),
        }
    }

    /// The same for what is proposed on a request.
    pub(crate) fn act_note(&self) -> &'static str {
        let l = self.lex();
        if !self.synced() {
            l.cs_not_synced
        } else if self.mode == Some(ModeValue::Paused) {
            l.cs_paused
        } else {
            ""
        }
    }

    fn version_at(&self) -> Option<(usize, &VersionView)> {
        let id = self.version.as_ref()?;
        self.item.as_ref()?.versions.iter().enumerate().find(|(_, x)| x.version == *id)
    }

    pub(crate) fn step_version(&mut self, by: i32) {
        let Some((at, _)) = self.version_at() else { return };
        let to = if by < 0 { at.checked_sub(1) } else { at.checked_add(1) };
        let next = to.and_then(|i| self.item.as_ref()?.versions.get(i)).map(|x| x.version.clone());
        self.version = next.or(self.version.take());
    }

    pub(crate) fn shown(&self) -> Shown {
        let (Some((at, v)), Some(item)) = (self.version_at(), self.item.as_ref()) else { return Shown::default() };
        let l = self.lex();
        let kind = if v.role == Role::Approach { l.cs_approach } else { l.cs_answer };
        let state = if v.fetched { l.cs_st_fetched } else if v.decided { l.cs_st_decided } else { "" };
        let own = |t: &Option<String>| t.as_deref().map(plain).unwrap_or_default();
        Shown {
            line: l
                .cs_version
                .replace("{kind}", kind)
                .replace("{a}", &(at + 1).to_string())
                .replace("{b}", &item.versions.len().to_string()),
            by: format!("{} · {}", v.by, stamp_label(v.at)),
            state: state.to_string(),
            text: own(&v.text),
            json: own(&v.json),
            hidden: any_hides([&v.text, &v.json]),
            loading: loading(v),
            older: at > 0,
            newer: at + 1 < item.versions.len(),
        }
    }

    /// The open cards that may be voted on beside what is on screen: those of
    /// the shown version, and those about none.
    pub(crate) fn cards(&self) -> Vec<ProposalRowData> {
        let Some(item) = self.item.as_ref() else { return Vec::new() };
        let l = self.lex();
        let waits = self.version_at().is_some_and(|(_, v)| loading(v));
        item.cards
            .iter()
            .filter(|c| c.state == ProposalState::Proposed && (c.version.is_none() || c.version == self.version))
            .filter_map(|c| self.pending.iter().find(|p| u64::try_from(p.id).is_ok_and(|id| id == c.id)).map(|p| (c, p)))
            .map(|(c, p)| {
                let mut p = p.clone();
                if !self.synced() {
                    p.blocked = l.cs_unsynced.to_string();
                } else if waits && c.version.is_some() {
                    p.blocked = l.cs_loading.to_string();
                }
                p
            })
            .collect()
    }

    pub(crate) fn release(&self) -> String {
        let l = self.lex();
        let Some(r) = self.item.as_ref().and_then(|i| i.release.as_ref()) else { return String::new() };
        match r.held.as_deref() {
            None => fill(l.cs_release, &r.secs.div_ceil(60).max(1).to_string()),
            Some("paused") => fill(l.cs_held, l.cs_h_paused),
            Some("switched off") => fill(l.cs_held, l.cs_h_off),
            Some(FORGOTTEN) => l.cs_forgotten.to_string(),
            Some(_) => fill(l.cs_held, l.cs_h_chain),
        }
    }

    /// What the client is told now: the status, and a released answer.
    pub(crate) fn sees(&self) -> (String, String, String) {
        let l = self.lex();
        let Some(item) = self.item.as_ref() else { return Default::default() };
        let (status, answer) = match item.client_sees.as_ref() {
            Some(ExternalAnswer::Result(r)) => (&r.status, r.answer_id.as_ref()),
            Some(ExternalAnswer::Request { status, .. }) => (status, None),
            _ => return (l.cs_not_synced.to_string(), String::new(), String::new()),
        };
        let word = match status.status {
            _ if status.expired => l.cs_expired,
            ExternalStatus::Open => l.cs_st_open,
            ExternalStatus::CancelRequested => l.cs_withdrawal,
            ExternalStatus::Answered => l.cs_st_answered,
            ExternalStatus::Discarded => l.cs_discarded,
            ExternalStatus::Withdrawn => l.cs_st_withdrawn,
        };
        let v = answer.and_then(|a| item.versions.iter().find(|v| v.version == *a));
        let part = |t: Option<&String>| t.map(|t| plain(t)).unwrap_or_default();
        (word.to_string(), part(v.and_then(|v| v.text.as_ref())), part(v.and_then(|v| v.json.as_ref())))
    }

    /// What [`Self::sees`] shows leaves characters out.
    pub(crate) fn sees_hides(&self) -> bool {
        let Some(item) = self.item.as_ref() else { return false };
        let Some(ExternalAnswer::Result(r)) = item.client_sees.as_ref() else { return false };
        let answer = item.versions.iter().find(|v| r.answer_id.as_ref() == Some(&v.version));
        answer.is_some_and(|v| any_hides([&v.text, &v.json]))
    }

    /// The note once the selected entry left the filter.
    pub(crate) fn left(&self) -> String {
        match self.item.as_ref() {
            Some(i) if !in_filter(&self.query, &i.row) => fill(self.lex().cs_left, &short(&i.row.id)),
            _ => String::new(),
        }
    }

    pub(crate) fn via(&self) -> String {
        let l = self.lex();
        match self.item.as_ref().map(|i| &i.row) {
            Some(r) if r.external.is_some() => {
                let e = r.external.as_ref();
                let seat = e.map(|e| e.via_seat.as_str()).unwrap_or_default();
                let idem = e.and_then(|e| e.idempotency_key.as_deref()).map(one_line).unwrap_or_default();
                let tail = if idem.is_empty() { String::new() } else { format!(" · {idem}") };
                format!("{} {seat}{tail}", l.cs_via)
            }
            Some(r) => r.by.clone().unwrap_or_default(),
            None => String::new(),
        }
    }

    pub(crate) fn refers(&self) -> String {
        let l = self.lex();
        let Some((item, about)) = self.item.as_ref().and_then(|i| i.row.about.as_ref().map(|a| (i, a))) else {
            return String::new();
        };
        let line = fill(l.cs_about, &short(about));
        if item.about_missing { format!("{line} - {}", l.cs_about_missing) } else { line }
    }

    /// The entry's own text and JSON.
    pub(crate) fn body(&self) -> (String, String) {
        let Some(i) = self.item.as_ref() else { return Default::default() };
        let e = i.row.external.as_ref();
        let part = |own: &Option<String>, out: Option<&String>| own.as_ref().or(out).map(|t| plain(t)).unwrap_or_default();
        (part(&i.text, e.and_then(|e| e.text.as_ref())), part(&i.json, e.and_then(|e| e.json.as_ref())))
    }

    /// What [`Self::body`] shows leaves characters out.
    pub(crate) fn body_hides(&self) -> bool {
        let Some(i) = self.item.as_ref() else { return false };
        let e = i.row.external.as_ref();
        any_hides([&i.text, &i.json]) || e.is_some_and(|e| any_hides([&e.text, &e.json]))
    }

    pub(crate) fn may_decide(&self) -> bool {
        self.item.as_ref().is_some_and(|i| is_open(i.row.state) && !i.row.withdrawal)
    }

    /// The key filter's entries and the current one; a key revoked meanwhile
    /// stays as its short id.
    pub(crate) fn key_filter(&self) -> (Vec<String>, Vec<String>, usize) {
        let l = self.lex();
        let (mut names, mut ids) = (vec![l.cs_all_keys.to_string()], vec![String::new()]);
        let known = self.keys.iter().flat_map(|k| &k.keys);
        for k in known {
            names.push(format!("{} · {}", key_short(&k.key), key_name(k)));
            ids.push(k.key.clone());
        }
        let Some(want) = self.query.key.as_ref() else { return (names, ids, 0) };
        if let Some(at) = ids.iter().position(|k| k == want) {
            return (names, ids, at);
        }
        names.push(key_short(want).to_string());
        ids.push(want.clone());
        let at = ids.len() - 1;
        (names, ids, at)
    }
}

/// A number field: empty is `None`, anything else must be a number.
pub(crate) fn number(field: &str) -> Result<Option<u32>, ()> {
    match field.trim() {
        "" => Ok(None),
        t => t.parse().map(Some).map_err(|_| ()),
    }
}

/// The engine's word for a decision that never leaves this seat.
const FORGOTTEN: &str = "no longer on record";

/// Whether the read says the entry is not held here any more.
pub(crate) fn is_gone(e: &MoltError) -> bool {
    matches!(e, MoltError::Consulate(molt_core::consulate::ConsulateRefusal::RequestUnknown))
}

/// The request or message a payload decides.
pub(crate) fn root_of(v: &Value) -> Option<String> {
    match check(v).ok()? {
        ConsulateOp::Approach(x) | ConsulateOp::Answer(x) => Some(x.request),
        ConsulateOp::Discard(x) => Some(x.request),
        ConsulateOp::Message(x) => Some(x.id),
        _ => None,
    }
}

/// A Consulate vote's title; `None` = not one.
pub(crate) fn op_title(lang: i32, v: &Value) -> Option<String> {
    let l = Lexicon::of(lang);
    Some(match check(v).ok()? {
        ConsulateOp::KeySet(k) => {
            let head = if k.rev == 1 { l.cs_t_key_new } else { l.cs_t_key };
            fill(head, &format!("{} ({})", one_line(first_line(&k.desc)), key_short(&k.key)))
        }
        ConsulateOp::KeyRevoke(r) => fill(l.cs_t_revoke, key_short(&r.key)),
        ConsulateOp::Settings(_) => l.cs_t_limits.to_string(),
        ConsulateOp::Mode(m) => match m.value {
            ModeValue::On => l.cs_t_on,
            ModeValue::Paused => l.cs_t_paused,
            ModeValue::Off => l.cs_t_off,
        }
        .to_string(),
        ConsulateOp::Approach(x) => fill(l.cs_t_approach, &short(&x.request)),
        ConsulateOp::Answer(x) => fill(l.cs_t_answer, &short(&x.request)),
        ConsulateOp::Discard(x) => fill(l.cs_t_discard, &short(&x.request)),
        ConsulateOp::Message(x) => fill(l.cs_t_message, &short(&x.id)),
    })
}

/// What a Consulate card changes, beyond its title, and whether it warns.
pub(crate) fn op_notes(lang: i32, v: &Value, applied: &[Value]) -> (String, bool) {
    let l = Lexicon::of(lang);
    match check(v) {
        Ok(ConsulateOp::KeySet(k)) => {
            let before = applied.iter().rev().filter_map(|p| check(p).ok()).find_map(|op| match op {
                ConsulateOp::KeySet(b) if b.key == k.key => Some(b.gen),
                _ => None,
            });
            let own = own_limits(&l, &k.limits);
            let mut lines = vec![plain(&k.desc), if own.is_empty() { l.cs_dao_default.to_string() } else { own }];
            // unknown on a seat still catching up
            if k.gen > before.unwrap_or(1) {
                lines.push(fill(l.cs_n_secret, &k.overlap_secs.div_ceil(3600).to_string()));
            }
            (lines.join("\n"), false)
        }
        Ok(ConsulateOp::KeyRevoke(_)) => (l.cs_revoke.to_string(), true),
        Ok(ConsulateOp::Settings(s)) => {
            (format!("{} · {} {}", limits_line(&l, &s.limits), l.cs_keep_hours, s.retention_secs / 3600), false)
        }
        Ok(ConsulateOp::Mode(m)) if m.value == ModeValue::Off => (l.cs_off.to_string(), true),
        Ok(ConsulateOp::Mode(m)) if m.value == ModeValue::Paused => (l.cs_paused_note.to_string(), false),
        _ => (String::new(), false),
    }
}
