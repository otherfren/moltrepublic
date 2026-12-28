// SPDX-License-Identifier: GPL-3.0-or-later

//! The mirror gossip on the engine side (`docs_archive/files/mirroring.md` §3.4):
//! this seat's declaration and hold status go out as control frames -
//! at runtime start, on change, periodically - and every member's come in
//! and persist in `transport.state`, so "who mirrors what" reads locally.

use std::collections::HashMap;
use std::path::PathBuf;

use super::*;
use crate::files_state::{FileState, FilesState, ShareIdentity};
use molt_core::{MirrorDecl, MirrorFileView, MirrorHold, MirrorMemberView, MirrorView, ProposalState, Surface};
use molt_net::mirror_gossip::{MirrorDeclFrame, MirrorStatusFrame, MirrorWhoFrame};
use molt_net::supervisor::StateStore as _;

/// How often the declaration repeats unchanged.
const DECL_REPEAT_SECS: u64 = 6 * 3_600;
/// The least time between two status frames (a change sends the next one
/// after this; an unchanged status repeats every five minutes).
const STATUS_MIN_SECS: u64 = 60;
const STATUS_REPEAT_SECS: u64 = 5 * 60;
/// A holder answers a `MirrorWho` at most this often.
const WHO_ANSWER_SECS: u64 = 3_600;
/// An owed declaration waits at least this long after the last one.
const DECL_MIN_SECS: u64 = 5;
/// The first and the longest pause between two asks for missing
/// capabilities.
const CAPS_ASK_MIN_SECS: u64 = 10;
const CAPS_ASK_MAX_SECS: u64 = 3_600;
/// A half-collected status generation is dropped after this.
const PAGES_STALE_SECS: u64 = 600;
/// How long a job no fold knows stays an orphan before its pieces go:
/// the vault answer's OD2 cap (`docs_archive/chain/effect_gate_plan.md` §8).
const MIRROR_ORPHAN_GRACE_SECS: u64 = 24 * 3_600;
/// A `FileWanted` the worker sent for a series' stamp is asked again
/// after this if no announcement came.
const PENDING_RETRY_SECS: u64 = 600;

#[cfg(test)]
thread_local! {
    /// Test-only: run the gossip tick without a group runtime.
    pub(crate) static GOSSIP_UP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static STATUS_FRAMES: std::cell::RefCell<Vec<MirrorStatusFrame>> = const { std::cell::RefCell::new(Vec::new()) };
    static REFUSE_PAGE: std::cell::Cell<Option<u16>> = const { std::cell::Cell::new(None) };
}
/// A non-elected holder answers a `PieceWanted` repeated after this (the
/// requester repeats every 30 minutes).
const PIECE_FALLBACK_SECS: u64 = 15 * 60;
/// A want episode outlives one repeat of the requester.
const PIECE_WANT_EPISODE_SECS: u64 = 2 * 3_600;
/// A failed mirror fetch is not retried before this has passed.
const FAIL_BACKOFF_SECS: u64 = 600;
/// The worker plans this often (rides the 1 s delivery tick).
const PLAN_EVERY_SECS: u64 = 5;

/// A share and the height of the block its effect waits on.
type Waiting = (MessageId, u64);
/// Mirror fetches running at once: the relays, not the disk, are the
/// bottleneck, and one at a time IS the pull pacing.
const MIRROR_FETCHES_AT_ONCE: usize = 1;

/// A capability an enabling vote waits for and a restore request names.
fn is_gate_cap(c: &str) -> bool {
    [
        molt_core::chain::BLOCK_V2_CAP,
        molt_core::chain::RANK_CAP,
        molt_core::chain::FINAL_HOLD_CAP,
        molt_core::chain::VAULT_ROTATION_CAP,
        molt_core::chain::CONSULATE_CAP,
        molt_core::diplomacy::DIPLOMACY_CAP,
        molt_core::chain::CONSULATE_BOTS_CAP,
        molt_core::chain::CHAIN_LOCK_CAP,
        molt_core::board_marks::TASK_MARKS_CAP,
        molt_core::ext_store::EXT_FILES_CAP,
    ]
    .contains(&c)
}

/// This build's compiled switches that a capability follows.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ready {
    pub(crate) rotation: bool,
    pub(crate) consulate: bool,
    pub(crate) diplomacy: bool,
    pub(crate) bots: bool,
}

pub(crate) const READY: Ready = Ready {
    rotation: crate::VAULT_ROTATION_READY,
    consulate: molt_core::chain::CONSULATE_READY,
    diplomacy: molt_core::diplomacy::DIPLOMACY_READY,
    bots: molt_core::chain::CONSULATE_BOTS_READY,
};

/// What this build knows and, with `lock`, announces in its declaration
/// and its restore request.
pub(crate) fn own_caps(lock: bool) -> Vec<String> {
    caps_of(lock, READY)
}

pub(crate) fn caps_of(lock: bool, ready: Ready) -> Vec<String> {
    let mut caps = vec![
        molt_core::chain::RESTORE_CONSENT_V2_CAP.to_string(),
        molt_core::chain::BLOCK_V2_CAP.to_string(),
        molt_core::chain::RANK_CAP.to_string(),
        molt_core::chain::FINAL_HOLD_CAP.to_string(),
        molt_core::board_marks::TASK_MARKS_CAP.to_string(),
        molt_core::ext_store::EXT_FILES_CAP.to_string(),
    ];
    if ready.rotation {
        caps.push(molt_core::chain::VAULT_ROTATION_CAP.to_string());
    }
    if ready.consulate {
        caps.push(molt_core::chain::CONSULATE_CAP.to_string());
    }
    if ready.diplomacy {
        caps.push(molt_core::diplomacy::DIPLOMACY_CAP.to_string());
    }
    if ready.bots {
        caps.push(molt_core::chain::CONSULATE_BOTS_CAP.to_string());
    }
    if lock {
        caps.push(molt_core::chain::CHAIN_LOCK_CAP.to_string());
    }
    caps
}

impl State {
    /// Adopt the persisted gossip at open.
    pub(crate) fn load_mirror(&mut self, state: &molt_core::TransportState) {
        self.files.mirror = state.mirror.clone();
    }

    /// Write the gossip copy back (off the actor; the storage merge
    /// carries these fields beside the cursors - the jobs have their own
    /// messages and are left alone).
    fn persist_mirror(&self) {
        let Some(store) = self.file_store() else {
            return;
        };
        let mirror = self.files.mirror.clone();
        tokio::spawn(async move {
            store
                .update(|s| {
                    s.mirror.on = mirror.on;
                    s.mirror.quota = mirror.quota;
                    s.mirror.rev = mirror.rev;
                    s.mirror.decls = mirror.decls;
                    s.mirror.status = mirror.status;
                    true
                })
                .await;
        });
    }

    fn publish_mirror_frame(&self, frame: Vec<u8>) -> bool {
        #[cfg(test)]
        if GOSSIP_UP.with(std::cell::Cell::get) {
            if let Ok(status) = MirrorStatusFrame::from_frame(&frame) {
                if REFUSE_PAGE.with(std::cell::Cell::get) == Some(status.page) {
                    return false;
                }
                STATUS_FRAMES.with_borrow_mut(|out| out.push(status));
            }
            return true;
        }
        if let Some(group) = self.group_net.as_ref() {
            return group.handle.publish_control(frame);
        }
        // the queue mesh (the test transport): one ping per leg
        let Some(net) = self.net.as_ref().filter(|n| n.is_real()) else {
            return false;
        };
        let (Some(transport), Some(group)) = (net.runtime_transport(), net.group_arc()) else {
            return false;
        };
        let peers: Vec<PeerLink> = net.mesh().iter().filter_map(PeerLink::from_mesh).collect();
        for peer in &peers {
            tokio::spawn(Self::send_ping(transport.clone(), group.clone(), peer.clone(), frame.clone()));
        }
        !peers.is_empty()
    }

