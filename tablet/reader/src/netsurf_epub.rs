//! Sandboxed offline NetSurf (`netsurf-folio`) rendering engine for EPUB books.
//!
//! Architecture:
//! - Safe EPUB ZIP unpacker extracts book XHTML/CSS/images/fonts into `/tmp/folio-reader-epub`
//!   with strict ZIP-slip / symlink / size caps and injects `.folio-reader.css` reflecting
//!   current [`ReaderPrefs`].
//! - Unprivileged `netsurf-folio` worker runs inside multi-layer isolation:
//!   - `FOLIO_OFFLINE=1` (Seccomp-BPF blocks `AF_INET` & `AF_INET6` -> zero network access)
//!   - `FOLIO_JS=0` (JavaScript disabled)
//!   - `FOLIO_LOCAL_ROOT=/tmp/folio-reader-epub`
//!   - `unshare(CLONE_NEWPID | CLONE_NEWIPC | CLONE_NEWUTS)` + shim fork (PID 1 isolated)
//!   - `UID/GID 65534:65534` (`nobody`) + `setgroups(0, NULL)`
//!   - `RLIMIT_AS=144 MiB`, `RLIMIT_FSIZE=16 MiB`, `RLIMIT_NOFILE=64`, `RLIMIT_CORE=0`
//!   - `PR_SET_DUMPABLE=0`, `PR_SET_NO_NEW_PRIVS=1`
//!   - Linux Landlock LSM: read-only system libs/fonts/netsurf resources + `/tmp/folio-reader-epub`,
//!     read-write ONLY `/tmp/folio-reader-cache` (`0700 65534:65534`). Zero access to
//!     `/mnt/kindle-*`, `/run`, `/root`, or `/etc/wpa_supplicant*`.
//! - Renders RGBX8888 into a shared `memfd` framebuffer and converts to L8 grayscale using
//!   fast integer luminance `(77 * R + 150 * G + 29 * B) >> 8`.

use crate::model::{FontFamily, LineSpacing, ReaderPrefs, TextAlign};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    ffi::CString,
    fs,
    io::{self, Read},
    mem,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{ffi::OsStrExt, fs::PermissionsExt},
    },
    path::{Component, Path, PathBuf},
    ptr, slice, thread,
    time::Duration,
};

pub const DEFAULT_ENGINE_BIN: &str = "/usr/lib/folio/netsurf-folio";
pub const DEFAULT_EPUB_DIR: &str = "/tmp/folio-reader-epub";
pub const DEFAULT_CACHE_DIR: &str = "/tmp/folio-reader-cache";
pub const READER_CSS_FILENAME: &str = ".folio-reader.css";

pub const MAX_SINGLE_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_TOTAL_UNPACK_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_ZIP_ENTRIES: usize = 4096;

pub const FB_MAX_W: usize = 758;
pub const FB_MAX_H: usize = 1024;
pub const FB_BPP: usize = 4;
pub const FB_BYTE_LEN: usize = FB_MAX_W * FB_MAX_H * FB_BPP;

pub const RLIMIT_AS_BYTES: libc::rlim_t = 144 * 1024 * 1024;
pub const RLIMIT_FSIZE_BYTES: libc::rlim_t = 16 * 1024 * 1024;
pub const RLIMIT_NOFILE_COUNT: libc::rlim_t = 64;
pub const RLIMIT_CORE_BYTES: libc::rlim_t = 0;

pub const NOBODY_UID: libc::uid_t = 65534;
pub const NOBODY_GID: libc::gid_t = 65534;

// Binary IPC protocol constants (16-byte LE header + payload <= 65536 bytes)
pub const HEADER_LEN: usize = 16;
pub const MAX_PAYLOAD_LEN: usize = 65536;

pub const CMD_NAVIGATE: u8 = 1;
pub const CMD_RELOAD: u8 = 4;
pub const CMD_STOP: u8 = 5;
pub const CMD_TAP: u8 = 6;
pub const CMD_SCROLL: u8 = 7;
pub const CMD_ZOOM: u8 = 9;
pub const CMD_RESIZE: u8 = 11;
pub const CMD_QUIT: u8 = 12;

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

// Linux Landlock syscall numbers are identical on ARM EABI (32-bit) and x86_64.
pub const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
pub const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
pub const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

pub const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;
pub const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

pub const LANDLOCK_ACCESS_FS_EXECUTE: u64 = 1 << 0;
pub const LANDLOCK_ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
pub const LANDLOCK_ACCESS_FS_READ_FILE: u64 = 1 << 2;
pub const LANDLOCK_ACCESS_FS_READ_DIR: u64 = 1 << 3;
pub const LANDLOCK_ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
pub const LANDLOCK_ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
pub const LANDLOCK_ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
pub const LANDLOCK_ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
pub const LANDLOCK_ACCESS_FS_MAKE_REG: u64 = 1 << 8;
pub const LANDLOCK_ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
pub const LANDLOCK_ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
pub const LANDLOCK_ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
pub const LANDLOCK_ACCESS_FS_MAKE_SYM: u64 = 1 << 12;
pub const LANDLOCK_ACCESS_FS_REFER: u64 = 1 << 13;
pub const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14;
pub const LANDLOCK_ACCESS_FS_IOCTL_DEV: u64 = 1 << 15;

const PR_ARG_ZERO: libc::c_ulong = 0;
const PR_ARG_ONE: libc::c_ulong = 1;

const SETUP_TAG_FLAGS: u8 = 0;
const SETUP_TAG_EXEC_ERR: u8 = 1;

const SETUP_BIT_PID_NS: u8 = 1 << 0;
const SETUP_BIT_NON_ROOT: u8 = 1 << 1;
const SETUP_BIT_LANDLOCK: u8 = 1 << 2;
const SETUP_BIT_RLIMITS: u8 = 1 << 3;
const SETUP_BIT_NO_NEW_PRIVS: u8 = 1 << 4;

/// Kernel `struct landlock_ruleset_attr` (8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LandlockRulesetAttr {
    pub handled_access_fs: u64,
}

/// Kernel `struct landlock_path_beneath_attr` (12 bytes, packed per `<linux/landlock.h>`).
#[repr(C, packed)]
#[derive(Clone, Copy, Debug)]
pub struct LandlockPathBeneathAttr {
    pub allowed_access: u64,
    pub parent_fd: libc::c_int,
}

/// Returns the `handled_access_fs` mask supported by the running kernel's Landlock ABI.
pub const fn landlock_handled_access_fs(abi_version: i32) -> u64 {
    if abi_version <= 0 {
        return 0;
    }
    let mut mask = LANDLOCK_ACCESS_FS_EXECUTE
        | LANDLOCK_ACCESS_FS_WRITE_FILE
        | LANDLOCK_ACCESS_FS_READ_FILE
        | LANDLOCK_ACCESS_FS_READ_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_FILE
        | LANDLOCK_ACCESS_FS_MAKE_CHAR
        | LANDLOCK_ACCESS_FS_MAKE_DIR
        | LANDLOCK_ACCESS_FS_MAKE_REG
        | LANDLOCK_ACCESS_FS_MAKE_SOCK
        | LANDLOCK_ACCESS_FS_MAKE_FIFO
        | LANDLOCK_ACCESS_FS_MAKE_BLOCK
        | LANDLOCK_ACCESS_FS_MAKE_SYM;
    if abi_version >= 2 {
        mask |= LANDLOCK_ACCESS_FS_REFER;
    }
    if abi_version >= 3 {
        mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
    }
    if abi_version >= 5 {
        mask |= LANDLOCK_ACCESS_FS_IOCTL_DEV;
    }
    mask
}

