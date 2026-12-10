use std::io::{self, IsTerminal, Write};

use crossterm::cursor::MoveTo;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{Clear, ClearType};

use crate::domain::{MenuItem, MenuItemKind, MenuSelection, MenuSpec, ReadOutcome, StatusLevel};
use crate::ports::TerminalUi;
use crate::ui::terminal::{colors, display_width, AnsiTerminalUi, RawModeGuard};

struct SelectableEntry {
    item_idx: usize,
    row: usize,
    col: usize,
}

enum RenderRow<'a> {
    Separator,
    Group(&'a str),
    Single {
        item_idx: usize,
        item: &'a MenuItem,
    },
    Pair {
        left_idx: usize,
        left: &'a MenuItem,
        right: Option<(usize, &'a MenuItem)>,
    },
}

fn build_layout<'a>(spec: &'a MenuSpec) -> (Vec<RenderRow<'a>>, Vec<SelectableEntry>) {
    let mut rows = Vec::new();
    let mut selectable = Vec::new();

    if spec.columns <= 1 {
        let mut row_num = 0usize;
        for (idx, item) in spec.items.iter().enumerate() {
            match item.kind {
                MenuItemKind::Separator => rows.push(RenderRow::Separator),
                MenuItemKind::GroupHeader => rows.push(RenderRow::Group(&item.label)),
                MenuItemKind::Action => {
                    if item.is_selectable() {
                        selectable.push(SelectableEntry {
                            item_idx: idx,
                            row: row_num,
                            col: 0,
                        });
                    }
                    rows.push(RenderRow::Single {
                        item_idx: idx,
                        item,
                    });
                    row_num += 1;
                }
            }
        }
    } else {
        let mut row_num = 0usize;
        let mut pending_left: Option<(usize, &'a MenuItem)> = None;

        for (idx, item) in spec.items.iter().enumerate() {
            match item.kind {
                MenuItemKind::Separator => {
                    if let Some((l_idx, l_item)) = pending_left.take() {
                        rows.push(RenderRow::Pair {
                            left_idx: l_idx,
                            left: l_item,
                            right: None,
                        });
                        row_num += 1;
                    }
                    rows.push(RenderRow::Separator);
                }
                MenuItemKind::GroupHeader => {
                    if let Some((l_idx, l_item)) = pending_left.take() {
                        rows.push(RenderRow::Pair {
                            left_idx: l_idx,
                            left: l_item,
                            right: None,
                        });
                        row_num += 1;
                    }
                    rows.push(RenderRow::Group(&item.label));
                }
                MenuItemKind::Action => {
                    if let Some((l_idx, l_item)) = pending_left.take() {
                        if item.is_selectable() {
                            selectable.push(SelectableEntry {
                                item_idx: idx,
                                row: row_num,
                                col: 1,
                            });
                        }
                        rows.push(RenderRow::Pair {
                            left_idx: l_idx,
                            left: l_item,
                            right: Some((idx, item)),
                        });
                        row_num += 1;
                    } else {
                        if item.is_selectable() {
                            selectable.push(SelectableEntry {
                                item_idx: idx,
                                row: row_num,
                                col: 0,
                            });
                        }
                        pending_left = Some((idx, item));
                    }
                }
            }
        }

        if let Some((l_idx, l_item)) = pending_left.take() {
            rows.push(RenderRow::Pair {
                left_idx: l_idx,
                left: l_item,
                right: None,
            });
        }
    }

    (rows, selectable)
}

fn format_item_cell(item: &MenuItem, is_active: bool, max_col_width: Option<usize>) -> String {
    let pointer = if is_active {
        format!("{}{}❯{} ", colors::CYAN, colors::BOLD, colors::RESET)
    } else {
        "  ".to_string()
    };

    let badge = match item.shortcut {
        Some(ch) if is_active => {
            format!("{}{}[{}]{} ", colors::CYAN, colors::BOLD, ch, colors::RESET)
        }
        Some(ch) if item.disabled => format!("{}[{}]{} ", colors::GRAY, ch, colors::RESET),
        Some(ch) => format!("{}[{}]{} ", colors::YELLOW, ch, colors::RESET),
        None => String::new(),
    };

    let label_styled = if item.disabled {
        format!("{}{}{}", colors::GRAY, item.label, colors::RESET)
    } else if is_active {
        format!(
            "{}{}{}{}",
            colors::BOLD,
            colors::CYAN,
            item.label,
            colors::RESET
        )
    } else {
        item.label.clone()
    };

    let desc_styled = match &item.description {
        Some(desc) if !desc.is_empty() && max_col_width.is_none() => {
            format!("  {}{}{}", colors::GRAY, desc, colors::RESET)
        }
        _ => String::new(),
    };

    let mut cell = format!("  {pointer}{badge}{label_styled}{desc_styled}");

    if let Some(target_width) = max_col_width {
        let badge_w = if item.shortcut.is_some() { 4 } else { 0 };
        let used = 4 + badge_w + display_width(&item.label);
        if used < target_width {
            cell.push_str(&" ".repeat(target_width - used));
        } else {
            cell.push(' ');
        }
    }

    cell
}

fn render_menu_frame(
    spec: &MenuSpec,
    rows: &[RenderRow<'_>],
    active_item_idx: Option<usize>,
    raw_mode: bool,
) {
    let nl = if raw_mode { "\r\n" } else { "\n" };
    let mut out = io::stdout();

    if raw_mode {
        let _ = execute!(out, MoveTo(0, 0), Clear(ClearType::FromCursorDown));
    }

    for line in AnsiTerminalUi::format_box_header(&spec.title) {
        let _ = write!(out, "{line}{nl}");
    }

    if spec.breadcrumb.is_some() || spec.status_pill.is_some() {
        let crumb = spec
            .breadcrumb
            .as_deref()
            .map(|b| format!("{}{}{}", colors::GRAY, b, colors::RESET))
            .unwrap_or_default();
        let pill = spec
            .status_pill
            .as_deref()
            .map(|p| format!("{}{}{}", colors::CYAN, p, colors::RESET))
            .unwrap_or_default();
        match (crumb.is_empty(), pill.is_empty()) {
            (false, false) => {
                let _ = write!(out, "  {crumb}   {pill}{nl}");
            }
            (false, true) => {
                let _ = write!(out, "  {crumb}{nl}");
            }
            (true, false) => {
                let _ = write!(out, "  {pill}{nl}");
            }
            (true, true) => {}
        }
    }

    if let Some(banner) = &spec.banner {
        let (color, icon) = match banner.level {
            StatusLevel::Ok => (colors::GREEN, "✓"),
            StatusLevel::Warn => (colors::YELLOW, "!"),
            StatusLevel::Err => (colors::RED, "✗"),
        };
        let clean_msg: String = banner
            .message
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let _ = write!(
            out,
            "  {}── {} {} ──{}{nl}",
            color,
            icon,
            clean_msg,
            colors::RESET
        );
    }

    let _ = write!(out, "{nl}");

    for row in rows {
        match row {
            RenderRow::Separator => {
                let _ = write!(
                    out,
                    "  {}─────────────────────────────────────────────────────────────{}{nl}",
                    colors::GRAY,
                    colors::RESET
                );
            }
            RenderRow::Group(title) => {
                let _ = write!(out, "  {}{}{}{nl}", colors::BOLD, colors::BLUE, title,);
                let _ = write!(out, "{}", colors::RESET);
            }
            RenderRow::Single { item_idx, item } => {
                let is_active = active_item_idx == Some(*item_idx);
                let line = format_item_cell(item, is_active, None);
                let _ = write!(out, "{line}{nl}");
            }
            RenderRow::Pair {
                left_idx,
                left,
                right,
            } => {
                let left_active = active_item_idx == Some(*left_idx);
                let left_cell = format_item_cell(left, left_active, Some(33));
                if let Some((right_idx, right_item)) = right {
                    let right_active = active_item_idx == Some(*right_idx);
                    let right_cell = format_item_cell(right_item, right_active, None);
                    let _ = write!(out, "{left_cell}{right_cell}{nl}");
                } else {
                    let _ = write!(out, "{left_cell}{nl}");
                }
            }
        }
    }

    let default_hint = if spec.columns > 1 {
        "↑↓←→ Move · Enter Select · q/Esc Back"
    } else {
        "↑↓ Move · Enter Select · q/Esc Back"
    };
    let footer = spec.footer_hint.as_deref().unwrap_or(default_hint);
    let _ = write!(out, "{nl}  {}{}{}{nl}", colors::GRAY, footer, colors::RESET);
    let _ = out.flush();
}

fn find_shortcut_match(spec: &MenuSpec, ch: char) -> Option<usize> {
    // Exact match first, then case-insensitive fallback.
    if let Some((idx, _)) = spec
        .items
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_selectable() && item.shortcut == Some(ch))
    {
        return Some(idx);
    }

    let lower = ch.to_ascii_lowercase();
    spec.items
        .iter()
        .enumerate()
        .find(|(_, item)| {
            item.is_selectable()
                && item
                    .shortcut
                    .map(|s| s.to_ascii_lowercase() == lower)
                    .unwrap_or(false)
        })
        .map(|(idx, _)| idx)
}

fn initial_active_pos(selectable: &[SelectableEntry], initial_selection: Option<usize>) -> usize {
    if selectable.is_empty() {
        return 0;
    }
    let Some(target_idx) = initial_selection else {
        return 0;
    };
    if let Some(pos) = selectable.iter().position(|e| e.item_idx == target_idx) {
        return pos;
    }
    selectable
        .iter()
        .enumerate()
        .min_by_key(|(_, e)| e.item_idx.abs_diff(target_idx))
        .map(|(pos, _)| pos)
        .unwrap_or(0)
}

fn move_vertical(selectable: &[SelectableEntry], current_pos: usize, delta: isize) -> usize {
    if selectable.is_empty() {
        return 0;
    }
    let current = &selectable[current_pos];
    let max_row = selectable.iter().map(|e| e.row).max().unwrap_or(0);
    if max_row == 0 {
        let len = selectable.len() as isize;
        return ((current_pos as isize + delta).rem_euclid(len)) as usize;
    }

    let target_row = (current.row as isize + delta).rem_euclid((max_row + 1) as isize) as usize;
    // Prefer same column on target_row, otherwise fall back to col 0 on target_row.
    if let Some(pos) = selectable
        .iter()
        .position(|e| e.row == target_row && e.col == current.col)
    {
        return pos;
    }
    if let Some(pos) = selectable.iter().position(|e| e.row == target_row) {
        return pos;
    }

    let len = selectable.len() as isize;
    ((current_pos as isize + delta).rem_euclid(len)) as usize
}

fn move_horizontal(selectable: &[SelectableEntry], current_pos: usize, delta: isize) -> usize {
    if selectable.is_empty() {
        return 0;
    }
    let current = &selectable[current_pos];
    let target_col = if delta < 0 { 0 } else { 1 };
    if let Some(pos) = selectable
        .iter()
        .position(|e| e.row == current.row && e.col == target_col)
    {
        return pos;
    }
    current_pos
}

fn select_menu_non_tty(
    ui: &mut AnsiTerminalUi,
    spec: &MenuSpec,
    rows: &[RenderRow<'_>],
) -> MenuSelection {
    render_menu_frame(spec, rows, None, false);
    match ui.read_line("  Select: ", false) {
        ReadOutcome::Interrupted => MenuSelection::Interrupted,
        ReadOutcome::Eof => MenuSelection::Eof,
        ReadOutcome::Line(line) => {
            let trimmed = line.trim();
            if trimmed.eq_ignore_ascii_case("q") {
                return MenuSelection::Back;
            }
            if trimmed.is_empty() {
                if let Some((idx, _)) = spec
                    .items
                    .iter()
                    .enumerate()
                    .find(|(_, i)| i.is_selectable())
                {
                    return MenuSelection::Selected(idx);
                }
                return MenuSelection::Back;
            }
            let mut chars = trimmed.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                if let Some(idx) = find_shortcut_match(spec, ch) {
                    return MenuSelection::Selected(idx);
                }
                return MenuSelection::Shortcut(ch);
            }
            MenuSelection::Back
        }
    }
}

pub fn select_menu_impl(ui: &mut AnsiTerminalUi, spec: &MenuSpec) -> MenuSelection {
    ui.clear_loading();
    let (rows, selectable) = build_layout(spec);

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return select_menu_non_tty(ui, spec, &rows);
    }

    ui.clear_screen();
    let _guard = match RawModeGuard::new(true) {
        Ok(g) => g,
        Err(_) => return select_menu_non_tty(ui, spec, &rows),
    };

    let mut active_pos = initial_active_pos(&selectable, spec.initial_selection);

    loop {
        let active_item_idx = selectable.get(active_pos).map(|e| e.item_idx);
        render_menu_frame(spec, &rows, active_item_idx, true);

        let ev = match event::read() {
            Ok(ev) => ev,
            Err(_) => return MenuSelection::Eof,
        };

        let key = match ev {
            Event::Key(key) => key,
            Event::Resize(_, _) => {
                ui.clear_screen();
                continue;
            }
            _ => continue,
        };

        let is_press = key.kind == KeyEventKind::Press;
        let is_press_or_repeat = matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat);

        if !is_press_or_repeat {
            continue;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            if is_press {
                return MenuSelection::Interrupted;
            }
            continue;
        }

        match key.code {
            KeyCode::Esc if is_press => return MenuSelection::Back,
            KeyCode::Enter if is_press => {
                if let Some(idx) = active_item_idx {
                    return MenuSelection::Selected(idx);
                }
            }
            KeyCode::Backspace if is_press => {
                return MenuSelection::Shortcut('\x08');
            }
            KeyCode::Up => {
                if !selectable.is_empty() {
                    active_pos = move_vertical(&selectable, active_pos, -1);
                }
            }
            KeyCode::Down => {
                if !selectable.is_empty() {
                    active_pos = move_vertical(&selectable, active_pos, 1);
                }
            }
            KeyCode::Left if spec.columns > 1 => {
                if !selectable.is_empty() {
                    active_pos = move_horizontal(&selectable, active_pos, -1);
                }
            }
            KeyCode::Right if spec.columns > 1 => {
                if !selectable.is_empty() {
                    active_pos = move_horizontal(&selectable, active_pos, 1);
                }
            }
            KeyCode::Char(c)
                if is_press
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Some(idx) = find_shortcut_match(spec, c) {
                    return MenuSelection::Selected(idx);
                }
                match c {
                    'q' | 'Q' => return MenuSelection::Back,
                    'k' => {
                        if !selectable.is_empty() {
                            active_pos = move_vertical(&selectable, active_pos, -1);
                        }
                    }
                    'j' => {
                        if !selectable.is_empty() {
                            active_pos = move_vertical(&selectable, active_pos, 1);
                        }
                    }
                    'h' if spec.columns > 1 => {
                        if !selectable.is_empty() {
                            active_pos = move_horizontal(&selectable, active_pos, -1);
                        }
                    }
                    'l' if spec.columns > 1 => {
                        if !selectable.is_empty() {
                            active_pos = move_horizontal(&selectable, active_pos, 1);
                        }
                    }
                    other => return MenuSelection::Shortcut(other),
                }
            }
            _ => {}
        }
    }
}