    /// The declaration doubles as the seat's status frame (its build's
    /// capabilities, §7e): out as soon as a transport is up, then every
    /// [`DECL_REPEAT_SECS`]. Rides the 1 s delivery tick.
    pub(crate) fn mirror_decl_tick(&mut self, now: u64) {
        let sent = self.files.mirror_decl_sent;
        // B7: a changed lock capability is news at once
        let cap_changed = self.chain.lock.announced != Some(self.lock_cap_on());
        let owed = self.files.mirror_decl_due && now.saturating_sub(sent) >= DECL_MIN_SECS;
        if sent == 0 || cap_changed || owed || now.saturating_sub(sent) >= DECL_REPEAT_SECS {
            self.send_mirror_decl(now);
        }
        self.ask_missing_caps(now);
    }

    /// R10: a seat lacking a roster peer's capabilities asks for the
    /// declarations (a `MirrorWho`; this build answers with its
    /// declaration), backing off to an hour while one stays silent.
    fn ask_missing_caps(&mut self, now: u64) {
        if now < self.files.mirror_caps_ask_at || self.seats_without_caps().is_empty() {
            return;
        }
        let frame = MirrorWhoFrame { v: molt_net::mirror_gossip::MIRROR_V, by: self.member() };
        if self.publish_mirror_frame(frame.to_frame()) {
            let backoff = self.files.mirror_caps_backoff.clamp(CAPS_ASK_MIN_SECS / 2, CAPS_ASK_MAX_SECS / 2) * 2;
            self.files.mirror_caps_backoff = backoff;
            self.files.mirror_caps_ask_at = now + backoff;
        }
    }

    /// Roster seats this seat has no declaration from, or none since their
    /// restore handed them to a new device.
    pub(crate) fn seats_without_caps(&self) -> Vec<MemberId> {
        let me = self.member();
        let known = self.active.as_ref().map(|a| &a.prefs.seat_caps);
        self.roster()
            .into_iter()
            .filter(|m| *m != me && (!known.is_some_and(|k| k.contains_key(m)) || self.seat_unheard(m)))
            .collect()
    }

    /// R10: the audience changed (a seat restored or joined): declare again
    /// and ask for what is missing, at once.
    pub(crate) fn mirror_audience_changed(&mut self) {
        self.files.mirror_decl_due = true;
        self.files.mirror_caps_ask_at = 0;
        self.files.mirror_caps_backoff = 0;
    }

    /// This seat's declaration, as the members see it.
    fn own_decl(&self) -> MirrorDecl {
        MirrorDecl {
            on: self.files.mirror.on,
            quota: self.files.mirror.quota,
            rev: self.files.mirror.rev,
        }
    }

    /// This seat's declaration as it goes on the wire at `now`.
    pub(crate) fn mirror_decl_frame(&self, now: u64) -> MirrorDeclFrame {
        let decl = self.own_decl();
        MirrorDeclFrame {
            v: molt_net::mirror_gossip::MIRROR_V,
            by: self.member(),
            on: decl.on,
            quota: decl.quota,
            rev: decl.rev,
            caps: own_caps(self.lock_cap_on()),
            at: now,
            build: crate::net::seat_report::BUILD.to_string(),
        }
    }

    fn send_mirror_decl(&mut self, now: u64) {
        let frame = self.mirror_decl_frame(now);
        if self.publish_mirror_frame(frame.to_frame()) {
            self.files.mirror_decl_due = false;
            self.chain.lock.announced = Some(self.lock_cap_on());
            // never 0, the "not yet sent" mark
            self.files.mirror_decl_sent = now.max(1);
        }
    }

    /// What this seat holds: its own available v2 shares, whole, and the
    /// series it mirrors (verified pieces of the count).
    pub(crate) fn own_mirror_holds(&self) -> Vec<MirrorHold> {
        let me = self.member();
        let mut ids: Vec<MessageId> = self.files.share_paths.keys().copied().collect();
        ids.sort_unstable_by_key(|id| id.to_string());
        let states = self.files_state();
        let deleted = |id: &MessageId| matches!(states.get(id), Some(FileState::Deleted(_)));
        let mut out: Vec<MirrorHold> = ids
            .into_iter()
            .filter_map(|id| {
                // The source may have vanished since the hash worker finished.
                if !self.files.share_paths.get(&id)?.is_file() {
                    return None;
                }
                let (ident, available) = self.share_identity_in(&states, &id).ok()?;
                (ident.by == me && available && !ident.key_b64.is_empty() && !deleted(&id))
                    .then_some(MirrorHold { id, held: ident.pieces, of: ident.pieces })
            })
            .collect();
        for (series, job) in &self.files.mirror.jobs {
            let Ok(id) = series.parse::<MessageId>() else {
                continue;
            };
            if deleted(&id) {
                continue;
            }
            let held = if job.complete {
                job.count
            } else {
                self.files.mirror_progress.get(&id).copied().unwrap_or_else(|| job.held_count())
            };
            out.push(MirrorHold { id, held, of: job.count });
        }
        out
    }

    /// This seat's copy of a share: `(held, of)` - whole for an own share,
    /// the job's progress for a mirrored one, nothing otherwise.
    pub(crate) fn mirror_held_of(&self, id: &MessageId, mine: bool, pieces: u32) -> (u32, u32) {
        if mine {
            return (pieces, pieces);
        }
        match self.files.mirror.jobs.get(&id.to_string()) {
            Some(job) if job.complete => (job.count, job.count),
            Some(job) => (
                self.files.mirror_progress.get(id).copied().unwrap_or_else(|| job.held_count()),
                job.count,
            ),
            None => (0, pieces),
        }
    }

    /// Bytes the mirror folder holds (the quota's counter).
    fn mirror_used(&self) -> u64 {
        self.files.mirror.jobs.values().map(|j| j.bytes).sum()
    }

    /// The mirror folder of the open republic (`prefs.mirror_dir`, else
    /// `<workspace root>/../mirror/<republic-id>/`).
    pub(crate) fn mirror_dir(&self) -> Option<PathBuf> {
        let active = self.active.as_ref()?;
        if !active.prefs.mirror_dir.is_empty() {
            return Some(molt_storage::expand_tilde(&active.prefs.mirror_dir));
        }
        let root = molt_storage::expand_tilde(&self.session.settings.workspace_dir);
        Some(root.join("..").join("mirror").join(&active.id))
    }

    pub(crate) fn member_online(&self, member: &str) -> bool {
        if *member == self.member() {
            return true;
        }
        let now = self.presence_now();
        let last_seen = self.member_last_seen(member);
        self.presence_of(member, last_seen, now) != 2
    }

