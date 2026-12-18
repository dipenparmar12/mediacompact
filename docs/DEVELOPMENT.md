# Development guide

For anyone building, changing, testing or releasing MediaCompact. Design rationale is in
[ARCHITECTURE.md](ARCHITECTURE.md); product rules are in [PRD.md](PRD.md).

## Prerequisites

- Windows 10/11 x64 (the crate is Windows-only; it uses Win32 APIs directly).
- Rust stable 1.88+ with the **MSVC** toolchain (`edition = "2024"`, `rust-version = "1.88"`).
- PowerShell for the scripts. No other tools; C code (mozjpeg, libwebp, libdeflate, BLAKE3) is
  compiled from vendored crate sources by `cargo`.

## Repository map

| Path | What |
|---|---|
| `src/lib.rs` | shared library used by both programs |
| `src/main.rs` | `mediacompact.exe`, the CLI (console subsystem) |
| `src/bin/mediacompact-tray.rs` | `mediacompact-tray.exe`, the tray app (GUI subsystem) |
| `src/{config,job,engine,worker,queue,resources,ipc,cli}.rs` | see the module map in ARCHITECTURE.md |
| `src/compression/`, `src/storage/`, `src/app/` | codecs and verification; output/index/cache/log; tray, watcher, clipboard, settings |
| `build.rs`, `mediacompact.manifest` | embeds the manifest (`asInvoker`, no admin) |
| `installer/` | separate crate: the per-user setup program, embeds both exes |
| `tests/*.rs` | integration tests (pipeline, codecs, ai_mode, config_and_output, reduced, external, state, engine, faults, e2e) |
| `examples/bench.rs` | throughput/memory benchmark driver |
| `.github/workflows/ci.yml` | on pushes to `main` and on pull requests: `cargo fmt --check`, `clippy -D warnings`, `cargo test --locked`, release build |
| `.github/workflows/release.yml` | on a `v*` tag: checks the tag against both manifest versions, packages, publishes the GitHub release assets |
| `scripts/` | `build.ps1`, `package.ps1`, `run-all-tests.ps1`, `licenses.ps1` |
| `benchmarks/` | PowerShell harnesses and raw results behind BENCHMARKS.md |
| `releases/` | **git-ignored** build output; attach to GitHub Releases instead of committing |

## Everyday commands

Run from the repository root.

```powershell
powershell -File scripts\build.ps1            # fmt --check, clippy -D warnings, tests, release build (all --locked)
powershell -File scripts\package.ps1          # releases\: exes, installer, portable zip, SHA256SUMS.txt
powershell -File scripts\run-all-tests.ps1    # everything, including slow tests that touch the machine
powershell -File scripts\licenses.ps1         # refresh THIRD_PARTY_LICENSES.md
```

- Always `--locked`: `Cargo.lock` is committed and pinned on purpose (supply-chain policy).
- End-to-end tests drive a separate tray instance, so the regular build can run while MediaCompact
  is open. Quit MediaCompact before running the opt-in clipboard and hotkey tests.
- Linker error `LNK1104` in a deeply nested checkout: pass a short target dir,
  `-TargetDir C:\mc-target`. `package.ps1` already defaults to a short temp path.
- The installer is built by `package.ps1` with `MC_TRAY_EXE` and `MC_CLI_EXE` pointing at the release
  exes; building `installer/` alone needs those variables set.

## Making a change

1. Keep verification first. A candidate is only published after an independent decode matches the
   source fingerprint (see "Verification" in ARCHITECTURE.md). Do not weaken or bypass it.
2. Keep `config`, `compression`, `job`, `storage` free of UI and event code.
3. New config key: add it to the struct in `src/config.rs` (with `#[serde(default)]` semantics),
   range-check it in validation, and update [CONFIGURATION.md](CONFIGURATION.md) and the PRD default
   JSON (section 6).
4. New file format: only after verification tests exist for it (PRD milestone 5). Unverifiable formats
   (GIF, APNG) are skipped, not best-effort.
5. No telemetry or new dependencies without a strong reason; the dependency tree is audited
   (`cargo audit`) and has no networking crates. The only network code is `src/external.rs`
   (OS WinHTTP), used only when the user enables the online service.
6. Run `scripts\build.ps1` before pushing. CI (`.github/workflows/ci.yml`) runs the same steps.

## Release checklist

1. Bump `version` in `Cargo.toml` (and `installer/Cargo.toml` if it tracks it).
2. `scripts\run-all-tests.ps1`, then update [TEST_REPORT.md](TEST_REPORT.md) and, if performance
   could have changed, [BENCHMARKS.md](BENCHMARKS.md) with real results.
3. `cargo audit`; refresh `THIRD_PARTY_LICENSES.md` if dependencies changed.
4. `scripts\package.ps1`; verify `releases\SHA256SUMS.txt`.
5. Smoke test the installer (silent install, run, uninstall while running) and the portable zip.
6. Tag and publish a GitHub Release with the files from `releases\`. Binaries are not code-signed;
   say so in the release notes.

## Known gaps in this repository (read before relying on the docs)

- **Test counts in [TEST_REPORT.md](TEST_REPORT.md) are behind the source.** The suite is in the
  repository: `tests/*.rs` holds 118 `#[test]` functions, 111 that run in a plain `cargo test` and 7
  marked `#[ignore]` (clipboard, hotkey, registry, 1,003-file burst). The recorded run in
  `test-run-2026-12-18.txt` reports 113 (109 + 4); five tests were added after it. Re-run
  `scripts\run-all-tests.ps1` and update the counts before relying on them.
- The test suite's `#[ignore]` tests need an interactive Windows session (real clipboard, global
  hotkey, registry); CI runs only the plain `cargo test`.
- Windows 10 was never tested; only Windows 11 on one machine.
- Binaries are unsigned (SmartScreen warns on first run).
- Dark theme is not supported.

## Troubleshooting

| Symptom | Likely cause / fix |
|---|---|
| Second launch opens Settings instead of a new tray | by design: one instance per user. `mediacompact stop` first |
| CLI command acts on a running app | by design: routed over the user-only named pipe. `mediacompact doctor` shows which instance answers |
| Nothing is compressed | check `status`/`doctor`: paused, below the RAM/disk/CPU thresholds, file under `min_input_kb`, output budget reached, or the file is in a rule's output folder |
| Exit code `3` / `4` | skipped / deferred for resources (see README for all codes) |
| Config change has no effect | `mediacompact config validate`; an invalid file is reported and never overwritten |
| `LNK1104` while linking | path too long; use `-TargetDir C:\mc-target` |
