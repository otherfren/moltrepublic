//! One local designer per workspace. The shared model only arrives via ReadState.
use crate::board::layout::{self, NodeId, TaskIn};
use crate::{AppWindow, Board, Flow, FlowField, FlowLine, FlowNode, FlowRow, Strings};
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
mod burndown;
mod inspector;
mod schedule;

#[derive(Default)]
struct List {
    query: String,
    filter: String,
    reverse: bool,
    page: usize,
    offset: f32,
}
#[derive(Default)]
struct State {
    workspace: String,
    de: bool,
    view: Value,
    drafts: Vec<Value>,
    loaded: bool,
    tab: usize,
    lists: [List; TABS.len()],
    compact: bool,
    items: Vec<Value>,
    filters: Vec<String>,
    mode: String,
    object: Value,
    node: String,
    inputs: Value,
    chart_run: String,
    calendar: Option<(String, chrono::NaiveDate)>,
}
thread_local! {static STATE:RefCell<State>=RefCell::default();}
fn rows<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}
fn strings(v: &[String]) -> ModelRc<SharedString> {
    rows(v.iter().map(Into::into).collect())
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn arr(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn date(v: &Value) -> String {
    v.as_i64()
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}
fn tone(v: &Value) -> i32 {
    match text(v) {
        "active" | "in_progress" => 1,
        "success" | "done" => 2,
        "failed" => 4,
        _ => 0,
    }
}
fn title(v: &Value) -> &str {
    if v["design"].is_object() {
        text(&v["design"]["title"])
    } else {
        text(&v["title"])
    }
}
fn source_name<'a>(pool: &'a [Value], id: &Value) -> &'a str {
    pool.iter()
        .find(|t| t["id"] == *id)
        .map(title)
        .unwrap_or_default()
}

fn searchable(v: &Value, query: &str) -> bool {
    match v {
        Value::Array(values) => values.iter().any(|v| searchable(v, query)),
        Value::Object(fields) => fields.values().any(|v| searchable(v, query)),
        Value::String(value) => value.to_lowercase().contains(query),
        _ => false,
    }
}

const TABS: [&str; 4] = ["live", "templates", "archive", "burndown"];
const BURNDOWN: usize = 3;
const PAGE: usize = 24;

pub(crate) fn adopt(ui: &AppWindow, workspace: &str, lang: i32, view: Value) {
    STATE.with_borrow_mut(|s| {
        let g = ui.global::<Flow>();
        if workspace != s.workspace {
            *s = State {
                workspace: workspace.into(),
                ..State::default()
            };
            g.set_busy(false);
            g.set_document("".into());
            g.set_confirm_discard(false);
            clear_required(&g);
            g.set_since("".into());
            g.set_until("".into());
            g.set_message("".into());
        }
        g.set_offered(view.is_object());
        if s.view == view && s.de == (lang == 1) {
            return;
        }
        let language_changed = s.de != (lang == 1);
        let references_changed = s.mode == "start"
            && (s.view["files"] != view["files"] || s.view["members"] != view["members"]);
        s.view = view;
        s.de = lang == 1;
        g.set_de(s.de);
        let runs = arr(&s.view["runs"]);
        let live = runs.iter().filter(|r| r["closure"].is_null()).count();
        g.set_live_count(live as i32);
        let pool = arr(&s.view["templates"]);
        g.set_tabs(strings(&[
            format!("Live  {live}"),
            format!("{}  {}", s.l("Templates", "Vorlagen"), pool.len()),
            format!("{}  {}", s.l("Archive", "Archiv"), runs.len() - live),
            "Burndown".into(),
        ]));
        if s.mode == "run" || s.mode == "template" {
            let group = if s.mode == "run" { "runs" } else { "templates" };
            if let Some(new) = arr(&s.view[group])
                .iter()
                .find(|r| r["id"] == s.object["id"])
            {
                if new == &s.object && !language_changed {
                    return;
                }
                s.object = new.clone();
            } else {
                s.mode.clear();
            }
        }
        if references_changed
            || language_changed
            || s.mode.is_empty()
            || s.mode == "run"
            || s.mode == "template"
        {
            s.render(&g);
        }
    });
}
pub(crate) fn stored(workspace: &str) -> Option<String> {
    STATE.with_borrow(|s| {
        (s.workspace == workspace && s.loaded && !s.drafts.is_empty())
            .then(|| json!({"workflow_drafts":s.drafts}).to_string())
    })
}
pub(super) fn restore(ui: &AppWindow, workspace: &str, stored: &str) {
    STATE.with_borrow_mut(|s| {
        if s.workspace != workspace || s.loaded {
            return;
        }
        let data: Value = serde_json::from_str(stored).unwrap_or_default();
        s.drafts = arr(&data["workflow_drafts"]).to_vec();
        s.loaded = true;
        if s.mode.is_empty() {
            s.render(&ui.global::<Flow>());
        }
    });
}
fn clear_required(g: &Flow<'_>) {
    g.set_missing_title(false);
    g.set_missing_goal(false);
    g.set_missing_tasks(false);
    g.set_missing_comment(false);
    g.set_flash(0);
}

