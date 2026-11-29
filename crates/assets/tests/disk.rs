use connector_assets::*;
use std::{
    io::{self, Read},
    path::Path,
    process::Command,
};
const A: &str = "https://fixture.invalid/a/";
const B: &str = "https://fixture.invalid/b/";
const ENTRY:&[u8]=br#"<!doctype html><html><head><base href="static/"></head><body><div id="root"></div><script type="module" src="app.js"></script></body></html>"#;
const V1: &[u8] = b"export const version=1;";
const V2: &[u8] = b"export const version=2;";
fn x(url: &str, mime: &str, immutable: bool) -> Exchange {
    Exchange {
        requested_url: url.into(),
        final_url: url.into(),
        method: "GET".into(),
        tls_verified: true,
        credentials_omitted: true,
        status: 200,
        response_headers: vec![
            ("content-type".into(), mime.into()),
            (
                "cache-control".into(),
                if immutable {
                    "public, immutable, max-age=3600"
                } else {
                    "public, no-cache"
                }
                .into(),
            ),
            ("etag".into(), "\"test-etag\"".into()),
        ],
        ..Default::default()
    }
}
fn js_url(m: &str) -> String {
    format!("{m}static/app.js")
}
fn put(s: &mut AssetStore, id: &str, m: &str, body: &[u8], csp: &str) -> Published {
    let b = s.begin(id, m, "").unwrap();
    let mut html = x(m, "text/html", false);
    html.response_headers
        .push(("content-security-policy".into(), csp.into()));
    s.stage(&b, &html, ENTRY, &Default::default()).unwrap();
    s.stage(
        &b,
        &x(&js_url(m), "text/javascript", true),
        body,
        &Default::default(),
    )
    .unwrap();
    s.publish(&b, &Default::default()).unwrap()
}
fn drain(s: &mut AssetStore) {
    for _ in 0..128 {
        if !s.gc().unwrap().more {
            return;
        }
    }
    panic!("garbage collection did not terminate");
}
#[test]
fn independent_validation_cross_instance_dedup_old_pins_and_bounded_gc() {
    let t = tempfile::tempdir().unwrap();
    let mut s = AssetStore::open_with_limits(
        t.path(),
        Limits {
            gc_steps: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(AssetStore::open(t.path()).is_err());
    let first = put(&mut s, "a", A, V1, "default-src 'self'");
    let old = s.pin("a", "old").unwrap();
    let b = s.begin("b", B, "").unwrap();
    assert_eq!(s.validation(&b, &js_url(B)).unwrap(), Validation::Get);
    assert!(s
        .stage_immutable(&b, &js_url(B), &Default::default())
        .is_err());
    s.abort(&b).unwrap();
    put(&mut s, "b", B, V1, "default-src 'self'");
    assert_eq!(s.usage("a").unwrap()["globalBlobs"], 3);
    assert_eq!(
        s.usage("a").unwrap()["globalBlobBytes"],
        (ENTRY.len() * 2 + V1.len()) as u64
    );
    let changed = put(&mut s, "a", A, V2, "default-src 'self'");
    assert_ne!(first.fingerprint, changed.fingerprint);
    assert_eq!(s.inspect(&old, &js_url(A)).unwrap().unwrap().bytes, V1);
    let new = s.pin("a", "new").unwrap();
    assert_eq!(s.inspect(&new, &js_url(A)).unwrap().unwrap().bytes, V2);
    let headers = put(&mut s, "a", A, V2, "default-src 'none'");
    assert_ne!(changed.fingerprint, headers.fingerprint);
    assert_eq!(s.usage("a").unwrap()["nativeReplacement"], false);
    let rollback = put(&mut s, "a", A, V1, "default-src 'self'");
    assert_eq!(first.fingerprint, rollback.fingerprint);
    s.command("a", "clear").unwrap();
    assert!(s.usage("a").unwrap()["current"].is_null());
    assert!(s.usage("b").unwrap()["current"].is_string());
    drain(&mut s);
    assert_eq!(s.inspect(&new, &js_url(A)).unwrap().unwrap().bytes, V2);
    drop(s);
    let mut s = AssetStore::open(t.path()).unwrap();
    let restored = s.restore_pin("a", "old").unwrap();
    assert_eq!(s.inspect(&restored, &js_url(A)).unwrap().unwrap().bytes, V1);
    assert!(s.release(&old).unwrap());
    assert!(!s.release(&restored).unwrap());
    assert!(s.release(&new).unwrap());
    drain(&mut s);
    assert_eq!(s.usage("b").unwrap()["globalBlobs"], 2);
    s.clear("b").unwrap();
    drain(&mut s);
    assert_eq!(s.usage("b").unwrap()["globalBlobBytes"], 0);
    assert!(s.command("../b", "usage").is_err());
    assert!(s.command("b", "remove-account").is_err());
}
#[test]
fn failed_rebuild_does_not_expose_half_a_version_and_fixed_names_revalidate() {
    let t = tempfile::tempdir().unwrap();
    let mut s = AssetStore::open(t.path()).unwrap();
    let p = put(&mut s, "a", A, V1, "default-src 'self'");
    let old = s.pin("a", "pane").unwrap();
    let b = s.begin("a", A, "").unwrap();
    assert!(matches!(
        s.validation(&b, A).unwrap(),
        Validation::Conditional {
            header: "If-None-Match",
            ..
        }
    ));
    assert!(matches!(
        s.validation(&b, &js_url(A)).unwrap(),
        Validation::Conditional { .. }
    ));
    let mut wrong = Exchange {
        status: 304,
        response_headers: vec![],
        ..x(A, "text/html", false)
    };
    assert!(s.stage_304(&b, &wrong, &Default::default()).is_err());
    wrong
        .request_headers
        .push(("If-None-Match".into(), "\"wrong\"".into()));
    assert!(s.stage_304(&b, &wrong, &Default::default()).is_err());
    wrong.request_headers[0].1 = "\"test-etag\"".into();
    wrong
        .response_headers
        .push(("Content-Security-Policy".into(), "default-src *".into()));
    assert!(s.stage_304(&b, &wrong, &Default::default()).is_err());
    wrong.response_headers.clear();
    s.stage_304(&b, &wrong, &Default::default()).unwrap();
    assert!(s.publish(&b, &Default::default()).is_err());
    assert_eq!(s.usage("a").unwrap()["current"], p.fingerprint);
    let login = x(&js_url(A), "text/html", true);
    assert!(s
        .stage(
            &b,
            &login,
            b"<h1>Loading</h1>".as_slice(),
            &Default::default()
        )
        .is_err());
    let mut stale = x(&js_url(A), "text/javascript", true);
    stale.status = 503;
    assert!(s.stage(&b, &stale, V2, &Default::default()).is_err());
    s.stage(
        &b,
        &x(&js_url(A), "text/javascript", true),
        V2,
        &Default::default(),
    )
    .unwrap();
    let updated = s.publish(&b, &Default::default()).unwrap();
    assert_ne!(updated.fingerprint, p.fingerprint);
    assert_eq!(s.inspect(&old, &js_url(A)).unwrap().unwrap().bytes, V1);
    let replacement = s.pin("a", "pane").unwrap();
    assert!(!s.release(&old).unwrap());
    assert!(s.inspect(&old, &js_url(A)).unwrap().is_none());
    s.set_enabled("a", false).unwrap();
    assert!(s.inspect(&replacement, &js_url(A)).unwrap().is_none());
    assert!(s.begin("a", A, "").is_err());
    s.set_enabled("a", true).unwrap();
    s.request_rebuild("a").unwrap();
    let b = s.begin("a", A, "").unwrap();
    assert_eq!(s.validation(&b, A).unwrap(), Validation::Get);
    assert_eq!(s.usage("a").unwrap()["current"], updated.fingerprint);
}
struct NoRead;
impl Read for NoRead {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("body was read before policy/size validation")
    }
}
struct BreakAfter {
    token: Cancellation,
    reads: u32,
    cancel: bool,
}
impl Read for BreakAfter {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        assert!(b.len() <= 32 * 1024);
        self.reads += 1;
        if self.reads == 2 {
            if self.cancel {
                self.token.cancel();
            } else {
                return Err(io::Error::other("transport disconnected"));
            }
        }
        b[..8].copy_from_slice(b"const a;");
        Ok(8)
    }
}
#[test]
fn stream_refusal_cancel_limit_and_disk_full_preserve_current() {
    let t = tempfile::tempdir().unwrap();
    let mut s = AssetStore::open_with_limits(
        t.path(),
        Limits {
            item_bytes: 256,
            generation_bytes: 512,
            global_bytes: 1024,
            ..Default::default()
        },
    )
    .unwrap();
    let p = put(&mut s, "a", A, V1, "default-src 'self'");
    let b = s.begin("a", A, "").unwrap();
    let mut r = x(&js_url(A), "text/javascript", true);
    r.response_headers
        .push(("Content-Length".into(), "257".into()));
    assert!(matches!(
        s.stage(&b, &r, NoRead, &Default::default()),
        Err(Error::Budget)
    ));
    r.response_headers.pop();
    r.credentials_omitted = false;
    assert!(s.stage(&b, &r, NoRead, &Default::default()).is_err());
    r.credentials_omitted = true;
    for cancel in [true, false] {
        let token = Cancellation::default();
        let data = BreakAfter {
            token: token.clone(),
            cancel,
            reads: 0,
        };
        let err = s.stage(&b, &r, data, &token).unwrap_err();
        if cancel {
            assert!(matches!(err, Error::Cancelled))
        } else {
            assert!(matches!(err, Error::Io(_)))
        };
    }
    assert!(matches!(
        s.stage(&b, &r, io::repeat(b'a'), &Default::default()),
        Err(Error::Budget)
    ));
    r.response_headers
        .push(("content-length".into(), "250".into()));
    assert!(s.stage(&b, &r, V2, &Default::default()).is_err());
    assert_eq!(s.usage("a").unwrap()["globalBlobs"], 2);
    assert_eq!(s.usage("a").unwrap()["current"], p.fingerprint);
    s.abort(&b).unwrap();
    drop(s);
    let mut s = AssetStore::open(t.path()).unwrap();
    let b = s.begin("a", A, "").unwrap();
    s.stage(&b, &x(A, "text/html", false), ENTRY, &Default::default())
        .unwrap();
    s.stage(
        &b,
        &x(&js_url(A), "text/javascript", true),
        V2,
        &Default::default(),
    )
    .unwrap();
    // A real transaction abort at the final pointer update; SQLITE_FULL is
    // separately tested on the writing connection using max_page_count.
    let db = rusqlite::Connection::open(t.path().join("public-assets.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER stop_switch BEFORE UPDATE OF current ON servers BEGIN SELECT RAISE(ABORT,'write failed'); END;").unwrap();
    assert!(s.publish(&b, &Default::default()).is_err());
    drop(db);
    drop(s);
    let s = AssetStore::open(t.path()).unwrap();
    assert_eq!(s.usage("a").unwrap()["current"], p.fingerprint);
    assert_eq!(s.usage("a").unwrap()["globalBlobs"], 2);
}
#[test]
fn killed_process_staging_and_damaged_blob_recover_without_mixed_bytes() {
    if let Some(dir) = std::env::var_os("NF_ASSET_TEST_CHILD") {
        let mut s = AssetStore::open(Path::new(&dir)).unwrap();
        let b = s.begin("a", A, "").unwrap();
        s.stage(
            &b,
            &x(&js_url(A), "text/javascript", true),
            V2,
            &Default::default(),
        )
        .unwrap();
        std::process::exit(71);
    }
    let t = tempfile::tempdir().unwrap();
    let p = {
        let mut s = AssetStore::open(t.path()).unwrap();
        let p = put(&mut s, "a", A, V1, "default-src 'self'");
        s.pin("a", "old").unwrap();
        p
    };
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "killed_process_staging_and_damaged_blob_recover_without_mixed_bytes",
        ])
        .env("NF_ASSET_TEST_CHILD", t.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(71));
    let mut s = AssetStore::open(t.path()).unwrap();
    assert_eq!(s.usage("a").unwrap()["current"], p.fingerprint);
    assert_eq!(s.usage("a").unwrap()["globalBlobs"], 2);
    let old = s.restore_pin("a", "old").unwrap();
    assert_eq!(s.inspect(&old, &js_url(A)).unwrap().unwrap().bytes, V1);
    let db = rusqlite::Connection::open(t.path().join("public-assets.sqlite3")).unwrap();
    db.execute("UPDATE blobs SET bytes=zeroblob(size) WHERE scope=''", [])
        .unwrap();
    drop(db);
    assert!(s.inspect(&old, &js_url(A)).unwrap().is_none());
    let b = s.begin("a", A, "").unwrap();
    assert_eq!(s.validation(&b, &js_url(A)).unwrap(), Validation::Get);
    let r = s.stage(
        &b,
        &x(&js_url(A), "text/javascript", true),
        V1,
        &Default::default(),
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(s.inspect(&old, &js_url(A)).unwrap().unwrap().bytes, V1);
}

