//! Worktree table rendering for the dashboard worktree view.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span, Text},
    widgets::{Block, Cell, Paragraph, Row, Table},
};

use crate::config::WorktreeColumn;

use super::super::agent;
use super::super::app::App;
use super::format;
use super::format::{
    AgentStatusFormat, ResourceHeaderCell, format_agent_status_summary, format_git_status,
    format_pr_status, truncate,
};
use super::theme::ThemePalette;

/// Render the worktree table in the given area.
pub fn render_worktree_table(f: &mut Frame, app: &mut App, area: Rect) {
    // Don't render headers for an empty table - avoids a visual blink
    // as column widths jump when data arrives on the next frame
    if app.worktrees.is_empty() {
        return;
    }

    // The worktree table always shows passed/total for failing or running CI.
    let show_check_counts = true;

    let worktree_max_width = worktree_width_budget(area.width);

    // Show the GitHub column when at least one worktree has a PR or checks.
    let show_pr_column = app.worktrees.iter().any(|worktree| {
        worktree.pr_info.is_some() || app.get_checks_for_worktree(worktree).is_some()
    });

    let mut columns = visible_columns(&app.config.dashboard.worktree_columns(), show_pr_column);
    // Ports column only when some worktree has a listening process.
    if !app
        .worktrees
        .iter()
        .any(|wt| !app.ports_of(&wt.path).is_empty())
        && columns.len() > 1
    {
        columns.retain(|c| *c != WorktreeColumn::Ports);
    }
    let show_pr_column = columns.contains(&WorktreeColumn::Pr);

    // Pre-compute row data
    let row_data: Vec<_> = app
        .worktrees
        .iter()
        .enumerate()
        .map(|(idx, wt)| {
            let jump_key = if idx < 9 {
                format!("{}", idx + 1)
            } else {
                String::new()
            };

            let project = agent::extract_project_name(&wt.path);

            // Main worktree: show branch name (handle is just the repo dir name)
            // Other worktrees: show branch inline when it differs from the handle
            let worktree_display = if wt.is_main {
                wt.branch.clone()
            } else if wt.branch != wt.handle {
                format!("{} \u{2192}{}", wt.handle, wt.branch)
            } else {
                wt.handle.clone()
            };
            let worktree_display = if app.removals.contains(&wt.path) {
                let frames = super::super::spinner::SPINNER_FRAMES;
                let spinner = frames[app.spinner_frame as usize % frames.len()];
                format!(
                    "{spinner} Deleting {}",
                    truncate(&worktree_display, worktree_max_width.saturating_sub(11))
                )
            } else {
                truncate(&worktree_display, worktree_max_width)
            };

            // Git status
            let git_status = app.git_statuses.get(&wt.path);
            let git_spans = format_git_status(git_status, app.spinner_frame, &app.palette);

            let pr_title = wt
                .pr_info
                .as_ref()
                .map(|pr| pr.title.clone())
                .unwrap_or_default();
            let pr_issues = format::format_pr_issues(wt.pr_info.as_ref());

            // PR status (only computed if column is shown)
            let pr_spans = if show_pr_column {
                format_pr_status(
                    wt.pr_info.as_ref(),
                    app.get_checks_for_worktree(wt),
                    show_check_counts,
                    app.spinner_frame,
                    &app.palette,
                )
            } else {
                Vec::new()
            };

            // Agent status summary
            let agent_spans = format_agent_status_summary(
                wt.agent_status.as_ref(),
                &app.config.status_icons,
                app.spinner_frame,
                &app.palette,
                AgentStatusFormat::TableCell,
            );

            let is_current = app.current_worktree.as_ref().is_some_and(|cwd| {
                if let (Ok(cwd_canonical), Ok(wt_canonical)) =
                    (cwd.canonicalize(), wt.path.canonicalize())
                {
                    cwd_canonical == wt_canonical
                } else {
                    wt.path == *cwd
                }
            });

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let age = wt
                .created_at
                .map(|ts| agent::format_age(now.saturating_sub(ts)));

            WorktreeRowData {
                marked: app.marked.iter().any(|m| m.path == wt.path),
                jump_key,
                project,
                worktree_display,
                is_main: wt.is_main,
                is_current,
                git_spans,
                pr_spans,
                pr_title,
                pr_issues,
                agent_line: format::spans_to_line(agent_spans),
                has_mux_window: wt.has_mux_window,
                ports: app
                    .ports_of(&wt.path)
                    .iter()
                    .map(|l| format!(":{}", l.port))
                    .collect::<Vec<_>>()
                    .join(" "),
                age: age.unwrap_or_default(),
            }
        })
        .collect();

    let table = build_worktree_table(
        &columns,
        row_data,
        worktree_max_width,
        format::ResourceHeaderState {
            palette: &app.palette,
            spinner_frame: app.spinner_frame,
            git_fetching: app
                .is_git_fetching
                .load(std::sync::atomic::Ordering::Relaxed),
            pr_fetching: app.is_pr_fetching(),
        },
    );
    f.render_stateful_widget(table, area, &mut app.worktree_table_state);
}

struct WorktreeRowData {
    marked: bool,
    jump_key: String,
    project: String,
    worktree_display: String,
    is_main: bool,
    is_current: bool,
    git_spans: Vec<(String, Style)>,
    pr_spans: Vec<(String, Style)>,
    pr_title: String,
    pr_issues: String,
    agent_line: Line<'static>,
    has_mux_window: bool,
    ports: String,
    age: String,
}

