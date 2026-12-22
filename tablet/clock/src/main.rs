//! Minimalist high-contrast e-ink desk clock and Pomodoro reading timer.
use anyhow::Result;
use fltk::{
    app,
    button::Button,
    enums::{Align, Color, Event, Font, FrameType, Key},
    frame::Frame,
    prelude::*,
    window::Window,
};
use folio_core::BatteryInfo;
use folio_eink_client::Intent;
use folio_protocol::{Command, send};
use std::{
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const APP_W: i32 = 758;
const APP_H: i32 = 888;
const MIN_VALID_EPOCH: u64 = 1_735_689_600;
const PRESET_MINUTES: [u32; 4] = [15, 25, 45, 60];

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClockDisplay {
    time: String,
    date: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimerStatus {
    Idle,
    Running,
    Paused,
    Finished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadingTimer {
    preset_secs: u32,
    remaining_secs: u32,
    status: TimerStatus,
}

impl ReadingTimer {
    fn new(minutes: u32) -> Self {
        let secs = minutes.max(1) * 60;
        Self {
            preset_secs: secs,
            remaining_secs: secs,
            status: TimerStatus::Idle,
        }
    }

    fn select_preset(&mut self, minutes: u32) {
        let secs = minutes.max(1) * 60;
        self.preset_secs = secs;
        self.remaining_secs = secs;
        self.status = TimerStatus::Idle;
    }

    fn start(&mut self) {
        if self.status == TimerStatus::Finished || self.remaining_secs == 0 {
            self.remaining_secs = self.preset_secs;
        }
        self.status = TimerStatus::Running;
    }

    fn pause(&mut self) {
        if self.status == TimerStatus::Running {
            self.status = TimerStatus::Paused;
        }
    }

    fn toggle_start_pause(&mut self) {
        match self.status {
            TimerStatus::Running => self.pause(),
            TimerStatus::Idle | TimerStatus::Paused | TimerStatus::Finished => self.start(),
        }
    }

    fn reset(&mut self) {
        self.remaining_secs = self.preset_secs;
        self.status = TimerStatus::Idle;
    }

    /// Advances the timer by `elapsed_secs`. Returns `true` only on the transition to Finished.
    fn tick(&mut self, elapsed_secs: u32) -> bool {
        if self.status != TimerStatus::Running || elapsed_secs == 0 {
            return false;
        }
        self.remaining_secs = self.remaining_secs.saturating_sub(elapsed_secs);
        if self.remaining_secs == 0 {
            self.status = TimerStatus::Finished;
            true
        } else {
            false
        }
    }

    /// Quantizes running timer output to once per minute, or every 10s in the final minute,
    /// avoiding unnecessary EPDC refreshes.
    fn display_seconds(&self) -> u32 {
        match self.status {
            TimerStatus::Running => {
                if self.remaining_secs == 0 {
                    0
                } else if self.remaining_secs <= 60 {
                    self.remaining_secs.div_ceil(10) * 10
                } else {
                    self.remaining_secs.div_ceil(60) * 60
                }
            }
            TimerStatus::Idle | TimerStatus::Paused | TimerStatus::Finished => self.remaining_secs,
        }
    }

    fn formatted_remaining(&self) -> String {
        let secs = self.display_seconds();
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }

    fn progress_percent(&self) -> u32 {
        if self.preset_secs == 0 {
            return 0;
        }
        let elapsed = self.preset_secs.saturating_sub(self.display_seconds());
        ((u64::from(elapsed) * 100) / u64::from(self.preset_secs)).min(100) as u32
    }

    fn is_running(&self) -> bool {
        self.status == TimerStatus::Running
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayedSnapshot {
    time: String,
    date: String,
    battery: String,
    timer_text: String,
    timer_progress: u32,
    timer_status: TimerStatus,
    preset_secs: u32,
    show_timer: bool,
    fullscreen: bool,
    win_h: i32,
}

#[derive(Clone, Copy)]
enum Action {
    Tick,
    ToggleTimerPanel,
    SelectPreset(u32),
    ToggleTimerRun,
    ResetTimer,
    ToggleFullscreen,
    ExitFullscreen,
    Resize,
}

fn format_clock_parts(hour: i32, min: i32, wday: i32, mon: i32, mday: i32) -> Option<ClockDisplay> {
    if !(0..24).contains(&hour)
        || !(0..60).contains(&min)
        || !(0..7).contains(&wday)
        || !(0..12).contains(&mon)
        || !(1..=31).contains(&mday)
    {
        return None;
    }
    Some(ClockDisplay {
        time: format!("{hour:02}:{min:02}"),
        date: format!(
            "{}, {} {}",
            WEEKDAYS[wday as usize], MONTHS[mon as usize], mday
        ),
    })
}

fn read_local_clock(epoch_secs: u64) -> ClockDisplay {
    let fallback = || ClockDisplay {
        time: "--:--".into(),
        date: "Time not synced".into(),
    };
    if epoch_secs < MIN_VALID_EPOCH {
        return fallback();
    }
    #[allow(deprecated)]
    let Ok(t) = libc::time_t::try_from(epoch_secs) else {
        return fallback();
    };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: tzset refreshes zoneinfo for /etc/localtime; localtime_r writes to our local tm.
    let ok = unsafe {
        libc::tzset();
        !libc::localtime_r(&t, &mut tm).is_null()
    };
    if !ok {
        return fallback();
    }
    format_clock_parts(tm.tm_hour, tm.tm_min, tm.tm_wday, tm.tm_mon, tm.tm_mday)
        .unwrap_or_else(fallback)
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn format_battery(info: Option<BatteryInfo>) -> String {
    match info {
        Some(bat) if bat.charging => format!("Battery {}%  •  Charging", bat.capacity),
        Some(bat) if bat.full => "Battery 100%  •  Full".into(),
        Some(bat) if bat.capacity <= 20 => format!("LOW Battery {}%", bat.capacity),
        Some(bat) => format!("Battery {}%", bat.capacity),
        None => "USB Power".into(),
    }
}

fn build_snapshot(
    timer: &ReadingTimer,
    show_timer: bool,
    fullscreen: bool,
    win_h: i32,
) -> DisplayedSnapshot {
    let clock = read_local_clock(current_epoch_secs());
    let battery = format_battery(BatteryInfo::read());
    DisplayedSnapshot {
        time: clock.time,
        date: clock.date,
        battery,
        timer_text: timer.formatted_remaining(),
        timer_progress: timer.progress_percent(),
        timer_status: timer.status,
        preset_secs: timer.preset_secs,
        show_timer,
        fullscreen,
        win_h,
    }
}

fn centered_label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, bold: bool) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    if bold {
        f.set_label_font(Font::HelveticaBold);
    }
    f.set_align(Align::Center | Align::Inside | Align::Clip);
    f
}

fn button(x: i32, y: i32, w: i32, h: i32, text: &str, primary: bool) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(text);
    b.set_label_size(22);
    b.set_frame(FrameType::BorderBox);
    b.clear_visible_focus();
    if primary {
        b.set_color(Color::Black);
        b.set_label_color(Color::White);
    } else {
        b.set_color(Color::White);
    }
    b
}

fn set_intent(w: &Window, intent: Intent) {
    if let Err(e) = folio_eink_client::hint(w, intent, None, false) {
        eprintln!("Optional e-paper hints unavailable: {e}");
    }
}

fn paint_progress_bar(x: i32, y: i32, w: i32, h: i32, percent: u32) {
    let mut bar = Frame::new(x, y, w, h, None);
    bar.draw(move |_| {
        use fltk::draw::*;
        set_draw_color(Color::White);
        draw_rectf(x, y, w, h);
        let fill_w = ((w as u64 * u64::from(percent.min(100))) / 100) as i32;
        set_draw_color(Color::Black);
        if fill_w > 0 {
            draw_rectf(x, y, fill_w, h);
        }
        draw_rect(x, y, w, h);
    });
}

fn paint_clock(w: &mut Window, snap: &DisplayedSnapshot, s: app::Sender<Action>) {
    w.clear();
    w.begin();

    if snap.fullscreen {
        let h = snap.win_h.max(APP_H);
        let center_y = h / 2 - 140;
        centered_label(16, center_y, APP_W - 32, 200, &snap.time, 184, true);
        centered_label(32, center_y + 206, APP_W - 64, 54, &snap.date, 34, false);
        centered_label(32, center_y + 272, APP_W - 64, 44, &snap.battery, 24, true);

        match snap.timer_status {
            TimerStatus::Finished => {
                let mut banner = centered_label(
                    120,
                    center_y + 344,
                    APP_W - 240,
                    66,
                    "Session Complete!",
                    28,
                    true,
                );
                banner.set_frame(FrameType::FlatBox);
                banner.set_color(Color::Black);
                banner.set_label_color(Color::White);
            }
            TimerStatus::Running | TimerStatus::Paused => {
                let state = if snap.timer_status == TimerStatus::Paused {
                    "Paused"
                } else {
                    "Reading Timer"
                };
                centered_label(
                    80,
                    center_y + 344,
                    APP_W - 160,
                    48,
                    &format!("{state}   {}", snap.timer_text),
                    26,
                    true,
                );
                paint_progress_bar(160, center_y + 402, APP_W - 320, 16, snap.timer_progress);
            }
            TimerStatus::Idle => {}
        }

        let mut exit_btn = button(APP_W - 180, h - 88, 144, 58, "Exit Full", false);
        exit_btn.set_label_size(20);
        exit_btn.emit(s, Action::ExitFullscreen);
    } else {
        let mut heading = Frame::new(42, 20, 210, 72, None);
        heading.set_label("Clock");
        heading.set_label_size(42);
        heading.set_label_font(Font::HelveticaBold);
        heading.set_align(Align::Left | Align::Inside);

        let mut timer_btn = button(274, 24, 152, 66, "Timer", snap.show_timer);
        timer_btn.set_label_size(21);
        timer_btn.emit(s, Action::ToggleTimerPanel);

        let mut full_btn = button(438, 24, 130, 66, "Full", false);
        full_btn.set_label_size(21);
        full_btn.emit(s, Action::ToggleFullscreen);

        let mut done_btn = button(580, 24, 134, 66, "Done", false);
        done_btn.set_label_size(21);
        done_btn.set_callback(|_| app::quit());

        if snap.show_timer {
            centered_label(20, 114, APP_W - 40, 154, &snap.time, 136, true);
            centered_label(42, 272, APP_W - 84, 44, &snap.date, 28, false);
            centered_label(42, 322, APP_W - 84, 38, &snap.battery, 22, true);

            let mut divider = Frame::new(42, 376, APP_W - 84, 2, None);
            divider.set_frame(FrameType::FlatBox);
            divider.set_color(Color::Black);

            centered_label(42, 392, APP_W - 84, 38, "Reading Timer", 24, true);

            let step = (APP_W - 84) / PRESET_MINUTES.len() as i32;
            for (i, &mins) in PRESET_MINUTES.iter().enumerate() {
                let selected = snap.preset_secs == mins * 60;
                let mut preset_btn = button(
                    42 + i as i32 * step,
                    442,
                    step - 10,
                    64,
                    &format!("{mins} min"),
                    selected,
                );
                preset_btn.set_label_size(20);
                preset_btn.emit(s, Action::SelectPreset(mins));
            }

            if snap.timer_status == TimerStatus::Finished {
                let mut banner =
                    centered_label(42, 528, APP_W - 84, 86, "Session Complete!", 34, true);
                banner.set_frame(FrameType::FlatBox);
                banner.set_color(Color::Black);
                banner.set_label_color(Color::White);
            } else {
                centered_label(42, 526, APP_W - 84, 92, &snap.timer_text, 72, true);
            }

            paint_progress_bar(42, 636, APP_W - 84, 24, snap.timer_progress);

            let run_label = match snap.timer_status {
                TimerStatus::Running => "Pause",
                TimerStatus::Paused => "Resume",
                TimerStatus::Idle | TimerStatus::Finished => "Start",
            };
            button(42, 692, 438, 78, run_label, true).emit(s, Action::ToggleTimerRun);
            button(494, 692, 220, 78, "Reset", false).emit(s, Action::ResetTimer);

            let cadence_note = match snap.timer_status {
                TimerStatus::Running => "Updates each minute (every 10s in final minute)",
                TimerStatus::Paused => "Timer paused",
                TimerStatus::Finished => "Great reading session! Tap Start or Reset.",
                TimerStatus::Idle => "Choose a duration and tap Start",
            };
            centered_label(42, 792, APP_W - 84, 42, cadence_note, 20, false);
        } else {
            centered_label(16, 232, APP_W - 32, 196, &snap.time, 172, true);
            centered_label(42, 444, APP_W - 84, 52, &snap.date, 34, false);
            centered_label(42, 514, APP_W - 84, 44, &snap.battery, 24, true);

            match snap.timer_status {
                TimerStatus::Finished => {
                    let mut banner =
                        centered_label(110, 604, APP_W - 220, 66, "Session Complete!", 28, true);
                    banner.set_frame(FrameType::FlatBox);
                    banner.set_color(Color::Black);
                    banner.set_label_color(Color::White);
                }
                TimerStatus::Running | TimerStatus::Paused => {
                    let prefix = if snap.timer_status == TimerStatus::Paused {
                        "Timer Paused"
                    } else {
                        "Timer"
                    };
                    centered_label(
                        80,
                        604,
                        APP_W - 160,
                        48,
                        &format!("{prefix}   {}", snap.timer_text),
                        26,
                        true,
                    );
                    paint_progress_bar(160, 664, APP_W - 320, 18, snap.timer_progress);
                }
                TimerStatus::Idle => {}
            }
        }
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
}

fn spawn_ticker(running_signal: Arc<(Mutex<bool>, Condvar)>, s: app::Sender<Action>) {
    thread::spawn(move || {
        let (lock, cvar) = &*running_signal;
        loop {
            let guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let wait = if *guard {
                Duration::from_secs(1)
            } else {
                let secs = current_epoch_secs();
                Duration::from_secs((60 - secs % 60).max(1))
            };
            let _ = cvar.wait_timeout(guard, wait);
            s.send(Action::Tick);
        }
    });
}

fn notify_ticker(running_signal: &Arc<(Mutex<bool>, Condvar)>, running: bool) {
    let (lock, cvar) = &**running_signal;
    if let Ok(mut flag) = lock.lock() {
        *flag = running;
        cvar.notify_all();
    }
}

fn main() -> Result<()> {
    let application = app::App::default();
    app::background(255, 255, 255);
    let (s, r) = app::channel::<Action>();

    let mut w = Window::new(0, 0, APP_W, APP_H, "Clock");
    w.set_xclass("org.folio.clock");
    w.set_border(false);
    w.set_color(Color::White);
    w.end();

    let mut previous_height = w.height();
    w.resize_callback(move |_, _, _, _, height| {
        if previous_height != height {
            previous_height = height;
            s.send(Action::Resize);
        }
    });

    w.handle(move |_, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            s.send(Action::ExitFullscreen);
            true
        } else {
            false
        }
    });

    w.set_callback(|_| {
        if app::event() == Event::Close {
            let _ = send(&Command::Fullscreen(false));
            app::quit();
        }
    });

    w.show();

    let running_signal = Arc::new((Mutex::new(false), Condvar::new()));
    spawn_ticker(Arc::clone(&running_signal), s);

    let mut timer = ReadingTimer::new(25);
    let mut show_timer = false;
    let mut fullscreen = false;
    let mut last_tick = Instant::now();
    let mut subsec_accum = Duration::ZERO;

    let initial = build_snapshot(&timer, show_timer, fullscreen, w.height());
    paint_clock(&mut w, &initial, s);
    let mut last_rendered = initial;

    while application.wait() {
        let mut had_action = false;
        let mut just_finished = false;
        while let Some(action) = r.recv() {
            had_action = true;
            match action {
                Action::Tick => {
                    let now = Instant::now();
                    if timer.is_running() {
                        subsec_accum += now.saturating_duration_since(last_tick);
                        let whole_secs = subsec_accum.as_secs();
                        if whole_secs > 0 {
                            subsec_accum -= Duration::from_secs(whole_secs);
                            let step = u32::try_from(whole_secs).unwrap_or(u32::MAX);
                            if timer.tick(step) {
                                just_finished = true;
                                notify_ticker(&running_signal, false);
                            }
                        }
                    } else {
                        subsec_accum = Duration::ZERO;
                    }
                    last_tick = now;
                }
                Action::ToggleTimerPanel => {
                    show_timer = !show_timer;
                }
                Action::SelectPreset(mins) => {
                    timer.select_preset(mins);
                    subsec_accum = Duration::ZERO;
                    last_tick = Instant::now();
                    notify_ticker(&running_signal, false);
                }
                Action::ToggleTimerRun => {
                    timer.toggle_start_pause();
                    subsec_accum = Duration::ZERO;
                    last_tick = Instant::now();
                    notify_ticker(&running_signal, timer.is_running());
                }
                Action::ResetTimer => {
                    timer.reset();
                    subsec_accum = Duration::ZERO;
                    last_tick = Instant::now();
                    notify_ticker(&running_signal, false);
                }
                Action::ToggleFullscreen => {
                    fullscreen = !fullscreen;
                    let _ = send(&Command::Fullscreen(fullscreen));
                }
                Action::ExitFullscreen => {
                    if fullscreen || w.height() > APP_H {
                        fullscreen = false;
                        let _ = send(&Command::Fullscreen(false));
                    }
                }
                Action::Resize => {
                    fullscreen = w.height() > APP_H;
                }
            }
        }

        if had_action {
            let next = build_snapshot(&timer, show_timer, fullscreen, w.height());
            if next != last_rendered {
                paint_clock(&mut w, &next, s);
                last_rendered = next;
                if just_finished {
                    let _ = send(&Command::Clean);
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_clock_time_and_date() {
        let display = format_clock_parts(9, 5, 1, 11, 21).unwrap();
        assert_eq!(display.time, "09:05");
        assert_eq!(display.date, "Monday, December 21");

        let midnight = format_clock_parts(0, 0, 0, 0, 1).unwrap();
        assert_eq!(midnight.time, "00:00");
        assert_eq!(midnight.date, "Sunday, January 1");

        let late = format_clock_parts(23, 59, 6, 6, 4).unwrap();
        assert_eq!(late.time, "23:59");
        assert_eq!(late.date, "Saturday, July 4");

        assert_eq!(format_clock_parts(24, 0, 0, 0, 1), None);
        assert_eq!(format_clock_parts(12, 60, 0, 0, 1), None);
        assert_eq!(format_clock_parts(12, 0, 7, 0, 1), None);
        assert_eq!(format_clock_parts(12, 0, 0, 12, 1), None);
        assert_eq!(format_clock_parts(12, 0, 0, 0, 0), None);
    }

    #[test]
    fn hides_unsynced_epoch_clock() {
        let unsynced = read_local_clock(0);
        assert_eq!(unsynced.time, "--:--");
        assert_eq!(unsynced.date, "Time not synced");

        let old = read_local_clock(1_700_000_000);
        assert_eq!(old.time, "--:--");
    }

    #[test]
    fn formats_battery_states() {
        let charging = BatteryInfo {
            capacity: 82,
            charging: true,
            full: false,
            voltage_uv: None,
            current_ua: None,
        };
        let full = BatteryInfo {
            capacity: 100,
            charging: false,
            full: true,
            voltage_uv: None,
            current_ua: None,
        };
        let low = BatteryInfo {
            capacity: 14,
            charging: false,
            full: false,
            voltage_uv: None,
            current_ua: None,
        };
        let normal = BatteryInfo {
            capacity: 67,
            charging: false,
            full: false,
            voltage_uv: None,
            current_ua: None,
        };
        assert_eq!(format_battery(Some(charging)), "Battery 82%  •  Charging");
        assert_eq!(format_battery(Some(full)), "Battery 100%  •  Full");
        assert_eq!(format_battery(Some(low)), "LOW Battery 14%");
        assert_eq!(format_battery(Some(normal)), "Battery 67%");
        assert_eq!(format_battery(None), "USB Power");
    }

    #[test]
    fn timer_state_machine_and_eink_quantization() {
        let mut t = ReadingTimer::new(25);
        assert_eq!(t.status, TimerStatus::Idle);
        assert_eq!(t.formatted_remaining(), "25:00");
        assert_eq!(t.progress_percent(), 0);

        // Idle timer ignores ticks.
        assert!(!t.tick(30));
        assert_eq!(t.remaining_secs, 1500);

        // Start and tick within first minute: stays quantized at 25:00 until 1440s.
        t.start();
        assert!(t.is_running());
        assert!(!t.tick(1));
        assert_eq!(t.formatted_remaining(), "25:00");
        assert!(!t.tick(58));
        assert_eq!(t.formatted_remaining(), "25:00");
        assert!(!t.tick(1));
        assert_eq!(t.formatted_remaining(), "24:00");

        // Pause freezes countdown and shows exact remaining time.
        assert!(!t.tick(17));
        t.pause();
        assert_eq!(t.status, TimerStatus::Paused);
        assert_eq!(t.formatted_remaining(), "23:43");
        assert!(!t.tick(100));
        assert_eq!(t.remaining_secs, 1423);

        // Switch preset and test final minute 10s quantization + finish transition.
        t.select_preset(15);
        assert_eq!(t.status, TimerStatus::Idle);
        assert_eq!(t.formatted_remaining(), "15:00");
        t.start();
        assert!(!t.tick(14 * 60)); // 60s left
        assert_eq!(t.formatted_remaining(), "01:00");
        assert!(!t.tick(1)); // 59s left -> 01:00
        assert_eq!(t.formatted_remaining(), "01:00");
        assert!(!t.tick(9)); // 50s left -> 00:50
        assert_eq!(t.formatted_remaining(), "00:50");
        assert!(!t.tick(40)); // 10s left -> 00:10
        assert_eq!(t.formatted_remaining(), "00:10");
        assert!(t.tick(10)); // 0s left -> Finished!
        assert_eq!(t.status, TimerStatus::Finished);
        assert_eq!(t.formatted_remaining(), "00:00");
        assert_eq!(t.progress_percent(), 100);

        // Subsequent ticks while Finished return false.
        assert!(!t.tick(10));

        // Reset returns cleanly to Idle at selected preset.
        t.reset();
        assert_eq!(t.status, TimerStatus::Idle);
        assert_eq!(t.formatted_remaining(), "15:00");
        assert_eq!(t.progress_percent(), 0);
    }
}
