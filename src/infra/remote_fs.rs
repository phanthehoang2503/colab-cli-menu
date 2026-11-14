use std::sync::Arc;

use crate::domain::{AppError, AppResult, CommandOutput, RemoteEntry};
use crate::infra::sync::shell_single_quote;
use crate::ports::{ColabGateway, CommandRunner, RemoteFileBrowser};

fn is_ssh_session_conflict(message: &str) -> bool {
    message.contains("429") || message.contains("Already-active SSH session")
}

/// Runs `ssh` via `CommandRunner::run_capture`, recovering from transient Colab HTTP 429
/// session-slot conflicts by issuing a best-effort `ssh -O exit root@colab-runtime` once
/// and retrying up to two times with short backoff.
pub(crate) fn run_ssh_capture_with_retry(
    runner: &dyn CommandRunner,
    args: &[String],
) -> AppResult<CommandOutput> {
    const BACKOFF_MS: [u64; 2] = [500, 1000];
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut did_mux_exit = false;
    let mut backoffs = BACKOFF_MS.iter().copied();

    loop {
        let output = runner.run_capture("ssh", &arg_refs, None)?;
        if output.success() {
            return Ok(output);
        }

        let combined = output.combined_output();
        if is_ssh_session_conflict(&combined) {
            if let Some(delay_ms) = backoffs.next() {
                if !did_mux_exit {
                    let _ = runner.run_capture("ssh", &["-O", "exit", "root@colab-runtime"], None);
                    did_mux_exit = true;
                }
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                continue;
            }
        }

        return Err(AppError::CommandFailed {
            code: output.status_code,
            message: combined,
        });
    }
}

pub struct DefaultRemoteFileBrowser {
    runner: Arc<dyn CommandRunner>,
    gateway: Arc<dyn ColabGateway>,
}

impl DefaultRemoteFileBrowser {
    pub fn new(runner: Arc<dyn CommandRunner>, gateway: Arc<dyn ColabGateway>) -> Self {
        Self { runner, gateway }
    }

    fn build_proxy_command(&self, session: &str) -> String {
        format!("{} ssh --proxy-mode -s {session}", self.gateway.colab_bin())
    }

    fn build_ssh_base_args(&self, session: &str) -> Vec<String> {
        vec![
            "-o".to_string(),
            format!("ProxyCommand={}", self.build_proxy_command(session)),
            "-o".to_string(),
            "ControlMaster=no".to_string(),
            "-o".to_string(),
            "ControlPath=none".to_string(),
            "-o".to_string(),
            "StrictHostKeyChecking=no".to_string(),
            "-o".to_string(),
            "UserKnownHostsFile=/dev/null".to_string(),
            "-o".to_string(),
            "LogLevel=ERROR".to_string(),
            "root@colab".to_string(),
        ]
    }

    /// Builds the remote shell command to list directory entries using `python3` and `os.scandir`.
    /// Output format per line: `<D|F>\t<size_bytes>\t<name>`
    pub fn build_list_command(remote_dir: &str) -> String {
        let py = concat!(
            "import os,sys;",
            "entries=[];",
            "it=os.scandir(sys.argv[1]);",
            "exec('for e in it:\\n try: d=e.is_dir(); s=0 if d else e.stat().st_size\\n except OSError: d=False; s=0\\n entries.append((not d,e.name.lower(),e.name,d,s))');",
            "entries.sort();",
            "exec('for _,_,n,d,s in entries: print((\"D\" if d else \"F\")+\"\\t\"+str(s)+\"\\t\"+n)')"
        );
        format!(
            "python3 -c {} {}",
            shell_single_quote(py),
            shell_single_quote(remote_dir)
        )
    }

    pub fn build_preview_command(remote_file: &str, lines: usize) -> String {
        format!("tail -n {lines} {}", shell_single_quote(remote_file))
    }

    pub fn format_size(bytes: u64) -> String {
        const KB: f64 = 1024.0;
        const MB: f64 = 1024.0 * 1024.0;
        const GB: f64 = 1024.0 * 1024.0 * 1024.0;

        let b = bytes as f64;
        if bytes < 1024 {
            format!("{bytes} B")
        } else if b < MB {
            format!("{:.1} KB", b / KB)
        } else if b < GB {
            format!("{:.1} MB", b / MB)
        } else {
            format!("{:.1} GB", b / GB)
        }
    }

