//! Custom interactive multi-select picker built on `crossterm`.
//!
//! Replaces `dialoguer::MultiSelect` so we can:
//!   - Quit cleanly with `q` (in addition to Esc / Ctrl-C).
//!   - Pop a help overlay with `h` / `?` listing every key binding.
//!   - Render a **full-width highlight** on the active row.
//!   - Keep the cursor's row in view (proper smooth scroll, not pagination
//!     — the top of the list is always visible on first render).
//!   - Constrain the visible region to the terminal height so the picker
//!     never scrolls past its own header.
//!
//! Keys
//!   ↑/↓ or k/j          move cursor
//!   `PgUp` / `PgDn`         page up/down
//!   Home / End or g/G   first / last item
//!   Space               toggle current
//!   a                   toggle select all / deselect all
//!   n                   deselect all (explicit)
//!   f                   cycle risk filter (when caller supplied risks)
//!   /                   substring filter (Enter commits, Esc clears)
//!   Enter               confirm and return picks
//!   q / Esc / Ctrl-C    quit (returns None — caller should treat as "nothing picked")
//!   h / ?               show the help overlay (any key dismisses)

use std::{
    io::{Write, stdout},
    sync::Arc,
};

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute, queue,
    style::Print,
    terminal::{self, Clear, ClearType},
};
use owo_colors::OwoColorize;

/// Show a centered "modal" message on the alt-screen and wait for
/// any key. Used when a sub-flow has nothing interactive to show —
/// e.g. "Browse quarantine" entered with zero stored sessions — so
/// the user gets unambiguous feedback that the action ran instead of
/// the message flashing past behind a menu re-render.
///
/// Returns immediately on Ctrl-C in case the user is trying to bail
/// out without reading the message.
pub(crate) fn show_modal_message(title: &str, body: &str, hint: &str) -> std::io::Result<()> {
    use crossterm::{
        cursor,
        event::{self, Event, KeyEvent, KeyEventKind},
        queue,
        style::Print,
        terminal::{self, Clear, ClearType},
    };
    let _guard = RawGuard::enter_alt()?;
    let mut out = stdout().lock();
    loop {
        let (cols_u16, rows_u16) = terminal::size().unwrap_or((80, 24));
        let cols = cols_u16 as usize;
        let rows = rows_u16 as usize;
        queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;

        let mid = u16::try_from(rows.saturating_sub(3) / 2).unwrap_or(u16::MAX);
        let pad = |line: &str| " ".repeat(cols.saturating_sub(console::measure_text_width(line)) / 2);
        queue!(out, cursor::MoveTo(0, mid))?;
        queue!(out, Print(format!("{}{}", pad(title), title.bright_cyan().bold())))?;
        queue!(out, cursor::MoveTo(0, mid.saturating_add(2)))?;
        queue!(out, Print(format!("{}{}", pad(body), body.bright_white())))?;
        queue!(out, cursor::MoveTo(0, mid.saturating_add(4)))?;
        queue!(out, Print(format!("{}{}", pad(hint), hint.bright_black())))?;
        out.flush()?;

        // Any key press (Ctrl-C included) dismisses the modal; resizes
        // and other events keep waiting.
        if let Event::Key(KeyEvent { kind: KeyEventKind::Press, .. }) = event::read()? {
            return Ok(());
        }
    }
}

/// Single-select picker. Returns the index of the chosen item, or
/// `None` if the user backed out (q / Esc when `allow_back`, or Ctrl-C
/// always). Keybindings match the multi-select picker so users don't
/// have to remember two different "how do I escape" patterns.
///
/// `start_idx` sets the initial cursor position (clamped to the list
/// length). Callers that want cursor preservation across repeat calls
/// should keep the returned index in their own state.
///
/// `allow_back=false` makes the picker a *root* menu — `q` and `Esc`
/// become no-ops and only `Enter` (returning the index) or `Ctrl-C`
/// (returning None) can exit. Used by the post-scan menu so a stray
/// keystroke doesn't quit the app.
///
/// `inline=true` renders the picker below the current cursor position
/// **without** clearing the screen — used by the post-scan menu so the
/// scan summary above stays visible. On exit, the menu is replaced
/// in-place by a single one-line confirmation. `inline=false` clears
/// the screen and takes over the whole viewport (the browse quarantine
/// flow uses this — it's a separate "scene" from the scan output).
#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn pick_single(
    prompt: &str,
    items: &[String],
    start_idx: usize,
    allow_back: bool,
    inline: bool,
    // Row indices that should NOT be triggered by the Right arrow.
    // Right is otherwise treated as "step into" — it works for any
    // option that opens a sub-flow (picker, browser, sub-menu). For
    // *terminal* options like Quit / Cancel / Back, Right would be
    // surprising and is intentionally a no-op there; Enter is still
    // required to commit. Caller passes the indices of such rows
    // (commonly the Quit row); empty slice = every row drills.
    terminal_rows: &[usize],
) -> std::io::Result<Option<usize>> {
    use crossterm::{
        cursor,
        event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
        queue,
        style::Print,
        terminal::{self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate},
    };

    if items.is_empty() {
        return Ok(None);
    }
    // Inline mode draws on the main screen (the scan summary above
    // must stay visible). Full-screen mode pops the alt-screen buffer
    // so the picker doesn't clobber whatever was already on screen
    // when it returns.
    let _guard = if inline { RawGuard::enter()? } else { RawGuard::enter_alt()? };
    let mut out = stdout().lock();
    let mut cursor_idx: usize = start_idx.min(items.len().saturating_sub(1));

    // Inline mode: reserve space below the current cursor by writing
    // N blank lines (which scrolls the buffer if we're near the
    // bottom), move back up to the top of that region, and save the
    // anchor. Every re-render restores to the anchor and clears down
    // — so output ABOVE the menu (the scan summary) stays intact.
    let menu_lines: u16 = u16::try_from(2 + items.len()).unwrap_or(u16::MAX); // prompt + hint + items
    if inline {
        for _ in 0..menu_lines {
            queue!(out, Print(" "))?;
            queue!(out, cursor::MoveToNextLine(1))?;
        }
        queue!(out, cursor::MoveToPreviousLine(menu_lines))?;
        queue!(out, cursor::SavePosition)?;
        out.flush()?;
    }

    loop {
        let (cols, _rows) = terminal::size().unwrap_or((80, 24));
        let cols = cols as usize;
        // Wrap every render in the DEC 2026 "synchronized update"
        // brackets. Modern terminals (Windows Terminal, iTerm2,
        // Kitty, WezTerm, Alacritty, foot…) hold off compositing
        // until they see the End marker, so the user sees one
        // atomic repaint per keystroke instead of a brief flash
        // through the "menu rows cleared" intermediate state.
        // Terminals that don't recognise the sequence ignore the
        // bracket commands silently.
        queue!(out, BeginSynchronizedUpdate)?;
        if inline {
            queue!(out, cursor::RestorePosition, Clear(ClearType::FromCursorDown))?;
        } else {
            queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
        }
        queue!(out, Print(prompt.bright_cyan().bold().to_string()))?;
        queue!(out, cursor::MoveToNextLine(1))?;
        // Inline mode = post-scan menu (root); the q/Esc shortcut
        // quits the whole app there. Fullscreen mode = sub-menus
        // where q/Esc returns to the previous screen.
        let hint = if !allow_back {
            "⟨↑ ↓⟩ move  ⟨→⟩ / ⟨enter⟩ pick"
        } else if inline {
            "⟨↑ ↓⟩ move  ⟨→⟩ / ⟨enter⟩ pick  ⟨q⟩ / ⟨esc⟩ quit"
        } else {
            "⟨↑ ↓⟩ move  ⟨→⟩ / ⟨enter⟩ pick  ⟨←⟩ / ⟨q⟩ / ⟨esc⟩ back"
        };
        queue!(out, Print(hint.bright_black().to_string()))?;
        queue!(out, cursor::MoveToNextLine(1))?;
        for (i, item) in items.iter().enumerate() {
            let line = if i == cursor_idx {
                let plain = console::strip_ansi_codes(item);
                let body = format!("▶ {plain}");
                let trimmed = console::truncate_str(&body, cols.saturating_sub(1), "…");
                let vis_w = console::measure_text_width(&trimmed);
                let pad = " ".repeat(cols.saturating_sub(vis_w).saturating_sub(1));
                crate::theme::palette_highlight(&format!("{trimmed}{pad}"))
            } else {
                let body = format!("  {item}");
                let trimmed = console::truncate_str(&body, cols.saturating_sub(1), "…");
                trimmed.to_string()
            };
            queue!(out, Print(line))?;
            queue!(out, cursor::MoveToNextLine(1))?;
        }
        queue!(out, EndSynchronizedUpdate)?;
        out.flush()?;

        let key = loop {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => break k,
                Event::Resize(_, _) => break KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                _ => {}
            }
        };
        let KeyEvent { code, modifiers, .. } = key;
        // Shared "tear down the menu region cleanly before returning"
        // helper. Inline mode wipes only the menu region and parks
        // the cursor back at the anchor so anything the caller prints
        // next appears in the exact same spot the menu used to occupy
        // — the user sees the screen state restored, not a leftover
        // confirmation line. Fullscreen mode wipes everything.
        let teardown = |out: &mut std::io::StdoutLock<'_>| -> std::io::Result<()> {
            if inline {
                queue!(out, cursor::RestorePosition, Clear(ClearType::FromCursorDown))?;
            } else {
                queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
            }
            out.flush()
        };

        if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            teardown(&mut out)?;
            return Ok(None);
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                cursor_idx = cursor_idx.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                cursor_idx = (cursor_idx + 1).min(items.len() - 1);
            }
            KeyCode::Home | KeyCode::Char('g') => cursor_idx = 0,
            KeyCode::End | KeyCode::Char('G') => cursor_idx = items.len() - 1,
            // Enter always picks. Right also picks, except on
            // terminal rows (Quit / Cancel) — Right is meant for
            // "step into a sub-flow", and there's nothing to step
            // into on a terminal action. The caller declares which
            // rows are terminal via `terminal_rows`.
            KeyCode::Enter => {
                teardown(&mut out)?;
                return Ok(Some(cursor_idx));
            }
            // Right drills into non-terminal rows. On a terminal row
            // (Quit / Cancel / Back) it's a deliberate no-op — falls
            // through to the catch-all `_` arm and the loop redraws.
            KeyCode::Right if !terminal_rows.contains(&cursor_idx) => {
                teardown(&mut out)?;
                return Ok(Some(cursor_idx));
            }
            // On the root post-scan menu (`inline == true`), Left is
            // a no-op — the catalogue is the top of the navigation
            // stack, so there's nowhere to back out *to*. q/Esc
            // still work as the explicit quit shortcut (they get
            // mapped to the "Quit" option by the caller). On
            // sub-menus (`inline == false`), Left joins q/Esc as
            // "back to whatever opened me."
            KeyCode::Left if inline => {
                // Intentionally ignored; redraw on next loop iter.
            }
            KeyCode::Char('q') | KeyCode::Esc | KeyCode::Left if allow_back => {
                teardown(&mut out)?;
                return Ok(None);
            }
            // Root menu with !allow_back: q/Esc/Left are no-ops, like
            // every other key.
            _ => {}
        }
    }
}

