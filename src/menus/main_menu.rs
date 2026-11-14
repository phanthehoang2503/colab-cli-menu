use crate::domain::{AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, StatusBanner};
use crate::menus::auth::AuthMenu;
use crate::menus::new_session::NewSessionMenu;
use crate::menus::sessions::SessionsMenu;
use crate::ports::{
    ColabGateway, CommandRunner, LogStreamService, MenuScreen, RemoteFileBrowser, SyncService,
    TerminalUi, TransferService,
};
use crate::ui::colors::{GREEN, RED, RESET};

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
}

impl MenuScreen for MainMenu<'_> {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let mut last_status: Option<StatusBanner> = None;

        loop {
            let spec = MenuSpec::new("GOOGLE COLAB CLI - INTERACTIVE MANAGER")
                .breadcrumb("Main")
                .status_pill(format!("colab: {}", self.gateway.colab_bin()))
                .banner(last_status.take())
                .items(vec![
                    MenuItem::with_shortcut('1', "Sessions List")
                        .description("View, connect, manage files and logs of active sessions"),
                    MenuItem::with_shortcut('2', "New Session")
                        .description("Create a new CPU / GPU / TPU runtime"),
                    MenuItem::with_shortcut('3', "Compute Units")
                        .description("Check Compute Units balance and usage"),
                    MenuItem::with_shortcut('4', "Auth & Token Manager")
                        .description("Sign in to Google account or delete saved token"),
                    MenuItem::separator(),
                    MenuItem::with_shortcut('q', "Exit").description("Close the program"),
                ])
                .footer_hint("↑↓ Move · Enter Select · 1-4 Shortcuts · q/Esc Exit");

            match ui.select_menu(&spec) {
                MenuSelection::Selected(0) => {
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
                MenuSelection::Selected(1) => {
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
                MenuSelection::Selected(2) => {
                    last_status = Some(self.handle_usage(ui));
                }
                MenuSelection::Selected(3) => {
                    let mut auth = AuthMenu::new(self.gateway);
                    if auth.run(ui)? == MenuNav::Exit {
                        return Ok(MenuNav::Exit);
                    }
                }
                MenuSelection::Selected(5) | MenuSelection::Back | MenuSelection::Eof => {
                    ui.println(&format!("\n{GREEN}Goodbye!{RESET}"));
                    return Ok(MenuNav::Exit);
                }
                MenuSelection::Interrupted => {
                    last_status = Some(StatusBanner::warn("Press q or Esc to exit"));
                }
                MenuSelection::Shortcut('c') | MenuSelection::Shortcut('C') => {
                    last_status = None;
                }
                MenuSelection::Selected(_) | MenuSelection::Shortcut(_) => {}
            }
        }
    }
}
