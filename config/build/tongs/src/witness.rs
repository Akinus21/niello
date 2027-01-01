//! Pointer witness (Steam-OSK replication spec 3.3, source
//! S1): a transparent layer-shell surface Tongs maps in the
//! overlay layer for exactly the OSK's lifetime, with an
//! input region covering the output minus the OSK rectangle.
//! While the pointer is over the app region the witness holds
//! pointer focus, so the compositor itself reports the
//! pointer's exact position to the daemon — the position
//! source the Dec 29, 2026 focus flip never had (InputPlumber
//! drops axis values under custom event names; the right
//! stick's motion was unobservable). Phase 0 spike, proven on
//! the Ally Dec 31, 2026: motion/enter arrive with exact
//! coordinates; on a press, the witness punches its input
//! region empty, round-trips, and the click is replayed
//! through the virtual-pointer actuator at the reported
//! position — the window underneath receives a real click and
//! takes focus by niri's normal rules, and the replayed click
//! does not come back to the witness.
//!
//! Two click paths converge on the same punch-and-replay:
//! a physical press the witness itself receives (a real
//! mouse, a touchscreen tap), replayed by this thread the
//! moment it lands; and an RT press the daemon routes by the
//! tracked position (the model's WindowClick effect), which
//! arrives here as a command. The witness never decides
//! anything: it reports positions and presses to the OSK
//! model, which owns the state machine (osk.rs).
//!
//! Touch: a tap over the app region is treated as a click at
//! the tap position and replayed the same way (spec S4). The
//! OSK rectangle is excluded from the region, so touch typing
//! on the keyboard itself is never intercepted.

use std::os::unix::io::FromRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;
use std::time::Duration;

use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_output::WlOutput,
    wl_pointer::{self, WlPointer},
    wl_region::WlRegion,
    wl_seat::WlSeat,
    wl_shm::{Format, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
    wl_touch::{self, WlTouch},
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use crate::osk::Rect;

/// One thing the witness observed, for the OSK model.
#[derive(Debug, Clone, Copy)]
pub enum WitnessEvent {
    /// Pointer over the app region (enter or motion), exact
    /// output coordinates.
    Moved(f64, f64),
    /// A left press landed in the app region and has already
    /// been capture-replayed into the window beneath.
    Pressed(f64, f64),
    /// A touch tap landed in the app region and has already
    /// been capture-replayed as a click.
    TouchTap(f64, f64),
    /// The pointer left the witness (crossed into the OSK
    /// rectangle, or off the output) at this position.
    Left(f64, f64),
}

enum Cmd {
    Show {
        rect: Rect,
        extent: (u32, u32),
    },
    Hide,
    SetPanelOpen(bool),
    ReplayClick {
        x: f64,
        y: f64,
        reply: Sender<bool>,
    },
}

static CMD_TX: OnceLock<Sender<Cmd>> = OnceLock::new();
static AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Spawn the witness thread (once) and route its observations
/// to `tx`. Called from the daemon's startup; the surface
/// itself maps only while the OSK is shown.
pub fn init(tx: Sender<WitnessEvent>) {
    let (cmd_tx, cmd_rx) = channel::<Cmd>();
    if CMD_TX.set(cmd_tx).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("tongs-witness".into())
        .spawn(move || run(cmd_rx, tx));
    if let Err(e) = spawned {
        eprintln!("tongs: witness: cannot spawn thread: {e}");
    }
}

fn send(cmd: Cmd) {
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(cmd);
    }
}

/// Map the witness for a show whose OSK occupies `rect` on an
/// output of logical size `extent`.
pub fn show(rect: Rect, extent: (u32, u32)) {
    send(Cmd::Show { rect, extent });
}

/// Unmap the witness (the OSK hid).
pub fn hide() {
    send(Cmd::Hide);
}

/// Panels hold the overlay layer above everything; the
/// witness must not sit under one intercepting its clicks
/// (spec 3.4 panel gating). While a panel is open the witness
/// unmaps; it remaps on close if the OSK is still shown.
pub fn set_panel_open(open: bool) {
    send(Cmd::SetPanelOpen(open));
}

