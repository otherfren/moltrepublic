// SPDX-License-Identifier: GPL-3.0-or-later

//! The ConfigStore task: single owner of the node's `config.toml` file.
//!
//! The engine actor owns the *values*; this task owns the *file* — both the
//! writes (`SaveSettings` persists through here) and the watcher half that
//! picks up external edits. One owner for the file means no cross-task file
//! races by construction, and the engine never blocks on a disk.
//! Design: `docs_archive/build/concept-config-bidirection.md`.
//!
//! * **App → file**: the engine queues [`StoreRequest::Persist`]; bursts are
//!   coalesced (250 ms debounce, newest wins) into one format-preserving,
//!   atomic write (`molt_config::update` + temp-and-rename). The outcome is
//!   reported back into the session notice via the engine-internal
//!   [`Command::ConfigNotice`].
//! * **File → app**: the same task polls the file (2 s; byte comparison
//!   against the last known-good content — polling by path is immune to
//!   editor rename/truncate strategies, and comparing the actual bytes is
//!   the echo suppression: a write of our own never loops back as a reload).
//!   A valid external edit is sent to the engine as the internal
//!   [`Command::ReloadSettings`]; an invalid one raises `config-conflict`
//!   and polling simply continues until the user's edit becomes valid.
//! * **Cross-instance safety**: a `<config>.lock` file carrying the owner's
//!   PID makes a second node on the same config fail fast at startup.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use molt_config::Settings;
use molt_core::{Command, MoltError, Reply, SessionSettings};
use tokio::sync::{mpsc, oneshot};

use crate::Envelope;

/// How long a burst of Persist requests is collected before the one write.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// How often the file is checked for external edits.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Capacity of the store's request queue.
const STORE_QUEUE: usize = 32;

/// A cheap, cloneable handle to the running ConfigStore task. The engine
/// holds one next to its command queue; `moltd` holds another for the clean
/// shutdown flush.
#[derive(Clone)]
pub struct ConfigStoreHandle {
    tx: mpsc::Sender<StoreRequest>,
}

/// One request into the store task.
enum StoreRequest {
    /// Write these settings to disk (coalesced; newest wins). When `notify`
    /// is set the outcome lands in the session notice — an explicit Save
    /// wants the toast, a language/theme click persists silently (failures
    /// are always reported).
    Persist {
        settings: Box<Settings>,
        notify: bool,
    },
    /// Run one poll pass now and ack — the deterministic test hook.
    PollNow(oneshot::Sender<()>),
    /// Flush any pending write, release the lock file, and stop.
    Shutdown(oneshot::Sender<()>),
}

impl ConfigStoreHandle {
    /// Queue a persist (fire-and-forget; the engine must never block on disk).
    pub(crate) fn persist(&self, settings: Settings, notify: bool) {
        if self
            .tx
            .try_send(StoreRequest::Persist {
                settings: Box::new(settings),
                notify,
            })
            .is_err()
        {
            // Queue full or store gone — coalescing makes a full queue mean
            // dozens of unwritten saves already; the newest one wins anyway.
            tracing::warn!("config store queue unavailable; save not persisted");
        }
    }

