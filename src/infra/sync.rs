use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::domain::{AppError, AppResult};
pub use crate::infra::ssh::shell_single_quote;
use crate::infra::ssh::SshTransport;
use crate::ports::{ColabGateway, CommandRunner, SyncService, TerminalUi};

const RSYNC_IGNORED_DIRS: &[&str] = &[
    ".git",
    "__pycache__",
    ".venv",
    "venv",
    "node_modules",
    ".ipynb_checkpoints",
];

static CTRL_C_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();

pub fn get_or_init_ctrlc_flag() -> AppResult<Arc<AtomicBool>> {
    if let Some(flag) = CTRL_C_FLAG.get() {
        return Ok(Arc::clone(flag));
    }

    let flag = Arc::new(AtomicBool::new(false));
    let handler_flag = Arc::clone(&flag);
    ctrlc::set_handler(move || {
        handler_flag.store(true, Ordering::SeqCst);
    })
    .map_err(|e| AppError::Io(format!("Failed to register Ctrl+C handler: {e}")))?;

    let _ = CTRL_C_FLAG.set(Arc::clone(&flag));
    Ok(flag)
}

pub struct DefaultSyncService {
    runner: Arc<dyn CommandRunner>,
    gateway: Arc<dyn ColabGateway>,
}

impl DefaultSyncService {
    pub fn new(runner: Arc<dyn CommandRunner>, gateway: Arc<dyn ColabGateway>) -> Self {
        Self { runner, gateway }
    }

    fn ssh_transport(&self) -> SshTransport {
        SshTransport::new(self.gateway.colab_bin())
    }

    fn ensure_remote_dir(&self, session: &str, remote_dest: &str) -> AppResult<()> {
        let escaped_dest = shell_single_quote(remote_dest);
        let mkdir_cmd = format!("mkdir -p {escaped_dest}");
        self.ssh_transport()
            .run_capture_with_retry(self.runner.as_ref(), session, &mkdir_cmd)?;
        Ok(())
    }

    fn run_rsync(
        &self,
        session: &str,
        local_dir: &Path,
        remote_dest: &str,
        quiet: bool,
    ) -> AppResult<i32> {
        let ssh_transport = self.ssh_transport().rsync_rsh(session);
        let src_arg = format!("{}/", local_dir.to_string_lossy().trim_end_matches('/'));
        let dst_arg = format!("root@colab:{}/", remote_dest.trim_end_matches('/'));
        let mode_flag = if quiet { "-q" } else { "--progress" };

        let args = [
            "-avz",
            mode_flag,
            "--old-args",
            "--exclude",
            ".git",
            "--exclude",
            "__pycache__",
            "--exclude",
            "*.pyc",
            "--exclude",
            ".venv",
            "--exclude",
            "venv",
            "--exclude",
            "node_modules",
            "--exclude",
            ".ipynb_checkpoints",
            "-e",
            &ssh_transport,
            &src_arg,
            &dst_arg,
        ];

        self.runner.run_interactive("rsync", &args)
    }
}

