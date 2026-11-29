use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use hmac::{Hmac, Mac};
use serde::{de::DeserializeOwned, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::{Result, StoreError};

pub(super) type Tag = [u8; 32];

/// Names are opaque to the platform. The catalog key cannot decrypt any message.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum KeyId {
    Catalog,
    Binding([u8; 32]),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyError {
    Unavailable,
    AlreadyExists,
    RandomUnavailable,
}

/// Implement using the application's OS vault. Never implement `load` as get-or-create.
/// `create` is atomic, durable and insert-only; `remove` is durable and idempotent.
/// The catalog key must be accessible for revocation even when private UI is locked.
pub trait KeyProvider: Send + Sync {
    fn load(&self, id: &KeyId) -> std::result::Result<Option<CacheKey>, KeyError>;
    fn create(&self, id: &KeyId, key: &CacheKey) -> std::result::Result<(), KeyError>;
    fn remove(&self, id: &KeyId) -> std::result::Result<(), KeyError>;
}

/// Not serializable, printable or implicitly cloneable.
pub struct CacheKey(Zeroizing<[u8; 32]>);

impl CacheKey {
    pub fn generate() -> std::result::Result<Self, KeyError> {
        let mut bytes = Zeroizing::new([0; 32]);
        getrandom::getrandom(bytes.as_mut()).map_err(|_| KeyError::RandomUnavailable)?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

pub(super) fn existing(provider: &dyn KeyProvider, id: &KeyId) -> Result<CacheKey> {
    provider.load(id)?.ok_or(StoreError::MissingKey)
}

/// Only call for a *new* database or an explicitly pending, never-written binding.
pub(super) fn provision(provider: &dyn KeyProvider, id: &KeyId) -> Result<CacheKey> {
    if let Some(key) = provider.load(id)? {
        return Ok(key);
    }
    let key = CacheKey::generate()?;
    match provider.create(id, &key) {
        Ok(()) => Ok(key),
        Err(KeyError::AlreadyExists) => existing(provider, id),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn random_tag() -> Result<Tag> {
    let mut tag = [0; 32];
    getrandom::getrandom(&mut tag).map_err(|_| KeyError::RandomUnavailable)?;
    Ok(tag)
}

fn framed(domain: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut out = b"nf-private-store/v1\0".to_vec();
    for field in std::iter::once(domain).chain(parts.iter().copied()) {
        out.extend_from_slice(&(field.len() as u64).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

pub(super) fn tag(key: &CacheKey, domain: &[u8], parts: &[&[u8]]) -> Tag {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key.as_bytes()).expect("32-byte key");
    mac.update(&framed(domain, parts));
    mac.finalize().into_bytes().into()
}

fn aead(key: &CacheKey) -> XChaCha20Poly1305 {
    // Domain separation: the vault secret itself is never used as a stream-cipher key.
    let subkey = Zeroizing::new(tag(key, b"xchacha20-poly1305", &[]));
    XChaCha20Poly1305::new((&*subkey).into())
}

pub(super) fn seal<T: Serialize>(
    key: &CacheKey,
    domain: &[u8],
    fields: &[&[u8]],
    value: &T,
) -> Result<Vec<u8>> {
    let clear = Zeroizing::new(serde_json::to_vec(value).map_err(|_| StoreError::Integrity)?);
    let mut nonce = [0; 24];
    getrandom::getrandom(&mut nonce).map_err(|_| KeyError::RandomUnavailable)?;
    let sealed = aead(key)
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: clear.as_slice(),
                aad: &framed(domain, fields),
            },
        )
        .map_err(|_| StoreError::Integrity)?;
    let mut bytes = Vec::with_capacity(nonce.len() + sealed.len());
    bytes.extend_from_slice(&nonce);
    bytes.extend_from_slice(&sealed);
    Ok(bytes)
}

pub(super) fn unseal<T: DeserializeOwned>(
    key: &CacheKey,
    domain: &[u8],
    fields: &[&[u8]],
    bytes: &[u8],
) -> Result<T> {
    if bytes.len() < 24 + 16 {
        return Err(StoreError::Integrity);
    }
    let (nonce, ciphertext) = bytes.split_at(24);
    let clear = Zeroizing::new(
        aead(key)
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: &framed(domain, fields),
                },
            )
            .map_err(|_| StoreError::Integrity)?,
    );
    serde_json::from_slice(clear.as_slice()).map_err(|_| StoreError::Integrity)
}
