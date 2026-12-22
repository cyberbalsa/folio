//! Live E-Ink boot console displaying `/dev/kmsg` and boot milestones on `/dev/fb0`.
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, OpenOptionsExt},
    },
    path::Path,
};

const W: usize = 758;
const H: usize = 1024;
const STRIDE: usize = 768;
const WHITE: u8 = 0;
const BLACK: u8 = 255;

const CELL_W: usize = 8;
const CELL_H: usize = 16;
const COLS: usize = 88;
const ROWS: usize = 62;
const MARGIN_X: usize = (W - COLS * CELL_W) / 2;
const MARGIN_Y: usize = (H - ROWS * CELL_H) / 2;

// mxcfb.h, _IOW('F', 0x2e, struct mxcfb_update_data), 18 32-bit words.
const MXCFB_SEND_UPDATE: libc::c_ulong = 0x4048_462e;
const WAVEFORM_MODE_DU: u32 = 1;
const WAVEFORM_MODE_GC16: u32 = 2;
const UPDATE_MODE_PARTIAL: u32 = 0;
const UPDATE_MODE_FULL: u32 = 1;
const TEMP_USE_AMBIENT: u32 = 0x1000;
const MAX_KMSG_PER_PUMP: usize = 1024;

// Compact 8x8 ASCII printable bitmap font (0x20..=0x7e, 95 glyphs * 8 = 760 bytes).
// Bit 7 (0x80) is the leftmost pixel; bit 0 is kept clear for horizontal spacing.
// Rendered at 1x width x 2x height (8x16 cells) for crisp e-ink legibility.
#[rustfmt::skip]
const FONT_8X8: [[u8; 8]; 95] = [
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x20 ' '
    [0x18, 0x3C, 0x3C, 0x18, 0x18, 0x00, 0x18, 0x00], // 0x21 '!'
    [0x6C, 0x6C, 0x24, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x22 '"'
    [0x6C, 0x6C, 0xFE, 0x6C, 0xFE, 0x6C, 0x6C, 0x00], // 0x23 '#'
    [0x18, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x18, 0x00], // 0x24 '$'
    [0x00, 0xC6, 0xCC, 0x18, 0x30, 0x66, 0xC6, 0x00], // 0x25 '%'
    [0x38, 0x6C, 0x38, 0x76, 0xDC, 0xCC, 0x76, 0x00], // 0x26 '&'
    [0x18, 0x18, 0x30, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x27 '\''
    [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C, 0x00], // 0x28 '('
    [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30, 0x00], // 0x29 ')'
    [0x00, 0x66, 0x3C, 0x7E, 0x3C, 0x66, 0x00, 0x00], // 0x2A '*'
    [0x00, 0x18, 0x18, 0x7E, 0x18, 0x18, 0x00, 0x00], // 0x2B '+'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30], // 0x2C ','
    [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00], // 0x2D '-'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00], // 0x2E '.'
    [0x06, 0x0C, 0x18, 0x30, 0x60, 0xC0, 0x80, 0x00], // 0x2F '/'
    [0x7C, 0xC6, 0xCE, 0xDE, 0xF6, 0xE6, 0x7C, 0x00], // 0x30 '0'
    [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00], // 0x31 '1'
    [0x7C, 0xC6, 0x06, 0x1C, 0x30, 0x60, 0xFE, 0x00], // 0x32 '2'
    [0x7C, 0xC6, 0x06, 0x3C, 0x06, 0xC6, 0x7C, 0x00], // 0x33 '3'
    [0x1C, 0x3C, 0x6C, 0xCC, 0xFE, 0x0C, 0x0C, 0x00], // 0x34 '4'
    [0xFE, 0xC0, 0xFC, 0x06, 0x06, 0xC6, 0x7C, 0x00], // 0x35 '5'
    [0x38, 0x60, 0xC0, 0xFC, 0xC6, 0xC6, 0x7C, 0x00], // 0x36 '6'
    [0xFE, 0xC6, 0x0C, 0x18, 0x30, 0x30, 0x30, 0x00], // 0x37 '7'
    [0x7C, 0xC6, 0xC6, 0x7C, 0xC6, 0xC6, 0x7C, 0x00], // 0x38 '8'
    [0x7C, 0xC6, 0xC6, 0x7E, 0x06, 0x0C, 0x78, 0x00], // 0x39 '9'
    [0x00, 0x18, 0x18, 0x00, 0x00, 0x18, 0x18, 0x00], // 0x3A ':'
    [0x00, 0x18, 0x18, 0x00, 0x00, 0x18, 0x18, 0x30], // 0x3B ';'
    [0x0C, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0C, 0x00], // 0x3C '<'
    [0x00, 0x00, 0x7E, 0x00, 0x7E, 0x00, 0x00, 0x00], // 0x3D '='
    [0x60, 0x30, 0x18, 0x0C, 0x18, 0x30, 0x60, 0x00], // 0x3E '>'
    [0x7C, 0xC6, 0x0C, 0x18, 0x18, 0x00, 0x18, 0x00], // 0x3F '?'
    [0x7C, 0xC6, 0xDE, 0xDE, 0xDC, 0xC0, 0x7C, 0x00], // 0x40 '@'
    [0x38, 0x6C, 0xC6, 0xC6, 0xFE, 0xC6, 0xC6, 0x00], // 0x41 'A'
    [0xFC, 0xC6, 0xC6, 0xFC, 0xC6, 0xC6, 0xFC, 0x00], // 0x42 'B'
    [0x7C, 0xC6, 0xC0, 0xC0, 0xC0, 0xC6, 0x7C, 0x00], // 0x43 'C'
    [0xF8, 0xCC, 0xC6, 0xC6, 0xC6, 0xCC, 0xF8, 0x00], // 0x44 'D'
    [0xFE, 0xC0, 0xC0, 0xF8, 0xC0, 0xC0, 0xFE, 0x00], // 0x45 'E'
    [0xFE, 0xC0, 0xC0, 0xF8, 0xC0, 0xC0, 0xC0, 0x00], // 0x46 'F'
    [0x7C, 0xC6, 0xC0, 0xCE, 0xC6, 0xC6, 0x7E, 0x00], // 0x47 'G'
    [0xC6, 0xC6, 0xC6, 0xFE, 0xC6, 0xC6, 0xC6, 0x00], // 0x48 'H'
    [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00], // 0x49 'I'
    [0x1E, 0x0C, 0x0C, 0x0C, 0xCC, 0xCC, 0x78, 0x00], // 0x4A 'J'
    [0xC6, 0xCC, 0xD8, 0xF0, 0xD8, 0xCC, 0xC6, 0x00], // 0x4B 'K'
    [0xC0, 0xC0, 0xC0, 0xC0, 0xC0, 0xC0, 0xFE, 0x00], // 0x4C 'L'
    [0xC6, 0xEE, 0xFE, 0xD6, 0xC6, 0xC6, 0xC6, 0x00], // 0x4D 'M'
    [0xC6, 0xE6, 0xF6, 0xDE, 0xCE, 0xC6, 0xC6, 0x00], // 0x4E 'N'
    [0x7C, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0x7C, 0x00], // 0x4F 'O'
    [0xFC, 0xC6, 0xC6, 0xFC, 0xC0, 0xC0, 0xC0, 0x00], // 0x50 'P'
    [0x7C, 0xC6, 0xC6, 0xC6, 0xD6, 0xDE, 0x7C, 0x06], // 0x51 'Q'
    [0xFC, 0xC6, 0xC6, 0xFC, 0xD8, 0xCC, 0xC6, 0x00], // 0x52 'R'
    [0x7C, 0xC6, 0xC0, 0x7C, 0x06, 0xC6, 0x7C, 0x00], // 0x53 'S'
    [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00], // 0x54 'T'
    [0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0x7C, 0x00], // 0x55 'U'
    [0xC6, 0xC6, 0xC6, 0xC6, 0x6C, 0x6C, 0x38, 0x00], // 0x56 'V'
    [0xC6, 0xC6, 0xC6, 0xD6, 0xFE, 0xEE, 0xC6, 0x00], // 0x57 'W'
    [0xC6, 0xC6, 0x6C, 0x38, 0x6C, 0xC6, 0xC6, 0x00], // 0x58 'X'
    [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00], // 0x59 'Y'
    [0xFE, 0x06, 0x0C, 0x18, 0x30, 0x60, 0xFE, 0x00], // 0x5A 'Z'
    [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00], // 0x5B '['
    [0xC0, 0x60, 0x30, 0x18, 0x0C, 0x06, 0x02, 0x00], // 0x5C '\\'
    [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00], // 0x5D ']'
    [0x18, 0x3C, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x5E '^'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFE], // 0x5F '_'
    [0x30, 0x18, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x60 '`'
    [0x00, 0x00, 0x78, 0x0C, 0x7C, 0xCC, 0x76, 0x00], // 0x61 'a'
    [0xE0, 0x60, 0x7C, 0x66, 0x66, 0x66, 0xDC, 0x00], // 0x62 'b'
    [0x00, 0x00, 0x7C, 0xC6, 0xC0, 0xC6, 0x7C, 0x00], // 0x63 'c'
    [0x1C, 0x0C, 0x7C, 0xCC, 0xCC, 0xCC, 0x76, 0x00], // 0x64 'd'
    [0x00, 0x00, 0x7C, 0xC6, 0xFE, 0xC0, 0x7C, 0x00], // 0x65 'e'
    [0x38, 0x6C, 0x60, 0xF8, 0x60, 0x60, 0x60, 0x00], // 0x66 'f'
    [0x00, 0x00, 0x76, 0xCC, 0xCC, 0x7C, 0x0C, 0x78], // 0x67 'g'
    [0xE0, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00], // 0x68 'h'
    [0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x3C, 0x00], // 0x69 'i'
    [0x0C, 0x00, 0x1C, 0x0C, 0x0C, 0x0C, 0xCC, 0x78], // 0x6A 'j'
    [0xE0, 0x60, 0x66, 0x6C, 0x78, 0x6C, 0x66, 0x00], // 0x6B 'k'
    [0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00], // 0x6C 'l'
    [0x00, 0x00, 0xEC, 0xFE, 0xD6, 0xD6, 0xC6, 0x00], // 0x6D 'm'
    [0x00, 0x00, 0xDC, 0x66, 0x66, 0x66, 0x66, 0x00], // 0x6E 'n'
    [0x00, 0x00, 0x7C, 0xC6, 0xC6, 0xC6, 0x7C, 0x00], // 0x6F 'o'
    [0x00, 0x00, 0xDC, 0x66, 0x66, 0x7C, 0x60, 0x60], // 0x70 'p'
    [0x00, 0x00, 0x76, 0xCC, 0xCC, 0x7C, 0x0C, 0x0C], // 0x71 'q'
    [0x00, 0x00, 0xDC, 0x66, 0x60, 0x60, 0x60, 0x00], // 0x72 'r'
    [0x00, 0x00, 0x7C, 0xC0, 0x7C, 0x06, 0xFC, 0x00], // 0x73 's'
    [0x30, 0x30, 0xFC, 0x30, 0x30, 0x34, 0x18, 0x00], // 0x74 't'
    [0x00, 0x00, 0xCC, 0xCC, 0xCC, 0xCC, 0x76, 0x00], // 0x75 'u'
    [0x00, 0x00, 0xC6, 0xC6, 0xC6, 0x6C, 0x38, 0x00], // 0x76 'v'
    [0x00, 0x00, 0xC6, 0xD6, 0xD6, 0xFE, 0x6C, 0x00], // 0x77 'w'
    [0x00, 0x00, 0xC6, 0x6C, 0x38, 0x6C, 0xC6, 0x00], // 0x78 'x'
    [0x00, 0x00, 0xC6, 0xC6, 0xC6, 0x7E, 0x06, 0x7C], // 0x79 'y'
    [0x00, 0x00, 0xFE, 0x0C, 0x38, 0x60, 0xFE, 0x00], // 0x7A 'z'
    [0x0E, 0x18, 0x18, 0x70, 0x18, 0x18, 0x0E, 0x00], // 0x7B '{'
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00], // 0x7C '|'
    [0x70, 0x18, 0x18, 0x0E, 0x18, 0x18, 0x70, 0x00], // 0x7D '}'
    [0x76, 0xDC, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x7E '~'
];

fn glyph(ch: u8) -> &'static [u8; 8] {
    if (0x20..=0x7e).contains(&ch) {
        &FONT_8X8[usize::from(ch - 0x20)]
    } else {
        &FONT_8X8[usize::from(b'?' - 0x20)]
    }
}

fn sanitize_ascii(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Unescape `/dev/kmsg` `\x09` tab escapes into spaces.
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1] == b'x'
            && bytes[i + 2] == b'0'
            && bytes[i + 3] == b'9'
        {
            out.push(' ');
            i += 4;
            continue;
        }
        let Some(ch) = raw[i..].chars().next() else {
            break;
        };
        i += ch.len_utf8();
        if ch == '\t' {
            out.push(' ');
        } else if ch.is_control() {
            continue;
        } else if ch.is_ascii() {
            out.push(ch);
        } else {
            out.push('?');
        }
    }
    out
}

