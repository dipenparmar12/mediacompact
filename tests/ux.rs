//! Post-compression file safety and resource-aware parallelism.

use mediacompact::config::Config;
use mediacompact::job::Report;
use mediacompact::progress::Outcome;
use mediacompact::resources::{Snapshot, decide_parallel};
use mediacompact::storage::archive::replace_verified;
use mediacompact::storage::index::hash_bytes;
use std::fs;
use std::path::PathBuf;

fn temp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mediacompact-ux-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn snap(free_ram_mb: u64, cpu_percent: u32) -> Snapshot {
    Snapshot {
        free_ram_mb,
        cpu_percent,
        free_disk_mb: u64::MAX,
        battery_saver: false,
        on_battery: false,
    }
}

#[test]
fn parallel_limit_follows_configured_workers_and_resource_headroom() {
    let mut cfg = Config::default();
    cfg.resources.workers = 4;
    cfg.resources.min_free_ram_mb = 512;
    cfg.resources.cpu_defer_percent = 85;
    assert_eq!(decide_parallel(&cfg, &snap(8000, 10)), 4);
    // Plenty of RAM but a busy CPU: fewer workers, never zero.
    assert_eq!(decide_parallel(&cfg, &snap(8000, 90)), 1);
    assert_eq!(decide_parallel(&cfg, &snap(8000, 70)), 3);
    // Low RAM scales down.
    assert_eq!(decide_parallel(&cfg, &snap(1500, 10)), 2);
    assert_eq!(decide_parallel(&cfg, &snap(700, 10)), 1);
    // Single worker is always one.
    cfg.resources.workers = 1;
    assert_eq!(decide_parallel(&cfg, &snap(8000, 0)), 1);
}

#[test]
fn replace_verified_swaps_in_the_verified_copy_and_checks_both_files() {
    let dir = temp("replace");
    let src = dir.join("shot.png");
    let out = dir.join("shot_compressed.png");
    let original = b"original bytes that are larger".to_vec();
    let smaller = b"smaller bytes".to_vec();
    fs::write(&src, &original).unwrap();
    fs::write(&out, &smaller).unwrap();
    let sh = hash_bytes(&original);
    let oh = hash_bytes(&smaller);

    // Wrong hash: nothing changes.
    assert!(replace_verified(&src, "not-the-hash", &out, &oh).is_err());
    assert_eq!(fs::read(&src).unwrap(), original);

    replace_verified(&src, &sh, &out, &oh).unwrap();
    assert_eq!(fs::read(&src).unwrap(), smaller, "original holds the copy");
    // No temp file left behind.
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("mediacompact-replace-tmp"))
        .collect();
    assert!(leftovers.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn compressed_outcome_keeps_the_hashes_needed_for_safe_file_management() {
    let mut r = Report::with(std::path::Path::new("D:\\a.png"), "compressed", "");
    r.original_bytes = Some(1000);
    r.output_bytes = Some(400);
    r.output = Some("D:\\a_compressed.png".into());
    r.source_hash = Some("src".into());
    r.output_hash = Some("out".into());
    r.verified = true;
    match Outcome::from_report(&r) {
        Outcome::Smaller {
            before,
            after,
            source_hash,
            output_hash,
            verified,
            ..
        } => {
            assert_eq!((before, after), (1000, 400));
            assert_eq!(source_hash.as_deref(), Some("src"));
            assert_eq!(output_hash.as_deref(), Some("out"));
            assert!(verified);
        }
        other => panic!("expected Smaller, got {other:?}"),
    }
}
