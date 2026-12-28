//! The durable owed re-key Welcome (`docs_archive/transport/rekey_binding_plan.md`
//! stage 1, gaps 1 and 9): a coordinator that re-keyed the group for a
//! restored seat keeps the Welcome on disk until a relay took it, and
//! re-sends it at every open. It drops a record only on positive evidence
//! (a later `Restored` of the seat, or its own commit rewound), never
//! because a relay lacks something.

use molt_core::{ChainChange, MembershipOp, MoltError, PendingRekeyWelcome, Reply};

use crate::State;

/// An owed Welcome's standing in the projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owed {
    Send,
    Hold,
    /// Displaced and its card left the vote: ends once level.
    Withdrawn,
    Gone,
}

impl State {
    /// The relays a Welcome goes out on: the group's dialable ones plus the
    /// restore card's (where the device listens) that pass this node's dial
    /// gate (gap 9). The commit stays on the group's.
    pub(crate) fn welcome_relays(&self, link_relays: &[String]) -> Vec<String> {
        let mut relays = self.dialable_group_relays();
        for url in self.dialable_card_relays(link_relays) {
            if !relays.contains(&url) {
                relays.push(url);
            }
        }
        relays
    }

    /// The restore card's relays this node may dial: one of them must take
    /// the Welcome before the record ends.
    pub(crate) fn dialable_card_relays(&self, link_relays: &[String]) -> Vec<String> {
        molt_core::relay::diagnose_invite_relays(link_relays, &self.session.settings.relays, self.clearnet_session)
            .into_iter()
            .filter(|v| v.blocked.is_none())
            .map(|v| v.url)
            .collect()
    }

    /// [`Self::dialable_card_relays`] with a transport on them alone.
    pub(crate) fn card_relays(&self, link_relays: &[String]) -> crate::nostr_ritual::CardRelays {
        let relays = self.dialable_card_relays(link_relays);
        let net = (!relays.is_empty())
            .then(|| {
                let dialer = self.dialer_for().ok()?;
                let nostr = self.nostr.as_ref()?;
                molt_net::ritual_net::RitualNet::new(dialer, relays.clone(), &nostr.sk).ok()
            })
            .flatten();
        crate::nostr_ritual::CardRelays { relays, net }
    }

    /// Whether this node owes the device at `anchor` its Welcome for `member`:
    /// its retried request is then not refused, the Welcome answers it.
    /// A held record is no Welcome on its way: that device is answered.
    pub(crate) fn welcome_owed_to(&self, member: &str, anchor: &str) -> bool {
        self.recovery.rekey_welcomes.iter().any(|w| w.member == member && w.to == anchor && self.owed_verdict(w) == Owed::Send)
    }

    /// Remember an owed Welcome in memory; a newer re-key of the seat
    /// replaces its older record. The caller persists the list.
    pub(crate) fn owe_welcome(&mut self, owed: PendingRekeyWelcome) {
        self.recovery.rekey_welcomes.retain(|w| w.member != owed.member);
        self.recovery.rekey_welcomes.push(owed);
    }

    /// Another seat's re-key is in its hold here: the next one waits, or a
    /// competitor of the first commit could no longer win at this node.
    pub(crate) fn holds_other_welcome(&self, member: &str) -> bool {
        self.recovery.rekey_welcomes.iter().any(|w| w.held && w.member != member && self.owed_verdict(w) == Owed::Send)
    }

