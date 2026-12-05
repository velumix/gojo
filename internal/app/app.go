package app

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"syscall"

	"github.com/velumix/gojo/internal/banner"
	"github.com/velumix/gojo/internal/doctor"
	"github.com/velumix/gojo/internal/logging"
	"github.com/velumix/gojo/internal/mcp"
	"github.com/velumix/gojo/internal/platform"
	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/pull"
	"github.com/velumix/gojo/internal/setup"
	"github.com/velumix/gojo/internal/studio"
	"github.com/velumix/gojo/internal/supervisor"
	gosync "github.com/velumix/gojo/internal/sync"
	"github.com/velumix/gojo/internal/tools"
	"github.com/velumix/gojo/internal/tray"
	"github.com/velumix/gojo/internal/updater"
)

const studioProcessName = "RobloxStudioBeta.exe"

const version = "0.2.0"

const usage = `Gojo - Roblox Studio MCP proxy, two-way script sync & Studio CLI

Usage:
  gojo                                       Run as an MCP stdio server (default)
  gojo --watch [--console] [--no-tray]       Watch for Studio with system tray, MCP & GitHub auto-update
    --no-auto-update                         Disable periodic GitHub Releases auto-update in watch mode

Script sync & IDE tooling:
  gojo --pull [dir]                          Pull Studio scripts + Rojo project + luau-lsp sourcemap + *.meta.json
    --services A,B,C                         Services to pull (default: common script services)
    --max-depth N                            Max hierarchy depth (1-25, default 25)
    --studio ID                              Studio id or name substring
    --no-rojo / --no-sourcemap / --no-meta   Skip optional generated files
  gojo --diff [dir]                          Diff local scripts against live Studio
    --services A,B,C  --paths P1,P2  --no-patch  --studio ID
  gojo --push [dir]                          Push local script edits back into Studio (Ctrl+Z undoable)
    --dry-run  --delete  --force  --services A,B,C  --paths P1,P2  --studio ID
  gojo --sync [dir]                          Live-watch local src/ and push edits to Studio in real time
    --pull-first  --delete  --services A,B,C  --studio ID

Studio inspection, execution & backups:
  gojo --tree                                Compact Studio hierarchy tree & class counts
    --services A,B,C  --max-depth N  --max-nodes N  --class C1,C2  --scripts-only  --studio ID
  gojo --search <query>                      Search across all Studio scripts directly in Studio
    --services A,B,C  --case-sensitive  --pattern  --max-results N  --studio ID
  gojo --run <file.luau>                     Execute a local .luau file inside Roblox Studio
    --datamodel Edit|Play  --studio ID
  gojo --snapshot [dir]                      Save a timestamped backup under .gojo/snapshots/
    --label NAME  --list  --services A,B,C  --studio ID
  gojo --restore [dir]                       Restore a snapshot (latest or ID/label) into Studio
    --snapshot ID  --dry-run  --delete  --studio ID

Diagnostics & setup:
  gojo --studios                             List connected Roblox Studio instances
  gojo --doctor                              Verify Roblox mcp.bat, Studio connection, tools & client configs
  gojo --setup [auto|all|client,...]         Register Gojo in MCP clients (claude, cursor, windsurf, antigravity, codex)
    --dry-run                                Preview config changes without writing files
  gojo --logs [--lines N]                    Show recent Gojo log lines (default 60)
  gojo --update [--check] [--force]          Check and install the latest Gojo release from GitHub
  gojo --help / --version                    Show help or version

Tip: Commands also work without leading dashes (e.g. "gojo pull ./place", "gojo push --dry-run", "gojo doctor").
`

func Run(args []string) {
	updater.CleanupOldBinary()

	mode := detectMode(args)
	if mode != "proxy" && mode != "watch" {
		platform.AttachParentConsole()
	} else if mode == "watch" && hasFlag(args, "--console") {
		platform.AttachParentConsole()
	}

	switch mode {
	case "help":
		fmt.Print(usage)
		return
	case "version":
		fmt.Printf("gojo %s\n", version)
		return
	case "logs":
		runLogs(args)
		return
	case "setup":
		runSetup(args)
		return
	case "doctor":
		runDoctor()
		return
	case "update":
		runUpdate(args)
		return
	}

	toConsole := mode != "watch" || hasFlag(args, "--console")
	if mode == "proxy" {
		toConsole = true // stderr only; stdout remains clean JSON-RPC
	}
	closeLog := logging.Configure(toConsole)
	defer closeLog()

	switch mode {
	case "pull":
		runPull(args)
	case "diff":
		runDiff(args)
	case "push":
		runPush(args)
	case "sync":
		runSync(args)
	case "tree":
		runTree(args)
	case "search":
		runSearch(args)
	case "run":
		runLuauFile(args)
	case "snapshot":
		runSnapshot(args)
	case "restore":
		runRestore(args)
	case "studios":
		runStudios()
	case "watch":
		runWatch(args)
	default:
		if err := runProxy(); err != nil && !errors.Is(err, io.EOF) {
			log.Printf("Gojo MCP proxy stopped: %v", err)
		}
	}
}

