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

/// Open connections.
pub(super) const CONNECTIONS: usize = 32;
/// Of one key.
pub(super) const CONNECTIONS_PER_KEY: usize = 8;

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
    /// A file is on its way, and has to be over by then.
    carries: Option<Instant>,
}

/// By age.
#[derive(Default)]
struct All {
    next: u64,
    open: BTreeMap<u64, Entry>,
}

impl All {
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
    /// `false`: every place is taken and no stranger is idle.
    pub(super) async fn room(&self) -> bool {
        loop {
            let next = {
                let mut all = self.all();
                let had_time = |e: &Entry| e.quiet.is_some_and(|at| at.elapsed() >= self.quiet);
                if all.open.len() < CONNECTIONS || all.close_oldest(|_, e| self.strange(e) && had_time(e)) {
                    return true;
                }
                let idle = all.open.values().filter(|e| e.phase == Phase::Idle && self.strange(e));
                idle.map(|e| e.quiet.unwrap_or_else(Instant::now) + self.quiet).min()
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
            !(asked && strange)
        });
        self.0.moved.notify_one();
        keep.unwrap_or(false)
    }

    /// All that was written is out.
    fn flushed(&self) {
        let done = self.with(|e| {
            // between two pieces of a file nothing waits either
            let done = e.phase == Phase::Answered && e.carries.is_none();
            if done {
                e.phase = Phase::Idle;
                if std::mem::take(&mut e.good) {
                    e.since = Instant::now();
                }
            }
            done
        });
        if done == Some(true) {
            self.0.moved.notify_one();
        }
    }

    /// A file goes through it until `at` at most, or until the result is
    /// dropped.
    pub(super) fn carry(&self, at: Instant) -> Carrying {
        self.with(|e| e.carries = Some(at));
        self.0.carried.notify_one();
        Carrying(self.clone())
    }

    pub(super) fn carries(&self) -> bool {
        self.with(|e| e.carries.is_some()).unwrap_or(false)
    }

    /// Returns once its file took too long.
    pub(super) async fn overdue(&self) {
        loop {
            match self.with(|e| e.carries).flatten() {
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
        self.0.with(|e| e.carries = None);
        self.0 .0.carried.notify_one();
    }
}

/// The socket, which tells when an answer has left hyper's buffer.
pub(super) struct Socket {
    pub(super) tcp: TcpStream,
    pub(super) conn: Conn,
}

impl AsyncRead for Socket {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<IoResult<()>> {
        let read = Pin::new(&mut self.tcp).poll_read(cx, buf);
        if read.is_pending() {
            self.conn.nothing_yet();
        }
        read
    }
}

impl AsyncWrite for Socket {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<IoResult<usize>> {
        Pin::new(&mut self.tcp).poll_write(cx, buf)
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<IoResult<usize>> {
        Pin::new(&mut self.tcp).poll_write_vectored(cx, bufs)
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
