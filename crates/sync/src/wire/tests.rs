use super::*;
use serde_json::{json, Value};

const A: &[u8] = include_bytes!("../../../../fixtures/protocol/a-tree.json");
const B: &[u8] = include_bytes!("../../../../fixtures/protocol/b-block.json");
const UNKNOWN: &[u8] = include_bytes!("../../../../fixtures/protocol/unknown.json");
const LIMIT: &[u8] = include_bytes!("../../../../fixtures/protocol/subscription-limit.json");
const HIDDEN: &str = "wire-test-opaque-marker";
const VISIBLE: &str = "wire-test-visible-marker";

// Assertions compare structural facts or booleans. No assertion formats a row,
// frame, body or serde error; even a failed negative test must not echo input.
fn raw(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).expect("fixture encoding")
}
fn fixture(data: &[u8]) -> Value {
    serde_json::from_slice(data).ok().expect("fixture shape")
}
fn page(v: &Value) -> Result<WindowPage> {
    decode_page("n1", PageKey::Tail, 40, &raw(v))
}
fn frame(protocol: Protocol, v: &Value, grants: &[ChildGrant]) -> Result<Event> {
    decode_frame(protocol, "n1", grants, &raw(v))
}
fn grant() -> [ChildGrant; 1] {
    [ChildGrant {
        parent: "n1".into(),
        tool: "t1".into(),
        child: "n2".into(),
    }]
}
fn get_page(src: &[u8]) -> Value {
    fixture(src)["events"][0]["body"].clone()
}
fn get_catchup(src: &[u8]) -> Value {
    fixture(src)["events"][2]["frame"].clone()
}
fn bblock(id: &str, msg: &str, ordinal: usize, kind: &str, elems: Value) -> Value {
    json!({"id":id,"messageId":msg,"ordinal":ordinal,"kind":kind,"subtype":null,"phase":"done","revision":0,"wireId":null,"attemptId":null,"elements":elems,"hasOriginal":false})
}
fn env(id: &str, stream: &str, seq: i64, ids: Value) -> Value {
    json!({"id":id,"narratorId":stream,"role":"assistant","seq":seq,"parentMessageId":null,"blockIds":ids})
}
fn text_e() -> Value {
    json!({"type":"text","text":VISIBLE})
}
fn tree_row(id: &str, stream: &str, seq: i64) -> Value {
    json!({"id":id,"narratorId":stream,"role":"assistant","seq":seq,"contentJson":[text_e()]})
}

#[test]
fn both_fixed_fixture_families_use_the_correct_request_id_and_scope() {
    for (src, proto) in [(A, Protocol::Tree), (B, Protocol::Blocks)] {
        let doc = fixture(src);
        let p = page(&doc["events"][0]["body"]).expect("valid fixture page");
        assert!(p.protocol == proto && p.rows.len() == 1 && p.version == 10);
        let request = &doc["events"][1]["frame"]["requestId"];
        let e = frame(proto, &doc["events"][2]["frame"], &[]).expect("valid fixture reply");
        assert!(
            matches!(e, Event::CatchUp{request:r,rows,version:11,..} if Some(r.as_str()) == request.as_str() && rows.len() == 1)
        );
    }
    assert!(matches!(
        page(&get_page(UNKNOWN)),
        Err(WireError::Unsupported)
    ));
}