/// Parses a single `/dev/kmsg` record (`<prio>,<seq>,<usec>,<flags>;<text>`)
/// into a formatted `[   SS.sss] <text>` line, ignoring structured dict lines.
fn parse_kmsg_record(raw: &str) -> Option<String> {
    let (header, rest) = raw.split_once(';')?;
    let usec = header.split(',').nth(2)?.trim().parse::<u64>().ok()?;
    let first_line = rest.split(['\n', '\r']).next().unwrap_or("");
    let text = sanitize_ascii(first_line);
    if text.trim().is_empty() {
        return None;
    }
    let secs = usec / 1_000_000;
    let millis = (usec % 1_000_000) / 1_000;
    Some(format!("[{secs:5}.{millis:03}] {text}"))
}

fn wrap_line(line: &str, max_cols: usize) -> Vec<String> {
    if max_cols == 0 {
        return Vec::new();
    }
    let clean = sanitize_ascii(line);
    if clean.len() <= max_cols {
        return vec![clean];
    }
    let mut out = Vec::new();
    let mut rest = clean.as_str();
    while rest.len() > max_cols {
        let slice = &rest[..max_cols];
        let min_break = max_cols / 2;
        if let Some(pos) = slice.rfind(' ')
            && pos >= min_break
        {
            out.push(rest[..pos].to_string());
            rest = &rest[pos + 1..];
        } else {
            out.push(slice.to_string());
            rest = &rest[max_cols..];
        }
    }
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
    out
}

