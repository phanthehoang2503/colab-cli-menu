use crate::domain::{AppResult, MenuItem, MenuNav, MenuSelection, MenuSpec, StatusBanner};
use crate::infra::browser;
use crate::infra::tunnel::{TunnelForward, TunnelManager, TUNNEL_PRESETS};
use crate::menus::{prompt_input, PromptValue};
use crate::ports::{CommandRunner, TerminalUi};

enum TunnelMenuAction {
    ActiveForward(u16),
    TogglePreset(usize),
    AddCustom,
    OpenFirst,
    StopAll,
    Back,
}

enum ForwardItemAction {
    OpenBrowser,
    CopyUrl,
    Stop,
    Cancel,
}

pub fn parse_port(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    let port = trimmed
        .parse::<u16>()
        .map_err(|_| format!("Invalid port '{trimmed}' (expected 1..65535)"))?;
    if port == 0 {
        return Err("Port must be between 1 and 65535".to_string());
    }
    Ok(port)
}

pub struct TunnelsMenu<'a> {
    session: &'a str,
    manager: &'a mut TunnelManager,
    runner: &'a dyn CommandRunner,
}

impl<'a> TunnelsMenu<'a> {
    pub fn new(
        session: &'a str,
        manager: &'a mut TunnelManager,
        runner: &'a dyn CommandRunner,
    ) -> Self {
        Self {
            session,
            manager,
            runner,
        }
    }

    fn handle_active_forward_action(
        &mut self,
        ui: &mut dyn TerminalUi,
        fwd: &TunnelForward,
    ) -> StatusBanner {
        let url = fwd.local_url();
        let items = vec![
            MenuItem::with_shortcut('o', "Open in Browser").description(url.clone()),
            MenuItem::with_shortcut('y', "Copy URL to Clipboard"),
            MenuItem::with_shortcut('x', "Stop this forward"),
            MenuItem::separator(),
            MenuItem::with_shortcut('q', "Cancel"),
        ];
        let actions = [
            Some(ForwardItemAction::OpenBrowser),
            Some(ForwardItemAction::CopyUrl),
            Some(ForwardItemAction::Stop),
            None,
            Some(ForwardItemAction::Cancel),
        ];

        let spec = MenuSpec::new(format!("TUNNEL: {} ({})", fwd.label, fwd.local_port))
            .breadcrumb(format!("Workspace › Tunnels › {}", fwd.label))
            .status_pill(format!("{url} → :{}", fwd.remote_port))
            .items(items)
            .footer_hint("↑↓ Move · o Open · y Copy · x Stop · q/Esc Cancel");

        let chosen = match ui.select_menu(&spec) {
            MenuSelection::Selected(idx) => actions.get(idx).and_then(|a| a.as_ref()),
            MenuSelection::Shortcut('o' | 'O') => Some(&ForwardItemAction::OpenBrowser),
            MenuSelection::Shortcut('y' | 'Y') => Some(&ForwardItemAction::CopyUrl),
            MenuSelection::Shortcut('x' | 'X') => Some(&ForwardItemAction::Stop),
            _ => None,
        };

        match chosen {
            Some(ForwardItemAction::OpenBrowser) => {
                let _ = browser::copy_to_clipboard(self.runner, &url);
                match browser::open_url(self.runner, &url) {
                    Ok(()) => StatusBanner::ok(format!("Opened {url}")),
                    Err(e) => StatusBanner::warn(format!("Copied {url} (browser failed: {e})")),
                }
            }
            Some(ForwardItemAction::CopyUrl) => match browser::copy_to_clipboard(self.runner, &url)
            {
                Ok(()) => StatusBanner::ok(format!("Copied {url}")),
                Err(e) => StatusBanner::err(format!("Clipboard failed: {e}")),
            },
            Some(ForwardItemAction::Stop) => {
                match self
                    .manager
                    .remove_by_local_port(self.runner, fwd.local_port)
                {
                    Ok(()) => StatusBanner::ok(format!("Stopped tunnel {}", fwd.label)),
                    Err(e) => StatusBanner::err(format!("Failed to stop tunnel: {e}")),
                }
            }
            Some(ForwardItemAction::Cancel) | None => StatusBanner::warn("Cancelled"),
        }
    }

