//! What a voter sees of a pending `task_ops` package (`docs_archive/robo_scrum/board_graph.md`
//! §3.1): one line per act and the advisory lines against the current
//! board. Display only, never consensus input.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::board_fold::{board_precheck, short_id, BoardsState, OP};

/// The head of a would-void advisory; the GUI keys on it.
pub const WOULD_VOID_PREFIX: &str = "would be void: ";

const TEXT_MAX: usize = 60;

fn is_task_ops(payload: &Value) -> bool {
    payload.get("op").and_then(Value::as_str) == Some(OP)
}

fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => {
            let first = s.lines().next().unwrap_or("");
            if first.chars().count() > TEXT_MAX || s.contains('\n') {
                format!("{}...", first.chars().take(TEXT_MAX).collect::<String>())
            } else {
                first.to_string()
            }
        }
        Value::Array(a) if a.is_empty() => "none".to_string(),
        Value::Array(a) => a
            .iter()
            .map(|x| x.as_str().map_or_else(|| x.to_string(), short_id))
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

/// Element titles as the package goes: the state's, then its own adds and renames.
struct Titles(BTreeMap<String, String>);

impl Titles {
    fn of(st: &BoardsState) -> Titles {
        let boards = st.boards.iter().map(|(id, b)| (id.clone(), b.title.clone()));
        let tasks = st.tasks.iter().map(|(id, t)| (id.clone(), t.title.clone()));
        Titles(boards.chain(tasks).collect())
    }

    fn label(&self, id: &str) -> String {
        match self.0.get(id).filter(|t| !t.is_empty()) {
            Some(t) => format!("{} {t}", short_id(id)),
            None => short_id(id),
        }
    }

    fn note(&mut self, id: Option<&str>, title: Option<&Value>) {
        if let (Some(id), Some(t)) = (id, title.and_then(Value::as_str)) {
            self.0.insert(id.to_string(), t.to_string());
        }
    }
}

/// `key value` pairs of an object, in its (canonical, sorted) order.
fn pairs(obj: Option<&Value>, skip: &[&str], titles: &Titles) -> Vec<String> {
    obj.and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(k, _)| !skip.contains(&k.as_str()))
        .map(|(k, v)| match (k.as_str(), v.as_str()) {
            ("before", Some(id)) => format!("before {}", titles.label(id)),
            _ => format!("{k} {}", shown(v)),
        })
        .collect()
}

fn line(head: String, fields: &[String]) -> String {
    if fields.is_empty() {
        head
    } else {
        format!("{head}: {}", fields.join(", "))
    }
}

/// One line per act of a `task_ops` package: the element by short id
/// and title, and each field it sets with its value now; first the
/// proposal it replaces, if it names one. Empty for any other payload.
#[must_use]
pub fn render_acts(st: &BoardsState, payload: &Value) -> Vec<String> {
    if !is_task_ops(payload) {
        return Vec::new();
    }
    let mut titles = Titles::of(st);
    let acts = payload.get("acts").and_then(Value::as_array).into_iter().flatten();
    let mut out: Vec<String> = replaces_line(payload).into_iter().collect();
    for a in acts {
        let id = a.get("id").and_then(Value::as_str).unwrap_or("");
        let field = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
        let fields = a.get("fields");
        let set = |kind: &str, titles: &Titles| {
            line(format!("set {kind} {}", titles.label(id)), &pairs(fields, &[], titles))
        };
        let new = ["act", "id", "ref", "title", "board"];
        let text = match field("act") {
            "board_add" => {
                titles.note(Some(id), a.get("title"));
                line(format!("add board {}", titles.label(id)), &pairs(Some(a), &new, &titles))
            }
            "task_add" => {
                titles.note(Some(id), a.get("title"));
                let kind = if a.get("at").is_some() { "conditional" } else { "task" };
                let head = format!("add {kind} {} on {}", titles.label(id), titles.label(field("board")));
                line(head, &pairs(Some(a), &new, &titles))
            }
            "board_set" => set("board", &titles),
            "task_set" => set("task", &titles),
            "task_place" => {
                let to = match a.get("before").and_then(Value::as_str) {
                    Some(b) => format!("before {}", titles.label(b)),
                    None => "last".to_string(),
                };
                format!("place task {}: {to}", titles.label(id))
            }
            "task_move" => line(
                format!("move task {}", titles.label(id)),
                &[format!("board {}", titles.label(field("board")))],
            ),
            "task_close" => format!("close task {}: {}", titles.label(id), field("verdict")),
            "task_remove" => format!("remove task {}", titles.label(id)),
            "board_remove" => format!("remove board {}", titles.label(id)),
            other => format!("{other} {}", short_id(id)),
        };
        if matches!(field("act"), "board_set" | "task_set") {
            titles.note(Some(id), fields.and_then(|f| f.get("title")));
        }
        out.push(text);
    }
    out
}

/// `replaces #<id>` of a `task_ops` package that names an earlier version
/// by its proposal number; any other value renders nothing.
#[must_use]
pub fn replaces_line(payload: &Value) -> Option<String> {
    if !is_task_ops(payload) {
        return None;
    }
    // the wire takes any one line; only a proposal number is shown
    let r: u64 = payload.get("replaces").and_then(Value::as_str)?.parse().ok()?;
    Some(format!("replaces #{r}"))
}

/// The advisory lines on a pending `task_ops` package against the
/// current board: `would be void: <reason>` while it would. Empty for any
/// other payload.
#[must_use]
pub fn advisories(st: &BoardsState, payload: &Value) -> Vec<String> {
    if !is_task_ops(payload) {
        return Vec::new();
    }
    match board_precheck(st, payload, &BTreeSet::new()) {
        Ok(()) => Vec::new(),
        Err(f) => vec![format!("{WOULD_VOID_PREFIX}{}", f.reason.0)],
    }
}

#[cfg(test)]
mod tests;
