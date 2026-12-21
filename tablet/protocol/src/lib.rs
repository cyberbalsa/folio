//! Local protocol v1. Only session controls use this socket. Ordinary clients use Wayland.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{os::unix::net::UnixDatagram, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct KeyCode(u16);
impl TryFrom<u16> for KeyCode {
    type Error = &'static str;
    fn try_from(code: u16) -> Result<Self, Self::Error> {
        if (1..=127).contains(&code) {
            Ok(Self(code))
        } else {
            Err("expected a keyboard key")
        }
    }
}
impl From<KeyCode> for u16 {
    fn from(value: KeyCode) -> Self {
        value.0
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "[u16;2]", into = "[u16;2]")]
pub struct Point(u16, u16);
impl Point {
    pub fn xy(self) -> (i32, i32) {
        (self.0.into(), self.1.into())
    }
}
impl TryFrom<[u16; 2]> for Point {
    type Error = &'static str;
    fn try_from([x, y]: [u16; 2]) -> Result<Self, Self::Error> {
        if x < 758 && y < 1024 {
            Ok(Self(x, y))
        } else {
            Err("point outside display")
        }
    }
}
impl From<Point> for [u16; 2] {
    fn from(p: Point) -> Self {
        [p.0, p.1]
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Back,
    Home,
    Next,
    Close,
    ToggleKeys,
    Input(bool),
    Clean,
    Sleep,
    Timeout,
    Status,
    Fullscreen(bool),
    Key {
        code: KeyCode,
        shift: bool,
        ctrl: bool,
        alt: bool,
    },
    Tap(Point),
    Capture,
}
pub fn socket() -> Result<PathBuf> {
    Ok(folio_core::runtime()?.join("control-v1"))
}
pub fn decode(data: &[u8]) -> Result<Command> {
    ensure!(data.len() <= 256, "oversized command");
    Ok(serde_json::from_slice(data)?)
}
pub fn send(command: &Command) -> Result<()> {
    let msg = serde_json::to_vec(command)?;
    UnixDatagram::unbound()?.send_to(&msg, socket()?)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_wire_data() {
        assert_eq!(
            decode(br#"{"tap":[757,1023]}"#).unwrap(),
            Command::Tap(Point(757, 1023))
        );
        assert!(decode(br#"{"tap":[758,0]}"#).is_err());
        assert!(decode(br#"{"key":{"code":0,"shift":false,"ctrl":false,"alt":true}}"#).is_err());
        assert!(decode(&[b' '; 257]).is_err());
    }
}
