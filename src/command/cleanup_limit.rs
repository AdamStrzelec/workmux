//! `workmux cleanup limit`: keep each window below a memory limit.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::cleanup::{Event, format_memory, log};
use super::cleanup_timer::{UnitCommand, install_unit, remove_unit, systemctl, unit_dir};
use crate::cleanup::close::close_tree;
use crate::cleanup::limit::{self, Job, PaneRoot, Window};
use crate::cleanup::owners::{self, LivePane};
use crate::cleanup::{CleanupConfig, Owner, Process, system};
use crate::config::Config;
use crate::multiplexer::{create_backend, detect_backend};
use crate::state::StateStore;

const SERVICE: &str = "workmux-limit.service";

/// Memory grows until the job is gone, so it gets less time than a leftover.
const TERM_WAIT: Duration = Duration::from_secs(3);

/// How the reason of every log entry about the limit starts.
const REASON: &str = "its window used";

/// What a quick look at the system tells. Memory that processes share counts
/// for each of them.
pub(super) struct Look {
    pub processes: Vec<Process>,
    pub owners: HashMap<u32, Owner>,
    pub panes: Vec<PaneRoot>,
}

/// See [`system::processes_light`] for `at_least_exact`.
pub(super) fn look(at_least_exact: bool) -> Result<Look> {
    let panes: Vec<PaneRoot> = create_backend(detect_backend())
        .get_all_live_pane_info()
        .unwrap_or_default()
        .into_values()
        .filter_map(|pane| {
            Some(PaneRoot {
                pid: pane.pid?,
                window_id: pane.window_id?,
                label: format!("{}:{}", pane.session?, pane.window?),
            })
        })
        .collect();
    let processes = system::processes_light(at_least_exact)?;
    let live: Vec<LivePane> = panes
        .iter()
        .map(|pane| LivePane {
            pid: pane.pid,
            label: pane.label.clone(),
        })
        .collect();
    let owners = owners::find_in_panes(&processes, &live);
    Ok(Look {
        processes,
        owners,
        panes,
    })
}

/// The windows and their memory. Only the ones that may be over `limit` are
/// measured exactly, the others show an upper bound.
fn scan(limit: u64) -> Result<(Vec<Process>, Vec<Window>)> {
    // Without agent states an agent might be taken for something to close.
    let agents: HashSet<u32> = StateStore::open_read_only()?
        .list_all_agents()
        .context("cannot read agent states")?
        .into_iter()
        .filter_map(|agent| agent.owner)
        .filter(|owner| owner.is_alive())
        .map(|owner| owner.pid)
        .collect();
    let mut look = look(true)?;
    let windows = limit::measured_windows(
        &mut look.processes,
        &look.owners,
        &look.panes,
        &agents,
        limit,
        system::memory,
    );
    Ok((look.processes, windows))
}

/// Time of the last entry about the limit in the text of the cleanup log.
pub(super) fn last_over(log: &str) -> Option<u64> {
    log.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Event>(line).ok())
        .find(|event| event.reason.starts_with(REASON))
        .map(|event| event.ts)
}

/// Show each window next to the limit.
pub fn show(json: bool) -> Result<()> {
    let config = Config::global_cleanup_config()?;
    // Everything is measured exactly to be shown.
    let (_, windows) = scan(0)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&windows)?);
        return Ok(());
    }
    print!("{}", render(&windows, config.window_limit_bytes()));
    println!("\nWatcher: {}", watcher_state()?);
    println!("Mode: {}", mode(&config));
    Ok(())
}

fn render(windows: &[Window], limit: Option<u64>) -> String {
    let mut out = match limit {
        Some(limit) => format!("Limit per window: {}\n", format_memory(limit)),
        None => "No limit. Set `cleanup.window_limit_gb` in the global config.\n".to_string(),
    };
    if windows.is_empty() {
        out.push_str("No windows found.\n");
    }
    for window in windows {
        let over = limit.is_some_and(|limit| window.memory_bytes > limit);
        out.push_str(&format!(
            "\n  {:>8}  {}{}\n",
            format_memory(window.memory_bytes),
            window.label,
            if over { "  OVER THE LIMIT" } else { "" },
        ));
        for job in window.jobs.iter().take(3) {
            out.push_str(&format!(
                "    {:>8}  {} {}\n",
                format_memory(job.memory_bytes),
                job.pid,
                job.command
            ));
        }
    }
    out
}

