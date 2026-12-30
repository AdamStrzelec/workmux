//! Measures memory and dev servers for every sidebar.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use super::super::usage::{
    AccountMemory, DevServer, InfoItem, UsageSnapshot, WindowLimit, WindowUsage,
};
use crate::cleanup::limit::{self, Window};
use crate::cleanup::{CleanupConfig, account, policy, system};
use crate::command::cleanup::{count_leftovers, log_path, now as unix_now};
use crate::command::cleanup_limit::{self, Look};
use crate::config::Config;
use crate::usage::{ScopedWindow, Snapshot, cache, claude};

const INTERVAL: Duration = Duration::from_secs(5);
/// How long an exact measurement of a window is used. Making one takes the
/// kernel much longer than a quick look.
const EXACT_INTERVAL: Duration = Duration::from_secs(15);
const CONFIG_INTERVAL: Duration = Duration::from_secs(30);
const LEFTOVERS_INTERVAL: Duration = Duration::from_secs(60);
const CLAUDE_INTERVAL: Duration = Duration::from_secs(60);
/// The default of `workmux cleanup --min-age`.
const LEFTOVERS_MIN_AGE_SECS: u64 = 10 * 60;
/// Older log entries about the limit are not shown.
const LAST_OVER_MAX_AGE_SECS: u64 = 7 * 24 * 3600;

const MB: u64 = 1024 * 1024;
const GB: u64 = 1024 * MB;

pub(super) struct UsageWorker {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    items: Vec<InfoItem>,
    watched: bool,
    /// `items` or `watched` changed since the last measurement.
    changed: bool,
    latest: UsageSnapshot,
}

impl UsageWorker {
    pub(super) fn spawn(
        term: Arc<AtomicBool>,
        publication_dirty: Arc<AtomicBool>,
        wake_tx: mpsc::SyncSender<()>,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = Self {
            shared: shared.clone(),
        };
        thread::spawn(move || run(&shared, &term, &publication_dirty, &wake_tx));
        worker
    }

    /// The latest values of `items`, which are also what is measured from now
    /// on. Nothing is measured while no sidebar is `watched`.
    pub(super) fn snapshot(&self, items: Vec<InfoItem>, watched: bool) -> UsageSnapshot {
        let mut state = self.shared.state.lock().unwrap();
        if state.items != items || state.watched != watched {
            state.items.clone_from(&items);
            state.watched = watched;
            state.changed = true;
            self.shared.wake.notify_one();
        }
        filtered(&state.latest, items)
    }
}

fn run(
    shared: &Shared,
    term: &AtomicBool,
    publication_dirty: &AtomicBool,
    wake_tx: &mpsc::SyncSender<()>,
) {
    let mut collector = Collector::default();
    let mut due = Instant::now();
    while !term.load(Ordering::Relaxed) {
        let mut state = shared.state.lock().unwrap();
        let changed = std::mem::take(&mut state.changed);
        let idle = !state.watched || state.items.is_empty();
        let now = Instant::now();
        if idle || (!changed && now < due) {
            // Never longer than a second, to notice `term`.
            let second = Duration::from_secs(1);
            let wait = if idle { second } else { second.min(due - now) };
            drop(shared.wake.wait_timeout(state, wait));
            continue;
        }
        let items = state.items.clone();
        drop(state);

        let latest = collector.measure(items, now);
        due = Instant::now() + INTERVAL;

        let mut state = shared.state.lock().unwrap();
        if state.latest != latest {
            state.latest = latest;
            drop(state);
            publication_dirty.store(true, Ordering::Relaxed);
            let _ = wake_tx.try_send(());
        }
    }
}

/// `usage` with only the values that `items` need.
fn filtered(usage: &UsageSnapshot, items: Vec<InfoItem>) -> UsageSnapshot {
    let on = |item: InfoItem| items.contains(&item);
    let memory = on(InfoItem::Memory) || on(InfoItem::LimitColors) || on(InfoItem::Trend);
    let windows = usage
        .windows
        .iter()
        .map(|(id, window)| {
            let window = WindowUsage {
                memory_bytes: if memory { window.memory_bytes } else { 0 },
                rising: window.rising && on(InfoItem::Trend),
                servers: if on(InfoItem::DevServer) {
                    window.servers.clone()
                } else {
                    Vec::new()
                },
            };
            (id.clone(), window)
        })
        .filter(|(_, window)| *window != WindowUsage::default())
        .collect();
    let dev_servers = usage.dev_servers.filter(|_| on(InfoItem::DevServers));
    UsageSnapshot {
        windows,
        account: usage.account.filter(|_| on(InfoItem::AccountMemory)),
        dev_servers,
        max_dev_servers: usage.max_dev_servers.filter(|_| dev_servers.is_some()),
        leftovers: usage.leftovers.filter(|_| on(InfoItem::Leftovers)),
        last_over: usage.last_over.filter(|_| on(InfoItem::LastOver)),
        limit: usage
            .limit
            .filter(|_| on(InfoItem::Limit) || on(InfoItem::LimitColors)),
        claude: if on(InfoItem::ClaudeUsage) {
            usage.claude.clone()
        } else {
            Vec::new()
        },
        items,
    }
}

