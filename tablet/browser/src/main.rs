//! Touch-first, privilege-separated Folio Browser shell (`folio-browser`).
//!
//! This trusted UI process NEVER parses untrusted HTML, CSS, JavaScript, images, or TLS.
//! All web content runs inside `/usr/lib/folio/netsurf-folio` under Linux namespaces,
//! Landlock LSM, seccomp-BPF, `RLIMIT_AS`, and UID/GID 65534 (`nobody`).
mod bookmarks;
mod downloads;
mod ipc;
mod sandbox;

use anyhow::Result;
use bookmarks::{
    Bookmark, add_bookmark, default_bookmarks, is_bookmarked, load_bookmarks, remove_bookmark,
    save_bookmarks,
};
use downloads::{
    DownloadManager, DownloadOutcome, MAX_DOWNLOAD_BYTES, downloads_dir, format_bytes,
    save_to_books,
};
use fltk::{
    app,
    button::Button,
    draw,
    enums::{Align, CallbackTrigger, Color, ColorDepth, Event, Font, FrameType, Key},
    frame::Frame,
    input::Input,
    prelude::*,
    window::Window,
};
use folio_core::TextFont;
use folio_eink_client::Intent;
use folio_protocol::{Command, send};
use ipc::{
    DirtyRect, EngineCommand, EngineEvent, EngineSandboxFlags, MAX_ZOOM_PERCENT, MIN_ZOOM_PERCENT,
    RawFrame, SpecialKey, normalize_url, rgbx_rect_to_l8,
};
use sandbox::{ParentSandboxStatus, SandboxEngine, ignore_sigpipe};
use std::{
    cell::RefCell,
    env, fs,
    os::fd::OwnedFd,
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

const APP_W: i32 = 758;
const APP_H: i32 = 888;
const TOP_BAR_H: i32 = 56;
const BOTTOM_BAR_H: i32 = 52;
const VIEW_Y: i32 = TOP_BAR_H;
const VIEW_W: i32 = APP_W;
const VIEW_H: i32 = APP_H - TOP_BAR_H - BOTTOM_BAR_H;

const TAP_SLOP_PX: i32 = 18;
const FLICK_THRESHOLD_PX: i32 = 140;
const SCROLL_DEBOUNCE_MS: u64 = 120;
const PAGE_SCROLL_PCT: i32 = 85;
const ZOOM_STEP: i32 = 10;

const HOME_CARDS_PER_PAGE: usize = 8;
const BOOKMARKS_PER_PAGE: usize = 6;
const DOWNLOADS_PER_PAGE: usize = 5;

#[derive(Clone)]
enum UiMsg {
    Back,
    Forward,
    ReloadOrStop,
    StartUrlEdit,
    SubmitUrl(String),
    CancelUrlEdit,
    ToggleStar,
    OpenMenu,
    CloseOverlay,
    OpenBookmarks(usize),
    RemoveBookmarkUrl(String),
    ResetBookmarks,
    OpenDownloads(usize),
    DeleteDownload(PathBuf),
    SaveDownloadToBooks(PathBuf),
    OpenSecurity,
    RestartSandbox,
    NavigateTo(String),
    HomePage(usize),
    GoHome,
    PageUp,
    PageDown,
    ZoomDelta(i32),
    ZoomReset,
    ToggleJs,
    SetFont(TextFont),
    CleanScreen,
    ViewportTap { x: i32, y: i32 },
    ViewportScroll { dx: i32, dy: i32 },
    ViewportKey { ucs4: u32, special: SpecialKey },
    WindowResized { width: i32, height: i32 },
    DismissBanner,
    EngineEvent { generation: u64, event: EngineEvent },
    EngineDisconnected { generation: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageMode {
    Home { page: usize },
    Web,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Overlay {
    None,
    Menu,
    Bookmarks { page: usize },
    Downloads { page: usize },
    Security,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GestureOutcome {
    None,
    Tap { x: i32, y: i32 },
    Scroll { dx: i32, dy: i32 },
}

struct TouchGesture {
    active: bool,
    dragging: bool,
    start_x: i32,
    start_y: i32,
    last_x: i32,
    last_y: i32,
    pending_dx: i32,
    pending_dy: i32,
    sent_dy: i32,
    last_emit: Instant,
}

impl TouchGesture {
    fn new() -> Self {
        Self {
            active: false,
            dragging: false,
            start_x: 0,
            start_y: 0,
            last_x: 0,
            last_y: 0,
            pending_dx: 0,
            pending_dy: 0,
            sent_dy: 0,
            last_emit: Instant::now(),
        }
    }

    fn on_push(&mut self, x: i32, y: i32, now: Instant) {
        self.active = true;
        self.dragging = false;
        self.start_x = x;
        self.start_y = y;
        self.last_x = x;
        self.last_y = y;
        self.pending_dx = 0;
        self.pending_dy = 0;
        self.sent_dy = 0;
        self.last_emit = now;
    }

    fn on_drag(&mut self, x: i32, y: i32, now: Instant) -> GestureOutcome {
        if !self.active {
            return GestureOutcome::None;
        }
        let total_dx = x - self.start_x;
        let total_dy = y - self.start_y;
        if !self.dragging {
            if total_dx * total_dx + total_dy * total_dy < TAP_SLOP_PX * TAP_SLOP_PX {
                return GestureOutcome::None;
            }
            self.dragging = true;
            // Finger moving up (y decreasing) scrolls page content down (+dy).
            self.pending_dx += self.start_x - x;
            self.pending_dy += self.start_y - y;
            self.last_x = x;
            self.last_y = y;
        } else {
            self.pending_dx += self.last_x - x;
            self.pending_dy += self.last_y - y;
            self.last_x = x;
            self.last_y = y;
        }

        if now.duration_since(self.last_emit) >= Duration::from_millis(SCROLL_DEBOUNCE_MS)
            && (self.pending_dx != 0 || self.pending_dy != 0)
        {
            let dx = self.pending_dx;
            let dy = self.pending_dy;
            self.pending_dx = 0;
            self.pending_dy = 0;
            self.sent_dy += dy;
            self.last_emit = now;
            return GestureOutcome::Scroll { dx, dy };
        }
        GestureOutcome::None
    }

    fn on_release(&mut self, x: i32, y: i32, view_h: i32) -> GestureOutcome {
        if !self.active {
            return GestureOutcome::None;
        }
        self.active = false;
        let move_dx = x - self.start_x;
        let move_dy = y - self.start_y;
        if !self.dragging && move_dx * move_dx + move_dy * move_dy < TAP_SLOP_PX * TAP_SLOP_PX {
            return GestureOutcome::Tap { x, y };
        }

        self.pending_dx += self.last_x - x;
        self.pending_dy += self.last_y - y;

        // Vertical flick >= 140 px snaps to a crisp 85% page scroll in the flick direction.
        let total_scroll_dy = self.start_y - y;
        let total_scroll_dx = self.start_x - x;
        if total_scroll_dy.abs() >= FLICK_THRESHOLD_PX
            && total_scroll_dy.abs() >= total_scroll_dx.abs() * 2
        {
            let page_step = (view_h * PAGE_SCROLL_PCT / 100).max(120);
            let target_dy = if total_scroll_dy > 0 {
                page_step
            } else {
                -page_step
            };
            let remaining = target_dy - self.sent_dy;
            if remaining != 0 {
                return GestureOutcome::Scroll {
                    dx: 0,
                    dy: remaining,
                };
            }
            return GestureOutcome::None;
        }

        if self.pending_dx != 0 || self.pending_dy != 0 {
            return GestureOutcome::Scroll {
                dx: self.pending_dx,
                dy: self.pending_dy,
            };
        }
        GestureOutcome::None
    }
}

struct WebRenderState {
    gray_buf: Vec<u8>,
    view_w: usize,
    view_h: usize,
    has_frame: bool,
    engine_dead: bool,
    dead_reason: String,
    url: String,
    title: String,
    loading: bool,
    sandbox_strong: bool,
    banner: String,
    banner_opens_downloads: bool,
}

impl WebRenderState {
    fn new(w: usize, h: usize) -> Self {
        Self {
            gray_buf: vec![0xffu8; w * h],
            view_w: w,
            view_h: h,
            has_frame: false,
            engine_dead: false,
            dead_reason: String::new(),
            url: "about:home".to_string(),
            title: String::new(),
            loading: false,
            sandbox_strong: true,
            banner: String::new(),
            banner_opens_downloads: false,
        }
    }

    fn clear_framebuffer(&mut self) {
        self.gray_buf.fill(0xff);
        self.has_frame = false;
    }
}

type SharedRender = Rc<RefCell<WebRenderState>>;

struct WebChrome {
    back_btn: Button,
    fwd_btn: Button,
    reload_btn: Button,
    url_btn: Option<Button>,
    star_btn: Button,
    viewport: Frame,
    zoom_btn: Button,
    js_btn: Button,
}

struct BrowserState {
    mode: PageMode,
    overlay: Overlay,
    editing_url: bool,
    url: String,
    title: String,
    loading: bool,
    can_back: bool,
    can_fwd: bool,
    text_input_active: bool,
    zoom: i32,
    js_enabled: bool,
    font_mode: TextFont,
    bookmarks: Vec<Bookmark>,
    downloads: DownloadManager,
    engine: Option<SandboxEngine>,
    generation: u64,
    last_parent_status: ParentSandboxStatus,
    last_engine_status: EngineSandboxFlags,
    overlay_notice: String,
    render: SharedRender,
}

impl BrowserState {
    fn new() -> Self {
        let render = Rc::new(RefCell::new(WebRenderState::new(
            VIEW_W as usize,
            VIEW_H as usize,
        )));
        Self {
            mode: PageMode::Home { page: 0 },
            overlay: Overlay::None,
            editing_url: false,
            url: "about:home".to_string(),
            title: String::new(),
            loading: false,
            can_back: false,
            can_fwd: false,
            text_input_active: false,
            zoom: 100,
            js_enabled: false,
            font_mode: folio_core::read_text_font(TextFont::Web),
            bookmarks: load_bookmarks(),
            downloads: DownloadManager::new(downloads_dir()),
            engine: None,
            generation: 0,
            last_parent_status: ParentSandboxStatus::default(),
            last_engine_status: EngineSandboxFlags::default(),
            overlay_notice: String::new(),
            render,
        }
    }

    fn sync_render_meta(&self) {
        let mut r = self.render.borrow_mut();
        r.url.clone_from(&self.url);
        r.title.clone_from(&self.title);
        r.loading = self.loading;
        r.sandbox_strong = if self.engine.is_some() {
            self.last_parent_status.is_strong(self.last_engine_status)
        } else {
            true
        };
    }

    fn set_banner(&self, text: impl Into<String>, opens_downloads: bool) {
        let mut r = self.render.borrow_mut();
        r.banner = text.into();
        r.banner_opens_downloads = opens_downloads;
    }

    fn is_web_url(&self) -> bool {
        self.url.starts_with("http://") || self.url.starts_with("https://")
    }

    fn current_is_bookmarked(&self) -> bool {
        self.is_web_url() && is_bookmarked(&self.bookmarks, &self.url)
    }

    fn ensure_engine(&mut self, sender: app::Sender<UiMsg>) -> Result<()> {
        if let Some(eng) = self.engine.as_mut()
            && eng.is_alive()
        {
            return Ok(());
        }
        self.downloads.abort_all();
        self.engine = None;

        match SandboxEngine::spawn(VIEW_W, VIEW_H, self.js_enabled, self.font_mode) {
            Ok(mut engine) => {
                self.generation = self.generation.wrapping_add(1);
                let gen_id = self.generation;
                self.last_parent_status = engine.parent_status();
                self.last_engine_status = engine.engine_status();
                let reader_fd = engine.clone_ipc_reader_fd()?;
                spawn_ipc_reader(reader_fd, gen_id, sender);
                if self.zoom != 100 {
                    let _ = engine.send_cmd(&EngineCommand::Zoom(self.zoom));
                }
                self.engine = Some(engine);
                {
                    let mut r = self.render.borrow_mut();
                    r.engine_dead = false;
                    r.dead_reason.clear();
                    r.clear_framebuffer();
                }
                self.sync_render_meta();
                Ok(())
            }
            Err(err) => {
                let mut r = self.render.borrow_mut();
                r.engine_dead = true;
                r.dead_reason = err.to_string();
                Err(err)
            }
        }
    }

    fn restart_engine(&mut self, sender: app::Sender<UiMsg>) -> Result<()> {
        self.downloads.abort_all();
        self.loading = false;
        self.text_input_active = false;
        let _ = send(&Command::Input(false));

        let result = if let Some(eng) = self.engine.as_mut() {
            eng.restart(VIEW_W, VIEW_H, self.js_enabled, self.font_mode)
        } else {
            SandboxEngine::spawn(VIEW_W, VIEW_H, self.js_enabled, self.font_mode).map(|eng| {
                self.engine = Some(eng);
            })
        };

        match result {
            Ok(()) => {
                self.generation = self.generation.wrapping_add(1);
                let gen_id = self.generation;
                if let Some(eng) = self.engine.as_mut() {
                    self.last_parent_status = eng.parent_status();
                    self.last_engine_status = eng.engine_status();
                    let reader_fd = eng.clone_ipc_reader_fd()?;
                    spawn_ipc_reader(reader_fd, gen_id, sender);
                    if self.zoom != 100 {
                        let _ = eng.send_cmd(&EngineCommand::Zoom(self.zoom));
                    }
                }
                {
                    let mut r = self.render.borrow_mut();
                    r.engine_dead = false;
                    r.dead_reason.clear();
                    r.clear_framebuffer();
                }
                self.sync_render_meta();
                Ok(())
            }
            Err(err) => {
                self.engine = None;
                let mut r = self.render.borrow_mut();
                r.engine_dead = true;
                r.dead_reason = err.to_string();
                Err(err)
            }
        }
    }

    fn send_engine(&mut self, cmd: EngineCommand) {
        if let Some(eng) = self.engine.as_mut()
            && let Err(err) = eng.send_cmd(&cmd)
        {
            eng.mark_dead();
            self.loading = false;
            self.text_input_active = false;
            let _ = send(&Command::Input(false));
            let mut r = self.render.borrow_mut();
            r.engine_dead = true;
            r.dead_reason = err.to_string();
        }
    }
}

fn spawn_ipc_reader(fd: OwnedFd, generation: u64, sender: app::Sender<UiMsg>) {
    let _ = thread::Builder::new()
        .name("folio-ipc-rx".into())
        .spawn(move || {
            let mut file = fs::File::from(fd);
            loop {
                match RawFrame::read_from(&mut file) {
                    Ok(frame) => match EngineEvent::from_frame(frame) {
                        Ok(event) => sender.send(UiMsg::EngineEvent { generation, event }),
                        Err(e) => eprintln!("browser ipc decode: {e}"),
                    },
                    Err(_) => {
                        sender.send(UiMsg::EngineDisconnected { generation });
                        break;
                    }
                }
            }
        });
}

fn set_intent(w: &Window, intent: Intent, clean: bool) {
    if let Err(e) = folio_eink_client::hint(w, intent, None, clean) {
        eprintln!("Optional e-paper hints unavailable: {e}");
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn display_host(url: &str) -> String {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    stripped.trim_end_matches('/').to_string()
}

fn label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, bold: bool) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    f.set_label_font(if bold {
        Font::HelveticaBold
    } else {
        Font::Helvetica
    });
    f.set_align(Align::Left | Align::Inside | Align::Clip);
    f
}

fn button(x: i32, y: i32, w: i32, h: i32, text: &str, primary: bool, size: i32) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(text);
    b.set_label_size(size);
    b.set_label_font(Font::HelveticaBold);
    b.set_frame(FrameType::BorderBox);
    b.clear_visible_focus();
    style_button(&mut b, primary, true);
    b
}

fn style_button(b: &mut Button, primary: bool, enabled: bool) {
    if primary {
        b.set_color(Color::Black);
        b.set_label_color(Color::White);
    } else {
        b.set_color(Color::White);
        b.set_label_color(if enabled {
            Color::Black
        } else {
            Color::from_rgb(150, 150, 150)
        });
    }
}

fn divider(x: i32, y: i32, w: i32, h: i32) {
    let mut bar = Frame::new(x, y, w, h, None);
    bar.set_frame(FrameType::FlatBox);
    bar.set_color(Color::Black);
}

fn draw_shield_icon(x: i32, y: i32, solid: bool) {
    draw::set_draw_color(Color::Black);
    if solid {
        draw::draw_rectf(x, y, 13, 9);
        for row in 0..6 {
            let inset = row + 1;
            let span = 13 - inset * 2;
            if span > 0 {
                draw::draw_line(x + inset, y + 9 + row, x + inset + span - 1, y + 9 + row);
            }
        }
        // Crisp white checkmark inside solid shield.
        draw::set_draw_color(Color::White);
        draw::draw_line(x + 3, y + 6, x + 5, y + 8);
        draw::draw_line(x + 5, y + 8, x + 9, y + 3);
    } else {
        draw::draw_rect(x, y, 13, 9);
        draw::draw_line(x, y + 9, x + 6, y + 14);
        draw::draw_line(x + 12, y + 9, x + 6, y + 14);
    }
}

fn draw_lock_icon(x: i32, y: i32) {
    draw::set_draw_color(Color::Black);
    draw::draw_rect(x + 2, y, 7, 7);
    draw::draw_rectf(x, y + 6, 11, 8);
}

struct TopBarWidgets {
    back_btn: Button,
    fwd_btn: Button,
    reload_btn: Button,
    url_btn: Option<Button>,
    url_input: Option<Input>,
    star_btn: Button,
}

fn paint_top_bar(state: &BrowserState, s: app::Sender<UiMsg>) -> TopBarWidgets {
    let mut back_btn = button(4, 6, 48, 44, "←", false, 22);
    style_button(&mut back_btn, false, state.can_back);
    back_btn.emit(s, UiMsg::Back);

    let mut fwd_btn = button(56, 6, 48, 44, "→", false, 22);
    style_button(&mut fwd_btn, false, state.can_fwd);
    fwd_btn.emit(s, UiMsg::Forward);

    let reload_lbl = if state.loading { "×" } else { "↻" };
    let mut reload_btn = button(108, 6, 48, 44, reload_lbl, false, 22);
    reload_btn.emit(s, UiMsg::ReloadOrStop);

    let (url_btn, url_input) = if state.editing_url {
        let mut input = Input::new(162, 6, 424, 44, None);
        input.set_frame(FrameType::BorderBox);
        input.set_text_font(Font::Helvetica);
        input.set_text_size(19);
        input.set_color(Color::White);
        input.set_text_color(Color::Black);
        if state.url != "about:home" {
            input.set_value(&state.url);
        }
        input.set_trigger(CallbackTrigger::EnterKeyAlways);
        input.set_callback(move |inp| {
            s.send(UiMsg::SubmitUrl(inp.value()));
        });
        input.handle(move |_, ev| {
            if ev == Event::Push {
                let _ = send(&Command::Input(true));
            } else if ev == Event::KeyDown && app::event_key() == Key::Escape {
                s.send(UiMsg::CancelUrlEdit);
                return true;
            }
            false
        });

        let inp_for_go = input.clone();
        let mut go_btn = button(590, 6, 56, 44, "Go", true, 19);
        go_btn.set_callback(move |_| {
            s.send(UiMsg::SubmitUrl(inp_for_go.value()));
        });

        (None, Some(input))
    } else {
        let mut bar = button(162, 6, 484, 44, "", false, 18);
        let render = Rc::clone(&state.render);
        bar.draw(move |b| {
            let r = render.borrow();
            draw::set_draw_color(Color::White);
            draw::draw_rectf(b.x(), b.y(), b.w(), b.h());
            draw::set_draw_color(Color::Black);
            draw::draw_rect(b.x(), b.y(), b.w(), b.h());

            let mut tx = b.x() + 10;
            draw_shield_icon(tx, b.y() + 14, r.sandbox_strong);
            tx += 20;

            if r.url.starts_with("https://") {
                draw_lock_icon(tx, b.y() + 14);
                tx += 18;
            }

            let text = if r.url == "about:home" {
                "Search or enter URL…".to_string()
            } else if !r.title.is_empty() {
                format!(
                    "{}  ·  {}",
                    truncate(&r.title, 26),
                    truncate(&display_host(&r.url), 24)
                )
            } else {
                truncate(&display_host(&r.url), 48)
            };
            draw::set_draw_color(Color::Black);
            draw::set_font(Font::Helvetica, 18);
            draw::draw_text2(
                &text,
                tx,
                b.y() + 2,
                (b.x() + b.w() - tx - 8).max(40),
                b.h() - 6,
                Align::Left | Align::Inside | Align::Clip,
            );

            if r.loading {
                draw::set_draw_color(Color::Black);
                draw::draw_rectf(b.x() + 1, b.y() + b.h() - 4, b.w() - 2, 3);
            }
        });
        bar.emit(s, UiMsg::StartUrlEdit);
        (Some(bar), None)
    };

    let mut star_btn = button(652, 6, 48, 44, "★", state.current_is_bookmarked(), 22);
    star_btn.emit(s, UiMsg::ToggleStar);

    let mut menu_btn = button(704, 6, 50, 44, "⋮", state.overlay != Overlay::None, 24);
    menu_btn.emit(s, UiMsg::OpenMenu);

    divider(0, TOP_BAR_H - 2, APP_W, 2);

    TopBarWidgets {
        back_btn,
        fwd_btn,
        reload_btn,
        url_btn,
        url_input,
        star_btn,
    }
}

fn paint_bottom_bar(state: &BrowserState, s: app::Sender<UiMsg>) -> (Button, Button) {
    divider(0, APP_H - BOTTOM_BAR_H, APP_W, 2);
    let y = APP_H - BOTTOM_BAR_H + 5;
    let h = BOTTOM_BAR_H - 9;

    button(4, y, 104, h, "▲ PgUp", false, 18).emit(s, UiMsg::PageUp);
    button(112, y, 104, h, "▼ PgDn", false, 18).emit(s, UiMsg::PageDown);
    button(222, y, 60, h, "A-", false, 19).emit(s, UiMsg::ZoomDelta(-ZOOM_STEP));

    let mut zoom_btn = button(286, y, 78, h, &format!("{}%", state.zoom), false, 18);
    zoom_btn.emit(s, UiMsg::ZoomReset);

    button(368, y, 60, h, "A+", false, 19).emit(s, UiMsg::ZoomDelta(ZOOM_STEP));

    let js_lbl = if state.js_enabled {
        "JS: On"
    } else {
        "JS: Off"
    };
    let mut js_btn = button(434, y, 110, h, js_lbl, state.js_enabled, 18);
    js_btn.emit(s, UiMsg::ToggleJs);

    button(550, y, 96, h, "Clean", false, 18).emit(s, UiMsg::CleanScreen);
    button(652, y, 102, h, "Home", false, 18).emit(s, UiMsg::GoHome);

    (zoom_btn, js_btn)
}

fn paint_home_viewport(state: &BrowserState, page: usize, s: app::Sender<UiMsg>) {
    let base_y = VIEW_Y;

    label(36, base_y + 18, 360, 50, "Folio Web", 36, true);

    let pill_label = if state.engine.is_some() {
        if state.last_parent_status.is_strong(state.last_engine_status) {
            "Sandbox Active"
        } else {
            "Sandbox Partial"
        }
    } else {
        "Sandbox Ready"
    };
    let mut pill = button(510, base_y + 22, 212, 42, pill_label, true, 18);
    pill.emit(s, UiMsg::OpenSecurity);

    // Quick search box directly on Start Page
    let mut quick_search = button(
        36,
        base_y + 84,
        686,
        54,
        "  Search DuckDuckGo Lite or enter a web address…",
        false,
        20,
    );
    quick_search.set_label_font(Font::Helvetica);
    quick_search.set_align(Align::Left | Align::Inside | Align::Clip);
    quick_search.emit(s, UiMsg::StartUrlEdit);

    label(
        36,
        base_y + 154,
        400,
        34,
        "Bookmarks & E Ink Sites",
        22,
        true,
    );

    let total_pages = state.bookmarks.len().div_ceil(HOME_CARDS_PER_PAGE).max(1);
    let page = page.min(total_pages - 1);
    if total_pages > 1 {
        let mut p_lbl = Frame::new(520, base_y + 154, 202, 34, None);
        p_lbl.set_label(&format!("Page {} / {}", page + 1, total_pages));
        p_lbl.set_label_font(Font::HelveticaBold);
        p_lbl.set_label_size(18);
        p_lbl.set_align(Align::Right | Align::Inside);
    }

    let start = page * HOME_CARDS_PER_PAGE;
    for (idx, bm) in state
        .bookmarks
        .iter()
        .skip(start)
        .take(HOME_CARDS_PER_PAGE)
        .enumerate()
    {
        let col = (idx % 2) as i32;
        let row = (idx / 2) as i32;
        let x = 36 + col * 352;
        let y = base_y + 198 + row * 102;
        let w = 334;
        let h = 88;

        let mut card = button(x, y, w, h, "", false, 20);
        let title = truncate(&bm.title, 22);
        let host = truncate(&display_host(&bm.url), 30);
        card.draw(move |b| {
            draw::set_draw_color(Color::White);
            draw::draw_rectf(b.x(), b.y(), b.w(), b.h());
            draw::set_draw_color(Color::Black);
            draw::draw_rect(b.x(), b.y(), b.w(), b.h());

            draw::set_font(Font::HelveticaBold, 22);
            draw::draw_text2(
                &title,
                b.x() + 14,
                b.y() + 10,
                b.w() - 28,
                34,
                Align::Left | Align::Inside | Align::Clip,
            );
            draw::set_font(Font::Helvetica, 17);
            draw::draw_text2(
                &host,
                b.x() + 14,
                b.y() + 48,
                b.w() - 28,
                28,
                Align::Left | Align::Inside | Align::Clip,
            );
        });
        card.emit(s, UiMsg::NavigateTo(bm.url.clone()));
    }

    if total_pages > 1 {
        let nav_y = base_y + 620;
        if page > 0 {
            button(36, nav_y, 170, 54, "Previous", false, 20).emit(s, UiMsg::HomePage(page - 1));
        }
        if page + 1 < total_pages {
            button(552, nav_y, 170, 54, "Next", false, 20).emit(s, UiMsg::HomePage(page + 1));
        }
    }

    // Banner / security footer on Start Page
    let banner_text = state.render.borrow().banner.clone();
    if !banner_text.is_empty() {
        let mut toast = button(
            36,
            base_y + 706,
            686,
            52,
            &truncate(&banner_text, 54),
            true,
            18,
        );
        let open_dl = state.render.borrow().banner_opens_downloads;
        toast.emit(
            s,
            if open_dl {
                UiMsg::OpenDownloads(0)
            } else {
                UiMsg::DismissBanner
            },
        );
    } else {
        label(
            36,
            base_y + 722,
            686,
            34,
            "Sandboxed NetSurf · Landlock + Seccomp + UID 65534 · JS Off by default",
            17,
            false,
        );
    }
}

fn translate_fltk_key(key: Key, text: &str) -> Option<(u32, SpecialKey)> {
    let special = match key {
        Key::BackSpace => Some(SpecialKey::Backspace),
        Key::Enter | Key::KPEnter => Some(SpecialKey::Return),
        Key::Tab => Some(SpecialKey::Tab),
        Key::Left => Some(SpecialKey::Left),
        Key::Right => Some(SpecialKey::Right),
        Key::Up => Some(SpecialKey::Up),
        Key::Down => Some(SpecialKey::Down),
        Key::Delete => Some(SpecialKey::Delete),
        Key::Home => Some(SpecialKey::Home),
        Key::End => Some(SpecialKey::End),
        Key::Escape => Some(SpecialKey::Escape),
        _ => None,
    };
    if let Some(sp) = special {
        return Some((0, sp));
    }
    let ch = text.chars().next()?;
    if ch.is_control() {
        return None;
    }
    Some((ch as u32, SpecialKey::Char))
}

fn paint_web_viewport(state: &BrowserState, s: app::Sender<UiMsg>) -> Frame {
    let mut viewport = Frame::new(0, VIEW_Y, VIEW_W, VIEW_H, None);
    let draw_render = Rc::clone(&state.render);
    viewport.draw(move |f| {
        let r = draw_render.borrow();
        if r.engine_dead {
            draw::set_draw_color(Color::White);
            draw::draw_rectf(f.x(), f.y(), f.w(), f.h());

            let cx = f.x() + 64;
            let cy = f.y() + 210;
            let cw = f.w() - 128;
            let ch = 260;
            draw::set_draw_color(Color::Black);
            draw::draw_rect(cx, cy, cw, ch);
            draw::set_font(Font::HelveticaBold, 28);
            draw::draw_text2(
                "Sandbox stopped — Tap Reload",
                cx + 20,
                cy + 28,
                cw - 40,
                48,
                Align::Center | Align::Inside,
            );
            let detail = if r.dead_reason.is_empty() {
                "The isolated web engine exited. Folio Browser remained protected.".to_string()
            } else {
                truncate(&r.dead_reason, 72)
            };
            draw::set_font(Font::Helvetica, 19);
            draw::draw_text2(
                &detail,
                cx + 24,
                cy + 88,
                cw - 48,
                64,
                Align::Center | Align::Inside | Align::Wrap,
            );
            draw::set_draw_color(Color::Black);
            draw::draw_rectf(cx + 160, cy + 174, cw - 320, 56);
            draw::set_draw_color(Color::White);
            draw::set_font(Font::HelveticaBold, 22);
            draw::draw_text2(
                "Reload Sandbox",
                cx + 160,
                cy + 174,
                cw - 320,
                56,
                Align::Center | Align::Inside,
            );
            return;
        }

        if r.has_frame {
            let _ = draw::draw_image(
                &r.gray_buf,
                f.x(),
                f.y(),
                r.view_w as i32,
                r.view_h as i32,
                ColorDepth::L8,
            );
        } else {
            draw::set_draw_color(Color::White);
            draw::draw_rectf(f.x(), f.y(), f.w(), f.h());
            draw::set_draw_color(Color::Black);
            draw::set_font(Font::HelveticaBold, 26);
            let msg = if r.loading {
                "Loading page in sandbox…"
            } else {
                "Ready"
            };
            draw::draw_text2(
                msg,
                f.x() + 40,
                f.y() + 280,
                f.w() - 80,
                48,
                Align::Center | Align::Inside,
            );
            if !r.url.is_empty() && r.url != "about:home" {
                draw::set_font(Font::Helvetica, 18);
                draw::draw_text2(
                    &truncate(&r.url, 68),
                    f.x() + 40,
                    f.y() + 334,
                    f.w() - 80,
                    40,
                    Align::Center | Align::Inside,
                );
            }
        }

        if !r.banner.is_empty() {
            let by = f.y() + f.h() - 40;
            draw::set_draw_color(Color::White);
            draw::draw_rectf(f.x() + 8, by, f.w() - 16, 34);
            draw::set_draw_color(Color::Black);
            draw::draw_rect(f.x() + 8, by, f.w() - 16, 34);
            draw::set_font(Font::HelveticaBold, 17);
            draw::draw_text2(
                &truncate(&r.banner, 62),
                f.x() + 18,
                by + 2,
                f.w() - 36,
                30,
                Align::Left | Align::Inside | Align::Clip,
            );
        }
    });

    let handle_render = Rc::clone(&state.render);
    let gesture = Rc::new(RefCell::new(TouchGesture::new()));
    viewport.handle(move |f, ev| match ev {
        Event::Push => {
            let lx = (app::event_x() - f.x()).clamp(0, f.w().saturating_sub(1));
            let ly = (app::event_y() - f.y()).clamp(0, f.h().saturating_sub(1));
            {
                let r = handle_render.borrow();
                if r.engine_dead {
                    s.send(UiMsg::RestartSandbox);
                    return true;
                }
                if !r.banner.is_empty() && ly >= f.h() - 42 {
                    if r.banner_opens_downloads {
                        s.send(UiMsg::OpenDownloads(0));
                    } else {
                        s.send(UiMsg::DismissBanner);
                    }
                    return true;
                }
            }
            let _ = f.take_focus();
            gesture.borrow_mut().on_push(lx, ly, Instant::now());
            true
        }
        Event::Drag => {
            let lx = (app::event_x() - f.x()).clamp(0, f.w().saturating_sub(1));
            let ly = (app::event_y() - f.y()).clamp(0, f.h().saturating_sub(1));
            if let GestureOutcome::Scroll { dx, dy } =
                gesture.borrow_mut().on_drag(lx, ly, Instant::now())
            {
                s.send(UiMsg::ViewportScroll { dx, dy });
            }
            true
        }
        Event::Released => {
            let lx = (app::event_x() - f.x()).clamp(0, f.w().saturating_sub(1));
            let ly = (app::event_y() - f.y()).clamp(0, f.h().saturating_sub(1));
            match gesture.borrow_mut().on_release(lx, ly, f.h()) {
                GestureOutcome::Tap { x, y } => s.send(UiMsg::ViewportTap { x, y }),
                GestureOutcome::Scroll { dx, dy } => s.send(UiMsg::ViewportScroll { dx, dy }),
                GestureOutcome::None => {}
            }
            true
        }
        Event::Focus => true,
        Event::KeyDown => {
            let key = app::event_key();
            let text = app::event_text();
            if let Some((ucs4, special)) = translate_fltk_key(key, &text) {
                s.send(UiMsg::ViewportKey { ucs4, special });
                return true;
            }
            false
        }
        _ => false,
    });

    viewport
}

fn paint_menu_overlay(state: &BrowserState, s: app::Sender<UiMsg>) {
    let base_y = VIEW_Y;
    label(36, base_y + 18, 460, 48, "Browser Menu", 34, true);
    button(564, base_y + 18, 158, 52, "Close", false, 20).emit(s, UiMsg::CloseOverlay);

    label(
        36,
        base_y + 82,
        686,
        28,
        &format!("Text Font  ·  {}", state.font_mode.label()),
        20,
        true,
    );
    let font_choices = [
        (TextFont::Web, "Web"),
        (TextFont::Hyper, "Hyper"),
        (TextFont::Dyslexic, "Dyslexic"),
        (TextFont::Serif, "Serif"),
        (TextFont::Mono, "Mono"),
    ];
    for (idx, (font, short_name)) in font_choices.iter().enumerate() {
        let fx = 36 + idx as i32 * 138;
        let fw = if idx == font_choices.len() - 1 {
            134
        } else {
            132
        };
        button(
            fx,
            base_y + 114,
            fw,
            56,
            short_name,
            *font == state.font_mode,
            19,
        )
        .emit(s, UiMsg::SetFont(*font));
    }

    let mut y = base_y + 186;
    let step = 68;
    let btn_h = 58;

    if state.is_web_url() {
        let bm_lbl = if state.current_is_bookmarked() {
            "★  Remove Current Page Bookmark"
        } else {
            "★  Add Current Page to Bookmarks"
        };
        button(36, y, 686, btn_h, bm_lbl, false, 21).emit(s, UiMsg::ToggleStar);
        y += step;
    }

    button(
        36,
        y,
        686,
        btn_h,
        &format!("Bookmarks ({})", state.bookmarks.len()),
        false,
        21,
    )
    .emit(s, UiMsg::OpenBookmarks(0));
    y += step;

    let dl_count = state.downloads.list_downloads().len();
    button(
        36,
        y,
        686,
        btn_h,
        &format!("Downloads ({dl_count})"),
        false,
        21,
    )
    .emit(s, UiMsg::OpenDownloads(0));
    y += step;

    button(36, y, 686, btn_h, "Sandbox Security Status", false, 21).emit(s, UiMsg::OpenSecurity);
    y += step;

    button(
        36,
        y,
        686,
        btn_h,
        "Clear Cache & Restart Sandbox",
        false,
        21,
    )
    .emit(s, UiMsg::RestartSandbox);
    y += step;

    let mut quit_btn = button(36, y, 686, btn_h, "Exit Browser", true, 21);
    quit_btn.set_callback(|_| app::quit());

    if !state.overlay_notice.is_empty() {
        label(
            36,
            base_y + VIEW_H - 56,
            686,
            40,
            &truncate(&state.overlay_notice, 58),
            19,
            true,
        );
    }
}

fn paint_bookmarks_overlay(state: &BrowserState, page: usize, s: app::Sender<UiMsg>) {
    let base_y = VIEW_Y;
    label(36, base_y + 16, 320, 48, "Bookmarks", 34, true);
    button(378, base_y + 18, 178, 50, "Reset Defaults", false, 18).emit(s, UiMsg::ResetBookmarks);
    button(568, base_y + 18, 154, 50, "Back", true, 20).emit(s, UiMsg::CloseOverlay);

    if state.bookmarks.is_empty() {
        label(
            36,
            base_y + 140,
            686,
            64,
            "No bookmarks saved. Tap ★ on any page or Reset Defaults.",
            22,
            false,
        );
        return;
    }

    let pages = state.bookmarks.len().div_ceil(BOOKMARKS_PER_PAGE).max(1);
    let page = page.min(pages - 1);
    let start = page * BOOKMARKS_PER_PAGE;

    for (i, bm) in state
        .bookmarks
        .iter()
        .skip(start)
        .take(BOOKMARKS_PER_PAGE)
        .enumerate()
    {
        let y = base_y + 88 + i as i32 * 94;
        let mut open = button(36, y, 560, 82, "", false, 20);
        let title = truncate(&bm.title, 30);
        let url_short = truncate(&display_host(&bm.url), 46);
        open.draw(move |b| {
            draw::set_draw_color(Color::White);
            draw::draw_rectf(b.x(), b.y(), b.w(), b.h());
            draw::set_draw_color(Color::Black);
            draw::draw_rect(b.x(), b.y(), b.w(), b.h());

            draw::set_font(Font::HelveticaBold, 22);
            draw::draw_text2(
                &title,
                b.x() + 14,
                b.y() + 8,
                b.w() - 28,
                34,
                Align::Left | Align::Inside | Align::Clip,
            );
            draw::set_font(Font::Helvetica, 17);
            draw::draw_text2(
                &url_short,
                b.x() + 14,
                b.y() + 44,
                b.w() - 28,
                28,
                Align::Left | Align::Inside | Align::Clip,
            );
        });
        open.emit(s, UiMsg::NavigateTo(bm.url.clone()));

        button(606, y, 116, 82, "Remove", false, 19)
            .emit(s, UiMsg::RemoveBookmarkUrl(bm.url.clone()));
    }

    if pages > 1 {
        let nav_y = base_y + 662;
        if page > 0 {
            button(36, nav_y, 170, 56, "Previous", false, 20)
                .emit(s, UiMsg::OpenBookmarks(page - 1));
        }
        let mut ctr = Frame::new(220, nav_y, 318, 56, None);
        ctr.set_label(&format!("Page {}  /  {}", page + 1, pages));
        ctr.set_label_font(Font::HelveticaBold);
        ctr.set_label_size(20);
        if page + 1 < pages {
            button(552, nav_y, 170, 56, "Next", false, 20).emit(s, UiMsg::OpenBookmarks(page + 1));
        }
    }
}

fn paint_downloads_overlay(state: &BrowserState, page: usize, s: app::Sender<UiMsg>) {
    let base_y = VIEW_Y;
    label(36, base_y + 14, 480, 44, "Downloads", 34, true);
    button(568, base_y + 16, 154, 50, "Back", true, 20).emit(s, UiMsg::CloseOverlay);

    label(
        36,
        base_y + 62,
        686,
        28,
        &format!(
            "Folder: {}  ·  Max {} per file",
            truncate(&state.downloads.dir().display().to_string(), 38),
            format_bytes(MAX_DOWNLOAD_BYTES)
        ),
        16,
        false,
    );

    let entries = state.downloads.list_downloads();
    if entries.is_empty() {
        label(
            36,
            base_y + 150,
            686,
            72,
            "No downloaded files yet. Downloads from web pages are saved here safely by the trusted shell.",
            21,
            false,
        );
    } else {
        let pages = entries.len().div_ceil(DOWNLOADS_PER_PAGE).max(1);
        let page = page.min(pages - 1);
        let start = page * DOWNLOADS_PER_PAGE;

        for (i, item) in entries
            .iter()
            .skip(start)
            .take(DOWNLOADS_PER_PAGE)
            .enumerate()
        {
            let y = base_y + 104 + i as i32 * 104;
            let is_book = item.is_book_format();
            let card_w = if is_book { 408 } else { 566 };

            let mut info = Frame::new(36, y, card_w, 90, None);
            let name = truncate(&item.name, if is_book { 24 } else { 36 });
            let meta = format!(
                "{}{}",
                format_bytes(item.bytes),
                if is_book { "  ·  E-book" } else { "" }
            );
            info.draw(move |b| {
                draw::set_draw_color(Color::White);
                draw::draw_rectf(b.x(), b.y(), b.w(), b.h());
                draw::set_draw_color(Color::Black);
                draw::draw_rect(b.x(), b.y(), b.w(), b.h());

                draw::set_font(Font::HelveticaBold, 21);
                draw::draw_text2(
                    &name,
                    b.x() + 12,
                    b.y() + 10,
                    b.w() - 24,
                    34,
                    Align::Left | Align::Inside | Align::Clip,
                );
                draw::set_font(Font::Helvetica, 17);
                draw::draw_text2(
                    &meta,
                    b.x() + 12,
                    b.y() + 48,
                    b.w() - 24,
                    28,
                    Align::Left | Align::Inside | Align::Clip,
                );
            });

            if is_book {
                button(452, y, 152, 90, "Save to\nBooks", true, 18)
                    .emit(s, UiMsg::SaveDownloadToBooks(item.path.clone()));
            }
            button(612, y, 110, 90, "Delete", false, 19)
                .emit(s, UiMsg::DeleteDownload(item.path.clone()));
        }

        if pages > 1 {
            let nav_y = base_y + 634;
            if page > 0 {
                button(36, nav_y, 170, 54, "Previous", false, 20)
                    .emit(s, UiMsg::OpenDownloads(page - 1));
            }
            let mut ctr = Frame::new(220, nav_y, 318, 54, None);
            ctr.set_label(&format!("Page {}  /  {}", page + 1, pages));
            ctr.set_label_font(Font::HelveticaBold);
            ctr.set_label_size(20);
            if page + 1 < pages {
                button(552, nav_y, 170, 54, "Next", false, 20)
                    .emit(s, UiMsg::OpenDownloads(page + 1));
            }
        }
    }

    if !state.overlay_notice.is_empty() {
        label(
            36,
            base_y + VIEW_H - 54,
            686,
            40,
            &truncate(&state.overlay_notice, 58),
            19,
            true,
        );
    }
}

fn paint_security_overlay(state: &BrowserState, s: app::Sender<UiMsg>) {
    let base_y = VIEW_Y;
    label(
        36,
        base_y + 18,
        490,
        48,
        "Sandbox Security Status",
        32,
        true,
    );
    button(568, base_y + 18, 154, 50, "Close", true, 20).emit(s, UiMsg::CloseOverlay);

    let running = state.engine.is_some() && !state.render.borrow().engine_dead;
    let p = state.last_parent_status;
    let e = state.last_engine_status;

    let rows: [(&str, String); 7] = [
        (
            "Engine Worker",
            if running {
                "Running (/usr/lib/folio/netsurf-folio)".into()
            } else if state.render.borrow().engine_dead {
                "Stopped (UI remained isolated)".into()
            } else {
                "Idle (starts on first web navigation)".into()
            },
        ),
        (
            "Landlock LSM",
            if !running {
                "Configured: RO /usr,/lib,/etc/ssl · RW /tmp/folio-web-cache only".into()
            } else if p.landlock {
                "ACTIVE — /mnt, /root, /run, /dev/fb0 denied by kernel".into()
            } else {
                "Unavailable on host kernel (fallback active)".into()
            },
        ),
        (
            "Seccomp-BPF",
            if !running {
                "Applied inside netsurf-folio worker".into()
            } else if e.seccomp_active {
                "ACTIVE (reported by engine)".into()
            } else {
                "Pending / not reported".into()
            },
        ),
        (
            "Privilege Drop",
            if !running {
                "Target UID/GID 65534 (nobody) + NO_NEW_PRIVS".into()
            } else if p.non_root || e.non_root_uid {
                format!(
                    "ACTIVE (UID 65534 nobody · NO_NEW_PRIVS={})",
                    if p.no_new_privs { "1" } else { "0" }
                )
            } else {
                "Unprivileged fallback".into()
            },
        ),
        (
            "Namespaces",
            if !running {
                "CLONE_NEWPID + CLONE_NEWIPC + CLONE_NEWUTS".into()
            } else if p.pid_ns || e.pid_ns_isolated {
                "ACTIVE — PID 1 isolated + IPC + UTS namespaces".into()
            } else {
                "Shared namespace (non-root test mode)".into()
            },
        ),
        (
            "Resource Caps",
            if !running || p.rlimits {
                "RLIMIT_AS 144 MiB · FSIZE 16 MiB · NOFILE 64 · CORE 0".into()
            } else {
                "Partial rlimits applied".into()
            },
        ),
        (
            "Downloads Broker",
            "Trusted UI sanitizes filenames & writes /mnt/kindle-downloads (64 MiB cap)".into(),
        ),
    ];

    for (i, (title, value)) in rows.iter().enumerate() {
        let y = base_y + 84 + i as i32 * 82;
        let mut box_f = Frame::new(36, y, 686, 72, None);
        let t = (*title).to_string();
        let v = value.clone();
        box_f.draw(move |b| {
            draw::set_draw_color(Color::White);
            draw::draw_rectf(b.x(), b.y(), b.w(), b.h());
            draw::set_draw_color(Color::Black);
            draw::draw_rect(b.x(), b.y(), b.w(), b.h());

            draw::set_font(Font::HelveticaBold, 19);
            draw::draw_text2(
                &t,
                b.x() + 14,
                b.y() + 8,
                b.w() - 28,
                26,
                Align::Left | Align::Inside | Align::Clip,
            );
            draw::set_font(Font::Helvetica, 17);
            draw::draw_text2(
                &v,
                b.x() + 14,
                b.y() + 36,
                b.w() - 28,
                28,
                Align::Left | Align::Inside | Align::Clip,
            );
        });
    }

    button(
        36,
        base_y + VIEW_H - 84,
        686,
        62,
        "Clear Cache & Restart Fresh Sandbox",
        false,
        20,
    )
    .emit(s, UiMsg::RestartSandbox);
}

fn paint_window(w: &mut Window, state: &BrowserState, s: app::Sender<UiMsg>) -> Option<WebChrome> {
    state.sync_render_meta();
    w.clear();
    w.begin();

    let top = paint_top_bar(state, s);

    let web_viewport = match state.overlay {
        Overlay::Menu => {
            paint_menu_overlay(state, s);
            None
        }
        Overlay::Bookmarks { page } => {
            paint_bookmarks_overlay(state, page, s);
            None
        }
        Overlay::Downloads { page } => {
            paint_downloads_overlay(state, page, s);
            None
        }
        Overlay::Security => {
            paint_security_overlay(state, s);
            None
        }
        Overlay::None => match state.mode {
            PageMode::Home { page } => {
                paint_home_viewport(state, page, s);
                None
            }
            PageMode::Web => Some(paint_web_viewport(state, s)),
        },
    };

    let (zoom_btn, js_btn) = paint_bottom_bar(state, s);

    w.end();
    w.redraw();

    if let Some(mut inp) = top.url_input {
        let _ = inp.take_focus();
        let _ = send(&Command::Input(true));
        set_intent(w, Intent::Typing, false);
    } else if state.overlay != Overlay::None || matches!(state.mode, PageMode::Home { .. }) {
        let _ = send(&Command::Input(false));
        set_intent(w, Intent::Automatic, false);
    } else {
        let intent = if state.text_input_active {
            Intent::Typing
        } else {
            Intent::Reading
        };
        set_intent(w, intent, false);
    }

    web_viewport.map(|viewport| WebChrome {
        back_btn: top.back_btn,
        fwd_btn: top.fwd_btn,
        reload_btn: top.reload_btn,
        url_btn: top.url_btn,
        star_btn: top.star_btn,
        viewport,
        zoom_btn,
        js_btn,
    })
}

fn navigate_to(
    state: &mut BrowserState,
    raw: &str,
    w: &mut Window,
    chrome: &mut Option<WebChrome>,
    s: app::Sender<UiMsg>,
) {
    let normalized = match normalize_url(raw) {
        Ok(u) => u,
        Err(err) => {
            state.editing_url = false;
            let _ = send(&Command::Input(false));
            state.set_banner(err.to_string(), false);
            *chrome = paint_window(w, state, s);
            return;
        }
    };

    state.editing_url = false;
    state.overlay = Overlay::None;
    state.overlay_notice.clear();
    let _ = send(&Command::Input(false));

    if normalized == "about:home" {
        state.mode = PageMode::Home { page: 0 };
        state.url = "about:home".to_string();
        state.title.clear();
        state.loading = false;
        state.text_input_active = false;
        *chrome = paint_window(w, state, s);
        return;
    }

    state.mode = PageMode::Web;
    state.url = normalized.clone();
    state.title.clear();
    state.loading = true;
    state.text_input_active = false;
    state.set_banner("", false);

    if let Err(err) = state.ensure_engine(s) {
        state.loading = false;
        state.set_banner(format!("Sandbox error: {err}"), false);
        *chrome = paint_window(w, state, s);
        return;
    }

    state.send_engine(EngineCommand::Navigate(normalized));
    *chrome = paint_window(w, state, s);
}

fn handle_engine_event(
    state: &mut BrowserState,
    event: EngineEvent,
    w: &mut Window,
    chrome: &mut Option<WebChrome>,
    s: app::Sender<UiMsg>,
) {
    match event {
        EngineEvent::Frame(rect) => {
            if let Some(eng) = state.engine.as_ref() {
                let mut r = state.render.borrow_mut();
                let fb_w = r.view_w;
                let fb_h = r.view_h;
                let effective_rect = if r.has_frame {
                    rect
                } else {
                    DirtyRect::default()
                };
                rgbx_rect_to_l8(eng.fb_slice(), &mut r.gray_buf, fb_w, fb_h, effective_rect);
                r.has_frame = true;
            }
            if let Some(ui) = chrome.as_mut() {
                ui.viewport.redraw();
            }
        }
        EngineEvent::Url(url) => {
            state.url = url;
            state.sync_render_meta();
            if let Some(ui) = chrome.as_mut() {
                style_button(&mut ui.star_btn, state.current_is_bookmarked(), true);
                ui.star_btn.redraw();
                if let Some(bar) = ui.url_btn.as_mut() {
                    bar.redraw();
                }
            }
        }
        EngineEvent::Title(title) => {
            state.title = title;
            state.sync_render_meta();
            if let Some(ui) = chrome.as_mut()
                && let Some(bar) = ui.url_btn.as_mut()
            {
                bar.redraw();
            }
        }
        EngineEvent::Loading(loading) => {
            state.loading = loading;
            state.sync_render_meta();
            if let Some(ui) = chrome.as_mut() {
                ui.reload_btn.set_label(if loading { "×" } else { "↻" });
                ui.reload_btn.redraw();
                if let Some(bar) = ui.url_btn.as_mut() {
                    bar.redraw();
                }
            }
        }
        EngineEvent::CanNav { can_back, can_fwd } => {
            state.can_back = can_back;
            state.can_fwd = can_fwd;
            if let Some(ui) = chrome.as_mut() {
                style_button(&mut ui.back_btn, false, can_back);
                style_button(&mut ui.fwd_btn, false, can_fwd);
                ui.back_btn.redraw();
                ui.fwd_btn.redraw();
            }
        }
        EngineEvent::TextInput(active) => {
            if state.text_input_active != active {
                state.text_input_active = active;
                if !state.editing_url && state.overlay == Overlay::None {
                    let _ = send(&Command::Input(active));
                    set_intent(
                        w,
                        if active {
                            Intent::Typing
                        } else {
                            Intent::Reading
                        },
                        false,
                    );
                    if active && let Some(ui) = chrome.as_mut() {
                        let _ = ui.viewport.take_focus();
                    }
                }
            }
        }
        EngineEvent::Status(status) => {
            // Avoid clobbering an active download notification with routine hover status.
            if !state.render.borrow().banner_opens_downloads && !status.is_empty() {
                state.set_banner(status, false);
                if let Some(ui) = chrome.as_mut() {
                    ui.viewport.redraw();
                }
            }
        }
        EngineEvent::Sandbox(flags) => {
            state.last_engine_status = flags;
            if let Some(eng) = state.engine.as_mut() {
                eng.set_engine_status(flags);
            }
            state.sync_render_meta();
            if let Some(ui) = chrome.as_mut()
                && let Some(bar) = ui.url_btn.as_mut()
            {
                bar.redraw();
            }
            if state.overlay == Overlay::Security {
                *chrome = paint_window(w, state, s);
            }
        }
        EngineEvent::DlStart {
            id,
            total_bytes,
            filename,
        } => {
            match state.downloads.handle_start(id, total_bytes, &filename) {
                Ok(notice) => state.set_banner(notice, false),
                Err(err) => state.set_banner(format!("Download blocked: {err}"), false),
            }
            if let Some(ui) = chrome.as_mut() {
                ui.viewport.redraw();
            }
        }
        EngineEvent::DlData { id, data } => {
            match state.downloads.handle_data(id, &data) {
                Ok(Some(progress)) => state.set_banner(progress, false),
                Ok(None) => {}
                Err(err) => state.set_banner(err.to_string(), false),
            }
            if let Some(ui) = chrome.as_mut() {
                ui.viewport.redraw();
            }
        }
        EngineEvent::DlDone { id, ok, error } => {
            match state.downloads.handle_done(id, ok, &error) {
                Ok(Some(DownloadOutcome::Saved {
                    filename, bytes, ..
                })) => {
                    state.set_banner(
                        format!("Saved to Downloads: {filename} ({})", format_bytes(bytes)),
                        true,
                    );
                }
                Ok(Some(DownloadOutcome::Failed { filename, reason })) => {
                    state.set_banner(format!("Download failed ({filename}): {reason}"), false);
                }
                Ok(None) => {}
                Err(err) => {
                    state.set_banner(format!("Download error: {err}"), false);
                }
            }
            if matches!(state.overlay, Overlay::Downloads { .. }) {
                *chrome = paint_window(w, state, s);
            } else if let Some(ui) = chrome.as_mut() {
                ui.viewport.redraw();
            }
        }
    }
}

fn main() -> Result<()> {
    ignore_sigpipe();
    let application = app::App::default();
    app::background(255, 255, 255);
    let (s, r) = app::channel::<UiMsg>();

    let mut w = Window::new(0, 0, APP_W, APP_H, "Browser");
    w.set_xclass("org.folio.browser");
    w.set_border(false);
    w.set_color(Color::White);
    w.end();
    w.handle(move |win, ev| {
        if ev == Event::Resize {
            s.send(UiMsg::WindowResized {
                width: win.w(),
                height: win.h(),
            });
        }
        false
    });
    w.show();

    let mut state = BrowserState::new();
    let mut chrome = paint_window(&mut w, &state, s);

    if let Some(initial_url) = env::args().nth(1) {
        navigate_to(&mut state, &initial_url, &mut w, &mut chrome, s);
    }

    while application.wait() {
        while let Some(msg) = r.recv() {
            match msg {
                UiMsg::Back => {
                    if state.overlay != Overlay::None {
                        state.overlay = Overlay::None;
                        chrome = paint_window(&mut w, &state, s);
                    } else if matches!(state.mode, PageMode::Web) {
                        state.send_engine(EngineCommand::Back);
                    }
                }
                UiMsg::Forward => {
                    if matches!(state.mode, PageMode::Web) && state.overlay == Overlay::None {
                        state.send_engine(EngineCommand::Forward);
                    }
                }
                UiMsg::ReloadOrStop => {
                    if matches!(state.mode, PageMode::Home { .. }) {
                        chrome = paint_window(&mut w, &state, s);
                    } else if state.render.borrow().engine_dead || state.engine.is_none() {
                        let target = state.url.clone();
                        if state.restart_engine(s).is_ok() && target != "about:home" {
                            state.loading = true;
                            state.send_engine(EngineCommand::Navigate(target));
                        }
                        chrome = paint_window(&mut w, &state, s);
                    } else if state.loading {
                        state.send_engine(EngineCommand::Stop);
                        state.loading = false;
                        state.sync_render_meta();
                        if let Some(ui) = chrome.as_mut() {
                            ui.reload_btn.set_label("↻");
                            ui.reload_btn.redraw();
                            if let Some(bar) = ui.url_btn.as_mut() {
                                bar.redraw();
                            }
                        }
                    } else {
                        state.loading = true;
                        state.send_engine(EngineCommand::Reload);
                        state.sync_render_meta();
                        if let Some(ui) = chrome.as_mut() {
                            ui.reload_btn.set_label("×");
                            ui.reload_btn.redraw();
                        }
                    }
                }
                UiMsg::StartUrlEdit => {
                    state.overlay = Overlay::None;
                    state.editing_url = true;
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::SubmitUrl(raw) => {
                    navigate_to(&mut state, &raw, &mut w, &mut chrome, s);
                }
                UiMsg::CancelUrlEdit => {
                    state.editing_url = false;
                    let _ = send(&Command::Input(false));
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::ToggleStar => {
                    if !state.is_web_url() {
                        state.overlay = Overlay::Bookmarks { page: 0 };
                        chrome = paint_window(&mut w, &state, s);
                    } else {
                        let url = state.url.clone();
                        if is_bookmarked(&state.bookmarks, &url) {
                            remove_bookmark(&mut state.bookmarks, &url);
                            state.overlay_notice = "Bookmark removed.".into();
                            state.set_banner("Bookmark removed", false);
                        } else {
                            let title = if state.title.is_empty() {
                                display_host(&url)
                            } else {
                                state.title.clone()
                            };
                            add_bookmark(&mut state.bookmarks, &title, &url);
                            state.overlay_notice = "Page bookmarked.".into();
                            state.set_banner("Saved to Bookmarks", false);
                        }
                        if let Err(err) = save_bookmarks(&state.bookmarks) {
                            eprintln!("save bookmarks: {err}");
                        }
                        if state.overlay != Overlay::None {
                            chrome = paint_window(&mut w, &state, s);
                        } else if let Some(ui) = chrome.as_mut() {
                            style_button(&mut ui.star_btn, state.current_is_bookmarked(), true);
                            ui.star_btn.redraw();
                            ui.viewport.redraw();
                        }
                    }
                }
                UiMsg::OpenMenu => {
                    state.editing_url = false;
                    state.overlay_notice.clear();
                    state.font_mode = folio_core::read_text_font(state.font_mode);
                    state.overlay = if state.overlay == Overlay::Menu {
                        Overlay::None
                    } else {
                        Overlay::Menu
                    };
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::CloseOverlay => {
                    state.overlay = Overlay::None;
                    state.overlay_notice.clear();
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::OpenBookmarks(page) => {
                    state.editing_url = false;
                    state.overlay = Overlay::Bookmarks { page };
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::RemoveBookmarkUrl(url) => {
                    remove_bookmark(&mut state.bookmarks, &url);
                    let _ = save_bookmarks(&state.bookmarks);
                    if let Overlay::Bookmarks { page } = state.overlay {
                        let max_page = state.bookmarks.len().saturating_sub(1) / BOOKMARKS_PER_PAGE;
                        state.overlay = Overlay::Bookmarks {
                            page: page.min(max_page),
                        };
                    }
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::ResetBookmarks => {
                    state.bookmarks = default_bookmarks();
                    let _ = save_bookmarks(&state.bookmarks);
                    state.overlay = Overlay::Bookmarks { page: 0 };
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::OpenDownloads(page) => {
                    state.editing_url = false;
                    state.overlay_notice.clear();
                    state.set_banner("", false);
                    state.overlay = Overlay::Downloads { page };
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::DeleteDownload(path) => {
                    match state.downloads.delete_download(&path) {
                        Ok(()) => state.overlay_notice = "Deleted downloaded file.".into(),
                        Err(err) => state.overlay_notice = format!("Delete failed: {err}"),
                    }
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::SaveDownloadToBooks(path) => {
                    match save_to_books(&path) {
                        Ok(dest) => {
                            let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("book");
                            state.overlay_notice = format!("Saved to Books: {name}");
                        }
                        Err(err) => state.overlay_notice = format!("Save to Books failed: {err}"),
                    }
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::OpenSecurity => {
                    state.editing_url = false;
                    state.overlay = Overlay::Security;
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::RestartSandbox => {
                    state.overlay = Overlay::None;
                    state.overlay_notice.clear();
                    match state.restart_engine(s) {
                        Ok(()) => {
                            state.set_banner("Cache cleared & fresh sandbox started", false);
                            if matches!(state.mode, PageMode::Web) && state.is_web_url() {
                                let target = state.url.clone();
                                state.loading = true;
                                state.send_engine(EngineCommand::Navigate(target));
                            }
                        }
                        Err(err) => {
                            state.set_banner(format!("Sandbox restart failed: {err}"), false);
                        }
                    }
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::NavigateTo(url) => {
                    navigate_to(&mut state, &url, &mut w, &mut chrome, s);
                }
                UiMsg::HomePage(page) => {
                    state.mode = PageMode::Home { page };
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::GoHome => {
                    state.editing_url = false;
                    state.overlay = Overlay::None;
                    state.mode = PageMode::Home { page: 0 };
                    state.url = "about:home".to_string();
                    state.title.clear();
                    state.loading = false;
                    state.text_input_active = false;
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::PageUp => {
                    if matches!(state.mode, PageMode::Web) && state.overlay == Overlay::None {
                        let dy = -(VIEW_H * PAGE_SCROLL_PCT / 100);
                        state.send_engine(EngineCommand::Scroll { dx: 0, dy });
                    }
                }
                UiMsg::PageDown => {
                    if matches!(state.mode, PageMode::Web) && state.overlay == Overlay::None {
                        let dy = VIEW_H * PAGE_SCROLL_PCT / 100;
                        state.send_engine(EngineCommand::Scroll { dx: 0, dy });
                    }
                }
                UiMsg::ZoomDelta(delta) => {
                    let next = (state.zoom + delta).clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT);
                    if next != state.zoom {
                        state.zoom = next;
                        state.send_engine(EngineCommand::Zoom(next));
                        if let Some(ui) = chrome.as_mut() {
                            ui.zoom_btn.set_label(&format!("{next}%"));
                            ui.zoom_btn.redraw();
                        } else {
                            chrome = paint_window(&mut w, &state, s);
                        }
                    }
                }
                UiMsg::ZoomReset => {
                    if state.zoom != 100 {
                        state.zoom = 100;
                        state.send_engine(EngineCommand::Zoom(100));
                        if let Some(ui) = chrome.as_mut() {
                            ui.zoom_btn.set_label("100%");
                            ui.zoom_btn.redraw();
                        } else {
                            chrome = paint_window(&mut w, &state, s);
                        }
                    }
                }
                UiMsg::ToggleJs => {
                    state.js_enabled = !state.js_enabled;
                    state.send_engine(EngineCommand::SetJs(state.js_enabled));
                    if let Some(ui) = chrome.as_mut() {
                        ui.js_btn.set_label(if state.js_enabled {
                            "JS: On"
                        } else {
                            "JS: Off"
                        });
                        style_button(&mut ui.js_btn, state.js_enabled, true);
                        ui.js_btn.redraw();
                    } else {
                        chrome = paint_window(&mut w, &state, s);
                    }
                }
                UiMsg::SetFont(font) => {
                    state.font_mode = font;
                    if let Err(err) = folio_core::save_text_font(font) {
                        eprintln!("save text font: {err}");
                    }
                    if state.engine.is_some() || matches!(state.mode, PageMode::Web) {
                        state.overlay = Overlay::None;
                        state.overlay_notice.clear();
                        match state.restart_engine(s) {
                            Ok(()) => {
                                state.set_banner(format!("Text font: {}", font.label()), false);
                                if matches!(state.mode, PageMode::Web) && state.url != "about:home"
                                {
                                    let target = state.url.clone();
                                    state.loading = true;
                                    state.send_engine(EngineCommand::Navigate(target));
                                }
                            }
                            Err(err) => {
                                state.set_banner(
                                    format!("Font saved, sandbox restart failed: {err}"),
                                    false,
                                );
                            }
                        }
                    } else {
                        state.overlay_notice = format!("Text font set to {}.", font.label());
                    }
                    chrome = paint_window(&mut w, &state, s);
                }
                UiMsg::CleanScreen => {
                    set_intent(&w, Intent::Reading, true);
                    let _ = send(&Command::Clean);
                    w.redraw();
                }
                UiMsg::ViewportTap { x, y } => {
                    state.send_engine(EngineCommand::Tap { x, y });
                }
                UiMsg::ViewportScroll { dx, dy } => {
                    state.send_engine(EngineCommand::Scroll { dx, dy });
                }
                UiMsg::ViewportKey { ucs4, special } => {
                    if special == SpecialKey::Escape {
                        state.text_input_active = false;
                        let _ = send(&Command::Input(false));
                    }
                    state.send_engine(EngineCommand::Key { ucs4, special });
                }
                UiMsg::WindowResized { width, height } => {
                    let vw = width.clamp(1, sandbox::FB_MAX_W as i32);
                    let vh = (height - TOP_BAR_H - BOTTOM_BAR_H).clamp(1, sandbox::FB_MAX_H as i32);
                    let changed = {
                        let mut r = state.render.borrow_mut();
                        if r.view_w != vw as usize || r.view_h != vh as usize {
                            r.view_w = vw as usize;
                            r.view_h = vh as usize;
                            let new_len = r.view_w * r.view_h;
                            r.gray_buf.resize(new_len, 0xff);
                            r.has_frame = false;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        state.send_engine(EngineCommand::Resize {
                            width: vw,
                            height: vh,
                        });
                    }
                }
                UiMsg::DismissBanner => {
                    state.set_banner("", false);
                    if let Some(ui) = chrome.as_mut() {
                        ui.viewport.redraw();
                    } else {
                        chrome = paint_window(&mut w, &state, s);
                    }
                }
                UiMsg::EngineEvent { generation, event } => {
                    if generation == state.generation {
                        handle_engine_event(&mut state, event, &mut w, &mut chrome, s);
                    }
                }
                UiMsg::EngineDisconnected { generation } => {
                    if generation == state.generation {
                        if let Some(eng) = state.engine.as_mut() {
                            eng.mark_dead();
                        }
                        state.downloads.abort_all();
                        state.loading = false;
                        state.text_input_active = false;
                        let _ = send(&Command::Input(false));
                        {
                            let mut r = state.render.borrow_mut();
                            r.engine_dead = true;
                            if r.dead_reason.is_empty() {
                                r.dead_reason = "The sandboxed engine process exited.".into();
                            }
                            r.loading = false;
                        }
                        if let Some(ui) = chrome.as_mut() {
                            ui.reload_btn.set_label("↻");
                            ui.reload_btn.redraw();
                            ui.viewport.redraw();
                        } else if state.overlay == Overlay::Security {
                            chrome = paint_window(&mut w, &state, s);
                        }
                    }
                }
            }
        }
    }

    let _ = send(&Command::Input(false));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_gesture_classifies_tap_scroll_and_page_flick() {
        let t0 = Instant::now();
        let mut g = TouchGesture::new();

        // Tap within 18 px
        g.on_push(200, 300, t0);
        assert_eq!(
            g.on_drag(210, 308, t0 + Duration::from_millis(50)),
            GestureOutcome::None
        );
        assert_eq!(
            g.on_release(210, 308, VIEW_H),
            GestureOutcome::Tap { x: 210, y: 308 }
        );

        // Short drag >= 18 px emits debounced scroll and flushes remainder on release
        g.on_push(200, 400, t0);
        assert_eq!(
            g.on_drag(200, 340, t0 + Duration::from_millis(40)),
            GestureOutcome::None
        );
        assert_eq!(
            g.on_drag(200, 320, t0 + Duration::from_millis(150)),
            GestureOutcome::Scroll { dx: 0, dy: 80 }
        );
        assert_eq!(
            g.on_release(200, 310, VIEW_H),
            GestureOutcome::Scroll { dx: 0, dy: 10 }
        );

        // Vertical flick >= 140 px snaps to 85% page scroll
        g.on_push(300, 500, t0);
        let _ = g.on_drag(300, 300, t0 + Duration::from_millis(30));
        assert_eq!(
            g.on_release(300, 280, VIEW_H),
            GestureOutcome::Scroll {
                dx: 0,
                dy: VIEW_H * PAGE_SCROLL_PCT / 100,
            }
        );
    }

    #[test]
    fn fltk_key_translation_maps_specials_and_unicode() {
        assert_eq!(
            translate_fltk_key(Key::BackSpace, ""),
            Some((0, SpecialKey::Backspace))
        );
        assert_eq!(
            translate_fltk_key(Key::Enter, "\r"),
            Some((0, SpecialKey::Return))
        );
        assert_eq!(
            translate_fltk_key(Key::Escape, ""),
            Some((0, SpecialKey::Escape))
        );
        assert_eq!(
            translate_fltk_key(Key::from_char('a'), "a"),
            Some(('a' as u32, SpecialKey::Char))
        );
        assert_eq!(translate_fltk_key(Key::ShiftL, ""), None);
    }
}
