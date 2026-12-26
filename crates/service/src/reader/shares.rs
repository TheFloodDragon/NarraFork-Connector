//! Online-only share activation. A UI handle is not an ACL proof and cannot supply a URL.
use super::*;
use connector_sync::online::ShareId;

impl Reader {
    pub async fn take_share(
        self: &Arc<Self>,
        net: &Server,
        identity: &Identity,
        narrator: &str,
        handle: u64,
    ) -> Result<ShareId> {
        let target = ResourceId::parse(narrator).map_err(|_| "invalidReaderShare")?;
        let (pane, share) = {
            let mut s = self.inner();
            if s.phase != Phase::Active || s.session.identity() != identity || !s.visible(narrator)
            {
                return Err("readerShareScopeExpired".into());
            }
            s.check_net(net)?;
            let demand = s.panes.get(narrator).ok_or("readerShareScopeExpired")?;
            if demand.denied || demand.unavailable || s.unsupported {
                return Err("readerShareAccessLost".into());
            }
            let pane = demand.pane.clone();
            s.issue(Instant::now())?;
            // Consume before the await: repeated taps cannot replay an authorization attempt.
            let share = s
                .shares
                .take(identity, narrator, handle, Instant::now())
                .map_err(|e| match e {
                    SyncError::Expired => "readerShareExpired",
                    _ => "readerShareUnavailable",
                })?;
            (pane, share)
        };
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| "readerShareUnavailable")?;
        {
            let s = self.inner();
            if s.phase != Phase::Active
                || !s.holds(&pane)
                || !s.visible(narrator)
                || s.session.identity() != identity
            {
                return Err("readerShareScopeExpired".into());
            }
            s.check_net(net)?;
        }
        // Deliberately bypass read_scoped's cache/coalescing. This request rechecks exactly
        // the original narrator ACL now, never another stream or the public share itself.
        let response = net
            .read_foreground(ReadRoute::Document {
                narrator: target,
                window: Window::Tail,
                limit: 40,
            })
            .await;
        let response = match response {
            Ok(reply) => reply,
            Err(error) => {
                let mut loss = None;
                {
                    let mut s = self.inner();
                    if s.phase != Phase::Active
                        || !s.holds(&pane)
                        || !s
                            .bound
                            .as_ref()
                            .is_some_and(|bound| bound.same_connection(net))
                    {
                        return Err("readerShareScopeExpired".into());
                    }
                    match error {
                        NetError::Forbidden | NetError::NotFound => {
                            s.deny(narrator);
                            loss = Some((s.access_lost.clone(), Some(narrator.to_owned())));
                        }
                        NetError::Unauthorized(_)
                        | NetError::NotVerified
                        | NetError::AccountMismatch
                        | NetError::RequiresProbe
                        | NetError::Tls
                        | NetError::Redirect => {
                            s.freeze();
                            loss = Some((s.access_lost.clone(), None));
                        }
                        _ => {}
                    }
                }
                if let Some((Some(callback), denied)) = loss {
                    callback(denied.as_deref());
                }
                self.changed.send_replace(());
                return Err(match error {
                    NetError::Forbidden | NetError::NotFound => "readerShareAccessLost",
                    NetError::Unauthorized(_)
                    | NetError::NotVerified
                    | NetError::AccountMismatch
                    | NetError::RequiresProbe => "readerShareAuthenticationRequired",
                    NetError::RateLimited { .. } => "readerShareRateLimited",
                    NetError::Busy => "readerShareBusy",
                    NetError::Cancelled => "readerShareScopeExpired",
                    _ => "readerShareUnavailable",
                }
                .into());
            }
        };
        // A 200 alone is insufficient: validate the complete family-specific envelope
        // with the normal reader, in an ephemeral OnlineOnly session and with no Store.
        let mut check = Session::memory(identity.clone());
        let check_pane = check
            .open(narrator, AccessClass::OnlineOnly, now())
            .map_err(sync_error)?;
        let ticket = check
            .begin_read(&check_pane, PageKey::Tail, now())
            .map_err(sync_error)?;
        check
            .finish_read(
                &ticket,
                HttpWindow {
                    status: 200,
                    content_type: response.content_type(),
                    cache_control: response.cache_control(),
                    body: response.body(),
                    retry_after_secs: None,
                },
                now(),
            )
            .map_err(|_| "readerShareProtocol")?;
        let s = self.inner();
        if s.phase != Phase::Active
            || !s.holds(&pane)
            || !s.visible(narrator)
            || s.session.identity() != identity
            || s.panes
                .get(narrator)
                .is_none_or(|d| d.denied || d.unavailable)
        {
            return Err("readerShareScopeExpired".into());
        }
        s.check_net(net)?;
        Ok(share)
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::super::tests::{doc, fixture};
    use super::*;
    use connector_net::fixtures::SyntheticReply;

