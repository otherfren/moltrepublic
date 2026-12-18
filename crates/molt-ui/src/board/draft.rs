// SPDX-License-Identifier: GPL-3.0-or-later
//! The board draft (`docs_archive/robo_scrum/board_graph.md` §6): staged acts, the
//! engine's dry run of them, and the graph and nav they mark. What a card
//! offers is the dry run's `offers` - the fold's own checks; nothing here
//! judges an act.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::board_fold::{Offers, Phase, OP};
use molt_core::board_review::WOULD_VOID_PREFIX;
use molt_core::board_view::{BoardView, Show, TaskEntry, TaskKindView};
use serde_json::{json, Map, Value};

use super::layout::connect_targets;
use super::{board_title, head, nav_rows, phase_index, resolve_selected, BoardUi, Head};
use crate::i18n::Lexicon;
use crate::BoardNavRow;

pub(crate) const MARK_ADDED: i32 = 1;
pub(crate) const MARK_CHANGED: i32 = 2;
pub(crate) const MARK_REMOVED: i32 = 3;
pub(crate) const MARK_MOVED: i32 = 4;

/// 2: `task_ops` (`docs_archive/robo_scrum/board_graph.md` §3.1); a `board_ops` draft is dropped.
const DRAFT_VERSION: u64 = 2;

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

/// The element editor's fields: `a` a board's or task's details or a
/// time conditional's time; `b`..`d` a task's acceptance, out of scope,
/// preconditions.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Form {
    /// `board`, `task` or `time`.
    pub(crate) kind: String,
    /// "" for a new element.
    pub(crate) id: String,
    /// A new task's board.
    pub(crate) target: String,
    pub(crate) title: String,
    pub(crate) a: String,
    pub(crate) b: String,
    pub(crate) c: String,
    pub(crate) d: String,
    pub(crate) human: bool,
    /// The waits-for pick: id, label, picked.
    pub(crate) waits: Vec<(String, String, bool)>,
    /// Shown, not edited: nothing stages from it.
    pub(crate) readonly: bool,
}

impl Form {
    /// Whether the form can be staged: a title.
    pub(crate) fn ok(&self) -> bool {
        !self.title_missing() && !self.at_missing()
    }

    pub(crate) fn title_missing(&self) -> bool {
        self.title.trim().is_empty()
    }

    /// A conditional's time is empty or does not parse.
    pub(crate) fn at_missing(&self) -> bool {
        self.kind == "time" && molt_core::datetime::parse_datetime(&wire_at(&self.a)).is_none()
    }

    /// The optional task fields start unfolded when one is filled.
    pub(crate) fn more(&self) -> bool {
        self.kind == "task" && [&self.b, &self.c, &self.d].iter().any(|t| !t.trim().is_empty())
    }
}

