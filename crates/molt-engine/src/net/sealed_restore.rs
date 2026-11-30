// SPDX-License-Identifier: GPL-3.0-or-later

//! A sealed restore whose re-key waits (`docs_archive/ritual/recovery_ritual.md`
//! "Sealed, not yet re-keyed"): for the run's still-here (C.7 A), for a
//! reachable group (C.2), or for a newer run on the same link (C.7 C). All of
//! it is memory only, like the tickets it hangs off.

use molt_core::{ChainChange, MoltError, Reply};

use crate::chain::{AnchorFirst, PendingRecovery, Relinkable};
use crate::{SessionScope, State};

/// Notice prefix: a sealed restore's re-key ran after it was held.
pub(crate) const RECOVER_RESUMED: &str = "recover-resumed:";
/// Notice prefix: a newer run on the same link replaced a dead one.
pub(crate) const RESTORE_SUPERSEDED: &str = "restore-superseded:";
/// Least time between two sealed reports to one run.
const REPORT_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(10);

fn card_anchor(card: &ChainChange) -> &str {
    match card {
        ChainChange::Membership { nostr_pk: Some(a), .. } => a,
        _ => "",
    }
}

fn new_challenge() -> String {
    let mut b = [0u8; 16];
    if let Err(e) = getrandom::getrandom(&mut b) {
        tracing::error!(error = %e, "no randomness for a recover challenge");
    }
    hex::encode(b)
}

impl State {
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

    /// A `Restored` block this node coordinates sealed at `height`.
    pub(crate) fn seal_pending_restore(&mut self, member: &str, height: u64) {
        let alive = self.recovery.pending.get(member).is_some_and(|p| self.run_answers_alive(p));
        let Some(p) = self.recovery.pending.get_mut(member) else {
            return;
        };
        p.sealed = Some(height);
        p.alive = alive.then(new_challenge);
        self.send_sealed_report(member);
        self.rekey_sealed_restore(member);
    }

    /// The run declared it answers a sealed report (a v0.1.5 rejoiner
    /// does not: it is re-keyed at the seal, as before).
    fn run_answers_alive(&self, p: &PendingRecovery) -> bool {
        if self.transport_kind != Some(molt_core::TransportKind::Nostr) {
            return false;
        }
        let attempt = molt_net::invite::recover_attempt_id(&p.key_package);
        self.recovery
            .rejoiner_caps
            .iter()
            .any(|(a, caps)| *a == attempt && caps.iter().any(|c| c == molt_net::invite::RECOVER_ALIVE_CAP))
    }

    /// The completed checklist, with the challenge while one is owed.
    /// A challenge is published until a relay takes it: the re-key waits on it.
    pub(crate) fn send_sealed_report(&mut self, member: &str) {
        let now = tokio::time::Instant::now();
        let Some(report) = self.recover_complete_report(member) else {
            return;
        };
        if let Some((at, challenge, _)) = self.recovery.sealed_reports.get(member) {
            if *challenge == report.challenge && now.saturating_duration_since(*at) < REPORT_DEBOUNCE {
                return;
            }
        }
        if report.challenge.is_empty() {
            if self.send_recover_progress_frame(report) {
                self.recovery.sealed_reports.insert(member.to_string(), (now, String::new(), None));
            }
            return;
        }
        let (Some(net), Some(to)) = (self.recover_net(), report.to.clone().filter(|t| !t.is_empty())) else {
            return;
        };
        let challenge = report.challenge.clone();
        let msg = molt_net::invite::RitualMsg::RecoverProgress {
            member: report.member,
            need: report.need,
            roster: report.roster,
            approved: report.approved,
            version: env!("CARGO_PKG_VERSION").to_string(),
            attempt: report.attempt,
            sealed: true,
            challenge: report.challenge,
        };
        let task = crate::nostr_ritual::spawn_recover_frames(net, to, vec![msg], "sealed_report", std::sync::Arc::default(), self.cmd_tx.clone());
        if let Some((_, _, Some(old))) = self.recovery.sealed_reports.insert(member.to_string(), (now, challenge, Some(task))) {
            old.abort();
        }
    }

