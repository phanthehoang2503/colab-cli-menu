use std::path::{Path, PathBuf};

use crate::domain::{
    AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, SessionInfo, StatusBanner,
};
use crate::infra::browser;
use crate::infra::ide::{self, IdeKind};
use crate::infra::state::{AppState, CommandSnippet};
use crate::infra::telemetry;
use crate::infra::tunnel::TunnelManager;
use crate::menus::files::FilesMenu;
use crate::menus::tunnels::TunnelsMenu;
use crate::menus::{prompt_input, PromptValue};
use crate::ports::{
    ColabGateway, CommandRunner, LogStreamService, MenuScreen, RemoteFileBrowser, SyncService,
    TerminalUi, TransferService,
};
use crate::ui::colors::{BOLD, CYAN, GREEN, MAGENTA, RED, RESET, YELLOW};

#[derive(Clone, Copy)]
enum WorkspaceAction {
    Rsync,
    AutoSync,
    ZipUpload,
    Files,
    MountDrive,
    Ssh,
    Repl,
    OpenUrl,
    OpenIde,
    Tunnels,
    GpuSnapshot,
    Exec,
    RestartKernel,
    Status,
    StopSession,
    StreamLog,
    MainMenu,
    Back,
}

enum LogPickAction {
    Detected(usize),
    Manual,
    Cancel,
}

enum IdePickAction {
    Launch(usize),
    ConfigOnly,
    Cancel,
}

enum ExecPickAction {
    Builtin(usize),
    Custom(usize),
    EnterCustom,
    DeleteCustom,
    Cancel,
}

const BUILTIN_SNIPPETS: &[(&str, &str)] = &[
    ("GPU & CUDA info", "!nvidia-smi"),
    ("Disk usage (/content)", "!df -h /content"),
    ("Python processes", "!ps aux | grep python"),
    (
        "PyTorch + CUDA check",
        "import torch; print(torch.__version__, 'CUDA:', torch.cuda.is_available(), torch.cuda.get_device_name(0) if torch.cuda.is_available() else '')",
    ),
    (
        "Installed ML packages",
        "!pip list | grep -iE 'torch|transformers|diffusers|accelerate|vllm|unsloth|jax'",
    ),
];

pub struct WorkspaceMenu<'a> {
    session: SessionInfo,
    gateway: &'a dyn ColabGateway,
    transfer: &'a dyn TransferService,
    sync: &'a dyn SyncService,
    log_stream: &'a dyn LogStreamService,
    remote_fs: &'a dyn RemoteFileBrowser,
    runner: &'a dyn CommandRunner,
    last_sync_paths: Option<(PathBuf, String)>,
    stopped: bool,
    tunnel_manager: TunnelManager,
}

impl<'a> WorkspaceMenu<'a> {
    pub fn new(
        session: SessionInfo,
        gateway: &'a dyn ColabGateway,
        transfer: &'a dyn TransferService,
        sync: &'a dyn SyncService,
        log_stream: &'a dyn LogStreamService,
        remote_fs: &'a dyn RemoteFileBrowser,
        runner: &'a dyn CommandRunner,
    ) -> Self {
        let tunnel_manager = TunnelManager::new(session.name.clone(), gateway.colab_bin());
        let last_sync_paths = AppState::load_default()
            .get_sync_paths(&session.name)
            .filter(|pair| Path::new(&pair.local_dir).is_dir())
            .map(|pair| (PathBuf::from(&pair.local_dir), pair.remote_dir.clone()));
        Self {
            session,
            gateway,
            transfer,
            sync,
            log_stream,
            remote_fs,
            runner,
            last_sync_paths,
            stopped: false,
            tunnel_manager,
        }
    }

    pub fn session_was_stopped(&self) -> bool {
        self.stopped
    }

    fn stop_tunnels_for_exclusive_ssh(&mut self, ui: &mut dyn TerminalUi) {
        if self.tunnel_manager.is_running() {
            self.tunnel_manager.stop_all();
            ui.println(&format!(
                "{YELLOW}Stopped active Web UI tunnel(s) to free Colab's SSH session slot.{RESET}"
            ));
        }
    }

    fn prompt_sync_paths(
        &mut self,
        ui: &mut dyn TerminalUi,
        src_label: &str,
        cancel_msg: &str,
    ) -> Result<(PathBuf, String), StatusBanner> {
        let (default_src_display, prev_pair) = match &self.last_sync_paths {
            Some((prev_src, prev_dest)) => (
                prev_src.to_string_lossy().into_owned(),
                Some((prev_src.clone(), prev_dest.clone())),
            ),
            None => (".".to_string(), None),
        };
        let src_prompt = format!("{src_label} [default: {default_src_display}, q: cancel]: ");

        let raw_src = match prompt_input(ui, &src_prompt, true, true) {
            PromptValue::Value(v) => v,
            PromptValue::Cancelled | PromptValue::Eof => {
                return Err(StatusBanner::warn(cancel_msg));
            }
        };

        let mut src_dir = self.runner.normalize_local_path(&raw_src);
        if src_dir.is_empty() {
            src_dir = default_src_display;
        }

        let src_path = Path::new(&src_dir);
        if !src_path.is_dir() {
            ui.println(&format!(
                "\n{RED}Directory '{src_dir}' does not exist!{RESET}"
            ));
            return Err(StatusBanner::err("Directory does not exist"));
        }

        let abs_src = std::fs::canonicalize(src_path).unwrap_or_else(|_| src_path.to_path_buf());
        let default_rdest = match prev_pair {
            Some((ref prev_src, ref prev_dest)) if abs_src == *prev_src => prev_dest.clone(),
            _ => {
                let folder_name = abs_src
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or("workspace");
                format!("/content/{folder_name}")
            }
        };

        let rdest = match prompt_input(
            ui,
            &format!("Destination directory on Colab [default: {default_rdest}, q: cancel]: "),
            false,
            true,
        ) {
            PromptValue::Value(v) if v.is_empty() => default_rdest,
            PromptValue::Value(v) => v,
            PromptValue::Cancelled | PromptValue::Eof => {
                return Err(StatusBanner::warn(cancel_msg));
            }
        };

        self.last_sync_paths = Some((abs_src.clone(), rdest.clone()));
        let mut state = AppState::load_default();
        state.set_sync_paths(
            &self.session.name,
            abs_src.to_string_lossy().into_owned(),
            rdest.clone(),
        );
        state.save_default();
        Ok((abs_src, rdest))
    }

    fn handle_rsync(&mut self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println(&format!("\n{CYAN}{BOLD}=== RSYNC CODE SYNC ==={RESET}\n"));
        let (abs_src, rdest) =
            match self.prompt_sync_paths(ui, "Local source directory", "Sync cancelled") {
                Ok(paths) => paths,
                Err(banner) => return banner,
            };

        match self
            .sync
            .rsync_sync_folder(&self.session.name, &abs_src, &rdest, ui)
        {
            Ok(()) => StatusBanner::ok("Rsync sync complete"),
            Err(e) => StatusBanner::err(format!("Rsync error: {e}")),
        }
    }

    fn handle_auto_sync(&mut self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println(&format!(
            "\n{CYAN}{BOLD}=== AUTO-SYNC ON FILE SAVE ==={RESET}\n"
        ));
        let (abs_src, rdest) =
            match self.prompt_sync_paths(ui, "Directory to watch", "Auto-sync cancelled") {
                Ok(paths) => paths,
                Err(banner) => return banner,
            };

        match self
            .sync
            .auto_sync_watcher(&self.session.name, &abs_src, &rdest, ui)
        {
            Ok(()) => StatusBanner::ok("Auto-sync stopped"),
            Err(e) => StatusBanner::err(format!("Auto-sync error: {e}")),
        }
    }

