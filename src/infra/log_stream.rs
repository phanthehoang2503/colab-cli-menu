use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use crate::domain::{AppError, AppResult};
use crate::infra::ssh::{shell_single_quote, SshTransport};
use crate::infra::sync::get_or_init_ctrlc_flag;
use crate::ports::{ColabGateway, CommandRunner, LogStreamService, TerminalUi};

pub struct DefaultLogStreamService {
    runner: Arc<dyn CommandRunner>,
    gateway: Arc<dyn ColabGateway>,
}

impl DefaultLogStreamService {
    pub fn new(runner: Arc<dyn CommandRunner>, gateway: Arc<dyn ColabGateway>) -> Self {
        Self { runner, gateway }
    }

    fn ssh_transport(&self) -> SshTransport {
        SshTransport::new(self.gateway.colab_bin())
    }

    pub fn build_list_logs_command() -> &'static str {
        "find /content -maxdepth 3 -type f \\( -name '*.log' -o -name 'nohup.out' \\) 2>/dev/null | head -n 10"
    }

    pub fn build_tail_command(remote_log: &str, tail_lines: usize) -> String {
        let escaped = shell_single_quote(remote_log);
        format!("tail -n {tail_lines} -F {escaped}")
    }
}

fn stream_child_output(
    mut child: Child,
    file: &mut dyn Write,
    interrupted: &AtomicBool,
    ui: &mut dyn TerminalUi,
) -> AppResult<()> {
    let (tx, rx) = mpsc::channel::<std::io::Result<String>>();
    let reader_handle = child.stdout.take().map(|stdout| {
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line_res in reader.lines() {
                if tx.send(line_res).is_err() {
                    break;
                }
            }
        })
    });

    loop {
        if interrupted.load(Ordering::SeqCst) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(line)) => {
                ui.println(&line);
                let _ = writeln!(file, "{line}");
                let _ = file.flush();
            }
            Ok(Err(_)) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    drop(rx);
    let was_interrupted = interrupted.load(Ordering::SeqCst);
    if was_interrupted {
        let _ = child.kill();
    }
    let status = child
        .wait()
        .map_err(|e| AppError::Io(format!("Failed to wait for ssh process: {e}")))?;
    if !was_interrupted {
        if let Some(handle) = reader_handle {
            let _ = handle.join();
        }
    }
    let rc = status.code().unwrap_or(130);

    if was_interrupted || rc == 0 || rc == 130 || rc == 255 {
        Ok(())
    } else {
        Err(AppError::CommandFailed {
            code: rc,
            message: format!("Log stream exited with error code {rc}"),
        })
    }
}

impl LogStreamService for DefaultLogStreamService {
    fn list_remote_logs(&self, session: &str) -> AppResult<Vec<String>> {
        let output = self.ssh_transport().run_capture_with_retry(
            self.runner.as_ref(),
            session,
            Self::build_list_logs_command(),
        )?;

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
        let mut args = self.ssh_transport().base_args(session);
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

        let child = Command::new("ssh")
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| AppError::Io(format!("Failed to start ssh for log streaming: {e}")))?;

        stream_child_output(child, &mut file, interrupted.as_ref(), ui)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{CommandOutput, MenuSelection, MenuSpec, ReadOutcome, StatusBanner};
    use crate::infra::colab_cli::ColabCliGateway;

    struct DummyRunner {
        capture_out: CommandOutput,
    }

    impl CommandRunner for DummyRunner {
        fn run_capture(&self, _p: &str, _a: &[&str], _s: Option<&str>) -> AppResult<CommandOutput> {
            Ok(self.capture_out.clone())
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

    struct DummyUi {
        lines: Vec<String>,
    }

    impl TerminalUi for DummyUi {
        fn clear_screen(&mut self) {}
        fn draw_box_header(&mut self, _title: &str) {}
        fn draw_inner_divider(&mut self) {}
        fn draw_menu_separator(&mut self, _status: Option<&StatusBanner>) {}
        fn show_loading(&mut self, _message: &str) {}
        fn clear_loading(&mut self) {}
        fn println(&mut self, text: &str) {
            self.lines.push(text.to_string());
        }
        fn eprintln(&mut self, _text: &str) {}
        fn read_line(&mut self, _prompt: &str, _path_completion: bool) -> ReadOutcome {
            ReadOutcome::Eof
        }
        fn select_menu(&mut self, _spec: &MenuSpec) -> MenuSelection {
            MenuSelection::Back
        }
        fn confirm(&mut self, _prompt: &str, _default: bool) -> Option<bool> {
            None
        }
        fn wait_for_key(&mut self, _hint: &str) {}
    }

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
    fn list_remote_logs_propagates_errors_instead_of_swallowing() {
        let runner = Arc::new(DummyRunner {
            capture_out: CommandOutput {
                status_code: 255,
                stdout: String::new(),
                stderr: "Permission denied".to_string(),
            },
        });
        let gw = Arc::new(ColabCliGateway::with_binaries(
            runner.clone(),
            "/usr/local/bin/colab",
            "python3",
        ));
        let svc = DefaultLogStreamService::new(runner, gw);
        let err = svc.list_remote_logs("s1").unwrap_err();
        assert!(matches!(
            err,
            AppError::CommandFailed { code: 255, ref message } if message.contains("Permission denied")
        ));
    }

    #[test]
    fn ssh_transport_uses_gateway_colab_bin() {
        let runner = Arc::new(DummyRunner {
            capture_out: CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            },
        });
        let gw = Arc::new(ColabCliGateway::with_binaries(
            runner.clone(),
            "/usr/local/bin/colab",
            "python3",
        ));
        let svc = DefaultLogStreamService::new(runner, gw);
        let args = svc.ssh_transport().base_args("s1");
        assert!(args
            .iter()
            .any(|a| a == "ProxyCommand=/usr/local/bin/colab ssh --proxy-mode -s s1"));
        assert_eq!(args.last().map(String::as_str), Some("root@colab"));
    }

    #[test]
    fn stream_child_output_exits_promptly_on_interrupt_when_idle() {
        #[cfg(unix)]
        let child = Command::new("sh")
            .args(["-c", "echo first_line; exec sleep 10"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let child = Command::new("cmd")
            .args(["/C", "echo first_line & ping -n 11 127.0.0.1 >nul"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let interrupted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&interrupted);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
        });

        let mut buf: Vec<u8> = Vec::new();
        let mut ui = DummyUi { lines: Vec::new() };
        let start = std::time::Instant::now();
        let res = stream_child_output(child, &mut buf, interrupted.as_ref(), &mut ui);
        let elapsed = start.elapsed();
        trigger.join().unwrap();

        assert!(res.is_ok());
        assert!(
            elapsed < Duration::from_secs(3),
            "stream_child_output should exit promptly on interrupt, took {elapsed:?}"
        );
        assert_eq!(ui.lines, vec!["first_line".to_string()]);
        assert_eq!(String::from_utf8_lossy(&buf).trim(), "first_line");
    }
}
