// SPDX-License-Identifier: GPL-3.0-or-later

//! The RELAY file plane on the engine side (`file_transfer_nostr.md`):
//! the requester's fetch (announced stamp or `FileWanted`), the sharer's
//! lazy series publish and its announcement, the queue-plane request
//! answer, and the size cap derived from the publish budget. The
//! off-actor tasks live in `crate::transfer`.

use super::*;
use molt_net::supervisor::StateStore as _;

type JobHandle = Mutex<Option<molt_storage::StorageHandle>>;

/// A sink may outlive its abort. Revoke its handle before removal or restart.
#[derive(Default)]
pub(crate) struct JobWriters(std::collections::HashMap<MessageId, std::sync::Weak<JobHandle>>);

impl JobWriters {
    fn start(&mut self, id: MessageId, handle: molt_storage::StorageHandle) -> JobWriter {
        self.revoke(&id);
        self.0.retain(|_, slot| slot.strong_count() > 0);
        let writer = Arc::new(Mutex::new(Some(handle)));
        self.0.insert(id, Arc::downgrade(&writer));
        JobWriter(writer)
    }

    pub(crate) fn revoke(&mut self, id: &MessageId) {
        if let Some(slot) = self.0.remove(id).and_then(|w| w.upgrade()) {
            slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        }
    }
}

#[derive(Clone)]
pub(crate) struct JobWriter(Arc<JobHandle>);

impl JobWriter {
    // The check and the nonblocking handoff share the lock. Disk I/O never does.
    fn submit(&self, send: impl FnOnce(&molt_storage::StorageHandle)) {
        if let Some(handle) = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            send(handle);
        }
    }
}

impl crate::transfer::FetchJobStore for JobWriter {
    fn save_job(&self, job: molt_core::FetchJob) {
        self.submit(|h| h.save_fetch_job(job));
    }

    fn remove_job(&self, series: &str) {
        self.submit(|h| h.remove_fetch_job(series));
    }

    fn save_mirror_job(&self, series: &str, job: molt_core::MirrorJob) {
        self.submit(|h| h.save_mirror_job(series, job));
    }

    fn remove_job_mirror(&self, series: &str) {
        self.submit(|h| h.remove_mirror_job(series));
    }
}

/// The relay file plane's working set: `(channel, secrets-to-OPEN,
/// current-secret-to-SEAL)` — the seal half is `None` when the current
/// epoch's exporter is unavailable (a serve must then refuse, never fall
/// back to a stale ring secret).
type FilePlaneContext = (
    molt_net::ritual_net::GroupChannel,
    Vec<[u8; 32]>,
    Option<[u8; 32]>,
);


/// What `file_cap_bytes` says (`docs_archive/files/mirroring.md` §1): absent =
/// no cap, 0 = sharing OFF (FP4 2026-08-16), n = a deliberate cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileCap {
    Off,
    Limit(u64),
    Unlimited,
}

/// What a v1 (legacy, exporter-sealed) series may claim when no cap is
/// set: the old cap was a raisable key, so "no cap" must not read stricter
/// than any value an operator ever raised it to. A v1 fetch reassembles
/// in memory, hence a bound at all.
const LEGACY_V1_FETCH_BOUND: u64 = 1024 * 1024 * 1024;

/// The in-memory bound a v1 fetch allows a series claim: Off → the old
/// 4 MiB default (nothing new is admitted, an insider's claim gets the
/// bound the old build gave it), Limit(n) → n, Unlimited →
/// [`LEGACY_V1_FETCH_BOUND`].
pub(crate) fn v1_fetch_bound(cap: FileCap) -> u64 {
    match cap {
        FileCap::Limit(cap) => cap,
        FileCap::Off => molt_core::LEGACY_FILE_CAP_BYTES,
        FileCap::Unlimited => LEGACY_V1_FETCH_BOUND,
    }
}

/// A parked download asks again this often.
static WANT_REPEAT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(600_000);
/// A download of an expired temporary share fails once its pieces stopped
/// this long.
const EXPIRED_QUIET_SECS: u64 = 600;

pub(crate) fn set_want_repeat(d: std::time::Duration) {
    WANT_REPEAT_MS.store(u64::try_from(d.as_millis()).unwrap_or(u64::MAX), std::sync::atomic::Ordering::SeqCst);
}

