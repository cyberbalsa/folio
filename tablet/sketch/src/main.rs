//! Crisp 1-bit monochrome e-ink touch whiteboard and sketchpad for Folio.
use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use fltk::{
    app,
    button::Button,
    draw,
    enums::{Align, Color, ColorDepth, Event, Font, FrameType, Mode},
    frame::Frame,
    prelude::*,
    window::Window,
};
use folio_eink_client::Intent;
use folio_protocol::{Command, send};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

const APP_W: i32 = 758;
const APP_H: i32 = 888;
const TOOLBAR_H: i32 = 64;
const FOOTER_H: i32 = 32;
const CANVAS_W: i32 = APP_W;
const CANVAS_H: i32 = APP_H - TOOLBAR_H - FOOTER_H;
const CANVAS_W_USIZE: usize = CANVAS_W as usize;
const CANVAS_H_USIZE: usize = CANVAS_H as usize;

const BLACK: u8 = 0x00;
const WHITE: u8 = 0xFF;

const FINE_RADIUS: i32 = 1;
const MED_RADIUS: i32 = 2;
const BOLD_RADIUS: i32 = 5;
const ERASE_RADIUS: i32 = 12;

const MAX_UNDO: usize = 10;
const SKETCHES_PER_PAGE: usize = 6;
const THUMB_W: usize = 68;
const THUMB_H: usize = 72;
const MAX_PNG_DIM: usize = 4096;

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PenSize {
    Fine,
    Med,
    Bold,
}

impl PenSize {
    const fn radius(self) -> i32 {
        match self {
            Self::Fine => FINE_RADIUS,
            Self::Med => MED_RADIUS,
            Self::Bold => BOLD_RADIUS,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Fine => "Fine (2px)",
            Self::Med => "Med (5px)",
            Self::Bold => "Bold (10px)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![WHITE; width * height],
        }
    }

    fn is_blank(&self) -> bool {
        self.pixels.iter().all(|&p| p == WHITE)
    }

    fn fill_white(&mut self) {
        self.pixels.fill(WHITE);
    }

    fn stamp_circle(&mut self, cx: i32, cy: i32, radius: i32, color: u8) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        let r = radius.max(0);
        let r2 = r * r;
        let max_x = self.width as i32 - 1;
        let max_y = self.height as i32 - 1;
        let y_min = (cy - r).max(0);
        let y_max = (cy + r).min(max_y);
        let x_min = (cx - r).max(0);
        let x_max = (cx + r).min(max_x);
        if y_min > y_max || x_min > x_max {
            return;
        }
        for y in y_min..=y_max {
            let dy = y - cy;
            let dy2 = dy * dy;
            let row = y as usize * self.width;
            for x in x_min..=x_max {
                let dx = x - cx;
                if dx * dx + dy2 <= r2 {
                    self.pixels[row + x as usize] = color;
                }
            }
        }
    }

    fn draw_stroke(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, radius: i32, color: u8) {
        let mut x = x0;
        let mut y = y0;
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.stamp_circle(x, y, radius, color);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    fn load_grayscale_centered(&mut self, src: &[u8], src_w: usize, src_h: usize) {
        self.fill_white();
        if src_w == 0 || src_h == 0 || src.len() < src_w * src_h {
            return;
        }
        let copy_w = src_w.min(self.width);
        let copy_h = src_h.min(self.height);
        let dst_x0 = (self.width - copy_w) / 2;
        let dst_y0 = (self.height - copy_h) / 2;
        let src_x0 = (src_w - copy_w) / 2;
        let src_y0 = (src_h - copy_h) / 2;
        for y in 0..copy_h {
            let src_row = (src_y0 + y) * src_w + src_x0;
            let dst_row = (dst_y0 + y) * self.width + dst_x0;
            for x in 0..copy_w {
                self.pixels[dst_row + x] = if src[src_row + x] < 128 { BLACK } else { WHITE };
            }
        }
    }
}

#[derive(Debug)]
struct UndoStack {
    cap: usize,
    entries: VecDeque<Vec<u8>>,
}

impl UndoStack {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            entries: VecDeque::with_capacity(cap.max(1)),
        }
    }

    fn push(&mut self, snapshot: Vec<u8>) {
        if self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back(snapshot);
    }

    fn pop(&mut self) -> Option<Vec<u8>> {
        self.entries.pop_back()
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

struct SketchState {
    canvas: Canvas,
    undo: UndoStack,
    pen: PenSize,
    erasing: bool,
    last_point: Option<(i32, i32)>,
}

impl SketchState {
    fn new() -> Self {
        Self {
            canvas: Canvas::new(CANVAS_W_USIZE, CANVAS_H_USIZE),
            undo: UndoStack::new(MAX_UNDO),
            pen: PenSize::Med,
            erasing: false,
            last_point: None,
        }
    }

    fn active_brush(&self) -> (i32, u8) {
        if self.erasing {
            (ERASE_RADIUS, WHITE)
        } else {
            (self.pen.radius(), BLACK)
        }
    }

    fn push_undo(&mut self) {
        self.undo.push(self.canvas.pixels.clone());
    }

    fn begin_stroke(&mut self, x: i32, y: i32) {
        self.push_undo();
        let (radius, color) = self.active_brush();
        self.canvas.stamp_circle(x, y, radius, color);
        self.last_point = Some((x, y));
    }

    fn continue_stroke(&mut self, x: i32, y: i32) {
        let (radius, color) = self.active_brush();
        if let Some((px, py)) = self.last_point {
            self.canvas.draw_stroke(px, py, x, y, radius, color);
        } else {
            self.canvas.stamp_circle(x, y, radius, color);
        }
        self.last_point = Some((x, y));
    }

    fn end_stroke(&mut self, x: i32, y: i32) {
        if let Some((px, py)) = self.last_point.take()
            && (px != x || py != y)
        {
            let (radius, color) = self.active_brush();
            self.canvas.draw_stroke(px, py, x, y, radius, color);
        }
    }

    fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.canvas.pixels = prev;
        self.last_point = None;
        true
    }

    fn clear(&mut self) -> bool {
        if self.canvas.is_blank() {
            return false;
        }
        self.push_undo();
        self.canvas.fill_white();
        self.last_point = None;
        true
    }

    fn load_grayscale(&mut self, src: &[u8], src_w: usize, src_h: usize) {
        self.push_undo();
        self.canvas.load_grayscale_centered(src, src_w, src_h);
        self.last_point = None;
    }

    fn tool_summary(&self) -> String {
        let tool = if self.erasing {
            "Eraser (24px)"
        } else {
            self.pen.label()
        };
        format!("{tool}   /   Undo: {}/{MAX_UNDO}", self.undo.len())
    }
}

