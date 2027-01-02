// SPDX-License-Identifier: GPL-3.0-or-later
//! The surfaces projection: the plain, `Send` bundle every mirror pass
//! gathers off the UI thread (status, tables, proposal cards, chat rows),
//! the UI-local chat-bus state it is keyed on, and the row projections
//! (proposal cards, chain history, display titles) the window renders.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use molt_core::{ChannelRef, Command, ProposalView, Reply, Surface, SurfaceSnapshot};
use molt_engine::WalletHandle;
use slint::{ModelRc, VecModel};

use crate::channels::{
    channel_display_label, channel_key, derive_channels, known_titles, selected_channel_closed,
    selected_channel_org, update_known_proposals, KnownProposal,
};
use crate::chat_log::{
    annotate_chat_log, chat_line, chat_messages, merge_by_time, patch_system_lines, quote_sources,
    talk_feed, talk_previews, ChatViewCtx, TalkFeed,
};
use crate::images::avatar_cache_key;
use crate::labels::{
    expires_label, file_date_label, file_size_label, never_seen_label, seen_label, stamp_label,
    strings_pick, surface_name, unix_now, when_label,
};
use crate::i18n::Lexicon;
use crate::models::sync_rows;
use crate::{
    ChainRow, MemberVoteMark, ProposalRow, RelayChange, VaultComplaintRow, VaultDepositRow,
    VaultGrantRow,
};
use molt_core::vault::VaultView;

/// Rows per page of the proposal-outcome lists (a surface's pending,
/// applied and declined votes, and the chain history). Below this the
/// pager row hides.
pub(crate) const LIST_PAGE_SIZE: usize = 15;

/// The pure paging window: `(start, end, page, page_count)` over a list of
/// `len` rows, `size` per page. The requested 0-based `page` clamps into
/// range (a shrunk list re-bases onto its last page instead of showing an
/// empty one), and an empty list is one empty page — `page_count` is never
/// zero, so "page x of y" stays well-formed.
pub(crate) fn page_slice(len: usize, page: usize, size: usize) -> (usize, usize, usize, usize) {
    let page_count = len.div_ceil(size).max(1);
    let page = page.min(page_count - 1);
    let start = page * size;
    let end = (start + size).min(len);
    (start, end, page, page_count)
}

/// The bundle's effective page for one paged list (missing key = page 0).
pub(crate) fn page_of(pages: &HashMap<String, usize>, surface: &str, list: &str) -> usize {
    pages.get(&format!("{surface}:{list}")).copied().unwrap_or(0)
}

/// Toggle-or-switch a table's sort state: clicking the active column again
/// flips the direction, a new column starts ascending.
fn toggle_sort(active: &mut String, ascending: &mut bool, column: &str) {
    if active == column {
        *ascending = !*ascending;
    } else {
        *active = column.to_string();
        *ascending = true;
    }
}

/// Sort the Shared Files → Uploads rows by a header column key ("user" /
/// "date" / "file" / "type" / "size" / "checksum" / "download" /
/// "expires"); an empty or unknown key keeps the engine order. Text
/// columns compare case-insensitively; date/size/expiry sort by the
/// underlying numeric keys carried on the row — never the rendered label.
pub(crate) fn sort_uploads(rows: &mut [UploadRowData], column: &str, ascending: bool) {
    match column {
        "user" => rows.sort_by_key(|r| r.user.to_lowercase()),
        "date" => rows.sort_by_key(|r| r.ts),
        "file" => rows.sort_by_key(|r| r.name.to_lowercase()),
        "type" => rows.sort_by_key(|r| r.kind.to_lowercase()),
        "size" => rows.sort_by_key(|r| r.bytes),
        "checksum" => rows.sort_by_key(|r| r.checksum_full.to_lowercase()),
        "download" => rows.sort_by_key(|r| r.status.to_lowercase()),
        "expires" => rows.sort_by_key(|r| r.expires_ts),
        "mirrors" => rows.sort_by_key(|r| r.mirrors),
        _ => return,
    }
    if !ascending {
        rows.reverse();
    }
}

/// Keep the uploads rows whose user, filename or checksum contains
/// `needle` case-insensitively; an empty needle keeps every row. The
/// checksum matches on the full sha256 hex, so a pasted full checksum
/// finds its row even though the cell shows a shortened prefix.
pub(crate) fn filter_uploads(rows: Vec<UploadRowData>, needle: &str) -> Vec<UploadRowData> {
    if needle.is_empty() {
        return rows;
    }
    let needle = needle.to_lowercase();
    rows.into_iter()
        .filter(|r| {
            r.user.to_lowercase().contains(&needle)
                || r.name.to_lowercase().contains(&needle)
                || r.checksum_full.to_lowercase().contains(&needle)
        })
        .collect()
}

/// Sort the Organization → Members rows by a header column key ("name" /
/// "id" / "pk" / "last" / "uploads"); an empty or unknown key keeps the
/// roster order. Unanchored (empty) id/pk cells sort last ascending;
/// "last" orders by the REAL last-seen stamp, most recent first, with
/// never-seen members at the end.
pub(crate) fn sort_members(rows: &mut [MemberRowData], column: &str, ascending: bool) {
    match column {
        "name" => rows.sort_by_key(|r| r.name.to_lowercase()),
        "id" => rows.sort_by_key(|r| (r.id.is_empty(), r.id.to_lowercase())),
        "pk" => rows.sort_by_key(|r| (r.pk.is_empty(), r.pk.to_lowercase())),
        "last" => rows.sort_by_key(|r| (r.last_ts == 0, std::cmp::Reverse(r.last_ts))),
        "uploads" => rows.sort_by_key(|r| r.uploads),
        _ => return,
    }
    if !ascending {
        rows.reverse();
    }
}

/// Plain, `Send` snapshot of all surfaces, built off the UI thread.
#[derive(Default)]
pub(crate) struct SurfacesBundle {
    pub(crate) after_display: Option<(WalletHandle, Vec<Command>)>,
    /// Language the labels were rendered for (0 = en, 1 = de) — the nav's
    /// sub-view names are localized when the bundle lands.
    pub(crate) lang: i32,
    /// Every committed chain block, newest first (the Chain-History panel).
    pub(crate) chain_rows: Vec<molt_core::ChainBlockView>,
    pub(crate) member: String,
    pub(crate) threshold_badge: String,
    pub(crate) surfaces: Vec<SurfaceData>,
    /// Messages of the bots' customers that wait.
    pub(crate) customers_open: u32,
    /// The chat sidebar's channel rows (chat bus).
    pub(crate) channels: Vec<ChannelRowData>,
    /// Canonical key of the selected channel (echoed into the UI so the
    /// sidebar highlight always matches what the engine filtered by).
    pub(crate) selected_key: String,
    /// Compose-banner label of the selected channel ("" = group).
    pub(crate) selected_label: String,
    /// The selected channel is a decided vote's read-only discussion
    /// (collapses the compose row, shows the banner's 🔒 note).
    pub(crate) selected_closed: bool,
    /// The selected channel is a CLOSED topic thread (no compose row).
    pub(crate) selected_thread_closed: bool,
    /// The selected topic's time left, short; "" off topics.
    pub(crate) selected_thread_ends: String,
    /// The selected channel is an ORGANIZATION decision's discussion — the
    /// compact detail panel above the log, and the nav section that stays
    /// expanded behind it ([`selected_channel_org`]).
    pub(crate) selected_org: bool,
    /// That decision's row, for the panel. Default when none is selected.
    pub(crate) selected_decision: ProposalRowData,
    /// Organization → Members table rows (engine `ReadMembers`), already
    /// ordered by the active sort.
    pub(crate) members: Vec<MemberRowData>,
    /// Shared Files → Temporary Uploads rows (engine `ReadUploads`),
    /// already thinned by the filter, ordered by the active sort and split
    /// off the vote-pinned ones. The FULL table - `apply_surfaces` slices
    /// it to the page, like every other paged list.
    pub(crate) uploads: Vec<UploadRowData>,
    /// The same for Shared Files → Persistent Uploads (the pinned shares).
    pub(crate) persistent: Vec<UploadRowData>,
    /// How many shares the engine lists BEFORE the filter: the Shared Files
    /// nav row exists only while this is non-zero (or the surface is on
    /// screen) - a filter matching nothing must not hide the surface.
    pub(crate) uploads_total: usize,
    /// Members sort echo: active column ("" = roster order) + direction —
    /// the headers render the ▲/▼ from these.
    pub(crate) members_sort: String,
    pub(crate) members_asc: bool,
    /// Uploads sort echo (like `members_sort`).
    pub(crate) uploads_sort: String,
    pub(crate) uploads_asc: bool,
    /// Uploads filter echo — lands in the filter box only when it differs
    /// (a workspace-switch reset or the members-table uploads-jump; live
    /// typing is guarded by the generation).
    pub(crate) uploads_filter: String,
    /// Effective (push-clamped) 0-based page per paged list, keyed
    /// `"{surface}:{list}"` — `apply_surfaces` slices the
    /// pending/applied/declined models and the two Shared Files tables
    /// (`files:uploads`, `files:persistent`) with it and echoes
    /// "page x of y" back (see [`ChatUiState::list_pages`]).
    pub(crate) list_pages: HashMap<String, usize>,
    /// The status info strip (founding date + mock activity trio).
    pub(crate) org_stats: OrgStats,
    /// Group-channel unread count (badges the Gruppe nav row).
    pub(crate) group_unread: i32,
    /// No member has posted in the selected channel yet.
    pub(crate) selected_undiscussed: bool,
    /// The discussion posts this pass saw (`None` = the chat read failed,
    /// which must not pass for the backlog-recording first landing).
    pub(crate) talk: Option<TalkFeed>,
    /// The vault's read model (`None` = no vault surface in this charter).
    pub(crate) vault: Option<molt_core::vault::VaultView>,
    /// What the decided cards and the vault tell about the API keys.
    pub(crate) key_facts: crate::consulate::keys::Facts,
    /// The purse's read model, read whether or not the nav lists the
    /// surface (the set-up offer lives outside it); `None` = nothing open.
    pub(crate) wallet: Option<molt_core::wallet::WalletView>,
    /// The open workspace (a switch resets the board's local state).
    pub(crate) workspace: String,
    /// The Robo-Scrum boards (`None` = no such surface in this charter).
    pub(crate) board: Option<molt_core::board_view::BoardView>,
    pub(crate) workflow: serde_json::Value,
    /// The pending `task_ops` packages, by proposal.
    pub(crate) board_pending: std::collections::BTreeMap<u64, serde_json::Value>,
    /// Diplomacy's switch, partners and decided operations.
    pub(crate) diplomacy: crate::diplomacy::Facts,
}

/// Per pending Quests card: this seat's vote and why it may not vote -
/// what the card greys its buttons on.
pub(crate) fn board_votes(b: &SurfacesBundle) -> std::collections::BTreeMap<u64, (i32, String)> {
    b.surfaces
        .iter()
        .filter(|s| s.key == "quests")
        .flat_map(|s| &s.pending)
        .filter_map(|p| Some((u64::try_from(p.id).ok()?, (p.my_vote, p.blocked.clone()))))
        .collect()
}

/// The Organization → Status info strip, from the engine's Status reply.
#[derive(Default)]
pub(crate) struct OrgStats {
    /// Rendered founding date, always `YYYY-MM-DD` (a workspace without a
    /// recorded date shows the epoch, `1970-01-01`).
    pub(crate) founded: String,
    /// The republic's current image (engine `StatusView.image`): the
    /// materialized logo file inside the workspace directory (the bytes
    /// rode the applied proposal, so every device holds them).
    pub(crate) image: String,
    /// The effective "delete chat after" window (engine
    /// `StatusView.chat_retention_days`).
    pub(crate) retention_days: i32,
    /// The effective thread window (engine
    /// `StatusView.thread_retention_days`).
    pub(crate) thread_retention_days: i32,
    /// Whether the open workspace is a chain-governed republic (engine
    /// `StatusView.chain_governed`) — the per-member "recovery link" action
    /// exists exactly there, so the Members table offers it only then.
    pub(crate) chain_governed: bool,
    /// The GROUP's relay pool (engine `StatusView.relays`) — a group setting
    /// shown beside the name and the retention window. Empty on a legacy
    /// queue-shaped republic, which has no relays.
    pub(crate) relays: Vec<String>,
    /// The group relays this node cannot dial (engine
    /// `StatusView.missing_relays`).
    pub(crate) missing_relays: Vec<LinkRelayRow>,
    /// The charter's EFFECTIVE feature set (engine `StatusView.features`):
    /// which optional surfaces get a nav row and read as active under
    /// Organization › charter.
    pub(crate) features: Vec<String>,
    /// Whether a vote can switch the vault on (engine
    /// `StatusView.vault_enable`).
    pub(crate) vault_enable: molt_core::vault::VaultEnable,
    /// Engine `StatusView.vault_rotation_wait`.
    pub(crate) rotation_wait: String,
    /// Engine `StatusView.consulate_bots_wait`.
    pub(crate) bots_wait: String,
    /// The features an open vote would turn on.
    pub(crate) feature_votes: Vec<String>,
    /// The Consulate's switch; `None` = not enabled.
    pub(crate) consulate_mode: Option<molt_core::consulate::ModeValue>,
    /// Diplomacy's switch; `None` = not enabled.
    pub(crate) diplomacy_mode: Option<molt_core::diplomacy::ModeValue>,
    /// Diplomacy's decisions whose block is not final, by proposal.
    pub(crate) diplomacy_waiting: Vec<u64>,
    /// The rule's m.
    pub(crate) threshold: usize,
    pub(crate) seats_n: usize,
    /// The vault is out of reach for want of seats: a majority republic
    /// below `VAULT_MIN_SEATS`.
    pub(crate) vault_few_members: bool,
    /// Engine `StatusView.below_majority`.
    pub(crate) below_majority: bool,
    /// Decoded picture bytes a member picture may still carry here (engine
    /// `StatusView.image_budget`) - what the fit before proposing aims at.
    pub(crate) image_budget: u64,
    /// This seat's mirror consent, quota, usage and folder (engine
    /// `ReadMirror`, mirroring §3.6).
    pub(crate) mirror_on: bool,
    pub(crate) mirror_quota: u64,
    pub(crate) mirror_used: u64,
    pub(crate) mirror_dir: String,
    /// The seat table (engine `StatusView.seats`), rendered.
    pub(crate) seats: Vec<SeatRowData>,
    pub(crate) builds_mixed: bool,
    /// The seats whose build cannot follow (engine `ChainLag.older`).
    pub(crate) builds_older: Vec<String>,
    /// The mixed-builds line naming who holds back the block format
    /// ("" = the plain line).
    pub(crate) builds_note: String,
    /// The block format row: 0 hidden, 1 new, 2 waiting, 3 ready; its text
    /// and why it waits.
    pub(crate) bv2_state: i32,
    pub(crate) bv2_text: String,
    pub(crate) bv2_tip: String,
    /// "Who decides" in the switch's table ("" = the generic line).
    pub(crate) bv2_who: String,
    /// Raw `chain_sync` facts, rendered once the language is known.
    pub(crate) bv2_since: u64,
    pub(crate) bv2_on: bool,
    pub(crate) bv2_wait: String,
    /// The forks `branch_status` proves, one line each, and their tables.
    pub(crate) fork_lines: Vec<String>,
    pub(crate) branch_rows: Vec<crate::branches::BranchRowData>,
    /// Group relays that refused events (engine `StatusView.relay_refusals`).
    pub(crate) relay_refusals: Vec<molt_core::RelayRefusals>,
    /// Group relays with a learned size cap (engine `StatusView.relay_caps`).
    pub(crate) relay_caps: Vec<molt_core::RelayCap>,
    /// Effects waiting for final (engine `StatusView.effects_waiting`), the
    /// seats `F` waits for, whether a release fires any, and the line.
    pub(crate) effects: usize,
    pub(crate) effects_wait: Vec<String>,
    pub(crate) effects_other_branch: Vec<String>,
    pub(crate) effects_releasable: bool,
    pub(crate) effects_line: String,
    /// The seats the open cut waits for (`chain_sync.cut_wait`) and the line.
    pub(crate) cut_wait: Vec<molt_core::CutWait>,
    pub(crate) cut_line: String,
    /// The final block kept against a seat on another branch, and the line.
    pub(crate) final_kept: Option<molt_core::FinalKept>,
    pub(crate) final_kept_line: String,
}

/// Whether a release would fire anything ([`molt_core::GatedEffect::releasable`]);
/// an evicted seat, an abandoned branch or an open fork refuses it.
pub(crate) fn effects_releasable(waiting: &[molt_core::EffectWaiting], refused: bool) -> bool {
    !refused && waiting.iter().any(|e| e.effect.releasable())
}

/// Whether the engine would refuse `release_effects` (`cmd_release_effects`).
pub(crate) fn release_refused(evicted: bool, sync: &molt_core::ChainSync) -> bool {
    evicted || sync.abandoned.is_some() || sync.fork_open
}

