use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;

use crate::domain::{AppError, AppResult, CommandOutput, NewSessionConfig, SessionInfo, TokenInfo};
use crate::ports::{ColabGateway, CommandRunner};

const DEFAULT_COLAB_BIN: &str = "/home/hoang/.local/bin/colab";
const DEFAULT_UV_PYTHON_BIN: &str = "/home/hoang/.local/share/uv/tools/google-colab-cli/bin/python";
const SSH_CONTROL_HOST: &str = "root@colab-runtime";

const SYNC_SESSIONS_PY: &str = r#"
from colab_cli.common import state
from colab_cli.state import SessionState

try:
    sessions, assignments = state.sync_sessions()
    by_endpoint = {s.endpoint: s for s in sessions.values()}
    assigned_endpoints = {a.endpoint: a for a in assignments}

    idx = 1
    for a in assignments:
        if a.endpoint not in by_endpoint:
            auto_name = f"session_{idx}"
            while auto_name in sessions:
                idx += 1
                auto_name = f"session_{idx}"
            s = SessionState(
                name=auto_name,
                token=a.runtime_proxy_info.token if hasattr(a, "runtime_proxy_info") else "",
                url=a.runtime_proxy_info.url if hasattr(a, "runtime_proxy_info") else "",
                endpoint=a.endpoint,
                token_expires_at=a.runtime_proxy_info.expires_at() if hasattr(a.runtime_proxy_info, "expires_at") else None,
                variant=a.variant.name if hasattr(a.variant, "name") else "DEFAULT",
                accelerator=a.accelerator.value if hasattr(a.accelerator, "value") else "NONE",
                machine_shape=a.machine_shape.name if hasattr(a.machine_shape, "name") else "STANDARD",
            )
            state.store.add(s)
            sessions[auto_name] = s
            by_endpoint[a.endpoint] = s

    for name, s in sessions.items():
        if s.endpoint in assigned_endpoints:
            a = assigned_endpoints[s.endpoint]
            acc = a.accelerator.value if hasattr(a, "accelerator") else s.accelerator
            shape = a.machine_shape.name if hasattr(a, "machine_shape") and hasattr(a.machine_shape, "name") else s.machine_shape
            print(f"{name}|{acc}|{shape}|{s.endpoint}")
except Exception as e:
    msg = str(e).replace("\n", " ").strip() or type(e).__name__
    print(f"ERR|{msg}")
"#;

const FETCH_TOKEN_INFO_PY: &str = r#"
import json, os

has_token = False
account = None
expiry = None

try:
    import keyring
    t = keyring.get_password("google-colab-cli", "oauth_token")
    if t:
        data = json.loads(t)
        has_token = True
        account = data.get("account") or None
        expiry = data.get("expiry") or None
except Exception:
    pass

if not has_token:
    legacy = os.path.expanduser("~/.config/colab-cli/token.json")
    if os.path.exists(legacy):
        try:
            with open(legacy) as f:
                data = json.load(f)
            has_token = True
            account = data.get("account") or None
            expiry = data.get("expiry") or None
        except Exception:
            pass

print(json.dumps({"exists": has_token, "account": account, "expiry": expiry}))
"#;

const DELETE_TOKEN_PY: &str = r#"
import os

try:
    import keyring
    keyring.delete_password("google-colab-cli", "oauth_token")
except Exception:
    pass

legacy = os.path.expanduser("~/.config/colab-cli/token.json")
if os.path.exists(legacy):
    try:
        os.remove(legacy)
    except Exception:
        pass
"#;

#[derive(Debug, Deserialize)]
struct RawTokenInfo {
    exists: bool,
    account: Option<String>,
    expiry: Option<String>,
}

pub struct ColabCliGateway {
    runner: Arc<dyn CommandRunner>,
    colab_bin: String,
    python_bin: String,
}

impl ColabCliGateway {
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        let colab_bin = resolve_colab_bin();
        let python_bin = resolve_python_bin();
        Self {
            runner,
            colab_bin,
            python_bin,
        }
    }

    pub fn with_binaries(
        runner: Arc<dyn CommandRunner>,
        colab_bin: impl Into<String>,
        python_bin: impl Into<String>,
    ) -> Self {
        Self {
            runner,
            colab_bin: colab_bin.into(),
            python_bin: python_bin.into(),
        }
    }

    /// Best-effort teardown of any OpenSSH ControlMaster socket spawned by `colab ssh`.
    fn cleanup_ssh_control_master(&self) {
        let _ = self
            .runner
            .run_capture("ssh", &["-O", "exit", SSH_CONTROL_HOST], None);

        for _ in 0..10 {
            match self
                .runner
                .run_capture("ssh", &["-O", "check", SSH_CONTROL_HOST], None)
            {
                Ok(out) if out.success() => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                _ => break,
            }
        }
    }
}