type SharedSketch = Rc<RefCell<SketchState>>;

const fn make_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            if (c & 1) != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = make_crc32_table();

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = CRC32_TABLE[idx] ^ (crc >> 8);
    }
    crc
}

#[cfg(test)]
fn crc32(bytes: &[u8]) -> u32 {
    crc32_update(0xFFFF_FFFF, bytes) ^ 0xFFFF_FFFF
}

fn png_chunk_crc(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let crc = crc32_update(0xFFFF_FFFF, chunk_type);
    crc32_update(crc, data) ^ 0xFFFF_FFFF
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).expect("PNG chunk fits in u32");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = png_chunk_crc(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encodes an 8-bit grayscale pixel buffer as a standard PNG file.
fn encode_grayscale_png(width: usize, height: usize, pixels: &[u8]) -> Result<Vec<u8>> {
    ensure!(width > 0 && height > 0, "PNG dimensions must be positive");
    ensure!(
        pixels.len() == width.saturating_mul(height),
        "pixel buffer size does not match dimensions"
    );
    let w_u32 = u32::try_from(width).context("PNG width exceeds u32")?;
    let h_u32 = u32::try_from(height).context("PNG height exceeds u32")?;

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w_u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h_u32.to_be_bytes());
    ihdr[8] = 8; // bit depth: 8
    ihdr[9] = 0; // color type: grayscale
    ihdr[10] = 0; // compression: deflate
    ihdr[11] = 0; // filter: adaptive
    ihdr[12] = 0; // interlace: none

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    for row in pixels.chunks_exact(width) {
        encoder.write_all(&[0u8])?; // filter type 0 (None)
        encoder.write_all(row)?;
    }
    let idat = encoder.finish()?;

    let mut out = Vec::with_capacity(PNG_SIGNATURE.len() + 25 + idat.len() + 24);
    out.extend_from_slice(&PNG_SIGNATURE);
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &idat);
    write_png_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = i32::from(a);
    let b = i32::from(b);
    let c = i32::from(c);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// Decodes a non-interlaced 8-bit PNG (grayscale, RGB, GA, or RGBA) into 8-bit grayscale.
