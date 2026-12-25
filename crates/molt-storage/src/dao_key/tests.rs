use std::collections::BTreeMap;
use std::path::Path;

use molt_core::{EventEnvelope, WorkspaceEvent};
use molt_daokey::dkg::{Dealing, Refused, Round1, Run, Stage, Unstored};
use molt_daokey::rand_core::{CryptoRng, Error, RngCore};
use molt_daokey::KeyShare;

use super::*;
use crate::export::{export_dir, read_export, ExportKey, ExportSecret};
use crate::sealing::{seal_at_rest, unseal_at_rest};
use crate::{create_workspace, open_workspace, seed_entropy, trash_workspace};

const R: [Digest; 4] = [[1; 32], [2; 32], [3; 32], [4; 32]];

struct Ws {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    phrase: String,
    ws: OpenedWorkspace,
}

fn make() -> Ws {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("node").join("workspaces");
    let phrase = crate::generate_seed_phrase().expect("gen");
    let founded = EventEnvelope {
        prev_seq: 0,
        seq: 1,
        ts: 42,
        by: "a".to_string(),
        body: WorkspaceEvent::Founded {
            name: "Club".to_string(),
            rule_m: 2,
            rule_n: 3,
            member: "a".to_string(),
            roster: vec!["a".to_string(), "b".to_string()],
            identities: Vec::new(),
            attestations: Vec::new(),
            republic_id: String::new(),
            agenda: String::new(),
            relays: Vec::new(),
            features: None,
        },
    };
    let ws = create_workspace(&root, &seed_entropy(&phrase).expect("entropy"), &founded).expect("create");
    Ws { _tmp: tmp, root, phrase, ws }
}

fn file(ws: &OpenedWorkspace) -> PathBuf {
    ws.dao_dir().expect("dir").join(FILE)
}

fn mark(ws: &OpenedWorkspace) -> PathBuf {
    ws.dir().join(MARK_FILE)
}

fn keys(ws: &OpenedWorkspace) -> DaoKeys {
    ws.load_dao_keys().expect("load")
}

const T: Digest = [77; 32];

/// The run's steps in order, each over the one held.
trait Steps {
    fn at(&self, run: Digest) -> Option<DaoSlot>;
    /// Another step of the stage the run is at.
    fn step(&self, run: Digest, generation: u32, bytes: &[u8]) -> Result<(), StorageError>;
    /// On to the last stage.
    fn hold(&self, run: Digest) -> Result<(), StorageError>;
    fn finish(&self, run: Digest, share: &[u8]) -> Result<(), StorageError>;
}

impl Steps for OpenedWorkspace {
    fn at(&self, run: Digest) -> Option<DaoSlot> {
        self.load_dao().expect("load").journal.slots.into_iter().find(|s| s.run == run)
    }

    fn step(&self, run: Digest, generation: u32, bytes: &[u8]) -> Result<(), StorageError> {
        let old = self.at(run);
        let stage = old.as_ref().map_or(DaoStage::Dealing, |s| s.stage);
        self.put_dao_step(run, generation, old.map(|s| dao_step_digest(&s.bytes)), stage, bytes)
    }

    fn hold(&self, run: Digest) -> Result<(), StorageError> {
        while let Some(s) = self.at(run) {
            let next = match s.stage {
                DaoStage::Dealing => DaoStage::Fixed(T),
                DaoStage::Fixed(t) => DaoStage::Held(t),
                DaoStage::Held(_) => break,
            };
            self.put_dao_step(run, s.generation, Some(dao_step_digest(&s.bytes)), next, &s.bytes)?;
        }
        Ok(())
    }

    fn finish(&self, run: Digest, share: &[u8]) -> Result<(), StorageError> {
        self.hold(run)?;
        self.finish_dao_key(run, self.at(run).map(|s| dao_step_digest(&s.bytes)), share)
    }
}

/// Runs held, whether final, and their bytes; nothing is wrong.
fn held(ws: &OpenedWorkspace) -> Vec<(Digest, bool, Vec<u8>)> {
    let k = keys(ws);
    assert_eq!((k.loss, k.confirmed), (None, true));
    k.slots.iter().map(|s| (s.run, s.is_final, s.bytes.to_vec())).collect()
}

fn slot(n: usize, is_final: bool, bytes: &[u8]) -> (Digest, bool, Vec<u8>) {
    (R[n], is_final, bytes.to_vec())
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("mkdir");
    for e in fs::read_dir(from).expect("dir").flatten() {
        if e.path().is_dir() {
            copy_tree(&e.path(), &to.join(e.file_name()));
        } else {
            fs::copy(e.path(), to.join(e.file_name())).expect("copy");
        }
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).expect("dir").flatten() {
        if e.path().is_dir() {
            out.extend(walk(&e.path()));
        } else {
            out.push(e.path());
        }
    }
    out
}

fn has(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|w| w == part)
}

struct Os;

