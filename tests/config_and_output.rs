use mediacompact::compression::OutFormat;
use mediacompact::config::{
    ArchiveTo, Config, Destination, Effort, FolderRule, MOD_ALT, MOD_CONTROL, MOD_SHIFT, Mode,
    Originals, parse_hotkey, validate_suffix, validate_template,
};
use mediacompact::storage::output::{destination_dir, is_own_output, output_name, publish};
use std::fs;
use std::path::{Path, PathBuf};

fn temp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mediacompact-cfg-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

/// The default configuration block from the PRD, verbatim.
const PRD_DEFAULT_JSON: &str = r#"{
  "schema_version": 1,
  "startup": false,
  "effort": "balanced",
  "mode": "strict_lossless",
  "format": "smallest_compatible",
  "suffix": "_compressed",
  "clipboard": {"enabled": true, "mode": "preserve", "save_original": false, "cache_mb": 50, "retention_hours": 24},
  "folders": [],
  "resources": {"workers": 2, "queue_limit": 32, "memory_mb": 128, "min_free_ram_mb": 512, "min_free_disk_mb": 500, "timeout_seconds": 120},
  "eligibility": {"min_input_kb": 100, "min_savings_percent": 5, "min_savings_kb": 10, "max_input_mb": 50, "max_megapixels": 20},
  "storage": {"permanent_output_budget_mb": 250, "history_limit": 500, "history_mb": 2, "logs_mb": 2},
  "notifications": false
}"#;

/// True if every value in `expected` appears unchanged in `actual` (extra keys are allowed).
fn is_subset(expected: &serde_json::Value, actual: &serde_json::Value) -> bool {
    match (expected, actual) {
        (serde_json::Value::Object(e), serde_json::Value::Object(a)) => e
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|av| is_subset(v, av))),
        _ => expected == actual,
    }
}

#[test]
fn prd_default_json_parses_and_matches_built_in_defaults() {
    let parsed = Config::parse(PRD_DEFAULT_JSON).unwrap();
    let expected: serde_json::Value = serde_json::from_str(PRD_DEFAULT_JSON).unwrap();
    assert!(is_subset(
        &expected,
        &serde_json::to_value(&parsed).unwrap()
    ));
    assert!(is_subset(
        &expected,
        &serde_json::to_value(Config::default()).unwrap()
    ));
    // PRD block parsed == built-in defaults, field for field.
    assert_eq!(
        serde_json::to_value(&parsed).unwrap(),
        serde_json::to_value(Config::default()).unwrap()
    );
}

#[test]
fn config_with_utf8_bom_is_accepted() {
    assert!(Config::parse("\u{feff}{\"effort\": \"balanced\"}").is_ok());
}

