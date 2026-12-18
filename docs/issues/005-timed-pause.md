# Add timed pause options: 1, 5 or 10 minutes, until restart, or until re-enabled

## Summary

The user needs to pause MediaCompact for a chosen length of time, without having to remember to resume it. Today the app can be paused and resumed, but the pause has no duration. The pause should offer timed options and open-ended options so the user can choose how long the pause lasts.

## Why this matters

Users often pause the app while they need full computer speed, such as during a game, a video call, or a large export. If the pause never ends, the app may stay off for days without the user noticing, and screenshots or images then go unoptimised. Timed pauses let the user step away and trust that the app will return to work on its own.

## Current behaviour

- The user can pause and resume the app from the tray menu, or with `mediacompact pause` / `mediacompact resume`. The tray tooltip shows `MediaCompact (paused)` while paused.
- A pause has no set end time, and the app does not resume by itself.
- The pause is held in memory only (`src/queue.rs`); it is not written to the config file, so a restart always starts unpaused.
- Separately from the pause, Windows battery saver can hold processing when `resources.battery_saver` is set to `pause`, and `resources.pause_on_battery` can do the same on battery power. These are automatic conditions, not a user-chosen timed pause.

## Goals

- Let the user pick how long to pause.
- Make it clear when a pause will end, and show it in the tray.
- Ensure the app resumes on its own when a timed pause ends.

## Requirements

1. The pause option offers these choices: 1 minute, 5 minutes, 10 minutes, until the app restarts, and until the user turns it on again.
2. When a timed pause ends, the app resumes automatically without user action.
3. While paused, the tray shows the pause choice and, for timed pauses, when it will end.
4. The user can resume early at any time, and this cancels the timer.
5. Work that was waiting when the pause started stays queued and is processed after the app resumes.
6. A pause does not discard queued items or change any file.
7. The chosen pause is not kept after the app restarts, unless the user chose "until the app restarts" or "until I turn it on again", in which case the behaviour follows that choice.

## Acceptance criteria

- A 5-minute pause resumes the app automatically at the 5-minute mark, and the tray reflects the change.
- "Until restart" keeps the app paused until the app is started again, then resumes.
- "Until I turn it on again" keeps the app paused across restarts until the user resumes.
- Resuming early before the timer ends cancels the timer.

## Out of scope

- Pausing individual folders or file types.
- Scheduling pauses for set times of day.

## Open questions

- Should a pause also be cancelled when the computer goes to sleep or locks?