func detectMode(args []string) string {
	if len(args) == 0 {
		return "proxy"
	}
	if hasAny(args, "--help", "-h", "help") {
		return "help"
	}
	if hasAny(args, "--version", "-v", "version") {
		return "version"
	}
	for _, arg := range args {
		switch arg {
		case "--watch", "watch":
			return "watch"
		case "--pull", "pull":
			return "pull"
		case "--diff", "diff":
			return "diff"
		case "--push", "push":
			return "push"
		case "--sync", "sync":
			return "sync"
		case "--tree", "tree":
			return "tree"
		case "--search", "search":
			return "search"
		case "--run", "run":
			return "run"
		case "--snapshot", "snapshot":
			return "snapshot"
		case "--restore", "restore":
			return "restore"
		case "--studios", "studios":
			return "studios"
		case "--doctor", "doctor":
			return "doctor"
		case "--setup", "setup":
			return "setup"
		case "--logs", "logs":
			return "logs"
		case "--update", "update":
			return "update"
		}
	}
	return "proxy"
}

func startStudioSession() *mcp.Process {
	process, err := mcp.Start()
	if err != nil {
		log.Fatalf("Could not start Roblox MCP: %v", err)
	}
	if err := process.Initialize(); err != nil {
		_ = process.Close()
		log.Fatalf("Roblox MCP initialize failed: %v", err)
	}
	return process
}

func runPull(args []string) {
	outputDir := positionalAfter(args, "roblox-place", "--pull", "pull")
	maxDepth := intFlag(args, studio.DefaultMaxDepth, "--max-depth", "--depth")
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	services := csvFlag(args, "--services", "--service")
	noRojo := hasFlag(args, "--no-rojo")
	noSourcemap := hasFlag(args, "--no-sourcemap")
	noMeta := hasFlag(args, "--no-meta")

	writeRojo := !noRojo
	writeSM := !noSourcemap
	writeMeta := !noMeta

	fmt.Printf("Gojo: connecting to Roblox Studio MCP to pull workspace into %s...\n", outputDir)
	process := startStudioSession()
	defer process.Close()

	result, err := pull.Pull(process, pull.Options{
		StudioID:         studioID,
		OutputDir:        outputDir,
		Services:         services,
		MaxDepth:         maxDepth,
		WriteRojoProject: &writeRojo,
		WriteSourcemap:   &writeSM,
		WriteMetadata:    &writeMeta,
	})
	if err != nil {
		log.Fatalf("Gojo pull failed: %v", err)
	}

	msg := pull.FormatResult(result)
	log.Println(msg)
	fmt.Println(msg)
}

func runDiff(args []string) {
	projectDir := positionalAfter(args, "roblox-place", "--diff", "diff")
	maxDepth := intFlag(args, studio.DefaultMaxDepth, "--max-depth", "--depth")
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	services := csvFlag(args, "--services", "--service")
	paths := csvFlag(args, "--paths", "--path")
	includePatch := !hasFlag(args, "--no-patch")

	process := startStudioSession()
	defer process.Close()

	res, err := gosync.Diff(process, gosync.DiffOptions{
		StudioID:     studioID,
		ProjectDir:   projectDir,
		Services:     services,
		Paths:        paths,
		MaxDepth:     maxDepth,
		IncludePatch: includePatch,
	})
	if err != nil {
		log.Fatalf("Gojo diff failed: %v", err)
	}
	fmt.Println(gosync.FormatDiff(res))
}

func runPush(args []string) {
	projectDir := positionalAfter(args, "roblox-place", "--push", "push")
	maxDepth := intFlag(args, studio.DefaultMaxDepth, "--max-depth", "--depth")
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	services := csvFlag(args, "--services", "--service")
	paths := csvFlag(args, "--paths", "--path")
	dryRun := hasFlag(args, "--dry-run")
	deleteMissing := hasFlag(args, "--delete")
	force := hasFlag(args, "--force")

	process := startStudioSession()
	defer process.Close()

	res, err := gosync.Push(process, gosync.PushOptions{
		StudioID:   studioID,
		ProjectDir: projectDir,
		Services:   services,
		Paths:      paths,
		MaxDepth:   maxDepth,
		DryRun:     dryRun,
		Delete:     deleteMissing,
		Force:      force,
	})
	if err != nil {
		log.Fatalf("Gojo push failed: %v", err)
	}
	msg := gosync.FormatPush(res)
	log.Println(msg)
	fmt.Println(msg)
}