#[test]
fn bounds_and_pagination_do_not_fake_progress_or_clamp_input() {
    let mut p = get_page(A);
    assert!(decode_page("n1", PageKey::Tail, 0, &raw(&p)).is_err());
    p["hasNext"] = true.into();
    assert!(decode_page("n1", PageKey::Before(6), 1, &raw(&p)).is_err());
    assert!(decode_page("n1", PageKey::Before(7), 1, &raw(&p)).is_ok());
    p["messages"] = json!([]);
    p["minSeq"] = Value::Null;
    p["maxSeq"] = Value::Null;
    // Both audited servers can return an empty earlier page over a lazy-fork hole.
    assert!(decode_page("n1", PageKey::Before(7), 1, &raw(&p)).is_ok());
    p["hasNext"] = false.into();
    assert!(decode_page("n1", PageKey::Before(7), 1, &raw(&p)).is_err());
    let mut p = get_page(A);
    p["messages"][0]["contentJson"][0]["text"] = "x".repeat(projection::TEXT_BYTES + 1).into();
    assert!(matches!(page(&p), Err(WireError::TooLarge)));
    p["messages"][0]["contentJson"] = json!(vec![
        json!({"type":"text","text":"x".repeat(projection::TEXT_BYTES)});
        9
    ]);
    assert!(matches!(page(&p), Err(WireError::TooLarge)));
    p["messages"] = json!(vec![tree_row("m", "n1", 1); 513]);
    assert!(matches!(page(&p), Err(WireError::TooLarge)));
    assert!(matches!(
        target(&vec![b' '; json::FRAME_BYTES + 1]),
        Err(WireError::TooLarge)
    ));
    assert!(matches!(
        decode_page("n1", PageKey::Tail, 1, &vec![b' '; json::PAGE_BYTES + 1]),
        Err(WireError::TooLarge)
    ));
}

#[test]
fn duplicate_members_depth_and_trailing_values_never_reach_scope_selection() {
    for raw in [
        br#"{"type":"sync_ok","narratorId":"n1","narrator\u0049d":"n2"}"#.as_slice(),
        br#"{"type":"sync_ok","nested":{"id":"x","id":"y"}}"#,
        br#"{"type":"sync_ok"} {}"#,
        b"[]",
        b"{\xff}",
    ] {
        assert!(matches!(target(raw), Err(WireError::Malformed)));
    }
    let deep = format!("{{\"a\":{}0{}}}", "[".repeat(49), "]".repeat(49));
    assert!(matches!(target(deep.as_bytes()), Err(WireError::TooLarge)));
}

#[test]
fn mixed_input_commands_injections_flat_fallback_and_links_are_never_projected() {
    let mut p = get_page(A);
    p["messages"][0]["role"] = "user".into();
    for parts in [
        json!([{"type":"bash_command","command":HIDDEN},{"type":"text","text":HIDDEN}]),
        json!([{"type":"approval_form","text":HIDDEN}, {"type":"text","text":HIDDEN}]),
        json!([{"type":"text","text":HIDDEN,"form":{"submit":HIDDEN}}]),
        json!([{"type":"text","text":format!("/bash {HIDDEN}")}]),
        json!([{"type":"text","text":format!("/asset?k={HIDDEN}")}]),
        json!([{"type":"text_file","text":HIDDEN,"name":HIDDEN}]),
        json!([]),
    ] {
        p["messages"][0]["contentJson"] = parts;
        p["messages"][0]["contentText"] = HIDDEN.into();
        let row = &page(&p).expect("redacted tree").rows[0];
        assert!(row
            .blocks
            .iter()
            .flat_map(|b| &b.content)
            .all(|a| !matches!(a, Atom::Text(_))));
    }
    p["messages"][0]["contentJson"] = json!([text_e(),{"type":"image","url":HIDDEN}]);
    p["messages"][0]["createdAt"] = "1970-01-01T01:00:00.125+01:00".into();
    let p = page(&p).expect("ordinary user input");
    assert!(
        p.rows[0].time == Some(125)
            && matches!(&p.rows[0].blocks[0].content[..], [Atom::Text(s)] if s == VISIBLE)
    );
    assert!(matches!(&p.rows[0].blocks[1].content[..], [Atom::Unknown]));
}

#[test]
fn b_does_not_recover_text_from_opaque_block_kinds_or_subtypes() {
    let mut p = get_page(B);
    let blocks = [
        "reasoning",
        "tool",
        "context",
        "unrecognized",
        "input",
        "output",
    ];
    p["messages"][0]["blockIds"] = json!(["b0", "b1", "b2", "b3", "b4", "b5"]);
    p["blocks"] = Value::Array(
        blocks
            .iter()
            .enumerate()
            .map(|(i, k)| {
                bblock(
                    &format!("b{i}"),
                    "m1",
                    i,
                    k,
                    json!([{"type":"text","text":HIDDEN}]),
                )
            })
            .collect(),
    );
    p["blocks"][4]["subtype"] = "bash_command".into();
    let p = page(&p).expect("redacted blocks");
    assert!(p.rows[0]
        .blocks
        .iter()
        .flat_map(|b| &b.content)
        .all(|a| !matches!(a, Atom::Text(_))));
    assert!(matches!(&p.rows[0].blocks[1].content[..], [Atom::Tool]));
}