#[test]
fn settings_before_any_asset_and_forgetting_one_instance_are_isolated() {
    let t = tempfile::tempdir().unwrap();
    let mut s = AssetStore::open(t.path()).unwrap();
    assert_eq!(s.command("a", "disable").unwrap()["enabled"], false);
    assert!(s.begin("a", A, "").is_err());
    drop(s);
    let mut s = AssetStore::open(t.path()).unwrap();
    assert!(!s.usage("a").unwrap()["enabled"].as_bool().unwrap());
    s.command("a", "enable").unwrap();
    s.command("a", "rebuild").unwrap();
    put(&mut s, "a", A, V1, "default-src 'self'");
    put(&mut s, "b", B, V1, "default-src 'self'");
    let p = s.pin("a", "old").unwrap();
    let q = s.pin("b", "live").unwrap();
    s.forget_server("a").unwrap();
    s.forget_server("a").unwrap();
    s.forget_server("unknown").unwrap();
    assert!(s.restore_pin("a", "old").is_err());
    assert!(s.inspect(&p, &js_url(A)).unwrap().is_none());
    assert_eq!(s.inspect(&q, &js_url(B)).unwrap().unwrap().bytes, V1);
    assert_eq!(s.usage("a").unwrap()["referencedBytes"], 0);
    assert_eq!(s.usage("b").unwrap()["globalBlobs"], 2);
    assert!(s.begin("a", "https://new.example/app/", "").is_ok());
}

