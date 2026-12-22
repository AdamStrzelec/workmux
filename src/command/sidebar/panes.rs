//! Sidebar pane creation, destruction, and lifecycle management.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use tracing::debug;

use crate::cmd::Cmd;
use crate::config::SidebarPosition;

use super::SIDEBAR_ROLE_VALUE;
use super::app::HostIdentity;
use super::daemon_ctrl::kill_daemon;
use super::hooks::remove_hooks;
use super::layout_tree::{layout_after_sidebar_remove, reflow_after_sidebar_add};

const PENDING_SELECTION_OPTION: &str = "@workmux_sidebar_pending_selection";
const SIDEBAR_PANE_TITLE: &str = "workmux-sidebar";
const SIDEBAR_PANE_DIR_NAME: &str = "sidebar-pane";

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowPaneInfo {
    session_id: String,
    window_id: String,
    pane_id: String,
    role: String,
    current_command: String,
    current_path: String,
    title: String,
}

fn sidebar_pane_dir() -> Option<PathBuf> {
    crate::xdg::state_dir()
        .ok()
        .map(|dir| dir.join(SIDEBAR_PANE_DIR_NAME))
}

fn ensure_sidebar_pane_dir() -> Option<PathBuf> {
    let dir = sidebar_pane_dir()?;
    if std::fs::create_dir_all(&dir).is_ok() {
        Some(dir)
    } else {
        None
    }
}

fn is_idle_shell(command: &str) -> bool {
    let trimmed = command.trim();
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let normalized = base.trim_start_matches('-').to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "dash"
            | "ash"
            | "ksh"
            | "mksh"
            | "tcsh"
            | "csh"
            | "nu"
            | "nushell"
            | "pwsh"
            | "elvish"
            | "xonsh"
            | "ion"
            | "osh"
    )
}

fn paths_match(candidate: &str, marker_dir: &Path) -> bool {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return false;
    }
    let candidate_path = Path::new(candidate);
    if candidate_path == marker_dir {
        return true;
    }
    match (
        std::fs::canonicalize(candidate_path),
        std::fs::canonicalize(marker_dir),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => {
            let a = candidate.trim_end_matches('/');
            let b = marker_dir.to_string_lossy();
            let b = b.trim_end_matches('/');
            !a.is_empty() && a == b
        }
    }
}

fn is_orphaned_sidebar_pane(pane: &WindowPaneInfo, marker_dir: Option<&Path>) -> bool {
    if pane.role.trim() == SIDEBAR_ROLE_VALUE {
        return false;
    }
    if !is_idle_shell(&pane.current_command) {
        return false;
    }
    let title_matches = pane.title.trim() == SIDEBAR_PANE_TITLE;
    let path_matches = marker_dir.is_some_and(|dir| paths_match(&pane.current_path, dir));
    title_matches || path_matches
}

/// Find orphaned sidebar panes restored by session managers (e.g. tmux-resurrect)
/// within a single window. Never returns all panes so a window is never closed.
fn find_orphaned_sidebar_panes<'a>(
    panes: &'a [WindowPaneInfo],
    marker_dir: Option<&Path>,
) -> Vec<&'a str> {
    let orphans: Vec<&str> = panes
        .iter()
        .filter(|pane| is_orphaned_sidebar_pane(pane, marker_dir))
        .map(|pane| pane.pane_id.as_str())
        .collect();
    if orphans.len() >= panes.len() {
        return Vec::new();
    }
    orphans
}

fn parse_window_panes(output: &str) -> (Option<&str>, Option<&str>) {
    let mut sidebar_pane_id = None;
    let mut first_pane_id = None;
    for line in output.lines() {
        let (pane_id, role) = line.split_once('\t').unwrap_or((line, ""));
        let pane_id = pane_id.trim();
        if first_pane_id.is_none() && !pane_id.is_empty() {
            first_pane_id = Some(pane_id);
        }
        if role.trim() == SIDEBAR_ROLE_VALUE {
            sidebar_pane_id = Some(pane_id);
        }
    }
    (sidebar_pane_id, first_pane_id)
}