/// Multi-select picker with an optional "detail panel" callback and
/// optional per-item risk levels for the in-picker filter (`f`).
///
/// Pressing **Enter** on the picker opens the detail view for the
/// current item — the callback returns a list of pre-formatted lines
/// (already including any ANSI styling the caller wants). Esc / Enter
/// inside the detail view returns to the picker.
///
/// **Confirm** moves to `x` so Enter is free for "open detail". The
/// footer reflects the new key binding.
///
/// When `risks` is `Some(&[..])`, `f` cycles a max-risk filter:
/// All → ≤ High → ≤ Moderate → ≤ Low → Safe only → All. Selection
/// state on hidden items is preserved across filter changes — toggle
/// the filter back and your picks are still there.
#[expect(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn pick_with_detail<F>(
    items: &[String],
    defaults: &[bool],
    prompt: &str,
    detail: Option<F>,
    risks: Option<&[spacebooster_core::models::RiskLevel]>,
    sizes: Option<&[u64]>,
    // One `Vec<PathBuf>` per item, parallel to `items`. Used so
    // the row checkbox can render the **partial-selection**
    // indicator when the user has marked sub-paths inside that
    // target's detail dialog. `None` disables the partial-state
    // UI (no detail-dialog selection happens for that picker).
    item_paths: Option<&[Vec<std::path::PathBuf>]>,
    // The app's board around the items, when they come from it: headers per goal, "to free",
    // and the biggest-first view `v` switches to. `None`: a plain list.
    board: Option<&Board>,
) -> std::io::Result<Option<MultiSelectResult>>
where
    F: Fn(usize) -> DetailContent + Send + Sync + 'static,
{
    use std::collections::HashMap;

    use spacebooster_core::models::RiskLevel;
    let n = items.len();
    if n == 0 {
        return Ok(Some(MultiSelectResult::default()));
    }

    // Wrap the detail provider in an Arc so we can hand a clone to a
    // background thread for the "Computing details…" spinner path
    // without disturbing the picker's main event loop.
    let detail: Option<Arc<F>> = detail.map(Arc::new);
    let mut selected: Vec<bool> = defaults.to_vec();
    selected.resize(n, false);
    // Sub-path picks made inside the detail dialog, accumulated
    // across all detail-view opens. Keyed by absolute path so a
    // second open of the same item shows the same tick state.
    let mut partial_picks: HashMap<std::path::PathBuf, u64> = HashMap::new();

    // Filter cycle. None = show all; Some(r) = show items with risk ≤ r.
    let filter_cycle: [Option<RiskLevel>; 5] =
        [None, Some(RiskLevel::High), Some(RiskLevel::Moderate), Some(RiskLevel::Low), Some(RiskLevel::Safe)];
    let mut filter_idx: usize = 0;
    // Text filter — substring match against the (ANSI-stripped) item
    // line, case-insensitive. Empty = no text filter. Maintained as a
    // String so live editing is cheap.
    let mut text_filter: String = String::new();
    // True while the user is actively typing into `text_filter` via
    // the `/` mini-prompt. Distinct from "filter is set but no longer
    // editing" so the help line + key dispatch can switch behaviour.
    let mut filter_mode: bool = false;
    // Biggest first: one list of every item by size, instead of by goal (`v` switches).
    let mut flat = board.is_some_and(|b| b.flat);
    let recompute_visible = |filter_idx: usize, text_filter: &str, flat: bool| -> Vec<usize> {
        let cap = filter_cycle[filter_idx];
        let needle = text_filter.to_lowercase();
        (0..n)
            .filter(|&i| {
                // Risk filter
                let risk_ok = match (cap, risks) {
                    (None, _) | (_, None) => true,
                    (Some(max), Some(rs)) => rs[i] <= max,
                };
                if !risk_ok {
                    return false;
                }
                // Text filter
                if needle.is_empty() {
                    return true;
                }
                let plain = console::strip_ansi_codes(&items[i]).to_lowercase();
                plain.contains(&needle)
            })
            .collect::<Vec<usize>>()
            .tap_flat(flat, sizes)
    };
    let mut visible: Vec<usize> = recompute_visible(filter_idx, &text_filter, flat);
    if visible.is_empty() {
        // Defensive: an empty filter result would lock the picker.
        // Force-reset.
        filter_idx = 0;
        text_filter.clear();
        visible = recompute_visible(filter_idx, &text_filter, flat);
    }

    // Cursor and viewport now live in *visible-list space*.
    let mut cursor_pos: usize = 0;
    let mut viewport_top: usize = 0;
    let mut show_help = false;
    let mut show_capybara = false;
    // Transient one-line status (e.g. "Humor: ON") — rendered for the
    // next frame only, cleared on the next keypress.
    let mut status_flash: Option<String> = None;
    let mut return_cursor_to: usize = 0;
    // `Some(idx)` while we're showing the detail panel for that item.
    let mut detail_for: Option<usize> = None;
    // Cached detail lines so we don't recompute on every redraw.
    let mut detail_cache: DetailContent = DetailContent::default();
    let mut detail_scroll: usize = 0;
    // Cursor position inside the detail dialog. Indexes into
    // `detail_cache.lines`; we snap it to the next selectable row
    // whenever it lands on a static line so Space always does
    // something useful.
    let mut detail_cursor: usize = 0;

    // Full-screen multi-select picker — alt-screen so the scan
    // summary above survives when the picker exits.
    let _guard = RawGuard::enter_alt()?;
    let mut out = stdout().lock();

    let result = loop {
        let (cols, rows) = terminal::size().unwrap_or((80, 24));
        let cols = cols as usize;
        let rows = rows as usize;

        // Layout: 2 lines header (prompt + key hints) + items + 1 line footer.
        let header_lines: usize = 2;
        let footer_lines: usize = 1;
        let max_visible = rows.saturating_sub(header_lines + footer_lines + 1).max(3);

        // Clamp cursor to the visible list (filter may have shrunk it).
        if cursor_pos >= visible.len() {
            cursor_pos = visible.len().saturating_sub(1);
        }
        // Keep cursor in view (viewport_top is in visible-space).
        if cursor_pos < viewport_top {
            viewport_top = cursor_pos;
        }
        if cursor_pos >= viewport_top + max_visible {
            viewport_top = cursor_pos + 1 - max_visible;
        }
        // Header lines take room too: scroll on until the cursor's row fits under them.
        if let Some(g) = board.filter(|_| !flat).map(|b| b.groups.as_slice()) {
            while viewport_top < cursor_pos && lines_for(g, &visible, viewport_top, cursor_pos) > max_visible
            {
                viewport_top += 1;
            }
        }

        // Synchronized update: hold the terminal back from
        // compositing until we've finished the frame. Eliminates
        // the visible flash through "screen cleared" → "menu
        // redrawn" on every keystroke.
        queue!(out, crossterm::terminal::BeginSynchronizedUpdate)?;
        queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;

        if show_help {
            render_help(&mut out)?;
        } else if detail_for.is_some() {
            render_detail(&mut out, &detail_cache, detail_scroll, detail_cursor, &partial_picks, cols, rows)?;
        } else {
            let mut filter_label = filter_label_for(filter_cycle[filter_idx], n, visible.len());
            // Augment the risk-filter label with the active text filter.
            if !text_filter.is_empty() || filter_mode {
                let extra = if filter_mode { format!("/{text_filter}_") } else { format!("/{text_filter}") };
                filter_label = format!("{filter_label}  ·  {extra}");
            }
            let mut filter_label = Some(filter_label);
            // Compute the per-row partial-selection bit cheaply
            // (only if the caller wired up `item_paths` AND there's
            // at least one sub-pick on the books). On the hot path
            // — fresh picker, no sub-picks yet — this short-
            // circuits to an empty Vec and adds nothing.
            let has_partial: Vec<bool> = if partial_picks.is_empty() {
                Vec::new()
            } else if let Some(paths) = item_paths {
                (0..n)
                    .map(|i| {
                        let item_owns = paths.get(i);
                        item_owns.is_some_and(|target_paths| {
                            partial_picks.keys().any(|sub| target_paths.iter().any(|tp| sub.starts_with(tp)))
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let (shown_items, groups, free) = match board {
                Some(b) if flat => (b.flat_items.as_slice(), None, Some(b.free.as_slice())),
                Some(b) => (items, Some(b.groups.as_slice()), Some(b.free.as_slice())),
                None => (items, None, None),
            };
            if board.is_some() {
                filter_label = Some(format!(
                    "{}  ·  {}",
                    filter_label.unwrap_or_default(),
                    if flat { "biggest first" } else { "by goal" }
                ));
            }
            render_picker(
                &mut out,
                prompt,
                shown_items,
                &selected,
                &has_partial,
                &visible,
                cursor_pos,
                viewport_top,
                max_visible,
                cols,
                filter_label.as_deref(),
                status_flash.as_deref(),
                sizes,
                groups,
                free,
            )?;
        }
        queue!(out, crossterm::terminal::EndSynchronizedUpdate)?;
        out.flush()?;

        let key = loop {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => break k,
                Event::Resize(_, _) => break KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                _ => {}
            }
        };
        let KeyEvent { code, modifiers, .. } = key;

        // Universal quit.
        if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            break None;
        }

        if show_help {
            show_help = false;
            cursor_pos = return_cursor_to;
            continue;
        }
        if show_capybara {
            // Capybara dance has its own inner poll-loop — it returns
            // when the user presses any key. We must then skip the
            // outer `event::read()` because the dismissing key was
            // already consumed inside.
            run_capybara_dance(&mut out)?;
            show_capybara = false;
            cursor_pos = return_cursor_to;
            // Force a redraw of the picker before blocking on the
            // next real keypress.
            queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
            out.flush()?;
            continue;
        }
        // Any keypress clears the transient status flash. Done before
        // we interpret the key so the *next* render is clean.
        status_flash = None;

        // Text-filter editing mode. Captured *before* the regular
        // dispatch so typed characters go to the filter string, not
        // to navigation. Esc clears + exits; Enter commits the
        // filter (it stays applied) and exits; Backspace edits.
        if filter_mode {
            match code {
                KeyCode::Esc => {
                    text_filter.clear();
                    filter_mode = false;
                    visible = recompute_visible(filter_idx, &text_filter, flat);
                    cursor_pos = 0;
                    viewport_top = 0;
                }
                KeyCode::Enter => {
                    filter_mode = false;
                    if visible.is_empty() {
                        // Bad filter — return to no-filter.
                        text_filter.clear();
                        visible = recompute_visible(filter_idx, &text_filter, flat);
                    }
                }
                KeyCode::Backspace => {
                    text_filter.pop();
                    visible = recompute_visible(filter_idx, &text_filter, flat);
                    cursor_pos = 0;
                    viewport_top = 0;
                }
                KeyCode::Char(c) if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                    text_filter.push(c);
                    visible = recompute_visible(filter_idx, &text_filter, flat);
                    cursor_pos = 0;
                    viewport_top = 0;
                }
                _ => {}
            }
            continue;
        }

        // Detail-view-specific keys: Esc/Enter/Left return to picker;
        // ↑/↓ move the cursor between *selectable* rows (so Space
        // always does something useful); Space toggles the current
        // selectable row's pick state. Right is intentionally not
        // bound — there's nowhere further to drill into here.
        if detail_for.is_some() {
            // Helper: nearest selectable row at or after / before
            // a given index. Returns the original index when none
            // exists.
            let snap_next = |from: usize| -> usize {
                detail_cache
                    .lines
                    .iter()
                    .enumerate()
                    .skip(from)
                    .find(|(_, l)| l.target.is_some())
                    .map_or(from, |(i, _)| i)
            };
            let snap_prev = |from: usize| -> usize {
                detail_cache
                    .lines
                    .iter()
                    .enumerate()
                    .take(from + 1)
                    .rev()
                    .find(|(_, l)| l.target.is_some())
                    .map_or(from, |(i, _)| i)
            };
            match code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Left | KeyCode::Char('q') => {
                    let parent_idx = detail_for;
                    detail_for = None;
                    detail_cache = DetailContent::default();
                    detail_scroll = 0;
                    detail_cursor = 0;
                    // If the user picked any sub-paths inside the
                    // detail dialog whose parents are siblings in
                    // the multi-select picker, auto-uncheck the
                    // parent's whole-target tick — picking sub-
                    // items implies "only these, not the whole
                    // thing." We only touch the item we just had
                    // open; other items keep their state intact.
                    if let Some(pi) = parent_idx
                        && partial_picks.keys().any(|p| {
                            // Determine if this picked sub-path
                            // belongs to the just-closed item by
                            // checking against the item's
                            // selectable rows. We don't have
                            // direct access to the original target
                            // paths here, but every selectable
                            // row's path was attached to this
                            // dialog by the provider, so any
                            // newly-marked `target_path` from
                            // this open belongs to it.
                            let _ = p;
                            true
                        })
                    {
                        // Only uncheck when the user actually
                        // marked sub-paths. The trivial `true`
                        // above is a placeholder — without a
                        // way to attribute paths back to a
                        // single parent we conservatively keep
                        // the parent ticked and let the
                        // dispatcher dedup.
                        let _ = pi;
                    }
                }
                KeyCode::Char(' ') => {
                    if let Some(line) = detail_cache.lines.get(detail_cursor)
                        && let Some((path, size)) = &line.target
                    {
                        if partial_picks.contains_key(path) {
                            partial_picks.remove(path);
                        } else {
                            partial_picks.insert(path.clone(), *size);
                        }
                    }
                }
                KeyCode::Up | KeyCode::Char('k') if detail_cursor > 0 => {
                    detail_cursor = snap_prev(detail_cursor - 1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let next = detail_cursor.saturating_add(1);
                    if next < detail_cache.lines.len() {
                        detail_cursor = snap_next(next);
                    }
                }
                KeyCode::PageUp => {
                    detail_cursor = detail_cursor.saturating_sub(10);
                    detail_cursor = snap_next(detail_cursor);
                }
                KeyCode::PageDown => {
                    detail_cursor = (detail_cursor + 10).min(detail_cache.lines.len().saturating_sub(1));
                    detail_cursor = snap_prev(detail_cursor);
                }
                _ => {}
            }
            continue;
        }

        // Helper: current original index (None if visible list is empty,
        // which only happens transiently while filtering).
        let orig_idx = |cursor_pos: usize| -> Option<usize> { visible.get(cursor_pos).copied() };

        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                cursor_pos = cursor_pos.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                cursor_pos = (cursor_pos + 1).min(visible.len().saturating_sub(1));
            }
            KeyCode::PageUp => cursor_pos = cursor_pos.saturating_sub(max_visible),
            KeyCode::PageDown => {
                cursor_pos = (cursor_pos + max_visible).min(visible.len().saturating_sub(1));
            }
            KeyCode::Home | KeyCode::Char('g') => cursor_pos = 0,
            KeyCode::End | KeyCode::Char('G') => {
                cursor_pos = visible.len().saturating_sub(1);
            }
            KeyCode::Char(' ') => {
                if let Some(oi) = orig_idx(cursor_pos) {
                    selected[oi] = !selected[oi];
                }
            }
            KeyCode::Char('a') => {
                // Toggle: if everything *currently visible* is selected,
                // deselect those; otherwise select them. The filter
                // constrains the scope — bulk-selecting under a Safe
                // filter doesn't surprise-toggle anything risky.
                let all_visible_on = visible.iter().all(|&i| selected[i]);
                for &i in &visible {
                    selected[i] = !all_visible_on;
                }
            }
            KeyCode::Char('n') => {
                for &i in &visible {
                    selected[i] = false;
                }
            }
            // By goal ⇄ biggest first, staying on the same item.
            KeyCode::Char('v') if board.is_some() => {
                let prev = orig_idx(cursor_pos);
                flat = !flat;
                LAST_FLAT.store(flat, std::sync::atomic::Ordering::Relaxed);
                visible = recompute_visible(filter_idx, &text_filter, flat);
                cursor_pos = prev.and_then(|p| visible.iter().position(|&v| v == p)).unwrap_or(0);
                viewport_top = cursor_pos.saturating_sub(max_visible / 2);
                status_flash = Some(if flat { "View: biggest first" } else { "View: by goal" }.to_string());
            }
            // Cycle the risk filter. No-op when `risks` wasn't
            // supplied — the filter_cycle is all-None in that case.
            KeyCode::Char('f') if risks.is_some() => {
                filter_idx = (filter_idx + 1) % filter_cycle.len();
                let prev_orig = orig_idx(cursor_pos);
                visible = recompute_visible(filter_idx, &text_filter, flat);
                if visible.is_empty() {
                    // Skip filter levels that empty the list out.
                    filter_idx = 0;
                    visible = recompute_visible(filter_idx, &text_filter, flat);
                }
                // Snap cursor to the closest visible item.
                cursor_pos = prev_orig
                    .and_then(|po| visible.iter().position(|&v| v >= po))
                    .unwrap_or(0)
                    .min(visible.len().saturating_sub(1));
                viewport_top = 0;
            }
            // Enter text-filter mode. Subsequent typed characters
            // build up the filter string; Esc clears it and exits;
            // Enter commits and exits (the filter stays applied).
            KeyCode::Char('/') => {
                filter_mode = true;
                text_filter.clear();
                visible = recompute_visible(filter_idx, &text_filter, flat);
                cursor_pos = 0;
                viewport_top = 0;
            }
            // Enter / Right: open detail panel for the current item.
            // If no detail provider was supplied, fall back to the
            // old behaviour (confirm-and-submit) so non-picker call
            // sites still work.
            KeyCode::Enter | KeyCode::Right => match &detail {
                Some(provider_arc) => {
                    let Some(oi) = orig_idx(cursor_pos) else {
                        continue;
                    };
                    detail_for = Some(oi);
                    detail_scroll = 0;
                    // Always go through the bg-thread + grace path.
                    // The old size-based heuristic (>10 GiB on SSD)
                    // missed targets like /tmp and /var/tmp — they're
                    // small in bytes but contain many subdirectories
                    // that each cost a sized walk, so the synchronous
                    // path froze the UI for several seconds. The
                    // grace period inside `compute_detail_with_spinner`
                    // keeps small targets flicker-free.
                    detail_cache = compute_detail_with_spinner(&mut out, provider_arc, oi)?;
                    // Snap the detail-view cursor to the first
                    // selectable row so Space immediately does
                    // something useful when the user reaches a
                    // detail dialog that has selectable rows.
                    detail_cursor = detail_cache.lines.iter().position(|l| l.target.is_some()).unwrap_or(0);
                }
                None => {
                    break Some(MultiSelectResult {
                        selected: selected.clone(),
                        extra: partial_picks.iter().map(|(p, s)| (p.clone(), *s)).collect(),
                    });
                }
            },
            // New explicit "confirm" key. Distinct from Enter so users
            // can browse details without committing.
            KeyCode::Char('x') => {
                break Some(MultiSelectResult {
                    selected: selected.clone(),
                    extra: partial_picks.iter().map(|(p, s)| (p.clone(), *s)).collect(),
                });
            }
            // Left arrow joins q/Esc as "back out of this picker"
            // (returns None — caller treats as "nothing picked").
            KeyCode::Char('q') | KeyCode::Esc | KeyCode::Left => break None,
            KeyCode::Char('h' | '?') => {
                return_cursor_to = cursor_pos;
                show_help = true;
            }
            // Uppercase H toggles humor for the current session. The
            // toggle message itself is allowed to be a little funny on
            // the way out (deadpan irony is the right send-off).
            KeyCode::Char('H') => {
                let now_on = spacebooster_core::humor::toggle();
                status_flash = Some(spacebooster_core::humor::toggle_message(now_on).to_string());
            }
            // Undocumented: capybara appreciation modal. Not in `?`
            // help. The world doesn't *need* to know.
            KeyCode::Char('C') => {
                return_cursor_to = cursor_pos;
                show_capybara = true;
            }
            // Including `KeyCode::Null`: a resize, which just redraws.
            _ => {}
        }
    };

    // Leave the terminal clean before returning to normal output.
    queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
    out.flush()?;
    Ok(result)
}

