//! Queue, resource governor, dedup index and cache cleanup.

use mediacompact::config::{BatterySaverAction, Config};
use mediacompact::queue::{Area, Hold, Job, Origin, Push, Queue, QueueEvent, Work};
use mediacompact::resources::{Decision, Snapshot, decide};
use mediacompact::storage::cache::{self, CACHE_PREFIX};
use mediacompact::storage::index::{Entry, Index, hash_bytes, hash_file, now_secs};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

fn temp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mediacompact-state-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn job(p: &str, delay_ms: u64) -> Job {
    Job::new(
        PathBuf::from(p),
        Origin::Folder("D:\\w".into()),
        Duration::from_millis(delay_ms),
    )
}

// ---------- queue ----------

#[test]
fn queue_is_bounded_and_flags_overflow_for_reconciliation() {
    let q = Queue::new(32);
    let mut dropped = 0;
    for i in 0..1000 {
        if q.push(job(&format!("D:\\w\\{i}.png"), 0)) == Push::Dropped {
            dropped += 1;
        }
    }
    let s = q.stats();
    assert_eq!(s.queued, 32, "queue never grows past its bound");
    assert_eq!(dropped, 968);
    assert_eq!(s.dropped, 968);
    assert_eq!(s.peak, 32);
    // Drain the queue; once idle, the folder that lost events is reported for a rescan.
    for _ in 0..32 {
        match q.pop() {
            Some(Work::Job(j)) => q.finish(&j.path),
            _ => panic!("expected a job"),
        }
    }
    match q.pop() {
        Some(Work::Reconcile(rules)) => assert_eq!(rules[0].0, "D:\\w"),
        _ => panic!("expected reconciliation"),
    }
}

#[test]
fn repeated_events_for_one_path_become_a_single_job_and_push_the_deadline_out() {
    let q = Queue::new(8);
    assert_eq!(q.push(job("D:\\w\\a.png", 0)), Push::Queued);
    for _ in 0..50 {
        assert_eq!(q.push(job("D:\\w\\a.png", 150)), Push::Coalesced);
    }
    let s = q.stats();
    assert_eq!((s.queued, s.coalesced), (1, 50));
    let started = Instant::now();
    let Some(Work::Job(_)) = q.pop() else {
        panic!()
    };
    assert!(
        started.elapsed() >= Duration::from_millis(120),
        "debounced by the latest event"
    );
}

#[test]
fn event_during_processing_is_not_lost() {
    let q = Queue::new(8);
    q.push(job("D:\\w\\a.png", 0));
    let Some(Work::Job(j)) = q.pop() else {
        panic!()
    };
    assert_eq!(q.push(job("D:\\w\\a.png", 0)), Push::Coalesced);
    q.finish(&j.path);
    assert_eq!(
        q.stats().queued,
        1,
        "re-queued after the running job finished"
    );
}

#[test]
fn pause_blocks_consumers_until_resume_and_shutdown_releases_them() {
    let q = Arc::new(Queue::new(8));
    q.set_paused(true);
    q.push(job("D:\\w\\a.png", 0));
    let q2 = q.clone();
    let t = std::thread::spawn(move || q2.pop().is_some());
    std::thread::sleep(Duration::from_millis(150));
    assert!(!t.is_finished(), "paused queue hands out nothing");
    q.set_paused(false);
    assert!(t.join().unwrap());
    let q3 = q.clone();
    let t = std::thread::spawn(move || q3.pop().is_none());
    std::thread::sleep(Duration::from_millis(100));
    q.shutdown();
    assert!(t.join().unwrap());
}

#[test]
fn timed_pause_ends_by_itself_and_releases_the_waiting_job() {
    let q = Arc::new(Queue::new(8));
    q.pause(
        &Area::ALL,
        Hold::Until(Instant::now() + Duration::from_millis(300)),
    );
    assert!(q.stats().paused);
    assert!(q.stats().resumes_in_secs.is_some());
    q.push(job("D:\\w\\a.png", 0));
    let q2 = q.clone();
    let t = std::thread::spawn(move || matches!(q2.pop(), Some(Work::Job(_))));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!t.is_finished(), "nothing runs during the pause");
    assert!(t.join().unwrap(), "the job runs once the pause ends");
    let s = q.stats();
    assert!(!s.paused && s.resumes_in_secs.is_none());
}