fn draw_confirm_line(prompt: &str, choice: bool) {
    let yes = if choice {
        format!("{}{}[Yes]{}", colors::GREEN, colors::BOLD, colors::RESET)
    } else {
        format!("{}Yes{}", colors::GRAY, colors::RESET)
    };
    let no = if !choice {
        format!("{}{}[No]{}", colors::RED, colors::BOLD, colors::RESET)
    } else {
        format!("{}No{}", colors::GRAY, colors::RESET)
    };
    print!(
        "\r\x1b[K  {}?{} {}{}{}  {} / {}  {}(←→ toggle · y/n · Enter · Esc){}",
        colors::YELLOW,
        colors::RESET,
        colors::BOLD,
        prompt,
        colors::RESET,
        yes,
        no,
        colors::GRAY,
        colors::RESET
    );
    let _ = io::stdout().flush();
}

pub fn confirm_impl(ui: &mut AnsiTerminalUi, prompt: &str, default: bool) -> Option<bool> {
    ui.clear_loading();

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        let full_prompt = format!("  {prompt} {hint}: ");
        return match ui.read_line(&full_prompt, false) {
            ReadOutcome::Interrupted | ReadOutcome::Eof => None,
            ReadOutcome::Line(line) => {
                let s = line.trim().to_ascii_lowercase();
                if s.is_empty() {
                    Some(default)
                } else if s == "y" || s == "yes" {
                    Some(true)
                } else if s == "n" || s == "no" {
                    Some(false)
                } else {
                    Some(default)
                }
            }
        };
    }

    let _guard = match RawModeGuard::new(true) {
        Ok(g) => g,
        Err(_) => return None,
    };

    let mut choice = default;
    draw_confirm_line(prompt, choice);

    loop {
        let ev = match event::read() {
            Ok(ev) => ev,
            Err(_) => {
                print!("\r\n");
                let _ = io::stdout().flush();
                return None;
            }
        };

        let Event::Key(key) = ev else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            print!("\r\n");
            let _ = io::stdout().flush();
            return None;
        }

        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                print!("\r\n");
                let _ = io::stdout().flush();
                return Some(true);
            }
            KeyCode::Char('n') | KeyCode::Char('N') => {
                print!("\r\n");
                let _ = io::stdout().flush();
                return Some(false);
            }
            KeyCode::Enter => {
                print!("\r\n");
                let _ = io::stdout().flush();
                return Some(choice);
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
                print!("\r\n");
                let _ = io::stdout().flush();
                return None;
            }
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Tab
            | KeyCode::Char('h')
            | KeyCode::Char('l') => {
                choice = !choice;
                draw_confirm_line(prompt, choice);
            }
            _ => {}
        }
    }
}

