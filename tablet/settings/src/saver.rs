use crate::hardware::{link, link_up, pref};
use fltk::{
    app, draw,
    enums::{Align, Color, Event, Font},
    prelude::*,
    window::Window,
};
use folio_core::BatteryInfo;
use folio_wake::{Wake, WakeEvent, WakeMonitor};
use std::{
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, sleep},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MIN_VALID_EPOCH: u64 = 1_735_689_600;
const POWER_STATE_PATH: &str = "/sys/power/state";
const TRANSFER_PIDFILE: &str = "/run/folio-transfer.pid";
const DEEP_SLEEP_DELAY: Duration = Duration::from_secs(15);
const SUSPEND_RETRY_BACKOFF: Duration = Duration::from_secs(5);
const MAX_SUSPEND_RETRIES: u8 = 3;
const POLL_USB_INTERVAL: Duration = Duration::from_secs(1);
const INHIBITED_POLL_INTERVAL: Duration = Duration::from_secs(5);
const POST_RESUME_SETTLE: Duration = Duration::from_millis(250);
// Linux UAPI <linux/input.h>: EVIOCGSW(1) = _IOC(_IOC_READ, 'E', 0x1b, 1).
const EVIOCGSW_1: libc::c_ulong = 0x8001_451b;

fn deep_sleep_pref_path() -> PathBuf {
    folio_core::config().join("folio/deep-sleep")
}

pub fn deep_sleep_enabled_default() -> bool {
    deep_sleep_enabled(&deep_sleep_pref_path())
}

fn mem_suspend_supported(power_state_path: &Path) -> bool {
    fs::read_to_string(power_state_path)
        .is_ok_and(|text| text.split_whitespace().any(|word| word == "mem"))
}

fn deep_sleep_enabled(pref_path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(pref_path) else {
        return true;
    };
    !matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false"
    )
}

fn transfer_server_running_at(pidfile: &Path, proc_root: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(pidfile) else {
        return false;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    let Ok(cmdline) = fs::read(proc_root.join(pid.to_string()).join("cmdline")) else {
        return false;
    };
    cmdline.windows(b"httpd".len()).any(|w| w == b"httpd")
}

fn transfer_server_running() -> bool {
    let pidfile = std::env::var_os("FOLIO_TRANSFER_PID")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(TRANSFER_PIDFILE));
    transfer_server_running_at(&pidfile, Path::new("/proc"))
}

fn should_deep_sleep_with(
    power_state_path: &Path,
    pref_path: &Path,
    usb_plugged: bool,
    transfer_running: bool,
) -> bool {
    !usb_plugged
        && !transfer_running
        && deep_sleep_enabled(pref_path)
        && mem_suspend_supported(power_state_path)
}

fn should_deep_sleep() -> bool {
    should_deep_sleep_with(
        Path::new(POWER_STATE_PATH),
        &deep_sleep_pref_path(),
        folio_core::usb_plugged_in(),
        transfer_server_running(),
    )
}

fn enter_mem_suspend(power_state_path: &Path) -> io::Result<()> {
    let mut file = fs::OpenOptions::new().write(true).open(power_state_path)?;
    io::Write::write_all(&mut file, b"mem\n")
}

#[allow(clippy::unnecessary_cast)]
fn cover_is_closed(monitor: &WakeMonitor) -> Option<bool> {
    let fd = monitor.cover_fd();
    if fd < 0 {
        return None;
    }
    let mut bits = [0u8; 1];
    // SAFETY: fd is a live evdev descriptor and bits has length 1 matching EVIOCGSW(1).
    let rc = unsafe { libc::ioctl(fd, EVIOCGSW_1 as _, bits.as_mut_ptr()) };
    (rc >= 0).then_some(bits[0] & 1 != 0)
}

fn create_cancel_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    // SAFETY: fds is a valid 2-element array for pipe2.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 succeeded and returned two newly owned file descriptors.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn signal_cancel_pipe(write_fd: &OwnedFd) {
    let byte = [1u8; 1];
    // SAFETY: write_fd is a valid open non-blocking pipe write descriptor.
    let _ = unsafe { libc::write(write_fd.as_raw_fd(), byte.as_ptr().cast(), byte.len()) };
}

