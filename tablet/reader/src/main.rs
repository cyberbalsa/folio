//! Plain text and reflowed EPUB reader. Keep a single EPUB spine item in memory.
use anyhow::{Context, Result, ensure};
use fltk::{
    app,
    button::Button,
    draw,
    enums::{Align, Color, Event, Font, FrameType, Key},
    frame::Frame,
    prelude::*,
    window::Window,
};
use folio_core as paths;
use folio_protocol::{Command, send};
use std::{
    fs,
    io::{BufReader, Read},
    path::{Path, PathBuf},
};

const APP_HEIGHT: i32 = 888;
const BOOKS_PER_PAGE: usize = 6;
const SECTION_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadingAction {
    Previous,
    Next,
    Smaller,
    Larger,
}

#[derive(Clone)]
enum Action {
    Library,
    Browse(usize),
    Open(PathBuf),
    Read(ReadingAction),
    ToggleFullscreen,
    Resize,
}

#[derive(Clone, Copy)]
struct Layout {
    height: i32,
}

impl Layout {
    fn fullscreen(self) -> bool {
        self.height > APP_HEIGHT
    }

    fn body_height(self) -> i32 {
        (self.height - 264).max(1)
    }

    fn rows(self, size: i32) -> usize {
        (self.body_height() / (size + 12)).max(1) as usize
    }
}

type Publication = epub::doc::EpubDoc<BufReader<fs::File>>;
enum Source {
    Text(String),
    Epub(Box<Publication>),
}
struct Book {
    path: PathBuf,
    src: Source,
    chapter: usize,
    // Keep a line anchor so entering fullscreen doesn't move the reading position.
    anchor: usize,
    size: i32,
    lines: Vec<String>,
}
impl Book {
    fn open(path: PathBuf) -> Result<Self> {
        let prefs = fs::read_to_string(paths::progress(&path)).unwrap_or_default();
        let mut p = prefs
            .split_whitespace()
            .filter_map(|s| s.parse::<usize>().ok());
        let src = if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("epub"))
        {
            Source::Epub(Box::new(Publication::new(&path)?))
        } else {
            let f = fs::File::open(&path)?;
            ensure!(
                f.metadata()?.len() <= SECTION_LIMIT,
                "Plain text limit is 4 MiB"
            );
            let mut s = String::new();
            f.take(SECTION_LIMIT).read_to_string(&mut s)?;
            Source::Text(s)
        };
        let chapter = p.next().unwrap_or(0);
        let page = p.next().unwrap_or(0);
        let size = p.next().unwrap_or(28).clamp(20, 38) as i32;
        // Older state files stored just the chapter, normal page and font size.
        let normal = Layout { height: APP_HEIGHT };
        let anchor = p
            .next()
            .unwrap_or_else(|| page.saturating_mul(normal.rows(size)));
        let mut b = Self {
            path,
            src,
            chapter,
            anchor,
            size,
            lines: vec![],
        };
        b.chapter = b.chapter.min(b.chapters().saturating_sub(1));
        b.load()?;
        Ok(b)
    }
    fn chapters(&self) -> usize {
        match &self.src {
            Source::Text(_) => 1,
            Source::Epub(doc) => doc.get_num_chapters(),
        }
    }
    fn page(&self, layout: Layout) -> usize {
        self.anchor / layout.rows(self.size)
    }
    fn pages(&self, layout: Layout) -> usize {
        self.lines.len().div_ceil(layout.rows(self.size)).max(1)
    }
    fn load(&mut self) -> Result<()> {
        let html;
        let text = match &mut self.src {
            Source::Text(t) => t.as_str(),
            Source::Epub(d) => {
                ensure!(d.set_current_chapter(self.chapter), "Chapter missing");
                let (bytes, _) = d.get_current().context("Cannot open EPUB chapter")?;
                ensure!(bytes.len() <= SECTION_LIMIT as usize, "Chapter too large");
                html = html2text::from_read(&bytes[..], 120)?;
                &html
            }
        };
        draw::set_font(Font::Times, self.size);
        self.lines.clear();
        for para in text.lines() {
            let mut line = String::new();
            let mut width = 0.;
            for word in para.split_whitespace() {
                let w = draw::width(word);
                if width + w > 653. && !line.is_empty() {
                    self.lines.push(std::mem::take(&mut line));
                    width = 0.;
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                if w > 653. {
                    for ch in word.chars() {
                        let advance = draw::width(&ch.to_string());
                        if width + advance > 653. {
                            self.lines.push(std::mem::take(&mut line));
                            width = 0.;
                        }
                        line.push(ch);
                        width += advance;
                    }
                } else {
                    line.push_str(word);
                    width += w;
                }
                width += draw::width(" ");
            }
            self.lines.push(line)
        }
        self.anchor = self.anchor.min(self.lines.len().saturating_sub(1));
        Ok(())
    }
    fn step(&mut self, action: ReadingAction, layout: Layout) -> Result<()> {
        let page = self.page(layout);
        let rows = layout.rows(self.size);
        match action {
            ReadingAction::Next if page + 1 < self.pages(layout) => self.anchor = (page + 1) * rows,
            ReadingAction::Previous if page > 0 => self.anchor = (page - 1) * rows,
            ReadingAction::Next if self.chapter + 1 < self.chapters() => {
                self.chapter += 1;
                self.anchor = 0;
                self.load()?;
            }
            ReadingAction::Previous if self.chapter > 0 => {
                self.chapter -= 1;
                self.load()?;
                self.anchor = (self.pages(layout) - 1) * rows;
            }
            ReadingAction::Smaller | ReadingAction::Larger => {
                let delta = if action == ReadingAction::Larger {
                    2
                } else {
                    -2
                };
                let size = (self.size + delta).clamp(20, 38);
                if size == self.size {
                    return Ok(());
                }
                self.size = size;
                self.load()?;
            }
            ReadingAction::Next | ReadingAction::Previous => return Ok(()),
        }
        self.save()
    }
    fn save(&self) -> Result<()> {
        let page = self.page(Layout { height: APP_HEIGHT });
        paths::write_state(
            &paths::progress(&self.path),
            &format!("{} {page} {} {}", self.chapter, self.size, self.anchor),
        )
    }
}
fn button(x: i32, y: i32, w: i32, text: &str) -> Button {
    let mut b = Button::new(x, y, w, 76, None);
    b.set_label(text);
    b.set_label_size(24);
    b.set_frame(FrameType::BorderBox);
    b.set_color(Color::White);
    b.clear_visible_focus();
    b
}
fn gesture(down: i32, up: i32) -> ReadingAction {
    let forward = if (down - up).abs() > 80 {
        down > up
    } else {
        up >= 379
    };
    if forward {
        ReadingAction::Next
    } else {
        ReadingAction::Previous
    }
}

