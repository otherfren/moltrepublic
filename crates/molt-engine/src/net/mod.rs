// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine ↔ `molt-net` glue (transport concept §2).
//!
//! Wiring rules, all load-bearing:
//!
//! * The engine **never awaits the transport**. [`crate::State::record`]
//!   publishes the envelope to the net feed and bumps a coalescing watch;
//!   the supervisor's outbox reads the log, the wakeup carries no data.
//! * Inbound runs through the engine-internal `Net*` commands — the same
//!   pattern as the run tickers. They are on the documented INTERNAL list
//!   of the co-equality test: a network peer must not be impersonatable
//!   through the MCP surface.
//! * Presence is passive: `NetPeerSeen` derives from authenticated inbound
//!   traffic that happens anyway; `NetSendFailed` marks transport trouble.
//!   No beacons, ever.
//!
//! The loopback demo mesh that replaced the reply simulator (test seam
//! only) lives in [`demo_mesh`].

use molt_core::{
    Command, EventEnvelope, GroupConfig, MemberId, MessageId, MoltError,
    Reply, SessionScope, SessionView, WorkspaceEvent, WorkspaceId,
};
use std::sync::{Arc, Mutex};

use molt_net::supervisor::{self, EngineSink, MemLog, MemStateStore, MlsChannel, NetConfig, PeerLink};
use molt_net::{LoopbackHub, NetError, SupervisorHandle, Transport};
use tokio::sync::{mpsc, oneshot, watch};

use crate::chat::PendingRef;
use crate::{Envelope, State};

mod decision_line;
pub(crate) use decision_line::DecisionLines;
pub(crate) mod delivery;
#[cfg(test)]
pub(crate) use delivery::{GAP_FALLBACK_SECS, GAP_PASS_GRACE_SECS};
pub(crate) use delivery::{is_chain_frame, DupEpisode, SenderHold};
use delivery::ACK_DEBOUNCE_SECS;
mod demo_mesh;
pub(crate) mod files;
pub(crate) mod mirror;
mod wiki_base;
mod ingest;
mod presence;
pub(crate) use presence::{pill_state, LockOut, UnreadableEpisode};
mod owed_welcome;
pub(crate) mod recovery;
mod sealed_restore;
mod seat_report;
mod seat_stop;
pub(crate) use seat_report::SeatReports;
pub(crate) mod vault_base;
pub(crate) mod vault_payload;
pub(crate) use ingest::CHAIN_SERVE_DEBOUNCE_SECS;
#[cfg(test)]
pub(crate) use ingest::PARKED_READS_PER_FRAME;
pub(crate) use ingest::WIRE_STAMP_SKEW_SECS;

/// Lossy-network test seam: every `every`-th first arrival is dropped; a
/// resent copy passes, as after a relay's transient loss.
#[derive(Debug, Default)]
pub(crate) struct DropSeam {
    pub(crate) every: std::sync::atomic::AtomicU64,
    pub(crate) seen: std::sync::atomic::AtomicU64,
    pub(crate) dropped: std::sync::atomic::AtomicU64,
    lost: Mutex<std::collections::HashSet<(MemberId, u64)>>,
    chat: Mutex<Option<String>>,
    /// The restore settle in seconds plus one (`0` = the constant).
    pub(crate) restore_settle: std::sync::atomic::AtomicU64,
    /// A merged re-key commit forgets nothing, as an older build that lost
    /// the reset to a kill before the window save.
    pub(crate) skip_rekey_reset: std::sync::atomic::AtomicBool,
    /// Forget a sender's accept marks above a seq, as a window saved less
    /// recently than the ack that went out.
    pub(crate) regress: Mutex<Option<(MemberId, u64)>>,
    /// Blocks taken from the named seats on the next beat.
    pub(crate) blocks: Mutex<Vec<(MemberId, molt_core::ChainBlock)>>,
    /// Window saves are refused, as by a full writer queue.
    pub(crate) refuse_saves: std::sync::atomic::AtomicBool,
    /// The head beacon goes out on the next beat.
    pub(crate) beacon_now: std::sync::atomic::AtomicBool,
    /// Test seam: the periodic head beacon is not sent.
    pub(crate) hold_beacon: std::sync::atomic::AtomicBool,
    /// The ratchet persist debounce in seconds plus one (0 = the constant).
    pub(crate) mls_debounce: std::sync::atomic::AtomicU64,
    /// A re-key stops the group runtime before its commit is logged and
    /// publishes nothing: the node as killed right after the persist.
    pub(crate) park_rekey: std::sync::atomic::AtomicBool,
    /// Every inbound frame reaches the engine this many ms late.
    pub(crate) delay_ms: std::sync::atomic::AtomicU64,
    /// A partition: every inbound envelope of these seats is lost.
    pub(crate) cut: Mutex<std::collections::HashSet<MemberId>>,
    /// Range bound plus one for replay tests (zero uses the release bound).
    pub(crate) early_limit: std::sync::atomic::AtomicUsize,
    /// No gap want or listing ask leaves, and no gap is settled.
    pub(crate) hold_wants: std::sync::atomic::AtomicBool,
    /// The open probe runs although the release switch is off.
    pub(crate) force_probe: std::sync::atomic::AtomicBool,
    /// This many listing asks are lost on the way.
    pub(crate) drop_list_asks: std::sync::atomic::AtomicU64,
    /// How many open-governance envelopes this node has re-served.
    pub(crate) governance_served: std::sync::atomic::AtomicU64,
    /// Compaction runs this many seconds ahead of the clock.
    pub(crate) compaction_ahead: std::sync::atomic::AtomicU64,
    /// The open workspace's writer switches (a hard kill).
    pub(crate) writer: Mutex<Option<std::sync::Arc<molt_storage::WriterSeam>>>,
}

impl crate::State {
    /// Hand the open workspace's writer switches to the test seam.
    pub(crate) fn note_writer_seam(&self) {
        let seam = self.active.as_ref().map(|a| a.handle.__seam());
        if let Ok(mut w) = self.drop_seam.writer.lock() {
            *w = seam;
        }
    }
}

impl DropSeam {
    pub(crate) fn set_early_limit(&self, limit: Option<usize>) {
        self.early_limit.store(limit.map_or(0, |n| n.saturating_add(1)), std::sync::atomic::Ordering::Relaxed);
    }


    /// Whether `from` is cut off from this node.
    pub(crate) fn cuts(&self, from: &str) -> bool {
        self.cut.lock().is_ok_and(|c| c.contains(from))
    }

