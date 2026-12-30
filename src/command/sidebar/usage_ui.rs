//! Draws memory and dev servers: a line below each agent and a footer grid for
//! the whole account.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::app::SidebarApp;
use super::ui::{now_secs, pad_spans_to_width, stale_color, tile_divider};
use super::usage::{DevServer, InfoItem, WindowUsage};
use crate::command::cleanup::format_local;
use crate::multiplexer::AgentPane;
use crate::ui::theme::ThemePalette;
use crate::usage::ScopedWindow;
use crate::usage::format::{
    Level, elapsed_percent, format_duration, level, marker_cell, until_reset,
};
use crate::util::{display_width, truncate_with_ellipsis};

const GB: u64 = 1024 * 1024 * 1024;

const SEPARATOR: &str = " · ";

/// Narrower compact rows need every column for the name.
const COMPACT_MIN_WIDTH: usize = 30;

/// Rows the footer leaves to the list.
const MIN_LIST_ROWS: u16 = 8;

/// Columns between the two halves of the footer grid.
const GRID_GAP: usize = 2;

/// Columns of the bar in an agent's line, and the narrowest line that has one.
const AGENT_BAR: usize = 8;
const AGENT_BAR_MIN_WIDTH: usize = 26;

/// One value of the footer: the label on the left, the value on the right and,
/// for a value out of a known maximum, a bar below them.
#[derive(Debug, Clone, PartialEq)]
struct Cell {
    label: &'static str,
    value: String,
    color: Color,
    /// Used part of the maximum. Above 1.0 when it is exceeded.
    share: Option<f64>,
}

impl Cell {
    fn width(&self) -> usize {
        display_width(self.label) + 1 + display_width(&self.value)
    }
}

/// Body of the extra line of an agent's tile, exactly `width` columns wide.
/// `None` when there is nothing to show.
pub(super) fn agent_line(
    app: &SidebarApp,
    agent: &AgentPane,
    width: usize,
    is_stale: bool,
) -> Option<Vec<Span<'static>>> {
    let window = window_usage(app, agent)?;
    if width >= AGENT_BAR_MIN_WIDTH
        && let Some(spans) = agent_bar_line(app, window, width, is_stale)
    {
        return Some(spans);
    }
    let mut spans = memory_spans(app, window, is_stale);
    // A number cut in the middle would be a wrong one.
    while spans_width(&spans) > width {
        spans.pop();
    }

    if app.usage.shows(InfoItem::DevServer) {
        let dimmed = Style::default().fg(app.palette.dimmed);
        let taken = if spans.is_empty() {
            0
        } else {
            spans_width(&spans) + display_width(SEPARATOR)
        };
        if let Some(text) = server_text(&window.servers, width.saturating_sub(taken)) {
            if !spans.is_empty() {
                spans.push(Span::styled(SEPARATOR, dimmed));
            }
            spans.push(Span::styled(text, dimmed));
        }
    }

    if spans.is_empty() {
        return None;
    }
    pad_spans_to_width(&mut spans, width, None);
    Some(spans)
}

/// The line with a bar that shows how much of the window's limit is used. The
/// columns are fixed, so that the lines of all agents align. `None` without a
/// limit to compare with.
fn agent_bar_line(
    app: &SidebarApp,
    window: &WindowUsage,
    width: usize,
    is_stale: bool,
) -> Option<Vec<Span<'static>>> {
    let usage = &app.usage;
    let palette = &app.palette;
    let used = window.memory_bytes;
    let limit = usage.limit.filter(|limit| limit.bytes > 0)?.bytes;
    if used == 0 || !usage.shows(InfoItem::Memory) || !usage.shows(InfoItem::LimitColors) {
        return None;
    }
    let style = |color| Style::default().fg(stale_color(palette, is_stale, color));
    let color = alert_color(palette, used, limit, 50, 80).unwrap_or(palette.success);

    let mut spans = bar(
        THIN,
        used as f64 / limit as f64,
        AGENT_BAR,
        style(color),
        palette,
    );
    let number = format!("{}G", number(used));
    spans.push(Span::styled(format!(" {number:>4}"), style(color)));
    if usage.shows(InfoItem::Trend) {
        let arrow = if window.rising { " ↑" } else { "  " };
        spans.push(Span::styled(arrow, style(palette.warning)));
    }
    if usage.shows(InfoItem::DevServer) {
        let room = width.saturating_sub(spans_width(&spans) + 1);
        if let Some(text) = server_text(&window.servers, room) {
            spans.push(Span::styled(format!(" {text}"), style(palette.info)));
        }
    }
    pad_spans_to_width(&mut spans, width, None);
    Some(spans)
}

