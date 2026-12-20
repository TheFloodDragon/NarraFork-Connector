use super::*;

fn plan(verb: &str) -> Value {
    let mut row = attention("session", "tool", "request", true);
    row["kind"] = json!("plan_approval");
    row["toolName"] = json!("ExitPlanMode");
    row["quickDecision"] =
        json!({"verb":verb,"revision":"a".repeat(64),"summary":"Plan v1 · #0123456789ab"});
    row
}
fn outline() -> Value {
    json!({"id":"outline:p:proposal","source":"outline","kind":"outline_decision","requestId":"p:proposal",
        "narratorId":"","toolCallId":"","toolName":"OutlineEdit","canAct":true,
        "outline":{"what":"pending","spaceId":"space","pageId":"page","blockId":"root","pendingId":"proposal","sessionHidden":true},
        "quickDecision":{"verb":"confirmOutline","revision":"b".repeat(64),"summary":"Outline · 2 changes · #0123456789ab"}})
}
async fn offered(row: Value) -> (Env, String, String) {
    let e = Env::new(true);
    foreground(&e);
    e.set(json!({"quickPlan":true,"quickOutline":true,"chat":false}));
    let mut schedule = Default::default();
    e.tick(&mut schedule, 0).await;
    *e.net.atts.lock().unwrap() = page(vec![row]);
    *e.net.activity.lock().unwrap() = page(vec![addressed("session", "tool")]);
    e.f.hint("human_attention_changed");
    e.tick(&mut schedule, 16).await;
    let mut notices = e.f.system_notifications();
    assert_eq!(notices.len(), 1);
    let notice = notices.remove(0);
    let quick = notice.quick.unwrap();
    assert!(opaque(&quick.action_id));
    assert_ne!(quick.action_id, notice.action_id);
    let projection = serde_json::to_value(&quick).unwrap();
    assert_eq!(projection.as_object().unwrap().len(), 3);
    assert!(projection.get("revision").is_none() && projection.get("attentionId").is_none());
    (e, notice.action_id, quick.action_id)
}
#[tokio::test]
async fn three_decisions_use_only_their_own_button_and_revalidate_before_one_write() {
    for (row, expected) in [
        (plan("approvePlan"), "plan"),
        (plan("executeDraft"), "plan"),
        (outline(), "outline"),
    ] {
        let (e, view, button) = offered(row).await;
        assert_eq!(e.inbox()[0]["detail"], expected);
        assert_eq!(e.f.conditional_decide(&view).await["status"], "unavailable");
        assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
        assert_eq!(e.f.conditional_decide(&button).await["status"], "success");
        assert_eq!(e.net.verifies.load(Ordering::SeqCst), 1);
        assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 1);
        assert_eq!(e.inbox()[0]["writeState"], "success");
        assert_eq!(e.inbox()[0]["resolved"], true);
        assert_eq!(
            e.f.conditional_decide(&button).await["status"],
            "unavailable"
        );
        assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 1);
    }
}
#[tokio::test]
async fn changed_details_or_removed_items_never_submit() {
    for (patch, expected) in [
        (json!({"revision":"c".repeat(64)}), "changed"),
        (json!({"summary":"Different summary"}), "changed"),
        (json!({"verb":"executeDraft"}), "changed"),
    ] {
        let (e, _, button) = offered(plan("approvePlan")).await;
        for (key, value) in patch.as_object().unwrap() {
            e.net.atts.lock().unwrap()["items"][0]["quickDecision"][key] = value.clone();
        }
        assert_eq!(e.f.conditional_decide(&button).await["status"], expected);
        assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
    }
    let (e, _, button) = offered(outline()).await;
    *e.net.atts.lock().unwrap() = page(vec![]);
    assert_eq!(e.f.conditional_decide(&button).await["status"], "gone");
    assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn closing_preferences_revokes_display_without_deleting_the_inbox() {
    let (e, view, button) = offered(plan("approvePlan")).await;
    e.set(json!({"notifyPlan":false}));
    assert!(e.f.system_notifications().is_empty());
    assert_eq!(e.f.withdrawn_actions(), vec![view]);
    assert_eq!(e.inbox().len(), 1);
    assert_eq!(
        e.f.conditional_decide(&button).await["status"],
        "unavailable"
    );
    assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
    e.set(json!({"notifyPlan":true}));
    assert!(e.f.system_notifications().is_empty());
}
#[tokio::test]
async fn lock_offline_changed_epoch_and_stale_policy_cannot_decide() {
    for update in [json!({"locked":true}), json!({"online":false})] {
        let (e, _, button) = offered(outline()).await;
        let mut update = update;
        update["op"] = json!("device.update");
        e.policy().dispatch_native(&update).unwrap();
        assert_ne!(e.f.conditional_decide(&button).await["status"], "success");
        assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
    }
    let (e, _, button) = offered(outline()).await;
    e.policy()
        .dispatch_native(
            &json!({"op":"device.scope","serverId":"server","selected":true,
        "userId":"alice","authEpoch":2,"visiblePanes":0,"verified":true}),
        )
        .unwrap();
    assert_ne!(e.f.conditional_decide(&button).await["status"], "success");
    assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
    let (e, _, button) = offered(plan("approvePlan")).await;
    e.set(json!({"quickPlan":false}));
    e.set(json!({"quickPlan":true}));
    assert_eq!(e.f.conditional_decide(&button).await["status"], "denied");
    assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn lost_response_and_bad_receipt_are_durable_uncertainty_not_retryable_success() {
    for bad in [false, true] {
        let (e, _, button) = offered(plan("approvePlan")).await;
        if bad {
            e.net.bad_receipt.store(true, Ordering::SeqCst);
        } else {
            *e.net.write_error.lock().unwrap() = Some(NetError::Timeout);
        }
        assert_eq!(e.f.conditional_decide(&button).await["status"], "unknown");
        assert_eq!(e.inbox()[0]["writeState"], "uncertain");
        assert_eq!(e.inbox()[0]["resolved"], false);
        assert_eq!(
            e.f.conditional_decide(&button).await["status"],
            "unavailable"
        );
        assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 1);
    }
}
#[tokio::test]
async fn server_conflict_keeps_the_inbox_for_review_and_never_retries() {
    let (e, _, button) = offered(outline()).await;
    *e.net.write_error.lock().unwrap() = Some(NetError::Conflict);
    assert_eq!(e.f.conditional_decide(&button).await["status"], "changed");
    assert_eq!(e.inbox()[0]["writeState"], "changed");
    assert_eq!(e.inbox()[0]["resolved"], false);
    assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn policy_change_during_revalidation_prevents_the_post() {
    let (e, _, button) = offered(plan("approvePlan")).await;
    e.net.stall.store(true, Ordering::SeqCst);
    let b = e.f.binding.clone();
    let task = tokio::spawn(async move { conditional::execute(&b, &button).await });
    e.net.started.notified().await;
    e.set(json!({"quickPlan":false}));
    e.stop.send_replace(true);
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(result["status"], "success");
    assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn outline_view_is_a_block_and_never_a_permission_or_narrator() {
    let (e, view, _) = offered(outline()).await;
    let value = e.f.activate(&view).await;
    assert_eq!(
        value,
        json!({"status":"open","targetKind":"outline","targetId":"root","spaceId":"space","pendingId":"proposal"})
    );
    assert_eq!(e.net.conditional_writes.load(Ordering::SeqCst), 0);
}
#[test]
fn malformed_or_inappropriate_quick_metadata_never_grants_a_button() {
    let cases = [
        json!({"kind":"permission"}),
        json!({"toolName":"Bash"}),
        json!({"canAct":false}),
        json!({"quickDecision":{"verb":"approvePlan","revision":"a".repeat(64),"summary":"\u{202e}bad"}}),
        json!({"quickDecision":{"verb":"confirmOutline","revision":"a".repeat(64),"summary":"wrong kind"}}),
        json!({"quickDecision":{"verb":"approvePlan","revision":"A".repeat(64),"summary":"bad hash"}}),
    ];
    for patch in cases {
        let mut row = plan("approvePlan");
        for (key, value) in patch.as_object().unwrap() {
            row[key] = value.clone();
        }
        assert!(projection::quick(&row).is_none());
    }
    let mut row = outline();
    row["outline"]["pendingId"] = json!("another");
    assert!(projection::single_attention(&row).is_err());
}
