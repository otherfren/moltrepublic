// SPDX-License-Identifier: GPL-3.0-or-later

//! The pre-check of text from outside (`docs_archive/consulate/client_text_precheck.md`): what a
//! checker is handed, what it may answer, and how a text stands.

use serde::{Deserialize, Serialize};

use crate::ext_store::{clean_file_name, mime_of, put_all, sha256_hex, tagged, Book, ExtFile, ExtText};

/// What a checker says of a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckResult {
    /// The text may be shown.
    #[serde(rename = "OK")]
    Ok,
    /// It may not.
    #[serde(rename = "REJECTED")]
    Rejected,
}

impl CheckResult {
    /// The exact word, nothing near it.
    #[must_use]
    pub fn of_word(word: &str) -> Option<Self> {
        match word {
            "OK" => Some(Self::Ok),
            "REJECTED" => Some(Self::Rejected),
            _ => None,
        }
    }
}

/// Where a text from outside stands on this seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    /// No checker key or no command.
    NotSetUp,
    /// It ended before anything checked it, or is not here.
    NotChecked,
    /// In the queue.
    Waiting,
    /// No run gave a result yet; after three failures only a member has it
    /// checked again.
    Failed,
    /// The checker refused it.
    Rejected,
    /// The checker let it through.
    Ok,
    /// A member of this seat let it through.
    Released,
    /// A file the checker cannot read: only a member lets it through.
    NotCheckable,
}

impl CheckState {
    /// Whether an agent may read the text.
    #[must_use]
    pub fn passes(self) -> bool {
        matches!(self, Self::Ok | Self::Released)
    }
}

/// One text for the checker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckItem {
    /// The store it sits in.
    pub store: Book,
    /// Its id there.
    pub id: String,
    /// What `check_submit` must hand back, as it came: it stands for the
    /// content and for this opening of the workspace.
    pub digest: String,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The JSON part as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<ExtText>,
    /// A client's idempotency key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<ExtText>,
}

/// The preimage of [`check_digest`]; an absent part has length 0.
#[must_use]
pub fn check_digest_bytes(store: Book, id: &str, text: Option<&ExtText>, json: Option<&ExtText>, idem: Option<&ExtText>) -> Vec<u8> {
    let part = |p: Option<&'_ ExtText>| p.map_or(String::new(), |p| p.0.clone());
    let mut out = tagged("molt-check-digest-v1");
    put_all(&mut out, &[store.as_str(), id, &part(text), &part(json), &part(idem)]);
    out
}

/// Names exactly the content a verdict is about.
#[must_use]
pub fn check_digest(store: Book, id: &str, text: Option<&ExtText>, json: Option<&ExtText>, idem: Option<&ExtText>) -> String {
    sha256_hex(&check_digest_bytes(store, id, text, json, idem))
}

/// The largest file the checker gets, bytes.
pub const CHECKED_FILE_MAX: u64 = 256 * 1_024;

/// What the checker gets as the text of a record with `files`: their names and
/// types are text from outside too. Without files it is `text`.
#[must_use]
pub fn text_with_files(text: Option<ExtText>, files: &[ExtFile]) -> Option<ExtText> {
    if files.is_empty() {
        return text;
    }
    let mut all = text.map_or(String::new(), |t| t.0 + "\n\n");
    all.push_str("files:");
    for f in files {
        all.push_str(&format!("\n{} ({})", clean_file_name(&f.name.0), f.mime.0));
    }
    Some(ExtText(all))
}

/// Whether the checker can read a file of this kind, by the type its sender
/// names and by its name. That it is text shows only when it is read.
#[must_use]
pub fn is_checkable(f: &ExtFile) -> bool {
    let mime = f.mime.0.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let text = |mime: &str| matches!(mime, "text/plain" | "text/markdown" | "text/csv" | "application/json" | "text/html");
    text(&mime) && mime_of(&clean_file_name(&f.name.0)).map_or(true, text) && f.size <= CHECKED_FILE_MAX
}

/// How files begin that a program opens as something else than text, although
/// all their bytes may be characters.
const NO_TEXT: [&str; 5] = ["PK\u{3}\u{4}", "PK\u{5}\u{6}", "GIF8", "{\\rtf", "%!PS"];

/// Whether the content of a file is what the checker reads as text: nothing in
/// it says that it is another format. A PDF may have some bytes before its own.
#[must_use]
pub fn is_text(content: &str) -> bool {
    let pdf = content.as_bytes().windows(5).take(1_024).any(|w| w == b"%PDF-");
    !pdf && !content.contains('\0') && !NO_TEXT.iter().any(|x| content.starts_with(x))
}

/// Names the content of a file from outside to the check: a verdict on it is
/// one on these bytes, whoever sends them.
#[must_use]
pub fn file_text_id(store: Book, sha256: &str) -> String {
    let mut out = tagged("molt-check-file-v1");
    put_all(&mut out, &[store.as_str(), sha256]);
    sha256_hex(&out)
}

