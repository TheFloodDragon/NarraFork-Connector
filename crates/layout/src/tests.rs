use super::*;
use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const A: &str = "11111111111111111111111111111111";
const B: &str = "22222222222222222222222222222222";

fn ctx() -> Vec<VerifiedServer> {
    [(A, "alice-account", u64::MAX), (B, "bob-account", 0)]
        .into_iter()
        .map(|(s, u, e)| VerifiedServer {
            server_id: s.into(),
            user_id: u.into(),
            auth_epoch: e,
            selected: true,
            online_verified: true,
        })
        .collect()
}
fn fixture() -> Layout {
    let mut a = Pane::home(10, A);
    a.anchor = Some(ScrollAnchor {
        row: 123,
        offset_dip: -7,
    });
    a.focus = Some(FocusTarget::Composer);
    let mut b = Pane::home(20, B);
    b.route = SafeRoute::Messages;
    b.anchor = Some(ScrollAnchor {
        row: 32,
        offset_dip: 0,
    });
    Layout::from_preset(Preset::TwoColumns, vec![a, b, Pane::home(30, A)]).unwrap()
}
struct Db(PathBuf);
impl Db {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        loop {
            let dir = std::env::temp_dir().join(format!(
                "connector-layout-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Self(dir.join("layout.sqlite")),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(e) => panic!("failed to allocate test directory: {e}"),
            }
        }
    }
    fn open(&self) -> LayoutStore {
        LayoutStore::open(&self.0).unwrap()
    }
}
impl Drop for Db {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}
fn save(
    db: &mut LayoutStore,
    revision: u64,
    layout: Layout,
    c: &[VerifiedServer],
) -> LayoutSnapshot {
    db.dispatch(LayoutRequest::Save { revision, layout }, c)
        .unwrap()
}

#[test]
fn exact_routes_and_strict_management_contract() {
    let l = fixture();
    let base = json!({"op":"layout.save","revision":0,"layout":l});
    assert!(matches!(
        LayoutRequest::parse(&base.to_string()),
        Ok(LayoutRequest::Save { .. })
    ));
    let tab = "/layout/windows/0/root/first/tabs/0";
    for route in [
        "https://s.test/x",
        "//evil.test",
        "/search?code=SECRET",
        "/#key",
        "/messages/secret",
        "/shared/narrators/token",
        "/oauth/callback",
        "/download/ticket",
        "/projects/123",
        "/api",
        "/%73earch",
        " /",
        "/search/",
        r"/\evil",
    ] {
        let mut m = base.clone();
        m.pointer_mut(tab).unwrap()["route"] = json!(route);
        assert!(SafeRoute::parse(route).is_err());
        assert!(LayoutRequest::parse(&m.to_string()).is_err());
    }
    for (path, key) in [
        ("", "authEpoch"),
        ("/layout", "selected"),
        ("/layout/windows/0", "name"),
        ("/layout/windows/0/root", "extra"),
        (tab, "userId"),
        (tab, "onlineVerified"),
        (tab, "draft"),
        (tab, "authEpoch"),
    ] {
        let mut m = base.clone();
        m.pointer_mut(path).unwrap()[key] = json!("secret");
        assert!(
            LayoutRequest::parse(&m.to_string()).is_err(),
            "unexpected accepted field {key}"
        );
    }
    for s in [
        r#"{"op":"layout.get","selected":true}"#,
        r#"{"op":"layout.get","op":"layout.get"}"#,
        r#"{"op":"layout.reset","revision":0,"x":1}"#,
        r#"{"op":"layout.get"}null"#,
    ] {
        assert!(LayoutRequest::parse(s).is_err());
    }
    assert_eq!(
        LayoutRequest::parse(&" ".repeat(MAX_REQUEST_BYTES + 1)),
        Err(LayoutError::TooLarge)
    );
    assert_eq!(
        LayoutRequest::parse(&"[".repeat(33)),
        Err(LayoutError::TooLarge)
    );
    for s in ["ABCDEF12345678901234567890abcdef", "aa", "a/"].into_iter() {
        assert!(!is_server_id(s));
    }
}

