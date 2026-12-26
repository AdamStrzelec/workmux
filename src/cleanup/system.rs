//! Reads the process table.

use anyhow::Result;

use super::Process;

/// Every process on this machine. Details are filled in only for processes of
/// the current user.
#[cfg(target_os = "linux")]
pub fn processes() -> Result<Vec<Process>> {
    linux::processes()
}

#[cfg(not(target_os = "linux"))]
pub fn processes() -> Result<Vec<Process>> {
    anyhow::bail!("workmux cleanup supports only Linux for now")
}

/// The same processes with only what tells which pane each belongs to, and an
/// upper bound of the memory of each. Ports, connections and working
/// directories are left empty.
///
/// The bound is the resident size, which the kernel keeps as a counter. The
/// proportional size that [`memory`] reports is never larger, but the kernel
/// has to walk all page tables to find it.
///
/// Some kernels count the resident size only roughly. With `at_least_exact`
/// the possible error is added, so that the result is never too low.
#[cfg(target_os = "linux")]
pub fn processes_light(at_least_exact: bool) -> Result<Vec<Process>> {
    linux::processes_light(at_least_exact)
}

#[cfg(not(target_os = "linux"))]
pub fn processes_light(_at_least_exact: bool) -> Result<Vec<Process>> {
    processes()
}

/// Memory of a process as [`processes`] counts it, 0 when it is gone.
#[cfg(target_os = "linux")]
pub fn memory(pid: u32) -> u64 {
    linux::memory(std::path::Path::new(&format!("/proc/{pid}")))
}

#[cfg(not(target_os = "linux"))]
pub fn memory(_pid: u32) -> u64 {
    0
}

/// TCP ports that each of `pids` listens on.
#[cfg(target_os = "linux")]
pub fn listening_ports(pids: &[u32]) -> std::collections::HashMap<u32, Vec<u16>> {
    linux::listening_ports(pids)
}

#[cfg(not(target_os = "linux"))]
pub fn listening_ports(_pids: &[u32]) -> std::collections::HashMap<u32, Vec<u16>> {
    Default::default()
}

