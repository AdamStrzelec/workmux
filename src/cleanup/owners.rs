//! Finds the owner of every process.
//!
//! tmux built with systemd support puts each pane in its own
//! `tmux-spawn-*.scope`, which a process keeps even when its parents exit.
//! Without systemd the `TMUX` and `TMUX_PANE` variables inherited from the pane
//! serve the same purpose.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use serde::Serialize;

use super::provider::{self, Claim, ClaimState, ProviderConfig};
use super::{Owner, Process};
use crate::multiplexer::{AgentStatus, create_backend, detect_backend};
use crate::ports::worktree_root;
use crate::state::StateStore;

const PANE_SCOPE: &str = "tmux-spawn-";

/// A pane of the current multiplexer, used only to name owners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePane {
    pub pid: u32,
    pub label: String,
}

/// Owner of each own process, by PID, and the providers that failed.
pub fn find(
    processes: &[Process],
    providers: &[ProviderConfig],
) -> (HashMap<u32, Owner>, Vec<ProviderFailure>) {
    let mut owners = find_in_panes(processes, &live_panes());
    let mut claims = Vec::new();
    let mut failures = Vec::new();
    for config in providers {
        match provider::ask(config, processes) {
            Ok(found) => claims.extend(found.into_iter().map(|c| (config.name.clone(), c))),
            Err(error) => failures.push(ProviderFailure {
                provider: config.name.clone(),
                error: format!("{error:#}"),
            }),
        }
    }
    apply_claims(&mut owners, claims, processes);
    (owners, failures)
}

/// The same without providers, for a caller that has the panes already.
pub fn find_in_panes(processes: &[Process], live: &[LivePane]) -> HashMap<u32, Owner> {
    resolve(processes, live, tmux_panes)
}

/// An agent that is working right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingAgent {
    pub pane_pid: u32,
    pub workdir: PathBuf,
}

pub fn working_agents() -> Result<Vec<WorkingAgent>> {
    let agents = StateStore::open_read_only()?.list_all_agents()?;
    Ok(agents
        .into_iter()
        .filter(|agent| agent.status == Some(AgentStatus::Working))
        .map(|agent| WorkingAgent {
            pane_pid: agent.pane_pid,
            workdir: agent.workdir,
        })
        .collect())
}

