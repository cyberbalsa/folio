use fltk::{
    app,
    button::Button,
    enums::{Color, FrameType},
    prelude::*,
    window::Window,
};
use folio_protocol::{Command, send};
fn main() -> anyhow::Result<()> {
    let app = app::App::default();
    let mut w = Window::new(0, 0, 758, 88, "Folio Navigation");
    w.set_xclass("org.folio.navigation");
    w.set_border(false);
    w.set_color(Color::Black);
    for (i, (text, command)) in [
        ("Back", Command::Back),
        ("Home", Command::Home),
        ("Next", Command::Next),
        ("Keys", Command::ToggleKeys),
        ("Clean", Command::Clean),
        ("Close", Command::Close),
    ]
    .into_iter()
    .enumerate()
    {
        let mut b = Button::new(1 + i as i32 * 126, 2, 125, 85, text);
        b.set_frame(FrameType::FlatBox);
        b.set_color(Color::White);
        b.set_label_size(22);
        b.clear_visible_focus();
        b.set_callback(move |_| {
            if let Err(e) = send(&command) {
                eprintln!("{e}");
            }
        });
    }
    w.end();
    w.show();
    app.run()?;
    Ok(())
}
