//! A single-app Wayland desktop for the EY21. All clients use normal wl_shm.
mod eink;
mod render;
mod seat;
mod shell;
use anyhow::{Context, Result};
use folio_panel::Panel;
use folio_protocol::Command;
use folio_wake::{WakeEvent, WakeMonitor};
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
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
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
pub(crate) struct Saver {
    pub(crate) child: Child,
    pidfd: Option<OwnedFd>,
}
impl Saver {
    pub(crate) fn new(child: Child) -> Self {
        let pidfd = open_pidfd(child.id());
        Self { child, pidfd }
    }
    fn fd(&self) -> i32 {
        self.pidfd.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }
}

#[allow(clippy::unnecessary_cast)]
fn open_pidfd(pid: u32) -> Option<OwnedFd> {
    // SAFETY: SYS_pidfd_open with flags=0 returns a new CLOEXEC fd for pid or -1 on error.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_long, 0 as libc::c_long) };
    if fd >= 0 {
        // SAFETY: fd was just returned by pidfd_open and is exclusively owned here.
        Some(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
    } else {
        None
    }
}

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
    saver: Option<Saver>,
    wake_deadline: Option<Instant>,
    last_wake: Option<Instant>,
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
    fn reap_saver(&mut self) -> Result<()> {
        if let Some(saver) = self.saver.as_mut() {
            if saver.child.try_wait()?.is_some() {
                self.saver = None;
                self.wake_deadline = None;
                self.last_input = Instant::now();
                self.last_wake = Some(Instant::now());
            } else if self.wake_deadline.is_some_and(|t| t <= Instant::now()) {
                let _ = saver.child.kill();
                let _ = saver.child.wait();
                self.saver = None;
                self.wake_deadline = None;
                self.last_input = Instant::now();
                self.last_wake = Some(Instant::now());
            }
        }
        Ok(())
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
fn wait<const N: usize>(fds: [i32; N], next: Option<Instant>) -> Result<[libc::c_short; N]> {
    let mut items = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let ms = next.map_or(-1, |t| {
        t.saturating_duration_since(Instant::now())
            .as_millis()
            .min(i32::MAX as u128 - 1) as i32
            + 1
    });
    // SAFETY: all entries refer to live descriptors or -1 for absent evdev/pipes.
    let rc = unsafe { libc::poll(items.as_mut_ptr(), items.len() as _, ms) };
    if rc < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    Ok(items.map(|fd| fd.revents))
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
        wake_deadline: None,
        last_wake: None,
        started: Instant::now(),
        capture: false,
    };
    let mut panel = Panel::open()?;
    let mut wake = WakeMonitor::open();
    let mut output = render::Canvas::new()?;
    let mut keyboard: Option<Child> = None;
    let mut deadline = None;
    let mut earliest = Instant::now() + Duration::from_millis(900);
    let here = folio_core::runtime()?;
    fs::write(here.join("started"), "wayland-0")?;
    loop {
        app.reap_saver()?;
        let saver_fd = app.saver.as_ref().map_or(-1, Saver::fd);
        let sleep = if let Some(saver) = app.saver.as_ref() {
            saver
                .pidfd
                .is_none()
                .then(|| Instant::now() + Duration::from_secs(2))
        } else {
            app.idle.map(|d| app.last_input + d)
        };
        let next = deadline
            .into_iter()
            .chain(sleep)
            .chain(app.wake_deadline)
            .min();
        let revents = wait(
            [
                listener.as_fd().as_raw_fd(),
                display.as_fd().as_raw_fd(),
                socket.as_raw_fd(),
                panel.input_fd(),
                panel.completion_fd(),
                wake.power_fd(),
                wake.cover_fd(),
                saver_fd,
            ],
            next,
        )?;
        let err_mask = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
        anyhow::ensure!(
            !revents[..5].iter().any(|r| r & err_mask != 0),
            "device disconnected"
        );
        if revents[5] & err_mask != 0 {
            wake.drop_power();
        }
        if revents[6] & err_mask != 0 {
            wake.drop_cover();
        }
        if revents[7] != 0 {
            app.reap_saver()?;
            if revents[7] & err_mask != 0
                && let Some(saver) = app.saver.as_mut()
            {
                saver.pidfd = None;
            }
        }
        if revents[0] & libc::POLLIN != 0 {
            while let Some(stream) = listener.accept()? {
                display
                    .handle()
                    .insert_client(stream, Arc::new(ClientState::default()))?;
            }
        }
        if revents[1] & libc::POLLIN != 0 {
            display.dispatch_clients(&mut app)?;
        }
        if revents[2] & libc::POLLIN != 0 {
            let mut buf = [0; 257];
            while let Ok(n) = socket.recv(&mut buf) {
                if let Ok(command) = folio_protocol::decode(&buf[..n]) {
                    app.control(command);
                }
            }
        }
        if revents[3] & libc::POLLIN != 0 {
            for event in panel.input()? {
                app.pointer(event);
            }
        }
        if revents[4] & libc::POLLIN != 0 {
            panel.drain_completions()?;
        }
        if (revents[5] | revents[6]) & libc::POLLIN != 0 {
            for event in wake.poll_events() {
                match event {
                    WakeEvent::PowerPress
                        if app.saver.is_none()
                            && app
                                .last_wake
                                .is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) =>
                    {
                        app.control(Command::Sleep);
                    }
                    WakeEvent::CoverClosed if app.saver.is_none() => {
                        app.control(Command::Sleep);
                    }
                    WakeEvent::PowerPress | WakeEvent::CoverOpened if app.saver.is_some() => {
                        app.wake_saver();
                    }
                    _ => {}
                }
            }
        }
        if app.saver.is_none() && app.idle.is_some_and(|d| app.last_input.elapsed() >= d) {
            if folio_core::usb_plugged_in() {
                app.last_input = Instant::now();
            } else {
                app.control(Command::Sleep);
            }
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
            if output.draw(&mut app, &mut panel)? {
                earliest = Instant::now() + Duration::from_millis(100);
            }
        }
        if app.capture && deadline.is_none() {
            let _ = panel.capture(&here.join("screen.pgm"));
            app.capture = false;
        }
        display.flush_clients()?;
    }
}
