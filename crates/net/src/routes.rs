//! Native business GETs checked against NarraFork 96e14b5012 and 5927a82cd1.
//! A/B share these request paths. Decode response shapes; a URL does not prove capability.
//! Auth/probe endpoints belong to the session layer, not this authenticated dispatcher.

use super::{Endpoint, NetError};
use std::fmt;
use url::Url;

pub const DEFAULT_PAGE_LIMIT: u16 = 40;
const MAX_PAGE: u16 = 100;
const MAX_SAFE_INTEGER: u64 = (1u64 << 53) - 1;

fn is_id_text(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

// The two narrator ACL exemption lists, plus literal room aliases. In particular,
// /chat/rooms/{narrator,bot}/:id can CREATE a room even when the method is GET.
const RESERVED_IDS: &[&str] = &[
    "named",
    "by-handle",
    "broken-models",
    "setup-assistant",
    "permissions",
    "questions",
    "human-attention",
    "draft-composer",
    "modeltrace",
    "whitelist-dirs",
    "blacklist-dirs",
    "cmd-whitelist",
    "cmd-blacklist",
    "workspace-devices",
    "workspace-directory-browse",
    "narrator",
    "bot",
    "dm",
];

/// One opaque path segment. No URL escaping, authority, dot, separator, or reserved alias.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceId(String);

impl ResourceId {
    pub fn parse(value: &str) -> Result<Self, NetError> {
        if !is_id_text(value, 128)
            || RESERVED_IDS
                .iter()
                .any(|word| word.eq_ignore_ascii_case(value))
        {
            return Err(NetError::InvalidInput);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A returned base64url continuation, not a URL, offset, or set of query parameters.
/// The originating request owns the cursor and its filters; do not interpret or synthesize it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Cursor(String);

impl Cursor {
    pub fn parse(value: &str) -> Result<Self, NetError> {
        if !is_id_text(value, 1024) {
            return Err(NetError::InvalidInput);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A/B return `permission:<id>` and `question:<id>`. B additionally returns `outline:{q,p,d}:<id>`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct AttentionId(String);

impl AttentionId {
    pub fn parse(value: &str) -> Result<Self, NetError> {
        let valid = [
            "permission:",
            "question:",
            "outline:q:",
            "outline:p:",
            "outline:d:",
        ]
        .into_iter()
        .any(|prefix| {
            value
                .strip_prefix(prefix)
                .is_some_and(|id| is_id_text(id, 200))
        });
        if !valid {
            return Err(NetError::InvalidInput);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// A cursor can encode object metadata; route diagnostics must not reveal it or private IDs.
macro_rules! redacted_debug {
    ($ty:ty) => {
        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($ty), "(..)"))
            }
        }
    };
}
redacted_debug!(ResourceId);
redacted_debug!(Cursor);
redacted_debug!(AttentionId);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NarratorStatus {
    Running,
    Waiting,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationFilter {
    Unread,
    All,
}

/// Exactly one direction. `seq` is exclusive in both directions, not an offset.
/// A pinned version is the expected server version; it is not a WS acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    Tail,
    Before {
        seq: u64,
        message_version: Option<u64>,
    },
    After {
        seq: u64,
        message_version: Option<u64>,
    },
}

/// Closed set: no raw URL, headers, auth, execution, room resolution or mutation.
/// Git status can invoke a device; task lists return all tasks including prompts. Neither has
/// a verified, least-privilege background status projection here. Use the foreground Web UI.
/// A/B's narrator `/access` also cannot attest that an owned, private narrator is ordinary
/// rather than a setup assistant or separately shared. A successful read is not offline consent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadRoute {
    Narrators {
        status: NarratorStatus,
        cursor: Option<Cursor>,
        limit: u16,
    },
    /// Only the work section; recent tabs are hints, never the set of running narrators.
    RecentTabs {
        cursor: Option<Cursor>,
        limit: u16,
    },
    Document {
        narrator: ResourceId,
        window: Window,
        limit: u16,
    },
    MessageLocation {
        narrator: ResourceId,
        message: ResourceId,
    },
    ChatUnread,
    ChatMessages {
        room: ResourceId,
        before_seq: Option<u64>,
        limit: u16,
    },
    HumanAttention {
        cursor: Option<Cursor>,
        limit: u16,
    },
    HumanAttentionDetail {
        attention: AttentionId,
    },
    NotificationCounts,
    Notifications {
        filter: NotificationFilter,
        cursor: Option<Cursor>,
        limit: u16,
    },
    KnowledgeReviewCount,
}

pub(crate) fn attention_decision_url(
    endpoint: &Endpoint,
    attention: &AttentionId,
) -> Result<Url, NetError> {
    let mut url = Url::parse(endpoint.canonical()).map_err(|_| NetError::InvalidInput)?;
    path(
        &mut url,
        ["narrators", "human-attention", attention.as_str()],
    )?;
    url.path_segments_mut()
        .map_err(|_| NetError::InvalidInput)?
        .push("decide");
    Ok(url)
}
impl ReadRoute {
    pub(crate) fn url(&self, endpoint: &Endpoint) -> Result<Url, NetError> {
        let mut url = Url::parse(endpoint.canonical()).map_err(|_| NetError::InvalidInput)?;
        match self {
            Self::Narrators {
                status,
                cursor,
                limit,
            } => {
                path(&mut url, ["narrators"])?;
                // A needs standalone=all for the ACL-paginated collection; B ignores it.
                // Both interpret an unknown status (including running) as all non-archived.
                let status = match status {
                    NarratorStatus::Running => "working",
                    NarratorStatus::Waiting => "waiting",
                    NarratorStatus::Idle => "idle",
                };
                url.query_pairs_mut()
                    .append_pair("standalone", "all")
                    .append_pair("status", status);
                page(&mut url, *limit, MAX_PAGE, cursor.as_ref(), 1024)?;
            }
            Self::RecentTabs { cursor, limit } => {
                path(&mut url, ["user-preferences", "recent-tabs"])?;
                url.query_pairs_mut().append_pair("section", "work");
                page(&mut url, *limit, 50, cursor.as_ref(), 500)?;
            }
            Self::Document {
                narrator,
                window,
                limit,
            } => {
                path(
                    &mut url,
                    ["narrators", narrator.as_str(), "pretext-document"],
                )?;
                let version = match *window {
                    Window::Tail => None,
                    Window::Before {
                        seq,
                        message_version,
                    } => {
                        number(&mut url, "beforeSeq", seq, 1)?;
                        message_version
                    }
                    Window::After {
                        seq,
                        message_version,
                    } => {
                        number(&mut url, "afterSeq", seq, 0)?;
                        message_version
                    }
                };
                if let Some(version) = version {
                    number(&mut url, "messageVersion", version, 0)?;
                }
                limit_pair(&mut url, *limit, MAX_PAGE)?;
            }
            Self::MessageLocation { narrator, message } => {
                path(
                    &mut url,
                    [
                        "narrators",
                        narrator.as_str(),
                        "message-location",
                        message.as_str(),
                    ],
                )?;
            }
            Self::ChatUnread => path(&mut url, ["chat", "unread"])?,
            Self::ChatMessages {
                room,
                before_seq,
                limit,
            } => {
                path(&mut url, ["chat", "rooms", room.as_str(), "messages"])?;
                if let Some(seq) = before_seq {
                    number(&mut url, "beforeSeq", *seq, 1)?;
                }
                limit_pair(&mut url, *limit, MAX_PAGE)?;
            }
            Self::HumanAttention { cursor, limit } => {
                path(&mut url, ["narrators", "human-attention"])?;
                page(&mut url, *limit, MAX_PAGE, cursor.as_ref(), 1024)?;
            }
            Self::HumanAttentionDetail { attention } => {
                path(
                    &mut url,
                    ["narrators", "human-attention", attention.as_str()],
                )?;
            }
            Self::NotificationCounts => path(&mut url, ["notifications", "unread-count"])?,
            Self::Notifications {
                filter,
                cursor,
                limit,
            } => {
                path(&mut url, ["notifications"])?;
                let status = match filter {
                    NotificationFilter::Unread => "unread",
                    NotificationFilter::All => "all",
                };
                url.query_pairs_mut().append_pair("status", status);
                page(&mut url, *limit, 50, cursor.as_ref(), 512)?;
            }
            Self::KnowledgeReviewCount => path(&mut url, ["knowledge", "review-inbox", "count"])?,
        }
        Ok(url)
    }

    pub fn tail(narrator: ResourceId) -> Self {
        Self::Document {
            narrator,
            window: Window::Tail,
            limit: DEFAULT_PAGE_LIMIT,
        }
    }

    /// A/B migrate recent-tab preferences or materialize lazy fork refs on upward scroll/locate.
    /// These GETs need an explicit foreground view. Attention detail can carry approval data.
    pub fn foreground_only(&self) -> bool {
        match self {
            Self::RecentTabs { .. }
            | Self::Document {
                window: Window::Before { .. },
                ..
            }
            | Self::MessageLocation { .. }
            | Self::HumanAttentionDetail { .. } => true,
            Self::Narrators { .. }
            | Self::Document {
                window: Window::Tail | Window::After { .. },
                ..
            }
            | Self::ChatUnread
            | Self::ChatMessages { .. }
            | Self::HumanAttention { .. }
            | Self::NotificationCounts
            | Self::Notifications { .. }
            | Self::KnowledgeReviewCount => false,
        }
    }

    /// Streaming body ceilings, including responses without Content-Length.
    pub(crate) fn byte_limit(&self) -> usize {
        match self {
            Self::Document { .. } => 8 * 1024 * 1024,
            Self::ChatMessages { .. } => 2 * 1024 * 1024,
            Self::Narrators { .. }
            | Self::RecentTabs { .. }
            | Self::HumanAttention { .. }
            | Self::Notifications { .. } => 1024 * 1024,
            Self::HumanAttentionDetail { .. } => 256 * 1024,
            Self::ChatUnread => 128 * 1024,
            Self::MessageLocation { .. }
            | Self::NotificationCounts
            | Self::KnowledgeReviewCount => 16 * 1024,
        }
    }
}

// Only fixed sequences above can append below the mount. pop_if_empty preserves root and
// nested mounts alike: no absolute join, authority substitution, or split of untrusted text.
fn path<const N: usize>(url: &mut Url, segments: [&str; N]) -> Result<(), NetError> {
    url.path_segments_mut()
        .map_err(|_| NetError::InvalidInput)?
        .pop_if_empty()
        .push("api")
        .extend(segments);
    Ok(())
}

fn number(url: &mut Url, key: &'static str, value: u64, min: u64) -> Result<(), NetError> {
    if !(min..=MAX_SAFE_INTEGER).contains(&value) {
        return Err(NetError::InvalidInput);
    }
    url.query_pairs_mut().append_pair(key, &value.to_string());
    Ok(())
}

fn limit_pair(url: &mut Url, limit: u16, max: u16) -> Result<(), NetError> {
    if !(1..=max).contains(&limit) {
        return Err(NetError::InvalidInput);
    }
    url.query_pairs_mut()
        .append_pair("limit", &limit.to_string());
    Ok(())
}

fn page(
    url: &mut Url,
    limit: u16,
    max: u16,
    cursor: Option<&Cursor>,
    cursor_max: usize,
) -> Result<(), NetError> {
    limit_pair(url, limit, max)?;
    if let Some(cursor) = cursor {
        if cursor.as_str().len() > cursor_max {
            return Err(NetError::InvalidInput);
        }
        url.query_pairs_mut().append_pair("cursor", cursor.as_str());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ResourceId {
        ResourceId::parse(s).unwrap()
    }
    fn doc(window: Window, limit: u16) -> ReadRoute {
        ReadRoute::Document {
            narrator: id("N-1"),
            window,
            limit,
        }
    }
    fn chat(before_seq: Option<u64>, limit: u16) -> ReadRoute {
        ReadRoute::ChatMessages {
            room: id("_R1"),
            before_seq,
            limit,
        }
    }
    fn ep() -> Endpoint {
        Endpoint::parse("https://nf.invalid/site").unwrap()
    }

    #[test]
    fn background_requires_a_route_without_lazy_migrations_or_private_forms() {
        for route in [
            ReadRoute::RecentTabs {
                cursor: None,
                limit: 40,
            },
            doc(
                Window::Before {
                    seq: 2,
                    message_version: None,
                },
                40,
            ),
            doc(
                Window::Before {
                    seq: 2,
                    message_version: Some(3),
                },
                1,
            ),
            ReadRoute::MessageLocation {
                narrator: id("n1"),
                message: id("m1"),
            },
            ReadRoute::HumanAttentionDetail {
                attention: AttentionId::parse("permission:r1").unwrap(),
            },
        ] {
            assert!(route.foreground_only());
        }
        for route in [
            ReadRoute::Narrators {
                status: NarratorStatus::Running,
                cursor: None,
                limit: 40,
            },
            ReadRoute::tail(id("n1")),
            doc(
                Window::After {
                    seq: 1,
                    message_version: None,
                },
                3,
            ),
            ReadRoute::ChatUnread,
            chat(None, 40),
            chat(Some(10), 2),
            ReadRoute::HumanAttention {
                cursor: None,
                limit: 40,
            },
            ReadRoute::NotificationCounts,
            ReadRoute::Notifications {
                filter: NotificationFilter::Unread,
                cursor: None,
                limit: 40,
            },
            ReadRoute::KnowledgeReviewCount,
        ] {
            assert!(!route.foreground_only());
        }
    }

    #[test]
    fn byte_caps_are_fixed_by_response_class_not_input_size() {
        let tail = ReadRoute::tail(id("n1"));
        assert_eq!(tail.byte_limit(), 8 * 1024 * 1024);
        assert_eq!(
            tail.byte_limit(),
            doc(
                Window::Before {
                    seq: 20,
                    message_version: Some(999)
                },
                1
            )
            .byte_limit()
        );
        assert_eq!(chat(Some(5), 1).byte_limit(), chat(None, 100).byte_limit());
        assert!(chat(None, 1).byte_limit() < tail.byte_limit());
        assert!(ReadRoute::ChatUnread.byte_limit() < chat(None, 1).byte_limit());
        assert_eq!(ReadRoute::NotificationCounts.byte_limit(), 16 * 1024);
        assert_eq!(ReadRoute::KnowledgeReviewCount.byte_limit(), 16 * 1024);
        assert_eq!(
            ReadRoute::MessageLocation {
                narrator: id("n1"),
                message: id("m1")
            }
            .byte_limit(),
            16 * 1024
        );
    }

    #[test]
    fn dynamic_segments_cannot_select_another_path_or_static_handler() {
        for value in [
            "",
            ".",
            "..",
            "../n2",
            "n/..",
            "//other.invalid",
            "https://x",
            r"x\y",
            "x%2Fy",
            "%2e%2e",
            "%252f",
            "％2f",
            "x?read=1",
            "x#section",
            "x;y",
            "a@b",
            "a:b",
            "a&b",
            "a+b",
            "a=b",
            "x y",
            "\tn",
            "n\n",
            "a\0b",
            "a／b",
            "中",
        ] {
            assert_eq!(ResourceId::parse(value), Err(NetError::InvalidInput));
        }
        for literal in RESERVED_IDS {
            assert_eq!(ResourceId::parse(literal), Err(NetError::InvalidInput));
            assert_eq!(
                ResourceId::parse(&literal.to_ascii_uppercase()),
                Err(NetError::InvalidInput)
            );
        }
        for value in ["_a", "-b", "f4f5b0c6-12a7-406d-ac0a-2123e695b615"] {
            assert_eq!(ResourceId::parse(value).unwrap().as_str(), value);
        }
        assert!(ResourceId::parse(&"a".repeat(128)).is_ok());
        assert!(ResourceId::parse(&"a".repeat(129)).is_err());

        for value in [
            "question:r1",
            "permission:024_R-1",
            "outline:q:x",
            "outline:p:X-2",
            "outline:d:_",
        ] {
            let attention = AttentionId::parse(value).unwrap();
            assert_eq!(attention.as_str(), value);
            let url = ReadRoute::HumanAttentionDetail { attention }
                .url(&ep())
                .unwrap();
            assert_eq!(url.path_segments().unwrap().next_back(), Some(value));
        }
        for value in [
            "",
            "permission",
            "permission:",
            "question:..",
            "question:/n",
            "question:abc%2f",
            "question:A?B",
            "permission:1:more",
            "outline:x:id",
            "outline:q:x\n",
            "OUTLINE:d:1",
            "https:id",
        ] {
            assert_eq!(AttentionId::parse(value), Err(NetError::InvalidInput));
        }
        assert!(AttentionId::parse(&format!("question:{}", "a".repeat(201))).is_err());
    }

    #[test]
    fn route_limits_reject_rather_than_clamp_or_drop_an_invalid_query() {
        let invalid = |r: ReadRoute| assert_eq!(r.url(&ep()), Err(NetError::InvalidInput));
        let notifications = |limit| ReadRoute::Notifications {
            filter: NotificationFilter::Unread,
            cursor: None,
            limit,
        };
        for bad in [0, 101, u16::MAX] {
            invalid(doc(Window::Tail, bad));
            invalid(chat(None, bad));
            invalid(ReadRoute::Narrators {
                status: NarratorStatus::Running,
                cursor: None,
                limit: bad,
            });
            invalid(ReadRoute::HumanAttention {
                cursor: None,
                limit: bad,
            });
        }
        for bad in [0, 51, 100, u16::MAX] {
            invalid(notifications(bad));
            invalid(ReadRoute::RecentTabs {
                cursor: None,
                limit: bad,
            });
        }
        invalid(chat(Some(0), 1));
        invalid(doc(
            Window::Before {
                seq: 0,
                message_version: None,
            },
            1,
        ));
        for unsafe_int in [MAX_SAFE_INTEGER + 1, u64::MAX] {
            invalid(chat(Some(unsafe_int), 1));
            invalid(doc(
                Window::Before {
                    seq: unsafe_int,
                    message_version: None,
                },
                1,
            ));
            invalid(doc(
                Window::After {
                    seq: unsafe_int,
                    message_version: None,
                },
                1,
            ));
            invalid(doc(
                Window::Before {
                    seq: 2,
                    message_version: Some(unsafe_int),
                },
                1,
            ));
            invalid(doc(
                Window::After {
                    seq: 2,
                    message_version: Some(unsafe_int),
                },
                1,
            ));
        }
        assert!(doc(
            Window::After {
                seq: MAX_SAFE_INTEGER,
                message_version: Some(MAX_SAFE_INTEGER)
            },
            100
        )
        .url(&ep())
        .is_ok());
    }

    #[test]
    fn opaque_cursors_cannot_carry_options_or_exceed_each_handlers_limit() {
        for value in [
            "",
            "x=y",
            "c&limit=0",
            "c%26limit",
            "c/next",
            "c+next",
            "a#b",
            "a.b",
            "\n",
            "？",
        ] {
            assert_eq!(Cursor::parse(value), Err(NetError::InvalidInput));
        }
        assert!(Cursor::parse(&"a".repeat(1025)).is_err());
        let cursor = |n: usize| Some(Cursor::parse(&"A".repeat(n)).unwrap());
        for n in [500, 501, 512, 513, 1024] {
            let recent = ReadRoute::RecentTabs {
                cursor: cursor(n),
                limit: 1,
            };
            let feed = ReadRoute::Notifications {
                filter: NotificationFilter::All,
                cursor: cursor(n),
                limit: 1,
            };
            let attention = ReadRoute::HumanAttention {
                cursor: cursor(n),
                limit: 1,
            };
            assert_eq!(recent.url(&ep()).is_ok(), n <= 500);
            assert_eq!(feed.url(&ep()).is_ok(), n <= 512);
            assert!(attention.url(&ep()).is_ok());
        }
        let value = "callerMetadata_123";
        let route = ReadRoute::Narrators {
            status: NarratorStatus::Waiting,
            cursor: Some(Cursor::parse(value).unwrap()),
            limit: 2,
        };
        assert!(!format!("{route:?}").contains(value));
        assert!(!format!("{:?}", id(value)).contains(value));
        assert!(
            !format!("{:?}", AttentionId::parse("permission:private").unwrap()).contains("private")
        );
    }

    #[test]
    fn exact_wire_contracts_stay_under_each_canonical_mount() {
        // Exact query sets as well as paths: no unfiltered collection, inferred totals, `fresh`,
        // room joins, read receipts, credentials, fake protocol selectors, or stray query marker.
        let cursor = || Some(Cursor::parse("eyJ2IjoxLCJpZCI6Ik4xIn0").unwrap());
        let cases = [
            (
                ReadRoute::Narrators {
                    status: NarratorStatus::Running,
                    cursor: cursor(),
                    limit: 100,
                },
                "api/narrators",
                Some("standalone=all&status=working&limit=100&cursor=eyJ2IjoxLCJpZCI6Ik4xIn0"),
            ),
            (
                ReadRoute::Narrators {
                    status: NarratorStatus::Waiting,
                    cursor: None,
                    limit: 1,
                },
                "api/narrators",
                Some("standalone=all&status=waiting&limit=1"),
            ),
            (
                ReadRoute::Narrators {
                    status: NarratorStatus::Idle,
                    cursor: cursor(),
                    limit: 40,
                },
                "api/narrators",
                Some("standalone=all&status=idle&limit=40&cursor=eyJ2IjoxLCJpZCI6Ik4xIn0"),
            ),
            (
                ReadRoute::RecentTabs {
                    cursor: None,
                    limit: 50,
                },
                "api/user-preferences/recent-tabs",
                Some("section=work&limit=50"),
            ),
            (
                ReadRoute::tail(id("N-1")),
                "api/narrators/N-1/pretext-document",
                Some("limit=40"),
            ),
            (
                doc(
                    Window::Before {
                        seq: 4,
                        message_version: None,
                    },
                    3,
                ),
                "api/narrators/N-1/pretext-document",
                Some("beforeSeq=4&limit=3"),
            ),
            (
                doc(
                    Window::Before {
                        seq: 4,
                        message_version: Some(0),
                    },
                    3,
                ),
                "api/narrators/N-1/pretext-document",
                Some("beforeSeq=4&messageVersion=0&limit=3"),
            ),
            (
                doc(
                    Window::After {
                        seq: 0,
                        message_version: None,
                    },
                    1,
                ),
                "api/narrators/N-1/pretext-document",
                Some("afterSeq=0&limit=1"),
            ),
            (
                doc(
                    Window::After {
                        seq: 7,
                        message_version: Some(9),
                    },
                    40,
                ),
                "api/narrators/N-1/pretext-document",
                Some("afterSeq=7&messageVersion=9&limit=40"),
            ),
            (
                ReadRoute::MessageLocation {
                    narrator: id("N-1"),
                    message: id("m_9"),
                },
                "api/narrators/N-1/message-location/m_9",
                None,
            ),
            (ReadRoute::ChatUnread, "api/chat/unread", None),
            (
                chat(None, 1),
                "api/chat/rooms/_R1/messages",
                Some("limit=1"),
            ),
            (
                chat(Some(32), 10),
                "api/chat/rooms/_R1/messages",
                Some("beforeSeq=32&limit=10"),
            ),
            (
                ReadRoute::HumanAttention {
                    cursor: None,
                    limit: 12,
                },
                "api/narrators/human-attention",
                Some("limit=12"),
            ),
            (
                ReadRoute::HumanAttentionDetail {
                    attention: AttentionId::parse("question:req_1").unwrap(),
                },
                "api/narrators/human-attention/question:req_1",
                None,
            ),
            (
                ReadRoute::NotificationCounts,
                "api/notifications/unread-count",
                None,
            ),
            (
                ReadRoute::Notifications {
                    filter: NotificationFilter::Unread,
                    cursor: None,
                    limit: 12,
                },
                "api/notifications",
                Some("status=unread&limit=12"),
            ),
            (
                ReadRoute::Notifications {
                    filter: NotificationFilter::All,
                    cursor: cursor(),
                    limit: 50,
                },
                "api/notifications",
                Some("status=all&limit=50&cursor=eyJ2IjoxLCJpZCI6Ik4xIn0"),
            ),
            (
                ReadRoute::KnowledgeReviewCount,
                "api/knowledge/review-inbox/count",
                None,
            ),
        ];
        for (raw, mount) in [
            ("https://NF.invalid:443", "/"),
            ("http://NF.invalid:80", "/"),
            ("http://[::1]:8080/mount", "/mount/"),
            ("https://nf.invalid/a", "/a/"),
            ("https://nf.invalid/ab/api/", "/ab/api/"),
            ("https://[2001:db8::1]:8443/.nf/team-2/", "/.nf/team-2/"),
        ] {
            let ep = Endpoint::parse(raw).unwrap();
            let base = Url::parse(ep.canonical()).unwrap();
            for (route, path, query) in &cases {
                let url = route.url(&ep).unwrap();
                assert_eq!(url.origin(), base.origin());
                assert_eq!(url.path(), format!("{mount}{path}"));
                assert_eq!(&url.query(), query);
                assert!(
                    url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none()
                );
            }
        }
    }
}
