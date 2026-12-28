// SPDX-License-Identifier: GPL-3.0-or-later

//! Gap 17: a coordinator's re-key loses the epoch to another one's, at
//! every point between its merge and the Welcome leaving.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use molt_core::PendingRekeyWelcome;
use molt_net::mls::{MlsIncoming, MlsMember};

use super::membership::PendingRecovery;
use super::test_support::{genesis_seat, Builder};

/// A nobody-listens relay: every publish fails, nothing leaves the host.
const RELAY: &str = "ws://127.0.0.1:9";
const SEALED: [&str; 2] = ["petra", "walter"];

struct Coord {
    st: crate::State,
    mls: Arc<Mutex<MlsMember>>,
    dir: std::path::PathBuf,
    _tmp: tempfile::TempDir,
}

/// Petra and walter coordinate, kate survives, the `lost` seats have their
/// `Restored` blocks sealed at every node and wait for a re-key.
struct Play {
    b: Builder,
    petra: Coord,
    walter: Coord,
    kate: MlsMember,
    /// Each lost seat's new device.
    devices: BTreeMap<String, MlsMember>,
}

fn anchor_of(b: &Builder, seat: &str) -> (u64, molt_core::ChainChange, String) {
    b.blocks
        .iter()
        .find_map(|x| match &x.change {
            molt_core::ChainChange::Membership { member, nostr_pk: Some(pk), .. } if member == seat => {
                Some((x.height, x.change.clone(), pk.clone()))
            }
            _ => None,
        })
        .expect("the seat's restore")
}

fn coord(b: &Builder, name: &str, roster: &[&str], mls: MlsMember) -> Coord {
    let mut st = genesis_seat(name, b, b.blocks.clone());
    let (mut stored, tmp, dir) = crate::tests::support::stored_chain_signer(b, name, roster);
    st.active = stored.active.take();
    st.next_seq = stored.next_seq;
    st.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec![RELAY.to_string()],
        rotation_seed: [0u8; 32],
    });
    st.presence.clock_override = Some(10_000);
    st.chain.head_moved_at = 0;
    st.transport_kind = Some(molt_core::TransportKind::Nostr);
    st.session.settings.relays = vec![molt_core::relay::RelayEntry { url: RELAY.to_string(), confirmed: true }];
    st.clearnet_session = true;
    let mls = Arc::new(Mutex::new(mls));
    st.group_mls_parked = Some(mls.clone());
    st.rebuild_group_net_for_test();
    assert!(st.group_net.is_some(), "a running group");
    Coord { st, mls, dir, _tmp: tmp }
}

fn play(by_petra: &[&str], by_walter: &[&str]) -> Play {
    let lost: Vec<&str> = by_petra.iter().chain(by_walter).copied().collect();
    let mut roster = vec!["petra", "walter", "kate"];
    roster.extend(&lost);
    let mut b = Builder::new(&roster, 2);
    for (i, seat) in lost.iter().enumerate() {
        b.commit_restored(seat, &format!("{:02x}", 0xa0 + i).repeat(32), &SEALED);
    }
    let member = |n: &str| MlsMember::new(b.key(n), n).expect("member");
    let mut petra = member("petra");
    petra.create_group().expect("group");
    let (mut walter, mut kate) = (member("walter"), member("kate"));
    let mut kps = vec![walter.key_package().expect("kp"), kate.key_package().expect("kp")];
    kps.extend(lost.iter().map(|n| member(n).key_package().expect("kp")));
    let welcome = petra.add_members(&kps).expect("add").expect("welcome");
    walter.join_from_welcome(&welcome).expect("walter joins");
    kate.join_from_welcome(&welcome).expect("kate joins");
    let mut devices: BTreeMap<String, MlsMember> = lost.iter().map(|n| (n.to_string(), member(n))).collect();
    let mut petra = coord(&b, "petra", &roster, petra);
    let mut walter = coord(&b, "walter", &roster, walter);
    for (seats, c) in [(by_petra, &mut petra), (by_walter, &mut walter)] {
        for seat in seats {
            let (height, card, _) = anchor_of(&b, seat);
            let kp = devices.get_mut(*seat).expect("device").key_package().expect("kp");
            c.st.recovery.pending.insert(
                seat.to_string(),
                PendingRecovery {
                    key_package: hex::encode(kp),
                    reply: String::new(),
                    card,
                    ticket: "11".repeat(16),
                    sealed: Some(height),
                    held_since: None,
                    started: 0,
                },
            );
        }
    }
    Play { b, petra, walter, kate, devices }
}

