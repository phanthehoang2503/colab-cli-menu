use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::domain::{AppError, AppResult, CommandOutput};
use crate::ports::CommandRunner;

pub const SSH_CONTROL_HOST: &str = "root@colab-runtime";
const CONTROL_PATH_MAX_LEN: usize = 90;

pub fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn null_known_hosts() -> &'static str {
    if cfg!(windows) {
        "nul"
    } else {
        "/dev/null"
    }
}

pub fn is_ssh_session_conflict(message: &str) -> bool {
    message.contains("429") || message.contains("Already-active SSH session")
}

fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub(crate) fn quote_proxy_arg_for(s: &str, is_windows: bool) -> String {
    if is_windows {
        let is_safe = !s.is_empty()
            && s.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'\\')
            });
        if is_safe {
            return s.to_string();
        }
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in s.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else if ch == '"' {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            } else {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
        for _ in 0..(backslashes * 2) {
            out.push('\\');
        }
        out.push('"');
        out
    } else {
        let is_safe = !s.is_empty()
            && s.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':')
            });
        if is_safe {
            s.to_string()
        } else {
            shell_single_quote(s)
        }
    }
}

fn quote_proxy_arg(s: &str) -> String {
    quote_proxy_arg_for(s, cfg!(windows))
}

fn quote_rsync_rsh_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| c.is_whitespace() || c == '\'' || c == '"')
    {
        return arg.to_string();
    }
    if !arg.contains('\'') {
        return format!("'{arg}'");
    }
    if !arg.contains('"') {
        return format!("\"{arg}\"");
    }
    format!("\"{}\"", arg.replace('"', "\\\""))
}

