// SPDX-License-Identifier: GPL-3.0-or-later

//! `molt-engine`: the wallet core, as a single owning actor.
//!
//! One `tokio` task owns all authoritative state. Operators never touch that
//! state directly; they hold a cloneable [`WalletHandle`] and send typed
//! [`Command`]s, receiving a [`Reply`] back and observing [`Event`]s on a
//! broadcast channel. This is the structure the Plenum/MoltRepublic design
//! prescribes (architecture_idea A3 / backend_plan R8): serializing every
//! mutation through one owner removes a class of races and gives a single,
//! authoritative event order that both frontends mirror.
//!
//! The approval logic is honest on both of its paths: a **chain-governed**
//! republic (every ritual-founded workspace) runs real signed m-of-n
//! threshold governance over the MLS-encrypted mesh ([`chain`]); every
//! other context (the solo boot group, legacy pre-chain workspaces) runs a
//! **single-operator** path where this node records at most its OWN
//! approval — a proposal applies only when that one real vote meets the
//! threshold (honest 1-of-1), and a repeated `Approve` is refused instead
//! of being counted as an invented peer.
//!
//! The implementation is split by concern: [`chat`] (the ungated surface,
//! typed messages, reactions, deletion, the wire appliers and the P6
//! parking buffer), [`net`] (the `molt-net` glue as a module directory:
//! the log-backed outbox feed and the net builders in `mod.rs`, the
//! delivery guarantee, wire ingest, the relay file plane, coordinator-side
//! recovery, presence + net health, and the loopback demo mesh whose peers
//! replaced the old reply simulator), [`proposals`] (the gated
//! propose/approve/apply machine and snapshots), [`session`] (navigation,
//! settings, workspaces) and [`lifecycles`] (the three engine-run mocks:
//! restore / create / join over one `RunCore`). `State` groups its
//! workspace-scoped bookkeeping into sub-structs ([`DeliveryState`],
//! [`PresenceState`], [`FilePlane`], [`ChainProjection`],
//! [`RecoveryState`]); the unit tests live under `tests/`.

// `tests/common` names the crate from outside
#[cfg(test)]
extern crate self as molt_engine;

mod backup;
mod chain;
mod check;
mod compaction;
mod consulate;
mod chat;
mod diplomacy;
mod configstore;
mod events;
mod ext_store;
mod effects;
mod files_state;
mod founding;
mod image_fit;
mod board;
mod lifecycles;
#[doc(hidden)]
pub mod log_read;
pub mod mcp_log;
mod loopback_mesh;
mod net;
mod nostr_ritual;
mod proposals;
mod recovery;
mod ritual_member;
mod relay_msg;
pub use diplomacy::{link_fingerprint, outside_image};
pub use founding::HANDLE_CHARSET_REFUSAL;
pub use relay_msg::known_headlines;
pub use relay_msg::{known_log_shapes, LogShape};
mod session;
mod task_chat;
mod shared_dump;
#[doc(hidden)]
pub mod support_dump;
mod threads;
mod transfer;
mod upload_refs;
mod vault;

/// Shared capability flag for the engine and charter UI.
pub const VAULT_ROTATION_READY: bool = molt_core::chain::VAULT_ROTATION_READY;
mod wake;
mod wallet;
mod wallet_run;
mod wallet_scan;
mod wallet_seat;
mod wiki_export;
mod wiki_index;

/// Build the synthetic four-dimensional model used by the headless GUI tests.
#[cfg(feature = "wiki-test-model")]
#[doc(hidden)]
pub fn write_wiki_test_model(dir: &std::path::Path) {
    wiki_index::semantic::fixture::write(dir);
}
mod wiki_meaning;

/// The wiki's body links — markdown destinations ending in `.md` plus the
/// readable `[[Name]]` / `[[pred::Name]]` form, code masked out. ONE
/// parser, [`link_parts`] included: the GUI's link navigation and its
/// tooltip read the same edges the index does
/// (`docs_archive/memory/knowledge_base_scale.md` §4.5).
pub use wiki_index::graph::{body_link_targets, body_links, link_parts, BodyLink, LinkParts};
/// The wiki's declared schema lives at this root path.
pub use wiki_index::ontology::PATH as ONTOLOGY_PATH;

/// The document header's boundaries, its properties and what counts as a
/// link inside one (§4.4). ONE parser, like [`body_links`]: the infobox
/// the GUI renders and the relations the index reads come from the same
/// rules, so a document cannot look different in the two.
pub use wiki_index::front_matter::{
    first_heading, key_ok as header_key_ok, link_target, properties, split as split_front_matter,
};

/// The header EMITTER, the parser's own inverse (§4.4). ONE of them: the
/// GUI's relation modal and the engine's `wiki_edit` write the same shape,
/// and a header the parser above would not read back is never written.
pub use wiki_index::front_matter::{
    canonical_header, emit_key as emit_header_key, emit_scalar as emit_header_scalar,
    emit_value as emit_header_value, header_body_span, header_lines,
    value_list as header_value_list, with_props, yaml_quote,
};

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

pub use check::Caller;
pub use configstore::ConfigStoreHandle;
pub use consulate::files::{Download, Given, Upload};
#[doc(hidden)]
pub use chain::{block_identities, verify_chain, ChainHead};
#[doc(hidden)]
pub use chain::{FALLBACK_ASK_SECS, SEALER_GRACE_SECS, SILENT_AFTER_SECS};
/// The public wiki-export verifier — the reference implementation an external
/// reviewer runs (`cargo run -p molt-engine --example verify_wiki_export`).
pub use chain::{verify_wiki_export, WikiExportReport};
/// Reading an export directory back: the I/O half of [`verify_wiki_export`].
pub use wiki_export::read_wiki_export;
#[doc(hidden)]
pub use recovery::RecoveryInvite;
#[doc(hidden)]
pub use recovery::RECOVER_CANCELLED_MAYBE_READMITTED;
#[doc(hidden)]
pub use recovery::{run_rejoin, RejoinOutcome};
#[doc(hidden)]
pub use founding::{
    make_restore_consent, make_seat_proof, member_identity, run_ritual_member, verify_seat_proof, FoundingInvite,
    InviteMaterial, Ratifier,
};
pub use net::{CmdSink, FileStateStore, StorageLog};

use molt_core::{
    ChatMessage, Command, Event, GroupConfig, MemberId, MessageId, MoltError, ProposalRecord,
    Reply, SessionScope, SessionView, Surface, WorkspaceId,
};
use molt_core::consulate::client::Door;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};

/// Capacity of the inbound command queue.
const CMD_QUEUE: usize = 128;
/// Capacity of the outbound event broadcast.
const EVENT_QUEUE: usize = 512;
/// Period of the presence-aging ticker (30 s): pill states move at
/// minutes-scale thresholds ([`molt_core::MemberInfo::ONLINE_SECS`] /
/// `STALE_SECS`), so a slow beat is plenty and keeps the actor quiet.
const PRESENCE_TICK_MS: u64 = 30_000;

/// Test seam (measurement): own standing approvals signed again, per
/// card, process-wide, since the first call (which arms the count).
#[cfg(feature = "measure")]
#[doc(hidden)]
pub fn __resign_counts() -> std::collections::BTreeMap<u64, u64> {
    chain::RESIGNS.lock().map(|mut r| r.get_or_insert_with(Default::default).clone()).unwrap_or_default()
}

