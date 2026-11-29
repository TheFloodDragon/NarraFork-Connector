use rusqlite::{params, OptionalExtension};

use crate::model::{PageKey, WindowPage};

use super::{
    crypto::{random_tag, seal, tag, unseal, Tag},
    db,
    maintenance::{touch, Schedule, Times},
    Access, CachePolicy, CachedPage, Gate, ObjectPermit, Result, Store, StoreError, Tx,
    PERMIT_SECS,
};

impl Tx<'_> {
    fn page_index(&self, binding: &Tag, object: &Tag, key: &PageKey) -> Tag {
        match key {
            PageKey::Tail => tag(self.root, b"tail-index", &[self.salt, binding, object]),
            PageKey::Before(n) => tag(
                self.root,
                b"before-index",
                &[self.salt, binding, object, &n.to_be_bytes()],
            ),
        }
    }
}

struct Address<'a> {
    salt: &'a Tag,
    nf: &'a Tag,
    binding: &'a Tag,
    object: &'a Tag,
    generation: &'a Tag,
    page: &'a Tag,
    confirmed: [u8; 8],
    lease: [u8; 8],
    retention: [u8; 8],
}

impl Address<'_> {
    fn fields(&self) -> [&[u8]; 9] {
        [
            self.salt,
            self.nf,
            self.binding,
            self.object,
            self.generation,
            self.page,
            &self.confirmed,
            &self.lease,
            &self.retention,
        ]
    }
}

impl Store {
    /// Take at request start, never mint from a late REST response. Every deny invalidates
    /// all earlier requests for this object, including requests from other Store handles.
    pub(crate) fn authorize_object(
        &self,
        access: Access<'_>,
        narrator: &str,
        policy: CachePolicy,
    ) -> Result<Option<ObjectPermit>> {
        if policy != CachePolicy::Owned {
            self.invalidate_object(access, narrator)?;
            return Ok(None);
        }
        self.tx(Some(access), Gate::Access, |tx, header| {
            let (_, binding, scope) = tx.active(access.subject)?;
            tx.data_key(self.keys.as_ref(), &binding, &scope)?;
            let limits = header.limits.intersect(scope.limits.unwrap_or_default());
            let object = tx.object(&binding, narrator);
            if !limits.enabled() {
                tx.conn.execute("DELETE FROM objects WHERE binding=?1 AND obj=?2", params![&binding[..], &object[..]])?;
                return Ok(None);
            }
            let new_generation = random_tag()?;
            let generation: Tag = tx.conn.query_row("INSERT INTO objects(binding,obj,generation,touched) VALUES(?1,?2,?3,?4)
                    ON CONFLICT(binding,obj) DO UPDATE SET touched=excluded.touched RETURNING generation",
                    params![&binding[..], &object[..], &new_generation[..], &touch(tx.root, tx.salt, access.now / 60)[..]], |r| r.get(0))?;
            Ok(Some(ObjectPermit { binding, object, generation, device_generation: header.device_generation, issued: access.now }))
        })
    }

    /// Use for 403, 404, subscription rejection, no-store and scope/ACL changes; do not
    /// wait for a new window or batch flush. Does not require access to the content key.
    pub fn invalidate_object(&self, access: Access<'_>, narrator: &str) -> Result<()> {
        self.tx(Some(access), Gate::Privacy, |tx, _| {
            let (_, binding, _) = tx.current(access.subject)?;
            let object = tx.object(&binding, narrator);
            tx.conn.execute(
                "DELETE FROM objects WHERE binding=?1 AND obj=?2",
                params![&binding[..], &object[..]],
            )?;
            Ok(())
        })
    }