impl State {
    fn l<'a>(&self, en: &'a str, de: &'a str) -> &'a str {
        if self.de {
            de
        } else {
            en
        }
    }
    fn design(&self) -> &Value {
        if self.object["design"].is_object() {
            &self.object["design"]
        } else {
            &self.object
        }
    }
    fn save(&mut self, ui: &AppWindow) {
        if self.mode != "draft" {
            return;
        }
        if let Some(d) = self
            .drafts
            .iter_mut()
            .find(|d| d["draft"] == self.object["draft"])
        {
            *d = self.object.clone();
        }
        self.persist_drafts(ui);
    }
    fn persist_drafts(&self, ui: &AppWindow) {
        let stored = if self.drafts.is_empty() {
            String::new()
        } else {
            json!({"workflow_drafts": self.drafts}).to_string()
        };
        ui.global::<Board>().invoke_draft_save(stored.into());
    }
    fn heading(&self) -> &str {
        let t = title(&self.object).trim();
        if t.is_empty() {
            self.l("Untitled template", "Neue Vorlage")
        } else {
            t
        }
    }

    fn render(&mut self, g: &Flow<'_>) {
        g.set_tab(TABS[self.tab].into());
        g.set_detail(!self.mode.is_empty());
        g.set_editing(self.mode == "draft");
        g.set_live_run(self.mode == "run" && self.object["closure"].is_null());
        // Navigation keeps the selected workflow and task. Only its own
        // discussion can offer a return to that inspector.
        let discussion = arr(&self.object["tasks"])
            .iter()
            .find(|t| self.mode == "run" && t["key"] == self.node)
            .and_then(|t| t["chat"].as_str())
            .map(|name| format!("topic:{name}"))
            .unwrap_or_default();
        g.set_task_channel(discussion.into());
        if self.mode.is_empty() {
            g.set_document("".into());
            self.catalogue(g);
            return;
        }
        g.set_title(self.heading().into());
        g.set_subtitle(
            match self.mode.as_str() {
                "draft" => self.l(
                    "Local draft · Changes saved on this device",
                    "Lokaler Entwurf · Änderungen nur auf diesem Gerät",
                ),
                "start" => self.l("Start a workflow", "Workflow starten"),
                "template" => self.l("Template", "Vorlage"),
                _ => text(&self.object["goal"]),
            }
            .into(),
        );
        g.set_primary(
            match self.mode.as_str() {
                "draft" => self.l("Propose template", "Vorlage vorschlagen"),
                "template" => self.l("Start workflow", "Workflow starten"),
                "start" => self.l("Propose start", "Start vorschlagen"),
                _ => "",
            }
            .into(),
        );
        self.graph(g);
        self.inspector(g);
    }
    fn catalogue(&mut self, g: &Flow<'_>) {
        g.set_title("Robo-Scrum".into());
        g.set_subtitle("".into());
        g.set_primary(
            match self.tab {
                0 => self.l("Start workflow", "Workflow starten"),
                1 => self.l("+ New template", "+ Neue Vorlage"),
                _ => "",
            }
            .into(),
        );
        if self.tab == BURNDOWN {
            self.items.clear();
            g.set_pages("".into());
            g.set_rows(rows(Vec::new()));
            self.burndown(g);
            return;
        }
        let runs = arr(&self.view["runs"]);
        let pool = arr(&self.view["templates"]);
        let drafts = "drafts";
        let mut filters = vec![self.l("All", "Alle").into()];
        match self.tab {
            1 => {
                filters.push(drafts.into());
                let mut tags: Vec<_> = pool
                    .iter()
                    .flat_map(|t| arr(&t["design"]["tags"]))
                    .map(|t| format!("#{}", text(t)))
                    .collect();
                tags.sort();
                tags.dedup();
                filters.extend(tags);
            }
            0 => filters.extend(["ACTIVE", "WAITING", "EXPIRED", "PROBLEM"].map(String::from)),
            _ => filters.extend(["SUCCESS", "FAILED", "EXPIRED"].map(String::from)),
        }
        if self.tab != 1 {
            let mut sources: Vec<_> = runs
                .iter()
                .filter(|r| r["closure"].is_null() == (self.tab == 0))
                .map(|r| format!("#{}", r["source"]))
                .collect();
            sources.sort();
            sources.dedup();
            filters.extend(sources);
        }
        let labels = filters
            .iter()
            .map(|key| {
                if key == drafts {
                    return self.l("Local drafts", "Lokale Entwürfe").to_owned();
                }
                if self.tab != 1 {
                    if let Some(id) = key.strip_prefix('#').and_then(|s| s.parse::<u64>().ok()) {
                        let name = source_name(pool, &json!(id));
                        if !name.is_empty() {
                            return format!("{name} · {key}");
                        }
                    }
                }
                key.clone()
            })
            .collect::<Vec<_>>();
        self.filters = filters;
        let l = &mut self.lists[self.tab];
        if !self.filters.contains(&l.filter) {
            l.filter.clear();
        }
        g.set_filters(strings(&labels));
        g.set_filter(
            self.filters
                .iter()
                .position(|f| f == &l.filter)
                .unwrap_or_default() as i32,
        );
        if g.get_query().as_str() != l.query {
            g.set_query(l.query.clone().into());
        }
        g.set_reversed(l.reverse ^ (self.tab == 2));
        let since = g.get_since();
        let until = g.get_until();
        let q = l.query.to_lowercase();
        let data = match self.tab {
            1 if l.filter == drafts => &self.drafts[..],
            1 => pool,
            _ => runs,
        };
        let mut items: Vec<_> = data
            .iter()
            .filter(|v| {
                if self.tab == 2 {
                    let closed = date(&v["closure"]["at"]);
                    let day = closed.get(..10).unwrap_or_default();
                    if day < since.as_str() || (!until.is_empty() && day > until.as_str()) {
                        return false;
                    }
                }
                let problem = has_problem(v);
                let matches = if self.tab == 1 {
                    l.filter.is_empty()
                        || l.filter == drafts
                        || arr(&v["design"]["tags"])
                            .iter()
                            .any(|t| format!("#{}", text(t)) == l.filter)
                } else {
                    v["closure"].is_null() == (self.tab == 0)
                        && (l.filter.is_empty()
                            || text(&v["state"]).eq_ignore_ascii_case(&l.filter)
                            || l.filter == "EXPIRED" && v["expired"] == true
                            || l.filter == "PROBLEM" && problem
                            || l.filter == format!("#{}", v["source"]))
                };
                matches
                    && (q.is_empty()
                        || searchable(v, &q)
                        || source_name(pool, &v["source"]).to_lowercase().contains(&q)
                        || date(&v["closure"]["at"]).contains(&q))
            })
            .cloned()
            .collect();
        if self.tab == 1 {
            items.sort_by_key(|r| title(r).to_lowercase())
        }
        if self.tab == 2 {
            items.sort_by_key(|r| std::cmp::Reverse(r["closure"]["at"].as_u64()))
        }
        if l.reverse {
            items.reverse()
        }
        let pages = items.len().div_ceil(PAGE);
        let page = l.page.min(pages.saturating_sub(1));
        l.page = page;
        self.items = items.into_iter().skip(page * PAGE).take(PAGE).collect();
        g.set_pages(
            if pages > 1 {
                format!("{} / {pages}", page + 1)
            } else {
                String::new()
            }
            .into(),
        );
        g.set_empty(
            if !q.is_empty() || !l.filter.is_empty() {
                self.l("No matches", "Keine Treffer")
            } else {
                match self.tab {
                    0 => self.l("No live workflows", "Keine laufenden Workflows"),
                    1 => self.l("Create your first template", "Erste Vorlage erstellen"),
                    _ => self.l("No completed workflows", "Keine abgeschlossenen Workflows"),
                }
            }
            .into(),
        );
        g.set_grid(self.tab == 1 && !self.compact);
        g.set_rows(rows(self.items.iter().map(|v| self.row(v)).collect()));
        g.set_offset(self.lists[self.tab].offset);
    }
    fn row(&self, v: &Value) -> FlowRow {
        let mut row = FlowRow {
            title: if title(v).trim().is_empty() {
                self.l("Untitled template", "Neue Vorlage")
            } else {
                title(v)
            }
            .into(),
            ..Default::default()
        };
        if self.tab == 1 {
            let d = &v["design"];
            let tasks = arr(&d["tasks"]).len();
            let params = arr(&d["parameters"]).len();
            row.meta = format!(
                "{} {} · {} {} · {}×",
                tasks,
                if tasks == 1 { "Task" } else { "Tasks" },
                params,
                if params == 1 {
                    self.l("input", "Eingabe")
                } else {
                    self.l("inputs", "Eingaben")
                },
                v["total"].as_u64().unwrap_or_default()
            )
            .into();
            let tags = arr(&d["tags"])
                .iter()
                .map(|t| format!("#{}", text(t)))
                .collect::<Vec<_>>()
                .join(" ");
            row.detail = [text(&d["goal"]), &tags]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("   ")
                .into();
            row.draft = v["draft"].is_number();
            row.badge = if row.draft {
                self.l("Local draft", "Lokaler Entwurf").into()
            } else {
                v["rate"]
                    .as_f64()
                    .map(|n| format!("{n:.0}% {}", self.l("success", "Erfolg")))
                    .unwrap_or_else(|| "—".into())
                    .into()
            };
            row.tone = if v["rate"].is_number() { 2 } else { 1 };
        } else {
            let n = arr(&v["tasks"]).len();
            let done = v["done"].as_u64().unwrap_or_default();
            row.progress = done as f32 / n.max(1) as f32;
            let mut status = text(&v["state"]).to_uppercase();
            row.tone = tone(&v["state"]);
            if v["expired"] == true {
                status.push_str(" · EXPIRED");
                row.tone = 3;
            }
            if has_problem(v) {
                status.push_str(" · PROBLEM");
                row.tone = 4;
            }
            row.badge = status.into();
            let source = source_name(arr(&self.view["templates"]), &v["source"]);
            let when = if self.tab == 2 {
                &v["closure"]["at"]
            } else if v["start"].is_number() {
                &v["start"]
            } else {
                &v["created"]
            };
            row.meta = [source.to_owned(), date(when)]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("   ·   ")
                .into();
            row.detail = format!("{done} / {n} Tasks").into();
            if self.tab == 0 {
                row.key = v["id"].to_string().into();
                row.rank = v["rank"].as_u64().unwrap_or_default() as i32;
            } else {
                row.meta = date(when).into();
                let elapsed = when
                    .as_u64()
                    .unwrap_or_default()
                    .saturating_sub(v["created"].as_u64().unwrap_or_default());
                row.detail = format!(
                    "{done} / {n} Tasks   ·   {}h {:02}m",
                    elapsed / 3600,
                    elapsed % 3600 / 60
                )
                .into();
            }
        }
        row
    }
}
fn has_problem(r: &Value) -> bool {
    arr(&r["tasks"])
        .iter()
        .flat_map(|t| arr(&t["marks"]))
        .any(|m| m["problem"] == true)
}

