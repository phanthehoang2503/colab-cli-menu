use std::io::Read;
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::domain::{AppError, AppResult};
use crate::infra::ssh::SshTransport;
use crate::ports::CommandRunner;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelForward {
    pub label: String,
    pub local_port: u16,
    pub remote_port: u16,
}

impl TunnelForward {
    pub fn local_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.local_port)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TunnelPreset {
    pub shortcut: char,
    pub label: &'static str,
    pub port: u16,
}

pub const TUNNEL_PRESETS: &[TunnelPreset] = &[
    TunnelPreset {
        shortcut: '1',
        label: "TensorBoard",
        port: 6006,
    },
    TunnelPreset {
        shortcut: '2',
        label: "JupyterLab",
        port: 8888,
    },
    TunnelPreset {
        shortcut: '3',
        label: "Gradio",
        port: 7860,
    },
    TunnelPreset {
        shortcut: '4',
        label: "ComfyUI",
        port: 8188,
    },
    TunnelPreset {
        shortcut: '5',
        label: "MLflow",
        port: 5000,
    },
];

pub fn build_tunnel_ssh_args(
    transport: &SshTransport,
    session: &str,
    forwards: &[TunnelForward],
) -> Vec<String> {
    let mut args =
        SshTransport::with_control_master(&transport.colab_bin, false).base_args(session);
    let target = args.pop().unwrap_or_else(|| "root@colab".to_string());

    args.push("-N".to_string());
    args.push("-o".to_string());
    args.push("ExitOnForwardFailure=yes".to_string());
    args.push("-o".to_string());
    args.push("ServerAliveInterval=30".to_string());
    args.push("-o".to_string());
    args.push("ServerAliveCountMax=3".to_string());

    for fwd in forwards {
        args.push("-L".to_string());
        args.push(format!(
            "127.0.0.1:{}:127.0.0.1:{}",
            fwd.local_port, fwd.remote_port
        ));
    }

    args.push(target);
    args
}

pub fn is_local_port_available(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

pub struct TunnelManager {
    session: String,
    colab_bin: String,
    forwards: Vec<TunnelForward>,
    child: Option<Child>,
    last_error: Option<String>,
}

impl TunnelManager {
    pub fn new(session: impl Into<String>, colab_bin: impl Into<String>) -> Self {
        Self {
            session: session.into(),
            colab_bin: colab_bin.into(),
            forwards: Vec::new(),
            child: None,
            last_error: None,
        }
    }

    pub fn forwards(&self) -> &[TunnelForward] {
        &self.forwards
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn has_remote_port(&self, remote_port: u16) -> bool {
        self.forwards.iter().any(|f| f.remote_port == remote_port)
    }

    pub fn refresh_health(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };

        match child.try_wait() {
            Ok(Some(status)) => {
                let mut msg = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut msg);
                }
                let trimmed = msg.trim();
                self.last_error = Some(if trimmed.is_empty() {
                    format!("Tunnel SSH exited ({status})")
                } else {
                    trimmed.to_string()
                });
                self.child = None;
                self.forwards.clear();
            }
            Ok(None) => {}
            Err(e) => {
                self.last_error = Some(format!("Failed to check tunnel process: {e}"));
                self.child = None;
                self.forwards.clear();
            }
        }
    }

    pub fn is_running(&mut self) -> bool {
        self.refresh_health();
        self.child.is_some() && !self.forwards.is_empty()
    }

    pub fn active_count(&mut self) -> usize {
        self.refresh_health();
        if self.child.is_some() {
            self.forwards.len()
        } else {
            0
        }
    }

    pub fn toggle_preset(
        &mut self,
        runner: &dyn CommandRunner,
        preset: &TunnelPreset,
    ) -> AppResult<bool> {
        self.refresh_health();
        if let Some(pos) = self
            .forwards
            .iter()
            .position(|f| f.remote_port == preset.port)
        {
            let local_port = self.forwards[pos].local_port;
            self.remove_by_local_port(runner, local_port)?;
            Ok(false)
        } else {
            self.add_forward(
                runner,
                TunnelForward {
                    label: preset.label.to_string(),
                    local_port: preset.port,
                    remote_port: preset.port,
                },
            )?;
            Ok(true)
        }
    }

    pub fn add_forward(
        &mut self,
        runner: &dyn CommandRunner,
        forward: TunnelForward,
    ) -> AppResult<()> {
        self.refresh_health();
        if forward.local_port == 0 || forward.remote_port == 0 {
            return Err(AppError::InvalidInput(
                "Port numbers must be between 1 and 65535".to_string(),
            ));
        }
        if self
            .forwards
            .iter()
            .any(|f| f.local_port == forward.local_port)
        {
            return Err(AppError::InvalidInput(format!(
                "Local port {} is already forwarded in this tunnel",
                forward.local_port
            )));
        }
        if !is_local_port_available(forward.local_port) {
            return Err(AppError::InvalidInput(format!(
                "Local port {} is already in use by another process",
                forward.local_port
            )));
        }

        let prev_forwards = self.forwards.clone();
        self.forwards.push(forward);
        if let Err(err) = self.restart_process(runner) {
            self.forwards = prev_forwards;
            if !self.forwards.is_empty() {
                let _ = self.restart_process(runner);
            }
            return Err(err);
        }
        Ok(())
    }

    pub fn remove_by_local_port(
        &mut self,
        runner: &dyn CommandRunner,
        local_port: u16,
    ) -> AppResult<()> {
        self.refresh_health();
        let Some(pos) = self
            .forwards
            .iter()
            .position(|f| f.local_port == local_port)
        else {
            return Err(AppError::InvalidInput(format!(
                "No active tunnel on local port {local_port}"
            )));
        };

        let prev_forwards = self.forwards.clone();
        self.forwards.remove(pos);
        if self.forwards.is_empty() {
            self.stop_all();
            return Ok(());
        }

        if let Err(err) = self.restart_process(runner) {
            self.forwards = prev_forwards;
            return Err(err);
        }
        Ok(())
    }

    pub fn stop_all(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.forwards.clear();
    }

    fn kill_child_only(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn restart_process(&mut self, runner: &dyn CommandRunner) -> AppResult<()> {
        self.kill_child_only();
        self.last_error = None;

        if self.forwards.is_empty() {
            return Ok(());
        }

        let transport = SshTransport::new(&self.colab_bin);
        transport.close_control_master(runner, &self.session);
        let args = build_tunnel_ssh_args(&transport, &self.session, &self.forwards);

        let mut child = Command::new("ssh")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| AppError::Io(format!("Failed to start ssh tunnel: {e}")))?;

        std::thread::sleep(Duration::from_millis(500));
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stderr_msg = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut stderr_msg);
                }
                let trimmed = stderr_msg.trim();
                let detail = if trimmed.is_empty() {
                    format!("Tunnel SSH exited immediately ({status})")
                } else {
                    trimmed.to_string()
                };
                self.last_error = Some(detail.clone());
                Err(AppError::CommandFailed {
                    code: status.code().unwrap_or(1),
                    message: detail,
                })
            }
            Ok(None) => {
                self.child = Some(child);
                Ok(())
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(AppError::Io(format!(
                    "Failed to verify tunnel process startup: {e}"
                )))
            }
        }
    }
}