#[test]
fn partial_config_falls_back_to_defaults_per_field() {
    let cfg = Config::parse(r#"{"effort": "balanced", "resources": {"memory_mb": 256}}"#).unwrap();
    assert_eq!(cfg.effort, Effort::Balanced);
    // Effective timeout grows with file size, effort and reduced mode, within 1..=3600 s.
    assert_eq!(Config::default().resources.timeout_seconds, 120);
    assert_eq!(Config::default().resources.cancel_grace_ms, 3000);
    assert!(Config::default().resources.temp_cleanup);
    let dir = std::env::temp_dir().join(format!("mediacompact-timeout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let small = dir.join("small.png");
    let huge = dir.join("huge.png");
    std::fs::write(&small, vec![0u8; 1024]).unwrap();
    std::fs::write(&huge, vec![0u8; 21 * 1024 * 1024]).unwrap();
    let mut c = Config::default();
    assert_eq!(c.effective_timeout_seconds(&small), 120);
    assert_eq!(c.effective_timeout_seconds(&huge), 240);
    let jpg = dir.join("small.jpg");
    std::fs::write(&jpg, vec![0u8; 1024]).unwrap();
    assert_eq!(c.effective_timeout_seconds(&jpg), 90);
    c.mode = Mode::Reduced;
    assert_eq!(c.effective_timeout_seconds(&small), 180);
    c.mode = Mode::StrictLossless;
    c.effort = Effort::Eco;
    assert_eq!(c.effective_timeout_seconds(&small), 90);
    c.effort = Effort::Maximum;
    assert_eq!(c.effective_timeout_seconds(&small), 180);
    c.resources.timeout_seconds = 3600;
    c.mode = Mode::Reduced;
    assert_eq!(c.effective_timeout_seconds(&huge), 3600);
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(cfg.resources.memory_mb, 256);
    assert_eq!(cfg.resources.queue_limit, 32);
    assert_eq!(cfg.mode, Mode::StrictLossless);
}

#[test]
fn invalid_configs_are_rejected() {
    for bad in [
        r#"{"schema_version": 2}"#,
        r#"{"unknown_key": true}"#,
        r#"{"effort": "turbo"}"#,
        r#"{"suffix": "../evil"}"#,
        r#"{"suffix": "a/b"}"#,
        r#"{"template": "no_name_token.{ext}"}"#,
        r#"{"template": "{name}{bogus}.{ext}"}"#,
        r#"{"template": "{name}\\..\\x.{ext}"}"#,
        r#"{"resources": {"workers": 0}}"#,
        r#"{"resources": {"memory_mb": 1}}"#,
        r#"{"eligibility": {"min_savings_percent": 101}}"#,
        r#"{"folders": [{"path": ""}]}"#,
        r#"{"folders": [{"path": "D:\\x", "destination": {"type": "subdir", "name": "../up"}}]}"#,
        r#"{"folders": [{"path": "D:\\x", "bogus": 1}]}"#,
        r#"{"hotkeys": {"copy_latest": "c"}}"#,
        "not json",
    ] {
        assert!(Config::parse(bad).is_err(), "should reject: {bad}");
    }
}

#[test]
fn folder_rule_with_overrides_parses_and_applies() {
    let cfg = Config::parse(
        r#"{"folders": [{"path": "D:\\Shots", "recursive": true, "min_input_kb": 10,
            "exclude_extensions": ["bmp"], "format": "webp", "mode": "pixel_lossless", "effort": "maximum",
            "destination": {"type": "dedicated", "path": "D:\\Optimized"},
            "template": "{name}.optimized.{ext}", "retention_days": 30}]}"#,
    )
    .unwrap();
    let rule = &cfg.folders[0];
    let eff = rule.apply(&cfg);
    assert_eq!(eff.eligibility.min_input_kb, 10);
    assert_eq!(
        eff.eligibility.min_savings_kb,
        cfg.eligibility.min_savings_kb
    );
    assert_eq!(eff.mode, Mode::PixelLossless);
    assert_eq!(eff.effort, Effort::Maximum);
    assert_eq!(
        cfg.effort,
        Effort::Balanced,
        "the global setting is untouched"
    );
    assert_eq!(eff.template, "{name}.optimized.{ext}");
    assert!(rule.extension_allowed(Path::new("a.PNG")));
    assert!(
        !rule.extension_allowed(Path::new("a.bmp")),
        "excluded extension"
    );
    assert!(!rule.extension_allowed(Path::new("a.txt")));
    assert!(!rule.extension_allowed(Path::new("noext")));
    assert!(rule.in_excluded_dir(Path::new("D:\\Shots\\node_modules\\x\\a.png")));
    assert!(!rule.in_excluded_dir(Path::new("D:\\Shots\\sub\\a.png")));
}

#[test]
fn fingerprint_changes_with_settings_that_affect_output() {
    let a = Config::default();
    let b = Config {
        effort: Effort::Maximum,
        ..Config::default()
    };
    let c = Config {
        notifications: true,
        ..Config::default()
    }; // irrelevant to output
    assert_ne!(a.fingerprint(), b.fingerprint());
    assert_eq!(a.fingerprint(), c.fingerprint());
}