/// Hide PR until GitHub status is available, unless it is the only configured
/// column and hiding it would blank the table.
fn visible_columns(configured: &[WorktreeColumn], show_pr_column: bool) -> Vec<WorktreeColumn> {
    let visible: Vec<_> = configured
        .iter()
        .copied()
        .filter(|column| *column != WorktreeColumn::Pr || show_pr_column)
        .collect();
    if visible.is_empty() {
        configured.to_vec()
    } else {
        visible
    }
}

fn worktree_cell(
    column: WorktreeColumn,
    row: &WorktreeRowData,
    palette: &ThemePalette,
) -> Cell<'static> {
    match column {
        WorktreeColumn::Number => {
            Cell::from(row.jump_key.clone()).style(Style::default().fg(palette.keycap))
        }
        WorktreeColumn::Project => Cell::from(row.project.clone()),
        WorktreeColumn::Worktree => Cell::from(row.worktree_display.clone())
            .style(format::make_row_style(row.is_current, row.is_main, palette)),
        WorktreeColumn::Git => Cell::from(format::spans_to_line(row.git_spans.clone())),
        WorktreeColumn::Pr => Cell::from(format::spans_to_line(row.pr_spans.clone())),
        WorktreeColumn::PrTitle => Cell::from(row.pr_title.clone()),
        WorktreeColumn::PrIssues => Cell::from(row.pr_issues.clone()),
        WorktreeColumn::Mux => {
            if row.has_mux_window {
                Cell::from("\u{25cf}").style(Style::default().fg(palette.success))
            } else {
                Cell::from("-").style(Style::default().fg(palette.dimmed))
            }
        }
        WorktreeColumn::Ports => {
            Cell::from(row.ports.clone()).style(Style::default().fg(palette.info))
        }
        WorktreeColumn::Age => {
            Cell::from(row.age.clone()).style(Style::default().fg(palette.dimmed))
        }
        WorktreeColumn::Agent => Cell::from(row.agent_line.clone()),
    }
}

/// Upper bound for the `worktree` cell.
///
/// The cell can carry both the handle and the branch, which a fixed cap cut off
/// even in a very wide terminal. Half the table leaves room for every other
/// column; the lower bound keeps narrow panes rendering as they always have,
/// and the upper one stops a single long branch from crowding the rest out.
fn worktree_width_budget(area_width: u16) -> usize {
    (area_width as usize / 2).clamp(25, 80)
}

/// Derive headers, cells and constraints from the same visible column order.
fn build_worktree_table(
    columns: &[WorktreeColumn],
    row_data: Vec<WorktreeRowData>,
    worktree_max_width: usize,
    header_state: format::ResourceHeaderState<'_>,
) -> Table<'static> {
    let palette = header_state.palette;
    let show_marks = row_data.iter().any(|row| row.marked);
    let mut header_cells: Vec<_> = columns
        .iter()
        .map(|column| match column {
            WorktreeColumn::Number => ResourceHeaderCell::Plain("#"),
            WorktreeColumn::Project => ResourceHeaderCell::Plain("Project"),
            WorktreeColumn::Worktree => ResourceHeaderCell::Plain("Worktree"),
            WorktreeColumn::Git => ResourceHeaderCell::Git,
            WorktreeColumn::Pr => ResourceHeaderCell::Pr,
            WorktreeColumn::PrTitle => ResourceHeaderCell::Plain("PR Title"),
            WorktreeColumn::PrIssues => ResourceHeaderCell::Plain("PR Issues"),
            WorktreeColumn::Mux => ResourceHeaderCell::Plain("Mux"),
            WorktreeColumn::Ports => ResourceHeaderCell::Plain("Ports"),
            WorktreeColumn::Age => ResourceHeaderCell::Plain("Age"),
            WorktreeColumn::Agent => ResourceHeaderCell::Plain("Agent"),
        })
        .collect();

    let project_names: Vec<String> = row_data.iter().map(|r| r.project.clone()).collect();
    let max_project_width = format::calc_column_width(&project_names, 5, 20, 2);
    let worktree_names: Vec<String> = row_data
        .iter()
        .map(|r| r.worktree_display.clone())
        .collect();
    let max_worktree_width = format::calc_column_width(&worktree_names, 8, worktree_max_width, 1);
    let max_git_width = row_data
        .iter()
        .map(|row| {
            row.git_spans
                .iter()
                .map(|(text, _)| text.chars().count())
                .sum::<usize>()
        })
        .max()
        .unwrap_or(4)
        .clamp(4, 30)
        + 1;
    let max_pr_width = row_data
        .iter()
        .map(|row| &row.pr_spans)
        .map(|spans| {
            spans
                .iter()
                .map(|(text, _)| text.chars().count())
                .sum::<usize>()
        })
        .max()
        .unwrap_or(4)
        .clamp(4, 16)
        + 1;
    let pr_titles: Vec<String> = row_data.iter().map(|row| row.pr_title.clone()).collect();
    let max_pr_title_width = format::calc_column_width(&pr_titles, 8, 60, 1);
    let pr_issues: Vec<String> = row_data.iter().map(|row| row.pr_issues.clone()).collect();
    let max_pr_issues_width = format::calc_column_width(&pr_issues, 9, 40, 1);
    let max_agent_width = row_data
        .iter()
        .map(|row| row.agent_line.width())
        .max()
        .unwrap_or(0)
        .clamp(5, u16::MAX as usize) as u16;

    let ports: Vec<String> = row_data.iter().map(|row| row.ports.clone()).collect();
    let max_ports_width = format::calc_column_width(&ports, 5, 24, 1);
    let last_column = columns.len().saturating_sub(1);
    let mut constraints: Vec<_> = columns
        .iter()
        .enumerate()
        .map(|(index, column)| match column {
            WorktreeColumn::Number => Constraint::Length(2),
            WorktreeColumn::Project => Constraint::Length(max_project_width),
            WorktreeColumn::Worktree => Constraint::Length(max_worktree_width),
            WorktreeColumn::Git => Constraint::Length(max_git_width as u16),
            WorktreeColumn::Pr => Constraint::Length(max_pr_width as u16),
            WorktreeColumn::PrTitle if index == last_column => Constraint::Fill(1),
            WorktreeColumn::PrTitle => Constraint::Length(max_pr_title_width),
            WorktreeColumn::PrIssues if index == last_column => Constraint::Fill(1),
            WorktreeColumn::PrIssues => Constraint::Length(max_pr_issues_width),
            WorktreeColumn::Mux => Constraint::Length(4),
            WorktreeColumn::Ports => Constraint::Length(max_ports_width),
            WorktreeColumn::Age => Constraint::Length(4),
            // Fill only at the end, so columns after Agent stay contiguous.
            WorktreeColumn::Agent if index == last_column => Constraint::Fill(1),
            WorktreeColumn::Agent => Constraint::Length(max_agent_width),
        })
        .collect();

    if show_marks {
        header_cells.insert(0, ResourceHeaderCell::Plain(""));
        constraints.insert(0, Constraint::Length(1));
    }
    let rows: Vec<_> = row_data
        .into_iter()
        .map(|data| {
            let mut cells: Vec<_> = columns
                .iter()
                .map(|column| worktree_cell(*column, &data, palette))
                .collect();
            if show_marks {
                cells.insert(
                    0,
                    Cell::from(if data.marked { "✓" } else { "" })
                        .style(Style::default().fg(palette.accent)),
                );
            }
            let row = Row::new(cells);
            if data.is_current {
                row.style(Style::default().bg(palette.current_row_bg))
            } else {
                row
            }
        })
        .collect();

    let highlight_symbol = Text::from(Line::from(Span::styled(
        "▌ ",
        Style::default().fg(palette.info),
    )));
    Table::new(rows, constraints)
        .header(format::resource_table_header(header_state, &header_cells))
        .block(Block::default())
        .row_highlight_style(Style::default().bg(palette.highlight_row_bg))
        .highlight_symbol(highlight_symbol)
}

