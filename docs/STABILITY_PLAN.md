# Stability plan: stop, remove, resume and queue control

Status: implemented on branch `feat/2026-12-updates` (2026-12-21). See "Implementation status" at the end.

Goal: what is deployed works 100% on Windows. This plan lists the problems found by reading the
code, groups them, and gives a fix order. Each item says how sure we are:

- **Confirmed** = the code path was read and the failure follows from it.
- **Suspected** = looks wrong, needs a reproduction before fixing.

Nothing here was fixed yet. No fix is started until the plan is approved.

## What the user reports

1. After a compress or compact run starts, it cannot be stopped.
2. Stopping one item from the progress window's right-click menu: the item does not start again
   (no way to resume it), and some items cannot be removed.
3. Many related logic bugs; behaviour differs from what the UI promises.

## How stop works today (short map)

| Layer | File | What it does |
|---|---|---|
| Queue | `src/queue.rs` | Holds waiting jobs. `remove`, `clear_waiting`, per-area pause. A popped job goes to `in_flight`. |
| Engine | `src/engine.rs` | `cancel(path)` asks the worker registry to stop, else records the path in `stops`. `run_job` checks `stops` at start and around the slot wait. |
| Worker | `src/worker.rs` | One child process per file inside a Job Object. Stop = set a named event, wait the grace period, then `TerminateJobObject`. |
| App | `src/app/mod.rs` | `stop_running`, `remove_running`, `remove_waiting`, `stop_all`, `start_batch_with`. |
| Progress | `src/progress.rs` | Row state: Waiting, Running, Done. `stop_requested`, `remove_when_done`. |
| Window | `src/app/progress_ui.rs` | Buttons and right-click menu: Stop, Remove, Retry, Run next/last, Stop all, Pause. |

The core mechanism (event + job object) is sound and has tests (`tests/cancel.rs`, `tests/cancel_coop.rs`).
The problems are in the layers around it: who can reach Stop, which states Stop works in, and
bookkeeping that goes stale.

## Findings

### A. Stop is hard to reach (explains "I cannot stop it")

| # | Finding | Status |
|---|---|---|
| A1 | **Stop all exists only inside the progress window.** The tray menu has Pause and Resume but no Stop. The CLI `mediacompact stop` quits the whole app (`Req::Exit`). There is no IPC request to stop work. A batch started from Explorer with the window closed cannot be stopped without finding and opening the window. | Confirmed (`src/app/tray.rs`, `src/cli.rs:164`, `src/ipc.rs` `Req`) |
| A2 | **Per-item Stop is only offered for rows in state Running.** Waiting rows only get Remove. A row that is running but momentarily back in Waiting (resource or locked-file retry) cannot be stopped at all. | Confirmed (`progress_ui.rs` `context_menu`, `stop_selected`) |
| A3 | **Pause does not stop anything.** Running jobs finish; the UI text says so, but users read "pause" as "freeze". There is no pause-and-stop for the running file. | Confirmed by design, UX gap |

### B. Stop and remove race with the queue (explains items that "come back" or never stop)

| # | Finding | Status |
|---|---|---|
| B1 | **Stop all can miss a job that was just popped.** `Queue::pop` emits `Started` after releasing its lock. In that gap the job is no longer in `items` (so `clear_waiting` skips it) and the tracker still shows it as Waiting (so `stop_all` does not list it as running). It is neither removed nor stopped and runs to the end. | Confirmed by reading `queue.rs:pop`, `app/mod.rs:stop_all` |
| B2 | **A retried job can come back after Stop all.** When a running job ends with `Outcome::Retry` (locked file, low resources), `dispatch` calls `queue.requeue`, which re-adds it even though Stop all already cleared the queue. The `stops` entry is only checked when the job next runs, which can be minutes away (backoff up to `MAX_RESOURCE_DELAY`) or never while the area is paused. The row sits in "stopping" the whole time. | Confirmed for the requeue path; delay length needs a repro |
| B3 | **Stale stop requests.** `Engine::stops` and `Registry::pending` are cleared only on a `QueueEvent::Queued` event. A second Stop click (the first already removed the worker from `live`), or a Stop on a job that just finished, leaves an entry behind. If the file is later *coalesced* into a waiting job (no `Queued` event) it is cancelled at once with "stopped by you" though the user did nothing. | Confirmed for the stale entry; user-visible effect needs a repro |
| B4 | **After the first Stop, the worker is no longer in `Registry::live`.** `cancel_all` at exit and a second Stop do not see it, so the worker gets the full grace period (up to 30 s) before it is killed, and quitting the app can leave it running that long. | Confirmed |
| B5 | **No stop check while waiting for the file to settle** (`engine.rs` readiness step). A stopped job waits until the check is over before it ends. | Suspected |
| B6 | **Dispatcher threads block inside `run_job`.** With the default of one worker, one job stuck in a long wait holds every other job back. `acquire` waits with no timeout. | Suspected, needs a repro |

