//! Distraction-free e-ink notes app storing Markdown and plain-text notes.
use anyhow::{Context, Result};
use fltk::{
    app,
    button::Button,
    enums::{Align, Color, Event, Font, FrameType},
    frame::Frame,
    prelude::*,
    text::{TextBuffer, TextEditor, WrapMode},
    window::Window,
};
use folio_eink_client::Intent;
use folio_protocol::{Command, send};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::SystemTime,
};

const APP_W: i32 = 758;
const APP_H: i32 = 888;
const NOTES_PER_PAGE: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
struct NoteItem {
    path: PathBuf,
    title: String,
    preview: String,
    modified: SystemTime,
}

#[derive(Clone)]
enum Action {
    Browse(usize),
    NewNote,
    Open(PathBuf),
    AskDelete(PathBuf),
    ConfirmDelete(PathBuf),
    CancelDelete,
    Save,
    ToggleKeys,
    Back,
    BufferChanged,
}

enum View {
    List { page: usize },
    ConfirmDelete { page: usize },
    Editor,
}

struct EditorHandle {
    path: PathBuf,
    buffer: TextBuffer,
    footer: Frame,
    dirty: bool,
}

fn is_note_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("txt"))
}

fn first_preview_line(content: &str) -> String {
    let line = content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Empty note");
    let trimmed = line.trim_start_matches('#').trim();
    let display = if trimmed.is_empty() { line } else { trimmed };
    let mut out: String = display.chars().take(48).collect();
    if display.chars().count() > 48 {
        out.push('…');
    }
    out
}

fn list_notes_in(dir: &Path) -> Vec<NoteItem> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<NoteItem> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_note_file(path))
        .map(|path| {
            let modified = fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let preview = fs::read_to_string(&path)
                .map(|s| first_preview_line(&s))
                .unwrap_or_else(|_| "Unreadable".into());
            NoteItem {
                title: folio_core::title(&path),
                path,
                preview,
                modified,
            }
        })
        .collect();
    items.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.title.cmp(&b.title))
    });
    items
}

