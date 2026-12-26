// SPDX-License-Identifier: GPL-3.0-or-later

//! A restore this coordinator sealed and still finishes
//! (`docs_archive/ritual/recovery_ritual.md`, "Sealed, not yet re-keyed"):
//! a re-key held for an unreachable group (C.2), and a newer run on the
//! same link taking over a restore whose device never spoke (C.7). Both
//! ride the engine snapshot, one entry per seat.

use molt_core::ChainChange;

use crate::chain::{AnchorFirst, PendingRecovery, Relinkable};
use crate::{SessionScope, State};

/// Notice prefix: a held re-key ran.
pub(crate) const RECOVER_RESUMED: &str = "recover-resumed:";
/// Notice prefix: a newer run on the same link replaced a dead one.
pub(crate) const RESTORE_SUPERSEDED: &str = "restore-superseded:";
/// Notice prefix: the seat's re-key lost a contest; its link heals it.
pub(crate) const RESTORE_REKEY_LOST: &str = "restore-rekey-lost:";
/// Re-keys of one run after a lost one, before a person is asked.
const REKEYS_AGAIN: u32 = 3;
/// How long another seat's re-key settles before the next one: its
/// Welcome's hold and the way to its device.
const REKEY_SETTLE_SECS: u64 = crate::nostr_ritual::WELCOME_HOLD.as_secs() + 3;
/// Least time between two sealed reports to one run.
const REPORT_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(10);

fn card_anchor(card: &ChainChange) -> &str {
    match card {
        ChainChange::Membership { nostr_pk: Some(a), .. } => a,
        _ => "",
    }
}

/// A stored ticket is the ticket, or its fingerprint after a restart.
fn same_ticket(stored: &str, ticket: &str) -> bool {
    stored == ticket || stored == crate::chain::ticket_print(ticket)
}

impl State {
    /// The fingerprint of a kept request's ticket (a reopened one holds it).
    fn print_of(&self, member: &str, ticket: &str) -> String {
        if self.recovery.printed.contains(member) {
            ticket.to_string()
        } else {
            crate::chain::ticket_print(ticket)
        }
    }

    /// Remember when a verified run started (its request's `started`).
    pub(crate) fn note_run_started(&mut self, attempt: &str, started: u64) {
        const KEPT: usize = 64;
        let runs = &mut self.recovery.run_started;
        runs.retain(|(a, _)| a != attempt);
        runs.push_back((attempt.to_string(), started));
        while runs.len() > KEPT {
            runs.pop_front();
        }
    }

    /// A run's start stamp, 0 when unknown (an older rejoiner).
    pub(crate) fn run_started(&self, attempt: &str) -> u64 {
        self.recovery.run_started.iter().find(|(a, _)| a == attempt).map_or(0, |(_, s)| *s)
    }

    /// A `Restored` block this node coordinates sealed at `height`: the
    /// re-key runs now when the group is reachable, else it is kept.
    pub(crate) fn seal_pending_restore(&mut self, member: &str, height: u64) {
        let Some(p) = self.recovery.pending.get_mut(member) else {
            return;
        };
        p.sealed = Some(height);
        self.recovery.sealed_reports.remove(member);
        self.send_sealed_report(member);
        self.rekey_sealed_restore(member);
    }

    /// The completed checklist to the kept request's run (best effort).
    fn send_sealed_report(&mut self, member: &str) {
        let now = tokio::time::Instant::now();
        if self.recovery.sealed_reports.get(member).is_some_and(|at| now.saturating_duration_since(*at) < REPORT_DEBOUNCE) {
            return;
        }
        let report = match self.recovery.pending.get(member) {
            Some(p) => p.sealed.and_then(|h| {
                self.recover_complete_report(member, &p.card, h, molt_net::invite::recover_attempt_id(&p.key_package))
            }),
            None => self
                .recovery
                .relinkable
                .get(member)
                .and_then(|r| self.recover_complete_report(member, &r.card, r.height, r.attempt.clone())),
        };
        if let Some(report) = report {
            if self.send_recover_progress_frame(report) {
                self.recovery.sealed_reports.insert(member.to_string(), now);
            }
        }
    }

