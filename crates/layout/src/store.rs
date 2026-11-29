use crate::{
    bounded_json, is_server_id, Layout, LayoutError, LayoutRequest, LayoutSnapshot, Result,
    VerifiedServer, LAYOUT_VERSION, MAX_PANES, MAX_SAFE_INTEGER,
};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

const APP_ID: i64 = 0x4e464c59;
const SCHEMA: i64 = 1;
const MAX_STORED: usize = 96 * 1024;
const ACTIVE: u8 = 0;
pub const PRESET_SLOTS: u8 = 8;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stamp {
    account: [u8; 32],
    epoch: u64,
}

pub(crate) fn verified_stamp(s: &VerifiedServer) -> Result<Stamp> {
    if !s.selected
        || !s.online_verified
        || !is_server_id(&s.server_id)
        || s.user_id.trim().is_empty()
        || s.user_id.len() > 512
        || s.user_id.chars().any(char::is_control)
    {
        return Err(LayoutError::Unverified);
    }
    let mut hash = Sha256::new();
    hash.update(b"connector-layout/account-v1\0");
    hash.update(s.server_id.as_bytes());
    hash.update(s.user_id.as_bytes());
    Ok(Stamp {
        account: hash.finalize().into(),
        epoch: s.auth_epoch,
    })
}

type Trusted = BTreeMap<String, Stamp>;

fn trusted(context: &[VerifiedServer]) -> Result<Trusted> {
    if context.len() > 4096 {
        return Err(LayoutError::TooLarge);
    }
    let mut seen = BTreeSet::new();
    let mut result = Trusted::new();
    for s in context {
        if !is_server_id(&s.server_id) || !seen.insert(&s.server_id) {
            return Err(LayoutError::Unverified);
        }
        if !s.selected || !s.online_verified {
            continue;
        }
        result.insert(s.server_id.clone(), verified_stamp(s)?);
    }
    Ok(result)
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    layout: Layout,
    bindings: Trusted,
}

impl Document {
    fn bound(layout: Layout, context: &Trusted) -> Result<Self> {
        layout.validate()?;
        let mut bindings = Trusted::new();
        for pane in layout.panes() {
            let stamp = context
                .get(&pane.server_id)
                .ok_or(LayoutError::Unverified)?;
            bindings.insert(pane.server_id.clone(), stamp.clone());
        }
        Ok(Self { layout, bindings })
    }
    fn validate(&self) -> Result<()> {
        self.layout.validate()?;
        let refs: BTreeSet<_> = self
            .layout
            .panes()
            .into_iter()
            .map(|p| &p.server_id)
            .collect();
        if self.bindings.len() > MAX_PANES || refs.iter().copied().ne(self.bindings.keys()) {
            return Err(LayoutError::Invalid("missing or extraneous binding"));
        }
        Ok(())
    }
    fn remove(&mut self, drop: &BTreeSet<String>) -> bool {
        if !self.bindings.keys().any(|s| drop.contains(s)) {
            return false;
        }
        self.layout = self.layout.filtered(|p| !drop.contains(&p.server_id));
        self.bindings.retain(|s, _| !drop.contains(s));
        true
    }
    fn reconcile(&mut self, context: &Trusted) -> bool {
        let stale = self
            .bindings
            .iter()
            .filter(|(s, stamp)| context.get(*s).is_some_and(|actual| actual != *stamp))
            .map(|(s, _)| s.clone())
            .collect();
        self.remove(&stale)
    }
    fn withheld(&self, context: &Trusted) -> bool {
        self.bindings
            .iter()
            .any(|(s, stamp)| context.get(s) != Some(stamp))
    }
    fn snapshot(&self, revision: u64, context: &Trusted) -> LayoutSnapshot {
        let withheld = self.withheld(context);
        let layout = if withheld {
            self.layout.filtered(|p| {
                context
                    .get(&p.server_id)
                    .zip(self.bindings.get(&p.server_id))
                    .is_some_and(|(a, b)| a == b)
            })
        } else {
            self.layout.clone()
        };
        LayoutSnapshot {
            revision,
            layout,
            withheld,
        }
    }
}

enum Action {
    Dispatch(LayoutRequest),
    Capture(u8, u64),
    Restore(u8, u64),
    RemovePreset(u8, u64),
    Discard(String),
}

/// Use a dedicated database path in host-private application storage, not the account DB.
/// The format contains shell metadata only; there is no draft body, profile secret or URL.
pub struct LayoutStore {
    conn: Connection,
}

fn identity(db: &Connection) -> Result<(i64, i64)> {
    Ok((
        db.query_row("PRAGMA application_id", [], |r| r.get(0))?,
        db.query_row("PRAGMA user_version", [], |r| r.get(0))?,
    ))
}

