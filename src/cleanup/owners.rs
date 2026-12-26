//! Finds the owner of every process.
//!
//! tmux built with systemd support puts each pane in its own
//! `tmux-spawn-*.scope`, which a process keeps even when its parents exit.
//! Without systemd the `TMUX` and `TMUX_PANE` variables inherited from the pane
//! serve the same purpose.

use std::collections::{HashMap, HashSet};
use std::process::Command;

use super::{Owner, Process};
use crate::multiplexer::{create_backend, detect_backend};

const PANE_SCOPE: &str = "tmux-spawn-";

/// A pane of the current multiplexer, used only to name owners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePane {
    pub pid: u32,
    pub label: String,
}

/// Owner of each own process, by PID.
pub fn find(processes: &[Process]) -> HashMap<u32, Owner> {
    resolve(processes, &live_panes(), tmux_panes)
}

fn live_panes() -> Vec<LivePane> {
    // Names are a convenience: without a multiplexer the IDs are shown.
    let panes = create_backend(detect_backend())
        .get_all_live_pane_info()
        .unwrap_or_default();
    panes
        .into_values()
        .filter_map(|pane| {
            Some(LivePane {
                pid: pane.pid?,
                label: format!("{}:{}", pane.session?, pane.window?),
            })
        })
        .collect()
}

/// Pane IDs of the tmux server at `socket`; `None` when it cannot be asked.
fn tmux_panes(socket: &str) -> Option<HashSet<String>> {
    let output = Command::new("tmux")
        .args(["-S", socket, "list-panes", "-a", "-F", "#{pane_id}"])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect(),
    )
}

fn resolve(
    processes: &[Process],
    live: &[LivePane],
    panes_at: impl Fn(&str) -> Option<HashSet<String>>,
) -> HashMap<u32, Owner> {
    let by_pid: HashMap<u32, &Process> = processes.iter().map(|p| (p.pid, p)).collect();
    let is_tmux_server = |pid: u32| {
        by_pid
            .get(&pid)
            .is_some_and(|p| p.name.starts_with("tmux: server"))
    };
    let pane_scope = |process: &Process| {
        process
            .unit
            .clone()
            .filter(|unit| unit.starts_with(PANE_SCOPE))
    };

    // A service may have been given the variables of some pane, so the service
    // wins unless the tmux server itself runs inside it.
    let service = |process: &Process| {
        let unit = process.unit.clone().filter(|u| u.ends_with(".service"))?;
        let holds_server = process.tmux.as_ref().is_some_and(|tmux| {
            is_tmux_server(tmux.server_pid) && by_pid[&tmux.server_pid].unit.as_ref() == Some(&unit)
        });
        (!holds_server).then_some(unit)
    };

    // The pane's first process is a child of the tmux server. This also covers
    // servers other than the current one.
    let open_scopes: HashSet<String> = processes
        .iter()
        .filter(|p| is_tmux_server(p.parent))
        .filter_map(pane_scope)
        .collect();

    let mut scope_labels = HashMap::new();
    let mut pane_labels = HashMap::new();
    for pane in live {
        let Some(process) = by_pid.get(&pane.pid) else {
            continue;
        };
        if let Some(scope) = pane_scope(process) {
            scope_labels.insert(scope, pane.label.clone());
        } else if let Some(tmux) = &process.tmux {
            pane_labels.insert((tmux.server_pid, tmux.pane_id.clone()), pane.label.clone());
        }
    }

    let mut panes_by_socket: HashMap<String, Option<HashSet<String>>> = HashMap::new();
    let mut owners = HashMap::new();
    for process in processes.iter().filter(|p| p.own) {
        let owner = if let Some(scope) = pane_scope(process) {
            Owner::Pane {
                label: scope_labels.get(&scope).cloned(),
                open: open_scopes.contains(&scope),
                id: short_scope(&scope),
            }
        } else if let Some(unit) = service(process) {
            Owner::Service { unit }
        } else if let Some(tmux) = &process.tmux {
            let open = if is_tmux_server(tmux.server_pid) {
                panes_by_socket
                    .entry(tmux.socket.clone())
                    .or_insert_with(|| panes_at(&tmux.socket))
                    .as_ref()
                    .map(|panes| panes.contains(&tmux.pane_id))
            } else {
                Some(false)
            };
            match open {
                Some(open) => Owner::Pane {
                    id: tmux.pane_id.clone(),
                    label: pane_labels
                        .get(&(tmux.server_pid, tmux.pane_id.clone()))
                        .cloned(),
                    open,
                },
                // Never take a pane for closed only because tmux did not answer.
                None => Owner::Unknown,
            }
        } else if let Some(unit) = &process.unit {
            Owner::Scope { unit: unit.clone() }
        } else {
            Owner::Unknown
        };
        owners.insert(process.pid, owner);
    }
    owners
}

