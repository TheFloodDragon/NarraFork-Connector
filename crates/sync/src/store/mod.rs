//! Local, read-only history snapshots. Only the sync engine can submit a projected page.
//! The host supplies a trusted current identity, device lock state and Unix time in seconds
//! on *every* call, and must discard its already-rendered plaintext on privacy events.
mod crypto;
mod db;
mod maintenance;
mod pages;
#[cfg(test)]
mod tests;

use std::{
    fmt,
    path::Path,
    sync::{Arc, Mutex},
};

use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::model::{Identity, WindowPage};
use crypto::{existing, provision, tag, Tag};
use db::{Header, Scope, State};

pub use crypto::{CacheKey, KeyError, KeyId, KeyProvider};

const MIB: u64 = 1024 * 1024;
const PERMIT_SECS: i64 = 15;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    Database,
    Integrity,
    MissingKey,
    Key(KeyError),
    Unbound,
    StaleIdentity,
    Locked,
    Frozen,
    ClockRollback,
    InvalidTime,
    StalePermit,
    Quota,
    CleanupPending,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "private store: {self:?}")
    }
}
impl std::error::Error for StoreError {}
impl From<rusqlite::Error> for StoreError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}
impl From<KeyError> for StoreError {
    fn from(error: KeyError) -> Self {
        Self::Key(error)
    }
}

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub per_identity_bytes: u64,
    pub global_bytes: u64,
    pub retention_secs: u64,
    pub lease_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_identity_bytes: 128 * MIB,
            global_bytes: 500 * MIB,
            retention_secs: 30 * 86400,
            lease_secs: 15 * 60,
        }
    }
}

impl Limits {
    const NONE: Self = Self {
        per_identity_bytes: 0,
        global_bytes: 0,
        retention_secs: 0,
        lease_secs: 0,
    };

    fn intersect(self, other: Self) -> Self {
        Self {
            per_identity_bytes: self.per_identity_bytes.min(other.per_identity_bytes),
            global_bytes: self.global_bytes.min(other.global_bytes),
            retention_secs: self.retention_secs.min(other.retention_secs),
            lease_secs: self.lease_secs.min(other.lease_secs),
        }
    }

    fn enabled(self) -> bool {
        self.per_identity_bytes > 0
            && self.global_bytes > 0
            && self.retention_secs > 0
            && self.lease_secs > 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceState {
    Locked,
    Unlocked,
}

#[derive(Clone, Copy)]
pub struct Access<'a> {
    subject: &'a Identity,
    now: i64,
    device: DeviceState,
}

impl<'a> Access<'a> {
    pub fn new(subject: &'a Identity, now_unix_secs: i64, device: DeviceState) -> Self {
        Self {
            subject,
            now: now_unix_secs,
            device,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CachePolicy {
    /// Only an explicitly authorized, ordinary, owned narrator may be persisted.
    Owned,
    NoStore,
    /// Shared, sensitive, unknown provenance, or requiring online revalidation.
    OnlineOnly,
}

/// Object-scoped write permission, never a cached decryption or read capability.
#[derive(Debug)]
pub(crate) struct ObjectPermit {
    binding: Tag,
    object: Tag,
    generation: Tag,
    device_generation: u64,
    issued: i64,
}

pub(crate) struct CachedPage {
    pub(crate) page: WindowPage,
    pub(crate) confirmed_at: i64,
    pub(crate) expires_at: i64,
}

impl fmt::Debug for CachedPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CachedPage([private])")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Usage {
    pub identity_bytes: u64,
    pub global_bytes: u64,
}

pub struct Store {
    db: Mutex<Connection>,
    keys: Arc<dyn KeyProvider>,
    salt: Tag,
}

/// Privacy operations never require an unlocked device, an unexpired lease, or a clock
/// advance; a backward clock must not prevent local logout or object deletion.
#[derive(Clone, Copy)]
enum Gate {
    Access,
    Privacy,
    Metadata,
    Unlock,
}

struct Tx<'a> {
    conn: &'a Connection,
    root: &'a CacheKey,
    salt: &'a Tag,
}

impl Tx<'_> {
    fn slots(&self, identity: &Identity) -> (Tag, Tag) {
        let nf = tag(
            self.root,
            b"nf-index",
            &[self.salt, identity.server_id().as_bytes()],
        );
        let binding = self.binding_at(&nf, identity.user_id(), identity.auth_epoch());
        (nf, binding)
    }

