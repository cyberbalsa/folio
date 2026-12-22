//! Paths shared by Folio applications. Do not write to the system image.
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const BATTERY_SYSFS: &str = "/sys/class/power_supply/bq27210-0";
const FRONTLIGHT_SYSFS: &str = "/sys/class/backlight/frontlight";
const MAX_BOOK_DEPTH: usize = 3;
const MAX_RECENT_BOOKS: usize = 12;

pub fn absolute(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}
pub fn root(key: &str, fallback: &str) -> PathBuf {
    absolute(key).unwrap_or_else(|| absolute("HOME").expect("absolute HOME").join(fallback))
}
pub fn runtime() -> Result<PathBuf> {
    Ok(absolute("XDG_RUNTIME_DIR")
        .context("XDG_RUNTIME_DIR must be absolute")?
        .join("folio"))
}
/// Set only by the KUAL boot supervisor. Development sessions have no
/// local reboot action, even when a desktop test runs as root.
/// `"0"` denotes an untimed session (`Duration::ZERO`).
pub fn session_limit() -> Option<std::time::Duration> {
    parse_session_limit(&std::env::var("FOLIO_SESSION_LIMIT").ok()?)
}

fn parse_session_limit(raw: &str) -> Option<std::time::Duration> {
    let seconds = raw.trim().parse::<u64>().ok()?;
    (seconds == 0 || (180..=86400).contains(&seconds))
        .then(|| std::time::Duration::from_secs(seconds))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryPercent(u8);

impl BatteryPercent {
    pub fn read() -> Option<Self> {
        let capacity = fs::read_to_string(Path::new(BATTERY_SYSFS).join("capacity")).ok()?;
        Self::parse(&capacity)
    }
    fn parse(raw: &str) -> Option<Self> {
        let value = raw.trim().parse::<u8>().ok()?;
        (value <= 100).then_some(Self(value))
    }
    pub fn value(self) -> u8 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryInfo {
    pub capacity: u8,
    pub charging: bool,
    pub full: bool,
    pub voltage_uv: Option<i64>,
    pub current_ua: Option<i64>,
}

impl BatteryInfo {
    pub fn read() -> Option<Self> {
        Self::read_from(Path::new(BATTERY_SYSFS))
    }

    fn read_from(dir: &Path) -> Option<Self> {
        let capacity = BatteryPercent::parse(&fs::read_to_string(dir.join("capacity")).ok()?)?.0;
        let status = fs::read_to_string(dir.join("status")).unwrap_or_default();
        let status = status.trim();
        let charging = status.eq_ignore_ascii_case("Charging");
        let full = status.eq_ignore_ascii_case("Full");
        let voltage_uv = fs::read_to_string(dir.join("voltage_now"))
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok());
        let current_ua = fs::read_to_string(dir.join("current_now"))
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok());
        Some(Self {
            capacity,
            charging,
            full,
            voltage_uv,
            current_ua,
        })
    }

    pub fn label(self) -> String {
        if self.charging {
            format!("{}%+", self.capacity)
        } else if self.full {
            "100%".into()
        } else {
            format!("{}%", self.capacity)
        }
    }
}

pub fn state() -> PathBuf {
    root("XDG_STATE_HOME", ".local/state").join("folio")
}
pub fn data() -> PathBuf {
    root("XDG_DATA_HOME", ".local/share")
}
pub fn config() -> PathBuf {
    root("XDG_CONFIG_HOME", ".config")
}

/// Global text-font preference shared by Folio Reader, Browser, and Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFont {
    Web,
    Hyper,
    Dyslexic,
    Serif,
    Mono,
}

