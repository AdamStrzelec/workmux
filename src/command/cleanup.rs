//! `workmux cleanup`: show what agents left running. Closes nothing.

use anyhow::Result;
use serde::Serialize;

use crate::cleanup::owners::{self, ProviderFailure};
use crate::cleanup::policy::{self, Finding, Verdict};
use crate::cleanup::{Usage, system, usage};
use crate::config::Config;
use crate::util::format_elapsed_secs;

/// Owners listed in the text output.
const TOP_OWNERS: usize = 10;

#[derive(Serialize)]
struct Report {
    findings: Vec<Finding>,
    usage: Vec<Usage>,
    failed_providers: Vec<ProviderFailure>,
}

pub fn run(min_age_secs: u64, json: bool) -> Result<()> {
    let providers = Config::global_providers_config()?.owners;
    let processes = system::processes()?;
    let (owners, failed_providers) = owners::find(&processes, &providers);
    let mut findings = policy::findings(&processes, &owners, min_age_secs);
    if !failed_providers.is_empty() {
        policy::hold(&mut findings);
    }
    let report = Report {
        findings,
        usage: usage(&processes, &owners),
        failed_providers,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report));
    }
    Ok(())
}

fn render(report: &Report) -> String {
    let mut out = String::new();
    let of = |verdict| {
        report
            .findings
            .iter()
            .filter(move |f| f.verdict == verdict)
            .collect::<Vec<_>>()
    };
    let (close, watch) = (of(Verdict::Close), of(Verdict::Watch));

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
    }
    if !watch.is_empty() {
        out.push_str("\nCheck yourself:\n");
        watch.iter().for_each(|f| out.push_str(&line(f)));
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
    out.push_str("\nThis is a report. No process was closed.\n");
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

fn format_memory(bytes: u64) -> String {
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
    use crate::cleanup::policy::Kind;

    fn finding(verdict: Verdict, pid: u32) -> Finding {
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

    #[test]
    fn renders_both_sections() {
        let text = render(&Report {
            findings: vec![finding(Verdict::Close, 7), finding(Verdict::Watch, 8)],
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
}
