//! The Robo-Scrum boards as a deterministic FOLD (`docs_archive/robo_scrum/robo_scrum_plan.md`
//! §4.1, §4.2): applied `board_ops` packages in chain order over the state
//! that holds only the general board. A package applies all-or-nothing;
//! one that breaks a rule is VOID - it still counts in `rev`, it changes
//! nothing else. No clock, no RNG, no I/O.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::datetime::{fmt_datetime, parse_datetime};

pub use crate::wiki_fold::VoidReason;

/// An element id: 32 lowercase hex chars (128 random bits, minted at propose).
pub type Id = String;

/// The general board: in the empty state, otherwise ordinary (D7).
pub const GENERAL_BOARD_ID: &str = "00000000000000000000000000000000";

const OP: &str = "board_ops";

/// A board's voted state (C§3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The stories are worked out; nothing runs.
    Planning,
    /// Every story whose prerequisites are met is in progress.
    Execution,
    /// Final.
    Finished,
}

impl Phase {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Planning => "planning",
            Phase::Execution => "execution",
            Phase::Finished => "finished",
        }
    }

    /// Parse the wire spelling.
    #[must_use]
    pub fn parse(s: &str) -> Option<Phase> {
        [Phase::Planning, Phase::Execution, Phase::Finished]
            .into_iter()
            .find(|p| p.as_str() == s)
    }

    fn may_step(self, to: Phase) -> bool {
        matches!(
            (self, to),
            (Phase::Planning, Phase::Execution)
                | (Phase::Execution, Phase::Planning)
                | (Phase::Execution, Phase::Finished)
        )
    }
}

/// A story's voted, final verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Done.
    Done,
    /// Discarded.
    Discarded,
}

impl Verdict {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Done => "done",
            Verdict::Discarded => "discarded",
        }
    }

    fn parse(s: &str) -> Option<Verdict> {
        [Verdict::Done, Verdict::Discarded]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// One board as the fold leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Board {
    /// One line; empty only on the untouched general board.
    pub title: String,
    /// Free text.
    pub details: String,
    /// The voted state.
    pub state: Phase,
    /// Boards that must be finished before anything here runs.
    pub waits_for: Vec<Id>,
}

/// A work story or a wait story (C§2.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoryKind {
    /// An ordinary story.
    Work {
        /// When the story is done.
        acceptance: String,
        /// What is explicitly not part of it.
        out_of_scope: String,
        /// What must hold before work starts.
        preconditions: String,
        /// Stories of the same board that must be done first.
        waits_for: Vec<Id>,
    },
    /// "Not before" `at`, UTC.
    Wait {
        /// The timestamp; the fold never compares it with a clock.
        at: NaiveDateTime,
    },
}

/// One story as the fold leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Story {
    /// The board it belongs to.
    pub board: Id,
    /// One line.
    pub title: String,
    /// `None` while open.
    pub verdict: Option<Verdict>,
    /// Work or wait.
    pub kind: StoryKind,
}

impl Story {
    /// The stories it waits for; none for a wait story.
    #[must_use]
    pub fn waits_for(&self) -> &[Id] {
        match &self.kind {
            StoryKind::Work { waits_for, .. } => waits_for,
            StoryKind::Wait { .. } => &[],
        }
    }

    /// Done or discarded.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.verdict.is_some()
    }

    fn to_json(&self) -> Value {
        let mut m = Map::new();
        match &self.kind {
            StoryKind::Work {
                acceptance,
                out_of_scope,
                preconditions,
                waits_for,
            } => {
                put_text(&mut m, "acceptance", acceptance);
                m.insert("board".into(), Value::from(self.board.clone()));
                m.insert("kind".into(), Value::from("work"));
                put_text(&mut m, "out_of_scope", out_of_scope);
                put_text(&mut m, "preconditions", preconditions);
                m.insert("title".into(), Value::from(self.title.clone()));
                put_verdict(&mut m, self.verdict);
                put_ids(&mut m, "waits_for", waits_for);
            }
            StoryKind::Wait { at } => {
                m.insert("at".into(), Value::from(fmt_datetime(*at)));
                m.insert("board".into(), Value::from(self.board.clone()));
                m.insert("kind".into(), Value::from("wait"));
                m.insert("title".into(), Value::from(self.title.clone()));
                put_verdict(&mut m, self.verdict);
            }
        }
        Value::Object(m)
    }
}

/// One task as the fold leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The story it belongs to.
    pub story: Id,
    /// One line.
    pub title: String,
    /// Free text.
    pub details: String,
    /// Needs a person; a declaration, no barrier.
    pub human: bool,
}

/// The fold result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardsState {
    /// `board_ops` packages folded, void ones too.
    pub rev: u64,
    /// Every board.
    pub boards: BTreeMap<Id, Board>,
    /// Every story.
    pub stories: BTreeMap<Id, Story>,
    /// Every task.
    pub tasks: BTreeMap<Id, Task>,
}

impl Default for BoardsState {
    fn default() -> Self {
        let general = Board {
            title: String::new(),
            details: String::new(),
            state: Phase::Planning,
            waits_for: Vec::new(),
        };
        BoardsState {
            rev: 0,
            boards: BTreeMap::from([(GENERAL_BOARD_ID.to_string(), general)]),
            stories: BTreeMap::new(),
            tasks: BTreeMap::new(),
        }
    }
}

fn put_text(m: &mut Map<String, Value>, key: &str, v: &str) {
    if !v.is_empty() {
        m.insert(key.into(), Value::from(v));
    }
}

fn put_ids(m: &mut Map<String, Value>, key: &str, v: &[Id]) {
    if !v.is_empty() {
        m.insert(key.into(), Value::from(v.to_vec()));
    }
}

fn put_verdict(m: &mut Map<String, Value>, v: Option<Verdict>) {
    if let Some(v) = v {
        m.insert("verdict".into(), Value::from(v.as_str()));
    }
}

impl BoardsState {
    /// The canonical JSON form; keys inserted sorted so the bytes do not
    /// depend on serde_json's map flavour.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut boards = Map::new();
        for (id, b) in &self.boards {
            let mut m = Map::new();
            put_text(&mut m, "details", &b.details);
            m.insert("state".into(), Value::from(b.state.as_str()));
            m.insert("title".into(), Value::from(b.title.clone()));
            put_ids(&mut m, "waits_for", &b.waits_for);
            boards.insert(id.clone(), Value::Object(m));
        }
        let mut stories = Map::new();
        for (id, s) in &self.stories {
            stories.insert(id.clone(), s.to_json());
        }
        let mut tasks = Map::new();
        for (id, t) in &self.tasks {
            let mut m = Map::new();
            put_text(&mut m, "details", &t.details);
            if t.human {
                m.insert("human".into(), Value::Bool(true));
            }
            m.insert("story".into(), Value::from(t.story.clone()));
            m.insert("title".into(), Value::from(t.title.clone()));
            tasks.insert(id.clone(), Value::Object(m));
        }
        let mut m = Map::new();
        m.insert("boards".into(), Value::Object(boards));
        m.insert("rev".into(), Value::from(self.rev));
        m.insert("stories".into(), Value::Object(stories));
        m.insert("tasks".into(), Value::Object(tasks));
        Value::Object(m)
    }
}

/// The display form of an id: `#` + the first 8 hex.
#[must_use]
pub fn short_id(id: &str) -> String {
    format!("#{}", id.get(..8).unwrap_or(id))
}

pub(crate) fn is_hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_ref_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn one_line(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains(['\n', '\r'])
}