    /// Re-key a sealed restore once nothing holds it: the run's still-here
    /// is in and the group is reachable.
    pub(crate) fn rekey_sealed_restore(&mut self, member: &str) {
        let Some(p) = self.recovery.pending.get(member) else {
            return;
        };
        let Some(height) = p.sealed else {
            return;
        };
        let owed = p.alive.is_some();
        if self.transport_kind == Some(molt_core::TransportKind::Nostr) && !self.group_reachable() {
            if let Some(p) = self.recovery.pending.remove(member) {
                self.restore_interrupted(member, p, height);
            }
            return;
        }
        if owed {
            tracing::info!(%member, "for" = "still_here", "recover_wait");
            return;
        }
        self.coordinator_rekey(member, height);
        if !self.recovery.pending.contains_key(member) && self.recovery.held_rekeys.remove(member) {
            tracing::info!(%member, height, "rekey=resumed");
            self.recovery.interrupted.remove(member);
            self.session.notice = format!("{RECOVER_RESUMED}{member}");
            self.snapshot_to_disk();
            self.emit_session(SessionScope::Full);
        }
    }

    fn group_reachable(&self) -> bool {
        self.group_net.is_some() && !self.dialable_group_relays().is_empty() && self.dialer_for().is_ok()
    }

    /// C.2: the sealed restore's re-key cannot run now. The request and its
    /// KeyPackage are kept; the re-key runs once the group is reachable.
    /// `interrupted` reaches the disk, so after a restart (the request is
    /// gone) the device hears `link outdated`.
    pub(crate) fn restore_interrupted(&mut self, member: &str, mut p: PendingRecovery, height: u64) {
        let anchor = card_anchor(&p.card).to_string();
        p.sealed = Some(height);
        self.recovery.pending.insert(member.to_string(), p);
        self.recovery.interrupted.insert(member.to_string(), anchor);
        if self.recovery.held_rekeys.insert(member.to_string()) {
            tracing::warn!(%member, height, reason = "group_unreachable", "rekey=held");
            self.session.notice = format!("{}{member}", super::recovery::RECOVER_INTERRUPTED);
            self.emit_session(SessionScope::Full);
        }
        self.snapshot_to_disk();
    }

    /// The group is reachable again (or a held run spoke): every sealed
    /// restore moves on.
    pub(crate) fn resume_sealed_restores(&mut self) {
        let sealed: Vec<(String, bool)> = self
            .recovery
            .pending
            .iter()
            .filter(|(_, p)| p.sealed.is_some())
            .map(|(m, p)| (m.clone(), p.alive.is_some()))
            .collect();
        for (member, owed) in sealed {
            if owed {
                self.send_sealed_report(&member);
            } else {
                self.rekey_sealed_restore(&member);
            }
        }
    }

    /// The run's re-key ran: until its device is heard, a newer run on the
    /// link takes the restore over.
    pub(crate) fn note_relinkable(&mut self, member: &str, p: &PendingRecovery, height: u64) {
        self.recovery.relinkable.insert(
            member.to_string(),
            Relinkable {
                ticket: p.ticket.clone(),
                card: p.card.clone(),
                height,
                attempt: molt_net::invite::recover_attempt_id(&p.key_package),
                started: p.started,
                rekeyed_at: Some(self.presence_now()),
            },
        );
    }

