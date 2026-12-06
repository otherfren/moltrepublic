//! The Robo-Scrum boards as a deterministic FOLD (`docs/06_board_graph.md`
//! §3, §3.1): applied `task_ops` packages in chain order over the empty
//! state. One level: a board holds tasks in a voted priority order. A
//! package applies all-or-nothing; one that breaks a rule is VOID - it
//! still counts in `rev`, it changes nothing else. No clock, no RNG, no I/O.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::datetime::{fmt_datetime, parse_datetime};

pub use crate::wiki_fold::VoidReason;

/// An element id: 32 lowercase hex chars (128 random bits, minted at propose).
pub type Id = String;

/// The op name of a board package.
pub const OP: &str = "task_ops";

const TIME_ONLY: &str = "time conditional: title, at and waits_for only";

/// A board's voted state (C§3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The tasks are worked out; nothing runs.
    Planning,
    /// Every task whose prerequisites are met is in progress.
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

/// A task's voted, final verdict.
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
    /// One line.
    pub title: String,
    /// Free text.
    pub details: String,
    /// The voted state.
    pub state: Phase,
    /// Boards that must be finished before anything here runs.
    pub waits_for: Vec<Id>,
    /// The voted priority: every task of the board, closed ones too, each once.
    pub order: Vec<Id>,
}

/// A work task or a time conditional.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskKind {
    /// An ordinary task.
    Work {
        /// Free text.
        details: String,
        /// When the task is done.
        acceptance: String,
        /// What is explicitly not part of it.
        out_of_scope: String,
        /// What must hold before work starts.
        preconditions: String,
        /// Needs a person; a declaration, no barrier.
        human: bool,
    },
    /// "Not before" `at`, UTC; closed by a vote once a signer's clock reached it.
    Time {
        /// The timestamp; the fold never compares it with a clock.
        at: NaiveDateTime,
    },
}

/// One task as the fold leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The board it belongs to.
    pub board: Id,
    /// One line.
    pub title: String,
    /// Tasks of the same board that must be done first.
    pub waits_for: Vec<Id>,
    /// `None` while open.
    pub verdict: Option<Verdict>,
    /// Work or time conditional.
    pub kind: TaskKind,
}

impl Task {
    /// Done or discarded.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.verdict.is_some()
    }

    /// A time conditional.
    #[must_use]
    pub fn is_time(&self) -> bool {
        matches!(self.kind, TaskKind::Time { .. })
    }

    /// A time conditional's `at`.
    #[must_use]
    pub fn at(&self) -> Option<NaiveDateTime> {
        match self.kind {
            TaskKind::Time { at } => Some(at),
            TaskKind::Work { .. } => None,
        }
    }

    /// Tagged human; never a time conditional.
    #[must_use]
    pub fn human(&self) -> bool {
        matches!(self.kind, TaskKind::Work { human: true, .. })
    }

    fn to_json(&self) -> Value {
        let mut pairs = vec![
            ("board", s(&self.board)),
            ("title", s(&self.title)),
            ("verdict", self.verdict.map(|v| Value::from(v.as_str()))),
            ("waits_for", links(&self.waits_for)),
        ];
        pairs.extend(kind_pairs(&self.kind));
        pairs.push((
            "kind",
            s(if self.is_time() { "time" } else { "work" }),
        ));
        obj_of(pairs)
    }
}

fn kind_pairs(k: &TaskKind) -> Vec<(&'static str, Option<Value>)> {
    match k {
        TaskKind::Work {
            details,
            acceptance,
            out_of_scope,
            preconditions,
            human,
        } => vec![
            ("acceptance", text(acceptance)),
            ("details", text(details)),
            ("human", human.then_some(Value::Bool(true))),
            ("out_of_scope", text(out_of_scope)),
            ("preconditions", text(preconditions)),
        ],
        TaskKind::Time { at } => vec![("at", Some(Value::from(fmt_datetime(*at))))],
    }
}

/// The fold result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardsState {
    /// `task_ops` packages folded, void ones too.
    pub rev: u64,
    /// Every board; none by default.
    pub boards: BTreeMap<Id, Board>,
    /// Every task.
    pub tasks: BTreeMap<Id, Task>,
}

