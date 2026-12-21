//! Full-screen TUI built on `ratatui`.
//!
//! Launched as `spacebooster tui`. After the scan we enter an event loop
//! with three panels:
//!
//!   ┌─────── Categories ───────┬────────── Targets ──────────┬─ Detail ──┐
//!   │ ▶ Rust            14.2G  │  ▢ wezterm/target    16.0G  │ name       │
//!   │   Flutter         117 G  │  ☑ AngryOxide/target  8.3G  │ size       │
//!   │   Node.js          3.9G  │  ▢ ouisync/target     1.5G  │ age        │
//!   │   ...                    │  ...                        │ risk       │
//!   └──────────────────────────┴─────────────────────────────┴────────────┘
//!    ↑/↓ j/k: navigate · ← → h l: switch · space: toggle · a/n: all/none
//!    c: clean · ?: help · q/Esc: quit
//!
//! Keys (always shown in the footer):
//!   ↑/↓ or j/k       move within active panel
//!   ←/→ or h/l       switch focus between Categories and Targets
//!   Space            toggle selection on the focused target
//!   a / n            select all / none in the *current* category
//!   /                fuzzy filter (text appears in footer; Esc to clear)
//!   c                exit TUI and clean selected items via the standard flow
//!   ?                help overlay
//!   q / Esc          quit without changes
//!
//! On `c` we return a `TuiOutcome::Clean { picks }` so `cmd_scan` can run
//! the same cleanup machinery the CLI uses (quarantine + post-scan menu).
//! No cleanup happens *inside* the TUI — separation of concerns keeps
//! the event loop simple and the cleanup robust.

use std::{
    collections::BTreeMap,
    io::{Write, stdout},
    time::Duration,
};

use anyhow::Result;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Cell, Clear as ClearWidget, List, ListItem, ListState, Paragraph, Row, Table,
        TableState, Wrap,
    },
};
use spacebooster_core::models::{Category, RiskLevel, ScanReport, ScanTarget};

/// What the TUI returns on exit.
#[derive(Debug, Clone)]
pub(crate) enum TuiOutcome {
    /// User wants to clean these target IDs.
    Clean { picks: Vec<String> },
    /// User quit without selecting anything.
    Quit,
}

/// Enter the TUI, render until the user quits or commits a cleanup
/// selection, then exit cleanly. Restores the terminal even on panic.
pub(crate) fn run(report: &ScanReport) -> Result<TuiOutcome> {
    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(stdout());
    let mut terminal = Terminal::new(backend)?;

    let mut state = AppState::new(report);
    let outcome = loop {
        terminal.draw(|f| draw(f, &mut state))?;
        if let Some(o) = handle_input(&mut state)? {
            break o;
        }
    };
    Ok(outcome)
}

// ─── state ────────────────────────────────────────────────────────────

struct AppState<'a> {
    report: &'a ScanReport,
    /// Targets bucketed by category. Sorted by descending size within a bucket.
    by_category: BTreeMap<Category, Vec<usize>>,
    /// Display order for the category list (sorted by total size desc).
    category_order: Vec<Category>,
    category_state: ListState,
    target_state: TableState,
    /// User's selection set, keyed by target index in `report.targets`.
    selected: Vec<bool>,
    focus: Focus,
    show_help: bool,
    filter: String,
    filter_editing: bool,
    /// One-shot status line shown at the bottom for ~3 seconds.
    flash: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Categories,
    Targets,
}

impl<'a> AppState<'a> {
    fn new(report: &'a ScanReport) -> Self {
        let mut by: BTreeMap<Category, Vec<usize>> = BTreeMap::new();
        for (i, t) in report.targets.iter().enumerate() {
            by.entry(t.category).or_default().push(i);
        }
        for v in by.values_mut() {
            v.sort_by(|&a, &b| report.targets[b].size.cmp(&report.targets[a].size));
        }
        let mut order: Vec<Category> = by.keys().copied().collect();
        order.sort_by(|a, b| {
            let sum_a: u64 = by[a].iter().map(|&i| report.targets[i].size).sum();
            let sum_b: u64 = by[b].iter().map(|&i| report.targets[i].size).sum();
            sum_b.cmp(&sum_a)
        });
        let mut cs = ListState::default();
        cs.select(Some(0));
        let mut ts = TableState::default();
        ts.select(Some(0));
        let selected = vec![false; report.targets.len()];
        Self {
            report,
            by_category: by,
            category_order: order,
            category_state: cs,
            target_state: ts,
            selected,
            focus: Focus::Categories,
            show_help: false,
            filter: String::new(),
            filter_editing: false,
            flash: None,
        }
    }

