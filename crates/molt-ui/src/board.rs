// SPDX-License-Identifier: GPL-3.0-or-later
//! The read-only Robo-Scrum board (`docs/06_robo_scrum.md` §4.7, C§7):
//! the nav and table rows from a `BoardView`. Pure; the window wiring is
//! `actions/board.rs`.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::board_fold::{short_id, BoardsState, Phase, StoryStatus, Verdict, GENERAL_BOARD_ID};
use molt_core::board_review::WOULD_VOID_PREFIX;
use molt_core::board_view::{board_view_of, BoardEntry, BoardView, Progress, StoryEntry, StoryKindView};
use serde_json::{json, Value};

use crate::i18n::Lexicon;
use crate::{BoardNavRow, BoardTableRow};

/// The fold key of the nav's finished group.
pub(crate) const FINISHED_KEY: &str = "nav:finished";

/// The pane's UI-local state between pushes.
pub(crate) struct BoardUi {
    pub(crate) workspace: String,
    pub(crate) lang: i32,
    pub(crate) view: BoardView,
    pub(crate) selected: String,
    pub(crate) open: BTreeSet<String>,
    /// The staged acts, canonical, in order.
    pub(crate) draft: Vec<Value>,
    /// Bumps on every draft change.
    pub(crate) gen: u64,
    pub(crate) editing: bool,
    pub(crate) preview: Option<Preview>,
    /// The draft and board the latest dry run was asked for.
    asked: Option<(u64, BoardView)>,
}

/// The engine's dry run of the draft.
pub(crate) struct Preview {
    pub(crate) view: BoardView,
    pub(crate) advisories: Vec<String>,
}

pub(crate) const MARK_ADDED: i32 = 1;
pub(crate) const MARK_CHANGED: i32 = 2;
pub(crate) const MARK_REMOVED: i32 = 3;
pub(crate) const MARK_MOVED: i32 = 4;

impl Default for BoardUi {
    fn default() -> Self {
        BoardUi {
            workspace: String::new(),
            lang: 0,
            view: parse_view(None),
            selected: String::new(),
            open: BTreeSet::new(),
            draft: Vec::new(),
            gen: 0,
            editing: false,
            preview: None,
            asked: None,
        }
    }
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

fn act_id(a: &Value) -> &str {
    a.get("id").and_then(Value::as_str).unwrap_or("")
}

fn act_name(a: &Value) -> &str {
    a.get("act").and_then(Value::as_str).unwrap_or("")
}

impl BoardUi {
    fn stage(&mut self, act: Value) {
        self.draft.push(act);
        self.gen += 1;
        self.editing = true;
    }

    /// A new board in planning; it becomes the selected one.
    pub(crate) fn stage_board(&mut self, title: &str) -> String {
        let id = mint();
        self.stage(json!({"act": "board_add", "id": id, "title": title, "state": "planning"}));
        self.selected.clone_from(&id);
        id
    }

