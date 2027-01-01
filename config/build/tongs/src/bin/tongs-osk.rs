//! tongs-osk: Tongs' own on-screen keyboard surface
//! (replication spec Phase 3). A layer-shell overlay that
//! renders the OSK model's own tables and reports pointer
//! hover/taps to the daemon over the oskown socket; the
//! daemon owns all state and commits all keys. Rendering is
//! a software SHM buffer with a tiny built-in 5x7 font —
//! no font stack dependency, Purple Haze colours.
//!
//! Protocol (see tongs::oskown): daemon sends
//! `state shown=.. h=.. dock=.. layer=.. cell=r,c shift=..
//! caps=.. word=.. cands=a,b,c popup=-|idx:o1,o2,..`;
//! this surface sends `ready`, `hover x y`, `tap x y`
//! (grid coordinates — the candidate bar's compression is
//! undone here), and `popup_pick i`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender};
use tongs::osk::{KeyDef, KeyKind, EMOJI, LANDSCAPE, SPECIAL};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_output::WlOutput,
    wl_pointer::WlPointer,
    wl_registry::WlRegistry,
    wl_seat::WlSeat,
    wl_shm::{Format, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
    wl_touch::WlTouch,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer as WlrLayer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{
        Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
    },
};

// ---------- state from the daemon ----------

#[derive(Debug, Clone, PartialEq)]
struct SurfState {
    shown: bool,
    h: u32,
    dock_top: bool,
    layer: String,
    cell: (usize, usize),
    shift: bool,
    caps: bool,
    cands: Vec<String>,
    popup: Option<(usize, Vec<String>)>,
}

impl Default for SurfState {
    fn default() -> Self {
        SurfState {
            shown: false,
            h: 216,
            dock_top: false,
            layer: "Landscape".into(),
            cell: (0, 0),
            shift: false,
            caps: false,
            cands: Vec::new(),
            popup: None,
        }
    }
}

fn parse_state(line: &str) -> Option<SurfState> {
    let mut st = SurfState::default();
    let mut seen = false;
    for tok in line.split_whitespace() {
        let Some((k, v)) = tok.split_once('=') else {
            continue;
        };
        seen = true;
        match k {
            "shown" => st.shown = v == "1",
            "h" => st.h = v.parse().unwrap_or(216),
            "dock" => st.dock_top = v == "top",
            "layer" => st.layer = v.to_string(),
            "cell" => {
                let mut it = v.split(',');
                st.cell = (
                    it.next()?.parse().ok()?,
                    it.next()?.parse().ok()?,
                );
            }
            "shift" => st.shift = v == "1",
            "caps" => st.caps = v == "1",
            "cands" => {
                st.cands = if v.is_empty() {
                    Vec::new()
                } else {
                    v.split(',').map(|s| s.to_string()).collect()
                }
            }
            "popup" => {
                st.popup = if v == "-" {
                    None
                } else {
                    let (idx, opts) = v.split_once(':')?;
                    Some((
                        idx.parse().ok()?,
                        opts.split(',').map(|s| s.to_string()).collect(),
                    ))
                };
            }
            _ => {}
        }
    }
    seen.then_some(st)
}

fn grid_for(layer: &str) -> &'static [&'static [KeyDef]] {
    match layer {
        "Special" => SPECIAL,
        "Emoji" => EMOJI,
        _ => LANDSCAPE,
    }
}

// ---------- tiny 5x7 font ----------
// Rows are 5-bit patterns, LSB = leftmost pixel (bit 0 is
// the leftmost column; char_at tests 0x01 << col). Glyphs for
// A-Z, 0-9 and common punctuation; anything else renders as
// an outline box (see draw_char).
//
// The table was NOT uniformly authored in that convention:
// B and D were written MSB-first and P and R carried
// MSB-first bowl rows over LSB-first stems, so when the
// renderer was corrected to LSB-first (1c75a5d) those four
// kept mirrored bowls — visible as the backwards B on the
// BKSP and TAB keys — and '3' was malformed under both
// conventions (a descending diagonal over a small bowl).
// All entries below are now LSB-first and are pinned
// pixel-for-pixel by the golden sweep in the tests: every
// glyph the surface can draw has a hand-authored expected
// bitmap there, and a single wrong glyph fails the suite.