fn digest(commit: &[u8]) -> [u8; 32] {
    molt_net::commit_digest(commit)
}

impl Coord {
    fn owed(&self, seat: &str) -> Option<PendingRekeyWelcome> {
        self.st.recovery.rekey_welcomes.iter().find(|w| w.member == seat).cloned()
    }

    fn on_disk(&self) -> molt_core::TransportState {
        let handle = &self.st.active.as_ref().expect("stored").handle;
        assert!(handle.flush_blocking() && !handle.failed(), "the writer stands");
        molt_storage::peek_transport_state(&self.dir).unwrap_or_default()
    }

    /// What the delivery task does after the hold: the Welcome, if it may leave.
    fn release(&mut self, seat: &str) -> Option<Vec<u8>> {
        let w = self.owed(seat)?;
        self.st.cmd_net_welcome_release(seat, &digest(&w.commit)).ok().map(|_| w.welcome)
    }

    fn epoch(&self) -> u64 {
        self.mls.lock().expect("mls").epoch()
    }

    fn exporter(&self) -> [u8; 32] {
        self.mls.lock().expect("mls").exporter_secret().expect("exporter")
    }

    /// `secs` later.
    fn later(&mut self, secs: u64) {
        let now = self.st.presence_now();
        self.st.presence.clock_override = Some(now + secs);
    }

    /// A restore here still waits for its re-key or its Welcome.
    fn busy(&self) -> bool {
        !self.st.recovery.pending.is_empty() || !self.st.recovery.rekey_welcomes.is_empty()
    }

    /// The take-over marker says the re-key is lost: the same link heals it.
    fn says_lost(&self, seat: &str) -> bool {
        self.st.recovery.relinkable.get(seat).is_some_and(|r| r.welcome.is_none())
    }

    /// The process stops with `runs` in the engine snapshot and `disk` as
    /// the transport state, and starts again, level with walter.
    fn reopened(&mut self, runs: &[molt_core::DumpedSealedRun], disk: molt_core::TransportState) {
        let st = &mut self.st;
        st.recovery.pending.clear();
        st.recovery.relinkable.clear();
        st.recovery.relink_spent.clear();
        st.recovery.held_rekeys.clear();
        st.recovery.rekeyed.clear();
        st.recovery.rekeys_lost.clear();
        st.recovery.rekey_deliveries.clear();
        st.recovery.rekey_welcomes.clear();
        st.recovery.rekey_seam = None;
        st.session.notice.clear();
        st.group_net = None;
        self.mls = Arc::new(Mutex::new(MlsMember::restore(&disk.mls.expect("a ratchet on disk")).expect("restores")));
        st.group_mls_parked = Some(self.mls.clone());
        let roster = st.roster();
        st.load_sealed_runs(runs, &roster);
        st.load_owed_welcomes(disk.rekey_welcomes);
        st.rebuild_group_net_for_test();
        self.level();
    }

    /// Every survivor reports this seat's head, then a beat.
    fn level(&mut self) {
        let st = &mut self.st;
        let head = st.chain.head.as_ref().map_or(0, |h| h.height);
        let id = st.chain.blocks.iter().find(|b| b.height == head).map(|b| st.block_id_of(b)).expect("the head");
        let me = st.member();
        for who in st.roster().into_iter().filter(|m| *m != me) {
            let seq = st.chain.peer_claim_seq.get(&who).map_or(1, |s| s + 1);
            st.note_peer_claim(&who, head, Some(seq), crate::chain::PeerClaim::Head);
            st.chain.peer_on_branch.insert(who, (seq, head, id.clone(), st.presence_now()));
        }
        st.chain_heal_tick();
    }
}

