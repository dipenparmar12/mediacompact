# MediaCompact

Offline, lossless screenshot and image optimizer for Windows 10/11.

MediaCompact lives in the system tray. It notices screenshots, images you copy, and files that land
in folders you choose, then writes a **smaller, verified copy** next to the original. Originals are
never changed, moved or deleted. Nothing is uploaded: there is no network code in the program, no
telemetry, no account, and no background service other than the tray app itself.

- **Lossless by default.** Every copy is decoded again and compared pixel by pixel (and, for
  PNG and JPEG, metadata is compared too) before it is published. A copy that is not provably
  identical is thrown away.
- **Small.** About 2.5 MB per program, about 12 MB of memory while idle (2 MB after the settings window has been closed), no CPU use while idle
  (measurements in [docs/BENCHMARKS.md](docs/BENCHMARKS.md)).
- **Careful with your machine.** One worker at a time, at below-normal priority, in a separate
  process with a memory limit and a timeout. It waits when RAM, CPU or disk space are low.

> **What "smaller" means.** Lossless compression reduces the *file size you upload or send*. It
> does not free disk space (the original is kept, so a copy adds to disk use) and it does **not**
> reduce the number of tokens an AI model charges for an image: most models bill by pixel
> dimensions, not by file size. The optional *AI optimized* mode shrinks large images and can
> reduce that cost, but it is not lossless.

## Install

Pick one (all in `releases/`, with `SHA256SUMS.txt`):

| File | What it is |
|---|---|
| `MediaCompact-Setup-x64.exe` | Per-user installer (no administrator rights). Installs to `%LOCALAPPDATA%\Programs\MediaCompact`, adds an *Apps & features* entry. `/S` installs silently. |
| `MediaCompact-portable-x64.zip` | Unzip anywhere. A `portable.txt` file keeps all settings and data in a `data` folder beside the program. Delete `portable.txt` to use `%LOCALAPPDATA%\MediaCompact` instead. |
| `MediaCompact-x64.exe`, `mediacompact.exe` | The tray app and the command-line tool on their own. |

Not code-signed, so Windows SmartScreen may warn on first run. Verify the SHA-256 against
`SHA256SUMS.txt`.

Uninstall from *Apps & features*, or run `uninstall.exe` in the install folder. It removes the
program, the start-with-Windows entry, the clipboard cache and the logs, and asks whether to keep
your settings. Your images and the optimized copies are never deleted.

## Use

Start `MediaCompact-x64.exe` (or `mediacompact start`). On first run it asks three questions:
watch your Screenshots folder, optimize clipboard images, start with Windows. The tray icon menu:

```
Status: Idle, watching 1 folder(s)      Compress File...         Statistics...
Pause / Resume                          Compress Folder...       Settings...
                                        Copy Latest Optimized Image   Exit
                                        Copy Latest File Path
                                        Open Output Folder
```

**Screenshots.** Win+Shift+S and Print Screen put an image on the clipboard; Win+Print Screen and
the Snipping Tool save files. Windows has no single "screenshot taken" event, so MediaCompact
watches both the clipboard and your Screenshots folder. No keyboard hook is installed.

**Clipboard.** By default your clipboard is left alone and the smaller copy is kept in a cache (50 MB,
24 hours). Press **Ctrl+Alt+Shift+C** (or use the menu) to put the latest optimized image, as a
file *and* as PNG, on the clipboard. Settings can switch to **Replace**, which swaps the clipboard
image for the compressed PNG, but only if you have not copied anything else in the meantime.
Replace sets PNG data only, which browsers and AI chat apps read; some older programs cannot paste
it. If an app re-encodes pasted images, attach the file instead (Copy Latest sets a file on the
clipboard, which every attachment dialog accepts).

**Folders.** Each watched folder has its own rule: recursive or not, extensions, excluded folders
(`node_modules`, `.git`, `build` and similar by default), size limits, mode, format, and where outputs
go (beside the original, a dedicated folder, a subfolder, or a mirrored tree). New files are
processed once they have stopped changing; existing files are only processed when you ask
(*Compress Folder* or `mediacompact batch`).

### Command line

```powershell
mediacompact compress shot.png                # writes shot_compressed.png beside it
mediacompact compress shot.png --json --dry-run
mediacompact batch D:\Screenshots --recursive --output D:\Optimized
mediacompact status | pause | resume | stop
mediacompact cache clean
mediacompact config validate
mediacompact doctor                           # checks config, worker, resources, instance
```

Options: `--format smallest|png|webp|original`, `--mode strict|pixel|ai`,
`--effort eco|balanced|maximum`, `--output <dir>`, `--json`, `--dry-run`, `--config <file>`.
Exit codes: `0` success, `1` error, `2` invalid arguments, `3` skipped, `4` deferred for resources.

If the tray app is running, commands go to it over a named pipe that only your Windows account can
open. Otherwise they run on their own under exactly the same safety rules. There is no HTTP server.

## What it can optimize

| Input | Output | How |
|---|---|---|
| PNG | PNG, or lossless WebP if smaller | oxipng recompression; strict mode keeps every metadata chunk (ICC, EXIF, text) |
| BMP | PNG, or lossless WebP if smaller | lossless conversion; BMP with an embedded colour profile is skipped |
| JPEG | JPEG | coefficient-preserving re-encode (like `jpegtran -optimize`); EXIF/ICC/comments copied byte for byte; Balanced and Maximum also make it progressive |
| WebP (lossless) | WebP | re-encoded with libwebp |

