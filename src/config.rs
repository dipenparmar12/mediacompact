//! Configuration: defaults from the PRD, validation, atomic save, per-folder overrides.
//!
//! A config that fails to parse or validate is reported as an error and never
//! replaced with defaults, so user rules are not silently reset.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Eco,
    Balanced,
    Maximum,
    /// Picks the effort and one lossless format from a lightweight content analysis.
    Adaptive,
}

impl Effort {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "eco" => Some(Self::Eco),
            "balanced" => Some(Self::Balanced),
            "maximum" => Some(Self::Maximum),
            "adaptive" | "smart" => Some(Self::Adaptive),
            _ => None,
        }
    }

    /// oxipng preset level (0-6). Eco stays cheap; Maximum is opt-in. Adaptive has no fixed
    /// level; it resolves to Eco or Balanced per image before encoding.
    pub fn oxipng_level(self) -> u8 {
        match self {
            Self::Eco => 1,
            Self::Balanced => 3,
            Self::Maximum => 5,
            Self::Adaptive => 3,
        }
    }

    /// libwebp lossless method (0 fast .. 6 slowest).
    pub fn webp_method(self) -> i32 {
        match self {
            Self::Eco => 2,
            Self::Balanced => 4,
            Self::Maximum => 6,
            Self::Adaptive => 4,
        }
    }

    /// Eco tries one candidate format; Balanced and Maximum may compare two, sequentially.
    /// Adaptive starts with both so it can choose the best one for the image content.
    pub fn max_candidates(self) -> usize {
        match self {
            Self::Eco => 1,
            _ => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Pixels, dimensions, bit depth, colour type and ancillary chunks preserved.
    StrictLossless,
    /// Pixels preserved; safe metadata removal and representation changes allowed.
    PixelLossless,
    /// Opt-in and NOT lossless: shrinks large images to `ai.max_edge` pixels. Outputs get the
    /// `_ai_optimized` suffix so they can never be mistaken for lossless copies.
    AiOptimized,
    /// Opt-in and NOT lossless: gives up a chosen amount of quality (`quality.reduction_percent`)
    /// for much smaller files, like online optimizers do. Every result is checked against a quality
    /// floor derived from that percentage. Outputs get the `_reduced` suffix.
    Reduced,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "strict" | "strict_lossless" => Some(Self::StrictLossless),
            "pixel" | "pixel_lossless" => Some(Self::PixelLossless),
            "ai" | "ai_optimized" => Some(Self::AiOptimized),
            "reduced" | "reduced_quality" => Some(Self::Reduced),
            _ => None,
        }
    }
}

/// Settings of the AI-optimized mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ai {
    /// The longer side is reduced to this many pixels (never enlarged).
    pub max_edge: u32,
}

impl Default for Ai {
    fn default() -> Self {
        Self { max_edge: 1568 }
    }
}

/// Suffix used for AI-optimized outputs regardless of the configured lossless suffix.
pub const AI_SUFFIX: &str = "_ai_optimized";

/// Suffix used for reduced-quality outputs regardless of the configured lossless suffix.
pub const REDUCED_SUFFIX: &str = "_reduced";

/// Settings of the reduced-quality mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Quality {
    /// How much quality the user is willing to give up, 1-90. 10 is "visually identical" for most
    /// pictures; 50 is clearly smaller and visibly softer.
    pub reduction_percent: u32,
}

impl Default for Quality {
    fn default() -> Self {
        Self {
            reduction_percent: 10,
        }
    }
}

