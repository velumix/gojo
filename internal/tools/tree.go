package tools

import (
	"encoding/json"
	"fmt"
	"sort"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/studio"
)

const (
	InspectTreeToolName = "inspect_place_tree"
	SearchToolName      = "search_roblox_scripts"
	RunFileToolName     = "run_luau_file"
	SnapshotToolName    = "snapshot_roblox_scripts"
	RestoreToolName     = "restore_roblox_scripts"
)

type TreeOptions struct {
	StudioID    string
	Services    []string
	MaxDepth    int
	MaxNodes    int
	ClassFilter []string
	ScriptsOnly bool
}

type TreeNode struct {
	Name       string      `json:"name"`
	ClassName  string      `json:"className"`
	ChildCount int         `json:"childCount"`
	Lines      int         `json:"lines,omitempty"`
	Truncated  bool        `json:"truncated,omitempty"`
	Children   []*TreeNode `json:"children,omitempty"`
}

type TreeResult struct {
	StudioName  string         `json:"studioName"`
	Nodes       []*TreeNode    `json:"nodes"`
	TotalNodes  int            `json:"totalNodes"`
	Truncated   bool           `json:"truncated"`
	ClassCounts map[string]int `json:"classCounts"`
}

func InspectPlaceTree(caller protocol.ToolCaller, opts TreeOptions) (TreeResult, error) {
	if caller == nil {
		return TreeResult{}, fmt.Errorf("Studio MCP caller is unavailable")
	}
	if opts.MaxDepth <= 0 {
		opts.MaxDepth = 4
	}
	if opts.MaxDepth > studio.MaxAllowedDepth {
		opts.MaxDepth = studio.MaxAllowedDepth
	}
	if opts.MaxNodes <= 0 {
		opts.MaxNodes = 500
	}
	if opts.MaxNodes > 5000 {
		opts.MaxNodes = 5000
	}
	if len(opts.Services) == 0 {
		opts.Services = append([]string(nil), studio.DefaultServices...)
	}

	info, err := studio.ResolveStudio(caller, opts.StudioID)
	if err != nil {
		return TreeResult{}, err
	}

	servicesJSON, _ := json.Marshal(opts.Services)
	filterJSON, _ := json.Marshal(opts.ClassFilter)

	code := fmt.Sprintf(`local HttpService = game:GetService("HttpService")
local requested = HttpService:JSONDecode(%q)
local classFilter = HttpService:JSONDecode(%q)
local scriptsOnly = %t
local maxDepth = %d
local maxNodes = %d
local totalNodes = 0
local truncated = false
local classCounts = {}

local function matchesFilter(inst)
	if scriptsOnly then
		return inst:IsA("LuaSourceContainer")
	end
	if not classFilter or #classFilter == 0 then
		return true
	end
	for _, cls in ipairs(classFilter) do
		if inst.ClassName == cls or inst:IsA(cls) then
			return true
		end
	end
	return false
end

local function countLines(src)
	if not src or #src == 0 then
		return 0
	end
	local _, n = string.gsub(src, "\n", "\n")
	return n + 1
end

local function walk(inst, depth)
	local rawChildren = inst:GetChildren()
	local keptChildren = {}
	local nodeTruncated = false

	if depth < maxDepth then
		for _, child in ipairs(rawChildren) do
			if totalNodes >= maxNodes then
				truncated = true
				nodeTruncated = true
				break
			end
			local cNode = walk(child, depth + 1)
			if cNode then
				table.insert(keptChildren, cNode)
			end
		end
	elseif #rawChildren > 0 then
		nodeTruncated = true
	end

	local selfMatch = (depth == 0) or matchesFilter(inst)
	if not selfMatch and #keptChildren == 0 then
		return nil
	end

	totalNodes += 1
	classCounts[inst.ClassName] = (classCounts[inst.ClassName] or 0) + 1

	local node = {
		name = inst.Name,
		className = inst.ClassName,
		childCount = #rawChildren,
	}
	if inst:IsA("LuaSourceContainer") then
		node.lines = countLines(inst.Source)
	end
	if nodeTruncated then
		node.truncated = true
	end
	if #keptChildren > 0 then
		node.children = keptChildren
	end
	return node
end

local roots = {}
for _, serviceName in ipairs(requested) do
	if totalNodes >= maxNodes then
		truncated = true
		break
	end
	local ok, svc = pcall(function() return game:GetService(serviceName) end)
	if not ok or not svc then
		svc = game:FindFirstChild(serviceName)
	end
	if svc then
		local node = walk(svc, 0)
		if node and (node.childCount > 0 or not scriptsOnly) then
			table.insert(roots, node)
		end
	end
end

return HttpService:JSONEncode({
	nodes = roots,
	totalNodes = totalNodes,
	truncated = truncated,
	classCounts = classCounts,
})`, string(servicesJSON), string(filterJSON), opts.ScriptsOnly, opts.MaxDepth, opts.MaxNodes)

	resp, err := studio.CallWithRetry(caller, "execute_luau", map[string]any{
		"code":           code,
		"datamodel_type": "Edit",
		"studio_id":      info.ID,
	})
	if err != nil {
		return TreeResult{}, fmt.Errorf("inspect place tree: %w", err)
	}
	text, err := studio.FirstText(resp)
	if err != nil {
		return TreeResult{}, err
	}
	var payload TreeResult
	if err := studio.ExtractJSON(text, &payload); err != nil {
		return TreeResult{}, err
	}
	payload.StudioName = info.Name
	return payload, nil
}

func FormatTree(res TreeResult) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Place tree for %q (%d nodes", res.StudioName, res.TotalNodes)
	if res.Truncated {
		b.WriteString(", truncated")
	}
	b.WriteString("):\n")

	var writeNode func(n *TreeNode, indent int)
	writeNode = func(n *TreeNode, indent int) {
		b.WriteString(strings.Repeat("  ", indent))
		fmt.Fprintf(&b, "%s [%s", n.Name, n.ClassName)
		if n.Lines > 0 {
			fmt.Fprintf(&b, ", %d lines", n.Lines)
		}
		b.WriteString("]")
		if n.ChildCount > 0 {
			fmt.Fprintf(&b, " (%d)", n.ChildCount)
		}
		if n.Truncated && len(n.Children) < n.ChildCount {
			b.WriteString(" ...")
		}
		b.WriteByte('\n')
		for _, child := range n.Children {
			writeNode(child, indent+1)
		}
	}
	for _, root := range res.Nodes {
		writeNode(root, 0)
	}

	if len(res.ClassCounts) > 0 {
		type kv struct {
			k string
			v int
		}
		var pairs []kv
		for k, v := range res.ClassCounts {
			pairs = append(pairs, kv{k, v})
		}
		sort.Slice(pairs, func(i, j int) bool {
			if pairs[i].v != pairs[j].v {
				return pairs[i].v > pairs[j].v
			}
			return pairs[i].k < pairs[j].k
		})
		limit := len(pairs)
		if limit > 12 {
			limit = 12
		}
		parts := make([]string, 0, limit)
		for _, p := range pairs[:limit] {
			parts = append(parts, fmt.Sprintf("%s=%d", p.k, p.v))
		}
		fmt.Fprintf(&b, "\nClasses: %s", strings.Join(parts, ", "))
	}
	return strings.TrimRight(b.String(), "\n")
}
