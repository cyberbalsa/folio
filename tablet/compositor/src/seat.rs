use crate::{App, Command, SERIAL_COUNTER, shell::Role};
use folio_panel::TouchEvent;
use folio_protocol::KeyCode;
use smithay::{
    backend::input::{ButtonState, KeyState},
    input::{
        keyboard::FilterResult,
        pointer::{ButtonEvent, MotionEvent},
    },
};
use std::{os::unix::net::UnixDatagram, time::Instant};

impl App {
    pub fn pointer(&mut self, event: TouchEvent) {
        self.last_input = Instant::now();
        let pointer = self.seat.get_pointer().unwrap();
        let time = self.started.elapsed().as_millis() as u32;
        if let TouchEvent::Down(p) | TouchEvent::Move(p) = event {
            let (x, y) = p.xy();
            let focus = self.layers().iter().find_map(|w| {
                let (top, h) = w.bounds(self.keys);
                (y >= top && y < top + h).then(|| (w.surface().clone(), (0., top as f64).into()))
            });
            pointer.motion(
                self,
                focus,
                &MotionEvent {
                    location: (x as f64, y as f64).into(),
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        }
        if !matches!(event, TouchEvent::Move(_)) {
            pointer.button(
                self,
                &ButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    button: 0x110,
                    state: if matches!(event, TouchEvent::Up) {
                        ButtonState::Released
                    } else {
                        ButtonState::Pressed
                    },
                },
            );
        }
        pointer.frame(self);
    }
    fn keystroke(&mut self, code: KeyCode, shift: bool, ctrl: bool, alt: bool) {
        let mods = [
            (shift, 42u32),
            (ctrl, 29),
            (alt, 56),
            (true, u32::from(u16::from(code))),
        ];
        let keyboard = self.seat.get_keyboard().unwrap();
        let time = self.started.elapsed().as_millis() as u32;
        for state in [KeyState::Pressed, KeyState::Released] {
            for i in 0..mods.len() {
                let (used, k) = mods[if state == KeyState::Pressed {
                    i
                } else {
                    mods.len() - 1 - i
                }];
                if used {
                    keyboard.input::<(), _>(
                        self,
                        (k + 8).into(),
                        state,
                        SERIAL_COUNTER.next_serial(),
                        time,
                        |_, _, _| FilterResult::Forward,
                    );
                }
            }
        }
    }
    pub fn control(&mut self, command: Command) {
        use Command::*;
        match command {
            Tap(p) => {
                self.pointer(TouchEvent::Down(p));
                self.pointer(TouchEvent::Up);
            }
            Capture => self.capture = true,
            Key {
                code,
                shift,
                ctrl,
                alt,
            } => {
                self.last_input = Instant::now();
                self.keystroke(code, shift, ctrl, alt);
            }
            Clean => {
                self.dirty = true;
                self.clean = true;
            }
            Timeout => {
                self.last_input = Instant::now();
                self.idle = crate::timeout();
            }
            Status => {
                if let (Ok(sock), Ok(dir)) = (UnixDatagram::unbound(), folio_core::runtime()) {
                    let _ = sock.send_to(b"update", dir.join("status"));
                }
            }
            Sleep => {
                self.last_input = Instant::now();
                if self.saver.is_none() {
                    match folio_core::Component::Saver.command().spawn() {
                        Ok(child) => self.saver = Some(child),
                        Err(e) => eprintln!("screensaver: {e}"),
                    }
                }
            }
            Close => {
                if let Some(w) = self.active()
                    && w.role != Role::Home
                {
                    w.top.send_close();
                }
            }
            Fullscreen(value) => {
                if let Some(w) = self.active() {
                    self.full(&w.top.clone(), value);
                }
            }
            ToggleKeys | Input(_) => {
                self.keys = if let Input(on) = command {
                    on
                } else {
                    !self.keys
                };
                if let Some(w) = self.active() {
                    w.configure(self.keys, true);
                }
                self.dirty = true;
            }
            Home | Next | Back => {
                let mut ids = self
                    .windows
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| w.mapped && w.role.content());
                let index = match command {
                    Home => ids.find(|(_, w)| w.role == Role::Home),
                    Back => ids.rev().nth(1),
                    _ => ids.next(),
                }
                .map(|(i, _)| i);
                if let Some(i) = index {
                    let next = self.windows.remove(i);
                    self.windows.push(next);
                    self.focus();
                }
            }
        }
    }
}