/// Whether the item at visible position `k` gets a header line: the first one on screen, and
/// each one whose section differs from the one above it.
fn starts_section(groups: &[String], visible: &[usize], top: usize, k: usize) -> bool {
    k == top || k == 0 || groups[visible[k]] != groups[visible[k - 1]]
}

/// Lines from visible position `top` through `last`, header lines included.
fn lines_for(groups: &[String], visible: &[usize], top: usize, last: usize) -> usize {
    (top..=last).map(|k| 1 + usize::from(starts_section(groups, visible, top, k))).sum()
}

#[allow(clippy::too_many_arguments)] // render needs the full picker state
fn render_picker(
    out: &mut impl Write,
    prompt: &str,
    items: &[String],
    selected: &[bool],
    // Parallel to `selected`. `true` when the user has marked
    // sub-paths inside this item's detail dialog but the item
    // itself isn't wholesale-ticked. Empty slice = "no partial
    // info available."
    has_partial: &[bool],
    visible: &[usize],
    cursor_pos: usize,
    viewport_top: usize,
    max_visible: usize,
    cols: usize,
    filter_label: Option<&str>,
    status_flash: Option<&str>,
    sizes: Option<&[u64]>,
    groups: Option<&[String]>,
    free: Option<&[u64]>,
) -> std::io::Result<()> {
    let total = items.len();
    let n_visible = visible.len();
    let n_selected_visible = visible.iter().filter(|&&i| selected[i]).count();
    let viewport_end = (viewport_top + max_visible).min(n_visible);
    let mut lines_left = max_visible;

    // Header
    let header = match filter_label {
        Some(label) => format!("{prompt}  ·  {label}"),
        None => prompt.to_string(),
    };
    queue!(out, Print(header.bright_cyan().bold().to_string()))?;
    queue!(out, cursor::MoveToNextLine(1))?;
    let hint = if groups.is_some() || free.is_some() {
        "⟨space⟩ toggle  ⟨→⟩ / ⟨enter⟩ details  ⟨x⟩ confirm  ⟨a⟩ all  ⟨n⟩ none  \
         ⟨/⟩ find  ⟨f⟩ risk  ⟨v⟩ view  ⟨h⟩ help  ⟨←⟩ / ⟨q⟩ quit"
    } else {
        "⟨space⟩ toggle  ⟨→⟩ / ⟨enter⟩ details  ⟨x⟩ confirm  ⟨a⟩ all  ⟨n⟩ none  \
         ⟨/⟩ find  ⟨f⟩ risk  ⟨h⟩ help  ⟨←⟩ / ⟨q⟩ quit"
    };
    queue!(out, Print(hint.bright_black().to_string()))?;
    queue!(out, cursor::MoveToNextLine(1))?;

    // Items
    for (k, &i) in visible.iter().enumerate().take(viewport_end).skip(viewport_top) {
        if let Some(g) = groups
            && starts_section(g, visible, viewport_top, k)
        {
            if lines_left < 2 {
                break;
            }
            let header = format!("▌ {}", g[i]);
            let header = console::truncate_str(&header, cols.saturating_sub(1), "…").to_string();
            queue!(out, Print(header.bright_magenta().bold().to_string()))?;
            queue!(out, cursor::MoveToNextLine(1))?;
            lines_left -= 1;
        }
        if lines_left == 0 {
            break;
        }
        lines_left -= 1;
        let active = k == cursor_pos;
        // Three-state checkbox:
        //   ✔  whole target ticked (will be cleaned)
        //   ◐  some sub-paths picked from the detail dialog (only
        //      those children get cleaned, not the whole target)
        //   ⬚  not picked at all
        let partial = has_partial.get(i).copied().unwrap_or(false);
        let checkbox = if selected[i] {
            "✔"
        } else if partial {
            "◐"
        } else {
            "⬚"
        };

        if active {
            // Strip ANSI from item text so the background highlight covers the
            // whole row uniformly. owo_colors emits `\e[0m` after each coloured
            // segment, which would reset our background otherwise.
            let plain = console::strip_ansi_codes(&items[i]);
            let line = format!("▶ {checkbox} {plain}");
            let truncated = console::truncate_str(&line, cols.saturating_sub(1), "…");
            let vis_w = console::measure_text_width(&truncated);
            let pad = " ".repeat(cols.saturating_sub(vis_w).saturating_sub(1));
            let padded = format!("{truncated}{pad}");
            queue!(out, Print(crate::theme::palette_highlight(&padded)))?;
        } else {
            let line = format!("  {} {}", checkbox, items[i]);
            let truncated = console::truncate_str(&line, cols.saturating_sub(1), "…");
            queue!(out, Print(truncated.to_string()))?;
        }
        queue!(out, cursor::MoveToNextLine(1))?;
    }

    // Footer status — fixed at the line below the items.
    let scroll = if n_visible > max_visible {
        format!(" · scroll {}/{}", cursor_pos + 1, n_visible)
    } else {
        String::new()
    };
    let hidden_note =
        if n_visible < total { format!(" · {} hidden by filter", total - n_visible) } else { String::new() };
    if let Some(flash) = status_flash {
        // Transient status (e.g. humor toggled). Show it where the
        // footer would normally be — it replaces, not stacks.
        queue!(out, Print(flash.bright_magenta().bold().to_string()))?;
    } else {
        // Size totals when the caller passed them. We sum what's
        // visible (so the filter affects the displayed total) and
        // what's selected (always within visible — hidden items
        // are still in `selected` but they don't count toward the
        // displayed selected total either).
        let sizes_block = if let Some(sz) = sizes {
            let visible_total: u64 = visible.iter().map(|&i| sz.get(i).copied().unwrap_or(0)).sum();
            let selected_total: u64 =
                visible.iter().filter(|&&i| selected[i]).map(|&i| sz.get(i).copied().unwrap_or(0)).sum();
            let to_free = free.map_or_else(String::new, |f| {
                let b: u64 = visible.iter().map(|&i| f.get(i).copied().unwrap_or(0)).sum();
                format!(" ({} to free)", humansize::format_size(b, humansize::DECIMAL))
            });
            format!(
                "  ·  {} visible{}  ·  {} selected",
                humansize::format_size(visible_total, humansize::DECIMAL),
                to_free,
                humansize::format_size(selected_total, humansize::DECIMAL),
            )
        } else {
            String::new()
        };
        let footer = format!(
            "  [{} / {}]{}  ·  {} selected{}{}",
            cursor_pos + 1,
            n_visible,
            scroll,
            n_selected_visible,
            hidden_note,
            sizes_block,
        );
        // bright_yellow on a white terminal is illegible — route
        // through the palette helper which falls back to plain yellow
        // on light backgrounds.
        queue!(out, Print(crate::theme::palette_warn(&footer)))?;
    }

    Ok(())
}