/// A re-key of `seat` made on `from`, whose digest is lower than `than`'s
/// (`true`) or higher; with its author's state past it.
fn contender(from: &[u8], seat: &str, kp: &[u8], than: &[u8], lower: bool) -> (Vec<u8>, Vec<u8>) {
    loop {
        let mut w = MlsMember::restore(from).expect("walter's state");
        let (commit, _) = w.restore_member(seat, kp).expect("re-key");
        if (digest(&commit) < digest(than)) == lower {
            return (commit, w.snapshot().expect("snapshot"));
        }
    }
}

type Seen = Arc<Mutex<Vec<(Vec<u8>, Vec<u8>)>>>;

/// Arm petra's seam: at `point` of her next re-key, walter's of eve merges
/// in her group. Returns that commit once it ran.
fn arm(p: &mut Play, point: u8, wins: bool) -> Seen {
    let from = p.walter.mls.lock().expect("mls").snapshot().expect("snapshot");
    let kp = p.devices.get_mut("eve").expect("eve").key_package().expect("kp");
    let (mls, seen) = (p.petra.mls.clone(), Seen::default());
    let out = seen.clone();
    p.petra.st.recovery.rekey_seam = Some(Box::new(move |at, ours| {
        if at != point || !out.lock().expect("seen").is_empty() {
            return;
        }
        let foreign = contender(&from, "eve", &kp, ours, wins);
        let got = mls.lock().expect("mls").decrypt(&foreign.0).expect("the foreign commit");
        assert_eq!(matches!(got, MlsIncoming::CommitRewound { .. }), wins, "{got:?}");
        out.lock().expect("seen").push(foreign);
    }));
    seen
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime")
}

/// **The rule:** wherever before the Welcome leaves the re-key loses, no
/// Welcome of it leaves, the kept request is re-keyed on the winner's
/// epoch and its device joins the group everybody is in.
#[test]
fn a_rekey_lost_before_its_welcome_left_runs_again_by_itself() {
    let rt = runtime();
    let _guard = rt.enter();
    for point in 1..=4 {
        let mut p = play(&["dora"], &["eve"]);
        let seen = arm(&mut p, point, true);
        p.petra.st.resume_sealed_restores();
        if point == 4 {
            // in the hold: the commit is out, the Welcome is not
            let ours = p.petra.owed("dora").expect("owed").commit;
            p.petra.st.recovery.rekey_seam.as_mut().expect("seam")(4, &ours);
        }
        let first = p.petra.owed("dora");
        assert!(p.petra.release("dora").is_none(), "point {point}: a dead Welcome left");
        assert!(
            first.is_none() || p.petra.on_disk().rekey_welcomes.iter().all(|w| Some(w) != first.as_ref()),
            "point {point}: a dead Welcome is owed on disk"
        );
        p.petra.st.resume_sealed_restores();
        assert!(p.petra.owed("dora").is_none(), "point {point}: into the winner's own hold");
        p.petra.later(10);
        p.petra.st.resume_sealed_restores();
        let again = p.petra.owed("dora").expect("re-keyed again");
        let welcome = p.petra.release("dora").expect("the second Welcome leaves");
        let winner = seen.lock().expect("seen")[0].0.clone();
        for commit in [&winner, &again.commit] {
            assert!(matches!(p.kate.decrypt(commit), Ok(MlsIncoming::Commit { .. })), "point {point}");
        }
        let dora = p.devices.get_mut("dora").expect("dora");
        dora.join_from_welcome(&welcome).expect("dora joins with the same key package");
        assert_eq!(dora.exporter_secret().expect("dora"), p.kate.exporter_secret().expect("kate"), "point {point}");
        assert_eq!(p.petra.exporter(), p.kate.exporter_secret().expect("kate"), "point {point}");
        assert!(!p.petra.st.session.notice.starts_with("restore-rekey-lost:"), "nothing for a person to do");
        // the lost commit left no gap in the log
        p.petra.on_disk();
    }
}