### C. Retry and resume lose information (explains "it did not start again")

| # | Finding | Status |
|---|---|---|
| C1 | **Retry calls `start_batch(paths, false, None)`.** The item gets the default settings, not the folder rule, quality, destination or original-file option it had. A retried Compress Folder item can write somewhere else with other settings. | Confirmed (`progress_ui.rs:retry`) |
| C2 | **Retry always uses origin `Batch`.** Items from watched folders or the clipboard move to the Batches area. If Batches is paused the retry silently waits; it also changes which pause button affects it. | Confirmed |
| C3 | **Retry of a Skipped item is skipped again** ("already processed") because `force` is off. | Suspected |
| C4 | **Retry while the stopped worker is still ending.** The push lands in `redo`, counts as "not accepted" in `start_batch_with`, and the batch counter is decremented although the job is queued later. The batch summary can show early or never. | Confirmed by reading; needs a repro |
| C5 | **A new run wipes the old results.** `Tracker::queued` on an idle tracker resets the batch totals and, for Batches, deletes every finished row. Retrying one failed item erases the other failures and resets "3 of 500" to "1 of 1". | Confirmed |
| C6 | **There is no "Start" for a stopped item**, only Retry. The Stopped row cannot be resumed in place, which is what the user expects from "stop / start". | UX gap |

### D. Windows specific

