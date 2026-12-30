//! The menu with checkboxes for what `usage_ui` shows.

use std::cell::Cell;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Clear};
use tracing::warn;

use super::app::SidebarApp;
use super::usage::InfoItem;
use crate::state::StateStore;
use crate::util::display_width;

/// Fits the longest hint. The labels alone need 25 columns.
const MENU_WIDTH: u16 = 28;

const LAST: usize = InfoItem::ALL.len() - 1;

/// Wordings of the hint from longest to shortest.
const HINTS: [&str; 3] = [
    " space toggle · esc close",
    " space toggle · esc",
    " space · esc",
];

/// Longer than the daemon needs to publish a new choice.
const CHOICE_WINS: Duration = Duration::from_secs(2);

const SAVE_FAILED_NOTICE: &[&str] = &["Could not save the choice", "Not saved"];

/// The open menu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InfoMenu {
    /// Index into `InfoItem::ALL`.
    pub cursor: usize,
    /// The last choice and when it was made. For a moment it wins over the
    /// snapshot, which may still carry the choice before it.
    chosen: Option<(Vec<InfoItem>, Instant)>,
    /// The frame the menu was last drawn in, for mouse hit testing.
    drawn_in: Cell<Rect>,
}

/// Handle a key while the menu is open. It gets every key.
pub(super) fn handle_key(app: &mut SidebarApp, code: KeyCode, modifiers: KeyModifiers) {
    if let Some(items) = key_choice(app, code, modifiers) {
        choose(app, items);
    }
}

/// Handle a mouse event while the menu is open.
pub(super) fn handle_mouse(app: &mut SidebarApp, mouse: MouseEvent) {
    if let Some(items) = mouse_choice(app, mouse) {
        choose(app, items);
    }
}