/// A foreign commit that loses changes nothing: the first Welcome leaves.
#[test]
fn a_rekey_that_wins_sends_its_first_welcome() {
    let rt = runtime();
    let _guard = rt.enter();
    for point in 1..=3 {
        let mut p = play(&["dora"], &["eve"]);
        let _seen = arm(&mut p, point, false);
        p.petra.st.resume_sealed_restores();
        let first = p.petra.owed("dora").expect("owed");
        assert_eq!(p.petra.release("dora"), Some(first.welcome), "point {point}");
        p.petra.st.resume_sealed_restores();
        assert_eq!(p.petra.epoch(), 2, "one re-key");
    }
}

/// One contest at a time: the next seat waits until the first Welcome left,
/// or a competitor of the first commit could no longer win here.
#[test]
fn a_second_rekey_waits_for_the_first_ones_hold() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut p = play(&["dora", "eve"], &[]);
    p.petra.st.resume_sealed_restores();
    p.petra.st.resume_sealed_restores();
    assert_eq!(p.petra.epoch(), 2, "one re-key in its hold");
    let first = p.petra.st.recovery.rekey_welcomes[0].member.clone();
    p.petra.release(&first).expect("leaves");
    p.petra.later(10);
    p.petra.st.resume_sealed_restores();
    assert_eq!(p.petra.epoch(), 3, "then the other seat's");
}

/// The Welcome left: the loss is said, never healed by itself (the device
/// may have used its key package), and the same link takes over.
#[test]
fn a_rekey_lost_after_its_welcome_left_is_said() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut p = play(&["dora"], &["eve"]);
    let _seen = arm(&mut p, 4, true);
    p.petra.st.resume_sealed_restores();
    let ours = p.petra.release("dora").map(|_| p.petra.owed("dora").expect("owed").commit).expect("left");
    p.petra.st.recovery.rekey_seam.as_mut().expect("seam")(4, &ours);
    let mls = p.petra.mls.clone();
    p.petra.st.drain_rekeys(&mls);
    p.petra.st.resume_sealed_restores();
    assert!(p.petra.says_lost("dora"));
    assert_eq!(p.petra.st.session.notice, "restore-rekey-lost:dora");
    assert!(p.petra.owed("dora").is_none() && p.petra.on_disk().rekey_welcomes.is_empty());
    let (_, _, anchor) = anchor_of(&p.b, "dora");
    assert!(p.petra.st.relink_target("dora", &"11".repeat(16), &anchor).is_some(), "the same link takes over");
}

/// A run whose re-key loses again and again ends in the notice, and its
/// count survives a restart.
#[test]
fn a_rekey_that_keeps_losing_ends_in_the_notice() {
    let rt = runtime();
    let _guard = rt.enter();
    let seats = ["eve", "finn", "gus", "hal", "ida"];
    let mut p = play(&["dora"], &seats);
    let mut rounds = 0;
    let mut from = p.walter.mls.lock().expect("mls").snapshot().expect("snapshot");
    for (i, seat) in seats.iter().enumerate() {
        p.petra.later(10);
        p.petra.st.resume_sealed_restores();
        let Some(ours) = p.petra.owed("dora") else { break };
        rounds += 1;
        let kp = p.devices.get_mut(*seat).expect("device").key_package().expect("kp");
        let (commit, next) = contender(&from, seat, &kp, &ours.commit, true);
        from = next;
        p.petra.mls.lock().expect("mls").decrypt(&commit).expect("petra");
        assert!(p.petra.release("dora").is_none());
        if i == 1 {
            let (runs, disk) = (p.petra.st.dump().sealed_runs, p.petra.on_disk());
            let live = p.petra.mls.lock().expect("mls").snapshot().expect("snapshot");
            p.petra.reopened(&runs, molt_core::TransportState { mls: Some(live), ..disk });
        }
    }
    assert_eq!(rounds, 4, "the first re-key and three more");
    assert!(p.petra.says_lost("dora"));
    assert_eq!(p.petra.st.session.notice, "restore-rekey-lost:dora");
}

