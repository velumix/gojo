package sync

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/velumix/gojo/internal/protocol"
)

type fakeStudioCaller struct {
	mu           sync.Mutex
	pushCalls    int
	deleteCalls  int
	lastPushCode string
}

func (f *fakeStudioCaller) CallTool(name string, arguments map[string]any) (protocol.ToolResult, error) {
	switch name {
	case "list_roblox_studios":
		return protocol.TextResult(`{"studios":[{"id":"studio-1","name":"Test Place"}]}`, false), nil
	case "execute_luau":
		code, _ := arguments["code"].(string)
		f.mu.Lock()
		defer f.mu.Unlock()
		if strings.Contains(code, "GojoPush") {
			f.pushCalls++
			f.lastPushCode = code
			return protocol.TextResult(`{"applied":2,"errors":[]}`, false), nil
		}
		if strings.Contains(code, "GojoDelete") {
			f.deleteCalls++
			return protocol.TextResult(`{"deleted":1}`, false), nil
		}
		// Bulk fetch response: Main matches, Config differs, OldScript is Studio-only.
		return protocol.TextResult(`{"total":3,"offset":0,"scripts":[`+
			`{"className":"Script","path":["ServerScriptService","Main"],"source":"print('same')","hasChildren":true,"sourceOffset":0,"sourceLength":13,"complete":true},`+
			`{"className":"ModuleScript","path":["ServerScriptService","Main","Config"],"source":"return {v=1}","hasChildren":false,"sourceOffset":0,"sourceLength":12,"complete":true},`+
			`{"className":"Script","path":["ServerScriptService","OldScript"],"source":"print('old')","hasChildren":false,"sourceOffset":0,"sourceLength":12,"complete":true}`+
			`]}`, false), nil
	default:
		return protocol.ToolResult{}, nil
	}
}

func writeTestFile(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func TestDiffAndPushWorkflow(t *testing.T) {
	dir := t.TempDir()
	// Same as Studio (CRLF normalized to LF)
	writeTestFile(t, filepath.Join(dir, "src", "ServerScriptService", "Main", "init.server.luau"), "print('same')")
	// Modified locally
	writeTestFile(t, filepath.Join(dir, "src", "ServerScriptService", "Main", "Config.luau"), "return {v=2}\r\n")
	// Added locally with metadata
	writeTestFile(t, filepath.Join(dir, "src", "ServerScriptService", "NewHelper.client.luau"), "print('hi')")
	metaJSON, _ := json.Marshal(map[string]any{"properties": map[string]any{"Enabled": false}})
	writeTestFile(t, filepath.Join(dir, "src", "ServerScriptService", "NewHelper.meta.json"), string(metaJSON))

	caller := &fakeStudioCaller{}
	diffRes, err := Diff(caller, DiffOptions{
		ProjectDir:   dir,
		IncludePatch: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(diffRes.Added) != 1 || len(diffRes.Modified) != 1 || len(diffRes.Deleted) != 1 || diffRes.Unchanged != 1 {
		t.Fatalf("unexpected diff counts: added=%d modified=%d deleted=%d unchanged=%d",
			len(diffRes.Added), len(diffRes.Modified), len(diffRes.Deleted), diffRes.Unchanged)
	}
	if !strings.Contains(diffRes.Modified[0].Patch, "-return {v=1}") || !strings.Contains(diffRes.Modified[0].Patch, "+return {v=2}") {
		t.Fatalf("unexpected patch: %s", diffRes.Modified[0].Patch)
	}

	// Dry run should NOT call Studio push
	dryRes, err := Push(caller, PushOptions{ProjectDir: dir, DryRun: true, Delete: true})
	if err != nil {
		t.Fatal(err)
	}
	if dryRes.Created != 1 || dryRes.Updated != 1 || dryRes.Deleted != 1 || caller.pushCalls != 0 {
		t.Fatalf("unexpected dry run: %#v pushCalls=%d", dryRes, caller.pushCalls)
	}

	// Real push with Delete=true
	pushRes, err := Push(caller, PushOptions{ProjectDir: dir, Delete: true})
	if err != nil {
		t.Fatal(err)
	}
	if pushRes.Created != 1 || pushRes.Updated != 1 || pushRes.Deleted != 1 {
		t.Fatalf("unexpected push result: %#v", pushRes)
	}
	if caller.pushCalls != 1 || caller.deleteCalls != 1 {
		t.Fatalf("pushCalls=%d deleteCalls=%d, want 1 and 1", caller.pushCalls, caller.deleteCalls)
	}
}

func TestWatchSyncDetectsEditAndPushes(t *testing.T) {
	dir := t.TempDir()
	targetFile := filepath.Join(dir, "src", "ReplicatedStorage", "Shared.luau")
	writeTestFile(t, targetFile, "return 1")

	caller := &fakeStudioCaller{}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	var events []string
	var evMu sync.Mutex
	done := make(chan error, 1)
	go func() {
		done <- Watch(ctx, caller, WatchOptions{
			ProjectDir:   dir,
			PollInterval: 20 * time.Millisecond,
		}, func(msg string) {
			evMu.Lock()
			events = append(events, msg)
			evMu.Unlock()
		})
	}()

	time.Sleep(50 * time.Millisecond)
	writeTestFile(t, targetFile, "return 2")

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		caller.mu.Lock()
		calls := caller.pushCalls
		caller.mu.Unlock()
		if calls >= 1 {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	cancel()
	if err := <-done; err != nil {
		t.Fatal(err)
	}

	caller.mu.Lock()
	calls := caller.pushCalls
	caller.mu.Unlock()
	if calls < 1 {
		t.Fatalf("expected watch sync to push edit, pushCalls=%d events=%v", calls, events)
	}
}
