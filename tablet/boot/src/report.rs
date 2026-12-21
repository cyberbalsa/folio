//! Keep bounded test counters in memory and write a single summary on exit.
//! No waveform data, user input, titles or screen contents are recorded.
use std::{fmt::Write, fs, path::Path};
pub fn snapshot(out: &mut String, elapsed: u64) {
    let _ = writeln!(
        out,
        "uptime={elapsed} compositor={}",
        Path::new("/mnt/folio/run/user/0/folio/started").exists()
    );
    for (name, path) in [
        ("kernel", "/proc/sys/kernel/osrelease"),
        ("taint", "/proc/sys/kernel/tainted"),
        (
            "governor",
            "/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor",
        ),
        (
            "frequency_khz",
            "/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
        ),
        (
            "idle_us",
            "/sys/devices/system/cpu/cpu0/cpuidle/state0/time",
        ),
        ("light", "/sys/class/backlight/frontlight/actual_brightness"),
        ("battery", "/sys/class/power_supply/bq27210-0/capacity"),
        (
            "current_ua",
            "/sys/class/power_supply/bq27210-0/current_now",
        ),
        (
            "voltage_uv",
            "/sys/class/power_supply/bq27210-0/voltage_now",
        ),
        ("zram_bytes", "/sys/block/zram0/disksize"),
    ] {
        if let Ok(value) = fs::read_to_string(path) {
            let _ = writeln!(out, "{name}={}", value.trim());
        }
    }
    for line in fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
    {
        if ["MemAvailable:", "SwapFree:", "MemTotal:"]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        {
            let _ = writeln!(out, "{line}");
        }
    }
    for item in fs::read_dir("/sys/class/regulator")
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = item.path();
        if let Ok(name) = fs::read_to_string(path.join("name"))
            && matches!(name.trim(), "panel-rails" | "wifi-enable")
            && let Ok(state) = fs::read_to_string(path.join("state"))
        {
            let _ = writeln!(out, "{}={}", name.trim(), state.trim());
        }
    }
    for line in fs::read_to_string("/proc/interrupts")
        .unwrap_or_default()
        .lines()
    {
        for irq in ["cyttsp", "PGOOD"] {
            if line.contains(irq)
                && let Some(n) = line.split_whitespace().nth(1)
            {
                let _ = writeln!(out, "{irq}={n}");
            }
        }
    }
    if let Ok(log) = fs::read_to_string("/tmp/folio-session.log")
        && let Some(n) = log.lines().rev().find_map(|line| {
            line.strip_prefix("paint=")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    {
        let _ = writeln!(out, "paint={n}");
    }
}
