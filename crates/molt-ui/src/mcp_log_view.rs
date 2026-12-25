// SPDX-License-Identifier: GPL-3.0-or-later

//! Organization > MCP log (`docs_archive/wiki/wiki_search.md` §11): the
//! engine's MCP log, read with the same command the seat key's tool runs.

use std::sync::{Arc, Mutex};

use molt_core::{Command, McpGroup, McpLogEntry, McpOutcome, Reply};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::Ctx;
use crate::i18n::Lexicon;
use crate::{AppWindow, McpLogRow};

/// Lines per page.
pub(crate) const PAGE: usize = 50;

/// The lines read so far, newest first, and the newest seq among them.
#[derive(Default)]
pub(crate) struct Lines {
    entries: Vec<McpLogEntry>,
    since: u64,
    /// The newest seq listed while a later page is open (0 = follow the log).
    pin: u64,
}

/// The view's copy of the log, grown by incremental reads.
pub(crate) type Kept = Arc<Mutex<Lines>>;

/// One incremental read ([`Command::ReadMcpLog`] after `since`).
pub(crate) struct Fresh {
    entries: Vec<McpLogEntry>,
    dropped: Vec<u64>,
    oldest_read: u64,
    oldest_seat: u64,
    oldest_checker: u64,
}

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
        McpGroup::Checker => l.ml_checker,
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
        molt_mcp::printable(&e.tool),
        molt_mcp::printable(&e.short),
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
    let args = if e.args.is_empty() { l.ml_no_answer.to_string() } else { shape(&e.args) };
    format!(
        "{}  {}  {}\n{} {}  {} {} B\n\n{}\n\n{}",
        clock(e.at_ms, true),
        group_word(&l, e.group),
        molt_mcp::printable(&e.tool),
        l.ml_outcome,
        outcome(&l, e),
        l.ml_size,
        e.bytes,
        args,
        answer
    )
}

fn shown<'a>(ui: &AppWindow, kept: &'a [McpLogEntry]) -> Vec<&'a McpLogEntry> {
    let tool = ui.get_ml_tool().trim().to_string();
    let group = ui.get_ml_group();
    kept.iter()
        .filter(|e| match group.as_str() {
            "read" => e.group == McpGroup::Read,
            "seat" => e.group == McpGroup::Seat,
            "checker" => e.group == McpGroup::Checker,
            _ => true,
        })
        .filter(|e| tool.is_empty() || e.tool.contains(&tool))
        .collect()
}

fn row(lang: i32, e: &McpLogEntry) -> McpLogRow {
    McpLogRow {
        seq: i32::try_from(e.seq).unwrap_or(i32::MAX),
        line: line(lang, e).into(),
        refused: e.outcome != McpOutcome::Ok,
    }
}

/// Patch `m` (newest first, by seq) to `want` in place; the rows put above
/// the first row that was already there.
fn patch(m: &VecModel<McpLogRow>, want: Vec<McpLogRow>) -> usize {
    let mut above = 0;
    let mut seen_old = false;
    let mut j = 0;
    for r in want {
        while j < m.row_count() && m.row_data(j).is_some_and(|o| o.seq > r.seq) {
            m.remove(j);
        }
        match m.row_data(j) {
            Some(o) if o.seq == r.seq => {
                seen_old = true;
                if o != r {
                    m.set_row_data(j, r);
                }
            }
            _ => {
                if !seen_old {
                    above += 1;
                }
                m.insert(j, r);
            }
        }
        j += 1;
    }
    while m.row_count() > j {
        m.remove(m.row_count() - 1);
    }
    above
}