    /// The held block still stands for this restore: the chain anchors the
    /// card's device and the block at `height` (when kept) carries it.
    fn sealed_block_holds(&self, member: &str, card: &ChainChange, height: u64) -> bool {
        let anchor = card_anchor(card);
        let at_height = self.chain.blocks.iter().find(|b| b.height == height);
        // a loopback card names no anchor
        (anchor.is_empty() || self.working_nostr_pk(member) == anchor)
            && at_height.map_or_else(|| self.restore_sealed(card), |b| b.change == *card)
    }

    /// Nothing moved under the chain: no peer ahead, nothing pending.
    fn chain_level(&self) -> bool {
        self.furthest_peer_ahead().is_none()
            && self.chain.pending_blocks.is_empty()
            && !self.heal_open()
    }

    /// End a kept restore whose block no longer stands, recording nothing.
    fn drop_moved_restore(&mut self, member: &str, height: u64) {
        self.recovery.pending.remove(member);
        self.recovery.relinkable.remove(member);
        self.recovery.held_rekeys.remove(member);
        self.recovery.interrupted.remove(member);
        tracing::warn!(%member, height, reason = "block_moved", "rekey=dropped");
        self.snapshot_to_disk();
    }

    /// Re-key a sealed restore once its block still stands, the group is
    /// reachable and, when it was deferred, the chain is level with the
    /// peers heard since.
    pub(crate) fn rekey_sealed_restore(&mut self, member: &str) {
        let Some(p) = self.recovery.pending.get(member) else {
            return;
        };
        let Some(height) = p.sealed else {
            return;
        };
        if !self.sealed_block_holds(member, &p.card, height) {
            self.drop_moved_restore(member, height);
            return;
        }
        let held_since = p.held_since;
        if self.transport_kind == Some(molt_core::TransportKind::Nostr) && !self.group_reachable() {
            self.note_rekey_wait(member, "group_unreachable");
            if let Some(p) = self.recovery.pending.remove(member) {
                self.restore_interrupted(member, p, height);
            }
            return;
        }
        if held_since.is_some_and(|since| !self.level_with_peers_since(member, since)) {
            self.note_rekey_wait(member, "not_level");
            return;
        }
        if self.holds_other_welcome(member) || self.rekey_settles(member) {
            self.note_rekey_wait(member, "another_rekey");
            return;
        }
        self.recovery.rekey_waits.remove(member);
        let held = self.recovery.held_rekeys.contains(member);
        self.coordinator_rekey(member, height);
        if !self.recovery.pending.contains_key(member) && self.recovery.held_rekeys.remove(member) && held {
            tracing::info!(%member, height, "rekey=resumed");
            self.recovery.interrupted.remove(member);
            self.session.notice = format!("{RECOVER_RESUMED}{member}");
            self.snapshot_to_disk();
            self.emit_session(SessionScope::Full);
        }
    }

    /// Another seat's re-key merged here just now, whoever made it.
    fn rekey_settles(&self, member: &str) -> bool {
        let now = self.presence_now();
        // a clock set back does not wait for its old time
        self.recovery.last_rekey.as_ref().is_some_and(|(m, at)| m != member && now >= *at && now - at < REKEY_SETTLE_SECS)
    }

    /// A held re-key's wait, logged once per change of reason.
    fn note_rekey_wait(&mut self, member: &str, why: &'static str) {
        if self.recovery.rekey_waits.insert(member.to_string(), why) != Some(why) {
            tracing::info!(%member, reason = why, "rekey_wait");
            // a reopen's held re-key says so again (the open cleared the notice)
            if self.recovery.held_rekeys.contains(member) {
                self.session.notice = format!("{}{member}", super::recovery::RECOVER_INTERRUPTED);
                self.emit_session(SessionScope::Full);
            }
        }
    }

    fn group_reachable(&self) -> bool {
        self.group_net.is_some() && !self.dialable_group_relays().is_empty() && self.dialer_for().is_ok()
    }

