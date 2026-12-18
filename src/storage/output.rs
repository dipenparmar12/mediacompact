//! Output naming, destinations and atomic, never-overwriting publication.

use crate::compression::OutFormat;
use crate::config::{Destination, FolderRule, render_template};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MAX_COLLISION_ATTEMPTS: u32 = 1000;
const MAX_NAME_LEN: usize = 200;

/// True when `path` already looks like one of our outputs (`name_compressed.png`,
/// `name_compressed (2).png`), so it is never compressed again. The dedup index covers
/// outputs named by custom templates.
pub fn is_own_output(path: &Path, suffix: &str) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    if stem.ends_with(suffix) {
        return true;
    }
    // Numbered collision names: "<stem><suffix> (<n>)".
    stem.strip_suffix(')')
        .and_then(|s| s.rsplit_once(" ("))
        .is_some_and(|(base, n)| base.ends_with(suffix) && n.chars().all(|c| c.is_ascii_digit()))
}

/// Words that mark a file name as something this app wrote: the configured suffix, the AI and
/// reduced-quality suffixes, and the literal parts of every naming template ("compressed_{name}"
/// gives "compressed", "{name}.optimized.{ext}" gives "optimized").
pub fn generated_markers(cfg: &crate::config::Config) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut add = |s: &str| {
        for w in s.split(|c: char| !c.is_alphanumeric() && c != '_') {
            let w = w.trim_matches('_').to_lowercase();
            if w.len() >= 4 && !words.contains(&w) {
                words.push(w);
            }
        }
    };
    add(&cfg.suffix);
    add(crate::config::AI_SUFFIX);
    add(crate::config::REDUCED_SUFFIX);
    let templates = std::iter::once(cfg.template.as_str())
        .chain(cfg.folders.iter().map(|f| f.template.as_str()));
    for t in templates {
        let mut literal = String::new();
        let mut depth = 0;
        for c in t.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ if depth == 0 => literal.push(c),
                _ => {}
            }
        }
        add(&literal);
    }
    words
}

/// The marker word if the file name (without extension) says it was already compressed by this
/// app. A marker counts only as a whole word, so "decompressed_x" does not match "compressed".
pub fn find_marker(path: &Path, markers: &[String]) -> Option<String> {
    let stem = path.file_stem()?.to_str()?.to_lowercase();
    markers
        .iter()
        .find(|m| {
            stem.match_indices(m.as_str()).any(|(i, _)| {
                let before = stem[..i].chars().next_back();
                let after = stem[i + m.len()..].chars().next();
                before.is_none_or(|c| !c.is_alphanumeric())
                    && after.is_none_or(|c| !c.is_alphanumeric())
            })
        })
        .cloned()
}

/// True for symlinks, junctions and other reparse points, which are never followed.
pub fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    false
}

fn sanitize(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    cleaned.trim_end_matches(['.', ' ']).to_string()
}

fn is_reserved(stem: &str) -> bool {
    let up = stem.to_ascii_uppercase();
    let base = up.split('.').next().unwrap_or("");
    matches!(base, "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit())
}

/// Final file name for an output, from the template. Always a plain file name (no directories).
pub fn output_name(
    template: &str,
    stem: &str,
    suffix: &str,
    format: OutFormat,
    saved_percent: u32,
) -> String {
    let fmt_name = match format {
        OutFormat::Png => "png",
        OutFormat::Webp => "webp",
        OutFormat::Jpeg => "jpeg",
    };
    let mut name = sanitize(&render_template(
        template,
        &sanitize(stem),
        suffix,
        format.ext(),
        fmt_name,
        saved_percent,
    ));
    if name.len() > MAX_NAME_LEN {
        // Keep the extension; shorten the front.
        let ext = format!(".{}", format.ext());
        let keep = MAX_NAME_LEN - ext.len();
        name = format!("{}{ext}", name.chars().take(keep).collect::<String>());
    }
    if is_reserved(&name) {
        name.insert(0, '_');
    }
    name
}

/// The directory an output for `src` goes to, given the matching folder rule (if any),
/// an explicit CLI override, or beside the source.
pub fn destination_dir(src: &Path, rule: Option<&FolderRule>, cli_out: Option<&Path>) -> PathBuf {
    if let Some(dir) = cli_out {
        return dir.to_path_buf();
    }
    let beside = || src.parent().map(Path::to_path_buf).unwrap_or_default();
    let Some(rule) = rule else { return beside() };
    match &rule.destination {
        Destination::Same => beside(),
        Destination::Dedicated { path } => PathBuf::from(path),
        Destination::Subdir { name } => beside().join(sanitize(name)),
        Destination::Mirrored { path } => {
            let rel = src
                .parent()
                .and_then(|p| p.strip_prefix(&rule.path).ok())
                .unwrap_or(Path::new(""));
            PathBuf::from(path).join(rel)
        }
    }
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn numbered(name: &str, n: u32) -> String {
    if n == 0 {
        return name.to_string();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem} ({n}).{ext}"),
        None => format!("{name} ({n})"),
    }
}

/// Writes `bytes` next to the final location, then publishes without overwriting anything.
///
/// The final name is `name`, or `stem (n).ext` on collision. Publication uses a hard link,
/// which fails if the name exists; on file systems without hard links it falls back to an
/// exclusive create + write (not atomic, but still never overwrites).
pub fn publish(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let tmp = TempFile(dir.join(format!(".{name}.{}.mediacompact-tmp", std::process::id())));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp.0)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    for n in 0..MAX_COLLISION_ATTEMPTS {
        let target = dir.join(numbered(name, n));
        match fs::hard_link(&tmp.0, &target) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
            {
                Ok(mut f) => {
                    let written = f.write_all(bytes).and_then(|()| f.sync_all());
                    if let Err(e) = written {
                        drop(f);
                        let _ = fs::remove_file(&target);
                        return Err(e);
                    }
                    return Ok(target);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            },
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many name collisions",
    ))
}

/// Removes leftover temp files of a worker process that was killed (matched by its pid).
pub fn remove_orphan_temps(dir: &Path, pid: u32) {
    let tag = format!(".{pid}.mediacompact-tmp");
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if n.starts_with('.') && n.ends_with(&tag) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}
