//! OSK step mode (spec 6.7 amendment, Dec 24, 2026; built
//! Dec 28, 2026): Steam-style letter navigation for wvkbd.
//!
//! While the OSK is up, the left stick and D-pad step a highlight
//! one key at a time across wvkbd's grid; the highlight is the
//! pointer, resting on the current key, and RT clicks it. This
//! module is the pure model: the two landscape grids (6.7.2),
//! stepping (6.7.5), the layer model, and the repeat timers
//! (X hold-to-repeat Backspace, direction and caret repeats).
//! It returns Effects as data; the daemon executes them (pointer
//! hops/clicks through the virtual-pointer actuator, key
//! synthesis through wtype). All IO lives in main.rs and
//! vpointer.rs, so the model is unit-testable without a session.
//!
//! Widths are stored in quarter units (1.0 = 4) so the 0.5 /
//! 0.75 / 1.5 widths in the real layouts stay exact integers.

use std::time::{Duration, Instant};

/// Pinned OSK height in layer-surface (logical) pixels: 110
/// percent of wvkbd's upstream landscape default of 120
/// (Gabriel, Dec 24, 2026; spec 6.7.3). The same value is
/// passed to wvkbd as `-L 132`; a user may override it with
/// `[osk] height` in tongs.toml.
pub const DEFAULT_OSK_HEIGHT: u32 = 132;

/// Hold-to-repeat cadence (spec 6.7.5): a held direction (or X,
/// or a caret bumper) first repeats after 400 ms, then every
/// 150 ms until released.
pub const REPEAT_DELAY: Duration = Duration::from_millis(400);
pub const REPEAT_INTERVAL: Duration = Duration::from_millis(150);

/// Free-pointer speed in logical px/s while the OSK is up: the
/// right stick used to be InputPlumber's relative mouse at
/// 800 pps in the osk profile; since the focus flip (below) it
/// is integrated by the model instead, at the same speed, so
/// the model always knows where the pointer is.
pub const FREE_POINTER_SPEED: f64 = 800.0;

/// Logical focus while the OSK is up (Gabriel, Dec 29, 2026):
/// the pad is always in the niello-osk profile, but RT's
/// meaning flips with where the pointer is. Keyboard: RT
/// presses the highlighted key. App: RT is a plain left click
/// at the pointer's actual position, delivered to the app
/// window under it. A step input flips App -> Keyboard (and
/// hops the pointer back onto the grid); a click outside the
/// OSK rectangle flips Keyboard -> App. The sub-state lives
/// only in the model — no InputPlumber profile swap — so the
/// flip is instant and the profile precedence (capture > osk >
/// keys layer > mode) is untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OskFocus {
    #[default]
    Keyboard,
    App,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// An ordinary key: clicking it types / acts, model unchanged.
    Code,
    /// A modifier key other than Shift (Ctrl, CapsLock, Alt...):
    /// clicking it is wvkbd's business; the model layer does not
    /// change.
    Mod,
    /// The layer's Shift key: LT's side-trip target (one-shot
    /// latch is wvkbd-native).
    Shift,
    /// Switches to the next wvkbd layer.
    NextLayer,
    /// Switches back to the letters layer ("Abc").
    BackLayer,
    /// A layout key (Emoji): leaves the modelled layers.
    Layout,
    /// Inert spacer: occupies width, never pressable, skipped by
    /// stepping.
    Pad,
}

#[derive(Debug, Clone, Copy)]
pub struct KeyDef {
    pub label: &'static str,
    /// Width in quarter units.
    pub width: u32,
    pub kind: KeyKind,
}

const fn k(label: &'static str, width: u32, kind: KeyKind) -> KeyDef {
    KeyDef { label, width, kind }
}
const fn code(label: &'static str, width: u32) -> KeyDef {
    k(label, width, KeyKind::Code)
}
const PAD: KeyDef = k("", 2, KeyKind::Pad);

/// Layer 1, `Landscape` (letters). Spec 6.7.2, from upstream
/// wvkbd's layout.mobintl.h.
pub const LANDSCAPE: &[&[KeyDef]] = &[
    &[
        code("Esc", 4), PAD, code("q", 4), code("w", 4), code("e", 4),
        code("r", 4), code("t", 4), code("y", 4), code("u", 4),
        code("i", 4), code("o", 4), code("p", 4), PAD, code("Tab", 4),
    ],
    &[
        code("Up", 3), code("Down", 3), PAD, code("a", 4), code("s", 4),
        code("d", 4), code("f", 4), code("g", 4), code("h", 4),
        code("j", 4), code("k", 4), code("l", 4), code("'", 4),
        code("/", 4),
    ],
    &[
        code("Left", 3), code("Right", 3), k("Shift", 6, KeyKind::Shift),
        code("z", 4), code("x", 4), code("c", 4), code("v", 4),
        code("b", 4), code("n", 4), code("m", 4), PAD, code("-", 4),
        code("Backspace", 6),
    ],
    &[
        k("NextLayer", 4, KeyKind::NextLayer), code("Compose", 4),
        k("Ctrl", 4, KeyKind::Mod), code(",", 4), code("Space", 20),
        code(".", 4), code("Enter", 8),
    ],
];

