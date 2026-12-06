//! Desktop-only tray helpers — the Desktop App is the one Gojo version.
//!
//! The legacy headless `--watch` loop that spawned a separate watcher
//! process has been removed. All tray, supervisor and updater work is
//! now owned by the Desktop App (`gui::launch_desktop_app`). This file
//! only provides the icon embedding and the tray menu creation.

use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

pub const GOJO_PNG_BYTES: &[u8] = include_bytes!("../assets/gojo.png");

pub fn load_rgba_icon() -> Result<(Vec<u8>, u32, u32), String> {
    let img = image::load_from_memory(GOJO_PNG_BYTES)
        .map_err(|e| format!("decode embedded gojo.png: {e}"))?
        .into_rgba8();
    let (w, h) = img.dimensions();
    Ok((img.into_raw(), w, h))
}

pub fn build_tray_icon() -> Result<Icon, String> {
    let (rgba, w, h) = load_rgba_icon()?;
    Icon::from_rgba(rgba, w, h).map_err(|e| format!("create tray icon: {e}"))
}

pub struct TrayHandles {
    pub _tray: TrayIcon,
    pub status_item: MenuItem,
    pub open_app_id: String,
    pub copy_mcp_id: String,
    pub check_update_id: String,
    pub open_logs_id: String,
    pub quit_id: String,
}

pub fn create_tray(initial_status: &str, include_open_app: bool) -> Result<TrayHandles, String> {
    let menu = Menu::new();
    let status_item = MenuItem::new(format!("Status: {initial_status}"), false, None);
    let open_app_item = MenuItem::new("Open Gojo App", true, None);
    let copy_mcp_item = MenuItem::new("Copy MCP Config", true, None);
    let check_update_item = MenuItem::new("Check for Updates", true, None);
    let open_logs_item = MenuItem::new("Open Logs", true, None);
    let quit_item = MenuItem::new("Quit Gojo", true, None);

    let _ = menu.append(&status_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    if include_open_app {
        let _ = menu.append(&open_app_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
    }
    let _ = menu.append(&copy_mcp_item);
    let _ = menu.append(&check_update_item);
    let _ = menu.append(&open_logs_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&quit_item);

    let icon = build_tray_icon()?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(format!("Gojo — {initial_status}"))
        .with_icon(icon)
        .build()
        .map_err(|e| format!("build tray icon: {e}"))?;

    Ok(TrayHandles {
        _tray: tray,
        status_item,
        open_app_id: open_app_item.id().0.clone(),
        copy_mcp_id: copy_mcp_item.id().0.clone(),
        check_update_id: check_update_item.id().0.clone(),
        open_logs_id: open_logs_item.id().0.clone(),
        quit_id: quit_item.id().0.clone(),
    })
}
