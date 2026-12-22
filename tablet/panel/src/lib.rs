//! EY21 output and evdev adapter. Accepts a packed RGB565 image.
use anyhow::{Context, Result, anyhow, ensure};
use folio_protocol::Point;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{FileExt, OpenOptionsExt},
    },
    path::Path,
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread::{self, JoinHandle},
};
const W: usize = 758;
const H: usize = 1024;
const STRIDE: usize = 768;
const CLEAN: u32 = 0x10000;
// mxcfb.h, _IOW('F', 0x2e, struct mxcfb_update_data), 18 32-bit words.
const SEND: libc::Ioctl = 0x4048462e;

fn rgb565_to_gray(n: u16) -> u8 {
    let n = u32::from(n);
    let y = ((n >> 11) * 299 * 255 / 31
        + ((n >> 5) & 63) * 587 * 255 / 63
        + (n & 31) * 114 * 255 / 31
        + 500)
        / 1000;
    ((255 - y + 8) / 17 * 17) as u8
}

fn gray_lut() -> &'static [u8; 65536] {
    static LUT: OnceLock<Box<[u8; 65536]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = vec![0u8; 65536].into_boxed_slice();
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = rgb565_to_gray(i as u16);
        }
        table.try_into().expect("65536-byte LUT")
    })
}

fn convert(src: &[u8], dst: &mut [u8]) {
    let lut = gray_lut();
    for (row, out) in src
        .as_chunks::<{ W * 2 }>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<STRIDE>().0)
    {
        for (pair, pixel) in row.as_chunks::<2>().0.iter().zip(out) {
            let n = u16::from_le_bytes([pair[0], pair[1]]);
            *pixel = lut[usize::from(n)];
        }
    }
}