fn decode_png_gray(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>)> {
    ensure!(
        bytes.len() >= PNG_SIGNATURE.len() && bytes[..8] == PNG_SIGNATURE,
        "not a PNG file"
    );
    let mut pos = 8usize;
    let mut width = 0usize;
    let mut height = 0usize;
    let mut color_type = 0u8;
    let mut saw_ihdr = false;
    let mut saw_iend = false;
    let mut idat = Vec::new();

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into()?) as usize;
        let chunk_type: [u8; 4] = bytes[pos + 4..pos + 8].try_into()?;
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(len)
            .context("PNG chunk length overflow")?;
        let crc_end = data_end.checked_add(4).context("PNG chunk CRC overflow")?;
        ensure!(crc_end <= bytes.len(), "truncated PNG chunk");

        let data = &bytes[data_start..data_end];
        let stored_crc = u32::from_be_bytes(bytes[data_end..crc_end].try_into()?);
        let actual_crc = png_chunk_crc(&chunk_type, data);
        ensure!(stored_crc == actual_crc, "corrupt PNG chunk CRC");

        match &chunk_type {
            b"IHDR" => {
                ensure!(data.len() == 13, "invalid IHDR length");
                width = u32::from_be_bytes(data[0..4].try_into()?) as usize;
                height = u32::from_be_bytes(data[4..8].try_into()?) as usize;
                let bit_depth = data[8];
                color_type = data[9];
                let compression = data[10];
                let filter = data[11];
                let interlace = data[12];
                ensure!(
                    width > 0 && height > 0 && width <= MAX_PNG_DIM && height <= MAX_PNG_DIM,
                    "unsupported PNG dimensions"
                );
                ensure!(bit_depth == 8, "unsupported PNG bit depth {bit_depth}");
                ensure!(
                    matches!(color_type, 0 | 2 | 4 | 6),
                    "unsupported PNG color type {color_type}"
                );
                ensure!(
                    compression == 0 && filter == 0 && interlace == 0,
                    "unsupported PNG header flags"
                );
                saw_ihdr = true;
            }
            b"IDAT" => {
                ensure!(saw_ihdr, "IDAT before IHDR");
                idat.extend_from_slice(data);
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
        pos = crc_end;
    }

    ensure!(saw_ihdr && saw_iend, "incomplete PNG stream");
    let bpp = match color_type {
        0 => 1usize,
        2 => 3usize,
        4 => 2usize,
        6 => 4usize,
        _ => bail!("unsupported color type"),
    };
    let stride = width.checked_mul(bpp).context("PNG stride overflow")?;
    let expected_raw = height
        .checked_mul(stride + 1)
        .context("PNG buffer overflow")?;

    let mut decoder = ZlibDecoder::new(&idat[..]);
    let mut raw = Vec::with_capacity(expected_raw);
    decoder.read_to_end(&mut raw)?;
    ensure!(raw.len() == expected_raw, "unexpected PNG scanline length");

    let mut prev_row = vec![0u8; stride];
    let mut curr_row = vec![0u8; stride];
    let mut gray = Vec::with_capacity(width * height);

    for y in 0..height {
        let line = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
        let filter = line[0];
        let src = &line[1..];
        match filter {
            0 => curr_row.copy_from_slice(src),
            1 => {
                for i in 0..stride {
                    let left = if i >= bpp { curr_row[i - bpp] } else { 0 };
                    curr_row[i] = src[i].wrapping_add(left);
                }
            }
            2 => {
                for i in 0..stride {
                    curr_row[i] = src[i].wrapping_add(prev_row[i]);
                }
            }
            3 => {
                for i in 0..stride {
                    let left = if i >= bpp { curr_row[i - bpp] } else { 0 };
                    let up = prev_row[i];
                    let avg = ((u16::from(left) + u16::from(up)) / 2) as u8;
                    curr_row[i] = src[i].wrapping_add(avg);
                }
            }
            4 => {
                for i in 0..stride {
                    let left = if i >= bpp { curr_row[i - bpp] } else { 0 };
                    let up = prev_row[i];
                    let up_left = if i >= bpp { prev_row[i - bpp] } else { 0 };
                    curr_row[i] = src[i].wrapping_add(paeth_predictor(left, up, up_left));
                }
            }
            _ => bail!("unsupported PNG scanline filter {filter}"),
        }

        match color_type {
            0 => gray.extend_from_slice(&curr_row),
            2 => {
                for i in 0..width {
                    let base = i * 3;
                    let luma = (u16::from(curr_row[base]) * 77
                        + u16::from(curr_row[base + 1]) * 150
                        + u16::from(curr_row[base + 2]) * 29)
                        >> 8;
                    gray.push(luma as u8);
                }
            }
            4 => {
                for i in 0..width {
                    let base = i * 2;
                    let alpha = u16::from(curr_row[base + 1]);
                    let blended = (u16::from(curr_row[base]) * alpha + 255 * (255 - alpha)) / 255;
                    gray.push(blended as u8);
                }
            }
            6 => {
                for i in 0..width {
                    let base = i * 4;
                    let luma = (u16::from(curr_row[base]) * 77
                        + u16::from(curr_row[base + 1]) * 150
                        + u16::from(curr_row[base + 2]) * 29)
                        >> 8;
                    let alpha = u16::from(curr_row[base + 3]);
                    let blended = (luma * alpha + 255 * (255 - alpha)) / 255;
                    gray.push(blended as u8);
                }
            }
            _ => unreachable!(),
        }
        prev_row.copy_from_slice(&curr_row);
    }

    Ok((width, height, gray))
}

/// Scales a grayscale image to fit within `(max_w, max_h)` using min-pooling so thin ink strokes
/// remain visible on 1-bit monochrome e-ink thumbnails and previews.
fn scale_grayscale_fit(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    max_w: usize,
    max_h: usize,
) -> (usize, usize, Vec<u8>) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 || src.len() < src_w * src_h {
        return (1, 1, vec![WHITE]);
    }
    let (dst_w, dst_h) = if src_w * max_h >= src_h * max_w {
        let w = max_w.min(src_w).max(1);
        let h = ((src_h * w) / src_w).max(1).min(max_h);
        (w, h)
    } else {
        let h = max_h.min(src_h).max(1);
        let w = ((src_w * h) / src_h).max(1).min(max_w);
        (w, h)
    };

    let mut out = vec![WHITE; dst_w * dst_h];
    for dy in 0..dst_h {
        let sy0 = dy * src_h / dst_h;
        let sy1 = ((dy + 1) * src_h / dst_h).max(sy0 + 1).min(src_h);
        for dx in 0..dst_w {
            let sx0 = dx * src_w / dst_w;
            let sx1 = ((dx + 1) * src_w / dst_w).max(sx0 + 1).min(src_w);
            let mut min_val = WHITE;
            'block: for sy in sy0..sy1 {
                let row = sy * src_w;
                for sx in sx0..sx1 {
                    let v = src[row + sx];
                    if v < min_val {
                        min_val = v;
                        if min_val == BLACK {
                            break 'block;
                        }
                    }
                }
            }
            out[dy * dst_w + dx] = if min_val < 128 { BLACK } else { WHITE };
        }
    }
    (dst_w, dst_h, out)
}

/// Converts Unix timestamp seconds to `(year, month, day, hour, minute, second)` in UTC.
fn utc_ymdhms(unix_secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let secs_of_day = (unix_secs % 86_400) as u32;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day, hour, minute, second)
}

