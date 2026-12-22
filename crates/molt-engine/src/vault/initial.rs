// SPDX-License-Identifier: GPL-3.0-or-later
//! First protected distribution. Each holder announces a fresh per-deposit
//! key over authenticated MLS. Before sending, the dealer replaces the raw
//! share in its device journal with a retryable ciphertext for that key.
//! Only the signed commitments and payload reference enter the chain.

use super::{grant::seat_x, receipts, rotation};
use crate::State;
use molt_core::vault::{VaultDeposit, VaultOp};
use molt_core::{ChainChange, Surface};
use molt_vault::Share;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub(super) enum Delivery {
    Pending([u8; 32]),
    Sent { pk: String, sealed: Vec<u8> },
}

impl Delivery {
    fn seal(&mut self, pk: &str, aad: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::Pending(bytes) => {
                if molt_vault::canonical_vault_pk(pk).ok()? != pk {
                    return None;
                }
                let sealed = molt_vault::seal_resp(
                    pk,
                    &Share::from_bytes(*bytes),
                    aad,
                    &mut super::deposit::os_rng().ok()?,
                )
                .ok()?
                .to_vec();
                *self = Self::Sent {
                    pk: pk.into(),
                    sealed: sealed.clone(),
                };
                Some(sealed)
            }
            Self::Sent { pk: prior, sealed } => (pk == prior).then(|| sealed.clone()),
        }
    }
}

// Externally tagged so a different kind of journal is never interpreted
// as empty, including an in-flight rotation after a restart.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub(super) enum Journal {
    InitialDealerV1 {
        devices: String,
        deliveries: Vec<(u8, Delivery)>,
        /// The height that must be final before an ended card's journal goes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ends_at: Option<u64>,
    },
    InitialHolderV1 {
        devices: String,
        seed: [u8; 32],
        /// The height that must be final before an ended card's journal goes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ends_at: Option<u64>,
    },
}