/// Layer 2, `LandscapeSpecial` (numbers and symbols), reached by
/// the NextLayer key. Spec 6.7.2.
pub const SPECIAL: &[&[KeyDef]] = &[
    &[
        code("Esc", 4), PAD, code("1", 4), code("2", 4), code("3", 4),
        code("4", 4), code("5", 4), code("6", 4), code("7", 4),
        code("8", 4), code("9", 4), code("0", 4), PAD, code("Tab", 4),
    ],
    &[
        code("PageUp", 4), code("PageDown", 4),
        k("CapsLock", 4, KeyKind::Mod), k("Emoji", 4, KeyKind::Layout),
        code("`", 4), code("'", 4), code("-", 4), code("=", 4),
        code("[", 4), code("]", 4), code("\\", 4), code("/", 4),
        code("Del", 4),
    ],
    &[
        code("Home", 4), code("End", 4), k("Shift", 8, KeyKind::Shift),
        code(";", 4), code("<", 4), code(">", 4), code("Menu", 4),
        code(",", 4), code(".", 4), code("/", 4), PAD,
        code("Backspace", 6),
    ],
    &[
        k("Abc", 4, KeyKind::BackLayer),
        k("NextLayer", 4, KeyKind::NextLayer),
        k("Ctrl", 4, KeyKind::Mod), k("Super", 4, KeyKind::Mod),
        code("Space", 20), k("Alt", 4, KeyKind::Mod),
        k("AltGr", 4, KeyKind::Mod), code("Enter", 8),
    ],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layer {
    #[default]
    Landscape,
    Special,
    /// A wvkbd layer the model does not know (emoji, compose):
    /// step mode suspends until the next show (spec 6.7.7).
    Unmodelled,
}

impl Layer {
    pub fn grid(&self) -> Option<&'static [&'static [KeyDef]]> {
        match self {
            Layer::Landscape => Some(LANDSCAPE),
            Layer::Special => Some(SPECIAL),
            Layer::Unmodelled => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// The OSK's rectangle in output logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// Is a pointer position on the OSK? The boundary belongs
    /// to the keyboard: wvkbd's layer surface owns its edge
    /// rows, so a pointer exactly on the rectangle's edge is
    /// over a key, not over the app (focus flip, Dec 29, 2026).
    pub fn contains(&self, pos: (f64, f64)) -> bool {
        pos.0 >= self.x
            && pos.0 <= self.x + self.w
            && pos.1 >= self.y
            && pos.1 <= self.y + self.h
    }
}

/// One thing the daemon must do on the model's behalf.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Move the pointer to an absolute logical position (the
    /// resting pointer is the highlight).
    MoveTo(f64, f64),
    /// Left-click at the resting pointer position.
    Click,
    /// Synthesize a key (wtype keysym name).
    Key(&'static str),
}

fn row_total(row: &[KeyDef]) -> u32 {
    row.iter().map(|kd| kd.width).sum()
}

/// Offset of key `idx` within its row, in quarter units.
fn key_offset(row: &[KeyDef], idx: usize) -> u32 {
    row.iter().take(idx).map(|kd| kd.width).sum()
}

/// Centre of a key as a fraction of the output width (rows are
/// normalised independently, spec 6.7.2).
fn centre_frac(row: &[KeyDef], idx: usize) -> f64 {
    let kd = &row[idx];
    (key_offset(row, idx) as f64 + kd.width as f64 / 2.0) / row_total(row) as f64
}

/// Indices of the pressable (non-Pad) keys in a row, in order.
fn pressable(row: &[KeyDef]) -> Vec<usize> {
    row.iter()
        .enumerate()
        .filter(|(_, kd)| kd.kind != KeyKind::Pad)
        .map(|(i, _)| i)
        .collect()
}

/// The pressable key in `row` whose centre fraction is nearest
/// `frac`; ties go to the left-hand candidate (spec 6.7.5).
fn nearest_in_row(row: &[KeyDef], frac: f64) -> usize {
    let mut best: Option<(usize, f64)> = None;
    for i in pressable(row) {
        let d = (centre_frac(row, i) - frac).abs();
        match best {
            Some((_, bd)) if d >= bd => {}
            _ => best = Some((i, d)),
        }
    }
    best.map(|(i, _)| i).unwrap_or(0)
}

/// The home cell: Space on the letters layer (spec 6.7.5).
fn home_cell() -> (usize, usize) {
    for (r, row) in LANDSCAPE.iter().enumerate() {
        for (i, kd) in row.iter().enumerate() {
            if kd.label == "Space" {
                return (r, i);
            }
        }
    }
    (3, 4)
}

/// Compute the OSK rectangle from a niri Outputs reply (the JSON
/// `Ok.Outputs` object): the internal panel (eDP) when present,
/// else the first output with a logical geometry. The OSK is
/// anchored to the bottom of the output at full width (spec
/// 6.7.3). Also returns the output's logical size, which the
/// pointer actuator needs as its motion extent.
pub fn osk_rect(outputs: &serde_json::Value, height: u32) -> Option<(Rect, (u32, u32))> {
    let map = outputs.as_object()?;
    let mut names: Vec<&String> = map.keys().collect();
    names.sort_by_key(|n| !n.starts_with("eDP"));
    for name in names {
        let logical = &map[name]["logical"];
        let (w, h) = (
            logical["width"].as_u64()?,
            logical["height"].as_u64()?,
        );
        if w == 0 || h == 0 {
            continue;
        }
        let x = logical["x"].as_i64().unwrap_or(0) as f64;
        let y = logical["y"].as_i64().unwrap_or(0) as f64;
        let rect = Rect {
            x,
            y: y + h as f64 - height as f64,
            w: w as f64,
            h: height as f64,
        };
        return Some((rect, (w as u32, h as u32)));
    }
    None
}

#[derive(Debug, Default)]
pub struct OskState {
    /// The OSK is visible (mirrors the daemon's OSK_SHOWN flag;
    /// set only through on_show / on_hide).
    pub shown: bool,
    /// Step mode engaged for this show: the probe passed and the
    /// rectangle is known, so the osk profile is the reconciler's
    /// desired profile and pad input drives the grid.
    pub step_active: bool,
    layer: Layer,
    /// Current cell: (row, index into the row's full key list,
    /// Pads included in the indexing).
    cell: (usize, usize),
    rect: Option<Rect>,
    /// Logical focus sub-state (see OskFocus): Keyboard on
    /// every show; flips to App on a click outside the OSK
    /// rectangle and back to Keyboard on any step or on a
    /// click inside the rectangle.
    focus: OskFocus,
    /// The pointer's position as the model knows it. While
    /// step mode is engaged the model issues ALL pointer
    /// motion — grid hops through the actuator and the free
    /// right stick integrated in tick — so this is exact, not
    /// an estimate. (A touchscreen tap moves the compositor's
    /// pointer without the model seeing it; the next hop or
    /// step re-syncs, and a tap is itself a direct app
    /// interaction, so the desync window is benign.)
    pointer: Option<(f64, f64)>,
    /// Logical size of the output the OSK sits on, captured at
    /// show time; the free pointer clamps to it.
    output: Option<(f64, f64)>,
    /// Right-stick deflection per direction (0.0..=1.0),
    /// indexed by dir_idx; integrated into pointer motion by
    /// tick at FREE_POINTER_SPEED.
    ptr_axis: [f64; 4],
    /// When tick last ran, for the motion integration step.
    last_tick: Option<Instant>,
    /// A direction currently held (for hold-to-repeat): the
    /// direction, when it was pressed, when it last stepped.
    held_dir: Option<(Dir, Instant, Instant)>,
    /// Directions currently engaged (pressed and not yet
    /// released), so analog re-triggers of the same direction do
    /// not double-step: a step fires on the rising edge only
    /// (spec 6.7.5 flick definition).
    engaged: [bool; 4],
    /// X (ui_action) press state, used in both modes: in shell
    /// mode a tap is a Backspace and a hold does nothing; while
    /// the OSK is shown, holding past REPEAT_DELAY starts the
    /// Backspace repeater (spec 6.7.5 / Q5).
    x_pressed_at: Option<Instant>,
    x_repeating: bool,
    x_last_repeat: Option<Instant>,
    /// A caret bumper currently held: (is_left, pressed_at,
    /// last_repeat_at).
    held_caret: Option<(bool, Instant, Instant)>,
    /// Single-shot actions currently latched down (pressed, not
    /// yet released), indexed by Shot. A press is a level, not
    /// an edge: the analog triggers (RT/LT) stream value updates
    /// while held, so without this latch every streamed update
    /// re-fires the action (Dec 28, 2026: one RT hold typed the
    /// highlighted key once per InputEvent). Directions have
    /// their own latch (engaged); X and the caret bumpers track
    /// press state for their repeaters; the single-shot actions
    /// fire through shot_edge.
    shot_latched: [bool; 5],
}

/// The OSK profile's single-shot button actions: each fires
/// once per physical press, on the rising edge (see
/// OskState::shot_edge). Hold-to-repeat belongs to directions,
/// X and the caret bumpers only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shot {
    Confirm,
    Shift,
    Enter,
    Space,
    Layer,
}

impl Shot {
    fn idx(self) -> usize {
        match self {
            Shot::Confirm => 0,
            Shot::Shift => 1,
            Shot::Enter => 2,
            Shot::Space => 3,
            Shot::Layer => 4,
        }
    }
}

fn dir_idx(d: Dir) -> usize {
    match d {
        Dir::Up => 0,
        Dir::Down => 1,
        Dir::Left => 2,
        Dir::Right => 3,
    }
}

impl OskState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn layer(&self) -> Layer {
        self.layer
    }

    /// The logical focus sub-state (see OskFocus). The daemon
    /// compares it across an event to fire the focus toast on
    /// flips only.
    pub fn focus(&self) -> OskFocus {
        self.focus
    }

    /// The pointer position as the model knows it (see the
    /// field note): exact while step mode is engaged.
    pub fn pointer_pos(&self) -> Option<(f64, f64)> {
        self.pointer
    }

    /// Record where an effect list leaves the pointer: the
    /// last MoveTo wins (shift's side trip ends back on the
    /// cell, a confirm's re-assert lands on the cell, and so
    /// on). Every effect list the model returns while step
    /// mode is engaged passes through here.
    fn track(&mut self, fx: &[Effect]) {
        for e in fx {
            if let Effect::MoveTo(x, y) = e {
                self.pointer = Some((*x, *y));
            }
        }
    }

    pub fn cell(&self) -> (usize, usize) {
        self.cell
    }

    pub fn cell_label(&self) -> Option<&'static str> {
        let grid = self.layer.grid()?;
        Some(grid[self.cell.0][self.cell.1].label)
    }

    /// Absolute logical centre of the current cell, if the
    /// rectangle is known.
    pub fn cell_centre(&self) -> Option<(f64, f64)> {
        let rect = self.rect?;
        let grid = self.layer.grid()?;
        let row = grid[self.cell.0];
        let cx = rect.x + centre_frac(row, self.cell.1) * rect.w;
        let cy = rect.y + (self.cell.0 as f64 + 0.5) * (rect.h / grid.len() as f64);
        Some((cx, cy))
    }

    fn centre_of(&self, layer: Layer, cell: (usize, usize)) -> Option<(f64, f64)> {
        let rect = self.rect?;
        let grid = layer.grid()?;
        let row = grid[cell.0];
        let cx = rect.x + centre_frac(row, cell.1) * rect.w;
        let cy = rect.y + (cell.0 as f64 + 0.5) * (rect.h / grid.len() as f64);
        Some((cx, cy))
    }

    /// The OSK was shown. `rect` is the computed OSK rectangle
    /// and `probe_ok` the pointer-actuator probe result; step
    /// mode engages only when both are good (spec 6.7.4). On
    /// engagement the highlight homes to Space and the pointer
    /// hops there. Logical focus starts at Keyboard on every
    /// show (the pre-flip behaviour). `output` is the output's
    /// logical size, the free pointer's clamp bounds.
    pub fn on_show(
        &mut self,
        rect: Option<Rect>,
        probe_ok: bool,
        output: Option<(f64, f64)>,
    ) -> Vec<Effect> {
        self.shown = true;
        self.layer = Layer::Landscape;
        self.cell = home_cell();
        self.rect = rect;
        self.focus = OskFocus::Keyboard;
        self.pointer = None;
        self.output = output;
        self.ptr_axis = [0.0; 4];
        self.last_tick = None;
        self.held_dir = None;
        self.engaged = [false; 4];
        self.held_caret = None;
        self.shot_latched = [false; 5];
        self.step_active = probe_ok && rect.is_some();
        let fx = if self.step_active {
            match self.cell_centre() {
                Some((x, y)) => vec![Effect::MoveTo(x, y)],
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        self.track(&fx);
        fx
    }

    /// The OSK was hidden, by any path: step state clears, the
    /// X repeater stops, and the caller restores the mode/layer
    /// profile through the reconciler.
    pub fn on_hide(&mut self) {
        self.shown = false;
        self.step_active = false;
        self.layer = Layer::Landscape;
        self.rect = None;
        self.focus = OskFocus::Keyboard;
        self.pointer = None;
        self.output = None;
        self.ptr_axis = [0.0; 4];
        self.last_tick = None;
        self.held_dir = None;
        self.engaged = [false; 4];
        self.held_caret = None;
        self.shot_latched = [false; 5];
        self.x_repeating = false;
        self.x_last_repeat = None;
    }

    /// Rising-edge gate for the single-shot actions (confirm,
    /// shift, enter, space, layer). `value` is the raw
    /// InputPlumber event value: the gate returns true on the
    /// first value >= 0.5 of a press; further values while held
    /// (an analog trigger streams them continuously) return
    /// false until a release (< 0.3, the same hysteresis band
    /// direction_event uses) re-arms the gate. Values inside
    /// the band change nothing.
    pub fn shot_edge(&mut self, shot: Shot, value: f64) -> bool {
        let idx = shot.idx();
        if value >= 0.5 {
            if self.shot_latched[idx] {
                false
            } else {
                self.shot_latched[idx] = true;
                true
            }
        } else if value < 0.3 {
            self.shot_latched[idx] = false;
            false
        } else {
            false
        }
    }

    /// One step in `dir`, if the cell actually moves. Returns
    /// the hop effect for the new cell. Stepping wraps (Gabriel,
    /// Dec 28, 2026, amending spec 6.7.5): left/right walk the
    /// flattened row-major sequence of pressable keys, so
    /// stepping right off a row's last key lands on the next
    /// row's first key, the grid's last key wraps to its first,
    /// and left mirrors it (text-flow wrap; wrap targets are
    /// keys, not columns, so irregular rows with wide keys and
    /// Pads need no special cases). Up/down move by row with
    /// the row index modulo the row count, landing by the
    /// nearest-centre rule as before, so the bottom row wraps
    /// to the top and the top to the bottom. The two rules
    /// never interact: left/right inputs follow the horizontal
    /// rule, up/down inputs the vertical one.
    fn do_step(&mut self, dir: Dir) -> Vec<Effect> {
        let Some(grid) = self.layer.grid() else {
            return Vec::new();
        };
        let (row_i, key_i) = self.cell;
        let row = grid[row_i];
        let new_cell = match dir {
            Dir::Left | Dir::Right => {
                let mut flat: Vec<(usize, usize)> = Vec::new();
                for (r, grow) in grid.iter().enumerate() {
                    for i in pressable(grow) {
                        flat.push((r, i));
                    }
                }
                let Some(pos) = flat.iter().position(|&c| c == self.cell) else {
                    return Vec::new();
                };
                let next = if dir == Dir::Left {
                    (pos + flat.len() - 1) % flat.len()
                } else {
                    (pos + 1) % flat.len()
                };
                flat[next]
            }
            Dir::Up | Dir::Down => {
                let nrows = grid.len();
                let target = if dir == Dir::Up {
                    (row_i + nrows - 1) % nrows
                } else {
                    (row_i + 1) % nrows
                };
                (
                    target,
                    nearest_in_row(grid[target], centre_frac(row, key_i)),
                )
            }
        };
        if new_cell == self.cell {
            return Vec::new();
        }
        self.cell = new_cell;
        match self.cell_centre() {
            Some((x, y)) => vec![Effect::MoveTo(x, y)],
            None => Vec::new(),
        }
    }

    /// A direction event from the pad (D-pad press, or a stick
    /// flick crossing the profile deadzone). `value` is the
    /// InputPlumber event value: >= 0.5 is an engagement, < 0.3
    /// a release (hysteresis, spec 6.7.5); between them nothing
    /// changes. A step fires on the rising edge only; holding is
    /// the repeater's job (tick).
    pub fn direction_event(&mut self, dir: Dir, value: f64, now: Instant) -> Vec<Effect> {
        let idx = dir_idx(dir);
        if value >= 0.5 {
            if self.engaged[idx] {
                return Vec::new();
            }
            self.engaged[idx] = true;
            if !self.step_active {
                return Vec::new();
            }
            // A step is a claim on the keyboard: from the App
            // sub-state it flips logical focus back and the
            // step's hop snaps the pointer onto the grid
            // (focus flip, Dec 29, 2026).
            self.focus = OskFocus::Keyboard;
            self.held_dir = Some((dir, now, now));
            let fx = self.do_step(dir);
            self.track(&fx);
            fx
        } else if value < 0.3 {
            self.engaged[idx] = false;
            if matches!(self.held_dir, Some((d, _, _)) if d == dir) {
                self.held_dir = None;
            }
            Vec::new()
        } else {
            Vec::new()
        }
    }

    /// Timer poll (the daemon calls this on a short cadence):
    /// drives the direction repeater, the X Backspace repeater
    /// and the caret repeater.
    pub fn tick(&mut self, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        // Free-pointer integration (focus flip, Dec 29, 2026):
        // the right stick's deflection, integrated at
        // FREE_POINTER_SPEED and clamped to the output. Runs
        // in both sub-states — in App it aims the next click,
        // in Keyboard it aims the click that flips to App.
        // Motion alone never flips focus; only steps and
        // clicks do.
        let dt = match self.last_tick {
            Some(t) => now.duration_since(t).min(Duration::from_millis(100)),
            None => Duration::ZERO,
        };
        self.last_tick = Some(now);
        if self.step_active && dt > Duration::ZERO {
            let dx = self.ptr_axis[dir_idx(Dir::Right)]
                - self.ptr_axis[dir_idx(Dir::Left)];
            let dy = self.ptr_axis[dir_idx(Dir::Down)]
                - self.ptr_axis[dir_idx(Dir::Up)];
            let len = (dx * dx + dy * dy).sqrt();
            if len > 0.0 {
                let dist = FREE_POINTER_SPEED * len.min(1.0) * dt.as_secs_f64();
                let start = self.pointer.or_else(|| self.cell_centre());
                if let (Some((px, py)), Some(rect)) = (start, self.rect) {
                    let (mut nx, mut ny) = (px + dx / len * dist, py + dy / len * dist);
                    let top = match self.output {
                        Some((_, oh)) => rect.y + rect.h - oh,
                        None => 0.0,
                    };
                    nx = nx.clamp(rect.x, rect.x + rect.w);
                    ny = ny.clamp(top, rect.y + rect.h);
                    if (nx - px).abs() > 0.01 || (ny - py).abs() > 0.01 {
                        self.pointer = Some((nx, ny));
                        out.push(Effect::MoveTo(nx, ny));
                    }
                }
            }
        }
        if self.step_active {
            if let Some((dir, pressed_at, last)) = self.held_dir {
                if now.duration_since(pressed_at) >= REPEAT_DELAY
                    && now.duration_since(last) >= REPEAT_INTERVAL
                {
                    // A repeat is step input too: it holds the
                    // Keyboard sub-state (see direction_event).
                    self.focus = OskFocus::Keyboard;
                    out.extend(self.do_step(dir));
                    if let Some((_, _, l)) = &mut self.held_dir {
                        *l = now;
                    }
                }
            }
            if let Some((left, pressed_at, last)) = self.held_caret {
                if now.duration_since(pressed_at) >= REPEAT_DELAY
                    && now.duration_since(last) >= REPEAT_INTERVAL
                {
                    out.push(Effect::Key(if left { "Left" } else { "Right" }));
                    if let Some((_, _, l)) = &mut self.held_caret {
                        *l = now;
                    }
                }
            }
        }
        // X hold-to-repeat exists only while the OSK is up
        // (spec 6.7.5); in shell mode a hold does nothing.
        if self.shown {
            if let Some(pressed_at) = self.x_pressed_at {
                if !self.x_repeating
                    && now.duration_since(pressed_at) >= REPEAT_DELAY
                {
                    self.x_repeating = true;
                    self.x_last_repeat = Some(now);
                    out.push(Effect::Key("BackSpace"));
                } else if self.x_repeating
                    && self
                        .x_last_repeat
                        .is_some_and(|l| now.duration_since(l) >= REPEAT_INTERVAL)
                {
                    self.x_last_repeat = Some(now);
                    out.push(Effect::Key("BackSpace"));
                }
            }
        }
        self.track(&out);
        out
    }

    /// A right-stick deflection for the free pointer (focus
    /// flip, Dec 29, 2026). The osk profile maps the stick's
    /// four directions to ui_osk_ptr_* events carrying the
    /// axis deflection; the model stores it per direction and
    /// tick integrates it into pointer motion. A small floor
    /// below the profile's deadzone treats drift as released.
    pub fn pointer_event(&mut self, dir: Dir, value: f64) {
        let v = if value < 0.12 {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        };
        self.ptr_axis[dir_idx(dir)] = v;
    }

    /// A hop to the current cell's centre, when step mode is
    /// engaged: the daemon uses this to repair the resting
    /// pointer after a show, because the show-time hop itself
    /// is not reliable (see on_show's caller in main.rs: the
    /// hop is issued before the InputPlumber profile swap and
    /// the wvkbd surface map, and a motion sent in that window
    /// does not survive — the pointer is found afterwards at
    /// its pre-show position; verified on device Dec 28, 2026).
    pub fn current_hop(&self) -> Vec<Effect> {
        if !self.step_active {
            return Vec::new();
        }
        match self.cell_centre() {
            Some((x, y)) => vec![Effect::MoveTo(x, y)],
            None => Vec::new(),
        }
    }

    /// RT: press the highlighted key. The click is preceded by
    /// a hop to the current cell's centre: the resting pointer
    /// is the highlight only as long as nothing disturbed it,
    /// and two things do — the show-time hop can be lost in
    /// the profile-swap window (see current_hop), and the free
    /// right-stick pointer can drift it while the OSK is up.
    /// Re-asserting makes RT press the model's cell, always.
    /// Layer keys move the model; the Emoji layout key
    /// suspends step mode (spec 6.7.7).
    pub fn confirm(&mut self) -> Vec<Effect> {
        if !self.step_active {
            return Vec::new();
        }
        let Some(grid) = self.layer.grid() else {
            return Vec::new();
        };
        let kd = grid[self.cell.0][self.cell.1];
        let mut out = self.current_hop();
        out.push(Effect::Click);
        match kd.kind {
            KeyKind::NextLayer => {
                // From the letters layer this is the modelled
                // switch to Special. Special's own NextLayer
                // leaves the modelled set (wvkbd continues to
                // further layouts Tongs does not model).
                let clicked_frac = centre_frac(grid[self.cell.0], self.cell.1);
                if self.layer == Layer::Landscape {
                    self.switch_layer(Layer::Special, clicked_frac);
                    if let Some((x, y)) = self.cell_centre() {
                        out.push(Effect::MoveTo(x, y));
                    }
                } else {
                    self.layer = Layer::Unmodelled;
                    self.step_active = false;
                }
            }
            KeyKind::BackLayer => {
                let clicked_frac = centre_frac(grid[self.cell.0], self.cell.1);
                self.switch_layer(Layer::Landscape, clicked_frac);
                if let Some((x, y)) = self.cell_centre() {
                    out.push(Effect::MoveTo(x, y));
                }
            }
            KeyKind::Layout => {
                self.layer = Layer::Unmodelled;
                self.step_active = false;
            }
            _ => {}
        }
        self.track(&out);
        out
    }

    /// RT, routed by pointer position (focus flip, Dec 29,
    /// 2026): the daemon's ui_osk_confirm dispatch calls this
    /// (through the single-shot gate), never confirm()
    /// directly. Pointer OUTSIDE the OSK rectangle: a plain
    /// left click at the pointer's actual position — no hop —
    /// delivered to the app window under it (niri's
    /// click-to-focus then gives that window focus naturally),
    /// and logical focus flips to App. Pointer INSIDE the
    /// rectangle (boundary included, see Rect::contains):
    /// the highlighted key is pressed as always, and logical
    /// focus is (or stays) Keyboard. With no tracked position
    /// the keyboard path is taken, matching the pre-flip
    /// behaviour exactly.
    pub fn confirm_press(&mut self) -> Vec<Effect> {
        if !self.step_active {
            return Vec::new();
        }
        if let (Some(pos), Some(rect)) = (self.pointer, self.rect) {
            if !rect.contains(pos) {
                self.focus = OskFocus::App;
                return vec![Effect::Click];
            }
        }
        self.focus = OskFocus::Keyboard;
        self.confirm()
    }

    /// Move the model to `layer`, landing on the key whose
    /// centre is nearest the given width fraction (the position
    /// the user was just looking at).
    fn switch_layer(&mut self, layer: Layer, frac: f64) {
        self.layer = layer;
        if let Some(grid) = layer.grid() {
            // Land in the row nearest the old cell's row, on the
            // key nearest the fraction: layer keys sit in the
            // bottom row in both grids, and Menu's landing rule
            // preserves the current cell's position, which for a
            // bottom-row layer key is the bottom row anyway.
            let row = self.cell.0.min(grid.len() - 1);
            self.cell = (row, nearest_in_row(grid[row], frac));
        }
        self.held_dir = None;
        self.held_caret = None;
    }

    /// LT: one-shot Shift. Hop to the current layer's Shift key,
    /// click it (wvkbd's native latch flips the labels), hop
    /// back. The model cell does not move (spec 6.7.5).
    pub fn shift(&mut self) -> Vec<Effect> {
        if !self.step_active {
            return Vec::new();
        }
        let Some(grid) = self.layer.grid() else {
            return Vec::new();
        };
        let mut shift_cell = None;
        for (r, row) in grid.iter().enumerate() {
            for (i, kd) in row.iter().enumerate() {
                if kd.kind == KeyKind::Shift {
                    shift_cell = Some((r, i));
                }
            }
        }
        let (Some(sc), Some(back)) = (shift_cell, self.cell_centre()) else {
            return Vec::new();
        };
        let Some((sx, sy)) = self.centre_of(self.layer, sc) else {
            return Vec::new();
        };
        let fx = vec![
            Effect::MoveTo(sx, sy),
            Effect::Click,
            Effect::MoveTo(back.0, back.1),
        ];
        self.track(&fx);
        fx
    }

    /// Menu: switch layer by clicking the layer key, landing on
    /// the key nearest the current cell's position in the new
    /// layer (spec 6.7.5).
    pub fn layer_key(&mut self) -> Vec<Effect> {
        if !self.step_active {
            return Vec::new();
        }
        let Some(grid) = self.layer.grid() else {
            return Vec::new();
        };
        let want = match self.layer {
            Layer::Landscape => KeyKind::NextLayer,
            Layer::Special => KeyKind::BackLayer,
            Layer::Unmodelled => return Vec::new(),
        };
        let mut target = None;
        for (r, row) in grid.iter().enumerate() {
            for (i, kd) in row.iter().enumerate() {
                if kd.kind == want {
                    target = Some((r, i));
                }
            }
        }
        let (Some(tc), Some((tx, ty))) = (target, target.and_then(|t| self.centre_of(self.layer, t)))
        else {
            return Vec::new();
        };
        let cur_frac = centre_frac(grid[self.cell.0], self.cell.1);
        let cur_row = self.cell.0;
        let mut out = vec![Effect::MoveTo(tx, ty), Effect::Click];
        let dest = if want == KeyKind::NextLayer {
            Layer::Special
        } else {
            Layer::Landscape
        };
        self.layer = dest;
        if let Some(dgrid) = dest.grid() {
            let row = cur_row.min(dgrid.len() - 1);
            self.cell = (row, nearest_in_row(dgrid[row], cur_frac));
        }
        self.held_dir = None;
        self.held_caret = None;
        if let Some((x, y)) = self.cell_centre() {
            out.push(Effect::MoveTo(x, y));
        }
        let _ = tc;
        self.track(&out);
        out
    }

    /// A (ui_osk_enter): Return, highlight does not move.
    pub fn enter(&mut self) -> Vec<Effect> {
        if self.shown {
            vec![Effect::Key("Return")]
        } else {
            Vec::new()
        }
    }

    /// Y (ui_osk_space): Space, highlight does not move.
    pub fn space(&mut self) -> Vec<Effect> {
        if self.shown {
            vec![Effect::Key("space")]
        } else {
            Vec::new()
        }
    }

    /// LB/RB press: move the text caret one character, and arm
    /// the hold-to-repeat (same cadence as stepping).
    pub fn caret_press(&mut self, left: bool, now: Instant) -> Vec<Effect> {
        if !self.shown {
            return Vec::new();
        }
        self.held_caret = Some((left, now, now));
        vec![Effect::Key(if left { "Left" } else { "Right" })]
    }

    pub fn caret_release(&mut self, left: bool) {
        if matches!(self.held_caret, Some((l, _, _)) if l == left) {
            self.held_caret = None;
        }
    }

    /// X press (ui_action), both modes: record the press; the
    /// repeater (OSK mode only) is driven by tick.
    pub fn x_press(&mut self, now: Instant) {
        self.x_pressed_at = Some(now);
        self.x_repeating = false;
        self.x_last_repeat = None;
    }

    /// X release. A tap (released before the repeater started)
    /// is one Backspace, in both modes. If the repeater ran, the
    /// release is swallowed. In shell mode a hold that never
    /// repeated also fires nothing (spec 6.7.5: X hold in shell
    /// mode does nothing — it does not summon the OSK).
    pub fn x_release(&mut self, now: Instant) -> Vec<Effect> {
        let Some(pressed_at) = self.x_pressed_at.take() else {
            return Vec::new();
        };
        let was_repeating = std::mem::replace(&mut self.x_repeating, false);
        self.x_last_repeat = None;
        if was_repeating {
            return Vec::new();
        }
        if !self.shown && now.duration_since(pressed_at) >= REPEAT_DELAY {
            return Vec::new();
        }
        vec![Effect::Key("BackSpace")]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown_state() -> OskState {
        let mut st = OskState::new();
        let rect = Rect { x: 0.0, y: 588.0, w: 1280.0, h: 132.0 };
        let fx = st.on_show(Some(rect), true, Some((1280.0, 720.0)));
        assert!(st.step_active);
        assert_eq!(fx.len(), 1);
        st
    }

    /// Drive the free pointer with a held stick direction for
    /// `ms` of model time (20 ms ticks), then release it.
    fn drive_pointer(st: &mut OskState, dir: Dir, t: Instant, ms: u64) {
        st.pointer_event(dir, 1.0);
        let mut now = t;
        // The first tick only arms last_tick (dt = 0).
        st.tick(now);
        for _ in 0..(ms / 20) {
            now += Duration::from_millis(20);
            st.tick(now);
        }
        st.pointer_event(dir, 0.0);
    }

    #[test]
    fn grids_match_the_spec_tables() {
        // Row totals in quarter units: 13.0 = 52, row 4 of the
        // letters layer is 12.0 = 48 (spec 6.7.2).
        for grid in [LANDSCAPE, SPECIAL] {
            assert_eq!(grid.len(), 4);
        }
        for row in &LANDSCAPE[..3] {
            assert_eq!(row_total(row), 52);
        }
        assert_eq!(row_total(LANDSCAPE[3]), 48);
        for row in SPECIAL {
            assert_eq!(row_total(row), 52);
        }
        // Every row has pressable keys and exactly one Shift in
        // each modelled layer.
        for grid in [LANDSCAPE, SPECIAL] {
            for row in grid {
                assert!(!pressable(row).is_empty());
            }
            let shifts = grid
                .iter()
                .flat_map(|r| r.iter())
                .filter(|kd| kd.kind == KeyKind::Shift)
                .count();
            assert_eq!(shifts, 1);
        }
    }

    #[test]
    fn home_is_space_and_centre_matches_spec() {
        let st = shown_state();
        assert_eq!(st.cell_label(), Some("Space"));
        // Space centre: 6.5/12 of 1280 wide, row 4 centre at
        // 588 + 3.5 * 33 (spec 6.7.3 worked numbers).
        let (x, y) = st.cell_centre().unwrap();
        assert!((x - 1280.0 * 6.5 / 12.0).abs() < 0.01, "x={x}");
        assert!((y - 703.5).abs() < 0.01, "y={y}");
    }

    #[test]
    fn spec_step_walk_space_up_is_b_then_h() {
        // Acceptance walk step 2 (spec 6.7.8): from Space, up
        // lands on b (nearest-centre rule), up again on h.
        let mut st = shown_state();
        let t = Instant::now();
        st.direction_event(Dir::Up, 1.0, t);
        assert_eq!(st.cell_label(), Some("b"));
        st.direction_event(Dir::Up, 0.0, t);
        st.direction_event(Dir::Up, 1.0, t);
        assert_eq!(st.cell_label(), Some("h"));
        st.direction_event(Dir::Down, 0.0, t);
        st.direction_event(Dir::Down, 1.0, t);
        assert_eq!(st.cell_label(), Some("b"));
    }

    #[test]
    fn steps_wrap_at_edges_and_skip_pads() {
        let mut st = shown_state();
        let t = Instant::now();
        // From Space step left repeatedly: , Ctrl Compose
        // NextLayer, then the text-flow wrap lands on the
        // previous row's last key (Backspace) and keeps going.
        let mut labels = Vec::new();
        for _ in 0..6 {
            st.direction_event(Dir::Left, 1.0, t);
            st.direction_event(Dir::Left, 0.0, t);
            labels.push(st.cell_label().unwrap());
        }
        assert_eq!(
            labels,
            [",", "Ctrl", "Compose", "NextLayer", "Backspace", "-"]
        );
    }

    #[test]
    fn wrap_right_at_row_end_lands_on_next_rows_first_key() {
        let mut st = shown_state();
        let t = Instant::now();
        // Tab is the first row's last pressable key; Right
        // wraps to the second row's first key (Up).
        st.cell = (0, 13);
        assert_eq!(st.cell_label(), Some("Tab"));
        st.direction_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell(), (1, 0));
        assert_eq!(st.cell_label(), Some("Up"));
        st.direction_event(Dir::Right, 0.0, t);
        // Enter is the grid's last key; Right wraps to Esc,
        // the grid's first key.
        st.cell = (3, 6);
        assert_eq!(st.cell_label(), Some("Enter"));
        st.direction_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell(), (0, 0));
        assert_eq!(st.cell_label(), Some("Esc"));
    }

    #[test]
    fn wrap_left_at_row_start_lands_on_previous_rows_last_key() {
        let mut st = shown_state();
        let t = Instant::now();
        // Up is the second row's first pressable key; Left
        // wraps to the first row's last key (Tab).
        st.cell = (1, 0);
        assert_eq!(st.cell_label(), Some("Up"));
        st.direction_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell(), (0, 13));
        assert_eq!(st.cell_label(), Some("Tab"));
        st.direction_event(Dir::Left, 0.0, t);
        // Esc is the grid's first key; Left wraps to Enter,
        // the grid's last key.
        st.cell = (0, 0);
        assert_eq!(st.cell_label(), Some("Esc"));
        st.direction_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell(), (3, 6));
        assert_eq!(st.cell_label(), Some("Enter"));
    }

    #[test]
    fn wrap_down_off_the_bottom_row_lands_on_the_top_row() {
        let mut st = shown_state();
        let t = Instant::now();
        // Space is in the bottom row; Down wraps to the top
        // row by the nearest-centre rule: Space's fraction
        // (26/48) lands on y (28/52).
        assert_eq!(st.cell_label(), Some("Space"));
        st.direction_event(Dir::Down, 1.0, t);
        assert_eq!(st.cell(), (0, 7));
        assert_eq!(st.cell_label(), Some("y"));
        st.direction_event(Dir::Down, 0.0, t);
        // Up from the top row wraps back to the bottom row:
        // y's fraction (28/52) lands back on Space (26/48).
        st.direction_event(Dir::Up, 1.0, t);
        assert_eq!(st.cell(), (3, 4));
        assert_eq!(st.cell_label(), Some("Space"));
    }

    #[test]
    fn hold_to_repeat_flows_across_the_grid_seam() {
        let mut st = shown_state();
        let t = Instant::now();
        // Hold Right from the grid's last key: the rising edge
        // wraps to Esc, and the repeater keeps flowing across
        // the seam at the usual cadence — no stall at the seam
        // and no double-step at a single instant.
        st.cell = (3, 6);
        assert_eq!(st.cell_label(), Some("Enter"));
        st.direction_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell_label(), Some("Esc"));
        assert!(st.tick(t + Duration::from_millis(399)).is_empty());
        let fx = st.tick(t + REPEAT_DELAY);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("q"));
        assert!(st.tick(t + REPEAT_DELAY).is_empty());
        let fx = st.tick(t + REPEAT_DELAY + REPEAT_INTERVAL);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("w"));
        st.direction_event(Dir::Right, 0.0, t);
        assert!(st
            .tick(t + REPEAT_DELAY + REPEAT_INTERVAL * 3)
            .is_empty());
    }

    #[test]
    fn hold_to_repeat_flows_across_a_row_seam() {
        let mut st = shown_state();
        let t = Instant::now();
        // Hold Right from Tab (first row's last key): the edge
        // wraps to the second row's first key (Up) and the
        // first repeat steps on to Down, same cadence.
        st.cell = (0, 13);
        st.direction_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell_label(), Some("Up"));
        let fx = st.tick(t + REPEAT_DELAY);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("Down"));
        st.direction_event(Dir::Right, 0.0, t);
    }

    #[test]
    fn horizontal_steps_go_key_by_key() {
        let mut st = shown_state();
        let t = Instant::now();
        st.direction_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell_label(), Some(","));
        st.direction_event(Dir::Left, 0.0, t);
        st.direction_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell_label(), Some("Ctrl"));
        st.direction_event(Dir::Left, 0.0, t);
        st.direction_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell_label(), Some(","));
    }

    #[test]
    fn rising_edge_only_and_hysteresis() {
        let mut st = shown_state();
        let t = Instant::now();
        // Analog drift updates while engaged do not re-step.
        st.direction_event(Dir::Right, 1.0, t);
        let cell = st.cell();
        assert!(st.direction_event(Dir::Right, 0.7, t).is_empty());
        assert!(st.direction_event(Dir::Right, 0.45, t).is_empty());
        assert_eq!(st.cell(), cell);
        // Dropping below 0.3 re-arms; the next crossing steps.
        st.direction_event(Dir::Right, 0.1, t);
        st.direction_event(Dir::Right, 1.0, t);
        assert_ne!(st.cell(), cell);
    }

    #[test]
    fn hold_to_repeat_steps_after_delay() {
        let mut st = shown_state();
        let t = Instant::now();
        st.direction_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell_label(), Some(","));
        // Before the delay: nothing.
        assert!(st.tick(t + Duration::from_millis(399)).is_empty());
        // At the delay: one repeat.
        let fx = st.tick(t + REPEAT_DELAY);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("Ctrl"));
        // Interval gates the next one.
        assert!(st.tick(t + REPEAT_DELAY + Duration::from_millis(100)).is_empty());
        assert_eq!(st.tick(t + REPEAT_DELAY + REPEAT_INTERVAL).len(), 1);
        // Release stops it.
        st.direction_event(Dir::Left, 0.0, t);
        assert!(st
            .tick(t + REPEAT_DELAY + REPEAT_INTERVAL * 3)
            .is_empty());
    }

    #[test]
    fn shift_side_trip_returns_to_the_same_key() {
        let mut st = shown_state();
        let before = st.cell_centre().unwrap();
        let fx = st.shift();
        assert_eq!(fx.len(), 3);
        // Hop to Shift (row 3: offset 1.5/13 of the width),
        // click, hop back to Space's centre.
        match fx[0] {
            Effect::MoveTo(x, _) => {
                assert!((x - 1280.0 * (2.25 / 13.0)).abs() < 0.01, "x={x}")
            }
            _ => panic!("expected a hop"),
        }
        assert_eq!(fx[1], Effect::Click);
        assert_eq!(fx[2], Effect::MoveTo(before.0, before.1));
        assert_eq!(st.cell_label(), Some("Space"));
    }

    #[test]
    fn confirm_on_layer_key_switches_the_model() {
        let mut st = shown_state();
        let t = Instant::now();
        // Walk to NextLayer: Space -> , -> Ctrl -> Compose ->
        // NextLayer.
        for _ in 0..4 {
            st.direction_event(Dir::Left, 1.0, t);
            st.direction_event(Dir::Left, 0.0, t);
        }
        assert_eq!(st.cell_label(), Some("NextLayer"));
        let fx = st.confirm();
        // Confirm re-asserts the cell centre before clicking.
        assert_eq!(fx[0], Effect::MoveTo(1280.0 * (2.0 / 48.0), 703.5));
        assert_eq!(fx[1], Effect::Click);
        assert_eq!(st.layer(), Layer::Special);
        assert!(st.step_active);
        // Menu switches back to letters.
        let fx = st.layer_key();
        assert_eq!(fx[0], Effect::MoveTo(1280.0 * (0.5 / 13.0), 703.5));
        assert_eq!(st.layer(), Layer::Landscape);
    }

    #[test]
    fn confirm_reasserts_the_cell_centre_before_clicking() {
        // Regression (Dec 28, 2026): the first confirm after a
        // show clicked the key the pointer had been resting on
        // before the show (the show-time hop is issued before
        // the InputPlumber profile swap and does not survive
        // that window). Confirm must therefore re-assert the
        // model's cell centre immediately before the click, so
        // RT presses the model's cell whatever the ambient
        // pointer has done.
        let mut st = shown_state();
        let fx = st.confirm();
        assert_eq!(fx.len(), 2);
        // Space centre, the home cell (see
        // home_is_space_and_centre_matches_spec).
        match fx[0] {
            Effect::MoveTo(x, y) => {
                assert!((x - 1280.0 * 6.5 / 12.0).abs() < 0.01, "x={x}");
                assert!((y - 703.5).abs() < 0.01, "y={y}");
            }
            _ => panic!("expected a re-asserting hop, got {:?}", fx[0]),
        }
        assert_eq!(fx[1], Effect::Click);
        // And after stepping, the re-asserted hop is the NEW
        // cell's centre (b: offset 30/52 of the width, row 3).
        let t = Instant::now();
        st.direction_event(Dir::Up, 1.0, t);
        st.direction_event(Dir::Up, 0.0, t);
        assert_eq!(st.cell_label(), Some("b"));
        let fx = st.confirm();
        match fx[0] {
            Effect::MoveTo(x, y) => {
                assert!((x - 1280.0 * (30.0 / 52.0)).abs() < 0.01, "x={x}");
                assert!((y - 670.5).abs() < 0.01, "y={y}");
            }
            _ => panic!("expected a re-asserting hop, got {:?}", fx[0]),
        }
        assert_eq!(fx[1], Effect::Click);
    }

    #[test]
    fn current_hop_tracks_the_model_cell() {
        // The daemon's post-swap repair hop: the model's
        // current cell centre while step mode is engaged,
        // nothing otherwise.
        let mut st = shown_state();
        let hop = st.current_hop();
        assert_eq!(hop.len(), 1);
        match hop[0] {
            Effect::MoveTo(x, y) => {
                assert!((x - 1280.0 * 6.5 / 12.0).abs() < 0.01, "x={x}");
                assert!((y - 703.5).abs() < 0.01, "y={y}");
            }
            _ => panic!("expected a hop, got {:?}", hop[0]),
        }
        let t = Instant::now();
        st.direction_event(Dir::Up, 1.0, t);
        st.direction_event(Dir::Up, 0.0, t);
        let hop = st.current_hop();
        assert_eq!(hop.len(), 1);
        match hop[0] {
            Effect::MoveTo(x, y) => {
                assert!((x - 1280.0 * (30.0 / 52.0)).abs() < 0.01, "x={x}");
                assert!((y - 670.5).abs() < 0.01, "y={y}");
            }
            _ => panic!("expected a hop, got {:?}", hop[0]),
        }
        st.on_hide();
        assert!(st.current_hop().is_empty());
    }

    #[test]
    fn emoji_key_suspends_step_mode() {
        let mut st = shown_state();
        // Drive the model onto the Emoji key in Special row 2:
        // set the state directly (white-box: same module).
        st.layer = Layer::Special;
        st.cell = (1, 3);
        assert_eq!(st.cell_label(), Some("Emoji"));
        st.confirm();
        assert_eq!(st.layer(), Layer::Unmodelled);
        assert!(!st.step_active);
    }

    #[test]
    fn probe_failure_keeps_step_mode_off() {
        let mut st = OskState::new();
        let rect = Rect { x: 0.0, y: 588.0, w: 1280.0, h: 132.0 };
        let fx = st.on_show(Some(rect), false, Some((1280.0, 720.0)));
        assert!(fx.is_empty());
        assert!(!st.step_active);
        assert!(st.shown);
        // No rectangle at all also keeps it off.
        let fx = st.on_show(None, true, None);
        assert!(fx.is_empty());
        assert!(!st.step_active);
    }

    #[test]
    fn x_tap_backspaces_and_shell_hold_does_nothing() {
        let t = Instant::now();
        // Shell mode (never shown): tap = Backspace.
        let mut st = OskState::new();
        st.x_press(t);
        assert_eq!(st.x_release(t + Duration::from_millis(50)),
                   vec![Effect::Key("BackSpace")]);
        // Shell hold: no repeat (tick inert), release silent.
        st.x_press(t);
        assert!(st.tick(t + Duration::from_secs(2)).is_empty());
        assert!(st.x_release(t + Duration::from_secs(2)).is_empty());
        // OSK mode: hold repeats after the delay, release is
        // swallowed, and the OSK stays up.
        let mut st = shown_state();
        st.x_press(t);
        assert!(st.tick(t + Duration::from_millis(399)).is_empty());
        assert_eq!(st.tick(t + REPEAT_DELAY), vec![Effect::Key("BackSpace")]);
        assert_eq!(
            st.tick(t + REPEAT_DELAY + REPEAT_INTERVAL),
            vec![Effect::Key("BackSpace")]
        );
        assert!(st.x_release(t + Duration::from_secs(1)).is_empty());
        assert!(st.shown);
    }

    #[test]
    fn caret_press_and_repeat() {
        let mut st = shown_state();
        let t = Instant::now();
        assert_eq!(st.caret_press(true, t), vec![Effect::Key("Left")]);
        assert!(st.tick(t + Duration::from_millis(399)).is_empty());
        assert_eq!(st.tick(t + REPEAT_DELAY), vec![Effect::Key("Left")]);
        st.caret_release(true);
        assert!(st.tick(t + REPEAT_DELAY * 2).is_empty());
    }

    #[test]
    fn single_shot_actions_fire_once_per_press() {
        // Regression (Dec 28, 2026): RT is an analog trigger and
        // InputPlumber streams value updates while it is held;
        // the dispatch fired confirm on every update, so one
        // hold typed the highlighted key once per event. The
        // shot gate must pass exactly one edge per press.
        let mut st = shown_state();
        // A held trigger's stream: ramp + jitter, all >= 0.5.
        let stream = [0.55, 0.62, 0.71, 0.83, 0.9, 0.97, 1.0, 0.99, 1.0, 0.98];
        let edges: Vec<bool> = stream
            .iter()
            .map(|&v| st.shot_edge(Shot::Confirm, v))
            .collect();
        assert_eq!(edges.iter().filter(|&&e| e).count(), 1);
        assert!(edges[0]);
        // The hysteresis band does not re-arm the gate.
        assert!(!st.shot_edge(Shot::Confirm, 0.4));
        assert!(!st.shot_edge(Shot::Confirm, 1.0));
        // A release re-arms; the next press fires again.
        assert!(!st.shot_edge(Shot::Confirm, 0.0));
        assert!(st.shot_edge(Shot::Confirm, 1.0));
        // Every single-shot action gates independently.
        for shot in [Shot::Shift, Shot::Enter, Shot::Space, Shot::Layer] {
            assert!(st.shot_edge(shot, 1.0), "{shot:?} first press");
            assert!(!st.shot_edge(shot, 1.0), "{shot:?} held");
            assert!(!st.shot_edge(shot, 0.0), "{shot:?} release");
            assert!(st.shot_edge(shot, 1.0), "{shot:?} second press");
        }
    }

    #[test]
    fn confirm_through_the_gate_clicks_once_per_hold() {
        // The dispatch shape main.rs uses (gate, then act): a
        // simulated 20-event hold stream produces exactly one
        // click; a second press after release produces one more.
        let mut st = shown_state();
        let mut clicks = 0;
        for i in 0..20 {
            let v = (0.6 + i as f64 * 0.02).min(1.0);
            if st.shot_edge(Shot::Confirm, v) {
                let fx = st.confirm();
                clicks += fx.iter().filter(|e| matches!(e, Effect::Click)).count();
            }
        }
        assert_eq!(clicks, 1);
        assert!(!st.shot_edge(Shot::Confirm, 0.0));
        if st.shot_edge(Shot::Confirm, 1.0) {
            let fx = st.confirm();
            clicks += fx.iter().filter(|e| matches!(e, Effect::Click)).count();
        }
        assert_eq!(clicks, 2);
        // Enter and Space through the gate likewise: one effect
        // per press, however long the stream runs.
        for (shot, want) in [(Shot::Enter, "Return"), (Shot::Space, "space")] {
            let mut fx_all = Vec::new();
            for _ in 0..10 {
                if st.shot_edge(shot, 1.0) {
                    fx_all.extend(if shot == Shot::Enter {
                        st.enter()
                    } else {
                        st.space()
                    });
                }
            }
            assert_eq!(fx_all, vec![Effect::Key(want)], "{shot:?}");
            assert!(!st.shot_edge(shot, 0.0));
        }
    }

    #[test]
    fn hide_rearms_the_shot_gates() {
        // A latch stuck down across a hide must not eat the
        // first press of the next show.
        let mut st = shown_state();
        assert!(st.shot_edge(Shot::Confirm, 1.0));
        st.on_hide();
        let rect = Rect { x: 0.0, y: 588.0, w: 1280.0, h: 132.0 };
        st.on_show(Some(rect), true, Some((1280.0, 720.0)));
        assert!(st.shot_edge(Shot::Confirm, 1.0));
    }

    #[test]
    fn focus_starts_at_keyboard_on_show() {
        let st = shown_state();
        assert_eq!(st.focus(), OskFocus::Keyboard);
        // The tracked pointer starts on the home cell (Space).
        let (x, y) = st.pointer_pos().unwrap();
        assert!((x - 1280.0 * 6.5 / 12.0).abs() < 0.01, "x={x}");
        assert!((y - 703.5).abs() < 0.01, "y={y}");
    }

    #[test]
    fn free_pointer_moves_and_clamps_to_the_output() {
        let mut st = shown_state();
        let t = Instant::now();
        // 800 px/s for 200 ms of ticks: 160 px right.
        drive_pointer(&mut st, Dir::Right, t, 200);
        let (x, y) = st.pointer_pos().unwrap();
        assert!((x - (1280.0 * 6.5 / 12.0 + 160.0)).abs() < 1.0, "x={x}");
        assert!((y - 703.5).abs() < 0.01, "y={y}");
        // Held long enough, the pointer clamps at the edges:
        // right edge of the output, then the top edge (y = 0).
        drive_pointer(&mut st, Dir::Right, t, 2000);
        let (x, _) = st.pointer_pos().unwrap();
        assert_eq!(x, 1280.0);
        drive_pointer(&mut st, Dir::Up, t, 2000);
        let (_, y) = st.pointer_pos().unwrap();
        assert_eq!(y, 0.0);
        // Motion alone never flips focus.
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn click_outside_the_rect_flips_to_app_with_a_plain_click() {
        let mut st = shown_state();
        let t = Instant::now();
        // Aim the free pointer above the OSK (Space centre is
        // y=703.5; the rect starts at y=588; 300 ms at 800
        // px/s travels 240 px, to y=463.5).
        drive_pointer(&mut st, Dir::Up, t, 300);
        let (_, y) = st.pointer_pos().unwrap();
        assert!(y < 588.0, "pointer should be in the app area, y={y}");
        // RT there is a plain click at the actual position:
        // exactly one Click, no re-asserting hop, and logical
        // focus flips to App.
        let fx = st.confirm_press();
        assert_eq!(fx, vec![Effect::Click]);
        assert_eq!(st.focus(), OskFocus::App);
        // Repeated RT clicks in the app keep clicking there;
        // nothing flips back on its own.
        let fx = st.confirm_press();
        assert_eq!(fx, vec![Effect::Click]);
        assert_eq!(st.focus(), OskFocus::App);
    }

    #[test]
    fn step_from_app_flips_to_keyboard_and_hops_to_the_grid() {
        let mut st = shown_state();
        let t = Instant::now();
        drive_pointer(&mut st, Dir::Up, t, 300);
        st.confirm_press();
        assert_eq!(st.focus(), OskFocus::App);
        // One D-pad step: focus flips back and the pointer
        // snaps onto the grid (the step's hop), landing on the
        // new cell (, — left of Space's row position is the
        // cell the step rule picks; assert it is A cell inside
        // the OSK rows, not the app-area position).
        let fx = st.direction_event(Dir::Right, 1.0, t);
        assert_eq!(st.focus(), OskFocus::Keyboard);
        assert_eq!(fx.len(), 1);
        match fx[0] {
            Effect::MoveTo(x, y) => {
                assert!(y >= 588.0, "hop must land on the OSK, y={y}");
                assert_eq!(Some((x, y)), st.pointer_pos());
            }
            _ => panic!("expected the step hop, got {:?}", fx[0]),
        }
        st.direction_event(Dir::Right, 0.0, t);
        // And RT types again: the keyboard confirm path
        // (re-assert + click).
        let fx = st.confirm_press();
        assert_eq!(fx.len(), 2);
        assert_eq!(fx[1], Effect::Click);
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn click_inside_the_rect_from_app_confirms_the_key() {
        let mut st = shown_state();
        let t = Instant::now();
        drive_pointer(&mut st, Dir::Up, t, 300);
        st.confirm_press();
        assert_eq!(st.focus(), OskFocus::App);
        // Aim back down into the keyboard and press RT: the
        // highlighted key is confirmed (hop + click), focus
        // returns to Keyboard.
        drive_pointer(&mut st, Dir::Down, t, 300);
        let (_, y) = st.pointer_pos().unwrap();
        assert!(y >= 588.0, "pointer should be back on the OSK, y={y}");
        let fx = st.confirm_press();
        assert_eq!(fx.len(), 2);
        match fx[0] {
            Effect::MoveTo(x, y) => {
                // The model's cell is still Space (no step
                // happened): its centre.
                assert!((x - 1280.0 * 6.5 / 12.0).abs() < 0.01, "x={x}");
                assert!((y - 703.5).abs() < 0.01, "y={y}");
            }
            _ => panic!("expected the re-asserting hop, got {:?}", fx[0]),
        }
        assert_eq!(fx[1], Effect::Click);
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn the_boundary_row_belongs_to_the_keyboard() {
        let mut st = shown_state();
        // Exactly on the rectangle's top edge (y = 588): the
        // OSK surface owns that row, so RT confirms the key.
        st.pointer = Some((640.0, 588.0));
        let fx = st.confirm_press();
        assert_eq!(fx.len(), 2);
        assert_eq!(st.focus(), OskFocus::Keyboard);
        // A hair above it is the app's: plain click, App.
        st.pointer = Some((640.0, 587.9));
        let fx = st.confirm_press();
        assert_eq!(fx, vec![Effect::Click]);
        assert_eq!(st.focus(), OskFocus::App);
    }

    #[test]
    fn single_shot_gate_holds_across_flips() {
        // The daemon's dispatch shape (gate, then act) driven
        // across a flip: a held RT stream outside the rect
        // produces exactly one app click; after release, a
        // press inside the rect produces exactly one key
        // confirm. The gate is not reset by the flip.
        let mut st = shown_state();
        let t = Instant::now();
        drive_pointer(&mut st, Dir::Up, t, 300);
        let mut clicks = 0;
        for i in 0..20 {
            let v = (0.6 + i as f64 * 0.02).min(1.0);
            if st.shot_edge(Shot::Confirm, v) {
                clicks += st
                    .confirm_press()
                    .iter()
                    .filter(|e| matches!(e, Effect::Click))
                    .count();
            }
        }
        assert_eq!(clicks, 1);
        assert_eq!(st.focus(), OskFocus::App);
        assert!(!st.shot_edge(Shot::Confirm, 0.0));
        st.pointer = Some((640.0, 700.0));
        let mut confirms = 0;
        for _ in 0..10 {
            if st.shot_edge(Shot::Confirm, 1.0) {
                let fx = st.confirm_press();
                confirms += fx.iter().filter(|e| matches!(e, Effect::Click)).count();
                assert_eq!(fx.len(), 2, "keyboard confirm re-asserts + clicks");
            }
        }
        assert_eq!(confirms, 1);
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn hide_resets_focus_and_pointer() {
        let mut st = shown_state();
        let t = Instant::now();
        drive_pointer(&mut st, Dir::Up, t, 300);
        st.confirm_press();
        assert_eq!(st.focus(), OskFocus::App);
        st.on_hide();
        assert_eq!(st.focus(), OskFocus::Keyboard);
        assert_eq!(st.pointer_pos(), None);
        // A fresh show starts at Keyboard on the home cell.
        let rect = Rect { x: 0.0, y: 588.0, w: 1280.0, h: 132.0 };
        st.on_show(Some(rect), true, Some((1280.0, 720.0)));
        assert_eq!(st.focus(), OskFocus::Keyboard);
        assert_eq!(st.cell_label(), Some("Space"));
    }

    #[test]
    fn rect_from_outputs_reply() {
        let outputs = serde_json::json!({
            "eDP-1": {
                "logical": {"x": 0, "y": 0, "width": 1280, "height": 720}
            }
        });
        let (rect, size) = osk_rect(&outputs, 132).unwrap();
        assert_eq!(size, (1280, 720));
        assert_eq!(rect.y, 588.0);
        assert_eq!(rect.h, 132.0);
        assert!(osk_rect(&serde_json::json!({}), 132).is_none());
    }
}