func runSync(args []string) {
	projectDir := positionalAfter(args, "roblox-place", "--sync", "sync")
	maxDepth := intFlag(args, studio.DefaultMaxDepth, "--max-depth", "--depth")
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	services := csvFlag(args, "--services", "--service")
	deleteMissing := hasFlag(args, "--delete")
	pullFirst := hasFlag(args, "--pull-first")

	process := startStudioSession()
	defer process.Close()

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	if err := gosync.Watch(ctx, process, gosync.WatchOptions{
		StudioID:   studioID,
		ProjectDir: projectDir,
		Services:   services,
		MaxDepth:   maxDepth,
		Delete:     deleteMissing,
		PullFirst:  pullFirst,
	}, func(msg string) {
		fmt.Println("[sync]", msg)
		log.Println(msg)
	}); err != nil {
		log.Fatalf("Gojo sync failed: %v", err)
	}
}

func runTree(args []string) {
	maxDepth := intFlag(args, 4, "--max-depth", "--depth")
	maxNodes := intFlag(args, 500, "--max-nodes")
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	services := csvFlag(args, "--services", "--service")
	classes := csvFlag(args, "--class", "--classes")
	scriptsOnly := hasFlag(args, "--scripts-only")

	process := startStudioSession()
	defer process.Close()

	res, err := tools.InspectPlaceTree(process, tools.TreeOptions{
		StudioID:    studioID,
		Services:    services,
		MaxDepth:    maxDepth,
		MaxNodes:    maxNodes,
		ClassFilter: classes,
		ScriptsOnly: scriptsOnly,
	})
	if err != nil {
		log.Fatalf("Gojo tree failed: %v", err)
	}
	fmt.Println(tools.FormatTree(res))
}

func runSearch(args []string) {
	query := positionalAfter(args, "", "--search", "search")
	if query == "" {
		log.Fatalf("Usage: gojo --search <query> [--services ...] [--case-sensitive] [--pattern]")
	}
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	services := csvFlag(args, "--services", "--service")
	caseSensitive := hasFlag(args, "--case-sensitive")
	pattern := hasFlag(args, "--pattern")
	maxResults := intFlag(args, 50, "--max-results")
	maxDepth := intFlag(args, studio.DefaultMaxDepth, "--max-depth", "--depth")

	process := startStudioSession()
	defer process.Close()

	res, err := tools.SearchScripts(process, tools.SearchOptions{
		StudioID:      studioID,
		Query:         query,
		Services:      services,
		CaseSensitive: caseSensitive,
		UsePattern:    pattern,
		MaxResults:    maxResults,
		MaxDepth:      maxDepth,
	})
	if err != nil {
		log.Fatalf("Gojo search failed: %v", err)
	}
	fmt.Println(tools.FormatSearch(res))
}

func runLuauFile(args []string) {
	filePath := positionalAfter(args, "", "--run", "run")
	if filePath == "" {
		log.Fatalf("Usage: gojo --run <file.luau> [--datamodel Edit|Play] [--studio ID]")
	}
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	dm := stringFlag(args, "Edit", "--datamodel", "--datamodel-type")

	process := startStudioSession()
	defer process.Close()

	res, err := tools.RunLuauFile(process, tools.RunFileOptions{
		StudioID:      studioID,
		FilePath:      filePath,
		DataModelType: dm,
	})
	if err != nil {
		log.Fatalf("Gojo run failed: %v", err)
	}
	fmt.Println(tools.FormatRunFile(res))
}

func runSnapshot(args []string) {
	projectDir := positionalAfter(args, ".", "--snapshot", "snapshot")
	label := stringFlag(args, "", "--label", "-l")
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	services := csvFlag(args, "--services", "--service")
	maxDepth := intFlag(args, studio.DefaultMaxDepth, "--max-depth", "--depth")
	listOnly := hasFlag(args, "--list")

	if listOnly {
		snaps, err := tools.ListSnapshots(projectDir)
		if err != nil {
			log.Fatalf("Gojo snapshot list failed: %v", err)
		}
		fmt.Println(tools.FormatSnapshotsList(snaps))
		return
	}

	process := startStudioSession()
	defer process.Close()

	meta, err := tools.CreateSnapshot(process, tools.SnapshotOptions{
		StudioID:   studioID,
		ProjectDir: projectDir,
		Label:      label,
		Services:   services,
		MaxDepth:   maxDepth,
	})
	if err != nil {
		log.Fatalf("Gojo snapshot failed: %v", err)
	}
	fmt.Printf("Saved snapshot %s (%d scripts from %q) at %s\n", meta.ID, meta.Scripts, meta.StudioName, meta.Path)
}

