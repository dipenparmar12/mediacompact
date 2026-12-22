//! Stop, remove and retry: path comparison on Windows, jobs a worker has taken, a second Stop,
//! and retried rows that keep the batch totals.
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage};
use mediacompact::config::Config;
use mediacompact::job::Report;
use mediacompact::progress::{Outcome, Tracker};
use mediacompact::queue::{Area, Job, Origin, Push, Queue, Work, path_key, same_path};
use mediacompact::worker::{self, Registry, Request};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

fn job(p: &str) -> Job {
    Job::new(PathBuf::from(p), Origin::Batch { id: 1 }, Duration::ZERO)
}
fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}
fn report(path: &str, status: &str, reason: &str) -> Report {
    let mut r = Report::with(Path::new(path), status, reason);
    r.reason = Some(reason.to_string());
    r
}

// ---------- path keys ----------

#[test]
fn windows_paths_that_differ_by_case_or_prefix_are_one_file() {
    assert!(same_path(
        Path::new(r"C:\Pics\A.JPG"),
        Path::new(r"c:\pics\a.jpg")
    ));
    assert!(same_path(
        Path::new(r"\\?\C:\Pics\a.jpg"),
        Path::new(r"C:\Pics\a.jpg")
    ));
    assert!(same_path(
        Path::new("C:/Pics/a.jpg"),
        Path::new(r"C:\Pics\a.jpg")
    ));
    assert!(!same_path(
        Path::new(r"C:\Pics\a.jpg"),
        Path::new(r"C:\Pics\b.jpg")
    ));
    assert_eq!(
        path_key(Path::new(r"C:\X\Y.png")),
        path_key(Path::new(r"c:\x\y.PNG"))
    );
}

#[test]
fn the_queue_merges_and_removes_paths_by_windows_rules() {
    let q = Queue::new(32);
    assert_eq!(q.push(job(r"D:\b\A.png")), Push::Queued);
    assert_eq!(
        q.push(job(r"d:\B\a.PNG")),
        Push::Coalesced,
        "the same file in another case is not queued twice"
    );
    assert_eq!(q.stats().queued, 1);
    let removed = q.remove(&[p(r"D:\B\A.PNG")]);
    assert_eq!(removed.len(), 1, "Remove finds the item whatever the case");
    assert_eq!(q.stats().queued, 0);
}

#[test]
fn a_job_a_worker_took_is_still_known_to_the_queue_until_it_finishes() {
    let q = Queue::new(32);
    q.push(job(r"D:\b\a.png"));
    assert!(q.contains(Path::new(r"d:\b\A.png")));
    let Some(Work::Job(taken)) = q.pop() else {
        panic!("a job was due");
    };
    // Not waiting any more, but Stop all must still see it.
    assert_eq!(q.stats().queued, 0);
    assert_eq!(q.in_flight_paths(), vec![taken.path.clone()]);
    assert!(q.contains(&taken.path));
    // Waiting items are cleared; the one being processed is not.
    assert!(q.clear_waiting().is_empty());
    assert!(q.contains(&taken.path));
    q.finish(&taken.path);
    assert!(!q.contains(&taken.path));
    assert!(q.in_flight_paths().is_empty());
}

#[test]
fn an_event_for_a_file_being_processed_runs_again_after_it_and_can_be_removed() {
    let q = Queue::new(32);
    q.push(job(r"D:\b\a.png"));
    let Some(Work::Job(taken)) = q.pop() else {
        panic!("a job was due");
    };
    assert_eq!(q.push(job(r"D:\B\A.png")), Push::Coalesced);
    assert!(q.contains(&taken.path));
    // Stop all clears the pending repeat too.
    assert_eq!(q.clear_waiting().len(), 1);
    q.finish(&taken.path);
    assert_eq!(q.stats().queued, 0, "the removed repeat does not come back");
}

// ---------- progress rows ----------

#[test]
fn progress_rows_match_paths_by_windows_rules() {
    let t = Tracker::new();
    t.queued(&p(r"D:\b\a.png"), Area::Batches);
    t.started(&p(r"d:\B\A.png"));
    assert!(t.snapshot().items[0].is_running());
    t.stop_requested(&p(r"D:\B\a.PNG"));
    assert!(t.snapshot().items[0].stop_requested);
    t.finished(
        &p(r"d:\b\a.png"),
        &report(r"D:\b\a.png", "cancelled", "stopped by you"),
    );
    let s = t.snapshot();
    assert_eq!(s.items.len(), 1);
    assert_eq!(s.items[0].outcome(), Some(&Outcome::Cancelled));
}

