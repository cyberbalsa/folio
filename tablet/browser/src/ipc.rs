//! Binary IPC protocol between trusted `folio-browser` and sandboxed `netsurf-folio`.
//!
//! Wire format (little-endian, 16-byte header + variable payload):
//! - byte 0:     `type: u8`
//! - byte 1:     `flags: u8`
//! - bytes 2..4: `reserved: u16`
//! - bytes 4..8: `a: i32`
//! - bytes 8..12: `b: i32`
//! - bytes 12..16: `len: u32` (maximum 65536 bytes)
//! - bytes 16..16+len: `payload`
use anyhow::{Result, bail, ensure};
use std::io::Read;
#[cfg(test)]
use std::io::Write;

pub const HEADER_LEN: usize = 16;
pub const MAX_PAYLOAD_LEN: usize = 65536;

// Commands (Parent -> Engine)
pub const CMD_NAVIGATE: u8 = 1;
pub const CMD_BACK: u8 = 2;
pub const CMD_FORWARD: u8 = 3;
pub const CMD_RELOAD: u8 = 4;
pub const CMD_STOP: u8 = 5;
pub const CMD_TAP: u8 = 6;
pub const CMD_SCROLL: u8 = 7;
pub const CMD_KEY: u8 = 8;
pub const CMD_ZOOM: u8 = 9;
pub const CMD_SET_JS: u8 = 10;
pub const CMD_RESIZE: u8 = 11;
pub const CMD_QUIT: u8 = 12;

// Events (Engine -> Parent)
pub const EVT_FRAME: u8 = 101;
pub const EVT_URL: u8 = 102;
pub const EVT_TITLE: u8 = 103;
pub const EVT_LOADING: u8 = 104;
pub const EVT_CAN_NAV: u8 = 105;
pub const EVT_TEXT_INPUT: u8 = 106;
pub const EVT_STATUS: u8 = 107;
pub const EVT_SANDBOX: u8 = 108;
pub const EVT_DL_START: u8 = 109;
pub const EVT_DL_DATA: u8 = 110;
pub const EVT_DL_DONE: u8 = 111;

pub const SANDBOX_BIT_SECCOMP: i32 = 1 << 0;
pub const SANDBOX_BIT_NON_ROOT: i32 = 1 << 1;
pub const SANDBOX_BIT_PID_NS: i32 = 1 << 2;

pub const MIN_ZOOM_PERCENT: i32 = 50;
pub const MAX_ZOOM_PERCENT: i32 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SpecialKey {
    Char = 0,
    Backspace = 1,
    Return = 2,
    Tab = 3,
    Left = 4,
    Right = 5,
    Up = 6,
    Down = 7,
    Delete = 8,
    Home = 9,
    End = 10,
    Escape = 11,
}

