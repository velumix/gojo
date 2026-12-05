package pull

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/velumix/gojo/internal/protocol"
)

type fakeCaller struct{}

func (fakeCaller) CallTool(name string, arguments map[string]any) (protocol.ToolResult, error) {
	switch name {
	case "list_roblox_studios":
		return protocol.TextResult(`{"studios":[{"id":"studio-1","name":"Test Place"}]}`, false), nil
	case "execute_luau":
		code, _ := arguments["code"].(string)
		if strings.Contains(code, "servicesOut") {
			return protocol.TextResult(`{"services":[{"name":"ServerScriptService","className":"ServerScriptService","children":[{"name":"Remotes","className":"Folder","children":[{"name":"Ping","className":"RemoteEvent"}]},{"name":"Main","className":"Script","children":[{"name":"Config","className":"ModuleScript"}]}]}]}`, false), nil
		}
		return protocol.TextResult(`{"total":2,"offset":0,"scripts":[{"className":"Script","path":["ServerScriptService","Main"],"source":"print('main')\nreturn true","hasChildren":true,"sourceOffset":0,"sourceLength":25,"complete":true,"enabled":false,"runContext":"Client","attributes":{"Version":2},"tags":["Core"]},{"className":"ModuleScript","path":["ServerScriptService","Main","Config"],"source":"return {Enabled = true}","hasChildren":false,"sourceOffset":0,"sourceLength":23,"complete":true}]}`, false), nil
	default:
		return protocol.ToolResult{}, nil
	}
}

func TestPullWritesMappedScriptsRojoSourcemapAndMeta(t *testing.T) {
	outputDir := t.TempDir()
	result, err := Pull(fakeCaller{}, Options{
		OutputDir: outputDir,
		Services:  []string{"ServerScriptService"},
		MaxDepth:  10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if result.Scripts != 2 {
		t.Fatalf("scripts = %d, want 2", result.Scripts)
	}
	if result.MetadataFiles != 1 {
		t.Fatalf("metadata files = %d, want 1", result.MetadataFiles)
	}
	if !result.RojoProject {
		t.Fatalf("expected RojoProject = true")
	}
	if result.SourcemapNodes < 5 {
		t.Fatalf("expected sourcemap nodes >= 5 (DataModel + Service + Remotes + Ping + Main + Config), got %d", result.SourcemapNodes)
	}

	mainPath := filepath.Join(outputDir, "src", "ServerScriptService", "Main", "init.server.luau")
	mainSource, err := os.ReadFile(mainPath)
	if err != nil {
		t.Fatal(err)
	}
	if string(mainSource) != "print('main')\nreturn true" {
		t.Fatalf("main source = %q", mainSource)
	}

	metaPath := filepath.Join(outputDir, "src", "ServerScriptService", "Main", "init.meta.json")
	metaBytes, err := os.ReadFile(metaPath)
	if err != nil {
		t.Fatalf("missing init.meta.json: %v", err)
	}
	var meta ScriptMeta
	if err := json.Unmarshal(metaBytes, &meta); err != nil {
		t.Fatal(err)
	}
	if meta.Properties["Enabled"] != false || meta.Properties["RunContext"] != "Client" {
		t.Fatalf("unexpected meta properties: %#v", meta.Properties)
	}
	if len(meta.Tags) != 1 || meta.Tags[0] != "Core" {
		t.Fatalf("unexpected meta tags: %#v", meta.Tags)
	}

	configPath := filepath.Join(outputDir, "src", "ServerScriptService", "Main", "Config.luau")
	if _, err := os.Stat(configPath); err != nil {
		t.Fatal(err)
	}

	// Verify place.json
	project, err := os.ReadFile(filepath.Join(outputDir, "place.json"))
	if err != nil {
		t.Fatal(err)
	}
	var decoded map[string]any
	if err := json.Unmarshal(project, &decoded); err != nil {
		t.Fatal(err)
	}
	if decoded["format"] != "gojo-v1" {
		t.Fatalf("project format = %#v", decoded["format"])
	}

	// Verify default.project.json (Rojo)
	rojoBytes, err := os.ReadFile(filepath.Join(outputDir, "default.project.json"))
	if err != nil {
		t.Fatalf("missing default.project.json: %v", err)
	}
	if !strings.Contains(string(rojoBytes), `"$className": "ServerScriptService"`) {
		t.Fatalf("unexpected default.project.json: %s", string(rojoBytes))
	}

	// Verify sourcemap.json includes non-script RemoteEvent and filePaths for Main
	smBytes, err := os.ReadFile(filepath.Join(outputDir, "sourcemap.json"))
	if err != nil {
		t.Fatalf("missing sourcemap.json: %v", err)
	}
	smText := string(smBytes)
	if !strings.Contains(smText, `"RemoteEvent"`) || !strings.Contains(smText, `src/ServerScriptService/Main/init.server.luau`) {
		t.Fatalf("unexpected sourcemap.json: %s", smText)
	}
}

type dottedCaller struct{}

func (dottedCaller) CallTool(name string, arguments map[string]any) (protocol.ToolResult, error) {
	switch name {
	case "list_roblox_studios":
		return protocol.TextResult(`{"studios":[{"id":"studio-1","name":"Test Place"}]}`, false), nil
	case "execute_luau":
		return protocol.TextResult(`{"total":3,"offset":0,"scripts":[{"className":"ModuleScript","path":["ReplicatedStorage","pkg@17.3.10","React.new"],"source":"return 1","hasChildren":false,"sourceOffset":0,"sourceLength":8,"complete":true},{"className":"Script","path":["ReplicatedStorage","Boot"],"source":"print('server')","hasChildren":false,"sourceOffset":0,"sourceLength":15,"complete":true},{"className":"LocalScript","path":["ReplicatedStorage","Boot"],"source":"print('client')","hasChildren":false,"sourceOffset":0,"sourceLength":15,"complete":true}]}`, false), nil
	default:
		return protocol.ToolResult{}, nil
	}
}

func TestPullKeepsDottedNamesAndSameNameSiblings(t *testing.T) {
	outputDir := t.TempDir()
	result, err := Pull(dottedCaller{}, Options{
		OutputDir: outputDir,
		Services:  []string{"ReplicatedStorage"},
		MaxDepth:  10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if result.Scripts != 3 {
		t.Fatalf("scripts = %d, want 3", result.Scripts)
	}
	for _, rel := range []string{
		filepath.Join("src", "ReplicatedStorage", "pkg@17.3.10", "React.new.luau"),
		filepath.Join("src", "ReplicatedStorage", "Boot.server.luau"),
		filepath.Join("src", "ReplicatedStorage", "Boot.client.luau"),
	} {
		if _, err := os.Stat(filepath.Join(outputDir, rel)); err != nil {
			t.Fatalf("missing %s: %v", rel, err)
		}
	}
	if _, err := os.Stat(filepath.Join(outputDir, "src", "ReplicatedStorage", "pkg@17")); !os.IsNotExist(err) {
		t.Fatalf("dotted folder was split into nested directories")
	}
}