    /// Force one watcher poll and wait for it — deterministic testing and
    /// "reload now" ops, instead of waiting out the 2 s interval.
    pub async fn poll_now(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(StoreRequest::PollNow(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Flush any pending write, release the config lock, and stop the task.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(StoreRequest::Shutdown(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }
}

/// Start the ConfigStore for `path`. Sweeps stale temp files, takes the
/// `<config>.lock` (failing fast — with the owner's PID — when another node
/// already runs on this config), reads the initial content, and spawns the
/// owning task. Must be called from within a tokio runtime.
pub(crate) fn spawn(
    path: PathBuf,
    engine_tx: mpsc::Sender<Envelope>,
) -> std::io::Result<ConfigStoreHandle> {
    sweep_stale_tmp(&path);
    sweep_stale_tmp(&molt_config::ui_state_path(&path));
    let (lock_path, lock_file) = acquire_lock(&path)?;
    // The node just strictly parsed this file to boot; it is the known-good base.
    let last_good = std::fs::read_to_string(&path)?;
    let (tx, rx) = mpsc::channel(STORE_QUEUE);
    tokio::spawn(store_task(Store {
        path,
        lock_path,
        _lock_file: lock_file,
        last_good,
        conflict: None,
        engine_tx,
        rx,
        deferred: Vec::new(),
        ui_state_failed: false,
    }));
    Ok(ConfigStoreHandle { tx })
}

/// The task-owned state.
struct Store {
    path: PathBuf,
    lock_path: PathBuf,
    /// The flock holder: the kernel releases it with the process, so a
    /// crash never leaves a lock behind (review E4).
    _lock_file: std::fs::File,
    /// Content of the file as last written by us or last successfully
    /// reloaded — the echo-suppression reference and the fallback write base.
    last_good: String,
    /// Content (or the `<missing>` marker) already complained about, so a
    /// broken file raises one `config-conflict` per distinct state, not one
    /// per 2 s poll.
    conflict: Option<String>,
    engine_tx: mpsc::Sender<Envelope>,
    rx: mpsc::Receiver<StoreRequest>,
    /// Non-persist requests drained while a write merged an external edit.
    deferred: Vec<StoreRequest>,
    /// The UI-state file failed to write (warned once until it works again).
    ui_state_failed: bool,
}

async fn store_task(mut store: Store) {
    let mut poll = tokio::time::interval(POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    poll.reset(); // the first tick fires immediately otherwise
    loop {
        let deferred = tokio::select! {
            req = store.rx.recv() => match req {
                None => break,
                Some(StoreRequest::Persist { settings, notify }) => {
                    let (settings, notify, deferred) =
                        coalesce(&mut store.rx, settings, notify).await;
                    store.write(&settings, notify).await;
                    let mut deferred = deferred;
                    deferred.append(&mut store.deferred);
                    deferred
                }
                Some(other) => vec![other],
            },
            _ = poll.tick() => {
                store.poll_once().await;
                Vec::new()
            }
        };
        for req in deferred {
            match req {
                StoreRequest::Persist { .. } => unreachable!("persists are coalesced"),
                StoreRequest::PollNow(ack) => {
                    store.poll_once().await;
                    let _ = ack.send(());
                }
                StoreRequest::Shutdown(ack) => {
                    let _ = std::fs::remove_file(&store.lock_path);
                    let _ = ack.send(());
                    return;
                }
            }
        }
    }
    // Queue closed without an explicit shutdown (engine dropped): still
    // release the lock so a restart does not trip over our own PID.
    let _ = std::fs::remove_file(&store.lock_path);
}

/// Collect a burst of Persist requests for [`DEBOUNCE`], keeping only the
/// newest settings (and whether anyone wanted a notice). Non-persist requests
/// arriving inside the window are returned to be handled after the write.
async fn coalesce(
    rx: &mut mpsc::Receiver<StoreRequest>,
    mut settings: Box<Settings>,
    mut notify: bool,
) -> (Box<Settings>, bool, Vec<StoreRequest>) {
    let mut deferred = Vec::new();
    let deadline = tokio::time::sleep(DEBOUNCE);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            () = &mut deadline => break,
            req = rx.recv() => match req {
                Some(StoreRequest::Persist { settings: s, notify: n }) => {
                    settings = s;
                    notify = notify || n;
                }
                Some(other) => deferred.push(other),
                None => break,
            }
        }
    }
    (settings, notify, deferred)
}

impl Store {
    /// One format-preserving, atomic write; reports the outcome as a notice.
    async fn write(&mut self, settings: &Settings, notify: bool) {
        let mut notify = notify;
        let Some(settings) = self.merge_external(settings, &mut notify).await else {
            return;
        };
        match self.write_inner(&settings) {
            Ok(()) => {
                if notify {
                    self.notice("saved").await;
                }
            }
            Err(detail) => {
                // A failed write must be visible, notify or not.
                tracing::warn!(path = %self.path.display(), %detail, "config save failed");
                self.notice(&format!("save-failed: {detail}")).await;
            }
        }
    }

    /// A valid hand edit the watcher has not mirrored yet is merged field by
    /// field (an edited key wins) and reloaded before the write, so a save
    /// never silently reverts it. `None`: the engine refused the edit.
    async fn merge_external(&mut self, ours: &Settings, notify: &mut bool) -> Option<Settings> {
        let Ok(disk) = std::fs::read_to_string(&self.path) else {
            return Some(ours.clone());
        };
        if disk == self.last_good {
            return Some(ours.clone());
        }
        // an invalid file is refused by the write itself
        let Ok(config) = molt_config::parse(&disk) else {
            return Some(ours.clone());
        };
        let theirs = Settings::from(&config);
        let base = molt_config::parse(&self.last_good)
            .map(|c| Settings::from(&c))
            .unwrap_or_else(|_| molt_config::salvage(&self.last_good));
        let mut ours = ours.clone();
        loop {
            let merged = merge3(&base, ours, &theirs);
            let cmd = Command::ReloadSettings {
                settings: session_settings(&merged),
                language: merged.lang.clone(),
                theme: merged.theme.clone(),
            };
            if let Err(e) = self.send(cmd).await {
                if self.conflict.as_deref() != Some(disk.as_str()) {
                    tracing::warn!(path = %self.path.display(), error = %e, "external config edit rejected");
                    self.conflict = Some(disk);
                    self.notice("config-conflict").await;
                }
                return None;
            }
            // a persist queued before the reload landed lacks the edit
            let mut stale = None;
            while let Ok(req) = self.rx.try_recv() {
                match req {
                    StoreRequest::Persist { settings, notify: n } => {
                        stale = Some(settings);
                        *notify |= n;
                    }
                    other => self.deferred.push(other),
                }
            }
            match stale {
                Some(settings) => ours = *settings,
                None => return Some(merged),
            }
        }
    }

    fn write_inner(&mut self, settings: &Settings) -> Result<(), String> {
        // Base: the on-disk file (someone may have hand-edited since our last
        // write — their comments must survive). A deleted file is recreated
        // from the last known-good content; a *broken* file is never guessed
        // at or clobbered — the user is probably mid-edit.
        let base = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.last_good.clone(),
            Err(e) => return Err(format!("reading {}: {e}", self.path.display())),
        };
        // `[ui] renderer` is file-owned - a boot choice the session never
        // carries - so a save must keep the file's value instead of writing
        // the placeholder `file_settings` had to put there.
        let mut settings = settings.clone();
        let file = molt_config::salvage(&base);
        settings.renderer = file.renderer;
        let new_text = molt_config::update(&base, &settings).map_err(|_| {
            "config.toml on disk is invalid; fix it or run --repair-config".to_string()
        })?;
        self.write_ui_state(&settings);
        atomic_write(&self.path, &new_text).map_err(|e| e.to_string())?;
        self.last_good = new_text;
        self.conflict = None;
        Ok(())
    }

    /// The view preferences go beside config.toml, before the write that
    /// drops a legacy key from it. A convenience: failing to write it only
    /// costs their persistence, never the config save.
    fn write_ui_state(&mut self, settings: &Settings) {
        let path = molt_config::ui_state_path(&self.path);
        let text = molt_config::render_ui_state(&molt_config::UiState {
            discussion_groups_open: settings.discussion_groups_open.clone(),
        });
        let written = match std::fs::read_to_string(&path) {
            Ok(old) if old == text => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && settings.discussion_groups_open.is_empty() => Ok(()),
            _ => atomic_write(&path, &text),
        };
        match written {
            Ok(()) => self.ui_state_failed = false,
            Err(e) if !self.ui_state_failed => {
                self.ui_state_failed = true;
                tracing::warn!(ui_state = "not_saved", path = %path.display(), error = %e);
            }
            Err(_) => {}
        }
    }

    /// One watcher pass: detect an external change, validate it, mirror it.
    async fn poll_once(&mut self) {
        const MISSING: &str = "<missing>";
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Externally deleted: keep the session values; the next save
                // recreates the file. Complain once.
                if self.conflict.as_deref() != Some(MISSING) {
                    tracing::warn!(path = %self.path.display(), "config.toml disappeared");
                    self.conflict = Some(MISSING.to_string());
                    self.notice("config-conflict").await;
                }
                return;
            }
            Err(e) => {
                tracing::warn!(path = %self.path.display(), error = %e, "config poll failed");
                return;
            }
        };
        if text == self.last_good {
            // Unchanged — or the echo of our own write coming back around.
            return;
        }
        match molt_config::parse(&text) {
            Err(e) => {
                // Broken TOML or invalid schema: keep the last good values,
                // keep polling — when the edit becomes valid it applies.
                if self.conflict.as_deref() != Some(text.as_str()) {
                    tracing::warn!(path = %self.path.display(), error = %e, "external config edit rejected");
                    self.conflict = Some(text);
                    self.notice("config-conflict").await;
                }
            }
            Ok(config) => {
                let settings = Settings::from(&config);
                let cmd = Command::ReloadSettings {
                    settings: session_settings(&settings),
                    language: settings.lang.clone(),
                    theme: settings.theme.clone(),
                };
                match self.send(cmd).await {
                    Ok(_) => {
                        self.last_good = text;
                        self.conflict = None;
                    }
                    Err(e) => {
                        // Well-formed file, but the engine's value validation
                        // rejected it — same treatment as broken TOML.
                        if self.conflict.as_deref() != Some(text.as_str()) {
                            tracing::warn!(path = %self.path.display(), error = %e, "external config edit rejected");
                            self.conflict = Some(text);
                            self.notice("config-conflict").await;
                        }
                    }
                }
            }
        }
    }