fn mode(config: &CleanupConfig) -> &'static str {
    if config.window_limit_gb.is_none() {
        "no limit"
    } else if config.window_limit_close {
        "closes the largest command of a window over the limit"
    } else {
        "only writes to the log"
    }
}

fn watcher_state() -> Result<String> {
    if !unit_dir()?.join(SERVICE).exists() {
        return Ok("not installed".into());
    }
    systemctl(&["show", SERVICE, "--value", "-p", "ActiveState"])
}

/// Watch until stopped.
pub fn watch() -> Result<()> {
    let mut watcher = Watcher::default();
    let mut last_error = String::new();
    loop {
        // The config is read every time, so changes need no restart.
        let delay = match watcher.tick() {
            Ok(delay) => {
                last_error.clear();
                delay
            }
            Err(error) => {
                let error = format!("{error:#}");
                if error != last_error {
                    eprintln!("{error}");
                    last_error = error;
                }
                Duration::from_secs(10)
            }
        };
        std::thread::sleep(delay);
    }
}

#[derive(Default)]
struct Watcher {
    /// Windows that were over the limit in the previous look.
    over: HashSet<String>,
    /// Jobs already logged as `would_close` or `failed`, with their window.
    /// They are left alone until the window is below the limit again.
    logged: HashSet<(String, u32, String)>,
    /// The value of `window_limit_close` in the previous look.
    closing: bool,
}

impl Watcher {
    fn tick(&mut self) -> Result<Duration> {
        let config = Config::global_cleanup_config()?;
        let Some(limit) = config.window_limit_bytes() else {
            *self = Self::default();
            return Ok(Duration::from_secs(10));
        };
        self.set_closing(config.window_limit_close);
        let (processes, windows) = scan(limit)?;
        let used = windows.first().map_or(0, |window| window.memory_bytes);
        if let Some((window, job)) = self.choose(&windows, limit) {
            self.act(&config, limit, window, job, &processes)?;
        }
        Ok(delay(used, limit))
    }

    fn set_closing(&mut self, closing: bool) {
        if closing != self.closing {
            // What was only logged so far can now be closed.
            self.logged.clear();
            self.closing = closing;
        }
    }

    /// The job to close now. A window has to be over the limit twice in a row,
    /// so that a short peak does not count.
    fn choose<'a>(&mut self, windows: &'a [Window], limit: u64) -> Option<(&'a Window, &'a Job)> {
        let over: HashSet<String> = windows
            .iter()
            .filter(|window| window.memory_bytes > limit)
            .map(|window| window.id.clone())
            .collect();
        self.logged.retain(|(window, ..)| over.contains(window));
        let before = std::mem::replace(&mut self.over, over);
        windows
            .iter()
            .filter(|window| before.contains(&window.id))
            .filter_map(|window| Some((window, window.to_close(limit)?)))
            .find(|(window, job)| !self.logged.contains(&key(window, job)))
    }

    fn act(
        &mut self,
        config: &CleanupConfig,
        limit: u64,
        window: &Window,
        job: &Job,
        processes: &[Process],
    ) -> Result<()> {
        let event = |action: &str, error: Option<String>| {
            let event = Event {
                ts: super::cleanup::now(),
                action: action.into(),
                kind: job.command.clone(),
                pid: job.pid,
                owner: window.label.clone(),
                memory_bytes: job.memory_bytes,
                reason: format!(
                    "{REASON} {}, the limit is {}",
                    format_memory(window.memory_bytes),
                    format_memory(limit)
                ),
                error,
            };
            println!("{}", event.describe());
            log(&event)
        };
        if !config.window_limit_close {
            self.logged.insert(key(window, job));
            return event("would_close", None);
        }
        match close_tree(job.pid, &job.started, &job.pids, processes, TERM_WAIT) {
            Ok(true) => event("closed", None),
            Ok(false) => Ok(()),
            Err(error) => {
                self.logged.insert(key(window, job));
                event("failed", Some(format!("{error:#}")))
            }
        }
    }
}

fn key(window: &Window, job: &Job) -> (String, u32, String) {
    (window.id.clone(), job.pid, job.started.clone())
}

/// Look more often the closer the largest window is to the limit.
fn delay(used: u64, limit: u64) -> Duration {
    let percent = used.saturating_mul(100) / limit.max(1);
    Duration::from_secs(match percent {
        0..50 => 10,
        50..80 => 3,
        _ => 1,
    })
}

