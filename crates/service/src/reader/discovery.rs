//! A bounded pass over the selected account: IDs only, in memory, never an ACL grant.
use super::*;
use connector_net::{Cursor, NarratorStatus};
use connector_sync::scheduler::{ActivityState, Discovery};
use std::sync::Weak;

const PAGES_PER_STATE: usize = 2;

pub(super) fn start(weak: Weak<Reader>, net: Server, run: Arc<SocketRun>) {
    let Some(r) = weak.upgrade() else { return };
    {
        let s = r.inner();
        if !s.discovery || !s.run_current(&run) {
            return;
        }
    }
    drop(r);
    tokio::spawn(async move {
        let mut stop = run.stop.subscribe();
        let outcome =
            tokio::select! {biased;_=stop.wait_for(|v|*v)=>return,r=pass(&weak,&net,&run)=>r};
        let Some(reader) = weak.upgrade() else { return };
        let notice = {
            let mut s = reader.inner();
            if !s.discovery || !s.run_current(&run) {
                return;
            }
            match outcome {
                Ok(d) if s.check_net(&net).is_ok() => {
                    s.coverage = Some((d.remaining(), d.truncated()));
                    s.scheduler.replace_discovery(d);
                    None
                }
                Err(NetError::PostgresUnsupported) => {
                    s.domain_unavailable();
                    None
                }
                Err(
                    NetError::Unauthorized(_) | NetError::NotVerified | NetError::AccountMismatch,
                ) => {
                    s.freeze();
                    s.access_lost.clone()
                }
                // A collection denial is not permission to guess at IDs or remove unrelated
                // already-authorized panes. Keep the discovery coverage explicitly unknown.
                _ => None,
            }
        };
        if let Some(f) = notice {
            f(None);
        }
        reader.changed.send_replace(());
    });
}

async fn pass(
    weak: &Weak<Reader>,
    net: &Server,
    run: &Arc<SocketRun>,
) -> std::result::Result<Discovery, NetError> {
    let mut pass = Discovery::new(PAGES_PER_STATE).map_err(|_| NetError::InvalidInput)?;
    while let Some(req) = pass.next_request() {
        let state = req.state;
        let cursor = req.cursor.map(str::to_owned);
        let route = ReadRoute::Narrators {
            status: match state {
                ActivityState::Working => NarratorStatus::Running,
                ActivityState::Waiting => NarratorStatus::Waiting,
            },
            cursor: cursor.as_deref().map(Cursor::parse).transpose()?,
            limit: u16::from(req.limit),
        };
        let r = weak.upgrade().ok_or(NetError::Cancelled)?;
        let _slot = r.permits.acquire().await.map_err(|_| NetError::Cancelled)?;
        {
            let mut s = r.inner();
            if !s.discovery || !s.run_current(run) || s.check_net(net).is_err() {
                return Err(NetError::Cancelled);
            }
            s.issue(Instant::now()).map_err(|_| NetError::Busy)?;
        }
        let reply = net.read(route).await?;
        {
            let s = r.inner();
            if !s.discovery || !s.run_current(run) || s.check_net(net).is_err() {
                return Err(NetError::Cancelled);
            }
        }
        // Discovery data (including no-store responses) is never given to the private store.
        pass.accept(state, cursor.as_deref(), reply.body())
            .map_err(|_| NetError::Protocol)?;
    }
    Ok(pass)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::tests::fixture;
    use connector_net::fixtures::SyntheticReply;

    #[tokio::test]
    async fn paginated_working_and_waiting_are_candidates_never_authorized_panes() {
        let replies=[("working",None,"a",Some("opaque"),2),("working",Some("opaque"),"b",None,2),("waiting",None,"c",None,1)].map(|(status,request,id,next,count)|{
            let path=format!("/api/narrators?standalone=all&status={status}&limit=40{}",request.map(|s|format!("&cursor={s}")).unwrap_or_default());
            let body=json!({"items":[{"id":id,"status":status,"title":"synthetic unused title"}],"totalCount":count,"hasMore":next.is_some(),"nextCursor":next});
            SyntheticReply::json("GET",&path,200,&body.to_string()).unwrap().header("Cache-Control","no-store").unwrap()
        });
        let (_owner, net, r) = fixture(Vec::from(replies)).await;
        let run = Arc::new(SocketRun {
            stop: watch::channel(false).0,
        });
        {
            let mut s = r.inner();
            s.streaming = true;
            s.discovery = true;
            s.run = Some(run.clone());
        }
        let found = pass(&Arc::downgrade(&r), &net, &run).await.unwrap();
        assert_eq!(found.remaining(), 0);
        assert!(!found.truncated());
        {
            let mut s = r.inner();
            s.scheduler.replace_discovery(found);
            let plan = s
                .scheduler
                .plan(Device::Desktop, Some(Protocol::Tree), false, true);
            assert_eq!(plan.messages, vec!["a", "b", "c"]);
            assert!(s.panes.is_empty());
        }
        assert_eq!(r.snapshot("a", None).unwrap()["status"], "firstSync");
        r.set_discovery(false);
        assert!(matches!(
            pass(&Arc::downgrade(&r), &net, &run).await,
            Err(NetError::Cancelled)
        ));
    }
}