fn page(win: &mut Window, b: &Book, s: app::Sender<Action>, layout: Layout) {
    win.clear();
    win.begin();
    let mut h = Frame::new(46, 10, 340, 97, None);
    button(
        395,
        20,
        145,
        if layout.fullscreen() {
            "Exit full"
        } else {
            "Full"
        },
    )
    .emit(s, Action::ToggleFullscreen);
    h.set_label(&paths::title(&b.path));
    h.set_label_size(26);
    h.set_label_font(Font::HelveticaBold);
    h.set_align(Align::Inside | Align::Left | Align::Clip);
    button(554, 20, 156, "Library").emit(s, Action::Library);
    let mut body = Frame::new(45, 128, 670, layout.body_height(), None);
    let rows = layout.rows(b.size);
    let lines = b
        .lines
        .iter()
        .skip(b.page(layout) * rows)
        .take(rows)
        .cloned()
        .collect::<Vec<_>>();
    let size = b.size;
    body.draw(move |_| {
        draw::set_draw_color(Color::Black);
        draw::set_font(Font::Times, size);
        for (i, l) in lines.iter().enumerate() {
            draw::draw_text(l, 49, 128 + size + i as i32 * (size + 12));
        }
        draw::draw_line(48, 110, 710, 110);
    });
    let mut down = 0;
    body.handle(move |_, ev| match ev {
        Event::Push => {
            down = app::event_x();
            true
        }
        Event::Released => {
            s.send(Action::Read(gesture(down, app::event_x())));
            true
        }
        _ => false,
    });
    let mut status = Frame::new(40, layout.height - 127, 678, 35, None);
    status.set_label(&format!(
        "Section {} of {}     /     Page {} of {}",
        b.chapter + 1,
        b.chapters(),
        b.page(layout) + 1,
        b.pages(layout)
    ));
    status.set_label_size(20);
    for (x, w, txt, action) in [
        (46, 182, "Previous", ReadingAction::Previous),
        (249, 116, "A -", ReadingAction::Smaller),
        (390, 116, "A +", ReadingAction::Larger),
        (528, 182, "Next", ReadingAction::Next),
    ] {
        button(x, layout.height - 88, w, txt).emit(s, Action::Read(action))
    }
    win.end();
    win.redraw();
}
fn library(w: &mut Window, files: &[PathBuf], start: usize, s: app::Sender<Action>) {
    w.clear();
    w.begin();
    let mut heading = Frame::new(46, 25, 450, 80, "Library");
    heading.set_label_size(44);
    heading.set_label_font(Font::HelveticaBold);
    heading.set_align(Align::Inside | Align::Left);
    button(553, 26, 157, "Done").set_callback(|_| app::quit());
    for (i, path) in files.iter().skip(start).take(BOOKS_PER_PAGE).enumerate() {
        button(46, 158 + i as i32 * 102, 665, &paths::title(path))
            .emit(s, Action::Open(path.clone()));
    }
    if start > 0 {
        button(46, 795, 202, "Previous")
            .emit(s, Action::Browse(start.saturating_sub(BOOKS_PER_PAGE)))
    }
    if start + BOOKS_PER_PAGE < files.len() {
        button(509, 795, 202, "More").emit(s, Action::Browse(start + BOOKS_PER_PAGE))
    }
    w.end();
    w.redraw()
}
fn main() -> Result<()> {
    let a = app::App::default();
    app::background(255, 255, 255);
    let mut w = Window::new(0, 0, 758, APP_HEIGHT, "Reader");
    w.set_xclass("org.folio.reader");
    w.set_border(false);
    w.set_color(Color::White);
    w.end();
    let (s, r) = app::channel::<Action>();
    let mut previous_height = w.height();
    w.resize_callback(move |_, _, _, _, height| {
        if previous_height != height {
            previous_height = height;
            s.send(Action::Resize);
        }
    });
    w.show();
    if let Err(e) = folio_eink_client::hint(&w, folio_eink_client::Intent::Reading, None, false) {
        eprintln!("Optional e-paper hints unavailable: {e}");
    }
    let files = paths::books();
    let mut start = 0usize;
    let mut current: Option<Book> = None;
    if let Some(path) = std::env::args_os().nth(1) {
        s.send(Action::Open(Path::new(&path).canonicalize()?));
    } else {
        s.send(Action::Library);
    }
    w.handle(move |_, ev| {
        if ev == Event::KeyDown && [Key::Right, Key::Left].contains(&app::event_key()) {
            s.send(Action::Read(if app::event_key() == Key::Right {
                ReadingAction::Next
            } else {
                ReadingAction::Previous
            }));
            true
        } else {
            false
        }
    });
    while a.wait() {
        while let Some(action) = r.recv() {
            let layout = Layout { height: w.height() };
            match action {
                Action::Library => {
                    if layout.fullscreen() {
                        send(&Command::Fullscreen(false))?;
                    }
                    current = None;
                }
                Action::ToggleFullscreen => {
                    if let Err(e) = send(&Command::Fullscreen(!layout.fullscreen())) {
                        fltk::dialog::alert_default(&e.to_string());
                    }
                    continue;
                }
                Action::Resize => {}
                Action::Browse(offset) => start = offset,
                Action::Open(path) => match Book::open(path) {
                    Ok(b) => {
                        paths::write_state(
                            &paths::state().join("recent"),
                            &b.path.to_string_lossy(),
                        )?;
                        current = Some(b)
                    }
                    Err(e) => fltk::dialog::alert_default(&e.to_string()),
                },
                Action::Read(command) => {
                    if let Some(b) = &mut current
                        && let Err(e) = b.step(command, layout)
                    {
                        fltk::dialog::alert_default(&e.to_string());
                        if layout.fullscreen() {
                            send(&Command::Fullscreen(false))?;
                        }
                        current = None;
                    }
                }
            }
            if let Some(b) = &current {
                page(&mut w, b, s, layout)
            } else {
                library(&mut w, &files, start, s)
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_gives_more_room_to_text() {
        let normal = Layout { height: APP_HEIGHT };
        let full = Layout { height: 1024 };
        assert!(!normal.fullscreen());
        assert!(full.fullscreen());
        assert_eq!(normal.rows(28), 15);
        assert_eq!(full.rows(28), 19);
    }

    #[test]
    fn a_swipe_uses_direction_and_a_tap_uses_position() {
        assert_eq!(gesture(515, 190), ReadingAction::Next);
        assert_eq!(gesture(190, 515), ReadingAction::Previous);
        assert_eq!(gesture(196, 190), ReadingAction::Previous);
        assert_eq!(gesture(510, 515), ReadingAction::Next);
    }
}