#[test]
fn gestures_preserve_pane_metadata_and_roll_back_invalid_edits() {
    let mut l = fixture();
    let original = l.clone();
    for op in [
        LayoutOp::Resize {
            split: 3,
            ratio_bp: 9999,
        },
        LayoutOp::Move {
            pane: 10,
            group: 2,
            index: 200,
        },
        LayoutOp::MergeWindow {
            window: 1,
            group: 1,
            index: 0,
        },
        LayoutOp::Detach {
            pane: 10,
            window: 1,
            group: 6,
            geometry: None,
        },
    ] {
        assert!(l.apply(op).is_err());
        assert_eq!(l, original);
    }
    l.apply(LayoutOp::Resize {
        split: 3,
        ratio_bp: 6500,
    })
    .unwrap();
    l.apply(LayoutOp::Move {
        pane: 10,
        group: 1,
        index: 1,
    })
    .unwrap();
    l.apply(LayoutOp::Detach {
        pane: 10,
        window: 2,
        group: 6,
        geometry: None,
    })
    .unwrap();
    assert_eq!(l.windows.len(), 2);
    assert_eq!(l.focused_pane, Some(10));
    l.apply(LayoutOp::MergeWindow {
        window: 2,
        group: 2,
        index: 1,
    })
    .unwrap();
    l.apply(LayoutOp::Split {
        pane: 10,
        group: 2,
        split_id: 7,
        new_group: 8,
        axis: Axis::Vertical,
        ratio_bp: 4000,
        after: false,
    })
    .unwrap();
    l.apply(LayoutOp::Move {
        pane: 10,
        group: 1,
        index: 0,
    })
    .unwrap();
    assert_eq!(l.windows.len(), 1);
    assert_eq!(l.panes().len(), 3);
    assert_eq!(
        l.panes().into_iter().find(|p| p.id == 10),
        original.panes().into_iter().find(|p| p.id == 10)
    );
    l.apply(LayoutOp::ClosePane { pane: 20 }).unwrap();
    assert!(matches!(l.windows[0].root, Node::Group { .. }));
    l.apply(LayoutOp::Arrange(Preset::TwoRows)).unwrap();
    l.validate().unwrap();
    for id in [10, 30] {
        l.apply(LayoutOp::ClosePane { pane: id }).unwrap();
    }
    assert_eq!(l, Layout::default());
}

#[test]
fn narrow_and_folded_views_are_projections() {
    let mut l = fixture();
    l.apply(LayoutOp::Activate { pane: 20 }).unwrap();
    let before = l.clone();
    assert_eq!(
        l.presented_panes(1, 719, DeviceClass::Mobile).unwrap(),
        vec![20]
    );
    assert_eq!(
        l.presented_panes(1, 720, DeviceClass::Mobile).unwrap(),
        vec![10, 20]
    );
    assert_eq!(
        l.presented_panes(1, 1280, DeviceClass::Desktop).unwrap(),
        vec![10, 20]
    );
    assert!(l
        .presented_panes(1, 0, DeviceClass::Mobile)
        .unwrap()
        .is_empty());
    assert_eq!(l, before);
}

#[test]
fn checkpoint_survives_an_actual_process_restart() {
    const CHILD: &str = "NF_LAYOUT_TEST_CHILD_PATH";
    if let Some(path) = std::env::var_os(CHILD) {
        let mut store = LayoutStore::open(Path::new(&path)).unwrap();
        let first = store.dispatch(LayoutRequest::Get, &[]).unwrap();
        assert_eq!(
            first,
            LayoutSnapshot {
                revision: 2,
                layout: Layout::default(),
                withheld: true
            }
        );
        let c = ctx();
        let partial = store.dispatch(LayoutRequest::Get, &c[..1]).unwrap();
        assert!(partial.withheld);
        assert!(partial.layout.panes().iter().all(|p| p.server_id == A));
        assert!(!serde_json::to_string(&partial).unwrap().contains(B));
        assert_eq!(
            store.dispatch(
                LayoutRequest::Save {
                    revision: 2,
                    layout: partial.layout
                },
                &c[..1]
            ),
            Err(LayoutError::Withheld)
        );
        let restored = store.dispatch(LayoutRequest::Get, &c).unwrap();
        assert_eq!(restored.layout, fixture());
        let response = serde_json::to_string(&restored).unwrap();
        for s in [
            "alice-account",
            "bob-account",
            "account",
            "bindings",
            "epoch",
            "18446744073709551615",
        ] {
            assert!(!response.contains(s));
        }
        assert_eq!(
            store.dispatch(LayoutRequest::Reset { revision: 2 }, &[]),
            Err(LayoutError::Withheld)
        );
        let empty = store
            .dispatch(LayoutRequest::Reset { revision: 2 }, &c)
            .unwrap();
        assert_eq!(empty.layout, Layout::default());
        assert_eq!(
            store.restore_preset(1, empty.revision, &c).unwrap().layout,
            fixture()
        );
        return;
    }
    let path = Db::new();
    let c = ctx();
    let mut store = path.open();
    let saved = save(&mut store, 0, fixture(), &c);
    assert_eq!(saved.revision, 1);
    store.save_preset(1, 1, &c).unwrap();
    drop(store);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::checkpoint_survives_an_actual_process_restart",
        ])
        .env(CHILD, &path.0)
        .status()
        .unwrap();
    assert!(status.success());
    let reopened = path.open().dispatch(LayoutRequest::Get, &c).unwrap();
    assert_eq!(reopened.revision, 4);
    assert_eq!(reopened.layout, fixture());
}

