use crate::{
    discovery::{discover, Dependencies},
    invalid,
    policy::{self, Kind, Metadata},
    store::{active, immediate},
    AssetStore, Build, Cancellation, Error, Exchange, Limits, Result, Validation,
};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, Write};

pub(crate) const BUFFER: usize = 32 * 1024;
pub(crate) struct Record {
    pub blob: i64,
    pub digest: String,
    pub size: u64,
    pub meta: Metadata,
    pub deps: Dependencies,
}
pub(crate) fn record(db: &Connection, v: i64, url: &str) -> Result<Option<Record>> {
    let row=db.query_row("SELECT e.blob,b.digest,e.size,e.meta,e.deps FROM entries e JOIN blobs b ON b.id=e.blob WHERE e.version=?1 AND e.url=?2",params![v,url],|r|Ok((r.get(0)?,r.get(1)?,u64::from(r.get::<_,u32>(2)?),r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional()?;
    row.map(|(blob, digest, size, m, d)| {
        Ok(Record {
            blob,
            digest,
            size,
            meta: serde_json::from_str(&m)?,
            deps: serde_json::from_str(&d)?,
        })
    })
    .transpose()
}
pub(crate) fn verified(
    db: &Connection,
    blob: i64,
    digest: &str,
    size: u64,
    cancel: &Cancellation,
    sink: &mut impl Write,
) -> Result<()> {
    let mut b = db.blob_open("main", "blobs", "bytes", blob, true)?;
    if b.len() as u64 != size || size > 16 * 1024 * 1024 {
        return Err(Error::Missing);
    }
    let mut h = Sha256::new();
    let mut buf = [0; BUFFER];
    loop {
        cancel.check()?;
        let n = b.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        sink.write_all(&buf[..n])?;
    }
    if crate::hex(&h.finalize()) != digest {
        return Err(Error::Missing);
    }
    Ok(())
}
fn room(db: &Connection, v: i64, limits: Limits) -> Result<u64> {
    let (n, bytes): (u32, u64) = db.query_row(
        "SELECT count(*),coalesce(sum(size),0) FROM entries WHERE version=?",
        [v],
        |r| Ok((r.get(0)?, u64::from(r.get::<_, u32>(1)?))),
    )?;
    if n >= limits.generation_items {
        return Err(Error::Budget);
    }
    Ok(limits
        .generation_bytes
        .saturating_sub(bytes)
        .min(limits.item_bytes)
        .min(limits.global_bytes))
}
fn insert_record(db: &Connection, v: i64, url: &str, rec: &Record) -> Result<()> {
    db.execute(
        "INSERT INTO entries(version,url,blob,size,meta,deps) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            v,
            url,
            rec.blob,
            rec.size as i64,
            serde_json::to_string(&rec.meta)?,
            serde_json::to_string(&rec.deps)?
        ],
    )?;
    Ok(())
}
fn base_record(db: &Connection, b: &Build, url: &str) -> Result<Option<Record>> {
    let base=db.query_row("SELECT current FROM servers WHERE id=? AND NOT rebuild AND enabled AND current IS NOT NULL",[&b.server],|r|r.get::<_,i64>(0)).optional()?;
    let Some(v) = base else { return Ok(None) };
    Ok(record(db, v, url)?.filter(|r| r.meta.variant.as_ref().is_none_or(|s| s == &b.encoding)))
}
fn validator(r: &Record, url: &str) -> Validation {
    // The only validator-free reuse is a still-fresh filename carrying the
    // exact digest of bytes already verified for this very server and URL.
    if r.meta.immutable
        && r.meta.fresh_until > crate::policy::now()
        && url
            .rsplit('/')
            .next()
            .is_some_and(|n| n.split(['.', '-', '_']).any(|s| s == r.digest))
    {
        return Validation::VerifiedImmutable;
    }
    if let Some(v) = &r.meta.etag {
        return Validation::Conditional {
            header: "If-None-Match",
            value: v.clone(),
        };
    }
    if let Some(v) = &r.meta.modified {
        return Validation::Conditional {
            header: "If-Modified-Since",
            value: v.clone(),
        };
    }
    Validation::Get
}
impl AssetStore {
    /// Only bodies observed by a trusted transport. EOF must be the end of the
    /// HTTP message (not the end of a truncated connection). Sending no known
    /// length is supported; every read is bounded independently of that header.
    pub fn stage(
        &mut self,
        b: &Build,
        x: &Exchange,
        mut source: impl Read,
        cancel: &Cancellation,
    ) -> Result<Dependencies> {
        cancel.check()?;
        active(&self.db, b)?;
        let (url, _, headers) = policy::exchange(&b.mount, &b.encoding, x, 200)?;
        let (meta, declared) = policy::metadata(&b.mount, &url, &headers, &b.encoding)?;
        if record(&self.db, b.version, url.as_str())?.is_some() {
            return Err(invalid(
                "URL already staged; one verified response per candidate",
            ));
        }
        let max = room(&self.db, b.version, self.limits)?.min(if meta.kind == Kind::Entry {
            512 * 1024
        } else {
            u64::MAX
        });
        if declared.is_some_and(|n| n > max) {
            return Err(Error::Budget);
        }
        let mut spool = tempfile::tempfile_in(&self.root)?;
        let mut h = Sha256::new();
        let mut size = 0u64;
        let mut buf = [0u8; BUFFER];
        loop {
            cancel.check()?;
            let next = (max - size).saturating_add(1).min(BUFFER as u64) as usize;
            let n = match source.read(&mut buf[..next]) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            cancel.check()?;
            if n == 0 {
                break;
            }
            size += n as u64;
            if size > max {
                return Err(Error::Budget);
            }
            if declared.is_some_and(|n| size > n) {
                return Err(invalid("body exceeds declared length"));
            }
            h.update(&buf[..n]);
            spool.write_all(&buf[..n])?;
        }
        if size == 0 || declared.is_some_and(|n| n != size) {
            return Err(invalid("empty or truncated response"));
        }
        spool.rewind()?;
        let mut text = String::new();
        if meta.kind.text() {
            spool.read_to_string(&mut text)?;
        }
        let deps = discover(&b.mount, &url, meta.kind, &text)?;
        drop(text);
        cancel.check()?;
        let digest = crate::hex(&h.finalize());
        let scope = if meta.immutable { "" } else { &b.server };
        let tx = immediate(&mut self.db)?;
        active(&tx, b)?;
        let existing = tx
            .query_row(
                "SELECT id FROM blobs WHERE scope=?1 AND digest=?2",
                params![scope, digest],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        let mut needs_copy = true;
        let blob = match existing {
            Some(id) => {
                match verified(&tx, id, &digest, size, cancel, &mut std::io::sink()) {
                    Ok(()) => needs_copy = false,
                    Err(Error::Missing) => {
                        tx.execute(
                            "UPDATE blobs SET size=?1,bytes=zeroblob(?1) WHERE id=?2",
                            params![size as i64, id],
                        )?;
                    }
                    Err(e) => return Err(e),
                }
                id
            }
            None => {
                let used: u32 =
                    tx.query_row("SELECT coalesce(sum(size),0) FROM blobs", [], |r| r.get(0))?;
                if size > self.limits.global_bytes.saturating_sub(u64::from(used)) {
                    return Err(Error::Budget);
                }
                tx.execute(
                    "INSERT INTO blobs(scope,digest,size,bytes) VALUES(?1,?2,?3,zeroblob(?3))",
                    params![scope, digest, size as i64],
                )?;
                tx.last_insert_rowid()
            }
        };
        if needs_copy {
            spool.rewind()?;
            let mut output = tx.blob_open("main", "blobs", "bytes", blob, false)?;
            let mut count = 0;
            loop {
                cancel.check()?;
                let n = spool.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                output.write_all(&buf[..n])?;
                count += n as u64;
            }
            output.close()?;
            if count != size {
                return Err(Error::Missing);
            }
        }
        let rec = Record {
            blob,
            digest,
            size,
            meta,
            deps,
        };
        insert_record(&tx, b.version, url.as_str(), &rec)?;
        cancel.check()?;
        tx.commit()?;
        Ok(rec.deps)
    }
    /// Advice for a native, already-owned request. A different instance's CAS
    /// entry can never supply an ETag or turn an unvisited URL into a cache hit.
    pub fn validation(&self, b: &Build, url: &str) -> Result<Validation> {
        active(&self.db, b)?;
        let u = policy::target(&b.mount, url)?;
        let Some(r) = base_record(&self.db, b, u.as_str())? else {
            return Ok(Validation::Get);
        };
        match verified(
            &self.db,
            r.blob,
            &r.digest,
            r.size,
            &Cancellation::default(),
            &mut std::io::sink(),
        ) {
            Ok(()) => Ok(validator(&r, u.as_str())),
            Err(Error::Missing) => Ok(Validation::Get),
            Err(e) => Err(e),
        }
    }
    pub fn stage_immutable(
        &mut self,
        b: &Build,
        url: &str,
        cancel: &Cancellation,
    ) -> Result<Dependencies> {
        let u = policy::target(&b.mount, url)?;
        self.stage_existing(b, u.as_str(), cancel, |r| {
            if validator(r, u.as_str()) == Validation::VerifiedImmutable {
                Ok(())
            } else {
                Err(invalid("fresh content-addressed response required"))
            }
        })
    }
    /// Accept 304 only for this instance's previous verified representation,
    /// exact URL/variant and the conditional header actually sent on the wire.
    pub fn stage_304(
        &mut self,
        b: &Build,
        x: &Exchange,
        cancel: &Cancellation,
    ) -> Result<Dependencies> {
        let (url, req, h) = policy::exchange(&b.mount, &b.encoding, x, 304)?;
        self.stage_existing(b, url.as_str(), cancel, |r| {
            let etag = policy::single(&req, "if-none-match")?;
            let modified = policy::single(&req, "if-modified-since")?;
            if !(if etag.is_some() {
                etag == r.meta.etag.as_deref()
            } else {
                modified.is_some() && modified == r.meta.modified.as_deref()
            }) || !policy::same_304(&r.meta, &h)
                || policy::single(&h, "etag")?.is_some_and(|s| Some(s) != r.meta.etag.as_deref())
                || policy::single(&h, "last-modified")?
                    .is_some_and(|s| Some(s) != r.meta.modified.as_deref())
                || policy::single(&h, "content-length")?
                    .is_some_and(|s| s.parse::<u64>() != Ok(r.size))
            {
                return Err(invalid(
                    "unmatched or changed conditional response; GET required",
                ));
            }
            Ok(())
        })
    }
    fn stage_existing(
        &mut self,
        b: &Build,
        url: &str,
        cancel: &Cancellation,
        check: impl FnOnce(&Record) -> Result<()>,
    ) -> Result<Dependencies> {
        cancel.check()?;
        let tx = immediate(&mut self.db)?;
        active(&tx, b)?;
        let r = base_record(&tx, b, url)?.ok_or(Error::Missing)?;
        check(&r)?;
        if r.size > room(&tx, b.version, self.limits)? {
            return Err(Error::Budget);
        }
        verified(&tx, r.blob, &r.digest, r.size, cancel, &mut std::io::sink())?;
        insert_record(&tx, b.version, url, &r)?;
        cancel.check()?;
        tx.commit()?;
        Ok(r.deps)
    }
}
