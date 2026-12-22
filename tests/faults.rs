//! Worker isolation: timeout, memory limit and cancellation. This file holds a single test
//! function on purpose: it sets process-wide fault-injection variables that the workers inherit.

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage};
use mediacompact::config::Config;
use mediacompact::job::Report;
use mediacompact::worker::{self, Registry, Request};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn temp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mediacompact-fault-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn png_file(dir: &std::path::Path) -> PathBuf {
    let img = DynamicImage::ImageRgb8(RgbImage::from_fn(600, 300, |x, y| {
        image::Rgb([(x / 30 * 20) as u8, (y / 30 * 20) as u8, 100])
    }));
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter)
        .write_image(img.as_bytes(), 600, 300, img.color().into())
        .unwrap();
    let p = dir.join("a.png");
    fs::write(&p, buf).unwrap();
    p
}

fn request(path: &std::path::Path, timeout: u32, memory_mb: u32) -> Request {
    let mut cfg = Config::default();
    cfg.eligibility.min_input_kb = 0;
    cfg.eligibility.min_savings_kb = 0;
    cfg.resources.timeout_seconds = timeout;
    cfg.resources.memory_mb = memory_mb;
    cfg.resources.cpu_defer_percent = 100;
    Request {
        path: path.to_path_buf(),
        cfg,
        out_dir: None,
        dry_run: false,
        force: false,
    }
}

fn leftovers(dir: &std::path::Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".mediacompact-tmp")
        })
        .count()
}

#[test]
fn worker_timeout_memory_limit_and_cancellation() {
    worker::EXE_OVERRIDE
        .set(PathBuf::from(env!("CARGO_BIN_EXE_mediacompact")))
        .unwrap();
    let dir = temp("faults");
    let src = png_file(&dir);
    let registry = Arc::new(Registry::default());

    // Healthy baseline.
    let ok: Report = worker::run(&request(&src, 30, 128), &registry);
    assert_eq!(ok.status, "compressed", "{:?}", ok.reason);

    // 1. A hung worker is terminated after timeout + grace; the host survives.
    // SAFETY: single test in this process; no other thread reads the environment concurrently.
    unsafe { std::env::set_var("MEDIACOMPACT_TEST_WORKER_SLEEP_MS", "60000") };
    let started = Instant::now();
    let r = worker::run(&request(&src, 1, 128), &registry);
    assert_eq!(r.status, "timed_out", "{r:?}");
    assert!(
        r.reason.as_deref().unwrap().contains("timed out"),
        "{:?}",
        r.reason
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "killed promptly: {:?}",
        started.elapsed()
    );
    unsafe { std::env::remove_var("MEDIACOMPACT_TEST_WORKER_SLEEP_MS") };

    // 2. A worker that exceeds the Job Object memory limit dies; the host reports it and lives on.
    unsafe { std::env::set_var("MEDIACOMPACT_TEST_WORKER_ALLOC_MB", "800") };
    let r = worker::run(&request(&src, 30, 16), &registry); // limit = 16 + 48 MB
    assert_eq!(r.status, "error", "{r:?}");
    assert!(
        r.reason.as_deref().unwrap().contains("without a result"),
        "{:?}",
        r.reason
    );
    unsafe { std::env::remove_var("MEDIACOMPACT_TEST_WORKER_ALLOC_MB") };

    // 3. Cancellation (exit, Stop all) terminates a running worker and cleans up. A worker
    //    stopped on purpose reports "cancelled", not an error.
    unsafe { std::env::set_var("MEDIACOMPACT_TEST_WORKER_SLEEP_MS", "60000") };
    let reg = registry.clone();
    let req = request(&src, 30, 128);
    let t = std::thread::spawn(move || worker::run(&req, &reg));
    std::thread::sleep(Duration::from_millis(1500));
    let started = Instant::now();
    registry.cancel_all();
    let r = t.join().unwrap();
    assert_eq!(r.status, "cancelled", "{r:?}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancel returned promptly"
    );

    // 4. Stopping one file (the progress window's Stop) stops only that file's worker.
    //    The worker polls the cancel event and ends on its own within the 3 s grace time.
    unsafe { std::env::remove_var("MEDIACOMPACT_TEST_WORKER_SLEEP_MS") };
    unsafe { std::env::set_var("MEDIACOMPACT_TEST_WORKER_COOP_SLEEP_MS", "60000") };
    let reg = registry.clone();
    let req = request(&src, 30, 128);
    let t = std::thread::spawn(move || worker::run(&req, &reg));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!registry.cancel(Path::new("D:\\not\\running.png")));
    let started = Instant::now();
    assert!(
        registry.cancel(&src),
        "the running file's worker is found by its path"
    );
    let r = t.join().unwrap();
    assert_eq!(r.status, "cancelled", "{r:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cooperative stop did not need the grace kill: {:?}",
        started.elapsed()
    );
    let ms = r.cancel_ms.expect("stop duration recorded");
    assert!(ms < 2500, "stop took {ms} ms");
    assert!(r.duration_ms.is_some());
    unsafe { std::env::remove_var("MEDIACOMPACT_TEST_WORKER_COOP_SLEEP_MS") };

    // The original is intact and no half-written temp files remain.
    assert_eq!(leftovers(&dir), 0);
    let outputs: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        outputs.len(),
        2,
        "only the source and the one healthy output: {outputs:?}"
    );
    let _ = fs::remove_dir_all(dir);
}
