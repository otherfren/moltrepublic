// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared app/session state: navigation, language, theme, settings and the
//! locally known workspaces. All of it is co-equal — the GUI and MCP drive
//! the same commands and mirror the same session.
//!
//! The workspace verbs are storage-backed on a persistent engine
//! ([`crate::spawn_with_config`] / [`crate::spawn_with_storage`]): open
//! loads snapshot + log tail through the event applier, close writes a
//! closing snapshot and releases the LOCK, delete moves the directory to
//! the recoverable `.trash`. On a storage-less engine ([`crate::spawn`])
//! they keep the original session-only behavior.

use std::path::PathBuf;

use molt_core::{
    roster_members, MoltError, Reply, Screen, SessionScope, SessionSettings, Surface,
    WorkspaceEvent, WorkspaceId, WorkspaceInfo,
};

use molt_core::consulate::client::Door;

use crate::{ActiveStorage, State};

/// A workspace directory's real on-disk size, clamped into the list
/// entry's `u32` KiB field. One recursive walk of a single directory —
/// called only at the quiescent entry choke points (materialize, open,
/// clean close), never per message and never on the org-apply path: a
/// wire-driven block apply must not stat-walk on the actor, and the
/// async writer may not have flushed the change yet anyway.
pub(crate) fn entry_size_kib(dir: &std::path::Path) -> u32 {
    u32::try_from(molt_storage::workspace_size_kib(dir)).unwrap_or(u32::MAX)
}

/// The honest health reason for a Nostr workspace before the N5 relay
/// runtime exists. ONE literal: it is set both when a workspace is
/// materialized (first session) and when one is reopened, and the two must
/// not drift into two different promises.
/// Why a Nostr workspace has no live channel. Since N5.2 the runtime exists,
/// so this is no longer "the build cannot do it" but "this node could not
/// bring it up" — a missing MLS group, or no relay of the republic's that
/// this node may dial.
pub(crate) const NOSTR_RUNTIME_PENDING: &str =
    "no relay channel - check this republic's relays in Settings";

/// The republic id a loaded history was founded under.
fn founded_id(loaded: &molt_storage::LoadedState) -> String {
    let of = |body: &WorkspaceEvent| match body {
        WorkspaceEvent::Founded { republic_id, .. } => Some(republic_id.clone()),
        _ => None,
    };
    let snap = loaded.snapshot.as_ref().map(|s| s.state.republic_id.clone()).filter(|id| !id.is_empty());
    snap.or_else(|| loaded.tail.iter().find_map(|env| of(&env.body))).unwrap_or_default()
}

