use super::*;

/// A user-requested, foreground GET coordinate, never a background discovery API.
/// Upstream can materialize lazy-fork refs during this read. A successful response
/// gives no body and does not confirm an ACL, a window, or a WS revision.
pub struct LocationTicket {
    id: u64,
    pane: Pane,
    stamp: u64,
    issued: i64,
    stream: String,
    message: String,
}
impl LocationTicket {
    pub fn narrator_id(&self) -> &str {
        self.pane.narrator_id()
    }
    pub fn message_id(&self) -> &str {
        &self.message
    }
}
impl Session {
    pub fn begin_location(
        &mut self,
        p: &Pane,
        stream: &str,
        message: &str,
        now: i64,
    ) -> Result<LocationTicket, SyncError> {
        self.check_pane(p)?;
        self.tick(now)?;
        if self.frozen || !self.online {
            return Err(SyncError::Locked);
        }
        if now < self.backoff {
            return Err(SyncError::RateLimited);
        }
        if !valid_id(stream) || !valid_id(message) {
            return Err(SyncError::Invalid);
        }
        if self
            .view(p, PageKey::Tail, now, true)?
            .confirmed_at
            .is_none()
        {
            return Err(SyncError::NeedsRefresh);
        }
        let obj = &self.objects[&p.narrator];
        if obj.denied || stream != p.narrator && !obj.children.iter().any(|g| g.child == stream) {
            return Err(SyncError::Denied);
        }
        if self.in_flight(now) >= 2
            || self.panes.get(&p.id).is_some_and(|(_, s)| {
                s.location
                    .is_some_and(|(_, at)| now.saturating_sub(at) < READ_SECS)
            })
        {
            return Err(SyncError::Busy);
        }
        let ticket = LocationTicket {
            id: serial()?,
            pane: p.clone(),
            stamp: obj.stamp,
            issued: now,
            stream: stream.into(),
            message: message.into(),
        };
        let s = &mut self.panes.get_mut(&p.id).ok_or(SyncError::Stale)?.1;
        s.location = Some((ticket.id, now));
        s.reading_earlier = true;
        s.anchor_lost = false;
        Ok(ticket)
    }
    pub fn finish_location(
        &mut self,
        t: &LocationTicket,
        reply: HttpWindow<'_>,
        now: i64,
    ) -> Result<PageKey, SyncError> {
        self.check_pane(&t.pane)?;
        self.time(now)?;
        let n = t.pane.narrator_id();
        let s = &mut self.panes.get_mut(&t.pane.id).ok_or(SyncError::Stale)?.1;
        if s.location != Some((t.id, t.issued)) || self.frozen || !self.online {
            return Err(SyncError::Stale);
        }
        s.location = None;
        match reply.status {
            401 => {
                self.lock(now)?;
                return Err(SyncError::Locked);
            }
            403 => {
                self.deny(n, now)?;
                return Err(SyncError::Denied);
            }
            404 | 409 => {
                s.anchor_lost = true;
                self.touch();
                return Err(SyncError::NoEarlierPage);
            }
            429 => {
                self.backoff = now.saturating_add(
                    i64::try_from(reply.retry_after_secs.unwrap_or(60).max(1)).unwrap_or(i64::MAX),
                );
                return Err(SyncError::RateLimited);
            }
            200 => {}
            _ => return Err(SyncError::NeedsRefresh),
        }
        let obj = &self.objects[n];
        if obj.denied || obj.stamp != t.stamp {
            return Err(SyncError::Stale);
        }
        if now.saturating_sub(t.issued) >= READ_SECS {
            return Err(SyncError::Expired);
        }
        if !reply
            .content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
        {
            return Err(SyncError::Unsupported);
        }
        let (root, seq) =
            wire::location(reply.body, &t.message).map_err(|_| SyncError::NeedsRefresh)?;
        if t.stream == n && root != t.message {
            return Err(SyncError::NeedsRefresh);
        }
        if restricts_storage(reply.cache_control, self.lease) {
            self.make_volatile(n, now)?;
        }
        let before = seq.checked_add(1).ok_or(SyncError::Invalid)?;
        let obj = self.objects.get_mut(n).ok_or(SyncError::Stale)?;
        if obj.known_edges.len() >= 4096 && !obj.known_edges.contains(&before) {
            return Err(SyncError::BackPressure);
        }
        obj.known_edges.insert(before);
        let key = PageKey::Before(before);
        self.set_anchor(&t.pane, key, Some((&t.stream, &t.message)), true, false)?;
        Ok(key)
    }
}
