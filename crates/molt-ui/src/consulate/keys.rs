// SPDX-License-Identifier: GPL-3.0-or-later
//! The table of the API keys: search, filter, order and pages, what the
//! decided cards tell about a key, and the vault entries named after it.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use molt_core::consulate::{KeyView, KeysView, KEYS_MAX};
use molt_core::vault::{VaultDepositState, VaultView, VAULT_NAME_MAX};
use molt_core::ProposalView;

use super::{fill, key_name, ConsulateUi, Secret, ToVault};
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
    pub(crate) kind: String,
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
    /// The vault takes deposits.
    pub(crate) vault_on: bool,
    /// How the decided deposits ended, by proposal: in the vault or not.
    pub(crate) votes: BTreeMap<u64, bool>,
}

fn at(p: &ProposalView) -> Option<u64> {
    Some(p.applied_at).filter(|t| *t > 0)
}

impl Facts {
    pub(crate) fn of(decided: &[ProposalView], vault: Option<&VaultView>, deposits: &[ProposalView], declined: &[ProposalView]) -> Self {
        let text = |p: &ProposalView, f: &str| p.payload.get(f).and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
        let number = |p: &ProposalView, f: &str| p.payload.get(f).and_then(serde_json::Value::as_u64).and_then(|n| u32::try_from(n).ok());
        let dates = decided
            .iter()
            .filter(|p| p.void.is_none() && text(p, "op") == "key_set")
            .filter_map(|p| Some(((text(p, "key"), number(p, "rev")?), (number(p, "gen")?, at(p)?))))
            .collect();
        let entries = vault.iter().flat_map(|v| &v.deposits).map(|d| {
            let open = d.state == VaultDepositState::Pending;
            let applied = deposits.iter().filter(|p| text(p, "op") == "deposit" && text(p, "depositor") == d.depositor && text(p, "name") == d.name);
            Entry {
                id: d.secret_id.clone(),
                name: d.name.clone(),
                kind: d.kind.clone(),
                by: d.depositor.clone(),
                at: if open { None } else { applied.filter_map(at).max() },
                open,
                mine: d.mine,
            }
        });
        let vault_on = vault.is_some_and(|v| v.real && v.base_pending.is_none());
        let votes = deposits.iter().map(|p| (p.id.0, p.void.is_none())).chain(declined.iter().map(|p| (p.id.0, false)));
        Facts { dates, entries: entries.collect(), vault_on, votes: votes.collect() }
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

/// The kind of an API key's entry.
pub(crate) const VAULT_KIND: &str = "key";

/// What of the key id an entry's name ends with; the short id on screen is
/// too short to tell two keys apart.
fn vault_tag(key: &str) -> &str {
    key.get(..12).unwrap_or(key)
}

fn belongs(e: &Entry, key: &str) -> bool {
    e.kind == VAULT_KIND && e.name.ends_with(&format!(" · {}", vault_tag(key)))
}

/// Every vault entry named after the key, newest first. What lies in it
/// nobody but a reader knows.
pub(crate) fn entry_lines(l: &Lexicon, f: &Facts, k: &KeyView) -> Vec<EntryLine> {
    let renewed = f.dates(k).renewed;
    let mut found: Vec<&Entry> = f.entries.iter().filter(|e| belongs(e, &k.key)).collect();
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
    let tag = vault_tag(key);
    let own = f.entries.iter().filter(|e| e.mine && !e.open && belongs(e, key));
    if let Some(e) = own.max_by_key(|e| e.at) {
        return e.name.clone();
    }
    let room = VAULT_NAME_MAX - "API key  · ".chars().count() - tag.chars().count();
    let name: String = name.chars().take(room).collect();
    match name.trim() {
        "" => format!("API key · {tag}"),
        name => format!("API key {name} · {tag}"),
    }
}

/// `key` while it still has the secret of generation `gen`.
pub(crate) fn key_with<'a>(v: &'a KeysView, key: &str, gen: u32) -> Option<&'a KeyView> {
    v.keys.iter().find(|k| k.key == key && k.gen == gen)
}