    /// Whether THIS seat answers a want for `id` (the lowest-named online
    /// holder does; any holder answers a want repeated after
    /// [`PIECE_FALLBACK_SECS`], once per that window), and from where: the
    /// shared file, or the mirror's piece directory (`stored`).
    pub(crate) fn piece_source_if_elected(
        &mut self,
        id: &MessageId,
        ident: &crate::files_state::ShareIdentity,
    ) -> Option<(PathBuf, bool)> {
        let me = self.member();
        let holders = self.mirror_holders();
        let elected = holders.get(id)?.iter().find(|m| self.member_online(m))? == &me;
        let now = crate::now_secs();
        let wants = &mut self.files.piece_wants;
        wants.retain(|_, w| now.saturating_sub(w.0) < PIECE_WANT_EPISODE_SECS);
        let w = wants.entry(*id).or_insert((now, None));
        // a claimed hold is unproven: a silent elected seat must not starve the want
        if !elected {
            let repeated = now >= w.0.saturating_add(PIECE_FALLBACK_SECS);
            let rested = w.1.map_or(true, |t| now >= t.saturating_add(PIECE_FALLBACK_SECS));
            if !(repeated && rested) {
                return None;
            }
            w.1 = Some(now);
        }
        if ident.by == me {
            return self.files.share_paths.get(id).cloned().map(|p| (p, false));
        }
        let complete = self.files.mirror.jobs.get(&id.to_string()).is_some_and(|j| j.complete);
        if !complete {
            return None;
        }
        Some((self.mirror_dir()?.join(id.to_string()), true))
    }

    /// Whether a mirror job's share is no longer worth holding (effect gate
    /// E-M): gone in the current fold AND gone by evidence final at `F` - a
    /// delete, or an unpersisted window that ended. A share no fold knows
    /// goes only under the orphan rule.
    pub(crate) fn mirror_job_gone(&self, now: &FilesState, at_final: &FilesState, series: &str) -> bool {
        let Ok(id) = series.parse::<MessageId>() else {
            return true;
        };
        let gone_now = match now.get(&id) {
            Some(FileState::Persistent(_)) => false,
            Some(FileState::Unpersisted(..)) => self.share_gone_in(now, &id),
            Some(FileState::Deleted(_)) | None => true,
        };
        gone_now
            && match at_final.get(&id) {
                Some(FileState::Persistent(_)) => false,
                Some(FileState::Unpersisted(..)) => self.share_gone_in(at_final, &id),
                Some(FileState::Deleted(_)) => true,
                None => {
                    self.mirror_orphan(now, at_final, &id)
                        && self.files.mirror_orphans.get(&id).is_some_and(|since| {
                            self.presence_now().saturating_sub(*since) >= MIRROR_ORPHAN_GRACE_SECS
                        })
                }
            }
    }

    /// A job no fold knows, with `F` at the head and no open Files card
    /// naming it (a displaced persist reopens one, unless it was
    /// materialized here - hence the grace).
    fn mirror_orphan(&self, now: &FilesState, at_final: &FilesState, id: &MessageId) -> bool {
        if now.contains_key(id) || at_final.contains_key(id) {
            return false;
        }
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let hex = id.to_string();
        self.fire_height() == head
            && !self.proposals.values().any(|p| {
                p.surface == Surface::Files
                    && p.state == ProposalState::Proposed
                    && p.payload.get("id").and_then(serde_json::Value::as_str) == Some(hex.as_str())
            })
    }

    /// The beat's destructive half, decided against the fold at `F`: my
    /// deleted shares' paths are forgotten (E-F), gone series dropped
    /// (E-M; the sharer's own file is never in the mirror folder). Hands
    /// back both folds.
    pub(crate) fn settle_gone_shares(&mut self) -> (FilesState, FilesState) {
        let now = self.files_state();
        let at_final = self.files_state_final();
        self.forget_final_deletes(&now, &at_final);
        let clock = self.presence_now();
        let orphans: Vec<MessageId> = self
            .files
            .mirror
            .jobs
            .keys()
            .filter_map(|series| series.parse::<MessageId>().ok())
            .filter(|id| self.mirror_orphan(&now, &at_final, id))
            .collect();
        self.files.mirror_orphans.retain(|id, _| orphans.contains(id));
        for id in orphans {
            self.files.mirror_orphans.entry(id).or_insert(clock);
        }
        let gone: Vec<String> = self
            .files
            .mirror
            .jobs
            .keys()
            .filter(|series| self.mirror_job_gone(&now, &at_final, series))
            .cloned()
            .collect();
        for series in gone {
            if let Ok(id) = series.parse::<MessageId>() {
                self.files.mirror_orphans.remove(&id);
            }
            self.drop_mirror(&series);
        }
        (now, at_final)
    }

    /// E-F and E-M waiting for final, with the height of the newest Files
    /// block above `F` naming the share: `(path forgets, mirror drops)`.
    pub(crate) fn files_effects_waiting(&self) -> (Vec<Waiting>, Vec<Waiting>) {
        let (now, at_final) = (self.files_state(), self.files_state_final());
        let deleted = |f: &FilesState, id: &MessageId| matches!(f.get(id), Some(FileState::Deleted(_)));
        let mut forgets: Vec<(MessageId, u64)> = self
            .files
            .share_paths
            .keys()
            .filter(|id| deleted(&now, id) && !deleted(&at_final, id))
            .filter_map(|id| Some((*id, self.files_block_above_final(id)?)))
            .collect();
        // gone in the current fold by a vote, never an orphan: a displaced
        // persist may re-seal
        let gone_by_vote = |id: &MessageId| match now.get(id) {
            Some(FileState::Deleted(_)) => true,
            Some(FileState::Unpersisted(..)) => self.share_gone_in(&now, id),
            Some(FileState::Persistent(_)) | None => false,
        };
        let mut drops: Vec<(MessageId, u64)> = self
            .files
            .mirror
            .jobs
            .keys()
            .filter(|series| !self.mirror_job_gone(&now, &at_final, series))
            .filter_map(|series| series.parse::<MessageId>().ok())
            .filter(|id| gone_by_vote(id))
            .filter_map(|id| Some((id, self.files_block_above_final(&id)?)))
            .collect();
        forgets.sort_unstable_by_key(|(id, h)| (*h, id.to_string()));
        drops.sort_unstable_by_key(|(id, h)| (*h, id.to_string()));
        (forgets, drops)
    }

    /// The newest held block above `F` applying a Files op on `id`.
    fn files_block_above_final(&self, id: &MessageId) -> Option<u64> {
        let (f, hex) = (self.fire_height(), id.to_string());
        self.chain.blocks.iter().rev().take_while(|b| b.height > f).find_map(|b| match &b.change {
            molt_core::ChainChange::Applied { surface: Surface::Files, payload, .. }
                if payload.get("id").and_then(serde_json::Value::as_str) == Some(hex.as_str()) =>
            {
                Some(b.height)
            }
            _ => None,
        })
    }

    /// OD3 for E-F and E-M: what [`Self::files_effects_waiting`] lists
    /// fires now; `(forgotten, dropped)`.
    pub(crate) fn files_release(&mut self) -> (usize, usize) {
        let (forgets, drops) = self.files_effects_waiting();
        for (id, height) in &forgets {
            tracing::info!(id = %id, height, "file_forget=released");
            self.forget_share_path(id);
        }
        for (id, height) in &drops {
            tracing::info!(id = %id, height, "mirror_drop=released");
            self.files.mirror_orphans.remove(id);
            self.drop_mirror(&id.to_string());
        }
        (forgets.len(), drops.len())
    }

