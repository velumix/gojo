package doctor

import (
	"context"
	"fmt"
	"os"
	"strings"
	"time"

	"github.com/velumix/gojo/internal/mcp"
	"github.com/velumix/gojo/internal/platform"
	"github.com/velumix/gojo/internal/setup"
	"github.com/velumix/gojo/internal/studio"
	"github.com/velumix/gojo/internal/updater"
)

type Status string

const (
	StatusOK   Status = "OK"
	StatusWarn Status = "WARN"
	StatusFail Status = "FAIL"
)

type Check struct {
	Name   string
	Status Status
	Detail string
}

type Report struct {
	Version string
	Checks  []Check
}

func Run(version string, studioProcessName string) Report {
	report := Report{Version: version}

	exePath, err := os.Executable()
	if err != nil {
		report.Checks = append(report.Checks, Check{"Gojo binary", StatusWarn, err.Error()})
	} else {
		report.Checks = append(report.Checks, Check{"Gojo binary", StatusOK, fmt.Sprintf("%s (v%s)", exePath, version)})
	}

	batPath := mcp.MCPBatPath()
	batOK := false
	if batPath == "" {
		report.Checks = append(report.Checks, Check{"Roblox mcp.bat", StatusFail, "LOCALAPPDATA is not set"})
	} else if _, err := os.Stat(batPath); err != nil {
		report.Checks = append(report.Checks, Check{"Roblox mcp.bat", StatusFail, fmt.Sprintf("missing at %s", batPath)})
	} else {
		batOK = true
		report.Checks = append(report.Checks, Check{"Roblox mcp.bat", StatusOK, batPath})
	}

	studioRunning := platform.IsProcessRunning(studioProcessName)
	if studioRunning {
		report.Checks = append(report.Checks, Check{"Roblox Studio process", StatusOK, studioProcessName + " is running"})
	} else {
		report.Checks = append(report.Checks, Check{"Roblox Studio process", StatusWarn, studioProcessName + " is not running"})
	}

	if batOK {
		proc, err := mcp.Start()
		if err != nil {
			report.Checks = append(report.Checks, Check{"MCP handshake", StatusFail, err.Error()})
		} else {
			defer proc.Close()
			if err := proc.Initialize(); err != nil {
				report.Checks = append(report.Checks, Check{"MCP handshake", StatusFail, err.Error()})
			} else {
				toolNote := "initialized"
				if nativeTools, tErr := proc.ListTools(); tErr == nil {
					toolNote = fmt.Sprintf("initialized (%d native Roblox tools + 8 Gojo tools)", len(nativeTools))
				}
				report.Checks = append(report.Checks, Check{"MCP handshake", StatusOK, toolNote})

				studios, sErr := studio.ListStudios(proc)
				if sErr != nil {
					report.Checks = append(report.Checks, Check{"Connected Studios", StatusWarn, sErr.Error()})
				} else if len(studios) == 0 {
					report.Checks = append(report.Checks, Check{"Connected Studios", StatusWarn, "0 connected Studios (open a place in Roblox Studio)"})
				} else {
					var names []string
					for _, s := range studios {
						names = append(names, fmt.Sprintf("%s [%s]", s.Name, s.ID))
					}
					report.Checks = append(report.Checks, Check{"Connected Studios", StatusOK, fmt.Sprintf("%d connected: %s", len(studios), strings.Join(names, ", "))})
				}
			}
		}
	}

	logPath := platform.LogFilePath()
	if logPath != "" {
		if st, err := os.Stat(logPath); err == nil {
			report.Checks = append(report.Checks, Check{"Gojo log file", StatusOK, fmt.Sprintf("%s (%d bytes)", logPath, st.Size())})
		} else {
			report.Checks = append(report.Checks, Check{"Gojo log file", StatusOK, fmt.Sprintf("%s (will be created on first run)", logPath)})
		}
	}

	clients := setup.DefaultClients()
	configured := 0
	detected := 0
	var clientSummary []string
	for _, c := range clients {
		if c.Configured {
			configured++
			detected++
			clientSummary = append(clientSummary, c.Name+" (configured)")
		} else if c.Exists || c.DirExists {
			detected++
			clientSummary = append(clientSummary, c.Name+" (not configured)")
		}
	}
	if detected == 0 {
		report.Checks = append(report.Checks, Check{"MCP clients", StatusWarn, "no known MCP client configs found; run `gojo --setup all`"})
	} else if configured == 0 {
		report.Checks = append(report.Checks, Check{"MCP clients", StatusWarn, fmt.Sprintf("%s — run `gojo --setup` to register Gojo", strings.Join(clientSummary, ", "))})
	} else {
		report.Checks = append(report.Checks, Check{"MCP clients", StatusOK, strings.Join(clientSummary, ", ")})
	}

	uCtx, uCancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer uCancel()
	uClient := updater.NewClient(version)
	if uRes, err := uClient.Check(uCtx, version); err != nil {
		report.Checks = append(report.Checks, Check{"GitHub updates", StatusWarn, fmt.Sprintf("check failed: %v", err)})
	} else if uRes.UpdateAvailable {
		report.Checks = append(report.Checks, Check{"GitHub updates", StatusWarn, fmt.Sprintf("v%s available (current v%s) — run `gojo --update`", uRes.LatestVersion, uRes.CurrentVersion)})
	} else {
		report.Checks = append(report.Checks, Check{"GitHub updates", StatusOK, fmt.Sprintf("up to date (v%s)", uRes.CurrentVersion)})
	}

	return report
}

func (r Report) HasFailures() bool {
	for _, c := range r.Checks {
		if c.Status == StatusFail {
			return true
		}
	}
	return false
}

func FormatReport(r Report) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Gojo Doctor (v%s)\n", r.Version)
	for _, c := range r.Checks {
		fmt.Fprintf(&b, "  [%-4s] %-22s %s\n", c.Status, c.Name+":", c.Detail)
	}
	return strings.TrimRight(b.String(), "\n")
}