impl LayoutStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(3))?;
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA synchronous=EXTRA; PRAGMA secure_delete=ON;",
        )?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match identity(&tx)? {
            (APP_ID, SCHEMA) => (),
            (0, 0)
                if tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| {
                    r.get::<_, i64>(0)
                })? == 0 =>
            {
                tx.execute_batch("CREATE TABLE layout_meta (singleton INTEGER PRIMARY KEY CHECK(singleton=1), revision INTEGER NOT NULL CHECK(revision>=0)) STRICT;
                    INSERT INTO layout_meta VALUES (1,0);
                    CREATE TABLE layout_slots (slot INTEGER PRIMARY KEY CHECK(slot BETWEEN 0 AND 8), format INTEGER NOT NULL, body BLOB NOT NULL) STRICT;
                    PRAGMA application_id=0x4e464c59; PRAGMA user_version=1;")?;
            }
            _ => return Err(LayoutError::UnsupportedVersion),
        }
        tx.commit()?;
        Ok(Self { conn })
    }
    pub fn dispatch(
        &mut self,
        request: LayoutRequest,
        context: &[VerifiedServer],
    ) -> Result<LayoutSnapshot> {
        self.run(Action::Dispatch(request), &trusted(context)?)
    }
    /// Persist an exact checked copy of the current layout in a fixed local slot.
    pub fn save_preset(
        &mut self,
        slot: u8,
        revision: u64,
        context: &[VerifiedServer],
    ) -> Result<LayoutSnapshot> {
        self.run(Action::Capture(preset(slot)?, revision), &trusted(context)?)
    }
    pub fn restore_preset(
        &mut self,
        slot: u8,
        revision: u64,
        context: &[VerifiedServer],
    ) -> Result<LayoutSnapshot> {
        self.run(Action::Restore(preset(slot)?, revision), &trusted(context)?)
    }
    pub fn remove_preset(
        &mut self,
        slot: u8,
        revision: u64,
        context: &[VerifiedServer],
    ) -> Result<LayoutSnapshot> {
        self.run(
            Action::RemovePreset(preset(slot)?, revision),
            &trusted(context)?,
        )
    }
    /// The host serializes this with logout/remove and keeps its tombstone on failure.
    pub fn discard_server(&mut self, server_id: &str) -> Result<()> {
        if !is_server_id(server_id) {
            return Err(LayoutError::Invalid("invalid server ID"));
        }
        self.run(Action::Discard(server_id.to_owned()), &Trusted::new())
            .map(|_| ())
    }
}

fn preset(s: u8) -> Result<u8> {
    if (1..=PRESET_SLOTS).contains(&s) {
        Ok(s)
    } else {
        Err(LayoutError::Invalid("unknown preset slot"))
    }
}

type Slots = BTreeMap<u8, Document>;

fn load(tx: &Transaction<'_>) -> Result<(Slots, BTreeSet<u8>)> {
    // Read and bound metadata first; never allocate a corrupt oversized BLOB.
    let mut stmt =
        tx.prepare("SELECT slot,format,length(body) FROM layout_slots ORDER BY slot LIMIT 10")?;
    let records = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut slots = Slots::new();
    let mut bad = BTreeSet::new();
    for (slot, format, size) in records {
        if !(0..=i64::from(PRESET_SLOTS)).contains(&slot) || format != i64::from(LAYOUT_VERSION) {
            return Err(LayoutError::UnsupportedVersion);
        }
        let slot = slot as u8;
        if !(1..=MAX_STORED as i64).contains(&size) {
            bad.insert(slot);
            continue;
        }
        let bytes: Vec<u8> =
            tx.query_row("SELECT body FROM layout_slots WHERE slot=?1", [slot], |r| {
                r.get(0)
            })?;
        // Check the layout version before typed decoding: future nodes need not be
        // understood, but must never be 'repaired' into an empty layout by this binary.
        #[derive(Deserialize)]
        struct Header {
            layout: Version,
        }
        #[derive(Deserialize)]
        struct Version {
            version: u64,
        }
        match bounded_json::<Header>(&bytes, MAX_STORED) {
            Ok(h) if h.layout.version != u64::from(LAYOUT_VERSION) => {
                return Err(LayoutError::UnsupportedVersion)
            }
            Err(_) => {
                bad.insert(slot);
                continue;
            }
            _ => (),
        }
        match bounded_json::<Document>(&bytes, MAX_STORED).and_then(|d| {
            d.validate()?;
            Ok(d)
        }) {
            Ok(d) => {
                slots.insert(slot, d);
            }
            Err(LayoutError::UnsupportedVersion) => return Err(LayoutError::UnsupportedVersion),
            Err(_) => {
                bad.insert(slot);
            }
        }
    }
    Ok((slots, bad))
}

fn tick(revision: &mut u64) -> Result<()> {
    if *revision >= MAX_SAFE_INTEGER {
        return Err(LayoutError::Storage);
    }
    *revision += 1;
    Ok(())
}

