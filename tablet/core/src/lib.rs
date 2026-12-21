//! Paths shared by Folio applications. Do not write to the system image.
use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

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
pub fn session_limit() -> Option<std::time::Duration> {
    let seconds = std::env::var("FOLIO_SESSION_LIMIT")
        .ok()?
        .parse::<u64>()
        .ok()?;
    (180..=86400)
        .contains(&seconds)
        .then(|| std::time::Duration::from_secs(seconds))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryPercent(u8);

impl BatteryPercent {
    pub fn read() -> Option<Self> {
        let capacity =
            std::fs::read_to_string("/sys/class/power_supply/bq27210-0/capacity").ok()?;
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

#[cfg(test)]
#[test]
fn battery_values_are_bounded() {
    assert_eq!(BatteryPercent::parse("93\n"), Some(BatteryPercent(93)));
    for invalid in ["", "-1", "101", "N/A"] {
        assert_eq!(BatteryPercent::parse(invalid), None);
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
pub fn books() -> Vec<PathBuf> {
    let mut out: Vec<_> = data_dirs()
        .iter()
        .filter_map(|base| fs::read_dir(base.join("folio/books")).ok())
        .flatten()
        .flatten()
        .map(|f| f.path())
        .filter(|f| {
            f.is_file()
                && f.extension().is_some_and(|e| {
                    e.eq_ignore_ascii_case("txt") || e.eq_ignore_ascii_case("epub")
                })
        })
        .collect();
    out.sort();
    out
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
    fs::read_to_string(state().join("recent"))
        .ok()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| books().into_iter().next())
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
}
impl Component {
    pub fn command(self) -> std::process::Command {
        let (name, default) = match self {
            Self::Compositor => ("compositor", "folio-compositor"),
            Self::Home => ("home", "folio-home"),
            Self::Status => ("status", "folio-status"),
            Self::Navigation => ("navigation", "folio-navigation"),
            Self::Keyboard => ("keyboard", "folio-keyboard"),
            Self::Saver => ("saver", "folio-settings"),
            Self::Settings => ("settings", "folio-settings"),
            Self::Terminal => ("terminal", "foot"),
        };
        let path = config().join("folio/components").join(name);
        if let Ok(text) = fs::read_to_string(path)
            && Path::new(text.trim()).is_absolute()
        {
            return std::process::Command::new(text.trim());
        }
        let mut cmd = std::process::Command::new(default);
        if matches!(self, Self::Saver) {
            cmd.arg("--saver");
        }
        cmd
    }
}
pub fn terminal() -> std::process::Command {
    Component::Terminal.command()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn titles() {
        assert_eq!(title(Path::new("/tmp/The_Hill.epub")), "The Hill");
    }
}
