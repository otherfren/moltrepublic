// SPDX-License-Identifier: GPL-3.0-or-later
//! First protected distribution. Each holder announces a fresh per-deposit
//! key over authenticated MLS. Before sending, the dealer replaces the raw
//! share in its device journal with a retryable ciphertext for that key.
//! Only the signed commitments and payload reference enter the chain.

use super::{grant::seat_x, receipts, rotation};
use crate::State;
use molt_core::vault::{VaultDeposit, VaultOp};
use molt_core::{ChainChange, ProposalState, Surface};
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
    },
    InitialHolderV1 {
        devices: String,
        seed: [u8; 32],
    },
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
    if dep.protected_at.is_none() || molt_core::vault::secret_id(&st.republic_id(), dep) != sid {
        return None;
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
        .active_vault_epoch_blocking(key, epoch)
        .ok()?;
    let share = Share::from_bytes(*raw);
    verified(st, dep, &share)?;
    Some(share)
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
    // Drop outstanding delivery material on an explicit abort. A conflict
    // can still be revived by a reorg, so wait for the covering cut there.
    for p in st.proposals.values().filter(|p| {
        p.surface == Surface::Vault
            && (p.withdrawn || (p.state == ProposalState::Rejected && !p.superseded))
    }) {
        if let Ok(VaultOp::Deposit(dep)) = serde_json::from_value(p.payload.clone()) {
            if dep.protected_at.is_some() {
                let sid = molt_core::vault::secret_id(&st.republic_id(), &dep);
                if !live.contains_key(&sid) {
                    clear(st, &sid);
                }
            }
        }
    }
    for (sid, dep) in live {
        drive(st, &sid, &dep);
        observe(st, &sid, &dep);
    }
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
mod integration {
    use super::*;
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

    const SEATS: [&str; 4] = ["a", "b", "c", "d"];

    struct Fixture {
        b: Builder,
        dep: VaultDeposit,
        file: Vec<u8>,
        sid: String,
        seats: Vec<State>,
        _dirs: Vec<tempfile::TempDir>,
    }

    /// Four seats, m = 2, one adopted deposit by `a` with nothing delivered.
    fn undelivered() -> Fixture {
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
            1,
            b.key("a"),
            &mut super::super::deposit::os_rng().expect("rng"),
        )
        .expect("deposit");
        let sid = secret_id(&b.republic_id, &dep);
        b.commit(applied(2, op(&dep)), &SEATS[..2]);
        let (mut seats, mut dirs) = (Vec::new(), Vec::new());
        for name in SEATS {
            let mut st = genesis_seat(name, &b, b.blocks.clone());
            dirs.push(crate::net::vault_payload::tests::attach_storage(&mut st, &[(&sid, &file)]));
            st.vault_sync_held();
            st.files.vault.held.insert(sid.clone());
            st.vault_rx.test_queue = Some(TestQueue { room: 10_000, ..Default::default() });
            seats.push(st);
        }
        prepare(&seats[0], &sid, shares).expect("durable pending shares");
        Fixture { b, dep, file, sid, seats, _dirs: dirs }
    }

    impl Fixture {
        /// Deliver what the seats queued to every other seat, until quiet.
        fn pump(&mut self) {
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
        fn receipt(&mut self, by: &str) {
            for st in self.seats.iter_mut().filter(|st| st.member() != by) {
                st.vault_rx
                    .status
                    .receipts
                    .entry(self.sid.clone())
                    .or_default()
                    .insert(by.into(), VaultReceipt { verified: true, rev: 1 });
            }
        }

        fn share(&self, i: usize) -> Option<Share> {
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
    async fn protected_deposit_does_not_depend_on_the_seed_and_aborting_drops_pending_material() {
        let b = Builder::vault();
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
        let card = st.proposals.values_mut().next().expect("proposal");
        card.withdrawn = true;
        tick(&mut st);
        assert!(read(&st, &sid).expect("journal").is_none());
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