fn current(slots: &Slots) -> Document {
    slots.get(&ACTIVE).cloned().unwrap_or_default()
}

fn execute(
    action: Action,
    slots: &mut Slots,
    revision: u64,
    repaired: bool,
    ctx: &Trusted,
) -> Result<()> {
    match &action {
        Action::Dispatch(LayoutRequest::Get) | Action::Discard(_) => (),
        Action::Dispatch(
            LayoutRequest::Save { revision: r, .. } | LayoutRequest::Reset { revision: r },
        )
        | Action::Capture(_, r)
        | Action::Restore(_, r)
        | Action::RemovePreset(_, r) => {
            if repaired || *r != revision {
                return Err(LayoutError::Conflict);
            }
        }
    }
    // Losing selection or online verification does not advance the revision. Recheck
    // both ends of each management operation in this transaction, before any write.
    let visible = |slot: u8| !slots.get(&slot).is_some_and(|doc| doc.withheld(ctx));
    let allowed = match &action {
        Action::Dispatch(LayoutRequest::Get) | Action::Discard(_) => true,
        Action::Dispatch(LayoutRequest::Save { .. } | LayoutRequest::Reset { .. }) => {
            visible(ACTIVE)
        }
        Action::Capture(slot, _) | Action::Restore(slot, _) => visible(ACTIVE) && visible(*slot),
        Action::RemovePreset(slot, _) => visible(*slot),
    };
    if !allowed {
        return Err(LayoutError::Withheld);
    }
    match action {
        Action::Dispatch(LayoutRequest::Get) => (),
        Action::Dispatch(LayoutRequest::Reset { .. }) => {
            slots.remove(&ACTIVE);
        }
        Action::Dispatch(LayoutRequest::Save { layout, .. }) => {
            let doc = Document::bound(layout, ctx)?;
            if doc.layout.windows.is_empty() {
                slots.remove(&ACTIVE);
            } else {
                slots.insert(ACTIVE, doc);
            }
        }
        Action::Capture(slot, _) => {
            let active = current(slots);
            if active.layout.windows.is_empty() {
                return Err(LayoutError::Invalid("cannot capture an empty layout"));
            }
            slots.insert(slot, active);
        }
        Action::Restore(slot, _) => {
            let preset = slots.get(&slot).ok_or(LayoutError::NotFound)?;
            slots.insert(ACTIVE, preset.clone());
        }
        Action::RemovePreset(slot, _) => {
            slots.remove(&slot);
        }
        Action::Discard(server) => {
            let removed = BTreeSet::from([server]);
            slots.retain(|_, d| {
                d.remove(&removed);
                !d.layout.windows.is_empty()
            });
        }
    }
    Ok(())
}

impl LayoutStore {
    fn run(&mut self, action: Action, ctx: &Trusted) -> Result<LayoutSnapshot> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if identity(&tx)? != (APP_ID, SCHEMA) {
            return Err(LayoutError::UnsupportedVersion);
        }
        let raw: i64 = tx.query_row(
            "SELECT revision FROM layout_meta WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        let mut revision = u64::try_from(raw).map_err(|_| LayoutError::Storage)?;
        if revision > MAX_SAFE_INTEGER {
            return Err(LayoutError::Storage);
        }
        let (before, bad) = load(&tx)?;
        let mut slots = before.clone();
        slots.retain(|_, d| {
            d.reconcile(ctx);
            !d.layout.windows.is_empty()
        });
        let repaired = !bad.is_empty() || before != slots;
        // A stale mutation can still discover a true identity change. Commit just the
        // repair even when returning a conflict; never re-stamp an old UI snapshot.
        let result = execute(action, &mut slots, revision, repaired, ctx);
        if repaired || slots != before {
            tick(&mut revision)?;
            for slot in bad
                .iter()
                .chain(before.keys().filter(|s| !slots.contains_key(s)))
            {
                tx.execute("DELETE FROM layout_slots WHERE slot=?1", [slot])?;
            }
            for (slot, d) in &slots {
                if before.get(slot) == Some(d) {
                    continue;
                }
                let bytes = serde_json::to_vec(d).map_err(|_| LayoutError::Storage)?;
                if bytes.len() > MAX_STORED {
                    return Err(LayoutError::TooLarge);
                }
                tx.execute("INSERT INTO layout_slots(slot,format,body) VALUES (?1,?2,?3) ON CONFLICT(slot) DO UPDATE SET format=excluded.format,body=excluded.body", params![slot, LAYOUT_VERSION, bytes])?;
            }
            tx.execute(
                "UPDATE layout_meta SET revision=?1 WHERE singleton=1",
                [revision as i64],
            )?;
        }
        tx.commit()?;
        result?;
        Ok(current(&slots).snapshot(revision, ctx))
    }
}
