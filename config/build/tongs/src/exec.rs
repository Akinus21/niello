//! Executing one catalogue action (vocabulary audit item
//! 6): the single implementation behind the daemon's
//! bind-action path and the `tongs action <spec>` verb the
//! chord transport's niri binds spawn. Niri actions go over
//! the IPC socket with the entry's complete argument
//! object; Noctalia commands shell to `noctalia msg` with
//! the entry's argv — the same two mechanisms the daemon
//! has always used, now shared so a chord-fired action and
//! a daemon-fired action cannot drift apart.

use anyhow::{Context, Result};

use crate::actions::{ActionEntry, Exec};
use crate::niri::NiriClient;

pub fn execute(entry: &ActionEntry) -> Result<()> {
    match entry.exec {
        Exec::Niri { action, args } => {
            let parsed: serde_json::Value =
                serde_json::from_str(args).context("bad args json in catalogue entry")?;
            let niri = NiriClient::from_env()?;
            niri.action(action, Some(parsed))?;
        }
        Exec::Msg { argv } => {
            let status = std::process::Command::new("noctalia")
                .arg("msg")
                .args(argv)
                .status()
                .context("spawning noctalia msg")?;
            if !status.success() {
                anyhow::bail!("noctalia msg {argv:?} exited with {status}");
            }
        }
    }
    Ok(())
}
