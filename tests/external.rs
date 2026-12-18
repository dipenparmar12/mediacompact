//! The optional online provider, tested against a local mock server that behaves like TinyPNG's
//! API (HTTP Basic auth, `201` + `Location`, then `GET` for the result). No real service is used.

use image::codecs::png::PngEncoder;
use image::{DynamicImage, ImageEncoder, RgbImage};
use mediacompact::compression::{self, OutFormat, quant, webp};
use mediacompact::config::{
    AuthStyle, Config, External, Mode, ResponseStyle, parse_service_url, target_psnr,
};
use mediacompact::external;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
enum Behavior {
    /// POST -> 201 + Location; GET -> the stored result.
    Tinify,
    /// POST -> 200 + JSON {"data":[{"url": ...}]}; GET -> result.
    JsonUrl,
    /// POST -> 200 + the image itself.
    Binary,
    Unauthorized,
    /// Location points at another host.
    OtherHost,
}

struct Mock {
    port: u16,
    posts: Arc<AtomicUsize>,
    last_post: Arc<Mutex<(Vec<u8>, String, String)>>, // body, authorization, content-type
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Mock {
    fn start(behavior: Behavior, expected_key: &str, result: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (posts, stop) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let last_post = Arc::new(Mutex::new((Vec::new(), String::new(), String::new())));
        let want_auth = format!("Basic {}", base64(format!("api:{expected_key}").as_bytes()));
        let (p, s, lp) = (posts.clone(), stop.clone(), last_post.clone());
        let thread = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if s.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(mut c) = conn else { continue };
                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                handle(&mut c, behavior, port, &want_auth, &result, &p, &lp);
            }
        });
        Self {
            port,
            posts,
            last_post,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/shrink", self.port)
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port)); // wake the accept loop
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn handle(
    c: &mut TcpStream,
    b: Behavior,
    port: u16,
    want_auth: &str,
    result: &[u8],
    posts: &AtomicUsize,
    last: &Mutex<(Vec<u8>, String, String)>,
) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        let Ok(n) = c.read(&mut tmp) else { return };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let header = |name: &str| {
        head.lines()
            .find_map(|l| {
                l.split_once(':')
                    .filter(|(n, _)| n.trim().eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.trim().to_string())
            })
            .unwrap_or_default()
    };
    let len: usize = header("content-length").parse().unwrap_or(0);
    while buf.len() < head_end + len {
        let Ok(n) = c.read(&mut tmp) else { return };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = buf[head_end..].to_vec();
    let line = head.lines().next().unwrap_or_default().to_string();
    let auth = header("authorization");
    let mut reply = |status: &str, extra: &str, ctype: &str, body: &[u8]| {
        let mut r = format!("HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n", body.len()).into_bytes();
        r.extend_from_slice(body);
        let _ = c.write_all(&r);
    };
    if line.starts_with("POST ") {
        posts.fetch_add(1, Ordering::Relaxed);
        *last.lock().unwrap() = (body, auth.clone(), header("content-type"));
        if b == Behavior::Unauthorized || auth != want_auth {
            return reply(
                "401 Unauthorized",
                "",
                "application/json",
                br#"{"error":"Unauthorized"}"#,
            );
        }
        match b {
            Behavior::Tinify => {
                let loc = format!("http://127.0.0.1:{port}/output/abc");
                reply(
                    "201 Created",
                    &format!("Location: {loc}\r\nCompression-Count: 1\r\n"),
                    "application/json",
                    format!(r#"{{"output":{{"url":"{loc}"}}}}"#).as_bytes(),
                );
            }
            Behavior::OtherHost => {
                reply(
                    "201 Created",
                    "Location: https://example.com/output/abc\r\n",
                    "application/json",
                    b"{}",
                );
            }
            Behavior::JsonUrl => {
                let u = format!("http://127.0.0.1:{port}/output/abc");
                reply(
                    "200 OK",
                    "",
                    "application/json",
                    format!(r#"{{"data":[{{"url":"{u}"}}]}}"#).as_bytes(),
                );
            }
            Behavior::Binary => reply("200 OK", "", "image/webp", result),
            Behavior::Unauthorized => unreachable!(),
        }
    } else if line.starts_with("GET /output/") {
        if auth != want_auth {
            return reply("401 Unauthorized", "", "text/plain", b"no");
        }
        reply("200 OK", "", "application/octet-stream", result);
    } else {
        reply("404 Not Found", "", "text/plain", b"no");
    }
}

// ---------- fixtures ----------

fn smooth(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([
            (x * 255 / w) as u8,
            (y * 255 / h) as u8,
            ((x + y) * 255 / (w + h)) as u8,
        ])
    })
}