impl RngCore for Os {
    fn next_u32(&mut self) -> u32 {
        unreachable!()
    }
    fn next_u64(&mut self) -> u64 {
        unreachable!()
    }
    fn fill_bytes(&mut self, dst: &mut [u8]) {
        getrandom::getrandom(dst).expect("random");
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Error> {
        self.fill_bytes(dst);
        Ok(())
    }
}

impl CryptoRng for Os {}

fn took<S, T>(r: Result<Unstored<S>, Box<Refused<T>>>) -> Unstored<S> {
    match r {
        Ok(s) => s,
        Err(e) => panic!("refused: {}", e.error),
    }
}

fn round1(run: &Run, seat: u16, frame: &[u8]) -> BTreeMap<u16, Round1> {
    [(seat, Round1::check(run, seat, frame, &|_, _, _| true).expect("round 1"))].into()
}

#[test]
fn the_seed_goes_when_the_key_is_final() {
    let w = make();
    let run = Run::new([1; 32], 7, 3, [9; 32], 2, 2, [2; 32]).expect("run");
    let id = run.hash();
    let sign = |_: &[u8]| [0; 64];
    let peer = Dealing::start(run.clone(), 2, &mut Os, sign).expect("start").stored();
    let sent = peer.round1();

    let step = Dealing::start(run.clone(), 1, &mut Os, sign).expect("start");
    let seed = step.bytes()[step.bytes().len() - 32..].to_vec();
    w.ws.step(id, 3, step.bytes()).expect("store");
    let own = step.stored().round1();
    // every step comes back from the disk
    let stage = |ws: &OpenedWorkspace| Stage::decode(&keys(ws).slots[0].bytes).expect("stage");
    let Stage::Dealing(d) = stage(&w.ws) else { panic!("dealing") };
    assert_eq!(d.round1(), own);
    let step = took(d.fix(&round1(&run, 2, &sent)));
    w.ws.step(id, 3, step.bytes()).expect("store");
    drop(step);
    let peer = took(peer.fix(&round1(&run, 1, &own))).stored();
    let to_me = peer.round2().expect("round 2")[&1].clone();
    let Stage::Fixed(f) = stage(&w.ws) else { panic!("fixed") };
    let r2 = [(2, f.check_round2(2, &to_me).expect("round 2"))].into();
    let step = took(f.hold(&r2));
    w.ws.step(id, 3, step.bytes()).expect("store");
    drop(step);
    assert!(has(&keys(&w.ws).slots[0].bytes, &seed), "needed while a seat may miss a frame");

    let before = w.root.join("hard-link");
    fs::hard_link(file(&w.ws), &before).expect("link");
    let Stage::Held(h) = stage(&w.ws) else { panic!("held") };
    let share = h.finish();
    w.ws.finish(id, share.bytes()).expect("final");
    let k = keys(&w.ws);
    assert!(k.slots[0].is_final && k.slots.len() == 1);
    assert!(!has(&k.slots[0].bytes, &seed));
    let key = KeyShare::decode(&k.slots[0].bytes).expect("share");
    assert_eq!((key.seat(), key.group()), (1, share.stored().group()));
    // the file that held it is overwritten, not only unlinked
    assert!(fs::read(&before).expect("old").iter().all(|b| *b == 0));
    // and no step can bring one back
    assert!(w.ws.step(id, 3, b"step").is_err());
}

#[test]
fn an_old_share_stays_until_a_newer_key_is_final_on_both_branches() {
    let w = make();
    w.ws.step(R[0], 1, b"step").expect("step");
    w.ws.finish(R[0], b"old share").expect("final");
    // one run on each branch of a fork
    w.ws.step(R[1], 2, b"held left").expect("step");
    w.ws.step(R[2], 2, b"held right").expect("step");
    w.ws.step(R[3], 3, b"later").expect("step");
    assert!(w.ws.end_dao_run(R[0], false).is_err(), "no newer key is final");
    assert_eq!(held(&w.ws).len(), 4);
    w.ws.finish(R[2], b"new share").expect("final");
    let all = [slot(0, true, b"old share"), slot(2, true, b"new share"), slot(3, false, b"later")];
    assert_eq!(held(&w.ws), all, "the losing run went, the old key still signs the handover");
    w.ws.finish(R[2], b"new share").expect("again");
    assert!(w.ws.finish(R[2], b"another").is_err());
    w.ws.end_dao_run(R[0], false).expect("handed over");
    assert_eq!(held(&w.ws), all[1..]);
    assert!(w.ws.end_dao_run(R[2], false).is_err());
    w.ws.end_dao_run(R[2], true).expect("compromised");
    w.ws.end_dao_run(R[3], false).expect("a better start came");
    w.ws.end_dao_run(R[3], false).expect("again");
    assert_eq!(held(&w.ws), []);
    for (run, generation) in R.into_iter().zip([1, 2, 2, 3]) {
        assert!(w.ws.step(run, generation, b"again").is_err(), "an ended run never starts anew");
        assert!(w.ws.finish(run, b"again").is_err());
    }
}

#[test]
fn a_step_is_durable_before_the_call_returns() {
    let w = make();
    w.ws.step(R[0], 1, b"one").expect("step");
    w.ws.step(R[0], 1, b"two").expect("step");
    // what a power cut now would leave
    let copy = w.root.parent().expect("node").with_file_name("copy");
    copy_tree(w.root.parent().expect("node"), &copy);
    let dir = copy.join("workspaces").join(w.ws.dir().file_name().expect("name"));
    let (ws, _) = open_workspace(&dir).expect("open");
    assert_eq!(held(&ws), [slot(0, false, b"two")]);
    // a write that fails leaves the old step
    let read_only = |on| {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::Permissions::from_mode(if on { 0o500 } else { 0o700 });
        fs::set_permissions(ws.dao_dir().expect("dir").join("tmp"), mode).expect("mode");
    };
    read_only(true);
    assert!(ws.step(R[0], 1, b"three").is_err());
    read_only(false);
    assert_eq!(held(&ws), [slot(0, false, b"two")]);
    assert!(ws.step(R[0], 2, b"x").is_err(), "another generation");
}

#[test]
fn a_crash_between_file_and_mark_loses_nothing() {
    let w = make();
    // before the first mark
    w.ws.step(R[0], 1, b"one").expect("step");
    w.ws.hold(R[0]).expect("held");
    let first = fs::read(mark(&w.ws)).expect("mark");
    fs::remove_file(mark(&w.ws)).expect("crash");
    let k = keys(&w.ws);
    assert_eq!((k.loss, k.confirmed, k.slots.len()), (None, false, 1));
    w.ws.settle_dao_recovery(0).expect("settle");
    assert_eq!(held(&w.ws).len(), 1);
    // before a later one
    let old = fs::read(mark(&w.ws)).expect("mark");
    w.ws.step(R[0], 1, b"two").expect("step");
    fs::write(mark(&w.ws), old).expect("crash");
    assert_eq!(held(&w.ws), [slot(0, false, b"two")]);
    // a mark further behind came with an older workspace folder
    w.ws.step(R[0], 1, b"two and a half").expect("step");
    fs::write(mark(&w.ws), first).expect("restore");
    let k = keys(&w.ws);
    assert_eq!((k.loss, k.confirmed), (None, false));
    w.ws.step(R[0], 1, b"three").expect("step");
    assert!(!keys(&w.ws).confirmed);
    w.ws.settle_dao_recovery(0).expect("settle");
    assert_eq!(held(&w.ws), [slot(0, false, b"three")]);
    // a damaged mark is no loss
    fs::write(mark(&w.ws), b"junk").expect("damage");
    let k = keys(&w.ws);
    assert_eq!((k.loss, k.confirmed, k.slots.len()), (None, false, 1));
}

#[test]
fn an_older_copy_is_noticed() {
    let w = make();
    w.ws.step(R[0], 1, b"one").expect("step");
    w.ws.finish(R[0], b"share").expect("final");
    w.ws.step(R[1], 2, b"two").expect("step");
    let copy = fs::read(file(&w.ws)).expect("copy");
    w.ws.end_dao_run(R[1], false).expect("end");
    fs::write(file(&w.ws), &copy).expect("roll back");
    let k = keys(&w.ws);
    assert_eq!((k.loss, k.confirmed, k.slots.len()), (Some(DaoKeyLoss::RolledBack), false, 2));
    assert!(matches!(w.ws.step(R[1], 2, b"x"), Err(StorageError::DaoKeyLost)));
    assert_eq!(fs::read(file(&w.ws)).expect("file"), copy, "nothing is written");
    // the share still fits the chain, the open run does not go on
    assert!(w.ws.accept_dao_key_loss(&[R[2]], 0).is_err());
    w.ws.accept_dao_key_loss(&[R[0]], 0).expect("accept");
    assert_eq!(held(&w.ws), [slot(0, true, b"share")]);
    assert!(w.ws.step(R[1], 2, b"x").is_err());
    assert!(w.ws.accept_dao_key_loss(&[], 0).is_err(), "nothing is lost now");
    // the same count with other bytes is a second history
    let ours = fs::read(mark(&w.ws)).expect("mark");
    let count = w.ws.load_dao().expect("load").count;
    w.ws.save_dao(Journal::default(), count - 1).expect("another history");
    fs::write(mark(&w.ws), ours).expect("mark");
    assert_eq!(keys(&w.ws).loss, Some(DaoKeyLoss::RolledBack));
}

#[test]
fn a_damaged_or_missing_file_is_a_loss_and_never_a_fresh_start() {
    for case in 0..4 {
        let w = make();
        w.ws.step(R[0], 1, b"step").expect("step");
        w.ws.finish(R[0], b"share").expect("final");
        let good = fs::read(file(&w.ws)).expect("file");
        let damaged = match case {
            0 => good[..good.len() - 1].to_vec(),
            1 => Vec::new(),
            2 => good.iter().map(|b| b ^ 1).collect(),
            _ => Vec::new(),
        };
        let loss = if case == 3 {
            fs::remove_file(file(&w.ws)).expect("gone");
            DaoKeyLoss::Missing
        } else {
            fs::write(file(&w.ws), &damaged).expect("damage");
            DaoKeyLoss::Damaged
        };
        let dir = w.ws.dir().to_path_buf();
        drop(w.ws);
        let (ws, _) = open_workspace(&dir).expect("the republic still opens");
        let k = keys(&ws);
        assert_eq!((k.loss, k.slots.len(), k.confirmed), (Some(loss), 0, false), "{case}");
        for r in [ws.step(R[1], 2, b"new"), ws.finish(R[0], b"share"), ws.end_dao_run(R[0], true)] {
            assert!(matches!(r, Err(StorageError::DaoKeyLost)), "{case}");
        }
        assert_eq!(fs::read(file(&ws)).unwrap_or_default(), damaged, "{case}: untouched");
        ws.accept_dao_key_loss(&[], 0).expect("accept");
        assert_eq!(lost_files(&ws).len(), usize::from(case != 3));
        assert!(keys(&ws).lost && held(&ws).is_empty());
        ws.step(R[1], 2, b"new").expect("a new run");
        assert!(keys(&ws).lost, "until its key is final");
        ws.finish(R[1], b"new share").expect("final");
        assert!(!keys(&ws).lost && lost_files(&ws).is_empty());
    }
}

#[test]
fn a_missing_file_is_a_loss_whatever_the_mark_reads() {
    for junk in [Vec::new(), b"junk".to_vec(), vec![0; 2_000]] {
        let w = make();
        w.ws.step(R[0], 1, b"step").expect("step");
        fs::remove_file(file(&w.ws)).expect("gone");
        fs::write(mark(&w.ws), junk).expect("damage");
        let k = keys(&w.ws);
        assert_eq!((k.loss, k.confirmed), (Some(DaoKeyLoss::Missing), false));
        assert!(matches!(w.ws.step(R[0], 1, b"again"), Err(StorageError::DaoKeyLost)));
        w.ws.accept_dao_key_loss(&[], 0).expect("accept");
        assert_eq!(held(&w.ws), []);
    }
}

#[test]
fn a_load_settles_a_file_ahead_of_its_mark() {
    let w = make();
    w.ws.step(R[0], 1, b"one").expect("step");
    w.ws.hold(R[0]).expect("held");
    let first = fs::read(mark(&w.ws)).expect("mark");
    w.ws.step(R[0], 1, b"two").expect("step");
    let old = fs::read(mark(&w.ws)).expect("mark");
    w.ws.step(R[0], 1, b"three").expect("step");
    let steps = fs::read(file(&w.ws)).expect("file");
    // a crash before the mark; then a mark that cannot be written
    fs::write(mark(&w.ws), &old).expect("crash");
    let mode = |m| {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(w.ws.dir().join("tmp"), fs::Permissions::from_mode(m)).expect("mode");
    };
    mode(0o500);
    let r = w.ws.load_dao_keys();
    mode(0o700);
    assert!(r.is_err(), "a step that may not be durable was handed out");
    assert_eq!(held(&w.ws), [slot(0, false, b"three")]);
    assert_ne!(fs::read(mark(&w.ws)).expect("mark"), old, "the mark caught up");
    // an unchanged step is durable on return too
    fs::write(mark(&w.ws), &old).expect("crash");
    w.ws.step(R[0], 1, b"three").expect("again");
    assert_ne!(fs::read(mark(&w.ws)).expect("mark"), old);
    // a restored folder is reported until it is settled
    for restored in [Some(&first), None] {
        match restored {
            Some(m) => fs::write(mark(&w.ws), m).expect("restore"),
            None => fs::remove_file(mark(&w.ws)).expect("restore"),
        }
        let k = keys(&w.ws);
        assert_eq!((k.loss, k.confirmed), (None, false));
        w.ws.settle_dao_recovery(0).expect("settle");
        assert_eq!(held(&w.ws), [slot(0, false, b"three")]);
    }
    // an older one shows
    fs::write(file(&w.ws), steps).expect("roll back");
    assert_eq!(keys(&w.ws).loss, Some(DaoKeyLoss::RolledBack));
}

#[test]
fn no_run_starts_at_or_below_a_final_generation() {
    let w = make();
    w.ws.step(R[0], 2, b"step").expect("step");
    w.ws.step(R[3], 3, b"later").expect("step");
    w.ws.finish(R[0], b"share").expect("final");
    let refused = |when: &str| {
        for generation in [1, 2] {
            assert!(w.ws.step(R[1], generation, b"late").is_err(), "{when}: {generation}");
        }
    };
    refused("held");
    w.ws.end_dao_run(R[0], true).expect("compromised");
    refused("ended");
    let copy = fs::read(file(&w.ws)).expect("copy");
    w.ws.end_dao_run(R[3], false).expect("end");
    fs::write(file(&w.ws), copy).expect("roll back");
    w.ws.accept_dao_key_loss(&[], 0).expect("accept");
    refused("rolled back");
    fs::write(file(&w.ws), b"junk").expect("damage");
    w.ws.accept_dao_key_loss(&[], 0).expect("accept");
    refused("damaged");
    fs::remove_file(file(&w.ws)).expect("gone");
    w.ws.accept_dao_key_loss(&[], 0).expect("accept");
    refused("missing");
    w.ws.step(R[1], 3, b"next").expect("the next generation");
}

fn pin(reference: u8, generation: u32, digest: u8) -> DaoPin {
    DaoPin { reference: [reference; 32], generation, digest: [digest; 32] }
}

/// A store with the final keys of `gens`, the runs in the order of [`R`].
fn with_keys(gens: &[u32]) -> Ws {
    let w = make();
    for (run, generation) in R.iter().zip(gens) {
        w.ws.step(*run, *generation, b"step").expect("step");
        w.ws.finish(*run, b"share").expect("final");
    }
    w
}

#[test]
fn one_text_per_reference() {
    let w = with_keys(&[1]);
    w.ws.pin_dao_statement(&pin(7, 1, 1)).expect("the first text");
    w.ws.pin_dao_statement(&pin(7, 1, 1)).expect("the same again");
    let ws = &w.ws;
    assert!(ws.pin_dao_statement(&pin(7, 1, 2)).is_err());
    assert!(ws.pin_dao_statement(&pin(7, 2, 2)).is_err(), "nor for a newer key");
    ws.pin_dao_statement(&pin(8, 1, 2)).expect("another reference");
    assert_eq!(keys(ws).pins, [pin(7, 1, 1), pin(8, 1, 2)]);
}

/// It is on the disk when the call returns, as a step is.
#[test]
fn a_pin_needs_a_share_and_is_marked() {
    let w = make();
    assert!(w.ws.pin_dao_statement(&pin(7, 1, 1)).is_err(), "no key");
    w.ws.step(R[0], 1, b"step").expect("step");
    assert!(w.ws.pin_dao_statement(&pin(7, 1, 1)).is_err(), "not final");
    w.ws.finish(R[0], b"share").expect("final");
    assert!(w.ws.pin_dao_statement(&pin(7, 2, 1)).is_err(), "no such key yet");
    let copy = fs::read(file(&w.ws)).expect("copy");
    w.ws.pin_dao_statement(&pin(7, 1, 1)).expect("pin");
    assert_eq!(held(&w.ws).len(), 1);
    fs::write(file(&w.ws), copy).expect("roll back");
    assert_eq!(keys(&w.ws).loss, Some(DaoKeyLoss::RolledBack), "a lost pin is a loss");
    assert!(matches!(w.ws.pin_dao_statement(&pin(7, 1, 2)), Err(StorageError::DaoKeyLost)));
}

/// While any share could sign it. A handover counts as the new key's.
#[test]
fn a_pin_goes_with_the_last_share_that_could_sign_it() {
    let w = with_keys(&[1, 2]);
    for p in [pin(1, 1, 1), pin(2, 2, 1)] {
        w.ws.pin_dao_statement(&p).expect("pin");
    }
    w.ws.end_dao_run(R[0], false).expect("handed over");
    assert_eq!(keys(&w.ws).pins, [pin(2, 2, 1)]);
    assert!(w.ws.pin_dao_statement(&pin(1, 1, 2)).is_err(), "and no other text after it");
    w.ws.step(R[2], 3, b"step").expect("step");
    assert_eq!(keys(&w.ws).pins.len(), 1, "a new run changes nothing");
    w.ws.end_dao_run(R[1], true).expect("compromised");
    assert!(keys(&w.ws).pins.is_empty());
    w.ws.finish(R[2], b"share").expect("final");
    for p in [pin(1, 1, 2), pin(2, 2, 2)] {
        assert!(w.ws.pin_dao_statement(&p).is_err(), "a key this seat has dropped");
    }
}

/// The old copy may lack what was signed since.
#[test]
fn a_share_from_an_older_file_signs_nothing_new() {
    let w = with_keys(&[1, 2]);
    w.ws.step(R[2], 3, b"held").expect("step");
    w.ws.hold(R[2]).expect("held");
    w.ws.pin_dao_statement(&pin(1, 1, 1)).expect("pin");
    let copy = fs::read(file(&w.ws)).expect("copy");
    w.ws.pin_dao_statement(&pin(2, 2, 1)).expect("forgotten");
    fs::write(file(&w.ws), copy).expect("roll back");
    w.ws.accept_dao_key_loss(&[R[0], R[1], R[2]], 0).expect("accept");
    assert_eq!(keys(&w.ws).silent, 2);
    w.ws.pin_dao_statement(&pin(1, 1, 1)).expect("what it names");
    for p in [pin(1, 1, 2), pin(2, 2, 2), pin(2, 2, 1), pin(3, 1, 1)] {
        assert!(w.ws.pin_dao_statement(&p).is_err(), "{p:?}");
    }
    w.ws.finish(R[2], b"share").expect("final");
    w.ws.pin_dao_statement(&pin(4, 3, 1)).expect("a key that was not final then");
}

/// The run went final after the copy was made, and its share signed.
#[test]
fn a_kept_run_that_had_been_final_stays_silent() {
    let w = make();
    w.ws.step(R[0], 1, b"held").expect("step");
    w.ws.hold(R[0]).expect("held");
    let copy = fs::read(file(&w.ws)).expect("copy");
    w.ws.finish(R[0], b"share").expect("final");
    w.ws.pin_dao_statement(&pin(1, 1, 1)).expect("pin");
    fs::write(file(&w.ws), copy).expect("roll back");
    w.ws.accept_dao_key_loss(&[R[0]], 0).expect("accept");
    w.ws.finish(R[0], b"share").expect("final again");
    assert!(w.ws.pin_dao_statement(&pin(1, 1, 2)).is_err());
}

#[test]
fn no_pin_is_forgotten_for_a_new_one() {
    let w = with_keys(&[1]);
    let mut j = w.ws.load_dao().expect("load").journal;
    j.pins = (0..PINS_MAX - 1).map(|n| (Sha256::digest(n.to_le_bytes()).into(), (1, R[0]))).collect();
    let first = *j.pins.keys().next().expect("one");
    let count = j.count;
    w.ws.save_dao(j, count).expect("save");
    w.ws.pin_dao_statement(&pin(7, 1, 1)).expect("the last one");
    assert!(w.ws.pin_dao_statement(&pin(8, 1, 1)).is_err());
    w.ws.pin_dao_statement(&pin(7, 1, 1)).expect("known");
    w.ws.pin_dao_statement(&DaoPin { reference: first, generation: 1, digest: R[0] }).expect("known");
}

#[test]
fn an_ended_run_that_could_start_again_is_never_forgotten() {
    let w = make();
    let mut ended: Vec<(Digest, u32)> = (0..ENDED_MAX).map(|n| (Sha256::digest(n.to_le_bytes()).into(), 2)).collect();
    ended[0].0 = R[0];
    let open = ended.pop().expect("one").0;
    w.ws.save_dao(Journal { ended, ..Journal::default() }, 0).expect("save");
    w.ws.step(open, 2, b"step").expect("the last one");
    assert!(w.ws.step(R[1], 2, b"step").is_err(), "a new run would push one out");
    assert!(w.ws.step(R[0], 2, b"step").is_err());
    w.ws.end_dao_run(open, false).expect("an end always fits");
    assert!(w.ws.step(R[1], 3, b"step").is_err());
    assert!(w.ws.step(open, 2, b"step").is_err());
}

#[test]
fn a_final_key_makes_room_again() {
    let w = make();
    let ended = (1..ENDED_MAX).map(|n| (Sha256::digest(n.to_le_bytes()).into(), 2)).collect();
    w.ws.save_dao(Journal { ended, ..Journal::default() }, 0).expect("save");
    w.ws.step(R[0], 2, b"step").expect("step");
    w.ws.finish(R[0], b"share").expect("final");
    assert!(w.ws.load_dao().expect("load").journal.ended.is_empty());
    w.ws.step(R[1], 3, b"step").expect("the next generation");
}

/// Eight shares of votes that are over must not keep a seat out for good.
#[test]
fn a_member_makes_room_and_frees_a_displaced_generation() {
    let w = with_keys(&[1, 2]);
    for i in 0..6 {
        w.ws.step([100 + i; 32], 3, b"old").expect("room");
        w.ws.hold([100 + i; 32]).expect("held");
    }
    assert!(w.ws.step(R[3], 3, b"new").is_err(), "full");
    let last = keys(&w.ws).slots.iter().find(|s| s.is_final && s.generation == 2).expect("final").run;
    assert!(w.ws.restart_dao_keys(&[last], None).is_err(), "a final share does not go this way");
    w.ws.restart_dao_keys(&[[100; 32], [101; 32]], None).expect("room");
    w.ws.step(R[3], 3, b"new").expect("room");
    assert!(w.ws.step([100; 32], 3, b"old").is_err(), "an ended run never starts again");
    assert!(w.ws.step([200; 32], 2, b"new").is_err(), "generation 2 is final");

    let old_mark = std::fs::read(mark(&w.ws)).expect("mark");
    w.ws.restart_dao_keys(&[], Some(1)).expect("displaced");
    // a crash between file and mark: the lower floor stands
    std::fs::write(mark(&w.ws), old_mark).expect("crash");
    let k = keys(&w.ws);
    assert!(k.lost && k.slots.iter().all(|s| s.generation != 2), "the next run has to be fresh");
    assert!(w.ws.step(last, 2, b"old").is_err(), "nor the displaced one");
    w.ws.step([200; 32], 2, b"new").expect("its generation is free");
    assert!(w.ws.step([201; 32], 1, b"new").is_err(), "generation 1 is final still");
}

/// A device whose first key is not the republic's first was restored.
#[test]
fn a_restored_device_knows_what_it_never_had() {
    for (gens, silent) in [(&[1][..], 0), (&[1, 2], 0), (&[1, 3], 0), (&[3], 2), (&[3, 4], 2)] {
        let w = with_keys(gens);
        assert_eq!((keys(&w.ws).silent, keys(&w.ws).lost), (silent, false), "{gens:?}");
    }
}

/// The old key signed one handover to generation 2, and a rolled-back file
/// forgot that. Freeing the generation must not let it sign another.
#[test]
fn a_freed_generation_stays_silent_where_a_pin_may_be_gone() {
    let w = with_keys(&[1, 2]);
    let copy = fs::read(file(&w.ws)).expect("copy");
    w.ws.pin_dao_statement(&pin(1, 2, 1)).expect("forgotten");
    fs::write(file(&w.ws), copy).expect("roll back");
    w.ws.accept_dao_key_loss(&[R[0], R[1]], 0).expect("accept");
    w.ws.restart_dao_keys(&[], Some(1)).expect("displaced");
    w.ws.step(R[2], 2, b"new").expect("free");
    w.ws.finish(R[2], b"share").expect("final");
    assert!(w.ws.pin_dao_statement(&pin(1, 2, 2)).is_err(), "a second text");
}

/// The runs that ended below the old floor are forgotten: what frees their
/// generation keeps the seat marked until a key above that floor.
#[test]
fn a_freed_generation_ends_no_loss_before_the_old_floor() {
    let w = with_keys(&[1, 2]);
    w.ws.restart_dao_keys(&[], Some(0)).expect("displaced");
    // the file goes, and what it knew of the old floor
    fs::write(file(&w.ws), b"junk").expect("damage");
    w.ws.accept_dao_key_loss(&[], 0).expect("accept");
    assert_eq!(keys(&w.ws).silent, 2);
    for (run, generation, lost) in [([200; 32], 1, true), ([201; 32], 2, true), ([202; 32], 3, false)] {
        w.ws.step(run, generation, b"new").expect("free");
        w.ws.finish(run, b"share").expect("final");
        assert_eq!(keys(&w.ws).lost, lost, "generation {generation}");
    }
}

#[test]
fn a_kept_run_of_the_final_generation_goes_on() {
    let w = make();
    w.ws.step(R[0], 1, b"fixed").expect("step");
    w.ws.hold(R[0]).expect("held");
    let copy = fs::read(file(&w.ws)).expect("copy");
    w.ws.step(R[0], 1, b"held").expect("step");
    w.ws.finish(R[0], b"share").expect("final");
    fs::write(file(&w.ws), copy).expect("roll back");
    w.ws.accept_dao_key_loss(&[R[0]], 0).expect("accept");
    w.ws.step(R[0], 1, b"held").expect("step");
    w.ws.finish(R[0], b"share").expect("final");
    assert_eq!(held(&w.ws), [slot(0, true, b"share")]);
}

#[test]
fn each_loss_keeps_its_file_until_a_key_is_final() {
    let w = with_keys(&[1]);
    let read = || -> Vec<Vec<u8>> { lost_files(&w.ws).iter().map(|p| fs::read(p).expect("lost")).collect() };
    let junk = |n: usize| format!("loss {n}").into_bytes();
    for n in 1..=6 {
        fs::write(file(&w.ws), junk(n)).expect("damage");
        w.ws.accept_dao_key_loss(&[], 0).expect("accept");
        w.ws.step([100 + u8::try_from(n).expect("small"); 32], 2, b"new").expect("step");
        // the oldest, which may hold a final share, and this one
        let want: Vec<usize> = if n <= LOST_MAX { (1..=n).collect() } else { vec![1, 2, 3, n] };
        assert_eq!(read(), want.into_iter().map(junk).collect::<Vec<_>>());
    }
    w.ws.finish([106; 32], b"share").expect("final");
    assert!(read().is_empty());
}

#[test]
fn a_file_under_another_name_is_not_erased() {
    let w = with_keys(&[1]);
    let other = w.root.join("other");
    fs::write(&other, b"another's").expect("other");
    fs::hard_link(&other, w.ws.dao_dir().expect("dir").join(LOST_FILE)).expect("link");
    assert_eq!(held(&w.ws).len(), 1);
    assert!(lost_files(&w.ws).is_empty());
    assert_eq!(fs::read(&other).expect("other"), b"another's");
}

#[test]
fn a_busy_finish_has_stored_nothing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let w = make();
    let dir = w.ws.local_dir(DIR_PREFIX).expect("dir");
    let (on, over) = (AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|s| {
        s.spawn(|| {
            while !over.load(Ordering::SeqCst) {
                if on.load(Ordering::SeqCst) {
                    drop(crate::acquire_lock(&dir));
                }
                std::thread::yield_now();
            }
        });
        let mut wrong = Vec::new();
        for n in 1..=40u8 {
            let generation = u32::from(n);
            w.ws.step([n; 32], generation, b"step").expect("step");
            w.ws.hold([n; 32]).expect("held");
            on.store(true, Ordering::SeqCst);
            let r = w.ws.finish([n; 32], b"share");
            on.store(false, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(2));
            let last = held(&w.ws).last().expect("slot").1;
            if r.is_err() && last {
                wrong.push(n);
            }
            while w.ws.end_dao_run([n; 32], true).is_err() {}
        }
        over.store(true, Ordering::SeqCst);
        assert!(wrong.is_empty(), "{wrong:?}: an error after the share was stored");
    });
}

