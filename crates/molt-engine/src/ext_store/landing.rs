// SPDX-License-Identifier: GPL-3.0-or-later

//! Files whose pieces come over a mailbox (`docs_archive/consulate/external_files.md`,
//! "Between DAOs"). The seat that listens there writes them down as they come
//! and keeps the fetch from the other seats off the file meanwhile. What stays
//! away comes from the others, or the partner is asked.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use molt_daokey::seal::MAX_RANGES;
use molt_net::ext_frames::Hash;
use molt_net::file_plane::{ext_file_key, open_piece, Manifest};
use molt_storage::ext_blobs::{BlobPart, ExtBlobs};

use super::files::{off_actor, FileBook, FileId, Wanted};
use super::shelf::hash_of;

/// Without a piece for so long the other seats are asked.
pub(crate) const QUIET_SECS: u64 = 300;
/// Enclosures that wait for the disk, of all files; more are lost, and asked
/// for again.
const WAITING_MAX: usize = 4;
/// When the pieces of a file made up another one so often, it rests: any seat
/// that knows the keys could have sent them.
const SPOILED_MAX: u32 = 3;
/// How long, the first time and the times after.
const RESTS: [u64; 4] = [900, 3_600, 4 * 3_600, 6 * 3_600];
/// A fetch taken off lets go of its file a moment later.
const RESUMES: u32 = 10;

/// A file's place, its first missing piece and the next one that is here.
pub(crate) type Lacking = (u8, u32, u32);

#[derive(Default)]
struct Seen {
    here: BTreeSet<u32>,
    /// The disk was read: `here` is all there is.
    looked: bool,
    /// The disk failed at the last step: what was known holds no more.
    lost: bool,
    /// It is whole, or was another file.
    end: Option<bool>,
}

/// One file on its way.
#[derive(Default)]
struct Landing {
    part: Arc<Mutex<Option<BlobPart>>>,
    seen: Arc<Mutex<Seen>>,
    held: usize,
    moved_at: u64,
    /// The other seats are asked: the fetch has the file.
    quiet: bool,
}

/// How often the pieces of a file made up another one, and until when it rests.
#[derive(Debug, Clone, Copy, Default)]
struct Spoiled {
    times: u32,
    until: u64,
}

/// How long a file rests after the `times`th time.
fn rest(times: u32) -> u64 {
    let Some(n) = times.checked_sub(SPOILED_MAX) else { return 0 };
    let n = usize::try_from(n).unwrap_or(usize::MAX).min(RESTS.len() - 1);
    RESTS.get(n).copied().unwrap_or_default()
}

/// The files of one store that come this way.
#[derive(Default)]
pub(super) struct Mail {
    files: BTreeMap<FileId, Landing>,
    /// By the files' names on the disk.
    spoiled: BTreeMap<String, Spoiled>,
    /// The disk has not heard of these yet.
    unsaved: bool,
    waiting: Arc<AtomicUsize>,
}

/// One enclosure's place among those that wait for the disk.
struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn look<T>(s: &Mutex<Seen>, f: impl FnOnce(&mut Seen) -> T) -> T {
    f(&mut s.lock().unwrap_or_else(PoisonError::into_inner))
}

impl Mail {
    pub(super) fn has(&self, id: &FileId) -> bool {
        self.files.get(id).is_some_and(|l| !l.quiet)
    }

    /// The pieces of `id` that are here, while they come this way.
    pub(super) fn here(&self, id: &FileId) -> Option<BTreeSet<u32>> {
        let l = self.files.get(id).filter(|l| !l.quiet)?;
        look(&l.seen, |s| s.looked.then(|| s.here.clone()))
    }