impl State {
    fn draft(&mut self, copy: bool, overwrite: bool) {
        let id = self
            .drafts
            .iter()
            .filter_map(|d| d["draft"].as_u64())
            .max()
            .unwrap_or_default()
            + 1;
        let design = if copy {
            self.object["design"].clone()
        } else {
            json!({"title":"","goal":"","tasks":[],"end":[],"parameters":[],"tags":[]})
        };
        let source = if overwrite {
            self.object["id"].clone()
        } else {
            Value::Null
        };
        self.object = json!({"draft":id,"design":design,"source":source});
        self.drafts.push(self.object.clone());
        self.mode = "draft".into();
        self.node = "start".into();
        self.tab = 1;
        self.lists[1] = List {
            filter: "drafts".into(),
            ..List::default()
        };
    }
    fn edit(&mut self, ui: &AppWindow, key: &str, v: &str) {
        let split = || {
            json!(v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>())
        };
        if self.mode != "draft" {
            if key == "comment" && !v.trim().is_empty() {
                let g = ui.global::<Flow>();
                if g.get_missing_comment() {
                    clear_required(&g);
                    g.set_message("".into());
                }
            }
            if let Some(k) = key.strip_prefix("value:") {
                self.inputs["values"][k] = json!(v)
            } else {
                self.inputs[key] = json!(v)
            }
            return;
        }
        let d = &mut self.object["design"];
        if let Some(k) = key.strip_prefix("param:") {
            if let Some((i, prop)) = k.split_once(':') {
                if let Ok(i) = i.parse::<usize>() {
                    d["parameters"][i][prop] = if prop == "choices" { split() } else { json!(v) };
                    if prop == "kind" {
                        self.inspector(&ui.global::<Flow>());
                    }
                }
            }
        } else if key == "tags" {
            d[key] = split()
        } else if let Some(t) = d["tasks"]
            .as_array_mut()
            .and_then(|ts| ts.iter_mut().find(|t| t["key"] == self.node))
        {
            t[key] = json!(v)
        } else {
            d[key] = json!(v)
        }
        self.save(ui);
        let g = ui.global::<Flow>();
        if g.get_incomplete() && matches!(key, "title" | "goal") {
            self.check_required(&g);
        }
        if key == "title" {
            self.graph(&g);
            g.set_title(self.heading().into());
        }
    }