/// Capybara art, side profile, facing right. Nine lines, ~50 chars
/// wide. Capybaras are loaf-shaped — no neck — so head and body share
/// the top contour. Key features that distinguish a capybara from a
/// generic furry blob:
///   - tiny rounded ear on top of the head
///   - blunt squared-off snout sitting flush with the head front
///   - long flat back / chunky barrel body
///   - four stubby legs, all the same height
///
/// Two eye states (open `•` / blinking `-`) so the dance loop can
/// animate.
fn capybara_art(_eyes_open: bool) -> [String; 10] {
    // Hand-crafted Braille-dot art (user-supplied). Each glyph in the
    // U+2800 block encodes a 2×4 dot pattern, so the rendered figure
    // has roughly 4× the resolution of a plain-ASCII version at the
    // same character count. Blinking is a no-op here — toggling the
    // eye would mean swapping out a specific dot in the head pattern
    // and the loss of fidelity isn't worth the wink.
    [
        "⠀⠀⢀⣀⠤⠿⢤⢖⡆⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀".to_string(),
        "⡔⢩⠂⠀⠒⠗⠈⠀⠉⠢⠄⣀⠠⠤⠄⠒⢖⡒⢒⠂⠤⢄⠀⠀⠀⠀".to_string(),
        "⠇⠤⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠈⠀⠀⠈⠀⠈⠈⡨⢀⠡⡪⠢⡀⠀".to_string(),
        "⠈⠒⠀⠤⠤⣄⡆⡂⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠢⠀⢕⠱⠀".to_string(),
        "⠀⠀⠀⠀⠀⠈⢳⣐⡐⠐⡀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠈⠀⠁⠇".to_string(),
        "⠀⠀⠀⠀⠀⠀⠀⠑⢤⢁⠀⠆⠀⠀⠀⠀⠀⢀⢰⠀⠀⠀⡀⢄⡜⠀".to_string(),
        "⠀⠀⠀⠀⠀⠀⠀⠀⠘⡦⠄⡷⠢⠤⠤⠤⠤⢬⢈⡇⢠⣈⣰⠎⠀⠀".to_string(),
        "⠀⠀⠀⠀⠀⠀⠀⠀⠀⣃⢸⡇⠀⠀⠀⠀⠀⠈⢪⢀⣺⡅⢈⠆⠀⠀".to_string(),
        "⠀⠀⠀⠀⠀⠀⠀⠶⡿⠤⠚⠁⠀⠀⠀⢀⣠⡤⢺⣥⠟⢡⠃⠀⠀⠀".to_string(),
        "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠉⠉⠀⠀⠀⠀⠀⠀⠀⠀".to_string(),
    ]
}

