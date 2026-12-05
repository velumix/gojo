package sync

import (
	"fmt"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/studio"
)

const (
	DiffToolName = "diff_roblox_scripts"
	PushToolName = "push_roblox_scripts"
)

type ToolHandler struct {
	caller protocol.ToolCaller
}

func NewTools(caller protocol.ToolCaller) *ToolHandler {
	return &ToolHandler{caller: caller}
}

func (h *ToolHandler) Handles(name string) bool {
	return name == DiffToolName || name == PushToolName
}

func (h *ToolHandler) Definitions() []protocol.ToolDefinition {
	return []protocol.ToolDefinition{
		{
			Name: DiffToolName,
			Description: "Compare local .luau scripts in a Gojo workspace against live Roblox Studio scripts. " +
				"Reports added, modified, Studio-only, and unchanged scripts with optional unified diff previews.",
			InputSchema: map[string]any{
				"type": "object",
				"properties": map[string]any{
					"project_dir": map[string]any{
						"type":        "string",
						"description": "Local Gojo project directory containing src/. Defaults to ./roblox-place.",
					},
					"studio_id": map[string]any{
						"type":        "string",
						"description": "Roblox Studio id or name substring. Omit when one Studio is connected.",
					},
					"services": map[string]any{
						"type":        "array",
						"description": "Optional service names to compare.",
						"items":       map[string]any{"type": "string"},
					},
					"paths": map[string]any{
						"type":        "array",
						"description": "Optional dot paths (e.g. ServerScriptService.Main) or src/ paths to filter.",
						"items":       map[string]any{"type": "string"},
					},
					"include_patch": map[string]any{
						"type":        "boolean",
						"description": "Include line diff snippets for modified scripts. Defaults to true.",
					},
					"max_depth": map[string]any{
						"type":        "integer",
						"description": "Maximum hierarchy depth per service (1-25). Defaults to 25.",
						"minimum":     1,
						"maximum":     studio.MaxAllowedDepth,
					},
				},
			},
			Annotations: map[string]any{
				"title":           "Diff Roblox Scripts",
				"readOnlyHint":    true,
				"destructiveHint": false,
				"idempotentHint":  true,
				"openWorldHint":   false,
			},
		},
		{
			Name: PushToolName,
			Description: "Push local .luau scripts and optional *.meta.json properties back into Roblox Studio. " +
				"Only pushes changed or newly created scripts unless force=true. Wraps edits in a ChangeHistoryService recording so Ctrl+Z undoes cleanly. " +
				"Never deletes Studio-only scripts unless delete=true.",
			InputSchema: map[string]any{
				"type": "object",
				"properties": map[string]any{
					"project_dir": map[string]any{
						"type":        "string",
						"description": "Local Gojo project directory containing src/. Defaults to ./roblox-place.",
					},
					"studio_id": map[string]any{
						"type":        "string",
						"description": "Roblox Studio id or name substring. Omit when one Studio is connected.",
					},
					"services": map[string]any{
						"type":        "array",
						"description": "Optional service names to push.",
						"items":       map[string]any{"type": "string"},
					},
					"paths": map[string]any{
						"type":        "array",
						"description": "Optional dot paths or relative file paths to push selectively.",
						"items":       map[string]any{"type": "string"},
					},
					"dry_run": map[string]any{
						"type":        "boolean",
						"description": "Preview what would change in Studio without modifying anything. Defaults to false.",
					},
					"delete": map[string]any{
						"type":        "boolean",
						"description": "Delete scripts in Studio that are missing locally. Defaults to false.",
					},
					"force": map[string]any{
						"type":        "boolean",
						"description": "Push all local scripts even if unchanged. Defaults to false.",
					},
					"max_depth": map[string]any{
						"type":        "integer",
						"description": "Maximum hierarchy depth per service (1-25). Defaults to 25.",
						"minimum":     1,
						"maximum":     studio.MaxAllowedDepth,
					},
				},
			},
			Annotations: map[string]any{
				"title":           "Push Roblox Scripts",
				"readOnlyHint":    false,
				"destructiveHint": false,
				"idempotentHint":  true,
				"openWorldHint":   false,
			},
		},
	}
}

