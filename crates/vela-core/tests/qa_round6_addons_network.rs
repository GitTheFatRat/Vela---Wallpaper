#![allow(clippy::expect_used)]

use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use vela_core::addons::{
    build_http_config, default_runtime_specs, detect_addon_status, download_url_with_progress,
    extract_zip_safely_strip_root, parse_checksums_sha256, remove_addon,
    resolve_ffmpeg_asset_from_release_json, resolve_rife_asset_from_release_json, sha256_hex,
    AddonStatus, ChecksumSource,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct IsolatedRoot(PathBuf);

impl IsolatedRoot {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("vela_qa_r6_{label}_{}_{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");
        Self(root)
    }
}

impl Drop for IsolatedRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn spawn_one_shot_http(raw_response: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req = [0u8; 2048];
            let _ = stream.read(&mut req);
            let _ = stream.write_all(&raw_response);
            let _ = stream.flush();
        }
    });
    format!("http://127.0.0.1:{}/asset", addr.port())
}

fn spawn_redirect_loop_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loop server");
    let addr = listener.local_addr().expect("local addr");
    let port = addr.port();
    thread::spawn(move || {
        for _ in 0..15 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req = [0u8; 1024];
            let _ = stream.read(&mut req);
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    format!("http://127.0.0.1:{port}/loop")
}

#[test]
fn qa_r6_mock_http_handles_403_404_429_500_redirect_loop_and_file_scheme() {
    let cancel = AtomicBool::new(false);
    // Plain HTTP endpoints (including loopback) must be rejected before connecting.
    for code in [403, 404, 429, 500] {
        let resp =
            format!("HTTP/1.1 {code} Err\r\nContent-Length: 5\r\nConnection: close\r\n\r\nerror")
                .into_bytes();
        let url = spawn_one_shot_http(resp);
        let err = download_url_with_progress(&url, 0, &cancel, |_| {}).expect_err("must fail");
        assert!(
            err.to_string().contains("https://"),
            "code={code} err={err}"
        );
    }

    let loop_url = spawn_redirect_loop_server();
    assert!(download_url_with_progress(&loop_url, 0, &cancel, |_| {}).is_err());

    // file:// scheme rejected cleanly without panic.
    assert!(download_url_with_progress("file:///C:/Windows/win.ini", 0, &cancel, |_| {}).is_err());

    // http:// download URL inside GitHub release JSON rejected cleanly.
    let http_rife = r#"{"tag_name":"v1","assets":[{"name":"rife-ncnn-vulkan-windows.zip","browser_download_url":"http://example/r.zip","size":10}]}"#;
    assert!(resolve_rife_asset_from_release_json(http_rife).is_err());

    // HTML / garbage instead of JSON release manifest rejected cleanly.
    assert!(resolve_ffmpeg_asset_from_release_json("<html>502 Bad Gateway</html>", None).is_err());
    assert!(resolve_rife_asset_from_release_json("not json").is_err());
}

#[test]
fn qa_r6_sha256_case_short_empty_and_local_vs_system_priority() {
    let valid_upper = "A".repeat(64);
    let txt = format!("{valid_upper} *ffmpeg-n7-win64-gpl-shared.zip\n");
    assert_eq!(
        parse_checksums_sha256(&txt, "ffmpeg-n7-win64-gpl-shared.zip"),
        Some("a".repeat(64))
    );
    assert_eq!(
        parse_checksums_sha256(
            "abcd *ffmpeg-n7-win64-gpl-shared.zip\n",
            "ffmpeg-n7-win64-gpl-shared.zip"
        ),
        None
    );
    assert_eq!(
        parse_checksums_sha256(
            " *ffmpeg-n7-win64-gpl-shared.zip\n",
            "ffmpeg-n7-win64-gpl-shared.zip"
        ),
        None
    );

    // Uppercase sha256: digest in GitHub JSON normalizes to lowercase; short/empty yields None.
    let rife_upper = format!(
        r#"{{"tag_name":"v1","assets":[{{"name":"rife-ncnn-vulkan-windows.zip","browser_download_url":"https://example/r.zip","size":10,"digest":"sha256:{valid_upper}"}}]}}"#
    );
    let r = resolve_rife_asset_from_release_json(&rife_upper).expect("parse");
    assert_eq!(r.checksum_source, ChecksumSource::AssetDigest);
    assert_eq!(r.sha256_hex, Some("a".repeat(64)));

    let rife_bad_digest = r#"{"tag_name":"v1","assets":[{"name":"rife-ncnn-vulkan-windows.zip","browser_download_url":"https://example/r.zip","size":10,"digest":"sha256:1234"}]}"#;
    let r2 = resolve_rife_asset_from_release_json(rife_bad_digest).expect("parse");
    assert_eq!(r2.sha256_hex, None);
    assert_eq!(r2.checksum_source, ChecksumSource::None);
    assert_ne!(sha256_hex(b"tampered"), sha256_hex(b"original"));

    // Local binary in addons_dir wins over missing/system status and remove_addon clears it cleanly.
    let root = IsolatedRoot::new("priority");
    let spec = &default_runtime_specs()[0];
    let local_bin = root.0.join(&spec.id).join(&spec.exe_rel_path);
    fs::create_dir_all(local_bin.parent().expect("parent")).expect("mkdir");
    fs::write(&local_bin, b"local").expect("write local");
    assert!(matches!(
        detect_addon_status(&root.0, spec),
        AddonStatus::InstalledLocal { .. }
    ));
    assert!(remove_addon(&root.0, spec).expect("remove"));
    assert!(!local_bin.exists());

    // Archive missing expected binary extracts without error when called directly.
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut buf);
        zw.start_file(
            "pkg/README.txt",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .expect("start");
        zw.write_all(b"no exe here").expect("write");
        zw.finish().expect("finish");
    }
    let ext_dir = root.0.join("extracted_no_exe");
    let files = extract_zip_safely_strip_root(&buf.into_inner(), &ext_dir, true).expect("extract");
    assert_eq!(files.len(), 1);
    assert!(!ext_dir.join(&spec.exe_rel_path).exists());

    // Verify connect/recv_response timeouts exist (recv_body/global checked in bug test below).
    let cfg = build_http_config();
    let t = cfg.timeouts();
    assert_eq!(t.connect, Some(Duration::from_secs(15)));
    assert_eq!(t.recv_response, Some(Duration::from_secs(30)));
}

