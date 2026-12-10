use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::{AppError, AppResult, HardwareChoice};
use crate::infra::colab_cli::resolve_home_dir;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPathPair {
    pub local_dir: String,
    pub remote_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedHardwarePreset {
    pub hardware: String,
    pub high_mem: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSnippet {
    pub label: String,
    pub command: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    pub last_sync_by_session: BTreeMap<String, SyncPathPair>,
    pub last_log_by_session: BTreeMap<String, String>,
    pub last_files_cwd_by_session: BTreeMap<String, String>,
    pub last_hardware: Option<SavedHardwarePreset>,
    pub custom_snippets: Vec<CommandSnippet>,
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn default_state_path() -> Option<PathBuf> {
    if let Some(override_path) = non_empty_env("COLAB_MENU_STATE_PATH") {
        return Some(PathBuf::from(override_path));
    }

    if cfg!(windows) {
        if let Some(appdata) = non_empty_env("APPDATA") {
            return Some(PathBuf::from(appdata).join("colab-menu").join("state.json"));
        }
        return resolve_home_dir().map(|h| h.join(".config").join("colab-menu").join("state.json"));
    }

    if let Some(xdg) = non_empty_env("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg).join("colab-menu").join("state.json"));
    }
    resolve_home_dir().map(|h| h.join(".config").join("colab-menu").join("state.json"))
}

impl AppState {
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> AppResult<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| AppError::Io(format!("Failed to serialize state JSON: {e}")))?;
        fs::write(path, format!("{json}\n"))?;
        Ok(())
    }

    pub fn load_default() -> Self {
        if cfg!(test) {
            return Self::default();
        }
        default_state_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    pub fn save_default(&self) {
        if cfg!(test) {
            return;
        }
        if let Some(path) = default_state_path() {
            let _ = self.save_to(&path);
        }
    }

    pub fn set_sync_paths(
        &mut self,
        session: &str,
        local_dir: impl Into<String>,
        remote_dir: impl Into<String>,
    ) {
        self.last_sync_by_session.insert(
            session.to_string(),
            SyncPathPair {
                local_dir: local_dir.into(),
                remote_dir: remote_dir.into(),
            },
        );
    }

    pub fn get_sync_paths(&self, session: &str) -> Option<&SyncPathPair> {
        self.last_sync_by_session.get(session)
    }

    pub fn set_last_log(&mut self, session: &str, remote_log: impl Into<String>) {
        self.last_log_by_session
            .insert(session.to_string(), remote_log.into());
    }

    pub fn get_last_log(&self, session: &str) -> Option<&str> {
        self.last_log_by_session.get(session).map(String::as_str)
    }

    pub fn set_files_cwd(&mut self, session: &str, cwd: impl Into<String>) {
        self.last_files_cwd_by_session
            .insert(session.to_string(), cwd.into());
    }

    pub fn get_files_cwd(&self, session: &str) -> Option<&str> {
        self.last_files_cwd_by_session
            .get(session)
            .map(String::as_str)
    }

    pub fn set_last_hardware(&mut self, hardware: HardwareChoice, high_mem: bool) {
        self.last_hardware = Some(SavedHardwarePreset {
            hardware: hardware.as_id().to_string(),
            high_mem: high_mem && hardware.supports_high_mem(),
        });
    }

    pub fn get_last_hardware(&self) -> Option<(HardwareChoice, bool)> {
        let saved = self.last_hardware.as_ref()?;
        let hw = HardwareChoice::from_id(&saved.hardware)?;
        Some((hw, saved.high_mem && hw.supports_high_mem()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_state_roundtrips_and_recovers_from_corrupt_json() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join("state.json");

        let mut state = AppState::default();
        state.set_sync_paths("s1", "/home/dev/proj", "/content/proj");
        state.set_last_log("s1", "/content/runs/train.log");
        state.set_files_cwd("s1", "/content/checkpoints");
        state.set_last_hardware(HardwareChoice::GpuA100, true);
        state.custom_snippets.push(CommandSnippet {
            label: "Check GPU".to_string(),
            command: "!nvidia-smi".to_string(),
        });

        state.save_to(&path).unwrap();
        let loaded = AppState::load_from(&path);
        assert_eq!(loaded, state);
        assert_eq!(
            loaded.get_sync_paths("s1"),
            Some(&SyncPathPair {
                local_dir: "/home/dev/proj".to_string(),
                remote_dir: "/content/proj".to_string(),
            })
        );
        assert_eq!(loaded.get_last_log("s1"), Some("/content/runs/train.log"));
        assert_eq!(loaded.get_files_cwd("s1"), Some("/content/checkpoints"));
        assert_eq!(
            loaded.get_last_hardware(),
            Some((HardwareChoice::GpuA100, true))
        );

        // Corrupt JSON falls back cleanly to default
        fs::write(&path, "{not valid json").unwrap();
        assert_eq!(AppState::load_from(&path), AppState::default());

        // Missing file falls back cleanly to default
        assert_eq!(
            AppState::load_from(&tmp.path().join("missing.json")),
            AppState::default()
        );
    }

    #[test]
    fn high_mem_is_clamped_when_hardware_does_not_support_it() {
        let mut state = AppState::default();
        state.set_last_hardware(HardwareChoice::GpuL4, true);
        assert_eq!(
            state.get_last_hardware(),
            Some((HardwareChoice::GpuL4, false))
        );
    }
}