/// Names what a partner DAO writes on its card, or what we call it: the same
/// words of the same key keep their verdict when its card is renewed.
#[must_use]
pub fn partner_words_id(pk: &str, name: &str, desc: &str, relays: &[String]) -> String {
    let mut out = tagged("molt-check-partner-words-v1");
    put_all(&mut out, &[pk, name, desc]);
    relays.iter().for_each(|r| put_all(&mut out, &[r]));
    sha256_hex(&out)
}

/// Names what a customer of a bot calls itself: the same names keep their
/// verdict when the bridge reports them again.
#[must_use]
pub fn customer_name_id(customer: &str, name: &ExtText, username: Option<&ExtText>, home: Option<&ExtText>) -> String {
    let mut out = tagged("molt-check-customer-name-v1");
    put_all(&mut out, &[customer, &name.0]);
    username.iter().for_each(|u| put_all(&mut out, &[&u.0]));
    home.iter().for_each(|h| put_all(&mut out, &["home", &h.0]));
    sha256_hex(&out)
}

/// How a text stands with the check, beside the row that carries it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    /// Absent with the check off, and where no text from outside is behind
    /// the row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckState>,
    /// The texts are left out: `check` says why.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withheld: bool,
    /// It failed three times: nothing tries it again by itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_stopped: bool,
    /// The window offers to have it checked again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_again: bool,
    /// Names the text to [`crate::Command::CheckRelease`] where the row's id
    /// does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_id: Option<String>,
    /// Beside a rejected or failed `check_id`: the row's other text, which did
    /// not pass either. One release can name both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_beside: Option<String>,
}

/// `session.check_status`; empty: the check is off, or there is no store.
pub mod check_status {
    /// Texts are handed out as they come.
    pub const READY: &str = "ready";
    /// The seat key, the checker's key or its command is missing.
    pub const NOT_SET_UP: &str = "not_set_up";
    /// No MCP endpoint listens.
    pub const NO_PORT: &str = "no_port";
    /// The day's texts are used up.
    pub const DAILY_CAP: &str = "daily_cap";
    /// The day's count did not read: nothing more until the next UTC day.
    pub const COUNT_UNREADABLE: &str = "count_unreadable";
    /// The day's count cannot be written: nothing more until it can.
    pub const COUNT_UNSAVED: &str = "count_unsaved";
    /// The command ran and asked for no text.
    pub const SILENT: &str = "silent";
}

/// `check_submit` refuses for good: the text has its word.
pub const JUDGED: &str = "already judged";
/// Another word on it is on its way to the disk.
pub const BEING_SAVED: &str = "being saved, try again";
/// For good: it is closed or withdrawn, the check is off, or it failed so often
/// that only a member has it checked again.
pub const NOT_WAITING: &str = "this text waits for no check";