/// Memory for the end of an agent's row in the compact layout, with a leading
/// space. `None` when there is nothing to show or `width`, the width of the
/// whole row, is too small.
pub(super) fn compact_suffix(
    app: &SidebarApp,
    agent: &AgentPane,
    width: usize,
    is_stale: bool,
) -> Option<Vec<Span<'static>>> {
    if width < COMPACT_MIN_WIDTH {
        return None;
    }
    let mut spans = memory_spans(app, window_usage(app, agent)?, is_stale);
    if spans.is_empty() {
        return None;
    }
    spans.insert(0, Span::raw(" "));
    Some(spans)
}

/// Draw the footer at the bottom of `area` and return what is left above it.
pub(super) fn render_footer(f: &mut Frame, app: &SidebarApp, area: Rect) -> Rect {
    let over = app
        .usage
        .last_over
        .filter(|_| app.usage.shows(InfoItem::LastOver))
        .map(|at| over_time(&format_local(at), &format_local(now_secs())));
    let width = area.width as usize;
    let cells = footer_cells(app, over);
    let room = area.height.saturating_sub(MIN_LIST_ROWS) as usize;
    // The numbers say more than the bars, and the bars more than the space around.
    let mut lines = Vec::new();
    for bars in [Bars::Spaced, Bars::Tight, Bars::Hidden] {
        lines = footer_grid(&cells, width, bars, &app.palette);
        if lines.len() <= room {
            break;
        }
    }
    // The limits of the plan go last, so that they stay when rows run out.
    let claude = |bars| {
        claude_lines(
            &app.usage.claude,
            now_secs() as i64,
            width,
            bars,
            &app.palette,
        )
    };
    let mut plan = claude(Bars::Spaced);
    for bars in [Bars::Tight, Bars::Hidden] {
        if lines.len() + plan.len() <= room {
            break;
        }
        plan = claude(bars);
    }
    lines.append(&mut plan);
    // The bottom rows matter most.
    lines.drain(..lines.len().saturating_sub(room));
    if lines.is_empty() {
        return area;
    }
    if lines.len() < room {
        lines.insert(0, tile_divider(app, width));
    }

    let height = lines.len() as u16;
    let list = Rect {
        height: area.height - height,
        ..area
    };
    let footer = Rect {
        y: list.bottom(),
        height,
        ..area
    };
    f.render_widget(Paragraph::new(lines), footer);
    list
}

/// Usage of the agent's window. Remote agents run on another machine, so the
/// local window says nothing about them.
fn window_usage<'a>(app: &'a SidebarApp, agent: &AgentPane) -> Option<&'a WindowUsage> {
    if agent.remote.is_some() {
        return None;
    }
    app.usage.windows.get(&agent.window_id)
}

/// Memory of a window with the limit it gets close to and the trend arrow.
fn memory_spans(app: &SidebarApp, window: &WindowUsage, is_stale: bool) -> Vec<Span<'static>> {
    let usage = &app.usage;
    let palette = &app.palette;
    let styled = |text: String, color: Color| {
        Span::styled(
            text,
            Style::default().fg(stale_color(palette, is_stale, color)),
        )
    };
    let used = window.memory_bytes;
    let near_limit = usage
        .limit
        .filter(|limit| usage.shows(InfoItem::LimitColors) && limit.bytes > 0)
        .and_then(|limit| Some((limit, alert_color(palette, used, limit.bytes, 50, 80)?)));

    let mut spans = Vec::new();
    if let Some((limit, color)) = near_limit {
        let text = format!("{}/{}G", number(used), limit_number(limit.bytes));
        spans.push(styled(text, color));
    } else if usage.shows(InfoItem::Memory) && used > 0 {
        let compared = usage.shows(InfoItem::LimitColors) && usage.limit.is_some();
        let color = if compared {
            palette.success
        } else {
            palette.dimmed
        };
        spans.push(styled(format!("{}G", number(used)), color));
    }
    if usage.shows(InfoItem::Trend) && window.rising {
        let text = if spans.is_empty() { "mem ↑" } else { " ↑" };
        spans.push(styled(text.to_string(), palette.warning));
    }
    spans
}

/// The first server and how many more there are, in the longest form that fits
/// into `room` columns.
fn server_text(servers: &[DevServer], room: usize) -> Option<String> {
    let first = servers.first()?;
    let name = &first.name;
    let port = first
        .port
        .map(|port| format!(" :{port}"))
        .unwrap_or_default();
    let more = match servers.len() {
        1 => String::new(),
        count => format!(" +{}", count - 1),
    };
    // A port cut in the middle would be a wrong one, so it goes as a whole.
    [format!("{name}{port}{more}"), format!("{name}{more}")]
        .into_iter()
        .find(|text| display_width(text) <= room)
        .or_else(|| (room > 1).then(|| truncate_with_ellipsis(name, room)))
}