    /// The next share to mirror: persistent v2 shares of others in the
    /// current fold (not waiting for final: that would cost durability)
    /// that this seat does not hold complete and is not fetching; the
    /// least mirrored first, the older share on a tie.
    pub(crate) fn mirror_candidate(&self, now: &FilesState) -> Option<(MessageId, ShareIdentity)> {
        let me = self.member();
        let holders = self.mirror_holders();
        now.iter()
            .filter_map(|(id, st)| match st {
                FileState::Persistent(ident) => Some((*id, ident.clone())),
                FileState::Unpersisted(..) | FileState::Deleted(_) => None,
            })
            .filter(|(id, ident)| {
                ident.by != me
                    && !ident.key_b64.is_empty()
                    && !self.files.mirror.jobs.get(&id.to_string()).is_some_and(|j| j.complete)
                    && !self.files.mirror_fetches.contains_key(id)
                    && !self.files.mirror_pending.contains_key(id)
                    && !self.files.mirror_failed.contains_key(id)
            })
            .map(|(id, ident)| {
                let mirrors = holders.get(&id).map_or(0, Vec::len);
                (mirrors, ident.shared_ts, id, ident)
            })
            .min_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.to_string().cmp(&b.2.to_string())))
            .map(|(_, _, id, ident)| (id, ident))
    }

    /// The worker's planning beat (`docs_archive/files/mirroring.md` §3.3), every
    /// five seconds: drop what a final unpersist or delete freed, resume or start the
    /// least-mirrored persistent share this seat does not hold (one fetch
    /// at a time), stop at the quota with ONE notice.
    pub(crate) fn mirror_worker_tick(&mut self, now: u64) {
        if self.group_net.is_none() || now.saturating_sub(self.files.mirror_planned_at) < PLAN_EVERY_SECS {
            return;
        }
        self.files.mirror_planned_at = now;
        self.files.mirror_fetches.retain(|_, h| !h.is_finished());
        // an unanswered ask is asked again; a failure's backoff expires
        self.files
            .mirror_pending
            .retain(|_, asked| now.saturating_sub(*asked) < PENDING_RETRY_SECS);
        self.files.mirror_failed.retain(|_, until| *until > now);
        let (now_fold, _) = self.settle_gone_shares();
        if !self.files.mirror.on {
            return;
        }
        if self.files.mirror_fetches.len() >= MIRROR_FETCHES_AT_ONCE {
            return;
        }
        let Some((id, ident)) = self.mirror_candidate(&now_fold) else {
            return;
        };
        let used = self.mirror_used();
        let already = self.files.mirror.jobs.get(&id.to_string()).map_or(0, |j| j.bytes);
        if used.saturating_sub(already).saturating_add(ident.size) > self.files.mirror.quota {
            if !self.files.mirror_quota_noted {
                self.files.mirror_quota_noted = true;
                self.session.notice = format!("mirror-quota:{used}:{}", self.files.mirror.quota);
                self.emit_session(SessionScope::Full);
            }
            return;
        }
        match self.files.series.get(&id).copied() {
            Some(at) => self.start_mirror(id, at),
            None => {
                // the sharer's stamp is what the fetch subscribes from
                self.files.mirror_pending.insert(id, now);
                let env = self.make_env(self.member(), WorkspaceEvent::FileWanted { id });
                self.record(env);
            }
        }
    }

    /// Run (or resume) the mirror fetch of `id` from the series start `at`.
    pub(crate) fn start_mirror(&mut self, id: MessageId, at: u64) {
        if self.files.mirror_fetches.contains_key(&id) {
            return;
        }
        let Ok((ident, _)) = self.share_identity(&id) else {
            return;
        };
        let Some(key) = crate::files_state::decode_share_key(&ident.key_b64) else {
            return;
        };
        let (Some(cmd_tx), Some(store), Some(dir)) = (self.cmd_tx.upgrade(), self.mirror_store(id), self.mirror_dir())
        else {
            return;
        };
        let Some(channel) = self.nostr_file_channel() else {
            return;
        };
        let series = id.to_string();
        let job = self
            .files
            .mirror
            .jobs
            .get(&series)
            .cloned()
            .unwrap_or(molt_core::MirrorJob {
                count: ident.pieces,
                size: ident.size,
                root: ident.root.clone(),
                key: key.to_vec(),
                started_at: at,
                held: Vec::new(),
                complete: false,
                bytes: 0,
            });
        self.files.mirror.jobs.insert(series.clone(), job.clone());
        let handle = crate::transfer::spawn_mirror_fetch(
            channel,
            id,
            dir.join(&series),
            job,
            store,
            self.net_scope,
            cmd_tx,
        );
        self.files.mirror_fetches.insert(id, handle);
    }

    /// Forget a mirrored series: its fetch, its pieces, its job.
    fn drop_mirror(&mut self, series: &str) {
        if let Ok(id) = series.parse::<MessageId>() {
            self.files.mirror_pending.remove(&id);
            self.files.mirror_writers.revoke(&id);
            if let Some(h) = self.files.mirror_fetches.remove(&id) {
                h.abort();
            }
            self.files.mirror_progress.remove(&id);
            self.release_mirror_rider(id);
        }
        self.files.mirror.jobs.remove(series);
        self.files.mirror_quota_noted = false;
        if let Some(dir) = self.mirror_dir() {
            let dir = dir.join(series);
            tokio::task::spawn_blocking(move || {
                let _ = std::fs::remove_dir_all(dir);
            });
        }
        if let Some(active) = self.active.as_ref() {
            active.handle.remove_mirror_job(series);
        }
    }

    /// The running fetch verified more pieces.
    pub(crate) fn cmd_net_mirror_progress(&mut self, id: MessageId, held: u32, bytes: u64) -> Result<Reply, MoltError> {
        let Some(job) = self.files.mirror.jobs.get_mut(&id.to_string()) else {
            return Ok(Reply::Ack);
        };
        self.files.mirror_progress.insert(id, held);
        job.bytes = bytes;
        let of = job.count;
        // a download riding this mirror shows its progress
        if self.files.await_mirror.contains_key(&id) && of > 0 {
            let size = self.files.downloads.get(&id).map_or(0, |d| d.size);
            let block = u64::try_from(molt_net::file_plane::PIECE_PAYLOAD_LEN).unwrap_or(0);
            let plain = u64::from(held).saturating_mul(block).min(size);
            self.note_download_progress(id, plain, size, held, of);
        }
        Ok(Reply::Ack)
    }

    /// The mirror a download rode ended: assemble from it, or fetch on
    /// the relay plane after all.
    fn release_mirror_rider(&mut self, id: MessageId) {
        let Some((target, dest)) = self.files.await_mirror.remove(&id) else {
            return;
        };
        if !self.download_running(&id) {
            return;
        }
        match (self.mirrored_byte_source(&id), self.cmd_tx.upgrade()) {
            (Some(source), Some(cmd_tx)) => {
                self.set_download_phase(id, molt_core::TransferPhase::Verifying);
                crate::transfer::spawn_mirror_assembly(source, id, target, dest, self.net_scope, cmd_tx);
            }
            _ => self.nostr_download(id, target, dest),
        }
    }

    /// The fetch ended: complete (say so to the members) or failed (gone).
    pub(crate) fn cmd_net_mirror_done(
        &mut self,
        id: MessageId,
        ok: bool,
        reason: String,
        bytes: u64,
    ) -> Result<Reply, MoltError> {
        self.files.mirror_fetches.remove(&id);
        let series = id.to_string();
        if ok {
            if let Some(job) = self.files.mirror.jobs.get_mut(&series) {
                job.complete = true;
                job.bytes = bytes;
            }
            self.files.mirror_progress.remove(&id);
            let now = crate::now_secs();
            self.note_mirror_holds_changed(now);
            self.release_mirror_rider(id);
        } else {
            tracing::warn!(%id, reason = %reason, "mirror: fetch failed");
            self.files.mirror.jobs.remove(&series);
            self.files.mirror_progress.remove(&id);
            self.files
                .mirror_failed
                .insert(id, crate::now_secs().saturating_add(FAIL_BACKOFF_SECS));
            self.release_mirror_rider(id);
        }
        Ok(Reply::Ack)
    }

    fn send_mirror_status(&mut self, now: u64, holds: Vec<MirrorHold>) {
        let last = self.files.mirror_status_sent;
        if last != 0 && now.saturating_sub(last) < STATUS_MIN_SECS {
            self.files.mirror_status_due = true;
            return;
        }
        let wire: Vec<(String, u32, u32)> = holds
            .iter()
            .map(|h| (h.id.to_string(), h.held, h.of))
            .collect();
        let serving = self.own_serving();
        let mut sent = true;
        for (i, mut page) in MirrorStatusFrame::pages(self.member(), &wire, now).into_iter().enumerate() {
            if i == 0 {
                page.serving.clone_from(&serving);
            }
            if self.publish_mirror_frame(page.to_frame()) {
                // Even one accepted page starts the minute.
                self.files.mirror_status_sent = now.max(1);
            } else {
                sent = false;
                break;
            }
        }
        self.files.mirror_status_due = !sent;
        if sent {
            self.files.mirror_status_last = holds;
            self.files.serving_sent = serving;
        }
    }

    /// The share series this seat publishes right now, for the status.
    fn own_serving(&self) -> Vec<(String, u32, u32, String)> {
        let Some(group) = self.group_net.as_ref() else {
            return Vec::new();
        };
        let bases: Vec<String> = [
            self.wiki_base_series().map(|s| s.id.to_string()),
            self.vault_base_series().map(|s| s.id.to_string()),
        ]
        .into_iter()
        .flatten()
        .collect();
        serving_series(&group.trickle.status(), &bases)
    }

    /// `read_uploads`' `serving`: this seat publishing the share now.
    pub(crate) fn serving_view(&self, id: &MessageId) -> Option<molt_core::ServeView> {
        let v = self.group_net.as_ref()?.trickle.status().remove(&id.to_string())?;
        (v.published < v.of).then_some(v)
    }

    /// A member's status named what it publishes: that replaces what it
    /// said before (display only - a forged report misleads a bar).
    pub(crate) fn note_remote_serving(&mut self, from: &MemberId, serving: Vec<(MessageId, molt_core::ServeView)>) {
        if *from == self.member() || !self.roster().contains(from) {
            return;
        }
        self.files.serve_remote.retain(|_, (by, _)| by != from);
        for (id, view) in serving {
            self.files.serve_remote.insert(id, (from.clone(), view));
        }
    }

    /// The periodic beat (rides the presence tick): the declaration at
    /// start and every six hours, the status when it changed (at most
    /// once a minute) and unchanged every five minutes, ONE ask at start.
    pub(crate) fn mirror_gossip_tick(&mut self, now: u64) {
        if !self.mirror_up() {
            return;
        }
        let holds = self.own_mirror_holds();
        let since = now.saturating_sub(self.files.mirror_status_sent);
        // serving progress: at most once a minute, like a holds change
        let changed = self.files.mirror_status_due || holds != self.files.mirror_status_last || self.own_serving() != self.files.serving_sent;
        if status_due(self.files.mirror_status_sent == 0, changed, !holds.is_empty(), since) {
            self.send_mirror_status(now, holds);
        }
        if !self.files.mirror_who_asked {
            let frame = MirrorWhoFrame { v: molt_net::mirror_gossip::MIRROR_V, by: self.member() };
            self.files.mirror_who_asked = self.publish_mirror_frame(frame.to_frame());
        }
        // a generation whose pages stopped coming is forgotten
        self.files
            .mirror_pages
            .retain(|_, (_, _, since, _)| now.saturating_sub(*since) < PAGES_STALE_SECS);
    }

    fn mirror_up(&self) -> bool {
        #[cfg(test)]
        if GOSSIP_UP.with(std::cell::Cell::get) {
            return true;
        }
        self.group_net.is_some()
    }

    /// An own share changed (added, removed): say so at once when the
    /// minute allows, else the tick catches it.
    pub(crate) fn note_mirror_holds_changed(&mut self, now: u64) {
        if !self.mirror_up() {
            return;
        }
        let holds = self.own_mirror_holds();
        if holds != self.files.mirror_status_last {
            self.send_mirror_status(now, holds);
        }
    }

    /// The consent switch and the quota (`set_mirror`, both surfaces).
    pub(crate) fn cmd_set_mirror(&mut self, on: bool, quota_bytes: u64) -> Result<Reply, MoltError> {
        let now = crate::now_secs();
        let m = &mut self.files.mirror;
        m.on = on;
        m.quota = quota_bytes;
        m.rev = now.max(m.rev.saturating_add(1));
        self.files.mirror_quota_noted = false;
        self.files.mirror_planned_at = 0;
        // consent withdrawn: the running fetch stops now (what is stored
        // stays; the switch back on resumes it at its bitmap)
        if !on {
            for (_, fetch) in self.files.mirror_fetches.drain() {
                fetch.abort();
            }
            self.files.mirror_pending.clear();
        }
        self.persist_mirror();
        self.send_mirror_decl(now);
        Ok(Reply::Ack)
    }

    /// The mirror folder (GUI/config-only): the series folders move with
    /// it - one rename each, BEFORE the worker re-plans, so the new folder
    /// is never half-built by a fetch while the move runs; a folder that
    /// already exists at the target stays, the job re-checks its pieces.
    pub(crate) fn cmd_set_mirror_dir(&mut self, path: String) -> Result<Reply, MoltError> {
        let old = self.mirror_dir();
        let Some(active) = self.active.as_mut() else {
            return Err(MoltError::Engine("no open workspace".into()));
        };
        active.prefs.mirror_dir = path.trim().to_string();
        active.handle.set_prefs(active.prefs.clone());
        let new = self.mirror_dir();
        if let (Some(old), Some(new)) = (old, new) {
            if old != new {
                for (_, fetch) in self.files.mirror_fetches.drain() {
                    fetch.abort();
                }
                if old.is_dir() {
                    let _ = std::fs::create_dir_all(&new);
                    let entries = std::fs::read_dir(&old).map(|it| it.flatten().collect::<Vec<_>>()).unwrap_or_default();
                    for entry in entries {
                        let target = new.join(entry.file_name());
                        if target.exists() {
                            continue;
                        }
                        if let Err(e) = std::fs::rename(entry.path(), &target) {
                            tracing::warn!(error = %e, series = %entry.file_name().to_string_lossy(), "mirror: a series folder did not move - it starts over");
                        }
                    }
                    let _ = std::fs::remove_dir(&old);
                }
            }
        }
        self.files.mirror_planned_at = 0;
        Ok(Reply::Ack)
    }

    /// A member's declaration landed: last wins by revision; its
    /// capabilities follow every declaration (a recovered seat restarts
    /// its revision).
    #[allow(clippy::too_many_arguments)] // the frame's fields, as the wire carries them
    pub(crate) fn cmd_net_mirror_decl(
        &mut self,
        from: &MemberId,
        on: bool,
        quota: u64,
        rev: u64,
        caps: Vec<String>,
        at: u64,
        build: &str,
    ) -> Result<Reply, MoltError> {
        if *from == self.member() || !self.roster().contains(from) {
            return Ok(Reply::Ack);
        }
        // an unstamped one (an older build) may be backlog
        if at > 0 {
            self.note_frame_heard(from, at);
        }
        let newer = self.files.mirror.decls.get(from).map_or(true, |d| rev >= d.rev);
        if newer {
            self.files.mirror.decls.insert(from.clone(), MirrorDecl { on, quota, rev });
            self.persist_mirror();
        }
        // until its re-key merged here a restored seat speaks with its old leaf
        if !self.recovery.unfinished.contains(from) && self.caps_fresh(from, at) {
            self.remember_caps(from, caps);
            self.note_seat_build(from, build);
            self.push_outbox_reach();
        }
        Ok(Reply::Ack)
    }

    /// T4: a declaration's capabilities are newer than the ones taken: by
    /// the sender's clock; an unstamped one (an older build) after a
    /// stamped one only once a repeat period passed (a real downgrade
    /// repeats; a reordered stale frame does not).
    fn caps_fresh(&mut self, from: &MemberId, at: u64) -> bool {
        let now = self.presence_now();
        let fresh = match self.files.caps_at.get(from) {
            None => true,
            Some(&(seen, _)) if at > 0 => at >= seen,
            Some(&(0, _)) => true,
            Some(&(_, taken)) => now.saturating_sub(taken) >= DECL_REPEAT_SECS,
        };
        if fresh {
            self.files.caps_at.insert(from.clone(), (at, now));
        }
        fresh
    }

    /// The member's last announced capabilities, kept in the prefs (they
    /// travel with an export, so a restored copy still mints v2). Only the
    /// ones this build knows: a peer's list must not outgrow the prefs cap.
    fn remember_caps(&mut self, from: &MemberId, mut caps: Vec<String>) {
        let Some(a) = &mut self.active else {
            return;
        };
        let ours = own_caps(true);
        caps.retain(|c| ours.contains(c));
        caps.sort();
        caps.dedup();
        // an empty list is kept: "declared without" differs from "unheard"
        if a.prefs.seat_caps.get(from) == Some(&caps) {
            return;
        }
        a.prefs.seat_caps.insert(from.clone(), caps);
        a.handle.set_prefs(a.prefs.clone());
    }

    /// A `Restored` block hands `member`'s seat to a new device: the old
    /// one's gate capabilities no longer hold and the seat counts as unheard
    /// until it declares. The consent capability stays (§7e counts the
    /// last announcement). Once per restored anchor.
    pub(crate) fn forget_seat_caps(&mut self, member: &str, anchor: &str) {
        if member == self.member() || self.files.caps_forgotten.get(member).is_some_and(|a| a == anchor) {
            return;
        }
        self.files.caps_forgotten.insert(member.to_string(), anchor.to_string());
        self.files.caps_at.remove(member);
        let kept = self.active.as_ref().and_then(|a| a.prefs.seat_caps.get(member)).cloned();
        if let Some(mut kept) = kept {
            kept.retain(|c| !is_gate_cap(c));
            self.remember_caps(&member.to_string(), kept);
        }
    }

    /// Whether seat `m` announced `cap`; `None` = never, or not since its
    /// restore handed it to a new device.
    pub(crate) fn seat_announced(&self, m: &str, cap: &str) -> Option<bool> {
        if self.seat_unheard(m) {
            return None;
        }
        let known = self.active.as_ref().and_then(|a| a.prefs.seat_caps.get(m))?;
        Some(known.iter().any(|c| c == cap))
    }

    /// A restore forgot the seat's gate capabilities and nothing was heard since.
    fn seat_unheard(&self, m: &str) -> bool {
        self.files.caps_forgotten.contains_key(m) && !self.files.caps_at.contains_key(m)
    }

    /// A welcomed restore's request named only the gate capabilities its
    /// device runs: those replace the seat's, the rest stay until it declares.
    pub(crate) fn replace_gate_caps(&mut self, from: &MemberId, caps: &[String]) {
        let mut kept = self.active.as_ref().and_then(|a| a.prefs.seat_caps.get(from)).cloned().unwrap_or_default();
        kept.retain(|c| !is_gate_cap(c));
        kept.extend(caps.iter().filter(|c| is_gate_cap(c)).cloned());
        self.remember_caps(from, kept);
        // heard: an unstamped take, so any later declaration still wins
        let now = self.presence_now();
        self.files.caps_at.insert(from.clone(), (0, now));
    }

    /// A member's hold status landed - one page of a generation: the
    /// generation replaces what the member said before once every page
    /// arrived; a newer generation drops a half-collected older one.
    pub(crate) fn cmd_net_mirror_status(
        &mut self,
        from: &MemberId,
        holds: Vec<MirrorHold>,
        gen: u64,
        page: u16,
        pages: u16,
    ) -> Result<Reply, MoltError> {
        if *from == self.member() || !self.roster().contains(from) || pages == 0 || page >= pages {
            return Ok(Reply::Ack);
        }
        let complete = if pages == 1 {
            self.files.mirror_pages.remove(from);
            Some(holds)
        } else {
            let now = crate::now_secs();
            let entry = self
                .files
                .mirror_pages
                .entry(from.clone())
                .or_insert_with(|| (gen, pages, now, std::collections::BTreeMap::new()));
            if entry.0 > gen {
                return Ok(Reply::Ack); // a straggler of an older generation
            }
            if entry.0 < gen || entry.1 != pages {
                *entry = (gen, pages, now, std::collections::BTreeMap::new());
            }
            entry.3.insert(page, holds);
            if entry.3.len() == usize::from(pages) {
                let (_, _, _, collected) = self.files.mirror_pages.remove(from).unwrap_or_default();
                Some(collected.into_values().flatten().collect())
            } else {
                None
            }
        };
        if let Some(holds) = complete {
            for id in self.sole_holds_dropped(from, &holds) {
                let relay_held = self.files.series.contains_key(&id);
                tracing::warn!(seat = %from, share = %id, relay_held, "persisted share lost its only holder");
            }
            self.files.mirror.status.insert(from.clone(), holds);
            self.persist_mirror();
        }
        Ok(Reply::Ack)
    }

    /// A member asks who holds what: answer with this seat's status, at
    /// most once an hour.
    pub(crate) fn cmd_net_mirror_who(&mut self, from: &MemberId) -> Result<Reply, MoltError> {
        if *from == self.member() {
            return Ok(Reply::Ack);
        }
        // R10: the asker may lack this seat's capabilities (it joined after
        // the last declaration)
        self.files.mirror_decl_due = true;
        let now = crate::now_secs();
        // an empty status answers too: it replaces a restored seat's old
        // device's claim if the first beat's publish was lost
        if now.saturating_sub(self.files.mirror_who_answered) >= WHO_ANSWER_SECS {
            self.files.mirror_who_answered = now;
            self.send_mirror_status(now, self.own_mirror_holds());
        }
        Ok(Reply::Ack)
    }

    /// Who holds a share whole: every member whose status says `held ==
    /// of` for it, plus this seat for its own shares.
    pub(crate) fn mirror_holders(&self) -> HashMap<MessageId, Vec<MemberId>> {
        let mut out: HashMap<MessageId, Vec<MemberId>> = HashMap::new();
        // own shares are whole; a running mirror job is not a holder yet
        for hold in self.own_mirror_holds() {
            if hold.held == hold.of && hold.of > 0 {
                out.entry(hold.id).or_default().push(self.member());
            }
        }
        // a seat that left the roster keeps its stored status: it holds nothing here
        let roster = self.roster();
        for (member, holds) in self.files.mirror.status.iter().filter(|(m, _)| roster.contains(m)) {
            for hold in holds {
                if hold.held == hold.of && hold.of > 0 {
                    let holders = out.entry(hold.id).or_default();
                    if !holders.contains(member) {
                        holders.push(member.clone());
                    }
                }
            }
        }
        for holders in out.values_mut() {
            holders.sort_unstable();
        }
        out
    }

    /// Gap 24: the persisted shares only `seat` holds whole.
    pub(crate) fn sole_files_of(&self, seat: &str) -> u32 {
        let holders = self.mirror_holders();
        let n = self
            .files_state()
            .iter()
            .filter(|(id, st)| {
                matches!(st, FileState::Persistent(_))
                    && holders.get(*id).is_some_and(|h| matches!(h.as_slice(), [one] if one == seat))
            })
            .count();
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    /// [`Self::sole_files_of`] for an open `restore_member` card, else 0.
    pub(crate) fn restore_sole_files(&self, p: &molt_core::ProposalRecord) -> u32 {
        let restore = p.state == ProposalState::Proposed
            && p.payload.get("op").and_then(serde_json::Value::as_str) == Some("restore_member");
        match p.payload.get("member").and_then(serde_json::Value::as_str) {
            Some(seat) if restore => self.sole_files_of(seat),
            _ => 0,
        }
    }

    /// Log a registered restore card whose seat alone holds persisted shares.
    pub(crate) fn note_restore_card(&self, id: u64, seat: &str) {
        let n = self.sole_files_of(seat);
        if n > 0 {
            tracing::warn!(card = id, seat, sole_files = n, "restore_card");
        }
    }

    /// The persisted shares `member` alone held whole that `holds` (its
    /// replacing status) no longer holds.
    pub(crate) fn sole_holds_dropped(&self, member: &MemberId, holds: &[MirrorHold]) -> Vec<MessageId> {
        let whole = |h: &MirrorHold| h.held == h.of && h.of > 0;
        let Some(before) = self.files.mirror.status.get(member) else {
            return Vec::new();
        };
        let kept: std::collections::HashSet<MessageId> = holds.iter().filter(|h| whole(h)).map(|h| h.id).collect();
        let dropped: Vec<MessageId> = before
            .iter()
            .filter(|h| whole(h) && !kept.contains(&h.id))
            .map(|h| h.id)
            .collect();
        if dropped.is_empty() {
            return dropped;
        }
        let holders = self.mirror_holders();
        let states = self.files_state();
        let mut out: Vec<MessageId> = dropped
            .into_iter()
            .filter(|id| holders.get(id).is_some_and(|hs| hs.as_slice() == std::slice::from_ref(member)))
            .filter(|id| matches!(states.get(id), Some(FileState::Persistent(_))))
            .collect();
        out.sort_unstable_by_key(ToString::to_string);
        out.dedup();
        out
    }

    /// `read_mirror`: this seat's switch and quota, every member's
    /// declaration, and per share who holds it.
    pub(crate) fn mirror_view(&self) -> MirrorView {
        let me = self.member();
        let members = self
            .roster()
            .into_iter()
            .map(|member| {
                let decl = if member == me {
                    Some(self.own_decl())
                } else {
                    self.files.mirror.decls.get(&member).cloned()
                };
                MirrorMemberView {
                    known: decl.is_some(),
                    on: decl.as_ref().is_some_and(|d| d.on),
                    quota: decl.as_ref().map_or(0, |d| d.quota),
                    rev: decl.as_ref().map_or(0, |d| d.rev),
                    member,
                }
            })
            .collect();
        let holders = self.mirror_holders();
        let files = self
            .uploads_view()
            .into_iter()
            .map(|u| MirrorFileView {
                holders: holders.get(&u.id).cloned().unwrap_or_default(),
                held: u.mirror_held,
                of: u.mirror_of,
                id: u.id,
                name: u.name,
            })
            .collect();
        MirrorView {
            on: self.files.mirror.on,
            quota: self.files.mirror.quota,
            used: self.mirror_used(),
            dir: self.mirror_dir().map(|d| d.display().to_string()).unwrap_or_default(),
            members,
            files,
        }
    }
}

