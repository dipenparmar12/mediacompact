# Configuration reference

Source of truth: `src/config.rs` (every struct uses `deny_unknown_fields`, so a misspelled key is an
error, never ignored). Everyday options are in the Settings window; folder rules are edited in the
Settings window (*Folders* tab, *Folder settings...*) or, for experts, in the file (*Edit settings file...*). Check a file with `mediacompact config validate`.

**File:** `%LOCALAPPDATA%\MediaCompact\config.json`, or `data\config.json` beside the program when
`portable.txt` exists. Only `schema_version` 1 exists; any other value is refused. A UTF-8 BOM is
accepted. An invalid file is reported and never overwritten; saves are atomic.

Every key is optional. Omit a key to get its default. Defaults below are from `src/config.rs`.

## Top level

| Key | Default | Values / meaning |
|---|---|---|
| `schema_version` | `1` | must be `1` |
| `startup` | `false` | start with Windows (writes `HKCU\...\Run\MediaCompact`) |
| `effort` | `"balanced"` | `eco` (Fast) \| `balanced` (Balanced, default) \| `adaptive` (Smart) \| `maximum` (Maximum). Fast tries one format; Balanced and Maximum compare PNG and WebP, but very large files use one format. Smart samples the image, picks one format and uses Balanced for screenshots or Fast for photos and noise-like images. Lossless modes stay lossless for every profile |
| `mode` | `"strict_lossless"` | `strict_lossless` \| `pixel_lossless` \| `reduced` (**lossy**, see `quality`) \| `ai_optimized` (**not lossless**) |
| `format` | `"smallest_compatible"` | `smallest_compatible` \| `png` \| `webp` \| `original` |
| `drop_originals` | `"ask"` | what happens to the originals of pictures you add by hand (dropped on the progress window, Compress Files) after the smaller copies are saved. Nothing is changed while compressing. `ask`: a question after the run (Yes moves originals to the Recycle Bin after checking each copy, No keeps both, Cancel decides later, and you can save the answer); `keep`; `recycle_bin`. Compress Folders and watched folders have their own `originals` choice. |
| `suffix` | `"_compressed"` | added to output names. AI mode always uses `_ai_optimized` |
| `template` | `"{name}{suffix}.{ext}"` | tokens `{name} {suffix} {ext} {format} {saved_percent}` |
| `notifications` | `false` | notifications; at most one every 15 seconds (`src/app/mod.rs`). A compressed clipboard picture shows a Windows toast with a preview of the result, both sizes and what was saved (`src/app/toast.rs`); other notices, and any toast that cannot be shown, use the tray balloon |
| `quality.reduction_percent` | `10` | reduced mode: 1-90. The result must stay above `14 + 0.3 x (100 - n)` dB PSNR, else the lossless result is used. Outputs use `_reduced`. Needs about 40 bytes of memory per pixel: raise `resources.memory_mb` for 4K |
| `ai.max_edge` | `1568` | AI mode: longer side is reduced to this many pixels, never enlarged |
| `hotkeys.copy_latest` | `"ctrl+alt+shift+c"` | needs at least one modifier and one key; `""` disables it |

CLI spellings are shorter: `--mode strict|pixel|reduced|ai`, `--reduction 1-90` (implies reduced), `--force` (also process files named "compressed"), `--format smallest|png|webp|original`.

## `clipboard`

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | watch the clipboard for images |
| `mode` | `"preserve"` | `preserve`: leave the clipboard alone, keep the copy in the cache. `replace`: swap in the verified PNG, only if nothing else was copied meanwhile. `smart_copy`: leave it alone; the hotkey or menu puts the latest file on it |
| `paste_as_file` | `false` | after a successful optimisation (or a skipped one), publish the picture on the clipboard as a file (Ctrl+V pastes a file). Needed for the file route in *Copy Latest* and the Settings checkbox *Paste copied pictures and screenshots as files* |
| `save_original` | `false` | keep the original of a copied picture in the cache for a while (Settings: *Keep the original of a copied picture for a while*) |
| `cache_mb` | `50` | clipboard cache size cap |
| `retention_hours` | `24` | clipboard cache age cap |
| `multiple_images` | `"ask"` | what to do when 2 or more picture files are copied together: `ask` (show a Yes/No prompt), `skip` (leave them unchanged), `compress` (compress them automatically). One picture is always compressed automatically |
| `multiple_images_ask_max` | `3` | with `multiple_images = "ask"`, ask only when at most this many pictures are copied (`2` to `20`). More pictures are left unchanged without a prompt, so moving many files in File Explorer does not interrupt you |