/// Values of the footer. `over` is the time a window was last over the limit.
fn footer_cells(app: &SidebarApp, over: Option<String>) -> Vec<Cell> {
    let usage = &app.usage;
    let palette = &app.palette;
    let plain = |label, value, color| Cell {
        label,
        value,
        color,
        share: None,
    };

    let mut cells = Vec::new();
    if usage.shows(InfoItem::AccountMemory)
        && let Some(account) = usage.account
    {
        let used = number(account.used_bytes);
        cells.push(match account.total_bytes.filter(|total| *total > 0) {
            Some(total) => Cell {
                label: "RAM",
                value: format!("{used}/{}G", number(total).trim_end_matches(".0")),
                color: alert_color(palette, account.used_bytes, total, 80, 90)
                    .unwrap_or(palette.success),
                share: Some(account.used_bytes as f64 / total as f64),
            },
            None => plain("RAM", format!("{used}G"), palette.text),
        });
    }
    if usage.shows(InfoItem::DevServers)
        && let Some(count) = usage.dev_servers
    {
        match usage.max_dev_servers {
            Some(max) => cells.push(Cell {
                label: "DEV",
                value: format!("{count}/{max}"),
                color: if count > max as usize {
                    palette.danger
                } else if count > 0 && count == max as usize {
                    palette.warning
                } else {
                    palette.success
                },
                share: Some(count as f64 / f64::from(max.max(1))),
            }),
            None if count > 0 => cells.push(plain("DEV", count.to_string(), palette.text)),
            None => {}
        }
    }
    if let Some(limit) = usage.limit.filter(|_| usage.shows(InfoItem::Limit)) {
        let action = if limit.closes { "close" } else { "log" };
        let value = format!("{}G {action}", limit_number(limit.bytes));
        cells.push(plain("LIMIT", value, palette.info));
    }
    if let Some(over) = over {
        // Only today's has a time.
        let color = if over.contains(':') {
            palette.warning
        } else {
            palette.text
        };
        cells.push(plain("LAST OVER", over, color));
    }
    if usage.shows(InfoItem::Leftovers)
        && let Some(count) = usage.leftovers.filter(|count| *count > 0)
    {
        cells.push(plain("CLEAN UP", format!("⚠ {count}"), palette.warning));
    }
    // The bars stay together at the bottom.
    cells.sort_by_key(|cell| cell.share.is_some());
    cells
}

/// How the footer draws its bars.
#[derive(Clone, Copy, PartialEq)]
enum Bars {
    /// With an empty row above and below.
    Spaced,
    Tight,
    Hidden,
}

/// Each limit of the Claude plan: how much is used and how long until it
/// resets, above a bar with a marker at the share of the window that has passed.
fn claude_lines(
    windows: &[ScopedWindow],
    now: i64,
    width: usize,
    bars: Bars,
    palette: &ThemePalette,
) -> Vec<Line<'static>> {
    // One blank column at each edge.
    let inner = width.saturating_sub(2);
    if inner == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for ScopedWindow { label, window } in windows {
        let Some(percent) = window.used_percent else {
            continue;
        };
        let color = match level(percent) {
            Level::Ok => palette.success,
            Level::Warn => palette.warning,
            Level::Critical => palette.danger,
        };
        let left = until_reset(window, now)
            .map(|left| format!(" · {}", format_duration(left)))
            .unwrap_or_default();
        let value = truncate_with_ellipsis(&format!("{percent}%{left}"), inner);
        let room = inner.saturating_sub(display_width(&value) + 1);
        let label = truncate_with_ellipsis(label, room);
        let gap = inner.saturating_sub(display_width(&label) + display_width(&value));
        lines.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(label, Style::default().fg(palette.dimmed)),
            Span::raw(" ".repeat(gap)),
            Span::styled(value, Style::default().fg(color)),
        ]));
        if bars == Bars::Hidden {
            continue;
        }
        let mut spans = bar(
            THICK,
            f64::from(percent) / 100.0,
            inner,
            Style::default().fg(color),
            palette,
        );
        if let Some(elapsed) = elapsed_percent(window, now) {
            spans = with_marker(spans, marker_cell(elapsed, inner), palette);
        }
        spans.insert(0, Span::raw(" "));
        lines.push(Line::from(spans));
        if bars == Bars::Spaced {
            lines.push(Line::default());
        }
    }
    lines
}

/// `bar` with the column `at` replaced by the time marker.
fn with_marker(bar: Vec<Span<'static>>, at: usize, palette: &ThemePalette) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut start = 0;
    for span in bar {
        let columns: Vec<char> = span.content.chars().collect();
        let end = start + columns.len();
        if (start..end).contains(&at) {
            let split = at - start;
            let part = |chars: &[char]| Span::styled(chars.iter().collect::<String>(), span.style);
            spans.push(part(&columns[..split]));
            spans.push(Span::styled("┃", Style::default().fg(palette.text)));
            spans.push(part(&columns[split + 1..]));
        } else {
            spans.push(span);
        }
        start = end;
    }
    spans
}

