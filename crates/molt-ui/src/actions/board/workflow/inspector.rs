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
fn options(key: &str, label: &str, value: &str, items: Vec<String>) -> FlowField {
    let chosen = items.iter().position(|k| k == value).unwrap_or_default() as i32;
    FlowField {
        kind: "options".into(),
        options: strings(&items),
        chosen,
        ..field(key, label, value, "")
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
const TYPES: [&str; 6] = ["text", "number", "choice", "member", "wiki", "file"];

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
        let height = if arr(&d["tasks"]).iter().any(|t| t["human"] == true) {
            84.
        } else {
            62.
        };
        // Keep the edge geometry stable as marks arrive and disappear.
        let height = height + if g.get_live_run() { 27. } else { 0. };
        g.set_node_h(height);
        let geo = layout::geometry(
            &grid,
            &layout::Metrics {
                card_w: 184.,
                card_h: height,
                gap_x: 24.,
                gap_y: 44.,
                join_line: 16.,
                line: 2.,
            },
        );
        g.set_canvas_w(geo.width);
        g.set_canvas_h(geo.height);
        g.set_selected(self.node.clone().into());
        let mut nodes = Vec::new();
        for n in &geo.nodes {
            let mut item = FlowNode {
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
                        item.meta = format!(
                            "#{}  {}",
                            i + 1,
                            text(&t["status"]).replace('_', " ").to_uppercase()
                        )
                        .into();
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
        let type_label = |kind: &str| match kind {
            "file" => l("Shared file", "Geteilte Datei"),
            "member" => l("Member", "Mitglied"),
            "wiki" => l("Wiki page", "Wiki-Seite"),
            "choice" => l("Choice", "Auswahl"),
            "number" => l("Number", "Zahl"),
            _ => "Text",
        };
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
            for p in arr(&d["parameters"]) {
                let name = text(&p["name"]);
                let key = format!("value:{name}");
                let kind = text(&p["kind"]);
                let label = format!("{} · {} *", name, type_label(kind));
                let value = text(&self.inputs["values"][name]);
                if !text(&p["description"]).is_empty() {
                    f.push(note(&label, text(&p["description"])));
                }
                let caption = if text(&p["description"]).is_empty() {
                    label.as_str()
                } else {
                    ""
                };
                if matches!(kind, "file" | "member" | "choice") {
                    let choices = match kind {
                        "file" => arr(&self.view["files"]),
                        "member" => arr(&self.view["members"]),
                        _ => arr(&p["choices"]),
                    };
                    let mut labels = vec![l("Choose…", "Auswählen …").to_owned()];
                    let mut ids = vec![String::new()];
                    for item in choices {
                        if kind == "file" {
                            labels.push(text(&item["label"]).into());
                            ids.push(text(&item["id"]).into());
                        } else {
                            labels.push(text(item).into());
                            ids.push(text(item).into());
                        }
                    }
                    if kind == "file" && choices.is_empty() {
                        f.push(note(
                            caption,
                            l(
                                "Share a file in chat first.",
                                "Teile zuerst eine Datei im Chat.",
                            ),
                        ));
                    } else {
                        let mut pick = options(&key, caption, value, ids);
                        pick.hint = label.as_str().into();
                        pick.ids = pick.options;
                        pick.options = strings(&labels);
                        f.push(pick);
                    }
                } else {
                    f.push(field(
                        &key,
                        caption,
                        value,
                        if kind == "wiki" {
                            l("Wiki path", "Wiki-Pfad")
                        } else {
                            ""
                        },
                    ));
                }
            }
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
                let tokens = arr(&d["parameters"])
                    .iter()
                    .map(|p| text(&p["name"]))
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("{{{{{s}}}}}"))
                    .collect::<Vec<_>>();
                if !tokens.is_empty() {
                    f.push(note(
                        l("Placeholders for task text", "Platzhalter für Task-Texte"),
                        &tokens.join("  "),
                    ));
                }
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
                f.push(field("goal", &format!("{goal} *"), text(&d["goal"]), ""));
                f.push(field(
                    "tags",
                    "Tags",
                    &join(&d["tags"]),
                    l("Comma-separated", "Kommagetrennt"),
                ));
                f.push(note(l("Required inputs", "Pflichtfelder"), l(
                    "Define what each run needs. Use {{topic}} in task text or titles. The person starting the workflow supplies the value.",
                    "Lege fest, was bei jedem Start angegeben werden muss. Setze z. B. {{thema}} in Titel oder Task-Text ein. Der Wert wird erst beim Start abgefragt."
                )));
                for (i, p) in arr(&d["parameters"]).iter().enumerate() {
                    f.push(FlowField {
                        kind: "parameter".into(),
                        key: i.to_string().into(),
                        label: text(&p["name"]).into(),
                        value: text(&p["description"]).into(),
                        choices: join(&p["choices"]).into(),
                        options: strings(&TYPES.map(|k| type_label(k).to_owned())),
                        ids: strings(&TYPES.map(String::from)),
                        chosen: TYPES
                            .iter()
                            .position(|k| *k == p["kind"])
                            .unwrap_or_default() as i32,
                        ..Default::default()
                    });
                }
                f.push(action(
                    "param",
                    l("+ Add required input", "+ Pflichtfeld hinzufügen"),
                    false,
                ));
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
                        f.push(field(
                            "comment",
                            l("Comment (optional)", "Kommentar (optional)"),
                            text(&self.inputs["comment"]),
                            "",
                        ));
                        f.push(field(
                            "evidence",
                            l("Evidence (optional)", "Nachweis (optional)"),
                            text(&self.inputs["evidence"]),
                            "",
                        ));
                        f.push(action(
                            "done",
                            l("Propose completion", "Erledigung vorschlagen"),
                            true,
                        ));
                    }
                    for k in ["comment", "evidence"] {
                        if !text(&t["completion"][k]).is_empty() {
                            f.push(note(k, text(&t["completion"][k])))
                        }
                    }
                }
            } else {
                f.push(note(goal, text(&d["goal"])));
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