/// First block of the scope's UUID, enough to tell panes apart.
fn short_scope(scope: &str) -> String {
    let id = scope.trim_start_matches(PANE_SCOPE);
    id.split(['-', '.']).next().unwrap_or(id).to_string()
}

#[cfg(test)]
mod tests {
    use super::super::TmuxEnv;
    use super::*;

    const SERVER: u32 = 10;

    fn server() -> Process {
        Process {
            pid: SERVER,
            name: "tmux: server".into(),
            own: true,
            ..Default::default()
        }
    }

    fn in_unit(pid: u32, parent: u32, unit: &str) -> Process {
        Process {
            pid,
            parent,
            own: true,
            unit: Some(unit.into()),
            ..Default::default()
        }
    }

    fn with_env(pid: u32, server_pid: u32, pane_id: &str) -> Process {
        Process {
            pid,
            parent: 1,
            own: true,
            tmux: Some(TmuxEnv {
                socket: "/tmp/default".into(),
                server_pid,
                pane_id: pane_id.into(),
            }),
            ..Default::default()
        }
    }

    fn pane(id: &str, label: Option<&str>, open: bool) -> Owner {
        Owner::Pane {
            id: id.into(),
            label: label.map(Into::into),
            open,
        }
    }

    #[test]
    fn scope_is_open_while_its_pane_process_lives() {
        let processes = [
            server(),
            in_unit(20, SERVER, "tmux-spawn-aa-1.scope"),
            in_unit(21, 1, "tmux-spawn-aa-1.scope"),
            in_unit(30, 1, "tmux-spawn-bb-2.scope"),
        ];
        let live = [LivePane {
            pid: 20,
            label: "work:api".into(),
        }];

        let owners = resolve(&processes, &live, |_| None);

        assert_eq!(owners[&21], pane("aa", Some("work:api"), true));
        assert_eq!(owners[&30], pane("bb", None, false));
    }

    #[test]
    fn panes_of_another_tmux_server_are_open() {
        let mut other = server();
        other.pid = 11;
        let processes = [other, in_unit(20, 11, "tmux-spawn-aa-1.scope")];

        let owners = resolve(&processes, &[], |_| None);

        assert_eq!(owners[&20], pane("aa", None, true));
    }

    #[test]
    fn environment_identifies_panes_without_systemd() {
        let processes = [
            server(),
            with_env(20, SERVER, "%1"),
            with_env(21, SERVER, "%2"),
            with_env(22, 99, "%1"),
        ];

        let owners = resolve(&processes, &[], |_| Some(HashSet::from(["%1".into()])));

        assert_eq!(owners[&20], pane("%1", None, true));
        assert_eq!(owners[&21], pane("%2", None, false));
        assert_eq!(owners[&22], pane("%1", None, false), "server is gone");
    }

    #[test]
    fn silent_tmux_server_leaves_the_owner_unknown() {
        let processes = [server(), with_env(20, SERVER, "%1")];

        let owners = resolve(&processes, &[], |_| None);

        assert_eq!(owners[&20], Owner::Unknown);
    }

    #[test]
    fn services_win_over_an_inherited_environment() {
        let mut process = with_env(20, 99, "%1");
        process.unit = Some("web.service".into());
        let processes = [process, in_unit(21, 1, "job.scope")];

        let owners = resolve(&processes, &[], |_| None);

        assert_eq!(
            owners[&20],
            Owner::Service {
                unit: "web.service".into()
            }
        );
        assert_eq!(
            owners[&21],
            Owner::Scope {
                unit: "job.scope".into()
            }
        );
    }

    #[test]
    fn panes_win_when_tmux_itself_runs_in_the_service() {
        let mut tmux = server();
        tmux.unit = Some("runner.service".into());
        let mut process = with_env(20, SERVER, "%1");
        process.unit = Some("runner.service".into());

        let owners = resolve(&[tmux, process], &[], |_| Some(HashSet::new()));

        assert_eq!(owners[&20], pane("%1", None, false));
    }
}
