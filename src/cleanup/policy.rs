//! Decides which processes were left behind. Works only on the data it is
//! given, so every rule can be tested without real processes.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;

use super::provider::ClaimState;
use super::{Owner, Process};

/// What kind of tool a process is. Anything else is never reported: a closed
/// pane may have started a daemon on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    TestRunner,
    /// Useless without the runner that started it.
    TestWorker,
    /// Browser that listens on a debugging port, so anything may connect.
    Browser,
    /// Browser driven over a pipe, useless once the driver exits.
    PipedBrowser,
    DevServer,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::TestRunner => "test runner",
            Kind::TestWorker => "test worker",
            Kind::Browser | Kind::PipedBrowser => "browser",
            Kind::DevServer => "dev server",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Left behind: nothing can still be using it.
    Close,
    /// A dev server nobody is connected to and no working agent uses. It counts
    /// as left behind only after staying like this for a while.
    Idle,
    /// Suspicious, but a person has to decide.
    Watch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub verdict: Verdict,
    pub reason: &'static str,
    pub kind: Kind,
    pub pid: u32,
    pub started: String,
    pub name: String,
    pub owner: Owner,
    pub age_secs: u64,
    /// Memory of the process and everything below it.
    pub memory_bytes: u64,
    /// The process and its descendants.
    pub pids: Vec<u32>,
    pub ports: Vec<u16>,
    pub connections: usize,
}

/// Processes left behind and older than `min_age_secs`, the ones to close
/// first, then by memory. `in_use` lists processes a working agent may need.
pub fn findings(
    processes: &[Process],
    owners: &HashMap<u32, Owner>,
    in_use: &HashSet<u32>,
    min_age_secs: u64,
) -> Vec<Finding> {
    let by_pid: HashMap<u32, &Process> = processes.iter().map(|p| (p.pid, p)).collect();
    let children = children(processes);

    let mut found: Vec<Finding> = Vec::new();
    for process in processes.iter().filter(|p| p.own) {
        let Some(kind) = classify(process) else {
            continue;
        };
        let tree = tree(process, &children);
        let mut ports: Vec<u16> = tree.iter().flat_map(|p| p.listening.clone()).collect();
        ports.sort_unstable();
        ports.dedup();
        // Processes sharing a port also share its connections.
        let connections = tree.iter().map(|p| p.connections).max().unwrap_or(0);
        let owner = owners.get(&process.pid).unwrap_or(&Owner::Unknown);
        let facts = Facts {
            kind,
            owner,
            orphan: is_orphan(process, &by_pid),
            cwd_deleted: process.cwd_deleted,
            connections,
            in_use: tree.iter().any(|p| in_use.contains(&p.pid)),
        };
        let Some((mut verdict, mut reason)) = judge(&facts) else {
            continue;
        };
        if process.age_secs < min_age_secs {
            continue;
        }
        if tree[1..]
            .iter()
            .filter_map(|p| owners.get(&p.pid))
            .any(|below| below != owner && is_needed(below))
        {
            (verdict, reason) = (Verdict::Watch, "something it started is still needed");
        }
        found.push(Finding {
            verdict,
            reason,
            kind,
            pid: process.pid,
            started: process.started.clone(),
            name: process.name.clone(),
            owner: owner.clone(),
            age_secs: process.age_secs,
            memory_bytes: tree.iter().map(|p| p.memory_bytes).sum(),
            pids: tree.iter().map(|p| p.pid).collect(),
            ports,
            connections,
        });
    }

    drop_nested(&mut found);
    found.sort_by(|a, b| {
        a.verdict
            .cmp(&b.verdict)
            .then(b.memory_bytes.cmp(&a.memory_bytes))
            .then(a.pid.cmp(&b.pid))
    });
    found
}

/// A running dev server with everything below it.
#[derive(Debug)]
pub struct DevServer<'a> {
    /// Short name of the tool.
    pub name: &'static str,
    /// The topmost process comes first.
    pub processes: Vec<&'a Process>,
}

impl DevServer<'_> {
    /// The port people open, out of all the ports the server listens on.
    pub fn port(&self, listening: &[u16]) -> Option<u16> {
        self.processes
            .iter()
            .flat_map(|process| named_ports(&process.args))
            .find(|port| listening.contains(port))
            .or_else(|| listening.iter().min().copied())
    }
}

