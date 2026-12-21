//! End-to-end tests against the real tray process (Windows only). Tests share an instance name
//! unique to this runner and run serially. Tests marked `#[ignore]` are slower or use system state.

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

static SERIAL: Mutex<()> = Mutex::new(());
static TEST_INSTANCE: Once = Once::new();
const TRAY: &str = env!("CARGO_BIN_EXE_mediacompact-tray");
const CLI: &str = env!("CARGO_BIN_EXE_mediacompact");

struct Tray {
    child: Child,
    dir: PathBuf,
}

fn naive_png(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let img = DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([
            ((x / 30 + seed) * 20) as u8,
            ((y / 30) * 20) as u8,
            (100 + seed) as u8,
        ])
    }));
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter)
        .write_image(img.as_bytes(), w, h, img.color().into())
        .unwrap();
    buf
}

fn cli_in(dir: &Path, args: &[&str]) -> (i32, String) {
    TEST_INSTANCE.call_once(|| {
        // SAFETY: setting an environment variable is thread-safe on Windows. This test binary
        // and its child processes use the same instance ID for both direct IPC and CLI requests.
        unsafe { std::env::set_var("MEDIACOMPACT_TEST_INSTANCE", std::process::id().to_string()) };
    });
    let out = Command::new(CLI)
        .args(args)
        .env("MEDIACOMPACT_DATA_DIR", dir.join("data"))
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

impl Tray {
    fn start(name: &str, config: serde_json::Value, envs: &[(&str, &str)]) -> Self {
        let dir =
            std::env::temp_dir().join(format!("mediacompact-e2e-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("data")).unwrap();
        fs::write(dir.join("data").join("config.json"), config.to_string()).unwrap();
        assert!(
            cli_in(&dir, &["status"]).0 != 0,
            "the test tray instance is already running"
        );
        let mut cmd = Command::new(TRAY);
        cmd.env("MEDIACOMPACT_DATA_DIR", dir.join("data"))
            .env("MEDIACOMPACT_NO_WIZARD", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let child = cmd.spawn().unwrap();
        let t = Self { child, dir };
        assert!(
            wait(Duration::from_secs(15), || t.cli(&["status"]).0 == 0),
            "tray did not come up"
        );
        t
    }

    fn cli(&self, args: &[&str]) -> (i32, String) {
        cli_in(&self.dir, args)
    }

    fn status(&self) -> serde_json::Value {
        let (code, out) = self.cli(&["status", "--json"]);
        assert_eq!(code, 0, "{out}");
        serde_json::from_str::<serde_json::Value>(&out).unwrap()["status"].clone()
    }

    fn processed(&self) -> u64 {
        let s = self.status();
        ["compressed", "skipped", "errors"]
            .iter()
            .map(|k| s["stats"][k].as_u64().unwrap_or(0))
            .sum()
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.cli(&["stop"]);
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && self.child.try_wait().ok().flatten().is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn wait(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    cond()
}

fn rule_config(watch: &Path, extra: serde_json::Value) -> serde_json::Value {
    let mut c = serde_json::json!({
        "effort": "eco",
        "folders": [{"path": watch.display().to_string(), "recursive": true}],
        "eligibility": {"min_input_kb": 0, "min_savings_kb": 0},
        "resources": {"cpu_defer_percent": 100},
        "clipboard": {"enabled": false},
        "hotkeys": {"copy_latest": ""}
    });
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        c[k] = v;
    }
    c
}

#[test]
fn watching_a_folder_creates_verified_copies_and_the_cli_talks_to_the_running_app() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-w-{}", std::process::id()));
    let watch = root.join("watch");
    fs::create_dir_all(watch.join("node_modules")).unwrap();
    fs::create_dir_all(watch.join("sub")).unwrap();
    let tray = Tray::start("watch", rule_config(&watch, serde_json::json!({})), &[]);

    let shot = watch.join("shot.png");
    let nested = watch.join("sub").join("nested.png");
    let ignored = watch.join("node_modules").join("ignored.png");
    let (a, b) = (naive_png(600, 300, 1), naive_png(640, 300, 2));
    fs::write(&shot, &a).unwrap();
    fs::write(&nested, &b).unwrap();
    fs::write(&ignored, &a).unwrap();
    fs::write(watch.join("readme.txt"), "not an image").unwrap();

    let out1 = watch.join("shot_compressed.png");
    let out2 = watch.join("sub").join("nested_compressed.png");
    assert!(
        wait(Duration::from_secs(20), || out1.exists() && out2.exists()),
        "outputs should appear"
    );
    assert_eq!(fs::read(&shot).unwrap(), a, "original byte-identical");
    let decoded = image::open(&out1).unwrap();
    assert_eq!(
        decoded.as_bytes(),
        image::open(&shot).unwrap().as_bytes(),
        "identical pixels"
    );
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        !watch
            .join("node_modules")
            .join("ignored_compressed.png")
            .exists(),
        "excluded folders are not processed"
    );
    // Only the two real images produced outputs; nothing re-processed its own output.
    let all: Vec<_> = walk(&watch);
    assert_eq!(
        all.iter()
            .filter(|p| p.to_string_lossy().contains("_compressed"))
            .count(),
        2,
        "{all:?}"
    );

    // CLI routed to the running instance; status is live.
    let s = tray.status();
    assert_eq!(s["stats"]["compressed"], 2);
    assert_eq!(s["watched_folders"], 1);
    let extra = watch.join("extra.png");
    fs::write(&extra, naive_png(620, 300, 3)).unwrap();
    // direct CLI request for a path inside the watched tree
    let (code, out) = tray.cli(&["compress", extra.to_str().unwrap(), "--json"]);
    assert!(code == 0 || code == 3, "{code} {out}"); // the watcher may have got there first
    // pause blocks explicit requests too; resume restores them
    assert_eq!(tray.cli(&["pause"]).0, 0);
    assert_eq!(tray.status()["state"], "paused");
    let paused_file = watch.join("later.png");
    fs::write(&paused_file, naive_png(660, 300, 4)).unwrap();
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        !watch.join("later_compressed.png").exists(),
        "nothing runs while paused"
    );
    assert_ne!(tray.cli(&["compress", paused_file.to_str().unwrap()]).0, 0);
    assert_eq!(tray.cli(&["resume"]).0, 0);
    assert!(
        wait(Duration::from_secs(20), || watch
            .join("later_compressed.png")
            .exists()),
        "queued work runs after resume"
    );
    drop(tray);
    let _ = fs::remove_dir_all(root);
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir).unwrap().flatten() {
        if e.path().is_dir() {
            v.extend(walk(&e.path()));
        } else {
            v.push(e.path());
        }
    }
    v
}

#[test]
fn the_pipe_is_restricted_to_the_current_user() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{
        GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
        GetTokenInformation, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};
    use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct SecurityDescriptor(PSECURITY_DESCRIPTOR);
    impl Drop for SecurityDescriptor {
        fn drop(&mut self) {
            // SAFETY: GetSecurityInfo allocated this descriptor with LocalAlloc.
            unsafe { LocalFree(self.0) };
        }
    }

    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-p-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let tray = Tray::start("pipe", rule_config(&root, serde_json::json!({})), &[]);
    let name: Vec<u16> = mediacompact::ipc::pipe_name();
    // SAFETY: the handles and descriptor remain alive while reading their associated buffers.
    unsafe {
        let h = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        assert_ne!(h, INVALID_HANDLE_VALUE);
        let pipe = OwnedHandle::from_raw_handle(h);
        let mut sd = std::ptr::null_mut();
        let mut dacl = std::ptr::null_mut();
        assert_eq!(
            GetSecurityInfo(
                pipe.as_raw_handle(),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd
            ),
            0
        );
        let _descriptor = SecurityDescriptor(sd);
        assert!(!dacl.is_null(), "pipe must have a DACL");
        assert_eq!(
            (*dacl).AceCount,
            1,
            "pipe must grant access to exactly one trustee"
        );
        let mut ace = std::ptr::null_mut();
        assert_ne!(GetAce(dacl, 0, &mut ace), 0);
        assert_eq!(
            u32::from((*ace.cast::<ACE_HEADER>()).AceType),
            ACCESS_ALLOWED_ACE_TYPE
        );
        let trustee = (&raw mut (*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast();

        let mut token = std::ptr::null_mut();
        assert_ne!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
            0
        );
        let token = OwnedHandle::from_raw_handle(token);
        let mut bytes = 0;
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut bytes,
        );
        assert!(bytes as usize >= size_of::<TOKEN_USER>());
        let mut buffer = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        assert_ne!(
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                bytes,
                &mut bytes
            ),
            0
        );
        let user = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        // Windows can render well-known trustees as aliases such as LA in SDDL.
        assert_ne!(
            EqualSid(trustee, user),
            0,
            "pipe must grant access to the current user SID"
        );
    }
    drop(tray);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_second_launch_opens_settings_in_the_running_instance_and_closing_releases_the_window() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-s-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let tray = Tray::start("settings", rule_config(&root, serde_json::json!({})), &[]);
    let find = || ui::find_class(tray.child.id(), "MediaCompactSettings");
    assert!(find().is_null(), "settings are closed until asked for");
    let before = tray.status()["working_set_mb"].as_u64().unwrap();

    let second = Command::new(TRAY)
        .env("MEDIACOMPACT_DATA_DIR", tray.dir.join("data"))
        .env("MEDIACOMPACT_NO_WIZARD", "1")
        .status()
        .unwrap();
    assert!(second.success(), "second launch exits cleanly");
    assert!(
        wait(Duration::from_secs(5), || !find().is_null()),
        "settings window opened"
    );
    let during = tray.status()["working_set_mb"].as_u64().unwrap();
    eprintln!("working set: {before} MB idle, {during} MB with settings open");
    unsafe { PostMessageW(find(), WM_CLOSE, 0, 0) };
    assert!(
        wait(Duration::from_secs(5), || find().is_null()),
        "settings window destroyed on close"
    );
    std::thread::sleep(Duration::from_millis(500));
    let after = tray.status()["working_set_mb"].as_u64().unwrap();
    eprintln!("working set after close: {after} MB");
    assert!(
        after < during,
        "closing settings gives its memory back: {during} MB -> {after} MB"
    );
    assert_eq!(
        tray.cli(&["status"]).0,
        0,
        "app still running after closing settings"
    );
    drop(tray);
    let _ = fs::remove_dir_all(root);
}