/// Read-only access mask for a Landlock rule (directory vs regular file/device).
pub const fn landlock_ro_mask(handled: u64, is_dir: bool, allow_null_write: bool) -> u64 {
    if is_dir {
        (LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_READ_DIR)
            & handled
    } else if allow_null_write {
        (LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_WRITE_FILE) & handled
    } else {
        LANDLOCK_ACCESS_FS_READ_FILE & handled
    }
}

/// Read-write access mask for `/tmp/folio-reader-cache` (excludes execute and device/socket creation).
pub const fn landlock_rw_cache_mask(handled: u64) -> u64 {
    (LANDLOCK_ACCESS_FS_READ_FILE
        | LANDLOCK_ACCESS_FS_WRITE_FILE
        | LANDLOCK_ACCESS_FS_READ_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_FILE
        | LANDLOCK_ACCESS_FS_MAKE_DIR
        | LANDLOCK_ACCESS_FS_MAKE_REG
        | LANDLOCK_ACCESS_FS_MAKE_SYM
        | LANDLOCK_ACCESS_FS_REFER
        | LANDLOCK_ACCESS_FS_TRUNCATE)
        & handled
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

#[allow(dead_code)]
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

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParentSandboxStatus {
    pub pid_ns: bool,
    pub non_root: bool,
    pub landlock: bool,
    pub rlimits: bool,
    pub no_new_privs: bool,
}

impl ParentSandboxStatus {
    pub const fn from_setup_bits(bits: u8) -> Self {
        Self {
            pid_ns: (bits & SETUP_BIT_PID_NS) != 0,
            non_root: (bits & SETUP_BIT_NON_ROOT) != 0,
            landlock: (bits & SETUP_BIT_LANDLOCK) != 0,
            rlimits: (bits & SETUP_BIT_RLIMITS) != 0,
            no_new_privs: (bits & SETUP_BIT_NO_NEW_PRIVS) != 0,
        }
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
    Reload,
    #[allow(dead_code)]
    Stop,
    Tap {
        x: i32,
        y: i32,
    },
    Scroll {
        dx: i32,
        dy: i32,
    },
    Zoom(i32),
    Resize {
        width: i32,
        height: i32,
    },
    Quit,
}

impl EngineCommand {
    pub fn to_frame(&self) -> Result<RawFrame> {
        match self {
            Self::Navigate(url) => RawFrame::new(CMD_NAVIGATE, 0, 0, url.as_bytes().to_vec()),
            Self::Reload => RawFrame::new(CMD_RELOAD, 0, 0, Vec::new()),
            Self::Stop => RawFrame::new(CMD_STOP, 0, 0, Vec::new()),
            Self::Tap { x, y } => RawFrame::new(CMD_TAP, *x, *y, Vec::new()),
            Self::Scroll { dx, dy } => RawFrame::new(CMD_SCROLL, *dx, *dy, Vec::new()),
            Self::Zoom(pct) => RawFrame::new(
                CMD_ZOOM,
                (*pct).clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT),
                0,
                Vec::new(),
            ),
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
            CMD_ZOOM => Ok(Self::Zoom(
                frame.a.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT),
            )),
            CMD_RESIZE => Ok(Self::Resize {
                width: frame.a,
                height: frame.b,
            }),
            CMD_QUIT => Ok(Self::Quit),
            other => bail!("unknown command type: {other}"),
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineEvent {
    Frame(DirtyRect),
    Url(String),
    Title(String),
    Loading(bool),
    CanNav { can_back: bool, can_fwd: bool },
    TextInput(bool),
    Status(String),
    Sandbox(EngineSandboxFlags),
    DownloadIgnored,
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
            EVT_DL_START | EVT_DL_DATA | EVT_DL_DONE => Ok(Self::DownloadIgnored),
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
            Self::DownloadIgnored => RawFrame::new(EVT_DL_DONE, 0, 0, Vec::new()),
        }
    }
}

/// Converts a dirty rectangle (or the entire frame when `rect.w == 0 || rect.h == 0`) from an
/// RGBX8888 framebuffer into an L8 grayscale buffer using fast integer luminance
/// `(77 * R + 150 * G + 29 * B) >> 8`.
pub fn rgbx_rect_to_l8(
    src_rgbx: &[u8],
    dst_l8: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    rect: DirtyRect,
) -> bool {
    if fb_w == 0 || fb_h == 0 {
        return false;
    }
    let expected_src = fb_w.saturating_mul(fb_h).saturating_mul(FB_BPP);
    let expected_dst = fb_w.saturating_mul(fb_h);
    if src_rgbx.len() < expected_src || dst_l8.len() < expected_dst {
        return false;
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
        let src_row = dst_row * FB_BPP;
        for x in x0..x1 {
            let si = src_row + x * FB_BPP;
            let r = u32::from(src_rgbx[si]);
            let g = u32::from(src_rgbx[si + 1]);
            let b = u32::from(src_rgbx[si + 2]);
            dst_l8[dst_row + x] = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        }
    }
    true
}

/// Fast 64-bit hash over an L8 grayscale framebuffer to detect end-of-chapter scroll clamping.
pub fn hash_grayscale_frame(gray: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let (chunks, rem) = gray.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        h ^= word;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for &b in rem {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Maps `ReaderPrefs.font_size` (`16..=34` -> `80%..=170%`, up to `200%` max) to NetSurf zoom %.
pub fn prefs_to_zoom_percent(font_size: i32) -> i32 {
    font_size.saturating_mul(5).clamp(80, MAX_ZOOM_PERCENT)
}

/// Generates the dynamic reader override stylesheet reflecting typography & theme preferences.
pub fn generate_reader_css(prefs: ReaderPrefs) -> String {
    let margin_px = prefs.margin.px();
    let line_height = match prefs.spacing {
        LineSpacing::Compact => "1.3",
        LineSpacing::Normal => "1.55",
        LineSpacing::Relaxed => "1.85",
    };
    let text_align = match prefs.alignment {
        TextAlign::Left => "left",
        TextAlign::Justified => "justify",
    };
    let (bg, fg, rule) = if prefs.night_mode {
        ("#000000", "#e2e2e2", "#8a8a8a")
    } else {
        ("#ffffff", "#000000", "#767676")
    };

    let (body_font_decl, child_font_decl) = match prefs.font_family {
        FontFamily::Web => ("font-family: \"Liberation Sans\", sans-serif;", ""),
        FontFamily::Sans => (
            "font-family: \"Atkinson Hyperlegible Next\", \"Atkinson Hyperlegible\", sans-serif !important;",
            "  font-family: \"Atkinson Hyperlegible Next\", \"Atkinson Hyperlegible\", sans-serif !important;\n",
        ),
        FontFamily::Dyslexic => (
            "font-family: \"OpenDyslexic\", sans-serif !important;",
            "  font-family: \"OpenDyslexic\", sans-serif !important;\n",
        ),
        FontFamily::Serif => (
            "font-family: \"Liberation Serif\", serif !important;",
            "  font-family: \"Liberation Serif\", serif !important;\n",
        ),
        FontFamily::Mono => (
            "font-family: \"Atkinson Hyperlegible Mono\", \"Liberation Mono\", monospace !important;",
            "  font-family: \"Atkinson Hyperlegible Mono\", \"Liberation Mono\", monospace !important;\n",
        ),
    };

    format!(
        "html, body {{\n\
  background-color: {bg} !important;\n\
  color: {fg} !important;\n\
  {body_font_decl}\n\
  line-height: {line_height} !important;\n\
  text-align: {text_align};\n\
  margin: 0 !important;\n\
  padding: 14px {margin_px}px 28px {margin_px}px !important;\n\
  overflow-x: hidden !important;\n\
  word-wrap: break-word !important;\n\
}}\n\
p, div, span, li, dd, dt, blockquote, section, article, main, aside, td, th, h1, h2, h3, h4, h5, h6 {{\n\
  color: {fg} !important;\n\
  background-color: transparent !important;\n\
{child_font_decl}  line-height: {line_height} !important;\n\
}}\n\
p {{\n\
  text-align: {text_align};\n\
}}\n\
pre, code, kbd, samp {{\n\
  font-family: \"Atkinson Hyperlegible Mono\", \"Liberation Mono\", monospace !important;\n\
  white-space: pre-wrap !important;\n\
  word-wrap: break-word !important;\n\
}}\n\
a, a:link, a:visited {{\n\
  color: {fg} !important;\n\
  text-decoration: underline !important;\n\
}}\n\
blockquote {{\n\
  border-left: 3px solid {rule} !important;\n\
  padding-left: 12px !important;\n\
  margin-left: 8px !important;\n\
}}\n\
hr {{\n\
  border: 0 !important;\n\
  border-top: 1px solid {rule} !important;\n\
}}\n\
img, svg {{\n\
  max-width: 100% !important;\n\
  height: auto !important;\n\
}}\n\
table {{\n\
  max-width: 100% !important;\n\
  border-collapse: collapse !important;\n\
}}\n"
    )
}

/// Converts an absolute filesystem path into a percent-encoded `file:///...` URL.
pub fn path_to_file_url(path: &Path) -> Result<String> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let bytes = path.as_os_str().as_bytes();
    ensure!(
        bytes.starts_with(b"/"),
        "file URL requires absolute path, got {}",
        path.display()
    );
    let mut out = String::with_capacity(bytes.len() + 16);
    out.push_str("file://");
    for &b in bytes {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char);
            }
            other => {
                out.push('%');
                out.push(HEX[(other >> 4) as usize] as char);
                out.push(HEX[(other & 0x0f) as usize] as char);
            }
        }
    }
    Ok(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes a `file:///...` URL (stripping `?query` / `#fragment`) back into an absolute path.
pub fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url
        .strip_prefix("file://")
        .or_else(|| url.strip_prefix("FILE://"))?;
    if !rest.starts_with('/') {
        return None;
    }
    let path_part = rest.split(['?', '#']).next()?;
    let bytes = path_part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return None;
            }
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(out).ok()?;
    Some(PathBuf::from(s))
}

