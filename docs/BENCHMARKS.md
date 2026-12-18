# Benchmarks

All numbers below were measured on one machine, on 2026-12-18, with release builds
(`opt-level = "s"`, LTO). Nothing here is an estimate. Raw data and the scripts that produced it are in
[`benchmarks/`](../benchmarks) (`run-idle.ps1`, `run-throughput.ps1`, `run-misc.ps1`, `results/`).

**Test machine:** Intel Core i7-10750H (6 cores / 12 threads), 16 GB RAM, SSD system drive, Windows 11
Home 10.0.26300, Windows Defender real-time protection on, other applications running. This is a
mid-range laptop, **not** the low-end or RAM-constrained machine the product targets. Behaviour under
tight limits was therefore tested by lowering the limits (below) rather than by starving real hardware.
Windows 10 was not tested.

These figures are the recorded results. The documentation review of 2026-12-18 did not re-run the
benchmarks; the raw data in `benchmarks/results/` is the source for any number here.

## Against the PRD budgets

| Budget (PRD section 3) | Target | Measured | Verdict |
|---|---|---|---|
| Idle working set | 5-15 MB (25 MB max) | 11.5 MB at start, 13.4-13.6 MB over a 30-minute run | met |
| Settings window open | 50 MB max | 16.8 MB (tray with the window open); 2.2 MB after it closes | met |
| Standard compression, total | 128 MB | 44 MB (1080p photo, 5.4 MB PNG), 65 MB (4K screenshot-like image), host and worker together | met |
| Very large or incompressible image | defer / reject / higher limit | 22 MB incompressible 8.3 MP photo is deferred at the default budget (estimate 130 MB, exit code 4); with the budget raised it peaked at 116-120 MB in the worker | handled as specified |
| Idle CPU | <= 0.1% average | 0.000 CPU-seconds over 1,801 s (below the 15.6 ms timer resolution), 12 logical CPUs | met |
| Workers | 1 default | 1; tested up to 2 through Settings | met |
| Core executable | <= 30 MB | 2.4 MB (tray), 2.5 MB (CLI) | met |
| Installation | <= 50 MB | about 10.1 MB on disk (tray 2.4 + CLI 2.5 + uninstaller 5.2); nothing is downloaded at run time | met |
| Startup | <= 2 s | median 47 ms, worst 227 ms (10 runs, process start until the control pipe answers) | met |
| Network | zero with the online service off (the default) | 0 TCP connections or listeners, 0 UDP endpoints for the tray and its workers; no networking crates in the dependency tree | met (connection table and code review; no packet capture) |
| Queue | 32 bounded descriptors | peak 32 during a 1,003-file burst | met |

## Idle (30 minutes, then 10 minutes on the final build)

`run-idle.ps1`: tray running with one empty watched folder and clipboard monitoring on, sampled every 30 s.

| Run | Samples | Working set | Private bytes | CPU time used | Threads | Handles |
|---|---:|---|---|---|---|---|
| 30 min (build before the last UI/memory changes) | 61 | 13.4-13.6 MB (mean 13.5) | 1.8-1.9 MB | 0.000 s (0.031 s total, all at start-up) | 4-7 | 153-155 |
| 10 min, final shipped build | 21 | 11.4-11.7 MB (mean 11.6) | 1.8-1.9 MB | 0.000 s (0.016 s total, all at start-up) | 4-7 | 153-155 |

The 30-minute run used a build that did not yet have working-set trimming, the DPI-aware settings
layout or the AI mode; none of these touch the idle path, and the final-build run confirms it.

## Throughput and peak memory per image

`run-throughput.ps1` on generated images (no real photographs or screenshots): text and UI renderings
made with System.Drawing, and a "photo-like" image of smooth blobs plus fine noise. Each row is one
fresh process, so peak memory belongs to that image alone. Time covers decode, optimization,
independent verification of every candidate, but not process start. Eco tries one format, Balanced
compares PNG and WebP. Single runs, not averaged.