    /// C.2: the sealed restore's re-key cannot run now. The request and its
    /// KeyPackage are kept (on disk too); the re-key runs once the group is
    /// reachable and the chain is level.
    pub(crate) fn restore_interrupted(&mut self, member: &str, mut p: PendingRecovery, height: u64) {
        let anchor = card_anchor(&p.card).to_string();
        p.sealed = Some(height);
        p.held_since.get_or_insert(self.presence_now());
        self.recovery.pending.insert(member.to_string(), p);
        self.recovery.interrupted.insert(member.to_string(), anchor);
        if self.recovery.held_rekeys.insert(member.to_string()) {
            tracing::warn!(%member, height, reason = "group_unreachable", "rekey=held");
            self.session.notice = format!("{}{member}", super::recovery::RECOVER_INTERRUPTED);
            self.emit_session(SessionScope::Full);
            self.snapshot_to_disk();
        }
    }

    /// On every reachability change and beat: kept re-keys move on.
    pub(crate) fn resume_sealed_restores(&mut self) {
        let sealed: Vec<String> =
            self.recovery.pending.iter().filter(|(_, p)| p.sealed.is_some()).map(|(m, _)| m.clone()).collect();
        for member in sealed {
            self.rekey_sealed_restore(&member);
        }
    }

    /// The run's re-key merged (Nostr): until its device speaks at the new
    /// epoch, a newer run on the link takes the restore over; until its
    /// Welcome left, a loss re-keys the kept request again.
    pub(crate) fn note_relinkable(&mut self, member: &str, p: &PendingRecovery, height: u64) {
        if self.transport_kind != Some(molt_core::TransportKind::Nostr) {
            return;
        }
        let welcome = self.recovery.rekey_welcomes.iter().find(|w| w.member == member).cloned();
        let epoch = welcome.as_ref().and_then(|w| molt_net::mls::wire_epoch(&w.commit));
        self.recovery.relinkable.insert(
            member.to_string(),
            Relinkable {
                ticket: self.print_of(member, &p.ticket),
                card: p.card.clone(),
                height,
                attempt: molt_net::invite::recover_attempt_id(&p.key_package),
                started: p.started,
                epoch,
                welcome,
                key_package: p.key_package.clone(),
            },
        );
    }

    /// The Welcome of re-key `commit` leaves: its device may use the key
    /// package from now on, so a loss is no longer healed by itself.
    pub(crate) fn note_welcome_released(&mut self, member: &str, commit: &[u8; 32]) {
        let r = &mut self.recovery;
        for m in [r.relinkable.get_mut(member), r.relink_spent.get_mut(member)].into_iter().flatten() {
            if let Some(w) = m.welcome.as_mut().filter(|w| molt_net::commit_digest(&w.commit) == *commit) {
                w.held = false;
                m.key_package.clear();
                r.rekeys_lost.remove(&m.attempt);
            }
        }
    }

    /// Ends a `restore-rekey-lost` notice naming `member`.
    pub(crate) fn clear_rekey_lost(&mut self, member: &str) {
        if self.session.notice.strip_prefix(RESTORE_REKEY_LOST) == Some(member) {
            self.session.notice.clear();
            self.emit_session(SessionScope::Full);
        }
    }

