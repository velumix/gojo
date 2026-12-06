#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod banner;
mod doctor;
mod gui;
mod logging;
mod mcp;
mod platform;
mod protocol;
mod pull;
mod setup;
mod single_instance;
mod studio;
mod supervisor;
mod sync;
mod tools;
mod tray;
mod updater;

use std::process;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use crate::mcp::McpProcess;
use crate::protocol::Registry;
use crate::pull::PullOptions;
use crate::sync::{DiffOptions, PushOptions, WatchSyncOptions};
use crate::tools::{RestoreOptions, RunFileOptions, SearchOptions, SnapshotOptions, TreeOptions};
use crate::updater::UpdaterClient;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = r#"Gojo — Native Rust Roblox Studio Desktop App (the one Gojo version)

Usage:
  gojo                                       Launch the Gojo Desktop App (or MCP stdio proxy when stdin is piped)
  gojo --app [--minimized]                   Launch the Gojo Desktop App (single instance, tray-enabled)
  gojo --mcp                                 Force MCP stdio proxy server mode (launched by MCP clients)
  gojo --watch [--console] [--no-tray]       Legacy alias: open the Desktop App minimized to tray
    --no-auto-update                         Disable periodic GitHub Releases auto-update
  gojo --minimized                           Launch desktop minimized to tray (startup/autostart)

Script sync & IDE tooling:
  gojo pull [dir]                            Pull Studio scripts + Rojo project + luau-lsp sourcemap + *.meta.json
    --services A,B,C  --max-depth N  --studio ID  --no-rojo  --no-sourcemap  --no-meta
  gojo diff [dir]                            Diff local scripts against live Studio
    --services A,B,C  --paths P1,P2  --no-patch  --studio ID
  gojo push [dir]                            Push local script edits back into Studio (Ctrl+Z undoable)
    --dry-run  --delete  --force  --services A,B,C  --paths P1,P2  --studio ID
  gojo sync [dir]                            Live-watch local src/ and push edits to Studio in real time
    --pull-first  --delete  --services A,B,C  --studio ID

Studio inspection, execution & backups:
  gojo tree                                  Compact Studio hierarchy tree & class counts
    --services A,B,C  --max-depth N  --max-nodes N  --class C1,C2  --scripts-only  --studio ID
  gojo search <query>                        Search across all Studio scripts directly in Studio
    --services A,B,C  --case-sensitive  --pattern  --max-results N  --studio ID
  gojo run <file.luau>                       Execute a local .luau file inside Roblox Studio
    --datamodel Edit|Play  --studio ID
  gojo snapshot [dir]                        Save a timestamped backup under .gojo/snapshots/
    --label NAME  --list  --services A,B,C  --studio ID
  gojo restore [dir]                         Restore a snapshot (latest or ID/label) into Studio
    --snapshot ID  --dry-run  --delete  --studio ID

Diagnostics & setup:
  gojo studios                               List connected Roblox Studio instances
  gojo doctor                                Verify mcp.bat, Studio, MCP handshake, tools & client configs
  gojo setup [auto|all|client,...]           Register Gojo in MCP clients (claude, cursor, windsurf, antigravity, codex)
    --dry-run                                Preview config changes without writing files
  gojo logs [--lines N]                      Show recent %LOCALAPPDATA%\Gojo\gojo.log entries (default 60)
  gojo update [--check] [--force]            Check and install the latest Gojo release from GitHub
  gojo --help / --version                    Show help or version
"#;

