# Test report

Run on 2026-12-18 on one machine: Intel Core i7-10750H, 16 GB RAM, Windows 11 Home 10.0.26300 (x64).
**Windows 10 was not tested.** Results are from `scripts/run-all-tests.ps1` plus the checks listed below.

## Summary

| Check | Result |
|---|---|
| `cargo fmt --check` (main crate and installer) | clean |
| `cargo clippy --all-targets --locked -- -D warnings` (main crate; installer linted with its payload paths set) | clean |
| `cargo audit` (68 locked packages, 1,659 advisories) | no advisories |
| Automated tests | **84 passed, 0 failed** (80 regular + 4 that touch the real clipboard, keyboard, registry or create 1,003 files) |
| Release build `cargo build --release --locked` | succeeds; tray 2.4 MB, CLI 2.5 MB, installer 5.2 MB |
| Installer: silent install, run, uninstall while running | worked; nothing left in the install folder, the registry entry or `%TEMP%` |
| Portable zip | runs from its own folder; writes only to `data\` beside it |

## Automated tests (84)

| File | Tests | Covers |
|---|---:|---|
| `tests/pipeline.rs` | 20 | PNG (RGB, RGBA, 16-bit) and BMP (24-bit, 32-bit with alpha, screenshot-style BI_RGB with unused alpha) pixel equality; original byte-identical; collision-safe naming; own outputs never re-processed; dry run; dedicated output folder; malformed, truncated and signature-only files; dimension bomb rejected before decoding; memory budget deferral; strict vs pixel-lossless metadata; animated PNG skipped; BMP with embedded colour profile skipped; directories and missing files |
| `tests/codecs.rs` | 9 | JPEG coefficient-preserving recompression with identical pixels and byte-identical EXIF/ICC/comment segments (Eco baseline, Balanced progressive); JPEG never converted to PNG/WebP; already-optimized JPEG skipped; corrupt JPEG never crashes; lossless WebP including RGB under transparent pixels; smallest-compatible picks the smallest verified candidate; WebP skipped when it would lose information; WebP input re-encoded, lossy WebP skipped |
| `tests/ai_mode.rs` | 4 | AI mode resizes to the configured edge keeping aspect ratio and alpha; images that already fit are skipped; outputs use `_ai_optimized` and are never fed back; parses from config, CLI and folder rules |
| `tests/config_and_output.rs` | 13 | PRD default JSON parses and equals the built-in defaults; partial configs; invalid configs rejected (16 cases); BOM accepted; invalid file never overwritten; atomic save round trip; folder rule overrides; fingerprint; suffix, template and hotkey validation; the PRD's naming patterns; destinations (same, dedicated, subfolder, mirrored); collision numbering |
| `tests/state.rs` | 15 | Queue bound with 1,000 pushes, overflow flagging, debounce and coalescing, event during processing, pause and shutdown, requeue when full; governor thresholds exactly as in the PRD (512/256 MB RAM, 85% CPU, 500 MB disk, battery saver) and configurable; real probe sanity; index dedup by identity and content, restart persistence, bounds by count and size, corrupt index recovery, permanent-output accounting, retention rules; hashing; cache cleanup only touches app-owned files |
| `tests/engine.rs` | 11 | With the real worker process: dedup by identity and content across names and restarts; own outputs recognized even when renamed; settings change re-processes; dry run records nothing; permanent output budget pauses generation without deleting; write failure leaves the original; locked file retried with 0.5/1/2/4/8/16 s back-off then reported; released lock processed; folder rules (extensions, excluded directories, mirrored destination, output folder never re-read); directory junctions never followed; retention deletes only unmodified outputs of rules that opted in; status accounting |
| `tests/faults.rs` | 1 | Worker timeout (hung worker killed), Job Object memory limit (800 MB allocation killed), cancellation of a running worker, no temp files left, original intact |
| `tests/e2e.rs` | 11 | Real tray process, 7 regular + 4 slow: folder watching end to end with excluded folders, verified pixels and the CLI routed to the running app; pause/resume; pipe DACL has exactly one ACE for the current user; second launch opens settings, closing it returns memory (12 MB to 4 MB in debug); governor with real RAM and disk probes holds work and resumes when relaxed; watchers survive a config reload; **first-run wizard answered through its real dialogs**; **Settings window driven through its real controls** (invalid value rejected without touching the file, valid values saved and applied, Cancel discards, folder rule details survive); 1,003-file burst; clipboard text ignored / image captured / Replace swaps in PNG / own write not reprocessed / newer clipboard never overwritten; PNG clipboard format and the **global hotkey** (real key presses); start-with-Windows registry entry follows the setting; simulated resume from sleep |

Run: `powershell -File scripts\run-all-tests.ps1`. The slow tests are `#[ignore]`d in plain `cargo test`.
The raw log of the final run is [test-run-2026-12-18.txt](test-run-2026-12-18.txt).

## PRD acceptance scenarios (section 8)