    /// This node's re-key of a take-over marker lost a contest. Its Welcome
    /// never left: the kept request is re-keyed again, [`REKEYS_AGAIN`]
    /// times at most. Otherwise its device, if it joined, sits on a dead
    /// epoch: the Welcome is never owed again and the marker stays, so the
    /// same link takes the restore over.
    pub(crate) fn note_lost_rekeys(&mut self, lost: &[[u8; 32]], may_rekey: impl Fn(&str) -> bool) {
        let lost_by = |r: &crate::chain::Relinkable| r.welcome.as_ref().is_some_and(|w| lost.contains(&molt_net::commit_digest(&w.commit)));
        let revived: Vec<String> =
            self.recovery.relink_spent.iter().filter(|(_, r)| lost_by(r)).map(|(m, _)| m.clone()).collect();
        for m in revived {
            if let Some(r) = self.recovery.relink_spent.remove(&m) {
                self.recovery.relinkable.entry(m).or_insert(r);
            }
        }
        let mut stranded = Vec::new();
        let mut again = Vec::new();
        for (m, r) in &mut self.recovery.relinkable {
            if lost_by(r) {
                let n = self.recovery.rekeys_lost.get(&r.attempt).copied().unwrap_or(0);
                if !r.key_package.is_empty() && n < REKEYS_AGAIN && may_rekey(m) && !self.recovery.pending.contains_key(m) {
                    again.push((m.clone(), n + 1));
                    continue;
                }
                r.welcome = None;
                r.key_package.clear();
                // the seat's old leaf is a member again: no frame may spend it
                r.epoch = None;
                self.recovery.rekeys_lost.remove(&r.attempt);
                stranded.push(m.clone());
            }
        }
        let changed = !stranded.is_empty() || !again.is_empty();
        for (member, n) in again {
            let Some(r) = self.recovery.relinkable.remove(&member) else { continue };
            tracing::info!(%member, n, "rekey=lost_in_hold");
            self.recovery.rekeyed.retain(|(m, a, _, _)| *m != member || *a != r.attempt);
            self.recovery.rekeys_lost.insert(r.attempt, n);
            self.recovery.printed.insert(member.clone());
            self.recovery.pending.insert(
                member,
                PendingRecovery {
                    key_package: r.key_package,
                    reply: String::new(),
                    card: r.card,
                    ticket: r.ticket,
                    sealed: Some(r.height),
                    held_since: None,
                    started: r.started,
                },
            );
        }
        for member in &stranded {
            tracing::warn!(%member, "rekey=lost");
            self.session.notice = format!("{RESTORE_REKEY_LOST}{member}");
        }
        if changed {
            self.snapshot_to_disk();
        }
        if !stranded.is_empty() {
            self.emit_session(SessionScope::Full);
        }
    }

    /// A frame of `member` opened here: past the re-key's epoch its device
    /// holds the leaf, and the link is spent.
    // trap: relies on `max_past_epochs = 0`, like `note_restored_seat_spoke`
    pub(crate) fn note_relinkable_spoke(&mut self, member: &str) {
        self.recovery.spoke_since_proof.insert(member.to_string());
        let Some(e) = self.recovery.relinkable.get(member).and_then(|r| r.epoch) else {
            return;
        };
        let now = self.group_net.as_ref().and_then(|g| g.mls.lock().ok().map(|m| m.epoch()));
        if now.is_some_and(|now| now > e) {
            // one epoch number holds both sides of a contest: kept until it is decided
            if let Some(r) = self.recovery.relinkable.remove(member) {
                self.recovery.relink_spent.insert(member.to_string(), r);
            }
            tracing::info!(%member, "relink=spent");
            self.snapshot_to_disk();
        }
    }

    /// The run of a sealed, not yet re-keyed restore withdrew: its request
    /// ends, the restore stays open to a newer run on the link.
    pub(crate) fn withdraw_sealed_restore(&mut self, member: &str, attempt: &str, sender: &str) -> bool {
        let ours = self.recovery.pending.get(member).is_some_and(|p| {
            p.sealed.is_some()
                && molt_net::invite::recover_attempt_id(&p.key_package) == attempt
                && !sender.is_empty()
                && card_anchor(&p.card) == sender
        });
        if !ours {
            return false;
        }
        let Some(p) = self.recovery.pending.remove(member) else {
            return false;
        };
        self.recovery.held_rekeys.remove(member);
        self.recovery.relinkable.insert(
            member.to_string(),
            Relinkable {
                ticket: self.print_of(member, &p.ticket),
                card: p.card.clone(),
                height: p.sealed.unwrap_or_default(),
                attempt: attempt.to_string(),
                started: p.started,
                epoch: None,
                welcome: None,
                key_package: String::new(),
            },
        );
        tracing::info!(%member, stage = "sealed", "recover_withdrawn");
        self.snapshot_to_disk();
        true
    }

    /// The restore of `member` a run on `ticket` for `anchor` may take
    /// over: `(run it replaces, that run's start)`.
    pub(crate) fn relink_target(&self, member: &str, ticket: &str, anchor: &str) -> Option<(String, u64)> {
        if anchor.is_empty() {
            return None;
        }
        if let Some(p) = self.recovery.pending.get(member) {
            if p.sealed.is_some() && same_ticket(&p.ticket, ticket) && card_anchor(&p.card) == anchor {
                return Some((molt_net::invite::recover_attempt_id(&p.key_package), p.started));
            }
        }
        // one re-admission at a time: a newer link's run is under way
        if self.readmission_in_flight(member) {
            return None;
        }
        let r = self.recovery.relinkable.get(member)?;
        (same_ticket(&r.ticket, ticket) && card_anchor(&r.card) == anchor).then(|| (r.attempt.clone(), r.started))
    }