fn want_repeat() -> std::time::Duration {
    std::time::Duration::from_millis(WANT_REPEAT_MS.load(std::sync::atomic::Ordering::SeqCst))
}

/// A seat's want for a series is taken up at most this often (askers repeat
/// after a minute at the earliest).
const WANT_REST_SECS: u64 = 30;

/// The job of one v2 share's piece fetch; `started_at` 0 is a stampless
/// park.
fn fetch_job(
    target: &crate::transfer::FetchTarget,
    dest: &crate::transfer::DestSpec,
    key: [u8; 32],
    started_at: u64,
) -> molt_core::FetchJob {
    molt_core::FetchJob {
        series: target.id_hex.clone(),
        key: key.to_vec(),
        count: target.pieces,
        size: target.size,
        root: target.root.clone(),
        checksum: target.checksum.clone(),
        name: target.name.clone(),
        dest: dest.explicit.clone(),
        default_dir: dest.default_dir.clone(),
        started_at,
        held: Vec::new(),
    }
}

/// A want's ranges bounded to the series' layout, each piece once.
pub(crate) fn bounded_want_ranges(ranges: &[(u32, u32)], top: u32) -> Vec<(u32, u32)> {
    let most = ranges.len().min(molt_net::piece_want::PIECE_WANT_MAX_RANGES);
    molt_net::trickle::merged_ranges(ranges.get(..most).unwrap_or_default(), top)
}

impl State {
    pub(crate) fn effective_file_cap(&self) -> FileCap {
        match self.session.settings.file_cap_bytes {
            Some(0) => FileCap::Off,
            Some(cap) => FileCap::Limit(cap),
            None => FileCap::Unlimited,
        }
    }

    /// The RELAY file plane's channel + exporter material, if this
    /// workspace can carry one (`file_transfer_nostr.md`): the same dial
    /// list and rotation seed the group runtime uses, plus the MLS
    /// exporter ring (open) and its head (seal).
    fn nostr_file_context(&self) -> Option<FilePlaneContext> {
        let nostr = self.nostr.as_ref()?;
        let relays = self.dialable_group_relays();
        if relays.is_empty() {
            return None;
        }
        let dialer = self.dialer_for().ok()?;
        let channel =
            molt_net::ritual_net::GroupChannel::new(dialer, relays, nostr.rotation_seed);
        // the CURRENT epoch's secret leads (it seals new series), the ring
        // follows (it opens series sealed before a re-key) — a fresh seat's
        // ring is empty until the first rotation, so the current secret is
        // what makes the plane work at all. The current secret travels
        // SEPARATELY too: a serve must refuse when it is unavailable rather
        // than seal a fresh series under a stale ring epoch nobody past the
        // ring horizon could open (review 2026-08-10).
        let (ring, current) = {
            let g = self.group_net.as_ref()?;
            let m = g.mls.lock().ok()?;
            (m.exporter_ring().to_vec(), m.exporter_secret().ok())
        };
        let mut secrets: Vec<[u8; 32]> = Vec::with_capacity(ring.len() + 1);
        if let Some(c) = current {
            secrets.push(c);
        }
        for s in ring {
            if !secrets.contains(&s) {
                secrets.push(s);
            }
        }
        if secrets.is_empty() {
            return None;
        }
        Some((channel, secrets, current))
    }

    /// The relay file channel alone (no exporter material): what a v2
    /// fetch needs - the pieces open under the FILE's key.
    pub(crate) fn nostr_file_channel(&self) -> Option<molt_net::ritual_net::GroupChannel> {
        let nostr = self.nostr.as_ref()?;
        let relays = self.dialable_group_relays();
        if relays.is_empty() {
            tracing::debug!("file plane: no dialable relay");
            return None;
        }
        let dialer = self.dialer_for().ok()?;
        Some(molt_net::ritual_net::GroupChannel::new(dialer, relays, nostr.rotation_seed))
    }