    fn current_category(&self) -> Option<Category> {
        self.category_state.selected().and_then(|i| self.category_order.get(i).copied())
    }

    /// Indices into `report.targets` for the current category, after
    /// applying the fuzzy filter.
    fn current_view(&self) -> Vec<usize> {
        let Some(cat) = self.current_category() else {
            return Vec::new();
        };
        let raw = self.by_category.get(&cat).cloned().unwrap_or_default();
        if self.filter.is_empty() {
            return raw;
        }
        let needle = self.filter.to_lowercase();
        raw.into_iter().filter(|&i| self.report.targets[i].name.to_lowercase().contains(&needle)).collect()
    }

    fn category_size(&self, cat: Category) -> u64 {
        self.by_category.get(&cat).map_or(0, |v| v.iter().map(|&i| self.report.targets[i].size).sum())
    }
}

// ─── input ────────────────────────────────────────────────────────────

fn handle_input(state: &mut AppState<'_>) -> Result<Option<TuiOutcome>> {
    if !event::poll(Duration::from_millis(150))? {
        return Ok(None);
    }
    let evt = event::read()?;
    let Event::Key(KeyEvent { code, modifiers, kind, .. }) = evt else {
        return Ok(None);
    };
    if kind != KeyEventKind::Press {
        return Ok(None);
    }

    // Universal quit.
    if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
        return Ok(Some(TuiOutcome::Quit));
    }

    if state.show_help {
        state.show_help = false;
        return Ok(None);
    }

    if state.filter_editing {
        match code {
            KeyCode::Esc => {
                state.filter.clear();
                state.filter_editing = false;
            }
            KeyCode::Enter => state.filter_editing = false,
            KeyCode::Backspace => {
                state.filter.pop();
            }
            KeyCode::Char(c) => state.filter.push(c),
            _ => {}
        }
        return Ok(None);
    }

    match code {
        KeyCode::Char('q') | KeyCode::Esc => return Ok(Some(TuiOutcome::Quit)),
        KeyCode::Char('c') => {
            let picks: Vec<String> = state
                .selected
                .iter()
                .enumerate()
                .filter_map(|(i, &s)| if s { Some(state.report.targets[i].id.clone()) } else { None })
                .collect();
            return Ok(Some(TuiOutcome::Clean { picks }));
        }
        KeyCode::Char('?' | 'h') if state.focus == Focus::Categories => {
            // 'h' on the categories panel is "move left" but there's no
            // panel to the left — treat as help.
            state.show_help = true;
        }
        KeyCode::Char('?') => state.show_help = true,
        KeyCode::Char('/') => state.filter_editing = true,
        KeyCode::Left | KeyCode::Char('h') => state.focus = Focus::Categories,
        KeyCode::Right | KeyCode::Char('l') => state.focus = Focus::Targets,
        KeyCode::Up | KeyCode::Char('k') => move_cursor(state, -1),
        KeyCode::Down | KeyCode::Char('j') => move_cursor(state, 1),
        KeyCode::PageUp => move_cursor(state, -10),
        KeyCode::PageDown => move_cursor(state, 10),
        KeyCode::Home => move_cursor_to(state, 0),
        KeyCode::End => move_cursor_to(state, usize::MAX),
        KeyCode::Char(' ') => toggle_current(state),
        KeyCode::Char('a') => set_all_in_view(state, true),
        KeyCode::Char('n') => set_all_in_view(state, false),
        _ => {}
    }
    Ok(None)
}

fn move_cursor(state: &mut AppState<'_>, delta: isize) {
    match state.focus {
        Focus::Categories => {
            let n = state.category_order.len();
            if n == 0 {
                return;
            }
            let cur = isize::try_from(state.category_state.selected().unwrap_or(0)).unwrap_or(isize::MAX);
            let new = usize::try_from((cur + delta).clamp(0, isize::try_from(n).unwrap_or(isize::MAX) - 1))
                .unwrap_or(0);
            state.category_state.select(Some(new));
            // Reset target cursor when category changes.
            state.target_state.select(Some(0));
        }
        Focus::Targets => {
            let n = state.current_view().len();
            if n == 0 {
                return;
            }
            let cur = isize::try_from(state.target_state.selected().unwrap_or(0)).unwrap_or(isize::MAX);
            let new = usize::try_from((cur + delta).clamp(0, isize::try_from(n).unwrap_or(isize::MAX) - 1))
                .unwrap_or(0);
            state.target_state.select(Some(new));
        }
    }
}

