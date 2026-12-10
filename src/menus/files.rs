use std::path::Path;

use crate::domain::{
    AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, RemoteEntry, StatusBanner,
};
use crate::infra::state::AppState;
use crate::menus::{prompt_input, PromptValue};
use crate::ports::{
    ColabGateway, CommandRunner, MenuScreen, RemoteFileBrowser, TerminalUi, TransferService,
};
use crate::ui::colors::{BOLD, CYAN, GRAY, RED, RESET};

const PREVIEW_LINES: usize = 40;

enum FilesAction {
    ParentDir,
    OpenDir(String),
    OpenFile(RemoteEntry),
    Upload,
    GoToPath,
    Refresh,
    MainMenu,
    Back,
}

pub struct FilesMenu<'a> {
    session: String,
    gateway: &'a dyn ColabGateway,
    transfer: &'a dyn TransferService,
    remote_fs: &'a dyn RemoteFileBrowser,
    runner: &'a dyn CommandRunner,
}

impl<'a> FilesMenu<'a> {
    pub fn new(
        session: impl Into<String>,
        gateway: &'a dyn ColabGateway,
        transfer: &'a dyn TransferService,
        remote_fs: &'a dyn RemoteFileBrowser,
        runner: &'a dyn CommandRunner,
    ) -> Self {
        Self {
            session: session.into(),
            gateway,
            transfer,
            remote_fs,
            runner,
        }
    }

    fn join_remote_path(base: &str, name: &str) -> String {
        let trimmed_name = name.trim_start_matches('/');
        if base == "/" {
            format!("/{trimmed_name}")
        } else {
            format!("{}/{}", base.trim_end_matches('/'), trimmed_name)
        }
    }

