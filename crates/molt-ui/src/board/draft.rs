// SPDX-License-Identifier: GPL-3.0-or-later
//! The board draft (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.7, C§7): staged acts, the
//! engine's dry run of them, and the table and nav they mark. What a row
//! offers is the dry run's `offers` - the fold's own checks; nothing here
//! judges an act.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::board_fold::{Offers, Phase};
use molt_core::board_review::WOULD_VOID_PREFIX;
use molt_core::board_marks::Mark;
use molt_core::board_view::{BoardFilter, BoardView, Show, StoryEntry, StoryKindView, TaskEntry};
use serde_json::{json, Map, Value};

use super::{board_title, head, nav_rows, phase_index, resolve_selected, table_rows, BoardUi, Head, FINISHED_KEY};
use crate::i18n::Lexicon;
use crate::{BoardNavRow, BoardTableRow};

pub(crate) const MARK_ADDED: i32 = 1;
pub(crate) const MARK_CHANGED: i32 = 2;
pub(crate) const MARK_REMOVED: i32 = 3;
pub(crate) const MARK_MOVED: i32 = 4;

const DRAFT_VERSION: u64 = 1;

/// What "take over and continue" did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TakeOver {
    /// The proposal's acts are the draft now.
    Done,
    /// A draft is staged: ask before it goes.
    AskFirst,
    /// No proposal is shown, or it was decided meanwhile.
    Gone,
}

/// The engine's dry run of the draft.
#[derive(Clone, Debug)]
pub(crate) struct Preview {
    pub(crate) view: BoardView,
    pub(crate) advisories: Vec<String>,
    pub(crate) refusals: Vec<String>,
    pub(crate) offers: Offers,
}

impl Default for Preview {
    fn default() -> Self {
        Preview { view: super::parse_view(None), advisories: Vec::new(), refusals: Vec::new(), offers: Offers::default() }
    }
}

/// The element editor's fields; `a`..`c` by kind: a board or task's
/// details in `a`; a story's acceptance, out of scope, preconditions; a
/// wait story's time in `a`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Form {
    pub(crate) kind: String,
    /// "" for a new element.
    pub(crate) id: String,
    /// A new element's board or story.
    pub(crate) target: String,
    pub(crate) title: String,
    pub(crate) a: String,
    pub(crate) b: String,
    pub(crate) c: String,
    /// A work story's `waits_for`: the board's other stories, id, title, picked.
    pub(crate) waits: Vec<(String, String, bool)>,
}

impl Form {
    /// Whether the form can be staged: a title.
    pub(crate) fn ok(&self) -> bool {
        !self.title.trim().is_empty()
    }
}

