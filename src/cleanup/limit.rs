//! How much memory each window uses and what to close when it is too much.
//!
//! The limit is not handed to the kernel on purpose. When a cgroup reaches its
//! limit, the kernel also kills the process that asked for memory last, which
//! is often the agent, and tmux scopes then end as a whole.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;

use super::{Owner, Process};
use crate::multiplexer::agent::is_agent_name;

/// The first process of a pane and the window the pane is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneRoot {
    pub pid: u32,
    pub window_id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Window {
    pub id: String,
    pub label: String,
    /// Everything in the window, including the agent.
    pub memory_bytes: u64,
    /// Every process of the window.
    #[serde(skip)]
    pub pids: Vec<u32>,
    /// What may be closed, largest first.
    pub jobs: Vec<Job>,
}

/// One command started by the agent or in a shell, with all its descendants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Job {
    pub pid: u32,
    pub started: String,
    pub command: String,
    pub memory_bytes: u64,
    /// The process itself comes first.
    pub pids: Vec<u32>,
}

impl Window {
    /// The job to close when the window uses more than `limit`. `None` also
    /// when no job is large enough to matter, for example because the agent
    /// itself uses the memory.
    pub fn to_close(&self, limit: u64) -> Option<&Job> {
        self.jobs
            .first()
            .filter(|job| self.memory_bytes > limit && job.memory_bytes >= limit / 20)
    }
}

/// Windows by memory, largest first. `agents` lists known agent processes in
/// addition to the ones recognised by name.
pub fn windows(
    processes: &[Process],
    owners: &HashMap<u32, Owner>,
    panes: &[PaneRoot],
    agents: &HashSet<u32>,
) -> Vec<Window> {
    let mut window_of: HashMap<&Owner, &PaneRoot> = HashMap::new();
    for pane in panes {
        if let Some(owner @ Owner::Pane { .. }) = owners.get(&pane.pid) {
            window_of.insert(owner, pane);
        }
    }
    let members: HashMap<u32, (&Process, &PaneRoot)> = processes
        .iter()
        .filter(|p| p.own)
        .filter_map(|p| Some((p.pid, (p, *window_of.get(owners.get(&p.pid)?)?))))
        .collect();
    let protected = protected(&members, panes, agents);

    let mut found: HashMap<&str, Window> = HashMap::new();
    let mut jobs: HashMap<(&str, u32), Job> = HashMap::new();
    let mut pids: Vec<u32> = members.keys().copied().collect();
    pids.sort_unstable();
    for pid in pids {
        let (process, pane) = members[&pid];
        let window = found.entry(&pane.window_id).or_insert_with(|| Window {
            id: pane.window_id.clone(),
            label: pane.label.clone(),
            memory_bytes: 0,
            pids: Vec::new(),
            jobs: Vec::new(),
        });
        window.memory_bytes += process.memory_bytes;
        window.pids.push(pid);
        if protected.contains(&pid) {
            continue;
        }

        let mut root = process;
        for _ in 0..64 {
            match members.get(&root.parent) {
                Some((parent, other))
                    if !protected.contains(&parent.pid) && other.window_id == pane.window_id =>
                {
                    root = parent;
                }
                _ => break,
            }
        }
        let job = jobs
            .entry((&pane.window_id, root.pid))
            .or_insert_with(|| Job {
                pid: root.pid,
                started: root.started.clone(),
                command: command(root),
                memory_bytes: 0,
                pids: vec![root.pid],
            });
        job.memory_bytes += process.memory_bytes;
        if pid != root.pid {
            job.pids.push(pid);
        }
    }
    for ((window, _), job) in jobs {
        if let Some(window) = found.get_mut(window) {
            window.jobs.push(job);
        }
    }

    let mut windows: Vec<Window> = found.into_values().collect();
    for window in &mut windows {
        window
            .jobs
            .sort_by_key(|job| (std::cmp::Reverse(job.memory_bytes), job.pid));
    }
    windows.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| a.id.cmp(&b.id))
    });
    windows
}