/// The code of refusal `error`, as displayed; `None`: something failed.
#[must_use]
pub fn refusal_code(error: &str) -> Option<&'static str> {
    match error.strip_prefix("check: ")? {
        JUDGED => Some("already_judged"),
        BEING_SAVED => Some("being_saved"),
        NOT_WAITING => Some("not_waiting"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn x(s: &str) -> ExtText {
        ExtText(s.to_string())
    }

    #[test]
    fn the_digest_layout_is_pinned() {
        let mut want = Vec::new();
        for f in ["molt-check-digest-v1", "consulate", "ab", "t", "", "k"] {
            want.extend_from_slice(&u32::try_from(f.len()).expect("short").to_le_bytes());
            want.extend_from_slice(f.as_bytes());
        }
        assert_eq!(check_digest_bytes(Book::Consulate, "ab", Some(&x("t")), None, Some(&x("k"))), want);
    }

    #[test]
    fn the_name_of_a_customers_names_is_pinned() {
        let mut want = Vec::new();
        for f in ["molt-check-customer-name-v1", "ab", "n", "u"] {
            want.extend_from_slice(&u32::try_from(f.len()).expect("short").to_le_bytes());
            want.extend_from_slice(f.as_bytes());
        }
        assert_eq!(customer_name_id("ab", &x("n"), Some(&x("u")), None), sha256_hex(&want));
        assert_ne!(customer_name_id("ab", &x("nu"), None, None), customer_name_id("ab", &x("n"), Some(&x("u")), None));
        for f in ["home", "h"] {
            want.extend_from_slice(&u32::try_from(f.len()).expect("short").to_le_bytes());
            want.extend_from_slice(f.as_bytes());
        }
        assert_eq!(customer_name_id("ab", &x("n"), Some(&x("u")), Some(&x("h"))), sha256_hex(&want));
        assert_ne!(customer_name_id("ab", &x("n"), Some(&x("h")), None), customer_name_id("ab", &x("n"), None, Some(&x("h"))));
    }

    #[test]
    fn the_name_of_a_partners_words_is_pinned() {
        let mut want = Vec::new();
        for f in ["molt-check-partner-words-v1", "ab", "n", "d"] {
            want.extend_from_slice(&u32::try_from(f.len()).expect("short").to_le_bytes());
            want.extend_from_slice(f.as_bytes());
        }
        assert_eq!(partner_words_id("ab", "n", "d", &[]), sha256_hex(&want));
        assert_ne!(partner_words_id("ab", "nd", "", &[]), partner_words_id("ab", "n", "d", &[]));
        let of = |r: &[&str]| partner_words_id("ab", "n", "d", &r.iter().map(ToString::to_string).collect::<Vec<_>>());
        assert!(of(&[]) != of(&["a"]) && of(&["a", "b"]) != of(&["ab"]));
    }

    #[test]
    fn a_name_is_part_of_the_text() {
        let f = |name: &str| ExtFile { name: x(name), mime: x("text/plain"), size: 1, sha256: "a".repeat(64) };
        assert_eq!(text_with_files(Some(x("t")), &[]), Some(x("t")));
        assert_eq!(text_with_files(None, &[]), None);
        assert_eq!(text_with_files(None, &[f("a.txt")]), Some(x("files:\na.txt (text/plain)")));
        assert_eq!(text_with_files(Some(x("t")), &[f("../b\n\u{202e}.txt"), f("c")]), Some(x("t\n\nfiles:\nb.txt (text/plain)\nc (text/plain)")));
    }

    #[test]
    fn only_a_small_text_file_is_checkable() {
        let f = |mime: &str, size| is_checkable(&ExtFile { name: x("a"), mime: x(mime), size, sha256: "a".repeat(64) });
        for mime in ["text/plain", "Text/Markdown; charset=utf-8", "text/csv", "application/json", "text/html"] {
            assert!(f(mime, CHECKED_FILE_MAX) && !f(mime, CHECKED_FILE_MAX + 1), "{mime}");
        }
        for mime in ["application/pdf", "image/svg+xml", "text/javascript", "text/plainer", ""] {
            assert!(!f(mime, 1), "{mime}");
        }
    }

    #[test]
    fn the_name_of_a_file_says_what_it_is_too() {
        let f = |name: &str| is_checkable(&ExtFile { name: x(name), mime: x("text/plain"), size: 1, sha256: "a".repeat(64) });
        assert!(["a.txt", "a.MD", "a", "a.pdf.txt", "a.other"].into_iter().all(f));
        assert!(!["a.pdf", "a.PDF", "a.svg", "a.docx", "a.txt.zip", "a.pdf\u{202e}"].into_iter().any(f));
    }

    #[test]
    fn content_of_another_format_is_no_text() {
        for text in ["", "hello", "P", "a PK\u{3}\u{4}", "\u{feff}one"] {
            assert!(is_text(text), "{text:?}");
        }
        for other in ["%PDF-1.7", "\n\n %PDF-1.7", "PK\u{3}\u{4}x", "GIF89a", "{\\rtf1 a}", "a\0b"] {
            assert!(!is_text(other), "{other:?}");
        }
        let late = |n: usize| " ".repeat(n) + "%PDF-1.7";
        assert!(!is_text(&late(1_023)) && is_text(&late(1_024)));
    }

    #[test]
    fn the_name_of_a_files_text_is_pinned() {
        let mut want = Vec::new();
        for f in ["molt-check-file-v1", "diplomacy", "ab"] {
            want.extend_from_slice(&u32::try_from(f.len()).expect("short").to_le_bytes());
            want.extend_from_slice(f.as_bytes());
        }
        assert_eq!(file_text_id(Book::Diplomacy, "ab"), sha256_hex(&want));
    }

    #[test]
    fn every_part_moves_the_digest() {
        let d = |s, id, t, j, i| check_digest(s, id, Some(&x(t)), Some(&x(j)), Some(&x(i)));
        let all = [
            d(Book::Consulate, "a", "b", "c", "d"),
            d(Book::Diplomacy, "a", "b", "c", "d"),
            d(Book::Consulate, "ab", "", "c", "d"),
            d(Book::Consulate, "a", "", "bc", "d"),
            d(Book::Consulate, "a", "b", "", "cd"),
            d(Book::Consulate, "a", "b", "cd", ""),
        ];
        let distinct: std::collections::BTreeSet<_> = all.iter().collect();
        assert_eq!(distinct.len(), all.len());
    }

    #[test]
    fn only_two_words_count() {
        assert_eq!(CheckResult::of_word("OK"), Some(CheckResult::Ok));
        assert_eq!(CheckResult::of_word("REJECTED"), Some(CheckResult::Rejected));
        for w in ["ok", "OK.", " OK", "OK\n", "Rejected", "", "OK REJECTED"] {
            assert_eq!(CheckResult::of_word(w), None, "{w:?}");
        }
    }

    #[test]
    fn a_refusal_nobody_need_repeat_has_a_code() {
        let code = |why| refusal_code(&crate::MoltError::Check(why).to_string());
        assert_eq!([JUDGED, BEING_SAVED, NOT_WAITING].map(code), [Some("already_judged"), Some("being_saved"), Some("not_waiting")]);
        assert_eq!(code("not saved, try again"), None);
    }

    #[test]
    fn debug_shows_no_text() {
        let item = CheckItem {
            store: Book::Consulate,
            id: "a".into(),
            digest: "b".into(),
            text: Some(x("marker")),
            json: Some(x("marker")),
            idempotency_key: Some(x("marker")),
        };
        assert!(!format!("{item:?}").contains("marker"));
    }
}