/// To the nearest tenth of a GB.
fn rounded(bytes: u64) -> u64 {
    let tenths = bytes.saturating_mul(10).saturating_add(GB / 2) / GB;
    tenths * GB / 10
}

/// What is kept between measurements.
#[derive(Default)]
struct Collector {
    config: CleanupConfig,
    config_read: Option<Instant>,
    /// Exact memory by window ID, and when it was measured.
    exact: HashMap<String, (Instant, u64)>,
    history: HashMap<String, History>,
    log: Log,
    leftovers: Leftovers,
    claude: ClaudeUsage,
}

impl Collector {
    /// Measure what `items` need. What cannot be measured is left out.
    fn measure(&mut self, items: Vec<InfoItem>, now: Instant) -> UsageSnapshot {
        let on = |wanted: &[InfoItem]| wanted.iter().any(|item| items.contains(item));
        self.read_config(now);
        let mut usage = UsageSnapshot {
            max_dev_servers: self.config.max_dev_servers,
            limit: self.config.window_limit_bytes().map(|bytes| WindowLimit {
                bytes,
                closes: self.config.window_limit_close,
            }),
            ..Default::default()
        };
        if on(&[
            InfoItem::Memory,
            InfoItem::LimitColors,
            InfoItem::Trend,
            InfoItem::DevServer,
            InfoItem::DevServers,
        ]) {
            match cleanup_limit::look(false) {
                Ok(look) => self.add_look(&mut usage, &look, &items, now),
                Err(error) => tracing::debug!("cannot look at the processes: {error:#}"),
            }
        }
        if on(&[InfoItem::AccountMemory]) {
            usage.account = account::memory().map(|memory| AccountMemory {
                used_bytes: rounded(memory.used_bytes),
                total_bytes: memory.total_bytes,
            });
        }
        if on(&[InfoItem::LastOver]) {
            usage.last_over = log_path()
                .ok()
                .and_then(|path| self.log.last_over(&path, unix_now()));
        }
        if on(&[InfoItem::Leftovers]) {
            usage.leftovers = self.leftovers.count(now);
        }
        if on(&[InfoItem::ClaudeUsage]) {
            usage.claude = self.claude.windows(now);
        }
        filtered(&usage, items)
    }

    fn read_config(&mut self, now: Instant) {
        if self
            .config_read
            .is_some_and(|read| now.duration_since(read) < CONFIG_INTERVAL)
        {
            return;
        }
        self.config_read = Some(now);
        self.config = Config::global_cleanup_config().unwrap_or_else(|error| {
            tracing::debug!("cannot read the cleanup config: {error:#}");
            CleanupConfig::default()
        });
    }

    /// Memory of every window, and the dev servers.
    fn add_look(
        &mut self,
        usage: &mut UsageSnapshot,
        look: &Look,
        items: &[InfoItem],
        now: Instant,
    ) {
        // Agents matter only for what may be closed.
        let windows = limit::windows(&look.processes, &look.owners, &look.panes, &HashSet::new());
        let ids: HashSet<&str> = windows.iter().map(|window| window.id.as_str()).collect();
        self.exact.retain(|id, _| ids.contains(id.as_str()));
        self.history.retain(|id, _| ids.contains(id.as_str()));

        let shows_memory =
            items.contains(&InfoItem::Memory) || items.contains(&InfoItem::LimitColors);
        for window in &windows {
            // Only quick values are compared with each other. Going over to
            // exact ones would look like a change.
            let history = self.history.entry(window.id.clone()).or_default();
            history.add(now, window.memory_bytes);
            let rising = history.rising();
            let memory_bytes = if shows_memory {
                self.memory(window, now)
            } else {
                window.memory_bytes
            };
            usage.windows.insert(
                window.id.clone(),
                WindowUsage {
                    memory_bytes: rounded(memory_bytes),
                    rising,
                    servers: Vec::new(),
                },
            );
        }

        let servers = policy::dev_servers(&look.processes, &look.owners);
        usage.dev_servers = Some(servers.len());
        if items.contains(&InfoItem::DevServer) {
            add_servers(&mut usage.windows, &windows, &servers);
        }
    }

