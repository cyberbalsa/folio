use crate::hardware::{brightness, light, link, link_up, pref};
use fltk::{
    app, draw,
    enums::{Align, Color, Event, Font},
    prelude::*,
    window::Window,
};
use folio_wake::Wake;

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
fn paint(style: &str, title: &str, wake: Wake) {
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
        draw::set_font(Font::TimesBold, 46);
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
    let (wake, key) = Wake::from_setting(&pref("wake")).arm();
    let (tx, rx) = app::channel::<()>();
    if let Some(key) = key {
        std::thread::spawn(move || {
            if let Err(e) = key.wait() {
                eprintln!("Exiting sleep after key failure: {e}");
            }
            tx.send(());
        });
    }
    w.draw(move |_| paint(&style, &title, wake));
    w.handle(move |_, e| match e {
        Event::Push => true,
        Event::Released if wake.accepts_tap() => {
            app::quit();
            true
        }
        _ => false,
    });
    w.show();
    app::flush();
    let old = brightness().ok().map(|b| b.0).filter(|b| *b > 0);
    if old.is_some() {
        let _ = light(0);
    }
    let restore =
        pref("usb") == "awake" && link_up("usb0") == Some(true) && link("usb0", false).is_ok();
    while a.wait() {
        if rx.recv().is_some() {
            break;
        }
    }
    if restore {
        let _ = link("usb0", true);
    }
    if let Some(value) = old
        && brightness().is_ok_and(|b| b.0 == 0)
    {
        let _ = light(value);
    }
}
