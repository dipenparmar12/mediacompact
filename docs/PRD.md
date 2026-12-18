# MediaCompact - Product Requirements Document

Version 1.0 | Windows 10/11 | Rust | Offline | Working name and proposed MIT license

> This is the requirements document the implementation was built from. How each requirement was
> met, and what was and was not validated, is in [TEST_REPORT.md](TEST_REPORT.md) and
> [ARCHITECTURE.md](ARCHITECTURE.md).
>
> **Status note (2026-12-18).** The application is implemented; this PRD describes the requirements,
> not the current behaviour. These requirements have since been changed or extended in the code:
> - FR-004 says originals are never renamed or moved. The opt-in per-folder *archive original*
>   setting (`archive_original`) moves a source into an `Original` subfolder after a verified copy is saved.
> - FR-008 says permanent output deletion requires an explicit policy. The folder rule `retention_days`
>   is that policy: it deletes only generated copies that are unchanged and match the hash the app wrote.
> - Section 6 is a partial example. [CONFIGURATION.md](CONFIGURATION.md) lists every key and default.
> - Section 10's closing sentence is out of date; see the note there.

## 1. Purpose
Build a lightweight native Windows tray utility that detects screenshots, clipboard images and files in configured folders, creates verified lossless optimized copies, and never modifies originals. No cloud, API fees, telemetry, GPU, AI runtime or mandatory network access. Lossless compression reduces transfer bytes, not necessarily AI image tokens. Optional resizing is a separate opt-in mode.

## 2. Release scope
- P0: PNG/BMP, clipboard and screenshot folder events, folder rules, bounded queue, resource governor, strict verification, safe outputs, cache cleanup, tray, settings, CLI, startup and packaging.
- P1: JPEG coefficient optimization, lossless WebP, GIF/APNG only with frame/timing verification, history and hotkeys.
- P2 optional: TIFF, SVG conservative optimization, AVIF, JPEG XL, audio/video remuxing. Do not bundle FFmpeg or unsupported codecs by default. Lossless video re-encoding may increase size.

## 3. Resource budgets
Engineering targets, not measured results. Validate on real Windows hardware.

| Metric | Target / limit |
|---|---|
| Idle working set | 5-15 MB target; 25 MB budget |
| Settings UI | 50 MB budget |
| Standard compression | 128 MB total budget |
| Idle CPU | <=0.1% average |
| Workers | 1 default; at most 2 unless explicitly configured |
| Core executable | 30 MB maximum target |
| Standard installation | 50 MB maximum target |
| Startup | <=2 seconds |
| Network | Zero by default |
| Queue | 32 bounded descriptors, not image buffers |

Use event-driven Win32 notifications, lazy codecs, below-normal worker priority, checked allocations, streaming where possible, no polling loops or thumbnail caches. Estimate decoded memory including verification and codec scratch buffers before decoding. Reject/defer oversized jobs. Use a separately launched worker with Windows Job Object memory/CPU limits where practical; terminate on timeout, never terminate a thread unsafely. Eco mode is default; Balanced and Maximum opt-in. Defer below 512 MB available RAM or above 85% system CPU; suspend below 256 MB RAM or 500 MB destination free space. Check at job boundaries and use bounded backoff only while work is pending. Battery saver pauses or uses Eco. No background benchmarking.

## 4. Architecture
Rust stable; native Win32 tray and settings; windows/windows-sys; ReadDirectoryChangesW or notify; AddClipboardFormatListener; selectively enabled image/oxipng/libwebp/jpegtran integrations; serde JSON; blake3; bounded local history; named mutex and named pipes with current-user ACL. Evaluate dependencies for licenses, maintenance, binary size and actual memory. No Electron, WebView2, Node, Python, Java, .NET, database server or default HTTP listener. Core codec logic independent of Windows UI. Cargo release size optimization, LTO, stripping; benchmark performance tradeoffs. Suggested modules: events, compression, verifier, scheduler, resources, storage, config, cli, windows, ui. Worker process may be same executable with internal subcommand.

