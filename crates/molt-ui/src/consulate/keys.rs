// SPDX-License-Identifier: GPL-3.0-or-later
//! The table of the API keys: search, filter, order and pages, what the
//! decided cards tell about a key, and the vault entries named after it.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use molt_core::consulate::{KeyView, KEYS_MAX};
use molt_core::vault::{VaultDepositState, VaultView, VAULT_NAME_MAX};
use molt_core::ProposalView;

use super::{fill, key_name, key_short, ConsulateUi};
use crate::i18n::Lexicon;
use crate::labels::stamp_label;

/// Rows per page.
pub(crate) const KEY_PAGE: usize = 25;

/// What the table is asked for.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct KeyQuery {
    pub(crate) search: String,
    /// 0 all, else [`Stand`] plus one.
    pub(crate) state: i32,
    /// `""` = by name.
    pub(crate) sort: String,
    pub(crate) descending: bool,
    pub(crate) page: usize,
}

/// A key's state, in the order of the filter and the sort.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Stand {
    /// Its new secret waits to be shown.
    Waits,
    /// Its revocation is up for a vote.
    Stopped,
    /// The secret before the renewal still works.
    Overlap,
    Valid,
}

pub(crate) fn stand(k: &KeyView, now: u64) -> Stand {
    if k.to_reveal {
        Stand::Waits
    } else if k.stopped {
        Stand::Stopped
    } else if k.overlap_until.is_some_and(|t| t > now) {
        Stand::Overlap
    } else {
        Stand::Valid
    }
}

/// When a key's blocks applied here, where the cards still tell.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Dates {
    changed: Option<u64>,
    renewed: Option<u64>,
}

/// One vault entry; its content is not known, only its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) by: String,
    /// `None`: the vote is open, or the log has no date.
    pub(crate) at: Option<u64>,
    pub(crate) open: bool,
    pub(crate) mine: bool,
}

/// What the other surfaces say about the keys.
#[derive(Debug, Default, Clone)]
pub(crate) struct Facts {
    dates: BTreeMap<(String, u32), (u32, u64)>,
    pub(crate) entries: Vec<Entry>,
    pub(crate) vault_on: bool,
}

fn at(p: &ProposalView) -> Option<u64> {
    Some(p.applied_at).filter(|t| *t > 0)
}

impl Facts {
    pub(crate) fn of(decided: &[ProposalView], vault: Option<&VaultView>, deposits: &[ProposalView], vault_on: bool) -> Self {
        let text = |p: &ProposalView, f: &str| p.payload.get(f).and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
        let number = |p: &ProposalView, f: &str| p.payload.get(f).and_then(serde_json::Value::as_u64).and_then(|n| u32::try_from(n).ok());
        let dates = decided
            .iter()
            .filter(|p| text(p, "op") == "key_set")
            .filter_map(|p| Some(((text(p, "key"), number(p, "rev")?), (number(p, "gen")?, at(p)?))))
            .collect();
        let entries = vault.iter().flat_map(|v| &v.deposits).map(|d| {
            let open = d.state == VaultDepositState::Pending;
            let applied = deposits.iter().filter(|p| text(p, "op") == "deposit" && text(p, "depositor") == d.depositor && text(p, "name") == d.name);
            Entry {
                id: d.secret_id.clone(),
                name: d.name.clone(),
                by: d.depositor.clone(),
                at: if open { None } else { applied.filter_map(at).max() },
                open,
                mine: d.mine,
            }
        });
        Facts { dates, entries: entries.collect(), vault_on }
    }

    fn dates(&self, k: &KeyView) -> Dates {
        let changed = self.dates.get(&(k.key.clone(), k.rev)).map(|d| d.1);
        let mine = || self.dates.range((k.key.clone(), 0)..=(k.key.clone(), k.rev));
        // the block that brought this secret: the one before it still had another
        let renewed = mine()
            .zip(mine().skip(1))
            .find(|((before, old), (after, new))| before.1 + 1 == after.1 && old.0 < new.0 && new.0 == k.gen)
            .map(|(_, (_, new))| new.1);
        Dates { changed, renewed }
    }
}

/// A line of the open key about one vault entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryLine {
    pub(crate) id: String,
    pub(crate) text: String,
    pub(crate) old: bool,
}

fn date(at: u64) -> String {
    stamp_label(at).split_whitespace().next().unwrap_or_default().to_string()
}

fn names(entry: &str, short: &str) -> bool {
    entry.split(|c: char| !c.is_alphanumeric()).any(|w| w == short)
}

