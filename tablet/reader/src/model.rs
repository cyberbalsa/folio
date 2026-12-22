//! Pure reader logic: typography preferences, layout geometry, gestures,
//! reading pace telemetry, full-text search, natural CBZ sorting, bookmarks,
//! progress, and library sorting.
use folio_core as paths;
use std::{
    cmp::Ordering,
    collections::{HashMap, VecDeque},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    time::Instant,
};

pub const SCREEN_W: i32 = 758;
pub const APP_HEIGHT: i32 = 888;
pub const FULLSCREEN_STATUS_H: i32 = 28;
pub const MIN_FONT_SIZE: i32 = 16;
pub const MAX_FONT_SIZE: i32 = 42;
pub const DEFAULT_FONT_SIZE: i32 = 28;
pub const MAX_SEARCH_RESULTS: usize = 50;

const PACE_WINDOW: usize = 20;
const PACE_MIN_SECS: f64 = 2.0;
const PACE_MAX_SECS: f64 = 300.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Margin {
    Narrow,
    Normal,
    Wide,
}

impl Margin {
    pub const fn px(self) -> i32 {
        match self {
            Self::Narrow => 24,
            Self::Normal => 48,
            Self::Wide => 76,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Narrow => "narrow",
            Self::Normal => "normal",
            Self::Wide => "wide",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "narrow" => Self::Narrow,
            "wide" => Self::Wide,
            _ => Self::Normal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineSpacing {
    Compact,
    Normal,
    Relaxed,
}

impl LineSpacing {
    pub const fn extra_px(self) -> i32 {
        match self {
            Self::Compact => 6,
            Self::Normal => 12,
            Self::Relaxed => 20,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Normal => "normal",
            Self::Relaxed => "relaxed",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" => Self::Compact,
            "relaxed" => Self::Relaxed,
            _ => Self::Normal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontFamily {
    Web,
    Sans,
    Dyslexic,
    Serif,
    Mono,
}

impl FontFamily {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Sans => "hyper",
            Self::Dyslexic => "dyslexic",
            Self::Serif => "serif",
            Self::Mono => "mono",
        }
    }

    pub const fn netsurf_font_mode(self) -> &'static str {
        self.as_str()
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "web" | "default" => Self::Web,
            "hyper" | "sans" | "atkinson" => Self::Sans,
            "dyslexic" | "opendyslexic" => Self::Dyslexic,
            "serif" => Self::Serif,
            "mono" | "monospace" => Self::Mono,
            _ => Self::Sans,
        }
    }

    pub fn global_path() -> PathBuf {
        paths::config().join("folio/text-font")
    }

    pub fn load_global() -> Option<Self> {
        let raw = fs::read_to_string(Self::global_path()).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(Self::parse(trimmed))
    }

    pub fn save_global(self) -> anyhow::Result<()> {
        paths::write_state(&Self::global_path(), &format!("{}\n", self.as_str()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Justified,
}

impl TextAlign {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Justified => "justified",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "justified" | "justify" => Self::Justified,
            _ => Self::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReaderPrefs {
    pub font_size: i32,
    pub margin: Margin,
    pub spacing: LineSpacing,
    pub font_family: FontFamily,
    pub alignment: TextAlign,
    pub night_mode: bool,
    pub pdf_auto_crop: bool,
}

impl Default for ReaderPrefs {
    fn default() -> Self {
        Self {
            font_size: DEFAULT_FONT_SIZE,
            margin: Margin::Normal,
            spacing: LineSpacing::Normal,
            font_family: FontFamily::Sans,
            alignment: TextAlign::Left,
            night_mode: false,
            pdf_auto_crop: false,
        }
    }
}

impl ReaderPrefs {
    pub fn prefs_path() -> PathBuf {
        paths::config().join("folio/reader-prefs")
    }

    pub fn load() -> Option<Self> {
        let mut prefs = fs::read_to_string(Self::prefs_path())
            .ok()
            .map(|raw| Self::parse(&raw));
        if let Some(global_font) = FontFamily::load_global() {
            let mut p = prefs.unwrap_or_default();
            p.font_family = global_font;
            prefs = Some(p);
        }
        prefs
    }

    pub fn save(self) -> anyhow::Result<()> {
        paths::write_state(&Self::prefs_path(), &self.serialize())
    }

    pub fn parse(raw: &str) -> Self {
        let mut prefs = Self::default();
        for line in raw.lines() {
            if let Some((key, val)) = line.split_once('=') {
                match key.trim() {
                    "size" => {
                        if let Ok(s) = val.trim().parse::<i32>() {
                            prefs.font_size = s.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                        }
                    }
                    "margin" => prefs.margin = Margin::parse(val),
                    "spacing" => prefs.spacing = LineSpacing::parse(val),
                    "family" => prefs.font_family = FontFamily::parse(val),
                    "align" => prefs.alignment = TextAlign::parse(val),
                    "theme" => {
                        let v = val.trim().to_ascii_lowercase();
                        prefs.night_mode = matches!(v.as_str(), "night" | "dark" | "true" | "1");
                    }
                    "pdf_crop" => {
                        let v = val.trim().to_ascii_lowercase();
                        prefs.pdf_auto_crop = matches!(v.as_str(), "true" | "1" | "crop" | "auto");
                    }
                    _ => {}
                }
            }
        }
        prefs
    }

    pub fn serialize(self) -> String {
        format!(
            "size={}\nmargin={}\nspacing={}\nfamily={}\nalign={}\ntheme={}\npdf_crop={}\n",
            self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
            self.margin.as_str(),
            self.spacing.as_str(),
            self.font_family.as_str(),
            self.alignment.as_str(),
            if self.night_mode { "night" } else { "light" },
            if self.pdf_auto_crop { "true" } else { "false" },
        )
    }

    pub const fn line_step(self) -> i32 {
        self.font_size + self.spacing.extra_px()
    }

    pub const fn text_width(self) -> i32 {
        let w = SCREEN_W - 2 * self.margin.px();
        if w < 200 { 200 } else { w }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub height: i32,
    pub show_layout_bar: bool,
}

impl Layout {
    pub const fn new(height: i32, show_layout_bar: bool) -> Self {
        Self {
            height,
            show_layout_bar,
        }
    }

    pub const fn fullscreen(self) -> bool {
        self.height > APP_HEIGHT
    }

    pub const fn layout_bar_visible(self) -> bool {
        self.show_layout_bar && !self.fullscreen()
    }

    /// Full-width reading canvas `(x, y, w, h)` covering margins as well.
    pub const fn canvas_rect(self) -> (i32, i32, i32, i32) {
        if self.fullscreen() {
            let h = self.height - FULLSCREEN_STATUS_H;
            (0, 0, SCREEN_W, if h < 1 { 1 } else { h })
        } else {
            let top = if self.show_layout_bar { 274 } else { 88 };
            let bottom = self.height - 120;
            let h = bottom - top;
            (0, top, SCREEN_W, if h < 1 { 1 } else { h })
        }
    }

    pub const fn text_origin_y(self) -> i32 {
        let (_, y, _, _) = self.canvas_rect();
        y + 14
    }

    pub fn rows(self, prefs: ReaderPrefs) -> usize {
        let (_, _, _, h) = self.canvas_rect();
        let usable = (h - 28).max(1);
        (usable / prefs.line_step()).max(1) as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasGesture {
    Previous,
    Next,
    ToggleFullscreen,
    BrightnessUp,
    BrightnessDown,
}

/// Classify a touch press/release on the full-width reading canvas:
/// - Left-edge vertical swipe (`down_x < 95 && |dy| > 45 && |dy| > 1.5 * |dx|`):
///   up (`dy < 0`) => BrightnessUp, down (`dy > 0`) => BrightnessDown.
/// - Horizontal swipe (`|dx| > 60 && |dx| > 1.4 * |dy|`): left => Next, right => Previous.
/// - Tap: left third (`x < 220`) => Previous, right third (`x > 538`) => Next, center => Fullscreen.
pub fn classify_gesture(down_x: i32, down_y: i32, up_x: i32, up_y: i32) -> CanvasGesture {
    let dx = up_x - down_x;
    let dy = up_y - down_y;
    let adx = dx.abs();
    let ady = dy.abs();
    if down_x < 95 && ady > 45 && ady * 2 > adx * 3 {
        if dy < 0 {
            CanvasGesture::BrightnessUp
        } else {
            CanvasGesture::BrightnessDown
        }
    } else if adx > 60 && adx * 10 > ady * 14 {
        if dx < 0 {
            CanvasGesture::Next
        } else {
            CanvasGesture::Previous
        }
    } else if up_x < 220 {
        CanvasGesture::Previous
    } else if up_x > 538 {
        CanvasGesture::Next
    } else {
        CanvasGesture::ToggleFullscreen
    }
}

/// Step frontlight percentage by `delta`, clamped to `0..=100`.
pub fn step_brightness(current: u8, delta: i8) -> u8 {
    (i16::from(current) + i16::from(delta)).clamp(0, 100) as u8
}

/// Rolling page-turn reading pace estimator ignoring very short flips (< 2 s)
/// and idle pauses (> 5 min).
#[derive(Clone, Debug, Default)]
pub struct ReadingPace {
    last_turn: Option<Instant>,
    intervals_secs: VecDeque<f64>,
}

#[derive(Clone, Copy, Debug)]
pub struct StatusInfo<'a> {
    pub chapter_label: &'a str,
    pub page_num: usize,
    pub total_pages: usize,
    pub pct: u8,
    pub remaining_book_pages: usize,
    pub multi_chapter: bool,
    pub compact: bool,
}

impl ReadingPace {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_clock(&mut self, now: Instant) {
        self.last_turn = Some(now);
    }

    pub fn record_turn(&mut self, now: Instant) {
        if let Some(prev) = self.last_turn
            && let Some(dur) = now.checked_duration_since(prev)
        {
            self.record_interval(dur.as_secs_f64());
        }
        self.last_turn = Some(now);
    }

    pub fn record_interval(&mut self, secs: f64) {
        if (PACE_MIN_SECS..=PACE_MAX_SECS).contains(&secs) {
            if self.intervals_secs.len() >= PACE_WINDOW {
                self.intervals_secs.pop_front();
            }
            self.intervals_secs.push_back(secs);
        }
    }

    pub fn secs_per_page(&self) -> Option<f64> {
        if self.intervals_secs.is_empty() {
            return None;
        }
        let sum: f64 = self.intervals_secs.iter().sum();
        Some(sum / self.intervals_secs.len() as f64)
    }

    pub fn eta_minutes(&self, remaining_pages: usize) -> Option<u32> {
        let spp = self.secs_per_page()?;
        if remaining_pages == 0 {
            return Some(0);
        }
        let mins = (remaining_pages as f64 * spp / 60.0).round() as u32;
        Some(mins.max(1))
    }

    pub fn format_eta(mins: u32) -> String {
        if mins == 0 {
            "<1m".to_owned()
        } else if mins < 60 {
            format!("{mins}m")
        } else {
            let h = mins / 60;
            let m = mins % 60;
            if m == 0 {
                format!("{h}h")
            } else {
                format!("{h}h{m:02}m")
            }
        }
    }

    pub fn format_status(&self, info: &StatusInfo<'_>) -> String {
        let rem_ch = info.total_pages.saturating_sub(info.page_num);
        if let Some(ch_mins) = self.eta_minutes(rem_ch) {
            let ch_eta = Self::format_eta(ch_mins);
            if info.compact {
                if rem_ch == 0 {
                    return format!("{} · End of ch · {}%", info.chapter_label, info.pct);
                }
                return format!("Ch {rem_ch}p (~{ch_eta}) · {}%", info.pct);
            }
            if info.multi_chapter {
                let book_eta = self
                    .eta_minutes(info.remaining_book_pages)
                    .map(Self::format_eta)
                    .unwrap_or_else(|| ch_eta.clone());
                if rem_ch == 0 {
                    format!(
                        "{} · End of ch · Book ~{book_eta} · {}%",
                        info.chapter_label, info.pct
                    )
                } else {
                    format!(
                        "{} · Ch {rem_ch}p (~{ch_eta}) · Book ~{book_eta} · {}%",
                        info.chapter_label, info.pct
                    )
                }
            } else if rem_ch == 0 {
                format!("{} · Last page · {}%", info.chapter_label, info.pct)
            } else {
                format!(
                    "{} · {rem_ch}p left (~{ch_eta}) · {}%",
                    info.chapter_label, info.pct
                )
            }
        } else {
            format!(
                "{} · Page {}/{} · {}%",
                info.chapter_label, info.page_num, info.total_pages, info.pct
            )
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub chapter: usize,
    pub chapter_title: String,
    pub char_offset: usize,
    pub snippet: String,
}

/// Case-insensitive full-text search returning up to `limit` matches with contextual snippets.
pub fn search_text_matches(
    chapter: usize,
    chapter_title: &str,
    text: &str,
    query: &str,
    limit: usize,
) -> Vec<SearchMatch> {
    let q_chars: Vec<char> = query.trim().chars().flat_map(char::to_lowercase).collect();
    if q_chars.is_empty() || limit == 0 {
        return Vec::new();
    }

    // Build parallel vectors of (original char index, lowercased char) and original chars
    // so Unicode case folding (which can expand 1 char into 2) stays 100% panic-free.
    let orig_chars: Vec<char> = text.chars().collect();
    let mut lowered: Vec<(usize, char)> = Vec::with_capacity(orig_chars.len());
    for (orig_idx, &ch) in orig_chars.iter().enumerate() {
        for lc in ch.to_lowercase() {
            lowered.push((orig_idx, lc));
        }
    }

    let qlen = q_chars.len();
    if lowered.len() < qlen {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut i = 0usize;
    while i + qlen <= lowered.len() && out.len() < limit {
        let mut matched = true;
        for j in 0..qlen {
            if lowered[i + j].1 != q_chars[j] {
                matched = false;
                break;
            }
        }
        if matched {
            let start_char = lowered[i].0;
            let end_char = lowered[i + qlen - 1].0 + 1;
            let ctx_start = start_char.saturating_sub(26);
            let ctx_end = (end_char + 46).min(orig_chars.len());
            let raw_ctx: String = orig_chars[ctx_start..ctx_end].iter().collect();
            let collapsed = make_snippet(&raw_ctx, 76);
            let snippet = if ctx_start > 0 {
                format!("...{collapsed}")
            } else {
                collapsed
            };
            out.push(SearchMatch {
                chapter,
                chapter_title: chapter_title.to_owned(),
                char_offset: start_char,
                snippet,
            });
            i += qlen;
        } else {
            i += 1;
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookFormat {
    Epub,
    Txt,
    Cbz,
    Pdf,
}

impl BookFormat {
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("epub") => Self::Epub,
            Some("cbz") => Self::Cbz,
            Some("pdf") => Self::Pdf,
            _ => Self::Txt,
        }
    }

    pub const fn badge(self) -> &'static str {
        match self {
            Self::Epub => "EPUB",
            Self::Txt => "TXT",
            Self::Cbz => "CBZ",
            Self::Pdf => "PDF",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    pub label: String,
    pub chapter: usize,
    pub anchor: usize,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    pub chapter: usize,
    pub page: usize,
    pub anchor: usize,
    pub snippet: String,
}

pub fn bookmarks_path(path: &Path) -> PathBuf {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    paths::state().join(format!("bookmarks-{:016x}", h.finish()))
}

pub fn make_snippet(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (count, ch) in collapsed.chars().enumerate() {
        if count >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

pub fn parse_bookmarks(raw: &str) -> Vec<Bookmark> {
    let mut out = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.splitn(4, '\t').collect();
        if parts.len() == 4
            && let (Ok(chapter), Ok(page), Ok(anchor)) = (
                parts[0].parse::<usize>(),
                parts[1].parse::<usize>(),
                parts[2].parse::<usize>(),
            )
        {
            out.push(Bookmark {
                chapter,
                page,
                anchor,
                snippet: parts[3].trim().to_owned(),
            });
        } else if parts.len() == 3
            && let (Ok(chapter), Ok(page)) = (parts[0].parse::<usize>(), parts[1].parse::<usize>())
        {
            out.push(Bookmark {
                chapter,
                page,
                anchor: 0,
                snippet: parts[2].trim().to_owned(),
            });
        }
    }
    out
}

pub fn format_bookmarks(bookmarks: &[Bookmark]) -> String {
    let mut out = String::new();
    for bm in bookmarks {
        let clean = bm.snippet.replace(['\t', '\r', '\n'], " ");
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            bm.chapter, bm.page, bm.anchor, clean
        ));
    }
    out
}

pub fn reading_percent(chapter: usize, chapters: usize, page: usize, pages: usize) -> u8 {
    let chapters = chapters.max(1);
    let pages = pages.max(1);
    let chapter = chapter.min(chapters - 1);
    let page = page.min(pages - 1);
    let chapter_frac = (page + 1) as f64 / pages as f64;
    let overall = (chapter as f64 + chapter_frac) / chapters as f64;
    (overall * 100.0).round().clamp(0.0, 100.0) as u8
}

pub fn parse_progress_percent(raw: &str) -> Option<u8> {
    raw.split_whitespace()
        .nth(4)
        .and_then(|s| s.parse::<usize>().ok())
        .map(|p| p.min(100) as u8)
}

/// Filter out directories, macOS AppleDouble/resource forks, and non-image files.
pub fn is_cbz_image_entry(name: &str) -> bool {
    if name.ends_with('/') || name.ends_with('\\') {
        return false;
    }
    if name
        .split(['/', '\\'])
        .any(|seg| seg == "__MACOSX" || seg.starts_with('.'))
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".png")
}

/// Numeric-aware natural ordering so `page2.jpg` sorts before `page10.jpg`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut ia, mut ib) = (0usize, 0usize);
    while ia < ab.len() && ib < bb.len() {
        let ca = ab[ia];
        let cb = bb[ib];
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let sa = ia;
            while ia < ab.len() && ab[ia].is_ascii_digit() {
                ia += 1;
            }
            let sb = ib;
            while ib < bb.len() && bb[ib].is_ascii_digit() {
                ib += 1;
            }
            let na = trim_leading_zeros(&ab[sa..ia]);
            let nb = trim_leading_zeros(&bb[sb..ib]);
            match na.len().cmp(&nb.len()).then_with(|| na.cmp(nb)) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
        let la = ca.to_ascii_lowercase();
        let lb = cb.to_ascii_lowercase();
        match la.cmp(&lb) {
            Ordering::Equal => {
                ia += 1;
                ib += 1;
            }
            ord => return ord,
        }
    }
    ab.len().cmp(&bb.len()).then_with(|| a.cmp(b))
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_nonzero = digits.iter().position(|&b| b != b'0');
    match first_nonzero {
        Some(idx) => &digits[idx..],
        None => b"0",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortMode {
    Recent,
    Title,
}

impl SortMode {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Recent => Self::Title,
            Self::Title => Self::Recent,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Recent => "Sort: Recent",
            Self::Title => "Sort: Title",
        }
    }
}

pub fn sort_library_paths<F>(
    files: &mut [PathBuf],
    sort: SortMode,
    recent: &[PathBuf],
    mut title_of: F,
) where
    F: FnMut(&Path) -> String,
{
    let titles: HashMap<PathBuf, String> = files
        .iter()
        .map(|p| (p.clone(), title_of(p).to_ascii_lowercase()))
        .collect();
    match sort {
        SortMode::Title => {
            files.sort_by(|a, b| {
                let ta = titles.get(a).map(String::as_str).unwrap_or("");
                let tb = titles.get(b).map(String::as_str).unwrap_or("");
                natural_cmp(ta, tb).then_with(|| a.cmp(b))
            });
        }
        SortMode::Recent => {
            let ranks: HashMap<&Path, usize> = recent
                .iter()
                .enumerate()
                .map(|(idx, p)| (p.as_path(), idx))
                .collect();
            files.sort_by(|a, b| {
                let ra = ranks.get(a.as_path()).copied().unwrap_or(usize::MAX);
                let rb = ranks.get(b.as_path()).copied().unwrap_or(usize::MAX);
                ra.cmp(&rb).then_with(|| {
                    let ta = titles.get(a).map(String::as_str).unwrap_or("");
                    let tb = titles.get(b).map(String::as_str).unwrap_or("");
                    natural_cmp(ta, tb).then_with(|| a.cmp(b))
                })
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort_orders_comic_pages_numerically() {
        let mut names = vec![
            "page10.jpg",
            "page2.jpg",
            "page1.jpg",
            "page20.jpg",
            "page3.png",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "page1.jpg",
                "page2.jpg",
                "page3.png",
                "page10.jpg",
                "page20.jpg"
            ]
        );
    }

    #[test]
    fn cbz_entry_filter_skips_macos_junk_and_dirs() {
        assert!(is_cbz_image_entry("ch01/page01.JPG"));
        assert!(is_cbz_image_entry("cover.png"));
        assert!(is_cbz_image_entry("001.jpeg"));
        assert!(!is_cbz_image_entry("ch01/"));
        assert!(!is_cbz_image_entry("__MACOSX/page01.jpg"));
        assert!(!is_cbz_image_entry("ch01/._page01.jpg"));
        assert!(!is_cbz_image_entry("ComicInfo.xml"));
    }

    #[test]
    fn gestures_handle_left_edge_brightness_swipes_and_thirds() {
        // Left-edge vertical brightness swipes (x < 95, |dy| > 45, |dy| > 1.5 * |dx|)
        assert_eq!(
            classify_gesture(40, 500, 48, 360),
            CanvasGesture::BrightnessUp
        );
        assert_eq!(
            classify_gesture(60, 200, 52, 320),
            CanvasGesture::BrightnessDown
        );
        // Too far right (x >= 95) is NOT a brightness swipe
        assert_eq!(
            classify_gesture(110, 500, 110, 360),
            CanvasGesture::Previous
        );
        // Horizontal swipe starting on left edge still flips page
        assert_eq!(classify_gesture(40, 400, 260, 410), CanvasGesture::Previous);
        // Horizontal swipes
        assert_eq!(classify_gesture(520, 400, 180, 415), CanvasGesture::Next);
        assert_eq!(
            classify_gesture(180, 400, 520, 410),
            CanvasGesture::Previous
        );
        // Steep vertical drag in center -> ToggleFullscreen
        assert_eq!(
            classify_gesture(380, 200, 450, 500),
            CanvasGesture::ToggleFullscreen
        );
        // Taps across full width including left & right margins
        assert_eq!(classify_gesture(12, 400, 12, 400), CanvasGesture::Previous);
        assert_eq!(
            classify_gesture(219, 400, 219, 400),
            CanvasGesture::Previous
        );
        assert_eq!(
            classify_gesture(220, 400, 220, 400),
            CanvasGesture::ToggleFullscreen
        );
        assert_eq!(
            classify_gesture(538, 400, 538, 400),
            CanvasGesture::ToggleFullscreen
        );
        assert_eq!(classify_gesture(539, 400, 539, 400), CanvasGesture::Next);
        assert_eq!(classify_gesture(750, 400, 750, 400), CanvasGesture::Next);

        assert_eq!(step_brightness(50, 10), 60);
        assert_eq!(step_brightness(95, 10), 100);
        assert_eq!(step_brightness(5, -10), 0);
    }

    #[test]
    fn reading_pace_filters_outliers_and_estimates_eta() {
        let mut pace = ReadingPace::new();
        assert_eq!(pace.secs_per_page(), None);
        assert_eq!(pace.eta_minutes(12), None);

        // Ignored: too fast (< 2s) and idle pause (> 5 min)
        pace.record_interval(0.8);
        pace.record_interval(420.0);
        assert_eq!(pace.secs_per_page(), None);

        // Valid intervals: 30s, 50s => avg 40s/page => 12 pages = 480s = 8m
        pace.record_interval(30.0);
        pace.record_interval(50.0);
        assert_eq!(pace.secs_per_page(), Some(40.0));
        assert_eq!(pace.eta_minutes(12), Some(8));
        assert_eq!(ReadingPace::format_eta(8), "8m");
        assert_eq!(ReadingPace::format_eta(125), "2h05m");

        let compact = pace.format_status(&StatusInfo {
            chapter_label: "Chapter 2",
            page_num: 3,
            total_pages: 15,
            pct: 34,
            remaining_book_pages: 90,
            multi_chapter: true,
            compact: true,
        });
        assert_eq!(compact, "Ch 12p (~8m) · 34%");
        let full = pace.format_status(&StatusInfo {
            chapter_label: "Chapter 2",
            page_num: 3,
            total_pages: 15,
            pct: 34,
            remaining_book_pages: 90,
            multi_chapter: true,
            compact: false,
        });
        assert!(full.contains("Ch 12p (~8m)"));
        assert!(full.contains("Book ~1h"));
    }

    #[test]
    fn in_book_search_is_case_insensitive_and_extracts_snippets() {
        let text = "The fog rolled over the harbor. Foghorns sounded across the cold bay. FOG lifted at noon.";
        let hits = search_text_matches(2, "Chapter 3", text, "fog", 10);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].chapter, 2);
        assert_eq!(hits[0].chapter_title, "Chapter 3");
        assert_eq!(hits[0].char_offset, 4);
        assert!(hits[0].snippet.contains("fog rolled"));
        assert!(hits[2].snippet.contains("FOG lifted"));

        let capped = search_text_matches(0, "Txt", text, "fog", 2);
        assert_eq!(capped.len(), 2);
    }

    #[test]
    fn fullscreen_gives_substantially_more_rows_and_hides_layout_bar() {
        let prefs = ReaderPrefs::default();
        let normal = Layout::new(APP_HEIGHT, false);
        let with_bar = Layout::new(APP_HEIGHT, true);
        let full = Layout::new(1024, true);

        assert!(!normal.fullscreen());
        assert!(full.fullscreen());
        assert!(with_bar.layout_bar_visible());
        assert!(!full.layout_bar_visible());
        assert!(full.rows(prefs) > normal.rows(prefs));
        assert!(normal.rows(prefs) > with_bar.rows(prefs));
        assert_eq!(
            full.canvas_rect(),
            (0, 0, SCREEN_W, 1024 - FULLSCREEN_STATUS_H)
        );
    }

    #[test]
    fn reader_prefs_round_trip_and_backwards_compatible() {
        let prefs = ReaderPrefs {
            font_size: 34,
            margin: Margin::Wide,
            spacing: LineSpacing::Relaxed,
            font_family: FontFamily::Mono,
            alignment: TextAlign::Justified,
            night_mode: true,
            pdf_auto_crop: true,
        };
        let encoded = prefs.serialize();
        assert_eq!(ReaderPrefs::parse(&encoded), prefs);

        // Legacy 3-key file parses cleanly with defaults for new keys
        let clamped = ReaderPrefs::parse("size=99\nmargin=narrow\nspacing=compact\n");
        assert_eq!(clamped.font_size, MAX_FONT_SIZE);
        assert_eq!(clamped.margin, Margin::Narrow);
        assert_eq!(clamped.spacing, LineSpacing::Compact);
        assert_eq!(clamped.font_family, FontFamily::Sans);
        assert_eq!(clamped.alignment, TextAlign::Left);
        assert!(!clamped.night_mode);
        assert!(!clamped.pdf_auto_crop);
    }

    #[test]
    fn bookmarks_round_trip_and_handle_legacy_three_fields() {
        let items = vec![
            Bookmark {
                chapter: 2,
                page: 5,
                anchor: 80,
                snippet: "The ferry left at dawn.".to_owned(),
            },
            Bookmark {
                chapter: 4,
                page: 1,
                anchor: 16,
                snippet: "Fog rolled across the pier.".to_owned(),
            },
        ];
        let text = format_bookmarks(&items);
        assert_eq!(parse_bookmarks(&text), items);

        let legacy = "1\t3\tLegacy bookmark\n";
        assert_eq!(
            parse_bookmarks(legacy),
            vec![Bookmark {
                chapter: 1,
                page: 3,
                anchor: 0,
                snippet: "Legacy bookmark".to_owned(),
            }]
        );
    }

    #[test]
    fn reading_percent_is_bounded_and_monotonic() {
        assert_eq!(reading_percent(0, 1, 0, 10), 10);
        assert_eq!(reading_percent(0, 1, 9, 10), 100);
        assert_eq!(reading_percent(0, 4, 0, 2), 13);
        assert_eq!(reading_percent(3, 4, 1, 2), 100);
        assert_eq!(parse_progress_percent("1 2 28 32 67"), Some(67));
        assert_eq!(parse_progress_percent("1 2 28 32"), None);
    }

    #[test]
    fn book_format_recognizes_pdf_epub_cbz_txt() {
        assert_eq!(BookFormat::from_path(Path::new("a.pdf")), BookFormat::Pdf);
        assert_eq!(BookFormat::from_path(Path::new("a.PDF")), BookFormat::Pdf);
        assert_eq!(BookFormat::from_path(Path::new("a.epub")), BookFormat::Epub);
        assert_eq!(BookFormat::from_path(Path::new("a.cbz")), BookFormat::Cbz);
        assert_eq!(BookFormat::from_path(Path::new("a.txt")), BookFormat::Txt);
        assert_eq!(BookFormat::Pdf.badge(), "PDF");
    }

    #[test]
    fn library_sort_orders_by_recent_or_title() {
        let a = PathBuf::from("/books/Zebra.epub");
        let b = PathBuf::from("/books/Alpha.txt");
        let c = PathBuf::from("/books/Middle.cbz");
        let mut list = vec![a.clone(), b.clone(), c.clone()];

        sort_library_paths(&mut list, SortMode::Recent, &[c.clone(), a.clone()], |p| {
            p.file_stem().unwrap().to_string_lossy().into_owned()
        });
        assert_eq!(list, vec![c.clone(), a.clone(), b.clone()]);

        sort_library_paths(&mut list, SortMode::Title, &[c.clone(), a.clone()], |p| {
            p.file_stem().unwrap().to_string_lossy().into_owned()
        });
        assert_eq!(list, vec![b, c, a]);
    }
}
