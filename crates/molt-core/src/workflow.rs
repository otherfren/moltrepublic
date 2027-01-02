//! Robo-Scrum. Only accepted proposals enter the projection.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap as Map, BTreeSet as Set};

type Result<T> = std::result::Result<T, String>;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameter {
    name: String,
    kind: String,
    description: String,
    #[serde(default)]
    choices: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    key: String,
    title: String,
    after: Vec<String>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    criteria: String,
    #[serde(default)]
    human: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Design {
    title: String,
    #[serde(default)]
    goal: String,
    tasks: Vec<Task>,
    end: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    // Only v0.2.7 decisions in the signed log can carry inputs.
    #[serde(default, skip_serializing)]
    parameters: Vec<Parameter>,
}
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}
fn render(text: &str, values: &Map<String, String>) -> Result<String> {
    if values.is_empty() {
        return Ok(text.to_owned());
    }
    let mut out = String::new();
    let mut pieces = text.split("{{");
    out.push_str(pieces.next().unwrap_or_default());
    if out.contains("}}") {
        return Err("unexpected }}".into());
    }
    for p in pieces {
        let (name, tail) = p.split_once("}}").ok_or("unclosed placeholder")?;
        if tail.contains("}}") {
            return Err("unexpected }}".into());
        }
        out.push_str(
            values
                .get(name)
                .ok_or_else(|| format!("unknown placeholder {name}"))?,
        );
        out.push_str(tail);
        if out.len() > 65536 {
            return Err("resolved text too long".into());
        }
    }
    Ok(out)
}
impl Design {
    fn resolve(&self, input: Option<&Value>) -> Result<Self> {
        let mut d = self.clone();
        let mut values = Map::new();
        for p in &self.parameters {
            if !identifier(&p.name)
                || values.contains_key(&p.name)
                || !matches!(
                    p.kind.as_str(),
                    "text" | "number" | "choice" | "member" | "wiki" | "file"
                )
                || (p.kind == "choice"
                    && (p.choices.is_empty() || p.choices.iter().any(|c| c.trim().is_empty())))
            {
                return Err(format!("invalid parameter {}", p.name));
            }
            let val = if let Some(v) = input {
                let value = &v[&p.name];
                let s = match value {
                    Value::String(s) => s.clone(),
                    Value::Number(n) if p.kind == "number" => n.to_string(),
                    _ => String::new(),
                };
                if s.trim().is_empty()
                    || (p.kind == "number" && !s.parse::<f64>().is_ok_and(f64::is_finite))
                    || (p.kind == "choice" && !p.choices.contains(&s))
                {
                    return Err(format!("invalid or missing {}", p.name));
                }
                s
            } else {
                format!("{{{{{}}}}}", p.name)
            };
            values.insert(p.name.clone(), val);
        }
        if input.is_some_and(|v| v.as_object().map(|m| m.len()) != Some(values.len())) {
            return Err("unexpected parameters".into());
        }
        if d.title.trim().is_empty() || d.tasks.is_empty() || d.end.is_empty() {
            return Err("title, tasks and end required".into());
        }
        d.title = render(&d.title, &values)?;
        d.goal = render(&d.goal, &values)?;
        let mut keys = Set::new();
        for t in &mut d.tasks {
            if !identifier(&t.key)
                || matches!(t.key.as_str(), "start" | "end")
                || !keys.insert(t.key.clone())
                || t.title.trim().is_empty()
                || t.after.is_empty()
                || t.after.iter().collect::<Set<_>>().len() != t.after.len()
            {
                return Err(format!("invalid task {}", t.key));
            }
            t.title = render(&t.title, &values)?;
            t.description = render(&t.description, &values)?;
            t.criteria = render(&t.criteria, &values)?;
        }
        // Acyclic, nonempty predecessor lists terminate at Start. Requiring
        // every task to feed a successor (or End) covers the other direction.
        let links = d
            .tasks
            .iter()
            .map(|t| (t.key.as_str(), t.after.as_slice()))
            .collect();
        if let Some(key) = crate::board_fold::find_cycle(&links) {
            return Err(format!("cycle at {key}"));
        }
        let mut used: Set<_> = d.end.iter().cloned().collect();
        if !used.is_subset(&keys) || used.len() != d.end.len() {
            return Err("invalid end connections".into());
        }
        used.extend(d.tasks.iter().flat_map(|t| t.after.iter().cloned()));
        keys.insert("start".to_string());
        if used != keys {
            return Err("missing path from Start to End".into());
        }
        Ok(d)
    }
}

