use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command};

pub const INTERVAL: &str = "/sys/module/epdc_ey21/parameters/clean_every";
const TRANSFER_BIN: &str = "/usr/sbin/folio-transfer";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageInfo {
    pub free_mib: u64,
    pub total_mib: u64,
}

impl StorageInfo {
    pub fn used_percent(self) -> u64 {
        if self.total_mib == 0 {
            return 0;
        }
        self.total_mib
            .saturating_sub(self.free_mib)
            .saturating_mul(100)
            / self.total_mib
    }
}

pub fn pref(name: &str) -> String {
    fs::read_to_string(folio_core::config().join("folio").join(name))
        .unwrap_or_default()
        .trim()
        .into()
}

pub fn save(name: &str, value: &str) -> Result<()> {
    folio_core::write_state(&folio_core::config().join("folio").join(name), value)
}

pub fn percent() -> Result<u32> {
    folio_core::frontlight_percent()
        .map(u32::from)
        .context("Frontlight unavailable")
}

pub fn set_light(pct: u32) -> Result<()> {
    ensure!(pct <= 100, "Invalid light level");
    folio_core::set_frontlight_percent(pct as u8)?;
    save("brightness", &pct.to_string())
}

pub fn run(program: &str, args: &[&str]) -> Result<bool> {
    Ok(Command::new(program).args(args).output()?.status.success())
}

pub fn link_up(iface: &str) -> Option<bool> {
    let flags = fs::read_to_string(format!("/sys/class/net/{iface}/flags")).ok()?;
    Some(u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16).ok()? & 1 != 0)
}

pub fn link(iface: &str, on: bool) -> Result<()> {
    let state = if on { "up" } else { "down" };
    ensure!(
        run("ip", &["link", "set", "dev", iface, state])?,
        "Cannot set {iface} {state}"
    );
    ensure!(link_up(iface) == Some(on), "Link change failed");
    Ok(())
}

pub fn usb(mode: &str) -> Result<()> {
    ensure!(matches!(mode, "on" | "awake" | "off"));
    link("usb0", mode != "off")?;
    save("usb", mode)
}

#[allow(clippy::unnecessary_cast)]
pub fn root_storage() -> Option<StorageInfo> {
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: static C string "/" and valid local statvfs buffer.
    let rc = unsafe { libc::statvfs(c"/".as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    let unit = if st.f_frsize > 0 {
        st.f_frsize as u64
    } else {
        st.f_bsize as u64
    };
    let total_bytes = (st.f_blocks as u64).saturating_mul(unit);
    let free_bytes = (st.f_bavail as u64).saturating_mul(unit);
    Some(StorageInfo {
        free_mib: free_bytes / (1024 * 1024),
        total_mib: total_bytes / (1024 * 1024),
    })
}

pub fn kernel_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown".into())
}

pub fn transfer_available() -> bool {
    Path::new(TRANSFER_BIN).exists()
}

pub fn transfer_running() -> bool {
    Command::new(TRANSFER_BIN)
        .arg("status")
        .output()
        .is_ok_and(|out| out.status.success())
}

pub fn set_transfer(on: bool) -> Result<String> {
    ensure!(transfer_available(), "Wi-Fi book upload helper unavailable");
    let action = if on { "start" } else { "stop" };
    let out = Command::new(TRANSFER_BIN).arg(action).output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(if on {
        "Wi-Fi book upload started.".into()
    } else {
        "Wi-Fi book upload stopped.".into()
    })
}

const DEFAULT_BRIGHTNESS: u8 = 45;

pub fn apply() {
    let pct = pref("brightness")
        .parse::<u8>()
        .ok()
        .filter(|&p| p <= 100)
        .unwrap_or(DEFAULT_BRIGHTNESS);
    if let Err(e) = folio_core::set_frontlight_percent(pct) {
        eprintln!("frontlight: {e}");
    }
    if pref("usb") == "off"
        && let Err(e) = link("usb0", false)
    {
        eprintln!("usb: {e}");
    }
    if link_up("wlan0").is_some()
        && let Err(e) = crate::wifi::power(false)
    {
        eprintln!("radio: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_used_percent_handles_zero_and_normal() {
        assert_eq!(
            StorageInfo {
                free_mib: 0,
                total_mib: 0
            }
            .used_percent(),
            0
        );
        assert_eq!(
            StorageInfo {
                free_mib: 250,
                total_mib: 1000
            }
            .used_percent(),
            75
        );
    }
}
