use std::io::{self, Read};

use serde_json::{json, Value};

use super::{
    analyze, analyze_reader, Classification as C, Family, InputError as E, Report, MAX_EVENTS,
    MAX_INPUT_BYTES,
};

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!("../../../fixtures/protocol/", $name, ".json"))
    };
}

const A: &[u8] = fixture!("a-tree");
const B: &[u8] = fixture!("b-block");
const DENIED: &[u8] = fixture!("subscribe-denied");
const LIMIT: &[u8] = fixture!("subscription-limit");

fn doc(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}
fn run(v: &Value) -> Report {
    analyze(&serde_json::to_vec(v).unwrap()).unwrap()
}
fn invalid(v: &Value) -> E {
    analyze(&serde_json::to_vec(v).unwrap()).unwrap_err()
}
fn events(v: &mut Value) -> &mut Vec<Value> {
    v["events"].as_array_mut().unwrap()
}
fn remove(v: &mut Value, key: &str) {
    v.as_object_mut().unwrap().remove(key);
}

#[test]
fn every_named_fixture_has_a_stable_classification_and_only_fixed_output() {
    let cases: &[(&[u8], C)] = &[
        (A, C::ATree),
        (B, C::BBlocks),
        (fixture!("unknown"), C::Unknown),
        (LIMIT, C::SubscriptionLimit),
        (fixture!("postgres-503"), C::ServerUnsupported),
        (fixture!("window-409"), C::RevalidateWindow),
        (fixture!("stale-epoch"), C::Unknown),
        (fixture!("wrong-ack"), C::HistoryOnly),
        (fixture!("cross-profile"), C::Unknown),
        (DENIED, C::AccessDenied),
        (fixture!("non-first-party"), C::Unknown),
        (fixture!("sync-ok"), C::HistoryOnly),
        (fixture!("full-reload"), C::RevalidateWindow),
        (fixture!("auth-401"), C::AuthRequired),
        (fixture!("rate-429"), C::RateLimited),
        (fixture!("server-revoked"), C::AccessDenied),
        (fixture!("history-only"), C::HistoryOnly),
    ];
    for (input, expected) in cases {
        let actual = analyze(input).unwrap();
        assert_eq!(&actual.classification, expected);
        assert_eq!(analyze_reader(*input).unwrap(), actual);
        let output = serde_json::to_value(actual).unwrap();
        assert_eq!(output.as_object().unwrap().len(), 3);
        assert!(output["counts"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_u64));
        let output = output.to_string();
        for private in [
            "p1",
            "n1",
            "m1",
            "r1",
            "b1",
            "[redacted]",
            "/api/",
            "messageVersion",
            "profile",
            "text",
        ] {
            assert!(!output.contains(private));
        }
    }
}

#[test]
fn a_and_b_need_both_a_recognized_current_page_and_matching_catch_up() {
    for (fixture, family) in [(A, Family::ATree), (B, Family::BBlocks)] {
        let r = analyze(fixture).unwrap();
        assert_eq!(r.history_family, Some(family));
        assert_eq!(
            (
                r.counts.events,
                r.counts.history_pages,
                r.counts.requests,
                r.counts.correlated_replies
            ),
            (3, 1, 1, 1)
        );
        let mut v = doc(fixture);
        events(&mut v).remove(0);
        assert_eq!(run(&v).classification, C::Unknown);
        let mut v = doc(fixture);
        events(&mut v).pop();
        assert_eq!(run(&v).classification, C::HistoryOnly);
        let mut v = doc(fixture);
        v["events"][2] = doc(if fixture == A { B } else { A })["events"][2].clone();
        assert_eq!(run(&v).classification, C::HistoryOnly);
    }
}

#[test]
fn replies_do_not_use_a_wrong_field_id_or_narrator() {
    for (field, value) in [
        ("subscriptionRequestId", "r2"),
        ("subscriptionRequestId", "m1"),
        ("narratorId", "n2"),
    ] {
        let mut v = doc(A);
        v["events"][2]["frame"][field] = json!(value);
        let r = run(&v);
        assert_eq!(
            (
                r.classification,
                r.counts.correlated_replies,
                r.counts.unmatched_replies
            ),
            (C::HistoryOnly, 0, 1)
        );
    }
    for also_correct in [false, true] {
        let mut v = doc(B);
        let f = &mut v["events"][2]["frame"];
        f["requestId"] = json!("r1");
        if !also_correct {
            remove(f, "subscriptionRequestId");
        }
        assert_eq!(run(&v).classification, C::HistoryOnly);
        let mut v = doc(DENIED);
        let f = &mut v["events"][1]["frame"];
        f["subscriptionRequestId"] = json!("r3");
        if !also_correct {
            remove(f, "requestId");
        }
        assert_eq!(run(&v).classification, C::Unknown);
    }
}