/// Render the worktree preview: info panel (left) + styled git log (right).
pub fn render_worktree_preview(f: &mut Frame, app: &mut App, area: Rect) {
    let selected_worktree = app
        .worktree_table_state
        .selected()
        .and_then(|idx| app.worktrees.get(idx));

    // Split preview area into info panel (left) and git log (right)
    let chunks = Layout::horizontal([
        Constraint::Length(info_panel_width(area.width)),
        Constraint::Fill(1), // Git log: remaining space
    ])
    .split(area);

    render_info_panel(f, app, chunks[0], selected_worktree);
    render_git_log(f, app, chunks[1], selected_worktree);
}

/// Keep the end of `path` (the file name), prefixing `…` when cut.
fn truncate_start(path: &str, max: usize) -> String {
    let count = path.chars().count();
    if count <= max || max < 2 {
        return path.to_string();
    }
    let tail: String = path.chars().skip(count - (max - 1)).collect();
    format!("\u{2026}{tail}")
}

/// Display a path with the home directory replaced by `~`.
fn tilde_path(path: &std::path::Path) -> String {
    if let Some(home) = home::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.display())
        };
    }
    path.display().to_string()
}

/// Age and author of the newest commit in a `%h\t%ar\t%an\t%s` log.
fn last_commit(log: &str) -> Option<(&str, &str)> {
    let mut parts = log.lines().next()?.splitn(4, '\t');
    let _hash = parts.next()?;
    let age = parts.next()?;
    let author = parts.next()?;
    parts.next()?;
    Some((age, author))
}

/// Info panel takes ~45% of the preview, between 40 and 90 columns.
/// Most recent activity timestamp among agents running inside `worktree`.
/// An agent belongs to the worktree whose path is the longest prefix of its
/// cwd, so agents in nested worktrees are not counted for the parent.
fn last_agent_activity(
    agents: &[crate::multiplexer::AgentPane],
    worktree: &std::path::Path,
    all_worktrees: &[&std::path::Path],
) -> Option<u64> {
    agents
        .iter()
        .filter(|a| {
            all_worktrees
                .iter()
                .filter(|w| a.path.starts_with(w))
                .max_by_key(|w| w.as_os_str().len())
                .is_some_and(|owner| *owner == worktree)
        })
        .filter_map(|a| a.activity_ts())
        .max()
}

fn info_panel_width(total: u16) -> u16 {
    (u32::from(total) * 45 / 100)
        .clamp(40, 90)
        .min(u32::from(total)) as u16
}

/// Human label and colour for a PR's lifecycle state.
fn pr_state_label(
    pr: &crate::github::PrSummary,
    palette: &ThemePalette,
) -> (&'static str, ratatui::style::Color) {
    if pr.is_draft {
        return ("draft", palette.dimmed);
    }
    match pr.state.as_str() {
        "OPEN" => ("open", palette.success),
        "MERGED" => ("merged", palette.accent),
        "CLOSED" => ("closed", palette.danger),
        _ => ("unknown", palette.dimmed),
    }
}