// ---------------------------------------------------------------- shape --

#[derive(Clone, Debug)]
struct NewTask {
    id: Option<Id>,
    rf: Option<String>,
    title: String,
    details: String,
    human: bool,
}

#[derive(Clone, Debug, Default)]
struct BoardFields {
    title: Option<String>,
    details: Option<String>,
    state: Option<Phase>,
    waits_for: Option<Vec<Id>>,
}

#[derive(Clone, Debug, Default)]
struct StoryFields {
    title: Option<String>,
    acceptance: Option<String>,
    out_of_scope: Option<String>,
    preconditions: Option<String>,
    waits_for: Option<Vec<Id>>,
    at: Option<NaiveDateTime>,
}

#[derive(Clone, Debug, Default)]
struct TaskFields {
    title: Option<String>,
    details: Option<String>,
    human: Option<bool>,
}

#[derive(Clone, Debug)]
enum Act {
    BoardAdd {
        id: Option<Id>,
        rf: Option<String>,
        title: String,
        details: String,
        state: Phase,
        waits_for: Vec<Id>,
    },
    BoardSet {
        id: Id,
        fields: BoardFields,
    },
    StoryAdd {
        id: Option<Id>,
        rf: Option<String>,
        board: Id,
        title: String,
        acceptance: String,
        out_of_scope: String,
        preconditions: String,
        waits_for: Vec<Id>,
        tasks: Vec<NewTask>,
    },
    WaitAdd {
        id: Option<Id>,
        rf: Option<String>,
        board: Id,
        title: String,
        at: NaiveDateTime,
    },
    StorySet {
        id: Id,
        fields: StoryFields,
    },
    StoryMove {
        id: Id,
        board: Id,
    },
    StoryClose {
        id: Id,
        verdict: Verdict,
    },
    TaskAdd {
        task: NewTask,
        story: Id,
    },
    TaskSet {
        id: Id,
        fields: TaskFields,
    },
    TaskRemove {
        id: Id,
    },
    StoryRemove {
        id: Id,
    },
    BoardRemove {
        id: Id,
    },
}

impl Act {
    /// Every id position that may hold an `@ref` at the propose door.
    fn refs_mut(&mut self) -> Vec<&mut Id> {
        match self {
            Act::BoardAdd { waits_for, .. } => waits_for.iter_mut().collect(),
            Act::BoardSet { id, fields } => {
                let mut out = vec![id];
                if let Some(w) = &mut fields.waits_for {
                    out.extend(w.iter_mut());
                }
                out
            }
            Act::StoryAdd {
                board, waits_for, ..
            } => {
                let mut out = vec![board];
                out.extend(waits_for.iter_mut());
                out
            }
            Act::WaitAdd { board, .. } => vec![board],
            Act::StorySet { id, fields } => {
                let mut out = vec![id];
                if let Some(w) = &mut fields.waits_for {
                    out.extend(w.iter_mut());
                }
                out
            }
            Act::StoryMove { id, board } => vec![id, board],
            Act::TaskAdd { story, .. } => vec![story],
            Act::StoryClose { id, .. }
            | Act::TaskSet { id, .. }
            | Act::TaskRemove { id }
            | Act::StoryRemove { id }
            | Act::BoardRemove { id } => vec![id],
        }
    }

    /// The new elements' `(id, ref)` slots, a story before its tasks.
    fn new_slots(&mut self) -> Vec<(&mut Option<Id>, &mut Option<String>)> {
        match self {
            Act::BoardAdd { id, rf, .. } | Act::WaitAdd { id, rf, .. } => vec![(id, rf)],
            Act::StoryAdd { id, rf, tasks, .. } => {
                let mut out = vec![(id, rf)];
                out.extend(tasks.iter_mut().map(|t| (&mut t.id, &mut t.rf)));
                out
            }
            Act::TaskAdd { task, .. } => vec![(&mut task.id, &mut task.rf)],
            _ => Vec::new(),
        }
    }
}

struct Package {
    summary: String,
    base_rev: u64,
    replaces: Option<String>,
    acts: Vec<Act>,
}

/// Whether ids may be `@ref` placeholders (the propose door, before
/// canonicalization) or must be canonical (the wire door, the fold).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Door {
    Propose,
    Canonical,
}

/// One act object, read with an allow-list of keys.
struct Reader<'a> {
    obj: &'a Map<String, Value>,
    what: &'a str,
    door: Door,
    refs: &'a BTreeSet<String>,
}

impl Reader<'_> {
    fn only(&self, keys: &[&str]) -> Result<(), String> {
        match self.obj.keys().find(|k| !keys.contains(&k.as_str())) {
            Some(k) => Err(format!("{}: unknown field `{k}`", self.what)),
            None => Ok(()),
        }
    }

    fn id_value(&self, key: &str, s: &str) -> Result<Id, String> {
        if let Some(r) = s.strip_prefix('@') {
            if self.door == Door::Propose {
                return if self.refs.contains(r) {
                    Ok(s.to_string())
                } else {
                    Err(format!("{}: unresolved `{s}`", self.what))
                };
            }
        }
        if is_hex32(s) {
            Ok(s.to_string())
        } else {
            Err(format!("{}: {key} `{s}` is not an id", self.what))
        }
    }

    fn id(&self, key: &str) -> Result<Id, String> {
        let s = self
            .obj
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{}: {key} missing", self.what))?;
        self.id_value(key, s)
    }

    fn id_list(&self, key: &str, v: &Value, own: Option<&str>) -> Result<Vec<Id>, String> {
        let items = v
            .as_array()
            .ok_or_else(|| format!("{}: {key} not a list", self.what))?;
        let mut out = Vec::new();
        for x in items {
            let s = x
                .as_str()
                .ok_or_else(|| format!("{}: {key} not a list of ids", self.what))?;
            let id = self.id_value(key, s)?;
            if own == Some(id.as_str()) {
                return Err(format!("{}: {key} names itself", self.what));
            }
            if out.contains(&id) {
                return Err(format!("{}: {key} names {s} twice", self.what));
            }
            out.push(id);
        }
        Ok(out)
    }

    fn title(&self, v: Option<&Value>) -> Result<String, String> {
        v.and_then(Value::as_str)
            .filter(|s| one_line(s))
            .map(str::to_string)
            .ok_or_else(|| format!("{}: title: one non-empty line", self.what))
    }

    fn text(&self, key: &str, v: &Value) -> Result<String, String> {
        v.as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("{}: {key} not a string", self.what))
    }

    fn opt_text(&self, key: &str) -> Result<String, String> {
        self.obj
            .get(key)
            .map_or(Ok(String::new()), |v| self.text(key, v))
    }

    fn at(&self, v: Option<&Value>) -> Result<NaiveDateTime, String> {
        v.and_then(Value::as_str)
            .and_then(parse_datetime)
            .ok_or_else(|| format!("{}: at: not YYYY-MM-DDTHH:MM", self.what))
    }

    fn human(&self, v: &Value) -> Result<bool, String> {
        v.as_bool()
            .ok_or_else(|| format!("{}: human not true or false", self.what))
    }

    /// `id` and `ref` of an element the act creates.
    fn new_id(&self) -> Result<(Option<Id>, Option<String>), String> {
        let id = match self.obj.get("id") {
            None if self.door == Door::Canonical => {
                return Err(format!("{}: id missing", self.what))
            }
            None => None,
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("{}: id not a string", self.what))?;
                if !is_hex32(s) {
                    return Err(format!("{}: id `{s}` is not an id", self.what));
                }
                Some(s.to_string())
            }
        };
        let rf = match self.obj.get("ref") {
            None => None,
            Some(_) if self.door == Door::Canonical => {
                return Err(format!("{}: ref is resolved at propose", self.what))
            }
            Some(r) => Some(
                r.as_str()
                    .filter(|r| is_ref_name(r))
                    .map(|r| format!("@{r}"))
                    .ok_or_else(|| format!("{}: ref is [a-z0-9_-]+", self.what))?,
            ),
        };
        Ok((id, rf))
    }

    fn fields(&self, keys: &[&str]) -> Result<&Map<String, Value>, String> {
        self.only(&["act", "id", "fields"])?;
        let f = self
            .obj
            .get("fields")
            .and_then(Value::as_object)
            .filter(|f| !f.is_empty())
            .ok_or_else(|| format!("{}: fields names nothing", self.what))?;
        match f.keys().find(|k| !keys.contains(&k.as_str())) {
            Some(k) => Err(format!("{}: unknown field `{k}`", self.what)),
            None => Ok(f),
        }
    }
}