| Image | Effort | Result | Format | Input KB | Output KB | Saved | Time ms | Peak memory MB |
|---|---|---|---|---:|---:|---:|---:|---:|
| text-1080p.png | eco | compressed | png | 156 | 124 | 20.9% | 368 | 22.8 |
| ui-1080p.png | eco | compressed | png | 32 | 16 | 49.0% | 209 | 20.5 |
| photo-1080p.png | eco | compressed | png | 5466 | 3276 | 40.1% | 575 | 36.3 |
| photo-1080p.jpg | eco | compressed | jpg | 266 | 241 | 9.6% | 34 | 11.5 |
| photo-4k.png | eco | compressed | png | 21847 | 13028 | 40.4% | 2295 | 115.7 |
| flat-4k.png | eco | skipped | - | 29 | - | - | 682 | 56.5 |
| text-1080p.png | balanced | compressed | png | 156 | 117 | 25.2% | 1014 | 22.5 |
| ui-1080p.png | balanced | compressed | png | 32 | 15 | 54.6% | 738 | 21.2 |
| photo-1080p.png | balanced | compressed | png | 5466 | 3276 | 40.1% | 1878 | 36.2 |
| photo-1080p.jpg | balanced | compressed | jpg | 266 | 236 | 11.2% | 94 | 17.4 |
| photo-4k.png | balanced | compressed | png | 21847 | 13028 | 40.4% | 7405 | 115.7 |
| flat-4k.png | balanced | skipped | - | 29 | - | - | 2310 | 56.9 |
| already-optimized-text-1080p.png | balanced | skipped | - | 117 | - | - | 1101 | 22.5 |
| already-optimized-ui-1080p.png | balanced | skipped | - | 15 | - | - | 663 | 21.2 |
| already-optimized-photo-1080p.jpg | balanced | skipped | - | 236 | - | - | 94 | 17 |

Notes: the JPEG results are coefficient-preserving, so they are smaller but modest (about 10%),
as expected for lossless JPEG. Already optimized files are detected and left alone (the
"already-optimized" rows). Balanced never chose WebP here: these System.Drawing PNGs carry `sRGB`,
`gAMA` and `pHYs` chunks, strict mode refuses to drop metadata, and WebP cannot store those chunks,
so the WebP candidate is not eligible (real Windows screenshots often carry the same chunks; Pixel
lossless mode lifts the restriction).

## Second run: improved lossless, Maximum, and reduced quality

Same machine and script (`run-throughput.ps1`, raw data `results/throughput-v2.json`), after the
changes for the reduced-quality mode. This run **supersedes the table above where the two differ**:
Balanced improved (text 117 -> 114 KB, UI 15 -> 13 KB) because of libdeflate level 12 instead of the
default. Single runs, not averaged. "lossless" in the PSNR column means no lossy candidate was both
smaller and above the quality floor, so the lossless result was used (that is the designed fallback).

| Image | Setting | Result | Format | Input KB | Output KB | Saved | PSNR dB | Time ms | Peak MB |
|---|---|---|---|---:|---:|---:|---:|---:|---:|
| text-1080p.png | eco | compressed | png | 156 | 124 | 20.9% | - | 433 | 23 |
| text-1080p.png | balanced | compressed | png | 156 | 114 | 27.3% | - | 1305 | 24 |
| text-1080p.png | maximum | compressed | png | 156 | 114 | 27.3% | - | 4540 | 23 |
| ui-1080p.png | balanced | compressed | png | 32 | 13 | 58.3% | - | 1003 | 22 |
| photo-1080p.png | balanced | compressed | png | 5466 | 3276 | 40.1% | - | 1858 | 36 |
| photo-4k.png | balanced | compressed | png | 21847 | 13028 | 40.4% | - | 7413 | 116 |
| text-1080p.png | reduced 10% | compressed | png | 156 | 12 | 92.3% | 41.4 | 1203 | 39 |
| text-1080p.png | reduced 25% | compressed | png | 156 | 12 | 92.4% | 37.5 | 1478 | 39 |
| text-1080p.png | reduced 50% | compressed | png | 156 | 12 | 92.6% | 31.4 | 2708 | 39 |
| ui-1080p.png | reduced 10/25/50% | compressed | webp | 32 | 4 | 86.7% | lossless | 2.9-3.9 s | 53 |
| photo-1080p.png | reduced 10% | compressed | webp | 5466 | 3172 | 42.0% | lossless | 3082 | 90 |
| photo-1080p.png | reduced 25% | compressed | webp | 5466 | 295 | 94.6% | 36.7 | 2470 | 47 |
| photo-1080p.png | reduced 50% | compressed | webp | 5466 | 14 | 99.7% | 35.3 | 4248 | 47 |
| photo-1080p.jpg | reduced 10% | compressed | jpg | 266 | 52 | 80.5% | 41.2 | 1172 | 34 |
| photo-1080p.jpg | reduced 25% | compressed | jpg | 266 | 18 | 93.4% | 36.9 | 1294 | 34 |
| photo-4k.png | reduced 10% | compressed | webp | 21847 | 12619 | 42.2% | lossless | 12672 | 320 |
| photo-4k.png | reduced 25% | compressed | webp | 21847 | 756 | 96.5% | 36.5 | 8504 | 170 |
| photo-4k.png | reduced 50% | compressed | webp | 21847 | 37 | 99.8% | 35.8 | 15079 | 172 |

