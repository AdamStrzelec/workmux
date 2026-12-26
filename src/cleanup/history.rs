//! Remembers findings between runs of `workmux cleanup auto`.
//!
//! One scan cannot tell how long ago a pane was closed or a server was last
//! used. A finding is acted on only after consecutive runs kept seeing it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::policy::{Finding, Verdict};

/// Longest pause between two runs that still counts as continuous. After a
/// longer one nobody knows what happened in between.
const MAX_GAP_SECS: u64 = 15 * 60;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct History {
    entries: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    since: u64,
    last: u64,
    /// Already written to the log as something that would be closed.
    #[serde(default)]
    reported: bool,
}

impl History {
    /// Record the findings of a run at `now` and forget everything else.
    pub fn update(&mut self, findings: &[Finding], now: u64) {
        let previous = std::mem::take(&mut self.entries);
        for finding in findings.iter().filter(|f| f.verdict != Verdict::Watch) {
            let key = key(finding);
            let entry = match previous.get(&key) {
                Some(entry) if entry.last <= now && now - entry.last <= MAX_GAP_SECS => Entry {
                    last: now,
                    ..entry.clone()
                },
                _ => Entry {
                    since: now,
                    last: now,
                    reported: false,
                },
            };
            self.entries.insert(key, entry);
        }
    }

    /// How long consecutive runs have seen this finding.
    pub fn seen_secs(&self, finding: &Finding) -> u64 {
        self.entries
            .get(&key(finding))
            .map_or(0, |entry| entry.last - entry.since)
    }

    /// Whether this is the first call for the finding.
    pub fn report_once(&mut self, finding: &Finding) -> bool {
        self.entries
            .get_mut(&key(finding))
            .is_some_and(|entry| !std::mem::replace(&mut entry.reported, true))
    }
}

fn key(finding: &Finding) -> String {
    format!("{}:{}:{:?}", finding.pid, finding.started, finding.verdict)
}

#[cfg(test)]
mod tests {
    use super::super::policy::test_finding;
    use super::*;

    const MINUTE: u64 = 60;

    #[test]
    fn time_adds_up_only_over_consecutive_runs() {
        let finding = test_finding(Verdict::Close, 7);
        let found = std::slice::from_ref(&finding);
        let mut history = History::default();

        history.update(found, 1000);
        assert_eq!(history.seen_secs(&finding), 0);
        history.update(found, 1000 + 5 * MINUTE);
        assert_eq!(history.seen_secs(&finding), 5 * MINUTE);

        history.update(&[], 1000 + 10 * MINUTE);
        history.update(found, 1000 + 15 * MINUTE);
        assert_eq!(history.seen_secs(&finding), 0, "it was gone for one run");
    }

    #[test]
    fn long_pause_or_clock_change_starts_over() {
        let finding = test_finding(Verdict::Idle, 7);
        let found = std::slice::from_ref(&finding);
        for next in [1000 + 16 * MINUTE, 500] {
            let mut history = History::default();
            history.update(found, 1000);
            history.update(found, next);
            assert_eq!(history.seen_secs(&finding), 0);
        }
    }

    #[test]
    fn reused_pid_and_changed_verdict_are_new_findings() {
        let finding = test_finding(Verdict::Idle, 7);
        let mut reused = finding.clone();
        reused.started = "other".into();
        let closed = test_finding(Verdict::Close, 7);
        let mut history = History::default();
        history.update(&[finding], 1000);
        for other in [reused, closed] {
            history.update(std::slice::from_ref(&other), 1060);
            assert_eq!(history.seen_secs(&other), 0);
        }
    }

    #[test]
    fn watched_findings_are_not_remembered() {
        let finding = test_finding(Verdict::Watch, 7);
        let mut history = History::default();
        history.update(std::slice::from_ref(&finding), 1000);
        assert!(history.entries.is_empty());
        assert!(!history.report_once(&finding));
    }

    #[test]
    fn reports_once_while_it_stays() {
        let finding = test_finding(Verdict::Close, 7);
        let found = std::slice::from_ref(&finding);
        let mut history = History::default();
        history.update(found, 1000);
        assert!(history.report_once(&finding));
        history.update(found, 1060);
        assert!(!history.report_once(&finding));
    }
}