    fn binding_at(&self, nf: &Tag, user: &str, epoch: u64) -> Tag {
        tag(
            self.root,
            b"identity-index",
            &[self.salt, nf, user.as_bytes(), &epoch.to_be_bytes()],
        )
    }

    fn current(&self, identity: &Identity) -> Result<(Tag, Tag, Scope)> {
        let (nf, binding) = self.slots(identity);
        let (found, scope) =
            db::scope(self.conn, self.root, self.salt, &nf)?.ok_or(StoreError::Unbound)?;
        if found != binding
            || scope.epoch != identity.auth_epoch()
            || scope.state == State::LoggedOut
        {
            return Err(StoreError::StaleIdentity);
        }
        Ok((nf, binding, scope))
    }

    fn active(&self, identity: &Identity) -> Result<(Tag, Tag, Scope)> {
        let (nf, binding, scope) = self.current(identity)?;
        match scope.state {
            State::Active => Ok((nf, binding, scope)),
            State::Frozen => Err(StoreError::Frozen),
            _ => Err(StoreError::Unbound),
        }
    }

    fn data_key(&self, keys: &dyn KeyProvider, binding: &Tag, scope: &Scope) -> Result<CacheKey> {
        let key = existing(keys, &KeyId::Binding(*binding))?;
        if scope.key_proof != Some(tag(&key, b"binding-key-check", &[self.salt, binding])) {
            return Err(StoreError::Integrity);
        }
        Ok(key)
    }

    fn object(&self, binding: &Tag, narrator: &str) -> Tag {
        tag(
            self.root,
            b"narrator-index",
            &[self.salt, binding, narrator.as_bytes()],
        )
    }
}

impl Store {
    pub fn open(
        path: impl AsRef<Path>,
        keys: Arc<dyn KeyProvider>,
        limits: Limits,
    ) -> Result<Self> {
        let (db, salt) = db::open(
            path.as_ref(),
            keys.as_ref(),
            limits.intersect(Limits::default()),
        )?;
        let store = Self {
            db: Mutex::new(db),
            keys,
            salt,
        };
        // A permanently unavailable retired slot cannot block other NF bindings at startup.
        // Failed cleanup stays durable and the old binding cannot be mounted again.
        let _ = store.retry_key_cleanup();
        Ok(store)
    }

