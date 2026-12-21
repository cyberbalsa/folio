//! Screen sleep wake sources. The power-key file is open only in button modes.
use std::{
    fs::{self, File},
    io::{self, Read},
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

pub struct PowerKey(File);
fn power_key() -> io::Result<PowerKey> {
    for entry in fs::read_dir("/sys/class/input")?.flatten() {
        if entry.file_name().as_encoded_bytes().starts_with(b"event")
            && fs::read_to_string(entry.path().join("device/name"))
                .is_ok_and(|name| matches!(name.trim(), "EY21 power key" | "PW1 virtual power"))
        {
            return File::open(Path::new("/dev/input").join(entry.file_name())).map(PowerKey);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}
impl PowerKey {
    pub fn wait(self) -> io::Result<()> {
        wait_for_press(self.0)
    }
}
const SIZE: usize = std::mem::size_of::<libc::input_event>();
fn wait_for_press(mut input: impl Read) -> io::Result<()> {
    let mut event = [0; SIZE];
    loop {
        input.read_exact(&mut event)?;
        let [a, b, c, d, e, f, g, h] = event[SIZE - 8..] else {
            unreachable!()
        };
        match (
            u16::from_ne_bytes([a, b]),
            u16::from_ne_bytes([c, d]),
            i32::from_ne_bytes([e, f, g, h]),
        ) {
            (1, 116, 1) => return Ok(()), // EV_KEY, KEY_POWER, down
            (0, 3, _) | (4, 3, _) => return Err(io::Error::other("Power key input interrupted")),
            _ => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
        let event = |kind: u16, code: u16, value: i32| {
            let mut e = vec![0; SIZE - 8];
            e.extend(kind.to_ne_bytes());
            e.extend(code.to_ne_bytes());
            e.extend(value.to_ne_bytes());
            e
        };
        let mut bytes = [
            event(1, 116, 0),
            event(1, 116, 2),
            event(1, 30, 1),
            event(0, 0, 0),
        ]
        .concat();
        assert!(wait_for_press(&bytes[..]).is_err());
        bytes.extend(event(1, 116, 1));
        assert!(wait_for_press(&bytes[..]).is_ok());
        assert!(wait_for_press(&event(4, 3, -5)[..]).is_err());
    }
}