    /// The authoritative projection already includes its cursor and version. It is sealed
    /// as one unit; only its authenticated ciphertext is bound to any SQLite statement.
    pub(crate) fn write(
        &self,
        access: Access<'_>,
        permit: &ObjectPermit,
        key: &PageKey,
        page: &WindowPage,
    ) -> Result<()> {
        let saved = self.tx(Some(access), Gate::Access, |tx, header| {
            let (nf, binding, scope) = tx.active(access.subject)?;
            let object = tx.object(&binding, page.narrator());
            if permit.binding != binding
                || permit.object != object
                || permit.device_generation != header.device_generation
                || access.now < permit.issued
                || access.now - permit.issued > PERMIT_SECS
                || page.key() != *key
            {
                return Err(StoreError::StalePermit);
            }
            let generation: Option<Tag> = tx
                .conn
                .query_row(
                    "SELECT generation FROM objects WHERE binding=?1 AND obj=?2",
                    params![&binding[..], &object[..]],
                    |r| r.get(0),
                )
                .optional()?;
            if generation != Some(permit.generation) {
                return Err(StoreError::StalePermit);
            }
            let data_key = tx.data_key(self.keys.as_ref(), &binding, &scope)?;
            let index = tx.page_index(&binding, &object, key);
            let limits = header.limits.intersect(scope.limits.unwrap_or_default());
            let retention = access.now + limits.retention_secs as i64;
            let lease = (access.now + limits.lease_secs as i64).min(retention);
            let address = Address {
                salt: tx.salt,
                nf: &nf,
                binding: &binding,
                object: &object,
                generation: &permit.generation,
                page: &index,
                confirmed: access.now.to_be_bytes(),
                lease: lease.to_be_bytes(),
                retention: retention.to_be_bytes(),
            };
            let ciphertext = seal(&data_key, b"authoritative-page", &address.fields(), page)?;
            // If a newer authoritative snapshot will not fit, never show its older version.
            tx.conn.execute(
                "DELETE FROM pages WHERE binding=?1 AND obj=?2 AND page=?3",
                params![&binding[..], &object[..], &index[..]],
            )?;
            if !limits.enabled()
                || ciphertext.len() as u64 > limits.per_identity_bytes.min(limits.global_bytes)
            {
                return Ok(false);
            }
            let schedule = Schedule::new(
                tx.root,
                tx.salt,
                &binding,
                &object,
                &index,
                &permit.generation,
                Times {
                    confirmed: access.now,
                    lease,
                    retention,
                },
            )?;
            tx.conn.execute(
                "INSERT INTO pages(binding,obj,page,expiry_hour,expiry_minute,schedule,ciphertext)
                   VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    &binding[..],
                    &object[..],
                    &index[..],
                    &schedule.hour[..],
                    &schedule.minute[..],
                    schedule.sealed,
                    ciphertext
                ],
            )?;
            header.gc_due = Some(header.gc_due.map_or(retention, |old| old.min(retention)));
            #[cfg(test)]
            super::tests::after_page_insert();
            db::trim(tx.conn, Some(&binding), limits.per_identity_bytes)?;
            db::trim(tx.conn, None, header.limits.global_bytes)?;
            Ok(true)
        })?;
        if saved {
            Ok(())
        } else {
            Err(StoreError::Quota)
        }
    }

    /// No read handles or key caching. Missing/expired windows return None; an unavailable
    /// vault, stale identity, locked device, or authentication failure never returns a page.
    pub(crate) fn load(
        &self,
        access: Access<'_>,
        narrator: &str,
        key: &PageKey,
    ) -> Result<Option<CachedPage>> {
        self.tx(Some(access), Gate::Access, |tx, header| {
            let (nf, binding, scope) = tx.active(access.subject)?;
            let data_key = tx.data_key(self.keys.as_ref(), &binding, &scope)?;
            let object = tx.object(&binding, narrator);
            let index = tx.page_index(&binding, &object, key);
            type Row = (i64, Tag, Tag, Tag, Vec<u8>, i64);
            let row: Option<Row> = tx.conn.query_row("SELECT p.id,o.generation,p.expiry_hour,p.expiry_minute,p.schedule,length(p.ciphertext)
                FROM pages p JOIN objects o ON (p.binding=o.binding AND p.obj=o.obj)
                WHERE p.binding=?1 AND p.obj=?2 AND p.page=?3", params![&binding[..], &object[..], &index[..]],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).optional()?;
            let Some((id, generation, hour, minute, sealed, size)) = row else { return Ok(None) };
            let times = Schedule { hour, minute, sealed }.times(tx.root, tx.salt, &binding, &object, &index, &generation)?;
            let Times { confirmed, lease, retention } = times;
            let limits = header.limits.intersect(scope.limits.unwrap_or_default());
            if confirmed < 0 || confirmed > access.now || lease < confirmed || retention < lease || size < 40 {
                return Err(StoreError::Integrity);
            }
            let expires = lease.min(retention).min(confirmed.saturating_add(limits.lease_secs as i64))
                .min(confirmed.saturating_add(limits.retention_secs as i64));
            if !limits.enabled() || size as u64 > limits.per_identity_bytes.min(limits.global_bytes) || access.now >= expires {
                return Ok(None);
            }
            let ciphertext: Vec<u8> = tx.conn.query_row("SELECT ciphertext FROM pages WHERE id=?1", [id], |r| r.get(0))?;
            let address = Address { salt: tx.salt, nf: &nf, binding: &binding, object: &object, generation: &generation,
                page: &index, confirmed: confirmed.to_be_bytes(), lease: lease.to_be_bytes(), retention: retention.to_be_bytes() };
            let page: WindowPage = unseal(&data_key, b"authoritative-page", &address.fields(), &ciphertext)?;
            if page.narrator() != narrator || page.key() != *key { return Err(StoreError::Integrity); }
            Ok(Some(CachedPage { page, confirmed_at: confirmed, expires_at: expires }))
        })
    }
}
