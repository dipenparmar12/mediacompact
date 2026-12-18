# #3 Need to provide config if folder is given to compress images then options for what to do with originals, move,delete, keep it as it, etc for UX

## Summary

When MediaCompact compresses images in a watched or chosen folder, the user needs to decide what happens to the original file. Today the original is kept beside the compressed copy, and the only related option is moving screenshot originals into an archive subfolder. The user needs clear, folder-level choices for the original: keep it as it is, move it, or delete it.

## Why this matters

Keeping every original doubles disk use for large folders. Some users want the originals archived out of the way, and some want them removed once a verified smaller copy exists. Each choice has a risk of data loss, so the choice has to be explicit, understandable and reversible where possible.

## Current behaviour

- The original is kept and a smaller, verified copy is written next to it.
- For the Screenshots folder, an option moves originals into an ignored `Original` subfolder. It is off by default.
- There is no option to delete originals, and the archive option is not available for other folders in the same way.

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
8. The existing Screenshots archive option continues to work and is presented within the same set of choices.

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
