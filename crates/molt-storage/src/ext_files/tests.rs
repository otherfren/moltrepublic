use super::*;
use crate::sealing::{seal_at_rest, unseal_at_rest};
use crate::{create_workspace, open_workspace, seed_entropy, trash_workspace};
use molt_core::{EventEnvelope, WorkspaceEvent};
use std::path::PathBuf;

const B: Book = Book::Consulate;

pub(crate) struct Ws {
    pub(crate) _tmp: tempfile::TempDir,
    root: PathBuf,
    phrase: String,
    pub(crate) ws: OpenedWorkspace,
}

pub(crate) fn make() -> Ws {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");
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

fn h(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn index(records: &[u8], body: &[u8]) -> ExtIndex {
    ExtIndex { records: records.iter().map(|n| h(*n)).collect(), body: body.to_vec() }
}

fn put(records: &[u8], all: &[u8], body: &[u8]) -> ExtChange {
    ExtChange {
        put: records.iter().map(|n| (h(*n), format!("record {n}").into_bytes())).collect(),
        index: index(all, body),
        ..ExtChange::default()
    }
}

fn path(ws: &OpenedWorkspace, file: &str) -> PathBuf {
    ws.dir().join("consulate").join(file)
}

fn record_path(ws: &OpenedWorkspace, n: u8) -> PathBuf {
    path(ws, &format!("{}.bin", h(n)))
}

fn load(ws: &OpenedWorkspace) -> ExtIndex {
    let l = ws.load_ext(B).expect("load");
    assert_eq!(l.missing, Vec::<String>::new());
    l.index.expect("an index")
}

#[test]
fn index_bytes_are_pinned() {
    let mut want = vec![17, 0, 0, 0];
    want.extend_from_slice(b"molt-ext-index-v1");
    want.extend_from_slice(&[2, 0, 0, 0]);
    want.extend_from_slice(&[1; 32]);
    want.extend_from_slice(&[2; 32]);
    want.extend_from_slice(b"body");
    let i = index(&[2, 1], b"body");
    assert_eq!(encode_index(&i).expect("encodes"), want);
    assert_eq!(decode_index(&want), Some(i));
    for cut in 0..want.len() - 4 {
        assert_eq!(decode_index(&want[..cut]), None, "{cut}");
    }
    let mut huge = want[..21].to_vec();
    huge.extend_from_slice(&[0xff; 40]);
    assert_eq!(decode_index(&huge), None);
}

#[test]
fn records_reopen_sealed() {
    let w = make();
    assert_eq!(w.ws.load_ext(B).expect("load"), ExtLoaded::default());
    assert_eq!(w.ws.read_ext_record(B, &h(1)).expect("read"), None);
    w.ws.apply_ext(B, &put(&[1, 2], &[1, 2], b"the body")).expect("apply");
    w.ws.write_ext_keys(B, b"the secret").expect("keys");
    for f in fs::read_dir(w.ws.dir().join("consulate")).expect("dir") {
        let raw = fs::read(f.expect("entry").path()).expect("raw");
        for plain in [&b"record"[..], b"the body", b"the secret"] {
            assert!(!raw.windows(plain.len()).any(|x| x == plain), "sealed");
        }
    }
    let dir = w.ws.dir().to_path_buf();
    drop(w.ws);
    let (ws, _) = open_workspace(&dir).expect("open");
    assert_eq!(load(&ws), index(&[1, 2], b"the body"));
    assert_eq!(ws.read_ext_record(B, &h(2)).expect("read").as_deref(), Some(&b"record 2"[..]));
    assert_eq!(ws.read_ext_keys(B).expect("read").expect("there").as_slice(), b"the secret");
    ws.write_ext_keys(B, b"").expect("erase");
    assert!(!path(&ws, KEYS_FILE).exists());
    assert_eq!(ws.read_ext_keys(B).expect("read"), None);
}

#[test]
fn a_renamed_record_does_not_open() {
    let w = make();
    w.ws.apply_ext(B, &put(&[1, 2], &[1, 2], b"")).expect("apply");
    fs::copy(record_path(&w.ws, 1), record_path(&w.ws, 2)).expect("copy");
    assert!(w.ws.read_ext_record(B, &h(2)).is_err());
    assert!(w.ws.read_ext_record(B, &h(1)).is_ok());
    fs::copy(record_path(&w.ws, 1), path(&w.ws, INDEX_FILE)).expect("copy");
    assert!(w.ws.load_ext(B).is_err());
    for bad in ["../../manifest", "AB", "", &h(1).replace('0', "O")] {
        assert!(w.ws.read_ext_record(B, bad).is_err(), "{bad}");
    }
}

#[test]
fn a_torn_write_leaves_the_old_file() {
    let w = make();
    w.ws.apply_ext(B, &put(&[1], &[1], b"old")).expect("apply");
    w.ws.write_ext_keys(B, b"old keys").expect("keys");
    // the crash hits between the first bytes and the rename
    let tmp = w.ws.dir().join("tmp");
    let half = fs::read(path(&w.ws, INDEX_FILE)).expect("raw")[..40].to_vec();
    let torn = ["consulate_index.state".to_string(), "consulate_keys.state".to_string(), format!("consulate_{}.bin", h(2))];
    for f in &torn {
        fs::write(tmp.join(f), &half).expect("torn");
    }
    fs::write(tmp.join("chain.state"), b"not ours").expect("other");
    assert_eq!(load(&w.ws), index(&[1], b"old"));
    assert_eq!(w.ws.read_ext_keys(B).expect("read").expect("there").as_slice(), b"old keys");
    assert!(torn.iter().all(|f| !tmp.join(f).exists()), "swept");
    assert!(tmp.join("chain.state").exists());
}

#[test]
fn a_file_over_its_bound_is_refused_unread() {
    let w = make();
    w.ws.apply_ext(B, &put(&[1], &[1], b"")).expect("apply");
    w.ws.write_ext_keys(B, b"k").expect("keys");
    // sparse: reading one whole would take the memory
    let grow = |p: &Path| {
        fs::OpenOptions::new().write(true).open(p).expect("open").set_len(1 << 40).expect("sparse");
    };
    grow(&record_path(&w.ws, 1));
    assert!(w.ws.read_ext_record(B, &h(1)).is_err());
    grow(&path(&w.ws, KEYS_FILE));
    assert!(w.ws.read_ext_keys(B).is_err());
    grow(&path(&w.ws, INDEX_FILE));
    assert!(w.ws.load_ext(B).is_err());
    assert!(record_path(&w.ws, 1).exists(), "a damaged index removes nothing");
}

#[test]
fn nothing_over_a_bound_is_written() {
    let w = make();
    w.ws.apply_ext(B, &put(&[1], &[1], b"old")).expect("apply");
    let largest = ExtChange { put: vec![(h(2), vec![7; RECORD_MAX])], index: index(&[1, 2], b"two"), drop: vec![], ..ExtChange::default() };
    w.ws.apply_ext(B, &largest).expect("the largest record");
    assert_eq!(w.ws.read_ext_record(B, &h(2)).expect("read").map(|b| b.len()), Some(RECORD_MAX));
    let cap = usize::try_from(INDEX_CAP).expect("fits");
    let bad = [
        ExtChange { put: vec![(h(3), vec![7; RECORD_MAX + 1])], index: index(&[1, 2, 3], b""), drop: vec![], ..ExtChange::default() },
        ExtChange { put: vec![(h(3), vec![7])], index: index(&[1, 2, 3], &vec![0; cap]), drop: vec![], ..ExtChange::default() },
        ExtChange { put: vec![(h(3), vec![7])], index: index(&[1, 2], b""), drop: vec![], ..ExtChange::default() },
        ExtChange { put: vec![], index: index(&[1, 2], b""), drop: vec![h(1)], ..ExtChange::default() },
        ExtChange { put: vec![], index: index(&[2], b""), drop: vec!["../x".to_string()], ..ExtChange::default() },
        ExtChange {
            put: vec![],
            index: ExtIndex { records: ["x".to_string()].into(), body: vec![] },
            ..ExtChange::default()
        },
        // nor may the other index take what is wrong
        ExtChange { index: index(&[1, 2], b""), later: ExtIndex { records: ["x".to_string()].into(), body: vec![] }, ..ExtChange::default() },
        ExtChange { put: vec![(h(3), vec![7])], index: index(&[1, 2], b""), later: index(&[3], &vec![0; cap]), ..ExtChange::default() },
        ExtChange { index: index(&[1], b""), later: index(&[2], b""), drop: vec![h(2)], ..ExtChange::default() },
    ];
    for c in &bad {
        assert!(w.ws.apply_ext(B, c).is_err());
        assert!(!record_path(&w.ws, 3).exists());
        assert_eq!(load(&w.ws), index(&[1, 2], b"two"));
    }
    assert!(w.ws.write_ext_keys(B, &vec![0; cap]).is_err());
}

#[test]
fn deleting_removes_the_files() {
    let w = make();
    w.ws.apply_ext(B, &put(&[1, 2, 3], &[1, 2, 3], b"")).expect("apply");
    let c = ExtChange { put: vec![], index: index(&[2], b"tombstone"), drop: vec![h(1), h(3), h(9)], ..ExtChange::default() };
    w.ws.apply_ext(B, &c).expect("delete");
    assert!(!record_path(&w.ws, 1).exists() && !record_path(&w.ws, 3).exists());
    assert_eq!(load(&w.ws), index(&[2], b"tombstone"));
}

#[test]
fn a_crash_between_the_files_leaves_no_orphan_and_a_good_index() {
    let w = make();
    w.ws.apply_ext(B, &put(&[1, 2], &[1, 2], b"one")).expect("apply");
    // adding: the record is there, the index does not list it yet
    w.ws.put_ext_record(B, "", &h(3), b"late").expect("record");
    assert_eq!(load(&w.ws), index(&[1, 2], b"one"));
    assert!(!record_path(&w.ws, 3).exists());
    // deleting: the index no longer lists it, the file is still there
    w.ws.put_ext_index(&index_rel(B, ""), &encode_index(&index(&[2], b"two")).expect("encodes")).expect("index");
    assert!(record_path(&w.ws, 1).exists());
    assert_eq!(load(&w.ws), index(&[2], b"two"));
    assert!(!record_path(&w.ws, 1).exists() && record_path(&w.ws, 2).exists());
    // the first record of all: no index yet
    fs::remove_file(path(&w.ws, INDEX_FILE)).expect("no index");
    assert_eq!(w.ws.load_ext(B).expect("load"), ExtLoaded::default());
    assert!(!record_path(&w.ws, 2).exists());
}

#[test]
fn a_lost_record_is_named_and_a_damaged_index_can_be_reset() {
    let w = make();
    w.ws.apply_ext(B, &put(&[1, 2], &[1, 2], b"")).expect("apply");
    w.ws.write_ext_keys(B, b"k").expect("keys");
    fs::remove_file(record_path(&w.ws, 1)).expect("lost");
    assert_eq!(w.ws.load_ext(B).expect("load").missing, [h(1)]);
    let mut raw = fs::read(path(&w.ws, INDEX_FILE)).expect("raw");
    raw.truncate(raw.len() - 1);
    fs::write(path(&w.ws, INDEX_FILE), &raw).expect("damage");
    assert!(w.ws.load_ext(B).is_err());
    w.ws.reset_ext(B).expect("reset");
    assert_eq!(w.ws.load_ext(B).expect("load"), ExtLoaded::default());
    assert!(!record_path(&w.ws, 2).exists());
    assert!(w.ws.read_ext_keys(B).expect("read").is_some(), "the keys stay");
}

#[test]
fn a_planted_link_is_not_followed() {
    let w = make();
    let other = w.root.join("other");
    fs::create_dir_all(&other).expect("dir");
    let victim = other.join(format!("{}.bin", h(1)));
    fs::write(&victim, b"keep").expect("victim");
    std::os::unix::fs::symlink(&other, w.ws.dir().join("consulate")).expect("link");
    assert!(w.ws.load_ext(B).is_err());
    assert!(w.ws.reset_ext(B).is_err());
    assert_eq!(fs::read(&victim).expect("victim"), b"keep");
}

#[test]
fn seal_unseal_and_delete_cover_the_folder() {
    let w = make();
    w.ws.apply_ext(B, &put(&[1], &[1], b"body")).expect("apply");
    w.ws.write_ext_keys(B, b"secret").expect("keys");
    fs::write(w.ws.dir().join("tmp").join("consulate_keys.state"), b"torn").expect("torn");
    let dir = w.ws.dir().to_path_buf();
    drop(w.ws);
    seal_at_rest(&dir, &w.phrase).expect("seal");
    assert!(open_workspace(&dir).is_err());
    assert!(!dir.join("tmp").join("consulate_keys.state").exists());
    for f in fs::read_dir(dir.join("consulate")).expect("dir") {
        let raw = fs::read(f.expect("entry").path()).expect("raw");
        assert!(!raw.windows(6).any(|x| x == b"record" || x == b"secret"));
    }
    unseal_at_rest(&w.root, &dir, &w.phrase).expect("unseal");
    let (ws, _) = open_workspace(&dir).expect("open");
    assert_eq!(load(&ws), index(&[1], b"body"));
    assert_eq!(ws.read_ext_keys(B).expect("read").expect("there").as_slice(), b"secret");
    drop(ws);
    let trash = trash_workspace(&w.root, &dir).expect("trash");
    assert!(!dir.exists() && trash.join("consulate").join(INDEX_FILE).exists());
    crate::purge_trash(&w.root, 0);
    assert!(!trash.exists());
}

#[tokio::test]
async fn the_writer_thread_serves_the_store() {
    let w = make();
    let dir = w.ws.dir().to_path_buf();
    let s = crate::start_writer(w.ws);
    s.apply_ext_blocking(B, put(&[1], &[1], b"body")).expect("apply");
    s.persist_ext_keys_blocking(B, Zeroizing::new(b"k".to_vec())).expect("keys");
    assert_eq!(s.load_ext_blocking(B).expect("load").index, Some(index(&[1], b"body")));
    assert_eq!(s.load_ext_record(B, &h(1)).await.expect("read").as_deref(), Some(&b"record 1"[..]));
    assert_eq!(s.load_ext_record(B, &h(2)).await.expect("read"), None);
    assert_eq!(s.load_ext_record_blocking(B, &h(1)).expect("read").as_deref(), Some(&b"record 1"[..]));
    assert_eq!(s.load_ext_record_blocking(B, &h(2)).expect("read"), None);
    assert!(s.load_ext_keys_blocking(B).expect("read").is_some());
    s.reset_ext_blocking(B).expect("reset");
    assert_eq!(s.load_ext_blocking(B).expect("load"), ExtLoaded::default());
    let after = s.clone();
    s.close(None);
    assert!(after.apply_ext_blocking(B, ExtChange::default()).is_err());
    assert!(!dir.join("consulate").join(INDEX_FILE).exists());
}

/// After the rename a restart reads the new file: that is no refusal.
#[test]
fn a_checks_write_is_refused_only_while_the_old_file_stands() {
    let w = make();
    assert_eq!(w.ws.read_ext_checks(B).expect("read"), None);
    w.ws.write_ext_checks(B, b"one").expect("written");
    crate::FAIL_SYNC.with(|f| f.set(true));
    w.ws.write_ext_checks(B, b"two").expect("in place");
    assert_eq!(w.ws.read_ext_checks(B).expect("read").as_deref(), Some(&b"two"[..]));
    let tmp = w.ws.dir().join("tmp");
    fs::remove_dir_all(&tmp).expect("gone");
    fs::write(&tmp, b"").expect("no folder");
    assert!(w.ws.write_ext_checks(B, b"three").is_err());
    assert_eq!(w.ws.read_ext_checks(B).expect("read").as_deref(), Some(&b"two"[..]));
    fs::remove_file(&tmp).expect("gone");
    // a damaged index takes the store, not the check's word
    w.ws.reset_ext(B).expect("reset");
    assert!(w.ws.read_ext_checks(B).expect("read").is_some());
}

/// v0.2.1 lists none of it, removes what it does not list, and leaves it; the
/// next build finds all of it.
#[test]
fn an_older_build_leaves_what_it_cannot_read() {
    let w = make();
    let both = ExtChange {
        put: vec![(h(1), b"one".to_vec()), (h(2), b"two".to_vec())],
        index: index(&[1], b"old"),
        later: index(&[2], b"new"),
        ..ExtChange::default()
    };
    w.ws.apply_ext(B, &both).expect("apply");
    let l = w.ws.load_ext(B).expect("load");
    assert_eq!((l.index, l.later, l.missing.len()), (Some(index(&[1], b"old")), vec![index(&[2], b"new")], 0));
    w.ws.__apply_ext_as_v021(B, &index(&[], b"older")).expect("apply");
    let l = w.ws.load_ext(B).expect("load");
    assert_eq!((l.index, l.later, l.missing.len()), (Some(index(&[], b"older")), vec![index(&[2], b"new")], 0));
    assert_eq!(w.ws.read_ext_record(B, &h(1)).expect("read"), None);
    assert_eq!(w.ws.read_ext_record(B, &h(2)).expect("read").as_deref(), Some(&b"two"[..]));
    // a damaged one costs nothing else
    fs::write(path(&w.ws, "later/index.state"), b"torn").expect("tear");
    let l = w.ws.load_ext(B).expect("load");
    assert_eq!((l.index, l.later, l.later_lost), (Some(index(&[], b"older")), vec![], true));
    assert_eq!(w.ws.read_ext_record(B, &h(2)).expect("read"), None);
    // gone with the last of it, and with a reset
    w.ws.apply_ext(B, &both).expect("apply");
    let less = ExtChange { index: index(&[1], b"old"), drop: vec![h(2)], ..ExtChange::default() };
    w.ws.apply_ext(B, &less).expect("apply");
    assert!(!path(&w.ws, "later/index.state").exists() && !path(&w.ws, &format!("later/{}.bin", h(2))).exists());
    w.ws.apply_ext(B, &both).expect("apply");
    w.ws.reset_ext(B).expect("reset");
    assert_eq!(w.ws.load_ext(B).expect("load"), ExtLoaded::default());
    assert!(!path(&w.ws, &format!("later/{}.bin", h(2))).exists());
}

/// A record goes along when its root changes the part, and a crash at any
/// moment leaves it in one of them.
#[test]
fn a_record_changes_the_part() {
    let w = make();
    let (first, later) = (
        |n: &[u8]| ExtChange { index: index(n, b"i"), ..ExtChange::default() },
        |n: &[u8], l: &[u8]| ExtChange { index: index(n, b"i"), later: index(l, b"l"), ..ExtChange::default() },
    );
    let all = |w: &Ws, what: &str| {
        let l = w.ws.load_ext(B).expect("load");
        assert_eq!((l.missing.len(), l.later_lost), (0, false), "{what}");
        for n in [1, 2] {
            assert_eq!(w.ws.read_ext_record(B, &h(n)).expect("read"), Some(format!("record {n}").into_bytes()), "{what}");
        }
        l
    };
    w.ws.apply_ext(B, &put(&[1, 2], &[1, 2], b"i")).expect("apply");
    for i in 0..4 {
        let to_later = i % 2 == 0;
        w.ws.apply_ext(B, &if to_later { later(&[1], &[2]) } else { first(&[1, 2]) }).expect("apply");
        let l = all(&w, "moved");
        assert_eq!((l.index, l.later), (Some(index(if to_later { &[1] } else { &[1, 2] }, b"i")), if to_later { vec![index(&[2], b"l")] } else { vec![] }));
        assert_eq!((record_path(&w.ws, 2).exists(), path(&w.ws, &format!("later/{}.bin", h(2))).exists()), (!to_later, to_later));
    }
    // each file of a step is the last one written before a crash
    let after = |keep: usize, from: &ExtChange, to: &ExtChange| {
        let w = make();
        w.ws.apply_ext(B, &put(&[1, 2], &[1, 2], b"i")).expect("apply");
        w.ws.apply_ext(B, from).expect("apply");
        let was = w.ws.read_ext_index(&index_rel(B, LATER)).expect("read");
        drop(w.ws.move_ext_records(B, to, was.as_ref()).expect("moved"));
        let beside = encode_index(&to.later).expect("encodes");
        if to.later != ExtIndex::default() {
            w.ws.put_ext_index(&next_rel(B), &beside).expect("next");
        }
        if keep > 0 {
            w.ws.put_ext_index(&index_rel(B, ""), &encode_index(&to.index).expect("encodes")).expect("first");
        }
        let l = all(&w, "crashed");
        let named: BTreeSet<_> = l.index.iter().chain(&l.later).flat_map(|i| i.records.clone()).collect();
        assert_eq!(named, [h(1), h(2)].into());
        w.ws.apply_ext(B, to).expect("apply");
        let l = all(&w, "again");
        assert_eq!((l.index, l.later.len()), (Some(to.index.clone()), usize::from(to.later != ExtIndex::default())));
    };
    for keep in [0, 1] {
        after(keep, &first(&[1, 2]), &later(&[1], &[2]));
        after(keep, &later(&[1], &[2]), &first(&[1, 2]));
        after(keep, &later(&[1], &[2]), &later(&[2], &[1]));
    }
}