    /// C.7 A: the run answered its sealed report's challenge.
    #[allow(clippy::too_many_arguments)] // one frame's fields, not a bag
    pub(crate) fn cmd_net_recover_alive(
        &mut self,
        member: &str,
        ticket: &str,
        attempt: &str,
        challenge: &str,
        sig: &str,
        sender: &str,
        generation: Option<u64>,
    ) -> Result<Reply, MoltError> {
        if !self.net_scope_current(generation) {
            return Ok(Reply::Ack);
        }
        let sender = molt_net::canonical_nostr_pk(sender).unwrap_or_default();
        let awaited = self.recovery.pending.get(member).is_some_and(|p| {
            p.sealed.is_some()
                && p.ticket == ticket
                && p.alive.as_deref() == Some(challenge)
                && molt_net::invite::recover_attempt_id(&p.key_package) == attempt
                && !sender.is_empty()
                && card_anchor(&p.card) == sender
        });
        if !awaited {
            tracing::debug!(%member, "recover_alive=not_awaited");
            return Ok(Reply::Ack);
        }
        let signed = self.anchored_identity(member).is_some_and(|pk| {
            crate::founding::verify_recover_alive(&pk, &self.republic_id(), member, attempt, challenge, sig)
        });
        if !signed {
            tracing::warn!(%member, "recover_alive=bad_signature");
            return Ok(Reply::Ack);
        }
        if let Some(p) = self.recovery.pending.get_mut(member) {
            p.alive = None;
        }
        if let Some((_, _, Some(task))) = self.recovery.sealed_reports.remove(member) {
            task.abort();
        }
        tracing::info!(%member, "recover_alive=received");
        self.rekey_sealed_restore(member);
        Ok(Reply::Ack)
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
                ticket: p.ticket.clone(),
                card: p.card.clone(),
                height: p.sealed.unwrap_or_default(),
                attempt: attempt.to_string(),
                started: p.started,
                rekeyed_at: None,
            },
        );
        tracing::info!(%member, stage = "sealed", "recover_withdrawn");
        true
    }

    /// The restore of `member` a run on `ticket` for `anchor` may take
    /// over: `(run it replaces, that run's start)`.
    pub(crate) fn relink_target(&self, member: &str, ticket: &str, anchor: &str) -> Option<(String, u64)> {
        if anchor.is_empty() {
            return None;
        }
        if let Some(p) = self.recovery.pending.get(member) {
            if p.sealed.is_some() && p.ticket == ticket && card_anchor(&p.card) == anchor {
                return Some((molt_net::invite::recover_attempt_id(&p.key_package), p.started));
            }
        }
        // one re-admission at a time: a newer link's run is under way
        if self.readmission_in_flight(member) {
            return None;
        }
        let r = self.recovery.relinkable.get(member)?;
        if r.ticket != ticket || card_anchor(&r.card) != anchor {
            return None;
        }
        // the device was heard after its Welcome: the link is spent
        if r.rekeyed_at.is_some_and(|at| self.restore_heard_at(member) > at) {
            return None;
        }
        Some((r.attempt.clone(), r.started))
    }

    /// A repeated Ready of a sealed restore's own run: it still waits.
    pub(crate) fn answer_sealed_run(&mut self, member: &str, attempt: &str, sender: &str) -> bool {
        let ours = self.recovery.pending.get(member).is_some_and(|p| {
            p.sealed.is_some()
                && molt_net::invite::recover_attempt_id(&p.key_package) == attempt
                && !sender.is_empty()
                && card_anchor(&p.card) == sender
        });
        if ours {
            self.send_sealed_report(member);
        }
        ours
    }

    /// C.7 C: a verified run on the link of a sealed restore nobody joined.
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
        let earlier = |s: u64| run.started > 0 && s > 0 && run.started < s;
        if self.recovery.attempts.was_seen(ticket, &attempt) || earlier(old_started) || held.is_some_and(|(_, s)| earlier(s)) {
            self.note_attempt_seen(ticket, &attempt);
            tracing::debug!(%member, "recover_request=superseded");
            return;
        }
        self.note_attempt_seen(ticket, &attempt);
        if !self.seat_proof_holds(&member, &run.identity_pk, &run.key_package, ticket, &run.seat_proof, &run.new_nostr_pk, &run.relays) {
            tracing::debug!(%member, "recover_request=unproven");
            return;
        }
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
        {
            Some(crate::chain::older_device(&member))
        } else {
            None
        };
        if let Some(why) = why {
            self.refuse_recover_request(&member, sender, why, &attempt);
            return;
        }
        self.recovery.rejoiner_caps.retain(|(a, _)| *a != attempt);
        self.recovery.rejoiner_caps.push_back((attempt, caps));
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
        tracing::warn!(%member, superseded = %old, by = %a.attempt, "recover_superseded");
        self.session.notice = format!("{RESTORE_SUPERSEDED}{member}");
        self.emit_session(SessionScope::Full);
        self.note_spent_run(&a.attempt);
        self.note_anchor_first_seat((member.clone(), a.new_nostr_pk.clone()));
        self.recovery.relinkable.remove(&member);
        let mut p = PendingRecovery {
            key_package: a.key_package.clone(),
            reply: a.reply.clone(),
            card,
            ticket: ticket.to_string(),
            sealed: Some(height),
            alive: None,
            started: a.started,
        };
        if self.run_answers_alive(&p) {
            p.alive = Some(new_challenge());
        }
        self.recovery.pending.insert(member.clone(), p);
        a.abort();
        self.send_sealed_report(&member);
        self.rekey_sealed_restore(&member);
    }
}