#[test]
fn a_file_over_its_bound_or_of_a_newer_build() {
    let w = make();
    w.ws.step(R[0], 1, b"step").expect("step");
    let good = fs::read(file(&w.ws)).expect("file");
    // sparse: reading it whole would take the memory
    OpenOptions::new().write(true).open(file(&w.ws)).expect("open").set_len(1 << 40).expect("sparse");
    assert_eq!(keys(&w.ws).loss, Some(DaoKeyLoss::Damaged));
    // authentic, but not of this build: an error, so nobody accepts a loss
    let key = w.ws.local_key(DOMAIN).expect("key");
    fs::write(file(&w.ws), seal_blob(&key, &w.ws.id, b"molt-dao-key-slots-v2", WHAT).expect("seal")).expect("newer");
    assert!(w.ws.load_dao_keys().is_err());
    assert!(w.ws.accept_dao_key_loss(&[], 0).is_err());
    fs::write(file(&w.ws), good).expect("back");
    assert_eq!(held(&w.ws).len(), 1);
    // bounds of what is written
    for step in [Vec::new(), vec![0; SLOT_MAX + 1]] {
        assert!(w.ws.step(R[0], 1, &step).is_err());
    }
    for n in 1..SLOTS_MAX {
        w.ws.step([u8::try_from(n).expect("small") + 10; 32], 1, b"s").expect("step");
    }
    assert!(w.ws.step([99; 32], 1, b"s").is_err());
    assert_eq!(held(&w.ws).len(), SLOTS_MAX);
}

