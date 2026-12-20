//! A clicked action ID is not a capability. No target is recovered from disk, no
//! notification payload is trusted. This path only views; decisions have a distinct gate.
use super::*;
use connector_net::{NotificationFilter, ResourceId};
const LIMIT: u16 = projection::PAGE as u16;

fn foreground(b: &Binding, p: &mut PolicyStore) -> Result<()> {
    b.live()?;
    let (fg, locked, online) = p.device_state();
    if !fg || locked || !online {
        return Err(NetError::PolicyDenied);
    }
    // This actor-checked observation prevents a stale feed from starting even the
    // first GET after its local selected binding/epoch changes.
    b.native(p, json!({"op":"work.inspect"}))?;
    Ok(())
}
fn match_row(
    b: &Binding,
    p: &mut PolicyStore,
    aid: &str,
    kind: &str,
    target: &str,
    business: &str,
) -> bool {
    let l = b.local();
    let denied = l.deny_all || l.denied.contains(target);
    drop(l);
    !denied
        && (ResourceId::parse(target).is_ok() || connector_net::AttentionId::parse(target).is_ok())
        && b.native(
            p,
            json!({"op":"inbox.match","actionId":aid,
        "kind":kind,"targetId":target,"businessId":business}),
        )
        .is_ok_and(|v| v["matched"] == true)
}
async fn read(b: &Binding, route: ReadRoute) -> Result<Value> {
    {
        let mut p = b.policy()?;
        foreground(b, &mut p)?;
    }
    let mut stop = b.stop.clone();
    let v = tokio::select! {biased; _=stop.wait_for(|v|*v)=>return Err(NetError::Cancelled),r=b.net.read_explicit(route)=>r?};
    let mut p = b.policy()?;
    foreground(b, &mut p)?;
    Ok(v)
}
pub(super) async fn open(b: &Binding, aid: &str) -> Result<Value> {
    if !opaque(aid) {
        return Err(NetError::InvalidInput);
    }
    let _flight = b.activation.try_acquire().map_err(|_| NetError::Busy)?;
    let challenge = {
        let mut p = b.policy()?;
        foreground(b, &mut p)?;
        {
            let l = b.local();
            if l.last_activation
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
            {
                return Err(NetError::Busy);
            }
        }
        let v = p
            .dispatch(&json!({"op":"inbox.view","actionId":aid}))
            .map_err(|_| NetError::PolicyDenied)?;
        if v["status"] != "revalidate"
            || v["serverId"] != b.server
            || v["authEpoch"] != b.epoch
            || v["actionId"] != aid
        {
            return Err(NetError::PolicyDenied);
        }
        b.local().last_activation = Some(Instant::now());
        v
    };
    let kind = challenge["kind"]
        .as_str()
        .filter(|s| matches!(*s, "waiting" | "chat" | "done"))
        .ok_or(NetError::PolicyDenied)?;
    let ticket = challenge["challengeId"]
        .as_str()
        .filter(|id| opaque(id))
        .ok_or(NetError::Protocol)?;
    let known = b.local().known.get(aid).cloned();
    let n = if kind == "done" {
        let known = known
            .filter(|k| k.detail == "done")
            .ok_or(NetError::PolicyDenied)?;
        {
            let mut p = b.policy()?;
            if !match_row(b, &mut p, aid, kind, &known.target, &known.business) {
                return Err(NetError::PolicyDenied);
            }
        }
        let doc = read(
            b,
            ReadRoute::Document {
                narrator: ResourceId::parse(&known.target)?,
                window: connector_net::Window::Tail,
                limit: 1,
            },
        )
        .await?;
        (doc.get("narratorId").is_none_or(|id| id == &known.target)
            && doc["messages"].as_array().is_some_and(|rows| {
                !rows.is_empty() && rows.iter().all(|m| m["narratorId"] == known.target)
            }))
        .then(|| projection::Notice::done(&known.target, &known.business))
    } else if let Some(attention) = known
        .as_ref()
        .filter(|_| kind == "waiting")
        .and_then(|k| k.notice.attention_id.as_deref())
    {
        let detail = read(
            b,
            ReadRoute::HumanAttentionDetail {
                attention: connector_net::AttentionId::parse(attention)?,
            },
        )
        .await?;
        if detail["tooLarge"] == true {
            return Err(NetError::PolicyDenied);
        }
        Some(projection::single_attention(&detail["item"])?)
    } else {
        let acts = projection::activity_page(
            &projection::pages(|r| read(b, r), Some(NotificationFilter::All)).await?,
            false,
        )?;
        if kind == "waiting" {
            let a = projection::attention(&projection::pages(|r| read(b, r), None).await?)?;
            let candidates = a.targeted(&acts, |target| b.owns(target));
            let mut p = b.policy()?;
            foreground(b, &mut p)?;
            candidates
                .into_iter()
                .find(|n| match_row(b, &mut p, aid, kind, &n.target, &n.business))
        } else {
            let picked = {
                let mut p = b.policy()?;
                foreground(b, &mut p)?;
                acts.room_candidates()
                    .find(|(r, m)| match_row(b, &mut p, aid, kind, r, m))
                    .map(|(r, m)| (r.to_owned(), m.to_owned()))
            };
            let (room, msg) = picked.ok_or(NetError::PolicyDenied)?;
            let v = read(
                b,
                ReadRoute::ChatMessages {
                    room: ResourceId::parse(&room)?,
                    before_seq: None,
                    limit: LIMIT,
                },
            )
            .await?;
            projection::chat_page(&v, &room, None, &b.subject)?
                .targeted(&room, &acts)
                .into_iter()
                .find(|n| n.business == msg)
        }
    }
    .ok_or(NetError::PolicyDenied)?;
    let mut p = b.policy()?;
    foreground(b, &mut p)?;
    if !match_row(b, &mut p, aid, kind, &n.target, &n.business) {
        return Err(NetError::PolicyDenied);
    }
    let v = b.native(&mut p,json!({"op":"inbox.revalidate","actionId":aid,"challengeId":ticket,"kind":kind,"businessId":n.business,
    "targetId":n.target,"detail":n.detail,"belongsToMe":true,"accessible":true,"pending":true,"canAct":false,"verb":"view","watermark":n.seq}))?;
    if v["status"] != "open"
        || v["targetId"] != n.target
        || v["serverId"] != b.server
        || v["authEpoch"] != b.epoch
        || b.live().is_err()
    {
        return Err(NetError::PolicyDenied);
    }
    {
        let mut l = b.local();
        if l.known.len() < MAX_TRACKED {
            l.known.insert(
                aid.to_owned(),
                Known::new(if kind == "chat" { "chat" } else { "status" }, &n),
            );
        }
    }
    if let Some(outline) = &n.outline {
        return Ok(
            json!({"status":"open","targetKind":"outline","targetId":outline.block,"spaceId":outline.space,"pendingId":outline.pending}),
        );
    }
    if n.detail == "outline" {
        return Err(NetError::PolicyDenied);
    }
    Ok(
        json!({"status":"open","targetKind":if kind=="chat"{"room"}else{"narrator"},"targetId":n.target}),
    )
}
