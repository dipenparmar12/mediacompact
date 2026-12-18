# Configuration reference

Source of truth: `src/config.rs` (every struct uses `deny_unknown_fields`, so a misspelled key is an
error, never ignored). Everyday options are in the Settings window; folder rules are edited in the
file (tray menu, *Settings, Edit rules file...*). Check a file with `mediacompact config validate`.

**File:** `%LOCALAPPDATA%\MediaCompact\config.json`, or `data\config.json` beside the program when
`portable.txt` exists. Only `schema_version` 1 exists; any other value is refused. A UTF-8 BOM is
accepted. An invalid file is reported and never overwritten; saves are atomic.

Every key is optional. Omit a key to get its default. Defaults below are from `src/config.rs`.

## Top level

| Key | Default | Values / meaning |
|---|---|---|
| `schema_version` | `1` | must be `1` |
| `startup` | `false` | start with Windows (writes `HKCU\...\Run\MediaCompact`) |
| `effort` | `"eco"` | `eco` \| `balanced` \| `maximum`. Eco tries one format; the others compare PNG and WebP |
| `mode` | `"strict_lossless"` | `strict_lossless` \| `pixel_lossless` \| `ai_optimized` (**not lossless**) |
| `format` | `"smallest_compatible"` | `smallest_compatible` \| `png` \| `webp` \| `original` |
| `suffix` | `"_compressed"` | added to output names. AI mode always uses `_ai_optimized` |
| `template` | `"{name}{suffix}.{ext}"` | tokens `{name} {suffix} {ext} {format} {saved_percent}` |
| `notifications` | `false` | |
| `ai.max_edge` | `1568` | AI mode: longer side is reduced to this many pixels, never enlarged |
| `hotkeys.copy_latest` | `"ctrl+alt+shift+c"` | needs at least one modifier and one key; `""` disables it |

CLI spellings are shorter: `--mode strict|pixel|ai`, `--format smallest|png|webp|original`.

## `clipboard`

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | watch the clipboard for images |
| `mode` | `"preserve"` | `preserve`: leave the clipboard alone, keep the copy in the cache. `replace`: swap in the verified PNG, only if nothing else was copied meanwhile. `smart_copy`: leave it alone; the hotkey or menu puts the latest file on it |
| `save_original` | `false` | |
| `cache_mb` | `50` | clipboard cache size cap |
| `retention_hours` | `24` | clipboard cache age cap |

## `resources`

| Key | Default | Meaning |
|---|---|---|
| `workers` | `1` | |
| `queue_limit` | `32` | descriptors only (paths), not images |
| `memory_mb` | `128` | per-job budget; jobs estimated above it are deferred. The worker's Job Object limit is this + 48 MB |
| `min_free_ram_mb` | `512` | below this, jobs wait |
| `suspend_free_ram_mb` | `256` | below this, processing is suspended |
| `min_free_disk_mb` | `500` | below this on the destination drive, stop (2 x input is added as headroom) |
| `cpu_defer_percent` | `85` | new jobs wait while system CPU is above this |
| `worker_cpu_percent` | `100` | hard CPU cap per worker; `100` means no cap |
| `timeout_seconds` | `30` | worker is killed after this (plus 5 s grace) |
| `battery_saver` | `"eco"` | `eco` \| `pause`: what to do while Windows battery saver is on |
| `pause_on_battery` | `false` | |

## `eligibility` (global defaults; a folder rule can override four of them)

| Key | Default | Meaning |
|---|---|---|
| `min_input_kb` | `100` | smaller files are skipped |
| `max_input_mb` | `50` | larger files are skipped |
| `max_megapixels` | `20` | checked from the header, before decoding |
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
| `effort`, `mode`, `format` | global | overrides |
| `destination` | `{"type":"same"}` | see below |
| `template` | `""` (use global) | file name template |
| `retention_days` | off | delete this rule's generated outputs after N days, only if unmodified and hash-matching |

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