    /// Download a peer's share over the relay plane: fetch when the
    /// series' publish stamp is known, else park the download and ask the
    /// sharer to publish (lazy) — the `FileServed` announcement resumes it.
    pub(crate) fn nostr_download(
        &mut self,
        id: MessageId,
        target: crate::transfer::FetchTarget,
        dest: crate::transfer::DestSpec,
    ) {
        if let Some(at) = self.files.series.get(&id).copied() {
            self.spawn_nostr_fetch(id, at, target, dest);
            return;
        }
        // waiting has no deadline (`download_progress.md` §4.1): the park
        // persists as a stampless job, so a restart keeps waiting
        if let (Some(key), Some(store)) = (crate::files_state::decode_share_key(&target.key_b64), self.download_store(id)) {
            crate::transfer::FetchJobStore::save_job(&store, fetch_job(&target, &dest, key, 0));
        }
        self.files.pending.insert(id, (target, dest));
        self.set_download_phase(id, molt_core::TransferPhase::Waiting);
        self.send_file_wanted(id);
    }

    /// Ask for a parked download's series (again).
    fn send_file_wanted(&mut self, id: MessageId) {
        let me = self.member();
        let env = self.make_env(me, WorkspaceEvent::FileWanted { id });
        self.record(env);
        if let Some(v) = self.files.downloads.get_mut(&id) {
            v.asked = crate::now_secs();
        }
        tracing::info!(%id, "download want");
    }

    /// The downloads' beat (1 s delivery tick): a parked one asks again
    /// every [`want_repeat`]; a temporary share past its deadline whose
    /// pieces stopped for [`EXPIRED_QUIET_SECS`] fails `expired`.
    pub(crate) fn download_tick(&mut self, now: u64) {
        let repeat = want_repeat().as_secs();
        let due: Vec<MessageId> = self
            .files
            .pending
            .keys()
            .filter(|id| self.files.downloads.get(id).map_or(true, |d| now.saturating_sub(d.asked) >= repeat))
            .copied()
            .collect();
        for id in due {
            self.send_file_wanted(id);
        }
        let expired: Vec<MessageId> = self
            .files
            .downloads
            .iter()
            .filter(|(id, d)| {
                matches!(d.phase.as_str(), "waiting" | "transferring")
                    && now >= d.last_piece.max(d.since).saturating_add(EXPIRED_QUIET_SECS)
                    && self.share_expired(id)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.stop_download(&id);
            self.set_download_phase(id, molt_core::TransferPhase::Failed { reason: "the share expired".to_string() });
        }
    }

    /// Spawn the off-actor series fetch (reports back over the same
    /// `NetFileDone`/`NetFileFailed` path the queue-plane download uses).
    pub(super) fn spawn_nostr_fetch(
        &mut self,
        id: MessageId,
        at: u64,
        target: crate::transfer::FetchTarget,
        dest: crate::transfer::DestSpec,
    ) {
        // a v2 share (a usable content key - the ONE predicate the serve
        // side uses too) fetches its piece series from the series start as
        // a resumable job; a legacy one the exporter-sealed chunk series
        if let Some(key) = crate::files_state::decode_share_key(&target.key_b64) {
            self.spawn_fetch_job(id, fetch_job(&target, &dest, key, at));
            return;
        }
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return;
        };
        let Some((channel, ring, _)) = self.nostr_file_context() else {
            crate::transfer::spawn_file_verdict(
                id,
                Err("no dialable relay or group ring for the file plane".to_string()),
                self.net_scope,
                cmd_tx,
            );
            return;
        };
        let fetch = crate::transfer::spawn_nostr_fetch(
            channel,
            ring,
            id,
            at,
            target,
            dest,
            v1_fetch_bound(self.effective_file_cap()),
            self.net_scope,
            cmd_tx,
        );
        self.files.fetches.retain(|h| !h.is_finished());
        self.files.fetches.push(fetch);
    }

