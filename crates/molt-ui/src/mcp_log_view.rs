// SPDX-License-Identifier: GPL-3.0-or-later

//! Organization > MCP log (`docs_archive/wiki/wiki_search.md` §11): the
//! engine's MCP log, read with the same command the seat key's tool runs.

use std::sync::{Arc, Mutex};

use molt_core::{Command, McpGroup, McpLogEntry, McpOutcome, Reply};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::Ctx;
use crate::i18n::Lexicon;
use crate::{AppWindow, McpLogRow};

/// The lines last read, for the details pane.
pub(crate) type Kept = Arc<Mutex<Vec<McpLogEntry>>>;

fn clock(at_ms: u64, with_date: bool) -> String {
    let at = i64::try_from(at_ms).ok().and_then(chrono::DateTime::from_timestamp_millis);
    match at {
        Some(t) => {
            let t = t.with_timezone(&chrono::Local);
            if with_date {
                t.format("%Y-%m-%d %H:%M:%S").to_string()
            } else {
                t.format("%H:%M:%S").to_string()
            }
        }
        None => String::new(),
    }
}

fn group_word(l: &Lexicon, g: McpGroup) -> &'static str {
    match g {
        McpGroup::Read => l.ml_read,
        McpGroup::Seat => l.ml_seat,
    }
}

fn outcome(l: &Lexicon, e: &McpLogEntry) -> String {
    match e.outcome {
        McpOutcome::Ok => e.count.map_or_else(|| l.ml_ok.to_string(), |n| n.to_string()),
        McpOutcome::Error => l.ml_error.to_string(),
        McpOutcome::Refused => l.ml_refused.to_string(),
    }
}

/// One list line: time, key, tool, the arguments in short, the outcome.
pub(crate) fn line(lang: i32, e: &McpLogEntry) -> String {
    let l = Lexicon::of(lang);
    format!(
        "{}  {}  {}  {}  -> {}",
        clock(e.at_ms, false),
        group_word(&l, e.group),
        e.tool,
        e.short,
        outcome(&l, e)
    )
}

fn pretty(text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| text.to_string())
}

/// The details pane: every field, the JSON raw or indented.
pub(crate) fn detail(lang: i32, e: &McpLogEntry, formatted: bool) -> String {
    let l = Lexicon::of(lang);
    let shape = |t: &str| if formatted { pretty(t) } else { t.to_string() };
    let answer = match &e.answer {
        Some(a) => shape(a),
        None => l.ml_no_answer.to_string(),
    };
    format!(
        "{}  {}  {}\n{} {}  {} {} B\n\n{}\n\n{}",
        clock(e.at_ms, true),
        group_word(&l, e.group),
        e.tool,
        l.ml_outcome,
        outcome(&l, e),
        l.ml_size,
        e.bytes,
        shape(&e.args),
        answer
    )
}

fn shown(ui: &AppWindow, kept: &[McpLogEntry]) -> Vec<McpLogEntry> {
    let tool = ui.get_ml_tool().trim().to_string();
    let group = ui.get_ml_group();
    kept.iter()
        .filter(|e| match group.as_str() {
            "read" => e.group == McpGroup::Read,
            "seat" => e.group == McpGroup::Seat,
            _ => true,
        })
        .filter(|e| tool.is_empty() || e.tool.contains(&tool))
        .cloned()
        .collect()
}

/// Re-render the list and the selected line's details from `kept`.
fn render(ui: &AppWindow, kept: &[McpLogEntry]) {
    let lang = ui.get_lang_index();
    let rows: Vec<McpLogRow> = shown(ui, kept)
        .iter()
        .map(|e| McpLogRow {
            seq: i32::try_from(e.seq).unwrap_or(i32::MAX),
            line: line(lang, e).into(),
            refused: e.outcome != McpOutcome::Ok,
        })
        .collect();
    ui.set_ml_rows(ModelRc::new(VecModel::from(rows)));
    let selected = i64::from(ui.get_ml_selected());
    let text = kept
        .iter()
        .find(|e| i64::try_from(e.seq).ok() == Some(selected))
        .map(|e| detail(lang, e, ui.get_ml_formatted()))
        .unwrap_or_default();
    ui.set_ml_detail(text.into());
}

/// The whole log, newest first.
pub(crate) async fn read(w: &molt_engine::WalletHandle) -> Vec<McpLogEntry> {
    match w.execute(Command::ReadMcpLog { group: None, tool: None, limit: 0 }).await {
        Ok(Reply::McpLog { entries }) => entries,
        _ => Vec::new(),
    }
}

/// Keep a fresh read and show it.
pub(crate) fn land(ui: &AppWindow, kept: &Kept, entries: Vec<McpLogEntry>) {
    if let Ok(mut k) = kept.lock() {
        *k = entries;
        render(ui, &k);
    }
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) -> Kept {
    let kept: Kept = Arc::default();
    {
        let cx = ctx.clone();
        let kept = kept.clone();
        ui.on_mcp_log_refresh(move || {
            let cx = cx.clone();
            let kept = kept.clone();
            cx.rt.clone().spawn(async move {
                let entries = read(&cx.wallet).await;
                let _ = cx.weak.upgrade_in_event_loop(move |ui| land(&ui, &kept, entries));
            });
        });
    }
    {
        let weak = ui.as_weak();
        let kept = kept.clone();
        ui.on_mcp_log_render(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Ok(k) = kept.lock() {
                render(&ui, &k);
            }
        });
    }
    kept
}
