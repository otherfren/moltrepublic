//! Reconstruct scope and completed work from the creation and completion votes of open runs.
use super::*;
use crate::{BurnStep, BurnupData};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

impl State {
    pub(super) fn burnup(&mut self, g: &Flow<'_>) {
        let runs: Vec<_> = arr(&self.view["runs"])
            .iter()
            .filter(|r| r["closure"].is_null() && !arr(&r["tasks"]).is_empty())
            .collect();
        let mut labels = vec![self
            .l("All live workflows", "Alle Live-Workflows")
            .to_owned()];
        let mut ids = vec![String::new()];
        for r in &runs {
            labels.push(format!("#{}  {}", r["rank"], title(r)));
            ids.push(r["id"].to_string());
        }
        let index = ids
            .iter()
            .position(|k| k == &self.chart_run)
            .unwrap_or_default();
        self.chart_run.clone_from(&ids[index]);
        let mut data = BurnupData {
            labels: strings(&labels),
            ids: strings(&ids),
            index: index as i32,
            ..Default::default()
        };
        let mut end = Utc::now().timestamp();
        let mut changes = BTreeMap::<i64, (i32, i32)>::new();
        for (i, r) in runs.into_iter().enumerate() {
            if index != 0 && i + 1 != index {
                continue;
            }
            let created = r["created"].as_i64().unwrap_or(end);
            let tasks = arr(&r["tasks"]);
            let total = tasks.len() as i32;
            let done = r["done"].as_i64().unwrap_or_default() as i32;
            data.total += total;
            data.done += done;
            // Keep the latest count exact even for a snapshot missing an old timestamp.
            let entry = changes.entry(created).or_default();
            entry.0 += total;
            entry.1 += done;
            for at in tasks.iter().filter_map(|t| t["completion"]["at"].as_i64()) {
                changes.entry(created).or_default().1 -= 1;
                changes.entry(at.max(created)).or_default().1 += 1;
                end = end.max(at);
            }
            end = end.max(created);
        }
        if let Some((&start, _)) = changes.first_key_value() {
            let span = (end - start).max(1);
            let fmt = if span < 120 {
                "%H:%M:%S"
            } else if span < 86400 {
                "%H:%M"
            } else if span < 3 * 86400 {
                if self.de {
                    "%d.%m. %H:%M"
                } else {
                    "%b %d %H:%M"
                }
            } else if span > 31536000 {
                "%Y-%m-%d"
            } else if self.de {
                "%d.%m."
            } else {
                "%b %d"
            };
            let stamp = |at, fmt: &str| {
                DateTime::from_timestamp(at, 0)
                    .map(|d| d.format(fmt).to_string())
                    .unwrap_or_default()
            };
            data.first = stamp(start, fmt).into();
            data.middle = stamp(start + span / 2, fmt).into();
            data.last = stamp(end, fmt).into();
            let mut steps = Vec::<BurnStep>::new();
            let (mut total, mut done) = (0, 0);
            // Bound the number of rendered intervals on long, busy boards.
            let mut bucket = None;
            for (at, (added, completed)) in changes {
                total += added;
                done += completed;
                let slot = (at - start) * 720 / span;
                if bucket == Some(slot) {
                    steps.pop();
                }
                let x = (at - start) as f32 / span as f32;
                let x = if steps.is_empty() { 0. } else { x };
                if let Some(last) = steps.last_mut() {
                    last.end = x;
                }
                steps.push(BurnStep {
                    begin: x,
                    end: 1.,
                    done,
                    total,
                    previous: steps.last().map_or(done, |s| s.done),
                    previous_total: steps.last().map_or(total, |s| s.total),
                    stamp: stamp(at, "%Y-%m-%d %H:%M:%S").into(),
                });
                bucket = Some(slot);
            }
            data.steps = rows(steps);
        }
        g.set_burn(data);
    }
}