fn parse_window_pane_details(output: &str, window_id: &str) -> Vec<WindowPaneInfo> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(5, '\t');
            let pane_id = parts.next()?.trim();
            if pane_id.is_empty() {
                return None;
            }
            let role = parts.next().unwrap_or("").trim().to_string();
            let current_command = parts.next().unwrap_or("").trim().to_string();
            let current_path = parts.next().unwrap_or("").trim().to_string();
            let title = parts.next().unwrap_or("").trim().to_string();
            Some(WindowPaneInfo {
                session_id: String::new(),
                window_id: window_id.to_string(),
                pane_id: pane_id.to_string(),
                role,
                current_command,
                current_path,
                title,
            })
        })
        .collect()
}

fn parse_all_pane_details(output: &str) -> Vec<WindowPaneInfo> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(7, '\t');
            let session_id = parts.next()?.trim().to_string();
            let window_id = parts.next()?.trim().to_string();
            let pane_id = parts.next()?.trim().to_string();
            if pane_id.is_empty() {
                return None;
            }
            let role = parts.next().unwrap_or("").trim().to_string();
            let current_command = parts.next().unwrap_or("").trim().to_string();
            let current_path = parts.next().unwrap_or("").trim().to_string();
            let title = parts.next().unwrap_or("").trim().to_string();
            Some(WindowPaneInfo {
                session_id,
                window_id,
                pane_id,
                role,
                current_command,
                current_path,
                title,
            })
        })
        .collect()
}

fn query_window_panes(window_id: &str) -> Result<String> {
    Cmd::new("tmux")
        .args(&[
            "list-panes",
            "-t",
            window_id,
            "-F",
            "#{pane_id}\t#{@workmux_role}",
        ])
        .run_and_capture_stdout()
}

fn query_window_pane_details(window_id: &str) -> Result<Vec<WindowPaneInfo>> {
    let output = Cmd::new("tmux")
        .args(&[
            "list-panes",
            "-t",
            window_id,
            "-F",
            "#{pane_id}\t#{@workmux_role}\t#{pane_current_command}\t#{pane_current_path}\t#{pane_title}",
        ])
        .run_and_capture_stdout()?;
    Ok(parse_window_pane_details(&output, window_id))
}

fn query_all_pane_details() -> Vec<WindowPaneInfo> {
    let output = Cmd::new("tmux")
        .args(&[
            "list-panes",
            "-a",
            "-F",
            "#{session_id}\t#{window_id}\t#{pane_id}\t#{@workmux_role}\t#{pane_current_command}\t#{pane_current_path}\t#{pane_title}",
        ])
        .run_and_capture_stdout()
        .unwrap_or_default();
    parse_all_pane_details(&output)
}

fn remove_orphaned_panes_in_window(
    window_id: &str,
    orphan_ids: &[&str],
    position: SidebarPosition,
) {
    for pane_id in orphan_ids {
        debug!(
            window_id,
            pane_id = *pane_id,
            "removing orphaned restored sidebar pane"
        );
        let layout = layout_after_sidebar_remove(window_id, pane_id, position);
        let _ = Cmd::new("tmux").args(&["kill-pane", "-t", pane_id]).run();
        if let Some(layout) = layout {
            let _ = Cmd::new("tmux")
                .args(&["select-layout", "-t", window_id, &layout])
                .run();
        }
    }
}

fn cleanup_orphaned_sidebars_matching(
    session_filter: Option<&str>,
    position: SidebarPosition,
) {
    let marker_dir = sidebar_pane_dir();
    let all_panes = query_all_pane_details();
    let mut by_window: HashMap<String, Vec<WindowPaneInfo>> = HashMap::new();
    for pane in all_panes {
        if let Some(sid) = session_filter
            && pane.session_id != sid
        {
            continue;
        }
        by_window
            .entry(pane.window_id.clone())
            .or_default()
            .push(pane);
    }

    for (window_id, panes) in &by_window {
        let orphans = find_orphaned_sidebar_panes(panes, marker_dir.as_deref());
        if !orphans.is_empty() {
            remove_orphaned_panes_in_window(window_id, &orphans, position);
        }
    }
}