    const TAIL: &str = "/api/narrators/n1/pretext-document?limit=40";
    fn response(status: u16, body: Value) -> SyntheticReply {
        SyntheticReply::json("GET", TAIL, status, &body.to_string()).unwrap()
    }
    fn share_doc() -> Value {
        let mut value = doc("n1", "share-row", 4, false);
        value["messages"][0]["role"] = json!("assistant");
        value["messages"][0]["contentJson"] = json!([
            {"type":"text","text":"[save](https://connector-fixture.invalid/api/shares/fixture-share)"},
            {"type":"tool_result","tool_use_id":"fixture-tool","content":"https://connector-fixture.invalid/api/shares/fixture-tool-share"},
        ]);
        value
    }
    fn identity() -> Identity {
        Identity::new("local-fixture", "subject-one", 7).unwrap()
    }
    #[tokio::test]
    async fn only_handles_project_and_each_click_rechecks_the_original_narrator() {
        let (_net, server, reader) = fixture(vec![
            response(200, share_doc()),
            response(200, doc("n1", "latest", 5, false)),
        ])
        .await;
        let view = reader.read(&server, "n1", None).await.unwrap();
        let handle = view["onlineShares"][0]["handle"].as_u64().unwrap();
        let encoded = view.to_string();
        assert!(!encoded.contains("api/shares/"));
        assert!(!encoded.contains("fixture-share"));
        assert!(view["rows"][0]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| matches!(b["kind"].as_str(), Some("unknown" | "tool"))));
        assert!(reader
            .take_share(&server, &identity(), "wrong", handle)
            .await
            .is_err());
        let share = reader
            .take_share(&server, &identity(), "n1", handle)
            .await
            .unwrap();
        assert_eq!(share.as_str(), "fixture-share");
        assert!(reader
            .take_share(&server, &identity(), "n1", handle)
            .await
            .is_err());
        assert!(reader.snapshot("n1", None).unwrap()["onlineShares"]
            .as_array()
            .is_none_or(Vec::is_empty));
    }
    #[tokio::test]
    async fn revoke_or_hide_invalidates_handles_instead_of_reusing_a_public_share() {
        let (_net, server, reader) =
            fixture(vec![response(200, share_doc()), response(403, json!({}))]).await;
        let view = reader.read(&server, "n1", None).await.unwrap();
        let handle = view["onlineShares"][0]["handle"].as_u64().unwrap();
        assert_eq!(
            reader
                .take_share(&server, &identity(), "n1", handle)
                .await
                .unwrap_err(),
            "readerShareAccessLost"
        );
        assert_eq!(reader.snapshot("n1", None).unwrap()["status"], "lostAccess");
        let (_net, server, reader) = fixture(vec![response(200, share_doc())]).await;
        let view = reader.read(&server, "n1", None).await.unwrap();
        let handle = view["onlineShares"][0]["handle"].as_u64().unwrap();
        reader.hide_views();
        assert!(reader
            .take_share(&server, &identity(), "n1", handle)
            .await
            .is_err());
    }
    #[tokio::test]
    async fn foreign_epoch_pause_and_invalid_fresh_envelope_never_yield_a_target() {
        let (_net, server, reader) = fixture(vec![
            response(200, share_doc()),
            response(200, doc("different", "row", 5, false)),
        ])
        .await;
        let view = reader.read(&server, "n1", None).await.unwrap();
        let handle = view["onlineShares"][0]["handle"].as_u64().unwrap();
        assert!(reader
            .take_share(
                &server,
                &Identity::new("local-fixture", "subject-one", 8).unwrap(),
                "n1",
                handle
            )
            .await
            .is_err());
        assert_eq!(
            reader
                .take_share(&server, &identity(), "n1", handle)
                .await
                .unwrap_err(),
            "readerShareProtocol"
        );
        let (_net, server, reader) = fixture(vec![response(200, share_doc())]).await;
        let view = reader.read(&server, "n1", None).await.unwrap();
        let handle = view["onlineShares"][0]["handle"].as_u64().unwrap();
        reader.pause();
        assert!(reader
            .take_share(&server, &identity(), "n1", handle)
            .await
            .is_err());
    }
}