/// Dev servers of the current user, each tree once.
pub fn dev_servers<'a>(
    processes: &'a [Process],
    owners: &HashMap<u32, Owner>,
) -> Vec<DevServer<'a>> {
    let children = children(processes);
    let mut servers: Vec<DevServer> = processes
        .iter()
        .filter(|p| p.own && classify(p) == Some(Kind::DevServer))
        .map(|p| DevServer {
            name: server_name(p),
            processes: tree(p, &children),
        })
        .collect();
    let nested: HashSet<u32> = servers
        .iter()
        .flat_map(|server| server.processes[1..].iter().map(|p| p.pid))
        .collect();
    servers.retain(|server| {
        let root = server.processes[0];
        // `next dev` runs `next-server` below itself. A service that starts
        // with it runs `next start`, in production.
        let production = matches!(owners.get(&root.pid), Some(Owner::Service { .. }))
            && root
                .args
                .first()
                .is_some_and(|arg| arg.starts_with("next-server"));
        !nested.contains(&root.pid) && !production
    });
    servers
}

fn server_name(process: &Process) -> &'static str {
    process
        .args
        .iter()
        .find_map(|arg| match file_name(arg) {
            "vite" | "vite.js" => Some("vite"),
            "astro" | "astro.js" => Some("astro"),
            _ => None,
        })
        // Either `next` or `next-server`.
        .unwrap_or("next")
}

/// Ports given on the command line.
fn named_ports(args: &[String]) -> impl Iterator<Item = u16> {
    args.iter().enumerate().filter_map(move |(index, arg)| {
        let value = match arg.as_str() {
            "-p" | "--port" => args.get(index + 1)?.as_str(),
            arg => ["--port=", "-p=", "-p", "PORT="]
                .iter()
                .find_map(|prefix| arg.strip_prefix(prefix))?,
        };
        value.parse::<u16>().ok()
    })
}

/// Someone vouches for the process, whatever happened to its parent.
fn is_needed(owner: &Owner) -> bool {
    matches!(
        owner,
        Owner::Service { .. }
            | Owner::External {
                state: ClaimState::Working | ClaimState::Idle,
                ..
            }
    )
}

/// Demote everything that could be closed. Without an answer from every
/// provider, a process in use may look like one that was left behind.
pub fn hold(findings: &mut [Finding]) {
    for finding in findings.iter_mut().filter(|f| f.verdict != Verdict::Watch) {
        if finding.verdict == Verdict::Close {
            finding.reason = "looks left behind, but a provider did not answer";
        }
        finding.verdict = Verdict::Watch;
    }
}

struct Facts<'a> {
    kind: Kind,
    owner: &'a Owner,
    /// The process that started it is gone.
    orphan: bool,
    cwd_deleted: bool,
    connections: usize,
    in_use: bool,
}

/// `None` means the process looks fine.
fn judge(facts: &Facts) -> Option<(Verdict, &'static str)> {
    use Verdict::{Close, Idle, Watch};
    let idle_server = if facts.in_use {
        (Watch, "no connections right now, but its agent is working")
    } else {
        (Idle, "no connections right now")
    };
    let dependent = matches!(facts.kind, Kind::TestWorker | Kind::PipedBrowser);
    match facts.owner {
        // systemd starts, stops and restarts these.
        Owner::Service { .. } => None,
        Owner::Pane { .. } if facts.connections > 0 && facts.kind == Kind::DevServer => {
            let Owner::Pane { open: false, .. } = facts.owner else {
                return None;
            };
            Some((Watch, "pane closed, but it still has connections"))
        }
        Owner::Pane { open: false, .. } if facts.kind == Kind::Browser => Some((
            Watch,
            "pane closed, but anything may use its debugging port",
        )),
        Owner::Pane { open: false, .. } => Some((Close, "its pane is closed")),
        Owner::Pane { .. } if dependent && facts.orphan => {
            Some((Close, "the process that started it is gone"))
        }
        Owner::Pane { .. } if facts.kind == Kind::DevServer && facts.cwd_deleted => {
            Some((Close, "its directory was deleted"))
        }
        Owner::Pane { .. } if facts.kind == Kind::DevServer => Some(idle_server),
        Owner::Pane { .. } if facts.orphan => Some((Watch, "runs detached from its pane")),
        Owner::Pane { .. } => None,
        Owner::External { state, .. } => match state {
            ClaimState::Working => None,
            ClaimState::Idle if facts.kind == Kind::DevServer && facts.connections == 0 => {
                Some(idle_server)
            }
            ClaimState::Idle => None,
            ClaimState::Unknown if facts.orphan => {
                Some((Watch, "detached, and its owner cannot tell if it is needed"))
            }
            ClaimState::Unknown => None,
            ClaimState::Finished if facts.kind == Kind::DevServer && facts.connections > 0 => {
                Some((Watch, "its owner is done, but it still has connections"))
            }
            ClaimState::Finished if facts.kind == Kind::Browser => Some((
                Watch,
                "its owner is done, but anything may use its debugging port",
            )),
            ClaimState::Finished => Some((Close, "its owner is done")),
        },
        // Other tools may still be tracking these.
        Owner::Scope { .. } | Owner::Unknown if facts.orphan => {
            Some((Watch, "detached, and its owner is not known"))
        }
        Owner::Scope { .. } | Owner::Unknown => None,
    }
}

