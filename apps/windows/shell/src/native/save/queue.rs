//! Volatile, bounded display records. No paths, URLs, COM handles, or ticket material.
use super::{Cell, Rc, RefCell};
use serde::Serialize;
use std::collections::VecDeque;

const CAPACITY: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) enum Status {
    Choosing,
    Receiving,
    Checking,
    Canceling,
    Completed,
    Failed,
    Canceled,
}
impl Status {
    pub(super) fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Item {
    pub(super) id: String,
    pub(super) server_id: String,
    pub(super) name: RefCell<String>,
    pub(super) kind: &'static str,
    pub(super) status: Cell<Status>,
    pub(super) received: Cell<i64>,
    pub(super) total: Cell<Option<i64>>,
    pub(super) reason: Cell<Option<&'static str>>,
    pub(super) can_reveal: Cell<bool>,
    #[serde(skip)]
    pub(super) folder: RefCell<Option<super::protection::SavedFolder>>,
}

thread_local! {
    static ITEMS: RefCell<VecDeque<Rc<Item>>> = const { RefCell::new(VecDeque::new()) };
}

impl Item {
    pub(super) fn new(
        server_id: &str,
        kind: &'static str,
        name: String,
        total: Option<i64>,
    ) -> Option<Rc<Self>> {
        ITEMS.with(|items| {
            let mut items = items.borrow_mut();
            if items.len() >= CAPACITY {
                let at = items.iter().rposition(|r| r.status.get().terminal())?;
                items.remove(at);
            }
            let record = Rc::new(Self {
                id: uuid::Uuid::new_v4().simple().to_string(),
                server_id: server_id.to_owned(),
                name: RefCell::new(name),
                kind,
                status: Cell::new(Status::Choosing),
                received: Cell::new(0),
                total: Cell::new(total),
                reason: Cell::new(None),
                can_reveal: Cell::new(false),
                folder: RefCell::default(),
            });
            items.push_front(record.clone());
            Some(record)
        })
    }

    pub(super) fn finish(&self, status: Status, reason: Option<&'static str>) -> bool {
        if self.status.get().terminal() {
            return false;
        }
        self.reason.set(reason);
        self.status.set(status);
        true
    }
}

pub(super) fn list() -> serde_json::Value {
    ITEMS.with(|items| {
        let items = items.borrow();
        serde_json::json!({"items": items.iter().map(Rc::as_ref).collect::<Vec<_>>()})
    })
}

pub(super) fn lookup(id: &str) -> Option<Rc<Item>> {
    ITEMS.with(|items| items.borrow().iter().find(|r| r.id == id).cloned())
}

pub(super) fn clear() {
    ITEMS.with(|items| items.borrow_mut().retain(|r| !r.status.get().terminal()));
}

pub(super) fn forget(server: Option<&str>) {
    ITEMS.with(|items| {
        items
            .borrow_mut()
            .retain(|r| server.is_some_and(|s| r.server_id != s))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_never_removes_a_live_task_and_completion_is_once_only() {
        forget(None);
        let a = Item::new("site-a", "blob", "hello.txt".into(), None).unwrap();
        let b = Item::new("site-b", "http", "world.bin".into(), Some(0)).unwrap();
        assert!(b.finish(Status::Completed, None));
        assert!(!b.finish(Status::Failed, Some("DOWNLOAD_STATE_FAILED")));
        clear();
        let view = list();
        assert_eq!(view["items"].as_array().unwrap().len(), 1);
        assert_eq!(view["items"][0]["serverId"], "site-a");
        assert!(view["items"][0]["total"].is_null());
        forget(Some("site-b"));
        assert!(lookup(&a.id).is_some());
        forget(Some("site-a"));
        assert!(lookup(&a.id).is_none());
    }

    #[test]
    fn bounded_history_evicts_old_terminal_not_active_rows() {
        forget(None);
        let active = Item::new("a", "blob", "active.bin".into(), None).unwrap();
        for _ in 0..(CAPACITY + 4) {
            Item::new("b", "blob", "result.bin".into(), Some(1))
                .unwrap()
                .finish(Status::Canceled, None);
        }
        assert!(lookup(&active.id).is_some());
        assert_eq!(list()["items"].as_array().unwrap().len(), CAPACITY);
        forget(None);
    }
}