fn move_cursor_to(state: &mut AppState<'_>, idx: usize) {
    match state.focus {
        Focus::Categories => {
            let n = state.category_order.len();
            if n == 0 {
                return;
            }
            state.category_state.select(Some(idx.min(n - 1)));
            state.target_state.select(Some(0));
        }
        Focus::Targets => {
            let n = state.current_view().len();
            if n == 0 {
                return;
            }
            state.target_state.select(Some(idx.min(n - 1)));
        }
    }
}

fn toggle_current(state: &mut AppState<'_>) {
    if state.focus != Focus::Targets {
        return;
    }
    let view = state.current_view();
    let Some(local) = state.target_state.selected() else {
        return;
    };
    if let Some(&i) = view.get(local) {
        state.selected[i] = !state.selected[i];
    }
}

fn set_all_in_view(state: &mut AppState<'_>, on: bool) {
    let view = state.current_view();
    for i in view {
        state.selected[i] = on;
    }
    state.flash = Some(if on {
        format!("Selected all in {}", current_category_label(state))
    } else {
        format!("Cleared selection in {}", current_category_label(state))
    });
}

fn current_category_label(state: &AppState<'_>) -> String {
    state.current_category().map_or_else(|| "—".into(), |c| c.label().to_string())
}

// ─── rendering ────────────────────────────────────────────────────────

fn draw(f: &mut Frame<'_>, state: &mut AppState<'_>) {
    let size = f.area();

    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // header
            Constraint::Min(0),    // body
            Constraint::Length(2), // footer
        ])
        .split(size);

    draw_header(f, state, outer[0]);
    draw_body(f, state, outer[1]);
    draw_footer(f, state, outer[2]);

    if state.show_help {
        draw_help_overlay(f, size);
    }
}

fn draw_header(f: &mut Frame<'_>, state: &AppState<'_>, area: Rect) {
    let total: u64 = state.report.targets.iter().map(|t| t.size).sum();
    let selected: u64 = state
        .selected
        .iter()
        .enumerate()
        .filter(|&(_, &s)| s)
        .map(|(i, _)| state.report.targets[i].size)
        .sum();

    let line = Line::from(vec![
        Span::styled("Spacebooster", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(
            format!("scan root: {}", state.report.root.display()),
            Style::default().fg(Color::DarkGray),
        ),
        Span::raw("    "),
        Span::styled(
            format!("reclaimable: {}", crate::theme::human_bytes(total)),
            Style::default().fg(Color::Yellow),
        ),
        Span::raw("    "),
        Span::styled(
            format!("selected: {}", crate::theme::human_bytes(selected)),
            Style::default().fg(Color::LightGreen).add_modifier(Modifier::BOLD),
        ),
    ]);
    let p = Paragraph::new(line).block(Block::default().borders(Borders::BOTTOM));
    f.render_widget(p, area);
}

fn draw_body(f: &mut Frame<'_>, state: &mut AppState<'_>, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(28), Constraint::Min(40), Constraint::Length(36)])
        .split(area);

    draw_categories(f, state, cols[0]);
    draw_targets(f, state, cols[1]);
    draw_detail(f, state, cols[2]);
}

fn draw_categories(f: &mut Frame<'_>, state: &mut AppState<'_>, area: Rect) {
    let items: Vec<ListItem> = state
        .category_order
        .iter()
        .map(|c| {
            let bytes = state.category_size(*c);
            let n = state.by_category.get(c).map_or(0, std::vec::Vec::len);
            let label = Line::from(vec![
                Span::styled(format!("{:<18}", c.label()), Style::default().fg(Color::White)),
                Span::styled(format!("{n:>6}"), Style::default().fg(Color::DarkGray)),
                Span::raw(" "),
                Span::styled(crate::theme::human_bytes(bytes), Style::default().fg(Color::Yellow)),
            ]);
            ListItem::new(label)
        })
        .collect();

    let block = Block::default().borders(Borders::ALL).title(Span::styled(
        " Categories ",
        if state.focus == Focus::Categories {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        },
    ));
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD));
    f.render_stateful_widget(list, area, &mut state.category_state);
}

