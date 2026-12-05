# Gojo

Gojo is a lightweight, zero-dependency Windows MCP proxy, two-way Luau script sync engine, and CLI toolkit for Roblox Studio's built-in MCP server.

When an MCP client launches `gojo.exe`, Gojo proxies Roblox Studio's native MCP tools over stdio, automatically reconnects if Studio restarts mid-session, supports both numeric and string JSON-RPC IDs, and registers 8 built-in Gojo tools directly alongside Studio's tools.

In `--watch` mode, Gojo runs in the Windows system tray, watches for `RobloxStudioBeta.exe`, connects to `%LOCALAPPDATA%\Roblox\mcp.bat`, prints a branded status banner in Studio Output, automatically checks GitHub Releases for updates (with SHA-256 verification and atomic self-replacement), and gives quick tray access to live status, MCP config copy, update checks, and logs.

## Quick setup

Auto-register Gojo in detected MCP clients (Claude Desktop, Claude Code, Cursor, Windsurf, Antigravity, Codex CLI):

```powershell
gojo --setup --dry-run    # preview changes
gojo --setup              # update detected clients (backs up existing configs as .gojo.bak)
gojo --setup cursor,codex # target specific clients
gojo --doctor             # verify mcp.bat, Studio process, MCP handshake, tools & clients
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
| `pull_roblox_scripts` | Bulk-exports `Script`, `LocalScript`, and `ModuleScript` sources into `src/`, plus `place.json`, Rojo `default.project.json`, `luau-lsp` `sourcemap.json` (including non-script folders, remotes, models, GUIs, values), and `*.meta.json` (`Enabled`, `RunContext`, attributes, tags). |
| `diff_roblox_scripts` | Compares local `.luau` files & metadata against live Studio scripts with optional inline diff snippets. |
| `push_roblox_scripts` | Pushes local edits/additions (and optional deletions) back into Studio. Creates missing parent folders, applies `.meta.json`, chunks oversized scripts safely, and wraps mutations in `ChangeHistoryService` so **Ctrl+Z** in Studio undoes cleanly. |
| `inspect_place_tree` | Returns a compact indented hierarchy tree with class names, child counts, script line counts, and class histogram. |
| `search_roblox_scripts` | Searches across all Studio scripts directly inside Studio (literal or Luau pattern, case-sensitive or insensitive) without pulling the whole place first. |
| `run_luau_file` | Executes a local `.luau` / `.lua` file from disk inside Studio (`Edit` or `Play` DataModel) and returns its output. |
| `snapshot_roblox_scripts` | Saves timestamped backup snapshots under `.gojo/snapshots/` (or lists existing snapshots with `list_only: true`). |
| `restore_roblox_scripts` | Restores a saved snapshot (`"latest"`, snapshot ID, or label) back into Studio with `dry_run` preview and undo support. |

## CLI usage

Every command works with `--flag` syntax or subcommand syntax:

```powershell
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

# Watcher, auto-updates, diagnostics & setup
gojo --watch                  # background watcher with Windows system tray & GitHub auto-updates
gojo --watch --no-tray        # watcher without tray icon
gojo --watch --no-auto-update # disable background GitHub update checks
gojo update --check           # check GitHub Releases without installing
gojo update                   # download, SHA-256 verify, and replace gojo.exe in place
gojo studios                  # list connected Roblox Studio instances
gojo doctor                   # end-to-end health check
gojo setup auto               # configure detected MCP clients
gojo logs --lines 80          # inspect recent %LOCALAPPDATA%\Gojo\gojo.log entries
gojo --help
```

Instance names containing dots (for example `haedrix_react@17.3.10`) stay a single folder, and same-name siblings of different classes (a `Script` and a `LocalScript` both named `Boot`) are both preserved.

## Package layout

- `internal/app` — CLI routing, MCP proxy startup, and watcher wiring
- `internal/protocol` — JSON-RPC 2.0 message types (string & numeric IDs) and multi-tool `Registry`
- `internal/mcp` — `mcp.bat` process runner and auto-reconnecting stdio `Proxy`
- `internal/studio` — Shared Studio discovery, retry, and Luau encoding helpers
- `internal/pull` — Chunked bulk script pull, Rojo `default.project.json`, `sourcemap.json`, and `*.meta.json`
- `internal/sync` — Local workspace scanner, Studio diff, undoable batch/chunked push, and live file watcher
- `internal/tools` — `inspect_place_tree`, `search_roblox_scripts`, `run_luau_file`, `snapshot`/`restore`
- `internal/doctor` — End-to-end diagnostics
- `internal/setup` — Safe MCP client auto-configuration with `.gojo.bak` backups
- `internal/tray` — Native Win32 system tray icon & context menu (zero external dependencies)
- `internal/updater` — GitHub Releases auto-updater with semver comparison, SHA-256 verification, and safe Windows self-replacement
- `internal/supervisor`, `internal/banner`, `internal/platform`, `internal/logging`

## Windows installer

To build the installer, install Go 1.22+ and Inno Setup 6, then run:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\build-installer.ps1 -Version 0.2.0
```

The installer is written to `dist\Gojo-Setup-0.2.0-win64.exe`.

## Install automatic startup from source

```powershell
.\install.ps1
```

This builds a hidden `gojo.exe` and adds a per-user Windows Startup shortcut for `gojo.exe --watch`. To remove automatic startup:

```powershell
.\uninstall.ps1
```

Logs are written to `%LOCALAPPDATA%\Gojo\gojo.log`.

## Development

```powershell
go test -v ./...
go vet ./...
go run . --doctor
go run . --watch --console
```
