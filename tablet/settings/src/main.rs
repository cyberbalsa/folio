//! Tablet controls. Hardware work stays out of the event loop during association and NTP.
mod clock;
mod hardware;
mod saver;
mod wifi;

use anyhow::Result;
use fltk::{
    app,
    button::Button,
    enums::{Align, Color, Font, FrameType},
    frame::Frame,
    input::{Input, SecretInput},
    prelude::*,
    window::Window,
};
use folio_wake::Wake;
use hardware as hw;
use std::{env, fs, thread};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Menu,
    Return,
    Screen,
    Profiles(usize),
    Sleep,
    Art,
    Wifi,
    Usb,
    Time,
    Regions,
    Cities(usize, usize),
}
#[derive(Clone)]
enum Action {
    Go(Page),
    Return,
    Light(u32),
    Clean(u32),
    Profile(folio_refresh::Name),
    Idle(u32),
    Wake(Wake),
    Art(&'static str),
    Sleep,
    Usb(&'static str),
    Wifi(bool),
    Join(String, String),
    Sync,
    Auto(bool),
    Zone(String),
    Finished(String),
}
type Send = app::Sender<Action>;
fn label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, bold: bool) {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    if bold {
        f.set_label_font(Font::HelveticaBold);
    }
    f.set_align(Align::Left | Align::Inside | Align::Wrap | Align::Clip);
}
fn button(x: i32, y: i32, w: i32, h: i32, text: &str, selected: bool) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(text);
    b.set_label_size(23);
    b.set_frame(FrameType::BorderBox);
    b.clear_visible_focus();
    if selected {
        b.set_color(Color::Black);
        b.set_label_color(Color::White);
    } else {
        b.set_color(Color::White);
    }
    b
}
fn row(y: i32, name: &str, desc: &str, page: Page, s: Send) {
    let mut b = button(38, y, 682, 107, "", false);
    b.draw(move |b| {
        use fltk::draw::*;
        set_draw_color(Color::White);
        draw_rectf(b.x(), b.y(), b.w(), b.h());
        set_draw_color(Color::Black);
        draw_line(38, y + 106, 720, y + 106);
        draw_line(686, y + 41, 698, y + 53);
        draw_line(698, y + 53, 686, y + 65);
    });
    b.emit(s, Action::Go(page));
    label(48, y + 11, 620, 44, name, 29, true);
    label(48, y + 55, 615, 43, desc, 21, false);
}
fn choices(y: i32, items: &[(&str, bool, Action)], s: Send) {
    let step = 682 / items.len() as i32;
    for (i, (name, on, a)) in items.iter().enumerate() {
        button(42 + step * i as i32, y, step - 10, 76, name, *on).emit(s, a.clone());
    }
}
fn title(page: Page) -> &'static str {
    match page {
        Page::Menu => "Settings",
        Page::Return => "Return to Kindle",
        Page::Screen => "Light & display",
        Page::Profiles(_) => "Refresh scripts",
        Page::Sleep => "Sleep",
        Page::Art => "Screensaver",
        Page::Wifi => "Wi-Fi",
        Page::Usb => "USB",
        Page::Time => "Date & time",
        Page::Regions | Page::Cities(_, _) => "Time zone",
    }
}
fn art() -> &'static str {
    match hw::pref("screensaver").as_str() {
        "blank" => "White screen",
        "book" => "Book title",
        _ => "Moonlit hills",
    }
}
fn radio() -> &'static str {
    match hw::link_up("wlan0") {
        None => "Hardware unavailable",
        Some(false) => "Off",
        Some(true) if wifi::connected() => "Connected",
        Some(true) => "On, disconnected",
    }
}
fn usb() -> &'static str {
    if folio_core::session_limit().is_some() {
        return "USB networking off";
    }
    match hw::pref("usb").as_str() {
        "off" => "Console only",
        "awake" => "Networking while awake",
        _ => "Console and networking",
    }
}
fn idle() -> String {
    match folio_core::sleep_minutes() {
        0 => "Manual only".into(),
        1 => "After 1 minute".into(),
        n => format!("After {n} minutes"),
    }
}
fn level() -> String {
    hw::percent().map_or_else(
        |_| "Frontlight unavailable".into(),
        |p| format!("Frontlight   {p}%"),
    )
}
fn interval() -> u32 {
    fs::read_to_string(hw::INTERVAL)
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or(12)
}
fn menu(s: Send) {
    let entries = [
        (Page::Screen, level()),
        (Page::Sleep, idle()),
        (Page::Art, art().into()),
        (Page::Wifi, radio().into()),
        (Page::Usb, usb().into()),
        (Page::Time, clock::current()),
    ];
    for (i, (page, desc)) in entries.iter().enumerate() {
        row(109 + i as i32 * 107, title(*page), desc, *page, s);
    }
    if folio_core::session_limit().is_some() {
        button(42, 781, 320, 78, "Sleep now", false).emit(s, Action::Sleep);
        button(376, 781, 340, 78, "Return to Kindle", true).emit(s, Action::Go(Page::Return));
    } else {
        button(42, 781, 674, 78, "Sleep now", true).emit(s, Action::Sleep);
    }
}
fn return_page(s: Send) {
    label(44, 160, 668, 70, "End this Folio session?", 32, true);
    label(
        44,
        258,
        660,
        145,
        "Save your work first. Apps will close and the Kindle will restart into Amazon software.",
        25,
        false,
    );
    label(
        44,
        416,
        660,
        120,
        "Your books and Folio settings will be here next time you open Folio from KUAL.",
        23,
        false,
    );
    button(42, 606, 674, 80, "Restart into Kindle", true).emit(s, Action::Return);
    button(42, 704, 674, 80, "Keep using Folio", false).emit(s, Action::Go(Page::Menu));
}
fn screen(s: Send) {
    label(42, 123, 674, 60, &level(), 31, true);
    if let Ok(p) = hw::percent() {
        let mut rail = Frame::new(42, 203, 674, 21, None);
        rail.draw(move |_| {
            fltk::draw::set_draw_color(Color::Black);
            fltk::draw::draw_rect(42, 203, 674, 21);
            fltk::draw::draw_rectf(42, 203, (674 * p / 100) as i32, 21);
        });
        choices(
            257,
            &[
                ("Off", p == 0, Action::Light(0)),
                ("− 5%", false, Action::Light(p.saturating_sub(5))),
                ("+ 5%", false, Action::Light((p + 5).min(100))),
                ("Max", p == 100, Action::Light(100)),
            ],
            s,
        );
        choices(
            349,
            &[
                ("10%", p == 10, Action::Light(10)),
                ("25%", p == 25, Action::Light(25)),
                ("50%", p == 50, Action::Light(50)),
                ("75%", p == 75, Action::Light(75)),
            ],
            s,
        );
    }
    label(42, 466, 674, 55, "Full panel cleaning", 31, true);
    label(
        42,
        526,
        670,
        82,
        "Only whole-screen updates count here. Small changes clear locally after four times this interval.",
        22,
        false,
    );
    let n = interval();
    choices(
        626,
        &[
            ("Manual", n == 0, Action::Clean(0)),
            ("Every 6", n == 6, Action::Clean(6)),
            ("Every 12", n == 12, Action::Clean(12)),
            ("Every 24", n == 24, Action::Clean(24)),
        ],
        s,
    );
    row(
        710,
        "Refresh script",
        folio_refresh::selected().as_str(),
        Page::Profiles(0),
        s,
    );
}
fn profiles(s: Send, p: usize) {
    let selected = folio_refresh::selected();
    let entries = folio_refresh::names();
    label(
        42,
        117,
        671,
        89,
        "Choose a default. Small changes refresh locally. Typing skips extra passes.",
        21,
        false,
    );
    for (i, name) in entries.iter().skip(p * 5).take(5).enumerate() {
        let desc = match name.as_str() {
            "standard" => "Standard   /   no extra passes",
            "invert" => "Invert   /   full screen every 12 updates",
            "paper" => "Paper   /   clear changed pixels every 8",
            "fade" => "Fade   /   lighten, then clear every 10",
            n => n,
        };
        button(42, 222 + i as i32 * 93, 670, 79, desc, *name == selected)
            .emit(s, Action::Profile(name.clone()));
    }
    if p > 0 {
        button(42, 705, 205, 78, "Previous", false).emit(s, Action::Go(Page::Profiles(p - 1)));
    }
    if (p + 1) * 5 < entries.len() {
        button(512, 705, 200, 78, "Next", false).emit(s, Action::Go(Page::Profiles(p + 1)));
    }
}
fn sleeping(s: Send) {
    label(42, 147, 663, 53, "Sleep after inactivity", 30, true);
    let m = folio_core::sleep_minutes();
    choices(
        226,
        &[
            ("1 min", m == 1, Action::Idle(1)),
            ("5 min", m == 5, Action::Idle(5)),
            ("15 min", m == 15, Action::Idle(15)),
            ("30 min", m == 30, Action::Idle(30)),
            ("Never", m == 0, Action::Idle(0)),
        ],
        s,
    );
    label(42, 327, 663, 53, "Wake with", 30, true);
    let wake = Wake::from_setting(&hw::pref("wake"));
    choices(
        394,
        &[
            ("Tap", wake == Wake::Tap, Action::Wake(Wake::Tap)),
            (
                "Power button",
                wake == Wake::Power,
                Action::Wake(Wake::Power),
            ),
            ("Both", wake == Wake::Both, Action::Wake(Wake::Both)),
        ],
        s,
    );
    let info = if wake != Wake::Tap && wake.arm().1.is_none() {
        "Power button unavailable. Tap will wake the screen."
    } else {
        "Sleep turns off the light and shows a still image. Apps keep running."
    };
    label(42, 485, 666, 81, info, 23, false);
    row(566, "Screensaver", art(), Page::Art, s);
    button(42, 701, 674, 78, "Sleep now", true).emit(s, Action::Sleep);
}
fn artwork(s: Send) {
    for (i, (name, desc, id)) in [
        (
            "Moonlit hills",
            "A night landscape in four shades of ink.",
            "moon",
        ),
        (
            "Book title",
            "Show the title of your most recent book.",
            "book",
        ),
        ("White screen", "A blank page for privacy.", "blank"),
    ]
    .iter()
    .enumerate()
    {
        let y = 154 + i as i32 * 161;
        button(42, y, 670, 80, name, art() == *name).emit(s, Action::Art(id));
        label(48, y + 85, 655, 50, desc, 22, false);
    }
    button(42, 702, 670, 80, "Preview screensaver", false).emit(s, Action::Sleep);
}
fn wireless(s: Send, busy: bool) {
    label(42, 111, 678, 56, radio(), 26, true);
    let Some(on) = hw::link_up("wlan0") else {
        return;
    };
    if !on {
        button(42, 190, 670, 78, "Turn on Wi-Fi", false).emit(s, Action::Wifi(true));
        label(
            42,
            304,
            660,
            130,
            "Turn on the radio to join a WPA2 Personal network. Wi-Fi starts off on every boot.",
            24,
            false,
        );
        return;
    }
    if busy {
        return;
    }
    button(480, 114, 231, 58, "Turn off", false).emit(s, Action::Wifi(false));
    label(42, 203, 175, 72, "Network", 23, true);
    let mut id = Input::new(221, 203, 491, 72, None);
    id.set_frame(FrameType::BorderBox);
    id.set_text_size(25);
    label(42, 291, 175, 72, "Password", 23, true);
    let mut key = SecretInput::new(221, 291, 491, 72, None);
    key.set_frame(FrameType::BorderBox);
    key.set_text_size(25);
    button(42, 391, 670, 75, "Join WPA2 network", true).set_callback(move |_| {
        s.send(Action::Join(id.value(), key.value()));
        key.set_value("");
    });
    label(
        42,
        476,
        677,
        58,
        "Network details are kept in RAM for this boot.",
        21,
        false,
    );
}
fn usb_page(s: Send) {
    if hw::link_up("usb0").is_none() {
        label(42, 150, 654, 97, "USB networking unavailable.", 25, false);
        return;
    }
    label(42, 134, 675, 63, "USB networking", 30, true);
    for (i, (text, key)) in [
        ("Console and networking", "on"),
        ("Networking while awake", "awake"),
        ("Console only", "off"),
    ]
    .iter()
    .enumerate()
    {
        button(42, 217 + i as i32 * 100, 674, 79, text, usb() == *text).emit(s, Action::Usb(key));
    }
    label(
        42,
        542,
        668,
        175,
        "The serial maintenance console stays available in all modes. The USB network address is 192.0.2.2. The mounted user volume stays private to Folio.",
        24,
        false,
    );
}
fn time_page(s: Send, busy: bool) {
    row(138, "Time zone", &clock::current(), Page::Regions, s);
    let auto = hw::pref("ntp") != "off";
    label(42, 287, 657, 65, "Sync after joining Wi-Fi", 28, true);
    choices(
        370,
        &[
            ("On", auto, Action::Auto(true)),
            ("Off", !auto, Action::Auto(false)),
        ],
        s,
    );
    if !busy {
        button(42, 503, 670, 80, "Sync time now", false).emit(s, Action::Sync);
    }
    label(
        42,
        626,
        662,
        142,
        "The clock starts from the stock system. A one-time NTP request to pool.ntp.org corrects it over Wi-Fi. Local time follows the selected city.",
        23,
        false,
    );
}
fn zones(s: Send, page: Page) {
    let zones = clock::zones();
    let mut groups: Vec<_> = zones.iter().filter_map(|z| z.split('/').next()).collect();
    groups.dedup();
    match page {
        Page::Regions => {
            for (i, g) in groups.iter().enumerate() {
                button(
                    42 + 342 * (i % 2) as i32,
                    142 + 98 * (i / 2) as i32,
                    332,
                    79,
                    if *g == "Etc" { "UTC" } else { g },
                    false,
                )
                .emit(s, Action::Go(Page::Cities(i, 0)));
            }
        }
        Page::Cities(g, p) => {
            let Some(group) = groups.get(g) else {
                return;
            };
            let list: Vec<_> = zones
                .iter()
                .filter(|z| z.starts_with(&format!("{group}/")))
                .collect();
            let current = clock::current();
            for (i, z) in list.iter().skip(8 * p).take(8).enumerate() {
                let name = z.replace('_', " ");
                button(42, 117 + 81 * i as i32, 668, 73, &name, current == name)
                    .emit(s, Action::Zone((*z).clone()));
            }
            if p > 0 {
                button(42, 783, 176, 75, "Previous", false)
                    .emit(s, Action::Go(Page::Cities(g, p - 1)));
            }
            label(
                297,
                783,
                195,
                75,
                &format!("{}  /  {}", p + 1, list.len().div_ceil(8)),
                23,
                true,
            );
            if 8 * (p + 1) < list.len() {
                button(531, 783, 180, 75, "Next", false)
                    .emit(s, Action::Go(Page::Cities(g, p + 1)));
            }
        }
        _ => {}
    }
}

