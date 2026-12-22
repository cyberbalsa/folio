use anyhow::Result;
use fltk::{
    app,
    button::Button,
    draw,
    enums::{Align, Color, Event, Font, FrameType},
    frame::Frame,
    image::{PngImage, SvgImage},
    prelude::*,
    window::Window,
};
use folio_core as paths;
use folio_protocol::{Command as ControlCommand, send as send_control};
use freedesktop_desktop_entry as desktop;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
};

const HOME_W: i32 = 758;
const HOME_H: i32 = 888;
const CONTINUE_RECT: (i32, i32, i32, i32) = (40, 142, 678, 237);
const APP_GRID_X: i32 = 21;
const APP_GRID_Y: i32 = 472;
const APP_COL_STEP: i32 = 179;
const APP_ROW_STEP: i32 = 166;
const APP_TILE_W: i32 = 173;
const APP_TILE_H: i32 = 152;
const QUICK_BAR_Y: i32 = 812;
const QUICK_BAR_H: i32 = 64;
const LIGHT_STEP: i8 = 10;

#[derive(Clone, Copy)]
enum Msg {
    Refresh,
    Next,
    LightDelta(i8),
    Clean,
    Sleep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadingProgress {
    Percent(u8),
    Started,
    Unread,
}

fn app_tile_rect(index: usize) -> (i32, i32, i32, i32) {
    let x = APP_GRID_X + (index % 4) as i32 * APP_COL_STEP;
    let y = APP_GRID_Y + (index / 4) as i32 * APP_ROW_STEP;
    (x, y, APP_TILE_W, APP_TILE_H)
}

fn format_badge(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("epub") {
        Some("EPUB")
    } else if ext.eq_ignore_ascii_case("cbz") {
        Some("CBZ")
    } else if ext.eq_ignore_ascii_case("txt") {
        Some("TXT")
    } else if ext.eq_ignore_ascii_case("pdf") {
        Some("PDF")
    } else {
        None
    }
}

fn parse_reading_progress(raw: &str) -> ReadingProgress {
    let nums: Vec<usize> = raw
        .split_whitespace()
        .filter_map(|s| s.parse::<usize>().ok())
        .collect();
    if let Some(&pct) = nums.get(4) {
        return ReadingProgress::Percent(pct.min(100) as u8);
    }
    if nums.len() >= 2 && (nums[0] > 0 || nums[1] > 0 || nums.get(3).copied().unwrap_or(0) > 0) {
        ReadingProgress::Started
    } else {
        ReadingProgress::Unread
    }
}

fn read_book_progress(path: &Path) -> ReadingProgress {
    fs::read_to_string(paths::progress(path))
        .map(|s| parse_reading_progress(&s))
        .unwrap_or(ReadingProgress::Unread)
}

fn step_light(current: u8, delta: i8) -> u8 {
    current.saturating_add_signed(delta).min(100)
}

fn light_label(percent: Option<u8>) -> String {
    match percent {
        Some(p) => format!("Light {p}%"),
        None => "Light --".to_owned(),
    }
}

fn launch(mut cmd: Command) {
    match cmd.spawn() {
        Ok(mut child) => {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("{e}"),
    }
}

fn catalog() -> Vec<desktop::DesktopEntry> {
    let mut seen = HashSet::new();
    let mut apps = desktop::desktop_entries(&["en".into()]);
    apps.retain(|a| {
        seen.insert(a.appid.clone())
            && a.type_() == Some("Application")
            && !a.no_display()
            && !a.hidden()
            && a.only_show_in().is_none_or(|l| l.contains(&"Folio"))
            && !a.not_show_in().is_some_and(|l| l.contains(&"Folio"))
            && a.try_exec().is_none_or(|bin| {
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                    .any(|p| p.join(bin).is_file())
            })
            && a.exec().is_some()
    });
    apps.sort_by_key(|a| {
        (
            a.desktop_entry("X-Folio-Order")
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or(100),
            a.appid.clone(),
        )
    });
    apps
}

fn activate(a: &desktop::DesktopEntry) {
    if a.appid == paths::Component::Terminal.app_id() {
        launch(paths::terminal());
    } else if a.appid == paths::Component::Settings.app_id() {
        launch(paths::Component::Settings.command());
    } else if a.appid == paths::Component::Browser.app_id() {
        launch(paths::Component::Browser.command());
    } else if a.terminal() {
        if let Ok(args) = a.parse_exec()
            && !args.is_empty()
        {
            let mut cmd = paths::terminal();
            cmd.arg("--").args(args);
            launch(cmd);
        }
    } else {
        let mut cmd = Command::new("gio");
        cmd.arg("launch").arg(&a.path);
        launch(cmd);
    }
}

fn button(x: i32, y: i32, w: i32, h: i32, title: &str) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(title);
    b.set_frame(FrameType::FlatBox);
    b.set_color(Color::White);
    b.set_label_size(22);
    b.clear_visible_focus();
    b
}

fn control_button(x: i32, y: i32, w: i32, h: i32, title: &str) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(title);
    b.set_frame(FrameType::BorderBox);
    b.set_color(Color::White);
    b.set_label_font(Font::HelveticaBold);
    b.set_label_size(20);
    b.clear_visible_focus();
    b
}