/// The quality floor, as peak signal-to-noise ratio in dB, that a reduced-quality result must
/// still reach. 10% -> 41 dB (very hard to see), 25% -> 36.5 dB, 50% -> 29 dB, 90% -> 17 dB.
pub fn target_psnr(reduction_percent: u32) -> f64 {
    14.0 + 0.3 * f64::from(100 - reduction_percent.min(100))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Tinypng,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthStyle {
    /// HTTP Basic with user `api` and the key as password (TinyPNG).
    Basic,
    /// `Authorization: Bearer <key>`.
    Bearer,
    /// The key in a header named by `auth_header`.
    Header,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseStyle {
    /// The result URL is in the `Location` response header (TinyPNG).
    Location,
    /// The response is JSON and `json_path` names the field holding the result URL.
    JsonUrl,
    /// The response body is the optimized image.
    Binary,
}

/// An optional online optimizer. Off by default; images leave the computer only when this is
/// enabled *and* consent was given *and* the mode is "reduced".
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct External {
    pub enabled: bool,
    /// Set by the Settings window after the user accepted the upload notice.
    pub consent: bool,
    pub preset: Preset,
    pub url: String,
    pub auth: AuthStyle,
    pub auth_header: String,
    /// The API key, protected with Windows DPAPI (readable only by this Windows account).
    pub api_key_protected: String,
    /// Name of an environment variable that overrides the stored key.
    pub api_key_env: String,
    pub response: ResponseStyle,
    pub json_path: String,
    pub max_upload_mb: u32,
    /// Stop using the service after this many uploads in a calendar month (0 = no limit).
    pub monthly_limit: u32,
    /// Do not spend a service call when the local result already saved at least this much.
    pub skip_if_local_saves_percent: u32,
    pub timeout_seconds: u32,
}

/// A parsed service address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceUrl {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, always starting with `/`.
    pub path: String,
}

/// Accepts `https://host[:port]/path`; plain `http://` only for this computer (testing).
pub fn parse_service_url(url: &str) -> Result<ServiceUrl, String> {
    let (https, rest) = match url.strip_prefix("https://") {
        Some(r) => (true, r),
        None => (
            false,
            url.strip_prefix("http://")
                .ok_or("the address must start with https://")?,
        ),
    };
    if rest
        .chars()
        .any(|c| c.is_control() || c == ' ' || c == '\\')
    {
        return Err("the address contains invalid characters".into());
    }
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], rest[i..].to_string()),
        Some(i) => (&rest[..i], format!("/{}", &rest[i..])),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err("the address needs a host name and no user name".into());
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, tail) = v6.split_once(']').ok_or("bad IPv6 address")?;
        (h.to_string(), tail.strip_prefix(':').map(str::parse::<u16>))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.parse::<u16>())),
            None => (authority.to_string(), None),
        }
    };
    let port = match port {
        Some(Ok(p)) if p > 0 => p,
        Some(_) => return Err("bad port number".into()),
        None => {
            if https {
                443
            } else {
                80
            }
        }
    };
    let loopback = matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1");
    if !https && !loopback {
        return Err("unencrypted http:// is only allowed for localhost; use https://".into());
    }
    if host.is_empty() {
        return Err("the address needs a host name".into());
    }
    Ok(ServiceUrl {
        https,
        host,
        port,
        path,
    })
}

