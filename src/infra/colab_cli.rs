use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;

use crate::domain::{AppError, AppResult, CommandOutput, NewSessionConfig, SessionInfo, TokenInfo};
use crate::infra::ssh::SshTransport;
use crate::ports::{ColabGateway, CommandRunner};

const SYNC_SESSIONS_PY: &str = r#"
import json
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

    rows = []
    for name, s in sessions.items():
        if s.endpoint in assigned_endpoints:
            a = assigned_endpoints[s.endpoint]
            acc = a.accelerator.value if hasattr(a, "accelerator") else s.accelerator
            shape = a.machine_shape.name if hasattr(a, "machine_shape") and hasattr(a.machine_shape, "name") else s.machine_shape
            rows.append({
                "name": name,
                "accelerator": acc,
                "machine_shape": shape,
                "endpoint": s.endpoint,
            })
    print(json.dumps({"ok": True, "sessions": rows}))
except Exception as e:
    msg = str(e).replace("\n", " ").strip() or type(e).__name__
    print(json.dumps({"ok": False, "error": msg}))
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
struct RawSyncResponse {
    ok: bool,
    #[serde(default)]
    sessions: Vec<RawSessionInfo>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawSessionInfo {
    name: String,
    accelerator: String,
    machine_shape: String,
    endpoint: String,
}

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
        let python_bin = resolve_python_bin(&colab_bin);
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