fn label(x: i32, y: i32, w: i32, h: i32, title: &str, size: i32, font: Font) {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(title);
    f.set_label_font(font);
    f.set_label_size(size);
    f.set_align(Align::Inside | Align::Left | Align::Clip);
}

fn cover(x: i32, y: i32) {
    draw::set_draw_color(Color::from_rgb(38, 38, 38));
    draw::draw_rectf(x, y, 178, 219);
    draw::set_draw_color(Color::White);
    draw::draw_pie(x + 85, y + 27, 54, 54, 0., 360.);
    for (offset, shade) in [(88, 153u8), (124, 221), (161, 255)] {
        draw::set_draw_color(Color::from_rgb(shade, shade, shade));
        for i in 0..178 {
            let wave = (f64::from(i + offset) * 0.046).sin() * 12.
                + (f64::from(i - offset) * 0.02).cos() * 8.;
            draw::draw_line(x + i, y + offset + wave as i32, x + i, y + 211);
        }
    }
    draw::set_draw_color(Color::Black);
    draw::draw_rect(x, y, 178, 219);
    for ypos in [188, 194, 200] {
        draw::draw_line(x + 27, y + ypos, x + 73, y + ypos);
    }
    draw::draw_line(x + 15, y, x + 15, y + 218);
}

fn shelf(win: &mut Window, page: usize, s: app::Sender<Msg>) {
    win.clear();
    win.begin();
    label(40, 22, 500, 80, "Folio", 56, Font::HelveticaBold);
    label(
        513,
        51,
        208,
        35,
        "R E A D I N G   O S",
        18,
        Font::HelveticaBold,
    );
    let mut line = Frame::new(40, 111, 678, 3, None);
    line.draw(|_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(40, 111, 678, 3);
    });

    let book = paths::last_book();
    let has_book = book.is_some();
    let title = book
        .as_deref()
        .map(paths::title)
        .unwrap_or_else(|| "Library".to_owned());
    let badge = book.as_deref().and_then(format_badge);
    let progress = book
        .as_deref()
        .map(read_book_progress)
        .unwrap_or(ReadingProgress::Unread);

    let (cx, cy, cw, ch) = CONTINUE_RECT;
    let mut read = button(cx, cy, cw, ch, "");
    read.draw(move |_| {
        cover(40, 150);
        draw::set_draw_color(Color::Black);
        draw::set_font(Font::HelveticaBold, 18);
        draw::draw_text("CONTINUE READING", 252, 176);

        if let Some(fmt) = badge {
            draw::set_draw_color(Color::Black);
            draw::draw_rect(646, 154, 68, 28);
            draw::set_font(Font::HelveticaBold, 15);
            draw::draw_text2(fmt, 646, 154, 68, 28, Align::Center | Align::Inside);
        }

        draw::set_draw_color(Color::Black);
        draw::set_font(Font::Helvetica, 34);
        draw::draw_text2(
            &title,
            252,
            190,
            462,
            82,
            Align::Left | Align::Inside | Align::Wrap | Align::Clip,
        );

        if has_book {
            let (bar_pct, pct_text) = match progress {
                ReadingProgress::Percent(p) => (p, format!("{p}%")),
                ReadingProgress::Started => (12, "Started".to_owned()),
                ReadingProgress::Unread => (0, "0%".to_owned()),
            };
            let bar_x = 252;
            let bar_y = 286;
            let bar_w = 348;
            let bar_h = 10;
            draw::set_draw_color(Color::White);
            draw::draw_rectf(bar_x, bar_y, bar_w, bar_h);
            if bar_pct > 0 {
                let fill_w = ((bar_w - 2) * i32::from(bar_pct) / 100).max(2);
                draw::set_draw_color(Color::Black);
                draw::draw_rectf(bar_x + 1, bar_y + 1, fill_w, bar_h - 2);
            }
            draw::set_draw_color(Color::Black);
            draw::draw_rect(bar_x, bar_y, bar_w, bar_h);
            draw::set_font(Font::HelveticaBold, 16);
            draw::draw_text2(
                &pct_text,
                bar_x + bar_w + 10,
                bar_y - 6,
                104,
                22,
                Align::Left | Align::Inside,
            );
        }

        draw::set_draw_color(Color::Black);
        draw::draw_rectf(252, 316, 194, 52);
        draw::set_draw_color(Color::White);
        draw::set_font(Font::HelveticaBold, 21);
        draw::draw_text2(
            if has_book {
                "Open book"
            } else {
                "Open library"
            },
            252,
            316,
            194,
            52,
            Align::Center | Align::Inside,
        );
    });
    read.set_callback(move |_| {
        let mut cmd = Command::new("folio-reader");
        if let Some(p) = &book {
            cmd.arg(p);
        }
        launch(cmd);
    });

    let apps = catalog();
    let pages = apps.len().div_ceil(8).max(1);
    let page = page % pages;
    label(40, 398, 360, 52, "Applications", 30, Font::HelveticaBold);
    if pages > 1 {
        let mut more = button(
            486,
            398,
            232,
            52,
            &format!("More   {} / {}", page + 1, pages),
        );
        more.emit(s, Msg::Next);
    }

    for (i, a) in apps.into_iter().skip(page * 8).take(8).enumerate() {
        let (x, y, w, h) = app_tile_rect(i);
        let name = a.name(&["en"]).unwrap_or_default().to_string();
        let mut b = button(x, y, w, h, &name);
        b.set_align(Align::Bottom | Align::Inside | Align::Clip);
        b.set_label_size(20);
        let mut icon = Frame::new(x + 34, y + 4, 104, 104, None);
        let path = a.icon().and_then(|p| {
            if p.starts_with('/') {
                Some(PathBuf::from(p))
            } else {
                freedesktop_icons::lookup(p).with_size(128).find()
            }
        });
        if let Some(p) = path
            && let Ok(mut image) = PngImage::load(&p)
        {
            image.scale(102, 102, true, true);
            icon.set_image(Some(image));
        } else if let Some(p) = a.icon().filter(|p| p.ends_with(".svg"))
            && let Ok(mut image) = SvgImage::load(p)
        {
            image.scale(102, 102, true, true);
            icon.set_image(Some(image));
        } else {
            icon.set_frame(FrameType::BorderBox);
            icon.set_color(Color::White);
            icon.set_label_size(48);
            icon.set_label(&name.chars().take(1).collect::<String>());
        }
        b.set_callback(move |_| activate(&a));
    }

    let mut sep = Frame::new(40, 800, 678, 2, None);
    sep.draw(|_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(40, 800, 678, 2);
    });

    control_button(40, QUICK_BAR_Y, 110, QUICK_BAR_H, "Light -")
        .emit(s, Msg::LightDelta(-LIGHT_STEP));
    let mut light_readout = Frame::new(158, QUICK_BAR_Y, 170, QUICK_BAR_H, None);
    light_readout.set_frame(FrameType::BorderBox);
    light_readout.set_color(Color::White);
    light_readout.set_label_font(Font::Helvetica);
    light_readout.set_label_size(20);
    light_readout.set_label(&light_label(paths::frontlight_percent()));

    control_button(336, QUICK_BAR_Y, 110, QUICK_BAR_H, "Light +")
        .emit(s, Msg::LightDelta(LIGHT_STEP));
    control_button(466, QUICK_BAR_Y, 120, QUICK_BAR_H, "Clean").emit(s, Msg::Clean);
    control_button(598, QUICK_BAR_Y, 120, QUICK_BAR_H, "Sleep").emit(s, Msg::Sleep);

    win.end();
}

