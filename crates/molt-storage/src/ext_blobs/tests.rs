use super::*;
use crate::ext_files::tests::make;
use crate::{open_workspace, start_writer};

const B: Book = Book::Consulate;

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// `n` bytes no two pieces share.
fn bytes(n: usize) -> Vec<u8> {
    (0..n).map(|i| u8::try_from((i / 251 + i) % 256).expect("a byte")).collect()
}

fn size(b: &[u8]) -> u64 {
    u64::try_from(b.len()).expect("fits")
}

fn fill(part: &mut BlobPart, b: &[u8], pieces: &[u32]) {
    for i in pieces {
        let at = usize::try_from(*i).expect("fits") * BLOB_PIECE;
        part.put(*i, &b[at..b.len().min(at + BLOB_PIECE)]).expect("put");
    }
}

fn all(r: &mut BlobReader) -> Vec<u8> {
    let mut out = Vec::new();
    r.read_to_end(&mut out).expect("read");
    out
}

fn is(e: &io::Error, kind: ErrorKind) -> bool {
    e.kind() == kind
}

/// Bytes come in at any cut, lie sealed, and come out as they were.
#[test]
fn a_file_goes_in_and_out_and_lies_sealed() {
    let w = make();
    let dir = w.ws.dir().join("consulate/files");
    let s = start_writer(w.ws);
    let blobs = s.ext_blobs(B);
    for n in [1, BLOB_PIECE - 1, BLOB_PIECE, BLOB_PIECE + 1, 3 * BLOB_PIECE, 200_001] {
        let b = bytes(n);
        let mut writer = blobs.stage(size(&b)).expect("stage");
        for cut in b.chunks(7_919) {
            writer.push(cut).expect("push");
        }
        assert!(!blobs.list().expect("list").contains_key(&sha(&b)));
        let staged = writer.finish().expect("finish");
        assert_eq!((staged.sha256.clone(), staged.size), (sha(&b), size(&b)));
        let name = staged.keep("key a").expect("keep");
        assert_eq!(name, blobs.name("key a", &sha(&b), size(&b)));
        assert!(blobs.list().expect("list")[&name].whole);
        assert_eq!(all(&mut blobs.read(&name, &sha(&b), size(&b)).expect("open")), b);
    }
    for f in fs::read_dir(&dir).expect("dir").flatten() {
        let raw = fs::read(f.path()).expect("raw");
        assert!(!raw.windows(12).any(|x| x == &bytes(12)[..]), "sealed");
        assert!(!f.file_name().to_string_lossy().contains(&sha(&bytes(1))), "the name says nothing");
    }
    assert_ne!(blobs.name("key a", &sha(b"x"), 1), blobs.name("key b", &sha(b"x"), 1));
}

#[test]
fn what_is_not_as_announced_leaves_nothing() {
    let workspace = make();
    let s = start_writer(workspace.ws);
    let blobs = s.ext_blobs(B);
    let mut w = blobs.stage(10).expect("stage");
    assert!(is(&w.push(&[0; 11]).expect_err("longer"), ErrorKind::InvalidData));
    drop(w);
    let mut w = blobs.stage(10).expect("stage");
    w.push(&[0; 9]).expect("push");
    assert!(w.finish().is_err(), "shorter");
    let mut w = blobs.stage(10).expect("stage");
    w.push(&[0; 10]).expect("push");
    drop(w.finish().expect("whole, but nobody keeps it"));
    assert!(blobs.stage(0).is_err());
    assert_eq!(fs::read_dir(blobs.dir()).expect("dir").count(), 0);
}

/// A restart finds the pieces that are whole; a torn one is missing.
#[test]
fn an_unfinished_file_goes_on_after_a_restart() {
    let w = make();
    let (dir, b) = (w.ws.dir().to_path_buf(), bytes(5 * BLOB_PIECE + 17));
    let s = start_writer(w.ws);
    let blobs = s.ext_blobs(B);
    let name = blobs.name("g", &sha(&b), size(&b));
    let mut part = blobs.resume(&name, &sha(&b), size(&b)).expect("begin");
    assert_eq!(part.held().expect("held"), Vec::<u32>::new());
    fill(&mut part, &b, &[4, 0, 2]);
    assert!(is(&blobs.resume(&name, &sha(&b), size(&b)).err().expect("one writer"), ErrorKind::WouldBlock));
    drop((part, blobs));
    s.close(None);
    let path = dir.join(format!("consulate/files/{name}.part"));
    let mut f = OpenOptions::new().write(true).open(&path).expect("open");
    f.seek(SeekFrom::Start(HEAD_LEN + 2 * SLOT_LEN + 900)).expect("seek");
    f.write_all(b"torn").expect("tear");
    let s = start_writer(open_workspace(&dir).expect("open").0);
    let blobs = s.ext_blobs(B);
    assert!(!blobs.list().expect("list")[&name].whole);
    assert!(is(&blobs.read(&name, &sha(&b), size(&b)).err().expect("not whole"), ErrorKind::NotFound));
    let some = |i| blobs.read_some(&name, &sha(&b), size(&b), i);
    assert_eq!(some(4).expect("here"), b[4 * BLOB_PIECE..5 * BLOB_PIECE]);
    assert!(some(1).is_err() && some(2).is_err() && some(6).is_err() && blobs.read_some(&name, &sha(b"x"), size(&b), 4).is_err());
    let mut part = blobs.resume(&name, &sha(&b), size(&b)).expect("resume");
    assert_eq!(part.held().expect("held"), [0, 4]);
    assert!(part.digest().is_err());
    fill(&mut part, &b, &[1, 2, 3, 5]);
    part.finish().expect("whole");
    assert_eq!(all(&mut blobs.read(&name, &sha(&b), size(&b)).expect("open")), b);
}

