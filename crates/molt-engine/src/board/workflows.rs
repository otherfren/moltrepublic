//! Workflow decisions are replayed from the same signed Quests log as boards.
use crate::State;
use molt_core::{workflow::Pool, MoltError};
use serde_json::{json, Value};

impl State {
    pub(super) fn workflow_check(&self, v: &Value) -> Result<(), String> {
        self.board_state()
            .workflows
            .as_ref()
            .unwrap_or(&Pool::default())
            .check_proposal(v, self.presence_now())
    }
    pub(super) fn prepare_workflow(&self, v: &mut Value) -> Result<Vec<String>, MoltError> {
        let mut p = self
            .board_state()
            .workflows
            .as_ref()
            .unwrap_or(&Pool::default())
            .prepare(v.clone(), self.presence_now())
            .map_err(MoltError::BadPayload)?;
        if p["action"] == "start" {
            for param in p["design"]["parameters"].as_array().into_iter().flatten() {
                let name = param["name"].as_str().unwrap_or_default();
                let value = p["values"][name].as_str().unwrap_or_default();
                let valid = match param["kind"].as_str() {
                    Some("member") => self.roster().iter().any(|m| m == value),
                    Some("wiki") => self.wiki_tree()?.contains_key(value),
                    Some("file") => self
                        .uploads_shown()
                        .iter()
                        .any(|u| hex::encode(u.id.0) == value),
                    _ => true,
                };
                if !valid {
                    return Err(MoltError::BadPayload(format!("unknown reference: {name}")));
                }
            }
        }
        let label = p["design"]["title"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| p.get("run").unwrap_or(&p["source"]).to_string());
        p["summary"] = json!(format!(
            "Robo-Scrum · {} · {label}",
            p["action"].as_str().unwrap_or_default()
        ));
        *v = p;
        Ok(Vec::new())
    }
    pub(crate) fn workflow_view(&self) -> Value {
        let mut view = self
            .board_state()
            .workflows
            .as_ref()
            .unwrap_or(&Pool::default())
            .view(self.presence_now(), self.chat_retention_cutoff());
        let me = self.member();
        for run in view["runs"].as_array_mut().into_iter().flatten() {
            let live = run["closure"].is_null();
            for task in run["tasks"].as_array_mut().into_iter().flatten() {
                let id = task["id"].as_str().unwrap_or_default().to_owned();
                let mut flags = Vec::new();
                if live && task["status"] != "done" {
                    for (member, m) in molt_core::board_marks::visible(&self.board_marks, &id) {
                        let mask = m.bits()
                            & if task["status"] == "in_progress" {
                                7
                            } else {
                                6
                            };
                        if mask != 0 {
                            flags.push(json!({"member":member,"mine":member==me,"working":mask&1!=0,"help_requested":mask&2!=0,"problem":mask&4!=0,"bits":mask}));
                        }
                    }
                }
                task["marks"] = json!(flags);
                task["chat"] = json!(molt_core::board_view::task_topic(&id));
            }
        }
        view
    }
    pub(crate) fn workflow_task(&self, id: &str) -> Option<(Value, bool)> {
        let state = self.board_state();
        let (title, live, status) = state.workflows.as_ref()?.task(
            id,
            self.presence_now(),
            self.chat_retention_cutoff(),
        )?;
        Some((json!({"title":title,"status":status}), live))
    }

    /// The active edges of the seat's wake triggers. Removing an edge rearms it.
    pub(crate) fn workflow_wakes(&self) -> Vec<(&'static str, String)> {
        self.board_state()
            .workflows
            .as_ref()
            .map_or_else(Vec::new, |pool| {
                pool.wake_edges(self.presence_now(), &self.board_marks)
            })
    }
}