func runRestore(args []string) {
	projectDir := positionalAfter(args, ".", "--restore", "restore")
	snapshotID := stringFlag(args, "latest", "--snapshot", "--id")
	studioID := stringFlag(args, "", "--studio", "--studio-id", "-s")
	services := csvFlag(args, "--services", "--service")
	dryRun := hasFlag(args, "--dry-run")
	deleteMissing := hasFlag(args, "--delete")

	process := startStudioSession()
	defer process.Close()

	pushRes, meta, err := tools.RestoreSnapshot(process, tools.RestoreOptions{
		StudioID:   studioID,
		ProjectDir: projectDir,
		Snapshot:   snapshotID,
		Services:   services,
		DryRun:     dryRun,
		Delete:     deleteMissing,
	})
	if err != nil {
		log.Fatalf("Gojo restore failed: %v", err)
	}
	fmt.Printf("Snapshot %s:\n%s\n", meta.ID, gosync.FormatPush(pushRes))
}

func runStudios() {
	process := startStudioSession()
	defer process.Close()

	studios, err := studio.ListStudios(process)
	if err != nil {
		log.Fatalf("Could not list Roblox Studios: %v", err)
	}
	if len(studios) == 0 {
		fmt.Println("No connected Roblox Studio instances.")
		return
	}
	fmt.Printf("Connected Roblox Studios (%d):\n", len(studios))
	for _, s := range studios {
		fmt.Printf("  %s  (%s)\n", s.Name, s.ID)
	}
}

func runDoctor() {
	report := doctor.Run(version, studioProcessName)
	fmt.Println(doctor.FormatReport(report))
	if report.HasFailures() {
		os.Exit(1)
	}
}

func runSetup(args []string) {
	selector := positionalAfter(args, "auto", "--setup", "setup")
	dryRun := hasFlag(args, "--dry-run")
	exe, err := os.Executable()
	if err != nil {
		fmt.Fprintf(os.Stderr, "Error resolving gojo binary path: %v\n", err)
		os.Exit(1)
	}
	clients := setup.DefaultClients()
	results, err := setup.ConfigureClients(clients, selector, exe, dryRun)
	if err != nil {
		fmt.Fprintf(os.Stderr, "Setup failed: %v\n", err)
		os.Exit(1)
	}
	fmt.Println(setup.FormatResults(results, exe))
}

func runLogs(args []string) {
	logPath := platform.LogFilePath()
	if logPath == "" {
		fmt.Println("LOCALAPPDATA is not set.")
		return
	}
	data, err := os.ReadFile(logPath)
	if err != nil {
		fmt.Printf("Log file %s could not be read: %v\n", logPath, err)
		return
	}
	lines := strings.Split(strings.ReplaceAll(string(data), "\r\n", "\n"), "\n")
	if len(lines) > 0 && lines[len(lines)-1] == "" {
		lines = lines[:len(lines)-1]
	}
	limit := intFlag(args, 60, "--lines", "-n")
	if limit > 0 && len(lines) > limit {
		lines = lines[len(lines)-limit:]
	}
	fmt.Printf("=== %s (last %d lines) ===\n", logPath, len(lines))
	fmt.Println(strings.Join(lines, "\n"))
}

func runUpdate(args []string) {
	checkOnly := hasFlag(args, "--check")
	force := hasFlag(args, "--force")

	ctx := context.Background()
	client := updater.NewClient(version)

	fmt.Printf("Checking GitHub (%s) for updates (current: v%s)...\n", updater.DefaultRepo, version)
	checkRes, err := client.Check(ctx, version)
	if err != nil {
		fmt.Fprintf(os.Stderr, "Update check failed: %v\n", err)
		os.Exit(1)
	}
	fmt.Println(updater.FormatCheck(checkRes))

	if checkOnly {
		return
	}
	if !checkRes.UpdateAvailable && !force {
		return
	}
	if checkRes.SelectedAsset == nil {
		fmt.Fprintf(os.Stderr, "Cannot install update automatically: release %s has no Windows asset attached.\n", checkRes.Release.TagName)
		os.Exit(1)
	}

	fmt.Printf("Downloading %s...\n", checkRes.SelectedAsset.Name)
	applyRes, err := client.Apply(ctx, checkRes, "")
	if err != nil {
		fmt.Fprintf(os.Stderr, "Update failed: %v\n", err)
		os.Exit(1)
	}
	fmt.Println(updater.FormatApply(applyRes))
}