/// The status beat: once per runtime even when empty (a restored seat's
/// new device must replace its old device's claim), a change at most
/// once a minute, a non-empty list every five minutes.
fn status_due(never_sent: bool, changed: bool, has_holds: bool, since: u64) -> bool {
    never_sent || (changed && since >= STATUS_MIN_SECS) || (has_holds && since >= STATUS_REPEAT_SECS)
}

/// The series this seat publishes now, for the serving gossip: shares
/// only. A base series is no share; it travels in `status.bases`.
fn serving_series(
    status: &HashMap<String, molt_core::ServeView>,
    bases: &[String],
) -> Vec<(String, u32, u32, String)> {
    let mut out: Vec<(String, u32, u32, String)> = status
        .iter()
        .filter(|(series, v)| v.published < v.of && !bases.contains(series))
        .map(|(series, v)| (series.clone(), v.published, v.of, v.gate.clone()))
        .collect();
    out.sort();
    out.truncate(molt_net::mirror_gossip::MIRROR_STATUS_MAX_SERVING);
    out
}

#[cfg(test)]
mod serving_tests {
    use super::serving_series;
    use molt_core::ServeView;
    use std::collections::HashMap;

    /// A base series the trickle reports is no share: the serving gossip
    /// lists shares only, and a base never crowds a share out of the page.
    #[test]
    fn a_base_series_is_no_share_in_the_serving_gossip() {
        let view = |published: u32, of: u32, gate: &str| ServeView {
            published,
            of,
            gate: gate.to_string(),
            ..Default::default()
        };
        let mut status = HashMap::new();
        status.insert("share-a".to_string(), view(1, 10, ""));
        status.insert("base-wiki".to_string(), view(0, 120, "outbox"));
        status.insert("share-done".to_string(), view(10, 10, ""));
        let bases = vec!["base-wiki".to_string()];
        let out = serving_series(&status, &bases);
        assert_eq!(out, vec![("share-a".to_string(), 1, 10, String::new())]);
    }
}

