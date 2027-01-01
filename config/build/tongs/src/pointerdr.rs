//! Dead reckoning inside the OSK rectangle (Steam-OSK
//! replication spec 3.3, source S2). The witness (witness.rs)
//! is blind while the pointer is over the keyboard — wvkbd
//! holds pointer focus there — so for that bounded region
//! Tongs integrates the InputPlumber virtual mouse's evdev
//! deltas: open the "InputPlumber Mouse" node read-only and
//! forward REL_X/REL_Y sums (one per SYN_REPORT) to the OSK
//! model, which integrates them from the last witness- or
//! hop-synced position and clamps to the rectangle. Drift
//! therefore accumulates only within one continuous
//! in-keyboard excursion and is re-synced at every boundary
//! crossing and every model hop.
//!
//! Probe-gated, like the virtual pointer (spec 6.7.4): if the
//! node cannot be opened — on the Dec 31, 2026 Ally it is
//! root:input 0660 and the daemon's user is not in `input`
//! until the packaged unit grants it — the source reports
//! unavailable, the daemon journals it once, and in-rect
//! routing degrades to the model's cell (spec 3.12) instead
//! of failing. Whether libinput's transform of the virtual
//! device is the flat 1:1 the integrator assumes is a
//! device-proof item, not an assumption baked in anywhere
//! else: the model's follow rule consumes the integrated
//! position, and every witness crossing corrects it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

static AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Is the dead-reckoning source live (node opened and being
/// read)? Probed at spawn; the model treats Drift positions
/// as routing-grade only while this holds.
pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

/// The evdev node of InputPlumber's virtual mouse, found by
/// its kernel device name (the event number is not stable
/// across boots and target configurations).
pub fn find_mouse_node() -> Option<PathBuf> {
    find_node_by_name("InputPlumber Mouse")
}

fn find_node_by_name(want: &str) -> Option<PathBuf> {
    let dir = std::fs::read_dir("/sys/class/input").ok()?;
    for entry in dir.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("event") {
            continue;
        }
        let dev_name = std::fs::read_to_string(entry.path().join("device/name")).ok()?;
        if dev_name.trim() == want {
            return Some(PathBuf::from(format!("/dev/input/{name}")));
        }
    }
    None
}

/// Accumulates REL_X/REL_Y from a raw evdev byte stream and
/// emits the summed delta at each SYN_REPORT. Split out from
/// the reader thread so the framing is unit-testable.
#[derive(Default)]
pub struct DeltaReader {
    carry: Vec<u8>,
    dx: i32,
    dy: i32,
}

const EV_SYN: u16 = 0x00;
const EV_REL: u16 = 0x02;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const SYN_REPORT: u16 = 0x00;

impl DeltaReader {
    /// Feed raw bytes; returns the (dx, dy) sums completed by
    /// any SYN_REPORT in this chunk, in order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<(f64, f64)> {
        self.carry.extend_from_slice(bytes);
        let mut out = Vec::new();
        // input_event on this platform (x86_64/aarch64 Linux):
        // {i64 sec, i64 usec, u16 type, u16 code, i32 value}.
        while self.carry.len() >= 24 {
            let ev: Vec<u8> = self.carry.drain(..24).collect();
            let ty = u16::from_ne_bytes([ev[16], ev[17]]);
            let code = u16::from_ne_bytes([ev[18], ev[19]]);
            let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
            match (ty, code) {
                (EV_REL, REL_X) => self.dx += value,
                (EV_REL, REL_Y) => self.dy += value,
                (EV_SYN, SYN_REPORT) => {
                    if self.dx != 0 || self.dy != 0 {
                        out.push((self.dx as f64, self.dy as f64));
                        self.dx = 0;
                        self.dy = 0;
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// Spawn the reader thread. Returns immediately; check
/// [`available`] for the probe result (the thread sets it
/// once the node is open, and clears it if the node goes
/// away). Deltas go to `tx` as (dx, dy) per SYN_REPORT.
pub fn spawn(tx: Sender<(f64, f64)>) {
    let spawned = std::thread::Builder::new()
        .name("tongs-pointerdr".into())
        .spawn(move || run(tx));
    if let Err(e) = spawned {
        eprintln!("tongs: pointerdr: cannot spawn thread: {e}");
    }
}

fn run(tx: Sender<(f64, f64)>) {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;
    let Some(node) = find_mouse_node() else {
        eprintln!("tongs: pointerdr: no InputPlumber Mouse evdev node; dead reckoning off");
        return;
    };
    let mut file = match std::fs::File::open(&node) {
        Ok(f) => f,
        Err(e) => {
            eprintln!(
                "tongs: pointerdr: cannot open {} ({e}); dead reckoning off \
                 (in-rect routing degrades to the cell)",
                node.display()
            );
            return;
        }
    };
    unsafe {
        let flags = libc::fcntl(file.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    AVAILABLE.store(true, Ordering::Relaxed);
    eprintln!(
        "tongs: pointerdr: reading {} for in-rect dead reckoning",
        node.display()
    );
    let mut reader = DeltaReader::default();
    let mut buf = [0u8; 24 * 64];
    loop {
        match file.read(&mut buf) {
            Ok(0) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Ok(n) => {
                for d in reader.feed(&buf[..n]) {
                    if tx.send(d).is_err() {
                        return;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => {
                eprintln!("tongs: pointerdr: read failed ({e}); dead reckoning off");
                AVAILABLE.store(false, Ordering::Relaxed);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(ty: u16, code: u16, value: i32) -> [u8; 24] {
        let mut b = [0u8; 24];
        b[16..18].copy_from_slice(&ty.to_ne_bytes());
        b[18..20].copy_from_slice(&code.to_ne_bytes());
        b[20..24].copy_from_slice(&value.to_ne_bytes());
        b
    }

    #[test]
    fn deltas_sum_until_syn() {
        let mut r = DeltaReader::default();
        let mut stream = Vec::new();
        stream.extend(ev(EV_REL, REL_X, 5));
        stream.extend(ev(EV_REL, REL_Y, -3));
        stream.extend(ev(EV_REL, REL_X, 2));
        assert!(r.feed(&stream).is_empty(), "no SYN yet, no emission");
        let out = r.feed(&ev(EV_SYN, SYN_REPORT, 0));
        assert_eq!(out, vec![(7.0, -3.0)]);
        // An empty SYN emits nothing.
        assert!(r.feed(&ev(EV_SYN, SYN_REPORT, 0)).is_empty());
    }

    #[test]
    fn partial_frames_carry_over() {
        let mut r = DeltaReader::default();
        let mut stream = Vec::new();
        stream.extend(ev(EV_REL, REL_X, 4));
        stream.extend(ev(EV_SYN, SYN_REPORT, 0));
        let (a, b) = stream.split_at(10);
        assert!(r.feed(a).is_empty());
        assert_eq!(r.feed(b), vec![(4.0, 0.0)]);
    }

    #[test]
    fn buttons_and_wheels_are_ignored() {
        let mut r = DeltaReader::default();
        let mut stream = Vec::new();
        stream.extend(ev(0x01, 0x110, 1)); // EV_KEY BTN_LEFT
        stream.extend(ev(EV_REL, 0x08, -1)); // REL_WHEEL
        stream.extend(ev(EV_SYN, SYN_REPORT, 0));
        assert!(r.feed(&stream).is_empty());
    }
}