impl TextFont {
    pub const ALL: [Self; 5] = [
        Self::Web,
        Self::Hyper,
        Self::Dyslexic,
        Self::Serif,
        Self::Mono,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Hyper => "hyper",
            Self::Dyslexic => "dyslexic",
            Self::Serif => "serif",
            Self::Mono => "mono",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Web => "Web Default",
            Self::Hyper => "Hyperlegible",
            Self::Dyslexic => "OpenDyslexic",
            Self::Serif => "Serif",
            Self::Mono => "Mono",
        }
    }

    pub fn from_str_lossy(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "web" => Some(Self::Web),
            "hyper" => Some(Self::Hyper),
            "dyslexic" => Some(Self::Dyslexic),
            "serif" => Some(Self::Serif),
            "mono" => Some(Self::Mono),
            _ => None,
        }
    }
}

pub fn text_font_path() -> Result<PathBuf> {
    let base = absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|h| h.join(".config")))
        .context("XDG_CONFIG_HOME or absolute HOME required")?;
    Ok(base.join("folio/text-font"))
}

fn read_text_font_from(path: &Path, default: TextFont) -> TextFont {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| TextFont::from_str_lossy(&s))
        .unwrap_or(default)
}

fn save_text_font_to(path: &Path, font: TextFont) -> Result<()> {
    write_state(path, font.as_str())
}

pub fn read_text_font(default: TextFont) -> TextFont {
    text_font_path()
        .ok()
        .map(|p| read_text_font_from(&p, default))
        .unwrap_or(default)
}

pub fn save_text_font(font: TextFont) -> Result<()> {
    let path = text_font_path()?;
    save_text_font_to(&path, font)
}
pub fn sleep_minutes() -> u32 {
    match fs::read_to_string(config().join("folio/sleep-minutes"))
        .unwrap_or_default()
        .trim()
    {
        "0" => 0,
        "1" => 1,
        "15" => 15,
        "30" => 30,
        _ => 5,
    }
}
pub fn data_dirs() -> Vec<PathBuf> {
    let dirs = env::var_os("XDG_DATA_DIRS")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::iter::once(data())
        .chain(env::split_paths(&dirs).filter(|p| p.is_absolute()))
        .collect()
}
pub fn write_state(file: &Path, text: &str) -> Result<()> {
    let parent = file.parent().context("no state directory")?;
    ensure!(parent.is_absolute(), "expected absolute path");
    fs::create_dir_all(parent)?;
    let tmp = file.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(tmp, file)?;
    Ok(())
}

pub fn shared_books_dirs() -> Vec<PathBuf> {
    let candidates = [
        PathBuf::from("/mnt/kindle-books"),
        PathBuf::from("/mnt/kindle-docs"),
    ]
    .into_iter()
    .chain(data_dirs().into_iter().map(|d| d.join("folio/books")));
    existing_unique_dirs(candidates)
}

pub fn dicts_dirs() -> Vec<PathBuf> {
    let candidates = [PathBuf::from("/mnt/kindle-books/dicts")]
        .into_iter()
        .chain(data_dirs().into_iter().map(|d| d.join("folio/dicts")));
    existing_unique_dirs(candidates)
}

fn existing_unique_dirs(candidates: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for dir in candidates {
        if !dir.is_dir() {
            continue;
        }
        let key = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if seen.insert(key) {
            out.push(dir);
        }
    }
    out
}

fn is_book_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        e.eq_ignore_ascii_case("txt")
            || e.eq_ignore_ascii_case("epub")
            || e.eq_ignore_ascii_case("cbz")
            || e.eq_ignore_ascii_case("pdf")
    })
}

fn walk_books(
    dir: &Path,
    depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    seen_files: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited_dirs.insert(canonical) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_file() {
            if is_book_file(&path) {
                let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if seen_files.insert(key) {
                    out.push(path);
                }
            }
        } else if meta.is_dir() && depth < MAX_BOOK_DEPTH {
            walk_books(&path, depth + 1, visited_dirs, seen_files, out);
        }
    }
}