/// Processes that a working agent may be using: the ones of its pane and the
/// ones running in its worktree.
pub fn used_by_agents(
    processes: &[Process],
    owners: &HashMap<u32, Owner>,
    agents: &[WorkingAgent],
) -> HashSet<u32> {
    let place = |dir: &Path| worktree_root(dir).unwrap_or_else(|| dir.to_path_buf());
    let panes: HashSet<&Owner> = agents
        .iter()
        .filter_map(|agent| owners.get(&agent.pane_pid))
        .filter(|owner| matches!(owner, Owner::Pane { .. }))
        .collect();
    let places: HashSet<PathBuf> = agents.iter().map(|agent| place(&agent.workdir)).collect();
    processes
        .iter()
        .filter(|p| {
            owners.get(&p.pid).is_some_and(|o| panes.contains(o))
                || p.cwd
                    .as_deref()
                    .is_some_and(|dir| places.contains(&place(dir)))
        })
        .map(|p| p.pid)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderFailure {
    pub provider: String,
    pub error: String,
}

/// Replace what workmux worked out itself with what providers know.
fn apply_claims(
    owners: &mut HashMap<u32, Owner>,
    mut claims: Vec<(String, Claim)>,
    processes: &[Process],
) {
    // When providers disagree about a process, the most protective one wins.
    claims.sort_by_key(|(_, claim)| claim.state);
    let mut claimed: HashMap<u32, Owner> = HashMap::new();
    for (provider, claim) in claims {
        let owner = Owner::External {
            provider,
            id: claim.id,
            label: claim.label,
            state: claim.state,
        };
        for pid in claim.pids {
            claimed.entry(pid).or_insert_with(|| owner.clone());
        }
    }

    let parents: HashMap<u32, u32> = processes.iter().map(|p| (p.pid, p.parent)).collect();
    for process in processes.iter().filter(|p| p.own) {
        // The nearest claimed ancestor, or the process itself.
        let mut pid = process.pid;
        let mut steps = 0;
        let claim = loop {
            if let Some(owner) = claimed.get(&pid) {
                break Some(owner);
            }
            steps += 1;
            match parents.get(&pid) {
                Some(parent) if *parent > 1 && steps < 64 => pid = *parent,
                _ => break None,
            }
        };
        let Some(claim) = claim else { continue };
        let finished = matches!(
            claim,
            Owner::External {
                state: ClaimState::Finished,
                ..
            }
        );
        let keep = match owners.get(&process.pid) {
            Some(Owner::Service { .. }) => true,
            // A provider cannot give up a process of a pane that is open.
            Some(Owner::Pane { open: true, .. }) => finished,
            _ => false,
        };
        if !keep {
            owners.insert(process.pid, claim.clone());
        }
    }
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
    let mut open_scopes = HashSet::new();
    // Some programs, such as Chromium, move to a scope of their own. Their
    // environment still leads back to the scope of the pane.
    let mut scope_of_pane = HashMap::new();
    for process in processes.iter().filter(|p| is_tmux_server(p.parent)) {
        let Some(scope) = pane_scope(process) else {
            continue;
        };
        if let Some(tmux) = &process.tmux {
            scope_of_pane.insert((tmux.server_pid, tmux.pane_id.clone()), scope.clone());
        }
        open_scopes.insert(scope);
    }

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
        let moved_from = || {
            let tmux = process.tmux.as_ref()?;
            scope_of_pane
                .get(&(tmux.server_pid, tmux.pane_id.clone()))
                .cloned()
        };
        let service = service(process);
        let scope = pane_scope(process).or_else(|| match service {
            Some(_) => None,
            None => moved_from(),
        });
        let owner = if let Some(scope) = scope {
            Owner::Pane {
                label: scope_labels.get(&scope).cloned(),
                open: open_scopes.contains(&scope),
                id: short_scope(&scope),
            }
        } else if let Some(unit) = service {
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
    adopt_apps(&mut owners, &by_pid);
    owners
}

/// Desktop programs such as Chromium move to an `app-*.scope` of their own.
/// While the process that started one is alive, both have the same owner.
fn adopt_apps(owners: &mut HashMap<u32, Owner>, by_pid: &HashMap<u32, &Process>) {
    let is_app = |owner: &Owner| matches!(owner, Owner::Scope { unit } if unit.starts_with("app-"));
    let mut adopted = Vec::new();
    for pid in owners
        .iter()
        .filter(|(_, o)| is_app(o))
        .map(|(pid, _)| *pid)
    {
        let mut ancestor = pid;
        for _ in 0..64 {
            let Some(parent) = by_pid.get(&ancestor).map(|p| p.parent) else {
                break;
            };
            ancestor = parent;
            // The systemd user manager adopts orphans; it did not start them.
            if by_pid.get(&ancestor).is_none_or(|p| p.name == "systemd") {
                break;
            }
            match owners.get(&ancestor) {
                Some(owner) if is_app(owner) => {}
                Some(owner) => {
                    adopted.push((pid, owner.clone()));
                    break;
                }
                None => break,
            }
        }
    }
    owners.extend(adopted);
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
    fn process_that_moved_to_its_own_scope_stays_with_its_pane() {
        let mut shell = with_env(20, SERVER, "%1");
        shell.parent = SERVER;
        shell.unit = Some("tmux-spawn-aa-1.scope".into());
        let mut browser = with_env(21, SERVER, "%1");
        browser.unit = Some("app-org.chromium.Chromium-21.scope".into());

        let owners = resolve(&[server(), shell, browser], &[], |_| None);

        assert_eq!(owners[&21], owners[&20]);
        assert_eq!(owners[&21], pane("aa", None, true));
    }

    #[test]
    fn app_scope_belongs_to_whoever_started_it() {
        let app = "app-org.chromium.Chromium-30.scope";
        let mut manager = in_unit(5, 1, "init.scope");
        manager.name = "systemd".into();
        let processes = [
            manager,
            in_unit(20, 5, "job.scope"),
            in_unit(30, 20, app),
            in_unit(31, 30, app),
            in_unit(40, 5, app),
        ];

        let owners = resolve(&processes, &[], |_| None);

        assert_eq!(owners[&30], owners[&20]);
        assert_eq!(owners[&31], owners[&20]);
        assert_eq!(owners[&40], Owner::Scope { unit: app.into() }, "orphan");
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

    fn claim(id: &str, state: ClaimState, pids: &[u32]) -> (String, Claim) {
        let claim = Claim {
            id: id.into(),
            label: format!("Job {id}"),
            state,
            pids: pids.to_vec(),
        };
        ("runner".into(), claim)
    }

    fn external(id: &str, state: ClaimState) -> Owner {
        Owner::External {
            provider: "runner".into(),
            id: id.into(),
            label: format!("Job {id}"),
            state,
        }
    }

    fn claimed(processes: &[Process], claims: Vec<(String, Claim)>) -> HashMap<u32, Owner> {
        let mut owners = resolve(processes, &[], |_| None);
        apply_claims(&mut owners, claims, processes);
        owners
    }

    #[test]
    fn claims_reach_descendants_up_to_the_next_claim() {
        let processes = [
            in_unit(20, 1, "job.scope"),
            in_unit(21, 20, "job.scope"),
            in_unit(22, 21, "job.scope"),
            in_unit(30, 1, "other.scope"),
        ];

        let owners = claimed(
            &processes,
            vec![
                claim("a", ClaimState::Finished, &[20]),
                claim("b", ClaimState::Idle, &[22]),
            ],
        );

        assert_eq!(owners[&21], external("a", ClaimState::Finished));
        assert_eq!(owners[&22], external("b", ClaimState::Idle));
        assert!(matches!(owners[&30], Owner::Scope { .. }));
    }

    #[test]
    fn most_protective_claim_wins() {
        let processes = [in_unit(20, 1, "job.scope")];
        let owners = claimed(
            &processes,
            vec![
                claim("a", ClaimState::Finished, &[20]),
                claim("b", ClaimState::Working, &[20]),
            ],
        );
        assert_eq!(owners[&20], external("b", ClaimState::Working));
    }

    #[test]
    fn providers_cannot_give_up_open_panes_or_services() {
        let processes = [
            server(),
            in_unit(20, SERVER, "tmux-spawn-aa-1.scope"),
            in_unit(21, 1, "tmux-spawn-bb-1.scope"),
            in_unit(22, 1, "web.service"),
        ];

        let owners = claimed(
            &processes,
            vec![claim("a", ClaimState::Finished, &[20, 21, 22])],
        );

        assert_eq!(owners[&20], pane("aa", None, true));
        assert_eq!(owners[&21], external("a", ClaimState::Finished));
        assert!(matches!(owners[&22], Owner::Service { .. }));
    }

    #[test]
    fn provider_can_protect_a_process_of_any_pane() {
        let processes = [in_unit(21, 1, "tmux-spawn-bb-1.scope")];
        let owners = claimed(&processes, vec![claim("a", ClaimState::Working, &[21])]);
        assert_eq!(owners[&21], external("a", ClaimState::Working));
    }

    #[test]
    fn failing_provider_is_reported() {
        let config = ProviderConfig {
            name: "broken".into(),
            command: "exit 4".into(),
            timeout_secs: None,
        };
        let (_, failures) = find(&[], &[config]);
        assert_eq!(
            failures,
            [ProviderFailure {
                provider: "broken".into(),
                error: "exited with code 4".into(),
            }]
        );
    }

    #[test]
    fn working_agent_uses_its_pane_and_its_worktree() {
        let root = tempfile::tempdir().unwrap();
        let worktree = root.path().join("wt");
        std::fs::create_dir_all(worktree.join(".git")).unwrap();
        std::fs::create_dir_all(worktree.join("web")).unwrap();
        let mut in_worktree = in_unit(30, 1, "tmux-spawn-bb-1.scope");
        in_worktree.cwd = Some(worktree.join("web"));
        let mut elsewhere = in_unit(31, 1, "tmux-spawn-bb-1.scope");
        elsewhere.cwd = Some(root.path().to_path_buf());
        let processes = [
            server(),
            in_unit(20, SERVER, "tmux-spawn-aa-1.scope"),
            in_unit(21, 1, "tmux-spawn-aa-1.scope"),
            in_worktree,
            elsewhere,
        ];
        let owners = resolve(&processes, &[], |_| None);
        let agent = WorkingAgent {
            pane_pid: 20,
            workdir: worktree,
        };

        let used = used_by_agents(&processes, &owners, &[agent]);

        assert_eq!(used, HashSet::from([20, 21, 30]));
    }
}