impl State {
    pub(crate) fn cmd_navigate(&mut self, screen: Screen) -> Result<Reply, MoltError> {
        // a founding or join in flight keeps running behind any screen and
        // ends by Cancel only - but no workspace is used beside it: its
        // seal would take the session over mid-use
        if screen == Screen::Main {
            if let Some(why) = self.ritual_busy() {
                return Err(MoltError::WorkspaceBusy(why.to_string()));
            }
        }
        // a join starts at the link entry; `Join` only shows a run
        self.session.screen = if screen == Screen::Join && self.session.join.run.step == 0 {
            Screen::Restore
        } else {
            screen
        };
        self.session.notice = String::new();
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    pub(crate) fn cmd_select_surface(&mut self, surface: Surface) -> Result<Reply, MoltError> {
        self.require_feature(surface)?;
        self.session.surface = surface;
        self.session.view = surface.default_view().to_string();
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    pub(crate) fn cmd_select_view(
        &mut self,
        surface: Surface,
        view: String,
    ) -> Result<Reply, MoltError> {
        self.require_feature(surface)?;
        if !surface.views().iter().any(|(k, _)| *k == view) {
            return Err(MoltError::UnknownView(surface, view));
        }
        self.session.surface = surface;
        self.session.view = view;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    pub(crate) fn cmd_set_language(&mut self, lang: String) -> Result<Reply, MoltError> {
        self.session.language = lang;
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    pub(crate) fn cmd_set_theme(&mut self, theme: String) -> Result<Reply, MoltError> {
        self.session.theme = theme;
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Set the three GUI font sizes (px) — a hot local pref like the
    /// theme: validate, silent persist, immediate re-emit.
    pub(crate) fn cmd_set_fonts(
        &mut self,
        app: u16,
        nav: u16,
        editor: u16,
    ) -> Result<Reply, MoltError> {
        validate_fonts(app, nav, editor)?;
        self.session.settings.font_app = app;
        self.session.settings.font_nav = nav;
        self.session.settings.font_editor = editor;
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Show one discussion-group kind expanded or collapsed (a view pref).
    pub(crate) fn cmd_set_discussion_group(&mut self, kind: &str, open: bool) -> Result<Reply, MoltError> {
        if molt_core::discussion_group_kinds([kind]).is_empty() {
            return Err(MoltError::Settings(format!("unknown discussion group kind={kind}")));
        }
        let groups = &mut self.session.settings.discussion_groups_open;
        groups.retain(|k| k != kind);
        if open {
            groups.push(kind.to_string());
        }
        *groups = molt_core::discussion_group_kinds(groups.iter().map(String::as_str));
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Flip this node's read-receipts preference (a hot local pref — no
    /// restart). Silent persist to `config.toml`, then re-emit the session so
    /// the GUI reflects the new state (and, symmetrically, hides/shows others'
    /// receipts).
    pub(crate) fn cmd_set_read_receipts(&mut self, enabled: bool) -> Result<Reply, MoltError> {
        self.session.settings.read_receipts = enabled;
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// The GUI's direct door for the wake command. The value also rides
    /// the settings surface (`poke_wake_command`, ADR-0007) — both go
    /// through [`validate_wake_command`].
    pub(crate) fn cmd_set_wake_command(&mut self, command: String) -> Result<Reply, MoltError> {
        let command = command.trim().to_string();
        validate_wake_command(&command)?;
        self.session.settings.poke_wake_command = command;
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Add a relay: validated + normalized, appended at the lowest priority,
    /// unconfirmed. Adding never connects — see `docs_archive/transport/relay_pool.md`.
    /// A live founding minted its invites from the pool as it was at
    /// `CreateStart` — changing the pool now does NOT retro-fit them.
    ///
    /// Reported from real use (2026-08-01): a founder whose joiner was refused
    /// with "no relay in common" added a shared relay, watched the pool go
    /// green on both sides, and the SAME invite kept being refused. Nothing
    /// said the links in their hand were stale. Said once per change, in the
    /// founding log where the links are.
    fn note_if_invites_went_stale(&mut self) {
        if self.net_ritual.is_none() || self.session.create.run.outcome != 0 {
            return;
        }
        let line = "⚠ the relay pool changed - minted invites still name the old relays; \
                    cancel and re-mint"
            .to_string();
        if self.session.create.run.log.last() == Some(&line) {
            return;
        }
        self.session.create.run.push_log(line);
    }

    pub(crate) fn cmd_relay_add(&mut self, url: String) -> Result<Reply, MoltError> {
        let url = molt_core::relay::normalize_relay_url(&url)
            .map_err(|e| MoltError::Settings(e.to_string()))?;
        if self.session.settings.relays.iter().any(|r| r.url == url) {
            return Err(MoltError::Settings(format!(
                "{url} is already in the relay pool"
            )));
        }
        self.session
            .settings
            .relays
            .push(molt_core::relay::RelayEntry { url, confirmed: false });
        self.note_if_invites_went_stale();
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Drop a relay from the pool entirely.
    pub(crate) fn cmd_relay_remove(&mut self, url: String) -> Result<Reply, MoltError> {
        let url = molt_core::relay::normalize_relay_url(&url)
            .map_err(|e| MoltError::Settings(e.to_string()))?;
        let dialable = self.dialable_group_relays();
        let before = self.session.settings.relays.len();
        self.session.settings.relays.retain(|r| r.url != url);
        self.note_if_invites_went_stale();
        if self.session.settings.relays.len() == before {
            return Err(MoltError::Settings(format!("{url} is not in the relay pool")));
        }
        self.withdraw_probes(|u| u == url);
        self.dialable_relays_changed(&dialable);
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Move a relay one position — the pool order IS the dial priority.
    /// Moving past an edge is a no-op, not an error (a GUI arrow at the end
    /// of the list should not raise).
    pub(crate) fn cmd_relay_move(&mut self, url: String, up: bool) -> Result<Reply, MoltError> {
        let url = molt_core::relay::normalize_relay_url(&url)
            .map_err(|e| MoltError::Settings(e.to_string()))?;
        let at = self
            .session
            .settings
            .relays
            .iter()
            .position(|r| r.url == url)
            .ok_or_else(|| MoltError::Settings(format!("{url} is not in the relay pool")))?;
        let to = if up { at.checked_sub(1) } else { at.checked_add(1) };
        if let Some(to) = to.filter(|t| *t < self.session.settings.relays.len()) {
            self.session.settings.relays.swap(at, to);
            self.persist_settings(false);
            self.emit_session(SessionScope::Full);
        }
        Ok(Reply::Ack)
    }

    /// Confirm a relay. A NON-ONION relay (clearnet or local — both reached
    /// outside Tor, §10.14) is refused without the explicit acknowledgement —
    /// the gate lives here, so an MCP agent faces exactly what a human
    /// clicking through the GUI warning faces.
    pub(crate) fn cmd_relay_confirm(
        &mut self,
        url: String,
        accept_clearnet: bool,
    ) -> Result<Reply, MoltError> {
        let url = molt_core::relay::normalize_relay_url(&url)
            .map_err(|e| MoltError::Settings(e.to_string()))?;
        match molt_core::relay::relay_kind(&url) {
            molt_core::relay::RelayKind::Onion => {}
            molt_core::relay::RelayKind::Clearnet if !accept_clearnet => {
                return Err(MoltError::Settings(format!(
                    "{url} is a CLEARNET relay: its operator sees this node's \
                     subscriptions, and its IP address unless Tor is on. Confirm \
                     it explicitly (accept_clearnet) to use it"
                )));
            }
            molt_core::relay::RelayKind::Local if !accept_clearnet => {
                return Err(MoltError::Settings(format!(
                    "{url} is a LOCAL relay: it is reached directly on this \
                     machine or network, never over Tor. Confirm it explicitly \
                     (accept_clearnet) to use it"
                )));
            }
            _ => {}
        }
        if !self.session.settings.relays.iter().any(|r| r.url == url) {
            return Err(MoltError::Settings(format!("{url} is not in the relay pool")));
        }
        // ADR-0004 amendment (2026-07-31): the acknowledgement IS the
        // consent, and consent is REMEMBERED. Confirming a non-onion relay
        // with `accept_clearnet` therefore also activates non-onion dialing
        // and persists that — instead of demanding a second, session-only
        // unlock that reset on every restart (which turned one informed
        // decision into an endless re-confirmation loop, without making the
        // node any safer). Applied BEFORE the probe: the probe dials, and
        // dialing is exactly what was just consented to.
        if accept_clearnet
            && molt_core::relay::relay_kind(&url) != molt_core::relay::RelayKind::Onion
        {
            let dialable = self.dialable_group_relays();
            self.clearnet_session = true;
            self.session.settings.clearnet_relays_enabled = true;
            self.mark_restart_required();
            self.dialable_relays_changed(&dialable);
        }
        self.persist_settings(false);
        self.emit_session(SessionScope::Full);
        // B4: the confirmation lands on the PROBE's verdict, off-actor — an
        // unusable relay never becomes a confirmed one. The add stays
        // dial-free (ADR-0004's "adding is safe"); the confirm is the
        // moment dialing was consented to, so the probe dials here. Until
        // the verdict lands, founding/joining refuse (pending_relay_confirms):
        // they must not mint from a pool the operator just changed.
        let reply = self.spawn_relay_probe(url.clone(), true);
        if reply.is_ok() {
            self.pending_relay_confirms.insert(url);
        }
        reply
    }

    /// B4: vet a relay without touching the pool — the standalone tool half
    /// of the probe (`RelayProbe`); the verdict lands on the notice channel.
    pub(crate) fn cmd_relay_probe(&mut self, url: String) -> Result<Reply, MoltError> {
        let url = molt_core::relay::normalize_relay_url(&url)
            .map_err(|e| MoltError::Settings(e.to_string()))?;
        self.spawn_relay_probe(url, false)
    }

    /// Spawn the off-actor relay probe; its verdict returns as
    /// [`molt_core::Command::NetRelayProbed`].
    fn spawn_relay_probe(&mut self, url: String, confirm: bool) -> Result<Reply, MoltError> {
        // the relay being decided on is not in the dialable set: the probe
        // dials under its own keeper, which a withdrawal empties
        let keeper = std::sync::Arc::new(molt_net::dial::RelayGateKeeper::default());
        keeper.set(std::slice::from_ref(&url));
        let dialer = self
            .resolve_dialer()
            .map_err(MoltError::Settings)?
            .ungated()
            .with_gate(keeper.gate());
        self.session.notice = format!("relay-probing:{url}");
        self.emit_session(SessionScope::Full);
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return Ok(Reply::Ack);
        };
        self.probe_gates.push(crate::RelayProbe {
            url: url.clone(),
            confirm,
            keeper: std::sync::Arc::downgrade(&keeper),
            withdrawn: false,
        });
        tokio::spawn(async move {
            let (error, unreachable) = match molt_net::relay_runtime::probe_relay(&dialer, &url)
                .await
            {
                molt_net::relay_runtime::ProbeVerdict::Usable => (String::new(), false),
                molt_net::relay_runtime::ProbeVerdict::Unreachable(e) => (e, true),
                molt_net::relay_runtime::ProbeVerdict::Unusable(e) => (e, false),
            };
            // gone before the verdict: the actor tells this probe's entry by it
            drop(keeper);
            crate::send_internal(&cmd_tx, molt_core::Command::NetRelayProbed { url, error, unreachable, confirm }).await;
        });
        Ok(Reply::Ack)
    }

    /// The probe verdict lands ([`molt_core::Command::NetRelayProbed`]):
    /// a USABLE relay completes its pending confirmation; an UNUSABLE one
    /// (it answered, and disqualified itself) never does; an UNREACHABLE
    /// one cannot be judged — the operator's consent stands, the entry
    /// confirms, and the verdict says so honestly (`relay-unverified:`).
    /// Without that middle class an onion relay could never be confirmed
    /// while Tor is off, and a relay's downtime would veto the operator.
    pub(crate) fn cmd_net_relay_probed(
        &mut self,
        url: String,
        error: String,
        unreachable: bool,
        confirm: bool,
    ) -> Result<Reply, MoltError> {
        // every CONFIRM verdict settles the pending confirmation — refused,
        // unreachable, confirmed or gone-entry alike (the founding/join
        // gate waits on this). A standalone probe's verdict (confirm =
        // false) must NOT: it can land while the confirm probe for the same
        // URL is still in flight, and clearing the gate then re-opens the
        // exact minted-from-a-changing-pool race the gate exists for.
        if confirm {
            self.pending_relay_confirms.remove(&url);
        }
        // a probe whose relay was withdrawn meanwhile decides nothing
        let ended = |p: &crate::RelayProbe| p.url == url && p.confirm == confirm && p.keeper.strong_count() == 0;
        if let Some(at) = self.probe_gates.iter().position(ended) {
            if self.probe_gates.remove(at).withdrawn {
                if self.session.notice == format!("relay-probing:{url}") {
                    self.session.notice = String::new();
                    self.emit_session(SessionScope::Full);
                }
                return Ok(Reply::Ack);
            }
        }
        if !error.is_empty() && !unreachable {
            self.session.notice = format!("relay-refused:{url} - {error}");
            self.emit_session(SessionScope::Full);
            return Ok(Reply::Ack);
        }
        if confirm {
            // the entry may have been removed while the probe ran — a
            // verdict for a gone entry is a no-op, never a re-insert
            let dialable = self.dialable_group_relays();
            if let Some(entry) =
                self.session.settings.relays.iter_mut().find(|r| r.url == url)
            {
                entry.confirmed = true;
                self.note_if_invites_went_stale();
                self.dialable_relays_changed(&dialable);
                self.persist_settings(false);
            }
        }
        self.session.notice = if unreachable {
            format!("relay-unverified:{url} - {error}")
        } else {
            format!("relay-ok:{url}")
        };
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Withdraw a relay's confirmation: it stays in the pool, but is no
    /// longer dialed.
    pub(crate) fn cmd_relay_revoke(&mut self, url: String) -> Result<Reply, MoltError> {
        let url = molt_core::relay::normalize_relay_url(&url)
            .map_err(|e| MoltError::Settings(e.to_string()))?;
        let dialable = self.dialable_group_relays();
        let entry = self
            .session
            .settings
            .relays
            .iter_mut()
            .find(|r| r.url == url)
            .ok_or_else(|| MoltError::Settings(format!("{url} is not in the relay pool")))?;
        entry.confirmed = false;
        self.withdraw_probes(|u| u == url);
        self.dialable_relays_changed(&dialable);
        self.persist_settings(false);
        self.note_if_invites_went_stale();
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Turn dialing of NON-onion relays (clearnet, LAN, loopback) on or off.
    ///
    /// **Persisted since the ADR-0004 amendment (2026-07-31)** — both the ON
    /// and the OFF decision. It used to be session-only, resetting on every
    /// start; that did not protect anything an operator had not already
    /// consented to, it merely made the consent unrepeatable in practice
    /// (every restart, every config edit, ask again). Going dark is
    /// remembered for the same reason: a deliberate OFF must not be undone
    /// by the next restart.
    pub(crate) fn cmd_relay_clearnet_session(&mut self, unlock: bool) -> Result<Reply, MoltError> {
        let dialable = self.dialable_group_relays();
        self.clearnet_session = unlock;
        self.session.settings.clearnet_relays_enabled = unlock;
        if !unlock {
            self.withdraw_probes(|u| molt_core::relay::relay_kind(u) != molt_core::relay::RelayKind::Onion);
        }
        self.mark_restart_required();
        self.dialable_relays_changed(&dialable);
        self.persist_settings(false);
        self.note_if_invites_went_stale();
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Stop the relay probes `withdrawn` names: their keeper goes (the probe
    /// stops dialing at once) and so does any confirmation they would land.
    fn withdraw_probes(&mut self, withdrawn: impl Fn(&str) -> bool) {
        for probe in self.probe_gates.iter_mut().filter(|p| withdrawn(&p.url)) {
            probe.withdrawn = true;
            if let Some(keeper) = probe.keeper.upgrade() {
                keeper.set(&[]);
            }
        }
        self.pending_relay_confirms.retain(|u| !withdrawn(u));
    }

    /// Change only the settings the payload names ([`Command::PatchSettings`]).
    ///
    /// Merging happens HERE and not at the frontend for one reason: the
    /// frontend does not hold the live settings, so it cannot tell "omitted"
    /// from "set to the default" — which is how a partial `save_settings`
    /// could take a Tor node onto clearnet. The merge base is the running
    /// session; the result then goes through the ordinary save, so it gets
    /// the same validation and the same relay-pool re-merge.
    pub(crate) fn cmd_patch_settings(
        &mut self,
        patch: serde_json::Value,
    ) -> Result<Reply, MoltError> {
        let serde_json::Value::Object(fields) = patch else {
            return Err(MoltError::Settings("the patch must be a JSON object".to_string()));
        };
        if fields.is_empty() {
            return Err(MoltError::Settings("the patch names no setting".to_string()));
        }
        let mut base = serde_json::to_value(&self.session.settings)
            .map_err(|e| MoltError::Settings(format!("reading the current settings: {e}")))?;
        let serde_json::Value::Object(base_map) = &mut base else {
            return Err(MoltError::Settings("settings are not an object".to_string()));
        };
        // the write-only secrets never serialize, so the base carries none of
        // them: a patch may SET one (write-only), an absent key keeps it
        let names: std::collections::BTreeSet<String> = fields.keys().cloned().collect();
        for (k, v) in fields {
            // the relay pool keeps its one door (the Relay* commands), and
            // an unknown key is a typo the caller has to hear about — a
            // silently ignored `anonimity` reads exactly like a setting
            // that did not take
            if k == "relays" || k == "clearnet_relays_enabled" {
                return Err(MoltError::Settings(format!(
                    "`{k}` is set by the relay commands, not here"
                )));
            }
            if !base_map.contains_key(&k) && !WRITE_ONLY_SECRETS.contains(&k.as_str()) {
                return Err(MoltError::Settings(format!("unknown setting `{k}`")));
            }
            base_map.insert(k, v);
        }
        let mut merged: SessionSettings = serde_json::from_value(base)
            .map_err(|e| MoltError::Settings(format!("the patch does not fit the settings: {e}")))?;
        // a confirmation belongs to one daemon: a new URL starts unconfirmed
        // unless the same patch confirms it
        if merged.wallet_daemon_url != self.session.settings.wallet_daemon_url
            && !names.contains("wallet_daemon_confirmed")
        {
            merged.wallet_daemon_confirmed = false;
        }
        if !names.contains("wallet_daemon_login") {
            merged.wallet_daemon_login = self.session.settings.wallet_daemon_login.clone();
        }
        rename_wake_reasons(&mut merged);
        validate_settings(&merged)?;
        let stored = &self.session.settings;
        let of = |key: &str, new: &str, old: &str| if names.contains(key) { new.to_string() } else { old.to_string() };
        check_key_is_its_own(
            &of("mcp_check_token", &merged.mcp_check_token, &stored.mcp_check_token),
            &[of("mcp_token", &merged.mcp_token, &stored.mcp_token), of("mcp_read_token", &merged.mcp_read_token, &stored.mcp_read_token)],
        )?;
        let daemon_moved = daemon_moved(&self.session.settings, &merged);
        // the wholesale save below keeps the STORED daemon: this is its door
        let stored = &mut self.session.settings;
        stored.wallet_daemon_url = merged.wallet_daemon_url.clone();
        stored.wallet_daemon_confirmed = merged.wallet_daemon_confirmed;
        stored.wallet_daemon_login = merged.wallet_daemon_login.clone();
        stored.wallet_network = merged.wallet_network.clone();
        stored.s3_plaintext_confirmed = merged.s3_plaintext_confirmed.clone();
        stored.wiki_agent_search = merged.wiki_agent_search;
        stored.wiki_semantic = merged.wiki_semantic;
        stored.wiki_model_dir = merged.wiki_model_dir.clone();
        stored.consulate_rest = merged.consulate_rest;
        stored.consulate_mcp = merged.consulate_mcp;
        stored.consulate_bind = merged.consulate_bind.clone();
        stored.consulate_port = merged.consulate_port;
        stored.consulate_check = merged.consulate_check;
        stored.consulate_check_command = merged.consulate_check_command.clone();
        let named = |key: &str, value: &str| names.contains(key).then(|| value.to_string());
        let secrets = molt_core::NodePosture {
            mcp_token: named("mcp_token", &merged.mcp_token),
            mcp_read_token: named("mcp_read_token", &merged.mcp_read_token),
            mcp_check_token: named("mcp_check_token", &merged.mcp_check_token),
            s3_secret_key: named("s3_secret_key", &merged.s3_secret_key),
            ..molt_core::NodePosture::of(&merged)
        };
        let sets_a_secret = secrets.mcp_token.is_some()
            || secrets.mcp_read_token.is_some()
            || secrets.mcp_check_token.is_some()
            || secrets.s3_secret_key.is_some();
        let reply = self.cmd_save_settings(merged)?;
        // naming the folder again re-checks it: its files may have changed
        if names.contains("wiki_model_dir") {
            self.start_wiki_model_check();
        }
        if sets_a_secret {
            self.cmd_set_node_posture(secrets)?;
        }
        if daemon_moved {
            self.wallet_daemon_changed();
        }
        Ok(reply)
    }

    /// Set the host posture and the write-only secrets in one call — see
    /// [`Command::SetNodePosture`].
    pub(crate) fn cmd_set_node_posture(
        &mut self,
        p: molt_core::NodePosture,
    ) -> Result<Reply, MoltError> {
        let mut settings = self.session.settings.clone();
        settings.headless = p.headless;
        settings.workspace_dir = p.workspace_dir;
        settings.download_dir = p.download_dir;
        settings.mcp_port = p.mcp_port;
        settings.mcp_allow = p.mcp_allow;
        if let Some(token) = p.mcp_read_token {
            settings.mcp_read_token = token;
        }
        if let Some(token) = p.mcp_check_token {
            settings.mcp_check_token = token;
        }
        settings.anonymity = p.anonymity;
        settings.tor_mode = p.tor_mode;
        settings.tor_port = p.tor_port;
        if let Some(token) = p.mcp_token {
            settings.mcp_token = token;
        }
        if let Some(secret) = p.s3_secret_key {
            settings.s3_secret_key = secret;
        }
        rename_wake_reasons(&mut settings);
        validate_settings(&settings)?;
        check_key_is_its_own(&settings.mcp_check_token, &[settings.mcp_token.clone(), settings.mcp_read_token.clone()])?;
        self.invalidate_backup_listing_on_target_change(&settings);
        self.invalidate_tor_test_on_anonymity_change(&settings);
        self.session.settings = settings;
        self.prune_backup_checks();
        self.mark_restart_required();
        if self.store.is_some() {
            self.session.notice = String::new();
            self.persist_settings(true);
        } else {
            self.session.notice = "saved".to_string();
        }
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// A destination on the host: any ABSOLUTE path the node's user can
    /// reach (ADR-0007), with a BARE NAME resolved inside the download
    /// directory — the exchange folder both surfaces hand files over in.
    pub(crate) fn host_path(&self, dest: &str) -> Result<String, MoltError> {
        resolve_host_path(dest, &self.session.settings.download_dir)
    }

    pub(crate) fn cmd_save_settings(
        &mut self,
        settings: SessionSettings,
    ) -> Result<Reply, MoltError> {
        // the write-only secrets never ride a payload (they do not serialize),
        // so a wholesale save keeps the stored ones — `SetNodePosture` and
        // `PatchSettings` are their doors
        let mut settings = settings;
        keep_stored_secrets(&mut settings, &self.session.settings);
        rename_wake_reasons(&mut settings);
        validate_settings(&settings)?;
        self.invalidate_backup_listing_on_target_change(&settings);
        self.invalidate_tor_test_on_anonymity_change(&settings);
        // The relay pool has ONE way in: the `Relay*` commands, with their URL
        // validation and the clearnet acknowledgement. A wholesale settings
        // replacement must not become a second door — it would let a payload
        // inject a pre-confirmed clearnet relay past the gate, or silently
        // drop the operator's pool while changing an unrelated field.
        settings.relays = std::mem::take(&mut self.session.settings.relays);
        // …and the clearnet decision rides with the pool for the same reason:
        // it is set by the acknowledged confirmation / the explicit switch,
        // never by a wholesale settings replacement (which could otherwise
        // grant non-onion dialing, or silently revoke it, as a side effect of
        // changing an unrelated field).
        settings.clearnet_relays_enabled = self.session.settings.clearnet_relays_enabled;
        // file_cap_bytes carries no keep-current sentinel (FP4, 2026-08-16):
        // 0 is a VALUE — file sharing off — and "keep" is expressed by not
        // naming the field (patch_settings) or echoing the stored value
        // (the GUI draft does).
        // the font sizes have their own door too (`set_fonts`): a wholesale
        // save from a frontend that predates them must not reset the
        // operator's sizes as a side effect
        settings.font_app = self.session.settings.font_app;
        settings.font_nav = self.session.settings.font_nav;
        settings.font_editor = self.session.settings.font_editor;
        settings.discussion_groups_open = self.session.settings.discussion_groups_open.clone();
        // the purse's daemon has one door, `patch_settings`: a wholesale save
        // must not drop it or move its confirmation to another URL
        settings.wallet_daemon_url = self.session.settings.wallet_daemon_url.clone();
        settings.wallet_daemon_confirmed = self.session.settings.wallet_daemon_confirmed;
        settings.wallet_network = self.session.settings.wallet_network.clone();
        // the plaintext S3 acknowledgement too: a save neither grants nor drops it
        settings.s3_plaintext_confirmed = self.session.settings.s3_plaintext_confirmed.clone();
        // `[wiki]` too: its door is `patch_settings`
        settings.wiki_agent_search = self.session.settings.wiki_agent_search;
        settings.wiki_semantic = self.session.settings.wiki_semantic;
        settings.wiki_model_dir = self.session.settings.wiki_model_dir.clone();
        // and `[consulate]`: a save neither opens nor closes the port
        settings.consulate_rest = self.session.settings.consulate_rest;
        settings.consulate_mcp = self.session.settings.consulate_mcp;
        settings.consulate_bind = self.session.settings.consulate_bind.clone();
        settings.consulate_port = self.session.settings.consulate_port;
        settings.consulate_check = self.session.settings.consulate_check;
        settings.consulate_check_command = self.session.settings.consulate_check_command.clone();
        self.session.settings = settings;
        self.sync_relay_gate();
        self.prune_backup_checks();
        self.mark_restart_required();
        if self.store.is_some() {
            // The reply must not wait for the disk; the write outcome comes
            // back as a ConfigNotice ("saved" / "save-failed: …").
            self.session.notice = String::new();
            self.persist_settings(true);
        } else {
            // No config file attached (tests, ephemeral node): session-only.
            self.session.notice = "saved".to_string();
        }
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Mirror an externally edited `config.toml` into the shared session.
    /// Applied exactly like a save minus the persist step (the file already
    /// holds these values); invalid values are rejected back to the watcher,
    /// which keeps the last good state and raises `config-conflict`.
    pub(crate) fn cmd_reload_settings(
        &mut self,
        mut settings: SessionSettings,
        language: String,
        theme: String,
    ) -> Result<Reply, MoltError> {
        rename_wake_reasons(&mut settings);
        validate_settings(&settings)?;
        // not a config.toml key: the UI-state file is this node's alone
        settings.discussion_groups_open.clone_from(&self.session.settings.discussion_groups_open);
        if self.session.settings == settings
            && self.session.language == language
            && self.session.theme == theme
        {
            return Ok(Reply::Ack); // no visible change, no notice churn
        }
        self.invalidate_backup_listing_on_target_change(&settings);
        self.invalidate_tor_test_on_anonymity_change(&settings);
        let moved = daemon_moved(&self.session.settings, &settings);
        let model_moved = self.session.settings.wiki_model_dir.trim() != settings.wiki_model_dir.trim();
        let dialable = self.dialable_group_relays();
        let was_clearnet = self.clearnet_session;
        // fail closed: an edit can withdraw clearnet consent, never grant it
        self.clearnet_session &= settings.clearnet_relays_enabled;
        let pool_moved = self.session.settings.relays != settings.relays
            || was_clearnet != self.clearnet_session;
        let old_pool = std::mem::replace(&mut self.session.settings, settings).relays;
        let (pool, clearnet) = (self.session.settings.relays.clone(), self.clearnet_session);
        // an edit that removed a relay, or dropped the switch
        self.withdraw_probes(|u| {
            (old_pool.iter().any(|r| r.url == u) && !pool.iter().any(|r| r.url == u))
                || (!clearnet && molt_core::relay::relay_kind(u) != molt_core::relay::RelayKind::Onion)
        });
        self.prune_backup_checks();
        self.session.language = language;
        self.session.theme = theme;
        self.dialable_relays_changed(&dialable);
        if pool_moved {
            self.note_if_invites_went_stale();
        }
        self.mark_restart_required();
        if moved {
            self.wallet_daemon_changed();
        }
        if model_moved {
            self.start_wiki_model_check();
        }
        self.session.notice = "config-reloaded".to_string();
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// A changed S3 target invalidates what described the old one: each
    /// bucket's probe verdict, and for the backup bucket the table's bucket
    /// side too (the orphan rows and the listing verdict described the OLD
    /// bucket, and an in-flight listing against it must not land either —
    /// the generation bump drops it). Shared by save and reload — the honest
    /// reset happens however the settings change.
    fn invalidate_backup_listing_on_target_change(&mut self, new: &SessionSettings) {
        let old = &self.session.settings;
        // one account, several buckets: an edited endpoint or credential
        // makes EVERY bucket's verdict stale, an edited bucket name only its
        // own. A probe verdict describes one bucket at one endpoint.
        let account_changed = old.s3_endpoint != new.s3_endpoint
            || old.s3_access_key != new.s3_access_key
            || old.s3_secret_key != new.s3_secret_key;
        let changed = account_changed || old.s3_bucket != new.s3_bucket;
        if !changed {
            return;
        }
        // the "Test connection" verdict described the OLD endpoint — a
        // changed target is unprobed until the next Test, so the UI must not
        // keep claiming the new endpoint is reachable ("ok") or unreachable.
        self.session.s3_test = String::new();
        // the orphan rows + listing verdict also described the OLD bucket;
        // an in-flight listing against it must not land either (the gen bump
        // drops it).
        if !(self.session.s3_list.is_empty() && self.session.backup_orphans.is_empty()) {
            self.s3_list_gen += 1;
            self.session.s3_list = String::new();
            self.session.backup_orphans.clear();
            self.backup_listing = None;
        }
    }

    /// Re-run the orphan classification of the LAST real bucket listing
    /// against the CURRENT workspace list (field bug 2026-08-24): a local
    /// delete must surface the deleted workspace's bucket copies as
    /// restorable orphans, and a restore/fetch must retire its orphan row —
    /// both without a fresh network round. A no-op until a listing landed.
    pub(crate) fn reclassify_backups(&mut self) {
        let Some(objects) = self.backup_listing.as_ref() else {
            return;
        };
        let local_ids: Vec<String> = self
            .session
            .workspaces
            .iter()
            .map(|w| w.id.clone())
            .collect();
        self.session.backup_orphans =
            molt_core::backup_orphans_from_listing(objects, &local_ids, crate::now_secs());
        // reconcile the LOCAL rows' bucket-side cells with the real
        // listing: how many backup copies of each local workspace the
        // bucket actually holds (0 = none seen — never invented)
        for ws in &mut self.session.workspaces {
            ws.backup_copies = u32::try_from(
                objects
                    .iter()
                    .filter(|o| {
                        molt_core::parse_backup_key(&o.key).is_some_and(|(id, _)| id == ws.id)
                    })
                    .count(),
            )
            .unwrap_or(u32::MAX);
        }
    }

    /// Surface a config-persistence outcome (sent by the ConfigStore task).
    pub(crate) fn cmd_config_notice(&mut self, notice: String) -> Result<Reply, MoltError> {
        self.session.notice = notice;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Test the configured S3 backup target (the backup panel's Test button).
    /// Empty fields fall back to the saved settings (the GUI passes its
    /// draft, an MCP call may pass nothing to test what is persisted); the
    /// config is validated in-actor so a missing/malformed endpoint fails
    /// fast, then the SigV4-signed `HEAD /bucket` probe runs **off the
    /// actor** through the resolved dialer — over Tor exactly like the SMP
    /// traffic when Tor is configured, and a misconfigured Tor setting is
    /// itself the test failure (fail-closed, T4 §P7). The outcome returns as
    /// [`molt_core::Command::NetTestS3Result`].
    pub(crate) fn cmd_net_test_s3(
        &mut self,
        target: molt_core::S3Target,
        endpoint: String,
        access_key: String,
        secret_key: String,
        bucket: String,
    ) -> Result<Reply, MoltError> {
        let s = &self.session.settings;
        let or_saved = |v: String, saved: &str| if v.trim().is_empty() { saved.to_string() } else { v };
        // one endpoint and one credential pair for every bucket; only the
        // bucket name is per target
        let endpoint = or_saved(endpoint, &s.s3_endpoint);
        let access_key = or_saved(access_key, &s.s3_access_key);
        let secret_key = or_saved(secret_key, &s.s3_secret_key);
        let bucket = match target {
            molt_core::S3Target::Workspaces => or_saved(bucket, &s.s3_bucket),
        };
        let config = match molt_net::s3::S3Config::from_settings(
            &endpoint,
            &access_key,
            &secret_key,
            &bucket,
            &s.s3_plaintext_confirmed,
        ) {
                Ok(c) => c,
                Err(e) => {
                    self.set_s3_verdict(target, format!("error: {e}"));
                    self.emit_session(SessionScope::Full);
                    return Ok(Reply::Ack);
                }
            };
        let dialer = match self.dialer_for() {
            Ok(dialer) => dialer,
            Err(e) => {
                self.set_s3_verdict(target, format!("error: {e}"));
                self.emit_session(SessionScope::Full);
                return Ok(Reply::Ack);
            }
        };
        self.set_s3_verdict(target, "testing".to_string());
        self.emit_session(SessionScope::Full);
        if let Some(cmd_tx) = self.cmd_tx.upgrade() {
            tokio::spawn(async move {
                let client = molt_net::s3::S3Client::new(config, dialer);
                let result = match client.probe_bucket().await {
                    Ok(()) => "ok".to_string(),
                    Err(e) => format!("error: {e}"),
                };
                crate::send_internal(&cmd_tx, molt_core::Command::NetTestS3Result { target, result }).await;
            });
        }
        Ok(Reply::Ack)
    }

    /// Write a probe verdict into the slot that belongs to `target`.
    fn set_s3_verdict(&mut self, target: molt_core::S3Target, verdict: String) {
        match target {
            molt_core::S3Target::Workspaces => self.session.s3_test = verdict,
        }
    }

    /// Record an S3 probe outcome into the session (fed back from the
    /// off-actor probe task).
    pub(crate) fn cmd_net_test_s3_result(
        &mut self,
        target: molt_core::S3Target,
        result: String,
    ) -> Result<Reply, MoltError> {
        self.set_s3_verdict(target, result);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Test whether Tor is actually there and working (the anonymity panel's
    /// "Test Tor" button). Empty fields fall back to the saved settings (the
    /// GUI passes its unsaved draft, an MCP call may pass nothing).
    ///
    /// Everything that can be decided without a socket is decided here, in
    /// the actor: Tor not selected is a REFUSAL ([`molt_core::TorTestState::Off`] —
    /// never a verdict about Tor), and a configuration the fail-closed dialer
    /// rejects is `Misconfigured`. Only then does the two-rung probe run
    /// **off the actor** (`molt_net::tor_probe`), against the operator's own
    /// proxy and their own confirmed relay — the probe never picks a host
    /// (ADR-0004). The verdict returns as
    /// [`molt_core::Command::NetTestTorResult`].
    pub(crate) fn cmd_net_test_tor(
        &mut self,
        network: String,
        mode: String,
        port: u16,
    ) -> Result<Reply, MoltError> {
        let s = &self.session.settings;
        let network = if network.trim().is_empty() {
            s.anonymity.clone()
        } else {
            network
        };
        let mode = if mode.trim().is_empty() {
            s.tor_mode.clone()
        } else {
            mode
        };
        // port 0 is not a port anything can listen on, so it is the safe
        // "not given" marker for a surface that has no optional integer.
        let port = if port == 0 { s.tor_port } else { port };

        // a probe that is starting invalidates any older one still in flight
        self.tor_test_gen += 1;
        let generation = self.tor_test_gen;

        if network != "tor" {
            // echo what is actually CONFIGURED, not the effective label:
            // `effective_net_label` folds "nym" into "none", and telling an
            // operator who set `nym` that their network is `none` would
            // describe a setting they never made.
            return self.settle_tor_test(molt_core::TorTest {
                state: molt_core::TorTestState::Off,
                detail: format!(
                    "the configured anonymity network is `{}`, not tor - nothing was sent",
                    quote_for_display(&network)
                ),
                ..molt_core::TorTest::default()
            });
        }
        // gated: its target is a dialable relay, so the gate only ever
        // stops a test that races that relay's withdrawal
        self.sync_relay_gate();
        let dialer = match molt_net::dial::Dialer::resolve(&network, &mode, port) {
            Ok(dialer) => dialer.with_gate(self.relay_gate.gate()),
            Err(e) => {
                return self.settle_tor_test(molt_core::TorTest {
                    state: molt_core::TorTestState::Misconfigured,
                    // the message embeds the operator's own mode string
                    detail: clamp_for_display(&e.to_string(), 200),
                    ..molt_core::TorTest::default()
                });
            }
        };
        // belt and braces: `resolve` guarantees no clearnet dialer under
        // network=tor, and this test must never be the place that regresses it
        if !dialer.tor_on() {
            return self.settle_tor_test(molt_core::TorTest {
                state: molt_core::TorTestState::Off,
                detail: "the resolved transport does not route over Tor".to_string(),
                ..molt_core::TorTest::default()
            });
        }
        let target =
            molt_net::tor_probe::probe_target(&self.session.settings.relays, self.clearnet_session);
        // "testing" is only shown once the task really runs — a failed
        // upgrade (actor shutting down) must not wedge the state
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return Ok(Reply::Ack);
        };
        self.session.tor_test = molt_core::TorTest {
            state: molt_core::TorTestState::Testing,
            detail: String::new(),
            proxy: molt_net::tor_probe::proxy_of(&dialer),
            target: target.clone().unwrap_or_default(),
            ms: 0,
        };
        self.emit_session(SessionScope::Full);
        // the pool lives HERE — compute the no-target cause for the
        // verdict (TARGETGAP: the fixed hedge told an operator whose
        // relays ARE confirmed to go confirm them)
        let gap = target
            .is_none()
            .then(|| {
                molt_net::tor_probe::target_gap(
                    &self.session.settings.relays,
                    self.clearnet_session,
                )
            });
        tokio::spawn(async move {
            let result = molt_net::tor_probe::probe(&dialer, target.as_deref(), gap).await;
            crate::send_internal(
                &cmd_tx,
                molt_core::Command::NetTestTorResult {
                    result,
                    generation: Some(generation),
                },
            )
            .await;
        });
        Ok(Reply::Ack)
    }

    /// Write a Tor verdict that was decided in-actor (no probe ran).
    fn settle_tor_test(&mut self, result: molt_core::TorTest) -> Result<Reply, MoltError> {
        self.session.tor_test = result;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Record a Tor probe verdict (fed back from the off-actor probe task).
    /// A stale generation — the anonymity settings changed, or a newer probe
    /// started while this one was in flight — is dropped: a verdict describes
    /// exactly the configuration it tested.
    pub(crate) fn cmd_net_test_tor_result(
        &mut self,
        result: molt_core::TorTest,
        generation: Option<u64>,
    ) -> Result<Reply, MoltError> {
        if generation != Some(self.tor_test_gen) {
            return Ok(Reply::Ack);
        }
        self.session.tor_test = result;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Reset the embedded Tor client ([`molt_core::Command::NetResetTor`]).
    /// The removal runs off the actor and answers through the deferred slot.
    pub(crate) fn cmd_net_reset_tor(&mut self) -> Result<Reply, MoltError> {
        if !embedded_tor_in_use(&self.boot_settings, &self.session.settings) {
            return Err(MoltError::Settings("embedded Tor not in use".to_string()));
        }
        let Some(reply) = self.deferred_reply.take() else {
            return Err(MoltError::Engine("tor reset: no reply channel".to_string()));
        };
        tokio::spawn(async move {
            let out = match molt_net::dial::reset_embedded_tor().await {
                Ok(_) => Ok(Reply::Ack),
                Err(molt_net::NetError::TorMisconfigured(why)) => Err(MoltError::Settings(why)),
                Err(e) => Err(MoltError::Settings(e.to_string())),
            };
            let _ = reply.send(out);
        });
        Ok(Reply::Ack)
    }

    /// The log's newest entries ([`molt_core::Command::ReadLog`]); the file
    /// read runs off the actor and answers through the deferred slot.
    pub(crate) fn cmd_read_log(
        &mut self,
        lines: usize,
        level: molt_core::LogFilter,
    ) -> Result<Reply, MoltError> {
        let dir = self.session.log_dir.clone();
        if dir.is_empty() {
            return Ok(Reply::Log { path: String::new(), lines: Vec::new() });
        }
        let Some(reply) = self.deferred_reply.take() else {
            return Err(MoltError::Engine("read log: no reply channel".to_string()));
        };
        tokio::task::spawn_blocking(move || {
            let (path, lines) = crate::log_read::read(
                std::path::Path::new(&dir),
                level,
                lines,
                crate::log_read::SCAN_MAX_BYTES,
            );
            let _ = reply.send(Ok(Reply::Log { path, lines }));
        });
        Ok(Reply::Ack)
    }

    /// [`molt_core::Command::SupportDump`]: the reads are taken here, the
    /// archive is written off the actor and answers through the deferred slot.
    /// A `share` goes back through the actor as an ordinary
    /// [`molt_core::Command::ShareFile`] of that archive, so every gate of a
    /// share applies.
    pub(crate) fn cmd_support_dump(&mut self, days: usize, share: bool) -> Result<Reply, MoltError> {
        use molt_core::Command;
        let log_dir = Some(&self.session.log_dir).filter(|d| !d.is_empty()).map(PathBuf::from);
        let dir = match (&log_dir, self.session.config_path.as_str()) {
            (Some(dir), _) => dir.clone(),
            (None, "") => return Err(MoltError::Engine("support dump: no config file".to_string())),
            (None, config) => molt_config::log_dir(std::path::Path::new(config)),
        };
        let share = match (share, self.cmd_tx.upgrade()) {
            (false, _) => None,
            (true, _) if self.session.active_workspace.is_empty() => Some(Err("no open republic".to_string())),
            (true, None) => Some(Err("the engine is shutting down".to_string())),
            (true, Some(tx)) => Some(Ok(tx)),
        };
        let mut state = Vec::new();
        // handed on, so without what the check withholds
        let caller = std::mem::take(&mut self.caller);
        for (stem, cmd) in [
            ("status", Command::Status),
            ("read_chain", Command::ReadChain),
            ("read_members", Command::ReadMembers),
            ("branch_status", Command::BranchStatus),
        ] {
            state.push((stem, reply_json(self.handle(cmd))));
        }
        state.push(("list_proposals", reply_json(self.every_proposal())));
        let session = self.handle(Command::ReadSession).map(|reply| match reply {
            // a running ritual's phrase is the seat's, never a hand-over's
            Reply::Session(mut view) => {
                view.create.seed.clear();
                view.join.seed.clear();
                // an invite link admits its bearer to another republic
                view.join.invite.clear();
                for seat in &mut view.create.seats {
                    seat.link.clear();
                }
                view.notice.clear();
                Reply::Session(view)
            }
            other => other,
        });
        state.push(("read_session", reply_json(session)));
        self.caller = caller;
        let dump = crate::support_dump::Dump {
            dir,
            log_dir,
            days,
            now: molt_storage::now_secs(),
            member: self.member().to_string(),
            state,
            shared: share.is_some().then(|| self.shared_dump_scope()),
        };
        let Some(reply) = self.deferred_reply.take() else {
            return Err(MoltError::Engine("support dump: no reply channel".to_string()));
        };
        let workspace = self.session.active_workspace.clone();
        tokio::spawn(async move {
            let written = tokio::task::spawn_blocking(move || crate::support_dump::write(&dump))
                .await
                .map_err(std::io::Error::other)
                .and_then(|w| w);
            let written = match written {
                Ok(w) => w,
                Err(e) => {
                    let _ = reply.send(Err(MoltError::Engine(format!("support dump: {e}"))));
                    return;
                }
            };
            let (shared, share_error) = match share {
                None => (None, String::new()),
                Some(Err(why)) => (None, why),
                Some(Ok(tx)) => crate::support_dump::share(&tx, &written.path, workspace).await,
            };
            let _ = reply.send(Ok(Reply::SupportDump {
                path: written.path,
                bytes: written.bytes,
                logs: written.logs,
                shared,
                share_error,
            }));
        });
        Ok(Reply::Ack)
    }

    /// What a dump shared with the open republic may carry.
    fn shared_dump_scope(&mut self) -> crate::support_dump::Shared {
        let mut scope = crate::support_dump::Shared {
            active: self.session.active_workspace.clone(),
            ..Default::default()
        };
        if scope.active.is_empty() {
            return scope;
        }
        scope.since = Some(self.active_since.1.clone());
        if let Ok(Reply::Status(s)) = self.handle(molt_core::Command::Status) {
            scope.members.extend(s.members);
            scope.relays.extend(s.relays);
        }
        if let Ok(Reply::Members { members }) = self.handle(molt_core::Command::ReadMembers) {
            scope.members.extend(members.into_iter().map(|m| m.identity_pk).filter(|k| !k.is_empty()));
        }
        scope
    }

    /// Hand the live MCP keys to the listeners, before the command that
    /// changed them is answered.
    pub(crate) fn publish_mcp_keys(&self) {
        let s = &self.session.settings;
        let mut keys = self.mcp_keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let check = self.check_key();
        if keys.seat != s.mcp_token || keys.read != s.mcp_read_token || keys.check != check || keys.workspace != self.net_scope {
            *keys = crate::McpKeys { seat: s.mcp_token.clone(), read: s.mcp_read_token.clone(), check: check.to_string(), workspace: self.net_scope };
        }
    }

    /// Whether what let the caller of a command in still does.
    pub(crate) fn still_admits(&self, caller: crate::Caller, by: Option<&crate::Admission>) -> bool {
        let Some(by) = by else { return true };
        let s = &self.session.settings;
        let key = match caller {
            crate::Caller::Seat => s.mcp_token.as_str(),
            crate::Caller::Read => s.mcp_read_token.as_str(),
            crate::Caller::Checker if by.workspace != self.net_scope => return false,
            crate::Caller::Checker => self.check_key(),
            crate::Caller::Internal | crate::Caller::Window => return true,
        };
        !key.is_empty() && key == &*by.key
    }

    /// Tell the external listener what it is to serve.
    pub(crate) fn publish_door(&self) {
        let s = &self.session.settings;
        let wanted = s.consulate_rest || s.consulate_mcp;
        let open = wanted && self.active.is_some() && self.consulate_ready() && self.consulate_enabled();
        let door = Door {
            rest: s.consulate_rest,
            mcp: s.consulate_mcp,
            bind: s.consulate_bind.clone(),
            port: s.consulate_port,
            open: open.then_some(self.net_scope),
        };
        self.door.send_if_modified(|now| {
            let moved = *now != door;
            *now = door;
            moved
        });
    }

    /// Stamp the log position at which another republic became the open one.
    pub(crate) fn note_active_workspace(&mut self) {
        if self.active_since.0 != self.session.active_workspace {
            // The actor sees every close, even when two reads straddle a reopen.
            if !self.session.active_workspace.is_empty() {
                self.session.workspace_opening += 1;
            }
            let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
            self.active_since =
                (self.session.active_workspace.clone(), now.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string());
        }
    }

    /// The `list_proposals` read with every page folded into one.
    pub(crate) fn every_proposal(&mut self) -> Result<Reply, MoltError> {
        let (mut all, mut cursor) = (Vec::new(), None);
        loop {
            let page = self.handle(molt_core::Command::ListProposals {
                filter: molt_core::ProposalFilter::All,
                limit: 500,
                cursor,
                with_texts: false,
                surface: None,
            })?;
            let Reply::Proposals { proposals, total, next_cursor } = page else { return Ok(page) };
            all.extend(proposals);
            if next_cursor.is_none() {
                return Ok(Reply::Proposals { proposals: all, total, next_cursor });
            }
            cursor = next_cursor;
        }
    }

    /// A changed anonymity configuration (network / tor mode / SOCKS port)
    /// invalidates the Tor verdict: it described the OLD setting, and a
    /// "circuit" badge must never be read as a statement about a
    /// configuration that was never probed. Shared by save and reload.
    fn invalidate_tor_test_on_anonymity_change(&mut self, new: &SessionSettings) {
        let old = &self.session.settings;
        if old.anonymity == new.anonymity
            && old.tor_mode == new.tor_mode
            && old.tor_port == new.tor_port
        {
            return;
        }
        if self.session.tor_test != molt_core::TorTest::default() {
            // a probe still in flight against the OLD setting must not land
            self.tor_test_gen += 1;
            self.session.tor_test = molt_core::TorTest::default();
        }
    }

    /// List the configured bucket's backup objects (the settings backup
    /// table's refresh, mock_todo story 8). Always driven by the SAVED
    /// settings — the table reflects the configured backup target, not a
    /// draft. The config is validated in-actor (no backup target configured
    /// fails fast with an honest note and an EMPTY orphan table — never
    /// invented rows), then the SigV4-signed ListObjectsV2 under the
    /// `molt/` prefix (`backup_restore_design.md` §6.2) runs **off the
    /// actor** through the resolved dialer — fail-closed like every dial.
    /// The outcome returns as [`molt_core::Command::NetListBackupsResult`].
    pub(crate) fn cmd_net_list_backups(&mut self) -> Result<Reply, MoltError> {
        let target = self.saved_s3_config()
        .map_err(|e| e.to_string())
        .and_then(|config| {
            let dialer = self.dialer_for().map_err(|e| e.to_string())?;
            Ok((config, dialer))
        });
        let (config, dialer) = match target {
            Ok(pair) => pair,
            Err(e) => {
                // honest empty state: an unusable target lists nothing
                self.s3_list_gen += 1; // a stale in-flight result must not resurrect rows
                self.session.s3_list = format!("error: {e}");
                self.session.backup_orphans.clear();
                self.backup_listing = None;
                self.emit_session(SessionScope::Full);
                return Ok(Reply::Ack);
            }
        };
        // "listing" is only shown once the task really runs — a failed
        // upgrade (actor shutting down) must not wedge the state
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return Ok(Reply::Ack);
        };
        self.s3_list_gen += 1;
        let generation = self.s3_list_gen;
        self.session.s3_list = "listing".to_string();
        self.emit_session(SessionScope::Full);
        tokio::spawn(async move {
            let client = molt_net::s3::S3Client::new(config, dialer);
            let (result, objects) = match client
                .list_objects(molt_core::BACKUP_OBJECT_PREFIX)
                .await
            {
                Ok(listed) => (
                    "ok".to_string(),
                    listed
                        .into_iter()
                        .map(|o| molt_core::BackupObject {
                            key: o.key,
                            size: o.size,
                            modified: o.modified,
                        })
                        .collect(),
                ),
                Err(e) => (format!("error: {e}"), Vec::new()),
            };
            crate::send_internal(
                &cmd_tx,
                molt_core::Command::NetListBackupsResult {
                    result,
                    objects,
                    generation: Some(generation),
                },
            )
            .await;
        });
        Ok(Reply::Ack)
    }

    /// Record a bucket-listing outcome into the session (fed back from the
    /// off-actor listing task): classify the objects against the locally
    /// known workspaces — entries with no local counterpart become the REAL
    /// `backup_orphans` (foreign keys survive as unknown entries); on
    /// failure the table shows no bucket rows at all rather than stale or
    /// invented ones. A stale generation (an older request resolving after
    /// a newer one, or after the backup target changed) is dropped.
    pub(crate) fn cmd_net_list_backups_result(
        &mut self,
        result: String,
        objects: Vec<molt_core::BackupObject>,
        generation: Option<u64>,
    ) -> Result<Reply, MoltError> {
        if generation != Some(self.s3_list_gen) {
            return Ok(Reply::Ack);
        }
        if result == "ok" {
            self.backup_listing = Some(objects);
            self.reclassify_backups();
        } else {
            // a failed listing knows nothing about the bucket — no rows,
            // no per-workspace copy counts
            self.backup_listing = None;
            self.session.backup_orphans.clear();
            for ws in &mut self.session.workspaces {
                ws.backup_copies = 0;
            }
        }
        self.session.s3_list = result;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Queue the current session settings for persistence (no-op without a
    /// config store). `notify` puts the outcome into the session notice.
    pub(crate) fn persist_settings(&mut self, notify: bool) {
        if let Some(store) = &self.store {
            store.persist(
                crate::configstore::file_settings(
                    &self.session.settings,
                    &self.session.language,
                    &self.session.theme,
                ),
                notify,
            );
        }
    }

    /// Compare the live settings against the boot snapshot and record which
    /// restart-required keys changed — shared session state, so the GUI can
    /// warn persistently and an MCP agent sees the same list. Keys are the
    /// config-file names. Hot keys (workspace/S3/UI) never appear here;
    /// `mcp.allow` moves off this list once the MCP acceptor rebinds live
    /// (concept-config-bidirection §3.5, C4).
    fn mark_restart_required(&mut self) {
        let boot = &self.boot_settings;
        let live = &self.session.settings;
        let mut keys = Vec::new();
        if live.headless != boot.headless {
            keys.push("node.headless".to_string());
        }
        if live.log_file != boot.log_file {
            keys.push("node.log_file".to_string());
        }
        if live.mcp_port != boot.mcp_port {
            keys.push("mcp.port".to_string());
        }
        if live.mcp_allow != boot.mcp_allow {
            keys.push("mcp.allow".to_string());
        }
        // NOT the tokens: `molt_mcp::serve_tcp_live` reads them live, opens
        // the port on a seat key and closes it when the key is cleared
        if live.anonymity != boot.anonymity {
            keys.push("transport.anonymity.network".to_string());
        }
        if live.tor_mode != boot.tor_mode {
            keys.push("transport.anonymity.tor.mode".to_string());
        }
        if live.tor_port != boot.tor_port {
            keys.push("transport.anonymity.tor.port".to_string());
        }
        if live.clearnet_relays_enabled && !self.clearnet_session {
            keys.push("transport.nostr.clearnet_enabled".to_string());
        }
        self.session.restart_required = keys;
    }

    /// The backup target from the saved settings.
    pub(crate) fn saved_s3_config(&self) -> Result<molt_net::s3::S3Config, molt_net::s3::S3Error> {
        let s = &self.session.settings;
        molt_net::s3::S3Config::from_settings(
            &s.s3_endpoint,
            &s.s3_access_key,
            &s.s3_secret_key,
            &s.s3_bucket,
            &s.s3_plaintext_confirmed,
        )
    }

    /// The workspace root and `id`'s directory under it; a workspace
    /// without one is an error.
    pub(crate) fn require_workspace_dir(
        &self,
        id: &str,
    ) -> Result<(PathBuf, PathBuf), MoltError> {
        let root = self.workspace_root();
        let dir = molt_storage::find_workspace_dir(&root, id).ok_or_else(|| {
            MoltError::Storage(format!(
                "workspace {id} has no directory under {}",
                root.display()
            ))
        })?;
        Ok((root, dir))
    }

    /// The resolved workspace root (`storage.workspace_dir`, `~` expanded).
    pub(crate) fn workspace_root(&self) -> PathBuf {
        molt_storage::expand_tilde(&self.session.settings.workspace_dir)
    }

    /// The config→dialer bridge (T4 §P1): resolve the dialer from the live
    /// anonymity settings. `network=none`→Direct, `network=tor`→SOCKS/arti,
    /// and every misconfiguration (`embedded` without the feature, unknown
    /// mode, `nym`) is a fail-closed [`molt_net::NetError::TorMisconfigured`] —
    /// never a silent clearnet fallback.
    /// The dialer carries this engine's relay gate (`relay_pool.md` §3 rule 3).
    pub(crate) fn dialer_for(&self) -> Result<molt_net::dial::Dialer, molt_net::NetError> {
        let s = &self.session.settings;
        self.sync_relay_gate();
        Ok(molt_net::dial::Dialer::resolve(&s.anonymity, &s.tor_mode, s.tor_port)?
            .with_gate(self.relay_gate.gate()))
    }

    /// Publish the pool's dialable set to the gate. Called on every dialer
    /// handed out and on every consent change, so no path that edits the
    /// pool can leave the gate behind it.
    pub(crate) fn sync_relay_gate(&self) {
        self.relay_gate.set(&molt_core::relay::dialable(
            &self.session.settings.relays,
            self.clearnet_session,
        ));
    }

    /// Adopt this seat's Nostr transport material into the live actor state.
    ///
    /// Called from BOTH paths that bring a workspace up — the reopen
    /// ([`Self::open_stored_workspace`]) and the founding/join seal
    /// (`materialize_workspace`) — because a first session must be able to do
    /// everything a reopened one can; the N4a honesty finding (F1) was the
    /// same shape.
    ///
    /// `kind` is recorded even when the material is absent, so a Nostr
    /// republic whose secret did not load refuses with its own reason instead
    /// of impersonating a legacy queue-shaped one.
    pub(crate) fn adopt_nostr_transport(
        &mut self,
        kind: Option<molt_core::TransportKind>,
        nostr_sk: Option<&[u8]>,
        relays: &[String],
        rotation_seed: Option<&[u8]>,
    ) {
        self.transport_kind = kind;
        // a 32-byte scalar is the shape check; whether it IS the anchored key
        // is decided fail-closed by `RitualNet::new`, which owns that rule
        // the seed is as load-bearing as the secret: without it no h tag can
        // be computed, so a workspace with one and not the other is not
        // usable and must not pretend to be
        let seed = rotation_seed.and_then(|b| <[u8; 32]>::try_from(b).ok());
        self.nostr = match (kind, nostr_sk, seed) {
            (Some(molt_core::TransportKind::Nostr), Some(sk), Some(seed)) if sk.len() == 32 => {
                Some(crate::NostrTransport {
                    sk: zeroize::Zeroizing::new(sk.to_vec()),
                    relays: relays.to_vec(),
                    rotation_seed: seed,
                })
            }
            _ => None,
        };
        // what the GUI keys transport-specific affordances on (§10.7/§6.5)
        self.session.transport =
            if self.nostr.is_some() { "nostr".to_string() } else { String::new() };
    }

    /// The display label for the EFFECTIVE global anonymity network — what
    /// `WorkspaceInfo.net` / `CreateState.net` show. Derived from the same
    /// settings [`Self::dialer_for`] resolves, never from a client-supplied
    /// string (tor_transport_implementation.md §P8). The normalization is
    /// the shared [`molt_core::effective_net_label`].
    pub(crate) fn effective_net_label(&self) -> String {
        molt_core::effective_net_label(&self.session.settings.anonymity).to_string()
    }

    /// Resolve the dialer for a flow about to open network connections,
    /// updating the transport-health pill (T4 §P6): success clears it to `Ok`,
    /// a fail-closed error sets it `Down` with the reason and returns that
    /// reason so the caller aborts the flow (fail-closed). Does **not** emit —
    /// the caller's own `emit_session` carries the new health state.
    pub(crate) fn resolve_dialer(&mut self) -> Result<molt_net::dial::Dialer, String> {
        match self.dialer_for() {
            Ok(dialer) => {
                self.session.net_health = molt_core::NetHealth::Ok;
                Ok(dialer)
            }
            Err(e) => {
                let reason = e.to_string();
                self.session.net_health = molt_core::NetHealth::Down {
                    reason: reason.clone(),
                };
                Err(reason)
            }
        }
    }

    /// A founding or join in flight ends by Cancel only: whatever would
    /// switch the context under it is refused with this reason.
    pub(crate) fn ritual_busy(&self) -> Option<&'static str> {
        if self.session.create.run.running()
            && (self.net_ritual.is_some() || self.founder_mesh_in.is_some())
        {
            Some("a founding is running - cancel it first")
        } else if self.session.join.run.running() {
            Some("a join is running - cancel it first")
        } else {
            None
        }
    }

    pub(crate) fn cmd_open_workspace(&mut self, id: WorkspaceId) -> Result<Reply, MoltError> {
        if !self.session.workspaces.iter().any(|w| w.id == id) {
            return Err(MoltError::UnknownWorkspace(id));
        }
        if let Some(why) = self.ritual_busy() {
            return Err(MoltError::WorkspaceBusy(why.to_string()));
        }
        // an at-rest-encrypted workspace is inactive until decrypted
        if self.session.workspaces.iter().any(|w| w.id == id && w.encrypted) {
            return Err(MoltError::WorkspaceEncrypted(id));
        }
        // entering a workspace is a context switch: any in-flight join is
        // abandoned here too, or its late seal materializes a SECOND republic
        // and re-points active_workspace at it (same root as the founding and
        // recovery holes). This also fires on the restore-finish path, which
        // is intended — a restore is a context switch as well.
        self.invalidate_join();
        self.invalidate_recovery();
        // reopening the already-open workspace is a navigation no-op — a
        // second open would collide with our own flock and report Busy, and a
        // running mesh (real or demo) must not be torn down under it
        if self.active.as_ref().is_some_and(|a| a.id == id) {
            self.session.active_workspace = id;
            self.session.screen = Screen::Main;
            self.session.notice = String::new();
            self.emit_session(SessionScope::Full);
            return Ok(Reply::Ack);
        }
        let (transport_state, close_failed) = if self.persist {
            self.open_stored_workspace(&id)?
        } else {
            self.persist_net_crypto_on_close();
            (molt_core::TransportState::default(), false)
        };
        // delivery guarantee §4.2: resume the receive-side accept windows
        // (open_stored_workspace already reset the workspace-scoped state, so
        // this load survives). An old transport.state reads as empty — every
        // arriving envelope is fresh, exactly the pre-guarantee behavior.
        self.resume_windows(transport_state.accepted.clone());
        self.delivery.own_marks = transport_state.own_marks.clone();
        self.delivery.accepted_dirty = false;
        self.delivery.reset_unsaved = false;
        self.delivery.accepted_saved_at = 0;
        // the transport context changes with the workspace: tear the old mesh
        // down and abandon any still-running founder bootstrap for the workspace
        // we are leaving (its ready would be ws-id-rejected anyway; this reaps
        // the task)
        self.teardown_net();
        self.founder_mesh_in = None;
        self.runtime_transport = None;
        self.session.active_workspace = id;
        // RESUME the real mesh from the clean-close snapshot: re-adopt the queue
        // credentials and load the advanced MLS ratchet. A workspace never
        // cleanly closed (crash, or founded on another node) has no queue
        // creds → no mesh (offline until a recovery/rejoin; only the demo-mesh
        // test seam stands simulated peers up here). Until N4's Nostr
        // transport lands, only the reopen SEAM (a transport on the test's
        // still-running loopback hub) can resume — a production reopen has no
        // transport to rebuild and opens honestly detached below.
        // fail-closed resume: resolve the dialer first. A misconfigured Tor
        // setting sets the health pill Down and skips the real mesh rather
        // than resuming over an unintended clearnet path.
        let dialer = self.resolve_dialer().ok();
        // N4 §7.5: the discriminator is read FIRST — a Nostr workspace is
        // never pushed through the queue-shaped resume (its state carries no
        // queue creds or mesh links by design, not by damage).
        let nostr_kind = transport_state.kind == Some(molt_core::TransportKind::Nostr);
        // N5.2: a Nostr workspace brings up its GROUP runtime here instead —
        // one broadcast channel, no queues, no NetRuntime. Everything it needs
        // came off the sealed transport state via `adopt_nostr_transport`.
        if nostr_kind {
            // R6 at reopen: the chain-ratified pool outranks the persisted
            // transport copy — a pool vote sealed in an earlier session must
            // survive the restart. No runtime is up yet, so this only adopts
            // the list; the build below dials it.
            self.adopt_pool_change();
            if let Some(blob) = transport_state.mls.as_deref() {
                self.group_net = self.build_group_net(blob);
            }
            // gap 1: a Welcome a crash left unsent goes out again
            self.load_owed_welcomes(transport_state.rekey_welcomes.clone());
            // the standing seat inbox rides the same standup: a restored
            // seat elsewhere can announce itself (detached_reattach.md §2.1)
            self.spawn_seat_inbox_if_nostr();
        }
        let resumed = match (&transport_state.mls, &transport_state.smp_queues, &dialer) {
            _ if nostr_kind => None,
            (Some(mls), Some(creds), Some(_dialer)) if !transport_state.mesh.is_empty() => {
                let transport = self.reopen_seam.clone().inspect(|seam| {
                    molt_net::Transport::import_creds(seam, creds);
                });
                transport.and_then(|t| self.build_real_net(t, &transport_state.mesh, mls))
            }
            _ => None,
        };
        let resumed_real = resumed.is_some();
        if let Some(net) = resumed {
            self.net = Some(net);
        } else {
            self.ensure_demo_net();
        }
        self.session.screen = Screen::Main;
        // the surface selection survives the switch, but the NEW workspace
        // may not have that feature enabled — falling back to chat beats a
        // blank main pane with no highlighted nav row (review 2026-08-12)
        if self.require_feature(self.session.surface).is_err() {
            self.session.surface = Surface::Chat;
            self.session.view = Surface::Chat.default_view().to_string();
        }
        // the honest OFFLINE state (2026-07-19 incident): a workspace whose
        // transport.state carries real-mesh evidence (MLS/creds/links) but
        // whose mesh did NOT resume must never look healthy — net_health
        // goes Down with the exact gap, and the persistent "detached"
        // notice is set. A dialer failure keeps its own fail-closed Down
        // reason from resolve_dialer (the workspace is not detached —
        // fixing the setting + reopening resumes).
        let offline = if resumed_real || !self.persist || dialer.is_none() {
            None
        } else if nostr_kind {
            // N5.2: the runtime either came up above or it did not, and the
            // pill says which. NOT "detached" either way — that means broken
            // transport evidence and its GUI copy recommends a recovery
            // rejoin, which would be wrong advice here: local reads/writes
            // work and the outbox log holds traffic.
            self.session.net_health = if self.group_net.is_some() {
                molt_core::NetHealth::Ok
            } else {
                self.group_down()
            };
            None
        } else if transport_state.mls.is_some()
            || transport_state.smp_queues.is_some()
            || !transport_state.mesh.is_empty()
        {
            Some(if transport_state.smp_queues.is_none() {
                "offline: no queue credentials on disk - rejoin via a recovery link"
            } else if transport_state.mls.is_none() {
                "offline: no MLS group snapshot on disk - rejoin via a recovery link"
            } else if transport_state.mesh.is_empty() {
                "offline: no mesh links on disk - rejoin via a recovery link"
            } else {
                "offline: resuming the persisted mesh failed - nothing reaches the peers"
            })
        } else {
            None
        };
        self.session.notice = if let Some(reason) = offline {
            self.session.net_health = molt_core::NetHealth::Down {
                reason: reason.to_string(),
            };
            "detached".to_string()
        } else if self.persist
            && self.chain.head.is_some()
            && transport_state.mls.is_none()
            && transport_state.mesh.is_empty()
            && transport_state.smp_queues.is_none()
        {
            // the honest DETACHED state (backup_restore_design.md §4.4): an
            // imported workspace carries a verified chain but deliberately NO
            // live crypto — no MLS snapshot, no mesh links, no queue creds
            // (never exported, §3.3). Reading works; the mesh does not come
            // up; membership comes back via the recovery ritual, and the
            // notice says exactly that instead of pretending a healthy mesh.
            "detached".to_string()
        } else {
            String::new()
        };
        // B3: a seat never asks for its own restore - the operator rejoins
        // with a link (`recover_start`)
        if self.session.notice == "detached" {
            tracing::warn!(reason = "detached", "seat_locked_out");
        }
        // B2: the stored group is the evicted one - stay quiet, say so
        if self.delivery.evicted {
            tracing::warn!(reopen = true, "seat_evicted");
            self.session.notice = "seat-evicted".to_string();
        } else {
            self.note_seat_restored_at_open();
        }
        // The stored group can already have removed this leaf ahead of the chain.
        if self.persist && !self.seat_stopped() {
            self.wallet_resume_run();
            if !self.chain.disk_wait.branches.is_empty() {
                self.resume_after_chain_write();
            }
            self.resign_standing_approvals();
        }
        // B2: the chat is materialized — load (and, first time, seed) the
        // seat's read cursors
        self.adopt_read_cursors();
        if close_failed {
            self.session.notice = "storage-failed".to_string();
        }
        self.emit_session(SessionScope::Full);
        // work queued up while this node was offline: nudge the wake hook
        // once (no-op without a wake command; debounced like any wake)
        self.maybe_wake_pending("open");
        Ok(Reply::Ack)
    }

    #[cfg(test)]
    pub(crate) fn replay_loaded(
        &mut self,
        snapshot: Option<molt_core::WorkspaceSnapshot>,
        tail: &[molt_core::EventEnvelope],
        chain: &[molt_core::ChainBlock],
    ) {
        self.replay_local(snapshot, tail, chain, &std::collections::BTreeMap::new());
    }

    /// Replay before adoption. The chain fixes the id floor and rules out stale waits.
    pub(crate) fn replay_local(
        &mut self,
        snapshot: Option<molt_core::WorkspaceSnapshot>,
        tail: &[molt_core::EventEnvelope],
        chain: &[molt_core::ChainBlock],
        local: &std::collections::BTreeMap<u64, molt_storage::LocalVote>,
    ) {
        self.recovery.reopened = Some(tokio::time::Instant::now());
        self.chain.replay_held_at.clear();
        if let Some(snap) = snapshot {
            self.restore_dump(snap.state);
            if let Some(head) = snap.chain_height {
                let open: Vec<u64> = self
                    .proposals
                    .iter()
                    .filter(|(_, p)| p.state == molt_core::ProposalState::Proposed)
                    .map(|(id, _)| *id)
                    .collect();
                for id in open {
                    self.note_replay_held(id, head.saturating_add(1));
                }
            }
        }
        if let Some(top) = Self::max_applied_proposal_id(chain) {
            self.next_id = self.next_id.max(top.saturating_add(1));
        }
        self.chain.adoption_pending = !chain.is_empty();
        let tip = chain.last().map_or(0, |b| b.height);
        self.chain.waiting_from_disk.retain(|(s, _)| s.vote.height > tip);
        for env in tail {
            let context = local.get(&env.seq);
            self.apply_local(env, context);
            let Some(molt_storage::LocalVote::Waiting { sig, since, reported_head, after_apply }) = context else { continue };
            let molt_core::WorkspaceEvent::Approved { id, by, height, .. } = &env.body else { continue };
            if *height > tip {
                // Chain adoption clears closed cards before the live limits apply.
                self.chain.waiting_from_disk.push((molt_core::WaitingVote {
                    vote: molt_core::DumpedVote { id: id.0, member: by.clone(), height: *height, sig: sig.clone() },
                    via: env.by.clone(),
                    since: *since,
                    reported_head: *reported_head,
                }, *after_apply));
            }
        }
    }

    /// Validate the workspace before closing the current one. Dropping
    /// the opened handle releases its lock on failure.
    pub(crate) fn open_stored_workspace(&mut self, id: &str) -> Result<(molt_core::TransportState, bool), MoltError> {
        let (_, dir) = self.require_workspace_dir(id)?;
        let (mut opened, mut loaded) =
            molt_storage::open_workspace(&dir).map_err(molt_storage::StorageError::into_molt)?;
        if loaded.unknown_events > 0 {
            return Err(MoltError::Storage(format!(
                "{} event(s) were written by a newer version - update this node to \
                 open the workspace",
                loaded.unknown_events
            )));
        }
        // the loaded history must carry its genesis: a snapshot only exists
        // after Founded was applied (it records the acting member), a bare
        // log must start with the Founded frame
        let has_genesis = match &loaded.snapshot {
            Some(snap) => !snap.state.member.is_empty(),
            None => matches!(
                loaded.tail.first(),
                Some(env) if env.seq == 1 && matches!(env.body, WorkspaceEvent::Founded { .. })
            ),
        };
        if !has_genesis {
            return Err(MoltError::Storage(
                "workspace history has no Founded genesis".to_string(),
            ));
        }

        // the chain is read BEFORE the point of no return (an unreadable one
        // refuses the open with the old workspace intact) and its consumed
        // ids clear the mint counter BEFORE the tail replays — the replay's
        // id gate would otherwise refuse a chain-consumed id the snapshot
        // never saw (review E1 residual)
        let (checkpoint_blob, chain) = opened.read_chain().map_err(|e| {
            MoltError::Engine(format!("this workspace's chain is unreadable - {e}"))
        })?;
        // K6: the folded wiki base, if this holder keeps one. Unreadable is
        // NOT an open refusal - the tree is threshold-signed content any
        // holder can serve again, unlike the chain, which is the trust root
        // itself (§4.9.9); exports carry it for when no holder is left
        let stored_wiki_base = opened.read_wiki_base().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "the stored wiki base is unreadable - refetching");
            None
        });
        // vault S5: the folded vault base, the same posture
        let stored_vault_base = opened.read_vault_base().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "vault_base=unreadable action=refetch");
            None
        });
        // a refused chain would run the seat on counted votes, and the first
        // write would replace the file
        let walk = crate::chain::walk_stored(
            &founded_id(&loaded),
            checkpoint_blob.as_ref(),
            &chain,
            stored_wiki_base.as_deref(),
            stored_vault_base.as_deref(),
        )
        .map_err(|e| MoltError::Engine(format!("this workspace's chain does not verify - {e}")))?;
        let checks = opened.read_ext_checks(molt_core::ext_store::Book::Consulate);
        let fired_waits = opened.read_board_wakes();
        let board_draft = opened.read_board_draft().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "board_draft=unreadable");
            String::new()
        });
        let wiki_draft = opened.read_wiki_draft().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "wiki_draft=unreadable");
            String::new()
        });
        let wallet_records = opened.read_wallet_keys();
        let wallet_scan = opened.read_wallet_scan();
        let consulate_keys = opened.read_ext_keys(molt_core::ext_store::Book::Consulate);
        // B7: the lock's promises, loaded before the transport starts
        let chain_lock = opened.read_chain_lock().map_err(|e| e.to_string());
        // a damaged one opens empty; one that may be whole is not written over
        let branch_state = match opened.read_branch_state() {
            Err(molt_storage::StorageError::Io(e)) => return Err(MoltError::Storage(format!("branch.state: {e}"))),
            read => read.map_err(|e| e.to_string()),
        };
        // A kill between the commit fsync and the state rename leaves exactly one
        // extra frame. Without its Welcome the saved sealed run retries at open.
        if let Some(env) = loaded.tail.last() {
            if let WorkspaceEvent::MlsCommit { commit, .. } = &env.body {
                let owner = loaded.snapshot.as_ref().map(|s| &s.state.member).or_else(|| {
                    loaded.tail.first().and_then(|e| match &e.body {
                        WorkspaceEvent::Founded { member, .. } => Some(member),
                        _ => None,
                    })
                });
                let at = hex::decode(commit).ok().and_then(|c| molt_net::mls::wire_epoch(&c));
                let stored = opened.read_transport_state().mls.and_then(|m| molt_net::MlsMember::restore(&m).ok());
                if owner == Some(&env.by) && at.zip(stored).is_some_and(|(at, m)| at >= m.epoch()) {
                    opened.discard_tail_commit(env.seq).map_err(molt_storage::StorageError::into_molt)?;
                    tracing::warn!(seq = env.seq, "rekey=interrupted");
                    loaded.tail.pop();
                }
            }
        }
        // Only seal the old writer once no failure can leave it active.
        self.persist_net_crypto_on_close();
        let close_failed = self.close_active_storage();
        self.reset_workspace_state();
        let snapshot_height = loaded.snapshot.as_ref().and_then(|s| s.chain_height);
        self.replay_local(loaded.snapshot, &loaded.tail, &chain, &loaded.local_votes);
        self.next_seq = opened.next_seq;
        let prefs = opened.prefs.clone();
        // read the persisted transport state (MLS group + mesh + queue creds)
        // and the persistent commit-block chain NOW, while we still hold
        // `opened` directly — after start_writer only the async load path
        // remains, which the sync open handler can't await
        let transport_state = opened.read_transport_state();
        // L7: a PRESENT-but-unreadable chain refuses the open — read as
        // "no chain" it ran a chain republic chainless on the legacy
        // counted path, and the next governance write overwrote the
        // damaged file (destroying the evidence). Absent stays quiet.
        // heal the crash window between a pruned chain write and its
        // manifest bump: a pruned workspace must never sit at v1
        if checkpoint_blob.is_some() {
            if let Err(e) = opened.bump_pruned_version() {
                tracing::warn!(error = %e, "manifest bump on reopen failed");
            }
        }
        self.active = Some(ActiveStorage {
            id: id.to_string(),
            dir,
            prefs,
            handle: molt_storage::start_writer(opened),
        });
        self.note_writer_seam();
        // before anything reads F: a read before would write over it
        self.load_final_reached(&transport_state);
        // Adopt the verified chain before legacy threshold recovery so it stays out of the way.
        if let Some(walk) = walk {
            self.set_checkpoint_blob(checkpoint_blob);
            self.adopt_walked(chain, walk);
            self.reopen_unsaved_cards(snapshot_height);
            // R12: the tail replayed the collected signatures before this
            // point, so none of them could be checked yet — verify them
            // now, or every restored vote reads `open`
            self.reverify_all_pending();
        }
        let lock_marker = self.active.as_ref().is_some_and(|a| a.prefs.chain_lock);
        self.load_chain_lock(chain_lock, lock_marker);
        let imported = self.active.as_ref().is_some_and(|a| a.prefs.branch_unknown);
        self.load_branch_state(branch_state, imported);
        // …and the tree behind the chain's own commitment. Checked against
        // it here: bytes that do not answer the commitment are deleted, and
        // the holder goes base-pending rather than reading a wrong wiki.
        self.adopt_wiki_base(stored_wiki_base);
        // fired time conditionals survive a restart: each fires once
        self.wake.adopt_saved(fired_waits, self.presence_now());
        self.check_adopt(checks);
        self.consulate_keys_load(consulate_keys);
        self.board_draft = board_draft;
        self.wiki_draft = wiki_draft;
        // re-verified under the chain's own vault context (plan 1.3.16)
        self.adopt_vault_base(stored_vault_base);
        // the wiki indexes are built OFF the actor and EAGERLY: by the time
        // a human searches, the answer is usually already there, and the
        // first search does not pay for parsing the whole base (§4.5/§4.6)
        self.spawn_wiki_index_build();
        // The vault proves its seed against this key; votes resume only once the seat is judged.
        self.identity_sk = transport_state
            .identity_sk
            .as_deref()
            .and_then(|b| <[u8; 32]>::try_from(b).ok())
            .map(|arr| molt_storage::SigningKey::from_bytes(&arr));
        self.note_governance_readiness();
        self.vault_seed = transport_state.vault_seed.as_ref().and_then(crate::vault::seed_array);
        self.vault_rx = crate::vault::receipts::ReceiptRuntime::loaded(transport_state.vault_status.clone());
        if self.is_vault_prepared() && self.vault_seed.is_none() {
            // a restore or a crash left it out: the phrase this device keeps
            // re-derives it, checked against the founding vault_pk
            let root = self.workspace_root();
            let entropy = self
                .active
                .as_ref()
                .and_then(|a| molt_storage::read_sealed_seed(&root, &a.dir, id))
                .and_then(|p| molt_storage::seed_entropy(&p).ok());
            let rederived = entropy.is_some_and(|e| self.vault_seed_from_entropy(&e));
            if !rederived {
                tracing::warn!("vault_seed=missing");
            }
        }
        self.vault_load_grants(&transport_state);
        // …and, beside it, the Nostr transport material this seat needs to
        // speak as itself after a reopen (N4b §8.8 step 5a). Without it a
        // survivor holds its governance key but cannot address a gift wrap,
        // and the recovery mint has nothing to build a RitualNet from.
        self.adopt_nostr_transport(
            transport_state.kind,
            transport_state.nostr_sk.as_deref(),
            &transport_state.relays,
            transport_state.rotation_seed.as_deref(),
        );
        self.delivery.anchor_final.clone_from(&transport_state.anchor_final);
        self.delivery.stop_held_at = transport_state.stop_held_at;
        self.delivery.link_coordinator.clone_from(&transport_state.link_coordinator);
        // a crash may have separated an Approved frame from its Applied frame;
        // re-decide thresholds that were already met (legacy path only)
        self.recover_pending_applies();
        // pull any blocks committed while we were away — a broadcast request the
        // outbox delivers once the resumed mesh connects; any survivor re-serves
        // its chain suffix; a level peer answers with its head report
        self.request_catchup_on_open();
        self.refresh_active_entry();
        // the size is stamped outside refresh_active_entry on purpose: at
        // open the directory is quiescent (nothing queued on the writer yet)
        // so the walk is exact; the org-apply refresh path skips it
        if let Some((id, dir)) = self
            .active
            .as_ref()
            .map(|a| (a.id.clone(), a.dir.clone()))
        {
            self.set_entry_size(&id, &dir);
        }
        // rebuild the logo file from the replayed log if it went missing
        // (crash, restore) — deterministic, the bytes live in the payload
        self.sync_logo_file();
        self.sync_avatar_files();
        // re-adopt MY shares' source paths from prefs, filtered to shares
        // that replayed as mine and still available — this node keeps
        // serving downloads across restarts
        self.adopt_share_paths();
        self.resume_file_jobs(&transport_state);
        self.wallet_load_seat(&transport_state);
        self.wallet_load_records(wallet_records);
        self.wallet_scan_on_open(wallet_scan);
        Ok((transport_state, close_failed))
    }

    /// Load `prefs.shared_files` into the runtime share-path map, dropping
    /// entries whose share no longer exists in the replayed log, is not
    /// ours, or was removed (their serve would be refused anyway).
    fn adopt_share_paths(&mut self) {
        let entries: Vec<(String, String)> = match &self.active {
            Some(active) => active
                .prefs
                .shared_files
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            None => return,
        };
        let me = self.member();
        for (id_hex, path) in entries {
            let Ok(id) = id_hex.parse::<molt_core::MessageId>() else {
                continue;
            };
            // the live message, or the persist block once it left the log
            let Ok((ident, available)) = self.share_identity(&id) else {
                continue;
            };
            if ident.by == me && available {
                self.files.share_paths.insert(id, std::path::PathBuf::from(path));
                if let Some(stamp) = self
                    .active
                    .as_ref()
                    .and_then(|a| a.prefs.shared_file_mtimes.get(&id_hex).copied())
                {
                    self.files.share_stamps.insert(id, stamp);
                }
            }
        }
    }

    /// Mirror the replayed identity into the session's list entry: the
    /// manifest copies feed the undecrypted Open screen, the event stream
    /// is the authority once the workspace is open. Name and agenda are
    /// the EFFECTIVE values (genesis folded with the applied Organization
    /// ops) — an applied `set_name`/`set_charter` shows up everywhere.
    pub(crate) fn refresh_active_entry(&mut self) {
        let Some(replica) = self.replica.clone() else {
            return;
        };
        let eff = self.org_effective();
        let now = self.presence_now();
        // this node's persisted presence memory (`prefs.last_seen`): what it
        // knew about every seat before the process started
        let remembered = self
            .active
            .as_ref()
            .map(|a| a.prefs.last_seen.clone())
            .unwrap_or_default();
        let Some(active) = &self.active else {
            return;
        };
        let Some(ws) = self
            .session
            .workspaces
            .iter_mut()
            .find(|w| w.id == active.id)
        else {
            return;
        };
        ws.name = eff.name;
        ws.detail = WorkspaceInfo::rule_detail(replica.rule_m, replica.roster.len());
        ws.agenda = eff.agenda;
        // members are a projection of the replayed roster — always rebuilt,
        // so a roster grown by MemberJoined never leaves a stale list. The
        // rebuild PRESERVES the real last-seen stamps: the local member is
        // trivially present, everyone else keeps the NEWEST thing this node
        // knows — the live stamp, the presence memory persisted in
        // `prefs.last_seen`, or the founding date, which is a real
        // observation (every seat signed that founding; a recovery that
        // learned no date carries 0, which raises nothing). Only a seat
        // this install has no evidence for at all stays never-seen.
        let prev = std::mem::take(&mut ws.members);
        ws.members = roster_members(&replica.roster, now, |m| {
            if m == replica.member {
                now
            } else {
                let live = prev
                    .iter()
                    .find(|p| p.name == m)
                    .map(|p| p.last_seen)
                    .unwrap_or(molt_core::MemberInfo::NEVER);
                live.max(remembered.get(m).copied().unwrap_or(molt_core::MemberInfo::NEVER))
                    .max(replica.founded_ts)
            }
        });
        // a send-failure pin survives the rebuild until the next sighting
        for m in &mut ws.members {
            if self.delivery.unreachable.contains(&m.name) {
                m.state = 2;
            }
        }
        let seen: Vec<(String, u64)> = ws
            .members
            .iter()
            .filter(|m| m.last_seen != molt_core::MemberInfo::NEVER)
            .map(|m| (m.name.clone(), m.last_seen))
            .collect();
        self.remember_seen(seen);
    }

    /// Write the presence memory back into `prefs.toml` — the only copy
    /// that survives a restart. Local knowledge, never history and never on
    /// the wire; a stamp only ever moves forward, and a no-op change never
    /// touches the file.
    pub(crate) fn remember_seen(&mut self, seen: Vec<(String, u64)>) {
        // never our own seat: it is stamped `now` on every refresh, so
        // remembering it would rewrite the file on every pass and tell a
        // restart nothing it does not already know
        let me = self.member();
        let Some(a) = &mut self.active else {
            return;
        };
        let mut moved = false;
        for (name, ts) in seen {
            if name != me && a.prefs.last_seen.get(&name).copied().unwrap_or(0) < ts {
                a.prefs.last_seen.insert(name, ts);
                moved = true;
            }
        }
        if moved {
            a.handle.set_prefs(a.prefs.clone());
        }
    }

    /// An Organization change was applied: ripple the effective identity
    /// into every mirror that shows it — the session entry (header + Open
    /// list), the plaintext manifest on disk (the undecrypted Open-screen
    /// scan must agree after a restart), the materialized logo file and
    /// the session broadcast.
    pub(crate) fn after_org_applied(&mut self) {
        self.refresh_active_entry();
        if let Some(active) = &self.active {
            let name = self.org_effective().name;
            if !name.is_empty() {
                active.handle.set_display_name(name);
            }
        }
        self.sync_logo_file();
        self.sync_avatar_files();
        // an enabling `set_features`: the cards that waited get checked now
        crate::vault::receipts::on_payload_held(self);
        self.emit_session(SessionScope::Full);
    }

    /// Reconcile the workspace's `logo.<ext>` file with the applied
    /// Organization log: the last applied `set_image`'s embedded bytes are
    /// what the file must hold, an applied `remove_image` (or no image op
    /// at all) means no file. Idempotent — also run at open, so a crashed
    /// or restored workspace rebuilds the logo deterministically from the
    /// log. The write itself happens on the storage writer thread.
    pub(crate) fn sync_logo_file(&self) {
        let Some(active) = &self.active else {
            return;
        };
        // scan the BORROWED entries in reverse for the last image op — decode
        // exactly one payload (not every historical set_image), and only when
        // it is actually the current image
        let mut want: Option<(String, Vec<u8>)> = None;
        for v in self.applied_org_entries().rev() {
            match v.get("op").and_then(serde_json::Value::as_str) {
                Some("remove_image") => break, // the current image was cleared
                Some("set_image") => {
                    let value =
                        v.get("value").and_then(serde_json::Value::as_str).unwrap_or_default();
                    if let Some(bytes) = crate::proposals::image_bytes(v) {
                        want = Some((crate::proposals::logo_ext(value), bytes));
                    }
                    break; // the last image op wins
                }
                _ => {}
            }
        }
        active.handle.set_logo(want);
    }

    /// The per-member twin of [`State::sync_logo_file`]: reconcile every
    /// roster seat's `avatar-<stem>.<ext>` with the applied profile log.
    /// A seat with no applied picture (or a `remove_member_image`) gets
    /// `None`, so a stale file leaves. Idempotent — also run at open, so a
    /// crashed or restored workspace rebuilds every avatar deterministically
    /// from the log. The writes happen on the storage writer thread.
    pub(crate) fn sync_avatar_files(&self) {
        let Some(active) = &self.active else {
            return;
        };
        // scan the BORROWED entries in reverse: the LAST picture op per seat
        // decides, and only that one payload is decoded
        let mut want: std::collections::BTreeMap<&str, Option<(String, Vec<u8>)>> =
            std::collections::BTreeMap::new();
        for v in self.applied_org_entries().rev() {
            let Some(member) = v
                .get("member")
                .and_then(serde_json::Value::as_str)
                .filter(|m| !m.is_empty())
            else {
                continue;
            };
            let op = v.get("op").and_then(serde_json::Value::as_str).unwrap_or_default();
            if !matches!(op, "set_member_image" | "remove_member_image")
                || want.contains_key(member)
            {
                continue;
            }
            let value = v.get("value").and_then(serde_json::Value::as_str).unwrap_or_default();
            let entry = match op {
                "set_member_image" => crate::proposals::image_bytes(v)
                    .map(|bytes| (crate::proposals::logo_ext(value), bytes)),
                _ => None, // the picture was cleared
            };
            want.insert(member, entry);
        }
        // every roster seat is reconciled, including the ones that never had
        // a picture — that is what drops a file the log no longer backs
        for member in self.roster() {
            let avatar = want.remove(member.as_str()).flatten();
            active
                .handle
                .set_avatar(crate::proposals::avatar_stem(&member), avatar);
        }
    }

    /// Flush + closing snapshot + LOCK release for the open workspace (if
    /// any), then drop its in-memory state. No-op on a session-only open.
    /// Stamp the real on-disk size into the list entry for `id` (no-op on
    /// an unknown id). Callers pick the quiescent moments — open and clean
    /// close — where the directory matches what the writer has flushed.
    fn set_entry_size(&mut self, id: &str, dir: &std::path::Path) {
        let size = entry_size_kib(dir);
        if let Some(ws) = self.session.workspaces.iter_mut().find(|w| w.id == id) {
            ws.size_kib = size;
        }
    }

    pub(crate) fn storage_owed(&self) -> bool {
        self.chain.unsaved
            || self.chain.branch.unsaved
            || self.lock_amnesia_due().is_some()
            || self.consulate_keys_owed()
            || self.purse.run.rewrite_owed
    }

    pub(crate) fn retry_local_writes(&mut self) {
        if self.save_local_writes() {
            self.wallet_cosign_review();
        }
    }

    /// Return whether the wallet recovered. A close leaves co-signing to the next open.
    fn save_local_writes(&mut self) -> bool {
        self.lock_amnesia_over();
        self.purse.run.rewrite_owed && self.rewrite_wallet_keys().is_ok()
    }

    /// Carry a failed close through the next workspace's own notices.
    pub(crate) fn close_active_storage(&mut self) -> bool {
        if let Some(stop) = self.genesis_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.genesis_unheard.clear();
        self.dropped_noted.clear();
        self.save_chain_if_owed(true);
        self.save_local_writes();
        self.flush_consulate_keys();
        // WP4a F8: the clean close is the second compaction trigger — the
        // snapshot and the delivery cursors are freshest exactly here. It
        // runs BEFORE the close so its trimmed snapshot is the one the
        // closing write persists.
        self.compact_now(self.drop_seam.compaction_clock(crate::now_secs()), true);
        self.save_final_if_owed();
        self.save_link_coordinator_if_owed();
        self.check_flush();
        if let Some(active) = self.active.take() {
            let snap = self.snapshot_now();
            // close is synchronous (acked by the writer thread), so the
            // flushed log + closing snapshot are on disk — the moment the
            // list entry's size is exact
            let handle = active.handle.clone();
            active.handle.close(Some(snap));
            self.set_entry_size(&active.id, &active.dir);
            let failed = self.storage_owed() || handle.failed();
            if failed {
                self.session.notice = "storage-failed".to_string();
            } else if self.delivery.storage_behind && self.session.notice == "storage-failed" {
                self.session.notice.clear();
            }
            self.reset_workspace_state();
            return failed;
        }
        false
    }

    /// Request one GUI interaction (`gui_over_mcp.md`): announced as an
    /// event the window's live mirror performs — a REQUEST, never a write
    /// into another surface's state. Without a published window there is
    /// nothing that could perform it, and saying so beats a silent ack.
    pub(crate) fn cmd_ui_action(
        &mut self,
        action: molt_core::UiAction,
    ) -> Result<Reply, MoltError> {
        if !molt_core::UI_ACTION_VERBS.contains(&action.verb.as_str()) {
            return Err(MoltError::BadPayload(format!(
                "unknown ui_action verb `{}`",
                action.verb
            )));
        }
        if self.ui_state.is_none() {
            return Err(MoltError::Engine(
                "no window is running - nothing can perform the action".to_string(),
            ));
        }
        self.emit(molt_core::Event::UiActionRequested { action });
        Ok(Reply::Ack)
    }

    pub(crate) fn cmd_close_workspace(&mut self) -> Result<Reply, MoltError> {
        // clean close: persist the running mesh's crypto so a reopen resumes it
        self.persist_net_crypto_on_close();
        self.teardown_net();
        self.close_active_storage();
        self.session.active_workspace = String::new();
        // back on the boot context: no transport there (production runs no
        // fake peers; only the demo-mesh test seam re-arms its loopback mesh)
        self.ensure_demo_net();
        self.session.screen = Screen::Choice;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// The phrase this device holds for `id`: a session-only entry's from
    /// memory, a stored workspace's from its device-sealed seed (absent
    /// once sealed at rest).
    pub(crate) fn seed_of(&self, id: &WorkspaceId) -> Option<String> {
        if let Some(seed) = self.seeds.get(id).filter(|s| !s.is_empty()) {
            return Some(seed.clone());
        }
        if !self.persist {
            return None;
        }
        let root = self.workspace_root();
        let dir = molt_storage::find_workspace_dir(&root, id)?;
        molt_storage::read_sealed_seed(&root, &dir, id).filter(|s| !s.is_empty())
    }

    pub(crate) fn cmd_reveal_seed(&self, id: &WorkspaceId) -> Result<Reply, MoltError> {
        if !self.session.workspaces.iter().any(|w| w.id == *id) {
            return Err(MoltError::UnknownWorkspace(id.clone()));
        }
        match self.seed_of(id) {
            Some(seed) => Ok(Reply::Seed { seed }),
            None => Err(MoltError::Storage(
                "no seed is stored on this device for this workspace".to_string(),
            )),
        }
    }

    /// Seal a workspace at rest under its recovery phrase (S6 — real,
    /// durable): `molt_storage::seal_at_rest` verifies the phrase against
    /// the encrypted genesis FIRST (proof the caller holds the credential),
    /// then removes the device-sealed key material and marks the manifest —
    /// the state is derived from the directory and survives restarts. The
    /// ACTIVE workspace refuses: it would be sealed from under its own open
    /// storage/mesh. Synchronous on the actor by design decision (§7.4):
    /// the phrase has 256-bit entropy, so verification is one HKDF + one
    /// AEAD open — no memory-hard KDF, no I/O worth a task.
    pub(crate) fn cmd_encrypt_workspace(
        &mut self,
        id: WorkspaceId,
        phrase: String,
    ) -> Result<Reply, MoltError> {
        if self.session.active_workspace == id {
            return Err(MoltError::WorkspaceBusy(
                "close the workspace before encrypting it".to_string(),
            ));
        }
        if !self.session.workspaces.iter().any(|w| w.id == id) {
            return Err(MoltError::UnknownWorkspace(id));
        }
        // a backup in flight is reading the very device-sealed key material
        // this command deletes: sealing mid-upload can leave a confirmed but
        // unrestorable blob (and retention would prune the good copies).
        // Refuse until the upload settles — mirrors `cmd_backup_now`.
        if self.backup_inflight.contains(&id) {
            return Err(MoltError::WorkspaceBusy(
                "a backup of this workspace is in flight - encrypt once it \
                 completes"
                    .to_string(),
            ));
        }
        if phrase.trim().is_empty() {
            return Err(MoltError::BadPayload(
                "the recovery phrase is required to encrypt".to_string(),
            ));
        }
        // a storage-less node has no at-rest bytes and nothing to verify a
        // phrase against — claiming to seal would be exactly the fake
        // behavior this command used to be; refuse honestly instead
        if !self.persist {
            return Err(MoltError::Storage(
                "this node runs without workspace storage - nothing on disk to encrypt"
                    .to_string(),
            ));
        }
        let (_, dir) = self.require_workspace_dir(&id)?;
        molt_storage::seal_at_rest(&dir, &phrase)
            .map_err(molt_storage::StorageError::into_molt)?;
        if let Some(ws) = self.session.workspaces.iter_mut().find(|w| w.id == id) {
            ws.encrypted = true;
            // sealed = no key material: the details panel must not keep
            // offering the phrase or the genesis roster from session memory
            ws.has_seed = false;
            ws.members = Vec::new();
            ws.agenda = String::new();
        }
        self.seeds.remove(&id);
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Decrypt an at-rest-sealed workspace: `molt_storage::unseal_at_rest`
    /// REALLY verifies the phrase (BIP-39 checksum, then the genesis
    /// frame's Poly1305 tag under the derived key) — a wrong phrase is a
    /// hard error that changes nothing on disk. On success the key
    /// material is re-sealed under the local device key and the list entry
    /// gets its hidden details (phrase, roster, charter) back.
    pub(crate) fn cmd_decrypt_workspace(
        &mut self,
        id: WorkspaceId,
        phrase: String,
    ) -> Result<Reply, MoltError> {
        if !self.session.workspaces.iter().any(|w| w.id == id) {
            return Err(MoltError::UnknownWorkspace(id));
        }
        // symmetric with encrypt: a backup in flight is mid-read of this
        // dir's key material — decrypting under it would race the re-seal.
        if self.backup_inflight.contains(&id) {
            return Err(MoltError::WorkspaceBusy(
                "a backup of this workspace is in flight - decrypt once it \
                 completes"
                    .to_string(),
            ));
        }
        if phrase.trim().is_empty() {
            return Err(MoltError::BadPayload(
                "a recovery phrase is required to decrypt".to_string(),
            ));
        }
        // mirror of the encrypt honesty rule: nothing on disk, nothing to
        // verify the phrase against — refuse instead of pretending
        if !self.persist {
            return Err(MoltError::Storage(
                "this node runs without workspace storage - nothing on disk to decrypt"
                    .to_string(),
            ));
        }
        let (root, dir) = self.require_workspace_dir(&id)?;
        // S7: a fetched backup stub's "decrypt" IS the verified restore —
        // phrase → workspace key → read_export → hard chain verification →
        // materialize (replace trashes the stub only after the verify). The
        // phrase is sanity-checked here so a typo refuses synchronously.
        if molt_storage::read_manifest(&dir)
            .map(|m| molt_storage::is_restored(&m))
            .unwrap_or(false)
        {
            molt_storage::seed_entropy(&phrase)
                .map_err(|e| MoltError::BadPayload(format!("recovery phrase: {e}")))?;
            let blob = dir.join(molt_storage::RESTORED_BLOB_FILE);
            return self.cmd_restore_start(
                "file".to_string(),
                blob.display().to_string(),
                phrase,
                true,
            );
        }
        molt_storage::unseal_at_rest(&root, &dir, &phrase)
            .map_err(molt_storage::StorageError::into_molt)?;
        // the key material is back — refill the details-panel facts the
        // sealed state hid (same sources the boot scan uses)
        let seed = molt_storage::read_sealed_seed(&root, &dir, &id).unwrap_or_default();
        let mut members = Vec::new();
        let mut agenda = String::new();
        if let Some(genesis) = molt_storage::peek_genesis(&root, &dir, &id) {
            let founded = genesis.ts;
            if let WorkspaceEvent::Founded {
                roster, agenda: a, ..
            } = genesis.body
            {
                // a closed workspace has no LIVE presence, but it has this
                // node's memory of it: the stamps in its prefs, floored at
                // the founding date every seat signed with us
                let remembered = molt_storage::read_prefs(&dir).last_seen;
                members = roster_members(&roster, 0, |m| {
                    remembered.get(m).copied().unwrap_or(0).max(founded)
                });
                agenda = a;
            }
        }
        if let Some(ws) = self.session.workspaces.iter_mut().find(|w| w.id == id) {
            ws.encrypted = false;
            ws.has_seed = !seed.is_empty();
            ws.members = members;
            ws.agenda = agenda;
            // the sealed-at-rest skip status ("sealed — backup skipped") no
            // longer describes anything: this workspace can back up again
            // (mirrors cmd_set_workspace_backup's reset).
            ws.backup_error = String::new();
        }
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Manual workspace export (story 9): synchronous validation, then the
    /// blocking blob build (Argon2 + file I/O) runs OFF the actor via
    /// `spawn_blocking`; the real outcome returns as
    /// [`molt_core::Command::NetExportDone`] / `NetExportFailed` — the
    /// engine never fakes a success. Exporting the OPEN workspace is fine:
    /// log segments are append-only and the state files atomic-rename, so a
    /// concurrent copy is crash-consistent (design §6.1).
    pub(crate) fn cmd_export_workspace(
        &mut self,
        id: WorkspaceId,
        dest: String,
        passphrase: String,
    ) -> Result<Reply, MoltError> {
        let Some(entry) = self.session.workspaces.iter().find(|w| w.id == id) else {
            return Err(MoltError::UnknownWorkspace(id));
        };
        if entry.encrypted {
            return Err(MoltError::WorkspaceEncrypted(id));
        }
        if dest.trim().is_empty() {
            return Err(MoltError::BadPayload(
                "an export needs a target file path".to_string(),
            ));
        }
        // the engine-enforced passphrase policy (design §3.4) — fail fast,
        // before any state changes
        molt_storage::export::check_passphrase_policy(&passphrase)
            .map_err(|e| MoltError::BadPayload(e.to_string()))?;
        if self.session.export.running {
            return Err(MoltError::WorkspaceBusy(
                "an export is already running".to_string(),
            ));
        }
        let (root, dir) = self.require_workspace_dir(&id)?;
        // same rule as the S3 backup: the blob COPIES the directory, so the
        // writer's group-commit has to be forced out first — otherwise a
        // just-sent message can still be in its buffer and silently miss the
        // export. Requested on the actor so no cut lands between the chain
        // and its bases (backup_restore_design.md §3.2a); the fsync is
        // awaited in the blocking task below.
        let pin = self
            .active
            .as_ref()
            .filter(|a| a.id == id)
            .map(|a| a.handle.pin_for_export());
        let dest_path = molt_storage::expand_tilde(&self.host_path(&dest)?);
        let dest_str = dest_path.display().to_string();
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return Err(MoltError::Engine("engine is shutting down".to_string()));
        };
        self.session.export = molt_core::ExportState {
            running: true,
            workspace: id.clone(),
            dest: dest_str.clone(),
            result: String::new(),
            bytes: 0,
            files: 0,
            failed: 0,
            skipped: Vec::new(),
            ..molt_core::ExportState::default()
        };
        self.emit_session(SessionScope::Full);
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                let pin = pin.and_then(crate::backup::await_export_pin);
                export_to_file(&root, &dir, &dest_path, zeroize::Zeroizing::new(passphrase), pin)
            })
            .await;
            let cmd = match res {
                Ok(Ok(outcome)) => molt_core::Command::NetExportDone {
                    id,
                    dest: dest_str,
                    bytes: outcome.bytes,
                    skipped: outcome.skipped,
                },
                Ok(Err(e)) => molt_core::Command::NetExportFailed { id, error: e.to_string() },
                Err(e) => molt_core::Command::NetExportFailed {
                    id,
                    error: format!("export task failed: {e}"),
                },
            };
            crate::send_internal(&cmd_tx, cmd).await;
        });
        Ok(Reply::Ack)
    }

    /// The export task confirmed the blob on disk, fsynced (engine-internal).
    pub(crate) fn cmd_net_export_done(
        &mut self,
        id: WorkspaceId,
        dest: String,
        bytes: u64,
        skipped: Vec<String>,
    ) -> Result<Reply, MoltError> {
        self.session.export = molt_core::ExportState {
            running: false,
            workspace: id,
            dest,
            result: "ok".to_string(),
            bytes,
            files: 0,
            failed: 0,
            skipped,
            ..molt_core::ExportState::default()
        };
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// The export task failed (engine-internal) — the reason is surfaced
    /// verbatim; the stamp of a previous success does not survive (the
    /// state always describes the LAST attempt).
    pub(crate) fn cmd_net_export_failed(
        &mut self,
        id: WorkspaceId,
        error: String,
    ) -> Result<Reply, MoltError> {
        let ex = &mut self.session.export;
        ex.running = false;
        ex.workspace = id;
        ex.result = format!("error: {error}");
        ex.bytes = 0;
        ex.skipped = Vec::new();
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// **Wiki export** (`docs_archive/memory/wiki_export_plan.md`): the Shared-Memory
    /// tree onto disk as plain files, optionally with the proof bundle an
    /// outsider verifies it with. Synchronous validation, then the blocking
    /// write runs OFF the actor (`spawn_blocking`); the real outcome returns
    /// as [`molt_core::Command::NetWikiExportDone`] / `NetWikiExportFailed`.
    ///
    /// Its own session slot ([`molt_core::SessionView::wiki_export`]) — a
    /// workspace export in flight must not have its outcome overwritten, nor
    /// overwrite this one.
    ///
    /// `proof` needs real threshold governance: without a chain there are no
    /// signatures to prove anything with, and a bundle that claimed otherwise
    /// would be a fake proof. The files-only export stays available.
    pub(crate) fn cmd_wiki_export(
        &mut self,
        dest: String,
        proof: bool,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Memory)?;
        let dest = dest.trim();
        if dest.is_empty() {
            return Err(MoltError::WikiExport("a target directory is required"));
        }
        if self.session.wiki_export.running {
            return Err(MoltError::WikiExport("an export is already running"));
        }
        // the wiki IS the open workspace's state: no workspace open, no tree
        let tree = self.wiki_tree()?;
        if tree.is_empty() {
            return Err(MoltError::WikiExport("the wiki is empty"));
        }
        let (schema, schema_error) = crate::wiki_index::ontology::export_fault(
            &crate::wiki_index::ontology::of_tree(&tree),
        )
        .map(|(state, error)| (state.to_string(), error))
        .unwrap_or_default();
        let bundle = if proof {
            if !self.is_chain_governed() {
                return Err(MoltError::WikiExport("proof needs chain governance"));
            }
            Some(
                crate::wiki_export::bundle_from_chain(&self.chain.blocks)
                    .ok_or(MoltError::WikiExport("proof needs the genesis block"))?,
            )
        } else {
            None
        };
        let dest_path = molt_storage::expand_tilde(&self.host_path(dest)?);
        let dest_str = dest_path.display().to_string();
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return Err(MoltError::Engine("engine is shutting down".to_string()));
        };
        self.session.wiki_export = molt_core::ExportState {
            running: true,
            workspace: self.session.active_workspace.clone(),
            dest: dest_str.clone(),
            schema,
            schema_error,
            ..molt_core::ExportState::default()
        };
        self.emit_session(SessionScope::Full);
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                crate::wiki_export::write_wiki_export(&dest_path, &tree, bundle.as_ref())
            })
            .await;
            let cmd = match res {
                Ok(Ok(outcome)) => molt_core::Command::NetWikiExportDone {
                    dest: dest_str,
                    files: outcome.files,
                    bytes: outcome.bytes,
                    skipped: outcome.skipped,
                },
                Ok(Err(e)) => molt_core::Command::NetWikiExportFailed { error: e },
                Err(e) => molt_core::Command::NetWikiExportFailed {
                    error: format!("export task failed: {e}"),
                },
            };
            crate::send_internal(&cmd_tx, cmd).await;
        });
        Ok(Reply::Ack)
    }

    /// The wiki export task wrote the tree (engine-internal).
    pub(crate) fn cmd_net_wiki_export_done(
        &mut self,
        dest: String,
        files: u64,
        bytes: u64,
        skipped: Vec<String>,
    ) -> Result<Reply, MoltError> {
        let ex = &mut self.session.wiki_export;
        ex.skipped = skipped;
        ex.running = false;
        ex.dest = dest;
        ex.result = "ok".to_string();
        ex.files = files;
        ex.bytes = bytes;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// The wiki export task failed (engine-internal) — the reason is surfaced
    /// verbatim; a previous success does not survive it.
    pub(crate) fn cmd_net_wiki_export_failed(&mut self, error: String) -> Result<Reply, MoltError> {
        let ex = &mut self.session.wiki_export;
        ex.running = false;
        ex.result = format!("error: {error}");
        ex.files = 0;
        ex.bytes = 0;
        ex.schema.clear();
        ex.schema_error.clear();
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Export every shared file complete on this node into one directory.
    pub(crate) fn cmd_files_export(&mut self, dest: String) -> Result<Reply, MoltError> {
        let dest = dest.trim();
        if dest.is_empty() {
            return Err(MoltError::FilesExport("a target directory is required"));
        }
        if self.session.files_export.running {
            return Err(MoltError::FilesExport("an export is already running"));
        }
        let mut items = Vec::new();
        for u in self.uploads_shown() {
            let source = match self.local_copy_of(&u) {
                molt_core::LocalCopy::Own { path } | molt_core::LocalCopy::Downloaded { path } => {
                    Some(crate::upload_refs::ByteSource::File(path.into()))
                }
                molt_core::LocalCopy::Mirrored => self.mirrored_byte_source(&u.id),
                _ => None,
            };
            if let Some(source) = source {
                items.push(crate::transfer::ExportItem {
                    name: u.name.clone(),
                    id_hex: u.id.to_string(),
                    checksum: u.checksum.clone(),
                    source,
                });
            }
        }
        if items.is_empty() {
            return Err(MoltError::FilesExport("no file is complete on this node"));
        }
        let dest_path = molt_storage::expand_tilde(&self.host_path(dest)?);
        let dest_str = dest_path.display().to_string();
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return Err(MoltError::Engine("engine is shutting down".to_string()));
        };
        tracing::info!(dest = %dest_str, files = items.len(), "files_export=start");
        self.session.files_export = molt_core::ExportState {
            running: true,
            workspace: self.session.active_workspace.clone(),
            dest: dest_str.clone(),
            ..molt_core::ExportState::default()
        };
        self.emit_session(SessionScope::Full);
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || crate::transfer::export_files(&dest_path, &items)).await;
            let cmd = match res {
                Ok(Ok((files, bytes, failed))) => molt_core::Command::NetFilesExportDone {
                    dest: dest_str,
                    files,
                    bytes,
                    failed,
                },
                Ok(Err(e)) => molt_core::Command::NetFilesExportFailed { error: e },
                Err(e) => molt_core::Command::NetFilesExportFailed { error: format!("export task failed: {e}") },
            };
            crate::send_internal(&cmd_tx, cmd).await;
        });
        Ok(Reply::Ack)
    }

    /// The files export finished (engine-internal).
    pub(crate) fn cmd_net_files_export_done(
        &mut self,
        dest: String,
        files: u64,
        bytes: u64,
        failed: u64,
    ) -> Result<Reply, MoltError> {
        tracing::info!(dest = %dest, files, bytes, failed, "files_export=done");
        let ex = &mut self.session.files_export;
        ex.running = false;
        ex.dest = dest;
        ex.result = "ok".to_string();
        ex.files = files;
        ex.failed = failed;
        ex.bytes = bytes;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// The files export failed as a whole (engine-internal).
    pub(crate) fn cmd_net_files_export_failed(&mut self, error: String) -> Result<Reply, MoltError> {
        tracing::warn!(error = %error, "files_export=failed");
        let ex = &mut self.session.files_export;
        ex.running = false;
        ex.result = format!("error: {error}");
        ex.failed = 0;
        ex.files = 0;
        ex.bytes = 0;
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    pub(crate) fn cmd_set_workspace_backup(
        &mut self,
        id: WorkspaceId,
        enabled: bool,
    ) -> Result<Reply, MoltError> {
        let Some(ws) = self.session.workspaces.iter_mut().find(|w| w.id == id) else {
            return Err(MoltError::UnknownWorkspace(id));
        };
        ws.s3 = enabled;
        // honest stamps: enabling persists the pref and nothing else — the
        // next BackupTick runs a real first upload, and last_backup moves
        // ONLY on NetBackupDone. A stale failure note from the previous
        // toggle state no longer describes anything.
        ws.backup_error = String::new();
        self.prune_backup_checks();
        if self.persist {
            self.persist_backup_pref(&id, enabled);
        }
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Write the auto-backup switch into the workspace's `prefs.toml`. For
    /// the open workspace the engine-held copy is authoritative and the
    /// write goes through the writer task (one writer per directory —
    /// re-reading the file here would race the writer's queued updates);
    /// a closed workspace's file is read, patched and rewritten directly.
    pub(crate) fn persist_backup_pref(&mut self, id: &str, enabled: bool) {
        if let Some(a) = &mut self.active {
            if a.id == id {
                a.prefs.s3_backup = enabled;
                a.handle.set_prefs(a.prefs.clone());
                return;
            }
        }
        let Some(dir) = molt_storage::find_workspace_dir(&self.workspace_root(), id) else {
            // the promise is persistence — a missing directory must not
            // look like success
            tracing::warn!(id, "backup pref not persisted: workspace directory missing");
            self.session.notice = "storage-failed".to_string();
            return;
        };
        let written = molt_storage::load_prefs(&dir).and_then(|mut prefs| {
            prefs.s3_backup = enabled;
            molt_storage::write_prefs(&dir, &prefs)
        });
        if let Err(e) = written {
            tracing::warn!(error = %e, "persisting backup pref failed");
            self.session.notice = "storage-failed".to_string();
        }
    }

    /// Record in the workspace's `prefs.toml` whether its other members
    /// are in-process simulations (a sim-seam founding). The flag is a
    /// truthful legacy label with no production effect — no engine spawns
    /// fake peers and governance never counts for peers; only the
    /// demo-mesh test seam reads it. Same writer-vs-direct discipline as
    /// [`Self::persist_backup_pref`].
    pub(crate) fn persist_simulated_members(&mut self, id: &str, simulated: bool) {
        if let Some(a) = &mut self.active {
            if a.id == id {
                a.prefs.simulated_members = simulated;
                a.handle.set_prefs(a.prefs.clone());
                return;
            }
        }
        let Some(dir) = molt_storage::find_workspace_dir(&self.workspace_root(), id) else {
            tracing::warn!(id, "simulated-members pref not persisted: directory missing");
            return;
        };
        let written = molt_storage::load_prefs(&dir).and_then(|mut prefs| {
            prefs.simulated_members = simulated;
            molt_storage::write_prefs(&dir, &prefs)
        });
        if let Err(e) = written {
            tracing::warn!(error = %e, "persisting simulated-members pref failed");
        }
    }

    pub(crate) fn cmd_delete_workspace(&mut self, id: WorkspaceId) -> Result<Reply, MoltError> {
        if !self.session.workspaces.iter().any(|w| w.id == id) {
            return Err(MoltError::UnknownWorkspace(id));
        }
        // deleting the open workspace closes it first (flush, LOCK release)
        // and immediately stops calling it open — even if the trash move
        // below fails, the session must not claim an open workspace whose
        // actor state is gone
        let mut dir = None;
        if self.active.as_ref().is_some_and(|a| a.id == id) {
            dir = self.active.as_ref().map(|a| a.dir.clone());
            self.close_active_storage();
            self.session.active_workspace = String::new();
        }
        if self.session.active_workspace == id {
            // a session-only workspace being deleted takes its mesh along
            self.teardown_net();
        }
        if self.persist {
            let root = self.workspace_root();
            let dir = dir.or_else(|| molt_storage::find_workspace_dir(&root, &id));
            if let Some(dir) = dir {
                if let Err(e) = molt_storage::trash_workspace(&root, &dir) {
                    // the entry stays listed (the dir still exists); the
                    // close above is already visible
                    self.emit_session(SessionScope::Full);
                    return Err(e.into_molt());
                }
            }
        }
        self.session.workspaces.retain(|w| w.id != id);
        self.seeds.remove(&id);
        // the deleted workspace's bucket copies surface as restorable
        // orphans NOW, from the last listing (field bug 2026-08-24)
        self.reclassify_backups();
        // drop the in-memory last-backup stamp: a later restore that reuses
        // this id must not inherit a stale age from the deleted workspace
        self.backup_last_done.remove(&id);
        if self.session.active_workspace == id {
            self.session.active_workspace = String::new();
        }
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }
}

/// Blocking half of the manual export (runs inside `spawn_blocking`): build
/// the blob into `<name>.part` next to the destination, fsync it, then
/// atomically rename onto `dest` — a crash or failure never leaves a
/// half-written file under the target name. Missing parent directories are
/// created; an existing target file is replaced.
fn export_to_file(
    root: &std::path::Path,
    ws_dir: &std::path::Path,
    dest: &std::path::Path,
    passphrase: zeroize::Zeroizing<String>,
    pin: Option<molt_storage::ExportPin>,
) -> Result<molt_storage::export::ExportOutcome, molt_storage::StorageError> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export.molt.enc".to_string());
    let part = dest.with_file_name(format!("{name}.part"));
    // any failure past this point removes the partial file — a failed
    // export leaves nothing behind under any name
    let write = || -> Result<molt_storage::export::ExportOutcome, molt_storage::StorageError> {
        let file = std::fs::File::create(&part)?;
        let mut out = std::io::BufWriter::new(file);
        let key = molt_storage::export::ExportKey::Passphrase(passphrase);
        let outcome = match pin {
            Some(pin) => molt_storage::export::export_dir_pinned(root, ws_dir, &key, pin, &mut out)?,
            None => molt_storage::export::export_dir(root, ws_dir, &key, &mut out)?,
        };
        use std::io::Write as _;
        out.flush()?;
        let file = out
            .into_inner()
            .map_err(|e| molt_storage::StorageError::Io(e.into_error()))?;
        file.sync_all()?;
        std::fs::rename(&part, dest)?;
        // fsync the containing directory, or a power loss can undo the
        // rename even though the data blocks are on disk (same rule as
        // molt-storage's write_atomic)
        if let Some(parent) = dest.parent() {
            if let Ok(d) = std::fs::File::open(parent) {
                let _ = d.sync_all();
            }
        }
        Ok(outcome)
    };
    let res = write();
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

/// Value validation shared by save and reload: nothing invalid reaches the
/// session or the file. (The MCP schema and the GUI widgets narrow most of
/// this already; the engine is the authority.)
/// Render an operator-supplied setting value for a status line: bounded in
/// length and stripped of control characters. The saved settings are
/// validated to a closed set, but a `NetTestTor` request may carry an
/// unsaved draft straight from an MCP argument — that must not be able to
/// smuggle newlines or terminal escapes into a message the GUI, the MCP
/// answer and the log all render.
/// Whether this process may be dialing through the embedded client. A
/// workspace opened before a save keeps the route it booted on, while
/// every dial resolved after it ([`State::dialer_for`]) takes the saved
/// one - so either can be the running route.
fn embedded_tor_in_use(boot: &SessionSettings, saved: &SessionSettings) -> bool {
    [boot, saved].iter().any(|s| s.anonymity == "tor" && s.tor_mode == "embedded")
}

fn quote_for_display(value: &str) -> String {
    clamp_for_display(value, 32)
}

/// [`quote_for_display`] with an explicit budget — used for whole error
/// lines, which need more room than a single setting value.
fn clamp_for_display(value: &str, max: usize) -> String {
    let mut out: String = value
        .chars()
        .take(max)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect();
    if value.chars().nth(max).is_some() {
        out.push('…');
    }
    out
}

/// One range for every route a font size can arrive on (targeted command,
/// wholesale save, config reload): 9–28 px keeps the layout renderable.
fn validate_fonts(app: u16, nav: u16, editor: u16) -> Result<(), MoltError> {
    for v in [app, nav, editor] {
        if !(9..=28).contains(&v) {
            return Err(MoltError::Settings(format!(
                "font size {v}: out of range 9-28"
            )));
        }
    }
    Ok(())
}

/// The settings that never ride a payload: they do not serialize, so a
/// wholesale save would wipe them (ADR-0007 keeps them write-only —
/// `SetNodePosture` and `PatchSettings` are their doors).
pub(crate) const WRITE_ONLY_SECRETS: [&str; 5] =
    ["mcp_token", "mcp_read_token", "mcp_check_token", "s3_secret_key", "wallet_daemon_login"];

/// Keep the stored secrets in a wholesale settings replacement.
fn keep_stored_secrets(target: &mut SessionSettings, stored: &SessionSettings) {
    target.mcp_token = stored.mcp_token.clone();
    target.mcp_read_token = stored.mcp_read_token.clone();
    target.mcp_check_token = stored.mcp_check_token.clone();
    target.s3_secret_key = stored.s3_secret_key.clone();
    target.wallet_daemon_login = stored.wallet_daemon_login.clone();
}

/// A read as the support dump files it; a refused read files its reason.
fn reply_json(read: Result<Reply, MoltError>) -> Vec<u8> {
    match read {
        Ok(reply) => serde_json::to_vec_pretty(&reply),
        Err(e) => serde_json::to_vec_pretty(&serde_json::json!({ "error": e.to_string() })),
    }
    .unwrap_or_else(|_| b"{}".to_vec())
}

/// See [`State::host_path`]. A RELATIVE path with separators is refused:
/// it would land wherever the daemon happens to have been started, which
/// is an accident of the launch, not a place anybody chose.
fn resolve_host_path(dest: &str, download_dir: &str) -> Result<String, MoltError> {
    let dest = dest.trim();
    if is_bare_name(dest) {
        return Ok(molt_storage::expand_tilde(download_dir)
            .join(dest)
            .to_string_lossy()
            .into_owned());
    }
    if dest.starts_with('/') || dest.starts_with('~') {
        return Ok(dest.to_string());
    }
    Err(MoltError::BadPayload(
        "a destination is a bare name in the download directory or an absolute path".to_string(),
    ))
}

/// One path component and nothing else — the exchange-folder form of a
/// destination.
fn is_bare_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && name.len() <= 255
}

/// D6: a Kanban-era `wake_on` name takes its new name; one the mapping
/// doubled is kept once, a name given twice stays twice (and is refused).
fn rename_wake_reasons(s: &mut SessionSettings) {
    let mut kept: Vec<(&str, &str)> = Vec::new();
    for r in &s.wake_on {
        let new = molt_core::wake::wake_reason_name(r);
        if !kept.iter().any(|(o, n)| *n == new && o != r) {
            kept.push((r, new));
        }
    }
    let renamed = kept.into_iter().map(|(_, n)| n.to_string()).collect();
    s.wake_on = renamed;
}

/// One key for two groups would hand the checker's texts to the other.
fn check_key_is_its_own(check: &str, others: &[String]) -> Result<(), MoltError> {
    if !check.is_empty() && others.iter().any(|k| k == check) {
        return Err(MoltError::Settings("mcp.check_token: same as another key".to_string()));
    }
    Ok(())
}

fn validate_settings(s: &SessionSettings) -> Result<(), MoltError> {
    // "nym" is gone from the vocabulary on purpose: the mixnet was never
    // implemented, the dialer refuses every connection under it, and the
    // config loader now names it rather than quietly re-labelling it. An
    // operator (or agent) must not be able to put a node back into that
    // state through the settings surface either.
    if !matches!(s.anonymity.as_str(), "tor" | "none") {
        return Err(MoltError::Settings(format!(
            "anonymity network must be tor | none, not `{}`",
            s.anonymity
        )));
    }
    if !matches!(s.tor_mode.as_str(), "local" | "embedded" | "whonix") {
        return Err(MoltError::Settings(format!(
            "tor mode must be local | embedded | whonix, not `{}`",
            s.tor_mode
        )));
    }
    if s.mcp_port == 0 {
        return Err(MoltError::Settings("mcp.port must not be 0".to_string()));
    }
    molt_core::consulate::client::door_addr(&s.consulate_bind, s.consulate_port)
        .map_err(|e| MoltError::Settings(e.to_string()))?;
    if (s.consulate_rest || s.consulate_mcp) && s.consulate_port == s.mcp_port {
        return Err(MoltError::Settings("consulate.port: taken by mcp.port".to_string()));
    }
    // the old default is read as "no cap" everywhere - a cap of exactly
    // that value could never be stored
    if s.file_cap_bytes == Some(molt_core::LEGACY_FILE_CAP_BYTES) {
        return Err(MoltError::Settings(
            "file_cap_bytes 4194304 reads as no cap - use another value".to_string(),
        ));
    }
    if s.anonymity == "tor" && s.tor_mode == "local" && s.tor_port == 0 {
        return Err(MoltError::Settings(
            "tor.port must not be 0 when mode = \"local\"".to_string(),
        ));
    }
    if s.workspace_dir.trim().is_empty() {
        return Err(MoltError::Settings(
            "workspace_dir must not be empty".to_string(),
        ));
    }
    validate_wake_command(&s.poke_wake_command)?;
    validate_command("consulate.check_command", &s.consulate_check_command)?;
    validate_wake_settings(s)?;
    validate_fonts(s.font_app, s.font_nav, s.font_editor)?;
    validate_wallet_settings(s)?;
    if !s.s3_plaintext_confirmed.is_empty() && molt_net::s3::S3Endpoint::parse(&s.s3_plaintext_confirmed).is_err() {
        return Err(MoltError::Settings("s3_plaintext_confirmed: not an endpoint".to_string()));
    }
    Ok(())
}

/// `[wallet]`: the daemon URL by the relay host rule, its canonical form
/// stored; a closed network set; a one-line login.
fn validate_wallet_settings(s: &SessionSettings) -> Result<(), MoltError> {
    if !s.wallet_daemon_url.is_empty() {
        let (url, _) = molt_core::relay::daemon_kind(&s.wallet_daemon_url)
            .map_err(|e| MoltError::Settings(format!("wallet_daemon_url: {e}")))?;
        if url != s.wallet_daemon_url {
            return Err(MoltError::Settings(format!("wallet_daemon_url: write {url}")));
        }
    }
    if !molt_core::wallet::WALLET_NETWORKS.contains(&s.wallet_network.as_str()) {
        return Err(MoltError::Settings(
            "wallet_network: mainnet | stagenet | testnet".to_string(),
        ));
    }
    validate_daemon_login(&s.wallet_daemon_login)
}

fn validate_daemon_login(login: &str) -> Result<(), MoltError> {
    if !molt_core::wallet::daemon_login_ok(login) {
        return Err(MoltError::Settings("wallet_daemon_login: one line, max 512".to_string()));
    }
    Ok(())
}

/// The §6.2 wake keys: in range, known reasons, each once.
fn validate_wake_settings(s: &SessionSettings) -> Result<(), MoltError> {
    if s.wake_min_interval_secs > molt_core::WAKE_MIN_INTERVAL_MAX {
        return Err(MoltError::Settings("wake_min_interval_secs: 0..86400".to_string()));
    }
    if s.wake_external_min_interval_secs > molt_core::WAKE_MIN_INTERVAL_MAX {
        return Err(MoltError::Settings("wake_external_min_interval_secs: 0..86400".to_string()));
    }
    if s.wake_external_daily_max > molt_core::WAKE_EXTERNAL_DAILY_MAX {
        return Err(MoltError::Settings("wake_external_daily_max: 0..1440".to_string()));
    }
    if !(1..=molt_core::WAKE_TIMEOUT_MAX).contains(&s.wake_timeout_secs) {
        return Err(MoltError::Settings("wake_timeout_secs: 1..86400".to_string()));
    }
    let reasons = molt_core::wake::WAKE_REASONS;
    for (i, r) in s.wake_on.iter().enumerate() {
        if !reasons.contains(&r.as_str()) {
            return Err(MoltError::Settings(format!("wake_on: unknown reason `{r}`")));
        }
        if s.wake_on[..i].contains(r) {
            return Err(MoltError::Settings(format!("wake_on: `{r}` twice")));
        }
    }
    Ok(())
}

pub(crate) fn validate_wake_command(command: &str) -> Result<(), MoltError> {
    validate_command("wake command", command)
}

/// A command is run through `sh -c`: one line, bounded, no NUL.
pub(crate) fn validate_command(what: &str, command: &str) -> Result<(), MoltError> {
    if command.len() > 4096 {
        return Err(MoltError::Settings(format!("{what}: too long (max 4096)")));
    }
    if command.contains('\n') || command.contains('\0') {
        return Err(MoltError::Settings(format!("{what}: one line, no NUL")));
    }
    Ok(())
}


/// The purse's daemon or network differs between `old` and `new`.
fn daemon_moved(old: &SessionSettings, new: &SessionSettings) -> bool {
    new.wallet_daemon_url != old.wallet_daemon_url
        || new.wallet_daemon_confirmed != old.wallet_daemon_confirmed
        || new.wallet_daemon_login != old.wallet_daemon_login
        || new.wallet_network != old.wallet_network
}

#[cfg(test)]
mod patch_tests {
    #[test]
    fn the_embedded_client_counts_as_in_use_on_the_booted_or_the_saved_route() {
        let route = |anonymity: &str, mode: &str| molt_core::SessionSettings {
            anonymity: anonymity.to_string(),
            tor_mode: mode.to_string(),
            ..molt_core::SessionSettings::default()
        };
        let (embedded, local, off) = (route("tor", "embedded"), route("tor", "local"), route("none", "embedded"));
        assert!(super::embedded_tor_in_use(&embedded, &embedded));
        assert!(super::embedded_tor_in_use(&embedded, &local), "an open workspace still dials on the booted route");
        assert!(super::embedded_tor_in_use(&local, &embedded), "new dials already take the saved route");
        assert!(!super::embedded_tor_in_use(&local, &local));
        assert!(!super::embedded_tor_in_use(&off, &off), "the mode alone is not a route");
    }

    use molt_core::{Command, GroupConfig, Reply, SessionView};

    fn node() -> crate::WalletHandle {
        crate::spawn(GroupConfig::demo(), SessionView::default())
    }

    async fn settings(w: &crate::WalletHandle) -> molt_core::SessionSettings {
        match w.execute(Command::ReadSession).await.expect("read") {
            Reply::Session(s) => s.settings,
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// **A one-shot notice is acknowledgeable.** The session keeps a notice
    /// until something replaces it - which is right for a status line and
    /// wrong for one that OPENS a dialog: a minted recovery link would
    /// re-open its modal on every fresh window, forever. `ClearNotice` is
    /// the operator saying they have seen it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_seen_notice_can_be_acknowledged_away() {
        let w = node();
        w.execute(Command::ConfigNotice {
            notice: "recovery-link:molt://recover/abc".to_string(),
        })
        .await
        .expect("notice");
        let seen = match w.execute(Command::ReadSession).await.expect("read") {
            Reply::Session(s) => s.notice.clone(),
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(seen, "recovery-link:molt://recover/abc");

        w.execute(Command::ClearNotice).await.expect("clear");
        let after = match w.execute(Command::ReadSession).await.expect("read") {
            Reply::Session(s) => s.notice.clone(),
            other => panic!("unexpected: {other:?}"),
        };
        assert!(after.is_empty(), "the acknowledged notice is gone: {after:?}");
    }

    /// `[wiki]` has one door, `patch_settings`: a wholesale save keeps it,
    /// and `read_session` says what is on (`wiki_search.md` §6).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wiki_keys_are_patched_and_a_save_keeps_them() {
        let w = node();
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "wiki_agent_search": true, "wiki_semantic": true, "wiki_model_dir": "/m" }),
        })
        .await
        .expect("patch");
        w.execute(Command::SaveSettings { settings: molt_core::SessionSettings::default() })
            .await
            .expect("save");
        let view = match w.execute(Command::ReadSession).await.expect("read") {
            Reply::Session(s) => s,
            other => panic!("unexpected: {other:?}"),
        };
        let s = &view.settings;
        assert!(s.wiki_agent_search && s.wiki_semantic && s.wiki_model_dir == "/m", "a save reset [wiki]");
        assert!(view.wiki_search.agent_search && view.wiki_search.semantic);
        assert_eq!(view.wiki_search.index_state, "off", "no wiki open");
    }

    /// **A patch changes what it names and NOTHING else.**
    ///
    /// The hazard it exists for: a full-replace payload defaults every
    /// omitted field, and the defaults are not neutral - `anonymity` to
    /// `"none"` (a Tor node onto clearnet) and `mcp_token` to empty
    /// (authentication off). So the interesting assertion here is not that
    /// the named field changed; it is that those two did not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_patch_leaves_every_field_it_does_not_name() {
        let w = node();
        let base = molt_core::SessionSettings {
            anonymity: "tor".to_string(),
            mcp_token: "s3cret".to_string(),
            s3_interval_min: 60,
            ..molt_core::SessionSettings::default()
        };
        // the posture (Tor, the token) enters through its own door; the
        // wholesale save carries the rest
        w.execute(Command::SetNodePosture { posture: molt_core::NodePosture::of(&base) })
            .await
            .expect("posture");
        w.execute(Command::SaveSettings { settings: base })
            .await
            .expect("save");

        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "s3_interval_min": 15 }),
        })
        .await
        .expect("patch");

        let s = settings(&w).await;
        assert_eq!(s.s3_interval_min, 15, "the named field changed");
        assert_eq!(s.anonymity, "tor", "…and Tor stayed on");
        assert_eq!(s.mcp_token, "s3cret", "…and the token stayed in place");
    }

    /// Plan §8 `[wallet]`: the daemon URL follows the relay host rule, a
    /// confirmation belongs to one URL, the login is write-only like the
    /// other secrets, and the network is a closed set.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wallet_daemon_settings_are_validated_and_the_login_is_write_only() {
        let w = node();
        let patch = |v: serde_json::Value| Command::PatchSettings { patch: v };
        w.execute(patch(serde_json::json!({
            "wallet_daemon_url": "https://node.example.org:18089",
            "wallet_daemon_confirmed": true,
            "wallet_daemon_login": "u:p",
        })))
        .await
        .expect("set");
        let net = settings(&w).await.wallet_network;
        let s = settings(&w).await;
        assert_eq!(s.wallet_daemon_url, "https://node.example.org:18089");
        assert!(s.wallet_daemon_confirmed);
        assert_eq!(s.wallet_daemon_login, "u:p");
        assert_eq!(net, "mainnet", "mainnet by default");
        let wire = serde_json::to_value(&s).expect("serializes").to_string();
        assert!(!wire.contains("u:p"), "never read back: {wire}");
        w.execute(patch(serde_json::json!({ "wallet_network": "testnet" }))).await.expect("network");

        w.execute(Command::SaveSettings { settings: molt_core::SessionSettings::default() })
            .await
            .expect("save");
        let kept = settings(&w).await;
        assert_eq!(
            (kept.wallet_daemon_url.as_str(), kept.wallet_daemon_confirmed, kept.wallet_daemon_login.as_str()),
            ("https://node.example.org:18089", true, "u:p"),
            "a wholesale save keeps the daemon"
        );
        assert_eq!(kept.wallet_network, "testnet", "...and the network");

        w.execute(patch(serde_json::json!({ "wallet_daemon_url": "https://other.example.org" })))
            .await
            .expect("move");
        assert!(!settings(&w).await.wallet_daemon_confirmed, "a new daemon starts unconfirmed");

        for bad in [
            serde_json::json!({ "wallet_daemon_url": "ws://node.onion" }),
            serde_json::json!({ "wallet_daemon_url": "https://u:p@node.example.org" }),
            serde_json::json!({ "wallet_network": "foonet" }),
            serde_json::json!({ "wallet_daemon_login": "u:p\nX: y" }),
        ] {
            assert!(w.execute(patch(bad.clone())).await.is_err(), "{bad}");
        }
        let s = settings(&w).await;
        assert_eq!(s.wallet_daemon_url, "https://other.example.org");
        assert_eq!(s.wallet_daemon_login, "u:p", "a refused patch changes nothing");

        // plaintext to the clearnet is a daemon too (2026-10-11), unconfirmed
        // until the same acknowledgement as any non-onion node
        w.execute(patch(serde_json::json!({ "wallet_daemon_url": "http://node.example.org" })))
            .await
            .expect("plaintext clearnet");
        let s = settings(&w).await;
        assert_eq!((s.wallet_daemon_url.as_str(), s.wallet_daemon_confirmed), ("http://node.example.org", false));
        w.execute(patch(serde_json::json!({ "wallet_daemon_confirmed": true }))).await.expect("confirm");
        assert!(settings(&w).await.wallet_daemon_confirmed);
    }

    /// The write-only secrets are not unreachable (ADR-0007): a
    /// patch that names one sets it, a wholesale save - whose payload can
    /// never carry one - keeps every stored value.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_secrets_are_write_only_and_survive_a_wholesale_save() {
        let w = node();
        let base = molt_core::SessionSettings {
            mcp_token: "seat".to_string(),
            mcp_read_token: "readonly".to_string(),
            s3_secret_key: "s3".to_string(),
            ..molt_core::SessionSettings::default()
        };
        w.execute(Command::SetNodePosture { posture: molt_core::NodePosture::of(&base) })
            .await
            .expect("posture");

        // a wholesale save carrying the DEFAULT (empty) must not revoke them
        w.execute(Command::SaveSettings {
            settings: molt_core::SessionSettings::default(),
        })
        .await
        .expect("save");
        let s = settings(&w).await;
        assert_eq!(
            (s.mcp_token.as_str(), s.mcp_read_token.as_str(), s.s3_secret_key.as_str()),
            ("seat", "readonly", "s3"),
            "the three secrets survived the save"
        );

        // …a patch naming one sets it and leaves the others alone
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "mcp_read_token": "mine" }),
        })
        .await
        .expect("issue a read key");
        let s = settings(&w).await;
        assert_eq!(s.mcp_read_token, "mine");
        assert_eq!(s.mcp_token, "seat", "the seat key is untouched");
        assert_eq!(s.s3_secret_key, "s3");

        // …and "" revokes
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "mcp_read_token": "" }),
        })
        .await
        .expect("revoke");
        assert_eq!(settings(&w).await.mcp_read_token, "");
    }

    /// The checker's key is no other key, whichever of them is set last;
    /// one a file made equal admits nobody as the checker.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_checkers_key_is_its_own() {
        let w = node();
        let set = |p: serde_json::Value| w.execute(Command::PatchSettings { patch: p });
        set(serde_json::json!({ "mcp_token": "seat", "mcp_read_token": "read", "mcp_check_token": "check" })).await.expect("three keys");
        assert_eq!(w.mcp_keys().check, "check");
        for (key, same) in [("mcp_check_token", "seat"), ("mcp_check_token", "read"), ("mcp_token", "check"), ("mcp_read_token", "check")] {
            let err = set(serde_json::json!({ key: same })).await.expect_err("one key for two").to_string();
            assert_eq!(err, "settings: mcp.check_token: same as another key");
        }
        let posture = molt_core::NodePosture { mcp_check_token: Some("seat".into()), ..molt_core::NodePosture::of(&settings(&w).await) };
        w.execute(Command::SetNodePosture { posture }).await.expect_err("nor here");
        let keys = w.mcp_keys();
        assert_eq!((keys.seat.as_str(), keys.read.as_str(), keys.check.as_str()), ("seat", "read", "check"));

        let mut file = settings(&w).await.clone();
        file.mcp_check_token = "read".into();
        w.execute(Command::ReloadSettings { settings: file, language: "en".into(), theme: "dark".into() }).await.expect("a file is read");
        assert_eq!(w.mcp_keys().check, "");
        assert_eq!(w.mcp_keys().read, "read");
    }

    /// **The host posture is on the settings surface** (ADR-0007): a patch
    /// reaches Tor, the endpoint, the directories and the wake command,
    /// and a wholesale save carries them too - the audit of 2026-08-26 had
    /// re-merged the stored values, which left a headless node unable to
    /// set its own posture at all.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_patch_and_a_save_reach_the_host_posture() {
        let w = node();
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({
                "anonymity": "none",
                "tor_port": 9051,
                "download_dir": "/srv/exchange",
                "poke_wake_command": "echo woke",
            }),
        })
        .await
        .expect("patch the posture");
        let s = settings(&w).await;
        assert_eq!(s.anonymity, "none");
        assert_eq!(s.tor_port, 9051);
        assert_eq!(s.download_dir, "/srv/exchange");
        assert_eq!(s.poke_wake_command, "echo woke");

        w.execute(Command::SaveSettings {
            settings: molt_core::SessionSettings {
                anonymity: "tor".to_string(),
                headless: true,
                poke_wake_command: "echo again".to_string(),
                ..molt_core::SessionSettings::default()
            },
        })
        .await
        .expect("wholesale save");
        let s = settings(&w).await;
        assert_eq!(s.anonymity, "tor", "the save carried the posture");
        assert!(s.headless);
        assert_eq!(s.poke_wake_command, "echo again");

        // …and the wake command keeps its ONE validation on every door
        for patch in [
            serde_json::json!({ "poke_wake_command": "one
two" }),
            serde_json::json!({ "anonymity": "nym" }),
        ] {
            assert!(
                w.execute(Command::PatchSettings { patch: patch.clone() }).await.is_err(),
                "{patch} was accepted"
            );
        }
    }

    /// §6.2: the wake keys are node posture, set over the patch door and
    /// range-checked there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wake_keys_patch_and_refuse_out_of_range() {
        let w = node();
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({
                "wake_min_interval_secs": 0,
                "wake_on": ["board", "wait_due", "external"],
                "wake_external_min_interval_secs": 60,
                "wake_external_daily_max": 2,
                "wake_timeout_secs": 30,
                "wake_chat_lines": false,
            }),
        })
        .await
        .expect("patch the wake keys");
        let s = settings(&w).await;
        assert_eq!(s.wake_min_interval_secs, 0);
        assert_eq!(s.wake_on, ["board", "wait_due", "external"]);
        assert_eq!((s.wake_external_min_interval_secs, s.wake_external_daily_max), (60, 2));
        assert_eq!((s.wake_timeout_secs, s.wake_chat_lines), (30, false));
        for key in ["wake_min_interval_secs", "wake_on"] {
            assert!(molt_core::NODE_POSTURE_KEYS.contains(&key), "{key}");
        }
        for patch in [
            serde_json::json!({ "wake_min_interval_secs": 86_401 }),
            serde_json::json!({ "wake_external_min_interval_secs": 86_401 }),
            serde_json::json!({ "wake_external_daily_max": 1_441 }),
            serde_json::json!({ "wake_timeout_secs": 0 }),
            serde_json::json!({ "wake_timeout_secs": 86_401 }),
            serde_json::json!({ "wake_on": ["bogus"] }),
            serde_json::json!({ "wake_on": ["kanban", "kanban"] }),
            serde_json::json!({ "wake_on": ["board", "board"] }),
        ] {
            assert!(
                w.execute(Command::PatchSettings { patch: patch.clone() }).await.is_err(),
                "{patch} was accepted"
            );
        }
    }

    /// The door for clients: on this machine, off by default, and a save of
    /// the whole settings leaves it alone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_clients_door_patches_and_stays_local() {
        let w = node();
        let before = settings(&w).await;
        assert!(!before.consulate_rest && !before.consulate_mcp);
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "consulate_rest": true, "consulate_bind": "::1", "consulate_port": 5_000 }),
        })
        .await
        .expect("patch the door");
        w.execute(Command::SaveSettings { settings: before }).await.expect("save");
        let s = settings(&w).await;
        assert_eq!((s.consulate_rest, s.consulate_mcp, s.consulate_bind.as_str(), s.consulate_port), (true, false, "::1", 5_000));
        for patch in [
            serde_json::json!({ "consulate_bind": "0.0.0.0" }),
            serde_json::json!({ "consulate_bind": "::" }),
            serde_json::json!({ "consulate_bind": "localhost" }),
            serde_json::json!({ "consulate_port": 0 }),
            serde_json::json!({ "consulate_port": s.mcp_port }),
        ] {
            assert!(w.execute(Command::PatchSettings { patch: patch.clone() }).await.is_err(), "{patch} was accepted");
        }
        assert!(!w.consulate_door().borrow().rest || w.consulate_door().borrow().open.is_none(), "no republic is open");
    }

    /// D6: a client still naming the Kanban reasons is understood; the
    /// stored list carries the new names.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_kanban_wake_names_patch_as_board_and_wait_due() {
        let w = node();
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "wake_on": ["poked", "kanban", "task_start", "board"] }),
        })
        .await
        .expect("the old names patch");
        assert_eq!(settings(&w).await.wake_on, ["poked", "board", "wait_due"]);
    }

    /// A destination is any ABSOLUTE path the node's user can reach; a
    /// BARE NAME still means the exchange folder, which keeps the agent's
    /// hand-over convenience working (ADR-0007). A relative path with
    /// separators is refused - it would resolve against the daemon's
    /// working directory, an accident of how the node was started.
    #[test]
    fn a_bare_destination_is_the_exchange_folder_a_path_is_itself() {
        let at = |d: &str| super::resolve_host_path(d, "/srv/exchange");
        assert_eq!(at("report.pdf").expect("bare"), "/srv/exchange/report.pdf");
        assert_eq!(
            at("  report.pdf  ").expect("bare"),
            "/srv/exchange/report.pdf",
            "the bare form is trimmed"
        );
        for path in ["/etc/passwd", "/srv/incoming", "~/backups/w.molt.enc"] {
            assert_eq!(at(path).expect("absolute"), path.to_string(), "a path is itself");
        }
        for bad in ["sub/dir", "../up", "./y", ".", "..", ""] {
            let err = at(bad).expect_err("relative");
            assert!(
                matches!(err, molt_core::MoltError::BadPayload(_)),
                "{bad:?} -> {err:?}"
            );
        }
    }

    /// `set_fonts` is the sizes' ONE door (item 11): it validates the
    /// range, and a wholesale save — whose payload carries only defaults —
    /// must not reset what the operator picked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_fonts_validates_and_survives_a_wholesale_save() {
        let w = node();
        w.execute(Command::SetFonts {
            app: 16,
            nav: 12,
            editor: 15,
        })
        .await
        .expect("set");
        let err = w
            .execute(Command::SetFonts {
                app: 8,
                nav: 12,
                editor: 15,
            })
            .await
            .expect_err("below the range");
        assert!(matches!(err, molt_core::MoltError::Settings(_)), "{err:?}");
        w.execute(Command::SaveSettings {
            settings: molt_core::SessionSettings::default(),
        })
        .await
        .expect("save");
        let s = settings(&w).await;
        assert_eq!((s.font_app, s.font_nav, s.font_editor), (16, 12, 15));
    }

    /// `set_discussion_group` keeps a sorted set of expanded kinds,
    /// refuses a kind that is no gated surface, and a wholesale save
    /// keeps it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_discussion_group_toggles_and_survives_a_wholesale_save() {
        let w = node();
        let set = |kind: &str, open: bool| Command::SetDiscussionGroup { kind: kind.to_string(), open };
        w.execute(set("organization", true)).await.expect("open");
        w.execute(set("memory", true)).await.expect("open");
        w.execute(set("memory", true)).await.expect("idempotent");
        assert_eq!(settings(&w).await.discussion_groups_open, ["memory", "organization"]);
        w.execute(set("organization", false)).await.expect("close");
        for bad in ["chat", "bogus"] {
            let err = w.execute(set(bad, true)).await.expect_err("no such kind");
            assert!(matches!(err, molt_core::MoltError::Settings(_)), "{err:?}");
        }
        w.execute(Command::SaveSettings { settings: molt_core::SessionSettings::default() })
            .await
            .expect("save");
        assert_eq!(settings(&w).await.discussion_groups_open, ["memory"]);
    }

    /// A hand edit that switches clearnet off goes dark at once; one that
    /// switches it on is no consent until the next start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reloaded_clearnet_off_stops_dialing_and_on_does_not_grant() {
        let w = node();
        let live = |w: crate::WalletHandle| async move {
            match w.execute(Command::ReadSession).await.expect("read") {
                Reply::Session(s) => s.clearnet_session,
                other => panic!("unexpected: {other:?}"),
            }
        };
        w.execute(Command::RelayClearnetSession { unlock: true }).await.expect("unlock");
        let reload = |on: bool, base: molt_core::SessionSettings| Command::ReloadSettings {
            settings: molt_core::SessionSettings { clearnet_relays_enabled: on, ..base },
            language: String::new(),
            theme: String::new(),
        };
        w.execute(reload(false, settings(&w).await)).await.expect("reload off");
        assert!(!live(w.clone()).await, "a reloaded off must stop clearnet dialing");
        w.execute(reload(true, settings(&w).await)).await.expect("reload on");
        assert!(!live(w.clone()).await, "a reloaded on must not grant clearnet");
        let pending = match w.execute(Command::ReadSession).await.expect("read") {
            Reply::Session(s) => s.restart_required,
            other => panic!("unexpected: {other:?}"),
        };
        assert!(pending.iter().any(|k| k == "transport.nostr.clearnet_enabled"), "{pending:?}");
        w.execute(Command::RelayClearnetSession { unlock: true }).await.expect("unlock");
        let pending = match w.execute(Command::ReadSession).await.expect("read") {
            Reply::Session(s) => s.restart_required,
            other => panic!("unexpected: {other:?}"),
        };
        assert!(pending.is_empty(), "{pending:?}");
    }

    /// A typo must not read as "that setting did not take": an ignored key
    /// is indistinguishable from a value the node refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_patch_naming_nothing_or_naming_junk_is_refused() {
        let w = node();
        for bad in [
            serde_json::json!({}),
            serde_json::json!({ "anonimity": "tor" }),
            serde_json::json!("not an object"),
        ] {
            let err = w
                .execute(Command::PatchSettings { patch: bad.clone() })
                .await
                .expect_err("refused");
            assert!(
                matches!(err, molt_core::MoltError::Settings(_)),
                "{bad:?} -> {err:?}"
            );
        }
        let err = w
            .execute(Command::PatchSettings {
                patch: serde_json::json!({ "clearnet_relays_enabled": true }),
            })
            .await
            .expect_err("the clearnet switch is not a setting patch");
        assert!(format!("{err:?}").contains("relay"), "{err:?}");
    }

    /// FP4 (2026-08-16): `file_cap_bytes = 0` means file sharing is OFF —
    /// no longer the "keep the current cap" sentinel. Absent stays covered
    /// (a patch that does not name the field keeps the value; an absent
    /// config key serde-defaults to 4 MiB), so 0 is free to be a value.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_zero_file_cap_is_sharing_off_not_keep_current() {
        let w = node();
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "file_cap_bytes": 123_456 }),
        })
        .await
        .expect("raise");
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "s3_interval_min": 15 }),
        })
        .await
        .expect("unrelated patch");
        assert_eq!(
            settings(&w).await.file_cap_bytes,
            Some(123_456),
            "a patch not naming the cap keeps it"
        );
        w.execute(Command::PatchSettings {
            patch: serde_json::json!({ "file_cap_bytes": 0 }),
        })
        .await
        .expect("off");
        assert_eq!(
            settings(&w).await.file_cap_bytes,
            Some(0),
            "an explicit 0 lands as 0, not as keep-current"
        );
        let err = w
            .execute(Command::ShareFile {
                path: "/tmp/anything.txt".to_string(),
                channel: molt_core::ChannelRef::Group,
            })
            .await
            .expect_err("sharing is off");
        assert!(err.to_string().contains("off"), "{err}");
    }
}
