//! OSK step mode (spec 6.7 amendment, Dec 24, 2026; built
//! Dec 28, 2026): Steam-style letter navigation for wvkbd.
//!
//! While the OSK is up, the left stick steps a highlight one
//! key at a time across wvkbd's grid, at a rate proportional
//! to how hard the stick is pushed (Dec 29, 2026: Gabriel
//! made the stick the only navigator — the D-pad sends plain
//! arrow keys to the focused app from the niello-osk profile
//! and never reaches this model). The highlight is the
//! pointer, resting on the current key, and RT clicks it.
//! This module is the pure model: the two landscape grids
//! (6.7.2), stepping (6.7.5), the layer model, and the repeat
//! timers (X hold-to-repeat Backspace, caret repeats, the
//! stick's proportional repeater). It returns Effects as
//! data; the daemon executes them (pointer hops/clicks
//! through the virtual-pointer actuator, key synthesis
//! through wtype). All IO lives in main.rs and vpointer.rs,
//! so the model is unit-testable without a session.
//!
//! Widths are stored in quarter units (1.0 = 4) so the 0.5 /
//! 0.75 / 1.5 widths in the real layouts stay exact integers.

use std::time::{Duration, Instant};

/// Pinned OSK height in layer-surface (logical) pixels.
/// Originally 132 (110 percent of wvkbd's upstream landscape
/// default of 120; Gabriel, Dec 24, 2026; spec 6.7.3). Raised
/// to 216 (~30 percent of the 720-tall panel) by decision D3
/// of the Steam-OSK replication spec (Dec 31, 2026): rows
/// grow from 33 to 54 logical px, which hover-follow and
/// touch both need, while 70 percent of the app stays
/// visible. The same value is passed to wvkbd as `-L 216`;
/// a user may override it with `[osk] height` in tongs.toml.
pub const DEFAULT_OSK_HEIGHT: u32 = 216;

/// Hold-to-repeat cadence (spec 6.7.5): a held X (or a caret
/// bumper) first repeats after 400 ms, then every 150 ms
/// until released. (Direction stepping used this cadence too
/// until Dec 29, 2026; the stick's proportional repeater
/// below replaced it.)
pub const REPEAT_DELAY: Duration = Duration::from_millis(400);
pub const REPEAT_INTERVAL: Duration = Duration::from_millis(150);

/// LT double-tap window for the Caps latch (replication spec
/// 3.7): a second LT press within this window of the first
/// latches Caps instead of re-arming one-shot Shift. Widened
/// 350 -> 600 ms (Jan 2, 2027): the 350 ms window was tuned to
/// scripted hook proofs; a human double-pull on the analog
/// trigger lands ~400-600 ms press-to-press and missed it
/// every time, so physical LT could only ever re-arm Shift
/// (silently — the own surface gives the arm no effect, no
/// journal line, no visual state). Two deliberate one-shot
/// shifts inside 600 ms now latch Caps instead; the OSD
/// announces the latch, so the trade is visible.
pub const CAPS_DOUBLE_TAP: Duration = Duration::from_millis(600);

/// Left-stick stepping (Gabriel, Dec 29, 2026): the stick is
/// the OSK's only navigator. A direction engages at
/// STICK_ENGAGE deflection and releases below STICK_RELEASE;
/// the band between them is hysteresis, so a stick hovering
/// at the boundary keeps stepping at the slowest rate rather
/// than stuttering on and off. The engaging push steps
/// immediately; while held, tick repeats at an interval that
/// scales with deflection — STICK_INTERVAL_SLOW at the engage
/// threshold (a gentle push steps deliberately) down to
/// STICK_INTERVAL_FAST at full deflection. The niello-osk
/// profile's stick deadzone matches STICK_ENGAGE, so events
/// stream from the moment stepping should start.
pub const STICK_ENGAGE: f64 = 0.35;
pub const STICK_RELEASE: f64 = 0.30;
pub const STICK_INTERVAL_SLOW: Duration = Duration::from_millis(380);
pub const STICK_INTERVAL_FAST: Duration = Duration::from_millis(70);

/// Repeat interval for a held stick direction at
/// `deflection`: linear from STICK_INTERVAL_SLOW at
/// STICK_ENGAGE to STICK_INTERVAL_FAST at 1.0. Deflections
/// outside that range clamp to the ends (a direction in the
/// release hysteresis band repeats at the slowest rate).
pub fn stick_interval(deflection: f64) -> Duration {
    let frac =
        ((deflection - STICK_ENGAGE) / (1.0 - STICK_ENGAGE)).clamp(0.0, 1.0);
    let slow = STICK_INTERVAL_SLOW.as_secs_f64();
    let fast = STICK_INTERVAL_FAST.as_secs_f64();
    Duration::from_secs_f64(slow + (fast - slow) * frac)
}

/// Logical focus while the OSK is up (spec 3.4 of the
/// Steam-OSK replication spec, Dec 31, 2026): Keyboard (RT
/// presses the highlighted key) and Window (RT is a plain
/// click at the pointer's actual position in the app), flipped
/// by commit-class events only — an RT press, a stick step, a
/// witness-observed click in the app region. Motion never
/// flips it.
///
/// History: this began (Dec 29, 2026) as exactly this design,
/// and the Window half was WITHDRAWN the same day when the
/// physical pad path was finally traced end to end:
/// InputPlumber 0.86.1 cannot deliver axis values to a daemon
/// under custom event names (see stick_event's note), so the
/// right stick's deflections never reached the model, the
/// model could not know where the pointer was, and position-
/// based RT routing was unfounded on real hardware. It returns
/// now because a position source that physically exists was
/// proven on the Ally (Phase 0 spike, Dec 31, 2026): the
/// pointer-witness layer surface (witness.rs) reports the
/// compositor's own pointer position over the app region and
/// capture-replays clicks through it, and dead reckoning
/// (pointerdr.rs) covers the witness-blind OSK rectangle.
/// Where no routing-grade position exists for a press, the
/// model degrades to the cell (see confirm_press), never to a
/// stale position. The profile precedence (capture > osk >
/// keys layer > mode) is untouched either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OskFocus {
    #[default]
    Keyboard,
    Window,
}

/// How the model knows where the pointer is. Routing-grade
/// sources (Witness, Hop, Drift, Surface) may decide an RT
/// press by position; a boundary Crossing alone may not —
/// inside the OSK rectangle it is only the point where the
/// pointer entered, and the key under the real pointer can be
/// any key past it (spec 3.12's degraded intermediate: with no
/// live in-rect source, in-rect commits press the cell).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerSource {
    #[default]
    Unknown,
    /// A hop the model itself issued (show, step, side trip):
    /// the pointer rests exactly on the cell.
    Hop,
    /// The witness surface's compositor-reported position over
    /// the app region: exact, but blind inside the OSK rect.
    Witness,
    /// The witness's last position as the pointer crossed out
    /// of the app region into the OSK rectangle: exact at the
    /// boundary, stale beyond it.
    Crossing,
    /// Dead reckoning inside the OSK rectangle (pointerdr.rs),
    /// re-synced at every witness crossing and model hop.
    Drift,
    /// The Phase 3 keyboard surface's own hover report: exact
    /// inside the rectangle (retires Drift when it lands).
    Surface,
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
    /// A layout key (Emoji): leaves the modelled layers on
    /// wvkbd; on the own surface it opens the modelled Emoji
    /// layer (see OskState.own_surface).
    Layout,
    /// A text-commit key (an emoji cell): pressing it types
    /// its label as text. Own surface only.
    Text,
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

