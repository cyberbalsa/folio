//! Reflowed EPUB (via sandboxed offline NetSurf), plain text, CBZ comic, and PDF reader for e-paper.
//! Keeps only a single EPUB spine chapter, CBZ image page, or PDF render in memory.
mod dict;
mod epub_layout;
mod model;
mod netsurf_epub;
mod pdf;

use anyhow::{Context, Result, ensure};
use dict::{DictResult, StarDict};
use epub::doc::{EpubDoc, NavPoint};
use epub_layout::{
    InlineStyle, LineKind, TypesetLine, blocks_to_plain_text, parse_plain_text, parse_xhtml,
    typeset_blocks,
};
use fltk::{
    app,
    button::Button,
    draw,
    enums::{Align, CallbackTrigger, Color, ColorDepth, Event, Font, FrameType, Key},
    frame::Frame,
    image::{JpegImage, PngImage, RgbImage},
    input::Input,
    prelude::*,
    window::Window,
};
use folio_core as paths;
use folio_protocol::{Command, send};
use model::{
    APP_HEIGHT, BookFormat, Bookmark, CanvasGesture, FULLSCREEN_STATUS_H, FontFamily, Layout,
    LineSpacing, MAX_FONT_SIZE, MAX_SEARCH_RESULTS, MIN_FONT_SIZE, Margin, ReaderPrefs,
    ReadingPace, SCREEN_W, SearchMatch, SortMode, StatusInfo, TextAlign, TocEntry, bookmarks_path,
    classify_gesture, format_bookmarks, is_cbz_image_entry, make_snippet, natural_cmp,
    parse_bookmarks, parse_progress_percent, reading_percent, search_text_matches,
    sort_library_paths, step_brightness,
};
use netsurf_epub::{
    DEFAULT_CACHE_DIR, DEFAULT_EPUB_DIR, DirtyRect, EngineEvent, EpubNetSurfEngine, RawFrame,
    engine_available, file_url_to_path, hash_grayscale_frame, ignore_sigpipe,
    prefs_to_zoom_percent, unpack_epub_safe, wipe_dir_safe, write_reader_css,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    f64::consts::{FRAC_PI_2, TAU},
    fs,
    io::{BufReader, Read},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    rc::Rc,
    thread,
    time::Instant,
};

const BOOKS_PER_PAGE: usize = 6;
const TOC_PER_PAGE: usize = 8;
const BOOKMARKS_PER_PAGE: usize = 6;
const SEARCH_PER_PAGE: usize = 5;
const DICT_MAX_RESULTS: usize = 8;
const SECTION_LIMIT: u64 = 4 * 1024 * 1024;
const IMAGE_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadingAction {
    Previous,
    Next,
}

#[derive(Clone)]
enum Action {
    Library,
    Browse(usize),
    ToggleSort,
    Open(PathBuf),
    Read(ReadingAction),
    PrevChapter,
    NextChapter,
    StepPages(i32),
    JumpPercent(u8),
    ToggleFullscreen,
    ToggleLayoutBar,
    CleanScreen,
    FontDelta(i32),
    SetMargin(Margin),
    SetSpacing(LineSpacing),
    SetFontFamily(FontFamily),
    SetAlign(TextAlign),
    SetNightMode(bool),
    TogglePdfCrop,
    BrightnessDelta(i8),
    ClearFlash(u64),
    ToggleBookmark,
    OpenToc(usize),
    JumpToc(usize),
    OpenBookmarks(usize),
    JumpBookmark(usize),
    DeleteBookmark(usize),
    OpenGoTo,
    OpenSearch,
    RunSearch(String),
    SearchPage(usize),
    JumpSearch(usize),
    OpenDict,
    RunDict(String),
    DictPage(usize),
    ToggleKeys,
    ReturnReading,
    Resize,
    EpubDragScroll(i32),
    EpubCenterTap { x: i32, y: i32 },
    EpubCenterTapFinish(u64),
    EpubScrollCheck(u64),
    EpubRestartEngine,
    EpubEngineEvent { generation: u64, event: EngineEvent },
    EpubEngineDisconnected { generation: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Library { start: usize, sort: SortMode },
    Reading { show_layout_bar: bool },
    Toc { page: usize },
    Bookmarks { page: usize },
    GoTo,
    Search { page: usize },
    Dict { page: usize },
}

#[derive(Default)]
struct SearchState {
    query: String,
    results: Vec<SearchMatch>,
    ran: bool,
}

#[derive(Default)]
struct DictState {
    dicts: Vec<StarDict>,
    scanned: bool,
    query: String,
    results: Vec<DictResult>,
    ran: bool,
    error: Option<String>,
}

#[derive(Clone)]
struct BookMeta {
    title: String,
    author: Option<String>,
    format: BookFormat,
}

#[derive(Clone, Copy)]
struct FontQuad {
    regular: Font,
    bold: Font,
    italic: Font,
    bold_italic: Font,
    mono: Font,
}

fn find_system_font(candidates: &[&str]) -> Option<Font> {
    let loaded = app::fonts();
    for target in candidates {
        if let Some(exact) = loaded.iter().find(|f| f.eq_ignore_ascii_case(target)) {
            return Some(Font::by_name(exact));
        }
    }
    None
}

fn resolve_fonts(family: FontFamily) -> FontQuad {
    match family {
        FontFamily::Web => {
            if let Some(reg) = find_system_font(&["Liberation Sans"]) {
                let bold = find_system_font(&["Liberation Sans Bold", "Liberation Sans bold"])
                    .unwrap_or(Font::HelveticaBold);
                let italic =
                    find_system_font(&["Liberation Sans Italic", "Liberation Sans italic"])
                        .unwrap_or(Font::HelveticaItalic);
                let bold_italic = find_system_font(&[
                    "Liberation Sans Bold Italic",
                    "Liberation Sans bold italic",
                ])
                .unwrap_or(Font::HelveticaBoldItalic);
                FontQuad {
                    regular: reg,
                    bold,
                    italic,
                    bold_italic,
                    mono: Font::Courier,
                }
            } else {
                FontQuad {
                    regular: Font::Helvetica,
                    bold: Font::HelveticaBold,
                    italic: Font::HelveticaItalic,
                    bold_italic: Font::HelveticaBoldItalic,
                    mono: Font::Courier,
                }
            }
        }
        FontFamily::Sans => FontQuad {
            regular: Font::Helvetica,
            bold: Font::HelveticaBold,
            italic: Font::HelveticaItalic,
            bold_italic: Font::HelveticaBoldItalic,
            mono: Font::Courier,
        },
        FontFamily::Dyslexic => {
            if let Some(reg) = find_system_font(&["OpenDyslexic", "OpenDyslexic Regular"]) {
                let bold = find_system_font(&["OpenDyslexic Bold", "OpenDyslexic bold"])
                    .unwrap_or(Font::HelveticaBold);
                let italic = find_system_font(&["OpenDyslexic Italic", "OpenDyslexic italic"])
                    .unwrap_or(Font::HelveticaItalic);
                let bold_italic =
                    find_system_font(&["OpenDyslexic Bold Italic", "OpenDyslexic bold italic"])
                        .unwrap_or(Font::HelveticaBoldItalic);
                FontQuad {
                    regular: reg,
                    bold,
                    italic,
                    bold_italic,
                    mono: Font::Courier,
                }
            } else {
                FontQuad {
                    regular: Font::Helvetica,
                    bold: Font::HelveticaBold,
                    italic: Font::HelveticaItalic,
                    bold_italic: Font::HelveticaBoldItalic,
                    mono: Font::Courier,
                }
            }
        }
        FontFamily::Mono => FontQuad {
            regular: Font::Courier,
            bold: Font::CourierBold,
            italic: Font::CourierItalic,
            bold_italic: Font::CourierBoldItalic,
            mono: Font::Courier,
        },
        FontFamily::Serif => {
            if let Some(reg) = find_system_font(&["Liberation Serif"]) {
                let bold = find_system_font(&["Liberation Serif Bold", "Liberation Serif bold"])
                    .unwrap_or(Font::TimesBold);
                let italic =
                    find_system_font(&["Liberation Serif Italic", "Liberation Serif italic"])
                        .unwrap_or(Font::TimesItalic);
                let bold_italic = find_system_font(&[
                    "Liberation Serif Bold Italic",
                    "Liberation Serif bold italic",
                ])
                .unwrap_or(Font::TimesBoldItalic);
                FontQuad {
                    regular: reg,
                    bold,
                    italic,
                    bold_italic,
                    mono: Font::Courier,
                }
            } else {
                FontQuad {
                    regular: Font::Times,
                    bold: Font::TimesBold,
                    italic: Font::TimesItalic,
                    bold_italic: Font::TimesBoldItalic,
                    mono: Font::Courier,
                }
            }
        }
    }
}

fn font_for_style(quad: FontQuad, style: InlineStyle) -> Font {
    if style.code {
        quad.mono
    } else if style.bold && style.italic {
        quad.bold_italic
    } else if style.bold {
        quad.bold
    } else if style.italic {
        quad.italic
    } else {
        quad.regular
    }
}

#[derive(Clone, Copy)]
enum ImageKind {
    Jpeg,
    Png,
}

struct CbzPage {
    bytes: Vec<u8>,
    kind: ImageKind,
    name: String,
}

enum RenderedImage {
    Jpeg(JpegImage),
    Png(PngImage),
    Rgb(RgbImage),
}

impl RenderedImage {
    fn decode(bytes: &[u8], kind: ImageKind) -> Result<Self> {
        match kind {
            ImageKind::Jpeg => Ok(Self::Jpeg(
                JpegImage::from_data(bytes).context("Failed to decode JPEG page")?,
            )),
            ImageKind::Png => Ok(Self::Png(
                PngImage::from_data(bytes).context("Failed to decode PNG page")?,
            )),
        }
    }

    fn decode_pdf(bytes: &[u8], auto_crop: bool) -> Result<Self> {
        let png = PngImage::from_data(bytes).context("Failed to decode PDF PNG page")?;
        if auto_crop {
            let w = png.w().max(0) as usize;
            let h = png.h().max(0) as usize;
            let depth = png.depth();
            let ch = depth as usize;
            let raw = png.to_rgb_data();
            if let Some(rect) = pdf::compute_content_bbox(
                &raw,
                w,
                h,
                ch,
                pdf::AUTO_CROP_THRESHOLD,
                pdf::AUTO_CROP_PAD_PX,
            ) {
                let cropped = pdf::crop_pixel_buffer(&raw, w, h, ch, rect);
                if let Ok(rgb) = RgbImage::new(&cropped, rect.w as i32, rect.h as i32, depth) {
                    return Ok(Self::Rgb(rgb));
                }
            }
        }
        Ok(Self::Png(png))
    }

    fn scale(&mut self, w: i32, h: i32) {
        match self {
            Self::Jpeg(img) => img.scale(w, h, true, true),
            Self::Png(img) => img.scale(w, h, true, true),
            Self::Rgb(img) => img.scale(w, h, true, true),
        }
    }

    fn size(&self) -> (i32, i32) {
        match self {
            Self::Jpeg(img) => (img.w(), img.h()),
            Self::Png(img) => (img.w(), img.h()),
            Self::Rgb(img) => (img.w(), img.h()),
        }
    }

