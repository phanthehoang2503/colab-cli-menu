use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::domain::{AppError, AppResult};
use crate::infra::browser;
use crate::infra::colab_cli::{find_in_path, resolve_home_dir};
use crate::infra::ssh::{null_known_hosts, quote_proxy_arg_for, SshTransport};
use crate::ports::CommandRunner;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdeKind {
    VsCode,
    Cursor,
    Windsurf,
}

impl IdeKind {
    pub fn all() -> &'static [IdeKind] {
        &[Self::VsCode, Self::Cursor, Self::Windsurf]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::VsCode => "VS Code",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
        }
    }

    pub fn binary_name(self) -> &'static str {
        match self {
            Self::VsCode => "code",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeSetupResult {
    pub host_alias: String,
    pub updated_configs: Vec<PathBuf>,
}

pub fn ssh_host_alias(session: &str) -> String {
    let mut sanitized = String::with_capacity(session.len());
    let mut last_dash = false;
    for ch in session.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            sanitized.push(ch);
            last_dash = false;
        } else if !last_dash {
            sanitized.push('-');
            last_dash = true;
        }
    }
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "colab-session".to_string()
    } else {
        format!("colab-{trimmed}")
    }
}

fn block_markers(session: &str) -> (String, String) {
    let clean_session: String = session
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    (
        format!("# >>> colab-menu: {clean_session} >>>"),
        format!("# <<< colab-menu: {clean_session} <<<"),
    )
}

pub fn render_ssh_config_block(
    session: &str,
    proxy_command: &str,
    known_hosts_null: &str,
) -> String {
    let alias = ssh_host_alias(session);
    let (start_marker, end_marker) = block_markers(session);
    [
        start_marker,
        format!("Host {alias}"),
        "    HostName colab".to_string(),
        "    User root".to_string(),
        format!("    ProxyCommand {proxy_command}"),
        "    StrictHostKeyChecking no".to_string(),
        format!("    UserKnownHostsFile {known_hosts_null}"),
        "    ControlMaster no".to_string(),
        "    ControlPath none".to_string(),
        "    ServerAliveInterval 30".to_string(),
        "    LogLevel ERROR".to_string(),
        end_marker,
    ]
    .join("\n")
}

pub fn upsert_ssh_config_block(existing: &str, session: &str, new_block: &str) -> String {
    let (start_marker, end_marker) = block_markers(session);
    let normalized_existing = existing.replace("\r\n", "\n");
    let mut out_lines: Vec<&str> = Vec::new();
    let mut inside_block = false;
    let mut replaced = false;

    for line in normalized_existing.lines() {
        if !inside_block && line.trim() == start_marker {
            inside_block = true;
            if !replaced {
                out_lines.push(new_block);
                replaced = true;
            }
            continue;
        }
        if inside_block {
            if line.trim() == end_marker {
                inside_block = false;
            }
            continue;
        }
        out_lines.push(line);
    }

    let mut result = out_lines.join("\n");
    if !replaced {
        let trimmed_end = result.trim_end_matches('\n');
        if trimmed_end.is_empty() {
            result = new_block.to_string();
        } else {
            result = format!("{trimmed_end}\n\n{new_block}");
        }
    }

    if !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

pub fn build_wsl_windows_proxy_command(distro: &str, colab_bin: &str, session: &str) -> String {
    format!(
        "wsl.exe -d {} -- {} ssh --proxy-mode -s {}",
        quote_proxy_arg_for(distro, true),
        quote_proxy_arg_for(colab_bin, false),
        quote_proxy_arg_for(session, false),
    )
}

pub fn write_ssh_config_entry(
    config_path: &Path,
    session: &str,
    proxy_command: &str,
    known_hosts_null: &str,
) -> AppResult<()> {
    if let Some(ssh_dir) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(ssh_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(ssh_dir, fs::Permissions::from_mode(0o700));
        }
    }

    let existing = match fs::read_to_string(config_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(AppError::Io(format!("Failed to read SSH config: {e}"))),
    };

    let block = render_ssh_config_block(session, proxy_command, known_hosts_null);
    let updated = upsert_ssh_config_block(&existing, session, &block);

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(config_path)
        .map_err(|e| {
            AppError::Io(format!(
                "Failed to write SSH config '{}': {e}",
                config_path.display()
            ))
        })?;
    file.write_all(updated.as_bytes())?;
    file.flush()?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(config_path, fs::Permissions::from_mode(0o600));
    }

    Ok(())
}

fn resolve_windows_home_from_wsl(runner: &dyn CommandRunner) -> Option<PathBuf> {
    let out = runner
        .run_capture("cmd.exe", &["/C", "echo %USERPROFILE%"], None)
        .ok()?;
    if !out.success() {
        return None;
    }
    let raw = out.stdout.trim();
    if raw.is_empty() || raw == "%USERPROFILE%" {
        return None;
    }
    let wsl_path = runner.normalize_local_path(raw);
    let candidate = PathBuf::from(&wsl_path);
    if candidate.is_dir() {
        Some(candidate)
    } else {
        None
    }
}