/// Two cells side by side when all of them fit, else one below the other.
fn footer_grid(
    cells: &[Cell],
    width: usize,
    bars: Bars,
    palette: &ThemePalette,
) -> Vec<Line<'static>> {
    // One blank column at each edge.
    let inner = width.saturating_sub(2);
    if inner == 0 {
        return Vec::new();
    }
    let half = inner.saturating_sub(GRID_GAP) / 2;
    let (columns, cell_width) = if cells.iter().all(|cell| cell.width() <= half) {
        (2, half)
    } else {
        (1, inner)
    };

    let line = |parts: Vec<Vec<Span<'static>>>| {
        let mut spans = Vec::new();
        for (idx, part) in parts.into_iter().enumerate() {
            spans.push(Span::raw(" ".repeat(if idx == 0 { 1 } else { GRID_GAP })));
            spans.extend(part);
        }
        Line::from(spans)
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    let groups = cells.chunk_by(|a, b| a.share.is_some() == b.share.is_some());
    for row in groups.flat_map(|group| group.chunks(columns)) {
        let has_bar = row.iter().any(|cell| cell.share.is_some());
        if has_bar && bars == Bars::Spaced && lines.last().is_some_and(|last| last.width() > 0) {
            lines.push(Line::default());
        }
        lines.push(line(
            row.iter()
                .map(|cell| cell_text(cell, cell_width, palette))
                .collect(),
        ));
        if bars != Bars::Hidden && has_bar {
            lines.push(line(
                row.iter()
                    .map(|cell| match cell.share {
                        Some(share) => bar(
                            THICK,
                            share,
                            cell_width,
                            Style::default().fg(cell.color),
                            palette,
                        ),
                        None => vec![Span::raw(" ".repeat(cell_width))],
                    })
                    .collect(),
            ));
            if bars == Bars::Spaced {
                lines.push(Line::default());
            }
        }
    }
    lines
}

/// The label and the value at the two ends of `width` columns. Without room for
/// both only the value is left.
fn cell_text(cell: &Cell, width: usize, palette: &ThemePalette) -> Vec<Span<'static>> {
    let label = if cell.width() <= width {
        cell.label
    } else {
        ""
    };
    let value = truncate_with_ellipsis(&cell.value, width);
    let gap = width.saturating_sub(display_width(label) + display_width(&value));
    vec![
        Span::styled(label, Style::default().fg(palette.dimmed)),
        Span::raw(" ".repeat(gap)),
        Span::styled(value, Style::default().fg(cell.color)),
    ]
}

/// The character of a bar next to the text of an agent: a line in the middle of
/// the row.
const THIN: &str = "━";
/// The character of a bar in the footer. It leaves a gap below the text above it.
const THICK: &str = "▆";

/// A bar of `width` columns. It is empty only for nothing and full only from the
/// maximum on, so rounding hides neither.
fn bar(
    column: &str,
    share: f64,
    width: usize,
    filled: Style,
    palette: &ThemePalette,
) -> Vec<Span<'static>> {
    let columns = if share <= 0.0 {
        0
    } else if share >= 1.0 {
        width
    } else {
        let most = width.saturating_sub(1).max(1);
        ((share * width as f64).round() as usize)
            .clamp(1, most)
            .min(width)
    };
    vec![
        Span::styled(column.repeat(columns), filled),
        Span::styled(
            column.repeat(width.saturating_sub(columns)),
            Style::default().fg(palette.border),
        ),
    ]
}

/// The time for today and the date for other days. Both arguments have the form
/// `YYYY-MM-DD HH:MM`.
fn over_time(over: &str, now: &str) -> String {
    match over.split_once(' ') {
        Some((date, time)) if now.starts_with(date) => time.to_string(),
        Some((date, _)) => date.get(5..).unwrap_or(date).to_string(),
        None => over.to_string(),
    }
}

/// The colour for `used` from `warning` and from `danger` percent of `limit` on.
fn alert_color(
    palette: &ThemePalette,
    used: u64,
    limit: u64,
    warning: u64,
    danger: u64,
) -> Option<Color> {
    // Compares the number that is shown: a rounded value can be a few bytes
    // below the threshold it stands for.
    let used = u128::from(tenths(used)) * u128::from(GB) * 10;
    let reaches = |percent: u64| used >= u128::from(limit) * u128::from(percent);
    if reaches(danger) {
        Some(palette.danger)
    } else if reaches(warning) {
        Some(palette.warning)
    } else {
        None
    }
}

/// Tenths of a GB, rounded.
fn tenths(bytes: u64) -> u64 {
    (bytes as f64 * 10.0 / GB as f64).round() as u64
}

/// GB with one decimal below 10 and none from 10 on.
fn number(bytes: u64) -> String {
    match tenths(bytes) {
        tenths @ 0..100 => format!("{}.{}", tenths / 10, tenths % 10),
        tenths => ((tenths + 5) / 10).to_string(),
    }
}