#[test]
#[ignore = "creates 1,000 files and runs for a minute or more"]
fn a_burst_of_1000_files_keeps_the_queue_bounded_and_everything_is_eventually_handled() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-b-{}", std::process::id()));
    let watch = root.join("watch");
    fs::create_dir_all(&watch).unwrap();
    let tray = Tray::start(
        "burst",
        rule_config(
            &watch,
            serde_json::json!({"eligibility": {"min_input_kb": 0, "min_savings_kb": 0, "min_savings_percent": 1}}),
        ),
        &[],
    );
    let base = naive_png(160, 120, 1);
    let started = Instant::now();
    for i in 0..1000u32 {
        // Distinct bytes per file (a trailing comment chunk is not needed: vary the image).
        let bytes = if i % 50 == 0 {
            naive_png(160 + i % 7, 120, i)
        } else {
            base.clone()
        };
        fs::write(watch.join(format!("burst-{i:04}.png")), bytes).unwrap();
    }
    for i in 0..3 {
        fs::write(
            watch.join(format!("corrupt-{i}.png")),
            [
                mediacompact::compression::png::SIGNATURE.to_vec(),
                vec![0xABu8; 4000],
            ]
            .concat(),
        )
        .unwrap(); // a damaged PNG must fail once, not loop
    }
    eprintln!("1003 files written in {:?}", started.elapsed());
    let mut peak_ws = 0;
    let done = wait(Duration::from_secs(420), || {
        let s = tray.status();
        peak_ws = peak_ws.max(s["working_set_mb"].as_u64().unwrap_or(0));
        let handled: u64 = ["compressed", "skipped", "errors"]
            .iter()
            .map(|k| s["stats"][k].as_u64().unwrap_or(0))
            .sum();
        handled >= 1003 && s["queue"]["queued"] == 0 && s["queue"]["in_flight"] == 0
    });
    let s = tray.status();
    eprintln!(
        "burst finished={done} in {:?}; queue peak {}, dropped {}, coalesced {}, handled {} (compressed {}, skipped {}, errors {}), peak working set {peak_ws} MB",
        started.elapsed(),
        s["queue"]["peak"],
        s["queue"]["dropped"],
        s["queue"]["coalesced"],
        tray.processed(),
        s["stats"]["compressed"],
        s["stats"]["skipped"],
        s["stats"]["errors"]
    );
    assert!(
        s["queue"]["peak"].as_u64().unwrap() <= 33,
        "queue stayed within its bound (32 + one re-queued)"
    );
    assert!(done, "all 1000 files handled");
    assert_eq!(
        s["stats"]["errors"], 3,
        "only the corrupt files failed, each exactly once"
    );
    assert_eq!(tray.processed(), 1003, "every file handled exactly once");
    drop(tray);
    let _ = fs::remove_dir_all(root);
}

