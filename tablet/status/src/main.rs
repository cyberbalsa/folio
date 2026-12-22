//! Zero-idle-churn e-reader status bar. Only redraws when visible text changes.
use anyhow::Result;
use fltk::{
    app,
    button::Button,
    enums::{Align, Color, Font, FrameType},
    prelude::*,
    window::Window,
};
use folio_core::BatteryInfo;
use std::{
    fs,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MIN_VALID_EPOCH: u64 = 1_735_689_600;
const WLAN_CONF: &str = "/run/folio-wlan.conf";
const MAX_SSID_CHARS: usize = 14;

static LAUNCHING_SETTINGS: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, PartialEq, Eq)]
struct StatusSnapshot {
    time: String,
    wifi: String,
    light: String,
    power: String,
}

impl StatusSnapshot {
    fn read() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let time = format!("  {}", format_local_time(now));
        let wifi = read_wifi_label();
        let light = format_light(folio_core::frontlight_percent());
        let power = format!("{}  ", format_battery(BatteryInfo::read(), usb_net_up()));
        Self {
            time,
            wifi,
            light,
            power,
        }
    }
}

fn format_local_time(epoch_secs: u64) -> String {
    if epoch_secs < MIN_VALID_EPOCH {
        return "--:--".into();
    }
    #[allow(deprecated)]
    let Ok(t) = libc::time_t::try_from(epoch_secs) else {
        return "--:--".into();
    };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: tzset refreshes zoneinfo for /etc/localtime; localtime_r writes to our local tm.
    let ok = unsafe {
        libc::tzset();
        !libc::localtime_r(&t, &mut tm).is_null()
    };
    if ok {
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    } else {
        "--:--".into()
    }
}

fn parse_wlan_ssid(conf: &str) -> Option<String> {
    let raw = conf
        .lines()
        .find_map(|line| line.trim().strip_prefix("ssid="))?;
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let s = &trimmed[1..trimmed.len() - 1];
        return (!s.is_empty()).then(|| s.to_string());
    }
    if trimmed.is_empty() || !trimmed.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(trimmed.len() / 2);
    for pair in trimmed.as_bytes().as_chunks::<2>().0 {
        let hex = std::str::from_utf8(pair).ok()?;
        bytes.push(u8::from_str_radix(hex, 16).ok()?);
    }
    let ssid = String::from_utf8(bytes).ok()?;
    (!ssid.is_empty() && !ssid.chars().any(char::is_control)).then_some(ssid)
}

fn format_wifi(carrier_up: bool, ssid: Option<&str>) -> String {
    if !carrier_up {
        return "Offline".into();
    }
    match ssid {
        Some(name) if !name.is_empty() && name.chars().count() <= MAX_SSID_CHARS => {
            name.to_string()
        }
        _ => "Wi-Fi".into(),
    }
}

fn read_wifi_label() -> String {
    let carrier_up =
        fs::read_to_string("/sys/class/net/wlan0/carrier").is_ok_and(|s| s.trim() == "1");
    let ssid = if carrier_up {
        fs::read_to_string(WLAN_CONF)
            .ok()
            .and_then(|conf| parse_wlan_ssid(&conf))
    } else {
        None
    };
    format_wifi(carrier_up, ssid.as_deref())
}

fn format_light(percent: Option<u8>) -> String {
    match percent {
        Some(p) => format!("Light {p}%"),
        None => String::new(),
    }
}

fn usb_net_up() -> bool {
    fs::read_to_string("/sys/class/net/usb0/flags")
        .ok()
        .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
        .is_some_and(|n| n & 1 != 0)
}

fn format_battery(info: Option<BatteryInfo>, usb_net: bool) -> String {
    match info {
        Some(bat) if bat.charging => format!("{}%+", bat.capacity),
        Some(bat) if bat.capacity <= 20 => format!("LOW {}%", bat.capacity),
        Some(bat) => format!("{}%", bat.capacity),
        None if usb_net => "USB net".into(),
        None => "USB".into(),
    }
}

fn is_settings_cmdline(cmdline: &[u8]) -> bool {
    let args: Vec<&[u8]> = cmdline
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .collect();
    let Some(first) = args.first() else {
        return false;
    };
    let prog = first.rsplit(|b| *b == b'/').next().unwrap_or(first);
    if prog != b"folio-settings" {
        return false;
    }
    !args
        .iter()
        .skip(1)
        .any(|arg| *arg == b"--saver" || *arg == b"--apply")
}

fn is_settings_pid(pid: u32) -> bool {
    fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .is_some_and(|raw| is_settings_cmdline(&raw))
}

fn settings_running() -> bool {
    if let Ok(rt) = folio_core::runtime() {
        let pid_file = rt.join("settings.pid");
        if let Ok(raw) = fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
            && is_settings_pid(pid)
        {
            return true;
        }
    }
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        if let Ok(name) = entry.file_name().into_string()
            && let Ok(pid) = name.parse::<u32>()
            && is_settings_pid(pid)
        {
            return true;
        }
    }
    false
}