    /// The hold of re-key `commit` is over. Its Welcome may leave when the
    /// commit still stands: every loss merged so far is judged first, and
    /// from here on one is said instead of healed (gap 17).
    pub(crate) fn cmd_net_welcome_release(&mut self, member: &str, commit: &[u8; 32]) -> Result<Reply, MoltError> {
        if let Some(mls) = self.group_mls() {
            self.drain_rekeys(&mls);
        }
        self.drop_dead_welcomes();
        let ours = |w: &PendingRekeyWelcome| w.member == member && molt_net::commit_digest(&w.commit) == *commit;
        let owed = self.recovery.rekey_welcomes.iter().find(|w| ours(w) && self.owed_verdict(w) == Owed::Send).cloned();
        let blocked = self.recovery.owed_wait_since.is_some() || self.delivery.evicted || self.seat_restored_elsewhere();
        // a record still owed goes out again on the beat
        let forget_task = |st: &mut State| {
            st.recovery.rekey_deliveries.retain(|d| d.member != member || molt_net::commit_digest(&d.rekey.commit) != *commit);
        };
        let Some(owed) = owed.filter(|_| !blocked) else {
            forget_task(self);
            return Err(MoltError::Recover("welcome not owed".to_string()));
        };
        if owed.held {
            let r = &self.recovery;
            let before = (r.rekey_welcomes.clone(), r.relinkable.clone(), r.relink_spent.clone(), r.rekeys_lost.clone());
            for w in self.recovery.rekey_welcomes.iter_mut().filter(|w| ours(w)) {
                w.held = false;
            }
            self.note_welcome_released(member, commit);
            let marked = self.active.as_ref().is_some_and(|a| a.handle.snapshot_blocking(self.snapshot_now()));
            if !marked || !self.persist_owed_welcomes() {
                let r = &mut self.recovery;
                (r.rekey_welcomes, r.relinkable, r.relink_spent, r.rekeys_lost) = before;
                forget_task(self);
                // one of the two may be in place all the same
                self.snapshot_to_disk();
                self.persist_owed_welcomes();
                tracing::warn!(%member, marked, "welcome_release=unconfirmed");
                return Err(MoltError::Recover("welcome release not on disk".to_string()));
            }
            self.announce_rejoin(member, &owed.to);
        }
        Ok(Reply::Ack)
    }

    /// Owed Welcomes whose commit is not in this node's group (a stop before
    /// the loss was written, an older build's record) end like a loss.
    fn drop_dead_welcomes(&mut self) {
        if self.recovery.rekey_welcomes.is_empty() {
            return;
        }
        let Some(mls) = self.group_mls() else { return };
        let dead: Vec<[u8; 32]> = mls
            .lock()
            .map(|m| self.recovery.rekey_welcomes.iter().filter(|w| !m.commit_stands(&w.commit)).map(|w| molt_net::commit_digest(&w.commit)).collect())
            .unwrap_or_default();
        self.drop_lost_welcomes(&dead, |seat| mls.lock().is_ok_and(|m| !m.is_evicted() && !m.newest_rekeyed(seat)));
    }

    /// A relay took a Welcome this node owed: its record ends.
    pub(crate) fn cmd_net_welcome_delivered(&mut self, member: &str, commit: &[u8; 32]) -> Result<Reply, MoltError> {
        let of = |m: &str, c: &[u8]| m == member && molt_net::commit_digest(c) == *commit;
        self.recovery.rekey_deliveries.retain(|d| !of(&d.member, &d.rekey.commit));
        self.drop_owed_welcomes(|w| of(&w.member, &w.commit), "delivered");
        Ok(Reply::Ack)
    }

    /// What the projection says about an owed Welcome: the seat still on
    /// its device (send), back on its pre-restore anchor or with a restore
    /// card for another device open (hold: a displaced block re-seals), or on
    /// another device (gone). An empty projection is absence, never evidence;
    /// a record without `from` holds rather than ends.
    fn owed_verdict(&self, w: &PendingRekeyWelcome) -> Owed {
        let other_card = self.chain.proposal_changes.values().any(|c| {
            matches!(c, ChainChange::Membership { op: MembershipOp::Restored, member, nostr_pk: Some(pk), .. }
                if *member == w.member && *pk != w.to)
        });
        let now = self.working_nostr_pk(&w.member);
        if now.is_empty() || now == w.to {
            return if other_card { Owed::Hold } else { Owed::Send };
        }
        if w.from.is_empty() {
            return Owed::Hold;
        }
        if now == w.from {
            // displaced; with its card gone from the vote too, the restore died
            let card_open = self.chain.proposal_changes.values().any(|c| {
                matches!(c, ChainChange::Membership { op: MembershipOp::Restored, member, nostr_pk: Some(pk), .. }
                    if *member == w.member && *pk == w.to)
            });
            return if card_open { Owed::Hold } else { Owed::Withdrawn };
        }
        Owed::Gone
    }