impl SyncService for DefaultSyncService {
    fn rsync_sync_folder(
        &self,
        session: &str,
        local_dir: &Path,
        remote_dest: &str,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()> {
        if !local_dir.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "Directory '{}' does not exist",
                local_dir.display()
            )));
        }

        ui.println("\n\x1b[0;36mSyncing via Rsync...\x1b[0m\n");
        self.ensure_remote_dir(session, remote_dest)?;

        let rc = self.run_rsync(session, local_dir, remote_dest, false)?;
        if rc == 0 {
            ui.println(&format!(
                "\n\x1b[0;32m\x1b[1m✓ Sync complete! Code at: {remote_dest}\x1b[0m"
            ));
            Ok(())
        } else {
            ui.println("\n\x1b[0;31mRsync error!\x1b[0m");
            Err(AppError::CommandFailed {
                code: rc,
                message: "Rsync error".to_string(),
            })
        }
    }

    fn auto_sync_watcher(
        &self,
        session: &str,
        local_dir: &Path,
        remote_dest: &str,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()> {
        if !local_dir.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "Directory '{}' does not exist",
                local_dir.display()
            )));
        }

        ui.println("\n\x1b[0;36mConnecting & performing initial sync...\x1b[0m");
        self.ensure_remote_dir(session, remote_dest)?;

        let init_rc = self.run_rsync(session, local_dir, remote_dest, true)?;
        if init_rc != 0 {
            ui.println("\n\x1b[0;31mInitial sync error!\x1b[0m");
            return Err(AppError::CommandFailed {
                code: init_rc,
                message: "Initial rsync error".to_string(),
            });
        }

        ui.println(&format!(
            "\x1b[0;32mWatching: \x1b[0;33m{}\x1b[0m -> \x1b[0;33m{remote_dest}\x1b[0m",
            local_dir.display()
        ));
        ui.println("\x1b[0;35mPress [Ctrl + C] to stop.\x1b[0m\n");
        ui.println(&format!(
            "[{}] \x1b[0;32m✓ Initial sync complete. Watching for changes...\x1b[0m",
            current_hms()
        ));

        let stop_flag = get_or_init_ctrlc_flag()?;
        stop_flag.store(false, Ordering::SeqCst);

        let mut last_snapshot = collect_mtimes(local_dir);

        while !stop_flag.load(Ordering::SeqCst) {
            for _ in 0..10 {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }

            let curr = collect_mtimes(local_dir);
            let changed = diff_snapshots(&last_snapshot, &curr);
            if !changed.is_empty() {
                let first_name = changed[0]
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file");
                let extra = if changed.len() > 1 {
                    format!(" and {} other file(s)", changed.len() - 1)
                } else {
                    String::new()
                };
                ui.println(&format!(
                    "[{}] Changed: {first_name}{extra}. Running rsync...",
                    current_hms()
                ));

                match self.run_rsync(session, local_dir, remote_dest, true) {
                    Ok(0) => {
                        ui.println(&format!("[{}] ✓ Synced!", current_hms()));
                        last_snapshot = curr;
                    }
                    Ok(rc) => {
                        if stop_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        ui.println(&format!(
                            "[{}] ✗ Rsync error (exit code {rc})",
                            current_hms()
                        ));
                    }
                    Err(e) => {
                        if stop_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        ui.println(&format!("[{}] ✗ Rsync error: {e}", current_hms()));
                    }
                }
            }
        }

        ui.println("\nAuto-sync stopped.");
        Ok(())
    }
}

fn current_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day_secs = secs % 86_400;
    let h = day_secs / 3600;
    let m = (day_secs % 3600) / 60;
    let s = day_secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn collect_mtimes(root: &Path) -> HashMap<PathBuf, SystemTime> {
    let mut snapshot = HashMap::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();

            let ft = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };

            if ft.is_dir() {
                if RSYNC_IGNORED_DIRS.contains(&name_str.as_ref()) {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() {
                if name_str.ends_with(".pyc")
                    || name_str.ends_with(".swp")
                    || name_str.ends_with('~')
                {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    if let Ok(mtime) = meta.modified() {
                        snapshot.insert(path, mtime);
                    }
                }
            }
        }
    }

    snapshot
}