/// A process stop after the merge, after the record, in the hold and after
/// the release: the Welcome of the commit that stands leaves, no other,
/// and the group is re-keyed once.
#[test]
fn a_stop_at_every_point_sends_one_standing_welcome() {
    let rt = runtime();
    let _guard = rt.enter();
    for stop in ["merged", "recorded", "held", "released"] {
        let mut p = play(&["dora"], &["eve"]);
        let before = p.petra.mls.lock().expect("mls").snapshot().expect("snapshot");
        let kept = p.petra.st.dump().sealed_runs;
        p.petra.st.resume_sealed_restores();
        let runs = p.petra.st.dump().sealed_runs;
        let left = (stop == "released").then(|| p.petra.release("dora").expect("may leave"));
        let disk = p.petra.on_disk();
        let (runs, disk) = match stop {
            "merged" => (kept, molt_core::TransportState { mls: Some(before), ..Default::default() }),
            "recorded" => (kept, disk),
            "held" => (runs, disk),
            _ => (p.petra.st.dump().sealed_runs, disk),
        };
        p.petra.reopened(&runs, disk);
        let owed = p.petra.owed("dora").unwrap_or_else(|| panic!("{stop}: owed after the restart"));
        assert_eq!(p.petra.epoch(), 2, "{stop}: one re-key");
        let welcome = p.petra.release("dora").unwrap_or_else(|| panic!("{stop}: nothing leaves"));
        assert!(left.is_none_or(|l| l == welcome), "{stop}: another Welcome");
        assert!(matches!(p.kate.decrypt(&owed.commit), Ok(MlsIncoming::Commit { .. })));
        let dora = p.devices.get_mut("dora").expect("dora");
        dora.join_from_welcome(&welcome).expect("dora joins");
        assert_eq!(dora.exporter_secret().expect("dora"), p.kate.exporter_secret().expect("kate"), "{stop}");
    }
}

/// The winner arrives after the restart: held, the re-key runs again;
/// left, the loss is said.
#[test]
fn a_loss_after_the_restart_is_healed_or_said() {
    let rt = runtime();
    let _guard = rt.enter();
    for left in [false, true] {
        let mut p = play(&["dora"], &["eve"]);
        p.petra.st.resume_sealed_restores();
        if left {
            p.petra.release("dora").expect("may leave");
        }
        let (runs, disk) = (p.petra.st.dump().sealed_runs, p.petra.on_disk());
        let ours = p.petra.owed("dora").expect("owed").commit;
        p.petra.reopened(&runs, disk);
        let from = p.walter.mls.lock().expect("mls").snapshot().expect("snapshot");
        let kp = p.devices.get_mut("eve").expect("eve").key_package().expect("kp");
        let (commit, _) = contender(&from, "eve", &kp, &ours, true);
        p.petra.mls.lock().expect("mls").decrypt(&commit).expect("the winner");
        assert!(p.petra.release("dora").is_none(), "left={left}");
        p.petra.later(10);
        p.petra.level();
        assert_eq!(p.petra.says_lost("dora"), left);
        assert_eq!(p.petra.owed("dora").is_some(), !left, "re-keyed again only when nothing had left");
    }
}

/// An owed Welcome of a rolled-back commit found on disk ends at the
/// start, whichever build wrote it: nothing leaves, and the loss is said.
#[test]
fn a_dead_owed_welcome_on_disk_never_leaves() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut p = play(&["dora"], &["eve"]);
    p.petra.st.resume_sealed_restores();
    let mut dead = p.petra.owed("dora").expect("owed");
    dead.held = false;
    let mut runs = p.petra.st.dump().sealed_runs;
    for r in &mut runs {
        r.key_package.clear();
        r.welcome = Some(dead.clone());
    }
    let from = p.walter.mls.lock().expect("mls").snapshot().expect("snapshot");
    let kp = p.devices.get_mut("eve").expect("eve").key_package().expect("kp");
    let (commit, _) = contender(&from, "eve", &kp, &dead.commit, true);
    let live = {
        let mut mls = p.petra.mls.lock().expect("mls");
        mls.decrypt(&commit).expect("the winner");
        mls.snapshot().expect("snapshot")
    };
    let disk = molt_core::TransportState { mls: Some(live), rekey_welcomes: vec![dead], ..Default::default() };
    p.petra.reopened(&runs, disk);
    assert!(p.petra.release("dora").is_none(), "a dead Welcome left");
    assert!(p.petra.st.recovery.rekey_deliveries.is_empty(), "nothing is on its way");
    assert!(p.petra.on_disk().rekey_welcomes.is_empty(), "gone from the disk");
    assert_eq!(p.petra.st.session.notice, "restore-rekey-lost:dora");
}