/// Find the sidebar pane in a window, if one exists.
pub(super) fn find_sidebar_pane_in_window(window_id: &str) -> Result<Option<String>> {
    let output = query_window_panes(window_id)?;
    Ok(parse_window_panes(&output).0.map(str::to_string))
}

/// Check if a window already has a sidebar pane.
pub(super) fn find_sidebar_in_window(window_id: &str) -> Result<bool> {
    Ok(find_sidebar_pane_in_window(window_id)?.is_some())
}

/// Leave an agent selection for a sidebar process before switching to it.
pub(super) fn set_pending_selection(sidebar_pane_id: &str, agent_pane_id: &str) -> Result<()> {
    Cmd::new("tmux")
        .args(&[
            "set-option",
            "-p",
            "-t",
            sidebar_pane_id,
            PENDING_SELECTION_OPTION,
            agent_pane_id,
        ])
        .run()
        .map(|_| ())
}

pub(super) fn clear_pending_selection(sidebar_pane_id: &str) {
    let _ = Cmd::new("tmux")
        .args(&[
            "set-option",
            "-pu",
            "-t",
            sidebar_pane_id,
            PENDING_SELECTION_OPTION,
        ])
        .run();
}

/// Take the selection handed off by another sidebar process.
pub(super) fn take_pending_selection(sidebar_pane_id: &str) -> Option<String> {
    let selection = Cmd::new("tmux")
        .args(&[
            "show-option",
            "-pqv",
            "-t",
            sidebar_pane_id,
            PENDING_SELECTION_OPTION,
        ])
        .run_and_capture_stdout()
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    clear_pending_selection(sidebar_pane_id);
    selection
}

/// Create a sidebar pane in a specific window (idempotent).
pub(super) fn create_sidebar_in_window(
    window_id: &str,
    position: SidebarPosition,
    size: u16,
) -> Result<()> {
    let panes =
        query_window_pane_details(window_id).or_else(|_| query_window_pane_details(window_id))?;
    let marker_dir = ensure_sidebar_pane_dir();
    let orphans = find_orphaned_sidebar_panes(&panes, marker_dir.as_deref());
    if !orphans.is_empty() {
        remove_orphaned_panes_in_window(window_id, &orphans, position);
    }

    let mut has_sidebar = false;
    let mut target_pane = None;
    for pane in &panes {
        if orphans.contains(&pane.pane_id.as_str()) {
            continue;
        }
        if pane.role.trim() == SIDEBAR_ROLE_VALUE {
            has_sidebar = true;
            break;
        }
        if target_pane.is_none() {
            target_pane = Some(pane.pane_id.clone());
        }
    }

    if has_sidebar {
        debug!(
            window_id,
            "create_sidebar_in_window: already exists, skipping"
        );
        return Ok(());
    }

    let Some(target_pane) = target_pane.filter(|id| !id.is_empty()) else {
        return Ok(());
    };

    let exe = std::env::current_exe()?;
    let exe_str = exe.to_str().ok_or_else(|| anyhow!("exe path not UTF-8"))?;
    let size_str = size.to_string();
    let marker_dir_str = marker_dir
        .as_deref()
        .and_then(|dir| dir.to_str())
        .map(str::to_string);

    debug!(window_id, position = ?position, size, "create_sidebar_in_window: creating");

    let split_flag = match position {
        SidebarPosition::Left => "-hbf",
        SidebarPosition::Top => "-vbf",
    };

    let mut split_args = vec![
        "split-window",
        split_flag,
        "-l",
        &size_str,
        "-t",
        &target_pane,
    ];
    if let Some(dir) = marker_dir_str.as_deref() {
        split_args.extend_from_slice(&["-c", dir]);
    }
    split_args.extend_from_slice(&["-d", "-P", "-F", "#{pane_id}", exe_str, "_sidebar-run"]);

    let new_pane_id = Cmd::new("tmux")
        .args(&split_args)
        .run_and_capture_stdout()?
        .trim()
        .to_string();

    if let Err(error) = Cmd::new("tmux")
        .args(&[
            "set-option",
            "-p",
            "-t",
            &new_pane_id,
            "@workmux_role",
            SIDEBAR_ROLE_VALUE,
        ])
        .run()
    {
        let _ = Cmd::new("tmux")
            .args(&["kill-pane", "-t", &new_pane_id])
            .run();
        return Err(anyhow!(
            "failed to mark sidebar pane {new_pane_id} in window {window_id}: {error}"
        ));
    }

    let _ = Cmd::new("tmux")
        .args(&["select-pane", "-t", &new_pane_id, "-T", SIDEBAR_PANE_TITLE])
        .run();

    reflow_after_sidebar_add(window_id, &new_pane_id, position, size);

    debug!(
        window_id,
        pane_id = new_pane_id.as_str(),
        requested_size = size,
        "create_sidebar_in_window: done"
    );

    Ok(())
}

