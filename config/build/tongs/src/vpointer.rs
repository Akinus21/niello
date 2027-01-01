//! Pointer actuator for OSK step mode (spec 6.7.6 fallback,
//! built Dec 28, 2026 after the ydotool spike failed).
//!
//! Step mode needs absolute pointer placement plus click.
//! ydotool cannot provide it on this device: ydotoold's virtual
//! device exposes no absolute axes at all (its sysfs
//! capabilities/abs is 0), so `ydotool mousemove --absolute`
//! events are discarded by the kernel and the pointer never
//! moves (see osk-build-notes.md). The fallback the spec named
//! is a wlr-virtual-pointer client: this module owns a dedicated
//! thread with a Wayland connection, creates one virtual
//! pointer, and serves move/click commands from the daemon.
//! motion_absolute takes coordinates within an explicit extent
//! (the output's logical size), so placement is exact and
//! acceleration-free by construction. Since Dec 31, 2026 it
//! also serves scroll frames (axis events) for the shell
//! profile's left-stick scrolling (scroll.rs): the OSK is the
//! actuator's first consumer, not its only one.
//!
//! The public functions are fire-and-forget except probe(),
//! which the OSK show path uses to decide whether step mode may
//! engage for that show (spec 6.7.4): if the virtual pointer
//! cannot be created or the connection is dead, the probe fails
//! and the OSK stays a free-pointer keyboard for that show.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

const BTN_LEFT: u32 = 0x110;

enum Cmd {
    Probe {
        extent: (u32, u32),
        reply: Sender<bool>,
    },
    MoveTo {
        extent: (u32, u32),
        x: f64,
        y: f64,
    },
    Click,
    Scroll {
        dx: f64,
        dy: f64,
    },
    ScrollStop,
}

pub struct Actuator {
    tx: Sender<Cmd>,
}

static ACTUATOR: OnceLock<Actuator> = OnceLock::new();

fn actuator() -> &'static Actuator {
    ACTUATOR.get_or_init(|| {
        let (tx, rx) = channel::<Cmd>();
        std::thread::Builder::new()
            .name("tongs-vpointer".into())
            .spawn(move || run(rx))
            .expect("spawn vpointer thread");
        Actuator { tx }
    })
}

/// Can the actuator place the pointer right now? Connects (or
/// reconnects) and round-trips; the OSK show path calls this
/// before swapping to the osk profile.
pub fn probe(extent: (u32, u32)) -> bool {
    let (reply, rx) = channel();
    if actuator().tx.send(Cmd::Probe { extent, reply }).is_err() {
        return false;
    }
    rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
}

/// Hop the pointer to an absolute logical position on the
/// output with the given logical extent.
pub fn move_to(extent: (u32, u32), x: f64, y: f64) {
    let _ = actuator().tx.send(Cmd::MoveTo { extent, x, y });
}

/// Left-click at the resting pointer position.
pub fn click() {
    let _ = actuator().tx.send(Cmd::Click);
}

/// One frame of smooth scroll at the resting pointer
/// position (stick scroll, scroll.rs): dx/dy are wl_pointer
/// axis deltas (positive dy scrolls down, positive dx
/// right), emitted as a continuous-source burst frame.
pub fn scroll(dx: f64, dy: f64) {
    let _ = actuator().tx.send(Cmd::Scroll { dx, dy });
}

/// End a scroll burst (axis_stop on both axes), so clients
/// close out kinetic / smoothed scrolling cleanly.
pub fn scroll_stop() {
    let _ = actuator().tx.send(Cmd::ScrollStop);
}

// ── Actuator thread ─────────────────────────────────────────────

struct VpState;

impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry,
    wayland_client::globals::GlobalListContents> for VpState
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

impl Dispatch<WlSeat, ()> for VpState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wayland_client::protocol::wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(VpState: ignore ZwlrVirtualPointerManagerV1);
wayland_client::delegate_noop!(VpState: ignore ZwlrVirtualPointerV1);

struct Session {
    _conn: Connection,
    queue: wayland_client::EventQueue<VpState>,
    state: VpState,
    pointer: ZwlrVirtualPointerV1,
    started: Instant,
}