fn control_path_in_dir(temp_dir: &Path, session: &str) -> PathBuf {
    let filename = format!("cm-{:016x}", fnv1a_64(session));
    let candidate = temp_dir.join(&filename);
    if candidate.to_string_lossy().len() < CONTROL_PATH_MAX_LEN {
        candidate
    } else {
        PathBuf::from("/tmp").join(filename)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTransport {
    pub colab_bin: String,
    pub use_control_master: bool,
}

impl SshTransport {
    pub fn new(colab_bin: impl Into<String>) -> Self {
        Self {
            colab_bin: colab_bin.into(),
            use_control_master: true,
        }
    }

    pub fn with_control_master(colab_bin: impl Into<String>, use_control_master: bool) -> Self {
        Self {
            colab_bin: colab_bin.into(),
            use_control_master,
        }
    }

    fn control_master_enabled(&self) -> bool {
        cfg!(unix) && self.use_control_master
    }

    pub fn control_path(&self, session: &str) -> Option<PathBuf> {
        if self.control_master_enabled() {
            Some(control_path_in_dir(&std::env::temp_dir(), session))
        } else {
            None
        }
    }

    pub fn build_proxy_command(&self, session: &str) -> String {
        format!(
            "{} ssh --proxy-mode -s {}",
            quote_proxy_arg(&self.colab_bin),
            quote_proxy_arg(session)
        )
    }

    fn ssh_option_args(&self, session: &str) -> Vec<String> {
        let mut args = vec![
            "-o".to_string(),
            format!("ProxyCommand={}", self.build_proxy_command(session)),
        ];

        if let Some(ctrl_path) = self.control_path(session) {
            args.extend([
                "-o".to_string(),
                "ControlMaster=auto".to_string(),
                "-o".to_string(),
                "ControlPersist=60s".to_string(),
                "-o".to_string(),
                "ServerAliveInterval=30".to_string(),
                "-o".to_string(),
                format!("ControlPath={}", ctrl_path.display()),
            ]);
        } else {
            args.extend([
                "-o".to_string(),
                "ControlMaster=no".to_string(),
                "-o".to_string(),
                "ControlPath=none".to_string(),
            ]);
        }

        args.extend([
            "-o".to_string(),
            "StrictHostKeyChecking=no".to_string(),
            "-o".to_string(),
            format!("UserKnownHostsFile={}", null_known_hosts()),
            "-o".to_string(),
            "LogLevel=ERROR".to_string(),
        ]);

        args
    }

    pub fn base_args(&self, session: &str) -> Vec<String> {
        let mut args = self.ssh_option_args(session);
        args.push("root@colab".to_string());
        args
    }

    pub fn rsync_rsh(&self, session: &str) -> String {
        let mut parts = Vec::with_capacity(16);
        parts.push("ssh".to_string());
        for arg in self.ssh_option_args(session) {
            parts.push(quote_rsync_rsh_arg(&arg));
        }
        parts.join(" ")
    }

    /// Best-effort teardown of OpenSSH ControlMaster sockets (both per-session and `root@colab-runtime`).
    pub fn close_control_master(&self, runner: &dyn CommandRunner, session: &str) {
        if let Some(ctrl_path) = self.control_path(session) {
            let ctrl_opt = format!("ControlPath={}", ctrl_path.display());
            if let Ok(out) =
                runner.run_capture("ssh", &["-o", &ctrl_opt, "-O", "exit", "root@colab"], None)
            {
                if out.success() {
                    for _ in 0..10 {
                        match runner.run_capture(
                            "ssh",
                            &["-o", &ctrl_opt, "-O", "check", "root@colab"],
                            None,
                        ) {
                            Ok(check_out) if check_out.success() => {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            _ => break,
                        }
                    }
                }
            }
        }

        if let Ok(out) = runner.run_capture("ssh", &["-O", "exit", SSH_CONTROL_HOST], None) {
            if out.success() {
                for _ in 0..10 {
                    match runner.run_capture("ssh", &["-O", "check", SSH_CONTROL_HOST], None) {
                        Ok(check_out) if check_out.success() => {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        _ => break,
                    }
                }
            }
        }
    }

    /// Runs a remote command over SSH via `CommandRunner::run_capture`, recovering from transient
    /// Colab HTTP 429 / already-active SSH session conflicts by calling `close_control_master`
    /// once and retrying with `[500ms, 1000ms]` backoff.
    pub fn run_capture_with_retry(
        &self,
        runner: &dyn CommandRunner,
        session: &str,
        remote_cmd: &str,
    ) -> AppResult<CommandOutput> {
        const BACKOFF_MS: [u64; 2] = [500, 1000];
        let mut args = self.base_args(session);
        args.push(remote_cmd.to_string());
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
                        self.close_control_master(runner, session);
                        did_mux_exit = true;
                    }
                    std::thread::sleep(Duration::from_millis(delay_ms));
                    continue;
                }
            }

            return Err(AppError::CommandFailed {
                code: output.status_code,
                message: combined,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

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
    fn shell_single_quote_escapes_apostrophes() {
        assert_eq!(
            shell_single_quote("/content/my'dir"),
            "'/content/my'\\''dir'"
        );
    }

    #[test]
    fn null_known_hosts_matches_platform() {
        if cfg!(windows) {
            assert_eq!(null_known_hosts(), "nul");
        } else {
            assert_eq!(null_known_hosts(), "/dev/null");
        }
    }

    #[test]
    fn proxy_command_quotes_spaces_and_quotes_safely() {
        let unix_bin = quote_proxy_arg_for("/opt/my tools/colab", false);
        let unix_sess = quote_proxy_arg_for("gpu'session 1", false);
        assert_eq!(unix_bin, "'/opt/my tools/colab'");
        assert_eq!(unix_sess, "'gpu'\\''session 1'");

        let win_bin = quote_proxy_arg_for(r"C:\Program Files\Colab\colab.exe", true);
        let win_sess = quote_proxy_arg_for(r#"my "gpu""#, true);
        assert_eq!(win_bin, r#""C:\Program Files\Colab\colab.exe""#);
        assert_eq!(win_sess, r#""my \"gpu\"""#);

        let transport = SshTransport::new("/opt/my tools/colab");
        let proxy = transport.build_proxy_command("my gpu");
        if cfg!(windows) {
            assert_eq!(
                proxy,
                r#""/opt/my tools/colab" ssh --proxy-mode -s "my gpu""#
            );
        } else {
            assert_eq!(proxy, "'/opt/my tools/colab' ssh --proxy-mode -s 'my gpu'");
        }
    }

    #[test]
    fn control_path_is_short_deterministic_and_unique_per_session() {
        let p1a = control_path_in_dir(Path::new("/tmp"), "session_alpha");
        let p1b = control_path_in_dir(Path::new("/tmp"), "session_alpha");
        let p2 = control_path_in_dir(Path::new("/tmp"), "session_beta");

        assert_eq!(p1a, p1b);
        assert_ne!(p1a, p2);
        assert!(p1a.to_string_lossy().len() < CONTROL_PATH_MAX_LEN);

        let long_tmp = PathBuf::from(
            "/var/folders/12/abcdefghijklmnopqrstuvwxyz0123456789/T/extra_nested_dir_name_here",
        );
        let p_long = control_path_in_dir(&long_tmp, "session_alpha");
        assert!(p_long.to_string_lossy().len() < CONTROL_PATH_MAX_LEN);
    }

    #[test]
    fn base_args_and_rsync_rsh_respect_control_master_setting() {
        let enabled = SshTransport::with_control_master("/usr/local/bin/colab", true);
        let args = enabled.base_args("s1");
        assert_eq!(args.last().map(String::as_str), Some("root@colab"));
        assert!(args
            .windows(2)
            .any(|w| w == ["-o", &format!("UserKnownHostsFile={}", null_known_hosts())]));

        #[cfg(unix)]
        {
            assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=auto"]));
            assert!(args.windows(2).any(|w| w == ["-o", "ControlPersist=60s"]));
            assert!(args
                .windows(2)
                .any(|w| w == ["-o", "ServerAliveInterval=30"]));
            let ctrl = enabled.control_path("s1").expect("unix control path");
            assert!(ctrl.to_string_lossy().len() < CONTROL_PATH_MAX_LEN);
            assert!(args
                .windows(2)
                .any(|w| w == ["-o", &format!("ControlPath={}", ctrl.display())]));
        }

        #[cfg(windows)]
        {
            assert!(args.windows(2).any(|w| w == ["-o", "ControlMaster=no"]));
            assert!(args.windows(2).any(|w| w == ["-o", "ControlPath=none"]));
        }

        let disabled = SshTransport::with_control_master("/opt/my colab/colab", false);
        let d_args = disabled.base_args("my session");
        assert!(d_args.windows(2).any(|w| w == ["-o", "ControlMaster=no"]));
        assert!(d_args.windows(2).any(|w| w == ["-o", "ControlPath=none"]));

        let rsh = disabled.rsync_rsh("my session");
        assert!(rsh.starts_with("ssh "));
        assert!(rsh.contains("-o ControlMaster=no"));
        assert!(rsh.contains("-o ControlPath=none"));
        assert!(!rsh.contains("root@colab"));
        assert!(rsh.contains("ProxyCommand="));
    }

    #[test]
    fn run_capture_with_retry_recovers_from_429_and_closes_mux_once() {
        let err_429 = CommandOutput {
            status_code: 255,
            stdout: String::new(),
            stderr: "HTTP 429: Already-active SSH session".to_string(),
        };
        let mux_gone = CommandOutput {
            status_code: 255,
            stdout: String::new(),
            stderr: "No such file or directory".to_string(),
        };
        let ok_out = CommandOutput {
            status_code: 0,
            stdout: "ok\n".to_string(),
            stderr: String::new(),
        };

        #[cfg(unix)]
        let outputs = vec![err_429, mux_gone.clone(), mux_gone, ok_out];
        #[cfg(windows)]
        let outputs = vec![err_429, mux_gone, ok_out];

        let runner = SequenceRunner::new(outputs);
        let transport = SshTransport::new("/usr/local/bin/colab");
        let out = transport
            .run_capture_with_retry(&runner, "s1", "echo ok")
            .expect("should succeed after retry");
        assert_eq!(out.stdout, "ok\n");

        let calls = runner.calls.lock().unwrap();
        #[cfg(unix)]
        {
            assert_eq!(calls.len(), 4);
            assert!(calls[1].1.iter().any(|a| a.starts_with("ControlPath=")));
            assert_eq!(calls[2].1, vec!["-O", "exit", SSH_CONTROL_HOST]);
        }
        #[cfg(windows)]
        {
            assert_eq!(calls.len(), 3);
            assert_eq!(calls[1].1, vec!["-O", "exit", SSH_CONTROL_HOST]);
        }
    }

    #[test]
    fn run_capture_with_retry_stops_after_max_retries() {
        let err_429 = || CommandOutput {
            status_code: 255,
            stdout: String::new(),
            stderr: "429 Too Many Requests".to_string(),
        };
        let mux_gone = || CommandOutput {
            status_code: 255,
            stdout: String::new(),
            stderr: "No such file or directory".to_string(),
        };

        let outputs = vec![err_429(), mux_gone(), err_429(), err_429()];

        let runner = SequenceRunner::new(outputs);
        let transport = SshTransport::with_control_master("/usr/local/bin/colab", false);
        let err = transport
            .run_capture_with_retry(&runner, "s1", "echo ok")
            .unwrap_err();
        assert!(matches!(err, AppError::CommandFailed { code: 255, .. }));

        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[1].1, vec!["-O", "exit", SSH_CONTROL_HOST]);
        assert_ne!(calls[2].1, vec!["-O", "exit", SSH_CONTROL_HOST]);
    }
}