    /// A repeated request or Ready of the run a sealed restore holds or
    /// re-keyed for: it gets the checklist again, and a re-keyed run its
    /// Welcome again (a relay may have lost it). `false` = not such a run.
    pub(crate) fn answer_sealed_run(&mut self, member: &str, attempt: &str, sender: &str) -> bool {
        if sender.is_empty() {
            return false;
        }
        let kept = self.recovery.pending.get(member).is_some_and(|p| {
            p.sealed.is_some() && molt_net::invite::recover_attempt_id(&p.key_package) == attempt && card_anchor(&p.card) == sender
        });
        let rekeyed = !kept
            && self.recovery.relinkable.get(member).is_some_and(|r| r.attempt == attempt && card_anchor(&r.card) == sender);
        if !kept && !rekeyed {
            return false;
        }
        if rekeyed && !self.recovery.rekey_welcomes.iter().any(|w| w.member == member) {
            if let Some(w) = self.recovery.relinkable.get(member).and_then(|r| r.welcome.clone()) {
                tracing::info!(%member, "rekey_welcome=owed_again");
                self.owe_welcome(w);
                self.persist_owed_welcomes();
                self.respawn_owed_welcomes();
            }
        }
        self.send_sealed_report(member);
        true
    }

    /// C.7: a verified run on the link of a sealed restore nobody joined.
    /// It gets the anchor like any run; at its Ready it replaces the dead one.
    pub(crate) fn relink_request(&mut self, ticket: &str, run: AnchorFirst, sender: &str, replaced: (String, u64), caps: Vec<String>) {
        let (member, attempt) = (run.member.clone(), run.attempt.clone());
        let (old, old_started) = replaced;
        if attempt == old {
            self.answer_sealed_run(&member, &attempt, sender);
            return;
        }
        if self.recovery.attempts.is_spent(&attempt) {
            tracing::debug!(%member, "recover_request=replayed");
            return;
        }
        let held = self.recovery.anchor_first.get(ticket).map(|a| (a.attempt.clone(), a.started));
        if held.as_ref().is_some_and(|(a, _)| *a == attempt) {
            self.resend_anchor(ticket, None, super::recovery::REASK_DEBOUNCE);
            return;
        }
        if !self.seat_proof_holds(&member, &run.identity_pk, &run.key_package, ticket, &run.seat_proof, &run.new_nostr_pk, &run.relays) {
            tracing::debug!(%member, "recover_request=unproven");
            return;
        }
        let earlier = |s: u64| run.started > 0 && s > 0 && run.started < s;
        if self.recovery.attempts.was_seen(ticket, &attempt) || earlier(old_started) || held.is_some_and(|(_, s)| earlier(s)) {
            self.note_attempt_seen(ticket, &attempt, true);
            tracing::debug!(%member, "recover_request=superseded");
            return;
        }
        self.note_attempt_seen(ticket, &attempt, true);
        let anchored = self.anchored_identity(&member).unwrap_or_default();
        let binds = hex::decode(&run.key_package)
            .ok()
            .and_then(|b| molt_net::mls::key_package_binding(&b).ok())
            .is_some_and(|(id, sig)| id == member.as_bytes() && hex::encode(sig) == anchored);
        let has = |cap: &str| caps.iter().any(|c| c == cap);
        let why = if !binds {
            Some(format!("key package for {member} is not its anchored key"))
        } else if self.lock_enabled() && !has(molt_core::chain::CHAIN_LOCK_CAP) {
            Some(crate::chain::LOCK_CHAIN_UNSUPPORTED.to_string())
        } else if (self.block_v2_from().is_some() && !has(molt_core::chain::BLOCK_V2_CAP))
            || (self.rank_enabled() && !has(molt_core::chain::RANK_CAP))
            || (self.hold_enabled() && !has(molt_core::chain::FINAL_HOLD_CAP))
            || (self.vault_rotation_enabled() && !has(molt_core::chain::VAULT_ROTATION_CAP))
            || (self.consulate_enabled() && !has(molt_core::chain::CONSULATE_CAP))
            || (self.diplomacy_enabled() && !has(molt_core::diplomacy::DIPLOMACY_CAP))
            || (self.bots_enabled() && !has(molt_core::chain::CONSULATE_BOTS_CAP))
            || (self.restore_needs_marks(&member) && !has(molt_core::board_marks::TASK_MARKS_CAP))
            || (self.restore_needs_files() && !has(molt_core::ext_store::EXT_FILES_CAP))
        {
            Some(crate::chain::older_device(&member))
        } else {
            None
        };
        if let Some(why) = why {
            self.refuse_recover_request(&member, sender, why, &attempt);
            return;
        }
        self.note_run_started(&attempt, run.started);
        self.note_rejoiner_caps(&attempt, caps);
        if let Some(a) = self.start_anchor_first(ticket, run) {
            self.relink_ready(ticket, a, sender);
        }
    }

