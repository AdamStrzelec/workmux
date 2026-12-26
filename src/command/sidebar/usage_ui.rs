//! Draws memory and dev servers: a line below each agent and a footer for the
//! whole account.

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
use crate::util::{display_width, truncate_with_ellipsis};

const GB: u64 = 1024 * 1024 * 1024;

const SEPARATOR: &str = " · ";

/// Narrower compact rows need every column for the name.
const COMPACT_MIN_WIDTH: usize = 30;

/// Rows the footer leaves to the list.
const MIN_LIST_ROWS: u16 = 8;

const MAX_FOOTER_LINES: usize = 4;

/// Body of the extra line of an agent's tile, exactly `width` columns wide.
/// `None` when there is nothing to show.
pub(super) fn agent_line(
    app: &SidebarApp,
    agent: &AgentPane,
    width: usize,
    is_stale: bool,
) -> Option<Vec<Span<'static>>> {
    let window = window_usage(app, agent)?;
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
    let mut lines = footer_lines(footer_segments(app, over), width, app.palette.dimmed);

    let room = area.height.saturating_sub(MIN_LIST_ROWS) as usize;
    lines.truncate(room);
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
        spans.push(styled(format!("{}G", number(used)), palette.dimmed));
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

/// Parts of the footer with their colours. `over` is the time a window was last
/// over the limit.
fn footer_segments(app: &SidebarApp, over: Option<String>) -> Vec<(String, Color)> {
    let usage = &app.usage;
    let palette = &app.palette;
    // The exclamation mark says the same as the colour.
    let segment = |text: String, alert: Option<Color>| match alert {
        Some(color) => (format!("{text}!"), color),
        None => (text, palette.dimmed),
    };

    let mut segments = Vec::new();
    if usage.shows(InfoItem::AccountMemory)
        && let Some(account) = usage.account
    {
        let used = number(account.used_bytes);
        segments.push(match account.total_bytes.filter(|total| *total > 0) {
            Some(total) => segment(
                format!("RAM {used}/{}G", number(total).trim_end_matches(".0")),
                alert_color(palette, account.used_bytes, total, 80, 90),
            ),
            None => segment(format!("RAM {used}G"), None),
        });
    }
    if usage.shows(InfoItem::DevServers)
        && let Some(count) = usage.dev_servers
    {
        match usage.max_dev_servers {
            Some(max) => segments.push(segment(
                format!("dev {count}/{max}"),
                (count > max as usize).then_some(palette.warning),
            )),
            None if count > 0 => segments.push(segment(format!("dev {count}"), None)),
            None => {}
        }
    }
    let limit = usage.limit.filter(|_| usage.shows(InfoItem::Limit));
    if let Some(limit) = limit {
        let action = if limit.closes { "close" } else { "log" };
        let text = format!("limit {}G ({action})", limit_number(limit.bytes));
        segments.push(segment(text, None));
    }
    if let Some(over) = over {
        let text = if limit.is_some() {
            format!("over {over}")
        } else {
            format!("limit over {over}")
        };
        segments.push(segment(text, None));
    }
    if usage.shows(InfoItem::Leftovers)
        && let Some(count) = usage.leftovers.filter(|count| *count > 0)
    {
        segments.push((format!("⚠ {count} to clean up"), palette.warning));
    }
    segments
}