fn classify(process: &Process) -> Option<Kind> {
    let command = process.args.join(" ");
    let program = file_name(process.args.first()?);

    if ["chrome", "chromium", "headless_shell", "firefox"]
        .iter()
        .any(|name| program.contains(name))
    {
        // Helper processes belong to the browser process above them.
        return if command.contains("--type=") {
            None
        } else if command.contains("--remote-debugging-pipe") {
            Some(Kind::PipedBrowser)
        } else if command.contains("--remote-debugging-port") {
            Some(Kind::Browser)
        } else {
            None
        };
    }
    // Both set their process title, which replaces the arguments.
    if command.starts_with("next-server") {
        return Some(Kind::DevServer);
    }
    if command.contains("(vitest ") || command.contains("vitest/dist/workers/") {
        return Some(Kind::TestWorker);
    }

    let (tool, rest) = if matches!(program, "node" | "bun" | "deno") {
        // Skip runtime options such as --max-old-space-size=4096.
        let script = process.args[1..]
            .iter()
            .position(|arg| !arg.starts_with('-'))?
            + 1;
        (
            file_name(&process.args[script]),
            &process.args[script + 1..],
        )
    } else {
        (program, &process.args[1..])
    };
    let action = rest.iter().find(|arg| !arg.starts_with('-'));
    match tool {
        "vitest" | "vitest.mjs" | "jest" | "jest.js" => Some(Kind::TestRunner),
        "playwright" if action.is_some_and(|a| a == "test") => Some(Kind::TestRunner),
        "next" | "astro" | "astro.js" if action.is_some_and(|a| a == "dev") => {
            Some(Kind::DevServer)
        }
        "vite" | "vite.js" if action.is_none_or(|a| a != "build") => Some(Kind::DevServer),
        _ => None,
    }
}

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

/// Processes whose parent exits are handed to init or to the systemd user
/// manager.
fn is_orphan(process: &Process, by_pid: &HashMap<u32, &Process>) -> bool {
    process.parent <= 1
        || by_pid
            .get(&process.parent)
            .is_none_or(|parent| parent.name == "systemd")
}

/// Own processes by the PID of their parent.
fn children(processes: &[Process]) -> HashMap<u32, Vec<&Process>> {
    let mut children: HashMap<u32, Vec<&Process>> = HashMap::new();
    for process in processes.iter().filter(|p| p.own) {
        children.entry(process.parent).or_default().push(process);
    }
    children
}

/// `root` followed by its descendants.
fn tree<'a>(root: &'a Process, children: &HashMap<u32, Vec<&'a Process>>) -> Vec<&'a Process> {
    let mut tree = vec![root];
    let mut seen = HashSet::from([root.pid]);
    let mut next = 0;
    while next < tree.len() {
        for child in children.get(&tree[next].pid).into_iter().flatten() {
            if seen.insert(child.pid) {
                tree.push(child);
            }
        }
        next += 1;
    }
    tree
}