#[test]
fn offline_unselected_and_ambiguous_context_never_authorizes_restore() {
    let path = Db::new();
    let mut store = path.open();
    let c = ctx();
    assert_eq!(
        store.dispatch(
            LayoutRequest::Save {
                revision: 0,
                layout: fixture()
            },
            &[]
        ),
        Err(LayoutError::Unverified)
    );
    save(&mut store, 0, fixture(), &c);
    for (selected, verified) in [(false, false), (false, true), (true, false)] {
        let mut blocked = c.clone();
        blocked[0].selected = selected;
        blocked[0].online_verified = verified;
        blocked[0].user_id = "unverified-other-account".into();
        blocked[0].auth_epoch = 19;
        let masked = store.dispatch(LayoutRequest::Get, &blocked).unwrap();
        assert_eq!(masked.revision, 1);
        assert!(masked.withheld);
        assert_eq!(
            masked.layout.panes(),
            vec![&Pane {
                route: SafeRoute::Messages,
                anchor: Some(ScrollAnchor {
                    row: 32,
                    offset_dip: 0
                }),
                ..Pane::home(20, B)
            }]
        );
    }
    let mut duplicate = c.clone();
    duplicate.push(c[0].clone());
    assert_eq!(
        store.dispatch(LayoutRequest::Get, &duplicate),
        Err(LayoutError::Unverified)
    );
    let mut malformed = c.clone();
    malformed[0].user_id.clear();
    assert_eq!(
        store.dispatch(LayoutRequest::Get, &malformed),
        Err(LayoutError::Unverified)
    );
    assert_eq!(
        store.dispatch(LayoutRequest::Get, &c).unwrap().layout,
        fixture()
    );
}

#[test]
fn management_mutations_recheck_every_affected_slot_even_at_the_same_revision() {
    let path = Db::new();
    let mut store = path.open();
    let both = ctx();
    let only_a = &both[..1];
    let a = Layout::from_preset(Preset::Tabs, vec![Pane::home(7, A)]).unwrap();

    // Slot 1 is A+B and slot 2 is A. Losing B after this GET changes no revision.
    save(&mut store, 0, fixture(), &both);
    store.save_preset(1, 1, &both).unwrap();
    save(&mut store, 2, a.clone(), &both);
    store.save_preset(2, 3, &both).unwrap();
    let full = store.dispatch(LayoutRequest::Get, &both).unwrap();
    assert_eq!(store.dispatch(LayoutRequest::Get, only_a).unwrap(), full);
    let r = full.revision;
    // The target of overwrite/delete and the source of restore can hide B even
    // when the active layout is fully visible to A.
    assert_eq!(
        store.remove_preset(1, r, only_a),
        Err(LayoutError::Withheld)
    );
    assert_eq!(store.save_preset(1, r, only_a), Err(LayoutError::Withheld));
    assert_eq!(
        store.restore_preset(1, r, only_a),
        Err(LayoutError::Withheld)
    );
    assert_eq!(store.dispatch(LayoutRequest::Get, &both).unwrap(), full);
    let all = store.restore_preset(1, r, &both).unwrap();
    assert_eq!(all.layout, fixture());
    let r = all.revision;

    // Now it is the active layout that has become partly or wholly hidden.
    for access in [only_a, &[]] {
        let held = store.dispatch(LayoutRequest::Get, access).unwrap();
        assert!(held.withheld);
        assert_eq!(held.revision, r);
        assert_eq!(
            store.dispatch(LayoutRequest::Reset { revision: r }, access),
            Err(LayoutError::Withheld)
        );
        assert_eq!(
            store.dispatch(
                LayoutRequest::Save {
                    revision: r,
                    layout: a.clone()
                },
                access
            ),
            Err(LayoutError::Withheld)
        );
        assert_eq!(store.save_preset(2, r, access), Err(LayoutError::Withheld));
        assert_eq!(
            store.restore_preset(2, r, access),
            Err(LayoutError::Withheld)
        );
    }
    drop(store);
    let mut store = path.open();
    assert_eq!(store.dispatch(LayoutRequest::Get, &both).unwrap(), all);
    let visible = store.restore_preset(2, r, &both).unwrap();
    assert_eq!(visible.layout, a);
    let again = store.restore_preset(1, visible.revision, &both).unwrap();
    // Removing the independently visible A-only slot is permitted and does not
    // change the A+B active document or touch slot 1.
    let removed = store.remove_preset(2, again.revision, only_a).unwrap();
    assert!(removed.withheld);
    assert_eq!(
        store.dispatch(LayoutRequest::Get, &both).unwrap().layout,
        fixture()
    );
    assert_eq!(
        store.restore_preset(2, removed.revision, &both),
        Err(LayoutError::NotFound)
    );
    assert_eq!(
        store
            .restore_preset(1, removed.revision, &both)
            .unwrap()
            .layout,
        fixture()
    );
}