fn find_ascii_case_insensitive(haystack: &str, needle: &[u8]) -> Option<usize> {
    let h = haystack.as_bytes();
    if needle.is_empty() || h.len() < needle.len() {
        return None;
    }
    h.windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
}

/// Injects an XHTML/HTML5-safe `<link rel="stylesheet" .../>` into an EPUB document's `<head>`.
pub fn inject_stylesheet_link(html: &str, css_href: &str) -> String {
    if html.contains(css_href) {
        return html.to_owned();
    }
    let link_tag = format!("<link rel=\"stylesheet\" type=\"text/css\" href=\"{css_href}\"/>");

    if let Some(pos) = find_ascii_case_insensitive(html, b"</head>") {
        let mut out = String::with_capacity(html.len() + link_tag.len() + 2);
        out.push_str(&html[..pos]);
        out.push_str(&link_tag);
        out.push('\n');
        out.push_str(&html[pos..]);
        return out;
    }

    if let Some(head_start) = find_ascii_case_insensitive(html, b"<head")
        && let Some(rel_gt) = html[head_start..].find('>')
    {
        let insert_at = head_start + rel_gt + 1;
        let mut out = String::with_capacity(html.len() + link_tag.len() + 2);
        out.push_str(&html[..insert_at]);
        out.push('\n');
        out.push_str(&link_tag);
        out.push_str(&html[insert_at..]);
        return out;
    }

    if let Some(html_start) = find_ascii_case_insensitive(html, b"<html")
        && let Some(rel_gt) = html[html_start..].find('>')
    {
        let insert_at = html_start + rel_gt + 1;
        let mut out = String::with_capacity(html.len() + link_tag.len() + 16);
        out.push_str(&html[..insert_at]);
        out.push_str("\n<head>");
        out.push_str(&link_tag);
        out.push_str("</head>");
        out.push_str(&html[insert_at..]);
        return out;
    }

    if let Some(body_start) = find_ascii_case_insensitive(html, b"<body") {
        let mut out = String::with_capacity(html.len() + link_tag.len() + 16);
        out.push_str(&html[..body_start]);
        out.push_str("<head>");
        out.push_str(&link_tag);
        out.push_str("</head>\n");
        out.push_str(&html[body_start..]);
        return out;
    }

    format!("{link_tag}\n{html}")
}

fn is_html_entry(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|ext| matches!(ext.as_str(), "xhtml" | "html" | "htm"))
}

/// Validates a ZIP entry path against ZIP-slip (`..`, leading `/`, `\`, NUL, drive prefixes).
pub fn validate_zip_entry_path(raw_name: &str) -> Result<PathBuf> {
    ensure!(!raw_name.is_empty(), "Empty ZIP entry path");
    ensure!(
        !raw_name.contains('\0'),
        "ZIP entry contains NUL byte: {raw_name}"
    );
    ensure!(
        !raw_name.contains('\\'),
        "ZIP entry contains backslash: {raw_name}"
    );
    ensure!(
        !raw_name.starts_with('/'),
        "ZIP entry has absolute path: {raw_name}"
    );

    let mut clean = PathBuf::new();
    for seg in raw_name.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        ensure!(
            seg != "..",
            "ZIP-slip parent traversal rejected: {raw_name}"
        );
        if clean.as_os_str().is_empty() && seg.contains(':') {
            bail!("ZIP entry contains drive/scheme prefix: {raw_name}");
        }
        clean.push(seg);
    }

    for comp in clean.components() {
        ensure!(
            matches!(comp, Component::Normal(_)),
            "ZIP entry contains unsafe path component: {raw_name}"
        );
    }
    Ok(clean)
}

/// Recursively deletes all entries inside `dir` without following symlinks outside `dir`.
pub fn wipe_dir_safe(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_dir() {
            wipe_dir_safe(&path);
            let _ = fs::remove_dir(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("chmod {:o} {}", mode, path.display()))
}

fn ensure_dir_tree_mode(root: &Path, rel: &Path, mode: u32) -> Result<PathBuf> {
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            cur.push(seg);
            if !cur.exists() {
                fs::create_dir(&cur)
                    .with_context(|| format!("create unpacked dir {}", cur.display()))?;
            }
            set_mode(&cur, mode)?;
        }
    }
    Ok(cur)
}

/// Writes `/tmp/folio-reader-epub/.folio-reader.css` (world-readable `0644` for `nobody`).
pub fn write_reader_css(dest_dir: &Path, prefs: ReaderPrefs) -> Result<PathBuf> {
    let css_path = dest_dir.join(READER_CSS_FILENAME);
    fs::write(&css_path, generate_reader_css(prefs))
        .with_context(|| format!("write reader CSS {}", css_path.display()))?;
    set_mode(&css_path, 0o644)?;
    Ok(css_path)
}