/// xorshift: a play is its seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(n).expect("small")).expect("small")
    }
}

/// `mls` meets every commit in `wire` it can take now; the rest waits.
fn meet(mls: &mut MlsMember, wire: &mut Vec<Vec<u8>>) {
    loop {
        let before = wire.len();
        wire.retain(|c| mls.decrypt(c).is_err());
        if wire.len() == before {
            return;
        }
    }
}

/// **Two coordinators take the epoch from each other** until every restore
/// is done: over many seeds the play ends, everybody is in one group, and
/// each device joined it or its coordinator says so. `late`: a Welcome may
/// leave while the other's commit is still on its way.
fn a_play(seed: u64, late: bool) -> (usize, usize) {
    // the contest slot is one level deep: a Welcome that left too early ends
    // its coordinator's hold, so a `late` play has one restore each
    let seats: [&[&str]; 2] = if late { [&["dora"], &["finn"]] } else { [&["dora", "eve"], &["finn", "gus"]] };
    let mut p = play(seats[0], seats[1]);
    let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut wires: [Vec<Vec<u8>>; 3] = Default::default();
    let mut sent = std::collections::BTreeSet::new();
    let mut left: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let (mut rekeys, mut said) = (0, 0);
    let mut steps = 0;
    while [&p.petra, &p.walter].iter().any(|c| c.busy()) || !wires[0].is_empty() || !wires[1].is_empty() {
        steps += 1;
        assert!(steps < 20_000, "seed {seed}: no end");
        let i = dice.below(2);
        let act = dice.below(3);
        let c = if i == 0 { &mut p.petra } else { &mut p.walter };
        c.later(u64::try_from(dice.below(6)).expect("small"));
        match act {
            0 => {
                c.st.resume_sealed_restores();
                for w in c.st.recovery.rekey_welcomes.clone() {
                    if sent.insert(digest(&w.commit)) {
                        rekeys += 1;
                        wires[1 - i].push(w.commit.clone());
                        wires[2].push(w.commit);
                    }
                }
            }
            1 => {
                meet(&mut c.mls.lock().expect("mls"), &mut wires[i]);
                let mls = c.mls.clone();
                c.st.drain_rekeys(&mls);
            }
            _ => {
                let seat = seats[i][dice.below(seats[i].len())];
                // the hold outlasts the way of a commit, unless `late`
                if late || (wires[0].is_empty() && wires[1].is_empty()) {
                    if let Some(w) = c.release(seat) {
                        let commit = c.owed(seat).expect("owed").commit;
                        c.st.cmd_net_welcome_delivered(seat, &digest(&commit)).expect("ack");
                        left.insert(seat.to_string(), w);
                    }
                }
            }
        }
    }
    let mut all = std::mem::take(&mut wires[2]);
    let mut commits = all.clone();
    meet(&mut p.kate, &mut all);
    for (i, c) in [&mut p.petra, &mut p.walter].into_iter().enumerate() {
        meet(&mut c.mls.lock().expect("mls"), &mut wires[i]);
        let mls = c.mls.clone();
        c.st.drain_rekeys(&mls);
    }
    let group = p.kate.exporter_secret().expect("kate");
    assert_eq!((p.petra.exporter(), p.walter.exporter()), (group, group), "seed {seed}: two groups");
    for (i, c) in [&p.petra, &p.walter].into_iter().enumerate() {
        for seat in seats[i].iter().copied() {
            let device = p.devices.get_mut(seat).expect("device");
            let joined = left.get(seat).is_some_and(|w| {
                device.join_from_welcome(w).expect("joins");
                meet(device, &mut commits.clone());
                device.exporter_secret().expect("device") == group
            });
            assert!(joined != c.says_lost(seat), "seed {seed}: {seat} joined={joined} said={}", c.says_lost(seat));
            said += usize::from(!joined);
        }
    }
    commits.clear();
    (rekeys, said)
}