/// Review decision plus requested reviewers, e.g. `changes requested · waiting on alice, @core`.
fn review_spans(
    pr: &crate::github::PrSummary,
    palette: &ThemePalette,
) -> Option<Vec<Span<'static>>> {
    let decision = match pr.review_decision.as_deref() {
        Some("APPROVED") => Some(("approved", palette.success)),
        Some("CHANGES_REQUESTED") => Some(("changes requested", palette.danger)),
        Some("REVIEW_REQUIRED") => Some(("review required", palette.warning)),
        _ => None,
    };
    if decision.is_none() && pr.reviewers.is_empty() {
        return None;
    }
    let mut spans = Vec::new();
    if let Some((text, color)) = decision {
        spans.push(Span::styled(text, Style::default().fg(color)));
    }
    if !pr.reviewers.is_empty() {
        if !spans.is_empty() {
            spans.push(Span::styled(
                " \u{b7} ",
                Style::default().fg(palette.dimmed),
            ));
        }
        spans.push(Span::styled(
            format!("waiting on {}", pr.reviewers.join(", ")),
            Style::default().fg(palette.dimmed),
        ));
    }
    Some(spans)
}

/// Human label and colour for aggregated CI state, with pass counts.
fn ci_label(
    state: &crate::github::CheckState,
    palette: &ThemePalette,
) -> (String, ratatui::style::Color) {
    use crate::github::CheckState;
    match state {
        CheckState::Success => ("passing".to_string(), palette.success),
        CheckState::Failure { passed, total } => {
            (format!("failing ({passed}/{total} passed)"), palette.danger)
        }
        CheckState::Pending { passed, total } => {
            (format!("running ({passed}/{total} passed)"), palette.accent)
        }
    }
}