#[cfg(test)]
thread_local! {
    /// Frames built on this thread (cost tests).
    pub(crate) static FRAMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One render's worth of the board after the draft: built once, read by
/// the nav, the head and the table.
pub(crate) struct Frame {
    /// The board after the draft, with what it removes still listed.
    pub(crate) shown: BoardView,
    pub(crate) marks: BTreeMap<String, i32>,
    /// The dry run's offers; empty until it lands.
    offers: Offers,
}

/// A fresh element id: 128 random bits, 32 hex.
fn mint() -> String {
    let mut b = [0u8; 16];
    if getrandom::getrandom(&mut b).is_err() {
        use std::hash::{BuildHasher, Hasher};
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for (i, half) in b.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(n);
            h.write_usize(i);
            half.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn mark_glyph(m: Mark) -> &'static str {
    match m {
        Mark::Working => "▶️",
        Mark::Done => "✅",
        Mark::Problem => "⚠️",
        Mark::None => "",
    }
}

/// 0 none, 1 working, 2 done, 3 problem.
fn mark_index(m: Mark) -> i32 {
    match m {
        Mark::None => 0,
        Mark::Working => 1,
        Mark::Done => 2,
        Mark::Problem => 3,
    }
}

fn state_name(state: i32) -> &'static str {
    match state {
        0 => "planning",
        1 => "execution",
        _ => "finished",
    }
}

fn act_id(a: &Value) -> &str {
    a.get("id").and_then(Value::as_str).unwrap_or("")
}

fn act_name(a: &Value) -> &str {
    a.get("act").and_then(Value::as_str).unwrap_or("")
}

/// `2026-12-01 09:30` as the wire's `2026-12-01T09:30`.
fn wire_at(s: &str) -> String {
    s.trim().replacen(' ', "T", 1)
}

fn shown_at(s: &str) -> String {
    s.replacen('T', " ", 1)
}

/// Put `key` into `fields` when `now` differs from `was`.
fn diff(fields: &mut Map<String, Value>, key: &str, was: &str, now: &str) {
    if was != now {
        fields.insert(key.to_string(), Value::from(now));
    }
}

/// An add act with the non-empty text fields.
fn add(mut act: Map<String, Value>, texts: &[(&str, &str)]) -> Value {
    for (k, v) in texts {
        if !v.trim().is_empty() {
            act.insert((*k).to_string(), Value::from(*v));
        }
    }
    Value::Object(act)
}

impl BoardUi {
    fn stage(&mut self, act: Value) {
        // a shown proposal hides the draft: nothing lands in it unseen
        if self.viewing.is_some() {
            return;
        }
        if self.draft.is_empty() {
            self.base_rev = Some(self.view.rev);
        }
        self.draft.push(act);
        self.gen += 1;
        self.editing = true;
    }

    /// A new board in planning; it becomes the selected one.
    #[cfg(test)]
    pub(crate) fn stage_board(&mut self, title: &str) -> String {
        let id = mint();
        self.stage(json!({"act": "board_add", "id": id, "title": title, "state": "planning"}));
        self.selected.clone_from(&id);
        id
    }

    #[cfg(test)]
    pub(crate) fn stage_story(&mut self, board: &str, title: &str) -> String {
        let id = mint();
        self.stage(json!({"act": "story_add", "id": id, "board": board, "title": title}));
        id
    }

    #[cfg(test)]
    pub(crate) fn stage_task(&mut self, story: &str, title: &str) -> String {
        let id = mint();
        self.stage(json!({"act": "task_add", "id": id, "story": story, "title": title}));
        id
    }

    /// The badge's choice: 0 planning, 1 execution, 2 finished.
    pub(crate) fn stage_state(&mut self, board: &str, state: i32) {
        self.stage(json!({"act": "board_set", "id": board, "fields": {"state": state_name(state)}}));
    }

    pub(crate) fn stage_close(&mut self, story: &str, verdict: &str) {
        self.stage(json!({"act": "story_close", "id": story, "verdict": verdict}));
    }

    /// Remove a board, story or task, known from the board or the draft.
    pub(crate) fn stage_remove(&mut self, id: &str) {
        let f = self.frame();
        let kind = if f.shown.boards.iter().any(|b| b.id == id) {
            "board"
        } else if f.shown.stories.iter().any(|s| s.id == id) {
            "story"
        } else if f.shown.stories.iter().any(|s| s.tasks.iter().any(|t| t.id == id)) {
            "task"
        } else {
            match self.draft.iter().find(|a| act_id(a) == id).map(act_name) {
                Some("board_add") => "board",
                Some("story_add" | "wait_add") => "story",
                Some("task_add") => "task",
                _ => return,
            }
        };
        let act = format!("{kind}_remove");
        self.stage(json!({"act": act, "id": id}));
    }

    pub(crate) fn stage_move(&mut self, story: &str, board: &str) {
        self.stage(json!({"act": "story_move", "id": story, "board": board}));
    }

    /// Flip a task's human tag.
    pub(crate) fn stage_human(&mut self, task: &str) {
        let f = self.frame();
        let Some(human) = f.shown.stories.iter().flat_map(|s| &s.tasks).find(|t| t.id == task).map(|t| t.human) else {
            return;
        };
        self.stage(json!({"act": "task_set", "id": task, "fields": {"human": !human}}));
    }

    /// An empty editor for a new `kind` (board, story, wait, task) on `target`.
    pub(crate) fn form_new(&self, kind: &str, target: &str, l: &Lexicon) -> Form {
        let waits = match kind {
            "story" => self.picks(target, "", &[]),
            "board" => self.board_picks("", &[], l),
            _ => Vec::new(),
        };
        Form { kind: kind.to_string(), target: target.to_string(), waits, ..Form::default() }
    }

    /// The board's other stories, picked as in `on`.
    fn picks(&self, board: &str, me: &str, on: &[String]) -> Vec<(String, String, bool)> {
        self.frame()
            .shown
            .stories
            .iter()
            .filter(|s| s.board == board && s.id != me)
            .map(|s| (s.id.clone(), s.title.clone(), on.contains(&s.id)))
            .collect()
    }

    /// The other boards, picked as in `on`.
    fn board_picks(&self, me: &str, on: &[String], l: &Lexicon) -> Vec<(String, String, bool)> {
        self.frame()
            .shown
            .boards
            .iter()
            .filter(|b| b.id != me)
            .map(|b| (b.id.clone(), board_title(b, l), on.contains(&b.id)))
            .collect()
    }

    /// The editor filled from the board after the draft.
    pub(crate) fn form_edit(&self, id: &str, l: &Lexicon) -> Option<Form> {
        let f = self.frame();
        let v = &f.shown;
        let base = Form { id: id.to_string(), ..Form::default() };
        if let Some(b) = v.boards.iter().find(|b| b.id == id) {
            let waits = self.board_picks(id, &b.waits_for, l);
            return Some(Form { kind: "board".into(), title: b.title.clone(), a: b.details.clone(), waits, ..base });
        }
        if let Some(s) = v.stories.iter().find(|s| s.id == id) {
            return Some(match &s.kind {
                StoryKindView::Work { acceptance, out_of_scope, preconditions, waits_for } => Form {
                    kind: "story".into(),
                    title: s.title.clone(),
                    a: acceptance.clone(),
                    b: out_of_scope.clone(),
                    c: preconditions.clone(),
                    waits: self.picks(&s.board, id, waits_for),
                    ..base
                },
                StoryKindView::Wait { at } => Form { kind: "wait".into(), title: s.title.clone(), a: shown_at(at), ..base },
            });
        }
        let t = v.stories.iter().flat_map(|s| &s.tasks).find(|t| t.id == id)?;
        Some(Form { kind: "task".into(), title: t.title.clone(), a: t.details.clone(), ..base })
    }

    /// Stage what the editor holds: an add, or a set of the fields it
    /// changed. Nothing without a title or without a change.
    pub(crate) fn stage_form(&mut self, f: &Form) -> bool {
        if !f.ok() || self.viewing.is_some() {
            return false;
        }
        let title = f.title.trim();
        let picked: Vec<Value> = f.waits.iter().filter(|w| w.2).map(|w| Value::from(w.0.clone())).collect();
        if f.id.is_empty() {
            let id = mint();
            let mut act = Map::new();
            act.insert("id".into(), Value::from(id.clone()));
            act.insert("title".into(), Value::from(title));
            let act = match f.kind.as_str() {
                "board" => {
                    act.insert("act".into(), "board_add".into());
                    act.insert("state".into(), "planning".into());
                    if !picked.is_empty() {
                        act.insert("waits_for".into(), Value::Array(picked));
                    }
                    add(act, &[("details", &f.a)])
                }
                "story" => {
                    act.insert("act".into(), "story_add".into());
                    act.insert("board".into(), Value::from(f.target.clone()));
                    if !picked.is_empty() {
                        act.insert("waits_for".into(), Value::Array(picked));
                    }
                    add(act, &[("acceptance", &f.a), ("out_of_scope", &f.b), ("preconditions", &f.c)])
                }
                "wait" => {
                    act.insert("act".into(), "wait_add".into());
                    act.insert("board".into(), Value::from(f.target.clone()));
                    act.insert("at".into(), Value::from(wire_at(&f.a)));
                    Value::Object(act)
                }
                _ => {
                    act.insert("act".into(), "task_add".into());
                    act.insert("story".into(), Value::from(f.target.clone()));
                    add(act, &[("details", &f.a)])
                }
            };
            self.stage(act);
            if f.kind == "board" {
                self.selected = id;
            }
            return true;
        }
        let Some(was) = self.form_edit(&f.id, &Lexicon::of(self.lang)) else {
            return false;
        };
        let mut fields = Map::new();
        diff(&mut fields, "title", &was.title, title);
        let name = match f.kind.as_str() {
            "board" => {
                diff(&mut fields, "details", &was.a, &f.a);
                if f.waits.iter().map(|w| (&w.0, w.2)).ne(was.waits.iter().map(|w| (&w.0, w.2))) {
                    fields.insert("waits_for".into(), Value::Array(picked));
                }
                "board_set"
            }
            "story" => {
                diff(&mut fields, "acceptance", &was.a, &f.a);
                diff(&mut fields, "out_of_scope", &was.b, &f.b);
                diff(&mut fields, "preconditions", &was.c, &f.c);
                if f.waits.iter().map(|w| (&w.0, w.2)).ne(was.waits.iter().map(|w| (&w.0, w.2))) {
                    fields.insert("waits_for".into(), Value::Array(picked));
                }
                "story_set"
            }
            "wait" => {
                diff(&mut fields, "at", &wire_at(&was.a), &wire_at(&f.a));
                "story_set"
            }
            _ => {
                diff(&mut fields, "details", &was.a, &f.a);
                "task_set"
            }
        };
        if fields.is_empty() {
            return false;
        }
        self.stage(json!({"act": name, "id": f.id, "fields": fields}));
        true
    }

    /// Take back the latest act.
    pub(crate) fn undo(&mut self) -> bool {
        if self.draft.pop().is_none() {
            return false;
        }
        if self.draft.is_empty() {
            self.base_rev = None;
            self.replaces = None;
        }
        self.gen += 1;
        true
    }

    /// Drop the whole draft and leave it.
    pub(crate) fn discard(&mut self) {
        self.draft.clear();
        self.base_rev = None;
        self.replaces = None;
        self.gen += 1;
        self.editing = false;
        self.preview = None;
    }

    /// `+added ~changed -removed →moved`, the non-zero parts.
    pub(crate) fn summary(&self) -> String {
        let mut n = [0usize; 4];
        for a in self.acts() {
            match act_name(a) {
                "board_add" | "story_add" | "wait_add" | "task_add" => {
                    n[0] += 1 + a.get("tasks").and_then(Value::as_array).map_or(0, Vec::len);
                }
                "story_move" => n[3] += 1,
                x if x.ends_with("_remove") => n[2] += 1,
                _ => n[1] += 1,
            }
        }
        ["+", "~", "-", "→"]
            .iter()
            .zip(n)
            .filter(|(_, k)| *k > 0)
            .map(|(sign, k)| format!("{sign}{k}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn package_of(&self, acts: &[Value]) -> Value {
        let mut p = json!({"op": "board_ops", "summary": self.summary(), "base_rev": self.base_rev.unwrap_or(self.view.rev), "acts": acts});
        if let Some(r) = self.replaces {
            p["replaces"] = Value::from(r.to_string());
        }
        p
    }

    /// The acts on the board: the shown proposal's, else the draft's.
    pub(crate) fn acts(&self) -> &[Value] {
        match self.viewing.and_then(|id| self.pending.get(&id)) {
            Some(p) => p.get("acts").and_then(Value::as_array).map_or(&[], Vec::as_slice),
            None => &self.draft,
        }
    }

    /// The pending `board_ops` packages; a shown one that was decided leaves.
    pub(crate) fn adopt_pending(&mut self, pending: BTreeMap<u64, Value>) {
        self.pending = pending;
        if self.viewing.is_some_and(|id| !self.pending.contains_key(&id)) {
            self.close_proposal();
        }
    }

    /// Show pending package `id` on the board, marked like a draft.
    pub(crate) fn show_proposal(&mut self, id: u64) {
        if self.pending.contains_key(&id) {
            self.viewing = Some(id);
            self.managing = false;
            self.show = Show::Everything;
            self.gen += 1;
            self.preview = None;
        }
    }

    /// Back to the draft.
    pub(crate) fn close_proposal(&mut self) {
        if self.viewing.take().is_some() {
            self.gen += 1;
            self.preview = None;
        }
    }

    /// "Take over and continue": the shown proposal's acts become the
    /// draft, whose next version names it. A staged draft is replaced only
    /// when `replace` says so.
    pub(crate) fn take_over(&mut self, replace: bool) -> TakeOver {
        let Some((id, p)) = self.viewing.and_then(|id| self.pending.get(&id).map(|p| (id, p.clone()))) else {
            return TakeOver::Gone;
        };
        if !self.draft.is_empty() && !replace {
            return TakeOver::AskFirst;
        }
        self.draft = p.get("acts").and_then(Value::as_array).cloned().unwrap_or_default();
        self.base_rev = p.get("base_rev").and_then(Value::as_u64).or(Some(self.view.rev));
        self.replaces = Some(id);
        self.viewing = None;
        self.show = Show::Everything;
        self.editing = true;
        self.gen += 1;
        self.preview = None;
        TakeOver::Done
    }

    /// The draft as one `board_ops` package.
    pub(crate) fn package(&self) -> Option<Value> {
        (!self.draft.is_empty()).then(|| self.package_of(&self.draft))
    }

    /// Start a propose: the package, unless one is in flight already.
    pub(crate) fn send(&mut self) -> Option<Value> {
        if self.sending.is_some() {
            return None;
        }
        let p = self.package()?;
        self.sending = Some(self.draft.clone());
        Some(p)
    }

    /// A propose came back: on success the acts it carried leave the
    /// draft, whatever was staged meanwhile stays.
    pub(crate) fn sent(&mut self, ok: bool) {
        let Some(acts) = self.sending.take() else { return };
        if !ok || !self.draft.starts_with(&acts) {
            return;
        }
        self.draft.drain(..acts.len());
        self.gen += 1;
        self.replaces = None;
        if self.draft.is_empty() {
            self.discard();
        } else {
            self.base_rev = Some(self.view.rev);
        }
    }

    /// The stored form; "" while empty.
    pub(crate) fn draft_json(&self) -> String {
        if self.draft.is_empty() {
            return String::new();
        }
        json!({"v": DRAFT_VERSION, "base_rev": self.base_rev, "replaces": self.replaces, "acts": self.draft}).to_string()
    }

    /// Restore a stored draft for `workspace` unless one is staged already.
    pub(crate) fn load_draft(&mut self, workspace: &str, stored: &str) -> bool {
        if workspace != self.workspace || !self.draft.is_empty() || stored.is_empty() {
            return false;
        }
        let v: Value = match serde_json::from_str(stored) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(board_draft = "unreadable", error = %e);
                return false;
            }
        };
        let acts = v.get("acts").and_then(Value::as_array).filter(|a| a.iter().all(Value::is_object));
        let (Some(DRAFT_VERSION), Some(acts)) = (v.get("v").and_then(Value::as_u64), acts) else {
            let version = v.get("v").map(ToString::to_string).unwrap_or_default();
            tracing::warn!(board_draft = "unknown_version", v = %version);
            return false;
        };
        if acts.is_empty() {
            return false;
        }
        self.draft.clone_from(acts);
        self.base_rev = v.get("base_rev").and_then(Value::as_u64).or(Some(self.view.rev));
        self.replaces = v.get("replaces").and_then(Value::as_u64);
        self.gen += 1;
        self.editing = true;
        true
    }

    /// The draft to dry-run - acts or none, while editing - once per draft
    /// and board: the draft's `gen`, the board's `rev`, the package.
    pub(crate) fn preview_due(&mut self) -> Option<(u64, u64, Value)> {
        if self.draft.is_empty() && !self.editing && self.viewing.is_none() {
            self.preview = None;
            self.asked = None;
            return None;
        }
        let key = (self.gen, self.view.clone());
        if self.asked.as_ref() == Some(&key) {
            return None;
        }
        self.asked = Some(key);
        let payload = match self.viewing.and_then(|id| self.pending.get(&id)) {
            Some(p) => p.clone(),
            None => self.package_of(&self.draft),
        };
        Some((self.gen, self.view.rev, payload))
    }

    /// Take the engine's dry run of the draft at `gen` on board `rev`; an
    /// answer for another draft or board is dropped.
    pub(crate) fn adopt_preview(&mut self, gen: u64, rev: u64, p: Preview) {
        if gen == self.gen && rev == self.view.rev {
            self.preview = Some(p);
        }
    }

    /// The board after the draft, its marks and offers: once per render.
    pub(crate) fn frame(&self) -> Frame {
        #[cfg(test)]
        FRAMES.with(|c| c.set(c.get() + 1));
        // a shown proposal is read, not edited: it offers nothing
        let offers = match self.viewing {
            Some(_) => Offers::default(),
            None => self.preview.as_ref().map(|p| p.offers.clone()).unwrap_or_default(),
        };
        let Some(p) = self.preview.as_ref().filter(|_| !self.acts().is_empty()) else {
            return Frame { shown: self.view.clone(), marks: BTreeMap::new(), offers };
        };
        let mut shown = p.view.clone();
        let boards: BTreeSet<&str> = shown.boards.iter().map(|b| b.id.as_str()).collect();
        let at: BTreeMap<String, usize> = shown.stories.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        let tasks: BTreeSet<String> = shown.stories.iter().flat_map(|s| s.tasks.iter().map(|t| t.id.clone())).collect();
        let mut ghosts = Vec::new();
        let mut ghost_boards = Vec::new();
        for b in self.view.boards.iter().filter(|b| !boards.contains(b.id.as_str())) {
            ghosts.push(b.id.clone());
            ghost_boards.push(b.clone());
        }
        let mut ghost_stories = Vec::new();
        for s in &self.view.stories {
            match at.get(&s.id) {
                None => {
                    ghosts.push(s.id.clone());
                    ghosts.extend(s.tasks.iter().map(|t| t.id.clone()));
                    ghost_stories.push(s.clone());
                }
                Some(&i) => {
                    for t in s.tasks.iter().filter(|t| !tasks.contains(&t.id)) {
                        ghosts.push(t.id.clone());
                        shown.stories[i].tasks.push(t.clone());
                    }
                }
            }
        }
        shown.boards.extend(ghost_boards);
        shown.stories.extend(ghost_stories);
        let mut marks = BTreeMap::new();
        for a in self.acts() {
            let id = act_id(a).to_string();
            match act_name(a) {
                "board_add" | "story_add" | "wait_add" | "task_add" => {
                    for t in a.get("tasks").and_then(Value::as_array).into_iter().flatten() {
                        marks.insert(act_id(t).to_string(), MARK_ADDED);
                    }
                    marks.insert(id, MARK_ADDED);
                }
                "story_move" => {
                    if marks.get(&id) != Some(&MARK_ADDED) {
                        marks.insert(id, MARK_MOVED);
                    }
                }
                x if x.ends_with("_remove") => {
                    marks.insert(id, MARK_REMOVED);
                }
                _ => {
                    marks.entry(id).or_insert(MARK_CHANGED);
                }
            }
        }
        for g in ghosts {
            marks.insert(g, MARK_REMOVED);
        }
        Frame { shown, marks, offers }
    }

    /// `selected` while the board, a ghost or a staged board holds it.
    pub(crate) fn resolve(&mut self, f: &Frame) {
        let staged = self.draft.iter().any(|a| act_name(a) == "board_add" && act_id(a) == self.selected);
        if !staged {
            self.selected = resolve_selected(&f.shown, &self.selected);
        }
    }

    fn offered(f: &Frame, el: &str, act: &str) -> bool {
        f.marks.get(el) != Some(&MARK_REMOVED) && f.offers.acts.get(el).is_some_and(|a| a.iter().any(|x| x == act))
    }

    /// The nav after the draft, each board it touches marked.
    pub(crate) fn nav_in(&self, f: &Frame, l: &Lexicon) -> Vec<BoardNavRow> {
        let mut board_of: BTreeMap<&str, &str> = BTreeMap::new();
        for v in [&self.view, &f.shown] {
            for s in &v.stories {
                board_of.insert(s.id.as_str(), s.board.as_str());
                for t in &s.tasks {
                    board_of.insert(t.id.as_str(), s.board.as_str());
                }
            }
        }
        let mut touched: BTreeSet<&str> = BTreeSet::new();
        for id in f.marks.keys() {
            touched.extend(board_of.get(id.as_str()).copied());
            // a moved story touches the board it left
            if let Some(s) = self.view.stories.iter().find(|s| s.id == *id) {
                touched.insert(s.board.as_str());
            }
        }
        let mut rows = nav_rows(&f.shown, l, self.open.contains(FINISHED_KEY));
        for r in rows.iter_mut().filter(|r| !r.header) {
            let id = r.id.to_string();
            r.mark = f.marks.get(&id).copied().unwrap_or(if touched.contains(id.as_str()) { MARK_CHANGED } else { 0 });
        }
        rows
    }

    /// The selected board's table after the draft, marked, each row with
    /// the acts the dry run offers it.
    pub(crate) fn rows_in(&self, f: &Frame, l: &Lexicon) -> Vec<BoardTableRow> {
        // the filter is the core's own (`BoardView::filtered`), as board_view's
        let narrowed;
        let v = if self.show == Show::Everything {
            &f.shown
        } else {
            narrowed = self.narrowed(f);
            &narrowed
        };
        let mut rows = table_rows(v, &self.selected, &self.open, l);
        let titles: BTreeMap<&str, String> = f.shown.boards.iter().map(|b| (b.id.as_str(), board_title(b, l))).collect();
        let tasks: BTreeMap<&str, &TaskEntry> = v.stories.iter().flat_map(|s| &s.tasks).map(|t| (t.id.as_str(), t)).collect();
        // a mark goes to the committed task: the engine judges that one
        let committed: BTreeMap<&str, bool> =
            self.view.stories.iter().flat_map(|s| &s.tasks).map(|t| (t.id.as_str(), t.markable)).collect();
        for r in rows.iter_mut().filter(|r| r.kind != 0) {
            let key = r.key.to_string();
            r.mark = f.marks.get(&key).copied().unwrap_or(0);
            if let Some(t) = tasks.get(key.as_str()) {
                r.marks = t.marks.iter().map(|m| format!("{} {}", mark_glyph(m.mark), m.seat)).collect::<Vec<_>>().join("  ").into();
                r.my_mark = t.marks.iter().find(|m| m.seat == self.me).map_or(0, |m| mark_index(m.mark));
                r.markable = committed.get(key.as_str()).copied().unwrap_or(false)
                    && self.viewing.is_none()
                    && !matches!(r.mark, MARK_ADDED | MARK_REMOVED);
            }
            let has = |act: &str| Self::offered(f, &key, act);
            r.can_edit = has("set");
            r.can_remove = has("remove");
            if r.kind == 1 {
                r.can_task = has("task_add");
                r.can_done = has("done");
                r.can_discard = has("discarded");
                let moves: Vec<&String> = f.offers.moves.get(&key).into_iter().flatten().collect();
                r.can_move = r.mark != MARK_REMOVED && !moves.is_empty();
                if r.can_move {
                    let ids: Vec<slint::SharedString> = moves.iter().map(|m| m.as_str().into()).collect();
                    let labels: Vec<slint::SharedString> =
                        moves.iter().map(|m| titles.get(m.as_str()).cloned().unwrap_or_default().into()).collect();
                    r.move_ids = slint::ModelRc::new(slint::VecModel::from(ids));
                    r.move_labels = slint::ModelRc::new(slint::VecModel::from(labels));
                }
            }
        }
        rows
    }

    /// The selected board's head after the draft: what the badge offers,
    /// whether it edits, takes stories, goes.
    pub(crate) fn head_in(&self, f: &Frame, l: &Lexicon) -> Option<Head> {
        let mut h = head(&f.shown, &self.selected, l)?;
        let has = |act: &str| Self::offered(f, &self.selected, act);
        h.steps = [Phase::Planning, Phase::Execution, Phase::Finished]
            .into_iter()
            .filter(|p| has(p.as_str()))
            .map(phase_index)
            .collect();
        h.can_edit = has("set");
        h.can_remove = has("remove");
        h.can_story = has("story_add");
        h.mark = f.marks.get(&self.selected).copied().unwrap_or(0);
        if h.mark == 0 {
            h.mark = self.nav_in(f, l).iter().find(|r| r.id == self.selected.as_str()).map_or(0, |r| r.mark);
        }
        Some(h)
    }

    /// The table under the filter (the core's `BoardView::filtered`, as
    /// board_view's); what the draft marks always stays.
    fn narrowed(&self, f: &Frame) -> BoardView {
        let mut v = f.shown.filtered(&BoardFilter { board: None, show: self.show });
        let marked = |id: &str| f.marks.contains_key(id);
        let kept: BTreeMap<String, BTreeSet<String>> =
            v.stories.iter().map(|s| (s.id.clone(), s.tasks.iter().map(|t| t.id.clone()).collect())).collect();
        // rebuilt in the board's own order, so a kept row stays in place
        v.stories = f
            .shown
            .stories
            .iter()
            .filter_map(|s| {
                let passed = kept.get(&s.id);
                let tasks: Vec<TaskEntry> = s
                    .tasks
                    .iter()
                    .filter(|t| marked(&t.id) || passed.is_some_and(|k| k.contains(&t.id)))
                    .cloned()
                    .collect();
                (passed.is_some() || marked(&s.id) || !tasks.is_empty()).then(|| StoryEntry { tasks, ..s.clone() })
            })
            .collect();
        v
    }

    /// A set filter that leaves nothing of a board with stories.
    #[cfg(test)]
    pub(crate) fn nothing_matches(&self, l: &Lexicon) -> bool {
        let f = self.frame();
        self.nothing_in(&f, &self.rows_in(&f, l))
    }

    /// [`Self::nothing_matches`] over rows already built for `f`.
    pub(crate) fn nothing_in(&self, f: &Frame, rows: &[BoardTableRow]) -> bool {
        self.show != Show::Everything && rows.is_empty() && f.shown.stories.iter().any(|s| s.board == self.selected)
    }

    /// The boards to manage, with their waits-for: from the second board on.
    pub(crate) fn manage_rows(&self, f: &Frame, l: &Lexicon) -> Vec<BoardNavRow> {
        if f.shown.boards.iter().filter(|b| f.marks.get(&b.id) != Some(&MARK_REMOVED)).count() < 2 {
            return Vec::new();
        }
        let mut rows: Vec<BoardNavRow> =
            self.nav_in(f, l).into_iter().filter(|r| !r.header && !r.placeholder).collect();
        let finished = nav_rows(&f.shown, l, true);
        for r in finished.into_iter().filter(|r| !r.header && !r.placeholder && r.group == 2) {
            if !rows.iter().any(|x| x.id == r.id) {
                rows.push(r);
            }
        }
        for r in &mut rows {
            r.can_edit = Self::offered(f, r.id.as_str(), "set");
        }
        rows
    }

    /// The would-be-void line of the latest dry run, localized; "" while none.
    pub(crate) fn void_line(&self, l: &Lexicon) -> String {
        let Some(p) = self.preview.as_ref().filter(|_| !self.acts().is_empty()) else {
            return String::new();
        };
        if let Some(reason) = p.advisories.iter().find_map(|a| a.strip_prefix(WOULD_VOID_PREFIX)) {
            return l.bd_would_void.replace("{reason}", reason);
        }
        p.refusals.first().map(|r| l.bd_refused.replace("{reason}", r)).unwrap_or_default()
    }

    /// The nav after the draft (tests).
    #[cfg(test)]
    pub(crate) fn nav(&self, l: &Lexicon) -> Vec<BoardNavRow> {
        self.nav_in(&self.frame(), l)
    }

    /// The table after the draft (tests).
    #[cfg(test)]
    pub(crate) fn rows(&self, l: &Lexicon) -> Vec<BoardTableRow> {
        self.rows_in(&self.frame(), l)
    }

    /// The head after the draft (tests).
    #[cfg(test)]
    pub(crate) fn head(&self, l: &Lexicon) -> Option<Head> {
        self.head_in(&self.frame(), l)
    }
}
