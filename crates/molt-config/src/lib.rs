// SPDX-License-Identifier: GPL-3.0-or-later

//! `molt-config`: the node's on-disk configuration (`config.toml`).
//!
//! This crate is the **one source of truth** for the config schema, its
//! rendering, and its lenient salvage. Both operators of the file use it:
//!
//! * the `moltd` binary (CLI: discover / load / `--generate-config` /
//!   `--repair-config`), and
//! * the GUI settings panel, which edits values at runtime and writes them back.
//!
//! Because both go through the same [`render`], a config written by one is read
//! by the other, and a runtime change round-trips through the exact renderer the
//! CLI uses — so a hand edit (app off) and an in-app edit (app running) produce
//! the same normalized file and neither silently loses the other's fields.
//!
//! The schema is parsed strictly ([`Config`], `deny_unknown_fields`); the
//! flat [`Settings`] view is the lenient salvage/render target.

use std::path::{Path, PathBuf};

use molt_core::consulate::client::{default_door_bind, default_door_port};
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Strict on-disk schema (config.toml), parsed with deny_unknown_fields.
// ---------------------------------------------------------------------------

/// On-disk node configuration (`config.toml`), parsed strictly at startup.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Node-level runtime settings.
    #[serde(default)]
    pub node: NodeConfig,
    /// Where local state is stored.
    #[serde(default)]
    pub storage: StorageConfig,
    /// Network anonymity settings.
    #[serde(default)]
    pub transport: TransportConfig,
    /// MCP server settings.
    #[serde(default)]
    pub mcp: McpConfig,
    /// GUI settings.
    #[serde(default)]
    pub ui: UiConfig,
    /// The file plane (`[files]`).
    #[serde(default)]
    pub files: FilesConfig,
    /// The purse's daemon (`[wallet]`).
    #[serde(default)]
    pub wallet: WalletConfig,
    /// This seat's wiki search (`[wiki]`, `docs_archive/wiki/wiki_search.md` §6).
    #[serde(default)]
    pub wiki: WikiConfig,
    /// The door for external clients (`[consulate]`, `docs_archive/consulate/consulate.md`).
    #[serde(default)]
    pub consulate: ConsulateConfig,
}

/// This seat's wiki search. Personal: nothing here reaches another seat.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WikiConfig {
    /// The agent search tools (off by default, D7).
    #[serde(default)]
    pub agent_search: bool,
    /// Meaning search from the model in `model_dir`.
    #[serde(default)]
    pub semantic: bool,
    /// The operator's model folder; "" = none.
    #[serde(default)]
    pub model_dir: String,
}

/// The door for external clients. Written only off its defaults, so a file
/// without one still opens on a build that predates it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsulateConfig {
    /// Serve REST.
    #[serde(default)]
    pub rest: bool,
    /// Serve MCP.
    #[serde(default)]
    pub mcp: bool,
    /// The loopback that must be there, `127.0.0.1` or `::1`; the other one
    /// is served too. With another value the port stays closed.
    #[serde(default = "default_door_bind")]
    pub bind: String,
    /// Its own port.
    #[serde(default = "default_door_port")]
    pub port: u16,
    /// Agents read a text from outside only once it was checked.
    #[serde(default = "on")]
    pub check: bool,
    /// The shell command that checks it.
    #[serde(default)]
    pub check_command: String,
}

fn on() -> bool {
    true
}

impl Default for ConsulateConfig {
    fn default() -> Self {
        Self {
            rest: false,
            mcp: false,
            bind: default_door_bind(),
            port: default_door_port(),
            check: true,
            check_command: String::new(),
        }
    }
}

/// The purse's Monero daemon (`[wallet]`). Written only off its defaults,
/// so a file without a daemon still opens on a build that predates it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalletConfig {
    /// `https://…` or `http://…`; "" = none.
    #[serde(default)]
    pub daemon_url: String,
    /// The operator confirmed this daemon (a non-onion one needs it).
    #[serde(default)]
    pub daemon_confirmed: bool,
    /// `user:password` for a daemon that asks for a login.
    #[serde(default)]
    pub daemon_login: String,
    /// The network the purse lives on.
    #[serde(default)]
    pub network: WalletNetwork,
}

/// The purse's network (W11: mainnet by default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WalletNetwork {
    /// The real network.
    #[default]
    Mainnet,
    /// The staging network.
    Stagenet,
    /// The test network.
    Testnet,
}

impl WalletNetwork {
    /// The lowercase config name.
    pub fn as_str(self) -> &'static str {
        match self {
            WalletNetwork::Mainnet => "mainnet",
            WalletNetwork::Stagenet => "stagenet",
            WalletNetwork::Testnet => "testnet",
        }
    }
}

/// The normalized daemon URL, or "" when the relay host rule refuses it.
#[must_use]
pub fn usable_daemon_url(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() {
        return String::new();
    }
    molt_core::relay::daemon_kind(url).map(|(u, _)| u).unwrap_or_default()
}

/// The daemon login, or "" when the engine would refuse it.
#[must_use]
pub fn usable_daemon_login(login: &str) -> String {
    if molt_core::wallet::daemon_login_ok(login) { login.to_string() } else { String::new() }
}

/// The plaintext S3 acknowledgement, or "" when the engine would refuse it.
#[must_use]
pub fn usable_s3_plaintext_confirmed(endpoint: &str) -> String {
    if molt_core::relay::parse_s3_endpoint(endpoint).is_ok() { endpoint.to_string() } else { String::new() }
}

/// File name parts of the daily log: `moltd.<UTC date>.log`.
pub const LOG_FILE_PREFIX: &str = "moltd";
/// See [`LOG_FILE_PREFIX`].
pub const LOG_FILE_SUFFIX: &str = "log";
/// Daily log files kept.
pub const LOG_KEEP_FILES: usize = 7;

/// Where the node bound to `config_path` logs: a directory of its own, so
/// two nodes never share a file or prune each other's.
#[must_use]
pub fn log_dir(config_path: &Path) -> PathBuf {
    let stem = config_path.file_stem().unwrap_or_else(|| std::ffi::OsStr::new("moltd"));
    config_path.parent().unwrap_or_else(|| Path::new("")).join("logs").join(stem)
}

/// Node-level runtime settings (`[node]`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    /// Start without a GUI (MCP-only).
    #[serde(default)]
    pub headless: bool,
    /// React to pokes (toast, sound, wake command) and offer poking in the
    /// UI. Off by default — an explicit opt-in.
    #[serde(default)]
    pub poke_enabled: bool,
    /// Command run via `sh -c` when a wake trigger fires (context in
    /// `MOLT_WAKE_*` env vars). Empty = off.
    #[serde(default)]
    pub poke_wake_command: String,
    /// Minimum seconds between two wakes (0..=86400; out of range = default).
    #[serde(default = "molt_core::default_wake_min_interval_secs")]
    pub wake_min_interval_secs: u64,
    /// The triggers that wake; absent = every reason but `external`.
    #[serde(default = "molt_core::default_wake_on")]
    pub wake_on: Vec<String>,
    /// Minimum seconds between two `external` wakes (0..=86400; out of range = default).
    #[serde(default = "molt_core::default_wake_external_min_interval_secs")]
    pub wake_external_min_interval_secs: u64,
    /// `external` wakes per UTC day (0..=1440; out of range = default).
    #[serde(default = "molt_core::default_wake_external_daily_max")]
    pub wake_external_daily_max: u64,
    /// Retired with the Kanban: an older file still carries it, so it is
    /// accepted and ignored (and dropped on the next save).
    #[serde(default, rename = "task_wake_lead_min")]
    _task_wake_lead_min: Option<serde::de::IgnoredAny>,
    /// Seconds a wake may run before its script is killed (1..=86400).
    #[serde(default = "molt_core::default_wake_timeout_secs")]
    pub wake_timeout_secs: u64,
    /// Show the poke and test wake lines in the group chat.
    #[serde(default = "default_true")]
    pub wake_chat_lines: bool,
    /// Write the log to a daily file under [`log_dir`] as well.
    #[serde(default = "default_true")]
    pub log_file: bool,
    /// Workspace id to open at start (a service seat). File-owned like
    /// `[ui] renderer`: never in [`Settings`], so a save leaves it alone.
    #[serde(default)]
    pub open_on_start: String,
}

impl Default for NodeConfig {
    fn default() -> Self {
        NodeConfig {
            headless: false,
            poke_enabled: false,
            poke_wake_command: String::new(),
            wake_min_interval_secs: molt_core::default_wake_min_interval_secs(),
            wake_on: molt_core::default_wake_on(),
            wake_external_min_interval_secs: molt_core::default_wake_external_min_interval_secs(),
            wake_external_daily_max: molt_core::default_wake_external_daily_max(),
            _task_wake_lead_min: None,
            wake_timeout_secs: molt_core::default_wake_timeout_secs(),
            wake_chat_lines: true,
            log_file: true,
            open_on_start: String::new(),
        }
    }
}

/// `wake_min_interval_secs` in range, else the default.
fn wake_interval_or_default(v: u64) -> u64 {
    if v <= molt_core::WAKE_MIN_INTERVAL_MAX {
        v
    } else {
        molt_core::default_wake_min_interval_secs()
    }
}

/// `wake_external_min_interval_secs` in range, else the default.
fn external_interval_or_default(v: u64) -> u64 {
    if v <= molt_core::WAKE_MIN_INTERVAL_MAX {
        v
    } else {
        molt_core::default_wake_external_min_interval_secs()
    }
}

/// `wake_external_daily_max` in range, else the default.
fn external_daily_or_default(v: u64) -> u64 {
    if v <= molt_core::WAKE_EXTERNAL_DAILY_MAX {
        v
    } else {
        molt_core::default_wake_external_daily_max()
    }
}

/// `wake_timeout_secs` in range, else the default.
fn wake_timeout_or_default(v: u64) -> u64 {
    if (1..=molt_core::WAKE_TIMEOUT_MAX).contains(&v) {
        v
    } else {
        molt_core::default_wake_timeout_secs()
    }
}


/// The known reasons of `wake_on`, deduplicated, in [`molt_core::wake::WAKE_REASONS`] order;
/// a Kanban-era name counts as its successor.
fn known_wake_reasons<'a>(v: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let named: Vec<&str> = v.into_iter().map(molt_core::wake::wake_reason_name).collect();
    molt_core::wake::WAKE_REASONS
        .iter()
        .filter(|r| named.contains(r))
        .map(|r| (*r).to_string())
        .collect()
}

/// The file plane's pacing (`[files]`, `docs_archive/files/mirroring.md` §3.2).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesConfig {
    /// Seconds between two piece publishes of the trickle sender (at least 1).
    #[serde(default = "default_mirror_publish_interval_secs")]
    pub mirror_publish_interval_secs: u64,
    /// Piece bytes the trickle sender may publish per UTC day.
    #[serde(default = "default_mirror_daily_bytes")]
    pub mirror_daily_bytes: u64,
    /// Bytes this seat keeps of the files that came with requests and messages
    /// from outside; a sender gets at most a quarter.
    #[serde(default = "default_external_files_bytes")]
    pub external_files_bytes: u64,
}

/// The trickle sender's default pace. Mirrors `molt_core::SessionSettings`.
pub fn default_mirror_publish_interval_secs() -> u64 {
    15
}

/// The trickle sender's default daily budget (512 MiB).
pub fn default_mirror_daily_bytes() -> u64 {
    512 * 1024 * 1024
}

/// The default room for files from outside (2 GiB).
pub fn default_external_files_bytes() -> u64 {
    2 * 1024 * 1024 * 1024
}

impl Default for FilesConfig {
    fn default() -> Self {
        FilesConfig {
            mirror_publish_interval_secs: default_mirror_publish_interval_secs(),
            mirror_daily_bytes: default_mirror_daily_bytes(),
            external_files_bytes: default_external_files_bytes(),
        }
    }
}

/// Local storage settings (`[storage]`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    /// Directory holding this node's per-group workspaces. `~` expands to $HOME.
    #[serde(default = "default_workspace_dir")]
    pub workspace_dir: String,
    /// Automatically back workspaces up to an S3-compatible store.
    #[serde(default)]
    pub s3_backup: bool,
    /// S3 endpoint / bucket URL the automatic backup targets.
    #[serde(default)]
    pub s3_endpoint: String,
    /// S3 access key id.
    #[serde(default)]
    pub s3_access_key: String,
    /// S3 secret key.
    #[serde(default)]
    pub s3_secret_key: String,
    /// S3 bucket name.
    #[serde(default = "default_s3_bucket")]
    pub s3_bucket: String,
    /// Automatic-backup interval in minutes.
    #[serde(default = "default_s3_interval_min")]
    pub s3_interval_min: u16,
    /// How many automatic-backup copies to keep per workspace.
    #[serde(default = "default_s3_keep_copies")]
    pub s3_keep_copies: u16,
    /// Byte quota for the backup bucket (only what this node wrote counts).
    /// 0 = no limit. Mirrors `molt_core::SessionSettings::s3_max_bytes`.
    #[serde(default)]
    pub s3_max_bytes: u64,
    /// The `http://` clearnet endpoint the operator acknowledged as
    /// plaintext; "" = none. Written only while set.
    #[serde(default)]
    pub s3_plaintext_confirmed: String,
    /// REMOVED 2026-09-04 (nothing ever wrote media to S3). The two keys
    /// are still ACCEPTED so a config an older build wrote still opens -
    /// `deny_unknown_fields` would refuse it otherwise - and `apply`
    /// deletes them on the next save. Read by nothing.
    #[serde(default, rename = "media_s3_bucket")]
    _removed_media_bucket: Option<toml::Value>,
    /// See [`StorageConfig::_removed_media_bucket`].
    #[serde(default, rename = "media_s3_max_bytes")]
    _removed_media_max: Option<toml::Value>,
    /// Where downloaded chat files land when no explicit destination is
    /// given. `~` expands to $HOME.
    #[serde(default = "default_download_dir")]
    pub download_dir: String,
    /// Per-file byte cap for sharing: absent = no cap, 0 = sharing off,
    /// n = a deliberate cap.
    #[serde(default)]
    pub file_cap_bytes: Option<u64>,
    /// Alert sound for an incoming chat message ("none"|"bell"|"chime"|"pop").
    #[serde(default = "default_sound")]
    pub sound_message: String,
    /// Alert sound for a new incoming vote, same vocabulary.
    #[serde(default = "default_sound")]
    pub sound_vote: String,
    /// Alert sound for an incoming poke, same vocabulary.
    #[serde(default = "default_sound")]
    pub sound_poke: String,
    /// Send (and show) per-message chat read receipts (local privacy switch,
    /// on by default). Mirrors `molt_core::SessionSettings::read_receipts`.
    #[serde(default = "default_true")]
    pub read_receipts: bool,
}

/// Default alert sound — silent. Mirrors `molt_core::SessionSettings`.
pub fn default_sound() -> String {
    "none".to_string()
}

/// Default for an opt-out boolean — on unless the operator disables it (and
/// present-by-absence in an older `config.toml`).
pub fn default_true() -> bool {
    true
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig {
            workspace_dir: default_workspace_dir(),
            s3_backup: false,
            s3_endpoint: String::new(),
            s3_access_key: String::new(),
            s3_secret_key: String::new(),
            s3_bucket: default_s3_bucket(),
            s3_interval_min: default_s3_interval_min(),
            s3_keep_copies: default_s3_keep_copies(),
            s3_max_bytes: 0,
            s3_plaintext_confirmed: String::new(),
            _removed_media_bucket: None,
            _removed_media_max: None,
            download_dir: default_download_dir(),
            file_cap_bytes: None,
            sound_message: default_sound(),
            sound_vote: default_sound(),
            sound_poke: default_sound(),
            read_receipts: true,
        }
    }
}

/// Transport settings (`[transport]`).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransportConfig {
    /// Anonymity settings for node traffic.
    #[serde(default)]
    pub anonymity: AnonymityConfig,
    /// The Nostr relay pool.
    #[serde(default)]
    pub nostr: NostrConfig,
}

/// Nostr transport settings (`[transport.nostr]`): the relay pool and the
/// relay deadlines. **No relay ships with the app**: the node connects to nothing until
/// its operator adds one and confirms it (`docs_archive/transport/relay_pool.md`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NostrConfig {
    /// The relay pool as `[[transport.nostr.relay]]` tables — **the file
    /// order is the dial priority** (the first entry is tried first).
    #[serde(default)]
    pub relay: Vec<RelayConfig>,
    /// Whether this node may dial NON-onion relays (clearnet, LAN,
    /// loopback — anything reached outside Tor). Off by default. Set by
    /// acknowledging the exposure when confirming such a relay, and cleared
    /// by switching clearnet off; persisted so the decision survives a
    /// restart (ADR-0004 amendment 2026-07-31 — it used to reset on every
    /// start, which made the operator re-perform the same consent forever).
    #[serde(default)]
    pub clearnet_enabled: bool,
    /// Seconds a relay connect may take: dial (an onion rendezvous
    /// included), TLS and WebSocket upgrade (5..=600, else the default).
    /// File-owned like `[node] open_on_start`: never in [`Settings`], so a
    /// save leaves it alone.
    #[serde(default = "default_relay_connect_timeout_secs")]
    pub connect_timeout_secs: u64,
    /// Seconds one publish may wait for the relay's OK on a live
    /// connection (5..=600, else the default). File-owned.
    #[serde(default = "default_relay_publish_timeout_secs")]
    pub publish_timeout_secs: u64,
}

