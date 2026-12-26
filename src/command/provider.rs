//! `workmux provider`: list and check the external owner providers.

use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::cleanup::provider::{self, ProviderConfig, Request};
use crate::cleanup::system;
use crate::config::Config;

pub fn list() -> Result<()> {
    let providers = Config::global_providers_config()?.owners;
    if providers.is_empty() {
        println!(
            "No providers configured. Add them under `providers.owners` in the global config."
        );
    }
    for provider in providers {
        println!("{}: {}", provider.name, provider.command);
    }
    Ok(())
}

/// Check a configured provider, or `command` before it is configured.
pub fn check(name: Option<&str>, command: Option<&str>) -> Result<()> {
    let config = match (name, command) {
        (_, Some(command)) => ProviderConfig {
            name: "command".into(),
            command: command.into(),
            timeout_secs: None,
        },
        (Some(name), None) => Config::global_providers_config()?
            .owners
            .into_iter()
            .find(|p| p.name == name)
            .with_context(|| format!("no provider named '{name}' in the global config"))?,
        (None, None) => bail!("name a configured provider or pass --command"),
    };

    let processes = system::processes()?;
    let start = Instant::now();
    let real = provider::ask(&config, &processes);
    let elapsed = start.elapsed().as_millis();

    let mut failed = false;
    let mut report = |what: &str, result: Result<String>| match result {
        Ok(detail) => println!("✓ {what}{detail}"),
        Err(error) => {
            failed = true;
            println!("✗ {what}: {error:#}");
        }
    };
    let claims = real.as_ref().map_or(Vec::new(), Clone::clone);
    report(
        "answers for the running processes",
        real.map(|claims| format!(" ({} owners, {elapsed} ms)", claims.len())),
    );
    report(
        "answers when there are no processes",
        provider::ask(&config, &[]).map(|_| String::new()),
    );
    report(
        "fails on an unknown verb",
        rejects(&config, provider::PROTOCOL, "workmux-check"),
    );
    report(
        "fails on an unknown protocol",
        rejects(&config, u32::MAX, provider::LIST),
    );

    for claim in &claims {
        println!(
            "  {:?}: {} ({} processes)",
            claim.state,
            claim.label,
            claim.pids.len()
        );
    }
    if failed {
        bail!("the provider does not follow the contract");
    }
    Ok(())
}

fn rejects(config: &ProviderConfig, protocol: u32, verb: &str) -> Result<String> {
    let request = Request {
        protocol,
        verb,
        processes: Vec::new(),
    };
    match provider::call(config, &request) {
        Err(error) if error.is::<provider::Exited>() => Ok(String::new()),
        Err(error) => Err(error),
        Ok(_) => bail!("exited with code 0"),
    }
}