#[test]
fn the_largest_file_reads_back() {
    let w = make();
    let slots = (0..SLOTS_MAX)
        .map(|n| DaoSlot {
            run: [u8::try_from(n).expect("small"); 32],
            generation: 1,
            is_final: false,
            stage: DaoStage::Held(T),
            bytes: vec![7; SLOT_MAX].into(),
        })
        .collect();
    let name = |n: usize| -> Digest { Sha256::digest(n.to_le_bytes()).into() };
    let pins = (0..PINS_MAX).map(|n| (name(n), (1, R[0]))).collect();
    let ended = (0..ENDED_MAX).map(|n| (name(n), 1)).collect();
    let journal = Journal { ended, pins, slots, ..Journal::default() };
    w.ws.save_dao(journal, 0).expect("save");
    assert_eq!(held(&w.ws).len(), SLOTS_MAX);
}

#[test]
fn bytes_are_pinned_and_strict() {
    let slot = |run, is_final| {
        let stage = if is_final { DaoStage::Held(T) } else { DaoStage::Dealing };
        DaoSlot { run, generation: 5, is_final, stage, bytes: b"abc".to_vec().into() }
    };
    let j = Journal {
        count: 3,
        lost: true,
        pending: false,
        floor: 4,
        silent: 2,
        lost_to: 7,
        ended: vec![(R[3], 6)],
        pins: [(R[0], (7, R[2])), (R[1], (8, R[3]))].into(),
        slots: vec![slot(R[0], false), slot(R[1], true)],
    };
    let mut want = vec![21, 0, 0, 0];
    want.extend_from_slice(b"molt-dao-key-slots-v1");
    want.extend_from_slice(&[3, 0, 0, 0, 0, 0, 0, 0, 1, 0, 4, 0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 0, 1, 0, 0, 0]);
    want.extend_from_slice(&R[3]);
    want.extend_from_slice(&[6, 0, 0, 0]);
    want.extend_from_slice(&[2, 0, 0, 0]);
    for (reference, generation, digest) in [(R[0], 7, R[2]), (R[1], 8, R[3])] {
        want.extend_from_slice(&reference);
        want.extend_from_slice(&[generation, 0, 0, 0]);
        want.extend_from_slice(&digest);
    }
    want.extend_from_slice(&[2, 0, 0, 0]);
    want.extend_from_slice(&R[0]);
    want.extend_from_slice(&[5, 0, 0, 0, 0, 0, 3, 0, 0, 0]);
    want.extend_from_slice(b"abc");
    want.extend_from_slice(&R[1]);
    want.extend_from_slice(&[5, 0, 0, 0, 1, 2]);
    want.extend_from_slice(&T);
    want.extend_from_slice(&[3, 0, 0, 0]);
    want.extend_from_slice(b"abc");
    assert_eq!(j.encode().as_slice(), want);
    assert!(Journal::decode(&want) == Some(j.clone()));
    for cut in 0..want.len() {
        assert!(Journal::decode(&want[..cut]).is_none(), "{cut}");
    }
    assert!(Journal::decode(&[want.as_slice(), &[0]].concat()).is_none());
    let first = want.len() - 3 - 4 - 32 - 6 - 32 - 3 - 10;
    // flags; counts; references out of order; stages; a final slot not held
    let (second, counts) = (first + 45, [(50, 0xff), (89, 0xff), (first - 32 - 1, 0xff)]);
    let odd = [(33, 2), (34, 2), (91, 9), (159, 0), (first + 4, 2), (first + 5, 3), (second + 5, 1), (second + 4, 2)];
    for (at, v) in counts.into_iter().chain(odd) {
        let mut b = want.clone();
        b[at] = v;
        assert!(Journal::decode(&b).is_none(), "{at}");
    }
    let twice = Journal { slots: vec![slot(R[0], false), slot(R[0], true)], ..j };
    assert!(Journal::decode(&twice.encode()).is_none());

    let m = Mark { count: 3, hash: R[0], floor: 4, lost_to: 5 };
    let mut want = vec![20, 0, 0, 0];
    want.extend_from_slice(b"molt-dao-key-mark-v1");
    want.extend_from_slice(&[3, 0, 0, 0, 0, 0, 0, 0]);
    want.extend_from_slice(&R[0]);
    want.extend_from_slice(&[4, 0, 0, 0, 5, 0, 0, 0]);
    assert_eq!(m.encode(), want);
    assert!(Mark::decode(&want) == Some(m));
    assert!((0..want.len()).all(|cut| Mark::decode(&want[..cut]).is_none()));
}

