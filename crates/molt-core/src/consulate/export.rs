// SPDX-License-Identifier: GPL-3.0-or-later

//! The list of customers a bridge exports, version 1, and the digest an
//! `import_set` names. The format is the bridge's (moltbridge
//! `05_customer_export.md`); its test vector is pinned here.
//!
//! ```text
//! digest   = SHA-256(L("molt-customer-export-v1") L(salt) L(provider) L(account) L(le64 made_at) L(le32 count)
//!            count * customer)
//! customer = L(context) L(state) L(reachable) L(name) L(username or "")
//! ```

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize};

use super::bots::{check_account, ImportState, CUSTOMERS_MAX, IMPORT_PART};
use super::bridge::{check_context, is_typed_address, put_len, put_u64, NAME_MAX};
use super::hex_field;
use crate::ext_store::{put_all, sha256_hex, tagged, ExtText};
use crate::put_bytes;

/// The longest username in the file, bytes; it comes from Telegram.
const USERNAME_MAX: usize = 64;

/// The format's name and the digest's tag.
pub const FORMAT: &str = "molt-customer-export-v1";

/// One customer of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exported {
    /// The chat id as text.
    pub context: ExtText,
    /// Whether the bridge serves or blocks them.
    pub state: ImportState,
    /// Whether the bot can still write to them.
    pub reachable: bool,
    /// First and last name; may be empty.
    pub name: ExtText,
    /// Without `@`.
    #[serde(deserialize_with = "present")]
    pub username: Option<ExtText>,
}

/// A whole list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Export {
    /// [`FORMAT`].
    pub format: String,
    /// 32 random bytes, 64 hex.
    pub salt: String,
    /// The messenger.
    pub provider: String,
    /// The bot's account there.
    pub account: String,
    /// When, unix seconds.
    pub made_at: u64,
    /// By the bytes of the context, each once.
    pub customers: Vec<Exported>,
    /// What the bridge computed.
    pub digest: String,
}

/// serde takes a missing `Option` for `null` otherwise.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ExtText>, D::Error> {
    Option::deserialize(d)
}

const OTHER_TENANT: &str = "of another organisation than the bot";

fn same_tenant(account: &str, context: &str) -> bool {
    account.split_once('/').zip(context.split_once('/')).is_some_and(|((a, _), (b, _))| a == b)
}

/// Whom a line of a list for the `teams` bot of `account` names: the user object
/// id, with or without `<tenant id>/` before it, then the name, a blank, comma or
/// semicolon between them. The chat id and the name.
///
/// # Errors
/// What is wrong with it.
pub fn person_of(account: &str, line: &str) -> Result<(String, String), &'static str> {
    let between = |c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"');
    let line = line.trim_matches(between);
    let (id, name) = line.split_once(between).unwrap_or((line, ""));
    let id = id.to_ascii_lowercase();
    let tenant = account.split('/').next().unwrap_or_default();
    let context = if id.contains('/') { id } else { format!("{tenant}/{id}") };
    if check_context("teams", &context).is_err() {
        return Err("begins with no user object id");
    }
    if !same_tenant(account, &context) {
        return Err(OTHER_TENANT);
    }
    let name = name.trim_matches(between);
    if name.is_empty() {
        return Err("no name");
    }
    if name.len() > NAME_MAX || name.chars().any(char::is_control) {
        return Err("no plain name");
    }
    Ok((context, name.to_string()))
}

impl Export {
    /// The list of mail contacts a member typed for the bot's own address
    /// `account`: small letters, by their bytes, each once.
    ///
    /// # Errors
    /// The first fault, one line; it names the place, not the address.
    pub fn of_addresses(account: &str, typed: &[String], salt: &[u8; 32], made_at: u64) -> Result<Self, String> {
        if !(1..=IMPORT_PART).contains(&typed.len()) {
            return Err(format!("addresses: 1 to {IMPORT_PART}"));
        }
        let mut all = BTreeSet::new();
        for (i, a) in typed.iter().enumerate() {
            let a = a.trim().to_ascii_lowercase();
            if !is_typed_address(&a) {
                return Err(format!("address {}: no plain mail address", i + 1));
            }
            if a == account {
                return Err(format!("address {}: the bot's own", i + 1));
            }
            all.insert(a);
        }
        Self::typed("email", account, all.into_iter().map(|a| (a, String::new())), salt, made_at)
    }

