use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use super::{
    crypto::{seal, tag, unseal, Tag},
    db::Header,
    CacheKey, Limits, Result, StoreError,
};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct Times {
    pub confirmed: i64,
    pub lease: i64,
    pub retention: i64,
}

pub(super) struct Schedule {
    pub hour: Tag,
    pub minute: Tag,
    pub sealed: Vec<u8>,
}

fn hour(key: &CacheKey, salt: &Tag, n: i64) -> Tag {
    tag(key, b"gc-hour", &[salt, &n.to_be_bytes()])
}
fn minute(key: &CacheKey, salt: &Tag, n: i64) -> Tag {
    tag(key, b"gc-minute", &[salt, &n.to_be_bytes()])
}

pub(super) fn touch(key: &CacheKey, salt: &Tag, minute_num: i64) -> Tag {
    tag(
        key,
        b"live-request-minute",
        &[salt, &minute_num.to_be_bytes()],
    )
}

impl Schedule {
    pub fn new(
        root: &CacheKey,
        salt: &Tag,
        binding: &Tag,
        obj: &Tag,
        page: &Tag,
        generation: &Tag,
        t: Times,
    ) -> Result<Self> {
        let hour = hour(root, salt, t.retention / 3600);
        let minute = minute(root, salt, t.retention / 60);
        let sealed = seal(
            root,
            b"page-schedule",
            &[salt, binding, obj, page, generation, &hour, &minute],
            &t,
        )?;
        Ok(Self {
            hour,
            minute,
            sealed,
        })
    }

    pub fn times(
        &self,
        root: &CacheKey,
        salt: &Tag,
        binding: &Tag,
        obj: &Tag,
        page: &Tag,
        generation: &Tag,
    ) -> Result<Times> {
        let t: Times = unseal(
            root,
            b"page-schedule",
            &[
                salt,
                binding,
                obj,
                page,
                generation,
                &self.hour,
                &self.minute,
            ],
            &self.sealed,
        )?;
        if t.confirmed < 0
            || t.lease < t.confirmed
            || t.retention < t.lease
            || t.retention - t.confirmed > Limits::default().retention_secs as i64
            || t.lease - t.confirmed > Limits::default().lease_secs as i64
            || self.hour != hour(root, salt, t.retention / 3600)
            || self.minute != minute(root, salt, t.retention / 60)
        {
            return Err(StoreError::Integrity);
        }
        Ok(t)
    }
}

/// Closed hour/minute buckets need no decryption or key for another NF's messages. Only
/// the current minute is examined for exact deadlines; no absolute times are in SQLite.
pub(super) fn expire(
    conn: &Connection,
    root: &CacheKey,
    salt: &Tag,
    previous: i64,
    h: &mut Header,
) -> Result<()> {
    let now = h.clock;
    if previous / 60 != now / 60 {
        let current = touch(root, salt, now / 60);
        let prior = touch(root, salt, now / 60 - 1);
        conn.execute("DELETE FROM objects WHERE touched NOT IN (?1,?2) AND NOT EXISTS
                      (SELECT 1 FROM pages WHERE pages.binding=objects.binding AND pages.obj=objects.obj)", params![&current[..], &prior[..]])?;
    }
    let Some(due) = h.gc_due else { return Ok(()) };
    if now < due {
        return Ok(());
    }
    if now - previous >= Limits::default().retention_secs as i64 {
        conn.execute("DELETE FROM pages", [])?;
        h.gc_due = None;
        return Ok(());
    }
    // An old hint can remain after deletion, but never after its due time passed.
    for number in due / 3600..now / 3600 {
        conn.execute(
            "DELETE FROM pages WHERE expiry_hour=?1",
            [&hour(root, salt, number)[..]],
        )?;
    }
    for number in (due / 60).max((now / 3600) * 60)..now / 60 {
        conn.execute(
            "DELETE FROM pages WHERE expiry_minute=?1",
            [&minute(root, salt, number)[..]],
        )?;
    }
    // Bound transient allocation even if thousands of windows share the exact deadline.
    let mut after = 0i64;
    let mut next = (now / 60 + 1) * 60;
    let current = minute(root, salt, now / 60);
    loop {
        type Row = (i64, Tag, Tag, Tag, Tag, Tag, Vec<u8>);
        let rows: Vec<Row> = {
            let mut stmt = conn.prepare(
                "SELECT p.id,p.binding,p.obj,p.page,o.generation,p.expiry_hour,p.schedule
                    FROM pages p JOIN objects o ON (p.binding=o.binding AND p.obj=o.obj)
                    WHERE p.expiry_minute=?1 AND p.id>?2 ORDER BY p.id LIMIT 128",
            )?;
            let rows = stmt
                .query_map(params![&current[..], after], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            rows
        };
        let len = rows.len();
        for (id, binding, obj, page, generation, hour, sealed) in rows {
            after = id;
            let schedule = Schedule {
                hour,
                minute: current,
                sealed,
            };
            match schedule.times(root, salt, &binding, &obj, &page, &generation) {
                Ok(t) if t.retention > now => {
                    next = next.min(t.retention);
                }
                // A corrupted schedule cannot stall the GC or another NF's revocation.
                _ => {
                    conn.execute("DELETE FROM pages WHERE id=?1", [id])?;
                }
            }
        }
        if len < 128 {
            break;
        }
    }
    let remaining: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pages)", [], |r| r.get(0))?;
    h.gc_due = remaining.then_some(next);
    Ok(())
}