#[test]
fn fresh_content_named_bytes_can_be_reused_but_not_by_an_unvisited_instance() {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let t = tempfile::tempdir().unwrap();
    let mut s = AssetStore::open(t.path()).unwrap();
    let c = Cancellation::default();
    let mut digest = String::new();
    for b in Sha256::digest(V1) {
        write!(&mut digest, "{b:02x}").unwrap();
    }
    let name = format!("app.{digest}.js");
    let url = format!("{A}{name}");
    let html = format!("<div id='root'></div><script src='{name}'></script>");
    let b = s.begin("a", A, "").unwrap();
    s.stage(&b, &x(A, "text/html", false), html.as_bytes(), &c)
        .unwrap();
    let mut js = x(&url, "text/javascript", true);
    js.response_headers.push((
        "Date".into(),
        httpdate::fmt_http_date(std::time::SystemTime::now()),
    ));
    s.stage(&b, &js, V1, &c).unwrap();
    let original = s.publish(&b, &c).unwrap();
    let b = s.begin("a", A, "").unwrap();
    assert_eq!(
        s.validation(&b, &url).unwrap(),
        Validation::VerifiedImmutable
    );
    s.stage_immutable(&b, &url, &c).unwrap();
    s.stage(&b, &x(A, "text/html", false), html.as_bytes(), &c)
        .unwrap();
    assert_eq!(s.publish(&b, &c).unwrap().fingerprint, original.fingerprint);
    let other = s.begin("other", A, "").unwrap();
    assert_eq!(s.validation(&other, &url).unwrap(), Validation::Get);
    assert!(s.stage_immutable(&other, &url, &c).is_err());
    s.request_rebuild("a").unwrap();
    let b = s.begin("a", A, "").unwrap();
    assert_eq!(s.validation(&b, &url).unwrap(), Validation::Get);
}