    /// The newer run is ready: it replaces the dead one on the sealed
    /// restore, which is re-keyed for it (again, when the dead run's re-key
    /// ran: `restore_member` removes whatever leaf the seat holds).
    pub(crate) fn relink_ready(&mut self, ticket: &str, a: AnchorFirst, sender: &str) {
        let member = a.member.clone();
        let Some((old, _)) = self.relink_target(&member, ticket, &a.new_nostr_pk) else {
            let run = a.attempt.clone();
            a.abort();
            self.answer_link_outdated(&member, &run, sender);
            return;
        };
        let sealed = self
            .recovery
            .pending
            .get(&member)
            .filter(|p| p.sealed.is_some())
            .map(|p| (p.card.clone(), p.sealed.unwrap_or_default()))
            .or_else(|| self.recovery.relinkable.get(&member).map(|r| (r.card.clone(), r.height)));
        let Some((card, height)) = sealed else {
            a.abort();
            return;
        };
        if !self.sealed_block_holds(&member, &card, height) {
            let run = a.attempt.clone();
            a.abort();
            self.drop_moved_restore(&member, height);
            self.answer_link_outdated(&member, &run, sender);
            return;
        }
        tracing::warn!(%member, superseded = %old, by = %a.attempt, "recover_superseded");
        self.session.notice = format!("{RESTORE_SUPERSEDED}{member}");
        self.emit_session(SessionScope::Full);
        self.note_spent_run(&a.attempt);
        self.note_anchor_first_seat((member.clone(), a.new_nostr_pk.clone()));
        self.recovery.relinkable.remove(&member);
        self.recovery.sealed_reports.remove(&member);
        let caps = self.recovery.rejoiner_caps.iter().find(|(r, _)| *r == a.attempt).map(|(_, c)| c.clone());
        if let Some(caps) = caps {
            self.replace_gate_caps(&member, &caps);
        }
        let level = self.chain_level();
        let p = PendingRecovery {
            key_package: a.key_package.clone(),
            reply: a.reply.clone(),
            card,
            ticket: ticket.to_string(),
            sealed: Some(height),
            // not level now: deferred until the peers heard since agree
            held_since: (!level).then(|| self.presence_now()),
            started: a.started,
        };
        self.recovery.pending.insert(member.clone(), p);
        self.recovery.printed.remove(&member);
        a.abort();
        self.send_sealed_report(&member);
        self.rekey_sealed_restore(&member);
        self.snapshot_to_disk();
    }

    fn rekeys_lost_by(&self, key_package: &str) -> u32 {
        self.recovery.rekeys_lost.get(&molt_net::invite::recover_attempt_id(key_package)).copied().unwrap_or(0)
    }