    /// Keep a failed publication attempt up to date without rebuilding the
    /// field model while the user is typing (the editor owns the caret).
    fn check_required(&self, g: &Flow<'_>) -> bool {
        let d = self.design();
        let title = text(&d["title"]).trim().is_empty();
        let goal = text(&d["goal"]).trim().is_empty();
        let tasks = arr(&d["tasks"]).is_empty();
        g.set_missing_title(title);
        g.set_missing_goal(goal);
        g.set_missing_tasks(tasks);
        let mut message = match (title, goal) {
            (true, true) => self.l("Enter a title and a goal.", "Gib Titel und Ziel ein."),
            (true, false) => self.l("Enter a title.", "Gib einen Titel ein."),
            (false, true) => self.l("Enter a goal.", "Gib ein Ziel ein."),
            _ => "",
        }
        .to_owned();
        if tasks {
            if !message.is_empty() {
                message.push(' ');
            }
            message.push_str(self.l(
                "Add at least one task with “+ Task”.",
                "Füge mit „+ Task“ mindestens eine Aufgabe hinzu.",
            ));
        }
        let complete = message.is_empty();
        g.set_message(message.into());
        if complete {
            g.set_flash(0);
        }
        complete
    }

    fn propose(&self, action: &str) -> Result<Value, String> {
        let mut p = json!({"op":"workflow","action":action});
        if action == "publish" {
            let mut names = std::collections::BTreeSet::new();
            for (i, param) in arr(&self.object["design"]["parameters"]).iter().enumerate() {
                let name = text(&param["name"]);
                let field = format!("{} {}", self.l("Required input", "Pflichtfeld"), i + 1);
                if name.is_empty() {
                    return Err(format!(
                        "{field} · {}",
                        self.l("Enter a name.", "Gib einen Namen ein.")
                    ));
                }
                if name.len() > 64
                    || !name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                {
                    return Err(format!(
                        "{field} · {}",
                        self.l(
                            "Use up to 64 characters (A–Z, a–z, 0–9, _ or -) without braces.",
                            "Verwende bis zu 64 Zeichen (A–Z, a–z, 0–9, _ oder -) ohne Klammern."
                        )
                    ));
                }
                if !names.insert(name) {
                    return Err(format!(
                        "{field} · {name} {}",
                        self.l("is already in use.", "ist bereits vergeben.")
                    ));
                }
                if param["kind"] == "choice" && arr(&param["choices"]).is_empty() {
                    return Err(format!(
                        "{name} · {}",
                        self.l(
                            "Add at least one choice.",
                            "Gib mindestens einen Auswahlwert ein."
                        )
                    ));
                }
            }
            p["design"] = self.object["design"].clone();
            p["source"] = self.object["source"].clone();
        } else if matches!(action, "start" | "remove") {
            p["source"] = self.object["id"].clone();
        } else {
            p["run"] = self.object["id"].clone();
        }
        if action == "start" {
            for param in arr(&self.design()["parameters"]) {
                let name = text(&param["name"]);
                let value = text(&self.inputs["values"][name]);
                if value.trim().is_empty() {
                    return Err(format!(
                        "{name} · {}",
                        self.l(
                            "Please fill in this required input.",
                            "Bitte fülle dieses Pflichtfeld aus."
                        )
                    ));
                }
                if param["kind"] == "file"
                    && !arr(&self.view["files"])
                        .iter()
                        .any(|file| file["id"] == value)
                {
                    return Err(format!(
                        "{name} · {}",
                        self.l("Choose an available file.", "Wähle eine verfügbare Datei.")
                    ));
                }
            }
            p["values"] = self.inputs["values"].clone();
            for k in ["start", "target"] {
                if let Some(t) = self.inputs[k].as_u64() {
                    p[k] = json!(t);
                }
            }
            if p["start"]
                .as_u64()
                .zip(p["target"].as_u64())
                .is_some_and(|(s, t)| t < s)
            {
                return Err(self
                    .l(
                        "Choose a target time at or after the scheduled start.",
                        "Die Zielzeit darf nicht vor der Startzeit liegen.",
                    )
                    .to_owned());
            }
        }
        if matches!(action, "success" | "failed") {
            p["action"] = json!("close");
            p["result"] = json!(action);
            p["comment"] = self.inputs["comment"].clone();
        }
        if action == "done" {
            p["key"] = json!(self.node);
            p["comment"] = self.inputs["comment"].clone();
            p["evidence"] = self.inputs["evidence"].clone();
        }
        Ok(p)
    }