    /// n-m peers other than `seat` reported their head on this branch since `since`, none
    /// is ahead and nothing is pending: a block or card this seat lacks
    /// would have reached it by now (a signer is among any n-m of them).
    pub(crate) fn level_with_peers_since(&self, seat: &str, since: u64) -> bool {
        let me = self.member();
        let roster = self.roster();
        let need = roster.len().saturating_sub(self.threshold());
        let reported = roster
            .iter()
            .filter(|m| **m != me && m.as_str() != seat)
            // M1: only a frame naming a held block counts; a bare head claim names none
            .filter(|m| self.chain.peer_on_branch.get(*m).is_some_and(|r| r.3 >= since))
            // a report off this branch may hide a later restore sealed there
            .filter(|m| self.on_branch_height(m).is_some_and(|h| self.chain.peer_heights.get(*m) == Some(&h)))
            .count();
        reported >= need
            && self.furthest_peer_ahead().is_none()
            && self.chain.pending_blocks.is_empty()
            && !self.heal_open()
    }

    /// Guard (i), on every projection change and beat: end the records the
    /// chain gave another device; stop (not end) the held ones' deliveries.
    pub(crate) fn drop_superseded_welcomes(&mut self) {
        if self.recovery.rekey_welcomes.is_empty() {
            return;
        }
        let verdicts: Vec<([u8; 32], Owed)> = self
            .recovery
            .rekey_welcomes
            .iter()
            .map(|w| (molt_net::commit_digest(&w.commit), self.owed_verdict(w)))
            .collect();
        // a withdrawn restore counts only once the seat is level since the hold
        // began: right after a displacement a catch-up may still return its card
        let now = self.presence_now();
        let mut withdrawn = Vec::new();
        for (d, v) in &verdicts {
            if matches!(v, Owed::Hold | Owed::Withdrawn) {
                let since = *self.recovery.owed_held_since.entry(*d).or_insert(now);
                let seat = self.recovery.rekey_welcomes.iter().find(|w| molt_net::commit_digest(&w.commit) == *d);
                if *v == Owed::Withdrawn && seat.is_some_and(|w| self.level_with_peers_since(&w.member, since)) {
                    withdrawn.push(*d);
                }
            } else {
                self.recovery.owed_held_since.remove(d);
            }
        }
        let of = |want: Owed| -> Vec<[u8; 32]> { verdicts.iter().filter(|(_, v)| *v == want).map(|(d, _)| *d).collect() };
        let mut held = of(Owed::Hold);
        held.extend(of(Owed::Withdrawn));
        self.recovery.rekey_deliveries.retain_mut(|d| {
            let hold = held.contains(&molt_net::commit_digest(&d.rekey.commit));
            if let (true, Some(task)) = (hold, d.task.take()) {
                tracing::info!(member = %d.member, "rekey_welcome=held");
                task.abort();
            }
            !hold
        });
        let gone = of(Owed::Gone);
        if !gone.is_empty() {
            self.drop_owed_welcomes(|w| gone.contains(&molt_net::commit_digest(&w.commit)), "superseded");
        }
        if !withdrawn.is_empty() {
            self.drop_owed_welcomes(|w| withdrawn.contains(&molt_net::commit_digest(&w.commit)), "restore_withdrawn");
        }
    }

    /// The seat's anchor below `height`: what the projection falls back to
    /// when the `Restored` block at `height` is displaced.
    pub(crate) fn anchor_before(&self, member: &str, height: u64) -> String {
        self.chain
            .blocks
            .iter()
            .rev()
            .filter(|b| b.height < height)
            .find_map(|b| match &b.change {
                ChainChange::Membership { member: m, nostr_pk: Some(pk), .. } if m == member && !pk.is_empty() => {
                    Some(pk.clone())
                }
                _ => None,
            })
            .or_else(|| {
                self.chain.checkpoint_blob.as_ref().and_then(|b| b.anchors.iter().find(|(m, _)| m == member).map(|(_, pk)| pk.clone()))
            })
            .or_else(|| self.replica.as_ref().and_then(|r| r.identities.iter().find(|i| i.member == member)).map(|i| i.nostr_pk.clone()))
            .unwrap_or_default()
    }

    /// A frame from `member` opened here at or past an owed re-key's epoch:
    /// its device holds the group, the Welcome arrived some way.
    // trap: relies on `max_past_epochs = 0`; with past-epoch decryption this must use the frame's epoch
    pub(crate) fn note_restored_seat_spoke(&mut self, member: &str) {
        if !self.recovery.rekey_welcomes.iter().any(|w| w.member == member) {
            return;
        }
        let Some(epoch) = self.group_net.as_ref().and_then(|g| g.mls.lock().ok().map(|m| m.epoch())) else {
            return;
        };
        let joined = |w: &PendingRekeyWelcome| {
            w.member == member && molt_net::mls::wire_epoch(&w.commit).is_some_and(|e| epoch > e)
        };
        self.drop_owed_welcomes(joined, "device_spoke");
    }