#[derive(Clone, Debug)]
struct Run {
    id: u64,
    source: u64,
    design: Design,
    created: u64,
    start: Option<u64>,
    target: Option<u64>,
    gate: u64,
    done: Map<String, Value>,
    closure: Option<Value>,
    order: Vec<String>,
}
impl Run {
    fn active(&self, now: u64) -> bool {
        now >= self.gate
    }
    fn ready(&self, t: &Task, now: u64) -> bool {
        self.active(now)
            && t.after
                .iter()
                .all(|k| k == "start" || self.done.contains_key(k))
    }
    fn task_id(&self, index: usize) -> String {
        format!("{:016x}{index:016x}", self.id)
    }
    fn project(&self, now: u64, rank: usize) -> Value {
        let at = self
            .closure
            .as_ref()
            .and_then(|c| c["at"].as_u64())
            .unwrap_or(now);
        let state = self.closure.as_ref().map_or_else(
            || if self.active(at) { "active" } else { "waiting" },
            |c| c["result"].as_str().unwrap_or_default(),
        );
        let mut tasks = Vec::new();
        for (i, key) in self.order.iter().enumerate() {
            if let Some((idx, t)) = self
                .design
                .tasks
                .iter()
                .enumerate()
                .find(|(_, t)| &t.key == key)
            {
                let mut task = json!(t);
                task["id"] = json!(self.task_id(idx));
                task["rank"] = json!(i + 1);
                task["completion"] = json!(self.done.get(key));
                task["status"] = json!(if self.done.contains_key(key) {
                    "done"
                } else if self.ready(t, at) {
                    "in_progress"
                } else {
                    "blocked"
                });
                tasks.push(task);
            }
        }
        json!({
            "id":self.id, "source":self.source, "rank":rank, "title":self.design.title,
            "goal":self.design.goal, "end":self.design.end, "tags":self.design.tags,
            "tasks":tasks, "done":self.done.len(), "state":state, "closure":self.closure,
            "start":self.start, "target":self.target, "created":self.created,
            "expired":self.target.is_some_and(|x|at>x)
        })
    }
}

/// Replay state for the Quests surface. Source IDs refer to publication votes.
#[derive(Clone, Debug, Default)]
pub struct Pool {
    designs: Map<u64, Design>,
    current: Set<u64>,
    runs: Vec<Run>,
}
fn number(v: &Value, k: &str) -> Result<u64> {
    v[k].as_u64().ok_or_else(|| format!("missing integer {k}"))
}
fn schedule(v: &Value) -> Result<(Option<u64>, Option<u64>)> {
    let time = |k: &str| {
        if v[k].is_null() {
            Ok(None)
        } else {
            number(v, k).map(Some)
        }
    };
    let (s, t) = (time("start")?, time("target")?);
    if s.zip(t).is_some_and(|(a, b)| b < a) {
        return Err("target before start".into());
    }
    Ok((s, t))
}
impl Pool {
    /// Freeze the requested source and check the operation before proposing.
    pub fn prepare(&self, mut v: Value, now: u64) -> Result<Value> {
        if !v.is_object() {
            return Err("expected workflow action".into());
        }
        v["op"] = json!("workflow");
        v["submitted"] = json!(now);
        if v["action"] == "start" {
            let id = number(&v, "source")?;
            if !self.current.contains(&id) {
                return Err("template unavailable".into());
            }
            v["design"] = json!(self.designs.get(&id));
        }
        self.check_proposal(&v, now)?;
        Ok(v)
    }
    /// Validate new local and incoming proposals. Replay still accepts legacy schedule votes.
    pub fn check_proposal(&self, v: &Value, now: u64) -> Result<()> {
        if v["action"] == "schedule" {
            return Err("workflow times are fixed at launch".into());
        }
        if v.get("values").is_some() || v["design"].get("parameters").is_some() {
            return Err("workflow inputs are no longer supported".into());
        }
        self.clone().apply(v, 0, now)
    }

