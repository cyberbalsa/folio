//! Tablet controls. Hardware work stays out of the event loop during association, scanning, and NTP.
mod clock;
mod hardware;
mod saver;
mod wifi;

use anyhow::Result;
use fltk::{
    app,
    button::Button,
    enums::{Align, Color, Event, Font, FrameType},
    frame::Frame,
    input::{Input, SecretInput},
    prelude::*,
    window::Window,
};
use folio_core::{BatteryInfo, TextFont};
use folio_wake::Wake;
use hardware as hw;
use std::{env, fs, thread};

const MENU_START_Y: i32 = 109;
const MENU_ROW_H: i32 = 92;

#[derive(Clone, Copy, PartialEq, Eq)]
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
    System,
}

#[derive(Clone)]
enum Action {
    Go(Page),
    Return,
    Light(u32),
    Clean(u32),
    TextFont(TextFont),
    Profile(folio_refresh::Name),
    Idle(u32),
    Wake(Wake),
    DeepSleep(bool),
    Art(&'static str),
    Sleep,
    Usb(&'static str),
    Wifi(bool),
    ScanWifi,
    ScanFinished(Result<Vec<wifi::Network>, String>),
    PickNetwork(String, bool),
    ToggleSaveWifi,
    Join(String, String, bool),
    JoinSaved,
    ForgetSaved,
    ToggleKeys,
    Sync,
    Auto(bool),
    Zone(String),
    ToggleTransfer(bool),
    Finished(String),
}

struct UiState {
    page: Page,
    busy: bool,
    show_keyboard: bool,
    scanned: Vec<wifi::Network>,
    ssid_draft: String,
    save_wifi: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            page: Page::Menu,
            busy: false,
            show_keyboard: false,
            scanned: Vec::new(),
            ssid_draft: String::new(),
            save_wifi: false,
        }
    }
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

fn menu_row(y: i32, h: i32, name: &str, desc: &str, page: Page, s: Send) {
    let mut b = button(38, y, 682, h, "", false);
    b.draw(move |b| {
        use fltk::draw::*;
        set_draw_color(Color::White);
        draw_rectf(b.x(), b.y(), b.w(), b.h());
        set_draw_color(Color::Black);
        draw_line(38, y + h - 1, 720, y + h - 1);
        let mid = y + h / 2;
        draw_line(686, mid - 12, 698, mid);
        draw_line(698, mid, 686, mid + 12);
    });
    b.emit(s, Action::Go(page));
    label(48, y + 8, 620, 40, name, 28, true);
    label(48, y + 47, 615, 38, desc, 20, false);
}

fn row(y: i32, name: &str, desc: &str, page: Page, s: Send) {
    menu_row(y, 107, name, desc, page, s);
}

fn choices(y: i32, items: &[(&str, bool, Action)], s: Send) {
    let step = 682 / items.len() as i32;
    for (i, (name, on, a)) in items.iter().enumerate() {
        button(42 + step * i as i32, y, step - 10, 72, name, *on).emit(s, a.clone());
    }
}

fn compact_choices(y: i32, h: i32, size: i32, items: &[(&str, bool, Action)], s: Send) {
    let step = 682 / items.len() as i32;
    for (i, (name, on, a)) in items.iter().enumerate() {
        let mut b = button(42 + step * i as i32, y, step - 10, h, name, *on);
        b.set_label_size(size);
        b.emit(s, a.clone());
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
        Page::System => "System & transfer",
    }
}

fn art() -> &'static str {
    match hw::pref("screensaver").as_str() {
        "blank" => "White screen",
        "book" => "Book title",
        _ => "Moonlit hills",
    }
}

fn radio() -> String {
    match hw::link_up("wlan0") {
        None => "Hardware unavailable".into(),
        Some(false) => "Off".into(),
        Some(true) if wifi::connected() => {
            let ssid = wifi::current_ssid().unwrap_or_else(|| "Wi-Fi".into());
            match wifi::ipv4_address() {
                Some(ip) => format!("Connected: {ssid} ({ip})"),
                None => format!("Connected: {ssid}"),
            }
        }
        Some(true) => "On, disconnected".into(),
    }
}