/// Every vault entry whose name holds the key's short id, newest first. What
/// lies in it nobody but a reader knows.
pub(crate) fn entry_lines(l: &Lexicon, f: &Facts, k: &KeyView) -> Vec<EntryLine> {
    let renewed = f.dates(k).renewed;
    let mut found: Vec<&Entry> = f.entries.iter().filter(|e| names(&e.name, key_short(&k.key))).collect();
    found.sort_by_key(|e| (std::cmp::Reverse(e.open), std::cmp::Reverse(e.at), e.id.clone()));
    found
        .into_iter()
        .map(|e| {
            let old = e.at.zip(renewed).is_some_and(|(at, renewed)| at < renewed);
            let mut text = l.cs_vault_entry.replace("{s}", &e.by);
            if e.open {
                text = format!("{text}, {}", l.cs_vault_open);
            } else if let Some(at) = e.at {
                text = format!("{text}, {}", date(at));
            }
            if old {
                text = format!("{text} - {}", l.cs_vault_old);
            }
            EntryLine { id: e.id.clone(), text, old }
        })
        .collect()
}

/// The name a secret goes into the vault under. This seat's own entry for the
/// key keeps its name, so that the new secret takes its place.
fn vault_name(f: &Facts, key: &str, name: &str) -> String {
    let short = key_short(key);
    let own = f.entries.iter().filter(|e| e.mine && !e.open && e.name.starts_with("API key ") && e.name.ends_with(&format!("· {short}")));
    if let Some(e) = own.max_by_key(|e| e.at) {
        return e.name.clone();
    }
    let room = VAULT_NAME_MAX - "API key  · ".chars().count() - short.chars().count();
    let name: String = name.chars().take(room).collect();
    match name.trim() {
        "" => format!("API key · {short}"),
        name => format!("API key {name} · {short}"),
    }
}

/// One page of the table.
pub(crate) struct KeyPage<'a> {
    pub(crate) rows: Vec<&'a KeyView>,
    pub(crate) page: usize,
    pub(crate) pages: usize,
    pub(crate) hits: usize,
}

impl ConsulateUi {
    /// The keys in the order of the table, those found.
    fn found_keys(&self, now: u64) -> Vec<&KeyView> {
        let q = &self.key_query;
        let want = q.search.trim().to_lowercase();
        let hit = |k: &&KeyView| {
            (q.state == 0 || stand(k, now) as i32 + 1 == q.state)
                && (want.is_empty() || k.desc.to_lowercase().contains(&want) || k.key.starts_with(&want))
        };
        let mut rows: Vec<(String, &KeyView)> =
            self.keys.iter().flat_map(|v| &v.keys).filter(hit).map(|k| (key_name(k).to_lowercase(), k)).collect();
        rows.sort_by(|(an, a), (bn, b)| {
            let by = match q.sort.as_str() {
                "short" => a.key.cmp(&b.key),
                "state" => stand(a, now).cmp(&stand(b, now)),
                "open" => a.open.cmp(&b.open),
                "changed" => self.key_facts.dates(a).changed.cmp(&self.key_facts.dates(b).changed),
                _ => an.cmp(bn),
            };
            let by = if q.descending { by.reverse() } else { by };
            let first: Ordering = b.to_reveal.cmp(&a.to_reveal);
            first.then(by).then_with(|| an.cmp(bn)).then_with(|| a.key.cmp(&b.key))
        });
        rows.into_iter().map(|(_, k)| k).collect()
    }