    /// Surface a notice in the shared session (via the internal command).
    async fn notice(&self, notice: &str) {
        let _ = self
            .send(Command::ConfigNotice {
                notice: notice.to_string(),
            })
            .await;
    }

    /// Send one command into the engine actor and await its reply.
    async fn send(&self, cmd: Command) -> Result<Reply, MoltError> {
        let (reply, rx) = oneshot::channel();
        self.engine_tx
            .send(Envelope::internal(cmd, reply))
            .await
            .map_err(|_| MoltError::Engine("engine stopped".into()))?;
        rx.await
            .map_err(|_| MoltError::Engine("no reply from engine".into()))?
    }
}

// ---------------------------------------------------------------------------
// Settings mapping: config.toml <-> session
// ---------------------------------------------------------------------------

/// The file-shaped settings for a session state (the session keeps language
/// and theme outside [`SessionSettings`], the file carries them in `[ui]`).
pub(crate) fn file_settings(s: &SessionSettings, language: &str, theme: &str) -> Settings {
    Settings {
        headless: s.headless,
        workspace_dir: s.workspace_dir.clone(),
        s3_backup: s.s3_backup,
        s3_endpoint: s.s3_endpoint.clone(),
        s3_access_key: s.s3_access_key.clone(),
        s3_secret_key: s.s3_secret_key.clone(),
        s3_bucket: s.s3_bucket.clone(),
        s3_interval_min: s.s3_interval_min,
        s3_keep_copies: s.s3_keep_copies,
        s3_max_bytes: s.s3_max_bytes,
        s3_plaintext_confirmed: s.s3_plaintext_confirmed.clone(),
        file_cap_bytes: s.file_cap_bytes,
        mirror_publish_interval_secs: s.mirror_publish_interval_secs,
        mirror_daily_bytes: s.mirror_daily_bytes,
        external_files_bytes: s.external_files_bytes,
        sound_message: s.sound_message.clone(),
        sound_vote: s.sound_vote.clone(),
        sound_poke: s.sound_poke.clone(),
        poke_enabled: s.poke_enabled,
        poke_wake_command: s.poke_wake_command.clone(),
        wake_min_interval_secs: s.wake_min_interval_secs,
        wake_on: s.wake_on.clone(),
        wake_external_min_interval_secs: s.wake_external_min_interval_secs,
        wake_external_daily_max: s.wake_external_daily_max,
        wake_timeout_secs: s.wake_timeout_secs,
        wake_chat_lines: s.wake_chat_lines,
        log_file: s.log_file,
        read_receipts: s.read_receipts,
        anonymity: s.anonymity.clone(),
        tor_mode: s.tor_mode.clone(),
        tor_port: s.tor_port,
        download_dir: s.download_dir.clone(),
        mcp_port: s.mcp_port,
        mcp_allow: s.mcp_allow.clone(),
        mcp_token: s.mcp_token.clone(),
        mcp_read_token: s.mcp_read_token.clone(),
        mcp_check_token: s.mcp_check_token.clone(),
        lang: language.to_string(),
        theme: theme.to_string(),
        font_app: s.font_app,
        font_nav: s.font_nav,
        font_editor: s.font_editor,
        discussion_groups_open: s.discussion_groups_open.clone(),
        // File-owned: the session never carries it, so `write_inner` puts the
        // file's own value back before writing.
        renderer: molt_config::default_renderer(),
        relays: s
            .relays
            .iter()
            .map(|r| molt_config::RelayConfig {
                url: r.url.clone(),
                confirmed: r.confirmed,
            })
            .collect(),
        clearnet_relays_enabled: s.clearnet_relays_enabled,
        wallet_daemon_url: s.wallet_daemon_url.clone(),
        wallet_daemon_confirmed: s.wallet_daemon_confirmed,
        wallet_daemon_login: s.wallet_daemon_login.clone(),
        wallet_network: s.wallet_network.clone(),
        wiki_agent_search: s.wiki_agent_search,
        wiki_semantic: s.wiki_semantic,
        wiki_model_dir: s.wiki_model_dir.clone(),
        consulate_rest: s.consulate_rest,
        consulate_mcp: s.consulate_mcp,
        consulate_bind: s.consulate_bind.clone(),
        consulate_port: s.consulate_port,
        consulate_check: s.consulate_check,
        consulate_check_command: s.consulate_check_command.clone(),
    }
}

