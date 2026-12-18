# MediaCompact documentation

Offline screenshot and image optimizer for Windows, lossless by default. Originals are never touched; each
optimized copy is decoded again and compared before it is published. Optional lossy "reduce quality"
mode; an optional online optimizer exists but is off by default and needs your consent.

| I want to... | Read |
|---|---|
| Install and use it, see CLI options, limits and what it can optimize | [../README.md](../README.md) |
| Change settings or write folder rules | [CONFIGURATION.md](CONFIGURATION.md) |
| Build, test, package, release, or contribute | [DEVELOPMENT.md](DEVELOPMENT.md) |
| Understand how it works, why lossless is provable, and the security review | [ARCHITECTURE.md](ARCHITECTURE.md) |
| See what was required and the acceptance criteria | [PRD.md](PRD.md) |
| See measured speed, memory and idle cost | [BENCHMARKS.md](BENCHMARKS.md) |
| See what was tested, defects found, and what was **not** tested | [TEST_REPORT.md](TEST_REPORT.md) |
| Check third-party licenses | [../THIRD_PARTY_LICENSES.md](../THIRD_PARTY_LICENSES.md) |

## Reading paths

- **User:** README, then CONFIGURATION if you need folder rules.
- **New developer:** README, ARCHITECTURE (module map and "One job, end to end"), DEVELOPMENT.
- **Reviewer or auditor:** ARCHITECTURE (verification, security review), TEST_REPORT, then DEVELOPMENT
  "Known gaps".

## Facts worth knowing in one minute

- Two programs from one library: `mediacompact-tray.exe` (GUI) and `mediacompact.exe` (CLI). Either
  can run as the isolated worker (`__worker`, hidden). `installer/` is the per-user setup.
- One job = one file in, one report out, processed in a separate worker process inside a Windows Job
  Object (memory limit, timeout). A crash cannot take the tray app down.
- Verification: pixels (BLAKE3 of all pixel bytes plus dimensions, colour type, bit depth) must match
  via an independent decoder; strict mode also compares metadata. Anything unprovable is discarded.
- Reduced mode (`mode: reduced`, `quality.reduction_percent` 1-90) is lossy but checked against a PSNR floor; files named "compressed" are skipped (`--force` overrides). See [CONFIGURATION.md](CONFIGURATION.md) for the `external` online service.
- Supported: PNG, BMP (to PNG/WebP), JPEG (coefficient-preserving), lossless WebP; lossy WebP only in reduced mode. Skipped on purpose:
  GIF, APNG, animated or lossy WebP, symlinks/junctions.
- State lives in `%LOCALAPPDATA%\MediaCompact` (or `data\` beside the exe in portable mode).
- Lossless saves **transfer size**, not disk space and not AI-model token cost.

## Status of the claims in these documents

Confirmed by reading the code in this checkout (2026-12-18): configuration keys and defaults
(`src/config.rs`), CLI subcommands and exit codes, the IPC command set, the tray menu labels, the
build scripts and CI workflows, and the crate versions in `Cargo.lock`. The test sources are in
`tests/` (118 `#[test]` functions in the current source). The recorded test run
(`test-run-2026-12-18.txt`) and the benchmark figures came from one Windows 11 machine and were
**not re-run** for this review; the per-file test counts in TEST_REPORT.md now match the source, but
the pass results do not cover the five tests added after that run (see [DEVELOPMENT.md](DEVELOPMENT.md),
"Known gaps"). Not tested at all: Windows 10, code signing, other CPU architectures.