enum SidebarWindowScope<'a> {
    All,
    Session(&'a str),
}

fn sidebar_window_extent_format(position: SidebarPosition) -> &'static str {
    match position {
        SidebarPosition::Left => "#{window_id} #{window_width}",
        SidebarPosition::Top => "#{window_id} #{window_height}",
    }
}

fn list_windows_for_sidebars(
    scope: SidebarWindowScope<'_>,
    position: SidebarPosition,
) -> Result<String> {
    let format = sidebar_window_extent_format(position);
    match scope {
        SidebarWindowScope::All => Cmd::new("tmux")
            .args(&["list-windows", "-a", "-F", format])
            .run_and_capture_stdout(),
        SidebarWindowScope::Session(session_id) => Cmd::new("tmux")
            .args(&["list-windows", "-t", session_id, "-F", format])
            .run_and_capture_stdout(),
    }
}

/// Create sidebars in all existing tmux windows.
///
/// Computes width per-window from `#{window_width}` so each window gets a
/// sidebar proportional to its own dimensions. Unattached sessions may have
/// stale geometry, but `reflow()` corrects them on reattach.
pub(super) fn create_sidebars_in_all_windows(config: &crate::config::Config) -> Result<()> {
    let position = super::read_sidebar_position(config);
    let output = list_windows_for_sidebars(SidebarWindowScope::All, position)?;

    debug!(position = ?position, "create_sidebars_in_all_windows: creating sidebars");
    create_sidebars_from_window_output(&output, config, position)
}

/// Create sidebars in all windows of a specific session (by session_id).
pub(super) fn create_sidebars_in_session(
    session_id: &str,
    config: &crate::config::Config,
) -> Result<()> {
    let position = super::read_sidebar_position(config);
    let output = list_windows_for_sidebars(SidebarWindowScope::Session(session_id), position)?;

    debug!(session_id, position = ?position, "create_sidebars_in_session: creating sidebars");
    create_sidebars_from_window_output(&output, config, position)
}

fn create_sidebars_from_window_output(
    output: &str,
    config: &crate::config::Config,
    position: SidebarPosition,
) -> Result<()> {
    let mut errors = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (window_id, extent_str) = line.split_once(' ').unwrap_or((line, "0"));
        let window_extent: u16 = extent_str.parse().unwrap_or(0);
        let size = super::effective_size_for(config, position, window_extent);
        if let Err(error) = create_sidebar_in_window(window_id, position, size) {
            errors.push(format!("{window_id}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "failed to create sidebars in {} window(s): {}",
            errors.len(),
            errors.join("; ")
        ))
    }
}

fn compute_sidebar_layouts(
    sidebars: &[(String, String)],
    position: SidebarPosition,
) -> Vec<Option<String>> {
    sidebars
        .iter()
        .map(|(window_id, pane_id)| layout_after_sidebar_remove(window_id, pane_id, position))
        .collect()
}

fn kill_panes_and_apply_layouts(sidebars: &[(String, String)], layouts: &[Option<String>]) {
    for (_, pane_id) in sidebars {
        let _ = Cmd::new("tmux").args(&["kill-pane", "-t", pane_id]).run();
    }
    for (i, (window_id, _)) in sidebars.iter().enumerate() {
        if let Some(layout) = &layouts[i] {
            let _ = Cmd::new("tmux")
                .args(&["select-layout", "-t", window_id, layout])
                .run();
        }
    }
}