/// Safely unpacks an EPUB ZIP archive into `dest_dir`:
/// - Wipes `dest_dir` cleanly before extraction.
/// - Enforces strict ZIP-slip protection (`..`, leading `/`, `\`, symlinks).
/// - Enforces `16 MiB` single-file and `64 MiB` total uncompressed caps.
/// - Sets `0755` on directories and `0644` on files so UID `65534` (`nobody`) can read them.
/// - Injects `<link rel="stylesheet" href="file://.../.folio-reader.css"/>` into every
///   XHTML/HTML chapter file.
pub fn unpack_epub_safe(epub_path: &Path, dest_dir: &Path) -> Result<()> {
    if dest_dir.exists() {
        wipe_dir_safe(dest_dir);
    } else {
        fs::create_dir_all(dest_dir)
            .with_context(|| format!("create EPUB unpack dir {}", dest_dir.display()))?;
    }
    set_mode(dest_dir, 0o755)?;

    let file = fs::File::open(epub_path)
        .with_context(|| format!("open EPUB archive {}", epub_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("parse EPUB ZIP {}", epub_path.display()))?;

    ensure!(
        archive.len() <= MAX_ZIP_ENTRIES,
        "EPUB contains too many archive entries ({} > {MAX_ZIP_ENTRIES})",
        archive.len()
    );

    let css_path = dest_dir.join(READER_CSS_FILENAME);
    let css_href = path_to_file_url(&css_path)?;
    let mut total_bytes: u64 = 0;

    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .with_context(|| format!("read EPUB ZIP entry #{idx}"))?;
        let raw_name = entry
            .name()
            .with_context(|| format!("invalid UTF-8 name in EPUB ZIP entry #{idx}"))?
            .into_owned();

        let is_unix_symlink = entry
            .unix_mode()
            .is_some_and(|m| (m & 0o170000) == 0o120000);
        ensure!(
            !entry.is_symlink() && !is_unix_symlink,
            "Rejected symlink entry in EPUB: {raw_name}"
        );

        let rel = validate_zip_entry_path(&raw_name)?;
        if entry.is_dir() || raw_name.ends_with('/') {
            if !rel.as_os_str().is_empty() {
                ensure_dir_tree_mode(dest_dir, &rel, 0o755)?;
            }
            continue;
        }
        ensure!(
            !rel.as_os_str().is_empty(),
            "Invalid empty file path in EPUB: {raw_name}"
        );
        ensure!(
            entry.size() <= MAX_SINGLE_FILE_BYTES,
            "EPUB entry exceeds 16 MiB limit: {raw_name}"
        );

        if let Some(parent_rel) = rel.parent()
            && !parent_rel.as_os_str().is_empty()
        {
            ensure_dir_tree_mode(dest_dir, parent_rel, 0o755)?;
        }

        let mut buf = Vec::with_capacity(entry.size().min(MAX_SINGLE_FILE_BYTES) as usize);
        entry
            .take(MAX_SINGLE_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .with_context(|| format!("extract EPUB entry {raw_name}"))?;
        ensure!(
            buf.len() as u64 <= MAX_SINGLE_FILE_BYTES,
            "EPUB entry decompressed beyond 16 MiB limit: {raw_name}"
        );
        total_bytes = total_bytes.saturating_add(buf.len() as u64);
        ensure!(
            total_bytes <= MAX_TOTAL_UNPACK_BYTES,
            "EPUB unpacked content exceeds 64 MiB total limit"
        );

        let out_path = dest_dir.join(&rel);
        if is_html_entry(&rel) {
            let text = String::from_utf8_lossy(&buf);
            let injected = inject_stylesheet_link(&text, &css_href);
            fs::write(&out_path, injected.as_bytes())
                .with_context(|| format!("write EPUB HTML {}", out_path.display()))?;
        } else {
            fs::write(&out_path, &buf)
                .with_context(|| format!("write EPUB resource {}", out_path.display()))?;
        }
        set_mode(&out_path, 0o644)?;
    }

    write_reader_css(dest_dir, ReaderPrefs::default())?;
    Ok(())
}

pub fn engine_binary_path() -> PathBuf {
    env::var_os("FOLIO_NETSURF_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_ENGINE_BIN))
}

pub fn engine_available() -> bool {
    engine_binary_path().is_file()
}

/// Ignores `SIGPIPE` so a crashed sandbox engine never terminates Folio Reader.
pub fn ignore_sigpipe() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// Creates or cleans the private engine cache directory with `0700` permissions
/// and `65534:65534` ownership when running as root.
pub fn prepare_cache_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        wipe_dir_safe(dir);
    } else {
        fs::create_dir_all(dir).with_context(|| format!("create cache dir {}", dir.display()))?;
    }
    let c_dir = CString::new(dir.as_os_str().as_bytes()).context("invalid cache dir path")?;
    unsafe {
        if libc::chmod(c_dir.as_ptr(), 0o700) != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("chmod 0700 {}", dir.display()));
        }
        if libc::geteuid() == 0 && libc::chown(c_dir.as_ptr(), NOBODY_UID, NOBODY_GID) != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("chown nobody {}", dir.display()));
        }
    }
    Ok(())
}

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LandlockRuleKind {
    ReadOnly,
    ReadOnlyOrNullWrite,
    ReadWriteCache,
}

struct PreparedLandlockRule {
    path: CString,
    kind: LandlockRuleKind,
}

fn build_offline_landlock_rules(
    epub_dir: &Path,
    cache_dir: &Path,
) -> Result<Vec<PreparedLandlockRule>> {
    let ro_paths: &[(&str, LandlockRuleKind)] = &[
        ("/usr", LandlockRuleKind::ReadOnly),
        ("/lib", LandlockRuleKind::ReadOnly),
        ("/lib64", LandlockRuleKind::ReadOnly),
        ("/usr/share/fonts", LandlockRuleKind::ReadOnly),
        ("/usr/share/netsurf", LandlockRuleKind::ReadOnly),
        ("/etc/fonts", LandlockRuleKind::ReadOnly),
        ("/dev/null", LandlockRuleKind::ReadOnlyOrNullWrite),
        ("/dev/urandom", LandlockRuleKind::ReadOnly),
        ("/dev/zero", LandlockRuleKind::ReadOnly),
    ];

    let mut rules = Vec::with_capacity(ro_paths.len() + 2);
    for &(path, kind) in ro_paths {
        rules.push(PreparedLandlockRule {
            path: CString::new(path)?,
            kind,
        });
    }
    rules.push(PreparedLandlockRule {
        path: CString::new(epub_dir.as_os_str().as_bytes())?,
        kind: LandlockRuleKind::ReadOnly,
    });
    rules.push(PreparedLandlockRule {
        path: CString::new(cache_dir.as_os_str().as_bytes())?,
        kind: LandlockRuleKind::ReadWriteCache,
    });
    Ok(rules)
}

struct MmapFb {
    ptr: *mut u8,
    len: usize,
}

impl MmapFb {
    fn map(fd: RawFd, len: usize) -> Result<Self> {
        let addr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error()).context("mmap shared framebuffer");
        }
        Ok(Self {
            ptr: addr.cast::<u8>(),
            len,
        })
    }

    fn as_slice(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for MmapFb {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
    }
}

struct FdReader(RawFd);

impl Read for FdReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
}

fn create_socketpair() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    let rc = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("socketpair(AF_UNIX)");
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn create_memfd_fb() -> Result<(OwnedFd, MmapFb)> {
    let name = CString::new("folio-epub-fb").expect("valid memfd name");
    let raw = unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error()).context("memfd_create(folio-epub-fb)");
    }
    #[allow(clippy::unnecessary_cast)]
    let fd = raw as i32;
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::ftruncate(owned.as_raw_fd(), FB_BYTE_LEN as libc::off_t) } != 0 {
        return Err(io::Error::last_os_error()).context("ftruncate memfd framebuffer");
    }
    let map = MmapFb::map(owned.as_raw_fd(), FB_BYTE_LEN)?;
    Ok((owned, map))
}

