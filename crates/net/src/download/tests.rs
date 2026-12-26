use super::*;
use std::{
    io::{BufRead, BufReader},
    net::TcpListener,
    sync::Mutex,
    thread,
};
const TOKEN: &str = "synthetic_12345678";
const HEAD: &str = "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=report.bin; filename*=UTF-8''%E6%96%87.bin\r\n";

#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);
impl Write for Output {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn run(response: String, cancel: bool) -> (Option<Option<u64>>, Vec<u8>, Result<(), NetError>) {
    run_route(response, cancel, false)
}

fn run_route(
    response: String,
    cancel: bool,
    via_proxy: bool,
) -> (Option<Option<u64>>, Vec<u8>, Result<(), NetError>) {
    let (meta, bytes, result) = run_download(
        &format!("api/fs/download?ticket={TOKEN}"),
        response,
        cancel,
        via_proxy,
    );
    (meta.map(|meta| meta.total), bytes, result)
}

fn run_download(
    relative: &str,
    response: String,
    cancel: bool,
    via_proxy: bool,
) -> (Option<TicketMetadata>, Vec<u8>, Result<(), NetError>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mount = if via_proxy {
        "http://127.0.0.1:1/nf/".to_owned()
    } else {
        format!("http://{addr}/nf/")
    };
    let target = if via_proxy {
        mount.clone()
    } else {
        "/nf/".to_owned()
    };
    let ticket = Ticket::parse_download(&mount, &format!("{mount}{relative}")).unwrap();
    let relative = relative.to_owned();
    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut rd = BufReader::new(&stream);
        let mut line = String::new();
        rd.read_line(&mut line).unwrap();
        assert_eq!(line, format!("GET {target}{relative} HTTP/1.1\r\n"));
        let mut authenticated = false;
        let mut identity = false;
        let mut no_store = false;
        let mut close = false;
        loop {
            line.clear();
            assert!(rd.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let h = line.to_ascii_lowercase();
            assert!(!["cookie:", "authorization:", "referer:", "range:"]
                .iter()
                .any(|v| h.starts_with(v)));
            if h.starts_with("proxy-authorization:") {
                assert!(via_proxy && !authenticated);
                assert_eq!(
                    line.trim_end().split_once(": ").unwrap().1,
                    "Basic Zml4dHVyZTpmaXh0dXJl"
                );
                authenticated = true;
            }
            if h.starts_with("accept-encoding:") {
                assert!(!identity);
                assert_eq!(h.trim_end(), "accept-encoding: identity");
                identity = true;
            }
            if h.starts_with("cache-control:") {
                assert!(!no_store);
                assert_eq!(h.trim_end(), "cache-control: no-store");
                no_store = true;
            }
            if h.starts_with("connection:") {
                assert!(!close);
                assert_eq!(h.trim_end(), "connection: close");
                close = true;
            }
        }
        assert_eq!(authenticated, via_proxy);
        assert!(identity && no_store && close);
        drop(rd);
        stream.write_all(response.as_bytes()).unwrap();
        drop(stream);
        listener
    });
    let reader = if via_proxy {
        let route = ProxyConfig::Http {
            host: addr.ip().to_string(),
            port: addr.port(),
        };
        let credentials = ProxyCredentials::new("fixture".into(), "fixture".into()).unwrap();
        ticket.start_with_credentials(route, Some(credentials))
    } else {
        ticket.start(ProxyConfig::default())
    }
    .unwrap();
    let mut seen = None;
    let sink = Output::default();
    let result = loop {
        match reader.wait(Duration::from_secs(5)).unwrap().unwrap() {
            TicketEvent::Headers(meta, ready) => {
                assert!(seen.is_none());
                assert!(meta.filename.as_deref().is_none_or(safe_filename));
                assert!(sink.0.lock().unwrap().is_empty());
                seen = Some(meta);
                if cancel {
                    reader.cancel();
                    drop(ready);
                } else {
                    ready.accept(sink.clone()).unwrap();
                }
            }
            TicketEvent::End(r) => break r,
        }
    };
    let listener = peer.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "download request was repeated"
    );
    let bytes = sink.0.lock().unwrap().clone();
    assert_eq!(reader.received(), bytes.len() as u64);
    (seen, bytes, result)
}