/// The effect gate's waiting line, as [`molt_core::effects_wait_line`]:
/// `3 effects wait for b, c`, then `- other branch` (all) or `- other
/// branch: c` (some); "" for none.
pub(crate) fn effects_line(lang: i32, count: usize, seats: &[String], other: &[String]) -> String {
    if count == 0 || seats.is_empty() {
        return String::new();
    }
    let l = Lexicon::of(lang);
    let template = if count == 1 { l.os_effect_waits_for } else { l.os_effects_wait_for };
    let line = template.replace("{n}", &count.to_string()).replace("{c}", &seats.join(", "));
    match other.len() {
        0 => line,
        n if n == seats.len() => format!("{line} - {}", l.os_other_branch),
        _ => format!("{line} - {}: {}", l.os_other_branch, other.join(", ")),
    }
}

/// The final block at `height` stays although `seat` is on another branch.
pub(crate) fn final_kept_line(lang: i32, seat: &str, height: &str) -> String {
    Lexicon::of(lang).os_final_kept.replace("{h}", height).replace("{s}", seat)
}

/// The open cut's waiting line: `Checkpoint waits for b (base loading),
/// c (offline)`; "" for none. A seat without a reason is left out: every
/// cut waits a round trip for its signatures.
pub(crate) fn cut_line(lang: i32, me: &str, wait: &[molt_core::CutWait]) -> String {
    let l = Lexicon::of(lang);
    let seats: Vec<String> = wait
        .iter()
        .filter_map(|w| {
            let why = match w.reason.as_str() {
                "base loading" => l.os_cut_base_loading,
                "too large" => l.os_cut_too_large,
                "offline" => l.os_cut_offline,
                "state differs" => l.os_cut_state_differs,
                _ => return None,
            };
            let seat = if w.seat == me { l.os_cut_this_seat } else { w.seat.as_str() };
            Some(format!("{seat} ({why})"))
        })
        .collect();
    if seats.is_empty() {
        return String::new();
    }
    l.os_cut_waits_for.replace("{c}", &seats.join(", "))
}

/// A persisted share one seat holds: `only on b`; "" otherwise.
pub(crate) fn only_on_label(lang: i32, seat: &str) -> String {
    if seat.is_empty() {
        return String::new();
    }
    Lexicon::of(lang).ou_only_on.replace("{s}", seat)
}

/// One rendered row of the Organization → Status seat table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SeatRowData {
    pub(crate) member: String,
    pub(crate) me: bool,
    /// Seen within [`molt_core::MemberInfo::ONLINE_SECS`].
    pub(crate) active: bool,
    pub(crate) seen: String,
    pub(crate) height: String,
    /// The seat claimed a height above this node's head.
    pub(crate) ahead: bool,
    pub(crate) signed: String,
    pub(crate) files: String,
    /// The seat's build, "?" = unknown.
    pub(crate) build: String,
    /// 6 hex of the reported head, when it is at `height`.
    pub(crate) hash: String,
    /// On another branch: diverged, or its head differs from this node's
    /// block at that height.
    pub(crate) fork: bool,
    /// The row's warning line ("" = none) and its tooltip.
    pub(crate) note: String,
    pub(crate) note_tip: String,
    /// A hint: many repeats from it (`SeatSync::dup_streak`).
    pub(crate) dropped: bool,
    /// A resync of it is under way: its history is owed from the start.
    pub(crate) fetching: bool,
    /// Its frames are held here and the hold names a remedy.
    pub(crate) held: bool,
}

/// Seats whose restore stayed unfinished for [`UNFINISHED_AFTER_SECS`]:
/// the flag is on for a few seconds in every normal restore. `since`
/// remembers when each flag was first seen.
pub(crate) fn settle_unfinished(
    since: &mut HashMap<String, u64>,
    flagged: &[String],
    now: u64,
) -> std::collections::BTreeSet<String> {
    since.retain(|m, _| flagged.contains(m));
    for m in flagged {
        since.entry(m.clone()).or_insert(now);
    }
    since
        .iter()
        .filter(|(_, at)| now.saturating_sub(**at) > UNFINISHED_AFTER_SECS)
        .map(|(m, _)| m.clone())
        .collect()
}

/// How long an unfinished restore is normal.
pub(crate) const UNFINISHED_AFTER_SECS: u64 = 10;

/// Add the unfinished-restore hint to the rows `shown` names.
pub(crate) fn mark_unfinished(rows: &mut [SeatRowData], lang: i32, shown: &std::collections::BTreeSet<String>) {
    let hint = Lexicon::of(lang).os_restore_unfinished;
    for r in rows.iter_mut().filter(|r| shown.contains(&r.member)) {
        let mut lines: Vec<&str> = r.note.lines().collect();
        lines.insert(usize::from(r.fork).min(lines.len()), hint);
        r.note = lines.join("\n");
    }
}

/// Mark the seats this node is behind on (`status.behind`), unless their
/// history is already being fetched.
pub(crate) fn mark_behind(rows: &mut [SeatRowData], lang: i32, behind: &[String]) {
    let hint = Lexicon::of(lang).os_behind;
    for r in rows.iter_mut().filter(|r| !r.fetching && behind.contains(&r.member)) {
        r.note = if r.note.is_empty() { hint.to_string() } else { format!("{}\n{hint}", r.note) };
    }
}

/// Mark the seats whose history this node waits for from the start, and
/// those whose hold names a remedy.
pub(crate) fn mark_held(rows: &mut [SeatRowData], lang: i32, held: &[molt_core::InboundHeld]) {
    let hint = Lexicon::of(lang).os_held;
    for r in rows {
        let row = held.iter().find(|h| h.member == r.member);
        r.fetching = row.is_some_and(|h| h.from_start);
        r.held = row.is_some_and(|h| !h.remedy.is_empty());
        if r.held {
            r.note = if r.note.is_empty() { hint.to_string() } else { format!("{}\n{hint}", r.note) };
        }
    }
}

/// How long a seat's ask for this node's seqs reads as a catch-up.
const CATCHING_UP_HERE_SECS: u64 = 60;

/// A catch-up as progress on its seat's row, in place of `behind`; and a
/// seat that asked for this node's seqs within the last minute.
pub(crate) fn mark_catch_up(
    rows: &mut [SeatRowData],
    lang: i32,
    held: &[molt_core::InboundHeld],
    seats: &[molt_core::SeatSync],
    now: u64,
) {
    let lex = Lexicon::of(lang);
    for r in rows.iter_mut().filter(|r| !r.me) {
        let mut lines: Vec<String> = r.note.lines().map(String::from).collect();
        if let Some(h) = held.iter().find(|h| h.member == r.member && h.owed_since > 0 && h.known > 0) {
            lines.retain(|l| l != lex.os_behind);
            lines.push(lex.os_catching_up.replace("{f}", &h.frontier.to_string()).replace("{k}", &h.known.to_string()));
        }
        let asked = seats.iter().find(|s| s.member == r.member).and_then(|s| s.gap_asked_at);
        if asked.is_some_and(|at| now.saturating_sub(at) < CATCHING_UP_HERE_SECS) {
            lines.push(lex.os_catching_up_here.to_string());
        }
        r.note = lines.join("\n");
    }
}

/// The seat table's rows: numbers as text, "-" where nothing is known.
/// `local` = this node's block hash by height.
pub(crate) fn seat_rows(
    seats: &[molt_core::SeatSync],
    persistent: u32,
    me: &str,
    lang: i32,
    now: u64,
    local: &HashMap<u64, String>,
) -> Vec<SeatRowData> {
    let lex = Lexicon::of(lang);
    let dash = |v: Option<u64>| v.map_or_else(|| "-".to_string(), |n| n.to_string());
    let head = seats.iter().find(|s| s.member == me).and_then(|s| s.height);
    seats
        .iter()
        .map(|s| {
            let reported = s.head_height.zip(s.head_hash.as_deref());
            let other_at = reported.and_then(|(h, hash)| {
                let ours = local.get(&h).filter(|o| !o.is_empty())?;
                (s.member != me && !ours.starts_with(hash)).then_some(h)
            });
            let mut notes = Vec::new();
            match (other_at, s.diverged) {
                (Some(h), _) => notes.push(format!("{} {h}", lex.os_other_branch_at)),
                (None, true) => notes.push(lex.os_other_branch.to_string()),
                _ => {}
            }
            if s.dup_streak > 0 {
                notes.push(lex.os_dropped.to_string());
            }
            if s.pins_floor {
                notes.push(lex.os_not_acking.to_string());
            }
            SeatRowData {
                member: s.member.clone(),
                me: s.member == me,
                active: s.last_seen != molt_core::MemberInfo::NEVER
                    && now.saturating_sub(s.last_seen) <= molt_core::MemberInfo::ONLINE_SECS,
                seen: seen_label(lang, now, s.last_seen, never_seen_label(lang)),
                height: dash(s.height),
                ahead: matches!((s.height, head), (Some(h), Some(own)) if h > own),
                signed: dash(s.signed),
                files: if persistent == 0 { "-".to_string() } else { format!("{} / {persistent}", s.files) },
                build: s.build.clone().unwrap_or_else(|| "?".to_string()),
                hash: reported
                    .filter(|(h, _)| Some(*h) == s.height)
                    .map(|(_, hash)| hash.chars().take(6).collect())
                    .unwrap_or_default(),
                fork: other_at.is_some() || s.diverged,
                note: notes.join("\n"),
                note_tip: if s.dup_streak > 0 { lex.os_dropped_tip.to_string() } else { String::new() },
                dropped: s.dup_streak > 0,
                fetching: false,
                held: false,
            }
        })
        .collect()
}

/// The seat `block_v2_wait` names (none for an open restore), and why in
/// the active language.
fn block_v2_waiting(lang: i32, wait: &str) -> Option<(Option<String>, String)> {
    if wait.is_empty() {
        return None;
    }
    let seat = wait.strip_suffix(" has not announced").or_else(|| wait.strip_suffix(" runs an older build"));
    let why = if lang == 1 { crate::i18n::refusal_de(wait) } else { wait.to_string() };
    Some((seat.map(str::to_string), why))
}

/// "Who decides" in the republic's own rule ("" = unknown).
pub(crate) fn who_decides(lang: i32, m: usize, n: usize) -> String {
    match (m, lang) {
        (0, _) => String::new(),
        (_, 1) => format!("{m} von {n} Mitgliedern müssen zustimmen."),
        _ => format!("{m} of {n} members must agree."),
    }
}

/// The block format row: `(state, text, tooltip)`; state 0 hidden, 1 new,
/// 2 waiting for a seat, 3 ready to switch.
pub(crate) fn block_format_row(lang: i32, governed: bool, on: bool, since: u64, wait: &str) -> (i32, String, String) {
    let de = lang == 1;
    if on {
        let text = match (since, de) {
            (0, _) => "v2".to_string(),
            (h, true) => format!("v2 (seit Block {h})"),
            (h, false) => format!("v2 (since block {h})"),
        };
        return (1, text, String::new());
    }
    if !governed {
        return (0, String::new(), String::new());
    }
    match block_v2_waiting(lang, wait) {
        Some((seat, why)) => {
            let text = match (seat, de) {
                (Some(seat), true) => format!("v1 - wartet auf {seat}"),
                (Some(seat), false) => format!("v1 - waiting for {seat}"),
                (None, true) => "v1 - wartet".to_string(),
                (None, false) => "v1 - waiting".to_string(),
            };
            (2, text, why)
        }
        None => (3, if de { "v1 - bereit zum Wechsel" } else { "v1 - ready to switch" }.to_string(), String::new()),
    }
}

/// The seats whose build cannot follow the DAO, as one line ("" = none).
pub(crate) fn older_note(lang: i32, older: &[String]) -> String {
    let seats = older.join(", ");
    match (older.len(), lang == 1) {
        (0, _) => String::new(),
        (1, true) => format!("{seats} läuft mit älterem Build und kann nicht mehr folgen"),
        (_, true) => format!("{seats} laufen mit älterem Build und können nicht mehr folgen"),
        (1, false) => format!("{seats} runs an older build and can no longer follow"),
        (_, false) => format!("{seats} run an older build and can no longer follow"),
    }
}

/// The mixed-builds line, naming the seats that cannot follow, else the one
/// that holds back the block format ("" = the plain line).
pub(crate) fn builds_note(lang: i32, older: &[String], mixed: bool, since: u64, wait: &str) -> String {
    if !older.is_empty() {
        return older_note(lang, older);
    }
    if !mixed || since > 0 {
        return String::new();
    }
    let Some((Some(seat), _)) = block_v2_waiting(lang, wait) else { return String::new() };
    let lex = Lexicon::of(lang);
    if lang == 1 {
        format!("{} - {seat} hält Blockformat v2 auf", lex.os_builds_mixed)
    } else {
        format!("{} - {seat} holds back block format v2", lex.os_builds_mixed)
    }
}

/// The keys the open `set_features` votes add to `on`.
pub(crate) fn feature_votes(open: &[molt_core::ProposalView], on: &[String]) -> Vec<String> {
    let text = |p: &molt_core::ProposalView, k: &str| p.payload.get(k).and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
    let mut keys: Vec<String> = open
        .iter()
        .filter(|p| p.state == molt_core::ProposalState::Proposed && text(p, "op") == "set_features")
        .flat_map(|p| text(p, "value").split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .filter(|k| !on.contains(k))
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// A `set_features` vote that turns on `block-v2`.
fn enables_block_v2(payload: &serde_json::Value) -> bool {
    payload.get("op").and_then(serde_json::Value::as_str) == Some("set_features")
        && payload
            .get("value")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|v| v.split_whitespace().any(|k| k == molt_core::chain::BLOCK_V2_FEATURE))
}

/// The seats' builds differ: two known versions, or an unknown beside a
/// known one.
pub(crate) fn builds_mixed(seats: &[molt_core::SeatSync]) -> bool {
    let known: std::collections::BTreeSet<&str> = seats.iter().filter_map(|s| s.build.as_deref()).collect();
    known.len() > 1 || (!known.is_empty() && seats.iter().any(|s| s.build.is_none()))
}

/// One rendered row of the Organization → Members table.
#[derive(Default)]
pub(crate) struct MemberRowData {
    pub(crate) name: String,
    /// Identity-key fingerprint ("" on unanchored/demo workspaces).
    pub(crate) id: String,
    /// Full anchored identity key, lowercase hex ("" unanchored).
    pub(crate) pk: String,
    /// Rendered "last seen" label (prose is presentation; the engine
    /// serves the numeric stamp).
    pub(crate) last: String,
    /// The real last-seen unix stamp (0 = never) — the sort key behind
    /// the rendered label.
    pub(crate) last_ts: u64,
    /// 0 = online, 1 = stale, 2 = offline/unreachable (aged from the
    /// real stamp engine-side).
    pub(crate) state: i32,
    pub(crate) uploads: i32,
    /// R4 relay-split marker, pre-built by the engine ("" = none).
    pub(crate) split: String,
    /// The LOCAL file the engine materialized for this seat's applied
    /// picture ("" = none).
    pub(crate) image: String,
    /// That file's [`avatar_cache_key`] - the stat runs in the gather
    /// pass, off the UI thread, so the row mapping only looks it up.
    pub(crate) image_key: String,
    /// The seat's applied description ("" = none).
    pub(crate) desc: String,
}

/// One rendered row of the Shared Files → Uploads table (labels are
/// pre-rendered here; the .slint side only displays).
pub(crate) struct UploadRowData {
    /// The carrying chat message id (hex) — what download-file takes.
    pub(crate) id: String,
    pub(crate) user: String,
    pub(crate) date: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) size: String,
    pub(crate) available: bool,
    /// Sharer reachable (a user-to-user transfer needs them online).
    pub(crate) online: bool,
    /// Shortened real sha256 for the cell (the full hex rides MCP).
    pub(crate) checksum: String,
    pub(crate) expires: String,
    /// Live download status label ("" = idle): "42 %" while moving,
    /// a check mark when done, a warning sign when failed.
    pub(crate) status: String,
    /// 0 idle · 1 running · 2 done · 3 failed (drives color + button).
    pub(crate) status_kind: i32,
    /// §5.5 raw availability word (relay-held / sharer-only / gone).
    pub(crate) availability: String,
    /// Share time (unix seconds) — the sort key behind the rendered `date`.
    pub(crate) ts: u64,
    /// Size in bytes — the sort key behind the rendered `size` label.
    pub(crate) bytes: u64,
    /// Link expiry (unix seconds) — the sort key behind `expires`.
    pub(crate) expires_ts: u64,
    /// The FULL sha256 hex ("" on legacy shares) — the filter/sort key
    /// behind the shortened `checksum` cell, so a pasted full checksum
    /// still finds its row.
    pub(crate) checksum_full: String,
    /// A vote pinned this share: it lists under Persistent Uploads.
    pub(crate) persistent: bool,
    /// An open persist/unpersist vote on this share, as its "n/m" ("" =
    /// none) — the row's button shows it and stays disabled meanwhile.
    pub(crate) vote: String,
    /// The same for an open delete vote, on its own button.
    pub(crate) delete_vote: String,
    /// Members holding the whole series, the sharer included (§3.4).
    pub(crate) mirrors: i32,
    /// This seat's verified pieces and the series' piece count.
    pub(crate) mirror_held: i32,
    pub(crate) mirror_of: i32,
    /// [`only_on_label`] ("" = none).
    pub(crate) only_on: String,
    /// The status cell's two bars (< 0 = none) and its tooltip.
    pub(crate) dl_own: f32,
    pub(crate) dl_sharer: f32,
    pub(crate) status_tip: String,
}