fn create_cloexec_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error()).context("pipe2(O_CLOEXEC)");
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Async-signal-safe Landlock enforcement inside the forked child before `execve`.
#[allow(clippy::unnecessary_cast)]
unsafe fn apply_landlock_in_child(rules: &[PreparedLandlockRule]) -> bool {
    let abi_raw = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            ptr::null::<LandlockRulesetAttr>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi_raw < 1 || abi_raw > i32::MAX as libc::c_long {
        return false;
    }
    let abi = abi_raw as i32;

    let handled = landlock_handled_access_fs(abi);
    let attr = LandlockRulesetAttr {
        handled_access_fs: handled,
    };
    let ruleset_raw = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            &attr as *const LandlockRulesetAttr,
            mem::size_of::<LandlockRulesetAttr>(),
            0u32,
        )
    };
    if ruleset_raw < 0 || ruleset_raw > i32::MAX as libc::c_long {
        return false;
    }
    let ruleset_fd = ruleset_raw as i32;

    for rule in rules {
        let parent_fd = unsafe { libc::open(rule.path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if parent_fd < 0 {
            continue;
        }
        let mut st: libc::stat = unsafe { mem::zeroed() };
        let is_dir = unsafe { libc::fstat(parent_fd, &mut st) } == 0
            && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let allowed_access = match rule.kind {
            LandlockRuleKind::ReadOnly => landlock_ro_mask(handled, is_dir, false),
            LandlockRuleKind::ReadOnlyOrNullWrite => landlock_ro_mask(handled, is_dir, true),
            LandlockRuleKind::ReadWriteCache => landlock_rw_cache_mask(handled),
        };
        if allowed_access != 0 {
            let path_attr = LandlockPathBeneathAttr {
                allowed_access,
                parent_fd,
            };
            let _ = unsafe {
                libc::syscall(
                    SYS_LANDLOCK_ADD_RULE,
                    ruleset_fd,
                    LANDLOCK_RULE_PATH_BENEATH,
                    &path_attr as *const LandlockPathBeneathAttr,
                    0u32,
                )
            };
        }
        unsafe {
            libc::close(parent_fd);
        }
    }

    let restricted = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd, 0u32) } == 0;
    unsafe {
        libc::close(ruleset_fd);
    }
    restricted
}

macro_rules! set_rlim {
    ($res:expr, $val:expr) => {{
        let lim = libc::rlimit {
            rlim_cur: $val,
            rlim_max: $val,
        };
        unsafe { libc::setrlimit($res, &lim) == 0 }
    }};
}

unsafe fn clear_cloexec(fd: RawFd) -> bool {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return false;
    }
    unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == 0 }
}

unsafe fn write_all_raw(fd: RawFd, data: &[u8]) {
    let mut written = 0usize;
    while written < data.len() {
        let rc = unsafe { libc::write(fd, data[written..].as_ptr().cast(), data.len() - written) };
        if rc <= 0 {
            break;
        }
        written += rc as usize;
    }
}

struct ChildLaunchSpec<'a> {
    bin_cstr: &'a CString,
    argv_ptrs: &'a [*const libc::c_char],
    envp_ptrs: &'a [*const libc::c_char],
    rules: &'a [PreparedLandlockRule],
    child_ipc_fd: RawFd,
    child_fb_fd: RawFd,
    status_write_fd: RawFd,
    is_root: bool,
}

#[allow(clippy::unnecessary_cast)]
unsafe fn run_sandboxed_child(spec: &ChildLaunchSpec<'_>, pid_ns_active: bool) -> ! {
    let mut setup_bits: u8 = 0;
    if pid_ns_active {
        setup_bits |= SETUP_BIT_PID_NS;
    }

    let rlim_ok = set_rlim!(libc::RLIMIT_AS, RLIMIT_AS_BYTES)
        && set_rlim!(libc::RLIMIT_FSIZE, RLIMIT_FSIZE_BYTES)
        && set_rlim!(libc::RLIMIT_NOFILE, RLIMIT_NOFILE_COUNT)
        && set_rlim!(libc::RLIMIT_CORE, RLIMIT_CORE_BYTES);
    if rlim_ok {
        setup_bits |= SETUP_BIT_RLIMITS;
    }

    if spec.is_root {
        let drop_ok = unsafe {
            libc::setgroups(0, ptr::null()) == 0
                && libc::setresgid(NOBODY_GID, NOBODY_GID, NOBODY_GID) == 0
                && libc::setresuid(NOBODY_UID, NOBODY_UID, NOBODY_UID) == 0
                && libc::geteuid() == NOBODY_UID
        };
        if drop_ok {
            setup_bits |= SETUP_BIT_NON_ROOT;
        }
    } else if unsafe { libc::geteuid() } != 0 {
        setup_bits |= SETUP_BIT_NON_ROOT;
    }

    unsafe {
        let _ = libc::prctl(
            libc::PR_SET_DUMPABLE,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
        );
        if libc::prctl(
            libc::PR_SET_NO_NEW_PRIVS,
            PR_ARG_ONE,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
        ) == 0
        {
            setup_bits |= SETUP_BIT_NO_NEW_PRIVS;
        }
    }

    if unsafe { apply_landlock_in_child(spec.rules) } {
        setup_bits |= SETUP_BIT_LANDLOCK;
    }

    unsafe {
        write_all_raw(spec.status_write_fd, &[SETUP_TAG_FLAGS, setup_bits]);
    }

    let _ = unsafe { clear_cloexec(spec.child_ipc_fd) };
    let _ = unsafe { clear_cloexec(spec.child_fb_fd) };

    let max_fd = unsafe {
        let raw = libc::sysconf(libc::_SC_OPEN_MAX);
        let n = if raw < 0 { 1024 } else { raw as i32 };
        n.clamp(64, 4096)
    };
    for fd in 3..max_fd {
        if fd != spec.child_ipc_fd && fd != spec.child_fb_fd && fd != spec.status_write_fd {
            unsafe {
                libc::close(fd);
            }
        }
    }

    unsafe {
        libc::execve(
            spec.bin_cstr.as_ptr(),
            spec.argv_ptrs.as_ptr(),
            spec.envp_ptrs.as_ptr(),
        );
        let err_byte = io::Error::last_os_error()
            .raw_os_error()
            .and_then(|e| u8::try_from(e).ok())
            .unwrap_or(libc::ENOENT as u8);
        write_all_raw(spec.status_write_fd, &[SETUP_TAG_EXEC_ERR, err_byte]);
        libc::_exit(127);
    }
}

pub struct EpubNetSurfEngine {
    child_pid: libc::pid_t,
    ipc_fd: OwnedFd,
    fb: MmapFb,
    view_w: usize,
    view_h: usize,
    font_mode: FontFamily,
    epub_dir: PathBuf,
    cache_dir: PathBuf,
    parent_status: ParentSandboxStatus,
    engine_status: EngineSandboxFlags,
    alive: bool,
}