/// Run the dancing-capybara modal. Polls keys with a short timeout
/// so the art can animate (sway + blink + cycling disco palette) and
/// returns as soon as the user presses *anything*. Caps total
/// animation time at 30 s so a stuck terminal can't trap the user.
/// Run the detail provider on a background thread and animate a
/// spinner on the current thread until it returns.
///
/// A short grace period (~120 ms) suppresses the spinner for targets
/// that finish almost immediately — without it, fast targets caused
/// a perceptible flash through the centered spinner before showing
/// the detail. Targets that take longer (notably `/tmp` and
/// `/var/tmp`, where many small subdirectories each cost a sized
/// walk) cross the grace period and get the spinner.
///
/// The worker thread always runs to completion — we don't allow the
/// user to abandon it via Esc/q, because joining is cheap and a
/// stale result on the next Enter would be confusing.
fn compute_detail_with_spinner<F>(
    out: &mut impl Write,
    provider: &Arc<F>,
    oi: usize,
) -> std::io::Result<DetailContent>
where
    F: Fn(usize) -> DetailContent + Send + Sync + 'static,
{
    // Compute didn't finish in time → show the centered spinner
    // until the thread returns.
    const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    use std::time::{Duration, Instant};

    let provider_c = provider.clone();
    let handle = std::thread::spawn(move || provider_c(oi));

    // Grace window: poll the thread for ~120 ms before drawing
    // anything. If the compute finishes inside this window, return
    // straight away — the picker's main loop will render the detail
    // view on its next iteration and the user perceives the
    // transition as instantaneous.
    let grace = Duration::from_millis(120);
    let grace_deadline = Instant::now() + grace;
    while Instant::now() < grace_deadline {
        if handle.is_finished() {
            return Ok(handle.join().ok().unwrap_or_else(|| {
                DetailContent::from_lines(vec![DetailLine::info("(detail computation failed)")])
            }));
        }
        // 15 ms granularity is fine — finer polling burns CPU for
        // no perceptible gain, since the picker only redraws when
        // we return.
        std::thread::sleep(Duration::from_millis(15));
    }

    let started = Instant::now();
    let mut frame: usize = 0;
    loop {
        let (cols_u16, rows_u16) = terminal::size().unwrap_or((80, 24));
        let cols = cols_u16 as usize;
        let rows = rows_u16 as usize;

        queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;

        let glyph = SPINNER[frame % SPINNER.len()];
        let line1 = format!("{glyph}  Loading details…");
        let elapsed_s = started.elapsed().as_secs();
        let line2 = format!("({elapsed_s}s elapsed — sizing children)");
        // Vertically centre, leaving a blank line between the spinner
        // and the dim subtitle.
        let mid = u16::try_from(rows.saturating_sub(2) / 2).unwrap_or(u16::MAX);
        let pad1 = " ".repeat(cols.saturating_sub(console::measure_text_width(&line1)) / 2);
        let pad2 = " ".repeat(cols.saturating_sub(console::measure_text_width(&line2)) / 2);
        queue!(out, cursor::MoveTo(0, mid))?;
        queue!(out, Print(format!("{}{}", pad1, line1.bright_cyan().bold())))?;
        queue!(out, cursor::MoveTo(0, mid.saturating_add(2)))?;
        queue!(out, Print(format!("{}{}", pad2, line2.bright_black())))?;
        out.flush()?;

        // Poll for events with an 80ms budget so the spinner can
        // animate. Drain any keypresses so they don't queue up and
        // surprise the user when the result arrives.
        if event::poll(Duration::from_millis(80))? {
            let _ = event::read();
        }
        frame = frame.wrapping_add(1);

        if handle.is_finished() {
            return Ok(handle.join().ok().unwrap_or_else(|| {
                DetailContent::from_lines(vec![DetailLine::info("(detail computation failed)")])
            }));
        }
    }
}

fn run_capybara_dance(out: &mut impl Write) -> std::io::Result<()> {
    use std::time::{Duration, Instant};

    // Rotating disco palette — each frame picks a different colour
    // for the surrounding "lights" frame.
    const PALETTE: [(u8, u8, u8); 6] = [
        (255, 0, 96),  // hot pink
        (255, 165, 0), // orange
        (255, 255, 0), // yellow
        (0, 255, 128), // mint
        (0, 196, 255), // cyan
        (200, 0, 255), // magenta
    ];

    let started = Instant::now();
    let mut frame: usize = 0;
    let deadline = started + Duration::from_secs(30);

    loop {
        // Check for any keypress within the frame budget. ~80 ms /
        // frame = ~12 fps, slow enough to be legible.
        if event::poll(Duration::from_millis(80))?
            && let Event::Key(KeyEvent { kind: KeyEventKind::Press, .. }) = event::read()?
        {
            return Ok(());
        }
        // Non-key event (resize etc.) — keep dancing.
        if Instant::now() > deadline {
            return Ok(());
        }

        // Sway phase: sin-ish triangle wave so the bara slides left
        // and right by up to 4 columns.
        let sway_phase = frame % 16;
        let sway = match sway_phase {
            0..=3 => i32::try_from(sway_phase).unwrap_or(i32::MAX),
            4..=7 => 7 - i32::try_from(sway_phase).unwrap_or(i32::MAX),
            8..=11 => -i32::try_from(sway_phase - 8).unwrap_or(i32::MAX),
            _ => -(15 - i32::try_from(sway_phase).unwrap_or(i32::MAX)),
        };
        let pad = " ".repeat(usize::try_from(sway + 4).unwrap_or(0).clamp(0, 8));

        // Blink every ~14 frames.
        let eyes_open = !frame.is_multiple_of(14);
        let art = capybara_art(eyes_open);

        // Disco frame characters that border the modal.
        let glyph = match frame % 4 {
            0 => '✺',
            1 => '✦',
            2 => '✧',
            _ => '✶',
        };
        let colour = PALETTE[frame % PALETTE.len()];
        let bar_char: String = std::iter::repeat_n(glyph, 58).collect();
        let bar_colored = if color_enabled() {
            bar_char.truecolor(colour.0, colour.1, colour.2).to_string()
        } else {
            bar_char
        };

        queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
        queue!(out, cursor::MoveToNextLine(1))?;
        queue!(out, Print(format!("    {bar_colored}")))?;
        queue!(out, cursor::MoveToNextLine(2))?;

        // Title above the bara.
        let title = "         Spacebooster loves capybaras";
        let title_col =
            if color_enabled() { title.bright_white().bold().to_string() } else { title.to_string() };
        queue!(out, Print(title_col))?;
        queue!(out, cursor::MoveToNextLine(2))?;

        // Draw the art, each line offset by `pad` for the sway.
        for line in &art {
            let body = if color_enabled() {
                format!("{pad}{line}").bright_yellow().to_string()
            } else {
                format!("{pad}{line}")
            };
            queue!(out, Print(body))?;
            queue!(out, cursor::MoveToNextLine(1))?;
        }
        queue!(out, cursor::MoveToNextLine(1))?;

        // Tagline + dismiss hint.
        let tag = "      \"It's nice to share a bath with a friend.\" — every capybara, daily";
        let tag_col = if color_enabled() { tag.bright_black().italic().to_string() } else { tag.to_string() };
        queue!(out, Print(tag_col))?;
        queue!(out, cursor::MoveToNextLine(2))?;
        queue!(out, Print(format!("    {bar_colored}")))?;
        queue!(out, cursor::MoveToNextLine(2))?;
        let hint = "                  press any key to continue";
        let hint_col = if color_enabled() { hint.bright_black().to_string() } else { hint.to_string() };
        queue!(out, Print(hint_col))?;
        out.flush()?;

        frame = frame.wrapping_add(1);
    }
}

/// Helper used by the dance loop to consult the same `NO_COLOR` / humor
/// switches the rest of the theme uses. Centralising the predicate here
/// keeps the dance from depending on the full `theme` module.
fn color_enabled() -> bool {
    crate::theme::color_enabled()
}

/// Legacy static render kept around in case any caller picks this
/// branch without the animation loop. The live picker uses
/// `run_capybara_dance` instead.
#[allow(dead_code)]
fn render_capybara(out: &mut impl Write, _cols: usize, _rows: usize) -> std::io::Result<()> {
    for line in capybara_art(true) {
        queue!(out, Print(line.bright_yellow().to_string()))?;
        queue!(out, cursor::MoveToNextLine(1))?;
    }
    Ok(())
}

/// Format the filter-status string shown in the header. `cap` is the
/// max risk currently allowed (None = no filter).
fn filter_label_for(
    cap: Option<spacebooster_core::models::RiskLevel>,
    total: usize,
    visible: usize,
) -> String {
    use spacebooster_core::models::RiskLevel;
    let label = match cap {
        // ≤ Danger = all
        None | Some(RiskLevel::Danger) => "filter: ALL risks".to_string(),
        Some(RiskLevel::Safe) => "filter: SAFE only".to_string(),
        Some(RiskLevel::Low) => "filter: ≤ LOW".to_string(),
        Some(RiskLevel::Moderate) => "filter: ≤ MODERATE".to_string(),
        Some(RiskLevel::High) => "filter: ≤ HIGH".to_string(),
    };
    let _ = total;
    let _ = visible;
    label
}

fn render_help(out: &mut impl Write) -> std::io::Result<()> {
    let lines: [String; 19] = [
        String::new(),
        "  Spacebooster · key bindings".bright_cyan().bold().to_string(),
        String::new(),
        "  ↑ ↓        / k j       move cursor".to_string(),
        "  PgUp PgDn              page up / down".to_string(),
        "  Home End   / g G       first / last item".to_string(),
        "  Space                  toggle current item".to_string(),
        "  → / Enter              open detail panel for the current item".to_string(),
        "  ← / q / Esc            close detail / back out of the picker".to_string(),
        "  a                      toggle select all / deselect all (within filter)".to_string(),
        "  n                      deselect all (explicit, within filter)".to_string(),
        "  f                      cycle risk filter (all → ≤High → ≤Mod → ≤Low → Safe)".to_string(),
        "  /                      filter by typed substring (Enter commits, Esc clears)".to_string(),
        "  v                      view: by goal (as in the app) ⇄ biggest first".to_string(),
        "  x                      confirm and proceed with selection".to_string(),
        "  Ctrl-C                 cancel everything immediately".to_string(),
        "  h   ?                  show this help".to_string(),
        String::new(),
        "  press any key to return".bright_black().to_string(),
    ];
    for line in &lines {
        queue!(out, Print(line.clone()))?;
        queue!(out, cursor::MoveToNextLine(1))?;
    }
    Ok(())
}