/// One chat-channel sidebar row (plain, `Send` twin of the Slint
/// `ChannelItem`). The group row's `label` stays empty — the UI substitutes
/// the localized `Strings.ch-group`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ChannelRowData {
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) icon: String,
    pub(crate) unread: i32,
    /// A topic's time left, short ("3 d"); "" for other rows.
    pub(crate) note: String,
    /// A discussion's group kind (its proposal's surface); "" = a topic.
    pub(crate) kind: String,
    /// The group this row is listed in ("" = none), or a header's own kind.
    pub(crate) group: String,
    pub(crate) header: bool,
    /// The group renders expanded.
    pub(crate) open: bool,
    /// A header's member keys, space-separated.
    pub(crate) members: String,
}

/// UI-local chat-bus state shared between the Slint callbacks and the
/// mirror task. The SELECTED channel deliberately lives here (UI-local,
/// like `nav-collapsed`) and NOT in the shared `SessionView`: the filter
/// itself runs engine-side (`ReadState { channel }`), so GUI and MCP stay
/// co-equal — each operator passes its own filter, and which channel this
/// window looks at is presentation, not shared state.
/// One row of the (re)join relay panel ([`ChatUiState::link_rows`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkRelayRow {
    pub(crate) url: String,
    pub(crate) picked: bool,
    pub(crate) block: i32,
    pub(crate) kind: i32,
}

impl LinkRelayRow {
    pub(crate) fn of(v: molt_core::relay::InviteRelayVerdict, picked: bool) -> Self {
        use molt_core::relay::{InviteRelayBlock as B, RelayKind as K};
        Self {
            picked,
            block: match v.blocked {
                None => 0,
                Some(B::NotInPool) => 1,
                Some(B::Unconfirmed) => 2,
                Some(B::ClearnetOff) => 3,
            },
            kind: match molt_core::relay::relay_kind(&v.url) {
                K::Onion => 0,
                K::Clearnet => 1,
                K::Local => 2,
            },
            url: v.url,
        }
    }
}

/// What adopting blocked relay rows takes: onion ones are added and
/// confirmed outright; the rest wait for one exposure warning.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AdoptPlan {
    pub(crate) onion: Vec<String>,
    pub(crate) exposed: Vec<String>,
    pub(crate) clearnet: bool,
    pub(crate) local: bool,
}

impl AdoptPlan {
    pub(crate) fn of(rows: &[LinkRelayRow]) -> Self {
        let mut plan = Self::default();
        for r in rows.iter().filter(|r| r.block != 0) {
            match r.kind {
                0 => plan.onion.push(r.url.clone()),
                kind => {
                    plan.clearnet |= kind == 1;
                    plan.local |= kind == 2;
                    plan.exposed.push(r.url.clone());
                }
            }
        }
        plan
    }
}

#[derive(Default)]
pub(crate) struct ChatUiState {
    /// The relays the create wizard offers — this node's dialable set, as
    /// last pushed to the picker.
    pub(crate) create_relays: Vec<String>,
    /// Relays the founder DESELECTED there. Stored as the exclusion set, not
    /// the selection, so a relay confirmed after the wizard opened is
    /// included by default — the picker narrows a set, it does not freeze one.
    pub(crate) create_relays_off: std::collections::BTreeSet<String>,
    /// The (re)join link the relay panel describes, its relays, and the
    /// ones deselected there (an exclusion set, like the create picker).
    pub(crate) link: String,
    pub(crate) link_relays: Vec<String>,
    pub(crate) link_relays_off: std::collections::BTreeSet<String>,
    /// This node's pool and clearnet switch, as last mirrored.
    pub(crate) link_pool: Vec<molt_core::relay::RelayEntry>,
    pub(crate) link_clearnet: bool,

    /// The workspace id this state belongs to — a switch resets everything
    /// (see [`ChatUiState::enter_workspace`]).
    pub(crate) workspace: String,
    pub(crate) opening: u64,
    pub(crate) drafts: HashMap<String, crate::actions::workspace::Draft>,
    /// The channel the chat pane shows; compose files new messages here.
    pub(crate) selected: ChannelRef,
    /// Whose text the chat field holds, and the others' (kept over a switch).
    pub(crate) typed_at: Option<crate::actions::chat::Place>,
    pub(crate) typed: HashMap<crate::actions::chat::Place, crate::actions::chat::Typed>,
    /// A person chose it or came to the chat, and has not left since.
    looked_at: bool,
    /// The chat was on screen at the last push.
    shown: bool,
    /// Proposal id → unix time this UI first saw it. Proposals carry no
    /// timestamp, so the patch-channel system lines interleave at this
    /// first-seen approximation (documented in `patch_system_lines`).
    pub(crate) first_seen: HashMap<u64, u64>,
    /// The discussion posts a LANDED bundle already weighed for a toast
    /// (`None` = none landed yet: the backlog never toasts).
    pub(crate) talk_seen: Option<std::collections::HashSet<molt_core::MessageId>>,
    /// Everything this UI ever learned about a proposal from `pending` —
    /// the read contract's `pending` is Proposed-only, so a sealed/closed
    /// proposal vanishes from every read and only this cache keeps its
    /// patch channel titled and stated (see [`update_known_proposals`]).
    pub(crate) proposals: HashMap<u64, KnownProposal>,
    /// Push/selection generation. Concurrent `push_surfaces` runs race
    /// last-write-wins on the Slint event loop; every selection change and
    /// every push start bumps this, and a push whose captured generation
    /// is no longer current must neither apply its bundle nor touch the
    /// bundle apply (see [`ChatUiState::begin_push`]).
    pub(crate) generation: u64,
    /// Organization → Members sort: active column ("" = roster order).
    /// Like the channel selection this is UI-LOCAL presentation state —
    /// the engine's `ReadMembers`/`ReadUploads` stay the full projections
    /// (MCP sees them unchanged); this window merely re-orders/thins the
    /// mirrored rows before pushing them into the Slint models. A
    /// workspace switch resets it with the rest of this state.
    pub(crate) members_sort: String,
    /// Members sort direction (meaningful only while `members_sort` != "").
    pub(crate) members_asc: bool,
    /// Shared Files → Uploads sort: active column ("" = engine order).
    pub(crate) uploads_sort: String,
    /// Uploads sort direction (meaningful only while `uploads_sort` != "").
    pub(crate) uploads_asc: bool,
    /// Uploads filter needle: case-insensitive substring across user,
    /// filename and (full) checksum; "" = all rows.
    pub(crate) uploads_filter: String,
    /// Current 0-based page of the paged lists, keyed `"{surface}:{list}"`
    /// (list = "pending" | "applied" | "declined", plus `"chain:history"`
    /// and the two Shared Files tables `"files:uploads"` /
    /// `"files:persistent"`); a missing key is page 0. UI-LOCAL
    /// presentation like the sorts — the engine's reads stay the full
    /// projections (MCP sees them unchanged). The stored page re-bases
    /// against the list's current length on every push
    /// ([`ChatUiState::clamp_surface_pages`]); a workspace switch resets
    /// it with the rest of this state.
    pub(crate) list_pages: HashMap<String, usize>,
    /// Seat -> when this window first saw its restore unfinished
    /// ([`settle_unfinished`]).
    pub(crate) unfinished_since: HashMap<String, u64>,
}

impl ChatUiState {
    /// Even a return to the same id invalidates the previous selection and reads.
    pub(crate) fn enter_workspace(&mut self, active: &str, opening: u64) {
        if self.workspace != active || self.opening != opening {
            // the link panel belongs to the restore screen, not the workspace
            *self = ChatUiState {
                workspace: active.to_string(),
                opening,
                drafts: std::mem::take(&mut self.drafts),
                // the epoch MOVES with the switch: a push read against the
                // previous workspace's log must not land on this one
                generation: self.generation + 1,
                link: std::mem::take(&mut self.link),
                link_relays: std::mem::take(&mut self.link_relays),
                link_relays_off: std::mem::take(&mut self.link_relays_off),
                link_pool: std::mem::take(&mut self.link_pool),
                link_clearnet: self.link_clearnet,
                // each under its own republic
                typed_at: self.typed_at.take(),
                typed: std::mem::take(&mut self.typed),
                ..ChatUiState::default()
            };
        }
    }

    /// Start one `push_surfaces` pass: take the current SELECTION EPOCH, or
    /// `None` when this push is reading for a workspace that is no longer the
    /// active one.
    ///
    /// It does NOT switch workspaces — [`ChatUiState::enter_workspace`] does,
    /// from the session mirror, which is ordered by the event stream. Letting
    /// each push switch on its own session copy meant a push that read the
    /// session before an open could re-enter the state as "no workspace"
    /// after it, discard the good push's bundle and land its own empty one:
    /// the empty chat on a first open.
    ///
    /// It deliberately does NOT bump. It used to, so that concurrent pushes
    /// resolved newest-wins — and that starved the chat pane: `push_surfaces`
    /// issues `MarkChannelRead` when the channel on screen has unread
    /// messages, the engine event that causes starts the next push, and the
    /// push already reading then threw its finished bundle away. Opening a
    /// chat with anything unread hit that every time: the pane stayed empty
    /// until some later burst of events happened to leave one push
    /// unoverlapped.
    ///
    /// Two pushes for the SAME selection read the same engine state and
    /// build the same bundle, so letting both land costs nothing. What must
    /// never land is a bundle read for a selection (or workspace) the user
    /// has since left — and that is exactly what the epoch tracks.
    pub(crate) fn begin_push(&self, active: &str) -> Option<u64> {
        (self.workspace == active).then_some(self.generation)
    }

    /// Select a channel. The bump invalidates every in-flight push: a
    /// bundle read for the previous selection must not land on — or mark
    /// read — the fresh one.
    pub(crate) fn select(&mut self, channel: ChannelRef) {
        self.selected = channel;
        self.generation += 1;
        self.looked_at = true;
    }

    /// A person opened the chat with this channel in it.
    pub(crate) fn come_to(&mut self) {
        self.looked_at = true;
    }

    /// [`Self::select`] on behalf of a `ui_action`.
    pub(crate) fn select_for_agent(&mut self, channel: ChannelRef) {
        let stays = self.looked_at && self.shown && self.selected == channel;
        self.select(channel);
        self.looked_at = stays;
    }

    /// Notes whether the chat is `on` screen; whether a person looks at the
    /// selected channel.
    pub(crate) fn on_screen(&mut self, on: bool) -> bool {
        // a click may be here before its surface is
        if self.shown && !on {
            self.looked_at = false;
        }
        self.shown = on;
        on && self.looked_at
    }

    /// Whether the push stamped `gen` still describes the selection on
    /// screen; a stale push skips its apply closure.
    pub(crate) fn is_current(&self, gen: u64) -> bool {
        self.generation == gen
    }

    /// Click on a Members header column: toggle-or-switch the sort. The
    /// generation bump stales every in-flight push (its bundle carries the
    /// previous order).
    pub(crate) fn sort_members_by(&mut self, column: &str) {
        toggle_sort(&mut self.members_sort, &mut self.members_asc, column);
        self.generation += 1;
    }

    /// Click on an Uploads header column: toggle-or-switch the sort.
    pub(crate) fn sort_uploads_by(&mut self, column: &str) {
        toggle_sort(&mut self.uploads_sort, &mut self.uploads_asc, column);
        self.reset_upload_pages();
        self.generation += 1;
    }

    /// The founder's pick as URLs — filled by the caller from the dialable
    /// set minus the deselected ones. Empty = no explicit choice.
    pub(crate) fn create_pick(&self) -> Vec<String> {
        if self.create_relays_off.is_empty() {
            return Vec::new();
        }
        self.create_relays
            .iter()
            .filter(|u| !self.create_relays_off.contains(*u))
            .cloned()
            .collect()
    }

    /// A new link starts the relay panel over; the same link keeps its picks.
    pub(crate) fn set_link(&mut self, link: &str, relays: Vec<String>) {
        if self.link != link {
            self.link = link.to_string();
            self.link_relays_off.clear();
        }
        self.link_relays = relays;
    }

    pub(crate) fn set_link_pool(&mut self, pool: Vec<molt_core::relay::RelayEntry>, clearnet: bool) {
        self.link_pool = pool;
        self.link_clearnet = clearnet;
    }

    /// The link's relays with this node's verdict: `block` 0 usable ·
    /// 1 not in pool · 2 unconfirmed · 3 clearnet off; `kind` 0 onion ·
    /// 1 clearnet · 2 local.
    pub(crate) fn link_rows(&self) -> Vec<LinkRelayRow> {
        molt_core::relay::diagnose_invite_relays(&self.link_relays, &self.link_pool, self.link_clearnet)
            .into_iter()
            .map(|v| {
                let picked = v.blocked.is_none() && !self.link_relays_off.contains(&v.url);
                LinkRelayRow::of(v, picked)
            })
            .collect()
    }

    /// Flip a usable relay's pick; a blocked one has nothing to flip.
    pub(crate) fn toggle_link_relay(&mut self, url: &str) {
        if !self.link_rows().iter().any(|r| r.url == url && r.block == 0) {
            return;
        }
        if !self.link_relays_off.remove(url) {
            self.link_relays_off.insert(url.to_string());
        }
    }

    /// The pick to send with a join/recovery from `link`. Empty = no
    /// explicit choice: nothing deselected, or a link other than the one
    /// the panel describes. `None` = deselections left nothing to dial;
    /// sending empty then would dial what the user turned off.
    pub(crate) fn link_pick(&self, link: &str) -> Option<Vec<String>> {
        if link != self.link || self.link_relays_off.is_empty() {
            return Some(Vec::new());
        }
        let pick: Vec<String> =
            self.link_rows().into_iter().filter(|r| r.picked).map(|r| r.url).collect();
        (!pick.is_empty()).then_some(pick)
    }

    /// The picker's rows: every dialable relay, with whether it is chosen.
    pub(crate) fn create_pick_rows(&self) -> Vec<(String, bool)> {
        self.create_relays
            .iter()
            .map(|u| (u.clone(), !self.create_relays_off.contains(u)))
            .collect()
    }

    /// Refresh the offered set from the session's dialable pool, dropping any
    /// exclusion for a relay that is no longer offered.
    ///
    /// **No epoch bump**, and that is the fix for the empty chat on a first
    /// open. The epoch is the SELECTION epoch: it stales a surfaces bundle
    /// that was read for a channel or workspace the user has since left.
    /// The create wizard's relay picker is not in that bundle — the session
    /// mirror applies it directly — but it used to bump anyway, and opening
    /// a workspace changes the dialable pool. So the open's own bundle, nine
    /// chat rows and all, died between being gathered and being applied.
    /// Only on the FIRST open, because the pool only changes once, which is
    /// exactly how the user described it.
    pub(crate) fn set_create_relays(&mut self, dialable: Vec<String>) {
        if self.create_relays == dialable {
            return;
        }
        self.create_relays_off.retain(|u| dialable.contains(u));
        self.create_relays = dialable;
    }

    /// Flip one relay's pick in the create wizard. No epoch bump either, for
    /// the same reason: the picker is applied by the session mirror, not
    /// carried by a surfaces bundle.
    pub(crate) fn toggle_create_relay(&mut self, url: String) {
        if !self.create_relays_off.remove(&url) {
            self.create_relays_off.insert(url);
        }
    }

    /// Set the uploads filter needle (typed, or pre-filled by the Members
    /// table's uploads-jump).
    pub(crate) fn set_uploads_filter(&mut self, needle: String) {
        self.uploads_filter = needle;
        self.reset_upload_pages();
        self.generation += 1;
    }

    /// Both Shared Files tables back to page 1. A re-filtered or re-sorted
    /// list is a NEW list - page 3 of the old one means nothing.
    fn reset_upload_pages(&mut self) {
        for list in ["uploads", "persistent"] {
            self.list_pages.remove(&format!("files:{list}"));
        }
    }

    /// Step a paged proposal-outcome list by `delta` pages (the pager's
    /// prev/next). Below the first page clamps at zero; the upper bound is
    /// enforced at push time ([`ChatUiState::clamp_list_page`] — only the
    /// push knows the list's current length). The generation bump stales
    /// every in-flight push (its bundle carries the previous page).
    pub(crate) fn page_list_by(&mut self, surface: &str, list: &str, delta: i32) {
        let page = self.list_pages.entry(format!("{surface}:{list}")).or_insert(0);
        *page = page.saturating_add_signed(delta as isize);
        self.generation += 1;
    }

    /// Re-base a stored page against the list's CURRENT length and return
    /// the effective 0-based page. The clamp writes back, so the next
    /// prev/next steps from the page the user actually sees — not from a
    /// stale out-of-range value a shrunk list left behind.
    pub(crate) fn clamp_list_page(&mut self, surface: &str, list: &str, len: usize) -> usize {
        let key = format!("{surface}:{list}");
        let stored = self.list_pages.get(&key).copied().unwrap_or(0);
        let (_, _, page, _) = page_slice(len, stored, LIST_PAGE_SIZE);
        if page != stored {
            self.list_pages.insert(key, page);
        }
        page
    }