func runWatch(args []string) {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	var trayIcon *tray.Icon
	var triggerUpdate func()

	if !hasFlag(args, "--no-auto-update") {
		restartArgs := []string{"--watch"}
		if hasFlag(args, "--console") {
			restartArgs = append(restartArgs, "--console")
		}
		if hasFlag(args, "--no-tray") {
			restartArgs = append(restartArgs, "--no-tray")
		}
		triggerUpdate = updater.StartBackgroundLoop(ctx, updater.WatchOptions{
			CurrentVersion: version,
			RestartArgs:    restartArgs,
			OnStatus: func(status string) {
				if trayIcon != nil {
					trayIcon.SetStatus(status)
				}
			},
			OnRestart: stop,
		})
	}

	if !hasFlag(args, "--no-tray") {
		trayIcon = tray.Start("Starting...", stop, triggerUpdate)
		defer trayIcon.Close()
	}

	log.Printf("Gojo watcher v%s started; watching for %s", version, studioProcessName)
	supervisor.Run(ctx, supervisor.Config{
		StudioProcessName: studioProcessName,
		Connect:           connectStudio,
		OnStatus: func(status string) {
			if trayIcon != nil {
				trayIcon.SetStatus(status)
			}
		},
	})
	log.Println("Gojo watcher stopped")
}

func runProxy() error {
	process, err := mcp.Start()
	if err != nil {
		return err
	}
	defer func() {
		_ = process.Close()
		log.Println("Gojo MCP proxy stopped")
	}()

	proxy := mcp.NewProxy(process, nil)
	proxy.SetProcessFactory(mcp.Start)

	registry := protocol.NewRegistry(
		pull.NewToolWithCaller(proxy),
		gosync.NewTools(proxy),
		tools.NewHandler(proxy),
	)
	proxy.SetHandler(registry)

	log.Printf("Gojo MCP proxy v%s started (%d local Gojo tools registered)", version, len(registry.Definitions()))
	return proxy.Run(os.Stdin, os.Stdout)
}

func connectStudio() (*mcp.Process, string, error) {
	process, err := mcp.Start()
	if err != nil {
		return nil, "", err
	}
	if err := process.Initialize(); err != nil {
		_ = process.Close()
		return nil, "", err
	}
	placeName, err := banner.PrintWithTarget(process)
	if err != nil {
		log.Printf("Studio banner skipped: %v", err)
	} else {
		log.Printf("Studio banner printed (%s)", placeName)
	}
	process.Drain()
	log.Println("Roblox MCP connected")
	return process, placeName, nil
}

func hasFlag(args []string, name string) bool {
	for _, arg := range args {
		if arg == name {
			return true
		}
	}
	return false
}

func hasAny(args []string, names ...string) bool {
	for _, arg := range args {
		for _, n := range names {
			if arg == n {
				return true
			}
		}
	}
	return false
}

func positionalAfter(args []string, fallback string, triggers ...string) string {
	for i, arg := range args {
		for _, trig := range triggers {
			if arg == trig && i+1 < len(args) && !strings.HasPrefix(args[i+1], "-") {
				return args[i+1]
			}
		}
	}
	return fallback
}

func stringFlag(args []string, fallback string, names ...string) string {
	for i, arg := range args {
		for _, n := range names {
			if arg == n && i+1 < len(args) {
				return args[i+1]
			}
			if strings.HasPrefix(arg, n+"=") {
				return strings.TrimPrefix(arg, n+"=")
			}
		}
	}
	return fallback
}

func intFlag(args []string, fallback int, names ...string) int {
	raw := stringFlag(args, "", names...)
	if raw == "" {
		return fallback
	}
	if v, err := strconv.Atoi(raw); err == nil && v > 0 {
		return v
	}
	return fallback
}

func csvFlag(args []string, names ...string) []string {
	raw := stringFlag(args, "", names...)
	if raw == "" {
		return nil
	}
	var out []string
	for _, item := range strings.Split(raw, ",") {
		if trimmed := strings.TrimSpace(item); trimmed != "" {
			out = append(out, trimmed)
		}
	}
	return out
}