fn parse_task(r: &Reader<'_>) -> Result<NewTask, String> {
    let (id, rf) = r.new_id()?;
    Ok(NewTask {
        id,
        rf,
        title: r.title(r.obj.get("title"))?,
        details: r.opt_text("details")?,
        human: r.obj.get("human").map_or(Ok(false), |v| r.human(v))?,
    })
}

/// The element's own id or ref, to refuse a link to itself.
fn own_of(r: &Reader<'_>) -> Option<String> {
    match (r.obj.get("id").and_then(Value::as_str), r.obj.get("ref").and_then(Value::as_str)) {
        (Some(id), _) => Some(id.to_string()),
        (None, Some(rf)) => Some(format!("@{rf}")),
        (None, None) => None,
    }
}

fn parse_act(i: usize, v: &Value, door: Door, refs: &BTreeSet<String>) -> Result<Act, String> {
    let obj = v.as_object().ok_or_else(|| format!("acts[{i}]: not an object"))?;
    let name = match obj.get("act") {
        None => return Err(format!("acts[{i}]: act missing")),
        Some(a) => a.as_str().ok_or_else(|| format!("acts[{i}]: act not a string"))?,
    };
    let what = format!("acts[{i}] {name}");
    let r = Reader {
        obj,
        what: &what,
        door,
        refs,
    };
    match name {
        "board_add" => {
            r.only(&["act", "id", "ref", "title", "details", "state", "waits_for"])?;
            let (id, rf) = r.new_id()?;
            let state = obj
                .get("state")
                .and_then(Value::as_str)
                .and_then(Phase::parse)
                .filter(|p| *p != Phase::Finished)
                .ok_or_else(|| format!("{what}: state: planning or execution"))?;
            let own = own_of(&r);
            let waits_for = match obj.get("waits_for") {
                None => Vec::new(),
                Some(w) => r.id_list("waits_for", w, own.as_deref())?,
            };
            Ok(Act::BoardAdd {
                id,
                rf,
                title: r.title(obj.get("title"))?,
                details: r.opt_text("details")?,
                state,
                waits_for,
            })
        }
        "board_set" => {
            let f = r.fields(&["title", "details", "state", "waits_for"])?;
            let id = r.id("id")?;
            let mut fields = BoardFields::default();
            for (k, v) in f {
                match k.as_str() {
                    "title" => fields.title = Some(r.title(Some(v))?),
                    "details" => fields.details = Some(r.text(k, v)?),
                    "state" => {
                        fields.state = Some(
                            v.as_str()
                                .and_then(Phase::parse)
                                .ok_or_else(|| format!("{what}: unknown state"))?,
                        );
                    }
                    _ => fields.waits_for = Some(r.id_list(k, v, Some(&id))?),
                }
            }
            Ok(Act::BoardSet { id, fields })
        }
        "story_add" => {
            r.only(&[
                "act",
                "id",
                "ref",
                "board",
                "title",
                "acceptance",
                "out_of_scope",
                "preconditions",
                "waits_for",
                "tasks",
            ])?;
            let (id, rf) = r.new_id()?;
            let own = own_of(&r);
            let waits_for = match obj.get("waits_for") {
                None => Vec::new(),
                Some(w) => r.id_list("waits_for", w, own.as_deref())?,
            };
            let mut tasks = Vec::new();
            if let Some(t) = obj.get("tasks") {
                let list = t
                    .as_array()
                    .ok_or_else(|| format!("{what}: tasks not a list"))?;
                for (j, t) in list.iter().enumerate() {
                    let twhat = format!("{what} tasks[{j}]");
                    let tobj = t
                        .as_object()
                        .ok_or_else(|| format!("{twhat}: not an object"))?;
                    let tr = Reader {
                        obj: tobj,
                        what: &twhat,
                        door,
                        refs,
                    };
                    tr.only(&["id", "ref", "title", "details", "human"])?;
                    tasks.push(parse_task(&tr)?);
                }
            }
            Ok(Act::StoryAdd {
                id,
                rf,
                board: r.id("board")?,
                title: r.title(obj.get("title"))?,
                acceptance: r.opt_text("acceptance")?,
                out_of_scope: r.opt_text("out_of_scope")?,
                preconditions: r.opt_text("preconditions")?,
                waits_for,
                tasks,
            })
        }
        "wait_add" => {
            r.only(&["act", "id", "ref", "board", "title", "at"])?;
            let (id, rf) = r.new_id()?;
            Ok(Act::WaitAdd {
                id,
                rf,
                board: r.id("board")?,
                title: r.title(obj.get("title"))?,
                at: r.at(obj.get("at"))?,
            })
        }
        "story_set" => {
            let f = r.fields(&[
                "title",
                "acceptance",
                "out_of_scope",
                "preconditions",
                "waits_for",
                "at",
            ])?;
            let id = r.id("id")?;
            let mut fields = StoryFields::default();
            for (k, v) in f {
                match k.as_str() {
                    "title" => fields.title = Some(r.title(Some(v))?),
                    "acceptance" => fields.acceptance = Some(r.text(k, v)?),
                    "out_of_scope" => fields.out_of_scope = Some(r.text(k, v)?),
                    "preconditions" => fields.preconditions = Some(r.text(k, v)?),
                    "at" => fields.at = Some(r.at(Some(v))?),
                    _ => fields.waits_for = Some(r.id_list(k, v, Some(&id))?),
                }
            }
            Ok(Act::StorySet { id, fields })
        }
        "story_move" => {
            r.only(&["act", "id", "board"])?;
            Ok(Act::StoryMove {
                id: r.id("id")?,
                board: r.id("board")?,
            })
        }
        "story_close" => {
            r.only(&["act", "id", "verdict"])?;
            let verdict = obj
                .get("verdict")
                .and_then(Value::as_str)
                .and_then(Verdict::parse)
                .ok_or_else(|| format!("{what}: verdict: done or discarded"))?;
            Ok(Act::StoryClose {
                id: r.id("id")?,
                verdict,
            })
        }
        "task_add" => {
            r.only(&["act", "id", "ref", "story", "title", "details", "human"])?;
            Ok(Act::TaskAdd {
                task: parse_task(&r)?,
                story: r.id("story")?,
            })
        }
        "task_set" => {
            let f = r.fields(&["title", "details", "human"])?;
            let id = r.id("id")?;
            let mut fields = TaskFields::default();
            for (k, v) in f {
                match k.as_str() {
                    "title" => fields.title = Some(r.title(Some(v))?),
                    "details" => fields.details = Some(r.text(k, v)?),
                    _ => fields.human = Some(r.human(v)?),
                }
            }
            Ok(Act::TaskSet { id, fields })
        }
        "task_remove" | "story_remove" | "board_remove" => {
            r.only(&["act", "id"])?;
            let id = r.id("id")?;
            Ok(match name {
                "task_remove" => Act::TaskRemove { id },
                "story_remove" => Act::StoryRemove { id },
                _ => Act::BoardRemove { id },
            })
        }
        other => Err(format!("acts[{i}]: unknown act `{other}`")),
    }
}