fn main() {
    updater::cleanup_old_binary();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = detect_mode(&args, platform::is_stdin_pipe());

    if mode != "proxy" && mode != "app" && (mode != "watch" || has_flag(&args, "--console")) {
        platform::attach_parent_console();
    }

    match mode.as_str() {
        "help" => {
            print!("{USAGE}");
            return;
        }
        "version" => {
            println!("gojo {VERSION}");
            return;
        }
        "logs" => {
            run_logs(&args);
            return;
        }
        "setup" => {
            run_setup(&args);
            return;
        }
        "doctor" => {
            run_doctor();
            return;
        }
        "update" => {
            run_update(&args);
            return;
        }
        _ => {}
    }

    let to_stderr = mode == "proxy" || has_flag(&args, "--console");
    logging::configure(to_stderr);

    // The Desktop App is the one interactive Gojo version: enforce a single
    // desktop instance. One-shot helpers (doctor/setup/update/logs/help) and
    // the MCP stdio proxy are exempt so they remain usable while desktop runs.
    let _desktop_guard = match mode.as_str() {
        "app" | "watch" => match single_instance::acquire() {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => {
                let _ = single_instance::focus_existing_window();
                logging::log_line("Gojo Desktop App is already running; focusing existing window");
                println!("Gojo Desktop App is already running.");
                return;
            }
            Err(e) => {
                logging::log_line(format!("Single-instance guard unavailable: {e}"));
                eprintln!("Warning: could not verify single-instance state: {e}");
                None
            }
        },
        _ => None,
    };

    match mode.as_str() {
        "app" => {
            let minimized = has_flag(&args, "--minimized");
            if let Err(e) = gui::launch_desktop_app(VERSION, minimized) {
                logging::log_line(format!("Gojo Desktop App error: {e}"));
                eprintln!("Gojo Desktop App error: {e}");
                process::exit(1);
            }
        }
        "watch" => {
            // `--watch` is a legacy alias: the desktop app owns the tray,
            // supervisor, and updater now — there is no second watcher app.
            let minimized = true;
            if let Err(e) = gui::launch_desktop_app(VERSION, minimized) {
                logging::log_line(format!("Gojo Desktop App error: {e}"));
                eprintln!("Gojo Desktop App error: {e}");
                process::exit(1);
            }
        }
        "pull" => run_pull(&args),
        "diff" => run_diff(&args),
        "push" => run_push(&args),
        "sync" => run_sync(&args),
        "tree" => run_tree(&args),
        "search" => run_search(&args),
        "run" => run_luau_file(&args),
        "snapshot" => run_snapshot(&args),
        "restore" => run_restore(&args),
        "studios" => run_studios(),
        _ => {
            if let Err(e) = mcp::run_stdio_proxy(|proxy| {
                let caller: Arc<dyn protocol::ToolCaller> = proxy;
                Arc::new(Registry::new(vec![
                    Box::new(pull::PullTool::new(Arc::clone(&caller))),
                    Box::new(sync::SyncTools::new(Arc::clone(&caller))),
                    Box::new(tools::StudioToolsHandler::new(caller)),
                ]))
            }) {
                logging::log_line(format!("Gojo MCP proxy stopped: {e}"));
            }
        }
    }
}

fn detect_mode(args: &[String], stdin_is_pipe: bool) -> String {
    if args.is_empty() {
        return if stdin_is_pipe {
            "proxy".into()
        } else {
            "app".into()
        };
    }
    if has_any(args, &["--help", "-h"]) {
        return "help".into();
    }
    if let Some(m) = subcommand_mode(&args[0]) {
        return m.into();
    }

    let mut first: Option<&'static str> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--restore" && (first.is_none() || first == Some("snapshot")) {
            return "restore".into();
        }
        if first.is_none() {
            if let Some(m) = flag_or_subcommand_mode(arg) {
                first = Some(m);
            }
        }
        if takes_flag_value(arg) {
            i += 1;
        }
        i += 1;
    }
    first.unwrap_or(if stdin_is_pipe { "proxy" } else { "app" }).into()
}

fn subcommand_mode(arg: &str) -> Option<&'static str> {
    match arg {
        "help" => Some("help"),
        "version" | "--version" | "-v" => Some("version"),
        "app" | "gui" => Some("app"),
        "mcp" | "proxy" => Some("proxy"),
        "watch" => Some("watch"),
        "pull" => Some("pull"),
        "diff" => Some("diff"),
        "push" => Some("push"),
        "sync" => Some("sync"),
        "tree" => Some("tree"),
        "search" => Some("search"),
        "run" => Some("run"),
        "snapshot" => Some("snapshot"),
        "restore" => Some("restore"),
        "studios" => Some("studios"),
        "doctor" => Some("doctor"),
        "setup" => Some("setup"),
        "logs" => Some("logs"),
        "update" => Some("update"),
        _ => None,
    }
}