    pub fn parse_entries(stdout: &str) -> Vec<RemoteEntry> {
        let mut entries: Vec<RemoteEntry> = stdout
            .lines()
            .filter_map(|line| {
                let line = line.trim_end_matches('\r');
                if line.is_empty() {
                    return None;
                }
                let mut parts = line.splitn(3, '\t');
                let kind = parts.next()?;
                let size_str = parts.next()?;
                let name = parts.next()?;
                if name.is_empty() {
                    return None;
                }
                let is_dir = kind == "D";
                let size_display = if is_dir {
                    "-".to_string()
                } else {
                    let bytes = size_str.parse::<u64>().unwrap_or(0);
                    Self::format_size(bytes)
                };
                Some(RemoteEntry {
                    name: name.to_string(),
                    is_dir,
                    size_display,
                })
            })
            .collect();

        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });

        entries
    }
}

impl RemoteFileBrowser for DefaultRemoteFileBrowser {
    fn list_entries(&self, session: &str, remote_dir: &str) -> AppResult<Vec<RemoteEntry>> {
        let mut args = self.build_ssh_base_args(session);
        args.push(Self::build_list_command(remote_dir));

        let output = run_ssh_capture_with_retry(self.runner.as_ref(), &args)?;
        Ok(Self::parse_entries(&output.stdout))
    }

    fn preview_file(&self, session: &str, remote_file: &str, lines: usize) -> AppResult<String> {
        let mut args = self.build_ssh_base_args(session);
        args.push(Self::build_preview_command(remote_file, lines));

        let output = run_ssh_capture_with_retry(self.runner.as_ref(), &args)?;
        Ok(output.stdout)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use super::DefaultRemoteFileBrowser;
    use crate::domain::{AppError, AppResult, CommandOutput, RemoteEntry};
    use crate::infra::colab_cli::ColabCliGateway;
    use crate::ports::{CommandRunner, RemoteFileBrowser};

    struct SequenceRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        outputs: Mutex<VecDeque<CommandOutput>>,
    }