    fn handle_zip_upload(&mut self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println(&format!(
            "\n{CYAN}{BOLD}=== PACK ZIP & UPLOAD TO COLAB ==={RESET}\n"
        ));
        let (abs_src, rdest) =
            match self.prompt_sync_paths(ui, "Local source directory", "Zip upload cancelled") {
                Ok(paths) => paths,
                Err(banner) => return banner,
            };

        match self
            .transfer
            .pack_and_upload_zip(&self.session.name, &abs_src, &rdest, ui)
        {
            Ok(()) => StatusBanner::ok("Zip packed & extracted"),
            Err(e) => StatusBanner::err(format!("Zip upload error: {e}")),
        }
    }

    fn handle_mount_drive(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println("");
        let dpath = match prompt_input(
            ui,
            "Mount path [default: /content/drive, q: cancel]: ",
            false,
            true,
        ) {
            PromptValue::Value(v) if v.is_empty() => "/content/drive".to_string(),
            PromptValue::Value(v) => v,
            PromptValue::Cancelled | PromptValue::Eof => {
                return StatusBanner::warn("Drive mount cancelled");
            }
        };

        ui.show_loading("Checking Google Drive...");
        let mydrive = format!("{}/MyDrive", dpath.trim_end_matches('/'));
        let mounted = self
            .gateway
            .ls(&self.session.name, &mydrive)
            .map(|o| o.success())
            .unwrap_or(false);
        ui.clear_loading();

        if mounted {
            ui.println(&format!(
                "{GREEN}✓ Google Drive is already mounted at '{dpath}'.{RESET}"
            ));
            if matches!(
                ui.confirm("Google Drive is already mounted. Remount?", false),
                Some(true)
            ) {
                let code = format!(
                    "from google.colab import drive; drive.mount('{dpath}', force_remount=True)"
                );
                match self.gateway.exec(Some(&self.session.name), &code, None) {
                    Ok(0) => StatusBanner::ok("Google Drive remounted"),
                    _ => StatusBanner::err("Failed to remount Google Drive"),
                }
            } else {
                StatusBanner::ok("Google Drive is ready")
            }
        } else {
            let _ = self.gateway.drivemount(&self.session.name, &dpath);
            let verified = self
                .gateway
                .ls(&self.session.name, &mydrive)
                .map(|o| o.success())
                .unwrap_or(false);
            if verified {
                ui.println(&format!(
                    "\n{GREEN}✓ Google Drive mounted successfully at '{dpath}'!{RESET}"
                ));
                StatusBanner::ok("Google Drive mounted")
            } else {
                StatusBanner::err(format!("Could not verify mount at {dpath}"))
            }
        }
    }

    fn handle_exec(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        self.handle_exec_with(ui, None)
    }

    fn handle_exec_with(&self, ui: &mut dyn TerminalUi, state_path: Option<&Path>) -> StatusBanner {
        let mut state = match state_path {
            Some(p) => AppState::load_from(p),
            None => AppState::load_default(),
        };

        let mut items = Vec::new();
        let mut actions: Vec<Option<ExecPickAction>> = Vec::new();

        items.push(MenuItem::group("Quick Snippets"));
        actions.push(None);
        for (i, (label, cmd)) in BUILTIN_SNIPPETS.iter().enumerate() {
            let mut item = MenuItem::new(*label).description(*cmd);
            if let Some(ch) = char::from_digit((i + 1) as u32, 10) {
                if i < 9 {
                    item = item.shortcut(ch);
                }
            }
            items.push(item);
            actions.push(Some(ExecPickAction::Builtin(i)));
        }

        if !state.custom_snippets.is_empty() {
            items.push(MenuItem::group("Saved Custom Snippets"));
            actions.push(None);
            for (i, snip) in state.custom_snippets.iter().enumerate() {
                let mut item = MenuItem::new(&snip.label).description(&snip.command);
                let idx = BUILTIN_SNIPPETS.len() + i;
                if let Some(ch) = char::from_digit((idx + 1) as u32, 10) {
                    if idx < 9 {
                        item = item.shortcut(ch);
                    }
                }
                items.push(item);
                actions.push(Some(ExecPickAction::Custom(i)));
            }
        }

        items.push(MenuItem::separator());
        actions.push(None);

        items.push(
            MenuItem::with_shortcut('e', "Enter custom command / code...")
                .description("Run any shell (!cmd) or Python snippet"),
        );
        actions.push(Some(ExecPickAction::EnterCustom));

        if !state.custom_snippets.is_empty() {
            items.push(
                MenuItem::with_shortcut('d', "Delete a saved snippet")
                    .description("Remove one of your saved custom snippets"),
            );
            actions.push(Some(ExecPickAction::DeleteCustom));
        }

        items.push(MenuItem::with_shortcut('q', "Cancel"));
        actions.push(Some(ExecPickAction::Cancel));

        let spec = MenuSpec::new(format!("RUN COMMAND & SNIPPETS: {}", self.session.name))
            .breadcrumb(format!("Main › Sessions › {} › Exec", self.session.name))
            .status_pill(format!(
                "{} built-in · {} saved",
                BUILTIN_SNIPPETS.len(),
                state.custom_snippets.len()
            ))
            .items(items)
            .footer_hint("↑↓ Move · 1-9 Snippet · e Enter Custom · d Delete Saved · q/Esc Cancel");

        let choice = match ui.select_menu(&spec) {
            MenuSelection::Selected(idx) => match actions.get(idx).and_then(|a| a.as_ref()) {
                Some(ExecPickAction::Builtin(i)) => ExecPickAction::Builtin(*i),
                Some(ExecPickAction::Custom(i)) => ExecPickAction::Custom(*i),
                Some(ExecPickAction::EnterCustom) => ExecPickAction::EnterCustom,
                Some(ExecPickAction::DeleteCustom) => ExecPickAction::DeleteCustom,
                Some(ExecPickAction::Cancel) | None => {
                    return StatusBanner::warn("Execution cancelled")
                }
            },
            MenuSelection::Shortcut('e' | 'E') => ExecPickAction::EnterCustom,
            MenuSelection::Shortcut('d' | 'D') if !state.custom_snippets.is_empty() => {
                ExecPickAction::DeleteCustom
            }
            _ => return StatusBanner::warn("Execution cancelled"),
        };

        let (cmd, was_custom_entry) = match choice {
            ExecPickAction::Builtin(i) => (BUILTIN_SNIPPETS[i].1.to_string(), false),
            ExecPickAction::Custom(i) => (state.custom_snippets[i].command.clone(), false),
            ExecPickAction::DeleteCustom => {
                return self.handle_delete_custom_snippet(ui, &mut state, state_path);
            }
            ExecPickAction::EnterCustom => {
                ui.println("");
                match prompt_input(ui, "Command or code to execute [q: cancel]: ", false, true) {
                    PromptValue::Value(v) if !v.is_empty() => (v, true),
                    _ => return StatusBanner::warn("Execution cancelled"),
                }
            }
            ExecPickAction::Cancel => return StatusBanner::warn("Execution cancelled"),
        };

        ui.println(&format!("\n{CYAN}Running:{RESET} {cmd}\n"));
        let res = self.gateway.exec(Some(&self.session.name), &cmd, None);

        let banner = match res {
            Ok(0) => {
                if was_custom_entry {
                    if let Some(true) =
                        ui.confirm("Save this command as a reusable snippet?", false)
                    {
                        if let PromptValue::Value(label) =
                            prompt_input(ui, "Snippet label [q: cancel]: ", false, true)
                        {
                            let trimmed = label.trim();
                            if !trimmed.is_empty() {
                                state.custom_snippets.push(CommandSnippet {
                                    label: trimmed.to_string(),
                                    command: cmd.clone(),
                                });
                                match state_path {
                                    Some(p) => {
                                        let _ = state.save_to(p);
                                    }
                                    None => state.save_default(),
                                }
                            }
                        }
                    }
                }
                StatusBanner::ok("Execution complete")
            }
            Ok(code) => StatusBanner::err(format!("Execution failed (exit code {code})")),
            Err(e) => {
                ui.eprintln(&format!("{RED}{e}{RESET}"));
                StatusBanner::err(format!("Execution failed: {e}"))
            }
        };
        ui.wait_for_key("Press any key to go back...");
        banner
    }