#[test]
fn resuming_early_cancels_a_timed_pause() {
    let q = Queue::new(8);
    q.pause(
        &Area::ALL,
        Hold::Until(Instant::now() + Duration::from_secs(600)),
    );
    q.resume(&Area::ALL);
    assert!(!q.is_paused(Area::Clipboard));
    assert!(q.stats().resumes_in_secs.is_none());
}

#[test]
fn pausing_one_area_holds_only_its_jobs() {
    let q = Arc::new(Queue::new(8));
    q.pause(&[Area::Folders], Hold::Resume);
    q.push(job("D:\\w\\folder.png", 0));
    q.push(Job::new(
        PathBuf::from("C:\\cache\\clip.png"),
        Origin::Clipboard { seq: 7 },
        Duration::ZERO,
    ));
    let Some(Work::Job(first)) = q.pop() else {
        panic!()
    };
    assert_eq!(first.origin, Origin::Clipboard { seq: 7 });
    let s = q.stats();
    assert!(s.paused_folders && !s.paused_clipboard && !s.paused);
    let q2 = q.clone();
    let t = std::thread::spawn(move || q2.pop().is_some());
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        !t.is_finished(),
        "the folder job waits while folders are paused"
    );
    q.resume(&[Area::Folders]);
    assert!(t.join().unwrap());
}

#[test]
fn catch_up_scans_wait_while_folders_are_paused() {
    let q = Arc::new(Queue::new(8));
    q.pause(&[Area::Folders], Hold::Restart);
    q.mark_overflow("D:\\w", SystemTime::now());
    let q2 = q.clone();
    let t = std::thread::spawn(move || matches!(q2.pop(), Some(Work::Reconcile(_))));
    std::thread::sleep(Duration::from_millis(150));
    assert!(!t.is_finished());
    q.resume(&[Area::Folders]);
    assert!(t.join().unwrap());
}

#[test]
fn wait_while_paused_returns_when_the_area_resumes() {
    let q = Arc::new(Queue::new(8));
    q.pause(
        &[Area::Batches],
        Hold::Until(Instant::now() + Duration::from_millis(200)),
    );
    assert!(!q.is_paused(Area::Clipboard));
    let started = Instant::now();
    assert!(q.wait_while_paused(Area::Batches));
    assert!(started.elapsed() >= Duration::from_millis(150));
    q.pause(&[Area::Batches], Hold::Resume);
    let q2 = q.clone();
    let t = std::thread::spawn(move || q2.wait_while_paused(Area::Batches));
    std::thread::sleep(Duration::from_millis(100));
    q.shutdown();
    assert!(!t.join().unwrap(), "shutdown releases a waiting batch");
}

fn batch(p: &str) -> Job {
    Job::new(PathBuf::from(p), Origin::Batch { id: 1 }, Duration::ZERO)
}

fn next_path(q: &Queue) -> PathBuf {
    match q.pop() {
        Some(Work::Job(j)) => {
            q.finish(&j.path);
            j.path
        }
        _ => panic!("expected a job"),
    }
}

#[test]
fn batches_are_not_limited_by_the_event_queue_bound() {
    let q = Queue::new(2);
    for i in 0..50 {
        assert_eq!(q.push(batch(&format!("D:\\b\\{i}.png"))), Push::Queued);
    }
    assert_eq!(q.push(job("D:\\w\\a.png", 0)), Push::Queued);
    assert_eq!(q.push(job("D:\\w\\b.png", 0)), Push::Queued);
    assert_eq!(
        q.push(job("D:\\w\\c.png", 0)),
        Push::Dropped,
        "folder events keep their own bound"
    );
}

