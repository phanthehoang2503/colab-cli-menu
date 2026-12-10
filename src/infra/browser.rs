use crate::domain::{AppError, AppResult};
use crate::ports::CommandRunner;

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn is_wsl() -> bool {
    cfg!(target_os = "linux")
        && (non_empty_env("WSL_DISTRO_NAME").is_some() || non_empty_env("WSL_INTEROP").is_some())
}

/// Extracts the first `http://` or `https://` URL from command output, stripping surrounding
/// quotes/brackets and trailing punctuation.
pub fn extract_first_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '(' | '['));
        let url_start = if let Some(idx) = trimmed.find("https://") {
            &trimmed[idx..]
        } else if let Some(idx) = trimmed.find("http://") {
            &trimmed[idx..]
        } else {
            continue;
        };

        let cleaned = url_start.trim_end_matches(|c: char| {
            matches!(c, ')' | ']' | '>' | ',' | '.' | ';' | '\'' | '"')
        });
        if cleaned.len() > "http://".len() {
            return Some(cleaned.to_string());
        }
    }
    None
}

pub fn open_url(runner: &dyn CommandRunner, url: &str) -> AppResult<()> {
    open_url_with(runner, url, cfg!(windows), is_wsl())
}

fn try_launch_capture(
    runner: &dyn CommandRunner,
    program: &str,
    args: &[&str],
    stdin_data: Option<&str>,
) -> Result<(), String> {
    match runner.run_capture(program, args, stdin_data) {
        Ok(out) if out.success() => Ok(()),
        Ok(out) => {
            let msg = out.combined_output();
            if msg.trim().is_empty() {
                Err(format!("{program} exited with code {}", out.status_code))
            } else {
                Err(format!("{program}: {}", msg.trim()))
            }
        }
        Err(e) => Err(format!("{program}: {e}")),
    }
}

fn open_url_with(
    runner: &dyn CommandRunner,
    url: &str,
    is_windows: bool,
    is_wsl_env: bool,
) -> AppResult<()> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("URL cannot be empty".to_string()));
    }

    let candidates: Vec<(&str, Vec<&str>)> = if is_windows {
        vec![("rundll32.exe", vec!["url.dll,FileProtocolHandler", trimmed])]
    } else if is_wsl_env {
        vec![
            ("wslview", vec![trimmed]),
            ("rundll32.exe", vec!["url.dll,FileProtocolHandler", trimmed]),
            ("xdg-open", vec![trimmed]),
        ]
    } else {
        vec![("xdg-open", vec![trimmed])]
    };

    let mut errors = Vec::new();
    for (program, args) in &candidates {
        match try_launch_capture(runner, program, args, None) {
            Ok(()) => return Ok(()),
            Err(err) => errors.push(err),
        }
    }

    Err(AppError::Gateway(format!(
        "Could not open URL in browser ({})",
        errors.join("; ")
    )))
}

pub fn copy_to_clipboard(runner: &dyn CommandRunner, text: &str) -> AppResult<()> {
    copy_to_clipboard_with(runner, text, cfg!(windows), is_wsl())
}