    /// `None`: as many wait as may.
    fn place(&self) -> Option<Place> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let place = Place(self.waiting.clone());
        (place.0.load(Ordering::SeqCst) <= WAITING_MAX).then_some(place)
    }

    fn rests(&self, name: &str, clock: u64) -> bool {
        self.spoiled.get(name).is_some_and(|s| clock < s.until)
    }

    fn spoil(&mut self, name: String, clock: u64) {
        let s = self.spoiled.entry(name).or_default();
        s.times = s.times.saturating_add(1);
        s.until = clock.saturating_add(rest(s.times));
        self.unsaved = true;
    }

    /// Takes up what an earlier run noted, by the time as the seats tell it.
    pub(super) fn resume(&mut self, saved: &BTreeMap<String, (u32, u64)>, clock: u64, wall: u64) {
        // a clock set back makes no rest longer
        let left = |times: u32, until: u64| until.saturating_sub(wall).min(rest(times));
        let of = |(name, (times, until)): (&String, &(u32, u64))| (name.clone(), Spoiled { times: *times, until: clock.saturating_add(left(*times, *until)) });
        self.spoiled = saved.iter().map(of).collect();
    }

    /// What the next run has to know, if it changed.
    pub(super) fn spoiled_news(&mut self, clock: u64, wall: u64) -> Option<BTreeMap<String, (u32, u64)>> {
        let of = |(name, s): (&String, &Spoiled)| (name.clone(), (s.times, wall.saturating_add(s.until.saturating_sub(clock))));
        std::mem::take(&mut self.unsaved).then(|| self.spoiled.iter().map(of).collect())
    }
}

/// Writes down what `sealed` holds of the file and finishes it.
fn land(part: &Mutex<Option<BlobPart>>, seen: &Mutex<Seen>, blobs: &ExtBlobs, w: &Wanted, sealed: &[Vec<u8>]) -> std::io::Result<()> {
    let mut part = part.lock().unwrap_or_else(PoisonError::into_inner);
    if look(seen, |s| s.end.is_some()) {
        return Ok(());
    }
    if part.is_none() {
        let mut tries = 1;
        let mut new = loop {
            match blobs.resume(&w.name, &w.id.sha256, w.id.size) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && tries < RESUMES => tries += 1,
                done => break done?,
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let held = new.held()?;
        look(seen, |s| (s.here, s.looked) = (held.into_iter().collect(), true));
        *part = Some(new);
    }
    let Some(to) = part.as_mut() else { return Ok(()) };
    let count = Manifest::piece_count_for(w.id.size);
    let key = ext_file_key(&w.key, &hash_of(&w.id.sha256));
    for p in sealed {
        let text = base64::engine::general_purpose::STANDARD.encode(p);
        let Ok((index, of, bytes)) = open_piece(&key, &text) else { continue };
        if of != count || look(seen, |s| s.here.contains(&index)) {
            continue;
        }
        match to.put(index, &bytes) {
            Ok(()) => drop(look(seen, |s| s.here.insert(index))),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData || e.kind() == std::io::ErrorKind::InvalidInput => {}
            Err(e) => return Err(e),
        }
    }
    if look(seen, |s| s.here.len()) == usize::try_from(count).unwrap_or(usize::MAX) {
        if let Some(all) = part.take() {
            let done = all.finish();
            if done.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::InvalidData) {
                // the disk: the next one to look finds out what is there
                look(seen, |s| (s.looked, s.lost) = (false, true));
                return done;
            }
            look(seen, |s| s.end = Some(done.is_ok()));
        }
    }
    Ok(())
}

impl FileBook {
    /// The files of `root` come over the mailbox now.
    pub(crate) fn expect_mail(&mut self, root: &Hash, clock: u64) {
        for w in self.missing_of(root) {
            if !self.mail.rests(&w.name, clock) {
                self.mail.files.entry(w.id).or_insert_with(|| Landing { moved_at: clock, ..Landing::default() });
            }
        }
    }

    /// Pieces of file number `place` of `root` came. `false`: they are not
    /// wanted here.
    pub(crate) fn mailed(&mut self, root: &Hash, place: u8, sealed: Vec<Vec<u8>>, clock: u64) -> bool {
        let Some(w) = self.placed(root, place).filter(|w| !self.is_whole(&w.id) && self.has_room(&w.id)) else { return false };
        if self.mail.rests(&w.name, clock) {
            return false;
        }
        self.carry.leave(&w.id);
        let l = self.mail.files.entry(w.id.clone()).or_insert_with(|| Landing { moved_at: clock, ..Landing::default() });
        if l.quiet {
            // the fetch may have changed what is on the disk
            *l = Landing { moved_at: clock, ..Landing::default() };
        }
        let (part, seen, blobs) = (l.part.clone(), l.seen.clone(), self.blobs.clone());
        let Some(mine) = self.mail.place() else { return false };
        drop(off_actor(move || {
            if let Err(e) = land(&part, &seen, &blobs, &w, &sealed) {
                tracing::warn!(error = %e, "store_file=not_landed");
            }
            drop((sealed, mine));
        }));
        true
    }