impl Default for NostrConfig {
    fn default() -> Self {
        NostrConfig {
            relay: Vec::new(),
            clearnet_enabled: false,
            connect_timeout_secs: default_relay_connect_timeout_secs(),
            publish_timeout_secs: default_relay_publish_timeout_secs(),
        }
    }
}

/// Default `[transport.nostr] connect_timeout_secs`.
#[must_use]
pub fn default_relay_connect_timeout_secs() -> u64 {
    60
}

/// Default `[transport.nostr] publish_timeout_secs`.
#[must_use]
pub fn default_relay_publish_timeout_secs() -> u64 {
    30
}

/// One relay in the pool. The onion/clearnet kind is deliberately NOT a field:
/// it is derived from the URL wherever it is needed, so a hand-edited file
/// cannot label a clearnet relay as onion and walk through the clearnet gate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayConfig {
    /// `wss://…` (or `ws://…` for a `.onion` host).
    pub url: String,
    /// The operator's persisted "yes, use this relay". Unconfirmed relays are
    /// never dialed, so a relay pasted into the file still connects to
    /// nothing until it is confirmed.
    #[serde(default)]
    pub confirmed: bool,
}

/// How node traffic is anonymized: which network, plus that network's settings.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnonymityConfig {
    /// Which anonymity network to route node traffic over.
    #[serde(default)]
    pub network: AnonymityNetwork,
    /// Local Tor SOCKS proxy settings (used when `network = "tor"`).
    #[serde(default)]
    pub tor: TorConfig,
}

/// Anonymity network selection. Unknown values are rejected by the parser.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnonymityNetwork {
    /// Route over Tor. Explicit opt-in — a fail-closed dialer refuses every
    /// direct dial once this is selected (transport concept §6).
    Tor,
    /// No anonymity network (clearnet) — the shipped default; the user opts
    /// into Tor.
    #[default]
    None,
}

/// Tor settings used when `network = "tor"`: how Tor is provided, plus the
/// parameters that mode needs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TorConfig {
    /// How Tor is provided (local daemon, embedded proxy, or transparent env).
    #[serde(default)]
    pub mode: TorMode,
    /// SOCKS port of the local Tor daemon (only used when `mode = "local"`).
    #[serde(default = "default_tor_port")]
    pub port: u16,
}

impl Default for TorConfig {
    fn default() -> Self {
        TorConfig {
            mode: TorMode::default(),
            port: default_tor_port(),
        }
    }
}

/// How the node reaches the Tor network. Unknown values are rejected by the parser.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TorMode {
    /// Dial an external Tor daemon's local SOCKS proxy (on `port`).
    #[default]
    Local,
    /// Run an integrated Tor proxy inside the node.
    Embedded,
    /// Rely on transparent torification by the environment (Whonix/Tails);
    /// Tor works out of the box, so `port` is ignored.
    Whonix,
}

/// MCP server settings (`[mcp]`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    /// TCP port the MCP server listens on (always available, every mode).
    #[serde(default = "default_mcp_port")]
    pub port: u16,
    /// Which client IP(s) may connect over TCP (allowlist). `"127.0.0.1"` =
    /// loopback only, `"0.0.0.0"` = any, or a comma-separated list.
    #[serde(default = "default_mcp_allow")]
    pub allow: String,
    /// API key every MCP client must present in its `initialize` request.
    #[serde(default)]
    pub token: String,
    /// A SECOND key admitting only the read tools
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.7). Empty or absent = off,
    /// never "unauthenticated". Written here only once one is issued, so a
    /// config an older build still opens stays that way.
    #[serde(default)]
    pub read_token: String,
    /// A third key for the checker of text from outside; as `read_token`.
    #[serde(default)]
    pub check_token: String,
}

impl Default for McpConfig {
    fn default() -> Self {
        McpConfig {
            port: default_mcp_port(),
            allow: default_mcp_allow(),
            token: String::new(),
            read_token: String::new(),
            check_token: String::new(),
        }
    }
}

/// GUI settings (`[ui]`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiConfig {
    /// Initial GUI language (en / de).
    #[serde(default = "default_lang")]
    pub lang: String,
    /// Initial GUI theme (classic / dark / brutalism).
    #[serde(default = "default_theme")]
    pub theme: String,
    /// App-chrome font size in px.
    #[serde(default = "default_font_app")]
    pub font_app: u16,
    /// Wiki-navigator font size in px.
    #[serde(default = "default_font_nav")]
    pub font_nav: u16,
    /// Editor/document font size in px.
    #[serde(default = "default_font_editor")]
    pub font_editor: u16,
    /// LEGACY: a dev build wrote it here; read once, removed on the next
    /// write. Its home is the UI-state file ([`ui_state_path`]).
    #[serde(default)]
    pub discussion_groups_open: Vec<String>,
    /// Which Slint renderer the GUI starts with.
    #[serde(default)]
    pub renderer: Renderer,
}

/// The GUI's renderer, chosen at start. Unknown values are rejected by the
/// parser. `SLINT_BACKEND` still wins over this key, so a one-off trial needs
/// no edit (`docs_archive/ui/wiki_pane_performance.md` §4 step 5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Renderer {
    /// Let Slint pick — the shipped default.
    #[default]
    Auto,
    /// The CPU renderer, which repaints only the dirty region. For machines
    /// without a GPU, where OpenGL is a software rasterizer anyway.
    Software,
    /// OpenGL via femtovg.
    Gl,
}

impl Renderer {
    /// The lowercase wire/config name (`"auto" | "software" | "gl"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Renderer::Auto => "auto",
            Renderer::Software => "software",
            Renderer::Gl => "gl",
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            lang: default_lang(),
            theme: default_theme(),
            font_app: default_font_app(),
            font_nav: default_font_nav(),
            font_editor: default_font_editor(),
            discussion_groups_open: Vec::new(),
            renderer: Renderer::default(),
        }
    }
}

/// The default download destination.
pub fn default_download_dir() -> String {
    "~/Downloads".to_string()
}

/// Default per-group workspace root.
pub fn default_workspace_dir() -> String {
    "~/.moltrepublic/workspaces".to_string()
}

/// Default S3 bucket name. Deliberately inconspicuous — the bucket listing
/// should not advertise what it holds. Mirrors `molt_core::SessionSettings`.
pub fn default_s3_bucket() -> String {
    "media-archive".to_string()
}

/// Default automatic-backup interval (minutes). Mirrors `molt_core::SessionSettings`.
pub fn default_s3_interval_min() -> u16 {
    60
}

/// Default number of automatic-backup copies kept per workspace. Mirrors
/// `molt_core::SessionSettings`.
pub fn default_s3_keep_copies() -> u16 {
    5
}

/// Default MCP server TCP port.
pub fn default_mcp_port() -> u16 {
    4040
}

/// Default local Tor SOCKS port.
pub fn default_tor_port() -> u16 {
    9050
}

/// Default GUI language.
pub fn default_lang() -> String {
    "en".to_string()
}

/// Default MCP client allowlist: loopback only.
pub fn default_mcp_allow() -> String {
    "127.0.0.1".to_string()
}

/// The default app-chrome font size in px (the historical `fs-body`).
pub fn default_font_app() -> u16 {
    14
}

/// The default wiki-navigator font size in px (the historical row size).
pub fn default_font_nav() -> u16 {
    13
}

/// The default editor/document font size in px.
pub fn default_font_editor() -> u16 {
    14
}

/// Default GUI theme.
pub fn default_theme() -> String {
    "classic".to_string()
}

/// Default GUI renderer: Slint's own choice.
pub fn default_renderer() -> String {
    Renderer::Auto.as_str().to_string()
}

/// A fresh random MCP API token: 24 bytes from the OS CSPRNG, hex-encoded.
///
/// `Err` rather than a fallback, and that is the whole point of the
/// signature: it used to open `/dev/urandom` by path and return `""` when
/// that failed — in a sandbox without the device node, or on any non-Unix
/// target, `--generate-config` then wrote `token = ""` and reported success.
/// An empty token then disabled MCP authentication, so the quiet failure
/// handed out an unauthenticated node (today it starts no MCP port).
pub fn random_token() -> Result<String, TokenError> {
    let mut buf = [0u8; 24];
    getrandom::getrandom(&mut buf).map_err(|e| TokenError(e.to_string()))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// The OS CSPRNG was unavailable. There is no safe fallback for a token that
/// gates a network surface, so this is reported rather than papered over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenError(String);

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the OS random source is unavailable: {}", self.0)
    }
}

impl std::error::Error for TokenError {}

// ---------------------------------------------------------------------------
// UI state: view preferences beside config.toml, parsed tolerantly.
// ---------------------------------------------------------------------------

/// View preferences of this node's window. A file of its own because
/// `config.toml` is parsed strictly by every build: a key an older build
/// does not know would stop it from starting after a downgrade.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct UiState {
    /// Discussion groups shown expanded, by kind.
    #[serde(default)]
    pub discussion_groups_open: Vec<String>,
}

/// `<dir>/config.toml` -> `<dir>/config.ui-state.toml`.
pub fn ui_state_path(config: &Path) -> PathBuf {
    let stem = config.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    config.with_file_name(format!("{stem}.ui-state.toml"))
}

/// Parse a UI-state file; unknown keys and kinds are ignored, broken text
/// is `None`.
pub fn parse_ui_state(text: &str) -> Option<UiState> {
    let raw: UiState = toml::from_str(text).ok()?;
    Some(UiState {
        discussion_groups_open: molt_core::discussion_group_kinds(raw.discussion_groups_open.iter().map(String::as_str)),
    })
}

/// The UI-state file's text.
pub fn render_ui_state(state: &UiState) -> String {
    format!(
        "# MoltRepublic window state, rewritten by the app.\ndiscussion_groups_open = {}\n",
        toml_str_array(&state.discussion_groups_open)
    )
}

// ---------------------------------------------------------------------------
// Flat settings: the single source of defaults, used to render and salvage.
// ---------------------------------------------------------------------------

/// A flat view of every configurable value. It is the one place the written
/// defaults live, the target of lenient salvage during `--repair-config`, and
/// the shape the GUI settings panel edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Start without a GUI (MCP-only).
    pub headless: bool,
    /// Per-group workspace root (`~` allowed).
    pub workspace_dir: String,
    /// Automatically back workspaces up to an S3-compatible store.
    pub s3_backup: bool,
    /// S3 endpoint / bucket URL the automatic backup targets.
    pub s3_endpoint: String,
    /// S3 access key id.
    pub s3_access_key: String,
    /// S3 secret key.
    pub s3_secret_key: String,
    /// S3 bucket name.
    pub s3_bucket: String,
    /// Automatic-backup interval in minutes.
    pub s3_interval_min: u16,
    /// How many automatic-backup copies to keep per workspace.
    pub s3_keep_copies: u16,
    /// Byte quota for the backup bucket, 0 = no limit.
    pub s3_max_bytes: u64,
    /// The acknowledged plaintext clearnet endpoint ("" = none).
    pub s3_plaintext_confirmed: String,
    /// Media bucket at the same endpoint/credentials (empty = unconfigured).
    /// Byte quota for the media bucket, 0 = no limit.
    /// Where downloaded chat files land when no explicit destination is given.
    pub download_dir: String,
    /// Per-file byte cap for sharing: absent = no cap, 0 = off.
    pub file_cap_bytes: Option<u64>,
    /// Seconds between two piece publishes of the trickle sender.
    pub mirror_publish_interval_secs: u64,
    /// Piece bytes the trickle sender may publish per UTC day.
    pub mirror_daily_bytes: u64,
    /// Mirrors [`FilesConfig::external_files_bytes`].
    pub external_files_bytes: u64,
    /// Alert sound for an incoming chat message.
    pub sound_message: String,
    /// Alert sound for a new incoming vote.
    pub sound_vote: String,
    /// Alert sound for an incoming poke.
    pub sound_poke: String,
    /// React to pokes and offer poking in the UI (explicit opt-in).
    pub poke_enabled: bool,
    /// Wake command run when a wake trigger fires.
    pub poke_wake_command: String,
    /// Minimum seconds between two wakes.
    pub wake_min_interval_secs: u64,
    /// The triggers that wake.
    pub wake_on: Vec<String>,
    /// Minimum seconds between two `external` wakes.
    pub wake_external_min_interval_secs: u64,
    /// `external` wakes per UTC day.
    pub wake_external_daily_max: u64,
    /// Seconds a wake may run before its script is killed.
    pub wake_timeout_secs: u64,
    /// Show the poke and test wake lines in the group chat.
    pub wake_chat_lines: bool,
    /// Write the log to a daily file as well (read at start).
    pub log_file: bool,
    /// Send (and show) per-message chat read receipts (local privacy switch).
    pub read_receipts: bool,
    /// Anonymity network: `"tor" | "none"`.
    pub anonymity: String,
    /// Tor mode: `"local" | "embedded" | "whonix"`.
    pub tor_mode: String,
    /// Local Tor SOCKS port.
    pub tor_port: u16,
    /// MCP server TCP port.
    pub mcp_port: u16,
    /// MCP client allowlist (`"127.0.0.1" | "0.0.0.0" | comma-separated list`).
    pub mcp_allow: String,
    /// MCP API token clients must present.
    pub mcp_token: String,
    /// The read-only MCP token ("" = no read-only access).
    pub mcp_read_token: String,
    /// The checker's MCP token ("" = off).
    pub mcp_check_token: String,
    /// GUI language: `"en" | "de"`.
    pub lang: String,
    /// GUI theme: `"classic" | "dark" | "brutalism"`.
    pub theme: String,
    /// App-chrome font size in px.
    pub font_app: u16,
    /// Wiki-navigator font size in px.
    pub font_nav: u16,
    /// Editor/document font size in px.
    pub font_editor: u16,
    /// Discussion groups shown expanded, by kind. Never written to
    /// `config.toml`: it lives in the UI-state file ([`ui_state_path`]).
    pub discussion_groups_open: Vec<String>,
    /// GUI renderer: `"auto" | "software" | "gl"`. File-owned - the session
    /// never carries it, so a runtime save keeps whatever the file says.
    pub renderer: String,
    /// The Nostr relay pool in dial-priority order. Empty by default — the
    /// node connects to no relay until its operator adds and confirms one.
    pub relays: Vec<RelayConfig>,
    /// Whether non-onion (clearnet/LAN/loopback) relays may be dialed.
    pub clearnet_relays_enabled: bool,
    /// The purse's daemon URL ("" = none).
    pub wallet_daemon_url: String,
    /// The daemon was confirmed by the operator.
    pub wallet_daemon_confirmed: bool,
    /// The daemon login, `user:password`.
    pub wallet_daemon_login: String,
    /// `mainnet` | `stagenet` | `testnet`.
    pub wallet_network: String,
    /// `[wiki] agent_search`.
    pub wiki_agent_search: bool,
    /// `[wiki] semantic`.
    pub wiki_semantic: bool,
    /// `[wiki] model_dir`.
    pub wiki_model_dir: String,
    /// `[consulate] rest`.
    pub consulate_rest: bool,
    /// `[consulate] mcp`.
    pub consulate_mcp: bool,
    /// `[consulate] bind`.
    pub consulate_bind: String,
    /// `[consulate] port`.
    pub consulate_port: u16,
    /// `[consulate] check`.
    pub consulate_check: bool,
    /// `[consulate] check_command`.
    pub consulate_check_command: String,
}

impl Settings {
    /// Every `[wiki]` key at its default.
    fn wiki_is_default(&self) -> bool {
        !self.wiki_agent_search && !self.wiki_semantic && self.wiki_model_dir.is_empty()
    }

    /// The door's `[consulate]` keys at their defaults.
    fn door_is_default(&self) -> bool {
        let closed = !self.consulate_rest && !self.consulate_mcp;
        closed && self.consulate_bind == default_door_bind() && self.consulate_port == default_door_port()
    }

    /// Every `[consulate]` key at its default.
    fn consulate_is_default(&self) -> bool {
        self.door_is_default() && self.consulate_check && self.consulate_check_command.is_empty()
    }

    /// No daemon, mainnet: nothing to write under `[wallet]`.
    fn wallet_is_default(&self) -> bool {
        self.wallet_daemon_url.is_empty()
            && !self.wallet_daemon_confirmed
            && self.wallet_daemon_login.is_empty()
            && self.wallet_network == molt_core::wallet::default_wallet_network()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            headless: false,
            workspace_dir: default_workspace_dir(),
            s3_backup: false,
            s3_endpoint: String::new(),
            s3_access_key: String::new(),
            s3_secret_key: String::new(),
            s3_bucket: default_s3_bucket(),
            s3_interval_min: default_s3_interval_min(),
            s3_keep_copies: default_s3_keep_copies(),
            s3_max_bytes: 0,
            s3_plaintext_confirmed: String::new(),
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
            wake_min_interval_secs: molt_core::default_wake_min_interval_secs(),
            wake_on: molt_core::default_wake_on(),
            wake_external_min_interval_secs: molt_core::default_wake_external_min_interval_secs(),
            wake_external_daily_max: molt_core::default_wake_external_daily_max(),
            wake_timeout_secs: molt_core::default_wake_timeout_secs(),
            wake_chat_lines: true,
            log_file: true,
            read_receipts: true,
            anonymity: "none".to_string(),
            tor_mode: "local".to_string(),
            tor_port: default_tor_port(),
            mcp_port: default_mcp_port(),
            mcp_allow: default_mcp_allow(),
            mcp_token: String::new(),
            mcp_read_token: String::new(),
            mcp_check_token: String::new(),
            lang: default_lang(),
            theme: default_theme(),
            font_app: default_font_app(),
            font_nav: default_font_nav(),
            font_editor: default_font_editor(),
            discussion_groups_open: Vec::new(),
            renderer: default_renderer(),
            relays: Vec::new(),
            clearnet_relays_enabled: false,
            wallet_daemon_url: String::new(),
            wallet_daemon_confirmed: false,
            wallet_daemon_login: String::new(),
            wallet_network: molt_core::wallet::default_wallet_network(),
            wiki_agent_search: false,
            wiki_semantic: false,
            wiki_model_dir: String::new(),
            consulate_rest: false,
            consulate_mcp: false,
            consulate_bind: default_door_bind(),
            consulate_port: default_door_port(),
            consulate_check: true,
            consulate_check_command: String::new(),
        }
    }
}