    fn parent_remote_path(path: &str) -> String {
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "/" {
            return "/".to_string();
        }
        match trimmed.rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(idx) => trimmed[..idx].to_string(),
        }
    }

    fn normalize_remote_target(cwd: &str, input: &str) -> String {
        let trimmed = input.trim();
        let raw = if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            Self::join_remote_path(cwd, trimmed)
        };
        if raw.len() > 1 {
            raw.trim_end_matches('/').to_string()
        } else {
            raw
        }
    }

    fn handle_upload_into(&self, ui: &mut dyn TerminalUi, cwd: &str) -> (StatusBanner, bool) {
        ui.println("");
        let raw_lfile = match prompt_input(ui, "Local file path [q: cancel]: ", true, true) {
            PromptValue::Value(v) => v,
            PromptValue::Cancelled | PromptValue::Eof => {
                return (StatusBanner::warn("Upload cancelled"), false);
            }
        };

        let lfile = self.runner.normalize_local_path(&raw_lfile);
        if lfile.is_empty() || lfile.eq_ignore_ascii_case("q") {
            return (StatusBanner::warn("Upload cancelled"), false);
        }

        let local_path = Path::new(&lfile);
        if !local_path.is_file() {
            ui.println(&format!("\n{RED}File not found: '{lfile}'{RESET}"));
            return (StatusBanner::err("File not found"), false);
        }

        let fname = match local_path.file_name().and_then(|n| n.to_str()) {
            Some(name) if !name.is_empty() => name,
            _ => return (StatusBanner::err("Invalid file name"), false),
        };
        let rdest = Self::join_remote_path(cwd, fname);

        match self
            .transfer
            .upload_file_smart(Some(&self.session), local_path, &rdest, ui)
        {
            Ok(()) => (StatusBanner::ok(format!("Upload complete: {rdest}")), true),
            Err(e) => (StatusBanner::err(format!("Upload failed: {e}")), false),
        }
    }

    fn handle_download_file(&self, ui: &mut dyn TerminalUi, remote_file: &str) -> StatusBanner {
        ui.println("");
        let raw_ldest = match prompt_input(
            ui,
            "Local destination path [default: ., q: cancel]: ",
            true,
            true,
        ) {
            PromptValue::Value(v) => v,
            PromptValue::Cancelled | PromptValue::Eof => {
                return StatusBanner::warn("Download cancelled");
            }
        };

        let mut ldest = self.runner.normalize_local_path(&raw_ldest);
        if ldest.is_empty() {
            ldest = ".".to_string();
        }

        if Path::new(&ldest).is_dir() {
            if let Some(fname) = Path::new(remote_file).file_name().and_then(|n| n.to_str()) {
                ldest = format!("{}/{}", ldest.trim_end_matches('/'), fname);
            }
        }

        ui.println(&format!(
            "\n{CYAN}Downloading:{RESET} '{remote_file}' -> '{ldest}'..."
        ));
        match self
            .gateway
            .download(&self.session, remote_file, Path::new(&ldest))
        {
            Ok(0) => StatusBanner::ok(format!("Download complete: {ldest}")),
            Ok(code) => StatusBanner::err(format!("Download failed (exit code {code})")),
            Err(e) => StatusBanner::err(format!("Download failed: {e}")),
        }
    }

    fn handle_preview_file(&self, ui: &mut dyn TerminalUi, remote_file: &str) -> StatusBanner {
        ui.clear_screen();
        ui.show_loading("Reading file...");
        let res = self
            .remote_fs
            .preview_file(&self.session, remote_file, PREVIEW_LINES);
        ui.clear_loading();

        let banner = match res {
            Ok(content) => {
                ui.println(&format!(
                    "{CYAN}{BOLD}── Preview: {remote_file} ──{RESET}\n"
                ));
                if content.trim().is_empty() {
                    ui.println(&format!("{GRAY}File is empty.{RESET}"));
                } else {
                    ui.println(content.trim_end());
                }
                StatusBanner::ok(format!("Previewed {remote_file}"))
            }
            Err(e) => {
                ui.eprintln(&format!("{RED}{e}{RESET}"));
                StatusBanner::err("Failed to read file")
            }
        };
        ui.wait_for_key("Press any key to go back...");
        banner
    }

    fn handle_delete_file(
        &self,
        ui: &mut dyn TerminalUi,
        remote_file: &str,
    ) -> (StatusBanner, bool) {
        ui.println("");
        match ui.confirm(&format!("Confirm deleting '{remote_file}'?"), false) {
            Some(true) => match self.gateway.rm(&self.session, remote_file) {
                Ok(0) => (StatusBanner::ok(format!("Deleted: {remote_file}")), true),
                Ok(code) => (
                    StatusBanner::err(format!("Failed to delete file (exit code {code})")),
                    false,
                ),
                Err(e) => (
                    StatusBanner::err(format!("Failed to delete file: {e}")),
                    false,
                ),
            },
            _ => (StatusBanner::warn("Deletion cancelled"), false),
        }
    }

    fn handle_file_action(
        &self,
        ui: &mut dyn TerminalUi,
        cwd: &str,
        entry: &RemoteEntry,
    ) -> (StatusBanner, bool) {
        let remote_file = Self::join_remote_path(cwd, &entry.name);
        let spec = MenuSpec::new(format!("FILE: {}", entry.name))
            .breadcrumb(format!("Main › Workspace › Files: {cwd} › {}", entry.name))
            .status_pill(entry.size_display.clone())
            .items(vec![
                MenuItem::with_shortcut('v', "Quick preview")
                    .description(format!("View first {PREVIEW_LINES} lines")),
                MenuItem::with_shortcut('d', "Download").description("Download to local directory"),
                MenuItem::with_shortcut('x', "Delete file")
                    .description("Permanently delete on Colab"),
                MenuItem::separator(),
                MenuItem::with_shortcut('q', "Cancel"),
            ]);

        match ui.select_menu(&spec) {
            MenuSelection::Selected(0) | MenuSelection::Shortcut('v' | 'V') => {
                (self.handle_preview_file(ui, &remote_file), false)
            }
            MenuSelection::Selected(1) | MenuSelection::Shortcut('d' | 'D') => {
                (self.handle_download_file(ui, &remote_file), false)
            }
            MenuSelection::Selected(2) | MenuSelection::Shortcut('x' | 'X') => {
                self.handle_delete_file(ui, &remote_file)
            }
            MenuSelection::Selected(4)
            | MenuSelection::Back
            | MenuSelection::Eof
            | MenuSelection::Interrupted => (StatusBanner::warn("Cancelled"), false),
            _ => (StatusBanner::err("Invalid action"), false),
        }
    }
}

