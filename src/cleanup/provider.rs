//! External owner providers: programs that know who a process belongs to when
//! workmux does not, such as another agent runner.
//!
//! A provider reads one [`Request`] as JSON on stdin and writes one [`Reply`]
//! as JSON on stdout. It exits non-zero when it cannot answer. Providers only
//! describe processes; workmux alone decides what to do with them.
//!
//! The protocol version must match exactly and changes only when the format
//! does.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::Process;

pub const PROTOCOL: u32 = 1;
/// The only verb so far. Providers must fail on verbs they do not know.
pub const LIST: &str = "list";

const DEFAULT_TIMEOUT_SECS: u64 = 5;
const MAX_REPLY_BYTES: u64 = 4 * 1024 * 1024;

/// `providers` section of the global config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvidersConfig {
    /// Programs that tell which processes belong to other tools.
    #[serde(default)]
    pub owners: Vec<ProviderConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub name: String,
    /// Shell command that starts the provider.
    pub command: String,
    /// Seconds to wait for an answer. Default 5.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

impl ProviderConfig {
    fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).max(1))
    }
}

#[derive(Debug, Serialize)]
pub struct Request<'a> {
    pub protocol: u32,
    pub verb: &'a str,
    pub processes: Vec<RequestProcess<'a>>,
}

/// What a provider learns about a process. Arguments are left out because they
/// may contain secrets.
#[derive(Debug, Serialize)]
pub struct RequestProcess<'a> {
    pub pid: u32,
    pub started: &'a str,
    pub parent: u32,
    pub name: &'a str,
    pub unit: Option<&'a str>,
}

impl<'a> Request<'a> {
    pub fn list(processes: &'a [Process]) -> Self {
        Self {
            protocol: PROTOCOL,
            verb: LIST,
            processes: processes
                .iter()
                .filter(|p| p.own)
                .map(|p| RequestProcess {
                    pid: p.pid,
                    started: &p.started,
                    parent: p.parent,
                    name: &p.name,
                    unit: p.unit.as_deref(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Reply {
    pub protocol: u32,
    pub owners: Vec<Claim>,
}

/// Processes that a provider recognises as belonging to one owner.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Claim {
    /// Unique within the reply.
    pub id: String,
    /// Shown to people.
    pub label: String,
    pub state: ClaimState,
    /// Descendants belong to the same owner unless another claim lists them.
    pub pids: Vec<u32>,
}

/// Ordered from the most to the least protective.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimState {
    /// Still needed.
    Working,
    /// The owner is there but not doing anything.
    Idle,
    /// The provider knows the process but not whether it is needed.
    Unknown,
    /// The owner is done and nothing waits for the process.
    Finished,
}

/// The provider reported a failure through its exit code.
#[derive(Debug)]
pub struct Exited(String);

impl std::fmt::Display for Exited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Exited {}

/// Ask a provider who owns `processes`.
pub fn ask(config: &ProviderConfig, processes: &[Process]) -> Result<Vec<Claim>> {
    let request = Request::list(processes);
    let output = call(config, &request)?;
    parse_reply(&output, &request)
}

/// Run the provider with `request` and return its standard output.
pub fn call(config: &ProviderConfig, request: &Request) -> Result<Vec<u8>> {
    let input = serde_json::to_vec(request)?;
    let deadline = Instant::now() + config.timeout();
    let mut child = Command::new("sh")
        .args(["-c", &config.command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own group, so that a timeout also ends what it started.
        .process_group(0)
        .spawn()
        .context("could not be started")?;
    let group = nix::unistd::Pid::from_raw(i32::try_from(child.id())?);

    let mut stdin = child.stdin.take().context("no stdin")?;
    thread::spawn(move || {
        // The provider may answer without reading everything.
        let _ = stdin.write_all(&input);
    });
    let stdout = read_in_background(child.stdout.take().context("no stdout")?);
    let stderr = read_in_background(child.stderr.take().context("no stderr")?);

    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(5));
    };
    // Whatever is left in the group would keep the pipes open.
    let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
    let Some(status) = status else {
        let _ = child.wait();
        bail!("gave no answer within {}s", config.timeout().as_secs());
    };

    let read = |output: mpsc::Receiver<Vec<u8>>| {
        output
            .recv_timeout(Duration::from_secs(1))
            .context("kept its output open after it exited")
    };
    let (stdout, stderr) = (read(stdout)?, read(stderr)?);
    if !status.success() {
        let Some(code) = status.code() else {
            bail!("was killed by signal {}", status.signal().unwrap_or(0));
        };
        let stderr = String::from_utf8_lossy(&stderr);
        match stderr.lines().rfind(|line| !line.trim().is_empty()) {
            Some(line) => bail!(Exited(format!("exited with code {code}: {}", line.trim()))),
            None => bail!(Exited(format!("exited with code {code}"))),
        }
    }
    ensure!(
        stdout.len() as u64 <= MAX_REPLY_BYTES,
        "answered with more than {} MB",
        MAX_REPLY_BYTES / 1024 / 1024
    );
    Ok(stdout)
}

fn read_in_background(source: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut output = Vec::new();
        let _ = source.take(MAX_REPLY_BYTES + 1).read_to_end(&mut output);
        let _ = send.send(output);
    });
    receive
}

/// Parse a reply and check it against the request.
pub fn parse_reply(output: &[u8], request: &Request) -> Result<Vec<Claim>> {
    ensure!(
        !output.trim_ascii().is_empty(),
        "printed nothing on standard output"
    );
    let reply: Reply = serde_json::from_slice(output).context("invalid reply")?;
    ensure!(
        reply.protocol == PROTOCOL,
        "speaks protocol {}, workmux needs {PROTOCOL}",
        reply.protocol
    );

    let known: HashSet<u32> = request.processes.iter().map(|p| p.pid).collect();
    let (mut ids, mut pids) = (HashSet::new(), HashSet::new());
    for claim in &reply.owners {
        ensure!(!claim.id.trim().is_empty(), "an owner has an empty id");
        ensure!(
            !claim.label.trim().is_empty(),
            "owner '{}' has an empty label",
            claim.id
        );
        ensure!(
            ids.insert(&claim.id),
            "owner '{}' is listed twice",
            claim.id
        );
        for pid in &claim.pids {
            ensure!(
                known.contains(pid),
                "owner '{}' lists process {pid}, which was not in the request",
                claim.id
            );
            ensure!(pids.insert(pid), "process {pid} has more than one owner");
        }
    }
    Ok(reply.owners)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(command: &str) -> ProviderConfig {
        ProviderConfig {
            name: "test".into(),
            command: command.into(),
            timeout_secs: Some(1),
        }
    }

    fn process(pid: u32) -> Process {
        Process {
            pid,
            own: true,
            started: "5".into(),
            args: vec!["--token=secret".into()],
            unit: Some("job.scope".into()),
            ..Default::default()
        }
    }

    fn parse(reply: &str) -> Result<Vec<Claim>> {
        parse_reply(reply.as_bytes(), &Request::list(&[process(7), process(8)]))
    }

    fn error(result: Result<impl std::fmt::Debug>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[test]
    fn request_hides_arguments_and_foreign_processes() {
        let foreign = Process {
            pid: 9,
            ..Default::default()
        };
        let json = serde_json::to_value(Request::list(&[process(7), foreign])).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "protocol": 1,
                "verb": "list",
                "processes": [
                    {"pid": 7, "started": "5", "parent": 0, "name": "", "unit": "job.scope"}
                ],
            })
        );
    }