    /// Best-effort teardown of any OpenSSH ControlMaster socket for this session.
    fn cleanup_ssh_control_master(&self, session: &str) {
        SshTransport::new(&self.colab_bin).close_control_master(self.runner.as_ref(), session);
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn resolve_home_dir() -> Option<PathBuf> {
    non_empty_env("HOME")
        .or_else(|| non_empty_env("USERPROFILE"))
        .map(PathBuf::from)
}

pub(crate) fn find_in_path(binary: &str) -> Option<String> {
    find_in_path_with(
        binary,
        std::env::var_os("PATH").as_ref(),
        std::env::var("PATHEXT").ok().as_deref(),
        cfg!(windows),
    )
}

fn find_in_path_with(
    binary: &str,
    path_var: Option<&OsString>,
    pathext_var: Option<&str>,
    is_windows: bool,
) -> Option<String> {
    let path_var = path_var?;
    let has_ext = Path::new(binary).extension().is_some();

    let pathext_list: Vec<String> = if is_windows && !has_ext {
        let raw = pathext_var
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".COM;.EXE;.BAT;.CMD");
        raw.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|ext| {
                if ext.starts_with('.') {
                    ext.to_string()
                } else {
                    format!(".{ext}")
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    for dir in std::env::split_paths(path_var) {
        if is_windows && !has_ext {
            for ext in &pathext_list {
                let lower_ext = ext.to_ascii_lowercase();
                let candidate_lower = dir.join(format!("{binary}{lower_ext}"));
                if candidate_lower.is_file() {
                    return Some(candidate_lower.to_string_lossy().into_owned());
                }
                if lower_ext != *ext {
                    let candidate = dir.join(format!("{binary}{ext}"));
                    if candidate.is_file() {
                        return Some(candidate.to_string_lossy().into_owned());
                    }
                }
            }
        }

        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn resolve_colab_bin_with(
    env_override: Option<String>,
    path_var: Option<&OsString>,
    pathext_var: Option<&str>,
    home_dir: Option<&Path>,
    is_windows: bool,
) -> String {
    if let Some(bin) = env_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return bin;
    }
    if let Some(found) = find_in_path_with("colab", path_var, pathext_var, is_windows) {
        return found;
    }
    if let Some(home) = home_dir {
        let local_bin = home.join(".local").join("bin");
        let candidates: &[&str] = if is_windows {
            &["colab.exe", "colab.cmd", "colab.bat", "colab"]
        } else {
            &["colab"]
        };
        for name in candidates {
            let candidate = local_bin.join(name);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    "colab".to_string()
}

fn resolve_colab_bin() -> String {
    let path_var = std::env::var_os("PATH");
    let pathext_var = std::env::var("PATHEXT").ok();
    let home = resolve_home_dir();
    resolve_colab_bin_with(
        non_empty_env("COLAB_MENU_COLAB_BIN"),
        path_var.as_ref(),
        pathext_var.as_deref(),
        home.as_deref(),
        cfg!(windows),
    )
}

fn find_sibling_python(colab_bin: &str, is_windows: bool) -> Option<String> {
    let colab_path = Path::new(colab_bin);
    let names: &[&str] = if is_windows {
        &["python.exe", "python3.exe", "python"]
    } else {
        &["python3", "python"]
    };

    let mut dirs = Vec::new();
    if let Some(parent) = colab_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        dirs.push(parent.to_path_buf());
    }
    if let Ok(canon) = fs::canonicalize(colab_path) {
        if let Some(parent) = canon.parent().filter(|p| !p.as_os_str().is_empty()) {
            if !dirs.iter().any(|d| d == parent) {
                dirs.push(parent.to_path_buf());
            }
        }
    }

    for dir in dirs {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn resolve_python_bin_with(
    colab_bin: &str,
    env_override: Option<String>,
    path_var: Option<&OsString>,
    pathext_var: Option<&str>,
    home_dir: Option<&Path>,
    is_windows: bool,
) -> String {
    if let Some(bin) = env_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return bin;
    }

    if let Some(sibling) = find_sibling_python(colab_bin, is_windows) {
        return sibling;
    }

    if let Some(home) = home_dir {
        let uv_tool = home
            .join(".local")
            .join("share")
            .join("uv")
            .join("tools")
            .join("google-colab-cli");
        let rel_candidates: &[(&str, &str)] = if is_windows {
            &[
                ("Scripts", "python.exe"),
                ("Scripts", "python"),
                ("bin", "python"),
                ("bin", "python3"),
            ]
        } else {
            &[
                ("bin", "python"),
                ("bin", "python3"),
                ("Scripts", "python.exe"),
                ("Scripts", "python"),
            ]
        };
        for (sub, name) in rel_candidates {
            let candidate = uv_tool.join(sub).join(name);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }

    if let Some(found) = find_in_path_with("python3", path_var, pathext_var, is_windows) {
        return found;
    }
    if let Some(found) = find_in_path_with("python", path_var, pathext_var, is_windows) {
        return found;
    }

    if is_windows {
        "python".to_string()
    } else {
        "python3".to_string()
    }
}

fn resolve_python_bin(colab_bin: &str) -> String {
    let path_var = std::env::var_os("PATH");
    let pathext_var = std::env::var("PATHEXT").ok();
    let home = resolve_home_dir();
    resolve_python_bin_with(
        colab_bin,
        non_empty_env("COLAB_MENU_PYTHON_BIN"),
        path_var.as_ref(),
        pathext_var.as_deref(),
        home.as_deref(),
        cfg!(windows),
    )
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

        let json_line = out
            .stdout
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .ok_or_else(|| AppError::Gateway("No session data received".to_string()))?;

        let parsed: RawSyncResponse = serde_json::from_str(json_line)
            .map_err(|e| AppError::Gateway(format!("Failed to parse session JSON: {e}")))?;

        if !parsed.ok {
            return Err(AppError::Gateway(
                parsed
                    .error
                    .unwrap_or_else(|| "Failed to sync sessions".to_string()),
            ));
        }

        Ok(parsed
            .sessions
            .into_iter()
            .map(|s| SessionInfo {
                name: s.name,
                accelerator: s.accelerator,
                machine_shape: s.machine_shape,
                endpoint: s.endpoint,
            })
            .collect())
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
        self.cleanup_ssh_control_master(session);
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
    fn get_active_sessions_parses_json_rows() {
        let runner = Arc::new(MockRunner::with_capture(
            0,
            r#"{"ok":true,"sessions":[{"name":"session_1","accelerator":"T4","machine_shape":"HIGHMEM","endpoint":"m-s-abc"},{"name":"my_gpu","accelerator":"A100","machine_shape":"STANDARD","endpoint":"m-s-xyz"}]}"#,
            "",
        ));
        let gw = ColabCliGateway::with_binaries(runner, "colab", "python3");
        let sessions = gw.get_active_sessions().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].name, "session_1");
        assert_eq!(sessions[0].accelerator, "T4");
        assert_eq!(sessions[0].machine_shape, "HIGHMEM");
        assert_eq!(sessions[0].endpoint, "m-s-abc");
        assert_eq!(sessions[1].name, "my_gpu");
    }

    #[test]
    fn get_active_sessions_returns_err_on_json_error() {
        let runner = Arc::new(MockRunner::with_capture(
            0,
            r#"{"ok":false,"error":"OAuth token expired"}"#,
            "",
        ));
        let gw = ColabCliGateway::with_binaries(runner, "colab", "python3");
        let err = gw.get_active_sessions().unwrap_err();
        assert_eq!(err, AppError::Gateway("OAuth token expired".to_string()));
    }

    #[test]
    fn get_active_sessions_returns_err_on_invalid_json() {
        let runner = Arc::new(MockRunner::with_capture(0, "not-json\n", ""));
        let gw = ColabCliGateway::with_binaries(runner, "colab", "python3");
        let err = gw.get_active_sessions().unwrap_err();
        assert!(matches!(err, AppError::Gateway(_)));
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
        let mux_gone = CommandOutput {
            status_code: 255,
            stdout: String::new(),
            stderr: "No such file or directory".to_string(),
        };
        let exit_ok = CommandOutput {
            status_code: 0,
            stdout: String::new(),
            stderr: "Exit request sent.".to_string(),
        };
        let check_ok = CommandOutput {
            status_code: 0,
            stdout: String::new(),
            stderr: "Master running".to_string(),
        };

        #[cfg(unix)]
        let sequence = vec![
            mux_gone.clone(), // per-session ControlPath -O exit -> not running
            exit_ok,          // root@colab-runtime -O exit
            check_ok,         // root@colab-runtime -O check
            mux_gone,         // root@colab-runtime -O check -> gone
        ];
        #[cfg(windows)]
        let sequence = vec![exit_ok, check_ok, mux_gone];

        let runner = Arc::new(MockRunner::with_capture_sequence(sequence));
        let gw = ColabCliGateway::with_binaries(runner.clone(), "/bin/colab", "python3");

        assert_eq!(gw.ssh("my_gpu").unwrap(), 0);

        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls[0].0, "/bin/colab");
        assert_eq!(calls[0].1, vec!["ssh", "-s", "my_gpu"]);

        #[cfg(unix)]
        {
            assert_eq!(calls.len(), 5);
            assert_eq!(calls[1].0, "ssh");
            assert!(calls[1].1.iter().any(|a| a.starts_with("ControlPath=")));
            assert!(calls[1].1.windows(2).any(|w| w == ["-O", "exit"]));
            assert_eq!(calls[2].1, vec!["-O", "exit", "root@colab-runtime"]);
            assert_eq!(calls[3].1, vec!["-O", "check", "root@colab-runtime"]);
            assert_eq!(calls[4].1, vec!["-O", "check", "root@colab-runtime"]);
        }

        #[cfg(windows)]
        {
            assert_eq!(calls.len(), 4);
            assert_eq!(calls[1].1, vec!["-O", "exit", "root@colab-runtime"]);
            assert_eq!(calls[2].1, vec!["-O", "check", "root@colab-runtime"]);
            assert_eq!(calls[3].1, vec!["-O", "check", "root@colab-runtime"]);
        }
    }

    #[test]
    fn find_in_path_honors_pathext_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let exe_path = dir.path().join("colab.exe");
        fs::write(&exe_path, "").unwrap();

        let path_var = std::env::join_paths([dir.path()]).unwrap();
        let found = find_in_path_with("colab", Some(&path_var), Some(".COM;.EXE;.BAT"), true);
        assert_eq!(found.as_deref(), Some(exe_path.to_string_lossy().as_ref()));

        let not_found_unix = find_in_path_with("colab", Some(&path_var), None, false);
        assert!(not_found_unix.is_none());
    }

    #[test]
    fn resolve_colab_and_python_honor_env_sibling_uv_path_and_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("venv").join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let colab_path = bin_dir.join("colab");
        let sibling_py = bin_dir.join("python3");
        fs::write(&colab_path, "").unwrap();
        fs::write(&sibling_py, "").unwrap();

        // Env override wins first
        assert_eq!(
            resolve_colab_bin_with(
                Some("  /custom/colab  ".to_string()),
                None,
                None,
                Some(dir.path()),
                false
            ),
            "/custom/colab"
        );
        assert_eq!(
            resolve_python_bin_with(
                colab_path.to_str().unwrap(),
                Some("  /custom/python  ".to_string()),
                None,
                None,
                Some(dir.path()),
                false
            ),
            "/custom/python"
        );

        // Sibling python next to resolved colab_bin
        assert_eq!(
            resolve_python_bin_with(
                colab_path.to_str().unwrap(),
                None,
                None,
                None,
                Some(dir.path()),
                false
            ),
            sibling_py.to_string_lossy()
        );

        // Dynamic uv tool python under home
        let home_dir = tempfile::tempdir().unwrap();
        let uv_scripts = home_dir
            .path()
            .join(".local")
            .join("share")
            .join("uv")
            .join("tools")
            .join("google-colab-cli")
            .join("Scripts");
        fs::create_dir_all(&uv_scripts).unwrap();
        let uv_py = uv_scripts.join("python.exe");
        fs::write(&uv_py, "").unwrap();
        assert_eq!(
            resolve_python_bin_with("colab", None, None, None, Some(home_dir.path()), true),
            uv_py.to_string_lossy()
        );

        // Dynamic ~/.local/bin/colab
        let home_bin = home_dir.path().join(".local").join("bin");
        fs::create_dir_all(&home_bin).unwrap();
        let home_colab = home_bin.join("colab");
        fs::write(&home_colab, "").unwrap();
        assert_eq!(
            resolve_colab_bin_with(None, None, None, Some(home_dir.path()), false),
            home_colab.to_string_lossy()
        );

        // Fallbacks when nothing exists
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_colab_bin_with(None, None, None, Some(empty.path()), false),
            "colab"
        );
        assert_eq!(
            resolve_python_bin_with("colab", None, None, None, Some(empty.path()), false),
            "python3"
        );
        assert_eq!(
            resolve_python_bin_with("colab", None, None, None, Some(empty.path()), true),
            "python"
        );
    }
}