fn glyph(c: char) -> [u8; 7] {
    match c {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x0F, 0x11, 0x11, 0x0F, 0x11, 0x11, 0x0F],
        'C' => [0x0E, 0x11, 0x01, 0x01, 0x01, 0x11, 0x0E],
        'D' => [0x0F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0F],
        'E' => [0x1F, 0x01, 0x01, 0x0F, 0x01, 0x01, 0x1F],
        'F' => [0x1F, 0x01, 0x01, 0x0F, 0x01, 0x01, 0x01],
        'G' => [0x0E, 0x11, 0x01, 0x19, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x1C, 0x08, 0x08, 0x08, 0x08, 0x09, 0x06],
        'K' => [0x11, 0x09, 0x05, 0x03, 0x05, 0x09, 0x11],
        'L' => [0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x0F, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x01],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x09, 0x0D],
        'R' => [0x0F, 0x11, 0x11, 0x0F, 0x05, 0x09, 0x11],
        'S' => [0x0F, 0x01, 0x02, 0x0E, 0x10, 0x10, 0x0F],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x0A, 0x04, 0x04, 0x04, 0x0A, 0x11],
        'Y' => [0x11, 0x0A, 0x04, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x10, 0x08, 0x04, 0x02, 0x01, 0x1F],
        '0' => [0x0E, 0x11, 0x19, 0x15, 0x13, 0x11, 0x0E],
        '1' => [0x04, 0x06, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x10, 0x08, 0x04, 0x02, 0x1F],
        '3' => [0x0F, 0x10, 0x10, 0x0E, 0x10, 0x10, 0x0F],
        '4' => [0x08, 0x0C, 0x0A, 0x09, 0x1F, 0x08, 0x08],
        '5' => [0x1F, 0x01, 0x0F, 0x10, 0x10, 0x11, 0x0E],
        '6' => [0x08, 0x04, 0x02, 0x0F, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x10, 0x08, 0x04, 0x02, 0x02, 0x02],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x1E, 0x10, 0x08, 0x06],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x0C, 0x04, 0x02],
        '\'' => [0x04, 0x04, 0x02, 0x00, 0x00, 0x00, 0x00],
        '"' => [0x0A, 0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x10, 0x08, 0x04, 0x00, 0x04],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '/' => [0x10, 0x08, 0x08, 0x04, 0x02, 0x02, 0x01],
        '\\' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '(' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        ')' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        '[' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        ']' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x01, 0x0E],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x02],
        '<' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '>' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '`' => [0x02, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        '%' => [0x03, 0x13, 0x08, 0x04, 0x02, 0x19, 0x18],
        '&' => [0x06, 0x09, 0x05, 0x02, 0x15, 0x09, 0x16],
        '$' => [0x04, 0x0F, 0x05, 0x0E, 0x14, 0x0F, 0x04],
        ' ' => [0; 7],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F], // box
    }
}

fn text_width(s: &str, scale: i32) -> i32 {
    s.chars().count() as i32 * 6 * scale - scale
}

// ---------- framebuffer ----------

struct Fb {
    pixels: Vec<u8>,
    w: i32,
    h: i32,
}

// Purple Haze.
const BG: u32 = 0xFF0C_070D;
const KEY_BG: u32 = 0xFF1E_1428;
const KEY_HI: u32 = 0xFF6B_3FA0;
const FG: u32 = 0xFFF2_EAF7;
const ACCENT: u32 = 0xFFA8_E000;
const BAR_BG: u32 = 0xFF16_0D1A;