#[test]
fn missing_file_gives_defaults_but_broken_file_is_an_error_and_is_left_alone() {
    let dir = temp("load");
    assert!(Config::load(&dir.join("absent.json")).is_ok());
    let broken = dir.join("config.json");
    fs::write(
        &broken,
        r#"{"effort": "turbo", "folders": [{"path": "D:\\keep"}]}"#,
    )
    .unwrap();
    assert!(Config::load(&broken).is_err());
    assert!(
        fs::read_to_string(&broken).unwrap().contains("D:\\\\keep"),
        "user rules untouched"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn save_is_atomic_roundtrip_and_keeps_folder_rules() {
    let dir = temp("save");
    let path = dir.join("sub").join("config.json");
    let mut cfg = Config {
        effort: Effort::Maximum,
        ..Config::default()
    };
    let mut rule = FolderRule::new("D:\\Shots");
    rule.recursive = true;
    rule.destination = Destination::Subdir { name: "opt".into() };
    cfg.folders.push(rule);
    cfg.save(&path).unwrap();
    let back = Config::load(&path).unwrap();
    assert_eq!(
        serde_json::to_value(&back).unwrap(),
        serde_json::to_value(&cfg).unwrap()
    );
    let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, ["config.json"]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn suffix_template_and_hotkey_validation() {
    assert!(validate_suffix("_compressed").is_ok());
    assert!(validate_suffix(".optimized").is_ok());
    for bad in [
        "",
        "..",
        "a\\b",
        "a:b",
        "x*",
        "trailing.",
        "line\nbreak",
        &"x".repeat(33),
    ] {
        assert!(validate_suffix(bad).is_err(), "should reject {bad:?}");
    }
    for ok in [
        "{name}_compressed.{ext}",
        "compressed_{name}.{ext}",
        "{name}.optimized.{ext}",
        "{name}_{format}.{ext}",
        "{name}_{saved_percent}.{ext}",
    ] {
        assert!(validate_template(ok).is_ok(), "{ok}");
    }
    assert_eq!(
        parse_hotkey("ctrl+alt+shift+c").unwrap(),
        (MOD_CONTROL | MOD_ALT | MOD_SHIFT, u32::from(b'C'))
    );
    assert!(parse_hotkey("c").is_err(), "needs a modifier");
    assert!(parse_hotkey("ctrl+f5").is_err());
    assert!(parse_hotkey("ctrl+a+b").is_err());
}

#[test]
fn own_output_detection() {
    let s = "_compressed";
    assert!(is_own_output(Path::new("a/shot_compressed.png"), s));
    assert!(is_own_output(Path::new("shot_compressed (3).png"), s));
    assert!(!is_own_output(Path::new("shot.png"), s));
    assert!(!is_own_output(Path::new("shot (3).png"), s));
    assert!(!is_own_output(Path::new("compressed_notes.png"), s));
}

#[test]
fn output_names_follow_the_prd_patterns_and_are_sanitized() {
    let n = |t: &str, f| output_name(t, "shot", "_compressed", f, 42);
    assert_eq!(
        n("{name}{suffix}.{ext}", OutFormat::Png),
        "shot_compressed.png"
    );
    assert_eq!(
        n("compressed_{name}.{ext}", OutFormat::Png),
        "compressed_shot.png"
    );
    assert_eq!(
        n("{name}.optimized.{ext}", OutFormat::Webp),
        "shot.optimized.webp"
    );
    assert_eq!(n("{name}_{format}.{ext}", OutFormat::Jpeg), "shot_jpeg.jpg");
    assert_eq!(
        n("{name}_{saved_percent}.{ext}", OutFormat::Png),
        "shot_42.png"
    );
    // hostile stems cannot escape the directory or hit reserved device names
    assert_eq!(
        output_name(
            "{name}{suffix}.{ext}",
            "..\\..\\evil",
            "_c",
            OutFormat::Png,
            0
        ),
        ".._.._evil_c.png"
    );
    assert!(output_name("{name}.{ext}", "CON", "", OutFormat::Png, 0).starts_with('_'));
    assert!(output_name("{name}.{ext}", &"x".repeat(400), "", OutFormat::Png, 0).len() <= 200);
}

#[test]
fn destinations_resolve_for_each_rule_type() {
    let src = Path::new("D:\\Shots\\2024\\a.png");
    let mut rule = FolderRule::new("D:\\Shots");
    assert_eq!(
        destination_dir(src, Some(&rule), None),
        Path::new("D:\\Shots\\2024")
    );
    rule.destination = Destination::Dedicated {
        path: "E:\\Opt".into(),
    };
    assert_eq!(
        destination_dir(src, Some(&rule), None),
        Path::new("E:\\Opt")
    );
    rule.destination = Destination::Subdir { name: "opt".into() };
    assert_eq!(
        destination_dir(src, Some(&rule), None),
        Path::new("D:\\Shots\\2024\\opt")
    );
    rule.destination = Destination::Mirrored {
        path: "E:\\Mirror".into(),
    };
    assert_eq!(
        destination_dir(src, Some(&rule), None),
        Path::new("E:\\Mirror\\2024")
    );
    assert_eq!(
        destination_dir(src, Some(&rule), Some(Path::new("C:\\cli"))),
        Path::new("C:\\cli")
    );
    assert_eq!(
        destination_dir(src, None, None),
        Path::new("D:\\Shots\\2024")
    );
}

#[test]
fn publish_numbers_collisions_and_cleans_temp_files() {
    let dir = temp("publish");
    let a = publish(&dir, "x_compressed.png", b"one").unwrap();
    let b = publish(&dir, "x_compressed.png", b"two").unwrap();
    let c = publish(&dir, "x_compressed.png", b"three").unwrap();
    assert_eq!(a.file_name().unwrap(), "x_compressed.png");
    assert_eq!(b.file_name().unwrap(), "x_compressed (1).png");
    assert_eq!(c.file_name().unwrap(), "x_compressed (2).png");
    assert_eq!(fs::read(&a).unwrap(), b"one");
    assert_eq!(fs::read(&b).unwrap(), b"two");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3, "temp file removed");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn originals_default_to_kept_and_read_the_older_archive_flag() {
    let keep: FolderRule = serde_json::from_str(r#"{"path": "D:\\Shots"}"#).unwrap();
    assert_eq!(keep.originals(), Originals::Keep);
    let old: FolderRule =
        serde_json::from_str(r#"{"path": "D:\\Shots", "archive_original": true}"#).unwrap();
    assert_eq!(old.originals(), Originals::Archive);
    let new: FolderRule = serde_json::from_str(
        r#"{"path": "D:\\Shots", "archive_original": true, "originals": "recycle_bin"}"#,
    )
    .unwrap();
    assert_eq!(new.originals(), Originals::RecycleBin, "the newer key wins");
}

#[test]
fn choosing_originals_keeps_the_older_flag_in_step() {
    let mut r = FolderRule::new("D:\\Shots");
    r.set_originals(Originals::RecycleBin);
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(json["originals"], "recycle_bin");
    assert_eq!(
        json["archive_original"], false,
        "an older version reading this keeps the originals"
    );
    r.set_originals(Originals::Archive);
    assert!(r.archive_original);
    let plain = serde_json::to_value(FolderRule::new("D:\\Shots")).unwrap();
    assert!(plain.get("originals").is_none(), "unset is not written");
}

#[test]
fn only_an_archiving_rule_skips_its_original_folders() {
    let mut r = FolderRule::new("D:\\Shots");
    r.recursive = true;
    let inside = Path::new("D:\\Shots\\Original\\a.png");
    assert!(!r.in_excluded_dir(inside));
    r.set_originals(Originals::Archive);
    assert!(r.in_excluded_dir(inside));
    r.set_originals(Originals::RecycleBin);
    assert!(!r.in_excluded_dir(inside));
}

fn check(rule: FolderRule) -> Result<(), String> {
    Config {
        folders: vec![rule],
        ..Config::default()
    }
    .validate()
}

#[test]
fn where_originals_go_is_checked_with_plain_messages() {
    let mut r = FolderRule::new("D:\\Shots");
    r.set_originals(Originals::Archive);
    assert!(
        check(r.clone()).is_ok(),
        "the Original sub-folder by default"
    );

    r.archive_to = Some(ArchiveTo::Subfolder {
        name: "Be:fore".into(),
    });
    assert!(check(r.clone()).unwrap_err().contains("sub-folder name"));

    r.archive_to = Some(ArchiveTo::Subfolder {
        name: "Small".into(),
    });
    r.destination = Destination::Subdir {
        name: "small".into(),
    };
    assert!(
        check(r.clone())
            .unwrap_err()
            .contains("different sub-folders")
    );

    r.destination = Destination::Same;
    r.archive_to = Some(ArchiveTo::Folder {
        path: String::new(),
    });
    assert!(check(r.clone()).unwrap_err().contains("full folder path"));
    r.archive_to = Some(ArchiveTo::Folder {
        path: "d:\\shots\\".into(),
    });
    assert!(check(r.clone()).unwrap_err().contains("folder itself"));
    r.archive_to = Some(ArchiveTo::Folder {
        path: "E:\\Before".into(),
    });
    assert!(check(r.clone()).is_ok());

    // Where originals would go does not matter unless they are moved.
    r.set_originals(Originals::Keep);
    r.archive_to = Some(ArchiveTo::Folder {
        path: String::new(),
    });
    assert!(check(r).is_ok());
}

#[test]
fn where_originals_go_round_trips_through_the_settings_file() {
    let mut r = FolderRule::new("D:\\Shots");
    r.archive_to = Some(ArchiveTo::Folder {
        path: "E:\\Before".into(),
    });
    let json = serde_json::to_string(&r).unwrap();
    assert!(
        json.contains(r#""archive_to":{"type":"folder","path":"E:\\Before"}"#),
        "{json}"
    );
    let back: FolderRule = serde_json::from_str(&json).unwrap();
    assert_eq!(back.archive_to, r.archive_to);
    let plain = serde_json::to_value(FolderRule::new("D:\\Shots")).unwrap();
    assert!(plain.get("archive_to").is_none(), "unset is not written");
}

#[test]
fn a_copies_folder_must_be_chosen() {
    let mut r = FolderRule::new("D:\\Shots");
    r.destination = Destination::Dedicated { path: " ".into() };
    assert!(
        check(r)
            .unwrap_err()
            .contains("Choose a folder for the copies")
    );
}
