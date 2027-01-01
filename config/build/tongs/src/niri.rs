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
    if let Some(p) = std::env::var_os("NIRI_SOCKET") {
        return Some(PathBuf::from(p));
    }
    // Fallback for shells that did not inherit the session
    // environment (SSH, cron): the socket lives in the runtime
    // dir as niri.<...>.sock. Newest wins when stale sockets from
    // earlier sessions linger.
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            let uid = std::fs::read_to_string("/proc/self/status")
                .ok()?
                .lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .map(|u| u.to_string())?;
            Some(PathBuf::from(format!("/run/user/{uid}")))
        })?;
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for e in std::fs::read_dir(&runtime).ok()?.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("niri.") && name.ends_with(".sock") {
            let mtime = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            candidates.push((mtime, e.path()));
        }
    }
    candidates.sort_by_key(|(t, _)| *t);
    candidates.pop().map(|(_, p)| p)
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

/// Parse a `"Windows"` request reply: `{"Ok":{"Windows":[…]}}`.
pub fn parse_windows_reply(reply: &str) -> anyhow::Result<Vec<NiriWindow>> {
    let v: serde_json::Value = serde_json::from_str(reply.trim())?;
    if let Some(e) = v.get("Err") {
        anyhow::bail!("niri Windows query failed: {e}");
    }
    let arr = v
        .get("Ok")
        .and_then(|o| o.get("Windows"))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("unexpected niri Windows reply: {reply}"))?;
    Ok(serde_json::from_value(arr)?)
}

/// Parse a `"Workspaces"` request reply:
/// `{"Ok":{"Workspaces":[…]}}`.
pub fn parse_workspaces_reply(reply: &str) -> anyhow::Result<Vec<NiriWorkspace>> {
    let v: serde_json::Value = serde_json::from_str(reply.trim())?;
    if let Some(e) = v.get("Err") {
        anyhow::bail!("niri Workspaces query failed: {e}");
    }
    let arr = v
        .get("Ok")
        .and_then(|o| o.get("Workspaces"))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("unexpected niri Workspaces reply: {reply}"))?;
    Ok(serde_json::from_value(arr)?)
}

