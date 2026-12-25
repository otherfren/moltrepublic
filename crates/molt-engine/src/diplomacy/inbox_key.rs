// SPDX-License-Identifier: GPL-3.0-or-later

//! The DAO's inbox secret: one per epoch, drawn by a seat, held by all. A
//! new epoch each month, and at once after a seat's restore or a new DAO key.
//!
//! The epoch's number says when it ends, so all seats write the same card. If
//! two seats draw for one epoch, everybody holds both: a card may name either.

use molt_core::diplomacy::ModeValue;
use molt_core::ext_store::{inbox_root, DipRecord, InboxKey, MemberSecret};
use molt_storage::identity_sign;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::book::Diplomacy;
use super::post::order;
use crate::ext_store::shelf::hash_of;
use crate::ext_store::{Open, Verdict};
use crate::State;

const PERIOD_SECS: u64 = 30 * 86_400;
/// Epochs a period has room for.
const PER_PERIOD: u32 = 4_096;
/// How long a secret outlives its period: an event stays 14 days at a relay.
pub(super) const KEEP_SECS: u64 = 21 * 86_400;
/// Before the next seat draws in the first one's place.
const STEP_SECS: u64 = 60;
/// A clock this much ahead may open the next period.
const SKEW_SECS: u64 = 3_600;
/// No card made by now works longer.
pub(super) const CARD_MAX_SECS: u64 = PERIOD_SECS + KEEP_SECS + SKEW_SECS;
/// Secrets one seat may draw in a period: 255 seats leave half of it free.
const PER_SEAT: usize = 8;

/// The first epoch of the period at `now`.
pub(super) fn first_epoch(now: u64) -> u32 {
    u32::try_from(now / PERIOD_SECS).unwrap_or(u32::MAX).saturating_mul(PER_PERIOD)
}

/// When the secret of `epoch` is erased.
pub(super) fn not_after(epoch: u32) -> u64 {
    (u64::from(epoch / PER_PERIOD) + 1) * PERIOD_SECS + KEEP_SECS
}

/// A secret as its record has it.
pub(super) fn bytes(secret: &MemberSecret) -> Option<Zeroizing<[u8; 32]>> {
    let mut out = Zeroizing::new([0; 32]);
    hex::decode_to_slice(&secret.0, out.as_mut()).ok()?;
    Some(out)
}

/// The public half, hex.
pub(super) fn public(k: &InboxKey) -> Option<String> {
    let secret = molt_daokey::seal::InboxSecret::new(k.epoch, &*bytes(&k.secret)?);
    Some(hex::encode(secret.public().key()))
}

/// The secrets held, newest epoch first and the seats in order.
pub(super) fn held(o: &Open<Diplomacy>) -> Vec<&InboxKey> {
    let roots = o.shelf.index().inbox_keys.iter().filter_map(|id| o.shelf.root(id));
    let keys = roots.flat_map(|e| e.records()).filter_map(|h| if let DipRecord::InboxKey(k) = &h.rec { Some(k) } else { None });
    let mut all: Vec<&InboxKey> = keys.collect();
    all.sort_by(|a, b| b.epoch.cmp(&a.epoch).then(a.by.cmp(&b.by)));
    all
}

/// When, on the running clock, a secret was first missed here, and for which epoch.
#[derive(Default)]
pub(super) struct Drawing(Option<(u32, u64)>);

impl State {
    /// What a new secret is needed for: another DAO key, or a seat that was
    /// restored on another device.
    fn dip_basis(&self) -> Option<String> {
        let (_, key) = self.dao.key()?;
        let mut pre = Vec::new();
        molt_core::put_bytes(&mut pre, b"molt-dip-inbox-basis-v1");
        molt_core::put_bytes(&mut pre, key.as_bytes());
        for row in self.vault_founding_table() {
            molt_core::put_bytes(&mut pre, row.member.as_bytes());
            molt_core::put_bytes(&mut pre, self.working_nostr_pk(&row.member).as_bytes());
        }
        Some(hex::encode(Sha256::digest(&pre)))
    }

    /// The epoch new cards name; `None` while it has to be drawn.
    pub(super) fn dip_epoch(&self, o: &Open<Diplomacy>, now: u64) -> Option<u32> {
        let first = first_epoch(now);
        let newest = held(o).into_iter().find(|k| k.epoch < first.saturating_add(PER_PERIOD))?;
        (newest.epoch >= first && Some(&newest.basis) == self.dip_basis().as_ref()).then_some(newest.epoch)
    }

    /// Whether a peer's secret is taken. One far up in its period would leave
    /// no number for the next: it waits for those before it.
    pub(super) fn dip_inbox_fits(o: &Open<Diplomacy>, k: &InboxKey, now: u64) -> Result<(), Verdict> {
        if now >= not_after(k.epoch) {
            return Err(Verdict::No("epoch over"));
        }
        if k.epoch >= first_epoch(now.saturating_add(SKEW_SECS)).saturating_add(PER_PERIOD) {
            return Err(Verdict::No("epoch ahead"));
        }
        let first = k.epoch - k.epoch % PER_PERIOD;
        let all = held(o);
        let of_period = || all.iter().filter(|h| h.epoch >= first && h.epoch - first < PER_PERIOD);
        let next = of_period().map(|h| h.epoch.saturating_add(1)).max().unwrap_or(first);
        if k.epoch > next {
            return Err(Verdict::Wait);
        }
        if of_period().filter(|h| h.by == k.by && h.epoch != k.epoch).count() >= PER_SEAT {
            return Err(Verdict::No("epochs of one seat"));
        }
        Ok(())
    }

    /// Draws the epoch's secret when it is due and this seat's turn.
    pub(super) fn dip_draw(&mut self, now: u64) {
        let due = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced && self.diplomacy_mode().value == ModeValue::On);
        let Some(o) = due.filter(|o| self.dip_epoch(o, now).is_none()) else {
            self.dip.drawing = Drawing(None);
            return;
        };
        let Some(basis) = self.dip_basis() else { return };
        let first = first_epoch(now);
        let last = held(o).into_iter().map(|k| k.epoch).find(|e| (first..first.saturating_add(PER_PERIOD)).contains(e));
        let epoch = last.map_or(first, |e| e.saturating_add(1));
        if epoch / PER_PERIOD != first / PER_PERIOD {
            return;
        }
        let passed = self.dip_running();
        let since = self.dip.drawing.0.filter(|(e, _)| *e == epoch).map_or(passed, |(_, at)| at);
        self.dip.drawing = Drawing(Some((epoch, since)));
        let me = self.member();
        let Some(turn) = order(&inbox_root(epoch), &self.dip_online()).iter().position(|s| *s == me) else { return };
        let turn = u64::try_from(turn).unwrap_or(u64::MAX);
        if passed < since.saturating_add(turn.saturating_mul(STEP_SECS)) || self.dip.ext.open.as_ref().is_some_and(|o| o.shelf.root(&hash_of(&inbox_root(epoch))).is_some()) {
            return;
        }
        let (Some(secret), Some(sk)) = (super::drive::random(), self.identity_sk.as_ref()) else { return };
        let mut k = InboxKey { epoch, secret: MemberSecret(hex::encode(*secret)), basis, by: me, sig: String::new() };
        k.sig = identity_sign(sk, &k.signed_bytes(&self.republic_id()));
        match self.ext_put::<Diplomacy>(vec![DipRecord::InboxKey(k)]) {
            Ok(()) => tracing::info!(epoch, "diplomacy_inbox=drawn"),
            Err(e) => tracing::warn!(epoch, error = %e, "diplomacy_inbox=not_drawn"),
        }
    }
}
