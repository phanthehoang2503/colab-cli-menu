use crate::domain::{
    AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, SessionInfo, StatusBanner,
};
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
        let mut last_selected: Option<usize> = None;
        let mut need_refresh = true;
        let mut sessions: Vec<SessionInfo> = Vec::new();
        let mut status_pill: Option<String> = None;

        loop {
            if need_refresh {
                ui.clear_screen();
                ui.show_loading("Syncing sessions list...");
                let sessions_res = self.gateway.get_active_sessions();
                ui.clear_loading();

                match sessions_res {
                    Ok(list) => {
                        if list.is_empty() && last_status.is_none() {
                            last_status = Some(StatusBanner::warn("No active sessions found."));
                        }
                        status_pill = Some(format!("● {} active", list.len()));
                        sessions = list;
                    }
                    Err(err) => {
                        sessions.clear();
                        status_pill = None;
                        last_status =
                            Some(StatusBanner::err(format!("Failed to sync sessions: {err}")));
                    }
                }
                need_refresh = false;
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
                .initial_selection(last_selected)
                .items(items);
            if let Some(ref pill) = status_pill {
                spec = spec.status_pill(pill.clone());
            }

            match ui.select_menu(&spec) {
                MenuSelection::Selected(idx) => {
                    last_selected = Some(idx);
                    match actions.get(idx).and_then(|a| a.as_ref()) {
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
                            let nav = ws.run(ui)?;
                            if ws.session_was_stopped() {
                                need_refresh = true;
                            }
                            match nav {
                                MenuNav::MainMenu => return Ok(MenuNav::MainMenu),
                                MenuNav::Exit => return Ok(MenuNav::Exit),
                                _ => {}
                            }
                        }
                        Some(SessionMenuAction::NewSession) => {
                            need_refresh = true;
                            if let Some(nav) = self.open_new_session(ui, &mut last_status)? {
                                return Ok(nav);
                            }
                        }
                        Some(SessionMenuAction::Refresh) => {
                            need_refresh = true;
                            last_status = None;
                        }
                        Some(SessionMenuAction::MainMenu) => return Ok(MenuNav::MainMenu),
                        Some(SessionMenuAction::Back) => return Ok(MenuNav::Back),
                        None => {}
                    }
                }
                MenuSelection::Shortcut('n' | 'N') => {
                    need_refresh = true;
                    if let Some(nav) = self.open_new_session(ui, &mut last_status)? {
                        return Ok(nav);
                    }
                }
                MenuSelection::Shortcut('r' | 'R') => {
                    need_refresh = true;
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::SessionsMenu;
    use crate::domain::{
        AppResult, CommandOutput, MenuNav, MenuSelection, MenuSpec, NewSessionConfig, ReadOutcome,
        RemoteEntry, SessionInfo, StatusBanner, TokenInfo,
    };
    use crate::ports::{
        ColabGateway, CommandRunner, LogStreamService, MenuScreen, RemoteFileBrowser, SyncService,
        TerminalUi, TransferService,
    };

    struct MockGateway {
        sessions: Vec<SessionInfo>,
        get_sessions_calls: AtomicUsize,
        stop_result: i32,
    }

    impl MockGateway {
        fn new(sessions: Vec<SessionInfo>) -> Self {
            Self {
                sessions,
                get_sessions_calls: AtomicUsize::new(0),
                stop_result: 0,
            }
        }
    }

    impl ColabGateway for MockGateway {
        fn colab_bin(&self) -> &str {
            "colab"
        }
        fn get_active_sessions(&self) -> AppResult<Vec<SessionInfo>> {
            self.get_sessions_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.sessions.clone())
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
        fn new_session(&self, _config: &NewSessionConfig) -> AppResult<i32> {
            Ok(0)
        }
        fn stop_session(&self, _session: &str) -> AppResult<i32> {
            Ok(self.stop_result)
        }
        fn restart_kernel(&self, _session: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn status(&self, _session: &str) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn url(&self, _session: &str) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn exec(&self, _session: Option<&str>, _code: &str, _t: Option<u64>) -> AppResult<i32> {
            Ok(0)
        }
        fn ls(&self, _session: &str, _remote_path: &str) -> AppResult<CommandOutput> {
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

    struct NoopServices;
    impl TransferService for NoopServices {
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
    impl SyncService for NoopServices {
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
    impl LogStreamService for NoopServices {
        fn list_remote_logs(&self, _s: &str) -> AppResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn stream_remote_log(
            &self,
            _s: &str,
            _r: &str,
            _l: Option<&Path>,
            _t: usize,
            _ui: &mut dyn TerminalUi,
        ) -> AppResult<()> {
            Ok(())
        }
    }
    impl RemoteFileBrowser for NoopServices {
        fn list_entries(&self, _s: &str, _d: &str) -> AppResult<Vec<RemoteEntry>> {
            Ok(Vec::new())
        }
        fn preview_file(&self, _s: &str, _f: &str, _l: usize) -> AppResult<String> {
            Ok(String::new())
        }
    }
    impl CommandRunner for NoopServices {
        fn run_capture(&self, _p: &str, _a: &[&str], _s: Option<&str>) -> AppResult<CommandOutput> {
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
        selections: RefCell<VecDeque<MenuSelection>>,
        confirms: RefCell<VecDeque<Option<bool>>>,
        seen_initial_selections: RefCell<Vec<Option<usize>>>,
    }

    impl MockUi {
        fn new(selections: Vec<MenuSelection>, confirms: Vec<Option<bool>>) -> Self {
            Self {
                selections: RefCell::new(selections.into()),
                confirms: RefCell::new(confirms.into()),
                seen_initial_selections: RefCell::new(Vec::new()),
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
        fn println(&mut self, _text: &str) {}
        fn eprintln(&mut self, _text: &str) {}
        fn read_line(&mut self, _prompt: &str, _path_completion: bool) -> ReadOutcome {
            ReadOutcome::Eof
        }
        fn select_menu(&mut self, spec: &MenuSpec) -> MenuSelection {
            if spec.title.starts_with("SESSIONS") {
                self.seen_initial_selections
                    .borrow_mut()
                    .push(spec.initial_selection);
            }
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

    fn sample_session() -> SessionInfo {
        SessionInfo {
            name: "sess1".to_string(),
            accelerator: "T4".to_string(),
            machine_shape: "STANDARD".to_string(),
            endpoint: "ep1".to_string(),
        }
    }

    #[test]
    fn sessions_menu_skips_refresh_on_cancel_invalid_key_and_normal_back() {
        let gw = MockGateway::new(vec![sample_session()]);
        let svc = NoopServices;
        let mut menu = SessionsMenu::new(&gw, &svc, &svc, &svc, &svc, &svc);

        // Item 1 = OpenSession(0) (index 0 is GroupHeader), then Back from workspace,
        // then Interrupted, Shortcut('z'), Refresh('r'), Back.
        let mut ui = MockUi::new(
            vec![
                MenuSelection::Selected(1),   // open workspace
                MenuSelection::Back,          // normal back from workspace
                MenuSelection::Interrupted,   // cancel in sessions
                MenuSelection::Shortcut('z'), // invalid key in sessions
                MenuSelection::Shortcut('r'), // explicit refresh
                MenuSelection::Back,          // exit sessions
            ],
            vec![],
        );

        let nav = menu.run(&mut ui).unwrap();
        assert_eq!(nav, MenuNav::Back);
        // 1 initial load + 1 explicit 'r' refresh = 2 calls (NOT 5)
        assert_eq!(gw.get_sessions_calls.load(Ordering::SeqCst), 2);
        // Initial selection preserved after opening session at idx 1
        assert_eq!(
            *ui.seen_initial_selections.borrow(),
            vec![None, Some(1), Some(1), Some(1), Some(1)]
        );
    }

    #[test]
    fn sessions_menu_refreshes_when_workspace_stops_session() {
        let gw = MockGateway::new(vec![sample_session()]);
        let svc = NoopServices;
        let mut menu = SessionsMenu::new(&gw, &svc, &svc, &svc, &svc, &svc);

        // In WorkspaceMenu, StopSession is at index 12 (shortcut 'x').
        let mut ui = MockUi::new(
            vec![
                MenuSelection::Selected(1),   // open workspace
                MenuSelection::Shortcut('x'), // StopSession in workspace? Wait: 'x' is item shortcut, in MockUi we can pass Selected(12)
                MenuSelection::Back,          // exit sessions
            ],
            vec![Some(true)], // confirm stop
        );
        // Replace second selection with Selected(12) = StopSession in WorkspaceMenu
        ui.selections.borrow_mut().clear();
        ui.selections.borrow_mut().extend([
            MenuSelection::Selected(1),
            MenuSelection::Selected(12),
            MenuSelection::Back,
        ]);

        let nav = menu.run(&mut ui).unwrap();
        assert_eq!(nav, MenuNav::Back);
        // 1 initial load + 1 refresh after session was stopped = 2
        assert_eq!(gw.get_sessions_calls.load(Ordering::SeqCst), 2);
    }
}