impl SpecialKey {
    #[cfg(test)]
    pub fn from_i32(value: i32) -> Result<Self> {
        match value {
            0 => Ok(Self::Char),
            1 => Ok(Self::Backspace),
            2 => Ok(Self::Return),
            3 => Ok(Self::Tab),
            4 => Ok(Self::Left),
            5 => Ok(Self::Right),
            6 => Ok(Self::Up),
            7 => Ok(Self::Down),
            8 => Ok(Self::Delete),
            9 => Ok(Self::Home),
            10 => Ok(Self::End),
            11 => Ok(Self::Escape),
            other => bail!("invalid special key code: {other}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyRect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl DirtyRect {
    #[cfg(test)]
    pub const fn pack(self) -> (i32, i32) {
        let a = ((self.x as u32) << 16) | (self.y as u32);
        let b = ((self.w as u32) << 16) | (self.h as u32);
        (a as i32, b as i32)
    }

    pub const fn unpack(a: i32, b: i32) -> Self {
        let au = a as u32;
        let bu = b as u32;
        Self {
            x: (au >> 16) as u16,
            y: (au & 0xffff) as u16,
            w: (bu >> 16) as u16,
            h: (bu & 0xffff) as u16,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineSandboxFlags {
    pub seccomp_active: bool,
    pub non_root_uid: bool,
    pub pid_ns_isolated: bool,
}

impl EngineSandboxFlags {
    pub const fn from_bits(bits: i32) -> Self {
        Self {
            seccomp_active: (bits & SANDBOX_BIT_SECCOMP) != 0,
            non_root_uid: (bits & SANDBOX_BIT_NON_ROOT) != 0,
            pid_ns_isolated: (bits & SANDBOX_BIT_PID_NS) != 0,
        }
    }

    #[cfg(test)]
    pub const fn to_bits(self) -> i32 {
        let mut bits = 0;
        if self.seccomp_active {
            bits |= SANDBOX_BIT_SECCOMP;
        }
        if self.non_root_uid {
            bits |= SANDBOX_BIT_NON_ROOT;
        }
        if self.pid_ns_isolated {
            bits |= SANDBOX_BIT_PID_NS;
        }
        bits
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawFrame {
    pub msg_type: u8,
    pub flags: u8,
    pub reserved: u16,
    pub a: i32,
    pub b: i32,
    pub payload: Vec<u8>,
}

impl RawFrame {
    pub fn new(msg_type: u8, a: i32, b: i32, payload: Vec<u8>) -> Result<Self> {
        ensure!(
            payload.len() <= MAX_PAYLOAD_LEN,
            "IPC payload length {} exceeds limit {MAX_PAYLOAD_LEN}",
            payload.len()
        );
        Ok(Self {
            msg_type,
            flags: 0,
            reserved: 0,
            a,
            b,
            payload,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(
            self.payload.len() <= MAX_PAYLOAD_LEN,
            "IPC payload length {} exceeds limit {MAX_PAYLOAD_LEN}",
            self.payload.len()
        );
        let mut buf = Vec::with_capacity(HEADER_LEN + self.payload.len());
        buf.push(self.msg_type);
        buf.push(self.flags);
        buf.extend_from_slice(&self.reserved.to_le_bytes());
        buf.extend_from_slice(&self.a.to_le_bytes());
        buf.extend_from_slice(&self.b.to_le_bytes());
        buf.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(&self.payload);
        Ok(buf)
    }

    #[cfg(test)]
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<()> {
        let encoded = self.encode()?;
        writer.write_all(&encoded)?;
        Ok(())
    }

    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self> {
        let mut hdr = [0u8; HEADER_LEN];
        reader.read_exact(&mut hdr)?;
        let (msg_type, flags, reserved, a, b, len) = parse_header(&hdr)?;
        let mut payload = vec![0u8; len];
        if len > 0 {
            reader.read_exact(&mut payload)?;
        }
        Ok(Self {
            msg_type,
            flags,
            reserved,
            a,
            b,
            payload,
        })
    }

    #[cfg(test)]
    pub fn decode_slice(buf: &[u8]) -> Result<(Self, usize)> {
        ensure!(
            buf.len() >= HEADER_LEN,
            "truncated IPC header: {} bytes",
            buf.len()
        );
        let hdr: [u8; HEADER_LEN] = buf[..HEADER_LEN].try_into()?;
        let (msg_type, flags, reserved, a, b, len) = parse_header(&hdr)?;
        let total = HEADER_LEN + len;
        ensure!(
            buf.len() >= total,
            "truncated IPC payload: have {}, need {total}",
            buf.len()
        );
        Ok((
            Self {
                msg_type,
                flags,
                reserved,
                a,
                b,
                payload: buf[HEADER_LEN..total].to_vec(),
            },
            total,
        ))
    }
}

fn parse_header(hdr: &[u8; HEADER_LEN]) -> Result<(u8, u8, u16, i32, i32, usize)> {
    let msg_type = hdr[0];
    let flags = hdr[1];
    let reserved = u16::from_le_bytes([hdr[2], hdr[3]]);
    let a = i32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let b = i32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let len = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    ensure!(
        len <= MAX_PAYLOAD_LEN,
        "IPC frame payload length {len} exceeds maximum {MAX_PAYLOAD_LEN}"
    );
    Ok((msg_type, flags, reserved, a, b, len))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineCommand {
    Navigate(String),
    Back,
    Forward,
    Reload,
    Stop,
    Tap { x: i32, y: i32 },
    Scroll { dx: i32, dy: i32 },
    Key { ucs4: u32, special: SpecialKey },
    Zoom(i32),
    SetJs(bool),
    Resize { width: i32, height: i32 },
    Quit,
}

impl EngineCommand {
    pub fn to_frame(&self) -> Result<RawFrame> {
        match self {
            Self::Navigate(url) => RawFrame::new(CMD_NAVIGATE, 0, 0, url.as_bytes().to_vec()),
            Self::Back => RawFrame::new(CMD_BACK, 0, 0, Vec::new()),
            Self::Forward => RawFrame::new(CMD_FORWARD, 0, 0, Vec::new()),
            Self::Reload => RawFrame::new(CMD_RELOAD, 0, 0, Vec::new()),
            Self::Stop => RawFrame::new(CMD_STOP, 0, 0, Vec::new()),
            Self::Tap { x, y } => RawFrame::new(CMD_TAP, *x, *y, Vec::new()),
            Self::Scroll { dx, dy } => RawFrame::new(CMD_SCROLL, *dx, *dy, Vec::new()),
            Self::Key { ucs4, special } => {
                RawFrame::new(CMD_KEY, *ucs4 as i32, *special as i32, Vec::new())
            }
            Self::Zoom(pct) => RawFrame::new(
                CMD_ZOOM,
                (*pct).clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT),
                0,
                Vec::new(),
            ),
            Self::SetJs(enabled) => RawFrame::new(CMD_SET_JS, i32::from(*enabled), 0, Vec::new()),
            Self::Resize { width, height } => {
                RawFrame::new(CMD_RESIZE, *width, *height, Vec::new())
            }
            Self::Quit => RawFrame::new(CMD_QUIT, 0, 0, Vec::new()),
        }
    }

    #[cfg(test)]
    pub fn from_frame(frame: RawFrame) -> Result<Self> {
        match frame.msg_type {
            CMD_NAVIGATE => Ok(Self::Navigate(
                String::from_utf8(frame.payload).map_err(|e| anyhow::anyhow!("utf8 url: {e}"))?,
            )),
            CMD_BACK => Ok(Self::Back),
            CMD_FORWARD => Ok(Self::Forward),
            CMD_RELOAD => Ok(Self::Reload),
            CMD_STOP => Ok(Self::Stop),
            CMD_TAP => Ok(Self::Tap {
                x: frame.a,
                y: frame.b,
            }),
            CMD_SCROLL => Ok(Self::Scroll {
                dx: frame.a,
                dy: frame.b,
            }),
            CMD_KEY => Ok(Self::Key {
                ucs4: frame.a as u32,
                special: SpecialKey::from_i32(frame.b)?,
            }),
            CMD_ZOOM => Ok(Self::Zoom(
                frame.a.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT),
            )),
            CMD_SET_JS => Ok(Self::SetJs(frame.a != 0)),
            CMD_RESIZE => Ok(Self::Resize {
                width: frame.a,
                height: frame.b,
            }),
            CMD_QUIT => Ok(Self::Quit),
            other => bail!("unknown command type: {other}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineEvent {
    Frame(DirtyRect),
    Url(String),
    Title(String),
    Loading(bool),
    CanNav {
        can_back: bool,
        can_fwd: bool,
    },
    TextInput(bool),
    Status(String),
    Sandbox(EngineSandboxFlags),
    DlStart {
        id: i32,
        total_bytes: u64,
        filename: String,
    },
    DlData {
        id: i32,
        data: Vec<u8>,
    },
    DlDone {
        id: i32,
        ok: bool,
        error: String,
    },
}

impl EngineEvent {
    pub fn from_frame(frame: RawFrame) -> Result<Self> {
        match frame.msg_type {
            EVT_FRAME => Ok(Self::Frame(DirtyRect::unpack(frame.a, frame.b))),
            EVT_URL => Ok(Self::Url(
                String::from_utf8_lossy(&frame.payload).into_owned(),
            )),
            EVT_TITLE => Ok(Self::Title(
                String::from_utf8_lossy(&frame.payload).into_owned(),
            )),
            EVT_LOADING => Ok(Self::Loading(frame.a != 0)),
            EVT_CAN_NAV => Ok(Self::CanNav {
                can_back: frame.a != 0,
                can_fwd: frame.b != 0,
            }),
            EVT_TEXT_INPUT => Ok(Self::TextInput(frame.a != 0)),
            EVT_STATUS => Ok(Self::Status(
                String::from_utf8_lossy(&frame.payload).into_owned(),
            )),
            EVT_SANDBOX => Ok(Self::Sandbox(EngineSandboxFlags::from_bits(frame.a))),
            EVT_DL_START => Ok(Self::DlStart {
                id: frame.a,
                total_bytes: u64::try_from(frame.b).unwrap_or(0),
                filename: String::from_utf8_lossy(&frame.payload).into_owned(),
            }),
            EVT_DL_DATA => Ok(Self::DlData {
                id: frame.a,
                data: frame.payload,
            }),
            EVT_DL_DONE => Ok(Self::DlDone {
                id: frame.a,
                ok: frame.b == 0,
                error: String::from_utf8_lossy(&frame.payload).into_owned(),
            }),
            other => bail!("unknown event type: {other}"),
        }
    }

    #[cfg(test)]
    pub fn to_frame(&self) -> Result<RawFrame> {
        match self {
            Self::Frame(rect) => {
                let (a, b) = rect.pack();
                RawFrame::new(EVT_FRAME, a, b, Vec::new())
            }
            Self::Url(u) => RawFrame::new(EVT_URL, 0, 0, u.as_bytes().to_vec()),
            Self::Title(t) => RawFrame::new(EVT_TITLE, 0, 0, t.as_bytes().to_vec()),
            Self::Loading(v) => RawFrame::new(EVT_LOADING, i32::from(*v), 0, Vec::new()),
            Self::CanNav { can_back, can_fwd } => RawFrame::new(
                EVT_CAN_NAV,
                i32::from(*can_back),
                i32::from(*can_fwd),
                Vec::new(),
            ),
            Self::TextInput(v) => RawFrame::new(EVT_TEXT_INPUT, i32::from(*v), 0, Vec::new()),
            Self::Status(s) => RawFrame::new(EVT_STATUS, 0, 0, s.as_bytes().to_vec()),
            Self::Sandbox(flags) => RawFrame::new(EVT_SANDBOX, flags.to_bits(), 0, Vec::new()),
            Self::DlStart {
                id,
                total_bytes,
                filename,
            } => RawFrame::new(
                EVT_DL_START,
                *id,
                (*total_bytes).min(i32::MAX as u64) as i32,
                filename.as_bytes().to_vec(),
            ),
            Self::DlData { id, data } => RawFrame::new(EVT_DL_DATA, *id, 0, data.clone()),
            Self::DlDone { id, ok, error } => {
                RawFrame::new(EVT_DL_DONE, *id, i32::from(!*ok), error.as_bytes().to_vec())
            }
        }
    }
}

/// Percent-encodes a search query for `application/x-www-form-urlencoded` (`?q=...`).
pub fn percent_encode_query(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() + 16);
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            other => {
                out.push('%');
                out.push(HEX[(other >> 4) as usize] as char);
                out.push(HEX[(other & 0x0f) as usize] as char);
            }
        }
    }
    out
}

fn is_valid_scheme_name(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn starts_with_port(after_colon: &str) -> bool {
    let port_end = after_colon
        .find(['/', '?', '#'])
        .unwrap_or(after_colon.len());
    let port = &after_colon[..port_end];
    !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit())
}

fn looks_like_bare_host(input: &str) -> bool {
    if input.chars().any(char::is_whitespace) {
        return false;
    }
    let authority = input.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = match authority.split_once(':') {
        Some((h, rest)) => {
            if !starts_with_port(rest) {
                return false;
            }
            h
        }
        None => authority,
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    let mut label_count = 0usize;
    let mut last_label = "";
    for label in host.split('.') {
        if label.is_empty() || label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
        label_count += 1;
        last_label = label;
    }
    if label_count < 2 {
        return false;
    }
    // Accept IPv4 addresses (4 numeric labels) or domain names whose TLD is >= 2 alpha chars.
    let all_numeric = host
        .split('.')
        .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()));
    if all_numeric {
        return label_count == 4 && host.split('.').all(|l| l.parse::<u8>().is_ok());
    }
    last_label.len() >= 2 && last_label.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Normalizes user input from the URL / search bar into a safe navigable URL.
///
/// - Accepts `http://`, `https://`, `about:home`, and `about:blank`.
/// - Rejects `file://`, `javascript:`, `data:`, and all other non-HTTP schemes.
/// - Converts bare domains (`en.wikipedia.org`, `news.ycombinator.com/newest`) to `https://...`.
/// - Converts plain search queries into DuckDuckGo Lite search URLs.
pub fn normalize_url(input: &str) -> Result<String> {
    let trimmed = input.trim();
    ensure!(!trimmed.is_empty(), "Enter a web address or search term");
    ensure!(
        !trimmed.chars().any(char::is_control),
        "URL contains invalid control characters"
    );

    if trimmed.eq_ignore_ascii_case("about:home") {
        return Ok("about:home".to_string());
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".to_string());
    }

    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if lower != "http" && lower != "https" {
            bail!("Blocked URL scheme: {lower}://");
        }
        ensure!(
            !trimmed.chars().any(char::is_whitespace),
            "URL cannot contain spaces"
        );
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        ensure!(!host.is_empty(), "URL is missing a hostname");
        return Ok(format!("{lower}://{rest}"));
    }

    // Reject explicit non-HTTP schemes such as `javascript:`, `file:/etc/passwd`, `data:`, `about:config`.
    let before_delim = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
    if let Some((prefix, after_colon)) = before_delim.split_once(':')
        && is_valid_scheme_name(prefix)
        && !starts_with_port(after_colon)
    {
        bail!("Blocked URL scheme: {}:", prefix.to_ascii_lowercase());
    }

    if looks_like_bare_host(trimmed) {
        return Ok(format!("https://{trimmed}"));
    }

    let query = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(format!(
        "https://lite.duckduckgo.com/lite/?q={}",
        percent_encode_query(&query)
    ))
}

/// Converts a dirty rectangle from an RGBX8888 framebuffer into an L8 grayscale buffer
/// using fast integer luminance `(77 * R + 150 * G + 29 * B) >> 8`.
pub fn rgbx_rect_to_l8(
    src_rgbx: &[u8],
    dst_l8: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    rect: DirtyRect,
) {
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let expected_src = fb_w.saturating_mul(fb_h).saturating_mul(4);
    let expected_dst = fb_w.saturating_mul(fb_h);
    if src_rgbx.len() < expected_src || dst_l8.len() < expected_dst {
        return;
    }

    let (x0, y0, x1, y1) = if rect.w == 0 || rect.h == 0 {
        (0, 0, fb_w, fb_h)
    } else {
        let rx0 = usize::from(rect.x).min(fb_w);
        let ry0 = usize::from(rect.y).min(fb_h);
        let rx1 = rx0.saturating_add(usize::from(rect.w)).min(fb_w);
        let ry1 = ry0.saturating_add(usize::from(rect.h)).min(fb_h);
        (rx0, ry0, rx1, ry1)
    };

    for y in y0..y1 {
        let dst_row = y * fb_w;
        let src_row = dst_row * 4;
        for x in x0..x1 {
            let si = src_row + x * 4;
            let r = u32::from(src_rgbx[si]);
            let g = u32::from(src_rgbx[si + 1]);
            let b = u32::from(src_rgbx[si + 2]);
            dst_l8[dst_row + x] = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn command_framing_round_trips_all_variants() {
        let cmds = vec![
            EngineCommand::Navigate("https://en.m.wikipedia.org/wiki/E_Ink".into()),
            EngineCommand::Back,
            EngineCommand::Forward,
            EngineCommand::Reload,
            EngineCommand::Stop,
            EngineCommand::Tap { x: 123, y: 456 },
            EngineCommand::Scroll { dx: -10, dy: 640 },
            EngineCommand::Key {
                ucs4: 'é' as u32,
                special: SpecialKey::Char,
            },
            EngineCommand::Key {
                ucs4: 0,
                special: SpecialKey::Backspace,
            },
            EngineCommand::Key {
                ucs4: 0,
                special: SpecialKey::Escape,
            },
            EngineCommand::Zoom(130),
            EngineCommand::SetJs(true),
            EngineCommand::SetJs(false),
            EngineCommand::Resize {
                width: 758,
                height: 780,
            },
            EngineCommand::Quit,
        ];

        for cmd in cmds {
            let frame = cmd.to_frame().unwrap();
            let bytes = frame.encode().unwrap();
            assert_eq!(bytes.len(), HEADER_LEN + frame.payload.len());

            let (decoded, consumed) = RawFrame::decode_slice(&bytes).unwrap();
            assert_eq!(consumed, bytes.len());
            assert_eq!(EngineCommand::from_frame(decoded).unwrap(), cmd);

            let mut cur = Cursor::new(&bytes);
            let stream_frame = RawFrame::read_from(&mut cur).unwrap();
            assert_eq!(EngineCommand::from_frame(stream_frame).unwrap(), cmd);

            let mut written = Vec::new();
            frame.write_to(&mut written).unwrap();
            assert_eq!(written, bytes);
        }
    }

    #[test]
    fn event_framing_round_trips_including_downloads_and_sandbox() {
        let events = vec![
            EngineEvent::Frame(DirtyRect {
                x: 12,
                y: 34,
                w: 746,
                h: 512,
            }),
            EngineEvent::Url("https://news.ycombinator.com".into()),
            EngineEvent::Title("Hacker News".into()),
            EngineEvent::Loading(true),
            EngineEvent::CanNav {
                can_back: true,
                can_fwd: false,
            },
            EngineEvent::TextInput(true),
            EngineEvent::Status("Connected".into()),
            EngineEvent::Sandbox(EngineSandboxFlags {
                seccomp_active: true,
                non_root_uid: true,
                pid_ns_isolated: true,
            }),
            EngineEvent::DlStart {
                id: 7,
                total_bytes: 524_288,
                filename: "book.epub".into(),
            },
            EngineEvent::DlData {
                id: 7,
                data: vec![0x50, 0x4b, 0x03, 0x04, 0xff],
            },
            EngineEvent::DlDone {
                id: 7,
                ok: true,
                error: String::new(),
            },
            EngineEvent::DlDone {
                id: 8,
                ok: false,
                error: "connection reset".into(),
            },
        ];

        for evt in events {
            let frame = evt.to_frame().unwrap();
            let bytes = frame.encode().unwrap();
            let (decoded, consumed) = RawFrame::decode_slice(&bytes).unwrap();
            assert_eq!(consumed, bytes.len());
            assert_eq!(EngineEvent::from_frame(decoded).unwrap(), evt);
        }
    }

    #[test]
    fn rejects_truncated_oversized_and_unknown_frames() {
        // Truncated header
        assert!(RawFrame::decode_slice(&[1, 0, 0, 0]).is_err());

        // Oversized payload in header (> 65536)
        let mut bad_len = [0u8; HEADER_LEN];
        bad_len[0] = CMD_NAVIGATE;
        bad_len[12..16].copy_from_slice(&((MAX_PAYLOAD_LEN as u32) + 1).to_le_bytes());
        assert!(RawFrame::decode_slice(&bad_len).is_err());
        let mut cur = Cursor::new(&bad_len);
        assert!(RawFrame::read_from(&mut cur).is_err());

        // Oversized payload on construction
        assert!(RawFrame::new(CMD_NAVIGATE, 0, 0, vec![b'a'; MAX_PAYLOAD_LEN + 1]).is_err());

        // Truncated payload
        let mut trunc = [0u8; HEADER_LEN + 3];
        trunc[0] = EVT_URL;
        trunc[12..16].copy_from_slice(&10u32.to_le_bytes());
        assert!(RawFrame::decode_slice(&trunc).is_err());

        // Unknown command / event
        let unknown = RawFrame::new(250, 0, 0, Vec::new()).unwrap();
        assert!(EngineCommand::from_frame(unknown.clone()).is_err());
        assert!(EngineEvent::from_frame(unknown).is_err());
    }

    #[test]
    fn normalize_url_handles_schemes_domains_and_searches() {
        assert_eq!(
            normalize_url("https://en.wikipedia.org").unwrap(),
            "https://en.wikipedia.org"
        );
        assert_eq!(
            normalize_url("HTTP://frogfind.com/read.php?a=1").unwrap(),
            "http://frogfind.com/read.php?a=1"
        );
        assert_eq!(normalize_url("about:home").unwrap(), "about:home");
        assert_eq!(normalize_url("ABOUT:BLANK").unwrap(), "about:blank");
        assert_eq!(
            normalize_url("en.wikipedia.org").unwrap(),
            "https://en.wikipedia.org"
        );
        assert_eq!(
            normalize_url("news.ycombinator.com/newest").unwrap(),
            "https://news.ycombinator.com/newest"
        );
        assert_eq!(
            normalize_url("localhost:8080/test").unwrap(),
            "https://localhost:8080/test"
        );
        assert_eq!(
            normalize_url("kindle paperwhite").unwrap(),
            "https://lite.duckduckgo.com/lite/?q=kindle+paperwhite"
        );
        assert_eq!(
            normalize_url("c++ & rust").unwrap(),
            "https://lite.duckduckgo.com/lite/?q=c%2B%2B+%26+rust"
        );
        assert_eq!(
            normalize_url("weather").unwrap(),
            "https://lite.duckduckgo.com/lite/?q=weather"
        );

        // Dangerous or invalid inputs rejected
        for bad in [
            "",
            "   ",
            "file:///etc/passwd",
            "file:/etc/shadow",
            "javascript:alert(1)",
            "JAVASCRIPT:void(0)",
            "data:text/html,<h1>hi</h1>",
            "about:config",
            "ftp://example.com/file",
            "https://example.com\nX-Inject: 1",
            "https://",
        ] {
            assert!(normalize_url(bad).is_err(), "should reject: {bad}");
        }
    }

    #[test]
    fn rgbx_rect_to_l8_converts_clamped_dirty_region() {
        // 4x2 framebuffer: pure red, green, blue, white in row 0; black in row 1
        let mut src = vec![0u8; 4 * 2 * 4];
        src[0..4].copy_from_slice(&[255, 0, 0, 255]); // R -> (77*255)>>8 = 76
        src[4..8].copy_from_slice(&[0, 255, 0, 255]); // G -> (150*255)>>8 = 149
        src[8..12].copy_from_slice(&[0, 0, 255, 255]); // B -> (29*255)>>8 = 28
        src[12..16].copy_from_slice(&[255, 255, 255, 255]); // W -> (256*255)>>8 = 255

        let mut dst = vec![128u8; 4 * 2];
        // Partial rect covering only columns 1..3 of row 0 (with out-of-bounds width clamped)
        rgbx_rect_to_l8(
            &src,
            &mut dst,
            4,
            2,
            DirtyRect {
                x: 1,
                y: 0,
                w: 2,
                h: 1,
            },
        );
        assert_eq!(dst[0], 128);
        assert_eq!(dst[1], 149);
        assert_eq!(dst[2], 28);
        assert_eq!(dst[3], 128);
        assert_eq!(dst[4], 128);

        // Full refresh when w == 0 || h == 0
        rgbx_rect_to_l8(&src, &mut dst, 4, 2, DirtyRect::default());
        assert_eq!(dst, vec![76, 149, 28, 255, 0, 0, 0, 0]);
    }
}