/// Like [`windows`] for processes whose memory is only an upper bound. Windows
/// that seem to use more than `limit` get their processes measured with
/// `exact`, so no window is over the limit unless it really is.
pub fn measured_windows(
    processes: &mut [Process],
    owners: &HashMap<u32, Owner>,
    panes: &[PaneRoot],
    agents: &HashSet<u32>,
    limit: u64,
    exact: impl Fn(u32) -> u64,
) -> Vec<Window> {
    let found = windows(processes, owners, panes, agents);
    let suspects: HashSet<u32> = found
        .iter()
        .filter(|window| window.memory_bytes > limit)
        .flat_map(|window| window.pids.iter().copied())
        .collect();
    if suspects.is_empty() {
        return found;
    }
    for process in processes.iter_mut().filter(|p| suspects.contains(&p.pid)) {
        process.memory_bytes = exact(process.pid);
    }
    windows(processes, owners, panes, agents)
}

/// Processes that must survive: shells of the panes, agents, workmux, tmux
/// servers, and everything that leads to them.
fn protected(
    members: &HashMap<u32, (&Process, &PaneRoot)>,
    panes: &[PaneRoot],
    agents: &HashSet<u32>,
) -> HashSet<u32> {
    let roots: HashSet<u32> = panes.iter().map(|pane| pane.pid).collect();
    let mut protected = HashSet::new();
    for (pid, (process, _)) in members {
        if !(roots.contains(pid)
            || agents.contains(pid)
            || is_agent(process)
            || process.name == "workmux"
            || process.name.starts_with("tmux: server"))
        {
            continue;
        }
        let mut current = *pid;
        while protected.insert(current) {
            match members.get(&current).map(|(p, _)| p.parent) {
                Some(parent) if members.contains_key(&parent) => current = parent,
                _ => break,
            }
        }
    }
    protected
}