    fn handle_delete_custom_snippet(
        &self,
        ui: &mut dyn TerminalUi,
        state: &mut AppState,
        state_path: Option<&Path>,
    ) -> StatusBanner {
        let mut items: Vec<MenuItem> = state
            .custom_snippets
            .iter()
            .enumerate()
            .map(|(i, snip)| {
                let mut item = MenuItem::new(&snip.label).description(&snip.command);
                if let Some(ch) = char::from_digit((i + 1) as u32, 10) {
                    if i < 9 {
                        item = item.shortcut(ch);
                    }
                }
                item
            })
            .collect();
        items.push(MenuItem::separator());
        items.push(MenuItem::with_shortcut('q', "Cancel"));

        let spec = MenuSpec::new("DELETE SAVED SNIPPET")
            .breadcrumb(format!(
                "Main › Sessions › {} › Exec › Delete",
                self.session.name
            ))
            .items(items);

        let remove_idx = match ui.select_menu(&spec) {
            MenuSelection::Selected(idx) if idx < state.custom_snippets.len() => idx,
            _ => return StatusBanner::warn("Snippet deletion cancelled"),
        };

        let removed = state.custom_snippets.remove(remove_idx);
        match state_path {
            Some(p) => {
                let _ = state.save_to(p);
            }
            None => state.save_default(),
        }
        StatusBanner::ok(format!("Deleted snippet '{}'", removed.label))
    }

    fn pick_remote_log(&self, ui: &mut dyn TerminalUi, detected: &[String]) -> Option<String> {
        let saved_log = AppState::load_default()
            .get_last_log(&self.session.name)
            .map(ToString::to_string);
        let fallback_log = saved_log.as_deref().unwrap_or("/content/train.log");

        if detected.is_empty() {
            return match prompt_input(
                ui,
                &format!("Log file path on Colab [default: {fallback_log}, q: cancel]: "),
                false,
                true,
            ) {
                PromptValue::Value(v) if v.is_empty() => Some(fallback_log.to_string()),
                PromptValue::Value(v) => Some(v),
                PromptValue::Cancelled | PromptValue::Eof => None,
            };
        }

        let mut items = Vec::new();
        let mut actions: Vec<Option<LogPickAction>> = Vec::new();

        items.push(MenuItem::group("Detected Logs on Server"));
        actions.push(None);
        for (i, path) in detected.iter().enumerate() {
            let mut item = MenuItem::new(path.clone());
            if let Some(ch) = char::from_digit((i + 1) as u32, 10) {
                if i < 9 {
                    item = item.shortcut(ch);
                }
            }
            items.push(item);
            actions.push(Some(LogPickAction::Detected(i)));
        }

        items.push(MenuItem::separator());
        actions.push(None);

        items.push(MenuItem::with_shortcut('p', "Enter path manually..."));
        actions.push(Some(LogPickAction::Manual));

        items.push(MenuItem::with_shortcut('q', "Cancel"));
        actions.push(Some(LogPickAction::Cancel));

        let spec = MenuSpec::new("SELECT LOG FILE TO STREAM")
            .breadcrumb(format!(
                "Main › Sessions › {} › Stream Log",
                self.session.name
            ))
            .status_pill(format!("{} logs", detected.len()))
            .items(items);

        match ui.select_menu(&spec) {
            MenuSelection::Selected(idx) => match actions.get(idx).and_then(|a| a.as_ref()) {
                Some(LogPickAction::Detected(i)) => Some(detected[*i].clone()),
                Some(LogPickAction::Manual) => {
                    let default_log = saved_log.as_deref().unwrap_or(detected[0].as_str());
                    match prompt_input(
                        ui,
                        &format!("Log file path on Colab [default: {default_log}, q: cancel]: "),
                        false,
                        true,
                    ) {
                        PromptValue::Value(v) if v.is_empty() => Some(default_log.to_string()),
                        PromptValue::Value(v) => Some(v),
                        PromptValue::Cancelled | PromptValue::Eof => None,
                    }
                }
                Some(LogPickAction::Cancel) | None => None,
            },
            MenuSelection::Shortcut('p' | 'P') => {
                let default_log = saved_log.as_deref().unwrap_or(detected[0].as_str());
                match prompt_input(
                    ui,
                    &format!("Log file path on Colab [default: {default_log}, q: cancel]: "),
                    false,
                    true,
                ) {
                    PromptValue::Value(v) if v.is_empty() => Some(default_log.to_string()),
                    PromptValue::Value(v) => Some(v),
                    PromptValue::Cancelled | PromptValue::Eof => None,
                }
            }
            _ => None,
        }
    }

    fn handle_stream_log(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println(&format!("\n{CYAN}{BOLD}=== STREAM SERVER LOG ==={RESET}\n"));
        ui.show_loading("Scanning log files on server...");
        let scan_res = self.log_stream.list_remote_logs(&self.session.name);
        ui.clear_loading();
        let detected = match scan_res {
            Ok(logs) => logs,
            Err(e) => {
                ui.println(&format!("{YELLOW}Could not scan remote logs: {e}{RESET}"));
                Vec::new()
            }
        };

        let remote_log = match self.pick_remote_log(ui, &detected) {
            Some(path) => path,
            None => return StatusBanner::warn("Log stream cancelled"),
        };

        let mut state = AppState::load_default();
        state.set_last_log(&self.session.name, &remote_log);
        state.save_default();

        let raw_local = match prompt_input(
            ui,
            "Also save to local file [empty: view only, q: cancel]: ",
            true,
            true,
        ) {
            PromptValue::Value(v) => v,
            PromptValue::Cancelled | PromptValue::Eof => {
                return StatusBanner::warn("Log stream cancelled");
            }
        };

        let norm_local = self.runner.normalize_local_path(&raw_local);
        let local_path_buf = if norm_local.is_empty() {
            None
        } else {
            Some(PathBuf::from(&norm_local))
        };

        if let Some(ref lp) = local_path_buf {
            ui.println(&format!(
                "\n{GREEN}Streaming:{RESET} {YELLOW}{remote_log}{RESET} -> {YELLOW}{}{RESET}",
                lp.display()
            ));
        } else {
            ui.println(&format!(
                "\n{GREEN}Streaming:{RESET} {YELLOW}{remote_log}{RESET}"
            ));
        }
        ui.println(&format!("{MAGENTA}Press [Ctrl + C] to stop.{RESET}\n"));

        match self.log_stream.stream_remote_log(
            &self.session.name,
            &remote_log,
            local_path_buf.as_deref(),
            50,
            ui,
        ) {
            Ok(()) => StatusBanner::ok("Log stream stopped"),
            Err(e) => StatusBanner::err(format!("Log stream error: {e}")),
        }
    }

