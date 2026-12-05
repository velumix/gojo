package setup

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestConfigurePreservesExistingServersAndIdempotency(t *testing.T) {
	dir := t.TempDir()
	jsonPath := filepath.Join(dir, "mcp.json")
	tomlPath := filepath.Join(dir, "config.toml")

	// Pre-populate existing JSON with another server
	if err := os.WriteFile(jsonPath, []byte(`{"mcpServers":{"Other":{"command":"other.exe"}}}`), 0o644); err != nil {
		t.Fatal(err)
	}
	// Pre-populate existing TOML
	if err := os.WriteFile(tomlPath, []byte("model = \"o3\"\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	clients := []ClientTarget{
		{ID: "cursor", Name: "Cursor", ConfigPath: jsonPath, Format: FormatJSON},
		{ID: "codex", Name: "Codex", ConfigPath: tomlPath, Format: FormatTOML},
	}
	for i := range clients {
		inspectClient(&clients[i])
	}

	gojoExe := filepath.Join(dir, "gojo.exe")

	// Dry run should not modify files
	dryRes, err := ConfigureClients(clients, "all", gojoExe, true)
	if err != nil {
		t.Fatal(err)
	}
	if len(dryRes) != 2 || dryRes[0].Action != "would_update" || dryRes[1].Action != "would_update" {
		t.Fatalf("unexpected dry run results: %#v", dryRes)
	}

	// Apply real update
	res, err := ConfigureClients(clients, "all", gojoExe, false)
	if err != nil {
		t.Fatal(err)
	}
	if res[0].Action != "updated" || res[1].Action != "updated" {
		t.Fatalf("unexpected apply results: %#v", res)
	}

	// Verify JSON preserved Other and added Gojo
	rawJSON, err := os.ReadFile(jsonPath)
	if err != nil {
		t.Fatal(err)
	}
	var parsed map[string]any
	if err := json.Unmarshal(rawJSON, &parsed); err != nil {
		t.Fatal(err)
	}
	servers := parsed["mcpServers"].(map[string]any)
	if _, ok := servers["Other"]; !ok {
		t.Fatalf("existing MCP server 'Other' was clobbered")
	}
	gojoEntry := servers["Gojo"].(map[string]any)
	if gojoEntry["command"] != gojoExe {
		t.Fatalf("Gojo command = %v, want %v", gojoEntry["command"], gojoExe)
	}

	// Verify TOML preserved model and added [mcp_servers.Gojo]
	rawTOML, err := os.ReadFile(tomlPath)
	if err != nil {
		t.Fatal(err)
	}
	tomlStr := string(rawTOML)
	if !strings.Contains(tomlStr, `model = "o3"`) || !strings.Contains(tomlStr, `[mcp_servers.Gojo]`) {
		t.Fatalf("unexpected TOML:\n%s", tomlStr)
	}

	// Re-inspect and run again -> should report unchanged
	for i := range clients {
		inspectClient(&clients[i])
	}
	res2, err := ConfigureClients(clients, "all", gojoExe, false)
	if err != nil {
		t.Fatal(err)
	}
	if res2[0].Action != "unchanged" || res2[1].Action != "unchanged" {
		t.Fatalf("expected unchanged on second run, got %#v", res2)
	}
}