pub fn configure_ssh_host(
    runner: &dyn CommandRunner,
    colab_bin: &str,
    session: &str,
) -> AppResult<IdeSetupResult> {
    let home = resolve_home_dir().ok_or_else(|| {
        AppError::Io("Could not determine home directory (HOME / USERPROFILE)".to_string())
    })?;
    let distro = std::env::var("WSL_DISTRO_NAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    configure_ssh_host_with(
        runner,
        colab_bin,
        session,
        &home,
        browser::is_wsl(),
        distro.as_deref(),
    )
}

pub(crate) fn configure_ssh_host_with(
    runner: &dyn CommandRunner,
    colab_bin: &str,
    session: &str,
    home_dir: &Path,
    is_wsl_env: bool,
    wsl_distro: Option<&str>,
) -> AppResult<IdeSetupResult> {
    let local_config = home_dir.join(".ssh").join("config");
    let local_proxy = SshTransport::new(colab_bin).build_proxy_command(session);
    write_ssh_config_entry(&local_config, session, &local_proxy, null_known_hosts())?;

    let mut updated_configs = vec![local_config];

    if is_wsl_env {
        if let Some(distro) = wsl_distro.filter(|d| !d.trim().is_empty()) {
            if let Some(win_home) = resolve_windows_home_from_wsl(runner) {
                let win_config = win_home.join(".ssh").join("config");
                if !updated_configs.contains(&win_config) {
                    let win_proxy = build_wsl_windows_proxy_command(distro, colab_bin, session);
                    if write_ssh_config_entry(&win_config, session, &win_proxy, "nul").is_ok() {
                        updated_configs.push(win_config);
                    }
                }
            }
        }
    }

    Ok(IdeSetupResult {
        host_alias: ssh_host_alias(session),
        updated_configs,
    })
}

