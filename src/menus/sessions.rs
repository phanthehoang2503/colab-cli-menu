use crate::domain::{AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, StatusBanner};
use crate::menus::new_session::NewSessionMenu;
use crate::menus::workspace::WorkspaceMenu;
use crate::ports::{
    ColabGateway, CommandRunner, LogStreamService, MenuScreen, RemoteFileBrowser, SyncService,
    TerminalUi, TransferService,
};

enum SessionMenuAction {
    OpenSession(usize),
    NewSession,
    Refresh,
    MainMenu,
    Back,
}

pub struct SessionsMenu<'a> {
    gateway: &'a dyn ColabGateway,
    transfer: &'a dyn TransferService,
    sync: &'a dyn SyncService,
    log_stream: &'a dyn LogStreamService,
    remote_fs: &'a dyn RemoteFileBrowser,
    runner: &'a dyn CommandRunner,
}

impl<'a> SessionsMenu<'a> {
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

    fn open_new_session(
        &self,
        ui: &mut dyn TerminalUi,
        last_status: &mut Option<StatusBanner>,
    ) -> AppResult<Option<MenuNav>> {
        let mut new_menu = NewSessionMenu::new(
            self.gateway,
            self.transfer,
            self.sync,
            self.log_stream,
            self.remote_fs,
            self.runner,
        );
        let nav = new_menu.run(ui)?;
        *last_status = new_menu.take_last_status();
        match nav {
            MenuNav::MainMenu | MenuNav::Exit => Ok(Some(nav)),
            _ => Ok(None),
        }
    }
}

impl MenuScreen for SessionsMenu<'_> {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let mut last_status: Option<StatusBanner> = None;

        loop {
            ui.clear_screen();
            ui.show_loading("Syncing sessions list...");
            let sessions_res = self.gateway.get_active_sessions();
            ui.clear_loading();

            let mut sessions = Vec::new();
            let mut status_pill = None;

            match sessions_res {
                Ok(list) => {
                    if list.is_empty() && last_status.is_none() {
                        last_status = Some(StatusBanner::warn("No active sessions found."));
                    }
                    status_pill = Some(format!("● {} active", list.len()));
                    sessions = list;
                }
                Err(err) => {
                    last_status =
                        Some(StatusBanner::err(format!("Failed to sync sessions: {err}")));
                }
            }

            let mut items = Vec::new();
            let mut actions: Vec<Option<SessionMenuAction>> = Vec::new();

            if !sessions.is_empty() {
                items.push(MenuItem::group("Running Sessions"));
                actions.push(None);
                for (i, s) in sessions.iter().enumerate() {
                    let mut item = MenuItem::new(format!("● {}", s.name))
                        .description(format!("{} · {}", s.accelerator, s.machine_shape));
                    if let Some(ch) = char::from_digit((i + 1) as u32, 10) {
                        if i < 9 {
                            item = item.shortcut(ch);
                        }
                    }
                    items.push(item);
                    actions.push(Some(SessionMenuAction::OpenSession(i)));
                }
                items.push(MenuItem::separator());
                actions.push(None);
            }

            items.push(MenuItem::with_shortcut('n', "New session"));
            actions.push(Some(SessionMenuAction::NewSession));

            items.push(MenuItem::with_shortcut('r', "Refresh list"));
            actions.push(Some(SessionMenuAction::Refresh));

            items.push(MenuItem::with_shortcut('m', "Main menu"));
            actions.push(Some(SessionMenuAction::MainMenu));

            items.push(MenuItem::with_shortcut('q', "Back"));
            actions.push(Some(SessionMenuAction::Back));

            let mut spec = MenuSpec::new("SESSIONS & INTERACTIVE WORKSPACES")
                .breadcrumb("Main › Sessions")
                .banner(last_status.take())
                .items(items);
            if let Some(pill) = status_pill {
                spec = spec.status_pill(pill);
            }

            match ui.select_menu(&spec) {
                MenuSelection::Selected(idx) => match actions.get(idx).and_then(|a| a.as_ref()) {
                    Some(SessionMenuAction::OpenSession(s_idx)) => {
                        let selected = sessions[*s_idx].clone();
                        let mut ws = WorkspaceMenu::new(
                            selected,
                            self.gateway,
                            self.transfer,
                            self.sync,
                            self.log_stream,
                            self.remote_fs,
                            self.runner,
                        );
                        match ws.run(ui)? {
                            MenuNav::MainMenu => return Ok(MenuNav::MainMenu),
                            MenuNav::Exit => return Ok(MenuNav::Exit),
                            _ => {}
                        }
                    }
                    Some(SessionMenuAction::NewSession) => {
                        if let Some(nav) = self.open_new_session(ui, &mut last_status)? {
                            return Ok(nav);
                        }
                    }
                    Some(SessionMenuAction::Refresh) => {
                        last_status = None;
                    }
                    Some(SessionMenuAction::MainMenu) => return Ok(MenuNav::MainMenu),
                    Some(SessionMenuAction::Back) => return Ok(MenuNav::Back),
                    None => {}
                },
                MenuSelection::Shortcut('n' | 'N') => {
                    if let Some(nav) = self.open_new_session(ui, &mut last_status)? {
                        return Ok(nav);
                    }
                }
                MenuSelection::Shortcut('r' | 'R') => {
                    last_status = None;
                }
                MenuSelection::Shortcut('m' | 'M') => return Ok(MenuNav::MainMenu),
                MenuSelection::Back | MenuSelection::Eof => return Ok(MenuNav::Back),
                MenuSelection::Interrupted => {
                    last_status = Some(StatusBanner::warn("Cancelled"));
                }
                MenuSelection::Shortcut(_) => {
                    last_status = Some(StatusBanner::err("Invalid selection"));
                }
            }
        }
    }
}