fn diff_snapshots(
    old: &HashMap<PathBuf, SystemTime>,
    new: &HashMap<PathBuf, SystemTime>,
) -> Vec<PathBuf> {
    let mut changed = Vec::new();
    for (path, mtime) in new {
        match old.get(path) {
            Some(prev) if prev == mtime => {}
            _ => changed.push(path.clone()),
        }
    }
    for path in old.keys() {
        if !new.contains_key(path) {
            changed.push(path.clone());
        }
    }
    changed.sort();
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_mtimes_ignores_excluded_files_and_dirs() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("app.py"), "x = 1").unwrap();
        fs::write(dir.path().join("app.pyc"), "pyc").unwrap();
        fs::write(dir.path().join(".app.py.swp"), "swp").unwrap();
        fs::write(dir.path().join("notes~"), "bak").unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".git/config"), "cfg").unwrap();

        let snap = collect_mtimes(dir.path());
        assert_eq!(snap.len(), 1);
        assert!(snap.contains_key(&dir.path().join("app.py")));
    }

    #[test]
    fn diff_snapshots_detects_new_and_modified_files() {
        let t1 = UNIX_EPOCH + Duration::from_secs(100);
        let t2 = UNIX_EPOCH + Duration::from_secs(200);

        let mut old = HashMap::new();
        old.insert(PathBuf::from("a.py"), t1);
        old.insert(PathBuf::from("b.py"), t1);

        let mut new = HashMap::new();
        new.insert(PathBuf::from("a.py"), t1);
        new.insert(PathBuf::from("b.py"), t2);
        new.insert(PathBuf::from("c.py"), t2);

        let changed = diff_snapshots(&old, &new);
        assert_eq!(changed, vec![PathBuf::from("b.py"), PathBuf::from("c.py")]);
    }

    #[test]
    fn diff_snapshots_detects_deleted_files() {
        let t1 = UNIX_EPOCH + Duration::from_secs(100);

        let mut old = HashMap::new();
        old.insert(PathBuf::from("keep.py"), t1);
        old.insert(PathBuf::from("removed.py"), t1);

        let mut new = HashMap::new();
        new.insert(PathBuf::from("keep.py"), t1);

        let changed = diff_snapshots(&old, &new);
        assert_eq!(changed, vec![PathBuf::from("removed.py")]);
    }

    #[test]
    fn shell_single_quote_escapes_apostrophes() {
        assert_eq!(
            shell_single_quote("/content/my'dir"),
            "'/content/my'\\''dir'"
        );
    }

    #[test]
    fn ensure_remote_dir_retries_429_and_uses_ssh_transport() {
        use std::collections::VecDeque;
        use std::sync::Mutex;

        use crate::domain::CommandOutput;
        use crate::infra::colab_cli::ColabCliGateway;

        struct MockRunner {
            calls: Mutex<Vec<(String, Vec<String>)>>,
            outputs: Mutex<VecDeque<CommandOutput>>,
        }

        impl CommandRunner for MockRunner {
            fn run_capture(
                &self,
                program: &str,
                args: &[&str],
                _s: Option<&str>,
            ) -> AppResult<CommandOutput> {
                self.calls.lock().unwrap().push((
                    program.to_string(),
                    args.iter().map(|s| (*s).to_string()).collect(),
                ));
                Ok(self.outputs.lock().unwrap().pop_front().unwrap())
            }
            fn run_interactive(&self, program: &str, args: &[&str]) -> AppResult<i32> {
                self.calls.lock().unwrap().push((
                    program.to_string(),
                    args.iter().map(|s| (*s).to_string()).collect(),
                ));
                Ok(0)
            }
            fn run_streaming(&self, _p: &str, _a: &[&str], _s: Option<&str>) -> AppResult<i32> {
                unreachable!()
            }
            fn normalize_local_path(&self, raw: &str) -> String {
                raw.to_string()
            }
        }

        let mux_gone = CommandOutput {
            status_code: 255,
            stdout: String::new(),
            stderr: "No such file or directory".to_string(),
        };
        let err_429 = CommandOutput {
            status_code: 255,
            stdout: String::new(),
            stderr: "HTTP 429: Already-active SSH session".to_string(),
        };
        let ok_out = CommandOutput {
            status_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        };

        #[cfg(unix)]
        let outputs = vec![err_429, mux_gone.clone(), mux_gone, ok_out];
        #[cfg(windows)]
        let outputs = vec![err_429, mux_gone, ok_out];

        let runner = Arc::new(MockRunner {
            calls: Mutex::new(Vec::new()),
            outputs: Mutex::new(outputs.into()),
        });
        let gw = Arc::new(ColabCliGateway::with_binaries(
            runner.clone(),
            "/usr/local/bin/colab",
            "python3",
        ));
        let svc = DefaultSyncService::new(runner.clone(), gw);

        svc.ensure_remote_dir("s1", "/content/my dir").unwrap();

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            svc.run_rsync("s1", dir.path(), "/content/my dir", true)
                .unwrap(),
            0
        );

        let calls = runner.calls.lock().unwrap();
        let rsync_call = calls.last().unwrap();
        assert_eq!(rsync_call.0, "rsync");
        let e_idx = rsync_call.1.iter().position(|a| a == "-e").unwrap();
        assert!(rsync_call.1[e_idx + 1].starts_with("ssh "));
        assert!(rsync_call.1[e_idx + 1].contains("ProxyCommand="));
    }
}
