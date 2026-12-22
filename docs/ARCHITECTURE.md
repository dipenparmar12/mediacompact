# Architecture and security review

MediaCompact is two small programs built from one Rust library: `mediacompact-tray.exe` (a Windows
GUI-subsystem program with no console) and `mediacompact.exe` (the command-line tool). Either can
also act as the compression worker when started with the hidden `__worker` argument. A third
program, `installer/`, is the per-user setup.

## Module map

```
src/
  config.rs            settings, validation, folder rules, templates, fingerprint   (portable)
  compression/         pipeline and codecs; no filesystem, no UI                     (portable)
    mod.rs             sniff, plan candidates, verify, choose the smallest
    png.rs             chunk scan, oxipng
    jpeg.rs            libjpeg coefficient transcode (FFI), metadata comparison
    webp.rs            RIFF inspection, libwebp lossless encode
    verifier.rs        bounded decode, pixel fingerprints
    quant.rs           median-cut + k-means palette quantizer, dithering, PSNR metric (no dependencies)
    reduced.rs         "reduce quality" mode: palette/quality searches against a PSNR floor, online step
  job.rs               one file in, one Report out: read-only access, identity checks, naming, publish
  storage/             output naming + atomic publish, index (dedup/history/stats), cache, log
  queue.rs             bounded descriptor queue: coalescing, debounce, overflow flags, pause
  resources.rs         governor: pure decide() over a snapshot, Win32 probes
  engine.rs            per-job flow: filters, dedup, governor, readiness, worker, recording
  worker.rs            isolated worker process + Job Object limits, timeout, cancellation
  external.rs          optional online optimizer client (WinHTTP, DPAPI key); used only by reduced mode
  ipc.rs               named pipe, current-user DACL, typed requests
  app/                 tray, hidden window, watcher, clipboard, startup, icon;
                       settings.rs (five tabs), rules.rs (folder dialog), ui.rs (control helpers, presets),
                       compress_ui.rs (Compress Folders window), picker.rs (standard Windows picker, COM),
                       progress_ui.rs (queue, progress, drag-and-drop and post-compression actions),
                       preview.rs (side-by-side original/compressed preview)
  cli.rs               commands, routing to a running instance
  bin/mediacompact-tray.rs   main.rs (CLI)
```

`config`, `compression`, `job` and `storage` contain no Windows UI or event code, as required. They
do use Windows-specific file attribute checks, so the whole crate is Windows-only.

## One job, end to end

```
 folder event ─┐                                   ┌─ governor: RAM / CPU / disk / battery
 clipboard ────┼─> bounded queue ─> dispatcher ───>│─ filters: rule, extension, excluded dir, output dir
 CLI / menu ───┘   (coalesce,        (engine)      │─ dedup: identity key, then content hash
                    debounce)                      │─ readiness: openable, size+mtime stable
                                                   └─> worker process (Job Object, timeout)
                                                          read-only read -> decode -> candidates
                                                          -> independent decode of each candidate
                                                          -> compare pixels/metadata -> publish
                              history index <──────────── report (hashes, sizes, reason)
```

1. Events are tiny (`path`, origin, deadline). The queue holds at most 32; duplicates merge and
   push their deadline out (debounce, 1 s). When full, new paths are dropped and counted and the
   folder is flagged; once the queue is idle a bounded rescan (recent files, at most one queue's
   worth per pass) picks them up. A compact set of hashes of what was already handled keeps a
   rescan from repeating work even after the history index evicted old entries.
2. The engine checks the file against the folder rule, then the dedup index. The key is
   *identity* (path + size + mtime) plus a *settings fingerprint* (effort, mode, format, limits,
   naming). Only if that misses is the content hashed (streaming BLAKE3); the hash catches the same
   bytes under another name, and the app's own outputs across restarts.
3. The governor runs at the job boundary (never on a timer). CPU is sampled over a short window
   only when a job is about to run. When more than one worker is configured, `acquire` also caps
   the number of running workers from free RAM and CPU, so extra workers only run with headroom.
