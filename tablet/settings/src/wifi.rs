//! Wi-Fi radio control, scanning, open/WPA2 association, and optional saved credentials.
use crate::hardware::{link, link_up, run};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};

const CONFIG: &str = "/run/folio-wlan.conf";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    pub signal_dbm: i32,
    pub secured: bool,
}

impl Network {
    pub fn strength(&self) -> &'static str {
        if self.signal_dbm >= -60 {
            "Strong"
        } else if self.signal_dbm >= -75 {
            "Good"
        } else {
            "Weak"
        }
    }

    pub fn security_label(&self) -> &'static str {
        if self.secured { "[WPA]" } else { "[Open]" }
    }
}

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

pub fn valid_ssid(ssid: &str) -> bool {
    (1..=32).contains(&ssid.len()) && !ssid.chars().any(char::is_control)
}

fn valid(ssid: &str, password: &str) -> bool {
    valid_ssid(ssid)
        && (8..=63).contains(&password.len())
        && password.bytes().all(|b| (32..=126).contains(&b))
}

fn encode_hex(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for b in text.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn decode_hex(hex: &str) -> Option<String> {
    let trimmed = hex.trim();
    if !trimmed.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(trimmed.len() / 2);
    for pair in trimmed.as_bytes().as_chunks::<2>().0 {
        let s = std::str::from_utf8(pair).ok()?;
        bytes.push(u8::from_str_radix(s, 16).ok()?);
    }
    String::from_utf8(bytes).ok()
}

pub fn parse_scan(output: &str) -> Vec<Network> {
    let mut best: HashMap<String, Network> = HashMap::new();
    let mut ssid: Option<String> = None;
    let mut signal_dbm: Option<i32> = None;
    let mut secured = false;

    let flush = |best: &mut HashMap<String, Network>,
                 ssid: &mut Option<String>,
                 signal_dbm: &mut Option<i32>,
                 secured: &mut bool| {
        if let Some(name) = ssid.take()
            && valid_ssid(&name)
            && !name.starts_with("\\x00")
        {
            let sig = signal_dbm.unwrap_or(-100);
            let entry = Network {
                ssid: name.clone(),
                signal_dbm: sig,
                secured: *secured,
            };
            match best.get(&name) {
                Some(prev) if prev.signal_dbm >= sig => {}
                _ => {
                    best.insert(name, entry);
                }
            }
        }
        *signal_dbm = None;
        *secured = false;
    };

    for line in output.lines() {
        if line.starts_with("BSS ") {
            flush(&mut best, &mut ssid, &mut signal_dbm, &mut secured);
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("SSID:") {
            let name = rest.trim();
            if !name.is_empty() {
                ssid = Some(name.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("signal:")
            && let Some(num) = rest.split_whitespace().next()
            && let Ok(val) = num.parse::<f32>()
        {
            signal_dbm = Some(val.round() as i32);
        } else if trimmed.starts_with("RSN:") || trimmed.starts_with("WPA:") {
            secured = true;
        }
    }
    flush(&mut best, &mut ssid, &mut signal_dbm, &mut secured);

    let mut list: Vec<Network> = best.into_values().collect();
    list.sort_by(|a, b| {
        b.signal_dbm
            .cmp(&a.signal_dbm)
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    list
}

pub fn scan() -> Result<Vec<Network>> {
    ensure!(link_up("wlan0") == Some(true), "Turn on Wi-Fi first");
    let out = Command::new("iw")
        .args(["dev", "wlan0", "scan"])
        .output()
        .context("iw scan unavailable")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(parse_scan(&String::from_utf8_lossy(&out.stdout)))
}

pub fn parse_ipv4(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("inet ")
            && let Some(cidr) = rest.split_whitespace().next()
            && let Some(ip) = cidr.split('/').next()
            && !ip.is_empty()
        {
            return Some(ip.to_string());
        }
    }
    None
}

pub fn ipv4_address() -> Option<String> {
    let out = Command::new("ip")
        .args(["-4", "addr", "show", "wlan0"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_ipv4(&String::from_utf8_lossy(&out.stdout))
}

pub fn current_ssid() -> Option<String> {
    if !connected() {
        return None;
    }
    if let Ok(out) = Command::new("iw").args(["dev", "wlan0", "link"]).output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("SSID:") {
                let s = rest.trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    let conf = fs::read_to_string(CONFIG).ok()?;
    let raw = conf
        .lines()
        .find_map(|line| line.trim().strip_prefix("ssid="))?;
    decode_hex(raw).filter(|s| !s.is_empty())
}

fn saved_path() -> PathBuf {
    folio_core::config().join("folio/wifi-saved.conf")
}

fn format_saved(ssid: &str, password: &str) -> String {
    format!("ssid={}\npass={}\n", encode_hex(ssid), encode_hex(password))
}

fn parse_saved(raw: &str) -> Option<(String, String)> {
    let ssid_hex = raw
        .lines()
        .find_map(|line| line.trim().strip_prefix("ssid="))?;
    let pass_hex = raw
        .lines()
        .find_map(|line| line.trim().strip_prefix("pass="))
        .unwrap_or_default();
    let ssid = decode_hex(ssid_hex).filter(|s| valid_ssid(s))?;
    let pass = decode_hex(pass_hex)?;
    if !pass.is_empty() && !valid(&ssid, &pass) {
        return None;
    }
    Some((ssid, pass))
}

pub fn load_saved() -> Option<(String, String)> {
    let raw = fs::read_to_string(saved_path()).ok()?;
    parse_saved(&raw)
}

pub fn save_network(ssid: &str, password: &str) -> Result<()> {
    ensure!(
        password.is_empty() && valid_ssid(ssid) || valid(ssid, password),
        "Invalid Wi-Fi credentials"
    );
    let path = saved_path();
    let parent = path.parent().context("Missing config directory")?;
    fs::create_dir_all(parent)?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(format_saved(ssid, password).as_bytes())?;
    drop(file);
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn forget_saved() -> Result<()> {
    let path = saved_path();
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn configure_open(ssid: &str) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(CONFIG)?;
    writeln!(
        file,
        "ctrl_interface=/run/wpa_supplicant\nnetwork={{\n ssid={}\n key_mgmt=NONE\n}}",
        encode_hex(ssid)
    )?;
    Ok(())
}

fn configure_wpa(ssid: &str, password: &str) -> Result<()> {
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
    writeln!(
        file,
        "ctrl_interface=/run/wpa_supplicant\nnetwork={{\n ssid={}\n proto=RSN\n key_mgmt=WPA-PSK\n psk={psk}\n}}",
        encode_hex(ssid)
    )?;
    Ok(())
}

pub fn join(ssid: &str, password: &str) -> Result<()> {
    let open = password.is_empty();
    if open {
        ensure!(valid_ssid(ssid), "Enter a valid network name.");
    } else {
        ensure!(
            valid(ssid, password),
            "Use a network name and an 8–63 character WPA2 password."
        );
    }
    let guard = fs::File::create("/run/folio-network.lock")?;
    guard
        .try_lock()
        .context("Another connection is in progress")?;
    power(false)?;
    let result = (|| {
        power(true)?;
        if open {
            configure_open(ssid)?;
        } else {
            configure_wpa(ssid, password)?;
        }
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

    #[test]
    fn parses_deduplicates_and_sorts_iw_scan_output() {
        let sample = "\
BSS aa:bb:cc:dd:ee:01(on wlan0)
\tsignal: -78.00 dBm
\tSSID: HomeNet
\tRSN:
\t\t* Version: 1
BSS aa:bb:cc:dd:ee:02(on wlan0)
\tsignal: -52.40 dBm
\tSSID: HomeNet
\tRSN:
\t\t* Version: 1
BSS aa:bb:cc:dd:ee:03(on wlan0)
\tsignal: -65.00 dBm
\tSSID: Library Free
BSS aa:bb:cc:dd:ee:04(on wlan0)
\tsignal: -40.00 dBm
\tSSID: 
BSS aa:bb:cc:dd:ee:05(on wlan0)
\tsignal: -82.00 dBm
\tSSID: OldRouter
\tWPA:
\t\t* Version: 1
";
        let nets = parse_scan(sample);
        assert_eq!(nets.len(), 3);
        assert_eq!(nets[0].ssid, "HomeNet");
        assert_eq!(nets[0].signal_dbm, -52);
        assert!(nets[0].secured);
        assert_eq!(nets[0].strength(), "Strong");
        assert_eq!(nets[0].security_label(), "[WPA]");

        assert_eq!(nets[1].ssid, "Library Free");
        assert_eq!(nets[1].signal_dbm, -65);
        assert!(!nets[1].secured);
        assert_eq!(nets[1].strength(), "Good");
        assert_eq!(nets[1].security_label(), "[Open]");

        assert_eq!(nets[2].ssid, "OldRouter");
        assert_eq!(nets[2].signal_dbm, -82);
        assert!(nets[2].secured);
        assert_eq!(nets[2].strength(), "Weak");
    }

    #[test]
    fn parses_ipv4_from_ip_addr_output() {
        let sample = "\
3: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500
    inet 192.168.1.42/24 brd 192.168.1.255 scope global wlan0
       valid_lft forever preferred_lft forever
";
        assert_eq!(parse_ipv4(sample).as_deref(), Some("192.168.1.42"));
        assert_eq!(parse_ipv4("3: wlan0: <DOWN>\n"), None);
    }

    #[test]
    fn saved_network_round_trips_wpa_and_open() {
        let encoded = format_saved("Cafe Wi-Fi", "s3cret pass!");
        assert_eq!(
            parse_saved(&encoded),
            Some(("Cafe Wi-Fi".into(), "s3cret pass!".into()))
        );
        let open_encoded = format_saved("Public", "");
        assert_eq!(
            parse_saved(&open_encoded),
            Some(("Public".into(), String::new()))
        );
        assert_eq!(parse_saved("ssid=zzzz\npass=\n"), None);
    }
}