#[test]
fn run_next_and_run_last_reorder_waiting_items() {
    let q = Queue::new(8);
    for n in ["a", "b", "c", "d"] {
        q.push(batch(&format!("D:\\b\\{n}.png")));
    }
    q.move_to_front(&[PathBuf::from("D:\\b\\c.png")]);
    q.move_to_back(&[PathBuf::from("D:\\b\\a.png")]);
    let order: Vec<PathBuf> = q.waiting().into_iter().map(|(p, _)| p).collect();
    let expect: Vec<PathBuf> = ["c", "b", "d", "a"]
        .iter()
        .map(|n| PathBuf::from(format!("D:\\b\\{n}.png")))
        .collect();
    assert_eq!(order, expect);
    q.push(batch("D:\\b\\e.png"));
    let run: Vec<PathBuf> = (0..5).map(|_| next_path(&q)).collect();
    assert_eq!(run[0], expect[0], "run next goes first");
    assert_eq!(
        run[4],
        PathBuf::from("D:\\b\\a.png"),
        "run last stays last, after newer work"
    );
}

#[test]
fn removed_items_never_run_and_observers_hear_about_it() {
    let q = Queue::new(8);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    q.set_observer(Arc::new(move |e| s2.lock().unwrap().push(e)));
    q.push(batch("D:\\b\\a.png"));
    q.push(batch("D:\\b\\b.png"));
    let removed = q.remove(&[PathBuf::from("D:\\b\\a.png")]);
    assert_eq!(removed.len(), 1);
    assert_eq!(next_path(&q), PathBuf::from("D:\\b\\b.png"));
    assert!(q.is_idle());
    let events = seen.lock().unwrap().clone();
    assert_eq!(
        events,
        vec![
            QueueEvent::Queued(PathBuf::from("D:\\b\\a.png"), Area::Batches),
            QueueEvent::Queued(PathBuf::from("D:\\b\\b.png"), Area::Batches),
            QueueEvent::Removed(PathBuf::from("D:\\b\\a.png")),
            QueueEvent::Started(PathBuf::from("D:\\b\\b.png")),
        ]
    );
}

#[test]
fn clear_waiting_empties_the_queue_but_not_running_work() {
    let q = Queue::new(8);
    q.push(batch("D:\\b\\a.png"));
    q.push(batch("D:\\b\\b.png"));
    let Some(Work::Job(running)) = q.pop() else {
        panic!()
    };
    assert_eq!(q.clear_waiting().len(), 1);
    assert_eq!(q.stats().queued, 0);
    assert_eq!(
        q.stats().in_flight,
        1,
        "the running job is stopped separately"
    );
    q.finish(&running.path);
}

#[test]
fn requeue_is_allowed_when_full_and_delays_the_job() {
    let q = Queue::new(1);
    q.push(job("D:\\w\\a.png", 0));
    let Some(Work::Job(j)) = q.pop() else {
        panic!()
    };
    q.push(job("D:\\w\\b.png", 0)); // fills the queue while a.png runs
    q.requeue(j, Duration::from_millis(100));
    assert_eq!(q.stats().queued, 2);
}

// ---------- governor ----------

fn healthy() -> Snapshot {
    Snapshot {
        free_ram_mb: 4000,
        cpu_percent: 10,
        free_disk_mb: 50_000,
        battery_saver: false,
        on_battery: false,
    }
}

#[test]
fn governor_follows_the_prd_thresholds() {
    let cfg = Config::default();
    assert_eq!(decide(&cfg, &healthy(), 0), Decision::Go { eco: false });
    let s = |f: &dyn Fn(&mut Snapshot)| {
        let mut x = healthy();
        f(&mut x);
        decide(&cfg, &x, 0)
    };
    assert!(
        matches!(s(&|x| x.free_ram_mb = 511), Decision::Defer(_)),
        "below 512 MB RAM: defer"
    );
    assert!(
        matches!(s(&|x| x.free_ram_mb = 255), Decision::Suspend(_)),
        "below 256 MB RAM: suspend"
    );
    assert!(
        matches!(s(&|x| x.cpu_percent = 86), Decision::Defer(_)),
        "above 85% CPU: defer"
    );
    assert_eq!(s(&|x| x.cpu_percent = 85), Decision::Go { eco: false });
    assert!(
        matches!(s(&|x| x.free_disk_mb = 499), Decision::Suspend(_)),
        "below 500 MB disk: suspend"
    );
    assert_eq!(
        s(&|x| x.battery_saver = true),
        Decision::Go { eco: true },
        "battery saver: Eco"
    );
}