/// Three-way merge: a key the file changed since `base` wins, every other
/// key keeps `ours`. The literal names every field, so a new one must be
/// listed here or this stops compiling.
fn merge3(base: &Settings, ours: Settings, theirs: &Settings) -> Settings {
    macro_rules! merge {
        ($($f:ident),* $(,)?) => {{
            let Settings { $($f),* } = ours;
            Settings {
                $($f: if theirs.$f != base.$f { theirs.$f.clone() } else { $f }),*
            }
        }};
    }
    merge!(
        headless, workspace_dir, s3_backup, s3_endpoint, s3_access_key, s3_secret_key,
        s3_bucket, s3_interval_min, s3_keep_copies, s3_max_bytes, s3_plaintext_confirmed,
        download_dir,
        file_cap_bytes, mirror_publish_interval_secs, mirror_daily_bytes, external_files_bytes, sound_message,
        sound_vote, sound_poke, poke_enabled, poke_wake_command, wake_min_interval_secs,
        wake_on, wake_external_min_interval_secs, wake_external_daily_max, wake_timeout_secs, wake_chat_lines, log_file, read_receipts, anonymity, tor_mode, tor_port, mcp_port,
        mcp_allow, mcp_token, mcp_read_token, mcp_check_token, lang, theme, font_app, font_nav, font_editor,
        discussion_groups_open, renderer, relays, clearnet_relays_enabled, wallet_daemon_url, wallet_daemon_confirmed,
        wallet_daemon_login, wallet_network, wiki_agent_search, wiki_semantic, wiki_model_dir,
        consulate_rest, consulate_mcp, consulate_bind, consulate_port, consulate_check, consulate_check_command,
    )
}