#[test]
fn retrying_a_row_keeps_the_batch_totals_and_the_other_results() {
    let t = Tracker::new();
    for n in ["a", "b", "c"] {
        t.queued(&p(&format!(r"D:\b\{n}.png")), Area::Batches);
        t.started(&p(&format!(r"D:\b\{n}.png")));
    }
    t.finished(
        &p(r"D:\b\a.png"),
        &report(r"D:\b\a.png", "error", "file is locked"),
    );
    t.finished(
        &p(r"D:\b\b.png"),
        &report(r"D:\b\b.png", "cancelled", "stopped by you"),
    );
    let mut ok = report(r"D:\b\c.png", "compressed", "");
    ok.original_bytes = Some(1000);
    ok.output_bytes = Some(500);
    t.finished(&p(r"D:\b\c.png"), &ok);
    let s = t.snapshot();
    assert_eq!((s.totals.total, s.totals.finished), (3, 3));
    let stopped = s
        .items
        .iter()
        .find(|i| i.path == p(r"D:\b\b.png"))
        .unwrap()
        .id;

    t.reopen(&[stopped]);
    t.queued(&p(r"D:\b\b.png"), Area::Batches);
    t.reopen_done();

    let s = t.snapshot();
    assert_eq!(s.totals.total, 3, "the batch does not restart");
    assert_eq!(s.totals.finished, 2);
    assert_eq!(s.totals.cancelled, 0, "the stop no longer counts");
    assert_eq!(s.totals.failed, 1, "the other failure is still counted");
    assert_eq!(s.totals.waiting, 1);
    assert_eq!(s.items.len(), 3, "the other results stay in the list");
}

#[test]
fn a_new_batch_after_an_unused_reopen_still_starts_clean() {
    let t = Tracker::new();
    t.queued(&p(r"D:\b\a.png"), Area::Batches);
    t.started(&p(r"D:\b\a.png"));
    t.finished(&p(r"D:\b\a.png"), &report(r"D:\b\a.png", "error", "x"));
    let id = t.snapshot().items[0].id;
    // The retry could not queue anything (for example the file was dropped).
    t.reopen(&[id]);
    t.reopen_done();
    t.queued(&p(r"D:\b\z.png"), Area::Batches);
    let s = t.snapshot();
    assert_eq!(s.totals.total, 1);
    assert_eq!(s.totals.finished, 0);
}

// ---------- worker registry ----------

fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = worker::EXE_OVERRIDE.set(PathBuf::from(env!("CARGO_BIN_EXE_mediacompact")));
    });
}

fn png_file(dir: &Path) -> PathBuf {
    let img = DynamicImage::ImageRgb8(RgbImage::from_fn(600, 300, |x, y| {
        image::Rgb([(x / 30 * 20) as u8, (y / 30 * 20) as u8, 100])
    }));
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter)
        .write_image(img.as_bytes(), 600, 300, img.color().into())
        .unwrap();
    let path = dir.join("a.png");
    fs::write(&path, buf).unwrap();
    path
}