    fn tx<T>(
        &self,
        access: Option<Access<'_>>,
        gate: Gate,
        body: impl FnOnce(&Tx<'_>, &mut Header) -> Result<T>,
    ) -> Result<T> {
        let mut db = self.db.lock().map_err(|_| StoreError::Database)?;
        let txn = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let root = existing(self.keys.as_ref(), &KeyId::Catalog)?;
        let tx = Tx {
            conn: &txn,
            root: &root,
            salt: &self.salt,
        };
        let original = db::header(tx.conn, tx.root, tx.salt)?;
        db::physical_limits(tx.conn, original.limits)?;
        let mut header = original.clone();
        let mut blocked = None;
        if let Some(a) = access {
            let valid = a.now >= 0 && a.now <= i64::MAX - Limits::default().retention_secs as i64;
            if !valid || a.now < header.clock {
                if !matches!(gate, Gate::Privacy) {
                    blocked = Some(if valid {
                        StoreError::ClockRollback
                    } else {
                        StoreError::InvalidTime
                    });
                }
            } else {
                header.clock = a.now;
            }
            if a.device == DeviceState::Locked && !header.locked {
                header.locked = true;
                header.device_generation = header
                    .device_generation
                    .checked_add(1)
                    .ok_or(StoreError::Integrity)?;
            }
            if matches!(gate, Gate::Access) && header.locked {
                blocked = Some(StoreError::Locked);
            }
            if matches!(gate, Gate::Unlock) && a.device != DeviceState::Unlocked {
                blocked = Some(StoreError::Locked);
            }
            maintenance::expire(tx.conn, tx.root, tx.salt, original.clock, &mut header)?;
        }
        // Keep the clock/lock observation even when a read is denied or the action fails,
        // but never commit a partially replaced page or partially applied permission change.
        let observed = header.clone();
        let result = if let Some(err) = blocked {
            Err(err)
        } else {
            tx.conn.execute_batch("SAVEPOINT private_action")?;
            let result = body(&tx, &mut header);
            if result.is_err() {
                tx.conn.execute_batch("ROLLBACK TO private_action")?;
                header = observed;
            }
            tx.conn.execute_batch("RELEASE private_action")?;
            result
        };
        if header != original {
            db::save_header(tx.conn, tx.root, tx.salt, &header)?;
        }
        if header.limits != original.limits {
            db::physical_limits(tx.conn, header.limits)?;
        }
        txn.commit()?;
        result
    }

    /// Only call after an online verification of this exact NF, user and monotone auth epoch.
    /// Active/frozen rows never get replacement keys if the OS slot disappeared.
    pub fn bind(&self, access: Access<'_>) -> Result<()> {
        let retired = self.tx(Some(access), Gate::Access, |tx, _| {
            let (nf, binding) = tx.slots(access.subject);
            let old = db::scope(tx.conn, tx.root, tx.salt, &nf)?;
            let mut retired = None;
            let mut limits = None;
            if let Some((old_binding, old)) = old {
                if old.epoch > access.subject.auth_epoch() {
                    return Err(StoreError::StaleIdentity);
                }
                if old.epoch == access.subject.auth_epoch() {
                    if old_binding != binding || old.state == State::LoggedOut {
                        return Err(StoreError::StaleIdentity);
                    }
                    return Ok(None);
                }
                if old.state != State::LoggedOut {
                    // A newly verified but different user may not displace the current M1 login.
                    if old_binding != tx.binding_at(&nf, access.subject.user_id(), old.epoch) {
                        return Err(StoreError::StaleIdentity);
                    }
                    db::retire(tx.conn, tx.root, tx.salt, &old_binding)?;
                    retired = Some(old_binding);
                } else {
                    let queued: bool = tx.conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM retired WHERE binding=?1)",
                        [&old_binding[..]],
                        |r| r.get(0),
                    )?;
                    if queued {
                        return Err(StoreError::CleanupPending);
                    }
                }
                limits = old.limits;
            }
            let pending = Scope {
                epoch: access.subject.auth_epoch(),
                state: State::Pending,
                key_proof: None,
                limits,
            };
            db::save_scope(tx.conn, tx.root, tx.salt, &nf, &binding, &pending)?;
            Ok(retired)
        })?;
        if let Some(slot) = retired {
            self.cleanup_slot(slot)?;
        }
        // The old identity is already hidden even if provisioning/reading the new key fails.
        self.tx(Some(access), Gate::Access, |tx, _| {
            let (nf, binding, mut scope) = tx.current(access.subject)?;
            match scope.state {
                State::Pending => {
                    let key = provision(self.keys.as_ref(), &KeyId::Binding(binding))?;
                    scope.key_proof = Some(tag(&key, b"binding-key-check", &[tx.salt, &binding]));
                    scope.state = State::Active;
                    db::save_scope(tx.conn, tx.root, tx.salt, &nf, &binding, &scope)?;
                }
                State::Active => {
                    tx.data_key(self.keys.as_ref(), &binding, &scope)?;
                }
                State::Frozen => return Err(StoreError::Frozen),
                State::LoggedOut => return Err(StoreError::StaleIdentity),
            }
            Ok(())
        })
    }

    pub fn freeze(&self, access: Access<'_>) -> Result<()> {
        self.tx(Some(access), Gate::Privacy, |tx, _| {
            let (nf, binding, mut scope) = tx.current(access.subject)?;
            if scope.state == State::Pending {
                return Err(StoreError::Unbound);
            }
            scope.state = State::Frozen;
            db::save_scope(tx.conn, tx.root, tx.salt, &nf, &binding, &scope)
        })
    }

    /// Restores the account, not individual object permissions. Require fresh reads for those.
    pub fn resume_after_revalidation(&self, access: Access<'_>) -> Result<()> {
        self.tx(Some(access), Gate::Access, |tx, _| {
            let (nf, binding, mut scope) = tx.current(access.subject)?;
            if scope.state == State::Pending {
                return Err(StoreError::Unbound);
            }
            tx.data_key(self.keys.as_ref(), &binding, &scope)?;
            if scope.state == State::Frozen {
                db::clear(tx.conn, &binding)?;
                scope.state = State::Active;
                db::save_scope(tx.conn, tx.root, tx.salt, &nf, &binding, &scope)?;
            }
            Ok(())
        })
    }

