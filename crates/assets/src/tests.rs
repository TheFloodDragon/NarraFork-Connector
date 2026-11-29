use super::*;
use crate::policy::{self, Kind};
use std::collections::BTreeSet;

fn exchange(url: &str) -> Exchange {
    Exchange {
        requested_url: url.into(),
        final_url: url.into(),
        tls_verified: true,
        credentials_omitted: true,
        method: "GET".into(),
        status: 200,
        response_headers: vec![
            ("Content-Type".into(), "text/javascript".into()),
            (
                "Cache-Control".into(),
                "public, immutable, max-age=86400".into(),
            ),
        ],
        ..Default::default()
    }
}
const URL: &str = "https://a.example/nf/assets/app.js";
#[test]
fn only_verified_public_responses_are_eligible() {
    let m = policy::mount("https://a.example/nf").unwrap();
    let initial = exchange(URL);
    let good = policy::exchange(&m, "", &initial, 200).unwrap();
    assert!(
        policy::metadata(&m, &good.0, &good.2, "")
            .unwrap()
            .0
            .immutable
    );
    for field in [
        "Authorization",
        "Cookie",
        "Proxy-Authorization",
        "X-App-Key",
        "Range",
        "Cache-Control",
        "Pragma",
        "Service-Worker",
    ] {
        let mut x = initial.clone();
        x.request_headers
            .push((field.into(), "do-not-store".into()));
        assert!(policy::exchange(&m, "", &x, 200).is_err(), "{field}");
    }
    for (name, value) in [
        ("Vary", "Cookie"),
        ("Vary", "Accept-Encoding, Accept-Language"),
        ("Vary", "*"),
        ("Cache-Control", "PRIVATE=\"etag\""),
        ("Cache-Control", "no-store"),
        ("Set-Cookie", "key=value"),
        ("Content-Range", "bytes 0-5/10"),
        ("Content-Encoding", "gzip"),
        ("Content-Disposition", "attachment"),
        ("Location", "/n/"),
    ] {
        let mut x = initial.clone();
        x.response_headers.push((name.into(), value.into()));
        assert!(
            policy::exchange(&m, "", &x, 200).is_err(),
            "{name}: {value}"
        );
    }
    for url in [
        "http://a.example/nf/a.js",
        "https://a.example/nf2/a.js",
        "https://b.example/nf/a.js",
        "https://a.example/nf/a.js?token=1",
        "https://a.example/nf/%2e%2e/s.js",
        "https://a.example/nf/share/file.js",
        "https://a.example/nf/sw.js",
        "https://a.example/nf/api/file.js",
    ] {
        assert!(
            policy::exchange(&m, "", &exchange(url), 200).is_err(),
            "{url}"
        );
    }
    for f in [0, 1, 2, 3, 4, 5, 6, 7, 8] {
        let mut x = initial.clone();
        match f {
            0 => x.status = 503,
            1 => x.tls_verified = false,
            2 => x.credentials_omitted = false,
            3 => x.redirected = true,
            4 => x.development = true,
            5 => x.force_reload = true,
            6 => x.private_or_share = true,
            7 => x.method = "HEAD".into(),
            _ => x.final_url = "https://a.example/nf/other.js".into(),
        };
        assert!(policy::exchange(&m, "", &x, 200).is_err());
    }
    let mut x = initial.clone();
    x.response_headers[0].1 = "text/html".into();
    let (u, _, h) = policy::exchange(&m, "", &x, 200).unwrap();
    assert!(policy::metadata(&m, &u, &h, "").is_err());
    let mut x = initial.clone();
    x.response_headers[1].1 = "max-age=31536000".into();
    let (u, _, h) = policy::exchange(&m, "", &x, 200).unwrap();
    assert!(policy::metadata(&m, &u, &h, "").is_err());
    let mut x = initial;
    x.request_headers
        .push(("Accept-Encoding".into(), "identity".into()));
    x.response_headers
        .push(("Vary".into(), "Accept-Encoding".into()));
    assert!(policy::exchange(&m, "", &x, 200).is_err());
    let (u, _, h) = policy::exchange(&m, "identity", &x, 200).unwrap();
    assert_eq!(
        policy::metadata(&m, &u, &h, "identity")
            .unwrap()
            .0
            .variant
            .as_deref(),
        Some("identity")
    );
}
#[test]
fn real_html_first_base_inert_content_and_issuer_relative_discovery() {
    let m = policy::mount("https://a.example/app/").unwrap();
    let text = r#"<!doctype html><head><!-- <base href='/bad/'> --><template><base href='/bad/'><script src='ghost.js'></script></template><base href='dist/'><base href='/other/'><link rel='stylesheet' href='css/s.css'></head><body><div id='root'></div><script>const text=\"<script src='ghost.js'>\";</script><script type='module' src='js/main.js'></script>"#;
    let text = text.replace("\\\"", "\"");
    let d = crate::discovery::discover(&m, &m, Kind::Entry, &text).unwrap();
    assert_eq!(d.base, "https://a.example/app/dist/");
    assert_eq!(d.references.len(), 2);
    assert!(d.references.iter().all(|r| r.required));
    let js = policy::resolve(&m, &m, "dist/js/main.js").unwrap();
    let d=crate::discovery::discover(&m,&js,Kind::Script,r#"/*import './bad.js'*/ import x from './static.js';const s="import('./also-bad.js')";const re=/import\('.fake.js'\)/;import('./lazy.js');import('./prefix' + name);new Worker(new URL('../w.js',import.meta.url));"#).unwrap();
    let refs: BTreeSet<_> = d
        .references
        .iter()
        .map(|r| (r.url.as_str(), r.required))
        .collect();
    assert_eq!(
        refs,
        BTreeSet::from([
            ("https://a.example/app/dist/js/static.js", true),
            ("https://a.example/app/dist/js/lazy.js", false),
            ("https://a.example/app/dist/w.js", false)
        ])
    );
    assert!(d.has_uncovered);
    let css = policy::resolve(&m, &m, "dist/css/a.css").unwrap();
    let d=crate::discovery::discover(&m,&css,Kind::Style,r#"/* url('no.png') */ @import '../nested/theme.css';a{background:url(../img/x.png); content:"url(bad.png)"}"#).unwrap();
    assert_eq!(d.references.len(), 2);
    assert!(d
        .references
        .iter()
        .any(|r| r.url == "https://a.example/app/dist/nested/theme.css" && r.required));
    assert!(d
        .references
        .iter()
        .any(|r| r.url == "https://a.example/app/dist/img/x.png" && !r.required));
    for html in [
        "<p>Starting...</p>",
        "<base href='https://evil.invalid/'><script src='ok.js'></script>",
        "<meta http-equiv='refresh' content='0'><script src='ok.js'></script>",
        "<script src='/@vite/client'></script>",
    ] {
        assert!(crate::discovery::discover(&m, &m, Kind::Entry, html).is_err());
    }
}
#[test]
fn dispatch_has_an_owner_limits_coalescing_and_real_cancellation() {
    let t = tempfile::tempdir().unwrap();
    let mut s = AssetStore::open(t.path()).unwrap();
    let a = s.begin("a", "https://a.example/nf/", "").unwrap();
    let b = s.begin("b", "https://a.example/nf/", "").unwrap();
    let c = s.begin("c", "https://a.example/nf/", "").unwrap();
    let gate = s.scheduler();
    let url = "https://a.example/nf/app.js";
    let second = "https://a.example/nf/app2.js";
    assert!(matches!(
        gate.claim(&a, url, RequestOwner::NativeExclusive).unwrap(),
        Turn::OriginalNetwork
    ));
    gate.set_network(NetworkConditions {
        connected: true,
        ..Default::default()
    });
    for who in [RequestOwner::Unknown, RequestOwner::OriginalWeb] {
        assert!(matches!(
            gate.claim(&a, url, who).unwrap(),
            Turn::OriginalNetwork
        ));
    }
    let Turn::Leader(one) = gate.claim(&a, url, RequestOwner::NativeExclusive).unwrap() else {
        panic!()
    };
    let Turn::Joined(dup) = gate.claim(&a, url, RequestOwner::NativeExclusive).unwrap() else {
        panic!()
    };
    let two = gate
        .claim(&a, second, RequestOwner::NativeExclusive)
        .unwrap();
    assert!(matches!(two, Turn::Leader(_)));
    assert!(matches!(
        gate.claim(
            &a,
            "https://a.example/nf/a3.js",
            RequestOwner::NativeExclusive
        )
        .unwrap(),
        Turn::AtCapacity
    ));
    let three = gate.claim(&b, url, RequestOwner::NativeExclusive).unwrap();
    let four = gate
        .claim(&b, second, RequestOwner::NativeExclusive)
        .unwrap();
    assert!(matches!(
        (&three, &four),
        (Turn::Leader(_), Turn::Leader(_))
    ));
    assert!(matches!(
        gate.claim(&c, url, RequestOwner::NativeExclusive).unwrap(),
        Turn::AtCapacity
    ));
    let cancel = one.cancellation();
    let worker = std::thread::spawn(move || dup.wait());
    gate.set_network(NetworkConditions {
        connected: true,
        metered: true,
        paused: false,
    });
    assert!(cancel.check().is_err());
    assert!(!worker.join().unwrap());
    gate.set_network(NetworkConditions {
        connected: true,
        ..Default::default()
    });
    let Turn::Leader(retry) = gate.claim(&a, url, RequestOwner::NativeExclusive).unwrap() else {
        panic!()
    };
    drop(one);
    let Turn::Joined(still) = gate.claim(&a, url, RequestOwner::NativeExclusive).unwrap() else {
        panic!()
    };
    retry.finish(true);
    assert!(still.wait());
}
#[test]
fn stale_candidates_cannot_restart_downloads_after_clear_or_replacement() {
    let t = tempfile::tempdir().unwrap();
    let mut s = AssetStore::open(t.path()).unwrap();
    let old = s.begin("a", "https://a.example/nf/", "").unwrap();
    let gate = s.scheduler();
    gate.set_network(NetworkConditions {
        connected: true,
        ..Default::default()
    });
    let new = s.begin("a", "https://a.example/nf/", "").unwrap();
    assert!(matches!(
        gate.claim(&old, URL, RequestOwner::NativeExclusive)
            .unwrap(),
        Turn::OriginalNetwork
    ));
    s.abort(&old).unwrap();
    let Turn::Leader(active) = gate
        .claim(&new, URL, RequestOwner::NativeExclusive)
        .unwrap()
    else {
        panic!()
    };
    s.clear("a").unwrap();
    assert!(active.cancellation().check().is_err());
    assert!(matches!(
        gate.claim(&new, URL, RequestOwner::NativeExclusive)
            .unwrap(),
        Turn::OriginalNetwork
    ));
}

#[test]
fn sqlite_full_rolls_back_blob_and_recovers_previous_current() {
    let t = tempfile::tempdir().unwrap();
    let mut s = AssetStore::open(t.path()).unwrap();
    let entry = "https://a.example/nf/";
    let js = "https://a.example/nf/main.js";
    let b = s.begin("a", entry, "").unwrap();
    let mut html = exchange(entry);
    html.response_headers[0].1 = "text/html".into();
    s.stage(
        &b,
        &html,
        b"<div id='root'></div><script src='main.js'></script>".as_slice(),
        &Default::default(),
    )
    .unwrap();
    s.stage(
        &b,
        &exchange(js),
        b"export default 42;".as_slice(),
        &Default::default(),
    )
    .unwrap();
    let p = s.publish(&b, &Default::default()).unwrap();
    let lease = s.pin("a", "pane").unwrap();
    let candidate = s.begin("a", entry, "").unwrap();
    let pages: u32 =
        s.db.query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
    s.db.pragma_update(None, "max_page_count", pages).unwrap();
    let mut r = exchange("https://a.example/nf/large.wasm");
    r.response_headers[0].1 = "application/wasm".into();
    let large = vec![7u8; 1024 * 1024];
    let err = s
        .stage(&candidate, &r, large.as_slice(), &Default::default())
        .unwrap_err();
    assert!(
        matches!(&err,Error::Storage(rusqlite::Error::SqliteFailure(e,_)) if e.extended_code==rusqlite::ffi::SQLITE_FULL),
        "{err:?}"
    );
    drop(s);
    let s = AssetStore::open(t.path()).unwrap();
    assert_eq!(s.usage("a").unwrap()["current"], p.fingerprint);
    assert_eq!(s.usage("a").unwrap()["globalBlobs"], 2);
    assert_eq!(
        s.inspect(&lease, js).unwrap().unwrap().bytes,
        b"export default 42;"
    );
}
#[test]
fn cache_directives_in_quoted_values_cannot_establish_public_eligibility() {
    let m = policy::mount("https://a.example/nf/").unwrap();
    let mut x = exchange(URL);
    x.response_headers[1].1 = "ext=\"one, public, two\"".into();
    assert!(policy::exchange(&m, "", &x, 200).is_err());
}