pub fn wait_for_key_impl(ui: &mut AnsiTerminalUi, hint: &str) {
    ui.clear_loading();
    println!();
    print!("  {}{}{}", colors::GRAY, hint, colors::RESET);
    let _ = io::stdout().flush();

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        println!();
        return;
    }

    if let Ok(_guard) = RawModeGuard::new(true) {
        loop {
            match event::read() {
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
    }
    print!("\r\n");
    let _ = io::stdout().flush();
}

pub fn pager_clamp_offset(offset: usize, total_lines: usize, page_height: usize) -> usize {
    let max_offset = total_lines.saturating_sub(page_height.max(1));
    offset.min(max_offset)
}

fn truncate_to_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else if max_chars <= 3 {
        s.chars().take(max_chars).collect()
    } else {
        let mut out: String = s.chars().take(max_chars - 3).collect();
        out.push_str("...");
        out
    }
}

pub fn view_pager_impl(ui: &mut AnsiTerminalUi, title: &str, subtitle: &str, content: &str) {
    ui.clear_loading();
    let lines: Vec<&str> = if content.is_empty() {
        vec![""]
    } else {
        content.lines().collect()
    };
    let total_lines = lines.len();

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        ui.println(&format!(
            "{}{}{} ({})\n",
            colors::CYAN,
            title,
            colors::RESET,
            subtitle
        ));
        for line in &lines {
            ui.println(line);
        }
        wait_for_key_impl(ui, "Press any key to go back...");
        return;
    }

    let _guard = match RawModeGuard::new(true) {
        Ok(g) => g,
        Err(_) => {
            for line in &lines {
                ui.println(line);
            }
            wait_for_key_impl(ui, "Press any key to go back...");
            return;
        }
    };

    ui.clear_screen();
    let mut offset = 0usize;

    loop {
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let page_height = (rows as usize).saturating_sub(5).max(4);
        offset = pager_clamp_offset(offset, total_lines, page_height);
        let end = (offset + page_height).min(total_lines);
        let content_width = (cols as usize).saturating_sub(10).max(20);

        let mut out = io::stdout();
        let _ = execute!(out, MoveTo(0, 0), Clear(ClearType::FromCursorDown));

        let header_title = truncate_to_chars(title, (cols as usize).saturating_sub(4));
        let _ = write!(
            out,
            "  {}{}{}  {}{}{}\r\n",
            colors::CYAN,
            colors::BOLD,
            header_title,
            colors::GRAY,
            subtitle,
            colors::RESET
        );
        let _ = write!(
            out,
            "  {}─────────────────────────────────────────────────────────────{}\r\n",
            colors::GRAY,
            colors::RESET
        );

        for (i, line) in lines[offset..end].iter().enumerate() {
            let line_no = offset + i + 1;
            let clipped = truncate_to_chars(line, content_width);
            let _ = write!(
                out,
                "  {}{:>4} │{} {}\r\n",
                colors::GRAY,
                line_no,
                colors::RESET,
                clipped
            );
        }
        for _ in (end - offset)..page_height {
            let _ = write!(out, "\r\n");
        }

        let pct = ((end as f64 / total_lines.max(1) as f64) * 100.0).round() as usize;
        let _ = write!(
            out,
            "  {}─────────────────────────────────────────────────────────────{}\r\n",
            colors::GRAY,
            colors::RESET
        );
        let _ = write!(
            out,
            "  {}Lines {}-{} / {} ({}%) · ↑↓/jk Scroll · PgUp/PgDn · g/G Top/End · q/Esc Back{}",
            colors::GRAY,
            offset + 1,
            end,
            total_lines,
            pct,
            colors::RESET
        );
        let _ = out.flush();

        let ev = match event::read() {
            Ok(ev) => ev,
            Err(_) => break,
        };

        if matches!(ev, Event::Resize(_, _)) {
            ui.clear_screen();
            continue;
        }

        let Event::Key(key) = ev else {
            continue;
        };
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            continue;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            break;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => break,
            KeyCode::Up | KeyCode::Char('k') => {
                offset = offset.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                offset = pager_clamp_offset(offset.saturating_add(1), total_lines, page_height);
            }
            KeyCode::PageUp | KeyCode::Char('b') => {
                offset = offset.saturating_sub(page_height.saturating_sub(1).max(1));
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                offset = pager_clamp_offset(
                    offset.saturating_add(page_height.saturating_sub(1).max(1)),
                    total_lines,
                    page_height,
                );
            }
            KeyCode::Home | KeyCode::Char('g') => {
                offset = 0;
            }
            KeyCode::End | KeyCode::Char('G') => {
                offset = pager_clamp_offset(total_lines, total_lines, page_height);
            }
            _ => {}
        }
    }

    print!("\r\n");
    let _ = io::stdout().flush();
}

