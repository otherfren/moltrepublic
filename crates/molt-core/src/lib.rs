// SPDX-License-Identifier: GPL-3.0-or-later

//! `molt-core`: the shared vocabulary of MoltRepublic.
//!
//! This crate defines the **one command set** that the whole system is built
//! around. Every operator of the software — a human through the GUI, or an
//! agent through the MCP interface — expresses what it wants to do as a
//! [`Command`], and observes what happened as an [`Event`]. The two frontends
//! are therefore co-equal by construction: they share this contract and neither
//! can do anything the other cannot.
//!
//! There is no I/O here. The actor that *executes* commands lives in
//! `molt-engine`; the frontends that *issue* them live in `molt-mcp` and
//! `molt-ui`. See `documents` in `../../moltrepublic-docs` for the design
//! (the generalized approval engine, R0, and the surfaces).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The republic's persistent-change chain: a single-branch, threshold-signed
/// sequence of commit blocks (the founding is block 0). See [`chain`].
pub mod board_fold;
pub mod board_marks;
pub mod board_review;
pub mod board_view;
pub mod workflow;
pub mod branch;
pub mod chain;
pub mod check;
pub mod consulate;
pub mod datetime;
pub mod diplomacy;
pub mod ext_store;
pub mod log_tail;
pub mod majority;
pub mod operator;
pub mod relay;
pub mod vault;
pub mod wake;
pub mod wallet;
pub mod wiki_fold;
pub mod wiki_patch;
pub mod wiki_refs;
pub use operator::ChatOperator;
pub use chain::{
    applied_lww_slot, approval_bytes, block_link_bytes, checkpoint_canonical_bytes, ChainBlock,
    ChainChange, CheckpointState, DroppedRun, MembershipOp, GENESIS_PREV,
};

/// A member of the republic (the holder of one threshold share). In this
/// scaffold it is just a display handle; the real per-group MLS identity is a
/// future `molt-identity` concern.
pub type MemberId = String;

/// The sole address of a workspace across the command set: 32 bytes, lowercase
/// hex (64 chars), derived from the recovery seed and the member identity
/// (`HKDF(seed, "molt-ws-id", member)` — see `molt-storage`). Display names
/// are presentation only and may repeat; the id never does.
pub type WorkspaceId = String;

/// The per-file cap every pre-mirroring config wrote unconditionally. A
/// config carrying exactly it reads as "no cap" (the file is never
/// rewritten for it), so a deliberate cap near 4 MiB uses another value.
pub const LEGACY_FILE_CAP_BYTES: u64 = 4_194_304;

/// The shared surfaces. [`Surface::Chat`] is ungated (a message changes no
/// shared state); every other surface — Organization included — changes the
/// shared state only through a threshold-approved proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    /// Who this republic is: status (with the ratified charter) and roster.
    /// Changing it (charter, name, image, chat retention) is gated like any
    /// other state change.
    Organization,
    /// Free conversation. Ungated: a message changes no shared state.
    Chat,
    /// The shared brain: versioned, cross-linked notes. Gated.
    Memory,
    /// The Robo-Scrum boards (`docs_archive/robo_scrum/robo_scrum_plan.md`). Gated.
    Quests,
    /// Sealed secrets, disclosed by threshold vote to one elected reader.
    /// Gated.
    Vault,
    /// Shared funds (Monero multisig in production). Gated.
    Wallet,
    /// The files shared into the chat: the temporary uploads table (chat
    /// messages) and the persistent one (a vote pinned the share — its
    /// identity lives in the applied block, so it outlives the message).
    /// Core (never a feature key), gated: the persist/unpersist ops. Added
    /// after checkpoint-v7 — never in [`Surface::CHECKPOINT_V7_SURFACES`].
    Files,
    /// Requests from outside by API key, answered by vote
    /// ([`consulate`]). Gated; enabled by a later vote, never at founding.
    Consulate,
    /// What this DAO agrees with other DAOs ([`diplomacy`]). Gated; enabled
    /// by a later vote, never at founding.
    Diplomacy,
}

impl Surface {
    /// Every surface, in display (= navigation) order. May grow: a surface
    /// added here reaches a checkpoint with its first applied entry (v8),
    /// never through [`Surface::CHECKPOINT_V7_SURFACES`].
    pub const ALL: [Surface; 9] = [
        Surface::Organization,
        Surface::Chat,
        Surface::Memory,
        Surface::Quests,
        Surface::Vault,
        Surface::Wallet,
        Surface::Files,
        Surface::Consulate,
        Surface::Diplomacy,
    ];

    /// The surfaces whose applied group EVERY checkpoint carries, empty or
    /// not — the set `molt-chain-checkpoint-v7` froze. FROZEN: adding to
    /// it re-hashes every cut checkpoint.
    pub const CHECKPOINT_V7_SURFACES: [Surface; 6] = [
        Surface::Organization,
        Surface::Chat,
        Surface::Memory,
        Surface::Quests,
        Surface::Vault,
        Surface::Wallet,
    ];

    /// Lowercase wire/display name.
    pub fn as_str(self) -> &'static str {
        match self {
            Surface::Organization => "organization",
            Surface::Chat => "chat",
            Surface::Memory => "memory",
            // signed bytes of every live chain: the name outlived the Kanban
            Surface::Quests => "quests",
            Surface::Vault => "vault",
            Surface::Wallet => "wallet",
            Surface::Files => "files",
            Surface::Consulate => "consulate",
            Surface::Diplomacy => "diplomacy",
        }
    }

    /// Whether changes to this surface require a threshold of approvals.
    /// Chat is the only ungated surface — a message changes no shared state.
    pub fn is_gated(self) -> bool {
        !matches!(self, Surface::Chat)
    }

    /// Whether a real engine stands behind the surface. The rest are
    /// listed (navigation order) and gated, but have no ops a proposal
    /// could carry yet - a client reads `implemented` to tell "you may
    /// not" from "there is nothing here".
    pub fn is_implemented(self) -> bool {
        matches!(
            self,
            Surface::Organization
                | Surface::Chat
                | Surface::Memory
                | Surface::Quests
                | Surface::Vault
                | Surface::Wallet
                | Surface::Files
        ) || (self == Surface::Consulate && chain::CONSULATE_READY)
            || (self == Surface::Diplomacy && diplomacy::DIPLOMACY_READY)
    }

    /// Parse a surface from its lowercase name.
    pub fn parse(s: &str) -> Option<Surface> {
        Surface::ALL.into_iter().find(|x| x.as_str() == s)
    }

    /// Whether this surface is an optional **charter feature**
    /// (`docs_archive/ritual/charter_features.md` D1): activated at founding or by a
    /// later threshold vote, never deactivated. Organization, Chat and Files
    /// are core — always on, never in a feature set.
    pub fn is_charter_feature(self) -> bool {
        !matches!(self, Surface::Organization | Surface::Chat | Surface::Files)
    }

    /// Whether a founding may ratify this surface; the rest need a vote
    /// once every seat announced the capability.
    pub fn is_founding_feature(self) -> bool {
        self.is_charter_feature() && !matches!(self, Surface::Consulate | Surface::Diplomacy)
    }

    /// The D6 legacy baseline: what a republic founded before roster-v5
    /// (`features: None`) has enabled — exactly what was usable before the
    /// gating existed (user-decided 2026-08-11). ONE definition; the engine
    /// fold and the GUI's pre-v5 rendering both read it.
    pub const LEGACY_FEATURES: [&'static str; 1] = ["memory"];

    /// Validate one proposed feature key: a core surface gets its own
    /// diagnosis (it is not "unknown", it is not optional), anything the
    /// vocabulary does not name is refused.
    fn check_feature_key(key: &str) -> Result<(), String> {
        if key == crate::chain::CHAIN_LOCK_FEATURE
            || key == crate::chain::BLOCK_V2_FEATURE
            || key == crate::chain::RANK_FEATURE
            || key == crate::chain::FINAL_HOLD_FEATURE
        {
            return Ok(());
        }
        if key == crate::chain::CONSULATE_BOTS_FEATURE {
            return Err(format!("{key}: enable it by a later vote"));
        }
        match Surface::parse(key) {
            Some(sf) if sf.is_founding_feature() => Ok(()),
            Some(sf) if sf.is_charter_feature() => Err(format!("{key}: enable it by a later vote")),
            Some(_) => Err(format!("{key} is always on")),
            None => Err(format!("unknown feature: {key}")),
        }
    }

    /// The surface's sub-views as `(key, display label)` pairs, in navigation
    /// order. The first entry is the default view. Shared vocabulary: the GUI
    /// nav and the `select_view` command validate against this same list.
    pub fn views(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Surface::Organization => &[
                ("status", "Status"),
                ("members", "Members"),
                // in-voting organization changes (charter / name / image /
                // retention); the GUI shows this entry only while non-empty
                ("pending", "Pending"),
                // the applied organization changes (the surface's applied
                // log) — every accepted vote's row, with the 💬 back-link
                // into its discussion; hidden while empty, like pending
                ("accepted", "Accepted"),
                // declined organization changes, within the display-retention
                // window; the GUI shows this entry only while non-empty too
                ("declined", "Declined"),
                // node-local, never synced: the MCP calls that reached this
                // node; the GUI lists it only while the endpoint is on
                ("mcp_log", "MCP log"),
            ],
            // "today" is the general view: everything within the chat
            // retention window (the key predates the renames and stays —
            // it is select_view's wire vocabulary)
            // ONE view: the group chat, as far back as the retention window
            // reaches. It used to be split in half by age ("today" = the
            // younger half, "archive" = the older) — an invisible cliff that
            // read as "my chat disappeared" the moment a conversation was
            // older than half a window (default: 3.5 days). The key stays
            // `today`: it is select_view's wire vocabulary.
            Surface::Chat => &[("today", "General")],
            Surface::Memory => &[
                ("brain", "Multisig-Wiki"),
                ("proposals", "Proposals"),
                ("accepted", "Accepted"),
                ("denied", "Denied"),
                // "archive" was a design mock and is REMOVED until a real
                // per-doc history design exists (shared_memory_real.md
                // WP-E) — the Accepted table is the decision history
            ],
            Surface::Quests => &[("board", "Board"), ("proposals", "Proposals")],
            Surface::Vault => &[
                ("secrets", "Secrets"),
                // access requests: a threshold vote elects ONE reader; the
                // committed grant re-seals the key shares to that member
                // alone (docs_archive/vault/vault_threshold_disclosure.md)
                ("requests", "Requests"),
                ("proposals", "Proposals"),
                ("unsealed", "Unsealed"),
            ],
            Surface::Wallet => &[
                ("balance", "Balance"),
                ("history", "History"),
                ("send", "Send"),
                ("receive", "Receive"),
                ("status", "Status"),
                ("settings", "Settings"),
            ],
            // the GUI shows the surface only while a share is listed (or
            // it is on screen); the three outcome views hide while empty,
            // exactly like Organization's
            Surface::Files => &[
                ("uploads", "Temporary Uploads"),
                ("persistent", "Persistent Uploads"),
                ("pending", "Pending"),
                ("accepted", "Accepted"),
                ("declined", "Declined"),
            ],
            Surface::Consulate => &[("requests", "Requests"), ("customers", "Customers"), ("bots", "Bots"), ("keys", "Keys"), ("proposals", "Proposals")],
            Surface::Diplomacy => {
                &[("inbox", "Inbox"), ("outbox", "Outbox"), ("talks", "Conversations"), ("proposals", "Proposals"), ("contacts", "Contacts")]
            }
        }
    }

    /// The view a surface opens on (the first of [`Surface::views`], or `""`
    /// for a surface with no sub-views — e.g. Constitution).
    pub fn default_view(self) -> &'static str {
        self.views().first().map(|v| v.0).unwrap_or("")
    }
}

/// Canonicalize a PROPOSED feature selection (`charter_features.md`): every
/// key must name an optional surface ([`Surface::is_charter_feature`] — a
/// core key gets its own diagnosis), the result is sorted + deduped. One
/// set, one byte form — the ONE rule the wizard command and the
/// `set_features` op share.
pub fn canonical_features(keys: &[String]) -> Result<Vec<String>, String> {
    for key in keys {
        Surface::check_feature_key(key)?;
    }
    let mut out = keys.to_vec();
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Verify a RECEIVED feature selection is canonical — known optional keys,
/// strictly sorted, no duplicates — without re-sorting it: the bytes are
/// (or become) threshold-signed, so a second encoding of the same set must
/// be refused, never repaired. Sign-what-you-see closes here too: a member
/// must not ratify a key its build cannot render.
pub fn verify_canonical_features(keys: &[String]) -> Result<(), String> {
    for key in keys {
        Surface::check_feature_key(key)?;
    }
    if !keys.windows(2).all(|w| w[0] < w[1]) {
        return Err("the feature set is not canonical".to_string());
    }
    Ok(())
}

/// Chat READ slices for `ReadState { view }` — a different axis from the
/// NAV views ([`Surface::views`]), and deliberately so.
///
/// `unread` is agent-facing: exactly the messages after this seat's read
/// cursor (B2). It was briefly a nav row too, and that broke the chat for a
/// human — the GUI marks the on-screen channel read on every refresh, so the
/// pane emptied itself the moment it was looked at, and the compose row
/// (gated on the general view) stayed collapsed. A slice that is empty by
/// construction is something an agent ASKS for, never somewhere a person
/// navigates to.
pub const CHAT_READ_SLICES: &[&str] = &["unread"];

/// The top-level screen the GUI is showing. This is **shared session state**:
/// it lives in the engine, not the GUI, so an MCP agent can navigate the node
/// and the GUI live-mirrors the move (and vice versa) — the same co-equal rule
/// the surfaces follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Screen {
    /// First-run choice: create / open / join / restore.
    #[default]
    Choice,
    /// Create-workspace wizard.
    Create,
    /// Open a local workspace.
    Open,
    /// Join via invite.
    Join,
    /// Restore from backup / seed.
    Restore,
    /// Settings (config editor).
    Settings,
    /// Main view (the surfaces live-mirror).
    Main,
}

impl Screen {
    /// Lowercase wire/display name.
    pub fn as_str(self) -> &'static str {
        match self {
            Screen::Choice => "choice",
            Screen::Create => "create",
            Screen::Open => "open",
            Screen::Join => "join",
            Screen::Restore => "restore",
            Screen::Settings => "settings",
            Screen::Main => "main",
        }
    }

    /// Parse a screen from its lowercase name.
    pub fn parse(s: &str) -> Option<Screen> {
        [
            Screen::Choice,
            Screen::Create,
            Screen::Open,
            Screen::Join,
            Screen::Restore,
            Screen::Settings,
            Screen::Main,
        ]
        .into_iter()
        .find(|x| x.as_str() == s)
    }
}

/// The node's editable settings, mirrored from `config.toml` at startup and
/// kept in sync with it in both directions: a save persists to the file
/// (format-preserving, atomic), an external file edit is watched, validated
/// and mirrored back into the session. The values live in the engine session
/// so the GUI and an MCP agent edit the *same* settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSettings {
    /// Start without a GUI (MCP-only).
    pub headless: bool,
    /// Per-group workspace root.
    pub workspace_dir: String,
    /// Automatically back workspaces up to an S3-compatible store.
    pub s3_backup: bool,
    /// S3 endpoint / bucket URL the automatic backup targets.
    pub s3_endpoint: String,
    /// S3 access key id.
    #[serde(default)]
    pub s3_access_key: String,
    /// S3 secret key. WRITE-ONLY (ADR-0007 keeps this): a credential no
    /// surface needs to read back — set blind through `patch_settings` or
    /// `set_node_posture`; `read_session` carries "".
    #[serde(skip_serializing, default)]
    pub s3_secret_key: String,
    /// S3 bucket name. Defaults to something inconspicuous — the bucket
    /// listing should not advertise what it holds.
    #[serde(default = "default_s3_bucket")]
    pub s3_bucket: String,
    /// Automatic-backup interval in minutes.
    #[serde(default = "default_s3_interval")]
    pub s3_interval_min: u16,
    /// How many automatic-backup copies to keep per workspace (older
    /// copies are pruned once a newer one lands).
    #[serde(default = "default_s3_keep_copies")]
    pub s3_keep_copies: u16,
    /// Byte quota for the backup bucket, counting only the backups THIS
    /// node wrote (foreign objects are neither counted nor deleted).
    /// `0` = no limit. Over the limit the oldest copies are pruned - never
    /// a workspace's newest one (`docs_archive/storage/s3_buckets.md` §4). Note the
    /// neighbouring `file_cap_bytes` reads 0 as "off"; here 0 is "no limit".
    #[serde(default)]
    pub s3_max_bytes: u64,
    /// The `http://` endpoint on a clearnet host the operator acknowledged
    /// as plaintext ("" = none). Such an endpoint is dialed only while this
    /// names it; one door, `patch_settings` - a wholesale save keeps it.
    #[serde(default)]
    pub s3_plaintext_confirmed: String,
    /// MCP server TCP port.
    pub mcp_port: u16,
    /// MCP client allowlist (`"127.0.0.1" | "0.0.0.0" | comma-separated`).
    pub mcp_allow: String,
    /// MCP API token clients must present. WRITE-ONLY (ADR-0007 keeps
    /// this): the token is the whole TCP credential; a client that holds
    /// it needs no copy, and one that rotates it must not be the only
    /// party that learns the new one. Settable through `patch_settings` /
    /// `set_node_posture`; the GUI reads it in-process.
    #[serde(skip_serializing, default)]
    pub mcp_token: String,
    /// A SECOND key admitting only the read tools
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.7). Empty = OFF, never
    /// "unauthenticated". Write-only, for the same reason as
    /// [`SessionSettings::mcp_token`]: a credential no surface reads back.
    #[serde(skip_serializing, default)]
    pub mcp_read_token: String,
    /// A THIRD key: `check_next` and `check_submit`, nothing else. Empty =
    /// off. Write-only like the others.
    #[serde(skip_serializing, default)]
    pub mcp_check_token: String,
    /// Anonymity network: `"tor" | "none"`. (`"nym"` was retired — the
    /// mixnet was never implemented and the dialer refuses it.)
    pub anonymity: String,
    /// Tor mode: `"local" | "embedded" | "whonix"`.
    pub tor_mode: String,
    /// Local Tor SOCKS port.
    pub tor_port: u16,
    /// Where downloaded chat files land when no explicit destination is
    /// given (`~` expands).
    #[serde(default = "default_download_dir")]
    pub download_dir: String,
    /// Per-file byte cap for sharing: `None` = no cap (the mirroring
    /// decision, `docs_archive/files/mirroring.md` §1), `Some(0)` = file sharing
    /// OFF (FP4, 2026-08-16), `Some(n)` = a deliberate cap - never
    /// [`LEGACY_FILE_CAP_BYTES`], which reads as no cap. Serialized as
    /// `null` when absent: the settings patch door keys on the field.
    #[serde(default)]
    pub file_cap_bytes: Option<u64>,
    /// Seconds between two piece publishes of the trickle sender
    /// (`docs_archive/files/mirroring.md` §3.2); node-local, at least 1.
    #[serde(default = "default_mirror_publish_interval_secs")]
    pub mirror_publish_interval_secs: u64,
    /// Piece bytes the trickle sender may publish per UTC day; node-local.
    #[serde(default = "default_mirror_daily_bytes")]
    pub mirror_daily_bytes: u64,
    /// Bytes this seat keeps of the files that came with requests and messages
    /// from outside; a sender gets at most a quarter. Node-local.
    #[serde(default = "default_external_files_bytes")]
    pub external_files_bytes: u64,
    /// Alert sound for an incoming chat message:
    /// `"none" | "bell" | "chime" | "pop"`.
    #[serde(default = "default_sound")]
    pub sound_message: String,
    /// Alert sound for a new incoming vote (proposal), same vocabulary.
    #[serde(default = "default_sound")]
    pub sound_vote: String,
    /// Alert sound for an incoming poke, same vocabulary.
    #[serde(default = "default_sound")]
    pub sound_poke: String,
    /// Whether this node reacts to pokes at all (toast, sound, and the wake
    /// hook when poked) and offers poking in its own UI. **Off by default —
    /// an explicit opt-in.** It does NOT gate the pending-vote wake, which
    /// is its own opt-in (a non-empty [`Self::poke_wake_command`]): a
    /// headless seat may want to be woken for votes without taking part in
    /// poking at all.
    #[serde(default)]
    pub poke_enabled: bool,
    /// Command this node runs (via `sh -c`) when a wake trigger fires
    /// (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.4) — the hook for a sleeping
    /// agent harness. Empty = off, one wake runs at a time. Wire content
    /// never reaches the command line; context arrives as `MOLT_WAKE_*` env
    /// vars only. Local node posture (ADR-0007): never set by another seat.
    #[serde(default)]
    pub poke_wake_command: String,
    /// Minimum seconds between two wakes, every reason alike (0..=86400).
    #[serde(default = "default_wake_min_interval_secs")]
    pub wake_min_interval_secs: u64,
    /// The triggers that wake ([`wake::WAKE_REASONS`]); absent =
    /// [`default_wake_on`].
    #[serde(default = "default_wake_on")]
    pub wake_on: Vec<String>,
    /// Minimum seconds between two `external` wakes (0..=86400).
    #[serde(default = "default_wake_external_min_interval_secs")]
    pub wake_external_min_interval_secs: u64,
    /// `external` wakes per UTC day (0..=1440).
    #[serde(default = "default_wake_external_daily_max")]
    pub wake_external_daily_max: u64,
    /// Seconds a wake may run before its script is killed (1..=86400).
    #[serde(default = "default_wake_timeout_secs")]
    pub wake_timeout_secs: u64,
    /// Show the poke and test wake lines in the group chat.
    #[serde(default = "default_true")]
    pub wake_chat_lines: bool,
    /// Write the log to a daily file as well. Read at start.
    #[serde(default = "default_true")]
    pub log_file: bool,
    /// Send (and show) per-message chat read receipts. A local per-node
    /// privacy switch, on by default; while off this node broadcasts no
    /// receipts and hides others' from its chat view (symmetric).
    #[serde(default = "default_true")]
    pub read_receipts: bool,
    /// App-chrome font size in px.
    #[serde(default = "default_font_app")]
    pub font_app: u16,
    /// Wiki-navigator font size in px.
    #[serde(default = "default_font_nav")]
    pub font_nav: u16,
    /// Editor/document font size in px.
    #[serde(default = "default_font_editor")]
    pub font_editor: u16,
    /// Discussion groups this node shows expanded, by kind
    /// ([`discussion_group_kinds`]); an absent kind starts collapsed.
    #[serde(default)]
    pub discussion_groups_open: Vec<String>,
    /// The Nostr relay pool, in priority order (position 0 is tried first).
    /// **Empty by default — nothing is pre-trusted.** Edited through the
    /// `Relay*` commands (never a free-form text field), because every entry
    /// is URL-validated and a clearnet confirmation is gated;
    /// `docs_archive/transport/relay_pool.md`.
    #[serde(default)]
    pub relays: Vec<crate::relay::RelayEntry>,
    /// Whether this node may dial relays that are NOT onion services
    /// (clearnet, LAN, loopback — everything reached outside Tor).
    ///
    /// **Off by default: a fresh install dials no such relay.** It is turned
    /// on by acknowledging a clearnet/local relay's exposure when confirming
    /// it (`RelayConfirm { accept_clearnet: true }`), and off again by
    /// `RelayClearnetSession { unlock: false }` — and BOTH decisions are
    /// persisted (ADR-0004 amendment, 2026-07-31). It used to be a
    /// session-only flag that reset on every start; that made the informed
    /// consent unrepeatable-in-practice rather than strong, since the
    /// operator had to re-perform it after every restart and every config
    /// edit. The consent moment is unchanged — it is simply remembered now.
    #[serde(default)]
    pub clearnet_relays_enabled: bool,
    /// The purse's Monero daemon (`[wallet] daemon_url`); "" = none. No
    /// daemon ships with the app.
    #[serde(default)]
    pub wallet_daemon_url: String,
    /// The operator confirmed this daemon; a non-onion one is dialed only
    /// when confirmed (with its exposure acknowledgement) and
    /// `clearnet_relays_enabled`. Bound to the URL: changing it clears this.
    #[serde(default)]
    pub wallet_daemon_confirmed: bool,
    /// The daemon login, `user:password`. WRITE-ONLY like
    /// [`SessionSettings::s3_secret_key`].
    #[serde(skip_serializing, default)]
    pub wallet_daemon_login: String,
    /// `mainnet` | `stagenet` | `testnet` (W11: mainnet by default).
    #[serde(default = "wallet::default_wallet_network")]
    pub wallet_network: String,
    /// `[wiki] agent_search`: the agent search tools on both MCP keys
    /// (`docs_archive/wiki/wiki_search.md` §5). Off by default (D7).
    #[serde(default)]
    pub wiki_agent_search: bool,
    /// `[wiki] semantic`: meaning search from the model in
    /// [`Self::wiki_model_dir`].
    #[serde(default)]
    pub wiki_semantic: bool,
    /// `[wiki] model_dir` ("" = none).
    #[serde(default)]
    pub wiki_model_dir: String,
    /// `[consulate] rest`: external clients reach the Consulate over REST.
    #[serde(default)]
    pub consulate_rest: bool,
    /// `[consulate] mcp`: the same over MCP.
    #[serde(default)]
    pub consulate_mcp: bool,
    /// `[consulate] bind` ([`consulate::client::door_addr`]).
    #[serde(default = "consulate::client::default_door_bind")]
    pub consulate_bind: String,
    /// `[consulate] port`.
    #[serde(default = "consulate::client::default_door_port")]
    pub consulate_port: u16,
    /// `[consulate] check`: agents read a text from outside only once it was
    /// checked ([`check`]).
    #[serde(default = "on_by_default")]
    pub consulate_check: bool,
    /// `[consulate] check_command`: the shell command of the checker.
    #[serde(default)]
    pub consulate_check_command: String,
}

fn on_by_default() -> bool {
    true
}

/// Default alert sound: silent until the operator opts in.
/// The trickle sender's default pace: one piece per 15 s.
fn default_mirror_publish_interval_secs() -> u64 {
    15
}

/// The trickle sender's default daily budget: 512 MiB.
fn default_mirror_daily_bytes() -> u64 {
    512 * 1024 * 1024
}

/// The default room for files from outside: 2 GiB.
fn default_external_files_bytes() -> u64 {
    2 * 1024 * 1024 * 1024
}

fn default_sound() -> String {
    "none".to_string()
}

/// Default minimum rest between two wakes (§6.1).
pub fn default_wake_min_interval_secs() -> u64 {
    300
}

/// Default wake triggers: every reason from inside the republic.
pub fn default_wake_on() -> Vec<String> {
    ["poked", "vote_pending", "board", "wait_due"].map(str::to_string).to_vec()
}

/// Default minimum rest between two `external` wakes.
pub fn default_wake_external_min_interval_secs() -> u64 {
    900
}

/// Default number of `external` wakes per UTC day.
pub fn default_wake_external_daily_max() -> u64 {
    24
}

/// Upper bound of `wake_external_daily_max`.
pub const WAKE_EXTERNAL_DAILY_MAX: u64 = 1_440;

/// Default wake timeout: ten minutes.
pub fn default_wake_timeout_secs() -> u64 {
    600
}

/// Upper bound of `wake_timeout_secs` (its lower bound is 1).
pub const WAKE_TIMEOUT_MAX: u64 = 86_400;

/// Upper bound of `wake_min_interval_secs`.
pub const WAKE_MIN_INTERVAL_MAX: u64 = 86_400;

/// Default for an opt-out boolean preference (on unless the operator
/// disables it, and present-by-absence in an older `config.toml`).
fn default_font_app() -> u16 {
    14
}

fn default_font_nav() -> u16 {
    13
}

fn default_font_editor() -> u16 {
    14
}

fn default_true() -> bool {
    true
}

/// The valid discussion-group kinds among `kinds` (a gated surface's
/// key), sorted and deduplicated.
pub fn discussion_group_kinds<'a>(kinds: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut v: Vec<String> = kinds
        .into_iter()
        .filter(|k| Surface::parse(k).is_some_and(Surface::is_gated))
        .map(str::to_string)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The display label for an anonymity-network setting — what
/// [`WorkspaceInfo::net`] / [`CreateState::net`] and the create screen's
/// read-only "Network" line show. The SINGLE normalization every surface
/// shares (engine, GUI, startup scan): only `"tor"` reads as `"tor"`;
/// `"none"`, the legacy `"nym"`, and any unknown value read as `"none"` —
/// they never dial (an unknown network fails the dialer resolution closed),
/// so the honest reading is "no anonymity network configured".
pub fn effective_net_label(anonymity: &str) -> &'static str {
    match anonymity {
        "tor" => "tor",
        _ => "none",
    }
}

impl Default for SessionSettings {
    fn default() -> Self {
        SessionSettings {
            headless: false,
            workspace_dir: "~/.moltrepublic/workspaces".to_string(),
            s3_backup: false,
            s3_endpoint: String::new(),
            s3_access_key: String::new(),
            s3_secret_key: String::new(),
            s3_bucket: default_s3_bucket(),
            s3_interval_min: default_s3_interval(),
            s3_keep_copies: default_s3_keep_copies(),
            s3_max_bytes: 0,
            s3_plaintext_confirmed: String::new(),
            mcp_port: 4040,
            mcp_allow: "127.0.0.1".to_string(),
            mcp_token: String::new(),
            mcp_read_token: String::new(),
            mcp_check_token: String::new(),
            anonymity: "none".to_string(),
            tor_mode: "local".to_string(),
            tor_port: 9050,
            download_dir: default_download_dir(),
            file_cap_bytes: None,
            mirror_publish_interval_secs: default_mirror_publish_interval_secs(),
            mirror_daily_bytes: default_mirror_daily_bytes(),
            external_files_bytes: default_external_files_bytes(),
            sound_message: default_sound(),
            sound_vote: default_sound(),
            sound_poke: default_sound(),
            poke_enabled: false,
            poke_wake_command: String::new(),
            wake_min_interval_secs: default_wake_min_interval_secs(),
            wake_on: default_wake_on(),
            wake_external_min_interval_secs: default_wake_external_min_interval_secs(),
            wake_external_daily_max: default_wake_external_daily_max(),
            wake_timeout_secs: default_wake_timeout_secs(),
            wake_chat_lines: true,
            log_file: true,
            read_receipts: true,
            font_app: default_font_app(),
            font_nav: default_font_nav(),
            font_editor: default_font_editor(),
            discussion_groups_open: Vec::new(),
            // no relay ships with the app: a fresh install connects nowhere
            relays: Vec::new(),
            clearnet_relays_enabled: false,
            wallet_daemon_url: String::new(),
            wallet_daemon_confirmed: false,
            wallet_daemon_login: String::new(),
            wallet_network: wallet::default_wallet_network(),
            wiki_agent_search: false,
            wiki_semantic: false,
            wiki_model_dir: String::new(),
            consulate_rest: false,
            consulate_mcp: false,
            consulate_bind: consulate::client::default_door_bind(),
            consulate_port: consulate::client::DOOR_PORT,
            consulate_check: true,
            consulate_check_command: String::new(),
        }
    }
}

/// Which of the node's two S3 buckets a command addresses
/// (`docs_archive/storage/s3_buckets.md`). They share one endpoint and one set of
/// credentials; the bucket name and the byte quota are per target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum S3Target {
    /// The workspace-backup bucket. The default, so an older caller that
    /// names no target keeps addressing exactly what it used to.
    #[default]
    Workspaces,
}

/// The inconspicuous default S3 bucket name.
fn default_s3_bucket() -> String {
    "media-archive".to_string()
}

/// The default download destination.
fn default_download_dir() -> String {
    "~/Downloads".to_string()
}

/// Default automatic-backup interval (minutes).
fn default_s3_interval() -> u16 {
    60
}

/// Default number of automatic-backup copies kept per workspace.
fn default_s3_keep_copies() -> u16 {
    5
}

/// One member of a workspace with its REAL last-seen info. Prose ("2 min
/// ago") is presentation and is rendered client-side from the stamp — the
/// `last_sync_min` pattern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInfo {
    /// Display handle.
    pub name: String,
    /// Unix seconds this member was last actually observed: authenticated
    /// inbound traffic, or completing a ritual with us - the founding is
    /// one, which is why a freshly founded republic never reads back as
    /// never-seen. Sightings are remembered locally in
    /// [`WorkspacePrefs::last_seen`], so a restart keeps them.
    /// [`MemberInfo::NEVER`] = no local evidence at all. Additive with a
    /// default: older data honestly reads back as never-seen.
    #[serde(default)]
    pub last_seen: u64,
    /// 0 = online, 1 = stale, 2 = offline/unreachable — aged from
    /// `last_seen` by [`presence_state`] (the engine's presence ticker
    /// keeps the pushed pills current; a send-failure pins 2 until the
    /// next sighting).
    pub state: u8,
    /// The seat's sync as this node sees it (`recovery_feedback_plan.md`
    /// R3): `recovering:<have>:<need>`, `readmitted`, `behind:<h>:<head>`,
    /// or "" when level.
    #[serde(default)]
    pub sync: String,
}

impl MemberInfo {
    /// The `last_seen` sentinel for "never seen by this install" (unix 0
    /// predates every republic, and `#[serde(default)]` makes it what
    /// stamp-less legacy data reads back as).
    pub const NEVER: u64 = 0;
    /// Seen within this many seconds → online (state 0). 5 minutes: the
    /// mesh has no beacons, so presence is only as fresh as real traffic.
    pub const ONLINE_SECS: u64 = 300;
    /// Seen within this many seconds → stale (state 1); older (or never)
    /// → offline (state 2). 30 minutes.
    pub const STALE_SECS: u64 = 1800;
    /// How long a relay-transport sighting keeps a silent member merely
    /// STALE instead of dark (engine §6.5: presence over relays is
    /// traffic-derived and coarse, so short silence is not absence). One
    /// week - past it silence IS absence, and the dot says so; without the
    /// bound the founding stamp alone would paint an absent seat yellow
    /// forever.
    pub const COARSE_SECS: u64 = 7 * 86_400;
}

/// Age a member's REAL last-seen stamp into the 0/1/2 pill state — the one
/// classification every surface uses (thresholds on [`MemberInfo`]). Pure:
/// core owns no clock, callers pass `now`.
pub fn presence_state(now: u64, last_seen: u64) -> u8 {
    if last_seen == MemberInfo::NEVER {
        return 2;
    }
    let age = now.saturating_sub(last_seen);
    if age <= MemberInfo::ONLINE_SECS {
        0
    } else if age <= MemberInfo::STALE_SECS {
        1
    } else {
        2
    }
}

/// Project a member roster into the session's [`MemberInfo`] shape from
/// each member's REAL last-seen stamp ([`MemberInfo::NEVER`] = never
/// seen). The one projection every flow uses; `now` comes from the caller
/// (core owns no clock).
pub fn roster_members(
    roster: &[MemberId],
    now: u64,
    last_seen_of: impl Fn(&str) -> u64,
) -> Vec<MemberInfo> {
    roster
        .iter()
        .map(|m| {
            let last_seen = last_seen_of(m);
            MemberInfo {
                name: m.clone(),
                last_seen,
                state: presence_state(now, last_seen),
                sync: String::new(),
            }
        })
        .collect()
}

/// A locally known workspace/republic. It lives in the shared session so the
/// GUI's Open screen and an MCP agent see the *same* list; on a real node it
/// is built by scanning `workspace_dir/*/manifest.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    /// The workspace id — the sole address across the command set.
    #[serde(default)]
    pub id: WorkspaceId,
    /// Display name.
    pub name: String,
    /// Threshold summary, e.g. `"3-of-5"`.
    pub detail: String,
    /// Whether fully synced.
    pub synced: bool,
    /// 0 = synced, 1 = syncing, 2 = offline.
    pub state: u8,
    /// Minutes since the last completed sync (0 = just now / syncing);
    /// also the sort key of the workspace list. The human status line is
    /// RENDERED from `state` + this + `sync_queue` — prose is presentation.
    pub last_sync_min: u32,
    /// Items still waiting to sync (only meaningful while `state == 1`).
    pub sync_queue: u32,
    /// Automatic S3 backup configured.
    pub s3: bool,
    /// Real on-disk size of the workspace directory in KiB, rounded up
    /// (0 for a session-only entry with no directory). Measured at the
    /// quiescent entry choke points — boot scan, materialize, open,
    /// clean close — not continuously.
    #[serde(default)]
    pub size_kib: u32,
    /// Minutes since the last backup THIS node completed (stamped only on
    /// a confirmed upload — `NetBackupDone`); [`WorkspaceInfo::NEVER`]
    /// = never backed up. Prose is rendered UI-side.
    #[serde(default = "WorkspaceInfo::never")]
    pub last_backup_min: u32,
    /// Minutes since this node last confirmed the bucket copy holds the
    /// current content (an upload, or an unchanged check);
    /// [`WorkspaceInfo::NEVER`] = not since this node started. Additive.
    #[serde(default = "WorkspaceInfo::never")]
    pub backup_checked_min: u32,
    /// Backup copies of this workspace the last REAL bucket listing saw
    /// (`Command::NetListBackups`); 0 until a listing ran, and reset to 0
    /// when a listing fails — the table never claims invented bucket
    /// contents. Additive.
    #[serde(default)]
    pub backup_copies: u32,
    /// The last backup attempt's failure, verbatim (empty = no failure
    /// since the last success/toggle). Includes the honest "sealed at
    /// rest" skip status of design P6. Additive.
    #[serde(default)]
    pub backup_error: String,
    /// Whether this device holds the recovery phrase (the device-sealed
    /// seed of an at-rest-unsealed workspace). The phrase itself is a
    /// PULL — [`Command::RevealSeed`] — never a poll payload: an operator
    /// who wants it asks, one who wants it out of its logs never sees it.
    #[serde(default)]
    pub has_seed: bool,
    /// The DAO has a DAO key; this seat's share of it goes with the workspace.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dao_key: bool,
    /// The effective global anonymity network (`"tor" | "none"`) when this
    /// entry was founded/joined — a display label (routing always follows
    /// the LIVE global settings); demo entries may carry legacy values.
    pub net: String,
    /// Sealed at rest: an encrypted workspace has had its device-stored key
    /// material removed, so it is inactive — opening it again requires a
    /// decrypt with the recovery phrase.
    #[serde(default)]
    pub encrypted: bool,
    /// A fetched-but-unopened backup (S7 — [`SEALED_RESTORED`]): sealed like
    /// `encrypted`, but the label and the decrypt path differ (opening runs
    /// the verified restore pipeline). Additive.
    #[serde(default)]
    pub restored: bool,
    /// Members and when each of them last synced.
    pub members: Vec<MemberInfo>,
    /// The ratified founding charter (free-text agenda) from the genesis —
    /// populated for the open workspace so the Constitution surface can show it.
    /// Empty on unopened entries and pre-deliberation workspaces.
    #[serde(default)]
    pub agenda: String,
}

/// The human half of a workspace directory name: lowercase, runs of
/// non-alphanumerics collapsed to single dashes. Shared vocabulary on
/// purpose — `molt-storage` builds the real directory name from it and
/// the GUI previews it live under the create wizard's name field, so the
/// preview and the disk can never disagree.
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut dash = true; // suppress a leading dash
    for c in name.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "workspace".to_string()
    } else {
        trimmed.to_string()
    }
}

/// FNV-1a over a string: the one stable, non-cryptographic name hash the
/// demo machinery shares (workspace ids, brain seeds) — never key material.
pub fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a offset basis
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A stable fake [`WorkspaceId`] for demo entries: an FNV-1a hash of the
/// name, expanded to 32 bytes with splitmix-style mixing — distinct names
/// yield distinct ids (no cyclic-name collisions, unlike naive byte
/// repetition). Real ids come from the seed derivation in `molt-storage`;
/// this exists so session-only demo lists are addressable by id too.
pub fn demo_workspace_id(name: &str) -> WorkspaceId {
    let mut h = fnv1a64(name);
    // hash the length in as well so "a" and "a\0"-style paddings differ
    h ^= u64::try_from(name.len()).unwrap_or(u64::MAX);
    let mut id = String::with_capacity(64);
    for i in 0..4u64 {
        // splitmix64 finalizer over (h + block index)
        let mut z = h.wrapping_add(i.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        id.push_str(&format!("{z:016x}"));
    }
    id
}

impl WorkspaceInfo {
    /// Sentinel for [`WorkspaceInfo::last_backup_min`]: never backed up.
    pub const NEVER: u32 = u32::MAX;

    fn never() -> u32 {
        Self::NEVER
    }

    /// The one rendering of the threshold rule (`"m-of-n"`) every list
    /// entry uses — Open screen, lifecycle finishes and the disk scan must
    /// not each own a format string.
    pub fn rule_detail(rule_m: u8, rule_n: usize) -> String {
        format!("{rule_m}-of-{rule_n}")
    }

    /// The rule behind [`WorkspaceInfo::detail`]: m and n.
    pub fn rule(&self) -> Option<(usize, usize)> {
        let (m, n) = self.detail.split_once("-of-")?;
        Some((m.parse().ok()?, n.parse().ok()?))
    }

    /// TEST FIXTURE ONLY — the demo republics of the first scaffold, kept
    /// `pub` because the engine, MCP and GUI test suites address them by
    /// name. No production constructor lists them (`SessionView::default()`
    /// is empty since review K6; the Open screen lists what is on disk).
    #[doc(hidden)]
    pub fn demo_set() -> Vec<WorkspaceInfo> {
        // Demo entries are closed workspaces: no presence knowledge exists
        // for them, so every member is honestly never-seen (the state keeps
        // the demo pill color only).
        fn m(name: &str, _last: &str, state: u8) -> MemberInfo {
            MemberInfo {
                name: name.to_string(),
                last_seen: MemberInfo::NEVER,
                state,
                sync: String::new(),
            }
        }
        #[allow(clippy::too_many_arguments)]
        fn w(
            name: &str,
            detail: &str,
            synced: bool,
            state: u8,
            last_sync_min: u32,
            sync_queue: u32,
            s3: bool,
            size_kib: u32,
            last_backup_min: u32,
            seed: &str,
            net: &str,
            members: Vec<MemberInfo>,
        ) -> WorkspaceInfo {
            WorkspaceInfo {
                id: demo_workspace_id(name),
                name: name.to_string(),
                detail: detail.to_string(),
                synced,
                state,
                last_sync_min,
                sync_queue,
                s3,
                size_kib,
                last_backup_min,
                backup_checked_min: WorkspaceInfo::NEVER,
                backup_copies: 0,
                backup_error: String::new(),
                has_seed: !seed.is_empty(),
                dao_key: false,
                net: net.to_string(),
                encrypted: false,
                members,
                agenda: String::new(),
                restored: false,
            }
        }
        vec![
            w(
                "Family Office",
                "4-of-7",
                true,
                0,
                2,
                0,
                true,
                1840,
                30,
                "canyon velvet mango orbit thrive lunar biscuit ember quartz willow drift anchor",
                "tor",
                vec![
                    m("mithra", "2 min ago", 0),
                    m("anahita", "5 min ago", 0),
                    m("ashi", "1 h ago", 0),
                    m("atar", "3 h ago", 0),
                    m("daena", "syncing", 1),
                    m("trust-agent", "just now", 0),
                    m("notary", "2 d ago", 2),
                ],
            ),
            w(
                "Savings-DAO",
                "3-of-5",
                false,
                1,
                0,
                80,
                false,
                920,
                WorkspaceInfo::NEVER,
                "pepper mosaic tundra violin nectar glacier saddle bloom copper raven mercy pilot",
                "tor",
                vec![
                    m("vayu", "just now", 0),
                    m("haoma", "syncing", 1),
                    m("armaiti", "4 h ago", 0),
                    m("rashnu", "1 d ago", 2),
                    m("sam-ki", "2 min ago", 0),
                ],
            ),
            w(
                "Neighborhood Fund",
                "2-of-3",
                true,
                0,
                0,
                0,
                true,
                310,
                240,
                "harbor sketch lentil aurora fossil timber pledge onion vapor cricket dune salute",
                "clearnet",
                vec![
                    m("me", "just now", 0),
                    m("chista", "10 min ago", 0),
                    m("airyaman", "1 h ago", 0),
                ],
            ),
            w(
                "Maker Studio",
                "3-of-4",
                true,
                0,
                60,
                0,
                false,
                2650,
                WorkspaceInfo::NEVER,
                "walnut prism cargo meadow tiger relish opera funnel jasper cloak ripple summit",
                "nym",
                vec![
                    m("zurvan", "1 h ago", 0),
                    m("bahram", "2 h ago", 0),
                    m("shop-bot", "1 h ago", 0),
                    m("sraosha", "6 h ago", 0),
                ],
            ),
            w(
                "Travel Pool",
                "2-of-3",
                false,
                2,
                4320,
                0,
                false,
                150,
                WorkspaceInfo::NEVER,
                "lagoon carbon sonnet farmer beacon myrtle candle octave slate hammock verge iris",
                "clearnet",
                vec![
                    m("haurvatat", "3 d ago", 2),
                    m("ameretat", "3 d ago", 2),
                    m("tishtrya", "5 d ago", 2),
                ],
            ),
            w(
                "Founders Circle",
                "5-of-9",
                false,
                1,
                0,
                12,
                true,
                4210,
                90,
                "quiver stamen ledger poncho basil zephyr magnet trellis cocoa infant scale rustic",
                "tor",
                vec![
                    m("ohrmazd", "just now", 0),
                    m("spenta", "syncing", 1),
                    m("vohuman", "8 min ago", 0),
                    m("zamyad", "22 min ago", 0),
                    m("asman", "1 h ago", 0),
                    m("mah", "2 h ago", 0),
                    m("hvare", "syncing", 1),
                    m("apam", "1 d ago", 2),
                    m("legal-ki", "5 min ago", 0),
                ],
            ),
        ]
    }
}

/// A backup found in the S3 bucket with no matching local workspace,
/// aggregated from a real bucket listing ([`Command::NetListBackups`]).
/// Shows up in the settings backup table with an empty "local" column.
///
/// Backups are named by the workspace-id *pseudonym*, never by display name
/// (`backup_restore_design.md` §6.2), so an orphan carries only its [`id`]
/// — [`name`] stays empty. A bucket key that does not follow the backup
/// naming scheme at all is still listed honestly: as an unknown entry with
/// an empty [`id`] and the raw object key as [`name`].
///
/// [`id`]: BackupOrphan::id
/// [`name`]: BackupOrphan::name
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupOrphan {
    /// The workspace-id pseudonym from the object key (empty for a foreign
    /// key that does not follow the backup naming scheme). Restore-from-S3
    /// starts from this id.
    #[serde(default)]
    pub id: WorkspaceId,
    /// Display label when one exists: empty for a real orphan (the bucket
    /// carries no workspace names), the raw object key for a foreign entry.
    pub name: String,
    /// Total size of the entry's objects in KiB (rounded up).
    pub size_kib: u32,
    /// Minutes since the entry's newest object was written.
    pub last_backup_min: u32,
}

/// One object from a real bucket listing, as reported by the off-actor
/// listing task ([`Command::NetListBackupsResult`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupObject {
    /// The full object key, e.g. `molt/<workspace_id>/<ts>.molt.enc`.
    pub key: String,
    /// Object size in bytes.
    pub size: u64,
    /// Last-modified time, unix seconds.
    pub modified: u64,
}

/// The bucket prefix every backup object lives under
/// (`backup_restore_design.md` §6.2) — the single authority for the scheme,
/// shared by the listing (engine) and [`parse_backup_key`]; story 12's
/// writer must build its keys from it too.
pub const BACKUP_OBJECT_PREFIX: &str = "molt/";

/// Build the bucket key of one backup object — the writer half of the
/// naming scheme [`parse_backup_key`] reads (`backup_restore_design.md`
/// §6.2): `molt/<workspace_id>/<ts:012>.molt.enc`. The timestamp is
/// zero-padded to 12 digits so lexicographic key order equals age order
/// forever — the retention pruner sorts keys, nothing parses times back.
pub fn backup_key(id: &WorkspaceId, ts: u64) -> String {
    format!("{BACKUP_OBJECT_PREFIX}{id}/{ts:012}.molt.enc")
}

/// Parse a bucket key against the backup naming scheme
/// `molt/<workspace_id>/<unix_ts:012>.molt.enc` (`backup_restore_design.md`
/// §6.2): the id is 64 lowercase hex chars, the stem EXACTLY 12 decimal
/// digits (the writer's fixed zero-padded width). Returns `(workspace_id,
/// ts)`, or `None` for any foreign key.
pub fn parse_backup_key(key: &str) -> Option<(WorkspaceId, u64)> {
    let rest = key.strip_prefix(BACKUP_OBJECT_PREFIX)?;
    let (id, file) = rest.split_once('/')?;
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return None;
    }
    let stem = file.strip_suffix(".molt.enc")?;
    // EXACTLY the writer's 12-wide zero-padded width, digits only. Any other
    // width is a foreign key, never a backup: a short planted stem (e.g. `9`)
    // would otherwise sort lexicographically after a real newer key and invert
    // the retention pruner's oldest/newest pick. Digits-only also rejects the
    // leading '+' that `u64::parse` alone would accept.
    if stem.len() != 12 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ts: u64 = stem.parse().ok()?;
    Some((id.to_string(), ts))
}

/// Classify a real bucket listing into the session's orphan entries
/// (mock_todo story 8): objects whose workspace id is in `local_ids` belong
/// to a locally known workspace (their table row exists already) and are
/// skipped; parseable prefixes without a local workspace aggregate into one
/// [`BackupOrphan`] each (sizes summed, dated by the newest object);
/// foreign keys become per-key unknown entries — never silently dropped.
/// Pure and deterministic (orphans sorted by id, then unknowns by key);
/// `now` is unix seconds.
pub fn backup_orphans_from_listing(
    objects: &[BackupObject],
    local_ids: &[WorkspaceId],
    now: u64,
) -> Vec<BackupOrphan> {
    let minutes_since = |modified: u64| -> u32 {
        u32::try_from(now.saturating_sub(modified) / 60).unwrap_or(u32::MAX)
    };
    let kib = |bytes: u64| -> u32 { u32::try_from(bytes.div_ceil(1024)).unwrap_or(u32::MAX) };
    // id → (total bytes, newest modified)
    let mut per_id: std::collections::BTreeMap<String, (u64, u64)> =
        std::collections::BTreeMap::new();
    let mut unknown: Vec<BackupOrphan> = Vec::new();
    for o in objects {
        match parse_backup_key(&o.key) {
            Some((id, _ts)) => {
                if local_ids.contains(&id) {
                    continue;
                }
                let e = per_id.entry(id).or_insert((0, 0));
                e.0 = e.0.saturating_add(o.size);
                e.1 = e.1.max(o.modified);
            }
            None => unknown.push(BackupOrphan {
                id: String::new(),
                name: o.key.clone(),
                size_kib: kib(o.size),
                last_backup_min: minutes_since(o.modified),
            }),
        }
    }
    let mut out: Vec<BackupOrphan> = per_id
        .into_iter()
        .map(|(id, (bytes, newest))| BackupOrphan {
            id,
            name: String::new(),
            size_kib: kib(bytes),
            last_backup_min: minutes_since(newest),
        })
        .collect();
    unknown.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(unknown);
    out
}

/// Metadata of a file shared into the chat. Only metadata travels in the
/// chat message — the bytes stay on the sharer's disk; a download fetches
/// them peer-to-peer over a dedicated encrypted queue (so the sharer must
/// be online). When the sharer deletes the local file the share flips to
/// unavailable for everyone, permanently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMeta {
    /// File name (no path — where it lives is the sharer's business).
    pub name: String,
    /// Size in bytes.
    pub size: u64,
    /// Display type, e.g. `"PDF"` (proper MIME types come with transport).
    pub kind: String,
    /// The file's own date, unix seconds.
    pub modified: u64,
    /// Still present on the sharer's disk (`false` = removed; downloads
    /// answer "no longer available").
    #[serde(default = "file_available_default")]
    pub available: bool,
    /// sha256 over the file's bytes, lowercase hex, computed by the sharer
    /// at share time. The download anchor: a fetched file must hash to
    /// exactly this. Additive; "" on legacy shares (honestly unknown) —
    /// skipped when empty so the legacy wire shape stays byte-identical.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub checksum: String,
    /// Series-v2 material (`docs_archive/files/mirroring.md` §3.1): the file's
    /// content key (32 bytes, base64), its data piece count and the
    /// manifest root (hex sha256). Absent on a legacy exporter-sealed
    /// share - skipped when empty so the legacy wire shape stays
    /// byte-identical.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_b64: String,
    /// Data pieces of the series (0 on a legacy share).
    #[serde(default, skip_serializing_if = "u32_is_zero")]
    pub pieces: u32,
    /// Hex sha256 of the manifest ("" on a legacy share).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub root: String,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(b: &bool) -> bool {
    !*b
}

fn u32_is_zero(v: &u32) -> bool {
    *v == 0
}

fn file_available_default() -> bool {
    true
}

/// The display type of a shared file, from its extension (proper MIME
/// sniffing can come with the transport; the label is presentation).
pub fn file_kind_label(name: &str) -> String {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase());
    match ext.as_deref() {
        Some("pdf") => "PDF",
        Some("jpg" | "jpeg" | "png" | "webp" | "gif" | "svg") => "Image",
        Some("md" | "txt") => "Text",
        Some("ods" | "xlsx" | "csv") => "Spreadsheet",
        Some("odt" | "docx") => "Document",
        Some("zip" | "tar" | "gz" | "7z") => "Archive",
        Some("mp3" | "ogg" | "flac" | "opus") => "Audio",
        Some("mp4" | "mkv" | "webm") => "Video",
        _ => "File",
    }
    .to_string()
}

/// The stable, globally unique identity of one chat message (chat-bus
/// concept Q1): 16 random bytes, minted by the **sender's engine** per
/// message (`molt-core` holds no I/O, so no RNG lives here — the bytes are
/// passed into the constructor). On the wire and in JSON it is a 32-char
/// **lowercase** hex string; [`MessageId::NIL`] (all zero) marks a legacy
/// message that predates ids and is skipped when serializing, so old log
/// entries re-serialize byte-identically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct MessageId(pub [u8; 16]);

impl MessageId {
    /// The all-zero id: "this message predates stable ids". Never minted
    /// for a new message.
    pub const NIL: MessageId = MessageId([0u8; 16]);

    /// Whether this is the [`MessageId::NIL`] placeholder.
    pub fn is_nil(&self) -> bool {
        self.0 == [0u8; 16]
    }
}

impl std::fmt::Display for MessageId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl std::str::FromStr for MessageId {
    type Err = String;

    /// Parse the canonical form only: exactly 32 lowercase hex chars.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != 32 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(format!(
                "a message id is 32 lowercase hex chars, got {s:?}"
            ));
        }
        let bytes = hex::decode(s).map_err(|e| format!("bad message id: {e}"))?;
        let mut id = [0u8; 16];
        id.copy_from_slice(&bytes);
        Ok(MessageId(id))
    }
}

impl Serialize for MessageId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for MessageId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Which chat "channel" a message files under (chat-bus concept Q2). There
/// is exactly **one** broadcast stream per republic; a channel is a *view*
/// over it, never a boundary — every member receives every message, a tag
/// hides nothing from anyone, and nothing engine-side trusts it beyond
/// display routing. Exactly one channel per message; cross-posting happens
/// by quoting into another channel.
///
/// New *system* channel kinds are new enum variants — deliberate, additive
/// design decisions, never free-form strings.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChannelRef {
    /// The all-hands group chat — the serde default, so every legacy
    /// message (and every old sender) files here.
    #[default]
    Group,
    /// Discussion attached to one proposal ("patch"); the UI resolves the
    /// title from proposal/chain state, lazily and tolerant of unknown ids.
    Patch {
        /// The referenced proposal.
        id: ProposalId,
    },
    /// A free, human-named topic channel — the escape valve.
    Topic {
        /// The topic's display name. Compared by **exact string equality**
        /// — no case or unicode folding in v1 (`"Budget"` and `"budget"`
        /// are different channels); normalization happens once, on send
        /// ([`ChannelRef::normalized`]).
        name: String,
    },
}

/// The cap a topic name is normalized against (in `char`s, on send).
pub const TOPIC_NAME_MAX_CHARS: usize = 64;

impl ChannelRef {
    /// The channel's stable string key (`"group"` / `"patch:<id>"` /
    /// `"topic:<name>"`) — what the B2 read cursors are stored under, and
    /// the same encoding the GUI sidebar rows carry. Injective: topic
    /// names cannot contain `:`-prefixed collisions with the fixed forms
    /// because the prefix alone decides the variant.
    pub fn storage_key(&self) -> String {
        match self {
            ChannelRef::Group => "group".to_string(),
            ChannelRef::Patch { id } => format!("patch:{}", id.0),
            ChannelRef::Topic { name } => format!("topic:{name}"),
        }
    }

    /// Whether this is the all-hands [`ChannelRef::Group`] channel (the
    /// `skip_serializing_if` guard that keeps a legacy-shaped message
    /// byte-identical on the wire).
    pub fn is_group(&self) -> bool {
        matches!(self, ChannelRef::Group)
    }

    /// Normalize on send: a topic name is trimmed, must be non-empty and at
    /// most [`TOPIC_NAME_MAX_CHARS`] chars. Case is **preserved** and
    /// equality stays exact-string — deliberately no unicode folding in v1.
    /// `Group` and `Patch` pass through unchanged.
    pub fn normalized(self) -> Result<ChannelRef, String> {
        match self {
            ChannelRef::Topic { name } => {
                let name = name.trim().to_string();
                if name.is_empty() {
                    return Err("a topic name must not be empty".to_string());
                }
                if name.chars().count() > TOPIC_NAME_MAX_CHARS {
                    return Err(format!(
                        "a topic name is at most {TOPIC_NAME_MAX_CHARS} characters"
                    ));
                }
                Ok(ChannelRef::Topic { name })
            }
            other => Ok(other),
        }
    }
}

/// What kind of chat message this is. An **enum, not a bool** — future
/// kinds stay open (`WorkspaceEvent` rule: additive-only evolution). `User`
/// is the default and stays invisible on the wire (`skip_serializing_if`),
/// so a pre-kind message serializes byte-identically; `System` marks
/// engine-authored notices (first use: the recovery rejoin announcement)
/// that render as quiet system lines, never as member speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    /// A human message — the default every legacy entry decodes to.
    #[default]
    User,
    /// An engine-authored notice, rendered as a quiet system line.
    System,
    /// A wake notice of this node: never in the log, never on the wire.
    Wake,
}

impl ChatKind {
    /// Whether this is the default [`ChatKind::User`] (the
    /// `skip_serializing_if` guard that keeps a legacy-shaped message
    /// byte-identical on the wire).
    pub fn is_user(&self) -> bool {
        matches!(self, ChatKind::User)
    }
}

/// A thread's lifecycle verb, carried by a `System` line in a
/// [`ChannelRef::Topic`] channel (`docs_archive/chat/chat_threads_lifecycle.md` §4).
/// Riding the chat message keeps the wire shape: an older reader sees a
/// plain system line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadOp {
    /// The thread is done: read-only for new speech on every seat.
    Close,
    /// The thread takes speech again.
    Reopen,
}

/// Default `set_thread_retention`: a thread ends this many days after its
/// last activity.
pub fn default_thread_retention_days() -> u64 {
    7
}

/// A closed thread stays readable this long after its close line, so the
/// others see the close and the last words (D5).
pub const THREAD_CLOSED_GRACE_SECS: u64 = 86_400;

/// One thread's lifecycle, folded from its messages ([`thread_lives`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadLife {
    /// Start of the thread's CURRENT incarnation (unix seconds): a thread
    /// that ended and was written to again starts over, and a message
    /// stamped before this belongs to the ended one - hidden everywhere.
    pub since: u64,
    /// Newest message stamp (unix seconds; 0 = only unknown-age messages).
    pub last_ts: u64,
    /// Who closed it, while closed.
    pub closed_by: Option<MemberId>,
    /// The deciding close line's stamp (0 while open).
    pub closed_at: u64,
    /// The thread window the fold ran under.
    window_secs: u64,
}

impl ThreadLife {
    /// When the current incarnation ends as a whole: the close line + the
    /// grace while closed, else the last activity + the thread window.
    /// 0 = never (no known stamp: unknown age must not silently vanish).
    pub fn expires_at(&self) -> u64 {
        if self.closed_by.is_some() {
            return self.closed_at.saturating_add(THREAD_CLOSED_GRACE_SECS);
        }
        if self.last_ts == 0 {
            return 0;
        }
        self.last_ts.saturating_add(self.window_secs)
    }

    /// Whether the thread has ended at `now`.
    pub fn expired(&self, now: u64) -> bool {
        let at = self.expires_at();
        at != 0 && at <= now
    }

    /// Whether `m` (a message of this thread) belongs to an ended
    /// incarnation.
    pub fn predates(&self, m: &ChatMessage) -> bool {
        m.ts < self.since
    }
}

/// Fold every topic thread's lifecycle out of the chat log
/// (`docs_archive/chat/chat_threads_lifecycle.md` §4): the messages are walked in
/// `(ts, id)` order, never arrival order, so every seat reaches the same
/// state from the same messages. Any message is activity; a lifecycle
/// verb counts only on a `System` line in a `Topic` channel, and the last
/// one decides. A message that arrives after the thread had ended - the
/// window of silence passed, or the grace after a close - starts a new,
/// open incarnation.
pub fn thread_lives<'a>(
    msgs: impl IntoIterator<Item = &'a ChatMessage>,
    window_secs: u64,
) -> BTreeMap<String, ThreadLife> {
    let mut per: BTreeMap<&str, Vec<&ChatMessage>> = BTreeMap::new();
    for m in msgs {
        if let ChannelRef::Topic { name } = &m.channel {
            per.entry(name.as_str()).or_default().push(m);
        }
    }
    per.into_iter()
        .map(|(name, mut thread)| {
            thread.sort_by_key(|m| (m.ts, m.id));
            let mut life = ThreadLife { window_secs, ..ThreadLife::default() };
            for (i, m) in thread.into_iter().enumerate() {
                if i == 0 {
                    life.since = m.ts;
                } else if life.last_ts != 0 && m.ts != 0 && life.expired(m.ts) {
                    life = ThreadLife { since: m.ts, window_secs, ..ThreadLife::default() };
                }
                life.last_ts = life.last_ts.max(m.ts);
                match m.thread_op.filter(|_| m.kind == ChatKind::System) {
                    Some(ThreadOp::Close) => {
                        life.closed_by = Some(m.from.clone());
                        life.closed_at = m.ts;
                    }
                    Some(ThreadOp::Reopen) => {
                        life.closed_by = None;
                        life.closed_at = 0;
                    }
                    None => {}
                }
            }
            (name.to_string(), life)
        })
        .collect()
}

impl ChatMessage {
    /// A plain text message — the one constructor chat posts and test
    /// builders share, so the default-field shape cannot drift. The id is
    /// minted by the caller (the engine's CSPRNG; [`MessageId::NIL`] only
    /// for pre-id fixtures); the channel defaults to `Group` — set it via
    /// [`ChatMessage::with_channel`]; the kind defaults to `User` — set it
    /// via [`ChatMessage::with_kind`].
    pub fn text(
        id: MessageId,
        from: impl Into<MemberId>,
        body: impl Into<String>,
        ts: u64,
    ) -> ChatMessage {
        ChatMessage {
            id,
            from: from.into(),
            body: body.into(),
            ts,
            quote: None,
            quote_id: None,
            channel: ChannelRef::Group,
            kind: ChatKind::User,
            reactions: BTreeMap::new(),
            read_by: BTreeSet::new(),
            deleted_by: None,
            file: None,
            thread_op: None,
            operator: None,
        }
    }

    /// The same message filed under `channel` (builder-style).
    pub fn with_channel(mut self, channel: ChannelRef) -> ChatMessage {
        self.channel = channel;
        self
    }

    /// The same message carrying `kind` (builder-style).
    pub fn with_kind(mut self, kind: ChatKind) -> ChatMessage {
        self.kind = kind;
        self
    }

    /// The same message carrying a thread lifecycle verb (builder-style).
    pub fn with_thread_op(mut self, op: ThreadOp) -> ChatMessage {
        self.thread_op = Some(op);
        self
    }
}

/// One chat message — THE schema of the chat log. The engine mutates and
/// the GUI reads this one type; on the wire (`read_state.applied`) it
/// serializes to the same JSON object as before, with **additive fields
/// since the chat bus** (`id`, `channel`, `quote_id`) that all skip their
/// default/legacy state — a pre-chat-bus message re-serializes
/// byte-identically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Stable unique message id (chat bus). [`MessageId::NIL`] on legacy
    /// log entries written before ids existed; never nil on a new message.
    #[serde(default, skip_serializing_if = "MessageId::is_nil")]
    pub id: MessageId,
    /// Sender handle.
    pub from: MemberId,
    /// Message body (empty once deleted).
    pub body: String,
    /// Seconds since the Unix epoch.
    #[serde(default)]
    pub ts: u64,
    /// Legacy quote (0-based position in the chat log). Readable forever,
    /// **never written by new code** — new quotes use [`ChatMessage::quote_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<u64>,
    /// Quoted message by stable id (chat bus), if replying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_id: Option<MessageId>,
    /// The one channel this message files under (chat bus); `Group` for
    /// every legacy message.
    #[serde(default, skip_serializing_if = "ChannelRef::is_group")]
    pub channel: ChannelRef,
    /// What kind of message this is; `User` for every legacy message and
    /// invisible on the wire while it is (the byte-identity fixtures pin
    /// that a User message serializes exactly as before this field).
    #[serde(default, skip_serializing_if = "ChatKind::is_user")]
    pub kind: ChatKind,
    /// Emoji → the members who picked it (one reaction per member; a
    /// BTreeMap keeps the pill order stable across re-renders).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reactions: BTreeMap<String, Vec<MemberId>>,
    /// Members (never the author) who have confirmed reading this message
    /// (read receipts). Monotonic — insert-only, there is no "un-read";
    /// bounded by the roster; a `BTreeSet` keeps the dot order stable.
    /// Empty on every legacy message and invisible on the wire while it is
    /// (the byte-identity fixtures pin that an empty set serializes exactly
    /// as before this field — the `skip_serializing_if` is load-bearing).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub read_by: BTreeSet<MemberId>,
    /// Who deleted the message (`None` = live).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_by: Option<MemberId>,
    /// A shared file's metadata (`None` = a plain text message). Deleting
    /// the message drops the share with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<FileMeta>,
    /// A thread lifecycle verb (`docs_archive/chat/chat_threads_lifecycle.md` §4): only
    /// meaningful on a `System` line in a `Topic` channel. Absent on every
    /// other message, so their bytes stay as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_op: Option<ThreadOp>,
    /// Which operator of the seat wrote it (issue #5); `None` = not said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<ChatOperator>,
}

// ---------------------------------------------------------------------------
// Workspace storage schema (concept-workspace-storage.md). Typed structs in
// molt-core ARE the schema; the I/O lives in `molt-storage` (core holds no
// I/O). Every file starts with a format marker and version.
// ---------------------------------------------------------------------------

/// Format marker of `manifest.toml`.
pub const MANIFEST_FORMAT: &str = "molt-workspace";
/// Format marker of `prefs.toml`.
pub const PREFS_FORMAT: &str = "molt-workspace-prefs";
/// Highest manifest/log schema version this build understands. Opening
/// refuses politely above it; listing stays possible (forward compatibility
/// is a feature of the list screen, not of opening).
pub const STORAGE_VERSION: u32 = 1;

/// The manifest version a workspace is RAISED to on its first chain prune
/// (WP4b stage 5): an older binary — which would read a pruned
/// `chain.state` as "no chain" and happily run the legacy counted path
/// with a partial view — refuses the whole workspace at the manifest gate
/// instead ("newer than supported"). Unpruned workspaces keep
/// [`STORAGE_VERSION`], so old binaries read them unchanged.
pub const STORAGE_VERSION_PRUNED: u32 = 2;

/// The manifest version a workspace is RAISED to when it is sealed at rest
/// under its recovery phrase (S6, `docs_archive/storage/backup_restore_design.md` §5.4):
/// an older binary — which would trip over the keyless directory with a raw
/// I/O error — refuses the whole workspace politely at the manifest gate
/// instead. Unsealing recomputes the floor (pruned chain present →
/// [`STORAGE_VERSION_PRUNED`], else [`STORAGE_VERSION`]), so a decrypted
/// workspace stays openable by older binaries when nothing else requires
/// newness.
pub const STORAGE_VERSION_SEALED: u32 = 3;

/// The manifest version a workspace is RAISED to on its first sealing-lock
/// write (`docs_archive/chain/chain_lock_design.md` §8): an older binary ignores
/// `chain_lock.state` and would sign freely where this seat promised or
/// accepted - a fork - so it refuses the whole workspace at the manifest
/// gate instead.
pub const STORAGE_VERSION_LOCK: u32 = 4;

/// The manifest version a workspace is RAISED to when its chain on disk
/// enables [`chain::BLOCK_V2_FEATURE`]: an older binary cannot verify the
/// blocks above the activation, so it refuses the workspace at the manifest
/// gate instead.
pub const STORAGE_VERSION_BLOCK_V2: u32 = 5;

/// The manifest version a workspace is RAISED to when its chain on disk
/// enables [`chain::RANK_FEATURE`]: an older binary would compare competing
/// blocks by identity alone and split from the newer seats.
pub const STORAGE_VERSION_RANK: u32 = 6;

/// Vault rotation requires unanimous cuts and device-local shares.
pub const STORAGE_VERSION_VAULT_ROTATION: u32 = 7;

/// The manifest version a workspace is RAISED to when its chain on disk
/// enables [`chain::FINAL_HOLD_FEATURE`]: an older binary would leave a
/// block the other seats hold.
pub const STORAGE_VERSION_FINAL_HOLD: u32 = 8;

/// The manifest version a workspace is RAISED to when its chain on disk
/// enables [`chain::CONSULATE_FEATURE`]: an older binary cannot parse the
/// blocks that follow.
pub const STORAGE_VERSION_CONSULATE: u32 = 9;

/// The manifest version a workspace is RAISED to when its chain on disk
/// enables [`diplomacy::DIPLOMACY_FEATURE`], like the Consulate's.
pub const STORAGE_VERSION_DIPLOMACY: u32 = 10;

/// The manifest version a workspace is RAISED to when its chain on disk
/// enables [`chain::CONSULATE_BOTS_FEATURE`], like the Consulate's.
pub const STORAGE_VERSION_CONSULATE_BOTS: u32 = 11;

/// The highest manifest version this build opens: a chain its walk refuses
/// for a feature switched off stays closed.
pub const STORAGE_VERSION_NEWEST: u32 =
    storage_version_newest(chain::CONSULATE_READY, diplomacy::DIPLOMACY_READY, chain::CONSULATE_BOTS_READY);

const fn storage_version_newest(consulate: bool, diplomacy: bool, bots: bool) -> u32 {
    if bots {
        STORAGE_VERSION_CONSULATE_BOTS
    } else if diplomacy {
        STORAGE_VERSION_DIPLOMACY
    } else if consulate {
        STORAGE_VERSION_CONSULATE
    } else {
        STORAGE_VERSION_FINAL_HOLD
    }
}

/// [`CryptoParams::sealed`] marker of the default at-rest state: key material
/// device-sealed under `~/.moltrepublic/device.key` (`keys/workspace.key` +
/// `keys/seed.sealed` present). Shared vocabulary with the export blob's
/// `at_rest` meta field (S4).
pub const SEALED_DEVICE: &str = "device";
/// [`CryptoParams::sealed`] marker of the phrase-sealed at-rest state (S6):
/// NO key material on disk — the workspace key is re-derived from the
/// recovery phrase + the manifest id on decrypt (derive-and-verify).
pub const SEALED_PHRASE: &str = "phrase";
/// [`CryptoParams::sealed`] marker of a FETCHED backup that has not been
/// opened yet (S7, `backup_restore_design.md` §10): the directory holds the
/// downloaded `.molt.enc` blob VERBATIM and nothing else — no key material,
/// no name (the name is inside the ciphertext). `DecryptWorkspace` with the
/// recovery phrase drives the verified restore pipeline.
pub const SEALED_RESTORED: &str = "restored";

/// `manifest.toml` — the plaintext identity card of a workspace directory.
/// Deliberately *minimal*: what the Open screen needs before the user
/// authorizes decryption, and nothing that leaks content (no roster, no
/// acting member handle). Written once at creation, rewritten only on rename.
///
/// Parsed leniently (`deny_unknown_fields` off, defaults where sensible):
/// manifests written by a newer node must stay listable by an older one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceManifest {
    /// Format marker, [`MANIFEST_FORMAT`].
    #[serde(default)]
    pub format: String,
    /// Schema version; opening checks `version <= STORAGE_VERSION`.
    #[serde(default)]
    pub version: u32,
    /// The identity card.
    pub workspace: ManifestWorkspace,
    /// Crypto parameters for the key-sealing path.
    #[serde(default)]
    pub crypto: CryptoParams,
}

/// The `[workspace]` table of the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestWorkspace {
    /// 32-byte hex id, derived from the seed + member identity.
    pub id: WorkspaceId,
    /// Display name (presentation only; may repeat across workspaces).
    pub name: String,
    /// Creation time, unix seconds.
    #[serde(default)]
    pub created: u64,
    /// Approval threshold (m). A plaintext copy for the list screen; the
    /// authoritative value is the `Founded` genesis event.
    #[serde(default)]
    pub rule_m: u8,
    /// Member count (n). Plaintext copy, like `rule_m`.
    #[serde(default)]
    pub rule_n: u8,
}

/// The `[crypto]` table of the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CryptoParams {
    /// Key-derivation for the (future, opt-in) passphrase sealing path.
    #[serde(default = "default_kdf")]
    pub kdf: String,
    /// The AEAD used for frames, snapshots and exports.
    #[serde(default = "default_cipher")]
    pub cipher: String,
    /// Path of the sealed workspace key, relative to the workspace dir.
    #[serde(default = "default_key_file")]
    pub key_file: String,
    /// The at-rest state: [`SEALED_DEVICE`] (default — key material sealed to
    /// the device key) or [`SEALED_PHRASE`] (S6 — no key material on disk;
    /// the recovery phrase is the credential). Additive: manifests written
    /// before this field default to `"device"`, which is exactly what they
    /// are — zero migration.
    #[serde(default = "default_sealed")]
    pub sealed: String,
}

impl Default for CryptoParams {
    fn default() -> Self {
        CryptoParams {
            kdf: default_kdf(),
            cipher: default_cipher(),
            key_file: default_key_file(),
            sealed: default_sealed(),
        }
    }
}

fn default_kdf() -> String {
    "argon2id".to_string()
}
fn default_cipher() -> String {
    "xchacha20poly1305".to_string()
}
/// The ONE place a workspace's sealed key may live, relative to its dir.
/// A manifest naming anything else is refused (`molt_storage::read_manifest`):
/// the path is joined and later zero-filled + unlinked by the seal, and a
/// synced or imported manifest is attacker-writable plaintext.
pub const DEFAULT_KEY_FILE: &str = "keys/workspace.key";

fn default_key_file() -> String {
    DEFAULT_KEY_FILE.to_string()
}
fn default_sealed() -> String {
    SEALED_DEVICE.to_string()
}

/// `prefs.toml` — per-workspace settings that are *this node's business*,
/// not shared history: they belong neither in the manifest (identity only)
/// nor in the event log (toggling a local backup must not fork history).
/// Rewritten atomically via `tmp/` on every change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePrefs {
    /// Format marker, [`PREFS_FORMAT`].
    #[serde(default)]
    pub format: String,
    /// Schema version.
    #[serde(default)]
    pub version: u32,
    /// Automatic S3 backup on/off.
    #[serde(default)]
    pub s3_backup: bool,
    /// Unix seconds of the last completed backup; `None` = never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup: Option<u64>,
    /// What the last confirmed upload held and where it went: an unchanged
    /// workspace skips the next one. This node's bookkeeping, dropped on import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_mark: Option<BackupMark>,
    /// Legacy marker: this republic was founded by the pre-network
    /// in-process simulation (its other members never existed as real
    /// nodes). **Inert in production** — no engine spawns fake peers, and
    /// governance never counts for peers; only the demo-mesh test seam
    /// reads it to decide which loopback contexts get demo peers. Kept so
    /// old prefs files stay parseable and honestly labeled.
    #[serde(default)]
    pub simulated_members: bool,
    /// MY shares: chat message id (hex) → absolute local source path, so
    /// this node can keep serving downloads across restarts. Strictly this
    /// node's business — prefs.toml never crosses the wire and is not
    /// history (the paths would leak the local filesystem layout).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub shared_files: std::collections::BTreeMap<String, String>,
    /// The STAMP of each of my shares at share time: chat message id (hex)
    /// → the source file's mtime (unix seconds; 0 = unreadable). A share is
    /// immutable (`mcp_agent_friction_fixes_round_3.md` D1) - together with
    /// the share's own `size` this is what tells a replaced file from the
    /// one the republic voted on. Node-local like the paths beside it.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub shared_file_mtimes: std::collections::BTreeMap<String, u64>,
    /// Local channel keys map to cursor ids. A `seen:<id>` key names
    /// the channel of a read exception beyond its cursor.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub read_cursors: std::collections::BTreeMap<String, String>,
    /// Threads this seat FORGOT (`docs_archive/chat/chat_threads_lifecycle.md` D2): topic
    /// name → the id (hex) of the thread's newest message at the time. That
    /// message and every one before it in this seat's log stay hidden; a
    /// message arriving later brings the thread back. Id-addressed like the
    /// read cursors, never a stamp: a peer writing in the same second must
    /// not vanish. This seat's business only, never on the wire.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub forgotten_threads: std::collections::BTreeMap<String, String>,
    /// The LOCAL-COPY registry (`wiki_files_and_images.md` §3.2): full
    /// sha256 hex → absolute path of a VERIFIED copy on this device (a
    /// download whose checksum matched, an own share). Read by
    /// [`Command::ResolveUpload`], cleared per entry when the file is gone.
    /// Paths, so never wire, never history, never serialized for an agent.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub local_copies: std::collections::BTreeMap<String, String>,
    /// Where this seat keeps the mirrored pieces (`docs_archive/files/mirroring.md`
    /// §3.5); empty = `<workspace root>/../mirror/<republic-id>/`. Private,
    /// any-path: GUI/config-only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mirror_dir: String,
    /// This node's presence MEMORY: member name → unix seconds it was last
    /// observed (a real sighting, or the roster event that put it in the
    /// republic — the founding is one). Local convenience like the rest of
    /// the prefs: never history, never on the wire, and deliberately NOT
    /// chained — who was online when is nobody else's business and would
    /// need no consensus. Without it a restart reads every seat back as
    /// [`MemberInfo::NEVER`], which on a republic this node founded itself
    /// is simply false.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub last_seen: std::collections::BTreeMap<String, u64>,
    /// Member name → the capabilities its last status frame announced
    /// (`recovery_auto_approval.md` §7e). Kept here, beside the presence
    /// memory, so a restart and a restored backup keep it.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub seat_caps: std::collections::BTreeMap<String, Vec<String>>,
    /// B7: this seat has kept a `chain_lock.state`. Set, with the file
    /// missing, means the seat may have promised and forgot (§6 amnesia).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chain_lock: bool,
    /// Item 2: an import's lock state is unknown - the device it came from
    /// may have promised after the export. Amnesiac once the chain runs
    /// Strict Order Mode, until the others' answers clear it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lock_unknown: bool,
    /// An import: the branch choices the device it came from signed are
    /// unknown; the open records the import height as an incarnation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub branch_unknown: bool,
    /// Unix seconds this device joined its group by a restore's Welcome
    /// (gap 22); 0 = founded, joined at the founding, or imported.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub joined_at: u64,
    /// [`WorkspaceInfo::dao_key`], for a workspace that is not open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dao_key: bool,
}

/// The record of a confirmed backup upload (`backup_restore_design.md` §6.4a).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupMark {
    /// Content fingerprint of the uploaded export, hex.
    pub fingerprint: String,
    /// Fingerprint of the bucket target it went to, hex.
    pub target: String,
    /// The uploaded object's key.
    pub object: String,
    /// The uploaded object's size; a mark from before it skips the check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

impl Default for WorkspacePrefs {
    fn default() -> Self {
        WorkspacePrefs {
            format: PREFS_FORMAT.to_string(),
            version: STORAGE_VERSION,
            s3_backup: false,
            last_backup: None,
            backup_mark: None,
            simulated_members: false,
            shared_files: std::collections::BTreeMap::new(),
            shared_file_mtimes: std::collections::BTreeMap::new(),
            read_cursors: std::collections::BTreeMap::new(),
            forgotten_threads: std::collections::BTreeMap::new(),
            local_copies: std::collections::BTreeMap::new(),
            last_seen: std::collections::BTreeMap::new(),
            seat_caps: std::collections::BTreeMap::new(),
            mirror_dir: String::new(),
            chain_lock: false,
            lock_unknown: false,
            branch_unknown: false,
            joined_at: 0,
            dao_key: false,
        }
    }
}

/// Format marker of `transport.state` (the node-local encrypted transport
/// bookkeeping file — concept-transport-simplex-tor.md §6). v2 added the
/// `identity_sk` field (additive; a v1 file loads with it defaulting to
/// `None`); v3 added `nostr_sk` the same way; v4 added the Nostr transport
/// shape (`kind`, `relays`, `rotation_seed`, `relay_cursors` — all additive,
/// `nostr_transport_marmot.md` §4.1/N4).
pub const TRANSPORT_STATE_VERSION: u32 = 4;

/// Which transport family a workspace's `transport.state` describes. Absent
/// (`None`) on every pre-N4 file — those are queue-shaped (the loopback test
/// transport today; SMP historically) and keep being classified by their
/// field shape. The discriminator exists so the resume/offline gates read
/// KIND, not shape (`nostr_n05_engine_inventory.md` §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    /// A Nostr-relay workspace (N4+): group traffic as kind-445 events over
    /// the workspace relay list; no queues, no per-pair mesh.
    Nostr,
}

/// The outbound half of one delivery cursor: how far this node's log has
/// been fanned out to one peer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundCursor {
    /// The last local log seq whose fan-out to this peer was accepted by
    /// the transport (the outbox resumes at `log_seq + 1`).
    pub log_seq: u64,
    /// Wire messages sent on this link so far (each message carries the
    /// next value — the receiver's dedup/order key).
    pub wire_seq: u64,
    /// Delivery guarantee §4.4: every OWN wire-relevant seq at or below this
    /// is confirmed ENGINE-accepted by the peer (advanced from its ACK
    /// frames against our own log) — the rewind target on every leg
    /// re-establishment. Additive; 0 until the first ack.
    #[serde(default)]
    pub acked_floor: u64,
    /// Whether an ACK from this peer was ever received (the mixed-version
    /// gate §4.8: rewind/resend semantics activate only for proven-updated
    /// peers — an old peer keeps exactly the pre-guarantee behavior).
    #[serde(default)]
    pub ack_seen: bool,
    /// Bumped on every rewind: salts the resend msg ids (§4.5) so the
    /// receiver's completed-id ring can never swallow a resend unread.
    #[serde(default)]
    pub resend_epoch: u32,
    /// The peer's last sheet acked seqs above our own log: it describes a
    /// previous incarnation of this seat, so nothing it claims is proven.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ack_ahead: bool,
    /// Stall rounds that re-offered to this peer during the current
    /// ack-ahead episode; past the give-up count it is no longer re-offered
    /// to until a plausible sheet ends the episode.
    #[serde(default, skip_serializing_if = "u32_is_zero")]
    pub ahead_rounds: u32,
    /// The peer's `high` when the ack-ahead episode began: a later sheet
    /// at or above it may still carry that stale window and ends nothing.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub ahead_high: u64,
    /// The `high` of the last sheet that moved `acked_floor`.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub ack_high: u64,
    /// The peer's stamp on the last sheet that moved `acked_floor` (0 =
    /// none, or an older peer): only a sheet stamped later may rewind.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub ack_at: u64,
    /// The floor a regression episode rewound from; it ends once the floor
    /// is back there (0 = none).
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub regressed_from: u64,
}

/// The receive-side accept window (delivery guarantee,
/// `docs_archive/transport/delivery_guarantee.md` §4.2): per SENDER, which of that sender's log seqs
/// this node's engine has accepted. It is both the envelope-level dedup (a
/// resent envelope must never re-apply — G2) and the payload of the mesh ACK
/// frame the sender trims its resend range with. `high` is the highest
/// accepted seq; `bits` marks the [`ACCEPT_WINDOW_BITS`] seqs directly below
/// it (bit offset `high - 1 - seq`, little-endian across `u64` words). Seqs
/// below the window read as accepted (aged out — W is large against the
/// resend cadence, so nothing legit lingers there unconfirmed). The bit
/// positions live in the sender's LOG seq space, which contains its own
/// events only sparsely — a zero bit is "not seen", never by itself "lost";
/// only the sender can diff it against what it actually sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedWindow {
    /// Highest accepted seq from this sender (0 = nothing accepted yet).
    #[serde(default)]
    pub high: u64,
    /// Accept marks for the `ACCEPT_WINDOW_BITS` seqs below `high`; missing
    /// or short vectors read as all-zero (serde-additive).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bits: Vec<u64>,
    /// Receiver-local: every envelope this sender owes at or below it is
    /// accepted or proven unfillable; nothing is accepted above
    /// `frontier + ACCEPT_WINDOW_BITS`. 0 = not tracked (reads as `high`).
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub frontier: u64,
    /// Receiver-local: accepted seqs above `frontier` as `(prev_seq, seq)`,
    /// so the frontier can climb through them after a restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<(u64, u64)>,
    /// Highest outstanding position learned from a hold or listing. Local only.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub known: u64,
    /// Local gaps as (seq, waiting since or released, failed resends).
    /// Absent on older windows, which infer missing predecessors from links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gaps: Option<Vec<(u64, Option<u64>, u8)>>,
    /// Local chat reference waits as (seq, predecessor, first known arrival).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_refs: Vec<(u64, u64, u64)>,
    /// Receiver-local operations in FIFO order. The window owner is the
    /// authenticated sender. Never included in an acknowledgement sheet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parked_chat: Vec<(usize, MessageId, u64, ParkedChatOp)>,
    /// First local log position of this sender's current device.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub reaction_start: u64,
    /// Highest chain frame heard here. Older states used the accepted high.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_high: Option<u64>,
    /// Applied but still owed, as (predecessor, first, last). Local only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub early: Vec<(u64, u64, u64)>,
    /// Receiver-local: how this window came to be ([`RestoreProof`]);
    /// absent on every window an older build wrote.
    #[serde(default, skip_serializing_if = "RestoreProof::is_unknown")]
    pub proof: RestoreProof,
}

/// A queued chat operation whose target has not arrived yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParkedChatOp {
    /// Emoji and explicit direction, or an older toggle.
    React(String, Option<ReactOp>),
    /// Remove the author's own message.
    Delete,
    /// Withdraw the author's shared file.
    FileRemove,
}

/// Where an [`AcceptedWindow`] came from. Decoding is tolerant: a value
/// this build does not know (a development build's) reads as `Unknown`, so
/// a workspace never fails to open over it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreProof {
    /// Written by an older build: nothing known about the sender's restores.
    #[default]
    Unknown,
    /// Born by first contact in this build: every later restore of the
    /// sender reaches it as a re-key merge.
    Current,
    /// Reset by the re-key merge of the sender's restore.
    Merge,
    /// Reset by the operator (`Command::ResyncSeat`).
    Operator,
}

impl<'de> Deserialize<'de> for RestoreProof {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(d)?.as_str() {
            "current" => RestoreProof::Current,
            "merge" => RestoreProof::Merge,
            "operator" => RestoreProof::Operator,
            _ => RestoreProof::Unknown,
        })
    }
}

impl RestoreProof {
    fn is_unknown(&self) -> bool {
        *self == RestoreProof::Unknown
    }

    /// Whether a reset made this window owe the sender's stream from its
    /// start.
    #[must_use]
    pub fn is_reset(self) -> bool {
        matches!(self, RestoreProof::Merge | RestoreProof::Operator)
    }

    /// The log label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            RestoreProof::Unknown => "unknown",
            RestoreProof::Current => "current",
            RestoreProof::Merge => "merge",
            RestoreProof::Operator => "operator",
        }
    }
}

impl AcceptedWindow {
    /// The window as a peer may see it: the receiver-local fields stripped.
    #[must_use]
    pub fn for_sheet(&self) -> AcceptedWindow {
        AcceptedWindow { high: self.high, bits: self.bits.clone(), ..AcceptedWindow::default() }
    }
}

/// Width of [`AcceptedWindow`]: how many seqs below `high` keep explicit
/// accept marks before aging out as accepted.
pub const ACCEPT_WINDOW_BITS: u64 = 1024;
const ACCEPT_WINDOW_WORDS: usize = 16;
const _: () = assert!(ACCEPT_WINDOW_WORDS * 64 == 1024, "words must cover the window");

/// Split an in-window bit offset into its word index and bit position.
/// Callers guard `offset < ACCEPT_WINDOW_BITS`, so the conversion is total;
/// the fallback only defends against a future guard slip (reads miss, writes
/// no-op — never a panic, never a wrong bit).
fn window_word_bit(offset: u64) -> (usize, u64) {
    (usize::try_from(offset / 64).unwrap_or(usize::MAX), offset % 64)
}

impl AcceptedWindow {
    /// Whether `seq` counts as accepted: the high mark, a marked bit inside
    /// the window, or anything below the window (aged out).
    pub fn is_accepted(&self, seq: u64) -> bool {
        if self.high == 0 || seq > self.high {
            return false;
        }
        if seq == self.high {
            return true;
        }
        let offset = self.high - 1 - seq;
        if offset >= ACCEPT_WINDOW_BITS {
            return true; // below the window: treated accepted (aged out)
        }
        let (w, b) = window_word_bit(offset);
        self.bits.get(w).is_some_and(|word| word & (1u64 << b) != 0)
    }

    /// Record `seq` as accepted. `true` = fresh (apply it), `false` = already
    /// accepted (a duplicate — the caller drops the envelope). `seq 0` is
    /// never valid (log seqs start at 1) and is rejected outright — a
    /// crafted envelope must not reach the `high - 1 - seq` arithmetic
    /// (overflow-checks would turn it into an engine-killing panic).
    pub fn accept(&mut self, seq: u64) -> bool {
        if seq == 0 || self.is_accepted(seq) {
            return false;
        }
        if seq > self.high {
            let shift = seq - self.high;
            self.shift_up(shift);
            // the previous high becomes a below-high mark — unless there was
            // none (high 0) or it just aged past the window
            if self.high > 0 && shift <= ACCEPT_WINDOW_BITS {
                self.set(shift - 1);
            }
            self.high = seq;
        } else {
            self.set(self.high - 1 - seq);
        }
        true
    }

    /// Join a proven chain. Only its tail can still have explicit bits.
    pub fn accept_range(&mut self, first: u64, last: u64) {
        if first == 0 || first > last {
            return;
        }
        self.accept(last);
        for seq in first.max(self.high.saturating_sub(ACCEPT_WINDOW_BITS))..last {
            self.set(self.high - 1 - seq);
        }
    }

    /// Set the bit at `offset` (< [`ACCEPT_WINDOW_BITS`]).
    fn set(&mut self, offset: u64) {
        if self.bits.len() < ACCEPT_WINDOW_WORDS {
            self.bits.resize(ACCEPT_WINDOW_WORDS, 0);
        }
        let (w, b) = window_word_bit(offset);
        if let Some(word) = self.bits.get_mut(w) {
            *word |= 1u64 << b;
        }
    }

    /// Slide the window up by `by` seqs: every mark's offset grows by `by`;
    /// marks pushed past the window edge age out (they then READ as accepted).
    fn shift_up(&mut self, by: u64) {
        if self.bits.len() < ACCEPT_WINDOW_WORDS {
            self.bits.resize(ACCEPT_WINDOW_WORDS, 0);
        }
        if by >= ACCEPT_WINDOW_BITS {
            self.bits.iter_mut().for_each(|w| *w = 0);
            return;
        }
        let (words, bits) = window_word_bit(by);
        for w in (0..ACCEPT_WINDOW_WORDS).rev() {
            let lower = if w >= words { self.bits[w - words] } else { 0 };
            let carry = if bits > 0 && w > words {
                self.bits[w - words - 1] >> (64 - bits)
            } else {
                0
            };
            self.bits[w] = if bits > 0 { (lower << bits) | carry } else { lower };
        }
    }
}

/// One extra redundant queue on a [`MeshLink`] (Track B Stage 2, N-redundancy):
/// a queue's server + id, sharing the link's single per-direction wrap key
/// (`snd_wrap`/`rcv_wrap`). The primary (index 0) queue stays the scalar
/// `snd_*`/`rcv_*` fields; these are queues 1..N. All strings so `molt-core`
/// keeps no transport dependency.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QueueRef {
    /// The queue's server (`smp://fingerprint@host`; empty for the loopback hub).
    pub server: String,
    /// The queue id, lowercase hex.
    pub queue: String,
}

/// One peer's runtime **full-mesh handover** (concept §3.2/§3.3): the per-pair
/// queues a node uses to reach and hear one peer. All fields are strings so
/// `molt-core` keeps no transport dependency — `molt-net` parses them into a
/// `PeerLink`. `snd_*` is the peer's inbound queue this node SENDS to; `rcv_*`
/// is this node's own inbound queue it RECEIVES on from that peer (each party
/// owns the queue it receives on). Persisted so a reopened workspace rebuilds
/// its mesh without re-bootstrapping (real SMP queues live on their servers;
/// the ephemeral loopback hub rebuilds fresh). Track B Stage 2: `snd_extra`/
/// `rcv_extra` carry the redundant queues 1..N (additive).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshLink {
    /// The peer this link reaches.
    pub member: MemberId,
    /// The peer's inbound-queue server (`smp://fingerprint@host`; empty for the
    /// loopback hub).
    pub snd_server: String,
    /// The peer's inbound-queue id (lowercase hex) this node sends to.
    pub snd_queue: String,
    /// The wrap key of the peer's inbound queue (lowercase hex).
    pub snd_wrap: String,
    /// This node's own inbound-queue id (lowercase hex) it receives on from the
    /// peer.
    pub rcv_queue: String,
    /// The wrap key of this node's own inbound queue (lowercase hex).
    pub rcv_wrap: String,
    /// This node's own inbound-queue server (`smp://fingerprint@host`; empty =
    /// the transport's own server / loopback). Additive (Stage 0): an old
    /// `transport.state` without it reads as empty and resumes single-server
    /// exactly as before; a mesh spread across servers persists the real server
    /// here so the resumed leg subscribes on it, not a collapsed single one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rcv_server: String,
    /// EXTRA redundant queues (1..N) on the peer's inbound side this node SENDS
    /// to, sharing `snd_wrap`. Additive (Stage 2): an old `transport.state`
    /// without it reads as empty ⇒ a single-queue leg, exactly as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snd_extra: Vec<QueueRef>,
    /// EXTRA redundant queues (1..N) on this node's OWN inbound side it RECEIVES
    /// on from the peer, sharing `rcv_wrap`. Additive (Stage 2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rcv_extra: Vec<QueueRef>,
}

/// `transport.state` — node-local transport bookkeeping (concept §6):
/// delivery cursors today; per-queue wrapping keys, MLS ratchets and the
/// dedup windows join in later milestones. It must **not** live in the
/// shared log: two nodes' cursors legitimately differ, and the log stays
/// replayable shared history. Losing this file loses transport progress
/// (peers absorb the resulting resends via their dedup) — never shared
/// history, BUT since v3 it can also hold `nostr_sk`, a non-re-derivable
/// per-seat secret whose loss is permanent until a recovery ritual
/// re-anchors the seat (the storage read layer logs that loss loudly).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportState {
    /// Schema version ([`TRANSPORT_STATE_VERSION`]).
    #[serde(default)]
    pub version: u32,
    /// Per peer: how far our log is fanned out to them.
    #[serde(default)]
    pub outbound: BTreeMap<MemberId, OutboundCursor>,
    /// Per peer: the last inbound wire seq applied (their messages with a
    /// lower or equal seq are duplicates).
    #[serde(default)]
    pub inbound: BTreeMap<MemberId, u64>,
    /// The node's MLS group state (transport concept §6): an opaque
    /// [`molt_net::MlsMember`] snapshot — ratchets, the secret tree, key
    /// packages and the signer. Born in the founding ritual, overwritten (never
    /// appended) on every ratchet advance, so its deletion of old key material
    /// *is* forward secrecy. `None` before the ritual established a group.
    #[serde(default)]
    pub mls: Option<Vec<u8>>,
    /// The runtime full-mesh handovers (one per peer), established after
    /// founding by announcing per-pair queues in-band over MLS. Empty until the
    /// mesh is bootstrapped; a reopened workspace rebuilds its supervisor from
    /// these.
    #[serde(default)]
    pub mesh: Vec<MeshLink>,
    /// The transport's serialized queue **credentials** (opaque
    /// `molt_net::Transport::export_creds` bytes: recipient keys of our mesh
    /// queues + secured sender keys). Written on a clean close so a reopened
    /// node re-adopts the same queues and resumes the mesh; `None` before the
    /// first clean close (or for a credential-less transport). Sensitive — lives
    /// only inside the already-encrypted `transport.state`.
    #[serde(default)]
    pub smp_queues: Option<Vec<u8>>,
    /// This node's own **identity signing seed** (32-byte Ed25519 seed, what
    /// `ed25519_dalek::SigningKey::to_bytes()` returns), derived from the
    /// member's recovery phrase at founding/join and kept here so a reopened
    /// workspace can sign its governance approvals for the persistent chain
    /// without re-entering the phrase. Sensitive — lives only inside the
    /// already-encrypted `transport.state`; the same key also backs the
    /// persisted MLS signer (the Ed25519 pair of the three-anchor
    /// identity). `None` before a chain-aware founding.
    #[serde(default)]
    pub identity_sk: Option<Vec<u8>>,
    /// This node's own **Nostr transport secret** (32-byte secp256k1 scalar,
    /// the third anchor's private half — `nostr_transport_marmot.md` §3),
    /// derived at founding/join from the member's recovery phrase salted with
    /// the seat's single-use ticket, and kept here because the ticket dies
    /// with the ritual — the key is NOT re-derivable later. Sensitive — lives
    /// only inside the already-encrypted `transport.state`, exactly like
    /// `identity_sk`. `None` for legacy workspaces and for a recovered seat
    /// (the old device's ticket is gone; recovery-link v2 owns that story).
    #[serde(default)]
    pub nostr_sk: Option<Vec<u8>>,
    /// Per SENDER: which of that sender's log seqs this node's engine has
    /// accepted ([`AcceptedWindow`] — the delivery guarantee's envelope dedup
    /// and ACK payload). Additive: an old `transport.state` reads as empty ⇒
    /// everything arriving is fresh, exactly as before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accepted: BTreeMap<MemberId, AcceptedWindow>,
    /// The transport family (v4). `None` = a pre-N4 queue-shaped file; the
    /// resume gates fall back to shape-classification exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TransportKind>,
    /// The workspace's group relay list (normalized `ws://`/`wss://` URLs) —
    /// what the group agreed to publish/subscribe on, recorded at
    /// founding/join and (from N6) changed only by a `TransportPolicy` chain
    /// block. Dialing still passes the operator's ADR-0004 pool gates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<String>,
    /// The group's stable h-tag seed (32 bytes, `envelope::h_tag`), minted at
    /// founding and delivered only inside the authenticated Welcome. Secret —
    /// an observer holding it can compute every past and future window tag of
    /// the group; lives only inside the already-encrypted `transport.state`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation_seed: Option<Vec<u8>>,
    /// Per relay URL: the subscription cursor (`created_at` floor) the N5
    /// runtime resumes from (`RelayRuntime::cursors()` shape). Strictly an
    /// optimization — correctness rests on the ACK/rewind layer (§4.3).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub relay_cursors: BTreeMap<String, u64>,
    /// Per relay URL: the stored replay's page walk, so a resubscribe or a
    /// restart resumes it (`delivery_guarantee.md` §23). Supervisor-owned,
    /// rides `SaveTransport` beside the cursors.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub relay_walks: BTreeMap<String, RelayWalk>,
    /// The BROADCAST send cursor: ONE publish position for the whole republic,
    /// because one kind-445 event reaches every member (§4.1). The per-member
    /// ACK half — `acked_floor`/`ack_seen` — stays in [`Self::outbound`]; only
    /// the SEND position collapses.
    ///
    /// Additive at v4 with no version bump on purpose: `read_transport_state_at`
    /// answers `default()` for any file whose version exceeds the binary's, and
    /// that would throw away `nostr_sk`, which nothing can re-derive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupCursor>,
    /// Re-key Welcomes this coordinator still owes (`rekey_binding_plan.md`
    /// stage 1): re-sent at every open until a relay took one. An older
    /// build drops the list on rewrite and only loses the re-send.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rekey_welcomes: Vec<PendingRekeyWelcome>,
    /// Own MLS sender generations reserved per epoch (delivery guarantee
    /// §16): none at or above a mark was used. The engine's, written by its
    /// own synced message; an older build drops it on rewrite.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub own_marks: BTreeMap<u64, u32>,
    /// The file plane's resumable jobs (`docs_archive/files/mirroring.md` §3.2):
    /// the trickle sender's publish queue and the running piece fetches.
    /// Additive like `group`.
    #[serde(default, skip_serializing_if = "FileJobs::is_empty")]
    pub file_jobs: FileJobs,
    /// The mirror gossip (`docs_archive/files/mirroring.md` §3.4): this seat's
    /// declaration and every member's declaration and hold status.
    #[serde(default, skip_serializing_if = "MirrorState::is_default")]
    pub mirror: MirrorState,
    /// The seat's vault key material (`vault_ikm`, plan 1.3.2): derived
    /// from the phrase, kept because the phrase is gone at runtime.
    /// Sensitive like `identity_sk`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_seed: Option<vault::SecretBytes>,
    /// Vault receipts and decided reveals, last-wins per holder.
    #[serde(default, skip_serializing_if = "vault::VaultStatusStore::is_empty")]
    pub vault_status: vault::VaultStatusStore,
    /// Grants this seat applied that a reorg displaced (plan 1.4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vault_displaced: Vec<vault::VaultDisplacedGrant>,
    /// Grant ids this seat answered (effect gate E-V). `None`: written
    /// before the gate, so every applied grant counts as answered once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_answered: Option<Vec<String>>,
    /// Grant id -> its apply mark: the 24 h answer bound.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vault_applied: BTreeMap<String, vault::VaultApplyMark>,
    /// Each seat's key part status as its last status frame said.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub wallet_status: BTreeMap<MemberId, wallet::ShareStatus>,
    /// The purse's private view key, held without a key part (a
    /// phrase-only recovery). Sensitive like `vault_seed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallet_view: Option<vault::SecretBytes>,
    /// The purse address `WalletCreated` went out for (effect gate E-W2).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wallet_announced: String,
    /// N3: this device's transport key, once the chain showed it as the
    /// seat's anchor at a final height (a cut may prune that evidence).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub anchor_final: String,
    /// N3: stopped for a restore sealed at this height; a displacement
    /// lifts the stop only once this height is final. 0 = none.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub stop_held_at: u64,
    /// The highest final height this seat reached and that block's id
    /// (`persistent_chain.md` §7.5); engine-owned.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub final_reached: u64,
    /// The block id at [`Self::final_reached`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub final_reached_id: String,
    /// The transport key of the seat whose link restored this device: its
    /// claim of a final block counts alone until this device's own restore
    /// block is final (`persistent_chain.md` §7.8). Engine-owned; "" = none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub link_coordinator: String,
    /// Per peer: when its compaction hold last moved
    /// (`docs_archive/chain/log_compaction.md` F4b). Written only by the
    /// compaction round.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ack_progress: BTreeMap<MemberId, AckProgress>,
}

/// One peer's compaction-hold progress (F4b, ack-progress grace).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckProgress {
    /// The hold position seen at the last round.
    pub floor: u64,
    /// Unix seconds since which `floor` has not advanced.
    pub since: u64,
    /// Unix seconds of the last round that looked.
    pub checked: u64,
}

/// A seat's default mirror budget per republic: 1 GiB.
pub const MIRROR_QUOTA_DEFAULT: u64 = 1024 * 1024 * 1024;

fn mirror_on_default() -> bool {
    true
}

fn one_page() -> u16 {
    1
}

fn mirror_quota_default() -> u64 {
    MIRROR_QUOTA_DEFAULT
}

/// What this seat declared and what the members told it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorState {
    /// This seat mirrors persistent files (consent; on by default).
    #[serde(default = "mirror_on_default")]
    pub on: bool,
    /// This seat's total mirror budget for the republic, bytes.
    #[serde(default = "mirror_quota_default")]
    pub quota: u64,
    /// Revision of this seat's declaration (unix seconds of the change).
    #[serde(default)]
    pub rev: u64,
    /// The other members' declarations, last-wins by revision.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decls: BTreeMap<MemberId, MirrorDecl>,
    /// The other members' hold status, as last reported.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub status: BTreeMap<MemberId, Vec<MirrorHold>>,
    /// The series this seat mirrors, by share id hex.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub jobs: BTreeMap<String, MirrorJob>,
}

impl Default for MirrorState {
    fn default() -> Self {
        MirrorState {
            on: true,
            quota: MIRROR_QUOTA_DEFAULT,
            rev: 0,
            decls: BTreeMap::new(),
            status: BTreeMap::new(),
            jobs: BTreeMap::new(),
        }
    }
}

impl MirrorState {
    /// Nothing declared, nothing learned.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == MirrorState::default()
    }
}

/// One member's mirror declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorDecl {
    /// Consent.
    pub on: bool,
    /// Budget, bytes.
    pub quota: u64,
    /// Revision (unix seconds of the change).
    pub rev: u64,
}

/// One series a member holds: verified data pieces out of the count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorHold {
    /// The share message's stable id.
    pub id: MessageId,
    /// Verified data pieces.
    pub held: u32,
    /// The series' data piece count.
    pub of: u32,
}

/// The file plane's persisted jobs: a restart RESUMES each at its cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileJobs {
    /// The trickle sender's queue, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub publish: Vec<PublishJob>,
    /// The piece fetches in progress.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fetch: Vec<FetchJob>,
    /// The unix day (`secs / 86_400`) `sent_bytes` counts.
    #[serde(default)]
    pub sent_day: u64,
    /// Piece bytes the trickle sent on `sent_day` (the daily cap's counter).
    #[serde(default)]
    pub sent_bytes: u64,
}

impl FileJobs {
    /// Nothing queued and nothing counted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.publish.is_empty() && self.fetch.is_empty() && self.sent_bytes == 0
    }
}

/// One series (or a range of its pieces) the trickle sender publishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishJob {
    /// The share message id, lowercase hex.
    pub series: String,
    /// The share's content key (32 bytes).
    pub key: Vec<u8>,
    /// The local source path (node-local, like `prefs.shared_files`).
    pub path: String,
    /// The share's data piece count.
    pub count: u32,
    /// The share's byte length.
    pub size: u64,
    /// The share's manifest root, hex.
    pub root: String,
    /// The piece indices to publish, as inclusive ranges in publish order.
    pub ranges: Vec<(u32, u32)>,
    /// The position within `ranges` the next publish takes (the cursor).
    #[serde(default)]
    pub next: u32,
    /// The stamp announced as the series start.
    pub started_at: u64,
    /// `path` is a mirror's piece DIRECTORY of sealed pieces (one file per
    /// index) instead of the shared file: published as stored.
    #[serde(default)]
    pub stored: bool,
    /// K6: the source is this holder's own sealed wiki base, not a file -
    /// `path` is unused. Wins over `stored`. Additive: absent on every job
    /// written before the folded cut existed.
    #[serde(default)]
    pub wiki_base: bool,
    /// The source is a vault payload or base: its hash. Additive like
    /// `wiki_base`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
    /// The source is a file of a record from outside. Additive like `vault`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext: Option<ExtSource>,
    /// NIP-40: the unix deadline the pieces ask the relays to drop them at,
    /// a TEMPORARY share's own deadline. `None` for anything that must
    /// stay fetchable (`docs_archive/chat/chat_threads_lifecycle.md` §8.1). Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// Which file of the stores for content from outside a [`PublishJob`] reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtSource {
    /// Its store.
    pub book: ext_store::Book,
    /// Its name on this seat's disk.
    pub file: String,
    /// SHA-256 of its bytes, 64 hex.
    pub sha256: String,
    /// The key or partner it belongs to: files go out in turn by these.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    /// It is not whole here: pieces go out as they are, without the list of
    /// their hashes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub part: bool,
}

/// Whether bit `index` of a little-endian bitmap is set.
#[must_use]
pub fn bitmap_holds(bits: &[u8], index: u32) -> bool {
    let byte = usize::try_from(index / 8).unwrap_or(usize::MAX);
    bits.get(byte).is_some_and(|b| b & (1 << (index % 8)) != 0)
}

/// Set bit `index` of a little-endian bitmap (grown as needed).
pub fn bitmap_mark(bits: &mut Vec<u8>, index: u32) {
    let byte = usize::try_from(index / 8).unwrap_or(usize::MAX);
    if bits.len() <= byte {
        bits.resize(byte + 1, 0);
    }
    if let Some(b) = bits.get_mut(byte) {
        *b |= 1 << (index % 8);
    }
}

/// One piece fetch in progress on the requester side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchJob {
    /// The share message id, lowercase hex.
    pub series: String,
    /// The share's content key (32 bytes).
    pub key: Vec<u8>,
    /// The share's data piece count.
    pub count: u32,
    /// The share's byte length.
    pub size: u64,
    /// The share's manifest root, hex.
    pub root: String,
    /// The share's sha256, hex ("" on a share without one).
    pub checksum: String,
    /// The share's file name.
    pub name: String,
    /// The explicit destination the download named, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest: Option<String>,
    /// The session's download directory at the time of the request.
    pub default_dir: String,
    /// The series start stamp the sharer announced.
    pub started_at: u64,
    /// Verified data pieces, one bit per index (little-endian bit order).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<u8>,
}

impl FetchJob {
    /// Whether data piece `index` is verified on disk.
    #[must_use]
    pub fn holds(&self, index: u32) -> bool {
        bitmap_holds(&self.held, index)
    }

    /// Mark data piece `index` verified.
    pub fn mark(&mut self, index: u32) {
        bitmap_mark(&mut self.held, index);
    }

    /// Every verified data index below `count`.
    #[must_use]
    pub fn held_indices(&self) -> Vec<u32> {
        (0..self.count).filter(|i| self.holds(*i)).collect()
    }
}

/// One series this seat mirrors (`docs_archive/files/mirroring.md` §3.3): the
/// pieces live sealed in the mirror folder, one file per index; the
/// bitmap says which are verified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorJob {
    /// The share's data piece count.
    pub count: u32,
    /// The share's byte length.
    pub size: u64,
    /// The share's manifest root, hex.
    pub root: String,
    /// The share's content key (32 bytes).
    pub key: Vec<u8>,
    /// The series start stamp the sharer announced.
    pub started_at: u64,
    /// Verified data pieces, one bit per index.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<u8>,
    /// Every piece verified and the manifest pieces stored.
    #[serde(default)]
    pub complete: bool,
    /// Plaintext bytes held (the quota's counter).
    #[serde(default)]
    pub bytes: u64,
}

impl MirrorJob {
    /// Whether data piece `index` is verified in the store.
    #[must_use]
    pub fn holds(&self, index: u32) -> bool {
        bitmap_holds(&self.held, index)
    }

    /// Mark data piece `index` verified.
    pub fn mark(&mut self, index: u32) {
        bitmap_mark(&mut self.held, index);
    }

    /// Verified data pieces.
    #[must_use]
    pub fn held_count(&self) -> u32 {
        u32::try_from((0..self.count).filter(|i| self.holds(*i)).count()).unwrap_or(u32::MAX)
    }

    /// Every verified data index below `count`.
    #[must_use]
    pub fn held_indices(&self) -> Vec<u32> {
        (0..self.count).filter(|i| self.holds(*i)).collect()
    }
}

/// A re-key Welcome a coordinator still owes a restored seat: what a
/// restart needs to publish the commit again and re-send the Welcome.
/// Lives only inside the encrypted `transport.state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRekeyWelcome {
    /// The restored seat.
    pub member: MemberId,
    /// The seat's new transport anchor (the Welcome's address).
    pub to: String,
    /// The seat's anchor before this restore: a displaced block falls back
    /// to it, which holds the Welcome instead of ending it ("" = unknown).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// Height of the `Restored` block this re-key executes: a later one of
    /// the same seat makes the Welcome moot.
    pub height: u64,
    /// The raw MLS commit, published ahead of the Welcome.
    pub commit: Vec<u8>,
    /// The commit's carrier stamp.
    pub stamp: u64,
    /// The MLS Welcome bytes.
    pub welcome: Vec<u8>,
    /// The relays the restore card declared (where the device listens).
    #[serde(default)]
    pub link_relays: Vec<String>,
    /// The republic's founding stamp for the rejoiner (0 = unknown).
    #[serde(default)]
    pub founded_ts: u64,
    /// The coordinator's chain runs the new block format.
    #[serde(default)]
    pub block_v2: bool,
    /// [`Self::block_v2`]'s sibling: the seats its epoch already re-keyed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rekeyed: Vec<(MemberId, String)>,
    /// The Welcome never left: a lost commit may re-key the same request
    /// again. Absent = it may have.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
}

/// One relay's unfinished stored-replay walk: valid only for the same
/// subscription `key` under the same resume cursor `since`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayWalk {
    /// The subscription identity the walk was paged under.
    #[serde(default)]
    pub key: String,
    /// The resume cursor the walk started from (`None` = none).
    #[serde(default)]
    pub since: Option<u64>,
    /// The next page's upper bound.
    #[serde(default)]
    pub until: u64,
    /// Newest clamped `created_at` read so far.
    #[serde(default)]
    pub newest: Option<u64>,
}

/// The broadcast transport's send position and its resend budget.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupCursor {
    /// Last local log seq whose kind-445 publish at least one relay accepted.
    #[serde(default)]
    pub log_seq: u64,
    /// Resend rounds published inside the hour beginning at
    /// `resend_window_start`. PERSISTED, unlike the per-peer backoff: a crash
    /// loop must not re-publish the unacked tail to every relay on every start.
    #[serde(default)]
    pub resend_rounds: u32,
    /// Unix second the current resend hour began.
    #[serde(default)]
    pub resend_window_start: u64,
    /// A claim sheet spoke about this node's events since the last resend
    /// round — a listening, still-lagging peer is PROVEN. Grants the one
    /// budget-free heal round below (live incident 2026-08-09 §2).
    #[serde(default)]
    pub heal_evidence: bool,
    /// Evidence-driven rounds taken past a spent budget this hour (cap 1;
    /// resets with the window).
    #[serde(default)]
    pub heal_rounds: u32,
    /// Highest log seq ever published; a rewind lowers `log_seq`, never
    /// this. Above it an own envelope was never offered.
    #[serde(default)]
    pub offered: u64,
}

/// One event in a workspace's append-only history: the envelope every log
/// frame carries. `apply(event)` in the engine is the only thing that
/// mutates workspace state — replaying the log from zero reconstructs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    /// Strictly monotonic per workspace; the log's primary key.
    pub seq: u64,
    /// Unix seconds (engine clock at event creation).
    pub ts: u64,
    /// Who caused it (member handle for now; MLS leaf identity later).
    pub by: MemberId,
    /// What happened.
    pub body: WorkspaceEvent,
    /// In-order delivery chain (delivery guarantee G7): the seq of this
    /// author's PREVIOUS own ackable envelope (`MlsCommit`s excluded — they
    /// never reach a peer's engine), stamped at record time. A receiver
    /// holds this envelope until `prev_seq` is in its accept window, so a
    /// resent predecessor can never be applied AFTER its successor. `0` =
    /// no predecessor / a pre-G7 writer — delivered unordered, exactly the
    /// legacy behavior (and serialized-away, so every pre-G7 byte fixture,
    /// log frame and hash stays identical).
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub prev_seq: u64,
}

/// `skip_serializing_if` helper: keeps `prev_seq: 0` (legacy/no-chain) off
/// the wire and out of the log bytes.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn u64_is_zero(v: &u64) -> bool {
    *v == 0
}

/// One member's anchored identity: the per-workspace Ed25519 public key
/// derived from that member's own recovery phrase (transport concept
/// §3.3 — "all keys derive from this phrase" holds for every member).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberIdentity {
    /// The member's display name (their own choice, delivered with the
    /// invite activation).
    pub member: MemberId,
    /// The identity public key, lowercase hex (32 bytes Ed25519).
    pub identity_pk: String,
    /// The member's Nostr transport anchor: a 32-byte x-only BIP-340
    /// secp256k1 public key, lowercase hex in the signed bytes (the third
    /// anchor — `nostr_transport_marmot.md` §3). Ticket-salted per seat, so
    /// one person presents a different key in every republic. Additive
    /// (`#[serde(default)]`) so old persisted logs still decode; an empty
    /// value only ever occurs for that legacy data — the one founding path
    /// always fills it.
    #[serde(default)]
    pub nostr_pk: String,
    /// The seat's vault key (X25519, lowercase hex), only in a roster-v6
    /// founding table (`docs_archive/vault/vault_threshold_disclosure.md` §6).
    /// Empty everywhere else, and then absent on the wire.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vault_pk: String,
}

/// One member's founding attestation: a signature with their identity key
/// over [`roster_canonical_bytes`] of the final table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterAttestation {
    /// The signing member.
    pub member: MemberId,
    /// The Ed25519 signature, lowercase hex (64 bytes).
    pub sig: String,
}

/// The complete sealed roster the founder distributes to every member at the
/// end of the ritual, so each writes its **own** `Founded` genesis (own seed,
/// own local workspace) from the same shared constitution. The member fills
/// in its own local `member` handle when materialising.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedRoster {
    /// The republic's display name.
    pub name: String,
    /// The neutral, content-derived republic id (the roster salt).
    pub republic_id: String,
    /// Approval threshold (m).
    pub rule_m: u8,
    /// Member count (n).
    pub rule_n: u8,
    /// Member handles in ritual order (founder first, then invite order).
    pub roster: Vec<MemberId>,
    /// name → identity key, same order.
    pub identities: Vec<MemberIdentity>,
    /// Every member's signature over the canonical table.
    pub attestations: Vec<RosterAttestation>,
    /// The group's relay pool, bound into the signed bytes since v4. A
    /// verifier recomputes over exactly this list, so a founder cannot seal a
    /// pool different from the one everybody ratified.
    #[serde(default)]
    pub relays: Vec<String>,
    /// The deliberated free-text charter every member ratified (concept §3.3).
    #[serde(default)]
    pub agenda: String,
    /// The ratified feature set (roster-v5, `charter_features.md`): the
    /// optional surfaces this republic activates, sorted + deduped. `None`
    /// on every pre-v5 roster — and `None` is what keeps those verifying
    /// (the canonical bytes stay v4). `Some([])` = deliberately none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
    /// Unix seconds of the founding: the founder's stamp when it proposed
    /// the charter, written into every member's genesis envelope so each
    /// copy reports the same date. Display metadata, NOT in the signed
    /// bytes (blocks carry no time); 0 = unknown, the writer uses its own
    /// clock. A receiver clamps it to its own "now".
    #[serde(default)]
    pub founded_ts: u64,
}

impl SealedRoster {
    /// Build the local `Founded` genesis envelope for a member. The single
    /// place a `Founded` body is constructed for a real founding, so a new
    /// genesis field cannot be forgotten at one of the call sites (founder
    /// finalize, GUI join, standalone join). `member` is this node's own local
    /// handle; `ts` the founding timestamp.
    pub fn into_genesis(&self, member: &str, ts: u64) -> EventEnvelope {
        EventEnvelope { prev_seq: 0,
            seq: 1,
            ts,
            by: member.to_string(),
            body: WorkspaceEvent::Founded {
                name: self.name.clone(),
                rule_m: self.rule_m,
                rule_n: self.rule_n,
                member: member.to_string(),
                roster: self.roster.clone(),
                identities: self.identities.clone(),
                attestations: self.attestations.clone(),
                republic_id: self.republic_id.clone(),
                agenda: self.agenda.clone(),
                relays: self.relays.clone(),
                features: self.features.clone(),
            },
        }
    }
}

/// Append one `u32`-length-prefixed (little-endian) byte string — THE
/// framing every canonical byte layout in this workspace uses
/// ([`roster_canonical_bytes`], the chain's `approval_bytes` /
/// `block_link_bytes` / `checkpoint_canonical_bytes`, and
/// `molt_storage::republic_id`), so the layouts stay siblings and a field
/// can never be extended by a longer neighbour. Length-prefixed rather than
/// separator-joined for the injectivity reason the storage crate records
/// on `republic_id`: a member-supplied field may carry any byte.
pub fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(
        &u32::try_from(b.len())
            .expect("field exceeds the u32/u64 framing - ambiguous signed bytes are never written")
            .to_le_bytes(),
    );
    out.extend_from_slice(b);
}

/// Append a `u32` (little-endian) entry COUNT — the run header that keeps
/// a counted run injective once it is no longer the last field (see the
/// member-run note in [`roster_canonical_bytes`]). The chain layouts count
/// with `u64`, deliberately their own width: [`put_count_u64`].
pub fn put_count(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(
        &u32::try_from(n)
            .expect("field exceeds the u32/u64 framing - ambiguous signed bytes are never written")
            .to_le_bytes(),
    );
}

/// [`put_count`] at the chain layouts' own width: a `u64` (little-endian)
/// entry count.
pub(crate) fn put_count_u64(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(
        &u64::try_from(n)
            .expect("field exceeds the u32/u64 framing - ambiguous signed bytes are never written")
            .to_le_bytes(),
    );
}

/// The one canonical serialization of a roster table — what every member
/// signs during the founding ritual's seal round and what every verifier
/// reconstructs. Length-prefixed fields, entries in the given order (the
/// ritual fixes the order: founder first, then invite order). v3 bound the
/// per-member `nostr_pk` (the third anchor).
///
/// **v4 binds the RELAY POOL** (`relay_topology_plan.md` R3, user-ratified
/// 2026-08-02). The pool decides who can reach whom — relays do not federate —
/// so it is as constitutional as the roster itself, and every member ratifies
/// it by signing these bytes.
///
/// Order is preserved, not sorted — but NOT because of dial priority: the
/// relay runtime connects to every relay concurrently, and the priority order
/// in `relay_pool.md` belongs to the node's LOCAL pool, which is a different
/// list. The order is signed because members ratify the list as they were
/// shown it, because the invite↔Welcome equality check compares the lists
/// element-wise, and because the recovery mint subsets them with `take`.
///
/// v4 also COUNTS the member run and length-prefixes `ws_id`, which v3 wrote
/// raw ahead of two single bytes. That boundary was not self-delimiting, so `("ab", 1, …)` and
/// `("a", 0x62, …)` produce overlapping prefixes. It is not exploitable
/// today — `republic_id` is always 64 hex chars — but the sibling layout
/// `molt-republic-id-v2` was length-prefixed for exactly this class after a
/// forged larger founding table collided, and an unframed field in a hash
/// preimage should not survive a version bump that is already rewriting it.
///
/// **v5 binds the ratified FEATURE SET** (`docs_archive/ritual/charter_features.md`
/// D2, user-decided 2026-08-11) — and it is **conditional on presence**,
/// the [`ChainChange::Membership`](crate::chain::ChainChange) precedent
/// lifted to the tag: `features: None` emits bytes **identical to v4** (tag
/// included), so every live v4 republic's genesis keeps verifying; `Some`
/// emits the v5 tag plus the feature run as the final field. `Some([])` is
/// a real, distinct value — a founder that deselected everything.
///
/// **v6 binds each seat's VAULT KEY** (`docs_archive/vault/vault_threshold_disclosure.md`
/// §6) as the fourth field of its member run, conditional on presence like
/// v5: a table with no `vault_pk` emits v5 (or v4) bytes unchanged. A v6
/// table without features writes an empty feature run - the same bytes as
/// `Some([])` - so the verifiers refuse a keyed table without a feature set
/// (every seat keyed, `features` present).
pub fn roster_canonical_bytes(
    ws_id: &str,
    rule_m: u8,
    rule_n: u8,
    members: &[MemberIdentity],
    agenda: &str,
    relays: &[String],
    features: Option<&[String]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    let keyed = members.iter().any(|m| !m.vault_pk.is_empty());
    out.extend_from_slice(if keyed {
        b"molt-roster-v6\0".as_slice()
    } else if features.is_some() {
        b"molt-roster-v5\0".as_slice()
    } else {
        b"molt-roster-v4\0".as_slice()
    });
    let id = ws_id.as_bytes();
    put_bytes(&mut out, id);
    out.push(rule_m);
    out.push(rule_n);
    // COUNT the member run. v3 got away without one because the agenda was
    // the last field and had to exhaust the buffer; appending the relay run
    // after it removed that implicit delimiter, and an uncounted run then
    // collides — a one-member table byte-matches a zero-member table whose
    // agenda and relay absorb the same bytes. Same class as the separator-only
    // `republic_id` that let a forged larger founding table collide.
    put_count(&mut out, members.len());
    for m in members {
        let name = m.member.as_bytes();
        put_bytes(&mut out, name);
        let pk = m.identity_pk.as_bytes();
        put_bytes(&mut out, pk);
        // the third anchor rides inside each member's length-prefixed run;
        // a legacy (empty) value length-prefixes as 0 — no special casing
        // that could collide two different rosters onto one byte form
        let npk = m.nostr_pk.as_bytes();
        put_bytes(&mut out, npk);
        if keyed {
            put_bytes(&mut out, m.vault_pk.as_bytes());
        }
    }
    // the deliberated charter (DAO name is already folded into the republic id
    // that salts ws_id; the free-text agenda is bound here) — every member's
    // seal signature is its ratification of exactly these bytes
    let ag = agenda.as_bytes();
    put_bytes(&mut out, ag);
    // the group's relay pool: entry-COUNTED then each entry length-prefixed,
    // so the preimage stays injective for any pool content and the field
    // cannot be extended by a longer neighbour
    put_count(&mut out, relays.len());
    for r in relays {
        let b = r.as_bytes();
        put_bytes(&mut out, b);
    }
    // v5: the ratified feature set — entry-COUNTED then each key
    // length-prefixed, like the relay run. Written only when present, so a
    // legacy (None) table stays byte-identical to v4.
    if let Some(f) = features.or(if keyed { Some(&[]) } else { None }) {
        put_count(&mut out, f.len());
        for k in f {
            let b = k.as_bytes();
            put_bytes(&mut out, b);
        }
    }
    out
}

/// The explicit direction of a reaction event (chat bus). The **sender**
/// computes the toggle outcome against its own state and puts the result on
/// the wire; the applier treats it as an idempotent set/unset, so
/// at-least-once redelivery (the transport redelivers un-acked frames after a
/// hard crash; the MLS path has no wire-seq cursor) can never invert a reaction.
///
/// Mixed-version degradation (accepted, chat-bus Q3 posture): an OLD reader
/// drops the unknown `op` field on decode and still *toggles*, so a
/// redelivered duplicate can invert the reaction on that old node only —
/// acceptable while versions are mixed, gone once it upgrades and replays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactOp {
    /// Set the member's reaction to this emoji (a no-op when already set —
    /// one reaction per member, so any other emoji of theirs is cleared).
    Add,
    /// Clear the member's reaction of this emoji (a no-op when absent).
    Remove,
}

/// What can happen in a workspace. **Additive-only evolution**: new kinds
/// append variants; an older reader that meets an unknown variant must not
/// write to that workspace (applying a partial history would fork state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkspaceEvent {
    /// seq 1, exactly once: who this republic is. Rule, roster and the
    /// acting member never exist outside the event stream. Since the
    /// founding ritual precedes the workspace (transport concept §3.3),
    /// the genesis carries the complete identity table and all n
    /// attestations — the member list is sealed from birth. (Both fields
    /// default empty so pre-ritual logs stay readable.)
    Founded {
        /// Display name at founding.
        name: String,
        /// Approval threshold (m).
        rule_m: u8,
        /// Member count (n).
        rule_n: u8,
        /// The acting member on this node.
        member: MemberId,
        /// The full, final member roster (there are no open seats).
        roster: Vec<MemberId>,
        /// name → identity key, founder first, then invite order.
        #[serde(default)]
        identities: Vec<MemberIdentity>,
        /// Every member's signature over the canonical table.
        #[serde(default)]
        attestations: Vec<RosterAttestation>,
        /// The republic's neutral, content-derived id
        /// ([`crate::roster_canonical_bytes`]' salt) the attestations were
        /// signed over — stored so every member verifies against the same
        /// value, independent of its own local workspace id. Empty on
        /// pre-republic-id genesis frames.
        #[serde(default)]
        republic_id: String,
        /// The deliberated charter: a free-text agenda the members agreed on
        /// and every one ratified with their seal signature before the
        /// workspace opened (transport concept §3.3). Immutable from birth,
        /// like the roster. Empty on a genesis founded without deliberation.
        #[serde(default)]
        agenda: String,
        /// The ratified relay pool (v4). Stored here for the same reason as
        /// `republic_id`: a reader holding only the log must be able to
        /// recompute the exact bytes the attestations above were signed over.
        #[serde(default)]
        relays: Vec<String>,
        /// The ratified feature set (roster-v5). Stored for the same
        /// recompute reason as `relays`; `None` on every pre-v5 genesis,
        /// and presence decides the tag the verifier recomputes under.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        features: Option<Vec<String>>,
    },
    /// A seat filled via invite.
    MemberJoined {
        /// The joining member.
        member: MemberId,
    },
    /// A chat message was posted (the existing typed schema).
    Chat(ChatMessage),
    /// A member's emoji reaction on a chat message changed.
    ChatReacted {
        /// Message position in the chat log (0-based). Legacy addressing —
        /// applied only when `id` is absent (pre-chat-bus log entries);
        /// new events still record the position for older readers.
        index: u64,
        /// The target message's stable id (chat bus; additive — `None` on
        /// legacy log entries). Preferred over `index` when present.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<MessageId>,
        /// The reaction emoji.
        emoji: String,
        /// Who reacted.
        by: MemberId,
        /// The explicit, idempotent direction (additive — `None` on legacy
        /// log entries, which replay with the original toggle semantics).
        /// New senders always resolve the toggle locally and record
        /// `Some(..)`, so duplicates on the wire are harmless. See
        /// [`ReactOp`] for the accepted mixed-version degradation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        op: Option<ReactOp>,
    },
    /// A chat message was wiped; only the deletion notice remains.
    ChatDeleted {
        /// Message position in the chat log (0-based). Legacy addressing —
        /// applied only when `id` is absent (pre-chat-bus log entries);
        /// new events still record the position for older readers.
        index: u64,
        /// The target message's stable id (chat bus; additive — `None` on
        /// legacy log entries). Preferred over `index` when present.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<MessageId>,
        /// Who deleted it.
        by: MemberId,
    },
    /// The sharer deleted a shared file from their disk — the share at
    /// this chat position is unavailable from now on.
    FileRemoved {
        /// The share message's position in the chat log (0-based). Legacy
        /// addressing — applied only when `id` is absent (pre-chat-bus log
        /// entries); new events still record the position for older readers.
        index: u64,
        /// The share message's stable id (chat bus; additive — `None` on
        /// legacy log entries). Preferred over `index` when present.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<MessageId>,
        /// The sharer.
        by: MemberId,
    },
    /// A member confirmed reading these messages (read receipts). Batched —
    /// one event carries a whole channel-open's worth of ids, encrypted once
    /// and fanned out like any chat event. A post-chat-bus feature, so it
    /// addresses purely by stable id (no legacy `index` fallback: every
    /// message has an id by the time it can be read). `by` is bound to the
    /// authenticated link identity on receive (like [`WorkspaceEvent::ChatReacted`]),
    /// so a member cannot forge another's receipt. No `op` — reads are
    /// monotonic (insert-only), so at-least-once redelivery is a harmless
    /// idempotent set insert.
    ChatRead {
        /// The stable ids the sender has read.
        ids: Vec<MessageId>,
        /// Who read them.
        by: MemberId,
    },
    /// An object was put forward for threshold approval.
    Proposed {
        /// The proposal id (assigned in delivery order).
        id: ProposalId,
        /// The gated target surface.
        surface: Surface,
        /// The surface-specific transition.
        payload: Value,
    },
    /// One member's approval landed on a pending proposal. On a chain-governed
    /// republic it also carries the member's **signature** over the committed
    /// change at a target chain `height` (the real threshold co-signature the
    /// committer bundles into the block); both default empty on the
    /// single-operator (non-chain) path.
    Approved {
        /// The proposal.
        id: ProposalId,
        /// The approving member.
        by: MemberId,
        /// The chain height the signature is bound to (0 on the legacy path).
        #[serde(default)]
        height: u64,
        /// The member's Ed25519 signature (hex) over
        /// [`crate::approval_bytes`] at `height` — empty on the legacy path.
        #[serde(default)]
        sig: String,
    },
    /// A6: a vote arrived for a height this republic has already left, so
    /// this node dropped it. Told, not swallowed - a partitioned seat spent
    /// round 3 approving into a void that answered like a success.
    VoteRefused {
        /// The proposal the vote was cast on.
        id: ProposalId,
        /// Whose vote was dropped.
        voter: MemberId,
        /// The height the dropped signature was bound to.
        #[serde(default)]
        height: u64,
        /// This node's head - what a counting signature must build on.
        #[serde(default)]
        head: u64,
        /// Set when the sender refused to SIGN `id` itself (`voter` is the
        /// sender), e.g. `base loading` for a cut. Absent on an older wire.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
    },
    /// A pending proposal was declined.
    Declined {
        /// The proposal.
        id: ProposalId,
        /// The declining member.
        by: MemberId,
        /// The sha256 content anchor of the payload the decliner SAW
        /// (the engine's `decline_payload_hash` formula — a cross-node
        /// contract like `molt-chat-legacy-id`; molt-core stays hash-free)
        /// (D1): a receiver registers the voice only against a record whose
        /// payload hashes identically — two proposers minting one id in a
        /// gossip round-trip must not cross votes. "" (older sender) keeps
        /// id-only semantics; skipped empty so the legacy wire shape stays
        /// byte-identical.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        hash: String,
    },
    /// A proposal reached the threshold; its payload joined the surface log.
    Applied {
        /// The proposal.
        id: ProposalId,
    },
    /// Roster presence checkpoint.
    MemberSeen {
        /// The member that was seen.
        member: MemberId,
        /// When (unix seconds).
        ts: u64,
    },
    /// A threshold-committed block was broadcast to the mesh (chain-governed
    /// republics). It rides the log purely as **transport** — the block is
    /// applied into the recipient's `chain.state`, not replayed from the log
    /// (`apply` treats it as a no-op). The committer authors it so the outbox
    /// fans it out; peers verify-and-append it on receipt.
    Committed(ChainBlock),
    /// A member asks the mesh for every persistent-chain block from `from_height`
    /// onward — the catch-up request a lagging or reconnecting node broadcasts.
    /// Any peer that is further ahead re-serves those blocks (as `Committed`) from
    /// its own `chain.state`, so a single survivor with the full chain suffices.
    /// Transport-only, like `Committed` (`apply` is a no-op).
    ChainRequest {
        /// The first height the requester is missing (its `head + 1`) - or,
        /// on a fork, its estimate of the fork point.
        from_height: u64,
        /// The requester's own `(height, hash)` samples, head first, going
        /// back geometrically (`docs_archive/chain/chain_reorg.md` R5): a server
        /// that holds another branch serves from the highest matching
        /// sample instead of `from_height`. Empty on a plain catch-up; an
        /// older server ignores it.
        #[serde(default)]
        known: Vec<HeightHash>,
        /// D1: a fallback's turn ask, or the answer to one. Absent on every
        /// other request; an older reader ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnFrame>,
        /// The highest block the requester holds as final, while the final
        /// hold is on there (`docs_archive/chain/persistent_chain.md` §7.8).
        /// Unsigned: a claim, never a proof; an older reader ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held_final: Option<HeightHash>,
        /// `held_final` rests on the word of the seat whose link restored
        /// this device: no voice of its own (§7.8). Unsigned like it.
        #[serde(default, skip_serializing_if = "is_false")]
        final_by_link: bool,
    },
    /// A branch choice was put forward (`docs_archive/chain/chain_rescue_plan.md`
    /// §8). Transport-only; unowed on the wire.
    BranchChoiceProposed {
        /// The card id.
        id: ProposalId,
        /// The [`chain::ChainChange::BranchChosen`] it seals.
        change: ChainChange,
    },
    /// A seat signed a branch choice at the choice's own height (its tip
    /// plus one). Transport-only; unowed on the wire.
    BranchChoiceApproved {
        /// The card id.
        id: ProposalId,
        /// The signer.
        by: MemberId,
        /// Its signature over the change's approval bytes.
        sig: String,
    },
    /// A membership change (a re-admission or an added seat) was put forward for
    /// threshold approval — the gossip that lets every member sign the SAME
    /// change. Transport-only, like `Committed` (`apply` is a no-op); the
    /// committed result is a `Membership` chain block, not this announcement.
    MembershipProposed {
        /// The proposal id (per-node, matched to its approvals).
        id: ProposalId,
        /// Add a seat, or re-key (restore) an existing one.
        op: chain::MembershipOp,
        /// The affected member handle.
        member: MemberId,
        /// The member's anchored identity pk the change carries.
        identity_pk: String,
        /// A RESTORED seat's new transport anchor (N4b). It must travel with
        /// the proposal: every member signs `approval_bytes` over the SAME
        /// change, so a receiver that rebuilt the change without this field
        /// would sign different bytes and its approval would never count.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nostr_pk: Option<String>,
        /// The seat's relay declaration (R3b) — travels for the same
        /// sign-the-SAME-change reason as `nostr_pk`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        relays: Vec<String>,
        /// The restored seat's own co-signature over
        /// [`chain::restore_consent_bytes`] — travels for the same
        /// sign-the-SAME-change reason: it rides inside the change every
        /// member signs (recovery approval design, 2026-08-08).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        consent: Option<String>,
    },
    /// WP4b: a checkpoint cut was put forward — the gossip that lets every
    /// member recompute and co-sign the SAME state hash. Transport-only,
    /// like [`WorkspaceEvent::MembershipProposed`] (`apply` is a no-op);
    /// the committed result is a `Checkpoint` chain block.
    CheckpointProposed {
        /// The proposal id (per-node, matched to its approvals).
        id: ProposalId,
        /// The cut: the checkpoint attests the state AFTER block `upto`.
        upto: u64,
        /// The proposer's canonical state hash — receivers recompute their
        /// own and refuse to sign on mismatch.
        state_hash: String,
        /// K6: this cut FOLDS the shared memory into one commitment
        /// ([`ChainChange::CheckpointFolded`]). A receiver has to know
        /// WHICH state to recompute; a build that predates the fold reads
        /// `false` here, recomputes the legacy state, and simply does not
        /// co-sign.
        #[serde(default)]
        folded: bool,
    },
    /// WP4b: a pruned holder answers a catch-up request — the checkpoint
    /// blob its suffix anchors on, served BEFORE the anchor + suffix ride
    /// as `Committed` re-serves. Transport-only (`apply` is a no-op); the
    /// receiver hard-verifies via the suffix rules before adopting.
    CheckpointServed {
        /// The full checkpoint state the anchored `state_hash` commits.
        blob: chain::CheckpointState,
    },
    /// S3 (`chain_divergence_plan.md`): one part of a served checkpoint
    /// blob too large for one frame. The parts' bytes concatenate to the
    /// blob's JSON; `blob_hash` (sha256 hex of those bytes) ties them
    /// together and is checked before the blob is used. Transport-only.
    CheckpointServedPart {
        /// sha256 (hex) of the whole serialized blob.
        blob_hash: String,
        /// This part's position, 0-based.
        index: u32,
        /// How many parts the blob has.
        total: u32,
        /// This part's bytes, base64.
        data: String,
    },
    /// A member wants a shared file's BYTES: its fetch request, carried as
    /// **MLS ciphertext** (hex of the group-encrypted
    /// `molt_net::transfer::FetchRequest` JSON — share id, reply-queue
    /// handover, expiry). Transport-only like [`WorkspaceEvent::MeshAnnounced`]
    /// (`apply` is a no-op): the log stores only ciphertext, so the reply
    /// queue's key never enters shared history, and only the SHARER acts on
    /// it (everyone else decrypts and drops). The bytes themselves flow over
    /// the advertised dedicated queue — never through this log.
    FileRequested {
        /// Hex of the requester's MLS-encrypted fetch request.
        ct: String,
    },
    /// A member wants a share's bytes on the RELAY data plane
    /// (`file_transfer_nostr.md`): publishing is lazy, so this asks the
    /// SHARER to publish the chunk series. Rides the (encrypted) group log
    /// — only members read it; no inner sealing needed, unlike the
    /// queue-plane `FileRequested` whose reply-queue handover is secret.
    FileWanted {
        /// The share message's stable id.
        id: MessageId,
    },
    /// The sharer published (or re-affirmed) a share's chunk series at
    /// this stamp — what a fetcher needs to name the series' h-tag window.
    FileServed {
        /// The share message's stable id.
        id: MessageId,
        /// The series' one publish stamp (unix seconds).
        at: u64,
    },
    /// A **raw MLS re-key commit** to broadcast to the group (recovery: after a
    /// coordinator re-keys a returning member's seat, every OTHER member must
    /// apply the SAME commit to advance the epoch, or the group forks). It rides
    /// the log purely as **transport**, but unlike every other wire event it is
    /// NOT MLS-encrypted on the way out — it IS an MLS handshake message, sent
    /// raw so the recipient's `decrypt` merges it (`apply`/replay is a no-op; the
    /// MLS state lives in the group ratchet, not the log). Distinct frame kind
    /// so the mesh carries the commit in-order with chat, on the one channel the
    /// group already shares.
    MlsCommit {
        /// Hex of the MLS commit's wire bytes.
        commit: String,
        /// The carrier stamp the commit is published at on Nostr (`0` =
        /// none: the loopback/mesh path carries no stamp). A RESEND rides the
        /// same stamp, so it lands in the same `h` window (review M8). It
        /// orders nothing: concurrent commits order by digest. Additive.
        #[serde(default)]
        stamp: u64,
    },
    /// A member **(re)announced its per-pair mesh queues** — the relay leg of
    /// dynamic mesh membership (`docs_archive/transport/dynamic_mesh.md`): the coordinator
    /// that received a rejoiner's announce over the recovery channel
    /// re-broadcasts the MLS ciphertext **verbatim**, so every survivor
    /// authenticates the announcer by decryption and extends its own mesh
    /// toward it. Transport-only, like `MlsCommit` (`apply` is a no-op — the
    /// mesh lives in `transport.state`, not the log).
    MeshAnnounced {
        /// Hex of the announcer's MLS-encrypted `MeshAnnounce`.
        ct: String,
        /// Optional relay loop-prevention token (mesh self-heal Stage 3): a
        /// self-initiated re-announce carries a random nonce so a hub that
        /// re-broadcasts it can drop copies it has already relayed (the
        /// runtime `seen`-set). Absent on the recovery-relay and
        /// founding-bootstrap announces, which are single-hop — additive, so
        /// those serialize byte-identically as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce: Option<u64>,
    },
    /// The proposer pulled a pending proposal back ("pull back"): terminal
    /// on every node, converging like a decline — but no vote is forged
    /// and the verdict renders as "pulled back". Only the PROPOSER'S link
    /// identity may carry it (`by` must equal the authenticated wire
    /// sender AND the receiver's recorded proposer). Additive: an old
    /// reader ignores it and simply keeps the card open.
    Withdrawn {
        /// The proposal.
        id: ProposalId,
        /// The withdrawing proposer.
        by: MemberId,
    },
    // B7 sealing lock (`docs_archive/chain/chain_lock_design.md` §7): transport-only,
    // never owed ([`unowed_on_the_wire`]); an older build drops each frame.
    /// Phase 1a: the sender leads `round` at slot `(height, base)`.
    LockPrepare {
        /// The slot's height.
        height: u64,
        /// The slot's lineage (§3.1).
        base: String,
        /// The ballot's round; its leader is the sender.
        round: u64,
    },
    /// Phase 1b: the sender promised the ballot `(round, leader)`.
    LockPromise {
        /// The slot's height.
        height: u64,
        /// The slot's lineage.
        base: String,
        /// The ballot's round.
        round: u64,
        /// The ballot's leader.
        leader: MemberId,
        /// What the sender last accepted at the slot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accepted: Option<chain::LockAcceptedValue>,
    },
    /// Phase 2a: the sender (the leader) proposes one value at its ballot.
    LockAccept {
        /// The slot's height.
        height: u64,
        /// The slot's lineage.
        base: String,
        /// The ballot's round.
        round: u64,
        /// sha256 (hex) of the change's approval bytes at `height`.
        digest: String,
        /// Live acceptances that seal it.
        need: u64,
        /// The proposal id the change is voted under.
        id: ProposalId,
        /// The change itself for a membership change or a cut.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        change: Option<chain::ChainChange>,
        /// Phase 1 forced the leader to this value: a seat whose intent
        /// stood for the card accepts it although it was withdrawn since.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        forced: bool,
        /// A forced value's evidence: real acceptances of it, by two
        /// distinct seats where it counts.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        evidence: Vec<chain::LockEvidence>,
    },
    /// Phase 2b: the sender accepted `digest` at the ballot; `sig` is its
    /// ordinary position signature over the change's approval bytes.
    LockAccepted {
        /// The slot's height.
        height: u64,
        /// The slot's lineage.
        base: String,
        /// The ballot's round.
        round: u64,
        /// The ballot's leader.
        leader: MemberId,
        /// The accepted value's digest.
        digest: String,
        /// The position signature.
        sig: String,
    },
    /// The sender refused the ballot: a higher one is promised, or
    /// (`promised: None`) it signed freely at the height.
    LockNack {
        /// The slot's height.
        height: u64,
        /// The slot's lineage.
        base: String,
        /// The refused ballot's round.
        round: u64,
        /// The refused ballot's leader.
        leader: MemberId,
        /// The ballot the sender promised instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        promised: Option<chain::LockBallot>,
        /// The sender's head height.
        head: u64,
    },
    /// An amnesiac seat asks what it may have touched (§6, the corrected
    /// rule); `nonce` names the ask, so a reply to an older one never
    /// counts.
    LockAmnesiaAsk {
        /// This ask.
        nonce: u64,
    },
    /// A seat holding its own lock state answers `to`'s ask: the highest
    /// height it holds or saw lock state at (or its head + 1), and the
    /// highest round it saw from `to`.
    LockAmnesiaReply {
        /// The asking seat.
        to: MemberId,
        /// The ask answered.
        nonce: u64,
        /// The highest height `to` may have touched, as seen here.
        touched: u64,
        /// The highest round seen here from `to`.
        round: u64,
    },
    /// A seat set its mark on a board task (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.5).
    /// The seat is the envelope's authenticated author, never a body
    /// field. No peer announcements are needed to set or clear a mark.
    /// Readers need [`board_marks::TASK_MARKS_CAP`] support.
    TaskMarked {
        /// The task id.
        task: String,
        /// The mark; `none` removes it.
        mark: board_marks::Mark,
        /// The sender's stamp, ms since the epoch, monotone per device: per
        /// `(task, seat)` the higher one wins.
        n: u64,
    },
}

/// The lenient twin of [`EventEnvelope`]: serde fails the whole envelope on
/// an unknown enum variant, so decoding is two-stage — try the typed
/// envelope, on failure fall back to this raw form. Today the raw decode is
/// a validity probe: the frame stays untouched on disk and only a count of
/// unknown events surfaces (which blocks writing). Re-emitting preserved
/// raw frames on compaction is a later concern — compaction does not exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawEnvelope {
    /// Strictly monotonic per workspace.
    pub seq: u64,
    /// Unix seconds.
    pub ts: u64,
    /// Who caused it.
    pub by: MemberId,
    /// The unparsed event body.
    pub body: Value,
}

/// A serializable proposal record (the engine's in-memory `Proposal`, as
/// the snapshot stores it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalRecord {
    /// The gated target surface.
    pub surface: Surface,
    /// The proposed transition.
    pub payload: Value,
    /// Approvals collected so far.
    pub approvals: usize,
    /// Lifecycle state.
    pub state: ProposalState,
    /// When it was APPLIED (unix seconds; 0 = unknown). Display data: the
    /// chain itself is unstamped, so this is the applying block's
    /// `Committed` envelope ts (the legacy path takes its `Applied`
    /// envelope). Additive, skipped when zero so pre-field dumps stay
    /// byte-identical.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub applied_at: u64,
    /// When it was declined (the `Declined` envelope's ts, unix seconds;
    /// 0 = not declined). Additive — an older snapshot reads as 0.
    #[serde(default)]
    pub declined_at: u64,
    /// Who declined it ("" = not declined). On a threshold rejection this
    /// is the TIPPING decliner (the one whose voice made approval
    /// impossible); the full set is [`Self::decliners`].
    #[serde(default)]
    pub declined_by: MemberId,
    /// Every member who declined so far, in arrival order (deduplicated —
    /// one voice per member). A decline is not a veto: the proposal turns
    /// Rejected only once `decliners.len() > n − m` (approval can no longer
    /// reach the threshold). Additive — an older snapshot reads as empty.
    #[serde(default)]
    pub decliners: Vec<MemberId>,
    /// Every member whose approval THIS holder collected before the seal
    /// (D6): display data only — the block's m signatures stay the chain
    /// truth, but an over-subscribed voter must not read Open on a vote
    /// they cast. Per holder (each node shows the voices that reached it).
    /// Additive, skipped when empty so pre-field dumps stay byte-identical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voted: Vec<MemberId>,
    /// Per foreign member: `(stamp, wire seq)` of the newest stance applied
    /// here. A stance at or below it (a re-delivery) is ignored. Additive,
    /// skipped when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", deserialize_with = "tolerant_stances")]
    pub stances: BTreeMap<MemberId, (u64, u64)>,
    /// Who proposed it: the seat whose stripe the id falls on, however
    /// the card arrived ("" = unknown, a pre-field record; a record from
    /// before v0.1.1 may name the re-server that delivered it). A DISPLAY
    /// hint, never an authorization input: a withdraw gates on the
    /// authenticated wire sender against the id's minting seat. Additive,
    /// and skipped when empty so pre-field dumps stay byte-identical.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: MemberId,
    /// The supersede walk's terminal verdict
    /// (`docs_archive/memory/shared_memory_real.md` §4): a pending wiki patch the
    /// moved base can no longer apply — mechanical and UNATTRIBUTED (the
    /// state is `Rejected` for old readers, but no decline vote is
    /// forged: `declined_by` stays empty). Additive, skipped when false
    /// so pre-field dumps stay byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
    /// WHY the base moved past it (A4, round 3 R1/R20). `Rebase` = the base
    /// moved but the patch still applies: the proposal stays open and keeps
    /// its votes. `Conflict` = it no longer applies, and `superseded` is
    /// set with it. `None` = nothing moved under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_kind: Option<SupersededKind>,
    /// The proposer pulled the proposal back ("pull back"): terminal like
    /// a rejection but its OWN verdict — no decline vote is forged, and
    /// the card renders "pulled back", never "declined by". Additive,
    /// skipped when false so pre-field dumps stay byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
    /// The fold revision this wiki patch produced on THIS holder, stamped
    /// when the fold applies it and kept across the cut that folds the
    /// patch away - the history below a cut (`knowledge_base_scale.md`
    /// §4.11). Per-holder display data like [`Self::applied_at`], never
    /// consensus input: a holder that adopted the cut in bulk holds no
    /// stamp below it. `None` = never folded here, or void. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wiki_rev: Option<u64>,
    /// The seat that delivered this card while `by`, the id's minting
    /// seat, has not delivered it itself ("" = from the minter). Such a
    /// card counts against this relayer's relay budget, not `by`'s cap.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub relayed_by: MemberId,
    /// Strict Order Mode: a withdrawn card this seat never had, registered
    /// from a forced value it is asked to complete - its content readable
    /// before an approve (item 3). Gone once the height decides.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_completion: bool,
}

/// [`ProposalRecord::stances`] of another shape (a development build's)
/// read as empty: a card never fails to load over it.
fn tolerant_stances<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<MemberId, (u64, u64)>, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

impl ProposalRecord {
    /// A freshly registered, open card.
    #[must_use]
    pub fn new(surface: Surface, payload: Value, by: MemberId) -> Self {
        ProposalRecord {
            surface,
            payload,
            approvals: 0,
            state: ProposalState::Proposed,
            applied_at: 0,
            declined_at: 0,
            declined_by: MemberId::new(),
            decliners: Vec::new(),
            voted: Vec::new(),
            stances: BTreeMap::new(),
            by,
            superseded: false,
            superseded_kind: None,
            withdrawn: false,
            wiki_rev: None,
            relayed_by: MemberId::new(),
            pending_completion: false,
        }
    }

    /// The chain consumed this card: Applied, and whatever verdict a local
    /// supersede walk once wrote is void - a sealed block outranks it.
    pub fn settle_applied(&mut self) {
        self.state = ProposalState::Applied;
        self.superseded = false;
        self.superseded_kind = None;
    }
}

/// Exactly what the engine actor holds for one workspace — the snapshot
/// payload. Replaying the full log from zero produces the same dump as any
/// snapshot plus its tail (the keystone determinism test pins this).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineStateDump {
    /// Display name (from the genesis event).
    pub name: String,
    /// The acting member on this node.
    pub member: MemberId,
    /// Approval threshold (m).
    pub rule_m: u8,
    /// The member roster.
    pub roster: Vec<MemberId>,
    /// The anchored name → identity-key table (empty on pre-ritual
    /// workspaces).
    #[serde(default)]
    pub identities: Vec<MemberIdentity>,
    /// The ratified founding charter (free-text agenda), so a snapshot-restored
    /// workspace keeps it (the genesis is before the snapshot and not replayed).
    #[serde(default)]
    pub agenda: String,
    /// The ratified feature set (roster-v5), carried for the same
    /// snapshot-restore reason as `agenda`. `None` = pre-v5 founding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
    /// The neutral, content-derived republic id (the genesis' value). Kept at
    /// runtime so the persistent-chain path can recompute `approval_bytes`
    /// without re-deriving it; a snapshot-restored open keeps it too (the
    /// genesis is before the snapshot and not replayed). Empty on a pre-republic
    /// genesis.
    #[serde(default)]
    pub republic_id: String,
    /// The genesis envelope's timestamp — the founding date `Status` shows;
    /// carried in the snapshot like the other genesis-derived fields (the
    /// genesis is before the snapshot and not replayed). 0 = unknown.
    #[serde(default)]
    pub founded_ts: u64,
    /// The chat log.
    pub chat: Vec<ChatMessage>,
    /// Last peer reaction per message and seat as (local log seq, wire seq).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reaction_seqs: BTreeMap<MessageId, BTreeMap<MemberId, (u64, u64)>>,
    /// Applied transition log per gated surface (keyed by surface name).
    pub applied: BTreeMap<String, Vec<Value>>,
    /// The proposal id each `applied` entry came from, positionally matched
    /// per surface (the id track of [`SurfaceSnapshot::applied_ids`]).
    /// Additive with a default: a pre-id dump restores with unknown origin
    /// (`None`), payloads untouched.
    #[serde(default)]
    pub applied_ids: BTreeMap<String, Vec<Option<u64>>>,
    /// Every known proposal by id.
    pub proposals: BTreeMap<u64, ProposalRecord>,
    /// The next proposal id to assign.
    pub next_proposal_id: u64,
    /// This node has physically dropped expired chat content (WP4a
    /// compaction). Additive with a default: an un-pruned dump reads `false`
    /// and behaves exactly as before.
    ///
    /// It is load-bearing, not bookkeeping: chat positions shift when a prefix
    /// is dropped, so a **legacy index-addressed** event (pre-chat-bus, no
    /// `id`) can no longer be resolved — honouring it would silently react on
    /// or delete the WRONG surviving message. Once this is set, the engine
    /// ignores id-less chat ops instead. Sticky: it stays true for the life of
    /// the workspace.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat_pruned: bool,
    /// How many of each sender's chat messages compaction has physically
    /// dropped. Additive with a default (empty = nothing pruned).
    ///
    /// A legacy (pre-chat-bus) message's id is synthesized from its **sender
    /// ordinal** — how many messages from that sender preceded it. Dropping
    /// old messages would restart that count and give this node a DIFFERENT
    /// id for the same message than its peers, so the count of what was
    /// dropped is carried forward and added to the ordinal. That keeps the
    /// cross-node id contract intact across any number of compactions,
    /// including out-of-order arrivals (it is a total, never a position).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chat_pruned_counts: BTreeMap<MemberId, u64>,
    /// Every signature collected for a still-open proposal (chain
    /// governance). The collection lives in RAM and the log replay rebuilds
    /// it from the `Approved` frames - but a snapshot COVERS those frames,
    /// and the tail replays only what came after: without this field every
    /// open vote, own or foreign, vanished at each clean close (field
    /// report v0.0.11, own votes lost at a restart). Additive; empty skips.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub votes: Vec<DumpedVote>,
    /// Sender of a relayed signature by proposal and signer. Older snapshots keep direct priority.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vote_relays: BTreeMap<u64, BTreeMap<MemberId, MemberId>>,
    /// The proposals THIS seat approved (the own decision register the
    /// re-base re-signs from) - rebuilt by the replay from own-authored
    /// `Approved` frames, so a snapshot must carry it for the same reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own_approvals: Vec<u64>,
    /// The digest of the change each of `own_approvals` was given for; an
    /// id without one (an older snapshot) must be proven by a signature.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub own_approval_digests: BTreeMap<u64, String>,
    /// Unsigned memberships and checkpoints need the full change on replay.
    /// Keep the old key so older readers still recover memberships and skip cuts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_memberships: Vec<(u64, ChainChange)>,
    /// Branch decisions awaiting the chain write or the end of a seat stop.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub held_branches: BTreeMap<u64, (String, bool)>,
    /// G3: the catch-up rounds that repeat without progress.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub heal_loops: Vec<HealLoop>,
    /// Decided cards that did not apply and aged out with their
    /// discussion: a late re-serve of one must not reopen the vote.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_proposals: Vec<u64>,
    /// `(seat, new anchor)` this node restored anchor-first: the rejoiner
    /// holds the anchor, so a restart must not start re-pushing it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchor_first_seats: Vec<(MemberId, String)>,
    /// Fingerprints of the recovery tickets this node minted, newest last
    /// (bounded): a Want/Ready for one of them earns `link outdated` after
    /// a restart. Never the tickets themselves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub minted_tickets: Vec<String>,
    /// Attempt ids (`recover_attempt_id`) of the restore runs this node
    /// proposed, newest last (bounded): a relay's replay of one stays
    /// silent after a restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spent_attempts: Vec<String>,
    /// Attempt ids of the restore runs this node only refused, newest
    /// last (bounded): answered again after a restart, quietly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered_attempts: Vec<String>,
    /// `(seat, new anchor)` this node restored seal-first: it alone
    /// re-pushes that anchor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seal_first_seats: Vec<(MemberId, String)>,
    /// `(seat, new anchor, pushes)` of each unfinished seal-first restore:
    /// the re-push count survives a restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchor_repushes: Vec<(MemberId, String, u32)>,
    /// Seats whose newest `Restored` block this node applied with no
    /// re-key merged for it yet ([`SeatSync::restore_unfinished`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restore_unfinished: Vec<MemberId>,
    /// Seats whose re-key this node merged before their `Restored` block.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rekey_ahead: Vec<MemberId>,
    /// `(seat, anchor, hedged)`: a re-key merged here while that restore's
    /// card was open; `hedged` = it also cleared an older flag.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rekey_ahead_for: Vec<(MemberId, String, bool)>,
    /// Seats whose newest `Restored` block a hedged re-key matched: the
    /// next re-key of the seat is that block's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rekey_provisional: Vec<MemberId>,
    /// `(seat, anchor)` whose re-key this coordinator could not run: the
    /// device waiting on that anchor is answered `link outdated`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restore_interrupted: Vec<(MemberId, String)>,
    /// B7: the standing unsigned approve intents (`sig` empty; `height`
    /// the head+1 an own intent was cast at, 0 for a peer's), covered by
    /// the snapshot like [`Self::votes`]. Additive; empty skips.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub intents: Vec<DumpedVote>,
    /// `(proposal, proposer, stamp)` of withdrawals whose card has not
    /// arrived yet: the card must arrive withdrawn after a restart too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parked_withdrawals: Vec<(u64, MemberId, u64)>,
    /// Signatures waiting for their height, without a cached verdict.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_votes: Vec<WaitingVote>,
    /// Approvals and declines that must wait for the payload to settle their order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parked_stances: Vec<ParkedStance>,
    /// `(card, change)` of each `Restored` block that sealed here above
    /// the last cut, oldest first: a fork that displaces one reopens that
    /// card after a restart too (C.10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sealed_restores: Vec<(u64, ChainChange)>,
    /// `(seat, anchor)` of each restore whose re-key merged here, oldest
    /// first: the evidence a returned restore re-seals on (C.10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rekeyed_anchors: Vec<(MemberId, String)>,
    /// Restores this device's Welcome already held the re-key of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rekeyed_before_join: Vec<(MemberId, String)>,
    /// `(seat, re-keys owed, anchors, tainted)` of each seat whose applied
    /// restores still owe a re-key here (C.10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restore_owed: Vec<(MemberId, u32, Vec<String>, bool)>,
    /// What each seat's last merged re-key changed here, once the ratchet
    /// that merged it is on disk, so a contest that rewinds it can undo it
    /// (C.10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merge_steps: Vec<DumpedMergeStep>,
    /// C.2/C.7: restores this coordinator sealed whose re-key still waits
    /// (a kept request) or whose device has not spoken at the re-key's
    /// epoch (a newer run on the link takes it over). One per seat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sealed_runs: Vec<DumpedSealedRun>,
    /// The seq of this seat's last own envelope a peer acks: the next own
    /// envelope's `prev_seq`. Absent (an older dump) = 0, as before.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub last_own_ackable: u64,
    /// The task marks (§4.5): local like chat, never in a checkpoint.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub board_marks: board_marks::BoardMarks,
    /// The highest `n` this seat marked with: the next mark takes more.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub own_mark_n: u64,
    /// This node sent or received a mark once: a device without the
    /// capability is no longer welcomed back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub marks_live: bool,
    /// `(card, seat, consent)` of the open restore cards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restore_cards: Vec<(u64, MemberId, String)>,
    /// `(seat, consent)` of the restores withdrawn or declined here: one
    /// that returns under another card waits for a person.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused_restores: Vec<(MemberId, String)>,
    /// When each held block came, by height: the replay reads it from the
    /// `Committed` frames a snapshot covers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub block_ts: BTreeMap<u64, u64>,
    /// The publish stamp of each own share's series, from `FileServed`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_series: Vec<(MessageId, u64)>,
    /// When each card was proposed, from `Proposed`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub proposed_at: BTreeMap<u64, u64>,
}

/// One sealed restore a coordinator still finishes
/// ([`EngineStateDump::sealed_runs`]). A sealed entry is never proposed
/// again: it only re-keys for the block that already sealed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DumpedSealedRun {
    /// The restored seat.
    pub member: MemberId,
    /// The link ticket's fingerprint, never the ticket.
    pub ticket_print: String,
    /// The sealed block's change.
    pub card: ChainChange,
    /// The sealed block's height.
    pub height: u64,
    /// The kept request's KeyPackage (hex); empty once its Welcome left or
    /// it was withdrawn.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_package: String,
    /// The run it was sealed or re-keyed for.
    pub attempt: String,
    /// That run's start stamp (0 = unknown).
    #[serde(default)]
    pub started: u64,
    /// The epoch the re-key left; absent = no re-key ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// The re-key's Welcome, owed again when its run asks again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub welcome: Option<PendingRekeyWelcome>,
    /// Re-keys of this run a contest rolled back before their Welcome left.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub lost: u32,
}

/// What one merged re-key changed in a seat's recovery state
/// ([`EngineStateDump::merge_steps`]); its inverse undoes exactly that.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DumpedMergeStep {
    /// The seat.
    pub member: MemberId,
    /// It cleared the `restore_unfinished` flag.
    #[serde(default)]
    pub flag_cleared: bool,
    /// It cleared the provisional mark.
    #[serde(default)]
    pub provisional_cleared: bool,
    /// It settled one owed re-key; `Some(anchors, tainted)` when it was the
    /// last, with what that settle cleared.
    #[serde(default)]
    pub settled: Option<Option<(Vec<String>, bool)>>,
    /// The anchor it proved.
    #[serde(default)]
    pub proven: Option<String>,
    /// It minted the anchorless re-key-ahead token.
    #[serde(default)]
    pub minted_ahead: bool,
    /// The anchors of the re-key-ahead tokens it minted.
    #[serde(default)]
    pub minted_for: Vec<String>,
    /// The anchors of the blocks that consumed a token it minted.
    #[serde(default)]
    pub consumed_by: Vec<String>,
}

/// A member's stance on a card not known yet
/// ([`EngineStateDump::parked_stances`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkedStance {
    /// The proposal.
    pub id: u64,
    /// Whose stance.
    pub member: MemberId,
    /// Its stamp.
    pub ts: u64,
    /// Its wire seq (0 = this seat's own).
    #[serde(default)]
    pub seq: u64,
    /// When this seat took it in, by its own clock.
    #[serde(default)]
    pub since: u64,
    /// A decline with the payload hash it named; absent = an approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declined: Option<String>,
}

/// A local wait for head+2 or for catch-up to a reported head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingVote {
    /// The signature as received.
    #[serde(flatten)]
    pub vote: DumpedVote,
    /// The sender charged for this slot, possibly a relayer.
    pub via: MemberId,
    /// Local time of admission.
    pub since: u64,
    /// For catch-up only, the height that justified holding this vote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_head: Option<u64>,
}

/// One collected approval signature of an open proposal, as a snapshot
/// keeps it ([`EngineStateDump::votes`]): exactly the content of the
/// `Approved` frame it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DumpedVote {
    /// The proposal.
    pub id: u64,
    /// The chain height the signature is bound to.
    pub height: u64,
    /// The signer.
    pub member: MemberId,
    /// The Ed25519 signature, lowercase hex.
    pub sig: String,
}

impl EngineStateDump {
    /// Physically drop every chat message that aged past `cutoff` (WP4a
    /// §A.1 R3) — the compactor's content trim, returning how many went.
    /// A `ts` of 0 means "unknown age" and is NEVER dropped, matching the
    /// read filter (`State::aged_out_at`), so unknown content cannot silently
    /// vanish.
    ///
    /// Refuses (drops nothing, returns 0) while any message still carries a
    /// **nil id**: legacy ids are synthesized from a per-sender ordinal
    /// counted over the dump, so trimming before that synthesis would give
    /// this node different ids than its peers. A dump taken from live engine
    /// state always has them materialized (both ingest choke points fill them
    /// in), so this only guards a hand-built or pre-chat-bus dump.
    ///
    /// Dropping entries invalidates the legacy numeric `quote` positions of
    /// the survivors, so they are cleared — the resolved `quote_id` (which
    /// both ingest points materialize) is the real reference and stays. A
    /// quote pointing AT a dropped message keeps its id and simply dangles,
    /// exactly like a quote of a deleted message.
    pub fn prune_chat_before(&mut self, cutoff: u64) -> usize {
        self.prune_chat_where(|m| m.ts != 0 && m.ts < cutoff)
    }

    /// [`Self::prune_chat_before`] under an arbitrary drop predicate (the
    /// channel-aware compaction of `docs_archive/chat/chat_threads_lifecycle.md` §7). The
    /// same carry-forward of the legacy sender ordinals and the same
    /// all-or-nothing refusal on a nil id apply to every dropped message,
    /// whatever the reason it fell.
    pub fn prune_chat_where(&mut self, drop: impl Fn(&ChatMessage) -> bool) -> usize {
        if self.chat.iter().any(|m| m.id.is_nil()) {
            return 0;
        }
        let before = self.chat.len();
        let mut counts = std::mem::take(&mut self.chat_pruned_counts);
        self.chat.retain(|m| {
            let keep = !drop(m);
            if !keep {
                self.reaction_seqs.remove(&m.id);
                // carry the sender ordinal forward, or every legacy id
                // synthesized after this compaction would differ from the
                // peers' (see the field's doc)
                *counts.entry(m.from.clone()).or_insert(0) += 1;
            }
            keep
        });
        self.chat_pruned_counts = counts;
        let dropped = before - self.chat.len();
        if dropped > 0 {
            self.chat_pruned = true;
            for m in &mut self.chat {
                m.quote = None;
            }
        }
        dropped
    }
}

/// A state snapshot at a log position. Snapshots are an *optimization* —
/// deleting them must always be safe (the log holds the truth).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    /// Snapshot schema version.
    pub version: u32,
    /// The log seq this snapshot captures (replay frames `> at_seq`).
    pub at_seq: u64,
    /// The engine state at `at_seq`.
    pub state: EngineStateDump,
    /// The chain head this node held at `at_seq`: a block above it sealed
    /// after every open card in `state`. `None` = no chain, or an older
    /// writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_height: Option<u64>,
}

/// The display preview of an invite link, parsed for the GUI:
/// `molt://invite/<republic>/<m>of<n>/<inviter>/<ticket>` (spaces in the
/// republic name travel as dashes). A real founding link appends a transport
/// handover segment (see `molt_engine::FoundingInvite`) which this parse
/// ignores — only that richer form is actually joinable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteInfo {
    /// Display name of the republic (dashes decoded back to spaces).
    pub republic: String,
    /// The approval threshold (m).
    pub threshold: u8,
    /// The member count (n).
    pub members: u8,
    /// Handle of the member who minted the invite.
    pub inviter: String,
    /// The one-time ticket blob.
    pub ticket: String,
}

impl InviteInfo {
    /// Parse an invite link; `None` if it is not a well-formed molt:// invite.
    pub fn parse(s: &str) -> Option<InviteInfo> {
        let rest = s.trim().strip_prefix("molt://invite/")?;
        let mut parts = rest.split('/');
        let republic = parts.next()?.replace('-', " ");
        let rule = parts.next()?;
        let inviter = parts.next()?.to_string();
        let ticket = parts.next()?.to_string();
        // a real founding link appends a transport-handover segment after the
        // ticket (see molt_engine::FoundingInvite); the preview ignores it
        let (m, n) = rule.split_once("of")?;
        let threshold: u8 = m.parse().ok()?;
        let members: u8 = n.parse().ok()?;
        if republic.trim().is_empty()
            || inviter.is_empty()
            || ticket.len() < 4
            || threshold == 0
            || members < 2
            || threshold > members
        {
            return None;
        }
        Some(InviteInfo {
            republic,
            threshold,
            members,
            inviter,
            ticket,
        })
    }

    /// Render the invite back into its link form.
    pub fn render(&self) -> String {
        format!(
            "molt://invite/{}/{}of{}/{}/{}",
            self.republic.replace(' ', "-"),
            self.threshold,
            self.members,
            self.inviter,
            self.ticket
        )
    }
}

/// Tiny non-crypto PRNG. This is NOT cryptography and must never touch a
/// key, nonce, ticket or secret (a caller once derived tickets from the
/// deleted LCG sibling — the exact misuse this doc exists to stop; use
/// `getrandom` for anything an adversary must not predict). Hidden from
/// rustdoc so the RNG-free contract crate does not advertise an RNG; the
/// call-site allowlist is pinned by `tests/guards.rs`.
#[doc(hidden)]
pub mod mockrand {
    /// One xorshift64 step, advancing the seed in place.
    pub fn xorshift(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }
}


// NOTE: the old `mock_seed` (12 words off a 48-word LCG list) and
// `mock_ticket` (10 base32 chars off an LCG) are gone on purpose: founded
// workspaces derive their key hierarchy from a real OS-CSPRNG seed
// rendered as a BIP-39 phrase (`molt-storage::keys`), and founding-ritual
// tickets are real high-entropy single-use secrets (`molt-net::invite`).

/// The most lines a run log keeps.
pub const RUN_LOG_CAP: usize = 500;

/// The shared core of every engine-run lifecycle (restore / create / join):
/// step, progress, outcome and the live log. `#[serde(flatten)]`
/// keeps the session JSON identical to the previous inline fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCore {
    /// 0 = the input form, 1 = the run view (running or finished).
    pub step: u8,
    /// Progress in percent (0..=100).
    pub progress_pct: u8,
    /// 0 = running, 1 = succeeded, 2 = failed.
    pub outcome: u8,
    /// The live detail log, newest line last.
    pub log: Vec<String>,
    /// The ONE thing that went wrong, in a few words — rendered large and in
    /// the signal colour, above the log.
    ///
    /// A failure the operator must act on cannot live at the end of a long,
    /// small, technical line: people stop reading walls of text within
    /// seconds and then read nothing at all. The log keeps the detail; this
    /// carries the headline. Empty while the run is fine.
    #[serde(default)]
    pub headline: String,
}

impl RunCore {
    /// Whether the run is currently in flight.
    pub fn running(&self) -> bool {
        self.step == 1 && self.outcome == 0
    }

    /// Append one log line, dropping the oldest beyond [`RUN_LOG_CAP`]:
    /// remote peers feed this log too.
    pub fn push_log(&mut self, line: String) {
        let over = (self.log.len() + 1).saturating_sub(RUN_LOG_CAP);
        self.log.drain(..over);
        self.log.push(line);
    }

    /// A freshly started run.
    pub fn started() -> RunCore {
        RunCore {
            step: 1,
            ..RunCore::default()
        }
    }
}

/// One row of the founding ritual's member list (transport concept §3.3):
/// an invite that turns into a sealed member.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RitualSeatView {
    /// The one-time `molt://invite/…` link (ephemeral — dies with the
    /// ritual).
    pub link: String,
    /// The member's display name; empty until they activated the link.
    pub member: String,
    /// 0 = waiting for activation, 1 = key received (awaiting seal),
    /// 2 = sealed (signature verified), 3 = declined the charter,
    /// 4 = backup confirmed (the seat's `BackupConfirmed` attestation
    /// verified — `seed_backup_confirmation.md` ❻½).
    pub state: u8,
}

/// The founding-ritual lifecycle. Shared session state like the restore:
/// any operator can start it, both watch the same list and live log. The
/// workspace is created only when every seat is sealed (`run.outcome`
/// flips to 1); until then nothing exists on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateState {
    /// The shared run lifecycle (step / outcome / log; the log carries
    /// the ritual's real events, progress is unused).
    #[serde(flatten)]
    pub run: RunCore,
    /// The republic's name (provisional until the founder proposes the final
    /// charter in the deliberation step).
    pub name: String,
    /// The deliberated free-text charter/agenda the founder proposes for the
    /// members to ratify. Empty until proposed.
    #[serde(default)]
    pub agenda: String,
    /// The proposed feature selection (canonicalized optional-surface
    /// keys), set with the charter proposal. Empty until proposed.
    #[serde(default)]
    pub features: Vec<String>,
    /// Whether every seat has joined and the founder may now propose the
    /// charter (the deliberation step is unlocked). Set once, UI-driven.
    #[serde(default)]
    pub can_propose: bool,
    /// The founder's handle.
    pub member: String,
    /// The approval threshold (m).
    pub threshold: u8,
    /// The member count (n).
    pub members: u8,
    /// The EFFECTIVE global anonymity network (`"tor" | "none"`) captured
    /// when the ritual opened — a read-only display value, never a choice.
    pub net: String,
    /// The founder's recovery phrase (shown during the ritual, then gone).
    /// Served to the seat — see `WorkspaceInfo::seed`.
    #[serde(default)]
    pub seed: String,
    /// Whether the FOUNDER's own phrase backup is confirmed (the re-typed
    /// phrase matched — `seed_backup_confirmation.md` ❻½). The ritual
    /// finalizes only once every seat AND this flag confirm.
    #[serde(default)]
    pub backup_confirmed: bool,
    /// The ritual's member list: one row per future member.
    pub seats: Vec<RitualSeatView>,
    /// The members are in-process simulations (no real network yet, T3):
    /// the founder's own node auto-activates and signs. The UI shows a
    /// SIMULATION badge so this is never mistaken for real off-band
    /// sharing. `false` once members join over a real transport.
    #[serde(default)]
    pub simulated: bool,
}

/// The join-via-invite lifecycle (real over SMP). Shared session state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinState {
    /// The shared run lifecycle (step / progress / outcome / log).
    #[serde(flatten)]
    pub run: RunCore,
    /// The raw invite link the run was started with.
    pub invite: String,
    /// The joiner's handle.
    pub member: String,
    /// Republic name: parsed from a well-formed invite, otherwise the
    /// fallback (any non-empty invite is accepted for now).
    pub republic: String,
    /// Parsed approval threshold (m); 0 if unparsed.
    pub rule_m: u8,
    /// Parsed member count (n); 0 if unparsed.
    pub rule_n: u8,
    /// Parsed inviter handle (empty if unparsed).
    pub inviter: String,
    /// The joiner's freshly generated recovery phrase, shown once during the
    /// join (its identity + own workspace derive from it). Empty while idle.
    /// Served to the seat — see `WorkspaceInfo::seed`.
    #[serde(default)]
    pub seed: String,
    /// The founder's proposed final DAO name, surfaced when the ritual reaches
    /// the ratification step (empty until then).
    #[serde(default)]
    pub proposed_name: String,
    /// The founder's proposed free-text charter/agenda, for the joiner to read
    /// before ratifying (empty until the ratification step).
    #[serde(default)]
    pub proposed_agenda: String,
    /// The founder's proposed feature selection, shown with the charter at
    /// the ratification step. `None` until the step — and on a proposal
    /// from a pre-v5 founder.
    #[serde(default)]
    pub proposed_features: Option<Vec<String>>,
    /// Whether the join is paused awaiting the joiner's ratification of the
    /// charter above — the wizard shows the charter + a confirm/decline choice,
    /// and the workspace opens only once confirmed.
    #[serde(default)]
    pub awaiting_ratify: bool,
    /// Whether the join is paused awaiting the joiner's own phrase-backup
    /// confirmation (after ratifying — `seed_backup_confirmation.md` ❻½):
    /// the wizard shows the phrase + re-type; the confirmation releases the
    /// signed attestation to the founder, and the ritual waits for everyone.
    #[serde(default)]
    pub awaiting_backup: bool,
    /// The sealed workspace's id, set when the join completes (run outcome 1).
    /// The joiner does NOT enter automatically (2026-08-08): the wizard's
    /// final step shows the recovery phrase and requires re-typing it —
    /// [`Command::JoinFinish`] then enters. Empty until sealed.
    #[serde(default)]
    pub sealed_id: String,
}

/// One seat's line on the rejoiner's recovery checklist
/// (`recovery_auto_approval.md` §4): has this member's voice backed the
/// re-admission yet?
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverSeat {
    /// The seat's member handle.
    pub member: String,
    /// Whether its approval (or the rejoiner's own consent) is counted.
    pub approved: bool,
}

/// The rejoiner's live view of the re-admission vote, fed by the
/// coordinator's progress frames (display data — the Welcome stays the only
/// thing that finishes a rejoin). Reset when a recovery starts; kept after
/// it ends so the finished checklist stays readable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverState {
    /// The returning seat (empty = no recovery reported yet).
    pub member: String,
    /// Approvals needed (the republic's threshold m).
    pub need: u32,
    /// The full roster, each with its approval state, in roster order.
    pub seats: Vec<RecoverSeat>,
    /// The local workspace this rejoin replaces ("" = new on this device).
    #[serde(default)]
    pub replaces: String,
    /// What the rejoin did so far, one line per step (bounded).
    #[serde(default)]
    pub log: Vec<String>,
}

/// The restore lifecycle (real: download/read → decrypt+stage →
/// chain-verify → materialize). Shared session state: any operator can
/// start it, both watch the same progress and live log — and every line of
/// that log reports something that actually happened.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreState {
    /// The shared run lifecycle (step / progress / outcome / log).
    #[serde(flatten)]
    pub run: RunCore,
    /// `"s3" | "file"` (empty while idle). Rejoining via another member is
    /// not a restore way — that is the recovery ritual (`RecoverStart`).
    pub way: String,
    /// The way-specific target (workspace id / object key for `s3`, blob
    /// path for `file`).
    pub target: String,
}

/// The manual-export lifecycle (story 9, `backup_restore_design.md` §3):
/// one export at a time; the result is set ONLY by the off-actor task's
/// real outcome — an "ok" here means the blob is on disk, fsynced.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportState {
    /// An export task is in flight.
    #[serde(default)]
    pub running: bool,
    /// The workspace the last/current export addresses (empty = none yet).
    #[serde(default)]
    pub workspace: WorkspaceId,
    /// The resolved destination path.
    #[serde(default)]
    pub dest: String,
    /// `""` while idle/running; `"ok"` after the blob was written and
    /// synced; `"error: …"` with the real reason otherwise.
    #[serde(default)]
    pub result: String,
    /// Total bytes written (only meaningful when `result == "ok"`).
    #[serde(default)]
    pub bytes: u64,
    /// Unknown files in the workspace dir the blob does NOT contain —
    /// named so the user sees what was left out.
    #[serde(default)]
    pub skipped: Vec<String>,
    /// Files written (the wiki export's document count; 0 for the
    /// single-blob workspace export, which writes one file by definition).
    #[serde(default)]
    pub files: u64,
    /// Files that were local but failed to copy or verify (the files
    /// export; the others still landed).
    #[serde(default)]
    pub failed: u64,
    /// The wiki export's schema fault beside an `ok`: `missing`,
    /// `unparsable`, `unknown_version` or `no_flags`; empty when sound.
    #[serde(default)]
    pub schema: String,
    /// The reason for `schema`, where there is one.
    #[serde(default)]
    pub schema_error: String,
}

/// Transport-health state surfaced on the header "chat" pill (transport
/// concept §4, T4 §P6). The engine sets it from the last dial/resolve
/// outcome; the UI reads `tone` for the pill colour and `reason` for the
/// tooltip. Additive and defaults to [`NetHealth::Ok`], so an older reader
/// meeting a view without it is unaffected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tone", rename_all = "snake_case")]
pub enum NetHealth {
    /// Transport is nominal (or unconfigured/clearnet) — green pill.
    #[default]
    Ok,
    /// Reachable but impaired (e.g. a Tor circuit timed out, retrying) — amber
    /// pill with the reason as tooltip.
    Degraded {
        /// Human-readable reason for the degraded state.
        reason: String,
    },
    /// Transport is down / fail-closed (e.g. Tor misconfigured, no dial
    /// attempted) — red pill with the reason as tooltip.
    Down {
        /// Human-readable reason for the down state.
        reason: String,
    },
}

/// The rung of the evidence ladder a Tor connectivity probe
/// ([`Command::NetTestTor`]) actually reached.
///
/// The whole point of this type is that a green light must never claim more
/// than was proven. Reaching the SOCKS address proves a socket is listening
/// there — it does **not** prove a working Tor circuit; only a real dial
/// THROUGH Tor to a relay the operator confirmed does. Each variant means
/// exactly one thing, and the surfaces are expected to word them that way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TorTestState {
    /// Never probed (or the verdict was invalidated by a settings change).
    #[default]
    Idle,
    /// A probe is running right now.
    Testing,
    /// **Refusal, not a verdict**: the anonymity network is not Tor, so
    /// there is nothing to test and no packet was sent.
    Off,
    /// **Nothing was probed**: Tor is selected but the fail-closed dialer
    /// refused to resolve the configuration (unknown mode, `embedded`
    /// without that build, …). A config failure, not a network result.
    Misconfigured,
    /// **No daemon**: nothing is listening at the configured SOCKS address.
    NoProxy,
    /// **Partial**: a socket answered at the SOCKS address, but nothing was
    /// routed through it — no relay was dialable, so no circuit is proven.
    ProxyOnly,
    /// **Nothing testable**: this Tor mode has no SOCKS address to probe
    /// (the embedded in-process client) and there was no relay to dial, so
    /// no rung could be reached at all.
    NoTarget,
    /// **Not working**: the proxy answered, but the dial to the relay
    /// through it failed — there is no usable circuit to that relay.
    CircuitFailed,
    /// The dial through Tor hit the deadline. NOT the same as a refusal: a
    /// first embedded-Tor start bootstraps the directory and legitimately
    /// takes minutes, so this says "no answer yet", never "not working"
    /// (review finding 2026-07-31).
    CircuitTimeout,
    /// **Working**: a relay from the operator's own confirmed pool was
    /// reached END TO END through Tor. The only state that means "Tor works".
    Circuit,
}

impl TorTestState {
    /// The stable wire/UI key (identical to the serde tag).
    pub fn as_str(self) -> &'static str {
        match self {
            TorTestState::Idle => "idle",
            TorTestState::Testing => "testing",
            TorTestState::Off => "off",
            TorTestState::Misconfigured => "misconfigured",
            TorTestState::NoProxy => "no_proxy",
            TorTestState::ProxyOnly => "proxy_only",
            TorTestState::NoTarget => "no_target",
            TorTestState::CircuitFailed => "circuit_failed",
            TorTestState::CircuitTimeout => "circuit_timeout",
            TorTestState::Circuit => "circuit",
        }
    }

}

/// The outcome of a Tor connectivity probe — the rung that was reached plus
/// the concrete, never-invented facts behind it.
///
/// `detail` is technical text (an error message, a reason); the surfaces own
/// the human copy for [`Self::state`] and show `detail` as the specifics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorTest {
    /// Which rung of the ladder was reached.
    #[serde(default)]
    pub state: TorTestState,
    /// The concrete reason/specifics behind the state (technical, English;
    /// empty when there is nothing to add). Never invented.
    #[serde(default)]
    pub detail: String,
    /// The SOCKS address that was (or would be) probed; empty when there is
    /// none (Tor off, misconfigured, or the embedded in-process client).
    #[serde(default)]
    pub proxy: String,
    /// The relay URL that was dialed through Tor; empty when none was
    /// dialable — the probe never picks a host of its own.
    #[serde(default)]
    pub target: String,
    /// How long the successful circuit dial took, in milliseconds. Only
    /// meaningful for [`TorTestState::Circuit`]; `0` otherwise.
    #[serde(default)]
    pub ms: u32,
}

/// The whole shared app/session state: which screen, which language, the last
/// wizard outcome, a transient notice (e.g. the settings-save toast) and the
/// settings. Both operators read and mutate this through the command set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    /// The screen currently shown.
    pub screen: Screen,
    /// The surface selected in the main view (shared, like the screen).
    pub surface: Surface,
    /// The selected surface's active sub-view (a key from
    /// [`Surface::views`]; selecting a surface resets it to the default).
    pub view: String,
    /// Active GUI language (`"en" | "de"`).
    pub language: String,
    /// Active GUI theme (`"classic" | "dark" | "brutalism"`).
    pub theme: String,
    /// A transient notice key for the GUI (e.g. `"saved"`); cleared on navigate.
    pub notice: String,
    /// The local writer has outstanding work and has made no progress for two seconds.
    #[serde(default)]
    pub storage_delayed: bool,
    /// Transient result of the backup panel's "Test connection" against the
    /// S3 endpoint: `""` (untested), `"testing"`, `"ok"`, or `"error: …"`.
    /// Never persisted; lives here (not in [`SessionSettings`]) so a test in
    /// flight does not look like an unsaved settings edit.
    #[serde(default)]
    pub s3_test: String,
    /// Transient state of the last bucket listing ([`Command::NetListBackups`]),
    /// same rationale as [`Self::s3_test`]: `""` (never listed), `"listing"`,
    /// `"ok"`, or `"error: …"` (the honest failure class — including "no
    /// endpoint configured" when the backup target is not set up).
    #[serde(default)]
    pub s3_list: String,
    /// Transient result of the anonymity panel's "Test Tor" probe
    /// ([`Command::NetTestTor`]), same rationale as [`Self::s3_test`]: never
    /// persisted, and cleared whenever the anonymity settings change (the
    /// verdict describes ONE configuration). See [`TorTest`].
    #[serde(default)]
    pub tor_test: TorTest,
    /// The last [`Command::TestWake`]: `""` (none), `"waiting"` (behind a
    /// running wake), `"started"`, `"exit <code>"` or `"error: …"`.
    #[serde(default)]
    pub wake_test: String,
    /// The first check the last test wake failed (`""` = passed, it ran).
    #[serde(default)]
    pub wake_test_check: String,
    /// The last lines of the last test wake's stderr.
    #[serde(default)]
    pub wake_test_stderr: String,
    /// How the last REAL wake failed (`"exit 127"`, `"timeout"`,
    /// `"error: …"`); `""` after one that succeeded.
    #[serde(default)]
    pub wake_last: String,
    /// Whether the checker of text from outside can work ([`check::check_status`]).
    #[serde(default)]
    pub check_status: String,
    /// The last [`Command::TestCheck`]: `""` (none), `"waiting"`,
    /// `"started"`, the checker's word (`"OK"`, `"REJECTED"`), or why there
    /// is none (`"exit <code>"`, `"timeout"`, a failed check of the command).
    #[serde(default)]
    pub check_test: String,
    /// Config keys (file names, e.g. `"mcp.port"`) whose current value
    /// differs from what the node booted with and which only take effect on
    /// restart. Set by the engine on every save/reload; NOT transient — it
    /// stays until the values return to the boot state or the node restarts.
    /// The GUI renders it as a persistent "restart required" warning.
    #[serde(default)]
    pub restart_required: Vec<String>,
    /// The node's `config.toml`, absolute; `""` on a node without one.
    #[serde(default)]
    pub config_path: String,
    /// The directory this node's daily log files are in; `""` = no log file.
    #[serde(default)]
    pub log_dir: String,
    /// The OPEN workspace's transport kind: `"nostr"` for a relay republic,
    /// `""` otherwise. What the GUI keys transport-specific affordances on
    /// (§10.7 file gating, §6.5 coarse presence) — the engine enforces the
    /// same rules co-equally on its command surface.
    #[serde(default)]
    pub transport: String,
    /// The editable settings.
    pub settings: SessionSettings,
    /// The Nostr relay pool with its DERIVED state (kind, why a relay is or
    /// is not dialed), in priority order — see `docs_archive/transport/relay_pool.md`.
    /// Empty on a fresh install: nothing is pre-trusted, so the node connects
    /// to no relay until its operator adds and confirms one.
    #[serde(default)]
    pub relays: Vec<crate::relay::RelayStatus>,
    /// Whether dialing confirmed clearnet/local relays is switched on. A
    /// persisted decision since the ADR-0004 amendment: confirming such a
    /// relay with the acknowledgement switches it on, `RelayClearnetSession`
    /// switches it off, and both survive a restart.
    #[serde(default)]
    pub clearnet_session: bool,
    /// The locally known workspaces, from the real on-disk directory scan.
    pub workspaces: Vec<WorkspaceInfo>,
    /// Backups in the S3 bucket without a local workspace, from the last
    /// real listing ([`Command::NetListBackups`]). Empty until a listing
    /// ran — the table never shows invented bucket contents.
    #[serde(default)]
    pub backup_orphans: Vec<BackupOrphan>,
    /// Id of the currently opened workspace (empty = none). The display
    /// name lives in the matching [`WorkspaceInfo`] entry.
    pub active_workspace: WorkspaceId,
    /// Active workspace changes since startup, including closes and reopens.
    #[serde(default)]
    pub workspace_opening: u64,
    /// The restore lifecycle (real; see [`RestoreState`]).
    pub restore: RestoreState,
    /// The rejoiner's recovery-vote checklist (see [`RecoverState`]).
    /// Additive; empty outside a recovery.
    #[serde(default)]
    pub recover: RecoverState,
    /// This node's catch-up against its peers (`recovery_feedback_plan.md`
    /// R2). Additive; zero outside a chain-governed workspace.
    #[serde(default)]
    pub catchup: CatchUp,
    /// The manual-export lifecycle (real; additive).
    #[serde(default)]
    pub export: ExportState,
    /// The wiki-export lifecycle (real; additive). Its OWN slot: a wiki
    /// export and a workspace export must never overwrite each other's
    /// outcome.
    #[serde(default)]
    pub wiki_export: ExportState,
    /// The shared-files export lifecycle (`FilesExport`; additive).
    #[serde(default)]
    pub files_export: ExportState,
    /// The founding lifecycle (real over SMP).
    pub create: CreateState,
    /// The join-via-invite lifecycle (real over SMP).
    pub join: JoinState,
    /// Transport-health state for the header pill (set by the engine from the
    /// last dial/resolve outcome). Additive; defaults to [`NetHealth::Ok`].
    #[serde(default)]
    pub net_health: NetHealth,
    /// The effect gate's waiting line (`effect_gate_plan.md` §3); absent
    /// while nothing waits.
    #[serde(default, skip_serializing_if = "EffectsWait::is_none")]
    pub effects_wait: EffectsWait,
    /// The wiki search's per-seat state (`docs_archive/wiki/wiki_search.md`
    /// §6), derived when the view leaves the actor.
    #[serde(default)]
    pub wiki_search: WikiSearchView,
}

/// [`SessionView::wiki_search`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiSearchView {
    /// [`SessionSettings::wiki_agent_search`].
    pub agent_search: bool,
    /// [`SessionSettings::wiki_semantic`].
    pub semantic: bool,
    /// `"off"` (no wiki open), `"building"` or `"ready"`.
    pub index_state: String,
    /// Documents in the ready index.
    pub index_pages: u64,
    /// The ready index's size in RAM.
    pub index_bytes: u64,
    /// The meaning model of [`SessionSettings::wiki_model_dir`].
    #[serde(default)]
    pub model: WikiModelState,
    /// The section vectors' size in RAM; 0 until built.
    #[serde(default)]
    pub vectors_bytes: u64,
}

/// [`WikiSearchView::model`]: one model folder's check (`wiki_search.md` §6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiModelState {
    /// The folder this state describes ("" = none chosen).
    #[serde(default)]
    pub dir: String,
    /// `none`, `checking`, `loading`, `ready` or `failed`.
    #[serde(default)]
    pub state: String,
    /// The pinned model's name once its hashes matched.
    #[serde(default)]
    pub name: String,
    /// Why it `failed`: `cannot read the folder`, `<file> missing`,
    /// `not a supported model: <file> <hash12>`, `cannot load the model`.
    #[serde(default)]
    pub reason: String,
}

/// One model this build accepts ([`Reply::WikiModels`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiModelInfo {
    /// The model's name.
    pub name: String,
    /// Who publishes it.
    pub publisher: String,
    /// Its licence.
    pub licence: String,
    /// The languages it covers, as its card states them.
    pub languages: String,
    /// Vector dimensions.
    pub dims: u32,
    /// Where to get it, as text: the app never fetches it.
    pub source: String,
    /// Every accepted file version; a file may appear more than once.
    pub files: Vec<WikiModelFile>,
}

/// [`WikiModelInfo::files`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiModelFile {
    /// `tokenizer.json` or `model.safetensors`.
    pub name: String,
    /// Its size.
    pub bytes: u64,
    /// Its SHA-256, hex.
    pub sha256: String,
}

impl Default for SessionView {
    fn default() -> Self {
        SessionView {
            screen: Screen::Choice,
            surface: Surface::Chat,
            view: Surface::Chat.default_view().to_string(),
            language: "en".to_string(),
            theme: "classic".to_string(),
            notice: String::new(),
            storage_delayed: false,
            s3_test: String::new(),
            s3_list: String::new(),
            tor_test: TorTest::default(),
            wake_test: String::new(),
            wake_test_check: String::new(),
            wake_test_stderr: String::new(),
            wake_last: String::new(),
            check_status: String::new(),
            check_test: String::new(),
            restart_required: Vec::new(),
            config_path: String::new(),
            log_dir: String::new(),
            transport: String::new(),
            settings: SessionSettings::default(),
            relays: Vec::new(),
            clearnet_session: false,
            // EMPTY: every production constructor lists what is on disk;
            // the demo republics are a test fixture (`demo_set`), and a
            // default that shipped them hid the one real workspace (K6)
            workspaces: Vec::new(),
            backup_orphans: Vec::new(),
            active_workspace: String::new(),
            workspace_opening: 0,
            restore: RestoreState::default(),
            recover: RecoverState::default(),
            catchup: CatchUp::default(),
            export: ExportState::default(),
            wiki_export: ExportState::default(),
            files_export: ExportState::default(),
            create: CreateState::default(),
            join: JoinState::default(),
            net_health: NetHealth::default(),
            effects_wait: EffectsWait::default(),
            wiki_search: WikiSearchView::default(),
        }
    }
}

/// An effect kind the effect gate holds until its block is final.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatedEffect {
    /// E-V: this holder's share sealed to a reader.
    VaultAnswer,
    /// E-W2: the purse address shown, `WalletCreated`.
    Purse,
    /// E-F: the sharer forgets a deleted share's path.
    FileForget,
    /// E-M: mirrored pieces deleted from disk.
    MirrorDrop,
    /// E-R: a shorter retention window; never released.
    Retention,
    /// The undelivered shares of a deposit whose card ended; never released.
    VaultErase,
    /// A decision the Consulate's clients can read; never released by hand.
    ConsulateRelease,
    /// The DAO key's block: its share takes the seed's place, or a stolen key's
    /// share goes; never released.
    DaoKey,
    /// A partner hears of a decision, at final or after it stood for ten
    /// minutes; never released.
    DiplomacySend,
    /// The history of an ended connection deleted; never released.
    DiplomacyErase,
}

impl GatedEffect {
    /// Whether `release_effects` fires it: not one that would drop what a
    /// block may still need, nor what the DAO says to others, whose wait is
    /// its rule.
    #[must_use]
    pub fn releasable(self) -> bool {
        !matches!(
            self,
            Self::Retention | Self::VaultErase | Self::ConsulateRelease | Self::DaoKey | Self::DiplomacySend | Self::DiplomacyErase
        )
    }
}

/// One effect of this seat waiting for final ([`StatusView::effects_waiting`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectWaiting {
    /// Its kind.
    pub effect: GatedEffect,
    /// The grant id, the share id, the deposit's `secret_id`, the request or
    /// message id, or the purse's or retention's proposal id.
    pub id: String,
    /// The height that must be final.
    pub height: u64,
}

/// How many effects wait, and for which seats ([`SessionView::effects_wait`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectsWait {
    /// Effects waiting (0 = none).
    pub count: u32,
    /// The seats the final height waits for.
    pub seats: Vec<MemberId>,
    /// Those of `seats` on another branch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_branch: Vec<MemberId>,
    /// [`effects_wait_line`].
    pub line: String,
}

impl EffectsWait {
    /// Nothing waits.
    pub fn is_none(&self) -> bool {
        self.count == 0
    }
}

fn nothing_waits(v: &[EffectWaiting]) -> bool {
    v.is_empty()
}

/// `3 effects wait for c`, `1 effect waits for b, c`; with seats of them on
/// another branch `... for c - other branch` (all) or `... for b, c - other
/// branch: c` (some); `""` for none or no seat to name.
pub fn effects_wait_line(count: usize, seats: &[MemberId], other_branch: &[MemberId]) -> String {
    if count == 0 || seats.is_empty() {
        return String::new();
    }
    let (noun, verb) = if count == 1 { ("effect", "waits") } else { ("effects", "wait") };
    let line = format!("{count} {noun} {verb} for {}", seats.join(", "));
    match other_branch.len() {
        0 => line,
        n if n == seats.len() => format!("{line} - other branch"),
        _ => format!("{line} - other branch: {}", other_branch.join(", ")),
    }
}

/// Identifier for a pending or applied proposal, assigned by the engine in
/// delivery order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProposalId(pub u64);

impl std::fmt::Display for ProposalId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Which proposals [`Command::ListProposals`] answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalFilter {
    /// Still on the table: `proposed`, a held seal and a re-based patch.
    #[default]
    Open,
    /// Applied, rejected, withdrawn or superseded.
    Decided,
    /// Both.
    All,
}

/// The most entries one [`Command::ReadLog`] answers.
pub const READ_LOG_MAX_LINES: usize = 5000;

fn default_read_log_lines() -> usize {
    200
}

/// The most days one [`Command::SupportDump`] reaches back: what the node keeps.
pub const SUPPORT_DUMP_MAX_DAYS: usize = 7;

fn default_support_dump_days() -> usize {
    2
}

/// Which entries a [`Command::ReadLog`] returns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogFilter {
    /// WARN and ERROR only.
    #[default]
    Warn,
    /// Every level.
    All,
}

/// One log entry: a line, plus the lines a multi-line message continued on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// `"ERROR" | "WARN" | "INFO" | "DEBUG" | "TRACE"`, `""` if unreadable.
    pub level: String,
    /// The entry as written.
    pub text: String,
}

/// The one command set. This is the single source of truth for "what the
/// software can do"; the MCP tools and the GUI buttons are both thin shells
/// that construct these.
#[derive(Debug, Clone, Serialize, Deserialize, strum::VariantNames, strum::IntoStaticStr)]
#[serde(tag = "cmd", rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Command {
    /// Post to the ungated chat surface.
    Chat {
        /// The message body.
        body: String,
        /// Quoted message (by stable id), if replying.
        #[serde(default)]
        quote: Option<MessageId>,
        /// The channel this message files under (`Group` when omitted).
        #[serde(default)]
        channel: ChannelRef,
    },
    /// Run `cmd` (chat, approve, decline, withdraw) with the chat message
    /// it posts naming its operator (issue #5).
    AsOperator {
        /// The operator to name.
        operator: ChatOperator,
        /// The wrapped command.
        inner: Box<Command>,
    },
    /// Close a topic thread for every seat: a system line, no vote
    /// (`docs_archive/chat/chat_threads_lifecycle.md` D1).
    ThreadClose {
        /// The topic's name.
        name: String,
    },
    /// Reopen a closed topic thread for every seat (D3).
    ThreadReopen {
        /// The topic's name.
        name: String,
    },
    /// Forget a topic thread on THIS seat only (D2): hidden here, dropped
    /// at the next compaction; a newer message brings it back.
    ThreadForget {
        /// The topic's name.
        name: String,
    },
    /// An authenticated peer event arrived over the transport. Sent by the
    /// node's own `molt-net` supervisor (engine-internal, like the run
    /// tickers — never an MCP tool: a network peer must not be
    /// impersonatable through the MCP surface).
    NetDelivered {
        /// The peer whose queue delivered it (the transport's link
        /// identity; must match the envelope's `by`).
        from: MemberId,
        /// The peer's original envelope (their seq/ts stamps); the engine
        /// re-stamps it into the local log in arrival order.
        envelope: EventEnvelope,
        /// Which mesh incarnation sent this (`None` = the engine-lifetime
        /// transport). The engine drops commands from a torn-down mesh —
        /// a delivery already queued behind a workspace switch must not
        /// land in the new context's (possibly persisted!) log.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Passive presence: authenticated inbound traffic from a member was
    /// observed (engine-internal; no beacons, ever — concept §3.4).
    NetPeerSeen {
        /// The member that was heard from.
        member: MemberId,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A merged MLS re-key commit re-admitted a member as a NEW incarnation
    /// whose log seq space restarts (engine-internal, from the transport's
    /// ordered inbound path). The engine forgets its accept window for the
    /// member — BEFORE any of the new incarnation's envelopes arrive, which
    /// the ordering of the delivery path guarantees (live incident
    /// 2026-08-09 §2: a bystander otherwise swallows colliding seqs as the
    /// lost incarnation's duplicates and falsely acks them).
    NetPeerRekeyed {
        /// The re-admitted member.
        member: MemberId,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A merged MLS commit removed THIS node's own leaf: its seat was
    /// re-keyed for another device (engine-internal, from the transport).
    /// The engine stops the group runtime and raises `seat-evicted`.
    NetEvicted {
        /// The committer.
        by: MemberId,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Periodic presence aging (engine-internal ticker): re-derive the
    /// member pills' 0/1/2 state from their real last-seen stamps so a
    /// silent member ages online → stale → offline without any traffic.
    NetPresenceTick,
    /// The delivery-guarantee beat (engine-internal 1 s ticker,
    /// `docs_archive/transport/delivery_guarantee.md` §4.3/§4.6): flush due delivery
    /// ACKs and run the debounced accept-window / live-ratchet persists.
    /// Fast on purpose — riding the 30 s presence tick alone made the
    /// "3 s" ACK debounce a 33 s latency, losing the race against the
    /// sender's 30 s resend timer (E7 review).
    NetDeliveryTick,
    /// A re-key's commit is out and its hold is over (engine-internal, from
    /// the delivery task): `Ack` = its Welcome may leave, an error = never
    /// from this task. Never an MCP tool.
    NetWelcomeRelease {
        /// The restored seat.
        member: MemberId,
        /// SHA-256 of the re-key commit the Welcome belongs to.
        commit: [u8; 32],
    },
    /// A relay took a re-key Welcome this coordinator owed (engine-internal,
    /// from the delivery task): the durable record ends. Never an MCP tool.
    NetWelcomeDelivered {
        /// The restored seat.
        member: MemberId,
        /// SHA-256 of the re-key commit the Welcome belongs to.
        commit: [u8; 32],
    },
    /// Sending to a member's queue keeps failing; the outbox is backing
    /// off and retrying (engine-internal transport health).
    NetSendFailed {
        /// The unreachable member.
        member: MemberId,
        /// The transport's reason, for the log/pills.
        reason: String,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The own outbox's hourly resend budget is spent while these seats are
    /// owed its tail; empty = a round went out again (engine-internal).
    NetResendHeld {
        /// The owed seats.
        owed: Vec<MemberId>,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The own outbox's acked floor per peer and the seats pinning it
    /// (engine-internal; [`SeatSync::acked_floor`]).
    NetAckFloors {
        /// Peer -> acked floor, for the peers that ever acked.
        floors: BTreeMap<MemberId, u64>,
        /// The seats an unacknowledged tail waits for.
        pinning: Vec<MemberId>,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A member's inbound subscription is live (engine-internal transport
    /// health; the resubscribe watchdog confirms the leg, clearing its
    /// degraded state).
    NetLinkUp {
        /// The member whose leg came up.
        member: MemberId,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A member's inbound subscription ended or failed; the watchdog is
    /// backing off and re-subscribing (engine-internal transport health —
    /// surfaces as `NetHealth::Degraded`).
    NetLinkDown {
        /// The member whose leg died.
        member: MemberId,
        /// The transport's reason, for the health tooltip.
        reason: String,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A previously backing-off send to a member went through again
    /// (engine-internal transport health; clears the stuck-send state).
    NetSendOk {
        /// The member whose sends work again.
        member: MemberId,
        /// Mesh incarnation (see [`Command::NetDelivered`]).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Put an object forward for threshold approval on a gated surface.
    Propose {
        /// Target surface (must be gated; `Chat` is rejected).
        surface: Surface,
        /// Surface-specific transition, e.g. `{"op":"add_note","title":"…"}`.
        payload: Value,
    },
    /// Contribute one member's approval toward a pending proposal.
    Approve {
        /// The proposal to approve.
        proposal: ProposalId,
        /// Reasoning, posted into the proposal's discussion right BEFORE
        /// the vote lands (empty/absent posts nothing): the tipping
        /// signature must not leave its reason behind.
        #[serde(default)]
        note: Option<String>,
    },
    /// Decline a pending proposal.
    Decline {
        /// The proposal to decline.
        proposal: ProposalId,
        /// Reasoning, posted into the proposal's discussion right BEFORE
        /// the vote lands (empty/absent posts nothing).
        #[serde(default)]
        note: Option<String>,
    },
    /// Pull an OWN pending proposal back (proposer only): it turns
    /// terminal on every node without forging any vote.
    Withdraw {
        /// The proposal to pull back.
        proposal: ProposalId,
        /// Reasoning, posted into the proposal's discussion right BEFORE
        /// the retraction lands (empty/absent posts nothing) — the
        /// approve/decline rule.
        #[serde(default)]
        note: Option<String>,
    },
    /// Delete a chat message: its text is wiped for everyone and replaced
    /// by a deletion notice naming who deleted it (reactions are dropped).
    DeleteChat {
        /// The message's stable id.
        id: MessageId,
    },
    /// Toggle the local member's emoji reaction on a chat message: reacting
    /// with the emoji you already picked un-reacts, picking another emoji
    /// switches — one reaction per member per message.
    ReactChat {
        /// The message's stable id.
        id: MessageId,
        /// The reaction emoji.
        emoji: String,
    },
    /// Confirm the local member has read these chat messages (read
    /// receipts). Co-equal: the GUI issues it when a channel is opened; an
    /// MCP agent may issue it explicitly. The engine binds the receipt to
    /// the local member, filters to messages not authored by them and not
    /// already read (so a repeat is a no-op), and — only when read receipts
    /// are enabled locally — records and broadcasts a batched
    /// [`WorkspaceEvent::ChatRead`]. Unknown or own-authored ids are ignored.
    MarkRead {
        /// The messages the local member has read.
        ids: Vec<MessageId>,
    },
    /// Share a local file into the ungated chat. The engine derives the
    /// metadata (name, size, date, kind) and streams the real sha256 off
    /// the actor; the share message posts when hashing completes. Only
    /// METADATA enters the chat — the path stays this node's business
    /// (prefs, never wire/log), and the bytes move per-download over a
    /// dedicated encrypted queue. A share IS a chat message, so it files
    /// under a channel view like any other (concept Q8).
    ShareFile {
        /// The local file to share: any ABSOLUTE path the node's user can
        /// read (`~` expanded), or a BARE NAME, which resolves inside the
        /// node's download directory - the exchange folder both surfaces
        /// hand files over in. A relative path is refused (ADR-0007): it
        /// would resolve against the daemon's working directory.
        path: String,
        /// The channel view the share files under. `Command` is never
        /// persisted, so the field is a clean swap (no serde default) —
        /// every construction site states its channel.
        channel: ChannelRef,
    },
    /// Download a shared file (async kickoff — progress and the result
    /// arrive as `Event::FileTransfer` / `read_uploads`). Waiting for an
    /// offline sharer has no deadline (`docs_archive/files/download_progress.md`);
    /// a deleted or expired share is refused.
    DownloadFile {
        /// The share message's stable id.
        id: MessageId,
        /// Destination: a BARE NAME in the download directory, or an
        /// absolute path - an existing directory takes the share's own
        /// name (collisions resolve as "name (1).ext"). A relative path is
        /// refused - see [`Command::ShareFile`]. Defaults to the session's
        /// download directory.
        #[serde(default)]
        dest: Option<String>,
    },
    /// Stop this seat's download of a share: the job, its `.part` and its
    /// bitmap go; a later `DownloadFile` starts over.
    CancelDownload {
        /// The share message's stable id.
        id: MessageId,
    },
    /// Sharer-only: the local file is gone (deleted from this disk) — the
    /// share becomes permanently unavailable for every participant.
    RemoveFile {
        /// The share message's stable id.
        id: MessageId,
    },
    /// B2 — advance the seat's OWN read cursor for one channel. Private to
    /// the seat (persisted in `prefs.toml`, never on the wire) — the shared
    /// read RECEIPTS ([`Command::MarkRead`]) are a different mechanism and
    /// stay as they are. A tool on both surfaces: the agent driving this
    /// seat reads too.
    MarkChannelRead {
        /// The channel whose cursor advances.
        #[serde(default, skip_serializing_if = "ChannelRef::is_group")]
        channel: ChannelRef,
        /// Read THROUGH this message id (hex). Empty = through the
        /// channel's newest visible message.
        #[serde(default)]
        up_to: String,
        /// Chat snapshot ids in display order. Omission keeps the arrival cutoff.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read_mark: Option<Vec<MessageId>>,
    },
    /// Read the projected state of one surface.
    ReadState {
        /// Which surface to read.
        surface: Surface,
        /// Chat only: return just the messages of this channel (`None` =
        /// the whole log). The snapshot's channel enumeration always lists
        /// every channel, filtered or not.
        #[serde(default)]
        channel: Option<ChannelRef>,
        /// Chat only: a [`Surface::views`] key (`"today"` = the General
        /// view; `"archive"` was a design mock and is refused until a real
        /// archive exists); `None` is the whole window (the additive
        /// default — older readers keep today's behavior). An unknown key
        /// is an error; other surfaces validate but ignore it. Orthogonal to
        /// `channel` — the two filters compose.
        #[serde(default)]
        view: Option<String>,
    },
    /// List proposals: `filter` picks open, decided or all cards, `limit`
    /// (0 = the default page, capped) and `cursor` (continue after this id;
    /// ids ascend) page them, `with_texts` builds `current`/`proposed` -
    /// which the list never shows, and which cost an org fold and a patch
    /// body per card.
    ListProposals {
        /// Which cards.
        #[serde(default)]
        filter: ProposalFilter,
        /// Page size; 0 = the default.
        #[serde(default)]
        limit: u32,
        /// Continue after this id; `None` = from the start.
        #[serde(default)]
        cursor: Option<u64>,
        /// Build the before/after texts.
        #[serde(default)]
        with_texts: bool,
        /// Only cards of this surface; `None` = every surface.
        #[serde(default)]
        surface: Option<Surface>,
    },
    /// One proposal in full, texts included; an unknown id is an error.
    ReadProposal {
        /// The proposal id.
        id: u64,
    },
    /// WP4b: put a chain CHECKPOINT forward for threshold approval — the
    /// compaction cut at the CURRENT head (`upto` = head height, B-F1 in
    /// `docs_archive/chain/log_compaction.md`). The engine computes the canonical
    /// state hash itself; every receiver recomputes it from its own chain
    /// before co-signing (sign-what-you-see), and the block seals at m.
    ProposeCheckpoint,
    /// The forks this node can prove, the open branch choice cards and
    /// this seat's choices (`docs_archive/chain/chain_rescue_plan.md` §8).
    BranchStatus,
    /// Compare reported block identities with the held chain, locally.
    ChainCompare {
        /// Full block ids or the 12 hex digits shown in `status.seats`.
        samples: Vec<HeightHash>,
    },
    /// Write this seat's evidence (its branch from each fork point, the
    /// open choice cards and their signatures) to a passphrase-sealed
    /// bundle file. Runs off the actor; the outcome lands in the notice.
    BranchExport {
        /// Target file: absolute, or a bare name in the download directory.
        dest: String,
        /// The bundle passphrase (the export's policy).
        passphrase: String,
    },
    /// Read a bundle another seat exported: its blocks verify standalone
    /// against this republic's roster, its cards and signatures register.
    BranchImport {
        /// The bundle file.
        path: String,
        /// Its passphrase.
        passphrase: String,
    },
    /// Offer this seat's evidence to `member` now, over the seats' own
    /// wrapped channel (`chain_rescue_plan.md` §5a).
    EvidenceOffer {
        /// The seat to offer to.
        member: MemberId,
    },
    /// Adopt the evidence `member` sent: the blocks that extend this
    /// chain are taken in like a catch-up. Another branch is refused.
    EvidenceAdopt {
        /// The sender.
        member: MemberId,
    },
    /// Drop the evidence `member` sent, unadopted.
    EvidenceDismiss {
        /// The sender.
        member: MemberId,
    },
    /// One evidence part arrived on the seat inbox (engine-internal).
    NetEvidencePart {
        /// The proven sender's nostr key.
        sender: String,
        /// The republic.
        republic_id: String,
        /// The offer.
        offer: String,
        /// Position.
        index: u32,
        /// Parts.
        total: u32,
        /// The part.
        data: String,
    },
    /// A peer asked for parts again (engine-internal).
    NetEvidenceWant {
        /// The proven sender's nostr key.
        sender: String,
        /// The republic.
        republic_id: String,
        /// The offer.
        offer: String,
        /// Indexes missing.
        missing: Vec<u32>,
    },
    /// The send task's progress (engine-internal).
    NetEvidenceSent {
        /// The peer.
        member: MemberId,
        /// The offer.
        offer: String,
        /// Parts accepted by a relay so far.
        sent: u32,
        /// Parts in the offer.
        total: u32,
        /// "" or why it stopped.
        error: String,
    },
    /// Propose keeping the branch whose block `tip_hash` is the tip, at the
    /// fork point `base_height`. Answers the dropped list and its digest.
    ChooseBranch {
        /// The fork point.
        base_height: u64,
        /// The chosen tip's link hash.
        tip_hash: String,
        /// Act although this device was restored above the fork point.
        #[serde(default)]
        amnesia_ack: bool,
    },
    /// Sign a branch choice card. `dropped_digest` must equal the digest
    /// this node computes (sign what you see).
    ApproveBranch {
        /// The card id.
        id: ProposalId,
        /// The digest of the dropped list the approver saw.
        dropped_digest: String,
        /// Sign although this device was restored above the fork point.
        #[serde(default)]
        amnesia_ack: bool,
    },
    /// The bundle task wrote the file (engine-internal).
    NetBranchExported {
        /// The written file.
        dest: String,
        /// "" on success, else the reason.
        error: String,
    },
    /// The bundle task opened a file (engine-internal).
    NetBranchLoaded {
        /// The bundle's plaintext JSON ("" on failure).
        bundle: String,
        /// "" on success, else the reason.
        error: String,
    },
    /// Read a one-shot status summary of the group and surfaces.
    Status,
    /// Read the member table of the open workspace (Organization → Members):
    /// one [`MemberView`] per roster member.
    ReadMembers,
    /// Read every file shared into the chat (Shared Files → Uploads): one
    /// [`UploadView`] per share, newest last (log order).
    ReadUploads,
    /// Resolve a wiki file reference (`wiki_files_and_images.md` §3.2):
    /// `checksum` is a sha256 hex, full or a prefix of at least
    /// [`wiki_refs::PREFIX_MIN`] digits, matched like a git short hash
    /// against the PERSISTENT shares first. A tool on both surfaces (Read
    /// scope): an agent meeting `upload:…` in a page gets the pane's answer.
    ResolveUpload {
        /// Lowercase hex, 12..=64 digits (other cases fold).
        checksum: String,
    },
    /// Read a referenced file's bytes from the best LOCAL source - the own
    /// share, the verified download, or the mirror's pieces - re-hashed
    /// against `checksum` before they are answered (§3.3). GUI-only
    /// INTERNAL: an agent has `download_file` into its exchange folder.
    ReadUploadBytes {
        /// The FULL sha256 hex the bytes must reproduce.
        checksum: String,
        /// Refuse anything larger before reading (bytes).
        cap: u64,
    },
    /// Read who mirrors what (`docs_archive/files/mirroring.md` §3.4): this seat's
    /// switch and quota, every member's declaration, per share the holders.
    ReadMirror,
    /// Read the persistent chain as display data (the Chain-History view):
    /// one [`ChainBlockView`] per committed block of the open republic,
    /// newest first — checkpoint blocks included. A pruned holder appends
    /// summarized pre-cut entries rebuilt from its checkpoint blob.
    ReadChain,
    /// An off-actor wiki index build finished (engine-internal, §4.5).
    /// Carries only the epoch it ran under - the artefacts ride a shared
    /// slot, because neither index type is serializable and an agent must
    /// not be able to hand this node an index it did not build itself.
    NetWikiIndexReady {
        /// The `applied_epoch` the build started under.
        epoch: u64,
    },
    /// One page of the wiki's document list, metadata only
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.3) — the read a knowledge
    /// base of tens of thousands of entries is browsed with.
    WikiList {
        /// Only paths under this folder prefix.
        #[serde(default)]
        prefix: Option<String>,
        /// Continue after this path (a previous page's `next_cursor`).
        #[serde(default)]
        cursor: Option<String>,
        /// Page size, clamped to 1..=500 (0 = the default 100).
        #[serde(default)]
        limit: u32,
    },
    /// One wiki document with its content (§4.3). An unknown path is an
    /// error, never an empty document.
    WikiGet {
        /// The document's path.
        path: String,
    },
    /// One document's links (§4.5), in either direction.
    WikiLinks {
        /// The document's path.
        path: String,
        /// `"out"`, `"in"` or `"both"` (the default).
        #[serde(default)]
        direction: Option<String>,
        /// Only edges carried by this header key.
        #[serde(default)]
        predicate: Option<String>,
        /// Page size, clamped to 1..=500 (0 = the default 100).
        #[serde(default)]
        limit: u32,
        /// Continue after this many edges.
        #[serde(default)]
        cursor: u32,
    },
    /// INTERNAL (K6): the folded wiki base arrived off the actor. The
    /// bytes are checked against the chain's own commitment before they
    /// become this holder's base.
    NetWikiBaseFetched {
        /// The assembled canonical bytes.
        bytes: Vec<u8>,
        /// The workspace generation the fetch started under.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// INTERNAL (K6): the folded wiki base fetch ended without the tree.
    NetWikiBaseFailed {
        /// What went wrong, for the log.
        reason: String,
        /// The workspace generation the fetch started under.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The header keys this republic actually uses, with their values -
    /// the ontology as it IS, derived from the fold. A view, never a
    /// registry: it answers "what is usual here", it governs nothing. The
    /// declared schema is `ontology.yaml`, which `wiki_health` checks.
    WikiProps,
    /// The meaning models this build accepts, with the current folder's
    /// state (`docs_archive/wiki/wiki_search.md` §6). Nothing is fetched.
    WikiModels,
    /// A model folder check moved on (engine-internal): `loading` once the
    /// hashes matched, else finished, its result in a shared slot.
    NetWikiModel {
        /// The check it belongs to; a stale one is dropped.
        generation: u64,
        /// The hashes matched and the load began.
        loading: bool,
    },
    /// An off-actor build of the wiki's section vectors finished
    /// (engine-internal); the vectors ride a shared slot.
    NetWikiVectorsReady {
        /// The `applied_epoch` the build started under.
        epoch: u64,
        /// The vectors generation it used (bumped per model check and per
        /// wiki change the vectors cannot follow).
        generation: u64,
    },
    /// Full-text search over the wiki (§4.6). The text is tantivy's query
    /// syntax (`+must -not "phrase" title:term`); the filters are facets.
    WikiSearch {
        /// The query text ("" = filters only).
        #[serde(default)]
        query: String,
        /// Every tag must be present.
        #[serde(default)]
        tags: Vec<String>,
        /// The header's `type`.
        #[serde(default)]
        kind: Option<String>,
        /// A folder.
        #[serde(default)]
        folder: Option<String>,
        /// Header `(key, value)` pairs; every one must match, and the
        /// value reads as [`Reply::WikiProps`] reports it.
        #[serde(default)]
        props: Vec<(String, String)>,
        /// Page size, clamped to 1..=500 (0 = the default 100).
        #[serde(default)]
        limit: u32,
        /// Continue after this many hits.
        #[serde(default)]
        cursor: u32,
        /// The agent options (`docs_archive/wiki/wiki_search.md` §7); `Some`
        /// asks for the richer hits and needs `[wiki] agent_search`.
        #[serde(default)]
        options: Option<WikiSearchOptions>,
    },
    /// Sections of one document (`wiki_search.md` §7), byte-capped. Needs
    /// `[wiki] agent_search`.
    WikiRead {
        /// What to read.
        item: WikiReadItem,
        /// Byte cap, clamped to 1..=[`WIKI_READ_MAX`] (0 = [`WIKI_READ_DEFAULT`]).
        #[serde(default)]
        max_bytes: u32,
    },
    /// [`Command::WikiRead`] for up to [`WIKI_READ_MANY_ITEMS`] items under
    /// one byte cap shared in order.
    WikiReadMany {
        /// What to read, in order.
        items: Vec<WikiReadItem>,
        /// The shared cap, clamped like [`Command::WikiRead`]'s.
        #[serde(default)]
        max_bytes: u32,
    },
    /// The MCP log (`docs_archive/wiki/wiki_search.md` §11), newest first.
    ReadMcpLog {
        /// Only this key group.
        #[serde(default)]
        group: Option<McpGroup>,
        /// Only this tool.
        #[serde(default)]
        tool: Option<String>,
        /// At most this many lines (0 = all).
        #[serde(default)]
        limit: u32,
        /// Only lines after this one (0 = all).
        #[serde(default)]
        since_seq: u64,
        /// Only lines before this one (0 = all): the next page back.
        #[serde(default)]
        before_seq: u64,
    },
    /// The documents within `depth` hops of one (§4.5), nearest first,
    /// each with the edge that reached it.
    WikiNeighbors {
        /// The document's path.
        path: String,
        /// 1 or 2 (0 = 1); ignored when `transitive`.
        #[serde(default)]
        depth: u32,
        /// How many to return, capped at 500.
        #[serde(default)]
        limit: u32,
        /// Only follow edges under this predicate.
        #[serde(default)]
        predicate: Option<String>,
        /// `"out"`, `"in"` or `"both"` (the default).
        #[serde(default)]
        direction: Option<String>,
        /// Walk that one `predicate` to a fixpoint instead of `depth`
        /// hops - the CALLER's assumption about it, since the republic
        /// declares no vocabulary. Refused without a `predicate`.
        #[serde(default)]
        transitive: bool,
    },
    /// What the wiki's documents did since a base revision (§4.11) - the
    /// read for an agent that MAINTAINS the wiki instead of re-reading it.
    WikiChanges {
        /// Only what changed after this base revision (0 = from the start
        /// of what is still reconstructible).
        #[serde(default)]
        since_rev: u64,
        /// Page size, clamped to 1..=500 (0 = the default 100).
        #[serde(default)]
        limit: u32,
        /// Continue after this many entries.
        #[serde(default)]
        cursor: u32,
    },
    /// The wiki's hygiene in ONE read (§4.11): what this republic
    /// references and does not have, what nothing points at, and the
    /// header keys that differ only in case or separator.
    WikiHealth {
        /// How many of EACH list, clamped to 1..=500 (0 = the default 100).
        #[serde(default)]
        limit: u32,
    },
    /// The STRUCTURED write path (`wiki_semantic_gaps.md` §7 step 5):
    /// edits against the CURRENT base, applied in order to a working
    /// copy. The engine diffs the result and proposes THAT patch, so
    /// members see and vote on the same diff the GUI would have built.
    /// Nothing is proposed when any edit refuses.
    WikiEdit {
        /// The edits, in order.
        edits: Vec<WikiEdit>,
        /// Return the patch instead of proposing it (B4).
        #[serde(default)]
        dry_run: bool,
        /// Propose even with warnings: `true` for all of them, or the
        /// list of warning codes to acknowledge (E1). Without it a
        /// warning refuses the call (B5).
        #[serde(default)]
        allow_warnings: AllowWarnings,
        /// Withdraw this own, still-open proposal in the same step - the
        /// correction path for a proposal already on the table (B4).
        #[serde(default)]
        supersedes: Option<ProposalId>,
        /// A `rename` rewrites the base links naming the old path, in the
        /// same patch (E2). `false` leaves them - and then a base in-link
        /// refuses the call rather than stranding it silently.
        #[serde(default = "default_true")]
        repair_links: bool,
    },
    /// What a `[[Name]]` would bind to, and what else it could mean
    /// (§4.5). Name resolution is case-exact, so an agent needs a way to
    /// check a link target before it writes one.
    WikiResolve {
        /// The name as it would stand inside the brackets.
        name: String,
    },
    /// The GUI publishes what its window currently shows
    /// (`docs_archive/ui/gui_over_mcp.md`) — the read half of driving the GUI
    /// from MCP. ENGINE-INTERNAL in spirit: only the window may speak it
    /// (an agent must not forge what the window claims to show).
    UiPublish {
        /// The window's own rendering claim.
        snapshot: UiSnapshot,
    },
    /// Read the GUI's last published [`UiSnapshot`] (empty when no window
    /// runs, or none was published yet).
    ReadUiState,
    /// Request one GUI interaction (`docs_archive/ui/gui_over_mcp.md`): stored by
    /// the engine, announced as [`Event::UiActionRequested`], performed by
    /// the window's live mirror — which then publishes again, so the
    /// caller reads the effect back with [`Command::ReadUiState`].
    UiAction {
        /// The requested interaction.
        action: UiAction,
    },

    // --- session / app-level commands (co-equal with the GUI) ---
    /// Read the whole shared session state (screen, language, settings, …).
    ReadSession,
    /// Move the node to a different top-level screen.
    Navigate {
        /// The screen to show.
        screen: Screen,
    },
    /// Select the surface shown in the main view (shared, like the screen);
    /// its sub-view resets to the surface's default.
    SelectSurface {
        /// The surface to show.
        surface: Surface,
    },
    /// Select a surface *and* one of its sub-views (shared, like the screen).
    SelectView {
        /// The surface to show.
        surface: Surface,
        /// The sub-view key (validated against [`Surface::views`]).
        view: String,
    },
    /// Change the active GUI language (`"en" | "de"`).
    SetLanguage {
        /// The new language code.
        lang: String,
    },
    /// Change the active GUI theme (`"classic" | "dark" | "brutalism"`).
    SetTheme {
        /// The new theme name.
        theme: String,
    },
    /// Set the three GUI font sizes in px (app chrome / wiki navigator /
    /// editor+document) — a local preference, persisted to `config.toml`.
    SetFonts {
        /// App-chrome font size in px.
        app: u16,
        /// Wiki-navigator font size in px.
        nav: u16,
        /// Editor/document font size in px.
        editor: u16,
    },
    /// Show one kind of discussion group expanded or collapsed in the GUI
    /// nav (a local view preference in the UI-state file beside `config.toml`).
    SetDiscussionGroup {
        /// A gated surface's key ([`discussion_group_kinds`]).
        kind: String,
        /// Expanded.
        open: bool,
    },
    /// Turn this node's chat read receipts on or off (a local per-node
    /// preference, persisted to `config.toml` — never governance-gated, never
    /// on the wire). Symmetric: while off, the node sends no receipts of its
    /// own AND hides others' receipts from its chat view.
    SetReadReceipts {
        /// New read-receipts state.
        enabled: bool,
    },
    /// Add a relay to the pool — validated and normalized, appended at the
    /// LOWEST priority, and **unconfirmed**: adding never connects. See
    /// `docs_archive/transport/relay_pool.md`.
    RelayAdd {
        /// `wss://…` (or `ws://…` for a `.onion` host).
        url: String,
    },
    /// Remove a relay from the pool entirely.
    RelayRemove {
        /// The relay URL (any spelling that normalizes to a pool entry).
        url: String,
    },
    /// Move a relay one position up or down — the pool order IS the dial
    /// priority.
    RelayMove {
        /// The relay to move.
        url: String,
        /// `true` = towards position 0 (higher priority).
        up: bool,
    },
    /// Confirm a relay: the user's persisted "yes, use this one". A CLEARNET
    /// relay is refused unless `accept_clearnet` is set — the acknowledgement
    /// is enforced HERE, so an MCP agent faces the same gate as a human
    /// clicking through the GUI's warning.
    RelayConfirm {
        /// The relay to confirm.
        url: String,
        /// Explicit acknowledgement of the clearnet exposure (the relay
        /// operator sees this node's subscriptions, and its IP unless Tor is
        /// on). Ignored for onion relays.
        accept_clearnet: bool,
    },
    /// Withdraw a relay's confirmation — it stays in the pool but is no
    /// longer dialed.
    RelayRevoke {
        /// The relay to un-confirm.
        url: String,
    },
    /// B4: probe a relay — does it accept kind 445, can its auth demand be
    /// satisfied, does it retain events, does its frame cap fit the group?
    /// One verdict, one reason, on the notice channel. A human decision
    /// aid, so it is a TOOL on both surfaces; `RelayConfirm` runs the same
    /// probe implicitly and confirms only a usable relay.
    RelayProbe {
        /// The relay URL to vet.
        url: String,
    },
    /// The off-actor probe task reporting its verdict (INTERNAL — an agent
    /// must not be able to forge one and thereby confirm a dead relay).
    NetRelayProbed {
        /// The probed relay.
        url: String,
        /// The single reason; empty = usable.
        #[serde(default)]
        error: String,
        /// `true` = the relay could not be REACHED (no judgement — down, or
        /// onion while Tor is off); `false` with a non-empty `error` = it
        /// answered and disqualified itself. An unreachable relay may still
        /// be confirmed (the operator consented; it is honestly reported
        /// unverified); an unusable one never is.
        #[serde(default)]
        unreachable: bool,
        /// Whether this verdict completes a `RelayConfirm` (true) or a bare
        /// `RelayProbe` (false).
        #[serde(default)]
        confirm: bool,
    },
    /// Turn dialing of NON-onion relays (clearnet, LAN, loopback) on or off.
    /// **Persisted** since the ADR-0004 amendment (2026-07-31) — both the on
    /// and the off decision — so an operator states it once instead of after
    /// every restart. Confirming such a relay with its exposure
    /// acknowledgement already turns it on; this is the explicit switch (and
    /// the way to go dark again). Onion relays are unaffected.
    RelayClearnetSession {
        /// `true` = allow dialing confirmed clearnet/local relays, `false` =
        /// go dark; persisted across restarts (ADR-0004 amendment).
        unlock: bool,
    },
    /// Change SOME settings, keeping every field the payload does not
    /// mention.
    ///
    /// The reason this exists as its own verb: [`Command::SaveSettings`]
    /// takes a whole [`SessionSettings`], so a caller sending three fields
    /// necessarily sends defaults for the rest — and the defaults are not
    /// neutral. `anonymity` defaults to `"none"`, so adjusting a backup
    /// interval could take a Tor node onto clearnet; `mcp_token` defaults to
    /// empty, which disables authentication. A partial update has to be a
    /// different verb from a full replace, or every partial update is a
    /// silent reset.
    ///
    /// Unknown keys are refused rather than ignored: a typo'd `anonimity`
    /// that quietly changed nothing would be indistinguishable from a
    /// setting that did not take.
    PatchSettings {
        /// A JSON object of the settings to change, keyed exactly as
        /// [`SessionSettings`] serializes. `relays` and
        /// `clearnet_relays_enabled` are refused here for the same reason
        /// `SaveSettings` re-merges them: the relay pool has one door.
        patch: serde_json::Value,
    },
    /// Store the settings into the session and persist them to the node's
    /// `config.toml` (format-preserving, atomic). The reply does not wait for
    /// the disk; the write outcome lands in the session notice ("saved" /
    /// "save-failed: …") via [`Command::ConfigNotice`].
    ///
    /// This REPLACES every field. To change one, use
    /// [`Command::PatchSettings`] — a partial payload here would default the
    /// rest, which once meant an agent could turn Tor off by adjusting a
    /// backup interval.
    SaveSettings {
        /// The settings to store.
        settings: SessionSettings,
    },
    /// Mirror externally edited `config.toml` values into the shared session.
    /// Sent by the engine's own config watcher when the file changes on disk
    /// (engine-internal, like the run tickers — not an MCP tool: agents that
    /// want a reload edit via `save_settings`).
    ReloadSettings {
        /// The settings read from the file.
        settings: SessionSettings,
        /// GUI language from `[ui].lang`.
        language: String,
        /// GUI theme from `[ui].theme`.
        theme: String,
    },
    /// Report a config-persistence outcome into the session notice ("saved",
    /// "save-failed: …", "config-conflict"). Sent by the engine's own config
    /// store task after an asynchronous write or a rejected external edit
    /// (engine-internal, not an MCP tool).
    ConfigNotice {
        /// The notice key (plus optional detail) to show.
        notice: String,
    },
    // --- workspaces & restore (shared, co-equal) ---
    /// Open a locally known workspace: its state is loaded from disk
    /// (snapshot + event-log tail), it becomes active and the node moves
    /// to the main screen.
    OpenWorkspace {
        /// The workspace id ([`WorkspaceInfo::id`]).
        id: WorkspaceId,
    },
    /// Close the active workspace (flush + closing snapshot, release the
    /// lock) and return to the choice screen.
    CloseWorkspace,
    /// Forget a locally known workspace: its directory moves to the
    /// recoverable `.trash` (entries older than 30 days are purged at
    /// startup) and the list entry disappears.
    DeleteWorkspace {
        /// The workspace id ([`WorkspaceInfo::id`]).
        id: WorkspaceId,
    },
    /// Switch automatic S3 backup on or off for one workspace; persisted in
    /// the workspace's local `prefs.toml`. Enabling only persists the pref
    /// — the next [`Command::BackupTick`] pass runs the real first upload,
    /// and the last-backup stamp moves ONLY on a confirmed upload
    /// ([`Command::NetBackupDone`]); enabling never invents one.
    SetWorkspaceBackup {
        /// The workspace id ([`WorkspaceInfo::id`]).
        id: WorkspaceId,
        /// New auto-backup state.
        enabled: bool,
    },
    /// Seal a workspace at rest under its recovery phrase (S6): the phrase
    /// is verified against the encrypted genesis first (proof the caller
    /// holds the credential), then the device-sealed key material is
    /// removed from disk — the phrase becomes the only way back in. The
    /// workspace becomes inactive; opening requires
    /// [`Command::DecryptWorkspace`] first. The ACTIVE workspace cannot be
    /// encrypted from under itself. Durable: the state is derived from the
    /// directory and survives restarts.
    EncryptWorkspace {
        /// The workspace id ([`WorkspaceInfo::id`]).
        id: WorkspaceId,
        /// The workspace's recovery phrase (verified before any deletion).
        #[serde(default)]
        phrase: String,
    },
    /// Decrypt an at-rest-sealed workspace so it can be opened again. The
    /// phrase is REALLY verified (BIP-39 checksum, then an authenticated
    /// decrypt of the genesis frame with the derived key); a wrong phrase
    /// is a hard error and changes nothing on disk. On success the key
    /// material is re-sealed under the local device key.
    DecryptWorkspace {
        /// The workspace id ([`WorkspaceInfo::id`]).
        id: WorkspaceId,
        /// The workspace's recovery phrase.
        phrase: String,
    },
    /// Hand out a stored workspace's recovery phrase ([`Reply::Seed`]).
    /// Refused for a sealed-at-rest workspace (no key material on the
    /// device) and for an unknown id. SEAT scope (ADR-0007); the read-only
    /// key never sees a phrase.
    RevealSeed {
        /// The workspace id ([`WorkspaceInfo::id`]).
        id: WorkspaceId,
    },
    /// Export a workspace as ONE encrypted `.molt.enc` blob file
    /// (`molt-export-v1`): manifest, encrypted history, the threshold-signed
    /// chain, the newest snapshot, the logo — and, when stored, the recovery
    /// seed (blob + passphrase then carries full seat capability, like the
    /// phrase itself). Live MLS/transport state is NEVER exported: the blob
    /// restores knowledge, the recovery ritual restores membership. Runs off
    /// the actor; the honest outcome lands in [`SessionView::export`].
    ExportWorkspace {
        /// The workspace id ([`WorkspaceInfo::id`]).
        id: WorkspaceId,
        /// Target file path: absolute (`~` is expanded; parents are
        /// created; an existing file is atomically replaced), or a BARE
        /// NAME, which lands in the node's download directory. A relative
        /// path is refused — see [`Command::ShareFile`].
        dest: String,
        /// The export passphrase (Argon2id-stretched; minimum 10
        /// characters, engine-enforced).
        passphrase: String,
    },
    /// The export task confirmed the blob on disk (engine-internal, from
    /// the off-actor export task — an MCP agent must not be able to forge
    /// an export success).
    NetExportDone {
        /// The exported workspace.
        id: WorkspaceId,
        /// The written file.
        dest: String,
        /// Total bytes written.
        bytes: u64,
        /// Unknown files the blob does not contain (honesty).
        skipped: Vec<String>,
    },
    /// The export task failed (engine-internal); the real reason is
    /// surfaced verbatim — never a fake success.
    NetExportFailed {
        /// The workspace whose export failed.
        id: WorkspaceId,
        /// The failure, honestly.
        error: String,
    },
    /// Write the Shared-Memory wiki to a directory on disk as plain files
    /// (`docs_archive/memory/wiki_export_plan.md`): `<dest>/wiki/<path>` per folded
    /// document, and with `proof` the verification bundle
    /// (`<dest>/proof/bundle.json` + `README.md`) that lets an OUTSIDER check
    /// the tree is the fold of patches a real m-of-n of the sealed roster
    /// approved. The bundle carries the genesis, every membership block and
    /// every applied wiki patch — nothing else, and no local drafts. It
    /// necessarily reveals member names, identity and transport anchors, the
    /// relay pool, the charter and each patch's signer set. Refused on a
    /// workspace without chain governance (there are no signatures to prove
    /// anything with — a files-only export stays available). Runs off the
    /// actor; the honest outcome lands in [`SessionView::wiki_export`].
    WikiExport {
        /// Target directory: absolute (`~` is expanded; parents are
        /// created; existing files of the same name are overwritten), or a
        /// BARE NAME, which lands in the node's download directory. A
        /// relative path is refused — see [`Command::ShareFile`].
        dest: String,
        /// Include the verification bundle.
        proof: bool,
    },
    /// The wiki export task finished the write (engine-internal, from the
    /// off-actor task — an MCP agent must not be able to forge an export
    /// success).
    NetWikiExportDone {
        /// The directory written.
        dest: String,
        /// Wiki documents written.
        files: u64,
        /// Total bytes written, the proof bundle included.
        bytes: u64,
        /// Pages left out for their name.
        #[serde(default)]
        skipped: Vec<String>,
    },
    /// The wiki export task failed (engine-internal); the real reason is
    /// surfaced verbatim — never a fake success.
    NetWikiExportFailed {
        /// The failure, honestly.
        error: String,
    },
    /// Copy every shared file this node holds COMPLETE - the own shares,
    /// verified downloads and whole mirrors, persistent and temporary - into
    /// one directory. Partial and absent files are skipped. Each copy is
    /// re-checked against its share checksum; names collide as
    /// "name (1).ext". Runs off the actor; the outcome lands in
    /// [`SessionView::files_export`].
    FilesExport {
        /// Target directory: absolute (`~` expanded, parents created) or a
        /// BARE NAME in the download directory; a relative path is refused.
        dest: String,
    },
    /// The files export finished (engine-internal).
    NetFilesExportDone {
        /// The directory written.
        dest: String,
        /// Files written.
        files: u64,
        /// Bytes written.
        bytes: u64,
        /// Files that were local but failed to copy or verify.
        failed: u64,
    },
    /// The files export failed as a whole (engine-internal).
    NetFilesExportFailed {
        /// The failure, honestly.
        error: String,
    },
    /// Begin a REAL restore from a `molt-export-v1` backup blob
    /// (`backup_restore_design.md` §4/§6.6): the blob is read (from a file,
    /// or downloaded from the configured S3 bucket), decrypted and staged
    /// off the actor, then the engine **hard-verifies the threshold-signed
    /// chain before anything materializes** — a blob whose chain does not
    /// verify restores nothing. Progress and log lines report only what
    /// actually happened. The restored workspace opens *detached* (§4.4):
    /// knowledge is restored, membership is not — rejoining the live
    /// republic is the recovery ritual ([`Command::RecoverStart`]).
    RestoreStart {
        /// `"s3" | "file"` (rejoining via another member is [`Command::RecoverStart`]).
        way: String,
        /// The way-specific target: for `file` the `.molt.enc` path; for
        /// `s3` the workspace-id pseudonym from the backup table (the
        /// NEWEST object is used) or a full `molt/<id>/<ts>.molt.enc`
        /// object key.
        target: String,
        /// The secret unlocking the blob — its meaning follows the blob's
        /// own key mode: the RECOVERY PHRASE for automatic S3 backups
        /// (`workspace` mode), the export passphrase for manual file
        /// exports (`passphrase` mode). Additive.
        #[serde(default)]
        secret: String,
        /// Same-id collision policy (design P2): `false` (default) refuses
        /// when a workspace with this id already exists locally; `true`
        /// moves the existing directory to the recoverable `.trash` first.
        #[serde(default)]
        replace: bool,
    },
    /// Abandon the restore (idle again) and return to the choice screen:
    /// aborts the in-flight task and removes the staging — nothing partial
    /// stays behind.
    RestoreCancel,
    /// Finish a successful restore: open the restored workspace (detached —
    /// §4.4) and move straight to the main screen.
    RestoreFinish,
    /// Real progress from the off-actor restore task (engine-internal —
    /// the task speaking to the engine; every line reports something that
    /// actually happened, there is no simulated progress).
    NetRestoreProgress {
        /// Progress percent (0..=99; 100 is set by the verified finish).
        pct: u8,
        /// One honest live-log line.
        line: String,
        /// Restore incarnation (stale task output is dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The restore task staged the decrypted blob (engine-internal). The
    /// staging handle rides an engine-internal slot, never the wire; the
    /// HANDLER runs the mandatory chain verification (`verify_chain` /
    /// `verify_suffix_chain`, hard-reject) and only then commits — an MCP
    /// agent must not be able to inject an unverified workspace.
    NetRestoreStaged {
        /// Restore incarnation (stale task output is dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The restore task failed (engine-internal); the real reason lands
    /// verbatim in the run log — never a fake success, never an invented
    /// failure rule.
    NetRestoreFailed {
        /// The failure, honestly.
        error: String,
        /// Restore incarnation (stale task output is dropped).
        #[serde(default)]
        generation: Option<u64>,
    },

    // --- founding a republic (shared, co-equal) ---
    /// Begin the founding ritual: validates the configuration, derives the
    /// founder's recovery phrase and identity, mints the n−1 one-time
    /// invite links and opens their invite queues. The workspace is
    /// created only when every member activated their link AND signed the
    /// final roster (transport concept §3.3) — until then nothing exists
    /// on disk, and closing the wizard voids the links. The transport is
    /// NOT a parameter: the ritual always routes through the global
    /// anonymity settings (`SessionSettings.anonymity`, Settings → Anonymity network).
    CreateStart {
        /// The new republic's name.
        name: String,
        /// The founder's handle.
        member: String,
        /// The approval threshold (m), `2..=members` (the engine refuses 1).
        threshold: u8,
        /// The member count (n), `2..=13`.
        members: u8,
        /// The relays this republic will run on — the founder's deliberate
        /// pick, which the invites and the Welcome carry verbatim.
        ///
        /// Empty = "whatever this node can dial", the pre-pick behaviour.
        /// A relay named here that this node cannot dial is refused rather
        /// than dropped: a republic founded on a relay its own founder
        /// cannot reach is a republic nobody can join.
        ///
        /// This is a deliberate set, not an accident of the settings page,
        /// because it becomes constitutional — every member signs it into
        /// the genesis (`relay_topology_plan.md` R2c → R3), and a joiner's
        /// refusal quotes it as a fact about the REPUBLIC.
        #[serde(default)]
        relays: Vec<String>,
    },
    /// Propose the deliberated charter — the final DAO name and a free-text
    /// agenda — once every seat has joined (`create.can_propose`). This seals
    /// the roster for ratification: every member (founder included) signs the
    /// canonical bytes that bind exactly this name + agenda, and only when all
    /// have ratified does the workspace open. Co-equal: an operator or the GUI.
    CreatePropose {
        /// The final republic name.
        name: String,
        /// The free-text charter/agenda to ratify.
        agenda: String,
        /// The feature selection to ratify with the charter
        /// (`charter_features.md`): optional-surface keys, any order —
        /// the engine canonicalizes (sort + dedup) and refuses unknown
        /// keys. Every post-v5 founding carries a selection; empty = the
        /// founder deselected everything optional.
        #[serde(default)]
        features: Vec<String>,
    },
    /// Abandon the founding ritual: distributed links become worthless,
    /// the disk stays untouched (unless the ritual already sealed — then
    /// the created workspace stays listed, just not entered).
    CreateCancel,
    /// Enter the sealed republic: refused until every member is green
    /// (key received and roster signature verified — the engine enforces
    /// this for every operator, not just the GUI). The founding deliberately
    /// does not auto-enter (2026-08-08): the wizard's last step makes the
    /// founder back its recovery phrase up first — entering is that
    /// confirmation (the founder twin of [`Command::JoinFinish`]).
    CreateFinish,
    /// Confirm the operator's recovery-phrase BACKUP during a running
    /// founding or join ritual (`seed_backup_confirmation.md` ❻½): the
    /// engine matches the re-typed phrase against the ritual's minted one;
    /// on the member side the signed `BackupConfirmed` attestation then
    /// goes to the founder, on the founder side the own seat is marked.
    /// The ritual finalizes — and touches disk — only at n-of-n
    /// confirmations. A human decision: an MCP tool AND a GUI action.
    ConfirmSeedBackup {
        /// The re-typed recovery phrase (whitespace-normalized compare).
        phrase: String,
    },
    /// Persist the operator's LOCAL wiki draft (unvoted working copy +
    /// changeset stack) for the open workspace
    /// (`shared_memory_real.md` WP-D): survives a restart, sealed at
    /// rest with the directory, never part of the backup export. The
    /// draft is an opaque frontend blob — the engine stores bytes.
    WikiDraftSave {
        /// The serialized draft ("" removes it).
        draft: String,
    },
    /// Read the open workspace's stored wiki draft
    /// (`Reply::WikiDraft`; "" = none).
    WikiDraftLoad,
    /// Persist the operator's LOCAL board draft (staged acts not yet
    /// proposed, `docs_archive/robo_scrum/robo_scrum_plan.md` §4.7) beside the wiki draft: an
    /// opaque frontend blob, never part of the backup export.
    BoardDraftSave {
        /// The serialized draft ("" removes it).
        draft: String,
        /// The workspace it belongs to; a save for another one than the
        /// open one is dropped. "" skips the check.
        #[serde(default)]
        workspace: String,
    },
    /// Read the open workspace's stored board draft
    /// (`Reply::BoardDraft`; "" = none).
    BoardDraftLoad,
    /// A `task_ops` package as a dry run (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.7):
    /// the boards after it and its advisories, nothing proposed
    /// (`Reply::BoardPreview`).
    BoardPreview {
        /// The package, as `Propose` on Quests takes it.
        payload: serde_json::Value,
    },
    /// Open a task's chat (`docs_archive/robo_scrum/board_graph.md` §3): its reserved
    /// topic channel (`Reply::TaskChat`). The first `Chat` to it creates it.
    BoardTaskChat {
        /// The task's id.
        task: String,
    },
    /// Set this seat's mark on a board task, without a vote
    /// (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.5); `none` removes it.
    MarkTask {
        /// The task id.
        task: String,
        /// `none | working | done | problem`.
        mark: board_marks::Mark,
    },

    // --- the vault (docs_archive/vault/vault_threshold_disclosure.md) ---
    /// Deposit a text under `name`; an existing own name is replaced. A
    /// vote like any change (D12).
    VaultSeal {
        /// The deposit's name (visible to all).
        name: String,
        /// What it is (visible to all).
        kind: String,
        /// The plaintext; never logged, never persisted.
        text: vault::SecretText,
    },
    /// Re-deal an own deposit after a reveal (D15): a fresh secret, a vote.
    VaultReseal {
        /// The version to re-seal.
        secret_id: String,
    },
    /// Propose `reader` as the one reader of a deposit version.
    VaultGrant {
        /// The version to release.
        secret_id: String,
        /// The seat that may read it.
        reader: MemberId,
    },
    /// Read a deposit this seat was granted (`Reply::VaultText` or
    /// `Reply::VaultPending`).
    VaultRead {
        /// The granted version.
        secret_id: String,
    },
    /// Fire every releasable effect of this seat still waiting for its block
    /// to be final, now, at this seat's risk (`Reply::Released`).
    ReleaseEffects,
    /// A vault payload file arrived off the actor (engine-internal).
    NetVaultPayloadFetched {
        /// Its hash, lowercase hex.
        hash: String,
        /// The ciphertext.
        bytes: Vec<u8>,
        /// Fetch incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A vault payload fetch gave up (engine-internal).
    NetVaultPayloadFailed {
        /// Its hash, lowercase hex.
        hash: String,
        /// Fetch incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The folded vault base arrived off the actor (engine-internal).
    NetVaultBaseFetched {
        /// The base bytes.
        bytes: Vec<u8>,
        /// Fetch incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The vault base fetch gave up (engine-internal).
    NetVaultBaseFailed {
        /// Fetch incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A holder's authenticated receipt or complaint landed
    /// (engine-internal: the transport speaks).
    NetVaultReceipt {
        /// The MLS-authenticated holder.
        from: MemberId,
        /// The deposit version.
        secret_id: String,
        /// `verified` or `complaint`.
        verdict: String,
        /// Revision; last wins.
        rev: u64,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A depositor's authenticated complaint reveal landed
    /// (engine-internal).
    NetVaultReveal {
        /// The MLS-authenticated depositor.
        from: MemberId,
        /// The deposit version.
        secret_id: String,
        /// The complaining holder.
        holder: MemberId,
        /// The holder's share, hex.
        share: vault::SecretHex,
        /// The holder's ephemeral ikm, hex.
        ikm: vault::SecretHex,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A holder's authenticated answer to a grant landed (engine-internal).
    /// The seat is the MLS sender, never a frame field (plan 1.3.4).
    NetVaultResp {
        /// The MLS-authenticated holder.
        from: MemberId,
        /// The grant answered.
        grant_id: String,
        /// The share sealed to the reader, hex.
        enc: vault::SecretHex,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Protected vault message from the authenticated group only.
    NetVaultRotation {
        /// MLS sender.
        from: MemberId,
        /// Immutable deposit identifier.
        secret_id: String,
        /// Session or rotation data.
        body: String,
        /// Transport incarnation.
        generation: Option<u64>,
    },
    /// A reader's authenticated request for answers landed
    /// (engine-internal).
    NetVaultAsk {
        /// The MLS-authenticated reader.
        from: MemberId,
        /// The grant asked about.
        grant_id: String,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },

    // --- the Consulate (docs_archive/consulate/consulate.md) ---
    /// The API keys, the settings and the switch as this seat sees them.
    ConsulateKeys,
    /// Propose an API key; its secret waits on this seat until the vote
    /// passed ([`Command::ConsulateKeyReveal`]).
    ConsulateKeyCreate {
        /// What the members call it.
        desc: String,
        /// Its own limits.
        #[serde(default)]
        limits: consulate::KeyLimits,
    },
    /// Propose another description or other limits; absent = unchanged.
    ConsulateKeyEdit {
        /// The key id.
        key: String,
        /// The new description.
        #[serde(default)]
        desc: Option<String>,
        /// The new limits, all of them.
        #[serde(default)]
        limits: Option<consulate::KeyLimits>,
    },
    /// Propose a new secret for a key.
    ConsulateKeyRenew {
        /// The key id.
        key: String,
        /// How long the old secret still works; absent = a day.
        #[serde(default)]
        overlap_secs: Option<u32>,
    },
    /// Propose revoking a key; it stops here once this seat approved.
    ConsulateKeyRevoke {
        /// The key id.
        key: String,
    },
    /// Show a key's new secret, once, on the seat that proposed it.
    ConsulateKeyReveal {
        /// The key id.
        key: String,
    },
    /// Propose the DAO-wide settings; absent = unchanged.
    ConsulateSettings {
        /// The limits of a key without its own, all of them.
        #[serde(default)]
        limits: Option<consulate::Limits>,
        /// How long a closed request stays.
        #[serde(default)]
        retention_secs: Option<u32>,
    },
    /// Propose switching the Consulate on, to paused, or off.
    ConsulateMode {
        /// The new value.
        value: consulate::ModeValue,
    },
    /// The requests and messages on this seat, one page.
    ConsulateList {
        /// What to show.
        #[serde(default)]
        query: consulate::view::ListQuery,
    },
    /// One request or message in full.
    ConsulateRead {
        /// Its id.
        id: String,
    },
    /// The checker's next text ([`check`]); it goes out once per run.
    CheckNext,
    /// The checker's word on a text.
    CheckSubmit {
        /// The store of [`check::CheckItem`].
        store: ext_store::Book,
        /// Its id there.
        id: String,
        /// The digest that came with it.
        digest: String,
        /// The word.
        result: check::CheckResult,
    },
    /// Lets a rejected or failed text through, on this seat only. The window
    /// and the seat key alone.
    CheckRelease {
        /// The store it sits in.
        store: ext_store::Book,
        /// Its id there.
        id: String,
        /// The row's [`check::Checked::check_beside`], to name both at once.
        #[serde(default)]
        beside: Option<String>,
    },
    /// The writer finished with the checks file.
    NetCheckKept,
    /// Has a rejected or failed text checked again; the same two.
    CheckAgain {
        /// The store it sits in.
        store: ext_store::Book,
        /// Its id there.
        id: String,
        /// The row's [`check::Checked::check_beside`], to name both at once.
        #[serde(default)]
        beside: Option<String>,
    },
    /// Run the checker once on a text of the node's own; the outcome lands in
    /// `session.check_test`.
    TestCheck {
        /// The command to test; absent = the stored one.
        #[serde(default)]
        command: Option<String>,
    },
    /// The discussion of a request, a message or what a customer wrote
    /// (`Reply::TaskChat`). The first
    /// `Chat` to it creates it.
    ConsulateThread {
        /// Its id.
        request: String,
    },
    /// Store a version of an answer or an approach and propose it.
    ConsulateAnswer {
        /// The request.
        request: String,
        /// Answer or approach.
        role: ext_store::Role,
        /// The text part.
        #[serde(default)]
        text: Option<String>,
        /// The JSON part, as text.
        #[serde(default)]
        json: Option<String>,
        /// What [`Command::ExternalFileAdd`] gave.
        #[serde(default)]
        files: Vec<ext_store::ExtFile>,
    },
    /// Propose that a request gets no answer.
    ConsulateDiscard {
        /// The request.
        request: String,
    },
    /// Store a message to a client and propose sending it.
    ConsulateSend {
        /// The API key it goes to.
        key: String,
        /// The request it follows up.
        #[serde(default)]
        about: Option<String>,
        /// The text part.
        #[serde(default)]
        text: Option<String>,
        /// The JSON part, as text.
        #[serde(default)]
        json: Option<String>,
        /// What [`Command::ExternalFileAdd`] gave.
        #[serde(default)]
        files: Vec<ext_store::ExtFile>,
    },
    /// Take a file of this node's disk in for an answer or a message
    /// (`Reply::ExternalFile`); it waits an hour for the draft that names it.
    ExternalFileAdd {
        /// The store of the draft.
        store: ext_store::Book,
        /// The API key, the partner or the customer it goes to.
        to: String,
        /// The file: a bare name in the download directory, or an absolute path.
        path: String,
        /// What the other side calls it; absent = its own name.
        #[serde(default)]
        name: Option<String>,
        /// Its media type; absent = by the name's ending.
        #[serde(default)]
        mime: Option<String>,
    },
    /// Write a file of a request, an answer or a message to this node's disk
    /// (`Reply::ExternalFileSaved`).
    ExternalFileSave {
        /// The store it sits in.
        store: ext_store::Book,
        /// The request, message or reply.
        id: String,
        /// The answer or approach it belongs to; absent = the request's or
        /// message's own.
        #[serde(default)]
        version: Option<String>,
        /// Which of its files.
        sha256: String,
        /// Where to, as in [`Command::DownloadFile`].
        #[serde(default)]
        dest: Option<String>,
    },
    /// The bytes of such a file (`Reply::UploadBytes`), for the preview.
    /// Window-only INTERNAL like [`Command::ReadUploadBytes`]: an agent has
    /// [`Command::ExternalFileSave`].
    ReadExternalFile {
        /// The store it sits in.
        store: ext_store::Book,
        /// The request or message.
        id: String,
        /// As in [`Command::ExternalFileSave`].
        version: Option<String>,
        /// Which of its files.
        sha256: String,
        /// Refuse anything larger before reading (bytes).
        cap: u64,
    },
    /// The bytes of [`Command::ExternalFileAdd`] are written.
    NetExternalFile {
        /// The store it was taken in for.
        store: ext_store::Book,
        /// Its room.
        ticket: u64,
        /// It is in its place.
        kept: bool,
    },
    /// The bots and the open invitations (`docs_archive/consulate/bots_and_customers.md`).
    ConsulateBots,
    /// Propose a bot. Its context secret is drawn here and given to the
    /// members with the card.
    ConsulateBotCreate {
        /// The messenger.
        provider: String,
        /// Its account there.
        account: String,
        /// What the members call it.
        name: String,
        /// The bridge that runs it; can follow later.
        #[serde(default)]
        machine: Option<consulate::bots::Machine>,
    },
    /// Propose another name, state or bridge for a bot; absent = unchanged.
    ConsulateBotEdit {
        /// The bot.
        bot: String,
        /// The new name.
        #[serde(default)]
        name: Option<String>,
        /// The new state; `ended` is for good.
        #[serde(default)]
        state: Option<consulate::bots::BotState>,
        /// The bridge that runs it from then on.
        #[serde(default)]
        machine: Option<consulate::bots::Machine>,
    },
    /// Propose an invitation; its code waits on this seat until the vote
    /// passed ([`Command::ConsulateInviteReveal`]).
    ConsulateInviteCreate {
        /// The bot it is for.
        bot: String,
        /// How long it lets somebody in; absent = seven days.
        #[serde(default)]
        valid_secs: Option<u32>,
        /// Whether the admission takes a vote of its own.
        #[serde(default)]
        second_vote: bool,
        /// What the customer gets.
        #[serde(default)]
        limits: consulate::bots::CustomerLimits,
    },
    /// Propose people as customers in one vote, after which the seats let them in
    /// by themselves: 1 to 64 mail contacts of an `email` bot, or up to 1,024
    /// people of a `teams` bot's own organisation.
    ConsulateCustomersAdd {
        /// The bot.
        bot: String,
        /// Their addresses.
        #[serde(default)]
        addresses: Vec<String>,
        /// A line each: [`consulate::export::person_of`].
        #[serde(default)]
        people: Vec<String>,
    },
    /// Propose the customers a bridge exported (`molt-bridge export`), as
    /// [`Self::ConsulateCustomersAdd`].
    ConsulateCustomersImport {
        /// The bot, new and of the same account.
        bot: String,
        /// The file: a bare name in the download directory, or an absolute path.
        path: String,
    },
    /// Show an invitation's code, once, on the seat that proposed it.
    ConsulateInviteReveal {
        /// The invitation.
        invite: String,
    },
    /// Propose ending an open invitation.
    ConsulateInviteEnd {
        /// The invitation.
        invite: String,
    },
    /// The customers of the bots, one page.
    ConsulateCustomers {
        /// Of one bot only.
        #[serde(default)]
        bot: Option<String>,
        /// The last one of the page before.
        #[serde(default)]
        after: Option<String>,
        /// Only those whose id, names or notes contain it, as far as the
        /// caller reads them.
        #[serde(default)]
        search: String,
    },
    /// One customer with their messages and the replies.
    ConsulateCustomer {
        /// The customer, or the id of one of their messages.
        customer: String,
    },
    /// Propose another state or other limits for a customer; absent =
    /// unchanged. Whoever ended comes back by an invitation alone.
    ConsulateCustomerSet {
        /// The customer.
        customer: String,
        /// The new state.
        #[serde(default)]
        state: Option<consulate::bots::CustomerState>,
        /// The new limits, all of them.
        #[serde(default)]
        limits: Option<consulate::bots::CustomerLimits>,
    },
    /// Hold a customer at once, without a vote, three days at most.
    ConsulateHold {
        /// The customer.
        customer: String,
        /// For how long; 0 ends this seat's hold.
        secs: u32,
    },
    /// What this seat's member notes about a customer, for all members; takes
    /// the place of their note before, and an empty text removes it.
    ConsulateNote {
        /// The customer.
        customer: String,
        /// The note, 4 KiB at most.
        text: String,
    },
    /// Store a reply to a customer and propose it.
    ConsulateReply {
        /// The customer.
        customer: String,
        /// The messages it closes; none is a message of the DAO's own.
        #[serde(default)]
        closes: Vec<consulate::desk::Answers>,
        /// The text; it may be absent beside files.
        #[serde(default)]
        text: Option<String>,
        /// What [`Command::ExternalFileAdd`] gave.
        #[serde(default)]
        files: Vec<ext_store::ExtFile>,
        /// How long it may wait to be begun; absent = seven days.
        #[serde(default)]
        valid_secs: Option<u32>,
    },
    /// A client's call. The external listener's only door, and never a
    /// member tool: a member could act as a client.
    ConsulateExternal(consulate::client::ExternalCall),

    // --- Diplomacy (docs_archive/diplomacy/diplomacy.md) ---
    /// The partners, the drafts and the DAO key as this seat sees them.
    DiplomacyContacts,
    /// The partner's logo, checked again (`Reply::UploadBytes`). Window-only
    /// INTERNAL like [`Command::ReadUploadBytes`]: the check does not read
    /// images, an agent reads [`diplomacy::ContactView::logo`].
    ReadPartnerLogo {
        /// The connection.
        peer: String,
    },
    /// Make an invitation link; it works once.
    DiplomacyLinkCreate,
    /// Take a partner's link in as a draft. Dials nothing.
    DiplomacyLinkImport {
        /// The link.
        link: ext_store::MemberSecret,
    },
    /// Propose a draft as a contact, or other relays for one.
    DiplomacyContactPropose {
        /// The draft, or the contact's `peer`.
        draft: String,
        /// As the partner says it over a second channel.
        fingerprint: String,
        /// What the members call it, in the proposer's words; absent = the name
        /// it has. Never taken from its card.
        #[serde(default)]
        name: Option<String>,
        /// Where to meet it; empty = every relay both DAOs use.
        #[serde(default)]
        relays: Vec<String>,
        /// The `rev` of the contact the proposer saw, 0 = a draft. Refused if
        /// it is another by now.
        #[serde(default)]
        rev: Option<u32>,
    },
    /// Propose what partners see.
    DiplomacyProfile {
        /// The name.
        name: String,
        /// The description.
        #[serde(default)]
        desc: String,
        /// Whether partners see the DAO's logo; absent: as it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        logo: Option<bool>,
    },
    /// Propose switching Diplomacy on, to paused, or off.
    DiplomacyMode {
        /// The new value.
        value: diplomacy::ModeValue,
    },
    /// Propose making the DAO key, or a new one.
    DiplomacyKeyInit {
        /// Why.
        reason: diplomacy::KeyReason,
    },
    /// Give up what this seat holds of unfinished keys and start over. A key
    /// made of what it gave up never comes to be.
    DiplomacyKeyRestart {
        /// The member knows that.
        confirm: bool,
    },
    /// Propose a message to a partner.
    DiplomacyMessage {
        /// The connection.
        peer: String,
        /// The text part.
        #[serde(default)]
        text: Option<ext_store::ExtText>,
        /// The JSON part, as text.
        #[serde(default)]
        json: Option<ext_store::ExtText>,
        /// Files taken in with `ExternalFileAdd`.
        #[serde(default)]
        files: Vec<ext_store::ExtFile>,
        /// The message it answers, as the lists name it.
        #[serde(default)]
        reply_to: Option<String>,
    },
    /// Propose a size limit with one partner; it holds once both DAOs voted
    /// for the same number.
    DiplomacyLimit {
        /// The connection.
        peer: String,
        /// Bytes per message.
        bytes: u32,
    },
    /// Propose to stop a message that is not delivered.
    DiplomacyCancel {
        /// The message.
        id: String,
    },
    /// Propose to end a connection for good; the partner is told.
    DiplomacySeparate {
        /// The connection.
        peer: String,
        /// Whether this DAO keeps its copy.
        history: diplomacy::History,
    },
    /// Propose to delete the kept copy of an ended connection.
    DiplomacyPurge {
        /// The connection.
        peer: String,
    },
    /// One page of a folder.
    DiplomacyList {
        /// Which.
        folder: diplomacy::Folder,
        /// One connection only; a history needs it.
        #[serde(default)]
        peer: Option<String>,
        /// Only those whose start has this text, whatever its case.
        #[serde(default)]
        search: String,
        /// The oldest first.
        #[serde(default)]
        oldest_first: bool,
        /// The page with this message, instead of `page`.
        #[serde(default)]
        around: Option<String>,
        /// From 0.
        #[serde(default)]
        page: usize,
    },
    /// One message in full.
    DiplomacyRead {
        /// As the lists name it.
        id: String,
    },
    /// An opened envelope from a partner's mailbox (engine-internal).
    NetDipMail {
        /// The mailbox it came by.
        mailbox: String,
        /// The envelope.
        envelope: vault::SecretBytes,
        /// Workspace scope (a closed workspace's reports are dropped).
        #[serde(default)]
        scope: Option<u64>,
    },
    /// All mail of a mailbox until then is stored (engine-internal).
    NetDipRead {
        /// The mailbox.
        mailbox: String,
        /// Unix seconds.
        at: u64,
        /// Workspace scope.
        #[serde(default)]
        scope: Option<u64>,
    },
    /// An attempt asks before each envelope whether the DAO still says this
    /// (engine-internal).
    NetDipDue {
        /// The connection.
        peer: String,
        /// The statement's root.
        root: String,
        /// Workspace scope.
        #[serde(default)]
        scope: Option<u64>,
    },
    /// An attempt to reach a partner ended (engine-internal).
    NetDipSent {
        /// The connection.
        peer: String,
        /// The statement's root.
        root: String,
        /// The attempt.
        k: u32,
        /// A relay took it.
        ok: bool,
        /// Workspace scope.
        #[serde(default)]
        scope: Option<u64>,
    },

    // --- the purse (docs_archive/chain/wallet_treasury_design.md) ---
    /// Propose the purse's init vote (W4: the only door).
    WalletInit,
    /// This seat's consent to the current run (W6: a decline ends it).
    WalletConsent {
        /// Consent; `false` declines.
        accept: bool,
    },
    /// Start a new run after an abort.
    WalletRetry,
    /// Set a damaged keys file aside; a part held in memory is written
    /// back, else this seat is watch-only; backups resume (W5).
    WalletAcknowledgeLoss,
    /// The off-actor daemon probe reporting (engine-internal).
    NetWalletProbe {
        /// The daemon's height; `None` on failure.
        height: Option<u64>,
        /// The failure, one line.
        #[serde(default)]
        error: String,
        /// Probe incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A purse control frame landed (engine-internal: the transport
    /// speaks). The seat is the MLS sender, never a frame field.
    NetWalletFrame {
        /// The MLS-authenticated sender.
        from: MemberId,
        /// The frame, its tag included.
        body: vault::SecretBytes,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A frame of the store for content from outside landed
    /// (engine-internal). The seat is the MLS sender, never a frame field.
    NetExtFrame {
        /// The MLS-authenticated sender.
        from: MemberId,
        /// The frame, its tag included.
        body: vault::SecretBytes,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A frame of the DAO key landed (engine-internal). The seat is the MLS
    /// sender, never a frame field.
    NetDipFrame {
        /// The MLS-authenticated sender.
        from: MemberId,
        /// The frame, its tag included.
        body: vault::SecretBytes,
        /// When its sender says it was sent (unix seconds).
        #[serde(default)]
        at: u64,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The scanner reporting progress (engine-internal).
    NetWalletScan {
        /// Scanned up to here.
        scan_height: u64,
        /// The daemon's height, when this round got a trusted one.
        #[serde(default)]
        daemon_height: Option<u64>,
        /// Why scanning stopped, if it did.
        #[serde(default)]
        paused: Option<String>,
        /// A daemon fault, one line.
        #[serde(default)]
        error: String,
        /// The daemon answered this round.
        #[serde(default)]
        connected: bool,
        /// The scan state's bytes (`molt_treasury::scan::ScanState`); empty
        /// when unchanged.
        #[serde(default)]
        state: vault::SecretBytes,
        /// Scanner incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A seat's key part status frame landed (engine-internal).
    NetWalletStatus {
        /// The MLS-authenticated seat.
        from: MemberId,
        /// What it says of itself.
        status: wallet::ShareStatus,
        /// The init it speaks of; another purse's status is dropped.
        #[serde(default)]
        init: u64,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A seat's answer to this seat's view ask landed (engine-internal).
    NetWalletViewAnswer {
        /// The MLS-authenticated seat.
        from: MemberId,
        /// The view key's 32 bytes; checked against the address.
        view: vault::SecretBytes,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },

    // --- founding-ritual transport events (engine-internal) ---
    /// A member activated their invite link: their JoinRequest arrived on
    /// the invite queue. Sent by the node's own ritual transport tasks
    /// (engine-internal, like `NetDelivered` — never an MCP tool: it
    /// would allow forging members). The engine verifies the ticket MAC.
    NetJoinRequested {
        /// Which invite (0-based index into the ritual's seat list).
        seat: u32,
        /// The member's self-chosen display name.
        member: MemberId,
        /// The member's identity public key, lowercase hex.
        identity_pk: String,
        /// The member's Nostr transport anchor (x-only BIP-340 key,
        /// lowercase hex) — the third anchor the founder seals into the
        /// roster. Empty only from a pre-N1 joiner (whose MAC then fails v2).
        #[serde(default)]
        nostr_pk: String,
        /// `HMAC(KDF(ticket), 0x02 ‖ name ‖ 0 ‖ pk ‖ 0 ‖ nostr_pk)`,
        /// lowercase hex (invite MAC v2 — binds the third anchor too).
        proof: String,
        /// The member's reply-queue handover (JSON of the transport's
        /// `ReplyHandover`) so the founder can send the canonical table
        /// back. Opaque here — core has no transport dependency. Empty on
        /// the legacy path where the founder pre-created the reply queue.
        #[serde(default)]
        reply: String,
        /// On Nostr: the PROVEN sender of the gift wrap this request arrived
        /// in (x-only hex — NIP-59 verifies the seal signature and that the
        /// rumor's author is the sealer). The founder requires it to equal
        /// the claimed `nostr_pk`, which is what makes the third anchor
        /// proof-of-POSSESSED rather than merely chosen. Empty on the
        /// loopback path, where the ritual has no wrap to prove anything.
        #[serde(default)]
        sender_npub: String,
        /// The member's MLS KeyPackage (hex of the wire bytes) so the founder
        /// can add it to the group. Empty on a pre-MLS path.
        #[serde(default)]
        key_package: String,
        /// The relays the joiner actually dials (its confirmed subset of the
        /// invite pool) — display-grade: lets the founder's ritual log name a
        /// relay this member cannot reach. Empty = no declaration.
        #[serde(default)]
        relays: Vec<String>,
        /// The member's vault key (X25519, lowercase hex). Empty from an
        /// older joiner.
        #[serde(default)]
        vault_pk: String,
        /// The joiner build's capabilities (display-grade, not MAC-bound).
        /// Empty from an older joiner.
        #[serde(default)]
        caps: Vec<String>,
        /// Ritual incarnation (stale ritual commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// **Resync one seat** (`delivery_guarantee.md` §11): forget what this
    /// node holds as accepted from `member`, so its retained history is
    /// delivered again - for a window that predates the seat's restore. A
    /// human decision: a tool.
    ResyncSeat {
        /// The seat whose inbound state is reset (a roster member, not self).
        member: MemberId,
        /// `true` (the default): skip - the next frame is the baseline, what
        /// lies below is lost, loudly; a running re-fetch ends. `false`: the
        /// history re-fetch.
        #[serde(default = "default_true")]
        give_up: bool,
    },
    /// A surviving coordinator **mints a recovery link** for a member who lost
    /// its device (`recovery_ritual.md` §3): a human decision (an existing seat,
    /// manually granted), so it is a tool on both surfaces. The engine opens a
    /// dedicated recovery queue, mints a single-use ticket, renders a
    /// `molt://recover/…` link, and listens for the returning member's request.
    RecoverInviteStart {
        /// The returning member's seat handle (must be an anchored roster member).
        member: MemberId,
        /// Lift THIS seat's `seat still active` hold for the link's restore:
        /// the running device will be removed. Local, never sent.
        #[serde(default)]
        override_hold: bool,
    },
    /// Lift THIS seat's `seat still active` hold on one open `Restored`
    /// card (`docs_archive/ritual/recovery_auto_approval.md` §3a): the
    /// running device will be removed. Every other gate still applies;
    /// nothing crosses the wire, and it ends with the card or a restart.
    /// A human decision: a tool on both surfaces.
    OverrideRestoreHold {
        /// The `Restored` card.
        proposal: ProposalId,
    },
    /// A member who **lost its device** rejoins from a coordinator-minted
    /// `molt://recover/…` link and its recovery phrase (`recovery_ritual.md`
    /// §4) — a human decision on a fresh device, so it is a tool on both
    /// surfaces. The engine runs the rejoin off the actor: re-derive the seat
    /// identity, prove it to the coordinator, re-enter the MLS group from the
    /// Welcome, verify the served chain from its genesis — the outcome arrives
    /// as `NetRecoverSealed` / `NetRecoverFailed`.
    RecoverStart {
        /// The `molt://recover/…` link (must carry the transport handover).
        link: String,
        /// The seat's recovery phrase (the identity re-derives from it).
        phrase: String,
        /// The relays to dial among the link's own, in any order; empty =
        /// every one this node can dial. A relay the link does not name, or
        /// this node cannot dial, is refused rather than dropped.
        #[serde(default)]
        relays: Vec<String>,
    },
    /// Abort this node's running rejoin (`RecoverStart`): the task stops,
    /// its late results are dropped, nothing is written.
    RecoverCancel,
    /// A returning member's **recovery request** arrived on the coordinator's
    /// recovery queue (engine-internal — the recovery-ritual transport speaks to
    /// the engine; a member must not be able to forge one). The coordinator
    /// verifies the seat proof against the anchored roster key and proposes the
    /// threshold `Membership{Restored}` re-admission.
    NetRecoverRequested {
        /// The seat's member handle.
        member: MemberId,
        /// The member's re-derived identity pk (must equal the anchored one).
        identity_pk: String,
        /// The member's fresh MLS KeyPackage (hex) to re-key its leaf.
        key_package: String,
        /// The recovery ticket the seat proof is bound to.
        ticket: String,
        /// The seat proof: `sign(identity, ticket ‖ key_package ‖ republic_id
        /// ‖ new_nostr_pk)` under `molt-seat-proof-v2`.
        seat_proof: String,
        /// The rejoiner's NEW transport anchor (N4b §8.3), bound by the seat
        /// proof. Empty on the loopback path. Validated at the ingest choke
        /// point before it can reach a chain block.
        #[serde(default)]
        new_nostr_pk: String,
        /// The rejoiner's relay declaration (R5), bound by the seat proof.
        /// Empty = no declaration.
        #[serde(default)]
        relays: Vec<String>,
        /// The rejoiner's own co-signature over
        /// [`chain::restore_consent_bytes`] — its automatic approval of its
        /// re-admission (recovery approval design, 2026-08-08). Validated at
        /// the ingest choke point; rides the `Restored` change and counts as
        /// one distinct signer. Empty on pre-consent requests.
        #[serde(default)]
        consent: String,
        /// The member's reply-queue handover, for the coordinator to send the
        /// Welcome back once re-admission commits. Opaque here.
        #[serde(default)]
        reply: String,
        /// The gift wrap's PROVEN author, filled by the transport task that
        /// peeled it — never by the sender's own claim (the founding twin
        /// `NetJoinRequested.sender_npub` works the same way).
        ///
        /// It is the proof-of-possession for `new_nostr_pk`: a secp256k1 key
        /// that appears in a request signs nothing by itself, so without this
        /// a relay-level attacker could redirect the coordinator's Welcome to
        /// a key it does not hold. Empty on the loopback path, which has no
        /// wrap author.
        #[serde(default)]
        sender_npub: String,
        /// The rejoiner asked for the anchor-first order: the anchor goes
        /// out before anything is proposed.
        #[serde(default)]
        anchor_first: bool,
        /// Unix second the rejoiner's run started (0 = an older rejoiner):
        /// an earlier run on the same link never replaces a later one.
        #[serde(default)]
        started: u64,
        /// The rejoiner build's capabilities. Empty from an older rejoiner.
        #[serde(default)]
        caps: Vec<String>,
        /// Ritual incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The anchor-first rejoiner verified the served anchor (engine-
    /// internal, from a recovery inbox): the coordinator proposes, seals
    /// and re-keys now.
    NetRecoverReady {
        /// The returning seat.
        member: MemberId,
        /// The link's ticket.
        ticket: String,
        /// The run that is ready ("" = an older rejoiner).
        #[serde(default)]
        attempt: String,
        /// The gift wrap's proven author (the rejoiner's new anchor), hex.
        sender: String,
        /// Workspace net scope.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The anchor-first rejoiner misses anchor pieces (engine-internal).
    NetRecoverWant {
        /// The returning seat.
        member: MemberId,
        /// The link's ticket.
        ticket: String,
        /// Indexes not received.
        missing: Vec<u32>,
        /// The run asking ("" = an older rejoiner).
        #[serde(default)]
        attempt: String,
        /// The gift wrap's proven author, hex.
        sender: String,
        /// Workspace net scope.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A member returned their seal signature over the final roster table
    /// (engine-internal; the engine verifies it against the anchored key).
    NetSealSigned {
        /// Which invite (0-based index into the ritual's seat list).
        seat: u32,
        /// The Ed25519 signature over the canonical table, lowercase hex.
        sig: String,
        /// On Nostr: the MLS-authenticated author of the 445 that carried
        /// this signature. The signature is verified against the seat's
        /// anchored key anyway, so this is defence in depth — it refuses a
        /// signature attributed to a seat its author does not hold. Empty
        /// on the loopback path (a private queue authenticated it instead).
        #[serde(default)]
        from: String,
        /// Ritual incarnation (stale ritual commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A member's seed-backup attestation arrived on the founder
    /// (engine-internal; verified against the seat's anchored key over
    /// `molt_storage::backup_confirm_bytes` of the ratified table —
    /// `seed_backup_confirmation.md` ❻½).
    NetBackupConfirmed {
        /// Which invite (0-based index into the ritual's seat list).
        seat: u32,
        /// The Ed25519 signature over the attestation bytes, lowercase hex.
        sig: String,
        /// The authenticated wire author (defence in depth, like
        /// `NetSealSigned.from`); empty on the loopback path.
        #[serde(default)]
        from: String,
        /// Ritual incarnation (stale ritual commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Test the S3 backup target (the backup settings panel's Test button):
    /// a real SigV4-signed `HEAD /bucket` probe over the configured dialer
    /// (Tor when enabled — fail-closed, like every dial), run off the actor;
    /// the result lands in `session.s3_test`. Safe to expose — it only reads
    /// whether the bucket answers, with the configured credentials.
    NetTestS3 {
        /// Which target to probe; absent = the workspace-backup bucket, so
        /// a caller that predates the media bucket keeps its behaviour.
        #[serde(default)]
        target: S3Target,
        /// Endpoint URL to test (`https://…` / `http://…`; MinIO and onion
        /// endpoints supported, path-style). Empty tests the saved
        /// `settings.s3_endpoint`.
        #[serde(default)]
        endpoint: String,
        /// Access key id; empty falls back to the saved settings.
        #[serde(default)]
        access_key: String,
        /// Secret key; empty falls back to the saved settings.
        #[serde(default)]
        secret_key: String,
        /// Bucket to probe; empty falls back to the saved settings.
        #[serde(default)]
        bucket: String,
    },
    /// The outcome of a [`Command::NetTestS3`] probe, reported back from the
    /// off-actor probe task (engine-internal, never an MCP tool).
    NetTestS3Result {
        /// Which target this verdict is about - it decides which session
        /// slot it lands in.
        #[serde(default)]
        target: S3Target,
        /// `"ok"` or `"error: …"`; written verbatim into `session.s3_test`.
        result: String,
    },
    /// Test whether Tor is actually there and working (the anonymity settings
    /// panel's "Test Tor" button), run off the actor; the verdict lands in
    /// `session.tor_test`.
    ///
    /// The probe climbs an HONEST ladder and reports which rung it reached
    /// (see [`TorTestState`]): a socket answering at the SOCKS address is
    /// **not** a working Tor, and only a dial THROUGH Tor to a relay the
    /// operator already confirmed proves a circuit. It never invents a host
    /// to dial (ADR-0004 — nothing is pre-configured), so with an empty or
    /// fully blocked relay pool it stops at the partial rung and says so.
    ///
    /// Safe to expose: it opens at most one connection, to the operator's
    /// own proxy and their own confirmed relay.
    NetTestTor {
        /// Anonymity network to test (`"tor"`; anything else is refused as
        /// [`TorTestState::Off`]). Empty tests the saved
        /// `settings.anonymity`.
        #[serde(default)]
        network: String,
        /// Tor mode (`"local" | "embedded" | "whonix"`); empty falls back to
        /// the saved `settings.tor_mode`.
        #[serde(default)]
        mode: String,
        /// Local Tor SOCKS port; `0` falls back to the saved
        /// `settings.tor_port` (nothing can listen on port 0, so it is a
        /// safe "not given" marker).
        #[serde(default)]
        port: u16,
    },
    /// The outcome of a [`Command::NetTestTor`] probe, reported back from the
    /// off-actor probe task (engine-internal, never an MCP tool — an agent
    /// must not be able to forge a "Tor works" verdict).
    NetTestTorResult {
        /// The honest verdict; written into `session.tor_test`.
        result: TorTest,
        /// Which probe request this answers (the engine's test generation).
        /// A stale result — an older probe resolving after the anonymity
        /// settings changed — is dropped instead of claiming the new
        /// configuration was tested.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Reset the embedded Tor client: drop it and remove its on-disk state
    /// and cache, so the next dial bootstraps from scratch. This picks new
    /// entry guards, so it is the operator's act only - the automatic
    /// rebuild keeps them. Refused unless the route the node booted on or
    /// the saved one is `tor` / `embedded`.
    NetResetTor,
    /// The newest entries of this node's log file ([`Reply::Log`]), read
    /// across the daily files. SEAT scope: a log names members and relays.
    ReadLog {
        /// Entries wanted, capped at [`READ_LOG_MAX_LINES`].
        #[serde(default = "default_read_log_lines")]
        lines: usize,
        /// Which entries.
        #[serde(default)]
        level: LogFilter,
    },
    /// State and log in one local archive for a hand-over
    /// ([`Reply::SupportDump`]): the state reads as JSON plus the raw daily
    /// log files. With `share`, only what the open republic may see of it
    /// goes in. A recovery phrase and the write-only secrets stay out. SEAT
    /// scope.
    SupportDump {
        /// Days of log back from today (UTC), 1..=[`SUPPORT_DUMP_MAX_DAYS`];
        /// the newest file rides along whatever its day.
        #[serde(default = "default_support_dump_days")]
        days: usize,
        /// Also share the written archive into the group chat, as
        /// [`Command::ShareFile`] would; the path is the engine's own.
        #[serde(default)]
        share: bool,
    },
    /// List the configured S3 bucket's backup objects (the settings backup
    /// table's refresh): a SigV4-signed ListObjectsV2 under the `molt/`
    /// prefix over the configured dialer (Tor when enabled — fail-closed),
    /// run off the actor. The outcome classifies into real
    /// `session.backup_orphans` (objects with no matching local workspace)
    /// and `session.s3_list`; with no backup target configured it fails
    /// fast with an honest note and an empty table. Always driven by the
    /// SAVED settings. Safe to expose — it only reads the bucket.
    NetListBackups,
    /// The outcome of a [`Command::NetListBackups`] listing, reported back
    /// from the off-actor listing task (engine-internal, never an MCP tool
    /// — an agent must not be able to forge bucket contents).
    NetListBackupsResult {
        /// `"ok"` or `"error: …"`; written verbatim into `session.s3_list`.
        result: String,
        /// The listed objects (empty on error); the engine classifies them
        /// against the locally known workspaces at arrival time.
        #[serde(default)]
        objects: Vec<BackupObject>,
        /// Which listing request this answers (the engine's listing
        /// generation). A stale result — an older request resolving after a
        /// newer one, possibly against previously saved settings — is
        /// dropped instead of overwriting the newer table.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Run one workspace's automatic backup NOW (the manual "backup now to
    /// S3" trigger — a human decision, so a tool on both surfaces): builds
    /// the crash-consistent `molt-export-v1` blob in `workspace` key mode
    /// (restorable from recovery phrase + workspace id, no prompt) and PUTs
    /// it to the configured bucket over the configured dialer (Tor when
    /// enabled — fail-closed), then prunes old copies beyond
    /// `s3_keep_copies`. Same off-actor task as the ticker; the honest
    /// outcome lands in the workspace entry (stamp only on a confirmed
    /// upload, `backup_error` otherwise).
    BackupNow {
        /// The workspace id ([`WorkspaceInfo::id`]).
        id: WorkspaceId,
    },
    /// Fetch the NEWEST bucket backup of a workspace onto this device — a
    /// human decision (the backup table's restore button), so a tool on both
    /// surfaces (S7, `backup_restore_design.md` §10). Downloads the blob
    /// VERBATIM into a [`SEALED_RESTORED`] stub the Open list shows; **no
    /// secret is asked and nothing is decrypted** — opening the entry with
    /// its recovery phrase later drives the verified restore pipeline
    /// ([`Command::DecryptWorkspace`]). Refused while a workspace with this
    /// id already exists locally.
    BackupFetch {
        /// The workspace id ([`WorkspaceInfo::id`]) — the bucket pseudonym.
        id: WorkspaceId,
    },
    /// The fetch task's outcome (engine-internal, from the off-actor fetch
    /// task — an agent must not be able to forge a fetched artifact).
    NetBackupFetched {
        /// The fetched workspace id.
        id: WorkspaceId,
        /// Empty on success; the honest reason otherwise.
        #[serde(default)]
        error: String,
    },
    /// The backup ticker's heartbeat (engine-internal, sent by the engine's
    /// own clock): the synchronous handler only DECIDES — workspaces whose
    /// auto-backup pref is on, whose interval elapsed, and whose key is
    /// accessible spawn an off-actor upload task; sealed-at-rest workspaces
    /// are skipped with an honest status (design P6).
    BackupTick,
    /// The backup task confirmed the upload (engine-internal, from the
    /// off-actor backup task — an MCP agent must not be able to forge a
    /// backup stamp). ONLY this moves `prefs.last_backup`.
    NetBackupDone {
        /// The backed-up workspace.
        id: WorkspaceId,
        /// Unix seconds the blob was built (the object key's timestamp).
        ts: u64,
        /// The confirmed bucket object key.
        object: String,
        /// Blob size in bytes.
        bytes: u64,
        /// Retention-pruning failure, honestly (empty = pruned fine). A
        /// prune failure never blocks the backup — the next successful
        /// backup re-prunes.
        #[serde(default)]
        prune_error: String,
        /// Byte-quota outcome, honestly (empty = the bucket fits its limit,
        /// or no limit is set). Its own field because it is a different
        /// story from a failed prune: the quota may be unreachable without
        /// deleting a workspace's last copy, which is reported, never done.
        #[serde(default)]
        quota_error: String,
        /// Content fingerprint of the upload, hex (`backup_restore_design.md` §6.4a).
        #[serde(default)]
        fingerprint: String,
        /// Fingerprint of the bucket target, hex.
        #[serde(default)]
        target: String,
        /// Nothing uploaded: the content matches `object`, still in the bucket.
        #[serde(default)]
        unchanged: bool,
    },
    /// The backup task failed (engine-internal); the stamp stays untouched
    /// and the real reason is surfaced verbatim — never a fake success.
    NetBackupFailed {
        /// The workspace whose backup failed.
        id: WorkspaceId,
        /// The failure, honestly.
        error: String,
        /// A retry cannot heal it (a damaged purse keys file): back off.
        #[serde(default)]
        hold: bool,
    },
    /// A founding seat's real, joinable invite link became available once its
    /// queue was provisioned on the SMP server (engine-internal, from the
    /// off-actor provisioning task). Carries the transport handover, so it is
    /// never an MCP tool.
    NetRitualLinkReady {
        /// Which seat (0-based).
        seat: u32,
        /// The full `molt://invite/…` link (with the transport handover).
        link: String,
        /// Ritual incarnation (stale ritual commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A minted recovery link became available once its dedicated queue was
    /// provisioned (engine-internal, from the off-actor recovery-mint task).
    /// Carries the transport handover, so it is never an MCP tool.
    NetRecoverLinkReady {
        /// The returning member the link re-admits.
        member: MemberId,
        /// The full `molt://recover/…` link (with the transport handover).
        link: String,
        /// Ritual incarnation (stale ritual commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A recovery link's off-actor queue provisioning failed (e.g. the SMP
    /// server is unreachable), so no link will ever arrive (engine-internal,
    /// from the recovery-mint task). The engine surfaces the calm
    /// `recovery-link-failed:` notice — the flip side of
    /// [`Command::NetRecoverLinkReady`] — and unregisters the dead mint's
    /// ticket. Never an MCP tool.
    NetRecoverLinkFailed {
        /// The returning member the failed link was minted for.
        member: MemberId,
        /// A reason for the operator (`mesh-not-running`, or transport text).
        reason: String,
        /// The failed mint's single-use ticket, so the spend-once guard can
        /// unregister it (it never left this node).
        ticket: String,
        /// Workspace scope (stale reports for a closed workspace are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A minted link's inbox is not readable yet and keeps retrying
    /// (engine-internal, review R8): the pending notice names why.
    NetRecoverLinkWaiting {
        /// The returning member the link is minted for.
        member: MemberId,
        /// Why it waits, one fact.
        reason: String,
        /// Workspace scope.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The founder's off-actor SMP provisioning failed (e.g. the server is
    /// unreachable), so the founding can never seal (engine-internal). The
    /// engine fails the create run rather than leaving it stuck. Not a tool.
    NetRitualFailed {
        /// A human-readable reason.
        error: String,
        /// Ritual incarnation.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The founder's own ritual task reporting a NON-FATAL transport
    /// condition (engine-internal) — e.g. the group channel cannot be heard
    /// after a window roll. Appends to the founding log and never fails the
    /// run: a one-shot `CreatePropose` must not die on a relay blip. Never a
    /// tool — an MCP agent must not be able to write lines into a founding
    /// log.
    NetRitualNote {
        /// The line to append, already worded by the task.
        note: String,
        /// Ritual incarnation.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The joiner's twin of [`Command::NetRitualNote`], scoped to the join
    /// wizard's run log. Never a tool, same reason.
    NetJoinNote {
        /// The line to append.
        note: String,
        /// Join incarnation.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The REJOINER's twin of [`Command::NetJoinNote`]: the recovery task
    /// reporting where its wait stands (the join task surfaces a deaf
    /// relay live; recovery is the one flow whose user has already lost
    /// their device, so a wait is never silent). Never a tool, same reason.
    NetRecoverNote {
        /// The status line (compact, one fact).
        note: String,
        /// Recovery incarnation.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A returning member reports that its rejoin failed or was cancelled
    /// (engine-internal, from the recovery inbox). With an `attempt` it
    /// withdraws that run; without one it is only logged.
    NetRecoverPeerFailed {
        /// The seat.
        member: MemberId,
        /// Why, as the rejoiner saw it.
        reason: String,
        /// The rejoiner's build version.
        version: String,
        /// The run withdrawn ("" = an older rejoiner: log only).
        #[serde(default)]
        attempt: String,
        /// The gift wrap's sealing key (the rejoiner's new anchor), hex.
        sender: String,
    },
    /// The coordinator's live report of the re-admission vote (engine-
    /// internal, `recovery_auto_approval.md` §4): who has approved, out of
    /// which roster, toward which threshold. Display data for the rejoiner's
    /// checklist — carries no authority (the Welcome finishes a rejoin).
    NetRecoverProgress {
        /// The returning seat.
        member: String,
        /// Approvals needed (m).
        need: u32,
        /// The full roster, in roster order.
        roster: Vec<String>,
        /// Members whose voice is counted (approvals + the consent).
        approved: Vec<String>,
        /// Recovery incarnation.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A ritual publish task reporting its REAL per-relay outcome
    /// (engine-internal). Sent for every outcome — clean, partial and total
    /// failure — so "landed on 1 of 5 relays" and "landed nowhere" stop being
    /// indistinguishable from success. An empty `accepted` means nobody has
    /// the frame. Never a tool: an MCP agent must not be able to forge a
    /// relay outcome and thereby fail (or fake) a founding.
    NetRitualPublished {
        /// Which leg published — "seal", "genesis", …
        what: String,
        /// Relay URLs that accepted the event.
        #[serde(default)]
        accepted: Vec<String>,
        /// Pre-formatted `"url: reason"` per relay that refused, so the
        /// actor owns the wording.
        #[serde(default)]
        failed: Vec<String>,
        /// Ritual incarnation, or `None` for a leg published after the
        /// ritual was already taken (the genesis).
        #[serde(default)]
        generation: Option<u64>,
        /// Which workspace this leg belongs to, for legs published AFTER the
        /// ritual was taken. Without it a genesis report landing ~45 s later
        /// is attributed to whatever founding is on screen by then.
        #[serde(default)]
        workspace: String,
    },
    /// A real SMP join completed: the off-actor join task verified the sealed
    /// roster the founder distributed (engine-internal). The engine writes the
    /// joiner's own workspace from it. Never an MCP tool.
    NetJoinSealed {
        /// JSON of the verified `SealedRoster`.
        sealed: String,
        /// The joiner's own MLS group snapshot (hex of the `MlsMember` blob),
        /// produced by processing the founder's Welcome — node-local, sealed
        /// into the joiner's `transport.state`. Empty on a pre-MLS path.
        #[serde(default)]
        mls: String,
        /// The joiner's assembled direct-mesh handovers from the (best-effort)
        /// post-founding bootstrap; sealed into `transport.state.mesh`. Empty
        /// when the bootstrap did not run or did not complete.
        #[serde(default)]
        mesh: Vec<MeshLink>,
        /// The joiner's derived Nostr transport secret (32-byte secp256k1
        /// scalar, hex) — ticket-salted in the ritual, so it cannot be
        /// re-derived once the ritual is over; sealed into the joiner's
        /// `transport.state.nostr_sk` (like the MLS blob above, it rides an
        /// engine-internal command only). Empty on a legacy path.
        #[serde(default)]
        nostr_sk: String,
        /// The group's relay list as delivered inside the authenticated
        /// Welcome (N4) — sealed into `transport.state.relays`. Empty on a
        /// loopback/test join.
        #[serde(default)]
        relays: Vec<String>,
        /// The group's h-tag rotation seed (32 bytes, hex) from the same
        /// Welcome — sealed into `transport.state.rotation_seed`. Empty on a
        /// loopback/test join.
        #[serde(default)]
        rotation_seed: String,
        /// Join incarnation (a cancelled/restarted join drops stale results).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A real SMP join failed (engine-internal): surfaced into the join run.
    NetJoinFailed {
        /// A human-readable reason.
        error: String,
        /// Join incarnation.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A total-loss **recovery completed** (engine-internal): the off-actor
    /// rejoin task re-entered the MLS group and verified the coordinator-served
    /// chain from its genesis. The engine re-verifies and materializes the
    /// recovered workspace from the chain. Never an MCP tool.
    NetRecoverSealed {
        /// The recovered seat's member handle.
        member: MemberId,
        /// JSON of the full, verified `Vec<ChainBlock>` — the genesis carries
        /// the constitution the workspace materializes from.
        chain: String,
        /// The rejoiner's own post-Welcome MLS group snapshot (hex of the
        /// `MlsMember` blob), sealed into the recovered `transport.state`.
        #[serde(default)]
        mls: String,
        /// The re-established full-mesh handovers to the survivors (dynamic
        /// mesh membership); sealed into `transport.state.mesh` and — when the
        /// rejoin transport is available — the runtime supervisor stands up
        /// over them. Empty when the mesh re-join was skipped or timed out.
        #[serde(default)]
        mesh: Vec<MeshLink>,
        /// The returning seat's NEW Nostr transport secret (32-byte secp256k1
        /// scalar, hex): salted with the RECOVERY ticket, so it is a different
        /// key from the founding anchor that died with the lost device.
        ///
        /// The actor re-derives the same key from `(phrase, ticket)` and
        /// refuses a mismatch — the value here proves the rejoin task signed
        /// its request with the key the chain then anchored. Empty on a
        /// loopback/test recovery.
        #[serde(default)]
        nostr_sk: String,
        /// The group's h-tag rotation seed (32 bytes, hex) from the Welcome —
        /// sealed into `transport.state.rotation_seed`. The one piece of the
        /// Nostr shape the CHAIN cannot supply (the ratified relay pool comes
        /// from the verified chain, not from here). Empty on a loopback/test
        /// recovery.
        #[serde(default)]
        rotation_seed: String,
        /// The founding date the coordinator's Welcome handed on
        /// ([`SealedRoster::founded_ts`]); 0 = unknown.
        #[serde(default)]
        founded_ts: u64,
        /// The coordinator's word that its chain runs block-v2. Unproven
        /// until the catch-up passes the switch, so it only ever RAISES
        /// the manifest wall; false from an older coordinator.
        #[serde(default)]
        block_v2: bool,
        /// Restored seats the Welcome's epoch already re-keyed, by anchor.
        #[serde(default)]
        rekeyed: Vec<(MemberId, String)>,
        /// Recovery incarnation (a superseded recovery drops stale results).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A total-loss recovery failed (engine-internal): surfaced to the
    /// operator. Never an MCP tool.
    NetRecoverFailed {
        /// A human-readable reason.
        error: String,
        /// Recovery incarnation.
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A rejoiner's **mesh announce** arrived on the coordinator's recovery
    /// queue (engine-internal, from the recovery recv loop). The coordinator
    /// authenticates it against the just-re-keyed member, relays the ciphertext
    /// over the runtime mesh, and extends its own mesh toward the rejoiner.
    /// Never an MCP tool.
    NetRecoverAnnounced {
        /// Hex of the announcer's MLS-encrypted `MeshAnnounce`.
        ct: String,
        /// Ritual incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A node's off-actor **mesh-extension task** finished (engine-internal):
    /// its fresh per-pair link to a (re)announced member is ready to fold into
    /// the running mesh. The engine rebuilds its supervisor with the link
    /// (replacing any stale link to the same member) and persists the grown
    /// mesh. Never an MCP tool.
    NetMeshExtended {
        /// The ready-to-run link to the (re)announced member.
        link: MeshLink,
        /// Mesh incarnation (a torn-down mesh drops the extension).
        #[serde(default)]
        generation: Option<u64>,
    },

    // --- joining via invite (shared, co-equal) ---
    /// Begin joining a republic from its `molt://invite/…` link. The link must
    /// carry a v2 transport handover — a bare preview link, or a pre-N4
    /// queue-shaped one, is rejected. Since N4a the join runs over Nostr: the
    /// engine spawns the off-actor member task (gated on the operator's
    /// confirmed relay pool), shows the joiner's own recovery phrase, and
    /// seals the workspace once the founder seals (entering then waits for
    /// [`Command::JoinFinish`]) — the outcome arrives as `NetJoinSealed` /
    /// `NetJoinFailed`. The loopback seams still serve the state-level tests.
    JoinStart {
        /// The `molt://invite/…` link.
        invite: String,
        /// The joiner's handle.
        member: String,
        /// The relays to dial among the link's own, in any order; empty =
        /// every one this node can dial. A relay the link does not name, or
        /// this node cannot dial, is refused rather than dropped.
        #[serde(default)]
        relays: Vec<String>,
    },
    /// Ratify the founder's proposed charter (name + agenda), surfaced when the
    /// join reaches the ratification step (`join.awaiting_ratify`). This is the
    /// joiner's confirmation — it releases the seal signature and the join
    /// proceeds to open the workspace. Co-equal: an operator or the GUI.
    JoinConfirmCharter,
    /// Decline the founder's proposed charter (the other choice at the
    /// ratification step). The joiner's node tells the founder it declined (so
    /// the founder can re-mint) and the join ends as failed. Co-equal.
    JoinDeclineCharter,
    /// Enter the republic a completed join sealed (`join.sealed_id`). The
    /// join deliberately does not auto-enter (2026-08-08): the wizard's last
    /// step makes the joiner back its recovery phrase up first — entering is
    /// the human's confirmation, so it is a tool on both surfaces (the
    /// joiner twin of [`Command::CreateFinish`]).
    JoinFinish,
    /// A member explicitly declined the proposed charter (engine-internal;
    /// raised by the founder's ritual recv loop). The founder marks the seat and
    /// logs it. Never an MCP tool.
    NetJoinDeclined {
        /// Which seat (0-based invite index) declined.
        seat: u32,
        /// On Nostr: the MLS-authenticated author of the decline. A decline
        /// carries NO signature, so this is its ONLY authentication —
        /// without it any group member could abort the founding and frame
        /// another seat for it. Empty on the loopback path.
        #[serde(default)]
        from: String,
        /// Ritual incarnation (stale ritual commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The off-actor share hash finished: metadata + real sha256 of a file
    /// being shared — the actor posts the share message and remembers the
    /// source path (engine-internal; raised by the share-hash task). Never
    /// an MCP tool.
    NetFileShared {
        /// File name (no path).
        name: String,
        /// Size in bytes.
        size: u64,
        /// Display type, e.g. `"PDF"`.
        kind: String,
        /// The file's own mtime, unix seconds.
        modified: u64,
        /// sha256 over the bytes, lowercase hex.
        checksum: String,
        /// The local source path (stays node-local: prefs, never wire/log).
        path: String,
        /// The channel view the share files under.
        channel: ChannelRef,
        /// The id the share was promised at `share_file` (nil = mint one).
        #[serde(default)]
        id: MessageId,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
        /// Series-v2 material ([`FileMeta::key_b64`]).
        #[serde(default)]
        key_b64: String,
        /// [`FileMeta::pieces`].
        #[serde(default)]
        pieces: u32,
        /// [`FileMeta::root`].
        #[serde(default)]
        root: String,
    },
    /// The off-actor share hash failed (unreadable file) — surface the
    /// honest error (engine-internal). Never an MCP tool.
    NetFileShareFailed {
        /// The file name that failed.
        name: String,
        /// The honest reason.
        reason: String,
        /// Where it was to be shared.
        #[serde(default)]
        channel: ChannelRef,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The fetch task minted its reply queue and MLS-encrypted its request:
    /// the actor records the `FileRequested { ct }` event so the outbox
    /// carries it to the sharer (engine-internal). Never an MCP tool.
    NetFileRequestReady {
        /// The share message's stable id.
        id: MessageId,
        /// Hex of the MLS-encrypted `FetchRequest`.
        ct: String,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Download progress (engine-internal; raised by the fetch task,
    /// throttled). Never an MCP tool.
    NetFileProgress {
        /// The share message's stable id.
        id: MessageId,
        /// Bytes received so far.
        transferred: u64,
        /// Total bytes expected.
        total: u64,
        /// Verified data pieces (0 on a plane without pieces).
        #[serde(default)]
        held: u32,
        /// The series' data piece count.
        #[serde(default)]
        of: u32,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Every piece is in; the landed file is being hashed (engine-internal).
    /// Never an MCP tool.
    NetFileVerifying {
        /// The share message's stable id.
        id: MessageId,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A download completed and verified (engine-internal). Never an MCP tool.
    NetFileDone {
        /// The share message's stable id.
        id: MessageId,
        /// The final local path the file landed at.
        path: String,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A download failed (engine-internal; the honest reason). Never an
    /// MCP tool.
    NetFileFailed {
        /// The share message's stable id.
        id: MessageId,
        /// The honest reason.
        reason: String,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The sharer's lazy chunk-series publish finished (engine-internal;
    /// the off-actor publish task reports back, the actor records the
    /// `FileServed` announcement). Never an MCP tool.
    NetFileSeriesPublished {
        /// The share message's stable id.
        id: MessageId,
        /// The series' publish stamp (0 = the publish FAILED — the sharer
        /// clears its in-flight mark and the requester's fetch stays on
        /// its honest miss).
        at: u64,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// An authenticated `PieceWanted` control frame landed (engine-internal:
    /// the transport speaks to the engine). A member asks the holders of a
    /// v2 series for the pieces in `ranges`. Never an MCP tool.
    NetPieceWanted {
        /// The MLS-authenticated requester.
        from: MemberId,
        /// The share message's stable id.
        id: MessageId,
        /// Inclusive piece index ranges.
        ranges: Vec<(u32, u32)>,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// An authenticated gap want landed (engine-internal, delivery
    /// guarantee §10): `from` misses `seqs` of `of`'s stream. Never an MCP
    /// tool.
    NetGapWanted {
        /// The MLS-authenticated asker.
        from: MemberId,
        /// Whose seqs; only that member answers.
        of: MemberId,
        /// The missing seqs.
        seqs: Vec<u64>,
        /// `(after, upto]`: list `of`'s own seqs in this span.
        #[serde(default)]
        range: Option<(u64, u64)>,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// An authenticated gap answer landed (engine-internal, §10): `from`
    /// re-published `resent` for `to` and owes it none of `gone`. Never an
    /// MCP tool.
    NetGapAnswered {
        /// The MLS-authenticated sender.
        from: MemberId,
        /// The asker.
        to: MemberId,
        /// Re-published just before the answer.
        resent: Vec<u64>,
        /// Never coming.
        gone: Vec<u64>,
        /// A range answer: `(after, through, own seqs)`, complete.
        #[serde(default)]
        listing: Option<(u64, u64, Vec<u64>)>,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The running piece fetch asks the actor to send a `PieceWanted` for
    /// the pieces still missing (engine-internal; the off-actor fetch job
    /// speaks to the actor, which holds the group runtime). Never an MCP
    /// tool.
    NetPieceWantSend {
        /// The share message's stable id.
        id: MessageId,
        /// Inclusive piece index ranges.
        ranges: Vec<(u32, u32)>,
        /// Workspace-net incarnation (a stale job's ask is dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A member's authenticated mirror declaration landed (engine-internal:
    /// the transport speaks). Never an MCP tool.
    NetMirrorDecl {
        /// The MLS-authenticated declarer.
        from: MemberId,
        /// Consent.
        on: bool,
        /// Budget, bytes.
        quota: u64,
        /// Revision; last wins.
        rev: u64,
        /// The capabilities the declarer's build announces.
        #[serde(default)]
        caps: Vec<String>,
        /// The declarer's clock at sending; 0 from an older build.
        #[serde(default)]
        at: u64,
        /// The declarer's build; empty from a build older than v0.1.2.
        #[serde(default)]
        build: String,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A member's authenticated hold status landed (engine-internal).
    /// Never an MCP tool.
    NetMirrorStatus {
        /// The MLS-authenticated holder.
        from: MemberId,
        /// What it holds (this page of it).
        holds: Vec<MirrorHold>,
        /// Page 0: the shares it publishes right now.
        #[serde(default)]
        serving: Vec<(MessageId, ServeView)>,
        /// The send this page belongs to; pages of one generation replace
        /// the stored status together.
        #[serde(default)]
        gen: u64,
        /// This page's index within the generation.
        #[serde(default)]
        page: u16,
        /// The generation's page count.
        #[serde(default = "one_page")]
        pages: u16,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A member asks who holds what (engine-internal). Never an MCP tool.
    NetMirrorWho {
        /// The MLS-authenticated asker.
        from: MemberId,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The mirror worker's fetch verified more pieces (engine-internal).
    /// Never an MCP tool.
    NetMirrorProgress {
        /// The share message's stable id.
        id: MessageId,
        /// Verified data pieces.
        held: u32,
        /// Plaintext bytes held.
        bytes: u64,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The mirror worker's fetch ended (engine-internal). Never an MCP tool.
    NetMirrorDone {
        /// The share message's stable id.
        id: MessageId,
        /// The series is complete and stored; `false` = the honest reason.
        ok: bool,
        /// Why it failed ("" on success).
        reason: String,
        /// What the folder holds for it on success (sealed bytes).
        #[serde(default)]
        bytes: u64,
        /// Workspace-net incarnation (stale task results are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The founder **accepted** the join request (engine-internal; surfaced by
    /// the off-actor join task on the founder's advisory `JoinAccepted` ack). The
    /// joiner's wizard confirms the join landed while it waits for the
    /// deliberation. Never an MCP tool.
    NetJoinAccepted {
        /// Join incarnation (a cancelled/restarted join drops stale results).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The join reached the ratification step: the founder proposed this final
    /// name + agenda for the joiner to review before signing (engine-internal;
    /// surfaced by the off-actor join task). Never an MCP tool.
    NetJoinCharterProposed {
        /// The proposed final DAO name.
        name: String,
        /// The proposed free-text charter/agenda.
        agenda: String,
        /// The proposed feature selection (`None` from a pre-v5 founder).
        #[serde(default)]
        features: Option<Vec<String>>,
        /// Join incarnation (a cancelled/restarted join drops stale results).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// A member's post-founding **mesh announcement** reached the founder over
    /// the founding star (engine-internal; raised by the founder's ritual recv
    /// loop). The founder forwards the MLS ciphertext into its running mesh
    /// bootstrap (and relays it to the other members). Never an MCP tool.
    NetMeshAnnounced {
        /// Which seat (0-based invite index) announced.
        seat: u32,
        /// Hex of the member's MLS-encrypted `molt_net::mesh::MeshAnnounce`.
        ct: String,
        /// Ritual incarnation (stale ritual commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// The founder's post-founding **mesh bootstrap completed** (engine-internal;
    /// raised by the off-actor bootstrap task). Carries the assembled direct-mesh
    /// handovers and the founder's post-bootstrap MLS snapshot, which the actor
    /// persists into the founded workspace's transport state. Never an MCP tool.
    NetMeshReady {
        /// The founder's assembled full-mesh peer handovers.
        mesh: Vec<MeshLink>,
        /// The founder's MLS group snapshot taken **after** the bootstrap
        /// (its ratchet advanced through the announcements).
        mls_snapshot: Vec<u8>,
        /// Ritual incarnation (a superseded founding drops stale results).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// Abandon the join (idle again) and return to the choice screen.
    JoinCancel,
    /// **Acknowledge the transient session notice** — the operator has seen
    /// it, so it stops being state. Without this a one-shot notice (a minted
    /// recovery link above all) lingers in the session for good and re-opens
    /// its dialog on every fresh window. A human "I have read this", so it is
    /// a tool on both surfaces.
    ClearNotice,
    /// **Poke a member** — a directed, ephemeral nudge with no governance
    /// meaning: the target's node (if it enabled poking) shows who poked,
    /// plays its configured sound and runs its wake command. A human
    /// decision, so it is a tool on both surfaces.
    Poke {
        /// The roster member to poke (not this seat itself).
        member: MemberId,
    },
    /// This seat's mirror consent and budget for the open republic
    /// (`docs_archive/files/mirroring.md` §3.5): declared to the members at once.
    /// A human decision on both surfaces.
    SetMirror {
        /// Mirror persistent files.
        on: bool,
        /// Total mirror budget for this republic, bytes.
        quota_bytes: u64,
    },
    /// Where this seat keeps the mirrored pieces of the open republic
    /// (`prefs.mirror_dir`; "" = the default folder). Any-path on the
    /// host, and a tool on both surfaces (ADR-0007).
    SetMirrorDir {
        /// The folder, `~` allowed; "" restores the default.
        path: String,
    },
    /// INTERNAL (A6): a peer told this node that a vote it cast was dropped
    /// for the wrong height. Surfaced as a notice - the seat has to learn
    /// that its voice did not count.
    NetVoteRefused {
        /// The proposal the refused vote was cast on.
        proposal: ProposalId,
        /// The peer that dropped it.
        by: MemberId,
        /// That peer's head.
        head: u64,
    },
    /// An authenticated poke arrived over the transport (engine-internal —
    /// the transport speaks to the engine; an MCP agent must not be able to
    /// forge a nudge from another member). `from` is the MLS-authenticated
    /// sender, `to` the member the frame names.
    NetPoked {
        /// The authenticated poker.
        from: MemberId,
        /// The member the poke is addressed at.
        to: MemberId,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// An authenticated claim sheet of `from` names `seq` as its newest
    /// own chain frame (D2 Q1-B; engine-internal - an MCP agent must not
    /// silence another seat's chain frames with it).
    NetPeerChainSeq {
        /// The authenticated sheet writer.
        from: MemberId,
        /// Its newest own chain frame's seq (never 0).
        seq: u64,
        /// Transport incarnation (stale commands are dropped).
        #[serde(default)]
        generation: Option<u64>,
    },
    /// What this seat can act on now (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.6
    /// `read_actions`): derived on demand, never stored.
    ReadActions,
    /// Run the wake command once with `MOLT_WAKE_REASON=test` (§6.2), past
    /// `wake_on` and the interval; behind a running wake it waits. The
    /// outcome lands in `session.wake_test`. The command is checked as
    /// this node's user before it runs (`session.wake_test_check`).
    TestWake {
        /// The command to test; absent = the stored one.
        #[serde(default)]
        command: Option<String>,
    },
    /// Set (or clear) this node's **wake command** — the local shell hook a
    /// poke or pending vote runs. The GUI's direct door; over MCP the key
    /// rides the settings surface (`poke_wake_command`, ADR-0007), so this
    /// variant stays INTERNAL only because it is a second door, not
    /// because the value is off limits.
    SetWakeCommand {
        /// The command line, run via `sh -c`. Empty clears it.
        command: String,
    },
    /// Set the node's HOST POSTURE in one call — who can reach this node,
    /// whether its traffic is anonymized, where it keeps and exchanges
    /// files, and the three secrets. A tool on both surfaces (ADR-0007:
    /// the agent operates the machine); `PatchSettings` reaches the same
    /// keys one at a time. The secrets are `Option`: `None` keeps the
    /// stored value, which is how `SaveSettings` (whose payload never
    /// carries them) leaves them alone.
    SetNodePosture {
        /// The posture to store.
        posture: NodePosture,
    },
}

/// The host-posture settings ([`Command::SetNodePosture`]). `None` for a
/// secret keeps the stored value.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NodePosture {
    /// Run without a window.
    pub headless: bool,
    /// Where workspaces live.
    pub workspace_dir: String,
    /// The download / exchange directory.
    pub download_dir: String,
    /// The MCP TCP port.
    pub mcp_port: u16,
    /// The MCP client allowlist.
    pub mcp_allow: String,
    /// `"tor" | "none"`.
    pub anonymity: String,
    /// `"local" | "embedded" | "whonix"`.
    pub tor_mode: String,
    /// The local Tor SOCKS port.
    pub tor_port: u16,
    /// The MCP token; `None` keeps the stored one.
    #[serde(default)]
    pub mcp_token: Option<String>,
    /// The read-only MCP token; `None` keeps the stored one, `Some("")`
    /// revokes it.
    #[serde(default)]
    pub mcp_read_token: Option<String>,
    /// The checker's MCP token; as the read-only one.
    #[serde(default)]
    pub mcp_check_token: Option<String>,
    /// The S3 secret; `None` keeps the stored one.
    #[serde(default)]
    pub s3_secret_key: Option<String>,
}

impl NodePosture {
    /// The posture `settings` describe, both secrets included (what the
    /// GUI's settings draft sends).
    #[must_use]
    pub fn of(settings: &SessionSettings) -> NodePosture {
        NodePosture {
            headless: settings.headless,
            workspace_dir: settings.workspace_dir.clone(),
            download_dir: settings.download_dir.clone(),
            mcp_port: settings.mcp_port,
            mcp_allow: settings.mcp_allow.clone(),
            anonymity: settings.anonymity.clone(),
            tor_mode: settings.tor_mode.clone(),
            tor_port: settings.tor_port,
            mcp_token: Some(settings.mcp_token.clone()),
            mcp_read_token: Some(settings.mcp_read_token.clone()),
            mcp_check_token: Some(settings.mcp_check_token.clone()),
            s3_secret_key: Some(settings.s3_secret_key.clone()),
        }
    }
}

/// The verbs the window performs for [`Command::UiAction`]; anything else
/// is refused by the engine instead of landing as a silent no-op that
/// still bumps the snapshot generation (review F2).
pub const UI_ACTION_VERBS: [&str; 5] = [
    "select_view",
    "select_channel",
    "open_workspace",
    "close_workspace",
    "chat_send",
];

/// The HOST-POSTURE settings keys: [`Command::SetNodePosture`] sets them
/// in one call, `PatchSettings` and `SaveSettings` reach them like any
/// other key (ADR-0007). The four secrets among them are write-only.
pub const NODE_POSTURE_KEYS: [&str; 14] = [
    "headless",
    "workspace_dir",
    "download_dir",
    "mcp_port",
    "mcp_allow",
    "mcp_token",
    "mcp_read_token",
    "mcp_check_token",
    "anonymity",
    "tor_mode",
    "tor_port",
    "poke_wake_command",
    "wake_min_interval_secs",
    "wake_on",
];

impl Command {
    /// The snake_case names of every command variant — the co-equality
    /// audit in `molt-mcp` checks the tool catalogue against this list.
    pub fn variant_names() -> &'static [&'static str] {
        <Command as strum::VariantNames>::VARIANTS
    }

    /// Every card of a test-sized republic: one page at the engine's cap
    /// (500), no texts - the old `ListProposals` shape. A republic past the
    /// cap pages with `next_cursor`.
    pub const LIST_ALL_PROPOSALS: Command = Command::ListProposals {
        filter: ProposalFilter::All,
        limit: 500,
        cursor: None,
        with_texts: false,
        surface: None,
    };
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// The synchronous answer to a [`Command`]. Streaming changes arrive separately
/// as [`Event`]s on the broadcast channel.
/// What the WINDOW claims to show (`docs_archive/ui/gui_over_mcp.md`): published
/// by the GUI at the end of every live-mirror pass — so what it publishes
/// is what it rendered — and read back over MCP so an agent can test the
/// window the way it already tests the engine. Counts and a few strings,
/// deliberately: the question is "does the pane hold what the engine
/// holds", never a widget tree. Additive-only (serde defaults).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiSnapshot {
    /// The screen the window is on (`choice`/`main`/`create`/…).
    #[serde(default)]
    pub screen: String,
    /// Selected surface key.
    #[serde(default)]
    pub surface: String,
    /// Selected sub-view key.
    #[serde(default)]
    pub view: String,
    /// The chat pane's selected channel (storage key form).
    #[serde(default)]
    pub channel: String,
    /// Chat rows the pane's model holds.
    #[serde(default)]
    pub chat_rows: u32,
    /// The last few rendered chat bodies (newest last).
    #[serde(default)]
    pub chat_last: Vec<String>,
    /// Their message ids ("" = a line of the window's own), for the engine:
    /// a line that quotes an unchecked client goes to no agent.
    #[serde(skip)]
    pub chat_last_ids: Vec<String>,
    /// How many of `chat_last` were left empty for that.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub chat_withheld: u32,
    /// The compose row is visible.
    #[serde(default)]
    pub compose_visible: bool,
    /// The chat log is scrolled into view (the empty-chat class was
    /// invisible without exactly this fact — a 0-height re-pin scrolled
    /// the whole log out of sight while every model test passed).
    #[serde(default)]
    pub chat_in_view: bool,
    /// Nav rows the window offers, as `surface` keys in order.
    #[serde(default)]
    pub nav: Vec<String>,
    /// The nav's discussions in order, a collapsed group's members
    /// included: `patch:3`, or `patch:3 group=memory open|collapsed`.
    #[serde(default)]
    pub discussions: Vec<String>,
    /// The Status seat table, one line per row:
    /// `ana build=0.1.2 chain=5·aaaaaa [fork] [note=...]`.
    #[serde(default)]
    pub seats: Vec<String>,
    /// Open decisions the window shows.
    #[serde(default)]
    pub pending_count: u32,
    /// Which wizard step/phase is active ("" outside a wizard).
    #[serde(default)]
    pub wizard: String,
    /// The topmost toast, if any.
    #[serde(default)]
    pub toast: String,
    /// It is one of the window's fixed texts: it names no file and no vote.
    #[serde(default)]
    pub toast_plain: bool,
    /// Vault rows the pane's models hold (deposits + grants).
    #[serde(default)]
    pub vault_rows: u32,
    /// Partners and drafts the Diplomacy pane lists.
    #[serde(default)]
    pub diplomacy_contacts: u32,
    /// Messages on the Diplomacy pane's page.
    #[serde(default)]
    pub diplomacy_messages: u32,
    /// Requests and messages on the Consulate pane's page.
    #[serde(default)]
    pub consulate_rows: u32,
    /// API keys the Consulate pane lists.
    #[serde(default)]
    pub consulate_keys: u32,
    /// The GUI's own monotonically increasing publish counter — lets an
    /// agent await "the click landed" (`ui_action` bumps it on perform).
    #[serde(default)]
    pub generation: u64,
}

/// One requested GUI interaction (`docs_archive/ui/gui_over_mcp.md`): a domain
/// VERB naming an affordance a human can reach (never a widget
/// coordinate), performed by the window's live mirror. `args` shape is
/// per-verb; unknown verbs are performed as no-ops and reported via the
/// next snapshot's generation (the request is a REQUEST — the GUI
/// performs it, MCP never writes into another surface's state).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiAction {
    /// The verb, one of [`UI_ACTION_VERBS`].
    #[serde(default)]
    pub verb: String,
    /// Per-verb parameters (JSON object).
    #[serde(default)]
    pub args: serde_json::Value,
}

/// What a [`Command`] answers with. One enum, so every frontend renders
/// the same reply surface.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    /// The command was accepted with no further data.
    Ack,
    /// A message was posted (`chat_send`), or a share accepted for hashing
    /// (`share_file`): the message id every later verb takes. For a share
    /// the message appears under this id once the hash completes.
    Sent {
        /// The message id.
        id: MessageId,
    },
    /// The address book ([`Command::DiplomacyContacts`]).
    DiplomacyContacts(Box<diplomacy::ContactsView>),
    /// An invitation link; whoever holds it can write to its mailbox.
    DiplomacyLink {
        /// The link.
        link: ext_store::MemberSecret,
    },
    /// A link was taken in.
    DiplomacyDraft(Box<diplomacy::DraftView>),
    /// Messages ([`Command::DiplomacyList`]).
    DiplomacyList(Box<diplomacy::MessagesView>),
    /// One of them ([`Command::DiplomacyRead`]).
    DiplomacyMessage(Box<diplomacy::MessageView>),
    /// The Consulate's keys ([`Command::ConsulateKeys`]).
    ConsulateKeys(Box<consulate::KeysView>),
    /// Requests and messages ([`Command::ConsulateList`]).
    ConsulateList(Box<consulate::view::ListView>),
    /// One of them ([`Command::ConsulateRead`]).
    ConsulateItem(Box<consulate::view::ItemView>),
    /// The bots and invitations ([`Command::ConsulateBots`]).
    ConsulateBots(Box<consulate::desk::BotsView>),
    /// Their customers ([`Command::ConsulateCustomers`]).
    ConsulateCustomers(Box<consulate::desk::CustomersView>),
    /// One of them ([`Command::ConsulateCustomer`]).
    ConsulateCustomer(Box<consulate::desk::CustomerView>),
    /// An invitation's code, erased here before this answer left.
    ConsulateInvite {
        /// The bot it is for.
        bot: String,
        /// The code the customer sends to the bot.
        secret: consulate::KeyText,
    },
    /// A text to check, nothing more once none is left
    /// ([`Command::CheckNext`]).
    CheckItem {
        /// The text.
        #[serde(default, flatten, skip_serializing_if = "Option::is_none")]
        item: Option<Box<check::CheckItem>>,
    },
    /// What a client's call gave ([`Command::ConsulateExternal`]).
    ConsulateExternal {
        /// Its body, or why it failed.
        result: Box<Result<consulate::client::ExternalAnswer, consulate::client::ExternalError>>,
    },
    /// An API key's secret, erased here before this answer left.
    ConsulateKey {
        /// The key id.
        key: String,
        /// The key as the client sends it.
        secret: consulate::KeyText,
    },
    /// A granted deposit, decrypted for its reader. Never stored.
    VaultText {
        /// The version read.
        secret_id: String,
        /// Its name.
        name: String,
        /// Its kind.
        kind: String,
        /// The plaintext.
        text: vault::SecretText,
    },
    /// A read still waiting for answers.
    VaultPending {
        /// The version asked for.
        secret_id: String,
        /// Valid shares held.
        have: u8,
        /// Shares needed.
        need: u8,
    },
    /// `ReleaseEffects`: how many waiting effects fired.
    Released {
        /// Effects fired.
        count: usize,
    },
    /// A proposal was created.
    Proposed {
        /// The new proposal's id.
        id: ProposalId,
        /// What the proposal is fine to carry but worth seeing before a
        /// vote - a wiki patch leaving a document with an unreadable
        /// header, say. Never a refusal: the fold does not read headers.
        #[serde(default)]
        warnings: Vec<String>,
        /// The proposal's own discussion channel - where review remarks
        /// belong (B10, `docs_archive/reviews/mcp_agent_friction_fixes.md`).
        #[serde(default)]
        channel: ChannelRef,
        /// The in-links a `rename` carried with it (E2): pages the patch
        /// rewrites BEYOND the ones the caller named. Not a warning - the
        /// caller asked for the rename - but the vote carries them, so the
        /// reply says which.
        #[serde(default)]
        repaired: Vec<WikiRepairedLinks>,
        /// The ids the engine minted for a `task_ops` package's adds, in
        /// act order (`docs_archive/robo_scrum/board_graph.md` §3.1).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        minted: Vec<String>,
    },
    /// This node's vote landed (approve or decline): the record as it
    /// stands afterwards, so a voter sees what its voice did without a
    /// second read. A vote on an already-applied proposal answers the same
    /// shape - a late approval changes nothing and is not an error.
    Vote {
        /// The proposal.
        id: ProposalId,
        /// Its state after the vote.
        state: ProposalState,
        /// Approvals collected here (the proposer's own included).
        approvals: usize,
        /// Approvals needed (m).
        threshold: usize,
        /// The proposal's discussion channel.
        channel: ChannelRef,
        /// Seconds this node's ready seal still waits out its pacing
        /// round; `None` = nothing held (C1, G14).
        #[serde(default)]
        held_for_secs: Option<u64>,
        /// This node's chain height after the vote (0 without a chain).
        /// `approvals` counts the signatures held HERE; a peer may already
        /// have sealed the block (C2, G12), and the head is where that
        /// shows first.
        #[serde(default)]
        head: u64,
        /// Why this seat's signature waits, the decision itself recorded
        /// (`held - chain diverged`); `None` = signed or nothing to sign.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held: Option<String>,
    },
    /// A `wiki_edit` dry run: the patch it WOULD propose, nothing proposed.
    WikiPreview {
        /// The git-format patch against the current base.
        patch: String,
        /// The count string a vote card shows (`+2 -1 →1 ~34`).
        summary: String,
        /// Header warnings the patch would leave behind.
        warnings: Vec<String>,
        /// The in-links a `rename` would carry with it (E2).
        #[serde(default)]
        repaired: Vec<WikiRepairedLinks>,
    },
    /// A surface snapshot.
    State(SurfaceSnapshot),
    /// One page of proposals ([`Command::ListProposals`]), or the one card
    /// of [`Command::ReadProposal`].
    Proposals {
        /// The page.
        proposals: Vec<ProposalView>,
        /// How many cards the filter matched in total.
        #[serde(default)]
        total: u64,
        /// Pass back as `cursor`; `None` = the last page.
        #[serde(default)]
        next_cursor: Option<u64>,
    },
    /// A status summary.
    Status(StatusView),
    /// The open workspace's stored local wiki draft ("" = none).
    WikiDraft {
        /// The serialized draft blob, exactly as saved.
        draft: String,
    },
    /// The open workspace's stored board draft ("" = none).
    BoardDraft {
        /// The serialized draft, exactly as saved.
        draft: String,
        /// The workspace it belongs to.
        #[serde(default)]
        workspace: String,
    },
    /// [`Command::BoardPreview`]: the boards after the longest prefix of
    /// the package that applies now - all of it unless it would be void.
    BoardPreview {
        /// The boards after it.
        view: board_view::BoardView,
        /// `would be void: <reason>` while it would.
        advisories: Vec<String>,
        /// Why this seat would refuse to propose it though it applies
        /// (the clock gate, the transport size).
        #[serde(default)]
        refusals: Vec<String>,
        /// What each element offers as the draft's next act.
        #[serde(default)]
        offers: board_fold::Offers,
    },
    /// A task's chat channel ([`Command::BoardTaskChat`]) or a request's
    /// ([`Command::ConsulateThread`]); `count` 0
    /// while no thread of it is visible.
    TaskChat {
        /// The channel, as the chat read enumerates it.
        channel: ChannelInfo,
    },
    /// One page of the wiki's document list ([`Command::WikiList`]).
    WikiList {
        /// The page, path-sorted.
        docs: Vec<WikiDocMeta>,
        /// Pass back as `cursor` for the next page; `None` = last page.
        next_cursor: Option<String>,
        /// How many documents match the prefix in total.
        total: u64,
        /// The base revision this page was read at.
        wiki_rev: u64,
    },
    /// One document's links ([`Command::WikiLinks`]).
    WikiLinks {
        /// The page of edges.
        edges: Vec<WikiEdge>,
        /// Pass back as `cursor`; `None` = last page.
        next_cursor: Option<u32>,
        /// The base revision the GRAPH reflects.
        index_rev: u64,
        /// The base revision of the fold itself.
        wiki_rev: u64,
    },
    /// The header keys in use ([`Command::WikiProps`]), alphabetical.
    WikiProps {
        /// One entry per key.
        keys: Vec<WikiPropKey>,
        /// The base revision the inventory reflects.
        index_rev: u64,
    },
    /// [`Command::WikiModels`].
    WikiModels {
        /// The pinned list.
        models: Vec<WikiModelInfo>,
        /// The chosen folder's state.
        current: WikiModelState,
    },
    /// Search hits ([`Command::WikiSearch`]), best first.
    WikiSearch {
        /// The page of hits.
        hits: Vec<WikiHit>,
        /// Pass back as `cursor`; `None` = last page.
        next_cursor: Option<u32>,
        /// The base revision the INDEX reflects.
        index_rev: u64,
        /// The base revision of the fold itself.
        wiki_rev: u64,
        /// The index is still being built: `hits` is empty because
        /// nothing could be read, not because nothing matched (R7).
        #[serde(default)]
        index_building: bool,
        /// With options: the opaque next page, refused once the index moved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_cursor: Option<String>,
    },
    /// Document sections ([`Command::WikiRead`], [`Command::WikiReadMany`]).
    WikiSections {
        /// In the order asked.
        sections: Vec<WikiSectionText>,
        /// The base revision they were read at.
        wiki_rev: u64,
    },
    /// The MCP log ([`Command::ReadMcpLog`]).
    McpLog {
        /// Newest first.
        entries: Vec<McpLogEntry>,
        /// Lines at or before `since_seq` whose bodies were dropped since.
        #[serde(default)]
        dropped: Vec<u64>,
        /// The oldest line each group still keeps (0 = none); older ones are gone.
        #[serde(default)]
        oldest_read: u64,
        /// [`Self::McpLog::oldest_read`] for the seat group.
        #[serde(default)]
        oldest_seat: u64,
        /// The oldest line the checker's group keeps (0 = none).
        #[serde(default)]
        oldest_checker: u64,
    },
    /// The documents near one ([`Command::WikiNeighbors`]).
    WikiNeighbors {
        /// Nearest first.
        docs: Vec<WikiNeighbor>,
        /// The walk stopped at the cap, so there may be more.
        #[serde(default)]
        capped: bool,
        /// The base revision the GRAPH reflects.
        index_rev: u64,
        /// The base revision of the fold itself.
        wiki_rev: u64,
        /// The index is still being built: `docs` is empty because
        /// nothing could be walked, not because the page is isolated (R7).
        #[serde(default)]
        index_building: bool,
    },
    /// What changed since a revision ([`Command::WikiChanges`]).
    WikiChanges {
        /// One entry per touched path, oldest change first.
        changes: Vec<WikiChange>,
        /// Pass back as `cursor`; `None` = last page.
        next_cursor: Option<u32>,
        /// How many paths the window touched in total.
        total: u64,
        /// The base revision this answer was read at.
        wiki_rev: u64,
        /// The folded base the revisions count from; absent until this
        /// republic has cut. A cut RE-BASES the counter, so a `since_rev`
        /// taken under a different base is not comparable to this one.
        #[serde(default)]
        base: Option<String>,
        /// The answer does not reach as far back as asked: below a folded
        /// base there is one tree and no change list, and a `since_rev`
        /// above `wiki_rev` was minted under another base.
        truncated: bool,
    },
    /// The wiki's hygiene ([`Command::WikiHealth`]). Each list is capped
    /// by the request's `limit` and carries its own total.
    WikiHealth {
        /// Names some document references and no document carries.
        dangling: Vec<WikiDangling>,
        /// How many such names there are.
        dangling_total: u64,
        /// Documents no link points at, path-sorted.
        orphans: Vec<String>,
        /// How many orphans there are.
        orphans_total: u64,
        /// Groups of keys that fold to one key under lowercasing and
        /// dropping `-`, `_` and spaces.
        key_drift: Vec<Vec<String>>,
        /// How many such groups there are.
        key_drift_total: u64,
        /// The page references to shared files that rot.
        #[serde(default)]
        files: WikiFileHealth,
        /// Per `type` value the header keys its pages carry (E3): the
        /// group that shows a WRONG key (seven `person` pages on `year`
        /// while forty carry `notable_year`), which no spelling check
        /// can see. Types by page count, keys by page count.
        #[serde(default)]
        props_by_type: Vec<WikiTypeProps>,
        /// How many types there are.
        #[serde(default)]
        props_by_type_total: u64,
        /// Edges whose (subject type, object type) pair is rare for their
        /// predicate (E3) - the reversed-relation signal. HEURISTIC: a
        /// rare pair is not a wrong one.
        #[serde(default)]
        direction_outliers: Vec<WikiDirectionOutlier>,
        /// How many such groups there are.
        #[serde(default)]
        direction_outliers_total: u64,
        /// The wiki against its declared schema, `ontology.yaml`.
        #[serde(default)]
        schema: WikiSchemaHealth,
        /// The base revision the GRAPH reflects.
        index_rev: u64,
        /// The base revision of the fold itself.
        wiki_rev: u64,
        /// The chain height this answer was measured at (R10) - a hygiene
        /// value is LOCAL truth, and two seats at different heights
        /// honestly disagree. Additive.
        #[serde(default)]
        head: u64,
        /// The folded base behind it, `None` until this republic has cut.
        #[serde(default)]
        base: Option<String>,
        /// The index is still being built: the lists are empty because
        /// nothing could be read, not because the wiki is clean (R7).
        #[serde(default)]
        index_building: bool,
    },
    /// What a name could mean ([`Command::WikiResolve`]).
    WikiResolve {
        /// The name that was asked about.
        name: String,
        /// What `[[name]]` binds to today, or `None` when nothing does.
        exact: Option<String>,
        /// Every document the name could mean, the bound one first.
        candidates: Vec<WikiCandidate>,
        /// The base revision the GRAPH reflects.
        index_rev: u64,
        /// The base revision of the fold itself.
        wiki_rev: u64,
    },
    /// One wiki document with its content ([`Command::WikiGet`]).
    WikiDocument {
        /// The document's path.
        path: String,
        /// Its full markdown content, front matter included.
        content: String,
        /// The base revision it was read at.
        wiki_rev: u64,
        /// The parsed front matter (an object, or null when there is none
        /// or it is outside the accepted subset).
        props: serde_json::Value,
        /// How many links leave this document - `None` while the link
        /// graph is still being built. Not `0`: a document with no links
        /// and a document whose links are not known yet are different
        /// answers, and only one of them is a fact.
        #[serde(default)]
        links_out: Option<u32>,
        /// How many links point at it; `None` like [`Self::links_out`].
        #[serde(default)]
        links_in: Option<u32>,
        /// The `upload:` file references it carries, distinct per hex, in
        /// document order.
        #[serde(default)]
        files: Vec<WikiFileRef>,
        /// The chain height this read was measured at (R10). Additive.
        #[serde(default)]
        head: u64,
        /// The folded base behind it, `None` until this republic has cut.
        #[serde(default)]
        base: Option<String>,
    },
    /// The `read_actions` list ([`Command::ReadActions`]).
    Actions {
        /// Votes, due starts, wip and startable tasks, unread pokes.
        actions: Vec<wake::WakeAction>,
    },
    /// The member table (Organization → Members). A struct variant on
    /// purpose: the internally-tagged `reply` repr cannot serialize a bare
    /// sequence (the MCP surface renders replies as JSON).
    Members {
        /// One row per roster member.
        members: Vec<MemberView>,
    },
    /// The GUI's last published snapshot (`Command::ReadUiState`).
    UiState {
        /// `None` while no window published anything.
        snapshot: Option<UiSnapshot>,
    },
    /// Every file shared into the chat (Shared Files → Uploads). Struct
    /// variant for the same reason as [`Reply::Members`].
    Uploads {
        /// One row per share, log order.
        uploads: Vec<UploadView>,
    },
    /// Who mirrors what ([`Command::ReadMirror`]).
    Mirror(Box<MirrorView>),
    /// What a wiki file reference names ([`Command::ResolveUpload`]).
    UploadResolved {
        /// The ONE share the prefix names, or `None` (unknown, or
        /// ambiguous). Set on a `temporary` match too, so a jump can
        /// show it.
        upload: Option<UploadView>,
        /// More than one distinct file carries the prefix - shown, never
        /// guessed.
        ambiguous: bool,
        /// The only match is not persistent (Q2): the page waits for the
        /// persist vote rather than embed something that expires.
        temporary: bool,
        /// Whether, and how, the bytes are on this device.
        local: LocalCopy,
    },
    /// A file's verified bytes ([`Command::ReadUploadBytes`],
    /// [`Command::ReadExternalFile`], [`Command::ReadPartnerLogo`]).
    UploadBytes {
        /// The bytes; their sha256 equals the requested checksum.
        bytes: Vec<u8>,
    },
    /// The log's newest entries, newest LAST ([`Command::ReadLog`]).
    Log {
        /// The newest log file; `""` on a node without one.
        path: String,
        /// The entries.
        lines: Vec<LogEntry>,
    },
    /// A file taken in ([`Command::ExternalFileAdd`]), as a draft names it.
    ExternalFile {
        /// The file.
        file: ext_store::ExtFile,
    },
    /// A file was written ([`Command::ExternalFileSave`]).
    ExternalFileSaved {
        /// Where, absolute.
        path: String,
        /// Its size.
        bytes: u64,
    },
    /// The archive a [`Command::SupportDump`] wrote.
    SupportDump {
        /// The archive, absolute.
        path: String,
        /// Its size.
        bytes: u64,
        /// The log files in it; empty = it holds the state only.
        logs: Vec<String>,
        /// The share's message id, when `share` was asked and it started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shared: Option<MessageId>,
        /// Why an asked share did not start ("" = it did, or none asked).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        share_error: String,
    },
    /// A stored workspace's recovery phrase ([`Command::RevealSeed`]).
    Seed {
        /// The phrase, space-separated words.
        seed: String,
    },
    /// The whole shared session state (boxed: it is by far the largest reply).
    Session(Box<SessionView>),
    /// The persistent chain as display views (the Chain-History read),
    /// newest first. Struct variant for the same reason as
    /// [`Reply::Members`]: the internally-tagged `reply` repr cannot
    /// serialize a bare sequence.
    Chain {
        /// One view per committed block — plus, on a pruned holder, the
        /// synthetic pre-cut entries from the checkpoint blob — newest first.
        blocks: Vec<ChainBlockView>,
        /// Peers on another branch (A2.1); empty when the chain is whole.
        #[serde(default)]
        diverged: Vec<ChainDivergence>,
        /// Seats whose signature is missing from the recent blocks (A5) -
        /// silence, not contradiction: a seat that stopped co-signing is
        /// still on this branch.
        #[serde(default)]
        stale_signers: Vec<StaleSigner>,
    },
    /// `branch_status`.
    Branches(Box<branch::BranchStatusView>),
    /// `chain_compare`. Heights outside the inclusive range are not held.
    ChainCompared {
        /// Lowest sampled height held with a different block identity.
        first_differs: Option<u64>,
        /// Genesis or the retained checkpoint.
        held_from: u64,
        /// This seat's head.
        held_to: u64,
    },
    /// `choose_branch`: the card, what it drops, and the digest an
    /// approval names.
    BranchProposed {
        /// The card id.
        id: ProposalId,
        /// The dropped blocks.
        dropped: Vec<branch::BranchBlockRow>,
        /// Their digest.
        digest: String,
    },
    /// `evidence_adopt`: what the fork rule decided for the offered run.
    EvidenceAdopted {
        /// `extended`, `rebased`, `tip_swapped`, `relinked`, `kept`,
        /// `chosen` or `dropped:<rule>`.
        outcome: String,
        /// The run's first new height.
        fork: u64,
    },
}

/// Lifecycle state of a proposal (a deliberately collapsed subset of the full
/// R0 lifecycle for the scaffold).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalState {
    /// Awaiting approvals.
    Proposed,
    /// Reached the threshold and was applied to the surface.
    Applied,
    /// Declined / can no longer reach the threshold.
    Rejected,
}

impl std::fmt::Display for ProposalState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ProposalState::Proposed => "proposed",
            ProposalState::Applied => "applied",
            ProposalState::Rejected => "rejected",
        })
    }
}

/// One member's stance on a pending proposal — what the pending cards'
/// voting row renders, one entry per roster member in roster order.
/// Display data, never consensus input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberVote {
    /// The member.
    pub member: MemberId,
    /// The member's stance.
    pub vote: VoteState,
    /// `open`, while this node holds that member's inbound frames: its
    /// vote may be among them (`StatusView.inbound_held`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
}

/// A member's stance on a pending proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoteState {
    /// Has not voted yet.
    Open,
    /// Approved (chain governance: a collected co-signature).
    Approved,
    /// Declined. A decline closes the proposal (it leaves the Proposed-only
    /// pending read); the snapshot's `declined` list marks the decliner's
    /// roster row with this value.
    Declined,
}

/// A read-only view of a proposal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalView {
    /// The proposal id.
    pub id: ProposalId,
    /// The surface it targets.
    pub surface: Surface,
    /// The proposed transition.
    pub payload: Value,
    /// Approvals collected so far.
    pub approvals: usize,
    /// Approvals required (the group threshold, m).
    pub threshold: usize,
    /// Current lifecycle state.
    pub state: ProposalState,
    /// Whether the READING node already approved (reader-relative: the same
    /// proposal reads differently on different nodes). Additive with a
    /// default, so an older writer's view stays deserializable.
    #[serde(default)]
    pub approved_by_me: bool,
    /// Whether the READING node already declined — with `approved_by_me`
    /// this is the frontends' "my stance is cast" signal: gray the vote
    /// buttons instead of letting a click run into the engine's refusal
    /// (one member, one stance). Additive with a default.
    #[serde(default)]
    pub declined_by_me: bool,
    /// Ist-Stand: what the targeted state is NOW (engine-derived for the
    /// Organization edit ops, e.g. the ratified charter before a
    /// `set_charter`). Display data, never consensus input; "" = unknown.
    #[serde(default)]
    pub current: String,
    /// Soll-Stand: what the change would make it (the payload's `value`).
    /// Display data; "" = the payload carries no value.
    #[serde(default)]
    pub proposed: String,
    /// Per-member stance, one entry per roster member in roster order (the
    /// pending cards' voting pills). Chain governance reports the collected
    /// signatures; the single-operator path claims only what it knows —
    /// the local member's own vote, every peer honestly open. (A legacy
    /// log whose counter once simulated peers keeps its `approvals` count,
    /// but the anonymous extras are attributed to nobody.)
    #[serde(default)]
    pub votes: Vec<MemberVote>,
    /// When the proposal was applied (unix seconds, 0 = unknown) — the
    /// "decided when" every accepted listing shows.
    #[serde(default)]
    pub applied_at: u64,
    /// When the proposal was declined (unix seconds; 0 = not declined) —
    /// what the GUI's display-retention window filters the Declined view on.
    #[serde(default)]
    pub declined_at: u64,
    /// Who declined it ("" = not declined).
    #[serde(default)]
    pub declined_by: MemberId,
    /// Who proposed it ("" = unknown — see [`ProposalRecord::by`]).
    #[serde(default)]
    pub by: MemberId,
    /// Whether the READING node proposed it — the frontends' "pull back"
    /// visibility gate (reader-relative like `approved_by_me`). Display
    /// only: a withdraw execution must re-check the authenticated sender.
    #[serde(default)]
    pub mine: bool,
    /// Whether the base moved past this wiki patch and the supersede walk
    /// retired it (see [`ProposalRecord::superseded`]) — the Denied view
    /// labels it "superseded", never "declined by".
    #[serde(default)]
    pub superseded: bool,
    /// WHY the base moved (see [`ProposalRecord::superseded_kind`]): the MCP
    /// surface serves this as `superseded: "rebase" | "conflict" | null`,
    /// because "the base moved" and "this patch is dead" are different news
    /// for a caller counting votes.
    #[serde(default)]
    pub superseded_kind: Option<SupersededKind>,
    /// Whether the proposer pulled it back (see
    /// [`ProposalRecord::withdrawn`]) — labelled "pulled back".
    #[serde(default)]
    pub withdrawn: bool,
    /// See [`ProposalRecord::pending_completion`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_completion: bool,
    /// Threshold is reached here and the seal waits out its pacing round
    /// (C1, G14) — "approvals 2 of 2, state proposed" read as a
    /// contradiction. Reader-relative like `approved_by_me`: another node
    /// holds no such seal. Additive with a default.
    #[serde(default)]
    pub sealing: bool,
    /// An applied `task_ops` package, Consulate or Diplomacy op the fold voided:
    /// the reason. The block stays applied; this is the Accepted row's marker.
    /// Display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub void: Option<String>,
    /// Advisory lines on a pending `task_ops` package against this
    /// reader's board (`board_review::advisories`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<String>,
    /// A pending `task_ops` package's acts, one line each with the values
    /// it sets (`board_review::render_acts`). Display only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rendered: Vec<String>,
    /// An open card THIS seat can never approve, and why: a files vote's
    /// `gone`, `expired`, `deleted` or `persistent`, a vault enable's
    /// `no_vault`, a Consulate or Diplomacy op's `superseded`. Reader-relative and
    /// display only - nothing closes it but a decline or a withdraw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moot: Option<String>,
    /// An open `Restored` card THIS seat holds, and why (`seat still
    /// active`, `chain diverged`, ...). Reader-relative, display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    /// THIS seat lifted its `seat still active` hold on the card
    /// (`Command::OverrideRestoreHold`). Reader-relative.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_overridden: bool,
    /// While held for `seat still active`: seconds since THIS seat last
    /// heard that seat's device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_heard_secs: Option<u64>,
    /// Held for `seat still active` under Strict Order Mode: no override
    /// is offered (the lock decides alike on every seat).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_locked: bool,
    /// An open `restore_member` card: the persisted shares only its seat
    /// holds whole (0 for every other card). Display only.
    #[serde(default, skip_serializing_if = "u32_is_zero")]
    pub sole_files: u32,
    /// An open vote on a partner DAO: how the name it proposes stands with
    /// the pre-check.
    #[serde(flatten)]
    pub precheck: check::Checked,
}

/// One chat channel as the engine enumerates it for the read contract
/// (chat-bus concept Q5): every distinct [`ChannelRef`] in the log, with
/// its message count and last activity — the sidebar's (and an agent's)
/// orientation data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelInfo {
    /// The channel.
    pub channel: ChannelRef,
    /// Messages filed under it.
    pub count: usize,
    /// Timestamp of its newest message (unix seconds; 0 when empty).
    pub last_ts: u64,
    /// For a `Patch` channel whose proposal this engine knows: the vote's
    /// lifecycle state — a terminal state means the discussion is closed
    /// (read-only). `None` for Group/Topic channels and for patch refs
    /// whose proposal is unknown here (chat-bus Q4: those stay writable).
    /// Additive (`#[serde(default)]`), so older snapshots read as `None`.
    #[serde(default)]
    pub state: Option<ProposalState>,
    /// B2: messages in this channel AFTER the seat's read cursor. A channel
    /// without a cursor counts fully unread — a cursor whose message was
    /// compacted away means the seat has not read the channel since before
    /// the retention horizon, so that is honest too. Additive.
    #[serde(default)]
    pub unread: usize,
    /// A topic thread's close state (`docs_archive/chat/chat_threads_lifecycle.md`):
    /// closed threads take no new speech. Always false off topics.
    #[serde(default)]
    pub closed: bool,
    /// Who closed it ("" while open).
    #[serde(default)]
    pub closed_by: MemberId,
    /// When the thread ends as a whole (unix seconds; 0 = never - group,
    /// patch, or no known stamp).
    #[serde(default)]
    pub expires_at: u64,
    /// The task whose chat this topic is (`docs_archive/robo_scrum/board_graph.md` §3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// A task topic's display title: the task's, else its short id. A
    /// request topic's: the short ids of request and key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// A request topic on a seat that joined later: older messages may be
    /// missing before this (unix seconds; 0 = none are).
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub complete_since: u64,
}

/// **What the GUI window is showing right now** (`docs_archive/ui/gui_over_mcp.md`).
///
/// Published by the GUI at the end of every live-mirror pass — the same
/// place it applies a bundle, so this describes what was RENDERED, not what
/// the engine holds. That difference is the whole point: three chat bugs in
/// a row were the pane disagreeing with the engine, and nothing could see
/// it.
///
/// Row counts and a few strings, deliberately. A widget tree would make
/// every test brittle against layout; what a test needs to ask is "does the
/// pane hold what the engine holds".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiState {
    /// Whether a GUI is attached at all. `false` on a headless node — and
    /// then every field below is meaningless rather than merely empty.
    #[serde(default)]
    pub attached: bool,
    /// Unix seconds of the publish, so a reader can tell a live snapshot
    /// from one left behind by a window that stopped updating.
    #[serde(default)]
    pub at: u64,
    /// The screen the window is on (`molt_core::Screen::as_str`).
    #[serde(default)]
    pub screen: String,
    /// The selected surface key and sub-view key.
    #[serde(default)]
    pub surface: String,
    /// The sub-view key.
    #[serde(default)]
    pub view: String,
    /// The chat pane, as rendered.
    #[serde(default)]
    pub chat: UiChat,
    /// Per-surface row counts the nav and panes show.
    #[serde(default)]
    pub surfaces: Vec<UiSurface>,
    /// The toast currently up ("" = none).
    #[serde(default)]
    pub toast: String,
}

/// The chat pane as the window renders it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiChat {
    /// The channel key the pane is filtered to (`group`, `topic:…`, `patch:…`).
    #[serde(default)]
    pub channel: String,
    /// How many message rows the pane holds.
    #[serde(default)]
    pub rows: usize,
    /// The last few bodies, newest last — enough to tell "the right log"
    /// from "a log".
    #[serde(default)]
    pub tail: Vec<String>,
    /// Whether the compose row is on screen (a read-only discussion hides it).
    #[serde(default)]
    pub can_write: bool,
    /// The channel rows the sidebar offers, by key.
    #[serde(default)]
    pub channels: Vec<String>,
}

/// One surface as the window renders it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSurface {
    /// The surface key.
    #[serde(default)]
    pub key: String,
    /// Rows in its applied/log pane.
    #[serde(default)]
    pub log_rows: usize,
    /// Pending decisions it shows.
    #[serde(default)]
    pub pending: usize,
    /// The sub-view keys its nav offers.
    #[serde(default)]
    pub views: Vec<String>,
}

/// A projected snapshot of one surface.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SurfaceSnapshot {
    /// Pass back to MarkChannelRead to exclude arrivals after this chat read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_mark: Option<Vec<MessageId>>,
    /// Which surface.
    pub surface: Surface,
    /// Whether it is threshold-gated.
    pub gated: bool,
    /// The ordered log of applied transitions (for chat, the messages —
    /// possibly filtered by [`Command::ReadState`]'s `channel`).
    pub applied: Vec<Value>,
    /// The parallel id track: positionally matched to `applied`, each entry
    /// names the proposal that produced it. `None` = origin unknown (chat
    /// rows, entries restored from a pre-id dump). The payloads in `applied`
    /// stay untouched — readers that compare payloads keep working; this
    /// track only ADDS the back-link a frontend needs to reopen the vote's
    /// discussion (its `patch:<id>` channel). Additive with a default, so an
    /// older writer's snapshot stays deserializable. Empty on chat (no
    /// proposal origin at all) and then absent on the wire.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_ids: Vec<Option<u64>>,
    /// Proposals still pending against this surface.
    pub pending: Vec<ProposalView>,
    /// Number of declined (denied) proposals against this surface.
    #[serde(default)]
    pub denied: usize,
    /// The declined proposals themselves, newest decline first (the
    /// Organization → Declined view). Additive with a default, so an older
    /// writer's snapshot stays deserializable.
    #[serde(default)]
    pub declined: Vec<ProposalView>,
    /// The APPLIED proposals (highest id first): the Accepted table's row
    /// data — each view carries the voters a sealed block proves, which the
    /// raw `applied` payloads cannot. Join to the log via `applied_ids`.
    /// Additive with a default, so an older writer's snapshot stays
    /// deserializable.
    #[serde(default)]
    pub accepted: Vec<ProposalView>,
    /// Chat only: every channel in the log (always the full list, even on
    /// a filtered read; `Group` is always present). Empty on other surfaces.
    #[serde(default)]
    pub channels: Vec<ChannelInfo>,
    /// Chat only: the archive half of the retention window currently holds
    /// at least one visible message. Engine-computed with the same view
    /// predicate an `"archive"` read filters by, on EVERY chat read (so a
    /// frontend needs no extra archive read to offer/hide that view).
    /// Additive with a default, so an older writer's snapshot stays
    /// deserializable. `false` on other surfaces.
    #[serde(default)]
    pub has_archive: bool,
    /// Memory only: how many documents the folded base holds. The TREE
    /// itself left this snapshot on 2026-09-05
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.10): shipping every
    /// page's content with every read is the copy that does not scale,
    /// and `wiki_list` + `wiki_get` serve the same projection paged. Both
    /// surfaces read it the same way, so co-equality is unchanged - what
    /// changed is that neither has to hold the whole wiki to look at one
    /// page of it.
    #[serde(default)]
    pub wiki_docs: u64,
    /// Memory only: the base REVISION (count of patches that actually
    /// applied) — the display-only staleness currency a pending card's
    /// `base_rev` compares against. Additive with a default.
    #[serde(default)]
    pub wiki_rev: u64,
    /// Memory only, K6: the folded base this holder is still fetching
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.9.6). `Some` means the
    /// wiki answers NOTHING yet - the surface shows the progress instead
    /// of an empty tree, because an empty tree would read as "the republic
    /// deleted its knowledge base".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wiki_base_pending: Option<WikiBaseProgress>,
    /// Vault only: the vault's read model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<vault::VaultView>,
    /// Wallet only: the purse's read model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallet: Option<Box<wallet::WalletView>>,
    /// Quests only: the serialized [`board_view::BoardView`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<Value>,
}

/// How much of the committed shared-memory base is here (K6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiBaseProgress {
    /// Bytes held so far.
    pub have: u64,
    /// Bytes the chain's commitment names.
    pub size: u64,
}

/// One document's METADATA in a paged wiki listing ([`Reply::WikiList`]).
/// Carries no content: a knowledge base of tens of thousands of entries
/// is read page by page and fetched document by document
/// (`docs_archive/memory/knowledge_base_scale.md` §4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiDocMeta {
    /// Normalized relative path (`file.md` or `folder/file.md`).
    pub path: String,
    /// The document's size in bytes.
    pub bytes: u64,
    /// The first markdown heading, when the document opens with one.
    #[serde(default)]
    pub title: Option<String>,
    /// The front matter's `type`, when it declares one.
    #[serde(default)]
    pub kind: Option<String>,
}

/// One edge of the wiki's link graph ([`Reply::WikiLinks`], §4.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiEdge {
    /// The other end: the target of an out-edge, the source of an in-edge.
    pub path: String,
    /// The header key that carried it; absent for a link in the body.
    #[serde(default)]
    pub predicate: Option<String>,
    /// Did it come from the front matter rather than the prose?
    pub header: bool,
    /// `"out"` or `"in"`.
    pub direction: String,
}

/// One value a header key carries somewhere in this republic, with how
/// often ([`Reply::WikiProps`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiPropValue {
    /// The value as a human reads it.
    pub value: String,
    /// How many documents say it.
    pub count: u64,
}

/// One header key in use, with the values it carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiPropKey {
    /// The key.
    pub key: String,
    /// Its values, most common first.
    pub values: Vec<WikiPropValue>,
}

/// One search hit ([`Reply::WikiSearch`], §4.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WikiHit {
    /// The document's path.
    pub path: String,
    /// Its first heading, when it has one.
    #[serde(default)]
    pub title: Option<String>,
    /// The index's relevance score - a ranking, never a percentage.
    pub score: f32,
    /// A fragment of the body around the match.
    pub snippet: String,
    /// With options: the best header section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<WikiHitSection>,
    /// With options: the page's language (`de`, `en`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// With options: the matched analysed terms by `<field>_<lang>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<WikiWhy>,
    /// With options: up to three fragments of the section with the match
    /// offsets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snippets: Vec<WikiSnippet>,
}

/// Which key a logged MCP call came with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpGroup {
    /// The read-only key.
    Read,
    /// The seat key (and stdio).
    Seat,
    /// The key of the checker of text from outside.
    Checker,
}

/// How a logged MCP call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpOutcome {
    /// The tool answered.
    Ok,
    /// The tool answered with an error.
    Error,
    /// The key does not carry the tool.
    Refused,
}

/// One line of the MCP log, redacted before it was stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpLogEntry {
    /// Ascending over both groups.
    pub seq: u64,
    /// Milliseconds since the epoch.
    pub at_ms: u64,
    /// The key group.
    pub group: McpGroup,
    /// The tool.
    pub tool: String,
    /// The arguments in short (a search's question).
    pub short: String,
    /// The arguments as JSON; empty once dropped for room, and for the
    /// checker's calls.
    pub args: String,
    /// How it ended.
    pub outcome: McpOutcome,
    /// The answer's result count, when it carries a list.
    #[serde(default)]
    pub count: Option<u64>,
    /// The whole answer's size.
    pub bytes: u64,
    /// The answer as kept; `None` once dropped for room, or for the log's
    /// own read.
    #[serde(default)]
    pub answer: Option<String>,
    /// The kept arguments or answer were cut.
    #[serde(default)]
    pub cut: bool,
}
/// The agent options of [`Command::WikiSearch`] (`wiki_search.md` §7).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiSearchOptions {
    /// `lexical` (the default), `semantic` or `hybrid`.
    #[serde(default)]
    pub mode: Option<String>,
    /// Only these fields: `title alias tags header headings body files`.
    #[serde(default)]
    pub fields: Vec<String>,
    /// Only documents with this relation.
    #[serde(default)]
    pub relation: Option<WikiRelationFilter>,
    /// Only the `de` or the `en` analysis.
    #[serde(default)]
    pub lang: Option<String>,
    /// A previous reply's `page_cursor`; wins over the numeric cursor.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Documents linking to `target`, under `predicate` when given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiRelationFilter {
    /// The linked document's path.
    pub target: String,
    /// The header key or inline predicate of the link.
    #[serde(default)]
    pub predicate: Option<String>,
}

/// [`WikiHit::section`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiHitSection {
    /// The heading path, outermost first; empty before the first heading.
    pub heading: Vec<String>,
    /// `[start, end)` in the whole document, front matter included.
    pub bytes: [u64; 2],
}

/// [`WikiHit::why`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiWhy {
    /// Matched terms by `<field>_<lang>`.
    pub terms: std::collections::BTreeMap<String, Vec<String>>,
    /// The hit's 1-based place on the meaning side (`semantic`, `hybrid`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_rank: Option<u32>,
}

/// [`WikiHit::snippets`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiSnippet {
    /// The field it comes from.
    pub field: String,
    /// At most [`WIKI_SNIPPET_BYTES`].
    pub text: String,
    /// `[start, end)` of each match in `text`.
    pub offsets: Vec<[u64; 2]>,
}

/// The longest snippet of a [`WikiSnippet`].
pub const WIKI_SNIPPET_BYTES: usize = 300;
/// The most hits a page with options carries.
pub const WIKI_AGENT_HITS_MAX: u32 = 50;
/// [`Command::WikiRead`]'s default byte cap.
pub const WIKI_READ_DEFAULT: u32 = 64 * 1024;
/// The largest byte cap a read may ask for: a reply stays under the MCP
/// line bound even when JSON escaping doubles it.
pub const WIKI_READ_MAX: u32 = 384 * 1024;
/// The most items of one [`Command::WikiReadMany`].
pub const WIKI_READ_MANY_ITEMS: usize = 50;

/// One read of [`Command::WikiRead`]: the whole document, a section by its
/// heading path (with its subsections), or a byte range.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiReadItem {
    /// The document's path.
    pub path: String,
    /// A heading path; its tail suffices (`["One"]` finds `A > One`).
    #[serde(default)]
    pub heading: Vec<String>,
    /// `[start, end)` in the whole document, as a hit's `section.bytes`.
    #[serde(default)]
    pub bytes: Option<[u64; 2]>,
}

/// One section read ([`Reply::WikiSections`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiSectionText {
    /// The document's path.
    pub path: String,
    /// The section's heading path (empty for the whole document or a range).
    #[serde(default)]
    pub heading: Vec<String>,
    /// `[start, end)` of `text` in the whole document.
    pub bytes: [u64; 2],
    /// The text, cut at the byte cap.
    pub text: String,
    /// The cap cut it: read on from `bytes[1]`.
    #[serde(default)]
    pub truncated: bool,
    /// Why this item has no text (an unknown path or heading).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}


/// One document within reach of another ([`Reply::WikiNeighbors`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiNeighbor {
    /// The document's path.
    pub path: String,
    /// How many hops away, following links in either direction.
    pub distance: u32,
    /// The predicate of the edge that first reached it; absent for a link
    /// that carries none.
    #[serde(default)]
    pub predicate: Option<String>,
    /// How that edge points, seen from the document it was reached FROM:
    /// `"out"` or `"in"`.
    #[serde(default)]
    pub direction: String,
    /// The documents between the start and this one, in walk order; empty
    /// at distance 1. The ROUTE, not a document path.
    #[serde(default)]
    pub via: Vec<String>,
}

/// One path's change since a revision ([`Reply::WikiChanges`], §4.11).
/// COALESCED: a path edited five times appears once, with the latest kind
/// and the revision it last moved at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiChange {
    /// The path as the change left it (the old path for a deletion).
    pub path: String,
    /// `"added"`, `"modified"`, `"deleted"` or `"renamed"`.
    pub kind: String,
    /// The base revision this path last changed at.
    pub rev: u64,
    /// Where the path came from, when a rename moved it inside the
    /// window. Sticky: it survives later edits of the same path, so an
    /// agent holding the old path always learns where it went.
    #[serde(default)]
    pub from: Option<String>,
}

/// One name the wiki references and does not carry
/// ([`Reply::WikiHealth`], §4.11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiDangling {
    /// The link target exactly as the documents wrote it.
    pub name: String,
    /// The documents that reference it, capped by the request's `limit`.
    pub from: Vec<String>,
    /// How many documents reference it in total.
    pub from_total: u64,
}

/// One `upload:` file reference of a page ([`Reply::WikiDocument`],
/// `wiki_files_and_images.md` §3.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiFileRef {
    /// The hex as the page wrote it, lowercased.
    pub hex: String,
    /// The share it names, `""` when nothing does.
    pub name: String,
    /// `unknown` (nothing carries the prefix, or it is malformed),
    /// `ambiguous` (more than one file does), `temporary` (the match is
    /// not persisted yet), `remote` (persisted, bytes elsewhere) or
    /// `local` (the bytes are on this device).
    pub state: String,
}

/// The wiki's file references that rot ([`Reply::WikiHealth`], §3.7).
/// Each list is capped by the request's `limit` and carries its total.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WikiFileHealth {
    /// References nothing carries.
    pub dangling: Vec<WikiFileIssue>,
    /// How many such references there are.
    pub dangling_total: u64,
    /// References whose only match is not persisted yet.
    pub temporary: Vec<WikiFileIssue>,
    /// How many such references there are.
    pub temporary_total: u64,
    /// References more than one file carries.
    pub ambiguous: Vec<WikiFileIssue>,
    /// How many such references there are.
    pub ambiguous_total: u64,
}

/// One rotting file reference and the pages that carry it
/// ([`Reply::WikiHealth`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiFileIssue {
    /// The hex as the pages wrote it.
    pub hex: String,
    /// The documents that reference it, capped by the request's `limit`.
    pub paths: Vec<String>,
    /// How many documents reference it in total.
    pub paths_total: u64,
}

/// The pages one `rename` carried with it ([`Reply::Proposed`],
/// [`Reply::WikiPreview`], E2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiRepairedLinks {
    /// The path the rename left.
    pub from: String,
    /// The path it moved to.
    pub to: String,
    /// The pages whose links were rewritten, path-sorted.
    pub pages: Vec<String>,
}

/// The wiki against its `ontology.yaml` ([`Reply::WikiHealth`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WikiSchemaHealth {
    /// `ok`, `missing`, `unparsable` or `unknown_version`; empty from an
    /// older engine.
    #[serde(default)]
    pub state: String,
    /// The parse fault or the version seen, else empty.
    #[serde(default)]
    pub error: String,
    /// Schema keys this engine ignored, a `link_keys` order other than
    /// the resolver's, and the predicates without a flag key when others
    /// carry one.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Predicates are declared and none carries a flag key.
    #[serde(default)]
    pub no_flags: bool,
    /// Violations over all kinds.
    #[serde(default)]
    pub violations_total: u64,
    /// The six kinds in fixed order while `state` is `ok` and the index is
    /// built, else empty.
    #[serde(default)]
    pub kinds: Vec<WikiSchemaKind>,
}

/// One kind of schema violation ([`WikiSchemaHealth`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiSchemaKind {
    /// `undeclared_type`, `undeclared_predicate`, `undeclared_key`,
    /// `missing_required`, `invalid_enum` or `endpoint_type`.
    pub kind: String,
    /// How many of this kind there are.
    pub total: u64,
    /// Path-ordered, capped by the request's `limit`.
    pub items: Vec<WikiSchemaItem>,
}

/// One schema violation ([`WikiSchemaKind`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiSchemaItem {
    /// The page.
    pub path: String,
    /// One fact: `type person`, `key born`, `status: drafty`.
    pub detail: String,
}

/// One `type` value with the header keys its pages carry
/// ([`Reply::WikiHealth`], E3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiTypeProps {
    /// The `type` value.
    pub kind: String,
    /// How many pages carry it.
    pub pages: u64,
    /// Its keys, most-carried first, capped by the request's `limit`.
    pub keys: Vec<WikiKeyCount>,
    /// How many distinct keys its pages carry.
    pub keys_total: u64,
}

/// One header key and how many pages of a type carry it
/// ([`Reply::WikiHealth`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiKeyCount {
    /// The key.
    pub key: String,
    /// How many pages of the type carry it.
    pub pages: u64,
}

/// One predicate asserted between a type pair its own wiki rarely uses
/// ([`Reply::WikiHealth`], E3). HEURISTIC: read as "check these", never
/// as "these are wrong".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiDirectionOutlier {
    /// The predicate.
    pub predicate: String,
    /// The `type` of the pages asserting it.
    pub subject_type: String,
    /// The `type` of the pages it points at.
    pub object_type: String,
    /// How many edges run that way (a claim written both in the header
    /// and inline counts once).
    pub count: u64,
    /// The pair this predicate usually runs between, `"a -> b"`.
    pub usual: String,
    /// How many edges run the usual way.
    pub usual_count: u64,
    /// The asserting pages, capped by the request's `limit`.
    pub from: Vec<String>,
    /// How many pages assert it.
    pub from_total: u64,
}

/// One document a name could mean ([`Reply::WikiResolve`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiCandidate {
    /// The document's path.
    pub path: String,
    /// How the name reaches it: `"path"`, `"basename"`, `"alias"`, or
    /// `"case"` - a case-insensitive match the case-exact rule does NOT
    /// bind, listed so an agent can pick the real spelling.
    pub via: String,
}

/// What a [`Command::WikiEdit`] caller acknowledges (E1). `true` takes
/// every warning, a list takes exactly the named codes - so one stale
/// warning can be waved through without blinding the caller to the rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AllowWarnings {
    /// All of them, or none.
    All(bool),
    /// Exactly these warning codes.
    Codes(Vec<String>),
}

impl Default for AllowWarnings {
    fn default() -> Self {
        AllowWarnings::All(false)
    }
}

impl AllowWarnings {
    /// Nothing acknowledged - the default.
    pub const NONE: AllowWarnings = AllowWarnings::All(false);

    /// Is this code acknowledged?
    #[must_use]
    pub fn admits(&self, code: &str) -> bool {
        match self {
            AllowWarnings::All(all) => *all,
            AllowWarnings::Codes(codes) => codes.iter().any(|c| c == code),
        }
    }
}

/// One edit of the structured write path ([`Command::WikiEdit`]). Applied
/// in order to a working copy of the current base, so a `rename` followed
/// by a `replace` on the new path is legal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WikiEdit {
    /// Write a NEW document. An occupied path refuses - in the base or in
    /// this call's own working copy - so a create can never turn into a
    /// rewrite of a page that appeared meanwhile.
    Create {
        /// The document's path.
        path: String,
        /// Its full markdown, front matter included.
        content: String,
    },
    /// Write a whole document: it CREATES the page when the path is free
    /// and OVERWRITES it when it is not. Use `create` when only the first
    /// is meant.
    Content {
        /// The document's path.
        path: String,
        /// Its full markdown, front matter included.
        content: String,
    },
    /// Replace ONE exact occurrence of `old`. Absent or repeated refuses,
    /// naming how often it occurs - the feedback a line-numbered diff
    /// could not give.
    Replace {
        /// The document's path.
        path: String,
        /// The exact text to find, once.
        old: String,
        /// What takes its place.
        new: String,
    },
    /// Set header properties: each key is replaced, a JSON `null` removes
    /// it. The header is re-emitted and parsed back; anything the parser
    /// would not read as asked refuses.
    SetProps {
        /// The document's path.
        path: String,
        /// The keys to set, `null` to remove.
        props: serde_json::Map<String, Value>,
    },
    /// Append a typed relation as a sentence: `[[predicate::target]]` at
    /// the end of the body. The target must resolve to exactly one
    /// document.
    AddRelation {
        /// The document's path.
        path: String,
        /// The relation, a header key by the subset's rule.
        predicate: String,
        /// The target document, as `wiki_resolve` binds it.
        target: String,
        /// What the link reads as; the target itself when absent.
        #[serde(default)]
        display: Option<String>,
    },
    /// Move a document.
    Rename {
        /// The current path.
        from: String,
        /// The new path.
        to: String,
    },
    /// Remove a document.
    Delete {
        /// The document's path.
        path: String,
    },
    /// Create `ontology.yaml` from what the wiki already uses; an empty
    /// wiki gets the template. Refused when the file exists, and as part
    /// of a larger edit list.
    Schema,
}

/// One block of the persistent chain as display data — the row a
/// Chain-History view renders ([`Reply::Chain`]). Display data, never
/// consensus input: the verified [`chain::ChainBlock`]s stay the truth.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainBlockView {
    /// The block's chain height. Synthetic pre-cut entries a pruned holder
    /// rebuilds from its checkpoint blob carry 0 (their real heights are
    /// not reconstructible — the blob folds them away).
    pub height: u64,
    /// "genesis" | "applied" | "membership" | "checkpoint"
    pub kind: String,
    /// The gated surface an applied block targets ("" otherwise).
    pub surface: String,
    /// Display payload: for applied blocks the payload JSON (so frontends
    /// render titles via their op-placeholder lexicon — language-neutral,
    /// like [`SurfaceSnapshot::applied`]); for membership "op member"; for
    /// checkpoint the upto; for genesis the republic name.
    pub payload: Value,
    /// The proposal id an applied block consumed (0 = none).
    pub proposal_id: u64,
    /// The m signers, roster order as on the block.
    pub signers: Vec<String>,
    /// When this node's log first carried the block (unix seconds; 0 =
    /// not in the log any more, or below a cut). A DISPLAY stamp off the
    /// local log - the chain itself is unstamped and consensus never
    /// reads this. Additive.
    #[serde(default)]
    pub ts: u64,
    /// The block's link hash, hex - equal on two nodes exactly when they
    /// hold the same block ("" for the summarized pre-cut entries).
    #[serde(default)]
    pub hash: String,
    /// The hash of the block below ("" for the pre-cut entries).
    #[serde(default)]
    pub prev: String,
}

/// D1 (`docs_archive/chain/persistent_chain.md` §7.7): the fallback
/// sealer's question to the seats ahead of it, and their answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnFrame {
    /// "My turn at `height` has come: does anyone ahead hold it?"
    Ask {
        /// The height the asker would seal.
        height: u64,
    },
    /// The answer to `asker`'s ask in its frame `seq`. The frame's own
    /// `known` samples say where the answerer stands.
    Answer {
        /// The seat that asked.
        asker: MemberId,
        /// The asker's envelope seq of the ask.
        seq: u64,
        /// The height asked about.
        height: u64,
        /// The answerer holds a proposal sealable at `height` itself.
        sealing: bool,
    },
}

impl WorkspaceEvent {
    /// A `ChainRequest` without a turn frame or a claim (the pre-D1 shape).
    #[must_use]
    pub fn chain_request(from_height: u64, known: Vec<HeightHash>) -> Self {
        Self::ChainRequest { from_height, known, turn: None, held_final: None, final_by_link: false }
    }
}

/// One dense catch-up window bounds the work of a comparison on the actor.
pub const CHAIN_COMPARE_MAX: usize = 64;

/// Check the count before copying samples into a command.
pub fn check_chain_compare_count(count: usize) -> Result<(), String> {
    if !(1..=CHAIN_COMPARE_MAX).contains(&count) {
        return Err(format!("expected 1 to {CHAIN_COMPARE_MAX} samples"));
    }
    Ok(())
}

/// Only the diagnostic accepts the short hash shown in `status.seats`.
pub fn check_chain_compare_hash(hash: &str) -> Result<(), String> {
    if !matches!(hash.len(), 12 | 64) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("sample hash must be 12 or 64 hex digits".into());
    }
    Ok(())
}

/// One `(height, hash)` sample of a chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeightHash {
    /// The block's height.
    pub height: u64,
    /// Block identity (what `prev` holds), or its prefix for `chain_compare` only.
    pub hash: String,
}

/// A peer whose chain parted from this node's (A2.1,
/// `docs_archive/reviews/mcp_agent_friction_fixes.md`): a block it sent links to a
/// history this node does not hold, or contends a slot below the tip.
/// `since_height` is the lowest height the two chains can still share;
/// the flag clears when a block from that peer extends this chain again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainDivergence {
    /// The wire sender of the foreign block.
    pub peer: MemberId,
    /// The lowest height at which the two chains may still agree.
    pub since_height: u64,
    /// Unix seconds of the latest foreign block seen from that peer.
    pub seen_ts: u64,
}

/// Per-surface counters for the status summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SurfaceStat {
    /// Which surface.
    pub surface: Surface,
    /// Whether it is threshold-gated.
    pub gated: bool,
    /// Whether a real engine stands behind it ([`Surface::is_implemented`]).
    #[serde(default)]
    pub implemented: bool,
    /// Number of applied transitions.
    pub applied: usize,
    /// Number of pending proposals.
    pub pending: usize,
}

/// One row of the Organization → Members table. The identity anchor
/// (`id` / `identity_pk`) is real on a ritual-founded workspace and empty
/// on demo/legacy ones; presence is real too — `last_seen` is the last time
/// this member was actually observed on the wire, and `presence` is aged
/// live from it ([`presence_state`]; a send-failure pins offline).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberView {
    /// Display handle (the member id).
    pub member: MemberId,
    /// Short fingerprint of the anchored identity key, for humans
    /// ("" when unanchored).
    pub id: String,
    /// The anchored Ed25519 identity public key, lowercase hex
    /// ("" when unanchored).
    pub identity_pk: String,
    /// Unix seconds this member was last actually observed on the wire
    /// ([`MemberInfo::NEVER`] = never seen by this install); prose is
    /// rendered client-side.
    #[serde(default)]
    pub last_seen: u64,
    /// 0 = online, 1 = stale, 2 = offline/unreachable — aged live from
    /// `last_seen` ([`presence_state`]; a send-failure pins 2).
    pub presence: u8,
    /// Pending proposals still awaiting THIS member's approval.
    pub open_proposals: usize,
    /// Files this member shared into the chat.
    pub uploads: usize,
    /// R4 split marker: non-empty when this member shares NO relay with
    /// some other member — the compact fault line, naming the counterpart
    /// and the relay that would bridge. Empty = no split.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub split: String,
    /// This member's vote-gated profile picture: the LOCAL file path the
    /// applied `set_member_image` materialized ("" = none, or cleared by an
    /// applied `remove_member_image`). Like the org logo, the reference
    /// every view shows is that file (`member_profiles_plan.md` §4).
    #[serde(default)]
    pub image: String,
    /// This member's vote-gated description ("" = none). Set by the seat
    /// itself through an applied `set_member_desc`, capped engine-side.
    #[serde(default)]
    pub description: String,
}

/// A live download's progress, per share (requester side): what the
/// Uploads table and an MCP `read_uploads` render while bytes move
/// (`docs_archive/files/download_progress.md` §4.2). Every field past `error` is
/// additive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DownloadView {
    /// `"requested" | "waiting" | "transferring" | "verifying" | "done" |
    /// "failed" | "cancelled"`.
    pub phase: String,
    /// 0..=100 (verified data pieces of the count).
    pub percent: u8,
    /// The final local path, set when done.
    pub path: String,
    /// The honest reason, set when failed.
    pub error: String,
    /// Stable failure key: `no_relay | write | checksum | changed | gone |
    /// expired | transfer`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    /// Verified data pieces.
    #[serde(default)]
    pub held: u32,
    /// The series' data piece count (0 = unknown).
    #[serde(default)]
    pub of: u32,
    /// Verified bytes.
    #[serde(default)]
    pub bytes: u64,
    /// The share's byte length.
    #[serde(default)]
    pub size: u64,
    /// Unix seconds the download started.
    #[serde(default)]
    pub since: u64,
    /// Unix seconds of the last verified piece (0 = none yet).
    #[serde(default)]
    pub last_piece: u64,
    /// Bytes per second over the recent pieces (0 = not measured yet).
    #[serde(default)]
    pub rate: u64,
    /// Seconds left at `rate` (0 = unknown).
    #[serde(default)]
    pub eta: u64,
    /// What it waits on: `sharer | sharer_offline | relays | pieces`
    /// ("" = nothing).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wait: String,
    /// Unix seconds of the last `FileWanted` / `PieceWanted` (0 = none).
    #[serde(default)]
    pub asked: u64,
    /// The serving seat's own publish progress, as it last reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharer: Option<ServeView>,
}

/// A seat's publish progress of one series: pieces out of the queued
/// ones, and the gate holding the next (`outbox | budget | daily`, "" =
/// none).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ServeView {
    /// Pieces published of the queued job.
    pub published: u32,
    /// Pieces the queued job holds.
    pub of: u32,
    /// What holds the next piece ("" = nothing).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gate: String,
    /// Unix seconds of the report.
    #[serde(default)]
    pub at: u64,
}

/// The folded wiki and vault bases in transit at this node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseStatus {
    /// The bases it serves to seats waiting for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub serving: Vec<BaseServeView>,
    /// The bases it waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fetch: Vec<BaseFetchView>,
}

/// A folded base this node publishes for waiting seats.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseServeView {
    /// `wiki` or `vault`.
    pub kind: String,
    /// The seats that asked for its pieces this session.
    #[serde(default)]
    pub to: Vec<MemberId>,
    /// Pieces published of the queued range.
    pub published: u32,
    /// Pieces the queued range holds.
    pub of: u32,
    /// What holds the next piece (`outbox`, `budget`, `daily`; "" = none).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gate: String,
    /// Unix seconds of the last report.
    #[serde(default)]
    pub at: u64,
}

/// A folded base this node waits for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseFetchView {
    /// `wiki` or `vault`.
    pub kind: String,
    /// Pieces held.
    pub have: u32,
    /// Pieces the series holds.
    pub of: u32,
    /// Unix seconds the last new piece was seen (0 = none yet).
    #[serde(default)]
    pub at: u64,
    /// Unix seconds this wait began - the episode runs from the first
    /// fetch attempt until the base arrives or the commitment moves
    /// (0 = unknown).
    #[serde(default)]
    pub since: u64,
}

/// One file shared into the chat (Shared Files → Uploads). Only metadata
/// travels in the chat — the bytes stay on the sharer's disk and move
/// user-to-user over a dedicated encrypted queue when a member downloads
/// ([`FileMeta`]), which is why a download needs the sharer online.
/// Uploads are ephemeral exactly like chat: past `expires_ts` (the chat
/// retention window after the share) the row leaves every read surface
/// and a download is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadView {
    /// The carrying chat message — the address `download_file` takes.
    pub id: MessageId,
    /// Who shared it.
    pub member: MemberId,
    /// When it was shared (unix seconds).
    pub ts: u64,
    /// File name.
    pub name: String,
    /// Display type, e.g. `"PDF"`.
    pub kind: String,
    /// Size in bytes.
    pub size: u64,
    /// Still present on the sharer's disk.
    pub available: bool,
    /// When the share ages out of the read contract (unix seconds): `ts` +
    /// the org's effective chat retention window — the same knob chat
    /// filters on. 0 = unknown age (`ts` 0), no deadline.
    pub expires_ts: u64,
    /// Whether the sharer is reachable right now — a user-to-user transfer
    /// needs the sharer online. Derived from the same real presence as the
    /// Members table (`presence != offline`); the own node is always online.
    /// Additive with a default.
    #[serde(default)]
    pub online: bool,
    /// Content checksum, lowercase sha256 hex — the sharer's log-anchored
    /// [`FileMeta::checksum`] a download must reproduce. "" on legacy
    /// shares (honestly unknown). Additive with a default.
    #[serde(default)]
    pub checksum: String,
    /// This node's live download of the share, if any (requester side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<Box<DownloadView>>,
    /// ONE status word for where the bytes can be had, in this
    /// precedence: `"changed"` (the sharer's file was replaced on disk -
    /// a share is immutable, so the row is no longer the voted file),
    /// `"gone"` (nobody holds it any more), `"mirrored"` (a seat other
    /// than the sharer holds the whole series), `"relay-held"` (a live
    /// series stamp - a download needs no live sharer), `"sharer-only"`
    /// (the first download wakes the sharer). Additive.
    #[serde(default)]
    pub availability: String,
    /// Where THIS seat has the bytes: `"own"` · `"downloaded"` ·
    /// `"mirrored"` · `"partial"` · `"none"` - the word half of
    /// [`LocalCopy`] (the path stays with the seat). Additive.
    #[serde(default)]
    pub local: String,
    /// A vote pinned this share (`persistent_uploads.md` D1): it never
    /// expires and lists under Persistent Uploads, not Temporary.
    #[serde(default)]
    pub persistent: bool,
    /// Members holding the whole series, the sharer included
    /// (`docs_archive/files/mirroring.md` §3.4).
    #[serde(default)]
    pub mirrors: u32,
    /// Data pieces THIS seat holds verified.
    #[serde(default)]
    pub mirror_held: u32,
    /// The series' data piece count (0 = a legacy share).
    #[serde(default)]
    pub mirror_of: u32,
    /// A persisted share with exactly one known whole holder: that seat
    /// ("" otherwise; `mirrors` is the count). Additive.
    #[serde(default)]
    pub only_on: String,
    /// The open `files` vote on this share, if one is up. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote: Option<UploadVote>,
    /// This seat publishes the share's pieces right now. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving: Option<ServeView>,
}

/// An open `files` vote on one share: what it would do, the card to
/// approve, and whether it still waits on this seat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadVote {
    /// `persist`, `unpersist` or `delete`.
    pub op: String,
    /// The proposal `approve` / `decline` take.
    pub proposal: ProposalId,
    /// This seat has not voted on it yet.
    pub mine_open: bool,
}

/// How a referenced file's bytes are on THIS device
/// ([`Reply::UploadResolved`], `wiki_files_and_images.md` §3.2). Paths are
/// the seat's own business: the MCP surface presents the kind only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LocalCopy {
    /// Not here.
    #[default]
    None,
    /// This seat shared it: the source file.
    Own {
        /// Absolute path.
        path: String,
    },
    /// A verified download (the registry, or the live one).
    Downloaded {
        /// Absolute path.
        path: String,
    },
    /// This seat mirrors it and holds every piece.
    Mirrored,
    /// This seat mirrors it and holds `held` of `of` pieces.
    Partial {
        /// Verified data pieces held.
        held: u32,
        /// The series' data piece count.
        of: u32,
    },
}

/// Who mirrors what ([`Command::ReadMirror`], `docs_archive/files/mirroring.md`
/// §3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorView {
    /// This seat mirrors persistent files.
    pub on: bool,
    /// This seat's budget, bytes.
    pub quota: u64,
    /// Bytes this seat's mirror folder holds.
    pub used: u64,
    /// The mirror folder in use (`prefs.mirror_dir`, else the default).
    #[serde(default)]
    pub dir: String,
    /// Every roster member's declaration.
    pub members: Vec<MirrorMemberView>,
    /// Every share and its holders.
    pub files: Vec<MirrorFileView>,
}

/// One member's declaration as this seat knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorMemberView {
    /// The member.
    pub member: MemberId,
    /// Whether a declaration was ever heard (false = unknown).
    pub known: bool,
    /// Consent.
    pub on: bool,
    /// Budget, bytes.
    pub quota: u64,
    /// Revision of the declaration.
    pub rev: u64,
}

/// One share's holders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorFileView {
    /// The share message's stable id.
    pub id: MessageId,
    /// The file name.
    pub name: String,
    /// Members holding the whole series, the sharer included.
    pub holders: Vec<MemberId>,
    /// Data pieces THIS seat holds verified.
    pub held: u32,
    /// The series' data piece count.
    pub of: u32,
}

/// A one-shot status summary of the running group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusView {
    /// This node's member handle.
    pub member: MemberId,
    /// The full member set.
    pub members: Vec<MemberId>,
    /// The approval threshold (m of n).
    pub threshold: usize,
    /// Per-surface counters.
    pub surfaces: Vec<SurfaceStat>,
    /// Unix seconds of the founding — the genesis envelope's timestamp,
    /// which carries the founder's stamp on every copy
    /// ([`SealedRoster::founded_ts`]; 0 on pre-ritual/demo groups).
    #[serde(default)]
    pub founded_ts: u64,
    /// Members actually seen on the wire within the last hour (real
    /// last-seen stamps; the local member always counts — it is reading
    /// this). Never-seen members count in no window.
    #[serde(default)]
    pub active_1h: usize,
    /// Members seen within the last 24 h (real stamps).
    #[serde(default)]
    pub active_24h: usize,
    /// Members seen within the last 7 days (real stamps).
    #[serde(default)]
    pub active_7d: usize,
    /// The republic's current image: the file reference of the last applied
    /// `set_image` Organization change ("" = none, or cleared by an applied
    /// `remove_image`). Like a chat file share, only the reference travels —
    /// the bytes stay on the proposer's disk until the transfer story.
    #[serde(default)]
    pub image: String,
    /// The republic's EFFECTIVE display name: the last applied `set_name`
    /// Organization change, the ratified founding name until one applies
    /// ("" on pre-ritual/demo groups). The `republic_id` stays the
    /// content-derived founding value — a rename never changes identity.
    #[serde(default)]
    pub name: String,
    /// The EFFECTIVE charter: the last applied `set_charter` over the
    /// ratified founding agenda. The genesis block keeps the founding
    /// charter immutably; this is the fold on top.
    #[serde(default)]
    pub agenda: String,
    /// The EFFECTIVE "delete chat after" window in days: the last applied
    /// `set_chat_retention`, default 7. The read contract (`ReadState`)
    /// hides chat messages and declined proposals older than this.
    #[serde(default = "default_chat_retention_days")]
    pub chat_retention_days: u64,
    /// The EFFECTIVE thread window in days: the last applied
    /// `set_thread_retention`, default 7. A topic thread ends this long
    /// after its last activity.
    #[serde(default = "default_thread_retention_days")]
    pub thread_retention_days: u64,
    /// The GROUP's relay pool — the relays every member must be able to
    /// reach (`nostr_transport_marmot.md` §10.15). Empty on a legacy
    /// queue-shaped republic, which has no relays.
    ///
    /// A group setting like the name or the retention window, and shown
    /// beside them: relays do not federate, so a member who cannot reach one
    /// of these is partitioned, and the pool is the first thing to look at
    /// when that happens.
    #[serde(default)]
    pub relays: Vec<String>,
    /// The group relays this node cannot dial, and why.
    #[serde(default)]
    pub missing_relays: Vec<crate::relay::InviteRelayVerdict>,
    /// Group relays that refused something since this node started
    /// (`relay_pool.md` §5.2). A refusal is an answer: none of these is
    /// unreachable on its account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_refusals: Vec<RelayRefusals>,
    /// What this node learned about relay size caps (`relay_pool.md`
    /// §5.3), its keys inline in the status.
    #[serde(flatten)]
    pub relay_size: Box<RelaySizeStatus>,
    /// Whether the open workspace is a chain-governed republic. Recovery
    /// (link mint + rejoin) exists only here — a frontend offers the
    /// per-member "recovery link" action exactly when this is true (demo
    /// and pre-chain workspaces have no chain for a rejoiner to verify).
    #[serde(default)]
    pub chain_governed: bool,
    /// The threshold is not a majority (2m <= n, founded before the
    /// majority rule): a split cannot be repaired by vote.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub below_majority: bool,
    /// Peers whose chain parted from this node's (A2.1). Empty is the
    /// healthy state; an entry means this node and that peer will refuse
    /// each other's blocks until one re-bases.
    #[serde(default)]
    pub chain_diverged: Vec<ChainDivergence>,
    /// The EFFECTIVE feature set (`charter_features.md`): the ratified
    /// founding selection unioned with every applied `set_features` edit,
    /// sorted. Drives which optional surfaces the nav shows — and the
    /// engine refuses selecting/proposing on a surface not in it, so an
    /// MCP agent meets the same gate the nav renders (co-equality).
    #[serde(default)]
    pub features: Vec<String>,
    /// Whether a `set_features` vote can switch the vault on here
    /// (vault spec §3).
    #[serde(default)]
    pub vault_enable: crate::vault::VaultEnable,
    /// Why the vote for `vault-rotation` cannot be put up yet; empty where it
    /// can, is on, or the vault is off. For the window: over MCP the refusal
    /// of the proposal says it.
    #[serde(skip)]
    pub vault_rotation_wait: String,
    /// The same for `consulate-bots`, voted with or after the Consulate.
    #[serde(skip)]
    pub consulate_bots_wait: String,
    /// The Consulate's switch; absent while the charter has not enabled it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consulate_mode: Option<consulate::ModeValue>,
    /// Diplomacy's switch; absent while the charter has not enabled it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diplomacy_mode: Option<consulate::ModeValue>,
    /// Decoded image bytes a `set_member_image` proposal can still carry in
    /// THIS republic (the derived transport headroom, which shrinks as the
    /// roster grows). The honest downscale target for a frontend fitting a
    /// picture before proposing — the engine stays the authority.
    #[serde(default)]
    pub image_budget: u64,
    /// Distance and silence (A5). `chain_diverged` reports CONTRADICTION -
    /// two branches that refuse each other; this reports the other way a
    /// seat goes dark: peers running ahead, and members nobody has heard
    /// from. A partitioned seat shows up here, not there.
    #[serde(default)]
    pub chain_lag: ChainLag,
    /// How this node syncs its chain: catch-up, forks, the checkpoint blob
    /// (`chain_divergence_plan.md` S1).
    #[serde(default)]
    pub chain_sync: Box<ChainSync>,
    /// Peers whose inbound stream is held behind a missing envelope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inbound_held: Vec<InboundHeld>,
    /// Group frames since start this restored device dates before its own
    /// join: never its keys, so no fault (0 = none).
    #[serde(default)]
    pub before_this_device: u64,
    /// The folded bases this node serves and waits for.
    #[serde(default)]
    pub bases: Box<BaseStatus>,
    /// Seats this node knows it is behind on (a held stream, an owed gap,
    /// a listed tail not here).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub behind: Vec<MemberId>,
    /// Seats owed this node's tail while its hourly resend budget is spent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resend_held: Vec<MemberId>,
    /// Since when (unix seconds; 0 = not held).
    #[serde(default)]
    pub resend_held_since: u64,
    /// One row per roster seat: where it stands, as far as this node knows.
    #[serde(default)]
    pub seats: Vec<SeatSync>,
    /// Persistent shares in the republic (what [`SeatSync::files`] counts of).
    #[serde(default)]
    pub persistent_files: u32,
    /// This node's seat was re-keyed for another device: its group key is
    /// gone, it neither reads nor publishes. A rejoin with a link clears it.
    #[serde(default)]
    pub evicted: bool,
    /// A sealed restore anchors this seat on another device: this one
    /// signs and publishes nothing until a fork displaces that restore.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restored_elsewhere: bool,
    /// This seat is behind the group's key: its own frames go unacked while
    /// live group frames stay unreadable past one resend round.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mls_behind: bool,
    /// This node cannot read its own log: what it owes and holds is
    /// unknown until reads succeed again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_log_unreadable: bool,
    /// The group's MLS epoch (0 = no group on this node).
    #[serde(default)]
    pub mls_epoch: u64,
    /// This seat's own open proposals.
    #[serde(default)]
    pub open_proposals: usize,
    /// The most open proposals a peer takes from one seat; at it, propose
    /// is refused until one of them leaves the vote.
    #[serde(default)]
    pub open_proposals_max: usize,
    /// This seat's effects waiting for their block to be final, derived
    /// from the applied blocks above `chain_sync.final_height`.
    // boxed: `Reply::Status` stays within the variant size lint
    #[serde(default, skip_serializing_if = "nothing_waits")]
    pub effects_waiting: Box<Vec<EffectWaiting>>,
}

/// One relay's refusals ([`StatusView::relay_refusals`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayRefusals {
    /// The relay URL (normalized).
    pub url: String,
    /// Transient refusals (busy, rate-limited, other `error:`) in the last hour.
    #[serde(default)]
    pub busy: u32,
    /// Shape of the latest refusal: `busy`, `rate_limited`, `error`,
    /// `invalid`, `blocked`, `pow`, `restricted`, `unsupported`,
    /// `auth_required` or `unprefixed`.
    #[serde(default)]
    pub last_refusal: String,
    /// When it came (unix seconds).
    #[serde(default)]
    pub last_refusal_at: u64,
}

/// Relay size caps as this node learned them ([`StatusView::relay_size`]).
/// Node-local knowledge; delivery still needs one relay.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaySizeStatus {
    /// Group relays whose event-size cap this node learned.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_caps: Vec<RelayCap>,
    /// Large frames of this node that part of the pool refused for size
    /// while another relay took them.
    #[serde(default, skip_serializing_if = "PartialFrames::is_empty")]
    pub partial_frames: PartialFrames,
    /// This seat's open proposals larger than a group relay's known cap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oversize_proposals: Vec<OversizeProposal>,
}

/// One relay's learned event-size cap ([`RelaySizeStatus::relay_caps`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayCap {
    /// The relay URL (normalized).
    pub url: String,
    /// The largest `["EVENT",...]` message it takes, in bytes.
    #[serde(default)]
    pub cap: u64,
    /// `nip11` (advertised), `refused` (it refused a larger one) or
    /// `closed` (it closed twice on a larger one).
    #[serde(default)]
    pub source: String,
    /// Large frames it refused for size while another relay took them.
    #[serde(default)]
    pub missed: u64,
}

/// Large frames that landed on part of the pool ([`RelaySizeStatus::partial_frames`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialFrames {
    /// Since the transport started.
    #[serde(default)]
    pub total: u64,
    /// The latest, newest last.
    #[serde(default)]
    pub recent: Vec<PartialFrame>,
}

impl PartialFrames {
    /// Nothing landed partially.
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }
}

/// One large frame some relays refused for size ([`PartialFrames`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialFrame {
    /// Message bytes.
    #[serde(default)]
    pub bytes: u64,
    /// First published (unix seconds).
    #[serde(default)]
    pub at: u64,
    /// How many relays took it.
    #[serde(default)]
    pub landed: u32,
    /// The relays that refused it for size.
    #[serde(default)]
    pub missed: Vec<String>,
}

/// An open proposal larger than a relay takes ([`RelaySizeStatus::oversize_proposals`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OversizeProposal {
    /// The proposal.
    pub id: u64,
    /// Its largest frame, in bytes.
    #[serde(default)]
    pub bytes: u64,
    /// The relay with the smallest cap below it.
    #[serde(default)]
    pub relay: String,
    /// That relay's cap.
    #[serde(default)]
    pub cap: u64,
}

/// One seat's standing as this node sees it (the Organization overview).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatSync {
    /// The member.
    pub member: MemberId,
    /// Last sighting, unix seconds ([`MemberInfo::NEVER`] = never seen);
    /// the own seat is always now.
    pub last_seen: u64,
    /// Chain height: the own head, or the highest a peer claimed on the
    /// wire - a quiet peer may be further along. `None` = never claimed.
    pub height: Option<u64>,
    /// Highest height this seat signed for, as far as this node saw.
    pub signed: Option<u64>,
    /// Persistent shares this seat holds whole.
    pub files: u32,
    /// Envelopes of this seat this node drops as already seen although
    /// they are newer than anything it accepted from it (its window
    /// predates the seat's restore); 0 = none.
    #[serde(default, skip_serializing_if = "u32_is_zero")]
    pub dup_streak: u32,
    /// The seat's build as its latest declaration named it; absent =
    /// unknown (older than v0.1.2, or not heard yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// The head the seat last reported (its catch-up request or beacon):
    /// the block hash, 12 hex. The own seat: its head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_hash: Option<String>,
    /// The height of that reported head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_height: Option<u64>,
    /// The seat's own stamp (unix seconds) of the frame that reported that
    /// head: an age to read, nothing waits on it. Absent for the own seat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ts: Option<u64>,
    /// This node and the seat refuse each other's blocks
    /// ([`StatusView::chain_diverged`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub diverged: bool,
    /// The seat's newest `Restored` block holds, but no re-key for it was
    /// merged here: its new device was never welcomed. The re-key of a new
    /// link's restore clears it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restore_unfinished: bool,
    /// The evidence exchange with this seat (`chain_rescue_plan.md` §5a).
    #[serde(default, skip_serializing_if = "branch::SeatEvidence::is_idle")]
    pub evidence: branch::SeatEvidence,
    /// The log position up to which the seat acknowledged this node's own
    /// envelopes; absent = it never acked (an older build, or not heard).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_floor: Option<u64>,
    /// This node's unacknowledged tail waits for this seat: heard and owed,
    /// its own floor stood through several resend rounds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pins_floor: bool,
    /// When the seat last named this node's own seqs to re-publish (unix
    /// seconds): it is catching up on this node's stream. Absent = not
    /// this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_asked_at: Option<u64>,
    /// The lowest seq that want named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_asked_seq: Option<u64>,
}

/// Whether an own envelope stays out of the delivery guarantee and the G7
/// order chain: an `MlsCommit` never reaches a peer's engine, a
/// `CheckpointServedPart` is re-served on demand and an older build cannot
/// parse it. Owing either would wedge every successor at the receiver. The
/// lock frames likewise: an older build cannot parse them, and the leader
/// retransmits on its own timer.
pub fn unowed_on_the_wire(body: &WorkspaceEvent) -> bool {
    matches!(
        body,
        WorkspaceEvent::MlsCommit { .. }
            | WorkspaceEvent::CheckpointServedPart { .. }
            | WorkspaceEvent::LockPrepare { .. }
            | WorkspaceEvent::LockPromise { .. }
            | WorkspaceEvent::LockAccept { .. }
            | WorkspaceEvent::LockAccepted { .. }
            | WorkspaceEvent::LockNack { .. }
            | WorkspaceEvent::LockAmnesiaAsk { .. }
            | WorkspaceEvent::LockAmnesiaReply { .. }
            | WorkspaceEvent::BranchChoiceProposed { .. }
            | WorkspaceEvent::BranchChoiceApproved { .. }
    )
}

/// How far this node trails the highest height a peer reported
/// ([`SessionView::catchup`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatchUp {
    /// This node's head height.
    #[serde(default)]
    pub head: u64,
    /// The highest height a peer reported (0 = none).
    #[serde(default)]
    pub target: u64,
    /// Blocks applied in the last minute.
    #[serde(default)]
    pub rate: u32,
    /// A catch-up request is open.
    #[serde(default)]
    pub asking: bool,
    /// Buffered blocks of another branch.
    #[serde(default)]
    pub fork_candidates: u32,
}

/// One peer's held inbound stream ([`StatusView::inbound_held`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundHeld {
    /// The sender.
    pub member: MemberId,
    /// The lowest seq of its stream that is missing.
    #[serde(default)]
    pub missing_seq: u64,
    /// Envelopes waiting behind it.
    #[serde(default)]
    pub held: u32,
    /// When the hold began (unix seconds).
    #[serde(default)]
    pub since: u64,
    /// Everything owed up to here is in (the catch-up's progress).
    #[serde(default)]
    pub frontier: u64,
    /// Bytes the held envelopes take.
    #[serde(default)]
    pub bytes: u64,
    /// Seqs known missing.
    #[serde(default)]
    pub missing: u32,
    /// The window was reset: it waits for the sender's history from its
    /// start, however long that takes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_start: bool,
    /// The tool that ends the hold ("" = none needed).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remedy: String,
    /// The highest seq of its stream known here: seen, held, missing or
    /// listed (`frontier` .. `known` is what is left).
    #[serde(default)]
    pub known: u64,
    /// When the stream began to owe this node a seq (unix seconds; 0 =
    /// nothing owed).
    #[serde(default)]
    pub owed_since: u64,
}

/// This node's chain sync state ([`StatusView::chain_sync`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainSync {
    /// Hash of the head block ("" = no chain).
    #[serde(default)]
    pub head_hash: String,
    /// The height an open catch-up request asks for (0 = none).
    #[serde(default)]
    pub catchup_from: u64,
    /// When that request was last sent (unix seconds; 0 = none).
    #[serde(default)]
    pub catchup_since: u64,
    /// A catch-up height every heard peer reported not holding (0 = none).
    #[serde(default)]
    pub catchup_unheld: u64,
    /// The final height: no honest seat can displace a block at or below
    /// it (`docs_archive/chain/effect_gate_plan.md` §2).
    #[serde(default)]
    pub final_height: u64,
    /// The seats whose report holds `final_height` back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub final_wait: Vec<MemberId>,
    /// Those of `final_wait` on another branch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub final_wait_diverged: Vec<MemberId>,
    /// A fork is open here (a buffered rival, a heard seat on another
    /// branch, or a waited-for seat there): the current fold may lose, so
    /// `release_effects` refuses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fork_open: bool,
    /// Buffered blocks of another branch.
    #[serde(default)]
    pub fork_candidates: u32,
    /// Lowest height among them (0 = none).
    #[serde(default)]
    pub fork_lowest: u64,
    /// Highest height among them (0 = none).
    #[serde(default)]
    pub fork_highest: u64,
    /// Fork decisions since the workspace opened.
    #[serde(default)]
    pub fork_decisions: u64,
    /// The most recent fork decision.
    #[serde(default)]
    pub last_fork: Option<ForkDecision>,
    /// Serialized size of this node's checkpoint blob (0 = none).
    #[serde(default)]
    pub blob_bytes: u64,
    /// The most one transport frame carries for a served blob.
    #[serde(default)]
    pub blob_cap: u64,
    /// B7: the sealing lock runs at head+1.
    #[serde(default)]
    pub lock_active: bool,
    /// B7: the highest ballot seen at head+1, `round:leader` ("" = none).
    #[serde(default)]
    pub lock_ballot: String,
    /// B7: why head+1 waits under the lock ("" = it does not).
    #[serde(default)]
    pub lock_wait: String,
    /// B7: the first locked height this holder can see (1 = since the
    /// founding; 0 = the chain has not enabled the lock).
    #[serde(default)]
    pub lock_since: u64,
    /// The block format is new (`block-v2` on).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub block_v2: bool,
    /// The first height of the new block format; 0 = off, or on but no
    /// longer known here (a cut dropped the enabling block).
    #[serde(default)]
    pub block_v2_since: u64,
    /// Why `block-v2` cannot be enabled now ("" = it can, or it is on).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub block_v2_wait: String,
    /// The first height the rank at one height applies at (0 = not
    /// enabled).
    #[serde(default)]
    pub rank_since: u64,
    /// The first height the final hold applies at (0 = off).
    #[serde(default)]
    pub hold_since: u64,
    /// The lowest final block this node kept against a seat that is still
    /// on another branch (none = no such seat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_kept: Option<FinalKept>,
    /// The seats an open cut still waits for, and why if known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut_wait: Vec<CutWait>,
    /// A6: the furthest peer ahead of this node on its branch ("" = level).
    #[serde(default)]
    pub ahead_peer: MemberId,
    /// A6: the head `ahead_peer` last reported (0 = level).
    #[serde(default)]
    pub ahead_height: u64,
    /// H1: the last blocks this node refused, newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<BlockRefusal>,
    /// G3: a heal that makes no progress (none = healthy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heal_stuck: Option<HealStuck>,
    /// The chain chose another branch: this node stopped and rejoins by
    /// link (`chain_rescue_plan.md` §6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abandoned: Option<branch::BranchAbandoned>,
    /// D1: the seats ahead in the sealing line this node's fallback seal
    /// still waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seal_waits_on: Vec<MemberId>,
}

/// A final block kept against a rival ([`ChainSync::final_kept`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalKept {
    /// The seat on another branch.
    pub peer: MemberId,
    /// The kept block's height.
    pub height: u64,
    /// The kept block's hash (12 hex).
    pub hash: String,
    /// When the rival came (unix seconds).
    pub at: u64,
}

/// One seat an open cut waits for ([`ChainSync::cut_wait`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutWait {
    /// The seat.
    pub seat: MemberId,
    /// `base loading`, `offline`, `state differs` or `unknown`.
    pub reason: String,
}

/// One delivered block this node refused ([`ChainSync::refused`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockRefusal {
    /// The block's height.
    pub height: u64,
    /// The block's link hash (12 hex).
    pub hash: String,
    /// The wire sender ("" = unknown).
    pub from: MemberId,
    /// A stable code for the rule it broke (`threshold`, `double_apply`, ...).
    pub rule: String,
    /// When (unix seconds).
    pub at: u64,
}

/// A heal that does not progress ([`ChainSync::heal_stuck`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealStuck {
    /// The peer the heal is stuck with ("" = unknown).
    pub peer: MemberId,
    /// Since when (unix seconds).
    pub since: u64,
    /// The height it is stuck at.
    pub height: u64,
    /// The last refusal's rule code ("" = not known here).
    #[serde(default)]
    pub rule: String,
}

/// G3: one repeating catch-up round with a peer that moves nothing - as
/// the server (the same request again) or the asker (the same refused
/// block again). Persisted, so a restart re-derives instead of clearing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealLoop {
    /// The peer.
    pub peer: MemberId,
    /// This node asks (it refuses the peer's blocks) rather than serves.
    pub asker: bool,
    /// The height the round repeats at.
    pub height: u64,
    /// What repeats: the request's top sample, or the refused block's hash.
    pub key: String,
    /// How many rounds in a row.
    pub rounds: u32,
    /// When the first round was seen (unix seconds).
    pub since: u64,
    /// The refusal's rule code ("" on the server side).
    #[serde(default)]
    pub rule: String,
    /// Already announced (wake, chat line, notice).
    #[serde(default)]
    pub loud: bool,
}

/// One fork decision ([`ChainSync::last_fork`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkDecision {
    /// The peer whose block raised it ("" = unknown).
    pub peer: MemberId,
    /// The first height the branches differ at.
    pub height: u64,
    /// `kept` | `rebased` | `relinked` | `dropped` | `tip_swapped`.
    pub outcome: String,
    /// Our block hash at that height (12 hex).
    pub mine: String,
    /// Their block hash at that height (12 hex).
    pub theirs: String,
    /// When (unix seconds).
    pub at: u64,
}

/// How far this node trails its peers, and who has gone quiet (A5).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainLag {
    /// The furthest claim of a roster peer on this branch, minus this
    /// node's head. 0 = level.
    pub peers_ahead: u64,
    /// Roster seats this node has not heard from lately.
    pub silent: Vec<SilentMember>,
    /// Seats whose announced build cannot follow what the DAO switched on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub older: Vec<MemberId>,
}

/// One seat nobody has heard from (A5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SilentMember {
    /// The member.
    pub member: MemberId,
    /// Age of the last sighting in seconds - since the founding for a seat
    /// this node has never seen at all; 0 = never seen and the founding
    /// date unknown.
    pub secs: u64,
}

/// A roster seat that has stopped co-signing ([`Reply::Chain`], A5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleSigner {
    /// The member.
    pub member: MemberId,
    /// The highest block height its signature appears on, over the blocks
    /// this holder still keeps. 0 = none of them.
    pub last_signed_height: u64,
}

/// Why a wiki patch's base moved under it (A4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupersededKind {
    /// The base moved, the patch still applies: still votable, votes kept.
    Rebase,
    /// A committed change touched its paths and it no longer applies: dead.
    Conflict,
}

/// The chat-retention default: 7 days, the window every republic starts
/// with until a gated `set_chat_retention` change applies.
pub fn default_chat_retention_days() -> u64 {
    7
}

/// The group configuration the engine runs under.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupConfig {
    /// This node's member handle.
    pub member: MemberId,
    /// The member set (n).
    pub members: Vec<MemberId>,
    /// The approval threshold (m of n).
    pub threshold: usize,
    /// If true, a proposer's own proposal counts as their approval up front.
    pub self_cosign: bool,
}

impl GroupConfig {
    /// A demo 2-of-3 group — **test fixture only**. The product boots with
    /// [`GroupConfig::solo`]; a real group's roster comes from its founded
    /// workspace, never from this constructor.
    pub fn demo() -> Self {
        GroupConfig {
            member: "me".to_string(),
            members: vec!["me".to_string(), "peer-1".to_string(), "peer-2".to_string()],
            threshold: 2,
            self_cosign: true,
        }
    }

    /// The honest boot group of a node with no workspace open: just this
    /// operator, no peers. Nothing in this context can pretend other
    /// members exist — an open workspace replaces it with the real roster
    /// from its genesis.
    pub fn solo() -> Self {
        GroupConfig {
            member: "me".to_string(),
            members: vec!["me".to_string()],
            threshold: 1,
            self_cosign: true,
        }
    }
}

/// Where a file download stands ([`Event::FileTransfer`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum TransferPhase {
    /// The fetch request went out to the sharer.
    Requested,
    /// Asked the sharer; its answer has not come (no deadline).
    Waiting,
    /// Bytes are moving.
    Progress {
        /// 0..=100.
        percent: u8,
        /// Verified data pieces.
        #[serde(default)]
        held: u32,
        /// The data piece count.
        #[serde(default)]
        of: u32,
    },
    /// Every piece is in; hashing the landed file.
    Verifying,
    /// Stopped by the operator.
    Cancelled,
    /// Landed and verified.
    Done {
        /// The final local path.
        path: String,
    },
    /// Failed — the honest reason.
    Failed {
        /// Human-readable reason.
        reason: String,
    },
}

/// Events broadcast to every attached operator (GUI live-mirror, MCP stream).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// The engine stored a GUI interaction request
    /// (`Command::UiAction`) — the window's live mirror performs it and
    /// publishes a fresh [`UiSnapshot`].
    UiActionRequested {
        /// The requested interaction.
        action: UiAction,
    },
    /// WP4b: a checkpoint block sealed — the summarized history below
    /// `upto` was dropped locally; frontends refresh their chain/status
    /// views and a waiting proposer gets closure.
    CheckpointSealed {
        /// The checkpoint block's height.
        height: u64,
        /// The cut it attests (last folded-in block).
        upto: u64,
    },
    /// WP4b: a pending checkpoint cut went STALE — another block sealed
    /// first, the cut cannot commit anymore; the proposer re-proposes at
    /// the new head.
    CheckpointStale {
        /// The stale checkpoint proposal's id.
        id: ProposalId,
    },
    /// A file download's lifecycle (requester side; [`TransferPhase`]):
    /// kicked off, moving, landed, or failed — what a GUI toasts and
    /// re-reads uploads on.
    FileTransfer {
        /// The share message's stable id.
        id: MessageId,
        /// Where the transfer stands.
        phase: TransferPhase,
    },
    /// A chat message was posted.
    Chat {
        /// The message's stable id.
        id: MessageId,
        /// Sender.
        from: MemberId,
        /// Body.
        body: String,
        /// The channel it files under.
        channel: ChannelRef,
    },
    /// A chat message was deleted (wiped and tombstoned).
    Deleted {
        /// The message's stable id.
        id: MessageId,
        /// Who deleted it.
        by: MemberId,
    },
    /// A member's reaction on a chat message was toggled.
    Reacted {
        /// The message's stable id.
        id: MessageId,
        /// The reaction emoji.
        emoji: String,
        /// Who toggled it.
        by: MemberId,
    },
    /// A seat's mark on a board task changed.
    TaskMarked {
        /// The task id.
        task: String,
        /// Whose mark.
        by: MemberId,
        /// The new mark; `none` = removed.
        mark: board_marks::Mark,
    },
    /// A member confirmed reading chat messages (read receipts) — the newly
    /// recorded ids only.
    Read {
        /// The messages now marked read by `by`.
        ids: Vec<MessageId>,
        /// Who read them.
        by: MemberId,
    },
    /// A shared file became unavailable (its sharer deleted it locally).
    FileRemoved {
        /// The share message's stable id.
        id: MessageId,
        /// The sharer.
        by: MemberId,
    },
    /// A proposal was created.
    Proposed {
        /// The proposal id.
        id: ProposalId,
        /// The surface.
        surface: Surface,
        /// A vote on a request from outside ([`wake::is_external_vote`]).
        #[serde(default)]
        external: bool,
        /// Who this node first learned the proposal from: the local member
        /// on an own proposal, the authenticated wire sender on a peer's
        /// (normally the proposer; on a WP2 catch-up re-serve, the serving
        /// peer). Lets a frontend keep its alert sound for votes somebody
        /// ELSE initiated; duplicates never re-emit.
        by: MemberId,
    },
    /// A proposal gained an approval.
    Approved {
        /// The proposal id.
        id: ProposalId,
        /// Approvals collected.
        have: usize,
        /// Approvals required.
        need: usize,
    },
    /// A proposal reached the threshold and was applied.
    Applied {
        /// The proposal id.
        id: ProposalId,
        /// The surface that changed.
        surface: Surface,
    },
    /// One member declined a proposal that is STILL pending (their decline
    /// is a voice against, not a veto — the threshold stays reachable).
    /// Terminal rejection is [`Event::Rejected`].
    Declined {
        /// The proposal id.
        id: ProposalId,
        /// Who declined.
        by: MemberId,
    },
    /// The proposer pulled the proposal back — terminal, no vote forged.
    Withdrawn {
        /// The proposal id.
        id: ProposalId,
    },
    /// A proposal was rejected for good: enough members declined that
    /// approval can no longer reach the threshold (declines > n − m).
    Rejected {
        /// The proposal id.
        id: ProposalId,
    },
    /// The shared session state changed. Both operators re-read it via
    /// [`Command::ReadSession`]; `scope` tells a mirror how much to
    /// re-render (the run tickers fire every 90 ms — repainting everything
    /// on each tick is the kind of churn that costs focus and scroll state).
    SessionChanged {
        /// How much of the session changed.
        scope: SessionScope,
    },
    /// A poke — emitted on the poker's node (`by` = this seat) as the send
    /// confirmation and on the target's node (`to` = this seat) as the
    /// nudge a GUI toasts and sounds. Never re-emitted on replay.
    Poked {
        /// The poking member.
        by: MemberId,
        /// The poked member.
        to: MemberId,
    },
    /// Enough answers arrived to read a granted deposit.
    VaultReadable {
        /// The version now readable.
        secret_id: String,
    },
    /// The current purse run moved (wizard, panel and MCP see one stand).
    WalletRunProgress {
        /// The run as it stands now.
        run: wallet::WalletRunView,
    },
    /// The purse committed.
    WalletCreated {
        /// Its deposit address.
        address: String,
    },
    /// Scanning stopped (a fork this build cannot read).
    WalletScanPaused {
        /// Why, one line.
        reason: String,
    },
}

/// The reach of a [`Event::SessionChanged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionScope {
    /// Anything could have changed — re-render every mirror.
    Full,
    /// Only the restore run advanced.
    Restore,
    /// Only the founding run advanced.
    Create,
    /// Only the join run advanced.
    Join,
}

/// Errors returned to an operator.
#[derive(Debug, thiserror::Error)]
pub enum MoltError {
    /// The pre-check of text from outside refused ([`check`]).
    #[error("check: {0}")]
    Check(&'static str),
    /// The named proposal does not exist.
    #[error("unknown proposal {0}")]
    UnknownProposal(ProposalId),
    /// A proposal was attempted on an ungated surface (chat, files).
    #[error("{} is ungated - nothing to propose", .0.as_str())]
    NotGated(Surface),
    /// The proposal payload was malformed.
    #[error("bad payload: {0}")]
    BadPayload(String),
    /// An optional surface the charter has not enabled
    /// (`charter_features.md` D7) — selecting or proposing on it is
    /// refused engine-side, the co-equal twin of the nav hiding it.
    #[error("{0}: not enabled")]
    FeatureDisabled(&'static str),
    /// The proposal is already in a terminal state.
    #[error("proposal {0} is already {1}")]
    AlreadyTerminal(ProposalId, ProposalState),
    /// A withdraw by someone other than the recorded proposer.
    #[error("proposal {0}: only the proposer pulls back")]
    NotTheProposer(ProposalId),
    /// A repeated `Approve` in a context without chain governance. This
    /// node contributes exactly ONE real approval — its own; it never
    /// counts invented approvals on behalf of other members. The missing
    /// approvals must come from the members themselves, which takes a
    /// chain-governed republic (real signed m-of-n over the mesh).
    #[error("proposal {0} already carries this node's approval - the others must approve themselves")]
    AlreadyApproved(ProposalId),
    /// A repeated `Decline` by the same member — one voice per member; the
    /// proposal rejects only when enough DISTINCT members decline.
    #[error("proposal {0} already carries this member's decline")]
    AlreadyDeclined(ProposalId),
    /// A settings value failed validation (nothing was stored or written).
    #[error("settings: {0}")]
    Settings(String),
    /// The named workspace is not in the local list.
    #[error("unknown workspace `{0}`")]
    UnknownWorkspace(String),
    /// The command was meant for a workspace that is not the open one.
    #[error("another republic is open")]
    OtherWorkspace,
    /// The workspace is already open (locally or by another process).
    #[error("workspace is busy: {0}")]
    WorkspaceBusy(String),
    /// The workspace is encrypted at rest — decrypt it first.
    #[error("workspace `{0}` is encrypted - decrypt it first")]
    WorkspaceEncrypted(String),
    /// A storage operation failed (I/O, corruption, wrong key, …).
    #[error("storage: {0}")]
    Storage(String),
    /// The named sub-view does not exist on the given surface.
    #[error("surface {0:?} has no view `{1}`")]
    UnknownView(Surface, String),
    /// The chat log has no message with this id.
    #[error("unknown chat message {0}")]
    UnknownMessage(MessageId),
    /// This seat cannot sign the vote it was asked to cast (no signing
    /// key, no chain head, a base still pending): refused instead of
    /// answered like a counted vote.
    #[error("vote not signed: {0}")]
    CannotSign(String),
    /// A topic thread that holds no message on this seat.
    #[error("unknown thread `{0}`")]
    UnknownThread(String),
    /// New speech in a closed thread.
    #[error("thread `{0}` is closed")]
    ThreadClosed(String),
    /// The chat message with this id carries no shared file.
    #[error("message {0} has no shared file")]
    NoFile(MessageId),
    /// The shared file's owner deleted it locally; nothing to download.
    #[error("the shared file at message {0} is no longer available")]
    FileUnavailable(MessageId),
    /// The share aged out of the chat retention window — uploads are
    /// ephemeral exactly like chat, so an expired share is not downloadable.
    #[error("the shared file at message {0} aged out of the chat retention window")]
    FileExpired(MessageId),
    /// A threshold vote deleted the share (`delete_upload.md` D1) - gone for
    /// good, not aged out.
    #[error("the shared file at message {0} was deleted by vote")]
    FileDeleted(MessageId),
    /// A files vote names a share this seat holds neither as a message nor
    /// as a vote's record (a restored device, a pruned log).
    #[error("share is gone here - decline or withdraw this vote")]
    ShareGone,
    /// Only the member who shared a file can remove it.
    #[error("only the member who shared the file at message {0} can remove it")]
    NotYourFile(MessageId),
    /// Only the author of a chat message can delete it (there is no
    /// moderation concept — the same rule every peer enforces on the wire).
    #[error("only the author of message {0} can delete it")]
    NotYourMessage(MessageId),
    /// A restore action arrived in the wrong lifecycle state.
    #[error("restore: {0}")]
    Restore(String),
    /// A founding action was invalid or arrived in the wrong lifecycle state.
    #[error("create: {0}")]
    Create(String),
    /// A join action was invalid or arrived in the wrong lifecycle state.
    #[error("join: {0}")]
    Join(String),
    /// A recovery action was invalid or arrived in the wrong lifecycle state.
    #[error("recover: {0}")]
    Recover(String),
    /// A poke was refused (feature off, unknown target, or self-poke).
    #[error("poke: {0}")]
    Poke(&'static str),
    /// A wiki export was refused (empty wiki, no target, no chain behind a
    /// proof, or one already running).
    #[error("wiki export: {0}")]
    WikiExport(&'static str),
    /// A files export was refused (no target, nothing complete here, or one
    /// already running).
    #[error("files export: {0}")]
    FilesExport(&'static str),
    /// The wiki index is still being built off the actor
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.5/§4.6). Distinct from
    /// [`MoltError::Engine`] on purpose: this is "come back in a moment",
    /// not a fault, and an empty result would be a lie.
    /// The republic cut its history and committed to a shared-memory base
    /// this node does not hold yet (`docs_archive/memory/knowledge_base_scale.md`
    /// §4.9.6). Distinct from an empty wiki on purpose: "nothing here"
    /// would read as if the republic had deleted its knowledge base.
    #[error("the shared memory base is still arriving ({have} of {size} bytes)")]
    WikiBasePending {
        /// Bytes held so far.
        have: u64,
        /// Bytes the commitment names.
        size: u64,
        /// The commitment itself, for the log.
        want: String,
    },
    /// The republic folded its vault into a base this node does not hold
    /// yet: a typed wait, never an empty vault.
    #[error("the vault base is still arriving ({have} of {size} bytes)")]
    VaultBasePending {
        /// Bytes held so far.
        have: u64,
        /// Bytes the commitment names.
        size: u64,
        /// The commitment itself, for the log.
        want: String,
    },
    /// A vault command was refused; one compact reason.
    #[error("vault: {0}")]
    Vault(vault::VaultRefusal),
    /// A wallet command was refused; one compact reason.
    #[error("purse: {0}")]
    Wallet(wallet::WalletRefusal),
    /// A Consulate operation was refused; one compact reason.
    #[error("consulate: {0}")]
    Consulate(consulate::ConsulateRefusal),
    /// A Diplomacy operation was refused; one compact reason.
    #[error("diplomacy: {0}")]
    Diplomacy(diplomacy::DiplomacyRefusal),
    /// The wiki index is still being built off the actor
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.5/§4.6): "come back in a
    /// moment", not a fault - an empty result would be a lie.
    #[error("the wiki index is still building ({done} of {total} documents)")]
    IndexBuilding {
        /// Documents indexed so far.
        done: u64,
        /// Documents in the base.
        total: u64,
    },
    /// This seat is checking a higher head before voting.
    #[error("waiting for blocks from {peer}")]
    ChainLagging {
        /// How far ahead the peers are.
        peers_ahead: u64,
        /// The furthest peer ahead.
        peer: MemberId,
    },
    /// This seat holds as many open proposals as a peer takes from one
    /// proposer: a further one would be dropped by every receiver.
    #[error("{0} open proposals - wait for a seal")]
    OpenProposalsCap(usize),
    /// A branch choice refused (`chain_rescue_plan.md` §8).
    #[error("branch: {0}")]
    Branch(String),
    /// The engine task is gone or did not answer.
    #[error("engine: {0}")]
    Engine(String),
    /// An agent search option or tool while
    /// [`SessionSettings::wiki_agent_search`] is off.
    #[error("agent search is off: [wiki] agent_search")]
    AgentSearchOff,
    /// This seat runs on another device now: nothing this node does
    /// reaches the group.
    #[error("seat evicted - rejoin with a link")]
    SeatEvicted,
    /// N3: the chain anchors this seat on another device; this one waits.
    #[error("seat restored on another device")]
    SeatRestoredElsewhere,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_compare_round_trips_samples_and_a_nullable_difference() {
        let request = serde_json::json!({
            "cmd": "chain_compare", "samples": [{"height": 7, "hash": "abcdef012345"}]
        });
        let cmd: Command = serde_json::from_value(request.clone()).expect("chain_compare command");
        assert_eq!(serde_json::to_value(cmd).expect("command"), request);
        for first in [None, Some(7)] {
            let answer = serde_json::json!({
                "reply": "chain_compared", "first_differs": first, "held_from": 4, "held_to": 9
            });
            let reply: Reply = serde_json::from_value(answer.clone()).expect("chain_compared reply");
            assert_eq!(serde_json::to_value(reply).expect("reply"), answer);
        }
    }

    /// The effect gate's line for no, one and several seats.
    #[test]
    fn the_effects_line_names_the_seats_compactly() {
        let seats = |s: &[&str]| s.iter().map(|m| (*m).to_string()).collect::<Vec<_>>();
        let none = seats(&[]);
        assert_eq!(effects_wait_line(0, &seats(&["c"]), &none), "");
        assert_eq!(effects_wait_line(3, &none, &none), "", "no seat to name");
        assert_eq!(effects_wait_line(1, &seats(&["c"]), &none), "1 effect waits for c");
        assert_eq!(effects_wait_line(3, &seats(&["b", "c"]), &none), "3 effects wait for b, c");
        assert_eq!(effects_wait_line(3, &seats(&["c"]), &seats(&["c"])), "3 effects wait for c - other branch");
        assert_eq!(effects_wait_line(3, &seats(&["b", "c"]), &seats(&["c"])), "3 effects wait for b, c - other branch: c");
        let v = serde_json::to_value(EffectWaiting { effect: GatedEffect::FileForget, id: "x".into(), height: 4 }).expect("json");
        assert_eq!(v, serde_json::json!({ "effect": "file_forget", "id": "x", "height": 4 }));
        let quiet = serde_json::to_value(SessionView::default()).expect("json");
        assert!(quiet.get("effects_wait").is_none(), "absent while nothing waits");
    }

    /// A development build wrote other `proof` values, extra window fields
    /// and an older `stances` shape: all of it decodes, the unknown parts
    /// as their defaults - a workspace never fails to open over them.
    #[test]
    fn a_development_builds_window_and_card_still_decode() {
        let w: AcceptedWindow = serde_json::from_str(
            r#"{"high":7,"bits":[1],"proof":"evidence","restore":"ab","stamp":9,"stamp_seq":3,"born":2}"#,
        )
        .expect("an older dev window decodes");
        assert_eq!((w.high, w.proof), (7, RestoreProof::Unknown));
        let w: AcceptedWindow = serde_json::from_str(r#"{"high":7,"proof":"merge"}"#).expect("current shape");
        assert_eq!(w.proof, RestoreProof::Merge);
        let card = serde_json::json!({
            "surface": "memory", "payload": {}, "approvals": 0, "state": "proposed",
            "stances": {"dora": 5}
        });
        let card: ProposalRecord = serde_json::from_value(card).expect("an older stances shape decodes");
        assert!(card.stances.is_empty());
        let mut fresh = ProposalRecord::new(Surface::Memory, Value::Null, String::new());
        fresh.stances.insert("dora".to_string(), (5, 10));
        let back: ProposalRecord = serde_json::from_value(serde_json::to_value(&fresh).expect("json")).expect("round trip");
        assert_eq!(back.stances, fresh.stances);
    }

    /// `resync_seat` skips by default; the re-fetch is the explicit opt-in.
    #[test]
    fn a_resync_without_give_up_skips() {
        let cmd: Command = serde_json::from_value(serde_json::json!({ "cmd": "resync_seat", "member": "bob" })).expect("decode");
        assert!(matches!(cmd, Command::ResyncSeat { give_up: true, .. }), "{cmd:?}");
        let cmd: Command =
            serde_json::from_value(serde_json::json!({ "cmd": "resync_seat", "member": "bob", "give_up": false })).expect("decode");
        assert!(matches!(cmd, Command::ResyncSeat { give_up: false, .. }), "{cmd:?}");
    }

    /// `remedy` and `held` are additive: absent while empty, and an older
    /// reply without them decodes.
    #[test]
    fn a_held_rows_remedy_and_a_held_vote_are_additive() {
        let row = InboundHeld { member: "bob".into(), remedy: "resync_seat".into(), ..Default::default() };
        let v = serde_json::to_value(&row).expect("json");
        assert_eq!(v["remedy"], "resync_seat");
        let quiet = serde_json::to_value(InboundHeld::default()).expect("json");
        assert!(quiet.get("remedy").is_none(), "absent while empty");
        let old: InboundHeld = serde_json::from_value(serde_json::json!({ "member": "bob" })).expect("older row");
        assert!(old.remedy.is_empty());
        let vote = MemberVote { member: "bob".into(), vote: VoteState::Open, held: true };
        assert_eq!(serde_json::to_value(&vote).expect("json")["held"], true);
        let open = serde_json::to_value(MemberVote { held: false, ..vote }).expect("json");
        assert!(open.get("held").is_none(), "absent while false");
        let old: MemberVote = serde_json::from_value(serde_json::json!({ "member": "bob", "vote": "open" })).expect("older vote");
        assert!(!old.held);
    }

    #[test]
    fn a_run_log_keeps_only_the_newest_lines() {
        let mut run = RunCore::started();
        for i in 0..RUN_LOG_CAP + 10 {
            run.push_log(format!("line {i}"));
        }
        assert_eq!(run.log.len(), RUN_LOG_CAP);
        let newest = format!("line {}", RUN_LOG_CAP + 9);
        assert_eq!(run.log.last(), Some(&newest));
        assert_eq!(run.log.first().map(String::as_str), Some("line 10"));
    }

    // ---- wiki_edit's acknowledgement (E1) --------------------------------

    /// The wire shape has to take BOTH: the bool every caller already
    /// sends, and the code list that acknowledges one warning without
    /// waving through the rest.
    #[test]
    fn allow_warnings_reads_a_bool_or_a_list_of_codes() {
        let all: AllowWarnings = serde_json::from_value(serde_json::json!(true)).expect("bool");
        assert!(all.admits("name_collision") && all.admits("anything"));
        let none: AllowWarnings = serde_json::from_value(serde_json::json!(false)).expect("bool");
        assert!(!none.admits("name_collision"));
        assert_eq!(none, AllowWarnings::default());
        let some: AllowWarnings =
            serde_json::from_value(serde_json::json!(["open_path"])).expect("list");
        assert!(some.admits("open_path") && !some.admits("name_collision"));
        assert_eq!(
            serde_json::to_value(&some).expect("back"),
            serde_json::json!(["open_path"])
        );
        assert_eq!(
            serde_json::to_value(AllowWarnings::NONE).expect("back"),
            serde_json::json!(false),
            "an untouched command still writes the legacy shape"
        );
    }

    /// A pre-E2 caller sends no `repair_links`, and a rename must then
    /// carry its in-links - the default is the SAFE half.
    #[test]
    fn a_wiki_edit_without_repair_links_repairs() {
        let cmd: Command = serde_json::from_value(serde_json::json!({
            "cmd": "wiki_edit",
            "edits": []
        }))
        .expect("the legacy shape loads");
        let Command::WikiEdit { repair_links, allow_warnings, .. } = cmd else {
            panic!("not a wiki_edit");
        };
        assert!(repair_links);
        assert_eq!(allow_warnings, AllowWarnings::NONE);
    }

    // ---- TransportState v4 (N4: the Nostr transport shape) ----------------

    /// A v3-era `transport.state` (no `kind`, no relay fields) must load with
    /// every N4 field at its default — the additive-evolution rule that lets
    /// every pre-N4 workspace open unchanged.
    #[test]
    fn a_v3_transport_state_loads_with_the_n4_fields_defaulted() {
        let v3 = serde_json::json!({
            "version": 3,
            "outbound": {},
            "inbound": {},
            "mls": null,
            "mesh": [],
            "smp_queues": null,
            "identity_sk": [1, 2, 3],
            "nostr_sk": null
        });
        let st: TransportState = serde_json::from_value(v3).expect("v3 state loads");
        assert_eq!(st.kind, None, "no discriminator on a legacy file");
        assert!(st.relays.is_empty());
        assert_eq!(st.rotation_seed, None);
        assert!(st.relay_cursors.is_empty());
        assert_eq!(st.identity_sk, Some(vec![1, 2, 3]));
    }

    /// The v4 fields round-trip, and a default (legacy-shaped) state
    /// serializes WITHOUT the new keys — old-shaped output stays old-shaped.
    #[test]
    fn transport_state_v4_round_trips_and_defaults_stay_invisible() {
        let mut st = TransportState {
            version: TRANSPORT_STATE_VERSION,
            kind: Some(TransportKind::Nostr),
            relays: vec!["wss://relay.example".to_string()],
            rotation_seed: Some(vec![7u8; 32]),
            ..TransportState::default()
        };
        st.relay_cursors.insert("wss://relay.example".to_string(), 1_753_900_000);
        st.relay_walks.insert(
            "wss://relay.example".to_string(),
            RelayWalk { key: "k".to_string(), since: None, until: 1_753_800_000, newest: Some(1_753_900_000) },
        );
        let json = serde_json::to_value(&st).expect("encode");
        let back: TransportState = serde_json::from_value(json).expect("decode");
        assert_eq!(back, st, "v4 fields survive the round trip");

        st.wallet_status.insert("b".to_string(), wallet::ShareStatus::WatchOnly);
        st.wallet_view = Some(vault::SecretBytes(vec![9; 32]));
        let json = serde_json::to_value(&st).expect("encode");
        assert_eq!(json["wallet_status"], serde_json::json!({"b": "watch_only"}));
        let back: TransportState = serde_json::from_value(json).expect("decode");
        assert_eq!(back, st, "the purse's status and view key survive");

        let legacy = serde_json::to_value(TransportState::default()).expect("encode default");
        let obj = legacy.as_object().expect("object");
        for key in ["kind", "relays", "rotation_seed", "relay_cursors", "relay_walks", "wallet_status", "wallet_view"] {
            assert!(
                !obj.contains_key(key),
                "default state must not serialize `{key}` — legacy shape preserved"
            );
        }
    }

    /// A v0.1.4 `transport.state` opens with nothing owed, an owed Welcome
    /// round-trips, and an empty list keeps the old shape.
    #[test]
    fn an_owed_welcome_is_additive_in_the_transport_state() {
        let v014 = serde_json::to_value(TransportState { version: 4, ..TransportState::default() }).expect("encode");
        assert!(!v014.as_object().expect("object").contains_key("rekey_welcomes"));
        let st: TransportState = serde_json::from_value(v014).expect("a v0.1.4 state loads");
        assert!(st.rekey_welcomes.is_empty());
        let owed = TransportState {
            rekey_welcomes: vec![PendingRekeyWelcome {
                member: "b".to_string(),
                to: "ab".repeat(32),
                from: "cd".repeat(32),
                height: 7,
                commit: vec![1, 2],
                stamp: 1_751_000_000,
                welcome: vec![3],
                link_relays: vec!["ws://a.example".to_string()],
                founded_ts: 1,
                block_v2: true,
                rekeyed: Vec::new(),
                held: false,
            }],
            ..TransportState::default()
        };
        let back: TransportState =
            serde_json::from_value(serde_json::to_value(&owed).expect("encode")).expect("decode");
        assert_eq!(back, owed);
    }

    /// Version 4 is the current marker (v4 added `kind`/`relays`/
    /// `rotation_seed`/`relay_cursors`); the storage read gate accepts
    /// `<=` current, so this pin catches an unbumped field addition.
    #[test]
    fn transport_state_version_is_4() {
        assert_eq!(TRANSPORT_STATE_VERSION, 4);
    }

    // ---- Tor connectivity test (the honest ladder) ------------------------

    /// The rung vocabulary is a CONTRACT: the GUI's copy and the MCP tool
    /// description are both keyed on these exact strings, and `as_str` must
    /// never drift from the serde tag (a mismatch would show one surface a
    /// state the other cannot name).
    #[test]
    fn tor_test_state_keys_match_the_wire_tags() {
        for state in [
            TorTestState::Idle,
            TorTestState::Testing,
            TorTestState::Off,
            TorTestState::Misconfigured,
            TorTestState::NoProxy,
            TorTestState::ProxyOnly,
            TorTestState::NoTarget,
            TorTestState::CircuitFailed,
            TorTestState::Circuit,
        ] {
            let json = serde_json::to_string(&state).expect("serialize");
            assert_eq!(
                json,
                format!("\"{}\"", state.as_str()),
                "as_str drifted from the serde tag for {state:?}"
            );
        }
        // exactly ONE state means "Tor works" — the whole point of the ladder
        assert!(TorTestState::ProxyOnly != TorTestState::Circuit);
        assert!(TorTestState::CircuitFailed != TorTestState::Circuit);
    }

    /// A fresh session has never probed Tor — and an older reader meeting a
    /// view without the field lands in exactly that state (additive-only).
    #[test]
    fn a_fresh_session_has_no_tor_verdict() {
        let sv = SessionView::default();
        assert_eq!(sv.tor_test, TorTest::default());
        assert_eq!(sv.tor_test.state, TorTestState::Idle);
        let old: SessionView = serde_json::from_value(
            serde_json::to_value(&sv)
                .expect("to value")
                .as_object_mut()
                .map(|m| {
                    m.remove("tor_test");
                    serde_json::Value::Object(m.clone())
                })
                .expect("object"),
        )
        .expect("a view without tor_test still reads");
        assert_eq!(old.tor_test.state, TorTestState::Idle);
    }

    // ---- AcceptedWindow (delivery guarantee §4.2) -------------------------

    #[test]
    fn accepted_window_keeps_early_history_local() {
        let local = serde_json::json!({
            "high": 5, "chain_high": 4, "early": [[7, 9, 12]]
        });
        let w: AcceptedWindow = serde_json::from_value(local.clone()).expect("local");
        assert_eq!(serde_json::to_value(&w).expect("stored"), local);
        assert_eq!(serde_json::to_value(w.for_sheet()).expect("sheet"), serde_json::json!({"high": 5}));
        assert!(!w.is_accepted(9));
    }

    #[test]
    fn accepted_window_joins_only_the_range_even_at_a_large_distance() {
        let mut w = AcceptedWindow::default();
        w.accept(100);
        w.accept_range(7, 64);
        assert!((7..=64).all(|s| w.is_accepted(s)));
        assert!(!w.is_accepted(6) && !w.is_accepted(65) && w.is_accepted(100));
        w.accept_range(102, 1 << 40);
        assert_eq!(w.high, 1 << 40);
        assert!((w.high - ACCEPT_WINDOW_BITS..=w.high).all(|s| w.is_accepted(s)));
    }

    /// Basics: nothing accepted at birth; a fresh seq accepts once and dups
    /// after; a forward jump marks the previous high as accepted below it.
    #[test]
    fn accepted_window_accepts_once_and_marks_the_old_high() {
        let mut w = AcceptedWindow::default();
        assert!(!w.is_accepted(1), "nothing accepted at birth");
        assert!(w.accept(5), "first sight is fresh");
        assert!(!w.accept(5), "the high itself dups");
        assert!(w.accept(9), "forward jump is fresh");
        assert!(w.is_accepted(5), "the old high stays accepted after the jump");
        assert!(!w.is_accepted(7), "an unseen seq between marks is not accepted");
        assert!(w.accept(7), "an in-window fill is fresh");
        assert!(!w.accept(7), "and dups after");
        assert!(!w.is_accepted(6), "its neighbors stay unaccepted");
        assert!(!w.is_accepted(10), "above the high is never accepted");
    }

    /// Aging: seqs pushed below the window read as accepted (conservative —
    /// W is large against the resend cadence), and `accept` refuses them.
    #[test]
    fn accepted_window_ages_out_below_the_window() {
        let mut w = AcceptedWindow::default();
        assert!(w.accept(1));
        assert!(w.accept(2 + ACCEPT_WINDOW_BITS), "jump the window forward");
        assert!(w.is_accepted(1), "aged out reads as accepted");
        assert!(!w.accept(1), "and cannot be re-accepted");
        // seq 2 sits exactly at the window's edge (offset = W - 1): its mark
        // survived the shift as a real bit — but it was never accepted
        assert!(!w.is_accepted(2), "the oldest in-window seq is honest");
        assert!(w.accept(2), "and still fillable");
    }

    /// Shifts across word boundaries (1, 63, 64, 65) keep every mark exact.
    #[test]
    fn accepted_window_shifts_keep_marks_across_word_boundaries() {
        for step in [1u64, 63, 64, 65, 127, 128] {
            let mut w = AcceptedWindow::default();
            let mut expected = Vec::new();
            let mut seq = 1;
            for _ in 0..6 {
                assert!(w.accept(seq), "fresh at step {step}");
                expected.push(seq);
                seq += step;
            }
            for &s in &expected {
                assert!(w.is_accepted(s), "seq {s} survives shifting by {step}");
            }
            // spot-check unseen neighbors stay unaccepted (in-window only)
            if step > 1 {
                assert!(
                    !w.is_accepted(expected[4] + 1),
                    "unseen neighbor at step {step} stays unaccepted"
                );
            }
        }
    }

    /// A jump wider than the whole window wipes every mark (all below read
    /// as aged-accepted) — no stale bit may survive under a new offset.
    #[test]
    fn accepted_window_survives_a_jump_wider_than_itself() {
        let mut w = AcceptedWindow::default();
        for s in 1..=10 {
            assert!(w.accept(s));
        }
        let far = 10 + 3 * ACCEPT_WINDOW_BITS;
        assert!(w.accept(far));
        assert_eq!(w.high, far);
        assert!(w.is_accepted(10), "below the window: aged-accepted");
        // everything inside the fresh window is honestly unaccepted
        assert!(!w.is_accepted(far - 1));
        assert!(!w.is_accepted(far - ACCEPT_WINDOW_BITS + 1));
    }

    /// G7: `prev_seq` is wire/log-ADDITIVE — zero (legacy, chain start, or a
    /// pre-G7 writer) serializes away so every existing byte fixture, log
    /// frame and hash stays identical; a chained value round-trips; and a
    /// pre-G7 envelope without the field parses to the unordered default.
    #[test]
    fn prev_seq_is_byte_invisible_at_zero_and_roundtrips_otherwise() {
        let env = |prev| EventEnvelope {
            seq: 7,
            ts: 1,
            by: "a".to_string(),
            body: WorkspaceEvent::MemberJoined { member: "b".to_string() },
            prev_seq: prev,
        };
        let legacy = serde_json::to_string(&env(0)).expect("json");
        assert!(
            !legacy.contains("prev_seq"),
            "zero serializes away — pre-G7 bytes stay identical: {legacy}"
        );
        let chained = serde_json::to_string(&env(5)).expect("json");
        assert!(chained.contains("\"prev_seq\":5"), "a chain value travels: {chained}");
        let back: EventEnvelope = serde_json::from_str(&chained).expect("parse");
        assert_eq!(back.prev_seq, 5);
        let old: EventEnvelope = serde_json::from_str(&legacy).expect("parse legacy");
        assert_eq!(old.prev_seq, 0, "a pre-G7 envelope reads as unordered");
    }

    /// E7 review finding 2: `seq 0` is not a valid log seq (logs start at 1),
    /// and a crafted envelope carrying it must be a plain duplicate-reject —
    /// never the `high - 1 - seq` underflow panic that would kill the engine
    /// actor (workspace profiles set overflow-checks).
    #[test]
    fn accepted_window_rejects_seq_zero_without_panicking() {
        let mut w = AcceptedWindow::default();
        assert!(!w.accept(0), "seq 0 on a fresh window is rejected, not a panic");
        assert!(w.accept(1), "real seqs still work");
        assert!(!w.accept(0), "seq 0 with a high set is still rejected");
        assert!(!w.is_accepted(0), "and never reads as accepted");
    }

    /// Serde-additivity: an old `transport.state` (no `accepted`, empty
    /// `bits`) deserializes to a working window.
    #[test]
    fn accepted_window_tolerates_missing_fields() {
        let w: AcceptedWindow =
            serde_json::from_str("{\"high\":7}").expect("short form parses");
        assert!(w.is_accepted(7));
        assert!(!w.is_accepted(6), "no bits = nothing marked below the high");
        let ts: TransportState = serde_json::from_str("{\"version\":2}")
            .expect("an old transport.state parses");
        assert!(ts.accepted.is_empty(), "additive default");
    }

    /// The single source of truth for the "which network am I on" display
    /// label: only a configured "tor" reads as tor; "none", the retired
    /// "nym", and any unknown value read as "none" (they never dial — an
    /// unknown network fails the dialer resolution closed). The retired
    /// value cannot reach a running node any more, but the LABEL keeps
    /// answering for it: a display that panics on old data is worse than
    /// one that tells the truth about it.
    #[test]
    fn effective_net_label_maps_only_tor_to_tor() {
        assert_eq!(effective_net_label("tor"), "tor");
        assert_eq!(effective_net_label("none"), "none");
        assert_eq!(effective_net_label("nym"), "none");
        assert_eq!(effective_net_label("garbage"), "none");
        assert_eq!(effective_net_label(""), "none");
    }

    /// Every Reply variant must serialize (the MCP surface renders replies
    /// as JSON text): the internally-tagged repr cannot hold a bare
    /// sequence, so the list replies must stay struct variants.
    #[test]
    fn every_reply_variant_serializes_to_json() {
        let replies = [
            Reply::Ack,
            Reply::Proposed {
                id: ProposalId(1),
                warnings: Vec::new(),
                channel: ChannelRef::Patch { id: ProposalId(1) },
                repaired: Vec::new(),
                minted: Vec::new(),
            },
            Reply::Proposals { proposals: vec![], total: 0, next_cursor: None },
            Reply::Members { members: vec![] },
            Reply::Uploads { uploads: vec![] },
            Reply::Session(Box::default()),
            Reply::Chain { blocks: vec![], diverged: vec![], stale_signers: vec![] },
        ];
        for r in replies {
            let json = serde_json::to_string(&r);
            assert!(json.is_ok(), "reply failed to serialize: {r:?} → {json:?}");
        }
    }

    #[test]
    fn invite_roundtrip_and_rejects() {
        let inv = InviteInfo {
            republic: "Chess Club".to_string(),
            threshold: 2,
            members: 3,
            inviter: "walter".to_string(),
            ticket: "k9x2m4q7aa".to_string(),
        };
        let link = inv.render();
        assert_eq!(link, "molt://invite/Chess-Club/2of3/walter/k9x2m4q7aa");
        assert_eq!(InviteInfo::parse(&link), Some(inv.clone()));

        // a real founding link appends a transport-handover segment after the
        // ticket (molt_engine::FoundingInvite); the preview ignores it
        assert_eq!(
            InviteInfo::parse("molt://invite/Chess-Club/2of3/walter/k9x2m4q7aa/deadbeef"),
            Some(inv)
        );

        for bad in [
            "",
            "molt://invite/",
            "smp://not-an-invite",
            "molt://invite/X/3of2/w/abcdefgh", // threshold > members
            "molt://invite/X/2of3/w/ab",       // ticket too short
        ] {
            assert_eq!(InviteInfo::parse(bad), None, "should reject `{bad}`");
        }
    }

    /// BYTE-IDENTITY PIN — `molt-roster-v4`: the third anchor (N1), the
    /// relay pool and a length-prefixed `ws_id` (R3).
    /// Layout: tag ‖ ws_id ‖ m ‖ n ‖ per member (le32-len name ‖ le32-len
    /// identity_pk ‖ le32-len nostr_pk) ‖ le32-len agenda. The digest was
    /// computed INDEPENDENTLY of this codebase (python hashlib over the
    /// specified layout) — if this test disagrees with the implementation,
    /// the implementation is wrong, not the fixture. Changing the layout
    /// means a NEW version tag and a new independently-computed fixture.
    #[test]
    fn roster_canonical_bytes_v4_binds_anchor_pool_and_id_byte_exactly() {
        use sha2::Digest;
        let table = vec![
            MemberIdentity {
                member: "ada".to_string(),
                identity_pk: "aa".repeat(32),
                nostr_pk: "cc".repeat(32),
                vault_pk: String::new(),
            },
            MemberIdentity {
                member: "bob".to_string(),
                identity_pk: "bb".repeat(32),
                nostr_pk: "dd".repeat(32),
                vault_pk: String::new(),
            },
        ];
        let bytes = roster_canonical_bytes("f00", 2, 3, &table, "charter", &[], None);
        assert!(bytes.starts_with(b"molt-roster-v4\0"), "version tag bumped");
        assert_eq!(bytes.len(), 329, "fixture length");
        assert_eq!(
            hex::encode(sha2::Sha256::digest(&bytes)),
            "471faf57994f951dbbb7c57811122b296cdff8885ad41d0323997c5ea795116e",
            "independently computed byte-identity fixture"
        );
        // v4: the RELAY POOL is inside the signed bytes. A founder cannot seal
        // a pool different from the one everybody ratified.
        let pooled = roster_canonical_bytes(
            "f00",
            2,
            3,
            &table,
            "charter",
            &["wss://a.example".to_string(), "wss://b.example".to_string()],
            None,
        );
        assert_ne!(pooled, bytes, "the pool changes what every member signs");
        assert_eq!(pooled.len(), 367, "fixture length with two relays");
        assert_eq!(
            hex::encode(sha2::Sha256::digest(&pooled)),
            "035242b703cbeaaf5907f5bf7788fc919887b8cb43d9478ab3e9394a5847a625",
            "independently computed byte-identity fixture (pool)"
        );
        // …and the pool ORDER is part of the agreement: the order IS the dial
        // priority, so two orderings are two different pools, not one sorted
        assert_ne!(
            pooled,
            roster_canonical_bytes(
                "f00",
                2,
                3,
                &table,
                "charter",
                &["wss://b.example".to_string(), "wss://a.example".to_string()],
                None,
            ),
            "relay order is signed, not normalized away"
        );
        // INJECTIVITY: an uncounted member run collides once a field follows
        // the agenda. These two tables differ in every meaningful way and must
        // never share a byte form — they DID before the member count.
        assert_ne!(
            roster_canonical_bytes(
                "f00",
                2,
                3,
                &[MemberIdentity {
                    member: "ada".to_string(),
                    identity_pk: "\u{9}".to_string(),
                    nostr_pk: String::new(),
                    vault_pk: String::new(),
                }],
                "",
                &[],
                None,
            ),
            roster_canonical_bytes("f00", 2, 3, &[], "ada", &["\0\0\0\0\0\0\0\0\0".to_string()], None),
        );
        // v4 also length-prefixes ws_id, so the id/rule boundary is
        // self-delimiting: these two differ, and under v3 their prefixes
        // overlapped
        assert_ne!(
            roster_canonical_bytes("ab", 1, 2, &table, "charter", &[], None),
            roster_canonical_bytes("a", b'b', 1, &table, "charter", &[], None),
        );
        // the third anchor is inside the signed bytes: changing ONLY a
        // nostr_pk changes what every member signs
        let mut changed = table.clone();
        changed[0].nostr_pk = "dd".repeat(32);
        assert_ne!(bytes, roster_canonical_bytes("f00", 2, 3, &changed, "charter", &[], None));
        // a legacy (empty) nostr_pk still length-prefixes as 0 — no special
        // casing that could collide two different rosters onto one byte form
        let mut legacy = table.clone();
        legacy[0].nostr_pk = String::new();
        let legacy_bytes = roster_canonical_bytes("f00", 2, 3, &legacy, "charter", &[], None);
        assert_eq!(legacy_bytes.len(), 329 - 64);
        assert_ne!(legacy_bytes, bytes);
    }

    /// Only the surfaces with a real engine behind them read as
    /// implemented (field report v0.0.2, N4); the rest stay listed and
    /// gated, but a client can tell them apart.
    #[test]
    fn only_the_built_surfaces_read_as_implemented() {
        // these two have their switches
        let switched = |s: &Surface| matches!(s, Surface::Consulate | Surface::Diplomacy);
        let real: Vec<Surface> = Surface::ALL.into_iter().filter(|s| s.is_implemented() && !switched(s)).collect();
        assert_eq!(
            real,
            vec![
                Surface::Organization,
                Surface::Chat,
                Surface::Memory,
                Surface::Quests,
                Surface::Vault,
                Surface::Wallet,
                Surface::Files
            ]
        );
    }

    /// An empty `vault_pk` keeps the pre-vault wire shape: old wire frames,
    /// old snapshot files and every byte fixture stay identical.
    #[test]
    fn member_identity_without_vault_pk_serializes_as_before() {
        let id = MemberIdentity {
            member: "a".to_string(),
            identity_pk: "aa".repeat(32),
            nostr_pk: "cc".repeat(32),
            vault_pk: String::new(),
        };
        let before = format!(
            r#"{{"member":"a","identity_pk":"{}","nostr_pk":"{}"}}"#,
            "aa".repeat(32),
            "cc".repeat(32)
        );
        assert_eq!(serde_json::to_string(&id).expect("serializes"), before);
        let back: MemberIdentity = serde_json::from_str(&before).expect("old shape decodes");
        assert_eq!(back, id);
        let keyed = MemberIdentity { vault_pk: "ee".repeat(32), ..id };
        let round: MemberIdentity =
            serde_json::from_str(&serde_json::to_string(&keyed).expect("serializes")).expect("decodes");
        assert_eq!(round, keyed);
    }

    /// The v4 and v5 pins hold with the new field present and empty.
    #[test]
    fn roster_bytes_are_unchanged_by_the_vault_pk_field() {
        use sha2::Digest;
        let table = vec![
            MemberIdentity {
                member: "ada".to_string(),
                identity_pk: "aa".repeat(32),
                nostr_pk: "cc".repeat(32),
                vault_pk: String::new(),
            },
            MemberIdentity {
                member: "bob".to_string(),
                identity_pk: "bb".repeat(32),
                nostr_pk: "dd".repeat(32),
                vault_pk: String::new(),
            },
        ];
        let v4 = roster_canonical_bytes("f00", 2, 3, &table, "charter", &[], None);
        assert_eq!(
            hex::encode(sha2::Sha256::digest(&v4)),
            "471faf57994f951dbbb7c57811122b296cdff8885ad41d0323997c5ea795116e"
        );
        let features = vec!["memory".to_string(), "wallet".to_string()];
        let v5 = roster_canonical_bytes("f00", 1, 1, &table[..1], "charter", &[], Some(&features));
        assert!(v5.starts_with(b"molt-roster-v5\0"));
        assert_eq!(v5.len(), 15 + 7 + 2 + 4 + 7 + 68 + 68 + 11 + 4 + 4 + 10 + 10);
    }

    fn keyed_table() -> Vec<MemberIdentity> {
        vec![
            MemberIdentity {
                member: "a".to_string(),
                identity_pk: "aa".repeat(32),
                nostr_pk: "cc".repeat(32),
                vault_pk: "ee".repeat(32),
            },
            MemberIdentity {
                member: "b".to_string(),
                identity_pk: "bb".repeat(32),
                nostr_pk: "dd".repeat(32),
                vault_pk: "ff".repeat(32),
            },
        ]
    }

    /// BYTE-IDENTITY PIN - `molt-roster-v6`: v5 plus each seat's `vault_pk`
    /// as the fourth field of its member run (vault spec §6).
    #[test]
    fn roster_v6_byte_pin() {
        let table = keyed_table();
        let features = vec!["vault".to_string()];
        let bytes = roster_canonical_bytes("f00", 2, 4, &table, "charter", &[], Some(&features));
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).expect("small").to_le_bytes());
            out.extend_from_slice(b);
        };
        let mut want = Vec::new();
        want.extend_from_slice(b"molt-roster-v6\0");
        put(&mut want, b"f00");
        want.push(2);
        want.push(4);
        want.extend_from_slice(&2u32.to_le_bytes());
        for m in &table {
            put(&mut want, m.member.as_bytes());
            put(&mut want, m.identity_pk.as_bytes());
            put(&mut want, m.nostr_pk.as_bytes());
            put(&mut want, m.vault_pk.as_bytes());
        }
        put(&mut want, b"charter");
        want.extend_from_slice(&0u32.to_le_bytes());
        want.extend_from_slice(&1u32.to_le_bytes());
        put(&mut want, b"vault");
        assert_eq!(bytes, want, "independently recomputed v6 layout");
        use sha2::Digest;
        assert_eq!(
            hex::encode(sha2::Sha256::digest(&bytes)),
            "e0d3bd9b5f8e9c89f439c2a5b662d9b9edd5d1e9eb96dec2e4b78e1a8630fa3f"
        );
    }

    /// The vault key is its own length-prefixed field: moving bytes
    /// between it and a neighbour changes the table, and a changed key
    /// changes what every member signs.
    #[test]
    fn roster_v6_separates_the_vault_field() {
        let features = vec!["vault".to_string()];
        let table = keyed_table();
        let bytes = roster_canonical_bytes("f00", 2, 4, &table, "charter", &[], Some(&features));
        let mut shifted = table.clone();
        shifted[0].nostr_pk = format!("{}e", "cc".repeat(32));
        shifted[0].vault_pk = format!("{}e", "ee".repeat(31));
        assert_eq!(
            format!("{}{}", shifted[0].nostr_pk, shifted[0].vault_pk),
            format!("{}{}", table[0].nostr_pk, table[0].vault_pk),
            "the same bytes, split differently"
        );
        assert_ne!(
            bytes,
            roster_canonical_bytes("f00", 2, 4, &shifted, "charter", &[], Some(&features))
        );
        let mut swapped = table.clone();
        swapped[1].vault_pk = "01".repeat(32);
        assert_ne!(
            bytes,
            roster_canonical_bytes("f00", 2, 4, &swapped, "charter", &[], Some(&features))
        );
        // one key present already bumps the tag
        let mut one = table;
        one[1].vault_pk = String::new();
        assert!(roster_canonical_bytes("f00", 2, 4, &one, "charter", &[], Some(&features))
            .starts_with(b"molt-roster-v6\0"));
    }

    /// A table without vault keys stays v5 (and v4) byte-identically, even
    /// when the feature set names the vault (the live mock republics).
    #[test]
    fn vaultless_roster_stays_v5_byte_identical() {
        let mut table = keyed_table();
        for m in &mut table {
            m.vault_pk = String::new();
        }
        let features = vec!["vault".to_string()];
        let bytes = roster_canonical_bytes("f00", 2, 4, &table, "charter", &[], Some(&features));
        assert!(bytes.starts_with(b"molt-roster-v5\0"));
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).expect("small").to_le_bytes());
            out.extend_from_slice(b);
        };
        let mut want = Vec::new();
        want.extend_from_slice(b"molt-roster-v5\0");
        put(&mut want, b"f00");
        want.push(2);
        want.push(4);
        want.extend_from_slice(&2u32.to_le_bytes());
        for m in &table {
            put(&mut want, m.member.as_bytes());
            put(&mut want, m.identity_pk.as_bytes());
            put(&mut want, m.nostr_pk.as_bytes());
        }
        put(&mut want, b"charter");
        want.extend_from_slice(&0u32.to_le_bytes());
        want.extend_from_slice(&1u32.to_le_bytes());
        put(&mut want, b"vault");
        assert_eq!(bytes, want);
        assert!(roster_canonical_bytes("f00", 2, 4, &table, "charter", &[], None)
            .starts_with(b"molt-roster-v4\0"));
    }

    /// The Consulate is the last surface: a charter feature no founding
    /// ratifies, read as implemented once the build switches it on.
    #[test]
    fn the_consulate_is_enabled_by_a_vote_only() {
        let c = Surface::Consulate;
        assert_eq!((Surface::ALL.get(7), c.as_str(), Surface::parse("consulate")), (Some(&c), "consulate", Some(c)));
        assert_eq!(crate::chain::CONSULATE_FEATURE, c.as_str());
        assert!(c.is_gated() && c.is_charter_feature() && !c.is_founding_feature());
        assert_eq!(c.is_implemented(), crate::chain::CONSULATE_READY);
        assert_eq!(c.views().iter().map(|(k, _)| *k).collect::<Vec<_>>(), ["requests", "customers", "bots", "keys", "proposals"]);
        assert!(!Surface::CHECKPOINT_V7_SURFACES.contains(&c) && !Surface::LEGACY_FEATURES.contains(&c.as_str()));
        let keys = ["consulate".to_string()];
        let refused = Err("consulate: enable it by a later vote".to_string());
        assert_eq!(canonical_features(&keys), refused.clone());
        assert_eq!(verify_canonical_features(&keys), refused.map(|_: Vec<String>| ()));
        for s in Surface::ALL.into_iter().filter(|s| *s != c && *s != Surface::Diplomacy) {
            assert_eq!(s.is_founding_feature(), s.is_charter_feature(), "{s:?}");
        }
    }

    /// Bots are no surface of their own and need a later vote.
    #[test]
    fn bots_are_enabled_by_a_vote_only() {
        use crate::chain::{CONSULATE_BOTS_CAP, CONSULATE_BOTS_FEATURE};
        assert_eq!((CONSULATE_BOTS_FEATURE, CONSULATE_BOTS_CAP), ("consulate-bots", "molt-consulate-bots-v1"));
        assert_eq!(Surface::parse(CONSULATE_BOTS_FEATURE), None);
        let refused = Err("consulate-bots: enable it by a later vote".to_string());
        assert_eq!(canonical_features(&[CONSULATE_BOTS_FEATURE.to_string()]), refused);
    }

    /// Diplomacy comes last and is ratified by no founding either.
    #[test]
    fn diplomacy_is_enabled_by_a_vote_only() {
        use crate::diplomacy::{DIPLOMACY_CAP, DIPLOMACY_FEATURE, DIPLOMACY_READY};
        let d = Surface::Diplomacy;
        assert_eq!((Surface::ALL.last(), d.as_str(), Surface::parse("diplomacy")), (Some(&d), "diplomacy", Some(d)));
        assert_eq!(DIPLOMACY_FEATURE, d.as_str());
        assert_eq!(DIPLOMACY_CAP, "molt-diplomacy-v1");
        assert!(d.is_gated() && d.is_charter_feature() && !d.is_founding_feature());
        assert_eq!(d.is_implemented(), DIPLOMACY_READY);
        assert_eq!(d.views().iter().map(|(k, _)| *k).collect::<Vec<_>>(), ["inbox", "outbox", "talks", "proposals", "contacts"]);
        assert!(!Surface::CHECKPOINT_V7_SURFACES.contains(&d) && !Surface::LEGACY_FEATURES.contains(&d.as_str()));
        let keys = ["diplomacy".to_string()];
        let refused = Err("diplomacy: enable it by a later vote".to_string());
        assert_eq!(canonical_features(&keys), refused.clone());
        assert_eq!(verify_canonical_features(&keys), refused.map(|_: Vec<String>| ()));
    }

    /// A build whose walk refuses a feature's chain must not open the folder.
    #[test]
    fn the_newest_version_follows_the_switches() {
        use crate::chain::{CONSULATE_BOTS_READY, CONSULATE_READY};
        let of = |consulate, diplomacy| storage_version_newest(consulate, diplomacy, false);
        assert_eq!([of(false, false), of(true, false), of(false, true), of(true, true)], [8, 9, 10, 10]);
        assert_eq!(storage_version_newest(true, true, true), 11);
        assert_eq!(STORAGE_VERSION_NEWEST, storage_version_newest(CONSULATE_READY, crate::diplomacy::DIPLOMACY_READY, CONSULATE_BOTS_READY));
    }

    /// Shared Files is the seventh surface and a CORE one: never a feature
    /// key, gated (persist/unpersist are votes), its temporary and
    /// persistent tables plus the three outcome views — and the uploads
    /// table that used to live under Organization.
    #[test]
    fn shared_files_is_a_core_gated_surface_with_the_two_upload_views() {
        assert_eq!(Surface::ALL.get(6), Some(&Surface::Files));
        assert_eq!(Surface::Files.as_str(), "files");
        assert_eq!(Surface::parse("files"), Some(Surface::Files));
        assert!(!Surface::Files.is_charter_feature());
        assert!(Surface::Files.is_gated());
        assert_eq!(
            Surface::Files.views().iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            ["uploads", "persistent", "pending", "accepted", "declined"]
        );
        assert_eq!(Surface::Files.default_view(), "uploads");
        assert!(
            !Surface::Organization.views().iter().any(|(k, _)| *k == "uploads"),
            "the uploads view moved out of Organization"
        );
        assert_eq!(
            canonical_features(&["files".to_string()]),
            Err("files is always on".to_string())
        );
        assert!(!Surface::LEGACY_FEATURES.contains(&"files"));
    }

    /// BYTE-IDENTITY PIN — `molt-roster-v5`: the ratified FEATURE SET
    /// (`charter_features.md` D2). The expected bytes are recomputed
    /// INDEPENDENTLY, field by field — when this goes red the diff says
    /// which field moved. The conditional rule is load-bearing: `None`
    /// must stay byte-identical to v4 (the v4 pin above proves that), and
    /// `Some([])` must be a DIFFERENT table than `None`.
    /// B7: the lock is one more feature key - accepted, sorted like any
    /// other, carried in the roster-v5 feature run (layout and tag
    /// unchanged; a table without it keeps its bytes).
    #[test]
    fn the_lock_is_a_feature_key_in_the_unchanged_v5_layout() {
        let lock = crate::chain::CHAIN_LOCK_FEATURE.to_string();
        let keys = canonical_features(&["memory".to_string(), lock.clone()]).expect("known keys");
        assert_eq!(keys, vec![lock.clone(), "memory".to_string()]);
        verify_canonical_features(&keys).expect("canonical");
        let table = [MemberIdentity {
            member: "alice".to_string(),
            identity_pk: "aa".repeat(32),
            nostr_pk: "cc".repeat(32),
            vault_pk: String::new(),
        }];
        let plain = roster_canonical_bytes("f00", 1, 1, &table, "charter", &[], Some(&["memory".to_string()]));
        let locked = roster_canonical_bytes("f00", 1, 1, &table, "charter", &[], Some(&keys));
        assert!(locked.starts_with(b"molt-roster-v5\0") && plain.starts_with(b"molt-roster-v5\0"));
        assert_eq!(locked.len(), plain.len() + 4 + lock.len(), "one more length-prefixed key, nothing else");
    }

    #[test]
    fn roster_canonical_bytes_v5_binds_the_feature_set() {
        let table = vec![MemberIdentity {
            member: "ada".to_string(),
            identity_pk: "aa".repeat(32),
            nostr_pk: "cc".repeat(32),
            vault_pk: String::new(),
        }];
        let features = vec!["memory".to_string(), "wallet".to_string()];
        let bytes =
            roster_canonical_bytes("f00", 1, 1, &table, "charter", &[], Some(&features));
        assert!(bytes.starts_with(b"molt-roster-v5\0"), "presence bumps the tag");

        // the independent recomputation
        let mut want = Vec::new();
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(b);
        };
        want.extend_from_slice(b"molt-roster-v5\0");
        put(&mut want, b"f00");
        want.push(1);
        want.push(1);
        want.extend_from_slice(&1u32.to_le_bytes());
        put(&mut want, b"ada");
        put(&mut want, "aa".repeat(32).as_bytes());
        put(&mut want, "cc".repeat(32).as_bytes());
        put(&mut want, b"charter");
        want.extend_from_slice(&0u32.to_le_bytes()); // relay run, empty
        want.extend_from_slice(&2u32.to_le_bytes()); // feature run
        put(&mut want, b"memory");
        put(&mut want, b"wallet");
        assert_eq!(bytes, want, "independently recomputed v5 layout");

        // the feature set changes what every member signs
        let other = vec!["memory".to_string()];
        assert_ne!(
            bytes,
            roster_canonical_bytes("f00", 1, 1, &table, "charter", &[], Some(&other)),
        );
        // an explicitly empty selection is NOT the legacy absence
        assert_ne!(
            roster_canonical_bytes("f00", 1, 1, &table, "charter", &[], Some(&[])),
            roster_canonical_bytes("f00", 1, 1, &table, "charter", &[], None),
            "Some([]) and None must never share a byte form"
        );
        // and the feature run cannot be absorbed by the relay run (injectivity)
        assert_ne!(
            roster_canonical_bytes(
                "f00",
                1,
                1,
                &table,
                "charter",
                &["memory".to_string()],
                Some(&[]),
            ),
            roster_canonical_bytes(
                "f00",
                1,
                1,
                &table,
                "charter",
                &[],
                Some(&["memory".to_string()]),
            ),
        );
    }

    #[test]
    fn roster_canonical_bytes_are_stable_and_field_separated() {
        let table = vec![
            MemberIdentity {
                member: "petra".to_string(),
                identity_pk: "aa".repeat(32),
                nostr_pk: "cc".repeat(32),
                vault_pk: String::new(),
            },
            MemberIdentity {
                member: "walter".to_string(),
                identity_pk: "bb".repeat(32),
                nostr_pk: "dd".repeat(32),
                vault_pk: String::new(),
            },
        ];
        let a = roster_canonical_bytes("f00", 2, 3, &table, "charter", &[], None);
        assert_eq!(a, roster_canonical_bytes("f00", 2, 3, &table, "charter", &[], None));
        // any changed field changes the bytes
        assert_ne!(a, roster_canonical_bytes("f01", 2, 3, &table, "charter", &[], None));
        assert_ne!(a, roster_canonical_bytes("f00", 3, 3, &table, "charter", &[], None));
        assert_ne!(a, roster_canonical_bytes("f00", 2, 3, &table[..1], "charter", &[], None));
        // the ratified agenda is bound: a changed charter changes the bytes
        assert_ne!(a, roster_canonical_bytes("f00", 2, 3, &table, "other", &[], None));
        assert_ne!(a, roster_canonical_bytes("f00", 2, 3, &table, "", &[], None));
        // length prefixes prevent name/pk boundary games
        let shifted = vec![MemberIdentity {
            member: "petraa".to_string(),
            identity_pk: format!("a{}", "a".repeat(63)),
            nostr_pk: String::new(),
            vault_pk: String::new(),
        }];
        let plain = vec![MemberIdentity {
            member: "petra".to_string(),
            identity_pk: format!("aa{}", "a".repeat(62)),
            nostr_pk: String::new(),
            vault_pk: String::new(),
        }];
        assert_ne!(
            roster_canonical_bytes("f00", 1, 1, &shifted, "", &[], None),
            roster_canonical_bytes("f00", 1, 1, &plain, "", &[], None)
        );
    }

    #[test]
    fn event_envelope_roundtrips_and_unknown_variants_fall_back_raw() {
        let env = EventEnvelope { prev_seq: 0,
            seq: 7,
            ts: 1_751_700_000,
            by: "mithra".to_string(),
            body: WorkspaceEvent::ChatReacted {
                index: 3,
                id: None,
                emoji: "🔥".to_string(),
                by: "mithra".to_string(),
                op: None,
            },
        };
        let wire = serde_json::to_string(&env).expect("encode");
        let back: EventEnvelope = serde_json::from_str(&wire).expect("decode");
        assert_eq!(back, env);

        // a frame written by a newer node: the typed decode fails, the raw
        // fallback preserves the envelope for re-emission
        let newer = r#"{"seq":8,"ts":1,"by":"x","body":{"type":"hologram","q":1}}"#;
        assert!(serde_json::from_str::<EventEnvelope>(newer).is_err());
        let raw: RawEnvelope = serde_json::from_str(newer).expect("raw fallback");
        assert_eq!(raw.seq, 8);
        assert_eq!(raw.body["type"], serde_json::json!("hologram"));
    }

    /// The five lock frames, as the wire carries them (B7 §7).
    fn lock_frames() -> Vec<(WorkspaceEvent, &'static str)> {
        let cut = chain::ChainChange::Checkpoint { upto: 4, state_hash: "ab".repeat(32) };
        vec![
            (
                WorkspaceEvent::LockPrepare { height: 5, base: "b".into(), round: 2 },
                r#"{"type":"lock_prepare","height":5,"base":"b","round":2}"#,
            ),
            (
                WorkspaceEvent::LockPromise {
                    height: 5,
                    base: "b".into(),
                    round: 2,
                    leader: "dora".into(),
                    accepted: Some(chain::LockAcceptedValue {
                        round: 1,
                        leader: "mara".into(),
                        digest: "d".into(),
                        need: 2,
                        id: 7,
                        change: None,
                        sig: String::new(),
                    }),
                },
                r#"{"type":"lock_promise","height":5,"base":"b","round":2,"leader":"dora","accepted":{"round":1,"leader":"mara","digest":"d","need":2,"id":7}}"#,
            ),
            (
                WorkspaceEvent::LockPromise {
                    height: 5,
                    base: "b".into(),
                    round: 2,
                    leader: "dora".into(),
                    accepted: Some(chain::LockAcceptedValue {
                        round: 1,
                        leader: "mara".into(),
                        digest: "d".into(),
                        need: 2,
                        id: 7,
                        change: None,
                        sig: "s".into(),
                    }),
                },
                r#"{"type":"lock_promise","height":5,"base":"b","round":2,"leader":"dora","accepted":{"round":1,"leader":"mara","digest":"d","need":2,"id":7,"sig":"s"}}"#,
            ),
            (
                WorkspaceEvent::LockAccept {
                    height: 5,
                    base: "b".into(),
                    round: 2,
                    digest: "d".into(),
                    need: 3,
                    id: ProposalId(9),
                    change: Some(cut),
                    forced: false,
                    evidence: Vec::new(),
                },
                r#"{"type":"lock_accept","height":5,"base":"b","round":2,"digest":"d","need":3,"id":9,"change":{"kind":"checkpoint","upto":4,"state_hash":"abababababababababababababababababababababababababababababababab"}}"#,
            ),
            (
                WorkspaceEvent::LockAccept {
                    height: 5,
                    base: "b".into(),
                    round: 2,
                    digest: "d".into(),
                    need: 2,
                    id: ProposalId(9),
                    change: None,
                    forced: true,
                    evidence: Vec::new(),
                },
                r#"{"type":"lock_accept","height":5,"base":"b","round":2,"digest":"d","need":2,"id":9,"forced":true}"#,
            ),
            (
                WorkspaceEvent::LockAccept {
                    height: 5,
                    base: "b".into(),
                    round: 2,
                    digest: "d".into(),
                    need: 2,
                    id: ProposalId(9),
                    change: None,
                    forced: true,
                    evidence: vec![chain::LockEvidence { member: "mara".into(), sig: "s".into() }],
                },
                r#"{"type":"lock_accept","height":5,"base":"b","round":2,"digest":"d","need":2,"id":9,"forced":true,"evidence":[{"member":"mara","sig":"s"}]}"#,
            ),
            (
                WorkspaceEvent::LockAccepted {
                    height: 5,
                    base: "b".into(),
                    round: 2,
                    leader: "dora".into(),
                    digest: "d".into(),
                    sig: "s".into(),
                },
                r#"{"type":"lock_accepted","height":5,"base":"b","round":2,"leader":"dora","digest":"d","sig":"s"}"#,
            ),
            (
                WorkspaceEvent::LockNack {
                    height: 5,
                    base: "b".into(),
                    round: 2,
                    leader: "dora".into(),
                    promised: Some(chain::LockBallot { round: 3, leader: "mara".into() }),
                    head: 4,
                },
                r#"{"type":"lock_nack","height":5,"base":"b","round":2,"leader":"dora","promised":{"round":3,"leader":"mara"},"head":4}"#,
            ),
            (WorkspaceEvent::LockAmnesiaAsk { nonce: 7 }, r#"{"type":"lock_amnesia_ask","nonce":7}"#),
            (
                WorkspaceEvent::LockAmnesiaReply { to: "mara".into(), nonce: 7, touched: 6, round: 3 },
                r#"{"type":"lock_amnesia_reply","to":"mara","nonce":7,"touched":6,"round":3}"#,
            ),
        ]
    }

    #[test]
    fn the_lock_frames_are_byte_pinned_and_unowed() {
        for (ev, want) in lock_frames() {
            assert_eq!(serde_json::to_string(&ev).expect("json"), want);
            let back: WorkspaceEvent = serde_json::from_str(want).expect("decodes");
            assert_eq!(back, ev);
            assert!(unowed_on_the_wire(&ev), "{want}: never owed");
        }
        // the intent at a locked height is an ordinary Approved with no signature
        let intent = WorkspaceEvent::Approved { id: ProposalId(3), by: "dora".into(), height: 6, sig: String::new() };
        assert_eq!(
            serde_json::to_string(&intent).expect("json"),
            r#"{"type":"approved","id":3,"by":"dora","height":6,"sig":""}"#
        );
        assert!(!unowed_on_the_wire(&intent), "an intent is owed like any vote");
    }

    /// D1: a request without a turn frame is the pre-D1 wire shape.
    #[test]
    fn a_chain_request_without_a_turn_keeps_its_legacy_bytes() {
        let sample = HeightHash { height: 3, hash: "ab".into() };
        let ev = WorkspaceEvent::chain_request(3, vec![sample]);
        let want = r#"{"type":"chain_request","from_height":3,"known":[{"height":3,"hash":"ab"}]}"#;
        assert_eq!(serde_json::to_string(&ev).expect("json"), want);
        assert_eq!(serde_json::from_str::<WorkspaceEvent>(want).expect("decodes"), ev);
        let keepalive = WorkspaceEvent::chain_request(u64::MAX, Vec::new());
        assert_eq!(
            serde_json::to_string(&keepalive).expect("json"),
            r#"{"type":"chain_request","from_height":18446744073709551615,"known":[]}"#
        );
        let ask = WorkspaceEvent::ChainRequest { from_height: 3, known: Vec::new(), turn: Some(TurnFrame::Ask { height: 4 }), held_final: None, final_by_link: false };
        let back: WorkspaceEvent = serde_json::from_str(&serde_json::to_string(&ask).expect("json")).expect("decodes");
        assert_eq!(back, ask);
        assert!(!unowed_on_the_wire(&ask), "a turn frame rides the delivery guarantee");
    }

    /// A claim is one more field; without it the bytes stay
    /// (`a_chain_request_without_a_turn_keeps_its_legacy_bytes`).
    #[test]
    fn a_chain_request_with_a_claim_round_trips() {
        let claim = HeightHash { height: 2, hash: "cd".into() };
        let plain = r#"{"type":"chain_request","from_height":3,"known":[],"held_final":{"height":2,"hash":"cd"}}"#;
        let by_link = plain.replace("}}", r#"},"final_by_link":true}"#);
        for (final_by_link, want) in [(false, plain), (true, by_link.as_str())] {
            let held_final = Some(claim.clone());
            let ev = WorkspaceEvent::ChainRequest { from_height: 3, known: Vec::new(), turn: None, held_final, final_by_link };
            assert_eq!(serde_json::to_string(&ev).expect("json"), want);
            assert_eq!(serde_json::from_str::<WorkspaceEvent>(want).expect("decodes"), ev);
        }
    }

    /// D1: a reader ignores a request field it does not know (an older
    /// build meeting `turn`).
    #[test]
    fn a_chain_request_with_an_unknown_field_parses() {
        let wire = r#"{"type":"chain_request","from_height":3,"known":[],"later":{"kind":"x","height":4}}"#;
        let ev: WorkspaceEvent = serde_json::from_str(wire).expect("an unknown field is ignored");
        assert_eq!(ev, WorkspaceEvent::chain_request(3, Vec::new()));
    }

    /// The `type` tags of `WorkspaceEvent` before B7 (origin/master,
    /// 2026-11-21): what an older build's deserializer knows.
    const PRE_LOCK_TAGS: [&str; 25] = [
        "founded", "member_joined", "chat", "chat_reacted", "chat_deleted", "file_removed",
        "chat_read", "proposed", "approved", "vote_refused", "declined", "applied", "member_seen",
        "committed", "chain_request", "membership_proposed", "checkpoint_proposed",
        "checkpoint_served", "checkpoint_served_part", "file_requested", "file_wanted",
        "file_served", "mls_commit", "mesh_announced", "withdrawn",
    ];

    /// An older build drops each lock frame: its `type` is none the old
    /// enum knows, so the typed decode fails (the frame is discarded at
    /// `MlsChannel::decode`, nothing is written or stopped); the old tags
    /// still decode here, so the list is the real old shape.
    #[test]
    fn an_older_build_drops_every_lock_frame() {
        for tag in PRE_LOCK_TAGS {
            let probe = format!(r#"{{"seq":1,"ts":1,"by":"x","body":{{"type":"{tag}"}}}}"#);
            if let Err(e) = serde_json::from_str::<EventEnvelope>(&probe) {
                assert!(!e.to_string().contains("unknown variant"), "{tag} is a variant here: {e}");
            }
        }
        for (ev, _) in lock_frames() {
            let env = EventEnvelope { seq: 9, ts: 1, by: "dora".into(), body: ev, prev_seq: 0 };
            let wire = serde_json::to_string(&env).expect("json");
            let raw: RawEnvelope = serde_json::from_str(&wire).expect("raw");
            let tag = raw.body["type"].as_str().expect("tagged").to_string();
            assert!(!PRE_LOCK_TAGS.contains(&tag.as_str()), "{tag} collides with an old variant");
            let renamed = wire.replace(&format!(r#""type":"{tag}""#), r#""type":"hologram""#);
            let err = serde_json::from_str::<EventEnvelope>(&renamed).map(|_| ()).expect_err("an unknown tag").to_string();
            assert!(err.contains("unknown variant"), "{tag}: an unknown tag fails the whole envelope: {err}");
        }
    }

    /// The boot group of a production node is honest: one member, no
    /// invented peers — nothing outside an open workspace may suggest
    /// other members exist.
    #[test]
    fn the_solo_boot_group_names_no_peers() {
        let solo = GroupConfig::solo();
        assert_eq!(solo.members, vec![solo.member.clone()]);
        assert_eq!(solo.threshold, 1);
    }

    // --- real presence: numeric last-seen stamps ---------------------------

    /// The presence classification is a pure function of (now, stamp):
    /// never-seen is offline, a fresh sighting is online, silence ages the
    /// state through stale to offline at the documented thresholds.
    #[test]
    fn presence_ages_by_real_time_and_never_seen_is_offline() {
        let t = 1_000_000u64;
        assert_eq!(presence_state(t, MemberInfo::NEVER), 2);
        assert_eq!(presence_state(t, t), 0);
        assert_eq!(presence_state(t + MemberInfo::ONLINE_SECS, t), 0);
        assert_eq!(presence_state(t + MemberInfo::ONLINE_SECS + 1, t), 1);
        assert_eq!(presence_state(t + MemberInfo::STALE_SECS, t), 1);
        assert_eq!(presence_state(t + MemberInfo::STALE_SECS + 1, t), 2);
        // a stamp slightly ahead of our clock (peer clock skew) is online
        assert_eq!(presence_state(t, t + 50), 0);
    }

    /// The one roster projection carries the REAL stamp per member and
    /// derives the pill state from it — a member without a stamp starts
    /// honestly as never-seen/offline, no placeholder presence.
    #[test]
    fn roster_members_projects_real_stamps() {
        let roster = vec!["ada".to_string(), "bob".to_string()];
        let now = 2_000_000u64;
        let members = roster_members(&roster, now, |m| {
            if m == "ada" {
                now - 10
            } else {
                MemberInfo::NEVER
            }
        });
        assert_eq!(
            members,
            vec![
                MemberInfo {
                    name: "ada".to_string(),
                    last_seen: now - 10,
                    state: 0,
                    sync: String::new(),
                },
                MemberInfo {
                    name: "bob".to_string(),
                    last_seen: MemberInfo::NEVER,
                    state: 2,
                    sync: String::new(),
                },
            ]
        );
    }

    #[test]
    fn demo_workspace_ids_are_stable_and_distinct() {
        let a = demo_workspace_id("Family Office");
        assert_eq!(a.len(), 64);
        assert_eq!(a, demo_workspace_id("Family Office"));
        assert_ne!(a, demo_workspace_id("Savings-DAO"));
    }

    // --- backup listing (mock_todo story 8) --------------------------------

    /// The production session must never invent bucket contents: orphans
    /// appear only from a real listing (`NetListBackups`), so the default is
    /// EMPTY. This is the regression fence for the removed demo fixture.
    /// K6: the default view lists NO republic — the demo set is a fixture,
    /// and a default that carried it hid the one real workspace on disk.
    #[test]
    fn session_default_lists_no_workspaces() {
        assert!(SessionView::default().workspaces.is_empty());
    }

    #[test]
    fn session_default_has_no_backup_orphans() {
        assert!(
            SessionView::default().backup_orphans.is_empty(),
            "demo orphans must not leak into the production session state"
        );
        assert!(SessionView::default().s3_list.is_empty(), "no listing ran yet");
    }

    /// The bucket object-naming scheme (`backup_restore_design.md` §6.2):
    /// `molt/<workspace_id>/<ts>.molt.enc` with a 64-hex id and a numeric
    /// timestamp. Anything else is a foreign key, not a backup.
    #[test]
    fn backup_key_parses_the_naming_scheme_and_rejects_foreign_keys() {
        let id = "ab".repeat(32);
        let key = format!("molt/{id}/001752800000.molt.enc");
        assert_eq!(
            parse_backup_key(&key),
            Some((id.clone(), 1_752_800_000)),
            "the canonical scheme parses"
        );
        for foreign in [
            "molt/backup.tar".to_string(),                     // no id level
            format!("molt/{id}/notes.txt"),                    // wrong suffix
            format!("molt/{id}/xx.molt.enc"),                  // non-numeric ts
            format!("molt/{id}/+123.molt.enc"),                // sign is not a digit
            format!("molt/{}/001.molt.enc", "zz".repeat(32)),  // not hex
            format!("molt/{}/001.molt.enc", "ab".repeat(16)),  // wrong id length
            format!("other/{id}/001.molt.enc"),                // outside molt/
            format!("molt/{id}/deep/001.molt.enc"),            // extra level
            String::new(),
        ] {
            assert_eq!(parse_backup_key(&foreign), None, "foreign: {foreign:?}");
        }
    }

    /// The writer half ([`backup_key`]) round-trips through the parser, and
    /// its zero-padding keeps lexicographic key order equal to age order —
    /// the invariant the retention pruner's key sort relies on (§6.2).
    #[test]
    fn backup_key_builder_round_trips_and_sorts_by_age() {
        let id = "cd".repeat(32);
        for ts in [0u64, 1, 1_752_800_000, 999_999_999_999] {
            let key = backup_key(&id, ts);
            assert_eq!(parse_backup_key(&key), Some((id.clone(), ts)), "{key}");
        }
        // lexicographic order == age order across magnitude boundaries
        let mut keys: Vec<String> = [999u64, 1_000, 99_999, 1_752_800_000, 1]
            .iter()
            .map(|ts| backup_key(&id, *ts))
            .collect();
        keys.sort_unstable();
        let ts_order: Vec<u64> = keys
            .iter()
            .map(|k| parse_backup_key(k).expect("own keys parse").1)
            .collect();
        assert_eq!(ts_order, vec![1, 999, 1_000, 99_999, 1_752_800_000]);
    }

    /// Canonical-width enforcement (§6.2): the writer always emits a fixed
    /// 12-wide zero-padded stem so lexicographic key order equals age order.
    /// A stem of any other width is a FOREIGN key, never a backup — otherwise
    /// a planted `molt/<id>/9.molt.enc` (age ts 9) would sort lexicographically
    /// AFTER a real `molt/<id>/000000000010.molt.enc` (age ts 10) and invert
    /// the retention pruner's oldest/newest pick.
    #[test]
    fn backup_key_requires_canonical_12_wide_stem() {
        let id = "ef".repeat(32);
        let make = |stem: &str| format!("molt/{id}/{stem}.molt.enc");
        // the real writer's fixed 12-digit width IS a backup
        assert_eq!(
            parse_backup_key(&make("000000000009")),
            Some((id.clone(), 9)),
            "the canonical 12-wide stem parses"
        );
        // every other width is a foreign key — never counted, pruned or picked
        for stem in ["9", "09", "00000000009", "0000000000009", "999999999999999"] {
            assert_ne!(stem.len(), 12, "negative fixture {stem:?} must be off-width");
            assert_eq!(parse_backup_key(&make(stem)), None, "off-width {stem:?} is foreign");
        }
        // the concrete corruption the fix prevents: a planted short key (age 9)
        // sorts lexicographically AFTER a real 12-wide key (age 10) — so it
        // must not parse at all, leaving the real key the sole age-ordered one.
        let planted = make("9");
        let real = backup_key(&id, 10);
        assert!(planted > real, "the short planted key sorts later than the newer real one");
        assert_eq!(parse_backup_key(&planted), None, "yet the planted key is not a backup");
        assert_eq!(parse_backup_key(&real), Some((id, 10)));
    }

    /// Classification of a real listing: objects of a locally known
    /// workspace are NOT orphans (their row exists locally); parseable
    /// prefixes without a local workspace aggregate into one orphan entry
    /// (newest object dates it, sizes sum); unparseable keys survive
    /// honestly as unknown per-key entries instead of being hidden.
    #[test]
    fn backup_listing_classifies_local_orphan_and_foreign() {
        let local = "11".repeat(32);
        let orphan = "22".repeat(32);
        let now = 1_752_800_000u64;
        let obj = |key: &str, size: u64, modified: u64| BackupObject {
            key: key.to_string(),
            size,
            modified,
        };
        let objects = vec![
            // two generations of a local workspace's backup → no orphan
            obj(&format!("molt/{local}/001752700000.molt.enc"), 4096, now - 100_000),
            obj(&format!("molt/{local}/001752790000.molt.enc"), 4096, now - 10_000),
            // two generations of an unknown workspace → ONE orphan entry
            obj(&format!("molt/{orphan}/001752600000.molt.enc"), 1024, now - 200_000),
            obj(&format!("molt/{orphan}/001752796400.molt.enc"), 2048, now - 3_600),
            // a foreign key → a per-key unknown entry
            obj("molt/leftover.bin", 512, now - 60),
        ];
        let got = backup_orphans_from_listing(&objects, std::slice::from_ref(&local), now);
        assert_eq!(got.len(), 2, "one orphan + one unknown: {got:?}");
        let o = &got[0];
        assert_eq!(o.id, orphan, "the orphan carries the workspace-id pseudonym");
        assert_eq!(o.name, "", "no display name is known for an orphan");
        assert_eq!(o.size_kib, 3, "sizes sum, KiB rounded up");
        assert_eq!(o.last_backup_min, 60, "dated by the NEWEST object");
        let f = &got[1];
        assert_eq!(f.id, "", "a foreign key has no workspace id");
        assert_eq!(f.name, "molt/leftover.bin", "shown by its raw key");
        assert_eq!(f.size_kib, 1);
        assert_eq!(f.last_backup_min, 1);
        // a listing with only local backups yields no orphans at all
        assert!(
            backup_orphans_from_listing(&objects[..2], &[local], now).is_empty()
        );
        // a future-dated object (clock skew) clamps to "just now", and an
        // empty listing stays empty (canonical 12-wide key so it is a real
        // orphan, not a foreign off-width key)
        let skew = backup_orphans_from_listing(
            &[obj(&format!("molt/{orphan}/000000000009.molt.enc"), 10, now + 500)],
            &[],
            now,
        );
        assert_eq!(skew[0].id, orphan, "a canonical-width object is a real orphan");
        assert_eq!(skew[0].last_backup_min, 0);
        assert!(backup_orphans_from_listing(&[], &[], now).is_empty());
    }

    // --- chat bus Stage A: message identity + channel tags -----------------

    #[test]
    fn message_id_round_trips_as_hex_and_rejects_bad_input() {
        let id = MessageId([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ]);
        // Display / FromStr: 32-char lowercase hex
        let s = id.to_string();
        assert_eq!(s, "00112233445566778899aabbccddeeff");
        assert_eq!(s.parse::<MessageId>().expect("parse back"), id);
        // serde: the same hex string on the wire
        assert_eq!(
            serde_json::to_string(&id).expect("encode"),
            "\"00112233445566778899aabbccddeeff\""
        );
        let back: MessageId =
            serde_json::from_str("\"00112233445566778899aabbccddeeff\"").expect("decode");
        assert_eq!(back, id);
        // NIL is all-zero and the only nil value
        assert!(MessageId::NIL.is_nil());
        assert_eq!(MessageId::NIL.to_string(), "0".repeat(32));
        assert!(!id.is_nil());
        // bad input: wrong length, non-hex, uppercase (canonical form only)
        for bad in [
            "",
            "0011",
            "00112233445566778899aabbccddeeff00",
            "zz112233445566778899aabbccddeeff",
            "00112233445566778899AABBCCDDEEFF",
        ] {
            assert!(bad.parse::<MessageId>().is_err(), "accepted {bad:?}");
            assert!(
                serde_json::from_str::<MessageId>(&format!("\"{bad}\"")).is_err(),
                "decoded {bad:?}"
            );
        }
        // and a non-string JSON value is rejected too
        assert!(serde_json::from_str::<MessageId>("42").is_err());
    }

    #[test]
    fn channel_ref_serdes_by_kind_tag_and_group_serializes_to_nothing() {
        // the enum itself: internally tagged by `kind`, snake_case
        assert_eq!(
            serde_json::to_string(&ChannelRef::Group).expect("encode"),
            r#"{"kind":"group"}"#
        );
        assert_eq!(
            serde_json::to_string(&ChannelRef::Patch { id: ProposalId(7) }).expect("encode"),
            r#"{"kind":"patch","id":7}"#
        );
        assert_eq!(
            serde_json::to_string(&ChannelRef::Topic {
                name: "budget".to_string()
            })
            .expect("encode"),
            r#"{"kind":"topic","name":"budget"}"#
        );
        for wire in [
            r#"{"kind":"group"}"#,
            r#"{"kind":"patch","id":7}"#,
            r#"{"kind":"topic","name":"budget"}"#,
        ] {
            let c: ChannelRef = serde_json::from_str(wire).expect("decode");
            assert_eq!(serde_json::to_string(&c).expect("re-encode"), wire);
        }
        assert!(ChannelRef::Group.is_group());
        assert!(!ChannelRef::Topic {
            name: "budget".to_string()
        }
        .is_group());
        assert_eq!(ChannelRef::default(), ChannelRef::Group);

        // THE compatibility pin: a Group / nil-id / no-quote_id message
        // serializes byte-identical to the pre-chat-bus fixture (captured
        // from the tree before this change).
        let plain = ChatMessage::text(MessageId::NIL, "petra", "gm", 102);
        assert_eq!(
            serde_json::to_string(&plain).expect("encode"),
            r#"{"from":"petra","body":"gm","ts":102}"#
        );
        // and a decoded legacy message re-serializes byte-identical, numeric
        // `quote` included (skip-if-nil / skip-if-group / skip-if-none)
        let legacy = r#"{"from":"walter","body":"re: gm","ts":103,"quote":0}"#;
        let msg: ChatMessage = serde_json::from_str(legacy).expect("decode");
        assert_eq!(serde_json::to_string(&msg).expect("re-encode"), legacy);
    }

    #[test]
    fn legacy_chat_json_without_id_or_channel_still_decodes() {
        // fixtures in the pre-chat-bus wire shape, incl. a numeric quote and
        // a file share (captured before this change)
        let quoted = r#"{"from":"walter","body":"re: gm","ts":103,"quote":0}"#;
        let msg: ChatMessage = serde_json::from_str(quoted).expect("decode");
        assert!(msg.id.is_nil());
        assert_eq!(msg.channel, ChannelRef::Group);
        assert_eq!(msg.quote, Some(0), "the legacy index quote is preserved");
        assert_eq!(msg.quote_id, None);
        assert_eq!(msg.from, "walter");
        assert_eq!(msg.ts, 103);

        let full = r#"{"from":"petra","body":"","ts":104,"reactions":{"👍":["walter"]},"file":{"name":"charter.pdf","size":48000,"kind":"PDF","modified":100,"available":true}}"#;
        let msg: ChatMessage = serde_json::from_str(full).expect("decode");
        assert!(msg.id.is_nil());
        assert_eq!(msg.channel, ChannelRef::Group);
        assert_eq!(msg.reactions["👍"], vec!["walter".to_string()]);
        assert_eq!(msg.file.as_ref().map(|f| f.size), Some(48_000));
    }

    #[test]
    fn chat_kind_is_additive_user_is_invisible_system_roundtrips() {
        // (a) legacy JSON without `kind` decodes as the User default
        let legacy = r#"{"from":"walter","body":"re: gm","ts":103}"#;
        let msg: ChatMessage = serde_json::from_str(legacy).expect("decode");
        assert_eq!(msg.kind, ChatKind::User);
        assert!(msg.kind.is_user());

        // (b) a User-kind message emits NO "kind" key — byte-identical to
        // the pre-kind wire shape (the skip_serializing_if is load-bearing)
        let plain = ChatMessage::text(MessageId::NIL, "petra", "gm", 102);
        assert_eq!(plain.kind, ChatKind::User);
        let wire = serde_json::to_string(&plain).expect("encode");
        assert!(!wire.contains("kind"), "User kind must stay invisible: {wire}");
        assert_eq!(wire, r#"{"from":"petra","body":"gm","ts":102}"#);

        // (c) a System message round-trips through JSON, snake_case tag
        let sys =
            ChatMessage::text(MessageId::NIL, "petra", "rejoined", 104).with_kind(ChatKind::System);
        assert!(!sys.kind.is_user());
        let wire = serde_json::to_string(&sys).expect("encode");
        assert!(wire.contains(r#""kind":"system""#), "system tag on the wire: {wire}");
        let back: ChatMessage = serde_json::from_str(&wire).expect("decode");
        assert_eq!(back.kind, ChatKind::System);
        assert_eq!(back, sys);
    }

    #[test]
    fn read_by_is_additive_empty_invisible_populated_roundtrips() {
        // (a) an empty read_by emits NO "read_by" key — byte-identical to the
        // pre-read-receipts wire shape (the skip_serializing_if is load-bearing)
        let plain = ChatMessage::text(MessageId::NIL, "petra", "gm", 102);
        assert!(plain.read_by.is_empty());
        let wire = serde_json::to_string(&plain).expect("encode");
        assert!(!wire.contains("read_by"), "empty read_by must stay invisible: {wire}");
        assert_eq!(wire, r#"{"from":"petra","body":"gm","ts":102}"#);

        // (b) legacy JSON without read_by decodes to the empty-set default
        let legacy = r#"{"from":"walter","body":"re: gm","ts":103}"#;
        let msg: ChatMessage = serde_json::from_str(legacy).expect("decode");
        assert!(msg.read_by.is_empty());

        // (c) a populated read_by round-trips (sorted set, stable order)
        let mut m = ChatMessage::text(MessageId::NIL, "petra", "hi", 104);
        m.read_by.insert("walter".to_string());
        m.read_by.insert("clara".to_string());
        let wire = serde_json::to_string(&m).expect("encode");
        assert!(wire.contains(r#""read_by":["clara","walter"]"#), "sorted set on the wire: {wire}");
        let back: ChatMessage = serde_json::from_str(&wire).expect("decode");
        assert_eq!(back.read_by, m.read_by);
        assert_eq!(back, m);
    }

    /// Mesh self-heal Stage 3: the additive `nonce` on `MeshAnnounced` must be
    /// invisible when absent (recovery/bootstrap announces stay byte-identical
    /// to the pre-self-heal wire shape), decode to `None` from legacy JSON, and
    /// round-trip when present (the relay loop-prevention token).
    #[test]
    fn mesh_announced_nonce_is_additive_and_invisible_when_absent() {
        // (a) no nonce → no "nonce" key on the wire (skip_serializing_if)
        let none = WorkspaceEvent::MeshAnnounced {
            ct: "deadbeef".to_string(),
            nonce: None,
        };
        let wire = serde_json::to_string(&none).expect("encode");
        assert!(!wire.contains("nonce"), "absent nonce must stay invisible: {wire}");
        assert_eq!(wire, r#"{"type":"mesh_announced","ct":"deadbeef"}"#);

        // (b) legacy JSON without nonce decodes to None
        let legacy = r#"{"type":"mesh_announced","ct":"cafe"}"#;
        let back: WorkspaceEvent = serde_json::from_str(legacy).expect("decode");
        assert_eq!(back, WorkspaceEvent::MeshAnnounced { ct: "cafe".to_string(), nonce: None });

        // (c) a self-heal re-announce carries and round-trips its nonce
        let rot = WorkspaceEvent::MeshAnnounced {
            ct: "f00d".to_string(),
            nonce: Some(0x1234_5678_9abc_def0),
        };
        let wire = serde_json::to_string(&rot).expect("encode");
        assert!(wire.contains(r#""nonce":1311768467463790320"#), "nonce on the wire: {wire}");
        assert_eq!(serde_json::from_str::<WorkspaceEvent>(&wire).expect("decode"), rot);
    }

    #[test]
    fn topic_names_normalize_on_send_but_stay_case_preserving() {
        let ok = ChannelRef::Topic {
            name: "  Budget 2027  ".to_string(),
        }
        .normalized()
        .expect("valid topic");
        assert_eq!(
            ok,
            ChannelRef::Topic {
                name: "Budget 2027".to_string()
            },
            "trimmed, case preserved"
        );
        assert!(ChannelRef::Topic {
            name: "   ".to_string()
        }
        .normalized()
        .is_err());
        assert!(ChannelRef::Topic {
            name: "x".repeat(65)
        }
        .normalized()
        .is_err());
        assert_eq!(
            ChannelRef::Group.normalized().expect("group passes"),
            ChannelRef::Group
        );
        let patch = ChannelRef::Patch { id: ProposalId(3) };
        assert_eq!(patch.clone().normalized().expect("patch passes"), patch);
    }

    // ---- temporary threads (docs_archive/chat/chat_threads_lifecycle.md) -------------

    fn topic_line(id: u8, from: &str, ts: u64, op: Option<ThreadOp>) -> ChatMessage {
        let mut b = [0u8; 16];
        b[0] = id;
        let m = ChatMessage::text(MessageId(b), from, "x", ts)
            .with_channel(ChannelRef::Topic { name: "a".into() });
        match op {
            Some(op) => m.with_kind(ChatKind::System).with_thread_op(op),
            None => m,
        }
    }

    /// A message without a lifecycle verb serializes exactly as before.
    #[test]
    fn a_plain_message_carries_no_thread_op_on_the_wire() {
        let m = topic_line(1, "anna", 5, None);
        let json = serde_json::to_string(&m).expect("json");
        assert!(!json.contains("thread_op"), "{json}");
        let close = topic_line(2, "anna", 6, Some(ThreadOp::Close));
        let json = serde_json::to_string(&close).expect("json");
        assert!(json.contains("\"thread_op\":\"close\""), "{json}");
        let back: ChatMessage = serde_json::from_str(&json).expect("parse");
        assert_eq!(back, close);
    }

    const WEEK: u64 = 7 * 86_400;

    /// The last lifecycle line by (ts, id) decides, whatever the arrival
    /// order; speech is activity but never a verb.
    #[test]
    fn the_last_lifecycle_line_decides_in_any_order() {
        let a = topic_line(1, "anna", 10, None);
        let close = topic_line(2, "bert", 20, Some(ThreadOp::Close));
        let reopen = topic_line(3, "carl", 30, Some(ThreadOp::Reopen));
        let late = topic_line(4, "dora", 40, None);
        for order in [
            vec![&a, &close, &reopen, &late],
            vec![&late, &reopen, &close, &a],
            vec![&reopen, &a, &late, &close],
        ] {
            let life = thread_lives(order, WEEK).remove("a").expect("thread");
            assert_eq!(life.closed_by, None);
            assert_eq!(life.last_ts, 40);
        }
        let life = thread_lives([&a, &close], WEEK).remove("a").expect("thread");
        assert_eq!(life.closed_by.as_deref(), Some("bert"));
        assert_eq!(life.closed_at, 20);
        // a late speech after the close does not reopen
        let life = thread_lives([&close, &late], WEEK).remove("a").expect("thread");
        assert_eq!(life.closed_by.as_deref(), Some("bert"));
    }

    /// A verb on a user message, or outside a topic, is no verb.
    #[test]
    fn only_a_system_line_in_a_topic_is_a_verb() {
        let mut forged = topic_line(1, "anna", 10, Some(ThreadOp::Close));
        forged.kind = ChatKind::User;
        let life = thread_lives([&forged], WEEK).remove("a").expect("thread");
        assert_eq!(life.closed_by, None);
        let group = ChatMessage::text(MessageId([9; 16]), "anna", "x", 10)
            .with_kind(ChatKind::System)
            .with_thread_op(ThreadOp::Close);
        assert!(thread_lives([&group], WEEK).is_empty());
    }

    /// Open: last activity + window. Closed: close + grace. Unknown age:
    /// never.
    #[test]
    fn a_thread_expires_after_inactivity_or_after_its_close() {
        let life = thread_lives([&topic_line(1, "anna", 100, None)], WEEK).remove("a").expect("t");
        assert_eq!(life.expires_at(), 100 + WEEK);
        assert!(!life.expired(100 + WEEK - 1));
        assert!(life.expired(100 + WEEK));
        let closed = thread_lives(
            [&topic_line(1, "anna", 100, None), &topic_line(2, "anna", 200, Some(ThreadOp::Close))],
            WEEK,
        )
        .remove("a")
        .expect("t");
        assert_eq!(closed.expires_at(), 200 + THREAD_CLOSED_GRACE_SECS);
        let unknown = thread_lives([&topic_line(1, "anna", 0, None)], WEEK).remove("a").expect("t");
        assert_eq!(unknown.expires_at(), 0);
        assert!(!unknown.expired(u64::MAX));
    }

    /// Writing into an ended thread starts it over: the old messages stay
    /// gone, the new incarnation is open - after silence and after a close.
    #[test]
    fn a_message_after_the_end_starts_a_new_incarnation() {
        let old = topic_line(1, "anna", 100, None);
        let again = topic_line(2, "bert", 100 + WEEK + 5, None);
        let life = thread_lives([&again, &old], WEEK).remove("a").expect("t");
        assert_eq!(life.since, 100 + WEEK + 5);
        assert!(life.predates(&old) && !life.predates(&again));

        let close = topic_line(3, "anna", 200, Some(ThreadOp::Close));
        let after_grace = topic_line(4, "bert", 200 + THREAD_CLOSED_GRACE_SECS, None);
        let life = thread_lives([&old, &close, &after_grace], WEEK).remove("a").expect("t");
        assert_eq!(life.closed_by, None, "the new incarnation is open");
        assert!(life.predates(&close));
        // inside the grace it is the same, still closed thread
        let within = topic_line(5, "bert", 200 + 60, None);
        let life = thread_lives([&old, &close, &within], WEEK).remove("a").expect("t");
        assert_eq!(life.closed_by.as_deref(), Some("anna"));
        assert_eq!(life.since, 100);
    }
}

#[cfg(test)]
mod relay_size_status_tests {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct Host {
        #[serde(flatten)]
        relay_size: Box<RelaySizeStatus>,
    }

    /// The keys sit inline in the status, absent while nothing is known,
    /// and an older status without them reads as empty.
    #[test]
    fn relay_size_keys_are_inline_and_absent_when_empty() {
        let empty = serde_json::to_value(Host { relay_size: Box::default() }).expect("json");
        assert_eq!(empty, serde_json::json!({}));
        let full = RelaySizeStatus {
            relay_caps: vec![RelayCap { url: "wss://a.onion".into(), cap: 65_535, source: "refused".into(), missed: 1 }],
            partial_frames: PartialFrames { total: 1, recent: vec![PartialFrame { bytes: 70_000, at: 5, landed: 1, missed: vec!["wss://a.onion".into()] }] },
            oversize_proposals: vec![OversizeProposal { id: 3, bytes: 70_000, relay: "wss://a.onion".into(), cap: 65_535 }],
        };
        let v = serde_json::to_value(Host { relay_size: Box::new(full.clone()) }).expect("json");
        assert_eq!(v["relay_caps"][0]["cap"], 65_535);
        assert_eq!(v["partial_frames"]["total"], 1);
        assert_eq!(v["oversize_proposals"][0]["id"], 3);
        let back: Host = serde_json::from_value(v).expect("reads back");
        assert_eq!(*back.relay_size, full);
        let old: Host = serde_json::from_value(serde_json::json!({})).expect("older status");
        assert_eq!(*old.relay_size, RelaySizeStatus::default());
    }
}
