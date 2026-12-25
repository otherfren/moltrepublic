// SPDX-License-Identifier: GPL-3.0-or-later

//! The file half of [`molt_core::Command::SupportDump`]: one `.tar.gz`
//! holding the state reads and the raw daily log files. Blocking - never
//! call it on the actor.

use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};

pub use crate::shared_dump::Shared;

/// What one dump is made from.
#[derive(Debug)]
pub struct Dump {
    /// Where the archive goes; created owner-only when missing.
    pub dir: PathBuf,
    /// The daily log files' directory; `None` = the node writes none.
    pub log_dir: Option<PathBuf>,
    /// Days of log back from `now`, clamped to 1..=7.
    pub days: usize,
    /// Unix seconds.
    pub now: u64,
    /// This seat.
    pub member: String,
    /// The state reads: file stem and JSON.
    pub state: Vec<(&'static str, Vec<u8>)>,
    /// Set for a dump that leaves this seat: what it may carry.
    pub shared: Option<Shared>,
}

/// A written dump.
#[derive(Debug)]
pub struct Written {
    /// The archive.
    pub path: String,
    /// Its size.
    pub bytes: u64,
    /// The log files in it, oldest first.
    pub logs: Vec<String>,
}

/// Write the archive `support-dump-<UTC stamp>.tar.gz` into `dump.dir`.
///
/// # Errors
/// The directory or the archive cannot be written; no partial file stays.
pub fn write(dump: &Dump) -> io::Result<Written> {
    let now = chrono::DateTime::from_timestamp(i64::try_from(dump.now).unwrap_or(0), 0).unwrap_or_default();
    let days = dump.days.clamp(1, molt_core::SUPPORT_DUMP_MAX_DAYS);
    let since = now - chrono::Duration::days(i64::try_from(days - 1).unwrap_or(0));
    let root = format!("support-dump-{}", now.format("%Y%m%dT%H%M%SZ"));

    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        dirs.mode(0o700);
        opts.mode(0o600);
    }
    dirs.create(&dump.dir)?;
    let path = dump.dir.join(format!("{root}.tar.gz"));
    // two dumps in one second share the name: each renames a whole file
    static PART: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = PART.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let part = dump.dir.join(format!(".{root}.{}.{n}.part", std::process::id()));
    let packed = opts
        .open(&part)
        .and_then(|file| pack(dump, file, &root, &now, &since.format("%Y-%m-%d").to_string()))
        .and_then(|logs| std::fs::rename(&part, &path).map(|()| logs));
    match packed {
        Ok(logs) => {
            let bytes = std::fs::metadata(&path)?.len();
            prune(&dump.dir, &format!("{root}.tar.gz"));
            Ok(Written { bytes, path: path.display().to_string(), logs })
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// Share a written archive into the group chat through the actor's own
/// `ShareFile`, in `workspace`, for which it was redacted: the share's id, or
/// why it did not start.
pub(crate) async fn share(
    tx: &tokio::sync::mpsc::Sender<crate::Envelope>,
    path: &str,
    workspace: molt_core::WorkspaceId,
) -> (Option<molt_core::MessageId>, String) {
    let (reply, answer) = tokio::sync::oneshot::channel();
    let cmd = molt_core::Command::ShareFile { path: path.to_string(), channel: molt_core::ChannelRef::Group };
    if tx.send(crate::Envelope::internal_in(workspace, cmd, reply)).await.is_err() {
        return (None, "the engine is shutting down".to_string());
    }
    match answer.await {
        Ok(Ok(molt_core::Reply::Sent { id })) => (Some(id), String::new()),
        Ok(Ok(other)) => (None, format!("unexpected reply {other:?}")),
        Ok(Err(e)) => (None, e.to_string()),
        Err(_) => (None, "the engine is shutting down".to_string()),
    }
}

/// Dumps kept in the directory, the new one included.
pub const KEEP: usize = 5;

/// Whether `name` is a dump this module wrote: `support-dump-<stamp>.tar.gz`.
fn is_dump(name: &str) -> bool {
    name.strip_prefix("support-dump-").and_then(|n| n.strip_suffix(".tar.gz")).is_some_and(|stamp| {
        stamp.len() == 16
            && stamp.char_indices().all(|(i, c)| match i {
                8 => c == 'T',
                15 => c == 'Z',
                _ => c.is_ascii_digit(),
            })
    })
}

/// Remove all but the newest dumps; `written` stays whatever its stamp.
fn prune(dir: &Path, written: &str) {
    let mut older: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n != written && is_dump(n))
        .collect();
    older.sort_unstable();
    let drop = older.len().saturating_sub(KEEP - 1);
    for name in &older[..drop] {
        if let Err(error) = std::fs::remove_file(dir.join(name)) {
            tracing::warn!(file = %name, %error, "support_dump_prune_failed");
        }
    }
}

fn pack(
    dump: &Dump,
    file: std::fs::File,
    root: &str,
    now: &chrono::DateTime<chrono::Utc>,
    since: &str,
) -> io::Result<Vec<String>> {
    let gz = flate2::write::GzEncoder::new(io::BufWriter::new(file), flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    let mut files = Vec::new();
    let cut = dump.shared.as_ref().map(|s| s.state(&dump.state));
    for (stem, json) in cut.as_ref().unwrap_or(&dump.state) {
        let name = format!("{stem}.json");
        put(&mut tar, &format!("{root}/{name}"), dump.now, u64::try_from(json.len()).unwrap_or(0), json.as_slice())?;
        files.push(name);
    }
    let mut logs = Vec::new();
    for (dir, name) in dump.log_dir.iter().flat_map(|d| log_files(d, since).into_iter().map(move |n| (d, n))) {
        // a file pruned since the listing is skipped
        let Ok(log) = std::fs::File::open(dir.join(&name)) else { continue };
        if let Some(shared) = &dump.shared {
            let lines = shared_lines(shared, log.metadata()?.len(), log)?;
            if lines.is_empty() {
                continue;
            }
            put(&mut tar, &format!("{root}/log/{name}"), dump.now, u64::try_from(lines.len()).unwrap_or(0), lines.as_slice())?;
        } else {
            let len = log.metadata()?.len();
            put(&mut tar, &format!("{root}/log/{name}"), dump.now, len, log)?;
        }
        files.push(format!("log/{name}"));
        logs.push(name);
    }
    files.push("INFO.json".to_string());
    let info = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "member": dump.member,
        "shared": dump.shared.is_some(),
        "created": now.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "logs": logs,
        "files": files,
    });
    let info = serde_json::to_vec_pretty(&info).map_err(io::Error::other)?;
    put(&mut tar, &format!("{root}/INFO.json"), dump.now, u64::try_from(info.len()).unwrap_or(0), info.as_slice())?;
    let file = tar.into_inner()?.finish()?.into_inner().map_err(io::IntoInnerError::into_error)?;
    file.sync_all()?;
    Ok(logs)
}

/// The lines of `log` that may leave, as they may leave.
fn shared_lines(shared: &Shared, len: u64, log: std::fs::File) -> io::Result<Vec<u8>> {
    let mut log = io::BufReader::new(log.take(len));
    let (mut raw, mut out) = (Vec::new(), Vec::new());
    while log.read_until(b'\n', &mut raw)? > 0 {
        if let Some(line) = shared.line(String::from_utf8_lossy(&raw).trim_end()) {
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
        raw.clear();
    }
    Ok(out)
}

/// One entry of exactly `len` bytes: the live log grows under the read,
/// and bytes past the size its header names would break every later entry.
fn put<W: Write>(tar: &mut tar::Builder<W>, name: &str, mtime: u64, len: u64, data: impl Read) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(len);
    header.set_mode(0o600);
    header.set_mtime(mtime);
    tar.append_data(&mut header, name, data.take(len))
}

/// The daily files dated `since` (`YYYY-MM-DD`) or later, plus the newest
/// one whatever its date; oldest first.
fn log_files(dir: &Path, since: &str) -> Vec<String> {
    let prefix = molt_config::LOG_FILE_PREFIX;
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| molt_core::log_tail::is_daily_file(n, prefix, molt_config::LOG_FILE_SUFFIX))
        .collect();
    names.sort_unstable();
    let newest = names.len().saturating_sub(1);
    let mut at = 0;
    names.retain(|n| {
        at += 1;
        at > newest || &n[prefix.len() + 1..prefix.len() + 11] >= since
    });
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **A log that grows under the read keeps the archive whole.**
    #[test]
    fn an_entry_never_exceeds_the_size_its_header_names() {
        let mut tar = tar::Builder::new(Vec::new());
        put(&mut tar, "grown", 0, 3, &b"abcdef"[..]).expect("put");
        put(&mut tar, "after", 0, 2, &b"ok"[..]).expect("put");
        let bytes = tar.into_inner().expect("finished");
        let mut archive = tar::Archive::new(bytes.as_slice());
        let got: Vec<(String, String)> = archive
            .entries()
            .expect("entries")
            .map(|e| {
                let mut e = e.expect("entry");
                let mut text = String::new();
                e.read_to_string(&mut text).expect("read");
                (e.path().expect("path").display().to_string(), text)
            })
            .collect();
        assert_eq!(got, [("grown".to_string(), "abc".to_string()), ("after".to_string(), "ok".to_string())]);
    }
}