impl External {
    pub fn validate(&self) -> Result<(), String> {
        in_range("external.max_upload_mb", self.max_upload_mb, 1, 100)?;
        in_range("external.monthly_limit", self.monthly_limit, 0, 1_000_000)?;
        in_range(
            "external.skip_if_local_saves_percent",
            self.skip_if_local_saves_percent,
            0,
            100,
        )?;
        in_range("external.timeout_seconds", self.timeout_seconds, 5, 300)?;
        if !self.enabled {
            return Ok(());
        }
        if !self.consent {
            return Err(
                "the online service cannot be enabled before the upload notice is accepted".into(),
            );
        }
        parse_service_url(&self.url).map_err(|e| format!("external.url: {e}"))?;
        if self.auth == AuthStyle::Header
            && (self.auth_header.is_empty()
                || !self
                    .auth_header
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-'))
        {
            return Err("external.auth_header must be a header name such as X-Api-Key".into());
        }
        if self.response == ResponseStyle::JsonUrl && self.json_path.trim().is_empty() {
            return Err(
                "external.json_path must name the field that holds the result address".into(),
            );
        }
        Ok(())
    }
}

impl Default for External {
    fn default() -> Self {
        Self {
            enabled: false,
            consent: false,
            preset: Preset::Tinypng,
            url: "https://api.tinify.com/shrink".into(),
            auth: AuthStyle::Basic,
            auth_header: String::new(),
            api_key_protected: String::new(),
            api_key_env: "MEDIACOMPACT_API_KEY".into(),
            response: ResponseStyle::Location,
            json_path: "output.url".into(),
            max_upload_mb: 5,
            monthly_limit: 500,
            skip_if_local_saves_percent: 60,
            timeout_seconds: 60,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    SmallestCompatible,
    Png,
    Webp,
    /// Keep the source format where a lossless same-format optimizer exists (BMP becomes PNG).
    Original,
}

impl Format {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "smallest" | "smallest_compatible" => Some(Self::SmallestCompatible),
            "png" => Some(Self::Png),
            "webp" => Some(Self::Webp),
            "original" => Some(Self::Original),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardMode {
    /// Leave the clipboard unchanged; keep a compressed copy in the cache.
    Preserve,
    /// Replace the clipboard image with the verified compressed PNG.
    Replace,
    /// Leave the clipboard alone; the copy-latest hotkey/menu puts the compressed file on it.
    SmartCopy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardMultiple {
    /// Ask before compressing 2 or more copied picture files (up to `multiple_images_ask_max`).
    Ask,
    /// Leave 2 or more copied picture files unchanged.
    Skip,
    /// Compress every copied picture file without asking.
    Compress,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Clipboard {
    pub enabled: bool,
    pub mode: ClipboardMode,
    /// Publish the optimized clipboard image or its original snapshot as a pasteable file.
    pub paste_as_file: bool,
    pub save_original: bool,
    pub cache_mb: u32,
    pub retention_hours: u32,
    /// What to do when 2 or more picture files are copied together (for example, moving files
    /// in File Explorer). One picture is still compressed automatically.
    pub multiple_images: ClipboardMultiple,
    /// Ask only when at most this many pictures are copied; larger sets are left unchanged.
    pub multiple_images_ask_max: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatterySaverAction {
    /// Process in Eco mode while Windows battery saver is on.
    Eco,
    Pause,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Resources {
    pub workers: u32,
    pub queue_limit: u32,
    pub memory_mb: u32,
    pub min_free_ram_mb: u32,
    pub min_free_disk_mb: u32,
    pub timeout_seconds: u32,
    /// How long a worker may keep working after a stop request before it is terminated.
    pub cancel_grace_ms: u32,
    /// Remove incomplete output files left by a stopped or timed-out worker.
    pub temp_cleanup: bool,
    /// Below this much free RAM processing is suspended (below `min_free_ram_mb` it is deferred).
    pub suspend_free_ram_mb: u32,
    /// New jobs wait while system CPU is above this percentage.
    pub cpu_defer_percent: u32,
    /// Hard CPU cap for each worker process (100 = no cap).
    pub worker_cpu_percent: u32,
    pub battery_saver: BatterySaverAction,
    pub pause_on_battery: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Eligibility {
    pub min_input_kb: u32,
    pub min_savings_percent: u32,
    pub min_savings_kb: u32,
    pub max_input_mb: u32,
    pub max_megapixels: u32,
    /// Hold files to the two limits above as well. Off (the default): they apply to pictures
    /// copied to the clipboard only, and every file you add (Explorer, drag and drop, folders,
    /// watched folders) is compressed whatever its size.
    pub limit_files: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub permanent_output_budget_mb: u32,
    pub history_limit: u32,
    pub history_mb: u32,
    pub logs_mb: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    /// Puts the latest optimized image on the clipboard. Empty disables the hotkey.
    pub copy_latest: String,
}

/// Where a folder rule writes its outputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Destination {
    /// Beside the original.
    Same,
    /// One central directory for everything.
    Dedicated { path: String },
    /// A child directory next to each original.
    Subdir { name: String },
    /// A directory that mirrors the watched tree.
    Mirrored { path: String },
}

fn yes() -> bool {
    true
}

fn default_include() -> Vec<String> {
    ["png", "bmp", "jpg", "jpeg", "webp"]
        .map(String::from)
        .into()
}

fn default_exclude_dirs() -> Vec<String> {
    [
        "node_modules",
        ".git",
        "target",
        "build",
        "dist",
        "obj",
        "__pycache__",
    ]
    .map(String::from)
    .into()
}

pub const ORIGINAL_DIR: &str = "Original";

/// What happens to the originals of pictures you add yourself (dropped on the progress window
/// or picked with Compress Files) once the smaller copies are saved. Nothing is ever changed
/// while compressing: this is decided after the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropOriginals {
    /// Ask after each run (the default).
    #[default]
    Ask,
    /// Keep the originals and the smaller copies, without asking.
    Keep,
    /// Move the originals to the Recycle Bin after checking each copy, without asking.
    RecycleBin,
}

/// What happens to a picture once a verified smaller copy of it is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Originals {
    /// Left exactly where it is (the default).
    #[default]
    Keep,
    /// Moved into an `Original` subfolder beside it (same name, numbered if taken).
    Archive,
    /// Moved to the Windows Recycle Bin, where it can be restored. Only on drives that have one.
    RecycleBin,
}

/// Where `Originals::Archive` moves an original.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArchiveTo {
    /// A sub-folder with this name beside each original (default: `Original`).
    Subfolder { name: String },
    /// One folder anywhere, on any drive. Sub-folders of the watched or compressed folder are
    /// recreated inside it, so originals with the same name never collide.
    Folder { path: String },
}

impl Default for ArchiveTo {
    fn default() -> Self {
        ArchiveTo::Subfolder {
            name: ORIGINAL_DIR.into(),
        }
    }
}

impl Originals {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "keep" => Some(Self::Keep),
            "archive" => Some(Self::Archive),
            "recycle_bin" => Some(Self::RecycleBin),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FolderRule {
    pub path: String,
    pub enabled: bool,
    pub recursive: bool,
    pub include_extensions: Vec<String>,
    pub exclude_extensions: Vec<String>,
    pub exclude_dirs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_input_kb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_mb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_savings_percent: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_savings_kb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduction_percent: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<Format>,
    pub destination: Destination,
    /// Older form of `originals: "archive"`, still read; `originals` wins when both are set.
    pub archive_original: bool,
    /// What happens to a source after its verified copy is saved. Unset: see `archive_original`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub originals: Option<Originals>,
    /// Where archived originals go. Unset: an `Original` sub-folder beside each one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_to: Option<ArchiveTo>,
    /// File name template, e.g. `{name}_compressed.{ext}`. Empty uses the global one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub template: String,
    /// Delete generated outputs of this rule after this many days. Off unless set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_days: Option<u32>,
}

impl Default for FolderRule {
    fn default() -> Self {
        Self {
            path: String::new(),
            enabled: yes(),
            recursive: false,
            include_extensions: default_include(),
            exclude_extensions: Vec::new(),
            exclude_dirs: default_exclude_dirs(),
            min_input_kb: None,
            max_input_mb: None,
            min_savings_percent: None,
            min_savings_kb: None,
            effort: None,
            reduction_percent: None,
            mode: None,
            format: None,
            destination: Destination::Same,
            archive_original: false,
            originals: None,
            archive_to: None,
            template: String::new(),
            retention_days: None,
        }
    }
}

impl FolderRule {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }

    /// What happens to this folder's originals (the older `archive_original` flag included).
    pub fn originals(&self) -> Originals {
        self.originals.unwrap_or(if self.archive_original {
            Originals::Archive
        } else {
            Originals::Keep
        })
    }

    /// Where archived originals go.
    pub fn archive_target(&self) -> ArchiveTo {
        self.archive_to.clone().unwrap_or_default()
    }

    /// The name of the archive sub-folder this rule skips, if it archives into sub-folders.
    fn archive_subfolder(&self) -> Option<String> {
        match (self.originals(), self.archive_target()) {
            (Originals::Archive, ArchiveTo::Subfolder { name }) => Some(name),
            _ => None,
        }
    }

    /// Sets the choice, keeping the older flag in step so an older version still keeps or
    /// archives (it would ignore "recycle_bin" and keep the originals, the safe reading).
    pub fn set_originals(&mut self, o: Originals) {
        self.originals = Some(o);
        self.archive_original = o == Originals::Archive;
    }

    pub fn extension_allowed(&self, path: &Path) -> bool {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let ext = ext.to_ascii_lowercase();
        let has = |list: &[String]| {
            list.iter()
                .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))
        };
        has(&self.include_extensions) && !has(&self.exclude_extensions)
    }

    /// True if any directory between the rule root and the file is excluded.
    pub fn in_excluded_dir(&self, file: &Path) -> bool {
        let root = Path::new(&self.path);
        let Ok(rel) = file.strip_prefix(root) else {
            return false;
        };
        rel.parent().is_some_and(|dirs| {
            dirs.components().any(|c| {
                let name = c.as_os_str().to_string_lossy();
                self.archive_subfolder()
                    .is_some_and(|archive| name.eq_ignore_ascii_case(&archive))
                    || self
                        .exclude_dirs
                        .iter()
                        .any(|d| d.eq_ignore_ascii_case(&name))
            })
        })
    }

    /// The global config with this rule's overrides applied.
    pub fn apply(&self, base: &Config) -> Config {
        let mut c = base.clone().for_files();
        let e = &mut c.eligibility;
        e.min_input_kb = self.min_input_kb.unwrap_or(e.min_input_kb);
        e.max_input_mb = self.max_input_mb.unwrap_or(e.max_input_mb);
        e.min_savings_percent = self.min_savings_percent.unwrap_or(e.min_savings_percent);
        e.min_savings_kb = self.min_savings_kb.unwrap_or(e.min_savings_kb);
        c.effort = self.effort.unwrap_or(c.effort);
        if let Some(r) = self.reduction_percent {
            c.quality.reduction_percent = r;
        }
        c.mode = self.mode.unwrap_or(c.mode);
        c.format = self.format.unwrap_or(c.format);
        if !self.template.is_empty() {
            c.template = self.template.clone();
        }
        c
    }
}

/// Windows Explorer context menu integration. Everything is per-user (HKCU) and removed when
/// turned off or uninstalled.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextMenu {
    /// Show any MediaCompact entries in the Windows right-click menu.
    pub enabled: bool,
    /// "Compress with MediaCompact": quick compression with the profile below.
    pub compress: bool,
    /// "Compress with Options...": asks for mode, quality, format and destination.
    pub compress_options: bool,
    /// "Compress Folder": processes all pictures in the selected folder.
    pub compress_folder: bool,
    /// Show the entries for picture files.
    pub files: bool,
    /// Show the entries for folders.
    pub folders: bool,
    /// Group the entries in one MediaCompact submenu instead of separate entries.
    pub as_submenu: bool,
    /// File extensions that show the file entries (png, bmp, jpg, jpeg, webp).
    pub file_types: Vec<String>,
    /// Compress Folder also processes sub-folders.
    pub recursive_folders: bool,
    /// Default profile used by the quick "Compress with MediaCompact" action.
    pub profile_mode: Mode,
    pub profile_reduction_percent: u32,
    pub profile_format: Format,
    pub profile_effort: Effort,
    /// Empty: write the smaller copies beside each original.
    pub profile_output: String,
}

impl Default for ContextMenu {
    fn default() -> Self {
        Self {
            enabled: false,
            compress: true,
            compress_options: true,
            compress_folder: true,
            files: true,
            folders: true,
            as_submenu: true,
            file_types: ["png", "bmp", "jpg", "jpeg", "webp"]
                .map(String::from)
                .into(),
            recursive_folders: false,
            profile_mode: Mode::StrictLossless,
            profile_reduction_percent: 10,
            profile_format: Format::SmallestCompatible,
            profile_effort: Effort::Balanced,
            profile_output: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    pub startup: bool,
    /// Start compressing files dropped on the progress window right away. When off, dropped
    /// files wait in the list until the user presses Start.
    pub start_on_drop: bool,
    /// What to do with the originals of pictures added by hand, after they are compressed.
    pub drop_originals: DropOriginals,
    pub effort: Effort,
    pub mode: Mode,
    pub format: Format,
    pub suffix: String,
    /// Output file name template. Tokens: `{name}`, `{suffix}`, `{ext}`, `{format}`, `{saved_percent}`.
    pub template: String,
    pub clipboard: Clipboard,
    pub ai: Ai,
    pub quality: Quality,
    pub external: External,
    pub folders: Vec<FolderRule>,
    pub resources: Resources,
    pub eligibility: Eligibility,
    pub storage: Storage,
    pub hotkeys: Hotkeys,
    pub notifications: bool,
    pub context_menu: ContextMenu,
}

impl Default for Clipboard {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: ClipboardMode::Preserve,
            paste_as_file: false,
            save_original: false,
            cache_mb: 50,
            retention_hours: 24,
            multiple_images: ClipboardMultiple::Ask,
            multiple_images_ask_max: 3,
        }
    }
}

impl Default for Resources {
    fn default() -> Self {
        Self {
            workers: 2,
            queue_limit: 32,
            memory_mb: 128,
            min_free_ram_mb: 512,
            min_free_disk_mb: 500,
            timeout_seconds: 120,
            cancel_grace_ms: 3000,
            temp_cleanup: true,
            suspend_free_ram_mb: 256,
            cpu_defer_percent: 85,
            worker_cpu_percent: 100,
            battery_saver: BatterySaverAction::Eco,
            pause_on_battery: false,
        }
    }
}

impl Default for Eligibility {
    fn default() -> Self {
        Self {
            min_input_kb: 100,
            min_savings_percent: 5,
            min_savings_kb: 10,
            max_input_mb: 50,
            max_megapixels: 20,
            limit_files: false,
        }
    }
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            permanent_output_budget_mb: 250,
            history_limit: 500,
            history_mb: 2,
            logs_mb: 2,
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            copy_latest: "ctrl+alt+shift+c".into(),
        }
    }
}