fn next_sketch_path_at(dir: &Path, now: SystemTime) -> PathBuf {
    if let Ok(dur) = now.duration_since(UNIX_EPOCH) {
        let (y, mo, d, h, mi, s) = utc_ymdhms(dur.as_secs());
        if y >= 2020 {
            let base = format!("sketch-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}");
            let first = dir.join(format!("{base}.png"));
            if !first.exists() {
                return first;
            }
            for suffix in 2..=999 {
                let candidate = dir.join(format!("{base}-{suffix}.png"));
                if !candidate.exists() {
                    return candidate;
                }
            }
        }
    }
    for n in 1..=9999 {
        let candidate = dir.join(format!("sketch-{n:03}.png"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("sketch-{}.png", std::process::id()))
}

fn save_sketch_png(dir: &Path, canvas: &Canvas) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = next_sketch_path_at(dir, SystemTime::now());
    let png = encode_grayscale_png(canvas.width, canvas.height, &canvas.pixels)?;
    let tmp = path.with_extension(format!("png.tmp.{}", std::process::id()));
    fs::write(&tmp, &png)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SketchItem {
    path: PathBuf,
    title: String,
    bytes: u64,
    modified: SystemTime,
}

fn is_png_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
}

fn list_sketches_in(dir: &Path) -> Vec<SketchItem> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<SketchItem> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_png_file(path))
        .map(|path| {
            let meta = fs::metadata(&path).ok();
            let modified = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .unwrap_or(UNIX_EPOCH);
            let bytes = meta.map_or(0, |m| m.len());
            SketchItem {
                title: folio_core::title(&path),
                path,
                bytes,
                modified,
            }
        })
        .collect();
    items.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| b.title.cmp(&a.title))
    });
    items
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn format_kb(bytes: u64) -> String {
    let kb = bytes.div_ceil(1024).max(1);
    format!("{kb} KB")
}

#[derive(Clone)]
enum Action {
    SelectPen(PenSize),
    ToggleErase,
    Undo,
    Clear,
    Save,
    StrokeFinished,
    OpenGallery(usize),
    Preview(PathBuf),
    LoadSketch(PathBuf),
    DeleteSketch(PathBuf),
    BackToCanvas,
}

enum View {
    Canvas,
    Gallery { page: usize },
    Preview { page: usize },
}

struct CanvasUi {
    fine_btn: Button,
    med_btn: Button,
    bold_btn: Button,
    erase_btn: Button,
    canvas_frame: Frame,
    footer: Frame,
}

impl CanvasUi {
    fn sync_tool_buttons(&mut self, state: &SketchState) {
        style_toggle(
            &mut self.fine_btn,
            !state.erasing && state.pen == PenSize::Fine,
        );
        style_toggle(
            &mut self.med_btn,
            !state.erasing && state.pen == PenSize::Med,
        );
        style_toggle(
            &mut self.bold_btn,
            !state.erasing && state.pen == PenSize::Bold,
        );
        style_toggle(&mut self.erase_btn, state.erasing);
    }

    fn set_footer(&mut self, text: &str) {
        self.footer.set_label(text);
        self.footer.redraw();
    }
}

fn style_toggle(b: &mut Button, active: bool) {
    if active {
        b.set_color(Color::Black);
        b.set_label_color(Color::White);
    } else {
        b.set_color(Color::White);
        b.set_label_color(Color::Black);
    }
    b.redraw();
}

fn label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, bold: bool) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    if bold {
        f.set_label_font(Font::HelveticaBold);
    }
    f.set_align(Align::Left | Align::Inside | Align::Clip);
    f
}

fn button(x: i32, y: i32, w: i32, h: i32, text: &str, primary: bool) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(text);
    b.set_label_size(19);
    b.set_label_font(Font::HelveticaBold);
    b.set_frame(FrameType::BorderBox);
    b.clear_visible_focus();
    if primary {
        b.set_color(Color::Black);
        b.set_label_color(Color::White);
    } else {
        b.set_color(Color::White);
        b.set_label_color(Color::Black);
    }
    b
}

fn divider(x: i32, y: i32, w: i32, h: i32) {
    let mut bar = Frame::new(x, y, w, h, None);
    bar.set_frame(FrameType::FlatBox);
    bar.set_color(Color::Black);
}

fn set_intent(w: &Window, intent: Intent) {
    if let Err(e) = folio_eink_client::hint(w, intent, None, false) {
        eprintln!("Optional e-paper hints unavailable: {e}");
    }
}