    /// Re-base ALL of one surface's paged lists against their CURRENT
    /// lengths and record the effective pages under `"{surface}:{list}"`.
    /// The list of lists is the contract with `mirror.rs`, which slices
    /// exactly these: one missing here would still slice for the display
    /// but keep stepping from a page the user cannot see.
    pub(crate) fn clamp_surface_pages(
        &mut self,
        surface: &str,
        snap: &SurfaceSnapshot,
        out: &mut HashMap<String, usize>,
    ) {
        for (list, len) in [
            ("pending", snap.pending.len()),
            ("applied", snap.applied.len()),
            ("declined", snap.declined.len()),
        ] {
            out.insert(
                format!("{surface}:{list}"),
                self.clamp_list_page(surface, list, len),
            );
        }
    }

    /// Split the filtered+sorted uploads into the two Shared Files tables
    /// (the persist vote decides), then re-base each table's stored page
    /// against ITS OWN length, so the two page apart. Same contract as
    /// [`ChatUiState::clamp_surface_pages`]: `mirror.rs` slices exactly
    /// these keys.
    pub(crate) fn split_uploads(
        &mut self,
        uploads: Vec<UploadRowData>,
        out: &mut HashMap<String, usize>,
    ) -> (Vec<UploadRowData>, Vec<UploadRowData>) {
        let (persistent, temporary): (Vec<UploadRowData>, Vec<UploadRowData>) =
            uploads.into_iter().partition(|u| u.persistent);
        for (list, len) in [("uploads", temporary.len()), ("persistent", persistent.len())] {
            out.insert(format!("files:{list}"), self.clamp_list_page("files", list, len));
        }
        (temporary, persistent)
    }
}
#[derive(Default)]
pub(crate) struct SurfaceData {
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) gated: bool,
    pub(crate) log: Vec<LogLineData>,
    pub(crate) pending: Vec<ProposalRowData>,
    /// Pending proposals this node already approved (the rest of `pending`
    /// still wait on this node's vote — the approvals table shows the split).
    pub(crate) pending_voted: usize,
    /// Declined proposals against this surface (total, for the status strip).
    pub(crate) denied: usize,
    /// The declined proposals still inside the display-retention window —
    /// the Declined view empties on the same rhythm as the group chat.
    pub(crate) declined: Vec<ProposalRowData>,
    /// The applied history as decision rows (newest first): the Accepted
    /// table — proposal-backed rows carry their sealed block's voters,
    /// legacy rows (id -1) only their title. Parallel to the gated `log`.
    pub(crate) accepted: Vec<ProposalRowData>,
    /// Memory only: how many documents the engine-folded base holds, and
    /// its revision. The TREE itself is read paged now (§4.10) - this is
    /// the signal that it MOVED, not the content.
    pub(crate) wiki_docs: u64,
    pub(crate) wiki_rev: u64,
    /// K6: bytes held / bytes committed while the folded base is fetched.
    pub(crate) wiki_base_pending: Option<(u64, u64)>,    /// Memory only: an open proposal writes `ontology.yaml`.
    pub(crate) schema_open: bool,
}
#[derive(Default)]
pub(crate) struct LogLineData {
    /// Stable message id, 32-char hex ("" on legacy entries without one —
    /// such rows must never offer id-requiring actions, see the `id != ""`
    /// guards in the .slint files: the UI must not fake success).
    pub(crate) id: String,
    pub(crate) lead: String,
    pub(crate) text: String,
    pub(crate) when: String,
    pub(crate) quote: i32,
    /// Quoted message by stable id ("" = none / legacy numeric quote).
    pub(crate) quote_id: String,
    /// A UI-synthesized governance line (patch channels, P8): quiet
    /// styling, no author, no actions.
    pub(crate) system: bool,
    /// A wake notice of this node (a system line with a hide control).
    pub(crate) wake: bool,
    pub(crate) quote_label: String,
    /// Reply-indent depth (0 = no quote; 1/2 alternate between NEIGHBORING
    /// quote groups of different targets, so stacked replies to different
    /// questions stop reading as one thread) — annotate_chat_log fills it.
    pub(crate) quote_indent: i32,
    pub(crate) deleted_by: String,
    pub(crate) first: bool,
    pub(crate) own: bool,
    pub(crate) alt: bool,
    pub(crate) mine_emoji: String,
    pub(crate) reactions: Vec<ReactionData>,
    /// Read receipts, shown ONLY on the local member's OWN messages (the
    /// sender wants to know it arrived): one dot per other member, green once
    /// they have read it, yellow until then. Empty on incoming messages,
    /// legacy/system rows, and tombstones. Display is additionally gated on
    /// the local read-receipts switch in the .slint (symmetric hide).
    pub(crate) receipts: Vec<ReceiptData>,
    pub(crate) has_file: bool,
    pub(crate) file_name: String,
    pub(crate) file_meta: String,
    pub(crate) file_available: bool,
    /// The proposal this applied-log row came from (the snapshot's parallel
    /// id track) — the 💬 jump into its discussion channel. `None` on chat
    /// rows, system lines and rows of unknown origin (legacy dumps): those
    /// must offer no jump (feedback honesty, like the `id != ""` guards).
    pub(crate) proposal_id: Option<u64>,
    /// The seat's operator who wrote it ("" = not said), as shown.
    pub(crate) op: String,
    pub(crate) op_agent: bool,
    /// The body split at ``` fences; empty = no fence.
    pub(crate) segs: Vec<ChatSegData>,
}
/// One piece of a chat body: prose, or a fenced code block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatSegData {
    pub(crate) text: String,
    pub(crate) code: bool,
}
pub(crate) struct ReactionData {
    pub(crate) emoji: String,
    pub(crate) count: i32,
    pub(crate) mine: bool,
}
pub(crate) struct ReceiptData {
    /// The member this dot represents.
    pub(crate) name: String,
    /// Whether they have confirmed reading (green) or not yet (yellow).
    pub(crate) read: bool,
}
/// One member post of a vote's discussion, as its card previews it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TalkLineData {
    pub(crate) who: String,
    pub(crate) text: String,
    pub(crate) when: String,
}

/// `Default` = "no decision selected": the compact panel above a chat needs
/// an empty row when the selected channel is not a decision at all, and the
/// panel itself is gated on `selected_org` so the empty one never renders.
#[derive(Default, Clone)]
pub(crate) struct ProposalRowData {
    pub(crate) id: i32,
    pub(crate) text: String,
    pub(crate) approvals: i32,
    pub(crate) threshold: i32,
    /// Ist-Stand / Soll-Stand display pair ("" = hidden line).
    pub(crate) current: String,
    pub(crate) proposed: String,
    /// set_image / remove_image: the card renders the current picture and
    /// links the proposed image (its bytes ride the payload).
    pub(crate) image_op: bool,
    /// A pending set_image's embedded bytes (base64; "" otherwise) — the
    /// preview decodes them locally on every member's device.
    pub(crate) img_b64: String,
    /// set_charter: long Ist/Soll texts render capped + scrollable.
    pub(crate) charter_op: bool,
    /// wiki_patch: the proposed value IS a raw git patch — monospace,
    /// capped + scrollable.
    pub(crate) patch_op: bool,
    /// A pending `task_ops` package: the card opens it on the board.
    pub(crate) board_op: bool,
    /// The request or message it decides, the Consulate's or Diplomacy's
    /// ("" = none).
    pub(crate) request: String,
    pub(crate) dip_op: bool,
    /// A Diplomacy vote's own part.
    pub(crate) dip: crate::diplomacy::CardPart,
    pub(crate) wallet_init: bool,
    /// set_relays: the vote card renders the pool DIFF instead of the
    /// generic Ist/Soll pair — one row per union member, marked
    /// kept/added/removed (`RELAY_ROW_*`). Empty = not a relay op.
    pub(crate) relay_changes: Vec<(i32, String)>,
    /// Per-member stance in roster order (0 open · 1 approved · 2 declined).
    pub(crate) votes: Vec<(String, i32)>,
    /// Who proposed it ("" = unknown).
    pub(crate) by: String,
    /// Who declined it ("" = not declined) + the human "when" label.
    pub(crate) declined_by: String,
    pub(crate) declined_when: String,
    /// WHEN the vote was decided, for the decided-votes table: the apply
    /// stamp of an accepted row, the decline stamp of a rejected one,
    /// `"-"` when the record carries none.
    pub(crate) decided_when: String,
    /// The READING member's own stance (0 open · 1 approved · 2 declined):
    /// a cast stance grays the vote buttons — clickable OR grayed, never
    /// click-then-refusal (story 2026-08-09).
    pub(crate) my_vote: i32,
    /// Whether the READING member proposed it (engine `ProposalView.mine`)
    /// — the "pull back" button's visibility gate.
    pub(crate) mine: bool,
    /// The supersede walk retired it (base moved) — labeled "superseded",
    /// never "declined by" (no vote was cast).
    pub(crate) superseded: bool,
    /// The vote ended by APPLYING — an applied patch's changes live in
    /// the base, so the card never offers the rescue.
    pub(crate) applied: bool,
    /// The proposer pulled it back — "pulled back", never "declined by".
    pub(crate) withdrawn: bool,
    /// Unread messages in this proposal's discussion channel (the 💬
    /// button's badge); 0 = caught up.
    pub(crate) unread: i32,
    /// The discussion's latest member posts (pending cards only).
    pub(crate) talk: Vec<TalkLineData>,
    /// Why approve is grayed ("" = approvable): a vault deposit this seat
    /// has not verified yet (spec §7).
    pub(crate) blocked: String,
    /// Why `blocked` holds, as the mark's tooltip ("" = none).
    pub(crate) blocked_tip: String,
    /// A files vote this seat can never approve (`ProposalView::moot`).
    pub(crate) moot: bool,
    /// A restore card this seat holds, as its line ("" = not held).
    pub(crate) hold: String,
    /// Held for `seat still active`, not lifted here yet.
    pub(crate) can_override: bool,
    /// The override's confirm line: the seat and its last sighting.
    pub(crate) hold_note: String,
    /// A board package: a pending card's acts and advisories, an applied void's reason.
    pub(crate) notes: String,
    /// The notes say it would void, or did.
    pub(crate) notes_bad: bool,
}

impl SurfacesBundle {
    pub(crate) async fn confirm_read(self) {
        if let Some((reader, commands)) = self.after_display {
            for cmd in commands {
                let _ = reader.execute(cmd).await;
            }
        }
    }
}

pub(crate) fn shown_mark(channel: &ChannelRef, snap: &SurfaceSnapshot) -> Option<Command> {
    let ids = snap.read_mark.as_ref()?;
    Some(Command::MarkChannelRead {
        channel: channel.clone(), up_to: ids.last()?.to_string(), read_mark: Some(ids.clone()),
    })
}