/// The session-shaped settings for a file value (language/theme travel
/// separately in [`Command::ReloadSettings`]).
fn session_settings(s: &Settings) -> SessionSettings {
    SessionSettings {
        headless: s.headless,
        workspace_dir: s.workspace_dir.clone(),
        s3_backup: s.s3_backup,
        s3_endpoint: s.s3_endpoint.clone(),
        s3_access_key: s.s3_access_key.clone(),
        s3_secret_key: s.s3_secret_key.clone(),
        s3_bucket: s.s3_bucket.clone(),
        s3_interval_min: s.s3_interval_min,
        s3_keep_copies: s.s3_keep_copies,
        s3_max_bytes: s.s3_max_bytes,
        s3_plaintext_confirmed: s.s3_plaintext_confirmed.clone(),
        file_cap_bytes: s.file_cap_bytes,
        mirror_publish_interval_secs: s.mirror_publish_interval_secs,
        mirror_daily_bytes: s.mirror_daily_bytes,
        external_files_bytes: s.external_files_bytes,
        sound_message: s.sound_message.clone(),
        sound_vote: s.sound_vote.clone(),
        sound_poke: s.sound_poke.clone(),
        poke_enabled: s.poke_enabled,
        poke_wake_command: s.poke_wake_command.clone(),
        wake_min_interval_secs: s.wake_min_interval_secs,
        wake_on: s.wake_on.clone(),
        wake_external_min_interval_secs: s.wake_external_min_interval_secs,
        wake_external_daily_max: s.wake_external_daily_max,
        wake_timeout_secs: s.wake_timeout_secs,
        wake_chat_lines: s.wake_chat_lines,
        log_file: s.log_file,
        read_receipts: s.read_receipts,
        font_app: s.font_app,
        font_nav: s.font_nav,
        font_editor: s.font_editor,
        discussion_groups_open: s.discussion_groups_open.clone(),
        mcp_port: s.mcp_port,
        mcp_allow: s.mcp_allow.clone(),
        mcp_token: s.mcp_token.clone(),
        mcp_read_token: s.mcp_read_token.clone(),
        mcp_check_token: s.mcp_check_token.clone(),
        anonymity: s.anonymity.clone(),
        tor_mode: s.tor_mode.clone(),
        tor_port: s.tor_port,
        download_dir: s.download_dir.clone(),
        // the file is hand-editable and never ran ingest validation, so the
        // pool is sanitized here — see molt_core::relay::sanitize_pool. Like
        // the boot path in molt-app, a dropped entry is LOGGED, never
        // silently discarded (an operator watching a reload deserves the
        // reason their relay vanished).
        relays: {
            let raw: Vec<_> = s
                .relays
                .iter()
                .map(|r| molt_core::relay::RelayEntry {
                    url: r.url.clone(),
                    confirmed: r.confirmed,
                })
                .collect();
            let kept = molt_core::relay::sanitize_pool(&raw);
            for r in &raw {
                if !kept.iter().any(|k| k.url == r.url) {
                    match molt_core::relay::normalize_relay_url(&r.url) {
                        Err(e) => tracing::warn!(url = %r.url, reason = %e, "relay dropped on config reload"),
                        Ok(n) => tracing::warn!(url = %r.url, kept_as = %n, "relay re-keyed/collapsed on config reload"),
                    }
                }
            }
            // The state an operator cannot read off their own file: entries
            // that say `confirmed = true` while the node-level switch is off
            // are never dialed. Say it when the config is LOADED, not only
            // when a founding or join later fails on it (2026-08-01 report).
            if molt_core::relay::pool_gap(&kept, s.clearnet_relays_enabled)
                == Some(molt_core::relay::PoolGap::NonOnionOff)
            {
                tracing::warn!(
                    key = "[transport.nostr] clearnet_enabled",
                    "every confirmed relay is clearnet or local and the switch is off - founding and joining will be refused"
                );
            }
            kept
        },
        clearnet_relays_enabled: s.clearnet_relays_enabled,
        wallet_daemon_url: s.wallet_daemon_url.clone(),
        wallet_daemon_confirmed: s.wallet_daemon_confirmed,
        wallet_daemon_login: s.wallet_daemon_login.clone(),
        wallet_network: s.wallet_network.clone(),
        wiki_agent_search: s.wiki_agent_search,
        wiki_semantic: s.wiki_semantic,
        wiki_model_dir: s.wiki_model_dir.clone(),
        consulate_rest: s.consulate_rest,
        consulate_mcp: s.consulate_mcp,
        consulate_bind: s.consulate_bind.clone(),
        consulate_port: s.consulate_port,
        consulate_check: s.consulate_check,
        consulate_check_command: s.consulate_check_command.clone(),
    }
}

// ---------------------------------------------------------------------------
// File plumbing: atomic write, temp sweep, PID lock
// ---------------------------------------------------------------------------

/// The sibling temp file this process writes before the rename.
fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(format!(".tmp-{}", std::process::id()));
    path.with_file_name(name)
}

/// `config.toml` → `config.toml.lock` (keeps the original name intact).
fn lock_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".lock");
    path.with_file_name(name)
}

/// Standard temp-and-rename in the same directory: a crash leaves either the
/// old file or the new file, never a torn one. The file carries the MCP
/// token, so the written copy is OWNER-ONLY: an original's mode is kept
/// only within `0o600` (a world-readable file left by an old CLI or a
/// hand edit narrows on the next save, it never widens).
fn atomic_write(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = tmp_path(path);
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path)
                .map(|m| m.permissions().mode() & 0o600)
                .unwrap_or(0o600);
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    // fsync the directory so the rename itself survives a crash (best effort;
    // not every filesystem lets you sync a directory handle).
    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

