//! Engine behaviour with the real isolated worker process.

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage};
use mediacompact::config::{ArchiveTo, Config, Destination, Effort, FolderRule, Originals};
use mediacompact::engine::{Engine, Outcome, Overrides, RetryKind, scan};
use mediacompact::queue::{Job, Origin};
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::Duration;

fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = mediacompact::worker::EXE_OVERRIDE
            .set(PathBuf::from(env!("CARGO_BIN_EXE_mediacompact")));
    });
}

fn temp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mediacompact-eng-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn cfg() -> Config {
    let mut c = Config::default();
    c.eligibility.min_input_kb = 0;
    c.eligibility.min_savings_kb = 0;
    c.resources.cpu_defer_percent = 100; // tests run in parallel; do not let the governor defer them
    c
}

fn png(w: u32) -> Vec<u8> {
    let img = DynamicImage::ImageRgb8(RgbImage::from_fn(w, 300, |x, y| {
        image::Rgb([((x / 30) * 20) as u8, ((y / 30) * 20) as u8, 100])
    }));
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter)
        .write_image(
            img.as_bytes(),
            img.width(),
            img.height(),
            img.color().into(),
        )
        .unwrap();
    buf
}

fn engine(name: &str, cfg: Config) -> (std::sync::Arc<Engine>, PathBuf) {
    init();
    let root = temp(name);
    let data = root.join("data");
    fs::create_dir_all(root.join("in")).unwrap();
    (Engine::new(data, cfg), root)
}

