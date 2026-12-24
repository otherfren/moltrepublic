// SPDX-License-Identifier: GPL-3.0-or-later

//! The Consulate's API keys: text form, what is derived from the secret, and
//! the check of a presented one (`docs_archive/consulate/consulate.md`).

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hkdf::Hkdf;
use hmac::{Hmac, Mac as _};
use molt_core::ext_store::{key_cancel_bytes, key_confirm_bytes, key_request_bytes, request_salt_bytes};
use sha2::Sha256;
use subtle::{Choice, ConstantTimeEq as _};
use zeroize::Zeroizing;

use crate::{identity_sign, os_random, SigningKey, StorageError};

const PREFIX: &str = "mrk_";
const ID_LEN: usize = 16;
const SECRET_TEXT_LEN: usize = 43;

/// An API key with its secret. `Debug` prints only the id; the secret is
/// wiped on drop.
pub struct ConsulateKey {
    id: String,
    secret: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for ConsulateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ConsulateKey({})", self.id)
    }
}

/// Which of a record's public keys a presented key matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMatch {
    /// The current one.
    Current,
    /// The one before the last renewal.
    Previous,
}

/// The public keys a key id authenticates now, 64 hex each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedKeys {
    /// The current one.
    pub pk: String,
    /// The one before, only while its overlap runs.
    pub previous: Option<String>,
}

impl ConsulateKey {
    /// A new key: random id, random secret.
    ///
    /// # Errors
    /// No randomness from the system.
    pub fn draw() -> Result<Self, StorageError> {
        Self::draw_for(&hex::encode(os_random::<8>()?))
    }

    /// A new secret for a key id that stays: a renewal.
    ///
    /// # Errors
    /// Not a key id, or no randomness from the system.
    pub fn draw_for(id: &str) -> Result<Self, StorageError> {
        if !is_key_id(id) {
            return Err(StorageError::Crypto("not a key id".to_string()));
        }
        Ok(Self { id: id.to_string(), secret: Zeroizing::new(os_random()?) })
    }

    /// Reads `mrk_<16 hex>_<43 base64url>`, nothing looser.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let rest = text.strip_prefix(PREFIX)?;
        let id = rest.get(..ID_LEN).filter(|id| is_key_id(id))?;
        // by position: base64url has `_` in its alphabet
        let secret = rest.get(ID_LEN..)?.strip_prefix('_')?;
        if secret.len() != SECRET_TEXT_LEN {
            return None;
        }
        let mut buf = Zeroizing::new([0u8; 36]);
        let n = URL_SAFE_NO_PAD.decode_slice(secret, buf.as_mut()).ok()?;
        let mut bytes = Zeroizing::new([0u8; 32]);
        bytes.copy_from_slice(buf.get(..n).filter(|b| b.len() == 32)?);
        Some(Self { id: id.to_string(), secret: bytes })
    }

    /// The text the client gets.
    #[must_use]
    pub fn to_text(&self) -> Zeroizing<String> {
        let mut buf = Zeroizing::new([0u8; SECRET_TEXT_LEN]);
        URL_SAFE_NO_PAD
            .encode_slice(self.secret.as_ref(), buf.as_mut())
            .expect("32 bytes are 43 characters");
        // full size at once: a grown string leaves its old buffer behind
        let mut out = Zeroizing::new(String::with_capacity(PREFIX.len() + ID_LEN + 1 + SECRET_TEXT_LEN));
        out.push_str(PREFIX);
        out.push_str(&self.id);
        out.push('_');
        out.push_str(std::str::from_utf8(buf.as_ref()).expect("base64 is ASCII"));
        out
    }

    /// The key id, 16 hex.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// `HKDF(secret, "molt-consulate-key-v1", tag ‖ le32|id| ‖ id)`.
    fn derive(&self, tag: &str) -> Zeroizing<[u8; 32]> {
        let hk = Hkdf::<Sha256>::new(Some(b"molt-consulate-key-v1"), self.secret.as_ref());
        let mut info = tag.as_bytes().to_vec();
        molt_core::put_bytes(&mut info, self.id.as_bytes());
        let mut okm = Zeroizing::new([0u8; 32]);
        hk.expand(&info, okm.as_mut()).expect("32 bytes is a valid HKDF output length");
        okm
    }

    fn signing_key(&self) -> SigningKey {
        SigningKey::from_bytes(&self.derive("sign"))
    }

    fn pk_bytes(&self) -> [u8; 32] {
        self.signing_key().verifying_key().to_bytes()
    }

    /// The public key the chain records, 64 hex.
    #[must_use]
    pub fn pk(&self) -> String {
        hex::encode(self.pk_bytes())
    }

    /// The salt of the request this key makes under `idem`, 64 hex.
    #[must_use]
    pub fn request_salt(&self, rid: &str, idem: &str) -> String {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(self.derive("salt").as_ref()).expect("HMAC takes any key length");
        mac.update(&request_salt_bytes(rid, &self.id, idem));
        hex::encode(mac.finalize().into_bytes())
    }

    /// `key_sig` on a request.
    #[must_use]
    pub fn sign_request(&self, rid: &str, request: &str) -> String {
        identity_sign(&self.signing_key(), &key_request_bytes(rid, &self.id, request))
    }

    /// `key_sig` on a withdrawal.
    #[must_use]
    pub fn sign_cancel(&self, rid: &str, request: &str) -> String {
        identity_sign(&self.signing_key(), &key_cancel_bytes(rid, &self.id, request))
    }

    /// `key_sig` on a confirmation of an answer's `version`, or of a message
    /// with an empty one.
    #[must_use]
    pub fn sign_confirm(&self, rid: &str, target: &str, version: &str) -> String {
        identity_sign(&self.signing_key(), &key_confirm_bytes(rid, &self.id, target, version))
    }
}

/// Whether `id` has the form of a key id.
#[must_use]
pub fn is_key_id(id: &str) -> bool {
    id.len() == ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn matches_pk(derived: &[u8; 32], recorded: Option<&str>) -> Choice {
    let mut pk = [0u8; 32];
    let known = recorded.is_some_and(|r| hex::decode_to_slice(r, &mut pk).is_ok());
    derived.ct_eq(&pk) & Choice::from(u8::from(known))
}

/// Checks a presented key. `lookup` gives what its id accepts now, `None`
/// for an unknown or revoked one; that takes the same path as a wrong secret.
pub fn check_key(
    text: &str,
    lookup: impl FnOnce(&str) -> Option<AcceptedKeys>,
) -> Option<(ConsulateKey, KeyMatch)> {
    let key = ConsulateKey::parse(text)?;
    let accepted = lookup(&key.id);
    let derived = key.pk_bytes();
    let current = matches_pk(&derived, accepted.as_ref().map(|a| a.pk.as_str()));
    let previous = matches_pk(&derived, accepted.as_ref().and_then(|a| a.previous.as_deref()));
    if bool::from(current) {
        Some((key, KeyMatch::Current))
    } else if bool::from(previous) {
        Some((key, KeyMatch::Previous))
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
