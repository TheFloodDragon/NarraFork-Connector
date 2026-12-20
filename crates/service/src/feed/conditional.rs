//! Native one-shot decisions. Only a handle minted for a presented notification is accepted.
//! Nothing is reconstructed after restart; the durable inbox claim prohibits ambiguous replay.
use super::*;
use connector_net::AttentionId;
use std::future::Future;

const DISPLAY_TTL: Duration = Duration::from_secs(300);
const CLICK_TTL: Duration = Duration::from_secs(12);

pub(super) struct Grant {
    pub notice_id: String,
    pub quick: projection::Quick,
    pub policy_revision: u64,
    issued: Instant,
}
impl Grant {
    pub fn expired(&self) -> bool {
        self.issued.elapsed() > DISPLAY_TTL
    }
}
fn random() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| NetError::PolicyDenied)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn policy_request(op: &str, aid: &str, notice: &projection::Notice, verb: &str) -> Value {
    json!({"op":op,"actionId":aid,"businessId":notice.business,"targetId":notice.target,"verb":verb})
}
pub(super) fn offer(
    b: &Binding,
    p: &mut PolicyStore,
    aid: &str,
    notice: &projection::Notice,
) -> Option<QuickAction> {
    if !b.net.supports_decisions() {
        return None;
    }
    let q = notice.quick.as_ref()?;
    let permit = b
        .native(
            p,
            policy_request("inbox.quickEligible", aid, notice, q.verb),
        )
        .ok()?;
    if permit["allowed"] != true {
        return None;
    }
    let revision = permit["revision"].as_u64()?;
    let token = random().ok()?;
    let mut local = b.local();
    local.actions.retain(|_, g| !g.expired());
    if local.actions.len() >= MAX_TRACKED {
        return None;
    }
    local.actions.insert(
        token.clone(),
        Grant {
            notice_id: aid.to_owned(),
            quick: q.clone(),
            policy_revision: revision,
            issued: Instant::now(),
        },
    );
    Some(QuickAction {
        action_id: token,
        verb: q.verb,
        summary: q.summary.clone(),
    })
}
fn guard(b: &Binding, grant: &Grant, started: Instant) -> Result<projection::Notice> {
    b.live()?;
    if grant.expired() || started.elapsed() > CLICK_TTL {
        return Err(NetError::PolicyDenied);
    }
    let mut policy = b.policy()?;
    let (_, locked, online) = policy.device_state();
    if locked || !online {
        return Err(NetError::PolicyDenied);
    }
    let notice = {
        let local = b.local();
        if local.deny_all || !local.presented.contains(&grant.notice_id) {
            return Err(NetError::PolicyDenied);
        }
        let n = &local
            .known
            .get(&grant.notice_id)
            .ok_or(NetError::PolicyDenied)?
            .notice;
        if n.quick.as_ref() != Some(&grant.quick) || local.denied.contains(&n.target) {
            return Err(NetError::Conflict);
        }
        n.clone()
    };
    let p = b.native(
        &mut policy,
        policy_request(
            "inbox.quickEligible",
            &grant.notice_id,
            &notice,
            grant.quick.verb,
        ),
    )?;
    if p["allowed"] != true || p["revision"].as_u64() != Some(grant.policy_revision) {
        return Err(NetError::PolicyDenied);
    }
    Ok(notice)
}
async fn bounded<T>(
    b: &Binding,
    started: Instant,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    let left = CLICK_TTL
        .checked_sub(started.elapsed())
        .ok_or(NetError::Timeout)?;
    let mut stop = b.stop.clone();
    tokio::select! {
        biased;
        _ = stop.wait_for(|v| *v) => Err(NetError::Cancelled),
        r = tokio::time::timeout(left, future) => r.map_err(|_| NetError::Timeout)?,
    }
}
fn before_error(error: NetError) -> &'static str {
    match error {
        NetError::Conflict => "changed",
        NetError::Forbidden
        | NetError::PolicyDenied
        | NetError::Unauthorized(_)
        | NetError::AccountMismatch => "denied",
        NetError::NotFound => "gone",
        _ => "unavailable",
    }
}
fn finish(b: &Binding, aid: &str) {
    // The platform may replace this card with a fixed result. Invalidate every sibling button.
    let mut local = b.local();
    local.actions.retain(|_, grant| grant.notice_id != aid);
    local.presented.remove(aid);
}
pub(super) async fn execute(b: &Arc<Binding>, action: &str) -> Value {
    if !opaque(action) {
        return json!({"status":"unavailable"});
    }
    let Ok(_flight) = b.activation.try_acquire() else {
        return json!({"status":"unavailable"});
    };
    let Some(grant) = b.local().actions.remove(action) else {
        return json!({"status":"unavailable"});
    };
    let started = Instant::now();
    let prepare = async {
        let shown = guard(b, &grant, started)?;
        bounded(b, started, b.net.verify_decision(&b.subject)).await?;
        guard(b, &grant, started)?;
        let detail = bounded(
            b,
            started,
            b.net.read_explicit(ReadRoute::HumanAttentionDetail {
                attention: AttentionId::parse(&grant.quick.attention_id)?,
            }),
        )
        .await?;
        if detail["tooLarge"] == true {
            return Err(NetError::PolicyDenied);
        }
        let item = &detail["item"];
        let current = projection::single_attention(item)?;
        if current.attention_id != shown.attention_id
            || current.business != shown.business
            || current.target != shown.target
            || current.outline != shown.outline
            || current.detail != shown.detail
            || current.quick.as_ref() != Some(&grant.quick)
        {
            return Err(NetError::Conflict);
        }
        guard(b, &grant, started)?;
        let mut p = b.policy()?;
        let mut request = policy_request(
            "inbox.quickClaim",
            &grant.notice_id,
            &shown,
            grant.quick.verb,
        );
        request["expectedRevision"] = json!(grant.policy_revision);
        let receipt = b.native(&mut p, request)?;
        if receipt["status"] != "sendOnce" {
            return Err(NetError::PolicyDenied);
        }
        Ok(receipt["receiptId"]
            .as_str()
            .filter(|s| opaque(s))
            .ok_or(NetError::Protocol)?
            .to_owned())
    }
    .await;
    let receipt = match prepare {
        Ok(receipt) => receipt,
        Err(error) => {
            finish(b, &grant.notice_id);
            if auth_lost(error) {
                b.freeze();
            }
            return json!({"status":before_error(error)});
        }
    };
    // The durable prohibition was written before starting this sole POST. No retry on any error.
    let binding = b.clone();
    let claimed = receipt.clone();
    let notice_id = grant.notice_id.clone();
    let expected_quick = grant.quick.clone();
    let revision = grant.policy_revision;
    let admission: Admission = Arc::new(move || {
        if started.elapsed() >= CLICK_TTL || binding.live().is_err() {
            return false;
        }
        let Ok(mut p) = binding.policy() else {
            return false;
        };
        if !p.quick_is_current(
            &binding.server,
            &binding.subject,
            binding.epoch,
            &claimed,
            revision,
        ) {
            return false;
        }
        let local = binding.local();
        !local.deny_all
            && local.presented.contains(&notice_id)
            && local.known.get(&notice_id).is_some_and(|k| {
                k.notice.quick.as_ref() == Some(&expected_quick)
                    && !local.denied.contains(&k.target)
            })
    });
    let response = bounded(
        b,
        started,
        b.net.conditional_send(&grant.quick, &receipt, admission),
    )
    .await;
    let status = match &response {
        Ok(v)
            if v["ok"] == true
                && v["attentionId"] == grant.quick.attention_id
                && v["verb"] == grant.quick.verb
                && v["revision"] == grant.quick.revision
                && v["operationId"] == receipt =>
        {
            "success"
        }
        Err(NetError::Conflict) => "changed",
        Err(NetError::Forbidden | NetError::Unauthorized(_)) => "denied",
        Err(NetError::NotFound) => "gone",
        _ => "unknown",
    };
    if let Ok(mut p) = b.policy() {
        let _ = b.native(
            &mut p,
            json!({"op":"inbox.receipt","receiptId":receipt,"outcome":status}),
        );
    }
    finish(b, &grant.notice_id);
    b.hints.fetch_or(STATUS, Ordering::AcqRel);
    if response.is_err_and(auth_lost) {
        b.freeze();
    }
    json!({"status":status})
}