fn collect_refs(acts: &[Value]) -> Result<BTreeSet<String>, String> {
    let mut refs = BTreeSet::new();
    let mut take = |v: &Value| -> Result<(), String> {
        if let Some(r) = v.get("ref").and_then(Value::as_str) {
            if !refs.insert(r.to_string()) {
                return Err(format!("ref `{r}` twice"));
            }
        }
        Ok(())
    };
    for a in acts {
        take(a)?;
        if let Some(tasks) = a.get("tasks").and_then(Value::as_array) {
            for t in tasks {
                take(t)?;
            }
        }
    }
    Ok(refs)
}

fn parse_package(v: &Value, door: Door) -> Result<Package, String> {
    let obj = v.as_object().ok_or("not an object")?;
    if obj.get("op").and_then(Value::as_str) != Some(OP) {
        return Err("op is board_ops".into());
    }
    if let Some(k) = obj
        .keys()
        .find(|k| !matches!(k.as_str(), "op" | "summary" | "base_rev" | "replaces" | "acts"))
    {
        return Err(format!("unknown field `{k}`"));
    }
    let summary = obj
        .get("summary")
        .and_then(Value::as_str)
        .filter(|s| one_line(s))
        .ok_or("summary: one non-empty line")?
        .to_string();
    let base_rev = obj
        .get("base_rev")
        .and_then(Value::as_u64)
        .ok_or("base_rev missing")?;
    let replaces = match obj.get("replaces") {
        None => None,
        Some(r) => Some(
            r.as_str()
                .filter(|s| one_line(s))
                .ok_or("replaces: one non-empty line")?
                .to_string(),
        ),
    };
    let acts = obj
        .get("acts")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or("acts: at least one act")?;
    let refs = if door == Door::Propose {
        collect_refs(acts)?
    } else {
        BTreeSet::new()
    };
    let acts = acts
        .iter()
        .enumerate()
        .map(|(i, a)| parse_act(i, a, door, &refs))
        .collect::<Result<_, _>>()?;
    Ok(Package {
        summary,
        base_rev,
        replaces,
        acts,
    })
}

/// The stateless shape check at the propose door, before
/// canonicalization: `@ref` placeholders and an add without `id` pass.
///
/// # Errors
/// The first reason, one line.
pub fn validate_board_payload(v: &Value) -> Result<(), String> {
    parse_package(v, Door::Propose).map(|_| ())
}

/// The shape check at the wire door: canonical only - every add with its
/// `id`, no `ref` key, no `@` value.
///
/// # Errors
/// The first reason, one line.
pub fn validate_board_wire(v: &Value) -> Result<(), String> {
    parse_package(v, Door::Canonical).map(|_| ())
}

// ------------------------------------------------------------ canonical --

fn obj_of(pairs: Vec<(&str, Option<Value>)>) -> Value {
    let mut sorted: Vec<_> = pairs
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut m = Map::new();
    for (k, v) in sorted {
        m.insert(k.into(), v);
    }
    Value::Object(m)
}

fn s(v: &str) -> Option<Value> {
    Some(Value::from(v))
}

fn text(v: &str) -> Option<Value> {
    (!v.is_empty()).then(|| Value::from(v))
}

fn idv(v: &Option<Id>) -> Option<Value> {
    v.as_deref().map(Value::from)
}

fn links(v: &[Id]) -> Option<Value> {
    (!v.is_empty()).then(|| Value::from(v.to_vec()))
}

fn task_json(t: &NewTask, story: Option<&str>) -> Value {
    obj_of(vec![
        ("details", text(&t.details)),
        ("human", t.human.then_some(Value::Bool(true))),
        ("id", idv(&t.id)),
        ("story", story.map(Value::from)),
        ("title", s(&t.title)),
    ])
}

fn act_json(a: &Act) -> Value {
    let named = |act: &str, id: &str, fields: Value| {
        obj_of(vec![("act", s(act)), ("fields", Some(fields)), ("id", s(id))])
    };
    match a {
        Act::BoardAdd {
            id,
            title,
            details,
            state,
            waits_for,
            ..
        } => obj_of(vec![
            ("act", s("board_add")),
            ("details", text(details)),
            ("id", idv(id)),
            ("state", s(state.as_str())),
            ("title", s(title)),
            ("waits_for", links(waits_for)),
        ]),
        Act::BoardSet { id, fields } => named(
            "board_set",
            id,
            obj_of(vec![
                ("details", fields.details.as_deref().map(Value::from)),
                ("state", fields.state.map(|p| Value::from(p.as_str()))),
                ("title", fields.title.as_deref().map(Value::from)),
                ("waits_for", fields.waits_for.clone().map(Value::from)),
            ]),
        ),
        Act::StoryAdd {
            id,
            board,
            title,
            acceptance,
            out_of_scope,
            preconditions,
            waits_for,
            tasks,
            ..
        } => obj_of(vec![
            ("acceptance", text(acceptance)),
            ("act", s("story_add")),
            ("board", s(board)),
            ("id", idv(id)),
            ("out_of_scope", text(out_of_scope)),
            ("preconditions", text(preconditions)),
            (
                "tasks",
                (!tasks.is_empty())
                    .then(|| Value::Array(tasks.iter().map(|t| task_json(t, None)).collect())),
            ),
            ("title", s(title)),
            ("waits_for", links(waits_for)),
        ]),
        Act::WaitAdd {
            id,
            board,
            title,
            at,
            ..
        } => obj_of(vec![
            ("act", s("wait_add")),
            ("at", Some(Value::from(fmt_datetime(*at)))),
            ("board", s(board)),
            ("id", idv(id)),
            ("title", s(title)),
        ]),
        Act::StorySet { id, fields } => named(
            "story_set",
            id,
            obj_of(vec![
                ("acceptance", fields.acceptance.as_deref().map(Value::from)),
                ("at", fields.at.map(|t| Value::from(fmt_datetime(t)))),
                ("out_of_scope", fields.out_of_scope.as_deref().map(Value::from)),
                ("preconditions", fields.preconditions.as_deref().map(Value::from)),
                ("title", fields.title.as_deref().map(Value::from)),
                ("waits_for", fields.waits_for.clone().map(Value::from)),
            ]),
        ),
        Act::StoryMove { id, board } => obj_of(vec![
            ("act", s("story_move")),
            ("board", s(board)),
            ("id", s(id)),
        ]),
        Act::StoryClose { id, verdict } => obj_of(vec![
            ("act", s("story_close")),
            ("id", s(id)),
            ("verdict", s(verdict.as_str())),
        ]),
        Act::TaskAdd { task, story } => {
            let mut v = task_json(task, Some(story));
            if let Some(m) = v.as_object_mut() {
                // "act" sorts before every task key
                let mut out = Map::new();
                out.insert("act".into(), Value::from("task_add"));
                out.extend(std::mem::take(m));
                *m = out;
            }
            v
        }
        Act::TaskSet { id, fields } => named(
            "task_set",
            id,
            obj_of(vec![
                ("details", fields.details.as_deref().map(Value::from)),
                ("human", fields.human.map(Value::Bool)),
                ("title", fields.title.as_deref().map(Value::from)),
            ]),
        ),
        Act::TaskRemove { id } => obj_of(vec![("act", s("task_remove")), ("id", s(id))]),
        Act::StoryRemove { id } => obj_of(vec![("act", s("story_remove")), ("id", s(id))]),
        Act::BoardRemove { id } => obj_of(vec![("act", s("board_remove")), ("id", s(id))]),
    }
}