#[test]
fn another_content_is_not_kept() {
    let workspace = make();
    let s = start_writer(workspace.ws);
    let blobs = s.ext_blobs(B);
    let b = bytes(100);
    let name = blobs.name("g", &sha(b"other"), 100);
    let mut part = blobs.resume(&name, &sha(b"other"), 100).expect("begin");
    assert!(part.put(0, &b[..99]).is_err(), "wrong length");
    assert!(part.put(1, &b).is_err(), "no such piece");
    fill(&mut part, &b, &[0]);
    assert!(is(&part.finish().expect_err("wrong hash"), ErrorKind::InvalidData));
    assert!(blobs.list().expect("list").is_empty());
}

/// The right file came another way while pieces of a wrong one were gathered.
#[test]
fn a_wrong_file_does_not_take_the_whole_one_along() {
    let workspace = make();
    let s = start_writer(workspace.ws);
    let blobs = s.ext_blobs(B);
    let b = bytes(100);
    let name = blobs.name("g", &sha(&b), 100);
    let mut part = blobs.resume(&name, &sha(&b), 100).expect("begin");
    fill(&mut part, &[7; 100], &[0]);
    let mut up = blobs.stage(100).expect("stage");
    up.push(&b).expect("push");
    up.finish().expect("finish").keep("g").expect("keep");
    assert!(is(&part.finish().expect_err("wrong hash"), ErrorKind::InvalidData));
    assert_eq!(all(&mut blobs.read(&name, &sha(&b), 100).expect("still here")), b);
}

/// What was removed while it was written does not come back, and does not take
/// the place of the next of its name.
#[test]
fn a_removed_file_is_not_finished() {
    let workspace = make();
    let s = start_writer(workspace.ws);
    let blobs = s.ext_blobs(B);
    let b = bytes(50);
    let name = blobs.name("g", &sha(&b), size(&b));
    let mut part = blobs.resume(&name, &sha(&b), 50).expect("begin");
    fill(&mut part, &b, &[0]);
    blobs.remove(&name).expect("remove");
    assert!(is(&blobs.resume(&name, &sha(&b), 50).err().expect("still written"), ErrorKind::WouldBlock));
    assert!(part.finish().is_err());
    assert!(blobs.list().expect("list").is_empty());
    let mut part = blobs.resume(&name, &sha(&b), 50).expect("begin again");
    fill(&mut part, &b, &[0]);
    part.finish().expect("whole");
    blobs.sweep(&BTreeSet::from([name.clone()])).expect("sweep");
    assert!(blobs.list().expect("list")[&name].whole);
    let staging = blobs.stage(5).expect("stage");
    blobs.sweep(&BTreeSet::new()).expect("sweep");
    assert!(blobs.list().expect("list").is_empty());
    assert_eq!(fs::read_dir(blobs.dir()).expect("dir").count(), 1, "one coming in is left alone");
    drop(staging);
}

