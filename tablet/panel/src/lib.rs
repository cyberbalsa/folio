//! EY21 output and evdev adapter. Accepts a packed RGB565 image.
use anyhow::{Context, Result, ensure};
use folio_protocol::Point;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, OpenOptionsExt},
    },
    path::Path,
};
const W: usize = 758;
const H: usize = 1024;
const STRIDE: usize = 768;
const CLEAN: u32 = 0x10000;
// mxcfb.h, _IOW('F', 0x2e, struct mxcfb_update_data), 18 32-bit words.
const SEND: libc::Ioctl = 0x4048462e;
fn convert(src: &[u8], dst: &mut [u8]) {
    for (row, out) in src
        .as_chunks::<{ W * 2 }>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<STRIDE>().0)
    {
        for (pair, pixel) in row.as_chunks::<2>().0.iter().zip(out) {
            let n = u16::from_le_bytes([pair[0], pair[1]]) as u32;
            let y = ((n >> 11) * 299 * 255 / 31
                + ((n >> 5) & 63) * 587 * 255 / 63
                + (n & 31) * 114 * 255 / 31
                + 500)
                / 1000;
            *pixel = ((255 - y + 8) / 17 * 17) as u8;
        }
    }
}
fn save(dst: &Path, frame: &[u8]) -> Result<()> {
    let mut f = File::create(dst)?;
    write!(f, "P5\n{W} {H}\n255\n")?;
    for row in frame.as_chunks::<STRIDE>().0 {
        f.write_all(&row[..W].iter().map(|x| 255 - x).collect::<Vec<_>>())?;
    }
    Ok(())
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    Standard,
    Edit,
    Hint,
    Clean,
}
mod damage;
use damage::{Mode, Rect, plan};