fn books_in(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut visited_dirs = HashSet::new();
    let mut seen_files = HashSet::new();
    let mut out = Vec::new();
    for root in roots {
        walk_books(root, 0, &mut visited_dirs, &mut seen_files, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

pub fn books() -> Vec<PathBuf> {
    books_in(&shared_books_dirs())
}

pub fn notes_dir() -> PathBuf {
    let shared = PathBuf::from("/mnt/kindle-notes");
    if shared.is_dir() {
        shared
    } else {
        data().join("folio/notes")
    }
}

pub fn downloads_dir() -> PathBuf {
    let shared = PathBuf::from("/mnt/kindle-downloads");
    if shared.is_dir() {
        shared
    } else {
        data().join("folio/downloads")
    }
}

pub fn title(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .replace('_', " ")
}
pub fn progress(path: &Path) -> PathBuf {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    state().join(format!("book-{:016x}", h.finish()))
}
pub fn last_book() -> Option<PathBuf> {
    last_book_in(&state(), books)
}

fn last_book_in(state_dir: &Path, fallback: impl FnOnce() -> Vec<PathBuf>) -> Option<PathBuf> {
    fs::read_to_string(state_dir.join("recent"))
        .ok()
        .map(|s| PathBuf::from(s.trim_end_matches(['\r', '\n'])))
        .filter(|p| p.is_file())
        .or_else(|| fallback().into_iter().next())
}

pub fn recent_books(limit: usize) -> Vec<PathBuf> {
    recent_books_in(&state(), limit, last_book)
}

fn recent_books_in(
    state_dir: &Path,
    limit: usize,
    fallback: impl FnOnce() -> Option<PathBuf>,
) -> Vec<PathBuf> {
    if limit == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Ok(text) = fs::read_to_string(state_dir.join("recent_list")) {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let path = PathBuf::from(trimmed);
            if path.is_file() && seen.insert(path.clone()) {
                out.push(path);
                if out.len() == limit {
                    return out;
                }
            }
        }
    }
    if out.is_empty()
        && let Some(book) = fallback()
    {
        out.push(book);
    }
    out
}

pub fn record_recent_book(path: &Path) -> Result<()> {
    record_recent_book_in(&state(), path)
}

fn record_recent_book_in(state_dir: &Path, path: &Path) -> Result<()> {
    let entry = path.to_string_lossy();
    ensure!(
        !entry.is_empty() && !entry.contains(['\n', '\r']),
        "invalid book path"
    );
    write_state(&state_dir.join("recent"), &entry)?;
    let mut list = vec![entry.into_owned()];
    if let Ok(existing) = fs::read_to_string(state_dir.join("recent_list")) {
        for line in existing.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || list.iter().any(|item| item == trimmed) {
                continue;
            }
            list.push(trimmed.to_owned());
            if list.len() >= MAX_RECENT_BOOKS {
                break;
            }
        }
    }
    write_state(&state_dir.join("recent_list"), &list.join("\n"))
}

fn frontlight_percent_from(dir: &Path) -> Option<u8> {
    let max = fs::read_to_string(dir.join("max_brightness"))
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    let value = fs::read_to_string(dir.join("brightness"))
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    if max == 0 || value > max {
        return None;
    }
    Some(((value * 100 + max / 2) / max).min(100) as u8)
}

fn scale_frontlight(percent: u8, max: u32) -> u32 {
    ((u32::from(percent.min(100)) * max + 50) / 100).min(max)
}

pub fn frontlight_percent() -> Option<u8> {
    frontlight_percent_from(Path::new(FRONTLIGHT_SYSFS))
}

pub fn set_frontlight_percent(percent: u8) -> Result<()> {
    let base = Path::new(FRONTLIGHT_SYSFS);
    let max = fs::read_to_string(base.join("max_brightness"))
        .context("frontlight unavailable")?
        .trim()
        .parse::<u32>()
        .context("invalid max_brightness")?;
    ensure!(max > 0, "invalid max_brightness");
    let level = scale_frontlight(percent, max);
    if fs::write(base.join("brightness"), format!("{level}\n")).is_ok() {
        return Ok(());
    }
    let status = Command::new("pw1-frontlight")
        .args(["set", &level.to_string()])
        .status()
        .context("failed to run pw1-frontlight")?;
    ensure!(status.success(), "pw1-frontlight failed");
    Ok(())
}

/// Session component overrides contain one absolute executable path.
#[derive(Clone, Copy, Debug)]
pub enum Component {
    Compositor,
    Home,
    Status,
    Navigation,
    Keyboard,
    Saver,
    Settings,
    Terminal,
    Browser,
}
impl Component {
    pub fn binary(self) -> &'static str {
        match self {
            Self::Compositor => "folio-compositor",
            Self::Home => "folio-home",
            Self::Status => "folio-status",
            Self::Navigation => "folio-navigation",
            Self::Keyboard => "folio-keyboard",
            Self::Saver | Self::Settings => "folio-settings",
            Self::Terminal => "foot",
            Self::Browser => "folio-browser",
        }
    }

    pub fn app_id(self) -> &'static str {
        match self {
            Self::Compositor => "org.folio.compositor",
            Self::Home => "org.folio.home",
            Self::Status => "org.folio.status",
            Self::Navigation => "org.folio.navigation",
            Self::Keyboard => "org.folio.keyboard",
            Self::Saver => "org.folio.saver",
            Self::Settings => "org.folio.settings",
            Self::Terminal => "org.folio.terminal",
            Self::Browser => "org.folio.browser",
        }
    }

    pub fn command(self) -> std::process::Command {
        let name = match self {
            Self::Compositor => "compositor",
            Self::Home => "home",
            Self::Status => "status",
            Self::Navigation => "navigation",
            Self::Keyboard => "keyboard",
            Self::Saver => "saver",
            Self::Settings => "settings",
            Self::Terminal => "terminal",
            Self::Browser => "browser",
        };
        let path = config().join("folio/components").join(name);
        if let Ok(text) = fs::read_to_string(path)
            && Path::new(text.trim()).is_absolute()
        {
            return std::process::Command::new(text.trim());
        }
        let mut cmd = std::process::Command::new(self.binary());
        if matches!(self, Self::Saver) {
            cmd.arg("--saver");
        }
        cmd
    }
}
pub fn terminal() -> std::process::Command {
    Component::Terminal.command()
}