**Skipped on purpose, never damaged:** animated PNG, animated or lossy WebP, GIF, anything with
metadata that cannot be carried over in strict mode, symlinks and junctions, files that are too
small (default 100 KB), too large (50 MB) or too big in pixels (20 MP), and copies that would save
less than 5% **and** 10 KB.

Modes: **Strict lossless** (default), **Pixel lossless** (may drop safe metadata, may change the
internal representation), **AI optimized** (opt-in, *not lossless*: shrinks the long edge to
1568 px by default, output named `_ai_optimized`). Effort: **Eco** (default; tries one format),
**Balanced** and **Maximum** (compare PNG and WebP one after the other).

Not implemented: TIFF, SVG, AVIF, JPEG XL, GIF/APNG optimization, audio/video, lossy re-encoding
of any kind outside AI mode. GIF and APNG are skipped because frame and timing verification is not
built.

## Safety and limits

- Output goes to a temporary file in the destination folder, is verified, then published with a
  hard link that cannot overwrite anything. Name clashes become `name_compressed (1).png`.
- Size and modification time of the source are checked before reading, after reading, and again
  before publishing.
- Work happens in a separate worker process inside a Windows Job Object: memory limit, optional
  CPU cap, hard timeout. A crash or runaway decoder cannot take the tray app down.
- Memory is estimated from the file header **before** pixels are decoded; jobs over the budget
  (default 128 MB) are deferred instead of attempted. The budget is for the whole app, so 16 MB are reserved for the tray process itself.
- Governor, checked between jobs: wait below 512 MB free RAM or above 85% CPU; stop below 256 MB
  RAM or 500 MB free on the destination drive; battery saver switches to Eco (or pauses).
- Queue of 32 small entries (paths, not images). Repeated events for one file merge; if events are
  lost, a bounded rescan of recent files picks them up.
- Generated copies are capped at 250 MB by default. At the cap new copies pause; nothing is deleted
  unless a folder rule sets `retention_days`, and then only unmodified files this app wrote.
- Bounded local files: history 500 entries / 2 MB, logs 2 MB. No image data is logged; paths are
  redacted in `mediacompact doctor` output unless you pass `--show-paths`.

## Configuration

`%LOCALAPPDATA%\MediaCompact\config.json` (or `data\config.json` in portable mode). The Settings
window covers everyday options; per-folder rules are edited in the file (*Edit rules file...*).
Unknown keys are rejected so typos are caught, an invalid file is never overwritten, and saves are
atomic. Example folder rule:

```json
{ "folders": [ {
    "path": "D:\\Projects\\Assets",
    "recursive": true,
    "include_extensions": ["png", "jpg"],
    "exclude_dirs": ["node_modules", ".git"],
    "min_input_kb": 50,
    "format": "webp",
    "effort": "balanced",
    "destination": { "type": "dedicated", "path": "D:\\Optimized" },
    "template": "{name}.optimized.{ext}",
    "retention_days": 30
} ] }
```

Template tokens: `{name} {suffix} {ext} {format} {saved_percent}`. Destinations: `same`, `dedicated`,
`subdir`, `mirrored`. The full default configuration is in [docs/PRD.md](docs/PRD.md) section 6.

## Known limitations

- Windows 10/11 x64 only. Tested on Windows 11; Windows 10 was not tested (see the test report).
- Dark theme is not themed (standard light Win32 controls).
- Duplicate detection between clipboard and disk works when the bytes are identical (for example a
  PNG saved by the app that put the same PNG on the clipboard). Re-encoded copies of the same
  screenshot are different files to it.
- The history keeps 500 entries. During a very large burst, a rescan remembers what it handled in
  memory so it does not repeat work, but a file whose history entry was evicted *and* that is
  touched again later is processed again (it gets a numbered copy).
- Binaries are not code-signed.

## Build

Rust stable 1.88 or newer (developed on 1.100; the code uses let-chains) with the MSVC toolchain.

```powershell
powershell -File scripts\build.ps1          # fmt, clippy, tests, release build (locked)
powershell -File scripts\package.ps1        # releases\: exes, installer, portable zip, SHA256SUMS.txt
```

If the linker reports `LNK1104` in a deeply nested folder, add `-TargetDir C:\mc-target`.
Slower tests (a 1,000-file burst; the real clipboard) are `#[ignore]`d:
`cargo test --release --test e2e -- --ignored --test-threads=1`. The end-to-end tests drive the real
tray app, so quit MediaCompact before running them.

Layout: `src/config.rs` settings; `src/compression/` codecs and verification (no UI code);
`src/job.rs` per-file safety checks; `src/engine.rs` scheduling, dedup, governor, worker control;
`src/worker.rs` isolated worker; `src/queue.rs`, `src/resources.rs`, `src/storage/`;
`src/ipc.rs` named pipe; `src/app/` tray, watcher, clipboard, settings; `src/cli.rs`;
`installer/` the setup program. Details in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Documents

[Index](docs/README.md) · [Configuration reference](docs/CONFIGURATION.md) ·
[Development guide](docs/DEVELOPMENT.md) · [PRD](docs/PRD.md) ·
[Architecture and security review](docs/ARCHITECTURE.md) ·
[Benchmarks](docs/BENCHMARKS.md) · [Test report](docs/TEST_REPORT.md) ·
[Third-party licenses](THIRD_PARTY_LICENSES.md) · [License (MIT)](LICENSE)