fn package_json(p: &Package) -> Value {
    obj_of(vec![
        ("acts", Some(Value::Array(p.acts.iter().map(act_json).collect()))),
        ("base_rev", Some(Value::from(p.base_rev))),
        ("op", s(OP)),
        ("replaces", p.replaces.as_deref().map(Value::from)),
        ("summary", s(&p.summary)),
    ])
}

/// A payload after canonicalization at the propose door.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canonical {
    /// The payload members sign: ids only, keys sorted, empty optionals dropped.
    pub payload: Value,
    /// The ids the engine minted, in act order, a story before its tasks.
    pub minted: Vec<Id>,
}

/// Canonicalize a `board_ops` payload at the propose door: mint every
/// missing id, replace every `@ref`, drop the `ref` keys, re-emit in the
/// one canonical form.
///
/// # Errors
/// The shape check's first reason, or the minter's.
pub fn board_canonicalize(
    payload: &Value,
    mint: &mut dyn FnMut() -> Result<Id, String>,
) -> Result<Canonical, String> {
    let mut p = parse_package(payload, Door::Propose)?;
    let mut refs: BTreeMap<String, Id> = BTreeMap::new();
    let mut minted = Vec::new();
    for act in &mut p.acts {
        for (id, rf) in act.new_slots() {
            let new = match id {
                Some(id) => id.clone(),
                None => {
                    let m = mint()?;
                    minted.push(m.clone());
                    *id = Some(m.clone());
                    m
                }
            };
            if let Some(r) = rf.take() {
                refs.insert(r, new);
            }
        }
    }
    for act in &mut p.acts {
        for slot in act.refs_mut() {
            if let Some(id) = refs.get(slot.as_str()) {
                slot.clone_from(id);
            }
        }
    }
    let out = package_json(&p);
    validate_board_wire(&out)?;
    Ok(Canonical {
        payload: out,
        minted,
    })
}

// --------------------------------------------------------------- derive --

/// A story's derived state (C§4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoryStatus {
    /// Its board plans, or a prerequisite is not met.
    Waiting,
    /// Its board runs and every prerequisite is met.
    InProgress,
    /// Voted done.
    Done,
    /// Voted discarded.
    Discarded,
}

/// What a waiting story waits for; empty for any other.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Waits {
    /// Its board is in planning.
    pub planning: bool,
    /// Its prerequisite stories not yet done.
    pub stories: Vec<Id>,
    /// The boards its board waits for that are not finished.
    pub boards: Vec<Id>,
}

/// One story's derived state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoryDerived {
    /// The state.
    pub status: StoryStatus,
    /// What it waits for while waiting.
    pub waits: Waits,
}

/// The derived view of a fold state: a pure function of it, no clock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Derived {
    /// Per story.
    pub stories: BTreeMap<Id, StoryDerived>,
    /// Per board, the boards it waits for that are not finished.
    pub boards: BTreeMap<Id, Vec<Id>>,
}

fn board_waits(st: &BoardsState, board: &str) -> Vec<Id> {
    st.boards.get(board).map_or_else(Vec::new, |b| {
        b.waits_for
            .iter()
            .filter(|w| st.boards.get(*w).map(|x| x.state) != Some(Phase::Finished))
            .cloned()
            .collect()
    })
}

fn story_derived(st: &BoardsState, s: &Story) -> StoryDerived {
    let status = match s.verdict {
        Some(Verdict::Done) => StoryStatus::Done,
        Some(Verdict::Discarded) => StoryStatus::Discarded,
        None => StoryStatus::Waiting,
    };
    if status != StoryStatus::Waiting {
        return StoryDerived {
            status,
            waits: Waits::default(),
        };
    }
    let waits = Waits {
        planning: st.boards.get(&s.board).map(|b| b.state) != Some(Phase::Execution),
        stories: s
            .waits_for()
            .iter()
            .filter(|w| st.stories.get(*w).and_then(|x| x.verdict) != Some(Verdict::Done))
            .cloned()
            .collect(),
        boards: board_waits(st, &s.board),
    };
    if waits == Waits::default() {
        StoryDerived {
            status: StoryStatus::InProgress,
            waits,
        }
    } else {
        StoryDerived { status, waits }
    }
}

/// Per story `waiting | in_progress | done | discarded` and what each
/// waiting story and each board waits for (C§4).
#[must_use]
pub fn derive(st: &BoardsState) -> Derived {
    Derived {
        stories: st
            .stories
            .iter()
            .map(|(id, s)| (id.clone(), story_derived(st, s)))
            .collect(),
        boards: st
            .boards
            .keys()
            .map(|id| (id.clone(), board_waits(st, id)))
            .collect(),
    }
}

// ----------------------------------------------------------------- fold --

/// What one applied payload did to the state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FoldStep {
    /// The package applied.
    Applied,
    /// The package was void: `rev` moved, nothing else did.
    Void(VoidReason),
    /// Not a `board_ops` package: the state is untouched, `rev` too.
    Skipped,
}

/// A void reason and the element it concerns.
struct Fault {
    reason: String,
    element: Option<Id>,
}

impl Fault {
    fn at(id: &str, reason: &str) -> Self {
        Fault {
            reason: format!("{} {reason}", short_id(id)),
            element: Some(id.to_string()),
        }
    }
}

impl From<String> for Fault {
    fn from(reason: String) -> Self {
        Fault {
            reason,
            element: None,
        }
    }
}

/// The working copy a package applies to, plus what it removed.
struct Work {
    st: BoardsState,
    removed: BTreeSet<Id>,
    removed_finished: BTreeSet<Id>,
    /// Stories not waiting when the package met the state; only these cannot move.
    not_waiting: BTreeSet<Id>,
    /// Per board, its first open story: set while [`Work::offers`] runs.
    open_on: Option<BTreeMap<Id, Id>>,
}

impl Work {
    fn free(&self, id: &str) -> Result<(), Fault> {
        if self.removed.contains(id) {
            return Err(Fault::at(id, "id removed in this package"));
        }
        if self.st.boards.contains_key(id)
            || self.st.stories.contains_key(id)
            || self.st.tasks.contains_key(id)
        {
            Err(Fault::at(id, "already exists"))
        } else {
            Ok(())
        }
    }

    fn board(&self, id: &str) -> Result<&Board, Fault> {
        self.st
            .boards
            .get(id)
            .ok_or_else(|| Fault::at(id, "unknown board"))
    }

    fn open_board(&self, id: &str) -> Result<(), Fault> {
        if self.board(id)?.state == Phase::Finished {
            return Err(Fault::at(id, "board finished"));
        }
        Ok(())
    }

    fn story(&self, id: &str) -> Result<&Story, Fault> {
        self.st
            .stories
            .get(id)
            .ok_or_else(|| Fault::at(id, "unknown story"))
    }

