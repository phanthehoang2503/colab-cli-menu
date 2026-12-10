use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossterm::cursor::{self, MoveTo};
use crossterm::execute;
use crossterm::terminal::{self, Clear, ClearType};
use rustyline::completion::{Completer, FilenameCompleter};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::DefaultHistory;
use rustyline::validate::Validator;
use rustyline::{CompletionType, Config, Context, Editor, Helper};

use crate::domain::{MenuSelection, MenuSpec, ReadOutcome, StatusBanner, StatusLevel};
use crate::ports::TerminalUi;
use crate::ui::menu_widget::{confirm_impl, select_menu_impl, view_pager_impl, wait_for_key_impl};

pub mod colors {
    pub const RESET: &str = "\x1b[0m";
    pub const RED: &str = "\x1b[0;31m";
    pub const GREEN: &str = "\x1b[0;32m";
    pub const YELLOW: &str = "\x1b[0;33m";
    pub const BLUE: &str = "\x1b[0;34m";
    pub const MAGENTA: &str = "\x1b[0;35m";
    pub const CYAN: &str = "\x1b[0;36m";
    pub const BOLD: &str = "\x1b[1m";
    pub const GRAY: &str = "\x1b[0;90m";
}

#[derive(Default)]
struct PathHelper {
    completer: FilenameCompleter,
}

impl PathHelper {
    fn new() -> Self {
        Self {
            completer: FilenameCompleter::new(),
        }
    }
}

impl Completer for PathHelper {
    type Candidate = <FilenameCompleter as Completer>::Candidate;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Self::Candidate>)> {
        self.completer.complete(line, pos, ctx)
    }
}

impl Hinter for PathHelper {
    type Hint = String;
}

impl Highlighter for PathHelper {}

impl Validator for PathHelper {}

impl Helper for PathHelper {}

pub struct RawModeGuard {
    hide_cursor: bool,
}

impl RawModeGuard {
    pub fn new(hide_cursor: bool) -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        if hide_cursor {
            let _ = execute!(io::stdout(), cursor::Hide);
        }
        Ok(Self { hide_cursor })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.hide_cursor {
            let _ = execute!(io::stdout(), cursor::Show);
        }
        let _ = terminal::disable_raw_mode();
    }
}