fn ps(script: &str) -> String {
    let out = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", script])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const MAKE_BITMAP: &str = "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
    $b = New-Object System.Drawing.Bitmap 1400,900; $g=[System.Drawing.Graphics]::FromImage($b); \
    $g.Clear([System.Drawing.Color]::FromArgb(30,30,36)); $f=New-Object System.Drawing.Font('Consolas',14); \
    for($i=0;$i -lt 38;$i++){ $g.DrawString(\"line $i  function render(items) { return items.map(x => x * $i) }\",$f,[System.Drawing.Brushes]::LightGray,20,10+$i*22) }; $g.Dispose();";

fn cache_outputs(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir.join("data").join("cache"))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().contains("_compressed"))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
#[ignore = "overwrites the real clipboard"]
fn clipboard_images_are_captured_text_is_ignored_and_a_newer_clipboard_is_never_overwritten() {
    check_clipboard_replacement(false);
}

#[test]
#[ignore = "overwrites the real clipboard"]
fn clipboard_image_can_be_pasted_as_the_optimized_file() {
    check_clipboard_replacement(true);
}

fn check_clipboard_replacement(paste_as_file: bool) {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let saved_text = ps("Get-Clipboard -Raw");
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-c-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let cfg = serde_json::json!({
        "folders": [], "eligibility": {"min_input_kb": 0, "min_savings_kb": 0}, "resources": {"cpu_defer_percent": 100},
        "clipboard": {
            "enabled": true,
            "mode": if paste_as_file { "preserve" } else { "replace" },
            "paste_as_file": paste_as_file,
        }, "hotkeys": {"copy_latest": ""}
    });
    // Slow every worker by 2 s so the clipboard can change while a job is running.
    let tray = Tray::start(
        "clip",
        cfg,
        &[("MEDIACOMPACT_TEST_WORKER_SLEEP_MS", "2000")],
    );

    // 1. Text (a "password") is ignored and never written anywhere.
    ps("Set-Clipboard -Value 'hunter2-secret-password'");
    std::thread::sleep(Duration::from_secs(3));
    assert!(cache_outputs(&tray.dir).is_empty());
    assert!(
        fs::read_dir(tray.dir.join("data").join("cache")).map_or(true, |mut d| d.next().is_none()),
        "text must not create cache files"
    );

    // 2. A copied image is captured, compressed, verified, and (replace mode) swapped in.
    ps(&format!(
        "{MAKE_BITMAP} [System.Windows.Forms.Clipboard]::SetImage($b)"
    ));
    assert!(
        wait(Duration::from_secs(30), || !cache_outputs(&tray.dir)
            .is_empty()),
        "optimized copy appears in the cache"
    );
    assert!(
        wait(Duration::from_secs(10), || {
            ps("Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::GetDataObject().GetFormats() -join ','").contains("PNG")
        }),
        "clipboard now holds the compressed PNG"
    );
    let formats = ps(
        "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::GetDataObject().GetFormats() -join ','",
    );
    assert_eq!(formats.contains("FileDrop"), paste_as_file, "{formats}");
    assert_eq!(
        formats.contains("Preferred DropEffect"),
        paste_as_file,
        "{formats}"
    );
    if paste_as_file {
        let pasted = ps(
            "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::GetFileDropList() -join ';'",
        );
        assert_eq!(PathBuf::from(pasted), cache_outputs(&tray.dir).remove(0));
    }
    let n_before = cache_outputs(&tray.dir).len();
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        cache_outputs(&tray.dir).len(),
        n_before,
        "our own clipboard write is not processed again"
    );

    // 3. Copy a different image, then copy text while the job is still running: the text must win.
    ps(&format!(
        "{MAKE_BITMAP} $g2=[System.Drawing.Graphics]::FromImage($b); $g2.FillRectangle([System.Drawing.Brushes]::Red,0,0,400,300); $g2.Dispose(); [System.Windows.Forms.Clipboard]::SetImage($b)"
    ));
    // Wait until the job is really running (its source snapshot is in the cache, the worker is
    // held for 2 s by the test hook), then copy something else.
    let cache = tray.dir.join("data").join("cache");
    assert!(
        wait(Duration::from_secs(15), || fs::read_dir(&cache).is_ok_and(
            |d| d.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("clip-") && !n.contains("_compressed")
            })
        )),
        "second capture started"
    );
    ps("Set-Clipboard -Value 'newer-text-wins'");
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(
        ps("Get-Clipboard -Raw"),
        "newer-text-wins",
        "never overwrite newer clipboard content"
    );
    let log =
        fs::read_to_string(tray.dir.join("data").join("logs").join("app.log")).unwrap_or_default();
    assert!(log.contains("clipboard changed meanwhile"), "{log}");
    assert!(
        !log.contains("hunter2")
            && !fs::read_to_string(tray.dir.join("data").join("index.json"))
                .unwrap_or_default()
                .contains("hunter2")
    );

    drop(tray);
    if !saved_text.is_empty() {
        ps(&format!(
            "Set-Clipboard -Value '{}'",
            saved_text.replace('\'', "''")
        ));
    }
    let _ = fs::remove_dir_all(root);
}