impl Journal {
    fn ends_at(&mut self) -> &mut Option<u64> {
        match self {
            Self::InitialDealerV1 { ends_at, .. } | Self::InitialHolderV1 { ends_at, .. } => ends_at,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Message {
    Ask {
        devices: String,
        pk: String,
    },
    Deliver {
        devices: String,
        to: String,
        sealed: String,
    },
}

fn binding(rid: &str, sid: &str, holder: &str, devices: &str) -> Vec<u8> {
    let mut aad = b"molt-vault-initial-v1\0".to_vec();
    for field in [rid, sid, holder, devices] {
        molt_core::put_bytes(&mut aad, field.as_bytes());
    }
    aad
}

fn id(sid: &str) -> Option<[u8; 32]> {
    hex::decode(sid).ok()?.try_into().ok()
}

/// The journal in the slot, alone or carried by a running round. The outer
/// `None` is an unreadable slot, never an empty one.
pub(super) fn read(st: &State, sid: &str) -> Option<Option<Journal>> {
    let raw = st
        .active
        .as_ref()?
        .handle
        .read_vault_round_blocking(id(sid)?)
        .ok()?;
    let Some(raw) = raw else { return Some(None) };
    if let Ok(journal) = serde_json::from_slice(&raw) {
        return Some(Some(journal));
    }
    rotation::load(st, sid).map(|r| r.initial)
}

fn write(st: &State, sid: &str, journal: &Journal) -> Option<()> {
    match rotation::load(st, sid) {
        Some(mut round) => {
            round.initial = Some(journal.clone());
            rotation::store(st, sid, &round)
        }
        None => rotation::store(st, sid, journal),
    }
}

/// Drop the journal; a round carrying it stays.
pub(super) fn clear(st: &State, sid: &str) {
    let (Some(Some(_)), Some(active), Some(key)) = (read(st, sid), st.active.as_ref(), id(sid)) else {
        return;
    };
    let done = match rotation::load(st, sid) {
        Some(mut round) => {
            round.initial = None;
            rotation::store(st, sid, &round).is_some()
        }
        None => active.handle.clear_vault_round_blocking(key).is_ok(),
    };
    if !done {
        tracing::warn!(secret_id=%sid,"vault: initial delivery cleanup pending");
    }
}

pub(super) fn prepare(st: &State, sid: &str, shares: Vec<(u8, Share)>) -> Option<()> {
    if read(st, sid)?.is_some() {
        return None;
    }
    let devices = rotation::devices(st)?;
    let deliveries = shares
        .into_iter()
        .map(|(x, s)| (x, Delivery::Pending(*s.as_bytes())))
        .collect();
    write(
        st,
        sid,
        &Journal::InitialDealerV1 {
            devices,
            deliveries,
            ends_at: None,
        },
    )
}

fn verified(st: &State, dep: &VaultDeposit, share: &Share) -> Option<()> {
    let me = st.member();
    if !dep.holders.contains(&me) {
        return None;
    }
    let x = seat_x(&st.vault_ctx()?, &me)?;
    let commitments = dep
        .epoch
        .as_ref()
        .map_or(&dep.commitments, |e| &e.commitments);
    let points = commitments
        .iter()
        .map(|s| id(s))
        .collect::<Option<Vec<_>>>()?;
    (points.len() == usize::from(dep.m) && molt_vault::verify_share(&points, x, share))
        .then_some(())
}

/// Require a local active share matching the exact adopted epoch.
pub(crate) fn share(st: &State, dep: &VaultDeposit, sid: &str) -> Option<Share> {
    held(st, dep, sid).flatten()
}

/// The same share; the outer `None` is unreadable custody, never a missing share.
pub(super) fn held(st: &State, dep: &VaultDeposit, sid: &str) -> Option<Option<Share>> {
    if dep.protected_at.is_none() || molt_core::vault::secret_id(&st.republic_id(), dep) != sid {
        return Some(None);
    }
    let key = id(sid)?;
    let epoch = match &dep.epoch {
        Some(e) => id(&e.digest())?,
        None => key,
    };
    let raw = st
        .active
        .as_ref()?
        .handle
        .held_vault_epoch_blocking(key, epoch)
        .ok()?;
    Some(
        raw.map(|raw| Share::from_bytes(*raw))
            .filter(|share| verified(st, dep, share).is_some()),
    )
}

fn send(st: &mut State, sid: &str, msg: Message) {
    if let Ok(body) = serde_json::to_string(&msg) {
        rotation::publish(st, sid, format!("I{body}"));
    }
}

fn confirmed(st: &State, sid: &str, dep: &VaultDeposit) -> usize {
    let by = st.vault_rx.status.receipts.get(sid);
    let me = st.member();
    dep.holders
        .iter()
        .filter(|h| {
            by.and_then(|m| m.get(*h)).is_some_and(|r| r.verified)
                && (**h != me || (st.vault_payload_held(sid) && share(st, dep, sid).is_some()))
        })
        .count()
}

// The restored holder has no prior receipt history. A new approved
// transport binding after the deposit makes the old delivery unusable.
// The actual rotation still needs m independent surviving sources.
fn restored_since(st: &State, dep: &VaultDeposit) -> bool {
    let me = st.member();
    if !dep.holders.contains(&me) || !st.chain.anchors.contains_key(&me) {
        return false;
    }
    for block in st.chain.blocks.iter().rev() {
        match &block.change {
            ChainChange::Membership {
                op: molt_core::chain::MembershipOp::Restored,
                member,
                ..
            } if member == &me => return true,
            ChainChange::Applied {
                surface: Surface::Vault,
                payload,
                ..
            } if matches!(serde_json::from_value::<VaultOp>(payload.clone()), Ok(VaultOp::Deposit(d)) if &d==dep) => {
                return false
            }
            _ => {}
        }
    }
    false
}

pub(super) fn can_rotate(st: &State, sid: &str) -> bool {
    match read(st, sid) {
        Some(None) => true,
        Some(Some(_)) => receipts::known_deposit(st, sid).is_some_and(|dep| {
            confirmed(st, sid, &dep) >= usize::from(dep.m) || restored_since(st, &dep)
        }),
        None => false,
    }
}

// A pending proposal is not evidence that a later cut covered it.
// Record the upper bound only after adoption, including catch-up.
fn observe(st: &State, sid: &str, dep: &VaultDeposit) {
    let (Some(a), Some(key), Some(head)) = (&st.active, id(sid), &st.chain.head) else {
        return;
    };
    if dep.protected_at.is_some()
        && st.vault_state().is_current(sid)
        && a.handle
            .note_vault_custody_blocking(
                key,
                head.height,
                super::fold::custody_slot(&st.republic_id(), dep),
            )
            .is_err()
    {
        tracing::warn!(secret_id=%sid,"vault: custody observation pending");
    }
}

pub(super) fn on_deposit(st: &mut State, sid: &str) {
    if !rotation::eligible(st) {
        return;
    }
    if let Some(dep) = receipts::live_deposits(st).remove(sid) {
        drive(st, sid, &dep);
        observe(st, sid, &dep);
    }
}

pub(super) fn tick(st: &mut State) {
    if !rotation::eligible(st) {
        return;
    }
    let live = receipts::live_deposits(st);
    settle_ended(st, &live);
    for (sid, dep) in live {
        drive(st, &sid, &dep);
        observe(st, &sid, &dep);
    }
}

/// A card that ended can still seal with the signatures collected for it.
/// This seat's own names no height above its head + 1, with or without
/// `prev` bound (block-v2), so the journal goes once the block there is
/// final without the deposit. Read from the journals: a card may be gone.
fn settle_ended(st: &mut State, live: &std::collections::BTreeMap<String, VaultDeposit>) -> Option<()> {
    let custody = st.active.as_ref()?.handle.vault_custody_blocking().ok()?;
    let next = st.chain.head.as_ref()?.height + 1;
    let rid = st.republic_id();
    let vault = st.vault_state();
    let slots: std::collections::BTreeSet<_> = vault
        .current
        .values()
        .filter_map(|sid| vault.versions.get(sid))
        .map(|v| super::fold::custody_slot(&rid, &v.deposit))
        .collect();
    let mut ending = std::collections::BTreeMap::new();
    for entry in custody.into_iter().filter(|e| e.round) {
        let sid = hex::encode(entry.id);
        let Some(Some(mut journal)) = read(st, &sid) else {
            continue;
        };
        if live.contains_key(&sid) {
            if journal.ends_at().take().is_some() {
                write(st, &sid, &journal);
            }
            continue;
        }
        // a replaced version is the cut's (`vault_retire_at_cut`)
        if vault.versions.contains_key(&sid) || entry.observed.is_some_and(|(_, slot)| slots.contains(&slot)) {
            continue;
        }
        let at = match *journal.ends_at() {
            Some(at) => at,
            None => {
                *journal.ends_at() = Some(next);
                if write(st, &sid, &journal).is_none() {
                    continue;
                }
                next
            }
        };
        if st.is_final(at) {
            clear(st, &sid);
        } else {
            ending.insert(sid, at);
        }
    }
    st.vault_rx.ending = ending;
    Some(())
}

/// Erasures whose block exists and is not final yet (`effects_waiting`).
pub(crate) fn erasures_waiting(st: &State) -> Vec<(String, u64)> {
    let head = st.chain.head.as_ref().map_or(0, |h| h.height);
    st.vault_rx
        .ending
        .iter()
        .filter(|(_, at)| **at <= head && !st.is_final(**at))
        .map(|(sid, at)| (sid.clone(), *at))
        .collect()
}

/// Whether m holders, or a certified epoch, hold the current version `dep`.
pub(super) fn held_by_enough(st: &State, sid: &str, dep: &VaultDeposit) -> bool {
    let me = st.member();
    let receipts = st.vault_rx.status.receipts.get(sid);
    let held = |h: &&String| {
        receipts.and_then(|r| r.get(*h)).is_some_and(|r| r.verified) && (**h != me || share(st, dep, sid).is_some())
    };
    dep.protected_at.is_none() || dep.epoch.is_some() || dep.holders.iter().filter(held).count() >= usize::from(dep.m)
}

fn drive(st: &mut State, sid: &str, dep: &VaultDeposit) -> Option<()> {
    if dep.protected_at.is_none() || dep.epoch.is_some() {
        return None;
    }
    let journal = read(st, sid)?;
    if dep.depositor == st.member() {
        if journal.is_some() && confirmed(st, sid, dep) == dep.holders.len() {
            clear(st, sid);
        }
        return None;
    }
    if !dep.holders.contains(&st.member()) || share(st, dep, sid).is_some() {
        if journal.is_some() {
            clear(st, sid);
        }
        return None;
    }
    let devices = rotation::devices(st)?;
    // If the process stopped after durable staging, finish activation
    // locally. The initial candidate was verified before it was staged.
    if matches!(&journal, Some(Journal::InitialHolderV1 { devices:bound,.. }) if *bound==devices) {
        let key = id(sid)?;
        if st
            .active
            .as_ref()?
            .handle
            .activate_vault_epoch_blocking(key, None, key)
            .is_ok()
        {
            share(st, dep, sid)?;
            clear(st, sid);
            receipts::on_payload_held(st);
            return Some(());
        }
    }
    let journal = match journal {
        Some(j) => j,
        None => {
            let mut j = Journal::InitialHolderV1 {
                devices: devices.clone(),
                seed: [0; 32],
                ends_at: None,
            };
            if let Journal::InitialHolderV1 { seed, .. } = &mut j {
                getrandom::getrandom(seed).ok()?;
            }
            write(st, sid, &j)?;
            j
        }
    };
    let Journal::InitialHolderV1 {
        devices: expected,
        seed,
        ..
    } = &journal
    else {
        return None;
    };
    if *expected != devices {
        return None;
    }
    let (_, pk) = molt_vault::vault_keypair(seed);
    send(st, sid, Message::Ask { devices, pk });
    Some(())
}

pub(super) fn on_initial(st: &mut State, from: &str, sid: &str, body: &str) {
    if rotation::eligible(st) {
        receive(st, from, sid, body);
    }
}

fn receive(st: &mut State, from: &str, sid: &str, body: &str) -> Option<()> {
    let msg = serde_json::from_str::<Message>(body).ok()?;
    let me = st.member();
    if matches!(&msg, Message::Deliver {to,..} if to!=&me) {
        return None;
    }
    let dep = receipts::live_deposits(st).remove(sid)?;
    if dep.protected_at.is_none() || dep.epoch.is_some() {
        return None;
    }
    let mut journal = read(st, sid)??;
    let roster = rotation::devices(st)?;
    match (&mut journal, msg) {
        (
            Journal::InitialDealerV1 {
                devices: expected,
                deliveries,
                ..
            },
            Message::Ask { devices, pk },
        ) if me == dep.depositor
            && devices == roster
            && *expected == devices
            && dep.holders.iter().any(|h| h == from) =>
        {
            let x = seat_x(&st.vault_ctx()?, from)?;
            let (_, delivery) = deliveries.iter_mut().find(|(i, _)| *i == x)?;
            let pending = matches!(delivery, Delivery::Pending(_));
            let sealed = delivery.seal(&pk, &binding(&st.republic_id(), sid, from, &devices))?;
            if pending {
                write(st, sid, &journal)?;
            }
            send(
                st,
                sid,
                Message::Deliver {
                    devices,
                    to: from.into(),
                    sealed: hex::encode(sealed),
                },
            );
        }
        (
            Journal::InitialHolderV1 {
                devices: expected,
                seed,
                ..
            },
            Message::Deliver {
                devices,
                to,
                sealed,
            },
        ) if from == dep.depositor && devices == roster && *expected == devices && to == me => {
            let (sk, _) = molt_vault::vault_keypair(seed);
            let opened = molt_vault::open_resp(
                &sk,
                &hex::decode(sealed).ok()?,
                &binding(&st.republic_id(), sid, &me, &devices),
            )
            .ok()?;
            verified(st, &dep, &opened)?;
            let key = id(sid)?;
            let handle = &st.active.as_ref()?.handle;
            handle
                .stage_vault_epoch_blocking(key, None, key, Zeroizing::new(*opened.as_bytes()))
                .ok()?;
            handle.activate_vault_epoch_blocking(key, None, key).ok()?;
            share(st, &dep, sid)?;
            observe(st, sid, &dep);
            clear(st, sid);
            receipts::on_payload_held(st);
        }
        _ => return None,
    }
    Some(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_delivery_binds_recipient_and_cannot_retarget() {
        let (sk, pk) = molt_vault::vault_keypair(&[4; 32]);
        let mut entry = Delivery::Pending([7; 32]);
        let aad = binding("rid", "sid", "bob", "device");
        let sealed = entry.seal(&pk, &aad).expect("valid delivery");
        let recovered = molt_vault::open_resp(&sk, &sealed, &aad).expect("valid delivery");
        assert_eq!(recovered.as_bytes(), &[7; 32]);
        for wrong in [
            binding("rid", "sid", "eve", "device"),
            binding("rid", "other", "bob", "device"),
            binding("rid", "sid", "bob", "changed"),
        ] {
            assert!(molt_vault::open_resp(&sk, &sealed, &wrong).is_err());
        }
        let bytes = serde_json::to_vec(&entry).expect("valid delivery");
        let mut reopened: Delivery = serde_json::from_slice(&bytes).expect("valid delivery");
        assert!(matches!(reopened, Delivery::Sent { .. }));
        assert_eq!(reopened.seal(&pk, &aad).expect("valid delivery"), sealed);
        assert!(reopened
            .seal(&molt_vault::vault_keypair(&[5; 32]).1, &aad)
            .is_none());
    }
}

#[cfg(test)]
pub(super) mod integration {
    use super::*;
    use molt_core::ProposalState;
    use crate::chain::test_support::{applied, genesis_of, genesis_seat, op, Builder};
    use crate::vault::receipts::TestQueue;
    use molt_core::vault::{secret_id, SecretText, VaultReceipt};
    use molt_net::vault_frames::VaultFrame;

    fn last_message(st: &mut State) -> String {
        let VaultFrame::Rotation(frame) = st
            .vault_rx
            .test_queue
            .as_mut()
            .expect("queue")
            .sent
            .pop()
            .expect("delivery")
        else {
            panic!("expected initial transfer")
        };
        frame
            .body
            .strip_prefix('I')
            .expect("initial protocol")
            .into()
    }

    fn ends_at(st: &State, sid: &str) -> Option<u64> {
        *read(st, sid).expect("readable").expect("journal kept").ends_at()
    }

    /// Every other seat shows this head: it is final.
    fn all_final(st: &mut State) {
        let head = st.chain.head.clone().expect("head").height;
        let block = st.chain.blocks.iter().find(|b| b.height == head).expect("held").clone();
        let id = st.block_id_of(&block);
        for seat in st.roster().into_iter().filter(|s| *s != st.member()).collect::<Vec<_>>() {
            st.chain.peer_on_branch.insert(seat, (1, head, id.clone(), 0));
        }
        assert!(st.is_final(head));
    }

    const SEATS: [&str; 4] = ["a", "b", "c", "d"];

    pub(in crate::vault) struct Fixture {
        pub(in crate::vault) b: Builder,
        pub(in crate::vault) dep: VaultDeposit,
        file: Vec<u8>,
        pub(in crate::vault) sid: String,
        pub(in crate::vault) seats: Vec<State>,
        pub(in crate::vault) dirs: Vec<tempfile::TempDir>,
    }

    /// Four seats, m = 2, one adopted deposit by `a` with nothing delivered.
    pub(in crate::vault) fn undelivered() -> Fixture {
        let mut f = pending();
        f.adopt();
        f
    }

    /// The same deposit, its card still open on every seat.
    fn pending() -> Fixture {
        pending_at(1)
    }

    /// The same card, its deposit dated `at`.
    fn pending_at(at: u64) -> Fixture {
        let mut b = Builder::new_with_features(&SEATS, 2, &["block-v2", "vault"], true);
        b.commit_org(1, "set_features", "vault-rotation", &SEATS[..2]);
        let ctx = crate::vault::ctx_from_founding(2, &genesis_of(&b).0).expect("vault");
        let (dep, file, shares) = molt_vault::build_protected(
            &molt_vault::DepositInput {
                republic_id: &b.republic_id,
                depositor: "a",
                name: "test",
                kind: "text",
                replaces: "",
                text: &SecretText("initial".into()),
                ctx: &ctx,
            },
            at,
            b.key("a"),
            &mut super::super::deposit::os_rng().expect("rng"),
        )
        .expect("deposit");
        let sid = secret_id(&b.republic_id, &dep);
        let (mut seats, mut dirs) = (Vec::new(), Vec::new());
        for name in SEATS {
            let mut st = genesis_seat(name, &b, b.blocks.clone());
            dirs.push(crate::net::vault_payload::tests::attach_storage(&mut st, &[(&sid, &file)]));
            st.vault_sync_held();
            st.files.vault.held.insert(sid.clone());
            st.vault_rx.test_queue = Some(TestQueue { room: 10_000, ..Default::default() });
            st.proposals.insert(2, molt_core::ProposalRecord::new(Surface::Vault, op(&dep), "a".into()));
            seats.push(st);
        }
        prepare(&seats[0], &sid, shares).expect("durable pending shares");
        Fixture { b, dep, file, sid, seats, dirs }
    }

    impl Fixture {
        /// The deposit's block, on every seat.
        fn adopt(&mut self) {
            self.b.commit(applied(2, op(&self.dep)), &SEATS[..2]);
            for st in &mut self.seats {
                st.adopt_chain(self.b.blocks.clone());
            }
        }

        /// Deliver what the seats queued to every other seat, until quiet.
        pub(in crate::vault) fn pump(&mut self) {
            loop {
                let mut sent = Vec::new();
                for st in &mut self.seats {
                    sent.append(&mut st.vault_rx.test_queue.as_mut().expect("queue").sent);
                }
                if sent.is_empty() {
                    return;
                }
                for frame in sent {
                    for st in self.seats.iter_mut().filter(|st| st.member() != *frame.by()) {
                        match &frame {
                            VaultFrame::Rotation(f) => rotation::receive(st, &f.by, &f.secret_id, &f.body),
                            VaultFrame::Receipt(f) => {
                                st.cmd_net_vault_receipt(&f.by, f.secret_id.clone(), f.verdict.as_str().into(), f.rev)
                                    .expect("receipt");
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        /// Every seat but `by` records a verified receipt from `by`.
        pub(in crate::vault) fn receipt(&mut self, by: &str) {
            for st in self.seats.iter_mut().filter(|st| st.member() != by) {
                st.vault_rx
                    .status
                    .receipts
                    .entry(self.sid.clone())
                    .or_default()
                    .insert(by.into(), VaultReceipt { verified: true, rev: 1 });
            }
        }

        pub(in crate::vault) fn share(&self, i: usize) -> Option<Share> {
            share(&self.seats[i], &self.dep, &self.sid)
        }

        fn opens_with(&self, holders: &[usize]) -> bool {
            let shares: Vec<_> = holders
                .iter()
                .filter_map(|&i| {
                    let x = u8::try_from(i + 1).ok()?;
                    Some(molt_vault::SeatShare { seat: SEATS[i].into(), x, share: self.share(i)? })
                })
                .collect();
            molt_vault::read(&self.dep, &self.b.republic_id, &shares, &self.file)
                .is_ok_and(|r| r.text.0 == "initial")
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_round_keeps_the_undelivered_shares_until_their_holders_have_them() {
        let mut f = undelivered();
        let sid = f.sid.clone();
        tick(&mut f.seats[2]);
        f.pump();
        assert!(f.share(2).is_some());
        // d asked for its share but the answer is still out
        tick(&mut f.seats[3]);
        f.seats[3].vault_rx.test_queue.as_mut().expect("queue").sent.clear();
        // the receipt of b counts although b holds nothing
        f.receipt("b");
        rotation::request(&mut f.seats[1], &sid).expect("join");
        f.pump();
        for i in [0, 3] {
            assert!(rotation::load(&f.seats[i], &sid).is_some(), "{} joined", SEATS[i]);
        }
        tick(&mut f.seats[3]);
        f.pump();
        assert!(f.share(3).is_some(), "delivery continues beside the round");
        assert!(f.opens_with(&[2, 3]));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_card_that_seals_after_its_end_is_delivered_from_the_kept_journals() {
        type End = fn(&mut molt_core::ProposalRecord);
        let ends: [End; 3] = [
            |p| (p.state, p.withdrawn) = (ProposalState::Rejected, true),
            |p| p.state = ProposalState::Rejected,
            |p| {
                (p.state, p.superseded) = (ProposalState::Rejected, true);
                p.superseded_kind = Some(molt_core::SupersededKind::Conflict);
            },
        ];
        for end in ends {
            let mut f = pending();
            let sid = f.sid.clone();
            tick(&mut f.seats[2]);
            f.pump();
            // d's request is answered, the answer is lost
            tick(&mut f.seats[3]);
            let ask = f.seats[3].vault_rx.test_queue.as_mut().expect("queue").sent.remove(0);
            let VaultFrame::Rotation(ask) = ask else { panic!("a request") };
            rotation::receive(&mut f.seats[0], "d", &sid, &ask.body);
            for st in &mut f.seats {
                st.vault_rx.test_queue.as_mut().expect("queue").sent.clear();
                end(st.proposals.get_mut(&2).expect("card"));
                tick(st);
            }
            for i in [0, 3] {
                assert_eq!(ends_at(&f.seats[i], &sid), Some(2), "{}", SEATS[i]);
            }
            f.adopt();
            tick(&mut f.seats[3]);
            f.pump();
            assert!(f.opens_with(&[2, 3]));
            tick(&mut f.seats[0]);
            assert_eq!(ends_at(&f.seats[0], &sid), None, "live again");
            all_final(&mut f.seats[0]);
            tick(&mut f.seats[0]);
            assert!(read(&f.seats[0], &sid).expect("journal").is_some(), "b still waits for its share");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_deposit_dated_ahead_of_the_clock_gets_no_vote() {
        let mut f = pending_at(10_000);
        for st in &mut f.seats {
            st.presence.clock_override = Some(9_699);
        }
        tick(&mut f.seats[2]);
        f.pump();
        assert!(f.share(2).is_some());
        let card = op(&f.dep);
        assert!(f.seats[2].approve_check_deposit(&card).is_err());
        f.seats[2].presence.clock_override = Some(9_700);
        f.seats[2].approve_check_deposit(&card).expect("within the clock tolerance");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_journal_without_a_card_goes_by_the_same_rule() {
        let mut f = pending();
        let sid = f.sid.clone();
        let st = &mut f.seats[0];
        st.proposals.clear();
        tick(st);
        assert_eq!(ends_at(st, &sid), Some(2));
        st.proposals.insert(2, molt_core::ProposalRecord::new(Surface::Vault, op(&f.dep), "a".into()));
        tick(st);
        assert_eq!(ends_at(st, &sid), None, "an open card needs it");
        st.proposals.clear();
        f.b.commit_applied(90, &SEATS[..2]);
        f.b.commit_applied(91, &SEATS[..2]);
        st.adopt_chain(f.b.blocks.clone());
        all_final(st);
        tick(st);
        assert_eq!(ends_at(st, &sid), Some(4), "marked at the head seen then");
        f.b.commit_applied(92, &SEATS[..2]);
        st.adopt_chain(f.b.blocks.clone());
        all_final(st);
        tick(st);
        assert!(read(st, &sid).expect("journal").is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_fresh_attempt_and_a_new_device_table_keep_the_undelivered_shares() {
        let mut f = undelivered();
        let sid = f.sid.clone();
        f.receipt("b");
        f.receipt("c");
        rotation::request(&mut f.seats[0], &sid).expect("join");
        let held = |st: &State| {
            let round = rotation::load(st, &sid).expect("round");
            assert!(matches!(round.initial, Some(Journal::InitialDealerV1 { .. })));
            round.attempt()
        };
        assert_eq!(held(&f.seats[0]), 0);
        let mut next = f.dep.clone();
        next.attempt = 1;
        rotation::retry_for_test(&mut f.seats[0], &sid, &next).expect("fresh attempt");
        assert_eq!(held(&f.seats[0]), 1);
        let round = rotation::load(&f.seats[0], &sid).expect("round");
        rotation::store(&f.seats[0], &sid, &round.on_devices("replaced")).expect("older table");
        rotation::retry_for_test(&mut f.seats[0], &sid, &next).expect("current table");
        assert_eq!(held(&f.seats[0]), 1);
        clear(&f.seats[0], &sid);
        assert!(rotation::load(&f.seats[0], &sid).is_some_and(|r| r.initial.is_none()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_share_delivered_during_a_round_does_not_stall_it() {
        let mut f = undelivered();
        let sid = f.sid.clone();
        for i in [1, 2] {
            tick(&mut f.seats[i]);
            f.pump();
        }
        rotation::request(&mut f.seats[3], &sid).expect("join without a share");
        f.seats[3].vault_rx.test_queue.as_mut().expect("queue").sent.clear();
        tick(&mut f.seats[3]);
        f.pump();
        assert!(f.share(3).is_some());
        for _ in 0..20 {
            for st in &mut f.seats {
                rotation::request(st, &sid).expect("participation");
            }
            f.pump();
        }
        for st in &f.seats {
            let round = rotation::load(st, &sid).expect("round");
            assert!(round.certificate().is_some(), "{}", st.member());
        }
        assert!(read(&f.seats[0], &sid).expect("journal").is_none(), "all delivered");
    }

    #[tokio::test]
    async fn an_ended_card_keeps_its_journal_until_the_next_block_is_final() {
        let mut b = Builder::vault();
        let mut st = genesis_seat("a", &b, b.blocks.clone());
        let _dir = crate::net::vault_payload::tests::attach_storage(&mut st, &[]);
        st.replica
            .as_mut()
            .expect("replica")
            .features
            .as_mut()
            .expect("features")
            .push(molt_core::chain::VAULT_ROTATION_FEATURE.into());
        st.vault_seed = None;
        st.cmd_vault_seal("test".into(), "text".into(), SecretText("initial".into()))
            .expect("seal without recovery seed");
        let (sid, dep) = receipts::live_deposits(&st).pop_first().expect("pending");
        assert!(dep.protected_at.is_some());
        assert!(dep.enc_share.is_empty());
        assert!(read(&st, &sid).expect("journal").is_some());
        let before = genesis_seat("a", &b, b.blocks.clone());
        assert!(before.vault_wire_check(2, &op(&dep)).is_err());
        let id = *st.proposals.keys().next().expect("proposal");
        st.register_withdraw(id, "a", 1);
        tick(&mut st);
        assert_eq!(ends_at(&st, &sid), Some(1), "the own signature stands at height 1");
        assert!(st.effects_waiting().is_empty(), "the block does not exist yet");

        b.commit_applied(90, &["a", "b"]);
        st.adopt_chain(b.blocks.clone());
        st.replica
            .as_mut()
            .expect("replica")
            .features
            .as_mut()
            .expect("features")
            .push(molt_core::chain::VAULT_ROTATION_FEATURE.into());
        // a reopen forgets the runtime, not the mark
        st.vault_rx = receipts::ReceiptRuntime::default();
        tick(&mut st);
        assert_eq!(ends_at(&st, &sid), Some(1), "applied, not final");
        let listed: Vec<_> = st.effects_waiting().into_iter().map(|e| (e.effect, e.id, e.height)).collect();
        assert_eq!(listed, vec![(molt_core::GatedEffect::VaultErase, sid.clone(), 1)]);
        assert!(matches!(
            st.handle(molt_core::Command::ReleaseEffects),
            Ok(molt_core::Reply::Released { count: 0 })
        ));
        tick(&mut st);
        assert!(read(&st, &sid).expect("journal").is_some(), "a release never erases it");
        all_final(&mut st);
        tick(&mut st);
        assert!(read(&st, &sid).expect("journal").is_none());
        assert!(st.effects_waiting().is_empty());
    }

    #[tokio::test]
    async fn protected_initial_transfer_and_lost_device_recovery() {
        let names = ["a", "b", "c", "d"];
        let mut b = Builder::new_with_features(&names, 2, &["block-v2", "vault"], true);
        b.commit_org(1, "set_features", "vault-rotation", &names[..2]);
        let ctx = crate::vault::ctx_from_founding(2, &genesis_of(&b).0).expect("vault");
        let input = molt_vault::DepositInput {
            republic_id: &b.republic_id,
            depositor: "a",
            name: "test",
            kind: "text",
            replaces: "",
            text: &SecretText("initial".into()),
            ctx: &ctx,
        };
        let (dep, file, shares) = molt_vault::build_protected(
            &input,
            1,
            b.key("a"),
            &mut super::super::deposit::os_rng().expect("rng"),
        )
        .expect("deposit");
        let sid = secret_id(&b.republic_id, &dep);
        b.commit(applied(2, op(&dep)), &names[..2]);
        let seat = |name: &str| {
            let mut st = genesis_seat(name, &b, b.blocks.clone());
            let dir = crate::net::vault_payload::tests::attach_storage(&mut st, &[(&sid, &file)]);
            st.vault_sync_held();
            st.files.vault.held.insert(sid.clone());
            st.replica
                .as_mut()
                .expect("replica")
                .features
                .as_mut()
                .expect("features")
                .push(molt_core::chain::VAULT_ROTATION_FEATURE.into());
            st.vault_rx.test_queue = Some(TestQueue {
                room: 100,
                ..Default::default()
            });
            st.vault_seed = None;
            (st, dir)
        };
        let (mut dealer, _d) = seat("a");
        let first = Zeroizing::new(*shares[0].1.as_bytes());
        prepare(&dealer, &sid, shares).expect("durable pending shares");
        assert!(!can_rotate(&dealer, &sid));
        for (i, name) in names[1..].iter().enumerate() {
            let (mut holder, _h) = seat(name);
            assert!(share(&holder, &dep, &sid).is_none());
            tick(&mut holder);
            let ask = last_message(&mut holder);
            on_initial(&mut dealer, name, &sid, &ask);
            let sent = last_message(&mut dealer);
            on_initial(&mut dealer, name, &sid, &ask);
            assert_eq!(sent, last_message(&mut dealer), "retries are stable");
            on_initial(&mut holder, "d", &sid, &sent);
            assert!(share(&holder, &dep, &sid).is_none());
            if i == 0 {
                // A restart after a successful durable stage does not need
                // another private transmission or the dealer online.
                let key = id(&sid).expect("digest");
                holder
                    .active
                    .as_ref()
                    .expect("workspace")
                    .handle
                    .stage_vault_epoch_blocking(key, None, key, first.clone())
                    .expect("durable stage");
                tick(&mut holder);
                receipts::on_payload_held(&mut holder);
            } else {
                on_initial(&mut holder, "a", &sid, &sent);
            }
            assert!(share(&holder, &dep, &sid).is_some());
            assert!(read(&holder, &sid).expect("read holder").is_none());
            assert!(holder.vault_rx.status.receipts[&sid][*name].verified);
            dealer
                .cmd_net_vault_receipt(&name.to_string(), sid.clone(), "verified".into(), 1)
                .expect("receipt");
            assert_eq!(can_rotate(&dealer, &sid), i >= 1);
        }
        assert!(read(&dealer, &sid).expect("read dealer").is_none());
        let (mut restored, _r) = seat("b");
        tick(&mut restored);
        assert!(
            !can_rotate(&restored, &sid),
            "a pending delivery cannot be discarded prematurely"
        );
        b.commit_restored("b", &"88".repeat(32), &["a", "d"]);
        restored.adopt_chain(b.blocks.clone());
        tick(&mut restored);
        assert!(share(&restored, &dep, &sid).is_none());
        assert!(!restored.vault_rx.status.receipts.contains_key(&sid));
        restored
            .vault_rx
            .status
            .receipts
            .entry(sid.clone())
            .or_default()
            .insert(
                "b".into(),
                molt_core::vault::VaultReceipt {
                    verified: true,
                    rev: 1,
                },
            );
        receipts::tick(&mut restored, 1);
        assert!(
            restored
                .vault_rx
                .test_queue
                .as_ref()
                .expect("queue")
                .sent
                .iter()
                .all(|f| !matches!(f, VaultFrame::Receipt(_))),
            "no stale verified receipt is re-sent"
        );
        assert_eq!(
            restored.vault_view().deposits[0].verified,
            0,
            "no local custody after restore"
        );
        assert!(
            can_rotate(&restored, &sid),
            "a restored holder may join as recipient without an old key"
        );
    }
}