fn keyboard(_: &Window, show: bool) -> Result<()> {
    folio_protocol::send(&folio_protocol::Command::Input(show))
}
fn paint(w: &mut Window, page: Page, s: Send, message: &str, busy: bool) {
    w.clear();
    w.begin();
    label(42, 19, 490, 81, title(page), 43, true);
    if page == Page::Menu {
        button(558, 20, 154, 75, "Done", false).set_callback(|_| app::quit());
    } else {
        let parent = match page {
            Page::Profiles(_) => Page::Screen,
            Page::Regions => Page::Time,
            Page::Cities(_, _) => Page::Regions,
            _ => Page::Menu,
        };
        button(558, 20, 154, 75, "Back", false).emit(s, Action::Go(parent));
    }
    match page {
        Page::Menu => menu(s),
        Page::Return => return_page(s),
        Page::Screen => screen(s),
        Page::Profiles(p) => profiles(s, p),
        Page::Sleep => sleeping(s),
        Page::Art => artwork(s),
        Page::Wifi => wireless(s, busy),
        Page::Usb => usb_page(s),
        Page::Time => time_page(s, busy),
        Page::Regions | Page::Cities(_, _) => zones(s, page),
    }
    if !message.is_empty() {
        label(
            42,
            if page == Page::Wifi && busy { 226 } else { 797 },
            669,
            80,
            message,
            22,
            true,
        );
    }
    w.end();
    w.redraw();
    let show = page == Page::Wifi && !busy && hw::link_up("wlan0") == Some(true);
    if let Err(e) = keyboard(w, show) {
        eprintln!("keyboard: {e}");
    }
}
fn change(action: Action, page: &mut Page, busy: &mut bool, s: Send) -> Result<String> {
    let refresh = matches!(action, Action::Wifi(_) | Action::Usb(_));
    match action {
        Action::Return => {
            anyhow::ensure!(
                *page == Page::Return && folio_core::session_limit().is_some(),
                "Return unavailable"
            );
            fs::write(folio_core::runtime()?.join("return-to-kindle"), b"return\n")?;
            return Ok("Returning to Kindle...".into());
        }
        Action::Go(to) => *page = to,
        Action::Light(p) => hw::set_light(p)?,
        Action::Profile(name) => {
            folio_refresh::named(&name)?;
            hw::save("refresh-default", name.as_str())?;
            *page = Page::Screen;
        }
        Action::Clean(n) => {
            fs::write(hw::INTERVAL, n.to_string())
                .map_err(|_| anyhow::anyhow!("Panel driver unavailable"))?;
            hw::save("clean-every", &n.to_string())?;
        }
        Action::Idle(n) => {
            hw::save("sleep-minutes", &n.to_string())?;
            folio_protocol::send(&folio_protocol::Command::Timeout)?;
        }
        Action::Wake(mode) => hw::save("wake", mode.setting())?,
        Action::Art(id) => hw::save("screensaver", id)?,
        Action::Sleep => folio_protocol::send(&folio_protocol::Command::Sleep)?,
        Action::Usb(mode) => hw::usb(mode)?,
        Action::Wifi(on) => wifi::power(on)?,
        Action::Join(id, password) => {
            *busy = true;
            thread::spawn(move || {
                let result = wifi::join(&id, &password).map(|_| {
                    if hw::pref("ntp") != "off" {
                        let _ = folio_protocol::send(&folio_protocol::Command::Status);
                        if clock::sync().is_err() {
                            return "Wi-Fi connected. Time sync failed.".into();
                        }
                    }
                    "Wi-Fi connected.".into()
                });
                s.send(Action::Finished(result.unwrap_or_else(|e| e.to_string())));
            });
            return Ok("Connecting to Wi-Fi…".into());
        }
        Action::Sync => {
            *busy = true;
            thread::spawn(move || {
                let result = clock::sync()
                    .map(|_| "Clock synchronized.".into())
                    .unwrap_or_else(|e| e.to_string());
                s.send(Action::Finished(result));
            });
            return Ok("Synchronizing…".into());
        }
        Action::Auto(enabled) => hw::save("ntp", if enabled { "on" } else { "off" })?,
        Action::Zone(zone) => {
            clock::set(&zone)?;
            *page = Page::Time;
        }
        Action::Finished(msg) => {
            *busy = false;
            folio_protocol::send(&folio_protocol::Command::Status)?;
            return Ok(msg);
        }
    }
    if refresh {
        folio_protocol::send(&folio_protocol::Command::Status)?;
    }
    Ok(String::new())
}
fn main() -> Result<()> {
    let mut page = match env::args().nth(1).as_deref() {
        Some("--apply") => {
            hw::apply();
            return Ok(());
        }
        Some("--saver") => {
            saver::show();
            return Ok(());
        }
        Some("--display") => Page::Screen,
        None => Page::Menu,
        _ => anyhow::bail!("folio-settings [--display|--saver|--apply]"),
    };
    let a = app::App::default();
    app::background(255, 255, 255);
    let (s, r) = app::channel::<Action>();
    let mut w = Window::new(0, 0, 758, 888, "Settings");
    w.set_border(false);
    w.set_xclass("org.folio.settings");
    w.set_color(Color::White);
    w.end();
    w.show();
    let mut busy = false;
    paint(&mut w, page, s, "", busy);
    while a.wait() {
        if let Some(action) = r.recv() {
            if busy && !matches!(action, Action::Finished(_)) {
                continue;
            }
            let message = change(action, &mut page, &mut busy, s).unwrap_or_else(|e| e.to_string());
            paint(&mut w, page, s, &message, busy);
        }
    }
    Ok(())
}
