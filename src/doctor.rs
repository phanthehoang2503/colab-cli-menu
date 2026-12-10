use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain::TokenExpiryStatus;
use crate::ports::{ColabGateway, CommandRunner};

const CHECK_PYTHON_PY: &str = r#"import sys
try:
    import colab_cli
    print(f"OK|{sys.version.split()[0]}")
except Exception as e:
    print(f"MISSING_MOD|{sys.version.split()[0]}|{e}")
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

impl CheckStatus {
    fn tag(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    pub hint: Option<String>,
}

impl DoctorCheck {
    fn ok(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: CheckStatus::Ok,
            detail: detail.into(),
            hint: None,
        }
    }

    fn warn(name: impl Into<String>, detail: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: CheckStatus::Warn,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }

    fn fail(name: impl Into<String>, detail: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: CheckStatus::Fail,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn has_failures(&self) -> bool {
        self.checks.iter().any(|c| c.status == CheckStatus::Fail)
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let mut ok = 0usize;
        let mut warn = 0usize;
        let mut fail = 0usize;
        for check in &self.checks {
            match check.status {
                CheckStatus::Ok => ok += 1,
                CheckStatus::Warn => warn += 1,
                CheckStatus::Fail => fail += 1,
            }
        }
        (ok, warn, fail)
    }
}

pub fn run_doctor(gateway: &dyn ColabGateway, runner: &dyn CommandRunner) -> DoctorReport {
    let checks = vec![
        check_environment(),
        check_colab_binary(gateway, runner),
        check_python_and_colab_cli(gateway.colab_bin(), runner),
        check_auth_token(gateway),
        check_ssh(runner),
        check_rsync(runner),
    ];

    DoctorReport { checks }
}

pub fn format_doctor_report(report: &DoctorReport) -> String {
    let mut lines = Vec::new();
    lines.push(format!("colab-menu {} doctor", env!("CARGO_PKG_VERSION")));
    lines.push(String::new());

    for check in &report.checks {
        lines.push(format!(
            "[{:<4}] {}: {}",
            check.status.tag(),
            check.name,
            check.detail
        ));
        if let Some(hint) = &check.hint {
            lines.push(format!("       Hint: {hint}"));
        }
    }

    let (ok, warn, fail) = report.counts();
    lines.push(String::new());
    lines.push(format!(
        "Summary: {ok} ok, {warn} warning(s), {fail} failure(s)"
    ));

    lines.join("\n")
}

fn check_environment() -> DoctorCheck {
    let wsl_distro = std::env::var("WSL_DISTRO_NAME")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let has_wsl_interop = std::env::var_os("WSL_INTEROP").is_some();
    let is_wsl_proc = has_wsl_interop || proc_version_mentions_microsoft();

    check_environment_with(
        std::env::consts::OS,
        std::env::consts::ARCH,
        wsl_distro.as_deref(),
        is_wsl_proc,
    )
}

fn proc_version_mentions_microsoft() -> bool {
    if std::env::consts::OS != "linux" {
        return false;
    }
    std::fs::read_to_string("/proc/version")
        .map(|s| s.to_ascii_lowercase().contains("microsoft"))
        .unwrap_or(false)
}

fn check_environment_with(
    os: &str,
    arch: &str,
    wsl_distro: Option<&str>,
    is_wsl_proc: bool,
) -> DoctorCheck {
    let detail = if os == "linux" && (wsl_distro.is_some() || is_wsl_proc) {
        match wsl_distro {
            Some(distro) => format!("{os} ({arch}) — WSL environment ({distro})"),
            None => format!("{os} ({arch}) — WSL environment"),
        }
    } else if os == "windows" {
        format!("{os} ({arch}) — native Windows")
    } else {
        format!("{os} ({arch})")
    };

    DoctorCheck::ok("OS / Environment", detail)
}

fn check_colab_binary(gateway: &dyn ColabGateway, runner: &dyn CommandRunner) -> DoctorCheck {
    let colab_bin = gateway.colab_bin();
    let last_err = match runner.run_capture(colab_bin, &["--version"], None) {
        Ok(out) if out.success() => {
            let combined = out.combined_output();
            let ver = first_non_empty_line(&combined).unwrap_or("runnable");
            return DoctorCheck::ok("Colab CLI", format!("{colab_bin} ({ver})"));
        }
        Ok(out) => {
            let msg = out.combined_output();
            if msg.trim().is_empty() {
                format!("exit code {}", out.status_code)
            } else {
                first_non_empty_line(&msg).unwrap_or("failed").to_string()
            }
        }
        Err(err) => err.to_string(),
    };

    match runner.run_capture(colab_bin, &["--help"], None) {
        Ok(out) if out.success() => {
            DoctorCheck::ok("Colab CLI", format!("{colab_bin} (runnable via --help)"))
        }
        Ok(out) => {
            let msg = out.combined_output();
            let detail = if msg.trim().is_empty() {
                format!("{colab_bin} failed (exit code {})", out.status_code)
            } else {
                format!(
                    "{colab_bin} failed ({})",
                    first_non_empty_line(&msg).unwrap_or("error")
                )
            };
            DoctorCheck::fail(
                "Colab CLI",
                detail,
                "Install google-colab-cli (`uv tool install google-colab-cli`) or set COLAB_MENU_COLAB_BIN",
            )
        }
        Err(err) => {
            let detail = if last_err.is_empty() {
                format!("{colab_bin} not runnable: {err}")
            } else {
                format!("{colab_bin} not runnable: {last_err}")
            };
            DoctorCheck::fail(
                "Colab CLI",
                detail,
                "Install google-colab-cli (`uv tool install google-colab-cli`) or set COLAB_MENU_COLAB_BIN",
            )
        }
    }
}

fn python_candidates(colab_bin: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut push_unique = |val: String| {
        if !val.trim().is_empty() && !candidates.contains(&val) {
            candidates.push(val);
        }
    };

    if let Ok(env_py) = std::env::var("COLAB_MENU_PYTHON_BIN") {
        let trimmed = env_py.trim();
        if !trimmed.is_empty() {
            push_unique(trimmed.to_string());
        }
    }

    if let Some(parent) = Path::new(colab_bin).parent() {
        if !parent.as_os_str().is_empty() {
            for name in ["python3", "python", "python.exe"] {
                let sibling = parent.join(name);
                if sibling.is_file() {
                    push_unique(sibling.to_string_lossy().into_owned());
                }
            }
        }
    }

    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let uv_tool_dir = Path::new(&home).join(".local/share/uv/tools/google-colab-cli");
        for rel in ["bin/python", "bin/python3", "Scripts/python.exe"] {
            let candidate = uv_tool_dir.join(rel);
            if candidate.is_file() {
                push_unique(candidate.to_string_lossy().into_owned());
            }
        }
    }