    fn draw(&mut self, x: i32, y: i32, w: i32, h: i32) {
        match self {
            Self::Jpeg(img) => img.draw(x, y, w, h),
            Self::Png(img) => img.draw(x, y, w, h),
            Self::Rgb(img) => img.draw(x, y, w, h),
        }
    }
}

type Publication = EpubDoc<BufReader<fs::File>>;

enum Source {
    Text(String),
    Epub(Box<Publication>),
    Cbz {
        archive: Box<zip::ZipArchive<fs::File>>,
        entries: Vec<String>,
    },
    Pdf {
        total_pages: usize,
    },
}

struct Book {
    path: PathBuf,
    title: String,
    author: Option<String>,
    src: Source,
    toc: Vec<TocEntry>,
    bookmarks: Vec<Bookmark>,
    chapter: usize,
    // Line anchor for text/EPUB, or 0-based page index for CBZ/PDF.
    anchor: usize,
    prefs: ReaderPrefs,
    lines: Vec<TypesetLine>,
    cbz_page: Option<CbzPage>,
    pdf_page: Option<Vec<u8>>,
    pace: ReadingPace,
}

fn nav_chapter(doc: &Publication, content: &Path) -> Option<usize> {
    if let Some(ch) = doc.resource_uri_to_chapter(&content.to_path_buf()) {
        return Some(ch);
    }
    let raw = content.to_string_lossy();
    let stripped = raw.split('#').next().unwrap_or(&raw);
    let stripped_path = PathBuf::from(stripped);
    if let Some(ch) = doc.resource_uri_to_chapter(&stripped_path) {
        return Some(ch);
    }
    for (id, res) in &doc.resources {
        if res.path.ends_with(&stripped_path)
            && let Some(ch) = doc.resource_id_to_chapter(id)
        {
            return Some(ch);
        }
    }
    None
}

fn flatten_nav(doc: &Publication, points: &[NavPoint], depth: usize, out: &mut Vec<TocEntry>) {
    let total = doc.get_num_chapters();
    for np in points {
        if let Some(ch) = nav_chapter(doc, &np.content)
            && ch < total
        {
            let label = np.label.split_whitespace().collect::<Vec<_>>().join(" ");
            let label = if label.is_empty() {
                format!("Section {}", ch + 1)
            } else {
                label
            };
            out.push(TocEntry {
                label,
                chapter: ch,
                anchor: 0,
                depth,
            });
        }
        if !np.children.is_empty() {
            flatten_nav(doc, &np.children, depth + 1, out);
        }
    }
}

fn extract_epub_toc(doc: &Publication) -> Vec<TocEntry> {
    let mut out = Vec::new();
    flatten_nav(doc, &doc.toc, 0, &mut out);
    if out.is_empty() {
        for ch in 0..doc.get_num_chapters() {
            out.push(TocEntry {
                label: format!("Section {}", ch + 1),
                chapter: ch,
                anchor: 0,
                depth: 0,
            });
        }
    }
    out
}

fn build_pdf_toc(total_pages: usize) -> Vec<TocEntry> {
    let step = if total_pages <= 32 { 1 } else { 10 };
    let mut toc = Vec::new();
    let mut idx = 0usize;
    while idx < total_pages {
        toc.push(TocEntry {
            label: format!("Page {}", idx + 1),
            chapter: 0,
            anchor: idx,
            depth: 0,
        });
        idx += step;
    }
    if total_pages > 1 && toc.last().is_some_and(|e| e.anchor + 1 < total_pages) {
        toc.push(TocEntry {
            label: format!("Page {total_pages}"),
            chapter: 0,
            anchor: total_pages - 1,
            depth: 0,
        });
    }
    toc
}

fn entry_basename(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

fn inspect_meta(path: &Path) -> BookMeta {
    let format = BookFormat::from_path(path);
    if format == BookFormat::Epub
        && let Ok(doc) = Publication::new(path)
    {
        let title = doc
            .mdata("title")
            .map(|m| m.value.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| paths::title(path));
        let author = doc
            .mdata("creator")
            .map(|m| m.value.trim().to_owned())
            .filter(|s| !s.is_empty());
        return BookMeta {
            title,
            author,
            format,
        };
    }
    BookMeta {
        title: paths::title(path),
        author: None,
        format,
    }
}

impl Book {
    fn open(path: PathBuf) -> Result<Self> {
        let saved = fs::read_to_string(paths::progress(&path)).unwrap_or_default();
        let mut p = saved
            .split_whitespace()
            .filter_map(|s| s.parse::<usize>().ok());
        let saved_chapter = p.next().unwrap_or(0);
        let saved_page = p.next().unwrap_or(0);
        let saved_size = p.next().map(|s| s as i32);
        let saved_anchor = p.next();

        let prefs = ReaderPrefs::load().unwrap_or_else(|| ReaderPrefs {
            font_size: saved_size
                .unwrap_or(ReaderPrefs::default().font_size)
                .clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
            ..ReaderPrefs::default()
        });

        let format = BookFormat::from_path(&path);
        let (title, author, src, toc) = match format {
            BookFormat::Epub => {
                let doc = Publication::new(&path)?;
                let title = doc
                    .mdata("title")
                    .map(|m| m.value.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| paths::title(&path));
                let author = doc
                    .mdata("creator")
                    .map(|m| m.value.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let toc = extract_epub_toc(&doc);
                (title, author, Source::Epub(Box::new(doc)), toc)
            }
            BookFormat::Cbz => {
                let file = fs::File::open(&path)?;
                let archive = zip::ZipArchive::new(file)?;
                let mut entries: Vec<String> = archive
                    .file_names()
                    .filter_map(Result::ok)
                    .filter(|name| is_cbz_image_entry(name))
                    .map(|name| name.into_owned())
                    .collect();
                entries.sort_by(|a, b| natural_cmp(a, b));
                ensure!(
                    !entries.is_empty(),
                    "CBZ archive contains no JPEG or PNG pages"
                );
                let toc = entries
                    .iter()
                    .enumerate()
                    .map(|(i, name)| TocEntry {
                        label: format!("Page {} · {}", i + 1, entry_basename(name)),
                        chapter: 0,
                        anchor: i,
                        depth: 0,
                    })
                    .collect();
                (
                    paths::title(&path),
                    None,
                    Source::Cbz {
                        archive: Box::new(archive),
                        entries,
                    },
                    toc,
                )
            }
            BookFormat::Pdf => {
                let total_pages = pdf::page_count(&path)?;
                let toc = build_pdf_toc(total_pages);
                (paths::title(&path), None, Source::Pdf { total_pages }, toc)
            }
            BookFormat::Txt => {
                let f = fs::File::open(&path)?;
                ensure!(
                    f.metadata()?.len() <= SECTION_LIMIT,
                    "Plain text limit is 4 MiB"
                );
                let mut s = String::new();
                f.take(SECTION_LIMIT).read_to_string(&mut s)?;
                let toc = vec![TocEntry {
                    label: "Beginning".to_owned(),
                    chapter: 0,
                    anchor: 0,
                    depth: 0,
                }];
                (paths::title(&path), None, Source::Text(s), toc)
            }
        };

        let is_fixed = matches!(src, Source::Cbz { .. } | Source::Pdf { .. });
        let normal = Layout::new(APP_HEIGHT, false);
        let anchor = if is_fixed {
            saved_anchor.unwrap_or(saved_page)
        } else {
            saved_anchor.unwrap_or_else(|| saved_page.saturating_mul(normal.rows(prefs)))
        };
        let bookmarks = fs::read_to_string(bookmarks_path(&path))
            .map(|raw| parse_bookmarks(&raw))
            .unwrap_or_default();

        let mut pace = ReadingPace::new();
        pace.reset_clock(Instant::now());

        let mut b = Self {
            path,
            title,
            author,
            src,
            toc,
            bookmarks,
            chapter: if is_fixed { 0 } else { saved_chapter },
            anchor,
            prefs,
            lines: Vec::new(),
            cbz_page: None,
            pdf_page: None,
            pace,
        };
        b.chapter = b.chapter.min(b.chapters().saturating_sub(1));
        b.load()?;
        Ok(b)
    }

    fn is_epub(&self) -> bool {
        matches!(self.src, Source::Epub(_))
    }

    fn is_cbz(&self) -> bool {
        matches!(self.src, Source::Cbz { .. })
    }

    fn is_pdf(&self) -> bool {
        matches!(self.src, Source::Pdf { .. })
    }

    fn is_fixed_page(&self) -> bool {
        self.is_cbz() || self.is_pdf()
    }

    fn chapter_rel_path(&self, ch: usize) -> Option<PathBuf> {
        let Source::Epub(doc) = &self.src else {
            return None;
        };
        let spine_item = doc.spine.get(ch)?;
        doc.resources.get(&spine_item.idref).map(|r| r.path.clone())
    }

    fn chapter_for_unpacked_path(&self, epub_dir: &Path, path: &Path) -> Option<usize> {
        let rel = path.strip_prefix(epub_dir).ok()?;
        let Source::Epub(doc) = &self.src else {
            return None;
        };
        for (idx, item) in doc.spine.iter().enumerate() {
            if let Some(res) = doc.resources.get(&item.idref)
                && res.path == rel
            {
                return Some(idx);
            }
        }
        None
    }

    fn supports_search(&self) -> bool {
        !self.is_fixed_page()
    }

    fn chapters(&self) -> usize {
        match &self.src {
            Source::Text(_) | Source::Cbz { .. } | Source::Pdf { .. } => 1,
            Source::Epub(doc) => doc.get_num_chapters().max(1),
        }
    }

    fn page(&self, layout: Layout) -> usize {
        if self.is_fixed_page() {
            self.anchor
        } else {
            self.anchor / layout.rows(self.prefs)
        }
    }

    fn pages(&self, layout: Layout) -> usize {
        match &self.src {
            Source::Cbz { entries, .. } => entries.len().max(1),
            Source::Pdf { total_pages } => (*total_pages).max(1),
            Source::Text(_) | Source::Epub(_) => {
                self.lines.len().div_ceil(layout.rows(self.prefs)).max(1)
            }
        }
    }

    fn percent(&self, layout: Layout) -> u8 {
        reading_percent(
            self.chapter,
            self.chapters(),
            self.page(layout),
            self.pages(layout),
        )
    }

    fn remaining_book_pages(&self, layout: Layout) -> usize {
        let cur_page = self.page(layout) + 1;
        let cur_total = self.pages(layout);
        let rem_ch = cur_total.saturating_sub(cur_page);
        let rem_chapters = self.chapters().saturating_sub(self.chapter + 1);
        rem_ch.saturating_add(rem_chapters.saturating_mul(cur_total.max(1)))
    }

    fn chapter_title_for(&self, ch: usize) -> String {
        match &self.src {
            Source::Epub(_) => self
                .toc
                .iter()
                .rev()
                .find(|entry| entry.chapter <= ch)
                .map(|entry| make_snippet(&entry.label, 30))
                .unwrap_or_else(|| format!("Section {}", ch + 1)),
            _ => make_snippet(&self.title, 30),
        }
    }

    fn chapter_label(&self, layout: Layout) -> String {
        match &self.src {
            Source::Cbz { .. } => self
                .cbz_page
                .as_ref()
                .map(|p| make_snippet(entry_basename(&p.name), 26))
                .unwrap_or_else(|| format!("Page {}", self.page(layout) + 1)),
            Source::Pdf { .. } => make_snippet(&self.title, 28),
            Source::Text(_) => make_snippet(&self.title, 30),
            Source::Epub(_) => self
                .toc
                .iter()
                .rev()
                .find(|entry| entry.chapter <= self.chapter)
                .map(|entry| make_snippet(&entry.label, 30))
                .unwrap_or_else(|| format!("Section {} of {}", self.chapter + 1, self.chapters())),
        }
    }

    fn load(&mut self) -> Result<()> {
        match &mut self.src {
            Source::Cbz { archive, entries } => {
                self.anchor = self.anchor.min(entries.len().saturating_sub(1));
                let name = entries[self.anchor].clone();
                let entry = archive
                    .by_name(&name)
                    .with_context(|| format!("Cannot open comic page {name}"))?;
                ensure!(
                    entry.size() <= IMAGE_LIMIT,
                    "Comic page image exceeds 16 MiB limit"
                );
                let mut bytes = Vec::with_capacity(entry.size().min(IMAGE_LIMIT) as usize);
                entry.take(IMAGE_LIMIT + 1).read_to_end(&mut bytes)?;
                ensure!(
                    bytes.len() <= IMAGE_LIMIT as usize,
                    "Comic page image exceeds 16 MiB limit"
                );
                let kind = if name.to_ascii_lowercase().ends_with(".png") {
                    ImageKind::Png
                } else {
                    ImageKind::Jpeg
                };
                self.cbz_page = Some(CbzPage { bytes, kind, name });
                self.pdf_page = None;
                return Ok(());
            }
            Source::Pdf { total_pages } => {
                self.anchor = self.anchor.min(total_pages.saturating_sub(1));
                let png = pdf::render_page_png(&self.path, self.anchor)?;
                self.pdf_page = Some(png);
                self.cbz_page = None;
                return Ok(());
            }
            _ => {}
        }

        let blocks = match &mut self.src {
            Source::Text(t) => parse_plain_text(t),
            Source::Epub(d) => {
                ensure!(d.set_current_chapter(self.chapter), "Chapter missing");
                let (bytes, _) = d.get_current().context("Cannot open EPUB chapter")?;
                ensure!(bytes.len() <= SECTION_LIMIT as usize, "Chapter too large");
                let html = String::from_utf8_lossy(&bytes);
                parse_xhtml(&html)
            }
            Source::Cbz { .. } | Source::Pdf { .. } => unreachable!(),
        };

        let quad = resolve_fonts(self.prefs.font_family);
        self.lines = typeset_blocks(&blocks, self.prefs, |text, style, size| {
            draw::set_font(font_for_style(quad, style), size);
            draw::width(text)
        });
        self.anchor = self.anchor.min(self.lines.len().saturating_sub(1));
        Ok(())
    }

    fn step_one(&mut self, action: ReadingAction, layout: Layout) -> Result<bool> {
        if self.is_fixed_page() {
            let total = self.pages(layout);
            match action {
                ReadingAction::Next if self.anchor + 1 < total => {
                    self.anchor += 1;
                    self.load()?;
                    return Ok(true);
                }
                ReadingAction::Previous if self.anchor > 0 => {
                    self.anchor -= 1;
                    self.load()?;
                    return Ok(true);
                }
                _ => return Ok(false),
            }
        }

        let page = self.page(layout);
        let rows = layout.rows(self.prefs);
        match action {
            ReadingAction::Next if page + 1 < self.pages(layout) => {
                self.anchor = (page + 1) * rows;
            }
            ReadingAction::Previous if page > 0 => {
                self.anchor = (page - 1) * rows;
            }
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
            ReadingAction::Next | ReadingAction::Previous => return Ok(false),
        }
        Ok(true)
    }

    fn step(&mut self, action: ReadingAction, layout: Layout) -> Result<()> {
        if self.step_one(action, layout)? {
            self.pace.record_turn(Instant::now());
            self.save(layout)?;
        }
        Ok(())
    }

    fn step_pages(&mut self, delta: i32, layout: Layout) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        if self.is_fixed_page() {
            let total = self.pages(layout);
            let target = (self.anchor as isize + delta as isize)
                .clamp(0, total.saturating_sub(1) as isize) as usize;
            if target != self.anchor {
                self.anchor = target;
                self.load()?;
                self.pace.reset_clock(Instant::now());
                self.save(layout)?;
            }
            return Ok(());
        }
        let action = if delta > 0 {
            ReadingAction::Next
        } else {
            ReadingAction::Previous
        };
        let mut moved = false;
        for _ in 0..delta.unsigned_abs() {
            if !self.step_one(action, layout)? {
                break;
            }
            moved = true;
        }
        if moved {
            self.pace.reset_clock(Instant::now());
            self.save(layout)?;
        }
        Ok(())
    }

    fn jump_percent(&mut self, pct: u8, layout: Layout) -> Result<()> {
        let pct = pct.min(100);
        if self.is_fixed_page() {
            let last = self.pages(layout).saturating_sub(1);
            let target = ((last * usize::from(pct) + 50) / 100).min(last);
            self.anchor = target;
            self.load()?;
        } else {
            let total_ch = self.chapters();
            let rows = layout.rows(self.prefs);
            if pct == 0 {
                self.chapter = 0;
                self.anchor = 0;
                self.load()?;
            } else if pct >= 100 {
                self.chapter = total_ch - 1;
                self.load()?;
                self.anchor = self.pages(layout).saturating_sub(1) * rows;
            } else {
                let pos = (f64::from(pct) / 100.0) * total_ch as f64;
                let ch = (pos.floor() as usize).min(total_ch - 1);
                let frac = pos - ch as f64;
                self.chapter = ch;
                self.load()?;
                let target_line = ((frac * self.lines.len() as f64).floor() as usize)
                    .min(self.lines.len().saturating_sub(1));
                self.anchor = (target_line / rows) * rows;
            }
        }
        self.pace.reset_clock(Instant::now());
        self.save(layout)
    }

    fn search(&mut self, query: &str) -> Vec<SearchMatch> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        if let Source::Text(t) = &self.src {
            let plain = blocks_to_plain_text(&parse_plain_text(t));
            return search_text_matches(0, &self.title, &plain, trimmed, MAX_SEARCH_RESULTS);
        }
        if !matches!(self.src, Source::Epub(_)) {
            return Vec::new();
        }
        let total_ch = self.chapters();
        let saved_ch = self.chapter;
        let mut results = Vec::new();
        for ch in 0..total_ch {
            if results.len() >= MAX_SEARCH_RESULTS {
                break;
            }
            let ch_title = self.chapter_title_for(ch);
            let bytes_opt = if let Source::Epub(doc) = &mut self.src {
                if doc.set_current_chapter(ch) {
                    doc.get_current()
                        .map(|(b, _)| b)
                        .filter(|b| b.len() <= SECTION_LIMIT as usize)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(bytes) = bytes_opt {
                let html = String::from_utf8_lossy(&bytes);
                let blocks = parse_xhtml(&html);
                let plain = blocks_to_plain_text(&blocks);
                let remaining = MAX_SEARCH_RESULTS - results.len();
                results.extend(search_text_matches(
                    ch, &ch_title, &plain, trimmed, remaining,
                ));
            }
        }
        if let Source::Epub(doc) = &mut self.src {
            let _ = doc.set_current_chapter(saved_ch);
        }
        results
    }

    fn jump_search(&mut self, m: &SearchMatch, layout: Layout) -> Result<()> {
        self.chapter = m.chapter.min(self.chapters().saturating_sub(1));
        self.load()?;
        let line_idx = self
            .lines
            .iter()
            .rposition(|l| l.char_offset <= m.char_offset)
            .unwrap_or(0);
        let rows = layout.rows(self.prefs);
        self.anchor = (line_idx / rows) * rows;
        self.pace.reset_clock(Instant::now());
        self.save(layout)
    }

    fn update_prefs(&mut self, new_prefs: ReaderPrefs, layout: Layout) -> Result<()> {
        if new_prefs == self.prefs {
            return Ok(());
        }
        let font_changed = new_prefs.font_family != self.prefs.font_family;
        let reflow = !self.is_fixed_page()
            && (new_prefs.font_size != self.prefs.font_size
                || new_prefs.margin != self.prefs.margin
                || font_changed
                || new_prefs.alignment != self.prefs.alignment);
        let old_len = self.lines.len();
        let ratio = if old_len > 0 {
            self.anchor as f64 / old_len as f64
        } else {
            0.0
        };
        self.prefs = new_prefs;
        if reflow {
            self.load()?;
            self.anchor = ((ratio * self.lines.len() as f64).round() as usize)
                .min(self.lines.len().saturating_sub(1));
        }
        if font_changed {
            let _ = self.prefs.font_family.save_global();
        }
        self.prefs.save()?;
        self.save(layout)
    }

    fn is_page_bookmarked(&self, layout: Layout) -> bool {
        if self.is_fixed_page() {
            return self
                .bookmarks
                .iter()
                .any(|bm| bm.chapter == 0 && bm.anchor == self.anchor);
        }
        let rows = layout.rows(self.prefs);
        let start = self.page(layout) * rows;
        let end = start + rows;
        self.bookmarks
            .iter()
            .any(|bm| bm.chapter == self.chapter && bm.anchor >= start && bm.anchor < end)
    }

    fn toggle_bookmark(&mut self, layout: Layout) -> Result<()> {
        if self.is_fixed_page() {
            if self.is_page_bookmarked(layout) {
                let anchor = self.anchor;
                self.bookmarks
                    .retain(|bm| !(bm.chapter == 0 && bm.anchor == anchor));
            } else {
                let snippet = if let Some(p) = &self.cbz_page {
                    make_snippet(entry_basename(&p.name), 64)
                } else {
                    format!("Page {}", self.anchor + 1)
                };
                self.bookmarks.push(Bookmark {
                    chapter: 0,
                    page: self.anchor,
                    anchor: self.anchor,
                    snippet,
                });
            }
        } else {
            let rows = layout.rows(self.prefs);
            let page = self.page(layout);
            let start = page * rows;
            let end = start + rows;
            if self.is_page_bookmarked(layout) {
                let chapter = self.chapter;
                self.bookmarks
                    .retain(|bm| !(bm.chapter == chapter && bm.anchor >= start && bm.anchor < end));
            } else {
                let snippet_src = self
                    .lines
                    .iter()
                    .skip(start)
                    .take(rows)
                    .find(|l| !l.plain_text.trim().is_empty())
                    .map(|l| l.plain_text.as_str())
                    .unwrap_or("Bookmarked passage");
                self.bookmarks.push(Bookmark {
                    chapter: self.chapter,
                    page,
                    anchor: start,
                    snippet: make_snippet(snippet_src, 64),
                });
            }
        }
        self.bookmarks.sort_by_key(|bm| (bm.chapter, bm.anchor));
        self.save_bookmarks()
    }

    fn delete_bookmark(&mut self, index: usize) -> Result<()> {
        if index < self.bookmarks.len() {
            self.bookmarks.remove(index);
            self.save_bookmarks()?;
        }
        Ok(())
    }

    fn save_bookmarks(&self) -> Result<()> {
        paths::write_state(
            &bookmarks_path(&self.path),
            &format_bookmarks(&self.bookmarks),
        )
    }

    fn jump_toc(&mut self, index: usize, layout: Layout) -> Result<()> {
        let Some(entry) = self.toc.get(index).cloned() else {
            return Ok(());
        };
        if self.is_fixed_page() {
            self.anchor = entry.anchor.min(self.pages(layout).saturating_sub(1));
            self.load()?;
        } else {
            self.chapter = entry.chapter.min(self.chapters().saturating_sub(1));
            self.anchor = entry.anchor;
            self.load()?;
        }
        self.pace.reset_clock(Instant::now());
        self.save(layout)
    }

    fn jump_bookmark(&mut self, index: usize, layout: Layout) -> Result<()> {
        let Some(bm) = self.bookmarks.get(index).cloned() else {
            return Ok(());
        };
        if self.is_fixed_page() {
            self.anchor = bm.anchor.min(self.pages(layout).saturating_sub(1));
            self.load()?;
        } else {
            self.chapter = bm.chapter.min(self.chapters().saturating_sub(1));
            self.load()?;
            let rows = layout.rows(self.prefs);
            let target = if bm.anchor > 0 || bm.page == 0 {
                bm.anchor
            } else {
                bm.page.saturating_mul(rows)
            };
            self.anchor = target.min(self.lines.len().saturating_sub(1));
        }
        self.pace.reset_clock(Instant::now());
        self.save(layout)
    }

    fn save(&self, layout: Layout) -> Result<()> {
        let page = self.page(Layout::new(APP_HEIGHT, false));
        let pct = self.percent(layout);
        paths::write_state(
            &paths::progress(&self.path),
            &format!(
                "{} {page} {} {} {pct}",
                self.chapter, self.prefs.font_size, self.anchor
            ),
        )
    }
}

struct EpubRenderState {
    gray_buf: Vec<u8>,
    view_w: usize,
    view_h: usize,
    has_frame: bool,
    loading: bool,
    night_mode: bool,
    engine_dead: bool,
    dead_reason: String,
}

impl EpubRenderState {
    fn new(w: usize, h: usize, night_mode: bool) -> Self {
        let bg = if night_mode { 0x00 } else { 0xff };
        Self {
            gray_buf: vec![bg; w.saturating_mul(h)],
            view_w: w,
            view_h: h,
            has_frame: false,
            loading: true,
            night_mode,
            engine_dead: false,
            dead_reason: String::new(),
        }
    }

    fn reset_surface(&mut self, w: usize, h: usize, night_mode: bool) {
        self.view_w = w;
        self.view_h = h;
        self.night_mode = night_mode;
        let bg = if night_mode { 0x00 } else { 0xff };
        self.gray_buf.resize(w.saturating_mul(h), bg);
        self.gray_buf.fill(bg);
        self.has_frame = false;
    }
}

#[derive(Clone, Copy, Debug)]
enum PendingScroll {
    Forward { seq: u64, prev_hash: Option<u64> },
    Backward { seq: u64, prev_hash: Option<u64> },
}

struct EpubSession {
    engine: EpubNetSurfEngine,
    generation: u64,
    scroll_y: i32,
    last_frame_hash: Option<u64>,
    pending_scroll: Option<PendingScroll>,
    scroll_seq: u64,
    pending_initial_scroll: Option<i32>,
    pending_center_tap: Option<u64>,
    center_tap_seq: u64,
    render: Rc<RefCell<EpubRenderState>>,
}

fn spawn_epub_ipc_reader(fd: OwnedFd, generation: u64, sender: app::Sender<Action>) {
    let _ = thread::Builder::new()
        .name("folio-epub-ipc-rx".into())
        .spawn(move || {
            let mut file = fs::File::from(fd);
            loop {
                match RawFrame::read_from(&mut file) {
                    Ok(frame) => match EngineEvent::from_frame(frame) {
                        Ok(event) => sender.send(Action::EpubEngineEvent { generation, event }),
                        Err(e) => eprintln!("reader epub ipc decode: {e}"),
                    },
                    Err(_) => {
                        sender.send(Action::EpubEngineDisconnected { generation });
                        break;
                    }
                }
            }
        });
}

impl EpubSession {
    fn start(book: &Book, layout: Layout, sender: app::Sender<Action>) -> Option<Self> {
        if !book.is_epub() || !engine_available() {
            return None;
        }
        let epub_dir = PathBuf::from(DEFAULT_EPUB_DIR);
        let cache_dir = PathBuf::from(DEFAULT_CACHE_DIR);
        if let Err(err) = unpack_epub_safe(&book.path, &epub_dir) {
            eprintln!("netsurf-epub unpack fallback: {err:#}");
            wipe_dir_safe(&epub_dir);
            return None;
        }
        if let Err(err) = write_reader_css(&epub_dir, book.prefs) {
            eprintln!("netsurf-epub css fallback: {err:#}");
            wipe_dir_safe(&epub_dir);
            return None;
        }
        let (_, _, cw, ch) = layout.canvas_rect();
        let engine = match EpubNetSurfEngine::spawn(
            cw,
            ch,
            book.prefs.font_family,
            epub_dir.clone(),
            cache_dir,
        ) {
            Ok(eng) => eng,
            Err(err) => {
                eprintln!("netsurf-epub spawn fallback: {err:#}");
                wipe_dir_safe(&epub_dir);
                return None;
            }
        };
        let reader_fd = match engine.clone_ipc_reader_fd() {
            Ok(fd) => fd,
            Err(err) => {
                eprintln!("netsurf-epub ipc dup fallback: {err:#}");
                return None;
            }
        };
        let generation = 1u64;
        spawn_epub_ipc_reader(reader_fd, generation, sender);

        let (vw, vh) = engine.view_size();
        let render = Rc::new(RefCell::new(EpubRenderState::new(
            vw,
            vh,
            book.prefs.night_mode,
        )));

        let mut sess = Self {
            engine,
            generation,
            scroll_y: 0,
            last_frame_hash: None,
            pending_scroll: None,
            scroll_seq: 0,
            pending_initial_scroll: None,
            pending_center_tap: None,
            center_tap_seq: 0,
            render,
        };

        let initial_scroll = (book.page(layout) as i32).saturating_mul(sess.page_step());
        if let Err(err) = sess.navigate_to_book_chapter(book, initial_scroll) {
            eprintln!("netsurf-epub initial navigate fallback: {err:#}");
            return None;
        }
        Some(sess)
    }

    fn page_step(&self) -> i32 {
        let (_, vh) = self.engine.view_size();
        ((vh as i32 * 88) / 100).max(120)
    }

    fn navigate_to_book_chapter(&mut self, book: &Book, initial_scroll_y: i32) -> Result<()> {
        let rel = book
            .chapter_rel_path(book.chapter)
            .context("EPUB spine chapter path missing")?;
        let chapter_file = self.engine.epub_dir().join(rel);
        self.scroll_y = 0;
        self.last_frame_hash = None;
        self.pending_scroll = None;
        self.pending_center_tap = None;
        self.pending_initial_scroll = (initial_scroll_y > 0).then_some(initial_scroll_y);
        {
            let (vw, vh) = self.engine.view_size();
            let mut r = self.render.borrow_mut();
            r.reset_surface(vw, vh, book.prefs.night_mode);
            r.loading = true;
        }
        self.engine
            .navigate_chapter(&chapter_file, prefs_to_zoom_percent(book.prefs.font_size))
    }

    fn sync_viewport_size(&mut self, layout: Layout, night_mode: bool) {
        let (_, _, cw, ch) = layout.canvas_rect();
        let tw = cw.clamp(300, SCREEN_W) as usize;
        let th = ch.clamp(200, 1024) as usize;
        if (tw, th) != self.engine.view_size() {
            self.last_frame_hash = None;
            self.pending_scroll = None;
            self.render.borrow_mut().reset_surface(tw, th, night_mode);
            if let Err(err) = self.engine.resize(tw as i32, th as i32) {
                self.mark_engine_dead(err.to_string());
            }
        }
    }

    fn apply_prefs(
        &mut self,
        book: &Book,
        old_prefs: ReaderPrefs,
        sender: app::Sender<Action>,
    ) -> Result<()> {
        write_reader_css(self.engine.epub_dir(), book.prefs)?;
        let saved_scroll = self.scroll_y;
        if book.prefs.font_family != old_prefs.font_family || !self.engine.is_alive() {
            self.restart_with_book(book, saved_scroll, sender)?;
            return Ok(());
        }
        if book.prefs.font_size != old_prefs.font_size {
            self.engine
                .set_zoom(prefs_to_zoom_percent(book.prefs.font_size))?;
        }
        self.last_frame_hash = None;
        self.pending_scroll = None;
        self.pending_initial_scroll = (saved_scroll > 0).then_some(saved_scroll);
        {
            let (vw, vh) = self.engine.view_size();
            let mut r = self.render.borrow_mut();
            r.reset_surface(vw, vh, book.prefs.night_mode);
            r.loading = true;
        }
        self.engine.reload()
    }

    fn restart_with_book(
        &mut self,
        book: &Book,
        target_scroll: i32,
        sender: app::Sender<Action>,
    ) -> Result<()> {
        self.engine.restart_with_font(book.prefs.font_family)?;
        self.generation = self.generation.wrapping_add(1);
        let reader_fd = self.engine.clone_ipc_reader_fd()?;
        spawn_epub_ipc_reader(reader_fd, self.generation, sender);
        {
            let mut r = self.render.borrow_mut();
            r.engine_dead = false;
            r.dead_reason.clear();
        }
        self.navigate_to_book_chapter(book, target_scroll)
    }

    fn mark_engine_dead(&mut self, reason: String) {
        self.engine.mark_dead();
        self.pending_scroll = None;
        self.pending_center_tap = None;
        let mut r = self.render.borrow_mut();
        r.engine_dead = true;
        r.loading = false;
        r.dead_reason = reason;
    }
}

fn sync_book_anchor_from_scroll(book: &mut Book, sess: &EpubSession, layout: Layout) {
    let step = sess.page_step().max(1);
    let page = (sess.scroll_y.max(0) / step) as usize;
    let rows = layout.rows(book.prefs);
    book.anchor = page
        .saturating_mul(rows)
        .min(book.lines.len().saturating_sub(1));
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Color,
    fg: Color,
    rule: Color,
    track: Color,
}

impl Palette {
    fn for_night(night: bool) -> Self {
        if night {
            Self {
                bg: Color::Black,
                fg: Color::from_rgb(232, 232, 232),
                rule: Color::from_rgb(168, 168, 168),
                track: Color::from_rgb(64, 64, 64),
            }
        } else {
            Self {
                bg: Color::White,
                fg: Color::Black,
                rule: Color::from_rgb(90, 90, 90),
                track: Color::from_rgb(215, 215, 215),
            }
        }
    }
}

/// Vector 5-point star so bookmarks render crisply without depending on font symbol glyphs.
fn draw_star(cx: i32, cy: i32, r_out: f64, r_in: f64, filled: bool, color: Color) {
    let mut pts = [(0i32, 0i32); 10];
    for (i, pt) in pts.iter_mut().enumerate() {
        let angle = -FRAC_PI_2 + (i as f64) * (TAU / 10.0);
        let r = if i % 2 == 0 { r_out } else { r_in };
        *pt = (
            cx + (angle.cos() * r).round() as i32,
            cy + (angle.sin() * r).round() as i32,
        );
    }
    draw::set_draw_color(color);
    if filled {
        for (i, &(x1, y1)) in pts.iter().enumerate() {
            let (x2, y2) = pts[(i + 1) % 10];
            draw::draw_polygon(cx, cy, x1, y1, x2, y2);
        }
    } else {
        for (i, &(x1, y1)) in pts.iter().enumerate() {
            let (x2, y2) = pts[(i + 1) % 10];
            draw::draw_line(x1, y1, x2, y2);
            draw::draw_line(x1 + 1, y1, x2 + 1, y2);
        }
    }
}

fn button(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32) -> Button {
    themed_button((x, y, w, h), text, size, Palette::for_night(false), false)
}

fn toggle_button(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, active: bool) -> Button {
    themed_button((x, y, w, h), text, size, Palette::for_night(false), active)
}

fn themed_button(
    (x, y, w, h): (i32, i32, i32, i32),
    text: &str,
    size: i32,
    pal: Palette,
    active: bool,
) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(text);
    b.set_label_size(size);
    b.set_frame(FrameType::BorderBox);
    if active {
        b.set_color(pal.fg);
        b.set_label_color(pal.bg);
        b.set_label_font(Font::HelveticaBold);
    } else {
        b.set_color(pal.bg);
        b.set_label_color(pal.fg);
    }
    b.clear_visible_focus();
    b
}

fn draw_progress_bar(x: i32, y: i32, w: i32, h: i32, pct: u8, pal: Palette) {
    draw::set_draw_color(pal.bg);
    draw::draw_rectf(x, y, w, h);
    if pct > 0 {
        let fill = ((w - 2).max(0) * i32::from(pct.min(100)) / 100).max(2);
        draw::set_draw_color(pal.fg);
        draw::draw_rectf(x + 1, y + 1, fill.min(w - 2), (h - 2).max(1));
    }
    draw::set_draw_color(pal.fg);
    draw::draw_rect(x, y, w, h);
}

fn load_saved_brightness() -> u8 {
    fs::read_to_string(paths::config().join("folio/brightness"))
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .map(|v| v.min(100))
        .unwrap_or(50)
}

fn render_reading(
    win: &mut Window,
    b: &Book,
    s: app::Sender<Action>,
    layout: Layout,
    brightness_flash: Option<&str>,
    epub_render: Option<Rc<RefCell<EpubRenderState>>>,
) -> Option<Frame> {
    let night = !b.is_fixed_page() && b.prefs.night_mode;
    let pal = Palette::for_night(night);
    win.set_color(pal.bg);
    win.clear();
    win.begin();

    let bookmarked = b.is_page_bookmarked(layout);
    let pct = b.percent(layout);
    let page_num = b.page(layout) + 1;
    let total_pages = b.pages(layout);
    let chapter_label = b.chapter_label(layout);
    let rem_book = b.remaining_book_pages(layout);
    let multi_chapter = b.chapters() > 1;
    let is_cbz = b.is_cbz();
    let is_pdf = b.is_pdf();
    let supports_search = b.supports_search();

    let base_summary = b.pace.format_status(&StatusInfo {
        chapter_label: &chapter_label,
        page_num,
        total_pages,
        pct,
        remaining_book_pages: rem_book,
        multi_chapter,
        compact: layout.fullscreen(),
    });
    let summary = match brightness_flash {
        Some(flash) => format!("{flash} · {base_summary}"),
        None => {
            if layout.fullscreen()
                && let Some(bat) = paths::BatteryInfo::read()
            {
                format!("{base_summary} · {}", bat.label())
            } else {
                base_summary
            }
        }
    };

    if !layout.fullscreen() {
        // Top header bar: Back, Title (+ Ch X/Y), Bookmark, Find, Dict, Aa/Crop/CBZ, Clean, Full
        themed_button((14, 14, 70, 56), "Back", 18, pal, false).emit(s, Action::Library);

        let title_w = if supports_search { 216 } else { 286 };
        let title_text = b.title.clone();
        let ch_subtitle = if multi_chapter {
            Some(format!("Ch {}/{}", b.chapter + 1, b.chapters()))
        } else {
            None
        };
        let mut title = Frame::new(92, 14, title_w, 56, None);
        title.draw(move |f| {
            draw::set_draw_color(pal.bg);
            draw::draw_rectf(f.x(), f.y(), f.w(), f.h());
            draw::set_draw_color(pal.fg);
            if let Some(sub) = &ch_subtitle {
                draw::set_font(Font::HelveticaBold, 19);
                draw::draw_text2(
                    &title_text,
                    f.x(),
                    f.y() + 4,
                    f.w(),
                    28,
                    Align::Inside | Align::Left | Align::Clip,
                );
                draw::set_font(Font::Helvetica, 15);
                draw::draw_text2(
                    sub,
                    f.x(),
                    f.y() + 32,
                    f.w(),
                    22,
                    Align::Inside | Align::Left | Align::Clip,
                );
            } else {
                draw::set_font(Font::HelveticaBold, 21);
                draw::draw_text2(
                    &title_text,
                    f.x(),
                    f.y(),
                    f.w(),
                    f.h(),
                    Align::Inside | Align::Left | Align::Clip,
                );
            }
        });

        let star_x = if supports_search { 314 } else { 384 };
        let mut bm_btn = themed_button((star_x, 14, 52, 56), "", 20, pal, false);
        bm_btn.draw(move |btn| {
            draw::set_draw_color(pal.bg);
            draw::draw_rectf(btn.x(), btn.y(), btn.w(), btn.h());
            draw::set_draw_color(pal.fg);
            draw::draw_rect(btn.x(), btn.y(), btn.w(), btn.h());
            draw_star(
                btn.x() + btn.w() / 2,
                btn.y() + btn.h() / 2,
                13.0,
                5.5,
                bookmarked,
                pal.fg,
            );
        });
        bm_btn.emit(s, Action::ToggleBookmark);

        if supports_search {
            themed_button((372, 14, 64, 56), "Find", 18, pal, false).emit(s, Action::OpenSearch);
        }

        themed_button((442, 14, 62, 56), "Dict", 18, pal, false).emit(s, Action::OpenDict);

        if is_pdf {
            let crop_label = if b.prefs.pdf_auto_crop { "Crop" } else { "Fit" };
            themed_button(
                (510, 14, 64, 56),
                crop_label,
                18,
                pal,
                b.prefs.pdf_auto_crop,
            )
            .emit(s, Action::TogglePdfCrop);
        } else if is_cbz {
            let mut badge = Frame::new(510, 14, 64, 56, "CBZ");
            badge.set_frame(FrameType::BorderBox);
            badge.set_color(pal.bg);
            badge.set_label_color(pal.fg);
            badge.set_label_font(Font::HelveticaBold);
            badge.set_label_size(17);
        } else {
            themed_button(
                (510, 14, 64, 56),
                "Aa",
                20,
                pal,
                layout.layout_bar_visible(),
            )
            .emit(s, Action::ToggleLayoutBar);
        }

        themed_button((580, 14, 78, 56), "Clean", 18, pal, false).emit(s, Action::CleanScreen);
        themed_button((664, 14, 80, 56), "Full", 18, pal, false).emit(s, Action::ToggleFullscreen);

        let mut top_rule = Frame::new(14, 82, SCREEN_W - 28, 2, None);
        top_rule.draw(move |_| {
            draw::set_draw_color(pal.fg);
            draw::draw_rectf(14, 82, SCREEN_W - 28, 2);
        });

        // Inline Aa / Typography & Appearance panel
        if layout.layout_bar_visible() && !b.is_fixed_page() {
            let mut panel_bg = Frame::new(24, 90, SCREEN_W - 48, 178, None);
            panel_bg.draw(move |f| {
                draw::set_draw_color(pal.bg);
                draw::draw_rectf(f.x(), f.y(), f.w(), f.h());
                draw::set_draw_color(pal.fg);
                draw::draw_rect(f.x(), f.y(), f.w(), f.h());
            });

            // Row 1: Font size / Zoom + Theme (Light / Night)
            let mut sz_lbl = Frame::new(36, 98, 62, 36, "Size");
            sz_lbl.set_label_font(Font::HelveticaBold);
            sz_lbl.set_label_size(17);
            sz_lbl.set_label_color(pal.fg);
            sz_lbl.set_align(Align::Inside | Align::Left);
            themed_button((104, 98, 78, 36), "A -", 18, pal, false).emit(s, Action::FontDelta(-2));
            let mut cur_sz = Frame::new(188, 98, 78, 36, None);
            if epub_render.is_some() {
                cur_sz.set_label(&format!("{}%", prefs_to_zoom_percent(b.prefs.font_size)));
            } else {
                cur_sz.set_label(&format!("{}px", b.prefs.font_size));
            }
            cur_sz.set_label_font(Font::HelveticaBold);
            cur_sz.set_label_size(17);
            cur_sz.set_label_color(pal.fg);
            themed_button((272, 98, 78, 36), "A +", 18, pal, false).emit(s, Action::FontDelta(2));

            let mut th_lbl = Frame::new(374, 98, 74, 36, "Theme");
            th_lbl.set_label_font(Font::HelveticaBold);
            th_lbl.set_label_size(17);
            th_lbl.set_label_color(pal.fg);
            th_lbl.set_align(Align::Inside | Align::Left);
            themed_button((454, 98, 128, 36), "Light", 17, pal, !b.prefs.night_mode)
                .emit(s, Action::SetNightMode(false));
            themed_button((590, 98, 128, 36), "Night", 17, pal, b.prefs.night_mode)
                .emit(s, Action::SetNightMode(true));

            // Row 2: Global Text Font (Web / Hyper / Dyslexic / Serif / Mono)
            let mut fam_lbl = Frame::new(36, 140, 58, 36, "Font");
            fam_lbl.set_label_font(Font::HelveticaBold);
            fam_lbl.set_label_size(17);
            fam_lbl.set_label_color(pal.fg);
            fam_lbl.set_align(Align::Inside | Align::Left);
            let font_buttons: [(i32, i32, FontFamily, &str); 5] = [
                (100, 104, FontFamily::Web, "Web"),
                (210, 116, FontFamily::Sans, "Hyper"),
                (332, 156, FontFamily::Dyslexic, "Dyslexic"),
                (494, 110, FontFamily::Serif, "Serif"),
                (610, 112, FontFamily::Mono, "Mono"),
            ];
            for (fx, fw, fam, txt) in font_buttons {
                themed_button((fx, 140, fw, 36), txt, 16, pal, b.prefs.font_family == fam)
                    .emit(s, Action::SetFontFamily(fam));
            }

            // Row 3: Margins + Alignment
            let mut mg_lbl = Frame::new(36, 182, 74, 36, "Margin");
            mg_lbl.set_label_font(Font::HelveticaBold);
            mg_lbl.set_label_size(17);
            mg_lbl.set_label_color(pal.fg);
            mg_lbl.set_align(Align::Inside | Align::Left);
            let margin_buttons: [(i32, i32, Margin, &str); 3] = [
                (114, 96, Margin::Narrow, "Narrow"),
                (216, 96, Margin::Normal, "Normal"),
                (318, 86, Margin::Wide, "Wide"),
            ];
            for (mx, mw, m, txt) in margin_buttons {
                themed_button((mx, 182, mw, 36), txt, 16, pal, b.prefs.margin == m)
                    .emit(s, Action::SetMargin(m));
            }

            let mut al_lbl = Frame::new(422, 182, 58, 36, "Align");
            al_lbl.set_label_font(Font::HelveticaBold);
            al_lbl.set_label_size(17);
            al_lbl.set_label_color(pal.fg);
            al_lbl.set_align(Align::Inside | Align::Left);
            themed_button(
                (484, 182, 114, 36),
                "Left",
                16,
                pal,
                b.prefs.alignment == TextAlign::Left,
            )
            .emit(s, Action::SetAlign(TextAlign::Left));
            themed_button(
                (604, 182, 118, 36),
                "Justify",
                16,
                pal,
                b.prefs.alignment == TextAlign::Justified,
            )
            .emit(s, Action::SetAlign(TextAlign::Justified));

            // Row 4: Line spacing
            let mut sp_lbl = Frame::new(36, 224, 104, 36, "Spacing");
            sp_lbl.set_label_font(Font::HelveticaBold);
            sp_lbl.set_label_size(17);
            sp_lbl.set_label_color(pal.fg);
            sp_lbl.set_align(Align::Inside | Align::Left);
            for (idx, (sp, txt)) in [
                (LineSpacing::Compact, "Compact"),
                (LineSpacing::Normal, "Normal"),
                (LineSpacing::Relaxed, "Relaxed"),
            ]
            .into_iter()
            .enumerate()
            {
                let w = if idx == 2 { 186 } else { 184 };
                themed_button(
                    (148 + idx as i32 * 192, 224, w, 36),
                    txt,
                    17,
                    pal,
                    b.prefs.spacing == sp,
                )
                .emit(s, Action::SetSpacing(sp));
            }
        }
    }

    // Full-width reading canvas (x = 0..758, covering margins for ergonomic taps & swipes)
    let (cx, cy, cw, ch) = layout.canvas_rect();
    let mut body = Frame::new(cx, cy, cw, ch, None);
    let mut netsurf_viewport: Option<Frame> = None;

    if let Some(shared_render) = epub_render {
        let draw_render = Rc::clone(&shared_render);
        body.draw(move |f| {
            let r = draw_render.borrow();
            let bg = if r.night_mode {
                Color::Black
            } else {
                Color::White
            };
            let fg = if r.night_mode {
                Color::from_rgb(232, 232, 232)
            } else {
                Color::Black
            };
            if r.engine_dead {
                draw::set_draw_color(bg);
                draw::draw_rectf(f.x(), f.y(), f.w(), f.h());
                draw::set_draw_color(fg);
                let bx = f.x() + 64;
                let by = f.y() + (f.h() - 220).max(40) / 2;
                let bw = (f.w() - 128).max(200);
                let bh = 220;
                draw::draw_rect(bx, by, bw, bh);
                draw::set_font(Font::HelveticaBold, 26);
                draw::draw_text2(
                    "EPUB renderer paused — Tap to reload",
                    bx + 20,
                    by + 28,
                    bw - 40,
                    48,
                    Align::Center | Align::Inside,
                );
                let detail = if r.dead_reason.is_empty() {
                    "The isolated offline renderer stopped safely.".to_owned()
                } else {
                    make_snippet(&r.dead_reason, 72)
                };
                draw::set_font(Font::Helvetica, 18);
                draw::draw_text2(
                    &detail,
                    bx + 24,
                    by + 88,
                    bw - 48,
                    54,
                    Align::Center | Align::Inside | Align::Wrap,
                );
                draw::draw_rectf(bx + 150, by + 152, (bw - 300).max(160), 48);
                draw::set_draw_color(bg);
                draw::set_font(Font::HelveticaBold, 20);
                draw::draw_text2(
                    "Reload Chapter",
                    bx + 150,
                    by + 152,
                    (bw - 300).max(160),
                    48,
                    Align::Center | Align::Inside,
                );
                return;
            }

            if r.has_frame && r.gray_buf.len() >= r.view_w.saturating_mul(r.view_h) {
                draw::set_draw_color(bg);
                draw::draw_rectf(f.x(), f.y(), f.w(), f.h());
                let _ = draw::draw_image(
                    &r.gray_buf,
                    f.x(),
                    f.y(),
                    r.view_w as i32,
                    r.view_h as i32,
                    ColorDepth::L8,
                );
            } else {
                draw::set_draw_color(bg);
                draw::draw_rectf(f.x(), f.y(), f.w(), f.h());
                draw::set_draw_color(fg);
                draw::set_font(Font::HelveticaBold, 24);
                let msg = if r.loading {
                    "Rendering chapter…"
                } else {
                    "Ready"
                };
                draw::draw_text2(
                    msg,
                    f.x() + 40,
                    f.y() + f.h() / 2 - 24,
                    f.w() - 80,
                    48,
                    Align::Center | Align::Inside,
                );
            }
        });

        let handle_render = Rc::clone(&shared_render);
        let mut down = (0i32, 0i32);
        body.handle(move |f, ev| match ev {
            Event::Push => {
                if handle_render.borrow().engine_dead {
                    s.send(Action::EpubRestartEngine);
                    return true;
                }
                down = (app::event_x(), app::event_y());
                true
            }
            Event::Released => {
                if handle_render.borrow().engine_dead {
                    return true;
                }
                let up = (app::event_x(), app::event_y());
                let dx = up.0 - down.0;
                let dy = up.1 - down.1;
                let adx = dx.abs();
                let ady = dy.abs();

                if down.0 < 95 && ady > 45 && ady * 2 > adx * 3 {
                    if dy < 0 {
                        s.send(Action::BrightnessDelta(10));
                    } else {
                        s.send(Action::BrightnessDelta(-10));
                    }
                } else if adx > 60 && adx * 10 > ady * 14 {
                    if dx < 0 {
                        s.send(Action::Read(ReadingAction::Next));
                    } else {
                        s.send(Action::Read(ReadingAction::Previous));
                    }
                } else if down.0 >= 95 && ady > 45 && ady > adx * 2 {
                    // Vertical touch drag on reading canvas scrolls chapter smoothly.
                    s.send(Action::EpubDragScroll(down.1 - up.1));
                } else if up.0 < 220 {
                    s.send(Action::Read(ReadingAction::Previous));
                } else if up.0 > 538 {
                    s.send(Action::Read(ReadingAction::Next));
                } else {
                    let lx = (up.0 - f.x()).clamp(0, f.w().saturating_sub(1));
                    let ly = (up.1 - f.y()).clamp(0, f.h().saturating_sub(1));
                    s.send(Action::EpubCenterTap { x: lx, y: ly });
                }
                true
            }
            _ => false,
        });
        netsurf_viewport = Some(body);
    } else if is_cbz || is_pdf {
        let mut decoded = if is_cbz {
            b.cbz_page
                .as_ref()
                .and_then(|p| RenderedImage::decode(&p.bytes, p.kind).ok())
        } else {
            b.pdf_page
                .as_ref()
                .and_then(|bytes| RenderedImage::decode_pdf(bytes, b.prefs.pdf_auto_crop).ok())
        };
        if let Some(img) = &mut decoded {
            let pad = if is_pdf && b.prefs.pdf_auto_crop {
                4
            } else {
                8
            };
            img.scale((cw - pad).max(1), (ch - pad).max(1));
        }
        let err_msg = if is_pdf {
            "Unable to render PDF page"
        } else {
            "Unable to decode comic image"
        };
        body.draw(move |_| {
            draw::set_draw_color(Color::White);
            draw::draw_rectf(cx, cy, cw, ch);
            if let Some(img) = &mut decoded {
                let (iw, ih) = img.size();
                let ix = cx + (cw - iw) / 2;
                let iy = cy + (ch - ih) / 2;
                img.draw(ix, iy, iw, ih);
            } else {
                draw::set_draw_color(Color::Black);
                draw::set_font(Font::Helvetica, 22);
                draw::draw_text2(err_msg, cx, cy, cw, ch, Align::Center | Align::Inside);
            }
        });
        let mut down = (0i32, 0i32);
        body.handle(move |_, ev| match ev {
            Event::Push => {
                down = (app::event_x(), app::event_y());
                true
            }
            Event::Released => {
                match classify_gesture(down.0, down.1, app::event_x(), app::event_y()) {
                    CanvasGesture::Previous => s.send(Action::Read(ReadingAction::Previous)),
                    CanvasGesture::Next => s.send(Action::Read(ReadingAction::Next)),
                    CanvasGesture::ToggleFullscreen => s.send(Action::ToggleFullscreen),
                    CanvasGesture::BrightnessUp => s.send(Action::BrightnessDelta(10)),
                    CanvasGesture::BrightnessDown => s.send(Action::BrightnessDelta(-10)),
                }
                true
            }
            _ => false,
        });
    } else {
        let rows = layout.rows(b.prefs);
        let lines: Vec<TypesetLine> = b
            .lines
            .iter()
            .skip(b.page(layout) * rows)
            .take(rows)
            .cloned()
            .collect();
        let prefs = b.prefs;
        let quad = resolve_fonts(prefs.font_family);
        let text_x = prefs.margin.px();
        let text_w = prefs.text_width();
        let text_y = layout.text_origin_y();
        let line_step = prefs.line_step();
        body.draw(move |_| {
            draw::set_draw_color(pal.bg);
            draw::draw_rectf(cx, cy, cw, ch);
            for (i, line) in lines.iter().enumerate() {
                let row_top = text_y + i as i32 * line_step;
                match line.kind {
                    LineKind::Blank => continue,
                    LineKind::Rule => {
                        let rw = (text_w * 60) / 100;
                        let rx = text_x + (text_w - rw) / 2;
                        draw::set_draw_color(pal.rule);
                        draw::draw_rectf(rx, row_top + line_step / 2, rw, 2);
                        continue;
                    }
                    LineKind::Blockquote => {
                        draw::set_draw_color(pal.rule);
                        draw::draw_rectf(text_x + 8, row_top, 3, line_step);
                    }
                    LineKind::Normal
                    | LineKind::Heading(_)
                    | LineKind::ListItem
                    | LineKind::Code => {}
                }
                let baseline = row_top + line.font_size;
                draw::set_draw_color(pal.fg);
                for span in &line.spans {
                    draw::set_font(font_for_style(quad, span.style), line.font_size);
                    draw::draw_text(&span.text, text_x + span.x_offset.round() as i32, baseline);
                }
            }
        });
        let mut down = (0i32, 0i32);
        body.handle(move |_, ev| match ev {
            Event::Push => {
                down = (app::event_x(), app::event_y());
                true
            }
            Event::Released => {
                match classify_gesture(down.0, down.1, app::event_x(), app::event_y()) {
                    CanvasGesture::Previous => s.send(Action::Read(ReadingAction::Previous)),
                    CanvasGesture::Next => s.send(Action::Read(ReadingAction::Next)),
                    CanvasGesture::ToggleFullscreen => s.send(Action::ToggleFullscreen),
                    CanvasGesture::BrightnessUp => s.send(Action::BrightnessDelta(10)),
                    CanvasGesture::BrightnessDown => s.send(Action::BrightnessDelta(-10)),
                }
                true
            }
            _ => false,
        });
    }

    if layout.fullscreen() {
        // Sleek 28 px fullscreen bottom strip: 4 px progress bar + compact telemetry
        let strip_y = layout.height - FULLSCREEN_STATUS_H;
        let mut strip = Frame::new(0, strip_y, SCREEN_W, FULLSCREEN_STATUS_H, None);
        strip.draw(move |_| {
            draw::set_draw_color(pal.bg);
            draw::draw_rectf(0, strip_y, SCREEN_W, FULLSCREEN_STATUS_H);
            draw::set_draw_color(pal.track);
            draw::draw_rectf(0, strip_y, SCREEN_W, 4);
            let fill = (SCREEN_W * i32::from(pct.min(100))) / 100;
            if fill > 0 {
                draw::set_draw_color(pal.fg);
                draw::draw_rectf(0, strip_y, fill, 4);
            }
            draw::set_draw_color(pal.fg);
            draw::set_font(Font::Helvetica, 15);
            draw::draw_text2(
                &summary,
                24,
                strip_y + 4,
                SCREEN_W - 48,
                FULLSCREEN_STATUS_H - 4,
                Align::Center | Align::Inside | Align::Clip,
            );
            if bookmarked {
                draw_star(SCREEN_W - 22, strip_y + 16, 7.0, 3.0, true, pal.fg);
            }
        });
    } else {
        // Tappable progress bar + reading telemetry strip -> opens Go To jumper
        let prog_y = layout.height - 116;
        let mut status = Frame::new(24, prog_y, SCREEN_W - 48, 36, None);
        status.draw(move |_| {
            draw::set_draw_color(pal.bg);
            draw::draw_rectf(24, prog_y, SCREEN_W - 48, 36);
            draw_progress_bar(24, prog_y, SCREEN_W - 48, 7, pct, pal);
            draw::set_draw_color(pal.fg);
            draw::set_font(Font::Helvetica, 16);
            draw::draw_text2(
                &summary,
                24,
                prog_y + 10,
                SCREEN_W - 48,
                26,
                Align::Center | Align::Inside | Align::Clip,
            );
        });
        status.handle(move |_, ev| match ev {
            Event::Push => true,
            Event::Released => {
                s.send(Action::OpenGoTo);
                true
            }
            _ => false,
        });

        // Bottom button toolbar
        let bar_y = layout.height - 74;
        let marks_label = if b.bookmarks.is_empty() {
            "Marks".to_owned()
        } else {
            format!("Marks ({})", b.bookmarks.len())
        };
        if multi_chapter {
            themed_button((14, bar_y, 132, 62), "Prev Ch", 19, pal, false)
                .emit(s, Action::PrevChapter);
            themed_button((154, bar_y, 142, 62), "Contents", 19, pal, false)
                .emit(s, Action::OpenToc(0));
            themed_button((304, bar_y, 150, 62), &marks_label, 19, pal, false)
                .emit(s, Action::OpenBookmarks(0));
            themed_button((462, bar_y, 142, 62), "Go to", 19, pal, false).emit(s, Action::OpenGoTo);
            themed_button((612, bar_y, 132, 62), "Next Ch", 19, pal, false)
                .emit(s, Action::NextChapter);
        } else {
            themed_button((24, bar_y, 136, 62), "Prev", 21, pal, false)
                .emit(s, Action::Read(ReadingAction::Previous));
            themed_button((168, bar_y, 138, 62), "Contents", 20, pal, false)
                .emit(s, Action::OpenToc(0));
            themed_button((314, bar_y, 134, 62), &marks_label, 19, pal, false)
                .emit(s, Action::OpenBookmarks(0));
            themed_button((456, bar_y, 132, 62), "Go to", 20, pal, false).emit(s, Action::OpenGoTo);
            themed_button((596, bar_y, 138, 62), "Next", 21, pal, false)
                .emit(s, Action::Read(ReadingAction::Next));
        }
    }

    win.end();
    win.redraw();
    netsurf_viewport
}

fn render_goto(win: &mut Window, b: &Book, s: app::Sender<Action>, layout: Layout) {
    win.set_color(Color::White);
    win.clear();
    win.begin();

    let mut heading = Frame::new(32, 20, 500, 62, "Go to");
    heading.set_label_font(Font::HelveticaBold);
    heading.set_label_size(36);
    heading.set_align(Align::Inside | Align::Left);
    button(584, 22, 142, 58, "Back", 22).emit(s, Action::ReturnReading);

    let mut rule = Frame::new(32, 92, SCREEN_W - 64, 2, None);
    rule.draw(|_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(32, 92, SCREEN_W - 64, 2);
    });

    let pct = b.percent(layout);
    let page_num = b.page(layout) + 1;
    let total_pages = b.pages(layout);
    let loc_text = if b.chapters() > 1 {
        format!(
            "Chapter {} of {} · Page {} of {} · {}%",
            b.chapter + 1,
            b.chapters(),
            page_num,
            total_pages,
            pct
        )
    } else {
        format!("Page {} of {} · {}%", page_num, total_pages, pct)
    };
    let mut loc = Frame::new(32, 118, SCREEN_W - 64, 42, None);
    loc.set_label(&loc_text);
    loc.set_label_size(23);
    loc.set_label_font(Font::HelveticaBold);
    loc.set_align(Align::Inside | Align::Center);

    let mut bar = Frame::new(32, 174, SCREEN_W - 64, 18, None);
    bar.draw(move |_| {
        draw_progress_bar(32, 174, SCREEN_W - 64, 16, pct, Palette::for_night(false));
    });

    let mut pct_hdr = Frame::new(32, 224, SCREEN_W - 64, 38, "Jump to percentage");
    pct_hdr.set_label_font(Font::HelveticaBold);
    pct_hdr.set_label_size(22);
    pct_hdr.set_align(Align::Inside | Align::Left);

    // Row 1: 0%, 10%, 25%, 50%
    for (idx, p) in [0u8, 10, 25, 50].into_iter().enumerate() {
        button(32 + idx as i32 * 176, 274, 164, 78, &format!("{p}%"), 24)
            .emit(s, Action::JumpPercent(p));
    }
    // Row 2: 75%, 90%, 100%
    for (idx, p) in [75u8, 90, 100].into_iter().enumerate() {
        button(32 + idx as i32 * 236, 368, 222, 78, &format!("{p}%"), 24)
            .emit(s, Action::JumpPercent(p));
    }

    let mut step_hdr = Frame::new(32, 488, SCREEN_W - 64, 38, "Step by pages");
    step_hdr.set_label_font(Font::HelveticaBold);
    step_hdr.set_label_size(22);
    step_hdr.set_align(Align::Inside | Align::Left);

    for (idx, (delta, label)) in [(-10, "-10"), (-1, "-1"), (1, "+1"), (10, "+10")]
        .into_iter()
        .enumerate()
    {
        button(32 + idx as i32 * 176, 538, 164, 82, label, 24).emit(s, Action::StepPages(delta));
    }

    let mut hint = Frame::new(
        32,
        660,
        SCREEN_W - 64,
        60,
        "Tip: Swipe up/down along the left screen edge while reading to adjust frontlight.",
    );
    hint.set_label_size(18);
    hint.set_label_color(Color::from_rgb(72, 72, 72));
    hint.set_align(Align::Inside | Align::Center | Align::Wrap);

    win.end();
    win.redraw();
}

fn render_search(
    win: &mut Window,
    state: &SearchState,
    page: usize,
    s: app::Sender<Action>,
    layout: Layout,
) {
    win.set_color(Color::White);
    win.clear();
    win.begin();

    let mut heading = Frame::new(32, 18, 360, 58, "Search in Book");
    heading.set_label_font(Font::HelveticaBold);
    heading.set_label_size(32);
    heading.set_align(Align::Inside | Align::Left);

    button(464, 20, 108, 56, "Keys", 20).emit(s, Action::ToggleKeys);
    button(584, 20, 142, 56, "Back", 21).emit(s, Action::ReturnReading);

    let mut rule = Frame::new(32, 86, SCREEN_W - 64, 2, None);
    rule.draw(|_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(32, 86, SCREEN_W - 64, 2);
    });