fn save(dst: &Path, frame: &[u8]) -> Result<()> {
    let mut f = File::create(dst)?;
    write!(f, "P5\n{W} {H}\n255\n")?;
    let mut line = [0u8; W];
    for row in frame.as_chunks::<STRIDE>().0 {
        for (out, &px) in line.iter_mut().zip(&row[..W]) {
            *out = 255 - px;
        }
        f.write_all(&line)?;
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

fn merge_refresh(prev: Refresh, next: Refresh) -> Refresh {
    match (prev, next) {
        (Refresh::Clean, _) | (_, Refresh::Clean) => Refresh::Clean,
        (Refresh::Hint, _) | (_, Refresh::Hint) => Refresh::Hint,
        (_, r) => r,
    }
}

mod damage;
pub use damage::Waveform;
use damage::{Mode, Rect, plan};

fn send_update(
    f: &File,
    pixels: &[u8],
    id: u32,
    area: Rect,
    mode: Mode,
    waveform: Waveform,
    gc16_only: &mut bool,
) -> Result<()> {
    // Populate complete scanlines so outward DMA alignment and fault recovery
    // always see current pixels, including the margins around the damage.
    let start = area.top * STRIDE;
    let end = (area.top + area.height) * STRIDE;
    f.write_all_at(&pixels[start..end], start as u64)?;
    let chosen = if *gc16_only { Waveform::Gc16 } else { waveform };
    let issue = |wf: Waveform| -> std::io::Result<()> {
        let mut update = [0u32; 18];
        update[..11].copy_from_slice(&[
            area.top as u32,
            area.left as u32,
            area.width as u32,
            area.height as u32,
            wf as u32,
            u32::from(mode != Mode::Partial),
            id,
            0,
            0,
            0x1000,
            if mode == Mode::Initialize { CLEAN } else { 0 },
        ]);
        // SAFETY: the validated EY21 framebuffer accepts this 72-byte in/out structure.
        if unsafe { libc::ioctl(f.as_raw_fd(), SEND, update.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    };
    match issue(chosen) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) && chosen != Waveform::Gc16 => {
            *gc16_only = true;
            eprintln!("panel: waveform {chosen:?} rejected (EINVAL), falling back to Gc16");
            issue(Waveform::Gc16).map_err(Into::into)
        }
        Err(e) => Err(e.into()),
    }
}

fn submit(
    f: Option<&File>,
    count: &mut u32,
    cap: u32,
    gc16_only: &mut bool,
    old: &[u8],
    new: &[u8],
    request: Refresh,
) -> Result<()> {
    for (area, mode, waveform) in plan(old, new, request, cap - *count >= 2) {
        *count += 1;
        if let Some(f) = f {
            send_update(f, new, *count, area, mode, waveform, gc16_only).context("EPDC refresh")?;
        }
        eprintln!(
            "paint={count} {mode:?} {}x{}@{},{} {waveform:?}",
            area.width, area.height, area.left, area.top
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn paint_frame(
    fb: Option<&File>,
    last: &mut Vec<u8>,
    count: &mut u32,
    cap: u32,
    gc16_only: &mut bool,
    frame: &mut Vec<u8>,
    request: Refresh,
    recipe: Option<&folio_refresh::Recipe>,
) -> Result<Option<bool>> {
    let force = request == Refresh::Clean;
    if (*frame == *last && !force) || *count >= cap {
        return Ok(None);
    }
    let recipe = recipe.filter(|_| !force && last.len() == frame.len());
    let mut scratch: Option<Vec<u8>> = None;
    if let Some(r) = recipe {
        r.frames(last, frame, |step| {
            let old = scratch.as_deref().unwrap_or(last);
            if step != old && *count + 1 < cap {
                submit(fb, count, cap - 1, gc16_only, old, step, Refresh::Hint)?;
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
    let old = scratch.as_deref().unwrap_or(last);
    if old != frame.as_slice() || force {
        submit(fb, count, cap, gc16_only, old, frame, request)?;
    }
    if last.len() == frame.len() {
        std::mem::swap(last, frame);
    } else {
        *last = frame.clone();
    }
    Ok(Some(matches!(request, Refresh::Clean | Refresh::Hint)))
}

struct PendingFrame {
    frame: Vec<u8>,
    request: Refresh,
    recipe: Option<folio_refresh::Recipe>,
}

struct Shared {
    pending: Option<PendingFrame>,
    spare: Option<Vec<u8>>,
    error: Option<String>,
    shutdown: bool,
}

struct Worker {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    notify_rx: OwnedFd,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    fn spawn(fb: File, cap: u32) -> Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: fds is a valid 2-element array for pipe2.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error()).context("pipe2 for EPDC worker");
        }
        // SAFETY: pipe2 just created both descriptors exclusively for us.
        let notify_rx = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let notify_tx = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        let shared = Arc::new((
            Mutex::new(Shared {
                pending: None,
                spare: None,
                error: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("epdc-worker".into())
            .spawn(move || worker_loop(fb, cap, worker_shared, notify_tx))
            .context("spawn EPDC worker")?;
        Ok(Self {
            shared,
            notify_rx,
            handle: Some(handle),
        })
    }

    fn completion_fd(&self) -> i32 {
        self.notify_rx.as_raw_fd()
    }

    fn drain_completions(&self) -> Result<()> {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: notify_rx is a live non-blocking pipe read end.
            let n = unsafe {
                libc::read(
                    self.notify_rx.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == std::io::ErrorKind::WouldBlock {
                    break;
                }
                return Err(err.into());
            }
            if n == 0 {
                break;
            }
        }
        let mut state = self.shared.0.lock().unwrap();
        if let Some(err) = state.error.take() {
            return Err(anyhow!(err));
        }
        Ok(())
    }

    fn enqueue(
        &self,
        pixels: &[u8],
        request: Refresh,
        recipe: Option<&folio_refresh::Recipe>,
    ) -> Result<()> {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        if let Some(err) = state.error.take() {
            return Err(anyhow!(err));
        }
        if let Some(pending) = state.pending.as_mut() {
            pending.frame.copy_from_slice(pixels);
            pending.request = merge_refresh(pending.request, request);
            if recipe.is_some() {
                pending.recipe = recipe.cloned();
            }
        } else {
            let mut frame = state
                .spare
                .take()
                .filter(|b| b.len() == pixels.len())
                .unwrap_or_else(|| vec![0; pixels.len()]);
            frame.copy_from_slice(pixels);
            state.pending = Some(PendingFrame {
                frame,
                request,
                recipe: recipe.cloned(),
            });
        }
        cvar.notify_one();
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.shutdown = true;
            cvar.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(fb: File, cap: u32, shared: Arc<(Mutex<Shared>, Condvar)>, notify_tx: OwnedFd) {
    let (lock, cvar) = &*shared;
    let mut last: Vec<u8> = Vec::new();
    let mut count = 0u32;
    let mut gc16_only = false;
    loop {
        let mut job = {
            let mut state = lock.lock().unwrap();
            loop {
                if let Some(job) = state.pending.take() {
                    break job;
                }
                if state.shutdown {
                    return;
                }
                state = cvar.wait(state).unwrap();
            }
        };
        let res = paint_frame(
            Some(&fb),
            &mut last,
            &mut count,
            cap,
            &mut gc16_only,
            &mut job.frame,
            job.request,
            job.recipe.as_ref(),
        );
        {
            let mut state = lock.lock().unwrap();
            if state.spare.is_none() && job.frame.len() == STRIDE * H {
                state.spare = Some(job.frame);
            }
            if let Err(e) = res {
                state.error = Some(format!("{e:#}"));
            }
        }
        let byte = [1u8];
        // SAFETY: notify_tx is a live non-blocking pipe write end.
        unsafe {
            let _ = libc::write(notify_tx.as_raw_fd(), byte.as_ptr().cast(), 1);
        }
    }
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
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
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
    Cancel,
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
            (0, 3) => {
                // SYN_DROPPED: kernel evdev queue overflowed; reset slot state
                // and cancel any active press cleanly instead of crashing.
                let active = self.owner.is_some();
                *self = Self::default();
                return Ok(active.then_some(TouchEvent::Cancel));
            }
            (0, 0) => {
                let mut pressed = self.fingers.iter().enumerate().filter(|(_, p)| p.down);
                let first = pressed.next().map(|(i, _)| i);
                let multi = pressed.next().is_some();
                if multi {
                    self.blocked = true;
                }
                if let Some(n) = self.owner {
                    if self.blocked {
                        self.owner = None;
                        self.blocked = first.is_some();
                        return Ok(Some(TouchEvent::Cancel));
                    }
                    if first != Some(n) {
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
    worker: Option<Worker>,
    dev: Option<File>,
    touch: Touch,
    last: Vec<u8>,
    scratch: Vec<u8>,
    count: u32,
    cap: u32,
    gc16_only: bool,
}

impl Panel {
    pub fn open() -> Result<Self> {
        let active = env::var_os("FOLIO_PANEL").is_some();
        let cap = env::var("FOLIO_MAX_UPDATES").map_or(Ok(u32::MAX), |s| s.parse())?;
        let worker = if active {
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
            let fb = OpenOptions::new().read(true).write(true).open("/dev/fb0")?;
            Some(Worker::spawn(fb, cap)?)
        } else {
            None
        };
        let dev = if active { Some(touchscreen()?) } else { None };

        Ok(Self {
            worker,
            dev,
            touch: Touch::default(),
            last: Vec::new(),
            scratch: vec![0; STRIDE * H],
            count: 0,
            cap,
            gc16_only: false,
        })
    }

    pub fn input_fd(&self) -> i32 {
        self.dev.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    pub fn completion_fd(&self) -> i32 {
        self.worker.as_ref().map_or(-1, Worker::completion_fd)
    }

    pub fn drain_completions(&mut self) -> Result<()> {
        if let Some(worker) = &self.worker {
            worker.drain_completions()?;
        }
        Ok(())
    }

    pub fn input(&mut self) -> Result<Vec<TouchEvent>> {
        let mut events = Vec::new();
        let Some(f) = self.dev.as_mut() else {
            return Ok(events);
        };
        // Linux input_event is timeval followed by two u16 and one i32.
        let mut ev = [0u8; std::mem::size_of::<libc::input_event>()];
        for _ in 0..1024 {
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
        convert(rgb, &mut self.scratch);
        if let Some(worker) = &self.worker {
            let force = request == Refresh::Clean;
            if (self.scratch == self.last && !force) || self.cap == 0 {
                return Ok(None);
            }
            let applied_recipe = recipe.filter(|_| !force && self.last.len() == self.scratch.len());
            worker.enqueue(&self.scratch, request, applied_recipe)?;
            if self.last.len() == self.scratch.len() {
                std::mem::swap(&mut self.last, &mut self.scratch);
            } else {
                self.last = self.scratch.clone();
            }
            let clean = matches!(request, Refresh::Clean | Refresh::Hint)
                || applied_recipe.is_some_and(folio_refresh::Recipe::clean);
            Ok(Some(clean))
        } else {
            paint_frame(
                None,
                &mut self.last,
                &mut self.count,
                self.cap,
                &mut self.gc16_only,
                &mut self.scratch,
                request,
                recipe,
            )
        }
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
    fn lut_matches_exact_formula() {
        let lut = gray_lut();
        for n in 0u16..=u16::MAX {
            assert_eq!(lut[usize::from(n)], rgb565_to_gray(n), "mismatch at {n:#x}");
        }
    }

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
    fn release_and_syn_dropped_recovery() {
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

        // SYN_DROPPED while idle does not error and returns None.
        assert_eq!(t.event(0, 3, 0).unwrap(), None);

        // SYN_DROPPED while a finger is active emits Cancel and resets cleanly.
        for (code, v) in [(47, 0), (57, 2), (53, 100), (54, 200)] {
            t.event(3, code, v).unwrap();
        }
        assert_eq!(
            t.event(0, 0, 0).unwrap(),
            Some(TouchEvent::Down(Point::try_from([100, 200]).unwrap()))
        );
        assert_eq!(t.event(0, 3, 0).unwrap(), Some(TouchEvent::Cancel));
        assert_eq!(t.event(0, 0, 0).unwrap(), None);
    }

    #[test]
    fn multitouch_palm_cancels_active_touch() {
        let mut t = Touch::default();
        for (code, v) in [(47, 0), (57, 10), (53, 300), (54, 400)] {
            t.event(3, code, v).unwrap();
        }
        assert_eq!(
            t.event(0, 0, 0).unwrap(),
            Some(TouchEvent::Down(Point::try_from([300, 400]).unwrap()))
        );
        // Second finger arrives -> palm rejection cancels active press.
        for (code, v) in [(47, 1), (57, 11), (53, 50), (54, 50)] {
            t.event(3, code, v).unwrap();
        }
        assert_eq!(t.event(0, 0, 0).unwrap(), Some(TouchEvent::Cancel));
        // Lifting one finger stays blocked until all fingers lift.
        for (code, v) in [(47, 1), (57, -1)] {
            t.event(3, code, v).unwrap();
        }
        assert_eq!(t.event(0, 0, 0).unwrap(), None);
        for (code, v) in [(47, 0), (57, -1)] {
            t.event(3, code, v).unwrap();
        }
        assert_eq!(t.event(0, 0, 0).unwrap(), None);
        // Next single touch works again.
        for (code, v) in [(47, 0), (57, 12), (53, 200), (54, 300)] {
            t.event(3, code, v).unwrap();
        }
        assert_eq!(
            t.event(0, 0, 0).unwrap(),
            Some(TouchEvent::Down(Point::try_from([200, 300]).unwrap()))
        );
    }

    #[test]
    fn refresh_merge_preserves_stronger_request() {
        assert_eq!(
            merge_refresh(Refresh::Clean, Refresh::Standard),
            Refresh::Clean
        );
        assert_eq!(
            merge_refresh(Refresh::Standard, Refresh::Clean),
            Refresh::Clean
        );
        assert_eq!(merge_refresh(Refresh::Hint, Refresh::Edit), Refresh::Hint);
        assert_eq!(
            merge_refresh(Refresh::Standard, Refresh::Edit),
            Refresh::Edit
        );
    }
}
