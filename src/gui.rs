use eframe::egui::{self, Color32, Margin, RichText, Rounding, Stroke, Vec2};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tray_icon::menu::MenuEvent;

use crate::banner;
use crate::doctor::{self, CheckStatus, Report};
use crate::logging;
use crate::mcp::McpProcess;
use crate::platform;
use crate::pull::{self, PullOptions};
use crate::setup::{self, ClientTarget};
use crate::studio;
use crate::supervisor::{self, SupervisorState};
use crate::sync::{self, DiffOptions, DiffResult, PushOptions, WatchSyncOptions};
use crate::tools::{
    self, RestoreOptions, SearchOptions, SearchResult, SnapshotMetadata, SnapshotOptions,
    TreeNode, TreeOptions, TreeResult,
};
use crate::tray::{self, TrayHandles};
use crate::updater::{self, CheckResult, UpdaterClient};

// Palette — Gojo Studio Dark Theme
const BG_APP: Color32 = Color32::from_rgb(13, 17, 23);
const BG_SIDEBAR: Color32 = Color32::from_rgb(17, 22, 32);
const BG_CARD: Color32 = Color32::from_rgb(22, 28, 40);
const BG_CARD_ALT: Color32 = Color32::from_rgb(28, 35, 50);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(38, 49, 71);
const ACCENT_CYAN: Color32 = Color32::from_rgb(56, 189, 248);
const ACCENT_INDIGO: Color32 = Color32::from_rgb(129, 140, 248);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(237, 242, 247);
const TEXT_MUTED: Color32 = Color32::from_rgb(148, 163, 184);
const STATUS_OK: Color32 = Color32::from_rgb(52, 211, 153);
const STATUS_WARN: Color32 = Color32::from_rgb(251, 191, 36);
const STATUS_ERR: Color32 = Color32::from_rgb(248, 113, 113);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Sync,
    Tree,
    Search,
    RunLuau,
    Snapshots,
    SetupDoctor,
}

enum AppEvent {
    Toast { text: String, is_err: bool },
    PullDone(Result<String, String>),
    DiffDone(Result<DiffResult, String>),
    PushDone(Result<String, String>),
    SyncLog(String),
    SyncStopped(Result<(), String>),
    TreeDone(Result<TreeResult, String>),
    SearchDone(Result<SearchResult, String>),
    RunLuauDone(Result<(String, String), String>),
    SnapshotsLoaded(Result<Vec<SnapshotMetadata>, String>),
    SnapshotCreated(Result<SnapshotMetadata, String>),
    SnapshotRestored(Result<String, String>),
    DoctorDone(Report),
    ClientsRefreshed(Vec<ClientTarget>),
    UpdateChecked(Result<CheckResult, String>),
    UpdateApplied(Result<String, String>),
}

pub fn launch_desktop_app(version: &'static str, minimized: bool) -> Result<(), String> {
    let icon_data = tray::load_rgba_icon()
        .ok()
        .map(|(rgba, width, height)| egui::IconData {
            rgba,
            width,
            height,
        });

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("Gojo v{version} — Roblox Studio Toolkit & MCP"))
        .with_inner_size([1160.0, 740.0])
        .with_min_inner_size([880.0, 560.0]);
    if minimized {
        viewport = viewport.with_visible(false);
    }
    if let Some(ic) = icon_data {
        viewport = viewport.with_icon(Arc::new(ic));
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Gojo",
        options,
        Box::new(move |cc| Ok(Box::new(GojoApp::new(cc, version, minimized)))),
    )
    .map_err(|e| format!("eframe error: {e}"))
}

struct GojoApp {
    version: &'static str,
    tab: Tab,
    logo_texture: Option<egui::TextureHandle>,
    tray: Option<TrayHandles>,
    last_tray_status: String,

    // Shared background supervisor
    stop_supervisor: Arc<AtomicBool>,
    supervisor_state: Arc<Mutex<SupervisorState>>,
    selected_studio_id: String,

    // Worker messaging
    tx: mpsc::Sender<AppEvent>,
    rx: mpsc::Receiver<AppEvent>,
    busy_label: Option<String>,
    toast: Option<(String, bool, Instant)>,

    // Sync tab state
    workspace_dir: String,
    services_filter: String,
    pull_rojo: bool,
    pull_sourcemap: bool,
    pull_meta: bool,
    push_delete: bool,
    sync_pull_first: bool,
    last_pull_summary: String,
    last_diff: Option<DiffResult>,
    last_push_summary: String,
    live_sync_stop: Option<Arc<AtomicBool>>,
    live_sync_events: Vec<String>,

    // Tree tab state
    tree_services: String,
    tree_max_depth: usize,
    tree_max_nodes: usize,
    tree_scripts_only: bool,
    tree_filter: String,
    tree_result: Option<TreeResult>,

    // Search tab state
    search_query: String,
    search_services: String,
    search_case_sensitive: bool,
    search_pattern: bool,
    search_max_results: usize,
    search_result: Option<SearchResult>,

    // Run Luau tab state
    luau_file_path: String,
    luau_code: String,
    luau_datamodel: String,
    luau_output: String,

    // Snapshots tab state
    snapshot_label: String,
    snapshots: Vec<SnapshotMetadata>,
    snapshot_status: String,

    // Setup / Doctor / Updater / Logs tab state
    clients: Vec<ClientTarget>,
    doctor_report: Option<Report>,
    update_check: Option<CheckResult>,
    update_status: String,
    log_lines: Vec<String>,
    last_log_refresh: Instant,

    // Minimized-to-tray launch (startup / --watch alias)
    started_minimized: bool,
}

impl GojoApp {
    fn new(cc: &eframe::CreationContext<'_>, version: &'static str, minimized: bool) -> Self {
        apply_gojo_theme(&cc.egui_ctx);

        let logo_texture = tray::load_rgba_icon().ok().map(|(rgba, w, h)| {
            let color_img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            cc.egui_ctx
                .load_texture("gojo_logo", color_img, egui::TextureOptions::LINEAR)
        });

        let tray = tray::create_tray("Starting...", false).ok();

        let (tx, rx) = mpsc::channel();
        let stop_supervisor = Arc::new(AtomicBool::new(false));
        let supervisor_state = Arc::new(Mutex::new(SupervisorState::default()));

        let stop_c = Arc::clone(&stop_supervisor);
        let state_c = Arc::clone(&supervisor_state);
        let ctx_c = cc.egui_ctx.clone();
        thread::spawn(move || {
            let on_status: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |_| {
                ctx_c.request_repaint();
            });
            supervisor::run_watcher_loop(stop_c, state_c, Some(on_status));
        });

        let default_workspace = std::env::current_dir()
            .map(|d| d.join("roblox-place").display().to_string())
            .unwrap_or_else(|_| "roblox-place".into());

        let clients = setup::default_clients();
        let log_lines = logging::read_tail_lines(80)
            .map(|(_, l)| l)
            .unwrap_or_else(|_| logging::recent_memory_lines());