impl AnonymityNetwork {
    /// The lowercase wire/config name (`"tor" | "none"`).
    pub fn as_str(self) -> &'static str {
        match self {
            AnonymityNetwork::Tor => "tor",
            AnonymityNetwork::None => "none",
        }
    }
}

impl TorMode {
    /// The lowercase wire/config name (`"local" | "embedded" | "whonix"`).
    pub fn as_str(self) -> &'static str {
        match self {
            TorMode::Local => "local",
            TorMode::Embedded => "embedded",
            TorMode::Whonix => "whonix",
        }
    }
}

impl From<&Config> for Settings {
    /// Flatten a strictly-parsed [`Config`] into the editable [`Settings`] view
    /// the GUI binds to. Lossless for every field the schema carries.
    fn from(c: &Config) -> Self {
        Settings {
            headless: c.node.headless,
            workspace_dir: c.storage.workspace_dir.clone(),
            s3_backup: c.storage.s3_backup,
            s3_endpoint: c.storage.s3_endpoint.clone(),
            s3_access_key: c.storage.s3_access_key.clone(),
            s3_secret_key: c.storage.s3_secret_key.clone(),
            s3_bucket: c.storage.s3_bucket.clone(),
            s3_interval_min: c.storage.s3_interval_min,
            s3_keep_copies: c.storage.s3_keep_copies,
            s3_max_bytes: c.storage.s3_max_bytes,
            s3_plaintext_confirmed: usable_s3_plaintext_confirmed(&c.storage.s3_plaintext_confirmed),
            download_dir: c.storage.download_dir.clone(),
            file_cap_bytes: c.storage.file_cap_bytes,
            mirror_publish_interval_secs: c.files.mirror_publish_interval_secs,
            mirror_daily_bytes: c.files.mirror_daily_bytes,
            external_files_bytes: c.files.external_files_bytes,
            sound_message: c.storage.sound_message.clone(),
            sound_vote: c.storage.sound_vote.clone(),
            sound_poke: c.storage.sound_poke.clone(),
            poke_enabled: c.node.poke_enabled,
            poke_wake_command: c.node.poke_wake_command.clone(),
            wake_min_interval_secs: wake_interval_or_default(c.node.wake_min_interval_secs),
            wake_on: known_wake_reasons(c.node.wake_on.iter().map(String::as_str)),
            wake_external_min_interval_secs: external_interval_or_default(c.node.wake_external_min_interval_secs),
            wake_external_daily_max: external_daily_or_default(c.node.wake_external_daily_max),
            wake_timeout_secs: wake_timeout_or_default(c.node.wake_timeout_secs),
            wake_chat_lines: c.node.wake_chat_lines,
            log_file: c.node.log_file,
            read_receipts: c.storage.read_receipts,
            anonymity: c.transport.anonymity.network.as_str().to_string(),
            tor_mode: c.transport.anonymity.tor.mode.as_str().to_string(),
            tor_port: c.transport.anonymity.tor.port,
            relays: c.transport.nostr.relay.clone(),
            clearnet_relays_enabled: c.transport.nostr.clearnet_enabled,
            mcp_port: c.mcp.port,
            mcp_allow: c.mcp.allow.clone(),
            mcp_token: c.mcp.token.clone(),
            mcp_read_token: c.mcp.read_token.clone(),
            mcp_check_token: c.mcp.check_token.clone(),
            lang: c.ui.lang.clone(),
            theme: c.ui.theme.clone(),
            font_app: c.ui.font_app,
            font_nav: c.ui.font_nav,
            font_editor: c.ui.font_editor,
            discussion_groups_open: molt_core::discussion_group_kinds(c.ui.discussion_groups_open.iter().map(String::as_str)),
            renderer: c.ui.renderer.as_str().to_string(),
            wallet_daemon_confirmed: c.wallet.daemon_confirmed && !usable_daemon_url(&c.wallet.daemon_url).is_empty(),
            wallet_daemon_url: usable_daemon_url(&c.wallet.daemon_url),
            wallet_daemon_login: usable_daemon_login(&c.wallet.daemon_login),
            wallet_network: c.wallet.network.as_str().to_string(),
            wiki_agent_search: c.wiki.agent_search,
            wiki_semantic: c.wiki.semantic,
            wiki_model_dir: c.wiki.model_dir.clone(),
            consulate_rest: c.consulate.rest,
            consulate_mcp: c.consulate.mcp,
            consulate_bind: c.consulate.bind.clone(),
            consulate_port: c.consulate.port,
            consulate_check: c.consulate.check,
            consulate_check_command: c.consulate.check_command.clone(),
        }
    }
}

