//! The durable owed re-key Welcome (`docs/transport/rekey_binding_plan.md`
//! stage 1, gaps 1 and 9): a coordinator that re-keyed the group for a
//! restored seat keeps the Welcome on disk until a relay took it, and
//! re-sends it at every open. It drops a record only on positive evidence
//! (a later `Restored` of the seat, or its own commit rewound), never
//! because a relay lacks something.

use molt_core::{MoltError, PendingRekeyWelcome, Reply};

use crate::State;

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

    /// Guard (i): the projection names another device for the seat (a
    /// later `Restored`, applied, caught up, re-based or folded into a cut).
    /// An empty projection is absence, never evidence.
    pub(crate) fn drop_superseded_welcomes(&mut self) {
        if self.recovery.rekey_welcomes.is_empty() {
            return;
        }
        let gone: Vec<(String, String)> = self
            .recovery
            .rekey_welcomes
            .iter()
            .filter(|w| {
                let now = self.working_nostr_pk(&w.member);
                !now.is_empty() && now != w.to
            })
            .map(|w| (w.member.clone(), w.to.clone()))
            .collect();
        if !gone.is_empty() {
            self.drop_owed_welcomes(|w| gone.contains(&(w.member.clone(), w.to.clone())), "superseded");
        }
    }

    /// An evicted seat publishes nothing: every owed Welcome ends.
    pub(crate) fn drop_all_owed_welcomes(&mut self, why: &str) {
        self.drop_owed_welcomes(|_| true, why);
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

    /// Test seam: replace the owed list, on disk too.
    #[cfg(test)]
    pub(crate) fn persist_owed_for_test(&mut self, owed: Vec<PendingRekeyWelcome>) -> bool {
        self.recovery.rekey_welcomes = owed;
        self.active.as_ref().is_some_and(|a| a.handle.set_rekey_welcomes_blocking(self.recovery.rekey_welcomes.clone()))
    }

    /// Write the owed-Welcome list through the writer, synced.
    pub(crate) fn persist_owed_welcomes(&self) {
        if let Some(active) = self.active.as_ref() {
            if !active.handle.set_rekey_welcomes_blocking(self.recovery.rekey_welcomes.clone()) {
                tracing::warn!(owed = self.recovery.rekey_welcomes.len(), "rekey_welcome_persist=unconfirmed");
            }
        }
    }

    /// The reopen: the owed list from disk. Nothing goes out before the
    /// first catch-up says this node is level ([`Self::release_owed_welcomes`]).
    pub(crate) fn load_owed_welcomes(&mut self, owed: Vec<PendingRekeyWelcome>) {
        self.recovery.rekey_welcomes = owed;
        self.recovery.owed_wait_since = (!self.recovery.rekey_welcomes.is_empty()).then(|| self.presence_now());
    }

    /// On the beat: a reopened node releases its owed Welcomes once every
    /// online peer reported its head since the reopen and none is ahead. A
    /// seat alone online waits for the first peer; nothing gives up.
    pub(crate) fn release_owed_welcomes(&mut self) {
        self.drop_superseded_welcomes();
        let Some(since) = self.recovery.owed_wait_since else {
            return;
        };
        if self.recovery.rekey_welcomes.is_empty() {
            self.recovery.owed_wait_since = None;
            return;
        }
        let me = self.member();
        let silent: Vec<String> = self.chain_lag().silent.into_iter().map(|s| s.member).collect();
        let reported = |m: &String| self.chain.peer_head_at.get(m).is_some_and(|t| *t >= since);
        let peers: Vec<String> = self.roster().into_iter().filter(|m| *m != me).collect();
        let heard_any = peers.iter().any(reported);
        let all_online_reported = peers.iter().filter(|m| !silent.contains(m)).all(reported);
        let level = self.furthest_peer_ahead().is_none()
            && self.chain.pending_blocks.is_empty()
            && self.chain.fork_candidates.is_empty()
            && !self.chain_unsettled();
        if heard_any && all_online_reported && level {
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
        self.drop_superseded_welcomes();
        if self.recovery.owed_wait_since.is_some() {
            return;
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
            self.dialable_card_relays(&d.link_relays),
            self.cmd_tx.clone(),
        ))
    }
}
