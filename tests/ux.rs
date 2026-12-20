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

#[test]
fn drop_start_setting_defaults_on_and_parses_off() {
    let cfg = Config::default();
    assert!(cfg.start_on_drop);
    let off: Config = serde_json::from_str(r#"{"start_on_drop": false}"#).unwrap();
    assert!(!off.start_on_drop);
    assert!(off.context_menu.enabled == false, "context menu starts off");
}

#[test]
fn context_menu_plan_registers_and_cleans_up_expected_entries() {
    use mediacompact::app::context_menu::{RegOp, plan};
    use mediacompact::config::ContextMenu;
    let exe = PathBuf::from(r"C:\Apps\MediaCompact\mediacompact-tray.exe");
    let mut cfg = Config::default();
    // Off: only removals, no writes.
    let off = plan(&cfg, &exe);
    assert!(off.iter().all(|op| matches!(op, RegOp::DeleteTree(_))));
    assert!(off.len() >= 5 * 4);

    cfg.context_menu = ContextMenu {
        enabled: true,
        as_submenu: true,
        recursive_folders: true,
        file_types: vec!["png".into()],
        ..ContextMenu::default()
    };
    let ops = plan(&cfg, &exe);
    let has = |path: &str, name: &str, value: &str| {
        ops.iter().any(|op| {
            matches!(op, RegOp::SetString { path: p, name: n, value: v }
                if p == path && n == name && v == value)
        })
    };
    assert!(has(
        r"Software\Classes\SystemFileAssociations\.png\shell\MediaCompact",
        "Icon",
        exe.to_string_lossy().as_ref()
    ));
    assert!(has(
        r"Software\Classes\SystemFileAssociations\.png\shell\MediaCompact",
        "SubCommands",
        ""
    ));
    // A cascading menu parent must not set its default value.
    assert!(!ops.iter().any(|op| matches!(op,
        RegOp::SetString { path, name, .. }
            if path == r"Software\Classes\SystemFileAssociations\.png\shell\MediaCompact"
                && name.is_empty())));
    assert!(has(
        r"Software\Classes\SystemFileAssociations\.png\shell\MediaCompact\shell\Compress\command",
        "",
        &format!("\"{}\" --context compress \"%1\"", exe.display())
    ));
    assert!(has(
        r"Software\Classes\SystemFileAssociations\.png\shell\MediaCompact\shell\CompressOptions\command",
        "",
        &format!("\"{}\" --context options \"%1\"", exe.display())
    ));
    assert!(has(
        r"Software\Classes\Directory\shell\MediaCompact\shell\CompressFolder\command",
        "",
        &format!("\"{}\" --context folder --recursive \"%1\"", exe.display())
    ));
    assert!(has(
        r"Software\Classes\Directory\Background\shell\MediaCompact\shell\CompressFolder\command",
        "",
        &format!("\"{}\" --context folder --recursive \"%V\"", exe.display())
    ));
    // Only the enabled picture type gets entries.
    assert!(!ops.iter().any(|op| matches!(op,
        RegOp::SetString { path, .. } if path.contains(r"\.jpg\shell\MediaCompact") && !path.ends_with("MediaCompact"))));
    assert!(!ops.iter().any(|op| matches!(op,
        RegOp::SetString { path, name, .. } if path == r"Software\Classes\SystemFileAssociations\.jpg\shell\MediaCompact" && name == "Icon")));

    // Individual entries layout.
    cfg.context_menu.as_submenu = false;
    let ops2 = plan(&cfg, &exe);
    let has2 = |path: &str, name: &str, value: &str| {
        ops2.iter().any(|op| {
            matches!(op, RegOp::SetString { path: p, name: n, value: v }
                if p == path && n == name && v == value)
        })
    };
    assert!(has2(
        r"Software\Classes\SystemFileAssociations\.png\shell\MediaCompact.Compress",
        "MultiSelectModel",
        "Player"
    ));
    assert!(has2(
        r"Software\Classes\SystemFileAssociations\.png\shell\MediaCompact.Compress\command",
        "",
        &format!("\"{}\" --context compress \"%1\"", exe.display())
    ));
}

#[test]
fn context_quick_rule_uses_the_profile_and_keeps_originals() {
    use mediacompact::app::context_menu::quick_rule;
    use mediacompact::config::{Destination, Format, Mode, Originals};
    let mut cfg = Config::default();
    cfg.context_menu.profile_mode = Mode::Reduced;
    cfg.context_menu.profile_reduction_percent = 25;
    cfg.context_menu.profile_format = Format::Webp;
    cfg.context_menu.profile_output = r"D:\Small".into();
    let rule = quick_rule(&cfg);
    assert_eq!(rule.mode, Some(Mode::Reduced));
    assert_eq!(rule.reduction_percent, Some(25));
    assert_eq!(rule.format, Some(Format::Webp));
    assert_eq!(rule.originals(), Originals::Keep);
    assert_eq!(
        rule.destination,
        Destination::Dedicated {
            path: r"D:\Small".into()
        }
    );
}

#[test]
fn pixel_fingerprint_matches_full_rgba16_hash_for_all_integer_layouts() {
    use image::{DynamicImage, ImageBuffer, Luma, LumaA, Rgb, Rgba};
    use mediacompact::compression::verifier;
    let (w, h) = (13u32, 9u32);
    let g = |x: u32, y: u32, m: u32| ((x * 17 + y * 5 + 3) % m) as u8;
    let g16 = |x: u32, y: u32, m: u32| ((x * 5003 + y * 3001 + 7) % m) as u16;
    let images = [
        DynamicImage::ImageLuma8(ImageBuffer::from_fn(w, h, |x, y| Luma([g(x, y, 256)]))),
        DynamicImage::ImageLumaA8(ImageBuffer::from_fn(w, h, |x, y| {
            LumaA([g(x, y, 256), g(x + 2, y, 256)])
        })),
        DynamicImage::ImageRgb8(ImageBuffer::from_fn(w, h, |x, y| {
            Rgb([g(x, y, 256), g(x + 4, y, 256), g(x, y + 6, 256)])
        })),
        DynamicImage::ImageRgba8(ImageBuffer::from_fn(w, h, |x, y| {
            Rgba([
                g(x, y, 256),
                g(x + 4, y, 256),
                g(x, y + 6, 256),
                g(x + 7, y, 256),
            ])
        })),
        DynamicImage::ImageLuma16(ImageBuffer::from_fn(w, h, |x, y| {
            Luma([g16(x, y, 65536)])
        })),
        DynamicImage::ImageLumaA16(ImageBuffer::from_fn(w, h, |x, y| {
            LumaA([g16(x, y, 65536), g16(x + 2, y, 65536)])
        })),
        DynamicImage::ImageRgb16(ImageBuffer::from_fn(w, h, |x, y| {
            Rgb([
                g16(x, y, 65536),
                g16(x + 4, y, 65536),
                g16(x, y + 6, 65536),
            ])
        })),
        DynamicImage::ImageRgba16(ImageBuffer::from_fn(w, h, |x, y| {
            Rgba([
                g16(x, y, 65536),
                g16(x + 4, y, 65536),
                g16(x, y + 6, 65536),
                g16(x + 7, y, 65536),
            ])
        })),
    ];
    for img in &images {
        let expected = DynamicImage::ImageRgba16(img.to_rgba16());
        let want = blake3::hash(expected.as_bytes());
        let got = verifier::fingerprint(img, mediacompact::config::Mode::PixelLossless);
        assert_eq!(got.pixels, *want.as_bytes(), "{:?}", img.color());
    }
}