    /// The list of people a member typed for the `teams` bot of `account`, one
    /// line each: [`person_of`]. A blank line counts, and says nothing.
    ///
    /// # Errors
    /// The first fault, one line; it names the line, not the person.
    pub fn of_people(account: &str, lines: &[String], salt: &[u8; 32], made_at: u64) -> Result<Self, String> {
        let mut all = BTreeMap::new();
        for (i, line) in lines.iter().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
            let fault = |what: &str| format!("line {}: {what}", i + 1);
            let (context, name) = person_of(account, line).map_err(fault)?;
            if all.insert(context, name).is_some() {
                return Err(fault("the same person twice"));
            }
        }
        if !(1..=CUSTOMERS_MAX).contains(&all.len()) {
            return Err(format!("people: 1 to {CUSTOMERS_MAX}"));
        }
        Self::typed("teams", account, all.into_iter(), salt, made_at)
    }

    fn typed(provider: &str, account: &str, who: impl Iterator<Item = (String, String)>, salt: &[u8; 32], made_at: u64) -> Result<Self, String> {
        let one = |(context, name)| Exported { context: ExtText(context), state: ImportState::Active, reachable: true, name: ExtText(name), username: None };
        let mut list = Self {
            format: FORMAT.to_string(),
            salt: hex::encode(salt),
            provider: provider.to_string(),
            account: account.to_string(),
            made_at,
            customers: who.map(one).collect(),
            digest: String::new(),
        };
        list.digest = list.computed_digest();
        list.check()?;
        Ok(list)
    }

    /// Reads a file and checks all of it, the digest too.
    ///
    /// # Errors
    /// The first fault, one line; never a value from the file.
    pub fn read(json: &[u8]) -> Result<Self, String> {
        let list: Self = serde_json::from_slice(json).map_err(|e| format!("line {}: not a customer export", e.line()))?;
        list.check()?;
        Ok(list)
    }

    /// The rules of the format.
    ///
    /// # Errors
    /// The first fault, one line; never a value from the file.
    pub fn check(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err("format: unknown".to_string());
        }
        hex_field("salt", &self.salt, 64)?;
        if !matches!(self.provider.as_str(), "telegram" | "email" | "teams") {
            return Err("provider: unknown".to_string());
        }
        check_account(&self.provider, &self.account)?;
        if self.customers.len() > CUSTOMERS_MAX {
            return Err(format!("customers: at most {CUSTOMERS_MAX}"));
        }
        for (i, c) in self.customers.iter().enumerate() {
            let fault = |what: &str| Err(format!("customer {}: {what}", i + 1));
            if check_context(&self.provider, &c.context.0).is_err() {
                return fault("context");
            }
            if self.provider == "teams" && !same_tenant(&self.account, &c.context.0) {
                return fault(OTHER_TENANT);
            }
            if i > 0 && self.customers[i - 1].context.0.as_bytes() >= c.context.0.as_bytes() {
                return fault("order");
            }
            if c.name.0.len() > NAME_MAX {
                return fault("name");
            }
            if c.username.as_ref().is_some_and(|u| u.0.is_empty() || u.0.len() > USERNAME_MAX || u.0.starts_with('@')) {
                return fault("username");
            }
        }
        if self.digest != self.computed_digest() {
            return Err("digest: does not fit".to_string());
        }
        Ok(())
    }

    /// What the digest is over. A salt that is no hex enters as nothing;
    /// [`Export::check`] refuses it.
    #[must_use]
    pub fn digest_bytes(&self) -> Vec<u8> {
        let mut out = tagged(FORMAT);
        put_bytes(&mut out, &hex::decode(&self.salt).unwrap_or_default());
        put_all(&mut out, &[&self.provider, &self.account]);
        put_u64(&mut out, self.made_at);
        put_len(&mut out, self.customers.len());
        for c in &self.customers {
            put_bytes(&mut out, c.context.0.as_bytes());
            put_bytes(&mut out, &[if c.state == ImportState::Active { 1 } else { 2 }]);
            put_bytes(&mut out, &[u8::from(c.reachable)]);
            put_all(&mut out, &[&c.name.0, c.username.as_ref().map_or("", |u| &u.0)]);
        }
        out
    }

    /// The digest of its content, whatever the file says.
    #[must_use]
    pub fn computed_digest(&self) -> String {
        sha256_hex(&self.digest_bytes())
    }
}

#[cfg(test)]
mod tests;
