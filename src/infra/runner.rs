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

        let (output_res, writer_res) = std::thread::scope(|s| {
            let writer = stdin_data.and_then(|data| {
                child.stdin.take().map(|mut pipe| {
                    s.spawn(move || -> std::io::Result<()> {
                        match pipe.write_all(data.as_bytes()) {
                            Ok(()) => Ok(()),
                            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                            Err(e) => Err(e),
                        }
                    })
                })
            });

            let output_res = child.wait_with_output();
            let writer_res = writer.map(|handle| {
                handle
                    .join()
                    .map_err(|_| std::io::Error::other("stdin writer thread panicked"))
                    .and_then(|res| res)
            });
            (output_res, writer_res)
        });

        let output = output_res?;
        if let Some(res) = writer_res {
            res?;
        }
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

fn resolve_home_dir() -> Option<String> {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
}

pub fn normalize_local_path(raw: &str) -> String {
    #[cfg(windows)]
    {
        normalize_local_path_with(raw, |_| None, resolve_home_dir())
    }
    #[cfg(not(windows))]
    {
        normalize_local_path_with(
            raw,
            |win_path| {
                Command::new("wslpath")
                    .args(["-u", win_path])
                    .output()
                    .ok()
                    .filter(|out| out.status.success())
                    .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                    .filter(|s| !s.is_empty())
            },
            resolve_home_dir(),
        )
    }
}

fn normalize_local_path_with<F>(raw: &str, wslpath_fn: F, home_dir: Option<String>) -> String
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

    let is_tilde_path = s == "~" || s.starts_with("~/") || (cfg!(windows) && s.starts_with("~\\"));
    if is_tilde_path {
        if let Some(home) = home_dir {
            let home_trimmed = home.trim_end_matches(['/', '\\']);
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
    fn normalize_expands_tilde_using_home_or_userprofile() {
        let expanded = normalize_local_path_with(
            "~/projects/app",
            |_| None,
            Some("/home/tester/".to_string()),
        );
        assert_eq!(expanded, "/home/tester/projects/app");

        let root_tilde =
            normalize_local_path_with("~", |_| None, Some(r"C:\Users\alice\".to_string()));
        assert_eq!(root_tilde, r"C:\Users\alice");

        if let Some(home) = resolve_home_dir() {
            let home_trimmed = home.trim_end_matches(['/', '\\']);
            let expected = format!("{home_trimmed}/projects/app");
            assert_eq!(normalize_local_path("~/projects/app"), expected);
            assert_eq!(normalize_local_path("~"), home_trimmed);
        }
    }

    #[test]
    fn normalize_converts_windows_and_unc_paths_via_wslpath() {
        let converted = normalize_local_path_with(
            r#""D:\Work\data\file.csv""#,
            |p| {
                assert_eq!(p, r"D:\Work\data\file.csv");
                Some("/mnt/d/Work/data/file.csv".to_string())
            },
            None,
        );
        assert_eq!(converted, "/mnt/d/Work/data/file.csv");

        let unc = normalize_local_path_with(
            r"\\server\share\dir",
            |p| {
                assert_eq!(p, r"\\server\share\dir");
                Some("/mnt/share/dir".to_string())
            },
            None,
        );
        assert_eq!(unc, "/mnt/share/dir");
    }

    #[test]
    fn normalize_keeps_windows_path_if_wslpath_unavailable() {
        let unchanged = normalize_local_path_with(r"C:\Users\test", |_| None, None);
        assert_eq!(unchanged, r"C:\Users\test");
    }

    #[test]
    fn process_runner_capture_echo_and_stdin() {
        let runner = ProcessRunner::new();
        #[cfg(unix)]
        let out = runner
            .run_capture("sh", &["-c", "cat"], Some("hello colab\n"))
            .expect("sh cat should run");
        #[cfg(windows)]
        let out = runner
            .run_capture("cmd", &["/C", "findstr \".*\""], Some("hello colab\n"))
            .expect("cmd findstr should run");

        assert!(out.success());
        assert_eq!(out.stdout.trim_end_matches(['\r', '\n']), "hello colab");
    }

    #[test]
    fn process_runner_capture_large_stdin_no_deadlock() {
        let runner = ProcessRunner::new();
        let line = "0123456789abcdef".repeat(4); // 64 bytes
        let payload = format!("{line}\n").repeat(4096); // ~264 KB > OS pipe buffer

        #[cfg(unix)]
        let out = runner
            .run_capture("sh", &["-c", "cat"], Some(&payload))
            .expect("sh cat should handle large stdin without deadlock");
        #[cfg(windows)]
        let out = runner
            .run_capture("cmd", &["/C", "findstr \".*\""], Some(&payload))
            .expect("cmd findstr should handle large stdin without deadlock");

        assert!(out.success());
        assert_eq!(out.stdout.lines().count(), 4096);
    }

    #[test]
    fn process_runner_streaming_exit_code() {
        let runner = ProcessRunner::new();
        #[cfg(unix)]
        {
            assert_eq!(
                runner.run_streaming("sh", &["-c", "exit 0"], None).unwrap(),
                0
            );
            assert_eq!(
                runner.run_streaming("sh", &["-c", "exit 7"], None).unwrap(),
                7
            );
        }
        #[cfg(windows)]
        {
            assert_eq!(
                runner
                    .run_streaming("cmd", &["/C", "exit 0"], None)
                    .unwrap(),
                0
            );
            assert_eq!(
                runner
                    .run_streaming("cmd", &["/C", "exit 7"], None)
                    .unwrap(),
                7
            );
        }
    }
}