#[test]
fn stale_save_commits_reconciliation_without_rebinding_old_panes() {
    for change_account in [false, true] {
        let path = Db::new();
        let mut store = path.open();
        let old = ctx();
        save(&mut store, 0, fixture(), &old);
        let snap = store.save_preset(3, 1, &old).unwrap();
        let mut new = old.clone();
        if change_account {
            new[0].user_id = "new-user".into();
        } else {
            new[0].auth_epoch -= 1;
        }
        assert_eq!(
            store.dispatch(
                LayoutRequest::Save {
                    revision: snap.revision,
                    layout: snap.layout.clone()
                },
                &new
            ),
            Err(LayoutError::Conflict)
        );
        drop(store);
        let mut store = path.open();
        let data = store.dispatch(LayoutRequest::Get, &old).unwrap();
        assert_eq!(data.revision, 3);
        assert!(!data.withheld);
        assert_eq!(data.layout.panes().len(), 1);
        assert_eq!(data.layout.panes()[0].server_id, B);
        let zero = store
            .dispatch(LayoutRequest::Reset { revision: 3 }, &old)
            .unwrap();
        let p = store.restore_preset(3, zero.revision, &old).unwrap();
        assert_eq!(p.layout, data.layout);
    }
}

#[test]
fn discard_is_durable_idempotent_and_scrubs_every_preset() {
    let path = Db::new();
    let mut store = path.open();
    let c = ctx();
    save(&mut store, 0, fixture(), &c);
    store.save_preset(1, 1, &c).unwrap();
    store.save_preset(8, 2, &c).unwrap();
    store.discard_server(A).unwrap();
    store.discard_server(A).unwrap();
    drop(store);
    let bytes = std::fs::read(&path.0).unwrap();
    for needle in [A, "alice-account", "bob-account"] {
        assert!(!bytes.windows(needle.len()).any(|b| b == needle.as_bytes()));
    }
    let mut store = path.open();
    let snap = store.dispatch(LayoutRequest::Get, &c).unwrap();
    assert_eq!(snap.revision, 4);
    assert_eq!(snap.layout.panes().len(), 1);
    for slot in [1, 8] {
        assert_eq!(
            store.restore_preset(slot, 4, &c).unwrap().layout,
            snap.layout
        );
    }
    store.discard_server(B).unwrap();
    let s = store.dispatch(LayoutRequest::Get, &c).unwrap();
    assert_eq!(s.layout, Layout::default());
    assert_eq!(
        store.restore_preset(8, s.revision, &c),
        Err(LayoutError::NotFound)
    );
    assert_eq!(
        store.discard_server("bogus"),
        Err(LayoutError::Invalid("invalid server ID"))
    );
}

#[test]
fn overlapping_writers_and_failed_transactions_cannot_overwrite() {
    let file = Db::new();
    let c = ctx();
    let mut a = file.open();
    let mut b = file.open();
    let old = b.dispatch(LayoutRequest::Get, &c).unwrap();
    let good = save(&mut a, 0, fixture(), &c);
    assert_eq!(
        b.dispatch(
            LayoutRequest::Reset {
                revision: old.revision
            },
            &c
        ),
        Err(LayoutError::Conflict)
    );
    let mut next = good.layout.clone();
    next.apply(LayoutOp::Resize {
        split: 3,
        ratio_bp: 4000,
    })
    .unwrap();
    let admin = Connection::open(&file.0).unwrap();
    admin.execute_batch("CREATE TRIGGER fail_revision BEFORE UPDATE ON layout_meta BEGIN SELECT RAISE(ABORT,'simulated error'); END;").unwrap();
    assert_eq!(
        b.dispatch(
            LayoutRequest::Save {
                revision: 1,
                layout: next.clone()
            },
            &c
        ),
        Err(LayoutError::Storage)
    );
    assert_eq!(a.dispatch(LayoutRequest::Get, &c).unwrap(), good);
    admin.execute_batch("DROP TRIGGER fail_revision;").unwrap();
    assert_eq!(save(&mut b, 1, next, &c).revision, 2);
}