fn paint_canvas(
    w: &mut Window,
    sketch: &SharedSketch,
    status: &str,
    s: app::Sender<Action>,
) -> CanvasUi {
    w.clear();
    w.begin();

    let (pen, erasing, default_footer) = {
        let st = sketch.borrow();
        let footer = if status.is_empty() {
            format!("{}   /   Ready", st.tool_summary())
        } else {
            format!("{}   /   {status}", st.tool_summary())
        };
        (st.pen, st.erasing, footer)
    };

    let mut fine_btn = button(8, 6, 78, 52, "Fine", !erasing && pen == PenSize::Fine);
    fine_btn.emit(s, Action::SelectPen(PenSize::Fine));

    let mut med_btn = button(92, 6, 78, 52, "Med", !erasing && pen == PenSize::Med);
    med_btn.emit(s, Action::SelectPen(PenSize::Med));

    let mut bold_btn = button(176, 6, 78, 52, "Bold", !erasing && pen == PenSize::Bold);
    bold_btn.emit(s, Action::SelectPen(PenSize::Bold));

    let mut erase_btn = button(260, 6, 92, 52, "Erase", erasing);
    erase_btn.emit(s, Action::ToggleErase);

    let mut undo_btn = button(358, 6, 84, 52, "Undo", false);
    undo_btn.emit(s, Action::Undo);

    let mut clear_btn = button(448, 6, 88, 52, "Clear", false);
    clear_btn.emit(s, Action::Clear);

    let mut save_btn = button(542, 6, 84, 52, "Save", false);
    save_btn.emit(s, Action::Save);

    let mut gallery_btn = button(632, 6, 118, 52, "Gallery", false);
    gallery_btn.emit(s, Action::OpenGallery(0));

    divider(0, TOOLBAR_H - 2, APP_W, 2);

    let mut canvas_frame = Frame::new(0, TOOLBAR_H, CANVAS_W, CANVAS_H, None);
    let draw_state = Rc::clone(sketch);
    canvas_frame.draw(move |f| {
        let st = draw_state.borrow();
        let _ = draw::draw_image(
            &st.canvas.pixels,
            f.x(),
            f.y(),
            CANVAS_W,
            CANVAS_H,
            ColorDepth::L8,
        );
    });

    let handle_state = Rc::clone(sketch);
    canvas_frame.handle(move |f, ev| match ev {
        Event::Push => {
            let cx = app::event_x() - f.x();
            let cy = app::event_y() - f.y();
            handle_state.borrow_mut().begin_stroke(cx, cy);
            f.redraw();
            true
        }
        Event::Drag => {
            let cx = app::event_x() - f.x();
            let cy = app::event_y() - f.y();
            handle_state.borrow_mut().continue_stroke(cx, cy);
            f.redraw();
            true
        }
        Event::Released => {
            let cx = app::event_x() - f.x();
            let cy = app::event_y() - f.y();
            handle_state.borrow_mut().end_stroke(cx, cy);
            f.redraw();
            s.send(Action::StrokeFinished);
            true
        }
        _ => false,
    });

    divider(0, TOOLBAR_H + CANVAS_H, APP_W, 1);

    let mut footer = label(
        12,
        TOOLBAR_H + CANVAS_H + 2,
        APP_W - 24,
        FOOTER_H - 3,
        &default_footer,
        16,
        false,
    );
    footer.set_frame(FrameType::FlatBox);
    footer.set_color(Color::White);

    w.end();
    w.redraw();
    set_intent(w, Intent::Typing);
    let _ = send(&Command::Input(false));

    CanvasUi {
        fine_btn,
        med_btn,
        bold_btn,
        erase_btn,
        canvas_frame,
        footer,
    }
}

fn load_thumbnail(path: &Path, max_w: usize, max_h: usize) -> Option<(usize, usize, Vec<u8>)> {
    let bytes = fs::read(path).ok()?;
    let (w, h, gray) = decode_png_gray(&bytes).ok()?;
    Some(scale_grayscale_fit(&gray, w, h, max_w, max_h))
}

fn paint_gallery(
    w: &mut Window,
    sketches: &[SketchItem],
    page: usize,
    status: &str,
    s: app::Sender<Action>,
) {
    w.clear();
    w.begin();

    label(36, 16, 480, 64, "Sketch Gallery", 38, true);
    let mut back_btn = button(574, 18, 148, 58, "Back", true);
    back_btn.set_label_size(21);
    back_btn.emit(s, Action::BackToCanvas);

    if sketches.is_empty() {
        label(
            36,
            180,
            686,
            80,
            "No saved sketches yet. Draw on the canvas and tap Save.",
            24,
            false,
        );
    } else {
        let start = page * SKETCHES_PER_PAGE;
        for (i, item) in sketches
            .iter()
            .skip(start)
            .take(SKETCHES_PER_PAGE)
            .enumerate()
        {
            let y = 104 + i as i32 * 108;
            let thumb = load_thumbnail(&item.path, THUMB_W, THUMB_H);

            let mut card = button(36, y, 560, 96, "", false);
            card.draw(move |b| {
                draw::set_draw_color(Color::White);
                draw::draw_rectf(b.x(), b.y(), b.w(), b.h());
                draw::set_draw_color(Color::Black);
                draw::draw_rect(b.x(), b.y(), b.w(), b.h());

                let tx = b.x() + 10;
                let ty = b.y() + 10;
                let tw = THUMB_W as i32 + 4;
                let th = THUMB_H as i32 + 4;
                draw::draw_rect(tx, ty, tw, th);
                if let Some((iw, ih, ref buf)) = thumb {
                    let ox = tx + (tw - iw as i32) / 2;
                    let oy = ty + (th - ih as i32) / 2;
                    let _ = draw::draw_image(buf, ox, oy, iw as i32, ih as i32, ColorDepth::L8);
                }
            });
            card.emit(s, Action::Preview(item.path.clone()));

            label(
                132,
                y + 12,
                452,
                38,
                &truncate_text(&item.title, 26),
                24,
                true,
            );
            label(
                132,
                y + 52,
                452,
                32,
                &format!("{}   /   Tap to preview", format_kb(item.bytes)),
                18,
                false,
            );

            let mut load_btn = button(606, y, 116, 96, "Load", false);
            load_btn.set_label_size(20);
            load_btn.emit(s, Action::LoadSketch(item.path.clone()));
        }

        let pages = sketches.len().div_ceil(SKETCHES_PER_PAGE).max(1);
        if pages > 1 {
            if page > 0 {
                let mut prev = button(36, 764, 178, 62, "Previous", false);
                prev.set_label_size(21);
                prev.emit(s, Action::OpenGallery(page - 1));
            }
            let mut counter = Frame::new(236, 764, 286, 62, None);
            counter.set_label(&format!("Page {}  /  {}", page + 1, pages));
            counter.set_label_size(22);
            counter.set_label_font(Font::HelveticaBold);
            if page + 1 < pages {
                let mut next = button(544, 764, 178, 62, "Next", false);
                next.set_label_size(21);
                next.emit(s, Action::OpenGallery(page + 1));
            }
        }
    }

    if !status.is_empty() {
        label(36, 840, 686, 38, status, 19, true);
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
    let _ = send(&Command::Input(false));
}

fn paint_preview(w: &mut Window, path: &Path, page: usize, s: app::Sender<Action>) {
    w.clear();
    w.begin();

    let title = truncate_text(&folio_core::title(path), 19);
    label(14, 8, 354, 48, &title, 24, true);

    let mut load_btn = button(376, 6, 128, 52, "Load", true);
    load_btn.emit(s, Action::LoadSketch(path.to_path_buf()));

    let mut del_btn = button(512, 6, 112, 52, "Delete", false);
    del_btn.emit(s, Action::DeleteSketch(path.to_path_buf()));

    let mut back_btn = button(632, 6, 118, 52, "Back", false);
    back_btn.emit(s, Action::OpenGallery(page));

    divider(0, TOOLBAR_H - 2, APP_W, 2);

    let raw_bytes = fs::read(path);
    let file_size = raw_bytes.as_ref().map_or(0, |b| b.len() as u64);
    let decoded = raw_bytes
        .context("Failed to read sketch")
        .and_then(|bytes| decode_png_gray(&bytes));

    let preview_box_w = (APP_W - 32) as usize;
    let preview_box_h = (CANVAS_H - 24) as usize;

    let footer_text = match &decoded {
        Ok((img_w, img_h, _)) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!(
                "{name}   /   {img_w}x{img_h}   /   {}",
                format_kb(file_size)
            )
        }
        Err(e) => format!("Preview unavailable: {e}"),
    };

    let scaled = decoded
        .ok()
        .map(|(iw, ih, gray)| scale_grayscale_fit(&gray, iw, ih, preview_box_w, preview_box_h));

    let mut body = Frame::new(0, TOOLBAR_H, CANVAS_W, CANVAS_H, None);
    body.draw(move |f| {
        draw::set_draw_color(Color::White);
        draw::draw_rectf(f.x(), f.y(), f.w(), f.h());
        if let Some((pw, ph, ref buf)) = scaled {
            let ox = f.x() + (f.w() - pw as i32) / 2;
            let oy = f.y() + (f.h() - ph as i32) / 2;
            let _ = draw::draw_image(buf, ox, oy, pw as i32, ph as i32, ColorDepth::L8);
            draw::set_draw_color(Color::Black);
            draw::draw_rect(ox - 1, oy - 1, pw as i32 + 2, ph as i32 + 2);
        } else {
            draw::set_draw_color(Color::Black);
            draw::set_font(Font::Helvetica, 24);
            draw::draw_text("Unable to decode PNG image.", f.x() + 40, f.y() + 120);
        }
    });

    divider(0, TOOLBAR_H + CANVAS_H, APP_W, 1);

    let mut footer = label(
        12,
        TOOLBAR_H + CANVAS_H + 2,
        APP_W - 24,
        FOOTER_H - 3,
        &footer_text,
        16,
        false,
    );
    footer.set_frame(FrameType::FlatBox);
    footer.set_color(Color::White);

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
    let _ = send(&Command::Input(false));
}