    /// Durably tombstone first, then erase only this identity's OS key. Never reuse the epoch.
    pub fn logout(&self, access: Access<'_>) -> Result<()> {
        let binding = self.tx(Some(access), Gate::Privacy, |tx, _| {
            let (nf, binding) = tx.slots(access.subject);
            let (found, mut scope) =
                db::scope(tx.conn, tx.root, tx.salt, &nf)?.ok_or(StoreError::Unbound)?;
            if found != binding || scope.epoch != access.subject.auth_epoch() {
                return Err(StoreError::StaleIdentity);
            }
            if scope.state != State::LoggedOut {
                db::retire(tx.conn, tx.root, tx.salt, &binding)?;
                scope.state = State::LoggedOut;
                scope.key_proof = None;
                db::save_scope(tx.conn, tx.root, tx.salt, &nf, &binding, &scope)?;
            }
            Ok(binding)
        })?;
        self.cleanup_slot(binding)
    }

    fn cleanup_slot(&self, slot: Tag) -> Result<()> {
        self.tx(None, Gate::Privacy, |tx, _| {
            db::delete_key(tx.conn, self.keys.as_ref(), tx.root, tx.salt, &slot)
        })
    }

    pub fn retry_key_cleanup(&self) -> Result<usize> {
        let slots: Vec<Tag> = self.tx(None, Gate::Privacy, |tx, _| {
            let mut stmt = tx.conn.prepare("SELECT binding FROM retired")?;
            let rows = stmt
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        let mut first_error = None;
        for slot in &slots {
            if let Err(e) = self.cleanup_slot(*slot) {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(slots.len()), Err)
    }

    pub fn lock_device(&self, access: Access<'_>) -> Result<()> {
        self.tx(Some(access), Gate::Privacy, |_, header| {
            if !header.locked {
                header.locked = true;
                header.device_generation = header
                    .device_generation
                    .checked_add(1)
                    .ok_or(StoreError::Integrity)?;
            }
            Ok(())
        })
    }

    pub fn unlock_device(&self, access: Access<'_>) -> Result<()> {
        self.tx(Some(access), Gate::Unlock, |_, header| {
            header.locked = false;
            Ok(())
        })
    }

    pub fn clear_identity_cache(&self, access: Access<'_>) -> Result<()> {
        self.tx(Some(access), Gate::Privacy, |tx, _| {
            let (_, binding, _) = tx.current(access.subject)?;
            db::clear(tx.conn, &binding)
        })
    }

    pub fn limits(&self) -> Limits {
        self.tx(None, Gate::Metadata, |_, h| Ok(h.limits))
            .unwrap_or(Limits::NONE)
    }

    pub fn effective_limits(&self, access: Access<'_>) -> Result<Limits> {
        self.tx(Some(access), Gate::Access, |tx, h| {
            let (_, binding, scope) = tx.active(access.subject)?;
            tx.data_key(self.keys.as_ref(), &binding, &scope)?;
            Ok(h.limits.intersect(scope.limits.unwrap_or_default()))
        })
    }

    pub fn set_limits(&self, access: Access<'_>, limits: Limits) -> Result<()> {
        self.tx(Some(access), Gate::Metadata, |tx, h| {
            let limits = limits.intersect(Limits::default());
            db::enforce_limits(tx.conn, None, h.limits, limits)?;
            h.limits = limits;
            Ok(())
        })
    }

    pub fn set_identity_limits(&self, access: Access<'_>, limits: Option<Limits>) -> Result<()> {
        self.tx(Some(access), Gate::Metadata, |tx, h| {
            let (nf, binding, mut scope) = tx.current(access.subject)?;
            let before = h.limits.intersect(scope.limits.unwrap_or_default());
            scope.limits = limits.map(|l| l.intersect(Limits::default()));
            let effective = h.limits.intersect(scope.limits.unwrap_or_default());
            db::enforce_limits(tx.conn, Some(&binding), before, effective)?;
            db::save_scope(tx.conn, tx.root, tx.salt, &nf, &binding, &scope)
        })
    }

    /// Enforces retention and shows encrypted payload bytes; not preallocated database size.
    pub fn usage(&self, access: Access<'_>) -> Result<Usage> {
        self.tx(Some(access), Gate::Metadata, |tx, _| {
            let (_, binding, _) = tx.current(access.subject)?;
            Ok(Usage {
                identity_bytes: db::usage(tx.conn, Some(&binding))?,
                global_bytes: db::usage(tx.conn, None)?,
            })
        })
    }
}