/// Layer 3, the modelled emoji layer (replication spec 3.9).
/// Only the Phase 3 own surface renders it; on wvkbd the
/// Emoji key still leaves the modelled set. Emoji cells are
/// KeyKind::Text: pressing one types the label as text.
pub const EMOJI: &[&[KeyDef]] = &[
    &[
        k("😀", 4, KeyKind::Text), k("😂", 4, KeyKind::Text),
        k("🙂", 4, KeyKind::Text), k("😉", 4, KeyKind::Text),
        k("😍", 4, KeyKind::Text), k("🤔", 4, KeyKind::Text),
        k("😴", 4, KeyKind::Text), k("😎", 4, KeyKind::Text),
        k("🥳", 4, KeyKind::Text), k("😢", 4, KeyKind::Text),
        k("😡", 4, KeyKind::Text), k("🤯", 4, KeyKind::Text),
    ],
    &[
        k("👍", 4, KeyKind::Text), k("👎", 4, KeyKind::Text),
        k("👏", 4, KeyKind::Text), k("🙏", 4, KeyKind::Text),
        k("🔥", 4, KeyKind::Text), k("❤️", 4, KeyKind::Text),
        k("🎉", 4, KeyKind::Text), k("🚀", 4, KeyKind::Text),
        k("⭐", 4, KeyKind::Text), k("✅", 4, KeyKind::Text),
        k("❌", 4, KeyKind::Text), k("⚠️", 4, KeyKind::Text),
    ],
    &[
        k("Abc", 6, KeyKind::BackLayer),
        code("Space", 24),
        code("Backspace", 6),
        code("Enter", 6),
    ],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layer {
    #[default]
    Landscape,
    Special,
    /// The modelled emoji layer (own surface only).
    Emoji,
    /// A wvkbd layer the model does not know (emoji, compose):
    /// step mode suspends until the next show (spec 6.7.7).
    Unmodelled,
}

impl Layer {
    pub fn grid(&self) -> Option<&'static [&'static [KeyDef]]> {
        match self {
            Layer::Landscape => Some(LANDSCAPE),
            Layer::Special => Some(SPECIAL),
            Layer::Emoji => Some(EMOJI),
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

/// An open long-press alternates popup: the option labels
/// (the base character first) and the selected index.
#[derive(Debug, Clone, PartialEq)]
pub struct AltPopup {
    pub options: Vec<&'static str>,
    pub index: usize,
}

/// Long-press delay before the alternates popup opens.
pub const ALT_POPUP_DELAY: Duration = Duration::from_millis(400);

/// Long-press alternates for a key label (replication spec
/// 3.9): accented forms for the vowels and common letter
/// variants, in popup order after the base character.
pub fn alternates_for(label: &str) -> Option<&'static [&'static str]> {
    Some(match label {
        "a" => &["à", "á", "â", "ä", "ã", "å", "æ"],
        "e" => &["è", "é", "ê", "ë"],
        "i" => &["ì", "í", "î", "ï"],
        "o" => &["ò", "ó", "ô", "ö", "õ", "ø", "œ"],
        "u" => &["ù", "ú", "û", "ü"],
        "y" => &["ý", "ÿ"],
        "n" => &["ñ"],
        "c" => &["ç"],
        "s" => &["ß", "ś"],
        "z" => &["ź", "ż"],
        "l" => &["ł"],
        "-" => &["–", "—", "•"],
        "." => &["…"],
        "?" => &["¿"],
        "!" => &["¡"],
        _ => return None,
    })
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
    /// A click owed to the window at an absolute position:
    /// the witness surface covers that region, so the daemon
    /// routes this through the witness's punch-and-replay
    /// (witness.rs) rather than clicking the resting pointer.
    WindowClick(f64, f64),
    /// Synthesize a key (wtype keysym name).
    Key(&'static str),
    /// Show a short OSD toast (the daemon routes it to
    /// Noctalia's osd-show, the focus-flip path).
    Osd(&'static str),
    /// Type a string of text (the daemon routes it to
    /// `ydotool type`): emoji and other commits the keysym
    /// path cannot express. Own-surface mode only.
    CommitText(String),
    /// A word the user just completed (space/enter) or picked
    /// from the candidate bar: the daemon may learn it into
    /// the local prediction history. The daemon MUST drop
    /// this in password-purpose fields (spec 3.8).
    LearnWord(String),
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

/// Start and end of key `idx`'s span within its row, as
/// fractions of the row's total width.
fn key_span(row: &[KeyDef], idx: usize) -> (f64, f64) {
    let total = row_total(row) as f64;
    let start = key_offset(row, idx) as f64 / total;
    let end = (key_offset(row, idx) + row[idx].width) as f64 / total;
    (start, end)
}

/// Dwell required before a pointer-follow candidate sitting
/// within the hysteresis margin of a key border becomes the
/// cell (spec 3.4: the cell changes when the position crosses
/// into a new key by >= 3 logical px, or dwells 40 ms).
pub const FOLLOW_DWELL: Duration = Duration::from_millis(40);
/// Hysteresis margin, in logical pixels, for pointer follow.
pub const FOLLOW_INSET: f64 = 3.0;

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
/// 6.7.3), or to the top when `top` is set (the Move dock,
/// replication spec 3.7). Also returns the output's logical
/// size, which the pointer actuator needs as its motion extent.
pub fn osk_rect(
    outputs: &serde_json::Value,
    height: u32,
    top: bool,
) -> Option<(Rect, (u32, u32))> {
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
            y: if top { y } else { y + h as f64 - height as f64 },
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
    /// every show; flips per the spec 3.4 state machine.
    focus: OskFocus,
    /// The pointer's position as the model knows it, and how
    /// it knows (pointer_source): a model hop leaves it on the
    /// current cell's centre; the witness reports it exactly
    /// over the app region; dead reckoning integrates it
    /// inside the OSK rectangle between witness crossings.
    /// confirm_press routes on it only when the source is
    /// routing-grade for the region the pointer is in.
    pointer: Option<(f64, f64)>,
    pointer_source: PointerSource,
    /// Pointer-follow hysteresis: a candidate cell the pointer
    /// is hovering near a border of, and since when. Promoted
    /// to the cell after FOLLOW_DWELL (see follow()).
    follow_candidate: Option<((usize, usize), Instant)>,
    /// Move dock (replication spec 3.7): true when the OSK
    /// docks to the top of the output instead of the bottom.
    /// A session preference — it survives hides (on_hide does
    /// not reset it) and the next show's rectangle is computed
    /// from it. The pinned wvkbd cannot re-anchor (its build
    /// has no anchor option), so on wvkbd this is model state
    /// only; the Phase 3 surface honours it.
    dock_top: bool,
    /// Caps latch (replication spec 3.7): true while Caps is
    /// latched by an LT double-tap. Mirrors the seat state the
    /// Caps_Lock keysym toggles; reset only by another
    /// double-tap.
    caps_latched: bool,
    /// When LT last fired a one-shot Shift, for the Caps
    /// double-tap window.
    last_shift_press: Option<Instant>,
    /// True while the Phase 3 own surface is the live
    /// keyboard (set by the daemon at show time from the
    /// [osk] own_surface setting). Changes what a press
    /// emits: keys and text directly instead of a click into
    /// wvkbd, and the Emoji key opens the modelled Emoji
    /// layer instead of suspending step mode.
    own_surface: bool,
    /// One-shot Shift armed on the own surface (the Shift
    /// cell or LT): the next letter key commits uppercase
    /// and disarms. wvkbd mode uses wvkbd's native latch and
    /// never reads this.
    shift_armed: bool,
    /// The word currently being typed through the OSK
    /// (Phase 4 prediction): accumulated from the model's
    /// own committed keys, cleared at word boundaries. The
    /// daemon reads it to compute candidates and MUST NOT
    /// learn from it in password-purpose fields.
    current_word: String,
    /// Long-press alternates popup (own surface): the open
    /// popup's options (base character first) and selection.
    alt_popup: Option<AltPopup>,
    /// When RT last pressed a cell that has alternates, and
    /// which cell — tick() opens the popup at ALT_POPUP_DELAY.
    rt_held: Option<(Instant, (usize, usize))>,
    /// Logical size of the output the OSK sits on, captured at
    /// show time. (It bounded the model's free-pointer
    /// integration until that was withdrawn; retained as
    /// show-time state.)
    #[allow(dead_code)]
    output: Option<(f64, f64)>,
    /// Left-stick deflection per direction (0.0..=1.0),
    /// indexed by dir_idx: the latest value each ui_*
    /// direction event carried. The stick is the only step
    /// source (Gabriel, Dec 29, 2026: the D-pad sends plain
    /// arrow keys to the app from the profile and never
    /// reaches the model, so there is no D-pad step path).
    stick_axis: [f64; 4],
    /// The stick direction currently being stepped, and when
    /// its last step fired: engaged by stick_event (which
    /// steps immediately), repeated by tick at the
    /// deflection-proportional interval (stick_interval),
    /// released when every direction falls out of the
    /// hysteresis band.
    stick_held: Option<(Dir, Instant)>,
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
                self.pointer_source = PointerSource::Hop;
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

    /// How the model knows the pointer position (see
    /// PointerSource). The daemon journals the degraded case
    /// at show time from this.
    pub fn pointer_source(&self) -> PointerSource {
        self.pointer_source
    }

    /// Set by the daemon at show time: the Phase 3 own
    /// surface is the live keyboard (see the field).
    pub fn set_own_surface(&mut self, own: bool) {
        self.own_surface = own;
    }

    /// The current OSK rectangle, if shown (daemon surface
    /// sync and coordinate conversion).
    pub fn rect(&self) -> Option<Rect> {
        self.rect
    }

    /// Replace the OSK rectangle mid-show (the Move dock
    /// toggle): the tracked pointer keeps its position and
    /// the highlight is re-derived in the new rectangle.
    pub fn update_rect(&mut self, rect: Rect) {
        self.rect = Some(rect);
        if let Some(p) = self.pointer {
            if let Some(c) = self.key_at(p) {
                self.cell = c;
            }
        }
    }

    pub fn own_surface(&self) -> bool {
        self.own_surface
    }

    /// Whether the model's one-shot shift is armed (own
    /// surface rendering).
    pub fn shift_armed(&self) -> bool {
        self.shift_armed
    }

    /// The word being typed (prediction; see the field).
    pub fn current_word(&self) -> &str {
        &self.current_word
    }

    /// The open alternates popup, if any (surface rendering
    /// and daemon sync).
    pub fn alt_popup(&self) -> Option<&AltPopup> {
        self.alt_popup.as_ref()
    }

    /// The own surface reports the pointer over a key
    /// (Phase 3): exact inside the rectangle, so the
    /// highlight follows immediately — no dwell, no drift
    /// (this is the source that retires dead reckoning).
    pub fn pointer_surface(&mut self, pos: (f64, f64), now: Instant) {
        self.set_pointer(pos, PointerSource::Surface, now);
        if self.step_active && self.focus == OskFocus::Keyboard {
            if let Some(c) = self.key_at(pos) {
                self.cell = c;
                self.follow_candidate = None;
            }
        }
    }

    /// A tap on the own surface (touch or its pointer
    /// button): the tap IS a key press at that position.
    pub fn surface_tap(&mut self, pos: (f64, f64), now: Instant) -> Vec<Effect> {
        if !self.shown {
            return Vec::new();
        }
        self.pointer_surface(pos, now);
        if !self.step_active || self.layer.grid().is_none() {
            return Vec::new();
        }
        self.focus = OskFocus::Keyboard;
        self.press_cell(false)
    }

    /// RT pressed (daemon edge): if the highlighted cell has
    /// long-press alternates, start the popup timer. The
    /// press itself already committed via confirm_press —
    /// Steam types the base character immediately and the
    /// popup only upgrades it.
    pub fn rt_pressed(&mut self, now: Instant) {
        if !self.own_surface || !self.step_active {
            return;
        }
        if let Some(grid) = self.layer.grid() {
            let kd = grid[self.cell.0][self.cell.1];
            if kd.kind == KeyKind::Code && alternates_for(kd.label).is_some() {
                self.rt_held = Some((now, self.cell));
            }
        }
    }

    /// RT released: with the alternates popup open, commit
    /// the selection (an alternate replaces the base
    /// character typed at press: one Backspace, then the
    /// text). Without a popup, just disarm the timer.
    pub fn rt_released(&mut self, _now: Instant) -> Vec<Effect> {
        self.rt_held = None;
        let Some(popup) = self.alt_popup.take() else {
            return Vec::new();
        };
        if popup.index == 0 {
            return Vec::new();
        }
        vec![
            Effect::Key("Backspace"),
            Effect::CommitText(popup.options[popup.index].to_string()),
        ]
    }

    /// Close the alternates popup without committing.
    /// Returns true when a popup was open (the daemon's
    /// B-dismiss consumes the press for this first).
    pub fn close_popup(&mut self) -> bool {
        self.rt_held = None;
        self.alt_popup.take().is_some()
    }

    /// Pick an alternates-popup option by index (a touch
    /// tap on the popup strip): commits exactly like an RT
    /// release on that selection.
    pub fn popup_pick(&mut self, index: usize) -> Vec<Effect> {
        if let Some(popup) = &mut self.alt_popup {
            if index < popup.options.len() {
                popup.index = index;
            }
        }
        self.rt_released(Instant::now())
    }

    /// Accept a prediction candidate (Phase 4): erase the
    /// current word, type the candidate plus a space, and
    /// offer the candidate to the learner. The daemon MUST
    /// NOT call this in password-purpose fields.
    pub fn accept_candidate(&mut self, cand: &str) -> Vec<Effect> {
        let mut out: Vec<Effect> = Vec::new();
        for _ in 0..self.current_word.chars().count() {
            out.push(Effect::Key("Backspace"));
        }
        self.current_word.clear();
        out.push(Effect::CommitText(format!("{cand} ")));
        out.push(Effect::LearnWord(cand.to_string()));
        out
    }

    /// Is `pos` over the OSK rectangle? (The boundary belongs
    /// to the keyboard; see Rect::contains.)
    fn in_rect(&self, pos: (f64, f64)) -> bool {
        self.rect.map(|r| r.contains(pos)).unwrap_or(false)
    }

    /// The pressable key at an output position, if the position
    /// is over the OSK and the layer is modelled. A position
    /// over a Pad resolves to the row's nearest pressable key
    /// (Pads sit at row edges; the pointer resting there is
    /// aiming at the adjacent key).
    pub fn key_at(&self, pos: (f64, f64)) -> Option<(usize, usize)> {
        let rect = self.rect?;
        if !rect.contains(pos) {
            return None;
        }
        let grid = self.layer.grid()?;
        let row_h = rect.h / grid.len() as f64;
        let row_i = (((pos.1 - rect.y) / row_h) as usize).min(grid.len() - 1);
        let row = grid[row_i];
        let frac = (pos.0 - rect.x) / rect.w;
        let mut idx = None;
        for (i, _) in row.iter().enumerate() {
            let (s, e) = key_span(row, i);
            if frac >= s && frac <= e {
                idx = Some(i);
                break;
            }
        }
        let idx = idx?;
        if row[idx].kind != KeyKind::Pad {
            return Some((row_i, idx));
        }
        let nearest = nearest_in_row(row, frac);
        Some((row_i, nearest))
    }

    /// Is `pos` at least `inset` px inside key `cell`'s
    /// rectangle on both axes? The follow rule's fast path:
    /// deep inside a key, the cell follows at once; near a
    /// border, it dwells first (spec 3.4).
    fn key_inset_contains(&self, cell: (usize, usize), pos: (f64, f64), inset: f64) -> bool {
        let (Some(rect), Some(grid)) = (self.rect, self.layer.grid()) else {
            return false;
        };
        let row = grid[cell.0];
        let (s, e) = key_span(row, cell.1);
        let row_h = rect.h / grid.len() as f64;
        let x0 = rect.x + s * rect.w;
        let x1 = rect.x + e * rect.w;
        let y0 = rect.y + cell.0 as f64 * row_h;
        let y1 = y0 + row_h;
        pos.0 >= x0 + inset && pos.0 <= x1 - inset && pos.1 >= y0 + inset && pos.1 <= y1 - inset
    }

    /// Record a pointer position from `source` and run the
    /// follow rule. Follow applies only in Keyboard focus with
    /// step mode engaged: the cell becomes the key under the
    /// pointer, with border hysteresis. No effects ever — the
    /// pointer is already where it is; the highlight simply
    /// lights where it rests (Steam's hover invariant).
    fn set_pointer(&mut self, pos: (f64, f64), source: PointerSource, now: Instant) {
        self.pointer = Some(pos);
        self.pointer_source = source;
        // A Crossing does not follow: it is the boundary
        // point where the pointer entered the rectangle, not
        // a hover report, and letting it move the cell would
        // fight the stepper for the whole in-rect excursion
        // whenever dead reckoning is unavailable. Live in-rect
        // sources (Drift, and the Phase 3 surface) follow.
        if self.focus == OskFocus::Keyboard
            && self.step_active
            && source != PointerSource::Crossing
        {
            self.follow(pos, now);
        } else {
            self.follow_candidate = None;
        }
    }

    fn follow(&mut self, pos: (f64, f64), now: Instant) {
        let Some(cand) = self.key_at(pos) else {
            self.follow_candidate = None;
            return;
        };
        if cand == self.cell {
            self.follow_candidate = None;
            return;
        }
        if self.key_inset_contains(cand, pos, FOLLOW_INSET) {
            self.cell = cand;
            self.follow_candidate = None;
            return;
        }
        match self.follow_candidate {
            Some((c, since)) if c == cand => {
                if now.duration_since(since) >= FOLLOW_DWELL {
                    self.cell = cand;
                    self.follow_candidate = None;
                }
            }
            _ => self.follow_candidate = Some((cand, now)),
        }
    }

    /// The witness reports the pointer over the app region
    /// (enter/motion): exact position, Window zone. Motion
    /// never flips focus (spec 3.4 T13/T14); it only updates
    /// the tracked position (and, in Keyboard focus, cannot be
    /// inside the rect — the witness is blind there).
    pub fn pointer_moved(&mut self, pos: (f64, f64), now: Instant) {
        self.set_pointer(pos, PointerSource::Witness, now);
    }

    /// The witness lost the pointer at `pos`: it crossed into
    /// the OSK rectangle (or off the output). Inside the rect
    /// this is a Crossing — exact at the boundary, not a
    /// routing-grade in-rect position. Outside the rect (an
    /// output edge) it is simply the last app-region position.
    pub fn pointer_crossed(&mut self, pos: (f64, f64), now: Instant) {
        // The witness's Leave reports its LAST app-region
        // position, which sits a hair OUTSIDE the rectangle
        // (the region is the rect's complement). Leaving the
        // region with the OSK shown means entering the rect,
        // so clamp the point onto the rect's edge and grade
        // it Crossing: exact at the boundary, stale beyond
        // it. Without the clamp, an RT pressed with the
        // pointer visibly on the keyboard would route as a
        // window click one pixel above it (rig-caught
        // Dec 31, 2026).
        if let Some(r) = self.rect {
            if self.shown {
                let clamped = (
                    pos.0.clamp(r.x, r.x + r.w),
                    pos.1.clamp(r.y, r.y + r.h),
                );
                self.set_pointer(clamped, PointerSource::Crossing, now);
                return;
            }
        }
        if self.in_rect(pos) {
            self.set_pointer(pos, PointerSource::Crossing, now);
        } else {
            self.set_pointer(pos, PointerSource::Witness, now);
        }
    }

    /// Dead reckoning (pointerdr.rs): relative deltas while
    /// the pointer is inside the OSK rectangle, integrated
    /// from the last sync point and clamped to the rectangle.
    /// Ignored outside the rect — the witness owns that region
    /// with exact positions and its next report re-syncs.
    pub fn pointer_drift(&mut self, dx: f64, dy: f64, now: Instant) {
        let (Some(p), Some(rect)) = (self.pointer, self.rect) else {
            return;
        };
        if !rect.contains(p) {
            return;
        }
        let np = (
            (p.0 + dx).clamp(rect.x, rect.x + rect.w),
            (p.1 + dy).clamp(rect.y, rect.y + rect.h),
        );
        self.set_pointer(np, PointerSource::Drift, now);
    }

    /// A click the witness observed in the app region and has
    /// already capture-replayed into the window (or a touch
    /// tap there, replayed the same way): logical focus flips
    /// to Window (spec 3.4 T3/T8). The daemon compares focus
    /// across the call to fire the flip toast.
    pub fn witness_pressed(&mut self, pos: (f64, f64)) {
        self.pointer = Some(pos);
        self.pointer_source = PointerSource::Witness;
        self.follow_candidate = None;
        if self.shown {
            self.focus = OskFocus::Window;
        }
    }

    /// The OSK was shown. `rect` is the computed OSK rectangle
    /// and `probe_ok` the pointer-actuator probe result; step
    /// mode engages only when both are good (spec 6.7.4). On
    /// engagement the highlight homes to Space and the pointer
    /// hops there. Logical focus starts at Keyboard on every
    /// show. `output` is the output's logical size, recorded
    /// with the show.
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
        self.pointer_source = PointerSource::Unknown;
        self.follow_candidate = None;
        self.output = output;
        self.stick_axis = [0.0; 4];
        self.stick_held = None;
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
        self.pointer_source = PointerSource::Unknown;
        self.follow_candidate = None;
        self.output = None;
        self.stick_axis = [0.0; 4];
        self.stick_held = None;
        self.held_caret = None;
        self.shot_latched = [false; 5];
        self.x_repeating = false;
        self.x_last_repeat = None;
        // The Caps double-tap window does not survive a hide;
        // the latch itself does (it mirrors the seat's state).
        self.last_shift_press = None;
        self.shift_armed = false;
        self.current_word.clear();
        self.alt_popup = None;
        self.rt_held = None;
    }

    /// Rising-edge gate for the single-shot actions (confirm,
    /// shift, enter, space, layer). `value` is the raw
    /// InputPlumber event value: the gate returns true on the
    /// first value >= 0.5 of a press; further values while held
    /// (an analog trigger streams them continuously) return
    /// false until a release (< 0.3, the same hysteresis band
    /// stick_event uses) re-arms the gate. Values inside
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
        // Alternates popup open: Left/Right move the popup
        // selection (wrapping); Up/Down are swallowed. The
        // grid highlight does not move under the popup.
        if let Some(popup) = &mut self.alt_popup {
            match dir {
                Dir::Left => {
                    popup.index =
                        (popup.index + popup.options.len() - 1) % popup.options.len();
                }
                Dir::Right => {
                    popup.index = (popup.index + 1) % popup.options.len();
                }
                _ => {}
            }
            return Vec::new();
        }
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

    /// A left-stick direction event (ui_up/down/left/right
    /// from the niello-osk profile): `value` is the stick's
    /// deflection along that direction, streamed by
    /// InputPlumber while the stick is off centre and falling
    /// to ~0 as it returns.
    ///
    /// The event names are InputPlumber's BUILT-IN directional
    /// actions, and that is load-bearing, not cosmetic
    /// (root-caused Dec 29, 2026, from the pinned v0.86.1
    /// source): an axis source translated to a dbus target
    /// carries its value through as a Vector2, and the dbus
    /// target unpacks a Vector2 into a directional magnitude
    /// ONLY for the four built-in actions (src/input/event/
    /// dbus.rs, dbus_event_from_value). A custom name (the
    /// ui_osk_* names this used until Dec 29, 2026) gets no
    /// value at all and the event is silently dropped inside
    /// InputPlumber — no signal, no log — so physical stick
    /// stepping never reached the daemon at all. Buttons and
    /// triggers are unaffected (Bool/Float values pass for any
    /// name), which is why every other OSK control worked
    /// while the stick did not. The model tracks all four
    /// deflections and steps the DOMINANT direction — the one
    /// pushed hardest:
    ///
    /// - From rest, the first direction to reach STICK_ENGAGE
    ///   steps immediately and becomes the held direction.
    /// - While held, tick repeats at stick_interval of the
    ///   CURRENT deflection, so pushing harder mid-hold
    ///   speeds the stepping up live, with no new "press"
    ///   needed; streamed updates at a steady deflection
    ///   never re-step on their own.
    /// - A different direction pushed past the held one takes
    ///   over at once: it steps immediately and becomes the
    ///   held direction, so a direction change mid-hold needs
    ///   no return to centre.
    /// - The held direction releases when its deflection
    ///   falls below STICK_RELEASE with no other direction at
    ///   STICK_ENGAGE; inside the hysteresis band it keeps
    ///   stepping at the slowest rate.
    ///
    /// The axis state is tracked even while step mode is off
    /// (a release is never missed), but steps only land while
    /// step mode is engaged. A step's hop snaps the pointer
    /// onto the grid. The D-pad never reaches the model: its
    /// presses are plain arrow keys delivered by the profile
    /// to the app.
    pub fn stick_event(&mut self, dir: Dir, value: f64, now: Instant) -> Vec<Effect> {
        self.stick_axis[dir_idx(dir)] = value.clamp(0.0, 1.0);
        if !self.step_active {
            return Vec::new();
        }
        // The dominant direction: highest deflection. Ties
        // resolve to the earliest direction in Dir order, but
        // the takeover rule below requires strictly-greater,
        // so a tie never steals the held direction.
        let mut dom = Dir::Up;
        for d in [Dir::Down, Dir::Left, Dir::Right] {
            if self.stick_axis[dir_idx(d)] > self.stick_axis[dir_idx(dom)] {
                dom = d;
            }
        }
        let dom_defl = self.stick_axis[dir_idx(dom)];
        match self.stick_held {
            None => {
                if dom_defl >= STICK_ENGAGE {
                    return self.stick_step(dom, now);
                }
            }
            Some((held, _)) => {
                let held_defl = self.stick_axis[dir_idx(held)];
                if dom != held && dom_defl >= STICK_ENGAGE && dom_defl > held_defl {
                    return self.stick_step(dom, now);
                }
                if held_defl < STICK_RELEASE && dom_defl < STICK_ENGAGE {
                    self.stick_held = None;
                }
            }
        }
        Vec::new()
    }

    /// Step once in `dir` as the stick's held direction,
    /// (re)arming the proportional repeater from `now`.
    /// Shared by the engage and takeover paths of
    /// stick_event.
    fn stick_step(&mut self, dir: Dir, now: Instant) -> Vec<Effect> {
        self.stick_held = Some((dir, now));
        self.focus = OskFocus::Keyboard;
        let fx = self.do_step(dir);
        self.track(&fx);
        fx
    }

    /// Timer poll (the daemon calls this on a short cadence):
    /// drives the stick's proportional repeater, the X
    /// Backspace repeater and the caret repeater.
    pub fn tick(&mut self, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        if self.step_active {
            // Long-press alternates (own surface): RT held on
            // a cell with alternates past ALT_POPUP_DELAY
            // opens the popup; the daemon re-renders the
            // surface from alt_popup() on its sync cadence.
            if self.alt_popup.is_none() {
                if let Some((since, cell)) = self.rt_held {
                    if now.duration_since(since) >= ALT_POPUP_DELAY
                        && cell == self.cell
                    {
                        if let Some(grid) = self.layer.grid() {
                            let kd = grid[cell.0][cell.1];
                            if let Some(alts) = alternates_for(kd.label) {
                                let mut options = vec![kd.label];
                                options.extend_from_slice(alts);
                                self.alt_popup =
                                    Some(AltPopup { options, index: 0 });
                            }
                        }
                        self.rt_held = None;
                    }
                }
            }
            // Pointer-follow dwell: a candidate the pointer is
            // resting near a key border of is promoted once it
            // has dwelled FOLLOW_DWELL, even if no further
            // motion events arrive (the pointer stopped moving
            // exactly on the border).
            if let Some((cand, since)) = self.follow_candidate {
                if now.duration_since(since) >= FOLLOW_DWELL {
                    if self.pointer.and_then(|p| self.key_at(p)) == Some(cand) {
                        self.cell = cand;
                    }
                    self.follow_candidate = None;
                }
            }
            if let Some((dir, last)) = self.stick_held {
                // The rate follows the CURRENT deflection, so
                // pushing harder mid-hold speeds up with no
                // new press event (Gabriel, Dec 29, 2026).
                let interval = stick_interval(self.stick_axis[dir_idx(dir)]);
                if now.duration_since(last) >= interval {
                    // A repeat is step input too: it holds
                    // the Keyboard sub-state (see stick_event).
                    self.focus = OskFocus::Keyboard;
                    out.extend(self.do_step(dir));
                    self.stick_held = Some((dir, now));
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

    /// Press the current cell. With `hop`, the click is
    /// preceded by a hop to the cell's centre and a layer
    /// switch lands the pointer on the new layer's matching
    /// key (the stepping path, and the degraded path where the
    /// cell is the only truth). Without it, the click lands at
    /// the resting pointer — which the follow rule has already
    /// made the cell — and a layer switch re-derives the cell
    /// from the pointer's actual position in the new layer, so
    /// cell and pointer never disagree (Steam's invariant: the
    /// key under the cursor is the highlighted key is the
    /// commit target). Layer keys move the model; the Emoji
    /// layout key suspends step mode (spec 6.7.7).
    fn press_cell(&mut self, hop: bool) -> Vec<Effect> {
        if !self.step_active {
            return Vec::new();
        }
        let Some(grid) = self.layer.grid() else {
            return Vec::new();
        };
        let kd = grid[self.cell.0][self.cell.1];
        let mut out = if hop { self.current_hop() } else { Vec::new() };
        if self.own_surface {
            // The own surface IS the keyboard: a press commits
            // the key directly (keysym via wtype, text via
            // ydotool type), never a click into another
            // surface. Layer keys emit nothing — the daemon
            // re-renders the surface from model state. The
            // Shift cell arms the model's one-shot shift
            // (wvkbd's native latch does this job in the
            // wvkbd path); an armed shift uppercases one
            // letter key, Caps uppercases until unlatched.
            match kd.kind {
                KeyKind::Text => {
                    out.push(Effect::CommitText(kd.label.to_string()));
                }
                KeyKind::Shift => {
                    self.shift_armed = true;
                }
                KeyKind::Code | KeyKind::Mod => {
                    let label = kd.label;
                    if kd.kind == KeyKind::Code
                        && label.chars().count() == 1
                        && label.chars().next().is_some_and(|c| c.is_alphabetic())
                        && (self.shift_armed || self.caps_latched)
                    {
                        // Shifted letter: commit the uppercase
                        // form as text (the keysym path would
                        // need the seat's shift state, which
                        // the model, not wvkbd, owns here).
                        out.push(Effect::CommitText(label.to_uppercase()));
                        self.shift_armed = false;
                    } else {
                        if kd.kind == KeyKind::Code {
                            self.shift_armed = false;
                        }
                        out.push(Effect::Key(label));
                    }
                }
                _ => {}
            }
        } else {
            out.push(Effect::Click);
        }
        // Word tracking for the prediction bar (Phase 4):
        // follow the model's own committed keys. Digits and
        // apostrophes continue a word; Space/Enter complete
        // it (and offer it to the daemon's learner);
        // Backspace trims it; other punctuation ends it.
        if kd.kind == KeyKind::Code {
            if kd.label == "Space" || kd.label == "Enter" {
                if self.current_word.chars().count() >= 2 {
                    out.push(Effect::LearnWord(std::mem::take(
                        &mut self.current_word,
                    )));
                } else {
                    self.current_word.clear();
                }
            } else if kd.label == "Backspace" {
                self.current_word.pop();
            } else if kd.label.chars().count() == 1 {
                let c = kd.label.chars().next().unwrap();
                if c.is_alphanumeric() || c == '\'' {
                    self.current_word.push(c);
                } else {
                    self.current_word.clear();
                }
            }
        }
        match kd.kind {
            KeyKind::NextLayer => {
                // From the letters layer this is the modelled
                // switch to Special. Special's own NextLayer
                // leaves the modelled set (wvkbd continues to
                // further layouts Tongs does not model).
                let clicked_frac = centre_frac(grid[self.cell.0], self.cell.1);
                if self.layer == Layer::Landscape {
                    self.switch_layer(Layer::Special, clicked_frac);
                    self.land_after_layer_switch(hop, &mut out);
                } else if self.own_surface && self.layer == Layer::Special {
                    // The own surface has exactly three
                    // modelled layers; Special's NextLayer
                    // cycles to Emoji instead of leaving the
                    // modelled set.
                    self.switch_layer(Layer::Emoji, clicked_frac);
                    self.land_after_layer_switch(hop, &mut out);
                } else {
                    self.layer = Layer::Unmodelled;
                    self.step_active = false;
                }
            }
            KeyKind::BackLayer => {
                let clicked_frac = centre_frac(grid[self.cell.0], self.cell.1);
                self.switch_layer(Layer::Landscape, clicked_frac);
                self.land_after_layer_switch(hop, &mut out);
            }
            KeyKind::Layout => {
                if self.own_surface {
                    let clicked_frac =
                        centre_frac(grid[self.cell.0], self.cell.1);
                    self.switch_layer(Layer::Emoji, clicked_frac);
                    self.land_after_layer_switch(hop, &mut out);
                } else {
                    self.layer = Layer::Unmodelled;
                    self.step_active = false;
                }
            }
            _ => {}
        }
        self.track(&out);
        out
    }

    /// After a layer switch during press_cell: with a hop, the
    /// pointer follows the model to the new cell (a MoveTo the
    /// caller appends); without one, the pointer never moved,
    /// so the cell is re-derived from its position in the new
    /// layer's grid.
    fn land_after_layer_switch(&mut self, hop: bool, out: &mut Vec<Effect>) {
        if hop {
            if let Some((x, y)) = self.cell_centre() {
                out.push(Effect::MoveTo(x, y));
            }
        } else if let Some(p) = self.pointer {
            if let Some(c) = self.key_at(p) {
                self.cell = c;
            }
        }
    }

    /// Press the highlighted key, re-asserting its centre
    /// first. This is now only the DEGRADED path (no routing-
    /// grade pointer position): the cell is the truth and the
    /// hop makes the pointer agree with it. It was the only
    /// path from Dec 29, 2026 (when position routing was
    /// withdrawn as unfounded) until the witness made position
    /// real; confirm_press routes here only when it must.
    pub fn confirm(&mut self) -> Vec<Effect> {
        self.press_cell(true)
    }

    /// RT (spec 3.4): the routing rule is position, never
    /// memory.
    ///
    /// - Pointer known and OUTSIDE the OSK rectangle: the
    ///   click belongs to the window. Focus flips to (or stays
    ///   in) Window and the daemon capture-replays the click
    ///   through the witness at the pointer's real position
    ///   (T3/T4). RT never hops.
    /// - Pointer known and INSIDE the rectangle from a
    ///   routing-grade source (a model hop, live dead
    ///   reckoning, the Phase 3 surface): the follow rule has
    ///   already made the cell the key under the pointer;
    ///   press it where the pointer rests (T2/T5). RT never
    ///   hops.
    /// - Pointer inside the rectangle from a mere boundary
    ///   Crossing, or position unknown: no routing-grade
    ///   in-rect position exists, so the cell is the truth and
    ///   the press is the degraded hop-and-click (spec 3.12's
    ///   intermediate, until Phase 3's surface reports hover
    ///   itself). Focus is Keyboard.
    /// - Step mode suspended (an unmodelled wvkbd layer):
    ///   there is no cell to protect; a known pointer outside
    ///   the rect still flips to Window, inside it is a plain
    ///   click on wvkbd at the resting pointer.
    pub fn confirm_press(&mut self) -> Vec<Effect> {
        if !self.shown {
            return Vec::new();
        }
        if !self.step_active {
            return match self.pointer {
                Some(p) if !self.in_rect(p) => {
                    self.focus = OskFocus::Window;
                    vec![Effect::WindowClick(p.0, p.1)]
                }
                Some(_) => vec![Effect::Click],
                None => Vec::new(),
            };
        }
        match self.pointer {
            Some(p) if !self.in_rect(p) => {
                self.focus = OskFocus::Window;
                vec![Effect::WindowClick(p.0, p.1)]
            }
            Some(p)
                if matches!(
                    self.pointer_source,
                    PointerSource::Hop
                        | PointerSource::Drift
                        | PointerSource::Surface
                        | PointerSource::Witness
                ) =>
            {
                self.focus = OskFocus::Keyboard;
                if let Some(c) = self.key_at(p) {
                    self.cell = c;
                }
                self.press_cell(false)
            }
            _ => {
                self.focus = OskFocus::Keyboard;
                self.press_cell(true)
            }
        }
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
        self.stick_held = None;
        self.held_caret = None;
    }

    /// Whether the OSK docks to the top of the output (the
    /// Move preference; see the dock_top field).
    pub fn dock_top(&self) -> bool {
        self.dock_top
    }

    /// Flip the Move dock preference; returns the new value.
    /// Remembered per session (across shows).
    pub fn toggle_dock(&mut self) -> bool {
        self.dock_top = !self.dock_top;
        self.dock_top
    }

    /// Whether Caps is currently latched (LT double-tap).
    pub fn caps_latched(&self) -> bool {
        self.caps_latched
    }

    /// LT: one-shot Shift. Hop to the current layer's Shift key,
    /// click it (wvkbd's native latch flips the labels), hop
    /// back. The model cell does not move (spec 6.7.5).
    ///
    /// A second LT press within CAPS_DOUBLE_TAP of the first
    /// is the Caps latch instead (replication spec 3.7; Steam
    /// puts Caps on L3): it toggles the seat's Caps_Lock via
    /// the synthesized keysym and toasts the new state. The
    /// first press's one-shot Shift stays armed — the gesture
    /// costs nothing the user didn't already ask for.
    pub fn shift(&mut self, now: Instant) -> Vec<Effect> {
        if !self.step_active {
            return Vec::new();
        }
        if let Some(last) = self.last_shift_press {
            if now.duration_since(last) <= CAPS_DOUBLE_TAP {
                self.last_shift_press = None;
                self.caps_latched = !self.caps_latched;
                return vec![
                    Effect::Key("Caps_Lock"),
                    Effect::Osd(if self.caps_latched {
                        "Caps On"
                    } else {
                        "Caps Off"
                    }),
                ];
            }
        }
        self.last_shift_press = Some(now);
        if self.own_surface {
            // No wvkbd latch to side-trip to: arm the model's
            // one-shot shift; the surface renders it and the
            // next letter press commits uppercase.
            self.shift_armed = true;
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
            Layer::Emoji => KeyKind::BackLayer,
            Layer::Unmodelled => return Vec::new(),
        };
        if self.own_surface {
            // No wvkbd layer key to click: switch the model
            // directly; the daemon re-renders the surface.
            let dest = if want == KeyKind::NextLayer {
                Layer::Special
            } else {
                Layer::Landscape
            };
            let frac = centre_frac(grid[self.cell.0], self.cell.1);
            self.switch_layer(dest, frac);
            return Vec::new();
        }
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
        self.stick_held = None;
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
        st.stick_event(Dir::Up, 1.0, t);
        assert_eq!(st.cell_label(), Some("b"));
        st.stick_event(Dir::Up, 0.0, t);
        st.stick_event(Dir::Up, 1.0, t);
        assert_eq!(st.cell_label(), Some("h"));
        // Back to centre, then down (a stick flick is a push
        // and a return; the dominant-direction rule needs the
        // release before the opposite direction can engage).
        st.stick_event(Dir::Up, 0.0, t);
        st.stick_event(Dir::Down, 1.0, t);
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
            st.stick_event(Dir::Left, 1.0, t);
            st.stick_event(Dir::Left, 0.0, t);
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
        st.stick_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell(), (1, 0));
        assert_eq!(st.cell_label(), Some("Up"));
        st.stick_event(Dir::Right, 0.0, t);
        // Enter is the grid's last key; Right wraps to Esc,
        // the grid's first key.
        st.cell = (3, 6);
        assert_eq!(st.cell_label(), Some("Enter"));
        st.stick_event(Dir::Right, 1.0, t);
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
        st.stick_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell(), (0, 13));
        assert_eq!(st.cell_label(), Some("Tab"));
        st.stick_event(Dir::Left, 0.0, t);
        // Esc is the grid's first key; Left wraps to Enter,
        // the grid's last key.
        st.cell = (0, 0);
        assert_eq!(st.cell_label(), Some("Esc"));
        st.stick_event(Dir::Left, 1.0, t);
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
        st.stick_event(Dir::Down, 1.0, t);
        assert_eq!(st.cell(), (0, 7));
        assert_eq!(st.cell_label(), Some("y"));
        st.stick_event(Dir::Down, 0.0, t);
        // Up from the top row wraps back to the bottom row:
        // y's fraction (28/52) lands back on Space (26/48).
        st.stick_event(Dir::Up, 1.0, t);
        assert_eq!(st.cell(), (3, 4));
        assert_eq!(st.cell_label(), Some("Space"));
    }

    #[test]
    fn hold_to_repeat_flows_across_the_grid_seam() {
        let mut st = shown_state();
        let t = Instant::now();
        // Hold Right at full deflection from the grid's last
        // key: the engaging push wraps to Esc, and the
        // proportional repeater keeps flowing across the seam
        // at the full-deflection interval (70 ms) — no stall
        // at the seam and no double-step at a single instant.
        st.cell = (3, 6);
        assert_eq!(st.cell_label(), Some("Enter"));
        st.stick_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell_label(), Some("Esc"));
        assert!(st.tick(t + Duration::from_millis(69)).is_empty());
        let fx = st.tick(t + STICK_INTERVAL_FAST);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("q"));
        assert!(st.tick(t + STICK_INTERVAL_FAST).is_empty());
        let fx = st.tick(t + STICK_INTERVAL_FAST * 2);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("w"));
        st.stick_event(Dir::Right, 0.0, t);
        assert!(st.tick(t + Duration::from_secs(2)).is_empty());
    }

    #[test]
    fn hold_to_repeat_flows_across_a_row_seam() {
        let mut st = shown_state();
        let t = Instant::now();
        // Hold Right from Tab (first row's last key): the
        // engaging push wraps to the second row's first key
        // (Up) and the first repeat steps on to Down, same
        // cadence.
        st.cell = (0, 13);
        st.stick_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell_label(), Some("Up"));
        let fx = st.tick(t + STICK_INTERVAL_FAST);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("Down"));
        st.stick_event(Dir::Right, 0.0, t);
    }

    #[test]
    fn horizontal_steps_go_key_by_key() {
        let mut st = shown_state();
        let t = Instant::now();
        st.stick_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell_label(), Some(","));
        st.stick_event(Dir::Left, 0.0, t);
        st.stick_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell_label(), Some("Ctrl"));
        st.stick_event(Dir::Left, 0.0, t);
        st.stick_event(Dir::Right, 1.0, t);
        assert_eq!(st.cell_label(), Some(","));
    }

    #[test]
    fn stick_stream_does_not_restep_and_release_rearms() {
        let mut st = shown_state();
        let t = Instant::now();
        // Streamed updates at a steady (or drifting) deflection
        // do not re-step: stepping is the engage edge plus the
        // tick repeater, never the event stream itself.
        st.stick_event(Dir::Right, 1.0, t);
        let cell = st.cell();
        assert!(st.stick_event(Dir::Right, 0.7, t).is_empty());
        assert!(st.stick_event(Dir::Right, 0.45, t).is_empty());
        assert_eq!(st.cell(), cell);
        // Dropping below the release threshold (0.30) ends the
        // hold; pushing out again re-engages with a step.
        st.stick_event(Dir::Right, 0.1, t);
        st.stick_event(Dir::Right, 1.0, t);
        assert_ne!(st.cell(), cell);
    }

    #[test]
    fn stick_interval_curve() {
        let close = |a: Duration, b: Duration| {
            a.abs_diff(b) <= Duration::from_millis(1)
        };
        // The ends of the curve: slowest at the engage
        // threshold, fastest at full deflection.
        assert!(close(stick_interval(STICK_ENGAGE), STICK_INTERVAL_SLOW));
        assert!(close(stick_interval(1.0), STICK_INTERVAL_FAST));
        // The midpoint of the deflection range is the midpoint
        // of the interval range (the curve is linear).
        assert!(close(
            stick_interval(0.675),
            Duration::from_millis(225)
        ));
        // Monotonic: more push, shorter interval.
        assert!(stick_interval(0.5) > stick_interval(0.75));
        assert!(stick_interval(0.75) > stick_interval(1.0));
        // Out-of-range deflections clamp to the ends (the
        // hysteresis band repeats at the slowest rate).
        assert!(close(stick_interval(0.32), STICK_INTERVAL_SLOW));
        assert!(close(stick_interval(0.0), STICK_INTERVAL_SLOW));
    }

    /// Steps landed by holding `dir` at `defl` for `window`
    /// of model time (10 ms ticks), counting the engaging
    /// step and every repeat hop.
    fn count_stick_steps(defl: f64, window: Duration) -> usize {
        let mut st = shown_state();
        let t = Instant::now();
        let mut steps = st
            .stick_event(Dir::Right, defl, t)
            .iter()
            .filter(|e| matches!(e, Effect::MoveTo(..)))
            .count();
        let mut now = t;
        while now < t + window {
            now += Duration::from_millis(10);
            steps += st
                .tick(now)
                .iter()
                .filter(|e| matches!(e, Effect::MoveTo(..)))
                .count();
        }
        steps
    }

    #[test]
    fn stick_repeat_rate_scales_with_deflection() {
        // A 1.4 s hold at half deflection (interval ~308 ms):
        // the engage step plus repeats at ~310/620/930/1240.
        let slow = count_stick_steps(0.5, Duration::from_millis(1400));
        assert_eq!(slow, 5, "gentle push steps deliberately");
        // The same hold at full deflection (interval 70 ms):
        // the engage step plus 20 repeats.
        let fast = count_stick_steps(1.0, Duration::from_millis(1400));
        assert_eq!(fast, 21, "full push steps fast");
        assert!(fast > slow * 3);
    }

    #[test]
    fn stick_no_step_below_the_engage_threshold() {
        let mut st = shown_state();
        let t = Instant::now();
        // In the hysteresis band but never engaged: nothing,
        // and no repeater is armed for tick to fire.
        assert!(st.stick_event(Dir::Right, 0.32, t).is_empty());
        assert!(st.stick_event(Dir::Right, 0.2, t).is_empty());
        assert_eq!(st.cell_label(), Some("Space"));
        assert!(st.tick(t + Duration::from_secs(2)).is_empty());
        assert_eq!(st.cell_label(), Some("Space"));
    }

    #[test]
    fn stick_direction_change_mid_hold_takes_over() {
        let mut st = shown_state();
        let t = Instant::now();
        // A gentle push right engages and steps (Space -> .).
        st.stick_event(Dir::Right, 0.6, t);
        assert_eq!(st.cell_label(), Some("."));
        // Pushing up HARDER, without returning to centre,
        // takes over at once: an immediate step up (. -> - by
        // the nearest-centre rule).
        let fx = st.stick_event(Dir::Up, 1.0, t);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("-"));
        // The old direction falling away changes nothing; the
        // new one is the held direction now.
        assert!(st.stick_event(Dir::Right, 0.0, t).is_empty());
        assert_eq!(st.cell_label(), Some("-"));
        // Releasing the held direction stops the repeater.
        st.stick_event(Dir::Up, 0.0, t);
        assert!(st.tick(t + Duration::from_secs(2)).is_empty());
    }

    #[test]
    fn stick_hysteresis_band_keeps_stepping_at_the_slowest_rate() {
        let mut st = shown_state();
        let t = Instant::now();
        st.stick_event(Dir::Left, 1.0, t);
        assert_eq!(st.cell_label(), Some(","));
        // Ease off into the band (0.30..0.35): still held,
        // repeating at the slowest (engage-threshold) rate.
        assert!(st.stick_event(Dir::Left, 0.32, t).is_empty());
        assert!(st.tick(t + Duration::from_millis(379)).is_empty());
        let fx = st.tick(t + STICK_INTERVAL_SLOW);
        assert_eq!(fx.len(), 1);
        assert_eq!(st.cell_label(), Some("Ctrl"));
        // Below the band the hold ends.
        st.stick_event(Dir::Left, 0.29, t);
        assert!(st.tick(t + Duration::from_secs(2)).is_empty());
    }

    #[test]
    fn shift_side_trip_returns_to_the_same_key() {
        let mut st = shown_state();
        let before = st.cell_centre().unwrap();
        let fx = st.shift(Instant::now());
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
            st.stick_event(Dir::Left, 1.0, t);
            st.stick_event(Dir::Left, 0.0, t);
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
        st.stick_event(Dir::Up, 1.0, t);
        st.stick_event(Dir::Up, 0.0, t);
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
        st.stick_event(Dir::Up, 1.0, t);
        st.stick_event(Dir::Up, 0.0, t);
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
    fn confirm_routes_by_pointer_position() {
        // Spec 3.4 (Dec 31, 2026): the witness made position
        // real, so RT routes by where the pointer IS. The
        // state after on_show has the pointer on the home cell
        // from the show hop (source Hop).
        let mut st = shown_state();
        let t = Instant::now();
        // Outside the rect: a window click at the real
        // position, focus flips to Window (T3). No hop, no
        // cell click.
        st.pointer_moved((640.0, 100.0), t);
        assert_eq!(st.confirm_press(), vec![Effect::WindowClick(640.0, 100.0)]);
        assert_eq!(st.focus(), OskFocus::Window);
        // Still outside: another window click, no flip back
        // (T4).
        st.pointer_moved((700.0, 120.0), t);
        assert_eq!(st.confirm_press(), vec![Effect::WindowClick(700.0, 120.0)]);
        assert_eq!(st.focus(), OskFocus::Window);
        // A stick step flips back to Keyboard (T6) and hops
        // onto the grid.
        st.stick_event(Dir::Down, 1.0, t);
        assert_eq!(st.focus(), OskFocus::Keyboard);
        st.stick_event(Dir::Down, 0.0, t);
    }

    #[test]
    fn confirm_presses_the_pointed_key_not_the_remembered_cell() {
        // Gabriel's bug, inverted (Dec 31, 2026): with a
        // routing-grade in-rect position (dead reckoning
        // here), RT presses the key under the pointer, not
        // the cell the model last stepped to.
        let mut st = shown_state();
        let t = Instant::now();
        assert_eq!(st.cell_label(), Some("Space"));
        // Drift the pointer onto "h" (row 2 centre fraction
        // 30/52, row centre y = 588 + 1.5*33 = 637.5) from the
        // Space centre (693.3, 703.5).
        let (sx, sy) = st.pointer_pos().unwrap();
        st.pointer_drift(1280.0 * (30.0 / 52.0) - sx, 637.5 - sy, t);
        assert_eq!(st.cell_label(), Some("h"), "follow must move the cell");
        let fx = st.confirm_press();
        // No hop: the pointer is already on the key.
        assert_eq!(fx, vec![Effect::Click]);
        assert_eq!(st.cell_label(), Some("h"));
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn crossing_clamps_onto_the_rect_edge() {
        let mut st = shown_state();
        // The witness's last app-region point sits just above
        // the 132-tall rect at y=588: the crossing must land
        // ON the edge, graded Crossing, not outside as a
        // window position.
        st.pointer_crossed((640.0, 587.4), Instant::now());
        assert_eq!(st.pointer_source(), PointerSource::Crossing);
        let fx = st.confirm_press();
        // Degraded hop-press of the remembered cell — never
        // a WindowClick.
        assert!(
            !fx.iter().any(|e| matches!(e, Effect::WindowClick(..))),
            "fx={fx:?}"
        );
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn crossing_alone_does_not_route_inside_the_rect() {
        // Spec 3.12's degraded intermediate: the pointer
        // crossed into the rect at Space's position but has a
        // live in-rect source nowhere; RT must press the
        // model's cell (hop + click), not the crossing point's
        // key, when the cell is elsewhere.
        let mut st = shown_state();
        let t = Instant::now();
        // Step the cell away from home first.
        st.stick_event(Dir::Up, 1.0, t);
        st.stick_event(Dir::Up, 0.0, t);
        assert_eq!(st.cell_label(), Some("b"));
        // A crossing lands at the bottom-left corner (over
        // NextLayer's span, far from b).
        st.pointer_crossed((40.0, 700.0), t);
        let fx = st.confirm_press();
        assert_eq!(fx.len(), 2, "degraded press hops to the cell");
        assert_eq!(fx[1], Effect::Click);
        assert_eq!(st.cell_label(), Some("b"));
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn witness_press_flips_to_window_and_motion_never_flips() {
        // Spec 3.4 T13/T3: motion alone changes nothing; a
        // witness-observed click in the app region flips.
        let mut st = shown_state();
        let t = Instant::now();
        st.pointer_moved((300.0, 200.0), t);
        assert_eq!(st.focus(), OskFocus::Keyboard);
        st.witness_pressed((300.0, 200.0));
        assert_eq!(st.focus(), OskFocus::Window);
        // Motion in Window state also never flips back.
        st.pointer_moved((320.0, 210.0), t);
        assert_eq!(st.focus(), OskFocus::Window);
    }

    #[test]
    fn follow_dwells_at_key_borders() {
        // The follow hysteresis: a position within FOLLOW_INSET
        // of the candidate's border does not move the cell
        // until it has dwelled FOLLOW_DWELL; the tick promotes
        // it even with no further motion.
        let mut st = shown_state();
        let t = Instant::now();
        // Space spans fractions 16/48..36/48 in row 4; "."
        // follows it at 36/48..40/48. Put the pointer 1px
        // inside "." past the shared border: x = 36/48*1280+1.
        let border_x = 1280.0 * (36.0 / 48.0) + 1.0;
        st.pointer_drift(border_x - 1280.0 * (26.0 / 48.0), 0.0, t);
        assert_eq!(st.cell_label(), Some("Space"), "border hover must dwell first");
        // Not yet: 20 ms is not the dwell.
        st.tick(t + Duration::from_millis(20));
        assert_eq!(st.cell_label(), Some("Space"));
        // After the dwell, the tick promotes the candidate.
        st.tick(t + FOLLOW_DWELL + Duration::from_millis(5));
        assert_eq!(st.cell_label(), Some("."));
    }

    #[test]
    fn key_at_resolves_keys_pads_and_rows() {
        let st = shown_state();
        // Space centre.
        assert_eq!(st.key_at((1280.0 * (26.0 / 48.0), 703.5)), Some((3, 4)));
        // The Pad at row 1 index 1 resolves to the nearest
        // pressable key in the row (q, by centre distance).
        assert_eq!(st.key_at((1280.0 * (6.0 / 52.0), 588.0 + 16.5)), Some((0, 2)));
        // Outside the rect: nothing.
        assert_eq!(st.key_at((640.0, 100.0)), None);
    }

    #[test]
    fn step_hops_to_the_grid_and_confirm_types() {
        let mut st = shown_state();
        let t = Instant::now();
        // One stick step: the pointer snaps onto the grid
        // (the step's hop), landing on a cell inside the OSK
        // rows. The stick is the only step source: the D-pad's
        // arrow keys are app input and never reach the model.
        let fx = st.stick_event(Dir::Right, 1.0, t);
        assert_eq!(st.focus(), OskFocus::Keyboard);
        assert_eq!(fx.len(), 1);
        match fx[0] {
            Effect::MoveTo(x, y) => {
                assert!(y >= 588.0, "hop must land on the OSK, y={y}");
                assert_eq!(Some((x, y)), st.pointer_pos());
            }
            _ => panic!("expected the step hop, got {:?}", fx[0]),
        }
        st.stick_event(Dir::Right, 0.0, t);
        // And RT types: the pointer rests on the stepped cell
        // (the step's hop put it there), so the confirm is a
        // bare click on it — no re-assert hop (spec 3.4: RT
        // never hops when the position is known).
        let fx = st.confirm_press();
        assert_eq!(fx, vec![Effect::Click]);
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn single_shot_gate_holds_for_confirms() {
        // The daemon's dispatch shape (gate, then act): a held
        // RT stream produces exactly one key confirm; after
        // release, the next press produces exactly one more.
        let mut st = shown_state();
        let mut confirms = 0;
        for i in 0..20 {
            let v = (0.6 + i as f64 * 0.02).min(1.0);
            if st.shot_edge(Shot::Confirm, v) {
                let fx = st.confirm_press();
                confirms += fx.iter().filter(|e| matches!(e, Effect::Click)).count();
                assert_eq!(fx.len(), 1, "keyboard confirm clicks the rested cell");
            }
        }
        assert_eq!(confirms, 1);
        assert!(!st.shot_edge(Shot::Confirm, 0.0));
        let mut confirms = 0;
        for _ in 0..10 {
            if st.shot_edge(Shot::Confirm, 1.0) {
                let fx = st.confirm_press();
                confirms += fx.iter().filter(|e| matches!(e, Effect::Click)).count();
            }
        }
        assert_eq!(confirms, 1);
        assert_eq!(st.focus(), OskFocus::Keyboard);
    }

    #[test]
    fn hide_resets_focus_and_pointer() {
        let mut st = shown_state();
        st.confirm_press();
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
        let (rect, size) = osk_rect(&outputs, 132, false).unwrap();
        assert_eq!(size, (1280, 720));
        assert_eq!(rect.y, 588.0);
        assert_eq!(rect.h, 132.0);
        assert!(osk_rect(&serde_json::json!({}), 132, false).is_none());
        // Top dock (the Move preference): same rectangle,
        // anchored to the output's top edge.
        let (rect, _) = osk_rect(&outputs, 216, true).unwrap();
        assert_eq!(rect.y, 0.0);
        assert_eq!(rect.h, 216.0);
    }

    #[test]
    fn lt_double_tap_latches_caps() {
        let mut st = shown_state();
        let t = Instant::now();
        // First LT: the one-shot Shift side trip.
        let fx = st.shift(t);
        assert_eq!(fx.len(), 3);
        assert!(!st.caps_latched());
        // Second LT inside the window: Caps latch + toast,
        // no side trip.
        let fx = st.shift(t + Duration::from_millis(200));
        assert_eq!(
            fx,
            vec![Effect::Key("Caps_Lock"), Effect::Osd("Caps On")]
        );
        assert!(st.caps_latched());
        // A third tap after the window is a fresh one-shot...
        let fx = st.shift(t + Duration::from_secs(2));
        assert_eq!(fx.len(), 3);
        // ...and its own double-tap unlatches.
        let fx = st.shift(t + Duration::from_secs(2) + Duration::from_millis(200));
        assert_eq!(
            fx,
            vec![Effect::Key("Caps_Lock"), Effect::Osd("Caps Off")]
        );
        assert!(!st.caps_latched());
        // The dock preference flips and survives a hide.
        assert!(!st.dock_top());
        assert!(st.toggle_dock());
        st.on_hide();
        assert!(st.dock_top());
    }

    #[test]
    fn lt_double_tap_at_human_cadence_latches_caps() {
        // Regression (Jan 2, 2027): at the old 350 ms window a
        // human double-pull on the analog trigger (~550 ms
        // press-to-press) never latched Caps — the second pull
        // silently re-armed one-shot Shift instead. 550 ms is
        // inside the widened 600 ms window and must latch.
        let mut st = shown_state();
        let t = Instant::now();
        let fx = st.shift(t);
        assert_eq!(fx.len(), 3);
        assert!(!st.caps_latched());
        let fx = st.shift(t + Duration::from_millis(550));
        assert_eq!(
            fx,
            vec![Effect::Key("Caps_Lock"), Effect::Osd("Caps On")]
        );
        assert!(st.caps_latched());
    }

    #[test]
    fn lt_presses_beyond_the_window_do_not_latch_caps() {
        // Two one-shot shifts spaced well past the window are
        // two separate arms, never a Caps latch.
        let mut st = shown_state();
        let t = Instant::now();
        let fx = st.shift(t);
        assert_eq!(fx.len(), 3);
        let fx = st.shift(t + Duration::from_millis(900));
        assert_eq!(fx.len(), 3, "900 ms spacing must re-arm, not latch");
        assert!(!st.caps_latched());
        let fx = st.shift(t + Duration::from_millis(1800));
        assert_eq!(fx.len(), 3);
        assert!(!st.caps_latched());
    }

    #[test]
    fn own_surface_presses_commit_keys_not_clicks() {
        let mut st = shown_state();
        st.set_own_surface(true);
        // Cell starts on Space (a Code key): a press commits
        // the key directly, no vpointer click.
        st.pointer_surface((640.0, 700.0), Instant::now());
        let fx = st.confirm_press();
        assert!(fx.contains(&Effect::Key("Space")), "fx={fx:?}");
        assert!(!fx.contains(&Effect::Click), "fx={fx:?}");
    }

    #[test]
    fn own_surface_emoji_layer_types_text() {
        let mut st = shown_state();
        st.set_own_surface(true);
        // The Emoji key lives on Special; walk there via the
        // model's layer key, then press Emoji.
        let fx = st.layer_key();
        assert!(fx.is_empty());
        assert_eq!(st.layer(), Layer::Special);
        // Find and step to the Emoji cell, then tap it via
        // the surface path.
        let grid = Layer::Special.grid().unwrap();
        let (er, ei) = grid
            .iter()
            .enumerate()
            .find_map(|(r, row)| {
                row.iter()
                    .position(|kd| kd.kind == KeyKind::Layout)
                    .map(|i| (r, i))
            })
            .unwrap();
        let rect = Rect { x: 0.0, y: 588.0, w: 1280.0, h: 132.0 };
        let centre = |r: usize, i: usize| {
            let row = grid[r];
            let total: u32 = row.iter().map(|kd| kd.width).sum();
            let off: u32 = row.iter().take(i).map(|kd| kd.width).sum();
            let frac = (off as f64 + row[i].width as f64 / 2.0) / total as f64;
            (
                rect.x + frac * rect.w,
                rect.y + (r as f64 + 0.5) * rect.h / grid.len() as f64,
            )
        };
        let fx = st.surface_tap(centre(er, ei), Instant::now());
        assert!(fx.is_empty(), "fx={fx:?}");
        assert_eq!(st.layer(), Layer::Emoji);
        // Tap the first emoji cell: text commit, no click.
        let fx = st.surface_tap((40.0, 610.0), Instant::now());
        assert_eq!(fx.len(), 1);
        match &fx[0] {
            Effect::CommitText(t) => assert_eq!(t, "😀"),
            other => panic!("expected CommitText, got {other:?}"),
        }
    }

    #[test]
    fn word_tracking_and_candidate_acceptance() {
        let mut st = shown_state();
        st.set_own_surface(true);
        // Type "hel" by tapping the letters (rect rows are
        // 33px tall at h=132 over 4 rows).
        let tap = |st: &mut OskState, label: &str| {
            let grid = Layer::Landscape.grid().unwrap();
            for (r, row) in grid.iter().enumerate() {
                if let Some(i) = row.iter().position(|kd| kd.label == label) {
                    let total: u32 = row.iter().map(|kd| kd.width).sum();
                    let off: u32 =
                        row.iter().take(i).map(|kd| kd.width).sum();
                    let frac = (off as f64 + row[i].width as f64 / 2.0)
                        / total as f64;
                    let pos = (
                        frac * 1280.0,
                        588.0 + (r as f64 + 0.5) * 33.0,
                    );
                    return st.surface_tap(pos, Instant::now());
                }
            }
            panic!("no key {label}");
        };
        tap(&mut st, "h");
        tap(&mut st, "e");
        tap(&mut st, "l");
        assert_eq!(st.current_word(), "hel");
        // Accepting "hello": 3 backspaces, the text, the learn.
        let fx = st.accept_candidate("hello");
        assert_eq!(fx.len(), 5);
        assert_eq!(fx[3], Effect::CommitText("hello ".to_string()));
        assert_eq!(fx[4], Effect::LearnWord("hello".to_string()));
        assert_eq!(st.current_word(), "");
        // Typing a word then Space offers it to the learner.
        tap(&mut st, "h");
        tap(&mut st, "i");
        let fx = tap(&mut st, "Space");
        assert!(fx.contains(&Effect::LearnWord("hi".to_string())));
    }

    #[test]
    fn long_press_opens_alternates_and_release_commits() {
        let mut st = shown_state();
        st.set_own_surface(true);
        // Step to "a" (row 1) via taps is noisy; drive the
        // cell directly through the surface hover instead:
        // "a" is the first letter of row 1 (units 8..12 of
        // 52, so x ~246 on the 1280-wide rect).
        let pos = (246.0, 588.0 + 1.5 * 33.0);
        st.pointer_surface(pos, Instant::now());
        assert_eq!(st.cell_label(), Some("a"));
        let t = Instant::now();
        let fx = st.confirm_press();
        assert!(fx.contains(&Effect::Key("a")), "fx={fx:?}");
        st.rt_pressed(t);
        // Before the delay: no popup; release commits nothing.
        assert!(st.alt_popup().is_none());
        // After the delay (tick): popup open with base first.
        let fx = st.tick(t + ALT_POPUP_DELAY + Duration::from_millis(10));
        assert!(fx.is_empty());
        let popup = st.alt_popup().unwrap();
        assert_eq!(popup.options[0], "a");
        assert_eq!(popup.index, 0);
        // Step right twice, release: backspace + "á"
        // (options are [a, à, á, â, ...]; index 2 is á).
        st.do_step(Dir::Right);
        st.do_step(Dir::Right);
        assert_eq!(st.alt_popup().unwrap().index, 2);
        let fx = st.rt_released(t + Duration::from_secs(1));
        assert_eq!(
            fx,
            vec![
                Effect::Key("Backspace"),
                Effect::CommitText("á".to_string())
            ]
        );
        assert!(st.alt_popup().is_none());
    }
}