## `external` (optional online service)

Off by default. Used only when `enabled` and `consent` are true **and** the mode is `reduced`. The Settings window sets `consent` after showing the upload notice. Plain `http://` is accepted only for `localhost`, `127.0.0.1` and `::1` (used by the tests); everything else must be `https://`.

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | |
| `consent` | `false` | must be `true` when enabled |
| `preset` | `"tinypng"` | `tinypng` \| `custom` |
| `url` | `https://api.tinify.com/shrink` | `https`, or `http` only for `localhost`, `127.0.0.1`, `::1` |
| `auth` / `auth_header` | `basic` / `""` | `basic` (user `api`) \| `bearer` \| `header` (name in `auth_header`) \| `none` |
| `response` / `json_path` | `location` / `output.url` | `location` header \| `json_url` field \| `binary` body |
| `api_key_protected` | `""` | key encrypted with Windows DPAPI (set by Settings) |
| `api_key_env` | `MEDIACOMPACT_API_KEY` | environment variable that overrides the stored key |
| `max_upload_mb` | `5` | larger pictures are not uploaded |
| `monthly_limit` | `500` | uploads per calendar month, `0` = no limit |
| `skip_if_local_saves_percent` | `60` | no upload when the local result already saved this much |
| `timeout_seconds` | `60` | |

An online result is used only if it decodes, has the same size and stays above the quality floor.

## `resources`

| Key | Default | Meaning |
|---|---|---|
| `workers` | `2` | concurrent workers; lower it if the machine is short of resources |
| `queue_limit` | `32` | descriptors only (paths), not images |
| `memory_mb` | `128` | per-job budget; jobs estimated above it are deferred. The worker's Job Object limit is this + 48 MB |
| `min_free_ram_mb` | `512` | below this, jobs wait |
| `suspend_free_ram_mb` | `256` | below this, processing is suspended |
| `min_free_disk_mb` | `500` | below this on the destination drive, stop (2 x input is added as headroom) |
| `cpu_defer_percent` | `85` | new jobs wait while system CPU is above this |
| `worker_cpu_percent` | `100` | hard CPU cap per worker; `100` means no cap |
| `timeout_seconds` | `120` | base worker time limit. The effective limit is adjusted for file type (JPEG/WebP: 0.75x), file size (8 MB and up: 1.5x; 20 MB and up: 2x), effort (Fast: 0.75x; Maximum: 1.5x) and reduced-quality mode (1.5x), capped at 3600 s. A timed-out worker is killed after this plus 5 s |
| `cancel_grace_ms` | `3000` | time a stopped worker gets to finish cooperatively before it and its child processes are terminated |
| `temp_cleanup` | `true` | remove incomplete output and temporary files after a stop or timeout |
| `battery_saver` | `"eco"` | `eco` \| `pause`: what to do while Windows battery saver is on |
| `pause_on_battery` | `false` | |

## `eligibility` (global defaults; a folder rule can override four of them)

| Key | Default | Meaning |
|---|---|---|
| `min_input_kb` | `100` | smaller files are skipped |
| `max_input_mb` | `50` | larger files are skipped (clipboard pictures only, unless `limit_files` is on) |
| `max_megapixels` | `20` | checked from the header, before decoding (clipboard pictures only, unless `limit_files` is on) |
| `limit_files` | `false` | `true` holds files you add (Explorer, drag and drop, folders, watched folders) to the two limits above too. Off, every file is compressed whatever its size, and the worker gets the free RAM it needs (up to 8 GB). A folder rule's own `max_input_mb` always applies. |
| `min_savings_percent` | `5` | a copy must save at least this **and**... |
| `min_savings_kb` | `10` | ...at least this much, or it is discarded |