#[cfg(test)]
thread_local! {
    /// Frames built on this thread (cost tests).
    pub(crate) static FRAMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One render's worth of the board after the draft: built once, read by
/// the nav, the head and the graph.
pub(crate) struct Frame {
    /// The board after the draft, with what it removes still listed.
    pub(crate) shown: BoardView,
    pub(crate) marks: BTreeMap<String, i32>,
    /// The dry run's offers; empty until it lands.
    pub(crate) offers: Offers,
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

fn state_name(state: i32) -> &'static str {
    match state {
        0 => "planning",
        1 => "execution",
        _ => "finished",
    }
}

pub(super) fn act_id(a: &Value) -> &str {
    a.get("id").and_then(Value::as_str).unwrap_or("")
}

pub(super) fn act_name(a: &Value) -> &str {
    a.get("act").and_then(Value::as_str).unwrap_or("")
}

/// `2026-12-01 09:30` as the wire's `2026-12-01T09:30`.
fn wire_at(s: &str) -> String {
    s.trim().replacen(' ', "T", 1)
}

pub(super) fn shown_at(s: &str) -> String {
    s.replacen('T', " ", 1)
}

#[cfg(test)]
thread_local! {
    /// A fixed clock for tests.
    pub(crate) static CLOCK: std::cell::Cell<Option<chrono::NaiveDateTime>> = const { std::cell::Cell::new(None) };
}

/// The clock's minute, as the editor spells a time.
pub(crate) fn now_utc() -> String {
    let now = chrono::Utc::now().naive_utc();
    #[cfg(test)]
    let now = CLOCK.with(std::cell::Cell::get).unwrap_or(now);
    shown_at(&molt_core::datetime::fmt_datetime(now))
}

/// Put `key` into `fields` when `now` differs from `was`.
fn diff(fields: &mut Map<String, Value>, key: &str, was: &str, now: &str) {
    if was != now {
        fields.insert(key.to_string(), Value::from(now));
    }
}

/// Put the non-empty text fields into `act`.
fn add(mut act: Map<String, Value>, texts: &[(&str, &str)]) -> Value {
    for (k, v) in texts {
        if !v.trim().is_empty() {
            act.insert((*k).to_string(), Value::from(*v));
        }
    }
    Value::Object(act)
}

fn picked(waits: &[(String, String, bool)]) -> Vec<Value> {
    waits.iter().filter(|w| w.2).map(|w| Value::from(w.0.clone())).collect()
}

fn pick_changed(now: &[(String, String, bool)], was: &[(String, String, bool)]) -> bool {
    now.iter().filter(|w| w.2).map(|w| &w.0).ne(was.iter().filter(|w| w.2).map(|w| &w.0))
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
    pub(crate) fn stage_task(&mut self, board: &str, title: &str) -> String {
        let id = mint();
        self.stage(json!({"act": "task_add", "id": id, "board": board, "title": title}));
        id
    }

    /// The badge's choice: 0 planning, 1 execution, 2 finished.
    pub(crate) fn stage_state(&mut self, board: &str, state: i32) {
        self.stage(json!({"act": "board_set", "id": board, "fields": {"state": state_name(state)}}));
    }

    pub(crate) fn stage_close(&mut self, task: &str, verdict: &str) {
        self.stage(json!({"act": "task_close", "id": task, "verdict": verdict}));
    }

    /// Remove a board or task, known from the board or the draft.
    pub(crate) fn stage_remove(&mut self, id: &str) {
        let f = self.frame();
        let kind = if f.shown.boards.iter().any(|b| b.id == id) {
            "board"
        } else if f.shown.tasks.iter().any(|t| t.id == id) {
            "task"
        } else {
            match self.draft.iter().find(|a| act_id(a) == id).map(act_name) {
                Some("board_add") => "board",
                Some("task_add") => "task",
                _ => return,
            }
        };
        let act = format!("{kind}_remove");
        self.stage(json!({"act": act, "id": id}));
    }

    pub(crate) fn stage_move(&mut self, task: &str, board: &str) {
        self.stage(json!({"act": "task_move", "id": task, "board": board}));
    }

    /// A new place in the board's order: before `before`, or last.
    pub(crate) fn stage_place(&mut self, task: &str, before: Option<&str>) {
        let mut act = json!({"act": "task_place", "id": task});
        if let Some(b) = before {
            act["before"] = Value::from(b);
        }
        self.stage(act);
    }

    /// Task `id`'s waits-for as the draft leaves it: its latest staged
    /// value, else the shown board's. The dry run may lag a click behind.
    pub(crate) fn waits_now(&self, f: &Frame, id: &str) -> Vec<String> {
        let staged = self.draft.iter().rev().find_map(|a| {
            if act_id(a) != id {
                return None;
            }
            let w = match act_name(a) {
                "task_set" => a.get("fields").and_then(|x| x.get("waits_for")),
                "task_add" => Some(a.get("waits_for").unwrap_or(&Value::Null)),
                _ => None,
            }?;
            Some(w.as_array().map(|l| l.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default())
        });
        staged.unwrap_or_else(|| f.shown.tasks.iter().find(|t| t.id == id).map(|t| t.waits_for.clone()).unwrap_or_default())
    }

    /// The tasks of `board` that are not removed, as the layout takes them,
    /// with the draft's latest waits-for.
    pub(crate) fn layout_input(&self, f: &Frame, board: &str) -> Vec<super::layout::TaskIn> {
        f.shown
            .tasks
            .iter()
            .filter(|t| t.board == board && f.marks.get(&t.id) != Some(&MARK_REMOVED))
            .map(|t| super::layout::TaskIn {
                id: t.id.clone(),
                waits_for: self.waits_now(f, &t.id),
                conditional: matches!(t.kind, TaskKindView::Time { .. }),
                closed: t.verdict.is_some(),
            })
            .collect()
    }

    /// Connect mode's click on `target`: add or lift it on the source's
    /// waits-for. Nothing when it is neither offered.
    pub(crate) fn connect_click(&mut self, target: &str) -> bool {
        let Some(from) = self.connect.clone() else { return false };
        let f = self.frame();
        let Some(board) = f.shown.tasks.iter().find(|t| t.id == from).map(|t| t.board.clone()) else {
            return false;
        };
        let offer = connect_targets(&self.layout_input(&f, &board), &from);
        let mut waits = self.waits_now(&f, &from);
        if offer.lift.contains(target) {
            waits.retain(|w| w != target);
        } else if offer.add.contains(target) {
            waits.push(target.to_string());
        } else {
            return false;
        }
        self.stage(json!({"act": "task_set", "id": from, "fields": {"waits_for": waits}}));
        true
    }

    /// An empty editor for a new `kind` (board, task, time) on `target`.
    pub(crate) fn form_new(&self, kind: &str, target: &str) -> Form {
        let waits = match kind {
            "task" | "time" => self.picks(target, ""),
            "board" => self.board_picks("", &[]),
            _ => Vec::new(),
        };
        Form { kind: kind.to_string(), target: target.to_string(), waits, ..Form::default() }
    }

    /// The board's tasks `me` may wait for without a cycle, picked as now.
    fn picks(&self, board: &str, me: &str) -> Vec<(String, String, bool)> {
        let f = self.frame();
        let input = self.layout_input(&f, board);
        let (on, may): (Vec<String>, Option<BTreeSet<String>>) = if me.is_empty() {
            (Vec::new(), None)
        } else {
            let t = connect_targets(&input, me);
            (self.waits_now(&f, me), Some(t.add.union(&t.lift).cloned().collect()))
        };
        f.shown
            .tasks
            .iter()
            .filter(|t| input.iter().any(|i| i.id == t.id) && t.id != me)
            .filter(|t| may.as_ref().map_or(true, |m| m.contains(&t.id)))
            .map(|t| {
                let label = if t.rank == u32::MAX { t.title.clone() } else { format!("#{} {}", t.rank, t.title) };
                (t.id.clone(), label, on.contains(&t.id))
            })
            .collect()
    }

    /// The other boards, picked as in `on`.
    fn board_picks(&self, me: &str, on: &[String]) -> Vec<(String, String, bool)> {
        self.frame()
            .shown
            .boards
            .iter()
            .filter(|b| b.id != me)
            .map(|b| (b.id.clone(), board_title(b), on.contains(&b.id)))
            .collect()
    }

    /// Task `id`'s modal: editable where the draft offers its edit, else
    /// read-only.
    pub(crate) fn form_open(&self, id: &str) -> Option<Form> {
        let readonly = !Self::offered(&self.frame(), id, "set");
        self.form_edit(id).map(|f| Form { readonly, ..f })
    }

    /// The editor filled from the board after the draft.
    pub(crate) fn form_edit(&self, id: &str) -> Option<Form> {
        let f = self.frame();
        let v = &f.shown;
        let base = Form { id: id.to_string(), ..Form::default() };
        if let Some(b) = v.boards.iter().find(|b| b.id == id) {
            let waits = self.board_picks(id, &b.waits_for);
            return Some(Form { kind: "board".into(), title: b.title.clone(), a: b.details.clone(), waits, ..base });
        }
        let t = v.tasks.iter().find(|t| t.id == id)?;
        let waits = self.picks(&t.board, id);
        Some(match &t.kind {
            TaskKindView::Work { details, acceptance, out_of_scope, preconditions, human } => Form {
                kind: "task".into(),
                title: t.title.clone(),
                a: details.clone(),
                b: acceptance.clone(),
                c: out_of_scope.clone(),
                d: preconditions.clone(),
                human: *human,
                waits,
                ..base
            },
            TaskKindView::Time { at } => Form { kind: "time".into(), title: t.title.clone(), a: shown_at(at), waits, ..base },
        })
    }

    /// Stage what the editor holds: an add, or a set of the fields it
    /// changed. Nothing without a title or without a change.
    pub(crate) fn stage_form(&mut self, f: &Form) -> bool {
        if !f.ok() || f.readonly || self.viewing.is_some() {
            return false;
        }
        let title = f.title.trim();
        let picked = picked(&f.waits);
        if f.id.is_empty() {
            let id = mint();
            let mut act = Map::new();
            act.insert("id".into(), Value::from(id.clone()));
            act.insert("title".into(), Value::from(title));
            if !picked.is_empty() {
                act.insert("waits_for".into(), Value::Array(picked));
            }
            let act = match f.kind.as_str() {
                "board" => {
                    act.insert("act".into(), "board_add".into());
                    act.insert("state".into(), "planning".into());
                    add(act, &[("details", &f.a)])
                }
                "time" => {
                    act.insert("act".into(), "task_add".into());
                    act.insert("board".into(), Value::from(f.target.clone()));
                    act.insert("at".into(), Value::from(wire_at(&f.a)));
                    Value::Object(act)
                }
                _ => {
                    act.insert("act".into(), "task_add".into());
                    act.insert("board".into(), Value::from(f.target.clone()));
                    if f.human {
                        act.insert("human".into(), Value::Bool(true));
                    }
                    add(act, &[("details", &f.a), ("acceptance", &f.b), ("out_of_scope", &f.c), ("preconditions", &f.d)])
                }
            };
            self.stage(act);
            if f.kind == "board" {
                self.selected = id;
            }
            return true;
        }
        let Some(was) = self.form_edit(&f.id) else {
            return false;
        };
        let mut fields = Map::new();
        diff(&mut fields, "title", &was.title, title);
        match f.kind.as_str() {
            "time" => diff(&mut fields, "at", &wire_at(&was.a), &wire_at(&f.a)),
            "task" => {
                diff(&mut fields, "details", &was.a, &f.a);
                diff(&mut fields, "acceptance", &was.b, &f.b);
                diff(&mut fields, "out_of_scope", &was.c, &f.c);
                diff(&mut fields, "preconditions", &was.d, &f.d);
                if f.human != was.human {
                    fields.insert("human".into(), Value::Bool(f.human));
                }
            }
            _ => diff(&mut fields, "details", &was.a, &f.a),
        }
        if pick_changed(&f.waits, &was.waits) {
            fields.insert("waits_for".into(), Value::Array(picked));
        }
        if fields.is_empty() {
            return false;
        }
        let name = if f.kind == "board" { "board_set" } else { "task_set" };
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
                "board_add" | "task_add" => n[0] += 1,
                "task_move" => n[3] += 1,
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
        let mut p = json!({"op": OP, "summary": self.summary(), "base_rev": self.base_rev.unwrap_or(self.view.rev), "acts": acts});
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

    /// The pending `task_ops` packages; a shown one that was decided leaves.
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

    /// The draft as one `task_ops` package.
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
            self.preview_for = None;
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
            self.preview_for = Some((gen, rev));
        }
    }

    /// The latest dry run is of this draft on this board.
    pub(crate) fn fresh(&self) -> bool {
        self.preview_for == Some((self.gen, self.view.rev))
    }

    /// A card menu's act, staged only while the current dry run offers it.
    pub(crate) fn menu_act(&mut self, id: &str, act: &str) -> bool {
        if !matches!(act, "remove" | "done" | "discarded") || !self.fresh() || !Self::offered(&self.frame(), id, act) {
            return false;
        }
        match act {
            "remove" => self.stage_remove(id),
            verdict => self.stage_close(id, verdict),
        }
        true
    }

    /// A card menu's move, staged only while the current dry run offers it.
    pub(crate) fn menu_move(&mut self, id: &str, board: &str) -> bool {
        let f = self.frame();
        if !self.fresh() || f.marks.get(id) == Some(&MARK_REMOVED) || !f.offers.moves.get(id).is_some_and(|m| m.iter().any(|b| b == board)) {
            return false;
        }
        self.stage_move(id, board);
        true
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
        let tasks: BTreeSet<&str> = shown.tasks.iter().map(|t| t.id.as_str()).collect();
        let ghost_boards: Vec<_> = self.view.boards.iter().filter(|b| !boards.contains(b.id.as_str())).cloned().collect();
        let ghost_tasks: Vec<TaskEntry> = self.view.tasks.iter().filter(|t| !tasks.contains(t.id.as_str())).cloned().collect();
        let mut marks = BTreeMap::new();
        for a in self.acts() {
            let id = act_id(a).to_string();
            match act_name(a) {
                "board_add" | "task_add" => {
                    marks.insert(id, MARK_ADDED);
                }
                "task_move" => {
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
        for g in ghost_boards.iter().map(|b| &b.id).chain(ghost_tasks.iter().map(|t| &t.id)) {
            marks.insert(g.clone(), MARK_REMOVED);
        }
        shown.boards.extend(ghost_boards);
        shown.tasks.extend(ghost_tasks);
        Frame { shown, marks, offers }
    }

    /// `selected` while the board, a ghost or a staged board holds it.
    pub(crate) fn resolve(&mut self, f: &Frame) {
        let staged = self.draft.iter().any(|a| act_name(a) == "board_add" && act_id(a) == self.selected);
        if !staged {
            self.selected = resolve_selected(&f.shown, &self.selected);
        }
    }

    pub(crate) fn offered(f: &Frame, el: &str, act: &str) -> bool {
        f.marks.get(el) != Some(&MARK_REMOVED) && f.offers.acts.get(el).is_some_and(|a| a.iter().any(|x| x == act))
    }

    /// The nav after the draft, each board it touches marked.
    pub(crate) fn nav_in(&self, f: &Frame, l: &Lexicon) -> Vec<BoardNavRow> {
        let mut board_of: BTreeMap<&str, &str> = BTreeMap::new();
        for v in [&self.view, &f.shown] {
            for t in &v.tasks {
                board_of.insert(t.id.as_str(), t.board.as_str());
            }
        }
        let mut touched: BTreeSet<&str> = BTreeSet::new();
        for id in f.marks.keys() {
            touched.extend(board_of.get(id.as_str()).copied());
            // a moved task touches the board it left
            if let Some(t) = self.view.tasks.iter().find(|t| t.id == *id) {
                touched.insert(t.board.as_str());
            }
        }
        let mut rows = nav_rows(&f.shown, l, self.finished_open);
        for r in rows.iter_mut().filter(|r| !r.header) {
            let id = r.id.to_string();
            r.mark = f.marks.get(&id).copied().unwrap_or(if touched.contains(id.as_str()) { MARK_CHANGED } else { 0 });
        }
        rows
    }

    /// The selected board's head after the draft: what the badge offers,
    /// whether it edits, takes tasks, goes.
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
        h.can_task = has("task_add");
        h.mark = f.marks.get(&self.selected).copied().unwrap_or(0);
        if h.mark == 0 {
            h.mark = self.nav_in(f, l).iter().find(|r| r.id == self.selected.as_str()).map_or(0, |r| r.mark);
        }
        Some(h)
    }

    /// Whether the filter keeps `t` undimmed; what the draft marks always stays.
    pub(crate) fn kept(&self, f: &Frame, t: &TaskEntry) -> bool {
        self.show.keeps(t) || f.marks.contains_key(&t.id)
    }

    /// The filter is worth showing: one is set, or some option keeps a
    /// non-empty part of the selected board's tasks, not all of them.
    pub(crate) fn filter_shown(&self, f: &Frame) -> bool {
        if self.show != Show::Everything {
            return true;
        }
        let tasks: Vec<&TaskEntry> = f
            .shown
            .tasks
            .iter()
            .filter(|t| t.board == self.selected && f.marks.get(&t.id) != Some(&MARK_REMOVED))
            .collect();
        [Show::Mine, Show::Problem, Show::Human].into_iter().any(|s| {
            let n = tasks.iter().filter(|t| s.keeps(t)).count();
            n > 0 && n < tasks.len()
        })
    }

    /// The boards to manage, with their waits-for: from the second board on.
    pub(crate) fn manage_rows(&self, f: &Frame, l: &Lexicon) -> Vec<BoardNavRow> {
        if f.shown.boards.iter().filter(|b| f.marks.get(&b.id) != Some(&MARK_REMOVED)).count() < 2 {
            return Vec::new();
        }
        let mut rows: Vec<BoardNavRow> = self.nav_in(f, l).into_iter().filter(|r| !r.header).collect();
        let finished = nav_rows(&f.shown, l, true);
        for r in finished.into_iter().filter(|r| !r.header && r.group == 2) {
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

    /// The head after the draft (tests).
    #[cfg(test)]
    pub(crate) fn head(&self, l: &Lexicon) -> Option<Head> {
        self.head_in(&self.frame(), l)
    }
}
