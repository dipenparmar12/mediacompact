# Add per-folder options for originals: keep, move to archive, or delete after verified compression

## Summary

When MediaCompact compresses images in a watched or chosen folder, the user needs to decide what happens to the original file. Today the original is always kept, and a per-folder option (*After saving a copy, move the original to an ignored Original subfolder*, off by default) can move it into an `Original` subfolder. There is no option to delete an original. The user needs a clear choice for the original: keep it as it is, move it to an archive, or delete it after the copy is verified.

## Why this matters

Keeping every original doubles disk use for large folders. Some users want the originals archived out of the way, and some want them removed once a verified smaller copy exists. Each choice has a risk of data loss, so the choice has to be explicit, understandable and reversible where possible.

## Current behaviour

- The original is kept and a smaller, verified copy is written next to it (the default).
- Each folder rule has the *archive original* option (`archive_original` in the config; checkbox in *Settings for this folder*). When on, the original is moved into an `Original` subfolder beside it after the verified copy is saved. Watched jobs leave managed `Original` folders alone. This works for any folder rule, not only the Screenshots folder.
- There is no option to delete originals. The folder rule's *Delete copies after (days)* (`retention_days`) deletes only generated copies that the app wrote, and only while they are unchanged.

## Goals

- Let the user choose, per folder, what happens to the original after a verified copy is made.
- Make the destructive choice hard to select by accident and easy to understand.
- Never remove an original unless the smaller copy has been verified.

## Requirements

1. Each watched or chosen folder has an option for its originals with these choices: keep the original as it is, move it to an archive location, or delete it after the copy is verified.
2. The default is keep the original as it is.
3. Choosing delete must show a clear warning that the original will be removed, and must require a deliberate confirmation.
4. Originals are only moved or deleted after the compressed copy has been checked and saved successfully. If any step fails, the original is left untouched.
5. A failed or skipped item never has its original changed.
6. Moved originals keep their file contents and file name, with a numbered name if a name already exists in the archive.
7. The chosen behaviour is shown in the folder's settings and in the compress-folder action, so the user always knows what will happen.
8. The existing *archive original* option continues to work and is presented within the same set of choices.

## Acceptance criteria

- With the default setting, no original file is moved or deleted.
- With delete selected, an original is removed only after its smaller copy is verified, and the user has confirmed the choice.
- If verification fails, the original remains in place and the failure is shown.
- A moved original's contents are byte-for-byte unchanged.

## Out of scope

- Sending originals to the Recycle Bin (unless the team decides this is the safer form of delete; see open questions).
- Changes to the compression quality settings.

## Open questions

- Should "delete" send the original to the Recycle Bin rather than remove it permanently?
- Should the archive location be a single shared folder or one per watched folder?