impl Fb {
    fn px(&mut self, x: i32, y: i32, color: u32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let off = ((y * self.w + x) * 4) as usize;
        self.pixels[off..off + 4].copy_from_slice(&color.to_le_bytes());
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.px(xx, yy, color);
            }
        }
    }
    fn char_at(&mut self, x: i32, y: i32, c: char, scale: i32, color: u32) {
        let g = glyph(c.to_ascii_uppercase());
        for (row, bits) in g.iter().enumerate() {
            for col in 0..5 {
                if bits & (0x01 << col) != 0 {
                    self.rect(
                        x + col as i32 * scale,
                        y + row as i32 * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
    }
    fn text(&mut self, x: i32, y: i32, s: &str, scale: i32, color: u32) {
        let mut cx = x;
        for c in s.chars() {
            self.char_at(cx, y, c, scale, color);
            cx += 6 * scale;
        }
    }
    fn text_centred(
        &mut self,
        cx: i32,
        y: i32,
        s: &str,
        scale: i32,
        color: u32,
    ) {
        let w = text_width(s, scale);
        self.text(cx - w / 2, y, s, scale, color);
    }
}

/// The pad-action badge printed on a key (spec 3.7 glyph
/// furniture): RT is the confirm on every key, so the badges
/// mark the keys the OTHER pad buttons own.
fn badge_for(kd: &KeyDef) -> Option<&'static str> {
    match kd.label {
        "Backspace" => Some("X"),
        "Space" => Some("Y"),
        "Shift" => Some("LT"),
        "Enter" => Some("A"),
        "NextLayer" | "Abc" => Some("MENU"),
        _ => None,
    }
}

fn display_label(kd: &KeyDef, st: &SurfState) -> String {
    match kd.label {
        "NextLayer" => "?123".to_string(),
        "Backspace" => "BKSP".to_string(),
        "CapsLock" => "CAPS".to_string(),
        "PageUp" => "PGUP".to_string(),
        "PageDown" => "PGDN".to_string(),
        "Compose" => "COMP".to_string(),
        label => {
            if label.chars().count() == 1
                && label.chars().next().is_some_and(|c| c.is_alphabetic())
                && (st.shift || st.caps)
            {
                label.to_uppercase()
            } else {
                label.to_string()
            }
        }
    }
}

const BAR_H: i32 = 30;
const POPUP_H: i32 = 44;

fn bar_h(st: &SurfState) -> i32 {
    if st.cands.is_empty() {
        0
    } else {
        BAR_H
    }
}

fn draw(fb: &mut Fb, st: &SurfState) {
    fb.rect(0, 0, fb.w, fb.h, BG);
    let grid = grid_for(&st.layer);
    let bh = bar_h(st);
    // Candidate bar.
    if bh > 0 {
        fb.rect(0, 0, fb.w, bh, BAR_BG);
        let n = st.cands.len().max(1) as i32;
        let seg = fb.w / n;
        for (i, cand) in st.cands.iter().enumerate() {
            let cx = seg * i as i32 + seg / 2;
            fb.text_centred(cx, bh / 2 - 7, cand, 2, ACCENT);
        }
    }
    let gy = bh;
    let gh = fb.h - bh;
    let rows = grid.len() as i32;
    let row_h = gh / rows.max(1);
    for (r, row) in grid.iter().enumerate() {
        let total: u32 = row.iter().map(|kd| kd.width).sum();
        let y = gy + r as i32 * row_h;
        let mut xoff = 0u32;
        for (i, kd) in row.iter().enumerate() {
            let x = (xoff as i32 * fb.w) / total as i32;
            let w = (kd.width as i32 * fb.w) / total as i32;
            xoff += kd.width;
            if kd.kind == KeyKind::Pad {
                continue;
            }
            let highlighted = st.cell == (r, i);
            if kd.kind == KeyKind::Text {
                // Emoji cell: a coloured tile (the bitmap
                // font has no emoji; the committed text is
                // the real glyph). Hue from the label hash.
                let mut hsh: u32 = 0;
                for b in kd.label.bytes() {
                    hsh = hsh.wrapping_mul(31).wrapping_add(b as u32);
                }
                let hue = [
                    0xFF8E_44AD, 0xFF27_6499, 0xFF1E_8449, 0xFFB7_9500,
                    0xFFA9_3226, 0xFF7D_6608, 0xFF1A_5276, 0xFF61_6A6B,
                ][(hsh % 8) as usize];
                fb.rect(x + 3, y + 3, w - 6, row_h - 6, hue);
                if highlighted {
                    fb.rect(x + 3, y + 3, w - 6, 3, ACCENT);
                    fb.rect(x + 3, y + row_h - 6, w - 6, 3, ACCENT);
                }
                continue;
            }
            fb.rect(
                x + 2,
                y + 2,
                w - 4,
                row_h - 4,
                if highlighted { KEY_HI } else { KEY_BG },
            );
            if highlighted {
                fb.rect(x + 2, y + 2, w - 4, 2, ACCENT);
                fb.rect(x + 2, y + row_h - 4, w - 4, 2, ACCENT);
            }
            let label = display_label(kd, st);
            let scale = if label.chars().count() <= 2 { 3 } else { 2 };
            let tw = text_width(&label, scale);
            let tx = x + (w - tw) / 2;
            let ty = y + (row_h - 7 * scale) / 2;
            fb.text(tx, ty, &label, scale, FG);
            if let Some(badge) = badge_for(kd) {
                fb.text(x + 5, y + 4, badge, 1, ACCENT);
            }
        }
    }
    // Alternates popup: an overlay strip at the top of the
    // grid area (it does not compress the grid).
    if let Some((sel, options)) = &st.popup {
        let y = gy;
        fb.rect(0, y, fb.w, POPUP_H, BAR_BG);
        let n = options.len().max(1) as i32;
        let seg = fb.w / n;
        for (i, opt) in options.iter().enumerate() {
            let x = seg * i as i32;
            if i == *sel {
                fb.rect(x + 2, y + 4, seg - 4, POPUP_H - 8, KEY_HI);
            }
            fb.text_centred(
                x + seg / 2,
                y + POPUP_H / 2 - 7,
                opt,
                2,
                if i == *sel { FG } else { ACCENT },
            );
        }
    }
}

// ---------- app ----------

struct App {
    state: SurfState,
    dirty: bool,
    out: Option<UnixStream>,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    shell: Option<ZwlrLayerShellV1>,
    seat: Option<WlSeat>,
    surface: Option<WlSurface>,
    layer_surface: Option<ZwlrLayerSurfaceV1>,
    pool: Option<WlShmPool>,
    buffer: Option<WlBuffer>,
    fb: Option<Fb>,
    shm_file: Option<std::fs::File>,
    size: (u32, u32),
    configured: bool,
    pointer_on: bool,
    last_pos: Option<(f64, f64)>,
}

impl App {
    /// Convert a surface-local point to the grid coordinate
    /// the daemon's model expects (undo the candidate bar's
    /// compression) and report it.
    fn report(&mut self, kind: &str, x: f64, y: f64) {
        let Some(out) = &mut self.out else { return };
        // Popup taps pick an option instead of hitting keys.
        if kind == "tap" {
            if let Some((_, options)) = &self.state.popup {
                let gy = bar_h(&self.state) as f64;
                if y >= gy && y < gy + POPUP_H as f64 {
                    let n = options.len().max(1) as f64;
                    let seg = self.size.0 as f64 / n;
                    let idx = ((x / seg) as usize).min(options.len() - 1);
                    let _ = out.write_all(format!("popup_pick {idx}\n").as_bytes());
                    let _ = out.flush();
                    return;
                }
            }
            // Candidate bar taps pick a candidate.
            if !self.state.cands.is_empty() && y < BAR_H as f64 {
                let n = self.state.cands.len().max(1) as f64;
                let seg = self.size.0 as f64 / n;
                let idx = ((x / seg) as usize).min(self.state.cands.len() - 1);
                let _ = out.write_all(format!("cand_pick {idx}\n").as_bytes());
                let _ = out.flush();
                return;
            }
        }
        let bh = bar_h(&self.state) as f64;
        let h = self.size.1 as f64;
        let gy = if h > bh && y >= bh {
            (y - bh) * (h / (h - bh))
        } else {
            y
        };
        let _ = out.write_all(format!("{kind} {x:.1} {gy:.1}\n").as_bytes());
        let _ = out.flush();
    }

    fn map(&mut self, qh: &QueueHandle<Self>) {
        let (Some(comp), Some(shell)) = (&self.compositor, &self.shell)
        else {
            eprintln!("tongs-osk: map deferred: globals not bound yet");
            return;
        };
        eprintln!("tongs-osk: mapping layer surface");
        let surface = comp.create_surface(qh, ());
        let anchor = if self.state.dock_top {
            Anchor::Top | Anchor::Left | Anchor::Right
        } else {
            Anchor::Bottom | Anchor::Left | Anchor::Right
        };
        let ls = shell.get_layer_surface(
            &surface,
            None,
            WlrLayer::Overlay,
            "tongs-osk".to_string(),
            qh,
            (),
        );
        ls.set_anchor(anchor);
        ls.set_size(0, self.state.h);
        ls.set_exclusive_zone(self.state.h as i32);
        ls.set_keyboard_interactivity(KeyboardInteractivity::None);
        surface.commit();
        self.surface = Some(surface);
        self.layer_surface = Some(ls);
        self.configured = false;
    }

    fn unmap(&mut self) {
        if let Some(ls) = self.layer_surface.take() {
            ls.destroy();
        }
        if let Some(s) = self.surface.take() {
            s.destroy();
        }
        self.buffer = None;
        self.pool = None;
        self.fb = None;
        self.shm_file = None;
        self.configured = false;
    }

    fn redraw(&mut self) {
        let (Some(surface), Some(fb)) = (&self.surface, &mut self.fb)
        else {
            return;
        };
        draw(fb, &self.state);
        // Push the frame into the shm file the pool wraps,
        // then attach and commit.
        if let Some(f) = &mut self.shm_file {
            use std::io::{Seek, SeekFrom, Write};
            let _ = f.seek(SeekFrom::Start(0));
            let _ = f.write_all(&fb.pixels);
            let _ = f.flush();
        }
        surface.attach(self.buffer.as_ref(), 0, 0);
        surface.damage_buffer(0, 0, self.size.0 as i32, self.size.1 as i32);
        surface.commit();
        self.dirty = false;
    }
}

impl Dispatch<WlRegistry, ()> for App {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_registry::Event;
        if let Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(
                        registry.bind::<WlCompositor, _, _>(name, version.min(4), qh, ()),
                    );
                }
                "wl_shm" => {
                    state.shm = Some(
                        registry.bind::<WlShm, _, _>(name, 1, qh, ()),
                    );
                }
                "zwlr_layer_shell_v1" => {
                    state.shell = Some(registry.bind::<ZwlrLayerShellV1, _, _>(
                        name,
                        version.min(4),
                        qh,
                        (),
                    ));
                }
                "wl_seat" => {
                    let seat = registry.bind::<WlSeat, _, _>(name, version.min(5), qh, ());
                    seat.get_pointer(qh, ());
                    seat.get_touch(qh, ());
                    state.seat = Some(seat);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for App {
    fn event(
        state: &mut Self,
        ls: &ZwlrLayerSurfaceV1,
        event: wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Event;
        match event {
            Event::Configure {
                serial,
                width,
                height,
            } => {
                eprintln!("tongs-osk: configure {width}x{height}");
                ls.ack_configure(serial);
                let (w, h) = (
                    if width == 0 { 1280 } else { width },
                    if height == 0 { state.state.h } else { height },
                );
                state.size = (w, h);
                // (Re)build the buffer at the configured size,
                // backed by a memfd (the witness pattern).
                if let Some(shm) = &state.shm {
                    let len = (w * h * 4) as usize;
                    let fd = unsafe {
                        libc::memfd_create(
                            c"tongs-osk".as_ptr(),
                            libc::MFD_CLOEXEC,
                        )
                    };
                    if fd >= 0 {
                        unsafe {
                            libc::ftruncate(fd, len as libc::off_t);
                        }
                        use std::os::unix::io::{AsFd, FromRawFd};
                        let file =
                            unsafe { std::fs::File::from_raw_fd(fd) };
                        let pool =
                            shm.create_pool(file.as_fd(), len as i32, qh, ());
                        let buffer = pool.create_buffer(
                            0,
                            w as i32,
                            h as i32,
                            (w * 4) as i32,
                            Format::Argb8888,
                            qh,
                            (),
                        );
                        state.pool = Some(pool);
                        state.buffer = Some(buffer);
                        state.shm_file = Some(file);
                        state.fb = Some(Fb {
                            pixels: vec![0u8; len],
                            w: w as i32,
                            h: h as i32,
                        });
                    }
                }
                state.configured = true;
                state.dirty = true;
            }
            Event::Closed => {
                state.unmap();
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for App {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wayland_client::protocol::wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_pointer::Event;
        match event {
            Event::Enter { surface_x, surface_y, .. } => {
                state.pointer_on = true;
                state.note_pos(surface_x, surface_y);
                state.report("hover", surface_x, surface_y);
            }
            Event::Motion { surface_x, surface_y, .. } => {
                if state.pointer_on {
                    state.note_pos(surface_x, surface_y);
                    state.report("hover", surface_x, surface_y);
                }
            }
            Event::Button { state: btn, .. } => {
                if matches!(btn, WEnum::Value(wayland_client::protocol::wl_pointer::ButtonState::Pressed)) {
                    // The last hover position is where the
                    // press lands; re-report it as a tap via
                    // the stored position below.
                    if let Some((x, y)) = state.last_pos {
                        state.report("tap", x, y);
                    }
                }
            }
            Event::Leave { .. } => {
                state.pointer_on = false;
            }
            _ => {}
        }
    }
}

// Track the last pointer position for button presses
// (wl_pointer Button carries no coordinates).
impl App {
    fn note_pos(&mut self, x: f64, y: f64) {
        self.last_pos = Some((x, y));
    }
}

impl Dispatch<WlTouch, ()> for App {
    fn event(
        state: &mut Self,
        _: &WlTouch,
        event: wayland_client::protocol::wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_touch::Event;
        if let Event::Down { x, y, .. } = event {
            state.report("tap", x, y);
        }
    }
}

wayland_client::delegate_noop!(App: ignore WlCompositor);
wayland_client::delegate_noop!(App: ignore WlSurface);
wayland_client::delegate_noop!(App: ignore WlShm);
wayland_client::delegate_noop!(App: ignore WlShmPool);
wayland_client::delegate_noop!(App: ignore WlBuffer);
wayland_client::delegate_noop!(App: ignore WlSeat);
wayland_client::delegate_noop!(App: ignore WlOutput);
wayland_client::delegate_noop!(App: ignore ZwlrLayerShellV1);

fn connect_socket() -> Option<UnixStream> {
    let path = tongs::oskown::socket_path();
    for _ in 0..50 {
        if let Ok(s) = UnixStream::connect(&path) {
            return Some(s);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}

fn main() {
    let Some(stream) = connect_socket() else {
        eprintln!("tongs-osk: daemon socket unreachable; exiting");
        return;
    };
    eprintln!("tongs-osk: connected to daemon socket");
    let mut writer = stream.try_clone().expect("clone socket");
    let _ = writer.write_all(b"ready\n");
    let _ = writer.flush();
    let (tx, rx): (Sender<String>, Receiver<String>) =
        std::sync::mpsc::channel();
    let reader = BufReader::new(stream);
    std::thread::spawn(move || {
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tongs-osk: wayland connect failed: {e}");
            return;
        }
    };
    let display = conn.display();
    let mut queue = conn.new_event_queue::<App>();
    let qh = queue.handle();
    let _registry = display.get_registry(&qh, ());
    let mut app = App {
        state: SurfState::default(),
        dirty: false,
        out: Some(writer),
        compositor: None,
        shm: None,
        shell: None,
        seat: None,
        surface: None,
        layer_surface: None,
        pool: None,
        buffer: None,
        fb: None,
        shm_file: None,
        size: (1280, 216),
        configured: false,
        pointer_on: false,
        last_pos: None,
    };
    loop {
        // Drain daemon state lines.
        let mut new_state: Option<SurfState> = None;
        while let Ok(line) = rx.try_recv() {
            if let Some(st) = parse_state(&line) {
                new_state = Some(st);
            }
        }
        if let Some(st) = new_state {
            let was_shown = app.state.shown;
            let shape_changed = st.h != app.state.h
                || st.dock_top != app.state.dock_top;
            app.state = st;
            app.dirty = true;
            if app.state.shown && (!was_shown || shape_changed) {
                app.unmap();
                app.map(&qh);
            } else if !app.state.shown && was_shown {
                app.unmap();
            }
        }
        // Retry the map until it lands: the first state line
        // can arrive before the registry globals are bound,
        // and a map attempted then has nothing to build with.
        if app.state.shown && app.surface.is_none() {
            app.map(&qh);
        }
        let _ = queue.dispatch_pending(&mut app);
        if app.dirty && app.configured {
            app.redraw();
        }
        // Block briefly on the wayland fd so state lines and
        // pointer events stay responsive without spinning
        // (the witness pump pattern).
        if let Some(guard) = queue.prepare_read() {
            use std::os::unix::io::{AsFd, AsRawFd};
            let fd = conn.as_fd().as_raw_fd();
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let r = unsafe { libc::poll(&mut pfd, 1, 20) };
            if r > 0 && pfd.revents & libc::POLLIN != 0 {
                let _ = guard.read();
            }
        }
        let _ = queue.dispatch_pending(&mut app);
        let _ = queue.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(fb: &Fb, x: i32, y: i32) -> bool {
        let off = ((y * fb.w + x) * 4) as usize;
        fb.pixels[off + 2] != 0
    }

    fn render_text(s: &str) -> Fb {
        let mut fb = Fb {
            pixels: vec![0u8; (64 * 9 * 4) as usize],
            w: 64,
            h: 9,
        };
        fb.text(0, 0, s, 1, 0xFFFFFFFF);
        fb
    }

    /// Regression (Jan 1, 2027): the glyph table is authored
    /// LSB = leftmost pixel, but char_at read it MSB =
    /// leftmost, so every label on the live surface was
    /// mirror-imaged ("the text is backwards on the keys").
    /// These assertions pin the orientation of asymmetric
    /// glyphs so the bit order cannot silently flip again.
    #[test]
    fn glyphs_render_unmirrored() {
        // 'L': stem down the LEFT edge, foot along the bottom.
        let fb = render_text("L");
        assert!(lit(&fb, 0, 0), "L stem must be at the left edge");
        assert!(!lit(&fb, 4, 0), "L top row must be empty at the right");
        assert!(lit(&fb, 4, 6), "L foot must reach the right at the bottom");
        // 'E': spine on the LEFT.
        let fb = render_text("E");
        assert!(lit(&fb, 0, 1), "E spine must be at the left edge");
        assert!(!lit(&fb, 4, 1), "E upper arm must not reach the right");
        // 'C': opens to the RIGHT (middle rows lit only at left).
        let fb = render_text("C");
        assert!(lit(&fb, 0, 2), "C middle must be lit at the left");
        assert!(!lit(&fb, 4, 2), "C middle must be open at the right");
        // '/': rises to the RIGHT — top-right and bottom-left lit.
        let fb = render_text("/");
        assert!(lit(&fb, 4, 0), "/ must reach the top right");
        assert!(lit(&fb, 0, 6), "/ must start at the bottom left");
        assert!(!lit(&fb, 0, 0), "/ top left must be empty");
    }

    /// Golden sweep (Jan 1, 2027): hand-authored expected
    /// bitmaps for EVERY glyph the surface can draw, compared
    /// pixel-for-pixel against the real char_at path. The
    /// earlier regression pinned only L, E, C and / — all from
    /// the table's LSB-authored majority — while B, D, P, R
    /// (authored MSB-first, in whole or in their bowl rows)
    /// and a malformed '3' survived both that test and the
    /// bit-order fix, and Gabriel caught them by eye on the
    /// device. This sweep exists so a single wrong glyph
    /// anywhere in the table fails the suite. The art below
    /// is written by hand from what each character must look
    /// like; it is NOT generated from the table.
    const EXPECTED: &[(char, [&str; 7])] = &[
        (
            'A',
            [
                ".###.", "#...#", "#...#", "#####", "#...#", "#...#", "#...#",
            ],
        ),
        (
            'B',
            [
                "####.", "#...#", "#...#", "####.", "#...#", "#...#", "####.",
            ],
        ),
        (
            'C',
            [
                ".###.", "#...#", "#....", "#....", "#....", "#...#", ".###.",
            ],
        ),
        (
            'D',
            [
                "####.", "#...#", "#...#", "#...#", "#...#", "#...#", "####.",
            ],
        ),
        (
            'E',
            [
                "#####", "#....", "#....", "####.", "#....", "#....", "#####",
            ],
        ),
        (
            'F',
            [
                "#####", "#....", "#....", "####.", "#....", "#....", "#....",
            ],
        ),
        (
            'G',
            [
                ".###.", "#...#", "#....", "#..##", "#...#", "#...#", ".###.",
            ],
        ),
        (
            'H',
            [
                "#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#",
            ],
        ),
        (
            'I',
            [
                ".###.", "..#..", "..#..", "..#..", "..#..", "..#..", ".###.",
            ],
        ),
        (
            'J',
            [
                "..###", "...#.", "...#.", "...#.", "...#.", "#..#.", ".##..",
            ],
        ),
        (
            'K',
            [
                "#...#", "#..#.", "#.#..", "##...", "#.#..", "#..#.", "#...#",
            ],
        ),
        (
            'L',
            [
                "#....", "#....", "#....", "#....", "#....", "#....", "#####",
            ],
        ),
        (
            'M',
            [
                "#...#", "##.##", "#.#.#", "#.#.#", "#...#", "#...#", "#...#",
            ],
        ),
        (
            'N',
            [
                "#...#", "#..##", "#.#.#", "##..#", "#...#", "#...#", "#...#",
            ],
        ),
        (
            'O',
            [
                ".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
            ],
        ),
        (
            'P',
            [
                "####.", "#...#", "#...#", "####.", "#....", "#....", "#....",
            ],
        ),
        (
            'Q',
            [
                ".###.", "#...#", "#...#", "#...#", "#.#.#", "#..#.", "#.##.",
            ],
        ),
        (
            'R',
            [
                "####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#",
            ],
        ),
        (
            'S',
            [
                "####.", "#....", ".#...", ".###.", "....#", "....#", "####.",
            ],
        ),
        (
            'T',
            [
                "#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#..",
            ],
        ),
        (
            'U',
            [
                "#...#", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
            ],
        ),
        (
            'V',
            [
                "#...#", "#...#", "#...#", "#...#", "#...#", ".#.#.", "..#..",
            ],
        ),
        (
            'W',
            [
                "#...#", "#...#", "#...#", "#.#.#", "#.#.#", "##.##", "#...#",
            ],
        ),
        (
            'X',
            [
                "#...#", ".#.#.", "..#..", "..#..", "..#..", ".#.#.", "#...#",
            ],
        ),
        (
            'Y',
            [
                "#...#", ".#.#.", "..#..", "..#..", "..#..", "..#..", "..#..",
            ],
        ),
        (
            'Z',
            [
                "#####", "....#", "...#.", "..#..", ".#...", "#....", "#####",
            ],
        ),
        (
            '0',
            [
                ".###.", "#...#", "#..##", "#.#.#", "##..#", "#...#", ".###.",
            ],
        ),
        (
            '1',
            [
                "..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###.",
            ],
        ),
        (
            '2',
            [
                ".###.", "#...#", "....#", "...#.", "..#..", ".#...", "#####",
            ],
        ),
        (
            '3',
            [
                "####.", "....#", "....#", ".###.", "....#", "....#", "####.",
            ],
        ),
        (
            '4',
            [
                "...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#.",
            ],
        ),
        (
            '5',
            [
                "#####", "#....", "####.", "....#", "....#", "#...#", ".###.",
            ],
        ),
        (
            '6',
            [
                "...#.", "..#..", ".#...", "####.", "#...#", "#...#", ".###.",
            ],
        ),
        (
            '7',
            [
                "#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#...",
            ],
        ),
        (
            '8',
            [
                ".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###.",
            ],
        ),
        (
            '9',
            [
                ".###.", "#...#", "#...#", ".####", "....#", "...#.", ".##..",
            ],
        ),
        (
            '.',
            [
                ".....", ".....", ".....", ".....", ".....", "..##.", "..##.",
            ],
        ),
        (
            ',',
            [
                ".....", ".....", ".....", ".....", "..##.", "..#..", ".#...",
            ],
        ),
        (
            '\'',
            [
                "..#..", "..#..", ".#...", ".....", ".....", ".....", ".....",
            ],
        ),
        (
            '"',
            [
                ".#.#.", ".#.#.", ".#.#.", ".....", ".....", ".....", ".....",
            ],
        ),
        (
            '!',
            [
                "..#..", "..#..", "..#..", "..#..", "..#..", ".....", "..#..",
            ],
        ),
        (
            '?',
            [
                ".###.", "#...#", "....#", "...#.", "..#..", ".....", "..#..",
            ],
        ),
        (
            '-',
            [
                ".....", ".....", ".....", "#####", ".....", ".....", ".....",
            ],
        ),
        (
            '_',
            [
                ".....", ".....", ".....", ".....", ".....", ".....", "#####",
            ],
        ),
        (
            '/',
            [
                "....#", "...#.", "...#.", "..#..", ".#...", ".#...", "#....",
            ],
        ),
        (
            '\\',
            [
                "#....", ".#...", ".#...", "..#..", "...#.", "...#.", "....#",
            ],
        ),
        (
            '(',
            [
                "...#.", "..#..", ".#...", ".#...", ".#...", "..#..", "...#.",
            ],
        ),
        (
            ')',
            [
                ".#...", "..#..", "...#.", "...#.", "...#.", "..#..", ".#...",
            ],
        ),
        (
            '[',
            [
                ".###.", ".#...", ".#...", ".#...", ".#...", ".#...", ".###.",
            ],
        ),
        (
            ']',
            [
                ".###.", "...#.", "...#.", "...#.", "...#.", "...#.", ".###.",
            ],
        ),
        (
            '=',
            [
                ".....", ".....", "#####", ".....", "#####", ".....", ".....",
            ],
        ),
        (
            '+',
            [
                ".....", "..#..", "..#..", "#####", "..#..", "..#..", ".....",
            ],
        ),
        (
            '*',
            [
                ".....", "..#..", "#.#.#", ".###.", "#.#.#", "..#..", ".....",
            ],
        ),
        (
            '#',
            [
                ".#.#.", ".#.#.", "#####", ".#.#.", "#####", ".#.#.", ".#.#.",
            ],
        ),
        (
            '@',
            [
                ".###.", "#...#", "###.#", "#.#.#", "###.#", "#....", ".###.",
            ],
        ),
        (
            ':',
            [
                ".....", "..##.", "..##.", ".....", "..##.", "..##.", ".....",
            ],
        ),
        (
            ';',
            [
                ".....", "..##.", "..##.", ".....", "..##.", "..#..", ".#...",
            ],
        ),
        (
            '<',
            [
                "...#.", "..#..", ".#...", "#....", ".#...", "..#..", "...#.",
            ],
        ),
        (
            '>',
            [
                ".#...", "..#..", "...#.", "....#", "...#.", "..#..", ".#...",
            ],
        ),
        (
            '`',
            [
                ".#...", "..#..", "...#.", ".....", ".....", ".....", ".....",
            ],
        ),
        (
            '~',
            [
                ".....", ".....", "...#.", "#.#.#", ".#...", ".....", ".....",
            ],
        ),
        (
            '%',
            [
                "##...", "##..#", "...#.", "..#..", ".#...", "#..##", "...##",
            ],
        ),
        (
            '&',
            [
                ".##..", "#..#.", "#.#..", ".#...", "#.#.#", "#..#.", ".##.#",
            ],
        ),
        (
            '$',
            [
                "..#..", "####.", "#.#..", ".###.", "..#.#", "####.", "..#..",
            ],
        ),
        (
            ' ',
            [
                ".....", ".....", ".....", ".....", ".....", ".....", ".....",
            ],
        ),
        // The fallback for any unmapped char (here: 'é') is
        // the outline box.
        (
            'é',
            [
                "#####", "#...#", "#...#", "#...#", "#...#", "#...#", "#####",
            ],
        ),
    ];

    /// Every character the glyph() table maps, as one string
    /// (plus ' ' and an unmapped char for the box). If a glyph
    /// is added to the table without a golden expectation
    /// here, this list and EXPECTED drift apart and the
    /// coverage test fails.
    const TABLE_CHARS: &str =
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.,'\"!?-_\\/()[]=+*#@:;<>`~%&$ é";

    fn render_glyph(c: char) -> [String; 7] {
        let mut fb = Fb {
            pixels: vec![0u8; (5 * 7 * 4) as usize],
            w: 5,
            h: 7,
        };
        fb.char_at(0, 0, c, 1, 0xFFFFFFFF);
        std::array::from_fn(|row| {
            (0..5)
                .map(|col| if lit(&fb, col, row as i32) { '#' } else { '.' })
                .collect()
        })
    }

    #[test]
    fn every_glyph_matches_its_golden_bitmap() {
        for (c, art) in EXPECTED {
            let got = render_glyph(*c);
            assert_eq!(
                got,
                *art,
                "glyph {c:?} renders wrong:\n{}\nexpected:\n{}",
                got.join("\n"),
                art.join("\n")
            );
        }
    }

    #[test]
    fn golden_sweep_covers_the_whole_table() {
        assert_eq!(
            EXPECTED.len(),
            TABLE_CHARS.chars().count(),
            "EXPECTED and TABLE_CHARS have drifted apart"
        );
        for c in TABLE_CHARS.chars() {
            assert!(
                EXPECTED.iter().any(|(e, _)| *e == c),
                "no golden expectation for glyph {c:?}"
            );
        }
        // Every mapped char must actually be looked up: a
        // char whose render equals the box while its
        // expectation is not the box is caught above; also
        // pin that distinct table chars do not collapse onto
        // one bitmap (a copy-paste error in the table).
        let mut seen: Vec<([String; 7], char)> = Vec::new();
        for c in TABLE_CHARS.chars() {
            if c == ' ' || c == 'é' {
                continue;
            }
            let got = render_glyph(c);
            assert!(
                !seen.iter().any(|(g, _)| *g == got),
                "glyph {c:?} renders identically to an earlier glyph"
            );
            seen.push((got, c));
        }
    }

    /// Every string the surface can be asked to draw from
    /// the model — all display labels on all layers, in
    /// shift and unshift state, plus every pad badge — must
    /// consist only of glyphs with golden expectations, so
    /// the golden sweep above really does cover every label.
    #[test]
    fn every_surface_label_uses_golden_glyphs() {
        let mut labels: Vec<String> = Vec::new();
        for grid in [LANDSCAPE, SPECIAL, EMOJI] {
            for row in grid {
                for kd in *row {
                    if kd.kind == KeyKind::Text {
                        // Emoji cells render as colour
                        // tiles, never as font text.
                        continue;
                    }
                    for shift in [false, true] {
                        let st = SurfState {
                            shift,
                            caps: shift,
                            ..SurfState::default()
                        };
                        labels.push(display_label(kd, &st));
                    }
                    if let Some(badge) = badge_for(kd) {
                        labels.push(badge.to_string());
                    }
                }
            }
        }
        assert!(labels.iter().any(|l| l == "BKSP"));
        assert!(labels.iter().any(|l| l == "Tab"));
        assert!(labels.iter().any(|l| l == "?123"));
        for label in &labels {
            for c in label.chars() {
                let up = c.to_ascii_uppercase();
                assert!(
                    EXPECTED.iter().any(|(e, _)| *e == up),
                    "label {label:?} uses glyph {c:?} with no golden expectation"
                );
            }
        }
    }

    fn write_ppm(fb: &Fb, path: &std::path::Path) {
        // Fb pixels are BGRA (little-endian ARGB words).
        let mut out = format!("P6\n{} {}\n255\n", fb.w, fb.h).into_bytes();
        for px in fb.pixels.chunks_exact(4) {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        std::fs::write(path, out).expect("write sweep ppm");
    }

    /// Sweep dump for human/agent reading (not part of the
    /// pass/fail suite): with OSK_SWEEP_DIR set, render the
    /// glyph atlas and every layer through the real draw()
    /// into that directory as PPMs, plus an index of the
    /// atlas layout. Run it, convert to PNG, and READ the
    /// result glyph by glyph.
    #[test]
    fn dump_sweep() {
        let Ok(dir) = std::env::var("OSK_SWEEP_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("create sweep dir");
        // Atlas: EXPECTED order, 8 per row, scale 8, cells
        // separated by gaps; index file maps cell -> char.
        let scale = 8;
        let cols = 8usize;
        let cell_w = 6 * scale + 16;
        let cell_h = 8 * scale + 16;
        let rows = EXPECTED.len().div_ceil(cols);
        let mut fb = Fb {
            pixels: vec![0u8; (cols * cell_w as usize) * (rows * cell_h as usize) * 4],
            w: cols as i32 * cell_w,
            h: rows as i32 * cell_h,
        };
        fb.rect(0, 0, fb.w, fb.h, BG);
        let mut index = String::new();
        for (i, (c, _)) in EXPECTED.iter().enumerate() {
            let cx = (i % cols) as i32 * cell_w + 8;
            let cy = (i / cols) as i32 * cell_h + 8;
            fb.char_at(cx, cy, *c, scale, FG);
            index.push_str(&format!(
                "cell {} (row {}, col {}): {:?}\n",
                i,
                i / cols,
                i % cols,
                c
            ));
        }
        write_ppm(&fb, &dir.join("atlas.ppm"));
        std::fs::write(dir.join("atlas-index.txt"), index).expect("write index");
        // Full layers through the real draw().
        let mk = |layer: &str, shift: bool| SurfState {
            shown: true,
            h: 216,
            dock_top: false,
            layer: layer.to_string(),
            cell: (3, 4),
            shift,
            caps: false,
            cands: Vec::new(),
            popup: None,
        };
        for (name, st) in [
            ("landscape", mk("Landscape", false)),
            ("landscape-shift", mk("Landscape", true)),
            ("special", mk("Special", false)),
            ("emoji", mk("Emoji", false)),
        ] {
            let mut fb = Fb {
                pixels: vec![0u8; (1280 * 216 * 4) as usize],
                w: 1280,
                h: 216,
            };
            draw(&mut fb, &st);
            write_ppm(&fb, &dir.join(format!("layer-{name}.ppm")));
        }
        // Candidate bar + alternates popup state.
        let mut st = mk("Landscape", false);
        st.cands = vec!["the".into(), "that".into(), "they".into()];
        st.popup = Some((1, vec!["a".into(), "à".into(), "á".into(), "â".into()]));
        let mut fb = Fb {
            pixels: vec![0u8; (1280 * 216 * 4) as usize],
            w: 1280,
            h: 216,
        };
        draw(&mut fb, &st);
        write_ppm(&fb, &dir.join("layer-popup.ppm"));
    }

    #[test]
    fn text_advances_left_to_right() {
        // "LE": L occupies x 0..5, E starts at x = 6 with its
        // top bar; E's second row is lit only at its left edge.
        let fb = render_text("LE");
        assert!(lit(&fb, 0, 0), "first glyph is L, stem at x=0");
        assert!(lit(&fb, 6, 0), "second glyph is E, top bar at x=6");
        assert!(lit(&fb, 10, 0), "E top bar spans to x=10");
        assert!(!lit(&fb, 10, 1), "E second row right side empty");
        assert!(lit(&fb, 6, 1), "E second row lit at its left edge");
    }
}
