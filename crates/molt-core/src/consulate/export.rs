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

use serde::{Deserialize, Deserializer, Serialize};

use super::bots::{check_account, ImportState, CUSTOMERS_MAX};
use super::bridge::{check_context, put_len, put_u64, NAME_MAX};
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

impl Export {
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
        if self.provider != "telegram" {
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
