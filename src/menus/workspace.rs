use std::path::{Path, PathBuf};

use crate::domain::{
    AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, SessionInfo, StatusBanner,
};
use crate::menus::files::FilesMenu;
use crate::menus::{prompt_input, PromptValue};
use crate::ports::{
    ColabGateway, CommandRunner, LogStreamService, MenuScreen, RemoteFileBrowser, SyncService,
    TerminalUi, TransferService,
};
use crate::ui::colors::{BOLD, CYAN, GREEN, MAGENTA, RED, RESET, YELLOW};

enum WorkspaceAction {
    Rsync,
    AutoSync,
    ZipUpload,
    Files,
    MountDrive,
    Ssh,
    Repl,
    OpenUrl,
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

pub struct WorkspaceMenu<'a> {
    session: SessionInfo,
    gateway: &'a dyn ColabGateway,
    transfer: &'a dyn TransferService,
    sync: &'a dyn SyncService,
    log_stream: &'a dyn LogStreamService,
    remote_fs: &'a dyn RemoteFileBrowser,
    runner: &'a dyn CommandRunner,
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
        Self {
            session,
            gateway,
            transfer,
            sync,
            log_stream,
            remote_fs,
            runner,
        }
    }

    fn prompt_sync_paths(
        &self,
        ui: &mut dyn TerminalUi,
        src_prompt: &str,
        cancel_msg: &str,
    ) -> Result<(PathBuf, String), StatusBanner> {
        let raw_src = match prompt_input(ui, src_prompt, true, true) {
            PromptValue::Value(v) => v,
            PromptValue::Cancelled | PromptValue::Eof => {
                return Err(StatusBanner::warn(cancel_msg));
            }
        };

        let mut src_dir = self.runner.normalize_local_path(&raw_src);
        if src_dir.is_empty() {
            src_dir = ".".to_string();
        }

        let src_path = Path::new(&src_dir);
        if !src_path.is_dir() {
            ui.println(&format!(
                "\n{RED}Directory '{src_dir}' does not exist!{RESET}"
            ));
            return Err(StatusBanner::err("Directory does not exist"));
        }

        let abs_src = std::fs::canonicalize(src_path).unwrap_or_else(|_| src_path.to_path_buf());
        let folder_name = abs_src
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("workspace");
        let default_rdest = format!("/content/{folder_name}");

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

        Ok((abs_src, rdest))
    }

    fn handle_rsync(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println(&format!("\n{CYAN}{BOLD}=== RSYNC CODE SYNC ==={RESET}\n"));
        let (abs_src, rdest) = match self.prompt_sync_paths(
            ui,
            "Local source directory [default: ., q: cancel]: ",
            "Sync cancelled",
        ) {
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

    fn handle_auto_sync(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println(&format!(
            "\n{CYAN}{BOLD}=== AUTO-SYNC ON FILE SAVE ==={RESET}\n"
        ));
        let (abs_src, rdest) = match self.prompt_sync_paths(
            ui,
            "Directory to watch [default: ., q: cancel]: ",
            "Auto-sync cancelled",
        ) {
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

    fn handle_zip_upload(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println(&format!(
            "\n{CYAN}{BOLD}=== PACK ZIP & UPLOAD TO COLAB ==={RESET}\n"
        ));
        let (abs_src, rdest) = match self.prompt_sync_paths(
            ui,
            "Local source directory [default: ., q: cancel]: ",
            "Zip upload cancelled",
        ) {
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
        ui.println("");
        let cmd = match prompt_input(ui, "Command or code to execute [q: cancel]: ", false, true) {
            PromptValue::Value(v) if !v.is_empty() => v,
            _ => return StatusBanner::warn("Execution cancelled"),
        };

        let banner = match self.gateway.exec(Some(&self.session.name), &cmd, None) {
            Ok(0) => StatusBanner::ok("Execution complete"),
            _ => StatusBanner::err("Execution failed"),
        };
        ui.wait_for_key("Press any key to go back...");
        banner
    }

    fn pick_remote_log(&self, ui: &mut dyn TerminalUi, detected: &[String]) -> Option<String> {
        if detected.is_empty() {
            return match prompt_input(
                ui,
                "Log file path on Colab [default: /content/train.log, q: cancel]: ",
                false,
                true,
            ) {
                PromptValue::Value(v) if v.is_empty() => Some("/content/train.log".to_string()),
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
                    let default_log = detected[0].as_str();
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
                let default_log = detected[0].as_str();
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
        let detected = self
            .log_stream
            .list_remote_logs(&self.session.name)
            .unwrap_or_default();
        ui.clear_loading();

        let remote_log = match self.pick_remote_log(ui, &detected) {
            Some(path) => path,
            None => return StatusBanner::warn("Log stream cancelled"),
        };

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
                    _ => StatusBanner::err("Failed to restart Kernel"),
                }
            }
            _ => StatusBanner::warn("Kernel restart cancelled"),
        }
    }

    fn handle_stop(&self, ui: &mut dyn TerminalUi) -> (bool, StatusBanner) {
        ui.println("");
        match ui.confirm(
            &format!("Confirm stopping session '{}'?", self.session.name),
            false,
        ) {
            Some(true) => match self.gateway.stop_session(&self.session.name) {
                Ok(0) => (
                    true,
                    StatusBanner::ok(format!("Stopped session {}", self.session.name)),
                ),
                _ => (
                    false,
                    StatusBanner::err(format!("Failed to stop session {}", self.session.name)),
                ),
            },
            _ => (false, StatusBanner::warn("Session stop cancelled")),
        }
    }
}

impl MenuScreen for WorkspaceMenu<'_> {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let mut last_status: Option<StatusBanner> = None;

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

            push_item(MenuItem::separator(), None);
            push_item(
                MenuItem::with_shortcut('m', "↩  Main Menu"),
                Some(WorkspaceAction::MainMenu),
            );
            push_item(
                MenuItem::with_shortcut('q', "↩  Back to Sessions"),
                Some(WorkspaceAction::Back),
            );

            let spec = MenuSpec::new(format!("WORKSPACE: {}", self.session.name))
                .breadcrumb(format!("Main › Sessions › {}", self.session.name))
                .status_pill(format!(
                    "● {} · {}",
                    self.session.accelerator, self.session.machine_shape
                ))
                .banner(last_status.take())
                .columns(2)
                .items(items);

            let action = match ui.select_menu(&spec) {
                MenuSelection::Selected(idx) => match actions.get(idx).and_then(|a| a.as_ref()) {
                    Some(act) => act,
                    None => continue,
                },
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
                WorkspaceAction::OpenUrl => {
                    ui.println("");
                    ui.show_loading("Fetching session URL...");
                    let res = self.gateway.url(&self.session.name);
                    ui.clear_loading();
                    last_status = Some(match res {
                        Ok(out) => {
                            let text = out.combined_output();
                            if !text.is_empty() {
                                ui.println(&text);
                            }
                            if out.success() {
                                StatusBanner::ok("Browser URL fetched")
                            } else {
                                StatusBanner::err("Failed to get URL")
                            }
                        }
                        Err(e) => {
                            ui.eprintln(&format!("{RED}{e}{RESET}"));
                            StatusBanner::err("Failed to get URL")
                        }
                    });
                    ui.wait_for_key("Press any key to go back...");
                }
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
