//! Native e-ink file manager for Folio with quick locations, book copying, and image preview.
use anyhow::{Context, Result, ensure};
use fltk::{
    app,
    button::Button,
    draw,
    enums::{Align, Color, Event, Font, FrameType},
    frame::Frame,
    image::{JpegImage, PngImage},
    prelude::*,
    window::Window,
};
use folio_eink_client::Intent;
use folio_protocol::{Command, send};
use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::Command as ProcessCommand,
    thread,
};

const APP_W: i32 = 758;
const APP_H: i32 = 888;
const ROWS_PER_PAGE: usize = 7;
const MAX_PREVIEW_BYTES: u64 = 16 * 1024 * 1024;

const PROTECTED_PREFIXES: &[&str] = &[
    "/mnt/kindle-docs",
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib64",
    "/opt",
    "/proc",
    "/run",
    "/sbin",
    "/sys",
    "/usr",
    "/var",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileKind {
    Dir,
    Epub,
    Pdf,
    Cbz,
    Txt,
    Md,
    Img,
    File,
}

impl FileKind {
    fn classify(path: &Path, is_dir: bool) -> Self {
        if is_dir {
            return Self::Dir;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return Self::File;
        };
        if ext.eq_ignore_ascii_case("epub") {
            Self::Epub
        } else if ext.eq_ignore_ascii_case("pdf") {
            Self::Pdf
        } else if ext.eq_ignore_ascii_case("cbz") {
            Self::Cbz
        } else if ext.eq_ignore_ascii_case("txt") {
            Self::Txt
        } else if ext.eq_ignore_ascii_case("md") {
            Self::Md
        } else if ext.eq_ignore_ascii_case("png")
            || ext.eq_ignore_ascii_case("jpg")
            || ext.eq_ignore_ascii_case("jpeg")
            || ext.eq_ignore_ascii_case("gif")
            || ext.eq_ignore_ascii_case("bmp")
            || ext.eq_ignore_ascii_case("webp")
        {
            Self::Img
        } else {
            Self::File
        }
    }

    fn badge(self) -> &'static str {
        match self {
            Self::Dir => "DIR",
            Self::Epub => "EPUB",
            Self::Pdf => "PDF",
            Self::Cbz => "CBZ",
            Self::Txt => "TXT",
            Self::Md => "MD",
            Self::Img => "IMG",
            Self::File => "FILE",
        }
    }

    fn is_book_copyable(self) -> bool {
        matches!(self, Self::Epub | Self::Pdf | Self::Cbz | Self::Txt)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageFormat {
    Png,
    Jpeg,
}

impl ImageFormat {
    fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("png") {
            Some(Self::Png)
        } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
            Some(Self::Jpeg)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenMode {
    Reader,
    Notes,
    ImagePreview,
}

fn open_mode(path: &Path, kind: FileKind) -> Option<OpenMode> {
    match kind {
        FileKind::Epub | FileKind::Pdf | FileKind::Cbz | FileKind::Txt => Some(OpenMode::Reader),
        FileKind::Md => Some(OpenMode::Notes),
        FileKind::Img => ImageFormat::from_path(path).map(|_| OpenMode::ImagePreview),
        FileKind::Dir | FileKind::File => None,
    }
}

enum PreviewImage {
    Png(PngImage),
    Jpeg(JpegImage),
}

impl PreviewImage {
    fn load(path: &Path, size: u64) -> Result<(Self, i32, i32)> {
        ensure!(
            size <= MAX_PREVIEW_BYTES,
            "Image exceeds 16 MB preview limit"
        );
        let fmt = ImageFormat::from_path(path).context("Unsupported image format")?;
        let img = match fmt {
            ImageFormat::Png => {
                Self::Png(PngImage::load(path).context("Failed to decode PNG image")?)
            }
            ImageFormat::Jpeg => {
                Self::Jpeg(JpegImage::load(path).context("Failed to decode JPEG image")?)
            }
        };
        let (w, h) = img.size();
        ensure!(w > 0 && h > 0, "Image has invalid dimensions");
        Ok((img, w, h))
    }

    fn size(&self) -> (i32, i32) {
        match self {
            Self::Png(img) => (img.w(), img.h()),
            Self::Jpeg(img) => (img.w(), img.h()),
        }
    }

    fn scale(&mut self, max_w: i32, max_h: i32) {
        match self {
            Self::Png(img) => img.scale(max_w, max_h, true, false),
            Self::Jpeg(img) => img.scale(max_w, max_h, true, false),
        }
    }

    fn draw(&mut self, x: i32, y: i32, w: i32, h: i32) {
        match self {
            Self::Png(img) => img.draw(x, y, w, h),
            Self::Jpeg(img) => img.draw(x, y, w, h),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileEntry {
    path: PathBuf,
    name: String,
    is_dir: bool,
    kind: FileKind,
    size: u64,
}

#[derive(Clone)]
enum Action {
    Navigate(PathBuf),
    GoQuickBooks,
    GoQuickNotes,
    GoQuickDownloads,
    GoUp,
    Page(usize),
    Select(FileEntry),
    OpenSelected,
    CopyToBooks,
    AskDelete,
    ConfirmDelete,
    CancelDelete,
    BackToList,
    BackToActions,
}

enum View {
    Browse {
        page: usize,
    },
    FileActions {
        entry: FileEntry,
        return_page: usize,
    },
    ImagePreview {
        entry: FileEntry,
        return_page: usize,
    },
    ConfirmDelete {
        entry: FileEntry,
        return_page: usize,
    },
}

fn books_dir() -> PathBuf {
    let shared = PathBuf::from("/mnt/kindle-books");
    if shared.is_dir() {
        shared
    } else {
        folio_core::data().join("folio/books")
    }
}

fn docs_dir() -> Option<PathBuf> {
    let shared = PathBuf::from("/mnt/kindle-docs");
    shared.is_dir().then_some(shared)
}

fn home_dir() -> PathBuf {
    let root = PathBuf::from("/root");
    if root.is_dir() {
        root
    } else {
        folio_core::absolute("HOME").unwrap_or(root)
    }
}

fn initial_dir() -> PathBuf {
    let books = books_dir();
    if books.is_dir() {
        return books;
    }
    let notes = folio_core::notes_dir();
    if notes.is_dir() {
        return notes;
    }
    home_dir()
}

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < MB {
        let rounded = ((bytes + KB / 2) / KB).clamp(1, 1023);
        format!("{rounded} KB")
    } else if bytes < GB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    }
}

fn sort_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

fn list_directory(dir: &Path) -> Result<Vec<FileEntry>> {
    let entries = fs::read_dir(dir).with_context(|| format!("Cannot open {}", dir.display()))?;
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = fs::metadata(&path).or_else(|_| entry.metadata());
        let is_dir = meta.as_ref().is_ok_and(fs::Metadata::is_dir);
        let size = if is_dir {
            0
        } else {
            meta.as_ref().map_or(0, fs::Metadata::len)
        };
        let kind = FileKind::classify(&path, is_dir);
        items.push(FileEntry {
            path,
            name,
            is_dir,
            kind,
            size,
        });
    }
    sort_entries(&mut items);
    Ok(items)
}

fn is_protected_raw(path: &Path) -> bool {
    if path == Path::new("/") || path == Path::new("/mnt") || path == Path::new("/root") {
        return true;
    }
    PROTECTED_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(Path::new(prefix)))
}

fn is_protected_path(path: &Path) -> bool {
    if is_protected_raw(path) {
        return true;
    }
    fs::canonicalize(path)
        .map(|canon| is_protected_raw(&canon))
        .unwrap_or(false)
}

fn safe_dest_path(dest_dir: &Path, file_name: &str) -> PathBuf {
    let initial = dest_dir.join(file_name);
    if !initial.exists() {
        return initial;
    }
    let name_path = Path::new(file_name);
    let stem = name_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(file_name);
    let ext = name_path.extension().and_then(|e| e.to_str());
    for n in 1..=9999 {
        let candidate_name = match ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = dest_dir.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    let fallback = match ext {
        Some(ext) => format!("{stem} ({}).{ext}", std::process::id()),
        None => format!("{stem} ({})", std::process::id()),
    };
    dest_dir.join(fallback)
}

fn copy_file_safely(src: &Path, dest_dir: &Path) -> Result<PathBuf> {
    ensure!(src.is_file(), "Selected item is not a file");
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .context("Invalid source filename")?;
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Cannot create {}", dest_dir.display()))?;
    let mut reader = fs::File::open(src)?;
    for attempt in 0..16 {
        let dest = if attempt == 0 {
            safe_dest_path(dest_dir, file_name)
        } else {
            let suffix_name = format!("{file_name}.{attempt}");
            safe_dest_path(dest_dir, &suffix_name)
        };
        match OpenOptions::new().write(true).create_new(true).open(&dest) {
            Ok(mut writer) => {
                if let Err(e) = io::copy(&mut reader, &mut writer) {
                    let _ = fs::remove_file(&dest);
                    return Err(e.into());
                }
                return Ok(dest);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("Could not choose a unique destination filename")
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn free_mib(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a NUL-terminated path and `st` is a valid local buffer.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    let frsize = st.f_frsize as u64;
    let bsize = st.f_bsize as u64;
    let unit = if frsize > 0 { frsize } else { bsize };
    let avail = st.f_bavail as u64;
    Some(avail.saturating_mul(unit) / (1024 * 1024))
}

#[cfg(not(unix))]
fn free_mib(_path: &Path) -> Option<u64> {
    None
}

fn same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(ca), Ok(cb)) if ca == cb)
}

fn truncate_end(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn format_breadcrumb(path: &Path, max_chars: usize) -> String {
    let display = path.to_string_lossy();
    let count = display.chars().count();
    if count <= max_chars {
        return display.into_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = display.chars().skip(count.saturating_sub(keep)).collect();
    format!("…{tail}")
}

fn spawn_detached(mut cmd: ProcessCommand) -> Result<()> {
    let mut child = cmd.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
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
    b.set_label_size(21);
    b.set_frame(FrameType::BorderBox);
    b.clear_visible_focus();
    if primary {
        b.set_color(Color::Black);
        b.set_label_color(Color::White);
    } else {
        b.set_color(Color::White);
        b.set_label_color(Color::Black);
    }
    b
}

fn horizontal_rule(x: i32, y: i32, w: i32) {
    let mut rule = Frame::new(x, y, w, 2, None);
    rule.draw(move |_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(x, y, w, 2);
    });
}

fn set_intent(w: &Window, intent: Intent, clean: bool) {
    if let Err(e) = folio_eink_client::hint(w, intent, None, clean) {
        eprintln!("Optional e-paper hints unavailable: {e}");
    }
}

fn paint_browse(
    w: &mut Window,
    current_dir: &Path,
    entries: &[FileEntry],
    page: usize,
    status: &str,
    s: app::Sender<Action>,
) {
    w.clear();
    w.begin();

    // Header
    label(28, 14, 300, 56, "Files", 38, true);
    let mut done_btn = button(594, 16, 136, 52, "Done", false);
    done_btn.set_callback(|_| app::quit());

    // Quick location bar: Books, Notes, Downloads, [Docs], Home, Up
    let books = books_dir();
    let notes = folio_core::notes_dir();
    let downloads = folio_core::downloads_dir();
    let docs = docs_dir();
    let home = home_dir();

    let mut quick_buttons: Vec<(&'static str, bool, Action)> = vec![
        ("Books", same_dir(current_dir, &books), Action::GoQuickBooks),
        ("Notes", same_dir(current_dir, &notes), Action::GoQuickNotes),
        (
            "Downloads",
            same_dir(current_dir, &downloads),
            Action::GoQuickDownloads,
        ),
    ];
    if let Some(docs_path) = docs {
        let active = same_dir(current_dir, &docs_path);
        quick_buttons.push(("Docs", active, Action::Navigate(docs_path)));
    }
    quick_buttons.push(("Home", same_dir(current_dir, &home), Action::Navigate(home)));
    quick_buttons.push(("Up", false, Action::GoUp));

    let count = quick_buttons.len() as i32;
    let gap = if count >= 6 { 6 } else { 8 };
    let label_size = if count >= 6 { 18 } else { 20 };
    let total_w = 702;
    let btn_w = (total_w - gap * (count - 1)) / count;
    for (idx, (title, active, action)) in quick_buttons.into_iter().enumerate() {
        let x = 28 + idx as i32 * (btn_w + gap);
        let width = if idx as i32 == count - 1 {
            (28 + total_w) - x
        } else {
            btn_w
        };
        let mut b = button(x, 78, width, 52, title, active);
        b.set_label_size(label_size);
        if matches!(action, Action::GoUp) && current_dir.parent().is_none() {
            b.deactivate();
        }
        b.emit(s, action);
    }

    // Breadcrumb + Free space header
    let crumb = format_breadcrumb(current_dir, 34);
    let mut crumb_lbl = label(28, 140, 486, 38, &crumb, 19, true);
    crumb_lbl.set_align(Align::Left | Align::Inside | Align::Clip);

    let free_text = match free_mib(current_dir) {
        Some(mib) => format!("{mib} MiB free"),
        None => "-- MiB free".into(),
    };
    let mut free_lbl = Frame::new(520, 140, 210, 38, None);
    free_lbl.set_label(&free_text);
    free_lbl.set_label_size(18);
    free_lbl.set_align(Align::Right | Align::Inside | Align::Clip);

    horizontal_rule(28, 184, 702);

    // Paginated file list (7 rows/page)
    if entries.is_empty() {
        let mut empty = Frame::new(28, 280, 702, 120, "This folder is empty.");
        empty.set_label_size(26);
        empty.set_align(Align::Center | Align::Inside);
    } else {
        let total_pages = entries.len().div_ceil(ROWS_PER_PAGE).max(1);
        let page = page.min(total_pages - 1);
        let start = page * ROWS_PER_PAGE;

        for (i, entry) in entries.iter().skip(start).take(ROWS_PER_PAGE).enumerate() {
            let y = 194 + i as i32 * 78;
            let badge = entry.kind.badge();
            let is_dir = entry.is_dir;
            let display_name = truncate_end(&entry.name, 30);
            let right_text = if is_dir {
                String::new()
            } else {
                format_size(entry.size)
            };

            let mut row = button(28, y, 702, 70, "", false);
            row.draw(move |b| {
                let (bx, by, bw, bh) = (b.x(), b.y(), b.w(), b.h());
                draw::set_draw_color(Color::White);
                draw::draw_rectf(bx, by, bw, bh);
                draw::set_draw_color(Color::Black);
                draw::draw_rect(bx, by, bw, bh);

                // Badge box
                let (px, py, pw, ph) = (bx + 12, by + 17, 74, 36);
                if is_dir {
                    draw::set_draw_color(Color::Black);
                    draw::draw_rectf(px, py, pw, ph);
                    draw::set_draw_color(Color::White);
                } else {
                    draw::set_draw_color(Color::White);
                    draw::draw_rectf(px, py, pw, ph);
                    draw::set_draw_color(Color::Black);
                    draw::draw_rect(px, py, pw, ph);
                }
                draw::set_font(Font::HelveticaBold, 15);
                draw::draw_text2(badge, px, py, pw, ph, Align::Center | Align::Inside);

                // Filename
                draw::set_draw_color(Color::Black);
                draw::set_font(
                    if is_dir {
                        Font::HelveticaBold
                    } else {
                        Font::Helvetica
                    },
                    22,
                );
                draw::draw_text2(
                    &display_name,
                    bx + 98,
                    by + 10,
                    476,
                    50,
                    Align::Left | Align::Inside | Align::Clip,
                );

                // Size or folder chevron
                if is_dir {
                    let mid = by + bh / 2;
                    let cx = bx + bw - 28;
                    draw::draw_line(cx - 8, mid - 9, cx + 2, mid);
                    draw::draw_line(cx + 2, mid, cx - 8, mid + 9);
                } else {
                    draw::set_font(Font::Helvetica, 19);
                    draw::draw_text2(
                        &right_text,
                        bx + 576,
                        by + 10,
                        112,
                        50,
                        Align::Right | Align::Inside | Align::Clip,
                    );
                }
            });
            row.emit(s, Action::Select(entry.clone()));
        }

        // Pagination footer
        let item_word = if entries.len() == 1 { "item" } else { "items" };
        if total_pages > 1 {
            if page > 0 {
                button(28, 752, 180, 62, "Previous", false).emit(s, Action::Page(page - 1));
            }
            let mut counter = Frame::new(220, 752, 318, 62, None);
            counter.set_label(&format!(
                "Page {} / {}  ({} {})",
                page + 1,
                total_pages,
                entries.len(),
                item_word
            ));
            counter.set_label_size(20);
            counter.set_label_font(Font::HelveticaBold);
            if page + 1 < total_pages {
                button(550, 752, 180, 62, "Next", false).emit(s, Action::Page(page + 1));
            }
        } else {
            let mut counter = Frame::new(28, 752, 702, 54, None);
            counter.set_label(&format!("{} {}", entries.len(), item_word));
            counter.set_label_size(19);
        }
    }

    if !status.is_empty() {
        let mut st = label(28, 824, 702, 48, status, 19, true);
        st.set_align(Align::Left | Align::Inside | Align::Clip);
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic, false);
    let _ = send(&Command::Input(false));
}

fn paint_actions(w: &mut Window, entry: &FileEntry, status: &str, s: app::Sender<Action>) {
    w.clear();
    w.begin();

    label(28, 16, 460, 56, "File details", 36, true);
    button(594, 16, 136, 54, "Back", false).emit(s, Action::BackToList);
    horizontal_rule(28, 82, 702);

    // Metadata card
    let mut card = Frame::new(28, 102, 702, 232, None);
    card.draw(|f| {
        draw::set_draw_color(Color::White);
        draw::draw_rectf(f.x(), f.y(), f.w(), f.h());
        draw::set_draw_color(Color::Black);
        draw::draw_rect(f.x(), f.y(), f.w(), f.h());
    });

    let mut badge = Frame::new(48, 122, 86, 38, entry.kind.badge());
    badge.set_frame(FrameType::BorderBox);
    badge.set_color(Color::Black);
    badge.set_label_color(Color::White);
    badge.set_label_font(Font::HelveticaBold);
    badge.set_label_size(17);

    label(148, 120, 562, 72, &truncate_end(&entry.name, 56), 25, true);
    let parent_text = entry
        .path
        .parent()
        .map(|p| format_breadcrumb(p, 52))
        .unwrap_or_else(|| "/".into());
    label(
        48,
        200,
        662,
        42,
        &format!("Folder: {parent_text}"),
        19,
        false,
    );

    let protected = is_protected_path(&entry.path);
    let access_note = if protected {
        "Read-only / protected"
    } else {
        "Writable"
    };
    label(
        48,
        246,
        662,
        42,
        &format!("Size: {}   ·   {}", format_size(entry.size), access_note),
        19,
        false,
    );

    let mut next_y = 360;

    if let Some(mode) = open_mode(&entry.path, entry.kind) {
        let open_label = match mode {
            OpenMode::Reader => "Open in Reader",
            OpenMode::Notes => "Open in Notes",
            OpenMode::ImagePreview => "Preview image",
        };
        let mut open_btn = button(28, next_y, 702, 76, open_label, true);
        open_btn.set_label_size(24);
        open_btn.emit(s, Action::OpenSelected);
        next_y += 94;
    } else {
        label(
            28,
            next_y,
            702,
            44,
            "No built-in viewer for this file type.",
            21,
            false,
        );
        next_y += 62;
    }

    if entry.kind.is_book_copyable() {
        let mut copy_btn = button(28, next_y, 702, 76, "Copy to Books", false);
        copy_btn.set_label_size(23);
        copy_btn.emit(s, Action::CopyToBooks);
        next_y += 94;
    }

    if protected {
        label(
            28,
            next_y + 8,
            702,
            48,
            "Deletion is disabled for read-only Kindle Docs and system directories.",
            19,
            false,
        );
    } else {
        let mut del_btn = button(28, next_y, 702, 76, "Delete file", false);
        del_btn.set_label_size(23);
        del_btn.emit(s, Action::AskDelete);
    }

    if !status.is_empty() {
        label(28, 804, 702, 64, status, 20, true);
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic, false);
    let _ = send(&Command::Input(false));
}

fn paint_image_preview(w: &mut Window, entry: &FileEntry, s: app::Sender<Action>) {
    w.clear();
    w.begin();

    let loaded = PreviewImage::load(&entry.path, entry.size);
    let subtitle = match &loaded {
        Ok((_, iw, ih)) => format!("{iw}×{ih}  ·  {}", format_size(entry.size)),
        Err(_) => format_size(entry.size),
    };

    let mut title = label(28, 12, 550, 34, &truncate_end(&entry.name, 34), 24, true);
    title.set_align(Align::Left | Align::Inside | Align::Clip);
    let mut sub = label(28, 46, 550, 26, &subtitle, 17, false);
    sub.set_align(Align::Left | Align::Inside | Align::Clip);

    button(594, 16, 136, 52, "Back", false).emit(s, Action::BackToActions);
    horizontal_rule(28, 78, 702);

    let (cx, cy, cw, ch) = (20, 88, APP_W - 40, APP_H - 104);
    let mut canvas = Frame::new(cx, cy, cw, ch, None);

    match loaded {
        Ok((mut img, _, _)) => {
            img.scale((cw - 12).max(1), (ch - 12).max(1));
            canvas.draw(move |_| {
                draw::set_draw_color(Color::White);
                draw::draw_rectf(cx, cy, cw, ch);
                draw::set_draw_color(Color::Black);
                draw::draw_rect(cx, cy, cw, ch);
                let (iw, ih) = img.size();
                let ix = cx + (cw - iw) / 2;
                let iy = cy + (ch - ih) / 2;
                img.draw(ix, iy, iw, ih);
            });
        }
        Err(err) => {
            let msg = format!("Unable to preview image:\n{err}");
            canvas.draw(move |_| {
                draw::set_draw_color(Color::White);
                draw::draw_rectf(cx, cy, cw, ch);
                draw::set_draw_color(Color::Black);
                draw::draw_rect(cx, cy, cw, ch);
                draw::set_font(Font::Helvetica, 22);
                draw::draw_text2(
                    &msg,
                    cx + 24,
                    cy + 24,
                    cw - 48,
                    ch - 48,
                    Align::Center | Align::Inside | Align::Wrap,
                );
            });
        }
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Reading, true);
    let _ = send(&Command::Input(false));
}

fn paint_confirm_delete(w: &mut Window, entry: &FileEntry, s: app::Sender<Action>) {
    w.clear();
    w.begin();

    label(42, 20, 490, 68, "Delete file", 40, true);
    button(558, 24, 156, 64, "Cancel", false).emit(s, Action::CancelDelete);
    horizontal_rule(42, 102, 674);

    label(
        42,
        150,
        674,
        84,
        &format!("Delete \"{}\"?", truncate_end(&entry.name, 48)),
        28,
        true,
    );
    label(
        42,
        246,
        674,
        56,
        &format!(
            "{}   ·   {}",
            format_breadcrumb(&entry.path, 48),
            format_size(entry.size)
        ),
        19,
        false,
    );
    label(
        42,
        320,
        674,
        96,
        "This permanently removes the file from Folio storage.",
        23,
        false,
    );

    let mut confirm = button(42, 580, 674, 80, "Delete file", true);
    confirm.set_label_size(24);
    confirm.emit(s, Action::ConfirmDelete);

    let mut keep = button(42, 680, 674, 80, "Keep file", false);
    keep.set_label_size(24);
    keep.emit(s, Action::CancelDelete);

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic, false);
    let _ = send(&Command::Input(false));
}

fn load_dir_with_status(dir: &Path) -> (Vec<FileEntry>, String) {
    match list_directory(dir) {
        Ok(items) => (items, String::new()),
        Err(e) => (Vec::new(), format!("{e}")),
    }
}

fn main() -> Result<()> {
    let application = app::App::default();
    app::background(255, 255, 255);
    let (s, r) = app::channel::<Action>();

    let mut w = Window::new(0, 0, APP_W, APP_H, "Files");
    w.set_xclass("org.folio.files");
    w.set_border(false);
    w.set_color(Color::White);
    w.end();

    w.set_callback(|_| {
        if app::event() == Event::Close {
            app::quit();
        }
    });

    w.show();

    let mut current_dir = initial_dir();
    let (mut entries, initial_status) = load_dir_with_status(&current_dir);
    let mut view = View::Browse { page: 0 };
    paint_browse(&mut w, &current_dir, &entries, 0, &initial_status, s);

    while application.wait() {
        if let Some(action) = r.recv() {
            match action {
                Action::GoQuickBooks => {
                    let target = books_dir();
                    if !target.is_dir() && target != Path::new("/mnt/kindle-books") {
                        let _ = fs::create_dir_all(&target);
                    }
                    current_dir = target;
                    let msg;
                    (entries, msg) = load_dir_with_status(&current_dir);
                    view = View::Browse { page: 0 };
                    paint_browse(&mut w, &current_dir, &entries, 0, &msg, s);
                }
                Action::GoQuickNotes => {
                    let target = folio_core::notes_dir();
                    if !target.is_dir() {
                        let _ = fs::create_dir_all(&target);
                    }
                    current_dir = target;
                    let msg;
                    (entries, msg) = load_dir_with_status(&current_dir);
                    view = View::Browse { page: 0 };
                    paint_browse(&mut w, &current_dir, &entries, 0, &msg, s);
                }
                Action::GoQuickDownloads => {
                    let target = folio_core::downloads_dir();
                    if !target.is_dir() && target != Path::new("/mnt/kindle-downloads") {
                        let _ = fs::create_dir_all(&target);
                    }
                    current_dir = target;
                    let msg;
                    (entries, msg) = load_dir_with_status(&current_dir);
                    view = View::Browse { page: 0 };
                    paint_browse(&mut w, &current_dir, &entries, 0, &msg, s);
                }
                Action::Navigate(target) => {
                    current_dir = target;
                    let msg;
                    (entries, msg) = load_dir_with_status(&current_dir);
                    view = View::Browse { page: 0 };
                    paint_browse(&mut w, &current_dir, &entries, 0, &msg, s);
                }
                Action::GoUp => {
                    if let Some(parent) = current_dir.parent() {
                        current_dir = parent.to_path_buf();
                        let msg;
                        (entries, msg) = load_dir_with_status(&current_dir);
                        view = View::Browse { page: 0 };
                        paint_browse(&mut w, &current_dir, &entries, 0, &msg, s);
                    }
                }
                Action::Page(page) => {
                    let max_page = entries.len().saturating_sub(1) / ROWS_PER_PAGE;
                    let page = page.min(max_page);
                    view = View::Browse { page };
                    paint_browse(&mut w, &current_dir, &entries, page, "", s);
                }
                Action::Select(entry) => {
                    if entry.is_dir {
                        current_dir = entry.path;
                        let msg;
                        (entries, msg) = load_dir_with_status(&current_dir);
                        view = View::Browse { page: 0 };
                        paint_browse(&mut w, &current_dir, &entries, 0, &msg, s);
                    } else {
                        let return_page = match view {
                            View::Browse { page } => page,
                            _ => 0,
                        };
                        paint_actions(&mut w, &entry, "", s);
                        view = View::FileActions { entry, return_page };
                    }
                }
                Action::OpenSelected => {
                    if let View::FileActions {
                        ref entry,
                        return_page,
                    } = view
                    {
                        match open_mode(&entry.path, entry.kind) {
                            Some(OpenMode::Reader) => {
                                let mut cmd = ProcessCommand::new("folio-reader");
                                cmd.arg(&entry.path);
                                let msg = match spawn_detached(cmd) {
                                    Ok(()) => "Opened in Reader.".into(),
                                    Err(e) => format!("Launch failed: {e}"),
                                };
                                paint_actions(&mut w, entry, &msg, s);
                            }
                            Some(OpenMode::Notes) => {
                                let msg = match spawn_detached(ProcessCommand::new("folio-notes")) {
                                    Ok(()) => "Opened in Notes.".into(),
                                    Err(e) => format!("Launch failed: {e}"),
                                };
                                paint_actions(&mut w, entry, &msg, s);
                            }
                            Some(OpenMode::ImagePreview) => {
                                let entry = entry.clone();
                                paint_image_preview(&mut w, &entry, s);
                                view = View::ImagePreview { entry, return_page };
                            }
                            None => {
                                paint_actions(
                                    &mut w,
                                    entry,
                                    "No viewer available for this file.",
                                    s,
                                );
                            }
                        }
                    }
                }
                Action::CopyToBooks => {
                    if let View::FileActions { ref entry, .. } = view {
                        let dest_dir = books_dir();
                        let msg = match copy_file_safely(&entry.path, &dest_dir) {
                            Ok(dest) => {
                                let name = dest
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| entry.name.clone());
                                format!("Copied to Books: {name}")
                            }
                            Err(e) => format!("Copy failed: {e}"),
                        };
                        paint_actions(&mut w, entry, &msg, s);
                    }
                }
                Action::AskDelete => {
                    if let View::FileActions {
                        ref entry,
                        return_page,
                    } = view
                    {
                        if is_protected_path(&entry.path) {
                            paint_actions(&mut w, entry, "Protected location — cannot delete.", s);
                        } else {
                            let entry = entry.clone();
                            paint_confirm_delete(&mut w, &entry, s);
                            view = View::ConfirmDelete { entry, return_page };
                        }
                    }
                }
                Action::CancelDelete => {
                    if let View::ConfirmDelete {
                        ref entry,
                        return_page,
                    } = view
                    {
                        let entry = entry.clone();
                        paint_actions(&mut w, &entry, "", s);
                        view = View::FileActions { entry, return_page };
                    }
                }
                Action::ConfirmDelete => {
                    if let View::ConfirmDelete {
                        ref entry,
                        return_page,
                    } = view
                    {
                        let entry = entry.clone();
                        let msg = if is_protected_path(&entry.path) {
                            "Protected location — cannot delete.".into()
                        } else {
                            match fs::remove_file(&entry.path) {
                                Ok(()) => format!("Deleted: {}", entry.name),
                                Err(e) => format!("Delete failed: {e}"),
                            }
                        };
                        (entries, _) = load_dir_with_status(&current_dir);
                        let max_page = entries.len().saturating_sub(1) / ROWS_PER_PAGE;
                        let page = return_page.min(max_page);
                        view = View::Browse { page };
                        paint_browse(&mut w, &current_dir, &entries, page, &msg, s);
                    }
                }
                Action::BackToList => {
                    let return_page = match view {
                        View::FileActions { return_page, .. }
                        | View::ImagePreview { return_page, .. }
                        | View::ConfirmDelete { return_page, .. } => return_page,
                        View::Browse { page } => page,
                    };
                    let msg;
                    (entries, msg) = load_dir_with_status(&current_dir);
                    let max_page = entries.len().saturating_sub(1) / ROWS_PER_PAGE;
                    let page = return_page.min(max_page);
                    view = View::Browse { page };
                    paint_browse(&mut w, &current_dir, &entries, page, &msg, s);
                }
                Action::BackToActions => {
                    if let View::ImagePreview {
                        ref entry,
                        return_page,
                    } = view
                    {
                        let entry = entry.clone();
                        paint_actions(&mut w, &entry, "", s);
                        view = View::FileActions { entry, return_page };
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "folio-files-test-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn formats_human_readable_sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(420), "420 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1 KB");
        assert_eq!(format_size(18 * 1024), "18 KB");
        assert_eq!(format_size(1024 * 1024 - 1), "1023 KB");
        assert_eq!(format_size(4_404_019), "4.2 MB");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.0 GB");
    }

    #[test]
    fn classifies_extension_badges() {
        assert_eq!(
            FileKind::classify(Path::new("/books/SciFi"), true).badge(),
            "DIR"
        );
        assert_eq!(
            FileKind::classify(Path::new("Dune.EPUB"), false).badge(),
            "EPUB"
        );
        assert_eq!(
            FileKind::classify(Path::new("manual.pdf"), false).badge(),
            "PDF"
        );
        assert_eq!(
            FileKind::classify(Path::new("issue01.CbZ"), false).badge(),
            "CBZ"
        );
        assert_eq!(
            FileKind::classify(Path::new("story.txt"), false).badge(),
            "TXT"
        );
        assert_eq!(
            FileKind::classify(Path::new("journal.MD"), false).badge(),
            "MD"
        );
        assert_eq!(
            FileKind::classify(Path::new("cover.png"), false).badge(),
            "IMG"
        );
        assert_eq!(
            FileKind::classify(Path::new("photo.JPEG"), false).badge(),
            "IMG"
        );
        assert_eq!(
            FileKind::classify(Path::new("archive.tar.gz"), false).badge(),
            "FILE"
        );
        assert_eq!(
            FileKind::classify(Path::new("README"), false).badge(),
            "FILE"
        );
    }

    #[test]
    fn sorts_directories_first_case_insensitively() {
        let mut items = vec![
            FileEntry {
                path: PathBuf::from("/tmp/zeta.epub"),
                name: "zeta.epub".into(),
                is_dir: false,
                kind: FileKind::Epub,
                size: 100,
            },
            FileEntry {
                path: PathBuf::from("/tmp/Beta"),
                name: "Beta".into(),
                is_dir: true,
                kind: FileKind::Dir,
                size: 0,
            },
            FileEntry {
                path: PathBuf::from("/tmp/Alpha.txt"),
                name: "Alpha.txt".into(),
                is_dir: false,
                kind: FileKind::Txt,
                size: 50,
            },
            FileEntry {
                path: PathBuf::from("/tmp/alpha"),
                name: "alpha".into(),
                is_dir: true,
                kind: FileKind::Dir,
                size: 0,
            },
            FileEntry {
                path: PathBuf::from("/tmp/middle.md"),
                name: "middle.md".into(),
                is_dir: false,
                kind: FileKind::Md,
                size: 12,
            },
        ];

        sort_entries(&mut items);
        let names: Vec<&str> = items.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["alpha", "Beta", "Alpha.txt", "middle.md", "zeta.epub"]
        );
    }

    #[test]
    fn generates_safe_non_overwriting_destination_filenames() {
        let dir = temp_dir("safe-dest");
        assert_eq!(safe_dest_path(&dir, "Dune.epub"), dir.join("Dune.epub"));

        fs::write(dir.join("Dune.epub"), "v1").unwrap();
        assert_eq!(safe_dest_path(&dir, "Dune.epub"), dir.join("Dune (1).epub"));

        fs::write(dir.join("Dune (1).epub"), "v2").unwrap();
        assert_eq!(safe_dest_path(&dir, "Dune.epub"), dir.join("Dune (2).epub"));

        fs::write(dir.join("README"), "v1").unwrap();
        assert_eq!(safe_dest_path(&dir, "README"), dir.join("README (1)"));

        let src_dir = temp_dir("copy-src");
        let src_file = src_dir.join("Dune.epub");
        fs::write(&src_file, "book-payload").unwrap();
        let copied = copy_file_safely(&src_file, &dir).unwrap();
        assert_eq!(copied, dir.join("Dune (2).epub"));
        assert_eq!(fs::read_to_string(&copied).unwrap(), "book-payload");
        assert_eq!(fs::read_to_string(dir.join("Dune.epub")).unwrap(), "v1");

        let _ = fs::remove_dir_all(&src_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn protects_read_only_kindle_docs_and_system_dirs() {
        assert!(is_protected_raw(Path::new("/mnt/kindle-docs/Book.epub")));
        assert!(is_protected_raw(Path::new("/etc/passwd")));
        assert!(is_protected_raw(Path::new("/usr/bin/folio-files")));
        assert!(is_protected_raw(Path::new("/")));
        assert!(!is_protected_raw(Path::new(
            "/mnt/kindle-docs-extra/Book.epub"
        )));
        assert!(!is_protected_raw(Path::new("/mnt/kindle-books/Dune.epub")));
        assert!(!is_protected_raw(Path::new("/mnt/kindle-notes/Note_1.md")));
        assert!(!is_protected_raw(Path::new(
            "/mnt/kindle-downloads/article.pdf"
        )));
        assert!(!is_protected_raw(Path::new("/root/Downloads/photo.png")));
    }
}