    let mut input = Input::new(32, 100, 536, 56, None);
    input.set_value(&state.query);
    input.set_text_size(24);
    input.set_text_font(Font::Helvetica);
    input.set_text_color(Color::Black);
    input.set_color(Color::White);
    input.set_frame(FrameType::BorderBox);
    input.set_trigger(CallbackTrigger::EnterKeyAlways);
    input.set_callback(move |inp| {
        s.send(Action::RunSearch(inp.value()));
    });

    let input_for_btn = input.clone();
    let mut find_btn = toggle_button(578, 100, 148, 56, "Find", 22, true);
    find_btn.set_callback(move |_| {
        s.send(Action::RunSearch(input_for_btn.value()));
    });

    if !state.ran {
        let mut prompt = Frame::new(
            48,
            240,
            SCREEN_W - 96,
            140,
            "Enter a word or phrase and tap Find (or press Enter) to search this book.",
        );
        prompt.set_label_size(23);
        prompt.set_align(Align::Center | Align::Inside | Align::Wrap);
    } else if state.results.is_empty() {
        let mut empty = Frame::new(48, 240, SCREEN_W - 96, 140, None);
        empty.set_label(&format!("No matches found for \"{}\".", state.query.trim()));
        empty.set_label_size(23);
        empty.set_align(Align::Center | Align::Inside | Align::Wrap);
    } else {
        let total_pages = state.results.len().div_ceil(SEARCH_PER_PAGE).max(1);
        let page = page.min(total_pages - 1);
        let start = page * SEARCH_PER_PAGE;

        for (i, m) in state
            .results
            .iter()
            .skip(start)
            .take(SEARCH_PER_PAGE)
            .enumerate()
        {
            let idx = start + i;
            let y = 172 + i as i32 * 116;
            let header = m.chapter_title.clone();
            let snippet = m.snippet.clone();

            let mut card = button(32, y, SCREEN_W - 64, 104, "", 20);
            card.draw(move |btn| {
                let (bx, by, bw, bh) = (btn.x(), btn.y(), btn.w(), btn.h());
                draw::set_draw_color(Color::White);
                draw::draw_rectf(bx, by, bw, bh);
                draw::set_draw_color(Color::Black);
                draw::draw_rect(bx, by, bw, bh);

                draw::set_font(Font::HelveticaBold, 17);
                draw::draw_text2(
                    &header,
                    bx + 16,
                    by + 10,
                    bw - 32,
                    24,
                    Align::Left | Align::Inside | Align::Clip,
                );
                draw::set_font(Font::Helvetica, 20);
                draw::draw_text2(
                    &snippet,
                    bx + 16,
                    by + 38,
                    bw - 32,
                    56,
                    Align::Left | Align::Inside | Align::Wrap | Align::Clip,
                );
            });
            card.emit(s, Action::JumpSearch(idx));
        }

        let footer_y = layout.height - 82;
        if page > 0 {
            button(32, footer_y, 180, 62, "Previous", 21).emit(s, Action::SearchPage(page - 1));
        }
        let mut info = Frame::new(224, footer_y, 310, 62, None);
        info.set_label(&format!(
            "Page {}/{} · {} matches",
            page + 1,
            total_pages,
            state.results.len()
        ));
        info.set_label_size(19);
        if page + 1 < total_pages {
            button(546, footer_y, 180, 62, "Next", 21).emit(s, Action::SearchPage(page + 1));
        }
    }

