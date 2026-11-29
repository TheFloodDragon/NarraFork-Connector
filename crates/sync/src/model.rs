use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::SyncError;

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b':'))
}

static SERIAL: AtomicU64 = AtomicU64::new(1);
pub(crate) fn serial() -> Result<u64, SyncError> {
    SERIAL
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_add(1))
        .map_err(|_| SyncError::Exhausted)
}

/// Native identity established by the host's selected mount and fresh first-party `/me`.
/// Neither these IDs nor a pane/request handle establish access on their own.
#[derive(Clone, Eq, PartialEq)]
pub struct Identity {
    server: String,
    user: String,
    epoch: u64,
}
impl Identity {
    pub fn new(server: &str, user: &str, auth_epoch: u64) -> Result<Self, SyncError> {
        if !valid_id(server) || !valid_id(user) || auth_epoch == 0 {
            return Err(SyncError::Invalid);
        }
        Ok(Self {
            server: server.to_owned(),
            user: user.to_owned(),
            epoch: auth_epoch,
        })
    }
    pub fn server_id(&self) -> &str {
        &self.server
    }
    pub fn user_id(&self) -> &str {
        &self.user
    }
    pub fn auth_epoch(&self) -> u64 {
        self.epoch
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Protocol {
    Tree,
    Blocks,
}
#[derive(Debug, Copy, Clone, Eq, Hash, Ord, PartialOrd, PartialEq, Serialize, Deserialize)]
pub enum PageKey {
    Tail,
    Before(i64),
}
impl PageKey {
    pub fn before_seq(self) -> Option<i64> {
        match self {
            Self::Tail => None,
            Self::Before(i) => Some(i),
        }
    }
}

/// Determined by the native identity/ACL and device policy, never by a page or WS payload.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum AccessClass {
    OwnedOrdinary,
    OnlineOnly,
    NoStore,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    System,
    Other,
}
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum Atom {
    Text(String),
    Tool,
    Unknown,
}
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Block {
    pub id: Option<String>,
    pub ordinal: u32,
    pub revision: u64,
    pub content: Vec<Atom>,
}
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Row {
    pub stream: String,
    pub id: String,
    pub seq: i64,
    pub role: Role,
    pub time: Option<i64>,
    pub parent: Option<String>,
    pub blocks: Vec<Block>,
}
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChildAnchor {
    pub parent_tool_use_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub narrator_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_id: Option<String>,
}
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Cursor {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_last_message_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub child_anchors: Vec<ChildAnchor>,
}
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct WindowPage {
    pub narrator: String,
    pub key: PageKey,
    pub protocol: Protocol,
    pub rows: Vec<Row>,
    pub min_seq: Option<i64>,
    pub max_seq: Option<i64>,
    pub has_prev: bool,
    pub has_next: bool,
    pub version: u64,
    pub cursor: Option<Cursor>,
}
impl WindowPage {
    pub(crate) fn narrator(&self) -> &str {
        &self.narrator
    }
    pub(crate) fn key(&self) -> PageKey {
        self.key
    }
    #[cfg(test)]
    pub(crate) fn sample(narrator: &str, key: PageKey, body: &str) -> Self {
        Self {
            narrator: narrator.to_owned(),
            key,
            protocol: Protocol::Tree,
            rows: vec![Row {
                stream: narrator.to_owned(),
                id: "m1".into(),
                seq: 1,
                role: Role::User,
                time: None,
                parent: None,
                blocks: vec![Block {
                    id: None,
                    ordinal: 0,
                    revision: 0,
                    content: vec![Atom::Text(body.to_owned())],
                }],
            }],
            min_seq: Some(1),
            max_seq: Some(1),
            has_prev: false,
            has_next: false,
            version: 1,
            cursor: None,
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ReaderStatus {
    FirstSync,
    Syncing,
    Offline,
    Locked,
    LostAccess,
    Unavailable,
    Online,
}
#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ReaderBlock {
    Text { text: String },
    Tool,
    Unknown,
}
#[derive(Clone, Serialize)]
pub struct ReaderRow {
    pub id: String,
    pub stream: String,
    pub role: Role,
    pub seq: i64,
    pub time: Option<i64>,
    pub blocks: Vec<ReaderBlock>,
}
impl From<&Row> for ReaderRow {
    fn from(r: &Row) -> Self {
        Self {
            id: r.id.clone(),
            stream: r.stream.clone(),
            role: r.role,
            seq: r.seq,
            time: r.time,
            blocks: r
                .blocks
                .iter()
                .flat_map(|b| {
                    b.content.iter().map(|item| match item {
                        Atom::Text(s) => ReaderBlock::Text { text: s.clone() },
                        Atom::Tool => ReaderBlock::Tool,
                        Atom::Unknown => ReaderBlock::Unknown,
                    })
                })
                .collect(),
        }
    }
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderView {
    pub status: ReaderStatus,
    pub confirmed_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub rows: Vec<ReaderRow>,
    pub before_seq: Option<i64>,
    pub anchor_lost: bool,
    pub gap: bool,
    pub revision: u64,
}
impl ReaderView {
    pub(crate) fn hidden(status: ReaderStatus, revision: u64) -> Self {
        Self {
            status,
            confirmed_at: None,
            expires_at: None,
            rows: Vec::new(),
            before_seq: None,
            anchor_lost: false,
            gap: true,
            revision,
        }
    }
}