#[cfg(test)]
mod status_due_tests {
    use super::{status_due, STATUS_MIN_SECS, STATUS_REPEAT_SECS};

    /// Gap 24: the first beat of a runtime speaks even with nothing held,
    /// so a restored seat's new device replaces its old device's claim.
    #[test]
    fn the_first_status_of_a_runtime_goes_out_even_when_empty() {
        assert!(status_due(true, false, false, 0), "never sent, nothing held");
        assert!(!status_due(false, false, false, STATUS_REPEAT_SECS * 10), "empty and unchanged stays quiet");
        assert!(!status_due(false, true, false, STATUS_MIN_SECS - 1), "a change waits the minute");
        assert!(status_due(false, true, false, STATUS_MIN_SECS));
        assert!(status_due(false, false, true, STATUS_REPEAT_SECS));
    }
}

#[cfg(test)]
mod caps_tests {
    use super::own_caps;
    use molt_core::chain::{RANK_CAP, RESTORE_CONSENT_V2_CAP};

    /// Gap 18 rests on it: a build that announces the rank mints v2, in
    /// the declaration and in a restore request alike (both use `own_caps`).
    #[test]
    fn every_rank_capable_list_carries_the_v2_consent() {
        for lock in [false, true] {
            let caps = own_caps(lock);
            assert!(caps.iter().any(|c| c == RANK_CAP));
            assert!(caps.iter().any(|c| c == RESTORE_CONSENT_V2_CAP), "lock={lock}");
        }
    }
}

