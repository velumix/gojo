package mcp

import (
	"bufio"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"sync"
	"sync/atomic"
	"time"

	"github.com/velumix/gojo/internal/protocol"
)

type Proxy struct {
	procMu          sync.RWMutex
	process         *Process
	factory         func() (*Process, error)
	reconnectDelay  time.Duration
	handler         protocol.ToolHandler
	outputMu        sync.Mutex
	writeMu         sync.Mutex
	listMu          sync.Mutex
	listIDs         map[string]struct{}
	pendingMu       sync.Mutex
	pending         map[string]chan protocol.Message
	nextID          int
	initMu          sync.Mutex
	initParams      json.RawMessage
	seenInit        bool
	seenInitialized bool
	clientClosed    atomic.Bool
	wg              sync.WaitGroup
}

func NewProxy(process *Process, handler protocol.ToolHandler) *Proxy {
	return &Proxy{
		process:        process,
		reconnectDelay: 2 * time.Second,
		handler:        handler,
		listIDs:        make(map[string]struct{}),
		pending:        make(map[string]chan protocol.Message),
		nextID:         -1,
	}
}

func (p *Proxy) SetHandler(handler protocol.ToolHandler) {
	p.handler = handler
}

// SetProcessFactory enables automatic upstream reconnection when Roblox's
// mcp.bat exits mid-session (for example when Studio restarts).
func (p *Proxy) SetProcessFactory(factory func() (*Process, error)) {
	p.factory = factory
}

func (p *Proxy) currentProcess() *Process {
	p.procMu.RLock()
	defer p.procMu.RUnlock()
	return p.process
}

func (p *Proxy) setProcess(proc *Process) {
	p.procMu.Lock()
	p.process = proc
	p.procMu.Unlock()
}

func (p *Proxy) CallTool(name string, arguments map[string]any) (protocol.ToolResult, error) {
	proc := p.currentProcess()
	if proc == nil {
		return protocol.ToolResult{}, errors.New("MCP process is unavailable")
	}

	encodedArguments, err := json.Marshal(arguments)
	if err != nil {
		return protocol.ToolResult{}, fmt.Errorf("encode %s arguments: %w", name, err)
	}
	params, err := json.Marshal(struct {
		Name      string          `json:"name"`
		Arguments json.RawMessage `json:"arguments"`
	}{Name: name, Arguments: encodedArguments})
	if err != nil {
		return protocol.ToolResult{}, fmt.Errorf("encode %s request: %w", name, err)
	}

	p.pendingMu.Lock()
	rawID := protocol.IntID(p.nextID)
	p.nextID--
	key := protocol.IDKey(rawID)
	responseCh := make(chan protocol.Message, 1)
	p.pending[key] = responseCh
	p.pendingMu.Unlock()
	defer p.removePending(key)

	if err := p.writeNativeMessage(protocol.Message{
		JSONRPC: "2.0",
		ID:      rawID,
		Method:  "tools/call",
		Params:  params,
	}); err != nil {
		return protocol.ToolResult{}, fmt.Errorf("send %s: %w", name, err)
	}

	timer := time.NewTimer(toolTimeout)
	defer timer.Stop()
	select {
	case response := <-responseCh:
		return parseToolResult(name, response)
	case <-proc.done:
		return protocol.ToolResult{}, fmt.Errorf("%s stopped before returning a response", name)
	case <-timer.C:
		return protocol.ToolResult{}, fmt.Errorf("%s timed out", name)
	}
}

func (p *Proxy) Run(input io.Reader, output io.Writer) error {
	results := make(chan error, 2)
	go func() {
		results <- p.relayOutput(output)
	}()
	go func() {
		results <- p.relayInput(input, output)
	}()
	err := <-results
	p.wg.Wait()
	return err
}

