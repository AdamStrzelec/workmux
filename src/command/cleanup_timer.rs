//! `workmux cleanup timer`: run `cleanup auto` every five minutes through a
//! systemd user timer.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

const SERVICE: &str = "workmux-cleanup.service";
const TIMER: &str = "workmux-cleanup.timer";

const TIMER_UNIT: &str = "\
[Unit]
Description=Look for processes that agents left running

[Timer]
OnActiveSec=1min
OnUnitActiveSec=5min
AccuracySec=30s

[Install]
WantedBy=timers.target
";

/// Variables that decide which programs, config and state a run uses.
const KEPT_VARIABLES: &[&str] = &["PATH", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "TMUX_TMPDIR"];

pub(super) fn unit_dir() -> Result<PathBuf> {
    let config = crate::xdg::config_dir()?;
    Ok(config
        .parent()
        .context("no config directory")?
        .join("systemd/user"))
}

pub fn install() -> Result<()> {
    let config = crate::config::Config::global_cleanup_config()?;
    install_unit(
        SERVICE,
        &UnitCommand {
            description: "Look for processes that agents left running",
            service: "Type=oneshot\n",
            arguments: "cleanup auto",
            install: "",
        },
    )?;
    let path = unit_dir()?.join(TIMER);
    std::fs::write(&path, TIMER_UNIT)
        .with_context(|| format!("cannot write {}", path.display()))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", TIMER])?;
    systemctl(&["restart", TIMER])?;
    println!("The timer runs `workmux cleanup auto` every 5 minutes.");
    if config.auto_close {
        println!("It closes what was left behind.");
    } else {
        println!("It only writes to the log. Set `cleanup.auto_close: true` to close processes.");
    }
    println!("See `workmux cleanup log`.");
    Ok(())
}

pub fn remove() -> Result<()> {
    if remove_unit(&[TIMER, SERVICE], TIMER)? {
        println!("The timer was removed.");
    } else {
        println!("The timer is not installed.");
    }
    Ok(())
}

/// The parts of a service file that differ between our services.
pub(super) struct UnitCommand {
    pub description: &'static str,
    /// Extra lines of the `[Service]` section.
    pub service: &'static str,
    pub arguments: &'static str,
    /// The `[Install]` section, if any.
    pub install: &'static str,
}

/// Write a service that runs this program and make systemd read it.
pub(super) fn install_unit(name: &str, command: &UnitCommand) -> Result<()> {
    let exe = std::env::current_exe().context("cannot find the workmux program")?;
    let variables: Vec<(&str, String)> = KEPT_VARIABLES
        .iter()
        .filter_map(|name| Some((*name, std::env::var(name).ok()?)))
        .collect();
    if systemctl(&["show-environment"]).is_err() {
        bail!(
            "the systemd user manager is not available. \
             Run `workmux {}` in another way.",
            command.arguments
        );
    }
    let dir = unit_dir()?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    std::fs::write(&path, service_unit(&exe, &variables, command))
        .with_context(|| format!("cannot write {}", path.display()))?;
    systemctl(&["daemon-reload"])?;
    Ok(())
}

/// Stop `enabled` and delete the files. `false` when there are none.
pub(super) fn remove_unit(names: &[&str], enabled: &str) -> Result<bool> {
    let dir = unit_dir()?;
    if !names.iter().any(|name| dir.join(name).exists()) {
        return Ok(false);
    }
    systemctl(&["disable", "--now", enabled])?;
    for name in names {
        match std::fs::remove_file(dir.join(name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    systemctl(&["daemon-reload"])?;
    Ok(true)
}

pub fn status() -> Result<()> {
    if !unit_dir()?.join(TIMER).exists() {
        println!("The timer is not installed.");
        return Ok(());
    }
    let property = |unit: &str, name: &str| systemctl(&["show", unit, "--value", "-p", name]);
    let config = crate::config::Config::global_cleanup_config()?;
    println!("Timer: {}", property(TIMER, "ActiveState")?);
    println!("Last run: {}", property(TIMER, "LastTriggerUSec")?);
    println!("Last result: {}", property(SERVICE, "Result")?);
    println!(
        "Mode: {}",
        if config.auto_close {
            "closes what was left behind"
        } else {
            "only writes to the log"
        }
    );
    Ok(())
}

pub(super) fn systemctl(args: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .context("cannot run systemctl")?;
    if !output.status.success() {
        bail!(
            "systemctl --user {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn service_unit(exe: &Path, variables: &[(&str, String)], command: &UnitCommand) -> String {
    let UnitCommand {
        description,
        service,
        arguments,
        install,
    } = command;
    let environment: String = variables
        .iter()
        .map(|(name, value)| format!("Environment={}\n", quote(&format!("{name}={value}"))))
        .collect();
    // `$` starts a variable only in commands.
    let exe = quote(&exe.to_string_lossy()).replace('$', "$$");
    format!(
        "[Unit]\n\
         Description={description}\n\
         \n\
         [Service]\n\
         {service}\
         {environment}\
         ExecStart={exe} {arguments}\n\
         {install}"
    )
}

/// Quote a value for a systemd unit file.
fn quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_escapes_special_characters() {
        let unit = service_unit(
            Path::new("/opt/a b/$work%mux"),
            &[("PATH", "/bin:/x\"y$z".to_string())],
            &UnitCommand {
                description: "Test",
                service: "Type=oneshot\n",
                arguments: "cleanup auto",
                install: "\n[Install]\nWantedBy=default.target\n",
            },
        );
        assert!(unit.contains("ExecStart=\"/opt/a b/$$work%%mux\" cleanup auto\n"));
        assert!(unit.starts_with("[Unit]\nDescription=Test\n\n[Service]\nType=oneshot\n"));
        assert!(unit.ends_with("auto\n\n[Install]\nWantedBy=default.target\n"));
        assert!(unit.contains("Environment=\"PATH=/bin:/x\\\"y$z\"\n"));
    }
}