#[test]
fn a_nested_children_and_orphans_require_current_independent_binding() {
    let mut p = get_page(A);
    let mut child = tree_row("m1", "n2", 2);
    child["parentToolUseId"] = "t1".into();
    p["messages"][0]["children"] = json!([child.clone()]);
    assert!(matches!(page(&p), Err(WireError::Scope)));
    let page = decode_page_with_children("n1", PageKey::Tail, 1, &grant(), &raw(&p))
        .expect("bound nested child");
    assert!(
        page.rows.len() == 2
            && page.rows[0].stream != page.rows[1].stream
            && page.rows[0].id == page.rows[1].id
    );
    let mut cu = get_catchup(A);
    cu["orphanChildren"] = json!([child.clone()]);
    cu["cursor"]["childAnchors"] =
        json!([{"parentToolUseId":"t1","narratorId":"n2","lastMessageId":"m1"}]);
    cu["subagentActivities"] = json!([{"parentToolUseId":"t1","activity":{"subagentNarratorId":"n2","latestToolCalls":[],"model":HIDDEN}}]);
    assert!(
        matches!(frame(Protocol::Tree,&cu,&grant()),Ok(Event::CatchUp{rows,..}) if rows.len()==2 && rows[1].parent.as_deref()==Some("t1"))
    );
    assert!(matches!(
        frame(Protocol::Tree, &cu, &[]),
        Err(WireError::Scope)
    ));
    cu["cursor"]["childAnchors"][0]["narratorId"] = "n3".into();
    assert!(matches!(
        frame(Protocol::Tree, &cu, &grant()),
        Err(WireError::Scope)
    ));
    cu["cursor"]["childAnchors"][0]["narratorId"] = "n2".into();
    cu["subagentActivities"][0]["activity"]["subagentNarratorId"] = "n3".into();
    assert!(matches!(
        frame(Protocol::Tree, &cu, &grant()),
        Err(WireError::Scope)
    ));
}

#[test]
fn b_preorder_orphan_and_parent_id_collisions_do_not_merge_streams() {
    let mut cu = get_catchup(B);
    let root = env("m2", "n1", 7, json!(["b2"]));
    let mut child = env("m2", "n2", 1, json!(["bc"]));
    child["parentToolUseId"] = "t1".into();
    child["parentMessageId"] = "m2".into();
    cu["messages"] = json!([root.clone(), child.clone()]);
    cu["blocks"] = json!([
        bblock("bc", "m2", 0, "output", json!([text_e()])),
        bblock("b2", "m2", 0, "output", json!([text_e()]))
    ]);
    cu["cursor"]["childAnchors"] =
        json!([{"parentToolUseId":"t1","narratorId":"n2","lastMessageId":"m2"}]);
    assert!(
        matches!(frame(Protocol::Blocks,&cu,&grant()),Ok(Event::CatchUp{rows,..}) if rows.len()==2 && rows[1].stream=="n2")
    );
    assert!(matches!(
        frame(Protocol::Blocks, &cu, &[]),
        Err(WireError::Scope)
    ));
    cu["messages"][1]["parentMessageId"] = Value::Null;
    assert!(frame(Protocol::Blocks, &cu, &grant()).is_err());
    cu["orphanMessageIds"] = json!(["m2"]);
    assert!(
        matches!(frame(Protocol::Blocks,&cu,&grant()),Ok(Event::CatchUp{rows,..}) if rows[0].parent.is_none() && rows[1].parent.is_some())
    );
    cu["orphanMessageIds"] = json!(["m2", "m2"]);
    assert!(frame(Protocol::Blocks, &cu, &grant()).is_err());
    cu["orphanMessageIds"] = json!([]);
    cu["messages"] = json!([child, root]);
    assert!(frame(Protocol::Blocks, &cu, &grant()).is_err());
}

