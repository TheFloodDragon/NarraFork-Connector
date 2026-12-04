//! Private HTTP/1 reuse. A pool belongs to one selected server and one immutable dialer.
use crate::{http::Dialer, lifecycle::lock, tls::Stream, Endpoint, Lifetime, NetError};
use bytes::Bytes;
use http_body_util::Full;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use std::{sync::Mutex, time::Duration};
use tokio::{sync::watch, time::Instant};

const MAX_IDLE: usize = 2;
pub(super) const IDLE_TTL: Duration = Duration::from_secs(10);
const ACTIVE_TIMEOUT: Duration = Duration::from_secs(15);

/// The driver is owned by the lease during a request, then by the idle pool. Dropping an
/// unfinished request aborts it, including when the caller never polls that request again.
struct Driver(tokio::task::JoinHandle<()>);
impl Drop for Driver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) struct Connection {
    pub tx: SendRequest<Full<Bytes>>,
    driver: Driver,
    deadline: watch::Sender<Instant>,
    scope: Lifetime,
    server: Lifetime,
    idle_since: Instant,
}
impl Connection {
    fn available(&self) -> bool {
        !self.scope.is_cancelled()
            && !self.server.is_cancelled()
            && !self.tx.is_closed()
            && !self.driver.0.is_finished()
    }

    async fn open(io: Stream, scope: Lifetime, server: Lifetime) -> Result<Self, NetError> {
        scope.check()?;
        server.check()?;
        let (tx, conn) = http1::Builder::new()
            .max_headers(64)
            .max_buf_size(32 * 1024)
            .max_header_size(32 * 1024)
            .handshake(TokioIo::new(io))
            .await
            .map_err(|_| NetError::Protocol)?;
        let (deadline, mut changed) = watch::channel(Instant::now() + ACTIVE_TIMEOUT);
        let request_scope = scope.clone();
        let server_scope = server.clone();
        let driver = Driver(tokio::spawn(async move {
            tokio::pin!(conn);
            loop {
                let until = *changed.borrow_and_update();
                tokio::select! {
                    biased;
                    _ = server_scope.cancelled() => break,
                    _ = request_scope.cancelled() => break,
                    _ = tokio::time::sleep_until(until) => break,
                    result = changed.changed() => if result.is_err() { break; },
                    _ = &mut conn => break,
                }
            }
        }));
        Ok(Self {
            tx,
            driver,
            deadline,
            scope,
            server,
            idle_since: Instant::now(),
        })
    }
}

#[derive(Default)]
pub(super) struct Pool {
    idle: Mutex<Vec<Connection>>,
}
impl Pool {
    pub fn clear(&self) {
        lock(&self.idle).clear();
    }

    pub async fn acquire(
        &self,
        ep: &Endpoint,
        dialer: &dyn Dialer,
        scope: &Lifetime,
        server: &Lifetime,
        reusable: bool,
    ) -> Result<Connection, NetError> {
        scope.check()?;
        server.check()?;
        if reusable {
            loop {
                let candidate = {
                    let mut idle = lock(&self.idle);
                    idle.retain(|c| c.available() && c.idle_since.elapsed() < IDLE_TTL);
                    idle.iter()
                        .position(|c| c.scope.same(scope))
                        .map(|index| idle.swap_remove(index))
                };
                let Some(mut connection) = candidate else {
                    break;
                };
                connection
                    .deadline
                    .send_replace(Instant::now() + ACTIVE_TIMEOUT);
                // A closed idle connection may be replaced only before sending any request bytes.
                // send_request errors are never retried, including POST and ambiguous EOF.
                if connection.tx.ready().await.is_ok() && connection.available() {
                    scope.check()?;
                    server.check()?;
                    return Ok(connection);
                }
            }
        }
        let io = dialer.dial(ep).await?;
        Connection::open(io, scope.clone(), server.clone()).await
    }

    pub fn recycle(&self, mut connection: Connection) {
        let mut idle = lock(&self.idle);
        idle.retain(|c| c.available() && c.idle_since.elapsed() < IDLE_TTL);
        if idle.len() < MAX_IDLE && connection.available() {
            connection.idle_since = Instant::now();
            connection
                .deadline
                .send_replace(connection.idle_since + IDLE_TTL);
            idle.push(connection);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn only_two_idle_wires_survive_and_clearing_pool_closes_both() {
        let pool = Pool::default();
        let scope = Lifetime::new();
        let mut peers = Vec::new();
        for _ in 0..3 {
            let (client, peer) = tokio::io::duplex(4096);
            let connection = Connection::open(Box::new(client), scope.clone(), scope.clone())
                .await
                .unwrap();
            pool.recycle(connection);
            peers.push(peer);
        }
        let mut byte = [0];
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), peers[2].read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        assert_eq!(lock(&pool.idle).len(), 2);
        pool.clear();
        for peer in &mut peers[..2] {
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(1), peer.read(&mut byte))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
        }
    }
}