    fn open_story(&self, id: &str) -> Result<&Story, Fault> {
        let s = self.story(id)?;
        if s.is_terminal() {
            return Err(Fault::at(id, "story closed"));
        }
        Ok(s)
    }

    fn open_task(&self, id: &str) -> Result<(), Fault> {
        let t = self
            .st
            .tasks
            .get(id)
            .ok_or_else(|| Fault::at(id, "unknown task"))?;
        if self.st.stories.get(&t.story).map_or(true, Story::is_terminal) {
            return Err(Fault::at(id, "story closed"));
        }
        Ok(())
    }

    /// An act's own rules on the state it meets: THE checks, for the fold
    /// and for what an element offers ([`Offers`]).
    fn check(&self, act: &Act) -> Result<(), Fault> {
        match act {
            Act::BoardAdd { id, .. } => {
                self.free(id.as_deref().ok_or_else(|| Fault::from("board_add: id missing".to_string()))?)?;
            }
            Act::BoardSet { id, fields } => {
                self.open_board(id)?;
                if let Some(to) = fields.state {
                    let from = self.board(id)?.state;
                    if from != to && !from.may_step(to) {
                        return Err(Fault::at(
                            id,
                            &format!("{} to {} not allowed", from.as_str(), to.as_str()),
                        ));
                    }
                    if to == Phase::Finished {
                        let open = match &self.open_on {
                            Some(ix) => ix.get(id),
                            None => self
                                .st
                                .stories
                                .iter()
                                .find(|(_, s)| s.board == *id && !s.is_terminal())
                                .map(|(sid, _)| sid),
                        };
                        if let Some(sid) = open {
                            return Err(Fault::at(
                                id,
                                &format!("cannot finish: open story {}", short_id(sid)),
                            ));
                        }
                    }
                }
            }
            Act::StoryAdd { id, board, tasks, .. } => {
                let id = id.as_deref().ok_or_else(|| Fault::from("story_add: id missing".to_string()))?;
                self.free(id)?;
                self.open_board(board)?;
                let mut seen = BTreeSet::from([id]);
                for t in tasks {
                    let tid = t.id.as_deref().ok_or_else(|| Fault::from("task: id missing".to_string()))?;
                    self.free(tid)?;
                    if !seen.insert(tid) {
                        return Err(Fault::at(tid, "already exists"));
                    }
                }
            }
            Act::WaitAdd { id, board, .. } => {
                self.free(id.as_deref().ok_or_else(|| Fault::from("wait_add: id missing".to_string()))?)?;
                self.open_board(board)?;
            }
            Act::StorySet { id, fields } => match &self.open_story(id)?.kind {
                StoryKind::Work { .. } if fields.at.is_some() => {
                    return Err(Fault::at(id, "at: wait story only"));
                }
                StoryKind::Wait { .. }
                    if fields.acceptance.is_some()
                        || fields.out_of_scope.is_some()
                        || fields.preconditions.is_some()
                        || fields.waits_for.is_some() =>
                {
                    return Err(Fault::at(id, "wait story: title and at only"));
                }
                _ => {}
            },
            Act::StoryMove { id, board } => {
                self.open_board(board)?;
                if self.story(id)?.is_terminal() {
                    return Err(Fault::at(id, "story closed"));
                }
                if self.not_waiting.contains(id) {
                    return Err(Fault::at(id, "story not waiting"));
                }
            }
            Act::StoryClose { id, verdict } => {
                if matches!(self.open_story(id)?.kind, StoryKind::Wait { .. }) && *verdict != Verdict::Done {
                    return Err(Fault::at(id, "wait story: done only"));
                }
            }
            Act::TaskAdd { task, story } => {
                if matches!(self.open_story(story)?.kind, StoryKind::Wait { .. }) {
                    return Err(Fault::at(story, "wait story: no tasks"));
                }
                self.free(task.id.as_deref().ok_or_else(|| Fault::from("task: id missing".to_string()))?)?;
            }
            Act::TaskSet { id, .. } | Act::TaskRemove { id } => self.open_task(id)?,
            Act::StoryRemove { id } => {
                if self.story(id)?.verdict == Some(Verdict::Done) {
                    return Err(Fault::at(id, "story done"));
                }
            }
            Act::BoardRemove { id } => {
                self.board(id)?;
            }
        }
        Ok(())
    }

    /// Insert a checked task: its id is there and free.
    fn put_task(&mut self, t: NewTask, story: &str) {
        let Some(id) = t.id else { return };
        self.st.tasks.insert(
            id,
            Task {
                story: story.to_string(),
                title: t.title,
                details: t.details,
                human: t.human,
            },
        );
    }

    fn drop_task(&mut self, id: &str) {
        self.st.tasks.remove(id);
        self.removed.insert(id.to_string());
    }

    fn drop_story(&mut self, id: &str) {
        self.st.stories.remove(id);
        let tasks: Vec<Id> = self
            .st
            .tasks
            .iter()
            .filter(|(_, t)| t.story == id)
            .map(|(tid, _)| tid.clone())
            .collect();
        for t in tasks {
            self.drop_task(&t);
        }
        self.removed.insert(id.to_string());
    }

    /// One act: [`Work::check`], then the write, which cannot fail.
    fn apply(&mut self, act: Act) -> Result<(), Fault> {
        self.check(&act)?;
        self.write(act);
        Ok(())
    }

    /// The write of an act `check` passed: every id it names exists, or is
    /// free and present for an add. Infallible by construction.
    fn write(&mut self, act: Act) {
        match act {
            Act::BoardAdd { id: Some(id), title, details, state, waits_for, .. } => {
                self.st.boards.insert(id, Board { title, details, state, waits_for });
            }
            Act::BoardSet { id, fields } => {
                if let Some(b) = self.st.boards.get_mut(&id) {
                    if let Some(v) = fields.title {
                        b.title = v;
                    }
                    if let Some(v) = fields.details {
                        b.details = v;
                    }
                    if let Some(v) = fields.state {
                        b.state = v;
                    }
                    if let Some(v) = fields.waits_for {
                        b.waits_for = v;
                    }
                }
            }
            Act::StoryAdd { id: Some(id), board, title, acceptance, out_of_scope, preconditions, waits_for, tasks, .. } => {
                let kind = StoryKind::Work { acceptance, out_of_scope, preconditions, waits_for };
                self.st.stories.insert(id.clone(), Story { board, title, verdict: None, kind });
                for t in tasks {
                    self.put_task(t, &id);
                }
            }
            Act::WaitAdd { id: Some(id), board, title, at, .. } => {
                self.st.stories.insert(id, Story { board, title, verdict: None, kind: StoryKind::Wait { at } });
            }
            Act::StorySet { id, fields } => {
                let Some(s) = self.st.stories.get_mut(&id) else { return };
                if let Some(v) = fields.title {
                    s.title = v;
                }
                match &mut s.kind {
                    StoryKind::Work { acceptance, out_of_scope, preconditions, waits_for } => {
                        if let Some(v) = fields.acceptance {
                            *acceptance = v;
                        }
                        if let Some(v) = fields.out_of_scope {
                            *out_of_scope = v;
                        }
                        if let Some(v) = fields.preconditions {
                            *preconditions = v;
                        }
                        if let Some(v) = fields.waits_for {
                            *waits_for = v;
                        }
                    }
                    StoryKind::Wait { at } => {
                        if let Some(v) = fields.at {
                            *at = v;
                        }
                    }
                }
            }
            Act::StoryMove { id, board } => {
                if let Some(s) = self.st.stories.get_mut(&id) {
                    s.board = board;
                }
            }
            Act::StoryClose { id, verdict } => {
                if let Some(s) = self.st.stories.get_mut(&id) {
                    s.verdict = Some(verdict);
                }
            }
            Act::TaskAdd { task, story } => self.put_task(task, &story),
            Act::TaskSet { id, fields } => {
                let Some(t) = self.st.tasks.get_mut(&id) else { return };
                if let Some(v) = fields.title {
                    t.title = v;
                }
                if let Some(v) = fields.details {
                    t.details = v;
                }
                if let Some(v) = fields.human {
                    t.human = v;
                }
            }
            Act::TaskRemove { id } => self.drop_task(&id),
            Act::StoryRemove { id } => self.drop_story(&id),
            Act::BoardRemove { id } => {
                if self.st.boards.get(&id).is_some_and(|b| b.state == Phase::Finished) {
                    self.removed_finished.insert(id.clone());
                }
                let on: Vec<Id> = self
                    .st
                    .stories
                    .iter()
                    .filter(|(_, s)| s.board == id)
                    .map(|(sid, _)| sid.clone())
                    .collect();
                for sid in on {
                    self.drop_story(&sid);
                }
                self.st.boards.remove(&id);
                self.removed.insert(id);
            }
            // an add without an id: `check` refused it
            Act::BoardAdd { id: None, .. } | Act::StoryAdd { id: None, .. } | Act::WaitAdd { id: None, .. } => {}
        }
    }