fn watch(s: app::Sender<Msg>) -> Result<()> {
    use inotify::{Inotify, WatchMask};
    let mut notify = Inotify::init()?;
    let mask = WatchMask::CLOSE_WRITE | WatchMask::DELETE | WatchMask::MOVE;
    for base in paths::data_dirs() {
        for sub in ["applications", "folio/books"] {
            let p = base.join(sub);
            if p.is_dir() {
                let _ = notify.watches().add(p, mask);
            }
        }
    }
    for dir in ["/mnt/kindle-books", "/mnt/kindle-docs"] {
        let p = Path::new(dir);
        if p.is_dir() {
            let _ = notify.watches().add(p, mask);
        }
    }
    let mut buf = [0; 4096];
    loop {
        notify.read_events_blocking(&mut buf)?.for_each(drop);
        s.send(Msg::Refresh);
    }
}

fn main() -> Result<()> {
    let application = app::App::default();
    app::background(255, 255, 255);
    let (s, r) = app::channel::<Msg>();
    let mut home = Window::new(0, 0, HOME_W, HOME_H, "Folio Home");
    home.set_xclass("org.folio.home");
    home.set_border(false);
    home.set_color(Color::White);
    home.end();
    home.set_callback(|_| {});
    home.handle(move |_, event| {
        if event == Event::Focus {
            s.send(Msg::Refresh);
        }
        false
    });
    let mut page = 0;
    shelf(&mut home, page, s);
    home.show();
    fs::write(paths::runtime()?.join("ready"), "home")?;
    thread::spawn(move || {
        if let Err(e) = watch(s) {
            eprintln!("launcher: {e}");
        }
    });
    while application.wait() {
        if let Some(msg) = r.recv() {
            match msg {
                Msg::Next => page += 1,
                Msg::Refresh => {}
                Msg::LightDelta(delta) => {
                    if let Some(current) = paths::frontlight_percent() {
                        let next = step_light(current, delta);
                        if let Err(e) = paths::set_frontlight_percent(next) {
                            eprintln!("frontlight: {e}");
                        } else {
                            let _ = paths::write_state(
                                &paths::config().join("folio/brightness"),
                                &next.to_string(),
                            );
                        }
                    }
                }
                Msg::Clean => {
                    if let Err(e) = send_control(&ControlCommand::Clean) {
                        eprintln!("clean: {e}");
                    }
                    continue;
                }
                Msg::Sleep => {
                    if let Err(e) = send_control(&ControlCommand::Sleep) {
                        eprintln!("sleep: {e}");
                    }
                    continue;
                }
            }
            shelf(&mut home, page, s);
            home.redraw();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains((x, y, w, h): (i32, i32, i32, i32), px: i32, py: i32) -> bool {
        px >= x && px < x + w && py >= y && py < y + h
    }

    #[test]
    fn parse_progress_handles_new_and_legacy_formats() {
        assert_eq!(
            parse_reading_progress("2 5 28 75 42"),
            ReadingProgress::Percent(42)
        );
        assert_eq!(
            parse_reading_progress("0 0 28 0 150"),
            ReadingProgress::Percent(100)
        );
        assert_eq!(
            parse_reading_progress("1 3 28 40"),
            ReadingProgress::Started
        );
        assert_eq!(parse_reading_progress("0 0 28 0"), ReadingProgress::Unread);
        assert_eq!(parse_reading_progress(""), ReadingProgress::Unread);
    }

    #[test]
    fn format_badges_match_supported_extensions() {
        assert_eq!(format_badge(Path::new("/books/a.EPUB")), Some("EPUB"));
        assert_eq!(format_badge(Path::new("/books/b.cbz")), Some("CBZ"));
        assert_eq!(format_badge(Path::new("/books/c.txt")), Some("TXT"));
        assert_eq!(format_badge(Path::new("/books/d.pdf")), Some("PDF"));
        assert_eq!(format_badge(Path::new("/books/e.PDF")), Some("PDF"));
        assert_eq!(format_badge(Path::new("/books/f.md")), None);
    }

    #[test]
    fn frontlight_stepping_clamps_bounds() {
        assert_eq!(step_light(0, -10), 0);
        assert_eq!(step_light(5, -10), 0);
        assert_eq!(step_light(40, 10), 50);
        assert_eq!(step_light(95, 10), 100);
        assert_eq!(light_label(Some(60)), "Light 60%");
        assert_eq!(light_label(None), "Light --");
    }

    #[test]
    fn smoke_test_tap_targets_remain_inside_expected_widgets() {
        // Home window sits below the 48px status bar.
        const STATUS_H: i32 = 48;
        assert!(contains(CONTINUE_RECT, 320, 320 - STATUS_H));
        assert!(contains(app_tile_rect(1), 285, 585 - STATUS_H));
        assert!(contains(app_tile_rect(3), 645, 580 - STATUS_H));
        // Row 2 ends above the quick controls divider at y=800.
        let (_, r2_y, _, r2_h) = app_tile_rect(4);
        assert!(r2_y + r2_h < 800);
        for i in 0..8 {
            let (tx, ty, tw, th) = app_tile_rect(i);
            assert!(tx >= 0 && tx + tw <= HOME_W);
            assert!(ty >= 0 && ty + th < 800);
        }
        const { assert!(QUICK_BAR_Y + QUICK_BAR_H < HOME_H) };
    }
}