#[cfg(test)]
mod tests {
    use super::{build_layout, initial_active_pos, pager_clamp_offset};
    use crate::domain::{MenuItem, MenuSpec};

    #[test]
    fn initial_active_pos_defaults_to_zero_when_none_or_empty() {
        let empty_spec = MenuSpec::new("Empty").items(vec![MenuItem::separator()]);
        let (_, empty_sel) = build_layout(&empty_spec);
        assert_eq!(initial_active_pos(&empty_sel, None), 0);
        assert_eq!(initial_active_pos(&empty_sel, Some(3)), 0);

        let spec = MenuSpec::new("Menu").items(vec![
            MenuItem::group("Header"),
            MenuItem::new("First"),
            MenuItem::new("Second"),
        ]);
        let (_, sel) = build_layout(&spec);
        assert_eq!(initial_active_pos(&sel, None), 0);
        assert_eq!(sel[0].item_idx, 1);
    }

    #[test]
    fn initial_active_pos_matches_exact_item_idx_with_headers_and_separators() {
        let spec = MenuSpec::new("Menu").items(vec![
            MenuItem::group("Section"),
            MenuItem::new("Item A"),
            MenuItem::separator(),
            MenuItem::new("Item B"),
            MenuItem::new("Disabled").disabled(true),
            MenuItem::new("Item C"),
        ]);
        let (_, sel) = build_layout(&spec);
        // Selectable item indices: [1 ("Item A"), 3 ("Item B"), 5 ("Item C")]
        assert_eq!(initial_active_pos(&sel, Some(1)), 0);
        assert_eq!(initial_active_pos(&sel, Some(3)), 1);
        assert_eq!(initial_active_pos(&sel, Some(5)), 2);
    }