    /// The engine snapshot's sealed restores: one per seat, the kept
    /// request first.
    pub(crate) fn dump_sealed_runs(&self) -> Vec<molt_core::DumpedSealedRun> {
        let mut out: Vec<molt_core::DumpedSealedRun> = Vec::new();
        for (m, p) in &self.recovery.pending {
            let Some(height) = p.sealed else { continue };
            out.push(molt_core::DumpedSealedRun {
                member: m.clone(),
                ticket_print: self.print_of(m, &p.ticket),
                card: p.card.clone(),
                height,
                key_package: p.key_package.clone(),
                attempt: molt_net::invite::recover_attempt_id(&p.key_package),
                started: p.started,
                epoch: None,
                welcome: None,
                lost: self.rekeys_lost_by(&p.key_package),
            });
        }
        for (m, r) in &self.recovery.relinkable {
            if out.iter().any(|d| d.member == *m) {
                continue;
            }
            out.push(molt_core::DumpedSealedRun {
                member: m.clone(),
                ticket_print: r.ticket.clone(),
                card: r.card.clone(),
                height: r.height,
                key_package: r.key_package.clone(),
                attempt: r.attempt.clone(),
                started: r.started,
                epoch: r.epoch,
                welcome: r.welcome.clone(),
                lost: self.recovery.rekeys_lost.get(&r.attempt).copied().unwrap_or(0),
            });
        }
        out.sort_by(|a, b| a.member.cmp(&b.member));
        out
    }

    /// The reopen: kept re-keys wait for a level chain, the rest stay open
    /// to a newer run on their link. Only seats of `roster`.
    pub(crate) fn load_sealed_runs(&mut self, runs: &[molt_core::DumpedSealedRun], roster: &[String]) {
        let now = self.presence_now();
        for d in runs.iter().filter(|d| roster.contains(&d.member)) {
            if d.lost > 0 {
                self.recovery.rekeys_lost.insert(d.attempt.clone(), d.lost);
            }
            // a key package beside a Welcome: that re-key ran if its owed
            // record is there (`settle_kept_by_owed`), else it runs again
            if d.key_package.is_empty() {
                self.recovery.relinkable.insert(
                    d.member.clone(),
                    Relinkable {
                        ticket: d.ticket_print.clone(),
                        card: d.card.clone(),
                        height: d.height,
                        attempt: d.attempt.clone(),
                        started: d.started,
                        epoch: d.epoch,
                        welcome: d.welcome.clone(),
                        key_package: String::new(),
                    },
                );
            } else {
                self.recovery.pending.insert(
                    d.member.clone(),
                    PendingRecovery {
                        key_package: d.key_package.clone(),
                        reply: String::new(),
                        card: d.card.clone(),
                        ticket: d.ticket_print.clone(),
                        sealed: Some(d.height),
                        held_since: Some(now),
                        started: d.started,
                    },
                );
                self.recovery.held_rekeys.insert(d.member.clone());
                self.recovery.printed.insert(d.member.clone());
                self.session.notice = format!("{}{}", super::recovery::RECOVER_INTERRUPTED, d.member);
            }
        }
        self.settle_kept_by_owed();
    }

    /// A kill between the re-key's own write (its owed Welcome) and the
    /// snapshot that drops the kept request: that re-key ran, so the kept
    /// request becomes the take-over marker instead of re-keying again.
    pub(crate) fn settle_kept_by_owed(&mut self) {
        let ran: Vec<(String, molt_core::PendingRekeyWelcome)> = self
            .recovery
            .pending
            .iter()
            .filter_map(|(m, p)| {
                let h = p.sealed?;
                let w = self
                    .recovery
                    .rekey_welcomes
                    .iter()
                    .find(|w| w.member == *m && w.height == h && w.to == card_anchor(&p.card))?;
                Some((m.clone(), w.clone()))
            })
            .collect();
        for (member, w) in ran {
            let ticket = self.recovery.pending.get(&member).map(|p| self.print_of(&member, &p.ticket));
            let Some((ticket, p)) = ticket.zip(self.recovery.pending.remove(&member)) else {
                continue;
            };
            self.recovery.held_rekeys.remove(&member);
            self.recovery.printed.remove(&member);
            self.recovery.interrupted.remove(&member);
            tracing::info!(%member, "rekey=already_ran");
            if self.session.notice.strip_prefix(super::recovery::RECOVER_INTERRUPTED) == Some(member.as_str()) {
                self.session.notice.clear();
            }
            self.recovery.relinkable.insert(
                member,
                Relinkable {
                    ticket,
                    card: p.card,
                    height: w.height,
                    attempt: molt_net::invite::recover_attempt_id(&p.key_package),
                    started: p.started,
                    epoch: molt_net::mls::wire_epoch(&w.commit),
                    key_package: if w.held { p.key_package } else { String::new() },
                    welcome: Some(w),
                },
            );
        }
    }
}
