use super::*;
use serde_json::json;

fn response(status: &str, readiness: &str) -> http::Reply {
    http::Reply {
        status: 200,
        json: json!({
            "version": "1.2.3+abcdef", "platform": "windows", "gitAvailable": true,
            "runtimeEnvironment": {}, "status": status, "readiness": readiness,
        }),
    }
}

#[test]
fn continuation_recovery_keeps_the_verified_ui_reachable() {
    for (status, readiness) in [
        ("ok", "ready"),
        ("recovering", "recovering"),
        ("failed", "failed"),
    ] {
        let mut reply = response(status, readiness);
        assert_eq!(health(&reply, "1.2.3").unwrap(), Health::Ready);
        assert!(health(&reply, "1.2.4").is_err());
        reply.json["platform"] = json!("linux");
        assert!(health(&reply, "1.2.3").is_err());
    }
    assert!(health(&response("failed", "ready"), "1.2.3").is_err());
}

#[test]
fn startup_and_unavailable_database_readers_keep_waiting() {
    let mut reply = response("not_ready", "failed");
    reply.status = 503;
    assert_eq!(health(&reply, "1.2.3").unwrap(), Health::Starting);
    reply.json = json!({"status":"starting", "readiness":"starting"});
    assert_eq!(health(&reply, "1.2.3").unwrap(), Health::Starting);
    reply.json["status"] = json!("migrating");
    assert_eq!(health(&reply, "1.2.3").unwrap(), Health::Migrating);
    reply.status = 200;
    assert!(health(&reply, "1.2.3").is_err());
}

#[test]
fn only_an_explicit_signal_acknowledgement_arms_idle_termination() {
    for (status, success, expected) in [
        (202, true, true),
        (202, false, false),
        (409, false, false),
        (409, true, false),
        (200, true, false),
        (503, true, false),
    ] {
        let reply = http::Reply {
            status,
            json: json!({"success":success}),
        };
        assert_eq!(signal_accepted(&reply), expected);
    }
    assert!(!signal_accepted(&http::Reply {
        status: 202,
        json: json!({"success":"true"})
    }));
}

fn row(pid: u32, bind: &str) -> TcpRow {
    TcpRow {
        local: bind.parse().unwrap(),
        remote: "0.0.0.0:0".parse().unwrap(),
        state: 2,
        pid,
    }
}

#[test]
fn live_bind_uses_only_the_verified_port_pid_and_address_family() {
    let v4 = "127.0.0.1:7778".parse().unwrap();
    let v6 = "[::1]:7778".parse().unwrap();
    let local = row(7, "127.0.0.1:7778");
    let wild = row(7, "0.0.0.0:7778");
    let ipv6 = row(7, "[::]:7778");
    let rows = [local.clone(), row(8, "0.0.0.0:7778"), row(7, "[::]:7779")];
    let loopback = Listener::confirmed(&rows, 7, v4).unwrap();
    assert_eq!(loopback.bind, local.local);
    assert!(Listener::confirmed(&rows, 7, v6).is_none());
    let lan = Listener::confirmed(&[wild.clone(), row(8, "[::]:7778")], 7, v4).unwrap();
    assert_eq!(lan.bind, wild.local);
    assert_ne!(lan, loopback);
    assert!(!lan.dual_stack);
    let dual = Listener::confirmed(&[wild, ipv6.clone()], 7, v6).unwrap();
    assert_eq!(dual.bind, ipv6.local);
    assert_eq!(dual.endpoint, v6);
    assert!(dual.dual_stack);
    assert!(Listener::confirmed(&[row(7, "127.0.0.2:7778")], 7, v4).is_none());
}

#[test]
fn dual_stack_duplicate_connection_rows_must_agree_on_the_owner() {
    let mut v4 = row(7, "127.0.0.1:7778");
    v4.remote = "127.0.0.1:45900".parse().unwrap();
    v4.state = 5;
    let mut mapped = row(7, "[::ffff:127.0.0.1]:7778");
    mapped.remote = "[::ffff:127.0.0.1]:45900".parse().unwrap();
    mapped.state = 5;
    let owned = |rows: &[TcpRow]| http::connection_owned(rows, 7, v4.local, v4.remote);
    assert!(!owned(&[]));
    assert!(owned(&[mapped.clone()]));
    assert!(owned(&[v4.clone(), mapped.clone()]));
    mapped.pid = 8;
    assert!(!owned(&[v4.clone(), mapped]));
}

#[test]
fn detached_handoff_prefers_the_lock_holder_over_lower_pid_helpers() {
    let members = HashSet::from([1, 5, 20, 4]);
    assert_eq!(replacement_pids(&members, 5, None, Some(20)), [20, 1, 4]);
    assert_eq!(replacement_pids(&members, 5, Some(4), Some(20)), [4]);
    assert!(replacement_pids(&members, 5, Some(9), Some(20)).is_empty());
}