    // Work with the full priority order, even when search or pagination hides a neighbour.
    fn move_proposal(&self, key: &str, up: bool) -> Option<Value> {
        let mut p = json!({"op":"workflow", "action":"rank"});
        let (position, count) = if self.mode == "run" && self.object["closure"].is_null() {
            let tasks = arr(&self.object["tasks"]);
            p["run"] = self.object["id"].clone();
            p["key"] = json!(key);
            (tasks.iter().position(|t| t["key"] == key)?, tasks.len())
        } else if self.mode.is_empty() && self.tab == 0 {
            let id = key.parse::<u64>().ok()?;
            p["run"] = json!(id);
            let mut live = arr(&self.view["runs"])
                .iter()
                .filter(|r| r["closure"].is_null());
            let position = live.position(|r| r["id"] == id)?;
            (position, position + 1 + live.count())
        } else {
            return None;
        };
        let next = if up {
            position.checked_sub(1)?
        } else {
            position + 1
        };
        if next >= count {
            return None;
        }
        p["rank"] = json!(next + 1);
        Some(p)
    }

    fn act(&mut self, ui: &AppWindow, cmd: &str) {
        let g = ui.global::<Flow>();
        let (op, arg) = cmd.split_once(':').unwrap_or((cmd, ""));
        if op != "document" {
            g.set_message("".into());
        }
        if matches!(op, "success" | "failed") && text(&self.inputs["comment"]).trim().is_empty() {
            g.set_missing_comment(true);
            g.set_message(
                self.l(
                    "Please enter a closing comment.",
                    "Bitte gib einen Abschlusskommentar ein.",
                )
                .into(),
            );
            g.set_flash(3);
            return;
        }
        if matches!(op, "up" | "down") {
            if !g.get_busy() {
                if let Some(p) = self.move_proposal(arg, op == "up") {
                    g.invoke_propose(p.to_string().into());
                }
            }
            return;
        }
        if op == "document" {
            g.set_document(arg.into());
            self.inspector(&g);
            return;
        }
        g.set_document("".into());
        if op == "chart" && self.tab == BURNDOWN {
            self.chart_run = arg.to_owned();
            self.burndown(&g);
            return;
        }
        if op == "time" && self.mode == "start" {
            self.edit_time(arg);
            self.inspector(&g);
            return;
        }
        self.calendar = None;
        let idx = arg.parse::<usize>().unwrap_or_default();
        let l = &mut self.lists[self.tab];
        if !g.get_detail() {
            l.offset = g.get_offset();
        }
        let confirmed = g.get_confirm_discard();
        g.set_confirm_discard(false);
        let mut submit = None;
        match op {
            "live" | "templates" | "archive" | "burndown" => {
                self.tab = TABS.iter().position(|&x| x == op).unwrap_or_default();
                self.mode.clear();
            }
            "back" => {
                self.mode.clear();
                self.object = Value::Null;
            }
            "search" => {
                l.query = g.get_query().to_string();
                l.page = 0;
                l.offset = 0.;
            }
            "filter" => {
                l.filter = if idx == 0 {
                    String::new()
                } else {
                    self.filters.get(idx).cloned().unwrap_or_default()
                };
                l.page = 0;
                l.offset = 0.;
            }
            "sort" => {
                l.reverse = !l.reverse;
                l.page = 0;
                l.offset = 0.;
            }
            "grid" => {
                self.compact = !self.compact;
                l.offset = 0.;
            }
            "prev" => {
                l.page = l.page.saturating_sub(1);
                l.offset = 0.;
            }
            "next" => {
                if self.items.len() == PAGE {
                    l.page += 1;
                }
                l.offset = 0.;
            }
            "discard" if self.mode == "draft" => {
                g.set_confirm_discard(true);
                return;
            }
            "discard-confirm" if confirmed && self.mode == "draft" => {
                self.drafts.retain(|d| d["draft"] != self.object["draft"]);
                self.persist_drafts(ui);
                self.object = Value::Null;
                self.mode.clear();
            }
            "discard-cancel" | "discard-confirm" | "discard" => {}
            "open" | "launch" | "discard-tile" => {
                let Some(o) = self.items.get(idx) else { return };
                if op == "discard-tile" {
                    if self.tab != 1 || !o["draft"].is_number() {
                        return;
                    }
                    g.set_confirm_discard(true);
                }
                g.set_listing(false);
                self.object = o.clone();
                self.mode = if self.tab != 1 {
                    "run"
                } else if o["draft"].is_number() {
                    "draft"
                } else {
                    "template"
                }
                .into();
                self.node = "start".into();
                self.inputs = json!({});
                if op == "launch" && self.mode == "template" {
                    self.mode = "start".into();
                    self.inputs = json!({"values":{}});
                }
            }
            "new" | "copy" | "overwrite" => {
                if !self.loaded {
                    g.set_message(
                        self.l("Loading drafts…", "Entwürfe werden geladen …")
                            .into(),
                    );
                    return;
                }
                self.draft(op != "new", op == "overwrite");
                self.save(ui);
            }
            "primary" => match self.mode.as_str() {
                "draft" => submit = Some("publish"),
                "template" => {
                    self.mode = "start".into();
                    self.inputs = json!({"values":{}});
                }
                "start" => submit = Some("start"),
                _ => {
                    if self.tab == 0 {
                        self.tab = 1;
                        self.lists[1] = List::default();
                    } else {
                        self.act(ui, "new");
                        return;
                    }
                }
            },
            "node" => {
                if arg.is_empty() {
                    return;
                }
                self.node = arg.into();
                self.inputs["comment"] = Value::Null;
                self.inputs["evidence"] = Value::Null;
            }
            "flag" | "chat" => {
                let Some(t) = arr(&self.object["tasks"])
                    .iter()
                    .find(|t| t["key"] == self.node)
                else {
                    return;
                };
                let id = text(&t["id"]);
                if op == "chat" {
                    ui.global::<Board>().invoke_task_chat(id.into());
                } else {
                    let bits = arr(&t["marks"])
                        .iter()
                        .find(|m| m["mine"] == true)
                        .and_then(|m| m["bits"].as_u64())
                        .unwrap_or_default() as usize;
                    if let Some(m) = molt_core::board_marks::Mark::FLAGS.get(bits ^ idx) {
                        ui.global::<Board>()
                            .invoke_mark_task(id.into(), m.as_str().into());
                    }
                }
                return;
            }
            "success" | "failed" | "done" | "remove" => submit = Some(op),
            _ if self.mode == "draft" => {
                self.change(op, arg, idx);
                self.save(ui);
            }
            _ => return,
        }
        if self.mode != "draft" {
            clear_required(&g);
        } else if submit == Some("publish") {
            if !self.check_required(&g) {
                if g.get_missing_title() || g.get_missing_goal() {
                    self.node = "start".into();
                }
                self.render(&g);
                g.set_flash(3);
                return;
            }
        } else if g.get_incomplete() {
            self.check_required(&g);
        }
        if let Some(a) = submit {
            match self.propose(a) {
                Ok(p) => g.invoke_propose(p.to_string().into()),
                Err(e) => g.set_message(e.into()),
            }
            return;
        }
        // Preserve the open list and its keyboard focus across toggles.
        if op == "link" && self.mode == "draft" {
            let fields = g.get_fields();
            if let Some(i) = fields.iter().position(|f| f.kind == "dependencies") {
                fields.set_row_data(i, self.dependencies());
                self.graph(&g);
                return;
            }
        }
        self.render(&g);
    }
    fn change(&mut self, op: &str, arg: &str, index: usize) {
        let label = self.l("New task", "Neue Aufgabe");
        let d = &mut self.object["design"];
        if op == "param" || op == "delparam" {
            if let Some(ps) = d["parameters"].as_array_mut() {
                if op == "param" {
                    ps.push(json!({"name":"","description":"","kind":"text","choices":[]}));
                } else if index < ps.len() {
                    ps.remove(index);
                }
            }
            return;
        }
        let Some(ts) = d["tasks"].as_array_mut() else {
            return;
        };
        if op == "add" {
            let mut i = ts.len() + 1;
            while ts.iter().any(|t| t["key"] == format!("t{i}")) {
                i += 1;
            }
            let parent = if self.node == "end" {
                "start"
            } else {
                self.node.as_str()
            };
            ts.push(json!({"title":format!("{label} {i}"),"key":format!("t{i}"),"after":[parent]}));
            self.node = format!("t{i}");
        } else if op == "delete-task" {
            ts.retain(|t| t["key"] != self.node);
            for t in ts.iter_mut() {
                if let Some(preds) = t["after"].as_array_mut() {
                    preds.retain(|p| p != &self.node);
                    if preds.is_empty() {
                        preds.push(json!("start"));
                    }
                }
            }
            self.node = "start".into();
        } else if let Some(t) = ts.iter_mut().find(|t| t["key"] == self.node) {
            if op == "human" {
                t["human"] = json!(t["human"] != true);
            }
            if op == "link" {
                if let Some(preds) = t["after"].as_array_mut() {
                    preds.retain(|p| p != "start");
                    if preds.iter().any(|p| p == arg) {
                        preds.retain(|p| p != arg)
                    } else {
                        preds.push(json!(arg));
                    }
                    if preds.is_empty() {
                        preds.push(json!("start"));
                    }
                }
            }
        }
        let end: Vec<_> = ts
            .iter()
            .filter(|t| {
                !ts.iter()
                    .any(|other| arr(&other["after"]).contains(&t["key"]))
            })
            .map(|t| t["key"].clone())
            .collect();
        d["end"] = json!(end);
    }
}
pub(super) fn wire(ui: &AppWindow) {
    let digits = |n| rows((0..n).map(|i| format!("{i:02}").into()).collect());
    ui.global::<Flow>().set_hours(digits(24));
    ui.global::<Flow>().set_minutes(digits(60));
    let weak = ui.as_weak();
    ui.global::<Flow>().on_act(move |cmd| {
        if let Some(ui) = weak.upgrade() {
            STATE.with_borrow_mut(|s| s.act(&ui, &cmd));
        }
    });
    let weak = ui.as_weak();
    ui.global::<Flow>().on_edit(move |k, v| {
        if let Some(ui) = weak.upgrade() {
            STATE.with_borrow_mut(|s| s.edit(&ui, &k, &v));
        }
    });
}
pub(super) fn wire_proposal(ui: &AppWindow, ctx: &crate::app::Ctx) {
    let cx = ctx.clone();
    let weak_window = ui.as_weak();
    ui.global::<Flow>().on_propose(move |payload| {
        let Ok(p) = serde_json::from_str::<Value>(&payload) else {
            return;
        };
        let (w, weak, me, cx2) = (
            cx.here(),
            cx.reply_target(),
            std::thread::current().id(),
            cx.clone(),
        );
        let workspace = super::with(|s| s.workspace.clone());
        if let Some(window) = weak_window.upgrade() {
            window.global::<Flow>().set_busy(true);
        }
        cx.rt.spawn(async move {
            let priority = p["action"] == "rank";
            let result = super::propose(&w, p).await;
            super::post(me, move || {
                if let Some(ui) = weak
                    .upgrade()
                    .filter(|_| super::with(|st| st.workspace == workspace))
                {
                    let g = ui.global::<Flow>();
                    g.set_busy(false);
                    match result {
                        Ok(_) => {
                            if !priority {
                                g.invoke_act("back".into());
                            }
                            ui.invoke_show_toast(ui.global::<Strings>().get_toast_proposed());
                        }
                        Err(e) => g.set_message(crate::i18n::error_toast(&ui, &e)),
                    }
                }
            });
            cx2.refresh_surfaces();
        });
    });
}

