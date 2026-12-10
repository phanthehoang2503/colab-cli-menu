use crate::domain::{AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, StatusBanner};
use crate::menus::auth::AuthMenu;
use crate::menus::new_session::NewSessionMenu;
use crate::menus::sessions::SessionsMenu;
use crate::ports::{
    ColabGateway, CommandRunner, LogStreamService, MenuScreen, RemoteFileBrowser, SyncService,
    TerminalUi, TransferService,
};
use crate::ui::colors::{GREEN, RED, RESET};

enum MainMenuAction {
    Sessions,
    NewSession,
    ComputeUnits,
    Auth,
    Doctor,
    Exit,
}

pub struct MainMenu<'a> {
    gateway: &'a dyn ColabGateway,
    transfer: &'a dyn TransferService,
    sync: &'a dyn SyncService,
    log_stream: &'a dyn LogStreamService,
    remote_fs: &'a dyn RemoteFileBrowser,
    runner: &'a dyn CommandRunner,
}

impl<'a> MainMenu<'a> {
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
        }
    }

    fn handle_usage(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.clear_screen();
        ui.draw_box_header("COMPUTE UNITS - GOOGLE COLAB");
        ui.println("");
        ui.show_loading("Loading Compute Units...");
        let res = self.gateway.usage();
        ui.clear_loading();

        let banner = match res {
            Ok(out) => {
                let text = out.combined_output();
                if !text.is_empty() {
                    ui.println(&text);
                } else {
                    ui.println("  (No data)");
                }
                if out.success() {
                    StatusBanner::ok("Compute Units loaded")
                } else {
                    StatusBanner::err("Failed to load Compute Units")
                }
            }
            Err(e) => {
                ui.eprintln(&format!("{RED}{e}{RESET}"));
                StatusBanner::err("Failed to load Compute Units")
            }
        };

        ui.wait_for_key("Press any key to go back...");
        banner
    }

    fn handle_doctor(&self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.clear_screen();
        ui.draw_box_header("ENVIRONMENT DOCTOR");
        ui.println("");
        ui.show_loading("Running environment checks...");
        let report = crate::doctor::run_doctor(self.gateway, self.runner);
        ui.clear_loading();

        ui.println(&crate::doctor::format_doctor_report(&report));
        ui.wait_for_key("Press any key to go back...");

        let (ok, warn, fail) = report.counts();
        if fail > 0 {
            StatusBanner::err(format!(
                "Doctor: {ok} ok, {warn} warning(s), {fail} failure(s)"
            ))
        } else if warn > 0 {
            StatusBanner::warn(format!("Doctor: {ok} ok, {warn} warning(s), 0 failure(s)"))
        } else {
            StatusBanner::ok(format!("Doctor: {ok} ok, 0 warning(s), 0 failure(s)"))
        }
    }
}

impl MenuScreen for MainMenu<'_> {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let mut last_status: Option<StatusBanner> = None;
        let mut last_selected: Option<usize> = None;

        loop {
            let mut items = Vec::new();
            let mut actions: Vec<Option<MainMenuAction>> = Vec::new();

            items.push(
                MenuItem::with_shortcut('1', "Sessions List")
                    .description("View, connect, manage files and logs of active sessions"),
            );
            actions.push(Some(MainMenuAction::Sessions));

            items.push(
                MenuItem::with_shortcut('2', "New Session")
                    .description("Create a new CPU / GPU / TPU runtime"),
            );
            actions.push(Some(MainMenuAction::NewSession));

            items.push(
                MenuItem::with_shortcut('3', "Compute Units")
                    .description("Check Compute Units balance and usage"),
            );
            actions.push(Some(MainMenuAction::ComputeUnits));

            items.push(
                MenuItem::with_shortcut('4', "Auth & Token Manager")
                    .description("Sign in to Google account or delete saved token"),
            );
            actions.push(Some(MainMenuAction::Auth));

            items.push(
                MenuItem::with_shortcut('d', "Environment Doctor")
                    .description("Check OS/WSL, Colab CLI, Python, auth token, SSH, and rsync"),
            );
            actions.push(Some(MainMenuAction::Doctor));

            items.push(MenuItem::separator());
            actions.push(None);

            items.push(MenuItem::with_shortcut('q', "Exit").description("Close the program"));
            actions.push(Some(MainMenuAction::Exit));

            let spec = MenuSpec::new("GOOGLE COLAB CLI - INTERACTIVE MANAGER")
                .breadcrumb("Main")
                .status_pill(format!("colab: {}", self.gateway.colab_bin()))
                .banner(last_status.take())
                .initial_selection(last_selected)
                .items(items)
                .footer_hint("↑↓ Move · Enter Select · 1-4 / d Shortcuts · q/Esc Exit");

            match ui.select_menu(&spec) {
                MenuSelection::Selected(idx) => {
                    last_selected = Some(idx);
                    match actions.get(idx).and_then(|a| a.as_ref()) {
                        Some(MainMenuAction::Sessions) => {
                            let mut sessions = SessionsMenu::new(
                                self.gateway,
                                self.transfer,
                                self.sync,
                                self.log_stream,
                                self.remote_fs,
                                self.runner,
                            );
                            if sessions.run(ui)? == MenuNav::Exit {
                                return Ok(MenuNav::Exit);
                            }
                        }
                        Some(MainMenuAction::NewSession) => {
                            let mut new_menu = NewSessionMenu::new(
                                self.gateway,
                                self.transfer,
                                self.sync,
                                self.log_stream,
                                self.remote_fs,
                                self.runner,
                            );
                            let nav = new_menu.run(ui)?;
                            last_status = new_menu.take_last_status();
                            if nav == MenuNav::Exit {
                                return Ok(MenuNav::Exit);
                            }
                        }
                        Some(MainMenuAction::ComputeUnits) => {
                            last_status = Some(self.handle_usage(ui));
                        }
                        Some(MainMenuAction::Auth) => {
                            let mut auth = AuthMenu::new(self.gateway);
                            if auth.run(ui)? == MenuNav::Exit {
                                return Ok(MenuNav::Exit);
                            }
                        }
                        Some(MainMenuAction::Doctor) => {
                            last_status = Some(self.handle_doctor(ui));
                        }
                        Some(MainMenuAction::Exit) => {
                            ui.println(&format!("\n{GREEN}Goodbye!{RESET}"));
                            return Ok(MenuNav::Exit);
                        }
                        None => {}
                    }
                }
                MenuSelection::Back | MenuSelection::Eof => {
                    ui.println(&format!("\n{GREEN}Goodbye!{RESET}"));
                    return Ok(MenuNav::Exit);
                }
                MenuSelection::Interrupted => {
                    last_status = Some(StatusBanner::warn("Press q or Esc to exit"));
                }
                MenuSelection::Shortcut('c') | MenuSelection::Shortcut('C') => {
                    last_status = None;
                }
                MenuSelection::Shortcut(_) => {}
            }
        }
    }
}
