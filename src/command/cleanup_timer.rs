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

fn unit_dir() -> Result<PathBuf> {
    let config = crate::xdg::config_dir()?;
    Ok(config
        .parent()
        .context("no config directory")?
        .join("systemd/user"))
}

pub fn install() -> Result<()> {
    let config = crate::config::Config::global_cleanup_config()?;
    let exe = std::env::current_exe().context("cannot find the workmux program")?;
    let variables: Vec<(&str, String)> = KEPT_VARIABLES
        .iter()
        .filter_map(|name| Some((*name, std::env::var(name).ok()?)))
        .collect();
    if systemctl(&["show-environment"]).is_err() {
        bail!(
            "the systemd user manager is not available. \
             Run `workmux cleanup auto` every five minutes in another way, for example with cron."
        );
    }

    let dir = unit_dir()?;
    std::fs::create_dir_all(&dir)?;
    for (name, text) in [
        (SERVICE, service_unit(&exe, &variables)),
        (TIMER, TIMER_UNIT.to_string()),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    }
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
    let dir = unit_dir()?;
    if !dir.join(TIMER).exists() && !dir.join(SERVICE).exists() {
        println!("The timer is not installed.");
        return Ok(());
    }
    systemctl(&["disable", "--now", TIMER])?;
    for name in [TIMER, SERVICE] {
        match std::fs::remove_file(dir.join(name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    systemctl(&["daemon-reload"])?;
    println!("The timer was removed.");
    Ok(())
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

fn systemctl(args: &[&str]) -> Result<String> {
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

fn service_unit(exe: &Path, variables: &[(&str, String)]) -> String {
    let environment: String = variables
        .iter()
        .map(|(name, value)| format!("Environment={}\n", quote(&format!("{name}={value}"))))
        .collect();
    // `$` starts a variable only in commands.
    let exe = quote(&exe.to_string_lossy()).replace('$', "$$");
    format!(
        "[Unit]\n\
         Description=Look for processes that agents left running\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         {environment}\
         ExecStart={exe} cleanup auto\n"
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
        );
        assert!(unit.contains("ExecStart=\"/opt/a b/$$work%%mux\" cleanup auto\n"));
        assert!(unit.contains("Environment=\"PATH=/bin:/x\\\"y$z\"\n"));
    }
}