#[test]
fn governor_accounts_for_candidate_headroom_and_battery_options() {
    let mut cfg = Config::default();
    let mut snap = healthy();
    snap.free_disk_mb = 520;
    assert!(
        matches!(decide(&cfg, &snap, 100), Decision::Suspend(_)),
        "500 MB floor + 100 MB candidate"
    );
    assert_eq!(decide(&cfg, &snap, 10), Decision::Go { eco: false });
    cfg.resources.battery_saver = BatterySaverAction::Pause;
    snap = Snapshot {
        battery_saver: true,
        ..healthy()
    };
    assert!(matches!(decide(&cfg, &snap, 0), Decision::Suspend(_)));
    cfg.resources.pause_on_battery = true;
    snap = Snapshot {
        on_battery: true,
        ..healthy()
    };
    assert!(matches!(decide(&cfg, &snap, 0), Decision::Suspend(_)));
    // thresholds are configurable
    cfg.resources.min_free_ram_mb = 100;
    cfg.resources.suspend_free_ram_mb = 50;
    cfg.resources.pause_on_battery = false;
    snap = Snapshot {
        free_ram_mb: 200,
        ..healthy()
    };
    assert_eq!(decide(&cfg, &snap, 0), Decision::Go { eco: false });
}

#[test]
fn real_snapshot_reports_plausible_values() {
    let s = mediacompact::resources::snapshot(&std::env::temp_dir());
    assert!(s.free_ram_mb > 0 && s.free_ram_mb < 10_000_000);
    assert!(s.cpu_percent <= 100);
    assert!(s.free_disk_mb > 0);
}

// ---------- index ----------

fn entry(src: &str, hash: &str, fp: &str, out: Option<&str>) -> Entry {
    Entry {
        t: now_secs(),
        src: src.into(),
        ident: format!("1000:{src}"),
        hash: hash.into(),
        fp: fp.into(),
        status: if out.is_some() {
            "compressed"
        } else {
            "skipped"
        }
        .into(),
        reason: None,
        out: out.map(Into::into),
        out_hash: out.map(|o| hash_bytes(o.as_bytes())),
        cache: false,
        orig: 1000,
        size: 400,
        keep_days: None,
    }
}

