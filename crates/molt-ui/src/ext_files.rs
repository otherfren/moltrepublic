// SPDX-License-Identifier: GPL-3.0-or-later
//! Files of requests, answers, messages and replies on screen
//! (`docs_archive/consulate/external_files.md`): their lines, and what a
//! preview may show. Pure; the wiring is `actions/ext_files.rs`.

use molt_core::check::CheckState;
use molt_core::ext_store::{Book, ExtFile, FileState, FileView};

use crate::consulate::{hidden, hides, one_line, plain};
use crate::i18n::Lexicon;
use crate::images::DecodedImage;
use crate::ExtFileRow;

/// The most bytes a preview reads.
pub(crate) const IMAGE_CAP: u64 = 10_000_000;
pub(crate) const TEXT_CAP: u64 = 64 * 1024;
/// A side of an image from outside, pixels, before and after decoding.
const EDGE_IN: u32 = 8_192;
const EDGE_OUT: u32 = 2_048;

/// Whose files: a record of a store.
#[derive(Clone, Copy)]
pub(crate) struct Owner<'a> {
    pub(crate) store: Book,
    pub(crate) id: &'a str,
    pub(crate) version: Option<&'a str>,
    /// A member brought them.
    pub(crate) ours: bool,
}

/// What the engine needs to find a file again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileKey {
    pub(crate) store: Book,
    pub(crate) id: String,
    pub(crate) version: Option<String>,
    pub(crate) sha256: String,
    pub(crate) check_id: Option<String>,
}

impl FileKey {
    fn text(&self) -> String {
        let store = match self.store {
            Book::Consulate => "c",
            Book::Diplomacy => "d",
            Book::Bots => "b",
        };
        let or = |o: &Option<String>| o.clone().unwrap_or_default();
        [store, &self.id, &or(&self.version), &self.sha256, &or(&self.check_id)].join("|")
    }

    pub(crate) fn of(text: &str) -> Option<Self> {
        let p: Vec<&str> = text.split('|').collect();
        let [store, id, version, sha256, check_id] = p.as_slice() else { return None };
        let part = |s: &str| (!s.is_empty()).then(|| s.to_string());
        Some(Self {
            store: match *store {
                "c" => Book::Consulate,
                "d" => Book::Diplomacy,
                "b" => Book::Bots,
                _ => return None,
            },
            id: part(id)?,
            version: part(version),
            sha256: part(sha256)?,
            check_id: part(check_id),
        })
    }
}

/// `3.1 MB` that are here: never more than there are.
fn held(n: u64) -> String {
    size(match n {
        0..=999 => n,
        1_000..=999_999 => n / 1_000 * 1_000,
        _ => n / 100_000 * 100_000,
    })
}

/// `3.1 MB`.
pub(crate) fn size(n: u64) -> String {
    match n {
        0..=999 => format!("{n} B"),
        1_000..=999_999 => format!("{} kB", n.div_ceil(1_000)),
        _ => {
            let tenths = n.div_ceil(100_000);
            if tenths % 10 == 0 { format!("{} MB", tenths / 10) } else { format!("{}.{} MB", tenths / 10, tenths % 10) }
        }
    }
}

/// `about 20 min`, no finer than a member can use it.
fn left(l: &Lexicon, secs: u64) -> String {
    let mins = secs.div_ceil(60).max(1);
    let (text, n) = if mins <= 90 { (l.xf_about_min, mins) } else { (l.xf_about_h, mins.div_ceil(60)) };
    text.replacen("{}", &n.to_string(), 1)
}

fn state_line(l: &Lexicon, f: &FileView) -> String {
    match f.state {
        FileState::Here => String::new(),
        FileState::NoRoom => l.xf_no_room.to_string(),
        FileState::UnderWay => {
            let way = l.xf_under_way.replace("{a}", &held(f.held)).replace("{b}", &size(f.size));
            f.secs_left.map_or_else(|| way.clone(), |s| format!("{way} ({})", left(l, s)))
        }
    }
}

pub(crate) fn check_line(l: &Lexicon, check: Option<CheckState>) -> &'static str {
    match check {
        Some(CheckState::NotCheckable) => l.xf_not_checkable,
        c => crate::consulate::check_word(l, c, false),
    }
}

