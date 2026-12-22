//! Screen sleep wake sources and hardware sleep/cover monitor.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wake {
    #[default]
    Tap,
    Power,
    Both,
}
impl Wake {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "power" => Self::Power,
            "both" => Self::Both,
            _ => Self::Tap,
        }
    }
    pub fn setting(self) -> &'static str {
        match self {
            Self::Tap => "tap",
            Self::Power => "power",
            Self::Both => "both",
        }
    }
    pub fn accepts_tap(self) -> bool {
        self != Self::Power
    }
    pub fn instruction(self) -> &'static str {
        match self {
            Self::Tap => "Tap to wake",
            Self::Power => "Press the power button to wake",
            Self::Both => "Tap or press the power button to wake",
        }
    }
    pub fn arm(self) -> (Self, Option<PowerKey>) {
        if self != Self::Tap {
            match power_key() {
                Ok(key) => return (self, Some(key)),
                Err(e) => eprintln!("Power key unavailable, enabling tap wake: {e}"),
            }
        }
        (Self::Tap, None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeEvent {
    PowerPress,
    CoverClosed,
    CoverOpened,
}

fn is_power_device(name: &str) -> bool {
    matches!(name.trim(), "EY21 power key" | "PW1 virtual power")
}

fn is_cover_device(name: &str) -> bool {
    matches!(name.trim(), "EY21 cover" | "ey21-cover")
}

fn open_evdev(entry_name: &std::ffi::OsStr, nonblocking: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    let flags = if nonblocking {
        libc::O_NONBLOCK | libc::O_CLOEXEC
    } else {
        libc::O_CLOEXEC
    };
    opts.custom_flags(flags);
    opts.open(Path::new("/dev/input").join(entry_name))
}

pub struct PowerKey(File);
fn power_key() -> io::Result<PowerKey> {
    for entry in fs::read_dir("/sys/class/input")?.flatten() {
        if entry.file_name().as_encoded_bytes().starts_with(b"event")
            && fs::read_to_string(entry.path().join("device/name"))
                .is_ok_and(|name| is_power_device(&name))
        {
            return open_evdev(&entry.file_name(), false).map(PowerKey);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}
impl PowerKey {
    pub fn wait(self) -> io::Result<()> {
        wait_for_press(self.0)
    }
}

/// Non-blocking poller for the EY21 power button and magnetic Hall cover.
pub struct WakeMonitor {
    power: Option<File>,
    cover: Option<File>,
}

impl WakeMonitor {
    pub fn open() -> Self {
        let mut power = None;
        let mut cover = None;
        if let Ok(entries) = fs::read_dir("/sys/class/input") {
            for entry in entries.flatten() {
                if !entry.file_name().as_encoded_bytes().starts_with(b"event") {
                    continue;
                }
                let Ok(name) = fs::read_to_string(entry.path().join("device/name")) else {
                    continue;
                };
                if power.is_none() && is_power_device(&name) {
                    power = open_evdev(&entry.file_name(), true).ok();
                } else if cover.is_none() && is_cover_device(&name) {
                    cover = open_evdev(&entry.file_name(), true).ok();
                }
            }
        }
        Self { power, cover }
    }

    pub fn power_fd(&self) -> i32 {
        self.power.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    pub fn cover_fd(&self) -> i32 {
        self.cover.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    pub fn fds(&self) -> [i32; 2] {
        [self.power_fd(), self.cover_fd()]
    }

    pub fn drop_power(&mut self) {
        self.power = None;
    }

    pub fn drop_cover(&mut self) {
        self.cover = None;
    }

    pub fn poll_events(&mut self) -> Vec<WakeEvent> {
        let mut out = Vec::new();
        if let Some(f) = self.power.as_mut()
            && let Err(e) = drain_evdev(f, &mut out)
        {
            eprintln!("Power key monitor stopped: {e}");
            self.power = None;
        }
        if let Some(f) = self.cover.as_mut()
            && let Err(e) = drain_evdev(f, &mut out)
        {
            eprintln!("Hall cover monitor stopped: {e}");
            self.cover = None;
        }
        out
    }
}

const SIZE: usize = std::mem::size_of::<libc::input_event>();

fn parse_raw_event(event: &[u8; SIZE]) -> (u16, u16, i32) {
    let [a, b, c, d, e, f, g, h] = event[SIZE - 8..] else {
        unreachable!()
    };
    (
        u16::from_ne_bytes([a, b]),
        u16::from_ne_bytes([c, d]),
        i32::from_ne_bytes([e, f, g, h]),
    )
}

fn decode_wake_event(kind: u16, code: u16, value: i32) -> Option<WakeEvent> {
    match (kind, code, value) {
        (1, 116, 1) => Some(WakeEvent::PowerPress), // EV_KEY, KEY_POWER, down
        (5, 0, 1) => Some(WakeEvent::CoverClosed),  // EV_SW, SW_LID, closed
        (5, 0, 0) => Some(WakeEvent::CoverOpened),  // EV_SW, SW_LID, opened
        _ => None,
    }
}

fn drain_evdev(input: &mut impl Read, out: &mut Vec<WakeEvent>) -> io::Result<()> {
    let mut event = [0u8; SIZE];
    for _ in 0..256 {
        match input.read(&mut event) {
            Ok(0) => break,
            Ok(n) if n == SIZE => {
                let (kind, code, value) = parse_raw_event(&event);
                if (kind, code) == (4, 3) {
                    return Err(io::Error::other("Wake input bus fault"));
                }
                if let Some(ev) = decode_wake_event(kind, code, value) {
                    out.push(ev);
                }
            }
            Ok(_) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short event")),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn wait_for_press(mut input: impl Read) -> io::Result<()> {
    let mut event = [0; SIZE];
    loop {
        input.read_exact(&mut event)?;
        match parse_raw_event(&event) {
            (1, 116, 1) => return Ok(()), // EV_KEY, KEY_POWER, down
            (0, 3, _) | (4, 3, _) => return Err(io::Error::other("Power key input interrupted")),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_event(kind: u16, code: u16, value: i32) -> Vec<u8> {
        let mut e = vec![0; SIZE - 8];
        e.extend(kind.to_ne_bytes());
        e.extend(code.to_ne_bytes());
        e.extend(value.to_ne_bytes());
        e
    }

    #[test]
    fn policy() {
        for mode in [Wake::Tap, Wake::Both, Wake::Power] {
            assert_eq!(Wake::from_setting(mode.setting()), mode);
        }
        assert!(!Wake::Power.accepts_tap());
        assert!(Wake::Both.accepts_tap() && Wake::Tap.accepts_tap());
        assert_eq!(Wake::from_setting("unknown"), Wake::Tap);
    }

    #[test]
    fn only_new_power_presses_wake() {
        let mut bytes = [
            raw_event(1, 116, 0),
            raw_event(1, 116, 2),
            raw_event(1, 30, 1),
            raw_event(0, 0, 0),
        ]
        .concat();
        assert!(wait_for_press(&bytes[..]).is_err());
        bytes.extend(raw_event(1, 116, 1));
        assert!(wait_for_press(&bytes[..]).is_ok());
        assert!(wait_for_press(&raw_event(4, 3, -5)[..]).is_err());
    }

    #[test]
    fn monitor_decodes_power_and_hall_cover_events() {
        let bytes = [
            raw_event(1, 116, 0), // release ignored
            raw_event(1, 116, 1), // power press
            raw_event(0, 3, 0),   // SYN_DROPPED ignored cleanly
            raw_event(5, 0, 1),   // SW_LID closed
            raw_event(0, 0, 0),   // SYN_REPORT ignored
            raw_event(5, 0, 0),   // SW_LID opened
        ]
        .concat();
        let mut cursor = &bytes[..];
        let mut out = Vec::new();
        drain_evdev(&mut cursor, &mut out).unwrap();
        assert_eq!(
            out,
            vec![
                WakeEvent::PowerPress,
                WakeEvent::CoverClosed,
                WakeEvent::CoverOpened,
            ]
        );
    }

    #[test]
    fn device_name_matching() {
        assert!(is_power_device("EY21 power key\n"));
        assert!(is_power_device("PW1 virtual power"));
        assert!(!is_power_device("EY21 cover"));
        assert!(is_cover_device("EY21 cover\n"));
        assert!(!is_cover_device("EY21 power key"));
    }
}