impl Drop for TunnelManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::CommandOutput;

    struct DummyRunner;
    impl CommandRunner for DummyRunner {
        fn run_capture(
            &self,
            _program: &str,
            _args: &[&str],
            _stdin_data: Option<&str>,
        ) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 255,
                stdout: String::new(),
                stderr: String::new(),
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
    fn tunnel_forward_formats_local_url() {
        let fwd = TunnelForward {
            label: "TensorBoard".to_string(),
            local_port: 6006,
            remote_port: 6006,
        };
        assert_eq!(fwd.local_url(), "http://127.0.0.1:6006");
    }

    #[test]
    fn build_tunnel_ssh_args_bundles_multiple_forwards_on_single_session() {
        let transport = SshTransport::new("/usr/local/bin/colab");
        let forwards = vec![
            TunnelForward {
                label: "TensorBoard".to_string(),
                local_port: 6006,
                remote_port: 6006,
            },
            TunnelForward {
                label: "JupyterLab".to_string(),
                local_port: 18888,
                remote_port: 8888,
            },
        ];

        let args = build_tunnel_ssh_args(&transport, "gpu_1", &forwards);
        assert!(args.iter().any(|a| a == "-N"));
        assert!(args.iter().any(|a| a == "ControlMaster=no"));
        assert!(args.iter().any(|a| a == "ExitOnForwardFailure=yes"));
        assert!(args
            .windows(2)
            .any(|w| w == ["-L", "127.0.0.1:6006:127.0.0.1:6006"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-L", "127.0.0.1:18888:127.0.0.1:8888"]));
        assert_eq!(args.last().map(String::as_str), Some("root@colab"));
    }

    #[test]
    fn is_local_port_available_reflects_bound_socket() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let bound_port = listener.local_addr().unwrap().port();
        assert!(!is_local_port_available(bound_port));
        assert!(!is_local_port_available(0));
        drop(listener);
        assert!(is_local_port_available(bound_port));
    }

    #[test]
    fn add_forward_validates_zero_and_duplicate_ports() {
        let runner = DummyRunner;
        let mut mgr = TunnelManager::new("s1", "colab");

        let zero_err = mgr
            .add_forward(
                &runner,
                TunnelForward {
                    label: "Bad".to_string(),
                    local_port: 0,
                    remote_port: 8000,
                },
            )
            .unwrap_err();
        assert!(matches!(zero_err, AppError::InvalidInput(_)));

        mgr.forwards.push(TunnelForward {
            label: "TensorBoard".to_string(),
            local_port: 6006,
            remote_port: 6006,
        });
        let dup_err = mgr
            .add_forward(
                &runner,
                TunnelForward {
                    label: "Other".to_string(),
                    local_port: 6006,
                    remote_port: 7000,
                },
            )
            .unwrap_err();
        assert!(matches!(dup_err, AppError::InvalidInput(_)));
    }
}