#[test]
fn a_share_reopens_only_on_its_device() {
    let w = make();
    w.ws.step(R[0], 1, b"the secret step").expect("step");
    let dir = w.ws.dir().to_path_buf();
    let name = dir.file_name().expect("name").to_os_string();
    let custody = w.ws.dao_dir().expect("dir");
    for f in walk(&w.root) {
        assert!(!has(&fs::read(&f).expect("raw"), b"secret step"), "{}", f.display());
    }
    drop(w.ws);
    // all files but the device key, then the phrase makes the copy open
    let other = w.root.parent().expect("node").with_file_name("other").join("workspaces");
    copy_tree(&w.root, &other);
    assert!(open_workspace(&other.join(&name)).is_err());
    seal_at_rest(&other.join(&name), &w.phrase).expect("seal");
    unseal_at_rest(&other, &other.join(&name), &w.phrase).expect("unseal");
    let (there, _) = open_workspace(&other.join(&name)).expect("open");
    assert_eq!((keys(&there).loss, keys(&there).slots.len()), (Some(DaoKeyLoss::Damaged), 0));
    // the workspace folder alone: the mark tells that a share was left behind
    drop(there);
    fs::remove_dir_all(other.join(custody.file_name().expect("name"))).expect("left behind");
    let (there, _) = open_workspace(&other.join(&name)).expect("open");
    assert_eq!(keys(&there).loss, Some(DaoKeyLoss::Missing));
    // a missing device key is an error, not a loss
    let (here, _) = open_workspace(&dir).expect("open");
    assert_eq!(held(&here).len(), 1);
    fs::remove_file(crate::device_key_path(&w.root)).expect("device key");
    assert!(here.load_dao_keys().is_err());
}

