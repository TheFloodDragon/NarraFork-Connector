//! A native gesture can spend only the exact one-shot permission it was offered.
//! No ID supplied by the OS is ever used as a remote route parameter.
use super::*;
use connector_net::{AttentionId, NotificationFilter};

struct Tap<'a> {
    b: &'a Binding,
    aid: &'a str,
    notice: projection::Notice,
    issued: Instant,
    revision: u64,
}
impl Drop for Tap<'_> {
    fn drop(&mut self) {
        // A one-shot was spent, even on cancellation/uncertain delivery. Leave
        // the keyed row in the local inbox for manual inspection when possible.
        self.b.retire(&[self.aid.to_owned()]);
        signal(&self.b.hints, "human_attention_changed");
    }
}
impl<'a> Tap<'a> {
    fn take(b: &'a Binding, aid: &'a str) -> Result<Self> {
        if !opaque(aid) || !b.net.secure() {
            return Err(NetError::PolicyDenied);
        }
        let mut l = b.local();
        let k = l
            .known
            .get_mut(aid)
            .filter(|n| n.domain == "status" && n.detail == "permission" && n.offer.is_some())
            .ok_or(NetError::PolicyDenied)?;
        // Consume before any await; two competing verbs cannot both own this tap.
        let (issued, revision) = k.issued.take().ok_or(NetError::PolicyDenied)?;
        Ok(Self {
            b,
            aid,
            issued,
            revision,
            notice: projection::Notice {
                kind: "waiting",
                detail: "permission",
                source: "attention",
                business: k.business.clone(),
                target: k.target.clone(),
                seq: None,
                offer: k.offer.clone(),
            },
        })
    }
    fn check(&self, p: &mut PolicyStore, receipt: Option<&str>) -> Result<()> {
        let b = self.b;
        b.live()?;
        let n = &self.notice;
        {
            let l = b.local();
            if self.issued.elapsed() >= DECISION_TTL
                || l.deny_all
                || l.denied.contains(&n.target)
                || !l.known.get(self.aid).is_some_and(|k| {
                    k.offer == n.offer && k.business == n.business && k.target == n.target
                })
            {
                return Err(NetError::PolicyDenied);
            }
        }
        let v = b.native(
            p,
            json!({"op":"inbox.decisionState","actionId":self.aid,
            "targetId":n.target,"businessId":n.business,"receiptId":receipt}),
        )?;
        if v["allowed"] != true || v["revision"] != self.revision {
            return Err(NetError::PolicyDenied);
        }
        Ok(())
    }
    async fn read(&self, route: ReadRoute) -> Result<Value> {
        {
            let mut p = self.b.policy()?;
            self.check(&mut p, None)?;
        }
        let mut stop = self.b.stop.clone();
        let read = if route.foreground_only() {
            self.b.net.detail(route)
        } else {
            self.b.net.read(route)
        };
        tokio::select! { biased; _=stop.wait_for(|v|*v)=>Err(NetError::Cancelled), result=read=>result }
    }
    fn claim(&self, verb: PermissionDecision) -> Result<String> {
        let b = self.b;
        let aid = self.aid;
        let n = &self.notice;
        let mut p = b.policy()?;
        self.check(&mut p, None)?;
        let ticket = p
            .dispatch(&json!({"op":"inbox.view","actionId":aid}))
            .map_err(|_| NetError::PolicyDenied)?;
        if ticket["status"] != "revalidate"
            || ticket["serverId"] != b.server
            || ticket["authEpoch"] != b.epoch
            || ticket["kind"] != "waiting"
            || ticket["actionId"] != aid
        {
            return Err(NetError::PolicyDenied);
        }
        let confirmation = b.native(
            &mut p,
            json!({"op":"inbox.revalidate","actionId":aid,
            "challengeId":ticket["challengeId"],"kind":"waiting","detail":"permission",
            "businessId":n.business,"targetId":n.target,"belongsToMe":true,"accessible":true,
            "pending":true,"canAct":true,"verb":verb.verb()}),
        )?;
        if confirmation["status"] != "confirm"
            || confirmation["verb"] != verb.verb()
            || confirmation["businessId"] != n.business
            || confirmation["targetId"] != n.target
        {
            return Err(NetError::PolicyDenied);
        }
        // The host's explicit button gesture is the confirmation. The policy layer
        // commits the durable 'uncertain' fence *before* any write can be sent.
        let send = b.native(&mut p, json!({"op":"inbox.confirm","confirmationId":confirmation["confirmationId"],
            "confirmed":true,"businessId":n.business,"targetId":n.target,"accessible":true,"canAct":true,"pending":true}))?;
        if send["status"] != "sendOnce"
            || send["serverId"] != b.server
            || send["authEpoch"] != b.epoch
            || send["verb"] != verb.verb()
            || send["businessId"] != n.business
            || send["targetId"] != n.target
        {
            return Err(NetError::PolicyDenied);
        }
        send["receiptId"]
            .as_str()
            .filter(|s| opaque(s))
            .map(str::to_owned)
            .ok_or(NetError::Protocol)
    }
    async fn send(&self, verb: PermissionDecision) -> Result<Value> {
        let b = self.b;
        let n = &self.notice;
        let request = ResourceId::parse(&n.business)?;
        let attention = AttentionId::parse(&format!("permission:{}", request.as_str()))?;
        // canAct is not recipient evidence: an exact, active, user-addressed
        // activity and a fresh single-item decision-owner read are both required.
        let recipients = projection::activities(
            &projection::pages(|r| self.read(r), Some(NotificationFilter::Unread)).await?,
        )?;
        if !recipients.permits(&n.target, &n.business) {
            return Err(NetError::PolicyDenied);
        }
        let detail = self
            .read(ReadRoute::HumanAttentionDetail { attention })
            .await?;
        if !projection::exact_permission(&detail, n) {
            return Err(NetError::PolicyDenied);
        }
        drop(detail);
        let receipt = self.claim(verb)?;
        let allowed = || {
            b.policy()
                .is_ok_and(|mut p| self.check(&mut p, Some(&receipt)).is_ok())
        };
        let mut stop = b.stop.clone();
        let result = tokio::select! { biased;
            _=stop.wait_for(|v|*v)=>Err(NetError::Cancelled),
            result=b.net.decide(&request, verb, &allowed)=>result,
        };
        let outcome = match result {
            Ok(()) => "success",
            Err(NetError::Forbidden) => "denied",
            Err(NetError::NotFound) => "gone",
            Err(NetError::Conflict) => "handled",
            Err(e) if auth_lost(e) => return Err(e),
            _ => "unknown",
        };
        let mut p = b.policy()?;
        self.check(&mut p, Some(&receipt))?;
        let ack = b.native(
            &mut p,
            json!({"op":"inbox.receipt","receiptId":receipt,"outcome":outcome}),
        )?;
        if ack["status"] != outcome || ack["retry"] != false {
            return Err(NetError::PolicyDenied);
        }
        match outcome {
            "success" => Ok(json!({"status":"success","retry":false})),
            "unknown" => Ok(json!({"status":"unknown","fallback":"inbox","retry":false})),
            _ => Err(NetError::PolicyDenied),
        }
    }
}
impl Feed {
    pub(crate) async fn decide(&self, aid: &str, verb: PermissionDecision) -> Value {
        let b = &self.binding;
        let result = async {
            let _flight = b.activation.try_acquire().map_err(|_| NetError::Busy)?;
            let tap = Tap::take(b, aid)?;
            tap.send(verb).await
        }
        .await;
        result.unwrap_or_else(|e| {
            if auth_lost(e) {
                b.freeze();
            }
            json!({"status":"unavailable","fallback":"inbox","retry":false})
        })
    }
}
