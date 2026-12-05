package protocol

import (
	"bytes"
	"encoding/json"
	"fmt"
	"strconv"
)

type Message struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Method  string          `json:"method,omitempty"`
	Params  json.RawMessage `json:"params,omitempty"`
	Result  json.RawMessage `json:"result,omitempty"`
	Error   *RPCError       `json:"error,omitempty"`
}

type RPCError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

type ContentBlock struct {
	Type string `json:"type"`
	Text string `json:"text,omitempty"`
}

type ToolResult struct {
	Content []ContentBlock `json:"content,omitempty"`
	IsError bool           `json:"isError,omitempty"`
}

type ToolDefinition struct {
	Name        string         `json:"name"`
	Description string         `json:"description,omitempty"`
	InputSchema map[string]any `json:"inputSchema"`
	Annotations map[string]any `json:"annotations,omitempty"`
}

type ToolCaller interface {
	CallTool(name string, arguments map[string]any) (ToolResult, error)
}

type ToolHandler interface {
	Handles(name string) bool
	Definitions() []ToolDefinition
	Call(name string, arguments map[string]any) (ToolResult, error)
}

// IntID builds a JSON-RPC integer request ID.
func IntID(id int) json.RawMessage {
	return json.RawMessage(strconv.Itoa(id))
}

// StringID builds a JSON-RPC string request ID.
func StringID(id string) json.RawMessage {
	encoded, _ := json.Marshal(id)
	return encoded
}

// IDKey returns a canonical string key for a JSON-RPC id (string or numeric).
// It returns "" when the message has no id or a null id (e.g. notifications).
func IDKey(raw json.RawMessage) string {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 || bytes.Equal(trimmed, []byte("null")) {
		return ""
	}
	if trimmed[0] == '"' {
		var s string
		if err := json.Unmarshal(trimmed, &s); err == nil {
			return "s:" + s
		}
	}
	var num json.Number
	dec := json.NewDecoder(bytes.NewReader(trimmed))
	dec.UseNumber()
	if err := dec.Decode(&num); err == nil {
		return "n:" + num.String()
	}
	return "r:" + string(trimmed)
}

// SameID reports whether two JSON-RPC IDs represent the same non-null value.
func SameID(a, b json.RawMessage) bool {
	keyA := IDKey(a)
	return keyA != "" && keyA == IDKey(b)
}

func TextResult(text string, isError bool) ToolResult {
	return ToolResult{
		Content: []ContentBlock{{Type: "text", Text: text}},
		IsError: isError,
	}
}

// Registry aggregates multiple ToolHandlers behind one ToolHandler interface.
type Registry struct {
	handlers []ToolHandler
}

func NewRegistry(handlers ...ToolHandler) *Registry {
	r := &Registry{}
	for _, h := range handlers {
		r.Register(h)
	}
	return r
}

func (r *Registry) Register(handler ToolHandler) {
	if handler == nil {
		return
	}
	r.handlers = append(r.handlers, handler)
}

func (r *Registry) Handles(name string) bool {
	for _, h := range r.handlers {
		if h.Handles(name) {
			return true
		}
	}
	return false
}

func (r *Registry) Definitions() []ToolDefinition {
	seen := make(map[string]struct{})
	var defs []ToolDefinition
	for _, h := range r.handlers {
		for _, def := range h.Definitions() {
			if _, exists := seen[def.Name]; exists {
				continue
			}
			seen[def.Name] = struct{}{}
			defs = append(defs, def)
		}
	}
	return defs
}

func (r *Registry) Call(name string, arguments map[string]any) (ToolResult, error) {
	for _, h := range r.handlers {
		if h.Handles(name) {
			return h.Call(name, arguments)
		}
	}
	return ToolResult{}, fmt.Errorf("unknown Gojo tool: %s", name)
}