        let mut app = Self {
            version,
            tab: Tab::Dashboard,
            logo_texture,
            tray,
            last_tray_status: String::new(),
            stop_supervisor,
            supervisor_state,
            selected_studio_id: String::new(),
            tx,
            rx,
            busy_label: None,
            toast: None,
            workspace_dir: default_workspace,
            services_filter: String::new(),
            pull_rojo: true,
            pull_sourcemap: true,
            pull_meta: true,
            push_delete: false,
            sync_pull_first: false,
            last_pull_summary: String::new(),
            last_diff: None,
            last_push_summary: String::new(),
            live_sync_stop: None,
            live_sync_events: Vec::new(),
            tree_services: String::new(),
            tree_max_depth: 4,
            tree_max_nodes: 500,
            tree_scripts_only: false,
            tree_filter: String::new(),
            tree_result: None,
            search_query: String::new(),
            search_services: String::new(),
            search_case_sensitive: false,
            search_pattern: false,
            search_max_results: 50,
            search_result: None,
            luau_file_path: String::new(),
            luau_code: "-- Run Luau directly inside Roblox Studio\nreturn \"Hello from Gojo Rust! Place: \" .. game.Name\n".into(),
            luau_datamodel: "Edit".into(),
            luau_output: String::new(),
            snapshot_label: String::new(),
            snapshots: Vec::new(),
            snapshot_status: String::new(),
            clients,
            doctor_report: None,
            update_check: None,
            update_status: String::new(),
            log_lines,
            last_log_refresh: Instant::now(),
            started_minimized: minimized,
        };

