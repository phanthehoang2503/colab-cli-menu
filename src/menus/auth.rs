use crate::domain::{
    AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, StatusBanner, TokenInfo,
};
use crate::ports::{ColabGateway, MenuScreen, TerminalUi};
use crate::ui::colors::{CYAN, GREEN, RED, RESET, YELLOW};

pub struct AuthMenu<'a> {
    gateway: &'a dyn ColabGateway,
}

impl<'a> AuthMenu<'a> {
    pub fn new(gateway: &'a dyn ColabGateway) -> Self {
        Self { gateway }
    }

    fn format_status_pill(token: &TokenInfo) -> String {
        if token.exists {
            let mut parts = vec!["● Logged in".to_string()];
            if let Some(acc) = token.account.as_deref().filter(|s| !s.is_empty()) {
                parts.push(acc.to_string());
            }
            if let Some(exp) = token.expiry.as_deref().filter(|s| !s.is_empty()) {
                parts.push(format!("Expires: {exp}"));
            }
            parts.join(" · ")
        } else {
            "○ Not logged in".to_string()
        }
    }

    fn handle_login(&self, ui: &mut dyn TerminalUi, token: &TokenInfo) -> (bool, StatusBanner) {
        if token.exists {
            ui.println(&format!(
                "\n{YELLOW}A token already exists on this machine.{RESET}"
            ));
            match ui.confirm("Delete the old token and sign in again?", false) {
                Some(true) => {
                    if let Err(e) = self.gateway.delete_saved_token() {
                        ui.eprintln(&format!("{RED}Failed to delete old token: {e}{RESET}"));
                        return (false, StatusBanner::err("Failed to delete old token"));
                    }
                }
                _ => {
                    return (false, StatusBanner::warn("Re-login cancelled"));
                }
            }
        }

        ui.clear_screen();
        ui.draw_box_header("GOOGLE COLAB AUTHENTICATION");
        ui.println(&format!("\n{CYAN}... Starting authentication...{RESET}\n"));
        match self.gateway.list_sessions_interactive() {
            Ok(_) => (true, StatusBanner::ok("Login status updated")),
            Err(e) => {
                ui.eprintln(&format!("{RED}Authentication error: {e}{RESET}"));
                (true, StatusBanner::err("Authentication error"))
            }
        }
    }

    fn handle_delete(&self, ui: &mut dyn TerminalUi, token: &TokenInfo) -> (bool, StatusBanner) {
        if !token.exists {
            return (false, StatusBanner::warn("No token found"));
        }

        ui.println("");
        match ui.confirm("Confirm deleting saved login token?", false) {
            Some(true) => match self.gateway.delete_saved_token() {
                Ok(()) => {
                    ui.println(&format!("\n{GREEN}✓ Token deleted successfully!{RESET}"));
                    (true, StatusBanner::ok("Token deleted"))
                }
                Err(e) => {
                    ui.eprintln(&format!("{RED}Failed to delete token: {e}{RESET}"));
                    (false, StatusBanner::err("Failed to delete token"))
                }
            },
            _ => (false, StatusBanner::warn("Token deletion cancelled")),
        }
    }
}

impl MenuScreen for AuthMenu<'_> {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let mut need_refresh = true;
        let mut token = TokenInfo::default();
        let mut last_status: Option<StatusBanner> = None;

        loop {
            if need_refresh {
                ui.show_loading("Checking token...");
                token = self.gateway.fetch_token_info().unwrap_or_default();
                ui.clear_loading();
                need_refresh = false;
            }

            let spec = MenuSpec::new("AUTH & TOKEN MANAGER")
                .breadcrumb("Main › Auth")
                .status_pill(Self::format_status_pill(&token))
                .banner(last_status.take())
                .items(vec![
                    MenuItem::with_shortcut('1', "Sign in to Google account")
                        .description("Start Google Colab authentication flow"),
                    MenuItem::with_shortcut('2', "Delete login token")
                        .description("Remove saved token from this machine")
                        .disabled(!token.exists),
                    MenuItem::separator(),
                    MenuItem::with_shortcut('q', "↩  Back").description("Return to Main Menu"),
                ])
                .footer_hint("↑↓ Move · Enter Select · 1-2 Shortcuts · r Refresh · q/Esc Back");

            match ui.select_menu(&spec) {
                MenuSelection::Selected(0) => {
                    let (refresh, banner) = self.handle_login(ui, &token);
                    need_refresh = refresh;
                    last_status = Some(banner);
                }
                MenuSelection::Selected(1) => {
                    let (refresh, banner) = self.handle_delete(ui, &token);
                    need_refresh = refresh;
                    last_status = Some(banner);
                }
                MenuSelection::Selected(3)
                | MenuSelection::Back
                | MenuSelection::Eof
                | MenuSelection::Shortcut('m')
                | MenuSelection::Shortcut('M') => return Ok(MenuNav::Back),
                MenuSelection::Interrupted => {
                    last_status = Some(StatusBanner::warn("Press q or Esc to go back"));
                }
                MenuSelection::Shortcut('r') | MenuSelection::Shortcut('R') => {
                    need_refresh = true;
                }
                MenuSelection::Selected(_) | MenuSelection::Shortcut(_) => {}
            }
        }
    }
}