Reading this honestly:

- The test images are synthetic (smooth gradients, flat colour, rendered text, blob noise). They are
  far easier to quantize than real photographs, so "99.8%" says what the algorithm can do on
  smooth content, **not** what to expect from a camera photo. The real-screenshot table below is the
  realistic one.
- The noisy photo at 10% could not reach 41 dB cheaply and fell back to lossless, as designed.
- **Maximum is not better than Balanced** on this set (identical sizes, 3-4 times the time).
  Zopfli, the usual "maximum" deflate, was tried and rejected (see ARCHITECTURE.md).
- Peak memory for reduced mode is about 40 bytes per pixel (320 MB for 4K at 10%); the memory
  estimate uses 32 bytes per pixel, so 4K pictures need `memory_mb` of 512 or more.

### Real screenshots

Eight real Windows screenshots from the machine's own Screenshots folder (4.1 MB in total, PNG with
sRGB and gAMA chunks), read only, measured with `examples/bench.rs`:

| Setting | Saved (total) |
|---|---:|
| Strict lossless, Eco | 16.8% |
| Strict lossless, Balanced | 19.4% |
| Pixel lossless, Balanced (lossless WebP) | 43.4% |
| Reduced 10% (41 dB or better) | 71.8% |
| Reduced 25% (36.5 dB or better) | 91.8% |
| Reduced 50% (29 dB or better) | 94.6% |

The first row matches what the app achieved in real use before this change (56 files, 25.6% on
average, between 9.5% and 46%): lossless PNG recompression is limited to about a fifth of the file
for typical screenshots. Online optimizers get their large percentages from lossy colour reduction,
which the reduced rows reproduce on this computer.

## Burst of 1,003 files

`cargo test --release --test e2e a_burst -- --ignored`: 1,003 small PNGs (21 distinct contents, 3
damaged files) written into a watched folder in 0.6 s.

| Measurement | Result |
|---|---|
| Time until every file was handled | 24.7 s (release build); 245 s in a debug build |
| Queue peak | 32 (the bound), never more |
| Events dropped when full and recovered by the bounded rescan | 1,942 |
| Handled exactly once | 1,003 (21 compressed, 979 duplicate-content skips, 3 errors for the damaged files) |
| Tray working set during the burst | 19-21 MB peak (workers are separate processes) |

Two defects were found and fixed by this test: files skipped early were never recorded, so the rescan
re-queued the same ones forever; and with more files than the 500-entry history, early files were
processed twice.

## Behaviour under tight limits (real probes)

`run-misc.ps1` and the end-to-end tests lower the limits below what this machine has, so the real RAM,
disk and memory-estimate code paths decide:

| Condition | Result |
|---|---|
| Memory budget 64 MB, 4K screenshot-like image (estimate 89 MB) | deferred, exit code 4 |
| Free-RAM floor 60,000 MB (machine has about 5,900 MB free) | deferred, exit code 4; in the tray the job waits in the queue, state shows "suspended: only ... MB RAM free", and it runs by itself once the setting is relaxed |
| Free-disk floor 9,000,000 MB | suspended with the reason "only ... MB free on the destination drive" |
| Worker memory limit exceeded (Job Object) | worker killed, reported as an error, tray unaffected |
| Worker hang | terminated at timeout + 5 s, temp files removed |

## What was not measured

- The online service (no real account was available; only a local mock was used).

- A genuinely low-end or memory-starved machine, a hard disk (HDD), Windows 10, battery operation, or
  a machine under sustained CPU load.
- Real photographs and real screenshots; the ratios above will differ with real content.
- Network traffic with a packet capture (only the connection table and a code and dependency review).
- Repeat runs and variance for throughput (single runs).