    /// Exact memory of a window that may be near the limit, otherwise the quick
    /// value. Going back needs a lower one, so that a window does not switch
    /// between the two all the time.
    fn memory(&mut self, window: &Window, now: Instant) -> u64 {
        let measured = self.exact.contains_key(&window.id);
        let near = self.config.window_limit_bytes().is_some_and(|limit| {
            let start = if measured { limit / 8 * 3 } else { limit / 2 };
            window.memory_bytes > start
        });
        if !near {
            self.exact.remove(&window.id);
            return window.memory_bytes;
        }
        let exact = match self.exact.get(&window.id) {
            Some((at, bytes)) if now.duration_since(*at) < EXACT_INTERVAL => *bytes,
            _ => {
                let bytes: u64 = window.pids.iter().map(|pid| system::memory(*pid)).sum();
                self.exact.insert(window.id.clone(), (now, bytes));
                bytes
            }
        };
        // Memory may have been freed since it was measured.
        exact.min(window.memory_bytes)
    }
}

/// List each server with the window it runs in.
fn add_servers(
    usage: &mut BTreeMap<String, WindowUsage>,
    windows: &[Window],
    servers: &[policy::DevServer],
) {
    if servers.is_empty() {
        return;
    }
    let pids: Vec<u32> = servers
        .iter()
        .flat_map(|server| server.processes.iter().map(|p| p.pid))
        .collect();
    let ports = system::listening_ports(&pids);
    for server in servers {
        let root = server.processes[0].pid;
        let Some(window) = windows.iter().find(|window| window.pids.contains(&root)) else {
            continue;
        };
        let listening: Vec<u16> = server
            .processes
            .iter()
            .filter_map(|p| ports.get(&p.pid))
            .flatten()
            .copied()
            .collect();
        if let Some(usage) = usage.get_mut(&window.id) {
            usage.servers.push(DevServer {
                name: server.name.to_string(),
                port: server.port(&listening),
            });
        }
    }
}

/// Memory of one window over the last minutes, oldest first.
#[derive(Default)]
struct History(Vec<(Instant, u64)>);

impl History {
    const LENGTH: Duration = Duration::from_secs(180);
    /// After a longer pause, nothing is known about what happened in between.
    const MAX_GAP: Duration = Duration::from_secs(30);
    /// Memory that grew faster than this may be only a short peak.
    const MIN_AGE: Duration = Duration::from_secs(60);
    const MIN_GROWTH: u64 = 300 * MB;

    fn add(&mut self, now: Instant, bytes: u64) {
        if self
            .0
            .last()
            .is_some_and(|(at, _)| now.duration_since(*at) > Self::MAX_GAP)
        {
            self.0.clear();
        }
        self.0
            .retain(|(at, _)| now.duration_since(*at) <= Self::LENGTH);
        self.0.push((now, bytes));
    }

    /// Whether the last value is well above an older one and still close to the
    /// highest.
    fn rising(&self) -> bool {
        let Some(&(now, current)) = self.0.last() else {
            return false;
        };
        let highest = self.0.iter().map(|(_, bytes)| *bytes).max().unwrap_or(0);
        current >= highest - highest / 20
            && self
                .0
                .iter()
                .filter(|(at, _)| now.duration_since(*at) >= Self::MIN_AGE)
                .any(|&(_, before)| current > before + (before / 10).max(Self::MIN_GROWTH))
    }
}

/// The cleanup log, read again only after it changed.
#[derive(Default)]
struct Log {
    /// Size and modification time when it was read.
    version: Option<(u64, SystemTime)>,
    last_over: Option<u64>,
}

impl Log {
    fn last_over(&mut self, path: &Path, now: u64) -> Option<u64> {
        let version = std::fs::metadata(path)
            .and_then(|meta| Ok((meta.len(), meta.modified()?)))
            .ok();
        if version != self.version {
            self.version = version;
            self.last_over = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| cleanup_limit::last_over(&text));
        }
        self.last_over
            .filter(|ts| now.saturating_sub(*ts) <= LAST_OVER_MAX_AGE_SECS)
    }
}

