//! Daemon side of the own keyboard surface (tongs-osk,
//! replication spec Phase 3). The daemon owns a Unix socket
//! in the runtime dir; the surface connects to it, announces
//! `ready`, streams `hover x y` / `tap x y` lines
//! (surface-local logical coordinates), and renders whatever
//! the daemon's `state ...` lines describe. The daemon stays
//! the brain: the surface is pixels and pointer reports.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Mutex;

static CONN: Mutex<Option<UnixStream>> = Mutex::new(None);
static CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);

pub fn socket_path() -> PathBuf {
    let rt = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    rt.join("tongs-osk.sock")
}

/// Where the tongs-osk binary lives: next to the running
/// daemon executable first (the userspace override installs
/// them side by side), then on PATH.
pub fn surface_binary() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("tongs-osk");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join("tongs-osk");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn connected() -> bool {
    CONN.lock().map(|c| c.is_some()).unwrap_or(false)
}

/// Start the listener (once) and forward surface lines to
/// the daemon's channel. Call at daemon startup when the
/// own surface is enabled.
pub fn init(tx: Sender<String>) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(move || {
        let path = socket_path();
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("tongs: oskown: cannot bind {}: {e}", path.display());
                return;
            }
        };
        std::thread::Builder::new()
            .name("tongs-oskown-accept".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    eprintln!("tongs: oskown: surface connected");
                    if let Ok(clone) = stream.try_clone() {
                        if let Ok(mut c) = CONN.lock() {
                            *c = Some(clone);
                        }
                    }
                    let tx = tx.clone();
                    let reader = BufReader::new(stream);
                    std::thread::Builder::new()
                        .name("tongs-oskown-read".into())
                        .spawn(move || {
                            for line in reader.lines() {
                                let Ok(line) = line else { break };
                                if tx.send(line).is_err() {
                                    break;
                                }
                            }
                            eprintln!("tongs: oskown: surface disconnected");
                            if let Ok(mut c) = CONN.lock() {
                                *c = None;
                            }
                        })
                        .ok();
                }
            })
            .ok();
    });
}

/// Make sure a surface process exists. Spawns tongs-osk if
/// it is not connected and no live child is tracked; the
/// surface connects back to the listener on its own.
pub fn ensure_started() {
    if connected() {
        return;
    }
    if let Ok(mut child) = CHILD.lock() {
        if let Some(c) = child.as_mut() {
            if matches!(c.try_wait(), Ok(None)) {
                return; // still running (connecting)
            }
        }
        let Some(bin) = surface_binary() else {
            eprintln!("tongs: oskown: tongs-osk binary not found; own surface unavailable");
            *child = None;
            return;
        };
        match std::process::Command::new(&bin).spawn() {
            Ok(c) => {
                eprintln!("tongs: oskown: spawned {}", bin.display());
                *child = Some(c);
            }
            Err(e) => {
                eprintln!("tongs: oskown: spawn {} failed: {e}", bin.display());
                *child = None;
            }
        }
    }
}

/// Send one state line to the surface (best-effort; a dead
/// connection clears itself and the next ensure_started
/// respawns).
pub fn send_state(line: &str) {
    if let Ok(mut c) = CONN.lock() {
        if let Some(s) = c.as_mut() {
            if s.write_all(line.as_bytes()).is_err()
                || s.write_all(b"\n").is_err()
                || s.flush().is_err()
            {
                *c = None;
            }
        }
    }
}
