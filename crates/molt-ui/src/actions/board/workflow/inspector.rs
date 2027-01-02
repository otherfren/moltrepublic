//! Task graph and context-sensitive inspector.
use super::*;

fn field(key: &str, label: &str, value: &str, hint: &str) -> FlowField {
    FlowField {
        key: key.into(),
        label: label.into(),
        value: value.into(),
        hint: hint.into(),
        kind: "input".into(),
        ..Default::default()
    }
}
fn note(label: &str, value: &str) -> FlowField {
    FlowField {
        kind: "text".into(),
        ..field("", label, value, "")
    }
}
fn markdown(key: &str, label: &str, value: &str) -> FlowField {
    let mut preview: String = value.chars().take(240).collect();
    if preview.len() < value.len() {
        preview.push('…');
    }
    FlowField {
        kind: "markdown".into(),
        blocks: crate::wiki_bridge::linked_blocks(value),
        ..field(key, label, value, &preview)
    }
}
fn action(key: &str, label: &str, active: bool) -> FlowField {
    FlowField {
        kind: "action".into(),
        active,
        ..field(key, label, "", "")
    }
}
fn task(id: &str, preds: &Value) -> TaskIn {
    TaskIn {
        id: id.into(),
        waits_for: arr(preds).iter().map(|k| text(k).to_string()).collect(),
        conditional: false,
        closed: false,
    }
}
impl State {
    pub(super) fn tasks(&self) -> Vec<TaskIn> {
        let d = self.design();
        let mut list = vec![task("start", &Value::Null)];
        list.extend(
            arr(&d["tasks"])
                .iter()
                .map(|v| task(text(&v["key"]), &v["after"])),
        );
        list.push(task("end", &d["end"]));
        list
    }
    pub(super) fn graph(&self, g: &Flow<'_>) {
        let tasks = self.tasks();
        let d = self.design();
        let grid = layout::layout(&tasks, 5);
        // Reserve room for live marks so toggling a mark never moves an edge.
        let base = if g.get_live_run() { 89. } else { 62. };
        let heights: std::collections::HashMap<_, _> = arr(&d["tasks"])
            .iter()
            .map(|task| {
                let title = g.invoke_title_height(text(&task["title"]).into());
                let human = if task["human"] == true { 22. } else { 0. };
                (
                    text(&task["key"]),
                    base + human + (title.ceil() - 17.).max(0.),
                )
            })
            .collect();
        let geo = layout::geometry_with_heights(
            &grid,
            &layout::Metrics {
                card_w: 184.,
                card_h: 62.,
                gap_x: 24.,
                gap_y: 44.,
                join_line: 16.,
                line: 2.,
            },
            |key| heights.get(key).copied().unwrap_or(62.),
        );
        g.set_canvas_w(geo.width);
        g.set_canvas_h(geo.height);
        g.set_selected(self.node.clone().into());
        let mut nodes = Vec::new();
        for n in &geo.nodes {
            let mut item = FlowNode {
                card_h: n.rect.h,
                left: n.rect.x,
                top: n.rect.y,
                ..Default::default()
            };
            match &n.id {
                NodeId::Task(k) => {
                    item.key = k.into();
                    if k == "start" {
                        item.title = "Start".into();
                        item.meta = date(&d["start"]).into();
                        item.tone = 1;
                    } else if k == "end" {
                        item.title = self.l("End", "Ende").into();
                        item.meta = if d["closure"].is_object() {
                            text(&d["state"]).to_uppercase()
                        } else {
                            date(&d["target"])
                        }
                        .into();
                        item.tone = tone(&d["state"]);
                    } else if let Some((i, t)) = arr(&d["tasks"])
                        .iter()
                        .enumerate()
                        .find(|(_, t)| t["key"] == *k)
                    {
                        item.title = text(&t["title"]).into();
                        item.human = t["human"] == true;
                        item.rank = (i + 1) as i32;
                        for mark in arr(&t["marks"]) {
                            item.working += i32::from(mark["working"] == true);
                            item.help += i32::from(mark["help_requested"] == true);
                            item.problem += i32::from(mark["problem"] == true);
                        }
                        let status = match text(&t["status"]) {
                            "done" => self.l("DONE", "Erledigt"),
                            "in_progress" => self.l("IN PROGRESS", "In Bearbeitung"),
                            "blocked" => self.l("BLOCKED", "Blockiert"),
                            other => other,
                        };
                        item.meta = format!("#{}  {status}", i + 1).into();
                        item.tone = tone(&t["status"]);
                    }
                }
                NodeId::Join(_) => {
                    item.title = self.l("All predecessors", "Alle Vorgänger").into();
                }
            }
            nodes.push(item);
        }
        let mut tasks: Vec<_> = nodes.iter().filter(|n| n.rank > 0).cloned().collect();
        tasks.sort_by_key(|n| n.rank);
        g.set_task_rows(rows(tasks));
        g.set_nodes(rows(nodes));
        g.set_lines(rows(
            geo.edges
                .iter()
                .map(|edge| {
                    let (sx, sy, exit_y, channel_x, mid_y) = edge.path();
                    FlowLine {
                        sx,
                        sy,
                        exit_y,
                        channel_x,
                        mid_y,
                        tx: edge.head.0,
                        ty: edge.head.1,
                    }
                })
                .collect(),
        ));
    }
    pub(super) fn dependencies(&self) -> FlowField {
        let d = self.design();
        let l = |en, de| self.l(en, de);
        let possible = layout::connect_targets(&self.tasks(), &self.node);
        let mut ids = Vec::new();
        let mut labels = Vec::new();
        let mut selections = Vec::new();
        let mut chosen = Vec::new();
        for x in arr(&d["tasks"]) {
            let k = text(&x["key"]);
            let linked = possible.lift.contains(k);
            if linked || possible.add.contains(k) {
                let title = text(&x["title"]);
                ids.push(k.to_owned());
                labels.push(title.to_owned());
                selections.push(linked);
                if linked {
                    chosen.push(title);
                }
            }
        }
        let count = chosen.len();
        let summary = if chosen.is_empty() {
            l("Select predecessors…", "Vorgänger auswählen …").to_owned()
        } else {
            chosen.join(", ")
        };
        let explanation = if ids.is_empty() {
            l(
                "Begins at Start. No predecessors available.",
                "Beginnt direkt nach Start. Keine Vorgänger verfügbar.",
            )
        } else if count == 0 {
            l(
                "Begins at Start. Select tasks to wait for.",
                "Beginnt direkt nach Start. Wähle hier die erforderlichen Vorgänger.",
            )
        } else {
            l(
                "Begins once all selected tasks are done.",
                "Beginnt, sobald alle ausgewählten Tasks erledigt sind.",
            )
        };
        FlowField {
            kind: "dependencies".into(),
            label: l("Dependencies", "Abhängigkeiten").into(),
            value: explanation.into(),
            chosen: count as i32,
            options: strings(&labels),
            ids: strings(&ids),
            hint: summary.into(),
            selections: rows(selections),
            ..Default::default()
        }
    }