fn udc_state_is_plugged(state: &str) -> bool {
    matches!(
        state.trim(),
        "attached" | "powered" | "default" | "addressed" | "configured"
    )
}

/// Returns true when the USB peripheral controller is attached to a host
/// or the battery gauge reports active USB charging.
pub fn usb_plugged_in() -> bool {
    if let Ok(entries) = fs::read_dir("/sys/class/udc") {
        for entry in entries.flatten() {
            if fs::read_to_string(entry.path().join("state"))
                .is_ok_and(|s| udc_state_is_plugged(&s))
            {
                return true;
            }
        }
    }
    BatteryInfo::read().is_some_and(|b| b.charging)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "folio-core-test-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn battery_values_are_bounded() {
        assert_eq!(BatteryPercent::parse("93\n"), Some(BatteryPercent(93)));
        for invalid in ["", "-1", "101", "N/A"] {
            assert_eq!(BatteryPercent::parse(invalid), None);
        }
        assert!(udc_state_is_plugged("configured\n"));
        assert!(udc_state_is_plugged("attached"));
        assert!(!udc_state_is_plugged("not attached\n"));
        assert!(!udc_state_is_plugged("suspended"));
    }

    #[test]
    fn battery_info_reads_and_formats_labels() {
        let dir = temp_dir("battery");
        fs::write(dir.join("capacity"), "85\n").unwrap();
        fs::write(dir.join("status"), "Charging\n").unwrap();
        fs::write(dir.join("voltage_now"), "4120000\n").unwrap();
        fs::write(dir.join("current_now"), "450000\n").unwrap();

        let info = BatteryInfo::read_from(&dir).unwrap();
        assert_eq!(
            info,
            BatteryInfo {
                capacity: 85,
                charging: true,
                full: false,
                voltage_uv: Some(4_120_000),
                current_ua: Some(450_000),
            }
        );
        assert_eq!(info.label(), "85%+");

        fs::write(dir.join("capacity"), "100\n").unwrap();
        fs::write(dir.join("status"), "Full\n").unwrap();
        let full = BatteryInfo::read_from(&dir).unwrap();
        assert!(full.full && !full.charging);
        assert_eq!(full.label(), "100%");

        fs::write(dir.join("capacity"), "62\n").unwrap();
        fs::write(dir.join("status"), "Discharging\n").unwrap();
        fs::remove_file(dir.join("current_now")).unwrap();
        let disc = BatteryInfo::read_from(&dir).unwrap();
        assert_eq!(disc.current_ua, None);
        assert_eq!(disc.label(), "62%");

        fs::write(dir.join("capacity"), "105\n").unwrap();
        assert_eq!(BatteryInfo::read_from(&dir), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn books_walks_recursively_filters_and_dedups() {
        let root1 = temp_dir("books1");
        let root2 = temp_dir("books2");
        let d1 = root1.join("author");
        let d2 = d1.join("series");
        let d3 = d2.join("vol");
        let d4 = d3.join("too_deep");
        fs::create_dir_all(&d4).unwrap();

        let b0 = root1.join("alpha.TXT");
        let b1 = d1.join("beta.epub");
        let b2 = d2.join("comic.CBZ");
        let b3 = d3.join("depth3.txt");
        let b4 = d4.join("depth4.epub");
        let b5 = root1.join("manual.PDF");
        let ignored = root1.join("notes.md");
        let b6 = root2.join("zeta.epub");
        for file in [&b0, &b1, &b2, &b3, &b4, &b5, &ignored, &b6] {
            fs::write(file, "content").unwrap();
        }

        let found = books_in(&[root1.clone(), root1.clone(), root2.clone()]);
        assert_eq!(found.len(), 6);
        assert!(found.contains(&b0));
        assert!(found.contains(&b1));
        assert!(found.contains(&b2));
        assert!(found.contains(&b3));
        assert!(found.contains(&b5));
        assert!(found.contains(&b6));
        assert!(!found.contains(&b4));
        assert!(!found.contains(&ignored));
        let mut sorted = found.clone();
        sorted.sort();
        assert_eq!(found, sorted);

        let _ = fs::remove_dir_all(&root1);
        let _ = fs::remove_dir_all(&root2);
    }

    #[test]
    fn existing_unique_dirs_filters_missing_and_dedups() {
        let dir1 = temp_dir("dicts1");
        let dir2 = temp_dir("dicts2");
        let missing = dir1.join("does-not-exist");

        let found = existing_unique_dirs([missing, dir1.clone(), dir2.clone(), dir1.clone()]);
        assert_eq!(found, vec![dir1.clone(), dir2.clone()]);

        let _ = fs::remove_dir_all(&dir1);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn recent_books_records_dedups_caps_and_falls_back() {
        let dir = temp_dir("recent");
        let state_dir = dir.join("state");
        let books_dir = dir.join("books");
        fs::create_dir_all(&books_dir).unwrap();

        let mut files = Vec::new();
        for i in 0..15 {
            let p = books_dir.join(format!("book-{i:02}.epub"));
            fs::write(&p, "x").unwrap();
            files.push(p);
        }

        // Empty state falls back to last_book.
        let fallback_only = recent_books_in(&state_dir, 5, || Some(files[0].clone()));
        assert_eq!(fallback_only, vec![files[0].clone()]);

        // Recording 15 unique books keeps only the 12 most recent in reverse order.
        for f in &files {
            record_recent_book_in(&state_dir, f).unwrap();
        }
        assert_eq!(last_book_in(&state_dir, Vec::new), Some(files[14].clone()));
        let list = recent_books_in(&state_dir, 20, || None);
        assert_eq!(list.len(), 12);
        assert_eq!(list[0], files[14]);
        assert_eq!(list[11], files[3]);

        // Re-recording an older book moves it to the front without duplicating.
        record_recent_book_in(&state_dir, &files[10]).unwrap();
        let list = recent_books_in(&state_dir, 5, || None);
        assert_eq!(list.len(), 5);
        assert_eq!(list[0], files[10]);
        assert_eq!(list[1], files[14]);
        assert_eq!(list.iter().filter(|p| *p == &files[10]).count(), 1);

        // Missing files are skipped cleanly.
        fs::remove_file(&files[10]).unwrap();
        let list = recent_books_in(&state_dir, 3, || None);
        assert_eq!(list[0], files[14]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn frontlight_scaling_and_reading() {
        let dir = temp_dir("frontlight");
        fs::write(dir.join("max_brightness"), "255\n").unwrap();
        fs::write(dir.join("brightness"), "128\n").unwrap();
        assert_eq!(frontlight_percent_from(&dir), Some(50));
        assert_eq!(scale_frontlight(0, 255), 0);
        assert_eq!(scale_frontlight(50, 255), 128);
        assert_eq!(scale_frontlight(100, 255), 255);
        assert_eq!(scale_frontlight(200, 255), 255);
        assert_eq!(scale_frontlight(50, 24), 12);

        fs::write(dir.join("brightness"), "300\n").unwrap();
        assert_eq!(frontlight_percent_from(&dir), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_limits_accept_untimed_and_bounded_values() {
        assert_eq!(parse_session_limit("0"), Some(std::time::Duration::ZERO));
        assert_eq!(parse_session_limit(" 0\n"), Some(std::time::Duration::ZERO));
        assert_eq!(
            parse_session_limit("180"),
            Some(std::time::Duration::from_secs(180))
        );
        assert_eq!(
            parse_session_limit("7200"),
            Some(std::time::Duration::from_secs(7200))
        );
        assert_eq!(
            parse_session_limit("86400"),
            Some(std::time::Duration::from_secs(86400))
        );
        for invalid in ["", "abc", "-1", "1", "179", "86401"] {
            assert_eq!(parse_session_limit(invalid), None);
        }
    }

    #[test]
    fn titles() {
        assert_eq!(title(Path::new("/tmp/The_Hill.epub")), "The Hill");
    }

    #[test]
    fn browser_component_metadata() {
        assert_eq!(Component::Browser.binary(), "folio-browser");
        assert_eq!(Component::Browser.app_id(), "org.folio.browser");
    }

    #[test]
    fn text_font_round_trip_and_fallback() {
        for font in TextFont::ALL {
            assert_eq!(TextFont::from_str_lossy(font.as_str()), Some(font));
            assert_eq!(
                TextFont::from_str_lossy(&format!("  {} \n", font.as_str().to_uppercase())),
                Some(font)
            );
            assert!(!font.label().is_empty());
        }
        assert_eq!(TextFont::from_str_lossy(""), None);
        assert_eq!(TextFont::from_str_lossy("comic-sans"), None);

        let dir = temp_dir("text-font");
        let pref = dir.join("folio/text-font");
        assert_eq!(read_text_font_from(&pref, TextFont::Web), TextFont::Web);
        assert_eq!(read_text_font_from(&pref, TextFont::Hyper), TextFont::Hyper);

        for font in TextFont::ALL {
            save_text_font_to(&pref, font).unwrap();
            assert_eq!(read_text_font_from(&pref, TextFont::Web), font);
        }

        fs::write(&pref, "unknown-font\n").unwrap();
        assert_eq!(read_text_font_from(&pref, TextFont::Serif), TextFont::Serif);

        let _ = fs::remove_dir_all(&dir);
    }
}