#[test]
fn same_id_b_replacements_use_all_listed_blocks_in_order_and_nothing_else() {
    let mut v = json!({"type":"message_upserted", "narratorId":"n1","cause":"message_updated",
        "messages":[env("m1","n1",1,json!(["b1","b2"]))],
        "blocks":[bblock("b2","m1",1,"output",json!([text_e()])), bblock("b1","m1",0,"output",json!([text_e()]))]});
    let Event::Upsert { rows, edited: true } =
        frame(Protocol::Blocks, &v, &[]).expect("ordered upsert")
    else {
        panic!("wrong family")
    };
    assert!(
        rows[0].blocks[0].id.as_deref() == Some("b1")
            && rows[0].blocks[1].id.as_deref() == Some("b2")
    );
    v["messages"][0]["blockIds"] = json!(["b2"]);
    assert!(frame(Protocol::Blocks, &v, &[]).is_err());
    v["blocks"] = json!([bblock("b2", "m1", 0, "output", json!([text_e()]))]);
    let Event::Upsert { rows, .. } = frame(Protocol::Blocks, &v, &[]).expect("block deletion")
    else {
        panic!("wrong family")
    };
    assert!(rows[0].blocks.len() == 1 && rows[0].blocks[0].id.as_deref() == Some("b2"));
    for (k, val) in [
        ("id", json!("b3")),
        ("messageId", json!("m2")),
        ("ordinal", json!(1)),
        ("narratorId", json!("n2")),
    ] {
        let mut f = v.clone();
        f["blocks"][0][k] = val;
        assert!(frame(Protocol::Blocks, &f, &[]).is_err());
    }
    v["oldMessageId"] = "m0".into();
    assert!(matches!(
        frame(Protocol::Blocks, &v, &[]),
        Ok(Event::NeedsRefresh)
    ));
}

#[test]
fn catchup_sync_and_denial_do_not_use_each_others_request_field() {
    let mut f = get_catchup(A);
    f.as_object_mut().unwrap().remove("subscriptionRequestId");
    assert!(matches!(
        frame(Protocol::Tree, &f, &[]),
        Ok(Event::NeedsRefresh)
    ));
    f["requestId"] = "r1".into();
    assert!(frame(Protocol::Tree, &f, &[]).is_err());
    let mut ack = json!({"type":"sync_ok","narratorId":"n1","version":1});
    assert!(matches!(
        frame(Protocol::Tree, &ack, &[]),
        Ok(Event::NeedsRefresh)
    ));
    ack["subscriptionRequestId"] = "r7".into();
    assert!(
        matches!(frame(Protocol::Tree,&ack,&[]),Ok(Event::SyncOk{request,version:1}) if request=="r7")
    );
    let mut d = json!({"type":"subscribe_denied","narratorId":"n1","requestId":"r8"});
    assert!(matches!(frame(Protocol::Tree,&d,&[]),Ok(Event::Denied{request:Some(r)}) if r=="r8"));
    d.as_object_mut().unwrap().remove("requestId");
    assert!(matches!(
        frame(Protocol::Blocks, &d, &[]),
        Ok(Event::Denied { request: None })
    ));
    d["narratorId"] = "n2".into();
    assert!(matches!(
        frame(Protocol::Blocks, &d, &[]),
        Err(WireError::Scope)
    ));
    d["narratorId"] = Value::Null;
    assert!(
        matches!(target(&raw(&d)), Ok(None))
            && matches!(frame(Protocol::Tree, &d, &[]), Ok(Event::AccessChanged))
    );
    let e = fixture(LIMIT)["events"][0]["frame"].clone();
    assert!(
        matches!(target(&raw(&e)), Ok(None))
            && matches!(
                frame(Protocol::Tree, &e, &[]),
                Ok(Event::Limit { max: 500 })
            )
    );
    let act = json!({"type":"activity_snapshot","narratorId":"n1","subscriptionRequestId":"r1","toolCalls":[]});
    assert!(
        matches!(
            frame(Protocol::Tree, &act, &[]),
            Err(WireError::Unsupported)
        ) && matches!(
            frame(Protocol::Blocks, &act, &[]),
            Ok(Event::Activity { .. })
        )
    );
    let changed = json!({"type":"project_access_changed","narratorId":"n2","projectId":"p1"});
    assert!(
        matches!(target(&raw(&changed)), Ok(None))
            && matches!(
                frame(Protocol::Blocks, &changed, &[]),
                Ok(Event::AccessChanged)
            )
    );
    assert!(matches!(
        frame(
            Protocol::Tree,
            &json!({"type":"messages_deleted","narratorId":"n1","deletedIds":["m1"]}),
            &[]
        ),
        Ok(Event::NeedsRefresh)
    ));
    assert!(matches!(
        frame(
            Protocol::Tree,
            &json!({"type":"future","narratorId":"n1"}),
            &[]
        ),
        Ok(Event::NeedsRefresh)
    ));
}