/// `Consulate.secret-put`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WayIn {
    Free,
    Sending,
    Voting,
    Inside,
    /// The key has another secret by now, or is revoked.
    Outdated,
    /// Its vote ended without a deposit.
    Declined,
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
                && (want.is_empty() || k.desc.to_lowercase().contains(&want) || k.key.contains(&want))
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

    /// The way of `s` into the vault, and the name it goes under; `""` while
    /// it cannot go.
    pub(crate) fn way_in(&self, s: &Secret) -> (WayIn, String) {
        let Some(v) = &self.keys else { return (WayIn::Free, String::new()) };
        let Some(k) = key_with(v, &s.key, s.gen).filter(|_| s.vault != ToVault::Outdated) else {
            return (WayIn::Outdated, String::new());
        };
        if !self.key_facts.vault_on {
            return (WayIn::Free, String::new());
        }
        let way = match s.vault {
            ToVault::Sending => WayIn::Sending,
            ToVault::Proposed(id) => match self.key_facts.votes.get(&id) {
                None => WayIn::Voting,
                Some(true) => WayIn::Inside,
                Some(false) => WayIn::Declined,
            },
            _ => WayIn::Free,
        };
        (way, vault_name(&self.key_facts, &s.key, &key_name(k)))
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
    const SHOP: &str = "API key shop · ab1200000000";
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
        VaultDepositView { secret_id: id.into(), name: SHOP.into(), kind: "key".into(), depositor: by.into(), state, mine: by == "alice", ..Default::default() }
    }

    #[test]
    fn the_cards_date_a_change_and_the_renewal() {
        let f = Facts::of(&[set(1, 1, 10), set(2, 2, 20), set(3, 2, 30)], None, &[], &[]);
        assert_eq!(f.dates(&key(3, 2)), Dates { changed: Some(30 * DAY), renewed: Some(20 * DAY) });
        assert_eq!(f.dates(&key(1, 1)).renewed, None);
        // the card that renewed it is no longer held: no date is made up
        let f = Facts::of(&[set(3, 2, 30)], None, &[], &[]);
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
        let dep = |by: &str, day: u64| card(json!({"op": "deposit", "depositor": by, "name": SHOP}), day * DAY);
        let f = Facts::of(&[set(1, 1, 10), set(2, 2, 20)], Some(&view), &[dep("alice", 12), dep("bob", 25)], &[]);
        let lines: Vec<_> = entry_lines(&Lexicon::en(), &f, &key(2, 2)).into_iter().map(|l| (l.text, l.old)).collect();
        assert_eq!(lines, [
            ("Vault entry with this name: by carol, vote open".to_string(), false),
            (format!("Vault entry with this name: by bob, {}", date(25 * DAY)), false),
            (format!("Vault entry with this name: by alice, {} - before the last renewal", date(12 * DAY)), true),
        ]);
        // the renewed secret goes under the name this seat used before
        assert_eq!(vault_name(&f, KEY, "renamed"), SHOP);
        assert_eq!(vault_name(&Facts::default(), KEY, "renamed"), "API key renamed · ab1200000000");
        let long = vault_name(&Facts::default(), KEY, &"x".repeat(500));
        assert_eq!(long.chars().count(), VAULT_NAME_MAX);
        assert_eq!(vault_name(&Facts::default(), KEY, ""), "API key · ab1200000000");
    }

    fn sealed(name: &str, kind: &str) -> VaultView {
        let d = VaultDepositView { name: name.into(), kind: kind.into(), ..deposit("s1", "alice", VaultDepositState::Sealed) };
        VaultView { real: true, deposits: vec![d], ..Default::default() }
    }

    /// Two keys can share a short id; an entry belongs to the one it names.
    #[test]
    fn another_keys_entry_is_not_replaced() {
        const OTHER: &str = "ab12ffffffffffffffffffffffffffff";
        let mine = vault_name(&Facts::default(), OTHER, "press");
        for (view, why) in [(sealed(&mine, "key"), "another key"), (sealed(&vault_name(&Facts::default(), KEY, "old"), "text"), "another kind")] {
            let f = Facts::of(&[], Some(&view), &[], &[]);
            assert_eq!(vault_name(&f, KEY, "shop"), vault_name(&Facts::default(), KEY, "shop"), "{why}");
            assert!(entry_lines(&Lexicon::en(), &f, &key(1, 1)).is_empty(), "{why}");
        }
        let f = Facts::of(&[], Some(&sealed(&vault_name(&Facts::default(), KEY, "old"), "key")), &[], &[]);
        assert_eq!(vault_name(&f, KEY, "shop"), vault_name(&Facts::default(), KEY, "old"));
    }

    #[test]
    fn a_void_change_dates_nothing() {
        let void = |p: ProposalView| ProposalView { void: Some("taken".into()), ..p };
        let f = Facts::of(&[set(1, 1, 10), set(2, 2, 20), void(set(2, 1, 25))], None, &[], &[]);
        assert_eq!(f.dates(&key(2, 2)), Dates { changed: Some(20 * DAY), renewed: Some(20 * DAY) });
    }

    /// Named by the feature list alone, or with its base still on the way:
    /// the engine takes no deposit.
    #[test]
    fn only_a_vault_that_takes_deposits_counts() {
        let on = |v: VaultView| Facts::of(&[], Some(&v), &[], &[]).vault_on;
        assert!(on(VaultView { real: true, ..Default::default() }));
        assert!(!on(VaultView::default()));
        let pending = Some(molt_core::vault::VaultBaseProgress { have: 1, size: 2 });
        assert!(!on(VaultView { real: true, base_pending: pending, ..Default::default() }));
    }

    #[test]
    fn a_part_of_the_id_finds_a_key() {
        let mut st = ConsulateUi::default();
        let k = KeyView { key: "ab12cd34ef560000000000000000beef".into(), ..key(1, 1) };
        st.keys = Some(KeysView {
            mode: molt_core::consulate::Mode { rev: 1, value: molt_core::consulate::ModeValue::On, off_rev: 0 },
            settings: Default::default(),
            keys: vec![k],
            revoked: Vec::new(),
        });
        for (search, hits) in [("ab12", 1), ("cd34", 1), ("beef", 1), ("77", 0)] {
            st.key_query.search = search.into();
            assert_eq!(st.key_page(0).hits, hits, "{search}");
        }
    }
}