    pub(crate) fn stage_story(&mut self, board: &str, title: &str) -> String {
        let id = mint();
        self.stage(json!({"act": "story_add", "id": id, "board": board, "title": title}));
        id
    }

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
        let shown = self.shown();
        let kind = if shown.boards.iter().any(|b| b.id == id) {
            "board"
        } else if shown.stories.iter().any(|s| s.id == id) {
            "story"
        } else if shown.stories.iter().any(|s| s.tasks.iter().any(|t| t.id == id)) {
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

    /// Take back the latest act.
    pub(crate) fn undo(&mut self) -> bool {
        if self.draft.pop().is_none() {
            return false;
        }
        self.gen += 1;
        true
    }

    /// Drop the whole draft and leave it.
    pub(crate) fn discard(&mut self) {
        self.draft.clear();
        self.gen += 1;
        self.editing = false;
        self.preview = None;
    }

    /// `+added ~changed -removed →moved`, the non-zero parts.
    pub(crate) fn summary(&self) -> String {
        let mut n = [0usize; 4];
        for a in &self.draft {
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

    /// The draft as one `board_ops` package.
    pub(crate) fn package(&self) -> Option<Value> {
        if self.draft.is_empty() {
            return None;
        }
        Some(json!({"op": "board_ops", "summary": self.summary(), "base_rev": self.view.rev, "acts": self.draft}))
    }

    /// The stored form; "" while empty.
    pub(crate) fn draft_json(&self) -> String {
        if self.draft.is_empty() {
            return String::new();
        }
        json!({"v": 1, "acts": self.draft}).to_string()
    }

    /// Restore a stored draft for `workspace` unless one is staged already.
    pub(crate) fn load_draft(&mut self, workspace: &str, stored: &str) -> bool {
        if workspace != self.workspace || !self.draft.is_empty() || stored.is_empty() {
            return false;
        }
        let acts = match serde_json::from_str::<Value>(stored) {
            Ok(v) => v.get("acts").and_then(Value::as_array).cloned().unwrap_or_default(),
            Err(e) => {
                tracing::warn!(error = %e, "board_draft=unreadable");
                return false;
            }
        };
        if acts.is_empty() {
            return false;
        }
        self.draft = acts;
        self.gen += 1;
        self.editing = true;
        true
    }

    /// The package to dry-run, once per draft and board.
    pub(crate) fn preview_due(&mut self) -> Option<Value> {
        if self.draft.is_empty() {
            self.preview = None;
            self.asked = None;
            return None;
        }
        let key = (self.gen, self.view.clone());
        if self.asked.as_ref() == Some(&key) {
            return None;
        }
        self.asked = Some(key);
        self.package()
    }

    /// Take the engine's dry run of the draft at `gen`; an older one is dropped.
    pub(crate) fn adopt_preview(&mut self, gen: u64, view: BoardView, advisories: Vec<String>) {
        if gen == self.gen && !self.draft.is_empty() {
            self.preview = Some(Preview { view, advisories });
        }
    }

    /// The board after the draft, with what it removes still listed.
    pub(crate) fn shown(&self) -> std::borrow::Cow<'_, BoardView> {
        let Some(p) = self.preview.as_ref().filter(|_| !self.draft.is_empty()) else {
            return std::borrow::Cow::Borrowed(&self.view);
        };
        let mut v = p.view.clone();
        for b in &self.view.boards {
            if !v.boards.iter().any(|x| x.id == b.id) {
                v.boards.push(b.clone());
            }
        }
        for s in &self.view.stories {
            match v.stories.iter_mut().find(|x| x.id == s.id) {
                None => v.stories.push(s.clone()),
                Some(x) => {
                    for t in &s.tasks {
                        if !x.tasks.iter().any(|y| y.id == t.id) {
                            x.tasks.push(t.clone());
                        }
                    }
                }
            }
        }
        std::borrow::Cow::Owned(v)
    }

    /// What the dry run no longer holds.
    fn ghosts(&self) -> BTreeSet<String> {
        let Some(p) = self.preview.as_ref().filter(|_| !self.draft.is_empty()) else {
            return BTreeSet::new();
        };
        let boards = self.view.boards.iter().map(|b| &b.id).filter(|id| !p.view.boards.iter().any(|x| x.id == **id));
        let stories = self.view.stories.iter().map(|s| &s.id).filter(|id| !p.view.stories.iter().any(|x| x.id == **id));
        let tasks = self
            .view
            .stories
            .iter()
            .flat_map(|s| s.tasks.iter().map(|t| &t.id))
            .filter(|id| !p.view.stories.iter().any(|s| s.tasks.iter().any(|t| t.id == **id)));
        boards.chain(stories).chain(tasks).cloned().collect()
    }

    /// The draft mark per element id.
    fn marks(&self) -> BTreeMap<String, i32> {
        let mut m = BTreeMap::new();
        for a in &self.draft {
            let id = act_id(a).to_string();
            match act_name(a) {
                "board_add" | "story_add" | "wait_add" | "task_add" => {
                    for t in a.get("tasks").and_then(Value::as_array).into_iter().flatten() {
                        m.insert(act_id(t).to_string(), MARK_ADDED);
                    }
                    m.insert(id, MARK_ADDED);
                }
                "story_move" => {
                    if m.get(&id) != Some(&MARK_ADDED) {
                        m.insert(id, MARK_MOVED);
                    }
                }
                x if x.ends_with("_remove") => {
                    m.insert(id, MARK_REMOVED);
                }
                _ => {
                    m.entry(id).or_insert(MARK_CHANGED);
                }
            }
        }
        for g in self.ghosts() {
            m.insert(g, MARK_REMOVED);
        }
        m
    }

    /// `selected` while the board, a ghost or a staged board holds it.
    pub(crate) fn resolve(&mut self) {
        let staged = self.draft.iter().any(|a| act_name(a) == "board_add" && act_id(a) == self.selected);
        if !staged {
            self.selected = resolve_selected(&self.shown(), &self.selected);
        }
    }

    /// The nav after the draft, each board it touches marked.
    pub(crate) fn nav(&self, l: &Lexicon) -> Vec<BoardNavRow> {
        let shown = self.shown();
        let marks = self.marks();
        let mut touched = BTreeSet::new();
        for id in marks.keys() {
            let story_board = |v: &BoardView| {
                v.stories
                    .iter()
                    .find(|s| s.id == *id || s.tasks.iter().any(|t| t.id == *id))
                    .map(|s| s.board.clone())
            };
            touched.extend(story_board(&shown));
            touched.extend(story_board(&self.view));
        }
        let mut rows = nav_rows(&shown, l, self.open.contains(FINISHED_KEY));
        for r in rows.iter_mut().filter(|r| !r.header) {
            let id = r.id.to_string();
            r.mark = marks.get(&id).copied().unwrap_or(if touched.contains(&id) { MARK_CHANGED } else { 0 });
        }
        rows
    }

    /// The selected board's table after the draft, marked, with what the
    /// draft may do on each row.
    pub(crate) fn rows(&self, l: &Lexicon) -> Vec<BoardTableRow> {
        let shown = self.shown();
        let marks = self.marks();
        let movable = !self.targets(l).0.is_empty();
        let mut rows = table_rows(&shown, &self.selected, &self.open, l);
        for r in rows.iter_mut().filter(|r| r.kind != 0) {
            let key = r.key.to_string();
            r.mark = marks.get(&key).copied().unwrap_or(0);
            if r.mark == MARK_REMOVED {
                continue;
            }
            if r.kind == 1 {
                let Some(s) = shown.stories.iter().find(|s| s.id == key) else { continue };
                let open = s.verdict.is_none();
                let work = matches!(s.kind, StoryKindView::Work { .. });
                r.can_task = open && work;
                r.can_done = open;
                r.can_discard = open && work;
                r.can_remove = s.verdict != Some(Verdict::Done);
                r.can_move = s.status == StoryStatus::Waiting && movable;
            } else {
                r.can_remove = shown.stories.iter().any(|s| s.verdict.is_none() && s.tasks.iter().any(|t| t.id == key));
            }
        }
        rows
    }

    /// The boards a story of the selected one can move to: ids and titles.
    pub(crate) fn targets(&self, l: &Lexicon) -> (Vec<String>, Vec<String>) {
        let shown = self.shown();
        let marks = self.marks();
        shown
            .boards
            .iter()
            .filter(|b| b.state != Phase::Finished && b.id != self.selected && marks.get(&b.id) != Some(&MARK_REMOVED))
            .map(|b| (b.id.clone(), board_title(b, l)))
            .unzip()
    }

    /// The selected board's head after the draft and its mark.
    pub(crate) fn head(&self, l: &Lexicon) -> Option<(Head, i32)> {
        let h = head(&self.shown(), &self.selected, l)?;
        let mark = self.nav(l).iter().find(|r| r.id == self.selected.as_str()).map_or(0, |r| r.mark);
        Some((h, mark))
    }

    /// The would-be-void line of the latest dry run, localized; "" while none.
    pub(crate) fn void_line(&self, l: &Lexicon) -> String {
        let Some(p) = self.preview.as_ref().filter(|_| !self.draft.is_empty()) else {
            return String::new();
        };
        p.advisories
            .iter()
            .find_map(|a| a.strip_prefix(WOULD_VOID_PREFIX))
            .map(|reason| l.bd_would_void.replace("{reason}", reason))
            .unwrap_or_default()
    }
}

impl BoardUi {
    /// Take a push: a workspace switch starts over, the same workspace
    /// keeps its selection and folds.
    pub(crate) fn adopt(&mut self, workspace: &str, view: BoardView) {
        if self.workspace != workspace {
            *self = BoardUi { workspace: workspace.to_string(), lang: self.lang, ..BoardUi::default() };
        }
        self.view = view;
    }

    /// Fold or unfold `key`: [`FINISHED_KEY`], a table group
    /// `g:<board>:<n>`, or a story with tasks; any other key is ignored.
    pub(crate) fn toggle(&mut self, key: &str) {
        if !self.foldable(key) {
            return;
        }
        if !self.open.remove(key) {
            self.open.insert(key.to_string());
        }
    }

    fn foldable(&self, key: &str) -> bool {
        if key == FINISHED_KEY {
            return true;
        }
        if let Some((board, n)) = key.strip_prefix("g:").and_then(|k| k.rsplit_once(':')) {
            return matches!(n, "0" | "1" | "2") && self.shown().boards.iter().any(|b| b.id == board);
        }
        self.shown().stories.iter().any(|s| s.id == key && !s.tasks.is_empty())
    }
}

/// The board's head.
#[derive(Default)]
pub(crate) struct Head {
    pub(crate) title: String,
    pub(crate) state: i32,
    pub(crate) waits: String,
    pub(crate) done: i32,
    pub(crate) total: i32,
    pub(crate) numbers: String,
    pub(crate) empty: bool,
}

/// The snapshot's board: absent is the empty default, one that does not
/// deserialize is no board at all.
pub(crate) fn parse_view(v: Option<&serde_json::Value>) -> BoardView {
    let Some(v) = v else {
        return board_view_of(&BoardsState::default());
    };
    serde_json::from_value(v.clone()).unwrap_or_else(|e| {
        tracing::warn!(surface = "quests", error = %e, "board snapshot unreadable");
        BoardView { rev: 0, boards: Vec::new(), stories: Vec::new() }
    })
}

/// `current` while it still exists, else the first board.
pub(crate) fn resolve_selected(v: &BoardView, current: &str) -> String {
    if v.boards.iter().any(|b| b.id == current) {
        return current.to_string();
    }
    v.boards.first().map(|b| b.id.clone()).unwrap_or_default()
}

fn phase_index(p: Phase) -> i32 {
    match p {
        Phase::Planning => 0,
        Phase::Execution => 1,
        Phase::Finished => 2,
    }
}

fn board_title(b: &BoardEntry, l: &Lexicon) -> String {
    match (b.title.is_empty(), b.id == GENERAL_BOARD_ID) {
        (false, _) => b.title.clone(),
        (true, true) => l.bd_general.to_string(),
        (true, false) => short_id(&b.id),
    }
}

fn board_title_of(v: &BoardView, id: &str, l: &Lexicon) -> String {
    v.boards.iter().find(|b| b.id == id).map_or_else(|| short_id(id), |b| board_title(b, l))
}

fn story_title_of(v: &BoardView, id: &str) -> String {
    v.stories.iter().find(|s| s.id == id).map_or_else(|| short_id(id), |s| s.title.clone())
}

fn waits_for(l: &Lexicon, parts: &[String]) -> String {
    if parts.is_empty() {
        return String::new();
    }
    l.bd_waits_for.replace("{list}", &parts.join(", "))
}

/// The bar's numbers (C§7): the tasks, or the stories of a board without tasks.
fn bar(p: &Progress) -> (i32, i32) {
    let n = |x: u32| i32::try_from(x).unwrap_or(i32::MAX);
    if p.tasks > 0 {
        (n(p.tasks_done), n(p.tasks))
    } else {
        (n(p.stories_done), n(p.stories))
    }
}

/// The nav: a heading per state group that holds a board, then its
/// boards; the finished group lists its boards only while `finished_open`.
pub(crate) fn nav_rows(v: &BoardView, l: &Lexicon, finished_open: bool) -> Vec<BoardNavRow> {
    let mut out = Vec::new();
    for (group, name) in [(0, l.bd_planning), (1, l.bd_execution), (2, l.bd_finished)] {
        let boards: Vec<&BoardEntry> = v.boards.iter().filter(|b| phase_index(b.state) == group).collect();
        if boards.is_empty() {
            continue;
        }
        let finished = group == 2;
        let label = if finished { format!("{name} ({})", boards.len()) } else { name.to_string() };
        out.push(BoardNavRow { header: true, group, label: label.into(), open: finished_open, ..BoardNavRow::default() });
        if finished && !finished_open {
            continue;
        }
        for b in boards {
            let (done, total) = bar(&b.progress);
            let waits: Vec<String> = b.waits_for_open.iter().map(|w| board_title_of(v, w, l)).collect();
            out.push(BoardNavRow {
                header: false,
                group,
                label: board_title(b, l).into(),
                open: false,
                id: b.id.as_str().into(),
                waits: waits_for(l, &waits).into(),
                done,
                total,
                number: format!("{done}/{total}").into(),
                mark: 0,
            });
        }
    }
    out
}

/// A board's head; `None` when there is no such board.
pub(crate) fn head(v: &BoardView, board: &str, l: &Lexicon) -> Option<Head> {
    let b = v.boards.iter().find(|b| b.id == board)?;
    let p = &b.progress;
    let (done, total) = bar(p);
    let stories = format!("{} {}/{}", l.bd_stories, p.stories_done, p.stories);
    let numbers = if p.tasks > 0 {
        format!("{} {}/{} · {stories}", l.bd_tasks, p.tasks_done, p.tasks)
    } else {
        stories
    };
    let waits: Vec<String> = b.waits_for_open.iter().map(|w| board_title_of(v, w, l)).collect();
    Some(Head {
        title: board_title(b, l),
        state: phase_index(b.state),
        waits: waits_for(l, &waits),
        done,
        total,
        numbers,
        empty: !v.stories.iter().any(|s| s.board == board),
    })
}

fn status_index(s: StoryStatus) -> i32 {
    match s {
        StoryStatus::Waiting => 0,
        StoryStatus::InProgress => 1,
        StoryStatus::Done => 2,
        StoryStatus::Discarded => 3,
    }
}

/// The table group a story sits in: in progress, waiting, finished.
fn table_group(s: StoryStatus) -> i32 {
    match s {
        StoryStatus::InProgress => 0,
        StoryStatus::Waiting => 1,
        StoryStatus::Done | StoryStatus::Discarded => 2,
    }
}

fn story_note(v: &BoardView, s: &StoryEntry, l: &Lexicon) -> String {
    let mut parts = Vec::new();
    if s.waits.planning {
        parts.push(l.bd_board_planning.to_string());
    }
    parts.extend(s.waits.stories.iter().map(|id| story_title_of(v, id)));
    parts.extend(s.waits.boards.iter().map(|id| board_title_of(v, id, l)));
    let waits = waits_for(l, &parts);
    match &s.kind {
        StoryKindView::Wait { at } => {
            let at = l.bd_not_before.replace("{at}", &at.replacen('T', " ", 1));
            if waits.is_empty() {
                at
            } else {
                format!("{at} · {waits}")
            }
        }
        StoryKindView::Work { .. } => waits,
    }
}

/// The table of `board`: per group a heading, its stories, and the tasks
/// of every story in `open`. The groups `g:<board>:0` and `:1` start open
/// (the key in `open` flips that), `:2` starts folded.
pub(crate) fn table_rows(v: &BoardView, board: &str, open: &BTreeSet<String>, l: &Lexicon) -> Vec<BoardTableRow> {
    let mut out = Vec::new();
    for (group, name) in [(0, l.bd_in_progress), (1, l.bd_waiting), (2, l.bd_finished)] {
        let stories: Vec<&StoryEntry> =
            v.stories.iter().filter(|s| s.board == board && table_group(s.status) == group).collect();
        if stories.is_empty() {
            continue;
        }
        let key = format!("g:{board}:{group}");
        let unfolded = open.contains(&key) == (group == 2);
        out.push(BoardTableRow {
            kind: 0,
            label: format!("{name} ({})", stories.len()).into(),
            key: key.into(),
            status: group,
            open: unfolded,
            foldable: true,
            ..BoardTableRow::default()
        });
        if !unfolded {
            continue;
        }
        for s in stories {
            let story_open = open.contains(&s.id);
            out.push(BoardTableRow {
                kind: 1,
                key: s.id.as_str().into(),
                label: s.title.as_str().into(),
                note: story_note(v, s, l).into(),
                status: status_index(s.status),
                open: story_open,
                foldable: !s.tasks.is_empty(),
                wait: matches!(s.kind, StoryKindView::Wait { .. }),
                human: false,
                chat: if s.chat.is_some() {
                    2
                } else {
                    i32::from(s.verdict.is_none())
                },
                ..BoardTableRow::default()
            });
            if !story_open {
                continue;
            }
            out.extend(s.tasks.iter().map(|t| BoardTableRow {
                kind: 2,
                key: t.id.as_str().into(),
                label: t.title.as_str().into(),
                human: t.human,
                ..BoardTableRow::default()
            }));
        }
    }
    out
}