const MAKE_PNG_CLIPBOARD: &str = "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
    $b = New-Object System.Drawing.Bitmap 1400,900; $g=[System.Drawing.Graphics]::FromImage($b); \
    $g.Clear([System.Drawing.Color]::FromArgb(20,40,70)); $f=New-Object System.Drawing.Font('Consolas',14); \
    for($i=0;$i -lt 38;$i++){ $g.DrawString(\"snip $i  the quick brown fox jumps over the lazy dog $i\",$f,[System.Drawing.Brushes]::White,20,10+$i*22) }; $g.Dispose(); \
    $ms = New-Object System.IO.MemoryStream; $b.Save($ms,[System.Drawing.Imaging.ImageFormat]::Png); \
    $d = New-Object System.Windows.Forms.DataObject; $d.SetData('PNG', $ms); [System.Windows.Forms.Clipboard]::SetDataObject($d, $true);";

#[test]
#[ignore = "overwrites the real clipboard"]
fn clipboard_image_can_be_pasted_even_when_compression_is_skipped() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let saved_text = ps("Get-Clipboard -Raw");
    let tray = Tray::start(
        "clip-original-file",
        serde_json::json!({
            "folders": [], "eligibility": {"min_input_kb": 1024},
            "resources": {"cpu_defer_percent": 100},
            "clipboard": {"enabled": true, "paste_as_file": true},
            "hotkeys": {"copy_latest": ""}
        }),
        &[],
    );

    // Keep the OLE owner alive and pumping messages so the PNG is rendered on demand.
    let delayed = MAKE_PNG_CLIPBOARD.replace("$true", "$false");
    ps(&format!(
        "{delayed} $end = [DateTime]::UtcNow.AddSeconds(10); \
         do {{ [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 50 }} \
         until ([DateTime]::UtcNow -ge $end -or [System.Windows.Forms.Clipboard]::ContainsFileDropList());"
    ));
    let mut pasted = PathBuf::new();
    assert!(
        wait(Duration::from_secs(10), || {
            pasted = PathBuf::from(ps(
                "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::GetFileDropList() -join ';'",
            ));
            pasted.is_file()
        }),
        "the original clipboard picture is available as a file"
    );
    assert_eq!(pasted.extension().and_then(|ext| ext.to_str()), Some("png"));
    assert!(fs::read(pasted).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(tray.status()["stats"]["compressed"], 0);

    drop(tray);
    if !saved_text.is_empty() {
        ps(&format!(
            "Set-Clipboard -Value '{}'",
            saved_text.replace('\'', "''")
        ));
    }
}

#[test]
#[ignore = "overwrites the real clipboard and sends a global hotkey"]
fn png_clipboard_format_and_the_copy_latest_hotkey() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    };
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let saved_text = ps("Get-Clipboard -Raw");
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-h-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let cfg = serde_json::json!({
        "folders": [], "eligibility": {"min_input_kb": 0, "min_savings_kb": 0}, "resources": {"cpu_defer_percent": 100},
        "clipboard": {"enabled": true, "mode": "preserve"}, "hotkeys": {"copy_latest": "ctrl+alt+shift+c"}
    });
    let tray = Tray::start("hotkey", cfg, &[]);

    // A PNG on the clipboard (what the Snipping Tool provides) is captured and compressed.
    ps(MAKE_PNG_CLIPBOARD);
    assert!(
        wait(Duration::from_secs(20), || !cache_outputs(&tray.dir)
            .is_empty()),
        "PNG clipboard data is captured"
    );
    let out = cache_outputs(&tray.dir).remove(0);
    assert!(out.to_string_lossy().ends_with("_compressed.png"));
    // The snapshot is deleted right after the job finishes (the output appears a moment earlier).
    let snapshots = || {
        fs::read_dir(tray.dir.join("data").join("cache"))
            .unwrap()
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().contains("_compressed"))
            .count()
    };
    assert!(
        wait(Duration::from_secs(5), || snapshots() == 0),
        "the uncompressed clipboard snapshot is not kept by default"
    );

    // Clipboard mode is "preserve": the original PNG data is still there, untouched.
    assert!(ps("Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::GetDataObject().GetFormats() -join ','").contains("PNG"));

    // Something else is copied; the global hotkey then puts the latest optimized image back as a file.
    ps("Set-Clipboard -Value 'not an image'");
    let key = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let seq = [
        key(0x11, false),
        key(0x12, false),
        key(0x10, false),
        key(0x43, false),
        key(0x43, true),
        key(0x10, true),
        key(0x12, true),
        key(0x11, true),
    ];
    // SAFETY: well-formed INPUT array; the hotkey is consumed by the tray app's RegisterHotKey.
    let sent = unsafe {
        SendInput(
            seq.len() as u32,
            seq.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    assert_eq!(sent as usize, seq.len());
    assert!(
        wait(Duration::from_secs(10), || {
            ps("Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::GetFileDropList() -join ';'").contains("_compressed.png")
        }),
        "hotkey placed the optimized file on the clipboard"
    );
    let n = cache_outputs(&tray.dir).len();
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        cache_outputs(&tray.dir).len(),
        n,
        "our own clipboard write is not processed"
    );
    drop(tray);
    if !saved_text.is_empty() {
        ps(&format!(
            "Set-Clipboard -Value '{}'",
            saved_text.replace('\'', "''")
        ));
    }
    let _ = fs::remove_dir_all(root);
}

fn run_key_value() -> Option<String> {
    let out = Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            &format!("MediaCompact-test-{}", std::process::id()),
        ])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