#[test]
fn a_second_stop_still_finds_the_worker_and_the_run_ends_cancelled() {
    init();
    let dir = std::env::temp_dir().join(format!("mediacompact-stab-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let src = png_file(&dir);
    // The worker idles until a cooperative stop arrives.
    // SAFETY: only this test in this binary starts workers.
    unsafe { std::env::set_var("MEDIACOMPACT_TEST_WORKER_COOP_SLEEP_MS", "60000") };

    let registry = Arc::new(Registry::default());
    let runner = {
        let (registry, src) = (registry.clone(), src.clone());
        std::thread::spawn(move || {
            let mut cfg = Config::default();
            cfg.eligibility.min_input_kb = 0;
            cfg.eligibility.min_savings_kb = 0;
            cfg.resources.cpu_defer_percent = 100;
            worker::run(
                &Request {
                    path: src,
                    cfg,
                    out_dir: None,
                    dry_run: false,
                    force: false,
                },
                &registry,
            )
        })
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !registry.is_live(&src) {
        assert!(Instant::now() < deadline, "the worker never registered");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Case differs from the registered path on purpose.
    let upper = PathBuf::from(src.to_string_lossy().to_uppercase());
    assert!(registry.cancel(&upper), "the first stop finds the worker");
    assert!(
        registry.cancel(&src),
        "a second stop finds it too (it is still ending)"
    );
    let started = Instant::now();
    let report = runner.join().unwrap();
    assert_eq!(report.status, "cancelled", "{report:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        !registry.is_live(&src),
        "the entry is gone once the run ended"
    );
    // Nothing is left behind to cancel the next run of the same file.
    registry.forget(&src);

    unsafe { std::env::remove_var("MEDIACOMPACT_TEST_WORKER_COOP_SLEEP_MS") };
    let _ = fs::remove_dir_all(dir);
}

// ---------- every ended job reaches the progress list ----------

#[test]
fn skipped_jobs_still_tell_the_hook_so_no_row_stays_compressing() {
    use mediacompact::engine::{Engine, Outcome, Overrides};
    use std::sync::Mutex;
    init();
    let root = std::env::temp_dir().join(format!("mediacompact-stab-hook-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("in")).unwrap();
    let mut cfg = Config::default();
    cfg.eligibility.min_input_kb = 0;
    cfg.eligibility.min_savings_kb = 0;
    cfg.resources.cpu_defer_percent = 100;
    cfg.effort = mediacompact::config::Effort::Eco; // keeps the one real compression short
    let e = Engine::new(root.join("data"), cfg);
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let sink = seen.clone();
    e.set_hook(Arc::new(move |job, rep| {
        sink.lock()
            .unwrap()
            .push((job.path.display().to_string(), rep.status.clone()));
    }));

    // A file that is gone.
    let gone = root.join("in").join("gone.png");
    let mut j = Job::new(gone.clone(), Origin::Batch { id: 1 }, Duration::ZERO);
    assert!(matches!(
        e.run_job(&mut j, &Overrides::default()),
        Outcome::Done(_)
    ));
    // A directory, which is not a regular file.
    let dir = root.join("in").join("folder.png");
    fs::create_dir_all(&dir).unwrap();
    let mut j = Job::new(dir.clone(), Origin::Batch { id: 1 }, Duration::ZERO);
    assert!(matches!(
        e.run_job(&mut j, &Overrides::default()),
        Outcome::Done(_)
    ));
    // A file that was already processed.
    let src = png_file(&root.join("in"));
    assert_eq!(
        e.run_manual(&src, &Overrides::default()).status,
        "compressed"
    );
    let before = seen.lock().unwrap().len();
    let mut j = Job::new(src.clone(), Origin::Folder("x".into()), Duration::ZERO);
    let Outcome::Done(r) = e.run_job(&mut j, &Overrides::default()) else {
        panic!("expected a result");
    };
    assert_eq!(r.status, "skipped", "{r:?}");

    let seen = seen.lock().unwrap();
    assert!(
        seen.iter()
            .any(|(p, s)| p.ends_with("gone.png") && s == "skipped"),
        "{seen:?}"
    );
    assert!(
        seen.iter()
            .any(|(p, s)| p.ends_with("folder.png") && s == "skipped"),
        "{seen:?}"
    );
    assert!(
        seen.len() > before,
        "the already-processed skip reached the hook: {seen:?}"
    );
    let _ = fs::remove_dir_all(root);
}

// ---------- size limits: clipboard only, unless the setting says otherwise ----------

#[test]
fn size_limits_are_lifted_for_files_unless_the_setting_holds_them() {
    let cfg = Config::default();
    assert!(
        !cfg.eligibility.limit_files,
        "files are not limited by default"
    );
    let files = cfg.clone().for_files();
    assert!(files.eligibility.max_megapixels >= 1000);
    assert!(files.eligibility.max_input_mb >= 10_000);
    assert_eq!(
        cfg.eligibility.max_megapixels, 20,
        "the clipboard keeps its limit"
    );

    let mut held = Config::default();
    held.eligibility.limit_files = true;
    assert_eq!(held.clone().for_files().eligibility.max_megapixels, 20);

    // A folder rule's own limit still wins over the lifted default.
    let rule = mediacompact::config::FolderRule {
        max_input_mb: Some(5),
        ..Default::default()
    };
    assert_eq!(rule.apply(&cfg).eligibility.max_input_mb, 5);
    assert!(rule.apply(&cfg).eligibility.max_megapixels >= 1000);
}

#[test]
fn old_config_files_still_load_and_ask_about_originals() {
    let cfg: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(cfg.drop_originals, mediacompact::config::DropOriginals::Ask);
    let cfg: Config = serde_json::from_str(r#"{"drop_originals":"recycle_bin"}"#).unwrap();
    assert_eq!(
        cfg.drop_originals,
        mediacompact::config::DropOriginals::RecycleBin
    );
}

#[test]
fn a_picture_over_the_megapixel_limit_is_compressed_when_added_by_hand() {
    use mediacompact::engine::{Engine, Overrides};
    init();
    let root = std::env::temp_dir().join(format!("mediacompact-stab-mp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("in")).unwrap();
    // 5200 x 4000 = 20.8 megapixels: over the 20 MP clipboard limit.
    let img = DynamicImage::ImageRgb8(RgbImage::from_fn(5200, 4000, |x, y| {
        image::Rgb([(x / 200 * 9) as u8, (y / 200 * 9) as u8, 90])
    }));
    let mut buf = Vec::new();
    // Compressed well enough to stay under the 50 MB input limit: only the megapixels differ.
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::Sub)
        .write_image(img.as_bytes(), 5200, 4000, img.color().into())
        .unwrap();
    drop(img);
    let src = root.join("in").join("big.png");
    fs::write(&src, buf).unwrap();

    let mut cfg = Config::default();
    cfg.eligibility.min_input_kb = 0;
    cfg.eligibility.min_savings_kb = 0;
    cfg.resources.cpu_defer_percent = 100;
    cfg.effort = mediacompact::config::Effort::Eco;
    let e = Engine::new(root.join("data"), cfg.clone());
    let r = e.run_manual(&src, &Overrides::default());
    assert_eq!(r.status, "compressed", "{:?}", r.reason);

    // With the setting on, the same picture is held to the limit again.
    let mut held = cfg;
    held.eligibility.limit_files = true;
    let e = Engine::new(root.join("data2"), held);
    let r = e.run_manual(&src, &Overrides::default());
    assert_eq!(r.status, "skipped", "{r:?}");
    assert!(
        r.reason.clone().unwrap_or_default().contains("MP limit"),
        "{r:?}"
    );
    let _ = fs::remove_dir_all(root);
}

// ---------- "already processed" never blocks a copy or a retry ----------

#[test]
fn a_copy_of_a_processed_file_and_a_forced_retry_are_compressed_again() {
    use mediacompact::engine::{Engine, Overrides};
    init();
    let root = std::env::temp_dir().join(format!("mediacompact-stab-dup-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("one")).unwrap();
    fs::create_dir_all(root.join("two")).unwrap();
    let a = png_file(&root.join("one"));
    let b = root.join("two").join("a.png");
    fs::copy(&a, &b).unwrap();

    let mut cfg = Config::default();
    cfg.eligibility.min_input_kb = 0;
    cfg.eligibility.min_savings_kb = 0;
    cfg.resources.cpu_defer_percent = 100;
    cfg.effort = mediacompact::config::Effort::Eco;
    let e = Engine::new(root.join("data"), cfg);
    let ov = Overrides::default();
    let first = e.run_manual(&a, &ov);
    assert_eq!(first.status, "compressed", "{first:?}");
    // The same file again is "already processed" ...
    assert_eq!(e.run_manual(&a, &ov).status, "skipped");
    // ... unless the user retries it.
    let forced = Overrides {
        force: true,
        ..Overrides::default()
    };
    assert_eq!(e.run_manual(&a, &forced).status, "compressed");
    // The same bytes in another folder are a different file: compressed, not skipped.
    let r = e.run_manual(&b, &ov);
    assert_eq!(r.status, "compressed", "{:?}", r.reason);
    let _ = fs::remove_dir_all(root);
}