/// What a preview could show of it: 0 nothing, 1 an image, 2 plain text. The
/// type is its sender's word, the bytes are looked at again.
fn kind(f: &FileView) -> i32 {
    let mime = f.mime.as_ref().map(|m| m.0.split(';').next().unwrap_or_default().trim().to_ascii_lowercase());
    match mime.as_deref() {
        _ if f.state != FileState::Here || f.size == 0 => 0,
        Some("image/png" | "image/jpeg" | "image/webp") if f.size <= IMAGE_CAP => 1,
        Some("text/plain") if f.size <= TEXT_CAP => 2,
        _ => 0,
    }
}

pub(crate) fn rows(l: &Lexicon, of: Owner<'_>, files: &[FileView]) -> Vec<ExtFileRow> {
    let row = |f: &FileView| {
        let name = f.name.as_ref().map(|n| n.0.as_str()).unwrap_or_default();
        let mime = f.mime.as_ref().map(|m| one_line(&m.0)).unwrap_or_default();
        let key = FileKey {
            store: of.store,
            id: of.id.to_string(),
            version: of.version.map(str::to_string),
            sha256: f.sha256.clone(),
            check_id: f.check_id.clone().filter(|_| !of.ours),
        };
        let refused = matches!(f.check, Some(CheckState::Rejected | CheckState::Failed));
        let judged = !of.ours && key.check_id.is_some();
        let kb = |n: u64| i32::try_from(n / 1_000).unwrap_or(i32::MAX);
        ExtFileRow {
            key: key.text().into(),
            name: if name.is_empty() { format!("#{}", f.sha256.get(..8).unwrap_or_default()) } else { plain(name).split_whitespace().collect::<Vec<_>>().join(" ") }.into(),
            hidden: hides(name),
            info: if mime.is_empty() { size(f.size) } else { format!("{mime} · {}", size(f.size)) }.into(),
            state: state_line(l, f).into(),
            no_room: f.state == FileState::NoRoom,
            moving: f.state == FileState::UnderWay,
            held: kb(f.held),
            size: kb(f.size).max(1),
            check: if of.ours { "" } else { check_line(l, f.check) }.into(),
            unseen: !of.ours && f.check.is_some_and(|c| !c.passes()),
            kind: kind(f),
            asks: !of.ours && !f.check.is_some_and(CheckState::passes),
            save: f.state == FileState::Here,
            release: judged && (refused || f.check == Some(CheckState::NotCheckable)),
            again: judged && refused,
        }
    };
    files.iter().map(row).collect()
}

/// The engine refuses a vote on them until all are here.
pub(crate) fn awaited(files: &[FileView]) -> bool {
    files.iter().any(|f| f.state != FileState::Here)
}

/// A version's files as lines of a comparison.
pub(crate) fn lines(files: &[FileView]) -> String {
    let line = |f: &FileView| {
        let name = f.name.as_ref().map(|n| one_line(&n.0)).unwrap_or_default();
        format!("{name} · {} · #{}\n", size(f.size), f.sha256.get(..8).unwrap_or_default())
    };
    files.iter().map(line).collect()
}

/// Text from outside with every character that hides or reorders shown as a
/// mark, and whether there is one.
pub(crate) fn marked(bytes: &[u8]) -> (String, bool) {
    let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
    let (mut out, mut any) = (String::with_capacity(text.len()), false);
    for c in text.chars() {
        if hidden(c) {
            any = true;
            out.push_str(&format!("[U+{:04X}]", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    (out, any)
}

/// An image from outside, by the engine's bounded decoder alone.
pub(crate) fn picture(bytes: &[u8]) -> Option<DecodedImage> {
    let img = molt_engine::outside_image(bytes, EDGE_IN)?;
    let img = if img.width().max(img.height()) > EDGE_OUT {
        img.resize(EDGE_OUT, EDGE_OUT, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    Some(DecodedImage { rgba: rgba.into_raw(), width, height })
}

/// `2 of 8 files, 3.1 MB of 5 MB`.
pub(crate) fn sum_line(l: &Lexicon, files: &[ExtFile], limit: Option<u64>) -> String {
    let sum = size(molt_core::ext_store::files_bytes(files));
    let sum = limit.map_or(sum.clone(), |m| l.xf_of.replace("{a}", &sum).replace("{b}", &size(m)));
    l.xf_sum.replace("{n}", &files.len().to_string()).replace("{m}", &molt_core::ext_store::FILES_MAX.to_string()).replace("{s}", &sum)
}
