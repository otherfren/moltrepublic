// SPDX-License-Identifier: GPL-3.0-or-later

//! The pre-check of client text (`docs/13_client_text_precheck.md`): what a
//! checker is handed, what it may answer, and how a text stands.

use serde::{Deserialize, Serialize};

use crate::ext_store::{put_all, sha256_hex, tagged, Book, ExtText};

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
    /// It ended before anything checked it.
    NotChecked,
    /// In the queue.
    Waiting,
    /// The last run gave no result; it is tried again.
    Failed,
    /// The checker refused it.
    Rejected,
    /// The checker let it through.
    Ok,
    /// A member of this seat let it through.
    Released,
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
    /// What `check_submit` must hand back ([`check_digest`]).
    pub digest: String,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The JSON part as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<ExtText>,
    /// The client's idempotency key.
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
