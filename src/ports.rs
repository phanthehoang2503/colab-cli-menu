use std::path::Path;

use crate::domain::{
    AppResult, CommandOutput, MenuNav, MenuSelection, MenuSpec, NewSessionConfig, ReadOutcome,
    RemoteEntry, SessionInfo, StatusBanner, TokenInfo,
};

pub trait CommandRunner: Send + Sync {
    fn run_capture(
        &self,
        program: &str,
        args: &[&str],
        stdin_data: Option<&str>,
    ) -> AppResult<CommandOutput>;

    fn run_interactive(&self, program: &str, args: &[&str]) -> AppResult<i32>;

    fn run_streaming(
        &self,
        program: &str,
        args: &[&str],
        stdin_data: Option<&str>,
    ) -> AppResult<i32>;

    fn normalize_local_path(&self, raw: &str) -> String;
}

pub trait ColabGateway: Send + Sync {
    fn colab_bin(&self) -> &str;
    fn get_active_sessions(&self) -> AppResult<Vec<SessionInfo>>;
    fn fetch_token_info(&self) -> AppResult<TokenInfo>;
    fn delete_saved_token(&self) -> AppResult<()>;
    fn list_sessions_interactive(&self) -> AppResult<i32>;
    fn new_session(&self, config: &NewSessionConfig) -> AppResult<i32>;
    fn stop_session(&self, session: &str) -> AppResult<i32>;
    fn restart_kernel(&self, session: &str) -> AppResult<i32>;
    fn status(&self, session: &str) -> AppResult<CommandOutput>;
    fn url(&self, session: &str) -> AppResult<CommandOutput>;
    fn exec(&self, session: Option<&str>, code: &str, timeout_secs: Option<u64>) -> AppResult<i32>;
    fn ls(&self, session: &str, remote_path: &str) -> AppResult<CommandOutput>;
    fn upload(
        &self,
        session: Option<&str>,
        local_path: &Path,
        remote_dest: &str,
        quiet: bool,
    ) -> AppResult<i32>;
    fn download(&self, session: &str, remote_path: &str, local_dest: &Path) -> AppResult<i32>;
    fn rm(&self, session: &str, remote_path: &str) -> AppResult<i32>;
    fn drivemount(&self, session: &str, mount_path: &str) -> AppResult<i32>;
    fn ssh(&self, session: &str) -> AppResult<i32>;
    fn repl(&self, session: &str) -> AppResult<i32>;
    fn usage(&self) -> AppResult<CommandOutput>;
}

pub trait TransferService {
    fn upload_file_smart(
        &self,
        session: Option<&str>,
        local_file: &Path,
        remote_dest: &str,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()>;

    fn pack_and_upload_zip(
        &self,
        session: &str,
        local_dir: &Path,
        remote_dest: &str,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()>;
}

pub trait SyncService {
    fn rsync_sync_folder(
        &self,
        session: &str,
        local_dir: &Path,
        remote_dest: &str,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()>;

    fn auto_sync_watcher(
        &self,
        session: &str,
        local_dir: &Path,
        remote_dest: &str,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()>;
}

pub trait LogStreamService {
    fn list_remote_logs(&self, session: &str) -> AppResult<Vec<String>>;

    fn stream_remote_log(
        &self,
        session: &str,
        remote_log: &str,
        local_save_path: Option<&Path>,
        tail_lines: usize,
        ui: &mut dyn TerminalUi,
    ) -> AppResult<()>;
}

pub trait RemoteFileBrowser {
    fn list_entries(&self, session: &str, remote_dir: &str) -> AppResult<Vec<RemoteEntry>>;
    fn preview_file(&self, session: &str, remote_file: &str, lines: usize) -> AppResult<String>;
}

pub trait TerminalUi {
    fn clear_screen(&mut self);
    fn draw_box_header(&mut self, title: &str);
    fn draw_inner_divider(&mut self);
    fn draw_menu_separator(&mut self, status: Option<&StatusBanner>);
    fn show_loading(&mut self, message: &str);
    fn clear_loading(&mut self);
    fn println(&mut self, text: &str);
    fn eprintln(&mut self, text: &str);
    fn read_line(&mut self, prompt: &str, path_completion: bool) -> ReadOutcome;
    fn select_menu(&mut self, spec: &MenuSpec) -> MenuSelection;
    fn confirm(&mut self, prompt: &str, default: bool) -> Option<bool>;
    fn wait_for_key(&mut self, hint: &str);
    fn view_pager(&mut self, title: &str, subtitle: &str, content: &str) {
        self.println(&format!("── {title} ({subtitle}) ──\n"));
        self.println(content);
        self.wait_for_key("Press any key to go back...");
    }
}

pub trait MenuScreen {
    fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav>;
}