    /// Apply one approved operation in chain order. Failures leave state intact.
    pub fn apply(&mut self, v: &Value, id: u64, now: u64) -> Result<()> {
        let action = v["action"].as_str().ok_or("missing action")?;
        let keys: &[&str] = match action {
            "publish" => &["source", "design"],
            "remove" => &["source"],
            "start" => &["source", "design", "values", "start", "target"],
            "schedule" => &["run", "start", "target"],
            "rank" => &["run", "key", "rank"],
            "done" => &["run", "key", "comment", "evidence"],
            "close" => &["run", "result", "comment"],
            _ => return Err("unknown workflow action".into()),
        };
        for key in v.as_object().ok_or("invalid proposal")?.keys() {
            if !matches!(key.as_str(), "action" | "op" | "submitted" | "summary")
                && !keys.contains(&key.as_str())
            {
                return Err(format!("unexpected field {key}"));
            }
        }
        match action {
            "publish" | "remove" => {
                let source = if v["source"].is_null() && action == "publish" {
                    None
                } else {
                    Some(number(v, "source")?)
                };
                if source.is_some_and(|k| !self.current.contains(&k)) {
                    return Err("unknown template".into());
                }
                if action == "publish" {
                    let mut d: Design =
                        serde_json::from_value(v["design"].clone()).map_err(|e| e.to_string())?;
                    d.resolve(None)?;
                    if v["design"].get("parameters").is_none() {
                        let mut seen = Set::new();
                        for tag in &mut d.tags {
                            *tag = tag.trim().to_owned();
                        }
                        d.tags
                            .retain(|tag| !tag.is_empty() && seen.insert(tag.to_lowercase()));
                    }
                    self.designs.insert(id, d);
                    self.current.insert(id);
                }
                if let Some(k) = source {
                    self.current.remove(&k);
                }
            }
            "start" => {
                let source = number(v, "source")?;
                let d = self.designs.get(&source).ok_or("unknown source")?;
                let mut snapshot = json!(d);
                // v0.2.7 always signed a parameter list, even when empty.
                if v["values"].is_object() {
                    snapshot["parameters"] = json!(d.parameters);
                }
                if snapshot != v["design"] {
                    return Err("snapshot mismatch".into());
                }
                let design = if let Some(values) = v.get("values") {
                    d.resolve(Some(values))?
                } else {
                    let mut literal = d.clone();
                    literal.parameters.clear();
                    literal
                };
                let (start, target) = schedule(v)?;
                let order = design.tasks.iter().map(|t| t.key.clone()).collect();
                let pos = self.runs.iter().take_while(|r| r.closure.is_none()).count();
                self.runs.insert(
                    pos,
                    Run {
                        id,
                        source,
                        order,
                        design,
                        created: now,
                        gate: start.unwrap_or(0),
                        start,
                        target,
                        done: Map::new(),
                        closure: None,
                    },
                );
            }
            _ => {
                let rid = number(v, "run")?;
                let pos = self
                    .runs
                    .iter()
                    .position(|r| r.id == rid && r.closure.is_none())
                    .ok_or("unknown or closed run")?;
                let r = &mut self.runs[pos];
                match action {
                    "schedule" => {
                        let (s, t) = schedule(v)?;
                        if !r.active(now) {
                            r.gate = s.unwrap_or(0)
                        }
                        r.start = s;
                        r.target = t;
                    }
                    "done" => {
                        let key = v["key"].as_str().ok_or("task required")?;
                        let task = r
                            .design
                            .tasks
                            .iter()
                            .find(|t| t.key == key)
                            .ok_or("unknown task")?;
                        if r.done.contains_key(key) || !r.ready(task, now) {
                            return Err("task is not in progress".into());
                        }
                        r.done.insert(key.into(),json!({"proposal":id,"at":now,"comment":v["comment"],"evidence":v["evidence"]}));
                    }
                    "close" => {
                        if !matches!(v["result"].as_str(), Some("success" | "failed")) {
                            return Err("result must be success or failed".into());
                        }
                        if v["comment"].as_str().map_or(true, |s| s.trim().is_empty()) {
                            return Err("closing comment required".into());
                        }
                        let mut closed = self.runs.remove(pos);
                        closed.closure = Some(
                            json!({"proposal":id,"at":now,"result":v["result"],"comment":v["comment"]}),
                        );
                        self.runs.push(closed);
                    }
                    "rank" => {
                        let rank = usize::try_from(number(v, "rank")?)
                            .map_err(|e| e.to_string())?
                            .checked_sub(1)
                            .ok_or("rank starts at 1")?;
                        if let Some(key) = v["key"].as_str() {
                            let old = r
                                .order
                                .iter()
                                .position(|k| k == key)
                                .ok_or("unknown task")?;
                            if rank >= r.order.len() {
                                return Err("invalid task rank".into());
                            }
                            let item = r.order.remove(old);
                            r.order.insert(rank, item);
                        } else {
                            if self.runs.get(rank).map_or(true, |r| r.closure.is_some()) {
                                return Err("invalid run rank".into());
                            }
                            let item = self.runs.remove(pos);
                            self.runs.insert(rank, item);
                        }
                    }
                    _ => return Err("unknown workflow action".into()),
                }
            }
        }
        Ok(())
    }
    /// Resolve a task without materializing the full catalogue for every chat or mark.
    pub fn task(&self, id: &str, now: u64, cutoff: u64) -> Option<(&str, bool, &'static str)> {
        if !crate::board_marks::valid_task_id(id) {
            return None;
        }
        let (rid, idx) = id.split_at(16);
        let rid = u64::from_str_radix(rid, 16).ok()?;
        let r = self.runs.iter().find(|r| r.id == rid)?;
        let at = r.closure.as_ref().and_then(|c| c["at"].as_u64());
        if at.is_some_and(|at| at < cutoff) {
            return None;
        }
        let t = r.design.tasks.get(usize::from_str_radix(idx, 16).ok()?)?;
        let status = if r.done.contains_key(&t.key) {
            "done"
        } else if r.ready(t, at.unwrap_or(now)) {
            "in_progress"
        } else {
            "blocked"
        };
        Some((&t.title, r.closure.is_none(), status))
    }

