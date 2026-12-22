# MediaCompact

Offline screenshot and image optimizer for Windows 10/11: lossless by default, with an optional
"reduce quality" setting and an optional (off by default) online optimizer.

MediaCompact lives in the system tray. It notices screenshots, images you copy, and files that land
in folders you choose, then writes a **smaller, verified copy** next to the original. The optional
**Original** archive moves originals without changing their contents. **Nothing is uploaded unless you turn on the optional online service**
(Settings, *Online (optional)*, off by default, asks for your consent first). There is no telemetry,
no account, and no background service other than the tray app itself.

- **Lossless by default, lossy only when you choose it.** Every copy is decoded again and compared pixel by pixel (and, for
  PNG and JPEG, metadata is compared too) before it is published. A copy that is not provably
  identical is thrown away.
- **Small.** About 2.5 MB per program, about 12 MB of memory while idle (2 MB after the settings window has been closed), no CPU use while idle
  (measurements in [docs/BENCHMARKS.md](docs/BENCHMARKS.md)).
- **Careful with your machine.** Two workers by default, at below-normal priority, in a separate
  process with a memory limit and a timeout. It waits when RAM, CPU or disk space are low.

A picture whose name already says "compressed" (or "_reduced", "_ai_optimized", or any word from your
own name pattern) is skipped, so copies are never compressed again. `--force` overrides this.

> **What "smaller" means.** Lossless compression reduces the *file size you upload or send*. It
> does not free disk space (the original is kept, so a copy adds to disk use) and it does **not**
> reduce the number of tokens an AI model charges for an image: most models bill by pixel
> dimensions, not by file size. The optional *AI optimized* mode shrinks large images and can
> reduce that cost, but it is not lossless.

## Install