impl BoardsState {
    /// The canonical JSON form; keys inserted sorted so the bytes do not
    /// depend on serde_json's map flavour.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut boards = Map::new();
        for (id, b) in &self.boards {
            boards.insert(
                id.clone(),
                obj_of(vec![
                    ("details", text(&b.details)),
                    ("order", links(&b.order)),
                    ("state", s(b.state.as_str())),
                    ("title", s(&b.title)),
                    ("waits_for", links(&b.waits_for)),
                ]),
            );
        }
        let mut tasks = Map::new();
        for (id, t) in &self.tasks {
            tasks.insert(id.clone(), t.to_json());
        }
        let mut m = Map::new();
        m.insert("boards".into(), Value::Object(boards));
        m.insert("rev".into(), Value::from(self.rev));
        m.insert("tasks".into(), Value::Object(tasks));
        Value::Object(m)
    }

    /// A task's 1-based place in its board's order.
    #[must_use]
    pub fn rank(&self, task: &str) -> Option<usize> {
        let b = self.boards.get(&self.tasks.get(task)?.board)?;
        b.order.iter().position(|x| x == task).map(|i| i + 1)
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

#[derive(Clone, Debug, Default)]
struct BoardFields {
    title: Option<String>,
    details: Option<String>,
    state: Option<Phase>,
    waits_for: Option<Vec<Id>>,
}

#[derive(Clone, Debug, Default)]
struct TaskFields {
    title: Option<String>,
    details: Option<String>,
    acceptance: Option<String>,
    out_of_scope: Option<String>,
    preconditions: Option<String>,
    human: Option<bool>,
    waits_for: Option<Vec<Id>>,
    at: Option<NaiveDateTime>,
}

impl TaskFields {
    fn work_only(&self) -> bool {
        self.details.is_some()
            || self.acceptance.is_some()
            || self.out_of_scope.is_some()
            || self.preconditions.is_some()
            || self.human.is_some()
    }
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
    BoardRemove {
        id: Id,
    },
    TaskAdd {
        id: Option<Id>,
        rf: Option<String>,
        board: Id,
        title: String,
        waits_for: Vec<Id>,
        before: Option<Id>,
        kind: TaskKind,
    },
    TaskSet {
        id: Id,
        fields: TaskFields,
    },
    TaskPlace {
        id: Id,
        before: Option<Id>,
    },
    TaskMove {
        id: Id,
        board: Id,
    },
    TaskClose {
        id: Id,
        verdict: Verdict,
    },
    TaskRemove {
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
            Act::TaskAdd {
                board,
                waits_for,
                before,
                ..
            } => {
                let mut out = vec![board];
                out.extend(waits_for.iter_mut());
                out.extend(before.iter_mut());
                out
            }
            Act::TaskSet { id, fields } => {
                let mut out = vec![id];
                if let Some(w) = &mut fields.waits_for {
                    out.extend(w.iter_mut());
                }
                out
            }
            Act::TaskPlace { id, before } => {
                let mut out = vec![id];
                out.extend(before.iter_mut());
                out
            }
            Act::TaskMove { id, board } => vec![id, board],
            Act::TaskClose { id, .. } | Act::TaskRemove { id } | Act::BoardRemove { id } => vec![id],
        }
    }

    /// The new element's `(id, ref)` slot.
    fn new_slot(&mut self) -> Option<(&mut Option<Id>, &mut Option<String>)> {
        match self {
            Act::BoardAdd { id, rf, .. } | Act::TaskAdd { id, rf, .. } => Some((id, rf)),
            _ => None,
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

impl Reader<'_> {
    fn before(&self, own: Option<&str>) -> Result<Option<Id>, String> {
        let Some(v) = self.obj.get("before") else {
            return Ok(None);
        };
        let s = v
            .as_str()
            .ok_or_else(|| format!("{}: before not a string", self.what))?;
        let id = self.id_value("before", s)?;
        if own == Some(id.as_str()) {
            return Err(format!("{}: before names itself", self.what));
        }
        Ok(Some(id))
    }

    fn waits_for(&self, own: Option<&str>) -> Result<Vec<Id>, String> {
        match self.obj.get("waits_for") {
            None => Ok(Vec::new()),
            Some(w) => self.id_list("waits_for", w, own),
        }
    }
}

/// The element's own id or ref, to refuse a link to itself.
fn own_of(r: &Reader<'_>) -> Option<String> {
    match (r.obj.get("id").and_then(Value::as_str), r.obj.get("ref").and_then(Value::as_str)) {
        (Some(id), _) => Some(id.to_string()),
        (None, Some(rf)) => Some(format!("@{rf}")),
        (None, None) => None,
    }
}

fn parse_task_add(r: &Reader<'_>) -> Result<Act, String> {
    r.only(&[
        "act",
        "id",
        "ref",
        "board",
        "title",
        "details",
        "acceptance",
        "out_of_scope",
        "preconditions",
        "human",
        "waits_for",
        "at",
        "before",
    ])?;
    let (id, rf) = r.new_id()?;
    let own = own_of(r);
    let waits_for = r.waits_for(own.as_deref())?;
    let before = r.before(own.as_deref())?;
    let details = r.opt_text("details")?;
    let acceptance = r.opt_text("acceptance")?;
    let out_of_scope = r.opt_text("out_of_scope")?;
    let preconditions = r.opt_text("preconditions")?;
    let human = r.obj.get("human").map_or(Ok(false), |v| r.human(v))?;
    let kind = match r.obj.get("at") {
        None => TaskKind::Work {
            details,
            acceptance,
            out_of_scope,
            preconditions,
            human,
        },
        Some(at) => {
            let plain = [&details, &acceptance, &out_of_scope, &preconditions]
                .iter()
                .all(|t| t.is_empty());
            if !plain || human {
                return Err(format!("{}: {TIME_ONLY}", r.what));
            }
            TaskKind::Time {
                at: r.at(Some(at))?,
            }
        }
    };
    Ok(Act::TaskAdd {
        id,
        rf,
        board: r.id("board")?,
        title: r.title(r.obj.get("title"))?,
        waits_for,
        before,
        kind,
    })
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
            Ok(Act::BoardAdd {
                id,
                rf,
                title: r.title(obj.get("title"))?,
                details: r.opt_text("details")?,
                state,
                waits_for: r.waits_for(own.as_deref())?,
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
        "task_add" => parse_task_add(&r),
        "task_set" => {
            let f = r.fields(&[
                "title",
                "details",
                "acceptance",
                "out_of_scope",
                "preconditions",
                "human",
                "waits_for",
                "at",
            ])?;
            let id = r.id("id")?;
            let mut fields = TaskFields::default();
            for (k, v) in f {
                match k.as_str() {
                    "title" => fields.title = Some(r.title(Some(v))?),
                    "details" => fields.details = Some(r.text(k, v)?),
                    "acceptance" => fields.acceptance = Some(r.text(k, v)?),
                    "out_of_scope" => fields.out_of_scope = Some(r.text(k, v)?),
                    "preconditions" => fields.preconditions = Some(r.text(k, v)?),
                    "human" => fields.human = Some(r.human(v)?),
                    "at" => fields.at = Some(r.at(Some(v))?),
                    _ => fields.waits_for = Some(r.id_list(k, v, Some(&id))?),
                }
            }
            Ok(Act::TaskSet { id, fields })
        }
        "task_place" => {
            r.only(&["act", "id", "before"])?;
            let id = r.id("id")?;
            Ok(Act::TaskPlace {
                before: r.before(Some(&id))?,
                id,
            })
        }
        "task_move" => {
            r.only(&["act", "id", "board"])?;
            Ok(Act::TaskMove {
                id: r.id("id")?,
                board: r.id("board")?,
            })
        }
        "task_close" => {
            r.only(&["act", "id", "verdict"])?;
            let verdict = obj
                .get("verdict")
                .and_then(Value::as_str)
                .and_then(Verdict::parse)
                .ok_or_else(|| format!("{what}: verdict: done or discarded"))?;
            Ok(Act::TaskClose {
                id: r.id("id")?,
                verdict,
            })
        }
        "task_remove" | "board_remove" => {
            r.only(&["act", "id"])?;
            let id = r.id("id")?;
            Ok(if name == "task_remove" {
                Act::TaskRemove { id }
            } else {
                Act::BoardRemove { id }
            })
        }
        other => Err(format!("acts[{i}]: unknown act `{other}`")),
    }
}

fn collect_refs(acts: &[Value]) -> Result<BTreeSet<String>, String> {
    let mut refs = BTreeSet::new();
    for a in acts {
        if let Some(r) = a.get("ref").and_then(Value::as_str) {
            if !refs.insert(r.to_string()) {
                return Err(format!("ref `{r}` twice"));
            }
        }
    }
    Ok(refs)
}

fn parse_package(v: &Value, door: Door) -> Result<Package, String> {
    let obj = v.as_object().ok_or("not an object")?;
    if obj.get("op").and_then(Value::as_str) != Some(OP) {
        return Err("op is task_ops".into());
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

fn act_json(a: &Act) -> Value {
    let named = |act: &str, id: &str, fields: Value| {
        obj_of(vec![("act", s(act)), ("fields", Some(fields)), ("id", s(id))])
    };
    let opt = |v: &Option<String>| v.as_deref().map(Value::from);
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
                ("details", opt(&fields.details)),
                ("state", fields.state.map(|p| Value::from(p.as_str()))),
                ("title", opt(&fields.title)),
                ("waits_for", fields.waits_for.clone().map(Value::from)),
            ]),
        ),
        Act::BoardRemove { id } => obj_of(vec![("act", s("board_remove")), ("id", s(id))]),
        Act::TaskAdd {
            id,
            board,
            title,
            waits_for,
            before,
            kind,
            ..
        } => {
            let mut pairs = vec![
                ("act", s("task_add")),
                ("before", idv(before)),
                ("board", s(board)),
                ("id", idv(id)),
                ("title", s(title)),
                ("waits_for", links(waits_for)),
            ];
            pairs.extend(kind_pairs(kind));
            obj_of(pairs)
        }
        Act::TaskSet { id, fields } => named(
            "task_set",
            id,
            obj_of(vec![
                ("acceptance", opt(&fields.acceptance)),
                ("at", fields.at.map(|t| Value::from(fmt_datetime(t)))),
                ("details", opt(&fields.details)),
                ("human", fields.human.map(Value::Bool)),
                ("out_of_scope", opt(&fields.out_of_scope)),
                ("preconditions", opt(&fields.preconditions)),
                ("title", opt(&fields.title)),
                ("waits_for", fields.waits_for.clone().map(Value::from)),
            ]),
        ),
        Act::TaskPlace { id, before } => obj_of(vec![
            ("act", s("task_place")),
            ("before", idv(before)),
            ("id", s(id)),
        ]),
        Act::TaskMove { id, board } => obj_of(vec![
            ("act", s("task_move")),
            ("board", s(board)),
            ("id", s(id)),
        ]),
        Act::TaskClose { id, verdict } => obj_of(vec![
            ("act", s("task_close")),
            ("id", s(id)),
            ("verdict", s(verdict.as_str())),
        ]),
        Act::TaskRemove { id } => obj_of(vec![("act", s("task_remove")), ("id", s(id))]),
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
    /// The ids the engine minted, in act order.
    pub minted: Vec<Id>,
}

/// Canonicalize a `task_ops` payload at the propose door: mint every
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
        if let Some((id, rf)) = act.new_slot() {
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

/// A task's derived state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Its board plans, or a prerequisite is not met.
    Waiting,
    /// Its board runs and every prerequisite is met.
    InProgress,
    /// Voted done.
    Done,
    /// Voted discarded.
    Discarded,
}

/// What a waiting task waits for; empty for any other.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Waits {
    /// Its board is not in execution.
    pub planning: bool,
    /// Its prerequisite tasks not yet done.
    pub tasks: Vec<Id>,
    /// The boards its board waits for that are not finished.
    pub boards: Vec<Id>,
}

/// One task's derived state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDerived {
    /// The state.
    pub status: TaskStatus,
    /// What it waits for while waiting.
    pub waits: Waits,
}