## 5. Functional requirements
### FR-001 Detection
Use clipboard notifications and configured folder events for Win+Shift+S, Print Screen, Win+Print Screen, Snipping Tool and third-party screenshots. No universal Windows screenshot event exists; coverage depends on clipboard/file output. No keyboard hooks required. Resolve Windows screenshot folders using known-folder APIs where possible. Handle watcher overflow with bounded reconciliation; no full startup scans by default.
### FR-002 Clipboard
Support PNG, DIB/DIBV5, bitmap and copied image paths. Ignore text and unrelated formats. Preserve clipboard by default; optional replacement and smart copy hotkey. Check clipboard sequence before replacing; never overwrite newer content. Suppress self-generated events. Clipboard may be locked: bounded retries. Some apps re-encode pasted images; offer file attachment/copy path as reliable alternative. Clipboard-only original persistence is optional; no existing source file may be altered.
### FR-003 Folder rules
Multiple directories; recursive toggle; extension allow/deny; min/max size; output location; naming; format; effort; savings; retention; explicit existing-file scan. Exclude temporary files, generated outputs, dependencies/build folders where configured. Avoid reparse-point loops and overlapping watchers. Debounce, wait for stable size and readable file, retry locks with bounded backoff. Revalidate source identity before publication.
### FR-004 Outputs
Default suffix `_compressed`; optional prefix or custom sanitized template. Same directory, dedicated directory, mirrored tree or temporary cache. Never overwrite unrelated files; collision-safe naming. Original files never renamed, moved, deleted, re-encoded or metadata-modified. Write temporary candidate on destination filesystem, verify then publish atomically without overwrite. Clean only application-owned temporary files.
### FR-005 Deduplication
Combine file identity, size, modification time, clipboard sequence, content hash and settings fingerprint. Detect same screenshot from clipboard and disk where possible. Ignore own outputs across restarts. Hash only as needed; bounded persistent index. No unbounded queue; coalesce events and expose skipped/deferred counts.
### FR-006 Compression
Strict lossless default: dimensions, pixels, alpha, bit depth, relevant metadata and color profiles preserved. Pixel-lossless optional: safe metadata removal and equivalent representation changes. AI optimized opt-in: resize/crop/lossy encoding with distinct `_ai_optimized` suffix. Default smallest compatible lossless format, bounded candidates (Eco one, Balanced up to two sequentially). Preserve original format option. Never convert JPEG to lossy JPEG in strict mode; coefficient-preserving optimization and appropriate verification. Unsupported metadata/animation verification means skip, not silent loss. Verify candidate readability, pixels, dimensions, color/alpha, animation timing and source identity. Discard larger or insufficiently smaller outputs.
### FR-007 Eligibility defaults
Minimum 100 KB input, 5% AND 10 KB savings, maximum 50 MB encoded input, 20 MP decoded image subject to memory budget, 30 second timeout. Configurable. Validate magic bytes, dimensions and arithmetic before allocation. Reject decompression bombs and malformed inputs.
### FR-008 Storage
Permanent copies increase disk usage; never report transfer savings as reclaimed disk space. Default clipboard cache 50 MB/24h; permanent generated output budget 250 MB (pause at limit); logs 2 MB; history 2 MB/500 entries; config 100 KB target. Minimum free destination space 500 MB plus candidate headroom. Cleanup only verified owned temporary files, expired cache, logs and index. Permanent output deletion requires explicit policy. Offer same folder, dedicated drive, temporary, clipboard-only where practical, and on-demand modes. Account for originals, generated bytes, cache, candidate peak disk usage and transfer savings separately.
### FR-009 UI
Native tray menu: status, pause/resume, compress file/folder, copy latest optimized file/path, open output folder, settings, statistics, exit. Settings open only on demand and release resources on close. Show queue and failure reason. Notifications configurable and rate-limited; no notification per file by default. No thumbnails by default. Start with Windows opt-in using HKCU; no admin required. Single instance; exit cancels jobs and cleans temporary files.
### FR-010 CLI and IPC
Commands: `mediacompact compress <path>`, `batch <folder>`, `status`, `pause`, `resume`, `config validate`, `cache clean`, `doctor`. Support `--format`, `--output`, `--effort`, `--json`, `--dry-run`. Route to running instance or execute standalone under same safety rules. Exit codes: 0 success, 1 error, 2 invalid args, 3 skipped, 4 resource deferred. No default HTTP server. Named pipe restricted to current user; no arbitrary shell execution. JSON output includes status, source/output paths, sizes, verification and reason.

