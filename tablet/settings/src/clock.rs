use crate::hardware::{run, save};
use anyhow::{Result, ensure};
use std::{fs, path::Path};

pub fn zones() -> Vec<String> {
    let mut result: Vec<_> = fs::read_to_string("/usr/share/zoneinfo/zone.tab")
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split('\t').nth(2))
        .map(String::from)
        .collect();
    result.push("Etc/UTC".into());
    result.sort();
    result.dedup();
    result
}
pub fn current() -> String {
    fs::read_to_string("/etc/timezone")
        .unwrap_or_default()
        .trim()
        .replace('_', " ")
}
pub fn set(zone: &str) -> Result<()> {
    ensure!(zones().iter().any(|s| s == zone), "Unknown time zone");
    let target = Path::new("/usr/share/zoneinfo").join(zone);
    ensure!(target.is_file(), "Time zone unavailable");
    let temp = format!("/etc/.folio-zone-{}", std::process::id());
    std::os::unix::fs::symlink(target, &temp)?;
    fs::rename(temp, "/etc/localtime")?;
    folio_core::write_state(Path::new("/etc/timezone"), &format!("{zone}\n"))?;
    save("timezone", zone)?;
    folio_protocol::send(&folio_protocol::Command::Status)
}
pub fn sync() -> Result<()> {
    ensure!(crate::wifi::connected(), "Connect to Wi-Fi first");
    let guard = fs::File::create("/run/folio-ntp.lock")?;
    guard
        .try_lock()
        .map_err(|_| anyhow::anyhow!("Time sync already in progress"))?;
    ensure!(
        run("ntpd", &["-n", "-q", "-p", "pool.ntp.org"])?,
        "No response from time server"
    );
    folio_protocol::send(&folio_protocol::Command::Status)
}