/// Fill lines of `width` columns with whole segments.
fn footer_lines(segments: Vec<(String, Color)>, width: usize, dimmed: Color) -> Vec<Line<'static>> {
    let room = width.saturating_sub(1);
    if room == 0 {
        return Vec::new();
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (text, color) in segments {
        let text = truncate_with_ellipsis(&text, room);
        let needed = display_width(SEPARATOR) + display_width(&text);
        let span = Span::styled(text, Style::default().fg(color));
        match lines.last_mut() {
            Some(line) if spans_width(&line.spans) + needed <= width => {
                line.spans
                    .push(Span::styled(SEPARATOR, Style::default().fg(dimmed)));
                line.spans.push(span);
            }
            _ => lines.push(Line::from(vec![Span::raw(" "), span])),
        }
    }
    lines.truncate(MAX_FOOTER_LINES);
    lines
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

    fn segments(app: &SidebarApp, over: Option<&str>) -> Vec<(String, Color)> {
        footer_segments(app, over.map(str::to_string))
    }

    fn footer(app: &SidebarApp, width: usize) -> Vec<String> {
        footer_lines(segments(app, Some("04:31")), width, Color::Reset)
            .iter()
            .map(|line| text(&line.spans))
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
        assert_eq!(line(&calm, 32).unwrap(), "1.1G · next :3000");
        assert_eq!(line(&calm, 19).unwrap(), "1.1G · next :3000");
        assert_eq!(line(&calm, 13).unwrap(), "1.1G · next");
        assert_eq!(line(&calm, 9).unwrap(), "1.1G · n…");
        assert_eq!(line(&calm, 8).unwrap(), "1.1G");
        assert_eq!(line(&calm, 3).unwrap(), "ne…");

        let busy = app_with_window(&InfoItem::ALL, 42, true, &["next:3000", "vite:5173"]);
        assert_eq!(line(&busy, 32).unwrap(), "4.2/8G ↑ · next :3000 +1");
        assert_eq!(line(&busy, 19).unwrap(), "4.2/8G ↑ · next +1");

        let no_port = app_with_window(&InfoItem::ALL, 120, false, &["next"]);
        assert_eq!(line(&no_port, 32).unwrap(), "12/8G · next");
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
        let shown = |memory| {
            let app = app_with_window(&InfoItem::ALL, memory, false, &[]);
            let spans = agent_line(&app, &agent(), 32, false).unwrap();
            (spans[0].content.to_string(), spans[0].style.fg.unwrap())
        };
        let palette = app(&[]).palette;
        assert_eq!(shown(39), ("3.9G".to_string(), palette.dimmed));
        assert_eq!(shown(40), ("4.0/8G".to_string(), palette.warning));
        assert_eq!(shown(63), ("6.3/8G".to_string(), palette.warning));
        assert_eq!(shown(64), ("6.4/8G".to_string(), palette.danger));
        assert_eq!(shown(120), ("12/8G".to_string(), palette.danger));
    }

    #[test]
    fn fractional_and_missing_limits() {
        let mut app = app_with_window(&InfoItem::ALL, 13, false, &[]);
        app.usage.limit.as_mut().unwrap().bytes = gb(25);
        assert_eq!(line(&app, 32).unwrap(), "1.3/2.5G");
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
        assert_eq!(text(&spans).trim_end(), "7.0/8G ↑ · next :3000");
        for span in spans.iter().filter(|span| !span.content.trim().is_empty()) {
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
    fn footer_wraps_whole_segments() {
        let app = full_footer_app();
        assert_eq!(
            footer(&app, 38),
            [
                " RAM 10/30G · dev 1/2 · limit 8G (log)",
                " over 04:31 · ⚠ 3 to clean up",
            ]
        );
        assert_eq!(
            footer(&app, 25),
            [
                " RAM 10/30G · dev 1/2",
                " limit 8G (log)",
                " over 04:31",
                " ⚠ 3 to clean up",
            ]
        );
        // The fifth line does not fit.
        assert_eq!(
            footer(&app, 8),
            [" RAM 10…", " dev 1/2", " limit…", " over 0…"]
        );
        assert!(footer(&app, 1).is_empty());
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
            segments(&app, None).remove(0)
        };
        let total = Some(gb(300));
        assert_eq!(
            shown(239, total),
            ("RAM 24/30G".to_string(), palette.dimmed)
        );
        assert_eq!(
            shown(240, total),
            ("RAM 24/30G!".to_string(), palette.warning)
        );
        assert_eq!(
            shown(270, total),
            ("RAM 27/30G!".to_string(), palette.danger)
        );
        assert_eq!(
            shown(31, Some(gb(80))),
            ("RAM 3.1/8G".to_string(), palette.dimmed)
        );
        assert_eq!(shown(100, None), ("RAM 10G".to_string(), palette.dimmed));
    }

    #[test]
    fn dev_servers_warn_above_the_maximum() {
        let palette = app(&[]).palette;
        let mut app = app(&[InfoItem::DevServers]);
        let mut shown = |count, max| {
            app.usage.dev_servers = Some(count);
            app.usage.max_dev_servers = max;
            segments(&app, None).pop()
        };
        assert_eq!(
            shown(2, Some(2)),
            Some(("dev 2/2".to_string(), palette.dimmed))
        );
        assert_eq!(
            shown(3, Some(2)),
            Some(("dev 3/2!".to_string(), palette.warning))
        );
        assert_eq!(
            shown(0, Some(2)),
            Some(("dev 0/2".to_string(), palette.dimmed))
        );
        assert_eq!(shown(1, None), Some(("dev 1".to_string(), palette.dimmed)));
        assert_eq!(shown(0, None), None);
    }

    #[test]
    fn limit_and_leftovers() {
        let texts = |app: &SidebarApp, over| -> Vec<String> {
            segments(app, over)
                .into_iter()
                .map(|(text, _)| text)
                .collect()
        };
        let mut app = app(&[InfoItem::Limit, InfoItem::LastOver, InfoItem::Leftovers]);
        app.usage.leftovers = Some(0);
        app.usage.limit = Some(WindowLimit {
            bytes: gb(25),
            closes: true,
        });
        assert_eq!(
            texts(&app, Some("04:31")),
            ["limit 2.5G (close)", "over 04:31"]
        );
        app.usage.limit = None;
        app.usage.leftovers = Some(3);
        assert_eq!(
            texts(&app, Some("12-24")),
            ["limit over 12-24", "⚠ 3 to clean up"]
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
        let first = " RAM 10/30G · dev 1/2 · limit 8G (log)";
        let second = " ⚠ 3 to clean up";

        let (list, rows) = drawn(&app, 38, 20);
        assert_eq!(list, Rect::new(0, 0, 38, 17));
        assert_eq!(rows[16], "");
        assert_eq!(rows[17], "─".repeat(38));
        assert_eq!(rows[18..], [first, second]);

        let (list, rows) = drawn(&app, 38, 10);
        assert_eq!(list.height, 8);
        assert_eq!(rows[8..], [first, second]);

        let (list, rows) = drawn(&app, 38, 9);
        assert_eq!(list.height, 8);
        assert_eq!(rows[8], first);

        assert_eq!(drawn(&app, 38, 8).0.height, 8);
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
}