fn open_settings() {
    if LAUNCHING_SETTINGS.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        let result = (|| -> Result<()> {
            if settings_running() {
                return Ok(());
            }
            let pid_file = folio_core::runtime().ok().map(|rt| rt.join("settings.pid"));
            let mut child = folio_core::Component::Settings.command().spawn()?;
            if let Some(ref path) = pid_file {
                let _ = fs::write(path, format!("{}\n", child.id()));
            }
            LAUNCHING_SETTINGS.store(false, Ordering::Release);
            let _ = child.wait();
            if let Some(ref path) = pid_file {
                let _ = fs::remove_file(path);
            }
            Ok(())
        })();
        LAUNCHING_SETTINGS.store(false, Ordering::Release);
        if let Err(e) = result {
            eprintln!("settings launch: {e}");
        }
    });
}

fn column(x: i32, w: i32, align: Align, text: &str) -> Button {
    let mut b = Button::new(x, 0, w, 46, None);
    b.set_frame(FrameType::FlatBox);
    b.set_color(Color::White);
    b.set_label_size(20);
    b.set_label_font(Font::HelveticaBold);
    b.set_align(Align::Inside | align | Align::Clip);
    b.set_label(text);
    b.clear_visible_focus();
    b.set_callback(|_| open_settings());
    b
}

fn main() -> Result<()> {
    use std::os::unix::net::UnixDatagram;
    let socket = UnixDatagram::bind(folio_core::runtime()?.join("status"))?;
    let app = app::App::default();
    let (s, r) = app::channel::<()>();
    let mut w = Window::new(0, 0, 758, 48, "Folio Status");
    w.set_border(false);
    w.set_xclass("org.folio.status");
    w.set_color(Color::Black);

    let mut current = StatusSnapshot::read();
    let mut col_time = column(0, 144, Align::Left, &current.time);
    let mut col_wifi = column(144, 240, Align::Left, &current.wifi);
    let mut col_light = column(384, 174, Align::Right, &current.light);
    let mut col_power = column(558, 200, Align::Right, &current.power);

    w.end();
    w.show();

    std::thread::spawn(move || {
        loop {
            let seconds = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            if socket
                .set_read_timeout(Some(Duration::from_secs(60 - seconds % 60)))
                .is_err()
            {
                return;
            }
            match socket.recv(&mut [0; 8]) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => {
                    eprintln!("Status control: {e}");
                    return;
                }
            }
            s.send(());
        }
    });

    while app.wait() {
        if r.recv().is_some() {
            while r.recv().is_some() {}
            let next = StatusSnapshot::read();
            if next != current {
                if next.time != current.time {
                    col_time.set_label(&next.time);
                    col_time.redraw();
                }
                if next.wifi != current.wifi {
                    col_wifi.set_label(&next.wifi);
                    col_wifi.redraw();
                }
                if next.light != current.light {
                    col_light.set_label(&next.light);
                    col_light.redraw();
                }
                if next.power != current.power {
                    col_power.set_label(&next.power);
                    col_power.redraw();
                }
                current = next;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_quoted_wlan_ssids() {
        let hex_conf = "ctrl_interface=/run/wpa_supplicant\nnetwork={\n ssid=486f6d654e6574\n}\n";
        assert_eq!(parse_wlan_ssid(hex_conf).as_deref(), Some("HomeNet"));
        let quoted = "network={\n ssid=\"Cafe\"\n}\n";
        assert_eq!(parse_wlan_ssid(quoted).as_deref(), Some("Cafe"));
        assert_eq!(parse_wlan_ssid("network={\n ssid=zzzz\n}\n"), None);
    }

    #[test]
    fn formats_wifi_and_truncates_long_ssids_to_wifi() {
        assert_eq!(format_wifi(false, Some("HomeNet")), "Offline");
        assert_eq!(format_wifi(true, Some("HomeNet")), "HomeNet");
        assert_eq!(format_wifi(true, Some("VeryLongNetworkNameHere")), "Wi-Fi");
        assert_eq!(format_wifi(true, None), "Wi-Fi");
    }

    #[test]
    fn formats_battery_states_and_usb_fallback() {
        let charging = BatteryInfo {
            capacity: 85,
            charging: true,
            full: false,
            voltage_uv: Some(4_100_000),
            current_ua: Some(450_000),
        };
        let low = BatteryInfo {
            capacity: 15,
            charging: false,
            full: false,
            voltage_uv: None,
            current_ua: None,
        };
        let normal = BatteryInfo {
            capacity: 64,
            charging: false,
            full: false,
            voltage_uv: None,
            current_ua: None,
        };
        assert_eq!(format_battery(Some(charging), false), "85%+");
        assert_eq!(format_battery(Some(low), false), "LOW 15%");
        assert_eq!(format_battery(Some(normal), false), "64%");
        assert_eq!(format_battery(None, false), "USB");
        assert_eq!(format_battery(None, true), "USB net");
    }

    #[test]
    fn detects_interactive_settings_processes_only() {
        assert!(is_settings_cmdline(b"/usr/bin/folio-settings\0"));
        assert!(is_settings_cmdline(b"folio-settings\0--display\0"));
        assert!(!is_settings_cmdline(b"/usr/bin/folio-settings\0--saver\0"));
        assert!(!is_settings_cmdline(b"/usr/bin/folio-settings\0--apply\0"));
        assert!(!is_settings_cmdline(b"/usr/bin/folio-home\0"));
    }

    #[test]
    fn hides_invalid_epoch_time() {
        assert_eq!(format_local_time(0), "--:--");
        assert_eq!(format_local_time(1_700_000_000), "--:--");
    }
}
