//! Ergonomic e-ink touch keyboard with in-place layer updates, Caps Lock, and terminal bar.
use fltk::{
    app,
    button::Button,
    enums::{Color, Font, FrameType},
    prelude::*,
    window::Window,
};
use folio_protocol::{Command, KeyCode, send};
use std::time::{Duration, Instant};

const WIN_W: i32 = 758;
const WIN_H: i32 = 340;
const DOUBLE_TAP_MS: u64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layer {
    Alpha,
    Sym1,
    Sym2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShiftState {
    Off,
    OneShot,
    CapsLock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAction {
    Code { code: u16, shift: bool },
    ShiftOrMore,
    Ctrl,
    Alt,
    ToggleSym,
    Hide,
}

#[derive(Clone, Copy)]
struct KeySpec {
    label: &'static str,
    action: KeyAction,
}

impl KeySpec {
    const fn ch(label: &'static str, code: u16, shift: bool) -> Self {
        Self {
            label,
            action: KeyAction::Code { code, shift },
        }
    }
    const fn special(label: &'static str, action: KeyAction) -> Self {
        Self { label, action }
    }
}

struct RowGeom {
    y: i32,
    h: i32,
    units: &'static [i32],
}

const ROWS: [RowGeom; 5] = [
    RowGeom {
        y: 3,
        h: 44,
        units: &[1, 1, 1, 1, 1, 1, 1, 1, 1],
    },
    RowGeom {
        y: 50,
        h: 70,
        units: &[1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
    },
    RowGeom {
        y: 123,
        h: 70,
        units: &[1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
    },
    RowGeom {
        y: 196,
        h: 70,
        units: &[3, 2, 2, 2, 2, 2, 2, 2, 3],
    },
    RowGeom {
        y: 269,
        h: 70,
        units: &[2, 1, 5, 1, 1],
    },
];

const ROW0: [KeySpec; 9] = [
    KeySpec::ch("Esc", 1, false),
    KeySpec::ch("Tab", 15, false),
    KeySpec::special("Ctrl", KeyAction::Ctrl),
    KeySpec::special("Alt", KeyAction::Alt),
    KeySpec::ch("←", 105, false),
    KeySpec::ch("↓", 108, false),
    KeySpec::ch("↑", 103, false),
    KeySpec::ch("→", 106, false),
    KeySpec::special("Hide", KeyAction::Hide),
];

const ROW1_LOWER: [KeySpec; 10] = [
    KeySpec::ch("q", 16, false),
    KeySpec::ch("w", 17, false),
    KeySpec::ch("e", 18, false),
    KeySpec::ch("r", 19, false),
    KeySpec::ch("t", 20, false),
    KeySpec::ch("y", 21, false),
    KeySpec::ch("u", 22, false),
    KeySpec::ch("i", 23, false),
    KeySpec::ch("o", 24, false),
    KeySpec::ch("p", 25, false),
];

const ROW1_UPPER: [KeySpec; 10] = [
    KeySpec::ch("Q", 16, true),
    KeySpec::ch("W", 17, true),
    KeySpec::ch("E", 18, true),
    KeySpec::ch("R", 19, true),
    KeySpec::ch("T", 20, true),
    KeySpec::ch("Y", 21, true),
    KeySpec::ch("U", 22, true),
    KeySpec::ch("I", 23, true),
    KeySpec::ch("O", 24, true),
    KeySpec::ch("P", 25, true),
];

const ROW1_SYM1: [KeySpec; 10] = [
    KeySpec::ch("1", 2, false),
    KeySpec::ch("2", 3, false),
    KeySpec::ch("3", 4, false),
    KeySpec::ch("4", 5, false),
    KeySpec::ch("5", 6, false),
    KeySpec::ch("6", 7, false),
    KeySpec::ch("7", 8, false),
    KeySpec::ch("8", 9, false),
    KeySpec::ch("9", 10, false),
    KeySpec::ch("0", 11, false),
];

const ROW1_SYM2: [KeySpec; 10] = [
    KeySpec::ch("[", 26, false),
    KeySpec::ch("]", 27, false),
    KeySpec::ch("{", 26, true),
    KeySpec::ch("}", 27, true),
    KeySpec::ch("#", 4, true),
    KeySpec::ch("%", 6, true),
    KeySpec::ch("^", 7, true),
    KeySpec::ch("*", 9, true),
    KeySpec::ch("+", 13, true),
    KeySpec::ch("=", 13, false),
];

const ROW2_LOWER: [KeySpec; 10] = [
    KeySpec::ch("a", 30, false),
    KeySpec::ch("s", 31, false),
    KeySpec::ch("d", 32, false),
    KeySpec::ch("f", 33, false),
    KeySpec::ch("g", 34, false),
    KeySpec::ch("h", 35, false),
    KeySpec::ch("j", 36, false),
    KeySpec::ch("k", 37, false),
    KeySpec::ch("l", 38, false),
    KeySpec::ch("⌫", 14, false),
];

const ROW2_UPPER: [KeySpec; 10] = [
    KeySpec::ch("A", 30, true),
    KeySpec::ch("S", 31, true),
    KeySpec::ch("D", 32, true),
    KeySpec::ch("F", 33, true),
    KeySpec::ch("G", 34, true),
    KeySpec::ch("H", 35, true),
    KeySpec::ch("J", 36, true),
    KeySpec::ch("K", 37, true),
    KeySpec::ch("L", 38, true),
    KeySpec::ch("⌫", 14, false),
];

const ROW2_SYM1: [KeySpec; 10] = [
    KeySpec::ch("-", 12, false),
    KeySpec::ch("/", 53, false),
    KeySpec::ch(":", 39, true),
    KeySpec::ch(";", 39, false),
    KeySpec::ch("(", 10, true),
    KeySpec::ch(")", 11, true),
    KeySpec::ch("$", 5, true),
    KeySpec::ch("&&", 8, true),
    KeySpec::ch("@", 3, true),
    KeySpec::ch("⌫", 14, false),
];

const ROW2_SYM2: [KeySpec; 10] = [
    KeySpec::ch("_", 12, true),
    KeySpec::ch("\\", 43, false),
    KeySpec::ch("|", 43, true),
    KeySpec::ch("~", 41, true),
    KeySpec::ch("<", 51, true),
    KeySpec::ch(">", 52, true),
    KeySpec::ch("`", 41, false),
    KeySpec::ch("\"", 40, true),
    KeySpec::ch("'", 40, false),
    KeySpec::ch("⌫", 14, false),
];

const ROW3_LOWER: [KeySpec; 9] = [
    KeySpec::special("Shift", KeyAction::ShiftOrMore),
    KeySpec::ch("z", 44, false),
    KeySpec::ch("x", 45, false),
    KeySpec::ch("c", 46, false),
    KeySpec::ch("v", 47, false),
    KeySpec::ch("b", 48, false),
    KeySpec::ch("n", 49, false),
    KeySpec::ch("m", 50, false),
    KeySpec::ch("Enter", 28, false),
];

const ROW3_UPPER: [KeySpec; 9] = [
    KeySpec::special("Shift", KeyAction::ShiftOrMore),
    KeySpec::ch("Z", 44, true),
    KeySpec::ch("X", 45, true),
    KeySpec::ch("C", 46, true),
    KeySpec::ch("V", 47, true),
    KeySpec::ch("B", 48, true),
    KeySpec::ch("N", 49, true),
    KeySpec::ch("M", 50, true),
    KeySpec::ch("Enter", 28, false),
];

const ROW3_SYM1: [KeySpec; 9] = [
    KeySpec::special("#+=", KeyAction::ShiftOrMore),
    KeySpec::ch(".", 52, false),
    KeySpec::ch(",", 51, false),
    KeySpec::ch("?", 53, true),
    KeySpec::ch("!", 2, true),
    KeySpec::ch("'", 40, false),
    KeySpec::ch("\"", 40, true),
    KeySpec::ch("`", 41, false),
    KeySpec::ch("Enter", 28, false),
];

const ROW3_SYM2: [KeySpec; 9] = [
    KeySpec::special("123", KeyAction::ShiftOrMore),
    KeySpec::ch(".", 52, false),
    KeySpec::ch(",", 51, false),
    KeySpec::ch("?", 53, true),
    KeySpec::ch("!", 2, true),
    KeySpec::ch("@", 3, true),
    KeySpec::ch("$", 5, true),
    KeySpec::ch("&&", 8, true),
    KeySpec::ch("Enter", 28, false),
];

const ROW4_ALPHA: [KeySpec; 5] = [
    KeySpec::special("?123", KeyAction::ToggleSym),
    KeySpec::ch(",", 51, false),
    KeySpec::ch("Space", 57, false),
    KeySpec::ch(".", 52, false),
    KeySpec::ch("/", 53, false),
];

const ROW4_SYM: [KeySpec; 5] = [
    KeySpec::special("ABC", KeyAction::ToggleSym),
    KeySpec::ch(",", 51, false),
    KeySpec::ch("Space", 57, false),
    KeySpec::ch(".", 52, false),
    KeySpec::ch("/", 53, false),
];

struct State {
    layer: Layer,
    shift: ShiftState,
    ctrl: bool,
    alt: bool,
    last_shift_tap: Option<Instant>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            layer: Layer::Alpha,
            shift: ShiftState::Off,
            ctrl: false,
            alt: false,
            last_shift_tap: None,
        }
    }
}

impl State {
    fn row_specs(&self, row: usize) -> &'static [KeySpec] {
        let upper = self.shift != ShiftState::Off;
        match (row, self.layer, upper) {
            (0, _, _) => &ROW0,
            (1, Layer::Alpha, false) => &ROW1_LOWER,
            (1, Layer::Alpha, true) => &ROW1_UPPER,
            (1, Layer::Sym1, _) => &ROW1_SYM1,
            (1, Layer::Sym2, _) => &ROW1_SYM2,
            (2, Layer::Alpha, false) => &ROW2_LOWER,
            (2, Layer::Alpha, true) => &ROW2_UPPER,
            (2, Layer::Sym1, _) => &ROW2_SYM1,
            (2, Layer::Sym2, _) => &ROW2_SYM2,
            (3, Layer::Alpha, false) => &ROW3_LOWER,
            (3, Layer::Alpha, true) => &ROW3_UPPER,
            (3, Layer::Sym1, _) => &ROW3_SYM1,
            (3, Layer::Sym2, _) => &ROW3_SYM2,
            (4, Layer::Alpha, _) => &ROW4_ALPHA,
            (4, Layer::Sym1 | Layer::Sym2, _) => &ROW4_SYM,
            _ => unreachable!("five keyboard rows"),
        }
    }

    fn spec_at(&self, row: usize, col: usize) -> KeySpec {
        let mut spec = self.row_specs(row)[col];
        if row == 3 && col == 0 && self.layer == Layer::Alpha && self.shift == ShiftState::CapsLock
        {
            spec.label = "CAPS";
        }
        spec
    }

    fn is_active(&self, action: KeyAction) -> bool {
        match action {
            KeyAction::ShiftOrMore => self.layer == Layer::Alpha && self.shift != ShiftState::Off,
            KeyAction::Ctrl => self.ctrl,
            KeyAction::Alt => self.alt,
            KeyAction::ToggleSym => self.layer != Layer::Alpha,
            _ => false,
        }
    }

    fn press_shift_or_more(&mut self, now: Instant) {
        match self.layer {
            Layer::Alpha => match self.shift {
                ShiftState::Off => {
                    self.shift = ShiftState::OneShot;
                    self.last_shift_tap = Some(now);
                }
                ShiftState::OneShot => {
                    if self.last_shift_tap.is_some_and(|t| {
                        now.saturating_duration_since(t) <= Duration::from_millis(DOUBLE_TAP_MS)
                    }) {
                        self.shift = ShiftState::CapsLock;
                        self.last_shift_tap = None;
                    } else {
                        self.shift = ShiftState::Off;
                        self.last_shift_tap = None;
                    }
                }
                ShiftState::CapsLock => {
                    self.shift = ShiftState::Off;
                    self.last_shift_tap = None;
                }
            },
            Layer::Sym1 => self.layer = Layer::Sym2,
            Layer::Sym2 => self.layer = Layer::Sym1,
        }
    }

    fn press_slot(&mut self, row: usize, col: usize, now: Instant) -> (Option<Command>, bool) {
        let spec = self.spec_at(row, col);
        match spec.action {
            KeyAction::ShiftOrMore => {
                self.press_shift_or_more(now);
                (None, true)
            }
            KeyAction::Ctrl => {
                self.ctrl = !self.ctrl;
                (None, true)
            }
            KeyAction::Alt => {
                self.alt = !self.alt;
                (None, true)
            }
            KeyAction::ToggleSym => {
                self.layer = match self.layer {
                    Layer::Alpha => Layer::Sym1,
                    Layer::Sym1 | Layer::Sym2 => Layer::Alpha,
                };
                if self.shift == ShiftState::OneShot {
                    self.shift = ShiftState::Off;
                }
                (None, true)
            }
            KeyAction::Hide => (Some(Command::Input(false)), false),
            KeyAction::Code { code, shift } => {
                let effective_shift =
                    shift || (self.layer == Layer::Alpha && self.shift != ShiftState::Off);
                let cmd = Command::Key {
                    code: KeyCode::try_from(code).expect("static keyboard layout"),
                    shift: effective_shift,
                    ctrl: self.ctrl,
                    alt: self.alt,
                };
                let mut ui_changed = false;
                if self.shift == ShiftState::OneShot {
                    self.shift = ShiftState::Off;
                    ui_changed = true;
                }
                if self.ctrl {
                    self.ctrl = false;
                    ui_changed = true;
                }
                if self.alt {
                    self.alt = false;
                    ui_changed = true;
                }
                (Some(cmd), ui_changed)
            }
        }
    }
}

fn key_rect(row: usize, col: usize) -> (i32, i32, i32, i32) {
    let geom = &ROWS[row];
    let total: i32 = geom.units.iter().sum();
    let start_unit: i32 = geom.units[..col].iter().sum();
    let end_unit = start_unit + geom.units[col];
    let x0 = start_unit * WIN_W / total;
    let x1 = end_unit * WIN_W / total;
    (x0 + 1, geom.y, x1 - x0 - 2, geom.h)
}

fn label_size_for(row: usize, label: &str) -> i32 {
    if row == 0 {
        if label.len() > 3 { 16 } else { 19 }
    } else if label.len() > 3 {
        19
    } else {
        25
    }
}

fn style_button(b: &mut Button, row: usize, spec: KeySpec, active: bool) {
    let desired_size = label_size_for(row, spec.label);
    let desired_bg = if active { Color::Black } else { Color::White };
    let desired_fg = if active { Color::White } else { Color::Black };
    let mut changed = false;

    if b.label() != spec.label {
        b.set_label(spec.label);
        changed = true;
    }
    if b.label_size() != desired_size {
        b.set_label_size(desired_size);
        changed = true;
    }
    if b.color() != desired_bg {
        b.set_color(desired_bg);
        changed = true;
    }
    if b.label_color() != desired_fg {
        b.set_label_color(desired_fg);
        changed = true;
    }
    if changed {
        b.redraw();
    }
}

fn build_buttons(s: app::Sender<(usize, usize)>, state: &State) -> Vec<Vec<Button>> {
    let mut grid = Vec::with_capacity(ROWS.len());
    for (row, geom) in ROWS.iter().enumerate() {
        let mut row_buttons = Vec::with_capacity(geom.units.len());
        for col in 0..geom.units.len() {
            let (x, y, w, h) = key_rect(row, col);
            let spec = state.spec_at(row, col);
            let mut b = Button::new(x, y, w, h, None);
            b.set_frame(FrameType::BorderBox);
            b.set_label_font(if row == 0 || spec.label.len() > 2 {
                Font::HelveticaBold
            } else {
                Font::Helvetica
            });
            b.clear_visible_focus();
            style_button(&mut b, row, spec, state.is_active(spec.action));
            b.emit(s, (row, col));
            row_buttons.push(b);
        }
        grid.push(row_buttons);
    }
    grid
}

fn update_buttons(grid: &mut [Vec<Button>], state: &State) {
    for (row, row_buttons) in grid.iter_mut().enumerate() {
        for (col, b) in row_buttons.iter_mut().enumerate() {
            let spec = state.spec_at(row, col);
            style_button(b, row, spec, state.is_active(spec.action));
        }
    }
}

fn main() -> anyhow::Result<()> {
    let app = app::App::default();
    let (s, r) = app::channel::<(usize, usize)>();
    let mut w = Window::new(0, 0, WIN_W, WIN_H, "Folio Keyboard");
    w.set_border(false);
    w.set_xclass("org.folio.keyboard");
    w.set_color(Color::White);

    let mut state = State::default();
    let mut grid = build_buttons(s, &state);

    w.end();
    w.show();

    while app.wait() {
        if let Some((row, col)) = r.recv() {
            let (cmd, ui_changed) = state.press_slot(row, col, Instant::now());
            if let Some(command) = cmd {
                send(&command)?;
            }
            if ui_changed {
                update_buttons(&mut grid, &state);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_center(row: usize, col: usize) -> (i32, i32) {
        let (x, y, w, h) = key_rect(row, col);
        (x + w / 2, 596 + y + h / 2)
    }

    #[test]
    fn key_geometry_fits_window_and_reports_exact_test_coords() {
        for (r, geom) in ROWS.iter().enumerate() {
            assert!(geom.y >= 0 && geom.y + geom.h <= WIN_H);
            assert_eq!(State::default().row_specs(r).len(), geom.units.len());
        }
        // 'i' is row 1, col 7
        assert_eq!(ROW1_LOWER[7].label, "i");
        assert_eq!(screen_center(1, 7), (568, 681));
        // 'd' is row 2, col 2
        assert_eq!(ROW2_LOWER[2].label, "d");
        assert_eq!(screen_center(2, 2), (189, 754));
        // 'Enter' is row 3, col 8
        assert_eq!(ROW3_LOWER[8].label, "Enter");
        assert_eq!(screen_center(3, 8), (701, 827));
    }

    #[test]
    fn double_tap_shift_enables_caps_lock_and_persists_across_keys() {
        let mut st = State::default();
        let t0 = Instant::now();
        let (cmd, changed) = st.press_slot(3, 0, t0);
        assert!(cmd.is_none() && changed);
        assert_eq!(st.shift, ShiftState::OneShot);

        let (cmd, changed) = st.press_slot(3, 0, t0 + Duration::from_millis(200));
        assert!(cmd.is_none() && changed);
        assert_eq!(st.shift, ShiftState::CapsLock);
        assert_eq!(st.spec_at(3, 0).label, "CAPS");

        let (cmd, changed) = st.press_slot(1, 0, t0 + Duration::from_millis(300));
        assert!(!changed);
        assert_eq!(
            cmd,
            Some(Command::Key {
                code: KeyCode::try_from(16).unwrap(),
                shift: true,
                ctrl: false,
                alt: false
            })
        );
        assert_eq!(st.shift, ShiftState::CapsLock);
    }

    #[test]
    fn symbol_layers_cover_numbers_and_symbols() {
        let mut st = State::default();
        let now = Instant::now();
        // Switch to Sym1
        st.press_slot(4, 0, now);
        assert_eq!(st.layer, Layer::Sym1);
        assert_eq!(st.spec_at(1, 0).label, "1");
        assert_eq!(st.spec_at(2, 7).label, "&&");
        // Switch to Sym2
        st.press_slot(3, 0, now);
        assert_eq!(st.layer, Layer::Sym2);
        assert_eq!(st.spec_at(1, 0).label, "[");
        assert_eq!(st.spec_at(2, 0).label, "_");
        // Switch back to Alpha
        st.press_slot(4, 0, now);
        assert_eq!(st.layer, Layer::Alpha);
    }
}
