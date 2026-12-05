package tools

import (
	"fmt"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/studio"
	gosync "github.com/velumix/gojo/internal/sync"
)

type Handler struct {
	caller protocol.ToolCaller
}

func NewHandler(caller protocol.ToolCaller) *Handler {
	return &Handler{caller: caller}
}

func (h *Handler) Handles(name string) bool {
	switch name {
	case InspectTreeToolName, SearchToolName, RunFileToolName, SnapshotToolName, RestoreToolName:
		return true
	default:
		return false
	}
}

func (h *Handler) Definitions() []protocol.ToolDefinition {
	return []protocol.ToolDefinition{
		{
			Name: InspectTreeToolName,
			Description: "Inspect a compact Roblox Studio hierarchy tree across services with class names, child counts, " +
				"script line counts, and a class histogram. Much faster and more token-efficient than walking instances one by one.",
			InputSchema: map[string]any{
				"type": "object",
				"properties": map[string]any{
					"studio_id":    map[string]any{"type": "string", "description": "Roblox Studio id or name substring."},
					"services":     map[string]any{"type": "array", "items": map[string]any{"type": "string"}, "description": "Services to inspect."},
					"max_depth":    map[string]any{"type": "integer", "minimum": 1, "maximum": studio.MaxAllowedDepth, "description": "Max tree depth (default 4)."},
					"max_nodes":    map[string]any{"type": "integer", "minimum": 1, "maximum": 5000, "description": "Max total nodes returned (default 500)."},
					"class_filter": map[string]any{"type": "array", "items": map[string]any{"type": "string"}, "description": "Optional class/IsA filter (e.g. [\"RemoteEvent\", \"BaseScript\"])."},
					"scripts_only": map[string]any{"type": "boolean", "description": "Only include LuaSourceContainer scripts and their ancestor containers."},
				},
			},
			Annotations: map[string]any{
				"title":           "Inspect Place Tree",
				"readOnlyHint":    true,
				"destructiveHint": false,
				"idempotentHint":  true,
				"openWorldHint":   false,
			},
		},
		{
			Name: SearchToolName,
			Description: "Search across all Roblox Studio scripts directly inside Studio without pulling the whole place first. " +
				"Returns matching script paths, line numbers, and trimmed line snippets.",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"query"},
				"properties": map[string]any{
					"query":          map[string]any{"type": "string", "description": "Text or Lua pattern to search for."},
					"studio_id":      map[string]any{"type": "string", "description": "Roblox Studio id or name substring."},
					"services":       map[string]any{"type": "array", "items": map[string]any{"type": "string"}, "description": "Optional services to search."},
					"case_sensitive": map[string]any{"type": "boolean", "description": "Case-sensitive search (default false)."},
					"pattern":        map[string]any{"type": "boolean", "description": "Treat query as a Luau string.find pattern (default false = literal)."},
					"max_results":    map[string]any{"type": "integer", "minimum": 1, "maximum": 300, "description": "Maximum matching lines to return (default 50)."},
					"max_depth":      map[string]any{"type": "integer", "minimum": 1, "maximum": studio.MaxAllowedDepth, "description": "Max hierarchy depth (default 25)."},
				},
			},
			Annotations: map[string]any{
				"title":           "Search Roblox Scripts",
				"readOnlyHint":    true,
				"destructiveHint": false,
				"idempotentHint":  true,
				"openWorldHint":   false,
			},
		},
		{
			Name: RunFileToolName,
			Description: "Execute a local .luau or .lua file from disk inside Roblox Studio via execute_luau and return its output. " +
				"Useful for running test harnesses, batch builders, or Studio utility scripts.",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"file_path"},
				"properties": map[string]any{
					"file_path":      map[string]any{"type": "string", "description": "Path to the local .luau file to execute."},
					"studio_id":      map[string]any{"type": "string", "description": "Roblox Studio id or name substring."},
					"datamodel_type": map[string]any{"type": "string", "description": "Target DataModel (Edit, Play, Server, Client). Defaults to Edit."},
				},
			},
			Annotations: map[string]any{
				"title":           "Run Local Luau File in Studio",
				"readOnlyHint":    false,
				"destructiveHint": false,
				"idempotentHint":  false,
				"openWorldHint":   false,
			},
		},
		{
			Name: SnapshotToolName,
			Description: "Create a timestamped local backup snapshot of Studio scripts under .gojo/snapshots/ before making risky edits, " +
				"or list existing snapshots when list_only=true.",
			InputSchema: map[string]any{
				"type": "object",
				"properties": map[string]any{
					"project_dir": map[string]any{"type": "string", "description": "Project root where .gojo/snapshots/ lives (default current directory)."},
					"label":       map[string]any{"type": "string", "description": "Optional short tag (e.g. before-refactor)."},
					"studio_id":   map[string]any{"type": "string", "description": "Roblox Studio id or name substring."},
					"services":    map[string]any{"type": "array", "items": map[string]any{"type": "string"}, "description": "Optional services to snapshot."},
					"max_depth":   map[string]any{"type": "integer", "minimum": 1, "maximum": studio.MaxAllowedDepth},
					"list_only":   map[string]any{"type": "boolean", "description": "List existing snapshots instead of creating a new one."},
				},
			},
			Annotations: map[string]any{
				"title":           "Snapshot Roblox Scripts",
				"readOnlyHint":    false,
				"destructiveHint": false,
				"idempotentHint":  false,
				"openWorldHint":   false,
			},
		},
		{
			Name: RestoreToolName,
			Description: "Restore a previously saved Gojo script snapshot (by snapshot ID, label, or \"latest\") back into Roblox Studio. " +
				"Supports dry_run preview and wraps Studio edits in ChangeHistoryService undo.",
			InputSchema: map[string]any{
				"type": "object",
				"properties": map[string]any{
					"project_dir": map[string]any{"type": "string", "description": "Project root containing .gojo/snapshots/ (default current directory)."},
					"snapshot":    map[string]any{"type": "string", "description": "Snapshot ID, label, or \"latest\" (default \"latest\")."},
					"studio_id":   map[string]any{"type": "string", "description": "Roblox Studio id or name substring."},
					"services":    map[string]any{"type": "array", "items": map[string]any{"type": "string"}},
					"dry_run":     map[string]any{"type": "boolean", "description": "Preview restore changes without modifying Studio."},
					"delete":      map[string]any{"type": "boolean", "description": "Delete Studio scripts not present in the snapshot (default false)."},
				},
			},
			Annotations: map[string]any{
				"title":           "Restore Roblox Snapshot",
				"readOnlyHint":    false,
				"destructiveHint": false,
				"idempotentHint":  true,
				"openWorldHint":   false,
			},
		},
	}
}