    push_unique("python3".to_string());
    push_unique("python".to_string());
    candidates
}

fn check_python_and_colab_cli(colab_bin: &str, runner: &dyn CommandRunner) -> DoctorCheck {
    let candidates = python_candidates(colab_bin);
    let mut missing_mod_detail: Option<String> = None;
    let mut last_error: Option<String> = None;

    for py in &candidates {
        match runner.run_capture(py, &["-c", CHECK_PYTHON_PY], None) {
            Ok(out) if out.success() => {
                if let Some(line) = first_non_empty_line(&out.stdout) {
                    if let Some(ver) = line.strip_prefix("OK|") {
                        return DoctorCheck::ok(
                            "Python & colab_cli",
                            format!("{py} (Python {ver}, colab_cli importable)"),
                        );
                    }
                    if let Some(rest) = line.strip_prefix("MISSING_MOD|") {
                        let mut parts = rest.splitn(2, '|');
                        let ver = parts.next().unwrap_or("unknown");
                        let err = parts.next().unwrap_or("import failed");
                        if missing_mod_detail.is_none() {
                            missing_mod_detail = Some(format!(
                                "{py} (Python {ver}, colab_cli not importable: {err})"
                            ));
                        }
                        continue;
                    }
                }
                if last_error.is_none() {
                    last_error = Some(format!("{py} returned unexpected output"));
                }
            }
            Ok(out) => {
                let msg = out.combined_output();
                if last_error.is_none() {
                    last_error = Some(format!(
                        "{py} exited with {}: {}",
                        out.status_code,
                        first_non_empty_line(&msg).unwrap_or("error")
                    ));
                }
            }
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(format!("{py}: {err}"));
                }
            }
        }
    }

    if let Some(detail) = missing_mod_detail {
        return DoctorCheck::fail(
            "Python & colab_cli",
            detail,
            "Ensure google-colab-cli is installed in this Python or set COLAB_MENU_PYTHON_BIN",
        );
    }

    DoctorCheck::fail(
        "Python & colab_cli",
        last_error.unwrap_or_else(|| "Python binary not found".to_string()),
        "Install Python 3 with google-colab-cli or set COLAB_MENU_PYTHON_BIN",
    )
}