    win.end();
    win.redraw();
    if !state.ran {
        let _ = input.take_focus();
    }
}

fn wrap_plain_for_box(text: &str, max_w: f64, font: Font, size: i32) -> Vec<String> {
    draw::set_font(font, size);
    let space_w = draw::width(" ");
    let mut lines = Vec::new();
    for raw in text.lines() {
        if raw.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0.0;
        for word in raw.split_whitespace() {
            let ww = draw::width(word);
            if !cur.is_empty() && cur_w + space_w + ww > max_w {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0.0;
            }
            if !cur.is_empty() {
                cur.push(' ');
                cur_w += space_w;
            }
            cur.push_str(word);
            cur_w += ww;
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    lines
}

fn render_dict(
    win: &mut Window,
    state: &DictState,
    page: usize,
    s: app::Sender<Action>,
    layout: Layout,
) {
    win.set_color(Color::White);
    win.clear();
    win.begin();

    let mut heading = Frame::new(32, 18, 360, 58, "Dictionary");
    heading.set_label_font(Font::HelveticaBold);
    heading.set_label_size(34);
    heading.set_align(Align::Inside | Align::Left);

    button(464, 20, 108, 56, "Keys", 20).emit(s, Action::ToggleKeys);
    button(584, 20, 142, 56, "Back", 21).emit(s, Action::ReturnReading);

    let mut rule = Frame::new(32, 86, SCREEN_W - 64, 2, None);
    rule.draw(|_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(32, 86, SCREEN_W - 64, 2);
    });

    let mut input = Input::new(32, 100, 524, 56, None);
    input.set_value(&state.query);
    input.set_text_size(24);
    input.set_text_font(Font::Helvetica);
    input.set_text_color(Color::Black);
    input.set_color(Color::White);
    input.set_frame(FrameType::BorderBox);
    input.set_trigger(CallbackTrigger::EnterKeyAlways);
    input.set_callback(move |inp| {
        s.send(Action::RunDict(inp.value()));
    });

    let input_for_btn = input.clone();
    let mut lookup_btn = toggle_button(566, 100, 160, 56, "Lookup", 21, true);
    lookup_btn.set_callback(move |_| {
        s.send(Action::RunDict(input_for_btn.value()));
    });

    if state.dicts.is_empty() {
        let mut guide = Frame::new(
            44,
            230,
            SCREEN_W - 88,
            180,
            "No offline StarDict dictionaries found.\nPlace .ifo, .idx, and .dict / .dict.dz files in /mnt/kindle-books/dicts/.",
        );
        guide.set_label_size(23);
        guide.set_align(Align::Center | Align::Inside | Align::Wrap);
    } else if let Some(err) = state.error.as_deref() {
        let mut msg = Frame::new(44, 230, SCREEN_W - 88, 160, None);
        msg.set_label(&format!("Lookup error: {err}"));
        msg.set_label_size(22);
        msg.set_align(Align::Center | Align::Inside | Align::Wrap);
    } else if !state.ran {
        let names: Vec<&str> = state
            .dicts
            .iter()
            .map(|d| d.info.bookname.as_str())
            .collect();
        let mut info = Frame::new(44, 210, SCREEN_W - 88, 220, None);
        info.set_label(&format!(
            "Installed dictionaries ({}):\n{}\n\nType any word above and tap Lookup.",
            state.dicts.len(),
            names.join(", ")
        ));
        info.set_label_size(21);
        info.set_align(Align::Center | Align::Inside | Align::Wrap);
    } else if state.results.is_empty() {
        let mut empty = Frame::new(44, 240, SCREEN_W - 88, 120, None);
        empty.set_label(&format!(
            "No definition found for \"{}\".",
            state.query.trim()
        ));
        empty.set_label_size(23);
        empty.set_align(Align::Center | Align::Inside | Align::Wrap);
    } else {
        // Render formatted definition entries across clean paginated lines
        let box_x = 32;
        let box_y = 172;
        let box_w = SCREEN_W - 64;
        let box_h = (layout.height - 96 - box_y).max(200);
        let max_text_w = f64::from(box_w - 32);

        let mut render_rows: Vec<(bool, String)> = Vec::new();
        for (idx, item) in state.results.iter().enumerate() {
            if idx > 0 {
                render_rows.push((false, String::new()));
            }
            render_rows.push((true, format!("{}  [{}]", item.word, item.dict_name)));
            for wrapped in wrap_plain_for_box(&item.definition, max_text_w, Font::Helvetica, 22) {
                render_rows.push((false, wrapped));
            }
        }

        let line_h = 30;
        let rows_per_page = ((box_h - 24) / line_h).max(1) as usize;
        let total_pages = render_rows.len().div_ceil(rows_per_page).max(1);
        let page = page.min(total_pages - 1);
        let slice: Vec<(bool, String)> = render_rows
            .into_iter()
            .skip(page * rows_per_page)
            .take(rows_per_page)
            .collect();

        let mut panel = Frame::new(box_x, box_y, box_w, box_h, None);
        panel.draw(move |_| {
            draw::set_draw_color(Color::White);
            draw::draw_rectf(box_x, box_y, box_w, box_h);
            draw::set_draw_color(Color::Black);
            draw::draw_rect(box_x, box_y, box_w, box_h);
            for (i, (is_header, line)) in slice.iter().enumerate() {
                if line.is_empty() {
                    continue;
                }
                let y = box_y + 14 + i as i32 * line_h + 22;
                if *is_header {
                    draw::set_font(Font::HelveticaBold, 21);
                } else {
                    draw::set_font(Font::Helvetica, 22);
                }
                draw::set_draw_color(Color::Black);
                draw::draw_text(line, box_x + 16, y);
            }
        });

        let footer_y = layout.height - 82;
        if page > 0 {
            button(32, footer_y, 180, 62, "Previous", 21).emit(s, Action::DictPage(page - 1));
        }
        let mut info = Frame::new(224, footer_y, 310, 62, None);
        info.set_label(&format!(
            "Page {}/{} · {} entries",
            page + 1,
            total_pages,
            state.results.len()
        ));
        info.set_label_size(19);
        if page + 1 < total_pages {
            button(546, footer_y, 180, 62, "Next", 21).emit(s, Action::DictPage(page + 1));
        }
    }

    win.end();
    win.redraw();
    if !state.ran {
        let _ = input.take_focus();
    }
}

fn render_toc(win: &mut Window, b: &Book, page: usize, s: app::Sender<Action>, layout: Layout) {
    win.set_color(Color::White);
    win.clear();
    win.begin();

    let mut heading = Frame::new(32, 20, 500, 62, "Contents");
    heading.set_label_font(Font::HelveticaBold);
    heading.set_label_size(36);
    heading.set_align(Align::Inside | Align::Left);
    button(584, 22, 142, 58, "Back", 22).emit(s, Action::ReturnReading);

    let mut rule = Frame::new(32, 92, SCREEN_W - 64, 2, None);
    rule.draw(|_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(32, 92, SCREEN_W - 64, 2);
    });

    let total_pages = b.toc.len().div_ceil(TOC_PER_PAGE).max(1);
    let page = page.min(total_pages - 1);
    let start = page * TOC_PER_PAGE;

    for (i, entry) in b.toc.iter().skip(start).take(TOC_PER_PAGE).enumerate() {
        let idx = start + i;
        let y = 110 + i as i32 * 82;
        let indent = (entry.depth.min(3) as i32) * 20;
        let is_current = if b.is_fixed_page() {
            entry.anchor == b.anchor
        } else {
            entry.chapter == b.chapter
        };
        let label_text = if is_current {
            format!("> {}", entry.label)
        } else {
            entry.label.clone()
        };
        let mut btn = toggle_button(
            32 + indent,
            y,
            SCREEN_W - 64 - indent,
            72,
            &label_text,
            21,
            is_current,
        );
        btn.set_align(Align::Inside | Align::Left | Align::Clip);
        btn.emit(s, Action::JumpToc(idx));
    }

    let footer_y = layout.height - 82;
    if page > 0 {
        button(32, footer_y, 190, 64, "Previous", 22).emit(s, Action::OpenToc(page - 1));
    }
    let mut info = Frame::new(234, footer_y, 290, 64, None);
    info.set_label(&format!("Page {} of {}", page + 1, total_pages));
    info.set_label_size(20);
    if page + 1 < total_pages {
        button(536, footer_y, 190, 64, "Next", 22).emit(s, Action::OpenToc(page + 1));
    }

    win.end();
    win.redraw();
}