fn flag_or_subcommand_mode(arg: &str) -> Option<&'static str> {
    if let Some(m) = subcommand_mode(arg) {
        return Some(m);
    }
    match arg {
        "--app" | "--gui" | "--minimized" => Some("app"),
        "--mcp" | "--proxy" => Some("proxy"),
        "--watch" => Some("watch"),
        "--pull" => Some("pull"),
        "--diff" => Some("diff"),
        "--push" => Some("push"),
        "--sync" => Some("sync"),
        "--tree" => Some("tree"),
        "--search" => Some("search"),
        "--run" => Some("run"),
        "--snapshot" => Some("snapshot"),
        "--restore" => Some("restore"),
        "--studios" => Some("studios"),
        "--doctor" => Some("doctor"),
        "--setup" => Some("setup"),
        "--logs" => Some("logs"),
        "--update" => Some("update"),
        _ => None,
    }
}

fn takes_flag_value(arg: &str) -> bool {
    matches!(
        arg,
        "--services"
            | "--service"
            | "--max-depth"
            | "--depth"
            | "--max-nodes"
            | "--max-results"
            | "--studio"
            | "--studio-id"
            | "-s"
            | "--paths"
            | "--path"
            | "--class"
            | "--classes"
            | "--datamodel"
            | "--datamodel-type"
            | "--label"
            | "-l"
            | "--id"
            | "--lines"
            | "-n"
    )
}

fn start_studio_session() -> McpProcess {
    let proc = match McpProcess::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Could not start Roblox MCP: {e}");
            process::exit(1);
        }
    };
    if let Err(e) = proc.initialize() {
        proc.close();
        eprintln!("Roblox MCP initialize failed: {e}");
        process::exit(1);
    }
    proc
}

fn run_pull(args: &[String]) {
    let output_dir = positional_after(args, "roblox-place", &["--pull", "pull"]);
    let max_depth = int_flag(args, studio::DEFAULT_MAX_DEPTH, &["--max-depth", "--depth"]);
    let studio_id = string_flag(args, "", &["--studio", "--studio-id", "-s"]);
    let services = csv_flag(args, &["--services", "--service"]);

    println!("Gojo: connecting to Roblox Studio MCP to pull workspace into {output_dir}...");
    let proc = start_studio_session();
    let res = pull::pull(
        &proc,
        PullOptions {
            studio_id,
            output_dir,
            services,
            max_depth,
            write_rojo_project: !has_flag(args, "--no-rojo"),
            write_sourcemap: !has_flag(args, "--no-sourcemap"),
            write_metadata: !has_flag(args, "--no-meta"),
        },
    );
    proc.close();
    match res {
        Ok(r) => {
            let msg = pull::format_result(&r);
            logging::log_line(&msg);
            println!("{msg}");
        }
        Err(e) => {
            eprintln!("Gojo pull failed: {e}");
            process::exit(1);
        }
    }
}

fn run_diff(args: &[String]) {
    let project_dir = positional_after(args, "roblox-place", &["--diff", "diff"]);
    let proc = start_studio_session();
    let res = sync::diff(
        &proc,
        DiffOptions {
            studio_id: string_flag(args, "", &["--studio", "--studio-id", "-s"]),
            project_dir,
            services: csv_flag(args, &["--services", "--service"]),
            paths: csv_flag(args, &["--paths", "--path"]),
            max_depth: int_flag(args, studio::DEFAULT_MAX_DEPTH, &["--max-depth", "--depth"]),
            include_patch: !has_flag(args, "--no-patch"),
        },
    );
    proc.close();
    match res {
        Ok(r) => println!("{}", sync::format_diff(&r)),
        Err(e) => {
            eprintln!("Gojo diff failed: {e}");
            process::exit(1);
        }
    }
}

