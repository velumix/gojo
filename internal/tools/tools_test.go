package tools

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/velumix/gojo/internal/protocol"
)

type fakeToolsCaller struct {
	pushed int
}

func (f *fakeToolsCaller) CallTool(name string, arguments map[string]any) (protocol.ToolResult, error) {
	switch name {
	case "list_roblox_studios":
		return protocol.TextResult(`{"studios":[{"id":"s1","name":"Sun City RP"}]}`, false), nil
	case "execute_luau":
		code, _ := arguments["code"].(string)
		switch {
		case strings.Contains(code, "classCounts"):
			return protocol.TextResult(`{"nodes":[{"name":"ServerScriptService","className":"ServerScriptService","childCount":1,"children":[{"name":"Main","className":"Script","childCount":0,"lines":42}]}],"totalNodes":2,"truncated":false,"classCounts":{"ServerScriptService":1,"Script":1}}`, false), nil
		case strings.Contains(code, "scriptsScanned"):
			return protocol.TextResult(`{"matches":[{"path":["ServerScriptService","Main"],"className":"Script","line":12,"text":"local speed = 16"}],"scriptsScanned":5,"truncated":false}`, false), nil
		case strings.Contains(code, "GojoPush"):
			f.pushed++
			return protocol.TextResult(`{"applied":1,"errors":[]}`, false), nil
		case strings.Contains(code, "maxPayloadSize"):
			return protocol.TextResult(`{"total":1,"offset":0,"scripts":[{"className":"Script","path":["ServerScriptService","Main"],"source":"print('v1')","hasChildren":false,"sourceOffset":0,"sourceLength":11,"complete":true}]}`, false), nil
		default:
			return protocol.TextResult("executed:" + strings.TrimSpace(code), false), nil
		}
	default:
		return protocol.ToolResult{}, nil
	}
}

func TestInspectTreeAndSearchAndRunFileAndSnapshots(t *testing.T) {
	caller := &fakeToolsCaller{}

	// 1. Tree
	treeRes, err := InspectPlaceTree(caller, TreeOptions{MaxDepth: 3})
	if err != nil {
		t.Fatal(err)
	}
	treeText := FormatTree(treeRes)
	if !strings.Contains(treeText, "Main [Script, 42 lines]") || !strings.Contains(treeText, "Classes:") {
		t.Fatalf("unexpected tree text:\n%s", treeText)
	}

	// 2. Search
	searchRes, err := SearchScripts(caller, SearchOptions{Query: "speed"})
	if err != nil {
		t.Fatal(err)
	}
	searchText := FormatSearch(searchRes)
	if !strings.Contains(searchText, "ServerScriptService.Main [Script]:12: local speed = 16") {
		t.Fatalf("unexpected search text:\n%s", searchText)
	}

	// 3. RunLuauFile
	dir := t.TempDir()
	scriptPath := filepath.Join(dir, "check.luau")
	if err := os.WriteFile(scriptPath, []byte("return 123"), 0o644); err != nil {
		t.Fatal(err)
	}
	runRes, err := RunLuauFile(caller, RunFileOptions{FilePath: scriptPath})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(runRes.Output, "executed:return 123") {
		t.Fatalf("unexpected run output: %q", runRes.Output)
	}

	// 4. Snapshot + List + Restore
	meta, err := CreateSnapshot(caller, SnapshotOptions{ProjectDir: dir, Label: "pre-edit"})
	if err != nil {
		t.Fatal(err)
	}
	if meta.Scripts != 1 || !strings.HasSuffix(meta.ID, "-pre-edit") {
		t.Fatalf("unexpected snapshot meta: %#v", meta)
	}

	snaps, err := ListSnapshots(dir)
	if err != nil || len(snaps) != 1 {
		t.Fatalf("ListSnapshots = %#v, err=%v", snaps, err)
	}

	// Modify snapshot file slightly so Restore sees a diff and pushes
	if err := os.WriteFile(filepath.Join(meta.Path, "src", "ServerScriptService", "Main.server.luau"), []byte("print('restored')"), 0o644); err != nil {
		t.Fatal(err)
	}
	pushRes, restoredMeta, err := RestoreSnapshot(caller, RestoreOptions{ProjectDir: dir, Snapshot: "latest"})
	if err != nil {
		t.Fatal(err)
	}
	if restoredMeta.ID != meta.ID || pushRes.Updated != 1 || caller.pushed != 1 {
		t.Fatalf("unexpected restore: res=%#v pushed=%d", pushRes, caller.pushed)
	}
}