#[cfg(test)]
mod share_tests {
    use super::{GOSSIP_UP, REFUSE_PAGE, STATUS_FRAMES, STATUS_MIN_SECS};
    use molt_core::MessageId;

    fn frames() -> Vec<super::MirrorStatusFrame> {
        STATUS_FRAMES.take()
    }

    fn share(st: &mut crate::State, dir: &std::path::Path, n: u8) -> String {
        let path = dir.join(format!("{n}.txt"));
        std::fs::write(&path, b"abc").expect("a file");
        let at = std::fs::metadata(&path).and_then(|m| m.modified()).expect("a time");
        let at = at.duration_since(std::time::UNIX_EPOCH).expect("after 1970").as_secs();
        let path = path.to_string_lossy().into_owned();
        let (id, ident) = (molt_core::MessageId([n; 16]), ("aa".repeat(22), 1, "cd".repeat(32)));
        st.cmd_net_file_shared(format!("{n}.txt"), 3, "TXT".into(), at, "ab".repeat(32), path, molt_core::ChannelRef::Group, id, ident)
            .expect("shared");
        assert_eq!(st.own_mirror_holds().len(), usize::from(n));
        id.to_string()
    }

    /// The peers hear of a new share's hold at once, not with the next beat;
    /// the minute between two statuses stays.
    #[test]
    fn a_fresh_share_says_its_hold_at_once() {
        let mut st = crate::tests::plain_state();
        let tmp = tempfile::tempdir().expect("tmp");
        GOSSIP_UP.set(true);
        let one = share(&mut st, tmp.path(), 1);
        let first = frames();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].holds, [(one.clone(), 1, 1)]);
        let two = share(&mut st, tmp.path(), 2);
        st.mirror_gossip_tick(first[0].gen + STATUS_MIN_SECS - 1);
        assert!(frames().is_empty());
        st.mirror_gossip_tick(first[0].gen + STATUS_MIN_SECS);
        let next = frames();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].holds, [(one, 1, 1), (two, 1, 1)]);
    }

    fn mirror(st: &mut crate::State, id: MessageId) {
        st.files.mirror.jobs.insert(id.to_string(), molt_core::MirrorJob {
            count: 1, size: 3, root: String::new(), key: vec![0; 32], started_at: 1,
            held: Vec::new(), complete: false, bytes: 0,
        });
    }

    #[test]
    fn a_mirror_completion_waits_for_the_minute_after_a_share() {
        let mut st = crate::tests::plain_state();
        let tmp = tempfile::tempdir().expect("tmp");
        GOSSIP_UP.set(true);
        share(&mut st, tmp.path(), 1);
        let at = frames()[0].gen;
        let id = MessageId([3; 16]);
        mirror(&mut st, id);
        st.cmd_net_mirror_done(id, true, String::new(), 3).expect("complete");
        assert!(frames().is_empty());
        st.mirror_gossip_tick(at + STATUS_MIN_SECS);
        assert!(frames()[0].holds.contains(&(id.to_string(), 1, 1)));
    }

    #[test]
    fn a_who_waits_for_the_minute_even_when_nothing_changed() {
        let mut st = crate::tests::plain_state();
        GOSSIP_UP.set(true);
        st.mirror_gossip_tick(crate::now_secs());
        let at = frames()[0].gen;
        st.cmd_net_mirror_who(&"peer".into()).expect("who");
        st.mirror_gossip_tick(at + STATUS_MIN_SECS - 1);
        assert!(frames().is_empty());
        st.mirror_gossip_tick(at + STATUS_MIN_SECS);
        assert_eq!(frames().len(), 1);
        st.mirror_gossip_tick(at + 2 * STATUS_MIN_SECS);
        assert!(frames().is_empty());
    }

    #[test]
    fn a_partial_status_waits_a_minute_then_retries_all_pages() {
        let mut st = crate::tests::plain_state();
        GOSSIP_UP.set(true);
        for n in 1..=molt_net::mirror_gossip::MIRROR_STATUS_MAX_HOLDS + 1 {
            mirror(&mut st, MessageId(u128::try_from(n).expect("small id").to_be_bytes()));
        }
        REFUSE_PAGE.set(Some(1));
        st.mirror_gossip_tick(100);
        assert_eq!(frames().len(), 1);
        REFUSE_PAGE.set(None);
        st.mirror_gossip_tick(100 + STATUS_MIN_SECS - 1);
        assert!(frames().is_empty());
        st.mirror_gossip_tick(100 + STATUS_MIN_SECS);
        let pages = frames();
        assert_eq!(pages.iter().map(|p| p.page).collect::<Vec<_>>(), [0, 1]);
        assert!(pages.iter().all(|p| p.gen == 100 + STATUS_MIN_SECS));
    }
}