/// Quote and escape a string as a TOML basic string.
fn toml_str(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// A TOML array of basic strings.
fn toml_str_array(v: &[String]) -> String {
    let items: Vec<String> = v.iter().map(|s| toml_str(s)).collect();
    format!("[{}]", items.join(", "))
}

/// `key = value`, or the commented default: an off-default-only key keeps
/// a generated config readable by a build that predates it.
fn off_default_line(key: &str, value: &str, default: &str) -> String {
    if value == default {
        format!("# {key} = {default}")
    } else {
        format!("{key} = {value}")
    }
}

/// Render a fully-commented, valid `config.toml` from `settings`.
pub fn render(settings: &Settings) -> String {
    format!(
        r#"# MoltRepublic.ai node configuration.

[node]
# true = headless (MCP-only, no GUI).
headless = {headless}
# React to pokes (toast, sound, wake command) and offer poking in the UI.
poke_enabled = {poke_enabled}
# Command run via `sh -c` when a wake trigger fires - wakes a sleeping agent
# harness. "" = off. Context arrives as env vars: MOLT_WAKE_REASON (sorted,
# comma-separated: poked, vote_pending, board, wait_due, test),
# MOLT_WAKE_BY, MOLT_WAKE_WORKSPACE, MOLT_WAKE_PENDING (cards awaiting this
# seat) and MOLT_WAKE_ACTIONS (length of the read_actions list); always QUOTE
# them ("$MOLT_WAKE_BY"). One wake runs at a time; triggers meanwhile merge
# into the next one. Local posture: this file, the GUI, or this node's own
# MCP operator (patch_settings) set it - never another seat.
poke_wake_command = {poke_wake_command}
# Minimum seconds between two wakes, 0..86400.
{wake_interval_line}
# Triggers that wake: "poked", "vote_pending", "board", "wait_due"; and
# "external" (a request from outside, news of a partner DAO, or a vote on one), off unless listed.
{wake_on_line}
# Minimum seconds between two "external" wakes, 0..86400, and how many a UTC day.
{wake_external_interval_line}
{wake_external_daily_line}
# Seconds a wake may run before its script is killed, 1..86400.
{wake_timeout_line}
# Show the poke and test wake lines in the group chat.
{wake_chat_line}
# Also write the log to <config dir>/logs/<config name>/moltd.<UTC date>.log
# (daily, 7 files kept). Read at start.
{log_file_line}
# Workspace id opened at start without a client (a service seat). "" = none.
# A phrase-sealed workspace is only logged as a warning: decrypt it over MCP.
# As a service (scripts/moltd.service): headless = true, and start moltd with
# --mcp-tcp 127.0.0.1:<a port other than [mcp].port> - without it a headless
# node serves stdio and exits on systemd's closed stdin. SIGTERM closes cleanly.
open_on_start = ""

[storage]
# Per-group workspace root. "~" = $HOME.
workspace_dir = {workspace_dir}
# ONE S3 account - endpoint and credentials - shared by every bucket below.
s3_endpoint = {s3_endpoint}
s3_access_key = {s3_access_key}
s3_secret_key = {s3_secret_key}
# Bucket 1: automatic backup of workspaces.
s3_backup = {s3_backup}
s3_bucket = {s3_bucket}
# Automatic-backup interval in minutes.
s3_interval_min = {s3_interval_min}
# Keep at most this many backup copies per workspace.
s3_keep_copies = {s3_keep_copies}
# Byte quota for the backup bucket. 0 = no limit. Counts only the backups this
# node wrote; over the limit the oldest copies go first, never a workspace's
# newest one.
s3_max_bytes = {s3_max_bytes}
# An http:// endpoint on a clearnet host is used only while its exact URL
# stands here (the plaintext acknowledgement).
{s3_plaintext_line}
# Where downloaded chat files land ("~" = $HOME).
download_dir = {download_dir}
# Per-file byte cap for sharing. 0 = file sharing off; absent = no cap.
# 4194304 is the old default and reads as no cap; a deliberate cap near
# 4 MiB uses another value.
{file_cap_line}
# Alert sounds: "none" | "bell" | "chime" | "pop".
sound_message = {sound_message}
sound_vote = {sound_vote}
sound_poke = {sound_poke}
# Send (and show) per-message chat read receipts. false = this node reveals no
# read confirmations and hides others' from its chat view (symmetric).
read_receipts = {read_receipts}

[files]
# The trickle sender: seconds between two piece publishes (at least 1) and
# the piece bytes it may publish per UTC day.
mirror_publish_interval_secs = {mirror_publish_interval_secs}
mirror_daily_bytes = {mirror_daily_bytes}
# Bytes kept of the files that came with requests and messages from outside;
# a sender gets at most a quarter.
{external_files_line}

[mcp]
# MCP server TCP port (UI + headless). Not served while token is empty.
port = {mcp_port}
# allow = which client IPs may connect over TCP:
#   "127.0.0.1" = loopback only (default)
#   "0.0.0.0"   = any address (careful - this exposes the node)
#   or a comma-separated allowlist, e.g. "127.0.0.1, 192.168.1.10"
# Connections from IPs not on the list are refused.
allow = {mcp_allow}
# API key every MCP client must send: HTTP clients as `Authorization: Bearer`
# (http://127.0.0.1:<port>/mcp), line clients as `initialize` params.token.
# Keep it secret; rotate it from the GUI settings. A fresh token is written
# on --generate-config.
token = {mcp_token}
# A second key admitting only the READ tools: set it in the GUI (Settings > MCP)
# or over MCP (patch_settings {{"mcp_read_token": "..."}}, "" revokes); it is
# written here as read_token. Absent = off.
# A third key for the checker of text from outside (patch_settings
# {{"mcp_check_token": "..."}}), written here as check_token. Absent = off.

[transport.anonymity]
# network = "tor" | "none" (default "none" = clearnet). "tor" routes
# every network dial through Tor, fail-closed (no silent clearnet fallback).
network = {anonymity}

[transport.anonymity.tor]
# mode = how Tor is reached (only when network = "tor"):
#   "local"    = external tor daemon SOCKS proxy on `port`
#   "embedded" = in-process tor proxy
#   "whonix"   = transparent torification by env (Whonix/Tails); `port` ignored
mode = {tor_mode}
# Local tor SOCKS port. Used only when mode = "local".
port = {tor_port}

{relay_doc}[transport.nostr]
# May this node dial relays that are NOT onion services (clearnet, LAN,
# loopback)? Off by default. Confirming such a relay with its explicit
# exposure acknowledgement sets this to true and KEEPS it - the decision is
# remembered instead of being asked again after every restart.
clearnet_enabled = {clearnet_enabled}
# Seconds a relay connect may take (dial, Tor circuit, TLS, upgrade) and
# seconds a publish waits for the relay's OK. 5..=600. Commented out so a
# moltd older than v0.0.12 still reads this file; remove the # to set them.
# connect_timeout_secs = {connect_timeout_secs}
# publish_timeout_secs = {publish_timeout_secs}
{relays}
{wallet}
{wiki}
{consulate}
[ui]
# GUI language: "en" | "de".
lang = {lang}
# GUI theme: "classic" | "dark" | "brutalism".
theme = {theme}
# Font sizes in px: app chrome, wiki navigator, editor/document.
font_app = {font_app}
font_nav = {font_nav}
font_editor = {font_editor}
# GUI renderer: "auto" = Slint's default, "software" = CPU renderer with
# partial repaint (no GPU), "gl" = OpenGL via femtovg. Applied at start;
# SLINT_BACKEND overrides it.
renderer = {renderer}
"#,
        headless = settings.headless,
        poke_enabled = settings.poke_enabled,
        poke_wake_command = toml_str(&settings.poke_wake_command),
        wake_interval_line = off_default_line(
            "wake_min_interval_secs",
            &settings.wake_min_interval_secs.to_string(),
            &molt_core::default_wake_min_interval_secs().to_string(),
        ),
        wake_on_line = off_default_line(
            "wake_on",
            &toml_str_array(&settings.wake_on),
            &toml_str_array(&molt_core::default_wake_on()),
        ),
        wake_external_interval_line = off_default_line(
            "wake_external_min_interval_secs",
            &settings.wake_external_min_interval_secs.to_string(),
            &molt_core::default_wake_external_min_interval_secs().to_string(),
        ),
        wake_external_daily_line = off_default_line(
            "wake_external_daily_max",
            &settings.wake_external_daily_max.to_string(),
            &molt_core::default_wake_external_daily_max().to_string(),
        ),
        wake_timeout_line = off_default_line(
            "wake_timeout_secs",
            &settings.wake_timeout_secs.to_string(),
            &molt_core::default_wake_timeout_secs().to_string(),
        ),
        wake_chat_line = off_default_line(
            "wake_chat_lines",
            &settings.wake_chat_lines.to_string(),
            "true",
        ),
        log_file_line = off_default_line("log_file", &settings.log_file.to_string(), "true"),
        workspace_dir = toml_str(&settings.workspace_dir),
        s3_backup = settings.s3_backup,
        s3_endpoint = toml_str(&settings.s3_endpoint),
        s3_access_key = toml_str(&settings.s3_access_key),
        s3_secret_key = toml_str(&settings.s3_secret_key),
        s3_bucket = toml_str(&settings.s3_bucket),
        s3_interval_min = settings.s3_interval_min,
        s3_keep_copies = settings.s3_keep_copies,
        s3_max_bytes = settings.s3_max_bytes,
        s3_plaintext_line = if settings.s3_plaintext_confirmed.is_empty() {
            "# s3_plaintext_confirmed = \"\"".to_string()
        } else {
            format!("s3_plaintext_confirmed = {}", toml_str(&settings.s3_plaintext_confirmed))
        },
        download_dir = toml_str(&settings.download_dir),
        file_cap_line = match settings.file_cap_bytes {
            Some(n) => format!("file_cap_bytes = {n}"),
            None => "# file_cap_bytes = 4194304".to_string(),
        },
        sound_message = toml_str(&settings.sound_message),
        sound_vote = toml_str(&settings.sound_vote),
        sound_poke = toml_str(&settings.sound_poke),
        read_receipts = settings.read_receipts,
        mirror_publish_interval_secs = settings.mirror_publish_interval_secs,
        mirror_daily_bytes = settings.mirror_daily_bytes,
        external_files_line = match settings.external_files_bytes {
            n if n == default_external_files_bytes() => format!("# external_files_bytes = {n}"),
            n => format!("external_files_bytes = {n}"),
        },
        mcp_port = settings.mcp_port,
        mcp_allow = toml_str(&settings.mcp_allow),
        mcp_token = toml_str(&settings.mcp_token),
        anonymity = toml_str(&settings.anonymity),
        tor_mode = toml_str(&settings.tor_mode),
        tor_port = settings.tor_port,
        relay_doc = RELAY_SECTION_DOC,
        relays = render_relays(&settings.relays),
        wallet = render_wallet(settings),
        wiki = render_wiki(settings),
        consulate = render_consulate(settings),
        clearnet_enabled = settings.clearnet_relays_enabled,
        connect_timeout_secs = default_relay_connect_timeout_secs(),
        publish_timeout_secs = default_relay_publish_timeout_secs(),
        lang = toml_str(&settings.lang),
        theme = toml_str(&settings.theme),
        font_app = settings.font_app,
        font_nav = settings.font_nav,
        font_editor = settings.font_editor,
        renderer = toml_str(&settings.renderer),
    )
}

/// The explanatory header of the `[transport.nostr]` section. ONE source for
/// both writers: the generated template ([`render`]) and the retrofit that
/// [`apply`] performs when an older config gains the section for the first
/// time — so a hand-editing operator always finds the same instructions.
const RELAY_SECTION_DOC: &str = "# The Nostr relays this node may use. NO RELAY SHIPS WITH THE APP: the node\n# connects to nothing until you add one below (or in Settings > Nostr relays) AND\n# confirm it. A default relay list would be a default surveillance point.\n#\n# The ORDER of the entries is the dial priority - the first one is tried\n# first. Onion relays connect automatically. A clearnet or local (LAN/\n# loopback) relay must be confirmed WITH its exposure acknowledgement; that\n# also sets clearnet_enabled below and is remembered, so you confirm once\n# rather than after every restart. Switch it off again in Settings > Nostr\n# relays or with the relay_clearnet_session MCP tool.\n#\n# EDITING THIS FILE BY HAND: confirmed and clearnet_enabled are two\n# separate decisions. Writing confirmed = true on a clearnet or local\n# relay does NOT grant dialing outside Tor - set clearnet_enabled = true\n# above as well, or the relay stays in the pool and is never dialed.\n#\n# Add one block per relay (the host below is a placeholder, not a real\n# relay), or let the app manage the list for you:\n#\n#   [[transport.nostr.relay]]\n#   url = \"wss://your-relay.onion\"   # ws:// only for .onion and local addresses\n#   confirmed = false                # nothing is dialed until this is true\n#                                    # (non-onion also needs clearnet_enabled)\n";

/// The `[[transport.nostr.relay]]` tables for [`render`], in pool order —
/// empty (not even a table header) when the pool is empty, so a generated
/// config never suggests a relay.
fn render_relays(relays: &[RelayConfig]) -> String {
    let mut out = String::new();
    for r in relays {
        out.push_str("\n[[transport.nostr.relay]]\n");
        out.push_str(&format!("url = {}\n", toml_str(&r.url)));
        out.push_str(&format!("confirmed = {}\n", r.confirmed));
    }
    out
}

/// The `[wallet]` section for [`render`]: commented out while it holds only
/// defaults, so a generated file still opens on a build that predates it.
fn render_wallet(s: &Settings) -> String {
    let doc = "# The purse's Monero node: https:// or http:// (plaintext on the clearnet).\n\
               # None ships with the app. A non-onion node also needs daemon_confirmed\n\
               # and clearnet_enabled above. daemon_login = \"user:password\" if it asks.\n\
               # network = \"mainnet\" | \"stagenet\" | \"testnet\".\n";
    if s.wallet_is_default() {
        return format!("{doc}# [wallet]\n# daemon_url = \"\"\n");
    }
    let mut out = format!("{doc}[wallet]\n");
    out.push_str(&format!("daemon_url = {}\n", toml_str(&s.wallet_daemon_url)));
    out.push_str(&format!("daemon_confirmed = {}\n", s.wallet_daemon_confirmed));
    if !s.wallet_daemon_login.is_empty() {
        out.push_str(&format!("daemon_login = {}\n", toml_str(&s.wallet_daemon_login)));
    }
    out.push_str(&format!("network = {}\n", toml_str(&s.wallet_network)));
    out
}

/// The `[wiki]` section for [`render`], commented out while at its defaults.
fn render_wiki(s: &Settings) -> String {
    let doc = "# This seat's wiki search; nothing here reaches another seat.\n\
               # agent_search = the agent search tools; semantic = meaning search\n\
               # from the model folder model_dir (the app never downloads one).\n";
    if s.wiki_is_default() {
        return format!(
            "{doc}# [wiki]\n# agent_search = false\n# semantic = false\n# model_dir = \"\"\n"
        );
    }
    format!(
        "{doc}[wiki]\nagent_search = {}\nsemantic = {}\nmodel_dir = {}\n",
        s.wiki_agent_search,
        s.wiki_semantic,
        toml_str(&s.wiki_model_dir)
    )
}

/// The `[consulate]` section for [`render`], commented out while at its
/// defaults.
fn render_consulate(s: &Settings) -> String {
    let doc = "# The door for external clients of the republic, on this machine only.\n\
               # rest, mcp = what it serves; both off = no port.\n\
               # bind = the loopback that must be there; the other one is served too.\n\
               # check = agents read a text from outside only once check_command let it pass.\n\
               # check_command gets at most 200 texts a UTC day; it needs [mcp] token and check_token.\n";
    if s.consulate_is_default() {
        return format!(
            "{doc}# [consulate]\n# rest = false\n# mcp = false\n# bind = \"127.0.0.1\"\n# port = 4050\n# check = true\n# check_command = \"\"\n"
        );
    }
    let mut out = format!(
        "{doc}[consulate]\nrest = {}\nmcp = {}\nbind = {}\nport = {}\n",
        s.consulate_rest,
        s.consulate_mcp,
        toml_str(&s.consulate_bind),
        s.consulate_port
    );
    // off their defaults only: v0.2.0 opens no file that names them
    if !s.consulate_check {
        out.push_str("check = false\n");
    }
    if !s.consulate_check_command.is_empty() {
        out.push_str(&format!("check_command = {}\n", toml_str(&s.consulate_check_command)));
    }
    out
}

/// Lenient parse: keep every field that is present and well-typed, default the
/// rest. A totally unparseable file yields all defaults.
pub fn salvage(text: &str) -> Settings {
    let mut s = Settings::default();
    let Ok(value) = text.parse::<toml::Value>() else {
        return s;
    };

    if let Some(headless) = value
        .get("node")
        .and_then(|n| n.get("headless"))
        .and_then(toml::Value::as_bool)
    {
        s.headless = headless;
    }
    if let Some(node) = value.get("node") {
        if let Some(b) = node.get("poke_enabled").and_then(toml::Value::as_bool) {
            s.poke_enabled = b;
        }
        if let Some(v) = node.get("poke_wake_command").and_then(toml::Value::as_str) {
            s.poke_wake_command = v.to_string();
        }
        if let Some(v) = int_at::<u64>(node, "wake_min_interval_secs") {
            s.wake_min_interval_secs = wake_interval_or_default(v);
        }
        if let Some(v) = node.get("wake_on").and_then(toml::Value::as_array) {
            s.wake_on = known_wake_reasons(v.iter().filter_map(toml::Value::as_str));
        }
        if let Some(v) = int_at::<u64>(node, "wake_external_min_interval_secs") {
            s.wake_external_min_interval_secs = external_interval_or_default(v);
        }
        if let Some(v) = int_at::<u64>(node, "wake_external_daily_max") {
            s.wake_external_daily_max = external_daily_or_default(v);
        }
        if let Some(v) = int_at::<u64>(node, "wake_timeout_secs") {
            s.wake_timeout_secs = wake_timeout_or_default(v);
        }
        if let Some(b) = node.get("wake_chat_lines").and_then(toml::Value::as_bool) {
            s.wake_chat_lines = b;
        }
        if let Some(b) = node.get("log_file").and_then(toml::Value::as_bool) {
            s.log_file = b;
        }
    }
    if let Some(files) = value.get("files") {
        if let Some(v) = files.get("mirror_publish_interval_secs").and_then(toml::Value::as_integer) {
            s.mirror_publish_interval_secs = u64::try_from(v).unwrap_or(1).max(1);
        }
        if let Some(v) = files.get("mirror_daily_bytes").and_then(toml::Value::as_integer) {
            s.mirror_daily_bytes = u64::try_from(v).unwrap_or(0);
        }
        if let Some(v) = int_at::<u64>(files, "external_files_bytes") {
            s.external_files_bytes = v;
        }
    }
    if let Some(storage) = value.get("storage") {
        if let Some(dir) = storage.get("workspace_dir").and_then(toml::Value::as_str) {
            s.workspace_dir = dir.to_string();
        }
        if let Some(b) = storage.get("s3_backup").and_then(toml::Value::as_bool) {
            s.s3_backup = b;
        }
        if let Some(v) = storage.get("download_dir").and_then(toml::Value::as_str) {
            s.download_dir = v.to_string();
        }
        if let Some(v) = storage.get("file_cap_bytes").and_then(toml::Value::as_integer) {
            s.file_cap_bytes = u64::try_from(v).ok().filter(|n| *n != molt_core::LEGACY_FILE_CAP_BYTES);
        }
        if let Some(v) = storage.get("s3_endpoint").and_then(toml::Value::as_str) {
            s.s3_endpoint = v.to_string();
        }
        if let Some(v) = storage.get("s3_access_key").and_then(toml::Value::as_str) {
            s.s3_access_key = v.to_string();
        }
        if let Some(v) = storage.get("s3_secret_key").and_then(toml::Value::as_str) {
            s.s3_secret_key = v.to_string();
        }
        if let Some(v) = storage.get("s3_bucket").and_then(toml::Value::as_str) {
            s.s3_bucket = v.to_string();
        }
        if let Some(v) = int_at::<u16>(storage, "s3_interval_min") {
            s.s3_interval_min = v;
        }
        if let Some(v) = int_at::<u16>(storage, "s3_keep_copies") {
            s.s3_keep_copies = v;
        }
        if let Some(v) = int_at::<u64>(storage, "s3_max_bytes") {
            s.s3_max_bytes = v;
        }
        if let Some(v) = storage.get("s3_plaintext_confirmed").and_then(toml::Value::as_str) {
            s.s3_plaintext_confirmed = usable_s3_plaintext_confirmed(v);
        }
        let valid_sound = |v: &str| matches!(v, "none" | "bell" | "chime" | "pop");
        if let Some(v) = storage.get("sound_message").and_then(toml::Value::as_str) {
            if valid_sound(v) {
                s.sound_message = v.to_string();
            }
        }
        if let Some(v) = storage.get("sound_vote").and_then(toml::Value::as_str) {
            if valid_sound(v) {
                s.sound_vote = v.to_string();
            }
        }
        if let Some(v) = storage.get("sound_poke").and_then(toml::Value::as_str) {
            if valid_sound(v) {
                s.sound_poke = v.to_string();
            }
        }
        if let Some(b) = storage.get("read_receipts").and_then(toml::Value::as_bool) {
            s.read_receipts = b;
        }
    }
    if let Some(anonymity) = value.get("transport").and_then(|t| t.get("anonymity")) {
        if let Some(net) = anonymity.get("network").and_then(toml::Value::as_str) {
            if matches!(net, "tor" | "none") {
                s.anonymity = net.to_string();
            }
        }
        if let Some(tor) = anonymity.get("tor") {
            if let Some(mode) = tor.get("mode").and_then(toml::Value::as_str) {
                if matches!(mode, "local" | "embedded" | "whonix") {
                    s.tor_mode = mode.to_string();
                }
            }
            if let Some(port) = int_at::<u16>(tor, "port") {
                s.tor_port = port;
            }
        }
    }
    // The persisted clearnet decision (ADR-0004 amendment). Absent or
    // malformed salvages as FALSE — a damaged file must never grant
    // non-onion dialing the operator cannot be shown to have chosen.
    if let Some(enabled) = value
        .get("transport")
        .and_then(|t| t.get("nostr"))
        .and_then(|n| n.get("clearnet_enabled"))
        .and_then(toml::Value::as_bool)
    {
        s.clearnet_relays_enabled = enabled;
    }
    // The relay pool salvages entry by entry: one malformed table must not
    // cost the operator the rest of the pool. A relay with no `url` is
    // dropped; `confirmed` defaults to false, so anything salvaged from a
    // damaged file is inert until the operator confirms it again.
    if let Some(relays) = value
        .get("transport")
        .and_then(|t| t.get("nostr"))
        .and_then(|n| n.get("relay"))
        .and_then(toml::Value::as_array)
    {
        s.relays = relays
            .iter()
            .filter_map(|entry| {
                let url = entry.get("url").and_then(toml::Value::as_str)?;
                if url.trim().is_empty() {
                    return None;
                }
                Some(RelayConfig {
                    url: url.trim().to_string(),
                    confirmed: entry
                        .get("confirmed")
                        .and_then(toml::Value::as_bool)
                        .unwrap_or(false),
                })
            })
            .collect();
    }
    if let Some(mcp) = value.get("mcp") {
        if let Some(port) = int_at::<u16>(mcp, "port") {
            s.mcp_port = port;
        }
        if let Some(allow) = mcp.get("allow").and_then(toml::Value::as_str) {
            s.mcp_allow = allow.to_string();
        }
        if let Some(token) = mcp.get("token").and_then(toml::Value::as_str) {
            s.mcp_token = token.to_string();
        }
        if let Some(token) = mcp.get("read_token").and_then(toml::Value::as_str) {
            s.mcp_read_token = token.to_string();
        }
        if let Some(token) = mcp.get("check_token").and_then(toml::Value::as_str) {
            s.mcp_check_token = token.to_string();
        }
    }
    if let Some(wiki) = value.get("wiki") {
        if let Some(v) = wiki.get("agent_search").and_then(toml::Value::as_bool) {
            s.wiki_agent_search = v;
        }
        if let Some(v) = wiki.get("semantic").and_then(toml::Value::as_bool) {
            s.wiki_semantic = v;
        }
        if let Some(v) = wiki.get("model_dir").and_then(toml::Value::as_str) {
            s.wiki_model_dir = v.to_string();
        }
    }
    if let Some(door) = value.get("consulate") {
        if let Some(v) = door.get("rest").and_then(toml::Value::as_bool) {
            s.consulate_rest = v;
        }
        if let Some(v) = door.get("mcp").and_then(toml::Value::as_bool) {
            s.consulate_mcp = v;
        }
        if let Some(v) = door.get("bind").and_then(toml::Value::as_str) {
            s.consulate_bind = v.to_string();
        }
        if let Some(v) = int_at::<u16>(door, "port") {
            s.consulate_port = v;
        }
        if let Some(v) = door.get("check").and_then(toml::Value::as_bool) {
            s.consulate_check = v;
        }
        if let Some(v) = door.get("check_command").and_then(toml::Value::as_str) {
            s.consulate_check_command = v.to_string();
        }
    }
    if let Some(wallet) = value.get("wallet") {
        if let Some(v) = wallet.get("daemon_url").and_then(toml::Value::as_str) {
            s.wallet_daemon_url = usable_daemon_url(v);
        }
        s.wallet_daemon_confirmed = !s.wallet_daemon_url.is_empty()
            && wallet.get("daemon_confirmed").and_then(toml::Value::as_bool).unwrap_or(false);
        if let Some(v) = wallet.get("daemon_login").and_then(toml::Value::as_str) {
            s.wallet_daemon_login = usable_daemon_login(v);
        }
        if let Some(v) = wallet.get("network").and_then(toml::Value::as_str) {
            if molt_core::wallet::WALLET_NETWORKS.contains(&v) {
                s.wallet_network = v.to_string();
            }
        }
    }
    if let Some(ui) = value.get("ui") {
        if let Some(lang) = ui.get("lang").and_then(toml::Value::as_str) {
            s.lang = lang.to_string();
        }
        if let Some(theme) = ui.get("theme").and_then(toml::Value::as_str) {
            if matches!(theme, "classic" | "dark" | "brutalism") {
                s.theme = theme.to_string();
            }
        }
        if let Some(v) = ui.get("font_app").and_then(toml::Value::as_integer) {
            s.font_app = u16::try_from(v).unwrap_or_else(|_| default_font_app());
        }
        if let Some(v) = ui.get("font_nav").and_then(toml::Value::as_integer) {
            s.font_nav = u16::try_from(v).unwrap_or_else(|_| default_font_nav());
        }
        if let Some(v) = ui.get("font_editor").and_then(toml::Value::as_integer) {
            s.font_editor = u16::try_from(v).unwrap_or_else(|_| default_font_editor());
        }
        if let Some(v) = ui.get("discussion_groups_open").and_then(toml::Value::as_array) {
            s.discussion_groups_open = molt_core::discussion_group_kinds(v.iter().filter_map(toml::Value::as_str));
        }
        if let Some(r) = ui.get("renderer").and_then(toml::Value::as_str) {
            if matches!(r, "auto" | "software" | "gl") {
                s.renderer = r.to_string();
            }
        }
    }
    s
}

// ---------------------------------------------------------------------------
// File-level helpers (strict parse, lenient read, round-trip write).
// ---------------------------------------------------------------------------

/// Strictly parse `config.toml` text into a [`Config`] (`deny_unknown_fields`).
/// Callers wrap the error with their own file-path context.
pub fn parse(text: &str) -> Result<Config, toml::de::Error> {
    let mut c: Config = toml::from_str(text)?;
    // the old unconditional default means "no cap" - read so, never
    // rewritten for it (a rewrite would break rollback to an older build)
    if c.storage.file_cap_bytes == Some(molt_core::LEGACY_FILE_CAP_BYTES) {
        c.storage.file_cap_bytes = None;
    }
    Ok(c)
}

/// The retired `network = "nym"`, if this text still selects it.
///
/// The mixnet was never implemented: `Dialer::resolve` answers "nym not
/// implemented" and refuses every dial, so a node configured this way starts
/// fine and then fails silently at its first connection. Worse, the GUI had
/// no dropdown entry for it — the settings panel read it back as "none",
/// which made the draft differ from the stored value forever (an
/// unsaved-changes modal on every exit) and would have written the
/// difference out as a silent downgrade to CLEARNET.
///
/// So it is refused at load, by name, rather than normalized: turning an
/// operator's "anonymize me" into "no anonymity" behind their back is the
/// one outcome worse than refusing to start.
#[must_use]
pub fn selects_retired_nym(text: &str) -> bool {
    text.parse::<toml::Value>()
        .ok()
        .as_ref()
        .and_then(|v| v.get("transport"))
        .and_then(|t| t.get("anonymity"))
        .and_then(|a| a.get("network"))
        .and_then(toml::Value::as_str)
        == Some("nym")
}

/// Whether `text` is syntactically valid TOML (ignores schema validity).
/// Used to distinguish "broken TOML" from "valid TOML, wrong schema".
pub fn is_well_formed(text: &str) -> bool {
    text.parse::<toml::Value>().is_ok()
}

/// `config.toml` -> `config.toml.bak` (keeps the original file name intact).
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".bak");
    path.with_file_name(name)
}


// ---------------------------------------------------------------------------
// Format-preserving runtime rewrite (toml_edit).
// ---------------------------------------------------------------------------

