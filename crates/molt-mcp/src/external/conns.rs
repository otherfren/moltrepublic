// SPDX-License-Identifier: GPL-3.0-or-later

//! The door's connections, counted over both addresses: which one makes
//! room when all places are taken, and which one has shown no good key for
//! too long.

use std::collections::BTreeMap;
use std::io::{IoSlice, Result as IoResult};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{ready, Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio::time::Instant;

use super::{len64, Slot, Times};

/// Open connections.
pub(super) const CONNECTIONS: usize = 32;
/// Of one key.
pub(super) const CONNECTIONS_PER_KEY: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// A request waits for the engine or its body.
    Asked,
    /// Its answer is on the way out.
    Answered,
}

struct Entry {
    /// The id of the last good key.
    key: Option<String>,
    /// Its last good request, or the opening.
    since: Instant,
    /// The answer on its way out is to one.
    good: bool,
    phase: Phase,
    /// When this side first looked for a request and found none.
    quiet: Option<Instant>,
    /// `None` until its task runs.
    task: Option<AbortHandle>,
    carries: Option<Load>,
}

/// How far a file has come. One that stands still, or is behind the slowest it
/// may be on the whole, is over.
#[derive(Clone, Copy)]
pub(super) struct Pace {
    since: Instant,
    last: Instant,
    moved: u64,
    /// So long it may stand still.
    body: Duration,
    /// Bytes a second.
    slowest: u64,
}

impl Pace {
    pub(super) fn new(times: &Times) -> Self {
        let now = Instant::now();
        Self { since: now, last: now, moved: 0, body: times.body, slowest: times.slowest.max(1) }
    }

    /// The same time anew.
    fn again(&mut self) {
        let now = Instant::now();
        (self.since, self.last, self.moved) = (now, now, 0);
    }

    pub(super) fn moved(&mut self, bytes: usize) {
        self.moved = self.moved.saturating_add(len64(bytes));
        self.last = Instant::now();
    }

    pub(super) fn until(&self) -> Instant {
        let earned = Duration::from_millis(self.moved.saturating_mul(1_000) / self.slowest);
        self.last.min(self.since + earned) + self.body
    }
}

/// A file on its way.
struct Load {
    pace: Pace,
    /// What the call beside the file gets until it has its answer.
    spare: Duration,
    /// Its body is done; the socket may still hold its end.
    over: bool,
    _slot: Slot,
}

/// By age.
#[derive(Default)]
struct All {
    next: u64,
    open: BTreeMap<u64, Entry>,
}

impl All {
    /// The same, of a key that has more than one: of the one with the most first.
    fn close_one_of_many(&mut self) -> bool {
        let mut keys: BTreeMap<&str, usize> = BTreeMap::new();
        for key in self.open.values().filter_map(|e| e.key.as_deref()) {
            *keys.entry(key).or_default() += 1;
        }
        let mut many: Vec<(usize, String)> = keys.into_iter().filter(|(_, n)| *n > 1).map(|(k, n)| (n, k.to_string())).collect();
        many.sort_unstable();
        many.into_iter().rev().any(|(_, key)| self.close_oldest(|_, e| e.key.as_deref() == Some(&key)))
    }

    /// Closes the oldest one that `fits` and has no answer under way.
    fn close_oldest(&mut self, fits: impl Fn(&u64, &Entry) -> bool) -> bool {
        let found = self.open.iter().find(|(id, e)| e.phase == Phase::Idle && e.task.is_some() && fits(id, e));
        let Some(id) = found.map(|(id, _)| *id) else { return false };
        if let Some(task) = self.open.remove(&id).and_then(|e| e.task) {
            task.abort();
        }
        true
    }
}

pub(super) struct Conns {
    all: Mutex<All>,
    /// Without a good key for longer, a connection is a stranger's.
    stranger: Duration,
    /// So long a new one may take to ask.
    quiet: Duration,
    freed: Notify,
}

