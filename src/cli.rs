//! Command line. Requests go to a running instance over the named pipe; with none running they
//! run standalone under the same safety rules (same engine, same worker isolation).
//! Exit codes: 0 success, 1 error, 2 invalid arguments, 3 skipped, 4 resource deferred.

use crate::config::{self, Config, Effort, Format};
use crate::engine::{Engine, Overrides};
use crate::ipc::{self, CallError, Req, Resp};
use crate::job::Report;
use crate::storage::{log, output};
use clap::{Args, Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "mediacompact",
    version,
    about = "Offline lossless screenshot and image optimizer"
)]
struct Cli {
    /// Config file (default: the data folder's config.json; defaults if missing). Forces standalone mode.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create an optimized copy of one image
    Compress {
        /// Image file (PNG, BMP, JPEG or lossless WebP)
        path: PathBuf,
        #[command(flatten)]
        opts: JobArgs,
    },
    /// Optimize every supported image in a folder
    Batch {
        /// Folder to process (PNG, BMP, JPEG and WebP files)
        folder: PathBuf,
        /// Descend into subfolders (symlinks and reparse points are never followed)
        #[arg(long)]
        recursive: bool,
        #[command(flatten)]
        opts: JobArgs,
    },
    /// Show the running instance's state
    Status,
    /// Pause compression in the running instance (until it restarts, unless told otherwise)
    Pause {
        /// Resume by itself after this many minutes (for example 1, 5 or 10)
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=1440), conflicts_with = "until")]
        minutes: Option<u32>,
        /// restart: until MediaCompact restarts; resume: until `mediacompact resume`, also after a restart
        #[arg(long, value_parser = ["restart", "resume"])]
        until: Option<String>,
        /// Pause only this area instead of everything
        #[arg(long, value_parser = ["clipboard", "folders", "batches"])]
        only: Option<String>,
    },
    /// Resume compression in the running instance
    Resume {
        /// Resume only this area
        #[arg(long, value_parser = ["clipboard", "folders", "batches"])]
        only: Option<String>,
    },
    /// Cache maintenance
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
    /// Configuration tools
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Check the installation: config, worker, resources, instance
    Doctor {
        /// Show full paths (they are redacted by default so output can be shared)
        #[arg(long)]
        show_paths: bool,
    },
    /// Start the tray app (mediacompact-tray.exe next to this program)
    Start,
    /// Stop all running and waiting compression; the tray app keeps running
    StopAll,
    /// Stop the running tray app
    Stop,
    #[command(name = "__worker", hide = true)]
    Worker,
}

#[derive(Subcommand)]
enum CacheAction {
    /// Remove expired clipboard cache and stale temp files
    Clean,
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Check the config file and report problems
    Validate,
}

#[derive(Args, Clone)]
struct JobArgs {
    /// Output format
    #[arg(long, value_parser = ["smallest", "png", "webp", "original"])]
    format: Option<String>,
    /// Compression mode: strict (default), pixel (may drop metadata), reduced (lossy, see --reduction), ai (shrinks large images)
    #[arg(long, value_parser = ["strict", "pixel", "reduced", "ai"])]
    mode: Option<String>,
    /// Write outputs to this directory instead of beside the source
    #[arg(long)]
    output: Option<PathBuf>,
    /// Compression effort
    #[arg(long, value_parser = ["eco", "balanced", "maximum", "adaptive"])]
    effort: Option<String>,
    /// Compress and verify, but write nothing
    #[arg(long)]
    dry_run: bool,
    /// Quality to give up, 1-90 (implies --mode reduced). 10 is visually identical for most images.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=90))]
    reduction: Option<u32>,
    /// Also process files whose name already says "compressed"
    #[arg(long)]
    force: bool,
}