    fn handle_restart_kernel(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println("");
        match ui.confirm(
            &format!("Confirm restarting Kernel of '{}'?", self.session.name),
            false,
        ) {
            Some(true) => {
                ui.show_loading("Restarting Kernel...");
                let res = self.gateway.restart_kernel(&self.session.name);
                ui.clear_loading();
                match res {
                    Ok(0) => StatusBanner::ok("Kernel restarted"),
                    Ok(code) => {
                        StatusBanner::err(format!("Failed to restart Kernel (exit code {code})"))
                    }
                    Err(e) => {
                        ui.eprintln(&format!("{RED}{e}{RESET}"));
                        StatusBanner::err(format!("Failed to restart Kernel: {e}"))
                    }
                }
            }
            _ => StatusBanner::warn("Kernel restart cancelled"),
        }
    }

    fn handle_stop(&mut self, ui: &mut dyn TerminalUi) -> (bool, StatusBanner) {
        ui.println("");
        match ui.confirm(
            &format!("Confirm stopping session '{}'?", self.session.name),
            false,
        ) {
            Some(true) => match self.gateway.stop_session(&self.session.name) {
                Ok(0) => {
                    self.stopped = true;
                    (
                        true,
                        StatusBanner::ok(format!("Stopped session {}", self.session.name)),
                    )
                }
                Ok(code) => (
                    false,
                    StatusBanner::err(format!(
                        "Failed to stop session {} (exit code {code})",
                        self.session.name
                    )),
                ),
                Err(e) => {
                    ui.eprintln(&format!("{RED}{e}{RESET}"));
                    (
                        false,
                        StatusBanner::err(format!(
                            "Failed to stop session {}: {e}",
                            self.session.name
                        )),
                    )
                }
            },
            _ => (false, StatusBanner::warn("Session stop cancelled")),
        }
    }

    fn handle_open_url(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println("");
        ui.show_loading("Fetching session URL...");
        let res = self.gateway.url(&self.session.name);
        ui.clear_loading();

        let banner = match res {
            Ok(out) => {
                let text = out.combined_output();
                if !text.is_empty() {
                    ui.println(&text);
                }
                if !out.success() {
                    StatusBanner::err(if text.trim().is_empty() {
                        format!("Failed to get URL (exit code {})", out.status_code)
                    } else {
                        format!("Failed to get URL: {}", text.trim())
                    })
                } else if let Some(url) = browser::extract_first_url(&text) {
                    let copied = browser::copy_to_clipboard(self.runner, &url).is_ok();
                    match browser::open_url(self.runner, &url) {
                        Ok(()) => {
                            let suffix = if copied {
                                " and copied to clipboard"
                            } else {
                                ""
                            };
                            ui.println(&format!("{GREEN}✓ Opened in browser{suffix}.{RESET}"));
                            StatusBanner::ok(format!("Opened session URL in browser{suffix}"))
                        }
                        Err(err) => {
                            ui.println(&format!(
                                "{YELLOW}Could not open browser automatically: {err}{RESET}"
                            ));
                            if copied {
                                ui.println(&format!(
                                    "{GREEN}✓ URL copied to clipboard. Open manually: {url}{RESET}"
                                ));
                                StatusBanner::warn("URL copied to clipboard (open manually)")
                            } else {
                                StatusBanner::warn("Browser launch failed — see URL above")
                            }
                        }
                    }
                } else {
                    StatusBanner::warn("No URL found in output")
                }
            }
            Err(e) => {
                ui.eprintln(&format!("{RED}{e}{RESET}"));
                StatusBanner::err(format!("Failed to get URL: {e}"))
            }
        };

        ui.wait_for_key("Press any key to go back...");
        banner
    }

    fn handle_open_ide(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        let detected = ide::detect_installed_ides();
        self.handle_open_ide_with(ui, &detected, None)
    }

    fn handle_open_ide_with(
        &self,
        ui: &mut dyn TerminalUi,
        detected: &[(IdeKind, String)],
        home_override: Option<&Path>,
    ) -> StatusBanner {
        let mut items = Vec::new();
        let mut actions: Vec<Option<IdePickAction>> = Vec::new();

        if detected.is_empty() {
            items.push(MenuItem::group(
                "No IDE CLI found on PATH (code / cursor / windsurf)",
            ));
            actions.push(None);
        } else {
            items.push(MenuItem::group("Detected IDEs"));
            actions.push(None);
            for (i, (kind, bin)) in detected.iter().enumerate() {
                let mut item = MenuItem::new(format!("Open in {}", kind.label()))
                    .description(format!("Binary: {bin}"));
                if let Some(ch) = char::from_digit((i + 1) as u32, 10) {
                    if i < 9 {
                        item = item.shortcut(ch);
                    }
                }
                items.push(item);
                actions.push(Some(IdePickAction::Launch(i)));
            }
        }

        items.push(MenuItem::separator());
        actions.push(None);

        items.push(
            MenuItem::with_shortcut('c', "Write ~/.ssh/config only")
                .description("Configure SSH host alias and copy `ssh <host>` command"),
        );
        actions.push(Some(IdePickAction::ConfigOnly));

        items.push(MenuItem::with_shortcut('q', "Cancel"));
        actions.push(Some(IdePickAction::Cancel));

        let spec = MenuSpec::new("IDE REMOTE-SSH LAUNCHER")
            .breadcrumb(format!("Main › Sessions › {} › IDE", self.session.name))
            .status_pill(format!("host: {}", ide::ssh_host_alias(&self.session.name)))
            .items(items)
            .footer_hint("↑↓ Move · Enter Select · 1-3 IDE · c SSH Config Only · q/Esc Cancel");

        let picked = match ui.select_menu(&spec) {
            MenuSelection::Selected(idx) => match actions.get(idx).and_then(|a| a.as_ref()) {
                Some(IdePickAction::Launch(i)) => Some(Ok(*i)),
                Some(IdePickAction::ConfigOnly) => Some(Err(())),
                Some(IdePickAction::Cancel) | None => None,
            },
            MenuSelection::Shortcut('c' | 'C') => Some(Err(())),
            _ => None,
        };

        let Some(choice) = picked else {
            return StatusBanner::warn("IDE launch cancelled");
        };

        match choice {
            Err(()) => {
                ui.println("");
                ui.show_loading("Updating SSH config...");
                let res = match home_override {
                    Some(home) => ide::configure_ssh_host_with(
                        self.runner,
                        self.gateway.colab_bin(),
                        &self.session.name,
                        home,
                        false,
                        None,
                    ),
                    None => ide::configure_ssh_host(
                        self.runner,
                        self.gateway.colab_bin(),
                        &self.session.name,
                    ),
                };
                ui.clear_loading();
                match res {
                    Ok(setup) => {
                        let ssh_cmd = format!("ssh {}", setup.host_alias);
                        let copied = browser::copy_to_clipboard(self.runner, &ssh_cmd).is_ok();
                        ui.println(&format!(
                            "{GREEN}✓ SSH host '{}' configured.{RESET}",
                            setup.host_alias
                        ));
                        for path in &setup.updated_configs {
                            ui.println(&format!("  • {}", path.display()));
                        }
                        if copied {
                            ui.println(&format!("  Copied command: {CYAN}{ssh_cmd}{RESET}"));
                        } else {
                            ui.println(&format!("  Connect with:   {CYAN}{ssh_cmd}{RESET}"));
                        }
                        ui.wait_for_key("Press any key to go back...");
                        StatusBanner::ok(format!("SSH config updated for '{}'", setup.host_alias))
                    }
                    Err(e) => {
                        ui.eprintln(&format!("{RED}{e}{RESET}"));
                        ui.wait_for_key("Press any key to go back...");
                        StatusBanner::err(format!("SSH config failed: {e}"))
                    }
                }
            }
            Ok(idx) => {
                let (kind, bin) = &detected[idx];
                let default_dir = self
                    .last_sync_paths
                    .as_ref()
                    .map(|(_, r)| r.as_str())
                    .unwrap_or("/content");
                ui.println("");
                let remote_dir = match prompt_input(
                    ui,
                    &format!("Remote folder on Colab [default: {default_dir}, q: cancel]: "),
                    false,
                    true,
                ) {
                    PromptValue::Value(v) if v.is_empty() => default_dir.to_string(),
                    PromptValue::Value(v) => v,
                    PromptValue::Cancelled | PromptValue::Eof => {
                        return StatusBanner::warn("IDE launch cancelled");
                    }
                };

                ui.show_loading(&format!("Configuring SSH & launching {}...", kind.label()));
                let res = match home_override {
                    Some(home) => ide::launch_ide_with(
                        self.runner,
                        self.gateway.colab_bin(),
                        &self.session.name,
                        bin,
                        &remote_dir,
                        home,
                        false,
                        None,
                    ),
                    None => ide::launch_ide(
                        self.runner,
                        self.gateway.colab_bin(),
                        &self.session.name,
                        bin,
                        &remote_dir,
                    ),
                };
                ui.clear_loading();

                match res {
                    Ok(setup) => {
                        ui.println(&format!(
                            "{GREEN}✓ Launched {} on '{}':'{}'{RESET}",
                            kind.label(),
                            setup.host_alias,
                            remote_dir
                        ));
                        for path in &setup.updated_configs {
                            ui.println(&format!("  • SSH config: {}", path.display()));
                        }
                        ui.wait_for_key("Press any key to go back...");
                        StatusBanner::ok(format!(
                            "Launched {} ({})",
                            kind.label(),
                            setup.host_alias
                        ))
                    }
                    Err(e) => {
                        ui.eprintln(&format!("{RED}{e}{RESET}"));
                        ui.wait_for_key("Press any key to go back...");
                        StatusBanner::err(format!("Failed to launch {}: {e}", kind.label()))
                    }
                }
            }
        }
    }