## `storage`

| Key | Default | Meaning |
|---|---|---|
| `permanent_output_budget_mb` | `250` | at the cap new copies pause; nothing is deleted |
| `history_limit` | `500` | history entries |
| `history_mb` | `2` | history file size cap |
| `logs_mb` | `2` | log size cap |

## `folders[]` (watch rules)

Set `path` (the default is empty). Omitted override keys inherit the global value.

| Key | Default | Meaning |
|---|---|---|
| `path` | none | folder to watch |
| `enabled` | `true` | |
| `recursive` | `false` | include subfolders |
| `include_extensions` | `png bmp jpg jpeg webp` | |
| `exclude_extensions` | `[]` | |
| `exclude_dirs` | `node_modules .git target build dist obj __pycache__` | |
| `min_input_kb`, `max_input_mb`, `min_savings_percent`, `min_savings_kb` | global | overrides |
| `effort`, `mode`, `format`, `reduction_percent` | global | overrides |
| `destination` | `{"type":"same"}` | see below |
| `template` | `""` (use global) | file name template |
| `retention_days` | off | delete this rule's generated outputs after N days, only if unmodified and hash-matching |
| `originals` | unset (keep) | What happens to a source after a verified smaller copy is saved: `keep` (default), `archive` (move to an `Original` subfolder beside it, same name, numbered if taken), or `recycle_bin` (move to the Recycle Bin). Only after the source and the copy are re-checked against the worker's hashes; any failure keeps the source. `recycle_bin` keeps the source on drives without a Recycle Bin (network, removable), and Windows asks before deleting anything for good (a file larger than the Recycle Bin). |
| `archive_original` | `false` | Older form of `originals: "archive"`, still read when `originals` is unset. Settings keeps it in step (`true` only for `archive`), so an older version keeps the originals of a `recycle_bin` rule. Watched jobs leave managed archives alone, including when a parent folder is watched recursively. |
| `archive_to` | unset (`Original` sub-folder) | Where `archive` moves originals: `{ "type": "subfolder", "name": "Before" }` (a sub-folder beside each original; 1 to 32 characters, not the same name as the copies' sub-folder) or `{ "type": "folder", "path": "D:\\Originals" }` (one folder you choose, absolute, keeping the folder structure below the watched folder; not the watched folder itself). Moving to another drive copies the file, checks the copy against the original's hash, then removes the original. Any folder that receives originals gets a `.mediacompact-originals` marker file, and nothing under it is compressed again. |

`destination` forms:

```json
{ "type": "same" }                                  // beside the original
{ "type": "dedicated", "path": "D:\\Optimized" }    // one central folder
{ "type": "subdir",    "name": "optimized" }        // child folder next to each original
{ "type": "mirrored",  "path": "D:\\Mirror" }       // mirrors the watched tree
```

A rule's output folder is never watched or re-processed. Name clashes become `name_compressed (1).png`.

## Minimal example

```json
{
  "effort": "balanced",
  "folders": [
    { "path": "D:\\Screenshots", "destination": { "type": "subdir", "name": "optimized" } }
  ]
}
```

## Retrying and "already processed"

A file you add by hand (drop, Add files, Compress Files) is compressed even when the same bytes were processed before from another folder (a copy). The same file in the same place is skipped as "already processed". **Retry** in the progress window runs the selected rows again, or every skipped, failed or stopped row when nothing is selected (also *Retry all* in the right-click menu). A retry is the user's choice for those files only: it ignores the "already processed" record, the size and picture-size limits (whatever `limit_files` says) and a busy or low-RAM computer, without changing any setting. Retry from the command line: `mediacompact compress --force`.