impl Session {
    fn connect() -> Option<Session> {
        let conn = Connection::connect_to_env().ok()?;
        let (globals, mut queue) =
            wayland_client::globals::registry_queue_init::<VpState>(&conn).ok()?;
        let qh = queue.handle();
        let seat: WlSeat = globals.bind(&qh, 1..=9, ()).ok()?;
        let manager: ZwlrVirtualPointerManagerV1 =
            globals.bind(&qh, 1..=2, ()).ok()?;
        let pointer = manager.create_virtual_pointer(Some(&seat), &qh, ());
        let mut state = VpState;
        queue.roundtrip(&mut state).ok()?;
        Some(Session {
            _conn: conn,
            queue,
            state,
            pointer,
            started: Instant::now(),
        })
    }

    fn now_ms(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn flush(&mut self) -> bool {
        self.queue.flush().is_ok() && self.queue.dispatch_pending(&mut self.state).is_ok()
    }

    fn move_to(&mut self, extent: (u32, u32), x: f64, y: f64) -> bool {
        let (ex, ey) = extent;
        if ex == 0 || ey == 0 {
            return false;
        }
        let xi = x.round().clamp(0.0, ex.saturating_sub(1) as f64) as u32;
        let yi = y.round().clamp(0.0, ey.saturating_sub(1) as f64) as u32;
        self.pointer
            .motion_absolute(self.now_ms(), xi, yi, ex, ey);
        self.pointer.frame();
        self.flush()
    }

    fn click(&mut self) -> bool {
        use wayland_client::protocol::wl_pointer::ButtonState;
        self.pointer.button(self.now_ms(), BTN_LEFT, ButtonState::Pressed);
        self.pointer.frame();
        if !self.flush() {
            return false;
        }
        self.pointer
            .button(self.now_ms(), BTN_LEFT, ButtonState::Released);
        self.pointer.frame();
        self.flush()
    }

    fn scroll(&mut self, dx: f64, dy: f64) -> bool {
        use wayland_client::protocol::wl_pointer::{Axis, AxisSource};
        let t = self.now_ms();
        self.pointer.axis_source(AxisSource::Continuous);
        if dy != 0.0 {
            self.pointer.axis(t, Axis::VerticalScroll, dy);
        }
        if dx != 0.0 {
            self.pointer.axis(t, Axis::HorizontalScroll, dx);
        }
        self.pointer.frame();
        self.flush()
    }

    fn scroll_stop(&mut self) -> bool {
        use wayland_client::protocol::wl_pointer::Axis;
        let t = self.now_ms();
        self.pointer.axis_stop(t, Axis::VerticalScroll);
        self.pointer.axis_stop(t, Axis::HorizontalScroll);
        self.pointer.frame();
        self.flush()
    }

    fn roundtrip(&mut self) -> bool {
        self.queue.roundtrip(&mut self.state).is_ok()
    }
}

fn run(rx: Receiver<Cmd>) {
    let mut session: Option<Session> = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Probe { extent: _, reply } => {
                if session.is_none() {
                    session = Session::connect();
                    if session.is_some() {
                        eprintln!("tongs: vpointer: virtual pointer created");
                    } else {
                        eprintln!("tongs: vpointer: cannot create virtual pointer");
                    }
                }
                let ok = match &mut session {
                    Some(s) => s.roundtrip(),
                    None => false,
                };
                if !ok {
                    session = None;
                }
                let _ = reply.send(ok);
            }
            Cmd::MoveTo { extent, x, y } => {
                if session.is_none() {
                    session = Session::connect();
                }
                let ok = match &mut session {
                    Some(s) => s.move_to(extent, x, y),
                    None => false,
                };
                if !ok {
                    session = None;
                }
            }
            Cmd::Click => {
                let ok = match &mut session {
                    Some(s) => s.click(),
                    None => false,
                };
                if !ok {
                    session = None;
                }
            }
            Cmd::Scroll { dx, dy } => {
                if session.is_none() {
                    session = Session::connect();
                }
                let ok = match &mut session {
                    Some(s) => s.scroll(dx, dy),
                    None => false,
                };
                if !ok {
                    session = None;
                }
            }
            Cmd::ScrollStop => {
                // No live session means no burst was ever
                // delivered; a stop would be meaningless.
                if let Some(s) = &mut session {
                    if !s.scroll_stop() {
                        session = None;
                    }
                }
            }
        }
    }
}