#[ignore = "temporarily writes the HKCU Run registry value"]
fn start_with_windows_registration_follows_the_setting_and_resume_from_sleep_is_handled() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_POWERBROADCAST};
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if run_key_value().is_some() {
        eprintln!("skipping: a start-with-Windows entry already exists for this test instance");
        return;
    }
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-r-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let tray = Tray::start("startup", rule_config(&root, serde_json::json!({})), &[]);
    let reload = |startup: bool| {
        let mut c = rule_config(&root, serde_json::json!({}));
        c["startup"] = serde_json::json!(startup);
        fs::write(tray.dir.join("data").join("config.json"), c.to_string()).unwrap();
        match mediacompact::ipc::call(&mediacompact::ipc::Req::Reload) {
            Ok(r) => assert!(r.ok, "{:?}", r.error),
            Err(_) => panic!("reload request failed"),
        }
    };
    reload(true);
    let value = run_key_value().expect("Run entry created");
    assert!(
        value.to_lowercase().contains("mediacompact-tray.exe"),
        "{value}"
    );
    reload(false);
    assert!(
        run_key_value().is_none(),
        "Run entry removed when the setting is turned off"
    );

    // Resume-from-sleep notification (simulated): the app re-adds its icon, rescans and keeps running.
    let hwnd = ui::find_class(tray.child.id(), "MediaCompactMain");
    assert!(!hwnd.is_null());
    // SAFETY: posting a window message to our own tray window.
    unsafe {
        PostMessageW(hwnd, WM_POWERBROADCAST, 0x12, 0); // PBT_APMRESUMEAUTOMATIC
    }
    let late = root.join("created-while-asleep.png");
    fs::write(&late, naive_png(600, 300, 7)).unwrap();
    assert!(wait(Duration::from_secs(15), || root
        .join("created-while-asleep_compressed.png")
        .exists()));
    assert_eq!(tray.cli(&["status"]).0, 0);
    drop(tray);
    let _ = Command::new("reg")
        .args([
            "delete",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            &format!("MediaCompact-test-{}", std::process::id()),
            "/f",
        ])
        .output();
    let _ = fs::remove_dir_all(root);
}

#[test]
fn real_ram_and_disk_probes_hold_work_back_and_it_resumes_when_conditions_improve() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-g-{}", std::process::id()));
    let watch = root.join("watch");
    fs::create_dir_all(&watch).unwrap();
    // Demand more free RAM than any machine here has (the real probe then reports "not enough").
    let starved = rule_config(
        &watch,
        serde_json::json!({"resources": {"cpu_defer_percent": 100, "min_free_ram_mb": 60000, "suspend_free_ram_mb": 0}}),
    );
    let tray = Tray::start("governor", starved, &[]);
    let src = watch.join("held.png");
    fs::write(&src, naive_png(600, 300, 5)).unwrap();
    assert!(
        wait(Duration::from_secs(10), || tray.status()["state"]
            == "suspended"),
        "{}",
        tray.status()
    );
    let reason = tray.status()["reason"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(reason.contains("RAM free"), "{reason}");
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        !watch.join("held_compressed.png").exists(),
        "no work while starved of RAM"
    );
    assert_eq!(
        tray.status()["queue"]["queued"],
        1,
        "the job waits in the bounded queue"
    );

    // Same for destination disk space: demand ~9 TB free.
    let disk = rule_config(
        &watch,
        serde_json::json!({"resources": {"cpu_defer_percent": 100, "min_free_disk_mb": 9000000}}),
    );
    fs::write(tray.dir.join("data").join("config.json"), disk.to_string()).unwrap();
    assert!(
        mediacompact::ipc::call(&mediacompact::ipc::Req::Reload)
            .map(|r| r.ok)
            .unwrap_or(false)
    );
    assert!(
        wait(Duration::from_secs(30), || tray.status()["reason"]
            .as_str()
            .is_some_and(|r| r.contains("free on the destination drive"))),
        "{}",
        tray.status()
    );
    assert!(!watch.join("held_compressed.png").exists());

    // Conditions improve: the waiting job runs by itself, with bounded back-off.
    fs::write(
        tray.dir.join("data").join("config.json"),
        rule_config(&watch, serde_json::json!({})).to_string(),
    )
    .unwrap();
    assert!(
        mediacompact::ipc::call(&mediacompact::ipc::Req::Reload)
            .map(|r| r.ok)
            .unwrap_or(false)
    );
    assert!(
        wait(Duration::from_secs(90), || watch
            .join("held_compressed.png")
            .exists()),
        "{}",
        tray.status()
    );
    drop(tray);
    let _ = fs::remove_dir_all(root);
}

// ---- driving real dialogs with window messages (no screenshots, only our own windows) ----