impl MenuScreen for FilesMenu<'_> {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let mut last_status: Option<StatusBanner> = None;
        let mut last_selected: Option<usize> = None;
        let mut cwd = AppState::load_default()
            .get_files_cwd(&self.session)
            .map(ToString::to_string)
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| "/content".to_string());
        let mut cached_entries: Option<Vec<RemoteEntry>> = None;
        let mut load_error: Option<String> = None;

        loop {
            ui.clear_screen();

            if cached_entries.is_none() {
                ui.show_loading("Loading file list...");
                match self.remote_fs.list_entries(&self.session, &cwd) {
                    Ok(list) => {
                        cached_entries = Some(list);
                        load_error = None;
                    }
                    Err(err) => {
                        cached_entries = Some(Vec::new());
                        load_error = Some(err.to_string());
                    }
                }
                ui.clear_loading();
            }

            if let Some(ref err) = load_error {
                if last_status.is_none() {
                    last_status = Some(StatusBanner::err(format!(
                        "Failed to load directory: {err}"
                    )));
                }
            } else if cached_entries.as_deref().unwrap_or(&[]).is_empty() && last_status.is_none() {
                last_status = Some(StatusBanner::warn("Directory is empty."));
            }

            let entries = cached_entries.as_deref().unwrap_or(&[]);

            let mut items = Vec::new();
            let mut actions: Vec<Option<FilesAction>> = Vec::new();

            if cwd != "/" {
                items.push(MenuItem::new("../").description("Parent directory"));
                actions.push(Some(FilesAction::ParentDir));
            }

            for entry in entries {
                if entry.is_dir {
                    items.push(MenuItem::new(format!("{}/", entry.name)).description("Directory"));
                    actions.push(Some(FilesAction::OpenDir(entry.name.clone())));
                } else {
                    items.push(
                        MenuItem::new(entry.name.clone()).description(entry.size_display.clone()),
                    );
                    actions.push(Some(FilesAction::OpenFile(entry.clone())));
                }
            }

            items.push(MenuItem::separator());
            actions.push(None);

            items.push(MenuItem::with_shortcut('u', "Upload file here"));
            actions.push(Some(FilesAction::Upload));

            items.push(MenuItem::with_shortcut('g', "Go to path"));
            actions.push(Some(FilesAction::GoToPath));

            items.push(MenuItem::with_shortcut('r', "Refresh"));
            actions.push(Some(FilesAction::Refresh));

            items.push(MenuItem::with_shortcut('m', "Main menu"));
            actions.push(Some(FilesAction::MainMenu));

            items.push(MenuItem::with_shortcut('q', "Back"));
            actions.push(Some(FilesAction::Back));

            let spec = MenuSpec::new(format!("FILE MANAGER: {}", self.session))
                .breadcrumb(format!("Main › Workspace › Files: {cwd}"))
                .status_pill(format!("{} items", entries.len()))
                .banner(last_status.take())
                .initial_selection(last_selected)
                .items(items);

            match ui.select_menu(&spec) {
                MenuSelection::Selected(idx) => {
                    last_selected = Some(idx);
                    match actions.get(idx).and_then(|a| a.as_ref()) {
                        Some(FilesAction::ParentDir) => {
                            let parent = Self::parent_remote_path(&cwd);
                            if parent != cwd {
                                cwd = parent;
                                let mut state = AppState::load_default();
                                state.set_files_cwd(&self.session, &cwd);
                                state.save_default();
                                last_selected = None;
                                cached_entries = None;
                                load_error = None;
                                last_status = None;
                            }
                        }
                        Some(FilesAction::OpenDir(name)) => {
                            cwd = Self::join_remote_path(&cwd, name);
                            let mut state = AppState::load_default();
                            state.set_files_cwd(&self.session, &cwd);
                            state.save_default();
                            last_selected = None;
                            cached_entries = None;
                            load_error = None;
                            last_status = None;
                        }
                        Some(FilesAction::OpenFile(entry)) => {
                            let (banner, mutated) = self.handle_file_action(ui, &cwd, entry);
                            if mutated {
                                cached_entries = None;
                                load_error = None;
                            }
                            last_status = Some(banner);
                        }
                        Some(FilesAction::Upload) => {
                            let (banner, mutated) = self.handle_upload_into(ui, &cwd);
                            if mutated {
                                cached_entries = None;
                                load_error = None;
                            }
                            last_status = Some(banner);
                        }
                        Some(FilesAction::GoToPath) => {
                            ui.println("");
                            match prompt_input(ui, "Go to path [q: cancel]: ", false, true) {
                                PromptValue::Value(v) if !v.is_empty() => {
                                    let next_cwd = Self::normalize_remote_target(&cwd, &v);
                                    if next_cwd != cwd {
                                        last_selected = None;
                                    }
                                    cwd = next_cwd;
                                    let mut state = AppState::load_default();
                                    state.set_files_cwd(&self.session, &cwd);
                                    state.save_default();
                                    cached_entries = None;
                                    load_error = None;
                                    last_status = None;
                                }
                                _ => {
                                    last_status = Some(StatusBanner::warn("Cancelled"));
                                }
                            }
                        }
                        Some(FilesAction::Refresh) => {
                            cached_entries = None;
                            load_error = None;
                            last_status = None;
                        }
                        Some(FilesAction::MainMenu) => return Ok(MenuNav::MainMenu),
                        Some(FilesAction::Back) => return Ok(MenuNav::Back),
                        None => {}
                    }
                }
                MenuSelection::Shortcut('\x08') => {
                    let parent = Self::parent_remote_path(&cwd);
                    if parent == cwd {
                        last_status = Some(StatusBanner::warn("Already at root directory /"));
                    } else {
                        cwd = parent;
                        let mut state = AppState::load_default();
                        state.set_files_cwd(&self.session, &cwd);
                        state.save_default();
                        last_selected = None;
                        cached_entries = None;
                        load_error = None;
                        last_status = None;
                    }
                }
                MenuSelection::Shortcut('u' | 'U') => {
                    let (banner, mutated) = self.handle_upload_into(ui, &cwd);
                    if mutated {
                        cached_entries = None;
                        load_error = None;
                    }
                    last_status = Some(banner);
                }
                MenuSelection::Shortcut('g' | 'G') => {
                    ui.println("");
                    match prompt_input(ui, "Go to path [q: cancel]: ", false, true) {
                        PromptValue::Value(v) if !v.is_empty() => {
                            let next_cwd = Self::normalize_remote_target(&cwd, &v);
                            if next_cwd != cwd {
                                last_selected = None;
                            }
                            cwd = next_cwd;
                            let mut state = AppState::load_default();
                            state.set_files_cwd(&self.session, &cwd);
                            state.save_default();
                            cached_entries = None;
                            load_error = None;
                            last_status = None;
                        }
                        _ => {
                            last_status = Some(StatusBanner::warn("Cancelled"));
                        }
                    }
                }
                MenuSelection::Shortcut('r' | 'R') => {
                    cached_entries = None;
                    load_error = None;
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

    use super::FilesMenu;
    use crate::domain::{
        AppError, AppResult, CommandOutput, MenuNav, MenuSelection, MenuSpec, NewSessionConfig,
        ReadOutcome, RemoteEntry, SessionInfo, StatusBanner, StatusLevel, TokenInfo,
    };
    use crate::ports::{
        ColabGateway, CommandRunner, MenuScreen, RemoteFileBrowser, TerminalUi, TransferService,
    };

    struct MockGateway {
        download_res: AppResult<i32>,
        rm_res: AppResult<i32>,
    }

    impl Default for MockGateway {
        fn default() -> Self {
            Self {
                download_res: Ok(0),
                rm_res: Ok(0),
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
            Ok(0)
        }
        fn restart_kernel(&self, _s: &str) -> AppResult<i32> {
            Ok(0)
        }
        fn status(&self, _s: &str) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn url(&self, _s: &str) -> AppResult<CommandOutput> {
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn exec(&self, _s: Option<&str>, _c: &str, _t: Option<u64>) -> AppResult<i32> {
            Ok(0)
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
            self.download_res.clone()
        }
        fn rm(&self, _s: &str, _r: &str) -> AppResult<i32> {
            self.rm_res.clone()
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

    struct MockServices {
        upload_res: AppResult<()>,
    }

    impl Default for MockServices {
        fn default() -> Self {
            Self { upload_res: Ok(()) }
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
            self.upload_res.clone()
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
    impl RemoteFileBrowser for MockServices {
        fn list_entries(&self, _s: &str, remote_dir: &str) -> AppResult<Vec<RemoteEntry>> {
            if remote_dir == "/content" {
                Ok(vec![
                    RemoteEntry {
                        name: "sub".to_string(),
                        is_dir: true,
                        size_display: "-".to_string(),
                    },
                    RemoteEntry {
                        name: "a.txt".to_string(),
                        is_dir: false,
                        size_display: "10 B".to_string(),
                    },
                ])
            } else {
                Ok(Vec::new())
            }
        }
        fn preview_file(&self, _s: &str, _f: &str, _l: usize) -> AppResult<String> {
            Ok("hello".to_string())
        }
    }
    impl CommandRunner for MockServices {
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
        lines: RefCell<VecDeque<ReadOutcome>>,
        confirms: RefCell<VecDeque<Option<bool>>>,
        seen_initial_selections: RefCell<Vec<Option<usize>>>,
    }

    impl MockUi {
        fn new(
            selections: Vec<MenuSelection>,
            lines: Vec<&str>,
            confirms: Vec<Option<bool>>,
        ) -> Self {
            Self {
                selections: RefCell::new(selections.into()),
                lines: RefCell::new(
                    lines
                        .into_iter()
                        .map(|s| ReadOutcome::Line(s.to_string()))
                        .collect(),
                ),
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
            self.lines
                .borrow_mut()
                .pop_front()
                .unwrap_or(ReadOutcome::Eof)
        }
        fn select_menu(&mut self, spec: &MenuSpec) -> MenuSelection {
            if spec.title.starts_with("FILE MANAGER:") {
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

    #[test]
    fn files_menu_preserves_selection_across_actions_and_resets_on_cwd_change() {
        let gw = MockGateway::default();
        let svc = MockServices::default();
        let mut menu = FilesMenu::new("s1", &gw, &svc, &svc, &svc);

        // /content items: 0: ../, 1: sub/, 2: a.txt, 3: sep, 4: Upload, 5: GoToPath, ...
        let mut ui = MockUi::new(
            vec![
                MenuSelection::Selected(2), // OpenFile("a.txt")
                MenuSelection::Selected(0), // Quick preview in FILE menu
                MenuSelection::Selected(1), // OpenDir("sub") -> cwd changes!
                MenuSelection::Back,        // Exit
            ],
            vec![],
            vec![],
        );

        let nav = menu.run(&mut ui).unwrap();
        assert_eq!(nav, MenuNav::Back);
        assert_eq!(
            *ui.seen_initial_selections.borrow(),
            vec![None, Some(2), None]
        );
    }

    #[test]
    fn files_menu_surfaces_actual_error_messages_on_failures() {
        let temp_file = tempfile::NamedTempFile::new().unwrap();
        let file_str = temp_file.path().to_string_lossy().into_owned();

        let gw = MockGateway {
            download_res: Err(AppError::Gateway("disk full".to_string())),
            rm_res: Ok(2),
        };
        let svc = MockServices {
            upload_res: Err(AppError::Gateway("429 rate limited".to_string())),
        };
        let menu = FilesMenu::new("s1", &gw, &svc, &svc, &svc);
        let mut ui = MockUi::new(vec![], vec![&file_str, "."], vec![Some(true)]);

        let (upload_banner, mutated) = menu.handle_upload_into(&mut ui, "/content");
        assert!(!mutated);
        assert_eq!(upload_banner.level, StatusLevel::Err);
        assert!(upload_banner.message.contains("429 rate limited"));

        let dl_banner = menu.handle_download_file(&mut ui, "/content/a.txt");
        assert_eq!(dl_banner.level, StatusLevel::Err);
        assert!(dl_banner.message.contains("disk full"));

        let (rm_banner, rm_mutated) = menu.handle_delete_file(&mut ui, "/content/a.txt");
        assert!(!rm_mutated);
        assert_eq!(rm_banner.level, StatusLevel::Err);
        assert!(rm_banner.message.contains("exit code 2"));
    }
}