        // Kick off an automatic non-blocking GitHub update check on startup.
        app.trigger_update_check(cc.egui_ctx.clone());
        app
    }

    fn set_toast(&mut self, text: impl Into<String>, is_err: bool) {
        self.toast = Some((text.into(), is_err, Instant::now()));
    }

    fn spawn_studio_task<F>(&mut self, ctx: egui::Context, label: &str, f: F)
    where
        F: FnOnce(&McpProcess) -> AppEvent + Send + 'static,
    {
        self.busy_label = Some(label.to_string());
        let tx = self.tx.clone();
        thread::spawn(move || {
            let ev = match McpProcess::start() {
                Err(e) => AppEvent::Toast {
                    text: format!("Studio MCP error: {e}"),
                    is_err: true,
                },
                Ok(proc) => match proc.initialize() {
                    Err(e) => {
                        proc.close();
                        AppEvent::Toast {
                            text: format!("Studio MCP initialize failed: {e}"),
                            is_err: true,
                        }
                    }
                    Ok(()) => {
                        let out = f(&proc);
                        proc.close();
                        out
                    }
                },
            };
            let _ = tx.send(ev);
            ctx.request_repaint();
        });
    }

    fn trigger_update_check(&mut self, ctx: egui::Context) {
        let tx = self.tx.clone();
        let ver = self.version;
        thread::spawn(move || {
            let client = UpdaterClient::new(ver);
            let _ = tx.send(AppEvent::UpdateChecked(client.check(ver)));
            ctx.request_repaint();
        });
    }

    fn trigger_doctor(&mut self, ctx: egui::Context) {
        self.busy_label = Some("Running Gojo Doctor...".into());
        let tx = self.tx.clone();
        let ver = self.version;
        thread::spawn(move || {
            let rep = doctor::run(ver, supervisor::STUDIO_PROCESS_NAME);
            let _ = tx.send(AppEvent::DoctorDone(rep));
            ctx.request_repaint();
        });
    }

    fn trigger_pull(&mut self, ctx: egui::Context) {
        let opts = PullOptions {
            studio_id: self.selected_studio_id.clone(),
            output_dir: self.workspace_dir.clone(),
            services: parse_csv(&self.services_filter),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            write_rojo_project: self.pull_rojo,
            write_sourcemap: self.pull_sourcemap,
            write_metadata: self.pull_meta,
        };
        self.spawn_studio_task(ctx, "Pulling scripts from Roblox Studio...", move |proc| {
            AppEvent::PullDone(pull::pull(proc, opts).map(|r| pull::format_result(&r)))
        });
    }

    fn trigger_diff(&mut self, ctx: egui::Context) {
        let opts = DiffOptions {
            studio_id: self.selected_studio_id.clone(),
            project_dir: self.workspace_dir.clone(),
            services: parse_csv(&self.services_filter),
            paths: Vec::new(),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            include_patch: true,
        };
        self.spawn_studio_task(ctx, "Diffing local scripts against Studio...", move |proc| {
            AppEvent::DiffDone(sync::diff(proc, opts))
        });
    }

    fn trigger_push(&mut self, ctx: egui::Context, dry_run: bool) {
        let opts = PushOptions {
            studio_id: self.selected_studio_id.clone(),
            project_dir: self.workspace_dir.clone(),
            services: parse_csv(&self.services_filter),
            paths: Vec::new(),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            dry_run,
            delete: self.push_delete,
            force: false,
        };
        let label = if dry_run {
            "Previewing push (dry run)..."
        } else {
            "Pushing scripts to Roblox Studio..."
        };
        self.spawn_studio_task(ctx, label, move |proc| {
            AppEvent::PushDone(sync::push(proc, opts).map(|r| sync::format_push(&r)))
        });
    }

    fn toggle_live_sync(&mut self, ctx: egui::Context) {
        if let Some(flag) = self.live_sync_stop.take() {
            flag.store(true, Ordering::SeqCst);
            self.live_sync_events
                .push("Stopping live file sync...".into());
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.live_sync_stop = Some(Arc::clone(&stop));
        self.live_sync_events.clear();
        self.live_sync_events.push("Starting live sync...".into());

        let tx = self.tx.clone();
        let opts = WatchSyncOptions {
            studio_id: self.selected_studio_id.clone(),
            project_dir: self.workspace_dir.clone(),
            services: parse_csv(&self.services_filter),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            delete: self.push_delete,
            pull_first: self.sync_pull_first,
            poll_interval: Duration::from_millis(450),
        };
        thread::spawn(move || {
            let res = (|| -> Result<(), String> {
                let proc = McpProcess::start()?;
                proc.initialize()?;
                let tx_ev = tx.clone();
                let ctx_ev = ctx.clone();
                let out = sync::watch_sync(&stop, &proc, opts, move |msg| {
                    logging::log_line(&msg);
                    let _ = tx_ev.send(AppEvent::SyncLog(msg));
                    ctx_ev.request_repaint();
                });
                proc.close();
                out
            })();
            let _ = tx.send(AppEvent::SyncStopped(res));
            ctx.request_repaint();
        });
    }

    fn trigger_tree(&mut self, ctx: egui::Context) {
        let opts = TreeOptions {
            studio_id: self.selected_studio_id.clone(),
            services: parse_csv(&self.tree_services),
            max_depth: self.tree_max_depth,
            max_nodes: self.tree_max_nodes,
            class_filter: Vec::new(),
            scripts_only: self.tree_scripts_only,
        };
        self.spawn_studio_task(ctx, "Inspecting Studio place tree...", move |proc| {
            AppEvent::TreeDone(tools::inspect_place_tree(proc, opts))
        });
    }

    fn trigger_search(&mut self, ctx: egui::Context) {
        if self.search_query.trim().is_empty() {
            self.set_toast("Enter a search query first.", true);
            return;
        }
        let opts = SearchOptions {
            studio_id: self.selected_studio_id.clone(),
            query: self.search_query.clone(),
            services: parse_csv(&self.search_services),
            case_sensitive: self.search_case_sensitive,
            use_pattern: self.search_pattern,
            max_results: self.search_max_results,
            max_depth: studio::DEFAULT_MAX_DEPTH,
        };
        self.spawn_studio_task(ctx, "Searching Studio scripts...", move |proc| {
            AppEvent::SearchDone(tools::search_scripts(proc, opts))
        });
    }

    fn trigger_run_luau(&mut self, ctx: egui::Context) {
        let code = self.luau_code.clone();
        let dm = self.luau_datamodel.clone();
        let studio_id = self.selected_studio_id.clone();
        self.spawn_studio_task(ctx, "Executing Luau in Studio...", move |proc| {
            AppEvent::RunLuauDone(tools::run_luau_code(proc, &studio_id, &dm, &code))
        });
    }

    fn refresh_snapshots(&mut self, ctx: egui::Context) {
        let dir = self.workspace_dir.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(AppEvent::SnapshotsLoaded(tools::list_snapshots(&dir)));
            ctx.request_repaint();
        });
    }

    fn trigger_create_snapshot(&mut self, ctx: egui::Context) {
        let opts = SnapshotOptions {
            studio_id: self.selected_studio_id.clone(),
            project_dir: self.workspace_dir.clone(),
            label: self.snapshot_label.clone(),
            services: parse_csv(&self.services_filter),
            max_depth: studio::DEFAULT_MAX_DEPTH,
        };
        self.spawn_studio_task(ctx, "Saving Studio snapshot...", move |proc| {
            AppEvent::SnapshotCreated(tools::create_snapshot(proc, opts))
        });
    }

    fn trigger_restore_snapshot(&mut self, ctx: egui::Context, snap_id: String, dry_run: bool) {
        let opts = RestoreOptions {
            studio_id: self.selected_studio_id.clone(),
            project_dir: self.workspace_dir.clone(),
            snapshot: snap_id,
            services: Vec::new(),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            dry_run,
            delete: false,
        };
        let label = if dry_run {
            "Previewing snapshot restore..."
        } else {
            "Restoring snapshot into Studio..."
        };
        self.spawn_studio_task(ctx, label, move |proc| {
            AppEvent::SnapshotRestored(
                tools::restore_snapshot(proc, opts)
                    .map(|(p, m)| format!("Snapshot {}:\n{}", m.id, sync::format_push(&p))),
            )
        });
    }

    fn configure_client(&mut self, ctx: egui::Context, selector: String) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let clients = setup::default_clients();
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            match setup::configure_clients(&clients, &selector, &exe, false) {
                Ok(results) => {
                    let msg = setup::format_results(&results, &exe);
                    let _ = tx.send(AppEvent::Toast {
                        text: msg,
                        is_err: false,
                    });
                    let _ = tx.send(AppEvent::ClientsRefreshed(setup::default_clients()));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::Toast {
                        text: e,
                        is_err: true,
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::Toast { text, is_err } => {
                    self.busy_label = None;
                    self.set_toast(text, is_err);
                }
                AppEvent::PullDone(res) => {
                    self.busy_label = None;
                    match res {
                        Ok(msg) => {
                            logging::log_line(&msg);
                            self.last_pull_summary = msg.clone();
                            self.set_toast(msg, false);
                        }
                        Err(e) => self.set_toast(format!("Pull failed: {e}"), true),
                    }
                }
                AppEvent::DiffDone(res) => {
                    self.busy_label = None;
                    match res {
                        Ok(d) => {
                            let summary = format!(
                                "Diff complete: +{} added, ~{} modified, -{} studio-only, ={} unchanged",
                                d.added.len(),
                                d.modified.len(),
                                d.deleted.len(),
                                d.unchanged
                            );
                            self.last_diff = Some(d);
                            self.set_toast(summary, false);
                        }
                        Err(e) => self.set_toast(format!("Diff failed: {e}"), true),
                    }
                }
                AppEvent::PushDone(res) => {
                    self.busy_label = None;
                    match res {
                        Ok(msg) => {
                            logging::log_line(&msg);
                            self.last_push_summary = msg.clone();
                            self.set_toast(msg, false);
                        }
                        Err(e) => self.set_toast(format!("Push failed: {e}"), true),
                    }
                }
                AppEvent::SyncLog(line) => {
                    self.live_sync_events.push(line);
                    if self.live_sync_events.len() > 200 {
                        self.live_sync_events.remove(0);
                    }
                }
                AppEvent::SyncStopped(res) => {
                    self.live_sync_stop = None;
                    match res {
                        Ok(()) => self.live_sync_events.push("Live sync stopped.".into()),
                        Err(e) => {
                            self.live_sync_events.push(format!("Live sync error: {e}"));
                            self.set_toast(format!("Live sync stopped: {e}"), true);
                        }
                    }
                }
                AppEvent::TreeDone(res) => {
                    self.busy_label = None;
                    match res {
                        Ok(t) => {
                            self.set_toast(
                                format!("Loaded {} nodes from {}", t.total_nodes, t.studio_name),
                                false,
                            );
                            self.tree_result = Some(t);
                        }
                        Err(e) => self.set_toast(format!("Place tree failed: {e}"), true),
                    }
                }
                AppEvent::SearchDone(res) => {
                    self.busy_label = None;
                    match res {
                        Ok(s) => {
                            self.set_toast(
                                format!(
                                    "Found {} matches across {} scripts",
                                    s.matches.len(),
                                    s.scripts_scanned
                                ),
                                false,
                            );
                            self.search_result = Some(s);
                        }
                        Err(e) => self.set_toast(format!("Search failed: {e}"), true),
                    }
                }
                AppEvent::RunLuauDone(res) => {
                    self.busy_label = None;
                    match res {
                        Ok((studio_name, output)) => {
                            self.luau_output = if output.trim().is_empty() {
                                format!("Executed in {studio_name} (no output)")
                            } else {
                                output
                            };
                            self.set_toast(format!("Executed in {studio_name}"), false);
                        }
                        Err(e) => {
                            self.luau_output = format!("Error: {e}");
                            self.set_toast(format!("Luau execution failed: {e}"), true);
                        }
                    }
                }
                AppEvent::SnapshotsLoaded(res) => match res {
                    Ok(list) => self.snapshots = list,
                    Err(e) => self.snapshot_status = format!("Error loading snapshots: {e}"),
                },
                AppEvent::SnapshotCreated(res) => {
                    self.busy_label = None;
                    match res {
                        Ok(meta) => {
                            self.snapshot_label.clear();
                            self.snapshot_status = format!(
                                "Saved snapshot {} ({} scripts)",
                                meta.id, meta.scripts
                            );
                            self.set_toast(self.snapshot_status.clone(), false);
                            self.refresh_snapshots(ctx.clone());
                        }
                        Err(e) => self.set_toast(format!("Snapshot failed: {e}"), true),
                    }
                }
                AppEvent::SnapshotRestored(res) => {
                    self.busy_label = None;
                    match res {
                        Ok(msg) => {
                            self.snapshot_status = msg.clone();
                            self.set_toast(msg, false);
                        }
                        Err(e) => self.set_toast(format!("Restore failed: {e}"), true),
                    }
                }
                AppEvent::DoctorDone(rep) => {
                    self.busy_label = None;
                    let fails = rep
                        .checks
                        .iter()
                        .filter(|c| c.status == CheckStatus::Fail)
                        .count();
                    self.doctor_report = Some(rep);
                    self.set_toast(
                        if fails == 0 {
                            "Doctor completed: all critical checks passed".into()
                        } else {
                            format!("Doctor completed with {fails} failure(s)")
                        },
                        fails > 0,
                    );
                }
                AppEvent::ClientsRefreshed(list) => self.clients = list,
                AppEvent::UpdateChecked(res) => match res {
                    Ok(chk) => {
                        self.update_status = updater::format_check(&chk);
                        self.update_check = Some(chk);
                    }
                    Err(e) => {
                        self.update_status = format!("Update check failed: {e}");
                    }
                },
                AppEvent::UpdateApplied(res) => {
                    self.busy_label = None;
                    match res {
                        Ok(msg) => {
                            self.update_status = msg.clone();
                            self.set_toast(msg, false);
                        }
                        Err(e) => {
                            self.update_status = format!("Update failed: {e}");
                            self.set_toast(format!("Update failed: {e}"), true);
                        }
                    }
                }
            }
        }

        // Poll native tray menu events
        let menu_rx = MenuEvent::receiver();
        while let Ok(ev) = menu_rx.try_recv() {
            if let Some(ref tray) = self.tray {
                let id = ev.id.0.as_str();
                if id == tray.open_app_id {
                    // UX: restore window when launched minimized to tray
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                } else if id == tray.copy_mcp_id {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = platform::set_clipboard_text(&setup::mcp_config_snippet(
                            &exe.display().to_string(),
                        ));
                        self.set_toast("Copied Gojo MCP config to clipboard", false);
                    }
                } else if id == tray.check_update_id {
                    self.trigger_update_check(ctx.clone());
                } else if id == tray.open_logs_id {
                    if let Some(p) = platform::log_file_path() {
                        let _ = platform::open_with_shell(&p.display().to_string());
                    }
                } else if id == tray.quit_id {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }
}

impl Drop for GojoApp {
    fn drop(&mut self) {
        self.stop_supervisor.store(true, Ordering::SeqCst);
        if let Some(flag) = self.live_sync_stop.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

impl eframe::App for GojoApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events(ctx);

        // Keep supervisor status and tray tooltip synced smoothly
        let sup_state = self
            .supervisor_state
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        if let Some(ref tray) = self.tray {
            if sup_state.status_text != self.last_tray_status {
                self.last_tray_status = sup_state.status_text.clone();
                tray.status_item
                    .set_text(format!("Status: {}", self.last_tray_status));
                let _ = tray
                    ._tray
                    .set_tooltip(Some(format!("Gojo — {}", self.last_tray_status)));
            }
        }

        // Refresh logs every 2 seconds while on Dashboard or Setup/Doctor
        if self.last_log_refresh.elapsed() >= Duration::from_secs(2) {
            self.last_log_refresh = Instant::now();
            if let Ok((_, lines)) = logging::read_tail_lines(80) {
                self.log_lines = lines;
            }
        }

        // Periodically repaint to keep status/tray responsive
        ctx.request_repaint_after(Duration::from_millis(250));

        // Left Sidebar
        egui::SidePanel::left("gojo_sidebar")
            .resizable(false)
            .exact_width(228.0)
            .frame(egui::Frame::none().fill(BG_SIDEBAR).inner_margin(Margin::same(14.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.logo_texture {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::new(34.0, 34.0))
                                .rounding(Rounding::same(8.0)),
                        );
                    }
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("GOJO")
                                .size(19.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!("v{}  •  Native Rust", self.version))
                                .size(11.0)
                                .color(ACCENT_CYAN),
                        );
                    });
                });

                ui.add_space(12.0);
                // Live connection badge card
                let (dot_col, badge_title) = if sup_state.mcp_connected {
                    (STATUS_OK, "STUDIO CONNECTED")
                } else if sup_state.studio_process_running {
                    (STATUS_WARN, "CONNECTING...")
                } else {
                    (TEXT_MUTED, "WAITING FOR STUDIO")
                };

                egui::Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::same(10.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::new(8.0, 8.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 4.0, dot_col);
                            ui.label(
                                RichText::new(badge_title)
                                    .size(10.5)
                                    .strong()
                                    .color(dot_col),
                            );
                        });
                        ui.add_space(3.0);
                        let sub = if let Some(first) = sup_state.studios.first() {
                            first.name.clone()
                        } else {
                            sup_state.status_text.clone()
                        };
                        ui.label(RichText::new(sub).size(11.5).color(TEXT_MUTED));
                    });

                ui.add_space(14.0);
                ui.label(
                    RichText::new("WORKSPACE")
                        .size(10.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(4.0);

                let nav_items = [
                    (Tab::Dashboard, "Dashboard"),
                    (Tab::Sync, "Two-Way Sync"),
                    (Tab::Tree, "Place Explorer"),
                    (Tab::Search, "Script Search"),
                    (Tab::RunLuau, "Run Luau"),
                    (Tab::Snapshots, "Snapshots"),
                    (Tab::SetupDoctor, "MCP & Doctor"),
                ];
                for (t, label) in nav_items {
                    let active = self.tab == t;
                    let fill = if active { BG_CARD_ALT } else { Color32::TRANSPARENT };
                    let text_col = if active { ACCENT_CYAN } else { TEXT_PRIMARY };
                    let stroke = if active {
                        Stroke::new(1.0_f32, ACCENT_CYAN.gamma_multiply(0.5))
                    } else {
                        Stroke::NONE
                    };
                    let btn = egui::Button::new(
                        RichText::new(label).size(13.5).strong().color(text_col),
                    )
                    .fill(fill)
                    .stroke(stroke)
                    .rounding(Rounding::same(7.0))
                    .min_size(Vec2::new(ui.available_width(), 34.0));
                    if ui.add(btn).clicked() {
                        self.tab = t;
                        if t == Tab::Snapshots {
                            self.refresh_snapshots(ctx.clone());
                        }
                    }
                    ui.add_space(3.0);
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    if self.live_sync_stop.is_some() {
                        egui::Frame::none()
                            .fill(STATUS_OK.gamma_multiply(0.15))
                            .stroke(Stroke::new(1.0_f32, STATUS_OK))
                            .rounding(Rounding::same(6.0))
                            .inner_margin(Margin::same(8.0))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("● Live Sync Active")
                                        .size(11.5)
                                        .strong()
                                        .color(STATUS_OK),
                                );
                            });
                        ui.add_space(6.0);
                    }
                    if let Some(ref chk) = self.update_check {
                        if chk.update_available {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!("Update v{} Available", chk.latest_version))
                                            .size(11.5)
                                            .color(BG_APP)
                                            .strong(),
                                    )
                                    .fill(ACCENT_CYAN)
                                    .rounding(Rounding::same(6.0))
                                    .min_size(Vec2::new(ui.available_width(), 28.0)),
                                )
                                .clicked()
                            {
                                self.tab = Tab::SetupDoctor;
                            }
                            ui.add_space(6.0);
                        }
                    }
                    ui.label(
                        RichText::new("MCP Proxy + 8 Gojo Tools")
                            .size(10.5)
                            .color(TEXT_MUTED),
                    );
                });
            });

        // Bottom Status / Toast Bar
        egui::TopBottomPanel::bottom("gojo_statusbar")
            .exact_height(32.0)
            .frame(
                egui::Frame::none()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(14.0, 6.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(ref busy) = self.busy_label {
                        ui.spinner();
                        ui.label(RichText::new(busy).size(12.0).color(ACCENT_CYAN));
                    } else if let Some((ref msg, is_err, when)) = self.toast {
                        if when.elapsed() < Duration::from_secs(12) {
                            let col = if is_err { STATUS_ERR } else { STATUS_OK };
                            let first_line = msg.lines().next().unwrap_or(msg);
                            ui.label(RichText::new(first_line).size(12.0).color(col));
                        } else {
                            ui.label(
                                RichText::new("Ready — Gojo native Rust engine")
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                            );
                        }
                    } else {
                        ui.label(
                            RichText::new("Ready — Gojo native Rust engine")
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    }
                });
            });

        // Main Content Area
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG_APP).inner_margin(Margin::same(20.0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                    Tab::Dashboard => self.render_dashboard(ui, ctx, &sup_state),
                    Tab::Sync => self.render_sync(ui, ctx),
                    Tab::Tree => self.render_tree(ui, ctx),
                    Tab::Search => self.render_search(ui, ctx),
                    Tab::RunLuau => self.render_run_luau(ui, ctx),
                    Tab::Snapshots => self.render_snapshots(ui, ctx),
                    Tab::SetupDoctor => self.render_setup_doctor(ui, ctx),
                });
            });
    }
}