mod ui {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, FindWindowExW, GetClassNameW, GetDlgItem, GetWindowTextW,
        GetWindowThreadProcessId, PostMessageW, SendMessageW,
    };

    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub fn find_class(pid: u32, class: &str) -> HWND {
        find_window(pid, Some(class), None)
    }

    fn find_window(pid: u32, class: Option<&str>, title: Option<&str>) -> HWND {
        let class = class.map(wide);
        let title = title.map(wide);
        let class = class.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let title = title.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let mut window = std::ptr::null_mut();
        loop {
            // SAFETY: the optional names are NUL-terminated and the previous window is a handle.
            window = unsafe { FindWindowExW(std::ptr::null_mut(), window, class, title) };
            if window.is_null() {
                return window;
            }
            let mut owner = 0;
            // SAFETY: owner is writable for this query.
            unsafe { GetWindowThreadProcessId(window, &mut owner) };
            if owner == pid {
                return window;
            }
        }
    }

    pub fn wait_for(limit: Duration, mut f: impl FnMut() -> HWND) -> Option<HWND> {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            let h = f();
            if !h.is_null() {
                return Some(h);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    fn text(h: HWND) -> String {
        let mut buf = vec![0u16; 2048];
        // SAFETY: buffer length passed.
        let n = unsafe { GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) } as usize;
        String::from_utf16_lossy(&buf[..n])
    }

    fn class(h: HWND) -> String {
        let mut buf = vec![0u16; 256];
        // SAFETY: buffer length passed.
        let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), buf.len() as i32) } as usize;
        String::from_utf16_lossy(&buf[..n])
    }

    /// (class, text) of every child window of a dialog, with its handle.
    pub fn children(h: HWND) -> Vec<(HWND, String, String)> {
        unsafe extern "system" fn collect(child: HWND, lp: LPARAM) -> i32 {
            // SAFETY: lp is the address of the Vec passed below, alive for the whole enumeration.
            let out = unsafe { &mut *(lp as *mut Vec<(HWND, String, String)>) };
            out.push((child, class(child), text(child)));
            1
        }
        let mut out: Vec<(HWND, String, String)> = Vec::new();
        // SAFETY: the callback only touches the Vec.
        unsafe { EnumChildWindows(h, Some(collect), &raw mut out as LPARAM) };
        out
    }

    /// Text shown in a message box.
    pub fn dialog_text(h: HWND) -> String {
        children(h)
            .into_iter()
            .filter(|(_, c, t)| c == "Static" && !t.is_empty())
            .map(|(_, _, t)| t)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Clicks the button whose caption (ignoring the & accelerator) is `name`.
    pub fn click_button(h: HWND, name: &str) -> bool {
        let Some((b, _, _)) = children(h)
            .into_iter()
            .find(|(_, c, t)| c == "Button" && t.replace('&', "") == name)
        else {
            return false;
        };
        // SAFETY: BM_CLICK to a button of one of our own dialogs.
        unsafe { PostMessageW(b, 0x00F5, 0, 0) != 0 }
    }

    /// Waits for a message box titled `title`, presses the button chosen by the first matching
    /// rule (text in the box -> button), else `default`, and returns the box's text.
    pub fn wait_answer(
        pid: u32,
        limit: Duration,
        title: &str,
        rules: &[(&str, &str)],
        default: &str,
    ) -> Option<String> {
        let mut answer = None;
        super::wait(limit, || {
            let dlg = find_window(pid, None, Some(title));
            if dlg.is_null() {
                return false;
            }
            // The window can be discovered before Windows creates its text and buttons.
            let text = dialog_text(dlg);
            if text.is_empty() {
                return false;
            }
            let button = rules
                .iter()
                .find(|(s, _)| text.contains(s))
                .map_or(default, |(_, b)| b);
            answer = click_button(dlg, button).then_some(text);
            answer.is_some()
        });
        answer
    }

    pub fn has_control(h: HWND, id: i32) -> bool {
        // SAFETY: lookup of a child by id.
        !unsafe { GetDlgItem(h, id) }.is_null()
    }

    pub fn set_text(h: HWND, id: i32, text: &str) {
        // SAFETY: NUL-terminated text; WM_SETTEXT (not SetWindowText) works across processes.
        unsafe { SendMessageW(GetDlgItem(h, id), 0x000C, 0, wide(text).as_ptr() as isize) };
    }

    pub fn send(h: HWND, id: i32, msg: u32, wp: usize, lp: isize) -> isize {
        // SAFETY: plain message to a control of the settings window.
        unsafe { SendMessageW(GetDlgItem(h, id), msg, wp, lp) }
    }

    /// Clicks a button of the settings window by control id.
    pub fn press(h: HWND, id: usize) {
        // SAFETY: posting BM_CLICK to a button of one of our own windows.
        unsafe { PostMessageW(GetDlgItem(h, id as i32), 0x00F5, 0, 0) };
    }
}

struct KillOnDrop(Child, PathBuf);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = cli_in(&self.1, &["stop"]);
        std::thread::sleep(Duration::from_millis(300));
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = fs::remove_dir_all(&self.1);
    }
}

#[test]
fn first_run_wizard_asks_three_questions_and_writes_the_answers() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("mediacompact-e2e-wiz-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("data")).unwrap();
    assert!(
        cli_in(&dir, &["status"]).0 != 0,
        "the test tray instance is already running"
    );
    // No config file and no MEDIACOMPACT_NO_WIZARD: this is a first run.
    let child = Command::new(TRAY)
        .env("MEDIACOMPACT_DATA_DIR", dir.join("data"))
        .env_remove("MEDIACOMPACT_NO_WIZARD")
        .spawn()
        .unwrap();
    let pid = child.id();
    let _guard = KillOnDrop(child, dir.clone());
    let welcome = ui::wait_answer(
        pid,
        Duration::from_secs(10),
        "Welcome to MediaCompact",
        &[],
        "OK",
    );
    assert!(
        welcome
            .as_deref()
            .is_some_and(|t| t.contains("never changed or deleted")),
        "welcome text: {welcome:?}"
    );
    // Screenshots folder: No. Clipboard: Yes. Start with Windows: No.
    let rules = [
        ("Screenshots folder", "No"),
        ("copy to the clipboard", "Yes"),
        ("sign in to Windows", "No"),
    ];
    let mut asked = Vec::new();
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(700));
        match ui::wait_answer(
            pid,
            Duration::from_secs(4),
            "MediaCompact setup",
            &rules,
            "No",
        ) {
            Some(text) => asked.push(text),
            None => break,
        }
    }
    assert!(
        asked.iter().any(|t| t.contains("copy to the clipboard")),
        "{asked:?}"
    );
    assert!(
        asked.iter().any(|t| t.contains("sign in to Windows")),
        "{asked:?}"
    );
    assert!(
        wait(Duration::from_secs(10), || cli_in(&dir, &["status"]).0 == 0),
        "tray starts after the wizard"
    );
    let cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("data").join("config.json")).unwrap())
            .unwrap();
    assert_eq!(cfg["clipboard"]["enabled"], true);
    assert_eq!(cfg["startup"], false);
    assert_eq!(
        cfg["folders"].as_array().map_or(0, Vec::len),
        0,
        "screenshots folder was declined"
    );
    assert_eq!(cfg["effort"], "balanced");
}