pub fn run() -> ExitCode {
    let cli = Cli::parse();
    if matches!(cli.command, Command::Worker) {
        return ExitCode::from(crate::worker::worker_main());
    }
    let cfg_path = cli
        .config
        .clone()
        .unwrap_or_else(config::default_config_path);
    let loaded = Config::load(&cfg_path);
    let json = cli.json;
    let standalone = cli.config.is_some();
    match cli.command {
        Command::Worker => unreachable!("handled above"),
        Command::Config {
            action: ConfigAction::Validate,
        } => validate(&loaded, &cfg_path, json),
        Command::Doctor { show_paths } => doctor(&loaded, &cfg_path, show_paths, json),
        Command::Start => start(),
        Command::Status => simple(&Req::Status, json),
        Command::Pause {
            minutes,
            until,
            only,
        } => simple(
            &Req::Pause {
                minutes,
                until,
                only,
            },
            json,
        ),
        Command::Resume { only } => simple(&Req::Resume { only }, json),
        Command::StopAll => simple(&Req::StopAll, json),
        Command::Stop => simple(&Req::Exit, json),
        Command::Cache {
            action: CacheAction::Clean,
        } => {
            if !standalone && let Ok(resp) = ipc::call(&Req::CacheClean) {
                return print_resp(&resp, json);
            }
            with_config(loaded, |cfg| {
                let engine = Engine::new(config::data_dir(), cfg);
                let report = engine.maintenance();
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).unwrap_or_default()
                    );
                } else {
                    println!(
                        "removed {} files ({} bytes freed); cache now {} bytes",
                        report.removed_files, report.freed_bytes, report.cache_bytes_after
                    );
                }
                ExitCode::SUCCESS
            })
        }
        Command::Compress { path, opts } => {
            let path = absolute(&path);
            if !standalone
                && let Some(resp) = try_instance(&Req::Compress {
                    path: path.clone(),
                    format: opts.format.clone(),
                    mode: opts.mode.clone(),
                    reduction: opts.reduction,
                    force: opts.force,
                    effort: opts.effort.clone(),
                    output: opts.output.as_deref().map(absolute),
                    dry_run: opts.dry_run,
                })
            {
                return reports_exit(&resp.reports, json, true, resp.error);
            }
            with_config(loaded, |cfg| {
                let engine = Engine::new(config::data_dir(), cfg);
                let report = engine.run_manual(&path, &overrides(&opts));
                print_reports(std::slice::from_ref(&report), json, true);
                ExitCode::from(report.exit_code())
            })
        }
        Command::Batch {
            folder,
            recursive,
            opts,
        } => {
            let folder = absolute(&folder);
            if !standalone
                && let Some(resp) = try_instance(&Req::Batch {
                    folder: folder.clone(),
                    recursive,
                    format: opts.format.clone(),
                    mode: opts.mode.clone(),
                    reduction: opts.reduction,
                    force: opts.force,
                    effort: opts.effort.clone(),
                    output: opts.output.as_deref().map(absolute),
                    dry_run: opts.dry_run,
                })
            {
                return reports_exit(&resp.reports, json, false, resp.error);
            }
            with_config(loaded, |cfg| {
                let mut files = Vec::new();
                if let Err(e) = collect(&folder, recursive, &mut files) {
                    eprintln!("error: cannot read {}: {e}", folder.display());
                    return ExitCode::from(1);
                }
                files.sort();
                let engine = Engine::new(config::data_dir(), cfg);
                let ov = overrides(&opts);
                let reports: Vec<Report> =
                    files.iter().map(|f| engine.run_manual(f, &ov)).collect();
                print_reports(&reports, json, false);
                ExitCode::from(batch_code(&reports))
            })
        }
    }
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

fn overrides(a: &JobArgs) -> Overrides {
    Overrides {
        // --reduction on its own means reduced-quality mode.
        mode: a
            .mode
            .as_deref()
            .and_then(crate::config::Mode::parse)
            .or(a.reduction.map(|_| crate::config::Mode::Reduced)),
        reduction: a.reduction,
        force: a.force,
        format: a.format.as_deref().and_then(Format::parse),
        effort: a.effort.as_deref().and_then(Effort::parse),
        out_dir: a.output.as_deref().map(absolute),
        dry_run: a.dry_run,
    }
}