struct TextBuffer {
    lines: VecDeque<String>,
    max_cols: usize,
    max_rows: usize,
}

impl TextBuffer {
    fn new(max_cols: usize, max_rows: usize) -> Self {
        Self {
            lines: VecDeque::with_capacity(max_rows),
            max_cols,
            max_rows,
        }
    }

    fn push_text(&mut self, text: &str) -> bool {
        let mut changed = false;
        for physical in text.split('\n') {
            for wrapped in wrap_line(physical, self.max_cols) {
                if self.lines.len() >= self.max_rows {
                    self.lines.pop_front();
                }
                self.lines.push_back(wrapped);
                changed = true;
            }
        }
        changed
    }

    fn get(&self, row: usize) -> Option<&str> {
        self.lines.get(row).map(String::as_str)
    }

    fn clone_lines(&self) -> Vec<String> {
        self.lines.iter().cloned().collect()
    }
}

fn rasterize_glyph(buf: &mut [u8], stride: usize, x: usize, y: usize, ch: u8) {
    let bits = glyph(ch);
    for (gy, &row_bits) in bits.iter().enumerate() {
        let py0 = y + gy * 2;
        let py1 = py0 + 1;
        for gx in 0..CELL_W {
            if (row_bits & (0x80 >> gx)) != 0 {
                let px = x + gx;
                if px < W {
                    if py0 < H {
                        buf[py0 * stride + px] = BLACK;
                    }
                    if py1 < H {
                        buf[py1 * stride + px] = BLACK;
                    }
                }
            }
        }
    }
}