#[test]
fn requests_must_precede_replies_be_current_and_have_single_use_ids() {
    let mut v = doc(A);
    events(&mut v).swap(1, 2);
    assert_eq!(run(&v).classification, C::HistoryOnly);
    for next in ["r1", "r2"] {
        let mut v = doc(B);
        let mut q = v["events"][1].clone();
        q["frame"]["requestId"] = json!(next);
        events(&mut v).insert(2, q);
        assert_eq!(run(&v).classification, C::HistoryOnly);
        assert_eq!(run(&v).counts.correlated_replies, 0);
    }
    let mut v = doc(A);
    let reply = v["events"][2].clone();
    events(&mut v).push(reply);
    let r = run(&v);
    assert_eq!(
        (r.counts.correlated_replies, r.counts.unmatched_replies),
        (1, 1)
    );
    let mut v = doc(A);
    let page = v["events"][0].clone();
    events(&mut v).insert(2, page);
    assert_eq!(run(&v).classification, C::HistoryOnly);
}

#[test]
fn only_single_messages_requests_can_confirm_body_catch_up() {
    for (field, value) in [
        ("kind", json!("list")),
        ("kind", json!("activity")),
        ("narratorIds", json!(["n1", "n2"])),
        ("narratorIds", json!(["n1", "n1"])),
        ("narratorIds", json!(["n2"])),
        ("catchUpCursor", json!({})),
        ("requestId", json!("m1")),
        ("version", json!(9)),
        ("version", json!(null)),
        ("unknown", json!(true)),
    ] {
        let mut v = doc(B);
        v["events"][1]["frame"][field] = value;
        assert_eq!(run(&v).classification, C::HistoryOnly);
    }
    let mut v = doc(A);
    v["events"][1]["frame"]["protocol"] = json!(2);
    assert_eq!(run(&v).classification, C::HistoryOnly);
    let mut v = doc(A);
    remove(&mut v["events"][1]["frame"], "catchUpCursor");
    assert_eq!(run(&v).classification, C::HistoryOnly);
    let mut v = doc(A);
    let q = &mut v["events"][1]["frame"];
    q["type"] = json!("sync_check");
    q["narratorId"] = json!("n1");
    remove(q, "narratorIds");
    assert_eq!(run(&v).classification, C::ATree);
}