    fn handle_gpu_snapshot(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.clear_screen();
        ui.draw_box_header(&format!("RUNTIME SNAPSHOT: {}", self.session.name));
        ui.println("");
        ui.show_loading("Collecting GPU / RAM / Disk snapshot...");
        let res = telemetry::fetch_runtime_snapshot(
            self.runner,
            self.gateway.colab_bin(),
            &self.session.name,
        );
        ui.clear_loading();

        let banner = match res {
            Ok(snapshot) => {
                ui.println(&telemetry::format_runtime_snapshot(&snapshot));
                StatusBanner::ok("Runtime snapshot updated")
            }
            Err(e) => {
                ui.eprintln(&format!("{RED}{e}{RESET}"));
                StatusBanner::err(format!("Snapshot failed: {e}"))
            }
        };

        ui.println("");
        ui.wait_for_key("Press any key to go back...");
        banner
    }
}

impl MenuScreen for WorkspaceMenu<'_> {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let mut last_status: Option<StatusBanner> = None;
        let mut last_selected: Option<usize> = None;

        loop {
            ui.clear_screen();

            let mut items = Vec::new();
            let mut actions: Vec<Option<WorkspaceAction>> = Vec::new();

            let mut push_item = |item: MenuItem, action: Option<WorkspaceAction>| {
                items.push(item);
                actions.push(action);
            };

            push_item(MenuItem::group("Files & Sync"), None);
            push_item(
                MenuItem::with_shortcut('1', "⇄  Rsync Sync"),
                Some(WorkspaceAction::Rsync),
            );
            push_item(
                MenuItem::with_shortcut('4', "File Manager"),
                Some(WorkspaceAction::Files),
            );
            push_item(
                MenuItem::with_shortcut('2', "Auto Sync"),
                Some(WorkspaceAction::AutoSync),
            );
            push_item(
                MenuItem::with_shortcut('5', "Mount Google Drive"),
                Some(WorkspaceAction::MountDrive),
            );
            push_item(
                MenuItem::with_shortcut('3', "Pack & Upload Zip"),
                Some(WorkspaceAction::ZipUpload),
            );

            push_item(MenuItem::group("Interactive & Control"), None);
            push_item(
                MenuItem::with_shortcut('6', "SSH Terminal"),
                Some(WorkspaceAction::Ssh),
            );
            push_item(
                MenuItem::with_shortcut('r', "Restart Kernel"),
                Some(WorkspaceAction::RestartKernel),
            );
            push_item(
                MenuItem::with_shortcut('7', "Python REPL"),
                Some(WorkspaceAction::Repl),
            );
            push_item(
                MenuItem::with_shortcut('s', "Detailed Status"),
                Some(WorkspaceAction::Status),
            );
            push_item(
                MenuItem::with_shortcut('8', "Open in Browser"),
                Some(WorkspaceAction::OpenUrl),
            );
            push_item(
                MenuItem::with_shortcut('x', "Stop Session"),
                Some(WorkspaceAction::StopSession),
            );
            push_item(
                MenuItem::with_shortcut('9', "Run Command & Code"),
                Some(WorkspaceAction::Exec),
            );
            push_item(
                MenuItem::with_shortcut('t', "Stream Server Log"),
                Some(WorkspaceAction::StreamLog),
            );
            let active_tunnels = self.tunnel_manager.active_count();
            let tunnels_label = if active_tunnels > 0 {
                format!("Web UI Tunnels ({active_tunnels} active)")
            } else {
                "Web UI Tunnels".to_string()
            };

            push_item(
                MenuItem::with_shortcut('v', "Open in VS Code / Cursor"),
                Some(WorkspaceAction::OpenIde),
            );
            push_item(
                MenuItem::with_shortcut('p', tunnels_label),
                Some(WorkspaceAction::Tunnels),
            );
            push_item(
                MenuItem::with_shortcut('g', "GPU / RAM / Disk"),
                Some(WorkspaceAction::GpuSnapshot),
            );

            push_item(MenuItem::separator(), None);
            push_item(
                MenuItem::with_shortcut('m', "↩  Main Menu"),
                Some(WorkspaceAction::MainMenu),
            );
            push_item(
                MenuItem::with_shortcut('q', "↩  Back to Sessions"),
                Some(WorkspaceAction::Back),
            );

            let status_pill = if active_tunnels > 0 {
                format!(
                    "● {} · {} · {} tunnel(s)",
                    self.session.accelerator, self.session.machine_shape, active_tunnels
                )
            } else {
                format!(
                    "● {} · {}",
                    self.session.accelerator, self.session.machine_shape
                )
            };

            let spec = MenuSpec::new(format!("WORKSPACE: {}", self.session.name))
                .breadcrumb(format!("Main › Sessions › {}", self.session.name))
                .status_pill(status_pill)
                .banner(last_status.take())
                .initial_selection(last_selected)
                .columns(2)
                .items(items);

            let action = match ui.select_menu(&spec) {
                MenuSelection::Selected(idx) => {
                    last_selected = Some(idx);
                    match actions.get(idx).and_then(|a| *a) {
                        Some(act) => act,
                        None => continue,
                    }
                }
                MenuSelection::Shortcut('m' | 'M') => return Ok(MenuNav::MainMenu),
                MenuSelection::Back | MenuSelection::Eof => return Ok(MenuNav::Back),
                MenuSelection::Interrupted => {
                    last_status = Some(StatusBanner::warn("Action cancelled"));
                    continue;
                }
                MenuSelection::Shortcut(_) => {
                    last_status = Some(StatusBanner::err("Invalid selection"));
                    continue;
                }
            };

            match action {
                WorkspaceAction::Rsync => last_status = Some(self.handle_rsync(ui)),
                WorkspaceAction::AutoSync => last_status = Some(self.handle_auto_sync(ui)),
                WorkspaceAction::ZipUpload => last_status = Some(self.handle_zip_upload(ui)),
                WorkspaceAction::Files => {
                    let mut files = FilesMenu::new(
                        &self.session.name,
                        self.gateway,
                        self.transfer,
                        self.remote_fs,
                        self.runner,
                    );
                    match files.run(ui)? {
                        MenuNav::MainMenu => return Ok(MenuNav::MainMenu),
                        MenuNav::Exit => return Ok(MenuNav::Exit),
                        _ => {}
                    }
                }
                WorkspaceAction::MountDrive => last_status = Some(self.handle_mount_drive(ui)),
                WorkspaceAction::Ssh => {
                    ui.println("");
                    self.stop_tunnels_for_exclusive_ssh(ui);
                    ui.println(&format!(
                        "{CYAN}Connecting SSH to '{}'... [Type 'exit' to disconnect]{RESET}",
                        self.session.name
                    ));
                    let _ = self.gateway.ssh(&self.session.name);
                    last_status = Some(StatusBanner::ok("Exited SSH session"));
                }
                WorkspaceAction::Repl => {
                    ui.println("");
                    ui.println(&format!(
                        "{CYAN}Opening Python REPL on '{}'... [Type 'exit()' to exit]{RESET}",
                        self.session.name
                    ));
                    let _ = self.gateway.repl(&self.session.name);
                    last_status = Some(StatusBanner::ok("Exited Python REPL"));
                }
                WorkspaceAction::OpenUrl => last_status = Some(self.handle_open_url(ui)),
                WorkspaceAction::OpenIde => {
                    self.stop_tunnels_for_exclusive_ssh(ui);
                    last_status = Some(self.handle_open_ide(ui));
                }
                WorkspaceAction::Tunnels => {
                    let mut tunnels =
                        TunnelsMenu::new(&self.session.name, &mut self.tunnel_manager, self.runner);
                    if tunnels.run(ui)? == MenuNav::Exit {
                        return Ok(MenuNav::Exit);
                    }
                }
                WorkspaceAction::GpuSnapshot => last_status = Some(self.handle_gpu_snapshot(ui)),
                WorkspaceAction::Exec => last_status = Some(self.handle_exec(ui)),
                WorkspaceAction::RestartKernel => {
                    last_status = Some(self.handle_restart_kernel(ui));
                }
                WorkspaceAction::Status => {
                    ui.println("");
                    ui.show_loading("Loading session status...");
                    let res = self.gateway.status(&self.session.name);
                    ui.clear_loading();
                    last_status = Some(match res {
                        Ok(out) => {
                            let text = out.combined_output();
                            if !text.is_empty() {
                                ui.println(&text);
                            }
                            if out.success() {
                                StatusBanner::ok("Status updated")
                            } else {
                                StatusBanner::err("Failed to get status")
                            }
                        }
                        Err(e) => {
                            ui.eprintln(&format!("{RED}{e}{RESET}"));
                            StatusBanner::err("Failed to get status")
                        }
                    });
                    ui.wait_for_key("Press any key to go back...");
                }
                WorkspaceAction::StopSession => {
                    self.stop_tunnels_for_exclusive_ssh(ui);
                    let (stopped, banner) = self.handle_stop(ui);
                    if stopped {
                        return Ok(MenuNav::Back);
                    }
                    last_status = Some(banner);
                }
                WorkspaceAction::StreamLog => last_status = Some(self.handle_stream_log(ui)),
                WorkspaceAction::MainMenu => return Ok(MenuNav::MainMenu),
                WorkspaceAction::Back => return Ok(MenuNav::Back),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::Mutex;

    use super::WorkspaceMenu;
    use crate::domain::{
        AppError, AppResult, CommandOutput, MenuSelection, MenuSpec, NewSessionConfig, ReadOutcome,
        RemoteEntry, SessionInfo, StatusBanner, StatusLevel, TokenInfo,
    };
    use crate::infra::ide::IdeKind;
    use crate::infra::state::AppState;
    use crate::ports::{
        ColabGateway, CommandRunner, LogStreamService, RemoteFileBrowser, SyncService, TerminalUi,
        TransferService,
    };

    struct MockGateway {
        exec_res: AppResult<i32>,
        restart_res: AppResult<i32>,
        stop_res: AppResult<i32>,
        url_res: AppResult<CommandOutput>,
        exec_cmds: Mutex<Vec<String>>,
    }

    impl Default for MockGateway {
        fn default() -> Self {
            Self {
                exec_res: Ok(0),
                restart_res: Ok(0),
                stop_res: Ok(0),
                url_res: Ok(CommandOutput {
                    status_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                }),
                exec_cmds: Mutex::new(Vec::new()),
            }
        }
    }

    impl ColabGateway for MockGateway {
        fn colab_bin(&self) -> &str {
            "colab"
        }
        fn get_active_sessions(&self) -> AppResult<Vec<SessionInfo>> {
            Ok(Vec::new())
        }
        fn fetch_token_info(&self) -> AppResult<TokenInfo> {
            Ok(TokenInfo::default())
        }
        fn delete_saved_token(&self) -> AppResult<()> {
            Ok(())
        }
        fn list_sessions_interactive(&self) -> AppResult<i32> {
            Ok(0)
        }
        fn new_session(&self, _c: &NewSessionConfig) -> AppResult<i32> {
            Ok(0)
        }
        fn stop_session(&self, _s: &str) -> AppResult<i32> {
            self.stop_res.clone()
        }
        fn restart_kernel(&self, _s: &str) -> AppResult<i32> {
            self.restart_res.clone()
        }
        fn status(&self, _s: &str) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn url(&self, _s: &str) -> AppResult<CommandOutput> {
            self.url_res.clone()
        }
        fn exec(&self, _s: Option<&str>, c: &str, _t: Option<u64>) -> AppResult<i32> {
            self.exec_cmds.lock().unwrap().push(c.to_string());
            self.exec_res.clone()
        }
        fn ls(&self, _s: &str, _r: &str) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn upload(&self, _s: Option<&str>, _l: &Path, _r: &str, _q: bool) -> AppResult<i32> {
            Ok(0)
        }
        fn download(&self, _s: &str, _r: &str, _l: &Path) -> AppResult<i32> {
            Ok(0)
        }
        fn rm(&self, _s: &str, _r: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn drivemount(&self, _s: &str, _m: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn ssh(&self, _s: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn repl(&self, _s: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn usage(&self) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    type RecordedCall = (String, Vec<String>, Option<String>);

    struct MockServices {
        list_logs_res: AppResult<Vec<String>>,
        last_stream_log: Mutex<Option<String>>,
        capture_calls: Mutex<Vec<RecordedCall>>,
    }

    impl Default for MockServices {
        fn default() -> Self {
            Self {
                list_logs_res: Ok(Vec::new()),
                last_stream_log: Mutex::new(None),
                capture_calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl TransferService for MockServices {
        fn upload_file_smart(
            &self,
            _s: Option<&str>,
            _l: &Path,
            _r: &str,
            _ui: &mut dyn TerminalUi,
        ) -> AppResult<()> {
            Ok(())
        }
        fn pack_and_upload_zip(
            &self,
            _s: &str,
            _l: &Path,
            _r: &str,
            _ui: &mut dyn TerminalUi,
        ) -> AppResult<()> {
            Ok(())
        }
    }
    impl SyncService for MockServices {
        fn rsync_sync_folder(
            &self,
            _s: &str,
            _l: &Path,
            _r: &str,
            _ui: &mut dyn TerminalUi,
        ) -> AppResult<()> {
            Ok(())
        }
        fn auto_sync_watcher(
            &self,
            _s: &str,
            _l: &Path,
            _r: &str,
            _ui: &mut dyn TerminalUi,
        ) -> AppResult<()> {
            Ok(())
        }
    }
    impl LogStreamService for MockServices {
        fn list_remote_logs(&self, _s: &str) -> AppResult<Vec<String>> {
            self.list_logs_res.clone()
        }
        fn stream_remote_log(
            &self,
            _s: &str,
            remote_log: &str,
            _l: Option<&Path>,
            _t: usize,
            _ui: &mut dyn TerminalUi,
        ) -> AppResult<()> {
            *self.last_stream_log.lock().unwrap() = Some(remote_log.to_string());
            Ok(())
        }
    }
    impl RemoteFileBrowser for MockServices {
        fn list_entries(&self, _s: &str, _d: &str) -> AppResult<Vec<RemoteEntry>> {
            Ok(Vec::new())
        }
        fn preview_file(&self, _s: &str, _f: &str, _l: usize) -> AppResult<String> {
            Ok(String::new())
        }
    }
    impl CommandRunner for MockServices {
        fn run_capture(&self, p: &str, a: &[&str], s: Option<&str>) -> AppResult<CommandOutput> {
            self.capture_calls.lock().unwrap().push((
                p.to_string(),
                a.iter().map(|arg| (*arg).to_string()).collect(),
                s.map(ToString::to_string),
            ));
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn run_interactive(&self, _p: &str, _a: &[&str]) -> AppResult<i32> {
            Ok(0)
        }
        fn run_streaming(&self, _p: &str, _a: &[&str], _s: Option<&str>) -> AppResult<i32> {
            Ok(0)
        }
        fn normalize_local_path(&self, raw: &str) -> String {
            raw.trim().to_string()
        }
    }

    struct MockUi {
        lines: RefCell<VecDeque<ReadOutcome>>,
        confirms: RefCell<VecDeque<Option<bool>>>,
        selections: RefCell<VecDeque<MenuSelection>>,
        printed: RefCell<Vec<String>>,
        prompts: RefCell<Vec<String>>,
    }

    impl MockUi {
        fn new(lines: Vec<&str>, confirms: Vec<Option<bool>>) -> Self {
            Self::with_selections(lines, confirms, Vec::new())
        }

        fn with_selections(
            lines: Vec<&str>,
            confirms: Vec<Option<bool>>,
            selections: Vec<MenuSelection>,
        ) -> Self {
            Self {
                lines: RefCell::new(
                    lines
                        .into_iter()
                        .map(|s| ReadOutcome::Line(s.to_string()))
                        .collect(),
                ),
                confirms: RefCell::new(confirms.into()),
                selections: RefCell::new(selections.into()),
                printed: RefCell::new(Vec::new()),
                prompts: RefCell::new(Vec::new()),
            }
        }
    }

    impl TerminalUi for MockUi {
        fn clear_screen(&mut self) {}
        fn draw_box_header(&mut self, _title: &str) {}
        fn draw_inner_divider(&mut self) {}
        fn draw_menu_separator(&mut self, _status: Option<&StatusBanner>) {}
        fn show_loading(&mut self, _message: &str) {}
        fn clear_loading(&mut self) {}
        fn println(&mut self, text: &str) {
            self.printed.borrow_mut().push(text.to_string());
        }
        fn eprintln(&mut self, _text: &str) {}
        fn read_line(&mut self, prompt: &str, _path_completion: bool) -> ReadOutcome {
            self.prompts.borrow_mut().push(prompt.to_string());
            self.lines
                .borrow_mut()
                .pop_front()
                .unwrap_or(ReadOutcome::Eof)
        }
        fn select_menu(&mut self, _spec: &MenuSpec) -> MenuSelection {
            self.selections
                .borrow_mut()
                .pop_front()
                .unwrap_or(MenuSelection::Back)
        }
        fn confirm(&mut self, _prompt: &str, _default: bool) -> Option<bool> {
            self.confirms.borrow_mut().pop_front().unwrap_or(None)
        }
        fn wait_for_key(&mut self, _hint: &str) {}
    }

    fn test_session() -> SessionInfo {
        SessionInfo {
            name: "s1".to_string(),
            accelerator: "T4".to_string(),
            machine_shape: "STANDARD".to_string(),
            endpoint: "ep".to_string(),
        }
    }

    #[test]
    fn prompt_sync_paths_remembers_and_reuses_previous_dirs_on_enter() {
        let dir = tempfile::tempdir().unwrap();
        let dir_str = dir.path().to_string_lossy().into_owned();
        let canonical_dir = std::fs::canonicalize(dir.path()).unwrap();

        let gw = MockGateway::default();
        let svc = MockServices::default();
        let mut ws = WorkspaceMenu::new(test_session(), &gw, &svc, &svc, &svc, &svc, &svc);

        let mut ui = MockUi::new(vec![&dir_str, "/content/custom_dest", "", ""], vec![]);

        let first = ws
            .prompt_sync_paths(&mut ui, "Local source directory", "Sync cancelled")
            .expect("first sync paths");
        assert_eq!(
            first,
            (canonical_dir.clone(), "/content/custom_dest".to_string())
        );

        let second = ws
            .prompt_sync_paths(&mut ui, "Local source directory", "Sync cancelled")
            .expect("reused sync paths");
        assert_eq!(second, (canonical_dir, "/content/custom_dest".to_string()));

        let prompts = ui.prompts.borrow();
        assert!(prompts[2].contains(&format!("default: {}", first.0.display())));
        assert!(prompts[3].contains("default: /content/custom_dest"));
    }

    #[test]
    fn handle_stream_log_prints_yellow_warning_on_scan_error() {
        let gw = MockGateway::default();
        let svc = MockServices {
            list_logs_res: Err(AppError::Gateway("ssh timeout".to_string())),
            ..Default::default()
        };
        let ws = WorkspaceMenu::new(test_session(), &gw, &svc, &svc, &svc, &svc, &svc);
        let mut ui = MockUi::new(vec!["/content/custom.log", ""], vec![]);

        let banner = ws.handle_stream_log(&mut ui);
        assert_eq!(banner.level, StatusLevel::Ok);
        assert_eq!(
            svc.last_stream_log.lock().unwrap().as_deref(),
            Some("/content/custom.log")
        );
        let printed = ui.printed.borrow().join("\n");
        assert!(printed.contains("Could not scan remote logs: ssh timeout"));
    }

    #[test]
    fn concrete_errors_and_stopped_flag_are_surfaced() {
        let gw = MockGateway {
            exec_res: Ok(42),
            restart_res: Err(AppError::Gateway("kernel unreachable".to_string())),
            stop_res: Err(AppError::Gateway("api 503".to_string())),
            ..Default::default()
        };
        let svc = MockServices::default();
        let mut ws = WorkspaceMenu::new(test_session(), &gw, &svc, &svc, &svc, &svc, &svc);
        let mut ui = MockUi::with_selections(
            vec!["echo hi"],
            vec![Some(true), Some(true)],
            vec![MenuSelection::Shortcut('e')],
        );

        let exec_banner = ws.handle_exec(&mut ui);
        assert_eq!(exec_banner.level, StatusLevel::Err);
        assert!(exec_banner.message.contains("exit code 42"));

        let restart_banner = ws.handle_restart_kernel(&mut ui);
        assert_eq!(restart_banner.level, StatusLevel::Err);
        assert!(restart_banner.message.contains("kernel unreachable"));

        let (stopped, stop_banner) = ws.handle_stop(&mut ui);
        assert!(!stopped);
        assert!(!ws.session_was_stopped());
        assert_eq!(stop_banner.level, StatusLevel::Err);
        assert!(stop_banner.message.contains("api 503"));

        let gw_ok = MockGateway::default();
        let mut ws_ok = WorkspaceMenu::new(test_session(), &gw_ok, &svc, &svc, &svc, &svc, &svc);
        let mut ui_ok = MockUi::new(vec![], vec![Some(true)]);
        let (stopped_ok, _) = ws_ok.handle_stop(&mut ui_ok);
        assert!(stopped_ok);
        assert!(ws_ok.session_was_stopped());
    }

    #[test]
    fn handle_open_url_opens_browser_and_copies_when_url_present() {
        let gw = MockGateway {
            url_res: Ok(CommandOutput {
                status_code: 0,
                stdout: "https://colab.research.google.com/drive/xyz123\n".to_string(),
                stderr: String::new(),
            }),
            ..Default::default()
        };
        let svc = MockServices::default();
        let ws = WorkspaceMenu::new(test_session(), &gw, &svc, &svc, &svc, &svc, &svc);
        let mut ui = MockUi::new(vec![], vec![]);

        let banner = ws.handle_open_url(&mut ui);
        assert_eq!(banner.level, StatusLevel::Ok);

        let calls = svc.capture_calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0].2.as_deref(),
            Some("https://colab.research.google.com/drive/xyz123")
        );
        assert!(calls[1]
            .1
            .iter()
            .any(|arg| arg == "https://colab.research.google.com/drive/xyz123"));
    }

    #[test]
    fn handle_open_ide_with_launches_selected_ide_and_defaults_remote_dir() {
        let gw = MockGateway::default();
        let svc = MockServices::default();
        let ws = WorkspaceMenu::new(test_session(), &gw, &svc, &svc, &svc, &svc, &svc);

        struct IdeMockUi {
            inner: MockUi,
            selection: MenuSelection,
        }
        impl TerminalUi for IdeMockUi {
            fn clear_screen(&mut self) {}
            fn draw_box_header(&mut self, _t: &str) {}
            fn draw_inner_divider(&mut self) {}
            fn draw_menu_separator(&mut self, _s: Option<&StatusBanner>) {}
            fn show_loading(&mut self, _m: &str) {}
            fn clear_loading(&mut self) {}
            fn println(&mut self, t: &str) {
                self.inner.println(t);
            }
            fn eprintln(&mut self, _t: &str) {}
            fn read_line(&mut self, p: &str, c: bool) -> ReadOutcome {
                self.inner.read_line(p, c)
            }
            fn select_menu(&mut self, _spec: &MenuSpec) -> MenuSelection {
                self.selection
            }
            fn confirm(&mut self, p: &str, d: bool) -> Option<bool> {
                self.inner.confirm(p, d)
            }
            fn wait_for_key(&mut self, _h: &str) {}
        }

        // Index 0 = group header, Index 1 = first detected IDE
        let tmp_home = tempfile::tempdir().unwrap();
        let mut ui = IdeMockUi {
            inner: MockUi::new(vec![""], vec![]),
            selection: MenuSelection::Selected(1),
        };
        let detected = vec![(IdeKind::Cursor, "/usr/bin/cursor".to_string())];
        let banner = ws.handle_open_ide_with(&mut ui, &detected, Some(tmp_home.path()));
        assert_eq!(banner.level, StatusLevel::Ok);

        let ssh_cfg = std::fs::read_to_string(tmp_home.path().join(".ssh").join("config")).unwrap();
        assert!(ssh_cfg.contains("Host colab-s1"));

        let calls = svc.capture_calls.lock().unwrap();
        let ide_call = calls
            .iter()
            .find(|(prog, _, _)| prog == "/usr/bin/cursor")
            .expect("expected cursor launch");
        assert_eq!(
            ide_call.1,
            vec!["--remote", "ssh-remote+colab-s1", "/content"]
        );
    }

    #[test]
    fn handle_gpu_snapshot_renders_formatted_gpu_and_ram_info() {
        struct SnapshotRunner;
        impl CommandRunner for SnapshotRunner {
            fn run_capture(
                &self,
                _p: &str,
                _a: &[&str],
                _s: Option<&str>,
            ) -> AppResult<CommandOutput> {
                Ok(CommandOutput {
                    status_code: 0,
                    stdout: "COLAB_MENU_SNAPSHOT:{\"gpus\":[{\"name\":\"NVIDIA L4\",\"util_pct\":80,\"mem_used_mb\":12000,\"mem_total_mb\":24000,\"temp_c\":71}],\"ram_used_mb\":8192,\"ram_total_mb\":53248,\"disk_used_gb\":20.0,\"disk_total_gb\":120.0,\"disk_free_gb\":100.0,\"python_procs\":[]}\n".to_string(),
                    stderr: String::new(),
                })
            }
            fn run_interactive(&self, _p: &str, _a: &[&str]) -> AppResult<i32> {
                Ok(0)
            }
            fn run_streaming(&self, _p: &str, _a: &[&str], _s: Option<&str>) -> AppResult<i32> {
                Ok(0)
            }
            fn normalize_local_path(&self, raw: &str) -> String {
                raw.to_string()
            }
        }

        let gw = MockGateway::default();
        let svc = MockServices::default();
        let runner = SnapshotRunner;
        let ws = WorkspaceMenu::new(test_session(), &gw, &svc, &svc, &svc, &svc, &runner);
        let mut ui = MockUi::new(vec![], vec![]);

        let banner = ws.handle_gpu_snapshot(&mut ui);
        assert_eq!(banner.level, StatusLevel::Ok);
        let printed = ui.printed.borrow().join("\n");
        assert!(printed.contains("NVIDIA L4"));
        assert!(printed.contains("12000 / 24000 MB"));
        assert!(printed.contains("100.0 GB free on /content"));
    }

    #[test]
    fn handle_exec_with_runs_builtin_saves_custom_and_deletes_snippet() {
        let tmp = tempfile::tempdir().unwrap();
        let state_path = tmp.path().join("state.json");

        let gw = MockGateway::default();
        let svc = MockServices::default();
        let ws = WorkspaceMenu::new(test_session(), &gw, &svc, &svc, &svc, &svc, &svc);

        // 1) Run first built-in snippet (index 1, after group header 0)
        let mut ui_builtin =
            MockUi::with_selections(vec![], vec![], vec![MenuSelection::Selected(1)]);
        let b1 = ws.handle_exec_with(&mut ui_builtin, Some(&state_path));
        assert_eq!(b1.level, StatusLevel::Ok);
        assert_eq!(gw.exec_cmds.lock().unwrap()[0], "!nvidia-smi");

        // 2) Run custom command and save as snippet
        let mut ui_save = MockUi::with_selections(
            vec!["!ls -la /content", "List Content"],
            vec![Some(true)],
            vec![MenuSelection::Shortcut('e')],
        );
        let b2 = ws.handle_exec_with(&mut ui_save, Some(&state_path));
        assert_eq!(b2.level, StatusLevel::Ok);
        let saved = AppState::load_from(&state_path);
        assert_eq!(saved.custom_snippets.len(), 1);
        assert_eq!(saved.custom_snippets[0].label, "List Content");

        // 3) Delete saved snippet
        let mut ui_del = MockUi::with_selections(
            vec![],
            vec![],
            vec![MenuSelection::Shortcut('d'), MenuSelection::Selected(0)],
        );
        let b3 = ws.handle_exec_with(&mut ui_del, Some(&state_path));
        assert_eq!(b3.level, StatusLevel::Ok);
        assert!(AppState::load_from(&state_path).custom_snippets.is_empty());
    }
}