/// A changed byte, or a file put in the place of another, is found out and gone.
#[test]
fn a_damaged_file_is_found_out() {
    let workspace = make();
    let s = start_writer(workspace.ws);
    let blobs = s.ext_blobs(B);
    let keep = |b: &[u8]| {
        let mut w = blobs.stage(size(b)).expect("stage");
        w.push(b).expect("push");
        w.finish().expect("finish").keep("g").expect("keep")
    };
    let (a, b) = (bytes(BLOB_PIECE + 5), bytes(60));
    let (na, nb) = (keep(&a), keep(&b));
    let mut raw = fs::read(blobs.whole(&na)).expect("raw");
    *raw.last_mut().expect("a byte") ^= 1;
    fs::write(blobs.whole(&na), raw).expect("write");
    let mut r = blobs.read(&na, &sha(&a), size(&a)).expect("the head stands");
    assert_eq!(r.piece(0).expect("piece"), a[..BLOB_PIECE]);
    assert!(is(&r.piece(1).expect_err("damaged"), ErrorKind::InvalidData));
    assert!(!blobs.list().expect("list").contains_key(&na));
    fs::copy(blobs.whole(&nb), blobs.whole(&na)).expect("copy");
    assert!(is(&blobs.read(&na, &sha(&a), size(&a)).err().expect("another"), ErrorKind::InvalidData));
    assert_eq!(blobs.list().expect("list").len(), 1);
}

#[test]
fn a_disk_that_fills_up_keeps_what_was_in() {
    let workspace = make();
    let s = start_writer(workspace.ws);
    let blobs = s.ext_blobs(B);
    let b = bytes(3 * BLOB_PIECE);
    let name = blobs.name("g", &sha(&b), size(&b));
    let mut part = blobs.resume(&name, &sha(&b), size(&b)).expect("begin");
    blobs.__room(Some(SLOT_LEN + 100));
    fill(&mut part, &b, &[0]);
    assert!(part.put(1, &b[BLOB_PIECE..2 * BLOB_PIECE]).is_err());
    assert_eq!(part.held().expect("held"), [0]);
    let mut w = blobs.stage(size(&b));
    assert!(w.is_err() || w.as_mut().is_ok_and(|w| w.push(&b).is_err()));
    drop(w);
    blobs.__room(None);
    fill(&mut part, &b, &[1, 2]);
    part.finish().expect("whole");
    assert_eq!(fs::read_dir(blobs.dir()).expect("dir").count(), 1);
}

/// The records' load leaves them alone; the folder is the user's.
#[test]
fn the_store_passes_them_by() {
    let w = make();
    let dir = w.ws.dir().to_path_buf();
    let s = start_writer(w.ws);
    let blobs = s.ext_blobs(B);
    let mut wr = blobs.stage(4).expect("stage");
    wr.push(b"file").expect("push");
    let name = wr.finish().expect("finish").keep("g").expect("keep");
    s.load_ext_blocking(B).expect("load");
    s.reset_ext_blocking(B).expect("reset");
    assert!(blobs.list().expect("list")[&name].whole);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: PathBuf| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(dir.join("consulate/files")), 0o700);
        assert_eq!(mode(dir.join(format!("consulate/files/{name}.whole"))), 0o600);
    }
}

/// What a fetch began goes once the file came in another way; what somebody
/// writes stays.
#[test]
fn nothing_unfinished_stays_beside_a_whole_file() {
    let workspace = make();
    let s = start_writer(workspace.ws);
    let blobs = s.ext_blobs(B);
    let b = bytes(BLOB_PIECE + 5);
    let name = blobs.name("k", &sha(&b), size(&b));
    let mut part = blobs.resume(&name, &sha(&b), size(&b)).expect("begin");
    fill(&mut part, &b, &[0]);
    let mut w = blobs.stage(size(&b)).expect("stage");
    w.push(&b).expect("push");
    assert_eq!(w.finish().expect("finish").keep("k").expect("keep"), name);
    assert!(blobs.list().expect("list")[&name].whole && blobs.part(&name).exists());
    drop(part);
    assert!(blobs.list().expect("list")[&name].whole);
    assert!(!blobs.part(&name).exists());
}

/// A file is damaged where any byte of it is, and its length is known before.
#[test]
fn a_whole_file_is_verified() {
    use std::os::unix::fs::FileExt;
    let workspace = make();
    let s = start_writer(workspace.ws);
    let blobs = s.ext_blobs(B);
    for n in [1, BLOB_PIECE, 2 * BLOB_PIECE + 5] {
        let b = bytes(n);
        let mut w = blobs.stage(size(&b)).expect("stage");
        w.push(&b).expect("push");
        let name = w.finish().expect("finish").keep("k").expect("keep");
        assert_eq!(blobs.list().expect("list")[&name].disk, blob_disk_len(size(&b)));
        assert!(blobs.verify(&name, &sha(&b), size(&b)).expect("read"));
        let f = OpenOptions::new().write(true).open(blobs.whole(&name)).expect("open");
        f.write_all_at(&[0xAA; 2], blob_disk_len(size(&b)) - 2).expect("write");
        assert!(!blobs.verify(&name, &sha(&b), size(&b)).expect("read"));
        assert!(!blobs.whole(&name).exists());
        assert!(!blobs.verify(&name, &sha(&b), size(&b)).expect("gone"));
    }
}