/// Punch the region and click at (x, y) in the window beneath
/// (the model's WindowClick effect). Blocks until the replay
/// has been issued; returns false when the witness is not
/// mapped (the click then has nowhere truthful to go).
pub fn replay_click(x: f64, y: f64) -> bool {
    let Some(tx) = CMD_TX.get() else {
        return false;
    };
    let (reply, rx) = channel();
    if tx.send(Cmd::ReplayClick { x, y, reply }).is_err() {
        return false;
    }
    rx.recv_timeout(Duration::from_millis(500)).unwrap_or(false)
}

/// Did the witness thread manage to bind the compositor
/// globals? When false, no position events will ever arrive
/// and the OSK model degrades to cell-only routing; the
/// daemon journals that at show time.
pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

// ── Witness thread ────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    /// Left button: replay + report Pressed to the model.
    LeftPress,
    /// Any other button: replay only (the window still gets
    /// its click; the model has no semantics for it).
    OtherPress,
    /// Touch tap: replay + report TouchTap.
    TouchTap,
}

struct WState {
    tx: Sender<WitnessEvent>,
    last_pos: (f64, f64),
    /// A press (or tap) received and not yet replayed. The
    /// main loop performs the replay where it owns the
    /// session handles.
    pending: Option<(f64, f64, PendingKind)>,
    closed: bool,
}

impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry,
    wayland_client::globals::GlobalListContents> for WState
{
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_registry::WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for WState {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer_surface.ack_configure(serial);
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.closed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for WState {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            }
            | wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.last_pos = (surface_x, surface_y);
                let _ = state.tx.send(WitnessEvent::Moved(surface_x, surface_y));
            }
            wl_pointer::Event::Button {
                state: btn_state,
                button,
                ..
            } => {
                if btn_state == WEnum::Value(wl_pointer::ButtonState::Pressed)
                    && state.pending.is_none()
                {
                    let (x, y) = state.last_pos;
                    let kind = if button == 0x110 {
                        PendingKind::LeftPress
                    } else {
                        PendingKind::OtherPress
                    };
                    state.pending = Some((x, y, kind));
                }
            }
            wl_pointer::Event::Leave { .. } => {
                let (x, y) = state.last_pos;
                let _ = state.tx.send(WitnessEvent::Left(x, y));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlTouch, ()> for WState {
    fn event(
        state: &mut Self,
        _: &WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_touch::Event::Down { x, y, .. } = event {
            state.last_pos = (x, y);
            if state.pending.is_none() {
                state.pending = Some((x, y, PendingKind::TouchTap));
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for WState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(WState: ignore WlCompositor);
wayland_client::delegate_noop!(WState: ignore WlSurface);
wayland_client::delegate_noop!(WState: ignore WlShm);
wayland_client::delegate_noop!(WState: ignore WlShmPool);
wayland_client::delegate_noop!(WState: ignore WlBuffer);
wayland_client::delegate_noop!(WState: ignore WlRegion);
wayland_client::delegate_noop!(WState: ignore WlOutput);
wayland_client::delegate_noop!(WState: ignore ZwlrLayerShellV1);

struct Session {
    conn: Connection,
    queue: wayland_client::EventQueue<WState>,
    shm: WlShm,
    compositor: WlCompositor,
    surface: WlSurface,
    layer_surface: ZwlrLayerSurfaceV1,
    /// The current app-region input region; rebuilt per map.
    full_region: Option<WlRegion>,
    /// The OSK rectangle the current map was built against
    /// (a dock change mid-show forces a remap).
    mapped_rect: Option<Rect>,
    mapped: bool,
}

impl Session {
    fn connect(tx: Sender<WitnessEvent>) -> Option<(Session, WState)> {
        let conn = Connection::connect_to_env().ok()?;
        let (globals, queue) =
            wayland_client::globals::registry_queue_init::<WState>(&conn).ok()?;
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).ok()?;
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).ok()?;
        let seat: WlSeat = globals.bind(&qh, 5..=9, ()).ok()?;
        let layer_shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ()).ok()?;
        let output: WlOutput = globals.bind(&qh, 1..=4, ()).ok()?;
        let _pointer = seat.get_pointer(&qh, ());
        let _touch = seat.get_touch(&qh, ());
        let surface = compositor.create_surface(&qh, ());
        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            Some(&output),
            Layer::Overlay,
            "tongs-witness".to_string(),
            &qh,
            (),
        );
        layer_surface
            .set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        layer_surface.set_exclusive_zone(-1);
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        let state = WState {
            tx,
            last_pos: (0.0, 0.0),
            pending: None,
            closed: false,
        };
        Some((
            Session {
                conn,
                queue,
                shm,
                compositor,
                surface,
                layer_surface,
                full_region: None,
                mapped_rect: None,
                mapped: false,
            },
            state,
        ))
    }

    /// A transparent (zeroed) shm buffer at w x h.
    fn make_buffer(&self, w: i32, h: i32) -> Option<WlBuffer> {
        let size = (w * h * 4) as usize;
        let fd = unsafe {
            let fd = libc::memfd_create(
                b"tongs-witness\0".as_ptr() as *const libc::c_char,
                0,
            );
            if fd < 0 || libc::ftruncate(fd, size as libc::off_t) != 0 {
                return None;
            }
            fd
        };
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        use std::os::unix::io::AsFd;
        let qh = self.queue.handle();
        let pool = self.shm.create_pool(file.as_fd(), size as i32, &qh, ());
        Some(pool.create_buffer(0, w, h, w * 4, Format::Argb8888, &qh, ()))
    }

    /// Region = output minus the OSK rect, as up to four
    /// strips (the OSK spans the full width in practice, so
    /// the side strips are usually empty).
    fn app_region(&self, rect: Rect, extent: (u32, u32)) -> WlRegion {
        let (w, h) = (extent.0 as i32, extent.1 as i32);
        let region = self.compositor.create_region(&self.queue.handle(), ());
        let (rx, ry) = (rect.x as i32, rect.y as i32);
        let (rw, rh) = (rect.w as i32, rect.h as i32);
        if ry > 0 {
            region.add(0, 0, w, ry);
        }
        if ry + rh < h {
            region.add(0, ry + rh, w, h - (ry + rh));
        }
        if rx > 0 {
            region.add(0, ry, rx, rh);
        }
        if rx + rw < w {
            region.add(rx + rw, ry, w - (rx + rw), rh);
        }
        region
    }

    fn map(&mut self, state: &mut WState, rect: Rect, extent: (u32, u32)) -> bool {
        let (w, h) = (extent.0 as i32, extent.1 as i32);
        if w <= 0 || h <= 0 {
            return false;
        }
        self.layer_surface.set_size(extent.0, extent.1);
        // First commit draws the configure; ack it, then
        // attach (the spike's proven order).
        self.surface.commit();
        if self.queue.roundtrip(state).is_err() {
            return false;
        }
        let Some(buffer) = self.make_buffer(w, h) else {
            return false;
        };
        let region = self.app_region(rect, extent);
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.set_input_region(Some(&region));
        self.surface.commit();
        if self.queue.roundtrip(state).is_err() {
            return false;
        }
        self.full_region = Some(region);
        self.mapped_rect = Some(rect);
        self.mapped = true;
        true
    }

    fn unmap(&mut self, state: &mut WState) {
        if !self.mapped {
            return;
        }
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        let _ = self.queue.roundtrip(state);
        self.mapped = false;
        self.mapped_rect = None;
    }

    /// The capture-replay at the heart of the witness: empty
    /// the input region, round-trip so the compositor has
    /// moved pointer focus to the window beneath, click there
    /// through the virtual-pointer actuator, restore the
    /// region. Proven end to end by the Phase 0 spike.
    fn replay_click(&mut self, state: &mut WState, x: f64, y: f64, extent: (u32, u32)) -> bool {
        if !self.mapped {
            return false;
        }
        let empty = self.compositor.create_region(&self.queue.handle(), ());
        self.surface.set_input_region(Some(&empty));
        self.surface.commit();
        if self.queue.roundtrip(state).is_err() {
            return false;
        }
        crate::vpointer::move_to(extent, x, y);
        crate::vpointer::click();
        if let Some(region) = &self.full_region {
            self.surface.set_input_region(Some(region));
        }
        self.surface.commit();
        let _ = self.queue.flush();
        true
    }

    fn pump(&mut self, state: &mut WState) {
        let _ = self.queue.dispatch_pending(state);
        if let Some(guard) = self.queue.prepare_read() {
            let fd = {
                use std::os::unix::io::{AsFd, AsRawFd};
                self.conn.as_fd().as_raw_fd()
            };
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let r = unsafe { libc::poll(&mut pfd, 1, 5) };
            if r > 0 {
                let _ = guard.read();
            }
        }
        let _ = self.queue.dispatch_pending(state);
    }
}

fn run(rx: Receiver<Cmd>, tx: Sender<WitnessEvent>) {
    let mut session: Option<Session> = None;
    let mut state: Option<WState> = None;
    let mut want_shown = false;
    let mut panel_open = false;
    let mut osk_rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };
    let mut extent = (0u32, 0u32);
    let mut replays: Vec<(f64, f64, Sender<bool>)> = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(cmd) => apply_cmd(cmd, &mut want_shown, &mut panel_open, &mut osk_rect, &mut extent, &mut replays),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(cmd) = rx.try_recv() {
            apply_cmd(cmd, &mut want_shown, &mut panel_open, &mut osk_rect, &mut extent, &mut replays);
        }

        let should_map = want_shown && !panel_open;
        if should_map && session.is_none() {
            match Session::connect(tx.clone()) {
                Some((s, st)) => {
                    session = Some(s);
                    state = Some(st);
                    AVAILABLE.store(true, Ordering::Relaxed);
                    eprintln!("tongs: witness: session connected");
                }
                None => {
                    AVAILABLE.store(false, Ordering::Relaxed);
                    eprintln!(
                        "tongs: witness: cannot bind compositor globals; \
                         position routing degraded"
                    );
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
        // Replays owed to the daemon are answered even when
        // unmapped (with false), so its caller never hangs.
        if !replays.is_empty() {
            let owed = std::mem::take(&mut replays);
            for (x, y, reply) in owed {
                let ok = match (&mut session, &mut state) {
                    (Some(s), Some(st)) if s.mapped => s.replay_click(st, x, y, extent),
                    _ => false,
                };
                let _ = reply.send(ok);
            }
        }
        if let (Some(s), Some(st)) = (&mut session, &mut state) {
            // A rect change mid-show (the Move dock toggle)
            // re-maps: the input region is the complement of
            // the OSK rectangle, so a stale region would cover
            // the wrong strip.
            if s.mapped && s.mapped_rect.is_some() && should_map {
                let cur = s.mapped_rect.unwrap();
                if (cur.x - osk_rect.x).abs() > 0.5
                    || (cur.y - osk_rect.y).abs() > 0.5
                    || (cur.w - osk_rect.w).abs() > 0.5
                    || (cur.h - osk_rect.h).abs() > 0.5
                {
                    s.unmap(st);
                }
            }
            if should_map && !s.mapped {
                if !s.map(st, osk_rect, extent) {
                    eprintln!("tongs: witness: map failed; dropping session");
                    session = None;
                    state = None;
                    continue;
                }
            } else if !should_map && s.mapped {
                s.unmap(st);
            }
            if st.closed {
                eprintln!("tongs: witness: compositor closed the surface; dropping session");
                session = None;
                state = None;
                continue;
            }
            s.pump(st);
            // A press the witness received: replay it into the
            // window, then report it to the model.
            if let Some((x, y, kind)) = st.pending.take() {
                if s.replay_click(st, x, y, extent) {
                    match kind {
                        PendingKind::LeftPress => {
                            let _ = st.tx.send(WitnessEvent::Pressed(x, y));
                        }
                        PendingKind::TouchTap => {
                            let _ = st.tx.send(WitnessEvent::TouchTap(x, y));
                        }
                        PendingKind::OtherPress => {}
                    }
                }
            }
        }
    }
}

fn apply_cmd(
    cmd: Cmd,
    want_shown: &mut bool,
    panel_open: &mut bool,
    osk_rect: &mut Rect,
    extent: &mut (u32, u32),
    replays: &mut Vec<(f64, f64, Sender<bool>)>,
) {
    match cmd {
        Cmd::Show { rect, extent: e } => {
            *want_shown = true;
            *osk_rect = rect;
            *extent = e;
        }
        Cmd::Hide => {
            *want_shown = false;
        }
        Cmd::SetPanelOpen(open) => {
            *panel_open = open;
        }
        Cmd::ReplayClick { x, y, reply } => {
            replays.push((x, y, reply));
        }
    }
}