/// Render the info panel showing worktree metadata.
fn render_info_panel(
    f: &mut Frame,
    app: &App,
    area: Rect,
    worktree: Option<&crate::workflow::types::WorktreeInfo>,
) {
    let label_style = Style::default().fg(app.palette.dimmed);
    let text_style = Style::default().fg(app.palette.text);

    let title = if let Some(wt) = worktree {
        format!(" {} ", wt.handle)
    } else {
        " Info ".to_string()
    };

    let block = format::panel_block(title, &app.palette);

    let Some(wt) = worktree else {
        let paragraph = Paragraph::new(Text::raw("(no worktree selected)")).block(block);
        f.render_widget(paragraph, area);
        return;
    };

    let mut lines: Vec<Line> = Vec::new();

    // Branch
    lines.push(Line::from(vec![
        Span::styled("Branch  ", label_style),
        Span::styled(&wt.branch, text_style),
    ]));

    // Worktree path, home shortened to ~ and trimmed from the start
    let path_max = (area.width.saturating_sub(2) as usize).saturating_sub(8);
    lines.push(Line::from(vec![
        Span::styled("Path    ", label_style),
        Span::styled(truncate_start(&tilde_path(&wt.path), path_max), label_style),
    ]));

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // Worktree age
    if let Some(created) = wt.created_at {
        lines.push(Line::from(vec![
            Span::styled("Age     ", label_style),
            Span::styled(
                format!("{} old", agent::format_age(now.saturating_sub(created))),
                text_style,
            ),
        ]));
    }

    // Git status details (base branch, ahead/behind, diff stats)
    let git_status = app.git_statuses.get(&wt.path);
    if let Some(status) = git_status {
        // Base branch + ahead/behind
        let mut base_spans = vec![Span::styled("Base    ", label_style)];
        if !status.base_branch.is_empty() {
            base_spans.push(Span::styled(&status.base_branch, text_style));
        } else {
            base_spans.push(Span::styled("main", text_style));
        }
        lines.push(Line::from(base_spans));

        // Remote tracking: ahead/behind are relative to the upstream branch
        let mut remote_spans = vec![Span::styled("Remote  ", label_style)];
        if !status.has_upstream {
            remote_spans.push(Span::styled(
                "not pushed (no upstream)",
                Style::default().fg(app.palette.warning),
            ));
        } else if status.ahead == 0 && status.behind == 0 {
            remote_spans.push(Span::styled(
                "in sync",
                Style::default().fg(app.palette.success),
            ));
        } else {
            if status.ahead > 0 {
                remote_spans.push(Span::styled(
                    format!("\u{2191}{} unpushed", status.ahead),
                    Style::default().fg(app.palette.info),
                ));
            }
            if status.ahead > 0 && status.behind > 0 {
                remote_spans.push(Span::styled(" \u{b7} ", label_style));
            }
            if status.behind > 0 {
                remote_spans.push(Span::styled(
                    format!("\u{2193}{} to pull", status.behind),
                    Style::default().fg(app.palette.accent),
                ));
            }
        }
        lines.push(Line::from(remote_spans));

        // Committed diff stats
        if status.lines_added > 0 || status.lines_removed > 0 {
            let mut diff_spans = vec![Span::styled("Diff    ", label_style)];
            if status.lines_added > 0 {
                diff_spans.push(Span::styled(
                    format!("+{}", status.lines_added),
                    Style::default().fg(app.palette.success),
                ));
            }
            if status.lines_added > 0 && status.lines_removed > 0 {
                diff_spans.push(Span::styled(" ", text_style));
            }
            if status.lines_removed > 0 {
                diff_spans.push(Span::styled(
                    format!("-{}", status.lines_removed),
                    Style::default().fg(app.palette.danger),
                ));
            }
            diff_spans.push(Span::styled(" committed", label_style));
            lines.push(Line::from(diff_spans));
        }

        // Uncommitted changes
        if status.uncommitted_added > 0 || status.uncommitted_removed > 0 {
            let mut uc_spans = vec![Span::styled("        ", label_style)];
            if status.uncommitted_added > 0 {
                uc_spans.push(Span::styled(
                    format!("+{}", status.uncommitted_added),
                    Style::default().fg(app.palette.success),
                ));
            }
            if status.uncommitted_added > 0 && status.uncommitted_removed > 0 {
                uc_spans.push(Span::styled(" ", text_style));
            }
            if status.uncommitted_removed > 0 {
                uc_spans.push(Span::styled(
                    format!("-{}", status.uncommitted_removed),
                    Style::default().fg(app.palette.danger),
                ));
            }
            uc_spans.push(Span::styled(" uncommitted", label_style));
            lines.push(Line::from(uc_spans));
        }

        // Rebase indicator
        if status.is_rebasing {
            let git_icons = crate::nerdfont::git_icons();
            lines.push(Line::from(vec![
                Span::styled("        ", label_style),
                Span::styled(
                    format!("{} ", git_icons.rebase),
                    Style::default().fg(app.palette.warning),
                ),
                Span::styled("rebase in progress", label_style),
            ]));
        }

        // Conflict indicator
        if status.has_conflict {
            lines.push(Line::from(vec![
                Span::styled("        ", label_style),
                Span::styled(
                    "conflict with base",
                    Style::default().fg(app.palette.danger),
                ),
            ]));
        }
    }

    // PR info
    if let Some(ref pr) = wt.pr_info {
        let pr_icons = crate::nerdfont::pr_icons();
        let (icon, color) = if pr.is_draft {
            (pr_icons.draft, app.palette.dimmed)
        } else {
            match pr.state.as_str() {
                "OPEN" => (pr_icons.open, app.palette.success),
                "MERGED" => (pr_icons.merged, app.palette.accent),
                "CLOSED" => (pr_icons.closed, app.palette.danger),
                _ => ("?", app.palette.dimmed),
            }
        };
        let mut pr_spans = vec![
            Span::styled("PR      ", label_style),
            Span::styled(format!("#{} ", pr.number), Style::default().fg(color)),
            Span::styled(icon, Style::default().fg(color)),
        ];
        let (state_label, state_color) = pr_state_label(pr, &app.palette);
        pr_spans.push(Span::styled(
            format!(" {state_label}"),
            Style::default().fg(state_color),
        ));
        match pr.mergeable.as_deref() {
            Some("CONFLICTING") => pr_spans.push(Span::styled(
                " \u{b7} merge conflicts",
                Style::default().fg(app.palette.danger),
            )),
            Some("MERGEABLE") if pr.state == "OPEN" => {
                pr_spans.push(Span::styled(" \u{b7} mergeable", label_style))
            }
            _ => {}
        }
        lines.push(Line::from(pr_spans));

        // PR title (truncated to fit)
        let inner_width = area.width.saturating_sub(2) as usize; // border
        let title_max = inner_width.saturating_sub(8); // label width
        let truncated_title = if pr.title.chars().count() > title_max {
            format!(
                "{}...",
                pr.title
                    .chars()
                    .take(title_max.saturating_sub(3))
                    .collect::<String>()
            )
        } else {
            pr.title.clone()
        };
        lines.push(Line::from(vec![
            Span::styled("        ", label_style),
            Span::styled(truncated_title, Style::default().fg(color)),
        ]));

        if pr.state == "OPEN"
            && let Some(review) = review_spans(pr, &app.palette)
        {
            let mut spans = vec![Span::styled("Review  ", label_style)];
            spans.extend(review);
            lines.push(Line::from(spans));
        }

        if !pr.labels.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("Labels  ", label_style),
                Span::styled(pr.labels.join(", "), Style::default().fg(app.palette.info)),
            ]));
        }

        if !pr.assignees.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("Assign  ", label_style),
                Span::styled(pr.assignees.join(", "), text_style),
            ]));
        }

        if !pr.closing_issues.is_empty() {
            let issues = pr
                .closing_issues
                .iter()
                .map(|i| format!("#{}", i.number))
                .collect::<Vec<_>>()
                .join(" ");
            lines.push(Line::from(vec![
                Span::styled("        closes ", label_style),
                Span::styled(issues, Style::default().fg(app.palette.info)),
            ]));
        }
    }

    // CI: prefer the live branch check summary, fall back to the PR's checks
    let ci = app
        .get_checks_for_worktree(wt)
        .map(|s| (&s.state, s.meta.as_ref()))
        .or_else(|| {
            wt.pr_info
                .as_ref()
                .and_then(|pr| pr.checks.as_ref().map(|c| (c, pr.check_meta.as_ref())))
        });
    if let Some((state, meta)) = ci {
        let (text, color) = ci_label(state, &app.palette);
        let icon = match state {
            crate::github::CheckState::Success => {
                crate::nerdfont::check_icons().success.to_string()
            }
            crate::github::CheckState::Failure { .. } => {
                crate::nerdfont::check_icons().failure.to_string()
            }
            crate::github::CheckState::Pending { .. } => {
                let frames = crate::ui::pr_status::SPINNER_FRAMES;
                frames[app.spinner_frame as usize % frames.len()].to_string()
            }
        };
        lines.push(Line::from(vec![
            Span::styled("CI      ", label_style),
            Span::styled(format!("{icon} {text}"), Style::default().fg(color)),
        ]));

        // Check detail: failing check name or running time
        let detail_spans = crate::ui::pr_status::format_check_details(
            state,
            meta,
            app.spinner_frame,
            &app.palette,
        );
        if !detail_spans.is_empty() {
            let mut line_spans = vec![Span::styled("        ", label_style)];
            line_spans.extend(detail_spans);
            lines.push(Line::from(line_spans));
        }

        // Every failing and running check by name
        if let Some(meta) = meta {
            let name_max = (area.width.saturating_sub(2) as usize).saturating_sub(10);
            let frames = crate::ui::pr_status::SPINNER_FRAMES;
            let spinner = frames[app.spinner_frame as usize % frames.len()].to_string();
            let failure_icon = crate::nerdfont::check_icons().failure.to_string();
            let named = meta
                .failing_names
                .iter()
                .map(|n| (n, &failure_icon, app.palette.danger))
                .chain(
                    meta.pending_names
                        .iter()
                        .map(|n| (n, &spinner, app.palette.accent)),
                )
                // Skip the first failure: the detail line above already names it
                .filter(|(n, _, _)| {
                    !matches!(state, crate::github::CheckState::Failure { .. })
                        || Some(n.as_str()) != meta.failing_name.as_deref()
                });
            const MAX_CHECKS: usize = 6;
            let mut shown = 0;
            let mut hidden = 0;
            for (name, icon, color) in named {
                if shown == MAX_CHECKS {
                    hidden += 1;
                    continue;
                }
                shown += 1;
                lines.push(Line::from(vec![
                    Span::styled("        ", label_style),
                    Span::styled(
                        format!("{icon} {}", truncate(name, name_max)),
                        Style::default().fg(color),
                    ),
                ]));
            }
            if hidden > 0 {
                lines.push(Line::from(vec![
                    Span::styled("        ", label_style),
                    Span::styled(format!("\u{2026} {hidden} more"), label_style),
                ]));
            }
        }
    }

    // Last commit: author and age
    if let Some((age, author)) = app.worktree_preview.as_deref().and_then(last_commit) {
        lines.push(Line::from(vec![
            Span::styled("Commit  ", label_style),
            Span::styled(author.to_string(), text_style),
            Span::styled(format!(" \u{b7} {age}"), label_style),
        ]));
    }

    // Stash entries made on this branch
    if let Some(count) = app.worktree_stashes.filter(|c| *c > 0) {
        let noun = if count == 1 { "entry" } else { "entries" };
        lines.push(Line::from(vec![
            Span::styled("Stash   ", label_style),
            Span::styled(
                format!("{count} {noun}"),
                Style::default().fg(app.palette.warning),
            ),
        ]));
    }

    // Agent status

    if wt.agent_status.is_some() {
        let mut agent_spans = vec![Span::styled("Agent   ", label_style)];
        for (text, style) in format_agent_status_summary(
            wt.agent_status.as_ref(),
            &app.config.status_icons,
            app.spinner_frame,
            &app.palette,
            AgentStatusFormat::DetailLine,
        ) {
            agent_spans.push(Span::styled(text, style));
        }
        let worktree_paths: Vec<&std::path::Path> =
            app.worktrees.iter().map(|w| w.path.as_path()).collect();
        if let Some(ts) = last_agent_activity(&app.agents, &wt.path, &worktree_paths) {
            agent_spans.push(Span::styled(
                format!(
                    " \u{b7} active {} ago",
                    agent::format_age(now.saturating_sub(ts))
                ),
                label_style,
            ));
        }
        lines.push(Line::from(agent_spans));
    }

    // Mux window
    let mux_spans = vec![
        Span::styled("Mux     ", label_style),
        if wt.has_mux_window {
            Span::styled("\u{25cf} active", Style::default().fg(app.palette.success))
        } else {
            Span::styled("- none", Style::default().fg(app.palette.dimmed))
        },
    ];
    lines.push(Line::from(mux_spans));

    // Listening ports: `dev → :3000 (node 4123)`
    for (i, l) in app.ports_of(&wt.path).into_iter().enumerate() {
        let label = if i == 0 { "Ports   " } else { "        " };
        lines.push(Line::from(vec![
            Span::styled(label, label_style),
            Span::styled(
                format!("{} → :{}", l.tool().unwrap_or("-"), l.port),
                Style::default().fg(app.palette.info),
            ),
            Span::styled(
                format!(" ({} {})", l.command, l.pid),
                Style::default().fg(app.palette.dimmed),
            ),
        ]));
    }

    // Uncommitted / conflicted files, as many as fit
    if let Some(files) = &app.worktree_files {
        let inner_width = area.width.saturating_sub(2) as usize;
        let inner_height = area.height.saturating_sub(2) as usize;
        let conflicts = files.iter().filter(|f| f.is_conflict()).count();
        let mut header = vec![Span::styled("Files   ", label_style)];
        if files.is_empty() {
            header.push(Span::styled(
                "clean",
                Style::default().fg(app.palette.success),
            ));
        } else {
            header.push(Span::styled(format!("{} changed", files.len()), text_style));
            if conflicts > 0 {
                header.push(Span::styled(
                    format!(" \u{b7} {conflicts} conflicted"),
                    Style::default().fg(app.palette.danger),
                ));
            }
        }
        lines.push(Line::from(header));

        let room = inner_height.saturating_sub(lines.len());
        let shown = if files.len() > room {
            room.saturating_sub(1)
        } else {
            files.len()
        };
        for file in files.iter().take(shown) {
            let color = if file.is_conflict() {
                app.palette.danger
            } else if file.is_untracked() {
                app.palette.dimmed
            } else {
                app.palette.warning
            };
            let path_max = inner_width.saturating_sub(11);
            lines.push(Line::from(vec![
                Span::styled("        ", label_style),
                Span::styled(
                    format!("{} ", file.code.replace(' ', "\u{b7}")),
                    Style::default().fg(color),
                ),
                Span::styled(truncate_start(&file.path, path_max), text_style),
            ]));
        }
        if shown < files.len() && room > 0 {
            lines.push(Line::from(Span::styled(
                format!("        \u{2026} {} more", files.len() - shown),
                label_style,
            )));
        }
    }

    let paragraph = Paragraph::new(Text::from(lines)).block(block);
    f.render_widget(paragraph, area);
}