pub const DEFAULT_TEMPLATE: &str = "{name}{suffix}.{ext}";

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            startup: false,
            effort: Effort::Balanced,
            mode: Mode::StrictLossless,
            format: Format::SmallestCompatible,
            suffix: "_compressed".into(),
            template: DEFAULT_TEMPLATE.into(),
            clipboard: Clipboard::default(),
            ai: Ai::default(),
            quality: Quality::default(),
            external: External::default(),
            folders: Vec::new(),
            resources: Resources::default(),
            eligibility: Eligibility::default(),
            storage: Storage::default(),
            hotkeys: Hotkeys::default(),
            notifications: false,
            start_on_drop: true,
            drop_originals: DropOriginals::default(),
            context_menu: ContextMenu::default(),
        }
    }
}

fn in_range(name: &str, v: u32, lo: u32, hi: u32) -> Result<(), String> {
    if (lo..=hi).contains(&v) {
        Ok(())
    } else {
        Err(format!("{name} must be between {lo} and {hi} (got {v})"))
    }
}

const BAD_NAME_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// A suffix is appended to a file stem, so it must be a harmless filename fragment.
pub fn validate_suffix(s: &str) -> Result<(), String> {
    if s.is_empty() || s.len() > 32 {
        return Err("suffix must be 1-32 characters".into());
    }
    if s.contains("..")
        || s.chars()
            .any(|c| BAD_NAME_CHARS.contains(&c) || c.is_control())
    {
        return Err("suffix contains characters that are unsafe in file names".into());
    }
    if s.ends_with('.') || s.ends_with(' ') {
        return Err("suffix must not end with a dot or space".into());
    }
    Ok(())
}