    pub(crate) fn key_page(&self, now: u64) -> KeyPage<'_> {
        let found = self.found_keys(now);
        let hits = found.len();
        let pages = hits.div_ceil(KEY_PAGE).max(1);
        let page = self.key_query.page.min(pages - 1);
        KeyPage { rows: found.into_iter().skip(page * KEY_PAGE).take(KEY_PAGE).collect(), page, pages, hits }
    }

    /// Open `key` on the page it stands on; a filter that hides it goes.
    pub(crate) fn show_key(&mut self, key: &str, now: u64) {
        let place = |st: &Self| st.found_keys(now).iter().position(|k| k.key == key);
        let at = place(self).or_else(|| {
            (self.key_query.search, self.key_query.state) = (String::new(), 0);
            place(self)
        });
        self.key_query.page = at.unwrap_or(0) / KEY_PAGE;
        self.key_open = key.to_string();
    }

    /// The name `s` goes into the vault under.
    pub(crate) fn secret_name(&self, s: &super::Secret) -> String {
        let name = self.keys.iter().flat_map(|v| &v.keys).find(|k| k.key == s.key).map(key_name);
        vault_name(&self.key_facts, &s.key, &name.unwrap_or_default())
    }

    pub(crate) fn key_changed(&self, k: &KeyView) -> String {
        self.key_facts.dates(k).changed.map(date).unwrap_or_default()
    }

    /// How many of the keys there may be, and why there is no room for more.
    pub(crate) fn key_room(&self) -> (String, String) {
        let l = self.lex();
        let Some(v) = &self.keys else { return Default::default() };
        let line = l.cs_keys_of.replace("{a}", &v.keys.len().to_string()).replace("{b}", &KEYS_MAX.to_string());
        (line, if v.keys.len() < KEYS_MAX { String::new() } else { fill(l.cs_keys_full, &KEYS_MAX.to_string()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use molt_core::vault::VaultDepositView;
    use serde_json::json;

    const KEY: &str = "ab120000000000000000000000000000";
    const DAY: u64 = 86_400;

    fn card(payload: serde_json::Value, applied_at: u64) -> ProposalView {
        serde_json::from_value(json!({
            "id": 1, "surface": "consulate", "payload": payload, "approvals": 1, "threshold": 1, "state": "applied", "applied_at": applied_at
        }))
        .expect("card")
    }

    fn set(rev: u32, gen: u32, day: u64) -> ProposalView {
        card(json!({"op": "key_set", "key": KEY, "rev": rev, "gen": gen}), day * DAY)
    }

    fn key(rev: u32, gen: u32) -> KeyView {
        serde_json::from_value(json!({
            "key": KEY, "desc": "shop", "rev": rev, "gen": gen, "limits": molt_core::consulate::KeyLimits::default(),
            "effective": molt_core::consulate::Limits::default(), "stopped": false, "to_reveal": false
        }))
        .expect("key")
    }

    fn deposit(id: &str, by: &str, state: VaultDepositState) -> VaultDepositView {
        VaultDepositView { secret_id: id.into(), name: "API key shop · ab12".into(), depositor: by.into(), state, mine: by == "alice", ..Default::default() }
    }

    #[test]
    fn the_cards_date_a_change_and_the_renewal() {
        let f = Facts::of(&[set(1, 1, 10), set(2, 2, 20), set(3, 2, 30)], None, &[], false);
        assert_eq!(f.dates(&key(3, 2)), Dates { changed: Some(30 * DAY), renewed: Some(20 * DAY) });
        assert_eq!(f.dates(&key(1, 1)).renewed, None);
        // the card that renewed it is no longer held: no date is made up
        let f = Facts::of(&[set(3, 2, 30)], None, &[], false);
        assert_eq!(f.dates(&key(3, 2)), Dates { changed: Some(30 * DAY), renewed: None });
        assert_eq!(f.dates(&key(4, 2)).changed, None);
    }

    #[test]
    fn entries_stand_newest_first_and_an_old_one_says_so() {
        let view = VaultView {
            deposits: vec![
                deposit("s1", "alice", VaultDepositState::Sealed),
                deposit("s2", "bob", VaultDepositState::Committed),
                deposit("s3", "carol", VaultDepositState::Pending),
            ],
            ..Default::default()
        };
        let dep = |by: &str, day: u64| card(json!({"op": "deposit", "depositor": by, "name": "API key shop · ab12"}), day * DAY);
        let f = Facts::of(&[set(1, 1, 10), set(2, 2, 20)], Some(&view), &[dep("alice", 12), dep("bob", 25)], true);
        let lines: Vec<_> = entry_lines(&Lexicon::en(), &f, &key(2, 2)).into_iter().map(|l| (l.text, l.old)).collect();
        assert_eq!(lines, [
            ("Vault entry with this name: by carol, vote open".to_string(), false),
            (format!("Vault entry with this name: by bob, {}", date(25 * DAY)), false),
            (format!("Vault entry with this name: by alice, {} - before the last renewal", date(12 * DAY)), true),
        ]);
        // the renewed secret goes under the name this seat used before
        assert_eq!(vault_name(&f, KEY, "renamed"), "API key shop · ab12");
        assert_eq!(vault_name(&Facts::default(), KEY, "renamed"), "API key renamed · ab12");
        let long = vault_name(&Facts::default(), KEY, &"x".repeat(500));
        assert_eq!(long.chars().count(), VAULT_NAME_MAX);
        assert_eq!(vault_name(&Facts::default(), KEY, ""), "API key · ab12");
    }
}
