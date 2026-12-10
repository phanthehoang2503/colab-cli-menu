use crate::domain::{
    AppResult, HardwareChoice, MenuItem, MenuNav, MenuSelection, MenuSpec, NewSessionConfig,
    SessionInfo, StatusBanner,
};
use crate::infra::state::AppState;
use crate::menus::workspace::WorkspaceMenu;
use crate::menus::{colored_prompt, prompt_input, PromptValue};
use crate::ports::{
    ColabGateway, CommandRunner, LogStreamService, MenuScreen, RemoteFileBrowser, SyncService,
    TerminalUi, TransferService,
};
use crate::ui::colors::{BOLD, CYAN, GRAY, GREEN, RED, RESET, YELLOW};

pub struct NewSessionMenu<'a> {
    gateway: &'a dyn ColabGateway,
    transfer: &'a dyn TransferService,
    sync: &'a dyn SyncService,
    log_stream: &'a dyn LogStreamService,
    remote_fs: &'a dyn RemoteFileBrowser,
    runner: &'a dyn CommandRunner,
    last_status: Option<StatusBanner>,
}

impl<'a> NewSessionMenu<'a> {
    pub fn new(
        gateway: &'a dyn ColabGateway,
        transfer: &'a dyn TransferService,
        sync: &'a dyn SyncService,
        log_stream: &'a dyn LogStreamService,
        remote_fs: &'a dyn RemoteFileBrowser,
        runner: &'a dyn CommandRunner,
    ) -> Self {
        Self {
            gateway,
            transfer,
            sync,
            log_stream,
            remote_fs,
            runner,
            last_status: None,
        }
    }

    pub fn take_last_status(&mut self) -> Option<StatusBanner> {
        self.last_status.take()
    }

    fn pick_hardware(
        &self,
        ui: &mut dyn TerminalUi,
        session_name: Option<&str>,
    ) -> Option<HardwareChoice> {
        let name_pill = format!("Name: {}", session_name.unwrap_or("auto"));
        let spec = MenuSpec::new("SELECT HARDWARE · STEP 2/3")
            .breadcrumb("Main › New Session › Hardware")
            .status_pill(name_pill)
            .items(vec![
                MenuItem::with_shortcut('1', "CPU").description("Standard · Supports High-RAM"),
                MenuItem::with_shortcut('2', "GPU T4").description("NVIDIA T4 · Supports High-RAM"),
                MenuItem::with_shortcut('3', "GPU L4").description("NVIDIA L4"),
                MenuItem::with_shortcut('4', "GPU A100")
                    .description("NVIDIA A100 · Supports High-RAM"),
                MenuItem::with_shortcut('5', "GPU H100")
                    .description("NVIDIA H100 · Supports High-RAM"),
                MenuItem::with_shortcut('6', "TPU v5e1").description("Cloud TPU v5e1"),
                MenuItem::with_shortcut('7', "TPU v6e1").description("Cloud TPU v6e1"),
                MenuItem::separator(),
                MenuItem::with_shortcut('q', "↩  Cancel").description("Go back"),
            ])
            .footer_hint("↑↓ Move · Enter Select · 1-7 Shortcuts · q/Esc Cancel");

        match ui.select_menu(&spec) {
            MenuSelection::Selected(0) => Some(HardwareChoice::Cpu),
            MenuSelection::Selected(1) => Some(HardwareChoice::GpuT4),
            MenuSelection::Selected(2) => Some(HardwareChoice::GpuL4),
            MenuSelection::Selected(3) => Some(HardwareChoice::GpuA100),
            MenuSelection::Selected(4) => Some(HardwareChoice::GpuH100),
            MenuSelection::Selected(5) => Some(HardwareChoice::TpuV5e1),
            MenuSelection::Selected(6) => Some(HardwareChoice::TpuV6e1),
            _ => None,
        }
    }

    fn find_created_session(
        sessions: &[SessionInfo],
        requested_name: Option<&str>,
    ) -> Option<SessionInfo> {
        if let Some(name) = requested_name {
            if let Some(found) = sessions.iter().find(|s| s.name == name) {
                return Some(found.clone());
            }
        }
        if sessions.len() == 1 {
            return Some(sessions[0].clone());
        }
        None
    }
}