/// Act on a key. Returns the new choice when the key changes it.
fn key_choice(
    app: &mut SidebarApp,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> Option<Vec<InfoItem>> {
    let menu = app.info_menu.as_mut()?;
    match (code, modifiers) {
        (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
            app.info_menu = None;
            app.pending_exit = true;
        }
        (KeyCode::Esc | KeyCode::Char('q' | 'm'), _) => app.info_menu = None,
        // The keys wrap around and the wheel does not, like in the agent list.
        (KeyCode::Char('j') | KeyCode::Down, _) => {
            menu.cursor = if menu.cursor >= LAST {
                0
            } else {
                menu.cursor + 1
            };
        }
        (KeyCode::Char('k') | KeyCode::Up, _) => {
            menu.cursor = menu.cursor.checked_sub(1).unwrap_or(LAST);
        }
        (KeyCode::Char('g') | KeyCode::Home, _) => menu.cursor = 0,
        (KeyCode::Char('G') | KeyCode::End, _) => menu.cursor = LAST,
        (KeyCode::Char(' ' | 'x') | KeyCode::Enter, _) => {
            let item = InfoItem::ALL[menu.cursor];
            return changed(app, |items| toggled(items, item));
        }
        (KeyCode::Char('a'), _) => return changed(app, all_toggled),
        _ => {}
    }
    None
}

/// Act on a mouse event. Returns the new choice when the event changes it.
fn mouse_choice(app: &mut SidebarApp, mouse: MouseEvent) -> Option<Vec<InfoItem>> {
    let menu = app.info_menu.as_mut()?;
    match mouse.kind {
        MouseEventKind::ScrollUp => menu.cursor = menu.cursor.saturating_sub(1),
        MouseEventKind::ScrollDown => menu.cursor = (menu.cursor + 1).min(LAST),
        MouseEventKind::Down(MouseButton::Left) => {
            let drawn = layout(menu.drawn_in.get(), menu.cursor);
            let position = Position::new(mouse.column, mouse.row);
            if !drawn.outer.contains(position) {
                app.info_menu = None;
            } else if let Some(index) = drawn.item_at(position) {
                // The cursor stays, so that a scrolled menu does not move
                // under the mouse.
                return changed(app, |items| toggled(items, InfoItem::ALL[index]));
            }
        }
        _ => {}
    }
    None
}

/// The choice after `change`. Before the first snapshot it is not known what
/// is switched on, so there is nothing to change.
fn changed(
    app: &SidebarApp,
    change: impl FnOnce(&[InfoItem]) -> Vec<InfoItem>,
) -> Option<Vec<InfoItem>> {
    app.has_loaded_snapshot.then(|| change(current_items(app)))
}

fn current_items(app: &SidebarApp) -> &[InfoItem] {
    app.info_menu
        .as_ref()
        .and_then(|menu| menu.chosen.as_ref())
        .filter(|(_, at)| at.elapsed() < CHOICE_WINS)
        .map_or(&app.usage.items, |(items, _)| items)
}

fn toggled(items: &[InfoItem], item: InfoItem) -> Vec<InfoItem> {
    InfoItem::ALL
        .into_iter()
        .filter(|other| items.contains(other) != (*other == item))
        .collect()
}

/// Everything on, or everything off when it already is on.
fn all_toggled(items: &[InfoItem]) -> Vec<InfoItem> {
    if InfoItem::ALL.iter().all(|item| items.contains(item)) {
        Vec::new()
    } else {
        InfoItem::ALL.to_vec()
    }
}

fn choose(app: &mut SidebarApp, items: Vec<InfoItem>) {
    if apply_choice(app, items, save) {
        super::daemon_ctrl::signal_daemon(app.host());
    }
}

/// Save the choice and show it at once. A choice that could not be saved is
/// dropped, since the daemon would not learn about it.
fn apply_choice(
    app: &mut SidebarApp,
    items: Vec<InfoItem>,
    save: impl FnOnce(&[InfoItem]) -> Result<()>,
) -> bool {
    if let Err(error) = save(&items) {
        warn!(%error, "failed to save what the sidebar shows");
        app.show_notice(SAVE_FAILED_NOTICE);
        return false;
    }
    if let Some(menu) = app.info_menu.as_mut() {
        menu.chosen = Some((items.clone(), Instant::now()));
    }
    app.usage.items = items;
    true
}

fn save(items: &[InfoItem]) -> Result<()> {
    let store = StateStore::new()?;
    let mut settings = store.load_settings()?;
    settings.sidebar_info = Some(items.iter().map(|item| item.key().to_string()).collect());
    store.save_settings(&settings)
}

/// At most 16 columns, so that the menu fits a sidebar of 25.
fn label(item: InfoItem) -> &'static str {
    match item {
        InfoItem::Memory => "window memory",
        InfoItem::LimitColors => "color near limit",
        InfoItem::Trend => "growth arrow",
        InfoItem::DevServer => "dev server, port",
        InfoItem::AccountMemory => "account memory",
        InfoItem::DevServers => "dev server count",
        InfoItem::Limit => "memory limit",
        InfoItem::LastOver => "last over limit",
        InfoItem::Leftovers => "to clean up",
        InfoItem::ClaudeUsage => "Claude usage",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuLine {
    Heading(&'static str),
    /// Index into `InfoItem::ALL`.
    Item(usize),
    Blank,
    Hint,
}

/// Where the menu goes. Drawing and mouse hit testing share it.
struct MenuLayout {
    outer: Rect,
    /// `outer` without the border, one row per line.
    inner: Rect,
    lines: Vec<MenuLine>,
}

impl MenuLayout {
    fn item_at(&self, position: Position) -> Option<usize> {
        if !self.inner.contains(position) {
            return None;
        }
        match self.lines.get(usize::from(position.y - self.inner.y)) {
            Some(MenuLine::Item(index)) => Some(*index),
            _ => None,
        }
    }
}

fn layout(area: Rect, cursor: usize) -> MenuLayout {
    // The horizontal bar can be too low for a border.
    let border = u16::from(area.width >= 3 && area.height >= 3);
    let lines = menu_lines(usize::from(area.height - 2 * border), cursor);
    let width = MENU_WIDTH.min(area.width);
    let height = lines.len() as u16 + 2 * border;
    let outer = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let inner = Rect::new(
        outer.x + border,
        outer.y + border,
        width - 2 * border,
        height - 2 * border,
    );
    MenuLayout {
        outer,
        inner,
        lines,
    }
}

/// The lines that fit into `room` rows. Blank lines go first, then the
/// headings, then the hint. After that the items scroll with the cursor.
fn menu_lines(room: usize, cursor: usize) -> Vec<MenuLine> {
    let total = InfoItem::ALL.len();
    let section = |title: &'static str, per_agent: bool| {
        std::iter::once(MenuLine::Heading(title)).chain(
            (0..total)
                .filter(move |index| InfoItem::ALL[*index].per_agent() == per_agent)
                .map(MenuLine::Item),
        )
    };

    let mut spaced: Vec<MenuLine> = section("Each agent", true).collect();
    spaced.push(MenuLine::Blank);
    spaced.extend(section("Footer", false));
    spaced.extend([MenuLine::Blank, MenuLine::Hint]);

    let mut dense = spaced.clone();
    dense.retain(|line| *line != MenuLine::Blank);
    let mut bare = dense.clone();
    bare.retain(|line| !matches!(line, MenuLine::Heading(_)));

    for lines in [spaced, dense, bare] {
        if lines.len() <= room {
            return lines;
        }
    }

    let count = room.min(total);
    let start = cursor.saturating_sub(count / 2).min(total - count);
    (start..start + count).map(MenuLine::Item).collect()
}

/// Draw the menu over the list when it is open.
pub(super) fn render(f: &mut Frame, app: &SidebarApp) {
    let Some(menu) = &app.info_menu else {
        return;
    };
    menu.drawn_in.set(f.area());
    let layout = layout(f.area(), menu.cursor);

    f.render_widget(Clear, layout.outer);
    if layout.inner != layout.outer {
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(app.palette.help_border));
        if layout.lines.len() < InfoItem::ALL.len() {
            let place = format!(" {}/{} ", menu.cursor + 1, InfoItem::ALL.len());
            block = block.title_bottom(Line::from(place).right_aligned());
        }
        f.render_widget(block, layout.outer);
    }

    let items = current_items(app);
    for (y, line) in (layout.inner.y..).zip(&layout.lines) {
        let row = Rect::new(layout.inner.x, y, layout.inner.width, 1);
        let line = match *line {
            MenuLine::Heading(title) => Line::styled(
                format!(" {title}"),
                Style::default()
                    .fg(app.palette.header)
                    .add_modifier(Modifier::BOLD),
            ),
            MenuLine::Item(index) => item_line(app, items, index, index == menu.cursor),
            MenuLine::Blank => Line::default(),
            MenuLine::Hint => Line::styled(
                hint(usize::from(row.width)),
                Style::default().fg(app.palette.help_muted),
            ),
        };
        f.render_widget(line, row);
    }
}

fn item_line(app: &SidebarApp, items: &[InfoItem], index: usize, selected: bool) -> Line<'static> {
    let item = InfoItem::ALL[index];
    let marker = if selected { '>' } else { ' ' };
    let check = if items.contains(&item) { 'x' } else { ' ' };
    let mut style = Style::default().fg(app.palette.text);
    if selected {
        style = style
            .bg(app.palette.highlight_row_bg)
            .add_modifier(Modifier::BOLD);
    }
    Line::styled(format!("{marker} [{check}] {}", label(item)), style)
}