    fn handle_add_custom(&mut self, ui: &mut dyn TerminalUi) -> StatusBanner {
        ui.println("");
        let remote_raw = match prompt_input(ui, "Remote port on Colab [q: cancel]: ", false, true) {
            PromptValue::Value(v) if !v.is_empty() => v,
            _ => return StatusBanner::warn("Custom forward cancelled"),
        };
        let remote_port = match parse_port(&remote_raw) {
            Ok(p) => p,
            Err(msg) => return StatusBanner::err(msg),
        };

        let local_raw = match prompt_input(
            ui,
            &format!("Local port [default: {remote_port}, q: cancel]: "),
            false,
            true,
        ) {
            PromptValue::Value(v) if v.is_empty() => remote_port.to_string(),
            PromptValue::Value(v) => v,
            PromptValue::Cancelled | PromptValue::Eof => {
                return StatusBanner::warn("Custom forward cancelled");
            }
        };
        let local_port = match parse_port(&local_raw) {
            Ok(p) => p,
            Err(msg) => return StatusBanner::err(msg),
        };

        let label = format!("Port {remote_port}");
        let url = format!("http://127.0.0.1:{local_port}");
        ui.show_loading(&format!("Starting tunnel {url} → :{remote_port}..."));
        let res = self.manager.add_forward(
            self.runner,
            TunnelForward {
                label: label.clone(),
                local_port,
                remote_port,
            },
        );
        ui.clear_loading();

        match res {
            Ok(()) => StatusBanner::ok(format!("Forwarding {url} → :{remote_port}")),
            Err(e) => StatusBanner::err(format!("Tunnel failed: {e}")),
        }
    }