fn main() -> Result<()> {
    let dir = folio_core::notes_dir();
    let _ = fs::create_dir_all(&dir);

    let application = app::App::default();
    let _ = app::set_visual(Mode::Rgb8);
    app::background(255, 255, 255);
    let (s, r) = app::channel::<Action>();

    let mut w = Window::new(0, 0, APP_W, APP_H, "Sketch");
    w.set_xclass("org.folio.sketch");
    w.set_border(false);
    w.set_color(Color::White);
    w.end();
    w.set_callback(|_| {
        if app::event() == Event::Close {
            app::quit();
        }
    });
    w.show();

    let sketch: SharedSketch = Rc::new(RefCell::new(SketchState::new()));
    let mut canvas_ui = Some(paint_canvas(&mut w, &sketch, "", s));
    let mut view = View::Canvas;
    let mut sketches = Vec::new();

    while application.wait() {
        if let Some(action) = r.recv() {
            match action {
                Action::SelectPen(size) => {
                    let summary = {
                        let mut st = sketch.borrow_mut();
                        st.pen = size;
                        st.erasing = false;
                        format!("{}   /   Ready", st.tool_summary())
                    };
                    if let Some(ui) = canvas_ui.as_mut() {
                        ui.sync_tool_buttons(&sketch.borrow());
                        ui.set_footer(&summary);
                    }
                }
                Action::ToggleErase => {
                    let summary = {
                        let mut st = sketch.borrow_mut();
                        st.erasing = !st.erasing;
                        format!("{}   /   Ready", st.tool_summary())
                    };
                    if let Some(ui) = canvas_ui.as_mut() {
                        ui.sync_tool_buttons(&sketch.borrow());
                        ui.set_footer(&summary);
                    }
                }
                Action::Undo => {
                    let (undone, summary) = {
                        let mut st = sketch.borrow_mut();
                        let ok = st.undo();
                        let msg = if ok { "Undone" } else { "Nothing to undo" };
                        (ok, format!("{}   /   {msg}", st.tool_summary()))
                    };
                    if let Some(ui) = canvas_ui.as_mut() {
                        if undone {
                            ui.canvas_frame.redraw();
                        }
                        ui.set_footer(&summary);
                    }
                }
                Action::Clear => {
                    let (cleared, summary) = {
                        let mut st = sketch.borrow_mut();
                        let ok = st.clear();
                        let msg = if ok {
                            "Canvas cleared (tap Undo to restore)"
                        } else {
                            "Canvas is already blank"
                        };
                        (ok, format!("{}   /   {msg}", st.tool_summary()))
                    };
                    if let Some(ui) = canvas_ui.as_mut() {
                        if cleared {
                            ui.canvas_frame.redraw();
                        }
                        ui.set_footer(&summary);
                    }
                }
                Action::Save => {
                    let summary = {
                        let st = sketch.borrow();
                        match save_sketch_png(&dir, &st.canvas) {
                            Ok(saved) => {
                                let name = saved
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| "sketch.png".into());
                                format!("{}   /   Saved {name}", st.tool_summary())
                            }
                            Err(e) => format!("{}   /   Save failed: {e}", st.tool_summary()),
                        }
                    };
                    if let Some(ui) = canvas_ui.as_mut() {
                        ui.set_footer(&summary);
                    }
                }
                Action::StrokeFinished => {
                    if matches!(view, View::Canvas)
                        && let Some(ui) = canvas_ui.as_mut()
                    {
                        let summary = format!("{}   /   Ready", sketch.borrow().tool_summary());
                        ui.set_footer(&summary);
                    }
                }
                Action::OpenGallery(page) => {
                    canvas_ui = None;
                    sketches = list_sketches_in(&dir);
                    let max_page = sketches.len().saturating_sub(1) / SKETCHES_PER_PAGE;
                    let page = page.min(max_page);
                    view = View::Gallery { page };
                    paint_gallery(&mut w, &sketches, page, "", s);
                }
                Action::Preview(path) => {
                    let page = match view {
                        View::Gallery { page } | View::Preview { page } => page,
                        View::Canvas => 0,
                    };
                    canvas_ui = None;
                    view = View::Preview { page };
                    paint_preview(&mut w, &path, page, s);
                }
                Action::LoadSketch(path) => {
                    let result = fs::read(&path)
                        .context("Read failed")
                        .and_then(|bytes| decode_png_gray(&bytes));
                    match result {
                        Ok((iw, ih, gray)) => {
                            sketch.borrow_mut().load_grayscale(&gray, iw, ih);
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "sketch".into());
                            view = View::Canvas;
                            canvas_ui =
                                Some(paint_canvas(&mut w, &sketch, &format!("Loaded {name}"), s));
                        }
                        Err(e) => {
                            let page = match view {
                                View::Gallery { page } | View::Preview { page } => page,
                                View::Canvas => 0,
                            };
                            view = View::Gallery { page };
                            paint_gallery(&mut w, &sketches, page, &format!("Load failed: {e}"), s);
                        }
                    }
                }
                Action::DeleteSketch(path) => {
                    let msg = match fs::remove_file(&path) {
                        Ok(()) => "Sketch deleted.".into(),
                        Err(e) => format!("Delete failed: {e}"),
                    };
                    sketches = list_sketches_in(&dir);
                    let max_page = sketches.len().saturating_sub(1) / SKETCHES_PER_PAGE;
                    let page = match view {
                        View::Preview { page } | View::Gallery { page } => page.min(max_page),
                        View::Canvas => 0,
                    };
                    view = View::Gallery { page };
                    paint_gallery(&mut w, &sketches, page, &msg, s);
                }
                Action::BackToCanvas => {
                    view = View::Canvas;
                    canvas_ui = Some(paint_canvas(&mut w, &sketch, "", s));
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn bresenham_and_brush_stamp_rasterize_strokes() {
        let mut canvas = Canvas::new(40, 40);
        assert!(canvas.is_blank());

        // Fine stroke across a diagonal.
        canvas.draw_stroke(2, 3, 20, 15, FINE_RADIUS, BLACK);
        assert_eq!(canvas.pixels[3 * 40 + 2], BLACK);
        assert_eq!(canvas.pixels[15 * 40 + 20], BLACK);
        // Strictly 1-bit pure black / pure white.
        assert!(canvas.pixels.iter().all(|&p| p == BLACK || p == WHITE));

        // Reverse-direction vertical stroke with Bold brush and out-of-bounds clamping.
        canvas.draw_stroke(39, 38, 39, 2, BOLD_RADIUS, BLACK);
        assert_eq!(canvas.pixels[20 * 40 + 39], BLACK);
        assert_eq!(canvas.pixels[20 * 40 + 35], BLACK);

        // Erase sweep over the first stroke restores pure white.
        canvas.draw_stroke(2, 3, 20, 15, ERASE_RADIUS, WHITE);
        assert_eq!(canvas.pixels[3 * 40 + 2], WHITE);
        assert_eq!(canvas.pixels[9 * 40 + 11], WHITE);
        assert_eq!(canvas.pixels[15 * 40 + 20], WHITE);

        // Single-point stamp works without looping forever.
        canvas.draw_stroke(10, 10, 10, 10, MED_RADIUS, BLACK);
        assert_eq!(canvas.pixels[10 * 40 + 10], BLACK);
        assert_eq!(canvas.pixels[10 * 40 + 12], BLACK);
        assert_eq!(canvas.pixels[10 * 40 + 13], WHITE);
    }

    #[test]
    fn undo_stack_push_pop_and_cap() {
        let mut stack = UndoStack::new(MAX_UNDO);
        assert_eq!(stack.len(), 0);
        assert_eq!(stack.pop(), None);

        for i in 0u8..15 {
            stack.push(vec![i; 4]);
        }
        assert_eq!(stack.len(), MAX_UNDO);

        // Expect snapshots 14 down to 5 in LIFO order; 0..5 were evicted.
        for expected in (5u8..15).rev() {
            assert_eq!(stack.pop(), Some(vec![expected; 4]));
        }
        assert_eq!(stack.pop(), None);

        // Verify Clear is undoable on SketchState.
        let mut state = SketchState::new();
        assert!(!state.clear());
        state.begin_stroke(100, 100);
        state.continue_stroke(120, 110);
        state.end_stroke(120, 110);
        let drawn = state.canvas.pixels.clone();
        assert!(!state.canvas.is_blank());

        assert!(state.clear());
        assert!(state.canvas.is_blank());
        assert!(state.undo());
        assert_eq!(state.canvas.pixels, drawn);
    }

    #[test]
    fn png_encoder_produces_valid_standard_grayscale_png() {
        // IEEE 802.3 CRC-32 standard check vector.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

        let w = 23usize;
        let h = 17usize;
        let mut canvas = Canvas::new(w, h);
        canvas.draw_stroke(1, 1, 21, 15, FINE_RADIUS, BLACK);
        canvas.draw_stroke(20, 2, 3, 14, MED_RADIUS, BLACK);

        let png = encode_grayscale_png(w, h, &canvas.pixels).unwrap();

        // 1. Signature
        assert_eq!(&png[..8], &PNG_SIGNATURE);

        // 2. Parse chunks and verify every CRC32, IHDR, IDAT, and IEND.
        let mut pos = 8usize;
        let mut chunks = Vec::new();
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let chunk_type: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
            let data = &png[pos + 8..pos + 8 + len];
            let stored_crc =
                u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            assert_eq!(
                stored_crc,
                png_chunk_crc(&chunk_type, data),
                "CRC mismatch for chunk {:?}",
                std::str::from_utf8(&chunk_type)
            );
            chunks.push((chunk_type, data.to_vec()));
            pos += 12 + len;
        }
        assert_eq!(pos, png.len());
        assert_eq!(chunks.len(), 3);

        // IHDR
        assert_eq!(&chunks[0].0, b"IHDR");
        let ihdr = &chunks[0].1;
        assert_eq!(ihdr.len(), 13);
        assert_eq!(u32::from_be_bytes(ihdr[0..4].try_into().unwrap()), w as u32);
        assert_eq!(u32::from_be_bytes(ihdr[4..8].try_into().unwrap()), h as u32);
        assert_eq!(&ihdr[8..13], &[8, 0, 0, 0, 0]);

        // IDAT zlib stream decompresses to exact scanlines with leading filter byte 0.
        assert_eq!(&chunks[1].0, b"IDAT");
        let mut raw = Vec::new();
        ZlibDecoder::new(&chunks[1].1[..])
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(raw.len(), h * (1 + w));
        for y in 0..h {
            let scanline = &raw[y * (1 + w)..(y + 1) * (1 + w)];
            assert_eq!(scanline[0], 0, "expected filter byte 0 on row {y}");
            assert_eq!(&scanline[1..], &canvas.pixels[y * w..(y + 1) * w]);
        }

        // IEND
        assert_eq!(&chunks[2].0, b"IEND");
        assert!(chunks[2].1.is_empty());
        assert_eq!(png_chunk_crc(b"IEND", &[]), 0xAE42_6082);

        // Full roundtrip through our pure-Rust PNG decoder.
        let (dec_w, dec_h, dec_pixels) = decode_png_gray(&png).unwrap();
        assert_eq!((dec_w, dec_h), (w, h));
        assert_eq!(dec_pixels, canvas.pixels);

        // Full 758x792 canvas roundtrip + thumbnail min-pooling preserves thin strokes.
        let mut full = Canvas::new(CANVAS_W_USIZE, CANVAS_H_USIZE);
        full.draw_stroke(100, 100, 600, 700, FINE_RADIUS, BLACK);
        let full_png = encode_grayscale_png(full.width, full.height, &full.pixels).unwrap();
        let (fw, fh, fpixels) = decode_png_gray(&full_png).unwrap();
        assert_eq!((fw, fh), (CANVAS_W_USIZE, CANVAS_H_USIZE));
        assert_eq!(fpixels, full.pixels);

        let (tw, th, thumb) = scale_grayscale_fit(&fpixels, fw, fh, THUMB_W, THUMB_H);
        assert!(tw <= THUMB_W && th <= THUMB_H);
        assert!(
            thumb.contains(&BLACK),
            "min-pooling should keep ink visible"
        );
        assert!(thumb.iter().all(|&p| p == BLACK || p == WHITE));
    }

    #[test]
    fn sketch_filenames_and_gallery_listing() {
        // 2026-12-22 05:00:16 UTC = 1_797_915_616 seconds since Unix epoch.
        assert_eq!(utc_ymdhms(1_797_915_616), (2026, 12, 22, 5, 0, 16));

        let dir = std::env::temp_dir().join(format!("folio-sketch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let ts = UNIX_EPOCH + Duration::from_secs(1_797_915_616);
        let first = next_sketch_path_at(&dir, ts);
        assert_eq!(first, dir.join("sketch-20261222-050016.png"));
        fs::write(&first, b"a").unwrap();
        let second = next_sketch_path_at(&dir, ts);
        assert_eq!(second, dir.join("sketch-20261222-050016-2.png"));

        // Unsynced clock falls back to sketch-NNN.png.
        let fallback1 = next_sketch_path_at(&dir, UNIX_EPOCH + Duration::from_secs(60));
        assert_eq!(fallback1, dir.join("sketch-001.png"));
        fs::write(&fallback1, b"b").unwrap();
        let fallback2 = next_sketch_path_at(&dir, UNIX_EPOCH + Duration::from_secs(60));
        assert_eq!(fallback2, dir.join("sketch-002.png"));

        // Gallery lists only PNGs sorted newest-first and ignores Markdown notes.
        let mut canvas = Canvas::new(16, 16);
        canvas.draw_stroke(2, 2, 12, 12, FINE_RADIUS, BLACK);
        let png = encode_grayscale_png(16, 16, &canvas.pixels).unwrap();
        fs::write(&first, &png).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&fallback1, &png).unwrap();
        fs::write(dir.join("Note_1.md"), "# Not a sketch").unwrap();

        let items = list_sketches_in(&dir);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, fallback1);
        assert_eq!(items[1].path, first);
    }
}