/// Read status + every surface snapshot into a bundle the window can apply.
///
/// `None` = nothing to render: no session, or this pass is reading for a
/// workspace/selection the user has since left.
///
/// The chat surface is read TWICE: once unfiltered (channel enumeration and
/// quote teasers are whole-log concerns — a quote may point across
/// channels), and once through the engine's channel filter for the
/// displayed log. Filtering client-side would break co-equality with MCP,
/// so the filter deliberately rides `ReadState { channel }`.
///
/// Deliberately free of the window: every decision this layer makes lives
/// here, so a test can make them without a display (`gui_tests`).
pub(crate) async fn gather_surfaces(
    wallet: &WalletHandle,
    chat_ui: &Arc<Mutex<ChatUiState>>,
) -> Option<(u64, SurfacesBundle)> {
    // the chat-bus UI state is per-workspace: bind it to the active id so
    // a workspace switch drops the previous selection/unread/first-seen
    // (the language rides along — a SetLanguage emits a Full session
    // change, which re-runs this push, so the nav labels stay live)
    // The chat is ONE window (`Surface::Chat` has a single view), so the GUI
    // never narrows the read: `ReadState { view: None }` IS the General
    // pane. The engine's `view` axis survives for the agent-facing "unread"
    // slice, which is deliberately not somewhere a human navigates.
    let (active_ws, opening, lang, chat_on_screen, mark_read_active, groups_open) = match wallet.execute(Command::ReadSession).await {
        Ok(Reply::Session(s)) => (
            s.active_workspace.clone(),
            s.workspace_opening,
            i32::from(s.language == "de"),
            s.surface == Surface::Chat,
            // only auto-confirm reads when the chat surface is on screen AND
            // this node's read receipts are enabled (off = reveal nothing, so
            // do not even issue the no-op'd command)
            s.surface == Surface::Chat && s.settings.read_receipts,
            s.settings.discussion_groups_open.clone(),
        ),
        _ => return None,
    };
    // one bundle is one republic's: a switch in between refuses the rest
    let wallet = &wallet.for_workspace(&active_ws);
    let mirror = match wallet.execute(Command::ReadMirror).await {
        Ok(Reply::Mirror(m)) => Some(m),
        _ => None,
    };
    let (member, threshold_badge, mut org_stats, seat_src) = match wallet.execute(Command::Status).await {
        Ok(Reply::Status(s)) => (
            s.member,
            format!("{}-of-{}", s.threshold, s.members.len()),
            OrgStats {
                // the literal epoch (not file_date_label(0): a negative-UTC
                // timezone would render ts 0 as 1969-12-31)
                founded: if s.founded_ts == 0 {
                    "1970-01-01".to_string()
                } else {
                    file_date_label(s.founded_ts)
                },
                image: s.image,
                retention_days: i32::try_from(s.chat_retention_days).unwrap_or(7),
                thread_retention_days: i32::try_from(s.thread_retention_days).unwrap_or(7),
                chain_governed: s.chain_governed,
                relays: s.relays,
                missing_relays: s
                    .missing_relays
                    .into_iter()
                    .map(|v| LinkRelayRow::of(v, false))
                    .collect(),
                features: s.features,
                vault_enable: s.vault_enable,
                rotation_wait: s.vault_rotation_wait,
                bots_wait: s.consulate_bots_wait,
                feature_votes: Vec::new(),
                consulate_mode: s.consulate_mode,
                diplomacy_mode: s.diplomacy_mode,
                diplomacy_waiting: crate::diplomacy::waiting(&s.effects_waiting),
                threshold: s.threshold,
                seats_n: s.members.len(),
                vault_few_members: {
                    let n = u8::try_from(s.members.len()).unwrap_or(u8::MAX);
                    let m = u8::try_from(s.threshold).unwrap_or(u8::MAX);
                    molt_core::majority::threshold_is_majority(m, n)
                        && n < molt_core::majority::VAULT_MIN_SEATS
                },
                below_majority: s.below_majority,
                image_budget: s.image_budget,
                mirror_on: mirror.as_ref().map_or(true, |m| m.on),
                mirror_quota: mirror.as_ref().map_or(molt_core::MIRROR_QUOTA_DEFAULT, |m| m.quota),
                mirror_used: mirror.as_ref().map_or(0, |m| m.used),
                mirror_dir: mirror.as_ref().map(|m| m.dir.clone()).unwrap_or_default(),
                // rendered once the language is known, below
                seats: Vec::new(),
                builds_mixed: false,
                builds_older: s.chain_lag.older,
                builds_note: String::new(),
                bv2_state: 0,
                bv2_text: String::new(),
                bv2_tip: String::new(),
                bv2_who: format!("{}:{}", s.threshold, s.members.len()),
                bv2_since: s.chain_sync.block_v2_since,
                bv2_on: s.chain_sync.block_v2,
                bv2_wait: s.chain_sync.block_v2_wait.clone(),
                fork_lines: Vec::new(),
                branch_rows: Vec::new(),
                relay_refusals: s.relay_refusals,
                relay_caps: s.relay_size.relay_caps,
                effects: s.effects_waiting.len(),
                effects_wait: s.chain_sync.final_wait.clone(),
                effects_other_branch: s.chain_sync.final_wait_diverged.clone(),
                effects_releasable: effects_releasable(&s.effects_waiting, release_refused(s.evicted, &s.chain_sync)),
                effects_line: String::new(),
                cut_wait: s.chain_sync.cut_wait.clone(),
                cut_line: String::new(),
                final_kept: s.chain_sync.final_kept.clone(),
                final_kept_line: String::new(),
            },
            (s.seats, s.persistent_files, s.inbound_held, s.behind),
        ),
        _ => return None,
    };
    // stamp this push BEFORE the surface reads: any selection change or
    // newer push from here on makes this pass stale, and a stale pass must
    // not land its bundle (concurrent pushes
    // otherwise race last-write-wins and can revert a fresh selection)
    let Some((my_gen, selected, looked_at)) = chat_ui
        .lock()
        .ok()
        .filter(|s| s.opening == opening)
        .and_then(|mut s| Some((s.begin_push(&active_ws)?, s.selected.clone(), s.on_screen(chat_on_screen))))
    else {
        // this push read the session for a workspace that is no longer the
        // active one — its bundle would describe the wrong log
        return None;
    };
    // without a person the marks are nobody's: the engine refuses them where
    // the text is withheld from agents
    let reader = if looked_at { wallet.clone() } else { wallet.for_caller(molt_engine::Caller::Internal) };
    let full_chat = match wallet
        .execute(Command::ReadState {
            surface: Surface::Chat,
            channel: None,
            // whole-log concerns (channel enumeration, quote teasers):
            // deliberately no view filter — a quote may point across the
            // today/archive boundary like it may across channels
            view: None,
        })
        .await
    {
        Ok(Reply::State(snap)) => Some(snap),
        _ => None,
    };
    // the Members and Uploads tables ride the same push: the engine's
    // ReadMembers / ReadUploads (the projections the MCP tools of the same
    // name read)
    let members: Vec<MemberRowData> = match wallet.execute(Command::ReadMembers).await {
        Ok(Reply::Members { members: rows }) => rows
            .into_iter()
            .map(|m| MemberRowData {
                name: m.member,
                id: m.id,
                pk: m.identity_pk,
                last: seen_label(lang, unix_now(), m.last_seen, never_seen_label(lang)),
                last_ts: m.last_seen,
                state: i32::from(m.presence),
                uploads: i32::try_from(m.uploads).unwrap_or(i32::MAX),
                split: m.split,
                image_key: avatar_cache_key(&m.image),
                image: m.image,
                desc: m.description,
            })
            .collect(),
        _ => Vec::new(),
    };
    let upload_now = u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0);
    let uploads: Vec<UploadRowData> = match wallet.execute(Command::ReadUploads).await {
        Ok(Reply::Uploads { uploads: rows }) => rows
            .into_iter()
            .map(|u| {
                let cell = crate::download_status::status_cell(lang, u.download.as_deref(), u.serving.as_ref(), upload_now);
                UploadRowData {
                persistent: u.persistent,
                vote: String::new(),
                delete_vote: String::new(),
                mirrors: i32::try_from(u.mirrors).unwrap_or(i32::MAX),
                mirror_held: i32::try_from(u.mirror_held).unwrap_or(i32::MAX),
                mirror_of: i32::try_from(u.mirror_of).unwrap_or(i32::MAX),
                only_on: only_on_label(lang, &u.only_on),
                id: u.id.to_string(),
                user: u.member,
                date: file_date_label(u.ts),
                name: u.name,
                kind: u.kind,
                size: file_size_label(u.size),
                available: u.available,
                online: u.online,
                checksum: u
                    .checksum
                    .get(..10)
                    .map(|s| format!("{s}…"))
                    .unwrap_or_default(),
                expires: expires_label(lang, upload_now, u.expires_ts, u.available),
                ts: u.ts,
                bytes: u.size,
                expires_ts: u.expires_ts,
                availability: u.availability,
                checksum_full: u.checksum,
                status: cell.label,
                status_kind: cell.kind,
                dl_own: cell.own,
                dl_sharer: cell.sharer,
                status_tip: cell.tip,
            }})
            .collect(),
        _ => Vec::new(),
    };
    let mut snaps: Vec<(Surface, SurfaceSnapshot)> = Vec::new();
    for sf in Surface::ALL {
        // charter feature gating: a disabled optional surface gets NO nav
        // row (hidden, not greyed) — the engine-side twin refuses selecting
        // it, so hidden and refused are one verdict
        if sf.is_charter_feature()
            && !org_stats.features.iter().any(|f| f == sf.as_str())
        {
            continue;
        }
        let channel = (sf == Surface::Chat).then(|| selected.clone());
        // the displayed chat log follows the selected sub-view: General
        // shows the younger half of the retention window, Archive the
        // older half — filtered engine-side, same as the channel
        let view: Option<String> = None;
        if let Ok(Reply::State(snap)) = wallet
            .execute(Command::ReadState { surface: sf, channel, view })
            .await
        {
            snaps.push((sf, snap));
        }
    }
    if let Some((_, org)) = snaps.iter().find(|(sf, _)| *sf == Surface::Organization) {
        org_stats.feature_votes = feature_votes(&org.pending, &org_stats.features);
    }
    // a Consulate or Diplomacy switched off has no pane: the vote that
    // switches it on stands beside the feature list
    let mut diplomacy_off = None;
    for (mode, surface) in [(org_stats.consulate_mode, Surface::Consulate), (org_stats.diplomacy_mode, Surface::Diplomacy)] {
        if mode != Some(molt_core::consulate::ModeValue::Off) {
            continue;
        }
        let read = Command::ReadState { surface, channel: None, view: None };
        if let Ok(Reply::State(off)) = wallet.execute(read).await {
            if surface == Surface::Diplomacy {
                diplomacy_off = Some(off.clone());
            }
            add_votes_while_off(&mut snaps, off);
        }
    }
    let diplomacy = match snaps.iter().find(|(sf, _)| *sf == Surface::Diplomacy).map(|(_, s)| s).or(diplomacy_off.as_ref()) {
        Some(snap) if org_stats.diplomacy_mode.is_some() => crate::diplomacy::gather(wallet, lang, &org_stats, snap).await,
        _ => crate::diplomacy::Facts::default(),
    };
    let bots = org_stats.features.iter().any(|f| f == molt_core::chain::CONSULATE_BOTS_FEATURE);
    let mut customers_open = 0;
    if bots {
        let ask = Command::ConsulateCustomers { bot: None, after: None, search: String::new() };
        if let Ok(Reply::ConsulateCustomers(v)) = wallet.execute(ask).await {
            customers_open = v.open;
        }
    }
    let key_loss = diplomacy.loss(lang, (org_stats.threshold, org_stats.seats_n));
    // D2 read-receipts trigger: while the chat surface is the one on screen,
    // confirm the loaded messages of the selected channel as read — every
    // message not mine, live, human, with a real id, and not already read by
    // me. One batched MarkRead; the engine no-ops it when read receipts are
    // disabled locally or nothing is fresh, so firing on every chat refresh is
    // safe and idempotent (a repeat filters to empty → no re-broadcast).
    if !chat_ui.lock().ok()?.is_current(my_gen) {
        return None;
    }
    let mut marks = Vec::new();
    if mark_read_active {
        if let Some((_, chat_snap)) = snaps.iter().find(|(sf, _)| *sf == Surface::Chat) {
            let fresh: Vec<molt_core::MessageId> = chat_messages(chat_snap)
                .into_iter()
                .filter(|m| {
                    !m.id.is_nil()
                        && m.kind.is_user()
                        && m.deleted_by.is_none()
                        && m.from != member
                        && !m.read_by.contains(&member)
                })
                .map(|m| m.id)
                .collect();
            if !fresh.is_empty() {
                marks.push(Command::MarkRead { ids: fresh });
            }
        }
    }
    // proposal state across ALL surfaces feeds the patch channels: lazy
    // titles for the sidebar and the system lines (P8)
    let all_pending: Vec<ProposalView> = snaps
        .iter()
        .flat_map(|(_, s)| s.pending.iter().cloned())
        .collect();
    // …and the declined lists feed the cache too: a veto this UI never saw
    // pending (fresh open, other member's decline) must still title its
    // discussion channel and flag it closed
    let all_declined: Vec<ProposalView> = snaps
        .iter()
        .flat_map(|(_, s)| s.declined.iter().cloned())
        .collect();
    // the gated surfaces' applied logs — the proposal cache resolves a
    // vanished proposal's fate against them (the applied values ARE the
    // raw proposal payloads, for the chain and the legacy path alike)
    let applied_by_surface: HashMap<Surface, &[serde_json::Value]> =
        snaps.iter().filter(|(sf, _)| *sf != Surface::Chat).map(|(sf, s)| (*sf, s.applied.as_slice())).collect();
    let full_msgs = full_chat.as_ref().map(chat_messages).unwrap_or_default();
    // the engine enumerates the channels (P7): every distinct ref in the
    // log, `Group` always present — authoritative for the chat surface
    // (empty only when no chat read succeeded, i.e. nothing is open)
    let infos = full_chat
        .as_ref()
        .map(|s| s.channels.clone())
        .unwrap_or_default();
    let quotes = quote_sources(&full_msgs);
    let selected_key = channel_key(&selected);
    // A background selection may be withheld. Keep its badge until the engine confirms.
    let on_screen = chat_on_screen.then_some(&selected);
    if infos.iter().any(|i| on_screen == Some(&i.channel) && i.unread > 0) {
        if let Some((_, snap)) = snaps.iter().find(|(sf, _)| *sf == Surface::Chat) {
            marks.extend(shown_mark(&selected, snap));
        }
    }
    let engine_unread: HashMap<String, usize> = infos
        .iter()
        .map(|i| (channel_key(&i.channel), if looked_at && on_screen == Some(&i.channel) { 0 } else { i.unread }))
        .collect();
    let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0);
    // the Chain-History settings panel: every committed block, newest
    // first (co-equal read — the MCP read_chain tool serves the same)
    let chain_rows: Vec<molt_core::ChainBlockView> = match wallet.execute(Command::ReadChain).await
    {
        Ok(Reply::Chain { blocks, .. }) => blocks,
        _ => Vec::new(),
    };
    let chain_len = chain_rows.len();
    let local_heads: HashMap<u64, String> =
        chain_rows.iter().filter(|b| !b.hash.is_empty()).map(|b| (b.height, b.hash.clone())).collect();
    org_stats.seats = seat_rows(&seat_src.0, seat_src.1, &member, lang, unix_now(), &local_heads);
    mark_held(&mut org_stats.seats, lang, &seat_src.2);
    mark_behind(&mut org_stats.seats, lang, &seat_src.3);
    mark_catch_up(&mut org_stats.seats, lang, &seat_src.2, &seat_src.0, unix_now());
    let flagged: Vec<String> = seat_src.0.iter().filter(|s| s.restore_unfinished).map(|s| s.member.clone()).collect();
    let shown = chat_ui
        .lock()
        .map(|mut st| settle_unfinished(&mut st.unfinished_since, &flagged, unix_now()))
        .unwrap_or_default();
    mark_unfinished(&mut org_stats.seats, lang, &shown);
    org_stats.builds_mixed = !org_stats.builds_older.is_empty() || builds_mixed(&seat_src.0);
    (org_stats.bv2_state, org_stats.bv2_text, org_stats.bv2_tip) =
        block_format_row(lang, org_stats.chain_governed, org_stats.bv2_on, org_stats.bv2_since, &org_stats.bv2_wait);
    org_stats.bv2_who = org_stats
        .bv2_who
        .split_once(':')
        .and_then(|(m, n)| Some(who_decides(lang, m.parse().ok()?, n.parse().ok()?)))
        .unwrap_or_default();
    org_stats.effects_line =
        effects_line(lang, org_stats.effects, &org_stats.effects_wait, &org_stats.effects_other_branch);
    org_stats.cut_line = cut_line(lang, &member, &org_stats.cut_wait);
    org_stats.final_kept_line =
        org_stats.final_kept.as_ref().map(|k| final_kept_line(lang, &k.peer, &k.height.to_string())).unwrap_or_default();
    org_stats.builds_note = builds_note(
        lang,
        &org_stats.builds_older,
        org_stats.builds_mixed,
        u64::from(org_stats.bv2_on).max(org_stats.bv2_since),
        &org_stats.bv2_wait,
    );
    if org_stats.chain_governed {
        if let Ok(Reply::Branches(b)) = wallet.execute(Command::BranchStatus).await {
            org_stats.fork_lines = crate::branches::fork_lines(lang, &b);
            org_stats.branch_rows = crate::branches::branch_rows(lang, &b);
        }
    }
    let uploads_total = uploads.len();
    let (unread, first_seen, known, org_view, list_pages, mut uploads, mut persistent) = {
        // …and here for the same reason: this is the chat pane's own
        // bookkeeping, and losing the mirror is worse than working from a
        // state some other panic left mid-update
        let mut st = chat_ui.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !st.is_current(my_gen) {
            // a newer selection/push owns the state — observing now would
            // mis-mark the fresh channel read, and the bundle is stale
            return None;
        }
        for p in &all_pending {
            st.first_seen.entry(p.id.0).or_insert(now);
        }
        update_known_proposals(&mut st.proposals, &all_pending, &all_declined, &applied_by_surface);
        // the paged proposal-outcome lists: re-base every stored page
        // against its list's CURRENT length (a shrunk list must never
        // leave the view on a page that no longer exists), then capture
        // the effective pages for the bundle. Chat's log is the chat
        // pane — never paged here.
        let mut list_pages: HashMap<String, usize> = HashMap::new();
        for (sf, s) in &snaps {
            if *sf == Surface::Chat {
                continue; // the chat log IS the pane — full scrollback, never paged
            }
            st.clamp_surface_pages(sf.as_str(), s, &mut list_pages);
        }
        list_pages.insert(
            "chain:history".to_string(),
            st.clamp_list_page("chain", "history", chain_len),
        );
        // the Uploads tables' presentation pass (UI-local, like the channel
        // selection): thin by the filter needle, order by the active sort,
        // then split into the two tables - each pages on its OWN filtered
        // length. The engine's ReadUploads projection stays untouched.
        let mut rows = filter_uploads(uploads, &st.uploads_filter);
        sort_uploads(&mut rows, &st.uploads_sort, st.uploads_asc);
        let (uploads, persistent) = st.split_uploads(rows, &mut list_pages);
        (
            engine_unread,
            st.first_seen.clone(),
            st.proposals.clone(),
            (
                st.members_sort.clone(),
                st.members_asc,
                st.uploads_sort.clone(),
                st.uploads_asc,
                st.uploads_filter.clone(),
            ),
            list_pages,
            uploads,
            persistent,
        )
    };
    // the Members table's presentation pass - same rule, the engine's
    // ReadMembers projection stays the full, untouched truth
    let (members_sort, members_asc, uploads_sort, uploads_asc, uploads_filter) = org_view;
    let mut members = members;
    sort_members(&mut members, &members_sort, members_asc);
    // an open Shared Files vote marks its row on the button it belongs to
    let open_votes: HashMap<(String, bool), String> = all_pending
        .iter()
        .filter(|p| p.surface == Surface::Files)
        .filter_map(|p| {
            let id = p.payload.get("id").and_then(serde_json::Value::as_str)?;
            let delete = p.payload.get("op").and_then(serde_json::Value::as_str) == Some("delete");
            Some((
                (id.to_string(), delete),
                format!("{}/{}", p.approvals, p.threshold),
            ))
        })
        .collect();
    for u in uploads.iter_mut().chain(persistent.iter_mut()) {
        if let Some(v) = open_votes.get(&(u.id.clone(), false)) {
            u.vote = v.clone();
        }
        if let Some(v) = open_votes.get(&(u.id.clone(), true)) {
            u.delete_vote = v.clone();
        }
    }
    // titles come from the cache, so a patch channel keeps its name (and
    // its ✓/⊘ state line) after the proposal left the Proposed-only read
    let titles = known_titles(lang, &known);
    let now = crate::channels::now_secs();
    let channels = crate::channels::group_channels(
        lang,
        derive_channels(lang, &infos, &known, &unread, now),
        &groups_open,
        &channel_key(&selected),
    );
    let (selected_thread_closed, selected_thread_ends) = infos
        .iter()
        .find(|i| i.channel == selected && matches!(i.channel, ChannelRef::Topic { .. }))
        .map(|i| (i.closed, crate::channels::thread_note(lang, i, now)))
        .unwrap_or_default();
    // the group channel has no sidebar row anymore — its unread count
    // badges the Gruppe nav row instead
    let group_unread =
        i32::try_from(unread.get("group").copied().unwrap_or(0)).unwrap_or(i32::MAX);
    let selected_label = infos
        .iter()
        .find(|i| i.channel == selected && i.task.is_some() && !i.title.is_empty())
        .map_or_else(|| channel_display_label(&selected, &titles), |i| i.title.clone());
    let selected_closed = selected_channel_closed(&selected, &infos, &known);
    let selected_org = selected_channel_org(&selected, &known);
    // the panel renders from the SAME projection the Organization pane uses,
    // so the two can never drift apart. A DECIDED vote is in neither the
    // pending nor the declined read, but its discussion stays a selectable
    // read-only view — the header must carry the decided card, so the
    // lookup falls back to the full proposal list (an empty default card
    // here was the reported half-page "Proposal:" wreck, 2026-08-09)
    let selected_decision = match &selected {
        ChannelRef::Patch { id } => {
            let live = all_pending
                .iter()
                .chain(all_declined.iter())
                .find(|p| p.id == *id)
                .map(|p| {
                    let mut row = proposal_row(lang, p);
                    if p.state == molt_core::ProposalState::Proposed {
                        if p.surface == Surface::Diplomacy {
                            crate::diplomacy::dress(lang, &mut row, p, &diplomacy);
                        }
                        crate::diplomacy::warn_restore(&mut row, p, &key_loss);
                    }
                    row
                });
            match live {
                Some(row) => row,
                None => match wallet.execute(Command::ReadProposal { id: id.0 }).await {
                    Ok(Reply::Proposals { proposals, .. }) => proposals
                        .first()
                        .map(|p| {
                            // A decided discussion opened after restart has no cached host yet.
                            if let Ok(mut st) = chat_ui.lock() {
                                if st.is_current(my_gen) {
                                    use crate::channels::KnownFate;
                                    st.proposals.entry(p.id.0).or_insert_with(|| KnownProposal {
                                        surface: p.surface,
                                        payload: p.payload.clone(),
                                        approvals: p.approvals,
                                        threshold: p.threshold,
                                        fate: match p.state {
                                            molt_core::ProposalState::Applied => KnownFate::Applied,
                                            molt_core::ProposalState::Rejected => KnownFate::Closed,
                                            molt_core::ProposalState::Proposed => {
                                                KnownFate::Pending
                                            }
                                        },
                                    });
                                }
                            }
                            proposal_row(lang, p)
                        })
                        .unwrap_or_default(),
                    _ => ProposalRowData::default(),
                },
            }
        }
        _ => ProposalRowData::default(),
    };
    let talk = talk_previews(lang, &full_msgs);
    let talk_feed_now = full_chat
        .as_ref()
        .map(|_| talk_feed(lang, &full_msgs, on_screen, &all_pending, &member));
    let ctx = ChatViewCtx {
        selected,
        proposals: all_pending,
        known,
        first_seen,
        quotes,
        roster: members.iter().map(|m| m.name.clone()).collect(),
    };
    let vault = snaps
        .iter()
        .find(|(sf, _)| *sf == Surface::Vault)
        .and_then(|(_, snap)| snap.vault.clone());
    let purse = match snaps.iter().find(|(sf, _)| *sf == Surface::Wallet) {
        Some((_, snap)) => snap.wallet.as_deref().cloned(),
        None => match wallet
            .execute(Command::ReadState { surface: Surface::Wallet, channel: None, view: None })
            .await
        {
            Ok(Reply::State(snap)) => snap.wallet.map(|v| *v),
            _ => None,
        },
    };
    let workflow = snaps
        .iter()
        .find(|(sf, _)| *sf == Surface::Quests)
        .and_then(|(_, snap)| snap.board.as_ref()?.get("workflow"))
        .cloned()
        .unwrap_or_default();
    let board = snaps
        .iter()
        .find(|(sf, _)| *sf == Surface::Quests)
        .map(|(_, snap)| crate::board::parse_view(snap.board.as_ref()));
    let board_pending = snaps
        .iter()
        .filter(|(sf, _)| *sf == Surface::Quests)
        .flat_map(|(_, snap)| &snap.pending)
        .filter(|p| p.payload.get("op").and_then(serde_json::Value::as_str) == Some(molt_core::board_fold::OP))
        .map(|p| (p.id.0, p.payload.clone()))
        .collect();
    let mut surfaces: Vec<SurfaceData> = snaps
        .iter()
        .map(|(sf, snap)| {
            surface_data(
                lang,
                *sf,
                snap,
                &member,
                (*sf == Surface::Chat).then_some(&ctx),
                &unread,
                &talk,
            )
        })
        .collect();
    for (tab, (_, snap)) in surfaces.iter_mut().zip(&snaps) {
        crate::diplomacy::dress_tab(lang, tab, snap, &diplomacy);
        for row in &mut tab.pending {
            if let Some(p) = snap.pending.iter().find(|p| p.id.0 as i32 == row.id) {
                crate::diplomacy::warn_restore(row, p, &key_loss);
            }
        }
    }
    if bots {
        for (tab, (_, snap)) in surfaces.iter_mut().zip(&snaps).filter(|(_, (sf, _))| *sf == Surface::Consulate) {
            crate::customers::dress(wallet, &Lexicon::of(lang), &mut tab.pending, &snap.pending).await;
        }
    }
    let selected_undiscussed = surfaces
        .iter()
        .find(|s| s.key == "chat")
        .is_some_and(|s| s.log.iter().all(|l| l.system));
    let decided = |sf: Surface| snaps.iter().find(|(s, _)| *s == sf).map_or(&[][..], |(_, s)| s.accepted.as_slice());
    let key_facts = crate::consulate::keys::Facts::of(
        decided(Surface::Consulate),
        vault.as_ref(),
        decided(Surface::Vault),
        snaps.iter().find(|(s, _)| *s == Surface::Vault).map_or(&[][..], |(_, s)| s.declined.as_slice()),
    );
    let bundle = SurfacesBundle {
        after_display: (!marks.is_empty()).then_some((reader, marks)),
        key_facts,
        lang,
        chain_rows,
        member,
        threshold_badge,
        surfaces,
        customers_open,
        channels,
        selected_key,
        selected_label,
        selected_closed,
        selected_thread_closed,
        selected_thread_ends,
        selected_org,
        selected_decision,
        members,
        uploads,
        persistent,
        uploads_total,
        members_sort,
        members_asc,
        uploads_sort,
        uploads_asc,
        uploads_filter,
        list_pages,
        org_stats,
        group_unread,
        selected_undiscussed,
        talk: talk_feed_now,
        vault,
        wallet: purse,
        workspace: active_ws.clone(),
        board,
        workflow,
        board_pending,
        diplomacy,
    };
    // A close and reopen mid-read leaves the id unchanged but mixes two openings.
    if !matches!(wallet.execute(Command::ReadSession).await, Ok(Reply::Session(s)) if s.workspace_opening == opening) {
        return None;
    }
    tracing::debug!(
        ws = %active_ws,
        gen = my_gen,
        channel = %bundle.selected_key,
        chat_rows = bundle
            .surfaces
            .iter()
            .find(|s| s.key == "chat")
            .map_or(0, |s| s.log.len()),
        "ui: bundle gathered"
    );
    Some((my_gen, bundle))
}

