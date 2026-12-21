//! A software keyboard with one-shot modifiers and Linux evdev keycodes.
use fltk::{
    app,
    button::Button,
    enums::{Color, FrameType},
    prelude::*,
    window::Window,
};
use folio_protocol::{Command, KeyCode, send};
#[derive(Clone, Copy)]
enum Key {
    Shift,
    Ctrl,
    Alt,
    Code(KeyCode),
}
#[derive(Default)]
struct Mods {
    shift: bool,
    ctrl: bool,
    alt: bool,
}
fn layout(w: &mut Window, m: &Mods, s: app::Sender<Key>) {
    w.clear();
    w.begin();
    let rows = [
        (
            "Esc 1 2 3 4 5 6 7 8 9 0 - = Bksp",
            "Esc ! @ # $ % ^ && * ( ) _ + Bksp",
            &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14][..],
        ),
        (
            "Tab q w e r t y u i o p [ ] \\",
            "Tab Q W E R T Y U I O P { } |",
            &[15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 43],
        ),
        (
            "Ctrl a s d f g h j k l ; ' Enter",
            "Ctrl A S D F G H J K L : \" Enter",
            &[29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 28],
        ),
        (
            "Shift z x c v b n m , . / Up",
            "Shift Z X C V B N M < > ? Up",
            &[42, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 103],
        ),
        (
            "Alt \u{0060} Space Left Down Right",
            "Alt ~ Space Left Down Right",
            &[56, 41, 57, 105, 108, 106],
        ),
    ];
    for (row, (lower, upper, codes)) in rows.iter().enumerate() {
        let names = if m.shift { upper } else { lower };
        let units = |code: &u16| if *code == 57 { 5 } else { 1 };
        let total: i32 = codes.iter().map(units).sum();
        let mut col = 0;
        for (code, name) in codes.iter().zip(names.split_whitespace()) {
            let x = col * 758 / total;
            col += units(code);
            let mut b = Button::new(
                x + 1,
                row as i32 * 68 + 1,
                col * 758 / total - x - 2,
                66,
                None,
            );
            b.set_label_size(if name.len() > 3 { 17 } else { 22 });
            b.set_label(name);
            b.set_frame(FrameType::BorderBox);
            b.clear_visible_focus();
            let (k, active) = match *code {
                42 => (Key::Shift, m.shift),
                29 => (Key::Ctrl, m.ctrl),
                56 => (Key::Alt, m.alt),
                n => (
                    Key::Code(KeyCode::try_from(n).expect("static keyboard layout")),
                    false,
                ),
            };
            b.set_color(if active { Color::Black } else { Color::White });
            if active {
                b.set_label_color(Color::White);
            }
            b.emit(s, k);
        }
    }
    w.end();
    w.redraw();
}
fn main() -> anyhow::Result<()> {
    let app = app::App::default();
    let (s, r) = app::channel::<Key>();
    let mut w = Window::new(0, 0, 758, 340, "Folio Keyboard");
    w.set_border(false);
    w.set_xclass("org.folio.keyboard");
    w.set_color(Color::White);
    w.end();
    let mut m = Mods::default();
    layout(&mut w, &m, s);
    w.show();
    while app.wait() {
        if let Some(k) = r.recv() {
            match k {
                Key::Shift => m.shift = !m.shift,
                Key::Ctrl => m.ctrl = !m.ctrl,
                Key::Alt => m.alt = !m.alt,
                Key::Code(code) => {
                    send(&Command::Key {
                        code,
                        shift: m.shift,
                        ctrl: m.ctrl,
                        alt: m.alt,
                    })?;
                    if !m.shift && !m.ctrl && !m.alt {
                        continue;
                    }
                    m = Mods::default();
                }
            }
            layout(&mut w, &m, s);
        }
    }
    Ok(())
}