#[test]
fn a_phrase_seal_covers_the_share() {
    let w = make();
    w.ws.step(R[0], 1, b"step").expect("step");
    w.ws.finish(R[0], b"the share").expect("final");
    let dir = w.ws.dir().to_path_buf();
    // a copy in the trash holds the workspace key too
    let copy = w.root.join("copy");
    copy_tree(&dir, &copy);
    let trashed = trash_workspace(&w.root, &copy).expect("trash");
    let blob = fs::read(file(&w.ws)).expect("blob");
    let device = crate::load_or_create_device_key(&crate::device_key_path(&w.root)).expect("device");
    let id = w.ws.id;
    let both = hkdf32(&[device, *w.ws.key].concat(), DOMAIN, &id);
    assert_eq!(*w.ws.local_key(DOMAIN).expect("key"), both, "device key and workspace key");
    drop(w.ws);
    seal_at_rest(&dir, &w.phrase).expect("seal");
    assert!(open_workspace(&dir).is_err());
    for d in [&dir, &trashed] {
        assert!(!d.join("keys/workspace.key").exists() && !d.join("keys/seed.sealed").exists());
    }
    assert!(unseal_blob(&both, &id, &blob, WHAT).is_ok());
    unseal_at_rest(&w.root, &dir, &w.phrase).expect("unseal");
    let (ws, _) = open_workspace(&dir).expect("open");
    assert_eq!(held(&ws), [slot(0, true, b"the share")]);
}

