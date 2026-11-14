pub mod domain;
pub mod infra;
pub mod menus;
pub mod ports;
pub mod ui;

use std::sync::Arc;

use infra::{
    ColabCliGateway, DefaultLogStreamService, DefaultRemoteFileBrowser, DefaultSyncService,
    DefaultTransferService, ProcessRunner,
};
use menus::main_menu::MainMenu;
use ports::{
    ColabGateway, CommandRunner, LogStreamService, MenuScreen, RemoteFileBrowser, SyncService,
    TransferService,
};
use ui::AnsiTerminalUi;

#[allow(clippy::arc_with_non_send_sync)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "colab-menu {} — Interactive TUI wrapper for Google Colab CLI",
            env!("CARGO_PKG_VERSION")
        );
        println!("Usage: colab-menu");
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("colab-menu {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let runner: Arc<dyn CommandRunner> = Arc::new(ProcessRunner::new());
    let gateway: Arc<dyn ColabGateway> = Arc::new(ColabCliGateway::new(Arc::clone(&runner)));
    let transfer: Arc<dyn TransferService> =
        Arc::new(DefaultTransferService::new(Arc::clone(&gateway)));
    let sync: Arc<dyn SyncService> = Arc::new(DefaultSyncService::new(
        Arc::clone(&runner),
        Arc::clone(&gateway),
    ));
    let log_stream: Arc<dyn LogStreamService> = Arc::new(DefaultLogStreamService::new(
        Arc::clone(&runner),
        Arc::clone(&gateway),
    ));
    let remote_fs: Arc<dyn RemoteFileBrowser> = Arc::new(DefaultRemoteFileBrowser::new(
        Arc::clone(&runner),
        Arc::clone(&gateway),
    ));

    let mut ui = AnsiTerminalUi::new();
    let mut main_menu = MainMenu::new(
        gateway.as_ref(),
        transfer.as_ref(),
        sync.as_ref(),
        log_stream.as_ref(),
        remote_fs.as_ref(),
        runner.as_ref(),
    );

    if let Err(err) = main_menu.run(&mut ui) {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}
