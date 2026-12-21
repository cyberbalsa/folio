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
use freedesktop_desktop_entry as desktop;
use std::{collections::HashSet, fs, path::PathBuf, process::Command, thread};
#[derive(Clone, Copy)]
enum Msg {
    Refresh,
    Next,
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
    if a.appid == "org.folio.terminal" {
        launch(paths::terminal());
    } else if a.appid == "org.folio.settings" {
        launch(paths::Component::Settings.command());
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
        launch(cmd)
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
fn label(x: i32, y: i32, w: i32, h: i32, title: &str, size: i32, font: Font) {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(title);
    f.set_label_font(font);
    f.set_label_size(size);
    f.set_align(Align::Inside | Align::Left | Align::Clip)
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
            draw::draw_line(x + i, y + offset + wave as i32, x + i, y + 211)
        }
    }
    draw::set_draw_color(Color::Black);
    draw::draw_rect(x, y, 178, 219);
    for ypos in [188, 194, 200] {
        draw::draw_line(x + 27, y + ypos, x + 73, y + ypos);
    }
    draw::draw_line(x + 15, y, x + 15, y + 218)
}
fn shelf(win: &mut Window, page: usize, s: app::Sender<Msg>) {
    win.clear();
    win.begin();
    label(40, 22, 500, 80, "Folio", 56, Font::TimesBold);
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
        draw::draw_rectf(40, 111, 678, 3)
    });
    let book = paths::last_book();
    let title = book
        .as_deref()
        .map(paths::title)
        .unwrap_or_else(|| "Library".to_owned());
    let mut read = button(40, 142, 678, 237, "");
    read.draw(move |_| {
        cover(40, 150);
        draw::set_font(Font::HelveticaBold, 18);
        draw::draw_text("CONTINUE READING", 254, 190);
        draw::set_font(Font::Times, 39);
        draw::draw_text2(
            &title,
            254,
            204,
            460,
            103,
            Align::Left | Align::Inside | Align::Wrap | Align::Clip,
        );
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(254, 312, 192, 55);
        draw::set_draw_color(Color::White);
        draw::set_font(Font::HelveticaBold, 21);
        draw::draw_text("Open book", 291, 347);
    });
    read.set_callback(move |_| {
        let mut cmd = Command::new("folio-reader");
        if let Some(p) = &book {
            cmd.arg(p);
        }
        launch(cmd)
    });
    let apps = catalog();
    let pages = apps.len().div_ceil(8).max(1);
    let page = page % pages;
    label(40, 402, 360, 58, "Applications", 32, Font::HelveticaBold);
    if pages > 1 {
        let mut more = button(
            486,
            402,
            238,
            58,
            &format!("More   {} / {}", page + 1, pages),
        );
        more.emit(s, Msg::Next);
    }
    for (i, a) in apps.into_iter().skip(page * 8).take(8).enumerate() {
        let (x, y) = (21 + (i % 4) as i32 * 179, 481 + (i / 4) as i32 * 194);
        let name = a.name(&["en"]).unwrap_or_default().to_string();
        let mut b = button(x, y, 173, 162, &name);
        b.set_align(Align::Bottom | Align::Inside | Align::Clip);
        b.set_label_size(21);
        let mut icon = Frame::new(x + 29, y, 115, 115, None);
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
            image.scale(113, 113, true, true);
            icon.set_image(Some(image))
        } else if let Some(p) = a.icon().filter(|p| p.ends_with(".svg"))
            && let Ok(mut image) = SvgImage::load(p)
        {
            image.scale(113, 113, true, true);
            icon.set_image(Some(image))
        } else {
            icon.set_frame(FrameType::BorderBox);
            icon.set_color(Color::White);
            icon.set_label_size(52);
            icon.set_label(&name.chars().take(1).collect::<String>());
        }
        b.set_callback(move |_| activate(&a));
    }
    win.end();
}
fn watch(s: app::Sender<Msg>) -> Result<()> {
    use inotify::{Inotify, WatchMask};
    let mut notify = Inotify::init()?;
    for base in paths::data_dirs() {
        for sub in ["applications", "folio/books"] {
            let p = base.join(sub);
            if p.is_dir() {
                notify.watches().add(
                    p,
                    WatchMask::CLOSE_WRITE | WatchMask::DELETE | WatchMask::MOVE,
                )?;
            }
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
    let mut home = Window::new(0, 0, 758, 888, "Folio Home");
    home.set_xclass("org.folio.home");
    home.set_border(false);
    home.set_color(Color::White);
    home.end();
    home.set_callback(|_| {});
    home.handle(move |_, event| {
        if event == Event::Focus {
            s.send(Msg::Refresh)
        }
        false
    });
    let mut page = 0;
    shelf(&mut home, page, s);
    home.show();
    fs::write(paths::runtime()?.join("ready"), "home")?;
    thread::spawn(move || {
        if let Err(e) = watch(s) {
            eprintln!("launcher: {e}")
        }
    });
    while application.wait() {
        if let Some(msg) = r.recv() {
            match msg {
                Msg::Next => page += 1,
                Msg::Refresh => {}
            }
            shelf(&mut home, page, s);
            home.redraw();
        }
    }
    Ok(())
}