fn with_config(loaded: Result<Config, String>, f: impl FnOnce(Config) -> ExitCode) -> ExitCode {
    match loaded {
        Ok(c) => f(c),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

/// `Some` when a running instance handled the request.
fn try_instance(req: &Req) -> Option<Resp> {
    match ipc::call(req) {
        Ok(r) => Some(r),
        Err(CallError::NoInstance) => None,
        Err(CallError::Other(e)) => {
            eprintln!("warning: running instance not usable ({e}); running standalone");
            None
        }
    }
}

fn reports_exit(reports: &[Report], json: bool, single: bool, error: Option<String>) -> ExitCode {
    if let Some(e) = error {
        eprintln!("error: {e}");
        return ExitCode::from(1);
    }
    print_reports(reports, json, single);
    ExitCode::from(if single {
        reports.first().map_or(1, Report::exit_code)
    } else {
        batch_code(reports)
    })
}

fn simple(req: &Req, json: bool) -> ExitCode {
    match ipc::call(req) {
        Ok(resp) => print_resp(&resp, json),
        Err(CallError::NoInstance) => {
            eprintln!("MediaCompact is not running (start it with `mediacompact start`)");
            ExitCode::from(1)
        }
        Err(CallError::Other(e)) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn print_resp(resp: &Resp, json: bool) -> ExitCode {
    if json {
        println!("{}", serde_json::to_string_pretty(resp).unwrap_or_default());
    } else if let Some(e) = &resp.error {
        eprintln!("error: {e}");
    } else if let Some(s) = &resp.status {
        let g = |k: &str| s.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let q = &s["queue"];
        let st = &s["stats"];
        println!(
            "state: {}{}",
            s["state"].as_str().unwrap_or("?"),
            s["reason"]
                .as_str()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default()
        );
        println!(
            "queue: {} waiting, {} running, {} dropped, {} coalesced (peak {})",
            q["queued"], q["in_flight"], q["dropped"], q["coalesced"], q["peak"]
        );
        println!(
            "processed: {} compressed, {} skipped, {} errors, {} deferred",
            st["compressed"], st["skipped"], st["errors"], st["deferred"]
        );
        println!(
            "transfer saved: {} bytes; extra disk used by outputs: {} bytes; cache: {} bytes",
            st["original_bytes"]
                .as_u64()
                .unwrap_or(0)
                .saturating_sub(st["output_bytes"].as_u64().unwrap_or(0)),
            g("permanent_output_bytes"),
            g("cache_bytes")
        );
        println!(
            "working set: {} MB; watching {} folders",
            g("working_set_mb"),
            g("watched_folders")
        );
        if let Some(e) = s["last_error"].as_str() {
            println!("last error: {e}");
        }
    } else if let Some(c) = &resp.clean {
        println!("cache cleaned: {c}");
    } else if let Some(m) = &resp.message {
        println!("{m}");
    } else {
        println!("ok");
    }
    ExitCode::from(u8::from(!resp.ok))
}

fn validate(loaded: &Result<Config, String>, path: &Path, json: bool) -> ExitCode {
    let shown = path.display().to_string();
    match loaded {
        Ok(_) if json => println!("{}", serde_json::json!({"status": "ok", "config": shown})),
        Ok(_) => println!("config OK ({shown})"),
        Err(e) if json => println!(
            "{}",
            serde_json::json!({"status": "error", "config": shown, "reason": e})
        ),
        Err(e) => eprintln!("config error ({shown}): {e}"),
    }
    ExitCode::from(u8::from(loaded.is_err()))
}

fn start() -> ExitCode {
    if ipc::call(&Req::Status).is_ok() {
        println!("MediaCompact is already running");
        return ExitCode::SUCCESS;
    }
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    else {
        eprintln!("error: cannot locate own folder");
        return ExitCode::from(1);
    };
    let tray = [
        "mediacompact-tray.exe",
        "MediaCompact.exe",
        "MediaCompact-x64.exe",
    ]
    .iter()
    .map(|n| dir.join(n))
    .find(|p| p.exists());
    let Some(tray) = tray else {
        eprintln!("error: tray app not found next to {}", dir.display());
        return ExitCode::from(1);
    };
    use std::os::windows::process::CommandExt;
    match std::process::Command::new(&tray)
        .creation_flags(0x0000_0008 /* DETACHED_PROCESS */)
        .spawn()
    {
        Ok(_) => {
            println!("started {}", tray.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: cannot start {}: {e}", tray.display());
            ExitCode::from(1)
        }
    }
}

fn doctor(
    loaded: &Result<Config, String>,
    cfg_path: &Path,
    show_paths: bool,
    json: bool,
) -> ExitCode {
    let shown = |p: &Path| {
        let s = p.display().to_string();
        if show_paths { s } else { log::redact(&s) }
    };
    let mut checks: Vec<(String, bool, String)> = Vec::new();
    let mut add = |name: &str, ok: bool, detail: String| checks.push((name.into(), ok, detail));
    add("version", true, env!("CARGO_PKG_VERSION").into());
    add("data folder", true, shown(&config::data_dir()));
    match loaded {
        Ok(c) => {
            add("config", true, format!("valid ({})", shown(cfg_path)));
            let missing: Vec<_> = c
                .folders
                .iter()
                .filter(|f| !Path::new(&f.path).is_dir())
                .map(|f| shown(Path::new(&f.path)))
                .collect();
            add(
                "watched folders",
                missing.is_empty(),
                if missing.is_empty() {
                    format!("{} configured, all exist", c.folders.len())
                } else {
                    format!("missing: {}", missing.join(", "))
                },
            );
            let snap = crate::resources::snapshot(&config::data_dir());
            let d = crate::resources::decide(c, &snap, 0);
            add(
                "resources",
                matches!(d, crate::resources::Decision::Go { .. }),
                format!(
                    "{} MB RAM free, CPU {}%, {} MB disk free, battery saver {} -> {d:?}",
                    snap.free_ram_mb, snap.cpu_percent, snap.free_disk_mb, snap.battery_saver
                ),
            );
        }
        Err(e) => add("config", false, e.clone()),
    }
    // Worker self-test: a worker must start, read a request and refuse a bad one with exit code 2.
    let worker_ok = std::env::current_exe().ok().is_some_and(|exe| {
        use std::io::Write;
        use std::process::{Command, Stdio};
        Command::new(exe)
            .arg(crate::worker::WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .and_then(|mut c| {
                if let Some(mut s) = c.stdin.take() {
                    let _ = s.write_all(b"not a request");
                }
                c.wait()
            })
            .is_ok_and(|s| s.code() == Some(2))
    });
    add(
        "worker process",
        worker_ok,
        if worker_ok {
            "starts and rejects bad input".into()
        } else {
            "worker self-test failed".into()
        },
    );
    add(
        "instance",
        true,
        if ipc::call(&Req::Status).is_ok() {
            "running".into()
        } else {
            "not running".into()
        },
    );
    let all_ok = checks.iter().all(|c| c.1);
    if json {
        let list: Vec<_> = checks
            .iter()
            .map(|(n, ok, d)| serde_json::json!({"check": n, "ok": ok, "detail": d}))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&list).unwrap_or_default()
        );
    } else {
        for (n, ok, d) in &checks {
            println!("[{}] {n}: {d}", if *ok { " ok " } else { "FAIL" });
        }
    }
    ExitCode::from(u8::from(!all_ok))
}

fn collect(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        // symlink_metadata does not follow links; reparse points are skipped entirely.
        let meta = std::fs::symlink_metadata(&path)?;
        if output::is_reparse_or_symlink(&meta) {
            continue;
        }
        if meta.is_dir() {
            if recursive {
                // A subfolder that cannot be read must not abort the whole batch.
                let _ = collect(&path, true, out);
            }
        } else if meta.is_file() && has_supported_extension(&path) {
            out.push(path);
        }
    }
    Ok(())
}

pub fn has_supported_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["png", "bmp", "jpg", "jpeg", "webp"]
            .iter()
            .any(|s| e.eq_ignore_ascii_case(s))
    })
}