fn find_in_path(binary: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn resolve_colab_bin() -> String {
    if let Some(found) = find_in_path("colab") {
        return found;
    }
    if let Ok(home) = std::env::var("HOME") {
        let home_colab = Path::new(&home).join(".local/bin/colab");
        if home_colab.is_file() {
            return home_colab.to_string_lossy().into_owned();
        }
    }
    DEFAULT_COLAB_BIN.to_string()
}

fn resolve_python_bin() -> String {
    if Path::new(DEFAULT_UV_PYTHON_BIN).is_file() {
        return DEFAULT_UV_PYTHON_BIN.to_string();
    }
    if let Some(found) = find_in_path("python3") {
        return found;
    }
    "python3".to_string()
}

impl ColabGateway for ColabCliGateway {
    fn colab_bin(&self) -> &str {
        &self.colab_bin
    }

    fn get_active_sessions(&self) -> AppResult<Vec<SessionInfo>> {
        let out = self
            .runner
            .run_capture(&self.python_bin, &["-c", SYNC_SESSIONS_PY], None)?;

        if !out.success() {
            let msg = out.combined_output();
            return Err(AppError::Gateway(if msg.trim().is_empty() {
                format!("Failed to sync sessions (exit code {})", out.status_code)
            } else {
                msg.trim().to_string()
            }));
        }

        let mut sessions = Vec::new();
        for line in out.stdout.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(err_msg) = trimmed.strip_prefix("ERR|") {
                return Err(AppError::Gateway(err_msg.trim().to_string()));
            }
            let parts: Vec<&str> = trimmed.splitn(4, '|').collect();
            if parts.len() == 4 {
                sessions.push(SessionInfo {
                    name: parts[0].to_string(),
                    accelerator: parts[1].to_string(),
                    machine_shape: parts[2].to_string(),
                    endpoint: parts[3].to_string(),
                });
            }
        }

        Ok(sessions)
    }

    fn fetch_token_info(&self) -> AppResult<TokenInfo> {
        let out = self
            .runner
            .run_capture(&self.python_bin, &["-c", FETCH_TOKEN_INFO_PY], None)?;

        if !out.success() {
            return Err(AppError::Gateway(format!(
                "Failed to check token: {}",
                out.combined_output().trim()
            )));
        }

        let json_line = out
            .stdout
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .ok_or_else(|| AppError::Gateway("No token data received".to_string()))?;

        let parsed: RawTokenInfo = serde_json::from_str(json_line)
            .map_err(|e| AppError::Gateway(format!("Failed to parse token JSON: {e}")))?;

        Ok(TokenInfo {
            exists: parsed.exists,
            account: parsed.account,
            expiry: parsed.expiry,
        })
    }

    fn delete_saved_token(&self) -> AppResult<()> {
        let out = self
            .runner
            .run_capture(&self.python_bin, &["-c", DELETE_TOKEN_PY], None)?;

        if !out.success() {
            return Err(AppError::Gateway(format!(
                "Failed to delete token: {}",
                out.combined_output().trim()
            )));
        }
        Ok(())
    }

    fn list_sessions_interactive(&self) -> AppResult<i32> {
        self.runner.run_interactive(&self.colab_bin, &["sessions"])
    }

    fn new_session(&self, config: &NewSessionConfig) -> AppResult<i32> {
        let mut args: Vec<&str> = vec!["new"];
        if let Some(name) = config.name.as_deref() {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                args.push("-s");
                args.push(trimmed);
            }
        }
        args.extend_from_slice(config.hardware.cli_args());
        if config.high_mem && config.hardware.supports_high_mem() {
            args.push("--high-mem");
        }
        self.runner.run_interactive(&self.colab_bin, &args)
    }

    fn stop_session(&self, session: &str) -> AppResult<i32> {
        self.runner
            .run_interactive(&self.colab_bin, &["stop", "-s", session])
    }

    fn restart_kernel(&self, session: &str) -> AppResult<i32> {
        self.runner
            .run_interactive(&self.colab_bin, &["restart-kernel", "-s", session])
    }

    fn status(&self, session: &str) -> AppResult<CommandOutput> {
        self.runner
            .run_capture(&self.colab_bin, &["status", "-s", session], None)
    }

    fn url(&self, session: &str) -> AppResult<CommandOutput> {
        self.runner
            .run_capture(&self.colab_bin, &["url", "-s", session], None)
    }

    fn exec(&self, session: Option<&str>, code: &str, timeout_secs: Option<u64>) -> AppResult<i32> {
        let mut args: Vec<String> = vec!["exec".to_string()];
        if let Some(timeout) = timeout_secs {
            args.push("--timeout".to_string());
            args.push(timeout.to_string());
        }
        if let Some(sess) = session {
            args.push("-s".to_string());
            args.push(sess.to_string());
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.runner
            .run_streaming(&self.colab_bin, &arg_refs, Some(code))
    }

    fn ls(&self, session: &str, remote_path: &str) -> AppResult<CommandOutput> {
        self.runner
            .run_capture(&self.colab_bin, &["ls", "-s", session, remote_path], None)
    }

    fn upload(
        &self,
        session: Option<&str>,
        local_path: &Path,
        remote_dest: &str,
        quiet: bool,
    ) -> AppResult<i32> {
        let local_str = local_path.to_string_lossy().into_owned();
        let mut args: Vec<&str> = vec!["upload"];
        if let Some(sess) = session {
            args.push("-s");
            args.push(sess);
        }
        args.push(&local_str);
        args.push(remote_dest);

        if quiet {
            let out = self.runner.run_capture(&self.colab_bin, &args, None)?;
            Ok(out.status_code)
        } else {
            self.runner.run_interactive(&self.colab_bin, &args)
        }
    }

    fn download(&self, session: &str, remote_path: &str, local_dest: &Path) -> AppResult<i32> {
        let local_str = local_dest.to_string_lossy().into_owned();
        self.runner.run_interactive(
            &self.colab_bin,
            &["download", "-s", session, remote_path, &local_str],
        )
    }

    fn rm(&self, session: &str, remote_path: &str) -> AppResult<i32> {
        self.runner
            .run_interactive(&self.colab_bin, &["rm", "-s", session, remote_path])
    }

    fn drivemount(&self, session: &str, mount_path: &str) -> AppResult<i32> {
        self.runner
            .run_interactive(&self.colab_bin, &["drivemount", "-s", session, mount_path])
    }

    fn ssh(&self, session: &str) -> AppResult<i32> {
        let result = self
            .runner
            .run_interactive(&self.colab_bin, &["ssh", "-s", session]);
        self.cleanup_ssh_control_master();
        result
    }

    fn repl(&self, session: &str) -> AppResult<i32> {
        self.runner
            .run_interactive(&self.colab_bin, &["repl", "-s", session])
    }

    fn usage(&self) -> AppResult<CommandOutput> {
        self.runner.run_capture(&self.colab_bin, &["usage"], None)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::HardwareChoice;

    type RecordedCall = (String, Vec<String>, Option<String>);

    struct MockRunner {
        calls: Mutex<Vec<RecordedCall>>,
        capture_result: Mutex<CommandOutput>,
        capture_queue: Mutex<VecDeque<CommandOutput>>,
        interactive_code: i32,
    }

    impl MockRunner {
        fn with_capture(status_code: i32, stdout: &str, stderr: &str) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                capture_result: Mutex::new(CommandOutput {
                    status_code,
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                }),
                capture_queue: Mutex::new(VecDeque::new()),
                interactive_code: 0,
            }
        }

        fn with_capture_sequence(outputs: Vec<CommandOutput>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                capture_result: Mutex::new(CommandOutput {
                    status_code: 255,
                    stdout: String::new(),
                    stderr: String::new(),
                }),
                capture_queue: Mutex::new(outputs.into()),
                interactive_code: 0,
            }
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
            if let Some(next) = self.capture_queue.lock().unwrap().pop_front() {
                return Ok(next);
            }
            Ok(self.capture_result.lock().unwrap().clone())
        }

        fn run_interactive(&self, program: &str, args: &[&str]) -> AppResult<i32> {
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| (*s).to_string()).collect(),
                None,
            ));
            Ok(self.interactive_code)
        }

        fn run_streaming(
            &self,
            program: &str,
            args: &[&str],
            stdin_data: Option<&str>,
        ) -> AppResult<i32> {
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| (*s).to_string()).collect(),
                stdin_data.map(ToString::to_string),
            ));
            Ok(self.interactive_code)
        }

        fn normalize_local_path(&self, raw: &str) -> String {
            raw.to_string()
        }
    }

    #[test]
    fn get_active_sessions_parses_rows() {
        let runner = Arc::new(MockRunner::with_capture(
            0,
            "session_1|T4|HIGHMEM|m-s-abc\nmy_gpu|A100|STANDARD|m-s-xyz\n",
            "",
        ));
        let gw = ColabCliGateway::with_binaries(runner, "colab", "python3");
        let sessions = gw.get_active_sessions().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].name, "session_1");
        assert_eq!(sessions[0].accelerator, "T4");
        assert_eq!(sessions[0].machine_shape, "HIGHMEM");
        assert_eq!(sessions[0].endpoint, "m-s-abc");
    }

    #[test]
    fn get_active_sessions_returns_err_on_err_prefix() {
        let runner = Arc::new(MockRunner::with_capture(0, "ERR|OAuth token expired\n", ""));
        let gw = ColabCliGateway::with_binaries(runner, "colab", "python3");
        let err = gw.get_active_sessions().unwrap_err();
        assert_eq!(err, AppError::Gateway("OAuth token expired".to_string()));
    }

    #[test]
    fn get_active_sessions_returns_err_on_nonzero_exit() {
        let runner = Arc::new(MockRunner::with_capture(1, "", "Traceback..."));
        let gw = ColabCliGateway::with_binaries(runner, "colab", "python3");
        let err = gw.get_active_sessions().unwrap_err();
        assert!(matches!(err, AppError::Gateway(_)));
    }

    #[test]
    fn fetch_token_info_parses_json() {
        let runner = Arc::new(MockRunner::with_capture(
            0,
            r#"{"exists":true,"account":"user@example.com","expiry":"2026-12-01"}"#,
            "",
        ));
        let gw = ColabCliGateway::with_binaries(runner, "colab", "python3");
        let info = gw.fetch_token_info().unwrap();
        assert!(info.exists);
        assert_eq!(info.account.as_deref(), Some("user@example.com"));
        assert_eq!(info.expiry.as_deref(), Some("2026-12-01"));
    }

    #[test]
    fn new_session_builds_expected_args() {
        let runner = Arc::new(MockRunner::with_capture(0, "", ""));
        let gw = ColabCliGateway::with_binaries(runner.clone(), "/bin/colab", "python3");
        let cfg = NewSessionConfig {
            name: Some("train".to_string()),
            hardware: HardwareChoice::GpuA100,
            high_mem: true,
        };
        assert_eq!(gw.new_session(&cfg).unwrap(), 0);
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls[0].0, "/bin/colab");
        assert_eq!(
            calls[0].1,
            vec!["new", "-s", "train", "--gpu", "A100", "--high-mem"]
        );
    }

    #[test]
    fn upload_quiet_uses_capture_and_non_quiet_uses_interactive() {
        let runner = Arc::new(MockRunner::with_capture(0, "ok", ""));
        let gw = ColabCliGateway::with_binaries(runner.clone(), "colab", "python3");
        gw.upload(Some("s1"), Path::new("/tmp/a.bin"), "/content/a.bin", true)
            .unwrap();
        gw.upload(None, Path::new("/tmp/b.bin"), "/content/b.bin", false)
            .unwrap();
        let calls = runner.calls.lock().unwrap();
        assert_eq!(
            calls[0].1,
            vec!["upload", "-s", "s1", "/tmp/a.bin", "/content/a.bin"]
        );
        assert_eq!(calls[1].1, vec!["upload", "/tmp/b.bin", "/content/b.bin"]);
    }

    #[test]
    fn ssh_runs_control_master_exit_and_checks_until_gone() {
        let runner = Arc::new(MockRunner::with_capture_sequence(vec![
            CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: "Exit request sent.".to_string(),
            },
            CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: "Master running".to_string(),
            },
            CommandOutput {
                status_code: 255,
                stdout: String::new(),
                stderr: "No such file or directory".to_string(),
            },
        ]));
        let gw = ColabCliGateway::with_binaries(runner.clone(), "/bin/colab", "python3");

        assert_eq!(gw.ssh("my_gpu").unwrap(), 0);

        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].0, "/bin/colab");
        assert_eq!(calls[0].1, vec!["ssh", "-s", "my_gpu"]);
        assert_eq!(calls[1].0, "ssh");
        assert_eq!(calls[1].1, vec!["-O", "exit", "root@colab-runtime"]);
        assert_eq!(calls[2].0, "ssh");
        assert_eq!(calls[2].1, vec!["-O", "check", "root@colab-runtime"]);
        assert_eq!(calls[3].0, "ssh");
        assert_eq!(calls[3].1, vec!["-O", "check", "root@colab-runtime"]);
    }
}