func (h *Handler) Call(name string, args map[string]any) (protocol.ToolResult, error) {
	switch name {
	case InspectTreeToolName:
		opts := TreeOptions{}
		if v, ok := args["studio_id"].(string); ok {
			opts.StudioID = strings.TrimSpace(v)
		}
		if v, ok := args["services"]; ok {
			s, err := studio.StringSliceValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("services: %w", err)
			}
			opts.Services = s
		}
		if v, ok := args["class_filter"]; ok {
			s, err := studio.StringSliceValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("class_filter: %w", err)
			}
			opts.ClassFilter = s
		}
		if v, ok := args["max_depth"]; ok {
			n, err := studio.NumberValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("max_depth: %w", err)
			}
			opts.MaxDepth = n
		}
		if v, ok := args["max_nodes"]; ok {
			n, err := studio.NumberValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("max_nodes: %w", err)
			}
			opts.MaxNodes = n
		}
		if v, ok := args["scripts_only"]; ok {
			b, err := studio.BoolValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("scripts_only: %w", err)
			}
			opts.ScriptsOnly = b
		}
		res, err := InspectPlaceTree(h.caller, opts)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		return protocol.TextResult(FormatTree(res), false), nil

	case SearchToolName:
		opts := SearchOptions{}
		if v, ok := args["query"].(string); ok {
			opts.Query = v
		}
		if v, ok := args["studio_id"].(string); ok {
			opts.StudioID = strings.TrimSpace(v)
		}
		if v, ok := args["services"]; ok {
			s, err := studio.StringSliceValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("services: %w", err)
			}
			opts.Services = s
		}
		if v, ok := args["case_sensitive"]; ok {
			b, err := studio.BoolValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("case_sensitive: %w", err)
			}
			opts.CaseSensitive = b
		}
		if v, ok := args["pattern"]; ok {
			b, err := studio.BoolValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("pattern: %w", err)
			}
			opts.UsePattern = b
		}
		if v, ok := args["max_results"]; ok {
			n, err := studio.NumberValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("max_results: %w", err)
			}
			opts.MaxResults = n
		}
		if v, ok := args["max_depth"]; ok {
			n, err := studio.NumberValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("max_depth: %w", err)
			}
			opts.MaxDepth = n
		}
		res, err := SearchScripts(h.caller, opts)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		return protocol.TextResult(FormatSearch(res), false), nil

	case RunFileToolName:
		opts := RunFileOptions{}
		if v, ok := args["file_path"].(string); ok {
			opts.FilePath = strings.TrimSpace(v)
		}
		if v, ok := args["studio_id"].(string); ok {
			opts.StudioID = strings.TrimSpace(v)
		}
		if v, ok := args["datamodel_type"].(string); ok {
			opts.DataModelType = strings.TrimSpace(v)
		}
		res, err := RunLuauFile(h.caller, opts)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		return protocol.TextResult(FormatRunFile(res), false), nil

	case SnapshotToolName:
		opts := SnapshotOptions{ProjectDir: "."}
		if v, ok := args["project_dir"].(string); ok && strings.TrimSpace(v) != "" {
			opts.ProjectDir = strings.TrimSpace(v)
		}
		if v, ok := args["label"].(string); ok {
			opts.Label = strings.TrimSpace(v)
		}
		if v, ok := args["studio_id"].(string); ok {
			opts.StudioID = strings.TrimSpace(v)
		}
		if v, ok := args["services"]; ok {
			s, err := studio.StringSliceValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("services: %w", err)
			}
			opts.Services = s
		}
		if v, ok := args["max_depth"]; ok {
			n, err := studio.NumberValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("max_depth: %w", err)
			}
			opts.MaxDepth = n
		}
		if v, ok := args["list_only"]; ok {
			b, err := studio.BoolValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("list_only: %w", err)
			}
			opts.ListOnly = b
		}
		if opts.ListOnly {
			snaps, err := ListSnapshots(opts.ProjectDir)
			if err != nil {
				return protocol.ToolResult{}, err
			}
			return protocol.TextResult(FormatSnapshotsList(snaps), false), nil
		}
		meta, err := CreateSnapshot(h.caller, opts)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		return protocol.TextResult(fmt.Sprintf("Saved snapshot %s (%d scripts from %q) at %s", meta.ID, meta.Scripts, meta.StudioName, meta.Path), false), nil

	case RestoreToolName:
		opts := RestoreOptions{ProjectDir: ".", Snapshot: "latest"}
		if v, ok := args["project_dir"].(string); ok && strings.TrimSpace(v) != "" {
			opts.ProjectDir = strings.TrimSpace(v)
		}
		if v, ok := args["snapshot"].(string); ok && strings.TrimSpace(v) != "" {
			opts.Snapshot = strings.TrimSpace(v)
		}
		if v, ok := args["studio_id"].(string); ok {
			opts.StudioID = strings.TrimSpace(v)
		}
		if v, ok := args["services"]; ok {
			s, err := studio.StringSliceValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("services: %w", err)
			}
			opts.Services = s
		}
		if v, ok := args["dry_run"]; ok {
			b, err := studio.BoolValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("dry_run: %w", err)
			}
			opts.DryRun = b
		}
		if v, ok := args["delete"]; ok {
			b, err := studio.BoolValue(v)
			if err != nil {
				return protocol.ToolResult{}, fmt.Errorf("delete: %w", err)
			}
			opts.Delete = b
		}
		pushRes, meta, err := RestoreSnapshot(h.caller, opts)
		if err != nil {
			return protocol.ToolResult{}, err
		}
		return protocol.TextResult(fmt.Sprintf("Snapshot %s:\n%s", meta.ID, gosync.FormatPush(pushRes)), false), nil

	default:
		return protocol.ToolResult{}, fmt.Errorf("unknown tool: %s", name)
	}
}