/// Kill sidebar panes only in a specific session (by session_id).
/// Handles layout restoration for killed panes.
pub(super) fn kill_sidebars_in_session(session_id: &str) {
    let config = crate::config::Config::load(None).unwrap_or_default();
    let position = super::read_sidebar_position(&config);
    cleanup_orphaned_sidebars_matching(Some(session_id), position);
    let output = Cmd::new("tmux")
        .args(&[
            "list-panes",
            "-a",
            "-F",
            "#{session_id} #{window_id} #{pane_id} #{@workmux_role}",
        ])
        .run_and_capture_stdout()
        .unwrap_or_default();

    let session_sidebars: Vec<(String, String)> = output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, ' ');
            let sid = parts.next()?;
            let window_id = parts.next()?;
            let pane_id = parts.next()?;
            let role = parts.next()?.trim();
            (role == SIDEBAR_ROLE_VALUE && sid == session_id)
                .then(|| (window_id.to_string(), pane_id.to_string()))
        })
        .collect();

    let layouts = compute_sidebar_layouts(&session_sidebars, position);
    kill_panes_and_apply_layouts(&session_sidebars, &layouts);
}

/// Find all sidebar panes across all windows. Returns (window_id, pane_id) pairs.
pub(super) fn list_sidebar_panes() -> Vec<(String, String)> {
    let output = Cmd::new("tmux")
        .args(&[
            "list-panes",
            "-a",
            "-F",
            "#{window_id} #{pane_id} #{@workmux_role}",
        ])
        .run_and_capture_stdout()
        .unwrap_or_default();

    output
        .lines()
        .filter_map(|line| {
            let (window_id, rest) = line.split_once(' ')?;
            let (pane_id, role) = rest.split_once(' ')?;
            (role.trim() == SIDEBAR_ROLE_VALUE)
                .then(|| (window_id.to_string(), pane_id.to_string()))
        })
        .collect()
}

/// Kill all sidebar panes and reflow content to fill the window.
///
/// Computes the target layout from the live tree BEFORE killing panes,
/// then applies it after. This preserves pane arrangements the user
/// created while the sidebar was open.
pub(super) fn kill_all_sidebars_and_restore_layouts() {
    let config = crate::config::Config::load(None).unwrap_or_default();
    let position = super::read_sidebar_position(&config);
    cleanup_orphaned_sidebars_matching(None, position);
    let sidebars = list_sidebar_panes();

    let layouts = compute_sidebar_layouts(&sidebars, position);
    kill_panes_and_apply_layouts(&sidebars, &layouts);
}

fn is_own_sidebar(pane_id: &str, own_pane_id: &str) -> bool {
    pane_id == own_pane_id
}