/// GB of a limit, with a decimal only when it has one.
fn limit_number(bytes: u64) -> String {
    let tenths = tenths(bytes);
    let text = format!("{}.{}", tenths / 10, tenths % 10);
    text.trim_end_matches(".0").to_string()
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| display_width(&span.content)).sum()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::command::sidebar::app::TemplateError;
    use crate::command::sidebar::usage::{AccountMemory, UsageSnapshot, WindowLimit};

    /// Tenths of a GB in bytes, cut to whole bytes like a measured value.
    fn gb(tenths: u64) -> u64 {
        tenths * GB / 10
    }

    fn app(items: &[InfoItem]) -> SidebarApp {
        let mut app = SidebarApp::test_with_template_error(TemplateError {
            location: String::new(),
            message: String::new(),
        });
        app.usage = UsageSnapshot {
            items: items.to_vec(),
            limit: Some(WindowLimit {
                bytes: gb(80),
                closes: false,
            }),
            ..Default::default()
        };
        app
    }

    fn app_with_window(
        items: &[InfoItem],
        memory: u64,
        rising: bool,
        servers: &[&str],
    ) -> SidebarApp {
        let servers = servers
            .iter()
            .map(|server| match server.split_once(':') {
                Some((name, port)) => DevServer {
                    name: name.to_string(),
                    port: port.parse().ok(),
                },
                None => DevServer {
                    name: server.to_string(),
                    port: None,
                },
            })
            .collect();
        let mut app = app(items);
        app.usage.windows.insert(
            "@1".to_string(),
            WindowUsage {
                memory_bytes: gb(memory),
                rising,
                servers,
            },
        );
        app
    }

    fn full_footer_app() -> SidebarApp {
        let mut app = app(&InfoItem::ALL);
        app.usage.account = Some(AccountMemory {
            used_bytes: gb(100),
            total_bytes: Some(gb(300)),
        });
        app.usage.dev_servers = Some(1);
        app.usage.max_dev_servers = Some(2);
        app.usage.leftovers = Some(3);
        app
    }

    fn agent() -> AgentPane {
        AgentPane {
            session: "main".to_string(),
            window_name: "wm-feature".to_string(),
            pane_id: "%1".to_string(),
            window_id: "@1".to_string(),
            window_index: None,
            path: PathBuf::from("/example/feature"),
            pane_title: None,
            status: None,
            status_ts: None,
            activity_ts: None,
            updated_ts: None,
            window_cmd: None,
            agent_command: None,
            agent_kind: None,
            prompt: None,
            remote: None,
        }
    }

    fn text(spans: &[Span<'_>]) -> String {
        spans.iter().map(|span| span.content.as_ref()).collect()
    }

    fn line(app: &SidebarApp, width: usize) -> Option<String> {
        agent_line(app, &agent(), width, false).map(|spans| {
            let text = text(&spans);
            assert_eq!(display_width(&text), width, "{text:?}");
            text.trim_end().to_string()
        })
    }

    fn cells(app: &SidebarApp, over: Option<&str>) -> Vec<(String, Color)> {
        footer_cells(app, over.map(str::to_string))
            .into_iter()
            .map(|cell| (format!("{} {}", cell.label, cell.value), cell.color))
            .collect()
    }

    fn footer(app: &SidebarApp, width: usize, bars: Bars) -> Vec<String> {
        let cells = footer_cells(app, Some("04:31".to_string()));
        footer_grid(&cells, width, bars, &app.palette)
            .iter()
            .map(|line| {
                assert!(line.width() <= width, "{line:?}");
                text(&line.spans).trim_end().to_string()
            })
            .collect()
    }

    fn drawn(app: &SidebarApp, width: u16, height: u16) -> (Rect, Vec<String>) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut list = Rect::ZERO;
        terminal
            .draw(|f| list = render_footer(f, app, f.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows = (0..height)
            .map(|y| {
                let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
                row.trim_end().to_string()
            })
            .collect();
        (list, rows)
    }

    #[test]
    fn numbers_have_a_decimal_only_where_it_matters() {
        assert_eq!(number(gb(6)), "0.6");
        assert_eq!(number(gb(42)), "4.2");
        assert_eq!(number(gb(99)), "9.9");
        assert_eq!(number(gb(100)), "10");
        assert_eq!(number(gb(124)), "12");
        assert_eq!(limit_number(gb(80)), "8");
        assert_eq!(limit_number(gb(25)), "2.5");
        assert_eq!(limit_number(gb(125)), "12.5");
    }

    #[test]
    fn agent_line_fits_wide_and_narrow_tiles() {
        let calm = app_with_window(&InfoItem::ALL, 11, false, &["next:3000"]);
        assert_eq!(line(&calm, 32).unwrap(), "━━━━━━━━ 1.1G   next :3000");
        assert_eq!(line(&calm, 26).unwrap(), "━━━━━━━━ 1.1G   next :3000");
        assert_eq!(line(&calm, 25).unwrap(), "1.1G · next :3000");
        assert_eq!(line(&calm, 19).unwrap(), "1.1G · next :3000");
        assert_eq!(line(&calm, 13).unwrap(), "1.1G · next");
        assert_eq!(line(&calm, 9).unwrap(), "1.1G · n…");
        assert_eq!(line(&calm, 8).unwrap(), "1.1G");
        assert_eq!(line(&calm, 3).unwrap(), "ne…");

        let busy = app_with_window(&InfoItem::ALL, 42, true, &["next:3000", "vite:5173"]);
        assert_eq!(line(&busy, 32).unwrap(), "━━━━━━━━ 4.2G ↑ next :3000 +1");
        assert_eq!(line(&busy, 19).unwrap(), "4.2/8G ↑ · next +1");

        let no_port = app_with_window(&InfoItem::ALL, 120, false, &["next"]);
        assert_eq!(line(&no_port, 32).unwrap(), "━━━━━━━━  12G   next");
        assert_eq!(line(&no_port, 19).unwrap(), "12/8G · next");
    }

    #[test]
    fn agent_line_never_exceeds_its_width() {
        let busy = app_with_window(&InfoItem::ALL, 42, true, &["next:3000", "vite:5173"]);
        assert_eq!(line(&busy, 0), None);
        for width in 0..40 {
            line(&busy, width);
        }
    }

    #[test]
    fn colour_and_limit_appear_at_the_thresholds() {
        let shown = |memory, width, number: usize| {
            let app = app_with_window(&InfoItem::ALL, memory, false, &[]);
            let spans = agent_line(&app, &agent(), width, false).unwrap();
            let number = &spans[number];
            (
                number.content.trim().to_string(),
                number.style.fg.unwrap(),
                spans[0].style.fg.unwrap(),
            )
        };
        let palette = app(&[]).palette;

        // The number follows the two parts of the bar and has its colour.
        let wide = |memory| {
            let (number, color, bar) = shown(memory, 32, 2);
            assert_eq!(color, bar);
            (number, color)
        };
        assert_eq!(wide(39), ("3.9G".to_string(), palette.success));
        assert_eq!(wide(40), ("4.0G".to_string(), palette.warning));
        assert_eq!(wide(63), ("6.3G".to_string(), palette.warning));
        assert_eq!(wide(64), ("6.4G".to_string(), palette.danger));
        assert_eq!(wide(120), ("12G".to_string(), palette.danger));

        let narrow = |memory| {
            let (number, color, _) = shown(memory, 19, 0);
            (number, color)
        };
        assert_eq!(narrow(39), ("3.9G".to_string(), palette.success));
        assert_eq!(narrow(40), ("4.0/8G".to_string(), palette.warning));
        assert_eq!(narrow(63), ("6.3/8G".to_string(), palette.warning));
        assert_eq!(narrow(64), ("6.4/8G".to_string(), palette.danger));
        assert_eq!(narrow(120), ("12/8G".to_string(), palette.danger));
    }

    #[test]
    fn bar_is_empty_and_full_only_at_the_ends() {
        let palette = app(&[]).palette;
        let filled = |share, width| {
            let spans = bar(THIN, share, width, Style::default(), &palette);
            assert_eq!(spans_width(&spans), width);
            spans_width(&spans[..1])
        };
        assert_eq!(filled(0.0, 8), 0);
        assert_eq!(filled(0.001, 8), 1);
        assert_eq!(filled(0.5, 8), 4);
        assert_eq!(filled(0.999, 8), 7);
        assert_eq!(filled(1.0, 8), 8);
        assert_eq!(filled(3.0, 8), 8);
        for width in 0..3 {
            filled(0.5, width);
        }
    }

    #[test]
    fn fractional_and_missing_limits() {
        let mut app = app_with_window(&InfoItem::ALL, 13, false, &[]);
        app.usage.limit.as_mut().unwrap().bytes = gb(25);
        assert_eq!(line(&app, 32).unwrap(), "━━━━━━━━ 1.3G");
        assert_eq!(line(&app, 19).unwrap(), "1.3/2.5G");
        app.usage.limit = None;
        assert_eq!(line(&app, 32).unwrap(), "1.3G");
    }

    #[test]
    fn each_agent_item_can_be_shown_alone() {
        use InfoItem::{DevServer, LimitColors, Memory, Trend};
        let shown =
            |item, memory| line(&app_with_window(&[item], memory, true, &["next:3000"]), 32);
        assert_eq!(shown(Memory, 70).unwrap(), "7.0G");
        assert_eq!(shown(LimitColors, 39), None);
        assert_eq!(shown(LimitColors, 40).unwrap(), "4.0/8G");
        assert_eq!(shown(Trend, 70).unwrap(), "mem ↑");
        assert_eq!(shown(DevServer, 70).unwrap(), "next :3000");
    }

    #[test]
    fn stale_agents_are_dimmed() {
        let app = app_with_window(&InfoItem::ALL, 70, true, &["next:3000"]);
        let spans = agent_line(&app, &agent(), 32, true).unwrap();
        assert_eq!(text(&spans).trim_end(), "━━━━━━━━ 7.0G ↑ next :3000");
        // The second span is the unused part of the bar.
        assert_eq!(spans[1].style.fg, Some(app.palette.border));
        for (idx, span) in spans.iter().enumerate() {
            if idx == 1 || span.content.trim().is_empty() {
                continue;
            }
            assert_eq!(span.style.fg, Some(app.palette.dimmed), "{span:?}");
        }
    }

    #[test]
    fn nothing_to_show_gives_no_line() {
        let app = app_with_window(&InfoItem::ALL, 70, true, &["next:3000"]);
        let mut remote = agent();
        remote.remote = Some(
            serde_json::from_value(serde_json::json!({
                "remote": "node", "ws_id": "w1", "ex_id": "e1", "pane": 0
            }))
            .unwrap(),
        );
        let mut unknown = agent();
        unknown.window_id = "@2".to_string();
        for agent in [remote, unknown] {
            assert!(agent_line(&app, &agent, 32, false).is_none());
            assert!(compact_suffix(&app, &agent, 32, false).is_none());
        }

        assert_eq!(line(&app_with_window(&[], 70, true, &["next"]), 32), None);
        let empty = app_with_window(&InfoItem::ALL, 0, false, &[]);
        assert_eq!(line(&empty, 32), None);
        assert!(compact_suffix(&empty, &agent(), 32, false).is_none());
    }

    #[test]
    fn compact_suffix_needs_a_wide_row() {
        let app = app_with_window(&InfoItem::ALL, 42, true, &["next:3000"]);
        let spans = compact_suffix(&app, &agent(), 30, false).unwrap();
        assert_eq!(text(&spans), " 4.2/8G ↑");
        assert!(compact_suffix(&app, &agent(), 29, false).is_none());
    }

    #[test]
    fn footer_is_a_grid_with_the_bars_at_the_bottom() {
        let app = full_footer_app();
        let bar = "▆".repeat(17);
        assert_eq!(
            footer(&app, 38, Bars::Spaced),
            [
                " LIMIT      8G log  LAST OVER   04:31",
                " CLEAN UP      ⚠ 3",
                "",
                " RAM        10/30G  DEV           1/2",
                &format!(" {bar}  {bar}"),
                "",
            ]
        );
        let bar = format!(" {}", "▆".repeat(23));
        assert_eq!(
            footer(&app, 25, Bars::Spaced),
            [
                " LIMIT            8G log",
                " LAST OVER         04:31",
                " CLEAN UP            ⚠ 3",
                "",
                " RAM              10/30G",
                &bar,
                "",
                " DEV                 1/2",
                &bar,
                "",
            ]
        );
        assert_eq!(
            footer(&app, 8, Bars::Hidden),
            [" 8G log", "  04:31", "    ⚠ 3", " 10/30G", "    1/2"]
        );
        assert!(footer(&app, 2, Bars::Spaced).is_empty());
    }

    #[test]
    fn account_memory_warns_near_the_total() {
        let palette = app(&[]).palette;
        let mut app = app(&[InfoItem::AccountMemory]);
        let mut shown = |used, total| {
            app.usage.account = Some(AccountMemory {
                used_bytes: gb(used),
                total_bytes: total,
            });
            cells(&app, None).remove(0)
        };
        let total = Some(gb(300));
        assert_eq!(
            shown(239, total),
            ("RAM 24/30G".to_string(), palette.success)
        );
        assert_eq!(
            shown(240, total),
            ("RAM 24/30G".to_string(), palette.warning)
        );
        assert_eq!(
            shown(270, total),
            ("RAM 27/30G".to_string(), palette.danger)
        );
        assert_eq!(
            shown(31, Some(gb(80))),
            ("RAM 3.1/8G".to_string(), palette.success)
        );
        assert_eq!(shown(100, None), ("RAM 10G".to_string(), palette.text));
    }

    #[test]
    fn dev_servers_warn_from_the_maximum_on() {
        let palette = app(&[]).palette;
        let mut app = app(&[InfoItem::DevServers]);
        let mut shown = |count, max| {
            app.usage.dev_servers = Some(count);
            app.usage.max_dev_servers = max;
            cells(&app, None).pop()
        };
        assert_eq!(
            shown(0, Some(2)),
            Some(("DEV 0/2".to_string(), palette.success))
        );
        assert_eq!(
            shown(1, Some(2)),
            Some(("DEV 1/2".to_string(), palette.success))
        );
        assert_eq!(
            shown(2, Some(2)),
            Some(("DEV 2/2".to_string(), palette.warning))
        );
        assert_eq!(
            shown(3, Some(2)),
            Some(("DEV 3/2".to_string(), palette.danger))
        );
        assert_eq!(
            shown(0, Some(0)),
            Some(("DEV 0/0".to_string(), palette.success))
        );
        assert_eq!(
            shown(1, Some(0)),
            Some(("DEV 1/0".to_string(), palette.danger))
        );
        assert_eq!(shown(1, None), Some(("DEV 1".to_string(), palette.text)));
        assert_eq!(shown(0, None), None);
    }

    #[test]
    fn limit_and_leftovers() {
        let texts = |app: &SidebarApp, over| -> Vec<String> {
            cells(app, over).into_iter().map(|(text, _)| text).collect()
        };
        let mut app = app(&[InfoItem::Limit, InfoItem::LastOver, InfoItem::Leftovers]);
        app.usage.leftovers = Some(0);
        app.usage.limit = Some(WindowLimit {
            bytes: gb(25),
            closes: true,
        });
        assert_eq!(
            texts(&app, Some("04:31")),
            ["LIMIT 2.5G close", "LAST OVER 04:31"]
        );
        app.usage.limit = None;
        app.usage.leftovers = Some(3);
        assert_eq!(
            texts(&app, Some("12-24")),
            ["LAST OVER 12-24", "CLEAN UP ⚠ 3"]
        );
        // Sent for the colours, but the footer item is off.
        app.usage.items = vec![InfoItem::LimitColors];
        app.usage.limit = Some(WindowLimit {
            bytes: gb(80),
            closes: false,
        });
        assert!(texts(&app, None).is_empty());
    }

    #[test]
    fn over_time_shows_the_date_only_for_other_days() {
        let now = "2030-01-02 12:00";
        assert_eq!(over_time("2030-01-02 04:31", now), "04:31");
        assert_eq!(over_time("2029-12-24 04:31", now), "12-24");
        assert_eq!(over_time("99", now), "99");
    }

    #[test]
    fn footer_gives_way_to_the_list() {
        let app = full_footer_app();
        let divider = "─".repeat(38);
        let divider = divider.as_str();
        let other = " LIMIT      8G log  CLEAN UP      ⚠ 3";
        let numbers = " RAM        10/30G  DEV           1/2";
        let bars = format!(" {0}  {0}", "▆".repeat(17));
        let bars = bars.as_str();

        let (list, rows) = drawn(&app, 38, 20);
        assert_eq!(list, Rect::new(0, 0, 38, 14));
        assert_eq!(rows[13], "");
        assert_eq!(rows[14..], [divider, other, "", numbers, bars, ""]);

        let shown = |height| {
            let (list, rows) = drawn(&app, 38, height);
            assert_eq!(list.height, 8);
            rows[8..].to_vec()
        };
        assert_eq!(shown(13), [other, "", numbers, bars, ""]);
        assert_eq!(shown(12), [divider, other, numbers, bars]);
        assert_eq!(shown(11), [other, numbers, bars]);
        assert_eq!(shown(10), [other, numbers]);
        assert_eq!(shown(9), [numbers]);
        assert!(shown(8).is_empty());
    }

    #[test]
    fn footer_without_items_takes_no_space() {
        let mut app = full_footer_app();
        app.usage.items = Vec::new();
        app.usage.last_over = Some(0);
        let (list, rows) = drawn(&app, 38, 20);
        assert_eq!(list, Rect::new(0, 0, 38, 20));
        assert!(rows.iter().all(String::is_empty));
    }

    #[test]
    fn footer_survives_every_size() {
        let mut app = full_footer_app();
        app.usage.last_over = Some(0);
        let mut terminal = Terminal::new(TestBackend::new(45, 16)).unwrap();
        for width in 0..=45 {
            for height in 0..=16 {
                let area = Rect::new(0, 0, width, height);
                terminal
                    .draw(|f| {
                        let list = render_footer(f, &app, area);
                        assert_eq!(list.width, width);
                        assert!(list.height >= height.min(MIN_LIST_ROWS));
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn claude_limits_show_use_passed_time_and_time_left() {
        let palette = app(&[]).palette;
        let windows = [ScopedWindow {
            label: "5h".to_string(),
            window: crate::usage::Window {
                used_percent: Some(50),
                window_minutes: Some(300),
                resets_at_unix: Some(1000 + 75 * 60),
            },
        }];
        let rows = |width, bars| {
            claude_lines(&windows, 1000, width, bars, &palette)
                .iter()
                .map(|line| {
                    assert!(line.width() <= width, "{line:?}");
                    text(&line.spans)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(22, Bars::Tight),
            [" 5h       50% · 1h15m", " ▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆┃▆▆▆▆"]
        );
        assert_eq!(rows(22, Bars::Hidden).len(), 1);
        for width in 0..30 {
            rows(width, Bars::Spaced);
        }
    }
}