    #[test]
    fn valid_reply() {
        let claims = parse(
            r#"{"protocol": 1, "owners": [
                {"id": "a", "label": "Job", "state": "finished", "pids": [7], "extra": true}
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            claims,
            [Claim {
                id: "a".into(),
                label: "Job".into(),
                state: ClaimState::Finished,
                pids: vec![7],
            }]
        );
    }

    #[test]
    fn invalid_replies_are_explained() {
        let owner = |id: &str, label: &str, state: &str, pids: &str| {
            format!(r#"{{"id": "{id}", "label": "{label}", "state": "{state}", "pids": {pids}}}"#)
        };
        let reply = |owners: &[String]| {
            error(parse(&format!(
                r#"{{"protocol": 1, "owners": [{}]}}"#,
                owners.join(",")
            )))
        };
        assert!(error(parse(" \n")).contains("printed nothing"));
        assert!(error(parse("hello")).contains("invalid reply"));
        assert!(error(parse(r#"{"protocol": 2, "owners": []}"#)).contains("protocol 2"));
        assert!(reply(&[owner("a", "A", "done", "[7]")]).contains("unknown variant `done`"));
        assert!(reply(&[owner("", "A", "idle", "[7]")]).contains("empty id"));
        assert!(reply(&[owner("a", " ", "idle", "[7]")]).contains("empty label"));
        assert!(reply(&[owner("a", "A", "idle", "[9]")]).contains("not in the request"));
        let twice = owner("a", "A", "idle", "[7]");
        assert!(reply(&[twice.clone(), twice.clone()]).contains("listed twice"));
        assert!(reply(&[twice, owner("b", "B", "idle", "[7]")]).contains("more than one owner"));
    }

    #[test]
    fn provider_reads_the_request_and_answers() {
        let script = r#"grep -q '"pid":7' && echo '{"protocol": 1, "owners": []}'"#;
        assert_eq!(ask(&provider(script), &[process(7)]).unwrap(), []);
    }

    #[test]
    fn failure_shows_the_last_error_line() {
        let result = ask(
            &provider("echo first >&2; echo 'no database' >&2; exit 3"),
            &[],
        );
        assert_eq!(error(result), "exited with code 3: no database");
    }

    #[test]
    fn slow_provider_is_stopped_with_its_children() {
        let start = Instant::now();
        let result = ask(&provider("sleep 30 & sleep 30"), &[]);
        assert_eq!(error(result), "gave no answer within 1s");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn child_left_in_the_background_does_not_block() {
        let start = Instant::now();
        let script = r#"sleep 30 & echo '{"protocol": 1, "owners": []}'"#;
        assert_eq!(ask(&provider(script), &[]).unwrap(), []);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