/// Parse a `"FocusedWindow"` request reply:
/// `{"Ok":{"FocusedWindow":{…}}}` or a null FocusedWindow when
/// nothing holds focus.
pub fn parse_focused_window_reply(reply: &str) -> anyhow::Result<Option<NiriWindow>> {
    let v: serde_json::Value = serde_json::from_str(reply.trim())?;
    if let Some(e) = v.get("Err") {
        anyhow::bail!("niri FocusedWindow query failed: {e}");
    }
    let fw = v
        .get("Ok")
        .and_then(|o| o.get("FocusedWindow"))
        .ok_or_else(|| anyhow::anyhow!("unexpected niri FocusedWindow reply: {reply}"))?;
    if fw.is_null() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_value(fw.clone())?))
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

    /// Query the Outputs reply: the map of output name to its
    /// modes / current mode, as niri reports it.
    pub fn outputs(&self) -> anyhow::Result<serde_json::Value> {
        let reply = self.request("\"Outputs\"")?;
        let v: serde_json::Value = serde_json::from_str(reply.trim())?;
        if let Some(e) = v.get("Err") {
            anyhow::bail!("niri Outputs query failed: {e}");
        }
        v.get("Ok")
            .and_then(|o| o.get("Outputs"))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unexpected niri Outputs reply: {reply}"))
    }

    /// Query the current window list — the same payload the
    /// event stream's WindowsChanged carries. The daemon's
    /// reconcile pass rebuilds its window map from this query:
    /// the stream is best-effort in practice (it has gone
    /// silently stale in the field more than once), so the map
    /// cannot be trusted to be complete on stream data alone.
    pub fn windows(&self) -> anyhow::Result<Vec<NiriWindow>> {
        let reply = self.request("\"Windows\"")?;
        parse_windows_reply(&reply)
    }

    /// Query the current workspace list (the WorkspacesChanged
    /// payload), for the same reconcile pass.
    pub fn workspaces(&self) -> anyhow::Result<Vec<NiriWorkspace>> {
        let reply = self.request("\"Workspaces\"")?;
        parse_workspaces_reply(&reply)
    }

    /// Query the currently focused window, if any. This is the
    /// authoritative focus the reconcile pass compares the
    /// stream-tracked focus against.
    pub fn focused_window(&self) -> anyhow::Result<Option<NiriWindow>> {
        let reply = self.request("\"FocusedWindow\"")?;
        parse_focused_window_reply(&reply)
    }

    /// Set an output's mode to a specific advertised mode.
    /// Spec 9.3: refresh presets go through niri.
    ///
    /// The request shape is the one niri 26.04's own CLI sends
    /// (captured on the wire): the field is "output", not "name",
    /// and the mode is a Specific {width, height, refresh}
    /// object, not a "1920x1080@120.000" string — the old shape
    /// was rejected with "error parsing request". The refresh
    /// must be an advertised mode's exact rate (59.999, not
    /// 60.0): with a merely-close rate niri replies
    /// OutputConfigChanged=Applied but silently keeps the
    /// current mode, so callers pass the rate from the Outputs
    /// reply (millihertz / 1000.0) and verify by re-querying.
    pub fn set_output_mode(
        &self,
        output: &str,
        width: u64,
        height: u64,
        refresh_hz: f64,
    ) -> anyhow::Result<()> {
        let body = serde_json::json!({
            "Output": {"output": output, "action": {"Mode": {"mode": {"Specific": {
                "width": width, "height": height, "refresh": refresh_hz
            }}}}}
        });
        let reply = self.request(&body.to_string())?;
        if reply.contains("\"Err\"") {
            anyhow::bail!("niri output mode set failed: {reply}");
        }
        Ok(())
    }

    /// Set an output's variable refresh rate mode (spec 9.3).
    ///
    /// The request shape is niri-ipc 26.04's: the Vrr variant
    /// wraps a VrrToSet struct under its own "vrr" key (the
    /// flatten in the crate is clap-only, not serde), and
    /// VrrToSet requires BOTH fields — {"vrr": bool,
    /// "on_demand": bool}. Verified on the wire against the
    /// pinned niri 26.04 on the Ally, Dec 28, 2026: the nested
    /// shape returns OutputConfigChanged=Applied; the flattened
    /// and single-field shapes return "error parsing request".
    /// on_demand is always false here: the quick-settings
    /// toggle is a plain on/off (spec 9.3), not the window-rule
    /// mode. Like set_output_mode, "Applied" is not proof;
    /// callers verify via outputs().
    pub fn set_output_vrr(&self, output: &str, enabled: bool) -> anyhow::Result<()> {
        let body = serde_json::json!({
            "Output": {"output": output, "action": {"Vrr": {"vrr": {
                "vrr": enabled, "on_demand": false
            }}}}
        });
        let reply = self.request(&body.to_string())?;
        if reply.contains("\"Err\"") {
            anyhow::bail!("niri output VRR set failed: {reply}");
        }
        Ok(())
    }

    /// Open the event stream; returns a buffered reader yielding one
    /// event JSON object per line. The stream carries a 200 ms
    /// read timeout so the daemon loop gets a periodic tick (the
    /// mode machine's debounce, store-change re-resolution and
    /// the resolution toast all run on it) instead of waking
    /// only when niri happens to emit an event. A timeout error
    /// leaves any partially read line in the caller's buffer:
    /// BufReader moves buffered bytes into the caller's string
    /// as it goes, so keeping the string un-cleared across a
    /// timeout error is lossless.
    pub fn event_stream(&self) -> anyhow::Result<BufReader<UnixStream>> {
        let mut stream = UnixStream::connect(&self.path)?;
        stream.set_read_timeout(Some(std::time::Duration::from_millis(200)))?;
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
    fn parses_query_replies_for_reconcile() {
        let wins = parse_windows_reply(
            r#"{"Ok":{"Windows":[{"id":45,"title":"Iron","app_id":"org.blueak.iron","workspace_id":1,"is_focused":true},{"id":46,"title":"Alacritty","app_id":"Alacritty","workspace_id":1,"is_focused":false}]}}"#,
        )
        .unwrap();
        assert_eq!(wins.len(), 2);
        assert_eq!(wins[0].id, 45);
        assert!(wins[0].is_focused);

        let fw = parse_focused_window_reply(
            r#"{"Ok":{"FocusedWindow":{"id":45,"title":"Iron","app_id":"org.blueak.iron","workspace_id":1,"is_focused":true}}}"#,
        )
        .unwrap();
        assert_eq!(fw.map(|w| w.id), Some(45));

        let none = parse_focused_window_reply(r#"{"Ok":{"FocusedWindow":null}}"#).unwrap();
        assert!(none.is_none());

        assert!(parse_windows_reply(r#"{"Err":"nope"}"#).is_err());
        assert!(parse_focused_window_reply(r#"{"Ok":{}}"#).is_err());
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
