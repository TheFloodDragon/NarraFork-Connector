use crate::{
    invalid, policy,
    store::{active, immediate},
    transfer::{record, verified},
    AssetStore, Build, Cancellation, Error, GcReport, Lease, Published, Result, VerifiedAsset,
};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
fn field(hash: &mut Sha256, v: &[u8]) {
    hash.update((v.len() as u64).to_be_bytes());
    hash.update(v);
}
impl AssetStore {
    /// Verify the actual bytes and all required edges, then switch current and
    /// retire staging in one durable SQLite transaction. Missing optional route
    /// edges are never claims of complete offline coverage.
    pub fn publish(&mut self, b: &Build, cancel: &Cancellation) -> Result<Published> {
        let tx = immediate(&mut self.db)?;
        active(&tx, b)?;
        cancel.check()?;
        let urls = {
            let mut q = tx.prepare("SELECT url FROM entries WHERE version=? ORDER BY url")?;
            let rows = q.query_map([b.version], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
        };
        if !urls.contains(b.entry_url()) {
            return Err(invalid("entry not verified"));
        }
        let mut h = Sha256::new();
        field(&mut h, b"NF-public-assets-v1");
        field(&mut h, b.mount.as_str().as_bytes());
        field(&mut h, b.encoding.as_bytes());
        let mut checked = BTreeSet::new();
        let mut bytes = 0;
        for url in &urls {
            cancel.check()?;
            let r = record(&tx, b.version, url)?.ok_or(Error::Missing)?;
            if checked.insert(r.blob) {
                verified(&tx, r.blob, &r.digest, r.size, cancel, &mut std::io::sink())?;
            }
            if r.deps
                .references
                .iter()
                .any(|edge| edge.required && !urls.contains(&edge.url))
            {
                return Err(invalid("required dependency is not verified"));
            }
            bytes += r.size;
            for part in [
                url.as_bytes(),
                r.digest.as_bytes(),
                r.meta.mime.as_bytes(),
                &serde_json::to_vec(&r.meta.semantics)?,
                &serde_json::to_vec(&r.meta.variant)?,
                &serde_json::to_vec(&r.deps)?,
            ] {
                field(&mut h, part);
            }
        }
        let fingerprint = crate::hex(&h.finalize());
        tx.execute(
            "UPDATE versions SET state=1,fingerprint=?1 WHERE id=?2",
            params![fingerprint, b.version],
        )?;
        tx.execute(
            "UPDATE servers SET current=?1,rebuild=0 WHERE id=?2",
            params![b.version, b.server],
        )?;
        cancel.check()?;
        tx.commit()?;
        self.scheduler.retire(b);
        Ok(Published {
            fingerprint,
            items: urls.len() as u32,
            bytes,
        })
    }
    /// Return verified bytes for local inspection, never a synthesized network
    /// response. A damaged or missing asset is a miss, not a fetch of a newer
    /// generation at the same URL. The caller keeps the original web path.
    pub fn inspect(&self, pin: &Lease, url: &str) -> Result<Option<VerifiedAsset>> {
        let mount=self.db.query_row("SELECT s.mount FROM pins p JOIN servers s ON p.server=s.id WHERE s.enabled AND p.server=?1 AND p.pane=?2 AND p.version=?3 AND p.token=?4",params![pin.server,pin.pane,pin.version,pin.token],|r|r.get::<_,String>(0)).optional()?;
        let Some(mount) = mount else { return Ok(None) };
        let u = policy::target(&policy::mount(&mount)?, url)?;
        let Some(r) = record(&self.db, pin.version, u.as_str())? else {
            return Ok(None);
        };
        if r.size > self.limits.item_bytes {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        match verified(
            &self.db,
            r.blob,
            &r.digest,
            r.size,
            &Cancellation::default(),
            &mut bytes,
        ) {
            Ok(()) => Ok(Some(VerifiedAsset {
                mime: r.meta.mime,
                digest: r.digest,
                bytes,
            })),
            Err(Error::Missing) => Ok(None),
            Err(e) => Err(e),
        }
    }
    /// Runs only when explicitly called or during open/clear; never installs a
    /// timer. Each step deletes at most one bounded entry/blob/version.
    pub fn gc(&mut self) -> Result<GcReport> {
        const ORPHAN: &str =
            "SELECT id,(SELECT size FROM blobs WHERE blobs.id=g.id) FROM garbage_blobs g LIMIT 1";
        const RETIRED: &str = "SELECT id FROM garbage_versions LIMIT 1";
        let tx = immediate(&mut self.db)?;
        let mut out = GcReport::default();
        for _ in 0..self.limits.gc_steps {
            if let Some((id, size)) = tx
                .query_row(ORPHAN, [], |r| {
                    Ok((r.get::<_, i64>(0)?, u64::from(r.get::<_, u32>(1)?)))
                })
                .optional()?
            {
                tx.execute("DELETE FROM blobs WHERE id=?", [id])?;
                out.deleted_blobs += 1;
                out.reclaimed_bytes += size;
                continue;
            }
            let Some(version) = tx
                .query_row(RETIRED, [], |r| r.get::<_, i64>(0))
                .optional()?
            else {
                break;
            };
            if tx.execute("DELETE FROM entries WHERE rowid=(SELECT rowid FROM entries WHERE version=? LIMIT 1)",[version])?!=0 {out.deleted_entries+=1;}
            else{tx.execute("DELETE FROM versions WHERE id=?",[version])?;}
        }
        out.more = tx.query_row(ORPHAN, [], |_| Ok(())).optional()?.is_some()
            || tx.query_row(RETIRED, [], |_| Ok(())).optional()?.is_some();
        tx.commit()?;
        // Release a limited number of physical free pages too. Logical byte and
        // SQLite container usage are deliberately reported separately in usage.
        self.db.execute_batch("PRAGMA incremental_vacuum(64)")?;
        Ok(out)
    }
}
