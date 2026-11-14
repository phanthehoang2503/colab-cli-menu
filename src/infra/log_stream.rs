use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::domain::{AppError, AppResult};
use crate::infra::sync::{get_or_init_ctrlc_flag, shell_single_quote};
use crate::ports::{ColabGateway, CommandRunner, LogStreamService, TerminalUi};

pub struct DefaultLogStreamService {
    runner: Arc<dyn CommandRunner>,
    gateway: Arc<dyn ColabGateway>,
}

impl DefaultLogStreamService {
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

    pub fn build_list_logs_command() -> &'static str {
        "find /content -maxdepth 3 -type f \\( -name '*.log' -o -name 'nohup.out' \\) 2>/dev/null | head -n 10"
    }

    pub fn build_tail_command(remote_log: &str, tail_lines: usize) -> String {
        let escaped = shell_single_quote(remote_log);
        format!("tail -n {tail_lines} -F {escaped}")
    }
}

impl LogStreamService for DefaultLogStreamService {
    fn list_remote_logs(&self, session: &str) -> AppResult<Vec<String>> {
        let mut args = self.build_ssh_base_args(session);
        args.push(Self::build_list_logs_command().to_string());

        let Ok(output) =
            crate::infra::remote_fs::run_ssh_capture_with_retry(self.runner.as_ref(), &args)
        else {
            return Ok(Vec::new());
        };

        let logs = output
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToString::to_string)
            .collect();
        Ok(logs)
    }

    fn stream_remote_log(
        &self,
        session: &str,
        remote_log: &str,
        local_save_path: Option<&Path>,
        tail_lines: usize,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()> {
        let tail_cmd = Self::build_tail_command(remote_log, tail_lines);
        let mut args = self.build_ssh_base_args(session);
        args.push(tail_cmd);

        if local_save_path.is_none() {
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let rc = self.runner.run_interactive("ssh", &arg_refs)?;
            if rc == 0 || rc == 130 || rc == 255 {
                return Ok(());
            }
            return Err(AppError::CommandFailed {
                code: rc,
                message: format!("Log stream exited with error code {rc}"),
            });
        }

        let save_path = local_save_path.expect("checked is_some");
        if let Some(parent) = save_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| AppError::Io(format!("Failed to create log directory: {e}")))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(save_path)
            .map_err(|e| AppError::Io(format!("Failed to open local log file: {e}")))?;

        let interrupted = get_or_init_ctrlc_flag()?;
        interrupted.store(false, Ordering::SeqCst);

        let mut child = Command::new("ssh")
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| AppError::Io(format!("Failed to start ssh for log streaming: {e}")))?;

        if let Some(stdout) = child.stdout.take() {
            let reader = BufReader::new(stdout);
            for line_res in reader.lines() {
                if interrupted.load(Ordering::SeqCst) {
                    break;
                }
                match line_res {
                    Ok(line) => {
                        ui.println(&line);
                        let _ = writeln!(file, "{line}");
                        let _ = file.flush();
                    }
                    Err(_) => break,
                }
            }
        }

        if interrupted.load(Ordering::SeqCst) {
            let _ = child.kill();
        }
        let status = child
            .wait()
            .map_err(|e| AppError::Io(format!("Failed to wait for ssh process: {e}")))?;
        let rc = status.code().unwrap_or(130);

        if interrupted.load(Ordering::SeqCst) || rc == 0 || rc == 130 || rc == 255 {
            Ok(())
        } else {
            Err(AppError::CommandFailed {
                code: rc,
                message: format!("Log stream exited with error code {rc}"),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DefaultLogStreamService;

    #[test]
    fn tail_command_quotes_remote_path_safely() {
        let cmd = DefaultLogStreamService::build_tail_command("/content/my'log.txt", 100);
        assert_eq!(cmd, "tail -n 100 -F '/content/my'\\''log.txt'");
    }

    #[test]
    fn list_logs_command_searches_content_logs() {
        let cmd = DefaultLogStreamService::build_list_logs_command();
        assert!(cmd.contains("/content"));
        assert!(cmd.contains("*.log"));
        assert!(cmd.contains("nohup.out"));
    }

    #[test]
    fn build_ssh_base_args_disables_control_master() {
        use crate::domain::{AppResult, CommandOutput};
        use crate::infra::colab_cli::ColabCliGateway;
        use crate::ports::CommandRunner;
        use std::sync::Arc;

        struct DummyRunner;
        impl CommandRunner for DummyRunner {
            fn run_capture(
                &self,
                _p: &str,
                _a: &[&str],
                _s: Option<&str>,
            ) -> AppResult<CommandOutput> {
                unreachable!()
            }
            fn run_interactive(&self, _p: &str, _a: &[&str]) -> AppResult<i32> {
                unreachable!()
            }
            fn run_streaming(&self, _p: &str, _a: &[&str], _s: Option<&str>) -> AppResult<i32> {
                unreachable!()
            }
            fn normalize_local_path(&self, raw: &str) -> String {
                raw.to_string()
            }
        }

        let runner = Arc::new(DummyRunner);
        let gw = Arc::new(ColabCliGateway::with_binaries(
            runner.clone(),
            "/usr/local/bin/colab",
            "python3",
        ));
        let svc = DefaultLogStreamService::new(runner, gw);
        let args = svc.build_ssh_base_args("s1");
        assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=no"]));
        assert!(args.windows(2).any(|w| w == ["-o", "ControlPath=none"]));
        assert_eq!(args.last().map(String::as_str), Some("root@colab"));
    }
}