4. A worker process is started at below-normal priority, placed in a Job Object (process memory
   limit = configured budget + 48 MB, optional hard CPU cap, kill-on-close), and given the request on
   stdin. The host waits on the process handle (no polling) up to the timeout + 5 s, then
   terminates the whole job. Exiting the app cancels running workers and deletes their temp files (named with the
   worker's pid, so only that worker's files are touched). Pausing lets a running job finish and
   starts nothing new.
5. In the worker, `job::process_file` reads the file read-only (bounded), re-checks identity,
   runs `compression::compress`, re-checks identity, and publishes.

## Verification (what "lossless" means here)

The source is decoded once and reduced to a fingerprint: width, height, colour type and bit depth,
and a BLAKE3 hash of every pixel byte. Each candidate is then decoded by an independent
decoder path and must produce the same fingerprint:

| Output | Decoder used to verify | Extra checks (strict mode) |
|---|---|---|
| PNG | `image`/`png` crate | every ancillary chunk of the source (iCCP, eXIf, text, ...) is present with identical contents, in the same relative order |
| WebP | `image-webp` crate (not libwebp, which wrote it) | libwebp `exact` mode keeps RGB under transparent pixels; the check would fail otherwise |
| JPEG | `zune-jpeg` via `image` | identical DCT coefficients imply identical output; APPn/COM segments compared byte for byte, in order |

Pixel-lossless mode compares after normalizing both sides to RGBA16; the normalization is hashed in
64 KiB steps, without building a full RGBA16 copy. AI-optimized mode verifies that the output decodes
to exactly the resized pixels. Candidates are tried in a bounded order (Eco: one format; Balanced
and Maximum: PNG then WebP) and the smallest *verified* one that satisfies the savings thresholds
wins. Adaptive samples the image (colour count, colour entropy), then picks one format and one
effort: WebP with Balanced for screenshots, WebP with Eco for photographs, and PNG with Eco for
noise-like images. If WebP is not applicable, PNG is the fallback.

**Reduced mode is not lossless and is verified differently.** The winning candidate is decoded by an
independent decoder, must have identical dimensions, and must reach the quality floor
`14 + 0.3 x (100 - reduction)` dB PSNR against the source (alpha is included in the metric). Palette
PNG and lossy WebP/JPEG candidates are searched by binary search (palette sizes 256 down to 4; quality
20-95) within a time budget of 70% of the job timeout. If nothing both beats the original and reaches
the floor, the job falls back to the lossless pipeline. An online result must pass the same decode,
dimension and PSNR checks before it can be used. PSNR is a coarse metric: it does not model human
vision, so the floor is a guarantee of *numerical* closeness, not of looking identical.

Honest limits: BMP verification compares against the `image` crate's own BMP decode; a decoder bug
shared by source and check would not be caught. WebP is skipped when it could drop information
(16-bit, grayscale, PNG ancillary chunks in strict mode).

## Resource design

| Concern | Mechanism |
|---|---|
| Idle CPU | Everything blocks: `GetMessageW`, `ReadDirectoryChangesW`, `ConnectNamedPipe`, `WaitForSingleObject`, condition variables. No timers. |
| Idle memory | Small process, no thumbnails, codecs only touched in the worker, settings window created/destroyed on demand. |
| Per-job memory | Header read first; estimate = 3 x decoded size + 2 x encoded size + 16 MB host allowance must fit the budget (reduced mode: 40 bytes per pixel instead of 3 x decoded size, otherwise the same), else *deferred*. The worker's Job Object limit is the budget + 48 MB. |
| Queue | Fixed bound, descriptors only. |
| Disk | Temp file + verified publish; candidate headroom (2 x input) added to the 500 MB floor; permanent output budget; cache budget; bounded history/log. |
| Priority | Worker at below-normal priority; optional hard CPU cap. |

## Security review