/// Whether a process is an agent, run directly or as a script.
fn is_agent(process: &Process) -> bool {
    let stem = |arg: &String| {
        Path::new(arg)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let program = process.args.first().map(stem).unwrap_or_default();
    let runs_script =
        matches!(program.as_str(), "node" | "bun" | "deno") || program.starts_with("python");
    is_agent_name(&process.name)
        || is_agent_name(&program)
        || (runs_script
            && process
                .args
                .iter()
                .skip(1)
                .find(|arg| !arg.starts_with('-'))
                .is_some_and(|script| is_agent_name(&stem(script))))
}

/// The command line, cut to a readable length.
fn command(process: &Process) -> String {
    const LONGEST: usize = 80;
    let line = process.args.join(" ");
    // Shell commands may span lines, and the log has one line per entry.
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        process.name.clone()
    } else if line.chars().count() > LONGEST {
        let cut: String = line.chars().take(LONGEST).collect();
        format!("{cut}…")
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1024 * 1024 * 1024;

    fn process(pid: u32, parent: u32, gb: u64, args: &str) -> Process {
        let args: Vec<String> = args.split(' ').map(str::to_string).collect();
        Process {
            pid,
            parent,
            name: args[0].rsplit('/').next().unwrap().to_string(),
            args,
            started: format!("s{pid}"),
            own: true,
            memory_bytes: gb * GB,
            ..Default::default()
        }
    }

    fn pane(id: &str) -> Owner {
        Owner::Pane {
            id: id.into(),
            label: None,
            open: true,
        }
    }

    fn root(pid: u32, window: &str) -> PaneRoot {
        PaneRoot {
            pid,
            window_id: window.into(),
            label: format!("main:{window}"),
        }
    }

    /// All processes in one pane of window `@1` whose shell is process 10.
    fn one_window(processes: &[Process], agents: &[u32]) -> Window {
        let owners = processes.iter().map(|p| (p.pid, pane("a"))).collect();
        let agents = agents.iter().copied().collect();
        let mut found = windows(processes, &owners, &[root(10, "@1")], &agents);
        assert_eq!(found.len(), 1);
        found.remove(0)
    }

    #[test]
    fn closes_the_whole_command_and_never_the_agent() {
        let window = one_window(
            &[
                process(10, 1, 0, "-bash"),
                process(11, 10, 5, "claude"),
                process(12, 11, 0, "bash -c npm"),
                process(13, 12, 1, "npm run dev"),
                process(14, 13, 3, "next-server"),
                process(15, 11, 2, "node mcp.js"),
            ],
            &[],
        );
        assert_eq!(window.memory_bytes, 11 * GB);
        let job = window.to_close(8 * GB).unwrap();
        assert_eq!((job.pid, job.memory_bytes), (12, 4 * GB));
        assert_eq!(job.pids, [12, 13, 14]);
        assert_eq!(job.command, "bash -c npm");
        assert_eq!(window.jobs.len(), 2);
        assert!(window.to_close(11 * GB).is_none(), "exactly at the limit");
    }

    #[test]
    fn nothing_is_closed_when_the_agent_uses_the_memory() {
        let mut small = process(12, 11, 0, "node mcp.js");
        small.memory_bytes = 50 * 1024 * 1024;
        let window = one_window(
            &[
                process(10, 1, 0, "-bash"),
                process(11, 10, 9, "claude"),
                small,
            ],
            &[],
        );
        assert_eq!(window.jobs.len(), 1);
        assert!(window.to_close(8 * GB).is_none());
    }

    #[test]
    fn protects_agents_run_by_scripts_and_known_by_pid() {
        let window = one_window(
            &[
                process(10, 1, 0, "bash"),
                process(11, 10, 1, "bash start-agents.sh"),
                process(12, 11, 1, "node --no-warnings /opt/bin/codex"),
                process(13, 11, 1, "my-agent"),
                process(14, 11, 1, "vim claude.md"),
                process(15, 10, 1, "workmux"),
            ],
            &[13],
        );
        let pids: Vec<u32> = window.jobs.iter().map(|job| job.pid).collect();
        assert_eq!(pids, [14]);
    }

    #[test]
    fn counts_panes_of_a_window_together_and_others_apart() {
        let processes = [
            process(10, 1, 0, "bash"),
            process(11, 10, 3, "vitest"),
            process(20, 1, 0, "bash"),
            // Detached from the shell, but still of that pane.
            process(21, 1, 4, "next-server"),
            process(30, 1, 0, "bash"),
            process(31, 30, 2, "cargo"),
            process(40, 1, 9, "postgres"),
        ];
        let owners = HashMap::from([
            (10, pane("a")),
            (11, pane("a")),
            (20, pane("b")),
            (21, pane("b")),
            (30, pane("c")),
            (31, pane("c")),
            (40, Owner::Unknown),
        ]);
        let mut same_name = root(30, "@2");
        same_name.label = "main:@1".into();
        let panes = [root(10, "@1"), root(20, "@1"), same_name];

        let found = windows(&processes, &owners, &panes, &HashSet::new());

        let sums: Vec<_> = found
            .iter()
            .map(|w| (w.id.as_str(), w.memory_bytes / GB))
            .collect();
        assert_eq!(sums, [("@1", 7), ("@2", 2)]);
        assert_eq!(found[0].jobs[0].pid, 21);
    }

    #[test]
    fn only_windows_that_seem_over_the_limit_are_measured() {
        let mut processes = [
            process(10, 1, 0, "bash"),
            process(11, 10, 9, "vitest"),
            process(20, 1, 0, "bash"),
            process(21, 20, 10, "next-server"),
            process(30, 1, 0, "bash"),
            process(31, 30, 7, "cargo"),
        ];
        let owners = processes
            .iter()
            .map(|p| (p.pid, pane(&(p.pid / 10).to_string())))
            .collect();
        let panes = [root(10, "@1"), root(20, "@2"), root(30, "@3")];
        let measured = std::cell::RefCell::new(Vec::new());

        let found = measured_windows(
            &mut processes,
            &owners,
            &panes,
            &HashSet::new(),
            8 * GB,
            |pid| {
                measured.borrow_mut().push(pid);
                // Process 11 shares most of its memory, process 21 none.
                match pid {
                    11 => 2 * GB,
                    21 => 10 * GB,
                    _ => 0,
                }
            },
        );

        measured.borrow_mut().sort_unstable();
        assert_eq!(*measured.borrow(), [10, 11, 20, 21]);
        let sums: Vec<_> = found
            .iter()
            .map(|w| (w.id.as_str(), w.memory_bytes / GB))
            .collect();
        assert_eq!(sums, [("@2", 10), ("@3", 7), ("@1", 2)]);
        assert_eq!(found[0].to_close(8 * GB).unwrap().pid, 21);
        assert!(found[2].to_close(8 * GB).is_none());
    }

    #[test]
    fn long_commands_are_cut() {
        let text = command(&process(1, 0, 0, &format!("node\n{}", "ż".repeat(100))));
        assert_eq!(text.chars().count(), 81);
        assert!(text.starts_with("node ż"));
    }
}