#[test]
fn snapshots_deltas_reopen_reset_and_discard_are_never_history() {
    let mut s = json!({"type":"streaming_snapshot","narratorId":"n1","protocol":2,"subscriptionRequestId":"r1",
        "streamingBlocks":[{"type":"text","id":"e","blockId":"b","text":VISIBLE},{"type":"reasoning","id":"f","blockId":"c","text":HIDDEN}],
        "toolChunks":[{"toolUseId":"t2","blockId":"bt","parentToolUseId":"t1","subagentNarratorId":"n2","input":HIDDEN,"streamingOutput":HIDDEN}]});
    assert!(matches!(
        frame(Protocol::Blocks, &s, &[]),
        Err(WireError::Scope)
    ));
    let Event::Snapshot { items, .. } =
        frame(Protocol::Blocks, &s, &grant()).expect("safe live snapshot")
    else {
        panic!("wrong frame")
    };
    assert!(
        items.len() == 3
            && matches!(&items[0].content,Atom::Text(t) if t==VISIBLE)
            && matches!(items[1].content, Atom::Unknown)
            && matches!(items[2].content, Atom::Tool)
            && items[2].stream == "n2"
            && items[2].block.as_deref() == Some("t2")
    );
    s["toolChunks"] = json!([]);
    s["streamingBlocks"] = json!([]);
    assert!(
        matches!(frame(Protocol::Blocks,&s,&[]),Ok(Event::Snapshot{items,..}) if items.is_empty())
    );
    let mut open = json!({"type":"block_opened","narratorId":"n1","elementId":"e","kind":"output","blockId":"b","messageId":null});
    for _ in 0..2 {
        assert!(
            matches!(frame(Protocol::Blocks,&open,&[]),Ok(Event::Open{stream,block}) if stream=="n1" && block=="b")
        );
    }
    open["subagentNarratorId"] = "n2".into();
    assert!(matches!(
        frame(Protocol::Blocks, &open, &grant()),
        Err(WireError::Scope)
    ));
    let mut d = json!({"type":"block_delta","narratorId":"n1","subagentNarratorId":"n2","subagentToolUseId":"t1","elementId":"e","blockId":"b","kind":"output","text":VISIBLE,"revision":2,"textOffset":3});
    assert!(
        matches!(frame(Protocol::Blocks,&d,&grant()),Ok(Event::Delta{stream,revision:Some(2),offset:Some(3),..}) if stream=="n2")
    );
    d["kind"] = "reasoning".into();
    d["text"] = HIDDEN.into();
    assert!(matches!(
        frame(Protocol::Blocks, &d, &grant()),
        Ok(Event::NeedsRefresh)
    ));
    let mut rz = json!({"type":"streaming_reset","narratorId":"n1","parentToolUseId":"t1"});
    assert!(
        matches!(frame(Protocol::Blocks,&rz,&grant()),Ok(Event::Reset{stream}) if stream=="n2")
    );
    rz["type"] = "tool_use_discarded".into();
    rz["toolUseIds"] = json!(["t2"]);
    assert!(
        matches!(frame(Protocol::Blocks,&rz,&grant()),Ok(Event::Discard{stream,tools}) if stream=="n2" && tools.len()==1)
    );
    let a = json!({"type":"stream_event","narratorId":"n1","event":{"type":"content_block_delta","subagentToolUseId":"t1","delta":{"type":"text_delta","id":"e","text":VISIBLE,"textOffset":0}}});
    assert!(
        matches!(frame(Protocol::Tree,&a,&grant()),Ok(Event::Delta{stream,offset:Some(0),..}) if stream=="n2")
    );
    assert!(matches!(
        live_text(&["https", "://test.invalid/", "?k=x"].concat()),
        Ok(Atom::Unknown)
    ));
}