Scope: the shipped programs, with attention to untrusted images, the clipboard, IPC, file-system
handling and the build. Reviewed by reading the code and by the tests listed in
[TEST_REPORT.md](TEST_REPORT.md). This is a self-review, not an external audit.

| Area | Finding |
|---|---|
| Network | **Off by default.** No networking crate in the dependency tree (none in `Cargo.lock`'s 68 packages; `cargo tree --locked` shows none), no listener, no update check, no telemetry. The only network code is `src/external.rs` (WinHTTP from the OS), reached only when the user enabled the online service, accepted the upload notice and chose a reduce-quality mode; see the next row. The only IPC is the local named pipe. |
| Online service (optional) | Needs `enabled` **and** `consent` (set by the Settings dialog, re-asked when the service address changes) **and** reduced mode. HTTPS only (plain http only for `localhost`, `127.0.0.1` and `::1`, used by the tests). Redirects are never followed; the result address must be on the service's own host (so the key is never sent elsewhere); response sizes are capped (64 MB image, 1 MB JSON); uploads are capped per picture (5 MB default) and per month (500 default, counted in the index); the key is stored with DPAPI (current-user scope, extra entropy) or read from an environment variable, is never logged, never shown again after saving, and is sent only to the configured host. The call runs inside the worker (Job Object, timeout). Results are discarded unless they decode, match the dimensions and reach the quality floor. A failure of any kind falls back to the local result. Tested against a local mock of the TinyPNG protocol only. Residual risk: whatever the service does with an uploaded picture is outside this program's control. |
| Privileges | Runs as the user, `asInvoker`; installer writes only HKCU and `%LOCALAPPDATA%`. |
| IPC | Pipe name includes the user's SID; created with `D:P(A;;GA;;;<user SID>)` (verified by test: exactly one ACE, no Everyone/Users/Administrators/SYSTEM); `PIPE_REJECT_REMOTE_CLIENTS`; first instance created with `FILE_FLAG_FIRST_PIPE_INSTANCE` so a pre-created squatter is detected; 8 instances max; messages capped at 1 MB; closed set of typed commands (`status pause resume compress batch cache_clean reload settings exit`); no command executes anything or accepts a shell string. |
| Untrusted images | Magic bytes sniffed; header parsed before pixel allocation (dimensions, megapixel limit, memory estimate, decoder allocation limit); decoding happens in the worker under a Job Object memory limit and a timeout; decoder panics are caught; JPEG goes through C code (mozjpeg) whose fatal errors unwind into `catch_unwind` and, worst case, kill only the worker. Corrupt, truncated and bomb-sized inputs are covered by tests. |
| Clipboard | Only `IsClipboardFormatAvailable` is called for non-image data. A copy with a spreadsheet format (`Csv`, `XML Spreadsheet`, `Biff*`, SYLK, DIF, RTF) beside its picture is left untouched. When plain text comes with a picture, the text is read only to tell a table (tabs or several lines) from a single line such as an image URL; it is never stored or logged, and a table copy is left untouched. Image data is copied with `ReadProcessMemory` on the own process so a block that is shorter than advertised produces an error, not a crash (found and fixed during testing). Data is size-capped before copying. Our own writes are recognized by sequence number. |
| File system | Sources are opened read-only, and the copy path never writes to them. The one exception is the opt-in per-folder *archive original* setting, which renames a source into an `Original` subfolder after its verified copy is saved (contents unchanged, nothing deleted). Symlinks, junctions and other reparse points are skipped (watcher, scan, direct requests); output names are sanitized (reserved device names, separators, length); publication never overwrites (hard link, numbered names); cleanup deletes only files with this app's prefix/suffix, and retention deletes only unmodified files whose hash matches what was written; a file inside a rule's output folder is never processed. |
| Cache and data folders | Not given an explicit ACL. They inherit the permissions of `%LOCALAPPDATA%` (your account, SYSTEM and Administrators), and in portable mode those of the folder they are in, so keep a portable copy in a private folder. Only the IPC pipe is restricted explicitly. |
| Config | `deny_unknown_fields`; every number range-checked; templates and suffixes validated; invalid files are reported and never overwritten (a backup is made before Settings saves over one). A UTF-8 byte-order mark is accepted. Only `schema_version` 1 exists, so there is no migration code yet; a file with another version is refused with a clear message instead of being guessed at. |
| Logging | Messages contain paths and sizes only, never pixels or clipboard text; `doctor` redacts profile paths unless asked. |
| Debug hooks | Fault-injection and worker-path overrides exist only in debug builds (`cfg(debug_assertions)`) and are absent from release binaries. |
| Supply chain | `Cargo.lock` is committed and every build uses `--locked`; `cargo audit` reported no advisories for the 68 locked packages, test-only ones included (1,659 advisories, local database, run on 2026-12-18); all licenses are permissive (see THIRD_PARTY_LICENSES.md); C code from mozjpeg, libwebp, libdeflate and BLAKE3 is compiled from the crates' vendored sources. |
| Build | Release profile: `opt-level = "s"`, LTO, one codegen unit, stripped. Binaries are **not code-signed**. |

Known residual risks: unsafe FFI to libjpeg (mitigated by process isolation); a hard link
fallback on file systems without hard links is a plain exclusive create (not atomic, still never
overwrites); no mitigation exists for another program with the same user's privileges, which can
already do everything MediaCompact can.

## Data and storage accounting

All state is under `%LOCALAPPDATA%\MediaCompact` (or `data\` beside the exe in portable mode):
`config.json`, `index.json` (history, dedup keys, statistics), `cache\` (clipboard copies, prefix
`clip-`), `logs\`, `previews\` (pictures for the "Image optimized" notification, at most two, emptied
at start), and `pause.json` (only while an area is paused *until you resume*). The Statistics window and `mediacompact status` report separately: bytes of
originals compressed, bytes of optimized copies, transfer size saved (original minus copy; **not**
reclaimed disk), extra disk used by permanent copies against its budget, and cache use.

## Decisions worth knowing

- **Two executables**: a console program for the CLI (so exit codes and output work in a shell) and
  a GUI-subsystem program for the tray (no console window flashing at sign-in).
- **Worker per job** rather than a long-lived worker: process start costs a few milliseconds and
  gives a clean memory limit, timeout and crash boundary for every image.
- **Index is derived state**: written without `fsync` and moved aside if corrupt. Config is written
  with `fsync`.
- **Toasts through the `windows` crate**: the "Image optimized" notification is a WinRT toast so
  it can show a picture of the result (`src/app/toast.rs`); everything else stays on `windows-sys`.
  An unpackaged program needs an app identity for toasts, so the first toast writes
  `HKCU\Software\Classes\AppUserModelId\MediaCompact.App` (display name and icon), which the
  uninstaller removes. When the preview or the toast fails, the plain tray balloon is shown.
- **No `notify` crate**: `ReadDirectoryChangesW` is about 100 lines and avoids a dependency.
- **Own quantizer instead of pngquant/libimagequant**: libimagequant is GPL-3 and cannot be combined
  with this MIT program. `quant.rs` is a small median-cut + k-means + serpentine Floyd-Steinberg
  quantizer that handles alpha. It is not as good as libimagequant on every image; the PSNR floor and
  the lossless fallback keep the result safe whatever it produces.
- **No zopfli**: measured on this program's benchmark set it saved 0-2.5% over libdeflate level 12
  for about 100 times the time, ignored the timeout, and on two files made the output larger.
  "Maximum" effort therefore means "compare more candidates", not "slower deflate".
- **Name-based skip**: files whose name contains a generated marker (`compressed`, `reduced`,
  `ai_optimized`, or a word from the user's own name template) are skipped before any work; the
  watcher also ignores events for files already known by identity, which stops cloud-sync "touch"
  storms from refilling the queue. `--force` bypasses the name rule.