#[test]
fn the_share_is_not_exported() {
    let w = make();
    w.ws.write_chain(None, &[]).expect("chain.state");
    w.ws.step(R[0], 1, b"step").expect("step");
    let dir = w.ws.dir().to_path_buf();
    drop(w.ws);
    let mut blob = Vec::new();
    let done = export_dir(&w.root, &dir, &ExportKey::passphrase("a long passphrase"), &mut blob).expect("export");
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    let archive = read_export(&mut blob.as_slice(), &ExportSecret::passphrase("a long passphrase")).expect("read");
    assert!(!archive.entries.is_empty());
    assert!(archive.entries.iter().all(|e| !e.path.contains("dao")));
    // nor would a backup that carried one be taken
    assert!(!crate::import::allowed_entry(MARK_FILE));
}

#[test]
fn it_survives_a_restore_and_goes_with_the_last_copy() {
    let w = make();
    w.ws.step(R[0], 1, b"step").expect("step");
    let custody = w.ws.dao_dir().expect("dir");
    let dir = w.ws.dir().to_path_buf();
    drop(w.ws);
    // a restore: the old folder goes to the trash, one without a mark comes
    let trashed = trash_workspace(&w.root, &dir).expect("trash");
    assert!(walk(&trashed).iter().all(|f| !f.ends_with(FILE)), "no share in the trash");
    copy_tree(&trashed, &dir);
    fs::remove_file(dir.join(MARK_FILE)).expect("not in a backup");
    let (ws, _) = open_workspace(&dir).expect("open");
    let k = keys(&ws);
    assert_eq!((k.loss, k.confirmed, k.slots.len()), (None, false, 1));
    drop(ws);
    crate::purge_trash(&w.root, 0);
    assert!(!trashed.exists() && custody.exists(), "the workspace lives on");
    let trashed = trash_workspace(&w.root, &dir).expect("delete");
    assert!(custody.exists(), "recoverable with its workspace");
    crate::purge_trash(&w.root, 0);
    assert!(!trashed.exists() && !custody.exists());
}

#[test]
fn a_workspace_without_one_gets_no_files() {
    let w = make();
    assert_eq!(held(&w.ws), []);
    assert!(!w.ws.dao_dir().expect("dir").exists() && !mark(&w.ws).exists());
    // a planted link is not followed
    let victim = w.root.join("victim");
    fs::create_dir_all(&victim).expect("dir");
    std::os::unix::fs::symlink(&victim, w.ws.dao_dir().expect("dir")).expect("link");
    assert!(w.ws.step(R[0], 1, b"step").is_err());
    assert_eq!(fs::read_dir(&victim).expect("dir").count(), 0);
}

#[test]
fn the_writer_thread_serves_the_store() {
    let w = make();
    let s = crate::start_writer(w.ws);
    let secret = |b: &[u8]| Zeroizing::new(b.to_vec());
    s.put_dao_step_blocking(R[0], 1, None, DaoStage::Dealing, secret(b"step")).expect("step");
    let over = Some(dao_step_digest(b"step"));
    for stage in [DaoStage::Fixed(T), DaoStage::Held(T)] {
        s.put_dao_step_blocking(R[0], 1, over, stage, secret(b"step")).expect("step");
    }
    s.settle_dao_recovery_blocking(0).expect("nothing to settle");
    s.finish_dao_key_blocking(R[0], over, secret(b"share")).expect("final");
    s.pin_dao_statement_blocking(pin(7, 1, 1)).expect("pin");
    let k = s.load_dao_keys_blocking().expect("load");
    assert_eq!((k.slots.len(), k.pins), (1, vec![pin(7, 1, 1)]));
    assert!(s.end_dao_run_blocking(R[0], false).is_err());
    assert!(s.accept_dao_key_loss_blocking(vec![], 0).is_err());
    let after = s.clone();
    s.close(None);
    assert!(after.put_dao_step_blocking(R[1], 1, None, DaoStage::Dealing, secret(b"step")).is_err());
}

#[test]
fn an_open_recovery_is_told_until_it_is_settled() {
    let w = make();
    w.ws.step(R[0], 1, b"early").expect("step");
    fs::remove_file(mark(&w.ws)).expect("restore");
    for _ in 0..3 {
        assert!(!keys(&w.ws).confirmed, "a new mark settles nothing");
    }
    for (run, bytes) in [(R[0], b"early".as_slice()), (R[0], b"more"), (R[1], b"new")] {
        assert!(w.ws.step(run, 1, bytes).is_err(), "nothing is dealt before");
    }
    w.ws.settle_dao_recovery(0).expect("settle");
    let k = keys(&w.ws);
    assert!(k.confirmed && k.lost && k.slots.is_empty());
    assert_eq!(k.ended, [(R[0], 1)]);
    assert!(w.ws.step(R[0], 1, b"early").is_err());
    w.ws.step(R[1], 1, b"new").expect("a new run");
    w.ws.settle_dao_recovery(0).expect("nothing to settle");
    assert_eq!(held(&w.ws).len(), 1);
}

#[test]
fn a_settled_recovery_keeps_what_had_its_transcript() {
    let w = with_keys(&[1]);
    for r in [R[1], R[2]] {
        w.ws.step(r, 2, b"step").expect("step");
    }
    w.ws.hold(R[1]).expect("held");
    fs::remove_file(mark(&w.ws)).expect("restore");
    // before anything was loaded, too
    w.ws.step(R[1], 2, b"collected").expect("a later stage goes on");
    w.ws.settle_dao_recovery(0).expect("settle");
    assert_eq!(held(&w.ws), [slot(0, true, b"share"), slot(1, false, b"collected")]);
    w.ws.finish(R[1], b"share").expect("final");
    assert!(!keys(&w.ws).lost);
}

/// The file is from before key 1 was final and its mark is gone: only the chain
/// can say so.
#[test]
fn a_settled_recovery_takes_the_chains_newest_key() {
    let w = make();
    w.ws.step(R[0], 1, b"step").expect("step");
    w.ws.hold(R[0]).expect("held");
    fs::remove_file(mark(&w.ws)).expect("restore");
    w.ws.settle_dao_recovery(1).expect("settle");
    assert!(w.ws.step(R[1], 1, b"new").is_err(), "key 1 is final");
    w.ws.finish(R[0], b"share").expect("its share is here");
    assert!(keys(&w.ws).lost, "no new key is final");
    let pin = |generation| w.ws.pin_dao_statement(&DaoPin { reference: [5; 32], generation, digest: [6; 32] });
    assert!(pin(1).is_err(), "it may have signed there");
    w.ws.step(R[1], 2, b"new").expect("the next generation");
    w.ws.finish(R[1], b"share").expect("final");
    assert!(!keys(&w.ws).lost);
    pin(2).expect("nothing is forgotten here");
}