/// Remove leftover `config.toml.tmp-*` siblings from a previous crash (the
/// write path never leaves one behind on a clean run).
fn sweep_stale_tmp(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let prefix = format!("{name}.tmp-");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if let Some(n) = entry.file_name().to_str() {
            if n.starts_with(&prefix) {
                tracing::warn!(file = %entry.path().display(), "removing stale config temp file");
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Take the advisory config lock: create `<config>.lock` exclusively and
/// write our PID into it. A live holder makes this node refuse to start
/// read-write (naming the PID); a stale lock (holder no longer running) is
/// swept and retried. This also protects the echo-suppression assumption:
/// only *we* and humans write this file.
fn acquire_lock(path: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    let lock = lock_path_for(path);
    // an flock, not a PID heuristic (review E4): the kernel releases it
    // with the holder, so a crash or a reboot never leaves a lock that a
    // reused PID then "proves" alive — the PID inside is a diagnostic
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)?;
    match rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => {
            let holder = std::fs::read_to_string(&lock).unwrap_or_default();
            return Err(std::io::Error::other(format!(
                "another moltd (pid {}) already runs on {} - two nodes must not share one config ({})",
                holder.trim(),
                path.display(),
                lock.display(),
            )));
        }
        Err(e) => return Err(std::io::Error::from(e)),
    }
    use std::io::Seek;
    f.set_len(0)?;
    f.seek(std::io::SeekFrom::Start(0))?;
    let _ = f.write_all(std::process::id().to_string().as_bytes());
    Ok((lock, f))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn_with_config;
    use crate::WalletHandle;
    use molt_core::{GroupConfig, SessionView};

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    /// A fresh config file (default values + a hand-written comment that a
    /// runtime save must keep) in a temp dir, plus the node on top of it.
    fn node(dir: &tempfile::TempDir) -> (PathBuf, WalletHandle, ConfigStoreHandle) {
        let path = dir.path().join("config.toml");
        let text = format!(
            "# hands off, this is my config\n{}",
            molt_config::render(&Settings::default())
        );
        std::fs::write(&path, text).expect("seed config");
        let (wallet, store) =
            spawn_with_config(GroupConfig::demo(), SessionView::default(), path.clone())
                .expect("spawn with config");
        (path, wallet, store)
    }

    /// Await a file state (the write path debounces 250 ms).
    async fn wait_for_file(path: &Path, pred: impl Fn(&str) -> bool) -> String {
        for _ in 0..200 {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if pred(&text) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("file never reached the expected state");
    }

    async fn session(wallet: &WalletHandle) -> molt_core::SessionView {
        match wallet
            .execute(Command::ReadSession)
            .await
            .expect("read session")
        {
            Reply::Session(s) => *s,
            other => panic!("unexpected: {other:?}"),
        }
    }

    async fn wait_for_notice(wallet: &WalletHandle, want: &str) {
        for _ in 0..200 {
            if session(wallet).await.notice == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("notice never became `{want}`");
    }

    /// A world-readable config (old CLI default, hand edit) narrows to
    /// owner-only on the next save — the file carries the MCP token.
    #[cfg(unix)]
    #[test]
    fn a_save_narrows_a_world_readable_config_to_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").expect("seed");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        atomic_write(&path, "a = 2\n").expect("write");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "never wider than the owner");
    }

    #[test]
    fn save_persists_format_preserving_and_flags_restart_keys() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, wallet, _store) = node(&dir);

            let settings = SessionSettings {
                mcp_port: 5555,
                anonymity: "tor".to_string(),
                ..SessionSettings::default()
            };
            wallet
                .execute(Command::SetNodePosture {
                    posture: molt_core::NodePosture::of(&settings),
                })
                .await
                .expect("posture");

            let text = wait_for_file(&path, |t| t.contains("port = 5555")).await;
            // the user's comment and the strict schema both survive
            assert!(text.contains("# hands off, this is my config"));
            let cfg = molt_config::parse(&text).expect("saved file parses strictly");
            let s = Settings::from(&cfg);
            assert_eq!(s.mcp_port, 5555);
            assert_eq!(s.anonymity, "tor");

            // the async write outcome lands in the notice…
            wait_for_notice(&wallet, "saved").await;
            // …and the restart-required keys are flagged as shared state
            let sv = session(&wallet).await;
            assert_eq!(
                sv.restart_required,
                vec![
                    "mcp.port".to_string(),
                    "transport.anonymity.network".to_string()
                ]
            );
        });
    }

    /// The renderer is a boot-only, file-owned key (`[ui] renderer`): the
    /// session does not carry it, so a settings save must leave it alone
    /// instead of resetting a hand-set value to the default.
    #[test]
    fn a_save_keeps_the_file_owned_renderer() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("config.toml");
            std::fs::write(
                &path,
                molt_config::render(&Settings {
                    renderer: "software".to_string(),
                    ..Settings::default()
                }),
            )
            .expect("seed config");
            let (wallet, _store) =
                spawn_with_config(GroupConfig::demo(), SessionView::default(), path.clone())
                    .expect("spawn with config");

            wallet
                .execute(Command::SetNodePosture {
                    posture: molt_core::NodePosture::of(&SessionSettings {
                        mcp_port: 5555,
                        ..SessionSettings::default()
                    }),
                })
                .await
                .expect("posture");

            let text = wait_for_file(&path, |t| t.contains("port = 5555")).await;
            assert!(
                text.contains("renderer = \"software\""),
                "a save reset the renderer:\n{text}"
            );
        });
    }

    /// `[wiki]` rides the session: a hand edit reaches it, a save writes
    /// the session's values.
    #[test]
    fn the_wiki_keys_round_trip_through_the_session() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("config.toml");
            std::fs::write(&path, molt_config::render(&Settings::default())).expect("seed config");
            let (wallet, _store) =
                spawn_with_config(GroupConfig::demo(), SessionView::default(), path.clone())
                    .expect("spawn with config");
            let edited = molt_config::render(&Settings {
                wiki_agent_search: true,
                wiki_model_dir: "/m".to_string(),
                ..Settings::default()
            });
            std::fs::write(&path, edited).expect("hand edit");
            let mut seen = false;
            for _ in 0..200 {
                let s = session(&wallet).await.settings;
                if s.wiki_agent_search && s.wiki_model_dir == "/m" {
                    seen = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert!(seen, "a hand edit of [wiki] never reached the session");
            wallet
                .execute(Command::PatchSettings {
                    patch: serde_json::json!({ "wiki_agent_search": false, "wiki_semantic": true }),
                })
                .await
                .expect("patch");
            let text = wait_for_file(&path, |t| t.contains("semantic = true")).await;
            let s = molt_config::salvage(&text);
            assert!(!s.wiki_agent_search && s.wiki_semantic && s.wiki_model_dir == "/m", "{text}");
        });
    }

    /// The groups live in the UI-state file: a toggle writes it, drops a
    /// legacy `[ui]` key from config.toml (v0.1.1 would refuse it), and a
    /// hand edit of config.toml does not reset them.
    #[test]
    fn discussion_groups_go_to_the_ui_state_file_and_leave_config_toml() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("config.toml");
            let legacy = molt_config::render(&Settings::default())
                .replace("[ui]\n", "[ui]\ndiscussion_groups_open = [\"memory\"]\n");
            std::fs::write(&path, &legacy).expect("seed config");
            assert!(molt_config::parse(&legacy).is_ok(), "the legacy key still parses here");
            let boot = SessionView {
                settings: SessionSettings {
                    discussion_groups_open: vec!["memory".to_string()],
                    ..SessionSettings::default()
                },
                ..SessionView::default()
            };
            let (wallet, store) = spawn_with_config(GroupConfig::demo(), boot, path.clone()).expect("spawn");
            wallet
                .execute(Command::SetDiscussionGroup { kind: "organization".to_string(), open: true })
                .await
                .expect("toggle");
            let state = molt_config::ui_state_path(&path);
            let text = wait_for_file(&state, |t| t.contains("organization")).await;
            assert_eq!(
                molt_config::parse_ui_state(&text).map(|u| u.discussion_groups_open),
                Some(vec!["memory".to_string(), "organization".to_string()])
            );
            let config = wait_for_file(&path, |t| !t.contains("discussion_groups_open")).await;
            assert!(molt_config::parse(&config).is_ok());

            std::fs::write(&path, config.replace("lang = \"en\"", "lang = \"de\"")).expect("hand edit");
            store.poll_now().await;
            let sv = session(&wallet).await;
            assert_eq!(sv.language, "de", "the edit landed");
            assert_eq!(sv.settings.discussion_groups_open, ["memory", "organization"]);
        });
    }

    /// The UI-state file is a convenience: when it cannot be written, the
    /// config save still lands and the groups hold for the session.
    #[test]
    fn an_unwritable_ui_state_file_does_not_fail_the_config_save() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, wallet, _store) = node(&dir);
            std::fs::create_dir(molt_config::ui_state_path(&path)).expect("a directory where the file goes");
            wallet
                .execute(Command::SetDiscussionGroup { kind: "memory".to_string(), open: true })
                .await
                .expect("toggle");
            wallet
                .execute(Command::SetFonts { app: 16, nav: 13, editor: 14 })
                .await
                .expect("fonts");
            wait_for_file(&path, |t| t.contains("font_app = 16")).await;
            let sv = session(&wallet).await;
            assert!(!sv.notice.starts_with("save-failed"), "{}", sv.notice);
            assert_eq!(sv.settings.discussion_groups_open, ["memory"]);
        });
    }

    #[test]
    fn our_own_write_does_not_echo_back_as_reload() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, wallet, store) = node(&dir);

            let settings = SessionSettings {
                tor_port: 9150,
                ..SessionSettings::default()
            };
            wallet
                .execute(Command::SetNodePosture {
                    posture: molt_core::NodePosture::of(&settings),
                })
                .await
                .expect("posture");
            wait_for_file(&path, |t| t.contains("port = 9150")).await;
            wait_for_notice(&wallet, "saved").await;

            // force the watcher over its own write: it must NOT reload
            store.poll_now().await;
            let sv = session(&wallet).await;
            assert_eq!(sv.notice, "saved", "self-write echoed back as a reload");
            assert_eq!(sv.settings.tor_port, 9150);
        });
    }

    #[test]
    fn external_edit_reloads_invalid_conflicts_then_recovers() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, wallet, store) = node(&dir);

            // external valid edit -> mirrored into the session
            let edited = molt_config::update(
                &std::fs::read_to_string(&path).expect("read"),
                &Settings {
                    lang: "de".to_string(),
                    mcp_port: 6060,
                    ..Settings::default()
                },
            )
            .expect("edit");
            std::fs::write(&path, &edited).expect("write");
            store.poll_now().await;
            let sv = session(&wallet).await;
            assert_eq!(sv.notice, "config-reloaded");
            assert_eq!(sv.language, "de");
            assert_eq!(sv.settings.mcp_port, 6060);
            assert_eq!(sv.restart_required, vec!["mcp.port".to_string()]);

            // external broken edit -> conflict notice, session keeps values
            std::fs::write(&path, "this is not::: toml").expect("break");
            store.poll_now().await;
            let sv = session(&wallet).await;
            assert_eq!(sv.notice, "config-conflict");
            assert_eq!(sv.settings.mcp_port, 6060, "session must keep last good");

            // the user fixes the file -> next poll applies it
            std::fs::write(&path, &edited).expect("fix");
            store.poll_now().await;
            assert_eq!(session(&wallet).await.settings.mcp_port, 6060);
        });
    }

    /// A hand edit the watcher has not seen yet survives a save that lands
    /// first: the save merges over it instead of writing the stale session.
    #[test]
    fn a_save_before_the_poll_keeps_the_external_edit() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, wallet, _store) = node(&dir);
            let text = std::fs::read_to_string(&path).expect("read");
            let edited = molt_config::update(
                &text,
                &Settings {
                    mcp_token: "rotated".to_string(),
                    ..molt_config::salvage(&text)
                },
            )
            .expect("edit");
            std::fs::write(&path, &edited).expect("write");
            wallet
                .execute(Command::SetLanguage { lang: "de".to_string() })
                .await
                .expect("language");
            let text = wait_for_file(&path, |t| t.contains("lang = \"de\"")).await;
            let on_disk = Settings::from(&molt_config::parse(&text).expect("parses"));
            assert_eq!(on_disk.mcp_token, "rotated", "the save undid the hand edit");
            let sv = session(&wallet).await;
            assert_eq!(sv.settings.mcp_token, "rotated");
            assert_eq!(sv.language, "de");
        });
    }

    #[test]
    fn valid_toml_with_invalid_values_is_a_conflict() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, wallet, store) = node(&dir);

            // well-formed TOML, but a value the engine's validation rejects
            let broken = std::fs::read_to_string(&path)
                .expect("read")
                .replace("network = \"none\"", "network = \"bogus\"");
            std::fs::write(&path, broken).expect("write");
            store.poll_now().await;
            let sv = session(&wallet).await;
            assert_eq!(sv.notice, "config-conflict");
            assert_eq!(sv.settings.anonymity, "none", "session must keep last good");
        });
    }

    /// E4: a lock file left by a crashed run — even one naming a PID that
    /// exists again after a reboot (here: our own) — is not a holder; only
    /// a live flock is.
    #[test]
    fn a_stale_lock_naming_a_live_pid_is_not_a_holder() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").expect("config");
        std::fs::write(lock_path_for(&path), std::process::id().to_string()).expect("stale lock");
        let (_lock, held) = acquire_lock(&path).expect("a stale lock is swept, not honoured");
        // …and while we hold it, a second acquire fails fast
        let err = acquire_lock(&path).expect_err("the flock is exclusive");
        assert!(err.to_string().contains("already runs"), "{err}");
        drop(held);
    }

    #[test]
    fn a_second_node_on_the_same_config_fails_fast() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, _wallet, _store) = node(&dir);
            let Err(err) = spawn_with_config(GroupConfig::demo(), SessionView::default(), path)
            else {
                panic!("second node must be refused");
            };
            let msg = err.to_string();
            assert!(msg.contains("already runs"), "unexpected error: {msg}");
            assert!(
                msg.contains(&std::process::id().to_string()),
                "error must name the holding pid: {msg}"
            );
        });
    }

    #[test]
    fn shutdown_releases_the_lock() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, _wallet, store) = node(&dir);
            store.shutdown().await;
            assert!(!lock_path_for(&path).exists());
            // a fresh node can start again on the same config
            let (_w2, s2) =
                spawn_with_config(GroupConfig::demo(), SessionView::default(), path.clone())
                    .expect("restart after shutdown");
            s2.shutdown().await;
        });
    }

    #[test]
    fn language_and_theme_persist_silently() {
        rt().block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let (path, wallet, _store) = node(&dir);
            wallet
                .execute(Command::SetLanguage {
                    lang: "de".to_string(),
                })
                .await
                .expect("set language");
            let text = wait_for_file(&path, |t| t.contains("lang = \"de\"")).await;
            assert!(molt_config::parse(&text).is_ok());
            // silent: no "saved" toast for a language click
            assert_eq!(session(&wallet).await.notice, "");
        });
    }
}