    /// Takes over what the mailbox brought; the roots it completed, and the
    /// records whose files the other seats do not have yet.
    pub(super) fn mail_news(&mut self, clock: u64) -> (bool, BTreeSet<Hash>, BTreeSet<Hash>) {
        let mut news = Vec::new();
        for (id, l) in &mut self.mail.files {
            let (held, end, lost) = look(&l.seen, |s| (s.here.len(), s.end, std::mem::take(&mut s.lost)));
            if lost {
                self.carry.unknown(id);
            }
            let moved = held != l.held;
            if moved {
                (l.held, l.moved_at) = (held, clock);
            }
            if moved || end.is_some() {
                news.push((id.clone(), held, end));
            }
        }
        let (mut done, mut new) = (BTreeSet::new(), BTreeSet::new());
        for (id, held, end) in &news {
            // of another content nothing stays
            let held = if *end == Some(false) { 0 } else { u32::try_from(*held).unwrap_or(u32::MAX) };
            done.extend(self.landed(id, held, *end == Some(true), clock));
            match end {
                Some(true) => new.extend(self.records_of(id)),
                Some(false) => {
                    self.carry.knows(id, BTreeSet::new());
                    tracing::warn!(size = id.size, "store_file=another_content");
                    let name = self.name(id);
                    self.mail.spoil(name, clock);
                }
                None => {}
            }
            if end.is_some() {
                self.mail.files.remove(id);
            }
        }
        let missing: BTreeSet<FileId> = self.missing().into_iter().collect();
        self.mail.files.retain(|id, _| missing.contains(id));
        self.carry.forget(|id| missing.contains(id));
        for (id, l) in self.mail.files.iter_mut().filter(|(_, l)| !l.quiet && clock.saturating_sub(l.moved_at) >= QUIET_SECS) {
            // the fetch takes the file over
            (l.quiet, l.part) = (true, Arc::default());
            if let Some(here) = look(&l.seen, |s| s.looked.then(|| s.here.clone())) {
                self.carry.knows(id, here);
            }
        }
        if self.was_looked_at() && !self.mail.spoiled.is_empty() {
            // before that nothing is known of the files
            let names: BTreeSet<String> = missing.iter().map(|id| self.name(id)).collect();
            let before = self.mail.spoiled.len();
            self.mail.spoiled.retain(|name, _| names.contains(name));
            self.mail.unsaved |= self.mail.spoiled.len() != before;
        }
        (!news.is_empty(), done, new)
    }

    /// What is known to be missing of the files of `root` that come over a
    /// mailbox, by their place, and how many pieces are here. `None`: nothing.
    pub(crate) fn mail_lacks(&self, root: &Hash, clock: u64) -> Option<(Vec<Lacking>, usize)> {
        let (mut out, mut held) = (Vec::new(), 0);
        for (place, w) in (0u8..=u8::MAX).map_while(|n| Some((n, self.placed(root, n)?))) {
            let count = Manifest::piece_count_for(w.id.size);
            if self.is_whole(&w.id) {
                held += usize::try_from(count).unwrap_or_default();
                continue;
            }
            if !self.has_room(&w.id) || self.mail.rests(&w.name, clock) {
                continue;
            }
            // one nobody looked at yet holds up no question for the others
            let Some(here) = self.here(&w.id) else { continue };
            held += here.len();
            let mut from = None;
            for i in 0..=count {
                let lacks = i < count && !here.contains(&i);
                match (from, lacks) {
                    (None, true) => from = Some(i),
                    (Some(first), false) => {
                        out.push((place, first, i));
                        from = None;
                    }
                    _ => {}
                }
            }
        }
        out.truncate(MAX_RANGES);
        (!out.is_empty()).then_some((out, held))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bound holds for all files, and every way out gives a place back.
    #[test]
    fn enclosures_of_all_files_share_the_places() {
        let mail = Mail::default();
        let mut held: Vec<_> = (0..WAITING_MAX).map(|_| mail.place().expect("free")).collect();
        assert!(mail.place().is_none() && mail.place().is_none());
        held.pop();
        let gone = mail.place().expect("one went");
        let job = std::thread::spawn(move || {
            let _mine = gone;
            panic!("the disk");
        });
        assert!(job.join().is_err());
        assert!(mail.place().is_some());
    }
}