#[test]
fn two_coordinators_taking_each_others_epoch_come_to_an_end() {
    let rt = runtime();
    let _guard = rt.enter();
    let plays: u64 = std::env::var("MOLT_REKEY_PLAYS").ok().and_then(|n| n.parse().ok()).unwrap_or(12);
    // which commit wins is chance: more plays until the case was there
    let enough = |seed: u64, met: bool| seed > plays && (met || seed > plays + 300);
    let (mut again, mut said) = (0, 0);
    let mut seed = 1;
    while !enough(seed, again > 0) {
        let (rekeys, lost) = a_play(seed, false);
        assert!(rekeys <= 4 * 4, "seed {seed}: {rekeys} re-keys for four restores");
        again += rekeys - 4;
        said += lost;
        seed += 1;
    }
    assert!(again > 0, "the plays never crossed: {again}");
    assert_eq!(said, 0, "a hold that outlasts the way leaves nobody behind");
    let (mut seed, mut said) = (1, 0);
    while !enough(seed, said > 0) {
        said += a_play(1_000 + seed, true).1;
        seed += 1;
    }
    assert!(said > 0, "no Welcome ever left too early");
}

/// A device that merged another seat's re-key before it caught up its own
/// restore keeps that evidence for the block still to come; one that
/// belongs to a restore below its own passes to no later one.
#[test]
fn a_rekey_merged_before_the_own_restore_is_caught_up_counts() {
    let rt = runtime();
    let _guard = rt.enter();
    for below in [false, true] {
        let mut b = Builder::new(&["petra", "walter", "dora", "eve"], 2);
        let (eve, dora) = ("ee".repeat(32), "dd".repeat(32));
        if below {
            b.commit_restored("eve", &eve, &SEALED);
        }
        b.commit_restored("dora", &dora, &SEALED);
        let mut device = genesis_seat("dora", &b, b.blocks.clone());
        device.recovery.unfinished.clear();
        device.recovery.owed.clear();
        device.note_rekey_merged("eve");
        device.note_restored_block("dora", Some(dora));
        let next = if below { "ef".repeat(32) } else { eve };
        device.note_restored_block("eve", Some(next));
        assert_eq!(device.recovery.unfinished.contains("eve"), below, "below={below}");
    }
}

/// The Welcome leaves only once the disk says so: the marker and the owed
/// record, whichever cannot be written. A loss until then is healed, and the
/// next beat releases once the disk writes again.
#[test]
fn a_release_the_disk_did_not_take_is_refused() {
    let rt = runtime();
    let _guard = rt.enter();
    for broken in ["snapshot", "owed"] {
        let mut p = play(&["dora"], &["eve"]);
        p.petra.st.resume_sealed_restores();
        assert!(p.petra.owed("dora").expect("owed").held);
        p.petra.on_disk();
        let (block, aside) = match broken {
            "snapshot" => (p.petra.dir.join("snapshots"), Some(p.petra.dir.join("aside"))),
            _ => (p.petra.dir.join("tmp").join("transport.state"), None),
        };
        match &aside {
            Some(to) => {
                std::fs::create_dir_all(&block).expect("there");
                std::fs::rename(&block, to).expect("aside");
                std::fs::write(&block, b"").expect("in its way");
            }
            None => std::fs::create_dir_all(&block).expect("in its way"),
        }
        assert!(p.petra.release("dora").is_none(), "{broken}: it left unwritten");
        assert!(p.petra.owed("dora").expect("owed").held, "{broken}");
        assert!(!p.petra.st.recovery.relinkable["dora"].key_package.is_empty(), "{broken}: a loss is still healed");
        match &aside {
            Some(from) => {
                std::fs::remove_file(&block).expect("away");
                std::fs::rename(from, &block).expect("back");
            }
            None => std::fs::remove_dir(&block).expect("away"),
        }
        assert!(p.petra.release("dora").is_some(), "{broken}: the disk writes again");
        let owed = molt_storage::peek_transport_state(&p.petra.dir).expect("written").rekey_welcomes;
        assert!(owed.iter().all(|w| !w.held), "{broken}");
    }
}