fn run_push(args: &[String]) {
    let project_dir = positional_after(args, "roblox-place", &["--push", "push"]);
    let proc = start_studio_session();
    let res = sync::push(
        &proc,
        PushOptions {
            studio_id: string_flag(args, "", &["--studio", "--studio-id", "-s"]),
            project_dir,
            services: csv_flag(args, &["--services", "--service"]),
            paths: csv_flag(args, &["--paths", "--path"]),
            max_depth: int_flag(args, studio::DEFAULT_MAX_DEPTH, &["--max-depth", "--depth"]),
            dry_run: has_flag(args, "--dry-run"),
            delete: has_flag(args, "--delete"),
            force: has_flag(args, "--force"),
        },
    );
    proc.close();
    match res {
        Ok(r) => {
            let msg = sync::format_push(&r);
            logging::log_line(&msg);
            println!("{msg}");
        }
        Err(e) => {
            eprintln!("Gojo push failed: {e}");
            process::exit(1);
        }
    }
}

fn run_sync(args: &[String]) {
    let project_dir = positional_after(args, "roblox-place", &["--sync", "sync"]);
    let proc = start_studio_session();
    let stop = AtomicBool::new(false);
    let res = sync::watch_sync(
        &stop,
        &proc,
        WatchSyncOptions {
            studio_id: string_flag(args, "", &["--studio", "--studio-id", "-s"]),
            project_dir,
            services: csv_flag(args, &["--services", "--service"]),
            max_depth: int_flag(args, studio::DEFAULT_MAX_DEPTH, &["--max-depth", "--depth"]),
            delete: has_flag(args, "--delete"),
            pull_first: has_flag(args, "--pull-first"),
            poll_interval: Duration::from_millis(400),
        },
        |msg| {
            println!("[sync] {msg}");
            logging::log_line(&msg);
        },
    );
    proc.close();
    if let Err(e) = res {
        eprintln!("Gojo sync failed: {e}");
        process::exit(1);
    }
}

fn run_tree(args: &[String]) {
    let proc = start_studio_session();
    let res = tools::inspect_place_tree(
        &proc,
        TreeOptions {
            studio_id: string_flag(args, "", &["--studio", "--studio-id", "-s"]),
            services: csv_flag(args, &["--services", "--service"]),
            max_depth: int_flag(args, 4, &["--max-depth", "--depth"]),
            max_nodes: int_flag(args, 500, &["--max-nodes"]),
            class_filter: csv_flag(args, &["--class", "--classes"]),
            scripts_only: has_flag(args, "--scripts-only"),
        },
    );
    proc.close();
    match res {
        Ok(r) => println!("{}", tools::format_tree(&r)),
        Err(e) => {
            eprintln!("Gojo tree failed: {e}");
            process::exit(1);
        }
    }
}

fn run_search(args: &[String]) {
    let query = positional_after(args, "", &["--search", "search"]);
    if query.is_empty() {
        eprintln!("Usage: gojo search <query> [--services ...] [--case-sensitive] [--pattern]");
        process::exit(1);
    }
    let proc = start_studio_session();
    let res = tools::search_scripts(
        &proc,
        SearchOptions {
            studio_id: string_flag(args, "", &["--studio", "--studio-id", "-s"]),
            query,
            services: csv_flag(args, &["--services", "--service"]),
            case_sensitive: has_flag(args, "--case-sensitive"),
            use_pattern: has_flag(args, "--pattern"),
            max_results: int_flag(args, 50, &["--max-results"]),
            max_depth: int_flag(args, studio::DEFAULT_MAX_DEPTH, &["--max-depth", "--depth"]),
        },
    );
    proc.close();
    match res {
        Ok(r) => println!("{}", tools::format_search(&r)),
        Err(e) => {
            eprintln!("Gojo search failed: {e}");
            process::exit(1);
        }
    }
}