    pub(super) fn inspector(&self, g: &Flow<'_>) {
        let d = self.design();
        let task = arr(&d["tasks"]).iter().find(|t| t["key"] == self.node);
        let mut f = Vec::new();
        let l = |en, de| self.l(en, de);
        let title = l("Title", "Titel");
        let goal = l("Goal", "Ziel");
        let description = l("Description", "Beschreibung");
        let criteria = l("Success criteria", "Erfolgskriterien");
        let mut heading = if task.is_some() { "Task" } else { "Workflow" };
        let schedule = |fields: &mut Vec<FlowField>| {
            fields.push(self.schedule_field("start"));
            fields.push(self.schedule_field("target"));
        };
        if self.mode == "start" {
            heading = l("Run details", "Start vorbereiten");
            schedule(&mut f);
        } else if self.mode == "draft" {
            if let Some(t) = task {
                f.push(field("title", title, text(&t["title"]), ""));
                f.push(FlowField {
                    kind: "human".into(),
                    ..action(
                        "human",
                        l("Needs a human", "Mensch benötigt"),
                        t["human"] == true,
                    )
                });
                for (key, name, hint) in [
                    (
                        "description",
                        description,
                        l("What needs to be done?", "Was ist zu tun?"),
                    ),
                    (
                        "criteria",
                        criteria,
                        l(
                            "How can the result be verified?",
                            "Wie lässt sich das Ergebnis prüfen?",
                        ),
                    ),
                ] {
                    f.push(FlowField {
                        kind: "markdown".into(),
                        active: true,
                        ..field(key, name, text(&t[key]), hint)
                    });
                }
                f.push(self.dependencies());
                f.push(action(
                    "delete-task",
                    l("Remove task", "Task entfernen"),
                    false,
                ));
                f.push(action(
                    "node:start",
                    l("Template settings", "Vorlage bearbeiten"),
                    false,
                ));
            } else {
                heading = l("Template", "Vorlage");
                f.push(field("title", &format!("{title} *"), text(&d["title"]), ""));
                f.push(FlowField {
                    kind: "markdown".into(),
                    active: true,
                    ..field("goal", &format!("{goal} (optional)"), text(&d["goal"]), "")
                });
                f.push(FlowField {
                    kind: "tags".into(),
                    options: tags(d),
                    ..Default::default()
                });
            }
        } else {
            let live = self.mode == "run" && d["closure"].is_null();
            if let Some(t) = task {
                f.push(note(title, text(&t["title"])));
                for (k, name) in [("description", description), ("criteria", criteria)] {
                    if !text(&t[k]).is_empty() {
                        f.push(markdown(k, name, text(&t[k])));
                    }
                }
                if t["human"] == true {
                    f.push(note("Task", l("Needs a human", "Mensch benötigt")))
                }
                if self.mode == "run" {
                    if live && t["status"] != "done" {
                        let mine = arr(&t["marks"]).iter().find(|m| m["mine"] == true);
                        f.push(FlowField {
                            kind: "marks".into(),
                            chosen: mine.and_then(|m| m["bits"].as_i64()).unwrap_or_default()
                                as i32,
                            active: t["status"] == "in_progress",
                            ..Default::default()
                        });
                        f.push(action("chat", l("Task discussion", "Task-Chat"), false));
                    }
                    for m in arr(&t["marks"]).iter().filter(|m| m["mine"] != true) {
                        let labels = [
                            ("working", l("Working on it", "In Arbeit")),
                            ("help_requested", l("Help requested", "Hilfe angefordert")),
                            ("problem", "Problem"),
                        ]
                        .into_iter()
                        .filter_map(|(k, label)| (m[k] == true).then_some(label))
                        .collect::<Vec<_>>()
                        .join(" · ");
                        f.push(note(text(&m["member"]), &labels));
                    }
                    if live && t["status"] == "in_progress" {
                        for (key, label) in [
                            ("comment", l("Comment (optional)", "Kommentar (optional)")),
                            ("evidence", l("Evidence (optional)", "Nachweis (optional)")),
                        ] {
                            f.push(FlowField {
                                kind: "markdown".into(),
                                active: true,
                                ..field(key, label, text(&self.inputs[key]), "")
                            });
                        }
                        f.push(action(
                            "done",
                            l("Propose completion", "Erledigung vorschlagen"),
                            true,
                        ));
                    }
                    for k in ["comment", "evidence"] {
                        if !text(&t["completion"][k]).is_empty() {
                            f.push(markdown(
                                k,
                                if k == "comment" {
                                    l("Comment", "Kommentar")
                                } else {
                                    l("Evidence", "Nachweis")
                                },
                                text(&t["completion"][k]),
                            ))
                        }
                    }
                }
            } else {
                if !text(&d["goal"]).is_empty() {
                    f.push(markdown("goal", goal, text(&d["goal"])));
                }
                if !arr(&d["tags"]).is_empty() {
                    f.push(FlowField {
                        kind: "tags".into(),
                        options: tags(d),
                        ..Default::default()
                    });
                }
                if self.mode == "template" {
                    f.push(action("copy", l("Duplicate", "Duplizieren"), false));
                    f.push(action(
                        "overwrite",
                        l("Edit template", "Vorlage bearbeiten"),
                        false,
                    ));
                    f.push(action(
                        "remove",
                        l("Propose removal", "Löschung vorschlagen"),
                        false,
                    ));
                    let stats = [
                        ("total", l("Runs", "Ausführungen")),
                        ("live", "Live"),
                        ("success", l("Successful", "Erfolgreich")),
                        ("failed", l("Failed", "Fehlgeschlagen")),
                        ("expired", l("Overdue", "Überfällig")),
                    ]
                    .iter()
                    .map(|(k, label)| {
                        format!("{} {}", self.object[*k].as_u64().unwrap_or_default(), label)
                    })
                    .collect::<Vec<_>>()
                    .join("  ·  ");
                    f.push(note(l("Statistics", "Statistik"), &stats));
                } else if live {
                    if self.node == "end" {
                        f.push(FlowField {
                            kind: "markdown".into(),
                            active: true,
                            ..field(
                                "comment",
                                l("Closing comment *", "Abschlusskommentar *"),
                                text(&self.inputs["comment"]),
                                l("Explain the outcome…", "Ergebnis erläutern …"),
                            )
                        });
                        f.push(action(
                            "success",
                            l("Propose success", "Erfolg vorschlagen"),
                            true,
                        ));
                        f.push(action(
                            "failed",
                            l("Propose failure", "Fehlschlag vorschlagen"),
                            false,
                        ));
                    } else {
                        for (key, label) in [
                            ("start", "Start · UTC"),
                            ("target", l("Target · UTC", "Zielzeit · UTC")),
                        ] {
                            if d[key].is_number() {
                                f.push(note(label, &date(&d[key])));
                            }
                        }
                        f.push(action(
                            "node:end",
                            l("Close workflow…", "Workflow abschließen …"),
                            false,
                        ));
                    }
                } else {
                    f.push(note(
                        &format!(
                            "{} · #{}",
                            text(&d["state"]).to_uppercase(),
                            d["closure"]["proposal"]
                        ),
                        &date(&d["closure"]["at"]),
                    ));
                    f.push(markdown(
                        "comment",
                        l("Closing comment", "Abschlusskommentar"),
                        text(&d["closure"]["comment"]),
                    ));
                }
            }
        }
        g.set_task_title(
            task.map_or_else(|| self.heading(), |t| text(&t["title"]))
                .into(),
        );
        let document = g.get_document();
        g.set_writing(
            f.iter()
                .any(|field| field.kind == "markdown" && field.key == document && field.active),
        );
        if !document.is_empty() {
            if f.iter()
                .any(|field| field.kind == "markdown" && field.key == document)
            {
                f.retain(|field| field.kind == "markdown");
            } else {
                g.set_document("".into());
            }
        }
        g.set_heading(heading.into());
        g.set_fields(rows(f));
    }
}
pub(super) fn join(v: &Value) -> String {
    arr(v).iter().map(text).collect::<Vec<_>>().join(", ")
}