fn draw_targets(f: &mut Frame<'_>, state: &mut AppState<'_>, area: Rect) {
    let view = state.current_view();

    let header = Row::new(vec![
        Cell::from(""),
        Cell::from("Size"),
        Cell::from("Risk"),
        Cell::from("Last used"),
        Cell::from("Name"),
    ])
    .style(Style::default().fg(Color::DarkGray).add_modifier(Modifier::BOLD));

    let rows: Vec<Row> = view
        .iter()
        .map(|&i| {
            let t = &state.report.targets[i];
            let checkbox = if state.selected[i] { "☑" } else { "▢" };
            let risk_style = match t.risk {
                RiskLevel::Safe => Style::default().fg(Color::LightGreen),
                RiskLevel::Low => Style::default().fg(Color::Green),
                RiskLevel::Moderate => Style::default().fg(Color::Yellow),
                RiskLevel::High => Style::default().fg(Color::Red),
                RiskLevel::Danger => {
                    Style::default().bg(Color::Red).fg(Color::White).add_modifier(Modifier::BOLD)
                }
            };
            Row::new(vec![
                Cell::from(checkbox),
                Cell::from(crate::theme::human_bytes(t.size)),
                Cell::from(risk_str(t.risk)).style(risk_style),
                Cell::from(age_short(t.last_used)),
                Cell::from(t.name.clone()),
            ])
        })
        .collect();

    let title = format!(
        " Targets — {} ({}{}) ",
        state.current_category().map_or("", |c| c.label()),
        view.len(),
        if state.filter.is_empty() { String::new() } else { format!(" · filter: {}", state.filter) }
    );

    let block = Block::default().borders(Borders::ALL).title(Span::styled(
        title,
        if state.focus == Focus::Targets {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        },
    ));

    let widths = [
        Constraint::Length(2),
        Constraint::Length(10),
        Constraint::Length(8),
        Constraint::Length(12),
        Constraint::Min(20),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD));
    f.render_stateful_widget(table, area, &mut state.target_state);
}

fn draw_detail(f: &mut Frame<'_>, state: &AppState<'_>, area: Rect) {
    let view = state.current_view();
    let target = state.target_state.selected().and_then(|i| view.get(i)).map(|&i| &state.report.targets[i]);

    let text: Vec<Line> = if let Some(t) = target {
        vec![
            Line::from(vec![
                Span::styled("Name: ", Style::default().fg(Color::DarkGray)),
                Span::styled(t.name.clone(), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            ]),
            Line::from(vec![
                Span::styled("ID:   ", Style::default().fg(Color::DarkGray)),
                Span::raw(t.id.clone()),
            ]),
            Line::from(vec![
                Span::styled("Size: ", Style::default().fg(Color::DarkGray)),
                Span::styled(crate::theme::human_bytes(t.size), Style::default().fg(Color::Yellow)),
            ]),
            Line::from(vec![
                Span::styled("Files: ", Style::default().fg(Color::DarkGray)),
                Span::raw(t.file_count.to_string()),
            ]),
            Line::from(vec![
                Span::styled("Risk: ", Style::default().fg(Color::DarkGray)),
                Span::raw(risk_str(t.risk)),
            ]),
            Line::from(vec![
                Span::styled("Age:  ", Style::default().fg(Color::DarkGray)),
                Span::raw(age_short(t.last_used)),
            ]),
            Line::from(""),
            Line::from(vec![Span::styled("Paths:", Style::default().fg(Color::DarkGray))]),
            Line::from(vec![Span::styled(
                t.paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n"),
                Style::default().fg(Color::White),
            )]),
            Line::from(""),
            Line::from(vec![
                Span::styled("Cleanup: ", Style::default().fg(Color::DarkGray)),
                Span::raw(cleanup_descr(t)),
            ]),
            Line::from(""),
            Line::from(vec![Span::styled(t.description.clone(), Style::default().fg(Color::DarkGray))]),
        ]
    } else {
        vec![Line::from(Span::styled("(no item selected)", Style::default().fg(Color::DarkGray)))]
    };

    let p = Paragraph::new(text).wrap(Wrap { trim: false }).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Detail ")
            .title_style(Style::default().fg(Color::DarkGray)),
    );
    f.render_widget(p, area);
}