fn check_auth_token(gateway: &dyn ColabGateway) -> DoctorCheck {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    check_auth_token_at(gateway, now_secs)
}

fn check_auth_token_at(gateway: &dyn ColabGateway, now_secs: u64) -> DoctorCheck {
    match gateway.fetch_token_info() {
        Ok(info) => {
            if !info.exists {
                return DoctorCheck::warn(
                    "Auth Token",
                    "Not authenticated (no saved OAuth token found)",
                    "Launch `colab-menu` and open Auth -> Login to authenticate",
                );
            }

            let account = info.account.as_deref().unwrap_or("unknown account");
            let expiry_raw = info.expiry.as_deref().unwrap_or("unknown");

            match info.expiry_status(now_secs) {
                TokenExpiryStatus::Expired => DoctorCheck::warn(
                    "Auth Token",
                    format!("Expired ({account}, expiry: {expiry_raw})"),
                    "Re-authenticate via `colab-menu` -> Auth -> Login",
                ),
                TokenExpiryStatus::ExpiringSoon => DoctorCheck::warn(
                    "Auth Token",
                    format!("Expiring within 24h ({account}, expiry: {expiry_raw})"),
                    "Re-authenticate soon via `colab-menu` -> Auth -> Login",
                ),
                TokenExpiryStatus::Valid | TokenExpiryStatus::Unknown => DoctorCheck::ok(
                    "Auth Token",
                    format!("Present ({account}, expiry: {expiry_raw})"),
                ),
            }
        }
        Err(err) => DoctorCheck::warn(
            "Auth Token",
            format!("Could not inspect saved token: {err}"),
            "Ensure Python + colab_cli work and authenticate via Auth -> Login",
        ),
    }
}

fn check_ssh(runner: &dyn CommandRunner) -> DoctorCheck {
    match runner.run_capture("ssh", &["-V"], None) {
        Ok(out) => {
            let combined = out.combined_output();
            if out.success() || !combined.trim().is_empty() {
                let ver = first_non_empty_line(&combined).unwrap_or("OpenSSH");
                DoctorCheck::ok("OpenSSH", format_ssh_detail(ver, cfg!(windows)))
            } else {
                DoctorCheck::fail(
                    "OpenSSH",
                    format!("ssh failed with exit code {}", out.status_code),
                    "Install OpenSSH client and ensure `ssh` is available on PATH",
                )
            }
        }
        Err(err) => DoctorCheck::fail(
            "OpenSSH",
            format!("ssh binary not found or failed to run: {err}"),
            "Install OpenSSH client and ensure `ssh` is available on PATH",
        ),
    }
}

fn format_ssh_detail(version_line: &str, is_windows: bool) -> String {
    if is_windows {
        format!(
            "{version_line} — ControlMaster multiplexing unavailable (Win32-OpenSSH uses ControlMaster=no)"
        )
    } else {
        format!("{version_line} — ControlMaster multiplexing active (Unix/WSL)")
    }
}

fn check_rsync(runner: &dyn CommandRunner) -> DoctorCheck {
    match runner.run_capture("rsync", &["--version"], None) {
        Ok(out) if out.success() => {
            let combined = out.combined_output();
            let ver = first_non_empty_line(&combined).unwrap_or("available");
            DoctorCheck::ok("rsync (optional)", ver)
        }
        Ok(out) => {
            let msg = out.combined_output();
            let reason = first_non_empty_line(&msg)
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("exit code {}", out.status_code));
            DoctorCheck::warn(
                "rsync (optional)",
                format!("rsync unavailable ({reason}); Zip pack & upload still works)"),
                "Install rsync for fast incremental folder sync",
            )
        }
        Err(_) => DoctorCheck::warn(
            "rsync (optional)",
            "rsync not found (optional; Zip pack & upload still works)",
            "Install rsync for fast incremental folder sync",
        ),
    }
}