func (h *ToolHandler) Call(name string, arguments map[string]any) (protocol.ToolResult, error) {
	switch name {
	case DiffToolName:
		opts, err := parseDiffOptions(arguments)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		res, err := Diff(h.caller, opts)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		return protocol.TextResult(FormatDiff(res), false), nil
	case PushToolName:
		opts, err := parsePushOptions(arguments)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		res, err := Push(h.caller, opts)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		return protocol.TextResult(FormatPush(res), false), nil
	default:
		return protocol.ToolResult{}, fmt.Errorf("unknown sync tool: %s", name)
	}
}

func parseDiffOptions(args map[string]any) (DiffOptions, error) {
	opts := DiffOptions{ProjectDir: "roblox-place", MaxDepth: studio.DefaultMaxDepth, IncludePatch: true}
	if v, ok := args["project_dir"].(string); ok && strings.TrimSpace(v) != "" {
		opts.ProjectDir = strings.TrimSpace(v)
	}
	if v, ok := args["studio_id"].(string); ok {
		opts.StudioID = strings.TrimSpace(v)
	}
	if v, ok := args["services"]; ok {
		s, err := studio.StringSliceValue(v)
		if err != nil {
			return DiffOptions{}, fmt.Errorf("services: %w", err)
		}
		opts.Services = s
	}
	if v, ok := args["paths"]; ok {
		p, err := studio.StringSliceValue(v)
		if err != nil {
			return DiffOptions{}, fmt.Errorf("paths: %w", err)
		}
		opts.Paths = p
	}
	if v, ok := args["include_patch"]; ok {
		b, err := studio.BoolValue(v)
		if err != nil {
			return DiffOptions{}, fmt.Errorf("include_patch: %w", err)
		}
		opts.IncludePatch = b
	}
	if v, ok := args["max_depth"]; ok {
		d, err := studio.NumberValue(v)
		if err != nil {
			return DiffOptions{}, fmt.Errorf("max_depth: %w", err)
		}
		opts.MaxDepth = d
	}
	return opts, nil
}

func parsePushOptions(args map[string]any) (PushOptions, error) {
	opts := PushOptions{ProjectDir: "roblox-place", MaxDepth: studio.DefaultMaxDepth}
	if v, ok := args["project_dir"].(string); ok && strings.TrimSpace(v) != "" {
		opts.ProjectDir = strings.TrimSpace(v)
	}
	if v, ok := args["studio_id"].(string); ok {
		opts.StudioID = strings.TrimSpace(v)
	}
	if v, ok := args["services"]; ok {
		s, err := studio.StringSliceValue(v)
		if err != nil {
			return PushOptions{}, fmt.Errorf("services: %w", err)
		}
		opts.Services = s
	}
	if v, ok := args["paths"]; ok {
		p, err := studio.StringSliceValue(v)
		if err != nil {
			return PushOptions{}, fmt.Errorf("paths: %w", err)
		}
		opts.Paths = p
	}
	if v, ok := args["dry_run"]; ok {
		b, err := studio.BoolValue(v)
		if err != nil {
			return PushOptions{}, fmt.Errorf("dry_run: %w", err)
		}
		opts.DryRun = b
	}
	if v, ok := args["delete"]; ok {
		b, err := studio.BoolValue(v)
		if err != nil {
			return PushOptions{}, fmt.Errorf("delete: %w", err)
		}
		opts.Delete = b
	}
	if v, ok := args["force"]; ok {
		b, err := studio.BoolValue(v)
		if err != nil {
			return PushOptions{}, fmt.Errorf("force: %w", err)
		}
		opts.Force = b
	}
	if v, ok := args["max_depth"]; ok {
		d, err := studio.NumberValue(v)
		if err != nil {
			return PushOptions{}, fmt.Errorf("max_depth: %w", err)
		}
		opts.MaxDepth = d
	}
	return opts, nil
}
