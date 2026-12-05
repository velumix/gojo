package studio

import (
	"strings"
	"testing"

	"github.com/velumix/gojo/internal/protocol"
)

type multiStudioCaller struct{}

func (multiStudioCaller) CallTool(name string, _ map[string]any) (protocol.ToolResult, error) {
	if name == "list_roblox_studios" {
		return protocol.TextResult(`{"studios":[{"id":"s1","name":"Sun City RP"},{"id":"s2","name":"Test Baseplate"}]}`, false), nil
	}
	return protocol.ToolResult{}, nil
}

func TestResolveStudioMultipleRequiresID(t *testing.T) {
	_, err := ResolveStudio(multiStudioCaller{}, "")
	if err == nil || !strings.Contains(err.Error(), "Sun City RP") {
		t.Fatalf("expected multi-studio error listing names, got %v", err)
	}
	info, err := ResolveStudio(multiStudioCaller{}, "sun city")
	if err != nil {
		t.Fatal(err)
	}
	if info.ID != "s1" || info.Name != "Sun City RP" {
		t.Fatalf("resolved = %#v", info)
	}
}