/// Any error → 1; otherwise any compressed → 0; otherwise deferred → 4; otherwise skipped → 3.
pub fn batch_code(reports: &[Report]) -> u8 {
    let has = |s: &str| reports.iter().any(|r| r.status == s);
    if has("error") {
        1
    } else if has("compressed") {
        0
    } else if has("deferred") {
        4
    } else {
        3
    }
}

pub fn print_reports(reports: &[Report], json: bool, single: bool) {
    if json {
        let text = if single {
            serde_json::to_string_pretty(&reports[0])
        } else {
            serde_json::to_string_pretty(reports)
        };
        println!("{}", text.unwrap_or_default());
        return;
    }
    for r in reports {
        let reason = r.reason.as_deref().unwrap_or("");
        match (r.status.as_str(), r.original_bytes, r.output_bytes) {
            ("compressed", Some(a), Some(b)) => {
                let verb = if r.dry_run { "would write" } else { "wrote" };
                let to = r.output.as_deref().unwrap_or("(dry run)");
                println!(
                    "{}: {a} -> {b} bytes ({:.1}% smaller), verified, {verb} {to}",
                    r.source,
                    r.saved_percent.unwrap_or(0.0)
                );
            }
            (status, ..) => println!("{}: {status}: {reason}", r.source),
        }
    }
    if !single {
        let n = |s: &str| reports.iter().filter(|r| r.status == s).count();
        println!(
            "{} files: {} compressed, {} skipped, {} deferred, {} errors",
            reports.len(),
            n("compressed"),
            n("skipped"),
            n("deferred"),
            n("error")
        );
    }
}