fn draw_footer(f: &mut Frame<'_>, state: &AppState<'_>, area: Rect) {
    let mut hints = vec![
        Span::styled("↑↓/jk", Style::default().fg(Color::Cyan)),
        Span::raw(" nav · "),
        Span::styled("←→/hl", Style::default().fg(Color::Cyan)),
        Span::raw(" panel · "),
        Span::styled("space", Style::default().fg(Color::Cyan)),
        Span::raw(" toggle · "),
        Span::styled("a/n", Style::default().fg(Color::Cyan)),
        Span::raw(" all/none · "),
        Span::styled("/", Style::default().fg(Color::Cyan)),
        Span::raw(" filter · "),
        Span::styled("c", Style::default().fg(Color::LightGreen)),
        Span::raw(" clean · "),
        Span::styled("?", Style::default().fg(Color::Cyan)),
        Span::raw(" help · "),
        Span::styled("q", Style::default().fg(Color::Red)),
        Span::raw(" quit"),
    ];
    if state.filter_editing {
        hints.clear();
        hints.push(Span::styled(
            "FILTER",
            Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
        hints.push(Span::raw(" "));
        hints.push(Span::raw(state.filter.clone()));
        hints.push(Span::styled("_", Style::default().fg(Color::Yellow)));
        hints.push(Span::raw("   (Enter to apply, Esc to clear)"));
    } else if let Some(msg) = &state.flash {
        hints = vec![Span::styled(msg.clone(), Style::default().fg(Color::LightGreen))];
    }
    let p = Paragraph::new(Line::from(hints)).block(Block::default().borders(Borders::TOP));
    f.render_widget(p, area);
}

#[expect(clippy::many_single_char_names, reason = "rectangle geometry: f, x, y, w, h")]
fn draw_help_overlay(f: &mut Frame<'_>, area: Rect) {
    let w = 64u16.min(area.width.saturating_sub(4));
    let h = 18u16.min(area.height.saturating_sub(4));
    let x = (area.width.saturating_sub(w)) / 2;
    let y = (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);

    let lines = vec![
        Line::from(Span::styled(
            "Spacebooster · TUI key bindings",
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("  ↑/↓ or j/k             move within active panel"),
        Line::from("  ←/→ or h/l             switch focus between panels"),
        Line::from("  PgUp / PgDn           page move"),
        Line::from("  Home / End            first / last"),
        Line::from("  Space                  toggle the current target"),
        Line::from("  a / n                  select / deselect all (in category)"),
        Line::from("  /                      filter by name (Esc to clear)"),
        Line::from("  c                      exit and clean the selected items"),
        Line::from("  ?                      this help"),
        Line::from("  q  Esc  Ctrl-C         quit without doing anything"),
        Line::from(""),
        Line::from(Span::styled("press any key to dismiss", Style::default().fg(Color::DarkGray))),
    ];
    let p = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default().borders(Borders::ALL).title(" Help ").title_style(Style::default().fg(Color::Cyan)),
    );
    f.render_widget(ClearWidget, rect);
    f.render_widget(p, rect);
}

// ─── helpers ──────────────────────────────────────────────────────────

fn risk_str(r: RiskLevel) -> &'static str {
    match r {
        RiskLevel::Safe => "SAFE",
        RiskLevel::Low => "LOW",
        RiskLevel::Moderate => "MOD",
        RiskLevel::High => "HIGH",
        RiskLevel::Danger => "DGR",
    }
}

fn age_short(epoch: u64) -> String {
    if epoch == 0 {
        return "—".into();
    }
    let now = spacebooster_core::scanner::now_epoch();
    let days = now.saturating_sub(epoch) / 86_400;
    if days < 1 {
        "today".into()
    } else if days < 30 {
        format!("{days}d")
    } else if days < 365 {
        format!("{}mo", days / 30)
    } else {
        format!("{}y", days / 365)
    }
}

fn cleanup_descr(t: &ScanTarget) -> String {
    match &t.cleanup {
        spacebooster_core::models::CleanupMethod::Delete => "delete files".into(),
        spacebooster_core::models::CleanupMethod::EmptyDir => "empty contents".into(),
        spacebooster_core::models::CleanupMethod::Command { program, args, .. } => {
            format!("{} {}", program, args.join(" "))
        }
    }
}

// ─── terminal state guard ─────────────────────────────────────────────

/// Enters raw mode + alternate screen on creation, restores on drop.
/// Restoration runs even on panic so the user's terminal isn't left
/// half-broken.
struct TerminalGuard;
impl TerminalGuard {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let mut out = stdout();
        execute!(out, EnterAlternateScreen, cursor::Hide)?;
        out.flush()?;
        Ok(Self)
    }
}
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(stdout(), LeaveAlternateScreen, cursor::Show, Clear(ClearType::CurrentLine));
        let _ = terminal::disable_raw_mode();
    }
}