    /// An evicted seat publishes nothing: every owed Welcome ends.
    pub(crate) fn drop_all_owed_welcomes(&mut self, why: &str) {
        self.drop_owed_welcomes(|_| true, why);
    }

    /// Guard (ii): this node's own re-key lost a contest; its Welcome would
    /// put the device on a branch nobody is on. `may_rekey`: whether this
    /// node may re-key the seat again.
    pub(crate) fn drop_lost_welcomes(&mut self, lost: &[[u8; 32]], may_rekey: impl Fn(&str) -> bool) {
        if lost.is_empty() {
            return;
        }
        self.note_lost_rekeys(lost, may_rekey);
        self.drop_owed_welcomes(|w| lost.contains(&molt_net::commit_digest(&w.commit)), "own_commit_lost");
    }

    /// End the owed Welcomes `gone` names, their tasks too, on disk at once.
    fn drop_owed_welcomes(&mut self, gone: impl Fn(&PendingRekeyWelcome) -> bool, why: &str) {
        let before = self.recovery.rekey_welcomes.len();
        let mut ended = Vec::new();
        self.recovery.rekey_welcomes.retain(|w| {
            let drop = gone(w);
            if drop {
                ended.push(molt_net::commit_digest(&w.commit));
                tracing::info!(member = %w.member, why, "rekey_welcome=ended");
            }
            !drop
        });
        if before == self.recovery.rekey_welcomes.len() {
            return;
        }
        for d in &mut self.recovery.rekey_deliveries {
            if ended.contains(&molt_net::commit_digest(&d.rekey.commit)) {
                if let Some(task) = d.task.take() {
                    task.abort();
                }
            }
        }
        self.recovery.rekey_deliveries.retain(|d| !ended.contains(&molt_net::commit_digest(&d.rekey.commit)));
        self.persist_owed_welcomes();
    }

    /// Test seam: replace the owed list, on disk too.
    #[cfg(test)]
    pub(crate) fn persist_owed_for_test(&mut self, owed: Vec<PendingRekeyWelcome>) -> bool {
        self.recovery.rekey_welcomes = owed;
        self.active.as_ref().is_some_and(|a| a.handle.set_rekey_welcomes_blocking(self.recovery.rekey_welcomes.clone()))
    }

    /// Write the owed-Welcome list through the writer, synced; whether it is
    /// on disk.
    pub(crate) fn persist_owed_welcomes(&self) -> bool {
        let ok = self.active.as_ref().is_some_and(|a| a.handle.set_rekey_welcomes_blocking(self.recovery.rekey_welcomes.clone()));
        if !ok {
            tracing::warn!(owed = self.recovery.rekey_welcomes.len(), "rekey_welcome_persist=unconfirmed");
        }
        ok
    }

    /// The reopen: the owed list from disk. Nothing goes out before the
    /// first catch-up says this node is level ([`Self::release_owed_welcomes`]).
    pub(crate) fn load_owed_welcomes(&mut self, owed: Vec<PendingRekeyWelcome>) {
        self.recovery.rekey_welcomes = owed;
        self.recovery.owed_wait_since = (!self.recovery.rekey_welcomes.is_empty()).then(|| self.presence_now());
        self.settle_kept_by_owed();
    }

    /// On the beat: judge the records, then either release a reopen's or
    /// resend what a hold stopped. A reopen releases once, for every record,
    /// n-m peers other than the restored seat reported their head since the
    /// open, none is ahead and nothing is pending: a later restore this seat
    /// did not sign has a signer among any n-m of them. Nothing gives up.
    pub(crate) fn release_owed_welcomes(&mut self) {
        self.drop_superseded_welcomes();
        if self.recovery.rekey_welcomes.is_empty() {
            self.recovery.owed_wait_since = None;
            return;
        }
        let Some(since) = self.recovery.owed_wait_since else {
            self.respawn_owed_welcomes();
            return;
        };
        if self.recovery.rekey_welcomes.iter().all(|w| self.level_with_peers_since(&w.member, since)) {
            tracing::info!(owed = self.recovery.rekey_welcomes.len(), "rekey_welcome=released");
            self.recovery.owed_wait_since = None;
            self.respawn_owed_welcomes();
        }
    }

