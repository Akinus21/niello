//! niri IPC client (spec Section 6.4 item 2).
//!
//! niri exposes a JSON IPC socket at $NIRI_SOCKET. Requests are one
//! JSON object per line; the event stream is a long-lived request
//! that emits one JSON event per line. Tongs uses the raw socket
//! instead of shelling to `niri msg` so the event stream and the
//! action calls share one implementation.

use serde::Deserialize;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use crate::classify::WindowInfo;

pub fn socket_path() -> Option<PathBuf> {
    std::env::var_os("NIRI_SOCKET").map(PathBuf::from)
}

#[derive(Debug, Clone, Deserialize)]
pub struct NiriWindow {
    pub id: u64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<u64>,
    #[serde(default)]
    pub is_focused: bool,
    #[serde(default)]
    pub layout: serde_json::Value,
}

impl NiriWindow {
    pub fn to_window_info(&self, workspace_name: &str) -> WindowInfo {
        WindowInfo {
            id: self.id,
            app_id: self.app_id.clone().unwrap_or_default(),
            title: self.title.clone().unwrap_or_default(),
            workspace: workspace_name.to_string(),
            is_fullscreen: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct NiriWorkspace {
    pub id: u64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
}

#[derive(Debug, Clone)]
pub enum NiriEvent {
    WindowsChanged(Vec<NiriWindow>),
    WorkspacesChanged(Vec<NiriWorkspace>),
    WindowFocusChanged(Option<u64>),
    WindowClosed(u64),
    Other(String),
}

/// Parse one line of the niri event stream. Unknown events are kept
/// as Other so a niri upgrade never breaks the daemon loop.
pub fn parse_event(line: &str) -> anyhow::Result<NiriEvent> {
    let v: serde_json::Value = serde_json::from_str(line)?;
    let obj = match v.as_object() {
        Some(o) => o,
        None => return Ok(NiriEvent::Other(line.to_string())),
    };
    if let Some(w) = obj.get("WindowsChanged") {
        let wins: Vec<NiriWindow> =
            serde_json::from_value(w.get("windows").cloned().unwrap_or_default())?;
        return Ok(NiriEvent::WindowsChanged(wins));
    }
    if let Some(w) = obj.get("WorkspacesChanged") {
        let ws: Vec<NiriWorkspace> =
            serde_json::from_value(w.get("workspaces").cloned().unwrap_or_default())?;
        return Ok(NiriEvent::WorkspacesChanged(ws));
    }
    if let Some(f) = obj.get("WindowFocusChanged") {
        let id = f.get("id").and_then(|i| i.as_u64());
        return Ok(NiriEvent::WindowFocusChanged(id));
    }
    if let Some(c) = obj.get("WindowClosed") {
        let id = c.get("id").and_then(|i| i.as_u64()).unwrap_or(0);
        return Ok(NiriEvent::WindowClosed(id));
    }
    Ok(NiriEvent::Other(line.to_string()))
}

pub struct NiriClient {
    path: PathBuf,
}

impl NiriClient {
    pub fn from_env() -> anyhow::Result<Self> {
        let path = socket_path()
            .ok_or_else(|| anyhow::anyhow!("NIRI_SOCKET is not set; Tongs must run in the niri session"))?;
        Ok(NiriClient { path })
    }

    fn request(&self, json: &str) -> anyhow::Result<String> {
        let mut stream = UnixStream::connect(&self.path)?;
        stream.write_all(json.as_bytes())?;
        stream.write_all(b"\n")?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        Ok(line)
    }

    /// Issue a niri action, e.g. action("FocusColumnLeft", None).
    /// Actions are sent as {"Action":{"<Name>":{...}}} per niri IPC.
    pub fn action(&self, name: &str, args: Option<serde_json::Value>) -> anyhow::Result<()> {
        let body = match args {
            Some(a) => serde_json::json!({"Action": {name: a}}),
            None => serde_json::json!({"Action": {name: {}}}),
        };
        let reply = self.request(&body.to_string())?;
        if reply.contains("\"Err\"") {
            anyhow::bail!("niri action {name} failed: {reply}");
        }
        Ok(())
    }

    pub fn focus_column_left(&self) -> anyhow::Result<()> {
        self.action("FocusColumnLeft", None)
    }
    pub fn focus_column_right(&self) -> anyhow::Result<()> {
        self.action("FocusColumnRight", None)
    }
    pub fn close_window(&self, id: Option<u64>) -> anyhow::Result<()> {
        self.action("CloseWindow", Some(serde_json::json!({"id": id})))
    }
    pub fn fullscreen_window(&self, id: Option<u64>) -> anyhow::Result<()> {
        self.action("FullscreenWindow", Some(serde_json::json!({"id": id})))
    }
    pub fn focus_window(&self, id: u64) -> anyhow::Result<()> {
        self.action("FocusWindow", Some(serde_json::json!({"id": id})))
    }
    pub fn focus_workspace(&self, name: &str) -> anyhow::Result<()> {
        self.action(
            "FocusWorkspace",
            Some(serde_json::json!({"reference": {"Name": name}})),
        )
    }
    pub fn toggle_overview(&self) -> anyhow::Result<()> {
        self.action("ToggleOverview", None)
    }
    pub fn screenshot(&self) -> anyhow::Result<()> {
        self.action("Screenshot", None)
    }

    /// Set the focused output's refresh mode, e.g. "1920x1080@120.000".
    /// Spec 9.3: refresh presets go through niri.
    pub fn set_output_mode(&self, output: &str, mode: &str) -> anyhow::Result<()> {
        let body = serde_json::json!({
            "Output": {"name": output, "action": {"Mode": {"mode": mode}}}
        });
        let reply = self.request(&body.to_string())?;
        if reply.contains("\"Err\"") {
            anyhow::bail!("niri output mode set failed: {reply}");
        }
        Ok(())
    }

    /// Open the event stream; returns a buffered reader yielding one
    /// event JSON object per line.
    pub fn event_stream(&self) -> anyhow::Result<BufReader<UnixStream>> {
        let mut stream = UnixStream::connect(&self.path)?;
        stream.write_all(b"\"EventStream\"\n")?;
        Ok(BufReader::new(stream))
    }
}

/// Focus history (spec 6.4 item 4): remembers focus order so closing
/// a window can return focus to the last-focused window rather than
/// an adjacent column when stock niri differs from spec 5.6.
#[derive(Debug, Default)]
pub struct FocusHistory {
    stack: Vec<u64>,
}

impl FocusHistory {
    pub fn record_focus(&mut self, id: u64) {
        self.stack.retain(|&x| x != id);
        self.stack.push(id);
    }

    pub fn forget(&mut self, id: u64) {
        self.stack.retain(|&x| x != id);
    }

    /// The window to refocus when `closed` goes away: the most
    /// recently focused window that is not the closed one.
    pub fn refocus_target(&self, closed: u64) -> Option<u64> {
        self.stack.iter().rev().find(|&&x| x != closed).copied()
    }

    pub fn current(&self) -> Option<u64> {
        self.stack.last().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_focus_and_close_events() {
        match parse_event(r#"{"WindowFocusChanged":{"id":42}}"#).unwrap() {
            NiriEvent::WindowFocusChanged(Some(42)) => {}
            other => panic!("wrong event: {other:?}"),
        }
        match parse_event(r#"{"WindowClosed":{"id":7}}"#).unwrap() {
            NiriEvent::WindowClosed(7) => {}
            other => panic!("wrong event: {other:?}"),
        }
        match parse_event(r#"{"KeyboardLayoutChanged":{"idx":0}}"#).unwrap() {
            NiriEvent::Other(_) => {}
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn parses_windows_changed() {
        let line = r#"{"WindowsChanged":{"windows":[{"id":1,"title":"Iron","app_id":"org.blueak.iron","workspace_id":2,"is_focused":true}]}}"#;
        match parse_event(line).unwrap() {
            NiriEvent::WindowsChanged(w) => {
                assert_eq!(w.len(), 1);
                assert_eq!(w[0].app_id.as_deref(), Some("org.blueak.iron"));
            }
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn focus_history_returns_last_focused_not_adjacent() {
        let mut h = FocusHistory::default();
        h.record_focus(1);
        h.record_focus(2);
        h.record_focus(3);
        assert_eq!(h.refocus_target(3), Some(2));
        h.forget(2);
        assert_eq!(h.refocus_target(3), Some(1));
        assert_eq!(h.current(), Some(3));
    }
}