    /// A `FileWanted` broadcast landed: the sharer answers (every member
    /// receives it), by lazily publishing the chunk series — or by
    /// re-announcing a fresh enough stamp, so a burst of requests does not
    /// publish the series N times. With the sharer offline, an elected
    /// whole mirror answers for a persistent share.
    pub(super) fn serve_file_wanted(&mut self, id: MessageId) {
        let me = self.member();
        let Ok((ident, available)) = self.share_identity(&id) else {
            return;
        };
        if ident.by != me {
            self.serve_file_wanted_from_mirror(id);
            return;
        }
        if !available || self.share_expired(&id) || self.files.serving.contains(&id) {
            return;
        }
        let crate::files_state::ShareIdentity { size, key_b64, root, pieces, .. } = ident;
        tracing::info!(%id, "serve want");
        // the size is known here — an over-cap share must not cost a full
        // disk read per request only to be refused inside the publish
        // (review 2026-08-10; the share-time gate makes this an edge)
        let v1_cap = match self.effective_file_cap() {
            FileCap::Off => {
                tracing::warn!(%id, "not serving: file sharing off (file_cap_bytes=0)");
                return;
            }
            FileCap::Limit(cap) if size > cap => {
                tracing::warn!(%id, "not serving a share beyond the file cap");
                return;
            }
            FileCap::Limit(cap) => Some(cap),
            FileCap::Unlimited => None,
        };
        let now = crate::now_secs();
        // An old dump, replay or publish job can predate a clock correction.
        let known = self.series_stamp(id, now);
        // series v2: the trickle sender publishes the pieces at its pace
        // (`docs_archive/files/mirroring.md` §3.2) - the announcement goes out NOW,
        // before the first piece, and every want is answered (a requester
        // that lost the stamp must hear it again). The whole series is
        // queued once, on the first want of a series this node has no
        // stamp for; later gaps are asked for piece by piece (PieceWanted)
        if let Some(key) = crate::files_state::decode_share_key(&key_b64) {
            let started = known.unwrap_or(now);
            self.files.series.insert(id, started);
            self.files.announced.insert(id, now);
            let env = self.make_env(me, WorkspaceEvent::FileServed { id, at: started });
            self.record(env);
            let Some(layout) = molt_net::file_plane::Manifest::layout_for(pieces) else {
                return;
            };
            if known.is_none() {
                self.enqueue_publish_job(
                    id,
                    key,
                    pieces,
                    size,
                    root,
                    molt_net::trickle::whole_series_ranges(layout),
                    started,
                );
            }
            return;
        }
        if let Some(at) = known {
            // a standing series re-announces instead of re-publishing (one
            // stored copy serves everyone within relay retention) — UNLESS
            // this requester evidently just saw the stamp and still asks
            // again: then the series is unfetchable for it (pruned, or
            // sealed under an epoch it cannot open) and only a FRESH
            // publish under the current secret converges (review 2026-08-10)
            let recently_announced = self
                .files.announced
                .get(&id)
                .is_some_and(|t| now.saturating_sub(*t) < 300);
            if now.saturating_sub(at) < 86_400 && !recently_announced {
                self.files.announced.insert(id, now);
                let env = self.make_env(me, WorkspaceEvent::FileServed { id, at });
                self.record(env);
                return;
            }
        }
        let Some(path) = self.files.share_paths.get(&id).cloned() else {
            return;
        };
        let Some((channel, _, current)) = self.nostr_file_context() else {
            return;
        };
        let channel = match self.share_relay_deadline(id) {
            Some(at) => channel.with_file_expiry(at),
            None => channel,
        };
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            return;
        };
        // §5.4: the publish is metered on the SAME persisted hourly budget
        // the resend rounds draw from — the store is how the consumption
        // lands in transport.state
        let Some(store) = self.file_store() else {
            return;
        };
        // a legacy share seals under the CURRENT epoch only — publishing
        // under a stale ring secret would hand out a series fresh seats
        // and post-re-key members can never open
        let Some(exporter) = current else {
            tracing::warn!(%id, "no current exporter secret - not publishing the series");
            return;
        };
        self.files.serving.insert(id);
        crate::transfer::spawn_series_publish(
            channel,
            exporter,
            id,
            path,
            v1_cap,
            store,
            self.net_scope,
            cmd_tx,
        );
    }

    /// The off-actor series publish reported back: clear the in-flight
    /// mark and, on success, announce the stamp to the group (that
    /// announcement is what resumes the requesters' parked fetches).
    pub(crate) fn cmd_net_file_series_published(
        &mut self,
        id: MessageId,
        at: u64,
        generation: Option<u64>,
    ) -> Result<Reply, MoltError> {
        if !self.net_scope_current(generation) {
            return Ok(Reply::Ack);
        }
        self.files.serving.remove(&id);
        if at == 0 {
            return Ok(Reply::Ack); // the publish failed — honest silence, the
                                   // requester's park runs into its watchdog
        }
        self.files.series.insert(id, at);
        self.files.announced.insert(id, crate::now_secs());
        let me = self.member();
        let env = self.make_env(me, WorkspaceEvent::FileServed { id, at });
        self.record(env);
        Ok(Reply::Ack)
    }

    /// A group-authenticated fetch request landed. The broadcast reaches
    /// EVERY member, so **only the sharer answers** — a member that does
    /// not (yet) hold the share, or whose share it isn't, stays completely
    /// silent: a `Refused` from a non-sharer would abort the requester's
    /// fetch of the REAL sharer's bytes (a laggard's refusal racing the
    /// sharer's manifest). Once this node is established as the sharer,
    /// honest refusals (unavailable, path lost) are correct.
    pub(super) fn answer_file_request(&mut self, req: molt_net::transfer::FetchRequest) {
        let Some(transport) = self.net.as_ref().and_then(|n| n.runtime_transport()) else {
            return; // no real mesh → nothing to serve on
        };
        if req.expires < crate::now_secs() {
            tracing::debug!(share = %req.id, "dropping an expired file request");
            return; // the requester is long gone — nobody listens for a refusal
        }
        let Ok(id) = req.id.parse::<MessageId>() else {
            return;
        };
        let me = self.member();
        // silent unless this node is the sharer — never refuse a share we
        // simply don't have; the actual sharer answers
        let is_my_share = matches!(self.chat_by_id(&id), Ok((_, msg)) if msg.from == me)
            || matches!(self.share_identity(&id), Ok((ident, _)) if ident.by == me);
        if !is_my_share {
            return;
        }
        let refuse = |reason: &str| {
            let frame = molt_net::transfer::TransferFrame::Refused {
                id: req.id.clone(),
                reason: reason.to_string(),
            };
            crate::transfer::spawn_send_refusal(transport.clone(), req.reply.clone(), frame);
        };
        let Ok((ident, available)) = self.share_identity(&id) else {
            refuse("the message carries no file");
            return;
        };
        if !available {
            // R21: told apart, because the remedy differs - a removed file
            // is gone, a replaced one needs a new share
            refuse(if self.share_file_changed(&id, ident.size) {
                "the file behind this share was replaced"
            } else {
                "the sharer removed the file - no longer available"
            });
            return;
        }
        // a share past its window is not served, even to a requester whose
        // local check lagged (an honest refusal near the boundary, not a
        // hang); a persisted share has no window
        if self.share_expired(&id) {
            refuse("the share aged out of the chat retention window");
            return;
        }
        let size = ident.size;
        let Some(path) = self.files.share_paths.get(&id).cloned() else {
            refuse("this node no longer knows the shared file's local path");
            return;
        };
        crate::transfer::spawn_file_serve(
            transport,
            path,
            size,
            req.id,
            req.reply,
            self.files.serve_slots.clone(),
        );
    }

    /// Reuse only stamps a peer on the corrected clock could accept.
    fn series_stamp(&mut self, id: MessageId, now: u64) -> Option<u64> {
        let at = *self.files.series.get(&id)?;
        if at > now.saturating_add(WIRE_STAMP_SKEW_SECS) {
            self.files.series.remove(&id);
            return None;
        }
        Some(at)
    }

    /// Whose `FileServed` stamp counts: the sharer's, or a whole holder's -
    /// a mirror re-seeds for an offline sharer, and a forged stamp costs
    /// waiting only (every piece verifies by root).
    pub(crate) fn served_stamp_trusted(&self, id: &MessageId, from: &MemberId) -> bool {
        matches!(self.share_identity(id), Ok((ident, _)) if ident.by == *from)
            || self.mirror_holders().get(id).is_some_and(|h| h.contains(from))
    }

    /// A whole mirror re-seeds a persistent share whose sharer is offline
    /// (`download_progress.md` §4.5): the elected holder publishes its
    /// stored pieces under a fresh stamp and announces it; within a day it
    /// re-announces that stamp instead.
    fn serve_file_wanted_from_mirror(&mut self, id: MessageId) {
        let Ok((ident, _)) = self.share_identity(&id) else {
            return;
        };
        if self.member_online(&ident.by) || !self.is_persistent_share(&id) || self.share_expired(&id) {
            return;
        }
        let Some(key) = crate::files_state::decode_share_key(&ident.key_b64) else {
            return;
        };
        let Some((path, true)) = self.piece_source_if_elected(&id, &ident) else {
            return;
        };
        let now = crate::now_secs();
        let me = self.member();
        let fresh = self.files.announced.get(&id).is_some_and(|t| now.saturating_sub(*t) < 86_400);
        let at = match (fresh, self.series_stamp(id, now)) {
            (true, Some(at)) => at,
            _ => {
                let Some(layout) = molt_net::file_plane::Manifest::layout_for(ident.pieces) else {
                    return;
                };
                self.files.series.insert(id, now);
                self.enqueue_publish_from(
                    id,
                    key,
                    ident.pieces,
                    ident.size,
                    ident.root.clone(),
                    molt_net::trickle::whole_series_ranges(layout),
                    now,
                    path,
                    true,
                );
                tracing::info!(%id, "serve reseed from mirror");
                now
            }
        };
        self.files.announced.insert(id, now);
        let env = self.make_env(me, WorkspaceEvent::FileServed { id, at });
        self.record(env);
    }

    /// Queue `job` for the trickle sender (off the actor), then wake it.
    pub(crate) fn spawn_enqueue_publish(&self, job: molt_core::PublishJob) {
        let Some(store) = self.file_store() else {
            return;
        };
        let waker = self.group_net.as_ref().map(|g| g.trickle.waker());
        tokio::spawn(async move {
            store.update(|s| molt_net::trickle::enqueue_publish(s, job)).await;
            if let Some(w) = waker {
                w.notify_one();
            }
        });
    }

    /// Takes the jobs for `series` back: nobody is to have them any more.
    pub(crate) fn spawn_end_publish(&self, series: Vec<MessageId>) {
        let series: std::collections::BTreeSet<String> = series.iter().map(MessageId::to_string).collect();
        self.spawn_retain_publish(move |j| !series.contains(&j.series));
    }

    /// The same for all files of `book` that travel as none of `series`.
    pub(crate) fn spawn_keep_publish(&self, book: molt_core::ext_store::Book, series: Vec<MessageId>) {
        let series: std::collections::BTreeSet<String> = series.iter().map(MessageId::to_string).collect();
        self.spawn_retain_publish(move |j| j.ext.as_ref().map_or(true, |e| e.book != book) || series.contains(&j.series));
    }

    fn spawn_retain_publish(&self, keep: impl Fn(&molt_core::PublishJob) -> bool + Send + 'static) {
        let (Some(store), Ok(on)) = (self.file_store(), tokio::runtime::Handle::try_current()) else { return };
        on.spawn(async move {
            let end = move |s: &mut molt_core::TransportState| {
                let before = s.file_jobs.publish.len();
                s.file_jobs.publish.retain(|j| keep(j));
                before != s.file_jobs.publish.len()
            };
            store.update(end).await;
        });
    }

    pub(super) fn mirror_store(&mut self, id: MessageId) -> Option<JobWriter> {
        Some(self.files.mirror_writers.start(id, self.active.as_ref()?.handle.clone()))
    }

    pub(super) fn download_store(&mut self, id: MessageId) -> Option<JobWriter> {
        Some(self.files.download_writers.start(id, self.active.as_ref()?.handle.clone()))
    }

    /// The store the file jobs persist through (the workspace's
    /// `transport.state`).
    pub(crate) fn file_store(&self) -> Option<crate::net::FileStateStore> {
        self.active
            .as_ref()
            .map(|a| crate::net::FileStateStore::new(a.handle.clone()))
    }

    /// Queue `ranges` of this node's own v2 share for the trickle sender
    /// (off the actor: the store write awaits), then wake it.
    #[allow(clippy::too_many_arguments)]
    fn enqueue_publish_job(
        &mut self,
        id: MessageId,
        key: [u8; 32],
        pieces: u32,
        size: u64,
        root: String,
        ranges: Vec<(u32, u32)>,
        started_at: u64,
    ) {
        let Some(path) = self.files.share_paths.get(&id).cloned() else {
            return;
        };
        self.enqueue_publish_from(id, key, pieces, size, root, ranges, started_at, path, false);
    }

    /// [`Self::enqueue_publish_job`] from a source: the shared file, or a
    /// mirror's piece directory (`stored`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue_publish_from(
        &mut self,
        id: MessageId,
        key: [u8; 32],
        pieces: u32,
        size: u64,
        root: String,
        ranges: Vec<(u32, u32)>,
        started_at: u64,
        path: std::path::PathBuf,
        stored: bool,
    ) {
        let Some(store) = self.file_store() else {
            return;
        };
        let waker = self.group_net.as_ref().map(|g| g.trickle.waker());
        let job = molt_core::PublishJob {
            series: id.to_string(),
            key: key.to_vec(),
            path: path.display().to_string(),
            count: pieces,
            size,
            root,
            ranges,
            next: 0,
            started_at,
            stored,
            wiki_base: false,
            vault: None,
            ext: None,
            expires_at: self.share_relay_deadline(id),
        };
        tokio::spawn(async move {
            let series = job.series.clone();
            let mut queued = false;
            store
                .update(|s| {
                    // A queued whole job would suppress a fresh start. Keep its progress for range requests.
                    let latest = crate::now_secs().saturating_add(WIRE_STAMP_SKEW_SECS);
                    if job.started_at <= latest && s.file_jobs.publish.iter().any(|j| j.series == series && j.started_at > latest) {
                        let layout = molt_net::file_plane::Manifest::layout_for(job.count);
                        if layout.is_some_and(|l| job.ranges == molt_net::trickle::whole_series_ranges(l)) {
                            s.file_jobs.publish.retain(|j| j.series != series);
                        }
                    }
                    queued = molt_net::trickle::enqueue_publish(s, job);
                    queued
                })
                .await;
            tracing::debug!(series = %series, queued, "file trickle: job enqueued");
            if let Some(w) = waker {
                w.notify_one();
            }
        });
    }

    /// Whether `from`'s want for `id` is taken up now, and noted if so.
    pub(crate) fn want_heard(&mut self, from: &MemberId, id: MessageId, pieces: bool) -> bool {
        let now = crate::now_secs();
        let rest = WANT_REST_SECS.min(want_repeat().as_secs() / 2);
        self.files.wants_heard.retain(|_, at| now.saturating_sub(*at) < rest);
        if self.files.wants_heard.contains_key(&(from.clone(), id, pieces)) {
            return false;
        }
        self.files.wants_heard.insert((from.clone(), id, pieces), now);
        true
    }

    /// A `PieceWanted` landed: the lowest-named ONLINE holder answers -
    /// the sharer from its file, a complete mirror from its store - with
    /// exactly the ranges asked, bounded to the series' layout.
    pub(crate) fn cmd_net_piece_wanted(
        &mut self,
        from: &MemberId,
        id: MessageId,
        ranges: Vec<(u32, u32)>,
    ) -> Result<Reply, MoltError> {
        let me = self.member();
        if *from == me {
            return Ok(Reply::Ack);
        }
        // vault S3a: a payload every seat must hold, past the share,
        // mirror and cap gates below
        if self.serve_vault_pieces(from, id, &ranges) {
            return Ok(Reply::Ack);
        }
        if !self.want_heard(from, id, true) {
            tracing::debug!(%from, %id, "piece_want=rested");
            return Ok(Reply::Ack);
        }
        // every seat holds the files of records from outside as well
        if self.serve_ext_files(from, id, &ranges) {
            return Ok(Reply::Ack);
        }
        if self.serve_vault_base_pieces(from, id, &ranges) {
            return Ok(Reply::Ack);
        }
        // K6: the folded wiki base is a series without a share behind it
        if self.serve_wiki_base_pieces(from, id, &ranges) {
            return Ok(Reply::Ack);
        }
        let Ok((ident, _)) = self.share_identity(&id) else {
            return Ok(Reply::Ack);
        };
        if self.share_expired(&id) {
            return Ok(Reply::Ack);
        }
        let Some(key) = crate::files_state::decode_share_key(&ident.key_b64) else {
            return Ok(Reply::Ack);
        };
        match self.effective_file_cap() {
            FileCap::Off => return Ok(Reply::Ack),
            FileCap::Limit(cap) if ident.size > cap => return Ok(Reply::Ack),
            _ => {}
        }
        let Some(source) = self.piece_source_if_elected(&id, &ident) else {
            return Ok(Reply::Ack);
        };
        let Some(layout) = molt_net::file_plane::Manifest::layout_for(ident.pieces) else {
            return Ok(Reply::Ack);
        };
        let ranges = bounded_want_ranges(&ranges, layout.top);
        if ranges.is_empty() {
            return Ok(Reply::Ack);
        }
        let started = self.files.series.get(&id).copied().unwrap_or_else(crate::now_secs);
        tracing::debug!(%from, %id, ranges = ranges.len(), stored = source.1, "file trickle: pieces wanted");
        self.enqueue_publish_from(id, key, ident.pieces, ident.size, ident.root, ranges, started, source.0, source.1);
        Ok(Reply::Ack)
    }

    /// The running fetch asks: send a `PieceWanted` for what it misses.
    pub(crate) fn cmd_net_piece_want_send(
        &mut self,
        id: MessageId,
        ranges: Vec<(u32, u32)>,
    ) -> Result<Reply, MoltError> {
        if let Some(group) = self.group_net.as_ref() {
            let want = molt_net::piece_want::PieceWanted::new(self.member(), id.to_string(), ranges);
            group.handle.publish_control(want.to_frame());
            if let Some(v) = self.files.downloads.get_mut(&id) {
                v.asked = crate::now_secs();
            }
            tracing::info!(%id, "download piece want");
        }
        Ok(Reply::Ack)
    }

    /// At open: seed the series stamps from the persisted publish jobs,
    /// wake the trickle, and resume every unfinished fetch job at its
    /// bitmap (`docs_archive/files/mirroring.md` §3.2 - a restart resumes, never
    /// restarts).
    pub(crate) fn resume_file_jobs(&mut self, state: &molt_core::TransportState) {
        self.load_mirror(state);
        for job in &state.file_jobs.publish {
            if let Ok(id) = job.series.parse::<MessageId>() {
                self.files.series.entry(id).or_insert(job.started_at);
            }
        }
        // a mirror job's stamp too: the worker resumes it from the relays
        // without the sharer online
        for (series, job) in &state.mirror.jobs {
            if let Ok(id) = series.parse::<MessageId>() {
                self.files.series.entry(id).or_insert(job.started_at);
            }
        }
        if let Some(group) = self.group_net.as_ref() {
            group.trickle.wake();
        }
        for job in state.file_jobs.fetch.clone() {
            let Ok(id) = job.series.parse::<MessageId>() else {
                continue;
            };
            self.files.downloads.insert(
                id,
                molt_core::DownloadView { size: job.size, since: crate::now_secs(), ..Default::default() },
            );
            // a park: it waits on, asking again
            if job.started_at == 0 {
                let target = crate::transfer::FetchTarget {
                    id_hex: job.series.clone(),
                    name: job.name.clone(),
                    size: job.size,
                    checksum: job.checksum.clone(),
                    key_b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &job.key),
                    pieces: job.count,
                    root: job.root.clone(),
                };
                let dest = crate::transfer::DestSpec { explicit: job.dest.clone(), default_dir: job.default_dir.clone() };
                self.nostr_download(id, target, dest);
                continue;
            }
            self.files.series.insert(id, job.started_at);
            let held = u32::try_from(job.held_indices().len()).unwrap_or(u32::MAX);
            let percent = crate::chat::percent_of(held, job.count);
            self.set_download_phase(id, molt_core::TransferPhase::Progress { percent, held, of: job.count });
            self.spawn_fetch_job(id, job);
        }
    }

    /// Run one v2 fetch job off the actor (fresh or resumed).
    fn spawn_fetch_job(&mut self, id: MessageId, job: molt_core::FetchJob) {
        let (Some(cmd_tx), Some(store)) = (self.cmd_tx.upgrade(), self.download_store(id)) else {
            return;
        };
        let Some(channel) = self.nostr_file_channel() else {
            crate::transfer::spawn_file_verdict(
                id,
                Err("no dialable relay for the file plane".to_string()),
                self.net_scope,
                cmd_tx,
            );
            return;
        };
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        self.files.dl_cancel.insert(id, cancel);
        let fetch = crate::transfer::spawn_nostr_fetch_v2(channel, id, job, store, self.net_scope, cmd_tx, cancelled);
        self.files.fetches.retain(|h| !h.is_finished());
        self.files.fetches.push(fetch);
    }

    /// The fetch task's request is ready: record the `FileRequested` event
    /// (the outbox ships it to every peer; the sharer answers).
    pub(crate) fn cmd_net_file_request_ready(
        &mut self,
        id: MessageId,
        ct: String,
    ) -> Result<Reply, MoltError> {
        // the share must still exist and be available — the honest guard
        // before broadcasting a request every member will decrypt
        let (_, available) = self.share_identity(&id)?;
        if !available {
            return Err(MoltError::FileUnavailable(id));
        }
        let me = self.member();
        let env = self.make_env(me, WorkspaceEvent::FileRequested { ct });
        self.record(env);
        Ok(Reply::Ack)
    }
}
