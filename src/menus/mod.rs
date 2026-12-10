pub mod auth;
pub mod files;
pub mod main_menu;
pub mod new_session;
pub mod sessions;
pub mod tunnels;
pub mod workspace;

use crate::domain::ReadOutcome;
use crate::ports::TerminalUi;

pub(crate) enum PromptValue {
    Value(String),
    Cancelled,
    Eof,
}

/// Reads a line from the UI, treating `Ctrl+C` or `q`/`Q` (when `cancel_on_q` is true) as `Cancelled`.
pub(crate) fn prompt_input(
    ui: &mut dyn TerminalUi,
    prompt: &str,
    path_completion: bool,
    cancel_on_q: bool,
) -> PromptValue {
    match ui.read_line(prompt, path_completion) {
        ReadOutcome::Line(raw) => {
            let trimmed = raw.trim().to_string();
            if cancel_on_q && trimmed.eq_ignore_ascii_case("q") {
                PromptValue::Cancelled
            } else {
                PromptValue::Value(trimmed)
            }
        }
        ReadOutcome::Interrupted => PromptValue::Cancelled,
        ReadOutcome::Eof => PromptValue::Eof,
    }
}

/// Formats a colored prompt string `❯ <label>`.
pub(crate) fn colored_prompt(label: &str) -> String {
    format!(
        "{}❯{} {}",
        crate::ui::colors::CYAN,
        crate::ui::colors::RESET,
        label
    )
}