fn render_bookmarks(
    win: &mut Window,
    b: &Book,
    page: usize,
    s: app::Sender<Action>,
    layout: Layout,
) {
    win.set_color(Color::White);
    win.clear();
    win.begin();

    let mut heading = Frame::new(32, 20, 500, 62, "Bookmarks");
    heading.set_label_font(Font::HelveticaBold);
    heading.set_label_size(36);
    heading.set_align(Align::Inside | Align::Left);
    button(584, 22, 142, 58, "Back", 22).emit(s, Action::ReturnReading);

    let mut rule = Frame::new(32, 92, SCREEN_W - 64, 2, None);
    rule.draw(|_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(32, 92, SCREEN_W - 64, 2);
    });

    if b.bookmarks.is_empty() {
        let mut empty = Frame::new(
            48,
            260,
            SCREEN_W - 96,
            180,
            "No bookmarks yet.\n\nTap the star button while reading to save a passage.",
        );
        empty.set_label_size(24);
        empty.set_align(Align::Center | Align::Inside | Align::Wrap);
    } else {
        let total_pages = b.bookmarks.len().div_ceil(BOOKMARKS_PER_PAGE).max(1);
        let page = page.min(total_pages - 1);
        let start = page * BOOKMARKS_PER_PAGE;

        for (i, bm) in b
            .bookmarks
            .iter()
            .skip(start)
            .take(BOOKMARKS_PER_PAGE)
            .enumerate()
        {
            let idx = start + i;
            let y = 112 + i as i32 * 108;
            let loc = if b.is_fixed_page() {
                format!("Page {}", bm.anchor + 1)
            } else {
                format!("Section {} · Page {}", bm.chapter + 1, bm.page + 1)
            };
            let snippet = bm.snippet.clone();

            let mut jump = button(32, y, 596, 96, "", 20);
            jump.draw(move |btn| {
                let (bx, by, bw, bh) = (btn.x(), btn.y(), btn.w(), btn.h());
                draw::set_draw_color(Color::White);
                draw::draw_rectf(bx, by, bw, bh);
                draw::set_draw_color(Color::Black);
                draw::draw_rect(bx, by, bw, bh);
                draw::set_font(Font::HelveticaBold, 17);
                draw::draw_text2(
                    &loc,
                    bx + 16,
                    by + 10,
                    bw - 32,
                    26,
                    Align::Left | Align::Inside | Align::Clip,
                );
                draw::set_font(Font::Helvetica, 21);
                draw::draw_text2(
                    &snippet,
                    bx + 16,
                    by + 42,
                    bw - 32,
                    44,
                    Align::Left | Align::Inside | Align::Clip,
                );
            });
            jump.emit(s, Action::JumpBookmark(idx));

            button(638, y, 88, 96, "Del", 20).emit(s, Action::DeleteBookmark(idx));
        }

        let footer_y = layout.height - 82;
        if page > 0 {
            button(32, footer_y, 190, 64, "Previous", 22).emit(s, Action::OpenBookmarks(page - 1));
        }
        let mut info = Frame::new(234, footer_y, 290, 64, None);
        info.set_label(&format!("Page {} of {}", page + 1, total_pages));
        info.set_label_size(20);
        if page + 1 < total_pages {
            button(536, footer_y, 190, 64, "Next", 22).emit(s, Action::OpenBookmarks(page + 1));
        }
    }

    win.end();
    win.redraw();
}