/// Explain the frozen proposal, including its inputs and graph, without consulting the current pool.
pub(crate) fn review(lang: i32, p: &Value) -> Vec<String> {
    let l = |en, de| if lang == 1 { de } else { en };
    let mut lines = Vec::new();
    let d = &p["design"];
    if d.is_object() {
        lines.push(text(&d["goal"]).into());
        if !arr(&d["tags"]).is_empty() {
            lines.push(format!("Tags · {}", inspector::join(&d["tags"])));
        }
        for param in arr(&d["parameters"]) {
            let name = text(&param["name"]);
            let mut line = format!(
                "{} · {} · {}",
                name,
                text(&param["kind"]),
                text(&param["description"])
            );
            if param["kind"] == "choice" {
                line.push_str(&format!(" ({})", inspector::join(&param["choices"])));
            }
            if let Some(value) = p["values"].get(name) {
                line.push_str(&format!(" → {value}"));
            }
            lines.push(line);
        }
        for t in arr(&d["tasks"]) {
            lines.push(format!(
                "{} → {} · {}",
                inspector::join(&t["after"]),
                text(&t["key"]),
                text(&t["title"])
            ));
            if t["human"] == true {
                lines.push(l("Needs a human", "Mensch benötigt").into());
            }
            for k in ["description", "criteria"] {
                if !text(&t[k]).is_empty() {
                    lines.push(text(&t[k]).into());
                }
            }
        }
        lines.push(format!(
            "{} → {}",
            inspector::join(&d["end"]),
            l("End", "Ende")
        ));
    }
    if matches!(p["action"].as_str(), Some("schedule" | "start")) {
        for (k, label, empty) in [
            ("start", "Start", l("Immediately", "Sofort")),
            ("target", l("Target", "Zielzeit"), l("None", "Keine")),
        ] {
            let when = date(&p[k]);
            lines.push(if when.is_empty() {
                format!("{label} · {empty}")
            } else {
                format!("{label} · {when} UTC")
            });
        }
    }
    if let Some(rank) = p["rank"].as_u64() {
        lines.push(format!("{} · {rank}", l("Priority", "Priorität")));
    }
    for k in ["comment", "evidence"] {
        if !text(&p[k]).is_empty() {
            lines.push(text(&p[k]).into());
        }
    }
    lines
}