/// A template must contain `{name}` (so outputs stay tied to their source) and only known tokens.
pub fn validate_template(t: &str) -> Result<(), String> {
    if t.len() > 128 || !t.contains("{name}") {
        return Err("template must contain {name} and be at most 128 characters".into());
    }
    if t.contains("..")
        || t.chars()
            .any(|c| (BAD_NAME_CHARS.contains(&c) && c != '{') || c.is_control())
    {
        return Err("template contains characters that are unsafe in file names".into());
    }
    let mut rest = t;
    while let Some(i) = rest.find('{') {
        let end = rest[i..].find('}').ok_or("unclosed { in template")? + i;
        let token = &rest[i + 1..end];
        if !["name", "suffix", "ext", "format", "saved_percent"].contains(&token) {
            return Err(format!("unknown template token {{{token}}}"));
        }
        rest = &rest[end + 1..];
    }
    Ok(())
}

/// Renders a template into a file name (without directory). Values are sanitized by the caller.
pub fn render_template(
    t: &str,
    name: &str,
    suffix: &str,
    ext: &str,
    format: &str,
    saved: u32,
) -> String {
    t.replace("{name}", name)
        .replace("{suffix}", suffix)
        .replace("{ext}", ext)
        .replace("{format}", format)
        .replace("{saved_percent}", &saved.to_string())
}