/// Shut down sidebars (called when any sidebar quits).
/// Kills other sidebar panes immediately, then defers our own window's
/// layout reflow so it fires after our process exits and the pane closes.
///
/// In session-scoped mode, only kills sidebars in our session and removes
/// our session from the scope set. Full cleanup (daemon, hooks) only happens
/// when no scoped sessions remain.
pub(super) fn shutdown_all_sidebars(identity: &HostIdentity) {
    let mux = crate::multiplexer::create_backend(crate::multiplexer::detect_backend());
    if mux.name() == "zellij" {
        use std::os::unix::process::CommandExt;
        // The helper must survive closing this pane so it can restore this tab too.
        let result = std::env::current_exe().and_then(|exe| {
            let mut command = std::process::Command::new(exe);
            command.args(["sidebar", "off"]);
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            command.output()
        });
        match result {
            Ok(output) if output.status.success() => {}
            Ok(output) => tracing::warn!(
                stderr = %String::from_utf8_lossy(&output.stderr),
                "failed to stop Zellij sidebars"
            ),
            Err(error) => tracing::warn!(%error, "failed to stop Zellij sidebars"),
        }
        return;
    }

    let config = crate::config::Config::load(None).unwrap_or_default();
    let position = super::read_sidebar_position(&config);
    let our_pane = identity.pane_id.as_str();
    let our_window = identity.window_id.as_str();
    let our_session_id = identity.session_id.as_str();

    let scope = super::current_scope();

    let sidebars = match &scope {
        super::SidebarScope::Sessions(ids) => {
            let our_sid = our_session_id;
            let output = Cmd::new("tmux")
                .args(&[
                    "list-panes",
                    "-a",
                    "-F",
                    "#{session_id} #{window_id} #{pane_id} #{@workmux_role}",
                ])
                .run_and_capture_stdout()
                .unwrap_or_default();
            let sidebars: Vec<_> = output
                .lines()
                .filter_map(|line| {
                    let mut parts = line.splitn(4, ' ');
                    let sid = parts.next()?;
                    let wid = parts.next()?;
                    let pid = parts.next()?;
                    let role = parts.next()?.trim();
                    (role == SIDEBAR_ROLE_VALUE && sid == our_sid)
                        .then(|| (wid.to_string(), pid.to_string()))
                })
                .collect();

            // Update scope: remove our session from the set
            let mut remaining = ids.clone();
            remaining.remove(our_sid);
            if remaining.is_empty() {
                super::set_scope(&super::SidebarScope::Off);
            } else {
                super::set_scope(&super::SidebarScope::Sessions(remaining));
            }

            sidebars
        }
        _ => list_sidebar_panes(),
    };

    let layouts = compute_sidebar_layouts(&sidebars, position);

    let other_sidebars: Vec<(String, String)> = sidebars
        .iter()
        .filter(|(_, pane_id)| !is_own_sidebar(pane_id, our_pane))
        .cloned()
        .collect();
    let other_layouts: Vec<Option<String>> = sidebars
        .iter()
        .enumerate()
        .filter(|(_, (_, pane_id))| !is_own_sidebar(pane_id, our_pane))
        .map(|(i, _)| layouts[i].clone())
        .collect();
    let our_layout = sidebars
        .iter()
        .enumerate()
        .find(|(_, (_, pane_id))| is_own_sidebar(pane_id, our_pane))
        .and_then(|(i, _)| layouts[i].clone());

    kill_panes_and_apply_layouts(&other_sidebars, &other_layouts);

    // Full cleanup only if no scoped sessions remain (or global mode)
    let remaining_scope = super::current_scope();
    let full_cleanup = !matches!(remaining_scope, super::SidebarScope::Sessions(_));

    if full_cleanup {
        kill_daemon();
        remove_hooks();
        super::clear_sidebar_globals();
    }

    // Defer our own window's layout reflow until after our pane closes
    if let Some(layout) = our_layout {
        let cmd = format!("sleep 0.1; tmux select-layout -t {our_window} '{layout}' 2>/dev/null");
        let _ = Cmd::new("tmux").args(&["run-shell", "-b", &cmd]).run();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(
        pane_id: &str,
        role: &str,
        current_command: &str,
        current_path: &str,
        title: &str,
    ) -> WindowPaneInfo {
        WindowPaneInfo {
            session_id: "$1".to_string(),
            window_id: "@1".to_string(),
            pane_id: pane_id.to_string(),
            role: role.to_string(),
            current_command: current_command.to_string(),
            current_path: current_path.to_string(),
            title: title.to_string(),
        }
    }

    #[test]
    fn own_sidebar_matches_captured_pane_id() {
        assert!(is_own_sidebar("%12", "%12"));
        assert!(!is_own_sidebar("%13", "%12"));
    }

    #[test]
    fn window_pane_query_finds_sidebar_and_first_target() {
        let output = "%7\t\n%8\tsidebar\n";

        assert_eq!(parse_window_panes(output), (Some("%8"), Some("%7")));
    }

    #[test]
    fn window_pane_query_handles_missing_role_field() {
        assert_eq!(parse_window_panes("%7\n"), (None, Some("%7")));
        assert_eq!(parse_window_panes(""), (None, None));
    }

    #[test]
    fn idle_shell_detection_handles_shells_and_rejects_apps() {
        assert!(is_idle_shell("zsh"));
        assert!(is_idle_shell("-zsh"));
        assert!(is_idle_shell("/bin/bash"));
        assert!(is_idle_shell("fish"));
        assert!(is_idle_shell("sh"));
        assert!(is_idle_shell("nu"));

        assert!(!is_idle_shell("workmux"));
        assert!(!is_idle_shell("antigravity"));
        assert!(!is_idle_shell("claude"));
        assert!(!is_idle_shell("nvim"));
        assert!(!is_idle_shell("2.1.333"));
        assert!(!is_idle_shell(""));
    }

    #[test]
    fn orphaned_sidebar_detected_by_marker_dir_even_when_linux_bashrc_overwrites_title() {
        let marker = Path::new("/home/alice/.local/state/workmux/sidebar-pane");
        let panes = vec![
            pane(
                "%1",
                "",
                "bash",
                "/home/alice/.local/state/workmux/sidebar-pane",
                "alice@linux: ~/.local/state/workmux/sidebar-pane",
            ),
            pane("%2", "", "zsh", "/home/alice/project", "alice@linux: ~/project"),
        ];

        assert_eq!(
            find_orphaned_sidebar_panes(&panes, Some(marker)),
            vec!["%1"]
        );
    }

    #[test]
    fn orphaned_sidebar_detected_by_title_marker() {
        let marker = Path::new("/home/alice/.local/state/workmux/sidebar-pane");
        let panes = vec![
            pane("%1", "", "zsh", "/home/alice/other", SIDEBAR_PANE_TITLE),
            pane("%2", "", "zsh", "/home/alice/project", "MacBook-Pro.local"),
        ];

        assert_eq!(
            find_orphaned_sidebar_panes(&panes, Some(marker)),
            vec!["%1"]
        );
    }

    #[test]
    fn orphaned_sidebar_skips_live_sidebar_and_active_user_processes() {
        let marker = Path::new("/home/alice/.local/state/workmux/sidebar-pane");
        let panes = vec![
            pane(
                "%1",
                "sidebar",
                "workmux",
                "/home/alice/.local/state/workmux/sidebar-pane",
                SIDEBAR_PANE_TITLE,
            ),
            pane(
                "%2",
                "",
                "antigravity",
                "/home/alice/.local/state/workmux/sidebar-pane",
                SIDEBAR_PANE_TITLE,
            ),
            pane(
                "%3",
                "",
                "zsh",
                "/home/alice/.local/state/workmux/sidebar-pane",
                "MacBook-Pro.local",
            ),
            pane("%4", "", "zsh", "/home/alice/project", "MacBook-Pro.local"),
        ];

        assert_eq!(
            find_orphaned_sidebar_panes(&panes, Some(marker)),
            vec!["%3"]
        );
    }

    #[test]
    fn orphaned_sidebar_never_kills_sole_pane_in_window() {
        let marker = Path::new("/home/alice/.local/state/workmux/sidebar-pane");
        let panes = vec![pane(
            "%1",
            "",
            "zsh",
            "/home/alice/.local/state/workmux/sidebar-pane",
            SIDEBAR_PANE_TITLE,
        )];

        assert!(find_orphaned_sidebar_panes(&panes, Some(marker)).is_empty());
    }

    #[test]
    fn parses_window_and_all_pane_details() {
        let window_out =
            "%1\tsidebar\tworkmux\t/tmp/sidebar-pane\tworkmux-sidebar\n%2\t\tzsh\t/tmp/repo\tMy\tTitle\n";
        let parsed = parse_window_pane_details(window_out, "@5");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pane_id, "%1");
        assert_eq!(parsed[0].role, "sidebar");
        assert_eq!(parsed[0].title, "workmux-sidebar");
        assert_eq!(parsed[1].pane_id, "%2");
        assert_eq!(parsed[1].title, "My\tTitle");

        let all_out = "$2\t@9\t%10\t\tbash\t/tmp/sidebar-pane\tworkmux-sidebar\n";
        let all = parse_all_pane_details(all_out);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].session_id, "$2");
        assert_eq!(all[0].window_id, "@9");
        assert_eq!(all[0].pane_id, "%10");
        assert_eq!(all[0].current_command, "bash");
    }
}