impl MenuScreen for NewSessionMenu<'_> {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let saved_preset = AppState::load_default().get_last_hardware();
        let mut quick_preset: Option<(HardwareChoice, bool)> = None;

        if let Some((hw, hm)) = saved_preset {
            let hw_desc = if hm {
                format!("{} · High-RAM", hw.label())
            } else {
                hw.label().to_string()
            };
            let spec = MenuSpec::new("NEW SESSION")
                .breadcrumb("Main › New Session")
                .status_pill(format!("Last: {hw_desc}"))
                .items(vec![
                    MenuItem::with_shortcut('f', format!("Quick Launch: {hw_desc}"))
                        .description("Reuse last hardware preset (skip wizard)"),
                    MenuItem::with_shortcut('n', "Custom configuration...")
                        .description("Choose session name, hardware, and High-RAM step-by-step"),
                    MenuItem::separator(),
                    MenuItem::with_shortcut('q', "↩  Cancel").description("Go back"),
                ])
                .footer_hint("↑↓ Move · Enter Select · f Quick Launch · n Custom · q/Esc Cancel");

            match ui.select_menu(&spec) {
                MenuSelection::Selected(0) | MenuSelection::Shortcut('f' | 'F') => {
                    quick_preset = Some((hw, hm));
                }
                MenuSelection::Selected(1) | MenuSelection::Shortcut('n' | 'N') => {}
                _ => {
                    self.last_status = Some(StatusBanner::warn("Session creation cancelled"));
                    return Ok(MenuNav::Back);
                }
            }
        }

        ui.clear_screen();
        ui.draw_box_header(if quick_preset.is_some() {
            "QUICK LAUNCH · SESSION NAME"
        } else {
            "NEW SESSION · STEP 1/3"
        });
        ui.println(&format!(
            "  {GRAY}Main › New Session › Session Name{RESET}\n"
        ));

        let name = match prompt_input(
            ui,
            &colored_prompt("Session name [Enter: auto, q: cancel]: "),
            false,
            true,
        ) {
            PromptValue::Value(v) if v.is_empty() => None,
            PromptValue::Value(v) => Some(v),
            PromptValue::Cancelled | PromptValue::Eof => {
                self.last_status = Some(StatusBanner::warn("Session creation cancelled"));
                return Ok(MenuNav::Back);
            }
        };

        let (hardware, high_mem) = if let Some((hw, hm)) = quick_preset {
            (hw, hm)
        } else {
            let hardware = match self.pick_hardware(ui, name.as_deref()) {
                Some(hw) => hw,
                None => {
                    self.last_status = Some(StatusBanner::warn("Session creation cancelled"));
                    return Ok(MenuNav::Back);
                }
            };

            let mut high_mem = false;
            if hardware.supports_high_mem() {
                ui.clear_screen();
                ui.draw_box_header("MEMORY CONFIGURATION · STEP 3/3");
                ui.println(&format!("  {GRAY}Main › New Session › High-RAM{RESET}\n"));
                ui.println(&format!(
                    "  {BOLD}Session name:{RESET} {}",
                    name.as_deref().unwrap_or("(auto)")
                ));
                ui.println(&format!(
                    "  {BOLD}Hardware:{RESET}     {}\n",
                    hardware.label()
                ));

                match ui.confirm("Enable High-RAM for this runtime?", false) {
                    Some(v) => high_mem = v,
                    None => {
                        self.last_status = Some(StatusBanner::warn("Session creation cancelled"));
                        return Ok(MenuNav::Back);
                    }
                }
            }
            (hardware, high_mem)
        };

        let config = NewSessionConfig {
            name: name.clone(),
            hardware,
            high_mem,
        };

        let mut cmd_desc = format!("{} new", self.gateway.colab_bin());
        if let Some(ref n) = config.name {
            cmd_desc.push_str(&format!(" -s {n}"));
        }
        for arg in config.hardware.cli_args() {
            cmd_desc.push(' ');
            cmd_desc.push_str(arg);
        }
        if config.high_mem {
            cmd_desc.push_str(" --high-mem");
        }

        ui.clear_screen();
        ui.draw_box_header("CONFIRM SESSION CREATION");
        ui.println(&format!("  {GRAY}Main › New Session › Confirm{RESET}\n"));
        ui.println(&format!(
            "  {BOLD}Session name:{RESET} {}",
            config.name.as_deref().unwrap_or("(auto)")
        ));
        ui.println(&format!(
            "  {BOLD}Hardware:{RESET}     {}",
            config.hardware.label()
        ));
        let high_mem_str = if !config.hardware.supports_high_mem() {
            format!("{GRAY}Not supported{RESET}")
        } else if config.high_mem {
            format!("{GREEN}Enabled (--high-mem){RESET}")
        } else {
            format!("{YELLOW}Disabled{RESET}")
        };
        ui.println(&format!("  {BOLD}High-RAM:{RESET}     {high_mem_str}"));
        ui.println(&format!(
            "  {BOLD}Command:{RESET}      {CYAN}{cmd_desc}{RESET}\n"
        ));

        match ui.confirm("Create session now?", true) {
            Some(true) => {}
            _ => {
                self.last_status = Some(StatusBanner::warn("Session creation cancelled"));
                return Ok(MenuNav::Back);
            }
        }

        ui.println(&format!("\n{CYAN}... Creating session:{RESET} {cmd_desc}"));

        match self.gateway.new_session(&config) {
            Ok(0) => {
                let mut state = AppState::load_default();
                state.set_last_hardware(config.hardware, config.high_mem);
                state.save_default();
                self.last_status = Some(StatusBanner::ok("New session created"));
                ui.show_loading("Opening workspace...");
                let sessions = self.gateway.get_active_sessions().unwrap_or_default();
                ui.clear_loading();

                if let Some(target) = Self::find_created_session(&sessions, name.as_deref()) {
                    let mut ws = WorkspaceMenu::new(
                        target,
                        self.gateway,
                        self.transfer,
                        self.sync,
                        self.log_stream,
                        self.remote_fs,
                        self.runner,
                    );
                    return ws.run(ui);
                }
                Ok(MenuNav::Back)
            }
            Ok(_) => {
                self.last_status = Some(StatusBanner::err("Failed to create session"));
                Ok(MenuNav::Back)
            }
            Err(e) => {
                ui.eprintln(&format!("{RED}{e}{RESET}"));
                self.last_status = Some(StatusBanner::err("Failed to create session"));
                Ok(MenuNav::Back)
            }
        }
    }
}