func (p *Proxy) relayInput(input io.Reader, output io.Writer) error {
	defer func() {
		p.clientClosed.Store(true)
		if proc := p.currentProcess(); proc != nil && proc.stdin != nil {
			_ = proc.stdin.Close()
		}
	}()

	scanner := bufio.NewScanner(input)
	scanner.Buffer(make([]byte, 64*1024), 10*1024*1024)
	for scanner.Scan() {
		line := append([]byte(nil), scanner.Bytes()...)
		var message protocol.Message
		_ = json.Unmarshal(line, &message)

		switch message.Method {
		case "initialize":
			p.initMu.Lock()
			p.initParams = append(json.RawMessage(nil), message.Params...)
			p.seenInit = true
			p.initMu.Unlock()
		case "notifications/initialized":
			p.initMu.Lock()
			p.seenInitialized = true
			p.initMu.Unlock()
		case "tools/list":
			p.rememberListRequest(message.ID)
		case "tools/call":
			name, arguments, ok := parseToolCall(message.Params)
			if ok && p.handler != nil && p.handler.Handles(name) {
				log.Printf("MCP tool call: %s", name)
				reqID := append(json.RawMessage(nil), message.ID...)
				p.wg.Add(1)
				go func() {
					defer p.wg.Done()
					p.handleCustomCall(reqID, name, arguments, output)
				}()
				continue
			}
		}

		logMCPRequest(line)
		forwarded := append(line, '\n')
		if err := p.writeNative(forwarded); err != nil {
			if p.factory == nil || p.clientClosed.Load() {
				return err
			}
			// Upstream may be reconnecting; return a JSON-RPC error for requests
			// so the client stays alive instead of dropping the whole session.
			if protocol.IDKey(message.ID) != "" {
				p.writeOutput(output, mustJSONLine(protocol.Message{
					JSONRPC: "2.0",
					ID:      message.ID,
					Error:   &protocol.RPCError{Code: -32000, Message: "Roblox Studio MCP is reconnecting; please retry"},
				}))
			}
		}
	}
	return scanner.Err()
}

func (p *Proxy) relayOutput(output io.Writer) error {
	for {
		proc := p.currentProcess()
		if proc == nil {
			if p.factory == nil || p.clientClosed.Load() {
				return io.EOF
			}
			if !p.reconnect() {
				return io.EOF
			}
			continue
		}

		line, err := proc.reader.ReadBytes('\n')
		if len(line) > 0 {
			var message protocol.Message
			if json.Unmarshal(line, &message) == nil && p.deliverPending(message) {
				if err == nil {
					continue
				}
			} else {
				p.writeOutput(output, p.mergeToolList(line))
			}
		}
		if err != nil {
			p.failAllPending("Roblox MCP disconnected")
			if p.factory == nil || p.clientClosed.Load() {
				return err
			}
			log.Printf("Roblox MCP stream ended (%v); attempting auto-reconnect", err)
			_ = proc.Close()
			p.setProcess(nil)
			if !p.reconnect() {
				return err
			}
		}
	}
}

func (p *Proxy) reconnect() bool {
	delay := p.reconnectDelay
	if delay <= 0 {
		delay = 2 * time.Second
	}
	for !p.clientClosed.Load() {
		nextProc, err := p.factory()
		if err == nil {
			p.initMu.Lock()
			needInit := p.seenInit
			params := append(json.RawMessage(nil), p.initParams...)
			sendInitialized := p.seenInitialized
			p.initMu.Unlock()

			if needInit {
				if initErr := nextProc.InitializeWithParams(params, sendInitialized); initErr != nil {
					log.Printf("Roblox MCP reconnect handshake failed: %v", initErr)
					_ = nextProc.Close()
					err = initErr
				}
			}
			if err == nil {
				p.setProcess(nextProc)
				log.Println("Roblox MCP reconnected")
				return true
			}
		} else {
			log.Printf("Roblox MCP reconnect launch failed: %v", err)
		}
		time.Sleep(delay)
	}
	return false
}

func (p *Proxy) writeNative(line []byte) error {
	p.writeMu.Lock()
	defer p.writeMu.Unlock()
	proc := p.currentProcess()
	if proc == nil || proc.stdin == nil {
		return errors.New("MCP process is unavailable")
	}
	_, err := proc.stdin.Write(line)
	return err
}

func (p *Proxy) writeNativeMessage(message protocol.Message) error {
	data, err := json.Marshal(message)
	if err != nil {
		return err
	}
	return p.writeNative(append(data, '\n'))
}

func (p *Proxy) deliverPending(message protocol.Message) bool {
	key := protocol.IDKey(message.ID)
	if key == "" {
		return false
	}
	p.pendingMu.Lock()
	responseCh, ok := p.pending[key]
	if ok {
		delete(p.pending, key)
	}
	p.pendingMu.Unlock()
	if !ok {
		return false
	}
	responseCh <- message
	return true
}