/// Test seam (measurement): every engine in the process signs without
/// `prev`, as before the binding. A chain sealed so is refused by a build
/// without the seam.
#[cfg(feature = "measure")]
#[doc(hidden)]
pub fn __prev_unbound(on: bool) {
    chain::PREV_UNBOUND.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// Shorten the resumable fetch's wait before it asks for missing pieces
/// (`docs_archive/files/mirroring.md` §3.2; 10 min in production). A test seam for
/// the integration tests, like `__spawn_with_reopen_transport`.
#[doc(hidden)]
pub fn __set_piece_want_after(d: std::time::Duration) {
    transfer::set_piece_want_after(d);
}

/// Test seam: every write of a verdict takes this long.
#[doc(hidden)]
pub fn __slow_verdicts(ms: u64) {
    molt_storage::ext_files::__slow_checks(ms);
}

/// Test seam: how often a parked download asks again (default 10 min).
#[doc(hidden)]
pub fn __set_want_repeat(d: std::time::Duration) {
    net::files::set_want_repeat(d);
}

/// The delivery-guarantee beat (`Command::NetDeliveryTick`): due-ACK flush +
/// debounced persists. 1 s keeps the real ack latency at debounce+1s ≈ 4 s,
/// safely inside the sender's 30 s resend timer.
const DELIVERY_TICK_MS: u64 = 1_000;

/// The honest refusal for a recovery link carrying no v2 transport handover.
///
/// Recovery runs over relays since N4b step 6e; a legacy link names an SMP
/// server this build no longer speaks to, so there is nothing to dial.
/// Surfaced through recovery's EXISTING failure path (the recovery notice) —
/// never a fake success.
pub(crate) const LEGACY_RECOVERY_LINK: &str =
    "this recovery link is the old queue shape - ask the coordinator for a new one";

/// A command paired with the channel its reply must go back on.
pub(crate) struct Envelope {
    pub(crate) cmd: Command,
    pub(crate) reply: oneshot::Sender<Result<Reply, MoltError>>,
    pub(crate) caller: Caller,
    pub(crate) by: Option<Admission>,
    /// The only workspace it may run in.
    pub(crate) workspace: Option<WorkspaceId>,
    /// The only open storage it may write to. Not `workspace`: a sealed
    /// founding or join runs its group before it is the session's workspace.
    pub(crate) storage: Option<WorkspaceId>,
    pub(crate) beside: Option<consulate::files::Slot>,
}

/// The key a client showed, and the workspace open then: asked again when its
/// command runs.
#[derive(Clone)]
pub struct Admission {
    pub(crate) key: std::sync::Arc<str>,
    pub(crate) workspace: u64,
}

impl Admission {
    /// `workspace`: [`McpKeys::workspace`] when `key` was shown.
    pub fn new(key: &str, workspace: u64) -> Self {
        Self { key: key.into(), workspace }
    }
}

/// The refusal of a command whose key no longer admits it.
pub const KEY_REVOKED: &str = "unauthorized: key revoked";

impl Envelope {
    /// One of the engine's own.
    pub(crate) fn internal(cmd: Command, reply: oneshot::Sender<Result<Reply, MoltError>>) -> Self {
        Self { cmd, reply, caller: Caller::Internal, by: None, workspace: None, storage: None, beside: None }
    }

    /// The rest of a command that went off the actor, for the workspace it was
    /// given in.
    pub(crate) fn internal_in(workspace: WorkspaceId, cmd: Command, reply: oneshot::Sender<Result<Reply, MoltError>>) -> Self {
        Self { workspace: Some(workspace), ..Self::internal(cmd, reply) }
    }
}

/// Send one engine-internal command back to the actor; nobody reads the
/// reply.
pub(crate) async fn send_internal(cmd_tx: &mpsc::Sender<Envelope>, cmd: Command) {
    let (reply, _rx) = oneshot::channel();
    let _ = cmd_tx.send(Envelope::internal(cmd, reply)).await;
}

/// [`send_internal`] without waiting: a full queue drops the command.
pub(crate) fn try_send_internal(cmd_tx: &mpsc::Sender<Envelope>, cmd: Command) {
    let (reply, _rx) = oneshot::channel();
    let _ = cmd_tx.try_send(Envelope::internal(cmd, reply));
}

/// A cheap, cloneable handle to the running engine. This is the single object
/// every frontend talks to; cloning it and driving it from two places (GUI and
/// MCP) is exactly how the two operators stay co-equal.
#[derive(Clone)]
pub struct WalletHandle {
    /// FIFO admission through the actual enqueue, even if a bounded
    /// channel permit wakes a sender on a different worker.
    enqueue: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// Who gives the commands; [`WalletHandle::for_caller`].
    caller: Caller,
    by: Option<Admission>,
    workspace: Option<WorkspaceId>,
    cmd_tx: mpsc::Sender<Envelope>,
    ev_tx: broadcast::Sender<Event>,
    vault_seams: std::sync::Arc<net::vault_payload::VaultSeams>,
    wallet_seams: std::sync::Arc<wallet_run::WalletSeams>,
    seat_active: std::sync::Arc<std::sync::atomic::AtomicU64>,
    backup_skew: std::sync::Arc<std::sync::atomic::AtomicU64>,
    drop_seam: std::sync::Arc<net::DropSeam>,
    seal_first: std::sync::Arc<std::sync::atomic::AtomicBool>,
    minority_seam: std::sync::Arc<std::sync::atomic::AtomicBool>,
    lock_seams: std::sync::Arc<chain::LockSeams>,
    farewells: Farewells,
    mcp_log: SharedMcpLog,
    mcp_keys: SharedMcpKeys,
    mcp_ports: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    door: tokio::sync::watch::Sender<Door>,
}

/// The MCP keys as the last command left them: a listener checks a
/// credential without asking the actor.
pub(crate) type SharedMcpKeys = std::sync::Arc<std::sync::Mutex<McpKeys>>;

/// [`WalletHandle::mcp_port_open`].
pub struct McpPort(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for McpPort {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The keys an MCP endpoint admits; an empty one admits nobody.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct McpKeys {
    /// The seat key.
    pub seat: String,
    /// The read-only key.
    pub read: String,
    /// The checker's key.
    pub check: String,
    /// Moves with the open workspace; the checker's key counts for one.
    pub workspace: u64,
}



/// The MCP log, shared by the handle (which records) and the actor (which
/// answers [`Command::ReadMcpLog`]).
pub(crate) type SharedMcpLog = std::sync::Arc<std::sync::Mutex<mcp_log::McpLog>>;

/// The last sends of a ritual that is ending (the abort to the members, a
/// member's decline): a quitting process waits for them
/// ([`WalletHandle::drain_farewells`]).
pub(crate) type Farewells = std::sync::Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>;

impl WalletHandle {
    /// Wait until the farewells of every ended ritual are published, at
    /// most `cap` - call before the process exits.
    pub async fn drain_farewells(&self, cap: std::time::Duration) {
        let tasks: Vec<_> = match self.farewells.lock() {
            Ok(mut f) => f.drain(..).collect(),
            Err(_) => return,
        };
        let all = async {
            for t in tasks {
                let _ = t.await;
            }
        };
        let _ = tokio::time::timeout(cap, all).await;
    }

    /// Append one MCP call, already redacted by the MCP layer, to the MCP
    /// log. A handle method, never a [`Command`]: no client can forge a line.
    pub fn record_mcp(&self, entry: molt_core::McpLogEntry) {
        if let Ok(mut log) = self.mcp_log.lock() {
            log.record(entry);
        }
    }

    /// An MCP endpoint listens for as long as the returned value lives: the
    /// checker reads its texts there.
    pub fn mcp_port_open(&self) -> McpPort {
        self.mcp_ports.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        McpPort(self.mcp_ports.clone())
    }

    /// The live MCP keys. No [`Command`]: checking a
    /// credential must not cost the engine a turn.
    pub fn mcp_keys(&self) -> McpKeys {
        self.mcp_keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// What the external listener is to serve, as the last command left it.
    /// Closed with the engine's handles.
    pub fn consulate_door(&self) -> tokio::sync::watch::Receiver<Door> {
        self.door.subscribe()
    }

    /// This handle, its commands given by `caller`.
    #[must_use]
    pub fn for_caller(&self, caller: Caller) -> Self {
        Self { caller, ..self.clone() }
    }

    /// This handle, each command refused once `by` no longer holds.
    #[must_use]
    pub fn admitted_by(&self, by: Admission) -> Self {
        Self { by: Some(by), ..self.clone() }
    }

    /// This handle, each command refused with [`MoltError::OtherWorkspace`]
    /// unless `id` is [`SessionView::active_workspace`] when it runs; an empty
    /// one: unless none is open.
    #[must_use]
    pub fn for_workspace(&self, id: impl Into<WorkspaceId>) -> Self {
        Self { workspace: Some(id.into()), ..self.clone() }
    }

    /// Execute one command and await its reply.
    pub async fn execute(&self, cmd: Command) -> Result<Reply, MoltError> {
        self.send(cmd, None).await
    }

    pub(crate) async fn send(&self, cmd: Command, beside: Option<consulate::files::Slot>) -> Result<Reply, MoltError> {
        let (reply, rx) = oneshot::channel();
        let turn = self.enqueue.lock().await;
        self.cmd_tx
            .send(Envelope { cmd, reply, caller: self.caller, by: self.by.clone(), workspace: self.workspace.clone(), storage: None, beside })
            .await
            .map_err(|_| MoltError::Engine("engine stopped".into()))?;
        drop(turn);
        rx.await
            .map_err(|_| MoltError::Engine("no reply from engine".into()))?
    }

    /// Subscribe to the authoritative event stream (the GUI live-mirror and any
    /// MCP event consumer read from here).
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.ev_tx.subscribe()
    }

    /// Test seam (vault plan S3a): while set, this node's payload tick
    /// fetches nothing - an approver that does not hold the payload yet.
    #[doc(hidden)]
    pub fn __vault_hold_payload_fetch(&self, hold: bool) {
        self.vault_seams.hold_fetch.store(hold, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (vault plan S3a): name a payload this node must hold, as a
    /// deposit would - with `bytes`, this node holds and publishes it (the
    /// depositor). Applied on the next payload tick.
    #[doc(hidden)]
    pub fn __vault_name_payload(&self, secret_id: &str, hash: &str, size: u64, bytes: Option<Vec<u8>>) {
        self.vault_seams.name(secret_id, hash, size, bytes);
    }

    /// Test seam (vault plan S3b): while set, this node skips the vault
    /// ingest and approve checks - a seat running modified code.
    #[doc(hidden)]
    pub fn __vault_skip_checks(&self, skip: bool) {
        self.vault_seams.skip_checks.store(skip, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (vault plan S3b): seal `text` as a deposit of `depositor`,
    /// signed with this seat's key - a forged record. Runs on the next
    /// payload tick.
    #[doc(hidden)]
    pub fn __vault_seal_as(&self, depositor: &str, name: &str, kind: &str, text: &str) {
        self.vault_seams.forge(depositor, name, kind, text);
    }

    /// Test seam (vault plan S3c): seal `text` with a share off the
    /// polynomial for `holder`, and reveal that share on a complaint - a
    /// dishonest dealer. Runs on the next payload tick.
    #[doc(hidden)]
    pub fn __vault_seal_with_bad_share(&self, name: &str, kind: &str, text: &str, holder: &str) {
        self.vault_seams.lab.stage_bad_share(name, kind, text, holder);
    }

    /// Test seam (vault plan S3c): this depositor's reveals carry a wrong share.
    #[doc(hidden)]
    pub fn __vault_lie_on_reveal(&self, lie: bool) {
        self.vault_seams.lab.lie_on_reveal.store(lie, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (wallet plan §10): purse run deadlines of `secs` (the
    /// fallback step is a quarter of it); 0 restores the defaults.
    #[doc(hidden)]
    pub fn __wallet_deadline(&self, secs: u64) {
        self.wallet_seams.deadline.store(secs, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (wallet plan §7.9): the scanner polls (and retries) every
    /// `every`; zero restores the defaults.
    #[doc(hidden)]
    pub fn __wallet_scan_poll(&self, every: std::time::Duration) {
        let ms = u64::try_from(every.as_millis()).unwrap_or(u64::MAX);
        self.wallet_seams.scan_poll_ms.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (wallet plan §10.38): while set, this seat persists its
    /// keys record but sends no attestation.
    #[doc(hidden)]
    pub fn __wallet_withhold_attestation(&self, withhold: bool) {
        self.wallet_seams.withhold.store(withhold, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (wallet plan §10.38a): start a run with `nonce` on the
    /// next beat, whatever runs.
    #[doc(hidden)]
    pub fn __wallet_start_with(&self, nonce: [u8; 32]) {
        if let Ok(mut s) = self.wallet_seams.start.lock() {
            *s = Some(nonce);
        }
    }

    /// Test seam (wallet plan §10.38a): the current run's nonce.
    #[doc(hidden)]
    pub fn __wallet_run(&self) -> Option<[u8; 32]> {
        self.wallet_seams.current.lock().ok().and_then(|c| *c)
    }

    /// Test seam (B3): a seat heard within `secs` counts as still active
    /// for the restore gates (production: 120 s). A test that drops a
    /// node and restores it at once sets 0. Inert until a test arms it;
    /// no `Command` reaches it, so MCP and GUI cannot.
    #[doc(hidden)]
    pub fn __seat_active_secs(&self, secs: u64) {
        self.seat_active.store(secs, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: the backup ticker's clock runs `secs` further ahead, so
    /// a test passes intervals without waiting. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __backup_clock_ahead(&self, secs: u64) {
        self.backup_skew.fetch_add(secs, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (B4): this coordinator ignores `anchor_first` and seals
    /// first, as a build before B4 does. Inert until a test arms it; no
    /// `Command` reaches it, so MCP and GUI cannot.
    #[doc(hidden)]
    pub fn __seal_first(&self, on: bool) {
        self.seal_first.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: this node founds and ratifies a threshold that is no
    /// majority, as a build before the majority rule did - the fixture
    /// for republics founded then.
    #[doc(hidden)]
    pub fn __allow_minority_threshold(&self, on: bool) {
        self.minority_seam.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (vault plan S3c): this holder's receipts report a
    /// complaint whatever its check says (the `vault-lab` switch).
    #[doc(hidden)]
    pub fn __vault_complain(&self, complain: bool) {
        self.vault_seams.lab.complain.store(complain, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: drop every `n`-th inbound peer envelope before it is
    /// accepted, as a lossy relay would (the sender's resend re-earns it);
    /// 0 stops dropping. Inert until a test arms it; no `Command` reaches
    /// it, so MCP and GUI cannot.
    #[doc(hidden)]
    pub fn __drop_inbound_every(&self, n: u64) {
        self.drop_seam.every.store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: every inbound frame reaches this engine `ms` late (0 =
    /// at once), as a seat that lags. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __delay_inbound_ms(&self, ms: u64) {
        self.drop_seam.delay_ms.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: lose the next inbound wire chat carrying `body` once, as
    /// a relay that never delivers it would. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __drop_inbound_chat(&self, body: &str) {
        self.drop_seam.arm_chat(body);
    }

    /// Test seam: this node's restore settle in seconds (`None` = the
    /// constant). No `Command` reaches it.
    #[doc(hidden)]
    pub fn __restore_settle_secs(&self, secs: Option<u64>) {
        let v = secs.map_or(0, |s| s.saturating_add(1));
        self.drop_seam.restore_settle.store(v, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: a merged re-key commit forgets no window, as an older
    /// build that lost the reset to a kill before the window save. No
    /// `Command` reaches it.
    #[doc(hidden)]
    pub fn __skip_rekey_reset(&self, skip: bool) {
        self.drop_seam.skip_rekey_reset.store(skip, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: compaction (the daily beat and the close) runs `secs`
    /// further ahead, so chat ages past a window without waiting. No
    /// `Command` reaches it.
    #[doc(hidden)]
    pub fn __compaction_clock_ahead(&self, secs: u64) {
        self.drop_seam.compaction_ahead.fetch_add(secs, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: the open probe runs on this seat although the release
    /// switch is off. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __force_open_probe(&self, on: bool) {
        self.drop_seam.force_probe.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: the next `n` listing asks of this seat are lost on the
    /// way. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __drop_listing_asks(&self, n: u64) {
        self.drop_seam.drop_list_asks.store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam for the old in-memory hold and mixed replay simulations.
    #[doc(hidden)]
    pub fn __early_range_limit(&self, limit: Option<usize>) {
        self.drop_seam.set_early_limit(limit);
    }

    /// Test seam: this seat asks no sender for gaps or listings and settles
    /// no gap, as during a long relay replay. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __hold_gap_wants(&self, on: bool) {
        self.drop_seam.hold_wants.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: the live ratchet persist debounce in seconds (`None` = the
    /// constant). No `Command` reaches it.
    #[doc(hidden)]
    pub fn __ratchet_debounce_secs(&self, secs: Option<u64>) {
        let v = secs.map_or(0, |s| s.saturating_add(1));
        self.drop_seam.mls_debounce.store(v, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: the next re-key this coordinator makes is logged and
    /// persisted but never published (its group runtime stops first). Needs
    /// a multi-thread runtime. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __park_rekey_publish(&self, on: bool) {
        self.drop_seam.park_rekey.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: a re-key delivery to anchor `to` waits before its first
    /// publish while held (process-wide). No `Command` reaches it.
    #[doc(hidden)]
    pub fn __hold_rekey_delivery(to: &str, hold: bool) {
        crate::nostr_ritual::hold_rekey_delivery(to, hold);
    }

    /// Test seam: the periodic head beacon is not sent while held. No
    /// `Command` reaches it.
    #[doc(hidden)]
    pub fn __hold_beacon(&self, on: bool) {
        self.drop_seam.hold_beacon.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: the head beacon (a `ChainRequest`) goes out on the next
    /// beat. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __beacon_now(&self) {
        self.drop_seam.beacon_now.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: `block` reaches this node as `from`'s on the next beat,
    /// partition or not. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __receive_block(&self, from: &str, block: molt_core::ChainBlock) {
        if let Ok(mut blocks) = self.drop_seam.blocks.lock() {
            blocks.push((from.to_string(), block));
        }
    }

    /// Test seam: every window save is refused, as by a full writer queue.
    /// No `Command` reaches it.
    #[doc(hidden)]
    pub fn __refuse_window_saves(&self, refuse: bool) {
        self.drop_seam.refuse_saves.store(refuse, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: on the next delivery beat, forget `member`'s accept marks
    /// above `seq` and ack at once, as after a hard stop that saved the
    /// window less recently than the ack went out. No `Command` reaches it.
    #[doc(hidden)]
    pub fn __regress_window(&self, member: &str, seq: u64) {
        if let Ok(mut r) = self.drop_seam.regress.lock() {
            *r = Some((member.to_string(), seq));
        }
    }

    /// Test seam: how many inbound envelopes the drop seam swallowed. A
    /// read only; no `Command` reaches it.
    #[doc(hidden)]
    pub fn __dropped_inbound(&self) -> u64 {
        self.drop_seam.dropped.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Test seam: the open workspace's storage writer waits before its
    /// next message (`true`) or goes on (`false`).
    #[doc(hidden)]
    pub fn __storage_stall(&self, on: bool) {
        if let Some(seam) = self.drop_seam.writer.lock().ok().and_then(|w| w.clone()) {
            seam.stall.store(on, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Test seam: the open workspace's storage writer dies as in a SIGKILL;
    /// whatever it still holds queued never reaches the disk.
    #[doc(hidden)]
    pub fn __storage_kill(&self) {
        if let Some(seam) = self.drop_seam.writer.lock().ok().and_then(|w| w.clone()) {
            seam.killed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Test seam: how many open-governance envelopes this node re-served
    /// (gap 26). A read only; no `Command` reaches it.
    #[doc(hidden)]
    pub fn __governance_served(&self) -> u64 {
        self.drop_seam.governance_served.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Test seam: a partition - every inbound envelope, vault and wallet
    /// frame of `peers` is lost on this node until the next call (empty heals it).
    #[doc(hidden)]
    pub fn __cut_off(&self, peers: &[&str]) {
        if let Ok(mut cut) = self.drop_seam.cut.lock() {
            *cut = peers.iter().map(|p| (*p).to_string()).collect();
        }
    }

    /// Test seam: the branch choice armed in this PROCESS although the
    /// build ships it dark (`true`), or the build default (`false`).
    #[doc(hidden)]
    pub fn __branch_choice_available(&self, on: bool) {
        crate::chain::branch::BRANCH_CHOICE_ARMED.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (G): the chain lock on for this engine although the build
    /// ships it dark (`true`), or the build default (`false`).
    #[doc(hidden)]
    pub fn __lock_available(&self, on: bool) {
        self.lock_seams.cap.store(u8::from(on), std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (B7): `true` = this seat behaves like an older build (no
    /// lock capability, every lock frame ignored); `false` = it runs the
    /// lock whatever the build default.
    #[doc(hidden)]
    pub fn __lock_cap_off(&self, off: bool) {
        self.lock_seams.cap.store(if off { 2 } else { 1 }, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (item 7): free-mode restore seals wait while `on` - a
    /// slow sealer, so a card stays open across the enabling vote.
    #[doc(hidden)]
    pub fn __hold_restore_seals(&self, on: bool) {
        self.lock_seams.hold_restore_seals.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (D1): `true` = this seat's free fallback seals on the
    /// pre-v0.1.7 clock, answered or not (an older build).
    #[doc(hidden)]
    pub fn __clock_fallback(&self, on: bool) {
        self.lock_seams.clock_fallback.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (item 7): the enabling vote ignores an open restore card -
    /// the race where it sealed before the card appeared, in one step.
    #[doc(hidden)]
    pub fn __lock_ignore_open_restore(&self) {
        self.lock_seams.ignore_open_restore.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (B7): this seat's next founding ratifies the lock in its
    /// charter. A real founding starts without it; a `set_features` vote
    /// enables it (wiring plan §11).
    #[doc(hidden)]
    pub fn __found_locked(&self, on: bool) {
        self.lock_seams.found_locked.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam: the fallback grace of both sealing lines (B6's sealer
    /// turn and the lock's takeover) and the lock's retransmit interval in
    /// seconds; 0 restores a default.
    #[doc(hidden)]
    pub fn __lock_timing(&self, grace_secs: u64, retransmit_secs: u64) {
        self.lock_seams.grace_secs.store(grace_secs, std::sync::atomic::Ordering::SeqCst);
        self.lock_seams.retransmit_secs.store(retransmit_secs, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (B7): the next ballot this seat leads stops right after
    /// its `LockAccept` left - a leader killed mid-height.
    #[doc(hidden)]
    pub fn __lock_stop_after_accept(&self) {
        self.lock_seams.stop_after_accept.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (B7): as [`Self::__lock_stop_after_accept`], after the
    /// leader's own acceptance went out.
    #[doc(hidden)]
    pub fn __lock_stop_after_own_accept(&self) {
        self.lock_seams.stop_after_own_accept.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test seam (B7): this seat's lock stopped (the seam above fired).
    #[doc(hidden)]
    pub fn __lock_stopped(&self) -> bool {
        self.lock_seams.stopped.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Start the engine on the current `tokio` runtime and return a handle to it.
///
/// `session` is the initial shared app/session state (screen, language, settings)
/// — usually built from the loaded `config.toml`. Must be called from within a
/// runtime context (the actor is `tokio::spawn`ed).
///
/// This variant runs without config persistence **and without workspace
/// storage** (unit tests, ephemeral nodes): workspaces live in the session
/// only, exactly like the original mock. `moltd` uses [`spawn_with_config`]
/// so settings round-trip with the node's `config.toml` and workspaces
/// persist under `workspace_dir`.
pub fn spawn(config: GroupConfig, session: SessionView) -> WalletHandle {
    spawn_inner(config, session, None, false)
}

/// Like [`spawn`], but with workspace storage under the session's
/// `workspace_dir`. What `moltd` gets via [`spawn_with_config`]; exposed for
/// integration tests that want real persistence without a config file.
pub fn spawn_with_storage(config: GroupConfig, session: SessionView) -> WalletHandle {
    spawn_inner(config, session, None, true)
}

/// Storage-backed engine whose founding ritual runs in **manual** mode:
/// it does not spawn simulated members but hands each seat's
/// [`founding::InviteMaterial`] out on the returned channel, so a *second*
/// engine instance can run the member side ([`founding::run_ritual_member`])
/// itself. This is the seam the two-instance dev test uses; over a real
/// transport (T3) the same material is what the invite link carries.
#[doc(hidden)]
pub fn __spawn_manual_founding(
    config: GroupConfig,
    session: SessionView,
) -> (WalletHandle, std::sync::mpsc::Receiver<Vec<founding::InviteMaterial>>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let seams = SpawnSeams { persist: true, ritual_material_sink: Some(tx), ..SpawnSeams::default() };
    let handle = spawn_actor(config, session, cmd_tx, cmd_rx, seams);
    (handle, rx)
}

/// Like [`__spawn_manual_founding`], but the founder also runs the post-founding
/// **mesh bootstrap** ([`State::ritual_bootstrap`]) after sealing: it exchanges
/// mesh announcements with the joined member(s) over the loopback star and
/// persists the assembled direct mesh + post-bootstrap MLS into its workspace.
/// The seam the two-instance bootstrap test uses to exercise the founder side.
#[doc(hidden)]
pub fn __spawn_manual_founding_bootstrap(
    config: GroupConfig,
    session: SessionView,
) -> (WalletHandle, std::sync::mpsc::Receiver<Vec<founding::InviteMaterial>>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let seams = SpawnSeams {
        persist: true,
        ritual_material_sink: Some(tx),
        ritual_bootstrap: true,
        ..SpawnSeams::default()
    };
    let handle = spawn_actor(config, session, cmd_tx, cmd_rx, seams);
    (handle, rx)
}

/// Like [`__spawn_manual_founding_bootstrap`], but also installs the recovery
/// material sink: a coordinator that founds + bootstraps its mesh here and then
/// mints a recovery link hands the minted queue's transport handover out on the
/// second receiver, so a *separate* returning-member side can drive the request.
/// The recovery two-instance dev test uses this.
#[doc(hidden)]
#[allow(clippy::type_complexity)]
pub fn __spawn_manual_founding_bootstrap_recoverable(
    config: GroupConfig,
    session: SessionView,
) -> (
    WalletHandle,
    std::sync::mpsc::Receiver<Vec<founding::InviteMaterial>>,
    std::sync::mpsc::Receiver<recovery::RecoveryMaterial>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let (rtx, rrx) = std::sync::mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let seams = SpawnSeams {
        persist: true,
        ritual_material_sink: Some(tx),
        ritual_bootstrap: true,
        recovery_material_sink: Some(rtx),
        ..SpawnSeams::default()
    };
    let handle = spawn_actor(config, session, cmd_tx, cmd_rx, seams);
    (handle, rx, rrx)
}

/// Engine with the **demo loopback mesh** enabled ([`State::demo_mesh`]):
/// on a session-only context the roster's other members run as real
/// loopback peers with canned-reply brains, so transport-path tests get a
/// deterministic answering mesh without a network. The product never runs
/// it — a production engine (every public spawner) keeps the seam OFF and
/// spawns no fake peers, ever.
#[doc(hidden)]
pub fn __spawn_demo_mesh(config: GroupConfig, session: SessionView) -> WalletHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let seams = SpawnSeams { demo_mesh: true, ..SpawnSeams::default() };
    spawn_actor(config, session, cmd_tx, cmd_rx, seams)
}

/// Storage-backed engine that resumes a persisted mesh over the GIVEN
/// transport — the loopback reopen seam for the hard-kill tests (their hub
/// survives in the test process, like a real server would). The product
/// never uses it: a production reopen has no transport to rebuild in this
/// build and opens honestly detached.
#[doc(hidden)]
pub fn __spawn_with_reopen_transport(
    config: GroupConfig,
    session: SessionView,
    transport: molt_net::LoopbackTransport,
) -> WalletHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let seams = SpawnSeams { persist: true, reopen_seam: Some(transport), ..SpawnSeams::default() };
    spawn_actor(config, session, cmd_tx, cmd_rx, seams)
}

/// Storage-backed engine whose founding runs in the offline **sim** seam:
/// the founder's node simulates the other members over the loopback hub
/// (fast, deterministic, no network) — for founder-side sealing tests. The
/// product never uses this: a production founding fails honestly until N4's
/// Nostr transport lands.
#[doc(hidden)]
pub fn __spawn_sim_founding(config: GroupConfig, session: SessionView, persist: bool) -> WalletHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let seams = SpawnSeams { persist, ritual_sim: true, ..SpawnSeams::default() };
    spawn_actor(config, session, cmd_tx, cmd_rx, seams)
}

/// Start the engine bound to `config_path`: a [`configstore`] task persists
/// every settings change to that file (format-preserving, atomic) and watches
/// it for external edits, which are validated and mirrored into the shared
/// session. Fails fast when another node already runs on the same config.
///
/// The returned [`ConfigStoreHandle`] is for the binary's shutdown path
/// (flush pending writes, release the lock); the engine holds its own clone.
pub fn spawn_with_config(
    config: GroupConfig,
    session: SessionView,
    config_path: PathBuf,
) -> std::io::Result<(WalletHandle, ConfigStoreHandle)> {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let mut session = session;
    session.config_path = std::path::absolute(&config_path)
        .unwrap_or_else(|_| config_path.clone())
        .display()
        .to_string();
    let store = configstore::spawn(config_path, cmd_tx.clone())?;
    let seams = SpawnSeams {
        store: Some(store.clone()),
        persist: true,
        // the real product runs the post-founding mesh bootstrap: the founder
        // (here) and the joiner (cmd_join_start) exchange announcements, then
        // each stands its runtime supervisor up over the direct mesh — live
        // peer-to-peer MLS chat the moment the republic is founded
        ritual_bootstrap: true,
        // the production engine: the demo-mesh test seam stays OFF — no
        // context ever spawns simulated peers here
        ..SpawnSeams::default()
    };
    let handle = spawn_actor(config, session, cmd_tx, cmd_rx, seams);
    Ok((handle, store))
}

fn spawn_inner(
    config: GroupConfig,
    session: SessionView,
    store: Option<ConfigStoreHandle>,
    persist: bool,
) -> WalletHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let seams = SpawnSeams { store, persist, ..SpawnSeams::default() };
    spawn_actor(config, session, cmd_tx, cmd_rx, seams)
}

/// What a spawner wires into the actor beyond its config and session:
/// persistence and the config store (the production pair), an injected
/// transport runtime (the demo peers), and the test-only ritual / recovery
/// / demo-mesh / reopen seams. `Default` is everything off - a session-only
/// engine with no fake peers; [`spawn_with_config`] is the production
/// shape (store + persist + bootstrap, nothing else).
#[derive(Default)]
pub(crate) struct SpawnSeams {
    pub(crate) store: Option<ConfigStoreHandle>,
    pub(crate) persist: bool,
    pub(crate) net: Option<net::NetRuntime>,
    pub(crate) ritual_material_sink: Option<std::sync::mpsc::Sender<Vec<founding::InviteMaterial>>>,
    pub(crate) ritual_sim: bool,
    pub(crate) ritual_bootstrap: bool,
    pub(crate) recovery_material_sink: Option<std::sync::mpsc::Sender<recovery::RecoveryMaterial>>,
    pub(crate) demo_mesh: bool,
    pub(crate) reopen_seam: Option<molt_net::LoopbackTransport>,
}

fn spawn_actor(
    config: GroupConfig,
    session: SessionView,
    cmd_tx: mpsc::Sender<Envelope>,
    mut cmd_rx: mpsc::Receiver<Envelope>,
    seams: SpawnSeams,
) -> WalletHandle {
    let (ev_tx, _keep) = broadcast::channel::<Event>(EVENT_QUEUE);

    let mut state = State::new(
        config,
        session,
        ev_tx.clone(),
        cmd_tx.clone(),
        seams.store,
        seams.persist,
        seams.net,
    );
    state.ritual_material_sink = seams.ritual_material_sink;
    state.ritual_sim = seams.ritual_sim;
    state.ritual_bootstrap = seams.ritual_bootstrap;
    state.recovery.material_sink = seams.recovery_material_sink;
    state.demo_mesh = seams.demo_mesh;
    state.reopen_seam = seams.reopen_seam;
    let vault_seams = state.vault_seams.clone();
    let farewells = state.farewells.clone();
    let wallet_seams = state.wallet_seams.clone();
    let seat_active = state.seat_active.clone();
    let backup_skew = state.backup_skew.clone();
    let drop_seam = state.drop_seam.clone();
    let seal_first = state.seal_first.clone();
    let minority_seam = state.minority_seam.clone();
    let lock_seams = state.lock_seams.clone();
    let mcp_log = state.mcp_log.clone();
    let mcp_keys = state.mcp_keys.clone();
    let mcp_ports = state.mcp_ports.clone();
    let door = state.door.clone();
    state.publish_mcp_keys();
    state.note_check_settings();
    state.publish_door();
    if vault::receipts::lab_complain_at_spawn() {
        tracing::warn!("vault_lab=complain");
        vault_seams.lab.complain.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    // the presence ticker lives as long as the actor: it re-ages the member
    // pills from their real last-seen stamps (net/presence.rs::cmd_net_presence_tick)
    state.spawn_ticker_every(Command::NetPresenceTick, PRESENCE_TICK_MS);
    // the delivery-guarantee beat: due ACKs + the debounced accept-window /
    // live-ratchet persists — fast, because the 30 s presence tick alone
    // stretched the "3 s" ack debounce into a 33 s latency (E7 review)
    state.spawn_ticker_every(Command::NetDeliveryTick, DELIVERY_TICK_MS);
    // the backup ticker lives as long as the actor: its synchronous decide
    // pass spawns real upload tasks for due workspaces (backup.rs; story 12)
    state.spawn_ticker_every(Command::BackupTick, backup::BACKUP_TICK_MS);
    if !state.session.settings.wiki_model_dir.trim().is_empty() {
        state.start_wiki_model_check();
    }
    state.note_active_workspace();
    tokio::spawn(async move {
        while let Some(env) = cmd_rx.recv().await {
            // A handler that answers OFF the actor TAKES the slot and
            // sends itself; the loop then has nothing left to send.
            state.deferred_reply = Some(env.reply);
            let operator = answers_an_operator(&env.cmd);
            state.vote_unsynced = false;
            state.vote_snapshot = None;
            state.caller = env.caller;
            state.beside = env.beside;
            state.by = env.by;
            let res = if !state.still_admits(env.caller, state.by.as_ref()) {
                Err(MoltError::Engine(KEY_REVOKED.to_string()))
            } else if env.workspace.is_some_and(|id| id != state.session.active_workspace) || !state.may_store(env.storage.as_ref()) {
                Err(MoltError::OtherWorkspace)
            } else {
                state.handle(env.cmd)
            };
            state.note_check_settings();
            state.caller = Caller::Internal;
            state.beside = None;
            state.by = None;
            state.note_active_workspace();
            state.publish_mcp_keys();
            state.publish_door();
            let res = if operator { state.sync_votes(res) } else { Some(res) };
            if let (Some(res), Some(reply)) = (res, state.deferred_reply.take()) {
                // The operator may have gone away before the reply; fine.
                let _ = reply.send(res);
            }
        }
        tracing::debug!("engine actor stopped");
    });

    WalletHandle {
        enqueue: Default::default(),
        caller: Caller::Internal,
        by: None,
        workspace: None,
        cmd_tx,
        ev_tx,
        vault_seams,
        wallet_seams,
        seat_active,
        backup_skew,
        drop_seam,
        seal_first,
        minority_seam,
        lock_seams,
        farewells,
        mcp_log,
        mcp_keys,
        mcp_ports,
        door,
    }
}

/// A command a human or an agent issued: its own vote is synced before it
/// answers. The transport, ritual and tick channels re-sign standing votes
/// without one, and the group commit covers them.
fn answers_an_operator(cmd: &Command) -> bool {
    let name: &'static str = cmd.into();
    !name.starts_with("net_") && !matches!(name, "backup_tick" | "ui_publish")
}

// The one shared clock (event timestamps must not drift from the storage
// layer's backup/trash age math).
pub(crate) use molt_storage::now_secs;

/// The replicated identity of the open workspace, established exclusively by
/// the `Founded` genesis event (and grown by `MemberJoined`) — rule, roster
/// and the acting member never exist outside the event stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReplicaState {
    pub(crate) name: String,
    pub(crate) member: MemberId,
    pub(crate) roster: Vec<MemberId>,
    pub(crate) rule_m: u8,
    /// The anchored name → identity-key table from the genesis (empty on
    /// pre-ritual workspaces).
    pub(crate) identities: Vec<molt_core::MemberIdentity>,
    /// The ratified founding charter (free-text agenda) from the genesis
    /// (empty on pre-deliberation workspaces).
    pub(crate) agenda: String,
    /// The ratified founding feature set (roster-v5) from the genesis.
    /// `None` = founded pre-v5 (the legacy baseline applies).
    pub(crate) features: Option<Vec<String>>,
    /// The neutral, content-derived republic id from the genesis — kept so the
    /// persistent chain can compute `approval_bytes` at runtime (empty on a
    /// pre-republic genesis).
    pub(crate) republic_id: String,
    /// The genesis envelope's timestamp — the founding date surfaced by
    /// `Status` (0 on a pre-ritual/demo genesis).
    pub(crate) founded_ts: u64,
}

/// An in-flight founder mesh bootstrap: its ritual generation, the founded
/// workspace id the assembled mesh persists into, and the channel carrying
/// members' announcement ciphertext into the off-actor bootstrap task.
type FounderMeshIn = (u64, molt_core::WorkspaceId, mpsc::UnboundedSender<(u32, String)>);

/// The storage side of the open workspace: its id, directory, the engine's
/// authoritative copy of the local prefs (the writer applies updates in
/// order, so re-reading the file would race queued writes), and the
/// writer-thread handle every recorded envelope is enqueued on.
pub(crate) struct ActiveStorage {
    pub(crate) id: WorkspaceId,
    pub(crate) dir: PathBuf,
    pub(crate) prefs: molt_core::WorkspacePrefs,
    pub(crate) handle: molt_storage::StorageHandle,
}

/// All authoritative state, owned exclusively by the actor task.
/// The running group runtime of an open Nostr workspace: the handle to shut
/// it down and the wakeup its outbox waits on.
pub(crate) struct GroupNet {
    pub(crate) handle: molt_net::group_runtime::GroupHandle,
    /// The SAME group the runtime advances — the engine snapshots this ratchet
    /// on a clean close, and a snapshot→restore round trip here would reuse
    /// sender generations (which are replay-rejected and silently lost).
    pub(crate) mls: std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>,
    /// Sent by the storage writer when the synced log grew.
    pub(crate) _wakeup: std::sync::Arc<tokio::sync::watch::Sender<u64>>,
    /// What the runtime reports about the channel — folded into
    /// `session.net_health` on the presence beat (`apply_group_health`).
    pub(crate) health: tokio::sync::watch::Receiver<molt_net::group_runtime::GroupHealth>,
    /// The file trickle sender riding this runtime's channel
    /// (`docs_archive/files/mirroring.md` §3.2); stops with the handle.
    pub(crate) trickle: molt_net::trickle::TrickleHandle,
    /// B3: this runtime's lock-out verdict, which quiets its re-offers.
    pub(crate) lockout: net::LockOut,
    /// B2: the running episode of unreadable live frames.
    pub(crate) unreadable: net::UnreadableEpisode,
}

/// One relay probe in flight (`State::probe_gates`).
pub(crate) struct RelayProbe {
    pub(crate) url: String,
    pub(crate) confirm: bool,
    /// Held by the probe task until its verdict is sent.
    pub(crate) keeper: std::sync::Weak<molt_net::dial::RelayGateKeeper>,
    pub(crate) withdrawn: bool,
}

/// C.10: the re-keys a seat's applied restores still owe here. A merge
/// names no restore, so it proves an anchor only when it settles the last
/// owed re-key, of a single anchor, with no token or older flag since.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct OwedRekeys {
    pub(crate) count: u32,
    pub(crate) anchors: std::collections::BTreeSet<String>,
    pub(crate) tainted: bool,
}

/// This seat's live Nostr transport material for the open workspace.
///
/// It exists because the sealed `transport.state` was being read at open and
/// then thrown away except for `identity_sk`: a reopened survivor held its
/// governance signing key but neither its own transport secret nor the group's
/// relay list, so it could not build a [`molt_net::ritual_net::RitualNet`] at
/// all — which is why minting a recovery link reported "mesh-not-running" on a
/// republic that has no mesh and needs none (N4b §8.8 step 5a).
pub(crate) struct NostrTransport {
    /// This seat's WORKING transport secret — the 32-byte secp256k1 scalar
    /// whose public half is the anchor other members address gift wraps to.
    pub(crate) sk: zeroize::Zeroizing<Vec<u8>>,
    /// The relays the GROUP agreed on at founding/join. What this node may
    /// actually dial is its own confirmed pool intersected with these — the
    /// two are deliberately different (`relay_pool.md` §3).
    pub(crate) relays: Vec<String>,
    /// The group's stable h-tag seed, from the Welcome. Without it this node
    /// cannot compute a single `h` tag, so it can neither publish a 445 nor
    /// subscribe to one — it was persisted at founding/join and then, like
    /// the secret above, left on disk.
    ///
    /// Adopted ahead of its consumer: the group runtime (N5.2) is the first
    /// thing that reads it, and adopting it in the same place as the secret
    /// keeps the "a Nostr workspace has all three or none" rule in ONE
    /// match arm rather than two.
    pub(crate) rotation_seed: [u8; 32],
}

/// The delivery-guarantee bookkeeping of the open workspace
/// (`docs_archive/transport/delivery_guarantee.md`): the per-sender accept
/// windows and their persist debounces, the due ACKs, the G7 in-order park,
/// the send/link trouble pins that drive presence and health, and the last
/// broadcast claim sheet. Active-workspace scope: `reset_workspace_state`
/// clears every field.
#[derive(Default)]
pub(crate) struct DeliveryState {
    /// The last broadcast claim sheet published, so an unchanged one is not
    /// republished — full state means silence is the correct steady state.
    pub(crate) last_group_ack: Option<molt_net::group_ack::GroupAck>,
    /// It did not leave: an equal one goes out all the same.
    pub(crate) ack_lost: bool,
    /// Per SENDER: which of that sender's log seqs this engine has accepted
    /// (delivery guarantee §4.2 — the envelope-level dedup twin of the mesh
    /// ACK payload). Loaded from `transport.state` at open, mutated on every
    /// authenticated wire delivery, persisted debounced + at close. Active-
    /// workspace scope — [`State::reset_workspace_state`] clears it.
    pub(crate) accepted: std::collections::BTreeMap<MemberId, molt_core::AcceptedWindow>,
    /// Recovered peers served this seat's current task marks in this session.
    pub(crate) marks_served: std::collections::HashSet<MemberId>,
    /// Whether [`DeliveryState::accepted`] changed since it was last persisted (the
    /// debounced save on the presence tick checks this).
    pub(crate) accepted_dirty: bool,
    /// Per SENDER: when a delivery ACK to them is due (`member →
    /// presence_now deadline`). Every accepted OR duplicate delivery arms
    /// this (a dup means the previous ack was lost or lags — re-acking
    /// closes that loop); the presence tick flushes what is due. Runtime-
    /// only, workspace scope.
    pub(crate) ack_due: std::collections::HashMap<MemberId, u64>,
    /// The seq of this node's last OWN ackable envelope (`MlsCommit`s
    /// excluded) — the tail of the G7 in-order chain `make_env` stamps as
    /// `prev_seq`. Derived in `apply` (live records and the open replay),
    /// runtime-only, workspace scope.
    pub(crate) last_own_ackable: u64,
    /// The seq the writer must be given next.
    #[cfg(test)]
    pub(crate) logged: Option<u64>,
    /// The windows of a moment whose log is not synced yet: the next acks.
    pub(crate) ack_wait: Option<net::delivery::AckMoment>,
    /// Own commits by log seq that are not on disk yet: no echo of them.
    pub(crate) unstored_commits: Vec<(u64, [u8; 32])>,
    /// The log or a workspace file was still unwritten at the last check.
    pub(crate) storage_behind: bool,
    /// Own MLS generation marks read at open (§16), handed to the group
    /// that is armed first; workspace scope.
    pub(crate) own_marks: std::collections::BTreeMap<u64, u32>,
    /// G7 in-order hold per SENDER: its missing seqs and the order-sensitive
    /// envelopes waiting behind them (`net/delivery.rs`). Runtime-only,
    /// workspace scope.
    pub(crate) inbound: std::collections::HashMap<MemberId, net::SenderHold>,
    /// Senders probed for a tail above the frontier this session.
    pub(crate) probed: std::collections::BTreeSet<MemberId>,
    /// Senders this seat is known to be behind on (health surface).
    pub(crate) behind: Vec<MemberId>,
    /// Per seat: when it last named our own seqs, and the lowest it named
    /// (`status.seats[].gap_asked_at`). Runtime-only.
    pub(crate) gap_asked: std::collections::BTreeMap<MemberId, (u64, u64)>,
    /// The own outbox's spent budget holds a tail: the owed seats, since.
    pub(crate) resend_held: Option<(Vec<MemberId>, u64)>,
    /// The own outbox's last floor report (`status.seats[].acked_floor`).
    pub(crate) ack_floors: molt_net::group_runtime::AckFloors,
    /// The group runtime's `before_join` (gap 22). Runtime-only.
    pub(crate) before_join: u64,
    /// Per sender: repeats a legacy window drops (`net/delivery.rs`).
    /// Runtime-only.
    pub(crate) dups: std::collections::HashMap<MemberId, net::DupEpisode>,
    /// Per sender: the highest seq seen in its current incarnation, held
    /// and dropped frames included. Runtime-only.
    pub(crate) seen_high: std::collections::HashMap<MemberId, u64>,
    /// Per sender: the highest seq of a chain frame known to exist in its
    /// current incarnation (D2). Runtime-only.
    pub(crate) chain_high: std::collections::HashMap<MemberId, u64>,
    /// Per sender: the newest own chain frame its sheet named. Runtime-only.
    pub(crate) chain_advertised: std::collections::HashMap<MemberId, u64>,
    /// The seq of this seat's newest own chain frame, the sheet's
    /// `chain_seq` (D2 Q1-B; 0 = none since open). Derived by `apply`.
    pub(crate) own_chain_seq: u64,
    /// The senders whose frames are being applied and their windows before
    /// them: marked accepted but not logged yet, they are no windows to
    /// store. A re-key inside a delivery applies held frames, so they nest;
    /// `None` = that window was reset meanwhile.
    pub(crate) landing: Vec<Option<(MemberId, Option<molt_core::AcceptedWindow>)>>,
    /// A window reset not yet queued to the writer: no ratchet persist
    /// until it is.
    pub(crate) reset_unsaved: bool,
    /// Ratchet persists held back for it (a test probe).
    pub(crate) ratchet_held: u64,
    /// Test override of `HOLD_BYTES_MAX` (`None` = the constant).
    pub(crate) hold_bytes_cap: Option<usize>,
    /// Test seam: the cap of a build older than v0.1.4 (no chain link).
    #[cfg(test)]
    pub(crate) legacy_cap: bool,
    /// Test seam: the windows are saved while a frame is being applied.
    #[cfg(test)]
    pub(crate) save_mid_delivery: bool,
    /// Test seam: the keepalive does not raise `last_own_ackable`.
    #[cfg(test)]
    pub(crate) keepalive_unowned: bool,
    /// A keepalive is being recorded (no second one inside it).
    pub(crate) keepalive_busy: bool,
    /// Since when no stored replay is coming in (gap wants wait for it).
    pub(crate) replay_quiet_since: Option<u64>,
    /// `presence_now` of the last persisted accept-window save (debounce).
    pub(crate) accepted_saved_at: u64,
    /// `presence_now` of the last debounced live MLS-ratchet merge into
    /// `transport.state` (§4.6 / E6 — bounds the hard-kill regression).
    pub(crate) mls_persisted_at: u64,
    /// Members whose sends keep failing (outbox backoff): their pill is
    /// pinned unreachable (state 2) regardless of how fresh the last-seen
    /// stamp is, until a real sighting or `NetSendOk` clears the pin. Runtime-only,
    /// active-workspace scope — [`State::reset_workspace_state`] clears it
    /// at the close/switch boundary so a pin never leaks into the next.
    pub(crate) unreachable: std::collections::HashSet<MemberId>,
    /// Inbound legs currently down (member → reason), reported by the
    /// resubscribe watchdog — drives `NetHealth::Degraded` (Stage B).
    pub(crate) link_down: std::collections::BTreeMap<MemberId, String>,
    /// Outbound legs whose sends keep failing (member → reason) — set by
    /// `NetSendFailed`, cleared by `NetSendOk` (Stage B).
    pub(crate) send_stuck: std::collections::BTreeMap<MemberId, String>,
    /// The runtime group's `moves()` at the last debounced live persist
    /// (`persist_mls_if_due`). Runtime-only; reset with the workspace.
    pub(crate) mls_persisted_moves: Option<u64>,
    /// B2: a merged commit removed this seat's own leaf. Derived again at
    /// open from the stored (inactive) group; reset with the workspace.
    pub(crate) evicted: bool,
    /// N3: the last derived [`State::seat_restored_elsewhere`], for its edges only.
    pub(crate) restored_elsewhere: bool,
    /// N3: this device's key once the chain showed it final (persisted).
    pub(crate) anchor_final: String,
    /// N3: the height whose finality lifts a displaced stop (persisted).
    pub(crate) stop_held_at: u64,
    /// Whose claim of a final block counts alone (persisted).
    pub(crate) link_coordinator: String,
    /// The writer has not taken it yet; retried on the delivery tick.
    pub(crate) link_coordinator_unsaved: bool,
    /// B3: the self-heal signature was reported this session.
    pub(crate) locked_out_noted: bool,
    /// The runtime last reported `mls_behind` (gap 12); mirrored into status.
    pub(crate) mls_behind: bool,
}

/// Presence bookkeeping of the open workspace: the test-only clock seam every
/// presence stamp and aging pass reads through (`State::presence_now`), and
/// the poke cooldown. Active-workspace scope for the cooldowns;
/// the clock seam outlives a workspace switch.
#[derive(Default)]
pub(crate) struct PresenceState {
    /// Per-sender cooldown for accepted pokes (`member → presence_now of the
    /// last reacted poke`): a poke inside the window is dropped quietly, so
    /// a flooding member cannot ring this node's sound or spawn its wake
    /// command in a loop. Active-workspace scope.
    pub(crate) poke_at: std::collections::HashMap<MemberId, u64>,
    /// Presence clock **test seam** (same posture as [`State::demo_mesh`]):
    /// `None` in every production context — presence stamping/aging then
    /// runs on the shared [`now_secs`] clock; tests pin it to age pills
    /// deterministically.
    pub(crate) clock_override: Option<u64>,
}

/// The file plane of the open workspace: this seat's own shares and their
/// live download status, the sharer-side serve throttle, and the RELAY plane's
/// series stamps, pending fetches, in-flight publishes and fetch tasks
/// (`file_transfer_nostr.md`). Active-workspace scope: `reset_workspace_state`
/// clears the relay-plane maps and aborts the fetches.
pub(crate) struct FilePlane {
    /// MY shares: message id → local source path (runtime mirror of
    /// `prefs.shared_files`; NEVER wire, NEVER log — the paths would leak
    /// this node's filesystem layout).
    pub(crate) share_paths: HashMap<MessageId, std::path::PathBuf>,
    /// The mtime each of my shares had when it was hashed (runtime mirror
    /// of `prefs.shared_file_mtimes`). With the share's size it is the
    /// immutability check: a replaced file is not the voted one.
    pub(crate) share_stamps: HashMap<MessageId, u64>,
    /// Requester-side live download status per share (runtime-only; feeds
    /// [`molt_core::UploadView::download`]).
    pub(crate) downloads: HashMap<MessageId, molt_core::DownloadView>,
    /// Per download the recent `(secs, bytes)` samples the rate reads.
    pub(crate) dl_samples: HashMap<MessageId, std::collections::VecDeque<(u64, u64)>>,
    pub(crate) download_writers: net::files::JobWriters,
    pub(crate) mirror_writers: net::files::JobWriters,
    /// The cancel switch of each running v2 download.
    pub(crate) dl_cancel: HashMap<MessageId, tokio::sync::watch::Sender<bool>>,
    /// What the serving seat last reported per share (display only).
    pub(crate) serve_remote: HashMap<MessageId, (MemberId, molt_core::ServeView)>,
    /// The serving list this seat's last status carried.
    pub(crate) serving_sent: Vec<(String, u32, u32, String)>,
    /// Downloads riding this seat's running mirror job: assembled from the
    /// mirror folder once it completes.
    pub(crate) await_mirror:
        HashMap<MessageId, (crate::transfer::FetchTarget, crate::transfer::DestSpec)>,
    /// Sharer-side serve throttle: at most 2 concurrent uploads; further
    /// requests queue on the semaphore instead of saturating the uplink.
    pub(crate) serve_slots: std::sync::Arc<tokio::sync::Semaphore>,
    /// RELAY file plane (`file_transfer_nostr.md`): the known publish stamp
    /// per share — what a fetch names the series' h-tag window with.
    /// Only those of own shares outlast a close; the others are re-learned
    /// from `FileServed` announcements (a fetch without a stamp asks via
    /// `FileWanted`).
    pub(crate) series: HashMap<molt_core::MessageId, u64>,
    /// Downloads waiting for a `FileServed` announcement: the fetch spawns
    /// the moment the stamp arrives. Runtime-only.
    pub(crate) pending:
        HashMap<molt_core::MessageId, (crate::transfer::FetchTarget, crate::transfer::DestSpec)>,
    /// Shares whose lazy series publish is in flight (sharer-side dedup —
    /// a burst of `FileWanted`s must not publish the series N times).
    pub(crate) serving: std::collections::HashSet<molt_core::MessageId>,
    /// Abort handles of running relay-plane fetch tasks (FP3): each holds
    /// a PRIVATE subscription no net teardown reaches, so the workspace
    /// boundary ends them explicitly. Inbound-only readers — abort is safe
    /// (the landing write runs inside `spawn_blocking`, which an abort
    /// never interrupts mid-file).
    pub(crate) fetches: Vec<tokio::task::AbortHandle>,
    /// Sharer-side: when this node last ANNOUNCED each share's stamp — a
    /// `FileWanted` right after an announce means the requester cannot use
    /// that series (pruned/foreign epoch) and a fresh publish is due.
    pub(crate) announced: HashMap<molt_core::MessageId, u64>,
    /// The mirror gossip (`docs_archive/files/mirroring.md` §3.4): this seat's
    /// declaration and what the members told it - the runtime copy of
    /// `transport.state`'s, loaded at open.
    pub(crate) mirror: molt_core::MirrorState,
    /// When this seat last sent its declaration / status, what the status
    /// said, when it last answered an ask, and whether it asked this run.
    pub(crate) mirror_decl_sent: u64,
    pub(crate) mirror_status_sent: u64,
    /// A deferred answer or a generation that did not go out whole.
    pub(crate) mirror_status_due: bool,
    pub(crate) mirror_status_last: Vec<molt_core::MirrorHold>,
    pub(crate) mirror_who_answered: u64,
    pub(crate) mirror_who_asked: bool,
    /// R10: a declaration owed (a peer asked, the audience changed), and
    /// the next ask for capabilities this seat lacks, with its backoff.
    pub(crate) mirror_decl_due: bool,
    /// T4: per seat, the sender clock of the capabilities taken last and
    /// this node's clock then (runtime only).
    pub(crate) caps_at: HashMap<MemberId, (u64, u64)>,
    /// Per seat, the restored anchor whose block already dropped the old
    /// device's capabilities: a re-base re-applies it (runtime only).
    pub(crate) caps_forgotten: HashMap<MemberId, String>,
    pub(crate) mirror_caps_ask_at: u64,
    pub(crate) mirror_caps_backoff: u64,
    /// The mirror worker (§3.3): the running fetch per series, the series
    /// waiting for the sharer's stamp, the planning beat, the one notice.
    pub(crate) mirror_fetches: HashMap<molt_core::MessageId, tokio::task::AbortHandle>,
    pub(crate) mirror_pending: HashMap<molt_core::MessageId, u64>,
    pub(crate) mirror_planned_at: u64,
    /// E-M: when each job no fold knows became an orphan (runtime only).
    pub(crate) mirror_orphans: HashMap<molt_core::MessageId, u64>,
    /// When each seat's want for a series was last taken up; `true` = a
    /// `PieceWanted` (runtime only).
    pub(crate) wants_heard: HashMap<(MemberId, molt_core::MessageId, bool), u64>,
    /// `PieceWanted` episodes per share: `(first seen, answered at)`.
    pub(crate) piece_wants: HashMap<molt_core::MessageId, (u64, Option<u64>)>,
    /// K6: the running fetch of the folded wiki base (at most one).
    pub(crate) wiki_base_fetch: Option<tokio::task::AbortHandle>,
    /// Unix seconds before which no new base fetch starts. A fetch that
    /// finds nobody online ends in seconds, and without this the beat
    /// would restart it every second for as long as the republic is
    /// quiet.
    pub(crate) wiki_base_next_try: u64,
    /// Which commitment the running fetch is after. A second cut moves the
    /// commitment, and holders keep only the CURRENT tree - so a fetch
    /// left running for the old one would wait forever for bytes nobody
    /// has any more.
    pub(crate) wiki_base_fetching: Option<String>,
    /// The last base fetch outcome logged at info (`wiki:<reason>` /
    /// `vault`), so a repeating one is not logged every attempt.
    pub(crate) base_fetch_logged: Option<String>,
    /// The running base fetches' progress, by kind (`wiki`, `vault`).
    pub(crate) base_progress: HashMap<&'static str, crate::transfer::BaseProgress>,
    /// Per base series served: the seats that asked this session.
    pub(crate) base_wanted_by: HashMap<String, std::collections::BTreeSet<MemberId>>,
    /// Vault S3a: the payloads this seat holds and the fetches after the
    /// ones it must hold.
    pub(crate) vault: crate::net::vault_payload::VaultPlane,
    /// Vault S5: the fetch of the folded vault base.
    pub(crate) vault_base: crate::net::vault_base::VaultBasePlane,
    pub(crate) mirror_quota_noted: bool,
    /// Verified pieces of each running mirror fetch, as last reported.
    pub(crate) mirror_progress: HashMap<molt_core::MessageId, u32>,
    /// A member's status pages still arriving ([`MirrorPages`]).
    pub(crate) mirror_pages: HashMap<MemberId, MirrorPages>,
    /// Series whose mirror fetch failed: no retry before this stamp.
    pub(crate) mirror_failed: HashMap<molt_core::MessageId, u64>,
}

/// A status generation being collected: `(generation, page count, when
/// its first page arrived, the pages so far)`.
pub(crate) type MirrorPages = (u64, u16, u64, std::collections::BTreeMap<u16, Vec<molt_core::MirrorHold>>);

/// The republic's persistent commit-block chain on this holder
/// (`docs_archive/chain/persistent_chain.md`) and everything derived from
/// or feeding it: the verified blocks + head + cached walk, the checkpoint
/// blobs, the applied / signature / anchor / relay-ledger projections, the
/// ephemeral vote collections (signatures, declines, withdrawals, the exact
/// change per open proposal) and the catch-up buffer. Rebuilt from the chain
/// or the gossip, never trusted from elsewhere; `reset_workspace_state`
/// clears it with the workspace.
#[derive(Default)]
pub(crate) struct ChainProjection {
    /// The republic's persistent commit-block chain — the converged, verified
    /// governance record (`docs_archive/chain/persistent_chain.md`). Block 0 is the
    /// founding; empty when no chain-aware workspace is open.
    pub(crate) blocks: Vec<molt_core::ChainBlock>,
    /// Gap 17: the freshly restored seats per [`chain::FreshKey`]; cleared
    /// wherever `blocks` is replaced whole.
    pub(crate) fresh_memo: std::cell::RefCell<Option<(chain::FreshKey, std::collections::BTreeSet<String>)>>,
    /// A reopen replays the log tail BEFORE the chain is adopted: until
    /// then the folded tree is the legacy log's, not the republic's, and
    /// the supersede walk must not judge a card against it.
    pub(crate) adoption_pending: bool,
    /// Proposal id -> the lowest height this seat provably held the card
    /// below (an own tail signature, or the snapshot's chain head + 1): a
    /// block at or above it sealed after the card was on the table, so the
    /// first walk that judges marks the `rebase` a live seat showed.
    pub(crate) replay_held_at: HashMap<u64, u64>,
    /// DISPLAY stamps: block height → the unix seconds its `Committed`
    /// envelope carried in this node's log (refilled by the replay and the
    /// snapshot, empty for history this node never saw sealed). Never consensus input - the
    /// chain itself is unstamped.
    pub(crate) block_ts: HashMap<u64, u64>,
    /// The verified head of [`ChainProjection::blocks`] (`None` = empty chain).
    pub(crate) head: Option<chain::ChainHead>,
    /// The verification walk over [`ChainProjection::blocks`], kept so appending a block
    /// costs that block's signatures instead of a re-walk from the anchor.
    /// Runtime-only and always re-derivable; `None` simply means the next
    /// append pays one full verification and re-fills it. Never trusted
    /// blindly — [`chain::ChainWalk::describes`] must still match the chain,
    /// and [`State::set_checkpoint_blob`] clears it.
    pub(crate) walk: Option<chain::ChainWalk>,
    /// WP4b: per sender, the SERVED blob awaiting its anchor block
    /// (runtime-only, never persisted — re-served on the next catch-up if
    /// lost); equal ones share their bytes.
    pub(crate) served_blobs: BTreeMap<MemberId, std::sync::Arc<molt_core::CheckpointState>>,
    /// WP4b: the checkpoint blob a PRUNED holder anchors on — `Some` once
    /// history below a sealed checkpoint was dropped locally; [`ChainProjection::blocks`]
    /// then starts with the checkpoint block instead of the genesis.
    pub(crate) checkpoint_blob: Option<molt_core::CheckpointState>,
    /// K6: the ratified wiki tree behind the commitment
    /// [`ChainProjection::checkpoint_blob`] carries
    /// (`knowledge_base_scale.md` §4.9). A folded cut names the tree by
    /// content hash and drops its patches; the bytes travel on the file
    /// plane and live here once they verify against that hash. `None` =
    /// no folded cut behind this holder, or the tree is still being
    /// fetched (base-pending) - the two are told apart by whether the
    /// blob's memory group carries a commitment.
    pub(crate) wiki_base: Option<std::collections::BTreeMap<String, String>>,
    /// Vault S5: the verified vault base behind the commitment the vault
    /// group carries after a vault cut (spec §9.3). `None` = no cut behind
    /// this holder, or base-pending.
    pub(crate) vault_base: Option<molt_core::vault::VaultBase>,
    /// The commitment of [`Self::vault_base`], kept beside it so the many
    /// base-pending checks never rehash it.
    pub(crate) vault_base_hash: Option<String>,
    /// The gated surfaces' applied logs **derived from the chain** — a separate
    /// projection from the legacy log-driven [`State::applied`] so the two never
    /// collide: a single-operator workspace keeps its counted governance in
    /// `applied` (chain genesis-only → this stays empty), while real
    /// threshold-committed governance lands here. Reads combine both. Re-folded
    /// wholesale on every chain change, so a re-base is free. Same
    /// `(proposal id, payload)` shape as [`State::applied`]; the id is always
    /// present here (every `Applied` block names its proposal).
    pub(crate) applied: HashMap<Surface, Vec<(Option<u64>, Value)>>,
    /// The Consulate's group and what each block did: written with
    /// [`ChainProjection::applied`], which carries the group once more.
    pub(crate) consulate: chain::ConsulateLive,
    /// Diplomacy's, alike.
    pub(crate) diplomacy: chain::DiplomacyLive,
    /// The sealing signatures per Applied proposal id — a chain PROJECTION
    /// like [`ChainProjection::applied`], maintained by the same two writers
    /// (full re-fold + append). `ProposalView` building reads voters from
    /// here in O(1); the per-card reverse chain scan it replaces made every
    /// snapshot O(cards × chain) once ALL applied history materializes
    /// cards (review 2026-08-16).
    pub(crate) applied_sigs: HashMap<u64, Vec<molt_core::RosterAttestation>>,
    /// WORKING transport anchors — `member -> nostr_pk` for every seat a
    /// `Restored` block re-anchored. A chain PROJECTION like
    /// [`ChainProjection::applied`]: rebuilt from the chain, never persisted
    /// separately, so it cannot drift from what the blocks say.
    ///
    /// The roster's anchor is the immutable FOUNDING record and stays that
    /// way; this is where a recovered seat's current key lives. Read it
    /// through [`State::working_nostr_pk`] — a send site that reaches for
    /// `identities[i].nostr_pk` addresses a key the member no longer holds,
    /// and does so silently.
    pub(crate) anchors: HashMap<MemberId, String>,
    /// The relay LEDGER (R3b): each seat's DECLARED reachable pool, folded
    /// from `Membership` blocks exactly like [`ChainProjection::anchors`] (and
    /// seeded from the checkpoint summary after a cut). Read through
    /// [`State::member_relays`], which falls back to the ratified group pool
    /// for seats that never declared. The split-detection input (R4).
    pub(crate) member_relays: HashMap<MemberId, Vec<String>>,
    /// R4: split pairs already warned about (runtime-only) — the log line
    /// fires once per pair, the members-surface marker stays live.
    pub(crate) split_noted: std::collections::HashSet<(MemberId, MemberId)>,
    /// The group pool before the first pool edit of the batch being
    /// appended (runtime-only); the batch's persist adopts against it.
    pub(crate) pool_adopt_base: Option<Vec<String>>,
    /// Ephemeral per-proposal signature collection for chain governance
    /// (keyed by proposal id; never persisted, rebuilt from gossip). Once a
    /// proposal gathers m distinct signatures the committer seals a block.
    pub(crate) pending_sigs: HashMap<u64, chain::PendingApproval>,
    /// The proposals THIS node approved (its own decisions, never a cut),
    /// each with the digest of the change it was given for; read it through
    /// [`State::approves`]. The re-base re-expresses a standing decision
    /// from here — never from `pending_sigs`, whose entries any peer fills
    /// under any roster name (review 2026-08-25: a forged own entry made
    /// the node sign for real). `None`: loaded without a digest, stands for
    /// nothing until a signature proves it ([`State::prove_own_approval`]).
    pub(crate) own_approvals: BTreeMap<u64, Option<String>>,
    /// When this node last served a catch-up to each requester: a
    /// `ChainRequest` is an amplifier (the whole chain + blob + open cards
    /// per frame, into the durable log), so one requester is served at
    /// most once per `CHAIN_SERVE_DEBOUNCE_SECS` (net/ingest.rs) (review C3).
    pub(crate) served_at: HashMap<MemberId, u64>,
    /// Per peer, the own withdrawn ids already re-served to it. Cleared per
    /// peer in `forget_peer_claim`, on its return, and with the workspace.
    pub(crate) tombstones_served: HashMap<MemberId, std::collections::BTreeSet<u64>>,
    /// Per peer, the top `known` sample its last open-governance serve
    /// answered (gap 26): a repeat of the same claim is not served again.
    /// Cleared with `tombstones_served`, and when the peer's presence lapsed.
    pub(crate) governance_claim: HashMap<MemberId, Option<molt_core::HeightHash>>,
    /// When each peer was first heard since this seat's start or its return.
    pub(crate) heard_since: HashMap<MemberId, u64>,
    /// The last open-governance broadcast: when, and the tombstone ids in it.
    pub(crate) governance_broadcast: Option<(u64, std::collections::BTreeSet<u64>)>,
    /// A6: when each voter was last told its vote was dropped.
    pub(crate) refused_at: HashMap<MemberId, u64>,
    /// Declines waiting for their proposal (keyed by proposal id, one entry
    /// per member and payload): a decline travels on a different
    /// sender's G7 chain than its proposal, and an own-log decline replays
    /// before a re-served foreign proposal returns — parked votes register
    /// the moment the proposal is known ([`State::register_decline`]).
    /// Bounded; in the snapshot and the own log.
    pub(crate) pending_declines: HashMap<u64, Vec<proposals::ParkedDecline>>,
    /// The newest approval per member of a card not known yet, as `(stamp,
    /// wire seq)`: its decline twin is the park above. Moves onto the card
    /// (`ProposalRecord::stances`) when it lands.
    pub(crate) early_approvals: BTreeMap<u64, BTreeMap<MemberId, proposals::EarlyApproval>>,
    /// Parked withdraws whose proposal is not known yet (one slot per id —
    /// a withdraw has exactly one legitimate author), the decline park's
    /// sibling. Drained by `receive_proposed`.
    pub(crate) pending_withdrawals: HashMap<u64, (MemberId, u64)>,
    /// Proposal ids a peer re-used for ANOTHER change (A1 guard): the first
    /// card stands, the collision is refused and remembered here, keyed by
    /// id → the colliding proposer, so the surfaces can say so. Ephemeral,
    /// bounded by [`ID_COLLISIONS_MAX`].
    pub(crate) id_collisions: BTreeMap<u64, MemberId>,
    /// Peers whose blocks link to a history this node does not hold (A2.1
    /// divergence detector), keyed by wire sender. Ephemeral; an entry
    /// clears when a block from that peer extends the chain again.
    pub(crate) diverged: BTreeMap<MemberId, molt_core::ChainDivergence>,
    /// A5: the height each peer CLAIMS - its last head report, raised by
    /// any block it holds since (`chain::sync::PeerClaim`). Ephemeral; it
    /// is the only thing that can tell a partitioned seat that the republic
    /// ran on without it (`diverged` reports the other failure:
    /// contradiction, not distance).
    pub(crate) peer_heights: BTreeMap<MemberId, u64>,
    /// Runtime evidence for ordinary votes at this verified head.
    pub(crate) height_claims: chain::HeightClaims,
    /// A5: the sender log seq of the newest frame counted in `peer_heights`.
    pub(crate) peer_claim_seq: BTreeMap<MemberId, u64>,
    /// A5: the highest height at which each seat's signature VERIFIED here,
    /// sealed or not - an m-of-n block keeps only the signatures it held at
    /// the seal, so the block alone would call every late voter silent.
    pub(crate) seen_signing: BTreeMap<MemberId, u64>,
    /// When the head last advanced (presence clock, seconds) - the A2.2
    /// seal pacing measures its propagation round from here.
    pub(crate) head_moved_at: u64,
    /// Proposals that reached m while the head was younger than one round:
    /// sealed on the delivery tick once the round has passed.
    pub(crate) seal_held: std::collections::BTreeSet<u64>,
    /// Blocks of ANOTHER branch, by height (`docs_archive/chain/chain_reorg.md`
    /// R5): kept until they link into our chain below the fork point and
    /// the deep tie-break decides. Bounded like the catch-up buffer.
    pub(crate) fork_candidates: BTreeMap<u64, molt_core::ChainBlock>,
    /// Blocks another one displaced from the candidates or the catch-up
    /// buffer at their height: only claims decide by them.
    pub(crate) fork_spares: Vec<molt_core::ChainBlock>,
    /// The exact [`molt_core::ChainChange`] each open proposal is voting on
    /// (keyed by proposal id) — so approvers sign, and the committer seals, the
    /// SAME bytes for any change kind (a gated `Applied` or a `Membership`
    /// re-admission). Ephemeral, rebuilt from the proposal gossip.
    pub(crate) proposal_changes: HashMap<u64, molt_core::ChainChange>,
    /// Unsigned cuts await a saved, settled head. Recheck before registering on reopen.
    pub(crate) held_cuts: BTreeMap<u64, molt_core::ChainChange>,
    /// Out-of-order catch-up buffer: blocks received ahead of our head (keyed
    /// by height), applied as the head advances to meet them. Ephemeral.
    pub(crate) pending_blocks: std::collections::BTreeMap<u64, molt_core::ChainBlock>,
    /// The height a catch-up request is currently outstanding for (dedups the
    /// request while a gap persists; cleared when the head reaches it).
    pub(crate) catchup_from: Option<u64>,
    /// S4 healing: when the current trouble began (0 = none), whether it
    /// was escalated, the next retry and its backoff, the next beacon.
    pub(crate) heal_since: u64,
    pub(crate) candidates_since: u64,
    pub(crate) heal_escalated: bool,
    pub(crate) heal_next_at: u64,
    pub(crate) heal_backoff: u64,
    pub(crate) beacon_at: u64,
    /// The head (height, link hash) this seat last stated in a frame, and
    /// since when a newer one waits to be reported (0 = none).
    pub(crate) stated_head: Option<(u64, String)>,
    pub(crate) head_report_since: u64,
    /// When this seat last answered an open's request, and when an owed
    /// answer goes out (0 = none).
    pub(crate) answered_last: u64,
    pub(crate) answer_due: u64,
    /// S4a: the next anchor re-push check.
    pub(crate) repush_check_at: u64,
    /// S5: per proposal, the height it became sealable at here and when.
    pub(crate) ready_at: BTreeMap<u64, (u64, u64)>,
    /// D1: the fallback's wait for the seats ahead, once it asked.
    pub(crate) turn_wait: Option<chain::TurnWait>,
    /// Waiting vote and whether it arrived after the card was applied locally.
    pub(crate) waiting_from_disk: Vec<(molt_core::WaitingVote, bool)>,
    /// B6: approvals for head+2 by (proposal, signer), re-judged when the
    /// head moves.
    pub(crate) parked_approvals: BTreeMap<(u64, MemberId), chain::ParkedApproval>,
    /// Approvals beyond head+2 met while catching up, by (proposal,
    /// signer); counted once the head reaches them.
    pub(crate) future_approvals: BTreeMap<(u64, MemberId), chain::ParkedApproval>,
    /// B6: a nested seal runs without the smallest-id pass.
    pub(crate) sealing_smaller: bool,
    /// Recovery feedback (R2/R3): when blocks were applied (last minute),
    /// and when the session last carried the catch-up and seat sync.
    pub(crate) applied_at: std::collections::VecDeque<u64>,
    pub(crate) feedback_emitted_at: u64,
    /// S3: a served checkpoint blob arriving in parts.
    pub(crate) blob_parts: chain::blob_parts::BlobAssembly,
    /// When the open catch-up request was last sent (presence clock).
    pub(crate) catchup_since: u64,
    /// Head reports counted so far, per seat the count at its newest, and
    /// the count when the open catch-up was asked: "since the ask" in
    /// arrival order, which a seconds clock cannot tell within a second.
    pub(crate) head_reports: u64,
    pub(crate) peer_head_n: BTreeMap<MemberId, u64>,
    pub(crate) catchup_mark: u64,
    /// Gap 28: a catch-up height retired because every heard peer reported
    /// its head below it (0 = none).
    pub(crate) catchup_unheld: u64,
    /// Gap 28: when each peer last reported its own head in a frame.
    pub(crate) peer_head_at: HashMap<MemberId, u64>,
    /// Fork decisions since open (S1 diagnostics).
    pub(crate) fork_decisions: u64,
    /// Cuts refused while a base was missing: the newest per proposer,
    /// `(id, upto, state_hash, folded)`, judged again when it arrives.
    pub(crate) cut_waiting: BTreeMap<String, (u64, u64, String, bool)>,
    /// Why a seat said it cannot sign a cut: `(cut id, seat)` -> reason.
    pub(crate) cut_refusals: BTreeMap<(u64, String), String>,
    /// The `(cut id, reason)` this seat already told its proposer.
    pub(crate) cut_refused_sent: std::collections::BTreeSet<(u64, String)>,
    /// 5e: the head this seat last auto-proposed a cut at.
    pub(crate) cut_tried_at: Option<u64>,
    /// 5e: `(cut height, proposer)` whose lower cut id this seat moved to.
    pub(crate) cut_switched: std::collections::BTreeSet<(u64, String)>,
    /// 5c: `(cut height, proposer)` told this seat's state differs.
    pub(crate) cut_differs_sent: std::collections::BTreeSet<(u64, String)>,
    /// The restore cards a sealed `Restored` block closed by its own
    /// change, newest last: a displaced block reopens exactly these, and
    /// one listed re-keyed already (C.10). Persisted, pruned at a cut;
    /// bounded.
    pub(crate) sealed_restores: std::collections::VecDeque<(u64, molt_core::ChainChange)>,
    /// Test-only: every seat announced the v2 capability (or not).
    #[cfg(test)]
    pub(crate) block_v2_caps_override: Option<bool>,
    /// Test-only: every seat announced the rank capability (or not).
    #[cfg(test)]
    pub(crate) rank_caps_override: Option<bool>,
    /// Test-only: the build's Consulate switch.
    #[cfg(test)]
    pub(crate) consulate_ready_override: Option<bool>,
    /// Test-only: the build's switch for the Consulate's bots.
    #[cfg(test)]
    pub(crate) bots_ready_override: Option<bool>,
    /// Test-only: the build's Diplomacy switch.
    #[cfg(test)]
    pub(crate) diplomacy_ready_override: Option<bool>,
    /// Test-only: a smaller fork candidate bound (a long run without
    /// thousands of blocks).
    /// Test-only: how often a stashed block may still be hashed or its
    /// signatures checked, and F or the hold be read.
    #[cfg(test)]
    pub(crate) stash_work: std::cell::Cell<Option<usize>>,
    #[cfg(test)]
    pub(crate) candidate_cap: Option<usize>,
    /// Blocks refused because they rival a final one (`chain/hold.rs`).
    pub(crate) final_refused: chain::FinalRefused,
    /// Per seat parted below F: the final block kept against it.
    pub(crate) final_kept: BTreeMap<MemberId, molt_core::FinalKept>,
    /// Each other seat's newest claim of a final block (`chain/final_claims.rs`).
    pub(crate) final_claims: BTreeMap<MemberId, chain::FinalClaim>,
    /// Since when (presence clock) a final block this seat lost holds another
    /// one back; 0 = none does.
    pub(crate) lost_final_since: u64,
    /// When (presence clock) a run waiting for a claimed block last asked for
    /// it; 0 = never.
    pub(crate) wait_asked_at: u64,
    pub(crate) disk_wait: chain::DiskWait,
    /// The current head has not yet been confirmed by the writer.
    pub(crate) unsaved: bool,
    /// Queued delivery beats can arrive together.
    pub(crate) last_save_retry: Option<tokio::time::Instant>,
    /// The latest fork decision (S1 diagnostics).
    pub(crate) last_fork: Option<molt_core::ForkDecision>,
    /// WP2: the head+1 at which each own standing signature was last
    /// re-sent after a fork; a heal clears it (a new audience).
    pub(crate) resent_at: BTreeMap<u64, u64>,
    /// WP2: > 0 while a batch of blocks is applied; the re-sign runs once
    /// at the batch's final head.
    pub(crate) resign_hold: u32,
    /// Gap 6: a lifted restore's re-sign already logged its refusal at
    /// this `(card, head+1)`; the 1 s retry stays quiet there.
    pub(crate) lifted_noted: std::collections::BTreeSet<(u64, u64)>,
    /// Set while such a retry runs: the refusal logs stay quiet.
    pub(crate) quiet_sign: bool,
    /// H1: the last refused blocks (bounded), newest last.
    pub(crate) refusals: std::collections::VecDeque<molt_core::BlockRefusal>,
    /// G3: catch-up rounds repeating without progress, one per (peer, side).
    pub(crate) heal_loops: Vec<molt_core::HealLoop>,
    /// F1: per peer, the newest frame (seq, height, hash) that showed it on
    /// this branch, and when it arrived (presence clock).
    pub(crate) peer_on_branch: BTreeMap<MemberId, (u64, u64, String, u64)>,
    /// L1: per peer, the highest frame seq counted in `peer_on_branch`;
    /// survives a removed report, so an older frame cannot revive it.
    pub(crate) peer_on_branch_floor: BTreeMap<MemberId, u64>,
    /// The sender of each buffered block, for its refusal line.
    pub(crate) pending_from: BTreeMap<u64, MemberId>,
    /// A4: per log key the last text, when it went out, and how many
    /// identical lines were folded since.
    pub(crate) log_gate: BTreeMap<String, (String, u64, u32)>,
    /// G3: catch-up requests sent, and per (peer, side) the count at its
    /// last counted round.
    pub(crate) requests_sent: u64,
    pub(crate) round_marks: BTreeMap<(MemberId, bool), u64>,
    /// H1: per peer, the seq of the newest `ChainRequest` acted on.
    pub(crate) request_seq: BTreeMap<MemberId, u64>,
    /// B7: the sealing lock (`chain/lock_wire.rs`).
    pub(crate) lock: chain::LockRuntime,
    /// The branch choice (`chain/branch_run.rs`).
    pub(crate) branch: chain::BranchRuntime,
    /// The evidence exchange (`chain/evidence.rs`).
    pub(crate) evidence: chain::EvidenceRuntime,
}

/// Recovery on both sides of the open workspace: what this seat coordinates
/// (pending re-admissions, the spend-once tickets, the announce window and
/// extension cooldown, the standing seat inbox and the per-link inboxes, the
/// held auto-approvals) and what it runs as the rejoiner (the task, its
/// generation, the parsed link + phrase, the transport slot, the test-only
/// material sink). The phrase in `ctx` is `Zeroizing`; this struct
/// deliberately derives nothing, so it can never be printed.
pub(crate) struct RecoveryState {
    /// Live recovery-inbox tasks (N4b step 5), one per minted link.
    ///
    /// They MUST be aborted when the workspace closes. The loopback twin gets
    /// away with forgetting its handle because that task dies with the ritual
    /// transport; a relay subscription does not — the pool outlives the
    /// workspace, so a forgotten task would sit on a relay socket forever and
    /// every mint would add another.
    pub(crate) inboxes: Vec<tokio::task::JoinHandle<()>>,
    /// The STANDING seat inbox (`detached_reattach.md` §2.1): an open Nostr
    /// workspace's own-anchor 1059 subscription. Since B3 it only answers an
    /// older build's link-less request with a refusal. Torn down with the net.
    pub(crate) seat_inbox: Option<tokio::task::JoinHandle<()>>,
    /// Re-keys whose commit or Welcome may still be owed: restarted on the
    /// relays this node may dial whenever that set moves, aborted with the
    /// workspace.
    pub(crate) rekey_deliveries: Vec<crate::nostr_ritual::RekeyDelivery>,
    /// The durable mirror of the owed Welcomes (`TransportState::rekey_welcomes`).
    pub(crate) rekey_welcomes: Vec<molt_core::PendingRekeyWelcome>,
    /// Set at a reopen that loaded owed Welcomes: they wait for the first
    /// catch-up (`Some(open stamp)`), runtime-only.
    pub(crate) owed_wait_since: Option<u64>,
    /// When each held owed Welcome (by commit digest) began to hold.
    pub(crate) owed_held_since: HashMap<[u8; 32], u64>,
    /// `(member, new_anchor) → unix stamp` of the last refusal sent to a
    /// link-less request: relays replay 1059 wraps on every resubscribe,
    /// and each replay is answered at most once per window.
    pub(crate) unsolicited_cooldown: std::collections::HashMap<(String, String), u64>,
    /// B3: consented restores this node held back from auto-approving while
    /// a gate held; retried on the presence tick.
    pub(crate) held_approvals: std::collections::BTreeSet<u64>,
    /// F1: when this node first judged each open `Restored` card (presence
    /// clock); it signs and seals only after the settle. Memory only.
    pub(crate) settle: HashMap<u64, u64>,
    /// B3: `Restored` cards whose seal a gate holds, already reported.
    pub(crate) held_seals: std::collections::BTreeSet<u64>,
    /// Gap 6: open `Restored` cards, by id and content, whose `seat still
    /// active` hold this seat's operator lifted. Memory only, dropped with
    /// the card.
    pub(crate) overrides: std::collections::BTreeMap<u64, molt_core::ChainChange>,
    /// Gap 6: tickets minted with that override; the card a request on
    /// one proposes inherits it.
    pub(crate) override_tickets: std::collections::BTreeSet<String>,
    /// Recoveries this node is coordinating, keyed by the returning **member**
    /// (so the trigger fires whether this node commits the Restored block or
    /// receives it): the fresh KeyPackage + reply queue, kept until the Restored
    /// block commits and the coordinator re-keys the group + sends the Welcome.
    pub(crate) pending: HashMap<String, chain::PendingRecovery>,
    /// The capabilities each verified request declared, by attempt: the
    /// seal of its restore welcomes the device only where it runs the
    /// mode the chain runs (item 7). Bounded, oldest first out.
    pub(crate) rejoiner_caps: std::collections::VecDeque<(String, Vec<String>)>,
    /// B4: anchor-first attempts between the served anchor and
    /// `RecoverReady`, by ticket. Memory only: a restart forgets them and
    /// the rejoiner's next frame is answered `link outdated`.
    pub(crate) anchor_first: HashMap<String, chain::AnchorFirst>,
    /// B4: tickets a `RecoverReady` spent; a relay's replay is dropped.
    pub(crate) spent_tickets: std::collections::HashSet<String>,
    /// B4: `(seat, new anchor)` restored anchor-first - its rejoiner holds
    /// the anchor, so nothing re-pushes it over the group.
    pub(crate) anchor_first_seats: std::collections::HashSet<(String, String)>,
    /// Seats whose newest `Restored` block applied here with no re-key
    /// merged for it yet (`SeatSync::restore_unfinished`). Persisted.
    pub(crate) unfinished: std::collections::BTreeSet<String>,
    /// Seats whose re-key merged here before their `Restored` block did.
    /// Persisted.
    pub(crate) rekey_ahead: std::collections::BTreeSet<String>,
    /// Re-keys merged while that restore's card was open, by `(seat,
    /// anchor)`; `true` = it also cleared an older flag. Persisted.
    pub(crate) rekey_ahead_for: std::collections::BTreeMap<(String, String), bool>,
    /// Seats whose newest block a hedged re-key matched. Persisted.
    pub(crate) rekey_provisional: std::collections::BTreeSet<String>,
    /// `(seat, anchor)` of the restores whose re-key merged here, oldest
    /// first (C.10). Persisted.
    pub(crate) rekeyed_anchors: std::collections::VecDeque<(String, String)>,
    /// Restores this device's Welcome already held the re-key of: their
    /// blocks raise no flag. The coordinator's word, never C.10's proof.
    pub(crate) rekeyed_before_join: std::collections::BTreeMap<String, String>,
    /// Seat -> the re-keys its applied restores still owe here (C.10).
    /// Persisted.
    pub(crate) owed: std::collections::BTreeMap<String, OwedRekeys>,
    /// Seat -> what its last merged re-key changed, and whether the ratchet
    /// that merged it is queued to disk (C.10). Persisted once it is.
    pub(crate) merge_steps: std::collections::BTreeMap<String, Vec<(molt_core::DumpedMergeStep, bool)>>,
    /// Gap 22: the Welcome time of the restore being materialized.
    pub(crate) welcomed_at: Option<u64>,
    /// Seat -> the anchor of the `Restored` block this coordinator could not
    /// re-key for (`recover-interrupted:`). Persisted.
    pub(crate) interrupted: std::collections::BTreeMap<String, String>,
    /// Recoveries whose card the sweep dropped as dead, one per seat: not
    /// in flight (R3), but a reorg can still seal the card.
    pub(crate) swept: HashMap<String, chain::PendingRecovery>,
    /// D1: cards this node withdrew for a cancelled run, newest last
    /// (bounded). One that seals anyway is reported, never re-keyed.
    pub(crate) withdrawn: std::collections::VecDeque<(Vec<u64>, chain::PendingRecovery)>,
    /// Open restore card -> `(seat, consent)`. Persisted.
    pub(crate) restore_cards: BTreeMap<u64, (String, String)>,
    /// `(seat, consent)` of the restores withdrawn or declined here, never
    /// signed automatically again (bounded per seat). Persisted.
    pub(crate) refused_restores: Vec<(String, String)>,
    /// F2: `(seat, attempt, anchor, re-keyed at)` of the runs this node
    /// re-keyed for, newest last (bounded); memory only.
    pub(crate) rekeyed: std::collections::VecDeque<(String, String, String, u64)>,
    /// C.7: restores this node sealed whose device has not been heard since:
    /// a new run on the same link takes them over. Memory only, like tickets.
    pub(crate) relinkable: HashMap<String, chain::Relinkable>,
    /// The last spent marker per seat: its re-key may still lose a contest.
    pub(crate) relink_spent: HashMap<String, chain::Relinkable>,
    /// The newest re-key merged here and when (memory only).
    pub(crate) last_rekey: Option<(String, u64)>,
    /// Per run, its re-keys a contest rolled back before the Welcome left.
    pub(crate) rekeys_lost: HashMap<String, u32>,
    /// Test seam: called with this node's own re-key commit at each point
    /// a foreign commit may merge.
    #[cfg(test)]
    pub(crate) rekey_seam: Option<chain::RekeySeam>,
    /// C.2: seats whose sealed re-key waits for a reachable group.
    pub(crate) held_rekeys: std::collections::BTreeSet<String>,
    /// `(attempt, started)` of verified runs, newest last (bounded).
    pub(crate) run_started: std::collections::VecDeque<(String, u64)>,
    /// Seats heard since their newest re-key proof here: a later blockless
    /// re-key of theirs is no take-over (memory only; unknown = not heard).
    pub(crate) spoke_since_proof: std::collections::BTreeSet<String>,
    /// Why each held re-key last waited (logged once per change).
    pub(crate) rekey_waits: HashMap<String, &'static str>,
    /// Seats whose kept request came from disk: its ticket is a fingerprint.
    pub(crate) printed: std::collections::BTreeSet<String>,
    /// When a sealed report last went to a seat's waiting run.
    pub(crate) sealed_reports: HashMap<String, tokio::time::Instant>,
    /// D2: `(ticket, link)` of the links minted this session, newest last
    /// (bounded), so a link live again shows again. Never logged.
    pub(crate) links: std::collections::VecDeque<(String, String)>,
    /// Review R1-R4: runs seen per ticket, spent runs, minted tickets.
    pub(crate) attempts: chain::AttemptBook,
    /// The running rejoiner's quit: it withdraws its run, then ends.
    pub(crate) quit: Option<tokio::sync::oneshot::Sender<()>>,
    /// The running rejoiner saw its re-admission seal.
    pub(crate) readmitted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The running rejoiner asked for its card: a cancel may come too late.
    pub(crate) asked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Review R5: `(seat, anchor)` this node restored seal-first, and each
    /// unfinished restore's anchor re-pushes `(count, last)`; persisted.
    pub(crate) seal_first_seats: std::collections::HashSet<(String, String)>,
    pub(crate) repushes: BTreeMap<(String, String), (u32, u64)>,
    /// When this workspace's group runtime came up (presence clock).
    pub(crate) opened_at: u64,
    /// Replayed sends have a count but no last send time.
    pub(crate) reopened: Option<tokio::time::Instant>,
    /// Review R10: per seat, the newest own stamp of a frame it sent
    /// (bounded by the receipt time) - what the restore gate reads.
    pub(crate) frame_heard: HashMap<MemberId, u64>,
    /// Recovery tickets this node has minted and is still listening for — the
    /// spend-once guard. A ticket is inserted when a recovery link is minted and
    /// removed the moment a valid request spends it, so a replayed request on a
    /// live recovery queue finds a dead ticket and is dropped.
    pub(crate) tickets: HashMap<String, MemberId>,
    /// Members whose recovery re-key just completed and whose **mesh announce**
    /// the coordinator therefore expects on the recovery queue (dynamic mesh
    /// membership) — armed in `coordinator_rekey`, disarmed when the announce
    /// is handled. The recovery queue can never re-point any OTHER member's
    /// links.
    pub(crate) mesh_window: std::collections::HashSet<MemberId>,
    /// Per-member cooldown for mesh extensions (`member → now_secs of the
    /// last accepted announce`): folding a link in costs every peer a full
    /// supervisor teardown+rebuild+fsync, so a member re-announcing inside
    /// the window is ignored — one rotation per member per minute is ample,
    /// and it caps the churn a misbehaving member can inflict.
    pub(crate) mesh_extension_at: std::collections::HashMap<MemberId, u64>,
    /// The recovery twin of [`Self::ritual_material_sink`]: when set, the
    /// recovery link-mint hands the minted queue's transport handover out on
    /// this channel so a *second* engine can run the returning-member side.
    /// Only the two-instance recovery dev test installs it; a real mint reports
    /// the link to the operator instead.
    pub(crate) material_sink:
        Option<std::sync::mpsc::Sender<recovery::RecoveryMaterial>>,
    /// The running Nostr rejoiner task (N4b step 6e), the [`State::join_task`]
    /// twin — aborted on a restarted recovery, for the same two reasons.
    pub(crate) task: Option<tokio::task::JoinHandle<()>>,
    /// A separate incarnation counter for the **recovery** flow (an off-actor
    /// rejoin) — the twin of [`State::join_generation`].
    pub(crate) generation: u64,
    /// While a recovery is in flight: the parsed recovery link + the phrase
    /// the rejoin task runs with. `cmd_net_recover_sealed` re-derives the seat
    /// identity from the phrase (the ritual salts it with a workspace-id
    /// string, so it must NOT be re-derived from the member handle) and checks
    /// the served chain against the link. `None` outside a recovery.
    pub(crate) ctx: Option<(recovery::RecoveryInvite, zeroize::Zeroizing<String>)>,
    /// The **rejoiner's** transport slot — the twin of
    /// [`State::join_transport`]: the off-actor rejoin task parks a clone of
    /// its transport here (its `Arc` owns the re-established mesh queues'
    /// receive credentials), so `cmd_net_recover_sealed` can stand the runtime
    /// supervisor up over the recovered mesh. Replaced per `RecoverStart`.
    pub(crate) transport:
        std::sync::Arc<std::sync::Mutex<Option<molt_net::LoopbackTransport>>>,
}

/// The folded Memory base, kept across reads
/// (`docs_archive/memory/knowledge_base_scale.md` §4.1). A pure DERIVATION of the
/// applied logs: dropping it costs a refold, never a different tree.
pub(crate) struct WikiCache {
    /// The folded tree.
    pub(crate) tree: std::collections::BTreeMap<String, String>,
    /// How many patches APPLIED into it (`wiki_fold_with_rev`'s revision).
    pub(crate) rev: u64,
    /// Entries already folded from the legacy log / from the chain log —
    /// the concat order is legacy-then-chain, so an append extends the
    /// cache only while the OTHER half stands still.
    pub(crate) legacy: usize,
    /// See [`WikiCache::legacy`].
    pub(crate) chain: usize,
    /// The epoch the fold was taken under.
    pub(crate) epoch: u64,
    /// What each applied revision TOUCHED, in revision order (§4.11).
    /// It rides the cache so it is invalidated exactly when the tree is -
    /// one staleness story, not two - and `wiki_changes` then answers in
    /// O(entries since its `since_rev`) instead of a refold per call. It
    /// holds paths, never content, and a folded cut clears it.
    pub(crate) history: Vec<WikiRevChanges>,
    /// The folded base underneath (K6), if the republic has cut. The
    /// extension loop refolds whenever one appears, so this only ever
    /// changes with the whole cache.
    pub(crate) base: Option<String>,
    /// The revision the folded base itself stands at (A3): `rev` counts ON
    /// from here and `history` reaches back no further. `None` under a
    /// pre-A3 cut, whose folded-away revisions are unknowable.
    pub(crate) rev_at_cut: Option<u64>,
    /// The history below the cut, from the stamped cards, with its floor -
    /// parsed once per fold on the first read that needs it (§4.11).
    pub(crate) below_cut: Option<(Vec<WikiRevChanges>, u64)>,
}

/// What ONE applied revision touched (§4.11), as the fold derives it.
pub(crate) struct WikiRevChanges {
    /// The revision this patch produced.
    pub(crate) rev: u64,
    /// The proposal the applied entry came from (`None`: legacy data), so
    /// the revision can be stamped on its card.
    pub(crate) proposal: Option<u64>,
    /// One entry per file the patch named.
    pub(crate) items: Vec<WikiTouch>,
}

/// One file of one applied patch: the path as the patch LEFT it, what it
/// did, and - on a rename - where it came from. Coalescing across
/// revisions happens at read time, not here.
pub(crate) struct WikiTouch {
    /// The path the change left behind (the old path for a deletion).
    pub(crate) path: String,
    /// `"added"`, `"modified"`, `"deleted"` or `"renamed"`.
    pub(crate) kind: &'static str,
    /// The path a rename moved away from.
    pub(crate) from: Option<String>,
}

/// Both derived indexes over one folded base, as an off-actor build
/// hands them back (§4.5/§4.6). They are built together because they
/// parse the same documents: two tasks would parse the tree twice.
pub(crate) struct WikiIndexes {
    /// The link graph.
    pub(crate) graph: wiki_index::graph::WikiGraph,
    /// The full-text index.
    pub(crate) search: wiki_index::search::WikiSearch,
}

/// A pending `wiki_patch` proposal, parsed once (§4.2).
pub(crate) struct PendingPatch {
    /// The parsed files.
    pub(crate) files: Vec<molt_core::wiki_fold::PatchFile>,
    /// Every path they name, old side and new side.
    pub(crate) paths: std::collections::BTreeSet<String>,
}

pub(crate) struct State {
    pub(crate) config: GroupConfig,
    ev_tx: broadcast::Sender<Event>,
    /// Handle back into the actor's own queue (run tickers, net sink).
    /// Weak on purpose: the actor must stop once every *operator* handle
    /// is gone — its own self-reference must not keep it alive (demo peer
    /// engines rely on exactly this to terminate on mesh teardown).
    pub(crate) cmd_tx: mpsc::WeakSender<Envelope>,
    /// The chat log — typed, THE schema lives in [`molt_core::ChatMessage`].
    pub(crate) chat: Vec<ChatMessage>,
    /// Chat-bus id → position in [`State::chat`] — the O(1) lookup every
    /// id-addressed verb resolves through, and the wire's duplicate-id gate.
    /// Runtime state, NOT persisted: rebuilt on ingest/restore. It indexes
    /// the WHOLE log: legacy (nil-id) entries get their deterministic id
    /// synthesized at the ingest choke points (P4), so no message in state
    /// ever carries a nil id.
    pub(crate) chat_pos: HashMap<MessageId, usize>,
    pub(crate) reaction_seqs: std::collections::BTreeMap<MessageId, std::collections::BTreeMap<MemberId, (u64, u64)>>,
    /// B2 — the seat's own per-channel read cursors (channel storage key →
    /// message id hex), the WORKING copy of `prefs.read_cursors`: loaded at
    /// open (`adopt_read_cursors`), written through on every `MarkRead`.
    pub(crate) read_cursors: std::collections::BTreeMap<String, String>,
    /// The seat's forgotten threads (topic name → the newest message id at
    /// the time), the WORKING copy of `prefs.forgotten_threads`
    /// (`docs_archive/chat/chat_threads_lifecycle.md` D2).
    pub(crate) forgotten_threads: std::collections::BTreeMap<String, MessageId>,
    /// This workspace has physically dropped expired chat (WP4a compaction),
    /// so chat POSITIONS are no longer meaningful and a legacy index-addressed
    /// op must be ignored instead of mis-applied ([`State::chat_target`]).
    /// Persisted in the snapshot dump (`EngineStateDump::chat_pruned`) and
    /// sticky — an older, un-pruned snapshot never clears it.
    pub(crate) chat_pruned: bool,
    /// When the last log-compaction round ran (WP4a F8: one per day). 0 =
    /// none yet this session, so the first eligible tick runs one.
    pub(crate) compacted_at: u64,
    /// A due tick must not stack another snapshot behind a slow writer.
    pub(crate) compaction_task: Option<tokio::task::JoinHandle<()>>,
    /// `(F, effects waiting, fork open)` the frontends last saw ([`State::effects_tick`]).
    pub(crate) effects_seen: (u64, usize, bool),
    /// `(F, its waits)` while one effects pass runs: set and cleared by
    /// [`State::effects_pending`], so every part reads one `F`.
    pub(crate) finality_memo: std::cell::RefCell<Option<chain::finality::Finality>>,
    /// An own vote this command recorded is not yet synced to disk.
    pub(crate) vote_unsynced: bool,
    /// The writer's result for a decision with no Approved frame.
    pub(crate) vote_snapshot: Option<tokio::sync::oneshot::Receiver<bool>>,
    /// The highest `F` this seat reached on its branch and that block's
    /// id: `F` never reads below it while the block is held (§7.5).
    pub(crate) final_reached: std::cell::RefCell<Option<(u64, String)>>,
    /// While that block is lost: the highest held block shown as final.
    pub(crate) final_below: std::cell::RefCell<Option<(u64, String)>>,
    /// Whether the stored reached `F` is loaded: no write before.
    pub(crate) final_loaded: std::cell::Cell<bool>,
    /// The writer has not taken it yet; retried on the delivery tick.
    final_unsaved: std::cell::Cell<bool>,
    /// Per sender, how many of its chat messages compaction dropped — the
    /// carry-forward that keeps synthesized legacy ids stable across a prune
    /// ([`molt_core::EngineStateDump::chat_pruned_counts`]).
    pub(crate) chat_pruned_counts: std::collections::BTreeMap<MemberId, u64>,
    /// The P6 parking buffer: wire reactions/deletes/file-removes whose
    /// target message has not arrived yet (cross-sender ordering is not
    /// guaranteed), drained when the `Chat` lands. Bounded; runtime-only —
    /// never persisted, a restart loses parked refs (ephemerality is fine).
    pub(crate) parked: chat::ParkedRefs,
    /// Wire decision lines: the id lookup and the lines held until decided.
    pub(crate) decision_lines: net::DecisionLines,
    /// Each seat's own reports: build and head (`status.seats[]`).
    pub(crate) seat_reports: net::SeatReports,
    pub(crate) files: FilePlane,
    /// The GUI's last published rendering claim (`gui_over_mcp.md`):
    /// written only by `Command::UiPublish` (the window's live mirror),
    /// read back over `read_ui_state`. `None` = no window published yet.
    pub(crate) ui_state: Option<molt_core::UiSnapshot>,
    /// Applied transition log per gated surface: `(proposal id, payload)`
    /// pairs — one source for the payload and its origin, so the snapshot's
    /// parallel id track can never drift. `None` = origin unknown (restored
    /// from a pre-id dump).
    pub(crate) applied: HashMap<Surface, Vec<(Option<u64>, Value)>>,
    /// The folded Memory base, cached across reads (§4.1). Never persisted,
    /// never consensus input — a keystone pins it equal to a fresh fold.
    pub(crate) wiki_cache: Option<WikiCache>,
    /// The folded boards, cached across reads like the wiki.
    pub(crate) board_cache: Option<board::BoardCache>,
    /// The task marks (§4.5); in the dump, never in a checkpoint.
    pub(crate) board_marks: molt_core::board_marks::BoardMarks,
    /// The highest `n` this seat marked with.
    pub(crate) own_mark_n: u64,
    /// This node sent or received a mark once (one-way).
    pub(crate) marks_live: bool,
    /// Bumped whenever the Memory projection changes in a way an APPEND
    /// cannot describe: a wholesale rebuild, a blob swap, a restore, a
    /// close. The cache extends itself only while this stands still.
    pub(crate) applied_epoch: u64,
    /// Pending `wiki_patch` proposals, parsed once (§4.2). A CACHE: a miss
    /// costs a parse, never a wrong verdict — the walk's candidate list
    /// always comes from `proposals`.
    pub(crate) wiki_pending: HashMap<u64, PendingPatch>,
    /// The link graph over the folded base (§4.5). Built on first use and
    /// updated per applied patch; like every index here it is a pure
    /// derivation, so dropping it costs a rebuild and nothing else.
    pub(crate) wiki_graph: Option<wiki_index::graph::WikiGraph>,
    /// The epoch [`State::wiki_graph`] was built under.
    pub(crate) wiki_graph_epoch: u64,
    /// Paths whose documents changed since the graph last resolved.
    pub(crate) wiki_graph_dirty: std::collections::BTreeSet<String>,
    /// The full-text index over the folded base (§4.6). RAM only: an index
    /// of the wiki IS the wiki, so it never lies beside the sealed
    /// workspace.
    pub(crate) wiki_search: Option<wiki_index::search::WikiSearch>,
    /// The epoch [`State::wiki_search`] was built under.
    pub(crate) wiki_search_epoch: u64,
    /// Paths whose documents changed since the index last committed.
    pub(crate) wiki_search_dirty: std::collections::BTreeSet<String>,
    /// The epoch an OFF-ACTOR index build is running under, if any - the
    /// in-flight guard, so N reads spawn one build and not N
    /// (`docs_archive/memory/knowledge_base_scale.md` §4.5/§4.6).
    pub(crate) wiki_index_building: Option<u64>,
    /// Where an off-actor build parks its result. Neither index type is
    /// serializable, so the artefacts ride a shared slot and the internal
    /// command carries only the epoch they were built under - the
    /// `restore_staging` idiom.
    pub(crate) wiki_index_staging: std::sync::Arc<std::sync::Mutex<Option<WikiIndexes>>>,
    /// `ontology.yaml` as the current base carries it, read once per base.
    pub(crate) ontology: Option<wiki_index::ontology::Cache>,
    /// Meaning search: the model folder's check, the model, the section
    /// vectors (`wiki_meaning.rs`).
    pub(crate) meaning: wiki_meaning::Meaning,
    /// Every known proposal — stored as the schema type
    /// ([`molt_core::ProposalRecord`]), so snapshots need no conversion.
    pub(crate) proposals: HashMap<u64, ProposalRecord>,
    pub(crate) next_id: u64,
    /// Decided cards dropped with their discussion: never reopened.
    pub(crate) retired: std::collections::BTreeSet<u64>,
    /// The next event seq (strictly monotonic per workspace; reset on close).
    pub(crate) next_seq: u64,
    /// Identity of the open workspace, from its genesis event (None = no
    /// workspace open; the demo `GroupConfig` fills in).
    pub(crate) replica: Option<ReplicaState>,
    /// This node's identity signing key for the open workspace, loaded from the
    /// sealed `transport.state` (set at founding/join). Signs governance
    /// approvals for the persistent chain; `None` when no chain-aware workspace
    /// is open (or a pre-chain workspace).
    pub(crate) identity_sk: Option<molt_storage::SigningKey>,
    /// This seat's vault seed (plan 1.3.2), loaded beside
    /// [`State::identity_sk`]; `None` outside a vault republic, or where it
    /// is missing (a holder then fails closed).
    pub(crate) vault_seed: Option<zeroize::Zeroizing<[u8; 32]>>,
    /// Vault receipts, complaints and reveals of the open workspace.
    pub(crate) vault_rx: vault::receipts::ReceiptRuntime,
    vault_rotation_tick: Option<(String, u64)>,
    vault_rotation_cursor: usize,
    /// The open workspace's transport discriminator, from its sealed
    /// `transport.state`. Read FIRST wherever the two shapes diverge — a
    /// Nostr republic carries no queue creds or mesh links by design, not by
    /// damage (N4 §7.5).
    pub(crate) transport_kind: Option<molt_core::TransportKind>,
    /// The open workspace's Nostr transport material, adopted alongside
    /// [`State::identity_sk`] at founding/join and at every reopen.
    ///
    /// `None` on a legacy/loopback workspace, and on a Nostr one whose secret
    /// is missing or malformed — the two are distinguished by
    /// [`State::transport_kind`], because "this is not a Nostr republic" and
    /// "this IS one but its transport secret did not load" are different
    /// faults and must not share a refusal.
    pub(crate) nostr: Option<NostrTransport>,
    /// The public half of `nostr.sk`, cached beside the secret it came from.
    pub(crate) device_pk: std::sync::Mutex<Option<(zeroize::Zeroizing<Vec<u8>>, String)>>,
    /// The vault test seams the handle reaches (never a `Command`).
    pub(crate) vault_seams: std::sync::Arc<net::vault_payload::VaultSeams>,
    /// The purse run's test seams (never a `Command`).
    pub(crate) wallet_seams: std::sync::Arc<wallet_run::WalletSeams>,
    /// B3 test seam: the restore gates' activity window, `u64::MAX` = the
    /// production default.
    pub(crate) seat_active: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Lossy-network test seam (never a `Command`).
    pub(crate) drop_seam: std::sync::Arc<net::DropSeam>,
    /// B4 test seam: coordinate every recovery seal-first, as an older
    /// build does.
    pub(crate) seal_first: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Test seam: the majority rule off for this node's foundings.
    pub(crate) minority_seam: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The sealing lock's test seams (never a `Command`).
    pub(crate) lock_seams: std::sync::Arc<chain::LockSeams>,
    /// The MCP log ([`mcp_log`]).
    pub(crate) mcp_log: SharedMcpLog,
    pub(crate) mcp_keys: SharedMcpKeys,
    /// MCP endpoints that listen now.
    pub(crate) mcp_ports: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) door: tokio::sync::watch::Sender<Door>,
    /// The bytes of the call that runs now.
    pub(crate) beside: Option<consulate::files::Slot>,
    /// The open republic and the log stamp of its opening: what a shared
    /// support dump may take from the log.
    pub(crate) active_since: (molt_core::WorkspaceId, String),
    /// Grant answers and asks of the open workspace (vault plan S4).
    pub(crate) vault_grants: vault::grant::GrantRuntime,
    /// The kind-445 group runtime of an open Nostr workspace (N5.2), with the
    /// wakeup its outbox reads. `None` on a legacy/queue workspace, and on a
    /// Nostr one whose MLS group or relay set did not come up.
    pub(crate) group_net: Option<GroupNet>,
    /// Open proposals' wire sizes for `status.oversize_proposals`.
    pub(crate) wire_sizes: proposals::WireSizes,
    /// The live ratchet of a runtime stopped because no relay is dialable
    /// any more; the runtime resumes on it, never on a stale disk copy.
    pub(crate) group_mls_parked: Option<std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>>,
    pub(crate) delivery: DeliveryState,
    pub(crate) recovery: RecoveryState,
    pub(crate) chain: ChainProjection,
    pub(crate) presence: PresenceState,
    /// The wake hook's triggers, coalescing and task timer (§6.1).
    pub(crate) wake: wake::WakeState,
    /// The open workspace's board draft; the store keeps it sealed.
    pub(crate) board_draft: String,
    /// The open workspace's wiki draft; the store keeps it sealed.
    pub(crate) wiki_draft: String,
    /// Are clearnet relays activated for THIS session? Runtime-only **on
    /// purpose** — it is never persisted, so every start re-arms the gate and
    /// no clearnet packet leaves before the user acts again
    /// (`docs_archive/transport/relay_pool.md` §3). Onion relays are unaffected.
    pub(crate) clearnet_session: bool,
    /// This engine's dialable relay set, carried by every dialer it hands
    /// out (`dialer_for`); per engine, so engines sharing a process share
    /// nothing.
    pub(crate) relay_gate: molt_net::dial::RelayGateKeeper,
    /// The relay probes in flight, oldest first: a revoke, remove or
    /// switch-off empties a probe's keeper, it stops dialing and its verdict
    /// confirms nothing.
    pub(crate) probe_gates: Vec<RelayProbe>,
    /// Relay confirmations whose probe verdict has not landed yet
    /// (`cmd_relay_confirm` → async probe → `cmd_net_relay_probed`).
    /// Founding and joining REFUSE while this is non-empty: minting invites
    /// (or gating a link) from a pool the operator just changed silently
    /// dropped the relay they had consented to seconds earlier (observed
    /// 2026-08-16 — the "invites went stale" note fired right after the
    /// ritual opened). Every probe path is timeout-bounded, so an entry
    /// always clears.
    pub(crate) pending_relay_confirms: std::collections::HashSet<String>,
    /// Recovery phrases of session-only entries (no directory to read the
    /// device-sealed seed from); a stored workspace's phrase is read from
    /// disk on demand ([`Command::RevealSeed`]), never held here.
    pub(crate) seeds: std::collections::HashMap<WorkspaceId, String>,
    /// Generation of the newest backup-bucket listing request
    /// ([`molt_core::Command::NetListBackups`]): bumped per request and on a
    /// backup-target settings change, so a stale off-actor result can never
    /// overwrite a newer table (last-REQUEST wins, not last arrival).
    pub(crate) s3_list_gen: u64,
    /// Generation of the newest Tor connectivity probe
    /// ([`molt_core::Command::NetTestTor`]): bumped per request and on an
    /// anonymity settings change, so a probe still in flight can never land
    /// as a verdict about a configuration it did not test.
    pub(crate) tor_test_gen: u64,
    /// Workspaces with a backup upload task in flight (story 12): the
    /// ticker never spawns a second task for one while its first is out,
    /// and Done/Failed clear the mark. Runtime-only.
    pub(crate) backup_inflight: std::collections::HashSet<WorkspaceId>,
    /// Last CONFIRMED upload timestamp per workspace, in memory (runtime-
    /// only). Stamped on `NetBackupDone` and consulted as a fallback in the
    /// ticker's due-check + label re-aging, so a `prefs.last_backup` that
    /// could not be persisted (read-only dir) does not trigger a full-blob
    /// re-upload every minute forever (review finding).
    pub(crate) backup_last_done: std::collections::HashMap<WorkspaceId, u64>,
    /// When the backup ticker last found the bucket copy current
    /// (backup-clock seconds), and at which target. Runtime-only.
    pub(crate) backup_last_checked: std::collections::HashMap<WorkspaceId, (u64, String)>,
    /// Test seam: seconds the backup ticker's clock runs ahead.
    pub(crate) backup_skew: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Workspaces whose last backup failed in a way a retry cannot heal (a
    /// damaged purse keys file): the ticker waits out the hold. Runtime-only.
    pub(crate) backup_hold: std::collections::HashMap<WorkspaceId, crate::backup::BackupHold>,
    /// The purse's daemon height and waiting consents. Runtime-only.
    pub(crate) purse: wallet::PurseRt,
    /// The open workspace's store for content from outside.
    pub(crate) ext: ext_store::ExtRuntime,
    /// The book whose frame is next.
    pub(crate) ext_turn: usize,
    /// The bots' book.
    pub(crate) ext_bots: ext_store::ExtRuntime<ext_store::bots::Bots>,
    /// What the chain says of the bots, for the head it was read at.
    pub(crate) bots_door: ext_store::bots::Door,
    pub(crate) bots_lists_read: std::cell::RefCell<std::collections::BTreeMap<molt_net::ext_frames::Hash, ext_store::bots::ListRead>>,
    pub(crate) bots_ground: std::cell::RefCell<Option<std::sync::Arc<ext_store::bots::Ground>>>,
    /// This seat's part in the open workspace's DAO key.
    pub(crate) dao: diplomacy::DaoRt,
    /// The open workspace's partners.
    pub(crate) dip: diplomacy::DipRt,
    /// The open workspace's `consulate/keys.state`.
    pub(crate) consulate_keys: consulate::keys::KeysRuntime,
    /// The last REAL bucket listing's objects (None until one succeeded, and
    /// cleared with it). Kept so the orphan classification can be re-run
    /// against the CURRENT workspace list when it changes (a deleted
    /// workspace's copies must surface as restorable orphans without a fresh
    /// network round — field bug 2026-08-24).
    pub(crate) backup_listing: Option<Vec<molt_core::BackupObject>>,
    /// Restore incarnation (story 13): bumped per `RestoreStart`/cancel so
    /// a superseded task's late progress/staged/failed reports are dropped.
    pub(crate) restore_generation: u64,
    /// The in-flight restore fetch+stage task (aborted on cancel — the
    /// download is inbound-only, so abort is safe).
    pub(crate) restore_task: Option<tokio::task::JoinHandle<()>>,
    /// The slot the restore task parks its staged blob in
    /// (`lifecycles.rs::restore_task` → `cmd_net_restore_staged`): the
    /// staging handle never rides a Command — a forged internal command
    /// without a really-staged blob can materialize nothing. Replaced per
    /// restore incarnation.
    pub(crate) restore_staging:
        std::sync::Arc<std::sync::Mutex<Option<molt_storage::import::ImportStaging>>>,
    /// The collision policy of the restore in flight (design P2).
    pub(crate) restore_replace: bool,
    /// The workspace a successful restore materialized — what
    /// `RestoreFinish` opens (detached).
    pub(crate) restored_id: Option<WorkspaceId>,
    /// The open workspace's storage writer (None = nothing open, or a
    /// session-only workspace on a storage-less engine).
    pub(crate) active: Option<ActiveStorage>,
    /// The transport runtime: the open workspace's real mesh supervisor
    /// (T2), or — on the [`State::demo_mesh`] test seam only — the demo
    /// loopback mesh. `None` in every other context (production runs no
    /// transport without an open, mesh-backed workspace).
    pub(crate) net: Option<net::NetRuntime>,
    /// The founding-ritual runtime (present only while a founding is in
    /// flight — the workspace does not exist yet).
    pub(crate) net_ritual: Option<founding::RitualRuntime>,
    /// Whether THIS ritual already published its `Seal` 445. `maybe_seal` is
    /// reachable from two call sites, and a second Seal would both
    /// double-report and advance the MLS ratchet past the snapshot
    /// `finalize_founding` takes. Reset with the ritual.
    pub(crate) seal_published: bool,
    /// Ends the genesis re-publish of the republic founded here once its
    /// workspace is left.
    pub(crate) genesis_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Seats not yet heard in the running group since the founding here;
    /// the genesis re-publish ends once none is left.
    pub(crate) genesis_unheard: std::collections::BTreeSet<MemberId>,
    /// Dropped peer proposals already reported (`from:why`), so a re-served
    /// card notifies once.
    pub(crate) dropped_noted: std::collections::HashSet<String>,
    /// Seal signatures collected so far this ritual (founder first at
    /// finalize).
    pub(crate) ritual_attestations: Vec<molt_core::RosterAttestation>,
    /// When set, the founding ritual does NOT spawn simulated members;
    /// instead it hands the per-seat [`founding::InviteMaterial`] out on
    /// this channel so a *second* engine instance runs the member side.
    /// Only the two-instance dev test installs this.
    pub(crate) ritual_material_sink:
        Option<std::sync::mpsc::Sender<Vec<founding::InviteMaterial>>>,
    /// Offline **test seam only** ([`__spawn_sim_founding`]): found over the
    /// loopback hub with simulated members. The product never sets it — a
    /// production founding fails honestly until N4's Nostr transport lands;
    /// this keeps the founder-side sealing a fast, deterministic, offline test.
    pub(crate) ritual_sim: bool,
    /// Loopback demo-mesh **test seam only** ([`__spawn_demo_mesh`]): when
    /// set, a session-only context (and a workspace flagged
    /// `prefs.simulated_members`) runs the roster's other members as
    /// loopback peers with canned-reply brains. The product never sets it —
    /// a production engine spawns no fake peers, in no context; the flag in
    /// the prefs stays parsed but inert.
    pub(crate) demo_mesh: bool,
    /// Reopen **test seam only** ([`__spawn_with_reopen_transport`]): resume a
    /// persisted mesh over THIS transport. Lets the loopback tests drive a
    /// literal hard-kill + reopen of a full engine (their hub survives in the
    /// test, like a real server would). The product never sets it — and until
    /// N4's Nostr transport lands, a production reopen has no transport to
    /// rebuild, so a mesh-bearing workspace opens honestly detached.
    pub(crate) reopen_seam: Option<molt_net::LoopbackTransport>,
    /// Opt-in: after sealing, the founder runs the post-founding **mesh
    /// bootstrap** over the star (exchanges [`molt_net::mesh::MeshAnnounce`]s
    /// with the members, assembles the direct mesh, persists it). Off by
    /// default so the existing seal-only paths are byte-for-byte unchanged; the
    /// two-instance loopback test turns it on.
    pub(crate) ritual_bootstrap: bool,
    /// While a founder bootstrap is in flight: its ritual `generation`, the
    /// **founded workspace id** it will persist the mesh into, and the channel
    /// feeding members' [`Command::NetMeshAnnounced`] ciphertext into the
    /// off-actor bootstrap task. The id binds the eventual persist to the exact
    /// workspace, so a late bootstrap can never overwrite a workspace the
    /// operator has since switched to. `None` outside a bootstrap.
    pub(crate) founder_mesh_in: Option<FounderMeshIn>,
    /// The founder keeps a clone of the ritual transport across its mesh
    /// bootstrap so the runtime supervisor can reuse it once the mesh is
    /// assembled (on the loopback hub the queues can't be reconstructed).
    /// Consumed when the real net is built (`NetMeshReady`); cleared on
    /// teardown.
    pub(crate) runtime_transport: Option<molt_net::LoopbackTransport>,
    /// The **joiner's** equivalent: the off-actor join task hands its ritual
    /// transport (which owns the bootstrap queues' receive credentials) back
    /// through this slot just before it reports `NetJoinSealed`, so the runtime
    /// supervisor reuses the same instance. A fresh per-join `Arc` (replaced in
    /// `cmd_join_start`) isolates a stale task's late fill from a new join.
    pub(crate) join_transport: std::sync::Arc<std::sync::Mutex<Option<molt_net::LoopbackTransport>>>,
    /// The running Nostr member-join task (N4a) — aborted on cancel or on a
    /// restarted join (its generation-guarded commands would be dropped
    /// anyway; aborting also releases its relay sockets).
    pub(crate) join_task: Option<tokio::task::JoinHandle<()>>,
    /// Ends the running join task politely: it tells the founder, then stops.
    pub(crate) join_quit: Option<oneshot::Sender<()>>,
    pub(crate) farewells: Farewells,
    /// Monotonic mesh/ritual-incarnation counter: `Net*` commands carry
    /// the generation of the runtime that sent them, and commands from a
    /// torn-down runtime are dropped (a delivery queued behind a workspace
    /// switch must not land in the new context's log).
    pub(crate) net_generation: u64,
    /// Scope counter for the **open workspace** (bumped by
    /// `reset_workspace_state`, i.e. on every workspace switch/close). The
    /// recovery recv loops and mesh-extension tasks are scoped to the open
    /// workspace, NOT to a mesh incarnation: a mesh-extension REBUILD bumps
    /// `net_generation` mid-recovery and must not orphan an outstanding
    /// recovery link or a concurrent extension — only a workspace switch may.
    pub(crate) net_scope: u64,
    /// A separate incarnation counter for the **join** flow (an off-actor
    /// join, possibly long-running). Kept apart from `net_generation` so a
    /// concurrent founding/mesh change can neither be mistaken for a stale
    /// join nor silently drop a live one.
    pub(crate) join_generation: u64,
    /// The channel the off-actor join task waits on for the joiner's charter
    /// ratification (`JoinConfirmCharter` sends `true`; cancel drops it). Set
    /// while a join is paused at the ratification step, else `None`.
    pub(crate) join_confirm: Option<mpsc::Sender<bool>>,
    /// The joiner's phrase-backup gate (`seed_backup_confirmation.md` ❻½):
    /// the member task blocks on the paired receiver after ratifying;
    /// `cmd_confirm_seed_backup` releases it. Dropped on invalidation, so a
    /// torn-down join ends the wait.
    pub(crate) join_backup: Option<mpsc::Sender<bool>>,
    /// Whether workspaces persist to disk at all ([`spawn`] = false).
    pub(crate) persist: bool,
    /// The shared app/session state (screen, language, settings, …).
    pub(crate) session: SessionView,
    /// The config file owner (None = no persistence: tests, ephemeral nodes).
    pub(crate) store: Option<ConfigStoreHandle>,
    /// The settings the node booted with — restart-required keys are flagged
    /// by comparing the current session against this snapshot.
    pub(crate) boot_settings: molt_core::SessionSettings,
    /// The reply channel of the command currently in [`State::handle`].
    /// A handler that cannot answer synchronously (`ReadUploadBytes` reads
    /// and re-hashes off the actor) TAKES it and sends from its task; the
    /// actor loop sends only while the slot is still occupied.
    pub(crate) deferred_reply: Option<oneshot::Sender<Result<Reply, MoltError>>>,
    /// The operator a running [`Command::AsOperator`] names on the chat
    /// message it posts.
    pub(crate) chat_operator: Option<molt_core::ChatOperator>,
    /// The check of text from outside.
    pub(crate) check: check::verdict::Checks,
    /// Who gave the running command.
    pub(crate) caller: Caller,
    /// The key it came with, for what runs later.
    pub(crate) by: Option<Admission>,
}

impl State {
    /// Keep a farewell send reachable for [`WalletHandle::drain_farewells`].
    pub(crate) fn farewell(&self, task: tokio::task::JoinHandle<()>) {
        if let Ok(mut f) = self.farewells.lock() {
            f.retain(|t| !t.is_finished());
            f.push(task);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        config: GroupConfig,
        session: SessionView,
        ev_tx: broadcast::Sender<Event>,
        cmd_tx: mpsc::Sender<Envelope>,
        store: Option<ConfigStoreHandle>,
        persist: bool,
        net: Option<net::NetRuntime>,
    ) -> Self {
        let mut applied = HashMap::new();
        for s in Surface::ALL {
            applied.insert(s, Vec::new());
        }
        let boot_settings = session.settings.clone();
        State {
            config,
            ev_tx,
            cmd_tx: cmd_tx.downgrade(),
            chat: Vec::new(),
            chat_pos: HashMap::new(),
            reaction_seqs: Default::default(),
            read_cursors: std::collections::BTreeMap::new(),
            forgotten_threads: std::collections::BTreeMap::new(),
            chat_pruned: false,
            chat_pruned_counts: std::collections::BTreeMap::new(),
            compacted_at: 0,
            compaction_task: None,
            effects_seen: (0, 0, false),
            finality_memo: std::cell::RefCell::new(None),
            vote_unsynced: false,
            vote_snapshot: None,
            final_reached: std::cell::RefCell::new(None),
            final_below: std::cell::RefCell::new(None),
            final_loaded: std::cell::Cell::new(false),
            final_unsaved: std::cell::Cell::new(false),
            parked: chat::ParkedRefs::new(),
            decision_lines: net::DecisionLines::default(),
            seat_reports: net::SeatReports::default(),
            files: FilePlane {
                wiki_base_fetch: None,
                wiki_base_next_try: 0,
                wiki_base_fetching: None,
                base_fetch_logged: None,
                base_progress: HashMap::new(),
                base_wanted_by: HashMap::new(),
                vault: crate::net::vault_payload::VaultPlane::default(),
                vault_base: crate::net::vault_base::VaultBasePlane::default(),
                share_paths: HashMap::new(),
                share_stamps: HashMap::new(),
                downloads: HashMap::new(),
                dl_samples: HashMap::new(),
                download_writers: Default::default(),
                mirror_writers: Default::default(),
                dl_cancel: HashMap::new(),
                serve_remote: HashMap::new(),
                serving_sent: Vec::new(),
                await_mirror: HashMap::new(),
                serve_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
                series: HashMap::new(),
                pending: HashMap::new(),
                serving: std::collections::HashSet::new(),
                fetches: Vec::new(),
                announced: HashMap::new(),
                mirror: molt_core::MirrorState::default(),
                mirror_decl_sent: 0,
                mirror_status_sent: 0,
                mirror_status_due: false,
                mirror_status_last: Vec::new(),
                mirror_who_answered: 0,
                mirror_who_asked: false,
                mirror_decl_due: false,
                caps_at: HashMap::new(),
                caps_forgotten: HashMap::new(),
                mirror_caps_ask_at: 0,
                mirror_caps_backoff: 0,
                mirror_fetches: HashMap::new(),
                mirror_pending: HashMap::new(),
                mirror_planned_at: 0,
                mirror_orphans: HashMap::new(),
                wants_heard: HashMap::new(),
                piece_wants: HashMap::new(),
                mirror_quota_noted: false,
                mirror_progress: HashMap::new(),
                mirror_pages: HashMap::new(),
                mirror_failed: HashMap::new(),
            },
            ui_state: None,
            applied,
            wiki_cache: None,
            board_cache: None,
            board_marks: molt_core::board_marks::BoardMarks::new(),
            own_mark_n: 0,
            marks_live: false,
            applied_epoch: 0,
            wiki_pending: HashMap::new(),
            wiki_graph: None,
            wiki_graph_epoch: 0,
            wiki_graph_dirty: std::collections::BTreeSet::new(),
            wiki_search: None,
            wiki_search_epoch: 0,
            wiki_search_dirty: std::collections::BTreeSet::new(),
            wiki_index_building: None,
            ontology: None,
            wiki_index_staging: std::sync::Arc::new(std::sync::Mutex::new(None)),
            meaning: wiki_meaning::Meaning::default(),
            proposals: HashMap::new(),
            next_id: 1,
            retired: std::collections::BTreeSet::new(),
            next_seq: 1,
            replica: None,
            identity_sk: None,
            vault_seed: None,
            vault_rx: vault::receipts::ReceiptRuntime::default(),
            vault_rotation_tick: None,
            vault_rotation_cursor: 0,
            transport_kind: None,
            nostr: None,
            device_pk: std::sync::Mutex::new(None),
            vault_seams: std::sync::Arc::default(),
            wallet_seams: std::sync::Arc::default(),
            seat_active: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX)),
            drop_seam: std::sync::Arc::default(),
            seal_first: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            minority_seam: std::sync::Arc::default(),
            lock_seams: std::sync::Arc::default(),
            mcp_log: std::sync::Arc::default(),
            mcp_keys: SharedMcpKeys::default(),
            mcp_ports: std::sync::Arc::default(),
            door: tokio::sync::watch::Sender::new(Door::default()),
            beside: None,
            vault_grants: vault::grant::GrantRuntime::default(),
            group_net: None,
            wire_sizes: proposals::WireSizes::default(),
            group_mls_parked: None,
            delivery: DeliveryState::default(),
            recovery: RecoveryState {
                inboxes: Vec::new(),
                seat_inbox: None,
                rekey_deliveries: Vec::new(),
                rekey_welcomes: Vec::new(),
                owed_wait_since: None,
                owed_held_since: HashMap::new(),
                unsolicited_cooldown: std::collections::HashMap::new(),
                held_approvals: std::collections::BTreeSet::new(),
                held_seals: std::collections::BTreeSet::new(),
                overrides: std::collections::BTreeMap::new(),
                override_tickets: std::collections::BTreeSet::new(),
                welcomed_at: None,
                pending: HashMap::new(),
                rejoiner_caps: std::collections::VecDeque::new(),
                anchor_first: HashMap::new(),
                spent_tickets: std::collections::HashSet::new(),
                anchor_first_seats: std::collections::HashSet::new(),
                unfinished: std::collections::BTreeSet::new(),
                rekey_ahead: std::collections::BTreeSet::new(),
                rekey_ahead_for: std::collections::BTreeMap::new(),
                rekey_provisional: std::collections::BTreeSet::new(),
                rekeyed_anchors: std::collections::VecDeque::new(),
                rekeyed_before_join: std::collections::BTreeMap::new(),
                owed: std::collections::BTreeMap::new(),
                merge_steps: std::collections::BTreeMap::new(),
                interrupted: std::collections::BTreeMap::new(),
                swept: HashMap::new(),
                withdrawn: std::collections::VecDeque::new(),
                rekeyed: std::collections::VecDeque::new(),
                relinkable: HashMap::new(),
                relink_spent: HashMap::new(),
                last_rekey: None,
                rekeys_lost: HashMap::new(),
                #[cfg(test)]
                rekey_seam: None,
                held_rekeys: std::collections::BTreeSet::new(),
                sealed_reports: HashMap::new(),
                printed: std::collections::BTreeSet::new(),
                rekey_waits: HashMap::new(),
                spoke_since_proof: std::collections::BTreeSet::new(),
                run_started: std::collections::VecDeque::new(),
                restore_cards: BTreeMap::new(),
                refused_restores: Vec::new(),
                links: std::collections::VecDeque::new(),
                attempts: chain::AttemptBook::default(),
                quit: None,
                settle: HashMap::new(),
                readmitted: std::sync::Arc::default(),
                asked: std::sync::Arc::default(),
                seal_first_seats: std::collections::HashSet::new(),
                repushes: BTreeMap::new(),
                opened_at: 0,
                reopened: None,
                frame_heard: HashMap::new(),
                tickets: HashMap::new(),
                mesh_window: std::collections::HashSet::new(),
                mesh_extension_at: std::collections::HashMap::new(),
                material_sink: None,
                task: None,
                generation: 0,
                ctx: None,
                transport: std::sync::Arc::new(std::sync::Mutex::new(None)),
            },
            chain: ChainProjection::default(),
            presence: PresenceState::default(),
            wake: wake::WakeState::default(),
            board_draft: String::new(),
            wiki_draft: String::new(),
            // the STORED decision is what a fresh process starts from
            // (ADR-0004 amendment): an operator who acknowledged clearnet
            // exposure is not asked again on every restart
            clearnet_session: session.settings.clearnet_relays_enabled,
            relay_gate: molt_net::dial::RelayGateKeeper::default(),
            probe_gates: Vec::new(),
            pending_relay_confirms: std::collections::HashSet::new(),
            seeds: std::collections::HashMap::new(),
            s3_list_gen: 0,
            tor_test_gen: 0,
            backup_inflight: std::collections::HashSet::new(),
            backup_last_done: std::collections::HashMap::new(),
            backup_last_checked: std::collections::HashMap::new(),
            backup_skew: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            backup_hold: std::collections::HashMap::new(),
            purse: wallet::PurseRt::default(),
            ext: Default::default(),
            ext_turn: 0,
            ext_bots: Default::default(),
            bots_door: Default::default(),
            bots_lists_read: Default::default(),
            bots_ground: Default::default(),
            dao: Default::default(),
            dip: Default::default(),
            consulate_keys: Default::default(),
            backup_listing: None,
            restore_generation: 0,
            restore_task: None,
            restore_staging: std::sync::Arc::new(std::sync::Mutex::new(None)),
            restore_replace: false,
            restored_id: None,
            active: None,
            net,
            net_ritual: None,
            seal_published: false,
            genesis_stop: None,
            genesis_unheard: std::collections::BTreeSet::new(),
            dropped_noted: std::collections::HashSet::new(),
            ritual_attestations: Vec::new(),
            ritual_material_sink: None,
            ritual_sim: false,
            demo_mesh: false,
            reopen_seam: None,
            ritual_bootstrap: false,
            founder_mesh_in: None,
            runtime_transport: None,
            join_transport: std::sync::Arc::new(std::sync::Mutex::new(None)),
            join_task: None,
            join_quit: None,
            farewells: Farewells::default(),
            net_generation: 0,
            net_scope: 0,
            join_generation: 0,
            join_confirm: None,
            join_backup: None,
            persist,
            session,
            store,
            boot_settings,
            active_since: (String::new(), String::new()),
            deferred_reply: None,
            chat_operator: None,
            check: check::verdict::Checks::default(),
            caller: Caller::Internal,
            by: None,
        }
    }

    /// The acting member: the open workspace's identity, else the boot group.
    pub(crate) fn member(&self) -> MemberId {
        self.replica
            .as_ref()
            .map(|r| r.member.clone())
            .unwrap_or_else(|| self.config.member.clone())
    }

    /// The presence clock: seconds since the unix epoch — the shared
    /// [`now_secs`] clock, unless a test pinned [`PresenceState::clock_override`].
    /// Every presence stamp, aging pass and activity-trio read runs on
    /// THIS accessor so tests can age pills deterministically.
    pub(crate) fn presence_now(&self) -> u64 {
        self.presence.clock_override.unwrap_or_else(now_secs)
    }

    /// The 0/1/2 presence pill for one member of the open workspace - the
    /// single derivation every surface shares ([`net::pill_state`]; the
    /// presence tick writes the very same answer onto the pills).
    pub(crate) fn presence_of(&self, member: &str, last_seen: u64, now: u64) -> u8 {
        net::pill_state(
            &self.member(),
            &self.delivery.unreachable,
            self.nostr.is_some(),
            member,
            last_seen,
            now,
        )
    }

    /// The member roster: the open workspace's, else the boot group's.
    pub(crate) fn roster(&self) -> Vec<MemberId> {
        self.replica
            .as_ref()
            .map(|r| r.roster.clone())
            .unwrap_or_else(|| self.config.members.clone())
    }

    /// The open workspace's content-derived republic id (empty when no
    /// chain-aware workspace is open) — the salt `approval_bytes` needs.
    pub(crate) fn republic_id(&self) -> String {
        self.replica
            .as_ref()
            .map(|r| r.republic_id.clone())
            .unwrap_or_default()
    }

    pub(crate) fn emit(&self, ev: Event) {
        // Ignore "no subscribers" — events are best-effort fan-out.
        let _ = self.ev_tx.send(ev);
    }

    /// Announce a session change with the given reach (run tickers use their
    /// narrow scope so mirrors can skip repainting everything at 90 ms).
    pub(crate) fn emit_session(&self, scope: SessionScope) {
        self.emit(Event::SessionChanged { scope });
    }

    /// Subscribe to the actor's event stream — unit tests observe which
    /// commands actually push a session (e.g. the presence push contract).
    #[cfg(test)]
    pub(crate) fn subscribe_events(&self) -> broadcast::Receiver<Event> {
        self.ev_tx.subscribe()
    }

    pub(crate) fn minority_ok(&self) -> bool {
        self.minority_seam.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A chain republic founded before the majority rule (2m <= n).
    pub(crate) fn below_majority(&self) -> bool {
        self.is_chain_governed()
            && self.replica.as_ref().is_some_and(|r| {
                !molt_core::majority::threshold_is_majority(
                    r.rule_m,
                    u8::try_from(self.roster().len()).unwrap_or(u8::MAX),
                )
            })
    }

    pub(crate) fn threshold(&self) -> usize {
        self.replica
            .as_ref()
            .map(|r| usize::from(r.rule_m))
            .unwrap_or(self.config.threshold)
            .max(1)
    }

    /// Dispatch one command to its module.
    fn handle(&mut self, cmd: Command) -> Result<Reply, MoltError> {
        let out = self.dispatch(cmd).map(|reply| self.hide_shares(reply));
        self.settle_consulate_keys();
        out
    }

    fn dispatch(&mut self, cmd: Command) -> Result<Reply, MoltError> {
        if needs_the_group(&cmd) || chain::branch::stopped_when_abandoned(&cmd) {
            if let Some(e) = self.seat_stop_error() {
                return Err(e);
            }
        }
        if self.branch_abandoned() && chain::branch::stopped_when_abandoned(&cmd) {
            return Err(MoltError::Branch(chain::branch::ABANDONED.to_string()));
        }
        match cmd {
            Command::AsOperator { operator, inner } => self.cmd_as_operator(operator, *inner),
            // chat.rs
            Command::Chat {
                body,
                quote,
                channel,
            } => self.cmd_chat(body, quote, channel),
            Command::ThreadClose { name } => self.cmd_thread_op(name, molt_core::ThreadOp::Close),
            Command::ThreadReopen { name } => self.cmd_thread_op(name, molt_core::ThreadOp::Reopen),
            Command::ThreadForget { name } => self.cmd_thread_forget(name),
            Command::ReactChat { id, emoji } => self.cmd_react_chat(id, emoji),
            Command::MarkRead { ids } => {
                let r = self.cmd_mark_read(ids);
                if r.is_ok() {
                    self.wake.pokes.clear();
                }
                r
            }
            Command::DeleteChat { id } => self.cmd_delete_chat(id),
            Command::ShareFile { path, channel } => self.cmd_share_file(path, channel),
            Command::DownloadFile { id, dest } => self.cmd_download_file(id, dest),
            Command::CancelDownload { id } => self.cmd_cancel_download(id),
            Command::RemoveFile { id } => self.cmd_remove_file(id),
            Command::MarkChannelRead { channel, up_to, read_mark } => {
                let r = self.mark_channel_rows(channel, up_to, read_mark);
                if r.is_ok() {
                    self.wake.pokes.clear();
                }
                r
            }
            Command::ClearNotice => {
                self.session.notice = String::new();
                self.emit_session(SessionScope::Full);
                Ok(Reply::Ack)
            }
            Command::Poke { member } => self.cmd_poke(member),
            Command::NetVoteRefused { proposal, by, head } => {
                self.cmd_net_vote_refused(proposal, &by, head)
            }
            Command::NetPoked {
                from,
                to,
                generation,
            } => {
                // the MESH generation, like every other supervisor-sourced
                // command (the sink carries `net_generation`, not the
                // workspace scope) — a torn-down mesh's late nudge is dropped
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.receive_poke(&from, &to);
                Ok(Reply::Ack)
            }
            // the FETCH's own scope, like every other off-actor file task
            Command::NetWikiBaseFetched { bytes, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_wiki_base_fetched(bytes)
            }
            Command::NetWikiBaseFailed { reason, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_wiki_base_failed(&reason)
            }
            Command::NetGapWanted { from, of, seqs, range, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_gap_wanted(&from, &of, seqs, range);
                Ok(Reply::Ack)
            }
            Command::NetGapAnswered { from, to, resent, gone, listing, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                if let Some((after, through, own)) = listing {
                    self.cmd_net_gap_listed(&from, &to, after, through, own);
                }
                self.cmd_net_gap_answered(from, to, resent, gone);
                Ok(Reply::Ack)
            }
            Command::NetPieceWanted { from, id, ranges, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_piece_wanted(&from, id, ranges)
            }
            Command::NetPieceWantSend { id, ranges, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_piece_want_send(id, ranges)
            }
            Command::ReadMirror => Ok(Reply::Mirror(Box::new(self.mirror_view()))),
            Command::SetMirror { on, quota_bytes } => self.cmd_set_mirror(on, quota_bytes),
            Command::SetMirrorDir { path } => self.cmd_set_mirror_dir(path),
            Command::NetMirrorDecl { from, on, quota, rev, caps, at, build, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_mirror_decl(&from, on, quota, rev, caps, at, &build)
            }
            Command::NetMirrorStatus { from, holds, serving, gen, page, pages, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                if page == 0 {
                    self.note_remote_serving(&from, serving);
                }
                self.cmd_net_mirror_status(&from, holds, gen, page, pages)
            }
            Command::NetMirrorWho { from, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_mirror_who(&from)
            }
            Command::NetMirrorProgress { id, held, bytes, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_mirror_progress(id, held, bytes)
            }
            Command::NetMirrorDone { id, ok, reason, bytes, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_mirror_done(id, ok, reason, bytes)
            }
            Command::SetWakeCommand { command } => self.cmd_set_wake_command(command),
            Command::TestWake { command } => self.cmd_test_wake(command),
            Command::ReadActions => Ok(Reply::Actions { actions: self.read_actions() }),
            Command::SetNodePosture { posture } => self.cmd_set_node_posture(posture),
            // file-transfer task feedback (engine-internal, scope-guarded)
            Command::NetFileShared {
                name,
                size,
                kind,
                modified,
                checksum,
                path,
                channel,
                id,
                generation,
                key_b64,
                pieces,
                root,
            } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_file_shared(
                    name,
                    size,
                    kind,
                    modified,
                    checksum,
                    path,
                    channel,
                    id,
                    (key_b64, pieces, root),
                )
            }
            Command::NetFileShareFailed {
                name,
                reason,
                channel: _,
                generation,
            } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_file_share_failed(name, reason)
            }
            Command::NetFileRequestReady { id, ct, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_file_request_ready(id, ct)
            }
            Command::NetFileProgress {
                id,
                transferred,
                total,
                held,
                of,
                generation,
            } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.note_download_progress(id, transferred, total, held, of);
                Ok(Reply::Ack)
            }
            Command::NetFileVerifying { id, generation } => {
                if !self.net_scope_current(generation) || !self.download_running(&id) {
                    return Ok(Reply::Ack);
                }
                self.set_download_phase(id, molt_core::TransferPhase::Verifying);
                Ok(Reply::Ack)
            }
            Command::NetFileDone { id, path, generation } => {
                if !self.net_scope_current(generation) || !self.download_running(&id) {
                    return Ok(Reply::Ack);
                }
                let secs = self.files.downloads.get(&id).map_or(0, |d| crate::now_secs().saturating_sub(d.since));
                tracing::info!(%id, secs, "download done");
                self.files.dl_cancel.remove(&id);
                // the landed bytes hashed to the share: remember the copy
                // by CONTENT, so a restart still finds it (§3.2, Q5)
                self.register_local_copy(id, &path);
                self.set_download_phase(id, molt_core::TransferPhase::Done { path });
                Ok(Reply::Ack)
            }
            Command::NetFileFailed { id, reason, generation } => {
                if !self.net_scope_current(generation) || !self.download_running(&id) {
                    return Ok(Reply::Ack);
                }
                tracing::warn!(%id, code = crate::transfer::failure_code(&reason), reason = %reason, "download failed");
                self.files.dl_cancel.remove(&id);
                // relay plane: a failed fetch invalidates the cached stamp
                // (the series may be pruned or sealed under a foreign
                // epoch) — the NEXT attempt asks fresh via FileWanted and
                // the sharer's repeated-want rule re-publishes (review
                // 2026-08-10: the stale stamp made every retry replay the
                // same dead window)
                self.files.series.remove(&id);
                self.files.pending.remove(&id);
                self.set_download_phase(id, molt_core::TransferPhase::Failed { reason });
                Ok(Reply::Ack)
            }
            Command::NetFileSeriesPublished { id, at, generation } => {
                self.cmd_net_file_series_published(id, at, generation)
            }

            // proposals.rs
            Command::Propose { surface, payload } => {
                let op = payload.get("op").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
                let out = self.cmd_propose(surface, payload);
                match &out {
                    Ok(Reply::Proposed { id, .. }) => {
                        tracing::info!(id = id.0, surface = ?surface, op = %op, "proposal sent");
                    }
                    Err(e) => tracing::warn!(surface = ?surface, op = %op, error = %e, "proposal refused"),
                    Ok(_) => {}
                }
                out
            }
            Command::Approve { proposal, note } => self.cmd_approve(proposal, note),
            Command::Decline { proposal, note } => self.cmd_decline(proposal, note),
            Command::Withdraw { proposal, note } => self.cmd_withdraw(proposal, note),
            Command::ReadState { surface, channel, view } => {
                // the view key is shared vocabulary (`Surface::views`, the
                // same list `select_view` validates against) PLUS chat's
                // read-only slices (`CHAT_READ_SLICES` — a read axis, not a
                // nav view); an unknown key must error, never silently read
                // the wrong window
                if let Some(v) = &view {
                    let nav = surface.views().iter().any(|(k, _)| k == v);
                    let slice = surface == Surface::Chat
                        && molt_core::CHAT_READ_SLICES.contains(&v.as_str());
                    if !nav && !slice {
                        return Err(MoltError::UnknownView(surface, v.clone()));
                    }
                }
                // the fold is the Memory read's whole cost: warm the cache
                // here, where the borrow is mutable (§4.1)
                if surface == Surface::Memory {
                    self.refresh_wiki_cache();
                }
                if surface == Surface::Quests {
                    self.refresh_board_cache();
                }
                // task chat titles read the board
                if surface == Surface::Chat {
                    self.refresh_board_fold();
                }
                let snap = self.snapshot(surface, channel, view.as_deref());
                // retrieval IS the reading: the chat messages just handed
                // out get the same honest receipts the GUI sends when it
                // renders them (State::receipt_returned_chat)
                self.receipt_returned_chat(&snap);
                // only the agent's unread read answers a poke: the GUI
                // mirror re-reads the chat on every push
                if surface == Surface::Chat && view.as_deref() == Some("unread") {
                    self.wake.pokes.clear();
                }
                Ok(Reply::State(snap))
            }
            Command::ProposeCheckpoint => self.cmd_propose_checkpoint(),
            Command::ListProposals {
                filter,
                limit,
                cursor,
                with_texts,
                surface,
            } => {
                self.refresh_board_cache();
                Ok(self.cmd_list_proposals(filter, limit, cursor, with_texts, surface))
            }
            Command::ReadProposal { id } => {
                self.refresh_board_cache();
                self.cmd_read_proposal(id)
            }
            Command::Status => Ok(Reply::Status(self.status())),
            Command::ReadMembers => Ok(Reply::Members { members: self.members_view() }),
            Command::ReadUploads => Ok(Reply::Uploads { uploads: self.uploads_shown() }),
            Command::ResolveUpload { checksum } => self.cmd_resolve_upload(&checksum),
            Command::ReadUploadBytes { checksum, cap } => self.cmd_read_upload_bytes(checksum, cap),
            Command::UiPublish { snapshot } => {
                self.ui_state = Some(snapshot);
                Ok(Reply::Ack)
            }
            Command::ReadUiState => Ok(Reply::UiState { snapshot: self.ui_state_shown() }),
            Command::UiAction { action } => self.cmd_ui_action(action),
            Command::ReadChain => self.cmd_read_chain(),
            Command::BranchStatus => self.cmd_branch_status(),
            Command::ChainCompare { samples } => self.cmd_chain_compare(samples),
            Command::EvidenceOffer { member } => self.cmd_evidence_offer(&member),
            Command::EvidenceAdopt { member } => self.cmd_evidence_adopt(&member),
            Command::EvidenceDismiss { member } => self.cmd_evidence_dismiss(&member),
            Command::NetEvidencePart { sender, republic_id, offer, index, total, data } => {
                self.cmd_net_evidence_part(&sender, &republic_id, &offer, (index, total), data)
            }
            Command::NetEvidenceWant { sender, republic_id, offer, missing } => {
                self.cmd_net_evidence_want(&sender, &republic_id, &offer, &missing)
            }
            Command::NetEvidenceSent { member, offer, sent, total, error } => {
                self.cmd_net_evidence_sent(&member, &offer, sent, total, &error)
            }
            Command::BranchExport { dest, passphrase } => self.cmd_branch_export(&dest, passphrase),
            Command::BranchImport { path, passphrase } => self.cmd_branch_import(&path, passphrase),
            Command::ChooseBranch { base_height, tip_hash, amnesia_ack } => {
                self.cmd_choose_branch(base_height, &tip_hash, amnesia_ack)
            }
            Command::ApproveBranch { id, dropped_digest, amnesia_ack } => {
                self.cmd_approve_branch(id.0, &dropped_digest, amnesia_ack)
            }
            Command::NetBranchExported { dest, error } => self.cmd_net_branch_exported(&dest, &error),
            Command::NetBranchLoaded { bundle, error } => self.cmd_net_branch_loaded(&bundle, &error),
            Command::WikiList {
                prefix,
                cursor,
                limit,
            } => self.cmd_wiki_list(prefix, cursor, limit),
            Command::WikiGet { path } => self.cmd_wiki_get(path),
            Command::NetWikiIndexReady { epoch } => self.cmd_net_wiki_index_ready(epoch),
            Command::WikiModels => self.cmd_wiki_models(),
            Command::NetWikiModel { generation, loading } => self.cmd_net_wiki_model(generation, loading),
            Command::NetWikiVectorsReady { epoch, generation } => {
                self.cmd_net_wiki_vectors_ready(epoch, generation)
            }
            Command::WikiChanges {
                since_rev,
                limit,
                cursor,
            } => self.cmd_wiki_changes(since_rev, limit, cursor),
            Command::WikiHealth { limit } => self.cmd_wiki_health(limit),
            Command::WikiEdit {
                edits,
                dry_run,
                allow_warnings,
                supersedes,
                repair_links,
            } => self.cmd_wiki_edit(edits, dry_run, &allow_warnings, supersedes, repair_links),
            Command::WikiResolve { name } => self.cmd_wiki_resolve(name),
            Command::WikiProps => self.cmd_wiki_props(),
            Command::WikiLinks {
                path,
                direction,
                predicate,
                limit,
                cursor,
            } => self.cmd_wiki_links(path, direction, predicate, limit, cursor),
            Command::WikiNeighbors {
                path,
                depth,
                limit,
                predicate,
                direction,
                transitive,
            } => self.cmd_wiki_neighbors(path, depth, limit, predicate, direction, transitive),
            Command::WikiSearch {
                query,
                tags,
                kind,
                folder,
                props,
                limit,
                cursor,
                options,
            } => self.cmd_wiki_search(query, tags, kind, folder, props, limit, cursor, options),
            Command::ReadMcpLog { group, tool, limit, since_seq, before_seq } => {
                let limit = match limit {
                    0 => usize::MAX,
                    n => usize::try_from(n).unwrap_or(usize::MAX),
                };
                let read = self
                    .mcp_log
                    .lock()
                    .map(|log| log.read(group, tool.as_deref(), since_seq, before_seq, limit))
                    .unwrap_or_default();
                Ok(Reply::McpLog {
                    entries: read.entries,
                    dropped: read.dropped,
                    oldest_read: read.oldest_read,
                    oldest_seat: read.oldest_seat,
                    oldest_checker: read.oldest_checker,
                })
            }
            Command::WikiRead { item, max_bytes } => self.cmd_wiki_read(vec![item], max_bytes, false),
            Command::WikiReadMany { items, max_bytes } => self.cmd_wiki_read(items, max_bytes, true),

            // net/ (engine-internal, sent by the node's own supervisor)
            Command::NetDelivered {
                from,
                envelope,
                generation,
            } => self.cmd_net_delivered(from, envelope, generation),
            Command::NetPeerSeen { member, generation } => {
                self.cmd_net_peer_seen(member, generation)
            }
            Command::NetPeerChainSeq { from, seq, generation } => self.cmd_net_peer_chain_seq(from, seq, generation),
            Command::NetPeerRekeyed { member, generation } => {
                self.cmd_net_peer_rekeyed(member, generation)
            }
            Command::NetEvicted { by, generation } => self.cmd_net_evicted(by, generation),
            Command::NetSendFailed {
                member,
                reason,
                generation,
            } => self.cmd_net_send_failed(member, reason, generation),
            Command::NetResendHeld { owed, generation } => self.cmd_net_resend_held(owed, generation),
            Command::NetAckFloors { floors, pinning, generation } => {
                self.cmd_net_ack_floors(floors, pinning, generation)
            }
            Command::NetLinkUp { member, generation } => {
                self.cmd_net_link_up(member, generation)
            }
            Command::NetLinkDown {
                member,
                reason,
                generation,
            } => self.cmd_net_link_down(member, reason, generation),
            Command::NetSendOk { member, generation } => {
                self.cmd_net_send_ok(member, generation)
            }
            Command::NetPresenceTick => self.cmd_net_presence_tick(),
            Command::NetDeliveryTick => self.cmd_net_delivery_tick(),
            Command::NetWelcomeRelease { member, commit } => self.cmd_net_welcome_release(&member, &commit),
            Command::NetWelcomeDelivered { member, commit } => self.cmd_net_welcome_delivered(&member, &commit),

            // session.rs
            Command::ReadSession => {
                self.note_writer_progress();
                // the relay pool's DERIVED state is computed here, at the one
                // place a session view leaves the actor, so it can never go
                // stale against `settings.relays` / the session's clearnet lock
                let mut view = self.session.clone();
                view.relays = molt_core::relay::pool_status(
                    &self.session.settings.relays,
                    self.clearnet_session,
                );
                view.clearnet_session = self.clearnet_session;
                view.effects_wait = self.effects_wait();
                view.wiki_search = self.wiki_search_view();
                Ok(Reply::Session(Box::new(view)))
            }
            Command::RelayAdd { url } => self.cmd_relay_add(url),
            Command::RelayRemove { url } => self.cmd_relay_remove(url),
            Command::RelayMove { url, up } => self.cmd_relay_move(url, up),
            Command::RelayConfirm { url, accept_clearnet } => {
                self.cmd_relay_confirm(url, accept_clearnet)
            }
            Command::RelayRevoke { url } => self.cmd_relay_revoke(url),
            Command::RelayProbe { url } => self.cmd_relay_probe(url),
            Command::NetRelayProbed { url, error, unreachable, confirm } => {
                self.cmd_net_relay_probed(url, error, unreachable, confirm)
            }
            Command::RelayClearnetSession { unlock } => self.cmd_relay_clearnet_session(unlock),
            Command::Navigate { screen } => self.cmd_navigate(screen),
            Command::SelectSurface { surface } => self.cmd_select_surface(surface),
            Command::SelectView { surface, view } => self.cmd_select_view(surface, view),
            Command::SetLanguage { lang } => self.cmd_set_language(lang),
            Command::SetTheme { theme } => self.cmd_set_theme(theme),
            Command::SetFonts { app, nav, editor } => self.cmd_set_fonts(app, nav, editor),
            Command::SetReadReceipts { enabled } => self.cmd_set_read_receipts(enabled),
            Command::SetDiscussionGroup { kind, open } => self.cmd_set_discussion_group(&kind, open),
            Command::SaveSettings { settings } => self.cmd_save_settings(settings),
            Command::PatchSettings { patch } => self.cmd_patch_settings(patch),
            Command::ReloadSettings {
                settings,
                language,
                theme,
            } => self.cmd_reload_settings(settings, language, theme),
            Command::ConfigNotice { notice } => self.cmd_config_notice(notice),
            Command::OpenWorkspace { id } => self.cmd_open_workspace(id),
            Command::CloseWorkspace => self.cmd_close_workspace(),
            Command::DeleteWorkspace { id } => self.cmd_delete_workspace(id),
            Command::RevealSeed { id } => self.cmd_reveal_seed(&id),
            Command::EncryptWorkspace { id, phrase } => self.cmd_encrypt_workspace(id, phrase),
            Command::DecryptWorkspace { id, phrase } => self.cmd_decrypt_workspace(id, phrase),
            Command::SetWorkspaceBackup { id, enabled } => {
                self.cmd_set_workspace_backup(id, enabled)
            }
            Command::ExportWorkspace { id, dest, passphrase } => {
                self.cmd_export_workspace(id, dest, passphrase)
            }
            Command::NetExportDone { id, dest, bytes, skipped } => {
                self.cmd_net_export_done(id, dest, bytes, skipped)
            }
            Command::NetExportFailed { id, error } => self.cmd_net_export_failed(id, error),
            Command::WikiExport { dest, proof } => self.cmd_wiki_export(dest, proof),
            Command::NetWikiExportDone { dest, files, bytes, skipped } => {
                self.cmd_net_wiki_export_done(dest, files, bytes, skipped)
            }
            Command::NetWikiExportFailed { error } => self.cmd_net_wiki_export_failed(error),
            Command::FilesExport { dest } => self.cmd_files_export(dest),
            Command::NetFilesExportDone { dest, files, bytes, failed } => {
                self.cmd_net_files_export_done(dest, files, bytes, failed)
            }
            Command::NetFilesExportFailed { error } => self.cmd_net_files_export_failed(error),

            // backup.rs (story 12: the auto-backup ticker + manual trigger)
            Command::BackupNow { id } => self.cmd_backup_now(id),
            Command::BackupFetch { id } => self.cmd_backup_fetch(id),
            Command::NetBackupFetched { id, error } => self.cmd_net_backup_fetched(id, error),
            Command::BackupTick => self.cmd_backup_tick(),
            Command::NetBackupDone {
                id,
                ts,
                object,
                bytes,
                prune_error,
                quota_error,
                fingerprint,
                target,
                unchanged,
            } => self.cmd_net_backup_done(
                id,
                backup::Upload { ts, object, bytes, prune_error, quota_error, fingerprint, target, unchanged },
            ),
            Command::NetBackupFailed { id, error, hold } => self.cmd_net_backup_failed(id, error, hold),

            // lifecycles.rs
            Command::RestoreStart {
                way,
                target,
                secret,
                replace,
            } => self.cmd_restore_start(way, target, secret, replace),
            Command::NetRestoreProgress {
                pct,
                line,
                generation,
            } => self.cmd_net_restore_progress(pct, line, generation),
            Command::NetRestoreStaged { generation } => self.cmd_net_restore_staged(generation),
            Command::NetRestoreFailed { error, generation } => {
                self.cmd_net_restore_failed(error, generation)
            }
            Command::RestoreCancel => self.cmd_restore_cancel(),
            Command::RestoreFinish => self.cmd_restore_finish(),
            Command::CreateStart {
                name,
                member,
                threshold,
                members,
                relays,
            } => self.cmd_create_start(name, member, threshold, members, relays),
            Command::CreatePropose {
                name,
                agenda,
                features,
            } => self.cmd_create_propose(name, agenda, features),
            Command::CreateCancel => self.cmd_create_cancel(),
            Command::CreateFinish => self.cmd_create_finish(),
            Command::NetJoinRequested {
                seat,
                member,
                identity_pk,
                nostr_pk,
                proof,
                reply,
                sender_npub,
                key_package,
                relays,
                vault_pk,
                caps,
                generation,
            } => self.cmd_net_join_requested(
                seat,
                member,
                identity_pk,
                nostr_pk,
                proof,
                reply,
                sender_npub,
                key_package,
                relays,
                vault_pk,
                caps,
                generation,
            ),
            Command::NetSealSigned {
                seat,
                sig,
                from,
                generation,
            } => self.cmd_net_seal_signed(seat, sig, from, generation),
            Command::ConfirmSeedBackup { phrase } => self.cmd_confirm_seed_backup(&phrase),
            Command::WikiDraftSave { draft } => self.cmd_wiki_draft_save(draft),
            Command::WikiDraftLoad => self.cmd_wiki_draft_load(),
            Command::BoardDraftSave { draft, workspace } => self.cmd_board_draft_save(draft, &workspace),
            Command::MarkTask { task, mark } => self.cmd_mark_task(task, mark),
            Command::BoardDraftLoad => self.cmd_board_draft_load(),
            Command::BoardTaskChat { task } => self.cmd_board_task_chat(task),
            Command::BoardPreview { payload } => self.cmd_board_preview(payload),
            // vault/
            Command::VaultSeal { name, kind, text } => self.cmd_vault_seal(name, kind, text),
            Command::VaultReseal { secret_id } => self.cmd_vault_reseal(secret_id),
            Command::VaultGrant { secret_id, reader } => self.cmd_vault_grant(secret_id, reader),
            Command::VaultRead { secret_id } => self.cmd_vault_read(secret_id),
            Command::ReleaseEffects => self.cmd_release_effects(),
            // consulate/
            Command::ConsulateKeys => self.cmd_consulate_keys(),
            Command::ConsulateKeyCreate { desc, limits } => self.cmd_consulate_key_create(&desc, limits),
            Command::ConsulateKeyEdit { key, desc, limits } => self.cmd_consulate_key_edit(&key, desc, limits),
            Command::ConsulateKeyRenew { key, overlap_secs } => self.cmd_consulate_key_renew(&key, overlap_secs),
            Command::ConsulateKeyRevoke { key } => self.cmd_consulate_key_revoke(&key),
            Command::ConsulateKeyReveal { key } => self.cmd_consulate_key_reveal(&key),
            Command::ConsulateSettings { limits, retention_secs } => self.cmd_consulate_settings(limits, retention_secs),
            Command::ConsulateMode { value } => self.cmd_consulate_mode(value),
            Command::DiplomacyContacts => self.cmd_diplomacy_contacts(),
            Command::ReadExternalFile { store, id, version, sha256, cap } => self.cmd_read_external_file(store, &id, version.as_deref(), &sha256, cap),
            Command::ReadPartnerLogo { peer } => self.cmd_read_partner_logo(&peer),
            Command::DiplomacyLinkCreate => self.cmd_diplomacy_link_create(),
            Command::DiplomacyLinkImport { link } => self.cmd_diplomacy_link_import(&link),
            Command::DiplomacyContactPropose { draft, fingerprint, name, relays, rev } => {
                self.cmd_diplomacy_contact_propose(&draft, &fingerprint, name, relays, rev)
            }
            Command::DiplomacyProfile { name, desc, logo } => self.cmd_diplomacy_profile(name, desc, logo),
            Command::DiplomacyMode { value } => self.cmd_diplomacy_mode(value),
            Command::DiplomacyKeyInit { reason } => self.cmd_diplomacy_key_init(reason),
            Command::DiplomacyKeyRestart { confirm } => self.cmd_diplomacy_key_restart(confirm),
            Command::DiplomacyMessage { peer, text, json, files, reply_to } => self.dip_message_with(peer, text, json, files, reply_to.as_deref()),
            Command::DiplomacyLimit { peer, bytes } => self.cmd_diplomacy_limit(peer, bytes),
            Command::DiplomacyCancel { id } => self.cmd_diplomacy_cancel(id),
            Command::DiplomacySeparate { peer, history } => self.cmd_diplomacy_separate(peer, history),
            Command::DiplomacyPurge { peer } => self.cmd_diplomacy_purge(peer),
            Command::DiplomacyList { folder, peer, search, oldest_first, around, page } => {
                self.cmd_diplomacy_list(&diplomacy::Listing { folder, peer, search, oldest_first, around, page })
            }
            Command::DiplomacyRead { id } => self.cmd_diplomacy_read(&id),
            Command::NetDipMail { mailbox, envelope, scope } => self.cmd_net_dip_mail(&mailbox, &envelope, scope),
            Command::NetDipRead { mailbox, at, scope } => self.cmd_net_dip_read(mailbox, at, scope),
            Command::NetDipDue { peer, root, scope } => self.cmd_net_dip_due(&peer, &root, scope),
            Command::NetDipSent { peer, root, k, ok, scope } => self.cmd_net_dip_sent(&peer, &root, k, ok, scope),
            Command::ConsulateList { query } => self.cmd_consulate_list(&query),
            Command::ConsulateRead { id } => self.cmd_consulate_read(&id),
            Command::CheckNext => self.cmd_check_next(),
            Command::CheckSubmit { store, id, digest, result } => self.cmd_check_submit(store, &id, &digest, result),
            Command::CheckRelease { store, id, beside } => self.cmd_check_release(store, &id, beside.as_deref()),
            Command::NetCheckKept => {
                self.check_settle(false);
                Ok(Reply::Ack)
            }
            Command::CheckAgain { store, id, beside } => self.cmd_check_again(store, &id, beside.as_deref()),
            Command::TestCheck { command } => self.cmd_test_check(command),
            Command::ConsulateThread { request } => self.cmd_consulate_thread(&request),
            Command::ConsulateAnswer { request, role, text, json, files } => self.cmd_consulate_answer(request, role, text, json, files),
            Command::ConsulateDiscard { request } => self.cmd_consulate_discard(request),
            Command::ConsulateSend { key, about, text, json, files } => self.cmd_consulate_send(key, about, text, json, files),
            Command::ExternalFileAdd { store, to, path, name, mime } => self.cmd_external_file_add(store, &to, &path, name, mime),
            Command::ExternalFileSave { store, id, version, sha256, dest } => self.cmd_external_file_save(store, &id, version.as_deref(), &sha256, dest),
            Command::NetExternalFile { store, ticket, kept } => self.cmd_net_external_file(store, ticket, kept),
            Command::ConsulateBots => self.cmd_consulate_bots(),
            Command::ConsulateBotCreate { provider, account, name, machine } => {
                self.cmd_consulate_bot_create(&provider, &account, &name, machine)
            }
            Command::ConsulateBotEdit { bot, name, state, machine } => self.cmd_consulate_bot_edit(&bot, name, state, machine),
            Command::ConsulateInviteCreate { bot, valid_secs, second_vote, limits } => {
                self.cmd_consulate_invite_create(&bot, valid_secs, second_vote, limits)
            }
            Command::ConsulateCustomersAdd { bot, addresses, people } => self.cmd_consulate_customers_add(&bot, &addresses, &people),
            Command::ConsulateCustomersImport { bot, path } => self.cmd_consulate_customers_import(&bot, &path),
            Command::ConsulateInviteReveal { invite } => self.cmd_consulate_invite_reveal(&invite),
            Command::ConsulateInviteEnd { invite } => self.cmd_consulate_invite_end(&invite),
            Command::ConsulateCustomers { bot, after, search } => {
                self.cmd_consulate_customers(bot.as_deref(), after.as_deref(), &search)
            }
            Command::ConsulateCustomer { customer } => self.cmd_consulate_customer(&customer),
            Command::ConsulateCustomerSet { customer, state, limits } => self.cmd_consulate_customer_set(&customer, state, limits),
            Command::ConsulateHold { customer, secs } => self.cmd_consulate_hold(&customer, secs),
            Command::ConsulateNote { customer, text } => self.cmd_consulate_note(&customer, &text),
            Command::ConsulateReply { customer, closes, text, files, valid_secs } => {
                self.cmd_consulate_reply(&customer, &closes, text, files, valid_secs)
            }
            Command::ConsulateExternal(call) => self.cmd_consulate_external(&call),
            Command::NetVaultPayloadFetched { hash, bytes, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_vault_payload_fetched(hash, bytes)
            }
            Command::NetVaultPayloadFailed { hash, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_vault_payload_failed(hash)
            }
            Command::NetVaultBaseFetched { bytes, generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_vault_base_fetched(bytes)
            }
            Command::NetVaultBaseFailed { generation } => {
                if !self.net_scope_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_vault_base_failed()
            }
            Command::NetVaultReceipt { from, secret_id, verdict, rev, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_vault_receipt(&from, secret_id, verdict, rev)
            }
            Command::NetVaultReveal { from, secret_id, holder, share, ikm, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_vault_reveal(&from, secret_id, holder, share, ikm)
            }
            Command::NetVaultResp { from, grant_id, enc, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_vault_resp(&from, grant_id, enc)
            }
            Command::NetVaultRotation { from, secret_id, body, generation } => {
                if self.net_generation_current(generation) {
                    vault::rotation::receive(self, &from, &secret_id, &body);
                }
                Ok(Reply::Ack)
            }
            Command::NetVaultAsk { from, grant_id, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_vault_ask(&from, grant_id)
            }
            Command::NetBackupConfirmed {
                seat,
                sig,
                from,
                generation,
            } => self.cmd_net_backup_confirmed(seat, sig, from, generation),
            // wallet.rs
            Command::WalletInit => self.cmd_wallet_init(),
            Command::WalletConsent { accept } => self.cmd_wallet_consent(accept),
            Command::WalletRetry => self.cmd_wallet_retry(),
            Command::WalletAcknowledgeLoss => self.cmd_wallet_acknowledge_loss(),
            Command::NetWalletProbe { height, error, generation } => {
                self.cmd_net_wallet_probe(height, error, generation)
            }
            Command::NetWalletFrame { from, body, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_wallet_frame(&from, &body.0)
            }
            Command::NetExtFrame { from, body, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_ext_frame(&from, &body.0)
            }
            Command::NetDipFrame { from, body, at, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_dip_frame(&from, &body.0, at)
            }
            Command::NetWalletStatus { from, status, init, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_wallet_status(&from, status, init)
            }
            Command::NetWalletViewAnswer { from, view, generation } => {
                if !self.net_generation_current(generation) {
                    return Ok(Reply::Ack);
                }
                self.cmd_net_wallet_view_answer(&from, &view.0)
            }
            Command::NetWalletScan { scan_height, daemon_height, paused, error, connected, state, generation } => {
                self.cmd_net_wallet_scan(crate::wallet_scan::ScanReport {
                    scan_height,
                    daemon_height,
                    paused,
                    error,
                    connected,
                    state: state.0.clone(),
                    generation,
                })
            }
            Command::RecoverInviteStart { member, override_hold } => {
                self.cmd_recover_invite_start(member, override_hold)
            }
            Command::OverrideRestoreHold { proposal } => self.cmd_override_restore_hold(proposal),
            Command::ResyncSeat { member, give_up } => self.cmd_resync_seat(member, give_up),
            Command::RecoverStart { link, phrase, relays } => {
                self.cmd_recover_start(link, phrase, relays)
            }
            Command::RecoverCancel => self.cmd_recover_cancel(),
            Command::NetRecoverSealed {
                member,
                chain,
                mls,
                mesh,
                nostr_sk,
                rotation_seed,
                founded_ts,
                block_v2,
                rekeyed,
                generation,
            } => self.cmd_net_recover_sealed(
                member,
                chain,
                mls,
                mesh,
                nostr_sk,
                rotation_seed,
                founded_ts,
                block_v2,
                rekeyed,
                generation,
            ),
            Command::NetRecoverFailed { error, generation } => {
                self.cmd_net_recover_failed(error, generation)
            }
            Command::NetRecoverAnnounced { ct, generation } => {
                self.cmd_net_recover_announced(ct, generation)
            }
            Command::NetMeshExtended { link, generation } => {
                self.cmd_net_mesh_extended(link, generation)
            }
            Command::NetRecoverRequested {
                member,
                identity_pk,
                new_nostr_pk,
                relays,
                consent,
                key_package,
                ticket,
                seat_proof,
                reply,
                sender_npub,
                anchor_first,
                started,
                caps,
                generation,
            } => self.cmd_net_recover_requested(
                member,
                identity_pk,
                key_package,
                ticket,
                seat_proof,
                new_nostr_pk,
                relays,
                consent,
                reply,
                sender_npub,
                (anchor_first, started, caps),
                generation,
            ),
            Command::NetRecoverReady { member, ticket, attempt, sender, generation } => {
                self.cmd_net_recover_ready(&member, &ticket, &attempt, &sender, generation)
            }
            Command::NetRecoverWant { member, ticket, missing, attempt, sender, generation } => {
                self.cmd_net_recover_want(&member, &ticket, &missing, &attempt, &sender, generation)
            }
            Command::NetRecoverLinkReady {
                member,
                link,
                generation,
            } => self.cmd_net_recover_link_ready(member, link, generation),
            Command::NetRecoverLinkFailed {
                member,
                reason,
                ticket,
                generation,
            } => self.cmd_net_recover_link_failed(member, reason, ticket, generation),
            Command::NetRecoverLinkWaiting { member, reason, generation } => {
                self.cmd_net_recover_link_waiting(&member, &reason, generation)
            }
            Command::NetTestS3 {
                target,
                endpoint,
                access_key,
                secret_key,
                bucket,
            } => self.cmd_net_test_s3(target, endpoint, access_key, secret_key, bucket),
            Command::NetTestS3Result { target, result } => {
                self.cmd_net_test_s3_result(target, result)
            }
            Command::NetTestTor {
                network,
                mode,
                port,
            } => self.cmd_net_test_tor(network, mode, port),
            Command::NetTestTorResult { result, generation } => {
                self.cmd_net_test_tor_result(result, generation)
            }
            Command::NetResetTor => self.cmd_net_reset_tor(),
            Command::ReadLog { lines, level } => self.cmd_read_log(lines, level),
            Command::SupportDump { days, share } => self.cmd_support_dump(days, share),
            Command::NetListBackups => self.cmd_net_list_backups(),
            Command::NetListBackupsResult {
                result,
                objects,
                generation,
            } => self.cmd_net_list_backups_result(result, objects, generation),
            Command::NetRitualLinkReady {
                seat,
                link,
                generation,
            } => self.cmd_net_ritual_link_ready(seat, link, generation),
            Command::JoinStart { invite, member, relays } => {
                self.cmd_join_start(invite, member, relays)
            }
            Command::JoinConfirmCharter => self.cmd_join_confirm_charter(),
            Command::JoinDeclineCharter => self.cmd_join_decline_charter(),
            Command::JoinFinish => self.cmd_join_finish(),
            Command::NetJoinDeclined { seat, from, generation } => {
                self.cmd_net_join_declined(seat, from, generation)
            }
            Command::NetJoinAccepted { generation } => self.cmd_net_join_accepted(generation),
            Command::NetJoinCharterProposed {
                name,
                agenda,
                features,
                generation,
            } => self.cmd_net_join_charter_proposed(name, agenda, features, generation),
            Command::JoinCancel => self.cmd_join_cancel(),
            Command::NetRitualNote { note, generation } => {
                self.cmd_net_ritual_note(note, generation)
            }
            Command::NetJoinNote { note, generation } => self.cmd_net_join_note(note, generation),
            Command::NetRecoverNote { note, generation } => {
                self.cmd_net_recover_note(note, generation)
            }
            Command::NetRecoverPeerFailed { member, reason, version, attempt, sender } => {
                self.cmd_net_recover_peer_failed(&member, &reason, &version, &attempt, &sender)
            }
            Command::NetRecoverProgress { member, need, roster, approved, generation } => {
                self.cmd_net_recover_progress(member, need, roster, approved, generation)
            }
            Command::NetRitualPublished {
                what,
                accepted,
                failed,
                generation,
                workspace,
            } => self.cmd_net_ritual_published(&what, &accepted, &failed, generation, &workspace),
            Command::NetRitualFailed { error, generation } => {
                self.cmd_net_ritual_failed(error, generation)
            }
            Command::NetJoinSealed {
                sealed,
                mls,
                mesh,
                nostr_sk,
                relays,
                rotation_seed,
                generation,
            } => self.cmd_net_join_sealed(sealed, mls, mesh, nostr_sk, relays, rotation_seed, generation),
            Command::NetJoinFailed { error, generation } => {
                self.cmd_net_join_failed(error, generation)
            }
            Command::NetMeshAnnounced {
                seat,
                ct,
                generation,
            } => self.cmd_net_mesh_announced(seat, ct, generation),
            Command::NetMeshReady {
                mesh,
                mls_snapshot,
                generation,
            } => self.cmd_net_mesh_ready(mesh, mls_snapshot, generation),
        }
    }
}

/// C6: what an evicted seat refuses - a command that publishes to the
/// group or mints a recovery link would be recorded here and never sent.
/// Read receipts pass: they are a by-product of reading.
fn needs_the_group(cmd: &Command) -> bool {
    match cmd {
        Command::WikiEdit { dry_run, .. } => !dry_run,
        _ => matches!(
            cmd,
            Command::Chat { .. }
                | Command::ReactChat { .. }
                | Command::DeleteChat { .. }
                | Command::ShareFile { .. }
                | Command::RemoveFile { .. }
                | Command::DownloadFile { .. }
                | Command::Poke { .. }
                | Command::Propose { .. }
                | Command::Approve { .. }
                | Command::Decline { .. }
                | Command::Withdraw { .. }
                | Command::ProposeCheckpoint
                | Command::VaultSeal { .. }
                | Command::VaultReseal { .. }
                | Command::VaultGrant { .. }
                | Command::VaultRead { .. }
                | Command::ReleaseEffects
                | Command::ConsulateKeyCreate { .. }
                | Command::ConsulateKeyEdit { .. }
                | Command::ConsulateKeyRenew { .. }
                | Command::ConsulateKeyRevoke { .. }
                | Command::ConsulateSettings { .. }
                | Command::ConsulateMode { .. }
                | Command::DiplomacyLinkCreate
                | Command::DiplomacyLinkImport { .. }
                | Command::DiplomacyContactPropose { .. }
                | Command::DiplomacyProfile { .. }
                | Command::DiplomacyMode { .. }
                | Command::DiplomacyKeyInit { .. }
                | Command::DiplomacyMessage { .. }
                | Command::DiplomacyLimit { .. }
                | Command::DiplomacyCancel { .. }
                | Command::DiplomacySeparate { .. }
                | Command::DiplomacyPurge { .. }
                | Command::ConsulateAnswer { .. }
                | Command::ConsulateDiscard { .. }
                | Command::ConsulateSend { .. }
                | Command::ConsulateBotCreate { .. }
                | Command::ConsulateBotEdit { .. }
                | Command::ConsulateInviteCreate { .. }
                | Command::ConsulateCustomersAdd { .. }
                | Command::ConsulateCustomersImport { .. }
                | Command::ConsulateInviteEnd { .. }
                | Command::ConsulateCustomerSet { .. }
                | Command::ConsulateHold { .. }
                | Command::ConsulateNote { .. }
                | Command::ConsulateReply { .. }
                | Command::ExternalFileAdd { .. }
                | Command::WalletInit
                | Command::WalletConsent { .. }
                | Command::WalletRetry
                | Command::RecoverInviteStart { .. }
                | Command::OverrideRestoreHold { .. }
        ),
    }
}

#[cfg(test)]
mod tests;
