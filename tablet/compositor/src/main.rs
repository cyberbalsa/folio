//! A single-app Wayland desktop for the EY21. All clients use normal wl_shm.
mod eink;
mod render;
mod seat;
mod shell;
use anyhow::{Context, Result};
use folio_panel::Panel;
use folio_protocol::Command;
use shell::Window;
use smithay::{
    backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state},
    delegate_compositor, delegate_data_device, delegate_output, delegate_seat, delegate_shm,
    delegate_xdg_shell,
    input::{Seat, SeatHandler, SeatState},
    output::{Mode, Output, PhysicalProperties, Subpixel},
    utils::{SERIAL_COUNTER, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        output::OutputHandler,
        selection::{
            SelectionHandler,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
        },
        shell::xdg::{ToplevelSurface, XdgShellState},
        shm::{ShmHandler, ShmState},
    },
};
use std::{
    fs,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixDatagram,
    },
    process::Child,
    sync::Arc,
    time::{Duration, Instant},
};
use wayland_server::{
    Client, Display, ListeningSocket,
    backend::ClientData,
    protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
};

#[derive(Default)]
struct ClientState(CompositorClientState);
impl ClientData for ClientState {}
struct App {
    compositor: CompositorState,
    shell: XdgShellState,
    shm: ShmState,
    seats: SeatState<Self>,
    selection: DataDeviceState,
    seat: Seat<Self>,
    output: Output,
    windows: Vec<Window>,
    keys: bool,
    clean: bool,
    dirty: bool,
    last_input: Instant,
    idle: Option<Duration>,
    saver: Option<Child>,
    started: Instant,
    capture: bool,
}
impl App {
    fn intent(&self) -> eink::Intent {
        if self.saver.is_some() {
            eink::Intent::Automatic
        } else if self.keys {
            eink::Intent::Typing
        } else {
            self.active().map_or(eink::Intent::Automatic, |w| w.intent)
        }
    }
}
impl BufferHandler for App {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}
impl ShmHandler for App {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}
impl OutputHandler for App {}
impl SelectionHandler for App {
    type SelectionUserData = ();
}
impl DataDeviceHandler for App {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.selection
    }
}
impl ClientDndGrabHandler for App {}
impl ServerDndGrabHandler for App {
    fn send(&mut self, _: String, _: OwnedFd, _: Seat<Self>) {}
}
impl SeatHandler for App {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }
    fn focus_changed(&mut self, _: &Seat<Self>, _: Option<&WlSurface>) {}
    fn cursor_image(&mut self, _: &Seat<Self>, _: smithay::input::pointer::CursorImageStatus) {}
}
impl CompositorHandler for App {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("all Wayland clients have ClientState")
            .0
    }
    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        if let Some(i) = self.windows.iter().position(|w| w.surface() == surface) {
            let mapped =
                with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false);
            if mapped != self.windows[i].mapped {
                self.windows[i].mapped = mapped;
                if mapped {
                    self.output.enter(surface);
                } else {
                    self.output.leave(surface);
                }
                self.focus();
            }
        }
        self.dirty = true;
    }
}
delegate_shm!(App);
delegate_compositor!(App);
delegate_seat!(App);
delegate_output!(App);
delegate_data_device!(App);
delegate_xdg_shell!(App);

