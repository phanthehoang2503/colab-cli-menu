use std::io::Write;
use std::process::{Command, ExitStatus, Stdio};

use crate::domain::{AppError, AppResult, CommandOutput};
use crate::ports::CommandRunner;

#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessRunner;

impl ProcessRunner {
    pub fn new() -> Self {
        Self
    }
}

fn exit_code_from_status(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

impl CommandRunner for ProcessRunner {
    fn run_capture(
        &self,
        program: &str,
        args: &[&str],
        stdin_data: Option<&str>,
    ) -> AppResult<CommandOutput> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());

        if stdin_data.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| AppError::Io(format!("Failed to execute command '{program}': {e}")))?;

        if let Some(data) = stdin_data {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(data.as_bytes())?;
            }
        }

        let output = child.wait_with_output()?;
        Ok(CommandOutput {
            status_code: exit_code_from_status(output.status),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn run_interactive(&self, program: &str, args: &[&str]) -> AppResult<i32> {
        let status = Command::new(program)
            .args(args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|e| AppError::Io(format!("Failed to execute command '{program}': {e}")))?;

        Ok(exit_code_from_status(status))
    }

    fn run_streaming(
        &self,
        program: &str,
        args: &[&str],
        stdin_data: Option<&str>,
    ) -> AppResult<i32> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        if stdin_data.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::inherit());
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| AppError::Io(format!("Failed to execute command '{program}': {e}")))?;

        if let Some(data) = stdin_data {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(data.as_bytes())?;
            }
        }

        let status = child.wait()?;
        Ok(exit_code_from_status(status))
    }

    fn normalize_local_path(&self, raw: &str) -> String {
        normalize_local_path(raw)
    }
}

fn is_windows_or_unc_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let is_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let is_unc = path.starts_with("\\\\");
    is_drive || is_unc
}

pub fn normalize_local_path(raw: &str) -> String {
    normalize_local_path_with(raw, |win_path| {
        Command::new("wslpath")
            .args(["-u", win_path])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    })
}

fn normalize_local_path_with<F>(raw: &str, wslpath_fn: F) -> String
where
    F: FnOnce(&str) -> Option<String>,
{
    let cleaned: String = raw.chars().filter(|&c| c != '\r' && c != '\n').collect();
    let mut s = cleaned.trim().to_string();

    loop {
        if s.len() >= 2
            && ((s.starts_with('"') && s.ends_with('"'))
                || (s.starts_with('\'') && s.ends_with('\'')))
        {
            s = s[1..s.len() - 1].trim().to_string();
        } else {
            break;
        }
    }

    if s.is_empty() {
        return String::new();
    }

    if is_windows_or_unc_path(&s) {
        if let Some(converted) = wslpath_fn(&s) {
            s = converted;
        }
    }

    if s == "~" || s.starts_with("~/") {
        if let Ok(home) = std::env::var("HOME") {
            let home_trimmed = home.trim_end_matches('/');
            if s == "~" {
                s = home_trimmed.to_string();
            } else {
                s = format!("{home_trimmed}{}", &s[1..]);
            }
        }
    }

    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_empty_and_whitespace() {
        assert_eq!(normalize_local_path(""), "");
        assert_eq!(normalize_local_path("   \r\n\t "), "");
        assert_eq!(normalize_local_path("\"\""), "");
        assert_eq!(normalize_local_path("''"), "");
    }

    #[test]
    fn normalize_strips_matching_quotes_and_newlines() {
        assert_eq!(
            normalize_local_path("  \"/tmp/my file.txt\"\r\n"),
            "/tmp/my file.txt"
        );
        assert_eq!(normalize_local_path("'/home/user/data'"), "/home/user/data");
        assert_eq!(normalize_local_path("\"'/tmp/nested'\""), "/tmp/nested");
    }

    #[test]
    fn normalize_expands_tilde_using_home() {
        let home = std::env::var("HOME").unwrap_or_default();
        if !home.is_empty() {
            let expected = format!("{}/projects/app", home.trim_end_matches('/'));
            assert_eq!(normalize_local_path("~/projects/app"), expected);
            assert_eq!(normalize_local_path("~"), home.trim_end_matches('/'));
        }
    }

    #[test]
    fn normalize_converts_windows_and_unc_paths_via_wslpath() {
        let converted = normalize_local_path_with(r#""D:\Work\data\file.csv""#, |p| {
            assert_eq!(p, r"D:\Work\data\file.csv");
            Some("/mnt/d/Work/data/file.csv".to_string())
        });
        assert_eq!(converted, "/mnt/d/Work/data/file.csv");

        let unc = normalize_local_path_with(r"\\server\share\dir", |p| {
            assert_eq!(p, r"\\server\share\dir");
            Some("/mnt/share/dir".to_string())
        });
        assert_eq!(unc, "/mnt/share/dir");
    }

    #[test]
    fn normalize_keeps_windows_path_if_wslpath_unavailable() {
        let unchanged = normalize_local_path_with(r"C:\Users\test", |_| None);
        assert_eq!(unchanged, r"C:\Users\test");
    }

    #[test]
    fn process_runner_capture_echo_and_stdin() {
        let runner = ProcessRunner::new();
        let out = runner
            .run_capture("sh", &["-c", "cat"], Some("hello colab\n"))
            .expect("sh cat should run");
        assert!(out.success());
        assert_eq!(out.stdout, "hello colab\n");
    }

    #[test]
    fn process_runner_streaming_exit_code() {
        let runner = ProcessRunner::new();
        assert_eq!(
            runner.run_streaming("sh", &["-c", "exit 0"], None).unwrap(),
            0
        );
        assert_eq!(
            runner.run_streaming("sh", &["-c", "exit 7"], None).unwrap(),
            7
        );
    }
}
