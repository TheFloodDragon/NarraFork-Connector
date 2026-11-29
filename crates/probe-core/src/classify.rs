use std::collections::HashSet;

use serde_json::Value;

use crate::{
    input::{alias, Event, Trace},
    shape, Classification as C, Family, Report,
};

struct Request<'a> {
    id: &'a str,
    single_messages: bool,
    a_compatible: bool,
    version: Option<u64>,
    anchored: bool,
}

fn request<'a>(v: &'a Value, narrator: &str) -> Option<Request<'a>> {
    let map = v.as_object()?;
    let id = v["requestId"].as_str().filter(|s| alias(s, b'r'))?;
    let version = map.get("version").map(Value::as_u64);
    if matches!(version, Some(None)) {
        return None;
    }
    let version = version.flatten();
    let anchor = map.get("catchUpCursor");
    if anchor.is_some_and(|c| !shape::cursor(c)) {
        return None;
    }
    let single_messages = match v["type"].as_str()? {
        "subscribe" => {
            if !map.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "type"
                        | "requestId"
                        | "narratorIds"
                        | "kind"
                        | "version"
                        | "catchUpCursor"
                        | "protocol"
                        | "downgrade"
                )
            }) || map.get("downgrade").is_some_and(|d| !d.is_boolean())
                || map
                    .get("protocol")
                    .is_some_and(|p| !matches!(p.as_u64(), Some(1 | 2)))
            {
                return None;
            }
            let kind = map.get("kind").map_or(Some("messages"), Value::as_str)?;
            if !matches!(kind, "messages" | "panel" | "list" | "activity") {
                return None;
            }
            let ids = v["narratorIds"].as_array()?;
            let mut distinct = HashSet::new();
            if ids.len() > 100
                || !ids.iter().all(|n| {
                    n.as_str()
                        .is_some_and(|s| alias(s, b'n') && distinct.insert(s))
                })
                || !distinct.contains(narrator)
            {
                return None;
            }
            ids.len() == 1 && kind == "messages"
        }
        "sync_check" => {
            if !map.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "type" | "requestId" | "narratorId" | "kind" | "version" | "catchUpCursor"
                )
            }) || v["narratorId"].as_str() != Some(narrator)
                || version.is_none()
                || map
                    .get("kind")
                    .is_some_and(|k| k.as_str() != Some("messages"))
            {
                return None;
            }
            true
        }
        _ => return None,
    };
    Some(Request {
        id,
        single_messages,
        a_compatible: !map.contains_key("protocol") && !map.contains_key("downgrade"),
        version,
        anchored: anchor.is_some(),
    })
}

fn connection_limit(v: &Value) -> bool {
    v["type"] == "error"
        && v["code"] == "NARRATOR_SUBSCRIPTION_LIMIT_EXCEEDED"
        && v["maxSubscriptions"].as_u64().is_some_and(|n| n > 0)
}

#[derive(Default)]
struct Probe<'a> {
    report: Report,
    page_version: Option<u64>,
    pending: Option<Request<'a>>,
    // IDs are single use within the trace. Reuse makes every reply to that ID ambiguous.
    used: HashSet<&'a str>,
    limited: bool,
}

impl<'a> Probe<'a> {
    fn clear(&mut self, classification: C) {
        self.pending = None;
        self.report.history_family = None;
        self.page_version = None;
        self.report.classification = classification;
    }

    fn snapshot_only(&mut self) {
        if self.report.history_family.is_some() {
            self.report.classification = if self.limited {
                C::SubscriptionLimit
            } else {
                C::HistoryOnly
            };
        }
    }

    fn history(&mut self, path: &str, status: u16, mime: &str, body: &Value, narrator: &str) {
        if !path
            .strip_prefix("/api/narrators/")
            .and_then(|p| p.strip_suffix("/pretext-document"))
            .is_some_and(|id| id == narrator)
        {
            self.report.counts.unrecognized += 1;
            return;
        }
        // Starting a new authorized-window read invalidates all earlier request evidence.
        self.clear(C::Unknown);
        match (status, mime) {
            (401, _) => self.clear(C::AuthRequired),
            (403 | 404, _) => self.clear(C::AccessDenied),
            (409, _) => self.clear(C::RevalidateWindow),
            (429, _) => self.clear(C::RateLimited),
            (503, "application/json") if body["code"] == "POSTGRES_UNSUPPORTED" => {
                self.clear(C::ServerUnsupported)
            }
            (503, _) => self.clear(C::ServiceUnavailable),
            (200, "application/json") => match shape::page(body, narrator) {
                Some((family, version)) => {
                    self.report.history_family = Some(family);
                    self.page_version = Some(version);
                    self.report.counts.history_pages += 1;
                    self.snapshot_only();
                }
                None => self.report.counts.unrecognized += 1,
            },
            _ => self.report.counts.unrecognized += 1,
        }
    }