    /// Every owed Welcome the projection still names goes out again, its
    /// commit first (gap 1). Held while a reopen waits for its catch-up.
    pub(crate) fn respawn_owed_welcomes(&mut self) {
        if self.delivery.evicted {
            self.drop_all_owed_welcomes("evicted");
            return;
        }
        self.drop_dead_welcomes();
        self.drop_superseded_welcomes();
        // an own commit may still wait for the disk
        if self.active.as_ref().is_some_and(|a| a.handle.log_behind()) {
            return;
        }
        // N3: held, not dropped - a displaced restore sends them again
        if self.recovery.owed_wait_since.is_some() || self.seat_restored_elsewhere() {
            return;
        }
        let owed: Vec<PendingRekeyWelcome> =
            self.recovery.rekey_welcomes.iter().filter(|w| self.owed_verdict(w) == Owed::Send).cloned().collect();
        for w in owed {
            let digest = molt_net::commit_digest(&w.commit);
            if self.recovery.rekey_deliveries.iter().any(|d| molt_net::commit_digest(&d.rekey.commit) == digest) {
                continue;
            }
            self.spawn_owed_welcome(&w);
        }
    }

    /// One owed Welcome's delivery task, commit first, on the union relays.
    fn spawn_owed_welcome(&mut self, w: &PendingRekeyWelcome) {
        let Some(nostr) = self.nostr.as_ref() else {
            return;
        };
        // the commit's laggards open it under the epoch it was made at
        let prev_exporter = self.group_net.as_ref().and_then(|g| {
            let m = g.mls.lock().ok()?;
            molt_net::mls::wire_epoch(&w.commit)
                .and_then(|e| m.exporter_for_epoch(e))
                .or_else(|| m.exporter_ring().first().copied())
        });
        let Some(prev_exporter) = prev_exporter else {
            tracing::debug!(member = %w.member, reason = "no_group", "rekey_welcome=held");
            return;
        };
        let rekey = crate::chain::NostrRekey {
            commit: w.commit.clone(),
            welcome: w.welcome.clone(),
            prev_exporter,
            stamp: w.stamp,
        };
        let payload = molt_net::welcome::WelcomePayload {
            welcome: w.welcome.clone(),
            rotation_seed: nostr.rotation_seed,
            relays: nostr.relays.iter().take(molt_net::welcome::MAX_PAYLOAD_RELAYS).cloned().collect(),
            founded_ts: w.founded_ts,
            block_v2: w.block_v2,
            rekeyed: w.rekeyed.clone(),
        };
        let mut delivery = crate::nostr_ritual::RekeyDelivery {
            member: w.member.clone(),
            to: w.to.clone(),
            rekey,
            payload,
            link_relays: w.link_relays.clone(),
            task: None,
        };
        delivery.task = self.rekey_delivery_task(&delivery);
        if delivery.task.is_none() {
            tracing::warn!(member = %w.member, reason = "no_dialable_relay", "rekey_welcome=held");
        } else {
            tracing::info!(member = %w.member, "rekey_welcome=respawned");
        }
        self.recovery.rekey_deliveries.push(delivery);
    }

    /// A delivery task for `d` on the relays this node may dial now: the
    /// commit on the group's, the Welcome on the union. `None` while none.
    pub(crate) fn rekey_delivery_task(
        &self,
        d: &crate::nostr_ritual::RekeyDelivery,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let group_relays = self.dialable_group_relays();
        let welcome_relays = self.welcome_relays(&d.link_relays);
        if group_relays.is_empty() || self.seat_restored_elsewhere() {
            return None;
        }
        let held = self.recovery.rekey_welcomes.iter().any(|w| w.held && w.commit == d.rekey.commit);
        let hold = if held { crate::nostr_ritual::WELCOME_HOLD } else { std::time::Duration::ZERO };
        let dialer = self.dialer_for().ok()?;
        let nostr = self.nostr.as_ref()?;
        let net = molt_net::ritual_net::RitualNet::new(dialer.clone(), welcome_relays, &nostr.sk).ok()?;
        let channel =
            molt_net::ritual_net::GroupChannel::new(dialer, group_relays, nostr.rotation_seed).with_group_expiry();
        Some(crate::nostr_ritual::spawn_rekey_delivery(
            channel,
            net,
            d.to.clone(),
            d.rekey.clone(),
            d.payload.clone(),
            d.member.clone(),
            self.card_relays(&d.link_relays),
            hold,
            self.cmd_tx.clone(),
        ))
    }
}
