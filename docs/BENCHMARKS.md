# Benchmarks

All numbers below were measured on one machine, on 2026-12-18, with release builds
(`opt-level = "s"`, LTO). Nothing here is an estimate. Raw data and the scripts that produced it are in
[`benchmarks/`](../benchmarks) (`run-idle.ps1`, `run-throughput.ps1`, `run-misc.ps1`, `results/`).

**Test machine:** Intel Core i7-10750H (6 cores / 12 threads), 16 GB RAM, SSD system drive, Windows 11
Home 10.0.26300, Windows Defender real-time protection on, other applications running. This is a
mid-range laptop, **not** the low-end or RAM-constrained machine the product targets. Behaviour under
tight limits was therefore tested by lowering the limits (below) rather than by starving real hardware.
Windows 10 was not tested.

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
| Network | zero | 0 TCP connections or listeners, 0 UDP endpoints for the tray and its workers; no networking crates in the dependency tree | met (connection table and code review; no packet capture) |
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

- A genuinely low-end or memory-starved machine, a hard disk (HDD), Windows 10, battery operation, or
  a machine under sustained CPU load.
- Real photographs and real screenshots; the ratios above will differ with real content.
- Network traffic with a packet capture (only the connection table and a code and dependency review).
- Repeat runs and variance for throughput (single runs).