impl GojoApp {
    fn render_dashboard(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, sup: &SupervisorState) {
        page_header(
            ui,
            "Dashboard",
            "Live Roblox Studio MCP connection, quick actions, and real-time activity.",
        );

        // Hero status cards row
        ui.columns(3, |cols| {
            stat_card(
                &mut cols[0],
                "ROBLOX STUDIO",
                if sup.studio_process_running {
                    "Running"
                } else {
                    "Not Running"
                },
                if sup.studio_process_running {
                    STATUS_OK
                } else {
                    STATUS_WARN
                },
                if let Some(s) = sup.studios.first() {
                    s.name.as_str()
                } else {
                    "Open a place in Roblox Studio"
                },
            );
            stat_card(
                &mut cols[1],
                "MCP TOOLS",
                &format!("{} Total", sup.native_tool_count + 8),
                ACCENT_CYAN,
                &format!("{} Roblox native + 8 Gojo tools", sup.native_tool_count),
            );
            let configured = self.clients.iter().filter(|c| c.configured).count();
            stat_card(
                &mut cols[2],
                "MCP CLIENTS",
                &format!("{configured} Configured"),
                ACCENT_INDIGO,
                "Claude, Cursor, Windsurf, Antigravity, Codex",
            );
        });

        ui.add_space(14.0);

        // Target Studio selector + Quick Actions
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Target Studio Instance").strong().color(TEXT_PRIMARY));
                ui.add_space(12.0);
                let current_label = if self.selected_studio_id.is_empty() {
                    "Auto (first connected Studio)".to_string()
                } else {
                    sup.studios
                        .iter()
                        .find(|s| s.id == self.selected_studio_id)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| self.selected_studio_id.clone())
                };
                egui::ComboBox::from_id_salt("studio_selector")
                    .selected_text(current_label)
                    .width(340.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.selected_studio_id,
                            String::new(),
                            "Auto (first connected Studio)",
                        );
                        for s in &sup.studios {
                            ui.selectable_value(
                                &mut self.selected_studio_id,
                                s.id.clone(),
                                format!("{} [{}]", s.name, s.id),
                            );
                        }
                    });
            });

            ui.add_space(12.0);
            ui.label(RichText::new("Quick Actions").strong().color(TEXT_PRIMARY));
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if accent_button(ui, "Pull Workspace").clicked() {
                    self.tab = Tab::Sync;
                    self.trigger_pull(ctx.clone());
                }
                if secondary_button(ui, "Check Diff").clicked() {
                    self.tab = Tab::Sync;
                    self.trigger_diff(ctx.clone());
                }
                if secondary_button(ui, "Print Studio Banner").clicked() {
                    self.spawn_studio_task(ctx.clone(), "Printing Studio banner...", |proc| {
                        match banner::print_with_target(proc) {
                            Ok(place) => AppEvent::Toast {
                                text: format!("Printed Gojo banner in {place}"),
                                is_err: false,
                            },
                            Err(e) => AppEvent::Toast {
                                text: format!("Banner failed: {e}"),
                                is_err: true,
                            },
                        }
                    });
                }
                if secondary_button(ui, "Run Doctor").clicked() {
                    self.tab = Tab::SetupDoctor;
                    self.trigger_doctor(ctx.clone());
                }
                if secondary_button(ui, "Copy MCP Config").clicked() {
                    if let Ok(exe) = std::env::current_exe() {
                        let snippet = setup::mcp_config_snippet(&exe.display().to_string());
                        match platform::set_clipboard_text(&snippet) {
                            Ok(()) => self.set_toast("Copied Gojo MCP config to clipboard", false),
                            Err(e) => self.set_toast(e, true),
                        }
                    }
                }
                if secondary_button(ui, "Open Log File").clicked() {
                    if let Some(p) = platform::log_file_path() {
                        let _ = platform::open_with_shell(&p.display().to_string());
                    }
                }
            });
        });

        ui.add_space(14.0);

        // Recent Activity Logs
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Recent Activity").strong().color(TEXT_PRIMARY));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if secondary_button(ui, "Refresh").clicked() {
                        if let Ok((_, lines)) = logging::read_tail_lines(80) {
                            self.log_lines = lines;
                        }
                    }
                });
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .id_salt("dash_logs")
                .max_height(260.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in self.log_lines.iter().rev().take(30).rev() {
                        ui.label(RichText::new(line).monospace().size(11.5).color(TEXT_MUTED));
                    }
                });
        });
    }

    fn render_sync(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "Two-Way Luau Sync",
            "Pull scripts + Rojo project + luau-lsp sourcemap, inspect inline diffs, push with Ctrl+Z undo, or live-sync on save.",
        );

        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Workspace folder:").strong());
                ui.add(
                    egui::TextEdit::singleline(&mut self.workspace_dir)
                        .desired_width(480.0)
                        .hint_text("C:\\path\\to\\roblox-place"),
                );
                if secondary_button(ui, "Browse...").clicked() {
                    if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                        self.workspace_dir = folder.display().to_string();
                    }
                }
                if secondary_button(ui, "Open Folder").clicked() {
                    let _ = platform::open_with_shell(&self.workspace_dir);
                }
            });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Services filter:").strong());
                ui.add(
                    egui::TextEdit::singleline(&mut self.services_filter)
                        .desired_width(380.0)
                        .hint_text("All default services (or e.g. ReplicatedStorage,ServerScriptService)"),
                );
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.pull_rojo, "default.project.json");
                ui.checkbox(&mut self.pull_sourcemap, "sourcemap.json");
                ui.checkbox(&mut self.pull_meta, "*.meta.json");
                ui.separator();
                ui.checkbox(&mut self.push_delete, "Delete Studio-only scripts on push");
                ui.checkbox(&mut self.sync_pull_first, "Pull before Live Sync");
            });

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                if accent_button(ui, "Pull from Studio").clicked() {
                    self.trigger_pull(ctx.clone());
                }
                if secondary_button(ui, "Diff Workspace").clicked() {
                    self.trigger_diff(ctx.clone());
                }
                if secondary_button(ui, "Dry-Run Push").clicked() {
                    self.trigger_push(ctx.clone(), true);
                }
                if danger_or_accent_button(ui, "Push to Studio (Ctrl+Z Undo)", ACCENT_INDIGO).clicked() {
                    self.trigger_push(ctx.clone(), false);
                }
                ui.separator();
                let sync_running = self.live_sync_stop.is_some();
                let sync_label = if sync_running {
                    "Stop Live Sync"
                } else {
                    "Start Live Sync"
                };
                let sync_col = if sync_running { STATUS_ERR } else { STATUS_OK };
                if danger_or_accent_button(ui, sync_label, sync_col).clicked() {
                    self.toggle_live_sync(ctx.clone());
                }
            });
        });

        if !self.last_pull_summary.is_empty() || !self.last_push_summary.is_empty() {
            ui.add_space(10.0);
            card_frame(ui, |ui| {
                if !self.last_pull_summary.is_empty() {
                    ui.label(
                        RichText::new(&self.last_pull_summary)
                            .monospace()
                            .size(12.0)
                            .color(STATUS_OK),
                    );
                }
                if !self.last_push_summary.is_empty() {
                    ui.label(
                        RichText::new(&self.last_push_summary)
                            .monospace()
                            .size(12.0)
                            .color(ACCENT_CYAN),
                    );
                }
            });
        }

        if let Some(ref d) = self.last_diff {
            ui.add_space(12.0);
            card_frame(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Diff vs {}", d.studio_name))
                            .strong()
                            .size(14.0),
                    );
                    ui.add_space(10.0);
                    ui.label(RichText::new(format!("+{} added", d.added.len())).color(STATUS_OK));
                    ui.label(
                        RichText::new(format!("~{} modified", d.modified.len())).color(STATUS_WARN),
                    );
                    ui.label(
                        RichText::new(format!("-{} studio-only", d.deleted.len())).color(STATUS_ERR),
                    );
                    ui.label(RichText::new(format!("={} unchanged", d.unchanged)).color(TEXT_MUTED));
                });
                ui.add_space(8.0);
                for e in &d.added {
                    ui.label(
                        RichText::new(format!(
                            "+ {} [{}] ({} lines)",
                            e.display_path(),
                            e.class_name,
                            e.local_lines
                        ))
                        .monospace()
                        .color(STATUS_OK),
                    );
                }
                for e in &d.modified {
                    let hdr = format!(
                        "~ {} [{}] ({} -> {} lines{})",
                        e.display_path(),
                        e.class_name,
                        e.studio_lines,
                        e.local_lines,
                        if e.meta_changed { ", meta changed" } else { "" }
                    );
                    egui::CollapsingHeader::new(RichText::new(hdr).monospace().color(STATUS_WARN))
                        .default_open(d.modified.len() <= 5)
                        .show(ui, |ui| {
                            if !e.patch.is_empty() {
                                for line in e.patch.lines() {
                                    let col = if line.starts_with('+') {
                                        STATUS_OK
                                    } else if line.starts_with('-') {
                                        STATUS_ERR
                                    } else if line.starts_with("@@") {
                                        ACCENT_CYAN
                                    } else {
                                        TEXT_MUTED
                                    };
                                    ui.label(RichText::new(line).monospace().size(11.5).color(col));
                                }
                            }
                        });
                }
                for e in &d.deleted {
                    ui.label(
                        RichText::new(format!(
                            "- {} [{}] ({} lines, only in Studio)",
                            e.display_path(),
                            e.class_name,
                            e.studio_lines
                        ))
                        .monospace()
                        .color(STATUS_ERR),
                    );
                }
            });
        }

        if !self.live_sync_events.is_empty() {
            ui.add_space(12.0);
            card_frame(ui, |ui| {
                ui.label(RichText::new("Live Sync Stream").strong());
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("live_sync_stream")
                    .max_height(180.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for ev in &self.live_sync_events {
                            ui.label(RichText::new(ev).monospace().size(11.5).color(TEXT_MUTED));
                        }
                    });
            });
        }
    }

    fn render_tree(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "Place Explorer",
            "Inspect the live Roblox Studio DataModel hierarchy, child counts, script line counts, and class breakdown.",
        );

        card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Services:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.tree_services)
                        .desired_width(220.0)
                        .hint_text("All default services"),
                );
                ui.label("Max depth:");
                ui.add(egui::DragValue::new(&mut self.tree_max_depth).range(1..=25));
                ui.label("Max nodes:");
                ui.add(egui::DragValue::new(&mut self.tree_max_nodes).range(20..=5000));
                ui.checkbox(&mut self.tree_scripts_only, "Scripts only");
                if accent_button(ui, "Load Tree").clicked() {
                    self.trigger_tree(ctx.clone());
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("Filter loaded nodes:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.tree_filter)
                        .desired_width(280.0)
                        .hint_text("Type name or ClassName..."),
                );
            });
        });

        ui.add_space(12.0);
        if let Some(ref tree) = self.tree_result {
            card_frame(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} — {} nodes{}",
                            tree.studio_name,
                            tree.total_nodes,
                            if tree.truncated { " (truncated)" } else { "" }
                        ))
                        .strong()
                        .color(ACCENT_CYAN),
                    );
                });
                if !tree.class_counts.is_empty() {
                    ui.add_space(6.0);
                    let mut pairs: Vec<(&String, &usize)> = tree.class_counts.iter().collect();
                    pairs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                    ui.horizontal_wrapped(|ui| {
                        for (cls, cnt) in pairs.into_iter().take(12) {
                            egui::Frame::none()
                                .fill(BG_CARD_ALT)
                                .rounding(Rounding::same(5.0))
                                .inner_margin(Margin::symmetric(7.0, 3.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("{cls}: {cnt}"))
                                            .size(11.0)
                                            .color(TEXT_MUTED),
                                    );
                                });
                        }
                    });
                }
                ui.add_space(10.0);
                let filter_lower = self.tree_filter.trim().to_ascii_lowercase();
                for root in &tree.nodes {
                    render_tree_node(ui, root, &filter_lower, 0);
                }
            });
        } else {
            empty_hint(ui, "Click 'Load Tree' to inspect your open Roblox Studio place.");
        }
    }

    fn render_search(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "Script Search",
            "Search directly inside live Roblox Studio scripts without pulling the entire place first.",
        );

        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.search_query)
                        .desired_width(420.0)
                        .hint_text("Search literal text or Luau pattern (e.g. RemoteEvent)..."),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if accent_button(ui, "Search Studio").clicked() || enter {
                    self.trigger_search(ctx.clone());
                }
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("Services:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.search_services)
                        .desired_width(220.0)
                        .hint_text("All default services"),
                );
                ui.checkbox(&mut self.search_case_sensitive, "Case sensitive");
                ui.checkbox(&mut self.search_pattern, "Luau pattern");
                ui.label("Max results:");
                ui.add(egui::DragValue::new(&mut self.search_max_results).range(1..=300));
            });
        });

        ui.add_space(12.0);
        if let Some(ref res) = self.search_result {
            card_frame(ui, |ui| {
                ui.label(
                    RichText::new(format!(
                        "{} matches for {:?} across {} scripts in {}{}",
                        res.matches.len(),
                        res.query,
                        res.scripts_scanned,
                        res.studio_name,
                        if res.truncated { " (truncated)" } else { "" }
                    ))
                    .strong()
                    .color(ACCENT_CYAN),
                );
                ui.add_space(8.0);
                for m in &res.matches {
                    egui::Frame::none()
                        .fill(BG_CARD_ALT)
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::symmetric(10.0, 6.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{}:{}", m.display_path(), m.line))
                                        .monospace()
                                        .strong()
                                        .color(ACCENT_INDIGO),
                                );
                                ui.label(
                                    RichText::new(format!("[{}]", m.class_name))
                                        .size(11.0)
                                        .color(TEXT_MUTED),
                                );
                            });
                            ui.label(
                                RichText::new(&m.text)
                                    .monospace()
                                    .size(12.0)
                                    .color(TEXT_PRIMARY),
                            );
                        });
                    ui.add_space(4.0);
                }
            });
        } else {
            empty_hint(ui, "Enter a query and press Enter to search live Roblox Studio scripts.");
        }
    }

    fn render_run_luau(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "Run Luau in Studio",
            "Load a local .luau file or write Luau directly and execute it inside Roblox Studio.",
        );

        card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("DataModel:");
                egui::ComboBox::from_id_salt("luau_dm")
                    .selected_text(&self.luau_datamodel)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.luau_datamodel, "Edit".into(), "Edit");
                        ui.selectable_value(&mut self.luau_datamodel, "Play".into(), "Play");
                    });
                if secondary_button(ui, "Load .luau File...").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Luau / Lua", &["luau", "lua"])
                        .pick_file()
                    {
                        if let Ok(content) = std::fs::read_to_string(&path) {
                            self.luau_file_path = path.display().to_string();
                            self.luau_code = content;
                        }
                    }
                }
                if accent_button(ui, "Run in Studio").clicked() {
                    self.trigger_run_luau(ctx.clone());
                }
                if !self.luau_file_path.is_empty() {
                    ui.label(RichText::new(&self.luau_file_path).size(11.0).color(TEXT_MUTED));
                }
            });

            ui.add_space(8.0);
            ui.add(
                egui::TextEdit::multiline(&mut self.luau_code)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY)
                    .desired_rows(12),
            );
        });

        ui.add_space(12.0);
        card_frame(ui, |ui| {
            ui.label(RichText::new("Output").strong().color(TEXT_PRIMARY));
            ui.add_space(6.0);
            let out_text = if self.luau_output.is_empty() {
                "No output yet."
            } else {
                &self.luau_output
            };
            ui.label(RichText::new(out_text).monospace().size(12.0).color(TEXT_MUTED));
        });
    }

    fn render_snapshots(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "Snapshots & Restore",
            "Create timestamped Studio script backups under .gojo/snapshots/ and restore safely with Ctrl+Z undo.",
        );

        card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Label (optional):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.snapshot_label)
                        .desired_width(240.0)
                        .hint_text("e.g. before-refactor"),
                );
                if accent_button(ui, "Create Snapshot").clicked() {
                    self.trigger_create_snapshot(ctx.clone());
                }
                if secondary_button(ui, "Refresh List").clicked() {
                    self.refresh_snapshots(ctx.clone());
                }
            });
            if !self.snapshot_status.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(&self.snapshot_status)
                        .monospace()
                        .size(12.0)
                        .color(ACCENT_CYAN),
                );
            }
        });

        ui.add_space(12.0);
        card_frame(ui, |ui| {
            ui.label(
                RichText::new(format!("Saved Snapshots ({})", self.snapshots.len()))
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            if self.snapshots.is_empty() {
                ui.label(
                    RichText::new("No snapshots in this workspace yet.")
                        .color(TEXT_MUTED),
                );
            } else {
                let list = self.snapshots.clone();
                for s in list {
                    egui::Frame::none()
                        .fill(BG_CARD_ALT)
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&s.id)
                                            .monospace()
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} scripts  •  {}{}",
                                            s.scripts,
                                            s.studio_name,
                                            if s.label.is_empty() {
                                                String::new()
                                            } else {
                                                format!("  •  label: {}", s.label)
                                            }
                                        ))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if danger_or_accent_button(ui, "Restore", ACCENT_INDIGO)
                                            .clicked()
                                        {
                                            self.trigger_restore_snapshot(
                                                ctx.clone(),
                                                s.id.clone(),
                                                false,
                                            );
                                        }
                                        if secondary_button(ui, "Dry-Run").clicked() {
                                            self.trigger_restore_snapshot(
                                                ctx.clone(),
                                                s.id.clone(),
                                                true,
                                            );
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(5.0);
                }
            }
        });
    }

    fn render_setup_doctor(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "MCP Clients, Doctor & Updates",
            "Auto-register Gojo in AI coding clients, run full health diagnostics, and check GitHub releases.",
        );

        // MCP Clients Card
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Detected MCP Clients").strong().size(14.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if accent_button(ui, "Configure All Detected").clicked() {
                        self.configure_client(ctx.clone(), "auto".into());
                    }
                    if secondary_button(ui, "Refresh").clicked() {
                        self.clients = setup::default_clients();
                    }
                });
            });
            ui.add_space(8.0);
            let clients = self.clients.clone();
            for c in clients {
                egui::Frame::none()
                    .fill(BG_CARD_ALT)
                    .rounding(Rounding::same(6.0))
                    .inner_margin(Margin::symmetric(10.0, 7.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (badge, col) = if c.configured {
                                ("CONFIGURED", STATUS_OK)
                            } else if c.exists || c.dir_exists {
                                ("DETECTED", STATUS_WARN)
                            } else {
                                ("NOT FOUND", TEXT_MUTED)
                            };
                            ui.label(RichText::new(&c.name).strong().color(TEXT_PRIMARY));
                            ui.label(RichText::new(badge).size(10.5).strong().color(col));
                            ui.label(
                                RichText::new(c.config_path.display().to_string())
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if secondary_button(ui, "Configure").clicked() {
                                        self.configure_client(ctx.clone(), c.id.clone());
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(4.0);
            }
        });

        ui.add_space(12.0);

        // Doctor Card
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Gojo Doctor Diagnostics").strong().size(14.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if accent_button(ui, "Run Doctor").clicked() {
                        self.trigger_doctor(ctx.clone());
                    }
                });
            });
            ui.add_space(8.0);
            if let Some(ref rep) = self.doctor_report {
                for chk in &rep.checks {
                    let col = match chk.status {
                        CheckStatus::Ok => STATUS_OK,
                        CheckStatus::Warn => STATUS_WARN,
                        CheckStatus::Fail => STATUS_ERR,
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("[{:<4}]", chk.status.as_str()))
                                .monospace()
                                .strong()
                                .color(col),
                        );
                        ui.label(RichText::new(format!("{}:", chk.name)).strong());
                        ui.label(RichText::new(&chk.detail).color(TEXT_MUTED));
                    });
                }
            } else {
                ui.label(
                    RichText::new("Click 'Run Doctor' to verify mcp.bat, Roblox Studio, MCP handshake, tools, clients, and updates.")
                        .color(TEXT_MUTED),
                );
            }
        });

        ui.add_space(12.0);

        // GitHub Auto-Updater Card
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("GitHub Auto-Updater (v{})", self.version))
                        .strong()
                        .size(14.0),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(chk) = self.update_check.clone() {
                        if chk.update_available && chk.selected_asset.is_some() {
                            if accent_button(ui, format!("Install v{}", chk.latest_version)).clicked()
                            {
                                self.busy_label =
                                    Some(format!("Downloading v{}...", chk.latest_version));
                                let tx = self.tx.clone();
                                let ver = self.version;
                                let ctx_c = ctx.clone();
                                thread::spawn(move || {
                                    let client = UpdaterClient::new(ver);
                                    let res = client
                                        .apply(&chk, None)
                                        .map(|a| updater::format_apply(&a));
                                    let _ = tx.send(AppEvent::UpdateApplied(res));
                                    ctx_c.request_repaint();
                                });
                            }
                        }
                    }
                    if secondary_button(ui, "Check GitHub").clicked() {
                        self.trigger_update_check(ctx.clone());
                    }
                });
            });
            ui.add_space(6.0);
            let status = if self.update_status.is_empty() {
                "Checking velumix/gojo releases..."
            } else {
                &self.update_status
            };
            ui.label(RichText::new(status).monospace().size(12.0).color(TEXT_MUTED));
        });
    }
}