#[test]
fn settings_window_saves_valid_values_and_rejects_invalid_ones_without_touching_the_file() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-set-{}", std::process::id()));
    let watch = root.join("watch");
    fs::create_dir_all(&watch).unwrap();
    let tray = Tray::start(
        "settings-save",
        rule_config(&watch, serde_json::json!({})),
        &[],
    );
    let cfg_path = tray.dir.join("data").join("config.json");
    let open = || open_settings(&tray);

    // Invalid: queue limit 0 is out of range. A message box explains; the file is untouched.
    let before = fs::read_to_string(&cfg_path).unwrap();
    let win = open();
    ui::set_text(win, 122, "0");
    ui::press(win, 1); // Save
    let text = ui::wait_answer(
        tray.child.id(),
        Duration::from_secs(8),
        "Settings not saved",
        &[],
        "OK",
    )
    .expect("error box");
    assert!(text.contains("queue_limit"), "{text}");
    assert_eq!(
        fs::read_to_string(&cfg_path).unwrap(),
        before,
        "invalid input must not change the file"
    );

    // Valid: Balanced effort, Pixel lossless, 2 workers, notifications on, a bigger cache.
    ui::send(win, 101, 0x14E, 1, 0); // effort combo -> Balanced
    ui::send(win, 102, 0x14E, 1, 0); // mode combo -> Pixel lossless
    ui::set_text(win, 121, "2");
    ui::set_text(win, 122, "16");
    ui::set_text(win, 125, "80");
    ui::send(win, 114, 0xF1, 1, 0); // notifications checkbox
    assert_eq!(ui::send(win, 115, 0xF0, 0, 0), 0); // paste-as-file defaults to off
    ui::send(win, 115, 0xF1, 1, 0); // paste-as-file checkbox
    ui::press(win, 1);
    assert!(
        wait(Duration::from_secs(5), || ui::find_class(
            tray.child.id(),
            "MediaCompactSettings"
        )
        .is_null()),
        "window closes after a successful save"
    );
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(saved["effort"], "balanced");
    assert_eq!(saved["mode"], "pixel_lossless");
    assert_eq!(saved["resources"]["workers"], 2);
    assert_eq!(saved["resources"]["queue_limit"], 16);
    assert_eq!(saved["clipboard"]["cache_mb"], 80);
    assert_eq!(saved["clipboard"]["paste_as_file"], true);
    assert_eq!(saved["notifications"], true);
    assert_eq!(
        saved["folders"][0]["recursive"], true,
        "folder rule details survive a save from the window"
    );
    // The running app applied it: new work uses the new settings (fingerprint differs from the default run).
    let f = watch.join("after.png");
    fs::write(&f, naive_png(600, 300, 9)).unwrap();
    // Balanced effort compares PNG and WebP, so the winner may be either.
    let done = wait(Duration::from_secs(20), || {
        watch.join("after_compressed.png").exists() || watch.join("after_compressed.webp").exists()
    });
    let log =
        fs::read_to_string(tray.dir.join("data").join("logs").join("app.log")).unwrap_or_default();
    assert!(
        done,
        "status: {}\nconfig: {}\nlog: {log}",
        tray.status(),
        fs::read_to_string(&cfg_path).unwrap()
    );

    // Cancel discards edits.
    let win = open();
    ui::set_text(win, 121, "1");
    ui::press(win, 2);
    assert!(wait(Duration::from_secs(5), || ui::find_class(
        tray.child.id(),
        "MediaCompactSettings"
    )
    .is_null()));
    let again: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(again["resources"]["workers"], 2);
    drop(tray);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn watchers_keep_working_after_the_configuration_is_reloaded() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-rl-{}", std::process::id()));
    let (watch, other) = (root.join("watch"), root.join("other"));
    fs::create_dir_all(&watch).unwrap();
    fs::create_dir_all(&other).unwrap();
    let tray = Tray::start("reload", rule_config(&watch, serde_json::json!({})), &[]);
    let reload = |cfg: serde_json::Value| {
        fs::write(tray.dir.join("data").join("config.json"), cfg.to_string()).unwrap();
        assert!(
            mediacompact::ipc::call(&mediacompact::ipc::Req::Reload)
                .map(|r| r.ok)
                .unwrap_or(false)
        );
    };
    // Reload with the same folder, then with an additional one: both must be watched afterwards.
    reload(rule_config(&watch, serde_json::json!({})));
    fs::write(watch.join("a.png"), naive_png(600, 300, 1)).unwrap();
    assert!(
        wait(Duration::from_secs(20), || watch
            .join("a_compressed.png")
            .exists()),
        "same folder after reload"
    );
    let mut two = rule_config(&watch, serde_json::json!({}));
    two["folders"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"path": other.display().to_string()}));
    reload(two);
    assert_eq!(tray.status()["watched_folders"], 2);
    fs::write(other.join("b.png"), naive_png(620, 300, 2)).unwrap();
    assert!(
        wait(Duration::from_secs(20), || other
            .join("b_compressed.png")
            .exists()),
        "added folder after reload"
    );
    drop(tray);
    let _ = fs::remove_dir_all(root);
}

/// Opens the settings window of a running tray (waits until the Save button exists).
fn open_settings(tray: &Tray) -> windows_sys::Win32::Foundation::HWND {
    let status = Command::new(TRAY)
        .env("MEDIACOMPACT_DATA_DIR", tray.dir.join("data"))
        .env("MEDIACOMPACT_NO_WIZARD", "1")
        .status()
        .unwrap();
    assert!(status.success());
    ui::wait_for(Duration::from_secs(5), || {
        let w = ui::find_class(tray.child.id(), "MediaCompactSettings");
        if !w.is_null() && ui::has_control(w, 1) {
            w
        } else {
            std::ptr::null_mut()
        }
    })
    .expect("settings window")
}

fn saved_config(tray: &Tray) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(tray.dir.join("data").join("config.json")).unwrap())
        .unwrap()
}