fn render_library(
    win: &mut Window,
    files: &[PathBuf],
    meta_cache: &HashMap<PathBuf, BookMeta>,
    start: usize,
    sort: SortMode,
    s: app::Sender<Action>,
) {
    win.set_color(Color::White);
    win.clear();
    win.begin();

    let mut heading = Frame::new(32, 18, 250, 66, "Library");
    heading.set_label_size(40);
    heading.set_label_font(Font::HelveticaBold);
    heading.set_align(Align::Inside | Align::Left);

    button(344, 22, 224, 60, sort.label(), 21).emit(s, Action::ToggleSort);
    button(582, 22, 144, 60, "Done", 22).set_callback(|_| app::quit());

    let mut rule = Frame::new(32, 94, SCREEN_W - 64, 2, None);
    rule.draw(|_| {
        draw::set_draw_color(Color::Black);
        draw::draw_rectf(32, 94, SCREEN_W - 64, 2);
    });

    if files.is_empty() {
        let mut empty = Frame::new(
            48,
            260,
            SCREEN_W - 96,
            180,
            "No books found.\n\nPlace .epub, .pdf, .txt, or .cbz files in your books folder.",
        );
        empty.set_label_size(24);
        empty.set_align(Align::Center | Align::Inside | Align::Wrap);
    } else {
        for (i, path) in files.iter().skip(start).take(BOOKS_PER_PAGE).enumerate() {
            let y = 110 + i as i32 * 112;
            let meta = meta_cache.get(path).cloned().unwrap_or_else(|| BookMeta {
                title: paths::title(path),
                author: None,
                format: BookFormat::from_path(path),
            });
            let pct = fs::read_to_string(paths::progress(path))
                .ok()
                .and_then(|raw| parse_progress_percent(&raw));
            let subtitle = meta.author.clone().unwrap_or_else(|| match meta.format {
                BookFormat::Epub => "EPUB book".to_owned(),
                BookFormat::Txt => "Plain text".to_owned(),
                BookFormat::Cbz => "Comic archive".to_owned(),
                BookFormat::Pdf => "PDF document".to_owned(),
            });
            let badge = meta.format.badge();
            let title = meta.title;

            let mut card = button(32, y, SCREEN_W - 64, 102, "", 20);
            card.draw(move |btn| {
                let (bx, by, bw, bh) = (btn.x(), btn.y(), btn.w(), btn.h());
                draw::set_draw_color(Color::White);
                draw::draw_rectf(bx, by, bw, bh);
                draw::set_draw_color(Color::Black);
                draw::draw_rect(bx, by, bw, bh);

                // Format badge
                draw::draw_rect(bx + 14, by + 20, 68, 28);
                draw::set_font(Font::HelveticaBold, 15);
                draw::draw_text2(
                    badge,
                    bx + 14,
                    by + 20,
                    68,
                    28,
                    Align::Center | Align::Inside,
                );

                // Title & Author
                draw::set_font(Font::HelveticaBold, 24);
                draw::draw_text2(
                    &title,
                    bx + 96,
                    by + 14,
                    474,
                    38,
                    Align::Left | Align::Inside | Align::Clip,
                );
                draw::set_draw_color(Color::from_rgb(68, 68, 68));
                draw::set_font(Font::Helvetica, 18);
                draw::draw_text2(
                    &subtitle,
                    bx + 96,
                    by + 56,
                    474,
                    30,
                    Align::Left | Align::Inside | Align::Clip,
                );

                // Reading progress indicator on right
                if let Some(p) = pct {
                    draw::set_draw_color(Color::Black);
                    draw::set_font(Font::HelveticaBold, 20);
                    draw::draw_text2(
                        &format!("{p}%"),
                        bx + 580,
                        by + 20,
                        98,
                        32,
                        Align::Center | Align::Inside,
                    );
                    draw_progress_bar(bx + 588, by + 62, 82, 8, p, Palette::for_night(false));
                } else {
                    draw::set_draw_color(Color::from_rgb(95, 95, 95));
                    draw::set_font(Font::Helvetica, 17);
                    draw::draw_text2(
                        "New",
                        bx + 580,
                        by + 34,
                        98,
                        32,
                        Align::Center | Align::Inside,
                    );
                }
            });
            card.emit(s, Action::Open(path.clone()));
        }
    }

    let total_pages = files.len().div_ceil(BOOKS_PER_PAGE).max(1);
    let current_page = (start / BOOKS_PER_PAGE).min(total_pages - 1);
    if start > 0 {
        button(32, 796, 190, 64, "Previous", 22)
            .emit(s, Action::Browse(start.saturating_sub(BOOKS_PER_PAGE)));
    }
    let mut info = Frame::new(234, 796, 290, 64, None);
    info.set_label(&format!(
        "Page {} of {} · {} books",
        current_page + 1,
        total_pages,
        files.len()
    ));
    info.set_label_size(18);
    if start + BOOKS_PER_PAGE < files.len() {
        button(536, 796, 190, 64, "Next", 22).emit(s, Action::Browse(start + BOOKS_PER_PAGE));
    }

    win.end();
    win.redraw();
}