    impl SequenceRunner {
        fn new(outputs: Vec<CommandOutput>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                outputs: Mutex::new(outputs.into()),
            }
        }
    }

    impl CommandRunner for SequenceRunner {
        fn run_capture(
            &self,
            program: &str,
            args: &[&str],
            _stdin_data: Option<&str>,
        ) -> AppResult<CommandOutput> {
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| (*s).to_string()).collect(),
            ));
            Ok(self
                .outputs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(CommandOutput {
                    status_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                }))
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
    fn format_size_formats_b_kb_mb_gb() {
        assert_eq!(DefaultRemoteFileBrowser::format_size(0), "0 B");
        assert_eq!(DefaultRemoteFileBrowser::format_size(512), "512 B");
        assert_eq!(DefaultRemoteFileBrowser::format_size(1024), "1.0 KB");
        assert_eq!(DefaultRemoteFileBrowser::format_size(1536), "1.5 KB");
        assert_eq!(
            DefaultRemoteFileBrowser::format_size(5 * 1024 * 1024),
            "5.0 MB"
        );
        assert_eq!(
            DefaultRemoteFileBrowser::format_size(2 * 1024 * 1024 * 1024),
            "2.0 GB"
        );
    }

    #[test]
    fn parse_entries_handles_spaces_and_sorts_dirs_first() {
        let raw = "\
F\t2048\tnotes final.txt
D\t0\tmy dataset
F\t500\ta_script.py
D\t0\tAlpha Folder
";
        let entries = DefaultRemoteFileBrowser::parse_entries(raw);
        assert_eq!(
            entries,
            vec![
                RemoteEntry {
                    name: "Alpha Folder".to_string(),
                    is_dir: true,
                    size_display: "-".to_string(),
                },
                RemoteEntry {
                    name: "my dataset".to_string(),
                    is_dir: true,
                    size_display: "-".to_string(),
                },
                RemoteEntry {
                    name: "a_script.py".to_string(),
                    is_dir: false,
                    size_display: "500 B".to_string(),
                },
                RemoteEntry {
                    name: "notes final.txt".to_string(),
                    is_dir: false,
                    size_display: "2.0 KB".to_string(),
                },
            ]
        );
    }

    #[test]
    fn parse_entries_skips_blank_and_malformed_lines() {
        let raw = "\nmalformed_line\r\nF\t1048576\tmodel weights.bin\r\n";
        let entries = DefaultRemoteFileBrowser::parse_entries(raw);
        assert_eq!(
            entries,
            vec![RemoteEntry {
                name: "model weights.bin".to_string(),
                is_dir: false,
                size_display: "1.0 MB".to_string(),
            }]
        );
    }

    #[test]
    fn build_commands_quote_paths_with_spaces_and_apostrophes() {
        let list_cmd = DefaultRemoteFileBrowser::build_list_command("/content/my'dir/sub dir");
        assert!(list_cmd.starts_with("python3 -c "));
        assert!(list_cmd.ends_with("'/content/my'\\''dir/sub dir'"));

        let preview_cmd =
            DefaultRemoteFileBrowser::build_preview_command("/content/train's log.txt", 40);
        assert_eq!(preview_cmd, "tail -n 40 '/content/train'\\''s log.txt'");
    }

    #[test]
    fn build_ssh_base_args_disables_control_master() {
        let runner = Arc::new(SequenceRunner::new(Vec::new()));
        let gw = Arc::new(ColabCliGateway::with_binaries(
            runner.clone(),
            "/usr/local/bin/colab",
            "python3",
        ));
        let browser = DefaultRemoteFileBrowser::new(runner, gw);
        let args = browser.build_ssh_base_args("s1");

        assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=no"]));
        assert!(args.windows(2).any(|w| w == ["-o", "ControlPath=none"]));
        assert_eq!(args.last().map(String::as_str), Some("root@colab"));
    }

    #[test]
    fn list_entries_recovers_from_429_with_mux_exit_and_retry() {
        let runner = Arc::new(SequenceRunner::new(vec![
            CommandOutput {
                status_code: 255,
                stdout: String::new(),
                stderr: "HTTP 429: Already-active SSH session".to_string(),
            },
            CommandOutput {
                status_code: 255,
                stdout: String::new(),
                stderr: "No such file or directory".to_string(),
            },
            CommandOutput {
                status_code: 0,
                stdout: "F\t12\ttrain.py\n".to_string(),
                stderr: String::new(),
            },
        ]));
        let gw = Arc::new(ColabCliGateway::with_binaries(
            runner.clone(),
            "/usr/local/bin/colab",
            "python3",
        ));
        let browser = DefaultRemoteFileBrowser::new(runner.clone(), gw);

        let entries = browser.list_entries("s1", "/content").unwrap();
        assert_eq!(
            entries,
            vec![RemoteEntry {
                name: "train.py".to_string(),
                is_dir: false,
                size_display: "12 B".to_string(),
            }]
        );

        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, "ssh");
        assert_eq!(calls[1].1, vec!["-O", "exit", "root@colab-runtime"]);
        assert_eq!(calls[2].0, "ssh");
    }

    #[test]
    fn preview_file_stops_after_max_429_retries_and_only_exits_mux_once() {
        let err_out = || CommandOutput {
            status_code: 255,
            stdout: String::new(),
            stderr: "429 Too Many Requests".to_string(),
        };
        let runner = Arc::new(SequenceRunner::new(vec![
            err_out(),
            CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            },
            err_out(),
            err_out(),
        ]));
        let gw = Arc::new(ColabCliGateway::with_binaries(
            runner.clone(),
            "/usr/local/bin/colab",
            "python3",
        ));
        let browser = DefaultRemoteFileBrowser::new(runner.clone(), gw);

        let err = browser
            .preview_file("s1", "/content/a.log", 20)
            .unwrap_err();
        assert!(matches!(err, AppError::CommandFailed { code: 255, .. }));

        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[1].1, vec!["-O", "exit", "root@colab-runtime"]);
        assert_ne!(calls[2].1, vec!["-O", "exit", "root@colab-runtime"]);
    }
}
