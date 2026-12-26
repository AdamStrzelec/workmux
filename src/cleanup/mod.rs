//! Which processes agents left behind, and how much memory each owner uses.
//!
//! The parts only share the types in this file:
//!
//! - `system` reads the process table (Linux `/proc` for now),
//! - `owners` says which multiplexer pane or service a process belongs to,
//! - `provider` asks external programs about processes of other tools,
//! - `policy` decides, without touching the system, what could be closed.
//!
//! - `history` tells how long a finding has been there,
//! - `close` ends the processes of a finding,
//! - `limit` sums the memory of each window and picks what to close,
//! - `account` reads the memory of the whole account.
//!
//! `workmux cleanup` only reports. Processes are closed by `cleanup close` and,
//! when the global config allows it, by `cleanup auto` and `cleanup limit watch`.

// Only Linux has a process reader so far; elsewhere the rest is unused.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

pub mod account;
pub mod close;
pub mod history;
pub mod limit;
pub mod owners;
pub mod policy;
pub mod provider;
pub mod system;

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use provider::ClaimState;

/// `cleanup` section of the global config. Affects only `workmux cleanup auto`
/// and `workmux cleanup limit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupConfig {
    /// Close what was left behind. When off, it is only written to the log.
    #[serde(default)]
    pub auto_close: bool,
    /// Minutes a process must stay left behind first. Default 10.
    #[serde(default)]
    pub grace_minutes: Option<u64>,
    /// Also treat a dev server as left behind after this many minutes without
    /// connections and without a working agent. Unset means never.
    #[serde(default)]
    pub idle_server_minutes: Option<u64>,
    /// Memory one window may use. Unset means no limit.
    #[serde(default)]
    pub window_limit_gb: Option<NonZeroU64>,
    /// Close the largest command of a window over the limit. When off, it is
    /// only written to the log.
    #[serde(default)]
    pub window_limit_close: bool,
    /// Dev servers the account may run at once. The sidebar shows it next to
    /// their number; nothing is closed because of it.
    #[serde(default)]
    pub max_dev_servers: Option<u32>,
}

impl CleanupConfig {
    pub fn window_limit_bytes(&self) -> Option<u64> {
        self.window_limit_gb
            .map(|gb| gb.get().saturating_mul(1024 * 1024 * 1024))
    }

    /// Seconds a finding must have been seen for, or `None` to leave it alone.
    pub fn wait_secs(&self, verdict: policy::Verdict) -> Option<u64> {
        let minutes = match verdict {
            policy::Verdict::Close => self.grace_minutes.unwrap_or(10),
            policy::Verdict::Idle => self.idle_server_minutes?,
            policy::Verdict::Watch => return None,
        };
        // At least two runs must agree.
        Some(minutes.max(1).saturating_mul(60))
    }
}

/// One process as read from the system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// Start time as reported by the OS. With `pid` it identifies the process
    /// even after the PID is reused.
    pub started: String,
    pub parent: u32,
    /// Short process name.
    pub name: String,
    pub args: Vec<String>,
    /// Whether it runs as the current user. The fields below are read only for
    /// those; other processes are listed so that parents can be looked up.
    pub own: bool,
    pub age_secs: u64,
    /// Proportional memory, so that shared pages are not counted repeatedly.
    pub memory_bytes: u64,
    /// systemd unit (`*.scope` or `*.service`) the process runs in.
    pub unit: Option<String>,
    pub tmux: Option<TmuxEnv>,
    pub cwd: Option<PathBuf>,
    /// The working directory has been deleted.
    pub cwd_deleted: bool,
    pub listening: Vec<u16>,
    /// Established connections to the `listening` ports.
    pub connections: usize,
}

/// `TMUX` and `TMUX_PANE` as inherited from the pane that started a process.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TmuxEnv {
    pub socket: String,
    pub server_pid: u32,
    pub pane_id: String,
}

/// Who a process belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Owner {
    /// Started from a multiplexer pane.
    Pane {
        id: String,
        /// `session:window` for panes of the current multiplexer.
        label: Option<String>,
        open: bool,
    },
    /// Recognised by an external provider.
    External {
        provider: String,
        id: String,
        label: String,
        state: ClaimState,
    },
    /// Managed by a systemd service.
    Service {
        unit: String,
    },
    /// Runs in a scope that some other tool created.
    Scope {
        unit: String,
    },
    Unknown,
}

impl Owner {
    pub fn describe(&self) -> String {
        match self {
            Owner::Pane {
                label: Some(label), ..
            } => label.clone(),
            Owner::Pane { id, open: true, .. } => format!("pane {id}"),
            Owner::Pane { id, .. } => format!("closed pane {id}"),
            Owner::External { label, .. } => label.clone(),
            Owner::Service { unit } | Owner::Scope { unit } => unit.clone(),
            Owner::Unknown => "unknown".to_string(),
        }
    }
}

/// Memory used by all processes of one owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub owner: Owner,
    pub memory_bytes: u64,
    pub processes: usize,
}

/// Memory per owner, largest first.
pub fn usage(processes: &[Process], owners: &HashMap<u32, Owner>) -> Vec<Usage> {
    let mut totals: HashMap<&Owner, (u64, usize)> = HashMap::new();
    for process in processes.iter().filter(|p| p.own) {
        let owner = owners.get(&process.pid).unwrap_or(&Owner::Unknown);
        let total = totals.entry(owner).or_default();
        total.0 += process.memory_bytes;
        total.1 += 1;
    }
    let mut usage: Vec<Usage> = totals
        .into_iter()
        .map(|(owner, (memory_bytes, processes))| Usage {
            owner: owner.clone(),
            memory_bytes,
            processes,
        })
        .collect();
    usage.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| a.owner.describe().cmp(&b.owner.describe()))
    });
    usage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_sums_own_processes_per_owner() {
        let process = |pid, memory_bytes, own| Process {
            pid,
            memory_bytes,
            own,
            ..Default::default()
        };
        let processes = [
            process(1, 900, false),
            process(2, 10, true),
            process(3, 30, true),
            process(4, 25, true),
        ];
        let service = Owner::Service {
            unit: "a.service".into(),
        };
        let owners = HashMap::from([(3, service.clone()), (4, service.clone())]);

        let usage = usage(&processes, &owners);

        assert_eq!(usage.len(), 2);
        assert_eq!(usage[0].owner, service);
        assert_eq!((usage[0].memory_bytes, usage[0].processes), (55, 2));
        assert_eq!(usage[1].owner, Owner::Unknown);
    }

    #[test]
    fn idle_servers_are_left_alone_unless_configured() {
        use policy::Verdict::{Close, Idle, Watch};
        let config = CleanupConfig::default();
        assert_eq!(config.wait_secs(Close), Some(600));
        assert_eq!(config.wait_secs(Idle), None);
        let config = CleanupConfig {
            auto_close: true,
            grace_minutes: Some(0),
            idle_server_minutes: Some(60),
            ..Default::default()
        };
        assert_eq!(config.wait_secs(Close), Some(60));
        assert_eq!(config.wait_secs(Idle), Some(3600));
        assert_eq!(config.wait_secs(Watch), None);
    }
}