    /// The rules checked once, on the state after the last act.
    fn check_after(&mut self) -> Result<(), Fault> {
        let (st, removed, removed_finished) =
            (&mut self.st, &self.removed, &self.removed_finished);
        // a terminal story no longer waits: its links to removed or moved stories go
        let story_board: BTreeMap<Id, Id> = st
            .stories
            .iter()
            .map(|(id, s)| (id.clone(), s.board.clone()))
            .collect();
        for s in st.stories.values_mut() {
            if !s.is_terminal() {
                continue;
            }
            let board = s.board.clone();
            if let StoryKind::Work { waits_for, .. } = &mut s.kind {
                waits_for.retain(|w| match story_board.get(w) {
                    Some(b) => *b == board,
                    None => !removed.contains(w),
                });
            }
        }
        let board_ids: BTreeSet<Id> = st.boards.keys().cloned().collect();
        for b in st.boards.values_mut() {
            let finished = b.state == Phase::Finished;
            b.waits_for.retain(|w| {
                board_ids.contains(w)
                    || !(removed_finished.contains(w) || (finished && removed.contains(w)))
            });
        }
        for (id, s) in &st.stories {
            for w in s.waits_for() {
                match st.stories.get(w) {
                    None if removed.contains(w) => {
                        return Err(Fault::at(id, &format!("waits for removed {}", short_id(w))))
                    }
                    None => {
                        return Err(Fault::at(id, &format!("unknown story {}", short_id(w))))
                    }
                    Some(t) if !s.is_terminal() && t.verdict == Some(Verdict::Discarded) => {
                        return Err(Fault::at(
                            id,
                            &format!("waits for discarded {}", short_id(w)),
                        ))
                    }
                    Some(t) if t.board != s.board => {
                        return Err(Fault::at(
                            id,
                            &format!("waits for {} on another board", short_id(w)),
                        ))
                    }
                    Some(_) => {}
                }
            }
        }
        for (id, b) in &st.boards {
            if let Some(w) = b.waits_for.iter().find(|w| !st.boards.contains_key(*w)) {
                let why = if removed.contains(w) {
                    "waits for removed"
                } else {
                    "unknown board"
                };
                return Err(Fault::at(id, &format!("{why} {}", short_id(w))));
            }
        }
        let story_links: BTreeMap<&str, &[Id]> = st
            .stories
            .iter()
            .map(|(id, s)| (id.as_str(), s.waits_for()))
            .collect();
        if let Some(id) = find_cycle(&story_links) {
            return Err(Fault::at(&id, "waits_for forms a cycle"));
        }
        let board_links: BTreeMap<&str, &[Id]> = st
            .boards
            .iter()
            .map(|(id, b)| (id.as_str(), b.waits_for.as_slice()))
            .collect();
        if let Some(id) = find_cycle(&board_links) {
            return Err(Fault::at(&id, "waits_for forms a cycle"));
        }
        if !st.boards.values().any(|b| b.state != Phase::Finished) {
            return Err(Fault::from("no open board".to_string()));
        }
        Ok(())
    }
}

/// A node on a `waits_for` cycle, if any (iterative DFS - no recursion
/// depth limit on a long chain).
fn find_cycle(links: &BTreeMap<&str, &[Id]>) -> Option<Id> {
    // 1 = on the current path, 2 = done
    let mut color: BTreeMap<&str, u8> = BTreeMap::new();
    for root in links.keys() {
        if color.contains_key(root) {
            continue;
        }
        let mut stack: Vec<(&str, usize)> = vec![(root, 0)];
        color.insert(root, 1);
        while let Some((node, i)) = stack.pop() {
            let out = links.get(node).copied().unwrap_or(&[]);
            if let Some(next) = out.get(i) {
                stack.push((node, i + 1));
                match color.get(next.as_str()) {
                    Some(1) => return Some(next.clone()),
                    Some(_) => {}
                    None if links.contains_key(next.as_str()) => {
                        color.insert(next.as_str(), 1);
                        stack.push((next.as_str(), 0));
                    }
                    None => {}
                }
            } else {
                color.insert(node, 2);
            }
        }
    }
    None
}

impl Work {
    /// What each element's own rules allow next ([`Offers`]).
    fn offers(&mut self) -> Offers {
        let mut ix = BTreeMap::new();
        for (sid, s) in self.st.stories.iter().filter(|(_, s)| !s.is_terminal()) {
            ix.entry(s.board.clone()).or_insert_with(|| sid.clone());
        }
        self.open_on = Some(ix);
        let out = self.offers_indexed();
        self.open_on = None;
        out
    }

    fn offers_indexed(&self) -> Offers {
        let mut out = Offers::default();
        let fresh = (1u32..).map(|n| format!("ffffffff{n:024x}")).find(|x| self.free(x).is_ok()).unwrap_or_default();
        let mut offer = |el: &Id, name: &str, act: Act| {
            if self.check(&act).is_ok() {
                out.acts.entry(el.clone()).or_default().push(name.to_string());
            }
        };
        for (id, b) in &self.st.boards {
            for to in [Phase::Planning, Phase::Execution, Phase::Finished] {
                if to != b.state {
                    let fields = BoardFields { state: Some(to), ..BoardFields::default() };
                    offer(id, to.as_str(), Act::BoardSet { id: id.clone(), fields });
                }
            }
            offer(id, "set", Act::BoardSet { id: id.clone(), fields: BoardFields::default() });
            offer(id, "remove", Act::BoardRemove { id: id.clone() });
            let story = Act::WaitAdd { id: Some(fresh.clone()), rf: None, board: id.clone(), title: String::new(), at: NaiveDateTime::MIN };
            offer(id, "story_add", story);
        }
        for id in self.st.stories.keys() {
            offer(id, "set", Act::StorySet { id: id.clone(), fields: StoryFields::default() });
            offer(id, "remove", Act::StoryRemove { id: id.clone() });
            for v in [Verdict::Done, Verdict::Discarded] {
                offer(id, v.as_str(), Act::StoryClose { id: id.clone(), verdict: v });
            }
            let task = NewTask { id: Some(fresh.clone()), rf: None, title: String::new(), details: String::new(), human: false };
            offer(id, "task_add", Act::TaskAdd { task, story: id.clone() });
        }
        for id in self.st.tasks.keys() {
            offer(id, "set", Act::TaskSet { id: id.clone(), fields: TaskFields::default() });
            offer(id, "remove", Act::TaskRemove { id: id.clone() });
        }
        // a move checks the story, then the target board: each once
        let movable: Vec<(&Id, &Story)> = self
            .st
            .stories
            .iter()
            .filter(|(id, s)| self.check(&Act::StoryMove { id: (*id).clone(), board: s.board.clone() }).is_ok())
            .collect();
        if let Some((rep, _)) = movable.first() {
            let targets: Vec<&Id> = self
                .st
                .boards
                .keys()
                .filter(|b| self.check(&Act::StoryMove { id: (*rep).clone(), board: (*b).clone() }).is_ok())
                .collect();
            for (id, s) in &movable {
                let to: Vec<Id> = targets.iter().filter(|b| ***b != s.board).map(|b| (*b).clone()).collect();
                if !to.is_empty() {
                    out.moves.insert((*id).clone(), to);
                }
            }
        }
        out
    }