fn next_note_path(dir: &Path) -> PathBuf {
    for n in 1..=9999 {
        let candidate = dir.join(format!("Note_{n}.md"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("Note_{}.md", std::process::id()))
}

fn count_stats(text: &str) -> (usize, usize) {
    let words = text.split_whitespace().count();
    let lines = if text.is_empty() {
        1
    } else {
        text.lines().count() + usize::from(text.ends_with('\n'))
    };
    (words, lines)
}

fn format_footer(text: &str, dirty: bool) -> String {
    let (words, lines) = count_stats(text);
    let word_label = if words == 1 { "word" } else { "words" };
    let line_label = if lines == 1 { "line" } else { "lines" };
    let state = if dirty { "Unsaved" } else { "Saved" };
    format!("{words} {word_label}   /   {lines} {line_label}   /   {state}")
}

fn save_note(path: &Path, text: &str) -> Result<()> {
    let parent = path.parent().context("Note has no parent directory")?;
    fs::create_dir_all(parent)?;
    folio_core::write_state(path, text)
}

fn truncate_title(title: &str, max_chars: usize) -> String {
    let mut out: String = title.chars().take(max_chars).collect();
    if title.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, bold: bool) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    if bold {
        f.set_label_font(Font::HelveticaBold);
    }
    f.set_align(Align::Left | Align::Inside | Align::Wrap | Align::Clip);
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

fn paint_list(
    w: &mut Window,
    notes: &[NoteItem],
    page: usize,
    status: &str,
    s: app::Sender<Action>,
) {
    w.clear();
    w.begin();
    label(42, 20, 290, 76, "Notes", 44, true);
    let mut new_btn = button(342, 24, 204, 68, "+ New Note", true);
    new_btn.set_label_size(21);
    new_btn.emit(s, Action::NewNote);
    button(558, 24, 156, 68, "Done", false).set_callback(|_| app::quit());

    if notes.is_empty() {
        label(
            42,
            180,
            672,
            120,
            "No notes yet. Tap + New Note to start writing.",
            26,
            false,
        );
    } else {
        let start = page * NOTES_PER_PAGE;
        for (i, note) in notes.iter().skip(start).take(NOTES_PER_PAGE).enumerate() {
            let y = 118 + i as i32 * 106;
            let mut open = button(42, y, 544, 94, "", false);
            open.draw(move |b| {
                use fltk::draw::*;
                set_draw_color(Color::White);
                draw_rectf(b.x(), b.y(), b.w(), b.h());
                set_draw_color(Color::Black);
                draw_rect(b.x(), b.y(), b.w(), b.h());
            });
            open.emit(s, Action::Open(note.path.clone()));
            label(
                58,
                y + 10,
                514,
                38,
                &truncate_title(&note.title, 28),
                26,
                true,
            );
            label(58, y + 50, 514, 34, &note.preview, 19, false);

            let mut del = button(596, y, 118, 94, "Delete", false);
            del.set_label_size(20);
            del.emit(s, Action::AskDelete(note.path.clone()));
        }

        let pages = notes.len().div_ceil(NOTES_PER_PAGE).max(1);
        if pages > 1 {
            if page > 0 {
                button(42, 768, 178, 66, "Previous", false).emit(s, Action::Browse(page - 1));
            }
            let mut counter = Frame::new(240, 768, 278, 66, None);
            counter.set_label(&format!("Page {}  /  {}", page + 1, pages));
            counter.set_label_size(22);
            counter.set_label_font(Font::HelveticaBold);
            if page + 1 < pages {
                button(536, 768, 178, 66, "Next", false).emit(s, Action::Browse(page + 1));
            }
        }
    }

    if !status.is_empty() {
        label(42, 836, 672, 42, status, 20, true);
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
    let _ = send(&Command::Input(false));
}

fn paint_confirm_delete(w: &mut Window, path: &Path, s: app::Sender<Action>) {
    w.clear();
    w.begin();
    label(42, 20, 490, 76, "Delete note", 42, true);
    button(558, 24, 156, 68, "Cancel", false).emit(s, Action::CancelDelete);

    label(
        42,
        170,
        672,
        60,
        &format!("Delete \"{}\"?", folio_core::title(path)),
        30,
        true,
    );
    label(
        42,
        248,
        672,
        100,
        "This permanently removes the note file from Folio storage.",
        24,
        false,
    );
    button(42, 580, 672, 80, "Delete note", true)
        .emit(s, Action::ConfirmDelete(path.to_path_buf()));
    button(42, 680, 672, 80, "Keep note", false).emit(s, Action::CancelDelete);
    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
    let _ = send(&Command::Input(false));
}

fn paint_editor(
    w: &mut Window,
    path: &Path,
    initial_text: &str,
    s: app::Sender<Action>,
) -> EditorHandle {
    w.clear();
    w.begin();

    let title = truncate_title(&folio_core::title(path), 18);
    label(36, 16, 286, 64, &title, 28, true);

    let mut save_btn = button(330, 16, 118, 64, "Save", false);
    save_btn.set_label_size(21);
    save_btn.emit(s, Action::Save);

    let mut keys_btn = button(458, 16, 118, 64, "Keys", false);
    keys_btn.set_label_size(21);
    keys_btn.emit(s, Action::ToggleKeys);

    let mut back_btn = button(586, 16, 136, 64, "Back", true);
    back_btn.set_label_size(21);
    back_btn.emit(s, Action::Back);

    let mut buf = TextBuffer::default();
    buf.set_text(initial_text);
    buf.add_modify_callback(move |_, _, _, _, _| {
        s.send(Action::BufferChanged);
    });

    let mut editor = TextEditor::new(36, 94, 686, 730, None);
    editor.set_buffer(buf.clone());
    editor.set_text_font(Font::Helvetica);
    editor.set_text_size(24);
    editor.set_text_color(Color::Black);
    editor.set_color(Color::White);
    editor.set_frame(FrameType::BorderBox);
    editor.wrap_mode(WrapMode::AtBounds, 0);

    let mut footer = label(
        36,
        834,
        686,
        42,
        &format_footer(initial_text, false),
        20,
        false,
    );
    footer.set_frame(FrameType::FlatBox);
    footer.set_color(Color::White);

    w.end();
    w.redraw();
    let _ = editor.take_focus();
    set_intent(w, Intent::Typing);

    EditorHandle {
        path: path.to_path_buf(),
        buffer: buf,
        footer,
        dirty: false,
    }
}

fn auto_save_editor(editor: &Rc<RefCell<Option<EditorHandle>>>) -> Result<()> {
    let mut slot = editor.borrow_mut();
    if let Some(handle) = slot.as_mut()
        && handle.dirty
    {
        let text = handle.buffer.text();
        save_note(&handle.path, &text)?;
        handle.dirty = false;
        handle.footer.set_label(&format_footer(&text, false));
        handle.footer.redraw();
    }
    Ok(())
}

fn main() -> Result<()> {
    let dir = folio_core::notes_dir();
    let _ = fs::create_dir_all(&dir);

    let application = app::App::default();
    app::background(255, 255, 255);
    let (s, r) = app::channel::<Action>();

    let mut w = Window::new(0, 0, APP_W, APP_H, "Notes");
    w.set_xclass("org.folio.notes");
    w.set_border(false);
    w.set_color(Color::White);
    w.end();

    let editor_state: Rc<RefCell<Option<EditorHandle>>> = Rc::new(RefCell::new(None));
    let close_editor = Rc::clone(&editor_state);
    w.set_callback(move |_| {
        if app::event() == Event::Close {
            if let Err(e) = auto_save_editor(&close_editor) {
                eprintln!("notes auto-save on close: {e}");
            }
            app::quit();
        }
    });

    w.show();

    let mut notes = list_notes_in(&dir);
    let mut view = View::List { page: 0 };
    paint_list(&mut w, &notes, 0, "", s);

    while application.wait() {
        if let Some(action) = r.recv() {
            match action {
                Action::Browse(page) => {
                    view = View::List { page };
                    paint_list(&mut w, &notes, page, "", s);
                }
                Action::NewNote => {
                    let path = next_note_path(&dir);
                    if let Err(e) = save_note(&path, "") {
                        let page = match view {
                            View::List { page } => page,
                            _ => 0,
                        };
                        paint_list(&mut w, &notes, page, &format!("Create failed: {e}"), s);
                        continue;
                    }
                    let handle = paint_editor(&mut w, &path, "", s);
                    *editor_state.borrow_mut() = Some(handle);
                    view = View::Editor;
                }
                Action::Open(path) => {
                    let text = fs::read_to_string(&path).unwrap_or_default();
                    let handle = paint_editor(&mut w, &path, &text, s);
                    *editor_state.borrow_mut() = Some(handle);
                    view = View::Editor;
                }
                Action::AskDelete(path) => {
                    let page = match view {
                        View::List { page } => page,
                        _ => 0,
                    };
                    view = View::ConfirmDelete { page };
                    paint_confirm_delete(&mut w, &path, s);
                }
                Action::CancelDelete => {
                    let page = match view {
                        View::ConfirmDelete { page } => page,
                        _ => 0,
                    };
                    view = View::List { page };
                    paint_list(&mut w, &notes, page, "", s);
                }
                Action::ConfirmDelete(path) => {
                    let msg = match fs::remove_file(&path) {
                        Ok(()) => "Note deleted.".into(),
                        Err(e) => format!("Delete failed: {e}"),
                    };
                    notes = list_notes_in(&dir);
                    let max_page = notes.len().saturating_sub(1) / NOTES_PER_PAGE;
                    let page = match view {
                        View::ConfirmDelete { page } => page.min(max_page),
                        _ => 0,
                    };
                    view = View::List { page };
                    paint_list(&mut w, &notes, page, &msg, s);
                }
                Action::Save => {
                    let mut slot = editor_state.borrow_mut();
                    if let Some(handle) = slot.as_mut() {
                        let text = handle.buffer.text();
                        match save_note(&handle.path, &text) {
                            Ok(()) => {
                                handle.dirty = false;
                                handle.footer.set_label(&format_footer(&text, false));
                                handle.footer.redraw();
                            }
                            Err(e) => {
                                handle.footer.set_label(&format!("Save failed: {e}"));
                                handle.footer.redraw();
                            }
                        }
                    }
                }
                Action::ToggleKeys => {
                    if let Err(e) = send(&Command::ToggleKeys) {
                        eprintln!("keyboard toggle: {e}");
                    }
                }
                Action::Back => {
                    let msg = match auto_save_editor(&editor_state) {
                        Ok(()) => String::new(),
                        Err(e) => format!("Auto-save failed: {e}"),
                    };
                    *editor_state.borrow_mut() = None;
                    notes = list_notes_in(&dir);
                    view = View::List { page: 0 };
                    paint_list(&mut w, &notes, 0, &msg, s);
                }
                Action::BufferChanged => {
                    if matches!(view, View::Editor)
                        && let Some(handle) = editor_state.borrow_mut().as_mut()
                    {
                        handle.dirty = true;
                        let text = handle.buffer.text();
                        handle.footer.set_label(&format_footer(&text, true));
                        handle.footer.redraw();
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn counts_words_and_lines() {
        assert_eq!(count_stats(""), (0, 1));
        assert_eq!(count_stats("hello world"), (2, 1));
        assert_eq!(count_stats("line one\nline two\n"), (4, 3));
        assert_eq!(
            format_footer("hello world", false),
            "2 words   /   1 line   /   Saved"
        );
        assert_eq!(
            format_footer("one", true),
            "1 word   /   1 line   /   Unsaved"
        );
    }

    #[test]
    fn generates_unique_note_filenames() {
        let dir = std::env::temp_dir().join(format!("folio-notes-new-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(next_note_path(&dir), dir.join("Note_1.md"));
        fs::write(dir.join("Note_1.md"), "first").unwrap();
        assert_eq!(next_note_path(&dir), dir.join("Note_2.md"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_md_and_txt_notes_sorted_newest_first() {
        let dir = std::env::temp_dir().join(format!("folio-notes-list-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let older = dir.join("Old_Note.txt");
        let newer = dir.join("Fresh_Idea.md");
        let ignored = dir.join("ignore.pdf");
        fs::write(&older, "Earlier thought").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&newer, "# Heading\nBody").unwrap();
        fs::write(&ignored, "not a note").unwrap();

        let items = list_notes_in(&dir);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Fresh Idea");
        assert_eq!(items[0].preview, "Heading");
        assert_eq!(items[1].title, "Old Note");
        assert_eq!(items[1].preview, "Earlier thought");
    }
}