#[test]
fn one_ticket_request_uses_the_active_http_proxy_credentials() {
    let (total, bytes, result) = run_route(
        format!("HTTP/1.1 200 OK\r\n{HEAD}Content-Length: 3\r\n\r\nabc"),
        false,
        true,
    );
    assert_eq!(result, Ok(()));
    assert_eq!(total, Some(Some(3)));
    assert_eq!(bytes, b"abc");
}
#[test]
fn one_request_streams_chunked_known_and_empty_bodies() {
    for (framing, body, expected) in [
        ("Transfer-Encoding: chunked", "3\r\nabc\r\n0\r\n\r\n", None),
        ("Content-Length: 3", "abc", Some(3)),
        ("Content-Length: 0", "", Some(0)),
    ] {
        let (total, bytes, result) = run(
            format!("HTTP/1.1 200 OK\r\n{HEAD}{framing}\r\n\r\n{body}"),
            false,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(total, Some(expected));
        assert_eq!(
            bytes,
            if body.is_empty() {
                &b""[..]
            } else {
                &b"abc"[..]
            }
        );
    }
}

#[test]
fn interruption_cancellation_and_redirect_never_retry() {
    let r = run(format!("HTTP/1.1 200 OK\r\n{HEAD}\r\nearly close"), false);
    assert!(r.0.is_none() && r.1.is_empty() && r.2.is_err());
    let r = run(
        format!("HTTP/1.1 200 OK\r\n{HEAD}Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n"),
        false,
    );
    assert!(r.2.is_err());
    let r = run(
        format!("HTTP/1.1 200 OK\r\n{HEAD}Content-Length: 4\r\n\r\nabc"),
        false,
    );
    assert!(r.2.is_err());
    let r = run(
        format!("HTTP/1.1 200 OK\r\n{HEAD}Content-Length: 3\r\n\r\nabc"),
        true,
    );
    assert_eq!(r.2, Err(NetError::Cancelled));
    assert!(r.1.is_empty());
    let r = run(
        "HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n".into(),
        false,
    );
    assert_eq!(r.2, Err(NetError::Redirect));
    assert!(r.0.is_none());
}

#[test]
fn errors_inline_content_and_partial_files_never_offer_a_sink() {
    for (status,headers) in [("403 Forbidden",HEAD),("206 Partial Content",HEAD),("200 OK","Content-Type: text/html\r\nContent-Disposition: attachment\r\n"),("200 OK","Content-Type: application/zip\r\nContent-Disposition: inline\r\n"),("200 OK","Content-Type: application/zip\r\nContent-Disposition: attachment\r\nContent-Range: bytes 1-3/9\r\n")] {
        let (meta,bytes,r)=run(format!("HTTP/1.1 {status}\r\n{headers}Content-Length: 3\r\n\r\nbad"),false);
        assert!(meta.is_none() && bytes.is_empty() && r.is_err());
    }
}

#[test]
fn public_files_are_a_separate_closed_contract() {
    let mount = "https://nf.invalid/base/";
    let file = Ticket::public_file(mount, &format!("{mount}public/test.MD")).unwrap();
    assert_eq!(file.path.as_str(), "public/test.MD");
    assert!(matches!(file.source, Source::PublicFile("text/markdown")));
    assert_eq!(file.kind(), DownloadKind::PublicFile);
    assert!(Ticket::parse(mount, &format!("{mount}public/test.MD")).is_none());
    for route in [
        "../test.md",
        "a//test.md",
        "x%2ftest.md",
        "test.md?ticket=123",
        "test.md#f",
        "index.html",
        "api/auth/me",
        ".hidden.pdf",
    ] {
        assert!(Ticket::public_file(mount, &format!("{mount}{route}")).is_none());
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
    headers.insert(header::CONTENT_LENGTH, "3".parse().unwrap());
    assert_eq!(
        metadata(200, &headers, &file.source).unwrap().total,
        Some(3)
    );
    assert!(metadata(200, &headers, &Source::FsTicket).is_err());
    assert!(metadata(302, &headers, &file.source).is_err());
    headers.insert(header::CONTENT_TYPE, "text/html".parse().unwrap());
    assert!(metadata(200, &headers, &file.source).is_err());
    headers.insert(
        header::CONTENT_TYPE,
        "application/octet-stream".parse().unwrap(),
    );
    assert!(metadata(200, &headers, &Source::FsTicket).is_err());
    assert!(metadata(200, &headers, &file.source).is_ok());
    headers.insert(header::CONTENT_RANGE, "bytes 1-3/4".parse().unwrap());
    assert!(metadata(200, &headers, &file.source).is_err());
}

#[test]
fn only_literal_approved_mount_and_ticket_routes_are_eligible() {
    let m = "https://nf.invalid/base/";
    for r in ["api/fs/download", "api/storage/export/download"] {
        assert!(Ticket::parse(m, &format!("{m}{r}?ticket={TOKEN}")).is_some());
    }
    for r in [
        "/base/api/fs/download",
        "../base/api/fs/download",
        "api/fs/../fs/download",
        "api/fs/%64ownload",
        "api/auth/me",
        "api/fs/download?path=/tmp&x=",
    ] {
        assert!(Ticket::parse(m, &format!("{m}{r}?ticket={TOKEN}")).is_none());
    }
    assert!(Ticket::parse(
        m,
        &format!("https://elsewhere.invalid/base/api/fs/download?ticket={TOKEN}")
    )
    .is_none());
    assert!(Ticket::parse(m, &format!("{m}api/fs/download?ticket={TOKEN}#private")).is_none());
    assert_eq!(
        decode_name("UTF-8''%E6%96%87.bin").as_deref(),
        Some("\u{6587}.bin")
    );
}

#[test]
fn all_download_classes_use_one_public_classifier() {
    let mount = "https://nf.invalid/base/";
    for (route, kind) in [
        (
            format!("api/fs/download?ticket={TOKEN}"),
            DownloadKind::FsTicket,
        ),
        (
            format!("api/storage/export/download?ticket={TOKEN}"),
            DownloadKind::ExportTicket,
        ),
        ("api/shares/A_z-09".to_owned(), DownloadKind::Share),
        ("public/report.pdf".to_owned(), DownloadKind::PublicFile),
    ] {
        let raw = format!("{mount}{route}");
        let parsed = Ticket::parse_download(mount, &raw).unwrap();
        assert_eq!(parsed.path.as_str(), route);
        assert_eq!(parsed.kind(), kind);
        assert_eq!(DownloadKind::parse(mount, &raw), Some(kind));
        assert_eq!(
            Ticket::parse(mount, &raw).is_some(),
            kind != DownloadKind::PublicFile
        );
        assert_eq!(
            Ticket::public_file(mount, &raw).is_some(),
            kind == DownloadKind::PublicFile
        );
    }
}

#[test]
fn shares_are_exactly_one_literal_segment_in_the_selected_mount() {
    let mount = "https://nf.invalid/base/";
    for id in ["a".to_owned(), "_".to_owned(), "A-z_09".repeat(21) + "xy"] {
        assert!(id.len() <= 128);
        assert_eq!(
            DownloadKind::parse(mount, &format!("{mount}api/shares/{id}")),
            Some(DownloadKind::Share),
        );
    }
    for route in [
        "api/shares",
        "api/shares/",
        "api/shares/id/",
        "api/shares/id/preview",
        "api/shares/id/preview.pdf",
        "api/shares/id/download",
        "api/shares/id.pdf",
        "api/shares/id?",
        "api/shares/id?download=1",
        "api/shares/id?ticket=synthetic_12345678",
        "api/shares/id#",
        "api/shares/id#preview",
        "api/shares/.",
        "api/shares/..",
        "api/shares/%69d",
        "api/shares/id%2fpreview",
        "api/shares/id\\preview",
        "api/shares/i d",
        "api/shares/i\td",
        "api/shares/分享",
        "api/shares//id",
        "api/shares/../id",
        "api//shares/id",
        "api/SHARES/id",
        "api/%73hares/id",
        "api/preview/id.pdf",
        "api/auth/me.json",
        "api/fs/download.pdf",
        "API/shares/id.pdf",
        "Api/shares/id/preview.pdf",
        "preview/api/shares/id",
    ] {
        let raw = format!("{mount}{route}");
        assert!(Ticket::parse(mount, &raw).is_none(), "{route}");
        assert!(Ticket::parse_download(mount, &raw).is_none(), "{route}");
        assert!(DownloadKind::parse(mount, &raw).is_none(), "{route}");
    }
    assert!(
        DownloadKind::parse(mount, &format!("{mount}api/shares/{}", "a".repeat(129))).is_none()
    );
    for raw in [
        "https://elsewhere.invalid/base/api/shares/id",
        "https://nf.invalid.evil/base/api/shares/id",
        "https://nf.invalid@elsewhere.invalid/base/api/shares/id",
        "https://nf.invalid:444/base/api/shares/id",
        "http://nf.invalid/base/api/shares/id",
        "https://nf.invalid/api/shares/id",
        "https://nf.invalid/base-other/api/shares/id",
        "https://nf.invalid/base/../base/api/shares/id",
        "https://nf.invalid/base//api/shares/id",
        "https://nf.invalid/base/sub/api/shares/id",
        "/base/api/shares/id",
        "//nf.invalid/base/api/shares/id",
    ] {
        assert!(DownloadKind::parse(mount, raw).is_none(), "{raw}");
    }
    for mount in ["https://nf.invalid/", "http://[::1]:1234/nf/"] {
        assert_eq!(
            DownloadKind::parse(mount, &format!("{mount}api/shares/id")),
            Some(DownloadKind::Share),
        );
    }
}

#[test]
fn shares_save_html_and_arbitrary_mime_attachments_without_body_sniffing() {
    for (mime, filename, body) in [
        (
            "text/html; charset=UTF-8",
            "page.html",
            "<!doctype html><script>inert()</script>",
        ),
        (
            "text/markdown",
            "notes.md",
            "# Notes\n<script>still file bytes</script>",
        ),
        (
            "image/svg+xml",
            "drawing.svg",
            "<svg>saved, never rendered</svg>",
        ),
        (
            "application/vnd.example+json",
            "report.custom",
            "{\"only\":\"bytes\"}",
        ),
        ("application/x-executable", "program", "not executed"),
    ] {
        let (meta, bytes, result) = run_download(
            "api/shares/synthetic_share-1",
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Disposition: attachment; filename={filename}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len(),
            ),
            false,
            false,
        );
        assert_eq!(result, Ok(()));
        let meta = meta.unwrap();
        assert_eq!(meta.filename.as_deref(), Some(filename));
        assert_eq!(meta.total, Some(body.len() as u64));
        assert_eq!(bytes, body.as_bytes());
    }
}

#[test]
fn all_download_classes_preserve_proxy_credentials_without_origin_headers() {
    for route in [
        format!("api/storage/export/download?ticket={TOKEN}"),
        "api/shares/synthetic_share-1".to_owned(),
        "public/report.bin".to_owned(),
    ] {
        let (meta, bytes, result) = run_download(
            &route,
            format!("HTTP/1.1 200 OK\r\n{HEAD}Content-Length: 3\r\n\r\nabc"),
            false,
            true,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(meta.unwrap().total, Some(3));
        assert_eq!(bytes, b"abc");
    }
}

#[test]
fn share_previews_errors_partial_and_ambiguous_headers_never_offer_a_sink() {
    for (status, headers) in [
        ("200 OK", "Content-Type: text/html\r\n"),
        ("200 OK", "Content-Type: text/html\r\nContent-Disposition: inline; filename=preview.html\r\n"),
        ("200 OK", "Content-Type: application/json\r\n"),
        ("200 OK", "Content-Type: application/octet-stream\r\nContent-Disposition: form-data\r\n"),
        ("200 OK", "Content-Type: not-a-mime\r\nContent-Disposition: attachment\r\n"),
        ("200 OK", "Content-Disposition: attachment\r\n"),
        ("200 OK", "Content-Type: text/html\r\nContent-Disposition: attachment\r\nContent-Disposition: inline\r\n"),
        ("200 OK", "Content-Type: text/html\r\nContent-Disposition: attachment\r\nX-NarraFork-Starting: true\r\n"),
        ("200 OK", "Content-Type: text/html\r\nContent-Disposition: attachment\r\nContent-Range: bytes 0-2/9\r\n"),
        ("200 OK", "Content-Type: text/html\r\nContent-Disposition: attachment\r\nContent-Encoding: gzip\r\n"),
        ("206 Partial Content", HEAD),
        ("302 Found", "Location: /login\r\n"),
        ("401 Unauthorized", HEAD),
        ("403 Forbidden", HEAD),
        ("404 Not Found", HEAD),
        ("410 Gone", HEAD),
        ("429 Too Many Requests", HEAD),
        ("500 Internal Server Error", HEAD),
    ] {
        let (meta, bytes, result) = run_download(
            "api/shares/synthetic_share-1",
            format!("HTTP/1.1 {status}\r\n{headers}Content-Length: 3\r\n\r\nbad"),
            false,
            false,
        );
        assert!(meta.is_none() && bytes.is_empty() && result.is_err(), "{status}: {headers}");
    }
}

#[test]
fn share_streams_require_complete_framing_and_cancellation_is_terminal() {
    let head = "Content-Type: text/html\r\nContent-Disposition: attachment; filename=page.html\r\n";
    let (meta, bytes, result) = run_download(
        "api/shares/synthetic_share-1",
        format!("HTTP/1.1 200 OK\r\n{head}Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n"),
        false,
        false,
    );
    assert_eq!(result, Ok(()));
    assert_eq!(meta.unwrap().total, None);
    assert_eq!(bytes, b"abc");
    for response in [
        format!("HTTP/1.1 200 OK\r\n{head}\r\nearly close"),
        format!("HTTP/1.1 200 OK\r\n{head}Content-Length: 4\r\n\r\nabc"),
        format!("HTTP/1.1 200 OK\r\n{head}Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n"),
    ] {
        let (_, _, result) = run_download("api/shares/synthetic_share-1", response, false, false);
        assert!(result.is_err());
    }
    let (_, bytes, result) = run_download(
        "api/shares/synthetic_share-1",
        format!("HTTP/1.1 200 OK\r\n{head}Content-Length: 3\r\n\r\nabc"),
        true,
        false,
    );
    assert_eq!(result, Err(NetError::Cancelled));
    assert!(bytes.is_empty());
}

#[test]
fn public_file_hint_comes_only_from_the_checked_path() {
    for (route, name) in [
        ("public/report.txt", Some("report.txt")),
        ("public/CON.txt", None),
    ] {
        let (meta, bytes, result) = run_download(
            route,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=untrusted.html\r\nContent-Length: 3\r\n\r\nabc".to_owned(),
            false,
            false,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(meta.unwrap().filename.as_deref(), name);
        assert_eq!(bytes, b"abc");
    }
}

#[test]
fn content_disposition_supports_extended_and_quoted_names() {
    assert_eq!(attachment_name("attachment").unwrap(), None);
    for (header, expected) in [
        ("attachment; filename=report.txt", "report.txt"),
        (
            r#"AtTaChMeNt; FILENAME = "report final.html""#,
            "report final.html",
        ),
        (
            r#"attachment; filename="report;final.txt"; size=3"#,
            "report;final.txt",
        ),
        (
            r#"attachment; ignored="a; b=c"; filename="a=b.txt""#,
            "a=b.txt",
        ),
        (
            r#"attachment; filename="notes\ name.txt""#,
            "notes name.txt",
        ),
        (
            "attachment; filename=fallback.bin; filename*=uTf-8'zh-Hans'%E6%96%87.html",
            "文.html",
        ),
        (
            "attachment; filename*=UTF-8''%E6%96%87.html; filename=fallback.bin",
            "文.html",
        ),
        ("attachment; filename*=UTF-8''a+b%20c.txt", "a+b c.txt"),
    ] {
        assert_eq!(
            attachment_name(header).unwrap().as_deref(),
            Some(expected),
            "{header}"
        );
    }
}

#[test]
fn filenames_are_safe_single_leaves_but_not_an_extension_execution_allowlist() {
    for name in [
        "report.txt",
        "文档.pdf",
        "page.html",
        "file",
        "program.exe",
        "a+b c.txt",
        "LPT10.txt",
    ] {
        assert!(safe_filename(name), "{name}");
    }
    let mut unsafe_names = vec![
        "",
        ".",
        "..",
        "../bad.txt",
        "/tmp/bad.txt",
        r"..\bad.txt",
        r"C:\bad.txt",
        "x:y.txt",
        "CON",
        "con.txt",
        "CON .txt",
        "COM0.bin",
        "com1.bin",
        "LPT².txt",
        "aux",
        "CONIN$.bin",
        "CONOUT$.bin",
        "report.txt ",
        "report.txt.",
        " leading.txt",
        ".hidden.txt",
        "a\0.txt",
        "a\rb.txt",
        "a\tb.txt",
        "rtl\u{202e}exe.txt",
        "isolate\u{2067}.txt",
        "line\u{2028}break.txt",
        "quote\".txt",
        "wild*.txt",
    ];
    let long = "a".repeat(181);
    unsafe_names.push(&long);
    for name in unsafe_names {
        assert!(!safe_filename(name), "{name:?}");
        let encoded: String = name.bytes().map(|b| format!("%{b:02X}")).collect();
        let disposition = format!("attachment; filename=safe.txt; filename*=UTF-8''{encoded}");
        assert_eq!(attachment_name(&disposition).unwrap(), None, "{name:?}");
    }
}

#[test]
fn malformed_and_duplicate_content_disposition_is_rejected() {
    for header in [
        "inline",
        "attachmentx",
        "form-data",
        "attachment, attachment",
        "attachment;",
        "attachment; filename",
        "attachment; filename=a.txt; FILENAME=b.txt",
        "attachment; filename*=UTF-8''a.txt; FILENAME*=UTF-8''b.txt",
        r#"attachment; filename="unclosed"#,
        r#"attachment; filename="a.txt"junk"#,
        r#"attachment; filename*="UTF-8''a.txt""#,
        "attachment; filename=a b.txt",
        "attachment; filename=a=b.txt",
        "attachment; filename*=ISO-8859-1''a.txt",
        "attachment; filename*=UTF-8''%",
        "attachment; filename*=UTF-8''%1",
        "attachment; filename*=UTF-8''%XX",
        "attachment; filename*=UTF-8''%FF",
        "attachment; filename*=UTF-8'bad_tag'a.txt",
        "attachment; filename*=UTF-8''path/a.txt",
        "attachment; filename=ok.txt\r\nX-Injected: yes",
        "attachment; x=1; X=2",
    ] {
        assert!(attachment_name(header).is_err(), "{header:?}");
    }
    assert!(attachment_name(&format!("attachment; filename={}", "a".repeat(2048))).is_err());
}

fn attachment_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        "application/octet-stream".parse().unwrap(),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        "attachment; filename=report.bin".parse().unwrap(),
    );
    headers.insert(header::CONTENT_LENGTH, "3".parse().unwrap());
    headers
}

#[test]
fn response_framing_is_strict_and_bounded() {
    for value in ["0".to_owned(), "3".to_owned(), LIMIT.to_string()] {
        let mut headers = attachment_headers();
        headers.insert(header::CONTENT_LENGTH, value.parse().unwrap());
        assert_eq!(response_length(&headers), Ok(Some(value.parse().unwrap())));
    }
    for value in [
        "",
        "+3",
        "-3",
        "3,3",
        "3.0",
        " 3",
        "3 ",
        "18446744073709551616",
    ] {
        let mut headers = attachment_headers();
        headers.insert(header::CONTENT_LENGTH, value.parse().unwrap());
        assert_eq!(
            response_length(&headers),
            Err(NetError::Protocol),
            "{value}"
        );
    }
    let mut headers = attachment_headers();
    headers.insert(
        header::CONTENT_LENGTH,
        (LIMIT + 1).to_string().parse().unwrap(),
    );
    assert_eq!(response_length(&headers), Err(NetError::Limit));
    headers.remove(header::CONTENT_LENGTH);
    assert_eq!(response_length(&headers), Err(NetError::Protocol));
    for value in ["chunked", "Chunked"] {
        headers.insert(header::TRANSFER_ENCODING, value.parse().unwrap());
        assert_eq!(response_length(&headers), Ok(None));
    }
    for value in ["identity", "gzip", "gzip, chunked", "chunked, chunked"] {
        headers.insert(header::TRANSFER_ENCODING, value.parse().unwrap());
        assert_eq!(response_length(&headers), Err(NetError::Protocol));
    }
    headers.insert(header::TRANSFER_ENCODING, "chunked".parse().unwrap());
    headers.insert(header::CONTENT_LENGTH, "3".parse().unwrap());
    assert_eq!(response_length(&headers), Err(NetError::Protocol));
    headers.remove(header::TRANSFER_ENCODING);
    headers.append(header::CONTENT_LENGTH, "3".parse().unwrap());
    assert_eq!(response_length(&headers), Err(NetError::Protocol));
}

#[test]
fn metadata_rejects_encoding_ranges_startup_and_duplicate_headers() {
    for source in [
        Source::FsTicket,
        Source::ExportTicket,
        Source::Share,
        Source::PublicFile("application/octet-stream"),
    ] {
        for (name, value) in [
            ("content-range", "bytes 0-2/9"),
            ("x-narrafork-starting", "true"),
            ("content-encoding", "gzip"),
        ] {
            let mut headers = attachment_headers();
            headers.insert(name, value.parse().unwrap());
            assert!(metadata(200, &headers, &source).is_err(), "{name}");
        }
        for name in ["content-type", "content-length", "content-encoding"] {
            let mut headers = attachment_headers();
            if name == "content-encoding" {
                headers.insert(name, "identity".parse().unwrap());
            }
            let duplicate = headers.get(name).unwrap().clone();
            headers.append(name, duplicate);
            assert!(metadata(200, &headers, &source).is_err(), "{name}");
        }
    }
    let mut headers = attachment_headers();
    headers.append(header::CONTENT_DISPOSITION, "attachment".parse().unwrap());
    for source in [Source::FsTicket, Source::ExportTicket, Source::Share] {
        assert!(metadata(200, &headers, &source).is_err());
    }
}

#[test]
fn shares_require_a_valid_mime_but_ticket_media_remains_closed() {
    for mime in [
        "text/html",
        "video/mp4",
        "application/vnd.example+json",
        "image/svg+xml",
    ] {
        let mut headers = attachment_headers();
        headers.insert(header::CONTENT_TYPE, mime.parse().unwrap());
        assert!(metadata(200, &headers, &Source::Share).is_ok());
        assert!(metadata(200, &headers, &Source::FsTicket).is_err());
        assert!(metadata(200, &headers, &Source::ExportTicket).is_err());
    }
    for mime in [
        "",
        "text",
        "/html",
        "text/",
        "*/*",
        "text/*",
        "text/html/json",
        "text/html, text/plain",
    ] {
        let mut headers = attachment_headers();
        headers.insert(header::CONTENT_TYPE, mime.parse().unwrap());
        assert!(metadata(200, &headers, &Source::Share).is_err(), "{mime}");
    }
}

#[test]
fn ticket_queries_keep_their_original_closed_contract() {
    let mount = "https://nf.invalid/base/";
    for (route, kind) in [
        ("api/fs/download", DownloadKind::FsTicket),
        ("api/storage/export/download", DownloadKind::ExportTicket),
    ] {
        for token in ["a".repeat(16), "a".repeat(512), "Az09_-.".repeat(3)] {
            assert_eq!(
                DownloadKind::parse(mount, &format!("{mount}{route}?ticket={token}")),
                Some(kind),
            );
        }
        for query in [
            format!("ticket={}", "a".repeat(15)),
            format!("ticket={}", "a".repeat(513)),
            format!("ticket={TOKEN}&other=1"),
            format!("ticket={TOKEN}&ticket={TOKEN}"),
            format!("ticket={TOKEN}#fragment"),
            format!("ticket={TOKEN}%2f"),
            format!("ticket={TOKEN}+"),
            format!("Ticket={TOKEN}"),
            format!("ticket={TOKEN}?other=1"),
        ] {
            let raw = format!("{mount}{route}?{query}");
            assert!(Ticket::parse_download(mount, &raw).is_none());
            assert!(DownloadKind::parse(mount, &raw).is_none());
        }
    }
}

#[test]
fn oversized_declared_downloads_and_proxy_rejections_never_get_a_sink_or_retry() {
    for (status, headers, expected) in [
        (
            "200 OK",
            format!("{HEAD}Content-Length: {}\r\n", LIMIT + 1),
            NetError::Limit,
        ),
        (
            "407 Proxy Authentication Required",
            "Proxy-Authenticate: Basic\r\nContent-Length: 0\r\n".to_owned(),
            NetError::HttpStatus(407),
        ),
    ] {
        let (meta, bytes, result) = run_download(
            "api/shares/synthetic_share-1",
            format!("HTTP/1.1 {status}\r\n{headers}\r\n"),
            false,
            true,
        );
        assert!(meta.is_none() && bytes.is_empty());
        assert_eq!(result, Err(expected));
    }
}
