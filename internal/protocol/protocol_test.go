package protocol

import (
	"encoding/json"
	"testing"
)

func TestIDKeyAndSameID(t *testing.T) {
	if IDKey(nil) != "" {
		t.Fatalf("nil IDKey should be empty")
	}
	if IDKey(json.RawMessage("null")) != "" {
		t.Fatalf("null IDKey should be empty")
	}
	if SameID(IntID(7), StringID("7")) {
		t.Fatalf("numeric 7 and string \"7\" must not collide")
	}
	if !SameID(IntID(42), json.RawMessage(" 42 ")) {
		t.Fatalf("same numeric ID with whitespace should match")
	}
	if !SameID(StringID("req-1"), json.RawMessage(`"req-1"`)) {
		t.Fatalf("same string ID should match")
	}
}

type stubHandler struct {
	name string
}

func (s stubHandler) Handles(name string) bool { return name == s.name }
func (s stubHandler) Definitions() []ToolDefinition {
	return []ToolDefinition{{Name: s.name, InputSchema: map[string]any{"type": "object"}}}
}
func (s stubHandler) Call(name string, _ map[string]any) (ToolResult, error) {
	return TextResult("called:"+name, false), nil
}

func TestRegistryRoutesAndDeduplicates(t *testing.T) {
	reg := NewRegistry(stubHandler{name: "alpha"}, stubHandler{name: "beta"}, stubHandler{name: "alpha"})
	defs := reg.Definitions()
	if len(defs) != 2 {
		t.Fatalf("defs = %d, want 2", len(defs))
	}
	if !reg.Handles("beta") || reg.Handles("gamma") {
		t.Fatalf("unexpected Handles behavior")
	}
	res, err := reg.Call("beta", map[string]any{})
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Content) != 1 || res.Content[0].Text != "called:beta" {
		t.Fatalf("unexpected result: %#v", res)
	}
	if _, err := reg.Call("gamma", map[string]any{}); err == nil {
		t.Fatalf("expected error for unknown tool")
	}
}