| Scenario | Evidence |
|---|---|
| Screenshot saved to the folder gets an optimized copy | e2e folder-watch test |
| Image copied to the clipboard is detected | e2e clipboard tests (DIB as copied by .NET; PNG format as the Snipping Tool provides) |
| Copied text or a password is ignored | e2e clipboard test: nothing cached, nothing in the log or index |
| Clipboard changes during compression: new content preserved | e2e clipboard test (text copied while the job runs; log shows "not replaced") |
| Original byte-for-byte unchanged | asserted in pipeline, engine, e2e and AI-mode tests |
| Decoded pixels identical | every compression test re-decodes and compares |
| Already optimized image skipped | pipeline, codecs, throughput benchmark |
| Repeated filesystem events produce one job | queue tests; engine tests (the same content under another name is skipped) |
| 1,000 incoming events: bounded queue, stable memory | burst test: queue peak 32, tray working set 19-21 MB |
| Insufficient RAM defers; insufficient disk suspends | governor tests and e2e with real probes |
| Corrupted image rejected safely | pipeline and codecs tests; 3 damaged files in the burst |
| Application crash leaves originals intact | originals are only ever opened read-only; worker kill/timeout tests; the clipboard crash found below was a crash of the tray and no file was affected |
| Worker timeout terminates the job safely | faults test |
| Restart keeps settings and history | engine restart test, config round trip |
| Network disconnected: everything works | there is no network code; connection table empty (BENCHMARKS.md) |
| Uninstall preserves originals and permanent outputs | installer test removed only program files, run key, uninstall entry, cache and logs |
| Idle CPU and memory over 30 minutes | BENCHMARKS.md |

## Defects found by testing and fixed

1. **Config with a UTF-8 byte-order mark** (written by PowerShell 5 and some editors) was rejected, which
   made the tray wait on an "invalid settings" box. Now accepted.
2. **Clipboard capture crashed the tray** (access violation in `memcpy`) when reading the DIB that
   .NET puts on the clipboard: the block is shorter than `GlobalSize` reports for a few tens of
   milliseconds after the update. Reads now go through `ReadProcessMemory` on the own process, so a short
   block is an error instead of a crash, and capture retries with bounded back-off (50, 150, 400, 1000 ms).
3. **Bounded rescan livelock**: files skipped early (duplicates, excluded, errors) were not recorded, so
   each rescan re-queued the same first 32 files forever. Every outcome is now recorded; failures are
   remembered for 10 minutes for automatic work only (an explicit request always retries).
4. **Double processing after history eviction**: with more files than the 500-entry history, early files
   were processed again. A compact set of handled-file hashes now bridges the gap during a burst.
5. Skipped duplicates were not counted in the statistics.
6. **Memory budget ignored the tray process**: the 128 MB budget covered only the worker, so a job could
   reach 135 MB in total. A 16 MB host allowance is now reserved.
7. **Settings memory not released on close**: working set stayed high after the window was destroyed.
   Memory is now trimmed on close (and when the queue drains): 16.8 MB with the window open, 2.2 MB after.
8. Settings window was 760 px tall and not DPI-aware (would not fit a 1080p screen at 150% scaling).
   Now laid out for the system DPI in two columns.
9. Uninstaller left its 5 MB temporary copy behind; it now removes it.
10. In the tests: message boxes on this Windows build have no child-window buttons that `BM_CLICK` or
    UI Automation can invoke, and the settings window is shown only after its controls exist.
    The test helpers were rewritten accordingly (they find the dialog buttons with `EnumChildWindows`).

## Not tested (read this before relying on it)

- **Windows 10**, other Windows 11 builds, ARM, high-DPI mixed-monitor setups, dark mode (not themed).
- **Real screenshot shortcuts** (Win+Shift+S, Print Screen, Win+Print Screen, the Snipping Tool and
  third-party tools): clipboard contents were produced with .NET (DIB) and with a hand-built PNG
  format, and files were created by test code. The code paths for those formats are exercised, the
  actual applications were not.
- **Pasting into AI clients** (ChatGPT, Claude, Gemini, IDE assistants) and what each does with a PNG-only
  clipboard in Replace mode. Copy Latest also sets a file, which is the reliable route.
- **Real sleep/resume**: the resume notification was posted to the window, not produced by suspending the
  machine. Real Explorer restarts were not exercised.
- **Genuinely low RAM or a full disk**: tested by lowering the thresholds, not by exhausting resources.
  A real "disk full" in the middle of a write is covered by the same error path as other write failures
  (temp file removed, original untouched) but was not provoked.
- **Uninstall through Settings > Apps**: `uninstall.exe --uninstall /S` was run directly; the registered
  command lines were not launched by the Windows UI. The installer and uninstaller were not run with
  dialogs (non-silent mode) by a human.
- Code signing, SmartScreen behaviour, antivirus reactions to the unsigned binaries.
- Fuzzing: malformed inputs are covered by examples, not by a fuzzer.
- Multiple Windows user sessions at once (the pipe and mutex are per user by design).

## Known limitations

See README, "Known limitations". In short: GIF/APNG, animated or lossy WebP, TIFF, SVG, AVIF, JPEG XL
and audio/video are not optimized (skipped, never damaged); duplicate detection between clipboard and
disk needs identical bytes; strict mode rarely produces WebP because PNG metadata chunks cannot be
carried over.