/// Claude plan limits, asked for in a thread of its own because the request
/// goes over the network. The cache is shared with the dashboard and the CLI.
#[derive(Default)]
struct ClaudeUsage {
    snapshot: Option<Snapshot>,
    started: Option<Instant>,
    fetch: Option<JoinHandle<Option<Snapshot>>>,
}

impl ClaudeUsage {
    /// The limits of the last request that finished.
    fn windows(&mut self, now: Instant) -> Vec<ScopedWindow> {
        if let Some(fetch) = self.fetch.take_if(|fetch| fetch.is_finished()) {
            self.snapshot = fetch.join().ok().flatten();
        }
        let due = self
            .started
            .is_none_or(|started| now.duration_since(started) >= CLAUDE_INTERVAL);
        if due && self.fetch.is_none() {
            self.started = Some(now);
            self.fetch = thread::Builder::new()
                .spawn(|| cache::get_or_refresh(false, claude::probe).ok())
                .ok();
        }
        self.snapshot
            .as_ref()
            .map(|snapshot| claude_windows(snapshot, unix_now() as i64))
            .unwrap_or_default()
    }
}

/// The limits of the plan, which differ between plans. A window that has reset
/// since it was observed says nothing anymore and is left out.
fn claude_windows(snapshot: &Snapshot, now: i64) -> Vec<ScopedWindow> {
    let plan = [("5h", &snapshot.session), ("7d", &snapshot.weekly)]
        .into_iter()
        .filter_map(|(label, window)| {
            Some(ScopedWindow {
                label: label.to_string(),
                window: window.clone()?,
            })
        });
    let scoped = snapshot.scoped.iter().map(|scoped| ScopedWindow {
        label: format!("7d {}", scoped.label),
        window: scoped.window.clone(),
    });
    plan.chain(scoped)
        .filter(|entry| entry.window.used_percent.is_some())
        .filter(|entry| entry.window.resets_at_unix.is_none_or(|at| at > now))
        .collect()
}

/// Counts leftovers in a thread of its own, because the scan asks external
/// providers and may have to wait for them.
#[derive(Default)]
struct Leftovers {
    count: Option<usize>,
    started: Option<Instant>,
    scan: Option<JoinHandle<Option<usize>>>,
}

impl Leftovers {
    /// The result of the last scan that finished.
    fn count(&mut self, now: Instant) -> Option<usize> {
        if let Some(scan) = self.scan.take_if(|scan| scan.is_finished()) {
            self.count = scan.join().ok().flatten();
        }
        let due = self
            .started
            .is_none_or(|started| now.duration_since(started) >= LEFTOVERS_INTERVAL);
        if due && self.scan.is_none() {
            self.started = Some(now);
            self.scan = thread::Builder::new().spawn(scan_leftovers).ok();
        }
        self.count
    }
}