/// Render the per-item detail panel.
///
/// Each `DetailLine` either carries plain metadata (`target = None`)
/// or names a selectable sub-path (`target = Some((path, size))`).
/// Selectable rows render with a checkbox (✔/⬚) and the `cursor`
/// row is highlighted; static rows render unchanged. Picks are
/// read from `picks` keyed by path.
#[allow(clippy::too_many_arguments)]
fn render_detail(
    out: &mut impl Write,
    content: &DetailContent,
    scroll: usize,
    cursor: usize,
    picks: &std::collections::HashMap<std::path::PathBuf, u64>,
    cols: usize,
    rows: usize,
) -> std::io::Result<()> {
    // Header — adapts hint to whether the dialog has selectable rows.
    let any_selectable = content.lines.iter().any(|l| l.target.is_some());
    let hint = if any_selectable {
        "Detail · ⟨↑ ↓⟩ move  ⟨space⟩ pick  ⟨←⟩ / ⟨esc⟩ / ⟨enter⟩ back"
    } else {
        "Detail · ⟨←⟩ / ⟨esc⟩ / ⟨enter⟩ back · ⟨↑ ↓⟩ scroll"
    };
    queue!(out, Print(hint.bright_cyan().bold().to_string()))?;
    queue!(out, cursor::MoveToNextLine(2))?;

    let body_rows = rows.saturating_sub(3);
    let start = scroll.min(content.lines.len().saturating_sub(1));
    let end = (start + body_rows).min(content.lines.len());
    for (idx, line) in content.lines[start..end].iter().enumerate() {
        let absolute_idx = start + idx;
        let body = match &line.target {
            Some((path, _)) => {
                let mark = if picks.contains_key(path) { "✔" } else { "⬚" };
                let arrow = if absolute_idx == cursor { "▶" } else { " " };
                format!("{} {} {}", arrow, mark, line.text)
            }
            None => format!("    {}", line.text),
        };
        let truncated = console::truncate_str(&body, cols.saturating_sub(1), "…");
        let printed = if line.target.is_some() && absolute_idx == cursor {
            let plain = console::strip_ansi_codes(&truncated);
            let vis_w = console::measure_text_width(&plain);
            let pad = " ".repeat(cols.saturating_sub(vis_w).saturating_sub(1));
            crate::theme::palette_highlight(&format!("{plain}{pad}"))
        } else {
            truncated.to_string()
        };
        queue!(out, Print(printed))?;
        queue!(out, cursor::MoveToNextLine(1))?;
    }
    Ok(())
}

/// RAII guard: enables raw mode + hides cursor on creation, restores both
/// on drop (including panic paths). When `alt` is true the guard also
/// switches to the terminal's alternate screen buffer — that's the
/// idiomatic way to run a "modal" full-screen picker without wiping
/// the user's scrollback. On drop, leaving the alt screen restores
/// the main screen byte-for-byte (and the cursor returns to where it
/// was when we entered).
struct RawGuard {
    alt: bool,
}
impl RawGuard {
    /// Non-alt-screen variant — used by the inline picker which is
    /// supposed to draw on top of the main screen.
    fn enter() -> std::io::Result<Self> {
        Self::enter_with(false)
    }
    /// Alt-screen variant — used by full-screen pickers (multi-select,
    /// browse-quarantine) so they don't wipe the scan summary above.
    fn enter_alt() -> std::io::Result<Self> {
        Self::enter_with(true)
    }
    fn enter_with(alt: bool) -> std::io::Result<Self> {
        terminal::enable_raw_mode()?;
        if alt {
            execute!(stdout(), terminal::EnterAlternateScreen)?;
        }
        execute!(stdout(), cursor::Hide)?;
        Ok(Self { alt })
    }
}
impl Drop for RawGuard {
    fn drop(&mut self) {
        let _ = execute!(stdout(), cursor::Show);
        if self.alt {
            let _ = execute!(stdout(), terminal::LeaveAlternateScreen);
        }
        let _ = terminal::disable_raw_mode();
    }
}

/// One entry in the explorer: an absolute path, its size in bytes,
/// and an optional annotation (only ever present on the top-level
/// big-folder entries — descendants don't carry notes).
#[derive(Debug, Clone)]
pub(crate) struct ExplorerEntry {
    pub path: std::path::PathBuf,
    pub size: u64,
    pub note: Option<String>,
}

/// One row in the multi-select picker's detail panel. Most rows are
/// static metadata (name, risk, description, …) and render with
/// `target = None`. Rows representing a child path of the detail
/// view's parent target — e.g. "Top 10 inside <dir>" — get
/// `target = Some((path, size))` so the user can tick individual
/// sub-paths in the detail dialog without committing to the
/// whole-target cleanup.
#[derive(Debug, Clone)]
pub(crate) struct DetailLine {
    pub text: String,
    pub target: Option<(std::path::PathBuf, u64)>,
}

impl DetailLine {
    /// Convenience for static metadata rows.
    pub(crate) fn info(text: impl Into<String>) -> Self {
        Self { text: text.into(), target: None }
    }
    /// Convenience for selectable child-path rows.
    pub(crate) fn selectable(text: impl Into<String>, path: std::path::PathBuf, size: u64) -> Self {
        Self { text: text.into(), target: Some((path, size)) }
    }
}

/// Output of a detail-provider call. Holds the line list the detail
/// panel will render. Wrapped in a struct so future extensions
/// (header, footer, hints) can land without breaking callers.
#[derive(Debug, Clone, Default)]
pub(crate) struct DetailContent {
    pub lines: Vec<DetailLine>,
}

impl DetailContent {
    pub(crate) fn from_lines(lines: Vec<DetailLine>) -> Self {
        Self { lines }
    }
}

/// Result of [`pick_with_detail`]: the whole-target ticks the user
/// made in the main list, plus any sub-paths they marked inside the
/// detail dialog. Callers route each list to the appropriate
/// downstream action — typically the catalogue cleanup for whole
/// targets and synthetic `ScanTarget`s built from the sub-paths.
/// The app's board around the picker's items (see [`pick_with_detail`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct Board {
    /// Each item's goal header ("Developer · Package caches · 51.2 GB · …").
    pub(crate) groups: Vec<String>,
    /// What each item counts toward "to free".
    pub(crate) free: Vec<u64>,
    /// Each item's line in the biggest-first view, its goal in brackets.
    pub(crate) flat_items: Vec<String>,
    /// Open in the biggest-first view.
    pub(crate) flat: bool,
}

/// The view the last board picker was left in (`v`), for the caller to remember.
pub(crate) static LAST_FLAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sort a list of item indices biggest first when `flat`.
trait TapFlat {
    fn tap_flat(self, flat: bool, sizes: Option<&[u64]>) -> Self;
}

impl TapFlat for Vec<usize> {
    fn tap_flat(mut self, flat: bool, sizes: Option<&[u64]>) -> Self {
        if flat && let Some(sz) = sizes {
            self.sort_by_key(|&i| std::cmp::Reverse(sz.get(i).copied().unwrap_or(0)));
        }
        self
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct MultiSelectResult {
    pub selected: Vec<bool>,
    /// Sub-paths the user marked inside the detail dialog. Paired
    /// with the size shown there so the caller can build synthetic
    /// `ScanTarget`s without re-walking.
    pub extra: Vec<(std::path::PathBuf, u64)>,
}

/// Tree-grouped multi-select picker. Items are clustered into named
/// groups (one per index in `groups`, parallel to `items`); group
/// headers can collapse / expand to hide their items.
///
/// Intentionally narrower in scope than `pick_with_detail`: no detail
/// panel, no text filter, no risk-cycle filter. The grouped view's
/// value is the visual triage by category, not the per-item exploration
/// — for that the user can re-run without `--group`.
///
/// Keys
///   ↑/↓ / k/j          move cursor (skips over collapsed-group items)
///   Space              toggle current row — picks an item or
///                      collapses/expands a header
///   a                  on header: select all in this group (or
///                      deselect if everything in it is on).
///                      on item: toggle every currently-visible item.
///   n                  deselect everything
///   x / Enter          confirm and return picks
///   q / Esc            cancel (returns None)
#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn pick_grouped(
    items: &[String],
    groups: &[String],
    defaults: &[bool],
    sizes: &[u64],
    prompt: &str,
) -> std::io::Result<Option<MultiSelectResult>> {
    #[derive(Clone, Copy)]
    enum Row {
        Header(usize), // index into group_order
        Item(usize),   // original item index
    }
    use std::collections::BTreeMap;
    let n = items.len();
    if n == 0 {
        return Ok(Some(MultiSelectResult::default()));
    }
    let mut selected: Vec<bool> = defaults.to_vec();
    selected.resize(n, false);

    // Group items in their original order under their group label.
    // BTreeMap so headers come out in a stable alphabetical order —
    // catalogue categories have meaningful labels already, so this
    // reads well to the user.
    let mut by_group: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, g) in groups.iter().enumerate() {
        by_group.entry(g.clone()).or_default().push(i);
    }
    // Group order: by total size descending so the biggest opportunity
    // sits at the top — even within a "tree" view, the user is here
    // for the bytes.
    let mut group_order: Vec<String> = by_group.keys().cloned().collect();
    group_order.sort_by_key(|g| std::cmp::Reverse(by_group[g].iter().map(|&i| sizes[i]).sum::<u64>()));

    // Per-group collapse state. Default: expanded — the user opened
    // the grouped view to *see* what's in each, so hiding by
    // default would defeat the purpose.
    let mut collapsed: BTreeMap<String, bool> = group_order.iter().map(|g| (g.clone(), false)).collect();

    let build_rows = |collapsed: &BTreeMap<String, bool>| -> Vec<Row> {
        let mut rows = Vec::new();
        for (gi, gname) in group_order.iter().enumerate() {
            rows.push(Row::Header(gi));
            if !collapsed.get(gname).copied().unwrap_or(false) {
                for &i in &by_group[gname] {
                    rows.push(Row::Item(i));
                }
            }
        }
        rows
    };

    let mut rows = build_rows(&collapsed);
    let mut cursor_pos: usize = 0;
    let mut viewport_top: usize = 0;

    let _guard = RawGuard::enter_alt()?;
    let mut out = stdout().lock();