fn run_luau_file(args: &[String]) {
    let file_path = positional_after(args, "", &["--run", "run"]);
    if file_path.is_empty() {
        eprintln!("Usage: gojo run <file.luau> [--datamodel Edit|Play] [--studio ID]");
        process::exit(1);
    }
    let proc = start_studio_session();
    let res = tools::run_luau_file(
        &proc,
        RunFileOptions {
            studio_id: string_flag(args, "", &["--studio", "--studio-id", "-s"]),
            file_path,
            datamodel_type: string_flag(args, "Edit", &["--datamodel", "--datamodel-type"]),
        },
    );
    proc.close();
    match res {
        Ok(r) => println!("{}", tools::format_run_file(&r)),
        Err(e) => {
            eprintln!("Gojo run failed: {e}");
            process::exit(1);
        }
    }
}

fn run_snapshot(args: &[String]) {
    let project_dir = positional_after(args, ".", &["--snapshot", "snapshot"]);
    if has_flag(args, "--list") {
        match tools::list_snapshots(&project_dir) {
            Ok(snaps) => println!("{}", tools::format_snapshots_list(&snaps)),
            Err(e) => {
                eprintln!("Gojo snapshot list failed: {e}");
                process::exit(1);
            }
        }
        return;
    }
    let proc = start_studio_session();
    let res = tools::create_snapshot(
        &proc,
        SnapshotOptions {
            studio_id: string_flag(args, "", &["--studio", "--studio-id", "-s"]),
            project_dir,
            label: string_flag(args, "", &["--label", "-l"]),
            services: csv_flag(args, &["--services", "--service"]),
            max_depth: int_flag(args, studio::DEFAULT_MAX_DEPTH, &["--max-depth", "--depth"]),
        },
    );
    proc.close();
    match res {
        Ok(meta) => println!(
            "Saved snapshot {} ({} scripts from {:?}) at {}",
            meta.id, meta.scripts, meta.studio_name, meta.path
        ),
        Err(e) => {
            eprintln!("Gojo snapshot failed: {e}");
            process::exit(1);
        }
    }
}

fn run_restore(args: &[String]) {
    let project_dir = positional_after(args, ".", &["--restore", "restore"]);
    let proc = start_studio_session();
    let res = tools::restore_snapshot(
        &proc,
        RestoreOptions {
            studio_id: string_flag(args, "", &["--studio", "--studio-id", "-s"]),
            project_dir,
            snapshot: string_flag(args, "latest", &["--snapshot", "--id"]),
            services: csv_flag(args, &["--services", "--service"]),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            dry_run: has_flag(args, "--dry-run"),
            delete: has_flag(args, "--delete"),
        },
    );
    proc.close();
    match res {
        Ok((push_res, meta)) => {
            println!("Snapshot {}:\n{}", meta.id, sync::format_push(&push_res))
        }
        Err(e) => {
            eprintln!("Gojo restore failed: {e}");
            process::exit(1);
        }
    }
}

fn run_studios() {
    let proc = start_studio_session();
    let res = studio::list_studios(&proc);
    proc.close();
    match res {
        Ok(studios) if studios.is_empty() => println!("No connected Roblox Studio instances."),
        Ok(studios) => {
            println!("Connected Roblox Studios ({}):", studios.len());
            for s in studios {
                println!("  {}  ({})", s.name, s.id);
            }
        }
        Err(e) => {
            eprintln!("Could not list Roblox Studios: {e}");
            process::exit(1);
        }
    }
}

fn run_doctor() {
    let report = doctor::run(VERSION, supervisor::STUDIO_PROCESS_NAME);
    println!("{}", doctor::format_report(&report));
    if report.has_failures() {
        process::exit(1);
    }
}

fn run_setup(args: &[String]) {
    let selector = positional_after(args, "auto", &["--setup", "setup"]);
    let dry_run = has_flag(args, "--dry-run");
    let exe = match std::env::current_exe() {
        Ok(p) => p.display().to_string(),
        Err(e) => {
            eprintln!("Error resolving gojo binary path: {e}");
            process::exit(1);
        }
    };
    let clients = setup::default_clients();
    match setup::configure_clients(&clients, &selector, &exe, dry_run) {
        Ok(results) => println!("{}", setup::format_results(&results, &exe)),
        Err(e) => {
            eprintln!("Setup failed: {e}");
            process::exit(1);
        }
    }
}