struct SpinnerHandle {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl SpinnerHandle {
    fn start(message: String) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let mut idx = 0usize;
            while !stop_flag.load(Ordering::Relaxed) {
                let frame = FRAMES[idx % FRAMES.len()];
                print!(
                    "\r\x1b[K  {}{}{} {}",
                    colors::CYAN,
                    frame,
                    colors::RESET,
                    message
                );
                let _ = io::stdout().flush();
                idx = idx.wrapping_add(1);
                thread::sleep(Duration::from_millis(80));
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SpinnerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn char_display_width(c: char) -> usize {
    let u = c as u32;
    if c.is_control()
        || matches!(
            u,
            0x0300..=0x036F
                | 0x1AB0..=0x1AFF
                | 0x1DC0..=0x1DFF
                | 0x200B..=0x200F
                | 0x20D0..=0x20FF
                | 0xFE00..=0xFE0F
                | 0xFE20..=0xFE2F
                | 0xE0100..=0xE01EF
        )
    {
        return 0;
    }

    if matches!(
        u,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x23F0..=0x23FA
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F000..=0x1FAFF
            | 0x20000..=0x3FFFF
    ) {
        return 2;
    }

    1
}

pub(crate) fn display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

fn truncate_to_width(s: &str, max_width: usize) -> String {
    if display_width(s) <= max_width {
        return s.to_string();
    }
    let target = max_width.saturating_sub(3);
    let mut out = String::new();
    let mut w = 0usize;
    for c in s.chars() {
        let cw = char_display_width(c);
        if w + cw > target {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push_str("...");
    out
}

pub struct AnsiTerminalUi {
    plain_editor: Option<Editor<(), DefaultHistory>>,
    path_editor: Option<Editor<PathHelper, DefaultHistory>>,
    spinner: Option<SpinnerHandle>,
}

impl Drop for AnsiTerminalUi {
    fn drop(&mut self) {
        self.clear_loading();
    }
}

impl AnsiTerminalUi {
    pub fn new() -> Self {
        let config = Config::builder()
            .completion_type(CompletionType::List)
            .build();

        let plain_editor = Editor::<(), DefaultHistory>::with_config(config).ok();
        let path_editor = Editor::<PathHelper, DefaultHistory>::with_config(config)
            .ok()
            .map(|mut ed| {
                ed.set_helper(Some(PathHelper::new()));
                ed
            });

        Self {
            plain_editor,
            path_editor,
            spinner: None,
        }
    }

    fn read_piped_line(prompt: &str) -> ReadOutcome {
        print!("{prompt}");
        let _ = io::stdout().flush();

        let mut buf = String::new();
        let stdin = io::stdin();
        let mut handle = stdin.lock();
        match handle.read_line(&mut buf) {
            Ok(0) => ReadOutcome::Eof,
            Ok(_) => {
                while buf.ends_with('\n') || buf.ends_with('\r') {
                    buf.pop();
                }
                ReadOutcome::Line(buf)
            }
            Err(_) => ReadOutcome::Eof,
        }
    }

    /// Formats the 65-column Unicode box header lines (exposed for unit tests).
    pub fn format_box_header(title: &str) -> [String; 3] {
        const BOX_INNER: usize = 63;
        const MAX_TITLE_WIDTH: usize = 57;

        let display_title = truncate_to_width(title, MAX_TITLE_WIDTH);
        let display_len = display_width(&display_title);
        let content = format!("  ◆ {display_title}");
        let vis_len = 4 + display_len;
        let right_pad = BOX_INNER.saturating_sub(vis_len).max(1);
        let pad_str = " ".repeat(right_pad);

        [
            format!(
                "{}╔═══════════════════════════════════════════════════════════════╗{}",
                colors::CYAN,
                colors::RESET
            ),
            format!(
                "{}║{}{}{}{}{}║{}",
                colors::CYAN,
                colors::RESET,
                colors::BOLD,
                colors::YELLOW,
                format_args!("{content}{}", colors::RESET),
                format_args!("{pad_str}{}", colors::CYAN),
                colors::RESET
            ),
            format!(
                "{}╚═══════════════════════════════════════════════════════════════╝{}",
                colors::CYAN,
                colors::RESET
            ),
        ]
    }
}

impl Default for AnsiTerminalUi {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalUi for AnsiTerminalUi {
    fn clear_screen(&mut self) {
        let mut out = io::stdout();
        if execute!(
            out,
            Clear(ClearType::All),
            Clear(ClearType::Purge),
            MoveTo(0, 0)
        )
        .is_err()
        {
            print!("\x1b[2J\x1b[3J\x1b[H");
        }
        let _ = out.flush();
    }

    fn draw_box_header(&mut self, title: &str) {
        for line in Self::format_box_header(title) {
            println!("{line}");
        }
    }

    fn draw_inner_divider(&mut self) {
        println!(
            "  {}─────────────────────────────────────────────────────────────{}",
            colors::GRAY,
            colors::RESET
        );
    }

    fn draw_menu_separator(&mut self, status: Option<&StatusBanner>) {
        println!();
        if let Some(banner) = status {
            match banner.level {
                StatusLevel::Ok => println!(
                    "  {}── ✓ {} ──{}",
                    colors::GREEN,
                    banner.message,
                    colors::RESET
                ),
                StatusLevel::Warn => println!(
                    "  {}── ! {} ──{}",
                    colors::YELLOW,
                    banner.message,
                    colors::RESET
                ),
                StatusLevel::Err => println!(
                    "  {}── ✗ {} ──{}",
                    colors::RED,
                    banner.message,
                    colors::RESET
                ),
            }
        }
        println!(
            "{}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━{}",
            colors::GRAY,
            colors::RESET
        );
    }

    fn show_loading(&mut self, message: &str) {
        self.clear_loading();
        if !io::stdout().is_terminal() {
            print!("  {}... {}{}", colors::CYAN, message, colors::RESET);
            let _ = io::stdout().flush();
            return;
        }
        self.spinner = Some(SpinnerHandle::start(message.to_string()));
    }

    fn clear_loading(&mut self) {
        if let Some(mut spinner) = self.spinner.take() {
            spinner.stop();
        }
        if io::stdout().is_terminal() {
            print!("\r\x1b[K");
            let _ = io::stdout().flush();
        }
    }

    fn println(&mut self, text: &str) {
        println!("{text}");
    }

    fn eprintln(&mut self, text: &str) {
        eprintln!("{text}");
    }

    fn read_line(&mut self, prompt: &str, path_completion: bool) -> ReadOutcome {
        if !io::stdin().is_terminal() {
            return Self::read_piped_line(prompt);
        }

        let res = if path_completion {
            match self.path_editor.as_mut() {
                Some(ed) => ed.readline(prompt),
                None => return Self::read_piped_line(prompt),
            }
        } else {
            match self.plain_editor.as_mut() {
                Some(ed) => ed.readline(prompt),
                None => return Self::read_piped_line(prompt),
            }
        };

        match res {
            Ok(line) => ReadOutcome::Line(line),
            Err(ReadlineError::Interrupted) => {
                println!();
                ReadOutcome::Interrupted
            }
            Err(ReadlineError::Eof) => ReadOutcome::Eof,
            Err(_) => ReadOutcome::Eof,
        }
    }

    fn select_menu(&mut self, spec: &MenuSpec) -> MenuSelection {
        select_menu_impl(self, spec)
    }

    fn confirm(&mut self, prompt: &str, default: bool) -> Option<bool> {
        confirm_impl(self, prompt, default)
    }

    fn wait_for_key(&mut self, hint: &str) {
        wait_for_key_impl(self, hint);
    }

    fn view_pager(&mut self, title: &str, subtitle: &str, content: &str) {
        view_pager_impl(self, title, subtitle, content);
    }
}

#[cfg(test)]
mod tests {
    use super::{display_width, AnsiTerminalUi};

    #[test]
    fn box_header_truncates_long_titles_and_keeps_width() {
        let long_title = "WORKSPACE: ".to_string() + &"a".repeat(60);
        let lines = AnsiTerminalUi::format_box_header(&long_title);
        assert!(lines[1].contains("..."));
    }

    #[test]
    fn box_header_pads_short_titles() {
        let lines = AnsiTerminalUi::format_box_header("TEST");
        // Strip ANSI escapes to verify visible character width is 65 (║ + 63 + ║)
        let stripped = strip_ansi(&lines[1]);
        assert_eq!(stripped.chars().count(), 65);
    }

    #[test]
    fn box_header_handles_wide_emoji_width() {
        let lines = AnsiTerminalUi::format_box_header("🚀 COLAB");
        let stripped = strip_ansi(&lines[1]);
        // Inner display width between ║ and ║ should be 63 columns.
        let inner = stripped.trim_start_matches('║').trim_end_matches('║');
        assert_eq!(display_width(inner), 63);
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for nc in chars.by_ref() {
                    if nc == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }
}