fn paint(f: &File, pixels: &[u8], id: u32, area: Rect, mode: Mode) -> Result<()> {
    // Populate complete scanlines so outward DMA alignment and fault recovery
    // always see current pixels, including the margins around the damage.
    let start = area.top * STRIDE;
    let end = (area.top + area.height) * STRIDE;
    f.write_all_at(&pixels[start..end], start as u64)?;
    let mut update = [0u32; 18];
    update[..11].copy_from_slice(&[
        area.top as u32,
        area.left as u32,
        area.width as u32,
        area.height as u32,
        2,
        u32::from(mode != Mode::Partial),
        id,
        0,
        0,
        0x1000,
        if mode == Mode::Initialize { CLEAN } else { 0 },
    ]);
    // SAFETY: the validated EY21 framebuffer accepts this 72-byte in/out structure.
    if unsafe { libc::ioctl(f.as_raw_fd(), SEND, update.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
fn submit(
    f: Option<&File>,
    count: &mut u32,
    cap: u32,
    old: &[u8],
    new: &[u8],
    request: Refresh,
) -> Result<()> {
    for (area, mode) in plan(old, new, request, cap - *count >= 2) {
        *count += 1;
        if let Some(f) = f {
            paint(f, new, *count, area, mode).context("EPDC refresh")?;
        }
        eprintln!(
            "paint={count} {mode:?} {}x{}@{},{}",
            area.width, area.height, area.left, area.top
        );
    }
    Ok(())
}
fn touchscreen() -> Result<File> {
    for item in fs::read_dir("/sys/class/input")? {
        let item = item?;
        if item.file_name().to_string_lossy().starts_with("event")
            && fs::read_to_string(item.path().join("device/name"))
                .is_ok_and(|n| n.trim() == "Cypress TTSP TouchScreen")
        {
            return Ok(OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(Path::new("/dev/input").join(item.file_name()))?);
        }
    }
    anyhow::bail!("Cypress touchscreen missing")
}
#[derive(Default, Copy, Clone)]
struct Finger {
    down: bool,
    x: i32,
    y: i32,
}
#[derive(Default)]
struct Touch {
    slot: usize,
    fingers: [Finger; 16],
    owner: Option<usize>,
    blocked: bool,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum TouchEvent {
    Down(Point),
    Move(Point),
    Up,
}
impl Touch {
    fn event(&mut self, kind: u16, code: u16, v: i32) -> Result<Option<TouchEvent>> {
        let f = &mut self.fingers[self.slot];
        match (kind, code) {
            (3, 47) => {
                ensure!((0..16).contains(&v), "invalid touch slot");
                self.slot = v as usize;
            }
            (3, 57) => f.down = v >= 0,
            (3, 53) => f.x = v,
            (3, 54) => f.y = v,
            (0, 3) => anyhow::bail!("evdev history lost"),
            (0, 0) => {
                let mut pressed = self.fingers.iter().enumerate().filter(|(_, p)| p.down);
                let first = pressed.next().map(|(i, _)| i);
                let multi = pressed.next().is_some();
                if multi {
                    self.blocked = true;
                }
                if let Some(n) = self.owner {
                    if first != Some(n) || self.blocked {
                        self.owner = None;
                        self.blocked = first.is_some();
                        return Ok(Some(TouchEvent::Up));
                    }
                } else if first.is_none() {
                    self.blocked = false;
                }
                if let Some(n) = first
                    && !self.blocked
                {
                    let p = self.fingers[n];
                    let pos =
                        Point::try_from([p.x.clamp(0, 757) as u16, p.y.clamp(0, 1023) as u16])
                            .map_err(anyhow::Error::msg)?;
                    return Ok(Some(if self.owner.replace(n).is_none() {
                        TouchEvent::Down(pos)
                    } else {
                        TouchEvent::Move(pos)
                    }));
                }
            }
            _ => {}
        }
        Ok(None)
    }
}
pub struct Panel {
    fb: Option<File>,
    dev: Option<File>,
    touch: Touch,
    last: Vec<u8>,
    count: u32,
    cap: u32,
}
impl Panel {
    pub fn open() -> Result<Self> {
        let active = env::var_os("FOLIO_PANEL").is_some();
        let fb = if active {
            for (file, want) in [
                ("name", "mxc_epdc_fb"),
                ("rotate", "3"),
                ("bits_per_pixel", "8"),
                ("stride", "768"),
            ] {
                ensure!(
                    fs::read_to_string(format!("/sys/class/graphics/fb0/{file}"))?.trim() == want,
                    "unexpected {file}"
                );
            }
            Some(OpenOptions::new().read(true).write(true).open("/dev/fb0")?)
        } else {
            None
        };
        let dev = if active { Some(touchscreen()?) } else { None };
        let cap = env::var("FOLIO_MAX_UPDATES").map_or(Ok(u32::MAX), |s| s.parse())?;

        Ok(Self {
            fb,
            dev,
            touch: Touch::default(),
            last: Vec::new(),
            count: 0,
            cap,
        })
    }
    pub fn input_fd(&self) -> i32 {
        self.dev.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }
    pub fn input(&mut self) -> Result<Vec<TouchEvent>> {
        let mut events = Vec::new();
        let Some(f) = self.dev.as_mut() else {
            return Ok(events);
        };
        // Linux input_event is timeval followed by two u16 and one i32.
        let mut ev = [0u8; std::mem::size_of::<libc::input_event>()];
        for _ in 0..128 {
            match f.read(&mut ev) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                v => ensure!(v? == ev.len(), "short event"),
            }
            let e = &ev[ev.len() - 8..];
            if let Some(event) = self.touch.event(
                u16::from_ne_bytes([e[0], e[1]]),
                u16::from_ne_bytes([e[2], e[3]]),
                i32::from_ne_bytes(e[4..].try_into()?),
            )? {
                events.push(event);
            }
        }
        Ok(events)
    }
    pub fn present(
        &mut self,
        rgb: &[u8],
        request: Refresh,
        recipe: Option<&folio_refresh::Recipe>,
    ) -> Result<Option<bool>> {
        ensure!(rgb.len() == W * H * 2, "expected 758x1024 RGB565");
        let mut frame = vec![0; STRIDE * H];
        convert(rgb, &mut frame);
        let force = request == Refresh::Clean;
        if (frame == self.last && !force) || self.count >= self.cap {
            return Ok(None);
        }
        let recipe = recipe.filter(|_| !force && self.last.len() == frame.len());
        let mut scratch: Option<Vec<u8>> = None;
        if let Some(r) = recipe {
            r.frames(&self.last, &frame, |step| {
                let old = scratch.as_deref().unwrap_or(&self.last);
                if step != old && self.count + 1 < self.cap {
                    submit(
                        self.fb.as_ref(),
                        &mut self.count,
                        self.cap - 1,
                        old,
                        step,
                        Refresh::Hint,
                    )?;
                    scratch = Some(step.to_vec());
                }
                Ok(())
            })?;
        }
        let request = if recipe.is_some_and(folio_refresh::Recipe::clean) {
            Refresh::Hint
        } else {
            request
        };
        let old = scratch.as_deref().unwrap_or(&self.last);
        if old != frame || force {
            submit(
                self.fb.as_ref(),
                &mut self.count,
                self.cap,
                old,
                &frame,
                request,
            )?;
        }
        self.last = frame;
        Ok(Some(matches!(request, Refresh::Clean | Refresh::Hint)))
    }
    pub fn capture(&self, path: &Path) -> Result<()> {
        ensure!(!self.last.is_empty(), "no frame yet");
        save(path, &self.last)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn polarity() {
        let mut line = [0; STRIDE];
        let mut src = [0; W * 2];
        src[..2].fill(255);
        convert(&src, &mut line);
        assert_eq!(line[0], 0);
        assert_eq!(line[1], 255);
        assert_eq!(line[W], 0);
    }
    #[test]
    fn release() {
        let mut t = Touch::default();
        for (code, v) in [(47, 1), (57, 1), (53, 620), (54, 800)] {
            t.event(3, code, v).unwrap();
        }
        assert_eq!(
            t.event(0, 0, 0).unwrap(),
            Some(TouchEvent::Down(Point::try_from([620, 800]).unwrap()))
        );
        t.event(3, 57, -1).unwrap();
        assert_eq!(t.event(0, 0, 0).unwrap(), Some(TouchEvent::Up));
        assert!(t.event(0, 0, 0).unwrap().is_none());
        assert!(t.event(0, 3, 0).is_err());
    }
}