impl EpubNetSurfEngine {
    pub fn spawn(
        width: i32,
        height: i32,
        font_mode: FontFamily,
        epub_dir: PathBuf,
        cache_dir: PathBuf,
    ) -> Result<Self> {
        let bin_path = engine_binary_path();
        ensure!(
            bin_path.is_file(),
            "NetSurf EPUB engine not found at {}",
            bin_path.display()
        );
        ensure!(
            epub_dir.is_dir(),
            "EPUB unpack directory missing: {}",
            epub_dir.display()
        );
        prepare_cache_dir(&cache_dir)?;

        let (parent_ipc, child_ipc) = create_socketpair()?;
        let (fb_fd, fb_map) = create_memfd_fb()?;
        let (status_read, status_write) = create_cloexec_pipe()?;

        let w = width.clamp(300, FB_MAX_W as i32);
        let h = height.clamp(200, FB_MAX_H as i32);

        // Pre-allocate all C strings and pointer arrays BEFORE fork() for strict async-signal safety.
        let bin_cstr =
            CString::new(bin_path.as_os_str().as_bytes()).context("invalid engine binary path")?;
        let argv_ptrs: [*const libc::c_char; 2] = [bin_cstr.as_ptr(), ptr::null()];

        let env_strings = [
            CString::new(format!("FOLIO_IPC_FD={}", child_ipc.as_raw_fd()))?,
            CString::new(format!("FOLIO_FB_FD={}", fb_fd.as_raw_fd()))?,
            CString::new(format!("FOLIO_WIDTH={w}"))?,
            CString::new(format!("FOLIO_HEIGHT={h}"))?,
            CString::new(format!("FOLIO_LOCAL_ROOT={}", epub_dir.display()))?,
            CString::new(format!("FOLIO_FONT_MODE={}", font_mode.netsurf_font_mode()))?,
            CString::new("FOLIO_OFFLINE=1")?,
            CString::new("FOLIO_JS=0")?,
            CString::new(format!("HOME={}", cache_dir.display()))?,
        ];
        let mut envp_ptrs: Vec<*const libc::c_char> =
            env_strings.iter().map(|s| s.as_ptr()).collect();
        envp_ptrs.push(ptr::null());

        let landlock_rules = build_offline_landlock_rules(&epub_dir, &cache_dir)?;
        let is_root = unsafe { libc::geteuid() } == 0;

        let parent_ipc_raw = parent_ipc.as_raw_fd();
        let child_ipc_raw = child_ipc.as_raw_fd();
        let fb_raw = fb_fd.as_raw_fd();
        let status_read_raw = status_read.as_raw_fd();
        let status_write_raw = status_write.as_raw_fd();

        let launch_spec = ChildLaunchSpec {
            bin_cstr: &bin_cstr,
            argv_ptrs: &argv_ptrs,
            envp_ptrs: &envp_ptrs,
            rules: &landlock_rules,
            child_ipc_fd: child_ipc_raw,
            child_fb_fd: fb_raw,
            status_write_fd: status_write_raw,
            is_root,
        };

        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error()).context("fork offline EPUB sandbox worker");
        }
        if pid == 0 {
            unsafe {
                libc::close(parent_ipc_raw);
                libc::close(status_read_raw);
            }

            if is_root {
                let ns_flags = libc::CLONE_NEWPID | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS;
                if unsafe { libc::unshare(ns_flags) } == 0 {
                    let grandchild = unsafe { libc::fork() };
                    if grandchild == 0 {
                        unsafe {
                            run_sandboxed_child(&launch_spec, true);
                        }
                    } else if grandchild > 0 {
                        unsafe {
                            libc::close(child_ipc_raw);
                            libc::close(fb_raw);
                            libc::close(status_write_raw);
                            let mut status: libc::c_int = 0;
                            loop {
                                let wpid = libc::waitpid(grandchild, &mut status, 0);
                                if wpid < 0 {
                                    if io::Error::last_os_error().raw_os_error()
                                        == Some(libc::EINTR)
                                    {
                                        continue;
                                    }
                                    libc::_exit(1);
                                }
                                break;
                            }
                            if libc::WIFEXITED(status) {
                                libc::_exit(libc::WEXITSTATUS(status));
                            }
                            if libc::WIFSIGNALED(status) {
                                libc::_exit(128 + libc::WTERMSIG(status));
                            }
                            libc::_exit(1);
                        }
                    }
                }
            }

            unsafe {
                run_sandboxed_child(&launch_spec, false);
            }
        }

        drop(child_ipc);
        drop(fb_fd);
        drop(status_write);

        let mut status_buf = [0u8; 8];
        let mut read_len = 0usize;
        let mut reader = FdReader(status_read.as_raw_fd());
        while read_len < status_buf.len() {
            match reader.read(&mut status_buf[read_len..]) {
                Ok(0) => break,
                Ok(n) => read_len += n,
                Err(e) => {
                    let _ = reap_child(pid);
                    return Err(e).context("read offline EPUB sandbox startup status");
                }
            }
        }
        drop(status_read);

        let mut parent_status = ParentSandboxStatus::default();
        let mut exec_errno: Option<i32> = None;
        let mut idx = 0usize;
        while idx + 1 < read_len {
            match status_buf[idx] {
                SETUP_TAG_FLAGS => {
                    parent_status = ParentSandboxStatus::from_setup_bits(status_buf[idx + 1]);
                }
                SETUP_TAG_EXEC_ERR => {
                    exec_errno = Some(i32::from(status_buf[idx + 1]));
                }
                _ => {}
            }
            idx += 2;
        }
        if let Some(code) = exec_errno {
            let _ = reap_child(pid);
            let err = io::Error::from_raw_os_error(code);
            bail!("Failed to start {}: {err}", bin_path.display());
        }

        Ok(Self {
            child_pid: pid,
            ipc_fd: parent_ipc,
            fb: fb_map,
            view_w: w as usize,
            view_h: h as usize,
            font_mode,
            epub_dir,
            cache_dir,
            parent_status,
            engine_status: EngineSandboxFlags::default(),
            alive: true,
        })
    }

    pub fn send_cmd(&mut self, cmd: &EngineCommand) -> Result<()> {
        ensure!(self.alive, "offline EPUB NetSurf engine is stopped");
        let bytes = cmd.to_frame()?.encode()?;
        let mut sent = 0usize;
        while sent < bytes.len() {
            let rc = unsafe {
                libc::send(
                    self.ipc_fd.as_raw_fd(),
                    bytes[sent..].as_ptr().cast(),
                    bytes.len() - sent,
                    libc::MSG_NOSIGNAL,
                )
            };
            if rc > 0 {
                sent += rc as usize;
                continue;
            }
            if rc == 0 {
                self.alive = false;
                bail!("offline EPUB engine closed IPC channel");
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            self.alive = false;
            return Err(err).context("send command to offline EPUB engine");
        }
        Ok(())
    }

    pub fn navigate_chapter(&mut self, chapter_file: &Path, zoom_percent: i32) -> Result<()> {
        let url = path_to_file_url(chapter_file)?;
        self.set_zoom(zoom_percent)?;
        self.send_cmd(&EngineCommand::Navigate(url))
    }

    pub fn reload(&mut self) -> Result<()> {
        self.send_cmd(&EngineCommand::Reload)
    }

    pub fn scroll_by(&mut self, dy: i32) -> Result<()> {
        self.send_cmd(&EngineCommand::Scroll { dx: 0, dy })
    }

    pub fn tap(&mut self, x: i32, y: i32) -> Result<()> {
        self.send_cmd(&EngineCommand::Tap { x, y })
    }

    pub fn set_zoom(&mut self, percent: i32) -> Result<()> {
        self.send_cmd(&EngineCommand::Zoom(
            percent.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT),
        ))
    }

    pub fn resize(&mut self, w: i32, h: i32) -> Result<()> {
        let cw = w.clamp(300, FB_MAX_W as i32);
        let ch = h.clamp(200, FB_MAX_H as i32);
        self.view_w = cw as usize;
        self.view_h = ch as usize;
        self.send_cmd(&EngineCommand::Resize {
            width: cw,
            height: ch,
        })
    }

    /// Copies the full shared `memfd` RGBX8888 frame into `dst` as L8 grayscale.
    #[allow(dead_code)]
    pub fn copy_grayscale_frame(&self, dst: &mut [u8]) -> bool {
        rgbx_rect_to_l8(
            self.fb.as_slice(),
            dst,
            self.view_w,
            self.view_h,
            DirtyRect::default(),
        )
    }

    /// Copies a dirty rectangle from the shared `memfd` RGBX8888 frame into `dst` as L8 grayscale.
    pub fn copy_grayscale_rect(&self, dst: &mut [u8], rect: DirtyRect) -> bool {
        rgbx_rect_to_l8(self.fb.as_slice(), dst, self.view_w, self.view_h, rect)
    }

    /// Duplicates `FOLIO_IPC_FD` with `FD_CLOEXEC` for a dedicated blocking reader thread.
    pub fn clone_ipc_reader_fd(&self) -> Result<OwnedFd> {
        let fd = unsafe { libc::fcntl(self.ipc_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("dup IPC fd for EPUB reader thread");
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub fn epub_dir(&self) -> &Path {
        &self.epub_dir
    }

    pub fn view_size(&self) -> (usize, usize) {
        (self.view_w, self.view_h)
    }

    #[allow(dead_code)]
    pub fn parent_status(&self) -> ParentSandboxStatus {
        self.parent_status
    }

    #[allow(dead_code)]
    pub fn engine_status(&self) -> EngineSandboxFlags {
        self.engine_status
    }

    pub fn set_engine_status(&mut self, flags: EngineSandboxFlags) {
        self.engine_status = flags;
    }

    pub fn mark_dead(&mut self) {
        self.alive = false;
    }

    pub fn is_alive(&mut self) -> bool {
        if !self.alive || self.child_pid <= 0 {
            return false;
        }
        let mut status: libc::c_int = 0;
        let rc = unsafe { libc::waitpid(self.child_pid, &mut status, libc::WNOHANG) };
        if rc == 0 {
            true
        } else {
            self.alive = false;
            self.child_pid = 0;
            false
        }
    }

    /// Restarts the sandboxed NetSurf worker on crash/OOM while preserving unpacked EPUB files.
    #[allow(dead_code)]
    pub fn restart(&mut self) -> Result<()> {
        self.restart_with_font(self.font_mode)
    }

    /// Restarts the sandboxed NetSurf worker with a new `FOLIO_FONT_MODE` while keeping unpacked EPUB files.
    pub fn restart_with_font(&mut self, font_mode: FontFamily) -> Result<()> {
        let w = self.view_w as i32;
        let h = self.view_h as i32;
        let epub_dir = self.epub_dir.clone();
        let cache_dir = self.cache_dir.clone();
        self.shutdown_worker(false);
        let fresh = Self::spawn(w, h, font_mode, epub_dir, cache_dir)?;
        *self = fresh;
        Ok(())
    }

    fn shutdown_worker(&mut self, wipe_epub: bool) {
        if self.alive {
            let _ = self.send_cmd(&EngineCommand::Quit);
        }
        self.alive = false;
        unsafe {
            let _ = libc::shutdown(self.ipc_fd.as_raw_fd(), libc::SHUT_RDWR);
        }
        if self.child_pid > 0 {
            let pid = self.child_pid;
            self.child_pid = 0;
            terminate_and_reap(pid);
        }
        wipe_dir_safe(&self.cache_dir);
        if wipe_epub {
            wipe_dir_safe(&self.epub_dir);
        }
    }
}

impl Drop for EpubNetSurfEngine {
    fn drop(&mut self) {
        self.shutdown_worker(true);
    }
}

fn reap_child(pid: libc::pid_t) -> bool {
    if pid <= 0 {
        return true;
    }
    let mut status: libc::c_int = 0;
    loop {
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc >= 0 {
            return true;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return false;
    }
}

fn terminate_and_reap(pid: libc::pid_t) {
    let mut status: libc::c_int = 0;
    for _ in 0..12 {
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if rc != 0 {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    unsafe {
        let _ = libc::kill(pid, libc::SIGTERM);
    }
    for _ in 0..8 {
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if rc != 0 {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    unsafe {
        let _ = libc::kill(pid, libc::SIGKILL);
    }
    let _ = reap_child(pid);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zip::write::SimpleFileOptions;

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "folio-reader-netsurf-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for &(name, data) in entries {
            writer.start_file(name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn zip_slip_and_symlink_entries_are_rejected() {
        assert!(validate_zip_entry_path("../etc/passwd").is_err());
        assert!(validate_zip_entry_path("OEBPS/../../secret").is_err());
        assert!(validate_zip_entry_path("/etc/passwd").is_err());
        assert!(validate_zip_entry_path("OEBPS\\ch1.xhtml").is_err());
        assert!(validate_zip_entry_path("C:evil.xhtml").is_err());
        assert!(validate_zip_entry_path("bad\0name.xhtml").is_err());
        assert_eq!(
            validate_zip_entry_path("OEBPS/Text/ch01.xhtml").unwrap(),
            PathBuf::from("OEBPS/Text/ch01.xhtml")
        );

        let root = temp_dir("zipslip");
        let bad_zip = root.join("slip.epub");
        build_zip(&bad_zip, &[("../escape.xhtml", b"<html>pwn</html>")]);
        let dest = root.join("out");
        assert!(unpack_epub_safe(&bad_zip, &dest).is_err());
        assert!(!root.join("escape.xhtml").exists());

        // Symlink inside EPUB archive must also be rejected.
        let sym_zip = root.join("symlink.epub");
        {
            let file = fs::File::create(&sym_zip).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .add_symlink(
                    "OEBPS/leak.txt",
                    "/etc/passwd",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        assert!(unpack_epub_safe(&sym_zip, &dest).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unpack_epub_injects_css_sets_permissions_and_wipes_previous() {
        let root = temp_dir("unpack");
        let dest = root.join("epub");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("stale.txt"), b"old-book").unwrap();

        let epub_path = root.join("sample.epub");
        build_zip(
            &epub_path,
            &[
                (
                    "OEBPS/Text/ch1.xhtml",
                    b"<?xml version=\"1.0\"?><html><head><title>Ch1</title></head><body><p>Hello</p></body></html>",
                ),
                ("OEBPS/Images/pic.png", b"\x89PNG\r\n\x1a\nfake"),
            ],
        );

        unpack_epub_safe(&epub_path, &dest).unwrap();

        // Previous book residue must be wiped.
        assert!(!dest.join("stale.txt").exists());
        assert!(dest.join(READER_CSS_FILENAME).is_file());

        let ch1 = fs::read_to_string(dest.join("OEBPS/Text/ch1.xhtml")).unwrap();
        let expected_href = path_to_file_url(&dest.join(READER_CSS_FILENAME)).unwrap();
        assert!(ch1.contains(&expected_href));
        assert!(ch1.contains("<link rel=\"stylesheet\" type=\"text/css\""));

        // Directories must be 0755 and files 0644 so UID 65534 (nobody) can read them.
        let dir_mode = fs::metadata(dest.join("OEBPS/Text"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(dest.join("OEBPS/Text/ch1.xhtml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let img_mode = fs::metadata(dest.join("OEBPS/Images/pic.png"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o755);
        assert_eq!(file_mode, 0o644);
        assert_eq!(img_mode, 0o644);

        // Safe cleanup removes nested files without following external symlinks.
        let outside = root.join("keep.txt");
        fs::write(&outside, b"safe").unwrap();
        std::os::unix::fs::symlink(&outside, dest.join("escape")).unwrap();
        wipe_dir_safe(&dest);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        assert_eq!(fs::read(&outside).unwrap(), b"safe");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn css_generation_and_injection_reflect_reader_prefs() {
        let light = generate_reader_css(ReaderPrefs {
            font_family: FontFamily::Serif,
            margin: crate::model::Margin::Wide,
            spacing: LineSpacing::Relaxed,
            alignment: TextAlign::Justified,
            night_mode: false,
            ..ReaderPrefs::default()
        });
        assert!(light.contains("Liberation Serif"));
        assert!(light.contains("padding: 14px 76px 28px 76px"));
        assert!(light.contains("line-height: 1.85"));
        assert!(light.contains("text-align: justify"));
        assert!(light.contains("background-color: #ffffff"));
        assert!(light.contains("color: #000000"));
        assert!(light.contains("max-width: 100%"));

        let night = generate_reader_css(ReaderPrefs {
            font_family: FontFamily::Mono,
            margin: crate::model::Margin::Narrow,
            spacing: LineSpacing::Compact,
            night_mode: true,
            ..ReaderPrefs::default()
        });
        assert!(night.contains("Atkinson Hyperlegible Mono"));
        assert!(night.contains("padding: 14px 24px 28px 24px"));
        assert!(night.contains("line-height: 1.3"));
        assert!(night.contains("background-color: #000000"));
        assert!(night.contains("color: #e2e2e2"));

        let dyslexic = generate_reader_css(ReaderPrefs {
            font_family: FontFamily::Dyslexic,
            ..ReaderPrefs::default()
        });
        assert!(dyslexic.contains("OpenDyslexic"));

        let web = generate_reader_css(ReaderPrefs {
            font_family: FontFamily::Web,
            ..ReaderPrefs::default()
        });
        assert!(web.contains("Liberation Sans"));
        assert_eq!(FontFamily::Web.netsurf_font_mode(), "web");
        assert_eq!(FontFamily::Sans.netsurf_font_mode(), "hyper");
        assert_eq!(FontFamily::Dyslexic.netsurf_font_mode(), "dyslexic");
        assert_eq!(FontFamily::Serif.netsurf_font_mode(), "serif");
        assert_eq!(FontFamily::Mono.netsurf_font_mode(), "mono");
        assert_eq!(FontFamily::parse("web"), FontFamily::Web);
        assert_eq!(FontFamily::parse("hyper"), FontFamily::Sans);
        assert_eq!(FontFamily::parse("sans"), FontFamily::Sans);
        assert_eq!(FontFamily::parse("dyslexic"), FontFamily::Dyslexic);

        let css_href = "file:///tmp/folio-reader-epub/.folio-reader.css";
        let injected = inject_stylesheet_link(
            "<html><head><title>T</title></head><body>Hi</body></html>",
            css_href,
        );
        assert!(injected.contains("<link rel=\"stylesheet\" type=\"text/css\" href=\"file:///tmp/folio-reader-epub/.folio-reader.css\"/>\n</head>"));
        // Idempotent on second injection
        assert_eq!(inject_stylesheet_link(&injected, css_href), injected);
        // Handles headless fragments gracefully
        let frag = inject_stylesheet_link("<p>Plain fragment</p>", css_href);
        assert!(frag.starts_with("<link rel=\"stylesheet\""));
    }

    #[test]
    fn prefs_font_size_maps_to_expected_netsurf_zoom_percent() {
        assert_eq!(prefs_to_zoom_percent(16), 80);
        assert_eq!(prefs_to_zoom_percent(20), 100);
        assert_eq!(prefs_to_zoom_percent(28), 140);
        assert_eq!(prefs_to_zoom_percent(34), 170);
        assert_eq!(prefs_to_zoom_percent(42), 200);
        assert_eq!(prefs_to_zoom_percent(10), 80);
    }

    #[test]
    fn ipc_framing_and_grayscale_conversion_round_trip() {
        let cmds = [
            EngineCommand::Navigate("file:///tmp/folio-reader-epub/OEBPS/ch1.xhtml".into()),
            EngineCommand::Reload,
            EngineCommand::Stop,
            EngineCommand::Tap { x: 300, y: 420 },
            EngineCommand::Scroll { dx: 0, dy: 600 },
            EngineCommand::Zoom(140),
            EngineCommand::Resize {
                width: 758,
                height: 996,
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
            assert_eq!(
                EngineCommand::from_frame(RawFrame::read_from(&mut cur).unwrap()).unwrap(),
                cmd
            );
        }

        let evts = [
            EngineEvent::Frame(DirtyRect {
                x: 0,
                y: 16,
                w: 758,
                h: 640,
            }),
            EngineEvent::Url("file:///tmp/folio-reader-epub/ch1.xhtml#fn1".into()),
            EngineEvent::Title("Chapter 1".into()),
            EngineEvent::Loading(false),
            EngineEvent::Sandbox(EngineSandboxFlags {
                seccomp_active: true,
                non_root_uid: true,
                pid_ns_isolated: true,
            }),
        ];
        for evt in evts {
            let bytes = evt.to_frame().unwrap().encode().unwrap();
            let (decoded, _) = RawFrame::decode_slice(&bytes).unwrap();
            assert_eq!(EngineEvent::from_frame(decoded).unwrap(), evt);
        }

        // Verify exact integer luminance `(77*r + 150*g + 29*b) >> 8`.
        let src = [
            255u8, 255, 255, 0, // white -> 255
            0, 0, 0, 0, // black -> 0
            200, 100, 50, 0, // (15400 + 15000 + 1450) >> 8 = 124
            10, 200, 30, 0, // (770 + 30000 + 870) >> 8 = 123
        ];
        let mut dst = [0u8; 4];
        assert!(rgbx_rect_to_l8(&src, &mut dst, 2, 2, DirtyRect::default()));
        assert_eq!(dst, [255, 0, 124, 123]);

        // Verify URL round-trip with spaces and fragments.
        let p = Path::new("/tmp/folio-reader-epub/OEBPS/My Chapter 1.xhtml");
        let url = path_to_file_url(p).unwrap();
        assert_eq!(
            url,
            "file:///tmp/folio-reader-epub/OEBPS/My%20Chapter%201.xhtml"
        );
        assert_eq!(
            file_url_to_path(&format!("{url}#note1")).unwrap(),
            p.to_path_buf()
        );
    }

    #[test]
    fn offline_landlock_rules_deny_user_data_and_network_config() {
        let rules =
            build_offline_landlock_rules(Path::new(DEFAULT_EPUB_DIR), Path::new(DEFAULT_CACHE_DIR))
                .unwrap();
        let paths: Vec<String> = rules
            .iter()
            .map(|r| r.path.to_string_lossy().into_owned())
            .collect();
        assert!(paths.iter().any(|p| p == DEFAULT_EPUB_DIR));
        assert!(paths.iter().any(|p| p == DEFAULT_CACHE_DIR));
        assert!(paths.iter().any(|p| p == "/usr/share/fonts"));
        assert!(paths.iter().any(|p| p == "/usr/share/netsurf"));
        assert!(!paths.iter().any(|p| p.starts_with("/mnt")));
        assert!(!paths.iter().any(|p| p.starts_with("/run")));
        assert!(!paths.iter().any(|p| p.starts_with("/root")));
        assert!(!paths.iter().any(|p| p.contains("wpa_supplicant")));
        assert!(!paths.iter().any(|p| p.contains("resolv.conf")));
        assert_eq!(mem::size_of::<LandlockRulesetAttr>(), 8);
        assert_eq!(mem::size_of::<LandlockPathBeneathAttr>(), 12);
    }
}
