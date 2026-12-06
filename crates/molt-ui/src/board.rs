// SPDX-License-Identifier: GPL-3.0-or-later
//! The Robo-Scrum board (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.7, C§7): the nav and
//! table rows from a `BoardView`, and the draft (`draft.rs`). Pure; the
//! window wiring is `actions/board.rs`.

use std::collections::BTreeSet;

use molt_core::board_fold::{short_id, BoardsState, Phase, StoryStatus, GENERAL_BOARD_ID};
use molt_core::board_view::{board_view_of, BoardEntry, BoardView, Progress, StoryEntry, StoryKindView};
use serde_json::Value;

use crate::i18n::Lexicon;
use crate::{BoardNavRow, BoardTableRow};

mod draft;
mod layout;

pub(crate) use draft::{Form, Preview, TakeOver};
#[cfg(test)]
pub(crate) use draft::{MARK_ADDED, MARK_CHANGED, MARK_MOVED, MARK_REMOVED};

/// Frames built on this thread so far (cost tests).
#[cfg(test)]
pub(crate) fn draft_frames() -> usize {
    draft::FRAMES.with(std::cell::Cell::get)
}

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
    /// The board revision the draft was started on: its package's `base_rev`.
    pub(crate) base_rev: Option<u64>,
    /// The acts a propose in flight carries.
    pub(crate) sending: Option<Vec<Value>>,
    /// The element editor's form while it is open.
    pub(crate) form: Option<Form>,
    /// The pending `board_ops` packages, by proposal.
    pub(crate) pending: std::collections::BTreeMap<u64, Value>,
    /// The pending package shown on the board instead of the draft.
    pub(crate) viewing: Option<u64>,
    /// The proposal the draft's next version replaces.
    pub(crate) replaces: Option<u64>,
    /// What the table shows.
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
}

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
        }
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
            return matches!(n, "0" | "1" | "2") && self.frame().shown.boards.iter().any(|b| b.id == board);
        }
        self.frame().shown.stories.iter().any(|s| s.id == key && !s.tasks.is_empty())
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
    pub(crate) can_story: bool,
    /// The draft mark.
    pub(crate) mark: i32,
    /// A task on it carries a problem mark: the red dot.
    pub(crate) problem: bool,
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

pub(crate) fn phase_index(p: Phase) -> i32 {
    match p {
        Phase::Planning => 0,
        Phase::Execution => 1,
        Phase::Finished => 2,
    }
}

pub(crate) fn board_title(b: &BoardEntry, l: &Lexicon) -> String {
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
        // the planning group is never empty: a row that drafts a new board (§4.7)
        if boards.is_empty() && group == 0 && !v.boards.is_empty() {
            out.push(BoardNavRow { header: true, group, label: name.into(), ..BoardNavRow::default() });
            out.push(BoardNavRow { group, label: l.bd_plan_board.into(), placeholder: true, ..BoardNavRow::default() });
            continue;
        }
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
        problem: b.problem,
        ..Head::default()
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
