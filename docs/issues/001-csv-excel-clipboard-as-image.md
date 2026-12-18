# Keep copied CSV and Excel data as text instead of converting it to an image

## Summary

When a user copies tabular data from a CSV file or an Excel sheet, MediaCompact sometimes treats the clipboard content as an image and converts it, so the paste the user gets is not the data they copied. The app needs to recognise what kind of content was copied and handle each kind correctly.

## Why this matters

Copying cells from a spreadsheet is a common way to share data with people and AI tools. If the clipboard is turned into a picture, the recipient loses the text and numbers, and the user may not notice until after pasting. Data loss of this kind undermines trust in the clipboard feature, which is meant to make pictures smaller and leave everything else alone.

## Current behaviour

- The clipboard watcher (`src/app/clipboard.rs`, `has_image_formats`) treats any copy that has a PNG, DIB or DIBV5 format as an image. Text formats are not inspected, so a copy that carries both text and a picture is handled as an image.
- With the defaults (clipboard mode *Preserve*, *paste copied pictures as files* off) the clipboard is not changed. The clipboard is replaced when *Replace* mode is on, or when *paste as file* is on. In both cases a successful optimisation (and, with *paste as file*, a skipped one) publishes its result onto the clipboard, which removes the other formats of the copy.
- Not yet confirmed on a real machine: which clipboard formats Excel (desktop and web) and CSV-based viewers put on the clipboard for a cell copy. The bug report says a picture is produced; whether the picture format is present in that case must be checked first.

## Goals

- Copied tabular data (CSV or Excel cells) must reach the clipboard in a form that keeps its text and table structure.
- Real image copies (screenshots, pictures copied from an image editor or browser) must continue to be optimised as they are today.
- When content contains both a picture and usable text or table data, the app must choose the representation the user most likely wants, and must not silently discard the other.

## Requirements

1. Tabular copies from Excel and CSV-based sources are detected as data, not as images, and are left unchanged by the clipboard optimiser.
2. Copies that are genuinely pictures are still optimised, under the existing clipboard settings (Replace or Preserve).
3. If a copy carries both a picture and tabular text, the text/table representation is kept available to paste.
4. The behaviour is the same for a single cell, a row, and a block of cells.
5. The user can see in the settings or the log that a copy was left alone because it was data, so they understand what happened.

## Acceptance criteria

- Copying a block of cells from Excel and pasting into a plain text editor gives the same text as before MediaCompact was running.
- Pasting the same copy into Excel keeps the cell structure.
- Copying a screenshot or an image from a browser still produces an optimised picture when clipboard optimisation is on.
- No copy of tabular data is replaced by a picture in any of the clipboard modes.

## Out of scope

- Converting spreadsheet data into a different file format.
- Changes to how screenshots are saved to disk.

## Open questions

- Which Excel and CSV-source representations does Windows expose in each common case (Excel desktop, Excel web in a browser, a CSV opened in a text editor)? These need to be checked on real machines.