| # | Finding | Status |
|---|---|---|
| D1 | **Path comparison is inconsistent.** `Registry` compares paths without case (`same_path`). `Queue::push`, `in_flight`, `Engine::stops`, `Tracker::find_open` and `Queue::remove` compare exact. `C:\Pics\A.jpg` from Explorer and `c:\pics\a.jpg` from the watcher are two jobs, two rows, and a Stop or Remove can hit one and miss the other. | Confirmed |
| D2 | **Long paths, UNC paths, `\\?\` prefix and 8.3 names** are not normalised before comparing. | Suspected |
| D3 | **GUI actions have no automated tests.** `progress_ui.rs` (1,894 lines) and `tray.rs` have none for stop, remove, retry, or the right-click selection fix. Tests cover the engine and worker only. | Confirmed |
| D4 | **Windows 10, high-DPI mixed monitors, real Explorer restart, antivirus holding files** are listed as not tested in `docs/TEST_REPORT.md`. | Confirmed (stated in the report) |
| D5 | **Locked files (Defender, OneDrive, Explorer preview)** end as "gave up after N retries" after about 30 s of back-off; the row then looks failed and the file is not retried later. | Suspected |

### E. Design inconsistencies to settle first

- What does Stop mean for a waiting item: remove it, or hold it as "stopped" so it can be started again?
  Today the answer differs between the menu (Remove), Stop all (removes) and Retry (re-adds with defaults).
- Should Stop all clear the tray's pause state, and should it be in the tray menu?
- Should Retry keep the original job settings (recommended: yes).

## Fix plan

Order is by user impact, with the shared design decision first. Each phase ends with tests and a
manual Windows check from the list below.

### Phase 0: reproduce and lock in (before any fix)
- Add a script or test for each Confirmed item that can fail today (B1, B2, B3, C1, C4, C5, D1).
- Run `cargo test` on the current branch to get a baseline (a run was started when this plan was written; result below).
- Decide the three questions in section E.

### Phase 1: make Stop always work (A1, A2, B1, B2, B4)
1. Make `Queue::pop` mark the job in progress *and* emit `Started` before any other thread can run
   Stop all, or let `stop_all` stop everything in `in_flight` regardless of tracker state.
2. A single "stop generation" that `requeue` and `finish`/`redo` check, so a job cancelled by Stop all is
   never put back.
3. Keep a stopped worker in the registry until it has ended, so a second Stop and exit see it.
4. Add Stop to the tray menu and an IPC/CLI `stop` request (separate from `Exit`). Offer Stop on any
   Waiting or Running row.

### Phase 2: stop bookkeeping (B3, B5, B6)
1. Clear `stops` and `pending` when a job ends (not only on a new `Queued` event).
2. Check `stops` during the settle wait; give `acquire` a timeout loop that also checks shutdown.

### Phase 3: retry and resume (C1 to C6)
1. Retry re-queues the item with the same origin and rule as before (keep them on the row).
2. Keep totals and other finished rows when one item is retried.
3. Fix batch counting when a push is coalesced into `redo`.
4. Add "Start" for a Stopped row if the section E decision is to hold stopped items.

### Phase 4: Windows correctness (D1, D2, D5)
1. One `canonical_key(path)` (case-folded, `\\?\` stripped, separators normalised) used by queue,
   engine, registry and tracker.
2. Locked-file retries: longer total wait with a visible reason, and a "Retry" that works.

### Phase 5: tests and release checks (D3, D4)
- Unit tests for tracker and queue state transitions; a headless test for `App::stop_all`,
  `remove_*` and retry.
- Add the manual checklist below to `docs/TEST_REPORT.md` and run it on Windows 10 and 11.

## Manual Windows checklist (every release)

1. Compress Folder with 500 files: Stop all from the progress window; nothing keeps running; task manager shows no `mediacompact` worker.
2. Same, with the progress window closed: stop from the tray.
3. Right-click a running row, Stop; it ends within the grace time and shows Stopped; Retry starts it with its original settings.
4. Right-click a waiting row, Remove; it never runs. Select several rows (Ctrl and Shift), Remove all.
5. Pause, then Stop all; Resume; nothing starts.
6. Stop one item while another batch is paused and while resources are low.
7. Same file added from Explorer and from a watched folder with different path case; one row only.
8. Quit the app during a run; no worker processes or temp files remain.
9. Lock a file (open in an editor with sharing denied); the row explains why and can be retried later.
10. Repeat 1 to 9 on Windows 10 and on a 125% and 150% scaling display.

## Implementation status

Decisions taken (the section E questions): Stop on a waiting item removes it from the queue (it never
runs); Stop all is in the tray menu and as `mediacompact stop-all`; Retry keeps the item's original
origin and settings.

| Item | Result |
|---|---|
| A1 | Done: tray "Stop all compression...", IPC `StopAll`, CLI `stop-all` (`stop` still quits the app). |
| A2 | Done: Stop works on waiting rows (removes them) and running rows. Pause is unchanged on purpose. |
| A3 | Not changed: Pause lets the running file finish; use Stop to end it. |
| B1 | Done: Stop all also stops every job a worker has taken (`Queue::in_flight_paths`). |
| B2 | Done: a stopped job that ends in a retry is finished as stopped, never re-queued (`Engine::dispatch`). |
| B3 | Done: stop requests are only recorded for files the queue knows, and cleared when a job ends. |
| B4 | Done: the worker stays in the registry while it ends; a second Stop and quitting still see it. |
| B5 | Done: stop is checked after the settle wait. |
| B6 | Done: the slot wait wakes every 250 ms and re-checks. A job stuck inside a worker is still ended only by Stop or the timeout. |
| C1, C2 | Done: `App::retry` re-queues with the saved origin and settings. |
| C3 | Done: retrying a Skipped row forces the run. |
| C4 | Not changed: a file added again to a batch *while it is being processed* can end the batch summary early. Rare; no data is lost. |
| C5 | Done: `Tracker::reopen` keeps the batch totals and other results. |
| C6 | Done: the menu says "Start again" for stopped rows. |
| D1 | Done: one `path_key` (case, `\\?\` prefix, slashes) in the queue, engine, registry and progress rows. UNC and 8.3 short names are not expanded. |
| D3 | Partly: new tests in `tests/stability.rs` cover the queue, tracker and registry. The Win32 window code itself is still checked by hand (checklist above). |
| D4 | Open: Windows 10, high-DPI and antivirus are not tested. |
| D5 | Not changed: a file locked for more than about 30 s still ends as failed; Retry works from the window. |

## Not examined yet

- `src/app/watcher.rs`, `clipboard.rs`, `tray.rs` beyond stop paths, `storage/*`, and the compression codecs
  were not reviewed for this plan. `compress_ui.rs` and `settings.rs` were not read.
- The installer (`installer/`) and the upgrade path.
- Whether the running deployed build matches the current branch. Check the deployed version number first.