/// Re-render the open page in place and the selected line's details.
fn render(ui: &AppWindow, lines: &mut Lines) {
    let lang = ui.get_lang_index();
    // a later page lists only what was there when it was opened
    lines.pin = match ui.get_ml_page() {
        p if p <= 0 => 0,
        _ if lines.pin == 0 => lines.since,
        _ => lines.pin,
    };
    let (pin, kept) = (lines.pin, lines.entries.as_slice());
    let listed: Vec<&McpLogEntry> = shown(ui, kept).into_iter().filter(|e| pin == 0 || e.seq <= pin).collect();
    let pages = listed.len().div_ceil(PAGE).max(1);
    let page = usize::try_from(ui.get_ml_page()).unwrap_or(0).min(pages - 1);
    ui.set_ml_pages(i32::try_from(pages).unwrap_or(i32::MAX));
    ui.set_ml_page(i32::try_from(page).unwrap_or(0));
    let want: Vec<McpLogRow> = listed.into_iter().skip(page * PAGE).take(PAGE).map(|e| row(lang, e)).collect();
    let rows = ui.get_ml_rows();
    let above = match rows.as_any().downcast_ref::<VecModel<McpLogRow>>() {
        Some(m) => patch(m, want),
        None => {
            ui.set_ml_rows(ModelRc::new(VecModel::from(want)));
            0
        }
    };
    // rows added on top move the list down: keep what the reader looks at
    if above > 0 && ui.get_ml_scroll() < 0.0 {
        #[allow(clippy::cast_precision_loss)] // a row count
        let shift = above as f32 * ui.get_ml_row_h();
        ui.set_ml_scroll(ui.get_ml_scroll() - shift);
    }
    let selected = i64::from(ui.get_ml_selected());
    let text: slint::SharedString = kept
        .iter()
        .find(|e| i64::try_from(e.seq).ok() == Some(selected))
        .map(|e| detail(lang, e, ui.get_ml_formatted()))
        .unwrap_or_default()
        .into();
    if ui.get_ml_detail() != text {
        ui.set_ml_detail(text);
    }
}

/// The lines after the view's newest one.
pub(crate) async fn read(w: &molt_engine::WalletHandle, since: u64) -> Option<Fresh> {
    match w.execute(Command::ReadMcpLog { group: None, tool: None, limit: 0, since_seq: since, before_seq: 0 }).await {
        Ok(Reply::McpLog { entries, dropped, oldest_read, oldest_seat, oldest_checker }) => {
            Some(Fresh { entries, dropped, oldest_read, oldest_seat, oldest_checker })
        }
        _ => None,
    }
}

/// The newest seq the view holds.
pub(crate) fn since(kept: &Kept) -> u64 {
    kept.lock().map_or(0, |k| k.since)
}

/// Merge a read into the view's copy and patch the list.
pub(crate) fn land(ui: &AppWindow, kept: &Kept, fresh: Fresh) {
    let Ok(mut k) = kept.lock() else { return };
    let since = k.since;
    let mut newer: Vec<McpLogEntry> = fresh.entries.into_iter().filter(|e| e.seq > since).collect();
    k.since = newer.first().map_or(since, |e| e.seq.max(since));
    newer.append(&mut k.entries);
    for e in &mut newer {
        if fresh.dropped.contains(&e.seq) {
            e.answer = None;
            e.args.clear();
        }
    }
    let oldest = |g: McpGroup| match g {
        McpGroup::Read => fresh.oldest_read,
        McpGroup::Seat => fresh.oldest_seat,
        McpGroup::Checker => fresh.oldest_checker,
    };
    newer.retain(|e| oldest(e.group) != 0 && e.seq >= oldest(e.group));
    k.entries = newer;
    render(ui, &mut k);
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) -> Kept {
    let kept: Kept = Arc::default();
    ui.set_ml_rows(ModelRc::new(VecModel::<McpLogRow>::default()));
    {
        let cx = ctx.clone();
        let kept = kept.clone();
        ui.on_mcp_log_refresh(move || {
            let cx = cx.clone();
            let kept = kept.clone();
            cx.rt.clone().spawn(async move {
                let Some(fresh) = read(cx.wallet.unbound(), since(&kept)).await else { return };
                let _ = cx.weak.upgrade_in_event_loop(move |ui| land(&ui, &kept, fresh));
            });
        });
    }
    {
        let weak = ui.as_weak();
        let kept = kept.clone();
        ui.on_mcp_log_render(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Ok(mut k) = kept.lock() {
                render(&ui, &mut k);
            }
        });
    }
    kept
}