fn scan_leftovers() -> Option<usize> {
    count_leftovers(LEFTOVERS_MIN_AGE_SECS)
        .inspect_err(|error| tracing::debug!("cannot count leftovers: {error:#}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleanup::limit::PaneRoot;
    use crate::cleanup::{Owner, Process};

    #[test]
    fn rounds_to_a_tenth_of_a_gb() {
        assert_eq!(rounded(0), 0);
        assert_eq!(rounded(8 * GB), 8 * GB);
        assert_eq!(rounded(8 * GB + 40 * MB), 8 * GB);
        assert_eq!(rounded(GB + 100 * MB), 11 * GB / 10);
        for tenths in 0..100 {
            let bytes = rounded(tenths * GB / 10);
            assert_eq!(rounded(bytes), bytes);
            assert_eq!(
                format!("{:.1}", bytes as f64 / GB as f64),
                format!("{}.{}", tenths / 10, tenths % 10)
            );
        }
    }

    /// `rising` after samples of (seconds, MB).
    fn rising(samples: &[(u64, u64)]) -> bool {
        let start = Instant::now();
        let mut history = History::default();
        for (seconds, mb) in samples {
            history.add(start + Duration::from_secs(*seconds), mb * MB);
        }
        history.rising()
    }

    /// One sample every 5 seconds up to `end`.
    fn every_five(end: u64, mb: impl Fn(u64) -> u64) -> Vec<(u64, u64)> {
        (0..=end)
            .step_by(5)
            .map(|seconds| (seconds, mb(seconds)))
            .collect()
    }

    #[test]
    fn steady_growth_is_a_trend() {
        assert!(rising(&every_five(60, |s| 1000 + 6 * s)));
        assert!(!rising(&every_five(55, |s| 1000 + 6 * s)), "too short");
        assert!(!rising(&every_five(180, |s| 1000 + s)), "too little");
        assert!(!rising(&every_five(60, |s| 8000 + 10 * s)), "below 10 %");
        assert!(!rising(&every_five(180, |_| 1000)));
        assert!(!rising(&[]));
    }

    #[test]
    fn a_trend_ends_when_memory_is_freed_or_stays_the_same() {
        let peak = |s: u64| if s < 100 { 1000 + 20 * s } else { 2000 };
        assert!(!rising(&every_five(120, peak)));
        let flat = |s: u64| 1000 + 10 * s.min(100);
        assert!(rising(&every_five(200, flat)));
        assert!(!rising(&every_five(300, flat)));
    }

    #[test]
    fn a_pause_starts_the_history_again() {
        let mut samples = every_five(60, |_| 1000);
        samples.push((100, 3000));
        assert!(!rising(&samples));
    }

    fn full() -> UsageSnapshot {
        UsageSnapshot {
            items: Vec::new(),
            windows: BTreeMap::from([(
                "@1".to_string(),
                WindowUsage {
                    memory_bytes: GB,
                    rising: true,
                    servers: vec![DevServer {
                        name: "next".into(),
                        port: Some(3000),
                    }],
                },
            )]),
            account: Some(AccountMemory {
                used_bytes: GB,
                total_bytes: None,
            }),
            dev_servers: Some(1),
            max_dev_servers: Some(2),
            leftovers: Some(3),
            last_over: Some(4),
            limit: Some(WindowLimit {
                bytes: 8 * GB,
                closes: false,
            }),
            claude: Vec::new(),
        }
    }

    #[test]
    fn only_values_of_enabled_items_are_published() {
        let with = |items: &[InfoItem]| filtered(&full(), items.to_vec());

        assert_eq!(with(&[]), UsageSnapshot::default());
        assert_eq!(
            with(&InfoItem::ALL),
            UsageSnapshot {
                items: InfoItem::ALL.to_vec(),
                ..full()
            }
        );

        let memory = with(&[InfoItem::Memory]);
        let window = &memory.windows["@1"];
        assert_eq!((window.memory_bytes, window.rising), (GB, false));
        assert!(window.servers.is_empty());
        assert_eq!((memory.limit, memory.account), (None, None));

        let server = with(&[InfoItem::DevServer]);
        let window = &server.windows["@1"];
        assert_eq!((window.memory_bytes, window.servers.len()), (0, 1));
        assert_eq!((server.dev_servers, server.max_dev_servers), (None, None));

        let trend = with(&[InfoItem::Trend]);
        assert!(trend.windows["@1"].rising);
        assert_eq!(trend.windows["@1"].memory_bytes, GB);

        let colors = with(&[InfoItem::LimitColors]);
        assert!(colors.limit.is_some());
        assert_eq!(colors.windows["@1"].memory_bytes, GB);

        let footer = with(&[InfoItem::DevServers, InfoItem::Limit]);
        assert!(footer.windows.is_empty() && footer.limit.is_some());
        assert_eq!(footer.max_dev_servers, Some(2));
    }

    #[test]
    fn measures_again_when_the_choice_changes() {
        let worker = UsageWorker {
            shared: Arc::default(),
        };
        worker.shared.state.lock().unwrap().latest = full();
        let changed = || std::mem::take(&mut worker.shared.state.lock().unwrap().changed);

        let usage = worker.snapshot(vec![InfoItem::Leftovers], true);
        assert_eq!(usage.leftovers, Some(3));
        assert!(changed());
        worker.snapshot(vec![InfoItem::Leftovers], true);
        assert!(!changed());
        worker.snapshot(vec![InfoItem::Leftovers], false);
        assert!(changed());
        worker.snapshot(vec![InfoItem::Limit], false);
        assert!(changed());
    }

    #[test]
    fn servers_belong_to_the_window_they_run_in() {
        // Higher than any real PID, so nothing is found in /proc.
        const BASE: u32 = 1 << 30;
        let process = |pid: u32, parent: u32, args: &str| Process {
            pid: BASE + pid,
            parent: BASE + parent,
            args: args.split(' ').map(str::to_string).collect(),
            own: true,
            memory_bytes: GB,
            ..Default::default()
        };
        let pane = Owner::Pane {
            id: "a".into(),
            label: None,
            open: true,
        };
        let look = Look {
            processes: vec![
                process(10, 1, "bash"),
                process(11, 10, "node /r/.bin/next dev"),
                process(12, 11, "next-server (v15)"),
                process(20, 1, "node /r/.bin/vite"),
            ],
            owners: [10, 11, 12]
                .map(|pid| (BASE + pid, pane.clone()))
                .into_iter()
                .chain([(BASE + 20, Owner::Unknown)])
                .collect(),
            panes: vec![PaneRoot {
                pid: BASE + 10,
                window_id: "@1".into(),
                label: "main:a".into(),
            }],
        };
        let mut usage = UsageSnapshot::default();

        Collector::default().add_look(&mut usage, &look, &InfoItem::ALL, Instant::now());

        assert_eq!(usage.dev_servers, Some(2));
        assert_eq!(
            usage.windows,
            BTreeMap::from([(
                "@1".to_string(),
                WindowUsage {
                    memory_bytes: 3 * GB,
                    rising: false,
                    servers: vec![DevServer {
                        name: "next".into(),
                        port: None,
                    }],
                },
            )])
        );
    }

    #[test]
    fn exact_memory_is_kept_for_a_while() {
        let start = Instant::now();
        let mut collector = Collector {
            config: CleanupConfig {
                window_limit_gb: std::num::NonZeroU64::new(8),
                ..Default::default()
            },
            ..Default::default()
        };
        let window = |memory_bytes| Window {
            id: "@1".into(),
            label: "main:a".into(),
            memory_bytes,
            pids: Vec::new(),
            jobs: Vec::new(),
        };
        collector.exact.insert("@1".into(), (start, 5 * GB));

        let soon = start + Duration::from_secs(10);
        assert_eq!(collector.memory(&window(7 * GB), soon), 5 * GB);
        assert_eq!(collector.memory(&window(9 * GB / 2), soon), 9 * GB / 2);
        // Without processes a new measurement gives zero.
        let later = start + Duration::from_secs(15);
        assert_eq!(collector.memory(&window(7 * GB), later), 0);
        assert_eq!(collector.memory(&window(4 * GB), later), 0);
        assert_eq!(collector.memory(&window(3 * GB), later), 3 * GB);
        assert!(collector.exact.is_empty());
        assert_eq!(collector.memory(&window(4 * GB), later), 4 * GB);
    }

    #[test]
    fn the_log_is_read_again_after_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cleanup.log");
        let entry = |ts: u64| {
            format!(
                "{{\"ts\":{ts},\"action\":\"would_close\",\"kind\":\"vite\",\"pid\":7,\
                 \"owner\":\"main:a\",\"memory_bytes\":1,\
                 \"reason\":\"its window used 9.0 GB, the limit is 8.0 GB\"}}\n"
            )
        };
        let mut log = Log::default();
        assert_eq!(log.last_over(&path, 100), None);
        std::fs::write(&path, entry(50)).unwrap();
        assert_eq!(log.last_over(&path, 100), Some(50));
        std::fs::write(&path, entry(50) + &entry(90)).unwrap();
        assert_eq!(log.last_over(&path, 100), Some(90));
        assert_eq!(
            log.last_over(&path, 91 + LAST_OVER_MAX_AGE_SECS),
            None,
            "too old"
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(log.last_over(&path, 100), None);
    }

    #[test]
    fn claude_windows_follow_the_plan() {
        let window = |used, resets| crate::usage::Window {
            used_percent: used,
            window_minutes: Some(300),
            resets_at_unix: resets,
        };
        let mut snapshot = Snapshot {
            session: None,
            weekly: Some(window(Some(62), Some(200))),
            scoped: vec![ScopedWindow {
                label: "Fable".to_string(),
                window: window(Some(74), None),
            }],
            observed_at_unix: 0,
        };
        let labels = |snapshot: &Snapshot, now| {
            claude_windows(snapshot, now)
                .into_iter()
                .map(|entry| entry.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&snapshot, 100), ["7d", "7d Fable"]);
        assert_eq!(labels(&snapshot, 200), ["7d Fable"]);
        snapshot.session = Some(window(Some(5), Some(300)));
        assert_eq!(labels(&snapshot, 100), ["5h", "7d", "7d Fable"]);
        snapshot.session = Some(window(None, None));
        assert_eq!(labels(&snapshot, 100), ["7d", "7d Fable"]);
    }
}