#[test]
fn broken_record_repairs_only_its_slot_and_future_formats_are_never_overwritten() {
    let file = Db::new();
    let mut a = file.open();
    let c = ctx();
    save(&mut a, 0, fixture(), &c);
    a.save_preset(1, 1, &c).unwrap();
    let raw = Connection::open(&file.0).unwrap();
    raw.execute("UPDATE layout_slots SET body=x'7b' WHERE slot=0", [])
        .unwrap();
    let empty = a.dispatch(LayoutRequest::Get, &c).unwrap();
    assert_eq!(empty.revision, 3);
    assert_eq!(empty.layout, Layout::default());
    assert_eq!(a.restore_preset(1, 3, &c).unwrap().layout, fixture());
    let original: Vec<u8> = raw
        .query_row("SELECT body FROM layout_slots WHERE slot=0", [], |r| {
            r.get(0)
        })
        .unwrap();
    let mut future: serde_json::Value = serde_json::from_slice(&original).unwrap();
    future["layout"]["version"] = json!(2);
    future["layout"]["windows"] = json!({"new-type":123});
    let bytes = serde_json::to_vec(&future).unwrap();
    raw.execute("UPDATE layout_slots SET body=?1 WHERE slot=0", [&bytes])
        .unwrap();
    assert_eq!(
        a.dispatch(LayoutRequest::Reset { revision: 4 }, &c),
        Err(LayoutError::UnsupportedVersion)
    );
    let stayed: Vec<u8> = raw
        .query_row("SELECT body FROM layout_slots WHERE slot=0", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stayed, bytes);
    raw.execute(
        "UPDATE layout_slots SET body=?1,format=2 WHERE slot=0",
        [&original],
    )
    .unwrap();
    assert_eq!(a.discard_server(A), Err(LayoutError::UnsupportedVersion));
    raw.execute_batch("PRAGMA user_version=20;").unwrap();
    assert!(matches!(
        LayoutStore::open(&file.0),
        Err(LayoutError::UnsupportedVersion)
    ));
    assert_eq!(
        a.dispatch(LayoutRequest::Get, &c),
        Err(LayoutError::UnsupportedVersion)
    );
}

#[test]
fn dedicated_database_never_claims_another_app_file() {
    let f = Db::new();
    let db = Connection::open(&f.0).unwrap();
    db.execute_batch(
        "CREATE TABLE user_data(value TEXT); INSERT INTO user_data VALUES ('unchanged');",
    )
    .unwrap();
    assert!(matches!(
        LayoutStore::open(&f.0),
        Err(LayoutError::UnsupportedVersion)
    ));
    let v: String = db
        .query_row("SELECT value FROM user_data", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, "unchanged");
    let schema: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(schema, 0);
}

#[test]
fn hard_limits_and_foreign_references_are_rejected_before_writes() {
    let mut l = fixture();
    l.focused_pane = Some(30);
    assert!(l.validate().is_err());
    l.focused_pane = None;
    l.windows.push(l.windows[0].clone());
    assert!(l.validate().is_err());
    let mut tabs = Vec::new();
    for id in 1..=(MAX_PANES as u32 + 1) {
        tabs.push(Pane::home(id, A));
    }
    assert_eq!(
        Layout::from_preset(Preset::Tabs, tabs),
        Err(LayoutError::TooLarge)
    );
    let mut l = fixture();
    let bad = Pane {
        anchor: Some(ScrollAnchor {
            row: u64::MAX,
            offset_dip: 0,
        }),
        ..Pane::home(2, A)
    };
    l.windows[0].root = Node::group(1, bad);
    assert!(l.validate().is_err());
    let mut node = Node::group(1, Pane::home(1, A));
    for i in 2..=MAX_TREE_DEPTH as u32 + 1 {
        node = Node::Split {
            id: 100 + i,
            axis: Axis::Horizontal,
            ratio_bp: 5000,
            first: Box::new(node),
            second: Box::new(Node::group(i, Pane::home(i, B))),
        };
    }
    l.windows[0].root = node;
    assert_eq!(l.validate(), Err(LayoutError::TooLarge));
}