fn scan_library(sort: SortMode, meta_cache: &mut HashMap<PathBuf, BookMeta>) -> Vec<PathBuf> {
    let mut files = paths::books();
    for path in &files {
        meta_cache
            .entry(path.clone())
            .or_insert_with(|| inspect_meta(path));
    }
    let recent = paths::recent_books(200);
    sort_library_paths(&mut files, sort, &recent, |p| {
        meta_cache
            .get(p)
            .map(|m| m.title.clone())
            .unwrap_or_else(|| paths::title(p))
    });
    files
}

fn is_text_input_view(view: View) -> bool {
    matches!(view, View::Search { .. } | View::Dict { .. })
}

fn apply_book_prefs(
    book: &mut Book,
    epub_session: &mut Option<EpubSession>,
    new_prefs: ReaderPrefs,
    layout: Layout,
    sender: app::Sender<Action>,
) {
    let old_prefs = book.prefs;
    if let Err(e) = book.update_prefs(new_prefs, layout) {
        fltk::dialog::alert_default(&e.to_string());
        return;
    }
    if let Some(sess) = epub_session.as_mut()
        && let Err(err) = sess.apply_prefs(book, old_prefs, sender)
    {
        sess.mark_engine_dead(err.to_string());
    }
}

fn sync_epub_after_jump(
    book: &Book,
    epub_session: &mut Option<EpubSession>,
    reading_layout: Layout,
) {
    if let Some(sess) = epub_session.as_mut() {
        let target_scroll = (book.page(reading_layout) as i32).saturating_mul(sess.page_step());
        if let Err(err) = sess.navigate_to_book_chapter(book, target_scroll) {
            sess.mark_engine_dead(err.to_string());
        }
    }
}