#[test]
fn a_step_replaces_only_the_one_it_names() {
    let w = make();
    w.ws.step(R[0], 1, b"one").expect("step");
    w.ws.step(R[0], 1, b"two").expect("step");
    let put = |over: Option<&[u8]>, stage, bytes: &[u8]| {
        w.ws.put_dao_step(R[0], 1, over.map(dao_step_digest), stage, bytes)
    };
    use DaoStage::{Dealing, Fixed, Held};
    for over in [None, Some(b"one".as_slice())] {
        assert!(put(over, Dealing, b"one").is_err(), "a run went backwards");
    }
    put(None, Dealing, b"two").expect("held already");
    assert!(put(Some(b"two"), Held(T), b"held").is_err(), "a stage left out");
    put(Some(b"two"), Fixed(T), b"fixed").expect("the next stage");
    put(Some(b"fixed"), Fixed(T), b"collected").expect("the same one");
    for stage in [Dealing, Fixed(R[1]), Held(R[1])] {
        assert!(put(Some(b"collected"), stage, b"x").is_err(), "{stage:?}");
    }
    assert!(w.ws.finish_dao_key(R[0], Some(dao_step_digest(b"collected")), b"share").is_err(), "not complete");
    put(Some(b"collected"), Held(T), b"held").expect("the last stage");
    put(Some(b"held"), Held(T), b"attested").expect("frames beside it");
    for stage in [Dealing, Fixed(T), Held(R[1])] {
        assert!(put(Some(b"attested"), stage, b"x").is_err(), "{stage:?}");
    }
    assert_eq!(held(&w.ws), [slot(0, false, b"attested")]);
    for over in [None, Some(dao_step_digest(b"held"))] {
        assert!(w.ws.finish_dao_key(R[0], over, b"share").is_err());
    }
    w.ws.finish_dao_key(R[0], Some(dao_step_digest(b"attested")), b"share").expect("final");
    assert!(put(Some(b"share"), Held(T), b"x").is_err());
    // a run starts at its start
    for (over, stage) in [(None, Fixed(T)), (Some(T), Dealing)] {
        assert!(w.ws.put_dao_step(R[1], 2, over, stage, b"x").is_err(), "{stage:?}");
    }
}

#[test]
fn finishing_a_final_key_again_changes_nothing() {
    let w = with_keys(&[1]);
    let copy = fs::read(file(&w.ws)).expect("copy");
    w.ws.step(R[1], 2, b"step").expect("step");
    fs::write(file(&w.ws), copy).expect("roll back");
    w.ws.accept_dao_key_loss(&[R[0]], 0).expect("accept");
    let before = fs::read(file(&w.ws)).expect("file");
    w.ws.finish(R[0], b"share").expect("again");
    assert!(keys(&w.ws).lost, "no new key is final");
    assert_eq!(fs::read(file(&w.ws)).expect("file"), before);
}

fn lost_files(ws: &OpenedWorkspace) -> Vec<PathBuf> {
    ws.lost_files().expect("dir").into_iter().map(|(_, p)| p).collect()
}

#[test]
fn a_left_over_lost_file_goes_at_load_and_hides_no_later_loss() {
    let w = with_keys(&[1]);
    let left = w.ws.dao_dir().expect("dir").join("shares.lost");
    fs::write(&left, b"stale").expect("crash");
    fs::write(file(&w.ws), b"the new loss").expect("damage");
    w.ws.accept_dao_key_loss(&[], 0).expect("accept");
    let kept: Vec<_> = lost_files(&w.ws).iter().map(|p| fs::read(p).expect("lost")).collect();
    assert!(kept.contains(&b"the new loss".to_vec()), "{} kept", kept.len());

    let w = with_keys(&[1]);
    fs::write(w.ws.dao_dir().expect("dir").join("shares.lost"), b"stale").expect("crash");
    assert_eq!(held(&w.ws).len(), 1);
    assert!(lost_files(&w.ws).is_empty());
}

#[test]
fn a_huge_file_is_kept_up_to_the_bound() {
    let w = with_keys(&[1]);
    let huge = 3 * u64::try_from(FILE_CAP).expect("cap");
    OpenOptions::new().write(true).open(file(&w.ws)).expect("open").set_len(huge).expect("sparse");
    w.ws.accept_dao_key_loss(&[], 0).expect("accept");
    let kept = lost_files(&w.ws);
    assert_eq!(kept.len(), 1);
    assert!(fs::metadata(&kept[0]).expect("lost").len() <= u64::try_from(FILE_CAP).expect("cap"));
}

#[test]
fn no_link_is_followed() {
    use std::os::unix::fs::symlink;
    let w = with_keys(&[1]);
    let dir = w.ws.dao_dir().expect("dir");
    let victim = w.root.join("victim");
    let untouched = |what: &str| assert_eq!(fs::read(&victim).expect("victim"), b"another's", "{what}");
    fs::write(&victim, b"another's").expect("victim");
    // where a lost file is erased
    symlink(&victim, dir.join("shares.lost")).expect("link");
    w.ws.step(R[1], 2, b"step").expect("step");
    untouched("erased");
    assert!(lost_files(&w.ws).is_empty());
    // where it is copied to
    symlink(&victim, dir.join("shares.lost.part")).expect("link");
    fs::write(file(&w.ws), b"damaged").expect("damage");
    w.ws.accept_dao_key_loss(&[], 0).expect("accept");
    untouched("written");
    // and the store itself
    fs::write(&victim, fs::read(file(&w.ws)).expect("file")).expect("victim");
    fs::remove_file(file(&w.ws)).expect("remove");
    symlink(&victim, file(&w.ws)).expect("link");
    assert_eq!(keys(&w.ws).loss, Some(DaoKeyLoss::Damaged));
}

#[test]
fn a_slot_has_its_size_and_a_run_one_place() {
    let slot = |bytes: Vec<u8>| DaoSlot { run: R[0], generation: 1, is_final: false, stage: DaoStage::Dealing, bytes: bytes.into() };
    let reads = |j: Journal| Journal::decode(&j.encode()).is_some();
    let with = |bytes| Journal { slots: vec![slot(bytes)], ..Journal::default() };
    assert!(reads(with(vec![1; SLOT_MAX])));
    assert!(!reads(with(Vec::new())));
    assert!(!reads(with(vec![1; SLOT_MAX + 1])));
    assert!(!reads(Journal { ended: vec![(R[0], 1)], ..with(vec![1]) }), "ended and held");
    assert!(!reads(Journal { ended: vec![(R[0], 1), (R[0], 2)], ..Journal::default() }), "ended twice");
}

#[test]
fn a_slot_prints_no_secret() {
    let s = DaoSlot { run: R[0], generation: 1, is_final: false, stage: DaoStage::Dealing, bytes: vec![201; 9].into() };
    assert!(!format!("{:?} {s:?}", s.bytes).contains("201"));
    assert!(std::mem::needs_drop::<DaoSecret>());
}