/// Load-time heal for pre-N-demo config files: every old `render()`/`apply()`
/// wrote a `[transport.smp]` section, which the strict boot parse
/// (`deny_unknown_fields`) now rejects — and the save-time heal in [`apply`]
/// can never run for an app that fails to boot. Returns the healed text iff
/// (a) `text` does NOT strict-parse today, (b) dropping `transport.smp` is
/// format-preserving possible, and (c) the result DOES strict-parse — i.e.
/// exactly the legacy-file class, never a general repair (that stays
/// `--repair-config`'s job).
pub fn heal_legacy(text: &str) -> Option<String> {
    heal_legacy_notes(text).map(|(healed, _)| healed)
}

/// [`heal_legacy`] with one note per heal for the operator's terminal -
/// ONE class: the `[transport.smp]` section (fails the strict parse). The
/// old `file_cap_bytes = 4194304` is not a heal: it parses and reads as
/// "no cap" (`LEGACY_FILE_CAP_BYTES`), the file stays as it is.
pub fn heal_legacy_notes(text: &str) -> Option<(String, Vec<String>)> {
    let mut doc: toml_edit::DocumentMut = text.parse().ok()?;
    let removed_smp = doc
        .as_table_mut()
        .get_mut("transport")
        .and_then(toml_edit::Item::as_table_like_mut)
        .map(|transport| transport.remove("smp").is_some())
        .unwrap_or(false);
    if !removed_smp {
        return None;
    }
    let healed = doc.to_string();
    parse(&healed).ok()?;
    Some((
        healed,
        vec!["healed the legacy [transport.smp] section (the SMP transport was removed)".to_string()],
    ))
}

/// Rewrite `text` so it carries exactly the values in `settings`, preserving
/// everything the user hand-wrote into the file: comments, key order, spacing.
///
/// This is the write path of the bi-directional config (see
/// `docs_archive/build/concept-config-bidirection.md`): [`render`] produces our
/// canonical file for `--generate-config`, but a runtime save must not
/// clobber a user-maintained file, so it edits the existing document instead.
/// Fails only when `text` is not parseable TOML — the caller must not guess
/// on a broken file (the user may be mid-edit).
pub fn update(text: &str, settings: &Settings) -> Result<String, toml_edit::TomlError> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    apply(settings, &mut doc);
    Ok(doc.to_string())
}

/// Set exactly the keys that map from [`Settings`] on `doc` — the inverse of
/// `Config → Settings`. Keys keep their position and comments; a key whose
/// value is already correct is left untouched (so even its same-line comment
/// survives); missing tables/keys are created.
pub fn apply(settings: &Settings, doc: &mut toml_edit::DocumentMut) {
    let node = table_at(doc.as_table_mut(), &["node"]);
    set_bool(node, "headless", settings.headless);
    set_bool(node, "poke_enabled", settings.poke_enabled);
    set_str(node, "poke_wake_command", &settings.poke_wake_command);
    // off-default only, like `[files]`: an untouched file stays readable
    // by a build that predates the keys
    set_u64_off_default(node, "wake_min_interval_secs", settings.wake_min_interval_secs, molt_core::default_wake_min_interval_secs());
    if settings.wake_on == molt_core::default_wake_on() {
        node.remove("wake_on");
    } else {
        let current: Option<Vec<&str>> = node
            .get("wake_on")
            .and_then(toml_edit::Item::as_array)
            .map(|a| a.iter().filter_map(toml_edit::Value::as_str).collect());
        if current.as_deref() != Some(&settings.wake_on.iter().map(String::as_str).collect::<Vec<_>>()[..]) {
            let arr: toml_edit::Array = settings.wake_on.iter().map(String::as_str).collect();
            set_item(node, "wake_on", toml_edit::value(arr));
        }
    }
    let (rest, daily) = (settings.wake_external_min_interval_secs, settings.wake_external_daily_max);
    set_u64_off_default(node, "wake_external_min_interval_secs", rest, molt_core::default_wake_external_min_interval_secs());
    set_u64_off_default(node, "wake_external_daily_max", daily, molt_core::default_wake_external_daily_max());
    node.remove("task_wake_lead_min");
    set_u64_off_default(node, "wake_timeout_secs", settings.wake_timeout_secs, molt_core::default_wake_timeout_secs());
    if settings.wake_chat_lines {
        node.remove("wake_chat_lines");
    } else {
        set_bool(node, "wake_chat_lines", false);
    }
    if settings.log_file {
        node.remove("log_file");
    } else {
        set_bool(node, "log_file", false);
    }

    let storage = table_at(doc.as_table_mut(), &["storage"]);
    set_str(storage, "workspace_dir", &settings.workspace_dir);
    set_bool(storage, "s3_backup", settings.s3_backup);
    set_str(storage, "s3_endpoint", &settings.s3_endpoint);
    set_str(storage, "s3_access_key", &settings.s3_access_key);
    set_str(storage, "s3_secret_key", &settings.s3_secret_key);
    set_str(storage, "s3_bucket", &settings.s3_bucket);
    set_int(
        storage,
        "s3_interval_min",
        i64::from(settings.s3_interval_min),
    );
    set_int(
        storage,
        "s3_keep_copies",
        i64::from(settings.s3_keep_copies),
    );
    set_int(
        storage,
        "s3_max_bytes",
        i64::try_from(settings.s3_max_bytes).unwrap_or(i64::MAX),
    );
    // REMOVED 2026-09-04: delete the keys an older build wrote, so the
    // option leaves the file on the first save instead of lingering
    storage.remove("media_s3_bucket");
    storage.remove("media_s3_max_bytes");
    // only while set: an older build refuses the unknown key; a line the
    // loader refused stays as written until a usable value replaces it
    let refused = storage
        .get("s3_plaintext_confirmed")
        .and_then(toml_edit::Item::as_str)
        .is_some_and(|v| !v.trim().is_empty() && usable_s3_plaintext_confirmed(v).is_empty());
    if settings.s3_plaintext_confirmed.is_empty() {
        if !refused {
            storage.remove("s3_plaintext_confirmed");
        }
    } else {
        set_str(storage, "s3_plaintext_confirmed", &settings.s3_plaintext_confirmed);
    }
    set_str(storage, "download_dir", &settings.download_dir);
    match settings.file_cap_bytes {
        Some(n) => set_int(storage, "file_cap_bytes", i64::try_from(n).unwrap_or(i64::MAX)),
        // absent IS the value (no cap): the key must not linger
        None => {
            storage.remove("file_cap_bytes");
        }
    }
    set_str(storage, "sound_message", &settings.sound_message);
    set_str(storage, "sound_vote", &settings.sound_vote);
    set_str(storage, "sound_poke", &settings.sound_poke);
    set_bool(storage, "read_receipts", settings.read_receipts);

    // written only off their defaults: a config an older build (which
    // denies unknown tables) still opens stays that way until the operator
    // actually changes the pace
    let files = table_at(doc.as_table_mut(), &["files"]);
    set_u64_off_default(files, "mirror_publish_interval_secs", settings.mirror_publish_interval_secs, default_mirror_publish_interval_secs());
    set_u64_off_default(files, "mirror_daily_bytes", settings.mirror_daily_bytes, default_mirror_daily_bytes());
    set_u64_off_default(files, "external_files_bytes", settings.external_files_bytes, default_external_files_bytes());
    if files.is_empty() {
        doc.as_table_mut().remove("files");
    }

    let mcp = table_at(doc.as_table_mut(), &["mcp"]);
    set_int(mcp, "port", i64::from(settings.mcp_port));
    set_str(mcp, "allow", &settings.mcp_allow);
    set_str(mcp, "token", &settings.mcp_token);
    // written only once one is issued: an absent key is the value (off),
    // and a config without it still opens on a build that predates it
    for (key, token) in [("read_token", &settings.mcp_read_token), ("check_token", &settings.mcp_check_token)] {
        if token.is_empty() {
            mcp.remove(key);
        } else {
            set_str(mcp, key, token);
        }
    }

    // Heal-once: configs written before the SMP transport was removed carry
    // a [transport.smp] section that the deny_unknown_fields strict parse
    // rejects — dropping it here is the ONE exception to the leave-unknown-
    // keys-alone guarantee, or every save would re-persist a file the
    // hot-reload watcher can never accept.
    if let Some(transport) = doc
        .as_table_mut()
        .get_mut("transport")
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        transport.remove("smp");
    }

    let anon = table_at(doc.as_table_mut(), &["transport", "anonymity"]);
    set_str(anon, "network", &settings.anonymity);

    let tor = table_at(doc.as_table_mut(), &["transport", "anonymity", "tor"]);
    set_str(tor, "mode", &settings.tor_mode);
    set_int(tor, "port", i64::from(settings.tor_port));

    apply_relays(settings, doc);
    apply_wallet(settings, doc);
    apply_wiki(settings, doc);
    apply_consulate(settings, doc);

    let ui = table_at(doc.as_table_mut(), &["ui"]);
    set_str(ui, "lang", &settings.lang);
    set_str(ui, "theme", &settings.theme);
    set_int(ui, "font_app", i64::from(settings.font_app));
    set_int(ui, "font_nav", i64::from(settings.font_nav));
    set_int(ui, "font_editor", i64::from(settings.font_editor));
    // lives in the UI-state file: v0.1.1 refuses an unknown [ui] key
    ui.remove("discussion_groups_open");
    set_str(ui, "renderer", &settings.renderer);
}

/// Write the relay pool as `[[transport.nostr.relay]]` tables in pool order.
///
/// The array is rewritten WHOLESALE — unlike the scalar settings, these
/// entries are app-managed structured data whose order carries meaning (the
/// dial priority), and a merge would have to guess how a hand-reordered file
/// relates to the in-app order. Comments elsewhere in the file keep their
/// format-preserving guarantee; a comment written INSIDE the relay array does
/// not survive a save. An empty pool removes the array entirely, so a config
/// whose relays were all deleted does not keep stale entries.
fn apply_relays(settings: &Settings, doc: &mut toml_edit::DocumentMut) {
    // A config written before the relay pool existed has no [transport.nostr]
    // section at all, so hand-editing operators would never learn the syntax
    // from their own file. Creating it carries the same explanation the
    // generated template has — written ONCE, when the section first appears.
    let fresh_section = doc
        .as_table()
        .get("transport")
        .and_then(toml_edit::Item::as_table_like)
        .map_or(true, |t| t.get("nostr").is_none());
    {
        let nostr = table_at(doc.as_table_mut(), &["transport", "nostr"]);
        set_bool(nostr, "clearnet_enabled", settings.clearnet_relays_enabled);
        if settings.relays.is_empty() {
            nostr.remove("relay");
        } else {
            let mut array = toml_edit::ArrayOfTables::new();
            for r in &settings.relays {
                let mut t = toml_edit::Table::new();
                t.insert("url", toml_edit::value(r.url.clone()));
                t.insert("confirmed", toml_edit::value(r.confirmed));
                array.push(t);
            }
            nostr.insert("relay", toml_edit::Item::ArrayOfTables(array));
        }
    }
    // the header decor is set after the table exists (a second navigation, so
    // the mutable borrow above is already released); an inline-table config
    // (`transport = { nostr = { … } }`) has no header to comment — skipped.
    if let Some(table) = doc
        .get_mut("transport")
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|t| t.get_mut("nostr"))
        .and_then(toml_edit::Item::as_table_mut)
    {
        // A section that already exists but carries NO comment of its own
        // gets the explanation too: it was written by a version whose
        // template predates it, and its operator is exactly the one who would
        // otherwise hand-write `confirmed = true` and never learn that
        // `clearnet_enabled` is a separate decision (2026-08-01 report).
        // A prefix the OPERATOR wrote is never touched — the file's
        // comment-preserving guarantee outranks our explanation.
        let uncommented = table
            .decor()
            .prefix()
            .and_then(toml_edit::RawString::as_str)
            .map_or(true, |p| p.trim().is_empty());
        if fresh_section || uncommented {
            table.decor_mut().set_prefix(format!("\n{RELAY_SECTION_DOC}"));
        }
    }
}

/// `[wallet]` only off its defaults; a login only while one is set. A
/// line the loader refused stays as written until a usable value replaces it.
fn apply_wallet(settings: &Settings, doc: &mut toml_edit::DocumentMut) {
    let refused = |key: &str, usable: fn(&str) -> String| {
        doc.get("wallet")
            .and_then(|w| w.get(key))
            .and_then(toml_edit::Item::as_str)
            .is_some_and(|v| !v.trim().is_empty() && usable(v).is_empty())
    };
    let keep_url = settings.wallet_daemon_url.is_empty() && refused("daemon_url", usable_daemon_url);
    let keep_login =
        settings.wallet_daemon_login.is_empty() && refused("daemon_login", usable_daemon_login);
    if settings.wallet_is_default() && !keep_url && !keep_login {
        doc.as_table_mut().remove("wallet");
        return;
    }
    let wallet = table_at(doc.as_table_mut(), &["wallet"]);
    if !keep_url {
        set_str(wallet, "daemon_url", &settings.wallet_daemon_url);
        set_bool(wallet, "daemon_confirmed", settings.wallet_daemon_confirmed);
    }
    if !keep_login {
        if settings.wallet_daemon_login.is_empty() {
            wallet.remove("daemon_login");
        } else {
            set_str(wallet, "daemon_login", &settings.wallet_daemon_login);
        }
    }
    set_str(wallet, "network", &settings.wallet_network);
}

/// `[wiki]` only off its defaults, so an older build still opens the file.
fn apply_wiki(settings: &Settings, doc: &mut toml_edit::DocumentMut) {
    if settings.wiki_is_default() {
        doc.as_table_mut().remove("wiki");
        return;
    }
    let wiki = table_at(doc.as_table_mut(), &["wiki"]);
    set_bool(wiki, "agent_search", settings.wiki_agent_search);
    set_bool(wiki, "semantic", settings.wiki_semantic);
    set_str(wiki, "model_dir", &settings.wiki_model_dir);
}

/// `[consulate]` only off its defaults, so an older build still opens the
/// file.
fn apply_consulate(settings: &Settings, doc: &mut toml_edit::DocumentMut) {
    if settings.consulate_is_default() {
        doc.as_table_mut().remove("consulate");
        return;
    }
    let door = table_at(doc.as_table_mut(), &["consulate"]);
    set_bool(door, "rest", settings.consulate_rest);
    set_bool(door, "mcp", settings.consulate_mcp);
    set_str(door, "bind", &settings.consulate_bind);
    set_int(door, "port", i64::from(settings.consulate_port));
    // off their defaults only: v0.2.0 opens no file that names them
    if settings.consulate_check {
        door.remove("check");
    } else {
        set_bool(door, "check", false);
    }
    if settings.consulate_check_command.is_empty() {
        door.remove("check_command");
    } else {
        set_str(door, "check_command", &settings.consulate_check_command);
    }
}

/// Walk (and create where missing) the table at `path`. Inline tables the
/// user wrote (`transport = { anonymity = { … } }`) are edited in place;
/// only a non-table value standing where a table belongs is replaced.
fn table_at<'a>(
    mut t: &'a mut dyn toml_edit::TableLike,
    path: &[&str],
) -> &'a mut dyn toml_edit::TableLike {
    for seg in path {
        let missing = !t.get(seg).is_some_and(|i| i.as_table_like().is_some());
        if missing {
            t.insert(seg, toml_edit::table());
        }
        t = t
            .get_mut(seg)
            .and_then(toml_edit::Item::as_table_like_mut)
            .expect("segment was just ensured to be a table");
    }
    t
}

/// Set `key` to `item`. An existing key is updated in place (its Key — and
/// with it the comment block above it — keeps its decor; `insert` would mint
/// a fresh Key and drop that); a missing key is appended.
fn set_item(t: &mut dyn toml_edit::TableLike, key: &str, item: toml_edit::Item) {
    match t.get_mut(key) {
        Some(existing) => *existing = item,
        None => {
            t.insert(key, item);
        }
    }
}

fn set_str(t: &mut dyn toml_edit::TableLike, key: &str, v: &str) {
    if t.get(key).and_then(toml_edit::Item::as_str) != Some(v) {
        set_item(t, key, toml_edit::value(v));
    }
}

fn set_bool(t: &mut dyn toml_edit::TableLike, key: &str, v: bool) {
    if t.get(key).and_then(toml_edit::Item::as_bool) != Some(v) {
        set_item(t, key, toml_edit::value(v));
    }
}

/// `key = v`, or no key at all while `v` is the default.
fn set_u64_off_default(t: &mut dyn toml_edit::TableLike, key: &str, v: u64, default: u64) {
    if v == default {
        t.remove(key);
    } else {
        set_int(t, key, i64::try_from(v).unwrap_or(i64::MAX));
    }
}

/// An in-range integer at `key`; absent, mistyped or out of range is `None`.
fn int_at<T: TryFrom<i64>>(t: &toml::Value, key: &str) -> Option<T> {
    t.get(key).and_then(toml::Value::as_integer).and_then(|v| T::try_from(v).ok())
}