pub fn install() -> Result<()> {
    let config = Config::global_cleanup_config()?;
    let Some(limit) = config.window_limit_bytes() else {
        bail!("set `cleanup.window_limit_gb` in the global config first");
    };
    install_unit(
        SERVICE,
        &UnitCommand {
            description: "Keep tmux windows below a memory limit",
            service: "Restart=on-failure\nRestartSec=10\n",
            arguments: "cleanup limit watch",
            install: "\n[Install]\nWantedBy=default.target\n",
        },
    )?;
    systemctl(&["enable", SERVICE])?;
    systemctl(&["restart", SERVICE])?;
    println!("Watching windows, limit {} each.", format_memory(limit));
    println!("Mode: {}", mode(&config));
    println!("See `workmux cleanup limit` and `workmux cleanup log`.");
    Ok(())
}

pub fn remove() -> Result<()> {
    if remove_unit(&[SERVICE], SERVICE)? {
        println!("The watcher was removed.");
    } else {
        println!("The watcher is not installed.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: &str, memory_bytes: u64) -> Window {
        Window {
            id: id.into(),
            label: format!("main:{id}"),
            memory_bytes,
            pids: vec![7],
            jobs: vec![Job {
                pid: 7,
                started: "1".into(),
                command: "npm run dev".into(),
                memory_bytes: memory_bytes / 2,
                pids: vec![7],
            }],
        }
    }

    #[test]
    fn a_short_peak_does_not_count() {
        let mut watcher = Watcher::default();
        assert!(watcher.choose(&[window("@1", 200)], 100).is_none());
        assert!(watcher.choose(&[window("@1", 90)], 100).is_none());
        assert!(watcher.choose(&[window("@1", 200)], 100).is_none());
        // Another window being over does not count for this one.
        assert!(watcher.choose(&[window("@2", 200)], 100).is_none());
        let windows = [window("@2", 200)];
        assert_eq!(watcher.choose(&windows, 100).unwrap().1.pid, 7);
    }

    #[test]
    fn a_job_is_logged_again_only_after_the_window_was_fine() {
        let mut watcher = Watcher::default();
        let over = [window("@1", 200)];
        watcher.choose(&over, 100);
        assert!(watcher.choose(&over, 100).is_some());
        watcher.logged.insert(key(&over[0], &over[0].jobs[0]));
        assert!(watcher.choose(&over, 100).is_none());
        watcher.choose(&[window("@1", 50)], 100);
        watcher.choose(&over, 100);
        assert!(watcher.choose(&over, 100).is_some());
    }

    #[test]
    fn a_logged_job_can_be_closed_once_closing_is_turned_on() {
        let mut watcher = Watcher::default();
        let over = [window("@1", 200)];
        watcher.choose(&over, 100);
        watcher.logged.insert(key(&over[0], &over[0].jobs[0]));
        watcher.set_closing(false);
        assert!(watcher.choose(&over, 100).is_none());
        watcher.set_closing(true);
        assert!(watcher.choose(&over, 100).is_some());
    }

    #[test]
    fn finds_the_newest_log_entry_about_the_limit() {
        let line = |ts: u64, reason: &str| {
            let event = Event {
                ts,
                action: "would_close".into(),
                kind: "npm run dev".into(),
                pid: 7,
                owner: "main:a".into(),
                memory_bytes: 1,
                reason: reason.into(),
                error: None,
            };
            serde_json::to_string(&event).unwrap()
        };
        let over = format!("{REASON} 9.0 GB, the limit is 8.0 GB");
        let log = [
            line(10, &over),
            line(20, &over),
            line(30, "its pane is closed"),
            "{\"ts\": 40, \"rea".to_string(),
        ]
        .join("\n");
        assert_eq!(last_over(&log), Some(20));
        assert_eq!(last_over(&line(30, "its pane is closed")), None);
        assert_eq!(last_over(""), None);
    }

    #[test]
    fn looks_more_often_near_the_limit() {
        let seconds = |used| delay(used, 1000).as_secs();
        assert_eq!([seconds(499), seconds(500), seconds(800)], [10, 3, 1]);
        assert_eq!(seconds(5000), 1);
    }

    #[test]
    fn marks_windows_over_the_limit() {
        const GB: u64 = 1024 * 1024 * 1024;
        let windows = [window("@1", 9 * GB), window("@2", GB)];
        let text = render(&windows, Some(8 * GB));
        assert!(text.contains("9.0 GB  main:@1  OVER THE LIMIT\n"));
        assert!(text.contains("4.5 GB  7 npm run dev\n"));
        assert!(text.contains("1.0 GB  main:@2\n"));
        assert!(render(&windows, None).starts_with("No limit."));
    }
}