/// Start time of a running process.
#[cfg(target_os = "linux")]
pub fn started(pid: u32) -> Option<String> {
    linux::started(pid)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use anyhow::{Context, Result};

    use super::super::{Process, TmuxEnv};

    pub fn processes() -> Result<Vec<Process>> {
        let sockets = Sockets::read();
        read_all(|dir, _, process| read_details(dir, &sockets, process))
    }

    pub fn processes_light(at_least_exact: bool) -> Result<Vec<Process>> {
        let mut counters = Counters::of_this_machine();
        counters.exact |= !at_least_exact;
        read_all(|dir, threads, process| {
            read_owner(dir, process);
            process.memory_bytes = resident(dir, &counters, threads);
        })
    }

    /// Every process, with `details` called for the ones of the current user
    /// and given their number of threads.
    fn read_all(details: impl Fn(&Path, u64, &mut Process)) -> Result<Vec<Process>> {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let ticks = ticks_per_second();
        let now = seconds_since_boot().context("cannot read the boot clock")?;

        let mut found = Vec::new();
        for entry in fs::read_dir("/proc").context("cannot read /proc")? {
            let Ok(entry) = entry else { continue };
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            // Processes may exit while being read; skip those.
            let dir = entry.path();
            let Ok(owner) = fs::metadata(&dir).map(|m| m.uid()) else {
                continue;
            };
            let Some(stat) = fs::read_to_string(dir.join("stat"))
                .ok()
                .and_then(|s| parse_stat(&s))
            else {
                continue;
            };
            let mut process = Process {
                pid,
                started: stat.started.to_string(),
                parent: stat.parent,
                name: stat.name,
                own: owner == uid,
                age_secs: now.saturating_sub(stat.started / ticks),
                ..Default::default()
            };
            if process.own {
                details(&dir, stat.threads, &mut process);
            }
            found.push(process);
        }
        found.sort_by_key(|p| p.pid);
        Ok(found)
    }

    pub fn listening_ports(pids: &[u32]) -> HashMap<u32, Vec<u16>> {
        let sockets = Sockets::read();
        pids.iter()
            .map(|pid| {
                (
                    *pid,
                    listening(Path::new(&format!("/proc/{pid}")), &sockets),
                )
            })
            .collect()
    }

    pub fn started(pid: u32) -> Option<String> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        Some(parse_stat(&stat)?.started.to_string())
    }

    /// What tells which pane a process belongs to and what it runs.
    fn read_owner(dir: &Path, process: &mut Process) {
        process.args = fs::read(dir.join("cmdline"))
            .map(|bytes| split_nul(&bytes))
            .unwrap_or_default();
        process.unit = fs::read_to_string(dir.join("cgroup"))
            .ok()
            .and_then(|s| parse_unit(&s));
        process.tmux = fs::read(dir.join("environ"))
            .ok()
            .and_then(|bytes| parse_tmux_env(&split_nul(&bytes)));
    }

    fn read_details(dir: &Path, sockets: &Sockets, process: &mut Process) {
        read_owner(dir, process);
        process.memory_bytes = memory(dir);
        process.cwd = fs::read_link(dir.join("cwd")).ok();
        process.cwd_deleted = process
            .cwd
            .as_ref()
            .is_some_and(|cwd| cwd.to_string_lossy().ends_with(" (deleted)"));

        process.listening = listening(dir, sockets);
        process.connections = process
            .listening
            .iter()
            .filter_map(|port| sockets.established.get(port))
            .sum();
    }

    /// Ports a process listens on, lowest first.
    fn listening(dir: &Path, sockets: &Sockets) -> Vec<u16> {
        let mut ports = HashSet::new();
        for fd in fs::read_dir(dir.join("fd")).into_iter().flatten().flatten() {
            if let Ok(target) = fs::read_link(fd.path())
                && let Some(inode) = socket_inode(&target.to_string_lossy())
                && let Some(port) = sockets.listening.get(&inode)
            {
                ports.insert(*port);
            }
        }
        let mut ports: Vec<u16> = ports.into_iter().collect();
        ports.sort_unstable();
        ports
    }

    fn ticks_per_second() -> u64 {
        // SAFETY: sysconf has no preconditions.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        u64::try_from(ticks).ok().filter(|t| *t > 0).unwrap_or(100)
    }

    /// The clock process start times are measured with. `/proc/uptime` is not
    /// used because containers often replace it with their own uptime.
    fn seconds_since_boot() -> Option<u64> {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is a writable timespec.
        let status = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) };
        (status == 0).then(|| u64::try_from(time.tv_sec).ok())?
    }

    /// How far the resident size the kernel reports may be below the real one.
    struct Counters {
        /// Before Linux 6.16 `statm` leaves out what each CPU or thread has
        /// not yet added to the total.
        exact: bool,
        cpus: u64,
        page: u64,
    }

    impl Counters {
        fn of_this_machine() -> Self {
            let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
            // SAFETY: sysconf has no preconditions.
            let (cpus, page) = unsafe {
                (
                    libc::sysconf(libc::_SC_NPROCESSORS_CONF),
                    libc::sysconf(libc::_SC_PAGESIZE),
                )
            };
            Self {
                exact: has_exact_counters(&release),
                cpus: u64::try_from(cpus).unwrap_or(1),
                page: u64::try_from(page).unwrap_or(4096),
            }
        }

        fn slack(&self, threads: u64) -> u64 {
            if self.exact {
                return 0;
            }
            // Three counters (anonymous, file and shared memory), each with up
            // to a batch of pages per CPU; older kernels keep up to 64 pages
            // per thread instead.
            let batch = (2 * self.cpus).max(32);
            (3 * self.cpus * batch + 64 * threads) * self.page
        }
    }

    fn has_exact_counters(release: &str) -> bool {
        let mut numbers = release
            .split(|c: char| !c.is_ascii_digit())
            .map(|part| part.parse::<u32>().unwrap_or(0));
        (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0)) >= (6, 16)
    }

    /// Never less than [`memory`].
    fn resident(dir: &Path, counters: &Counters, threads: u64) -> u64 {
        let pages: Option<u64> = fs::read_to_string(dir.join("statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse().ok());
        match pages {
            Some(pages) => pages * counters.page + counters.slack(threads),
            None => memory(dir),
        }
    }

    pub fn memory(dir: &Path) -> u64 {
        let from = |file: &str, field: &str| {
            fs::read_to_string(dir.join(file))
                .ok()
                .and_then(|s| parse_kb(&s, field))
        };
        from("smaps_rollup", "Pss:")
            .or_else(|| from("status", "VmRSS:"))
            .unwrap_or(0)
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Stat {
        name: String,
        parent: u32,
        threads: u64,
        started: u64,
    }

    /// Parse `/proc/<pid>/stat`. Zombies yield `None`.
    fn parse_stat(stat: &str) -> Option<Stat> {
        // The name is parenthesized and may itself contain parentheses.
        let (open, close) = (stat.find('(')?, stat.rfind(')')?);
        let fields: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
        if matches!(fields.first().copied(), Some("Z" | "X" | "x")) {
            return None;
        }
        Some(Stat {
            name: stat.get(open + 1..close)?.to_string(),
            parent: fields.get(1)?.parse().ok()?,
            threads: fields.get(17)?.parse().ok()?,
            started: fields.get(19)?.parse().ok()?,
        })
    }

    fn split_nul(bytes: &[u8]) -> Vec<String> {
        bytes
            .split(|byte| *byte == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect()
    }

    fn parse_kb(text: &str, field: &str) -> Option<u64> {
        let line = text.lines().find_map(|l| l.strip_prefix(field))?;
        let kb: u64 = line.split_whitespace().next()?.parse().ok()?;
        Some(kb * 1024)
    }

    /// Innermost systemd unit in `/proc/<pid>/cgroup` (cgroup v2).
    fn parse_unit(cgroup: &str) -> Option<String> {
        cgroup
            .lines()
            .find_map(|l| l.strip_prefix("0::"))?
            .rsplit('/')
            .find(|part| part.ends_with(".scope") || part.ends_with(".service"))
            .map(str::to_string)
    }

    fn parse_tmux_env(env: &[String]) -> Option<TmuxEnv> {
        let get = |name: &str| {
            env.iter()
                .find_map(|e| e.split_once('=').filter(|(key, _)| *key == name))
                .map(|(_, value)| value)
        };
        // TMUX is `<socket>,<server pid>,<session>`; the socket path may
        // contain commas.
        let mut tmux = get("TMUX")?.rsplitn(3, ',').skip(1);
        let server_pid = tmux.next()?.parse().ok()?;
        Some(TmuxEnv {
            socket: tmux.next()?.to_string(),
            server_pid,
            pane_id: get("TMUX_PANE")?.to_string(),
        })
    }

    fn socket_inode(link: &str) -> Option<u64> {
        link.strip_prefix("socket:[")?
            .strip_suffix(']')?
            .parse()
            .ok()
    }

    /// TCP sockets from `/proc/net/tcp` and `/proc/net/tcp6`.
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Sockets {
        /// Socket inode to port.
        listening: HashMap<u64, u16>,
        /// Local port to number of established connections.
        established: HashMap<u16, usize>,
    }

    impl Sockets {
        fn read() -> Self {
            let mut sockets = Self::default();
            for file in ["/proc/net/tcp", "/proc/net/tcp6"] {
                sockets.add(&fs::read_to_string(file).unwrap_or_default());
            }
            sockets
        }

        fn add(&mut self, table: &str) {
            for line in table.lines().skip(1) {
                let fields: Vec<&str> = line.split_whitespace().collect();
                let (Some(local), Some(state), Some(inode)) =
                    (fields.get(1), fields.get(3), fields.get(9))
                else {
                    continue;
                };
                let Some(port) = local
                    .rsplit_once(':')
                    .and_then(|(_, port)| u16::from_str_radix(port, 16).ok())
                else {
                    continue;
                };
                match *state {
                    "0A" => {
                        if let Ok(inode) = inode.parse() {
                            self.listening.insert(inode, port);
                        }
                    }
                    "01" => *self.established.entry(port).or_default() += 1,
                    _ => {}
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn stat_name_may_contain_spaces_and_parentheses() {
            let stat = "42 (tmux: (a) b) S 7 42 42 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 1 0 998877 1";
            assert_eq!(
                parse_stat(stat),
                Some(Stat {
                    name: "tmux: (a) b".into(),
                    parent: 7,
                    threads: 1,
                    started: 998877,
                })
            );
        }

        #[test]
        fn zombies_are_skipped() {
            let stat = "42 (node) Z 7 42 42 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 1 0 998877 1";
            assert_eq!(parse_stat(stat), None);
        }

        #[test]
        fn unit_is_the_innermost_one() {
            let unit = |path: &str| parse_unit(&format!("0::{path}\n"));
            assert_eq!(
                unit("/user.slice/user@1.service/tmux-spawn-a.scope").as_deref(),
                Some("tmux-spawn-a.scope")
            );
            assert_eq!(
                unit("/user.slice/user@1.service/app.slice/x.service/child").as_deref(),
                Some("x.service")
            );
            assert_eq!(unit("/"), None);
        }

        #[test]
        fn tmux_env_needs_server_and_pane() {
            let env = |vars: &[&str]| {
                parse_tmux_env(&vars.iter().map(|v| v.to_string()).collect::<Vec<_>>())
            };
            assert_eq!(
                env(&["TMUX=/tmp/a,b/default,123,4", "TMUX_PANE=%7"]),
                Some(TmuxEnv {
                    socket: "/tmp/a,b/default".into(),
                    server_pid: 123,
                    pane_id: "%7".into(),
                })
            );
            assert_eq!(env(&["TMUX_PANE=%7"]), None);
            assert_eq!(env(&["TMUX=/tmp/default,123,4"]), None);
        }

        #[test]
        fn light_memory_is_never_below_the_full_one() {
            let me = std::process::id();
            // Written, so that the pages are resident.
            let data = std::hint::black_box(vec![1u8; 64 << 20]);

            let light = processes_light(true).unwrap();

            let light = light.iter().find(|p| p.pid == me).unwrap();
            let full = memory(Path::new(&format!("/proc/{me}")));
            // Other tests allocate and free meanwhile.
            assert!(light.memory_bytes >= data.len() as u64);
            assert!(full >= data.len() as u64);
            assert!(!light.args.is_empty());
            assert!(light.cwd.is_none() && light.listening.is_empty());
        }

        #[test]
        fn resident_size_covers_the_proportional_one_of_a_quiet_process() {
            let mut child = std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .unwrap();
            let dir = std::path::PathBuf::from(format!("/proc/{}", child.id()));
            // Wait until it has settled in its sleep.
            std::thread::sleep(std::time::Duration::from_millis(200));

            let light = resident(&dir, &Counters::of_this_machine(), 1);
            let full = memory(&dir);

            child.kill().unwrap();
            child.wait().unwrap();
            assert!(full > 0);
            assert!(light >= full, "{light} < {full}");
        }

        #[test]
        fn inexact_counters_add_slack() {
            assert!(has_exact_counters("7.0.0-48-generic"));
            assert!(has_exact_counters("6.16.0"));
            assert!(!has_exact_counters("6.8.0-90-generic"));
            assert!(!has_exact_counters("5.15.153.1-microsoft-standard-WSL2"));
            assert!(!has_exact_counters(""));
            let counters = |exact| Counters {
                exact,
                cpus: 4,
                page: 4096,
            };
            assert_eq!(counters(true).slack(10), 0);
            assert_eq!(counters(false).slack(10), (3 * 4 * 32 + 640) * 4096);
        }

        #[test]
        fn sockets_split_listeners_and_connections() {
            let mut sockets = Sockets::default();
            sockets.add(
                "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
                 0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000 0 555 1\n\
                 1: 0100007F:0BB8 0100007F:C001 01 00000000:00000000 00:00000000 00000000  1000 0 556 1\n\
                 2: 0100007F:C001 0100007F:0BB8 01 00000000:00000000 00:00000000 00000000  1000 0 557 1\n",
            );
            assert_eq!(sockets.listening, HashMap::from([(555, 3000)]));
            assert_eq!(sockets.established.get(&3000), Some(&1));
        }

        #[test]
        fn finds_this_process() {
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let number = port.local_addr().unwrap().port();

            let processes = processes().unwrap();

            let me = processes
                .iter()
                .find(|p| p.pid == std::process::id())
                .unwrap();
            assert!(me.own);
            assert!(me.memory_bytes > 0);
            assert!(!me.args.is_empty());
            assert!(me.listening.contains(&number));
            assert!(me.age_secs < 24 * 3600, "age: {}", me.age_secs);
        }

        #[test]
        fn reads_the_ports_of_chosen_processes() {
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let number = port.local_addr().unwrap().port();
            let me = std::process::id();

            let ports = listening_ports(&[me, u32::MAX]);

            assert!(ports[&me].contains(&number));
            assert!(ports[&u32::MAX].is_empty());
        }
    }
}
