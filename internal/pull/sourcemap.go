package pull

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/studio"
)

// SourcemapNode matches the Rojo / luau-lsp sourcemap.json schema.
type SourcemapNode struct {
	Name      string           `json:"name"`
	ClassName string           `json:"className"`
	FilePaths []string         `json:"filePaths,omitempty"`
	Children  []*SourcemapNode `json:"children,omitempty"`
}

func writeSourcemap(
	caller protocol.ToolCaller,
	studioID string,
	outputDir string,
	services []string,
	maxDepth int,
	scripts []ScriptFile,
	scriptRelPaths map[string]string,
) (int, error) {
	root := &SourcemapNode{
		Name:      filepath.Base(filepath.Clean(outputDir)),
		ClassName: "DataModel",
	}

	// Try to fetch live structural hierarchy (Folders, Remotes, Models, GUIs, Values, Scripts).
	// If Studio fails or a test stub returns non-tree JSON, fall back to building from scripts alone.
	if remoteChildren, err := fetchStudioHierarchy(caller, studioID, services, maxDepth); err == nil && len(remoteChildren) > 0 {
		root.Children = remoteChildren
	}

	// Ensure every pulled script is present in the sourcemap with its filePaths linked.
	for _, script := range scripts {
		if len(script.Path) < 2 {
			continue
		}
		relPath := scriptRelPaths[script.Key()]
		ensureScriptNode(root, script.Path, script.ClassName, relPath)
	}

	sortSourcemap(root)
	count := countSourcemapNodes(root)

	data, err := json.MarshalIndent(root, "", "  ")
	if err != nil {
		return 0, fmt.Errorf("encode sourcemap.json: %w", err)
	}
	data = append(data, '\n')
	if err := os.WriteFile(filepath.Join(outputDir, "sourcemap.json"), data, 0o644); err != nil {
		return 0, fmt.Errorf("write sourcemap.json: %w", err)
	}
	return count, nil
}

func fetchStudioHierarchy(caller protocol.ToolCaller, studioID string, services []string, maxDepth int) ([]*SourcemapNode, error) {
	servicesJSON, _ := json.Marshal(services)
	code := fmt.Sprintf(`local HttpService = game:GetService("HttpService")
local requested = HttpService:JSONDecode(%q)
local maxDepth = %d
local maxNodes = 8000
local nodeCount = 0

local keepClasses = {
	Folder = true,
	Configuration = true,
	RemoteEvent = true,
	RemoteFunction = true,
	UnreliableRemoteEvent = true,
	BindableEvent = true,
	BindableFunction = true,
	ModuleScript = true,
	Script = true,
	LocalScript = true,
	StarterPlayerScripts = true,
	StarterCharacterScripts = true,
	ScreenGui = true,
	BillboardGui = true,
	SurfaceGui = true,
	Model = true,
	Tool = true,
	Actor = true,
	Team = true,
	SoundGroup = true,
}

local function shouldInclude(inst)
	if inst:IsA("LuaSourceContainer") or inst:IsA("ValueBase") then
		return true
	end
	if keepClasses[inst.ClassName] then
		return true
	end
	return false
end

local function walk(inst, depth)
	if depth > maxDepth or nodeCount >= maxNodes then
		return nil
	end
	local childrenOut = {}
	for _, child in ipairs(inst:GetChildren()) do
		if nodeCount >= maxNodes then
			break
		end
		local childNode = walk(child, depth + 1)
		if childNode then
			table.insert(childrenOut, childNode)
		end
	end
	if depth == 0 or shouldInclude(inst) or #childrenOut > 0 then
		nodeCount += 1
		local node = {
			name = inst.Name,
			className = inst.ClassName,
		}
		if #childrenOut > 0 then
			node.children = childrenOut
		end
		return node
	end
	return nil
end

local servicesOut = {}
for _, serviceName in ipairs(requested) do
	local ok, svc = pcall(function() return game:GetService(serviceName) end)
	if not ok or not svc then
		svc = game:FindFirstChild(serviceName)
	end
	if svc then
		local node = walk(svc, 0)
		if node then
			table.insert(servicesOut, node)
		end
	end
end

return HttpService:JSONEncode({
	services = servicesOut,
})`, string(servicesJSON), maxDepth)

	resp, err := studio.CallWithRetry(caller, "execute_luau", map[string]any{
		"code":           code,
		"datamodel_type": "Edit",
		"studio_id":      studioID,
	})
	if err != nil {
		return nil, err
	}
	text, err := studio.FirstText(resp)
	if err != nil {
		return nil, err
	}
	var payload struct {
		Services []*SourcemapNode `json:"services"`
	}
	if err := studio.ExtractJSON(text, &payload); err != nil {
		return nil, err
	}
	return payload.Services, nil
}

func ensureScriptNode(root *SourcemapNode, path []string, className string, relPath string) {
	curr := root
	for i, seg := range path {
		isLeaf := i == len(path)-1
		var match *SourcemapNode
		for _, child := range curr.Children {
			if child.Name == seg {
				if !isLeaf || child.ClassName == className {
					match = child
					break
				}
			}
		}
		if match == nil {
			cls := "Folder"
			if i == 0 {
				cls = seg
			} else if isLeaf {
				cls = className
			}
			match = &SourcemapNode{
				Name:      seg,
				ClassName: cls,
			}
			curr.Children = append(curr.Children, match)
		}
		if isLeaf && relPath != "" {
			if !containsString(match.FilePaths, relPath) {
				match.FilePaths = append(match.FilePaths, relPath)
			}
		}
		curr = match
	}
}

func containsString(items []string, target string) bool {
	for _, s := range items {
		if strings.EqualFold(s, target) {
			return true
		}
	}
	return false
}

func sortSourcemap(node *SourcemapNode) {
	sort.Slice(node.Children, func(i, j int) bool {
		if node.Children[i].Name != node.Children[j].Name {
			return node.Children[i].Name < node.Children[j].Name
		}
		return node.Children[i].ClassName < node.Children[j].ClassName
	})
	for _, child := range node.Children {
		sortSourcemap(child)
	}
}

func countSourcemapNodes(node *SourcemapNode) int {
	total := 1
	for _, child := range node.Children {
		total += countSourcemapNodes(child)
	}
	return total
}