fn run_logs(args: &[String]) {
    let limit = int_flag(args, 60, &["--lines", "-n"]);
    match logging::read_tail_lines(limit) {
        Ok((path, lines)) => {
            println!("=== {path} (last {} lines) ===", lines.len());
            println!("{}", lines.join("\n"));
        }
        Err(e) => println!("{e}"),
    }
}

fn run_update(args: &[String]) {
    let check_only = has_flag(args, "--check");
    let force = has_flag(args, "--force");
    let client = UpdaterClient::new(VERSION);

    println!(
        "Checking GitHub ({}) for updates (current: v{VERSION})...",
        updater::DEFAULT_REPO
    );
    let check_res = match client.check(VERSION) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Update check failed: {e}");
            process::exit(1);
        }
    };
    println!("{}", updater::format_check(&check_res));

    if check_only || (!check_res.update_available && !force) {
        return;
    }
    let Some(ref asset) = check_res.selected_asset else {
        eprintln!(
            "Cannot install update automatically: release {} has no Windows asset attached.",
            check_res.release.tag_name
        );
        process::exit(1);
    };
    println!("Downloading {}...", asset.name);
    match client.apply(&check_res, None) {
        Ok(applied) => println!("{}", updater::format_apply(&applied)),
        Err(e) => {
            eprintln!("Update failed: {e}");
            process::exit(1);
        }
    }
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn has_any(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|a| names.iter().any(|n| a == n))
}

fn positional_after(args: &[String], fallback: &str, triggers: &[&str]) -> String {
    for (i, arg) in args.iter().enumerate() {
        if triggers.iter().any(|t| arg == t) {
            if let Some(next) = args.get(i + 1) {
                if !next.starts_with('-') {
                    return next.clone();
                }
            }
        }
    }
    fallback.to_string()
}

fn string_flag(args: &[String], fallback: &str, names: &[&str]) -> String {
    for (i, arg) in args.iter().enumerate() {
        for n in names {
            if arg == n {
                if let Some(val) = args.get(i + 1) {
                    return val.clone();
                }
            }
            let prefix = format!("{n}=");
            if let Some(rest) = arg.strip_prefix(&prefix) {
                return rest.to_string();
            }
        }
    }
    fallback.to_string()
}

fn int_flag(args: &[String], fallback: usize, names: &[&str]) -> usize {
    let raw = string_flag(args, "", names);
    raw.parse::<usize>().ok().filter(|&v| v > 0).unwrap_or(fallback)
}

fn csv_flag(args: &[String], names: &[&str]) -> Vec<String> {
    let raw = string_flag(args, "", names);
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn detect_mode_routes_app_proxy_and_cli_cleanly() {
        assert_eq!(detect_mode(&[], false), "app");
        assert_eq!(detect_mode(&[], true), "proxy");
        assert_eq!(detect_mode(&s(&["--app"]), true), "app");
        assert_eq!(detect_mode(&s(&["--mcp"]), false), "proxy");
        assert_eq!(detect_mode(&s(&["--help"]), false), "help");
        assert_eq!(detect_mode(&s(&["pull", "--help"]), false), "help");
        assert_eq!(detect_mode(&s(&["search", "help"]), false), "search");
        assert_eq!(detect_mode(&s(&["search", "version"]), false), "search");
        assert_eq!(detect_mode(&s(&["--search", "restore"]), false), "search");
        assert_eq!(detect_mode(&s(&["--label", "version", "--snapshot", "."]), false), "snapshot");
        assert_eq!(detect_mode(&s(&["--snapshot", "latest", "--restore", "."]), false), "restore");
        assert_eq!(detect_mode(&s(&["doctor"]), false), "doctor");
    }
}
