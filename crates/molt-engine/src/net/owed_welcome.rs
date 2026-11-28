//! The durable owed re-key Welcome (`docs/transport/rekey_binding_plan.md`
//! stage 1, gaps 1 and 9): a coordinator that re-keyed the group for a
//! restored seat keeps the Welcome on disk until a relay took it, and
//! re-sends it at every open. It drops a record only on positive evidence
//! (a later `Restored` of the seat, or its own commit rewound), never
//! because a relay lacks something.

use molt_core::{ChainChange, MembershipOp, MoltError, PendingRekeyWelcome, Reply};

use crate::State;

impl State {
    /// The relays a Welcome goes out on: the group's dialable ones plus the
    /// restore card's (where the device listens) that pass this node's dial
    /// gate (gap 9). The commit stays on the group's.
    pub(crate) fn welcome_relays(&self, link_relays: &[String]) -> Vec<String> {
        let mut relays = self.dialable_group_relays();
        for v in molt_core::relay::diagnose_invite_relays(link_relays, &self.session.settings.relays, self.clearnet_session)
        {
            if v.blocked.is_none() && !relays.contains(&v.url) {
                relays.push(v.url);
            }
        }
        relays
    }

    /// Whether this node owes the device at `anchor` its Welcome for `member`:
    /// its retried request is then not refused, the Welcome answers it.
    pub(crate) fn welcome_owed_to(&self, member: &str, anchor: &str) -> bool {
        self.recovery.rekey_welcomes.iter().any(|w| w.member == member && w.to == anchor)
    }

    /// Remember an owed Welcome in memory; a newer re-key of the seat
    /// replaces its older record. The caller persists the list.
    pub(crate) fn owe_welcome(&mut self, owed: PendingRekeyWelcome) -> Vec<PendingRekeyWelcome> {
        self.recovery.rekey_welcomes.retain(|w| w.member != owed.member);
        self.recovery.rekey_welcomes.push(owed);
        self.recovery.rekey_welcomes.clone()
    }

    /// A relay took a Welcome this node owed: its record ends.
    pub(crate) fn cmd_net_welcome_delivered(&mut self, member: &str, commit: &[u8; 32]) -> Result<Reply, MoltError> {
        let of = |m: &str, c: &[u8]| m == member && molt_net::commit_digest(c) == *commit;
        self.recovery.rekey_deliveries.retain(|d| !of(&d.member, &d.rekey.commit));
        self.drop_owed_welcomes(|w| of(&w.member, &w.commit), "delivered");
        Ok(Reply::Ack)
    }

    /// Guard (i): a later `Restored` block of `member` for another device
    /// (`anchor`) makes every older owed Welcome of the seat moot. The same
    /// device's card re-based to a new height keeps it.
    pub(crate) fn drop_welcomes_restored_past(&mut self, member: &str, height: u64, anchor: Option<&str>) {
        self.drop_owed_welcomes(
            |w| w.member == member && w.height < height && anchor != Some(w.to.as_str()),
            "restored_again",
        );
    }

    /// Guard (ii): this node's own re-key lost a contest; its Welcome would
    /// put the device on a branch nobody is on.
    pub(crate) fn drop_lost_welcomes(&mut self, lost: &[[u8; 32]]) {
        if lost.is_empty() {
            return;
        }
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

    /// Write the owed-Welcome list through the writer, synced.
    pub(crate) fn persist_owed_welcomes(&self) {
        if let Some(active) = self.active.as_ref() {
            if !active.handle.set_rekey_welcomes_blocking(self.recovery.rekey_welcomes.clone()) {
                tracing::warn!(owed = self.recovery.rekey_welcomes.len(), "rekey_welcome_persist=unconfirmed");
            }
        }
    }

    /// At the open: every owed Welcome a later `Restored` of its seat has
    /// not made moot goes out again, its commit first (gap 1).
    pub(crate) fn respawn_owed_welcomes(&mut self) {
        let restored: Vec<(String, u64, Option<String>)> = self
            .chain
            .blocks
            .iter()
            .filter_map(|b| match &b.change {
                ChainChange::Membership { op: MembershipOp::Restored, member, nostr_pk, .. } => {
                    Some((member.clone(), b.height, nostr_pk.clone()))
                }
                _ => None,
            })
            .collect();
        for (member, height, anchor) in restored {
            self.drop_welcomes_restored_past(&member, height, anchor.as_deref());
        }
        let owed = self.recovery.rekey_welcomes.clone();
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
            tracing::warn!(member = %w.member, reason = "no_group", "rekey_welcome=held");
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
        if group_relays.is_empty() {
            return None;
        }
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
            self.cmd_tx.clone(),
        ))
    }
}