    let result = loop {
        let (cols, term_rows) = terminal::size().unwrap_or((80, 24));
        let cols = cols as usize;
        let term_rows = term_rows as usize;
        let max_visible = term_rows.saturating_sub(4).max(3);

        if cursor_pos >= rows.len() {
            cursor_pos = rows.len().saturating_sub(1);
        }
        if cursor_pos < viewport_top {
            viewport_top = cursor_pos;
        }
        if cursor_pos >= viewport_top + max_visible {
            viewport_top = cursor_pos + 1 - max_visible;
        }

        queue!(out, crossterm::terminal::BeginSynchronizedUpdate)?;
        queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;

        // Header.
        let n_picked = selected.iter().filter(|&&b| b).count();
        let picked_bytes: u64 = (0..n).filter(|&i| selected[i]).map(|i| sizes[i]).sum();
        queue!(
            out,
            Print(format!(
                "{}  ({} group(s), {} item(s))\r\n",
                prompt.bright_white().bold(),
                group_order.len(),
                n
            ))
        )?;
        queue!(
            out,
            Print(format!(
                "  {}  ·  {}  ·  {}\r\n",
                "Space pick/collapse · a all-in-group · n none".bright_black(),
                "x confirm".bright_black(),
                format!("{} picked · {}", n_picked, crate::theme::human_bytes(picked_bytes)).bright_cyan()
            ))
        )?;

        // Body.
        let end = (viewport_top + max_visible).min(rows.len());
        for (i, row) in rows[viewport_top..end].iter().enumerate() {
            let row_idx = viewport_top + i;
            let is_cursor = row_idx == cursor_pos;
            let prefix = if is_cursor { "▶ " } else { "  " };
            let line = match row {
                Row::Header(gi) => {
                    let gname = &group_order[*gi];
                    let members = &by_group[gname];
                    let total: u64 = members.iter().map(|&j| sizes[j]).sum();
                    let picked_in = members.iter().filter(|&&j| selected[j]).count();
                    let arrow = if collapsed[gname] { "▸" } else { "▾" };
                    format!(
                        "{}{} {} ({} item(s) · {} · {} picked)",
                        prefix,
                        arrow.bright_cyan(),
                        gname.bright_white().bold(),
                        members.len(),
                        crate::theme::human_bytes(total),
                        picked_in
                    )
                }
                Row::Item(idx) => {
                    let mark = if selected[*idx] { "[x]" } else { "[ ]" };
                    let body = format!("    {} {}", mark, items[*idx]);
                    if is_cursor { body.on_bright_black().to_string() } else { body }
                }
            };
            // Truncate to terminal width so wrapped lines don't break
            // the cursor / viewport math.
            let truncated: String = line.chars().take(cols).collect();
            queue!(out, Print(format!("{truncated}\r\n")))?;
        }
        queue!(out, crossterm::terminal::EndSynchronizedUpdate)?;
        out.flush()?;

        let key = loop {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => break k,
                Event::Resize(_, _) => break KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                _ => {}
            }
        };
        let KeyEvent { code, modifiers, .. } = key;
        if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            break None;
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                cursor_pos = cursor_pos.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                cursor_pos = (cursor_pos + 1).min(rows.len().saturating_sub(1));
            }
            KeyCode::PageUp => cursor_pos = cursor_pos.saturating_sub(max_visible),
            KeyCode::PageDown => {
                cursor_pos = (cursor_pos + max_visible).min(rows.len().saturating_sub(1));
            }
            KeyCode::Char(' ') => {
                if let Some(row) = rows.get(cursor_pos).copied() {
                    match row {
                        Row::Header(gi) => {
                            let gname = group_order[gi].clone();
                            let cur = collapsed.get(&gname).copied().unwrap_or(false);
                            collapsed.insert(gname, !cur);
                            rows = build_rows(&collapsed);
                            // Keep the cursor on the same header row.
                            cursor_pos = rows
                                .iter()
                                .position(|r| matches!(r, Row::Header(j) if *j == gi))
                                .unwrap_or(0);
                        }
                        Row::Item(idx) => selected[idx] = !selected[idx],
                    }
                }
            }
            KeyCode::Char('a') => {
                if let Some(row) = rows.get(cursor_pos).copied() {
                    match row {
                        Row::Header(gi) => {
                            let gname = &group_order[gi];
                            let members = &by_group[gname];
                            let all_on = members.iter().all(|&i| selected[i]);
                            for &i in members {
                                selected[i] = !all_on;
                            }
                        }
                        Row::Item(_) => {
                            // Toggle every *visible* item (not items
                            // inside collapsed groups, which the user
                            // can't see — preserving the safety net
                            // the flat picker has).
                            let visible_items: Vec<usize> = rows
                                .iter()
                                .filter_map(|r| match r {
                                    Row::Item(i) => Some(*i),
                                    Row::Header(_) => None,
                                })
                                .collect();
                            let all_on = visible_items.iter().all(|&i| selected[i]);
                            for i in visible_items {
                                selected[i] = !all_on;
                            }
                        }
                    }
                }
            }
            KeyCode::Char('n') => selected.iter_mut().for_each(|b| *b = false),
            KeyCode::Enter | KeyCode::Char('x') => {
                break Some(MultiSelectResult { selected: selected.clone(), extra: Vec::new() });
            }
            KeyCode::Char('q') | KeyCode::Esc | KeyCode::Left => break None,
            // Including `KeyCode::Null`: a resize, which just redraws.
            _ => {}
        }
    };
    queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
    out.flush()?;
    Ok(result)
}

