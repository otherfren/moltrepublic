// SPDX-License-Identifier: GPL-3.0-or-later
//! The board as a task graph (`docs_archive/robo_scrum/board_graph.md`): the nav and head
//! from a `BoardView`, the graph (`graph.rs` over `layout.rs`), and the
//! draft (`draft.rs`). Pure; the window wiring is `actions/board.rs`.

use molt_core::board_fold::{short_id, Phase};
use molt_core::board_view::{BoardEntry, BoardView, Progress};
use serde_json::Value;

use crate::i18n::Lexicon;
use crate::BoardNavRow;

mod draft;
mod graph;
pub(crate) mod layout;

pub(crate) use draft::{now_utc, Form, Frame, Preview, TakeOver};
#[cfg(test)]
pub(crate) use draft::CLOCK;
#[cfg(test)]
pub(crate) use draft::{MARK_ADDED, MARK_CHANGED, MARK_MOVED, MARK_REMOVED};
pub(crate) use graph::Graph;
#[cfg(test)]
pub(crate) use graph::PAD;

/// Frames built on this thread so far (cost tests).
#[cfg(test)]
pub(crate) fn draft_frames() -> usize {
    draft::FRAMES.with(std::cell::Cell::get)
}

/// Layouts computed on this thread.
#[cfg(test)]
pub(crate) fn layouts() -> usize {
    layout::LAYOUTS.with(std::cell::Cell::get)
}

/// The fold key of the nav's finished group.
pub(crate) const FINISHED_KEY: &str = "nav:finished";

/// The pane's UI-local state between pushes.
pub(crate) struct BoardUi {
    pub(crate) workspace: String,
    pub(crate) lang: i32,
    pub(crate) view: BoardView,
    pub(crate) selected: String,
    /// The nav's finished group is unfolded.
    pub(crate) finished_open: bool,
    /// The staged acts, canonical, in order.
    pub(crate) draft: Vec<Value>,
    /// Bumps on every draft change.
    pub(crate) gen: u64,
    pub(crate) editing: bool,
    pub(crate) preview: Option<Preview>,
    /// The draft and board revision the preview answers.
    preview_for: Option<(u64, u64)>,
    /// The draft and board the latest dry run was asked for.
    asked: Option<(u64, BoardView)>,
    /// The board revision the draft was started on: its package's `base_rev`.
    pub(crate) base_rev: Option<u64>,
    /// The acts a propose in flight carries.
    pub(crate) sending: Option<Vec<Value>>,
    /// The element editor's form while it is open.
    pub(crate) form: Option<Form>,
    /// The pending `task_ops` packages, by proposal.
    pub(crate) pending: std::collections::BTreeMap<u64, Value>,
    /// The pending package shown on the board instead of the draft.
    pub(crate) viewing: Option<u64>,
    /// The proposal the draft's next version replaces.
    pub(crate) replaces: Option<u64>,
    /// What the filter keeps undimmed.
    pub(crate) show: molt_core::board_view::Show,
    /// This seat.
    pub(crate) me: String,
    /// The board management view is up.
    pub(crate) managing: bool,
    /// Per pending package: this seat's vote and why it may not vote.
    pub(crate) votes: std::collections::BTreeMap<u64, (i32, String)>,
    /// The stored draft was read or the draft changed here: a switch may
    /// store it (before that it would wipe a draft not loaded yet).
    pub(crate) draft_known: bool,
    /// Connect mode: the task that gets its waits-for picked.
    pub(crate) connect: Option<String>,
    /// The latest render's graph, for a drop.
    pub(crate) graph: Option<Graph>,
    /// Logical pixels per pixel of the default font.
    pub(crate) scale: f32,
    /// The latest layout and the input it was laid out from.
    layout_memo: std::cell::RefCell<Option<(Vec<layout::TaskIn>, usize, layout::Layout)>>,
}

impl Default for BoardUi {
    fn default() -> Self {
        BoardUi {
            workspace: String::new(),
            lang: 0,
            view: parse_view(None),
            selected: String::new(),
            finished_open: false,
            draft: Vec::new(),
            gen: 0,
            editing: false,
            preview: None,
            preview_for: None,
            asked: None,
            base_rev: None,
            sending: None,
            form: None,
            pending: std::collections::BTreeMap::new(),
            viewing: None,
            replaces: None,
            show: molt_core::board_view::Show::Everything,
            me: String::new(),
            managing: false,
            draft_known: false,
            votes: std::collections::BTreeMap::new(),
            connect: None,
            graph: None,
            scale: 1.0,
            layout_memo: std::cell::RefCell::default(),
        }
    }
}

