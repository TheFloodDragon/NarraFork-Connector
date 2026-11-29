use std::{collections::BTreeMap, fmt};

use serde::{de, Deserialize, Deserializer};
use serde_json::Value;

use crate::{InputError, MAX_EVENTS};

const MAX_DEPTH: usize = 32;
const MAX_ARRAY_ITEMS: usize = 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Trace {
    pub format: String,
    pub current: Scope,
    pub events: Vec<Event>,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Scope {
    pub profile: String,
    pub auth_epoch: u64,
    pub pane_epoch: u64,
    pub narrator_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "channel", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Event {
    History {
        scope: Scope,
        method: String,
        path: String,
        status: u16,
        #[serde(rename = "contentType")]
        content_type: String,
        body: Value,
    },
    Request {
        scope: Scope,
        frame: Value,
    },
    Frame {
        scope: Scope,
        frame: Value,
    },
}

impl Event {
    pub fn scope(&self) -> &Scope {
        match self {
            Self::History { scope, .. }
            | Self::Request { scope, .. }
            | Self::Frame { scope, .. } => scope,
        }
    }
}

// Local aliases, not IDs from a real deployment. Every free string is either a
// small alias, a fixed wire term or the single redaction marker, even on unknown frames.
pub(crate) fn alias(s: &str, prefix: u8) -> bool {
    let bytes = s.as_bytes();
    (2..=5).contains(&bytes.len())
        && bytes[0] == prefix
        && bytes[1..].iter().all(u8::is_ascii_digit)
}

fn read_path(s: &str) -> bool {
    s.strip_prefix("/api/narrators/")
        .and_then(|rest| rest.strip_suffix("/pretext-document"))
        .is_some_and(|id| alias(id, b'n'))
}

fn safe_string(s: &str) -> bool {
    b"pnrmbeat".iter().any(|prefix| alias(s, *prefix))
        || read_path(s)
        || matches!(
            s,
            "connector-probe/1"
                | "history"
                | "request"
                | "frame"
                | "GET"
                | "POST"
                | "application/json"
                | "text/html"
                | "unknown"
                | "[redacted]"
                | "/unknown"
                | "/api/external/v1"
                | "/share"
                | "subscribe"
                | "sync_check"
                | "list"
                | "panel"
                | "messages"
                | "activity"
                | "catch_up"
                | "sync_ok"
                | "full_reload"
                | "subscribe_denied"
                | "error"
                | "activity_snapshot"
                | "streaming_snapshot"
                | "message_upserted"
                | "block_opened"
                | "block_delta"
                | "message"
                | "user_message"
                | "message_updated"
                | "user"
                | "assistant"
                | "system"
                | "input"
                | "output"
                | "reasoning"
                | "context"
                | "tool"
                | "text"
                | "open"
                | "done"
                | "failed"
                | "aborted"
                | "NARRATOR_SUBSCRIPTION_LIMIT_EXCEEDED"
                | "POSTGRES_UNSUPPORTED"
                | "PRETEXT_DOCUMENT_CHANGED"
                | "TOKEN_EXPIRED"
                | "RATE_LIMITED"
                | "UNAUTHORIZED"
                | "NOT_FOUND"
                | "FORBIDDEN"
                | "SESSION_REVOKED"
        )
}

fn safe_key(s: &str) -> bool {
    matches!(
        s,
        "format"
            | "current"
            | "events"
            | "channel"
            | "scope"
            | "profile"
            | "authEpoch"
            | "paneEpoch"
            | "method"
            | "path"
            | "status"
            | "contentType"
            | "body"
            | "frame"
            | "unknown"
            | "type"
            | "id"
            | "role"
            | "narratorId"
            | "narratorIds"
            | "seq"
            | "minSeq"
            | "maxSeq"
            | "hasPrev"
            | "hasNext"
            | "messages"
            | "messageVersion"
            | "version"
            | "protocol"
            | "contentJson"
            | "children"
            | "topLevel"
            | "orphanChildren"
            | "subagentActivities"
            | "blocks"
            | "blockIds"
            | "orphanMessageIds"
            | "parentMessageId"
            | "messageId"
            | "ordinal"
            | "kind"
            | "phase"
            | "subtype"
            | "revision"
            | "elements"
            | "wireId"
            | "attemptId"
            | "hasOriginal"
            | "cursor"
            | "catchUpCursor"
            | "parentLastMessageId"
            | "childAnchors"
            | "parentToolUseId"
            | "lastMessageId"
            | "requestId"
            | "subscriptionRequestId"
            | "downgrade"
            | "toolCalls"
            | "streamingBlocks"
            | "toolChunks"
            | "cause"
            | "blockId"
            | "elementId"
            | "text"
            | "error"
            | "code"
            | "message"
            | "maxSubscriptions"
            | "retryAfterSeconds"
            | "messageCode"
            | "textOffset"
            | "outputIndex"
            | "subagentOutputCounts"
    )
}

// Validate members while decoding, before a JSON map can silently overwrite a
// duplicate field. Never surface serde's error text, which may quote input bytes.
struct Anonymous(Value);

struct Seed(usize);

impl<'de> de::DeserializeSeed<'de> for Seed {
    type Value = Anonymous;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Anonymous, D::Error> {
        if self.0 > MAX_DEPTH {
            return Err(de::Error::custom("depth"));
        }
        struct Fields(usize);
        impl<'de> de::Visitor<'de> for Fields {
            type Value = Anonymous;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("anonymous protocol metadata")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Anonymous, E> {
                Ok(Anonymous(Value::Null))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Anonymous, E> {
                Ok(Anonymous(v.into()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Anonymous, E> {
                if v <= 9_007_199_254_740_991 {
                    Ok(Anonymous(v.into()))
                } else {
                    Err(E::custom("number"))
                }
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Anonymous, E> {
                if safe_string(s) {
                    Ok(Anonymous(s.into()))
                } else {
                    Err(E::custom("not anonymous"))
                }
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Anonymous, A::Error> {
                let mut values = Vec::new();
                while let Some(Anonymous(v)) = seq.next_element_seed(Seed(self.0 + 1))? {
                    if values.len() == MAX_ARRAY_ITEMS {
                        return Err(de::Error::custom("array limit"));
                    }
                    values.push(v);
                }
                Ok(Anonymous(Value::Array(values)))
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Anonymous, A::Error> {
                let mut members = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !safe_key(&key) || members.contains_key(&key) {
                        return Err(de::Error::custom("unexpected member"));
                    }
                    let Anonymous(value) = map.next_value_seed(Seed(self.0 + 1))?;
                    if matches!(key.as_str(), "text" | "error" | "message")
                        && value.as_str() != Some("[redacted]")
                    {
                        return Err(de::Error::custom("unredacted text"));
                    }
                    members.insert(key, value);
                }
                Ok(Anonymous(Value::Object(members.into_iter().collect())))
            }
        }
        deserializer.deserialize_any(Fields(self.0))
    }
}

impl<'de> Deserialize<'de> for Anonymous {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        de::DeserializeSeed::deserialize(Seed(0), deserializer)
    }
}

pub(crate) fn parse(bytes: &[u8]) -> Result<Trace, InputError> {
    if bytes.len() > crate::MAX_INPUT_BYTES {
        return Err(InputError::InputTooLarge);
    }
    let Anonymous(value) =
        serde_json::from_slice(bytes).map_err(|_| InputError::InvalidOrNotAnonymous)?;
    let trace: Trace =
        serde_json::from_value(value).map_err(|_| InputError::InvalidOrNotAnonymous)?;
    if trace.events.len() > MAX_EVENTS {
        return Err(InputError::TooManyEvents);
    }
    if trace.format != "connector-probe/1"
        || std::iter::once(&trace.current)
            .chain(trace.events.iter().map(Event::scope))
            .any(|s| !alias(&s.profile, b'p') || !alias(&s.narrator_id, b'n'))
    {
        return Err(InputError::InvalidOrNotAnonymous);
    }
    // Validate *all* requests, even in a stale scope or after a terminal denial.
    for event in &trace.events {
        match event {
            Event::History { method, .. } if method != "GET" => {
                return Err(InputError::UnsupportedOperation)
            }
            Event::Request { frame, .. }
                if !matches!(frame["type"].as_str(), Some("subscribe" | "sync_check")) =>
            {
                return Err(InputError::UnsupportedOperation)
            }
            _ => (),
        }
    }
    Ok(trace)
}