fn hint(width: usize) -> &'static str {
    HINTS
        .into_iter()
        .find(|hint| display_width(hint) <= width)
        .unwrap_or(HINTS[HINTS.len() - 1])
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    use super::*;
    use crate::command::sidebar::app::TemplateError;

    // These tests stay away from `handle_key` and `handle_mouse`, which write
    // the user's settings and signal the daemon.

    /// The menu with everything on except `Trend` and `DevServers`.
    fn app_with_menu(cursor: usize) -> SidebarApp {
        let mut app = SidebarApp::test_with_template_error(TemplateError {
            location: String::new(),
            message: String::new(),
        });
        app.usage.items = InfoItem::ALL
            .into_iter()
            .filter(|item| !matches!(item, InfoItem::Trend | InfoItem::DevServers))
            .collect();
        app.info_menu = Some(InfoMenu {
            cursor,
            ..Default::default()
        });
        app
    }

    fn draw(app: &SidebarApp, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn screen(app: &SidebarApp, width: u16, height: u16) -> Vec<String> {
        let buffer = draw(app, width, height);
        (0..height)
            .map(|y| {
                let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
                row.trim_end().to_string()
            })
            .collect()
    }

    fn press(app: &mut SidebarApp, code: KeyCode) -> Option<Vec<InfoItem>> {
        key_choice(app, code, KeyModifiers::NONE)
    }

    fn mouse(
        app: &mut SidebarApp,
        kind: MouseEventKind,
        column: u16,
        row: u16,
    ) -> Option<Vec<InfoItem>> {
        mouse_choice(
            app,
            MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
        )
    }

    fn click(app: &mut SidebarApp, column: u16, row: u16) -> Option<Vec<InfoItem>> {
        mouse(app, MouseEventKind::Down(MouseButton::Left), column, row)
    }

    fn cursor(app: &SidebarApp) -> usize {
        app.info_menu.as_ref().unwrap().cursor
    }

    #[test]
    fn a_tall_sidebar_shows_the_whole_menu() {
        assert_eq!(
            screen(&app_with_menu(1), 38, 22),
            [
                "",
                "",
                "     ╭──────────────────────────╮",
                "     │ Each agent               │",
                "     │  [x] window memory       │",
                "     │> [x] color near limit    │",
                "     │  [ ] growth arrow        │",
                "     │  [x] dev server, port    │",
                "     │                          │",
                "     │ Footer                   │",
                "     │  [x] account memory      │",
                "     │  [ ] dev server count    │",
                "     │  [x] memory limit        │",
                "     │  [x] last over limit     │",
                "     │  [x] to clean up         │",
                "     │  [x] Claude usage        │",
                "     │                          │",
                "     │ space toggle · esc close │",
                "     ╰──────────────────────────╯",
                "",
                "",
                "",
            ]
        );
    }

    #[test]
    fn a_narrow_sidebar_shortens_the_hint_and_keeps_the_labels() {
        assert_eq!(
            screen(&app_with_menu(1), 25, 15),
            [
                "╭───────────────────────╮",
                "│ Each agent            │",
                "│  [x] window memory    │",
                "│> [x] color near limit │",
                "│  [ ] growth arrow     │",
                "│  [x] dev server, port │",
                "│ Footer                │",
                "│  [x] account memory   │",
                "│  [ ] dev server count │",
                "│  [x] memory limit     │",
                "│  [x] last over limit  │",
                "│  [x] to clean up      │",
                "│  [x] Claude usage     │",
                "│ space toggle · esc    │",
                "╰───────────────────────╯",
            ]
        );
    }

    #[test]
    fn a_low_sidebar_scrolls_around_the_cursor() {
        assert_eq!(
            screen(&app_with_menu(4), 38, 6),
            [
                "     ╭──────────────────────────╮",
                "     │  [ ] growth arrow        │",
                "     │  [x] dev server, port    │",
                "     │> [x] account memory      │",
                "     │  [ ] dev server count    │",
                "     ╰──────────────────── 5/10 ╯",
            ]
        );
        assert_eq!(
            screen(&app_with_menu(4), 38, 1),
            ["     > [x] account memory"]
        );
    }

    #[test]
    fn headings_go_before_the_hint() {
        assert_eq!(menu_lines(15, 0).len(), 15);
        assert_eq!(menu_lines(14, 0).len(), 13);
        let bare = menu_lines(12, 0);
        assert_eq!(bare.len(), 11);
        assert_eq!(bare[0], MenuLine::Item(0));
        assert_eq!(bare[10], MenuLine::Hint);
        assert_eq!(menu_lines(10, 0).last(), Some(&MenuLine::Item(9)));
    }

    #[test]
    fn the_cursor_is_visible_whenever_there_is_a_row() {
        for room in 1..20 {
            for cursor in 0..=LAST {
                assert!(
                    menu_lines(room, cursor).contains(&MenuLine::Item(cursor)),
                    "room {room}, cursor {cursor}"
                );
            }
        }
    }

    #[test]
    fn the_cursor_row_has_a_background_across_its_width() {
        let app = app_with_menu(1);
        let buffer = draw(&app, 25, 15);
        for x in 1..24 {
            assert_eq!(buffer[(x, 3)].bg, app.palette.highlight_row_bg);
            assert_ne!(buffer[(x, 4)].bg, app.palette.highlight_row_bg);
        }
    }

    #[test]
    fn no_size_panics() {
        for width in 0..32 {
            for height in 0..20 {
                for cursor in [0, 4, LAST] {
                    let mut app = app_with_menu(cursor);
                    draw(&app, width, height);
                    click(&mut app, width / 2, height / 2);
                }
            }
        }
    }

    #[test]
    fn a_closed_menu_draws_nothing() {
        let mut app = app_with_menu(0);
        app.info_menu = None;
        assert!(screen(&app, 38, 20).iter().all(String::is_empty));
    }

    #[test]
    fn keys_move_the_cursor() {
        let mut app = app_with_menu(0);
        for (code, expected) in [
            (KeyCode::Char('j'), 1),
            (KeyCode::Down, 2),
            (KeyCode::Char('k'), 1),
            (KeyCode::Up, 0),
            (KeyCode::Up, LAST),
            (KeyCode::Down, 0),
            (KeyCode::Char('G'), LAST),
            (KeyCode::Char('g'), 0),
            (KeyCode::End, LAST),
            (KeyCode::Home, 0),
        ] {
            assert_eq!(press(&mut app, code), None);
            assert_eq!(cursor(&app), expected, "{code:?}");
        }
    }

    #[test]
    fn keys_toggle_the_item_under_the_cursor() {
        for code in [KeyCode::Char(' '), KeyCode::Enter, KeyCode::Char('x')] {
            let mut on = app_with_menu(0);
            on.usage.items = vec![InfoItem::Memory, InfoItem::Limit];
            assert_eq!(press(&mut on, code), Some(vec![InfoItem::Limit]));

            // A new item takes its place in the order of the menu.
            let mut off = app_with_menu(2);
            off.usage.items = vec![InfoItem::Memory, InfoItem::Limit];
            assert_eq!(
                press(&mut off, code),
                Some(vec![InfoItem::Memory, InfoItem::Trend, InfoItem::Limit])
            );
        }
    }

    #[test]
    fn a_switches_everything_on_and_then_off() {
        let mut app = app_with_menu(0);
        let all = press(&mut app, KeyCode::Char('a')).unwrap();
        assert_eq!(all, InfoItem::ALL);
        app.usage.items = all;
        assert_eq!(press(&mut app, KeyCode::Char('a')), Some(Vec::new()));
    }

    #[test]
    fn keys_close_the_menu() {
        for code in [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Char('m')] {
            let mut app = app_with_menu(0);
            assert_eq!(press(&mut app, code), None);
            assert_eq!(app.info_menu, None);
            assert!(!app.pending_exit);
        }

        let mut app = app_with_menu(0);
        key_choice(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.info_menu, None);
        assert!(app.pending_exit);
    }

    #[test]
    fn nothing_toggles_before_the_first_snapshot() {
        let mut app = app_with_menu(0);
        app.has_loaded_snapshot = false;
        draw(&app, 38, 20);
        assert_eq!(press(&mut app, KeyCode::Char(' ')), None);
        assert_eq!(press(&mut app, KeyCode::Char('a')), None);
        assert_eq!(click(&mut app, 10, 4), None);
        assert!(app.info_menu.is_some());
    }

    #[test]
    fn clicks_toggle_items_and_close_outside() {
        let mut app = app_with_menu(1);
        draw(&app, 38, 22);
        let current = app.usage.items.clone();

        assert_eq!(
            click(&mut app, 6, 4),
            Some(toggled(&current, InfoItem::Memory))
        );
        assert_eq!(
            click(&mut app, 31, 14),
            Some(toggled(&current, InfoItem::Leftovers))
        );
        assert_eq!(cursor(&app), 1);

        // Border, heading, blank line and hint.
        for (column, row) in [(5, 4), (32, 4), (10, 2), (10, 3), (10, 8), (10, 16)] {
            assert_eq!(click(&mut app, column, row), None);
            assert!(app.info_menu.is_some(), "{column},{row}");
        }

        assert_eq!(click(&mut app, 4, 4), None);
        assert_eq!(app.info_menu, None);
    }

    #[test]
    fn clicks_follow_a_scrolled_menu() {
        let mut app = app_with_menu(4);
        draw(&app, 38, 6);
        let current = app.usage.items.clone();
        assert_eq!(
            click(&mut app, 10, 1),
            Some(toggled(&current, InfoItem::Trend))
        );
    }

    #[test]
    fn the_wheel_moves_the_cursor_and_stops_at_the_ends() {
        let mut app = app_with_menu(1);
        for expected in [0, 0] {
            mouse(&mut app, MouseEventKind::ScrollUp, 0, 0);
            assert_eq!(cursor(&app), expected);
        }
        app.info_menu.as_mut().unwrap().cursor = LAST - 1;
        for expected in [LAST, LAST] {
            mouse(&mut app, MouseEventKind::ScrollDown, 0, 0);
            assert_eq!(cursor(&app), expected);
        }
    }

    #[test]
    fn a_late_snapshot_does_not_undo_a_choice() {
        let mut app = app_with_menu(0);
        let before = app.usage.items.clone();
        let choice = press(&mut app, KeyCode::Char(' ')).unwrap();
        assert!(apply_choice(&mut app, choice.clone(), |_| Ok(())));
        assert_eq!(app.usage.items, choice);

        app.usage.items = before;
        assert_eq!(current_items(&app), choice);
        press(&mut app, KeyCode::Down);
        assert_eq!(
            press(&mut app, KeyCode::Char(' ')),
            Some(toggled(&choice, InfoItem::LimitColors))
        );

        // Later the snapshot carries what was chosen last in any sidebar.
        let chosen = &mut app.info_menu.as_mut().unwrap().chosen;
        chosen.as_mut().unwrap().1 -= CHOICE_WINS;
        assert_eq!(current_items(&app), app.usage.items);
    }

    #[test]
    fn a_failed_save_keeps_the_old_choice() {
        let mut app = app_with_menu(0);
        let before = app.usage.items.clone();
        assert!(!apply_choice(&mut app, Vec::new(), |_| {
            Err(anyhow::anyhow!("disk full"))
        }));
        assert_eq!(app.usage.items, before);
        assert_eq!(current_items(&app), before);
        assert_eq!(app.active_notice(), Some(SAVE_FAILED_NOTICE));
    }
}
