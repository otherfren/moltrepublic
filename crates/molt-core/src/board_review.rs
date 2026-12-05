//! What a voter sees of a pending `board_ops` package (`docs_archive/robo_scrum/robo_scrum_plan.md`
//! §4.6): one line per act and the advisory lines against the current
//! board. Display only, never consensus input.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::board_fold::{board_precheck, short_id, BoardsState};

/// The head of a would-void advisory; the GUI keys on it.
pub const WOULD_VOID_PREFIX: &str = "would be void: ";

const OP: &str = "board_ops";
const TEXT_MAX: usize = 60;

fn is_board_ops(payload: &Value) -> bool {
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
        let stories = st.stories.iter().map(|(id, s)| (id.clone(), s.title.clone()));
        let tasks = st.tasks.iter().map(|(id, t)| (id.clone(), t.title.clone()));
        Titles(boards.chain(stories).chain(tasks).collect())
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
fn pairs(obj: Option<&Value>, skip: &[&str]) -> Vec<String> {
    obj.and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(k, _)| !skip.contains(&k.as_str()))
        .map(|(k, v)| match (k.as_str(), v) {
            ("tasks", Value::Array(a)) => format!("tasks {}", a.len()),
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

/// One line per act of a `board_ops` package: the element by short id
/// and title, and each field it sets with its value now; first the
/// proposal it replaces, if it names one. Empty for any other payload.
#[must_use]
pub fn render_acts(st: &BoardsState, payload: &Value) -> Vec<String> {
    if !is_board_ops(payload) {
        return Vec::new();
    }
    let mut titles = Titles::of(st);
    let acts = payload.get("acts").and_then(Value::as_array).into_iter().flatten();
    let mut out: Vec<String> = replaces_line(payload).into_iter().collect();
    for a in acts {
        let id = a.get("id").and_then(Value::as_str).unwrap_or("");
        let field = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
        let fields = a.get("fields");
        let set = |kind: &str, titles: &Titles| line(format!("set {kind} {}", titles.label(id)), &pairs(fields, &[]));
        let new = ["act", "id", "ref", "title", "board", "story"];
        let text = match a.get("act").and_then(Value::as_str).unwrap_or("") {
            "board_add" => {
                titles.note(Some(id), a.get("title"));
                line(format!("add board {}", titles.label(id)), &pairs(Some(a), &new))
            }
            "story_add" | "wait_add" => {
                titles.note(Some(id), a.get("title"));
                for t in a.get("tasks").and_then(Value::as_array).into_iter().flatten() {
                    titles.note(t.get("id").and_then(Value::as_str), t.get("title"));
                }
                let kind = if field("act") == "wait_add" { "wait" } else { "story" };
                let head = format!("add {kind} {} on {}", titles.label(id), titles.label(field("board")));
                line(head, &pairs(Some(a), &new))
            }
            "task_add" => {
                titles.note(Some(id), a.get("title"));
                let head = format!("add task {} on {}", titles.label(id), titles.label(field("story")));
                line(head, &pairs(Some(a), &new))
            }
            "board_set" => set("board", &titles),
            "story_set" => set("story", &titles),
            "task_set" => set("task", &titles),
            "story_move" => line(
                format!("move story {}", titles.label(id)),
                &[format!("board {}", titles.label(field("board")))],
            ),
            "story_close" => format!("close story {}: {}", titles.label(id), field("verdict")),
            "task_remove" => format!("remove task {}", titles.label(id)),
            "story_remove" => format!("remove story {}", titles.label(id)),
            "board_remove" => format!("remove board {}", titles.label(id)),
            other => format!("{other} {}", short_id(id)),
        };
        if matches!(field("act"), "board_set" | "story_set" | "task_set") {
            titles.note(Some(id), fields.and_then(|f| f.get("title")));
        }
        out.push(text);
    }
    out
}

/// `replaces #<id>` of a `board_ops` package that names an earlier version
/// by its proposal number; any other value renders nothing.
#[must_use]
pub fn replaces_line(payload: &Value) -> Option<String> {
    if !is_board_ops(payload) {
        return None;
    }
    // the wire takes any one line; only a proposal number is shown
    let r: u64 = payload.get("replaces").and_then(Value::as_str)?.parse().ok()?;
    Some(format!("replaces #{r}"))
}

/// The advisory lines on a pending `board_ops` package against the
/// current board: `would be void: <reason>` while it would. Empty for any
/// other payload.
#[must_use]
pub fn advisories(st: &BoardsState, payload: &Value) -> Vec<String> {
    if !is_board_ops(payload) {
        return Vec::new();
    }
    match board_precheck(st, payload, &BTreeSet::new()) {
        Ok(()) => Vec::new(),
        Err(f) => vec![format!("{WOULD_VOID_PREFIX}{}", f.reason.0)],
    }
}

#[cfg(test)]
mod tests;