fn render_tree_node(ui: &mut egui::Ui, node: &TreeNode, filter: &str, depth: usize) {
    if !filter.is_empty() && !node_matches_filter(node, filter) {
        return;
    }
    let mut label = format!("{} [{}", node.name, node.class_name);
    if node.lines > 0 {
        label.push_str(&format!(", {} lines", node.lines));
    }
    label.push(']');
    if node.child_count > 0 {
        label.push_str(&format!(" ({})", node.child_count));
    }

    let col = match node.class_name.as_str() {
        "Script" => STATUS_OK,
        "LocalScript" => ACCENT_CYAN,
        "ModuleScript" => ACCENT_INDIGO,
        _ => TEXT_PRIMARY,
    };

    if node.children.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(RichText::new(label).monospace().size(12.0).color(col));
        });
    } else {
        egui::CollapsingHeader::new(RichText::new(label).monospace().size(12.0).color(col))
            .id_salt(format!("{depth}_{}_{}", node.name, node.class_name))
            .default_open(depth == 0 || !filter.is_empty())
            .show(ui, |ui| {
                for child in &node.children {
                    render_tree_node(ui, child, filter, depth + 1);
                }
            });
    }
}

fn node_matches_filter(node: &TreeNode, filter: &str) -> bool {
    if node.name.to_ascii_lowercase().contains(filter)
        || node.class_name.to_ascii_lowercase().contains(filter)
    {
        return true;
    }
    node.children.iter().any(|c| node_matches_filter(c, filter))
}

