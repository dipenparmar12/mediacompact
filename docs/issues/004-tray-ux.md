# Improve system tray status and menu UX

## Summary

The MediaCompact tray icon and its menu are the main way people control the app, but the experience does not yet match the polish users expect from well-known sync tools such as Dropbox and OneDrive. The tray experience needs a clear, consistent and reliable UX: what the app is doing, what it has done, and what the user can change, all reachable in a few clicks.

## Why this matters

MediaCompact runs in the background. Users only see it through the tray. If they cannot tell at a glance whether it is working, paused, or has a problem, they will either distrust it or turn it off. Sync tools that users trust show status clearly and make common actions obvious.

## Current behaviour

- The tray menu starts with a status line (for example `Status: Idle, watching 1 folder(s)`) and offers Compress File, Compress Folder, Copy Latest Optimized Image, Copy Latest File Path, Open Output Folder, Pause/Resume, Statistics, Settings and Exit (`src/app/tray.rs`).
- The tray icon is one static icon (`src/app/icon.rs`). It does not change for working, paused, waiting or error states. The tooltip shows `MediaCompact` or `MediaCompact (paused)`.
- The status line can show `Paused (N waiting)` while paused; it does not show progress for a running batch.
- Balloon notifications exist but are off by default (`notifications`) and show at most one every 15 seconds.
- Recent per-file results are not shown in the tray. The Statistics window shows totals; per-file detail is in the log files.

## Goals

- The tray icon and its menu show the current state at a glance.
- Recent activity and problems are easy to find without opening log files.
- Common actions are reachable in one or two clicks.

## Requirements

1. The tray icon reflects distinct states: idle, working, paused, waiting for resources (for example low memory or battery saver), and needs attention (for example a repeated failure).
2. The tray menu shows a short status line stating the current state and, when working, the progress of the current batch.
3. The menu offers the most common actions: pause or resume, open the progress view, compress a folder, open settings, and copy the latest optimised image.
4. Recent results (for example the last few items compressed, with their outcome) are reachable from the tray.
5. Notifications are shown only for events the user needs to act on, such as a failure or a quota limit, and can be turned off.
6. Wording throughout the tray uses plain language, with no internal terms.
7. The tray remains responsive and does not use noticeable CPU or memory while idle.

## Acceptance criteria

- A user can tell from the tray icon alone whether MediaCompact is working, paused, or waiting.
- A user can find the last few results and open the progress view from the tray in no more than two clicks.
- Notifications appear only for the events listed in requirement 5.
- Idle resource use is unchanged from the current release (see the benchmarks document).

## Out of scope

- A full main window or dashboard.
- Cloud sync features.

## Open questions

- Which tray states are worth distinguishing for users, and which would only add noise?
- Should notifications use the Windows notification centre or in-tray messages only?