#[test]
fn a_repeated_clipboard_image_reuses_its_output_or_rebuilds_it_if_missing() {
    let mut config = cfg();
    config.clipboard.paste_as_file = true;
    let (engine, root) = engine("clipboard-repeat", config);
    let bytes = png(600);
    let capture = |seq| {
        let path = root.join("in").join(format!("clip-{seq}.png"));
        fs::write(&path, &bytes).unwrap();
        let mut job = Job::new(path, Origin::Clipboard { seq }, Duration::ZERO);
        let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
            panic!("clipboard job should finish");
        };
        report
    };

    let first = capture(1);
    assert_eq!(first.status, "compressed", "{:?}", first.reason);
    for seq in [2, 3] {
        let reused = capture(seq);
        assert_eq!(reused.status, "skipped");
        assert_eq!(reused.output, first.output);
    }
    fs::remove_file(first.output.unwrap()).unwrap();
    let rebuilt = capture(4);
    assert_eq!(rebuilt.status, "compressed", "{:?}", rebuilt.reason);
    assert!(Path::new(&rebuilt.output.unwrap()).is_file());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn second_run_dedups_by_identity_and_content_and_own_outputs_are_never_reprocessed() {
    let (e, root) = engine("dedup", cfg());
    let src = root.join("in").join("shot.png");
    let bytes = png(600);
    fs::write(&src, &bytes).unwrap();

    let first = e.run_manual(&src, &Overrides::default());
    assert_eq!(first.status, "compressed", "{:?}", first.reason);
    assert_eq!(fs::read(&src).unwrap(), bytes, "original untouched");
    let out = PathBuf::from(first.output.clone().unwrap());

    let again = e.run_manual(&src, &Overrides::default());
    assert_eq!(
        (
            again.status.as_str(),
            again
                .reason
                .as_deref()
                .unwrap_or("")
                .starts_with("already processed")
        ),
        ("skipped", true)
    );

    // The same screenshot arriving under another name (e.g. clipboard vs disk) is recognized by content.
    let copy = root.join("in").join("copy-of-shot.png");
    fs::write(&copy, &bytes).unwrap();
    assert_eq!(e.run_manual(&copy, &Overrides::default()).status, "skipped");

    // Our own output, even renamed, is recognized by its hash and never re-compressed.
    let renamed = root.join("in").join("renamed.png");
    fs::copy(&out, &renamed).unwrap();
    let r = e.run_manual(&renamed, &Overrides::default());
    assert_eq!(
        (r.status.as_str(), r.reason.as_deref()),
        ("skipped", Some("already a generated output"))
    );

    // Only one output exists (no duplicate copies), plus the originals we created.
    let outputs = fs::read_dir(root.join("in"))
        .unwrap()
        .filter(|f| {
            f.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("_compressed")
        })
        .count();
    assert_eq!(outputs, 1);
    let s = e.stats();
    assert_eq!(
        (s.compressed, s.original_bytes, s.output_bytes),
        (1, bytes.len() as u64, fs::metadata(&out).unwrap().len())
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn restart_keeps_dedup_state() {
    let (e, root) = engine("restart", cfg());
    let src = root.join("in").join("a.png");
    fs::write(&src, png(500)).unwrap();
    assert_eq!(
        e.run_manual(&src, &Overrides::default()).status,
        "compressed"
    );
    drop(e);
    let e2 = Engine::new(root.join("data"), cfg());
    assert_eq!(e2.run_manual(&src, &Overrides::default()).status, "skipped");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn changed_settings_reprocess_and_dry_run_records_nothing() {
    let (e, root) = engine("settings", cfg());
    let src = root.join("in").join("a.png");
    fs::write(&src, png(500)).unwrap();
    let dry = e.run_manual(
        &src,
        &Overrides {
            dry_run: true,
            ..Overrides::default()
        },
    );
    assert_eq!(
        (dry.status.as_str(), dry.output.is_none()),
        ("compressed", true)
    );
    assert_eq!(e.stats().compressed, 0, "a dry run is not recorded");
    assert_eq!(
        e.run_manual(&src, &Overrides::default()).status,
        "compressed"
    );
    // different effort = different settings fingerprint = processed again
    let again = e.run_manual(
        &src,
        &Overrides {
            effort: Some(Effort::Maximum),
            ..Overrides::default()
        },
    );
    assert_eq!(again.status, "compressed", "{:?}", again.reason);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn permanent_output_budget_pauses_generation_without_deleting_anything() {
    let mut c = cfg();
    c.storage.permanent_output_budget_mb = 0;
    let (e, root) = engine("budget", c);
    let src = root.join("in").join("a.png");
    fs::write(&src, png(500)).unwrap();
    let r = e.run_manual(&src, &Overrides::default());
    assert_eq!(r.status, "deferred");
    assert!(r.reason.unwrap().contains("budget"));
    assert_eq!(
        fs::read_dir(root.join("in")).unwrap().count(),
        1,
        "nothing written"
    );
    assert_eq!(e.stats().deferred, 1);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn write_failures_are_reported_and_leave_the_original_alone() {
    let (e, root) = engine("writefail", cfg());
    let src = root.join("in").join("a.png");
    let bytes = png(500);
    fs::write(&src, &bytes).unwrap();
    let blocker = root.join("blocker");
    fs::write(&blocker, b"i am a file").unwrap();
    // The output directory would have to be created underneath a regular file.
    let r = e.run_manual(
        &src,
        &Overrides {
            out_dir: Some(blocker.join("sub")),
            ..Overrides::default()
        },
    );
    assert_eq!(r.status, "error");
    assert!(r.reason.unwrap().contains("cannot write output"));
    assert_eq!(fs::read(&src).unwrap(), bytes);
    assert_eq!(e.stats().errors, 1);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn locked_files_are_retried_with_bounded_backoff_then_reported() {
    let (e, root) = engine("locked", cfg());
    let src = root.join("in").join("a.png");
    fs::write(&src, png(500)).unwrap();
    // Exclusive lock: nobody else may open the file.
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&src)
        .unwrap();
    let mut job = Job::new(src.clone(), Origin::Manual, Duration::ZERO);
    let mut delays = Vec::new();
    let last = loop {
        match e.run_job(&mut job, &Overrides::default()) {
            Outcome::Retry {
                kind: RetryKind::Busy,
                delay,
                ..
            } => delays.push(delay.as_millis()),
            Outcome::Retry { .. } => panic!("unexpected resource retry"),
            Outcome::Done(r) => break r,
        }
    };
    assert_eq!(
        delays,
        [500, 1000, 2000, 4000, 8000, 16_000],
        "exponential, six tries"
    );
    assert_eq!(last.status, "error");
    assert!(last.reason.unwrap().contains("locked"));
    drop(lock);
    assert_eq!(
        e.run_manual(&src, &Overrides::default()).status,
        "compressed",
        "works once released"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_file_released_during_retries_is_processed() {
    let (e, root) = engine("released", cfg());
    let src = root.join("in").join("a.png");
    fs::write(&src, png(500)).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&src)
        .unwrap();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        drop(lock);
    });
    let r = e.run_manual(&src, &Overrides::default());
    t.join().unwrap();
    assert_eq!(r.status, "compressed", "{:?}", r.reason);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn folder_rules_filter_extensions_and_excluded_directories_and_route_outputs() {
    let root = temp("rules");
    let watch = root.join("watch");
    let nm = watch.join("node_modules").join("x");
    fs::create_dir_all(&nm).unwrap();
    fs::create_dir_all(watch.join("sub")).unwrap();
    fs::write(watch.join("a.png"), png(500)).unwrap();
    fs::write(watch.join("sub").join("b.png"), png(500)).unwrap();
    fs::write(nm.join("c.png"), png(500)).unwrap();
    fs::write(watch.join("note.txt"), "x").unwrap();
    let mut rule = FolderRule::new(watch.display().to_string());
    let mut found = Vec::new();
    scan(&rule, &watch, &mut found);
    assert_eq!(
        found,
        vec![watch.join("a.png")],
        "non-recursive: top level only"
    );
    rule.recursive = true;
    found.clear();
    scan(&rule, &watch, &mut found);
    found.sort();
    assert_eq!(
        found,
        vec![watch.join("a.png"), watch.join("sub").join("b.png")],
        "node_modules excluded"
    );

    // A rule with a dedicated destination writes there, mirrored keeps the tree.
    init();
    let out = root.join("out");
    let mut c = cfg();
    c.folders.push(FolderRule {
        destination: Destination::Mirrored {
            path: out.display().to_string(),
        },
        recursive: true,
        ..FolderRule::new(watch.display().to_string())
    });
    let e = Engine::new(root.join("data"), c);
    let mut job = Job::new(
        watch.join("sub").join("b.png"),
        Origin::Folder(watch.display().to_string()),
        Duration::ZERO,
    );
    let Outcome::Done(r) = e.run_job(&mut job, &Overrides::default()) else {
        panic!("retry")
    };
    assert_eq!(r.status, "compressed", "{:?}", r.reason);
    // Balanced effort compares PNG and WebP, so the winner may be either.
    let name = if out.join("sub").join("b_compressed.png").exists() {
        "b_compressed.png"
    } else {
        "b_compressed.webp"
    };
    assert!(out.join("sub").join(name).exists());
    assert!(!watch.join("sub").join(name).exists());
    // Files inside an output folder are never picked up again.
    let mut job = Job::new(
        out.join("sub").join(name),
        Origin::Folder(watch.display().to_string()),
        Duration::ZERO,
    );
    let Outcome::Done(r) = e.run_job(&mut job, &Overrides::default()) else {
        panic!("retry")
    };
    assert_eq!(r.status, "skipped");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verified_folder_jobs_archive_the_original_without_overwriting_or_watching_it_again() {
    let root = temp("original-archive");
    let watch = root.join("shots");
    let archive = watch.join("Original");
    fs::create_dir_all(&archive).unwrap();
    fs::write(archive.join("Screenshot.png"), b"existing original").unwrap();
    let source = watch.join("Screenshot.png");
    let bytes = png(600);
    fs::write(&source, &bytes).unwrap();
    let mut config = cfg();
    let rule = FolderRule {
        archive_original: true,
        recursive: true,
        ..FolderRule::new(watch.display().to_string())
    };
    let archive_rule = FolderRule::new(archive.display().to_string());
    config.folders = vec![rule.clone(), archive_rule.clone()];
    init();
    let engine = Engine::new(root.join("data"), config);
    let run = |path: PathBuf, rule: &FolderRule| {
        let mut job = Job::new(path, Origin::Folder(rule.path.clone()), Duration::ZERO);
        let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
            panic!("folder job should finish");
        };
        report
    };

    let report = run(source.clone(), &rule);
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    let output = PathBuf::from(report.output.unwrap());
    assert_eq!(output.parent(), Some(watch.as_path()));
    assert!(output.is_file());
    assert!(!source.exists(), "{:?}", report.reason);
    assert_eq!(
        fs::read(archive.join("Screenshot.png")).unwrap(),
        b"existing original"
    );
    let archived = archive.join("Screenshot (1).png");
    assert_eq!(fs::read(&archived).unwrap(), bytes);

    let mut found = Vec::new();
    scan(&rule, &watch, &mut found);
    assert_eq!(found, vec![output]);
    scan(&archive_rule, &archive, &mut found);
    assert_eq!(found.len(), 1);
    let skipped = run(archived.clone(), &archive_rule);
    assert_eq!(skipped.status, "skipped");
    assert_eq!(fs::read(archived).unwrap(), bytes);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn an_unavailable_original_archive_leaves_the_source_and_optimized_file_in_place() {
    let root = temp("blocked-original-archive");
    fs::write(root.join("Original"), b"do not replace").unwrap();
    let source = root.join("Screenshot.png");
    let bytes = png(600);
    fs::write(&source, &bytes).unwrap();
    let mut config = cfg();
    let mut rule = FolderRule::new(root.display().to_string());
    rule.archive_original = true;
    config.folders.push(rule.clone());
    init();
    let engine = Engine::new(root.join("data"), config);
    let mut job = Job::new(source.clone(), Origin::Folder(rule.path), Duration::ZERO);
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("folder job should finish");
    };
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert!(
        report
            .reason
            .as_deref()
            .unwrap()
            .contains("Original kept in place")
    );
    assert!(Path::new(&report.output.unwrap()).is_file());
    assert_eq!(fs::read(source).unwrap(), bytes);
    assert_eq!(fs::read(root.join("Original")).unwrap(), b"do not replace");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn directory_junctions_are_never_followed() {
    let root = temp("junction");
    let (real, watch) = (root.join("real"), root.join("watch"));
    fs::create_dir_all(&real).unwrap();
    fs::create_dir_all(&watch).unwrap();
    fs::write(real.join("secret.png"), png(500)).unwrap();
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(watch.join("link"))
        .arg(&real)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("skipping: cannot create a junction here");
        return;
    }
    let rule = FolderRule {
        recursive: true,
        ..FolderRule::new(watch.display().to_string())
    };
    let mut found = Vec::new();
    scan(&rule, &watch, &mut found);
    assert!(
        found.is_empty(),
        "a junction to another folder must not be followed: {found:?}"
    );
    let _ = std::process::Command::new("cmd")
        .args(["/C", "rmdir"])
        .arg(watch.join("link"))
        .output();
    let _ = fs::remove_dir_all(root);
}

#[test]
fn maintenance_deletes_expired_outputs_only_for_rules_with_a_retention_policy_and_only_if_unmodified()
 {
    init();
    let root = temp("retention");
    let watch = root.join("watch");
    fs::create_dir_all(&watch).unwrap();
    let mut c = cfg();
    c.folders.push(FolderRule {
        retention_days: Some(0),
        ..FolderRule::new(watch.display().to_string())
    });
    let e = Engine::new(root.join("data"), c);
    let (a, b) = (watch.join("a.png"), watch.join("b.png"));
    fs::write(&a, png(500)).unwrap();
    fs::write(&b, png(520)).unwrap();
    let mut out = Vec::new();
    for p in [&a, &b] {
        let mut job = Job::new(
            p.clone(),
            Origin::Folder(watch.display().to_string()),
            Duration::ZERO,
        );
        let Outcome::Done(r) = e.run_job(&mut job, &Overrides::default()) else {
            panic!()
        };
        assert_eq!(r.status, "compressed", "{:?}", r.reason);
        out.push(PathBuf::from(r.output.unwrap()));
    }
    // The user edited the second output: it must survive.
    fs::write(&out[1], b"user edited this").unwrap();
    e.maintenance();
    assert!(!out[0].exists(), "unmodified expired output removed");
    assert!(out[1].exists(), "modified output kept");
    assert!(a.exists() && b.exists(), "originals are never touched");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn status_reports_idle_and_accounts_for_storage_separately() {
    let (e, root) = engine("status", cfg());
    let src = root.join("in").join("a.png");
    fs::write(&src, png(500)).unwrap();
    e.run_manual(&src, &Overrides::default());
    let s = e.status(Default::default(), 0);
    assert_eq!(s.state, "idle");
    assert_eq!(s.stats.compressed, 1);
    assert!(s.permanent_output_bytes > 0);
    assert_eq!(s.cache_bytes, 0);
    assert!(s.stats.transfer_saved() > 0);
    assert!(s.working_set_mb.is_some());
    let _ = Path::new(&root);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_file_whose_name_says_compressed_is_skipped_and_remembered_unless_forced() {
    let (e, root) = engine("named", cfg());
    let src = root.join("in").join("photo_compressed_by_hand.png");
    fs::write(&src, png(600)).unwrap();
    let r = e.run_manual(&src, &Overrides::default());
    assert_eq!(r.status, "skipped");
    assert!(
        r.reason.as_deref().unwrap().contains("compressed"),
        "{:?}",
        r.reason
    );
    assert_eq!(
        fs::read_dir(root.join("in")).unwrap().count(),
        1,
        "no copy was made"
    );
    // and the automatic path never queues it
    let mut job = Job::new(src.clone(), Origin::Manual, Duration::ZERO);
    let Outcome::Done(again) = e.run_job(&mut job, &Overrides::default()) else {
        panic!()
    };
    assert_eq!(again.status, "skipped");
    let forced = e.run_manual(
        &src,
        &Overrides {
            force: true,
            ..Overrides::default()
        },
    );
    assert_eq!(forced.status, "compressed", "{:?}", forced.reason);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_deleted_copy_is_made_again_on_request_and_unchanged_files_are_known_to_the_watcher() {
    let (e, root) = engine("recreate", cfg());
    let src = root.join("in").join("a.png");
    fs::write(&src, png(600)).unwrap();
    let first = e.run_manual(&src, &Overrides::default());
    assert_eq!(first.status, "compressed");
    let out = PathBuf::from(first.output.unwrap());
    // Unchanged file: the watcher can ignore events for it (cloud-sync "touch" storms).
    let rule = FolderRule::new(root.join("in").display().to_string());
    assert!(e.is_known(&rule, &src));
    // Not recreated by itself...
    fs::remove_file(&out).unwrap();
    assert!(e.is_known(&rule, &src));
    // ...but an explicit request makes it again.
    let again = e.run_manual(&src, &Overrides::default());
    assert_eq!(again.status, "compressed", "{:?}", again.reason);
    assert!(out.exists());
    // A changed file is no longer known.
    fs::write(&src, png(700)).unwrap();
    assert!(!e.is_known(&rule, &src));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn reduced_mode_through_the_engine_marks_the_result_and_reports_the_measured_quality() {
    let mut c = cfg();
    c.mode = mediacompact::config::Mode::Reduced;
    c.quality.reduction_percent = 30;
    c.resources.memory_mb = 512;
    let (e, root) = engine("reduced", c);
    let src = root.join("in").join("shot.png");
    let img = DynamicImage::ImageRgb8(RgbImage::from_fn(640, 400, |x, y| {
        let n = ((x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503))
            .wrapping_mul(2_246_822_519)
            >> 29) as u8;
        image::Rgb([
            ((x * 255 / 640) as u8).saturating_add(n),
            ((y * 255 / 400) as u8).saturating_add(n),
            128 + n,
        ])
    }));
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter)
        .write_image(img.as_bytes(), 640, 400, img.color().into())
        .unwrap();
    fs::write(&src, &buf).unwrap();
    let r = e.run_manual(&src, &Overrides::default());
    assert_eq!(r.status, "compressed", "{:?}", r.reason);
    assert!(r.lossy && r.psnr.unwrap() >= mediacompact::config::target_psnr(30) - 0.1);
    assert!(r.output.unwrap().contains("_reduced"));
    // the reduction can also be chosen per request
    let c2 = e.run_manual(
        &root.join("in").join("shot.png"),
        &Overrides {
            reduction: Some(60),
            mode: Some(mediacompact::config::Mode::Reduced),
            ..Overrides::default()
        },
    );
    assert!(
        matches!(c2.status.as_str(), "compressed" | "skipped"),
        "{c2:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verified_folder_jobs_can_send_the_original_to_the_recycle_bin() {
    let root = temp("original-recycle");
    let source = root.join("Recycle me.png");
    fs::write(&source, png(600)).unwrap();
    let mut config = cfg();
    let mut rule = FolderRule::new(root.display().to_string());
    rule.set_originals(Originals::RecycleBin);
    config.folders.push(rule.clone());
    init();
    let engine = Engine::new(root.join("data"), config);
    let mut job = Job::new(source.clone(), Origin::Folder(rule.path), Duration::ZERO);
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("folder job should finish");
    };
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert!(PathBuf::from(report.output.unwrap()).is_file());
    assert!(!source.exists(), "{:?}", report.reason);
    assert!(report.reason.is_none(), "{:?}", report.reason);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_batch_job_brings_its_own_choice_for_originals() {
    let root = temp("batch-originals");
    let source = root.join("Screenshot.png");
    let bytes = png(600);
    fs::write(&source, &bytes).unwrap();
    init();
    // No folder rule at all: the job's own choice applies.
    let engine = Engine::new(root.join("data"), cfg());
    let mut job = Job::new(source.clone(), Origin::Batch { id: 1 }, Duration::ZERO);
    let mut rule = FolderRule::new(root.display().to_string());
    rule.set_originals(Originals::Archive);
    job.rule = Some(Arc::new(rule));
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("batch job should finish");
    };
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert!(!source.exists());
    assert_eq!(
        fs::read(root.join("Original").join("Screenshot.png")).unwrap(),
        bytes,
        "the archived original is byte-for-byte the same"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn originals_stay_when_the_choice_is_keep() {
    let root = temp("keep-originals");
    let source = root.join("Screenshot.png");
    let bytes = png(600);
    fs::write(&source, &bytes).unwrap();
    init();
    let engine = Engine::new(root.join("data"), cfg());
    let mut job = Job::new(source.clone(), Origin::Batch { id: 1 }, Duration::ZERO);
    job.rule = Some(Arc::new(FolderRule::new(root.display().to_string())));
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("batch job should finish");
    };
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert_eq!(fs::read(&source).unwrap(), bytes);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_batch_moves_originals_to_a_chosen_folder_keeping_sub_folders() {
    let root = temp("batch-originals-folder");
    let nested = root.join("pics").join("2026");
    fs::create_dir_all(&nested).unwrap();
    let source = nested.join("Screenshot.png");
    let bytes = png(600);
    fs::write(&source, &bytes).unwrap();
    init();
    let engine = Engine::new(root.join("data"), cfg());
    let moved = root.join("moved");
    let mut rule = FolderRule::new(root.join("pics").display().to_string());
    rule.recursive = true;
    rule.set_originals(Originals::Archive);
    rule.archive_to = Some(ArchiveTo::Folder {
        path: moved.display().to_string(),
    });
    let mut job = Job::new(source.clone(), Origin::Batch { id: 1 }, Duration::ZERO);
    job.rule = Some(Arc::new(rule));
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("batch job should finish");
    };
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert!(!source.exists(), "{:?}", report.reason);
    assert_eq!(
        fs::read(moved.join("2026").join("Screenshot.png")).unwrap(),
        bytes,
        "the original keeps its place under the chosen folder"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_batch_uses_its_own_sub_folder_names_for_copies_and_originals() {
    let root = temp("batch-subfolders");
    let source = root.join("Screenshot.png");
    let bytes = png(600);
    fs::write(&source, &bytes).unwrap();
    init();
    let engine = Engine::new(root.join("data"), cfg());
    let mut rule = FolderRule::new(root.display().to_string());
    rule.destination = Destination::Subdir {
        name: "Small".into(),
    };
    rule.set_originals(Originals::Archive);
    rule.archive_to = Some(ArchiveTo::Subfolder {
        name: "Before".into(),
    });
    let mut job = Job::new(source.clone(), Origin::Batch { id: 1 }, Duration::ZERO);
    job.rule = Some(Arc::new(rule));
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("batch job should finish");
    };
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    let out = PathBuf::from(report.output.unwrap());
    assert_eq!(out.parent().unwrap(), root.join("Small"));
    assert_eq!(
        fs::read(root.join("Before").join("Screenshot.png")).unwrap(),
        bytes
    );
    let mut again = Vec::new();
    scan(
        &FolderRule {
            recursive: true,
            ..FolderRule::new(root.display().to_string())
        },
        &root,
        &mut again,
    );
    assert!(
        !again.iter().any(|p| p.starts_with(root.join("Before"))),
        "moved originals are never picked up again: {again:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_file_stopped_before_its_worker_starts_ends_as_cancelled() {
    let root = temp("stop-before-start");
    let source = root.join("Screenshot.png");
    let bytes = png(600);
    fs::write(&source, &bytes).unwrap();
    init();
    let engine = Engine::new(root.join("data"), cfg());
    // Nothing is running for it yet (it would be waiting for a free slot or to settle).
    assert!(!engine.cancel(&source));
    let mut job = Job::new(source.clone(), Origin::Batch { id: 1 }, Duration::ZERO);
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("a stopped job should finish");
    };
    assert_eq!(report.status, "cancelled", "{:?}", report.reason);
    assert_eq!(
        fs::read(&source).unwrap(),
        bytes,
        "the picture is untouched"
    );

    // The stop applied to that run only: the next run compresses it.
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("job should finish");
    };
    assert_eq!(report.status, "compressed", "{:?}", report.reason);

    // A stop left over from an earlier run is forgotten when the file is queued again.
    let other = root.join("Other.png");
    fs::write(&other, png(500)).unwrap();
    engine.cancel(&other);
    engine.forget_stop(&other);
    let mut job = Job::new(other.clone(), Origin::Batch { id: 2 }, Duration::ZERO);
    let Outcome::Done(report) = engine.run_job(&mut job, &Overrides::default()) else {
        panic!("job should finish");
    };
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    let _ = fs::remove_dir_all(root);
}