fn duration_to_poll_ms(d: Duration) -> i32 {
    if d.is_zero() {
        return 0;
    }
    (d.as_millis().min(i32::MAX as u128 - 1) as i32).max(1)
}

fn poll_fds<const N: usize>(fds: [i32; N], timeout_ms: i32) -> io::Result<[libc::c_short; N]> {
    let mut items = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    // SAFETY: all entries refer to live descriptors or -1 for absent fds.
    let rc = unsafe { libc::poll(items.as_mut_ptr(), items.len() as _, timeout_ms) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
    Ok(items.map(|item| item.revents))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SleepPhase {
    Waiting(Instant),
    Inhibited { retries_exhausted: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollOutcome {
    Continue,
    Wake,
    Cancelled,
}

struct SleepMonitor {
    wake: WakeMonitor,
    cancel_read: Option<OwnedFd>,
    cancelled: Arc<AtomicBool>,
    tx: app::Sender<()>,
    cover_was_closed: Option<bool>,
    usb_was_plugged: bool,
    power_only_wake: bool,
}

impl SleepMonitor {
    fn cancel_fd(&self) -> i32 {
        self.cancel_read.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn check_wake(&mut self) -> bool {
        for event in self.wake.poll_events() {
            match event {
                WakeEvent::PowerPress | WakeEvent::CoverOpened => return true,
                WakeEvent::CoverClosed => self.cover_was_closed = Some(true),
            }
        }
        let current_cover = cover_is_closed(&self.wake);
        if self.cover_was_closed == Some(true) && current_cover == Some(false) {
            return true;
        }
        if current_cover.is_some() {
            self.cover_was_closed = current_cover;
        }
        let usb_now = folio_core::usb_plugged_in();
        if !self.usb_was_plugged && usb_now {
            return true;
        }
        self.usb_was_plugged = usb_now;
        if self.power_only_wake && self.wake.power_fd() < 0 {
            eprintln!("Exiting sleep after power key failure");
            return true;
        }
        false
    }

    fn poll_once(&mut self, timeout_ms: i32) -> PollOutcome {
        let revents = match poll_fds(
            [self.cancel_fd(), self.wake.power_fd(), self.wake.cover_fd()],
            timeout_ms,
        ) {
            Ok(revents) => revents,
            Err(e) => {
                eprintln!("Sleep wake poll failed: {e}");
                return if self.power_only_wake {
                    PollOutcome::Wake
                } else {
                    PollOutcome::Cancelled
                };
            }
        };
        if revents[0] != 0 || self.is_cancelled() {
            return PollOutcome::Cancelled;
        }
        let err_mask = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
        if revents[1] & err_mask != 0 {
            self.wake.drop_power();
            if self.power_only_wake {
                eprintln!("Exiting sleep after power key disconnect");
                return PollOutcome::Wake;
            }
        }
        if revents[2] & err_mask != 0 {
            self.wake.drop_cover();
        }
        if (revents[1] | revents[2]) & libc::POLLIN != 0 && self.check_wake() {
            return PollOutcome::Wake;
        }
        PollOutcome::Continue
    }

    fn post_resume_woke(&mut self) -> bool {
        if self.is_cancelled() || self.check_wake() {
            return true;
        }
        let settle_until = Instant::now() + POST_RESUME_SETTLE;
        loop {
            let remaining = settle_until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return self.is_cancelled() || self.check_wake();
            }
            let step = remaining.min(Duration::from_millis(50));
            match self.poll_once(duration_to_poll_ms(step)) {
                PollOutcome::Wake | PollOutcome::Cancelled => return true,
                PollOutcome::Continue => {
                    if self.check_wake() {
                        return true;
                    }
                }
            }
        }
    }

    fn run(mut self) {
        let can_deep_sleep = mem_suspend_supported(Path::new(POWER_STATE_PATH))
            && deep_sleep_enabled(&deep_sleep_pref_path());
        let mut retries: u8 = 0;
        let mut phase = if can_deep_sleep && should_deep_sleep() {
            SleepPhase::Waiting(Instant::now() + DEEP_SLEEP_DELAY)
        } else {
            SleepPhase::Inhibited {
                retries_exhausted: false,
            }
        };

        loop {
            if self.is_cancelled() {
                return;
            }
            if self.check_wake() {
                self.tx.send(());
                return;
            }

            let timeout_ms = match phase {
                SleepPhase::Waiting(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    duration_to_poll_ms(remaining.min(POLL_USB_INTERVAL))
                }
                SleepPhase::Inhibited {
                    retries_exhausted: false,
                } if can_deep_sleep => duration_to_poll_ms(INHIBITED_POLL_INTERVAL),
                SleepPhase::Inhibited { .. } if self.cancel_fd() >= 0 => -1,
                SleepPhase::Inhibited { .. } => duration_to_poll_ms(POLL_USB_INTERVAL),
            };

            match self.poll_once(timeout_ms) {
                PollOutcome::Cancelled => return,
                PollOutcome::Wake => {
                    self.tx.send(());
                    return;
                }
                PollOutcome::Continue => {}
            }

            if self.check_wake() {
                self.tx.send(());
                return;
            }

            match phase {
                SleepPhase::Inhibited {
                    retries_exhausted: true,
                } => {}
                SleepPhase::Inhibited {
                    retries_exhausted: false,
                } => {
                    if can_deep_sleep && should_deep_sleep() {
                        phase = SleepPhase::Waiting(Instant::now() + DEEP_SLEEP_DELAY);
                    }
                }
                SleepPhase::Waiting(deadline) => {
                    if !should_deep_sleep() {
                        phase = SleepPhase::Inhibited {
                            retries_exhausted: false,
                        };
                        continue;
                    }
                    if Instant::now() < deadline {
                        continue;
                    }
                    if self.is_cancelled() {
                        return;
                    }
                    if self.check_wake() {
                        self.tx.send(());
                        return;
                    }
                    if !should_deep_sleep() {
                        phase = SleepPhase::Inhibited {
                            retries_exhausted: false,
                        };
                        continue;
                    }
                    match enter_mem_suspend(Path::new(POWER_STATE_PATH)) {
                        Ok(()) => {
                            retries = 0;
                            if self.post_resume_woke() {
                                if !self.is_cancelled() {
                                    self.tx.send(());
                                }
                                return;
                            }
                            phase = if should_deep_sleep() {
                                SleepPhase::Waiting(Instant::now() + DEEP_SLEEP_DELAY)
                            } else {
                                SleepPhase::Inhibited {
                                    retries_exhausted: false,
                                }
                            };
                        }
                        Err(e) => {
                            eprintln!("Deep sleep suspend failed: {e}");
                            if self.check_wake() {
                                self.tx.send(());
                                return;
                            }
                            retries = retries.saturating_add(1);
                            if retries >= MAX_SUSPEND_RETRIES {
                                eprintln!(
                                    "Deep sleep paused after {retries} failed attempts; staying in screensaver"
                                );
                                phase = SleepPhase::Inhibited {
                                    retries_exhausted: true,
                                };
                            } else {
                                phase = SleepPhase::Waiting(Instant::now() + SUSPEND_RETRY_BACKOFF);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn current_time_label() -> Option<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if now < MIN_VALID_EPOCH {
        return None;
    }
    #[allow(deprecated)]
    let t = libc::time_t::try_from(now).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: tzset refreshes zoneinfo; localtime_r writes to our stack tm.
    let ok = unsafe {
        libc::tzset();
        !libc::localtime_r(&t, &mut tm).is_null()
    };
    ok.then(|| format!("{:02}:{:02}", tm.tm_hour, tm.tm_min))
}

fn battery_label(info: Option<BatteryInfo>) -> String {
    match info {
        Some(bat) if bat.charging => format!("{}%+", bat.capacity),
        Some(bat) if bat.capacity <= 20 => format!("LOW {}%", bat.capacity),
        Some(bat) => format!("{}%", bat.capacity),
        None => String::new(),
    }
}

fn ramp_steps(from: u8, to: u8, steps: usize) -> Vec<u8> {
    if from == to || steps == 0 {
        return vec![to];
    }
    let mut out = Vec::with_capacity(steps);
    for i in 1..=steps {
        let delta = i32::from(to) - i32::from(from);
        let value = i32::from(from) + (delta * i as i32) / steps as i32;
        out.push(value.clamp(0, 100) as u8);
    }
    if out.last().copied() != Some(to) {
        out.push(to);
    }
    out.dedup();
    out
}

fn ramp_frontlight(from: u8, to: u8) {
    for pct in ramp_steps(from, to, 5) {
        if folio_core::set_frontlight_percent(pct).is_err() {
            break;
        }
        sleep(Duration::from_millis(40));
    }
}

fn landscape() {
    draw::set_draw_color(Color::Black);
    draw::draw_pie(259, 196, 240, 240, 0., 360.);
    draw::set_draw_color(Color::White);
    draw::draw_pie(299, 169, 227, 227, 0., 360.);
    for (x, y, r) in [
        (118, 215, 8),
        (232, 138, 6),
        (583, 308, 10),
        (645, 131, 5),
        (161, 380, 4),
        (512, 204, 4),
    ] {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(x - r, y - 1, 2 * r, 3);
        draw::draw_rectf(x - 1, y - r, 3, 2 * r);
    }
    for x in 0..758 {
        let f = x as f64;
        let y = (518. + 38. * (f / 84.).sin() + 24. * (f / 44.).sin()) as i32;
        draw::set_draw_color(Color::from_rgb(180, 180, 180));
        draw::draw_line(x, y, x, 699);
        let y = (582. + 41. * (f / 110. + 1.).sin() + 19. * (f / 63.).sin()) as i32;
        draw::set_draw_color(Color::from_rgb(85, 85, 85));
        draw::draw_line(x, y, x, 699);
        let y = (642. + 41. * (f / 127. - 1.).sin()) as i32;
        draw::set_draw_color(Color::Black);
        draw::draw_line(x, y, x, 699);
        if x % 5 == 0 {
            let len = (70. + 30. * (f / 63.).sin()) as i32;
            for n in 0..len / 6 {
                draw::draw_line(x, 704 + n * 6, x + 3, 704 + n * 6);
            }
        }
    }
}

fn paint(style: &str, title: &str, wake: Wake, time: Option<&str>, battery: &str) {
    draw::set_draw_color(Color::White);
    draw::draw_rectf(0, 0, 758, 1024);
    if style == "blank" {
        return;
    }
    if style == "book" {
        draw::set_draw_color(Color::Black);
        for n in [0, 6] {
            draw::draw_rect(78 + n, 124 + n, 602 - 2 * n, 642 - 2 * n);
        }
        draw::draw_rectf(359, 124, 40, 94);
        draw::set_font(Font::HelveticaBold, 20);
        draw::draw_text2("CURRENTLY READING", 120, 271, 518, 48, Align::Center);
        draw::set_font(Font::HelveticaBold, 46);
        draw::draw_text2(
            title,
            117,
            335,
            524,
            275,
            Align::Center | Align::Wrap | Align::Clip,
        );
        draw::draw_rectf(325, 666, 108, 3);
    } else {
        landscape();
    }
    draw::set_draw_color(Color::Black);
    draw::set_font(Font::HelveticaBold, 22);
    if let Some(clock) = time {
        draw::draw_text2(clock, 36, 28, 220, 40, Align::Left | Align::Inside);
    }
    if !battery.is_empty() {
        draw::draw_text2(battery, 502, 28, 220, 40, Align::Right | Align::Inside);
    }
    draw::set_font(Font::HelveticaBold, 33);
    draw::draw_text2("Folio", 0, 839, 758, 58, Align::Center);
    draw::set_font(Font::Helvetica, 22);
    draw::draw_text2(wake.instruction(), 0, 906, 758, 48, Align::Center);
}

pub fn show() {
    let a = app::App::default();
    let mut w = Window::new(0, 0, 758, 1024, "Folio Sleep");
    w.set_border(false);
    w.set_xclass("org.folio.saver");
    w.end();
    let style = pref("screensaver");
    let title = folio_core::last_book()
        .map(|p| folio_core::title(&p))
        .unwrap_or_else(|| "Folio".into());
    let time = current_time_label();
    let battery = battery_label(BatteryInfo::read());
    let wake_monitor = WakeMonitor::open();
    let requested_wake = Wake::from_setting(&pref("wake"));
    let wake = if requested_wake != Wake::Tap && wake_monitor.power_fd() < 0 {
        eprintln!("Power key unavailable, enabling tap wake");
        Wake::Tap
    } else {
        requested_wake
    };
    let (tx, rx) = app::channel::<()>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_on_tap = Arc::clone(&cancelled);
    w.draw(move |_| paint(&style, &title, wake, time.as_deref(), &battery));
    w.handle(move |_, e| match e {
        Event::Push => true,
        Event::Released if wake.accepts_tap() => {
            cancel_on_tap.store(true, Ordering::Release);
            app::quit();
            true
        }
        _ => false,
    });
    w.show();
    app::flush();

    let old = folio_core::frontlight_percent().filter(|p| *p > 0);
    if let Some(start) = old {
        // Let the screensaver commit and paint cleanly on e-ink before stepping down the light.
        sleep(Duration::from_millis(250));
        ramp_frontlight(start, 0);
    }
    let restore =
        pref("usb") == "awake" && link_up("usb0") == Some(true) && link("usb0", false).is_ok();

    let (cancel_read, cancel_write) = match create_cancel_pipe() {
        Ok((read_fd, write_fd)) => (Some(read_fd), Some(write_fd)),
        Err(e) => {
            eprintln!("Sleep cancel pipe unavailable: {e}");
            (None, None)
        }
    };
    let cover_was_closed = cover_is_closed(&wake_monitor);
    let monitor = SleepMonitor {
        wake: wake_monitor,
        cancel_read,
        cancelled: Arc::clone(&cancelled),
        tx,
        cover_was_closed,
        usb_was_plugged: folio_core::usb_plugged_in(),
        power_only_wake: wake == Wake::Power,
    };
    let monitor_thread = thread::spawn(move || monitor.run());

    while a.wait() {
        if rx.recv().is_some() {
            break;
        }
    }
    cancelled.store(true, Ordering::Release);
    if let Some(write_fd) = cancel_write.as_ref() {
        signal_cancel_pipe(write_fd);
    }
    drop(cancel_write);
    let _ = monitor_thread.join();

    if restore {
        let _ = link("usb0", true);
    }
    if let Some(target) = old
        && folio_core::frontlight_percent() == Some(0)
    {
        ramp_frontlight(0, target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "folio-saver-test-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn frontlight_ramp_steps_down_and_up_smoothly() {
        let down = ramp_steps(50, 0, 5);
        assert_eq!(down, vec![40, 30, 20, 10, 0]);
        let up = ramp_steps(0, 50, 5);
        assert_eq!(up, vec![10, 20, 30, 40, 50]);
        assert_eq!(ramp_steps(35, 35, 5), vec![35]);
    }

    #[test]
    fn mem_suspend_supported_checks_whitespace_word() {
        let dir = temp_dir("power-state");
        let state = dir.join("state");

        assert!(!mem_suspend_supported(&state));

        fs::write(&state, "freeze mem disk\n").unwrap();
        assert!(mem_suspend_supported(&state));

        fs::write(&state, "standby mem\n").unwrap();
        assert!(mem_suspend_supported(&state));

        fs::write(&state, "mem").unwrap();
        assert!(mem_suspend_supported(&state));

        fs::write(&state, "freeze disk\n").unwrap();
        assert!(!mem_suspend_supported(&state));

        fs::write(&state, "memory freeze\n").unwrap();
        assert!(!mem_suspend_supported(&state));

        fs::write(&state, "").unwrap();
        assert!(!mem_suspend_supported(&state));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deep_sleep_enabled_defaults_true_and_honors_disable_values() {
        let dir = temp_dir("deep-sleep-pref");
        let pref_file = dir.join("deep-sleep");

        // Missing file defaults to enabled.
        assert!(deep_sleep_enabled(&pref_file));

        for enabled in ["1", "on\n", "ON", "true", ""] {
            fs::write(&pref_file, enabled).unwrap();
            assert!(
                deep_sleep_enabled(&pref_file),
                "expected enabled for {enabled:?}"
            );
        }

        for disabled in ["0", "0\n", "off", "OFF\n", "false", "False\n", "  off  "] {
            fs::write(&pref_file, disabled).unwrap();
            assert!(
                !deep_sleep_enabled(&pref_file),
                "expected disabled for {disabled:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transfer_server_detection_validates_pid_and_httpd_cmdline() {
        let dir = temp_dir("transfer");
        let pidfile = dir.join("folio-transfer.pid");
        let proc_root = dir.join("proc");
        fs::create_dir_all(&proc_root).unwrap();

        assert!(!transfer_server_running_at(&pidfile, &proc_root));

        fs::write(&pidfile, "not-a-pid\n").unwrap();
        assert!(!transfer_server_running_at(&pidfile, &proc_root));

        fs::write(&pidfile, "0\n").unwrap();
        assert!(!transfer_server_running_at(&pidfile, &proc_root));

        // Stale PID with no /proc entry.
        fs::write(&pidfile, "4242\n").unwrap();
        assert!(!transfer_server_running_at(&pidfile, &proc_root));

        // PID reused by an unrelated process.
        let pid_dir = proc_root.join("4242");
        fs::create_dir_all(&pid_dir).unwrap();
        fs::write(pid_dir.join("cmdline"), b"/bin/sh\0-i\0").unwrap();
        assert!(!transfer_server_running_at(&pidfile, &proc_root));

        // Active BusyBox httpd transfer server.
        fs::write(
            pid_dir.join("cmdline"),
            b"busybox\0httpd\0-f\0-p\08080\0-h\0/usr/share/folio/www\0",
        )
        .unwrap();
        assert!(transfer_server_running_at(&pidfile, &proc_root));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn should_deep_sleep_checks_all_inhibitors() {
        let dir = temp_dir("should-deep-sleep");
        let state = dir.join("state");
        let pref_file = dir.join("deep-sleep");

        fs::write(&state, "freeze mem\n").unwrap();

        // Default pref (missing), mem supported, unplugged, no transfer server -> allowed.
        assert!(should_deep_sleep_with(&state, &pref_file, false, false));

        // USB plugged inhibits deep sleep.
        assert!(!should_deep_sleep_with(&state, &pref_file, true, false));

        // Transfer server running inhibits deep sleep.
        assert!(!should_deep_sleep_with(&state, &pref_file, false, true));

        // Explicit user disable inhibits deep sleep.
        fs::write(&pref_file, "off\n").unwrap();
        assert!(!should_deep_sleep_with(&state, &pref_file, false, false));

        // Re-enabling allows deep sleep again.
        fs::write(&pref_file, "on\n").unwrap();
        assert!(should_deep_sleep_with(&state, &pref_file, false, false));

        // Kernel without mem support inhibits deep sleep.
        fs::write(&state, "freeze\n").unwrap();
        assert!(!should_deep_sleep_with(&state, &pref_file, false, false));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enter_mem_suspend_writes_mem_newline() {
        let dir = temp_dir("enter-mem");
        let missing = dir.join("missing");
        assert!(enter_mem_suspend(&missing).is_err());

        let state = dir.join("state");
        fs::write(&state, b"").unwrap();
        enter_mem_suspend(&state).unwrap();
        assert_eq!(fs::read(&state).unwrap(), b"mem\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duration_to_poll_ms_avoids_submillisecond_spin() {
        assert_eq!(duration_to_poll_ms(Duration::ZERO), 0);
        assert_eq!(duration_to_poll_ms(Duration::from_micros(250)), 1);
        assert_eq!(duration_to_poll_ms(Duration::from_millis(250)), 250);
        assert_eq!(duration_to_poll_ms(Duration::from_secs(15)), 15_000);
    }
}