pub fn detect_installed_ides() -> Vec<(IdeKind, String)> {
    IdeKind::all()
        .iter()
        .filter_map(|&kind| find_in_path(kind.binary_name()).map(|bin| (kind, bin)))
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn launch_ide_with(
    runner: &dyn CommandRunner,
    colab_bin: &str,
    session: &str,
    ide_bin: &str,
    remote_dir: &str,
    home_dir: &Path,
    is_wsl_env: bool,
    wsl_distro: Option<&str>,
) -> AppResult<IdeSetupResult> {
    let setup =
        configure_ssh_host_with(runner, colab_bin, session, home_dir, is_wsl_env, wsl_distro)?;
    SshTransport::new(colab_bin).close_control_master(runner, session);

    let remote_arg = format!("ssh-remote+{}", setup.host_alias);
    let target_dir = if remote_dir.trim().is_empty() {
        "/content"
    } else {
        remote_dir.trim()
    };

    let out = runner.run_capture(ide_bin, &["--remote", &remote_arg, target_dir], None)?;
    if out.success() {
        Ok(setup)
    } else {
        let msg = out.combined_output();
        Err(AppError::CommandFailed {
            code: out.status_code,
            message: if msg.trim().is_empty() {
                format!("Failed to launch IDE '{ide_bin}'")
            } else {
                msg.trim().to_string()
            },
        })
    }
}

pub fn launch_ide(
    runner: &dyn CommandRunner,
    colab_bin: &str,
    session: &str,
    ide_bin: &str,
    remote_dir: &str,
) -> AppResult<IdeSetupResult> {
    let home = resolve_home_dir().ok_or_else(|| {
        AppError::Io("Could not determine home directory (HOME / USERPROFILE)".to_string())
    })?;
    let distro = std::env::var("WSL_DISTRO_NAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    launch_ide_with(
        runner,
        colab_bin,
        session,
        ide_bin,
        remote_dir,
        &home,
        browser::is_wsl(),
        distro.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::domain::CommandOutput;

    type RecordedCall = (String, Vec<String>, Option<String>);

    struct MockRunner {
        calls: Mutex<Vec<RecordedCall>>,
        win_home: Option<String>,
        ide_exit: i32,
    }

    impl MockRunner {
        fn new(win_home: Option<&str>, ide_exit: i32) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                win_home: win_home.map(ToString::to_string),
                ide_exit,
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

            if program == "cmd.exe" {
                return Ok(CommandOutput {
                    status_code: 0,
                    stdout: self.win_home.clone().unwrap_or_default(),
                    stderr: String::new(),
                });
            }
            if program == "ssh" {
                return Ok(CommandOutput {
                    status_code: 255,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            Ok(CommandOutput {
                status_code: self.ide_exit,
                stdout: String::new(),
                stderr: if self.ide_exit == 0 {
                    String::new()
                } else {
                    "ide launch error".to_string()
                },
            })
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
    fn ssh_host_alias_sanitizes_spaces_and_special_chars() {
        assert_eq!(ssh_host_alias("my_gpu"), "colab-my_gpu");
        assert_eq!(ssh_host_alias("train / a100"), "colab-train-a100");
        assert_eq!(ssh_host_alias("!!!"), "colab-session");
    }

    #[test]
    fn upsert_ssh_config_block_appends_and_updates_idempotently() {
        let initial = "Host github.com\n    User git\n";
        let block1 = render_ssh_config_block("s1", "colab ssh --proxy-mode -s s1", "/dev/null");
        let after_add = upsert_ssh_config_block(initial, "s1", &block1);
        assert!(after_add.contains("Host github.com"));
        assert!(after_add.contains("Host colab-s1"));

        let block2 = render_ssh_config_block("s2", "colab ssh --proxy-mode -s s2", "/dev/null");
        let after_second = upsert_ssh_config_block(&after_add, "s2", &block2);
        assert!(after_second.contains("Host colab-s1"));
        assert!(after_second.contains("Host colab-s2"));

        let updated_s1 =
            render_ssh_config_block("s1", "/opt/colab ssh --proxy-mode -s s1", "/dev/null");
        let after_update = upsert_ssh_config_block(&after_second, "s1", &updated_s1);
        assert_eq!(after_update.matches("# >>> colab-menu: s1 >>>").count(), 1);
        assert!(after_update.contains("/opt/colab ssh --proxy-mode -s s1"));
        assert!(after_update.contains("Host colab-s2"));
        assert!(after_update.contains("Host github.com"));
    }

    #[test]
    fn write_ssh_config_entry_creates_dirs_and_writes_block() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join(".ssh").join("config");
        write_ssh_config_entry(&cfg, "gpu_1", "colab ssh --proxy-mode -s gpu_1", "nul").unwrap();

        let content = fs::read_to_string(&cfg).unwrap();
        assert!(content.contains("Host colab-gpu_1"));
        assert!(content.contains("UserKnownHostsFile nul"));
    }

    #[test]
    fn build_wsl_windows_proxy_command_quotes_distro_and_colab() {
        let cmd = build_wsl_windows_proxy_command(
            "Ubuntu-24.04",
            "/home/user/my tools/colab",
            "gpu session",
        );
        assert_eq!(
            cmd,
            "wsl.exe -d Ubuntu-24.04 -- '/home/user/my tools/colab' ssh --proxy-mode -s 'gpu session'"
        );
    }

    #[test]
    fn configure_ssh_host_with_wsl_updates_both_unix_and_windows_configs() {
        let unix_home = tempfile::tempdir().unwrap();
        let win_home = tempfile::tempdir().unwrap();
        let win_home_str = win_home.path().to_string_lossy().into_owned();
        let runner = MockRunner::new(Some(&win_home_str), 0);

        let res = configure_ssh_host_with(
            &runner,
            "/usr/local/bin/colab",
            "gpu_box",
            unix_home.path(),
            true,
            Some("Ubuntu"),
        )
        .unwrap();

        assert_eq!(res.host_alias, "colab-gpu_box");
        assert_eq!(res.updated_configs.len(), 2);

        let unix_cfg = fs::read_to_string(unix_home.path().join(".ssh").join("config")).unwrap();
        assert!(unix_cfg.contains("ProxyCommand /usr/local/bin/colab ssh --proxy-mode -s gpu_box"));

        let win_cfg = fs::read_to_string(win_home.path().join(".ssh").join("config")).unwrap();
        assert!(win_cfg.contains(
            "ProxyCommand wsl.exe -d Ubuntu -- /usr/local/bin/colab ssh --proxy-mode -s gpu_box"
        ));
        assert!(win_cfg.contains("UserKnownHostsFile nul"));
    }

    #[test]
    fn launch_ide_clears_control_master_and_passes_remote_ssh_arg() {
        let tmp_home = tempfile::tempdir().unwrap();
        let runner = MockRunner::new(None, 0);
        let setup = launch_ide_with(
            &runner,
            "colab",
            "my_gpu",
            "cursor",
            "/content/proj",
            tmp_home.path(),
            false,
            None,
        )
        .unwrap();
        assert_eq!(setup.host_alias, "colab-my_gpu");
        let cfg = fs::read_to_string(tmp_home.path().join(".ssh").join("config")).unwrap();
        assert!(cfg.contains("Host colab-my_gpu"));

        let calls = runner.calls.lock().unwrap();
        assert!(calls.iter().any(|(prog, args, _)| {
            prog == "ssh" && args.windows(2).any(|w| w == ["-O", "exit"])
        }));
        let ide_call = calls.iter().find(|(prog, _, _)| prog == "cursor").unwrap();
        assert_eq!(
            ide_call.1,
            vec!["--remote", "ssh-remote+colab-my_gpu", "/content/proj"]
        );
    }
}