## 6. Default configuration
```json
{
  "schema_version": 1,
  "startup": false,
  "effort": "eco",
  "mode": "strict_lossless",
  "format": "smallest_compatible",
  "suffix": "_compressed",
  "clipboard": {"enabled": true, "mode": "preserve", "save_original": false, "cache_mb": 50, "retention_hours": 24},
  "folders": [],
  "resources": {"workers": 1, "queue_limit": 32, "memory_mb": 128, "min_free_ram_mb": 512, "min_free_disk_mb": 500, "timeout_seconds": 30},
  "eligibility": {"min_input_kb": 100, "min_savings_percent": 5, "min_savings_kb": 10, "max_input_mb": 50, "max_megapixels": 20},
  "storage": {"permanent_output_budget_mb": 250, "history_limit": 500, "history_mb": 2, "logs_mb": 2},
  "notifications": false
}
```
Store under LocalAppData/MediaCompact; portable mode explicit. Atomic config updates, schema migration, validation and safe fallback; do not silently reset user rules. First-run wizard offers screenshot folder selection, clipboard mode and startup. Replacement requires explicit consent.

## 7. Security and reliability
No telemetry, uploads, remote calls, admin privileges or automatic downloads. Restrict IPC and cache permissions to current user. Do not log image bytes or unrelated clipboard data; redact paths in exported diagnostics by default. Validate paths, reparse points, untrusted images and command arguments; no shell interpolation. Pin Cargo.lock, audit dependencies, document third-party licenses. Handle disk full, access denied, source deletion/change, clipboard contention, watcher overflow, sleep/resume, worker crash and interrupted output. Bounded retries; no infinite retry. Optional update checks only with consent, not core scope.

## 8. Testing and acceptance
Unit tests: naming, rules, budgets, queue, dedup, config, cleanup ownership. Integration tests: PNG/BMP pixel equality, JPEG coefficient preservation, alpha/ICC/EXIF, malformed images, animated frames, collision, disk full, locked source, source changes, clipboard races, duplicate events, restart, worker timeout and cancellation. Windows 10/11 x64 real-machine tests: screenshot shortcuts, clipboard paste into common AI clients, file attachment, startup, tray, sleep/resume, uninstall. Benchmark idle CPU/working set over 30 minutes; peak worker+host memory and disk; throughput on text, UI, photo and already optimized images. Test under constrained RAM/disk and 1,000-event burst. Report actual results, not estimates. Release gates: originals byte-identical; no invalid outputs; no uncontrolled queue/cache; no network traffic; resource budgets met or documented with explicit safe handling; no critical security defects.

## 9. Implementation milestones
1. Rust workspace, config, codec interface, PNG/BMP CLI and strict verifier.
2. Atomic output, dedup, storage accounting, resource governor, bounded worker and cancellation.
3. Folder and clipboard events, screenshot detection, cache and race handling.
4. Native tray/settings, hotkeys, startup, IPC, CLI integration.
5. JPEG/WebP and animation support only after verification tests; optional codecs separate.
6. Windows integration tests, resource benchmarks, security review, packaging and documentation.

## 10. Delivery and definition of done
Deliver source, Cargo.lock, README, PRD, architecture notes, benchmark report, test report, license notices, portable x64 executable, SHA-256 checksum and optional per-user installer. Build with `cargo build --release --locked`; run fmt, clippy and tests in CI. No mandatory runtime download. Uninstall removes startup registration and app-owned temporary data only; preserve originals and permanent outputs. Document unsupported formats and clipboard limitations. No placeholder features, fabricated benchmarks or claims of completion without Windows validation. Working name, MIT license, numeric budgets and dependency choices are proposed defaults requiring implementation validation. (Written before implementation. The application now exists; see the status note at the top of this document and TEST_REPORT.md for what was verified.)