func (p *Proxy) failAllPending(reason string) {
	p.pendingMu.Lock()
	defer p.pendingMu.Unlock()
	for key, ch := range p.pending {
		ch <- protocol.Message{
			JSONRPC: "2.0",
			Error:   &protocol.RPCError{Code: -32000, Message: reason},
		}
		delete(p.pending, key)
	}
}

func (p *Proxy) removePending(key string) {
	p.pendingMu.Lock()
	delete(p.pending, key)
	p.pendingMu.Unlock()
}

func (p *Proxy) handleCustomCall(id json.RawMessage, name string, arguments map[string]any, output io.Writer) {
	result, err := p.handler.Call(name, arguments)
	if err != nil {
		result = protocol.TextResult(err.Error(), true)
	}

	encoded, err := json.Marshal(result)
	if err != nil {
		encoded, _ = json.Marshal(protocol.TextResult(err.Error(), true))
	}
	p.writeOutput(output, mustJSONLine(protocol.Message{
		JSONRPC: "2.0",
		ID:      id,
		Result:  encoded,
	}))
}

func (p *Proxy) mergeToolList(line []byte) []byte {
	if p.handler == nil {
		return line
	}

	var envelope map[string]json.RawMessage
	if err := json.Unmarshal(line, &envelope); err != nil {
		return line
	}
	if !p.takeListRequest(envelope["id"]) {
		return line
	}

	var result struct {
		Tools []protocol.ToolDefinition `json:"tools"`
	}
	if err := json.Unmarshal(envelope["result"], &result); err != nil {
		return line
	}

	existing := make(map[string]struct{}, len(result.Tools))
	for _, t := range result.Tools {
		existing[t.Name] = struct{}{}
	}
	for _, def := range p.handler.Definitions() {
		if _, dup := existing[def.Name]; dup {
			continue
		}
		result.Tools = append(result.Tools, def)
	}

	encoded, err := json.Marshal(result)
	if err != nil {
		return line
	}
	envelope["result"] = encoded
	encoded, err = json.Marshal(envelope)
	if err != nil {
		return line
	}
	return append(encoded, '\n')
}

func (p *Proxy) writeOutput(output io.Writer, line []byte) {
	p.outputMu.Lock()
	defer p.outputMu.Unlock()
	_, _ = output.Write(line)
}

func (p *Proxy) rememberListRequest(id json.RawMessage) {
	key := protocol.IDKey(id)
	if key == "" {
		return
	}
	p.listMu.Lock()
	defer p.listMu.Unlock()
	p.listIDs[key] = struct{}{}
}

func (p *Proxy) takeListRequest(id json.RawMessage) bool {
	key := protocol.IDKey(id)
	if key == "" {
		return false
	}
	p.listMu.Lock()
	defer p.listMu.Unlock()
	if _, ok := p.listIDs[key]; !ok {
		return false
	}
	delete(p.listIDs, key)
	return true
}

func parseToolCall(params json.RawMessage) (string, map[string]any, bool) {
	var call struct {
		Name      string         `json:"name"`
		Arguments map[string]any `json:"arguments"`
	}
	if err := json.Unmarshal(params, &call); err != nil || call.Name == "" {
		return "", nil, false
	}
	if call.Arguments == nil {
		call.Arguments = map[string]any{}
	}
	return call.Name, call.Arguments, true
}

func logMCPRequest(line []byte) {
	var message struct {
		Method string          `json:"method"`
		Params json.RawMessage `json:"params"`
	}
	if err := json.Unmarshal(line, &message); err != nil || message.Method == "" {
		return
	}

	if message.Method == "tools/call" {
		var params struct {
			Name string `json:"name"`
		}
		if json.Unmarshal(message.Params, &params) == nil && params.Name != "" {
			log.Printf("MCP tool call: %s", params.Name)
			return
		}
	}
	log.Printf("MCP request: %s", message.Method)
}

func mustJSONLine(message protocol.Message) []byte {
	data, err := json.Marshal(message)
	if err != nil {
		return []byte("{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"isError\":true}}\n")
	}
	return append(data, '\n')
}