impl Conns {
    pub(super) fn new(stranger: Duration, quiet: Duration) -> Arc<Self> {
        Arc::new(Self { all: Mutex::default(), stranger, quiet, freed: Notify::new() })
    }

    fn all(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn strange(&self, e: &Entry) -> bool {
        e.key.is_none() || e.since.elapsed() >= self.stranger
    }

    /// Waits for a place, at most until a stranger had its time to ask.
    /// Without one, a key with several gives one that is idle. `false`: every
    /// place is taken.
    pub(super) async fn room(&self) -> bool {
        loop {
            let next = {
                let mut all = self.all();
                let had_time = |e: &Entry| e.quiet.is_some_and(|at| at.elapsed() >= self.quiet);
                if all.open.len() < CONNECTIONS || all.close_oldest(|_, e| self.strange(e) && had_time(e)) {
                    return true;
                }
                let idle = all.open.values().filter(|e| e.phase == Phase::Idle && self.strange(e));
                let next = idle.map(|e| e.quiet.unwrap_or_else(Instant::now) + self.quiet).min();
                if next.is_none() && all.close_one_of_many() {
                    return true;
                }
                next
            };
            let Some(at) = next else { return false };
            let _ = tokio::time::timeout_at(at, self.freed.notified()).await;
        }
    }

    /// Opens a connection and starts its task.
    pub(super) fn open(self: &Arc<Self>, start: impl FnOnce(Conn) -> AbortHandle) {
        let mut all = self.all();
        let id = all.next;
        all.next += 1;
        all.open.insert(id, Entry { key: None, since: Instant::now(), good: false, phase: Phase::Idle, quiet: None, task: None, carries: None });
        drop(all);
        let task = start(Conn(Arc::new(Place { all: self.clone(), id, moved: Notify::new(), carried: Notify::new() })));
        if let Some(e) = self.all().open.get_mut(&id) {
            e.task = Some(task);
        }
    }
}

struct Place {
    all: Arc<Conns>,
    id: u64,
    moved: Notify,
    carried: Notify,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.all.all().open.remove(&self.id);
        self.all.freed.notify_one();
    }
}

/// One connection's place; free again once the last clone is gone.
#[derive(Clone)]
pub(super) struct Conn(Arc<Place>);

impl Conn {
    fn with<T>(&self, f: impl FnOnce(&mut Entry) -> T) -> Option<T> {
        self.0.all.all().open.get_mut(&self.0.id).map(f)
    }

    pub(super) fn asked(&self) {
        self.with(|e| e.phase = Phase::Asked);
        self.0.moved.notify_one();
    }

    /// The key of its request is good. `false`: that key has its number of
    /// connections, and none of them is idle.
    pub(super) fn good(&self, key: &str) -> bool {
        let mut all = self.0.all.all();
        let mine = self.0.id;
        let same = |id: &u64, e: &Entry| *id != mine && e.key.as_deref() == Some(key);
        let others = all.open.iter().filter(|(id, e)| same(id, e)).count();
        if others >= CONNECTIONS_PER_KEY && !all.close_oldest(same) {
            return false;
        }
        let Some(e) = all.open.get_mut(&mine) else { return false };
        (e.key, e.since, e.good) = (Some(key.to_string()), Instant::now(), true);
        true
    }

    /// The request has its answer. `false`: its key was refused and no good
    /// one came before, so the connection is to end.
    pub(super) fn answered(&self) -> bool {
        let all = &self.0.all;
        let keep = self.with(|e| {
            let (asked, strange) = (e.phase == Phase::Asked, !e.good && all.strange(e));
            e.phase = if strange { Phase::Idle } else { Phase::Answered };
            // its call is over: the answer has the time of a file, no more
            if let Some(l) = e.carries.as_mut().filter(|l| l.over) {
                l.pace.again();
                l.spare = Duration::ZERO;
            }
            !(asked && strange)
        });
        self.0.moved.notify_one();
        self.0.carried.notify_one();
        keep.unwrap_or(false)
    }