fn first_non_empty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::{
        AppError, AppResult, CommandOutput, NewSessionConfig, SessionInfo, TokenInfo,
    };

    type HandlerFn = Box<dyn Fn(&str, &[&str]) -> AppResult<CommandOutput> + Send + Sync>;

    struct MockRunner {
        handler: HandlerFn,
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl MockRunner {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&str, &[&str]) -> AppResult<CommandOutput> + Send + Sync + 'static,
        {
            Self {
                handler: Box::new(f),
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for MockRunner {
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
            (self.handler)(program, args)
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

    struct MockGateway {
        colab_bin: String,
        token: AppResult<TokenInfo>,
    }

    impl MockGateway {
        fn with_token(token: AppResult<TokenInfo>) -> Self {
            Self {
                colab_bin: "colab".to_string(),
                token,
            }
        }
    }

    impl ColabGateway for MockGateway {
        fn colab_bin(&self) -> &str {
            &self.colab_bin
        }
        fn get_active_sessions(&self) -> AppResult<Vec<SessionInfo>> {
            Ok(Vec::new())
        }
        fn fetch_token_info(&self) -> AppResult<TokenInfo> {
            self.token.clone()
        }
        fn delete_saved_token(&self) -> AppResult<()> {
            Ok(())
        }
        fn list_sessions_interactive(&self) -> AppResult<i32> {
            Ok(0)
        }
        fn new_session(&self, _config: &NewSessionConfig) -> AppResult<i32> {
            Ok(0)
        }
        fn stop_session(&self, _session: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn restart_kernel(&self, _session: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn status(&self, _session: &str) -> AppResult<CommandOutput> {
            unreachable!()
        }
        fn url(&self, _session: &str) -> AppResult<CommandOutput> {
            unreachable!()
        }
        fn exec(
            &self,
            _session: Option<&str>,
            _code: &str,
            _timeout_secs: Option<u64>,
        ) -> AppResult<i32> {
            Ok(0)
        }
        fn ls(&self, _session: &str, _remote_path: &str) -> AppResult<CommandOutput> {
            unreachable!()
        }
        fn upload(
            &self,
            _session: Option<&str>,
            _local_path: &Path,
            _remote_dest: &str,
            _quiet: bool,
        ) -> AppResult<i32> {
            Ok(0)
        }
        fn download(
            &self,
            _session: &str,
            _remote_path: &str,
            _local_dest: &Path,
        ) -> AppResult<i32> {
            Ok(0)
        }
        fn rm(&self, _session: &str, _remote_path: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn drivemount(&self, _session: &str, _mount_path: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn ssh(&self, _session: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn repl(&self, _session: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn usage(&self) -> AppResult<CommandOutput> {
            unreachable!()
        }
    }

    fn ok_out(stdout: &str, stderr: &str) -> CommandOutput {
        CommandOutput {
            status_code: 0,
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn run_doctor_all_checks_ok() {
        let gw = MockGateway::with_token(Ok(TokenInfo {
            exists: true,
            account: Some("ml@example.com".to_string()),
            expiry: Some("2099-01-01T00:00:00Z".to_string()),
        }));
        let runner = MockRunner::new(|prog, args| match prog {
            "colab" => Ok(ok_out("colab 0.2.0", "")),
            p if p.contains("python") => Ok(ok_out("OK|3.12.2", "")),
            "ssh" => {
                assert_eq!(args, &["-V"]);
                Ok(ok_out("", "OpenSSH_9.6p1 Ubuntu-3ubuntu13"))
            }
            "rsync" => Ok(ok_out("rsync  version 3.2.7  protocol version 31", "")),
            other => Err(AppError::Io(format!("unexpected binary {other}"))),
        });

        let report = run_doctor(&gw, &runner);
        assert!(!report.has_failures());
        assert_eq!(report.counts(), (6, 0, 0));

        let formatted = format_doctor_report(&report);
        assert!(formatted.contains("[OK  ] OS / Environment:"));
        assert!(formatted.contains("[OK  ] Colab CLI: colab (colab 0.2.0)"));
        assert!(formatted.contains("colab_cli importable"));
        assert!(formatted.contains("ml@example.com"));
        assert!(formatted.contains("2099-01-01T00:00:00Z"));
        assert!(formatted.contains("ControlMaster multiplexing"));
        assert!(formatted.contains("Summary: 6 ok, 0 warning(s), 0 failure(s)"));
    }

    #[test]
    fn run_doctor_warns_when_rsync_and_token_missing_without_failing() {
        let gw = MockGateway::with_token(Ok(TokenInfo::default()));
        let runner = MockRunner::new(|prog, args| match prog {
            "colab" if args == ["--version"] => Ok(CommandOutput {
                status_code: 2,
                stdout: String::new(),
                stderr: "No such option: --version".to_string(),
            }),
            "colab" if args == ["--help"] => Ok(ok_out("Usage: colab", "")),
            p if p.contains("python") => Ok(ok_out("OK|3.11.8", "")),
            "ssh" => Ok(ok_out("", "OpenSSH_9.3p1")),
            "rsync" => Err(AppError::Io("not found".to_string())),
            other => Err(AppError::Io(format!("unexpected binary {other}"))),
        });

        let report = run_doctor(&gw, &runner);
        assert!(!report.has_failures());
        assert_eq!(report.counts(), (4, 2, 0));
        assert!(report
            .checks
            .iter()
            .any(|c| c.name == "Auth Token" && c.status == CheckStatus::Warn));
        assert!(report
            .checks
            .iter()
            .any(|c| c.name == "rsync (optional)" && c.status == CheckStatus::Warn));
    }

    #[test]
    fn run_doctor_fails_when_colab_python_and_ssh_missing() {
        let gw = MockGateway::with_token(Err(AppError::Gateway("no python".to_string())));
        let runner = MockRunner::new(|prog, _args| match prog {
            "colab" => Err(AppError::Io("No such file".to_string())),
            p if p.contains("python") => {
                Ok(ok_out("MISSING_MOD|3.12.0|No module named 'colab_cli'", ""))
            }
            "ssh" => Err(AppError::Io("No such file".to_string())),
            "rsync" => Err(AppError::Io("No such file".to_string())),
            other => Err(AppError::Io(format!("unexpected {other}"))),
        });

        let report = run_doctor(&gw, &runner);
        assert!(report.has_failures());
        let (ok, warn, fail) = report.counts();
        assert_eq!(ok, 1); // OS / Environment
        assert_eq!(warn, 2); // Auth Token + rsync
        assert_eq!(fail, 3); // Colab CLI + Python/colab_cli + OpenSSH
    }

    #[test]
    fn environment_and_ssh_formatting_cover_wsl_and_windows() {
        let wsl = check_environment_with("linux", "x86_64", Some("Ubuntu-24.04"), true);
        assert!(wsl.detail.contains("WSL environment (Ubuntu-24.04)"));

        let win = check_environment_with("windows", "x86_64", None, false);
        assert!(win.detail.contains("native Windows"));

        let unix_ssh = format_ssh_detail("OpenSSH_9.6p1", false);
        assert!(unix_ssh.contains("ControlMaster multiplexing active (Unix/WSL)"));

        let win_ssh = format_ssh_detail("OpenSSH_for_Windows_8.6p1", true);
        assert!(win_ssh.contains("ControlMaster multiplexing unavailable (Win32-OpenSSH"));
    }

    #[test]
    fn expired_and_expiring_soon_tokens_produce_warnings() {
        let gw_expired = MockGateway::with_token(Ok(TokenInfo {
            exists: true,
            account: Some("old@example.com".to_string()),
            expiry: Some("2020-01-01T00:00:00Z".to_string()),
        }));
        let check = check_auth_token(&gw_expired);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("Expired"));
        assert!(check.detail.contains("2020-01-01T00:00:00Z"));

        // 2026-01-02T00:00:00Z = 1767312000; check at 12h before expiry
        let gw_soon = MockGateway::with_token(Ok(TokenInfo {
            exists: true,
            account: Some("soon@example.com".to_string()),
            expiry: Some("2026-01-02T00:00:00Z".to_string()),
        }));
        let soon_check = check_auth_token_at(&gw_soon, 1_767_312_000 - 12 * 3_600);
        assert_eq!(soon_check.status, CheckStatus::Warn);
        assert!(soon_check.detail.contains("Expiring within 24h"));
        assert!(soon_check.detail.contains("2026-01-02T00:00:00Z"));
    }
}