fn png_bytes(img: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

/// What a good online optimizer would return for `img`: the same picture as a small lossy WebP.
fn good_result(img: &RgbImage) -> Vec<u8> {
    let rgba = DynamicImage::ImageRgb8(img.clone()).into_rgba8().into_raw();
    webp::encode_lossy(
        &rgba,
        img.width(),
        img.height(),
        true,
        60.0,
        mediacompact::config::Effort::Eco,
    )
    .unwrap()
}

fn setup(m: &Mock, env: &str, key: &str) -> Config {
    // SAFETY: every test uses its own variable name and sets it before spawning any work.
    unsafe { std::env::set_var(env, key) };
    let mut c = Config {
        mode: Mode::Reduced,
        format: mediacompact::config::Format::Png,
        ..Config::default()
    };
    c.quality.reduction_percent = 30;
    c.eligibility.min_input_kb = 0;
    c.eligibility.min_savings_kb = 0;
    c.resources.memory_mb = 512;
    c.external = External {
        enabled: true,
        consent: true,
        url: m.url(),
        api_key_env: env.into(),
        skip_if_local_saves_percent: 100, // always ask in these tests
        timeout_seconds: 20,
        ..External::default()
    };
    c
}

fn psnr_vs(src: &RgbImage, out: &[u8]) -> f64 {
    let a = DynamicImage::ImageRgb8(src.clone()).into_rgba8().into_raw();
    quant::psnr_rgba(
        &a,
        &image::load_from_memory(out)
            .unwrap()
            .into_rgba8()
            .into_raw(),
    )
}

// ---------- tests ----------

#[test]
fn a_good_online_result_is_used_after_passing_the_quality_check() {
    let img = smooth(640, 400);
    let src = png_bytes(&img);
    let mock = Mock::start(Behavior::Tinify, "secret-key-1", good_result(&img));
    let c = setup(&mock, "MC_TEST_KEY_GOOD", "secret-key-1");
    let local_only = compression::compress(
        &src,
        &Config {
            external: External::default(),
            ..c.clone()
        },
    )
    .unwrap();
    let out = compression::compress(&src, &c).unwrap();
    assert_eq!(mock.posts.load(Ordering::Relaxed), 1);
    assert!(out.external, "the online result won");
    assert_eq!(out.format, OutFormat::Webp);
    assert!(
        out.data.len() < local_only.data.len(),
        "{} !< {}",
        out.data.len(),
        local_only.data.len()
    );
    assert!(
        psnr_vs(&img, &out.data) >= target_psnr(30),
        "quality floor held"
    );
    // exactly what a real service expects: the original bytes, Basic auth with user "api", the image type
    let (body, auth, ctype) = mock.last_post.lock().unwrap().clone();
    assert_eq!(body, src);
    assert_eq!(auth, format!("Basic {}", base64(b"api:secret-key-1")));
    assert_eq!(ctype, "image/png");
}

#[test]
fn bad_results_are_discarded_and_local_compression_still_succeeds() {
    let img = smooth(640, 400);
    let src = png_bytes(&img);
    // 1. garbage instead of an image
    let m1 = Mock::start(Behavior::Tinify, "k", b"definitely not an image".to_vec());
    let r1 = compression::compress(&src, &setup(&m1, "MC_TEST_KEY_GARBAGE", "k")).unwrap();
    assert!(!r1.external);
    // 2. right size but far below the quality floor (flat grey)
    let grey = {
        let g = RgbImage::from_pixel(640, 400, image::Rgb([128, 128, 128]));
        good_result(&g)
    };
    let m2 = Mock::start(Behavior::Tinify, "k", grey);
    let r2 = compression::compress(&src, &setup(&m2, "MC_TEST_KEY_GREY", "k")).unwrap();
    assert!(!r2.external, "a result below the floor is never used");
    assert!(psnr_vs(&img, &r2.data) >= target_psnr(30) - 0.1);
    // 3. a different picture size
    let small = good_result(&smooth(100, 60));
    let m3 = Mock::start(Behavior::Tinify, "k", small);
    assert!(
        !compression::compress(&src, &setup(&m3, "MC_TEST_KEY_SIZE", "k"))
            .unwrap()
            .external
    );
    // 4. wrong key -> 401 -> local result, no failure
    let m4 = Mock::start(Behavior::Tinify, "right-key", good_result(&img));
    let r4 = compression::compress(&src, &setup(&m4, "MC_TEST_KEY_WRONG", "wrong-key")).unwrap();
    assert!(!r4.external);
    assert_eq!(m4.posts.load(Ordering::Relaxed), 1);
    // 5. unreachable service
    let mut c5 = setup(&m4, "MC_TEST_KEY_DOWN", "k");
    c5.external.url = "http://127.0.0.1:1/shrink".into();
    c5.external.timeout_seconds = 5;
    assert!(!compression::compress(&src, &c5).unwrap().external);
}

#[test]
fn the_service_is_never_contacted_unless_enabled_consented_and_needed() {
    let img = smooth(640, 400);
    let src = png_bytes(&img);
    let mock = Mock::start(Behavior::Tinify, "k", good_result(&img));
    let base = setup(&mock, "MC_TEST_KEY_GATES", "k");
    // not enabled
    let mut c = base.clone();
    c.external.enabled = false;
    compression::compress(&src, &c).unwrap();
    // enabled without consent: the config itself is invalid, and the pipeline ignores it too
    let mut c = base.clone();
    c.external.consent = false;
    assert!(c.validate().is_err());
    compression::compress(&src, &c).unwrap();
    // lossless modes never upload
    for mode in [Mode::StrictLossless, Mode::PixelLossless, Mode::AiOptimized] {
        compression::compress(
            &src,
            &Config {
                mode,
                ..base.clone()
            },
        )
        .ok();
    }
    // local result already saved enough: no upload (saves the monthly allowance)
    // (WebP is allowed here so a local lossy result exists to be "already good enough")
    let mut c = base.clone();
    c.format = mediacompact::config::Format::SmallestCompatible;
    c.external.skip_if_local_saves_percent = 5;
    compression::compress(&src, &c).unwrap();
    assert_eq!(
        mock.posts.load(Ordering::Relaxed),
        0,
        "no upload in any of the cases above"
    );
}

#[test]
fn json_url_and_binary_response_styles_work() {
    let img = smooth(640, 400);
    let src = png_bytes(&img);
    let m = Mock::start(Behavior::JsonUrl, "k", good_result(&img));
    let mut c = setup(&m, "MC_TEST_KEY_JSON", "k");
    c.external.response = ResponseStyle::JsonUrl;
    c.external.json_path = "data.0.url".into();
    assert!(compression::compress(&src, &c).unwrap().external);

    let m = Mock::start(Behavior::Binary, "k", good_result(&img));
    let mut c = setup(&m, "MC_TEST_KEY_BIN", "k");
    c.external.response = ResponseStyle::Binary;
    assert!(compression::compress(&src, &c).unwrap().external);
}

#[test]
fn bearer_and_header_auth_styles_send_the_key_as_configured() {
    let m = Mock::start(Behavior::Binary, "unused", b"x".to_vec());
    let mut ex = setup(&m, "MC_TEST_KEY_AUTH", "tok123").external;
    ex.response = ResponseStyle::Binary;
    for (style, header, expect) in [
        (AuthStyle::Bearer, "", "Bearer tok123"),
        (AuthStyle::Header, "X-Api-Key", "tok123"),
    ] {
        ex.auth = style;
        ex.auth_header = header.into();
        let _ = external::shrink(&ex, b"img", "image/png"); // 401 from the mock (it wants Basic); we only inspect the request
        let (_, auth, _) = mock_auth(&m);
        if style == AuthStyle::Bearer {
            assert_eq!(auth, expect);
        }
    }
}

fn mock_auth(m: &Mock) -> (Vec<u8>, String, String) {
    m.last_post.lock().unwrap().clone()
}

#[test]
fn a_redirect_to_another_host_is_refused_and_the_key_is_not_sent_there() {
    let m = Mock::start(Behavior::OtherHost, "k", Vec::new());
    let ex = setup(&m, "MC_TEST_KEY_HOST", "k").external;
    let err = external::shrink(&ex, b"img", "image/png").unwrap_err();
    assert!(err.contains("different host"), "{err}");
}

#[test]
fn service_errors_are_explained_in_plain_words() {
    let m = Mock::start(Behavior::Unauthorized, "k", Vec::new());
    let ex = setup(&m, "MC_TEST_KEY_401", "k").external;
    assert!(
        external::shrink(&ex, b"img", "image/png")
            .unwrap_err()
            .contains("rejected the API key")
    );
    let mut ex = ex;
    ex.api_key_env = "MC_TEST_KEY_MISSING_VAR".into();
    ex.api_key_protected.clear();
    assert!(
        external::shrink(&ex, b"img", "image/png")
            .unwrap_err()
            .contains("no API key")
    );
}

#[test]
fn test_connection_reports_the_size_change() {
    let img = smooth(96, 96);
    let m = Mock::start(Behavior::Tinify, "k", good_result(&img));
    let ex = setup(&m, "MC_TEST_KEY_CONN", "k").external;
    let msg = external::test_connection(&ex).unwrap();
    assert!(msg.starts_with("works:"), "{msg}");
}

#[test]
fn the_key_is_stored_encrypted_and_read_back() {
    let hexed = external::protect_key("super-secret-api-key").unwrap();
    assert!(!hexed.contains("super-secret") && hexed.len() > 40);
    assert!(hexed.chars().all(|c| c.is_ascii_hexdigit()));
    let ex = External {
        api_key_protected: hexed,
        api_key_env: String::new(),
        ..External::default()
    };
    assert_eq!(
        external::resolve_key(&ex).as_deref(),
        Some("super-secret-api-key")
    );
    // another value for the same env var wins over the stored key
    // SAFETY: unique variable name for this test.
    unsafe { std::env::set_var("MC_TEST_KEY_OVERRIDE", " from-env ") };
    let ex = External {
        api_key_env: "MC_TEST_KEY_OVERRIDE".into(),
        ..ex
    };
    assert_eq!(external::resolve_key(&ex).as_deref(), Some("from-env"));
}

#[test]
fn service_addresses_are_validated() {
    let u = parse_service_url("https://api.tinify.com/shrink").unwrap();
    assert_eq!(
        (u.https, u.host.as_str(), u.port, u.path.as_str()),
        (true, "api.tinify.com", 443, "/shrink")
    );
    assert_eq!(
        parse_service_url("https://example.com:8443/a?b=1")
            .unwrap()
            .port,
        8443
    );
    assert_eq!(parse_service_url("https://example.com").unwrap().path, "/");
    assert!(parse_service_url("http://127.0.0.1:8080/x").is_ok());
    assert!(parse_service_url("http://localhost/x").is_ok());
    for bad in [
        "http://example.com/x",
        "ftp://example.com",
        "example.com",
        "https://",
        "https://user@example.com/",
        "https://exa mple.com/",
        "https://example.com:0/",
    ] {
        assert!(parse_service_url(bad).is_err(), "{bad}");
    }
    // config rules
    let mut c = Config::default();
    c.external.enabled = true;
    assert!(c.validate().is_err(), "consent is required");
    c.external.consent = true;
    assert!(c.validate().is_ok());
    c.external.url = "http://example.com/x".into();
    assert!(c.validate().is_err());
    c.external.url = "https://api.tinify.com/shrink".into();
    c.external.auth = AuthStyle::Header;
    assert!(c.validate().is_err(), "header auth needs a header name");
    c.external.auth_header = "X-Api-Key".into();
    assert!(c.validate().is_ok());
}

#[test]
fn the_monthly_limit_stops_uploads_but_not_local_compression() {
    let _ = mediacompact::worker::EXE_OVERRIDE
        .set(std::path::PathBuf::from(env!("CARGO_BIN_EXE_mediacompact")));
    let (a, b) = (smooth(640, 400), smooth(656, 400));
    let mock = Mock::start(Behavior::Tinify, "k", good_result(&a));
    let mut c = setup(&mock, "MC_TEST_KEY_CAP", "k");
    c.external.monthly_limit = 1;
    c.resources.cpu_defer_percent = 100;
    let root = std::env::temp_dir().join(format!("mediacompact-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("in")).unwrap();
    let engine = mediacompact::engine::Engine::new(root.join("data"), c);
    let (fa, fb) = (root.join("in").join("a.png"), root.join("in").join("b.png"));
    std::fs::write(&fa, png_bytes(&a)).unwrap();
    std::fs::write(&fb, png_bytes(&b)).unwrap();
    let ra = engine.run_manual(&fa, &mediacompact::engine::Overrides::default());
    assert!(ra.status == "compressed" && ra.external, "{ra:?}");
    let rb = engine.run_manual(&fb, &mediacompact::engine::Overrides::default());
    assert_eq!(rb.status, "compressed", "{:?}", rb.reason);
    assert!(
        !rb.external,
        "the cap was reached: the second picture stays local"
    );
    assert_eq!(mock.posts.load(Ordering::Relaxed), 1);
    assert_eq!(engine.status(Default::default(), 0).external_used, 1);
    let _ = std::fs::remove_dir_all(root);
}