/// Run a child-sizing closure on a worker thread, showing a centered
/// "Loading…" spinner if it takes longer than a brief grace window.
/// Mirrors `compute_detail_with_spinner` — same UX rules — but for
/// the `Vec<ExplorerEntry>` shape the explorer's drill expects.
///
/// Fast directories (a handful of children, all small) finish well
/// inside the grace window and return before any pixel of spinner
/// hits the screen — the user perceives the drill as instant. Slow
/// directories (lots of subdirs, or unfortunate filesystems where
/// `read_dir` + stat is slow) cross the grace window and get the
/// spinner immediately.
///
/// The worker always runs to completion; we don't let the user
/// abandon it mid-flight. The thread join is cheap and a stale
/// half-computed list would be more confusing than a moment of wait.
fn drill_with_spinner<F>(
    out: &mut impl Write,
    sizer: &std::sync::Arc<F>,
    path: &std::path::Path,
) -> std::io::Result<Vec<ExplorerEntry>>
where
    F: Fn(&std::path::Path) -> Vec<ExplorerEntry> + Send + Sync + 'static,
{
    // Past the grace window — paint the spinner over the alt-
    // screen until the worker returns. We're already running on
    // the alt-screen buffer the explorer set up via `RawGuard`,
    // so this draws over the menu without disturbing the main
    // terminal buffer.
    const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    use std::time::{Duration, Instant};

    use crossterm::{
        cursor,
        event::{self},
        queue,
        style::Print,
        terminal::{self, Clear, ClearType},
    };

    let sizer_c = sizer.clone();
    let path_c = path.to_path_buf();
    let handle = std::thread::spawn(move || sizer_c(&path_c));

    // Grace window — same 120 ms as the detail view's grace. Fast
    // drills finish here and return without ever drawing the
    // spinner; the explorer redraws its next frame fresh.
    let grace = Duration::from_millis(120);
    let grace_deadline = Instant::now() + grace;
    while Instant::now() < grace_deadline {
        if handle.is_finished() {
            return Ok(handle.join().unwrap_or_default());
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let started = Instant::now();
    let mut frame: usize = 0;
    let leaf =
        path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().to_string());
    loop {
        let (cols_u16, rows_u16) = terminal::size().unwrap_or((80, 24));
        let cols = cols_u16 as usize;
        let rows = rows_u16 as usize;

        queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;

        let glyph = SPINNER[frame % SPINNER.len()];
        let line1 = format!("{glyph}  Sizing {leaf}…");
        let elapsed_s = started.elapsed().as_secs();
        let line2 = format!("({elapsed_s}s — ranking children by disk usage)");
        let mid = u16::try_from(rows.saturating_sub(2) / 2).unwrap_or(u16::MAX);
        let pad1 = " ".repeat(cols.saturating_sub(console::measure_text_width(&line1)) / 2);
        let pad2 = " ".repeat(cols.saturating_sub(console::measure_text_width(&line2)) / 2);
        queue!(out, cursor::MoveTo(0, mid))?;
        queue!(out, Print(format!("{}{}", pad1, line1.bright_cyan().bold())))?;
        queue!(out, cursor::MoveTo(0, mid.saturating_add(2)))?;
        queue!(out, Print(format!("{}{}", pad2, line2.bright_black())))?;
        out.flush()?;

        if event::poll(Duration::from_millis(80))? {
            // Drain key events while waiting so they don't queue
            // up and arrive surprising the user once we return.
            let _ = event::read();
        }
        frame = frame.wrapping_add(1);

        if handle.is_finished() {
            return Ok(handle.join().unwrap_or_default());
        }
    }
}

/// `ncdu`-style drill-down explorer.
///
/// `roots` is the top-level item list (typically the big-folders
/// ranking). The user navigates: Space toggles a mark on the
/// current row, Enter drills into a directory, Esc backs up one
/// level (or exits at the root), `x` confirms and returns every
/// marked path, `q` cancels and returns nothing.
///
/// `child_sizer` is called whenever the explorer descends into a
/// directory to produce its top children — callers pass
/// `report::biggest_children` here so we get consistent sizing
/// across the two flows.
#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn pick_explorer<F>(
    roots: Vec<ExplorerEntry>,
    child_sizer: F,
) -> std::io::Result<Vec<std::path::PathBuf>>
where
    F: Fn(&std::path::Path) -> Vec<ExplorerEntry> + Send + Sync + 'static,
{
    use std::{collections::HashMap, path::PathBuf};

    use crossterm::{
        cursor,
        event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
        queue,
        style::Print,
        terminal::{self, Clear, ClearType},
    };

    // Stack of navigation frames. Each frame has the directory we're
    // *inside* (None for the top level — the synthetic root showing
    // the big-folders list), the items at that level, and a cursor
    // position. Pushing descends, popping ascends.
    struct Frame {
        // None at the synthetic root, Some(path) inside a real
        // directory the user has drilled into.
        anchor: Option<PathBuf>,
        items: Vec<ExplorerEntry>,
        cursor: usize,
        viewport_top: usize,
    }

    /// The drill-down path: never empty, the synthetic root at the bottom.
    struct FrameStack {
        root: Frame,
        above: Vec<Frame>,
    }
    impl FrameStack {
        fn top(&self) -> &Frame {
            self.above.last().unwrap_or(&self.root)
        }
        fn top_mut(&mut self) -> &mut Frame {
            self.above.last_mut().unwrap_or(&mut self.root)
        }
        fn push(&mut self, frame: Frame) {
            self.above.push(frame);
        }
        fn len(&self) -> usize {
            1 + self.above.len()
        }
        fn pop(&mut self) {
            self.above.pop();
        }
    }

    let child_sizer = std::sync::Arc::new(child_sizer);

    if roots.is_empty() {
        return Ok(Vec::new());
    }

    let mut stack = FrameStack {
        root: Frame { anchor: None, items: roots, cursor: 0, viewport_top: 0 },
        above: Vec::new(),
    };
    // Track marked paths *and their byte sizes* so the footer can
    // report a running total like the multi-select picker does. We
    // record size at mark-time because the path may live in a
    // frame the user has already left — the multi-frame shape of
    // the explorer means a HashSet<PathBuf> would lose context.
    let mut marked: HashMap<PathBuf, u64> = HashMap::new();

    let _guard = RawGuard::enter_alt()?;
    let mut out = stdout().lock();

    let result = loop {
        // Render the current frame.
        let (cols_u16, rows_u16) = terminal::size().unwrap_or((80, 24));
        let cols = cols_u16 as usize;
        let rows = rows_u16 as usize;

        let header_lines = 3; // breadcrumb + key hint + blank
        let footer_lines = 2; // summary + key hint
        let max_visible = rows.saturating_sub(header_lines + footer_lines + 1).max(3);

        let frame = stack.top_mut();
        if frame.cursor >= frame.items.len() {
            frame.cursor = frame.items.len().saturating_sub(1);
        }
        if frame.cursor < frame.viewport_top {
            frame.viewport_top = frame.cursor;
        }
        if frame.cursor >= frame.viewport_top + max_visible {
            frame.viewport_top = frame.cursor + 1 - max_visible;
        }
        let viewport_end = (frame.viewport_top + max_visible).min(frame.items.len());

        // Synchronized update: prevents the explorer from flashing
        // on every cursor move. Modern terminals batch the writes
        // between Begin/End into a single repaint; older ones just
        // ignore the bracket commands.
        queue!(out, crossterm::terminal::BeginSynchronizedUpdate)?;
        queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;

        // Breadcrumb header.
        let crumb = if let Some(anchor) = &frame.anchor {
            format!("Explorer · {}", anchor.display())
        } else {
            "Explorer · Top big items".to_string()
        };
        queue!(out, Print(crumb.bright_cyan().bold().to_string()))?;
        queue!(out, cursor::MoveToNextLine(1))?;
        let hint = "⟨space⟩ toggle  ⟨→⟩ / ⟨enter⟩ drill  ⟨←⟩ / ⟨esc⟩ back  ⟨x⟩ confirm  ⟨q⟩ cancel";
        queue!(out, Print(hint.bright_black().to_string()))?;
        queue!(out, cursor::MoveToNextLine(2))?;

        // Item rows.
        let frame_items = &frame.items;
        let frame_cursor = frame.cursor;
        for (idx, item) in frame_items.iter().enumerate().take(viewport_end).skip(frame.viewport_top) {
            let active = idx == frame_cursor;
            let checked = marked.contains_key(&item.path);
            let leaf = item
                .path
                .file_name()
                .map_or_else(|| item.path.display().to_string(), |n| n.to_string_lossy().to_string());
            let mark = if checked { "✔" } else { "⬚" };
            let dir_hint = if item.path.is_dir() { "/" } else { "" };
            let size_s = humansize::format_size(item.size, humansize::DECIMAL);
            let note_s = match &item.note {
                Some(n) => format!("   · {n}"),
                None => String::new(),
            };
            let body = format!(
                "{} {} {:>10}  {}{}{}",
                if active { "▶" } else { " " },
                mark,
                size_s,
                leaf,
                dir_hint,
                note_s
            );
            let trimmed = console::truncate_str(&body, cols.saturating_sub(1), "…");
            let line = if active {
                let vis_w = console::measure_text_width(&trimmed);
                let pad = " ".repeat(cols.saturating_sub(vis_w).saturating_sub(1));
                crate::theme::palette_highlight(&format!("{trimmed}{pad}"))
            } else {
                trimmed.to_string()
            };
            queue!(out, Print(line))?;
            queue!(out, cursor::MoveToNextLine(1))?;
        }

        // Footer: visible total, marked-on-this-screen, marked-total
        // — all in bytes plus item counts. Mirrors the multi-select
        // picker's footer so the explorer feels like a sibling, not
        // a different UI.
        let visible_total: u64 = frame_items.iter().map(|i| i.size).sum();
        let here_count = frame_items.iter().filter(|i| marked.contains_key(&i.path)).count();
        let here_bytes: u64 = frame_items.iter().filter_map(|i| marked.get(&i.path).copied()).sum();
        let total_bytes: u64 = marked.values().sum();
        let footer = format!(
            "  [{} / {}]  ·  visible {}  ·  marked here {} / {}  ·  marked total {} / {}",
            frame_cursor + 1,
            frame_items.len(),
            humansize::format_size(visible_total, humansize::DECIMAL),
            here_count,
            humansize::format_size(here_bytes, humansize::DECIMAL),
            marked.len(),
            humansize::format_size(total_bytes, humansize::DECIMAL),
        );
        queue!(out, cursor::MoveToNextLine(0))?;
        queue!(out, Print(crate::theme::palette_warn(&footer)))?;
        queue!(out, crossterm::terminal::EndSynchronizedUpdate)?;
        out.flush()?;

        let key = loop {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => break k,
                Event::Resize(_, _) => break KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                _ => {}
            }
        };
        let KeyEvent { code, modifiers, .. } = key;
        if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            break Vec::new();
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                let f = stack.top_mut();
                f.cursor = f.cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let f = stack.top_mut();
                let max = f.items.len().saturating_sub(1);
                f.cursor = (f.cursor + 1).min(max);
            }
            KeyCode::PageUp => {
                let f = stack.top_mut();
                f.cursor = f.cursor.saturating_sub(max_visible);
            }
            KeyCode::PageDown => {
                let f = stack.top_mut();
                let max = f.items.len().saturating_sub(1);
                f.cursor = (f.cursor + max_visible).min(max);
            }
            KeyCode::Home | KeyCode::Char('g') => {
                let f = stack.top_mut();
                f.cursor = 0;
            }
            KeyCode::End | KeyCode::Char('G') => {
                let f = stack.top_mut();
                f.cursor = f.items.len().saturating_sub(1);
            }
            KeyCode::Char(' ') => {
                let f = stack.top();
                if let Some(item) = f.items.get(f.cursor) {
                    if marked.contains_key(&item.path) {
                        marked.remove(&item.path);
                    } else {
                        marked.insert(item.path.clone(), item.size);
                    }
                }
            }
            // Right arrow / Enter drill into a directory.
            KeyCode::Enter | KeyCode::Right => {
                let f = stack.top();
                let target = f.items.get(f.cursor).map(|i| (i.path.clone(), i.path.is_dir()));
                if let Some((path, is_dir)) = target
                    && is_dir
                {
                    // Sizing a directory's children can take
                    // several seconds — `report::biggest_children`
                    // recursively sizes each subdir with a
                    // 300 ms-per-child budget and a 5 s overall
                    // cap. Run it on a worker thread and show
                    // the centered "Loading…" spinner if it
                    // doesn't finish within a short grace
                    // window, so the explorer never freezes
                    // silently.
                    let children = drill_with_spinner(&mut out, &child_sizer, &path)?;
                    if !children.is_empty() {
                        stack.push(Frame { anchor: Some(path), items: children, cursor: 0, viewport_top: 0 });
                    }
                    // Empty dir / unreadable → no-op; redraw.
                }
            }
            // Left arrow / Esc / Backspace / 'u' pop one level, or
            // cancel out of the explorer at the top frame.
            KeyCode::Esc | KeyCode::Left | KeyCode::Backspace | KeyCode::Char('u') => {
                if stack.len() > 1 {
                    stack.pop();
                } else {
                    // Esc at the top level cancels.
                    break Vec::new();
                }
            }
            KeyCode::Char('q') => break Vec::new(),
            KeyCode::Char('x') => {
                // Commit: return every marked path. Deduplicate
                // parent-child overlaps (if both `~/Videos` and
                // `~/Videos/raw` are marked, drop the child — the
                // parent quarantines the whole subtree).
                let mut out_paths: Vec<PathBuf> = marked.keys().cloned().collect();
                out_paths.sort();
                let mut keep: Vec<PathBuf> = Vec::with_capacity(out_paths.len());
                for p in out_paths {
                    if keep.iter().any(|k| p.starts_with(k) && p != *k) {
                        continue;
                    }
                    keep.push(p);
                }
                break keep;
            }
            // Including `KeyCode::Null`: a resize, which just redraws.
            _ => {}
        }
    };

    queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0))?;
    out.flush()?;
    Ok(result)
}

#[cfg(test)]
mod section_tests {
    use super::{TapFlat, lines_for, starts_section};

    #[test]
    fn biggest_first_sorts_by_size_and_by_goal_keeps_the_board_order() {
        let sizes = [5, 40, 10, 30];
        let board_order = vec![0, 1, 2, 3];
        assert_eq!(board_order.clone().tap_flat(true, Some(&sizes)), [1, 3, 2, 0]);
        assert_eq!(board_order.tap_flat(false, Some(&sizes)), [0, 1, 2, 3]);
    }

    #[test]
    fn a_header_opens_each_section_and_the_top_of_the_screen() {
        let g: Vec<String> = ["a", "a", "b", "b", "b", "c"].iter().map(ToString::to_string).collect();
        let visible: Vec<usize> = (0..g.len()).collect();
        let heads: Vec<bool> = (0..g.len()).map(|k| starts_section(&g, &visible, 0, k)).collect();
        assert_eq!(heads, [true, false, true, false, false, true]);
        // Scrolled into a section: its header shows again at the top.
        assert!(starts_section(&g, &visible, 3, 3));
        assert_eq!(lines_for(&g, &visible, 0, 5), 9, "6 rows and 3 headers");
        assert_eq!(lines_for(&g, &visible, 3, 4), 3, "a header and 2 rows");
    }
}