fn usb() -> &'static str {
    if hw::link_up("usb0").is_none() {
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

fn system_summary() -> String {
    let bat = BatteryInfo::read().map_or_else(|| "USB".into(), BatteryInfo::label);
    let transfer = if hw::transfer_running() {
        "Upload on"
    } else {
        "Upload off"
    };
    format!("{bat}  /  {transfer}")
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
        (Page::Wifi, radio()),
        (Page::Usb, usb().into()),
        (Page::Time, clock::current()),
        (Page::System, system_summary()),
    ];
    for (i, (page, desc)) in entries.iter().enumerate() {
        menu_row(
            MENU_START_Y + i as i32 * MENU_ROW_H,
            MENU_ROW_H,
            title(*page),
            desc,
            *page,
            s,
        );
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
    label(42, 104, 674, 44, &level(), 28, true);
    if let Ok(p) = hw::percent() {
        let mut rail = Frame::new(42, 152, 674, 16, None);
        rail.draw(move |_| {
            fltk::draw::set_draw_color(Color::Black);
            fltk::draw::draw_rect(42, 152, 674, 16);
            fltk::draw::draw_rectf(42, 152, (674 * p / 100) as i32, 16);
        });
        compact_choices(
            176,
            62,
            22,
            &[
                ("Off", p == 0, Action::Light(0)),
                ("Night 5%", p == 5, Action::Light(5)),
                ("Dim 15%", p == 15, Action::Light(15)),
                ("Read 35%", p == 35, Action::Light(35)),
            ],
            s,
        );
        compact_choices(
            246,
            62,
            22,
            &[
                ("Bright 65%", p == 65, Action::Light(65)),
                ("Max 100%", p == 100, Action::Light(100)),
                ("− 5%", false, Action::Light(p.saturating_sub(5))),
                ("+ 5%", false, Action::Light((p + 5).min(100))),
            ],
            s,
        );
    }
    label(42, 326, 674, 42, "Full panel cleaning", 28, true);
    label(
        42,
        368,
        670,
        52,
        "Only whole-screen updates count here. Small changes clear locally after four times this interval.",
        20,
        false,
    );
    let n = interval();
    compact_choices(
        426,
        62,
        22,
        &[
            ("Manual", n == 0, Action::Clean(0)),
            ("Every 6", n == 6, Action::Clean(6)),
            ("Every 12", n == 12, Action::Clean(12)),
            ("Every 24", n == 24, Action::Clean(24)),
        ],
        s,
    );
    let current_font = folio_core::read_text_font(TextFont::Web);
    label(42, 508, 674, 42, "Reading & Web Font", 28, true);
    compact_choices(
        554,
        64,
        20,
        &[
            (
                "Web",
                current_font == TextFont::Web,
                Action::TextFont(TextFont::Web),
            ),
            (
                "Hyper",
                current_font == TextFont::Hyper,
                Action::TextFont(TextFont::Hyper),
            ),
            (
                "Dyslexic",
                current_font == TextFont::Dyslexic,
                Action::TextFont(TextFont::Dyslexic),
            ),
            (
                "Serif",
                current_font == TextFont::Serif,
                Action::TextFont(TextFont::Serif),
            ),
            (
                "Mono",
                current_font == TextFont::Mono,
                Action::TextFont(TextFont::Mono),
            ),
        ],
        s,
    );
    menu_row(
        642,
        MENU_ROW_H,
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
    label(42, 108, 663, 44, "Sleep after inactivity", 28, true);
    let m = folio_core::sleep_minutes();
    choices(
        156,
        &[
            ("1 min", m == 1, Action::Idle(1)),
            ("5 min", m == 5, Action::Idle(5)),
            ("15 min", m == 15, Action::Idle(15)),
            ("30 min", m == 30, Action::Idle(30)),
            ("Never", m == 0, Action::Idle(0)),
        ],
        s,
    );
    label(42, 244, 663, 44, "Wake with", 28, true);
    let wake = Wake::from_setting(&hw::pref("wake"));
    choices(
        292,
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
    label(42, 380, 663, 44, "Deep sleep (auto-suspend)", 28, true);
    let deep = saver::deep_sleep_enabled_default();
    choices(
        428,
        &[
            ("On", deep, Action::DeepSleep(true)),
            ("Off", !deep, Action::DeepSleep(false)),
        ],
        s,
    );
    let info = if wake != Wake::Tap && wake.arm().1.is_none() {
        "Power button unavailable. Tap will wake the screen."
    } else if deep {
        "Suspends to RAM 15 s after sleep when unplugged. Wake with power button, cover, or USB."
    } else {
        "Sleep turns off the light and shows a still image. Apps keep running."
    };
    label(42, 508, 666, 64, info, 20, false);
    menu_row(580, MENU_ROW_H, "Screensaver", art(), Page::Art, s);
    button(42, 696, 674, 78, "Sleep now", true).emit(s, Action::Sleep);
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

fn wireless(s: Send, state: &UiState) {
    label(42, 102, 370, 52, &radio(), 22, true);
    let Some(on) = hw::link_up("wlan0") else {
        return;
    };
    if !on {
        button(42, 180, 670, 78, "Turn on Wi-Fi", false).emit(s, Action::Wifi(true));
        if let Some((saved_ssid, _)) = wifi::load_saved() {
            label(
                42,
                282,
                420,
                56,
                &format!("Saved network: {saved_ssid}"),
                22,
                true,
            );
            button(472, 282, 240, 56, "Forget saved", false).emit(s, Action::ForgetSaved);
        }
        label(
            42,
            364,
            660,
            130,
            "Turn on the radio to scan for networks or join a WPA2 Personal / open network. Wi-Fi starts off on every boot.",
            23,
            false,
        );
        return;
    }
    if state.busy {
        return;
    }

    let mut scan_btn = button(422, 102, 134, 52, "Scan", false);
    scan_btn.set_label_size(21);
    scan_btn.emit(s, Action::ScanWifi);
    let mut off_btn = button(566, 102, 146, 52, "Turn off", false);
    off_btn.set_label_size(21);
    off_btn.emit(s, Action::Wifi(false));

    label(42, 166, 150, 56, "Network", 22, true);
    let mut id = Input::new(196, 166, 516, 56, None);
    id.set_frame(FrameType::BorderBox);
    id.set_text_size(23);
    if !state.ssid_draft.is_empty() {
        id.set_value(&state.ssid_draft);
    }
    id.handle(|_, ev| {
        if ev == Event::Push {
            let _ = folio_protocol::send(&folio_protocol::Command::Input(true));
        }
        false
    });

    label(42, 232, 150, 56, "Password", 22, true);
    let mut key = SecretInput::new(196, 232, 516, 56, None);
    key.set_frame(FrameType::BorderBox);
    key.set_text_size(23);
    key.handle(|_, ev| {
        if ev == Event::Push {
            let _ = folio_protocol::send(&folio_protocol::Command::Input(true));
        }
        false
    });

    let mut save_btn = button(
        42,
        298,
        214,
        56,
        if state.save_wifi {
            "Save: On"
        } else {
            "Save network"
        },
        state.save_wifi,
    );
    save_btn.set_label_size(20);
    save_btn.emit(s, Action::ToggleSaveWifi);

    let save_flag = state.save_wifi;
    let mut join_btn = button(266, 298, 250, 56, "Join network", true);
    join_btn.set_label_size(21);
    join_btn.set_callback(move |_| {
        s.send(Action::Join(id.value(), key.value(), save_flag));
        key.set_value("");
    });

    let mut keys_btn = button(526, 298, 186, 56, "Keyboard", false);
    keys_btn.set_label_size(20);
    keys_btn.emit(s, Action::ToggleKeys);

    let mut list_y = 368;
    if let Some((saved_ssid, _)) = wifi::load_saved() {
        label(
            42,
            list_y,
            326,
            54,
            &format!("Saved: {saved_ssid}"),
            20,
            true,
        );
        let mut conn = button(374, list_y, 198, 54, "Connect saved", false);
        conn.set_label_size(19);
        conn.emit(s, Action::JoinSaved);
        let mut forget = button(580, list_y, 132, 54, "Forget", false);
        forget.set_label_size(19);
        forget.emit(s, Action::ForgetSaved);
        list_y += 64;
    }

    if state.scanned.is_empty() {
        label(
            42,
            list_y + 10,
            670,
            64,
            "Tap Scan to list nearby networks, or enter a network name above. Leave password blank for open Wi-Fi.",
            20,
            false,
        );
    } else {
        for (i, net) in state.scanned.iter().take(5).enumerate() {
            let y = list_y + i as i32 * 68;
            if y + 60 > 792 {
                break;
            }
            let text = format!(
                "{}    {}  {}",
                net.ssid,
                net.strength(),
                net.security_label()
            );
            let mut b = button(42, y, 670, 60, &text, false);
            b.set_label_size(20);
            b.set_align(Align::Inside | Align::Left | Align::Clip);
            b.emit(s, Action::PickNetwork(net.ssid.clone(), net.secured));
        }
    }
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

fn system_page(s: Send, busy: bool) {
    label(42, 116, 670, 44, "Battery", 28, true);
    let bat_text = match BatteryInfo::read() {
        Some(b) => {
            let state = if b.full {
                "Full"
            } else if b.charging {
                "Charging"
            } else {
                "Discharging"
            };
            let mv = b
                .voltage_uv
                .map(|v| format!("  /  {} mV", v / 1000))
                .unwrap_or_default();
            let ma = b
                .current_ua
                .map(|c| format!("  /  {} mA", c / 1000))
                .unwrap_or_default();
            format!("{}%  ({state}){mv}{ma}", b.capacity)
        }
        None => "Battery gauge unavailable (USB power)".into(),
    };
    label(42, 162, 670, 44, &bat_text, 22, false);

    label(42, 224, 670, 44, "Storage", 28, true);
    let storage_text = match hw::root_storage() {
        Some(st) => format!(
            "{} MiB free of {} MiB ({}% used)",
            st.free_mib,
            st.total_mib,
            st.used_percent()
        ),
        None => "Storage statistics unavailable".into(),
    };
    label(42, 270, 670, 44, &storage_text, 22, false);

    label(42, 332, 670, 44, "Kernel", 28, true);
    label(42, 378, 670, 44, &hw::kernel_release(), 22, false);

    label(42, 450, 670, 44, "Wi-Fi book upload", 28, true);
    let running = hw::transfer_running();
    let url_text = if running {
        match wifi::ipv4_address() {
            Some(ip) => format!("Running at  http://{ip}:8080"),
            None => "Running on port 8080 (connect Wi-Fi for IP address)".into(),
        }
    } else if hw::transfer_available() {
        "Stopped. Start to send EPUB, TXT, or CBZ files from a browser.".into()
    } else {
        "Upload service (/usr/sbin/folio-transfer) not installed.".into()
    };
    label(42, 498, 670, 66, &url_text, 22, running);

    if !busy {
        let btn_label = if running {
            "Stop Wi-Fi book upload"
        } else {
            "Start Wi-Fi book upload"
        };
        button(42, 586, 670, 80, btn_label, !running).emit(s, Action::ToggleTransfer(!running));
    }
    label(
        42,
        686,
        670,
        96,
        "Open the address above on any phone or computer connected to the same network to upload books directly to Folio.",
        21,
        false,
    );
}

fn keyboard(show: bool) -> Result<()> {
    folio_protocol::send(&folio_protocol::Command::Input(show))
}

fn paint(w: &mut Window, state: &UiState, s: Send, message: &str) {
    w.clear();
    w.begin();
    label(42, 19, 490, 81, title(state.page), 43, true);
    if state.page == Page::Menu {
        button(558, 20, 154, 75, "Done", false).set_callback(|_| app::quit());
    } else {
        let parent = match state.page {
            Page::Profiles(_) => Page::Screen,
            Page::Regions => Page::Time,
            Page::Cities(_, _) => Page::Regions,
            _ => Page::Menu,
        };
        button(558, 20, 154, 75, "Back", false).emit(s, Action::Go(parent));
    }
    match state.page {
        Page::Menu => menu(s),
        Page::Return => return_page(s),
        Page::Screen => screen(s),
        Page::Profiles(p) => profiles(s, p),
        Page::Sleep => sleeping(s),
        Page::Art => artwork(s),
        Page::Wifi => wireless(s, state),
        Page::Usb => usb_page(s),
        Page::Time => time_page(s, state.busy),
        Page::Regions | Page::Cities(_, _) => zones(s, state.page),
        Page::System => system_page(s, state.busy),
    }
    if !message.is_empty() {
        label(
            42,
            if state.page == Page::Wifi && state.busy {
                226
            } else {
                797
            },
            669,
            80,
            message,
            22,
            true,
        );
    }
    w.end();
    w.redraw();
    let show = state.page == Page::Wifi
        && !state.busy
        && state.show_keyboard
        && hw::link_up("wlan0") == Some(true);
    if let Err(e) = keyboard(show) {
        eprintln!("keyboard: {e}");
    }
}

fn spawn_join(ssid: String, password: String, save_creds: bool, s: Send) {
    thread::spawn(move || {
        let result = wifi::join(&ssid, &password).map(|_| {
            if save_creds {
                let _ = wifi::save_network(&ssid, &password);
            }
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
}

fn change(action: Action, state: &mut UiState, s: Send) -> Result<String> {
    let refresh = matches!(action, Action::Wifi(_) | Action::Usb(_) | Action::Light(_));
    match action {
        Action::Return => {
            anyhow::ensure!(
                state.page == Page::Return && folio_core::session_limit().is_some(),
                "Return unavailable"
            );
            fs::write(folio_core::runtime()?.join("return-to-kindle"), b"return\n")?;
            return Ok("Returning to Kindle...".into());
        }
        Action::Go(to) => {
            state.page = to;
            if to != Page::Wifi {
                state.show_keyboard = false;
            }
        }
        Action::Light(p) => hw::set_light(p)?,
        Action::Profile(name) => {
            folio_refresh::named(&name)?;
            hw::save("refresh-default", name.as_str())?;
            state.page = Page::Screen;
        }
        Action::Clean(n) => {
            fs::write(hw::INTERVAL, n.to_string())
                .map_err(|_| anyhow::anyhow!("Panel driver unavailable"))?;
            hw::save("clean-every", &n.to_string())?;
        }
        Action::TextFont(font) => {
            folio_core::save_text_font(font)?;
            return Ok(format!("Reading & Web font: {}", font.label()));
        }
        Action::Idle(n) => {
            hw::save("sleep-minutes", &n.to_string())?;
            folio_protocol::send(&folio_protocol::Command::Timeout)?;
        }
        Action::Wake(mode) => hw::save("wake", mode.setting())?,
        Action::DeepSleep(enabled) => hw::save("deep-sleep", if enabled { "on" } else { "off" })?,
        Action::Art(id) => hw::save("screensaver", id)?,
        Action::Sleep => folio_protocol::send(&folio_protocol::Command::Sleep)?,
        Action::Usb(mode) => hw::usb(mode)?,
        Action::Wifi(on) => {
            wifi::power(on)?;
            if !on {
                state.scanned.clear();
                state.show_keyboard = false;
            }
        }
        Action::ScanWifi => {
            state.busy = true;
            state.show_keyboard = false;
            thread::spawn(move || {
                let res = wifi::scan().map_err(|e| e.to_string());
                s.send(Action::ScanFinished(res));
            });
            return Ok("Scanning for Wi-Fi networks…".into());
        }
        Action::ScanFinished(res) => {
            state.busy = false;
            match res {
                Ok(list) => {
                    let count = list.len();
                    state.scanned = list;
                    return Ok(if count == 0 {
                        "No Wi-Fi networks found.".into()
                    } else {
                        format!("Found {count} networks. Tap one to select.")
                    });
                }
                Err(e) => return Ok(format!("Scan failed: {e}")),
            }
        }
        Action::PickNetwork(ssid, secured) => {
            state.ssid_draft = ssid.clone();
            if secured {
                state.show_keyboard = true;
                return Ok(format!("Enter password for {ssid}."));
            }
            state.busy = true;
            state.show_keyboard = false;
            spawn_join(ssid, String::new(), state.save_wifi, s);
            return Ok("Connecting to open Wi-Fi…".into());
        }
        Action::ToggleSaveWifi => {
            state.save_wifi = !state.save_wifi;
        }
        Action::Join(id, password, save_creds) => {
            state.ssid_draft = id.clone();
            state.busy = true;
            state.show_keyboard = false;
            spawn_join(id, password, save_creds, s);
            return Ok("Connecting to Wi-Fi…".into());
        }
        Action::JoinSaved => {
            let Some((ssid, password)) = wifi::load_saved() else {
                return Ok("No saved Wi-Fi network.".into());
            };
            state.ssid_draft = ssid.clone();
            state.busy = true;
            state.show_keyboard = false;
            spawn_join(ssid, password, false, s);
            return Ok("Connecting to saved Wi-Fi…".into());
        }
        Action::ForgetSaved => {
            wifi::forget_saved()?;
            return Ok("Saved Wi-Fi credentials forgotten.".into());
        }
        Action::ToggleKeys => {
            state.show_keyboard = !state.show_keyboard;
        }
        Action::Sync => {
            state.busy = true;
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
            state.page = Page::Time;
        }
        Action::ToggleTransfer(on) => {
            state.busy = true;
            thread::spawn(move || {
                let result = hw::set_transfer(on).unwrap_or_else(|e| e.to_string());
                s.send(Action::Finished(result));
            });
            return Ok(if on {
                "Starting Wi-Fi book upload…".into()
            } else {
                "Stopping Wi-Fi book upload…".into()
            });
        }
        Action::Finished(msg) => {
            state.busy = false;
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
    let initial_page = match env::args().nth(1).as_deref() {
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
    let mut state = UiState {
        page: initial_page,
        ..UiState::default()
    };
    paint(&mut w, &state, s, "");
    while a.wait() {
        if let Some(action) = r.recv() {
            if state.busy && !matches!(action, Action::Finished(_) | Action::ScanFinished(_)) {
                continue;
            }
            let message = change(action, &mut state, s).unwrap_or_else(|e| e.to_string());
            paint(&mut w, &state, s, &message);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(rect: (i32, i32, i32, i32), screen_x: i32, screen_y: i32) -> bool {
        let win_y = screen_y - 48;
        screen_x >= rect.0
            && screen_x < rect.0 + rect.2
            && win_y >= rect.1
            && win_y < rect.1 + rect.3
    }

    #[test]
    fn preserves_test_image_sh_tap_targets() {
        // Return to Kindle button on Page::Menu: [540, 858]
        assert!(hits((376, 781, 340, 78), 540, 858));
        // Cancel ("Keep using Folio") on Page::Return: [385, 790]
        assert!(hits((42, 704, 674, 80), 385, 790));
        // Confirm ("Restart into Kindle") on Page::Return: [382, 690]
        assert!(hits((42, 606, 674, 80), 382, 690));
        // Back button at top-right of subpage: [630, 99]
        assert!(hits((558, 20, 154, 75), 630, 99));
        // Sleep row (index 1) on Page::Menu: [350, 320]
        assert!(hits(
            (38, MENU_START_Y + MENU_ROW_H, 682, MENU_ROW_H),
            350,
            320
        ));
    }
}
