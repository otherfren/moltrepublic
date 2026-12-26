// SPDX-License-Identifier: GPL-3.0-or-later

//! Files of the records from outside (`docs_archive/consulate/external_files.md`): their
//! bounds, a name fit for a disk, and what the views say of them.

use serde::{Deserialize, Serialize};

use super::{hex_ok, ExtFile, ExtText};
use crate::check::CheckState;

/// Files per record.
pub const FILES_MAX: usize = 8;
/// Text, JSON and files of one record together, bytes.
pub const FILES_BYTES_MAX: u64 = 50_000_000;
/// The longest file name, bytes.
pub const FILE_NAME_MAX: usize = 255;
/// The longest media type, bytes.
pub const FILE_MIME_MAX: usize = 127;

/// The capability of a seat that reads records with files. One is taken in or
/// put up only while every seat announces it: an older build refuses the record.
pub const EXT_FILES_CAP: &str = "molt-ext-files-v1";

/// The bytes of `files` as they are declared.
#[must_use]
pub fn files_bytes(files: &[ExtFile]) -> u64 {
    files.iter().fold(0, |n, f| n.saturating_add(f.size))
}

/// The shape of a record's files; `beside`: the bytes of its text and JSON.
///
/// # Errors
/// The first fault, one line.
pub fn files_ok(files: &[ExtFile], beside: usize) -> Result<(), String> {
    if files.len() > FILES_MAX {
        return Err(format!("files: at most {FILES_MAX}"));
    }
    for (i, f) in files.iter().enumerate() {
        if f.name.0.is_empty() || f.name.0.len() > FILE_NAME_MAX {
            return Err(format!("file name: 1 to {FILE_NAME_MAX} bytes"));
        }
        if f.mime.0.is_empty() || f.mime.0.len() > FILE_MIME_MAX || !f.mime.0.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
            return Err(format!("file type: 1 to {FILE_MIME_MAX} printable ASCII characters"));
        }
        hex_ok("file sha256", &f.sha256, 64)?;
        if f.size == 0 {
            return Err("file: empty".to_string());
        }
        if files[..i].iter().any(|g| g.sha256 == f.sha256 && g.size != f.size) {
            return Err("file: two sizes for one hash".to_string());
        }
    }
    let beside = u64::try_from(beside).unwrap_or(u64::MAX);
    if !files.is_empty() && files_bytes(files).saturating_add(beside) > FILES_BYTES_MAX {
        return Err(format!("content: at most {FILES_BYTES_MAX} bytes with its files"));
    }
    Ok(())
}

/// Marks that turn the direction of the text or show nothing.
fn hidden(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}')
}

/// `name` without path parts, control and direction characters, fit for any
/// disk; `file` when nothing is left.
#[must_use]
pub fn clean_file_name(name: &str) -> String {
    const RESERVED: [&str; 4] = ["con", "prn", "aux", "nul"];
    let shown: String = name.chars().filter(|c| !c.is_control() && !hidden(*c)).collect();
    let last = shown.rsplit(['/', '\\']).next().unwrap_or_default();
    let safe: String = last.chars().map(|c| if matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    let mut name = safe.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).trim_start().to_string();
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_lowercase();
    let port = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.len() == 1 && n.bytes().all(|b| b.is_ascii_digit()));
    if RESERVED.contains(&stem.as_str()) || port("com") || port("lpt") {
        name.insert(0, '_');
    }
    while name.len() > FILE_NAME_MAX {
        // the ending says what opens it
        let ext = name.rfind('.').filter(|at| *at > 0 && name.len() - at <= 16).unwrap_or(name.len());
        let Some((at, _)) = name[..ext].char_indices().next_back() else { break };
        name.replace_range(at..ext, "");
    }
    // the cut may leave a new end
    name.truncate(name.trim_end_matches(['.', ' ']).len());
    if name.is_empty() { "file".to_string() } else { name }
}

/// How a file stands on this seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileState {
    /// Whole on this seat's disk.
    Here,
    /// Still on its way from another seat.
    UnderWay,
    /// This seat has no room for it.
    NoRoom,
}

/// The media type of a file of this name, by its ending.
#[must_use]
pub fn mime_of(name: &str) -> Option<&'static str> {
    let end = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    Some(match end.as_str() {
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "html" | "htm" => "text/html",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "zip" => "application/zip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "odt" => "application/vnd.oasis.opendocument.text",
        _ => return None,
    })
}

/// A file of a request, an answer or a message as the views show it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileView {
    /// Its cleaned name, text from outside; absent where that is withheld.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<ExtText>,
    /// Its media type as its sender says; absent like the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<ExtText>,
    /// Its size, bytes.
    pub size: u64,
    /// SHA-256 of its bytes, 64 hex; empty where the name is withheld.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    /// How it stands here.
    pub state: FileState,
    /// Bytes of it that are here.
    pub held: u64,
    /// About how long it still takes, by the pace of the seats; only while
    /// pieces come.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secs_left: Option<u64>,
    /// How its content stands with the check; absent with the check off, and
    /// for a member's file nobody outside sent too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckState>,
    /// Names it to [`crate::Command::CheckRelease`]; there with `check`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_id: Option<String>,
}

impl std::fmt::Debug for FileView {
    /// Without what comes from outside.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileView").field("size", &self.size).field("state", &self.state).field("held", &self.held).finish_non_exhaustive()
    }
}