fn copy_to_clipboard_with(
    runner: &dyn CommandRunner,
    text: &str,
    is_windows: bool,
    is_wsl_env: bool,
) -> AppResult<()> {
    let candidates: Vec<(&str, Vec<&str>)> = if is_windows {
        vec![("clip", vec![])]
    } else if is_wsl_env {
        vec![("clip.exe", vec![])]
    } else {
        vec![
            ("wl-copy", vec![]),
            ("xclip", vec!["-selection", "clipboard"]),
            ("xsel", vec!["--clipboard", "--input"]),
        ]
    };

    let mut errors = Vec::new();
    for (program, args) in &candidates {
        match try_launch_capture(runner, program, args, Some(text)) {
            Ok(()) => return Ok(()),
            Err(err) => errors.push(err),
        }
    }

    Err(AppError::Gateway(format!(
        "Could not copy to clipboard ({})",
        errors.join("; ")
    )))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::CommandOutput;

    type RecordedCall = (String, Vec<String>, Option<String>);

    struct MockRunner {
        calls: Mutex<Vec<RecordedCall>>,
        results: Mutex<VecDeque<AppResult<CommandOutput>>>,
    }

    impl MockRunner {
        fn new(results: Vec<AppResult<CommandOutput>>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                results: Mutex::new(results.into()),
            }
        }

        fn ok() -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }

        fn fail(code: i32, msg: &str) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: code,
                stdout: String::new(),
                stderr: msg.to_string(),
            })
        }
    }

    impl CommandRunner for MockRunner {
        fn run_capture(
            &self,
            program: &str,
            args: &[&str],
            stdin_data: Option<&str>,
        ) -> AppResult<CommandOutput> {
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| (*s).to_string()).collect(),
                stdin_data.map(ToString::to_string),
            ));
            self.results
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(Self::ok)
        }

        fn run_interactive(&self, _program: &str, _args: &[&str]) -> AppResult<i32> {
            Ok(0)
        }

        fn run_streaming(
            &self,
            _program: &str,
            _args: &[&str],
            _stdin_data: Option<&str>,
        ) -> AppResult<i32> {
            Ok(0)
        }

        fn normalize_local_path(&self, raw: &str) -> String {
            raw.to_string()
        }
    }

    #[test]
    fn extract_first_url_strips_punctuation_and_preserves_query_strings() {
        assert_eq!(
            extract_first_url(
                "Open: (https://colab.research.google.com/drive/abc?authuser=0&usp=sharing)."
            ),
            Some("https://colab.research.google.com/drive/abc?authuser=0&usp=sharing".to_string())
        );
        assert_eq!(
            extract_first_url("TensorBoard at 'http://127.0.0.1:6006/', ready"),
            Some("http://127.0.0.1:6006/".to_string())
        );
        assert_eq!(extract_first_url("no link here"), None);
    }

    #[test]
    fn open_url_with_targets_windows_wsl_and_linux_correctly() {
        let win_runner = MockRunner::new(vec![MockRunner::ok()]);
        open_url_with(&win_runner, "https://example.com/?a=1&b=2", true, false).unwrap();
        let win_calls = win_runner.calls.lock().unwrap();
        assert_eq!(win_calls[0].0, "rundll32.exe");
        assert_eq!(
            win_calls[0].1,
            vec![
                "url.dll,FileProtocolHandler",
                "https://example.com/?a=1&b=2"
            ]
        );

        let wsl_runner = MockRunner::new(vec![
            Err(AppError::Io("wslview not found".to_string())),
            MockRunner::ok(),
        ]);
        open_url_with(&wsl_runner, "https://example.com", false, true).unwrap();
        let wsl_calls = wsl_runner.calls.lock().unwrap();
        assert_eq!(wsl_calls.len(), 2);
        assert_eq!(wsl_calls[0].0, "wslview");
        assert_eq!(wsl_calls[1].0, "rundll32.exe");

        let linux_runner = MockRunner::new(vec![MockRunner::fail(1, "no display")]);
        let err = open_url_with(&linux_runner, "https://example.com", false, false).unwrap_err();
        assert!(err.to_string().contains("xdg-open: no display"));
    }

    #[test]
    fn copy_to_clipboard_with_uses_platform_tools_and_fallbacks() {
        let win_runner = MockRunner::new(vec![MockRunner::ok()]);
        copy_to_clipboard_with(&win_runner, "hello", true, false).unwrap();
        assert_eq!(win_runner.calls.lock().unwrap()[0].0, "clip");
        assert_eq!(
            win_runner.calls.lock().unwrap()[0].2.as_deref(),
            Some("hello")
        );

        let wsl_runner = MockRunner::new(vec![MockRunner::ok()]);
        copy_to_clipboard_with(&wsl_runner, "hello", false, true).unwrap();
        assert_eq!(wsl_runner.calls.lock().unwrap()[0].0, "clip.exe");

        let linux_runner = MockRunner::new(vec![
            Err(AppError::Io("wl-copy missing".to_string())),
            MockRunner::ok(),
        ]);
        copy_to_clipboard_with(&linux_runner, "hello", false, false).unwrap();
        let linux_calls = linux_runner.calls.lock().unwrap();
        assert_eq!(linux_calls.len(), 2);
        assert_eq!(linux_calls[0].0, "wl-copy");
        assert_eq!(linux_calls[1].0, "xclip");
        assert_eq!(linux_calls[1].1, vec!["-selection", "clipboard"]);
    }
}
