//! `workmux cleanup`: show and close what agents left running.

use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::cleanup::close::close;
use crate::cleanup::history::History;
use crate::cleanup::owners::{self, ProviderFailure};
use crate::cleanup::policy::{self, Finding, Verdict};
use crate::cleanup::{Process, Usage, system, usage};
use crate::config::Config;
use crate::util::format_elapsed_secs;

/// Owners listed in the text output.
const TOP_OWNERS: usize = 10;
const MAX_LOG_BYTES: u64 = 1024 * 1024;

#[derive(Serialize)]
struct Report {
    findings: Vec<Finding>,
    usage: Vec<Usage>,
    failed_providers: Vec<ProviderFailure>,
}

fn scan(min_age_secs: u64) -> Result<(Vec<Process>, Report)> {
    let providers = Config::global_providers_config()?.owners;
    let processes = system::processes()?;
    let (owners, failed_providers) = owners::find(&processes, &providers);
    let in_use = match owners::working_agents() {
        Ok(agents) => owners::used_by_agents(&processes, &owners, &agents),
        // Without agent states every server may belong to a working agent.
        Err(error) => {
            tracing::warn!("cannot read agent states: {error:#}");
            processes.iter().map(|p| p.pid).collect()
        }
    };
    let mut findings = policy::findings(&processes, &owners, &in_use, min_age_secs);
    if !failed_providers.is_empty() {
        policy::hold(&mut findings);
    }
    // Never end the program that runs this command.
    let me = std::process::id();
    findings.retain(|f| !f.pids.contains(&me));
    let report = Report {
        findings,
        usage: usage(&processes, &owners),
        failed_providers,
    };
    Ok((processes, report))
}

pub fn report(min_age_secs: u64, json: bool) -> Result<()> {
    let (_, report) = scan(min_age_secs)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report));
    }
    Ok(())
}

/// How many processes `workmux cleanup close` would close.
pub(super) fn count_leftovers(min_age_secs: u64) -> Result<usize> {
    let (_, report) = scan(min_age_secs)?;
    Ok(choose(report.findings, &[])?.len())
}

/// Close what was left behind, or the listed findings of any kind.
pub fn close_now(min_age_secs: u64, pids: &[u32], yes: bool) -> Result<()> {
    let (_, report) = scan(min_age_secs)?;
    for failure in &report.failed_providers {
        eprintln!("Provider '{}' failed: {}", failure.provider, failure.error);
    }
    let chosen = choose(report.findings, pids)?;
    if chosen.is_empty() {
        println!("Nothing left behind.");
        return Ok(());
    }
    println!("To close:");
    chosen.iter().for_each(|f| print!("{}", line(f)));
    if !yes && !confirmed()? {
        println!("Nothing was closed.");
        return Ok(());
    }

    let mut failed = 0;
    for finding in &chosen {
        match close_if_unchanged(finding, min_age_secs) {
            Ok(true) => {
                println!("Closed {} {}", finding.kind.label(), finding.pid);
                log(&Event::new("closed", finding, None))?;
            }
            Ok(false) => println!("Skipped {}: it changed or is gone", finding.pid),
            Err(error) => {
                failed += 1;
                eprintln!("Could not close {}: {error:#}", finding.pid);
                log(&Event::new("failed", finding, Some(format!("{error:#}"))))?;
            }
        }
    }
    if failed > 0 {
        bail!("could not close {failed} of {}", chosen.len());
    }
    Ok(())
}

fn choose(findings: Vec<Finding>, pids: &[u32]) -> Result<Vec<Finding>> {
    if pids.is_empty() {
        return Ok(findings
            .into_iter()
            .filter(|f| f.verdict == Verdict::Close)
            .collect());
    }
    let known: HashSet<u32> = findings.iter().map(|f| f.pid).collect();
    if let Some(pid) = pids.iter().find(|pid| !known.contains(pid)) {
        bail!("process {pid} is not in the report of `workmux cleanup`");
    }
    Ok(findings
        .into_iter()
        .filter(|f| pids.contains(&f.pid))
        .collect())
}