fn set_int(t: &mut dyn toml_edit::TableLike, key: &str, v: i64) {
    if t.get(key).and_then(toml_edit::Item::as_integer) != Some(v) {
        set_item(t, key, toml_edit::value(v));
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_round_trips_and_parses() {
        let text = render(&Settings::default());
        let config: Config = parse(&text).expect("default config must parse");
        assert!(!config.node.headless);
        assert_eq!(config.transport.anonymity.network, AnonymityNetwork::None);
        assert_eq!(config.transport.anonymity.tor.mode, TorMode::Local);
        assert_eq!(config.transport.anonymity.tor.port, default_tor_port());
        assert_eq!(config.mcp.port, default_mcp_port());
        assert_eq!(config.storage.workspace_dir, default_workspace_dir());
    }

    /// Item 11 (wiki UX round): a PRE-FONTS config.toml keeps parsing with
    /// the shipped defaults, a runtime save carries changed sizes into the
    /// `[ui]` table without touching hand-written keys, and render/salvage
    /// round-trip them.
    #[test]
    fn font_sizes_default_and_round_trip() {
        let old = "[ui]\nlang = \"de\"\n";
        let config = parse(old).expect("a pre-fonts config still parses");
        assert_eq!(config.ui.font_app, default_font_app());
        assert_eq!(config.ui.font_nav, default_font_nav());
        assert_eq!(config.ui.font_editor, default_font_editor());
        let s = Settings {
            font_app: 16,
            font_nav: 12,
            font_editor: 15,
            // update() writes the WHOLE live session state — the file's
            // hand-written language is in it, not clobbered by a default
            lang: "de".to_string(),
            ..Settings::default()
        };
        let updated = update(old, &s).expect("runtime save");
        let back = parse(&updated).expect("updated file parses");
        assert_eq!(back.ui.font_app, 16);
        assert_eq!(back.ui.font_nav, 12);
        assert_eq!(back.ui.font_editor, 15);
        assert_eq!(back.ui.lang, "de", "the session's language survives");
        let salvaged = salvage(&render(&s));
        assert_eq!(salvaged.font_app, 16);
        assert_eq!(salvaged.font_nav, 12);
        assert_eq!(salvaged.font_editor, 15);
    }

    /// Every key v0.1.1 accepts, by table (`git show
    /// v0.1.1:crates/molt-config/src/lib.rs`: the `deny_unknown_fields`
    /// structs). A key outside it stops v0.1.1 from starting, and going
    /// back to the previous release must keep working.
    const V0_1_1_KEYS: &[&str] = &[
        "node", "storage", "transport", "mcp", "ui", "files", "wallet",
        "node.headless", "node.poke_enabled", "node.poke_wake_command", "node.wake_min_interval_secs",
        "node.wake_on", "node.task_wake_lead_min", "node.wake_timeout_secs", "node.wake_chat_lines",
        "node.log_file", "node.open_on_start",
        "storage.workspace_dir", "storage.s3_backup", "storage.s3_endpoint", "storage.s3_access_key",
        "storage.s3_secret_key", "storage.s3_bucket", "storage.s3_interval_min", "storage.s3_keep_copies",
        "storage.s3_max_bytes", "storage.s3_plaintext_confirmed", "storage.media_s3_bucket",
        "storage.media_s3_max_bytes", "storage.download_dir", "storage.file_cap_bytes",
        "storage.sound_message", "storage.sound_vote", "storage.sound_poke", "storage.read_receipts",
        "transport.anonymity", "transport.nostr", "transport.anonymity.network", "transport.anonymity.tor",
        "transport.anonymity.tor.mode", "transport.anonymity.tor.port",
        "transport.nostr.relay", "transport.nostr.clearnet_enabled", "transport.nostr.connect_timeout_secs",
        "transport.nostr.publish_timeout_secs", "transport.nostr.relay.url", "transport.nostr.relay.confirmed",
        "mcp.port", "mcp.allow", "mcp.token", "mcp.read_token",
        "ui.lang", "ui.theme", "ui.font_app", "ui.font_nav", "ui.font_editor", "ui.renderer",
        "files.mirror_publish_interval_secs", "files.mirror_daily_bytes", "files.external_files_bytes",
        "wallet.daemon_url", "wallet.daemon_confirmed", "wallet.daemon_login", "wallet.network",
    ];

    fn keys_outside_v0_1_1(text: &str) -> Vec<String> {
        fn walk(prefix: &str, v: &toml::Value, out: &mut Vec<String>) {
            match v {
                toml::Value::Table(t) => {
                    for (k, v) in t {
                        let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                        if !V0_1_1_KEYS.contains(&path.as_str()) {
                            out.push(path.clone());
                        }
                        walk(&path, v, out);
                    }
                }
                toml::Value::Array(a) => a.iter().for_each(|v| walk(prefix, v, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk("", &text.parse::<toml::Value>().expect("toml"), &mut out);
        out
    }

    /// What this build writes, a v0.1.1 node still reads: the template and
    /// a runtime save carry no key outside v0.1.1's schema, whatever the
    /// settings hold.
    #[test]
    fn a_written_config_stays_readable_by_v0_1_1() {
        // `[wiki]`, `[consulate]` and the `external` limits postdate v0.1.1: written only
        // once the operator sets them
        let s = Settings {
            discussion_groups_open: vec!["memory".to_string()],
            wiki_agent_search: false,
            wiki_semantic: false,
            wiki_model_dir: String::new(),
            consulate_rest: false,
            consulate_mcp: false,
            consulate_bind: default_door_bind(),
            consulate_port: default_door_port(),
            consulate_check: true,
            consulate_check_command: String::new(),
            mcp_check_token: String::new(),
            wake_external_min_interval_secs: molt_core::default_wake_external_min_interval_secs(),
            wake_external_daily_max: molt_core::default_wake_external_daily_max(),
            ..non_default_settings()
        };
        let rendered = render(&s);
        assert_eq!(keys_outside_v0_1_1(&rendered), Vec::<String>::new());
        let saved = update(&rendered, &s).expect("update");
        assert_eq!(keys_outside_v0_1_1(&saved), Vec::<String>::new());
    }

    /// A config a dev build wrote with `[ui] discussion_groups_open` still
    /// parses, hands its value over once, and the next write drops it.
    #[test]
    fn a_legacy_groups_key_is_read_once_and_dropped_on_the_next_write() {
        let legacy = "[ui]\nlang = \"de\"\ndiscussion_groups_open = [\"memory\", \"chat\", \"bogus\"]\n";
        let s = Settings::from(&parse(legacy).expect("still parses"));
        assert_eq!(s.discussion_groups_open, ["memory"]);
        assert_eq!(salvage(legacy).discussion_groups_open, ["memory"]);
        let saved = update(legacy, &s).expect("update");
        assert!(!saved.contains("discussion_groups_open"), "{saved}");
        assert_eq!(keys_outside_v0_1_1(&saved), Vec::<String>::new());
    }

    /// The UI-state file sits beside the config, round-trips, and ignores
    /// what it does not know.
    #[test]
    fn the_ui_state_file_round_trips_tolerantly() {
        assert_eq!(
            ui_state_path(Path::new("/etc/molt/node-a.toml")),
            PathBuf::from("/etc/molt/node-a.ui-state.toml")
        );
        let state = UiState { discussion_groups_open: vec!["memory".to_string(), "organization".to_string()] };
        assert_eq!(parse_ui_state(&render_ui_state(&state)), Some(state));
        let future = "discussion_groups_open = [\"memory\", \"bogus\"]\nsplitter = 3\n[later]\nx = 1\n";
        assert_eq!(parse_ui_state(future).map(|s| s.discussion_groups_open), Some(vec!["memory".to_string()]));
        assert_eq!(parse_ui_state("not = = toml"), None);
    }

    /// §4 step 5 of `docs_archive/ui/wiki_pane_performance.md` (F1/F2): the renderer
    /// is a config key, not an env var somebody has to remember. An older
    /// config has none and keeps its default; a typo is a hard error like
    /// every other unknown value.
    #[test]
    fn renderer_defaults_to_auto_and_an_old_config_keeps_parsing() {
        let old = "[ui]\nlang = \"de\"\n";
        let config = parse(old).expect("a pre-renderer config still parses");
        assert_eq!(config.ui.renderer, Renderer::Auto);
        assert_eq!(Settings::default().renderer, "auto");
    }

    #[test]
    fn every_renderer_value_round_trips_through_render_salvage_and_update() {
        for (value, parsed) in [
            ("auto", Renderer::Auto),
            ("software", Renderer::Software),
            ("gl", Renderer::Gl),
        ] {
            let s = Settings {
                renderer: value.to_string(),
                ..Settings::default()
            };
            let text = render(&s);
            assert_eq!(
                parse(&text).expect("rendered config parses").ui.renderer,
                parsed
            );
            assert_eq!(salvage(&text).renderer, value, "salvage keeps {value}");
            let updated = update("[ui]\nlang = \"de\"\n", &s).expect("runtime save");
            assert_eq!(
                parse(&updated).expect("updated file parses").ui.renderer,
                parsed
            );
        }
        // the lenient path drops a value the strict parser would refuse
        assert_eq!(
            salvage("[ui]\nrenderer = \"vulkan\"\n").renderer,
            "auto",
            "salvage defaults an unreadable renderer"
        );
    }

    #[test]
    fn an_unknown_renderer_is_a_hard_config_error() {
        assert!(parse("[ui]\nrenderer = \"vulkan\"\n").is_err());
        assert!(
            parse("[ui]\nrenderer = \"GL\"\n").is_err(),
            "values are lowercase"
        );
        assert!(parse("[ui]\nrenderer = 1\n").is_err());
    }

    /// The generated config is where an operator meets the key, so it ships
    /// with the choice spelled out.
    #[test]
    fn the_generated_config_documents_the_renderer_key() {
        let text = render(&Settings::default());
        assert!(text.contains("renderer = \"auto\""), "{text}");
        let comment: String = text
            .lines()
            .filter(|l| l.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        for word in ["\"auto\"", "\"software\"", "\"gl\"", "SLINT_BACKEND"] {
            assert!(
                comment.contains(word),
                "the renderer comment must name {word}:\n{comment}"
            );
        }
    }

    /// The media bucket was REMOVED on 2026-09-04 (nothing ever wrote to
    /// it). A config.toml in the field still carries its two keys, and
    /// `deny_unknown_fields` would refuse the whole file over them - so a
    /// running node must keep booting, and the keys must leave the file on
    /// the first save rather than lingering as a dead option.
    #[test]
    fn a_config_carrying_the_removed_media_keys_still_boots_and_loses_them() {
        // the two keys where an older build wrote them: inside [storage]
        let older: String = {
            let mut out = Vec::new();
            for line in render(&Settings::default()).lines() {
                out.push(line.to_string());
                if line.starts_with("s3_max_bytes = ") {
                    out.push("media_s3_bucket = \"vacation-clips\"".to_string());
                    out.push("media_s3_max_bytes = 5000".to_string());
                }
            }
            out.join("\n")
        };
        let c = parse(&older).expect("a config with the removed keys still parses");
        assert_eq!(c.storage.s3_bucket, default_s3_bucket(), "the rest is read");

        // …and a save drops them
        let saved = update(&older, &Settings::default()).expect("update");
        assert!(
            !saved.lines().any(|l| l.trim_start().starts_with("media_s3_")),
            "the removed keys must not survive a save"
        );
        assert!(parse(&saved).is_ok());
    }

    /// `[node] open_on_start` is FILE-OWNED like `renderer`: a boot choice
    /// the session never carries, so a runtime save must leave the file's
    /// value alone instead of blanking it.
    #[test]
    fn open_on_start_is_a_file_owned_node_key() {
        let text = render(&Settings::default());
        assert!(text.contains("open_on_start = \"\""), "{text}");
        assert_eq!(parse(&text).expect("parses").node.open_on_start, "");
        let edited = text.replace("open_on_start = \"\"", "open_on_start = \"ws-1234\"");
        assert_eq!(parse(&edited).expect("parses").node.open_on_start, "ws-1234");
        let saved = update(&edited, &Settings::default()).expect("update");
        assert_eq!(parse(&saved).expect("parses").node.open_on_start, "ws-1234");
    }

    /// The relay deadlines are FILE-OWNED: the template writes the
    /// defaults, a hand edit parses, a runtime save keeps it, and a config
    /// without the keys reads the defaults.
    #[test]
    fn relay_timeouts_are_file_owned_transport_keys() {
        let text = render(&Settings::default());
        // commented out: an older moltd (deny_unknown_fields) still reads a
        // file this build wrote, and the defaults apply
        assert!(text.contains("# connect_timeout_secs = 60"), "{text}");
        assert!(text.contains("# publish_timeout_secs = 30"), "{text}");
        let fresh = parse(&text).expect("parses").transport.nostr;
        assert_eq!((fresh.connect_timeout_secs, fresh.publish_timeout_secs), (60, 30));
        let edited = text
            .replace("# connect_timeout_secs = 60", "connect_timeout_secs = 120")
            .replace("# publish_timeout_secs = 30", "publish_timeout_secs = 45");
        let saved = update(&edited, &Settings::default()).expect("update");
        let nostr = parse(&saved).expect("parses").transport.nostr;
        assert_eq!((nostr.connect_timeout_secs, nostr.publish_timeout_secs), (120, 45));
        let bare = parse("[transport.nostr]\nclearnet_enabled = false\n").expect("parses");
        assert_eq!(bare.transport.nostr.connect_timeout_secs, 60);
        assert_eq!(bare.transport.nostr.publish_timeout_secs, 30);
    }

    const WAKE_KEYS: [&str; 6] = [
        "wake_min_interval_secs",
        "wake_on",
        "wake_external_min_interval_secs",
        "wake_external_daily_max",
        "wake_timeout_secs",
        "wake_chat_lines",
    ];

    /// §6.2: the wake keys are off-default only, so a generated config
    /// still opens on a build that predates them.
    #[test]
    fn the_wake_keys_default_when_absent_and_are_written_off_default_only() {
        let old = "[node]\npoke_wake_command = \"true\"\n";
        let s = Settings::from(&parse(old).expect("an old config parses"));
        assert_eq!(s.wake_min_interval_secs, 300);
        assert_eq!(s.wake_on, ["poked", "vote_pending", "board", "wait_due"]);

        let text = render(&Settings::default());
        assert_eq!((s.wake_timeout_secs, s.wake_chat_lines), (600, true));
        for key in WAKE_KEYS {
            assert!(text.contains(&format!("# {key} = ")), "{key} documented: {text}");
            assert!(!text.lines().any(|l| l.starts_with(key)), "{key} off-default only");
        }
        let base = update(old, &s).expect("update");
        for key in WAKE_KEYS {
            assert!(!base.contains(key), "{base}");
        }

        let off = Settings {
            wake_min_interval_secs: 60,
            wake_on: vec!["wait_due".to_string()],
            wake_timeout_secs: 30,
            wake_chat_lines: false,
            ..Settings::default()
        };
        let off = Settings { poke_wake_command: "true".to_string(), ..off };
        let saved = update(&base, &off).expect("update");
        let back = Settings::from(&parse(&saved).expect("parses"));
        assert_eq!(
            (back.wake_min_interval_secs, back.wake_on.clone()),
            (60, vec!["wait_due".to_string()])
        );
        assert_eq!((back.wake_timeout_secs, back.wake_chat_lines), (30, false));
        let salvaged = salvage(&render(&off));
        assert_eq!(salvaged.wake_on, ["wait_due"]);
        assert_eq!((salvaged.wake_timeout_secs, salvaged.wake_chat_lines), (30, false));
        let reset = update(&saved, &s).expect("update");
        assert_eq!(reset, base, "back at the defaults the keys leave the file");
    }

    #[test]
    fn an_absent_wake_on_leaves_external_off() {
        for text in ["", "[node]\n", "[node]\npoke_wake_command = \"true\"\n"] {
            let s = Settings::from(&parse(text).expect("parses"));
            assert_eq!(s.wake_on, ["poked", "vote_pending", "board", "wait_due"], "{text}");
            assert!(!salvage(text).wake_on.iter().any(|r| r == "external"), "{text}");
        }
        assert_eq!(Settings::default().wake_on, molt_core::default_wake_on());
    }

    /// Off unless asked for, and an older build reads a file that never was.
    #[test]
    fn the_door_for_clients_is_off_and_unwritten_by_default() {
        for text in ["", "[consulate]\n", "[consulate]\nbind = \"127.0.0.1\"\n"] {
            let s = Settings::from(&parse(text).expect("parses"));
            assert!(!s.consulate_rest && !s.consulate_mcp, "{text}");
            assert_eq!((s.consulate_bind.as_str(), s.consulate_port), ("127.0.0.1", 4050));
        }
        let base = update("", &Settings::default()).expect("update");
        assert!(!base.contains("[consulate]"), "{base}");
        assert!(!render(&Settings::default()).lines().any(|l| l == "[consulate]"));
        let on = Settings { consulate_rest: true, consulate_port: 5_000, ..Settings::default() };
        let saved = update(&base, &on).expect("update");
        for back in [Settings::from(&parse(&saved).expect("parses")), salvage(&render(&on))] {
            assert_eq!(back, on);
        }
        assert_eq!(update(&saved, &Settings::default()).expect("update"), base, "back at the defaults it leaves the file");
        // a file from elsewhere still opens the node; the listener refuses it
        let wide = Settings::from(&parse("[consulate]\nrest = true\nbind = \"0.0.0.0\"\n").expect("parses"));
        assert_eq!(wide.consulate_bind, "0.0.0.0");
        assert!(parse("[consulate]\nallow = \"0.0.0.0\"\n").is_err());
    }

    /// The four names written out stay what they are, and `external` beside
    /// them survives a save, a repair and the way back.
    #[test]
    fn external_is_kept_once_named() {
        let four = "[node]\nwake_on = [\"poked\", \"vote_pending\", \"board\", \"wait_due\"]\n";
        let s = Settings::from(&parse(four).expect("parses"));
        assert_eq!(s.wake_on, molt_core::default_wake_on());

        let on = Settings {
            wake_on: molt_core::wake::WAKE_REASONS.map(str::to_string).to_vec(),
            wake_external_min_interval_secs: 60,
            wake_external_daily_max: 0,
            ..Settings::default()
        };
        let saved = update("[node]\n", &on).expect("update");
        assert!(saved.contains("\"external\""), "{saved}");
        for back in [Settings::from(&parse(&saved).expect("parses")), salvage(&render(&on))] {
            assert_eq!(back.wake_on, on.wake_on);
            assert_eq!((back.wake_external_min_interval_secs, back.wake_external_daily_max), (60, 0));
        }
        let wild = "[node]\nwake_external_min_interval_secs = 86401\nwake_external_daily_max = 1441\n";
        for back in [Settings::from(&parse(wild).expect("parses")), salvage(wild)] {
            assert_eq!((back.wake_external_min_interval_secs, back.wake_external_daily_max), (900, 24));
        }
    }

    /// `[node] log_file`: on when absent, written off-default only, and a
    /// repair keeps an `false`.
    #[test]
    fn log_file_defaults_on_and_round_trips() {
        let old = "[node]\nheadless = true\n";
        let s = Settings::from(&parse(old).expect("an old config parses"));
        assert!(s.log_file);
        let text = render(&Settings::default());
        assert!(text.contains("# log_file = true"), "{text}");
        let base = update(old, &s).expect("update");
        assert!(!base.contains("log_file"), "{base}");

        let off = Settings { log_file: false, ..s.clone() };
        let saved = update(&base, &off).expect("update");
        assert!(saved.contains("log_file = false"), "{saved}");
        assert!(!Settings::from(&parse(&saved).expect("parses")).log_file);
        assert!(!salvage(&render(&off)).log_file);
        assert_eq!(update(&saved, &s).expect("update"), base);
    }

    #[test]
    fn the_log_dir_is_named_after_the_config_file() {
        let dir = |p: &str| log_dir(Path::new(p));
        assert_eq!(dir("/home/u/.moltrepublic/config.toml"), Path::new("/home/u/.moltrepublic/logs/config"));
        assert_eq!(dir("/srv/a/config1.toml"), Path::new("/srv/a/logs/config1"));
        assert_ne!(dir("/srv/a/config.toml"), dir("/srv/a/config1.toml"));
        assert_eq!(dir("node.toml"), Path::new("logs/node"));
    }

    /// D6: a config naming the Kanban reasons keeps working; a write
    /// emits the new names.
    #[test]
    fn the_kanban_wake_names_read_as_board_and_wait_due() {
        let old = "[node]\npoke_wake_command = \"true\"\nwake_on = [\"task_start\", \"kanban\", \"board\"]\n";
        let s = Settings::from(&parse(old).expect("parses"));
        assert_eq!(s.wake_on, ["board", "wait_due"]);
        assert_eq!(salvage(old).wake_on, ["board", "wait_due"]);
        let saved = update(old, &s).expect("update");
        assert!(saved.contains("wake_on = [\"board\", \"wait_due\"]"), "{saved}");
        assert!(!saved.contains("kanban") && !saved.contains("task_start"), "{saved}");
        assert_eq!(Settings::from(&parse(&saved).expect("parses")).wake_on, ["board", "wait_due"]);
    }

    /// The retired `task_wake_lead_min` of an older file loads, strict and
    /// salvaged, and a save drops it.
    #[test]
    fn a_retired_wake_lead_key_loads_and_leaves_on_save() {
        let old = "[node]\ntask_wake_lead_min = 30\nwake_timeout_secs = 45\n";
        let s = Settings::from(&parse(old).expect("an old config parses"));
        assert_eq!(s.wake_timeout_secs, 45);
        assert_eq!(salvage(old).wake_timeout_secs, 45);
        let saved = update(old, &s).expect("update");
        assert!(!saved.contains("task_wake_lead_min"), "{saved}");
        assert!(saved.contains("wake_timeout_secs = 45"), "{saved}");
    }

    /// An out-of-range value or an unknown reason never reaches the engine.
    #[test]
    fn bad_wake_values_fall_back() {
        let s = salvage(
            "[node]\nwake_min_interval_secs = 90000\nwake_timeout_secs = 0\nwake_on = [\"kanban\", \"bogus\"]\n",
        );
        assert_eq!(s.wake_min_interval_secs, 300);
        assert_eq!(s.wake_timeout_secs, 600);
        assert_eq!(s.wake_on, ["board"]);
        let strict = parse("[node]\nwake_min_interval_secs = 90000\nwake_on = [\"bogus\"]\n")
            .expect("parses");
        let s = Settings::from(&strict);
        assert_eq!(s.wake_min_interval_secs, 300);
        assert!(s.wake_on.is_empty());
    }

    /// ADR-0007: the operator's agent may set the command over MCP.
    #[test]
    fn the_template_no_longer_claims_mcp_cannot_set_the_wake_command() {
        let text = render(&Settings::default());
        assert!(!text.contains("no MCP client may plant one"), "{text}");
        assert!(text.contains("patch_settings"), "{text}");
    }

    #[test]
    fn unknown_field_is_rejected() {
        let text = format!("{}\nbogus_key = 1\n", render(&Settings::default()));
        assert!(
            parse(&text).is_err(),
            "deny_unknown_fields must reject typos"
        );
        assert!(is_well_formed(&text), "but it is still well-formed TOML");
    }

    #[test]
    fn salvage_fills_defaults_for_garbage() {
        let s = salvage("this is not::: toml");
        assert_eq!(s.anonymity, "none");
        assert_eq!(s.tor_mode, "local");
        assert_eq!(s.tor_port, default_tor_port());
        assert_eq!(s.mcp_port, default_mcp_port());
        assert!(!is_well_formed("this is not::: toml"));
    }

    #[test]
    fn salvage_keeps_valid_fields_and_drops_bad_ones() {
        let s = salvage(
            "[storage]\nworkspace_dir = \"/data/molt\"\n\
             [transport.anonymity]\nnetwork = \"bogus\"\n\
             [transport.anonymity.tor]\nmode = \"embedded\"\nport = 9150\n\
             [mcp]\nport = 5050\n",
        );
        assert_eq!(s.workspace_dir, "/data/molt");
        assert_eq!(s.mcp_port, 5050);
        assert_eq!(s.tor_mode, "embedded");
        assert_eq!(s.tor_port, 9150);
        assert_eq!(
            s.anonymity, "none",
            "an invalid anonymity network falls back to the shipped default"
        );
    }

    #[test]
    fn default_anonymity_is_none() {
        // The shipped default is clearnet (network = "none"): a fresh install
        // preserves today's behaviour and the user opts into Tor explicitly.
        assert_eq!(AnonymityNetwork::default(), AnonymityNetwork::None);
        assert_eq!(Settings::default().anonymity, "none");
        let config = parse(&render(&Settings::default())).expect("parse default");
        assert_eq!(config.transport.anonymity.network, AnonymityNetwork::None);
    }

    #[test]
    fn settings_round_trip_through_render_and_salvage() {
        // A non-default Settings survives a render -> salvage round-trip
        // unchanged: this is the property the GUI relies on when it writes a
        // runtime edit and the file is later read back.
        let original = non_default_settings();
        let salvaged = salvage(&render(&original));
        // …with ONE deliberate exception: the read-only MCP key is not in
        // the template, so a config generated by this build still opens on
        // one that predates the key (`deny_unknown_fields`). It reaches the
        // file only through `apply`, once the operator issues one. The
        // checker's key likewise.
        assert_eq!(
            salvaged.mcp_read_token, "",
            "the template must not carry the read-only key"
        );
        assert_eq!(salvaged.mcp_check_token, "");
        assert_eq!(
            Settings {
                mcp_check_token: original.mcp_check_token.clone(),
                mcp_read_token: original.mcp_read_token.clone(),
                discussion_groups_open: original.discussion_groups_open.clone(),
                ..salvaged
            },
            original
        );
        assert!(salvaged.discussion_groups_open.is_empty(), "the UI-state file holds them");
        // And the rendered text is accepted by the strict parser too.
        assert!(parse(&render(&original)).is_ok());
    }

    /// …but `apply` does carry it, and REMOVES it again on revoke, so an
    /// emptied key cannot linger in the file as a live credential.
    #[test]
    fn the_read_only_key_is_written_on_issue_and_removed_on_revoke() {
        let issued = non_default_settings();
        let text = update(&render(&issued), &issued).expect("update");
        assert!(text.contains("read_token = \"0ddba11feed1eaf5\""));
        assert_eq!(salvage(&text).mcp_read_token, issued.mcp_read_token);

        let revoked = Settings {
            mcp_read_token: String::new(),
            ..issued
        };
        let text = update(&text, &revoked).expect("update");
        assert!(
            !text.lines().any(|l| l.trim_start().starts_with("read_token")),
            "a revoked key must not linger"
        );
        assert!(parse(&text).is_ok());
    }

    /// On without a key in the file; v0.2.0 opens every file whose check
    /// was left alone, one with an open door too.
    #[test]
    fn the_check_is_on_and_written_only_off_its_defaults() {
        for text in ["", "[consulate]\nrest = true\n"] {
            let s = Settings::from(&parse(text).expect("parses"));
            assert!(s.consulate_check && s.consulate_check_command.is_empty() && s.mcp_check_token.is_empty(), "{text}");
            assert!(salvage(text).consulate_check, "{text}");
        }
        let open = Settings { consulate_rest: true, ..Settings::default() };
        let base = update("", &open).expect("update");
        for text in [&base, &render(&open)] {
            assert!(!text.lines().any(|l| l.starts_with("check")), "{text}");
        }
        let set = Settings {
            consulate_check: false,
            consulate_check_command: "check --once".to_string(),
            mcp_check_token: "5ca1ab1e5ca1ab1e".to_string(),
            ..open.clone()
        };
        let saved = update(&base, &set).expect("update");
        assert_eq!(Settings::from(&parse(&saved).expect("parses")), set);
        assert_eq!(salvage(&saved), set);
        assert_eq!(update(&saved, &open).expect("update"), base, "back at the defaults they leave the file");
        let only = Settings { consulate_check: false, ..Settings::default() };
        assert!(!salvage(&update("", &only).expect("update")).consulate_check);
        assert!(!salvage(&render(&only)).consulate_check);
    }

    /// A settings value with every field off its default.
    fn non_default_settings() -> Settings {
        Settings {
            headless: true,
            workspace_dir: "/srv/molt/ws".to_string(),
            s3_backup: true,
            s3_endpoint: "https://s3.example.org".to_string(),
            s3_access_key: "AK".to_string(),
            s3_secret_key: "SK".to_string(),
            s3_bucket: "holiday-pics".to_string(),
            s3_interval_min: 15,
            s3_keep_copies: 9,
            s3_max_bytes: 20 * 1024 * 1024 * 1024,
            s3_plaintext_confirmed: "http://s3.example.org".to_string(),
            // a SECOND bucket at the same endpoint and credentials
            sound_message: "chime".to_string(),
            sound_vote: "pop".to_string(),
            sound_poke: "bell".to_string(),
            poke_enabled: true,
            poke_wake_command: "claude -p 'check your seat'".to_string(),
            wake_min_interval_secs: 0,
            wake_on: vec!["poked".to_string(), "board".to_string()],
            wake_external_min_interval_secs: 60,
            wake_external_daily_max: 3,
            wake_timeout_secs: 45,
            wake_chat_lines: false,
            log_file: false,
            read_receipts: false,
            anonymity: "tor".to_string(),
            tor_mode: "whonix".to_string(),
            tor_port: 9150,
            download_dir: "/srv/molt/downloads".to_string(),
            file_cap_bytes: Some(8 * 1024 * 1024),
            mirror_publish_interval_secs: 20,
            mirror_daily_bytes: 1024,
            external_files_bytes: 4096,
            mcp_port: 5151,
            mcp_allow: "127.0.0.1, 192.168.1.10".to_string(),
            mcp_token: "deadbeefcafef00d".to_string(),
            mcp_read_token: "0ddba11feed1eaf5".to_string(),
            mcp_check_token: "5ca1ab1e5ca1ab1e".to_string(),
            lang: "de".to_string(),
            theme: "brutalism".to_string(),
            renderer: "software".to_string(),
            wiki_agent_search: true,
            wiki_semantic: true,
            wiki_model_dir: "/srv/molt/model".to_string(),
            consulate_rest: true,
            consulate_mcp: true,
            consulate_bind: "::1".to_string(),
            consulate_port: 5_252,
            consulate_check: false,
            consulate_check_command: "check --once".to_string(),
            font_app: 16,
            font_nav: 12,
            font_editor: 15,
            discussion_groups_open: vec!["memory".to_string(), "organization".to_string()],
            // two relays in a deliberate order: the round-trip must preserve
            // BOTH the order (it is the dial priority) and each confirmation
            relays: vec![
                RelayConfig {
                    url: "wss://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion".to_string(),
                    confirmed: true,
                },
                RelayConfig {
                    url: "wss://relay.example.org".to_string(),
                    confirmed: false,
                },
            ],
            // the persisted clearnet decision round-trips like any scalar
            clearnet_relays_enabled: true,
            wallet_daemon_url: "http://127.0.0.1:18081".to_string(),
            wallet_daemon_confirmed: true,
            wallet_daemon_login: "u:p".to_string(),
            wallet_network: "testnet".to_string(),
        }
    }

    /// The pool is app-managed data whose ORDER means something, so a save
    /// rewrites the array wholesale — and an emptied pool must leave no stale
    /// entry behind.
    #[test]
    fn the_relay_pool_round_trips_and_an_empty_pool_clears_the_array() {
        let with_relays = non_default_settings();
        let text = update("", &with_relays).expect("write into an empty file");
        assert_eq!(
            salvage(&text).relays,
            with_relays.relays,
            "order and confirmations survive the round-trip"
        );
        parse(&text).expect("the written file parses strictly");

        // reordering is a plain vec swap and must land in the file
        let mut swapped = with_relays.clone();
        swapped.relays.swap(0, 1);
        let text = update(&text, &swapped).expect("rewrite");
        assert_eq!(salvage(&text).relays, swapped.relays, "the new priority order");

        // deleting every relay removes the array — no stale entry survives
        let mut empty = swapped.clone();
        empty.relays.clear();
        let text = update(&text, &empty).expect("rewrite empty");
        assert!(salvage(&text).relays.is_empty());
        assert!(
            !text
                .lines()
                .any(|l| l.trim_start().starts_with("[[transport.nostr.relay]]")),
            "an emptied pool leaves no ACTIVE relay table behind:\n{text}"
        );
        parse(&text).expect("still strict-parses");
    }

    /// A config written before the relay pool existed has no `[transport.nostr]`
    /// section, so its operator would never learn the syntax from their own
    /// file. The first save must retrofit the section WITH the same
    /// explanation the generated template carries — once, without disturbing
    /// anything the operator wrote.
    #[test]
    fn an_older_config_gains_the_documented_relay_section_on_save() {
        let legacy = "# my own notes\n[node]\nheadless = true\n\n[ui]\nlang = \"de\"\n";
        assert!(!legacy.contains("transport.nostr"), "the fixture predates relays");
        let mut settings = salvage(legacy);
        settings.headless = true;

        let once = update(legacy, &settings).expect("first save");
        assert!(once.contains("[transport.nostr]"), "the section appears");
        assert!(
            once.contains("NO RELAY SHIPS WITH THE APP"),
            "…and carries the same explanation as the template:\n{once}"
        );
        assert!(once.contains("# my own notes"), "the operator's own text survives");
        parse(&once).expect("strict-parses");
        assert!(salvage(&once).relays.is_empty(), "no relay was invented");

        // saving again must NOT stack a second copy of the explanation
        let twice = update(&once, &settings).expect("second save");
        assert_eq!(
            twice.matches("NO RELAY SHIPS WITH THE APP").count(),
            1,
            "the explanation is written exactly once:\n{twice}"
        );
    }

    /// The operator this explanation is FOR is the one hand-writing
    /// `confirmed = true` — who by definition already has `[transport.nostr]`
    /// and so never got the "fresh section" text. A section that carries no
    /// comment of its own gains it; a comment the OPERATOR wrote is never
    /// overwritten (the file's comment-preserving guarantee outranks ours).
    #[test]
    fn an_uncommented_relay_section_gains_the_explanation_but_never_clobbers_one() {
        // hand-written, no comment above the section — the reported shape
        let bare = "[transport.nostr]\nclearnet_enabled = false\n\n\
                    [[transport.nostr.relay]]\nurl = \"wss://relay.example.org\"\n\
                    confirmed = true\n";
        let settings = salvage(bare);
        assert_eq!(settings.relays.len(), 1, "the hand-written relay survives salvage");
        let out = update(bare, &settings).expect("save");
        assert!(
            out.contains("EDITING THIS FILE BY HAND"),
            "the two-flag warning reaches the operator who needs it:\n{out}"
        );
        assert!(out.contains("confirmed = true"), "their relay is untouched");
        parse(&out).expect("strict-parses");
        // and it is not stacked on the next save
        assert_eq!(
            update(&out, &settings).expect("second save").matches("EDITING THIS FILE BY HAND").count(),
            1,
            "written exactly once"
        );

        // an operator's OWN comment on the section is left alone
        let mine = "# I wrote this myself, do not touch\n[transport.nostr]\n\
                    clearnet_enabled = false\n";
        let out = update(mine, &salvage(mine)).expect("save");
        assert!(out.contains("# I wrote this myself, do not touch"), "kept:\n{out}");
        assert!(
            !out.contains("EDITING THIS FILE BY HAND"),
            "our text does not displace theirs:\n{out}"
        );
    }

    /// A generated config must not suggest, let alone activate, any relay.
    #[test]
    fn a_generated_config_ships_no_relay() {
        let text = render(&Settings::default());
        // the commented example block is documentation; what must not exist
        // is an ACTIVE relay table
        assert!(
            !text
                .lines()
                .any(|l| l.trim_start().starts_with("[[transport.nostr.relay]]")),
            "the default config activates no relay:\n{text}"
        );
        assert!(salvage(&text).relays.is_empty());
        assert!(parse(&text).is_ok(), "and it strict-parses");
        // the host in the explanatory comment is a placeholder, not a relay
        // anyone could actually reach
        assert!(text.contains("wss://your-relay.onion"));
    }

    /// One damaged relay table must not cost the operator the whole pool, and
    /// nothing salvaged from a damaged file is silently active.
    #[test]
    fn salvage_keeps_the_good_relays_and_drops_the_broken_one() {
        let s = salvage(
            "[[transport.nostr.relay]]\nurl = \"wss://good.onion\"\nconfirmed = true\n\
             [[transport.nostr.relay]]\nconfirmed = true\n\
             [[transport.nostr.relay]]\nurl = \"\"\n\
             [[transport.nostr.relay]]\nurl = \"wss://second.example.org\"\n",
        );
        assert_eq!(s.relays.len(), 2, "the two url-less entries are dropped");
        assert_eq!(s.relays[0].url, "wss://good.onion");
        assert!(s.relays[0].confirmed);
        assert_eq!(s.relays[1].url, "wss://second.example.org");
        assert!(!s.relays[1].confirmed, "confirmation defaults to false");
    }

    #[test]
    fn update_round_trips_every_field() {
        // Settings -> apply(toml_edit) -> strict parse -> Settings equality:
        // the property the runtime save path relies on.
        let original = non_default_settings();
        let updated = update(&render(&Settings::default()), &original).expect("update");
        let config = parse(&updated).expect("updated text stays strictly parseable");
        // the UI-state file holds the groups, never config.toml
        assert_eq!(Settings::from(&config), Settings { discussion_groups_open: Vec::new(), ..original });
    }

    #[test]
    fn update_preserves_comments_order_and_unknown_formatting() {
        // A user-maintained file: odd ordering, hand-written comments, extra
        // blank lines. A runtime save must keep all of it.
        let fixture = "\
# my precious node config -- do not touch!

[ui]
lang = \"de\"   # weil deutsch

[mcp]
# my private port
port = 4041
allow = \"127.0.0.1\"
token = \"abc\"

[node]
headless = false
";
        let mut settings = salvage(fixture);
        settings.mcp_port = 5555;
        let updated = update(fixture, &settings).expect("update");
        // comments survive
        assert!(updated.contains("# my precious node config -- do not touch!"));
        assert!(updated.contains("# my private port"));
        assert!(
            updated.contains("# weil deutsch"),
            "same-line comment of an unchanged key survives"
        );
        // order survives: [ui] still first, [node] still last of the three
        let ui = updated.find("[ui]").expect("[ui]");
        let mcp = updated.find("[mcp]").expect("[mcp]");
        let node = updated.find("[node]").expect("[node]");
        assert!(ui < mcp && mcp < node, "table order changed:\n{updated}");
        // the changed value landed, missing tables were created, and the
        // result parses strictly
        assert!(updated.contains("port = 5555"));
        let config = parse(&updated).expect("updated fixture parses strictly");
        assert_eq!(Settings::from(&config), settings);
    }

    #[test]
    fn update_rejects_broken_toml() {
        assert!(update("this is not::: toml", &Settings::default()).is_err());
    }

    #[test]
    fn heal_legacy_fixes_a_render_era_file_so_boot_can_strict_parse() {
        // Every pre-demolition render()/apply() wrote [transport.smp] into the
        // managed file, and BOOT strict-parses (deny_unknown_fields) — so
        // without a load-time heal every existing installation fails to start
        // and the save-time heal can never run. heal_legacy is that load-time
        // heal: it must fix exactly this file class…
        let legacy = "\
[node]
headless = true

[transport.smp]
server = \"public\"
url = \"\"

[transport.anonymity]
network = \"none\"
";
        assert!(parse(legacy).is_err(), "the legacy file must fail strict parse");
        let healed = heal_legacy(legacy).expect("healable");
        parse(&healed).expect("healed file parses strictly");
        assert!(healed.contains("headless = true"), "values survive");
        // …and ONLY this file class - a current file is left alone
        assert!(
            heal_legacy("[node]\nheadless = true\n").is_none(),
            "a current file is not 'healed'"
        );
        assert!(
            heal_legacy("[node]\nmystery = 1\n").is_none(),
            "an unrelated strict-parse failure is not silently rewritten"
        );
        assert!(heal_legacy("not::: toml").is_none(), "broken TOML is untouched");
    }

    /// The old unconditional `file_cap_bytes = 4194304` reads as "no cap"
    /// at parse and at salvage alike, and the file is never touched for
    /// it: no heal, no rewrite, so an older build still opens the same file.
    #[test]
    fn the_old_default_cap_reads_as_no_cap_without_touching_the_file() {
        let old = "[node]\nheadless = true\n\n[storage]\nfile_cap_bytes = 4194304\n";
        assert_eq!(parse(old).expect("parses").storage.file_cap_bytes, None);
        assert_eq!(salvage(old).file_cap_bytes, None);
        assert!(heal_legacy_notes(old).is_none(), "nothing to heal, nothing rewritten");
        let near = "[storage]\nfile_cap_bytes = 4194305\n";
        assert_eq!(parse(near).expect("parses").storage.file_cap_bytes, Some(4_194_305));
        assert_eq!(salvage(near).file_cap_bytes, Some(4_194_305));
        let off = "[storage]\nfile_cap_bytes = 0\n";
        assert_eq!(parse(off).expect("parses").storage.file_cap_bytes, Some(0), "sharing off stays off");
        let raised = "[storage]\nfile_cap_bytes = 52428800\n";
        assert_eq!(parse(raised).expect("parses").storage.file_cap_bytes, Some(52_428_800));
    }

    #[test]
    fn update_heals_a_stale_transport_smp_section() {
        // Configs written before the SMP transport was removed carry a
        // [transport.smp] section. `TransportConfig` is deny_unknown_fields,
        // so the section would fail every strict parse (hot-reload watcher,
        // post-save verify) forever — a save must drop it once, while every
        // OTHER unknown key keeps its leave-it-alone guarantee.
        let fixture = "\
# keep me
[node]
headless = false

# dies with its section
[transport.smp]
server = \"public\"
url = \"smp://AAAA@host.example\"
urls = [\"smp://BBBB@other.example\"]

[transport.anonymity]
network = \"none\"
";
        let settings = salvage(fixture);
        let updated = update(fixture, &settings).expect("update");
        assert!(
            !updated.contains("[transport.smp]") && !updated.contains("smp://"),
            "stale [transport.smp] must be healed away:\n{updated}"
        );
        // the section's own header comment goes with it; everything else stays
        assert!(!updated.contains("# dies with its section"));
        assert!(updated.contains("# keep me"), "unrelated comments survive");
        parse(&updated).expect("healed file parses strictly");
    }

    #[test]
    fn config_flattens_to_settings() {
        // Config (strict) -> Settings (flat) preserves every field, matching the
        // defaults that render/salvage produce.
        let config = parse(&render(&Settings::default())).expect("parse default");
        assert_eq!(Settings::from(&config), Settings::default());
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;

    /// **A token is never empty, and never predictable.**
    ///
    /// It used to come from opening `/dev/urandom` by path, with `""` as the
    /// failure value — so a sandbox without the device node, or any non-Unix
    /// target, produced a config that reported success and disabled MCP
    /// authentication (the check is a string compare against the token).
    /// `Err` is the only honest answer when the CSPRNG is unavailable, and
    /// the type is what forces both callers to say so.
    #[test]
    fn a_minted_token_is_full_length_hex_and_never_repeats() {
        let a = random_token().expect("the OS CSPRNG is available here");
        let b = random_token().expect("…twice");
        assert_eq!(a.len(), 48, "24 bytes, hex-encoded");
        assert!(
            a.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "lowercase hex only: {a}"
        );
        assert_ne!(a, b, "two mints must not collide");
        assert!(!a.is_empty(), "an empty token would disable authentication");
    }
}

#[cfg(test)]
mod nym_tests {
    use super::*;

    /// **The retired mixnet is refused, never quietly re-labelled.**
    ///
    /// `network = "nym"` was never implemented: the dialer answers "nym not
    /// implemented" and refuses every connection, so such a node starts
    /// happily and then fails at its first dial. The GUI, meanwhile, had no
    /// entry for it and read it back as "none" — a draft that differed from
    /// the stored value forever, and a save that would have written the
    /// difference out as CLEARNET.
    ///
    /// Both halves are pinned here, because the tempting fix (normalize it
    /// to "none") is the one outcome worse than refusing: it turns
    /// "anonymize me" into "do not" without telling anybody.
    #[test]
    fn the_retired_nym_is_named_and_refused_not_normalized() {
        let cfg = "[transport.anonymity]\nnetwork = \"nym\"\n";
        assert!(selects_retired_nym(cfg), "the loader can name it");
        assert!(parse(cfg).is_err(), "…and the strict parse refuses it");
        // the two live values are unaffected
        for good in ["tor", "none"] {
            let cfg = format!("[transport.anonymity]\nnetwork = \"{good}\"\n");
            assert!(!selects_retired_nym(&cfg));
            assert!(parse(&cfg).is_ok(), "{good} still parses");
        }
        // …and salvage does not carry it forward into a Settings the GUI
        // would then render back out as a live setting
        assert_eq!(
            salvage("[transport.anonymity]\nnetwork = \"nym\"\n").anonymity,
            "none",
            "salvage falls back to the default rather than keeping a dead value"
        );
    }

    fn wallet_settings() -> Settings {
        Settings {
            wallet_daemon_url: "https://node.example.org:18089".to_string(),
            wallet_daemon_confirmed: true,
            wallet_daemon_login: "u:p".to_string(),
            wallet_network: "stagenet".to_string(),
            ..Settings::default()
        }
    }

    /// Plan §8: `[wallet]` survives render, strict parse, salvage and a
    /// runtime save.
    #[test]
    fn the_wallet_section_round_trips() {
        let s = wallet_settings();
        let text = render(&s);
        let parsed = Settings::from(&parse(&text).expect("parses"));
        assert_eq!(parsed, s);
        assert_eq!(salvage(&text), s);
        let saved = update("", &s).expect("updates");
        assert!(saved.contains("[wallet]"), "{saved}");
        assert_eq!(Settings::from(&parse(&saved).expect("parses")).wallet_network, "stagenet");
        assert_eq!(salvage(&saved), s);
    }

    /// No daemon, mainnet: no `[wallet]` table at all, so an older build
    /// (deny_unknown_fields) still opens the file.
    #[test]
    fn a_default_wallet_section_stays_out_of_the_file() {
        let text = render(&Settings::default());
        assert!(!text.lines().any(|l| l.trim() == "[wallet]"), "{text}");
        assert_eq!(parse(&text).expect("parses").wallet.network, WalletNetwork::Mainnet);
        let saved = update(&update("", &wallet_settings()).expect("set"), &Settings::default()).expect("reset");
        assert!(!saved.contains("[wallet]"), "{saved}");
    }

    /// `docs_archive/wiki/wiki_search.md` §6: `[wiki]` survives render, strict parse,
    /// salvage and a runtime save; at its defaults it stays commented out.
    #[test]
    fn the_wiki_section_round_trips_and_stays_out_at_its_defaults() {
        let s = Settings {
            wiki_agent_search: true,
            wiki_semantic: true,
            wiki_model_dir: "/models/a".to_string(),
            ..Settings::default()
        };
        let text = render(&s);
        assert_eq!(Settings::from(&parse(&text).expect("parses")), s);
        assert_eq!(salvage(&text), s);
        let saved = update("", &s).expect("updates");
        assert_eq!(Settings::from(&parse(&saved).expect("parses")), s);

        let text = render(&Settings::default());
        assert!(!text.lines().any(|l| l.trim() == "[wiki]"), "{text}");
        assert!(text.contains("# agent_search = false"), "{text}");
        let parsed = parse(&text).expect("parses");
        assert!(!parsed.wiki.agent_search && !parsed.wiki.semantic && parsed.wiki.model_dir.is_empty());
        let reset = update(&saved, &Settings::default()).expect("reset");
        assert!(!reset.contains("[wiki]"), "{reset}");
        assert!(parse("[wiki]\nagent = true\n").is_err(), "typos are refused");
    }

    /// The daemon URL follows the relay host rule; a refused one never
    /// reaches the settings. The network is a closed set.
    #[test]
    fn a_bad_daemon_url_is_dropped_and_a_bad_network_refused() {
        for bad in ["ws://node.onion", "https://u:p@node.example.org", "http://x.onion"] {
            let text = format!("[wallet]\ndaemon_url = \"{bad}\"\ndaemon_confirmed = true\n");
            let s = Settings::from(&parse(&text).expect("parses"));
            assert!(s.wallet_daemon_url.is_empty(), "{bad}");
            assert!(!s.wallet_daemon_confirmed, "{bad}");
            assert_eq!(salvage(&text).wallet_daemon_url, "", "{bad}");
        }
        assert!(parse("[wallet]\nnetwork = \"foonet\"\n").is_err());
        assert!(parse("[wallet]\ndaemon = \"x\"\n").is_err(), "typos are refused");
        assert_eq!(salvage("[wallet]\nnetwork = \"foonet\"\n").wallet_network, "mainnet");
    }

    /// Plaintext to a clearnet daemon loads, confirmation included
    /// (decided 2026-10-11): the confirmation is the gate, not the loader.
    #[test]
    fn a_plaintext_clearnet_daemon_loads_with_its_confirmation() {
        let text = "[wallet]\ndaemon_url = \"http://node.example.org:18081\"\ndaemon_confirmed = true\n";
        let s = Settings::from(&parse(text).expect("parses"));
        assert_eq!(s.wallet_daemon_url, "http://node.example.org:18081");
        assert!(s.wallet_daemon_confirmed);
        assert_eq!(salvage(text), s);
    }

    /// The plaintext S3 acknowledgement is written only while set, so a
    /// file without one still opens on an older build.
    #[test]
    fn the_plaintext_s3_confirmation_is_written_only_while_set() {
        let key = |t: &str| t.lines().any(|l| l.trim_start().starts_with("s3_plaintext_confirmed"));
        assert!(!key(&render(&Settings::default())));
        assert!(!key(&update("", &Settings::default()).expect("updates")));
        let set = Settings {
            s3_endpoint: "http://s3.example.org".to_string(),
            s3_plaintext_confirmed: "http://s3.example.org".to_string(),
            ..Settings::default()
        };
        for text in [render(&set), update("", &set).expect("updates")] {
            assert!(key(&text), "{text}");
            assert_eq!(Settings::from(&parse(&text).expect("parses")), set);
            assert_eq!(salvage(&text), set);
        }
        let cleared = update(&update("", &set).expect("set"), &Settings::default()).expect("clear");
        assert!(!key(&cleared), "{cleared}");
    }

    /// An S3 acknowledgement the engine would refuse never reaches the
    /// settings, or every later save fails on it; its line survives a save.
    #[test]
    fn a_bad_s3_plaintext_confirmation_is_dropped() {
        for bad in ["http://s3.example.org/?x", "ftp://s3", "http://u:p@s3.example.org", "http://"] {
            let text = format!("[storage]\ns3_plaintext_confirmed = \"{bad}\"\n");
            let s = Settings::from(&parse(&text).expect("parses"));
            assert!(s.s3_plaintext_confirmed.is_empty(), "{bad}");
            assert!(salvage(&text).s3_plaintext_confirmed.is_empty(), "{bad}");
            let saved = update(&text, &s).expect("updates");
            assert!(saved.contains(&format!("s3_plaintext_confirmed = \"{bad}\"")), "{saved}");
        }
        let good = "[storage]\ns3_plaintext_confirmed = \"http://s3.example.org\"\n";
        let s = Settings::from(&parse(good).expect("parses"));
        assert_eq!(s.s3_plaintext_confirmed, "http://s3.example.org");
        assert_eq!(salvage(good).s3_plaintext_confirmed, "http://s3.example.org");
    }

    /// A login the engine would refuse never reaches the settings, or
    /// every later save fails on it.
    #[test]
    fn a_bad_daemon_login_is_dropped() {
        let long = format!("\"{}\"", "a".repeat(513));
        for bad in ["\"u:p\\tx\"", "\"u:p\\r\\nX: y\"", long.as_str()] {
            let text = format!("[wallet]\ndaemon_login = {bad}\n");
            let s = Settings::from(&parse(&text).expect("parses"));
            assert!(s.wallet_daemon_login.is_empty(), "{bad}");
            assert!(salvage(&text).wallet_daemon_login.is_empty(), "{bad}");
        }
    }

    /// A save never deletes a daemon line the loader refused: the settings
    /// never held it, so the operator's text stays until they fix it.
    #[test]
    fn a_refused_daemon_line_survives_a_save() {
        let text = "[wallet]\n# mine\ndaemon_url = \"https://u:p@node.example.org:18081\"\n\
                    daemon_login = \"u:p\\tx\"\n";
        let s = Settings::from(&parse(text).expect("parses"));
        let saved = update(text, &s).expect("updates");
        assert!(saved.contains("# mine"), "{saved}");
        assert!(saved.contains("daemon_url = \"https://u:p@node.example.org:18081\""), "{saved}");
        assert!(saved.contains("daemon_login = \"u:p\\tx\""), "{saved}");

        let fixed = update(text, &wallet_settings()).expect("updates");
        assert_eq!(salvage(&fixed), wallet_settings(), "a usable value replaces it");
    }
}