/// The derived view of a fold state: a pure function of it, no clock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Derived {
    /// Per task.
    pub tasks: BTreeMap<Id, TaskDerived>,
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

fn task_derived(st: &BoardsState, t: &Task) -> TaskDerived {
    let status = match t.verdict {
        Some(Verdict::Done) => TaskStatus::Done,
        Some(Verdict::Discarded) => TaskStatus::Discarded,
        None => TaskStatus::Waiting,
    };
    if status != TaskStatus::Waiting {
        return TaskDerived {
            status,
            waits: Waits::default(),
        };
    }
    let waits = Waits {
        planning: st.boards.get(&t.board).map(|b| b.state) != Some(Phase::Execution),
        tasks: t
            .waits_for
            .iter()
            .filter(|w| st.tasks.get(*w).and_then(|x| x.verdict) != Some(Verdict::Done))
            .cloned()
            .collect(),
        boards: board_waits(st, &t.board),
    };
    if waits == Waits::default() {
        TaskDerived {
            status: TaskStatus::InProgress,
            waits,
        }
    } else {
        TaskDerived { status, waits }
    }
}

/// Per task `waiting | in_progress | done | discarded` and what each
/// waiting task and each board waits for.
#[must_use]
pub fn derive(st: &BoardsState) -> Derived {
    Derived {
        tasks: st
            .tasks
            .iter()
            .map(|(id, t)| (id.clone(), task_derived(st, t)))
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
    /// Not a `task_ops` package: the state is untouched, `rev` too.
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
    /// Tasks not waiting when the package met the state; only these cannot move.
    not_waiting: BTreeSet<Id>,
    /// Per board, its first open task: set while [`Work::offers`] runs.
    open_on: Option<BTreeMap<Id, Id>>,
}

fn insert_before(order: &mut Vec<Id>, id: &str, before: Option<&str>) {
    let at = before
        .and_then(|b| order.iter().position(|x| x == b))
        .unwrap_or(order.len());
    order.insert(at, id.to_string());
}

impl Work {
    fn free(&self, id: &str) -> Result<(), Fault> {
        if self.removed.contains(id) {
            return Err(Fault::at(id, "id removed in this package"));
        }
        if self.st.boards.contains_key(id) || self.st.tasks.contains_key(id) {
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

    fn task(&self, id: &str) -> Result<&Task, Fault> {
        self.st
            .tasks
            .get(id)
            .ok_or_else(|| Fault::at(id, "unknown task"))
    }

    fn open_task(&self, id: &str) -> Result<&Task, Fault> {
        let t = self.task(id)?;
        if t.is_terminal() {
            return Err(Fault::at(id, "task closed"));
        }
        Ok(t)
    }

    /// `before`, if named, is a task on `board`; the fault names `id`.
    fn check_before(&self, id: &str, before: Option<&str>, board: &str) -> Result<(), Fault> {
        match before.map(|b| self.st.tasks.get(b)) {
            None => Ok(()),
            Some(None) => Err(Fault::at(id, "before: unknown task")),
            Some(Some(t)) if t.board != board => Err(Fault::at(id, "before: another board")),
            Some(Some(_)) => Ok(()),
        }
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
                                .tasks
                                .iter()
                                .find(|(_, t)| t.board == *id && !t.is_terminal())
                                .map(|(tid, _)| tid),
                        };
                        if let Some(tid) = open {
                            return Err(Fault::at(
                                id,
                                &format!("cannot finish: open task {}", short_id(tid)),
                            ));
                        }
                    }
                }
            }
            Act::BoardRemove { id } => {
                self.board(id)?;
            }
            Act::TaskAdd { id, board, before, .. } => {
                let id = id.as_deref().ok_or_else(|| Fault::from("task_add: id missing".to_string()))?;
                self.free(id)?;
                self.open_board(board)?;
                self.check_before(id, before.as_deref(), board)?;
            }
            Act::TaskSet { id, fields } => match &self.open_task(id)?.kind {
                TaskKind::Work { .. } if fields.at.is_some() => {
                    return Err(Fault::at(id, "at: time conditional only"));
                }
                TaskKind::Time { .. } if fields.work_only() => {
                    return Err(Fault::at(id, TIME_ONLY));
                }
                _ => {}
            },
            Act::TaskPlace { id, before } => {
                let board = &self.open_task(id)?.board;
                self.check_before(id, before.as_deref(), board)?;
            }
            Act::TaskMove { id, board } => {
                self.open_board(board)?;
                if self.task(id)?.is_terminal() {
                    return Err(Fault::at(id, "task closed"));
                }
                if self.not_waiting.contains(id) {
                    return Err(Fault::at(id, "task not waiting"));
                }
            }
            Act::TaskClose { id, verdict } => {
                if self.open_task(id)?.is_time() && *verdict != Verdict::Done {
                    return Err(Fault::at(id, "time conditional: done only"));
                }
            }
            Act::TaskRemove { id } => {
                if self.task(id)?.verdict == Some(Verdict::Done) {
                    return Err(Fault::at(id, "task done"));
                }
            }
        }
        Ok(())
    }

    fn order_mut(&mut self, board: &str) -> Option<&mut Vec<Id>> {
        self.st.boards.get_mut(board).map(|b| &mut b.order)
    }

    fn drop_task(&mut self, id: &str) {
        if let Some(t) = self.st.tasks.remove(id) {
            if let Some(o) = self.order_mut(&t.board) {
                o.retain(|x| x != id);
            }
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
                self.st.boards.insert(id, Board { title, details, state, waits_for, order: Vec::new() });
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
            Act::BoardRemove { id } => {
                if self.st.boards.get(&id).is_some_and(|b| b.state == Phase::Finished) {
                    self.removed_finished.insert(id.clone());
                }
                let on: Vec<Id> = self.st.tasks.iter().filter(|(_, t)| t.board == id).map(|(t, _)| t.clone()).collect();
                for t in on {
                    self.drop_task(&t);
                }
                self.st.boards.remove(&id);
                self.removed.insert(id);
            }
            Act::TaskAdd { id: Some(id), board, title, waits_for, before, kind, .. } => {
                if let Some(o) = self.order_mut(&board) {
                    insert_before(o, &id, before.as_deref());
                }
                self.st.tasks.insert(id, Task { board, title, waits_for, verdict: None, kind });
            }
            Act::TaskSet { id, fields } => {
                let Some(t) = self.st.tasks.get_mut(&id) else { return };
                if let Some(v) = fields.title {
                    t.title = v;
                }
                if let Some(v) = fields.waits_for {
                    t.waits_for = v;
                }
                match &mut t.kind {
                    TaskKind::Work { details, acceptance, out_of_scope, preconditions, human } => {
                        for (slot, v) in [
                            (details, fields.details),
                            (acceptance, fields.acceptance),
                            (out_of_scope, fields.out_of_scope),
                            (preconditions, fields.preconditions),
                        ] {
                            if let Some(v) = v {
                                *slot = v;
                            }
                        }
                        if let Some(v) = fields.human {
                            *human = v;
                        }
                    }
                    TaskKind::Time { at } => {
                        if let Some(v) = fields.at {
                            *at = v;
                        }
                    }
                }
            }
            Act::TaskPlace { id, before } => {
                let Some(board) = self.st.tasks.get(&id).map(|t| t.board.clone()) else { return };
                if let Some(o) = self.order_mut(&board) {
                    o.retain(|x| *x != id);
                    insert_before(o, &id, before.as_deref());
                }
            }
            Act::TaskMove { id, board } => {
                let Some(from) = self.st.tasks.get(&id).map(|t| t.board.clone()) else { return };
                if from == board {
                    return;
                }
                if let Some(o) = self.order_mut(&from) {
                    o.retain(|x| *x != id);
                }
                if let Some(o) = self.order_mut(&board) {
                    o.push(id.clone());
                }
                if let Some(t) = self.st.tasks.get_mut(&id) {
                    t.board = board;
                }
            }
            Act::TaskClose { id, verdict } => {
                if let Some(t) = self.st.tasks.get_mut(&id) {
                    t.verdict = Some(verdict);
                }
            }
            Act::TaskRemove { id } => self.drop_task(&id),
            // an add without an id: `check` refused it
            Act::BoardAdd { id: None, .. } | Act::TaskAdd { id: None, .. } => {}
        }
    }

    /// The rules checked once, on the state after the last act.
    fn check_after(&mut self) -> Result<(), Fault> {
        let (st, removed, removed_finished) =
            (&mut self.st, &self.removed, &self.removed_finished);
        // a terminal task no longer waits: its links to removed or moved tasks go
        let task_board: BTreeMap<Id, Id> = st
            .tasks
            .iter()
            .map(|(id, t)| (id.clone(), t.board.clone()))
            .collect();
        for t in st.tasks.values_mut().filter(|t| t.is_terminal()) {
            let board = t.board.clone();
            t.waits_for.retain(|w| match task_board.get(w) {
                Some(b) => *b == board,
                None => !removed.contains(w),
            });
        }
        let board_ids: BTreeSet<Id> = st.boards.keys().cloned().collect();
        for b in st.boards.values_mut() {
            let finished = b.state == Phase::Finished;
            b.waits_for.retain(|w| {
                board_ids.contains(w)
                    || !(removed_finished.contains(w) || (finished && removed.contains(w)))
            });
        }
        for (id, t) in &st.tasks {
            for w in &t.waits_for {
                match st.tasks.get(w) {
                    None if removed.contains(w) => {
                        return Err(Fault::at(id, &format!("waits for removed {}", short_id(w))))
                    }
                    None => return Err(Fault::at(id, &format!("unknown task {}", short_id(w)))),
                    Some(x) if !t.is_terminal() && x.verdict == Some(Verdict::Discarded) => {
                        return Err(Fault::at(id, &format!("waits for discarded {}", short_id(w))))
                    }
                    Some(x) if x.board != t.board => {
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
        let task_links: BTreeMap<&str, &[Id]> = st
            .tasks
            .iter()
            .map(|(id, t)| (id.as_str(), t.waits_for.as_slice()))
            .collect();
        if let Some(id) = find_cycle(&task_links) {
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
        for (tid, t) in self.st.tasks.iter().filter(|(_, t)| !t.is_terminal()) {
            ix.entry(t.board.clone()).or_insert_with(|| tid.clone());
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
            let kind = TaskKind::Time { at: NaiveDateTime::MIN };
            let add = Act::TaskAdd { id: Some(fresh.clone()), rf: None, board: id.clone(), title: String::new(), waits_for: Vec::new(), before: None, kind };
            offer(id, "task_add", add);
        }
        for id in self.st.tasks.keys() {
            offer(id, "set", Act::TaskSet { id: id.clone(), fields: TaskFields::default() });
            offer(id, "place", Act::TaskPlace { id: id.clone(), before: None });
            offer(id, "remove", Act::TaskRemove { id: id.clone() });
            for v in [Verdict::Done, Verdict::Discarded] {
                offer(id, v.as_str(), Act::TaskClose { id: id.clone(), verdict: v });
            }
        }
        // a move checks the task, then the target board: each once
        let movable: Vec<(&Id, &Task)> = self
            .st
            .tasks
            .iter()
            .filter(|(id, t)| self.check(&Act::TaskMove { id: (*id).clone(), board: t.board.clone() }).is_ok())
            .collect();
        if let Some((rep, _)) = movable.first() {
            let targets: Vec<&Id> = self
                .st
                .boards
                .keys()
                .filter(|b| self.check(&Act::TaskMove { id: (*rep).clone(), board: (*b).clone() }).is_ok())
                .collect();
            for (id, t) in &movable {
                let to: Vec<Id> = targets.iter().filter(|b| ***b != t.board).map(|b| (*b).clone()).collect();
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
                .tasks
                .into_iter()
                .filter(|(_, d)| d.status != TaskStatus::Waiting)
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

/// Fold one applied payload onto `st`. A `task_ops` package either applies
/// whole or is void; anything else, an applied `board_ops` or
/// `kanban_ops` entry included, is skipped.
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
/// a whole leaves (blockers, links) is the dry run's void.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offers {
    /// Per element: `set`, `remove`, and on a task `place`, `done`,
    /// `discarded`; on a board `task_add` and its next states by name.
    #[serde(default)]
    pub acts: BTreeMap<Id, Vec<String>>,
    /// Per task that may move: the other boards it may move to.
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

/// The time conditionals a canonical package closes, each with the `at`
/// it is judged on (the clock gate): the `at` its close meets after the
/// package's earlier acts, for a task that existed before the package no
/// earlier than its ratified `at` - a package cannot pull `at` in and close.
/// Acts after a fault are not read; a payload that does not parse closes none.
#[must_use]
pub fn wait_closes(st: &BoardsState, payload: &Value) -> Vec<(Id, NaiveDateTime)> {
    let at_of = |s: &BoardsState, id: &str| s.tasks.get(id).and_then(Task::at);
    let Ok(p) = parse_package(payload, Door::Canonical) else {
        return Vec::new();
    };
    let mut w = Work::new(st);
    let mut out = Vec::new();
    for act in p.acts {
        if let Act::TaskClose { id, .. } = &act {
            if let Some(met) = at_of(&w.st, id) {
                let ratified = at_of(st, id).unwrap_or(met);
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