Download a Windows x64 build from [GitHub Releases](https://github.com/dipenparmar12/mediacompact/releases). Each release includes `SHA256SUMS.txt`.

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

### Beta builds

Latest automated beta builds are published to the rolling [beta pre-release](https://github.com/dipenparmar12/mediacompact/releases/tag/beta) with stable direct URLs:

- [MediaCompact-Setup-x64.exe](https://github.com/dipenparmar12/mediacompact/releases/download/beta/MediaCompact-Setup-x64.exe)
- [MediaCompact-portable-x64.zip](https://github.com/dipenparmar12/mediacompact/releases/download/beta/MediaCompact-portable-x64.zip)
- [SHA256SUMS.txt](https://github.com/dipenparmar12/mediacompact/releases/download/beta/SHA256SUMS.txt)

Download and run the latest beta installer from PowerShell:

```powershell
$out = "$env:TEMP\MediaCompact-Setup-x64.exe"
Invoke-WebRequest "https://github.com/dipenparmar12/mediacompact/releases/download/beta/MediaCompact-Setup-x64.exe" -OutFile $out
Start-Process $out
```

## How small should the copies be?

*Settings -> Quality* offers plain choices (no JSON needed). Measured on eight real Windows
screenshots (4.1 MB in total, PNGs with colour-profile chunks), at the *Better* speed:

| Choice | What changes | Result |
|---|---|---|
| Exact copy (lossless) | nothing: same pixels, same hidden data | 19% smaller (17% at *Fast*) |
| Exact pixels, drop hidden extras | same pixels, colour-profile notes may be dropped; often saved as lossless WebP | 43% smaller |
| Visually identical (reduce 10%) | tiny colour changes, 41 dB or better | 72% smaller |
| Balanced (reduce 25%) | slightly softer when zoomed in, 36.5 dB or better | 92% smaller |
| Smaller / Smallest (40% / 60%) | visibly lower quality | about 95% (measured at 50%: 94.6%) |
| Resize for AI chats | long edge limited to 1568 px | depends on size |

This is why an online optimizer such as TinyPNG shrinks a screenshot far more than a lossless tool:
it reduces the number of colours (lossy). MediaCompact does the same on your computer in the
*reduce quality* choices, and **checks every result**: the copy must stay above a quality floor
(peak signal-to-noise ratio, 14 + 0.3 x (100 - reduction) dB: 41 dB at 10%, 36.5 dB at 25%, 29 dB at
50%). If no lossy result reaches the floor and is smaller, the lossless result is used instead.
Lossy copies are named `_reduced`; they replace nothing. Lossless compression alone cannot match
these numbers; that is a property of lossless PNG, not a missing feature (zopfli was measured and
rejected: 0-2.5% extra for about 100 times the time).

## Use

Start `MediaCompact-x64.exe` (or `mediacompact start`). On first run it asks three questions:
watch your Screenshots folder, optimize clipboard images, start with Windows.

**The tray icon** shows what MediaCompact is doing: no badge when it is up to date, a green badge
while it works, grey with a pause badge while paused, an amber clock while it waits for memory,
disk space or battery, and a red badge when several pictures in a row could not be compressed.
Hovering shows the same status line as the menu. **Left-click** opens the progress window;
**right-click** opens the menu:

```
Compressing: 12 of 40 done             Compress Files...             Statistics...
Show progress...                       Compress Folders...           Settings...
Recent  >                              Watched Folders  >            Exit
Resume (while paused)                  Copy Latest Optimized Image
Pause   >                              Copy Latest File Path
                                       Open Output Folder
```

*Recent* lists the last five results (click one to see it in its folder). *Watched Folders* lists
the folders being watched: click one to stop watching it (after a yes), or add one.

**Progress window.** Shows the current batch: a headline (*Compressing 13 of 40*), an overall bar,
counts (done, running, waiting, failed, space saved) and the time left. The list shows every
picture: running ones with their own bar, waiting ones in the order they will run, and finished
ones with their result (*Smaller 1.2 MB -> 640 KB*, *Not changed*, *Skipped* or *Failed* with the
reason in plain words). Select one or many rows (Ctrl+A, Shift, Ctrl) to:

- **Run next** or **Run last** (right-click): change the order of waiting pictures;
- **Remove** (Del): take waiting pictures out of the queue, stop running ones and take them off
  the list, or take finished rows off the list;
- **Retry**: run failed, stopped or skipped pictures again;
- **Stop** (right-click): stop a picture that is being compressed, also one still waiting for its
  turn to start;
- **Open**, **Show in folder**, **Copy path** (double-click, Enter, right-click).

*Pause* (with the same choices as the tray, on its arrow) and *Stop all* act on the whole queue;
*Clear finished* empties the list of results; *Show* filters it. Closing the window never stops
the work. *Compress Folders* opens the window by itself.

**Compress Folders.** Opens a window where you add one or more folders (with the standard Windows
picker, which remembers where you were, or by dragging folders in from Explorer), tick the ones to
compress now, and give each its own settings:

- **Include sub-folders**, **Quality**, **File type** and **Speed**;
- **Skip pictures** under a size (KB) or over a size (MB), and **keep copies** only when they are
  smaller by a percentage (empty boxes show and use the app's defaults);
- **Save copies**: next to the original, in a sub-folder, in one folder, or mirrored into a folder;
- **Name copies**: one of the usual patterns or your own;
- **Originals**: stay where they are (default), move to a sub-folder beside them (name it),
  move to a folder you choose (the folder structure is kept), or go to the Recycle Bin;
- **Keep watching this folder with these settings**: adds it to watched folders (or updates them).

Below the folder settings, *For all compressing* sets how many pictures are compressed at a time
(1 to 8) and how long one picture may take; these are the same app settings as in *Settings*.
Select several folders to change one setting on all of them at once; *Use these settings for all*
copies every setting shown to the whole list. Each folder shows how many pictures it holds, counted
in the background. Each folder starts with the settings it had last time, else its watched-folder
settings, else the settings used last. *Start compressing* runs every ticked folder as one batch and
opens the progress window; the results of the previous run make way for the new one (the tray's
*Recent* menu keeps them). *Compress Files* picks pictures (several at once) with the same picker.

**Originals.** By default MediaCompact never moves or deletes your pictures. In *Settings for this
folder* and in *Compress Folders* you can choose instead that, once a smaller copy is saved and
checked, each original moves to a sub-folder beside it (*Original* unless you name it), to a folder
you choose, or to the Recycle Bin, where you can restore it. Choosing the Recycle Bin asks for
confirmation. Originals are only moved after the copy is verified; moving to another drive copies,
checks the copy, then removes the original. If anything fails, or the drive has no Recycle Bin, the
original stays where it is and the progress window says why. Folders that hold moved originals are
never compressed again.

**Pause.** *Pause* pauses everything for 1, 5 or 10 minutes, until MediaCompact restarts, or until
you resume. A timed pause ends by itself; *Until I resume* is remembered after a restart. The
*Clipboard only*, *Watched folders only* and *Compress Files and Folders only* submenus pause one
area and let the others carry on. Work found during a pause waits and runs when it ends; copies
made while the clipboard is paused are not picked up. The status line and the tray tooltip say
what is paused and until when.

**Paste a screenshot as a file.**

1. Open **Settings → Clipboard and general**. Enable **Make pictures I copy to the clipboard smaller**
   and **Paste copied pictures and screenshots as files (Ctrl+V)**, then save.
2. To allow quality reduction, select a **Reduce quality** preset or a custom percentage under
   **Settings → Quality**. The default quality setting keeps the image lossless.
3. Press **Win+Shift+S** and select a region, press **Print Screen**, or copy an image from another app.
4. Wait for MediaCompact to finish, then open the destination folder in **File Explorer** and press
   **Ctrl+V**. Click inside the folder first if the address bar or search box has focus.

MediaCompact tries to make a smaller PNG using your quality and size settings. If optimization
is skipped, the captured PNG or BMP is still available to paste as a file. Repeat copies can reuse
an existing optimized file. The app publishes the file only while that image is still on the
clipboard. **Win+Print Screen** also saves directly to your Windows Screenshots folder, which
MediaCompact can watch through **Settings → Folders**.

**Clipboard controls.** Automatic file paste is off by default. Turn it off to use the selected
clipboard mode. **Replace** publishes PNG image data after successful compression. **Preserve**
keeps the original clipboard item and caches the smaller copy. You can also press
**Ctrl+Alt+Shift+C** or choose **Copy Latest Optimized Image** from the tray menu to copy an optimized
result as a file on demand.

Copies of spreadsheet cells or CSV rows are left alone in every mode, even though Excel puts a
picture of the cells on the clipboard too. The log records `copy left unchanged because it holds
table or text data`.

**Folders.** Each watched folder has its own rule: recursive or not, extensions, excluded folders
(`node_modules`, `.git`, `build` and similar by default), size limits, mode, format, and where outputs
go (beside the original, a dedicated folder, a subfolder, or a mirrored tree). New files are
processed once they have stopped changing; existing files are only processed when you ask
(*Compress Folders* or `mediacompact batch`).

To separate original screenshots from their optimized copies, open **Settings → Folders**, select
your Screenshots folder, open **Folder settings**, and enable **After saving a copy, move the
original to an ignored Original subfolder**. This setting is off by default. With **Save copies**
set to **Next to the original**, the optimized file stays in the Screenshots folder and the original
moves into `Screenshots\Original`. MediaCompact skips the archive when watching folders, even
when subfolders are included. The move applies after a verified copy is saved for a watched file.
If the archive already has that name, the incoming original gets a numbered name.

MediaCompact never deletes an original for good. The only removal it offers is the Recycle Bin
choice above, where you can restore it; the only deletion is the folder rule's `retention_days`,
which removes generated copies that the app wrote and that are still unchanged.

### Command line

```powershell
mediacompact compress shot.png                # writes shot_compressed.png beside it
mediacompact compress shot.png --json --dry-run
mediacompact batch D:\Screenshots --recursive --output D:\Optimized
mediacompact status | pause | resume | stop
mediacompact stop-all                         # stop all running and waiting pictures; the tray app keeps running
mediacompact pause --minutes 5                # resumes by itself after 5 minutes
mediacompact pause --until resume --only clipboard   # also: --only folders | batches
mediacompact resume --only clipboard
mediacompact cache clean
mediacompact config validate
mediacompact doctor                           # checks config, worker, resources, instance
```

`mediacompact compress shot.png --reduction 25` makes a reduced-quality copy (`shot_reduced.png`).
Options: `--format smallest|png|webp|original`, `--mode strict|pixel|reduced|ai`, `--reduction 1-90`
(implies `--mode reduced`), `--effort eco|balanced|maximum`, `--output <dir>`, `--force` (also process
files named "compressed"), `--json`, `--dry-run`, `--config <file>`.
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
| PNG, BMP (*reduce quality*) | palette PNG or lossy WebP | own median-cut quantizer with dithering and alpha, or lossy WebP; the smallest result above the quality floor wins |
| JPEG (*reduce quality*) | JPEG or WebP | mozjpeg re-encode at the lowest quality that stays above the floor; EXIF/ICC copied |
| WebP (lossy, *reduce quality* only) | WebP | re-encoded at lower quality |

**Skipped on purpose, never damaged:** animated PNG, animated or lossy WebP, GIF, anything with
metadata that cannot be carried over in strict mode, symlinks and junctions, files that are too
small (default 100 KB), too large (50 MB) or too big in pixels (20 MP), and copies that would save
less than 5% **and** 10 KB.

Modes: **Strict lossless** (default), **Pixel lossless** (may drop safe metadata, may change the
internal representation), **Reduced** (lossy, `reduction_percent` 1-90, output named `_reduced`; needs
about 32 bytes of memory per pixel, so raise the memory limit to 512 MB or more for 4K images),
**AI optimized** (opt-in, *not lossless*: shrinks the long edge to
1568 px by default, output named `_ai_optimized`). Effort: **Fast** (tries one format),
**Balanced** (default) and **Maximum** (compare PNG and WebP one after the other).

Not implemented: TIFF, SVG, AVIF, JPEG XL, GIF/APNG optimization, audio/video, lossy re-encoding
of any kind outside the Reduced and AI modes. GIF and APNG are skipped because frame and timing verification is not
built.

## Safety and limits

- Output goes to a temporary file in the destination folder, is verified, then published with a
  hard link that cannot overwrite anything (on a file system without hard links, an exclusive
  create is used instead; it still never overwrites). Name clashes become `name_compressed (1).png`.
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

## Online service (optional, off by default)

Settings -> *Online (optional)*. When enabled, **and** you accepted the upload notice, **and** a
*reduce quality* choice is active, a copy of a picture can also be sent to an online optimizer. Its
answer is used only if it is smaller than the local result and still above the quality floor and
has the same dimensions; otherwise the local result is used. A failing, slow or refusing service
never fails a job.

- **TinyPNG** is built in (enter your API key). The app's default monthly cap is 500 uploads; check
  TinyPNG's own quota, which this document does not verify. Any other
  service can be configured: address, how the key is sent (Basic, Bearer, a header, none) and how the
  result comes back (a `Location` header, a JSON field, or the image itself). The integration was
  tested against a local imitation of the TinyPNG protocol, **not** against the real service.
- Privacy and safety: HTTPS only (plain http only for this computer, for testing); redirects are never
  followed and the result address must be on the same host; the key is stored encrypted for your
  Windows account (DPAPI) or read from an environment variable (`MEDIACOMPACT_API_KEY`); uploads
  per month are limited (500 by default) and counted; the service is skipped when the local result
  already saved 60% or more, and for pictures over 5 MB. The service's own terms apply to what you
  upload.

## Configuration

`%LOCALAPPDATA%\MediaCompact\config.json` (or `data\config.json` in portable mode). The Settings
window has five tabs (Quality, Folders, Clipboard and general, Online, Limits) and a *Folder
settings* dialog per folder (sub-folders, file types, where copies go, naming, quality, minimum size,
clean-up after N days), so the file never needs to be edited by hand; experts can still use
*Edit settings file...*.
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
`subdir`, `mirrored`. Every key and its default is listed in [docs/CONFIGURATION.md](docs/CONFIGURATION.md). The example
in [docs/PRD.md](docs/PRD.md) section 6 is partial.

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
- Reduced quality is lossy by design and is the only mode (besides AI) in which pixels change. It
  needs far more memory than lossless modes (about 32 bytes per pixel).
- The online service integration has not been run against a real account.

## Build from source on Windows

1. Install [Git for Windows](https://git-scm.com/download/win).
2. Install [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/#build-tools-for-visual-studio) with the **Desktop development with C++** workload, including the x64 MSVC tools and a Windows SDK. [Microsoft’s setup guide](https://learn.microsoft.com/en-us/windows/dev-environment/rust/setup)
3. Install [Rust via rustup](https://rustup.rs/) and use the stable `x86_64-pc-windows-msvc` toolchain. The project requires Rust 1.88 or newer.

Open PowerShell in the directory where you want the checkout.

```powershell
git clone https://github.com/dipenparmar12/mediacompact.git
Set-Location mediacompact
rustup override set stable-x86_64-pc-windows-msvc
rustup component add rustfmt clippy
```

### Build the tray and CLI executables

```powershell
cargo build --release --locked
```

The binaries are `target\release\mediacompact-tray.exe` and `target\release\mediacompact.exe`.

To try the new build, first choose **Exit** from the menu of any MediaCompact tray instance you
already have open. Then run the new tray executable or use the command-line tool.

```powershell
Start-Process .\target\release\mediacompact-tray.exe
.\target\release\mediacompact.exe --help
```

### Build the installer and distribution files

Run this from the repository root. It builds both executables and embeds them in the installer.

```powershell
powershell -NoProfile -File .\scripts\package.ps1
```

The script regenerates the `releases\` directory with these files.

| File | Use |
|---|---|
| `MediaCompact-Setup-x64.exe` | Per-user Windows installer |
| `MediaCompact-x64.exe` | Standalone tray executable |
| `mediacompact.exe` | Standalone command-line executable |
| `MediaCompact-portable-x64.zip` | Portable bundle with both executables |
| `SHA256SUMS.txt` | Checksums for the distribution files |

### Publish a GitHub release

Push a new version tag to run **Release Windows assets** in GitHub Actions. The tag must match
the package versions in `Cargo.toml` and `installer/Cargo.toml`, with a `v` prefix. These commands
publish the current `0.1.0` version once the workflow is on `main`. The tag `v0.1.0` already exists in
the local repository (`git tag -l`); if it is already on `origin`, do not create it again.

```powershell
git push origin main
git tag -a v0.1.0 -m "MediaCompact v0.1.0" main
git push origin refs/tags/v0.1.0
```

Follow the build in [GitHub Actions](https://github.com/dipenparmar12/mediacompact/actions/workflows/release.yml).
After the workflow succeeds, confirm the installer, both standalone executables, the portable ZIP,
and checksums appear under **Assets** on the [release page](https://github.com/dipenparmar12/mediacompact/releases/tag/v0.1.0).
For later releases, update both manifest versions and their lockfiles before tagging.

Run `powershell -File .\scripts\build.ps1` for formatting checks, linting, tests, and a release
build. If long paths cause linker error `LNK1104`, pass `-TargetDir C:\mc-target` to either script.

The regular tests use an isolated tray instance. For the opt-in tests that use the live clipboard
and global hotkey, quit MediaCompact first and save anything you need from the clipboard. Run
`cargo test --release --test e2e -- --ignored --test-threads=1` to run those tests and the slower
end-to-end tests.

Layout: `src/config.rs` settings; `src/compression/` codecs and verification (no UI code);
`src/job.rs` per-file safety checks; `src/engine.rs` scheduling, dedup, governor, worker control;
`src/worker.rs` isolated worker; `src/queue.rs`, `src/resources.rs`, `src/storage/`;
`src/ipc.rs` named pipe; `src/app/` tray, watcher, clipboard, settings and folder dialog; `src/external.rs` the optional online client; `src/cli.rs`;
`installer/` the setup program. Details in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Documents

[PRD](docs/PRD.md) · [Architecture and security review](docs/ARCHITECTURE.md) ·
[Benchmarks](docs/BENCHMARKS.md) · [Test report](docs/TEST_REPORT.md) ·
[Third-party licenses](THIRD_PARTY_LICENSES.md) · [License (MIT)](LICENSE)