    pub fn run(&mut self, ui: &mut dyn TerminalUi) -> AppResult<MenuNav> {
        let mut last_status: Option<StatusBanner> = None;
        let mut last_selected: Option<usize> = None;

        loop {
            let active_count = self.manager.active_count();
            if last_status.is_none() {
                if let Some(err) = self.manager.last_error() {
                    last_status = Some(StatusBanner::err(format!("Tunnel disconnected: {err}")));
                }
            }

            let mut items = Vec::new();
            let mut actions: Vec<Option<TunnelMenuAction>> = Vec::new();

            let active_forwards = self.manager.forwards().to_vec();
            if !active_forwards.is_empty() {
                items.push(MenuItem::group("Active Tunnels"));
                actions.push(None);
                for fwd in &active_forwards {
                    items.push(
                        MenuItem::new(format!("● {}", fwd.label)).description(format!(
                            "{} → :{}",
                            fwd.local_url(),
                            fwd.remote_port
                        )),
                    );
                    actions.push(Some(TunnelMenuAction::ActiveForward(fwd.local_port)));
                }
                items.push(MenuItem::separator());
                actions.push(None);
            }

            items.push(MenuItem::group("Presets (Single SSH Session)"));
            actions.push(None);
            for (idx, preset) in TUNNEL_PRESETS.iter().enumerate() {
                let on = self.manager.has_remote_port(preset.port);
                let state = if on { "[ON]" } else { "[OFF]" };
                items.push(
                    MenuItem::with_shortcut(preset.shortcut, format!("{state} {}", preset.label))
                        .description(format!("127.0.0.1:{} → :{}", preset.port, preset.port)),
                );
                actions.push(Some(TunnelMenuAction::TogglePreset(idx)));
            }

            items.push(MenuItem::separator());
            actions.push(None);

            items.push(MenuItem::with_shortcut('c', "Add custom port forward..."));
            actions.push(Some(TunnelMenuAction::AddCustom));

            items.push(
                MenuItem::with_shortcut('o', "Open first active tunnel in browser")
                    .disabled(active_forwards.is_empty()),
            );
            actions.push(Some(TunnelMenuAction::OpenFirst));

            items.push(
                MenuItem::with_shortcut('x', "Stop all tunnels")
                    .disabled(active_forwards.is_empty()),
            );
            actions.push(Some(TunnelMenuAction::StopAll));

            items.push(MenuItem::with_shortcut('q', "↩  Back to Workspace"));
            actions.push(Some(TunnelMenuAction::Back));

            let pill = if active_count > 0 {
                format!("● {active_count} active")
            } else {
                "○ idle".to_string()
            };

            let spec = MenuSpec::new(format!("WEB UI TUNNELS: {}", self.session))
                .breadcrumb(format!("Main › Sessions › {} › Tunnels", self.session))
                .status_pill(pill)
                .banner(last_status.take())
                .initial_selection(last_selected)
                .items(items)
                .footer_hint(
                    "↑↓ Move · 1-5 Toggle Preset · c Custom · o Open · x Stop All · q/Esc Back",
                );

            let chosen = match ui.select_menu(&spec) {
                MenuSelection::Selected(idx) => {
                    last_selected = Some(idx);
                    match actions.get(idx).and_then(|a| a.as_ref()) {
                        Some(act) => match act {
                            TunnelMenuAction::ActiveForward(p) => {
                                TunnelMenuAction::ActiveForward(*p)
                            }
                            TunnelMenuAction::TogglePreset(i) => TunnelMenuAction::TogglePreset(*i),
                            TunnelMenuAction::AddCustom => TunnelMenuAction::AddCustom,
                            TunnelMenuAction::OpenFirst => TunnelMenuAction::OpenFirst,
                            TunnelMenuAction::StopAll => TunnelMenuAction::StopAll,
                            TunnelMenuAction::Back => TunnelMenuAction::Back,
                        },
                        None => continue,
                    }
                }
                MenuSelection::Shortcut('c' | 'C') => TunnelMenuAction::AddCustom,
                MenuSelection::Shortcut('o' | 'O') if !active_forwards.is_empty() => {
                    TunnelMenuAction::OpenFirst
                }
                MenuSelection::Shortcut('x' | 'X') if !active_forwards.is_empty() => {
                    TunnelMenuAction::StopAll
                }
                MenuSelection::Back | MenuSelection::Eof => return Ok(MenuNav::Back),
                MenuSelection::Interrupted => {
                    last_status = Some(StatusBanner::warn("Cancelled"));
                    continue;
                }
                MenuSelection::Shortcut(_) => continue,
            };

            match chosen {
                TunnelMenuAction::ActiveForward(local_port) => {
                    if let Some(fwd) = active_forwards.iter().find(|f| f.local_port == local_port) {
                        last_status = Some(self.handle_active_forward_action(ui, fwd));
                    }
                }
                TunnelMenuAction::TogglePreset(idx) => {
                    let preset = &TUNNEL_PRESETS[idx];
                    ui.show_loading(&format!("Updating {} tunnel...", preset.label));
                    let res = self.manager.toggle_preset(self.runner, preset);
                    ui.clear_loading();
                    last_status = Some(match res {
                        Ok(true) => StatusBanner::ok(format!(
                            "{} active at http://127.0.0.1:{}",
                            preset.label, preset.port
                        )),
                        Ok(false) => StatusBanner::ok(format!("Stopped {} tunnel", preset.label)),
                        Err(e) => StatusBanner::err(format!("{} tunnel error: {e}", preset.label)),
                    });
                }
                TunnelMenuAction::AddCustom => {
                    last_status = Some(self.handle_add_custom(ui));
                }
                TunnelMenuAction::OpenFirst => {
                    if let Some(first) = active_forwards.first() {
                        let url = first.local_url();
                        let _ = browser::copy_to_clipboard(self.runner, &url);
                        last_status = Some(match browser::open_url(self.runner, &url) {
                            Ok(()) => StatusBanner::ok(format!("Opened {url}")),
                            Err(e) => {
                                StatusBanner::warn(format!("Copied {url} (browser failed: {e})"))
                            }
                        });
                    }
                }
                TunnelMenuAction::StopAll => {
                    self.manager.stop_all();
                    last_status = Some(StatusBanner::ok("All tunnels stopped"));
                }
                TunnelMenuAction::Back => return Ok(MenuNav::Back),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_port;

    #[test]
    fn parse_port_accepts_valid_ports_and_rejects_zero_or_garbage() {
        assert_eq!(parse_port("6006").unwrap(), 6006);
        assert_eq!(parse_port(" 8188 ").unwrap(), 8188);
        assert!(parse_port("0").is_err());
        assert!(parse_port("70000").is_err());
        assert!(parse_port("abc").is_err());
    }
}