    /// All that was written is out.
    pub(super) fn flushed(&self) {
        let done = self.with(|e| {
            // between two pieces of a file nothing waits either
            let done = e.phase == Phase::Answered && e.carries.as_ref().map_or(true, |l| l.over);
            if done {
                e.carries = None;
                e.phase = Phase::Idle;
                if std::mem::take(&mut e.good) {
                    e.since = Instant::now();
                }
            }
            done
        });
        if done == Some(true) {
            self.0.moved.notify_one();
            self.0.carried.notify_one();
        }
    }

    /// A file goes through it, for as long as it keeps `pace` and `spare` more:
    /// it keeps `slot` until the result is dropped and all that was written is out.
    pub(super) fn carry(&self, pace: Pace, spare: Duration, slot: Slot) -> Carrying {
        self.with(|e| e.carries = Some(Load { pace, spare, over: false, _slot: slot }));
        self.0.carried.notify_one();
        Carrying(self.clone())
    }

    /// So much went through the socket, `out` or in.
    fn moved(&self, bytes: usize, out: bool) {
        self.with(|e| {
            let counts = out == (e.phase == Phase::Answered);
            if let Some(l) = e.carries.as_mut().filter(|_| counts && bytes > 0) {
                l.pace.moved(bytes);
            }
        });
    }

    pub(super) fn carries(&self) -> bool {
        self.with(|e| e.carries.is_some()).unwrap_or(false)
    }

    /// Returns once its file took too long.
    pub(super) async fn overdue(&self) {
        loop {
            match self.with(|e| e.carries.as_ref().map(|l| l.pace.until() + l.spare)).flatten() {
                None => self.0.carried.notified().await,
                Some(at) if at <= Instant::now() => return,
                Some(at) => {
                    let _ = tokio::time::timeout_at(at, self.0.carried.notified()).await;
                }
            }
        }
    }

    fn nothing_yet(&self) {
        self.with(|e| _ = e.quiet.get_or_insert_with(Instant::now));
    }

    /// Returns once it was a stranger's for too long. The time stands still
    /// while a request is with the engine or its answer on the way out.
    pub(super) async fn strange(&self) {
        loop {
            let until = self.with(|e| (e.phase == Phase::Idle).then_some(e.since + self.0.all.stranger));
            match until {
                None => return,
                Some(None) => self.0.moved.notified().await,
                Some(Some(at)) if at <= Instant::now() => return,
                Some(Some(at)) => {
                    let _ = tokio::time::timeout_at(at, self.0.moved.notified()).await;
                }
            }
        }
    }
}

/// See [`Conn::carry`].
pub(super) struct Carrying(Conn);

impl Drop for Carrying {
    fn drop(&mut self) {
        self.0.with(|e| {
            if let Some(l) = e.carries.as_mut() {
                l.over = true;
            }
        });
    }
}

/// The socket, which tells when an answer has left hyper's buffer.
pub(super) struct Socket {
    pub(super) tcp: TcpStream,
    pub(super) conn: Conn,
}

impl AsyncRead for Socket {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<IoResult<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.tcp).poll_read(cx, buf);
        self.conn.moved(buf.filled().len().saturating_sub(before), false);
        if read.is_pending() {
            self.conn.nothing_yet();
        }
        read
    }
}

impl AsyncWrite for Socket {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<IoResult<usize>> {
        let wrote = ready!(Pin::new(&mut self.tcp).poll_write(cx, buf))?;
        self.conn.moved(wrote, true);
        Poll::Ready(Ok(wrote))
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<IoResult<usize>> {
        let wrote = ready!(Pin::new(&mut self.tcp).poll_write_vectored(cx, bufs))?;
        self.conn.moved(wrote, true);
        Poll::Ready(Ok(wrote))
    }

    fn is_write_vectored(&self) -> bool {
        self.tcp.is_write_vectored()
    }

    /// hyper flushes only once it has handed over all it holds.
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<IoResult<()>> {
        ready!(Pin::new(&mut self.tcp).poll_flush(cx))?;
        self.conn.flushed();
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<IoResult<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}
