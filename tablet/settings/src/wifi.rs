//! A manually entered WPA2 network lasts for this boot only.
use crate::hardware::{link, link_up, run};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};

const CONFIG: &str = "/run/folio-wlan.conf";
fn block(off: bool) -> Result<()> {
    if !Path::new("/sys/class/rfkill").exists() {
        return Ok(());
    }
    for entry in fs::read_dir("/sys/class/rfkill")? {
        let p = entry?.path();
        if fs::read_to_string(p.join("type"))?.trim() == "wlan" {
            fs::write(p.join("soft"), if off { "1" } else { "0" })?;
        }
    }
    Ok(())
}
pub fn connected() -> bool {
    fs::read_to_string("/sys/class/net/wlan0/carrier").is_ok_and(|s| s.trim() == "1")
}
pub fn power(on: bool) -> Result<()> {
    ensure!(link_up("wlan0").is_some(), "Wi-Fi hardware unavailable");
    if on {
        block(false)?;
        link("wlan0", true)?;
    } else {
        if Path::new("/run/wpa_supplicant/wlan0").exists() {
            run("wpa_cli", &["-i", "wlan0", "terminate"])?;
            for _ in 0..20 {
                if !Path::new("/run/wpa_supplicant/wlan0").exists() {
                    break;
                }
                sleep(Duration::from_millis(100));
            }
        }
        let _ = fs::remove_file(CONFIG);
        run("ip", &["addr", "flush", "dev", "wlan0"])?;
        link("wlan0", false)?;
        block(true)?;
    }
    Ok(())
}
fn valid(ssid: &str, password: &str) -> bool {
    (1..=32).contains(&ssid.len())
        && !ssid.chars().any(char::is_control)
        && (8..=63).contains(&password.len())
        && password.bytes().all(|b| (32..=126).contains(&b))
}
fn configure(ssid: &str, password: &str) -> Result<()> {
    let mut child = Command::new("wpa_passphrase")
        .arg(ssid)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    writeln!(
        child.stdin.take().context("No password input")?,
        "{password}"
    )?;
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "Cannot create Wi-Fi profile");
    let text = std::str::from_utf8(&out.stdout)?;
    let psk = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("psk="))
        .filter(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("Invalid Wi-Fi key")?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(CONFIG)?;
    write!(
        file,
        "ctrl_interface=/run/wpa_supplicant\nnetwork={{\n ssid="
    )?;
    for b in ssid.as_bytes() {
        write!(file, "{b:02x}")?;
    }
    writeln!(file, "\n proto=RSN\n key_mgmt=WPA-PSK\n psk={psk}\n}}")?;
    Ok(())
}
pub fn join(ssid: &str, password: &str) -> Result<()> {
    ensure!(
        valid(ssid, password),
        "Use a network name and an 8–63 character WPA2 password."
    );
    let guard = fs::File::create("/run/folio-network.lock")?;
    guard
        .try_lock()
        .context("Another connection is in progress")?;
    power(false)?;
    let result = (|| {
        power(true)?;
        configure(ssid, password)?;
        ensure!(
            run(
                "wpa_supplicant",
                &["-B", "-D", "nl80211", "-i", "wlan0", "-c", CONFIG]
            )?,
            "Wi-Fi service failed"
        );
        for _ in 0..30 {
            sleep(Duration::from_secs(1));
            if connected() {
                ensure!(
                    run("udhcpc", &["-i", "wlan0", "-n", "-q", "-t", "4", "-T", "3"])?,
                    "No DHCP lease"
                );
                return Ok(());
            }
        }
        anyhow::bail!("Network unavailable or incorrect password")
    })();
    if result.is_err() {
        let _ = power(false);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_malformed_profiles() {
        assert!(valid("My network", "test key"));
        assert!(!valid("", "test key"));
        assert!(!valid("a\nb", "test key"));
        assert!(!valid("wifi", "short"));
        assert!(!valid("wifi", "a password\n"));
        assert!(!valid(&"a".repeat(33), "test key"));
    }
}