    #[test]
    fn initial_active_pos_clamps_and_falls_back_to_nearest_valid_position() {
        let spec = MenuSpec::new("Menu").items(vec![
            MenuItem::group("Header"),                // idx 0 (not selectable)
            MenuItem::new("First"),                   // idx 1 -> pos 0
            MenuItem::new("Disabled").disabled(true), // idx 2 (not selectable)
            MenuItem::new("Third"),                   // idx 3 -> pos 1
            MenuItem::new("Fourth"),                  // idx 4 -> pos 2
        ]);
        let (_, sel) = build_layout(&spec);

        // Before first selectable item -> pos 0 (idx 1)
        assert_eq!(initial_active_pos(&sel, Some(0)), 0);
        // Equidistant disabled item idx 2 -> nearest valid (pos 0, idx 1)
        assert_eq!(initial_active_pos(&sel, Some(2)), 0);
        // Beyond end (e.g. items removed after deletion) -> clamped to last valid pos 2 (idx 4)
        assert_eq!(initial_active_pos(&sel, Some(99)), 2);
    }

    #[test]
    fn initial_active_pos_works_with_two_column_layout() {
        let spec = MenuSpec::new("Workspace").columns(2).items(vec![
            MenuItem::group("Files & Sync"), // 0
            MenuItem::new("Rsync"),          // 1 -> pos 0
            MenuItem::new("Files"),          // 2 -> pos 1
            MenuItem::separator(),           // 3
            MenuItem::new("Back"),           // 4 -> pos 2
        ]);
        let (_, sel) = build_layout(&spec);
        assert_eq!(initial_active_pos(&sel, Some(2)), 1);
        assert_eq!(initial_active_pos(&sel, Some(4)), 2);
        assert_eq!(initial_active_pos(&sel, Some(10)), 2);
    }

    #[test]
    fn pager_clamp_offset_clamps_within_bounds() {
        assert_eq!(pager_clamp_offset(0, 100, 20), 0);
        assert_eq!(pager_clamp_offset(50, 100, 20), 50);
        assert_eq!(pager_clamp_offset(95, 100, 20), 80);
        assert_eq!(pager_clamp_offset(5, 10, 20), 0);
        assert_eq!(pager_clamp_offset(3, 0, 20), 0);
    }
}