#[test]
fn bounded_child_anchors_and_batch_ids() {
    let mut v = doc(B);
    v["events"][1]["frame"]["catchUpCursor"]["childAnchors"] =
        json!(vec![json!({"parentToolUseId":"t1"}); 33]);
    assert_eq!(run(&v).classification, C::HistoryOnly);
    let mut v = doc(DENIED);
    v["events"][0]["frame"]["narratorIds"] =
        json!((1..=101).map(|i| format!("n{i}")).collect::<Vec<_>>());
    assert_eq!(run(&v).counts.requests, 0);
    v["events"][0]["frame"]["narratorIds"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert_eq!(run(&v).classification, C::AccessDenied);
}

#[test]
fn stale_profile_auth_pane_and_narrator_do_not_ack_or_revoke() {
    for (field, other) in [
        ("profile", json!("p2")),
        ("authEpoch", json!(0)),
        ("paneEpoch", json!(1)),
        ("narratorId", json!("n2")),
    ] {
        let mut v = doc(A);
        v["events"][2]["scope"][field] = other.clone();
        let r = run(&v);
        assert_eq!(
            (r.classification, r.counts.stale_scope),
            (C::HistoryOnly, 1)
        );
        let mut v = doc(DENIED);
        v["events"][1]["scope"][field] = other;
        assert_eq!(run(&v).classification, C::Unknown);
    }
    assert_eq!(
        analyze(fixture!("cross-profile"))
            .unwrap()
            .counts
            .stale_scope,
        2
    );
    assert_eq!(
        analyze(fixture!("stale-epoch")).unwrap().counts.stale_scope,
        2
    );
}

#[test]
fn capacity_is_connection_scoped_not_an_ack_or_object_denial() {
    let mut v = doc(LIMIT);
    v["events"][0]["scope"]["narratorId"] = json!("n2");
    let r = run(&v);
    assert_eq!(
        (
            r.classification,
            r.counts.connection_limits,
            r.counts.correlated_replies
        ),
        (C::SubscriptionLimit, 1, 0)
    );
    for field in ["profile", "authEpoch", "paneEpoch"] {
        let mut stale = v.clone();
        stale["events"][0]["scope"][field] = if field == "profile" {
            json!("p2")
        } else {
            json!(1)
        };
        assert_eq!(run(&stale).classification, C::Unknown);
    }
    let mut blocked = doc(B);
    events(&mut blocked).insert(2, v["events"][0].clone());
    let r = run(&blocked);
    assert_eq!(
        (
            r.classification,
            r.history_family,
            r.counts.correlated_replies
        ),
        (C::SubscriptionLimit, Some(Family::BBlocks), 0)
    );
    v["events"][0]["frame"]["maxSubscriptions"] = json!(false);
    assert_eq!(run(&v).classification, C::Unknown);
}

#[test]
fn bare_eviction_masks_state_but_mismatched_denial_does_not() {
    let mut v = doc(DENIED);
    v["events"][1]["frame"]["requestId"] = json!("r2");
    assert_eq!(run(&v).classification, C::Unknown);
    let r = analyze(fixture!("server-revoked")).unwrap();
    assert_eq!(
        (r.classification, r.counts.correlated_replies),
        (C::AccessDenied, 0)
    );
    for (first, expected) in [
        (DENIED, C::AccessDenied),
        (fixture!("server-revoked").as_slice(), C::AccessDenied),
        (fixture!("auth-401").as_slice(), C::AuthRequired),
        (fixture!("postgres-503").as_slice(), C::ServerUnsupported),
    ] {
        let mut v = doc(first);
        events(&mut v).extend(doc(A)["events"].as_array().unwrap().iter().cloned());
        let r = run(&v);
        assert_eq!((r.classification, r.history_family), (expected, None));
    }
}

#[test]
fn first_party_json_only_and_http_errors_have_distinct_recoveries() {
    for status in [400, 401, 403, 404, 409, 429, 503] {
        let mut v = doc(A);
        events(&mut v).truncate(1);
        v["events"][0]["status"] = json!(status);
        let expected = match status {
            401 => C::AuthRequired,
            403 | 404 => C::AccessDenied,
            409 => C::RevalidateWindow,
            429 => C::RateLimited,
            503 => C::ServiceUnavailable,
            _ => C::Unknown,
        };
        assert_eq!(run(&v).classification, expected);
    }
    let mut v = doc(A);
    v["events"][0]["contentType"] = json!("text/html");
    assert_eq!(run(&v).classification, C::Unknown);
    for path in [
        "/api/narrators/n2/pretext-document",
        "/unknown",
        "/share",
        "/api/external/v1",
    ] {
        let mut v = doc(DENIED);
        let mut h = doc(fixture!("auth-401"))["events"][0].clone();
        h["path"] = json!(path);
        events(&mut v).insert(0, h);
        assert_eq!(run(&v).classification, C::AccessDenied);
    }
    let mut v = doc(fixture!("postgres-503"));
    v["events"][0]["contentType"] = json!("text/html");
    assert_eq!(run(&v).classification, C::ServiceUnavailable);
}

#[test]
fn versions_and_neutral_acks_do_not_certify_a_family() {
    let r = analyze(fixture!("sync-ok")).unwrap();
    assert_eq!(
        (
            r.classification,
            r.history_family,
            r.counts.correlated_replies
        ),
        (C::HistoryOnly, Some(Family::BBlocks), 1)
    );
    let mut v = doc(B);
    v["events"][2]["frame"]["messageVersion"] = json!(1);
    assert_eq!(run(&v).classification, C::HistoryOnly);
    let mut v = doc(fixture!("full-reload"));
    remove(&mut v["events"][1]["frame"], "subscriptionRequestId");
    let r = run(&v);
    assert_eq!(
        (r.classification, r.counts.correlated_replies),
        (C::RevalidateWindow, 0)
    );
    let mut v = doc(A);
    let h = doc(fixture!("window-409"))["events"][0].clone();
    events(&mut v).push(h);
    let r = run(&v);
    assert_eq!(
        (r.classification, r.history_family),
        (C::RevalidateWindow, None)
    );
}

#[test]
fn mixed_page_fields_bad_boundaries_and_cross_narrator_rows_are_not_evidence() {
    for fixture in [A, B] {
        for (key, value) in [
            ("maxSeq", json!(7)),
            ("minSeq", json!(false)),
            ("hasNext", json!(0)),
            ("orphanMessageIds", json!([])),
            ("cursor", json!({})),
            ("type", json!("catch_up")),
        ] {
            let mut v = doc(fixture);
            v["events"][0]["body"][key] = value;
            assert_eq!(run(&v).classification, C::Unknown);
        }
        let mut v = doc(fixture);
        v["events"][0]["body"]["messages"][0]["narratorId"] = json!("n2");
        assert_eq!(run(&v).classification, C::Unknown);
        let mut v = doc(fixture);
        let b = &mut v["events"][0]["body"];
        let row = b["messages"][0].clone();
        b["messages"].as_array_mut().unwrap().push(row);
        assert_eq!(run(&v).classification, C::Unknown);
    }
    let mut v = doc(A);
    v["events"][0]["body"]["messages"][0]["blockIds"] = json!([]);
    assert_eq!(run(&v).classification, C::Unknown);
}

#[test]
fn complete_and_owned_blocks_in_order_are_required() {
    for (field, value) in [
        ("messageId", json!("m1")),
        ("id", json!("b1")),
        ("ordinal", json!(1)),
        ("elements", json!(true)),
        ("phase", json!("unknown")),
    ] {
        let mut v = doc(B);
        v["events"][2]["frame"]["blocks"][0][field] = value;
        assert_eq!(run(&v).classification, C::HistoryOnly);
    }
    let mut v = doc(B);
    v["events"][2]["frame"]["blocks"] = json!([]);
    assert_eq!(run(&v).classification, C::HistoryOnly);
    let mut v = doc(B);
    v["events"][2]["frame"]["orphanMessageIds"] = json!(["m1"]);
    assert_eq!(run(&v).classification, C::HistoryOnly);
    let mut v = doc(B);
    v["events"][2]["frame"]["messages"][0]["parentMessageId"] = json!("m9");
    assert_eq!(run(&v).classification, C::HistoryOnly);
}

#[test]
fn privacy_schema_applies_to_unknown_and_stale_data_before_classification() {
    for (key, value) in [
        ("text", json!("secret@example.invalid")),
        ("text", json!("n1")),
        ("text", json!(1)),
        ("error", json!(["r1"])),
        ("message", json!("messages")),
        ("Authorization", json!("[redacted]")),
        ("unknown", json!("https://example.invalid/?token=x")),
        ("unknown", json!(9_007_199_254_740_992u64)),
    ] {
        let mut v = doc(fixture!("server-revoked"));
        let mut stale = doc(fixture!("stale-epoch"))["events"][0].clone();
        stale["frame"][key] = value;
        events(&mut v).push(stale);
        assert_eq!(invalid(&v), E::InvalidOrNotAnonymous);
    }
    let mut v = doc(A);
    v["current"]["profile"] = json!("m1");
    assert_eq!(invalid(&v), E::InvalidOrNotAnonymous);
    let mut v = doc(A);
    v["events"][2]["frame"]["unknown"] = json!({"unknown":"[redacted]"});
    let mut bytes = serde_json::to_string(&v).unwrap();
    bytes = bytes.replace(
        "\"unknown\":\"[redacted]\"",
        "\"unknown\":false,\"unknown\":true",
    );
    assert_eq!(analyze(bytes.as_bytes()), Err(E::InvalidOrNotAnonymous));
    assert_eq!(analyze(b"{} {}"), Err(E::InvalidOrNotAnonymous));
}

#[test]
fn never_accepts_write_observations_even_after_denials_or_under_old_identity() {
    let mut v = doc(DENIED);
    let mut stale = doc(A)["events"][0].clone();
    stale["scope"]["profile"] = json!("p2");
    stale["method"] = json!("POST");
    events(&mut v).push(stale);
    assert_eq!(invalid(&v), E::UnsupportedOperation);
    for ty in ["unknown", "sync_ok", "presence_join"] {
        let mut v = doc(DENIED);
        v["events"][0]["frame"]["type"] = json!(ty);
        assert!(matches!(
            invalid(&v),
            E::UnsupportedOperation | E::InvalidOrNotAnonymous
        ));
    }
}

#[test]
fn exact_byte_and_event_limits_and_bounded_reader() {
    let mut padded = A.to_vec();
    padded.resize(MAX_INPUT_BYTES, b' ');
    assert_eq!(analyze(&padded).unwrap().classification, C::ATree);
    padded.push(b' ');
    assert_eq!(analyze(&padded), Err(E::InputTooLarge));
    let mut stream = io::repeat(b' ').take((MAX_INPUT_BYTES * 3) as u64);
    assert_eq!(analyze_reader(&mut stream), Err(E::InputTooLarge));
    assert_eq!(stream.limit() as usize, MAX_INPUT_BYTES * 2 - 1);
    let mut v = doc(fixture!("stale-epoch"));
    let stale = v["events"][0].clone();
    v["events"] = json!(vec![stale.clone(); MAX_EVENTS]);
    assert_eq!(run(&v).counts.stale_scope, MAX_EVENTS);
    events(&mut v).push(stale);
    assert_eq!(invalid(&v), E::TooManyEvents);
}

#[test]
fn generic_nesting_and_arrays_are_bounded_before_shape_checks() {
    let mut v = doc(fixture!("unknown"));
    let mut nested = Value::Null;
    for _ in 0..40 {
        nested = json!([nested]);
    }
    v["events"][0]["body"]["unknown"] = nested;
    assert_eq!(invalid(&v), E::InvalidOrNotAnonymous);
    v["events"][0]["body"]["unknown"] = json!(vec![false; 1025]);
    assert_eq!(invalid(&v), E::InvalidOrNotAnonymous);
}