fn main() -> Result<()> {
    ignore_sigpipe();
    let a = app::App::default().load_system_fonts();
    app::background(255, 255, 255);
    let mut w = Window::new(0, 0, SCREEN_W, APP_HEIGHT, "Reader");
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

    let mut meta_cache: HashMap<PathBuf, BookMeta> = HashMap::new();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut sort = SortMode::Recent;
    let mut view = View::Library { start: 0, sort };
    let mut current: Option<Book> = None;
    let mut epub_session: Option<EpubSession> = None;
    let mut epub_viewport: Option<Frame> = None;

    let mut search_state = SearchState::default();
    let mut dict_state = DictState::default();

    let mut brightness_flash: Option<String> = None;
    let mut flash_id: u64 = 0;

    if let Some(path) = std::env::args_os().nth(1) {
        s.send(Action::Open(Path::new(&path).canonicalize()?));
    } else {
        s.send(Action::Library);
    }

    w.handle(move |_, ev| {
        if ev == Event::KeyDown {
            match app::event_key() {
                Key::Right | Key::PageDown => {
                    s.send(Action::Read(ReadingAction::Next));
                    true
                }
                Key::Left | Key::PageUp => {
                    s.send(Action::Read(ReadingAction::Previous));
                    true
                }
                Key::Escape => {
                    s.send(Action::ReturnReading);
                    true
                }
                _ => false,
            }
        } else {
            false
        }
    });

    while a.wait() {
        while let Some(action) = r.recv() {
            let was_input_view = is_text_input_view(view);
            let show_layout = matches!(
                view,
                View::Reading {
                    show_layout_bar: true
                }
            );
            let layout = Layout::new(w.height(), show_layout);
            match action {
                Action::Library => {
                    if layout.fullscreen() {
                        send(&Command::Fullscreen(false))?;
                    }
                    epub_session = None;
                    current = None;
                    brightness_flash = None;
                    search_state = SearchState::default();
                    files = scan_library(sort, &mut meta_cache);
                    view = View::Library { start: 0, sort };
                }
                Action::Browse(offset) => {
                    view = View::Library {
                        start: offset,
                        sort,
                    };
                }
                Action::ToggleSort => {
                    sort = sort.toggle();
                    files = scan_library(sort, &mut meta_cache);
                    view = View::Library { start: 0, sort };
                }
                Action::ToggleFullscreen => {
                    if let Err(e) = send(&Command::Fullscreen(!layout.fullscreen())) {
                        fltk::dialog::alert_default(&e.to_string());
                    }
                    continue;
                }
                Action::CleanScreen => {
                    if let Err(e) =
                        folio_eink_client::hint(&w, folio_eink_client::Intent::Reading, None, true)
                    {
                        eprintln!("Optional e-paper clean hint unavailable: {e}");
                    }
                    let _ = send(&Command::Clean);
                    w.redraw();
                    continue;
                }
                Action::Resize => {
                    if w.height() > APP_HEIGHT
                        && matches!(
                            view,
                            View::Reading {
                                show_layout_bar: true
                            }
                        )
                    {
                        view = View::Reading {
                            show_layout_bar: false,
                        };
                    }
                }
                Action::ToggleLayoutBar => {
                    if let View::Reading { show_layout_bar } = view {
                        view = View::Reading {
                            show_layout_bar: !show_layout_bar,
                        };
                    }
                }
                Action::Open(path) => {
                    // Tear down any previous book's NetSurf sandbox before unpacking a new one.
                    epub_session = None;
                    match Book::open(path) {
                        Ok(b) => {
                            if let Err(e) = paths::record_recent_book(&b.path) {
                                eprintln!("recent book: {e}");
                            }
                            meta_cache.insert(
                                b.path.clone(),
                                BookMeta {
                                    title: b.title.clone(),
                                    author: b.author.clone(),
                                    format: BookFormat::from_path(&b.path),
                                },
                            );
                            let open_layout = Layout::new(w.height(), false);
                            let _ = b.save(open_layout);
                            epub_session = EpubSession::start(&b, open_layout, s);
                            current = Some(b);
                            brightness_flash = None;
                            search_state = SearchState::default();
                            view = View::Reading {
                                show_layout_bar: false,
                            };
                        }
                        Err(e) => fltk::dialog::alert_default(&e.to_string()),
                    }
                }
                Action::Read(command) => {
                    if matches!(view, View::Reading { .. })
                        && let Some(b) = &mut current
                    {
                        if let Some(sess) = epub_session.as_mut() {
                            match command {
                                ReadingAction::Next => {
                                    let step = sess.page_step();
                                    sess.scroll_seq = sess.scroll_seq.wrapping_add(1);
                                    let seq = sess.scroll_seq;
                                    sess.pending_scroll = Some(PendingScroll::Forward {
                                        seq,
                                        prev_hash: sess.last_frame_hash,
                                    });
                                    if let Err(err) = sess.engine.scroll_by(step) {
                                        sess.mark_engine_dead(err.to_string());
                                    } else {
                                        app::add_timeout3(0.22, move |_| {
                                            s.send(Action::EpubScrollCheck(seq));
                                        });
                                        continue;
                                    }
                                }
                                ReadingAction::Previous => {
                                    if sess.scroll_y <= 0 {
                                        if b.chapter > 0 {
                                            b.chapter -= 1;
                                            b.anchor = 0;
                                            let _ = b.load();
                                            if let Err(err) = sess.navigate_to_book_chapter(b, 0) {
                                                sess.mark_engine_dead(err.to_string());
                                            }
                                            b.pace.record_turn(Instant::now());
                                            let _ = b.save(layout);
                                        } else {
                                            continue;
                                        }
                                    } else {
                                        let step = sess.page_step();
                                        let dy = -step.min(sess.scroll_y);
                                        sess.scroll_seq = sess.scroll_seq.wrapping_add(1);
                                        let seq = sess.scroll_seq;
                                        sess.pending_scroll = Some(PendingScroll::Backward {
                                            seq,
                                            prev_hash: sess.last_frame_hash,
                                        });
                                        if let Err(err) = sess.engine.scroll_by(dy) {
                                            sess.mark_engine_dead(err.to_string());
                                        } else {
                                            app::add_timeout3(0.22, move |_| {
                                                s.send(Action::EpubScrollCheck(seq));
                                            });
                                            continue;
                                        }
                                    }
                                }
                            }
                        } else if let Err(e) = b.step(command, layout) {
                            fltk::dialog::alert_default(&e.to_string());
                            if layout.fullscreen() {
                                send(&Command::Fullscreen(false))?;
                            }
                            epub_session = None;
                            current = None;
                            files = scan_library(sort, &mut meta_cache);
                            view = View::Library { start: 0, sort };
                        }
                    }
                }
                Action::PrevChapter => {
                    if let Some(b) = &mut current
                        && b.chapter > 0
                    {
                        b.chapter -= 1;
                        b.anchor = 0;
                        if let Err(e) = b.load() {
                            fltk::dialog::alert_default(&e.to_string());
                        } else {
                            b.pace.reset_clock(Instant::now());
                            let _ = b.save(layout);
                            if let Some(sess) = epub_session.as_mut()
                                && let Err(err) = sess.navigate_to_book_chapter(b, 0)
                            {
                                sess.mark_engine_dead(err.to_string());
                            }
                        }
                    }
                }
                Action::NextChapter => {
                    if let Some(b) = &mut current
                        && b.chapter + 1 < b.chapters()
                    {
                        b.chapter += 1;
                        b.anchor = 0;
                        if let Err(e) = b.load() {
                            fltk::dialog::alert_default(&e.to_string());
                        } else {
                            b.pace.reset_clock(Instant::now());
                            let _ = b.save(layout);
                            if let Some(sess) = epub_session.as_mut()
                                && let Err(err) = sess.navigate_to_book_chapter(b, 0)
                            {
                                sess.mark_engine_dead(err.to_string());
                            }
                        }
                    }
                }
                Action::StepPages(delta) => {
                    if let Some(b) = &mut current {
                        let reading_layout = Layout::new(w.height(), false);
                        if let Err(e) = b.step_pages(delta, reading_layout) {
                            fltk::dialog::alert_default(&e.to_string());
                        } else {
                            sync_epub_after_jump(b, &mut epub_session, reading_layout);
                        }
                        view = View::Reading {
                            show_layout_bar: false,
                        };
                    }
                }
                Action::JumpPercent(pct) => {
                    if let Some(b) = &mut current {
                        let reading_layout = Layout::new(w.height(), false);
                        if let Err(e) = b.jump_percent(pct, reading_layout) {
                            fltk::dialog::alert_default(&e.to_string());
                        } else {
                            sync_epub_after_jump(b, &mut epub_session, reading_layout);
                        }
                        view = View::Reading {
                            show_layout_bar: false,
                        };
                    }
                }
                Action::FontDelta(delta) => {
                    if let Some(b) = &mut current {
                        let mut prefs = b.prefs;
                        prefs.font_size =
                            (prefs.font_size + delta).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                        apply_book_prefs(b, &mut epub_session, prefs, layout, s);
                    }
                }
                Action::SetMargin(margin) => {
                    if let Some(b) = &mut current {
                        let mut prefs = b.prefs;
                        prefs.margin = margin;
                        apply_book_prefs(b, &mut epub_session, prefs, layout, s);
                    }
                }
                Action::SetSpacing(spacing) => {
                    if let Some(b) = &mut current {
                        let mut prefs = b.prefs;
                        prefs.spacing = spacing;
                        apply_book_prefs(b, &mut epub_session, prefs, layout, s);
                    }
                }
                Action::SetFontFamily(family) => {
                    if let Some(b) = &mut current {
                        let mut prefs = b.prefs;
                        prefs.font_family = family;
                        apply_book_prefs(b, &mut epub_session, prefs, layout, s);
                    }
                }
                Action::SetAlign(alignment) => {
                    if let Some(b) = &mut current {
                        let mut prefs = b.prefs;
                        prefs.alignment = alignment;
                        apply_book_prefs(b, &mut epub_session, prefs, layout, s);
                    }
                }
                Action::SetNightMode(night_mode) => {
                    if let Some(b) = &mut current {
                        let mut prefs = b.prefs;
                        prefs.night_mode = night_mode;
                        apply_book_prefs(b, &mut epub_session, prefs, layout, s);
                    }
                }
                Action::TogglePdfCrop => {
                    if let Some(b) = &mut current {
                        let mut prefs = b.prefs;
                        prefs.pdf_auto_crop = !prefs.pdf_auto_crop;
                        if let Err(e) = b.update_prefs(prefs, layout) {
                            fltk::dialog::alert_default(&e.to_string());
                        }
                    }
                }
                Action::BrightnessDelta(delta) => {
                    let cur = paths::frontlight_percent().unwrap_or_else(load_saved_brightness);
                    let next = step_brightness(cur, delta);
                    let _ = paths::set_frontlight_percent(next);
                    let _ = paths::write_state(
                        &paths::config().join("folio/brightness"),
                        &format!("{next}\n"),
                    );
                    flash_id = flash_id.wrapping_add(1);
                    let expected_id = flash_id;
                    brightness_flash = Some(format!("Light {next}%"));
                    app::add_timeout3(2.5, move |_| {
                        s.send(Action::ClearFlash(expected_id));
                    });
                }
                Action::ClearFlash(id) => {
                    if id == flash_id && brightness_flash.is_some() {
                        brightness_flash = None;
                    } else {
                        continue;
                    }
                }
                Action::ToggleBookmark => {
                    if let Some(b) = &mut current
                        && let Err(e) = b.toggle_bookmark(layout)
                    {
                        fltk::dialog::alert_default(&e.to_string());
                    }
                }
                Action::OpenToc(page) => {
                    if layout.fullscreen() {
                        send(&Command::Fullscreen(false))?;
                    }
                    if current.is_some() {
                        view = View::Toc { page };
                    }
                }
                Action::JumpToc(idx) => {
                    if let Some(b) = &mut current {
                        let reading_layout = Layout::new(w.height(), false);
                        if let Err(e) = b.jump_toc(idx, reading_layout) {
                            fltk::dialog::alert_default(&e.to_string());
                        } else {
                            sync_epub_after_jump(b, &mut epub_session, reading_layout);
                        }
                        view = View::Reading {
                            show_layout_bar: false,
                        };
                    }
                }
                Action::OpenBookmarks(page) => {
                    if layout.fullscreen() {
                        send(&Command::Fullscreen(false))?;
                    }
                    if current.is_some() {
                        view = View::Bookmarks { page };
                    }
                }
                Action::JumpBookmark(idx) => {
                    if let Some(b) = &mut current {
                        let reading_layout = Layout::new(w.height(), false);
                        if let Err(e) = b.jump_bookmark(idx, reading_layout) {
                            fltk::dialog::alert_default(&e.to_string());
                        } else {
                            sync_epub_after_jump(b, &mut epub_session, reading_layout);
                        }
                        view = View::Reading {
                            show_layout_bar: false,
                        };
                    }
                }
                Action::DeleteBookmark(idx) => {
                    if let Some(b) = &mut current
                        && let Err(e) = b.delete_bookmark(idx)
                    {
                        fltk::dialog::alert_default(&e.to_string());
                    }
                }
                Action::OpenGoTo => {
                    if layout.fullscreen() {
                        send(&Command::Fullscreen(false))?;
                    }
                    if current.is_some() {
                        view = View::GoTo;
                    }
                }
                Action::OpenSearch => {
                    if layout.fullscreen() {
                        send(&Command::Fullscreen(false))?;
                    }
                    if current.as_ref().is_some_and(Book::supports_search) {
                        view = View::Search { page: 0 };
                    }
                }
                Action::RunSearch(q) => {
                    search_state.query = q;
                    if let Some(b) = &mut current {
                        search_state.results = b.search(&search_state.query);
                        search_state.ran = !search_state.query.trim().is_empty();
                    }
                    let _ = send(&Command::Input(false));
                    view = View::Search { page: 0 };
                }
                Action::SearchPage(page) => {
                    view = View::Search { page };
                }
                Action::JumpSearch(idx) => {
                    if let Some(m) = search_state.results.get(idx).cloned()
                        && let Some(b) = &mut current
                    {
                        let reading_layout = Layout::new(w.height(), false);
                        if let Err(e) = b.jump_search(&m, reading_layout) {
                            fltk::dialog::alert_default(&e.to_string());
                        } else {
                            sync_epub_after_jump(b, &mut epub_session, reading_layout);
                        }
                        view = View::Reading {
                            show_layout_bar: false,
                        };
                    }
                }
                Action::OpenDict => {
                    if layout.fullscreen() {
                        send(&Command::Fullscreen(false))?;
                    }
                    if !dict_state.scanned {
                        dict_state.dicts = dict::discover_installed();
                        dict_state.scanned = true;
                    }
                    if current.is_some() {
                        view = View::Dict { page: 0 };
                    }
                }
                Action::RunDict(q) => {
                    dict_state.query = q;
                    dict_state.error = None;
                    if !dict_state.scanned {
                        dict_state.dicts = dict::discover_installed();
                        dict_state.scanned = true;
                    }
                    if dict_state.query.trim().is_empty() {
                        dict_state.results.clear();
                        dict_state.ran = false;
                    } else {
                        match dict::lookup_all(
                            &dict_state.dicts,
                            &dict_state.query,
                            DICT_MAX_RESULTS,
                        ) {
                            Ok(items) => {
                                dict_state.results = items;
                                dict_state.ran = true;
                            }
                            Err(e) => {
                                dict_state.results.clear();
                                dict_state.error = Some(e.to_string());
                                dict_state.ran = true;
                            }
                        }
                    }
                    let _ = send(&Command::Input(false));
                    view = View::Dict { page: 0 };
                }
                Action::DictPage(page) => {
                    view = View::Dict { page };
                }
                Action::ToggleKeys => {
                    let _ = send(&Command::ToggleKeys);
                    continue;
                }
                Action::ReturnReading => {
                    if current.is_some() {
                        if matches!(view, View::Reading { .. }) && layout.fullscreen() {
                            let _ = send(&Command::Fullscreen(false));
                            continue;
                        }
                        view = View::Reading {
                            show_layout_bar: false,
                        };
                    }
                }
                Action::EpubDragScroll(dy) => {
                    if let Some(sess) = epub_session.as_mut()
                        && let Some(b) = current.as_mut()
                    {
                        sess.scroll_y = (sess.scroll_y + dy).max(0);
                        if let Err(err) = sess.engine.scroll_by(dy) {
                            sess.mark_engine_dead(err.to_string());
                        } else {
                            sync_book_anchor_from_scroll(b, sess, layout);
                            let _ = b.save(layout);
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                Action::EpubCenterTap { x, y } => {
                    if let Some(sess) = epub_session.as_mut() {
                        sess.center_tap_seq = sess.center_tap_seq.wrapping_add(1);
                        let seq = sess.center_tap_seq;
                        sess.pending_center_tap = Some(seq);
                        if let Err(err) = sess.engine.tap(x, y) {
                            sess.mark_engine_dead(err.to_string());
                        } else {
                            app::add_timeout3(0.14, move |_| {
                                s.send(Action::EpubCenterTapFinish(seq));
                            });
                            continue;
                        }
                    } else {
                        let _ = send(&Command::Fullscreen(!layout.fullscreen()));
                        continue;
                    }
                }
                Action::EpubCenterTapFinish(seq) => {
                    if let Some(sess) = epub_session.as_mut()
                        && sess.pending_center_tap == Some(seq)
                    {
                        sess.pending_center_tap = None;
                        if let Err(e) = send(&Command::Fullscreen(!layout.fullscreen())) {
                            fltk::dialog::alert_default(&e.to_string());
                        }
                    }
                    continue;
                }
                Action::EpubScrollCheck(seq) => {
                    let mut chapter_changed = false;
                    if let Some(sess) = epub_session.as_mut()
                        && let Some(b) = current.as_mut()
                    {
                        match sess.pending_scroll {
                            Some(PendingScroll::Forward { seq: s_id, .. }) if s_id == seq => {
                                sess.pending_scroll = None;
                                if b.chapter + 1 < b.chapters() {
                                    b.chapter += 1;
                                    b.anchor = 0;
                                    let _ = b.load();
                                    if let Err(err) = sess.navigate_to_book_chapter(b, 0) {
                                        sess.mark_engine_dead(err.to_string());
                                    }
                                    b.pace.record_turn(Instant::now());
                                    let _ = b.save(layout);
                                    chapter_changed = true;
                                }
                            }
                            Some(PendingScroll::Backward { seq: s_id, .. }) if s_id == seq => {
                                sess.pending_scroll = None;
                                sess.scroll_y = 0;
                                if b.chapter > 0 {
                                    b.chapter -= 1;
                                    b.anchor = 0;
                                    let _ = b.load();
                                    if let Err(err) = sess.navigate_to_book_chapter(b, 0) {
                                        sess.mark_engine_dead(err.to_string());
                                    }
                                    b.pace.record_turn(Instant::now());
                                    let _ = b.save(layout);
                                    chapter_changed = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    if !chapter_changed {
                        continue;
                    }
                }
                Action::EpubRestartEngine => {
                    if let Some(sess) = epub_session.as_mut()
                        && let Some(b) = current.as_ref()
                    {
                        let target_scroll = sess.scroll_y;
                        if let Err(err) = sess.restart_with_book(b, target_scroll, s) {
                            sess.mark_engine_dead(err.to_string());
                        }
                    }
                }
                Action::EpubEngineEvent { generation, event } => {
                    let mut rebuild_chrome = false;
                    if let Some(sess) = epub_session.as_mut()
                        && sess.generation == generation
                    {
                        match event {
                            EngineEvent::Frame(rect) => {
                                let new_hash = {
                                    let mut r = sess.render.borrow_mut();
                                    let effective = if r.has_frame {
                                        rect
                                    } else {
                                        DirtyRect::default()
                                    };
                                    if sess.engine.copy_grayscale_rect(&mut r.gray_buf, effective) {
                                        r.has_frame = true;
                                        Some(hash_grayscale_frame(&r.gray_buf))
                                    } else {
                                        None
                                    }
                                };
                                if let Some(hash) = new_hash {
                                    let pending = sess.pending_scroll.take();
                                    match pending {
                                        Some(PendingScroll::Forward { prev_hash, .. }) => {
                                            if prev_hash == Some(hash) {
                                                if let Some(b) = current.as_mut()
                                                    && b.chapter + 1 < b.chapters()
                                                {
                                                    b.chapter += 1;
                                                    b.anchor = 0;
                                                    let _ = b.load();
                                                    if let Err(err) =
                                                        sess.navigate_to_book_chapter(b, 0)
                                                    {
                                                        sess.mark_engine_dead(err.to_string());
                                                    }
                                                    b.pace.record_turn(Instant::now());
                                                    let _ = b.save(layout);
                                                    rebuild_chrome = true;
                                                }
                                            } else {
                                                sess.scroll_y =
                                                    sess.scroll_y.saturating_add(sess.page_step());
                                                sess.last_frame_hash = Some(hash);
                                                if let Some(b) = current.as_mut() {
                                                    sync_book_anchor_from_scroll(b, sess, layout);
                                                    b.pace.record_turn(Instant::now());
                                                    let _ = b.save(layout);
                                                }
                                                rebuild_chrome = true;
                                            }
                                        }
                                        Some(PendingScroll::Backward { prev_hash, .. }) => {
                                            if prev_hash == Some(hash) {
                                                sess.scroll_y = 0;
                                                if let Some(b) = current.as_mut()
                                                    && b.chapter > 0
                                                {
                                                    b.chapter -= 1;
                                                    b.anchor = 0;
                                                    let _ = b.load();
                                                    if let Err(err) =
                                                        sess.navigate_to_book_chapter(b, 0)
                                                    {
                                                        sess.mark_engine_dead(err.to_string());
                                                    }
                                                    b.pace.record_turn(Instant::now());
                                                    let _ = b.save(layout);
                                                    rebuild_chrome = true;
                                                }
                                            } else {
                                                sess.scroll_y =
                                                    sess.scroll_y.saturating_sub(sess.page_step());
                                                sess.last_frame_hash = Some(hash);
                                                if let Some(b) = current.as_mut() {
                                                    sync_book_anchor_from_scroll(b, sess, layout);
                                                    b.pace.record_turn(Instant::now());
                                                    let _ = b.save(layout);
                                                }
                                                rebuild_chrome = true;
                                            }
                                        }
                                        None => {
                                            sess.last_frame_hash = Some(hash);
                                            if matches!(view, View::Reading { .. })
                                                && let Some(vp) = epub_viewport.as_mut()
                                            {
                                                vp.redraw();
                                            }
                                        }
                                    }
                                }
                            }
                            EngineEvent::Url(url) => {
                                sess.pending_center_tap = None;
                                if let Some(path) = file_url_to_path(&url)
                                    && let Some(b) = current.as_mut()
                                    && let Some(ch) =
                                        b.chapter_for_unpacked_path(sess.engine.epub_dir(), &path)
                                    && ch != b.chapter
                                {
                                    b.chapter = ch;
                                    b.anchor = 0;
                                    let _ = b.load();
                                    sess.scroll_y = 0;
                                    sess.last_frame_hash = None;
                                    let _ = b.save(layout);
                                    rebuild_chrome = true;
                                }
                            }
                            EngineEvent::Loading(loading) => {
                                sess.render.borrow_mut().loading = loading;
                                if loading {
                                    sess.pending_center_tap = None;
                                } else if let Some(dy) = sess.pending_initial_scroll.take()
                                    && dy > 0
                                {
                                    sess.scroll_y = dy;
                                    let _ = sess.engine.scroll_by(dy);
                                }
                            }
                            EngineEvent::Sandbox(flags) => {
                                sess.engine.set_engine_status(flags);
                            }
                            EngineEvent::Title(_)
                            | EngineEvent::CanNav { .. }
                            | EngineEvent::TextInput(_)
                            | EngineEvent::Status(_)
                            | EngineEvent::DownloadIgnored => {}
                        }
                    }
                    if !rebuild_chrome {
                        continue;
                    }
                }
                Action::EpubEngineDisconnected { generation } => {
                    if let Some(sess) = epub_session.as_mut()
                        && sess.generation == generation
                    {
                        sess.mark_engine_dead(
                            "Offline sandbox renderer exited — tap to restart.".into(),
                        );
                        if matches!(view, View::Reading { .. })
                            && let Some(vp) = epub_viewport.as_mut()
                        {
                            vp.redraw();
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
            }

            let now_input_view = is_text_input_view(view);
            if !was_input_view && now_input_view {
                let _ = send(&Command::Input(true));
            } else if was_input_view && !now_input_view {
                let _ = send(&Command::Input(false));
            }

            let show_layout = matches!(
                view,
                View::Reading {
                    show_layout_bar: true
                }
            );
            let layout = Layout::new(w.height(), show_layout);
            match (&current, view) {
                (Some(b), View::Reading { .. }) => {
                    if let Some(sess) = epub_session.as_mut() {
                        sess.sync_viewport_size(layout, b.prefs.night_mode);
                    }
                    let shared_render = epub_session.as_ref().map(|sess| Rc::clone(&sess.render));
                    epub_viewport = render_reading(
                        &mut w,
                        b,
                        s,
                        layout,
                        brightness_flash.as_deref(),
                        shared_render,
                    );
                }
                (Some(b), View::Toc { page }) => {
                    epub_viewport = None;
                    render_toc(&mut w, b, page, s, layout);
                }
                (Some(b), View::Bookmarks { page }) => {
                    epub_viewport = None;
                    render_bookmarks(&mut w, b, page, s, layout);
                }
                (Some(b), View::GoTo) => {
                    epub_viewport = None;
                    render_goto(&mut w, b, s, layout);
                }
                (Some(_), View::Search { page }) => {
                    epub_viewport = None;
                    render_search(&mut w, &search_state, page, s, layout);
                }
                (Some(_), View::Dict { page }) => {
                    epub_viewport = None;
                    render_dict(&mut w, &dict_state, page, s, layout);
                }
                _ => {
                    epub_viewport = None;
                    let start = match view {
                        View::Library { start, .. } => start,
                        _ => 0,
                    };
                    render_library(&mut w, &files, &meta_cache, start, sort, s);
                }
            }
        }
    }
    Ok(())
}