fn confirmed() -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("pass --yes to close without a question");
    }
    print!("Close them? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Look again right before closing: someone may have opened the page of a dev
/// server since the report.
fn close_if_unchanged(finding: &Finding, min_age_secs: u64) -> Result<bool> {
    let (processes, report) = scan(min_age_secs)?;
    let current = report.findings.iter().find(|f| {
        f.pid == finding.pid && f.started == finding.started && f.verdict == finding.verdict
    });
    current.map_or(Ok(false), |current| close(current, &processes))
}

/// One run of the timer.
pub fn auto(min_age_secs: u64) -> Result<()> {
    let config = Config::global_cleanup_config()?;
    let dir = crate::xdg::state_dir()?.join("cleanup");
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let lock = std::fs::File::create(dir.join("lock"))?;
    if lock.try_lock().is_err() {
        println!("Another run is in progress.");
        return Ok(());
    }

    let (_, report) = scan(min_age_secs)?;
    for failure in &report.failed_providers {
        eprintln!("Provider '{}' failed: {}", failure.provider, failure.error);
    }
    let path = dir.join("history.json");
    let mut history = load_history(&path);
    history.update(&report.findings, now());

    let mut result = Ok(());
    for finding in &report.findings {
        let Some(wait) = config.wait_secs(finding.verdict) else {
            continue;
        };
        if history.seen_secs(finding) < wait {
            continue;
        }
        if !config.auto_close {
            if history.report_once(finding) {
                print!("Would close:{}", line(finding));
                log(&Event::new("would_close", finding, None))?;
            }
            continue;
        }
        match close_if_unchanged(finding, min_age_secs) {
            Ok(true) => {
                print!("Closed:{}", line(finding));
                log(&Event::new("closed", finding, None))?;
            }
            Ok(false) => {}
            Err(error) => {
                if history.report_once(finding) {
                    log(&Event::new("failed", finding, Some(format!("{error:#}"))))?;
                }
                result = Err(error.context(format!("could not close {}", finding.pid)));
            }
        }
    }
    save_history(&path, &history)?;
    result
}

fn load_history(path: &Path) -> History {
    // Starting over only makes the next run wait longer.
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_history(path: &Path, history: &History) -> Result<()> {
    let partial = path.with_extension("json.tmp");
    std::fs::write(&partial, serde_json::to_vec(history)?)?;
    std::fs::rename(&partial, path).with_context(|| format!("cannot write {}", path.display()))
}

/// One line of the cleanup log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Event {
    pub ts: u64,
    pub action: String,
    pub kind: String,
    pub pid: u32,
    pub owner: String,
    pub memory_bytes: u64,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Event {
    fn new(action: &str, finding: &Finding, error: Option<String>) -> Self {
        Self {
            ts: now(),
            action: action.into(),
            kind: finding.kind.label().into(),
            pid: finding.pid,
            owner: finding.owner.describe(),
            memory_bytes: finding.memory_bytes,
            reason: finding.reason.into(),
            error,
        }
    }

    pub fn describe(&self) -> String {
        let error = self
            .error
            .as_ref()
            .map(|error| format!(" ({error})"))
            .unwrap_or_default();
        format!(
            "{}  {:<11}  {:>8}  {} {}, {}: {}{error}",
            format_local(self.ts),
            self.action.replace('_', " "),
            format_memory(self.memory_bytes),
            self.kind,
            self.pid,
            self.owner,
            self.reason,
        )
    }
}

pub(super) fn log_path() -> Result<PathBuf> {
    Ok(crate::xdg::state_dir()?.join("cleanup.log"))
}

pub(super) fn log(event: &Event) -> Result<()> {
    let path = log_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::errlog::trim(&path, MAX_LOG_BYTES)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    writeln!(file, "{}", serde_json::to_string(event)?)?;
    Ok(())
}

pub fn show_log(last: usize, json: bool) -> Result<()> {
    let text = std::fs::read_to_string(log_path()?).unwrap_or_default();
    let events: Vec<Event> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let events = &events[events.len().saturating_sub(last)..];
    if json {
        println!("{}", serde_json::to_string_pretty(events)?);
    } else if events.is_empty() {
        println!("Nothing was closed or marked for closing yet.");
    } else {
        events.iter().for_each(|e| println!("{}", e.describe()));
    }
    Ok(())
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// `YYYY-MM-DD HH:MM` in the local time zone.
pub(crate) fn format_local(ts: u64) -> String {
    let Ok(time) = libc::time_t::try_from(ts) else {
        return ts.to_string();
    };
    // SAFETY: an all-zero `tm` is valid, and localtime_r only writes to it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        return ts.to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

fn render(report: &Report) -> String {
    let mut out = String::new();
    let (close, watch): (Vec<_>, Vec<_>) = report
        .findings
        .iter()
        .partition(|f| f.verdict == Verdict::Close);

    for failure in &report.failed_providers {
        out.push_str(&format!(
            "Provider '{}' failed: {}\n",
            failure.provider, failure.error
        ));
    }
    if !report.failed_providers.is_empty() {
        out.push_str("Until it works, nothing counts as left behind.\n\n");
    }

    if close.is_empty() {
        out.push_str("Nothing left behind.\n");
    } else {
        let total = close.iter().map(|f| f.memory_bytes).sum();
        out.push_str(&format!("Left behind ({}):\n", format_memory(total)));
        close.iter().for_each(|f| out.push_str(&line(f)));
        out.push_str("Close them with `workmux cleanup close`.\n");
    }
    if !watch.is_empty() {
        out.push_str("\nCheck yourself:\n");
        watch.iter().for_each(|f| out.push_str(&line(f)));
        out.push_str("Close one with `workmux cleanup close <PID>`.\n");
    }

    out.push_str("\nMemory by owner:\n");
    for usage in report.usage.iter().take(TOP_OWNERS) {
        out.push_str(&format!(
            "  {:>8}  {} ({} {})\n",
            format_memory(usage.memory_bytes),
            usage.owner.describe(),
            usage.processes,
            if usage.processes == 1 {
                "process"
            } else {
                "processes"
            },
        ));
    }
    out
}

fn line(finding: &Finding) -> String {
    let ports = finding
        .ports
        .iter()
        .map(|port| format!(" :{port}"))
        .collect::<String>();
    format!(
        "  {:>8}  {} {}{}, {}, {}: {}\n",
        format_memory(finding.memory_bytes),
        finding.kind.label(),
        finding.pid,
        ports,
        format_elapsed_secs(finding.age_secs),
        finding.owner.describe(),
        finding.reason,
    )
}

pub(super) fn format_memory(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes >= 1024 * MB {
        format!("{:.1} GB", bytes as f64 / (1024 * MB) as f64)
    } else {
        format!("{} MB", bytes / MB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleanup::Owner;
    use crate::cleanup::policy::test_finding;

    #[test]
    fn renders_both_sections() {
        let text = render(&Report {
            findings: vec![
                test_finding(Verdict::Close, 7),
                test_finding(Verdict::Idle, 8),
                test_finding(Verdict::Watch, 9),
            ],
            usage: vec![Usage {
                owner: Owner::Unknown,
                memory_bytes: 5 * 1024 * 1024,
                processes: 1,
            }],
            failed_providers: Vec::new(),
        });
        assert!(text.starts_with("Left behind (1.5 GB):\n"));
        assert!(text.contains("dev server 7 :3000, 2h, closed pane aa: its pane is closed\n"));
        assert!(text.contains("Check yourself:\n    1.5 GB  dev server 8"));
        assert!(text.contains("5 MB  unknown (1 process)\n"));
    }

    #[test]
    fn says_when_nothing_is_left() {
        let text = render(&Report {
            findings: Vec::new(),
            usage: Vec::new(),
            failed_providers: Vec::new(),
        });
        assert!(text.starts_with("Nothing left behind.\n"));
        assert!(!text.contains("Check yourself"));
    }

    #[test]
    fn names_the_provider_that_failed() {
        let text = render(&Report {
            findings: Vec::new(),
            usage: Vec::new(),
            failed_providers: vec![ProviderFailure {
                provider: "runner".into(),
                error: "exited with code 4".into(),
            }],
        });
        assert!(text.starts_with("Provider 'runner' failed: exited with code 4\n"));
    }

    #[test]
    fn closing_takes_only_leftovers_unless_a_pid_is_named() {
        let findings = || {
            vec![
                test_finding(Verdict::Close, 7),
                test_finding(Verdict::Idle, 8),
                test_finding(Verdict::Watch, 9),
            ]
        };
        let pids = |chosen: Vec<Finding>| chosen.iter().map(|f| f.pid).collect::<Vec<_>>();
        assert_eq!(pids(choose(findings(), &[]).unwrap()), [7]);
        assert_eq!(pids(choose(findings(), &[9]).unwrap()), [9]);
        assert!(choose(findings(), &[7, 10]).is_err());
    }

    #[test]
    fn log_line_has_date_and_reason() {
        let mut event = Event::new("would_close", &test_finding(Verdict::Close, 7), None);
        event.ts = 1_800_000_000;
        let text = event.describe();
        assert!(text.starts_with("2027-01-1"), "{text}");
        assert!(
            text.ends_with(
                "would close    1.5 GB  dev server 7, closed pane aa: its pane is closed"
            )
        );
    }
}