#[cfg(test)]
mod write_tests {
    use crate::chain::test_support::Builder;
    use crate::transfer::FetchJobStore;
    use molt_core::MessageId;

    #[tokio::test]
    async fn second_removal_withdraws_a_pending_mirror_start_and_ignores_late_progress() {
        let mut st = crate::tests::plain_state();
        let id = MessageId([7; 16]);
        st.files.mirror_pending.insert(id, 1);
        st.drop_mirror(&id.to_string());
        st.cmd_net_mirror_progress(id, 1, 100).expect("progress");
        // A late FileServed must no longer be able to start this fetch.
        assert_eq!((st.files.mirror_pending.contains_key(&id), st.files.mirror_progress.contains_key(&id)), (false, false));
    }

    #[tokio::test]
    async fn second_late_mirror_save_cannot_revive_a_removed_job() {
        let seats = ["a", "b", "c"];
        let b = Builder::new(&seats, 2);
        let (mut st, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "a", &seats);
        let id = MessageId([8; 16]);
        let series = id.to_string();
        let stale = st.mirror_store(id).expect("old run");
        let job = molt_core::MirrorJob {
            count: 1, size: 2, root: String::new(), key: vec![], started_at: 1, held: vec![], complete: false, bytes: 0,
        };
        stale.save_mirror_job(&series, job.clone());
        st.drop_mirror(&series);
        // A sink with unsaved progress can drop after the abort and removal.
        stale.save_mirror_job(&series, job.clone());
        let h = st.active.as_ref().expect("active").handle.clone();
        assert!(!h.load_transport_state().await.mirror.jobs.contains_key(&series));
        let next = st.mirror_store(id).expect("new run");
        next.save_mirror_job(&series, job);
        stale.remove_job_mirror(&series);
        st.close_active_storage();
        let ts = molt_storage::open_workspace(&dir).expect("open").0.read_transport_state();
        assert!(ts.mirror.jobs.contains_key(&series));
    }

    #[tokio::test]
    async fn second_late_cancel_cannot_remove_a_restarted_download() {
        let seats = ["a", "b", "c"];
        let b = Builder::new(&seats, 2);
        let (mut st, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "a", &seats);
        let id = MessageId([9; 16]);
        let series = id.to_string();
        let stale = st.download_store(id).expect("old run");
        let (cancel, _rx) = tokio::sync::watch::channel(false);
        st.files.dl_cancel.insert(id, cancel);
        st.stop_download(&id);
        let next = st.download_store(id).expect("new run");
        next.save_job(molt_core::FetchJob {
            series: series.clone(), key: vec![], count: 1, size: 2, root: String::new(), checksum: String::new(),
            name: "test".into(), dest: None, default_dir: String::new(), started_at: 1, held: vec![],
        });
        stale.remove_job(&series);
        st.close_active_storage();
        let ts = molt_storage::open_workspace(&dir).expect("open").0.read_transport_state();
        assert_eq!(ts.file_jobs.fetch.len(), 1);
    }
}
