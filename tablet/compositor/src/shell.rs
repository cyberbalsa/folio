use crate::{App, SERIAL_COUNTER, Serial, ToplevelSurface, WlSurface, XdgShellState, eink::Intent};
use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State,
    wayland::{
        compositor::with_states,
        shell::xdg::{PopupSurface, PositionerState, XdgShellHandler, XdgToplevelSurfaceData},
    },
};
use wayland_server::protocol::{wl_output::WlOutput, wl_seat::WlSeat};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    App,
    Home,
    Terminal,
    Status,
    Navigation,
    Keyboard,
    Saver,
}
impl Role {
    fn identify(top: &ToplevelSurface) -> Self {
        with_states(top.wl_surface(), |s| {
            let Some(data) = s.data_map.get::<XdgToplevelSurfaceData>() else {
                return Self::App;
            };
            let Ok(info) = data.lock() else {
                return Self::App;
            };
            match (info.app_id.as_deref(), info.title.as_deref()) {
                (Some("org.folio.home"), _) | (_, Some("Folio Home")) => Self::Home,
                (Some("org.folio.status"), _) | (_, Some("Folio Status")) => Self::Status,
                (Some("org.folio.navigation"), _) | (_, Some("Folio Navigation")) => {
                    Self::Navigation
                }
                (Some("org.folio.keyboard"), _) | (_, Some("Folio Keyboard")) => Self::Keyboard,
                (Some("org.folio.saver"), _) | (_, Some("Folio Sleep")) => Self::Saver,
                (Some("foot" | "org.folio.terminal"), _) => Self::Terminal,
                _ => Self::App,
            }
        })
    }
    pub fn content(self) -> bool {
        matches!(self, Self::App | Self::Home | Self::Terminal)
    }
}
pub struct Window {
    pub top: ToplevelSurface,
    pub role: Role,
    pub full: bool,
    pub mapped: bool,
    pub clean: bool,
    pub intent: Intent,
    pub updates: std::cell::Cell<u32>,
    pub profile: Option<folio_refresh::Name>,
    pub input: bool,
}
impl Window {
    pub fn app_id(&self) -> Option<folio_refresh::Name> {
        with_states(self.surface(), |s| {
            let info = s.data_map.get::<XdgToplevelSurfaceData>()?.lock().ok()?;
            let id = info
                .app_id
                .as_deref()
                .or_else(|| match info.title.as_deref()? {
                    "Reader" => Some("org.folio.reader"),
                    "Folio Home" => Some("org.folio.home"),
                    "Settings" => Some("org.folio.settings"),
                    "Packages" => Some("org.folio.packages"),
                    "Notes" => Some("org.folio.notes"),
                    _ => None,
                })?;
            folio_refresh::Name::parse(id).ok()
        })
    }
    pub fn surface(&self) -> &WlSurface {
        self.top.wl_surface()
    }
    pub fn bounds(&self, keys: bool) -> (i32, i32) {
        match self.role {
            Role::Status => (0, 48),
            Role::Navigation => (936, 88),
            Role::Keyboard => (596, 340),
            Role::Saver => (0, 1024),
            _ if self.full => (0, 1024),
            _ if keys => (48, 548),
            _ => (48, 888),
        }
    }
    pub fn configure(&self, keys: bool, active: bool) {
        self.top.with_pending_state(|st| {
            st.size = Some((758, self.bounds(keys).1).into());
            for (flag, on) in [
                (State::Activated, active),
                (State::Fullscreen, self.full),
                (State::Maximized, !self.full && self.role.content()),
            ] {
                if on {
                    st.states.set(flag);
                } else {
                    st.states.unset(flag);
                }
            }
        });
        self.top.send_pending_configure();
    }
}
impl App {
    pub fn active(&self) -> Option<&Window> {
        self.windows
            .iter()
            .rev()
            .find(|w| w.mapped && w.role.content())
    }
    pub fn layers(&self) -> Vec<&Window> {
        let layer = |role| {
            self.windows
                .iter()
                .rev()
                .find(|w| w.mapped && w.role == role)
        };
        if let Some(saver) = layer(Role::Saver) {
            return vec![saver];
        }
        let Some(active) = self.active() else {
            return vec![];
        };
        let mut view = vec![];
        if self.keys {
            view.extend(layer(Role::Keyboard));
        }
        if !active.full {
            view.extend(layer(Role::Status));
            view.extend(layer(Role::Navigation));
        }
        view.push(active);
        view
    }
    pub fn focus(&mut self) {
        let id = self.active().map(|w| w.surface().clone());
        let keyboard = self.seat.get_keyboard().unwrap();
        if keyboard.current_focus() != id {
            self.keys = self.active().is_some_and(|w| w.input);
            keyboard.set_focus(self, id.clone(), SERIAL_COUNTER.next_serial());
        }
        for w in &self.windows {
            w.configure(self.keys, Some(w.surface()) == id.as_ref());
        }
        self.dirty = true;
    }
    pub fn full(&mut self, surface: &ToplevelSurface, on: bool) {
        if let Some(w) = self
            .windows
            .iter_mut()
            .find(|w| w.top == *surface && w.role.content())
        {
            w.full = on;
            self.focus();
        }
    }
    fn classify(&mut self, surface: &ToplevelSurface) {
        if let Some(w) = self
            .windows
            .iter_mut()
            .find(|w| w.top == *surface && !w.mapped)
        {
            w.role = Role::identify(surface);
            w.input = w.role == Role::Terminal;
            // Activate content only after mapping. FLTK uses the post-map
            // configure to finish exposing its window and enable repaints.
            w.configure(self.keys, !w.role.content());
        }
    }
}
impl XdgShellHandler for App {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.shell
    }
    fn new_toplevel(&mut self, top: ToplevelSurface) {
        let role = Role::identify(&top);
        let w = Window {
            top,
            role,
            full: false,
            mapped: false,
            clean: false,
            updates: std::cell::Cell::new(0),
            profile: None,
            intent: Intent::Automatic,
            input: role == Role::Terminal,
        };
        w.configure(self.keys, !w.role.content());
        self.windows.push(w);
    }
    fn title_changed(&mut self, t: ToplevelSurface) {
        self.classify(&t);
    }
    fn app_id_changed(&mut self, t: ToplevelSurface) {
        self.classify(&t);
    }
    fn toplevel_destroyed(&mut self, t: ToplevelSurface) {
        self.windows.retain(|w| w.top != t);
        self.focus();
    }
    fn fullscreen_request(&mut self, t: ToplevelSurface, _: Option<WlOutput>) {
        self.full(&t, true);
    }
    fn unfullscreen_request(&mut self, t: ToplevelSurface) {
        self.full(&t, false);
    }
    fn new_popup(&mut self, p: PopupSurface, _: PositionerState) {
        p.send_popup_done();
    }
    fn grab(&mut self, _: PopupSurface, _: WlSeat, _: Serial) {}
    fn reposition_request(&mut self, p: PopupSurface, _: PositionerState, token: u32) {
        p.send_repositioned(token);
    }
}