impl BoardUi {
    /// Take a push: a workspace switch starts over, the same workspace
    /// keeps its selection and folds.
    pub(crate) fn adopt(&mut self, workspace: &str, view: BoardView) {
        if self.workspace != workspace {
            *self = BoardUi { workspace: workspace.to_string(), lang: self.lang, scale: self.scale, ..BoardUi::default() };
        }
        self.view = view;
    }

    /// Fold or unfold the nav's finished group; any other key is ignored.
    pub(crate) fn toggle(&mut self, key: &str) {
        if key == FINISHED_KEY {
            self.finished_open = !self.finished_open;
        }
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
    /// The states the badge offers.
    pub(crate) steps: Vec<i32>,
    pub(crate) can_edit: bool,
    pub(crate) can_remove: bool,
    pub(crate) can_task: bool,
    /// The draft mark.
    pub(crate) mark: i32,
    /// A task on it carries a problem mark: the red dot.
    pub(crate) problem: bool,
}

/// The snapshot's board: absent is no board, as is one that does not
/// deserialize.
pub(crate) fn parse_view(v: Option<&serde_json::Value>) -> BoardView {
    let empty = || BoardView { rev: 0, boards: Vec::new(), tasks: Vec::new() };
    let Some(v) = v else {
        return empty();
    };
    serde_json::from_value(v.clone()).unwrap_or_else(|e| {
        tracing::warn!(surface = "quests", error = %e, "board snapshot unreadable");
        empty()
    })
}

/// `current` while it still exists, else the first board.
pub(crate) fn resolve_selected(v: &BoardView, current: &str) -> String {
    if v.boards.iter().any(|b| b.id == current) {
        return current.to_string();
    }
    v.boards.first().map(|b| b.id.clone()).unwrap_or_default()
}

pub(crate) fn phase_index(p: Phase) -> i32 {
    match p {
        Phase::Planning => 0,
        Phase::Execution => 1,
        Phase::Finished => 2,
    }
}

pub(crate) fn board_title(b: &BoardEntry) -> String {
    if b.title.is_empty() {
        short_id(&b.id)
    } else {
        b.title.clone()
    }
}

fn board_title_of(v: &BoardView, id: &str) -> String {
    v.boards.iter().find(|b| b.id == id).map_or_else(|| short_id(id), board_title)
}

fn waits_for(l: &Lexicon, parts: &[String]) -> String {
    if parts.is_empty() {
        return String::new();
    }
    l.bd_waits_for.replace("{list}", &parts.join(", "))
}

fn bar(p: &Progress) -> (i32, i32) {
    let n = |x: u32| i32::try_from(x).unwrap_or(i32::MAX);
    (n(p.tasks_done), n(p.tasks))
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
            let waits: Vec<String> = b.waits_for_open.iter().map(|w| board_title_of(v, w)).collect();
            out.push(BoardNavRow {
                header: false,
                group,
                label: board_title(b).into(),
                open: false,
                id: b.id.as_str().into(),
                waits: waits_for(l, &waits).into(),
                done,
                total,
                number: format!("{done}/{total}").into(),
                problem: b.problem,
                ..BoardNavRow::default()
            });
        }
    }
    out
}

/// A board's head; `None` when there is no such board.
pub(crate) fn head(v: &BoardView, board: &str, l: &Lexicon) -> Option<Head> {
    let b = v.boards.iter().find(|b| b.id == board)?;
    let (done, total) = bar(&b.progress);
    let waits: Vec<String> = b.waits_for_open.iter().map(|w| board_title_of(v, w)).collect();
    Some(Head {
        title: board_title(b),
        state: phase_index(b.state),
        waits: waits_for(l, &waits),
        done,
        total,
        numbers: format!("{} {done}/{total}", l.bd_tasks),
        empty: !v.tasks.iter().any(|t| t.board == board),
        problem: b.problem,
        ..Head::default()
    })
}
