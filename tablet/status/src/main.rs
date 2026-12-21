//! One status bar for the desktop. Avoid continuous redraws on e-paper.
use anyhow::Result;
use fltk::app;
use fltk::{
    button::Button,
    enums::{Color, Font, FrameType},
    prelude::*,
    window::Window,
};
use std::{
    fs,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[derive(Clone, Copy, Default)]
pub struct Cpu(u64, u64);
fn cpu() -> Option<Cpu> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let ticks: Vec<u64> = text
        .lines()
        .next()?
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    Some(Cpu(ticks.iter().sum(), ticks.get(3)? + ticks.get(4)?))
}
impl Cpu {
    fn usage(self, prev: Self) -> u64 {
        let total = self.0.saturating_sub(prev.0);
        total
            .saturating_sub(self.1.saturating_sub(prev.1))
            .saturating_mul(100)
            / total.max(1)
    }
}
pub fn label(previous: &mut Cpu) -> String {
    let now = cpu().unwrap_or_default();
    let percent = now.usage(*previous);
    *previous = now;
    let free = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("MemAvailable:"))?
                .split_whitespace()
                .nth(1)?
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(0)
        / 1024;
    // musl caches localtime in a process. A short-lived date sees zone changes immediately.
    let clock = if SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        < 1_735_689_600
    {
        "--:--".into()
    } else {
        Command::new("date")
            .arg("+%H:%M")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    let wifi = if fs::read_to_string("/sys/class/net/wlan0/carrier").is_ok_and(|s| s.trim() == "1")
    {
        "Wi-Fi"
    } else {
        "Offline"
    };
    let usb = if fs::read_to_string("/sys/class/net/usb0/flags")
        .ok()
        .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
        .is_some_and(|n| n & 1 != 0)
    {
        "USB net"
    } else {
        "USB"
    };
    let power = folio_core::BatteryPercent::read().map_or_else(
        || {
            if folio_core::session_limit().is_some() {
                "Battery --".into()
            } else {
                usb.into()
            }
        },
        |charge| format!("Battery {}%", charge.value()),
    );
    format!("{clock}     {wifi}     {power}     RAM {free} MiB avail.     CPU {percent}%")
}

fn main() -> Result<()> {
    use std::os::unix::net::UnixDatagram;
    let socket = UnixDatagram::bind(folio_core::runtime()?.join("status"))?;
    let app = app::App::default();
    let (s, r) = app::channel::<bool>();
    let mut w = Window::new(0, 0, 758, 48, "Folio Status");
    w.set_border(false);
    w.set_xclass("org.folio.status");
    w.set_color(Color::Black);
    let mut cpu = Cpu::default();
    let mut b = Button::new(0, 0, 758, 46, None);
    b.set_frame(FrameType::FlatBox);
    b.set_color(Color::White);
    b.set_label_size(20);
    b.set_label_font(Font::HelveticaBold);
    b.set_label(&label(&mut cpu));
    b.clear_visible_focus();
    b.set_callback(|_| {
        std::thread::spawn(|| {
            let _ = folio_core::Component::Settings.command().status();
        });
    });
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
            s.send(true);
        }
    });
    while app.wait() {
        if r.recv().is_some() {
            while r.recv().is_some() {}
            b.set_label(&label(&mut cpu));
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subtracts_idle_and_handles_counter_reset() {
        assert_eq!(Cpu(300, 165).usage(Cpu(200, 90)), 25);
        assert_eq!(Cpu(0, 0).usage(Cpu(200, 90)), 0);
    }
}