fn rasterize_row(buf: &mut [u8], stride: usize, row: usize, line: Option<&str>) {
    let y = MARGIN_Y + row * CELL_H;
    let start = y * stride;
    let end = (y + CELL_H).min(H) * stride;
    buf[start..end].fill(WHITE);
    if let Some(text) = line {
        for (col, &byte) in text.as_bytes().iter().take(COLS).enumerate() {
            if byte != b' ' {
                rasterize_glyph(buf, stride, MARGIN_X + col * CELL_W, y, byte);
            }
        }
    }
}

fn open_fb() -> Option<File> {
    if !Path::new("/dev/fb0").exists() {
        return None;
    }
    for (file, want) in [
        ("name", "mxc_epdc_fb"),
        ("bits_per_pixel", "8"),
        ("stride", "768"),
    ] {
        let ok = fs::read_to_string(format!("/sys/class/graphics/fb0/{file}"))
            .is_ok_and(|val| val.trim() == want);
        if !ok {
            return None;
        }
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open("/dev/fb0")
        .ok()
}

fn open_kmsg() -> Option<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/kmsg")
        .ok()?;
    let _ = file.seek(SeekFrom::Start(0));
    Some(file)
}

fn send_update(
    fb: &File,
    pixels: &[u8],
    top: usize,
    height: usize,
    full: bool,
    marker: u32,
    gc16_only: &mut bool,
) -> io::Result<()> {
    let start = top * STRIDE;
    let end = (top + height) * STRIDE;
    fb.write_all_at(&pixels[start..end], start as u64)?;
    let desired_waveform = if full || *gc16_only {
        WAVEFORM_MODE_GC16
    } else {
        WAVEFORM_MODE_DU
    };
    let mode = if full {
        UPDATE_MODE_FULL
    } else {
        UPDATE_MODE_PARTIAL
    };
    let issue = |waveform: u32| -> io::Result<()> {
        let mut update = [0u32; 18];
        update[..11].copy_from_slice(&[
            top as u32,
            0,
            W as u32,
            height as u32,
            waveform,
            mode,
            marker,
            0,
            0,
            TEMP_USE_AMBIENT,
            0,
        ]);
        // SAFETY: validated EY21 mxc_epdc_fb accepts this 72-byte mxcfb_update_data struct.
        if unsafe { libc::ioctl(fb.as_raw_fd(), MXCFB_SEND_UPDATE as _, update.as_mut_ptr()) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    match issue(desired_waveform) {
        Ok(()) => Ok(()),
        Err(e)
            if e.raw_os_error() == Some(libc::EINVAL) && desired_waveform != WAVEFORM_MODE_GC16 =>
        {
            *gc16_only = true;
            issue(WAVEFORM_MODE_GC16)
        }
        Err(e) => Err(e),
    }
}

pub struct BootConsole {
    fb: Option<File>,
    kmsg: Option<File>,
    fb_buf: Vec<u8>,
    text: TextBuffer,
    rendered: Vec<String>,
    dirty: bool,
    painted_once: bool,
    gc16_only: bool,
    marker: u32,
}

impl BootConsole {
    pub fn open() -> Self {
        let fb = open_fb();
        let fb_buf = if fb.is_some() {
            vec![WHITE; STRIDE * H]
        } else {
            Vec::new()
        };
        Self {
            fb,
            kmsg: open_kmsg(),
            fb_buf,
            text: TextBuffer::new(COLS, ROWS),
            rendered: Vec::new(),
            dirty: false,
            painted_once: false,
            gc16_only: false,
            marker: 0,
        }
    }

    /// Appends a `folio-boot` milestone or diagnostic line to the console buffer.
    pub fn log(&mut self, msg: &str) {
        if self.text.push_text(&format!("[folio] {msg}")) {
            self.dirty = true;
        }
    }

    /// Drains any new `/dev/kmsg` records and flushes updates to `/dev/fb0`.
    pub fn pump(&mut self) {
        if self.kmsg.is_none() {
            self.kmsg = open_kmsg();
        }
        if let Some(kmsg) = self.kmsg.as_mut() {
            let mut record = [0u8; 4096];
            for _ in 0..MAX_KMSG_PER_PUMP {
                match kmsg.read(&mut record) {
                    Ok(0) => break,
                    Ok(n) => {
                        let raw = String::from_utf8_lossy(&record[..n]);
                        if let Some(formatted) = parse_kmsg_record(&raw)
                            && self.text.push_text(&formatted)
                        {
                            self.dirty = true;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e)
                        if e.kind() == io::ErrorKind::Interrupted
                            || e.raw_os_error() == Some(libc::EPIPE) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
        }
        self.flush();
    }

    /// Renders dirty lines to `/dev/fb0` and triggers an EPDC update.
    pub fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        if self.fb.is_none() {
            self.fb = open_fb();
            if self.fb.is_some() && self.fb_buf.is_empty() {
                self.fb_buf = vec![WHITE; STRIDE * H];
            }
        }
        let Some(fb) = self.fb.as_ref() else {
            return;
        };
        if !self.painted_once {
            self.fb_buf.fill(WHITE);
            for row in 0..ROWS {
                rasterize_row(&mut self.fb_buf, STRIDE, row, self.text.get(row));
            }
            self.marker = self.marker.wrapping_add(1).max(1);
            let _ = send_update(
                fb,
                &self.fb_buf,
                0,
                H,
                true,
                self.marker,
                &mut self.gc16_only,
            );
            self.painted_once = true;
        } else {
            let mut first_diff = None;
            let mut last_diff = 0usize;
            for row in 0..ROWS {
                let curr = self.text.get(row);
                let prev = self.rendered.get(row).map(String::as_str);
                if curr != prev {
                    if first_diff.is_none() {
                        first_diff = Some(row);
                    }
                    last_diff = row;
                }
            }
            if let Some(first) = first_diff {
                for row in first..=last_diff {
                    rasterize_row(&mut self.fb_buf, STRIDE, row, self.text.get(row));
                }
                let top = MARGIN_Y + first * CELL_H;
                let height = (last_diff - first + 1) * CELL_H;
                self.marker = self.marker.wrapping_add(1).max(1);
                let _ = send_update(
                    fb,
                    &self.fb_buf,
                    top,
                    height,
                    false,
                    self.marker,
                    &mut self.gc16_only,
                );
            }
        }
        self.rendered = self.text.clone_lines();
        self.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kmsg_records_and_strips_control_and_dict_lines() {
        assert_eq!(
            parse_kmsg_record("6,0,0,-;Booting Linux on physical CPU 0x0\n"),
            Some("[    0.000] Booting Linux on physical CPU 0x0".to_string())
        );
        assert_eq!(
            parse_kmsg_record(
                "4,42,12543210,-;mmc2:\x07 new\x1b high\\x09speed MMC\n SUBSYSTEM=mmc\n DEVICE=+mmc:mmc2:0001\n"
            ),
            Some("[   12.543] mmc2: new high speed MMC".to_string())
        );
        assert_eq!(parse_kmsg_record("6,1,500,-;   \n"), None);
        assert_eq!(parse_kmsg_record("malformed line without semicolon"), None);
        assert_eq!(parse_kmsg_record("6,1,notanumber,-;text\n"), None);
    }

    #[test]
    fn wraps_lines_cleanly_within_column_budget() {
        assert_eq!(wrap_line("short line", 88), vec!["short line"]);

        let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
        let wrapped = wrap_line(long, 20);
        assert!(wrapped.len() >= 3);
        for part in &wrapped {
            assert!(part.len() <= 20, "exceeded width: {part:?}");
        }
        assert_eq!(wrapped.join(" "), long);

        let token = "A".repeat(25);
        assert_eq!(
            wrap_line(&token, 10),
            vec!["AAAAAAAAAA", "AAAAAAAAAA", "AAAAA"]
        );
    }

    #[test]
    fn ring_buffer_scrolls_and_retains_latest_rows() {
        let mut buf = TextBuffer::new(20, 3);
        for i in 1..=5 {
            assert!(buf.push_text(&format!("line {i}")));
        }
        assert_eq!(buf.clone_lines(), vec!["line 3", "line 4", "line 5"]);
        assert_eq!(buf.get(0), Some("line 3"));
        assert_eq!(buf.get(2), Some("line 5"));
        assert_eq!(buf.get(3), None);
    }

    #[test]
    fn rasterizes_glyphs_with_correct_polarity_and_vertical_scale() {
        let mut fb = vec![WHITE; STRIDE * H];
        // Space leaves background pure white (0).
        rasterize_row(&mut fb, STRIDE, 0, Some(" "));
        assert!(
            fb[MARGIN_Y * STRIDE..(MARGIN_Y + CELL_H) * STRIDE]
                .iter()
                .all(|&px| px == WHITE)
        );

        // 'A' renders black (255) pixels doubled vertically into 8x16 cells.
        rasterize_row(&mut fb, STRIDE, 0, Some("A"));
        let a_bits = glyph(b'A');
        for (gy, &row_bits) in a_bits.iter().enumerate() {
            for gx in 0..CELL_W {
                let expected = if (row_bits & (0x80 >> gx)) != 0 {
                    BLACK
                } else {
                    WHITE
                };
                let px = MARGIN_X + gx;
                let py0 = MARGIN_Y + gy * 2;
                let py1 = py0 + 1;
                assert_eq!(fb[py0 * STRIDE + px], expected);
                assert_eq!(fb[py1 * STRIDE + px], expected);
            }
        }
        // Row padding beyond W remains white.
        assert_eq!(fb[MARGIN_Y * STRIDE + W], WHITE);
    }
}