    pub(crate) fn keeps_window_on_rekey(&self) -> bool {
        self.skip_rekey_reset.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn take_regress(&self) -> Option<(MemberId, u64)> {
        self.regress.lock().ok().and_then(|mut r| r.take())
    }

    pub(crate) fn take_blocks(&self) -> Vec<(MemberId, molt_core::ChainBlock)> {
        self.blocks.lock().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default()
    }

    pub(crate) fn drops_listing_ask(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.drop_list_asks.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok()
    }

    pub(crate) fn forces_probe(&self) -> bool {
        self.force_probe.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn holds_wants(&self) -> bool {
        self.hold_wants.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn parks_rekey(&self) -> bool {
        self.park_rekey.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn mls_persist_secs(&self, default: u64) -> u64 {
        match self.mls_debounce.load(std::sync::atomic::Ordering::SeqCst) {
            0 => default,
            v => v - 1,
        }
    }

    pub(crate) fn compaction_clock(&self, now: u64) -> u64 {
        now.saturating_add(self.compaction_ahead.load(std::sync::atomic::Ordering::SeqCst))
    }

    pub(crate) fn refuses_window_saves(&self) -> bool {
        self.refuse_saves.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether this is the armed chat body's first arrival (then lost).
    pub(crate) fn drops_chat(&self, body: &WorkspaceEvent) -> bool {
        let WorkspaceEvent::Chat(msg) = body else { return false };
        let Ok(mut armed) = self.chat.lock() else { return false };
        if armed.as_deref() != Some(msg.body.as_str()) {
            return false;
        }
        *armed = None;
        self.dropped.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    }

    pub(crate) fn arm_chat(&self, body: &str) {
        if let Ok(mut armed) = self.chat.lock() {
            *armed = Some(body.to_string());
        }
    }

    /// Whether this arrival of `from`'s envelope `seq` is lost.
    pub(crate) fn drops(&self, from: &str, seq: u64) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let every = self.every.load(SeqCst);
        if every == 0 {
            return false;
        }
        let Ok(mut lost) = self.lost.lock() else {
            return false;
        };
        let key = (from.to_string(), seq);
        if lost.contains(&key) {
            return false;
        }
        let drop = self.seen.fetch_add(1, SeqCst) % every == every - 1;
        if drop {
            lost.insert(key);
            self.dropped.fetch_add(1, SeqCst);
        }
        drop
    }
}


// ---------------------------------------------------------------------------
// EngineSink / OutboxLog / StateStore implementations
// ---------------------------------------------------------------------------

/// The supervisor's way into an engine: every inbound event and health
/// signal becomes an internal command on the actor queue.
///
/// It holds only a **weak** sender: supervisor tasks live inside the very
/// engine they feed (State owns the `SupervisorHandle`), so a strong
/// sender would be a reference cycle — the actor could never stop, and a
/// torn-down demo peer would leak forever. `generation` tags which mesh
/// incarnation is speaking (`None` = engine-lifetime transport).
#[derive(Clone)]
pub struct CmdSink {
    tx: mpsc::WeakSender<Envelope>,
    generation: Option<u64>,
    /// The storage its frames are for: one still queued when another opens
    /// must not land there. `None` = not bound.
    storage: Option<molt_core::WorkspaceId>,
    seam: Option<std::sync::Arc<DropSeam>>,
}

impl crate::WalletHandle {
    /// A transport sink into this engine: the supervisor of a real (T2+)
    /// or test mesh drives the engine-internal `Net*` commands through it.
    /// It cannot issue anything else — peers stay peers, not operators.
    pub fn net_sink(&self) -> CmdSink {
        CmdSink {
            tx: self.cmd_tx.downgrade(),
            generation: None,
            storage: None,
            seam: None,
        }
    }
}

impl CmdSink {
    #[cfg(test)]
    pub(crate) fn on(self, tx: mpsc::WeakSender<Envelope>) -> Self {
        CmdSink { tx, ..self }
    }

    async fn execute(&self, cmd: Command) -> Result<(), NetError> {
        let Some(tx) = self.tx.upgrade() else {
            return Err(NetError::Closed); // engine stopped — so do we
        };
        let (reply, rx) = oneshot::channel();
        tx.send(Envelope { storage: self.storage.clone(), ..Envelope::internal(cmd, reply) })
            .await
            .map_err(|_| NetError::Closed)?;
        // the engine's answer content does not matter here: validation
        // failures are ack-and-skip (a poison event must not wedge the
        // queue); only a vanished engine stops the supervisor
        rx.await.map(|_| ()).map_err(|_| NetError::Closed)
    }

    /// Test seam: `__cut_off` loses a cut peer's vault and wallet frames too.
    fn cut(&self, member: &str) -> bool {
        self.seam.as_ref().is_some_and(|s| s.cuts(member))
    }
}

impl EngineSink for CmdSink {
    async fn deliver(&self, from: &MemberId, env: EventEnvelope) -> Result<(), NetError> {
        let cmd = Command::NetDelivered {
            from: from.clone(),
            envelope: env,
            generation: self.generation,
        };
        let delay = self.seam.as_ref().map_or(0, |s| s.delay_ms.load(std::sync::atomic::Ordering::SeqCst));
        if delay > 0 {
            // test seam: a lagging seat, the frame's ack is not held back
            let sink = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                let _ = sink.execute(cmd).await;
            });
            return Ok(());
        }
        self.execute(cmd).await
    }

    async fn peer_seen(&self, member: &MemberId) {
        let _ = self
            .execute(Command::NetPeerSeen {
                member: member.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn peer_chain_seq(&self, member: &MemberId, seq: u64) {
        if self.cut(member) {
            return;
        }
        let _ = self
            .execute(Command::NetPeerChainSeq { from: member.clone(), seq, generation: self.generation })
            .await;
    }

    async fn poked(&self, member: &MemberId, to: &MemberId) {
        let _ = self
            .execute(Command::NetPoked {
                from: member.clone(),
                to: to.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn gap_frame(&self, member: &MemberId, frame: &molt_net::gap::GapFrame) {
        let cmd = match frame {
            molt_net::gap::GapFrame::Want(w) => Command::NetGapWanted {
                from: member.clone(),
                of: w.of.clone(),
                seqs: w.seqs.clone(),
                range: w.range,
                generation: self.generation,
            },
            molt_net::gap::GapFrame::Answer(a) => Command::NetGapAnswered {
                from: member.clone(),
                to: a.to.clone(),
                resent: a.resent.clone(),
                gone: a.gone.clone(),
                listing: a.listing.as_ref().map(|l| (l.after, l.through, l.own.clone())),
                generation: self.generation,
            },
        };
        let _ = self.execute(cmd).await;
    }

    async fn piece_wanted(&self, member: &MemberId, want: &molt_net::piece_want::PieceWanted) {
        let Ok(id) = want.id.parse::<molt_core::MessageId>() else {
            return;
        };
        let _ = self
            .execute(Command::NetPieceWanted {
                from: member.clone(),
                id,
                ranges: want.ranges.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn mirror_decl(&self, member: &MemberId, decl: &molt_net::mirror_gossip::MirrorDeclFrame) {
        let _ = self
            .execute(Command::NetMirrorDecl {
                from: member.clone(),
                on: decl.on,
                quota: decl.quota,
                rev: decl.rev,
                caps: decl.caps.clone(),
                at: decl.at,
                build: decl.build.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn mirror_status(&self, member: &MemberId, status: &molt_net::mirror_gossip::MirrorStatusFrame) {
        let holds = status
            .holds
            .iter()
            .filter_map(|(id, held, of)| {
                Some(molt_core::MirrorHold { id: id.parse().ok()?, held: *held, of: *of })
            })
            .collect();
        let _ = self
            .execute(Command::NetMirrorStatus {
                from: member.clone(),
                holds,
                serving: status
                    .serving
                    .iter()
                    .filter_map(|(id, published, of, gate)| {
                        let view = molt_core::ServeView {
                            published: *published,
                            of: *of,
                            gate: gate.clone(),
                            at: crate::now_secs(),
                        };
                        Some((id.parse().ok()?, view))
                    })
                    .collect(),
                gen: status.gen,
                page: status.page,
                pages: status.pages,
                generation: self.generation,
            })
            .await;
    }

    async fn mirror_who(&self, member: &MemberId) {
        let _ = self
            .execute(Command::NetMirrorWho {
                from: member.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn vault_frame(&self, member: &MemberId, frame: &molt_net::vault_frames::VaultFrame) {
        use molt_net::vault_frames::VaultFrame;
        if self.cut(member) {
            return;
        }
        let from = member.clone();
        let generation = self.generation;
        let cmd = match frame {
            VaultFrame::Receipt(f) => Command::NetVaultReceipt {
                from,
                secret_id: f.secret_id.clone(),
                verdict: f.verdict.as_str().to_string(),
                rev: f.rev,
                generation,
            },
            VaultFrame::Reveal(f) => Command::NetVaultReveal {
                from,
                secret_id: f.secret_id.clone(),
                holder: f.holder.clone(),
                share: f.share.clone(),
                ikm: f.ikm.clone(),
                generation,
            },
            VaultFrame::Resp(f) => Command::NetVaultResp {
                from,
                grant_id: f.grant_id.clone(),
                enc: f.enc.clone(),
                generation,
            },
            VaultFrame::Rotation(f) => Command::NetVaultRotation {
                from, secret_id: f.secret_id.clone(), body: f.body.clone(), generation,
            },
            VaultFrame::Ask(f) => Command::NetVaultAsk { from, grant_id: f.grant_id.clone(), generation },
        };
        let _ = self.execute(cmd).await;
    }

    async fn wallet_frame(&self, member: &MemberId, frame: &molt_net::wallet_frames::WalletFrame) {
        use molt_net::wallet_frames::WalletFrame;
        if self.cut(member) {
            return;
        }
        let from = member.clone();
        let generation = self.generation;
        let cmd = match frame {
            WalletFrame::Status(s) => {
                let status = if s.held { molt_core::wallet::ShareStatus::Held } else { molt_core::wallet::ShareStatus::WatchOnly };
                Command::NetWalletStatus { from, status, init: s.init, generation }
            }
            WalletFrame::ViewResp(r) => {
                let Ok(view) = hex::decode(&r.view.0) else {
                    return;
                };
                Command::NetWalletViewAnswer { from, view: molt_core::vault::SecretBytes(view), generation }
            }
            f => Command::NetWalletFrame { from, body: molt_core::vault::SecretBytes(f.to_frame()), generation },
        };
        let _ = self.execute(cmd).await;
    }

    async fn ext_frame(&self, member: &MemberId, frame: molt_net::ext_frames::ExtFrame) {
        if self.cut(member) {
            return;
        }
        let body = molt_core::vault::SecretBytes(frame.to_frame());
        let _ = self.execute(Command::NetExtFrame { from: member.clone(), body, generation: self.generation }).await;
    }

    async fn dip_frame(&self, member: &MemberId, frame: molt_net::dip_frames::DipFrame, at: u64) {
        let Ok(bytes) = frame.to_frame() else { return };
        if self.cut(member) {
            return;
        }
        let body = molt_core::vault::SecretBytes(bytes);
        let _ = self.execute(Command::NetDipFrame { from: member.clone(), body, at, generation: self.generation }).await;
    }

    async fn rekeyed(&self, member: &MemberId) {
        let _ = self
            .execute(Command::NetPeerRekeyed {
                member: member.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn evicted(&self, by: &MemberId) {
        let _ = self
            .execute(Command::NetEvicted {
                by: by.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn ack_floors(&self, floors: &molt_net::group_runtime::AckFloors) {
        let _ = self
            .execute(Command::NetAckFloors {
                floors: floors.floors.clone(),
                pinning: floors.pinning.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn resend_held(&self, owed: &[MemberId]) {
        let _ = self
            .execute(Command::NetResendHeld {
                owed: owed.to_vec(),
                generation: self.generation,
            })
            .await;
    }

    async fn send_failed(&self, member: &MemberId, reason: &str) {
        let _ = self
            .execute(Command::NetSendFailed {
                member: member.clone(),
                reason: reason.to_string(),
                generation: self.generation,
            })
            .await;
    }

    async fn link_up(&self, member: &MemberId) {
        let _ = self
            .execute(Command::NetLinkUp {
                member: member.clone(),
                generation: self.generation,
            })
            .await;
    }

    async fn link_down(&self, member: &MemberId, reason: &str) {
        let _ = self
            .execute(Command::NetLinkDown {
                member: member.clone(),
                reason: reason.to_string(),
                generation: self.generation,
            })
            .await;
    }

    async fn send_ok(&self, member: &MemberId) {
        let _ = self
            .execute(Command::NetSendOk {
                member: member.clone(),
                generation: self.generation,
            })
            .await;
    }

}

/// The log-backed outbox source of a persisted workspace: reads pending
/// envelopes through the storage writer (same channel as appends, so a
/// read enqueued after an append always sees it). Consumed by the T2 join
/// flow; exercised today by the persisted-mesh tests.
#[derive(Clone)]
pub struct StorageLog {
    handle: molt_storage::StorageHandle,
}

impl StorageLog {
    /// Wrap a workspace's writer handle.
    pub fn new(handle: molt_storage::StorageHandle) -> StorageLog {
        StorageLog { handle }
    }
}

// the writer logs the error itself, once per episode
impl supervisor::OutboxLog for StorageLog {
    async fn read_from(&self, from_seq: u64) -> molt_net::LogRead {
        self.handle.read_log_from(from_seq).await.map_err(|_| molt_net::LogUnreadable)
    }

    async fn read_range(&self, from_seq: u64, to_seq: u64) -> molt_net::LogRead {
        self.handle.read_log_range(from_seq, to_seq).await.map_err(|_| molt_net::LogUnreadable)
    }
}

/// Delivery cursors in the workspace's encrypted `transport.state`.
#[derive(Clone)]
pub struct FileStateStore {
    handle: molt_storage::StorageHandle,
}

impl FileStateStore {
    /// Wrap a workspace's writer handle.
    pub fn new(handle: molt_storage::StorageHandle) -> FileStateStore {
        FileStateStore { handle }
    }
}

impl crate::transfer::FetchJobStore for FileStateStore {
    fn save_job(&self, job: molt_core::FetchJob) {
        self.handle.save_fetch_job(job);
    }

    fn remove_job(&self, series: &str) {
        self.handle.remove_fetch_job(series);
    }

    fn save_mirror_job(&self, series: &str, job: molt_core::MirrorJob) {
        self.handle.save_mirror_job(series, job);
    }

    fn remove_job_mirror(&self, series: &str) {
        self.handle.remove_mirror_job(series);
    }
}

impl supervisor::StateStore for FileStateStore {
    /// K6: the trickle sender's window into the sealed base - one frame,
    /// decrypted by the writer thread that owns the workspace key.
    async fn wiki_base_piece(&self, index: u32) -> Option<Vec<u8>> {
        self.handle.load_wiki_base_piece(index).await
    }

    /// Vault S3a: one piece of a held payload, decrypted on the writer.
    async fn vault_piece(&self, file: &str, index: u32) -> Option<Vec<u8>> {
        self.handle.load_vault_payload_piece(file, index).await
    }

    /// Vault S5: one piece of the held vault base.
    async fn vault_base_piece(&self, index: u32) -> Option<Vec<u8>> {
        self.handle.load_vault_base_piece(index).await
    }

    /// One piece of a file of the stores for content from outside.
    async fn ext_piece(&self, of: &molt_core::ExtSource, size: u64, index: u32) -> Option<Vec<u8>> {
        let (blobs, of) = (self.handle.ext_blobs(of.book), of.clone());
        let read = move || {
            if of.part {
                return blobs.read_some(&of.file, &of.sha256, size, index);
            }
            blobs.read(&of.file, &of.sha256, size)?.piece(index)
        };
        tokio::task::spawn_blocking(read).await.ok()?.ok()
    }

    async fn load(&self) -> molt_core::TransportState {
        self.handle.load_transport_state().await
    }

    async fn save(&self, state: molt_core::TransportState) {
        self.handle.save_transport_state(state);
    }

    // load → apply → save under the handle's gate: the three stores a
    // workspace's runtime builds (outbox, inbox, file plane) all clone one
    // handle, so they serialize against each other
    async fn update<F>(&self, f: F)
    where
        F: FnOnce(&mut molt_core::TransportState) -> bool + Send,
    {
        let gate = self.handle.transport_gate();
        let _held = gate.lock().await;
        let mut state = self.handle.load_transport_state().await;
        if f(&mut state) {
            self.handle.save_transport_state(state);
        }
    }
}

// ---------------------------------------------------------------------------
// The engine-side net runtime
// ---------------------------------------------------------------------------

/// The wire scope, in ONE place: which workspace events cross the transport.
/// Chat and its id-addressed verbs (reactions, deletions, file removals —
/// chat bus B1: they carry a stable [`molt_core::MessageId`], so they are
/// global refs, not sender-local indices) and the chain-governance traffic —
/// `Proposed`/`Approved` gossip and a broadcast `Committed` block. Everything
/// else (presence, membership frames) stays node-local. Consulted by the
/// outbox feed gate; the receiving side's match in `cmd_net_delivered` is the
/// defense-in-depth twin (a persisted log's outbox has no feed gate), and it
/// drops the governance variants for a non-chain workspace.
pub(crate) fn crosses_wire(event: &WorkspaceEvent) -> bool {
    matches!(
        event,
        WorkspaceEvent::Chat(_)
            | WorkspaceEvent::ChatReacted { .. }
            | WorkspaceEvent::ChatDeleted { .. }
            | WorkspaceEvent::ChatRead { .. }
            | WorkspaceEvent::FileRemoved { .. }
            // D1: emitted only once every seat announced the capability
            | WorkspaceEvent::TaskMarked { .. }
            | WorkspaceEvent::Proposed { .. }
            | WorkspaceEvent::Approved { .. }
            // a decline is a vote too: without it on the wire the decliner's
            // replicas would show Rejected while everyone else keeps the
            // proposal pending forever — votes must converge like approvals
            | WorkspaceEvent::Declined { .. }
            // A6: the refusal a dropped vote earns its sender
            | WorkspaceEvent::VoteRefused { .. }
            | WorkspaceEvent::Withdrawn { .. }
            | WorkspaceEvent::Committed(_)
            | WorkspaceEvent::ChainRequest { .. }
            | WorkspaceEvent::MembershipProposed { .. }
            | WorkspaceEvent::CheckpointProposed { .. }
            | WorkspaceEvent::CheckpointServed { .. }
            | WorkspaceEvent::CheckpointServedPart { .. }
            | WorkspaceEvent::MlsCommit { .. }
            | WorkspaceEvent::MeshAnnounced { .. }
            | WorkspaceEvent::FileRequested { .. }
            | WorkspaceEvent::FileWanted { .. }
            | WorkspaceEvent::FileServed { .. }
            // B7: the sealing lock (unowed, see `unowed_on_the_wire`)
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

/// Where a running mesh's outbox reads from. The **demo** mesh has no storage,
/// so the local member's own events are mirrored into an in-memory [`MemLog`]
/// its peers read; a **real** (T2) workspace's outbox IS the encrypted workspace
/// log ([`StorageLog`], wired at build), so publishing only has to wake the
/// supervisor — after the storage append has been enqueued (see [`State::record`]).
enum NetFeed {
    Demo(MemLog),
    Real,
}

/// A real mesh's persistable crypto: the runtime transport (whose `Arc` owns the
/// queue credentials) + the shared MLS group (whose ratchet the supervisor
/// advances). Snapshotted into `transport.state` on a clean close.
type RealCrypto = (molt_net::LoopbackTransport, Arc<Mutex<molt_net::MlsMember>>);

/// The MLS re-key a coordinator produces on recovery: `(commit, welcome)` or a
/// failure reason (`None` from the caller means there was no runtime group).
type MlsRekey = Result<(Vec<u8>, Vec<u8>), String>;

/// What a clean close persists: `(MLS snapshot, transport queue-credential bytes)`.
type CloseCrypto = (Option<Vec<u8>>, Option<Vec<u8>>);

/// The engine's transport runtime: the outbox feed + wakeup on the engine
/// side, the supervisor and (for the demo mesh) the peer nodes — each
/// kept alive by holding its engine's command sender (the peer actor
/// stops once every sender is gone; its supervisor holds only a weak one).
pub(crate) struct NetRuntime {
    feed: NetFeed,
    /// Sent by [`Self::publish`], or by the storage writer (a real mesh).
    wakeup: Arc<watch::Sender<u64>>,
    _supervisor: SupervisorHandle,
    _peer_keepalives: Vec<mpsc::Sender<Envelope>>,
    /// The mesh this runtime was built for; a different context rebuilds.
    /// On peer nodes this is (own name, "") — which matches the peer's own
    /// never-changing session context, so a peer engine's `ensure_demo_net`
    /// can never tear down its externally wired mesh. Deliberately NOT
    /// keyed on member presence states: a presence flap must not rebuild
    /// the mesh (rebuild-on-NetSendFailed would be a feedback loop).
    context: (MemberId, WorkspaceId),
    /// Whose events the engine accepts over this mesh (snapshot at build;
    /// T1 rosters are static within a workspace context).
    peer_names: Vec<MemberId>,
    /// This mesh incarnation; stale `Net*` commands are dropped by it.
    generation: u64,
    /// A **real** mesh's persistable crypto: a clone of the runtime transport
    /// (whose `Arc` owns the queues' receive/sender credentials) and the shared
    /// MLS group (whose ratchet the supervisor advances). On a clean close the
    /// engine snapshots both into `transport.state` so a reopen resumes the mesh.
    /// `None` for the demo mesh (nothing to persist / resume).
    real_crypto: Option<RealCrypto>,
    /// The mesh links this runtime was built over — what a dynamic mesh
    /// extension grows (rebuild with `mesh + new link`) and what the grown
    /// persist writes. Empty for the demo mesh.
    mesh: Vec<molt_core::MeshLink>,
}

impl NetRuntime {
    /// Whether this envelope should cross the wire on this mesh: only
    /// self-authored events inside the wire scope — relayed peer events must not
    /// echo, and node-local kinds must not burn blocks only to be dropped at the
    /// far end.
    fn wants(&self, env: &EventEnvelope) -> bool {
        env.by == self.context.0 && crosses_wire(&env.body)
    }

    /// A real (storage-backed) mesh — its outbox is the workspace log, so it
    /// wakes *after* the append; a demo mesh mirrors into its own feed and wakes
    /// immediately in [`Self::publish`].
    pub(crate) fn is_real(&self) -> bool {
        matches!(self.feed, NetFeed::Real)
    }

    /// The persistable crypto of a real mesh — its current MLS snapshot and the
    /// transport's queue credentials — for a clean-close write into
    /// `transport.state` (so a reopen resumes). `None` for the demo mesh.
    pub(crate) fn crypto_for_close(&self) -> Option<CloseCrypto> {
        let (transport, mls) = self.real_crypto.as_ref()?;
        let snapshot = mls.lock().ok().and_then(|m| m.snapshot().ok());
        Some((snapshot, transport.export_creds()))
    }

    /// A clone of the runtime transport, for minting a **dedicated recovery
    /// queue** off the actor. The clone shares the transport's `Arc`, so it can
    /// both create the queue and later subscribe to it (a queue's receive
    /// credential lives in the creating transport's state — a fresh transport
    /// could send but never receive). `None` for the demo mesh (no real transport).
    pub(crate) fn runtime_transport(&self) -> Option<molt_net::LoopbackTransport> {
        self.real_crypto.as_ref().map(|(transport, _)| transport.clone())
    }

    /// Decrypt one MLS **application** message with the runtime group,
    /// returning the group-authenticated sender and the plaintext — how a
    /// relayed mesh announce is authenticated. `None` when this runtime has no
    /// real group, or on any decrypt failure (incl. replays — MLS rejects them).
    pub(crate) fn decrypt_group_message(&self, ct: &[u8]) -> Option<(MemberId, Vec<u8>)> {
        let (_transport, mls) = self.real_crypto.as_ref()?;
        let mut group = mls.lock().ok()?;
        match group.decrypt(ct) {
            Ok(molt_net::MlsIncoming::Application { from, plaintext }) => Some((from, plaintext)),
            _ => None,
        }
    }

    /// The shared runtime MLS group, for an off-actor task that must encrypt
    /// in-sequence with the supervisor (same `Arc`, same ratchet). `None` for
    /// the demo mesh.
    pub(crate) fn group_arc(&self) -> Option<Arc<Mutex<molt_net::MlsMember>>> {
        self.real_crypto.as_ref().map(|(_t, mls)| mls.clone())
    }

    /// The mesh links this runtime runs over (empty for the demo mesh).
    pub(crate) fn mesh(&self) -> &[molt_core::MeshLink] {
        &self.mesh
    }

    /// Coordinator side of recovery: run `restore_member` on the runtime MLS
    /// group — remove the returning member's stale leaf + add its fresh
    /// KeyPackage in one commit → `(commit, welcome)`. `None` when this runtime
    /// has no real MLS group (a demo/state-only node).
    pub(crate) fn restore_member_on_group(
        &self,
        member: &str,
        key_package: &[u8],
    ) -> Option<MlsRekey> {
        let (_transport, mls) = self.real_crypto.as_ref()?;
        let mut group = mls.lock().ok()?;
        Some(group.restore_member(member, key_package).map_err(|e| e.to_string()))
    }

    /// Publish one recorded envelope. The demo mesh mirrors it into its in-memory
    /// feed and wakes the supervisor now; a real mesh does nothing here — its
    /// outbox reads the storage log, whose writer wakes it (never blocks — the watch coalesces).
    pub(crate) fn publish(&self, env: &EventEnvelope) {
        if !self.wants(env) {
            return;
        }
        if let NetFeed::Demo(feed) = &self.feed {
            feed.push(env.clone());
            let _ = self.wakeup.send(env.seq);
        }
    }
}

impl State {
    /// Drop the transport runtime (workspace switch, persisted open). The
    /// next session-only chat lazily rebuilds it for the current roster.
    pub(crate) fn teardown_net(&mut self) {
        self.net = None;
        if let Some(task) = self.recovery.seat_inbox.take() {
            task.abort();
        }
    }

    /// Clean-close persist: snapshot a running REAL mesh's crypto (advanced MLS
    /// ratchet + the transport's queue credentials) into the active workspace's
    /// `transport.state`, durably, so a reopen resumes the mesh. No-op for the
    /// demo mesh or a session-only context. Takes over `teardown_net`'s job for a
    /// real net: capture the crypto, drop the supervisor (signal its tasks to
    /// stop), then the blocking merge. A supervisor task winding down could still
    /// enqueue one stale per-drain `save` AFTER the merge; the storage writer
    /// **seals `transport.state` on the merge** and ignores any later save, so
    /// the merge is authoritative regardless of that race.
    pub(crate) fn persist_net_crypto_on_close(&mut self) {
        // flush a dirty accept window FIRST: the writer processes messages in
        // order, and the merge below SEALS `transport.state` against later
        // saves — enqueued before it, this one still lands (§4.7)
        if self.delivery.accepted_dirty {
            self.save_accepted_now();
        }
        // a reset the writer refused: the ratchet stays where the disk's
        // window is, and the reopen merges the re-key again
        let ratchet_ok = self.ratchet_may_persist();
        // the group runtime's ratchet, on the same terms: stop it, then merge
        // durably. Without this the reopen restores the founding blob and the
        // next publish reuses sender generations — replay-rejected and
        // silently lost at every peer.
        let mls = match self.group_net.take() {
            Some(group) => {
                let mls = group.mls.clone();
                // the final pass reads what is on disk
                if !self.active.as_ref().map_or(true, |a| a.handle.flush_within(CLOSE_FLUSH)) {
                    tracing::warn!("close=log_unsynced");
                }
                close_group_runtime(group.handle);
                Some(mls)
            }
            None => self.group_mls_parked.take(),
        };
        if let Some(mls) = mls.filter(|_| ratchet_ok) {
            let snap = self.ratchet_close_snapshot(&mls);
            if let (Some(active), Some((snap, marks))) = (self.active.as_ref(), snap) {
                if active.handle.persist_close_crypto_blocking(snap, self.windows_with_ratchet(), None, marks) {
                    self.ratchet_queued();
                } else {
                    tracing::error!("the group ratchet did not reach the disk on close");
                }
            }
        }
        let Some(net) = self.net.take() else {
            return;
        };
        let crypto = net.crypto_for_close();
        drop(net); // stop the supervisor before the durable merge
        if let (Some(active), Some((mls, creds)), true) = (self.active.as_ref(), crypto, ratchet_ok) {
            if !active.handle.persist_crypto_blocking(mls, creds) {
                tracing::error!("the group ratchet did not reach the disk on close");
            }
        }
    }

}

/// So long a close waits for the log before the outbox's final pass.
const CLOSE_FLUSH: std::time::Duration = std::time::Duration::from_secs(5);

/// A clean close of the group runtime: the outbox's final pass publishes
/// what was recorded before the close (delivery guarantee §12), and the
/// ratchet snapshot taken after it covers every frame it sealed. Blocks the
/// actor - nothing else is accepted meanwhile. A current-thread runtime
/// (tests) cannot block in place: there the outbox only drains its
/// in-flight publish.
fn close_group_runtime(handle: molt_net::group_runtime::GroupHandle) {
    let rt = tokio::runtime::Handle::current();
    if rt.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
        tokio::task::block_in_place(|| rt.block_on(handle.close()));
    } else {
        drop(handle);
    }
}

impl State {
    /// Build the **real** T2 runtime for the open workspace from its persisted
    /// `transport.state`: restore the MLS group, rebuild the full-mesh
    /// [`PeerLink`]s, and spawn a supervisor whose outbox is the encrypted
    /// workspace log ([`StorageLog`]) and whose cursors live in the state file
    /// ([`FileStateStore`]). `transport` must reach the mesh queues — the
    /// still-alive ritual transport (right after founding, and the only option
    /// on the loopback hub, whose queues can't be reconstructed) or the reopen
    /// seam's re-adopted transport. Returns `None` when there is no mesh/group
    /// to run (nothing to build) or the group can't be restored.
    pub(crate) fn build_real_net(
        &mut self,
        transport: molt_net::LoopbackTransport,
        mesh: &[molt_core::MeshLink],
        mls_blob: &[u8],
    ) -> Option<NetRuntime> {
        let mls = molt_net::MlsMember::restore(mls_blob).ok()?;
        // share the group between the supervisor (advances the ratchet) and the
        // engine (snapshots it on a clean close, so a reopen resumes it)
        self.build_real_net_shared(transport, mesh, Arc::new(Mutex::new(mls)))
    }

    /// The relays this node may actually dial for the OPEN republic: what the
    /// group ratified, intersected with this node's own confirmed pool.
    ///
    /// The two are different questions, and publishing to a relay nobody else
    /// reads is the partition §10.15 is about. Empty = this node shares no
    /// relay with its own republic, which every caller must treat as a named
    /// failure rather than as silence.
    pub(crate) fn dialable_group_relays(&self) -> Vec<String> {
        let Some(nostr) = self.nostr.as_ref() else {
            return Vec::new();
        };
        molt_core::relay::diagnose_invite_relays(
            &nostr.relays,
            &self.session.settings.relays,
            self.clearnet_session,
        )
        .iter()
        .filter(|v| v.blocked.is_none())
        .map(|v| v.url.clone())
        .collect()
    }

    /// The group relays this node cannot dial, with the reason.
    pub(crate) fn missing_group_relays(&self) -> Vec<molt_core::relay::InviteRelayVerdict> {
        let Some(nostr) = self.nostr.as_ref() else {
            return Vec::new();
        };
        molt_core::relay::diagnose_invite_relays(
            &nostr.relays,
            &self.session.settings.relays,
            self.clearnet_session,
        )
        .into_iter()
        .filter(|v| v.blocked.is_some())
        .collect()
    }

    /// The dialable set moved (a pool vote, or this node's consent given or
    /// withdrawn): every long-lived relay task restarts on the new set, so a
    /// withdrawn relay is never redialed (`relay_pool.md` §3 rule 3). The
    /// runtime rebuild is the accepted whole-group blip (Track C option A);
    /// the ratchet travels as the SHARED Arc, so no sender generation is
    /// reused.
    pub(crate) fn dialable_relays_changed(&mut self, before: &[String]) {
        // first: every dial under way stops at the gate before this returns
        self.sync_relay_gate();
        let after = self.dialable_group_relays();
        let same = |a: &[String], b: &[String]| {
            a.len() == b.len() && a.iter().all(|r| b.contains(r))
        };
        if same(before, &after) {
            return;
        }
        let live = self.group_net.is_some()
            || self.group_mls_parked.is_some()
            || self.recovery.seat_inbox.is_some();
        self.rebuild_group_net(!before.iter().all(|r| after.contains(r)));
        self.restart_rekey_deliveries();
        if live {
            self.spawn_seat_inbox_if_nostr();
        }
        if before.iter().all(|r| after.contains(r)) {
            return;
        }
        // withdrawn: what still holds the old list stops (a re-mint or the
        // mirror's next plan picks up the new one)
        let inboxes = self.recovery.inboxes.len();
        for task in self.recovery.inboxes.drain(..) {
            task.abort();
        }
        if inboxes > 0 {
            tracing::warn!(inboxes, "recovery inbox stopped: relay withdrawn - re-mint the link");
        }
        for (_, fetch) in self.files.mirror_fetches.drain() {
            fetch.abort();
        }
        self.files.mirror_pending.clear();
        self.files.mirror_planned_at = 0;
        self.files.mirror_orphans.clear();
    }

    /// Restart the group runtime on the current dialable set, or park its
    /// ratchet while there is none.
    #[cfg(test)]
    pub(crate) fn rebuild_group_net_for_test(&mut self) {
        self.rebuild_group_net(false);
    }

    fn rebuild_group_net(&mut self, withdrawn: bool) {
        if self.drop_seam.parks_rekey() && self.group_net.is_none() {
            return;
        }
        // the new outbox reports a spent budget and its floors afresh
        self.delivery.resend_held = None;
        self.delivery.ack_floors = molt_net::group_runtime::AckFloors::default();
        let mls = match self.group_net.take() {
            // the drop latches the stop; the old outbox ends at its next
            // poll and drains its in-flight publish unless a relay went away
            Some(old) => {
                if withdrawn {
                    old.handle.withdraw();
                }
                old.mls.clone()
            }
            None => match self.group_mls_parked.take() {
                Some(mls) => mls,
                None => return,
            },
        };
        // a re-key the aborted inbox merged but never reported
        self.drain_rekeys(&mls);
        self.group_net = self.build_group_net_shared(mls.clone());
        if self.group_net.is_some() {
            self.recompute_net_health();
            return;
        }
        // the stopped outbox may have advanced it since the last merge
        let snap = self.ratchet_snapshot(&mls);
        if let (Some(active), Some(snap)) = (self.active.as_ref(), snap) {
            if active.handle.merge_mls_async(snap, self.windows_with_ratchet()) {
                self.windows_queued();
                self.ratchet_queued();
            }
        }
        self.group_mls_parked = Some(mls);
        self.session.net_health = self.group_down();
    }

    /// Bring up the kind-445 GROUP runtime of a Nostr workspace (N5.2).
    ///
    /// The Nostr twin of [`Self::build_real_net`], and it reuses that one's
    /// engine seam verbatim — the same `StorageLog` / `FileStateStore` /
    /// `CmdSink` triple. What differs is everything below the seam: one
    /// broadcast channel instead of n queues, and no `NetRuntime` at all.
    ///
    /// `None` when anything the runtime needs is absent — a Nostr workspace
    /// that cannot dial one of its own relays, or whose MLS group did not
    /// restore, must stay honestly silent rather than half-run.
    pub(crate) fn build_group_net(&mut self, mls_blob: &[u8]) -> Option<crate::GroupNet> {
        let mls = std::sync::Arc::new(std::sync::Mutex::new(molt_net::MlsMember::restore(mls_blob).ok()?));
        let net = self.build_group_net_shared(mls.clone());
        // no dialable relay yet: parked, so a later consent starts it
        if net.is_none() && !self.delivery.evicted {
            self.group_mls_parked = Some(mls);
        }
        net
    }

    /// [`Self::build_group_net`] over an **already-live** shared group — the
    /// R6 pool-change rebuild hands the running `Arc` straight through (the
    /// `build_real_net_shared` twin): a late encrypt by the dying outbox
    /// advances the SAME ratchet the new runtime continues from.
    /// Hand the runtime's MLS group the chain's identity table as the ONE
    /// authority on which signature key a leaf for each member may carry:
    /// a re-key commit adding a leaf under any other key is dropped before
    /// the merge (review 2026-08-25). A workspace without a chain sets no
    /// authority — its adds stay unchecked, as before.
    fn arm_mls_roster_authority(&self, mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>) {
        let Some(head) = self.chain.head.as_ref() else {
            return;
        };
        let Some(keys) = crate::founding::identity_key_table(&head.identities) else {
            tracing::warn!(armed = false, "an anchored identity key does not decode");
            return;
        };
        if let Ok(mut m) = mls.lock() {
            // armed regardless: a leaf beyond the roster stays mute under it
            if let Err(e) = m.check_tree(&keys) {
                tracing::warn!(error = %e, "mls tree does not match the roster");
            }
            m.set_roster_keys(keys);
        }
    }

    /// Arm the write-ahead of this device's own sender generations (§16):
    /// each new block is synced through the writer before it is used. A
    /// live group keeps its marks; only the sink is renewed.
    fn arm_own_reservation(&self, mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>) {
        let Some(active) = self.active.as_ref() else { return };
        let handle = active.handle.clone();
        if let Ok(mut m) = mls.lock() {
            m.reserve_own_sends(
                self.delivery.own_marks.clone(),
                Box::new(move |marks: &molt_net::OwnMarks| handle.reserve_own_generations_blocking(marks.clone())),
            );
        }
    }

    /// The group runtime's way in, for the workspace `id` alone.
    /// `generation: None`: that gate needs `self.net`, which a Nostr
    /// workspace does not have.
    pub(crate) fn group_sink(&self, id: molt_core::WorkspaceId) -> CmdSink {
        CmdSink { tx: self.cmd_tx.clone(), generation: None, storage: Some(id), seam: Some(self.drop_seam.clone()) }
    }

    pub(crate) fn build_group_net_shared(
        &mut self,
        mls_arc: std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>,
    ) -> Option<crate::GroupNet> {
        // an evicted group (a restart after B2) stays down: nothing it
        // frames can be read, and its outbox would only re-offer
        if mls_arc.lock().is_ok_and(|m| m.is_evicted()) {
            self.delivery.evicted = true;
            return None;
        }
        let relays = self.dialable_group_relays();
        self.arm_mls_roster_authority(&mls_arc);
        self.arm_own_reservation(&mls_arc);
        let active = self.active.as_ref()?;
        let nostr = self.nostr.as_ref()?;
        let dialer = self.dialer_for().ok()?;
        if relays.is_empty() {
            tracing::warn!("no dialable relay for this republic - the group runtime stays down");
            return None;
        }
        let channel = molt_net::ritual_net::GroupChannel::new(
            dialer,
            relays,
            nostr.rotation_seed,
        );
        let owner = self.member();
        let others: Vec<MemberId> = self
            .roster()
            .into_iter()
            .filter(|m| *m != owner)
            .collect();
        let feed = StorageLog::new(active.handle.clone());
        let store = FileStateStore::new(active.handle.clone());
        let (wakeup, wakeup_rx) = watch::channel(0u64);
        let wakeup = Arc::new(wakeup);
        active.handle.wake_on_growth(&wakeup);
        let (health_tx, health) = watch::channel(molt_net::group_runtime::GroupHealth::default());
        let file_channel = channel.clone();
        let file_store = store.clone();
        let muted = self.seat_restored_elsewhere();
        let handle = molt_net::group_runtime::spawn_group(
            channel,
            molt_net::supervisor::MlsChannel::from_shared(mls_arc.clone()),
            molt_net::group_runtime::GroupNetConfig::new(owner, others).joined_at(self.group_joined_at()).muted(muted),
            feed,
            store,
            self.group_sink(active.id.clone()),
            wakeup_rx,
            health_tx,
        );
        // the file trickle yields to this outbox and draws on the same
        // persisted budget; its pace is node-local (read at build time)
        let trickle = molt_net::trickle::spawn_trickle(
            file_channel,
            file_store,
            handle.outbox_busy(),
            molt_net::trickle::TrickleConfig::new(
                self.session.settings.mirror_publish_interval_secs,
                self.session.settings.mirror_daily_bytes,
            ),
        );
        trickle.set_paused(muted);
        match delivery::settled_branch(&mls_arc) {
            Some(on) => handle.publish_ack(self.first_group_ack(), on),
            None => self.owe_acks(self.presence_now()),
        }
        Some(crate::GroupNet {
            handle,
            mls: mls_arc,
            _wakeup: wakeup,
            health,
            trickle,
            lockout: crate::net::LockOut::default(),
            unreadable: crate::net::UnreadableEpisode::default(),
        })
    }

    /// [`Self::build_real_net`] over an **already-live** shared group — the
    /// mesh-extension rebuild hands the running `Arc` straight through instead
    /// of a snapshot→restore round-trip: a late encrypt by the dying outbox
    /// advances the SAME ratchet the new supervisor continues from, so sender
    /// generations are never reused (a reused generation is replay-rejected
    /// and silently lost at every peer); resends of already-sent envelopes
    /// dedup by msg id at the receiver.
    pub(crate) fn build_real_net_shared(
        &mut self,
        transport: molt_net::LoopbackTransport,
        mesh: &[molt_core::MeshLink],
        mls_arc: Arc<Mutex<molt_net::MlsMember>>,
    ) -> Option<NetRuntime> {
        // the group's move count is its own: a mark from another instance lies
        self.delivery.mls_persisted_moves = None;
        self.arm_mls_roster_authority(&mls_arc);
        self.arm_own_reservation(&mls_arc);
        let active = self.active.as_ref()?;
        let links: Vec<PeerLink> = mesh.iter().filter_map(PeerLink::from_mesh).collect();
        if links.is_empty() {
            return None;
        }
        let owner = self.member();
        let peer_names: Vec<MemberId> = links.iter().map(|l| l.member.clone()).collect();
        let feed = StorageLog::new(active.handle.clone());
        let store = FileStateStore::new(active.handle.clone());
        // a fresh incarnation: any stale demo delivery queued behind the switch
        // dies at this bump (net_generation_current)
        self.net_generation += 1;
        let generation = self.net_generation;
        let (wakeup, wakeup_rx) = watch::channel(0u64);
        let wakeup = Arc::new(wakeup);
        active.handle.wake_on_growth(&wakeup);
        let mut seed = [0u8; 8];
        let _ = getrandom::getrandom(&mut seed);
        // keep a transport clone (shares the credential Arc) to export on close
        let transport_for_persist = transport.clone();
        // the concept's defaults: ~2 s per-send fan-out jitter (traffic-analysis
        // resistance) + 1 s→2 min retry backoff. Privacy over snappiness — the
        // runtime is not a low-latency chat, it is an unlinkable mesh.
        let supervisor = supervisor::spawn(
            transport,
            NetConfig::new(owner.clone(), links, u64::from_le_bytes(seed)),
            feed,
            store,
            CmdSink {
                tx: self.cmd_tx.clone(),
                generation: Some(generation),
                storage: None,
                seam: Some(self.drop_seam.clone()),
            },
            wakeup_rx,
            Some(MlsChannel::from_shared(mls_arc.clone())),
        );
        // honest open: every mesh leg starts "connecting" (amber) until its
        // watchdog confirms the subscription with a link_up — from here on,
        // `Ok` means every INBOUND leg is live (outbound trouble surfaces on
        // the first send attempt via NetSendFailed; the transport has no
        // passive outbound probe). A stuck-send flag survives a same-workspace mesh
        // REBUILD (extension) for members still in the mesh — clearing it
        // would launder a genuinely dead outbound leg back to green; only a
        // successful send (NetSendOk) clears it.
        self.delivery.link_down.clear();
        self.delivery.send_stuck.retain(|m, _| peer_names.contains(m));
        for p in &peer_names {
            self.delivery.link_down.insert(p.clone(), "connecting".to_string());
        }
        self.recompute_net_health();
        Some(NetRuntime {
            feed: NetFeed::Real,
            wakeup,
            _supervisor: supervisor,
            _peer_keepalives: Vec::new(),
            context: (owner, self.session.active_workspace.clone()),
            peer_names,
            generation,
            real_crypto: Some((transport_for_persist, mls_arc)),
            mesh: mesh.to_vec(),
        })
    }

    // ---- the Net* command handlers ---------------------------------------

    /// Whether a `Net*` command's mesh incarnation is still the current
    /// one. `None` is the engine-lifetime transport (T2+, tests) and is
    /// always current; a tagged command must match the live mesh — a
    /// delivery from a torn-down demo mesh, already queued behind the
    /// workspace switch, must never reach the new context's (possibly
    /// persisted!) log. This is the transport twin of the old simulator's
    /// "session-only workspaces only" guard.
    pub(crate) fn net_generation_current(&self, generation: Option<u64>) -> bool {
        match generation {
            None => true,
            Some(g) => self.net.as_ref().is_some_and(|n| n.generation == g),
        }
    }

    /// Whether a frame for the storage `of` may land: it is the open one.
    pub(crate) fn may_store(&self, of: Option<&molt_core::WorkspaceId>) -> bool {
        of.map_or(true, |id| self.active.as_ref().is_some_and(|a| a.id == *id))
    }

    /// Whether a command's **workspace scope** is still the open workspace.
    /// The recovery recv loops and mesh-extension tasks live as long as the
    /// workspace stays open — a mesh REBUILD (extension) does not invalidate
    /// them; only a workspace switch/close does (`reset_workspace_state`).
    pub(crate) fn net_scope_current(&self, scope: Option<u64>) -> bool {
        match scope {
            None => true,
            Some(s) => s == self.net_scope,
        }
    }

}

#[cfg(test)]
mod test_support;
#[cfg(test)]
pub(crate) mod delivery_tests;
#[cfg(test)]
pub(crate) use delivery_tests::attach_group;
#[cfg(test)]
mod demo_mesh_tests;
#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod ingest_tests;
#[cfg(test)]
mod presence_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod restore_reset_tests;
#[cfg(test)]
mod resync_field_tests;
#[cfg(test)]
mod keepalive_tests;
#[cfg(test)]
mod seat_report_tests;
#[cfg(test)]
mod seat_restored_tests;