impl Config {
    /// Effective worker timeout: larger files, reductions and Maximum take longer; Fast is
    /// shorter. The result stays within 1 to 3600 seconds.
    pub fn effective_timeout_seconds(&self, path: &Path) -> u32 {
        let base = u64::from(self.resources.timeout_seconds.max(1));
        let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mb = bytes / (1024 * 1024);
        let mut t = base;
        if mb >= 20 {
            t = t.saturating_mul(2);
        } else if mb >= 8 {
            t = t.saturating_mul(3) / 2;
        }
        t = match self.effort {
            Effort::Eco => t.saturating_mul(3) / 4,
            Effort::Maximum => t.saturating_mul(3) / 2,
            Effort::Balanced | Effort::Adaptive => t,
        };
        // JPEG and WebP re-encodes are faster than PNG optimization.
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if matches!(ext.as_deref(), Some("jpg" | "jpeg" | "webp")) {
            t = t.saturating_mul(3) / 4;
        }
        if self.mode == Mode::Reduced {
            t = t.saturating_mul(3) / 2;
        }
        t.clamp(1, 3600) as u32
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "unsupported schema_version {} (this build understands {SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        validate_suffix(&self.suffix)?;
        validate_template(&self.template)?;
        let r = &self.resources;
        in_range("resources.workers", r.workers, 1, 16)?;
        in_range("resources.queue_limit", r.queue_limit, 1, 1024)?;
        in_range("resources.memory_mb", r.memory_mb, 16, 4096)?;
        in_range("resources.min_free_ram_mb", r.min_free_ram_mb, 0, 65_536)?;
        in_range(
            "resources.suspend_free_ram_mb",
            r.suspend_free_ram_mb,
            0,
            65_536,
        )?;
        in_range(
            "resources.min_free_disk_mb",
            r.min_free_disk_mb,
            0,
            10_000_000,
        )?;
        in_range("resources.timeout_seconds", r.timeout_seconds, 1, 3600)?;
        in_range("resources.cancel_grace_ms", r.cancel_grace_ms, 0, 30_000)?;
        in_range("resources.cpu_defer_percent", r.cpu_defer_percent, 10, 100)?;
        in_range("resources.worker_cpu_percent", r.worker_cpu_percent, 5, 100)?;
        let e = &self.eligibility;
        in_range("eligibility.min_input_kb", e.min_input_kb, 0, 1_000_000)?;
        in_range(
            "eligibility.min_savings_percent",
            e.min_savings_percent,
            0,
            100,
        )?;
        in_range("eligibility.min_savings_kb", e.min_savings_kb, 0, 1_000_000)?;
        in_range("eligibility.max_input_mb", e.max_input_mb, 1, 1024)?;
        in_range("eligibility.max_megapixels", e.max_megapixels, 1, 1000)?;
        in_range("ai.max_edge", self.ai.max_edge, 64, 16_384)?;
        in_range(
            "quality.reduction_percent",
            self.quality.reduction_percent,
            1,
            90,
        )?;
        in_range(
            "context_menu.profile_reduction_percent",
            self.context_menu.profile_reduction_percent,
            1,
            90,
        )?;
        for t in &self.context_menu.file_types {
            let ok = ["png", "bmp", "jpg", "jpeg", "webp"]
                .iter()
                .any(|s| t.eq_ignore_ascii_case(s));
            if !ok {
                return Err(format!(
                    "context_menu.file_types: unsupported picture type {t:?}"
                ));
            }
        }
        self.external.validate()?;
        in_range("clipboard.cache_mb", self.clipboard.cache_mb, 0, 10_000)?;
        in_range(
            "clipboard.retention_hours",
            self.clipboard.retention_hours,
            0,
            24 * 365,
        )?;
        in_range(
            "clipboard.multiple_images_ask_max",
            self.clipboard.multiple_images_ask_max,
            2,
            20,
        )?;
        let s = &self.storage;
        in_range(
            "storage.permanent_output_budget_mb",
            s.permanent_output_budget_mb,
            0,
            10_000_000,
        )?;
        in_range("storage.history_limit", s.history_limit, 0, 100_000)?;
        in_range("storage.history_mb", s.history_mb, 0, 1024)?;
        in_range("storage.logs_mb", s.logs_mb, 0, 1024)?;
        for (i, f) in self.folders.iter().enumerate() {
            let at = |m: &str| format!("folders[{i}]: {m}");
            if f.path.trim().is_empty() {
                return Err(at("path is empty"));
            }
            if let Some(r) = f.reduction_percent {
                in_range("reduction_percent", r, 1, 90).map_err(|e| at(&e))?;
            }
            if f.max_input_mb.is_some_and(|m| !(1..=1024).contains(&m)) {
                return Err(at("Skip pictures over: use 1 to 1024 MB"));
            }
            if f.min_savings_percent.is_some_and(|p| p > 90) {
                return Err(at("Keep copies smaller by: use 0 to 90%"));
            }
            if let (Some(min), Some(max)) = (f.min_input_kb, f.max_input_mb)
                && u64::from(min) >= u64::from(max) * 1024
            {
                return Err(at(
                    "The smallest size to compress must be below the largest",
                ));
            }
            if !f.template.is_empty() {
                validate_template(&f.template).map_err(|e| at(&e))?;
            }
            match &f.destination {
                Destination::Subdir { name }
                    if f.archive_subfolder()
                        .is_some_and(|a| name.eq_ignore_ascii_case(&a)) =>
                {
                    return Err(at("Copies and moved originals need different sub-folders"));
                }
                Destination::Subdir { name } => validate_suffix(name).map_err(|_| {
                    at("Use a sub-folder name for the copies of 1 to 32 characters, without \\ / : * ? \" < > |")
                })?,
                Destination::Dedicated { path } | Destination::Mirrored { path }
                    if path.trim().is_empty() =>
                {
                    return Err(at("Choose a folder for the copies"));
                }
                _ => {}
            }
            if f.include_extensions.is_empty() {
                return Err(at("include_extensions is empty"));
            }
            if f.originals() == Originals::Archive {
                match f.archive_target() {
                    ArchiveTo::Subfolder { name } => {
                        validate_suffix(&name).map_err(|_| {
                            at("Use a sub-folder name of 1 to 32 characters, without \\ / : * ? \" < > |")
                        })?
                    }
                    ArchiveTo::Folder { path } => {
                        let p = Path::new(path.trim());
                        if path.trim().is_empty() || !p.is_absolute() {
                            return Err(at("Choose a full folder path for the originals"));
                        }
                        let same = |a: &str, b: &str| {
                            a.trim_end_matches(['\\', '/'])
                                .eq_ignore_ascii_case(b.trim_end_matches(['\\', '/']))
                        };
                        if same(path.trim(), f.path.trim()) {
                            return Err(at("Originals cannot be moved into the folder itself"));
                        }
                    }
                }
            }
        }
        if !self.hotkeys.copy_latest.is_empty() {
            parse_hotkey(&self.hotkeys.copy_latest)?;
        }
        Ok(())
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        // Editors (and PowerShell 5) may add a UTF-8 byte-order mark.
        let text = text.trim_start_matches('\u{feff}');
        let cfg: Config = serde_json::from_str(text).map_err(|e| format!("invalid config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Loads `path`. A missing file yields defaults; an unreadable or invalid file is an error.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    /// Writes the config via a temporary file in the same directory, then renames over the target.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::storage::atomic_write(path, json.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Hash of every setting that changes what a compression produces; part of the dedup key.
    /// The config for a file the user (or a watched folder) added: the size and megapixel limits
    /// are lifted unless `eligibility.limit_files` is on. Clipboard pictures keep them.
    pub fn for_files(mut self) -> Config {
        if !self.eligibility.limit_files {
            self.eligibility.max_input_mb = NO_LIMIT_MB;
            self.eligibility.max_megapixels = NO_LIMIT_MP;
        }
        self
    }
    pub fn fingerprint(&self) -> String {
        let key = format!(
            "{:?}|{:?}|{:?}|{:?}|{}|{}|{}|{}|{}|{}",
            self.effort,
            self.mode,
            self.format,
            self.eligibility,
            self.suffix,
            self.template,
            self.ai.max_edge,
            self.quality.reduction_percent,
            self.external.enabled && self.external.consent,
            self.external.url
        );
        blake3::hash(key.as_bytes()).to_hex()[..16].to_string()
    }
}

/// Stand-ins for "no limit" (1 TB, 1 million megapixels).
const NO_LIMIT_MB: u32 = 1_000_000;
const NO_LIMIT_MP: u32 = 1_000_000;

/// Modifier bit values match Win32 `MOD_*`.
pub const MOD_ALT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_SHIFT: u32 = 4;

/// Parses `ctrl+alt+shift+c` into (modifiers, virtual key). Letters and digits only.
pub fn parse_hotkey(s: &str) -> Result<(u32, u32), String> {
    let mut mods = 0;
    let mut key = None;
    for part in s.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            p if p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() => {
                if key
                    .replace(u32::from(p.as_bytes()[0].to_ascii_uppercase()))
                    .is_some()
                {
                    return Err("hotkey has more than one key".into());
                }
            }
            other => return Err(format!("unsupported hotkey part '{other}'")),
        }
    }
    match (mods, key) {
        (0, _) => Err("hotkey needs at least one modifier (ctrl, alt, shift)".into()),
        (m, Some(k)) => Ok((m, k)),
        _ => Err("hotkey needs a key".into()),
    }
}

/// Where settings, index, logs and cache live: next to the exe in portable mode
/// (a `portable.txt` file beside it), otherwise `%LOCALAPPDATA%\MediaCompact`.
/// `MEDIACOMPACT_DATA_DIR` overrides both (used by tests).
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MEDIACOMPACT_DATA_DIR") {
        return PathBuf::from(d);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && dir.join("portable.txt").exists()
    {
        return dir.join("data");
    }
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("MediaCompact"))
        .unwrap_or_else(|| PathBuf::from("MediaCompact-data"))
}

pub fn default_config_path() -> PathBuf {
    data_dir().join("config.json")
}
