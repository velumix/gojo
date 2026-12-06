# Gojo

Gojo is a standalone, native **Rust** desktop application, zero-runtime Windows MCP proxy, two-way Luau script sync engine, and CLI toolkit for Roblox Studio's built-in MCP server.

- **Standalone Desktop App**: Double-click `gojo.exe` (or run `gojo --app`) to launch the GPU-accelerated native Rust desktop app (`eframe`/`egui`) with a live Studio connection dashboard, two-way sync + inline diff viewer, collapsible Place Explorer, live Studio Script Search, Luau runner, Snapshot manager, 1-click MCP Client Setup, Doctor diagnostics, GitHub auto-updater, and Windows system tray integration.
- **Drop-In MCP Server**: When an MCP client (Claude Desktop, Claude Code, Cursor, Windsurf, Antigravity, Codex CLI) launches `gojo.exe` over piped stdio (or with `gojo --mcp`), Gojo automatically enters headless MCP proxy mode, forwards all native Roblox Studio MCP tools, auto-reconnects if Studio restarts mid-session, supports both numeric and string JSON-RPC IDs, and registers 8 built-in Gojo tools alongside Studio's native tools.
- **Background Tray Watcher**: `gojo --watch` runs quietly in the Windows system tray, detects `RobloxStudioBeta.exe` via native Win32 APIs (zero subprocess polling), connects to `%LOCALAPPDATA%\Roblox\mcp.bat`, prints the branded Gojo status banner in Studio Output (with automatic startup retry), checks GitHub Releases for updates with SHA-256 verification and atomic self-replacement, and lets you open the Desktop App or copy your MCP config right from the tray.

## Quick setup

Auto-register Gojo in detected MCP clients (Claude Desktop, Claude Code, Cursor, Windsurf, Antigravity, Codex CLI):

```powershell
gojo setup --dry-run    # preview changes
gojo setup              # update detected clients (backs up existing configs as .gojo.bak)
gojo setup cursor,codex # target specific clients
gojo doctor             # verify mcp.bat, Studio process, MCP handshake, tools & clients
```

Manual MCP configuration:

```json
{
  "mcpServers": {
    "Gojo": {
      "command": "C:\\Users\\YOUR_NAME\\AppData\\Local\\Programs\\Gojo\\gojo.exe"
    }
  }
}
```

## Built-in Gojo MCP tools

Gojo forwards all native Roblox Studio MCP tools and exposes 8 additional local tools:

| Tool | What it does |
| --- | --- |
| `pull_roblox_scripts` | Bulk-exports `Script`, `LocalScript`, and `ModuleScript` sources into `src/`, plus `place.json`, Rojo `default.project.json`, `luau-lsp` `sourcemap.json`, and `*.meta.json` (`Enabled`, `RunContext`, attributes, tags). |
| `diff_roblox_scripts` | Compares local `.luau` files & metadata against live Studio scripts with inline diff snippets. |
| `push_roblox_scripts` | Pushes local edits/additions (and optional deletions) back into Studio. Creates missing parent folders, applies `.meta.json`, chunks oversized scripts safely, and wraps mutations in `ChangeHistoryService` so **Ctrl+Z** in Studio undoes cleanly. |
| `inspect_place_tree` | Returns a compact indented hierarchy tree with class names, child counts, script line counts, and class histogram. |
| `search_roblox_scripts` | Searches across all Studio scripts directly inside Studio (literal or Luau pattern, case-sensitive or insensitive). |
| `run_luau_file` | Executes a local `.luau` / `.lua` file from disk inside Studio (`Edit` or `Play` DataModel) and returns its output. |
| `snapshot_roblox_scripts` | Saves timestamped backup snapshots under `.gojo/snapshots/` (or lists existing snapshots with `list_only: true`). |
| `restore_roblox_scripts` | Restores a saved snapshot (`"latest"`, snapshot ID, or label) back into Studio with `dry_run` preview and undo support. |

## CLI usage

Every command works with subcommand syntax or `--flag` syntax:

```powershell
# Desktop app, MCP server & tray watcher
gojo                                    # opens Desktop App (or MCP proxy if stdin is piped)
gojo --app                              # force standalone Rust Desktop App
gojo --mcp                              # force headless MCP stdio proxy
gojo --watch                            # background tray watcher & GitHub auto-updates

# Two-way script sync & IDE tooling
gojo pull ./roblox-place --services ReplicatedStorage,ServerScriptService --max-depth 25
gojo diff ./roblox-place
gojo push ./roblox-place --dry-run
gojo push ./roblox-place
gojo sync ./roblox-place --pull-first   # live file-watcher sync (zero Studio plugin required)

# Studio inspection, search, execution & backups
gojo tree --max-depth 4 --scripts-only
gojo search "RemoteEvent" --services ReplicatedStorage,ServerScriptService
gojo run ./scripts/verify.luau --datamodel Edit
gojo snapshot . --label before-refactor
gojo snapshot . --list
gojo restore . --snapshot latest --dry-run

# Auto-updates, diagnostics & setup
gojo update --check
gojo update
gojo studios
gojo doctor
gojo setup auto
gojo logs --lines 80
gojo --help
```

## Architecture (`src/`)

- `src/main.rs` — Smart entrypoint (Desktop App / MCP stdio / CLI / tray watcher) & flag routing
- `src/gui.rs` — Native Rust desktop application (`eframe`/`egui`) with 7 views & dark Studio theme
- `src/tray.rs` — Native Windows system tray icon & menu (`tray-icon` + embedded PNG icon)
- `src/protocol.rs` — JSON-RPC 2.0 message types (string & numeric IDs) and multi-tool `Registry`
- `src/mcp.rs` — `mcp.bat` process runner and auto-reconnecting stdio `McpProxy`
- `src/studio.rs` — Shared Studio discovery, retry, and Luau encoding helpers
- `src/pull.rs` — Chunked bulk script pull, Rojo `default.project.json`, `sourcemap.json`, and `*.meta.json`
- `src/sync.rs` — Local workspace scanner, Studio diff, undoable batch/chunked push, and live file watcher
- `src/tools.rs` — `inspect_place_tree`, `search_roblox_scripts`, `run_luau_file`, `snapshot` / `restore`
- `src/doctor.rs` — End-to-end 8-point diagnostics
- `src/setup.rs` — Safe MCP client auto-configuration with `.gojo.bak` backups
- `src/updater.rs` — GitHub Releases auto-updater with semver comparison, SHA-256 verification, and atomic Windows self-replacement
- `src/supervisor.rs`, `src/banner.rs`, `src/platform.rs`, `src/logging.rs`

## Development & Release Build

Requires Rust 1.80+ (`x86_64-pc-windows-msvc`):

```powershell
cargo test
cargo build --release
.\install.ps1                                              # build, install to %LOCALAPPDATA%\Programs\Gojo, enable Startup watcher
powershell -ExecutionPolicy Bypass -File .\build-installer.ps1 -Version 0.3.0
```

Logs are written to `%LOCALAPPDATA%\Gojo\gojo.log`.
