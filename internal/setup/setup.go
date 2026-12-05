package setup

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

type ClientFormat string

const (
	FormatJSON ClientFormat = "json"
	FormatTOML ClientFormat = "toml"
)

type ClientTarget struct {
	ID         string
	Name       string
	ConfigPath string
	Format     ClientFormat
	Exists     bool
	DirExists  bool
	Configured bool
	CurrentCmd string
}

type ConfigureResult struct {
	Target  ClientTarget
	Action  string // "updated", "created", "unchanged", "would_update", "would_create", "skipped"
	Backup  string
	Message string
}

// DefaultClients returns the well-known Windows MCP client configuration paths.
func DefaultClients() []ClientTarget {
	home, _ := os.UserHomeDir()
	appData := os.Getenv("APPDATA")

	var targets []ClientTarget
	add := func(id, name, path string, format ClientFormat) {
		if path == "" {
			return
		}
		t := ClientTarget{
			ID:         id,
			Name:       name,
			ConfigPath: path,
			Format:     format,
		}
		inspectClient(&t)
		targets = append(targets, t)
	}

	if appData != "" {
		add("claude-desktop", "Claude Desktop", filepath.Join(appData, "Claude", "claude_desktop_config.json"), FormatJSON)
	}
	if home != "" {
		add("claude-code", "Claude Code", filepath.Join(home, ".claude.json"), FormatJSON)
		add("cursor", "Cursor", filepath.Join(home, ".cursor", "mcp.json"), FormatJSON)
		add("windsurf", "Windsurf", filepath.Join(home, ".codeium", "windsurf", "mcp_config.json"), FormatJSON)
		add("antigravity", "Antigravity", filepath.Join(home, ".gemini", "antigravity", "mcp_config.json"), FormatJSON)
		add("codex", "Codex CLI", filepath.Join(home, ".codex", "config.toml"), FormatTOML)
	}
	return targets
}