/// Render the styled git log panel.
fn render_git_log(
    f: &mut Frame,
    app: &App,
    area: Rect,
    worktree: Option<&crate::workflow::types::WorktreeInfo>,
) {
    let block = format::panel_block(" Git Log ", &app.palette);

    let text = match (&app.worktree_preview, worktree) {
        (Some(log), Some(_)) if !log.trim().is_empty() => {
            let hash_style = Style::default().fg(app.palette.accent);
            let date_style = Style::default().fg(app.palette.dimmed);
            let msg_style = Style::default().fg(app.palette.text);

            let lines: Vec<Line> = log
                .lines()
                .map(|line| {
                    let parts: Vec<&str> = line.splitn(4, '\t').collect();
                    if parts.len() == 4 {
                        Line::from(vec![
                            Span::styled(parts[0], hash_style),
                            Span::styled("  ", date_style),
                            Span::styled(parts[1], date_style),
                            Span::styled("  ", msg_style),
                            Span::styled(parts[3], msg_style),
                        ])
                    } else {
                        // Fallback for lines that don't match format
                        Line::styled(line, msg_style)
                    }
                })
                .collect();
            Text::from(lines)
        }
        (None, Some(_)) => Text::raw(""),
        (Some(_), Some(_)) => Text::raw("(no commits)"),
        (_, None) => Text::raw(""),
    };

    let paragraph = Paragraph::new(text).block(block);
    f.render_widget(paragraph, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DEFAULT_WORKTREE_COLUMNS, ThemeConfig, ThemeMode};
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, widgets::TableState};

    fn palette() -> ThemePalette {
        ThemePalette::from_config(&ThemeConfig::default(), ThemeMode::Dark)
    }

    fn row() -> WorktreeRowData {
        WorktreeRowData {
            marked: false,
            jump_key: "1".into(),
            project: "proj".into(),
            worktree_display: "wt".into(),
            is_main: false,
            is_current: false,
            git_spans: vec![("+1".into(), Style::default())],
            pr_spans: vec![("#7".into(), Style::default())],
            pr_title: "fix the dashboard".into(),
            pr_issues: "#308 #270".into(),
            agent_line: Line::from("working"),
            has_mux_window: true,
            ports: String::new(),
            age: "2h".into(),
        }
    }

    fn render(
        columns: &[WorktreeColumn],
        rows: Vec<WorktreeRowData>,
        width: u16,
        selected: Option<usize>,
    ) -> Buffer {
        let palette = palette();
        let table = build_worktree_table(
            columns,
            rows,
            worktree_width_budget(width),
            format::ResourceHeaderState {
                palette: &palette,
                spinner_frame: 0,
                git_fetching: false,
                pr_fetching: false,
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(width, 4)).unwrap();
        let mut state = TableState::default().with_selected(selected);
        terminal
            .draw(|f| f.render_stateful_widget(table, f.area(), &mut state))
            .unwrap();
        assert_eq!(state.selected(), selected);
        terminal.backend().buffer().clone()
    }

    fn line(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn worktree_table_preserves_default_layout() {
        let buffer = render(&DEFAULT_WORKTREE_COLUMNS, vec![row()], 80, None);
        assert_eq!(
            line(&buffer, 0),
            "#  Project Worktree  Git   PR    Mux  Age  Agent"
        );
        assert_eq!(
            line(&buffer, 1),
            "1  proj    wt        +1    #7    ●    2h   working"
        );
    }

    #[test]
    fn worktree_table_reorders_headers_and_cells() {
        use WorktreeColumn::*;
        let buffer = render(
            &[Agent, Age, Mux, Pr, Git, Worktree, Project, Number],
            vec![row()],
            80,
            None,
        );
        assert_eq!(
            line(&buffer, 0),
            "Agent   Age  Mux  PR    Git   Worktree  Project #"
        );
        assert_eq!(
            line(&buffer, 1),
            "working 2h   ●    #7    +1    wt        proj    1"
        );
    }

    #[test]
    fn worktree_table_omits_unlisted_columns_at_narrow_width() {
        use WorktreeColumn::*;
        let buffer = render(&[Worktree, Agent], vec![row()], 24, None);
        assert_eq!(line(&buffer, 0), "Worktree  Agent");
        assert_eq!(line(&buffer, 1), "wt        working");
    }

    #[test]
    fn worktree_table_renders_opt_in_pr_metadata_without_pr_status() {
        use WorktreeColumn::*;
        let buffer = render(&[PrTitle, PrIssues], vec![row()], 60, None);
        assert_eq!(line(&buffer, 0), "PR Title           PR Issues");
        assert_eq!(line(&buffer, 1), "fix the dashboard  #308 #270");
    }

    #[test]
    fn agent_width_uses_display_cells_and_fits_header() {
        use WorktreeColumn::*;
        for (agent, expected) in [("", "Agent Mux"), ("作業中です", "Agent      Mux")] {
            let mut data = row();
            data.agent_line = Line::from(agent);
            let buffer = render(&[Agent, Mux], vec![data], 40, None);
            assert_eq!(line(&buffer, 0), expected);
        }
    }

    #[test]
    fn trailing_agent_fills_after_pr_is_hidden() {
        use WorktreeColumn::*;
        let columns = visible_columns(&[Agent, Pr], false);
        assert_eq!(columns, [Agent]);
        let mut data = row();
        data.agent_line = Line::from("working").right_aligned();
        let buffer = render(&columns, vec![data], 20, None);
        assert_eq!(line(&buffer, 1), "             working");
    }

    #[test]
    fn pr_visibility_preserves_order_and_pr_only_fallback() {
        use WorktreeColumn::*;
        assert_eq!(
            visible_columns(&[Agent, Pr, Worktree], false),
            [Agent, Worktree]
        );
        assert_eq!(
            visible_columns(&[Agent, Pr, Worktree], true),
            [Agent, Pr, Worktree]
        );
        assert_eq!(visible_columns(&[Pr], false), [Pr]);
        let mut data = row();
        data.pr_spans = format_pr_status(None, None, false, 0, &palette());
        let buffer = render(&visible_columns(&[Pr], false), vec![data], 20, None);
        assert_eq!(line(&buffer, 0), "PR");
        assert_eq!(line(&buffer, 1), "-");
    }

    #[test]
    fn info_panel_width_scales_and_clamps() {
        assert_eq!(info_panel_width(60), 40);
        assert_eq!(info_panel_width(150), 67);
        assert_eq!(info_panel_width(300), 90);
        assert_eq!(info_panel_width(30), 30);
    }

    #[test]
    fn last_agent_activity_skips_agents_of_nested_worktrees() {
        use std::path::{Path, PathBuf};
        let agent = |path: &str, ts: u64| crate::multiplexer::AgentPane {
            session: String::new(),
            window_name: String::new(),
            pane_id: String::new(),
            window_id: String::new(),
            window_index: None,
            path: PathBuf::from(path),
            pane_title: None,
            status: None,
            status_ts: Some(ts),
            activity_ts: Some(ts),
            updated_ts: None,
            window_cmd: None,
            agent_command: None,
            agent_kind: None,
            prompt: None,
            remote: None,
        };
        let agents = [
            agent("/repo/src", 100),
            agent("/repo/.worktrees/feat", 300),
            agent("/other", 500),
        ];
        let all = [Path::new("/repo"), Path::new("/repo/.worktrees/feat")];
        assert_eq!(last_agent_activity(&agents, all[0], &all), Some(100));
        assert_eq!(last_agent_activity(&agents, all[1], &all), Some(300));
        assert_eq!(last_agent_activity(&agents, Path::new("/none"), &all), None);
    }

    #[test]
    fn last_commit_reads_age_and_author() {
        let log = "abc123\t2 hours ago\tAdam\tfix: thing\ndef456\t1 day ago\tBob\tinit";
        assert_eq!(last_commit(log), Some(("2 hours ago", "Adam")));
        assert_eq!(last_commit(""), None);
        assert_eq!(last_commit("abc\tnow\tmsg"), None);
    }

    #[test]
    fn truncate_start_keeps_file_name() {
        assert_eq!(truncate_start("src/a.rs", 20), "src/a.rs");
        assert_eq!(
            truncate_start("src/deep/path/file.rs", 8),
            "\u{2026}file.rs"
        );
    }

    #[test]
    fn reordered_table_preserves_row_styles_and_selection() {
        use WorktreeColumn::*;
        let mut current = row();
        current.is_current = true;
        let mut main = row();
        main.is_main = true;
        main.has_mux_window = false;
        let palette = palette();
        let buffer = render(&[Mux, Worktree], vec![current, main], 30, Some(1));
        assert_eq!(buffer[(7, 1)].fg, palette.current_worktree_fg);
        assert_eq!(buffer[(7, 1)].bg, palette.current_row_bg);
        assert_eq!(buffer[(7, 2)].fg, palette.dimmed);
        assert_eq!(buffer[(7, 2)].bg, palette.highlight_row_bg);
        assert_eq!(buffer[(2, 1)].fg, palette.success);
        assert_eq!(buffer[(2, 2)].fg, palette.dimmed);
        assert_eq!(buffer[(0, 2)].symbol(), "▌");
    }

    #[test]
    fn worktree_width_budget_scales_with_the_pane() {
        // Narrow panes keep the historical fixed width.
        assert_eq!(worktree_width_budget(40), 25);
        assert_eq!(worktree_width_budget(50), 25);
        // Wider panes get proportionally more, up to a ceiling.
        assert_eq!(worktree_width_budget(120), 60);
        assert_eq!(worktree_width_budget(200), 80);
        assert_eq!(worktree_width_budget(400), 80);
    }

    #[test]
    fn worktree_column_uses_the_extra_width_in_a_wide_pane() {
        let long = "feat/some-rather-long-branch-name";
        let mut r = row();
        r.worktree_display = long.into();
        let buffer = render(&[WorktreeColumn::Worktree], vec![r], 120, None);
        assert!(
            line(&buffer, 1).contains(long),
            "long worktree label should survive in a wide pane, got {:?}",
            line(&buffer, 1)
        );
    }
}