#[test]
fn index_dedups_by_identity_and_by_content_and_survives_restart() {
    let dir = temp("index");
    let path = dir.join("index.json");
    let mut idx = Index::load(path.clone(), 500, 2);
    idx.record(entry("D:\\a.png", "h1", "fp", Some("D:\\a_compressed.png")));
    assert!(
        idx.by_identity(Path::new("D:\\a.png"), "1000:D:\\a.png", "fp", true)
            .is_some()
    );
    assert!(
        idx.by_identity(
            Path::new("D:\\a.png"),
            "1000:D:\\a.png",
            "other-settings",
            true
        )
        .is_none(),
        "settings change re-processes"
    );
    assert!(
        idx.by_identity(Path::new("D:\\a.png"), "999:changed", "fp", true)
            .is_none(),
        "modified file re-processes"
    );
    assert!(
        idx.by_hash("h1", "fp").is_some(),
        "same content under a different name"
    );
    assert!(idx.is_own_output(&hash_bytes(b"D:\\a_compressed.png")));
    idx.save().unwrap();

    let again = Index::load(path, 500, 2);
    assert!(again.by_hash("h1", "fp").is_some(), "survives restart");
    assert_eq!(again.stats().compressed, 1);
    assert_eq!(again.stats().transfer_saved(), 600);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn index_is_bounded_by_entry_count_and_by_size() {
    let dir = temp("bounded");
    let mut idx = Index::load(dir.join("index.json"), 500, 2);
    for i in 0..2000 {
        idx.record(entry(
            &format!("D:\\{i}.png"),
            &format!("h{i}"),
            "fp",
            Some(&format!("D:\\{i}_c.png")),
        ));
    }
    assert_eq!(idx.entries().count(), 500);
    assert!(
        idx.by_hash("h1999", "fp").is_some() && idx.by_hash("h0", "fp").is_none(),
        "oldest entries are forgotten first"
    );
    idx.save().unwrap();
    assert!(fs::metadata(dir.join("index.json")).unwrap().len() <= 2 * 1024 * 1024);

    // A tiny size budget trims below the entry limit.
    let mut small = Index::load(dir.join("small.json"), 500, 0);
    for i in 0..50 {
        small.record(entry(&format!("D:\\{i}.png"), &format!("h{i}"), "fp", None));
    }
    assert_eq!(small.entries().count(), 1);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn corrupt_index_is_set_aside_not_fatal() {
    let dir = temp("corrupt");
    let path = dir.join("index.json");
    fs::write(&path, "{ this is not json").unwrap();
    let idx = Index::load(path.clone(), 500, 2);
    assert_eq!(idx.entries().count(), 0);
    assert!(dir.join("index.json.bad").exists());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn permanent_output_accounting_ignores_cache_and_missing_files() {
    let dir = temp("budget");
    let (a, b, c) = (
        dir.join("a_c.png"),
        dir.join("b_c.png"),
        dir.join("gone_c.png"),
    );
    fs::write(&a, vec![0u8; 1000]).unwrap();
    fs::write(&b, vec![0u8; 500]).unwrap();
    let mut idx = Index::load(dir.join("index.json"), 500, 2);
    idx.record(entry("D:\\a.png", "h1", "fp", Some(a.to_str().unwrap())));
    let mut cached = entry("D:\\b.png", "h2", "fp", Some(b.to_str().unwrap()));
    cached.cache = true;
    idx.record(cached);
    idx.record(entry("D:\\c.png", "h3", "fp", Some(c.to_str().unwrap())));
    assert_eq!(idx.permanent_output_bytes(), 1000);
    assert_eq!(
        idx.latest_output(),
        Some(b),
        "latest existing output (cache included); the deleted file is skipped"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn retention_only_lists_outputs_of_rules_that_opted_in_and_are_old_enough() {
    let dir = temp("retention");
    let mut idx = Index::load(dir.join("index.json"), 500, 2);
    let mut old = entry("D:\\a.png", "h1", "fp", Some("D:\\a_c.png"));
    old.t = now_secs() - 40 * 86_400;
    old.keep_days = Some(30);
    let mut recent = entry("D:\\b.png", "h2", "fp", Some("D:\\b_c.png"));
    recent.keep_days = Some(30);
    let mut no_policy = entry("D:\\c.png", "h3", "fp", Some("D:\\c_c.png"));
    no_policy.t = now_secs() - 400 * 86_400;
    idx.record(old);
    idx.record(recent);
    idx.record(no_policy);
    let expired = idx.expired_outputs(now_secs());
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].0, PathBuf::from("D:\\a_c.png"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn hashing_is_content_based_and_streaming() {
    let dir = temp("hash");
    let f = dir.join("x.bin");
    fs::write(&f, vec![7u8; 300_000]).unwrap();
    assert_eq!(hash_file(&f).unwrap(), hash_bytes(&vec![7u8; 300_000]));
    let _ = fs::remove_dir_all(dir);
}

// ---------- cache ----------

fn make(dir: &Path, name: &str, size: usize, age_hours: u64) {
    fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    fs::write(&p, vec![1u8; size]).unwrap();
    let t = SystemTime::now() - Duration::from_secs(age_hours * 3600);
    fs::File::options()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

#[test]
fn cache_cleanup_removes_only_owned_expired_files_and_enforces_the_size_limit() {
    let data = temp("cache");
    let cdir = cache::cache_dir(&data);
    let cfg = Config::default(); // 24 h retention, 50 MB cache
    make(&cdir, &format!("{CACHE_PREFIX}old.png"), 1000, 30);
    make(&cdir, &format!("{CACHE_PREFIX}new.png"), 1000, 1);
    make(&cdir, ".x.123.mediacompact-tmp", 10, 0); // fresh temp: left alone
    make(&cdir, ".y.123.mediacompact-tmp", 10, 2); // stale temp: removed (older than 10 minutes)
    make(&cdir, "someone-elses.png", 1000, 500); // not ours: never touched
    let r = cache::clean(&data, &cfg, SystemTime::now(), None);
    assert_eq!(r.removed_files, 2);
    assert!(!cdir.join(format!("{CACHE_PREFIX}old.png")).exists());
    assert!(cdir.join(format!("{CACHE_PREFIX}new.png")).exists());
    assert!(
        cdir.join("someone-elses.png").exists(),
        "files this app did not create are never deleted"
    );

    // Size limit: 1 MB cache, three 600 KB files, oldest go first, `keep` is protected.
    let mut small = Config::default();
    small.clipboard.cache_mb = 1;
    let _ = fs::remove_dir_all(&cdir);
    make(&cdir, &format!("{CACHE_PREFIX}1.png"), 600_000, 5);
    make(&cdir, &format!("{CACHE_PREFIX}2.png"), 600_000, 3);
    make(&cdir, &format!("{CACHE_PREFIX}3.png"), 600_000, 1);
    let keep = cdir.join(format!("{CACHE_PREFIX}1.png"));
    let r = cache::clean(&data, &small, SystemTime::now(), Some(&keep));
    assert!(keep.exists(), "latest optimized output is protected");
    assert!(r.cache_bytes_after <= 1_200_000);
    assert!(r.removed_files >= 1);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn month_keys_and_the_monthly_upload_counter_roll_over() {
    use mediacompact::storage::index::month_key;
    assert_eq!(month_key(0), "1970-01");
    assert_eq!(month_key(1_797_565_294), "2026-12");
    assert_eq!(month_key(1_798_761_599), "2026-12"); // 2026-12-31 23:59:59 UTC
    assert_eq!(month_key(1_798_761_600), "2027-01");
    assert_eq!(month_key(1_709_164_800), "2024-02"); // leap-year February
    let dir = temp("monthly");
    let mut idx = Index::load(dir.join("index.json"), 500, 2);
    let (dec, jan) = (1_797_565_294u64, 1_798_761_600u64);
    assert_eq!(idx.external_used(dec), 0);
    idx.note_external_use(dec);
    idx.note_external_use(dec + 10);
    assert_eq!(idx.external_used(dec), 2);
    assert_eq!(idx.external_used(jan), 0, "a new month starts at zero");
    idx.note_external_use(jan);
    assert_eq!(idx.external_used(jan), 1);
    idx.save().unwrap();
    assert_eq!(
        Index::load(dir.join("index.json"), 500, 2).external_used(jan),
        1,
        "survives restart"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn back_to_back_resource_checks_do_not_each_wait_for_a_cpu_sample() {
    // A burst of quick jobs checks the governor between every job. Only the first check may take a
    // measurement; the rest reuse it (this once cost 0.3 s per job and made a 1,000-file burst take
    // five minutes instead of 25 seconds).
    let dir = std::env::temp_dir();
    let _ = mediacompact::resources::snapshot(&dir);
    let t = std::time::Instant::now();
    for _ in 0..30 {
        let _ = mediacompact::resources::snapshot(&dir);
    }
    assert!(
        t.elapsed() < Duration::from_secs(3),
        "30 checks took {:?}",
        t.elapsed()
    );
}