    fn new(st: &BoardsState) -> Self {
        Work {
            st: st.clone(),
            removed: BTreeSet::new(),
            removed_finished: BTreeSet::new(),
            open_on: None,
            not_waiting: derive(st)
                .stories
                .into_iter()
                .filter(|(_, d)| d.status != StoryStatus::Waiting)
                .map(|(id, _)| id)
                .collect(),
        }
    }
}

fn apply_package(st: &BoardsState, p: Package) -> Result<BoardsState, Fault> {
    let mut w = Work::new(st);
    for act in p.acts {
        w.apply(act)?;
    }
    w.check_after()?;
    w.st.rev = st.rev.saturating_add(1);
    Ok(w.st)
}

fn fold_result(st: &BoardsState, payload: &Value) -> Result<BoardsState, Fault> {
    parse_package(payload, Door::Canonical)
        .map_err(Fault::from)
        .and_then(|p| apply_package(st, p))
}

/// Fold one applied payload onto `st`. A `board_ops` package either applies
/// whole or is void; anything else, an applied `kanban_ops` entry
/// included, is skipped.
pub fn board_fold_one(st: &mut BoardsState, payload: &Value, _seats: &BTreeSet<String>) -> FoldStep {
    if payload.get("op").and_then(Value::as_str) != Some(OP) {
        return FoldStep::Skipped;
    }
    match fold_result(st, payload) {
        Ok(next) => {
            *st = next;
            FoldStep::Applied
        }
        Err(e) => {
            st.rev = st.rev.saturating_add(1);
            FoldStep::Void(VoidReason(e.reason))
        }
    }
}

/// Fold more applied payloads onto a state (a cached prefix).
pub fn board_fold_onto(st: &mut BoardsState, applied: &[Value], seats: &BTreeSet<String>) {
    for p in applied {
        board_fold_one(st, p, seats);
    }
}

/// THE boards: every applied payload in chain order over the empty state.
#[must_use]
pub fn board_fold(applied: &[Value], seats: &BTreeSet<String>) -> BoardsState {
    let mut st = BoardsState::default();
    board_fold_onto(&mut st, applied, seats);
    st
}

/// Why a package would void now, and the element that reason concerns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrecheckFault {
    /// The fold's reason.
    pub reason: VoidReason,
    /// The element it concerns.
    pub element: Option<Id>,
}

/// The fold's own verdict over the current state, for a canonical payload.
///
/// # Errors
/// The first void reason.
pub fn board_precheck(
    st: &BoardsState,
    payload: &Value,
    seats: &BTreeSet<String>,
) -> Result<(), PrecheckFault> {
    board_apply(st, payload, seats).map(|_| ())
}

/// The state after a canonical package - what [`board_fold_one`] would
/// leave - or the first reason it would void now.
///
/// # Errors
/// The first void reason.
pub fn board_apply(
    st: &BoardsState,
    payload: &Value,
    _seats: &BTreeSet<String>,
) -> Result<BoardsState, PrecheckFault> {
    fold_result(st, payload).map_err(|f| PrecheckFault {
        reason: VoidReason(f.reason),
        element: f.element,
    })
}

/// What each element would take as the draft's next act: the acts its
/// own rules allow, judged by the fold's own checks. What the package as
/// a whole leaves (blockers, links, an open board) is the dry run's void.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offers {
    /// Per element: `set`, `remove`, `done`, `discarded`, `task_add`,
    /// `story_add` on a board, and a board's next states by name.
    #[serde(default)]
    pub acts: BTreeMap<Id, Vec<String>>,
    /// Per story that may move: the other boards it may move to.
    #[serde(default)]
    pub moves: BTreeMap<Id, Vec<Id>>,
}

/// A draft run through the fold once.
#[derive(Clone, Debug)]
pub struct DryRun {
    /// The state after the acts that apply: all of them, or those before
    /// the first act that faults.
    pub state: BoardsState,
    /// Why the package would void now.
    pub void: Option<PrecheckFault>,
    /// What each element offers on `state`.
    pub offers: Offers,
}

/// Run a canonical draft (`None`: no acts) through the fold in one pass.
///
/// # Errors
/// The shape check's first reason.
pub fn board_dry_run(st: &BoardsState, payload: Option<&Value>) -> Result<DryRun, String> {
    let acts = match payload {
        Some(p) => parse_package(p, Door::Canonical)?.acts,
        None => Vec::new(),
    };
    let mut w = Work::new(st);
    let mut void = None;
    for act in acts {
        // `check` runs before any write, so a fault leaves the prefix whole
        if let Err(f) = w.apply(act) {
            void = Some(f);
            break;
        }
    }
    // after an act fault every appended act still faults behind it
    let offers = if void.is_some() { Offers::default() } else { w.offers() };
    if void.is_none() && payload.is_some() {
        let acted = w.st.clone();
        match w.check_after() {
            Ok(()) => w.st.rev = st.rev.saturating_add(1),
            Err(f) => {
                w.st = acted;
                void = Some(f);
            }
        }
    }
    Ok(DryRun {
        state: w.st,
        void: void.map(|f| PrecheckFault { reason: VoidReason(f.reason), element: f.element }),
        offers,
    })
}

/// The wait stories a canonical package closes, each with the `at` it is
/// judged on (C§2.4 clock gate): the `at` its close meets after the
/// package's earlier acts, for a story that existed before the package no
/// earlier than its ratified `at` - a package cannot pull `at` in and close.
/// Acts after a fault are not read; a payload that does not parse closes none.
#[must_use]
pub fn wait_closes(st: &BoardsState, payload: &Value) -> Vec<(Id, NaiveDateTime)> {
    let wait_at = |s: &BoardsState, id: &str| match s.stories.get(id).map(|s| &s.kind) {
        Some(StoryKind::Wait { at }) => Some(*at),
        _ => None,
    };
    let Ok(p) = parse_package(payload, Door::Canonical) else {
        return Vec::new();
    };
    let mut w = Work::new(st);
    let mut out = Vec::new();
    for act in p.acts {
        if let Act::StoryClose { id, .. } = &act {
            if let Some(met) = wait_at(&w.st, id) {
                let ratified = wait_at(st, id).unwrap_or(met);
                out.push((id.clone(), met.max(ratified)));
            }
        }
        if w.apply(act).is_err() {
            break;
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod oracle;