    /// The one-second wake tick visits only live runs. It needs neither the
    /// template catalogue nor any archived board or resolved text.
    pub fn wake_edges(
        &self,
        now: u64,
        marks: &crate::board_marks::BoardMarks,
    ) -> Vec<(&'static str, String)> {
        let mut edges = Vec::new();
        for r in self.runs.iter().take_while(|r| r.closure.is_none()) {
            if r.active(now) {
                edges.push(("workflow_active", r.id.to_string()));
            }
            if let Some(target) = r.target.filter(|t| now > *t) {
                edges.push(("workflow_expired", format!("{}/{target}", r.id)));
            }
            if r.done.len() == r.design.tasks.len() {
                edges.push(("workflow_complete", r.id.to_string()));
                continue;
            }
            for (index, t) in r.design.tasks.iter().enumerate() {
                if r.done.contains_key(&t.key) {
                    continue;
                }
                let id = r.task_id(index);
                if r.ready(t, now) {
                    edges.push(("workflow_task", id.clone()));
                }
                for (member, mark) in crate::board_marks::visible(marks, &id) {
                    for (bit, reason) in [(2, "workflow_help"), (4, "workflow_problem")] {
                        if mark.bits() & bit != 0 {
                            edges.push((reason, format!("{id}/{member}")));
                        }
                    }
                }
            }
        }
        edges
    }

    /// Project at a supplied clock and retention cutoff.
    pub fn view(&self, now: u64, cutoff: u64) -> Value {
        let runs: Vec<_> = self
            .runs
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.closure
                    .as_ref()
                    .map_or(true, |c| c["at"].as_u64().unwrap_or_default() >= cutoff)
            })
            .map(|(i, r)| r.project(now, i + 1))
            .collect();
        let templates: Vec<_> = self
            .current
            .iter()
            .map(|id| {
                let group: Vec<_> = runs.iter().filter(|r| r["source"] == *id).collect();
                let count = |s: &str| group.iter().filter(|r| r["state"] == s).count();
                let (success, failed) = (count("success"), count("failed"));
                let rate = (success + failed > 0)
                    .then(|| (100 * success + (success + failed) / 2) / (success + failed));
                json!({
                    "id":id, "design":self.designs.get(id), "total":group.len(),
                    "live":group.len()-success-failed, "success":success, "failed":failed,
                    "expired":group.iter().filter(|r|r["expired"]==true).count(), "rate":rate
                })
            })
            .collect();
        json!({"templates":templates,"runs":runs})
    }
}
