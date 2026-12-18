# #2 Need progress bar, running items, completed items out of total if batches), stop,start que management and UI for that

## Summary

When MediaCompact compresses many files at once (for example after a folder is added, or during a large batch), the user has no clear view of what is happening. The app needs a progress view that shows running, completed and remaining items, and lets the user control the queue: stop, start and manage what is waiting.

## Why this matters

Batches can contain hundreds or thousands of images and take a long time. Without progress and control, the user cannot tell whether the app is working, how long it will take, or how to stop it if it is using too many resources or the wrong files. Trust in a background tool depends on being able to see and control it.

## Current behaviour

- Work is queued and processed one item at a time in a separate worker.
- The queue is limited in size, and repeated events for the same file are merged.
- The user has no progress indicator for a batch and no list of what is running, done or waiting.
- The user can pause the app as a whole, but cannot manage individual queued work.

## Goals

- Show, for the current batch, how many items are running, completed, and how many remain out of the total.
- Show the items that are running and the items that have completed.
- Let the user stop, start and manage the queue from the same place.

## Requirements

1. A progress view shows totals for the current batch: completed, running, waiting, and the overall total, with a visual progress bar.
2. The view lists currently running items and recently completed items, with the file name and the result (smaller, unchanged, failed, or skipped).
3. For a batch, the total reflects the items accepted into it, and the counts update live.
4. The user can stop the whole queue, and can start it again, without losing the items still waiting.
5. The user can remove or reorder waiting items before they run.
6. Items that failed or were skipped show the reason in plain words.
7. The view can be closed without affecting the work in progress.
8. Progress and queue state stay accurate across a pause, a resume and a restart of the app.

## Acceptance criteria

- With a batch of 500 images, the user sees the completed count rise as items finish, and the total stays fixed.
- Pressing stop halts further items; pressing start continues from the next waiting item.
- A removed waiting item is never processed.
- Completed and failed items are visible after the batch finishes, until the user clears them.

## Out of scope

- Remote or multi-machine queue monitoring.
- Scheduling batches for a future time.

## Open questions

- How long should completed items remain visible before they are cleared automatically, if at all?
- Should the progress view open automatically when a batch starts, or only when the user asks for it?