#[test]
fn settings_offer_plain_quality_choices_and_ask_before_enabling_the_online_service() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-ui2-{}", std::process::id()));
    let watch = root.join("watch");
    fs::create_dir_all(&watch).unwrap();
    let tray = Tray::start("ui2", rule_config(&watch, serde_json::json!({})), &[]);
    let closed = || ui::find_class(tray.child.id(), "MediaCompactSettings").is_null();

    // "Balanced (reduce quality 25%)" is choice 3 of the quality box; the online service is off.
    let win = open_settings(&tray);
    ui::send(win, 102, 0x14E, 3, 0);
    ui::press(win, 1);
    assert!(wait(Duration::from_secs(5), closed));
    let c = saved_config(&tray);
    assert_eq!(c["mode"], "reduced");
    assert_eq!(c["quality"]["reduction_percent"], 25);
    assert_eq!(
        c["external"]["enabled"], false,
        "nothing is uploaded by default"
    );

    // Custom reduction needs a number from 1 to 90.
    let win = open_settings(&tray);
    ui::send(win, 102, 0x14E, 6, 0);
    ui::set_text(win, 152, "95");
    ui::press(win, 1);
    let t = ui::wait_answer(
        tray.child.id(),
        Duration::from_secs(8),
        "Settings not saved",
        &[],
        "OK",
    )
    .expect("error");
    assert!(t.contains("reduction_percent"), "{t}");
    ui::set_text(win, 152, "35");
    ui::press(win, 1);
    assert!(wait(Duration::from_secs(5), closed));
    assert_eq!(saved_config(&tray)["quality"]["reduction_percent"], 35);

    // Turning the online service on asks first. "No" keeps it off and the window open.
    let win = open_settings(&tray);
    ui::send(win, 201, 0xF1, 1, 0); // checkbox on
    ui::set_text(win, 203, "my-secret-test-key");
    ui::press(win, 1);
    let t = ui::wait_answer(
        tray.child.id(),
        Duration::from_secs(8),
        "Send pictures to an online service?",
        &[],
        "No",
    )
    .expect("upload notice");
    assert!(t.contains("api.tinify.com"), "{t}");
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !ui::find_class(tray.child.id(), "MediaCompactSettings").is_null(),
        "still open after No"
    );
    assert_eq!(saved_config(&tray)["external"]["enabled"], false);
    // "Yes" saves it, with the key stored encrypted.
    ui::press(win, 1);
    ui::wait_answer(
        tray.child.id(),
        Duration::from_secs(8),
        "Send pictures to an online service?",
        &[],
        "Yes",
    )
    .expect("upload notice again");
    assert!(wait(Duration::from_secs(5), closed));
    let raw = fs::read_to_string(tray.dir.join("data").join("config.json")).unwrap();
    assert!(
        !raw.contains("my-secret-test-key"),
        "the key is never written in clear text"
    );
    let c: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(c["external"]["enabled"], true);
    assert_eq!(c["external"]["consent"], true);
    assert!(
        c["external"]["api_key_protected"]
            .as_str()
            .is_some_and(|k| k.len() > 40)
    );
    drop(tray);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_folder_dialog_edits_one_folder_and_cancel_changes_nothing() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("mediacompact-e2e-fdlg-{}", std::process::id()));
    let watch = root.join("watch");
    fs::create_dir_all(&watch).unwrap();
    let tray = Tray::start("fdlg", rule_config(&watch, serde_json::json!({})), &[]);
    let dialog = || {
        ui::wait_for(Duration::from_secs(5), || {
            ui::find_class(tray.child.id(), "MediaCompactFolder")
        })
    };

    let win = open_settings(&tray);
    // Without a selection the button explains what to do.
    ui::press(win, 144);
    ui::wait_answer(
        tray.child.id(),
        Duration::from_secs(5),
        "Folder settings",
        &[],
        "OK",
    )
    .expect("hint");
    ui::send(win, 140, 0x186, 0, 0); // select the first folder
    ui::press(win, 144);
    let d = dialog().expect("folder dialog");
    ui::send(d, 305, 0xF1, 0, 0); // JPEG off
    ui::send(d, 307, 0x14E, 1, 0); // copies in a sub-folder
    ui::set_text(d, 308, "small");
    ui::send(d, 310, 0x14E, 3, 0); // photo.optimized.png
    ui::send(d, 312, 0x14E, 4, 0); // quality: reduced 25%
    ui::set_text(d, 313, "20");
    ui::send(d, 317, 0x14E, 1, 0); // originals: move to an Original folder
    ui::press(d, 1);
    assert!(wait(Duration::from_secs(5), || ui::find_class(
        tray.child.id(),
        "MediaCompactFolder"
    )
    .is_null()));
    ui::press(win, 1);
    assert!(wait(Duration::from_secs(5), || ui::find_class(
        tray.child.id(),
        "MediaCompactSettings"
    )
    .is_null()));
    let f = &saved_config(&tray)["folders"][0];
    assert_eq!(f["destination"]["type"], "subdir");
    assert_eq!(f["destination"]["name"], "small");
    assert_eq!(f["template"], "{name}.optimized.{ext}");
    assert_eq!(f["mode"], "reduced");
    assert_eq!(f["reduction_percent"], 25);
    assert_eq!(f["min_input_kb"], 20);
    assert_eq!(f["archive_original"], true);
    assert_eq!(f["originals"], "archive");
    let ext: Vec<&str> = f["include_extensions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        ext.contains(&"png") && !ext.contains(&"jpg") && !ext.contains(&"jpeg"),
        "{ext:?}"
    );

    // Cancel leaves the rule as it was; an invalid choice is explained.
    let before = fs::read_to_string(tray.dir.join("data").join("config.json")).unwrap();
    let win = open_settings(&tray);
    ui::send(win, 140, 0x186, 0, 0);
    ui::press(win, 144);
    let d = dialog().expect("folder dialog");
    for id in [303, 304, 305, 306] {
        ui::send(d, id, 0xF1, 0, 0);
    }
    ui::press(d, 1);
    let t = ui::wait_answer(
        tray.child.id(),
        Duration::from_secs(5),
        "Folder settings",
        &[],
        "OK",
    )
    .expect("explained");
    assert!(t.contains("file type"), "{t}");
    ui::press(d, 2);
    assert!(wait(Duration::from_secs(5), || ui::find_class(
        tray.child.id(),
        "MediaCompactFolder"
    )
    .is_null()));
    ui::press(win, 2);
    assert!(wait(Duration::from_secs(5), || ui::find_class(
        tray.child.id(),
        "MediaCompactSettings"
    )
    .is_null()));
    assert_eq!(
        fs::read_to_string(tray.dir.join("data").join("config.json")).unwrap(),
        before
    );
    drop(tray);
    let _ = fs::remove_dir_all(root);
}