/// Puts the votes that can pass while the Consulate or Diplomacy is off (the
/// engine's `require_op`) under Organization.
pub(crate) fn add_votes_while_off(snaps: &mut [(Surface, SurfaceSnapshot)], off: SurfaceSnapshot) {
    if let Some((_, org)) = snaps.iter_mut().find(|(sf, _)| *sf == Surface::Organization) {
        let passes = |p: &molt_core::ProposalView| {
            if p.surface == Surface::Diplomacy {
                return molt_core::diplomacy::check(&p.payload).is_ok_and(|op| op.passes_off());
            }
            matches!(p.payload.get("op").and_then(serde_json::Value::as_str), Some("mode" | "key_revoke"))
        };
        org.pending.extend(off.pending.into_iter().filter(passes));
    }
}

/// Whether the Shared Files nav row exists: something is shared, the
/// surface is on screen, or a vote (open or decided) is on record - an
/// open persist on a share that just aged out must stay reachable.
pub(crate) fn files_row_visible(uploads_total: usize, on_screen: bool, has_votes: bool) -> bool {
    uploads_total > 0 || on_screen || has_votes
}

/// Project one surface snapshot into plain display data. `me` is the local
/// member handle — it marks own messages and the own reaction pill.
/// `chat_ctx` is `Some` for the chat surface only.
pub(crate) fn surface_data(
    lang: i32,
    sf: Surface,
    snap: &SurfaceSnapshot,
    me: &str,
    chat_ctx: Option<&ChatViewCtx>,
    unread: &HashMap<String, usize>,
    talk: &HashMap<u64, Vec<TalkLineData>>,
) -> SurfaceData {
    // the 💬 badge: unread entries in a proposal's discussion channel
    let badge = |row: ProposalRowData| -> ProposalRowData {
        let n = unread
            .get(&format!("patch:{}", row.id))
            .copied()
            .unwrap_or(0);
        ProposalRowData {
            unread: i32::try_from(n).unwrap_or(i32::MAX),
            ..row
        }
    };
    // a vault payload's title needs the view (a grant names its deposit,
    // a deposit is a replace when the slot already holds a version)
    let vault = (sf == Surface::Vault).then_some(snap.vault.as_ref()).flatten();
    let applied_titles: Vec<String> = snap
        .applied
        .iter()
        .enumerate()
        .map(|(i, v)| {
            vault
                .and_then(|ctx| vault_title(lang, v, ctx, applied_replaces(&snap.applied[..i], v)))
                .unwrap_or_else(|| title_on(lang, sf.as_str(), v))
        })
        .collect();
    let mut log: Vec<LogLineData> = if sf == Surface::Chat {
        let msgs = chat_messages(snap);
        // the retention window ("delete chat after N days") is ENGINE
        // semantics now — the read already arrives filtered, identically
        // for the GUI and an MCP agent (co-equality)
        let roster = chat_ctx.map(|c| c.roster.as_slice()).unwrap_or(&[]);
        let pairs: Vec<(u64, LogLineData)> = msgs
            .iter()
            .map(|m| (m.ts, chat_line(lang, m, me, roster)))
            .collect();
        let system = match chat_ctx.map(|c| &c.selected) {
            Some(ChannelRef::Patch { id }) => {
                let ctx = chat_ctx.expect("checked above");
                patch_system_lines(lang, id.0, &ctx.proposals, &ctx.known, &ctx.first_seen)
            }
            _ => Vec::new(),
        };
        merge_by_time(pairs, system)
    } else {
        snap.applied
            .iter()
            .enumerate()
            .map(|(i, _)| LogLineData {
                text: applied_titles[i].clone(),
                quote: -1,
                first: true,
                // the id track is positionally parallel to `applied`; a
                // pre-id peer's snapshot has an empty/short track → None
                proposal_id: snap.applied_ids.get(i).copied().flatten(),
                ..LogLineData::default()
            })
            .collect()
    };
    let no_quotes = HashMap::new();
    annotate_chat_log(&mut log, chat_ctx.map_or(&no_quotes, |c| &c.quotes));
    let pending: Vec<ProposalRowData> = snap
        .pending
        .iter()
        .map(|p| {
            let row = proposal_row(lang, p);
            let text = vault
                .and_then(|ctx| vault_title(lang, &p.payload, ctx, pending_replaces(ctx, &p.payload)));
            let blocked = vault.and_then(|v| vault_vote_block(v, p.id.0)).map(|r| crate::i18n::localize_vault_refusal(lang, &r));
            let (notes, notes_bad) = if p.surface == Surface::Consulate {
                crate::consulate::op_notes(lang, &p.payload, &snap.applied)
            } else {
                (row.notes.clone(), row.notes_bad)
            };
            let row = ProposalRowData {
                notes,
                notes_bad,
                blocked: blocked.unwrap_or_else(|| row.blocked.clone()),
                talk: talk.get(&p.id.0).cloned().unwrap_or_default(),
                ..row
            };
            badge(match text {
                Some(text) => ProposalRowData { text, ..row },
                None => row,
            })
        })
        .collect();
    // the Declined view empties on the chat-retention rhythm — engine
    // semantics too (the read arrives pre-filtered on declined_at)
    let declined: Vec<ProposalRowData> = snap
        .declined
        .iter()
        .map(|p| badge(proposal_row(lang, p)))
        .collect();
    // the Accepted table: the applied history in apply order (newest
    // first), each proposal-backed row carrying the voters its sealed
    // block proves; a row of unknown origin (legacy dump) still shows,
    // just without votes or a discussion jump. Gated surfaces only — a
    // chat surface's applied entries are its messages, never table rows.
    let accepted: Vec<ProposalRowData> = if snap.gated {
        let by_id: HashMap<u64, &molt_core::ProposalView> =
            snap.accepted.iter().map(|p| (p.id.0, p)).collect();
        snap.applied
            .iter()
            .enumerate()
            .rev()
            .map(|(i, payload)| {
                match snap
                    .applied_ids
                    .get(i)
                    .copied()
                    .flatten()
                    .and_then(|id| by_id.get(&id))
                {
                    Some(p) => ProposalRowData {
                        text: applied_titles[i].clone(),
                        ..proposal_row(lang, p)
                    },
                    None => ProposalRowData {
                        id: -1,
                        text: applied_titles[i].clone(),
                        // a table CELL: the compact summary when the payload
                        // carries one AS A STRING, else the value's first
                        // line — keyed on string-ness, not key presence (a
                        // foreign payload's `"summary": null` must fall
                        // through, not blank the cell), and never multi-line
                        // (a git patch dump burst the row)
                        proposed: payload
                            .get("summary")
                            .and_then(serde_json::Value::as_str)
                            .or_else(|| {
                                payload.get("value").and_then(serde_json::Value::as_str)
                            })
                            .unwrap_or_default()
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string(),
                        // no record behind it, so no stamp either
                        decided_when: "-".to_string(),
                        ..ProposalRowData::default()
                    },
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    SurfaceData {
        key: sf.as_str().to_string(),
        name: surface_name(lang, sf).to_string(),
        gated: snap.gated,
        log,
        pending,
        pending_voted: snap.pending.iter().filter(|p| p.approved_by_me).count(),
        denied: snap.denied,
        declined,
        accepted,
        wiki_docs: snap.wiki_docs,
        wiki_rev: snap.wiki_rev,
        wiki_base_pending: snap.wiki_base_pending.map(|p| (p.have, p.size)),
        schema_open: sf == Surface::Memory && snap.pending.iter().any(|p| crate::wiki_bridge::proposes_schema(&p.payload)),
    }
}

/// Project one chain block into its Chain-History row — titles render in
/// the ACTIVE language from the payload's op placeholder, exactly like the
/// applied logs (language-neutral wire, localized display).
pub(crate) fn chain_row(lang: i32, r: &molt_core::ChainBlockView) -> ChainRow {
    let de = lang == 1;
    let (kind, title) = match r.kind.as_str() {
        "genesis" => (
            strings_pick(de, "Founding", "Gründung"),
            r.payload.as_str().unwrap_or_default().to_string(),
        ),
        "membership" => (
            strings_pick(de, "Membership", "Mitgliedschaft"),
            r.payload.as_str().unwrap_or_default().to_string(),
        ),
        "checkpoint" => (
            strings_pick(de, "Checkpoint (compacted)", "Checkpoint (kompaktiert)"),
            format!(
                "{} {}",
                strings_pick(de, "state up to block", "Zustand bis Block"),
                r.payload.as_u64().unwrap_or(0)
            ),
        ),
        // applied: the payload IS the proposal payload — op-placeholder title
        _ => (String::new(), title_on(lang, &r.surface, &r.payload)),
    };
    ChainRow {
        height: if r.height == 0 && r.kind == "applied" {
            strings_pick(de, "- (before the cut)", "- (vor dem Schnitt)")
        } else {
            format!("#{}", r.height)
        }
        .into(),
        kind: kind.into(),
        surface: if r.surface.is_empty() {
            String::new()
        } else {
            Surface::parse(&r.surface)
                .map(|sf| surface_name(lang, sf).to_string())
                .unwrap_or_else(|| r.surface.clone())
        }
        .into(),
        title: title.into(),
        signers: r.signers.join(", ").into(),
    }
}

/// Project one proposal view into the card row the GUI renders — shared by
/// the pending and the declined list.
/// The Slint projection of one [`ProposalRowData`].
///
/// A free function rather than a per-surface closure: the compact decision
/// panel above a chat renders the SAME row the Organization pane does, and
/// two conversions would be two things to keep in step.
/// One INDEX row of the decided-votes table (Accepted / Declined).
///
/// The same projection as the card's, with the value flattened to a single
/// line: a seat description is typed into a multi-line box, so its value can
/// carry newlines — rendered verbatim they make a 40px table row three lines
/// tall and paint over the neighbouring rows. The table is an index (one line
/// per decision); the full text lives behind the discussion jump.
pub(crate) fn to_decided_row(p: &ProposalRowData) -> ProposalRow {
    ProposalRow {
        current: one_line(&p.current).into(),
        proposed: one_line(&p.proposed).into(),
        notes: one_line(&p.notes).into(),
        ..to_proposal_row(p)
    }
}

/// Collapse every run of whitespace — newlines included — into one space.
pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn to_proposal_row(p: &ProposalRowData) -> ProposalRow {
    ProposalRow {
        id: p.id,
        text: p.text.clone().into(),
        approvals: p.approvals,
        threshold: p.threshold,
        current: p.current.clone().into(),
        proposed: p.proposed.clone().into(),
        image_op: p.image_op,
        img_b64: p.img_b64.as_str().into(),
        charter_op: p.charter_op,
        patch_op: p.patch_op,
        board_op: p.board_op,
        request: p.request.as_str().into(),
        dip_op: p.dip_op,
        dip: crate::DiplomacyCard {
            fingerprint: p.dip.fingerprint.as_str().into(),
            claims: p.dip.claims.as_str().into(),
            original: p.dip.original.as_str().into(),
            text: p.dip.text.as_str().into(),
            json: p.dip.json.as_str().into(),
            hidden: p.dip.hidden,
            outside_hidden: p.dip.outside_hidden,
            check: p.dip.check.clone(),
            files: ModelRc::new(VecModel::from(p.dip.files.clone())),
        },
        relay_op: !p.relay_changes.is_empty(),
        relay_changes: ModelRc::new(VecModel::from(
            p.relay_changes
                .iter()
                .map(|(sign, url)| RelayChange {
                    sign: *sign,
                    url: url.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )),
        votes: ModelRc::new(VecModel::from(
            p.votes
                .iter()
                .map(|(member, vote)| MemberVoteMark {
                    member: member.as_str().into(),
                    vote: *vote,
                })
                .collect::<Vec<_>>(),
        )),
        declined_by: p.declined_by.clone().into(),
        by: p.by.as_str().into(),
        declined_when: p.declined_when.clone().into(),
        decided_when: p.decided_when.clone().into(),
        my_vote: p.my_vote,
        mine: p.mine,
        superseded: p.superseded,
        applied: p.applied,
        withdrawn: p.withdrawn,
        unread: p.unread,
        talk: ModelRc::new(VecModel::from(
            p.talk
                .iter()
                .map(|t| crate::TalkLine {
                    who: t.who.as_str().into(),
                    text: t.text.as_str().into(),
                    when: t.when.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )),
        blocked: p.blocked.as_str().into(),
        blocked_tip: p.blocked_tip.as_str().into(),
        moot: p.moot,
        hold: p.hold.as_str().into(),
        can_override: p.can_override,
        hold_note: p.hold_note.as_str().into(),
        notes: p.notes.as_str().into(),
        notes_bad: p.notes_bad,
    }
}

/// Row markers of the set_relays vote card (`RelayChange.sign`).
pub(crate) const RELAY_ROW_KEPT: i32 = 0;
pub(crate) const RELAY_ROW_ADDED: i32 = 1;
pub(crate) const RELAY_ROW_REMOVED: i32 = 2;

/// The set_relays vote card's diff: both pools are space-separated URL
/// lists, the rows are the union — current pool in its own order marked
/// kept/removed, then the additions in proposal order. Duplicates
/// collapse; the strings stay verbatim (the engine canonicalizes at
/// propose). An EMPTY proposed pool yields no rows — the engine folds such
/// an edit as a no-op, so a diff promising removals would be a
/// sign-what-you-see lie; the card falls back to the generic pair.
///
/// Format coupling, deliberate: `proposed` is the op's wire format, but
/// `current` re-splits `change_summary`'s space-joined DISPLAY string
/// (`ProposalView.current`) — if that join ever changes shape, these rows
/// silently go bogus. The gui test pins the wiring.
pub(crate) fn relay_pool_diff(current: &str, proposed: &str) -> Vec<(i32, String)> {
    let cur: Vec<&str> = {
        let mut seen = std::collections::HashSet::new();
        current
            .split_whitespace()
            .filter(|u| seen.insert(*u))
            .collect()
    };
    let new: Vec<&str> = {
        let mut seen = std::collections::HashSet::new();
        proposed
            .split_whitespace()
            .filter(|u| seen.insert(*u))
            .collect()
    };
    if new.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<(i32, String)> = cur
        .iter()
        .map(|u| {
            let sign = if new.contains(u) {
                RELAY_ROW_KEPT
            } else {
                RELAY_ROW_REMOVED
            };
            (sign, (*u).to_string())
        })
        .collect();
    rows.extend(
        new.iter()
            .filter(|u| !cur.contains(*u))
            .map(|u| (RELAY_ROW_ADDED, (*u).to_string())),
    );
    rows
}

/// L10: the retention pair travels as a MACHINE value ("30"); the unit
/// renders here, in the active language — a legacy payload that still
/// carries "30 days" is normalized by taking its leading number.
pub(crate) fn retention_value(lang: i32, raw: &str) -> String {
    let n = raw.split_whitespace().next().unwrap_or(raw);
    if n.parse::<u64>().is_err() {
        return raw.to_string();
    }
    if lang == 1 {
        format!("{n} Tage")
    } else {
        format!("{n} days")
    }
}

/// The decided-votes table's date cell: an accepted vote's apply stamp,
/// a rejected one's decline stamp, `"-"` when the record carries neither
/// (a legacy dump, a superseded patch, a pull-back). ABSOLUTE, never the
/// relative tail - a fixed column elides the date away first.
fn decided_stamp(p: &molt_core::ProposalView) -> String {
    let ts = if p.state == molt_core::ProposalState::Applied {
        p.applied_at
    } else {
        p.declined_at
    };
    if ts == 0 {
        "-".to_string()
    } else {
        stamp_label(ts)
    }
}

pub(crate) fn proposal_row(lang: i32, p: &molt_core::ProposalView) -> ProposalRowData {
    let lex = Lexicon::of(lang);
    let outside_moot = p.moot.as_deref().and_then(|m| match p.surface {
        Surface::Consulate => Some(crate::i18n::localize_consulate_moot(lang, m)),
        Surface::Diplomacy => Some(crate::i18n::localize_diplomacy_moot(lang, m)),
        _ => None,
    });
    let op = p
        .payload
        .get("op")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let (notes, notes_bad) = if p.surface == Surface::Wallet && op == "wallet_init" {
        // approving the card is this seat's consent to the run (design §3.3)
        (crate::wallet::consent_notes(lang), false)
    } else if op == "set_features"
        && p.payload.get("value").and_then(serde_json::Value::as_str)
            .is_some_and(|v| v.split_whitespace().any(|k| k == molt_core::chain::VAULT_ROTATION_FEATURE))
    {
        (lex.feat_vault_recovery.to_string(), true)
    } else if enables_block_v2(&p.payload) {
        (Lexicon::of(lang).os_bv2_card.to_string(), false)
    } else if p.sole_files > 0 {
        let template = if p.sole_files == 1 { lex.pc_sole_file } else { lex.pc_sole_files };
        let seat = p.payload.get("member").and_then(serde_json::Value::as_str).unwrap_or_default();
        (template.replace("{n}", &p.sole_files.to_string()).replace("{s}", seat), true)
    } else {
        board_notes(lang, p)
    };
    ProposalRowData {
        id: p.id.0 as i32,
        text: title_on(lang, p.surface.as_str(), &p.payload),
        approvals: p.approvals as i32,
        threshold: p.threshold as i32,
        current: if op == "set_chat_retention" || op == "set_thread_retention" {
            retention_value(lang, &p.current)
        } else {
            p.current.clone()
        },
        proposed: if op == "set_chat_retention" || op == "set_thread_retention" {
            retention_value(lang, &p.proposed)
        } else if p.proposed.is_empty()
            && p.payload.get("bytes_b64").and_then(serde_json::Value::as_str).is_some_and(|b| !b.is_empty())
        {
            // an unnamed picture still needs a card label and a save name
            "image".to_string()
        } else {
            p.proposed.clone()
        },
        // a member picture rides the org logo's card: inline preview and
        // the save path, both driven off the payload's bytes
        image_op: matches!(
            op,
            "set_image" | "remove_image" | "set_member_image" | "remove_member_image"
        ),
        img_b64: p
            .payload
            .get("bytes_b64")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        charter_op: op == "set_charter",
        patch_op: op == "wiki_patch",
        board_op: op == molt_core::board_fold::OP,
        request: match p.surface {
            Surface::Consulate => crate::consulate::root_of(&p.payload),
            Surface::Diplomacy => crate::diplomacy::root_of(&p.payload),
            _ => None,
        }
        .unwrap_or_default(),
        dip_op: p.surface == Surface::Diplomacy,
        dip: crate::diplomacy::CardPart::default(),
        wallet_init: p.surface == Surface::Wallet && op == "wallet_init",
        relay_changes: match op {
            "set_relays" => relay_pool_diff(&p.current, &p.proposed),
            // the feature vote reuses the set-diff rows; keys render as
            // their display labels — one vocabulary with the nav and the
            // wizard. A "removed" verdict is remapped to KEPT: the union
            // fold can never remove, and `current` is recomputed live, so a
            // racing enable would otherwise paint an impossible red minus
            // on a governance card (review 2026-08-12).
            "set_features" => relay_pool_diff(&p.current, &p.proposed)
                .into_iter()
                .map(|(sign, key)| {
                    let label = crate::labels::feature_name(lang, &key);
                    (if sign == RELAY_ROW_REMOVED { RELAY_ROW_KEPT } else { sign }, label)
                })
                .collect(),
            _ => Vec::new(),
        },
        votes: p
            .votes
            .iter()
            .map(|v| {
                let stance = match v.vote {
                    molt_core::VoteState::Open if v.held => 3,
                    molt_core::VoteState::Open => 0,
                    molt_core::VoteState::Approved => 1,
                    molt_core::VoteState::Declined => 2,
                };
                (v.member.clone(), stance)
            })
            .collect(),
        declined_by: p.declined_by.clone(),
        by: p.by.clone(),
        declined_when: if p.declined_at > 0 {
            when_label(lang, p.declined_at)
        } else {
            String::new()
        },
        decided_when: decided_stamp(p),
        my_vote: if p.declined_by_me {
            2
        } else if p.approved_by_me {
            1
        } else {
            0
        },
        mine: p.mine,
        superseded: p.superseded,
        applied: p.state == molt_core::ProposalState::Applied,
        withdrawn: p.withdrawn,
        unread: 0, // filled by the caller where the unread map is at hand
        talk: Vec::new(),
        blocked: match p.moot {
            Some(_) => lex.pc_moot.to_string(),
            None if p.surface == Surface::Consulate && crate::consulate::by_seats(&p.payload) => lex.bo_by_seats.to_string(),
            None => String::new(),
        },
        blocked_tip: match p.moot.as_deref() {
            Some("gone") => lex.pc_moot_gone,
            Some("expired") => lex.pc_moot_expired,
            Some("deleted") => lex.pc_moot_deleted,
            Some("persistent") => lex.pc_moot_persistent,
            Some("no_vault") => lex.pc_moot_no_vault,
            Some(_) if outside_moot.is_some() => outside_moot.as_deref().unwrap_or_default(),
            Some(other) => other,
            None => "",
        }
        .to_string(),
        moot: p.moot.is_some(),
        hold: restore_hold_line(lang, p.hold.as_deref()),
        can_override: p.hold.as_deref() == Some(HOLD_ACTIVE) && !p.hold_overridden && !p.hold_locked,
        hold_note: hold_note(lang, p),
        notes,
        notes_bad,
    }
}

/// The engine's `seat still active` hold reason (`ProposalView::hold`).
pub(crate) const HOLD_ACTIVE: &str = "seat still active";

/// Gap 6: a held restore card's line, localized ("" = not held).
pub(crate) fn restore_hold_line(lang: i32, hold: Option<&str>) -> String {
    let lex = Lexicon::of(lang);
    match hold {
        None => String::new(),
        Some(HOLD_ACTIVE) => format!("{}{}", lex.pc_held, lex.pc_hold_active),
        Some("chain diverged") => format!("{}{}", lex.pc_held, lex.pc_hold_diverged),
        Some(other) => format!("{}{other}", lex.pc_held),
    }
}

/// Gap 6: `<seat>: last heard <ago>`, the override's confirm line.
pub(crate) fn heard_note(lang: i32, member: &str, ago: &str) -> String {
    format!("{member}: {} {ago}", Lexicon::of(lang).pc_heard)
}

fn hold_note(lang: i32, p: &molt_core::ProposalView) -> String {
    let (Some(secs), Some(member)) = (p.hold_heard_secs, p.payload.get("member").and_then(serde_json::Value::as_str))
    else {
        return String::new();
    };
    let ago = crate::labels::ago_label(lang, u32::try_from(secs / 60).unwrap_or(u32::MAX));
    heard_note(lang, member, &ago)
}

/// A board package's lines (§4.6) and whether they warn of a void.
fn board_notes(lang: i32, p: &molt_core::ProposalView) -> (String, bool) {
    if p.surface != Surface::Quests {
        return (String::new(), false);
    }
    if let Some(reason) = &p.void {
        let l = Lexicon::of(lang);
        return (format!("{}: {reason}", l.bd_void), true);
    }
    if p.payload["op"] == "workflow" {
        let mut lines = crate::actions::board::workflow::review(lang, &p.payload);
        lines.extend(p.advisories.iter().cloned());
        return (lines.join("\n"), !p.advisories.is_empty());
    }
    let bad = p.advisories.iter().any(|a| a.starts_with(molt_core::board_review::WOULD_VOID_PREFIX));
    (p.rendered.iter().chain(&p.advisories).map(String::as_str).collect::<Vec<_>>().join("\n"), bad)
}

/// A short human label for a surface transition payload: the human title
/// alone — the op code stays wire-side (nobody proposes "set_image", they
/// propose "Logo"). The op is only the fallback when a payload (e.g. a
/// minimal MCP proposal) carries no display key at all.
pub(crate) fn summarize(v: &serde_json::Value) -> String {
    if let Some(obj) = v.as_object() {
        for key in ["title", "label", "memo", "note", "text", "name", "summary"] {
            if let Some(s) = obj.get(key).and_then(serde_json::Value::as_str) {
                return s.to_string();
            }
        }
        if let Some(o) = obj.get("op").and_then(serde_json::Value::as_str) {
            return o.to_string();
        }
    }
    v.to_string()
}

/// The localized label of an Organization governance op (`None` = not a
/// governance op). These live HERE, not in the payload: the payload carries
/// only the machine `op` placeholder, so every UI renders the title in its
/// own active language (a pre-rendered string would freeze the proposer's
/// language and mix languages across the group).
fn org_op_label(lang: i32, op: &str) -> Option<&'static str> {
    Some(match (lang, op) {
        (1, "set_name") => "Name ändern",
        (_, "set_name") => "Rename",
        // short noun labels, no leading "Change …"/"… ändern" verb: a
        // proposal is a change by definition, and the sidebar channel
        // list elides anything long
        (1, "set_charter") => "Gesellschaftsvertrag",
        (_, "set_charter") => "Social contract",
        (1, "set_image") => "Logo",
        (_, "set_image") => "Logo",
        (1, "remove_image") => "Logo entfernen",
        (_, "remove_image") => "Remove logo",
        (1, "set_chat_retention") => "Chat-Löschfrist",
        (_, "set_chat_retention") => "Chat retention",
        (1, "set_thread_retention") => "Thread-Frist",
        (_, "set_thread_retention") => "Thread retention",
        (1, "set_relays") => "Relay-Pool",
        (_, "set_relays") => "Relay pool",
        // the product term in both languages (Strings.cw-features)
        (_, "set_features") => "Features",
        _ => return None,
    })
}

/// The display title of a proposal payload, in the ACTIVE language: an org
/// governance op renders from its machine placeholder via [`org_op_label`]
/// (even when a legacy payload carries a baked title in some language);
/// everything else falls back to the payload's own user content
/// ([`summarize`]).
pub(crate) fn display_title(lang: i32, v: &serde_json::Value) -> String {
    let op = v.get("op").and_then(serde_json::Value::as_str);
    if op == Some("workflow") {
        let (en, de) = match v["action"].as_str() {
            Some("publish") if v["source"].is_number() => ("Replace template", "Vorlage ersetzen"),
            Some("publish") => ("Publish template", "Vorlage veröffentlichen"),
            Some("remove") => ("Remove template", "Vorlage entfernen"),
            Some("start") => ("Start workflow", "Workflow starten"),
            Some("schedule") => ("Change schedule", "Zeitplan ändern"),
            Some("done") => ("Complete task", "Task abschließen"),
            Some("rank") => ("Change priority", "Priorität ändern"),
            Some("close") => ("Close workflow", "Workflow abschließen"),
            _ => ("Workflow", "Workflow"),
        };
        let mut parts = vec![if lang == 1 { de } else { en }.to_owned()];
        if let Some(id) = v["run"].as_u64().or_else(|| v["source"].as_u64()) {
            parts.push(format!("#{id}"));
        }
        if let Some(title) = v["design"]["title"].as_str().or_else(|| v["key"].as_str()) {
            parts.push(title.to_owned());
        }
        if let Some(result) = v["result"].as_str() {
            parts.push(result.to_uppercase());
        }
        return parts.join(" · ");
    }
    // a membership record decides about a SEAT (recovery approval design,
    // 2026-08-08) — the member's name is the title's whole point
    if let (Some(op @ ("restore_member" | "add_member")), Some(member)) =
        (op, v.get("member").and_then(serde_json::Value::as_str))
    {
        return match (lang, op) {
            (1, "restore_member") => format!("Sitz wiederherstellen: {member}"),
            (_, "restore_member") => format!("Restore seat: {member}"),
            (1, _) => format!("Sitz hinzufügen: {member}"),
            (_, _) => format!("Add seat: {member}"),
        };
    }
    // a member-profile change is about ONE seat, so the title names it.
    // These cannot go through `org_op_label` (op-only): the member lives
    // in the payload (`member_profiles_plan.md` §5)
    if let (
        Some(op @ ("set_member_image" | "remove_member_image" | "set_member_desc")),
        Some(member),
    ) = (op, v.get("member").and_then(serde_json::Value::as_str))
    {
        return match (lang, op) {
            (1, "set_member_image") => format!("Bild: {member}"),
            (_, "set_member_image") => format!("Picture: {member}"),
            (1, "remove_member_image") => format!("Bild entfernen: {member}"),
            (_, "remove_member_image") => format!("Remove picture: {member}"),
            (1, _) => format!("Beschreibung: {member}"),
            (_, _) => format!("Description: {member}"),
        };
    }
    // a Shared Files vote is about ONE share: the title names the file
    if let (Some(op @ ("persist" | "unpersist" | "delete")), Some(name)) =
        (op, v.get("name").and_then(serde_json::Value::as_str))
    {
        let by = v.get("by").and_then(serde_json::Value::as_str).unwrap_or("");
        let head = match (lang, op) {
            (1, "persist") => "Dauerhaft",
            (_, "persist") => "Persist",
            (1, "delete") => "Löschen",
            (_, "delete") => "Delete",
            (1, _) => "Befristen",
            (_, _) => "Unpersist",
        };
        return if by.is_empty() {
            format!("{head}: {name}")
        } else {
            format!("{head}: {name} · {by}")
        };
    }
    // a wiki changeset vote: localized label + the language-neutral
    // count summary the proposer's bridge baked in ("+2 -1 →1 ~34")
    if op == Some("wiki_patch") {
        let label = if lang == 1 { "Wiki-Patch" } else { "Wiki patch" };
        let summary = v.get("summary").and_then(serde_json::Value::as_str).unwrap_or("");
        return if summary.is_empty() {
            label.to_string()
        } else {
            format!("{label} ({summary})")
        };
    }
    if enables_block_v2(v) {
        return Lexicon::of(lang).os_bv2_title.to_string();
    }
    if let Some(t) = vault_title(lang, v, &VaultView::default(), false) {
        return t;
    }
    if let Some(t) = crate::wallet::op_title(lang, op) {
        return t;
    }
    if let Some(t) = crate::consulate::op_title(lang, v) {
        return t;
    }
    op.and_then(|o| org_op_label(lang, o))
        .map(str::to_string)
        .unwrap_or_else(|| summarize(v))
}

/// [`display_title`] where the surface is known: Diplomacy's switch has the
/// Consulate's payload.
pub(crate) fn title_on(lang: i32, surface: &str, v: &serde_json::Value) -> String {
    let own = (surface == Surface::Diplomacy.as_str()).then(|| crate::diplomacy::op_title(lang, v, &[])).flatten();
    own.unwrap_or_else(|| display_title(lang, v))
}

/// A vault proposal's title (D8): `deposit <name> (<kind>)`,
/// `replace <name> (<kind>)`, `grant <name> to <reader>`. A grant names
/// its deposit through `view`; `None` = not a vault op.
pub(crate) fn vault_title(
    lang: i32,
    v: &serde_json::Value,
    view: &VaultView,
    replace: bool,
) -> Option<String> {
    let lex = Lexicon::of(lang);
    let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str);
    match s("op")? {
        "deposit" if s("depositor").is_some() => {
            let head = if replace { lex.vt_t_replace } else { lex.vt_t_deposit };
            Some(format!("{head} {} ({})", s("name")?, s("kind").unwrap_or_default()))
        }
        "grant" if s("grant_id").is_some() => {
            let secret = s("secret_id").unwrap_or_default();
            let name = view
                .deposits
                .iter()
                .find(|d| d.secret_id == secret)
                .map(|d| d.name.clone())
                .or_else(|| {
                    view.grants
                        .iter()
                        .find(|g| g.secret_id == secret)
                        .map(|g| g.name.clone())
                })
                .unwrap_or_else(|| secret.chars().take(8).collect());
            Some(format!("{} {name} {} {}", lex.vt_t_grant, lex.vt_t_to, s("reader")?))
        }
        _ => None,
    }
}

/// A deposit payload's last-wins slot `(depositor, name)`.
fn deposit_slot(v: &serde_json::Value) -> Option<(&str, &str)> {
    if v.get("op")?.as_str()? != "deposit" {
        return None;
    }
    Some((v.get("depositor")?.as_str()?, v.get("name")?.as_str()?))
}

/// An applied deposit replaces when an earlier applied block filled its
/// slot.
fn applied_replaces(earlier: &[serde_json::Value], v: &serde_json::Value) -> bool {
    deposit_slot(v).is_some_and(|slot| earlier.iter().any(|e| deposit_slot(e) == Some(slot)))
}

/// A pending deposit replaces when its slot holds a committed version.
/// Spec §7: a holder approves a deposit only once its share checks and
/// the payload is here.
fn vault_vote_block(view: &VaultView, proposal: u64) -> Option<molt_core::vault::VaultRefusal> {
    use molt_core::vault::{VaultMyCheck, VaultRefusal};
    let d = view.deposits.iter().find(|d| d.proposal == Some(proposal) && !d.mine)?;
    if !d.held {
        Some(VaultRefusal::PayloadNotHeld)
    } else if d.my_check != VaultMyCheck::Ok {
        Some(VaultRefusal::NotVerified)
    } else {
        None
    }
}

fn pending_replaces(view: &VaultView, v: &serde_json::Value) -> bool {
    deposit_slot(v).is_some_and(|(depositor, name)| {
        view.deposits.iter().any(|d| {
            d.depositor == depositor
                && d.name == name
                && d.state != molt_core::vault::VaultDepositState::Pending
        })
    })
}

/// One deposit card, rendered (spec §7 card table).
pub(crate) fn vault_deposit_row(
    lex: &Lexicon,
    v: &VaultView,
    d: &molt_core::vault::VaultDepositView,
    grants: &[VaultGrantRow],
) -> VaultDepositRow {
    use molt_core::vault::{VaultComplaintStatus as C, VaultDepositState as S};
    let (state, word) = match d.state {
        S::Pending => (0, lex.vt_st_pending),
        S::Committed => (1, lex.vt_st_committed),
        S::Sealed => (2, lex.vt_st_sealed),
        S::Hardened => (3, lex.vt_st_hardened),
    };
    let committed = d.state != S::Pending;
    let complaints: Vec<VaultComplaintRow> = d
        .complaints
        .iter()
        .map(|c| {
            let (text, bad) = match c.status {
                C::Open => (lex.vt_c_open.to_string(), false),
                C::BadShare => (format!("{} {}", lex.vt_c_bad_share, d.depositor), true),
                C::False => (format!("{} {}", lex.vt_c_false, c.holder), false),
                C::Lie => (format!("{} {}", lex.vt_c_lie, d.depositor), true),
            };
            VaultComplaintRow { text: text.into(), bad }
        })
        .collect();
    let readable = if committed && d.readable_by < v.m {
        format!("{} {} {} {}", lex.vt_readable_by, d.readable_by, lex.vt_instead_of, v.m)
    } else {
        String::new()
    };
    let protection = v.rotation.as_ref().and_then(|r| r.protected.iter().find(|s| s.secret_id == d.secret_id));
    let paused = protection.is_some_and(|s| s.paused);
    let frozen = protection.is_some_and(|s| s.frozen);
    VaultDepositRow {
        secret_id: d.secret_id.as_str().into(),
        name: d.name.as_str().into(),
        kind: d.kind.as_str().into(),
        caption: format!("{} {} · {}", lex.vt_by, d.depositor, file_size_label(d.size)).into(),
        state,
        state_word: word.into(),
        verified: format!("{}/{} {}", d.verified, d.holders, lex.vt_verified_word).into(),
        readable: readable.into(),
        reseal: d.reseal || (d.mine && protection.is_some_and(|s| s.phase == molt_core::vault::rotation::RotationPhase::Scheduled)),
        protected_mode: protection.is_some(),
        paused,
        frozen,
        vote_waiting: grants.iter().any(|g| g.can_vote && g.secret_id.as_str() == d.secret_id),
        can_grant: committed && !frozen && !paused && v.base_pending.is_none(),
        can_read: !frozen && !paused && v.grants.iter().any(|g| {
            g.secret_id == d.secret_id
                && g.mine
                && g.state == molt_core::vault::VaultGrantState::Committed
        }),
        mine: d.mine,
        complaints: ModelRc::new(VecModel::from(complaints)),
    }
}

/// One grant card: the pending vote, or the audit entry
/// `name - reader - when`.
pub(crate) fn vault_grant_row(
    lang: i32,
    lex: &Lexicon,
    g: &molt_core::vault::VaultGrantView,
    pending: &[ProposalRowData],
) -> VaultGrantRow {
    use molt_core::vault::VaultGrantState as G;
    let (state, word) = match g.state {
        G::Pending => (0, lex.vt_g_pending),
        G::Committed => (1, lex.vt_g_granted),
        G::Void => (2, lex.vt_g_void),
        G::Displaced => (3, lex.vt_g_displaced),
    };
    let line = match g.at.filter(|_| g.state == G::Committed) {
        Some(at) => format!("{} - {} - {}", g.name, g.reader, when_label(lang, at)),
        None => format!("{} - {}", g.name, g.reader),
    };
    let proposal = g
        .proposal
        .filter(|_| g.state == G::Pending)
        .and_then(|id| i32::try_from(id).ok());
    let vote = proposal.and_then(|id| pending.iter().find(|p| p.id == id));
    let waiting = if !g.answers_wait.is_empty() {
        format!("{} {}", lex.vt_answers_wait, g.answers_wait.join(", "))
    } else if g.mine && g.state == G::Committed && g.answers > 0 && g.answers < g.need {
        format!("{} {}/{}", lex.vt_waiting, g.answers, g.need)
    } else {
        String::new()
    };
    let bad = if g.bad_answers.is_empty() {
        String::new()
    } else {
        format!("{} {}", lex.vt_bad_answer, g.bad_answers.join(", "))
    };
    VaultGrantRow {
        grant_id: g.grant_id.as_str().into(),
        reader: g.reader.as_str().into(),
        approvals: vote.map_or(0, |p| p.approvals),
        threshold: vote.map_or(0, |p| p.threshold),
        answers: i32::from(g.answers),
        need: i32::from(g.need),
        secret_id: g.secret_id.as_str().into(),
        line: line.into(),
        state,
        state_word: word.into(),
        dimmed: matches!(g.state, G::Void | G::Displaced),
        mine: g.mine,
        proposal: proposal.unwrap_or(-1),
        votes: vote
            .map(|p| format!("{}/{} {}", p.approvals, p.threshold, lex.vt_signed_word))
            .unwrap_or_default()
            .into(),
        can_vote: vote.is_some_and(|p| p.my_vote == 0),
        waiting: waiting.into(),
        bad: bad.into(),
    }
}

/// The deposit card's `sync_model` eq: its complaint lines by content,
/// every other field by the derive.
fn vault_deposit_eq(a: &VaultDepositRow, b: &VaultDepositRow) -> bool {
    crate::models::models_eq(&a.complaints, &b.complaints)
        && *b
            == VaultDepositRow {
                complaints: b.complaints.clone(),
                ..a.clone()
            }
}

/// Fill the vault pane from the bundle's `VaultView` (on the UI thread);
/// the rows patch in place.
pub(crate) fn apply_vault(ui: &crate::AppWindow, b: &SurfacesBundle) {
    let lex = Lexicon::of(b.lang);
    let empty = VaultView::default();
    let v = b.vault.as_ref().unwrap_or(&empty);
    ui.set_vault_real(v.real);
    ui.set_vault_m(i32::from(v.m));
    ui.set_vault_n(i32::from(v.n));
    ui.set_vault_base_pending(v.base_pending.is_some());
    let mut warning = String::new();
    let mut details = Vec::new();
    if let Some(r) = v.rotation.as_ref().filter(|_| v.real) {
        let legacy = format!("{}: {}", lex.vt_rot_legacy, r.legacy_deposits);
        if r.local_down {
            warning = lex.vt_rot_down.to_owned();
        } else {
            if !r.absent.is_empty() {
                let names: Vec<_> = r.absent.iter().map(|s| s.member.as_str()).collect();
                warning = format!("{}: {}", lex.vt_rot_absent, names.join(", "));
            }
            for seat in &r.absent {
                let stamp = crate::labels::stamp_label(seat.last_seen);
                let seen = if stamp.is_empty() { lex.wl_part_unknown } else { &stamp };
                details.push(format!("{} - {}: {seen}", seat.member, lex.vt_rot_seen));
            }
            if !r.unknown.is_empty() {
                details.push(format!("{}: {}", lex.vt_rot_unknown, r.unknown.join(", ")));
            }
        }
        if r.legacy_deposits > 0 {
            details.insert(0, legacy);
        }
        if !r.protected.is_empty() {
            use molt_core::vault::rotation::RotationPhase as Phase;
            let mut absent = std::collections::BTreeSet::new();
            let mut affected = 0;
            let mut oldest_due = u64::MAX;
            let mut insufficient = false;
            let mut checkpoint = false;
            let mut soon = false;
            let mut overdue = 0;
            for s in &r.protected {
                let due = crate::labels::stamp_label(s.due_at);
                let activated = crate::labels::stamp_label(s.activated_at);
                details.push(format!("{} · {} {} ({activated}) · {} {due}", s.name, lex.vt_rot_epoch, s.epoch, lex.vt_rot_due));
                overdue = overdue.max(s.overdue_days);
                if s.overdue_days > 0 {
                    details.push(format!("{} {}",lex.vt_rot_overdue, s.overdue_days));
                }
                if !s.cleanup_pending.is_empty() {
                    details.push(format!("{} · {}", lex.vt_rot_cleanup, s.cleanup_pending.join(", ")));
                }
                let phase = match s.phase {
                    Phase::Scheduled => {
                        soon |= s.due_at <= crate::labels::unix_now().saturating_add(14 * 86400);
                        continue;
                    }
                    Phase::Joining => lex.vt_rot_join,
                    Phase::Aborting => lex.vt_rot_abort,
                    Phase::Ready => lex.vt_rot_ready,
                    Phase::Transcript => lex.vt_rot_agree,
                    Phase::Storage => lex.vt_rot_storage,
                    Phase::Confirm => lex.vt_rot_confirm,
                    Phase::Checkpoint => lex.vt_rot_checkpoint,
                    Phase::Cleanup => lex.vt_rot_cleanup,
                };
                affected += 1;
                oldest_due = oldest_due.min(s.due_at);
                checkpoint |= s.phase == Phase::Checkpoint;
                insufficient |= s.insufficient;
                for seat in &r.absent {
                    if s.missing.contains(&seat.member) { absent.insert(seat.member.as_str()); }
                }
                details.push(format!("{phase} {}/{} · {} · {} {}", s.required.saturating_sub(s.missing.len()),
                    s.required, s.missing.join(", "), lex.vt_rot_wait, s.wait_seconds / 3600));
                if s.insufficient { details.push(lex.vt_rot_shares.to_owned()); }
            }
            let pending = affected > 0;
            if pending {
                details.insert(0, format!("{}: {affected} · {} {}", lex.vt_rot_affected,
                    lex.vt_rot_due, crate::labels::stamp_label(oldest_due)));
                details.push(lex.vt_rot_keep.to_owned());
            }
            if !r.local_down {
                warning = if !absent.is_empty() {
                    format!("{} · {}", lex.vt_rot_waiting, absent.into_iter().collect::<Vec<_>>().join(", "))
                } else if insufficient {
                    lex.vt_rot_shares.to_owned()
                } else if checkpoint {
                    lex.vt_rot_checkpoint.to_owned()
                } else if pending {
                    lex.vt_rot_online.to_owned()
                } else if soon {
                    lex.vt_rot_soon.to_owned()
                } else {
                    String::new()
                };
            }
            if overdue > 0 {
                let severity = match overdue {
                    91.. => lex.vt_rot_critical,
                    31.. => lex.vt_rot_degraded,
                    _ => lex.vt_rot_overdue,
                };
                warning = format!("{severity} {overdue} · {warning}");
            }
        }

    }
    if warning.is_empty() {
        ui.set_vault_rotation_expanded(false);
    }
    ui.set_vault_rotation_warning(warning.into());
    ui.set_vault_rotation_details(details.join("\n").into());
    let base_line = v
        .base_pending
        .map(|p| format!("{} {}/{}", lex.vt_loading, p.have, p.size))
        .unwrap_or_default();
    ui.set_vault_base_line(base_line.into());
    let pending: &[ProposalRowData] = b
        .surfaces
        .iter()
        .find(|s| s.key == "vault")
        .map_or(&[], |s| s.pending.as_slice());
    let (deposits, grants): (Vec<VaultDepositRow>, Vec<VaultGrantRow>) = if v.real {
        let grants: Vec<_> = v.grants.iter()
            .map(|g| vault_grant_row(b.lang, &lex, g, pending))
            .collect();
        let deposits = v.deposits.iter()
            .map(|d| vault_deposit_row(&lex, v, d, &grants))
            .collect();
        (deposits, grants)
    } else {
        (Vec::new(), Vec::new())
    };
    // Retain the selected deposit across refreshes by identity, never by name.
    let selected = ui.get_vault_focus();
    if !deposits.iter().any(|d| d.secret_id == selected) {
        ui.set_vault_focus(deposits.first().map(|d| d.secret_id.clone()).unwrap_or_default());
    }
    crate::models::sync_model(&ui.get_vault_deposits(), deposits, vault_deposit_eq, |m| {
        ui.set_vault_deposits(m);
    });
    sync_rows(&ui.get_vault_grants(), grants, |m| ui.set_vault_grants(m));
    let seats: Vec<String> = b.members.iter().map(|m| m.name.clone()).collect();
    crate::models::sync_strings(&ui.get_vault_seats(), &seats, |m| ui.set_vault_seats(m));
    let at = seats.iter().position(|s| *s == ui.get_vt_grant_who().as_str());
    ui.set_vt_grant_reader(at.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
}
