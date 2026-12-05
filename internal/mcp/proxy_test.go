package mcp

import (
	"bufio"
	"encoding/json"
	"io"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/velumix/gojo/internal/protocol"
)

type testToolHandler struct{}

func (testToolHandler) Handles(name string) bool { return name == "local_tool" }

func (testToolHandler) Definitions() []protocol.ToolDefinition {
	return []protocol.ToolDefinition{{
		Name:        "local_tool",
		Description: "test tool",
		InputSchema: map[string]any{"type": "object"},
	}}
}

func (testToolHandler) Call(string, map[string]any) (protocol.ToolResult, error) {
	return protocol.TextResult("ok", false), nil
}

func TestMergeToolListNumericAndStringIDs(t *testing.T) {
	proxy := NewProxy(nil, testToolHandler{})

	cases := []struct {
		id  json.RawMessage
		raw string
	}{
		{protocol.IntID(7), `{"jsonrpc":"2.0","id":7,"result":{"tools":[{"name":"native_tool","inputSchema":{"type":"object"}}]}}`},
		{protocol.StringID("req-abc"), `{"jsonrpc":"2.0","id":"req-abc","result":{"tools":[{"name":"native_tool","inputSchema":{"type":"object"}}]}}`},
	}

	for _, tc := range cases {
		proxy.rememberListRequest(tc.id)
		merged := proxy.mergeToolList([]byte(tc.raw + "\n"))

		var response struct {
			Result struct {
				Tools []protocol.ToolDefinition `json:"tools"`
			} `json:"result"`
		}
		if err := json.Unmarshal(merged, &response); err != nil {
			t.Fatal(err)
		}
		var names []string
		for _, tool := range response.Result.Tools {
			names = append(names, tool.Name)
		}
		if !strings.Contains(strings.Join(names, ","), "local_tool") {
			t.Fatalf("merged tools = %v", names)
		}
	}
}

func TestProxyAutoReconnectReplaysHandshake(t *testing.T) {
	var spawns atomic.Int32
	spawnFakeServer := func() (*Process, error) {
		n := spawns.Add(1)
		serverInR, serverInW := io.Pipe()
		serverOutR, serverOutW := io.Pipe()

		go func() {
			defer serverOutW.Close()
			scanner := bufio.NewScanner(serverInR)
			for scanner.Scan() {
				var msg protocol.Message
				if err := json.Unmarshal(scanner.Bytes(), &msg); err != nil {
					continue
				}
				switch msg.Method {
				case "initialize":
					_ = WriteJSONLine(serverOutW, protocol.Message{
						JSONRPC: "2.0",
						ID:      msg.ID,
						Result:  json.RawMessage(`{"protocolVersion":"2024-11-05","capabilities":{}}`),
					})
				case "ping":
					if n == 1 {
						// Simulate upstream Studio restart crash on first ping!
						return
					}
					_ = WriteJSONLine(serverOutW, protocol.Message{
						JSONRPC: "2.0",
						ID:      msg.ID,
						Result:  json.RawMessage(`{"pong":true}`),
					})
				}
			}
		}()

		return NewProcessFromPipes(serverInW, serverOutR), nil
	}

	firstProc, err := spawnFakeServer()
	if err != nil {
		t.Fatal(err)
	}

	proxy := NewProxy(firstProc, testToolHandler{})
	proxy.reconnectDelay = 10 * time.Millisecond
	proxy.SetProcessFactory(spawnFakeServer)

	clientInR, clientInW := io.Pipe()
	clientOutR, clientOutW := io.Pipe()

	done := make(chan error, 1)
	go func() {
		done <- proxy.Run(clientInR, clientOutW)
	}()

	reader := bufio.NewReader(clientOutR)

	// 1. Initialize
	_, _ = clientInW.Write([]byte(`{"jsonrpc":"2.0","id":"init-1","method":"initialize","params":{"protocolVersion":"2024-11-05"}}` + "\n"))
	line, err := reader.ReadString('\n')
	if err != nil || !strings.Contains(line, `"init-1"`) {
		t.Fatalf("unexpected init response: %q, err=%v", line, err)
	}
	_, _ = clientInW.Write([]byte(`{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}` + "\n"))

	// 2. Trigger upstream exit on first server
	_, _ = clientInW.Write([]byte(`{"jsonrpc":"2.0","id":"crash-1","method":"ping","params":{}}` + "\n"))

	// Wait briefly for reconnect to spawn server #2
	deadline := time.Now().Add(2 * time.Second)
	for spawns.Load() < 2 && time.Now().Before(deadline) {
		time.Sleep(15 * time.Millisecond)
	}
	if spawns.Load() < 2 {
		t.Fatalf("expected reconnect to spawn 2nd upstream process, spawns=%d", spawns.Load())
	}

	// Give reconnect handshake a brief moment to finish installing process #2
	time.Sleep(50 * time.Millisecond)

	// 3. Subsequent ping succeeds through the reconnected upstream
	_, _ = clientInW.Write([]byte(`{"jsonrpc":"2.0","id":"after-2","method":"ping","params":{}}` + "\n"))
	line, err = reader.ReadString('\n')
	if err != nil || !strings.Contains(line, `"pong":true`) {
		t.Fatalf("expected pong after reconnect, got %q, err=%v", line, err)
	}

	_ = clientInW.Close()
	<-done
}