fn apply_gojo_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_APP;
    visuals.window_fill = BG_CARD;
    visuals.extreme_bg_color = BG_SIDEBAR;
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_fill = BG_CARD_ALT;
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(38, 49, 71);
    visuals.widgets.active.bg_fill = ACCENT_CYAN.gamma_multiply(0.35);
    visuals.selection.bg_fill = ACCENT_CYAN.gamma_multiply(0.3);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_CYAN);
    ctx.set_visuals(visuals);
}

fn page_header(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).size(22.0).strong().color(TEXT_PRIMARY));
    ui.label(RichText::new(subtitle).size(12.5).color(TEXT_MUTED));
    ui.add_space(14.0);
}

fn card_frame(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::same(14.0))
        .show(ui, content);
}

fn stat_card(ui: &mut egui::Ui, title: &str, value: &str, color: Color32, subtitle: &str) {
    card_frame(ui, |ui| {
        ui.label(RichText::new(title).size(10.5).strong().color(TEXT_MUTED));
        ui.add_space(4.0);
        ui.label(RichText::new(value).size(20.0).strong().color(color));
        ui.add_space(2.0);
        ui.label(RichText::new(subtitle).size(11.5).color(TEXT_MUTED));
    });
}

fn accent_button(ui: &mut egui::Ui, label: impl Into<String>) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label.into()).strong().color(BG_APP))
            .fill(ACCENT_CYAN)
            .rounding(Rounding::same(7.0))
            .min_size(Vec2::new(0.0, 30.0)),
    )
}

fn danger_or_accent_button(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).strong().color(BG_APP))
            .fill(color)
            .rounding(Rounding::same(7.0))
            .min_size(Vec2::new(0.0, 30.0)),
    )
}

fn secondary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).color(TEXT_PRIMARY))
            .fill(BG_CARD_ALT)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .rounding(Rounding::same(7.0))
            .min_size(Vec2::new(0.0, 30.0)),
    )
}

fn empty_hint(ui: &mut egui::Ui, text: &str) {
    card_frame(ui, |ui| {
        ui.label(RichText::new(text).color(TEXT_MUTED));
    });
}

fn parse_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}