func inspectClient(t *ClientTarget) {
	if _, err := os.Stat(filepath.Dir(t.ConfigPath)); err == nil {
		t.DirExists = true
	}
	data, err := os.ReadFile(t.ConfigPath)
	if err != nil {
		return
	}
	t.Exists = true

	switch t.Format {
	case FormatJSON:
		var root map[string]any
		if json.Unmarshal(data, &root) != nil {
			return
		}
		servers, ok := root["mcpServers"].(map[string]any)
		if !ok {
			return
		}
		for key, val := range servers {
			if strings.EqualFold(key, "gojo") {
				t.Configured = true
				if entry, ok := val.(map[string]any); ok {
					if cmd, ok := entry["command"].(string); ok {
						t.CurrentCmd = cmd
					}
				}
				return
			}
		}
	case FormatTOML:
		text := string(data)
		re := regexp.MustCompile(`(?im)^\s*\[mcp_servers\.gojo\]\s*$`)
		if loc := re.FindStringIndex(text); loc != nil {
			t.Configured = true
			rest := text[loc[1]:]
			nextSection := regexp.MustCompile(`(?m)^\s*\[`).FindStringIndex(rest)
			section := rest
			if nextSection != nil {
				section = rest[:nextSection[0]]
			}
			cmdRe := regexp.MustCompile(`(?m)^\s*command\s*=\s*"([^"]*)"`)
			if m := cmdRe.FindStringSubmatch(section); len(m) > 1 {
				t.CurrentCmd = strings.ReplaceAll(m[1], `\\`, `\`)
			}
		}
	}
}

// ConfigureClients merges Gojo's MCP server entry into the selected clients.
// selector can be "auto" (existing clients), "all", or comma-separated client IDs.
func ConfigureClients(clients []ClientTarget, selector string, gojoPath string, dryRun bool) ([]ConfigureResult, error) {
	if strings.TrimSpace(gojoPath) == "" {
		exe, err := os.Executable()
		if err != nil {
			return nil, fmt.Errorf("resolve gojo executable: %w", err)
		}
		gojoPath = exe
	}
	gojoPath, _ = filepath.Abs(gojoPath)

	selector = strings.TrimSpace(strings.ToLower(selector))
	if selector == "" {
		selector = "auto"
	}

	var wanted []ClientTarget
	switch selector {
	case "all":
		wanted = append(wanted, clients...)
	case "auto":
		for _, c := range clients {
			if c.Exists || c.DirExists {
				wanted = append(wanted, c)
			}
		}
	default:
		req := make(map[string]bool)
		for _, tok := range strings.Split(selector, ",") {
			if t := strings.TrimSpace(tok); t != "" {
				req[t] = true
				if t == "claude" {
					req["claude-desktop"] = true
					req["claude-code"] = true
				}
			}
		}
		for _, c := range clients {
			if req[strings.ToLower(c.ID)] {
				wanted = append(wanted, c)
			}
		}
		if len(wanted) == 0 {
			var known []string
			for _, c := range clients {
				known = append(known, c.ID)
			}
			return nil, fmt.Errorf("no matching MCP client %q (valid: auto, all, %s)", selector, strings.Join(known, ", "))
		}
	}

	var results []ConfigureResult
	for _, target := range wanted {
		res, err := configureOne(target, gojoPath, dryRun)
		if err != nil {
			results = append(results, ConfigureResult{
				Target:  target,
				Action:  "error",
				Message: err.Error(),
			})
			continue
		}
		results = append(results, res)
	}
	return results, nil
}

func configureOne(target ClientTarget, gojoPath string, dryRun bool) (ConfigureResult, error) {
	if target.Configured && strings.EqualFold(filepath.Clean(target.CurrentCmd), filepath.Clean(gojoPath)) {
		return ConfigureResult{
			Target:  target,
			Action:  "unchanged",
			Message: "already configured with " + gojoPath,
		}, nil
	}

	var updated []byte
	var err error
	switch target.Format {
	case FormatJSON:
		updated, err = mergeJSONConfig(target.ConfigPath, gojoPath)
	case FormatTOML:
		updated, err = mergeTOMLConfig(target.ConfigPath, gojoPath)
	default:
		return ConfigureResult{}, fmt.Errorf("unsupported config format %s", target.Format)
	}
	if err != nil {
		return ConfigureResult{}, err
	}

	if dryRun {
		action := "would_create"
		if target.Exists {
			action = "would_update"
		}
		return ConfigureResult{
			Target:  target,
			Action:  action,
			Message: target.ConfigPath,
		}, nil
	}

	if err := os.MkdirAll(filepath.Dir(target.ConfigPath), 0o755); err != nil {
		return ConfigureResult{}, fmt.Errorf("create config directory: %w", err)
	}

	backupPath := ""
	if target.Exists {
		if existing, rErr := os.ReadFile(target.ConfigPath); rErr == nil {
			backupPath = target.ConfigPath + ".gojo.bak"
			_ = os.WriteFile(backupPath, existing, 0o644)
		}
	}

	if err := os.WriteFile(target.ConfigPath, updated, 0o644); err != nil {
		return ConfigureResult{}, fmt.Errorf("write %s: %w", target.ConfigPath, err)
	}

	action := "created"
	if target.Exists {
		action = "updated"
	}
	return ConfigureResult{
		Target:  target,
		Action:  action,
		Backup:  backupPath,
		Message: target.ConfigPath,
	}, nil
}

func mergeJSONConfig(path string, gojoPath string) ([]byte, error) {
	root := make(map[string]any)
	if raw, err := os.ReadFile(path); err == nil && len(strings.TrimSpace(string(raw))) > 0 {
		if err := json.Unmarshal(raw, &root); err != nil {
			return nil, fmt.Errorf("parse existing JSON %s: %w", path, err)
		}
	}
	servers, ok := root["mcpServers"].(map[string]any)
	if !ok || servers == nil {
		servers = make(map[string]any)
	}
	servers["Gojo"] = map[string]any{
		"command": gojoPath,
	}
	root["mcpServers"] = servers

	out, err := json.MarshalIndent(root, "", "  ")
	if err != nil {
		return nil, err
	}
	return append(out, '\n'), nil
}

func mergeTOMLConfig(path string, gojoPath string) ([]byte, error) {
	escaped := strings.ReplaceAll(gojoPath, `\`, `\\`)
	block := fmt.Sprintf("[mcp_servers.Gojo]\ncommand = %q\n", escaped)
	// fmt.Sprintf %q double-escapes backslashes; construct clean TOML string directly:
	block = "[mcp_servers.Gojo]\ncommand = \"" + escaped + "\"\n"

	raw, err := os.ReadFile(path)
	if err != nil {
		if os.IsNotExist(err) {
			return []byte(block), nil
		}
		return nil, err
	}
	text := string(raw)
	re := regexp.MustCompile(`(?ims)^\s*\[mcp_servers\.gojo\]\s*\r?\n(?:[^\[]*)`)
	if re.MatchString(text) {
		updated := re.ReplaceAllString(text, block+"\n")
		return []byte(strings.TrimRight(updated, "\r\n") + "\n"), nil
	}
	trimmed := strings.TrimRight(text, "\r\n")
	if trimmed == "" {
		return []byte(block), nil
	}
	return []byte(trimmed + "\n\n" + block), nil
}

func MCPConfigSnippet(gojoPath string) string {
	snippet := map[string]any{
		"mcpServers": map[string]any{
			"Gojo": map[string]any{
				"command": gojoPath,
			},
		},
	}
	data, _ := json.MarshalIndent(snippet, "", "  ")
	return string(data)
}

func FormatResults(results []ConfigureResult, gojoPath string) string {
	if len(results) == 0 {
		return "No existing MCP client configs detected. Run `gojo --setup all` or copy this snippet:\n\n" + MCPConfigSnippet(gojoPath)
	}
	var b strings.Builder
	fmt.Fprintf(&b, "Gojo MCP setup (command: %s):\n", gojoPath)
	for _, r := range results {
		fmt.Fprintf(&b, "  [%s] %s — %s", strings.ToUpper(r.Action), r.Target.Name, r.Message)
		if r.Backup != "" {
			fmt.Fprintf(&b, " (backup: %s)", filepath.Base(r.Backup))
		}
		b.WriteByte('\n')
	}
	return strings.TrimRight(b.String(), "\n")
}
