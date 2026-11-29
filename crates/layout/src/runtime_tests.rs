use super::*;

fn server(n: u8) -> VerifiedServer {
    VerifiedServer {
        server_id: format!("{n:032x}"),
        user_id: format!("user-{n}"),
        auth_epoch: 1,
        selected: true,
        online_verified: true,
    }
}
fn reserved(a: Admission) -> LiveHandle {
    if let Admission::Reserved(h) = a {
        h
    } else {
        panic!("expected new reservation")
    }
}
fn rect(x: i32, y: i32, width: u32, height: u32) -> PixelRect {
    PixelRect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn hidden_grace_pressure_and_dirty_veto_are_global() {
    let mut pool = LiveBudget::new(DeviceClass::Mobile);
    let a = server(1);
    let b = server(2);
    assert_eq!(pool.limit(), 2);
    assert_eq!(LiveBudget::new(DeviceClass::Desktop).limit(), 6);
    let first = reserved(pool.request_visible(11, &a));
    let second = reserved(pool.request_visible(23, &b));
    assert_eq!(pool.request_visible(34, &a), Admission::Unavailable);
    assert!(pool.reclaim(100, true).is_empty());
    pool.hidden(first, 100, true).unwrap();
    pool.hidden(first, 8000, true).unwrap();
    pool.hidden(second, 99, false).unwrap();
    assert!(pool.reclaim(60099, false).is_empty());
    assert_eq!(pool.reclaim(60100, false), vec![first]);
    assert_eq!(pool.reclaim(120, true), vec![first]);
    assert_eq!(pool.request_visible(34, &b), Admission::ReleaseFirst(first));
    assert_eq!(pool.occupied(), 2);
    assert_eq!(pool.request_blank(), Admission::Unavailable);
    pool.shown(first).unwrap();
    assert!(pool.reclaim(60101, true).is_empty());
    pool.hidden(first, 60102, true).unwrap();
    assert!(pool.released(first));
    let replacement = reserved(pool.request_visible(34, &b));
    assert!(!pool.released(first));
    assert_ne!(replacement, first);
    assert_eq!(pool.occupied(), 2);
    assert_eq!(pool.hidden(first, 60103, true), Err(LayoutError::NotFound));
    pool.set_limit(1).unwrap();
    assert_eq!(pool.request_visible(90, &a), Admission::Unavailable);
    pool.set_activity(HostActivity::Suspended);
    assert_eq!(pool.request_visible(23, &b), Admission::Unavailable);
    assert!(pool.reclaim(70000, true).is_empty());
}

#[test]
fn prewarm_is_blank_and_resident_handles_never_cross_accounts() {
    let mut pool = LiveBudget::new(DeviceClass::Mobile);
    let a = server(1);
    let b = server(2);
    let blank = reserved(pool.request_blank());
    assert_eq!(pool.request_blank(), Admission::Unavailable);
    let actual = reserved(pool.request_visible(1, &a));
    assert_eq!(pool.request_visible(1, &a), Admission::Existing(actual));
    assert_eq!(pool.request_visible(2, &b), Admission::ReleaseFirst(blank));
    assert_eq!(pool.request_visible(1, &b), Admission::Unavailable);
    let mut next = a.clone();
    next.auth_epoch += 1;
    assert_eq!(pool.request_visible(1, &next), Admission::Unavailable);
    next = a.clone();
    next.user_id.push('X');
    assert_eq!(pool.request_visible(1, &next), Admission::Unavailable);
    next = a.clone();
    next.online_verified = false;
    assert_eq!(pool.request_visible(1, &next), Admission::Unavailable);
    assert_eq!(pool.handles_for_server(&a.server_id), vec![actual]);
    pool.set_activity(HostActivity::Locked);
    assert_eq!(pool.request_blank(), Admission::Unavailable);
    assert_eq!(pool.reclaim(1, false), vec![blank]);
    assert!(pool.released(blank));
    assert!(pool.released(actual));
    pool.set_activity(HostActivity::Foreground);
    let new = reserved(pool.request_visible(1, &b));
    assert_ne!(new, actual);
}

#[test]
fn mixed_dpi_negative_origin_and_unplugged_monitor_restore() {
    let primary = Monitor {
        id: 1,
        work_area: rect(0, 0, 1920, 1040),
        dpi: 96,
        primary: true,
    };
    let left = Monitor {
        id: 2,
        work_area: rect(-2560, -200, 2560, 1440),
        dpi: 192,
        primary: false,
    };
    let g = SavedGeometry::capture(rect(-2360, 0, 1200, 800), &[primary, left]).unwrap();
    assert_eq!(
        g,
        SavedGeometry {
            monitor: 2,
            x_dip: 100,
            y_dip: 100,
            width_dip: 600,
            height_dip: 400
        }
    );
    assert_eq!(
        g.restore(&[primary, left]).unwrap(),
        (2, rect(-2360, 0, 1200, 800))
    );
    assert_eq!(
        g.restore(&[primary]).unwrap(),
        (1, rect(100, 100, 600, 400))
    );
    let high = Monitor {
        id: 2,
        dpi: 144,
        work_area: rect(500, -40, 1600, 900),
        primary: false,
    };
    assert_eq!(
        g.restore(&[primary, high]).unwrap(),
        (2, rect(650, 110, 900, 600))
    );
    let fold = Monitor {
        id: 7,
        work_area: rect(-5, 20, 200, 160),
        dpi: 240,
        primary: true,
    };
    assert_eq!(g.restore(&[fold]).unwrap().1, fold.work_area);
    assert!(g.restore(&[]).is_err());
    assert!(g.restore(&[primary, primary]).is_err());
    assert!(g.restore(&[Monitor { dpi: 0, ..primary }]).is_err());
    assert!(SavedGeometry::capture(rect(i32::MAX - 1, 0, 5, 10), &[primary]).is_err());
    let lost = SavedGeometry::capture(rect(i32::MIN, 0, 500, 300), &[primary]).unwrap();
    assert_eq!(lost.restore(&[primary]).unwrap().1, rect(0, 0, 500, 300));
}