fn timeout() -> Option<Duration> {
    let n = folio_core::sleep_minutes();
    (n != 0).then(|| Duration::from_secs(u64::from(n) * 60))
}
fn wait(fds: [i32; 4], next: Option<Instant>) -> Result<[bool; 4]> {
    let mut items = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let ms = next.map_or(-1, |t| {
        t.saturating_duration_since(Instant::now()).as_millis() as i32 + 1
    });
    // SAFETY: all entries refer to live descriptors or -1 for absent evdev.
    let rc = unsafe { libc::poll(items.as_mut_ptr(), items.len() as _, ms) };
    if rc < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    anyhow::ensure!(
        !items
            .iter()
            .any(|fd| fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0),
        "device disconnected"
    );
    Ok(items.map(|fd| fd.revents & libc::POLLIN != 0))
}
fn main() -> Result<()> {
    let mut display = Display::<App>::new()?;
    let dh = display.handle();
    let listener = ListeningSocket::bind("wayland-0")?;
    let socket = UnixDatagram::bind(folio_protocol::socket()?)?;
    socket.set_nonblocking(true)?;
    let mut seats = SeatState::new();
    let mut seat = seats.new_wl_seat(&dh, "seat0");
    seat.add_keyboard(Default::default(), 0, 500)
        .context("XKB keymap")?;
    seat.add_pointer();
    let output = Output::new(
        "EY21".into(),
        PhysicalProperties {
            size: (91, 123).into(),
            subpixel: Subpixel::None,
            make: "Amazon".into(),
            model: "EY21".into(),
        },
    );
    let mode = Mode {
        size: (758, 1024).into(),
        refresh: 1000,
    };
    output.create_global::<App>(&dh);
    output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
    output.set_preferred(mode);
    dh.create_global::<App, eink::Manager, _>(1, ());
    let mut app = App {
        compositor: CompositorState::new::<App>(&dh),
        shell: XdgShellState::new::<App>(&dh),
        shm: ShmState::new::<App>(&dh, vec![]),
        seats,
        seat,
        output,
        selection: DataDeviceState::new::<App>(&dh),
        windows: vec![],
        keys: false,
        dirty: false,
        clean: false,
        last_input: Instant::now(),
        idle: timeout(),
        saver: None,
        started: Instant::now(),
        capture: false,
    };
    let mut panel = Panel::open()?;
    let mut output = render::Canvas::new()?;
    let mut keyboard: Option<Child> = None;
    let mut deadline = None;
    let mut earliest = Instant::now() + Duration::from_millis(900);
    let here = folio_core::runtime()?;
    fs::write(here.join("started"), "wayland-0")?;
    loop {
        if let Some(child) = app.saver.as_mut()
            && child.try_wait()?.is_some()
        {
            app.saver = None;
            app.last_input = Instant::now();
        }
        let sleep = if app.saver.is_some() {
            Some(Instant::now() + Duration::from_secs(2))
        } else {
            app.idle.map(|d| app.last_input + d)
        };
        let next = deadline.into_iter().chain(sleep).min();
        let ready = wait(
            [
                listener.as_fd().as_raw_fd(),
                display.as_fd().as_raw_fd(),
                socket.as_raw_fd(),
                panel.input_fd(),
            ],
            next,
        )?;
        if ready[0] {
            while let Some(stream) = listener.accept()? {
                display
                    .handle()
                    .insert_client(stream, Arc::new(ClientState::default()))?;
            }
        }
        if ready[1] {
            display.dispatch_clients(&mut app)?;
        }
        if ready[2] {
            let mut buf = [0; 257];
            while let Ok(n) = socket.recv(&mut buf) {
                if let Ok(command) = folio_protocol::decode(&buf[..n]) {
                    app.control(command);
                }
            }
        }
        if ready[3] {
            for event in panel.input()? {
                app.pointer(event);
            }
        }
        if app.saver.is_none() && app.idle.is_some_and(|d| app.last_input.elapsed() >= d) {
            app.control(Command::Sleep);
        }
        // Keep the keyboard's toolkit, font cache and buffers out of the
        // reading session. Relaunch on demand, including after a client exit.
        if let Some(child) = keyboard.as_mut()
            && child.try_wait()?.is_some()
        {
            keyboard = None;
            app.keys = false;
            app.focus();
        }
        if app.keys && keyboard.is_none() {
            match folio_core::Component::Keyboard.command().spawn() {
                Ok(child) => keyboard = Some(child),
                Err(e) => {
                    eprintln!("keyboard: {e}");
                    app.keys = false;
                    app.focus();
                }
            }
        } else if !app.keys
            && let Some(mut child) = keyboard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if app.dirty {
            let intent = app.intent();
            deadline.get_or_insert((Instant::now() + eink::delay(intent)).max(earliest));
        }
        if deadline.is_some_and(|t| t <= Instant::now()) {
            deadline = None;
            app.dirty = false;
            output.draw(&mut app, &mut panel)?;
            earliest = Instant::now() + Duration::from_millis(100);
        }
        if app.capture && deadline.is_none() {
            let _ = panel.capture(&here.join("screen.pgm"));
            app.capture = false;
        }
        display.flush_clients()?;
    }
}