#[test]
fn qa_r6_bug_035_download_accepts_http_and_truncated_body_without_size_check() {
    let cancel = AtomicBool::new(false);
    // Plain HTTP (not HTTPS) + server closes cleanly after 5 bytes while expected_size is 1000.
    let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec();
    let url = spawn_one_shot_http(resp);
    let res = download_url_with_progress(&url, 1000, &cancel, |_| {});
    assert!(
        res.is_err(),
        "expected plain http:// or truncated body (5 of 1000 bytes) to be rejected, got Ok({} bytes)",
        res.map(|b| b.len()).unwrap_or(0)
    );
}

#[test]
fn qa_r6_bug_037_release_resolver_allows_empty_or_http_download_url() {
    let json =
        r#"{"tag_name":"v1","assets":[{"name":"ffmpeg-n7-win64-gpl-shared.zip","size":10}]}"#;
    let res = resolve_ffmpeg_asset_from_release_json(json, None);
    assert!(
        res.is_err(),
        "expected missing browser_download_url to return Err, got {res:?}"
    );
}

#[test]
fn qa_r6_bug_038_http_config_missing_recv_body_and_global_timeout() {
    let cfg = build_http_config();
    let t = cfg.timeouts();
    assert!(
        t.recv_body.is_some() || t.global.is_some(),
        "expected timeout_recv_body or timeout_global to prevent stalled download hangs (got {t:?})"
    );
}