/// Keep only the topmost process of each tree. One that can be closed stays
/// visible below one that cannot.
fn drop_nested(found: &mut Vec<Finding>) {
    let nested: Vec<(Verdict, HashSet<u32>)> = found
        .iter()
        .map(|f| (f.verdict, f.pids[1..].iter().copied().collect()))
        .collect();
    found.retain(|f| {
        !nested
            .iter()
            .any(|(verdict, below)| *verdict <= f.verdict && below.contains(&f.pid))
    });
}

#[cfg(test)]
pub fn test_finding(verdict: Verdict, pid: u32) -> Finding {
    Finding {
        verdict,
        reason: "its pane is closed",
        kind: Kind::DevServer,
        pid,
        started: "1".into(),
        name: "node".into(),
        owner: Owner::Pane {
            id: "aa".into(),
            label: None,
            open: false,
        },
        age_secs: 7200,
        memory_bytes: 1536 * 1024 * 1024,
        pids: vec![pid],
        ports: vec![3000],
        connections: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32, args: &str) -> Process {
        Process {
            pid,
            parent,
            args: args.split_whitespace().map(str::to_string).collect(),
            own: true,
            age_secs: 3600,
            memory_bytes: 100,
            ..Default::default()
        }
    }

    fn shell(pid: u32) -> Process {
        process(pid, 2, "bash")
    }

    fn pane(open: bool) -> Owner {
        Owner::Pane {
            id: "aa".into(),
            label: None,
            open,
        }
    }

    /// Findings when every process has the same `owner`.
    fn check(processes: &[Process], owner: Owner) -> Vec<Finding> {
        let owners = processes.iter().map(|p| (p.pid, owner.clone())).collect();
        findings(processes, &owners, &HashSet::new(), 600)
    }

    fn verdicts(found: &[Finding]) -> Vec<(u32, Verdict)> {
        found.iter().map(|f| (f.pid, f.verdict)).collect()
    }

    #[test]
    fn classifies_known_tools() {
        let kind = |args: &str| classify(&process(1, 1, args));
        assert_eq!(kind("node (vitest 3)"), Some(Kind::TestWorker));
        assert_eq!(
            kind("node --max-old-space-size=4096 /r/node_modules/.bin/vitest run"),
            Some(Kind::TestRunner)
        );
        assert_eq!(kind("next-server (v15.1.0)"), Some(Kind::DevServer));
        assert_eq!(
            kind("node /r/node_modules/.bin/next dev --port 3000"),
            Some(Kind::DevServer)
        );
        assert_eq!(
            kind("/opt/chrome --headless --remote-debugging-pipe"),
            Some(Kind::PipedBrowser)
        );
        assert_eq!(
            kind("/opt/chrome --remote-debugging-port=9222"),
            Some(Kind::Browser)
        );
    }

    #[test]
    fn ignores_everything_else() {
        let kind = |args: &str| classify(&process(1, 1, args));
        assert_eq!(kind("grep vitest"), None);
        assert_eq!(kind("node /r/node_modules/.bin/next build"), None);
        assert_eq!(kind("node /r/node_modules/.bin/vite build"), None);
        assert_eq!(kind("node server.js"), None);
        assert_eq!(
            kind("/opt/chrome --type=renderer --remote-debugging-pipe"),
            None
        );
        assert_eq!(kind("/usr/bin/firefox"), None);
        assert_eq!(classify(&Process::default()), None);
    }

    #[test]
    fn a_dev_server_is_counted_once_per_tree() {
        let mut foreign = process(50, 1, "next-server (v15)");
        foreign.own = false;
        let processes = [
            process(20, 1, "npm exec next dev"),
            process(21, 20, "sh -c next dev"),
            process(22, 21, "node /r/node_modules/.bin/next dev"),
            process(23, 22, "next-server (v15)"),
            process(30, 1, "node /r/node_modules/vite/bin/vite.js"),
            process(40, 1, "node /r/node_modules/.bin/astro dev"),
            process(41, 1, "next-server (v15)"),
            foreign,
        ];
        let found: Vec<_> = dev_servers(&processes, &HashMap::new())
            .iter()
            .map(|s| (s.processes[0].pid, s.name, s.processes.len()))
            .collect();
        assert_eq!(
            found,
            [
                (22, "next", 2),
                (30, "vite", 1),
                (40, "astro", 1),
                (41, "next", 1)
            ]
        );
    }

    #[test]
    fn a_production_service_is_no_dev_server() {
        let processes = [
            process(20, 1, "next-server (v15)"),
            process(30, 1, "node /r/node_modules/.bin/next dev"),
            process(31, 30, "next-server (v15)"),
        ];
        let service = || Owner::Service {
            unit: "app.service".into(),
        };
        let owners = [20, 30, 31].map(|pid| (pid, service())).into();
        let found: Vec<u32> = dev_servers(&processes, &owners)
            .iter()
            .map(|server| server.processes[0].pid)
            .collect();
        assert_eq!(found, [30]);
    }

    #[test]
    fn prefers_the_port_from_the_command_line() {
        let port = |args: &str, listening: &[u16]| {
            let processes = [process(20, 1, args)];
            dev_servers(&processes, &HashMap::new())[0].port(listening)
        };
        let listening = [3000, 4100, 9229];
        for named in ["-p 4100", "-p4100", "--port 4100", "--port=4100"] {
            assert_eq!(port(&format!("next dev {named}"), &listening), Some(4100));
        }
        assert_eq!(port("next dev -p 5000", &listening), Some(3000));
        assert_eq!(port("next dev --port", &listening), Some(3000));
        assert_eq!(port("vite", &[24678, 5173]), Some(5173));
        assert_eq!(port("next dev -p 4100", &[]), None);
    }

    #[test]
    fn closed_pane_leaves_only_known_tools() {
        let processes = [
            process(20, 1, "node /r/.bin/vitest run"),
            process(21, 20, "node (vitest 1)"),
            process(22, 20, "node (vitest 2)"),
            process(23, 1, "ssh-agent"),
        ];

        let found = check(&processes, pane(false));

        assert_eq!(verdicts(&found), [(20, Verdict::Close)]);
        assert_eq!(found[0].pids, [20, 21, 22]);
        assert_eq!(found[0].memory_bytes, 300);
    }

    #[test]
    fn running_tests_in_an_open_pane_are_fine() {
        let processes = [
            shell(10),
            process(20, 10, "node /r/.bin/vitest run"),
            process(21, 20, "node (vitest 1)"),
            process(22, 20, "/opt/chrome --remote-debugging-pipe"),
        ];
        assert_eq!(check(&processes, pane(true)), []);
    }

    #[test]
    fn orphaned_worker_is_closed_but_detached_runner_is_not() {
        let processes = [
            process(20, 1, "node (vitest 1)"),
            process(30, 1, "node /r/.bin/vitest run"),
            process(31, 30, "node (vitest 1)"),
        ];
        assert_eq!(
            verdicts(&check(&processes, pane(true))),
            [(20, Verdict::Close), (30, Verdict::Watch)]
        );
    }

    #[test]
    fn systemd_user_manager_adopts_orphans() {
        let mut manager = process(5, 1, "systemd --user");
        manager.name = "systemd".into();
        let processes = [manager, process(20, 5, "node (vitest 1)")];
        assert_eq!(
            verdicts(&check(&processes, pane(true))),
            [(20, Verdict::Close)]
        );
    }

    #[test]
    fn connected_dev_server_is_never_closed() {
        let mut server = process(20, 1, "next-server (v15)");
        server.listening = vec![3000];
        server.connections = 2;

        let closed = check(&[server.clone()], pane(false));
        assert_eq!(verdicts(&closed), [(20, Verdict::Watch)]);
        assert_eq!(
            (closed[0].ports.as_slice(), closed[0].connections),
            (&[3000][..], 2)
        );

        server.cwd_deleted = true;
        assert_eq!(check(&[server], pane(true)), []);
    }

    #[test]
    fn idle_dev_server_depends_on_its_directory() {
        let mut server = process(20, 10, "next-server (v15)");
        assert_eq!(
            verdicts(&check(&[shell(10), server.clone()], pane(true))),
            [(20, Verdict::Idle)]
        );
        server.cwd_deleted = true;
        assert_eq!(
            verdicts(&check(&[shell(10), server], pane(true))),
            [(20, Verdict::Close)]
        );
    }

    #[test]
    fn connections_below_the_server_count() {
        let mut worker = process(21, 20, "next-server (v15)");
        worker.connections = 1;
        let processes = [process(20, 1, "node /r/.bin/next dev"), worker];
        assert_eq!(
            verdicts(&check(&processes, pane(false))),
            [(20, Verdict::Watch)]
        );
    }

    #[test]
    fn other_owners_are_only_watched() {
        let processes = [process(20, 1, "node (vitest 1)")];
        let scope = Owner::Scope {
            unit: "job.scope".into(),
        };
        assert_eq!(verdicts(&check(&processes, scope)), [(20, Verdict::Watch)]);
        assert_eq!(
            verdicts(&check(&processes, Owner::Unknown)),
            [(20, Verdict::Watch)]
        );
        let service = Owner::Service {
            unit: "ci.service".into(),
        };
        assert_eq!(check(&processes, service), []);
    }

    #[test]
    fn debugging_port_keeps_a_browser_from_being_closed() {
        let processes = [process(20, 1, "/opt/chrome --remote-debugging-port=9222")];
        assert_eq!(
            verdicts(&check(&processes, pane(false))),
            [(20, Verdict::Watch)]
        );
    }

    #[test]
    fn young_and_foreign_processes_are_skipped() {
        let mut young = process(20, 1, "node (vitest 1)");
        young.age_secs = 599;
        let mut foreign = process(21, 1, "node (vitest 1)");
        foreign.own = false;
        assert_eq!(check(&[young, foreign], pane(false)), []);
    }

    #[test]
    fn closable_process_below_a_watched_one_stays_visible() {
        let mut server = process(20, 1, "node /r/.bin/next dev");
        server.connections = 1;
        let processes = [server, process(21, 20, "node (vitest 1)")];
        assert_eq!(
            verdicts(&check(&processes, pane(false))),
            [(21, Verdict::Close), (20, Verdict::Watch)]
        );
    }

    #[test]
    fn external_state_decides() {
        let external = |state| Owner::External {
            provider: "runner".into(),
            id: "a".into(),
            label: "Job".into(),
            state,
        };
        let worker = process(20, 1, "node (vitest 1)");
        let server = process(30, 1, "next-server (v15)");
        let mut used = process(40, 1, "next-server (v15)");
        used.connections = 1;
        let processes = [worker, server, used];
        let verdict = |state| verdicts(&check(&processes, external(state)));

        assert_eq!(verdict(ClaimState::Working), []);
        assert_eq!(verdict(ClaimState::Idle), [(30, Verdict::Idle)]);
        assert_eq!(
            verdict(ClaimState::Unknown),
            [20, 30, 40].map(|pid| (pid, Verdict::Watch))
        );
        assert_eq!(
            verdict(ClaimState::Finished),
            [
                (20, Verdict::Close),
                (30, Verdict::Close),
                (40, Verdict::Watch)
            ]
        );
    }

    #[test]
    fn hold_leaves_nothing_to_close() {
        let mut found = check(&[process(20, 1, "node (vitest 1)")], pane(false));
        hold(&mut found);
        assert_eq!(verdicts(&found), [(20, Verdict::Watch)]);
    }

    #[test]
    fn server_of_a_working_agent_is_not_idle() {
        let processes = [shell(10), process(20, 10, "next-server (v15)")];
        let owners = HashMap::from([(10, pane(true)), (20, pane(true))]);
        let found = findings(&processes, &owners, &HashSet::from([20]), 600);
        assert_eq!(verdicts(&found), [(20, Verdict::Watch)]);
    }

    #[test]
    fn needed_descendant_protects_the_whole_tree() {
        let processes = [
            process(20, 1, "node /r/.bin/vitest run"),
            process(21, 20, "node job.js"),
        ];
        let job = Owner::External {
            provider: "runner".into(),
            id: "a".into(),
            label: "Job".into(),
            state: ClaimState::Working,
        };
        let owners = HashMap::from([(20, pane(false)), (21, job)]);
        let found = findings(&processes, &owners, &HashSet::new(), 600);
        assert_eq!(verdicts(&found), [(20, Verdict::Watch)]);
    }
}