    fn observe_request(&mut self, frame: &'a Value, narrator: &str) {
        // Do not pair a late reply to an earlier request after a new (even malformed)
        // same-scope attempt. A known REST page can still be used as a snapshot.
        self.pending = None;
        self.snapshot_only();
        let Some(req) = request(frame, narrator) else {
            self.report.counts.unrecognized += 1;
            return;
        };
        if !self.used.insert(req.id) {
            self.report.counts.unrecognized += 1;
            return;
        }
        self.report.counts.requests += 1;
        self.pending = Some(req);
    }

    fn reply(&mut self, frame: &Value, narrator: &str) {
        let Some(kind) = frame["type"].as_str() else {
            self.report.counts.unrecognized += 1;
            return;
        };
        if !matches!(
            kind,
            "catch_up" | "sync_ok" | "full_reload" | "subscribe_denied"
        ) {
            // Streaming notifications are neither terminal ACKs nor a protocol witness.
            if !matches!(
                kind,
                "streaming_snapshot"
                    | "activity_snapshot"
                    | "message_upserted"
                    | "block_opened"
                    | "block_delta"
                    | "message"
                    | "user_message"
                    | "message_updated"
            ) {
                self.report.counts.unrecognized += 1;
                self.snapshot_only();
            }
            return;
        }
        if frame["narratorId"].as_str() != Some(narrator) {
            self.report.counts.unmatched_replies += 1;
            return;
        }
        let denied = kind == "subscribe_denied";
        let (field, other) = if denied {
            ("requestId", "subscriptionRequestId")
        } else {
            ("subscriptionRequestId", "requestId")
        };
        if frame.get(other).is_some() {
            self.report.counts.unmatched_replies += 1;
            return;
        }
        // A server-initiated revocation or reload has no request. It invalidates
        // state, but must not be counted as a reply to an outstanding request.
        if frame.get(field).is_none() && matches!(kind, "subscribe_denied" | "full_reload") {
            self.clear(if denied {
                C::AccessDenied
            } else {
                C::RevalidateWindow
            });
            return;
        }
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| frame[field].as_str() == Some(p.id) && (denied || p.single_messages))
        {
            self.report.counts.unmatched_replies += 1;
            return;
        }
        let Some(req) = self.pending.take() else {
            return;
        };
        match kind {
            "subscribe_denied" => self.clear(C::AccessDenied),
            "full_reload" => self.clear(C::RevalidateWindow),
            "sync_ok"
                if frame["version"]
                    .as_u64()
                    .is_some_and(|v| req.version.is_none_or(|r| v >= r)) =>
            {
                // Shared A/B shape. It is not authorization, a family witness or a proof of completeness.
                self.snapshot_only();
            }
            "catch_up" => {
                let evidence = shape::catch_up(frame, narrator);
                if let (Some((family, version)), Some(page)) = (evidence, self.page_version) {
                    if self.report.history_family == Some(family)
                        && req.anchored
                        && req.version.is_none_or(|v| v == page)
                        && version >= page
                        && (family != Family::ATree || req.a_compatible)
                        && !self.limited
                    {
                        self.report.classification = match family {
                            Family::ATree => C::ATree,
                            Family::BBlocks => C::BBlocks,
                        };
                        self.report.counts.correlated_replies += 1;
                        return;
                    }
                }
                self.report.counts.unrecognized += 1;
                self.snapshot_only();
                return;
            }
            _ => {
                self.report.counts.unrecognized += 1;
                self.snapshot_only();
                return;
            }
        }
        self.report.counts.correlated_replies += 1;
    }
}

pub(super) fn trace(observation: Trace) -> Report {
    let mut probe = Probe::default();
    let current = &observation.current;
    probe.report.counts.events = observation.events.len();
    for event in &observation.events {
        let scope = event.scope();
        let limited = matches!(event, Event::Frame { frame, .. } if connection_limit(frame));
        // The capacity diagnostic is about this connection, not the narrator that
        // triggered it. Never accept it from a different profile or expired generation.
        if scope.profile != current.profile
            || scope.auth_epoch != current.auth_epoch
            || scope.pane_epoch != current.pane_epoch
            || (!limited && scope.narrator_id != current.narrator_id)
        {
            probe.report.counts.stale_scope += 1;
            continue;
        }
        if matches!(
            probe.report.classification,
            C::AuthRequired | C::AccessDenied | C::ServerUnsupported
        ) {
            continue;
        }
        if limited {
            probe.limited = true;
            probe.pending = None;
            probe.report.classification = C::SubscriptionLimit;
            probe.report.counts.connection_limits += 1;
            continue;
        }
        match event {
            Event::History {
                path,
                status,
                content_type,
                body,
                ..
            } => probe.history(path, *status, content_type, body, &current.narrator_id),
            Event::Request { frame, .. } => probe.observe_request(frame, &current.narrator_id),
            Event::Frame { frame, .. } => probe.reply(frame, &current.narrator_id),
        }
    }
    probe.report
}
