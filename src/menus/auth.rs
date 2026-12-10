use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain::{
    AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, StatusBanner, TokenExpiryStatus,
    TokenInfo,
};
use crate::ports::{ColabGateway, MenuScreen, TerminalUi};
use crate::ui::colors::{CYAN, GREEN, RED, RESET, YELLOW};

enum AuthMenuAction {
    Login,
    DeleteToken,
    Back,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn expiry_warning_banner(token: &TokenInfo, now_secs: u64) -> Option<StatusBanner> {
    if !token.exists {
        return None;
    }
    match token.expiry_status(now_secs) {
        TokenExpiryStatus::Expired => Some(StatusBanner::warn(
            "Saved login token has expired; please sign in again.",
        )),
        TokenExpiryStatus::ExpiringSoon => Some(StatusBanner::warn(
            "Saved login token is expiring within 24 hours.",
        )),
        TokenExpiryStatus::Valid | TokenExpiryStatus::Unknown => None,
    }
}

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
        let mut last_selected: Option<usize> = None;

        loop {
            if need_refresh {
                ui.show_loading("Checking token...");
                token = self.gateway.fetch_token_info().unwrap_or_default();
                ui.clear_loading();
                need_refresh = false;
            }

            let banner = last_status
                .take()
                .or_else(|| expiry_warning_banner(&token, now_unix_secs()));

            let mut items = Vec::new();
            let mut actions: Vec<Option<AuthMenuAction>> = Vec::new();

            items.push(
                MenuItem::with_shortcut('1', "Sign in to Google account")
                    .description("Start Google Colab authentication flow"),
            );
            actions.push(Some(AuthMenuAction::Login));

            items.push(
                MenuItem::with_shortcut('2', "Delete login token")
                    .description("Remove saved token from this machine")
                    .disabled(!token.exists),
            );
            actions.push(Some(AuthMenuAction::DeleteToken));

            items.push(MenuItem::separator());
            actions.push(None);

            items.push(MenuItem::with_shortcut('q', "↩  Back").description("Return to Main Menu"));
            actions.push(Some(AuthMenuAction::Back));

            let spec = MenuSpec::new("AUTH & TOKEN MANAGER")
                .breadcrumb("Main › Auth")
                .status_pill(Self::format_status_pill(&token))
                .banner(banner)
                .initial_selection(last_selected)
                .items(items)
                .footer_hint("↑↓ Move · Enter Select · 1-2 Shortcuts · r Refresh · q/Esc Back");

            match ui.select_menu(&spec) {
                MenuSelection::Selected(idx) => {
                    last_selected = Some(idx);
                    match actions.get(idx).and_then(|a| a.as_ref()) {
                        Some(AuthMenuAction::Login) => {
                            let (refresh, banner) = self.handle_login(ui, &token);
                            need_refresh = refresh;
                            last_status = Some(banner);
                        }
                        Some(AuthMenuAction::DeleteToken) => {
                            let (refresh, banner) = self.handle_delete(ui, &token);
                            need_refresh = refresh;
                            last_status = Some(banner);
                        }
                        Some(AuthMenuAction::Back) => return Ok(MenuNav::Back),
                        None => {}
                    }
                }
                MenuSelection::Back
                | MenuSelection::Eof
                | MenuSelection::Shortcut('m')
                | MenuSelection::Shortcut('M') => return Ok(MenuNav::Back),
                MenuSelection::Interrupted => {
                    last_status = Some(StatusBanner::warn("Press q or Esc to go back"));
                }
                MenuSelection::Shortcut('r') | MenuSelection::Shortcut('R') => {
                    need_refresh = true;
                }
                MenuSelection::Shortcut(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::expiry_warning_banner;
    use crate::domain::{StatusLevel, TokenInfo};

    #[test]
    fn expiry_warning_banner_warns_only_for_existing_expired_or_expiring_soon_tokens() {
        let missing = TokenInfo {
            exists: false,
            account: None,
            expiry: Some("2020-01-01T00:00:00Z".to_string()),
        };
        assert_eq!(expiry_warning_banner(&missing, 1_800_000_000), None);

        let expired = TokenInfo {
            exists: true,
            account: Some("a@b.com".to_string()),
            expiry: Some("2020-01-01T00:00:00Z".to_string()),
        };
        let b1 = expiry_warning_banner(&expired, 1_800_000_000).expect("expired banner");
        assert_eq!(b1.level, StatusLevel::Warn);
        assert!(b1.message.contains("expired"));

        let soon = TokenInfo {
            exists: true,
            account: Some("a@b.com".to_string()),
            expiry: Some("1970-01-01T12:00:00Z".to_string()),
        };
        let b2 = expiry_warning_banner(&soon, 0).expect("expiring soon banner");
        assert_eq!(b2.level, StatusLevel::Warn);
        assert!(b2.message.contains("24 hours"));

        let valid = TokenInfo {
            exists: true,
            account: Some("a@b.com".to_string()),
            expiry: Some("1970-01-03T00:00:00Z".to_string()),
        };
        assert_eq!(expiry_warning_banner(&valid, 0), None);
    }
}
