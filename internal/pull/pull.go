package pull

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/studio"
)

const (
	ToolName        = "pull_roblox_scripts"
	bulkChunkSize   = 50
	minChunkSize    = 1
	maxPayloadSize  = 90000
	sourceChunkSize = 40000
)

var DefaultServices = studio.DefaultServices

type SessionFactory func() (protocol.ToolCaller, io.Closer, error)

type Tool struct {
	factory SessionFactory
	caller  protocol.ToolCaller
}

type Options struct {
	StudioID         string
	OutputDir        string
	Services         []string
	MaxDepth         int
	WriteRojoProject *bool
	WriteSourcemap   *bool
	WriteMetadata    *bool
}

func (o Options) shouldWriteRojoProject() bool {
	return o.WriteRojoProject == nil || *o.WriteRojoProject
}

func (o Options) shouldWriteSourcemap() bool {
	return o.WriteSourcemap == nil || *o.WriteSourcemap
}

func (o Options) shouldWriteMetadata() bool {
	return o.WriteMetadata == nil || *o.WriteMetadata
}

type Result struct {
	StudioName     string
	OutputDir      string
	Scripts        int
	MetadataFiles  int
	SourcemapNodes int
	RojoProject    bool
	Skipped        int
	Failed         int
	Chunks         int
	Collisions     int
}

// ScriptFile holds one Studio LuaSourceContainer record.
// Path holds one DataModel name per segment so dotted names stay intact.
type ScriptFile struct {
	ClassName    string         `json:"className"`
	Path         []string       `json:"path"`
	Source       string         `json:"source"`
	HasChildren  bool           `json:"hasChildren"`
	SourceOffset int            `json:"sourceOffset"`
	SourceLength int            `json:"sourceLength"`
	Complete     bool           `json:"complete"`
	Encoding     string         `json:"encoding"`
	Enabled      *bool          `json:"enabled,omitempty"`
	RunContext   string         `json:"runContext,omitempty"`
	Attributes   map[string]any `json:"attributes,omitempty"`
	Tags         []string       `json:"tags,omitempty"`
}

func (f ScriptFile) DisplayPath() string {
	return strings.Join(f.Path, ".")
}

func (f ScriptFile) Key() string {
	return strings.Join(f.Path, "\x00") + "\x00" + f.ClassName
}

// ScriptMeta represents Rojo-compatible metadata stored alongside a script.
type ScriptMeta struct {
	Properties map[string]any `json:"properties,omitempty"`
	Attributes map[string]any `json:"attributes,omitempty"`
	Tags       []string       `json:"tags,omitempty"`
}

func (f ScriptFile) ToMeta() (ScriptMeta, bool) {
	meta := ScriptMeta{}
	props := make(map[string]any)
	if f.Enabled != nil && !*f.Enabled {
		props["Enabled"] = false
	}
	if f.RunContext != "" && f.RunContext != "Legacy" && f.ClassName == "Script" {
		props["RunContext"] = f.RunContext
	}
	if len(props) > 0 {
		meta.Properties = props
	}
	if len(f.Attributes) > 0 {
		meta.Attributes = f.Attributes
	}
	if len(f.Tags) > 0 {
		tags := append([]string(nil), f.Tags...)
		sort.Strings(tags)
		meta.Tags = tags
	}
	hasData := len(meta.Properties) > 0 || len(meta.Attributes) > 0 || len(meta.Tags) > 0
	return meta, hasData
}

type bulkResponse struct {
	Total   int          `json:"total"`
	Offset  int          `json:"offset"`
	Scripts []ScriptFile `json:"scripts"`
}

func NewTool(factory SessionFactory) *Tool {
	return &Tool{factory: factory}
}

func NewToolWithCaller(caller protocol.ToolCaller) *Tool {
	return &Tool{caller: caller}
}

func (t *Tool) Handles(name string) bool {
	return name == ToolName
}

func (t *Tool) Definitions() []protocol.ToolDefinition {
	return []protocol.ToolDefinition{{
		Name: ToolName,
		Description: "Pull Roblox Script, LocalScript, and ModuleScript sources from Studio in bulk into a local Gojo project. " +
			"Writes mapped .luau files under src/, place.json, Rojo-compatible default.project.json, luau-lsp sourcemap.json, " +
			"and *.meta.json files for non-default script Enabled/RunContext/Attributes/Tags. " +
			"The first connected Studio is selected when studio_id is omitted.",
		InputSchema: map[string]any{
			"type": "object",
			"properties": map[string]any{
				"studio_id": map[string]any{
					"type":        "string",
					"description": "Roblox Studio id or name substring. Omit when exactly one Studio is connected.",
				},
				"output_dir": map[string]any{
					"type":        "string",
					"description": "Local destination directory. Defaults to ./roblox-place.",
				},
				"services": map[string]any{
					"type":        "array",
					"description": "Optional service names to pull. Defaults to common script services.",
					"items":       map[string]any{"type": "string"},
				},
				"max_depth": map[string]any{
					"type":        "integer",
					"description": "Maximum hierarchy depth per service (1-25). Defaults to 25.",
					"minimum":     1,
					"maximum":     studio.MaxAllowedDepth,
				},
				"rojo_project": map[string]any{
					"type":        "boolean",
					"description": "Generate Rojo-compatible default.project.json. Defaults to true.",
				},
				"sourcemap": map[string]any{
					"type":        "boolean",
					"description": "Generate luau-lsp sourcemap.json including non-script tree structure. Defaults to true.",
				},
				"metadata": map[string]any{
					"type":        "boolean",
					"description": "Write *.meta.json for scripts with Enabled=false, custom RunContext, Attributes, or Tags. Defaults to true.",
				},
			},
		},
		Annotations: map[string]any{
			"title":           "Pull Roblox Scripts",
			"readOnlyHint":    false,
			"destructiveHint": false,
			"idempotentHint":  true,
			"openWorldHint":   false,
		},
	}}
}

func (t *Tool) Call(name string, arguments map[string]any) (protocol.ToolResult, error) {
	if !t.Handles(name) {
		return protocol.ToolResult{}, fmt.Errorf("unknown Gojo tool: %s", name)
	}
	options, err := parseOptions(arguments)
	if err != nil {
		return protocol.ToolResult{}, err
	}
	caller := t.caller
	var closer io.Closer
	if caller == nil {
		if t.factory == nil {
			return protocol.ToolResult{}, fmt.Errorf("%s is not configured", ToolName)
		}
		caller, closer, err = t.factory()
		if err != nil {
			return protocol.ToolResult{}, err
		}
	}
	if closer != nil {
		defer closer.Close()
	}

	result, err := Pull(caller, options)
	if err != nil {
		return protocol.ToolResult{}, err
	}
	return protocol.TextResult(FormatResult(result), false), nil
}

// FetchStudioScripts reads all LuaSourceContainer scripts from Studio in bulk chunks.
func FetchStudioScripts(caller protocol.ToolCaller, studioID string, services []string, maxDepth int) ([]ScriptFile, int, int, error) {
	if caller == nil {
		return nil, 0, 0, fmt.Errorf("Studio MCP caller is unavailable")
	}
	if maxDepth == 0 {
		maxDepth = studio.DefaultMaxDepth
	}
	if maxDepth < 1 || maxDepth > studio.MaxAllowedDepth {
		return nil, 0, 0, fmt.Errorf("max_depth must be between 1 and %d", studio.MaxAllowedDepth)
	}
	if len(services) == 0 {
		services = append([]string(nil), DefaultServices...)
	}

	filesByPath := make(map[string]ScriptFile)
	offset := 0
	chunks := 0
	skipped := 0
	for {
		chunk, err := readBulkChunk(caller, studioID, services, maxDepth, offset)
		if err != nil {
			return nil, skipped, chunks, err
		}
		chunks++
		for _, file := range chunk.Scripts {
			if err := decodeSource(&file); err != nil {
				return nil, skipped, chunks, fmt.Errorf("decode source %s: %w", file.DisplayPath(), err)
			}
			if len(file.Path) > 0 && studio.ScriptExtension(file.ClassName) != "" {
				filesByPath[file.Key()] = file
			} else {
				skipped++
			}
		}
		if len(chunk.Scripts) == 0 || offset+len(chunk.Scripts) >= chunk.Total {
			break
		}
		offset += len(chunk.Scripts)
	}

	if err := completeSources(caller, studioID, filesByPath); err != nil {
		return nil, skipped, chunks, err
	}

	files := make([]ScriptFile, 0, len(filesByPath))
	for _, file := range filesByPath {
		files = append(files, file)
	}
	sort.Slice(files, func(i, j int) bool {
		if files[i].DisplayPath() != files[j].DisplayPath() {
			return files[i].DisplayPath() < files[j].DisplayPath()
		}
		return files[i].ClassName < files[j].ClassName
	})
	return files, skipped, chunks, nil
}

func Pull(caller protocol.ToolCaller, options Options) (Result, error) {
	if caller == nil {
		return Result{}, fmt.Errorf("Studio MCP caller is unavailable")
	}
	if options.MaxDepth == 0 {
		options.MaxDepth = studio.DefaultMaxDepth
	}
	if options.MaxDepth < 1 || options.MaxDepth > studio.MaxAllowedDepth {
		return Result{}, fmt.Errorf("max_depth must be between 1 and %d", studio.MaxAllowedDepth)
	}
	if len(options.Services) == 0 {
		options.Services = append([]string(nil), DefaultServices...)
	}

	info, err := studio.ResolveStudio(caller, options.StudioID)
	if err != nil {
		return Result{}, err
	}

	outputDir := options.OutputDir
	if outputDir == "" {
		outputDir = "roblox-place"
	}
	outputDir, err = filepath.Abs(outputDir)
	if err != nil {
		return Result{}, fmt.Errorf("resolve output directory: %w", err)
	}
	if err := os.MkdirAll(outputDir, 0o755); err != nil {
		return Result{}, fmt.Errorf("create output directory: %w", err)
	}

	files, skipped, chunks, err := FetchStudioScripts(caller, info.ID, options.Services, options.MaxDepth)
	if err != nil {
		return Result{}, err
	}

	result := Result{
		StudioName: info.Name,
		OutputDir:  outputDir,
		Skipped:    skipped,
		Chunks:     chunks,
	}

	tree := map[string]any{"$className": "DataModel"}
	rojoTree := map[string]any{"$className": "DataModel"}
	seenLocal := make(map[string]string)
	scriptRelPaths := make(map[string]string)
	for _, file := range files {
		service, localPath, err := LocalScriptPath(outputDir, file)
		if err != nil {
			result.Skipped++
			continue
		}
		if previous, exists := seenLocal[localPath]; exists && previous != file.DisplayPath() {
			result.Collisions++
			continue
		}
		seenLocal[localPath] = file.DisplayPath()
		if err := os.MkdirAll(filepath.Dir(localPath), 0o755); err != nil {
			return Result{}, fmt.Errorf("create %s directory: %w", file.DisplayPath(), err)
		}
		if err := os.WriteFile(localPath, []byte(file.Source), 0o644); err != nil {
			return Result{}, fmt.Errorf("write %s: %w", file.DisplayPath(), err)
		}

		relPath, err := filepath.Rel(outputDir, localPath)
		if err == nil {
			scriptRelPaths[file.Key()] = filepath.ToSlash(relPath)
		}

		if options.shouldWriteMetadata() {
			if meta, ok := file.ToMeta(); ok {
				metaPath := MetaPathForScript(localPath, file)
				if metaBytes, mErr := json.MarshalIndent(meta, "", "  "); mErr == nil {
					metaBytes = append(metaBytes, '\n')
					if wErr := os.WriteFile(metaPath, metaBytes, 0o644); wErr != nil {
						return Result{}, fmt.Errorf("write metadata %s: %w", file.DisplayPath(), wErr)
					}
					result.MetadataFiles++
				}
			}
		}

		serviceRel := filepath.ToSlash(filepath.Join("src", service))
		tree[service] = map[string]any{
			"$path": serviceRel,
		}
		rojoTree[service] = map[string]any{
			"$className": service,
			"$path":      serviceRel,
		}
		result.Scripts++
	}

	if err := writeProject(outputDir, tree); err != nil {
		return Result{}, err
	}
	if options.shouldWriteRojoProject() {
		if err := writeRojoProject(outputDir, rojoTree); err != nil {
			return Result{}, err
		}
		result.RojoProject = true
	}
	if options.shouldWriteSourcemap() {
		nodes, err := writeSourcemap(caller, info.ID, outputDir, options.Services, options.MaxDepth, files, scriptRelPaths)
		if err == nil {
			result.SourcemapNodes = nodes
		}
	}

	return result, nil
}

func readBulkChunk(caller protocol.ToolCaller, studioID string, services []string, maxDepth, offset int) (bulkResponse, error) {
	limit := bulkChunkSize
	var lastErr error
	for limit >= minChunkSize {
		response, err := studio.CallWithRetry(caller, "execute_luau", map[string]any{
			"code":           bulkCode(offset, limit, services, maxDepth),
			"datamodel_type": "Edit",
			"studio_id":      studioID,
		})
		if err == nil {
			chunk, parseErr := parseBulkResponse(response)
			if parseErr == nil {
				return chunk, nil
			}
			lastErr = parseErr
		} else {
			lastErr = err
		}
		limit /= 2
	}
	return bulkResponse{}, fmt.Errorf("bulk export chunk at offset %d: %w", offset, lastErr)
}

func completeSources(caller protocol.ToolCaller, studioID string, files map[string]ScriptFile) error {
	for key, file := range files {
		if file.Complete {
			continue
		}
		if file.SourceLength < len(file.Source) {
			return fmt.Errorf("source length mismatch for %s", file.DisplayPath())
		}
		for len(file.Source) < file.SourceLength {
			chunk, err := readSourceChunk(caller, studioID, file, len(file.Source))
			if err != nil {
				return fmt.Errorf("read remaining source for %s: %w", file.DisplayPath(), err)
			}
			if len(chunk.Scripts) != 1 {
				return fmt.Errorf("source chunk for %s was empty", file.DisplayPath())
			}
			next := chunk.Scripts[0]
			if err := decodeSource(&next); err != nil {
				return fmt.Errorf("decode source chunk for %s: %w", file.DisplayPath(), err)
			}
			if next.SourceOffset != len(file.Source) || len(next.Source) == 0 {
				return fmt.Errorf("source chunk for %s was out of order", file.DisplayPath())
			}
			file.Source += next.Source
			file.Complete = next.Complete || len(file.Source) >= file.SourceLength
		}
		files[key] = file
	}
	return nil
}

func readSourceChunk(caller protocol.ToolCaller, studioID string, file ScriptFile, offset int) (bulkResponse, error) {
	response, err := studio.CallWithRetry(caller, "execute_luau", map[string]any{
		"code":           sourceChunkCode(file.Path, file.ClassName, offset, sourceChunkSize),
		"datamodel_type": "Edit",
		"studio_id":      studioID,
	})
	if err != nil {
		return bulkResponse{}, err
	}
	return parseBulkResponse(response)
}

func bulkCode(offset, limit int, services []string, maxDepth int) string {
	servicesJSON, _ := json.Marshal(services)
	return fmt.Sprintf(`local HttpService = game:GetService("HttpService")
local CollectionService = game:GetService("CollectionService")
local requested = HttpService:JSONDecode(%q)
local offset = %d
local limit = %d
local maxDepth = %d
local maxPayloadSize = %d
local maxSourceSize = %d
local scripts = {}
local total = 0
local payloadSize = 0
local collecting = true

%s

local function allowed(instance)
	if not requested then
		return true
	end
	local root, depth = rootService(instance)
	if depth > maxDepth then
		return false
	end
	for _, serviceName in ipairs(requested) do
		if root == serviceName then
			return true
		end
	end
	return false
end

local function safeAttributes(instance)
	local ok, attrs = pcall(function() return instance:GetAttributes() end)
	if not ok or not attrs then
		return nil
	end
	local out = {}
	local count = 0
	for k, v in pairs(attrs) do
		local t = typeof(v)
		if t == "string" or t == "number" or t == "boolean" then
			out[k] = v
			count += 1
		end
	end
	if count == 0 then
		return nil
	end
	return out
end

local function safeTags(instance)
	local ok, tags = pcall(function() return CollectionService:GetTags(instance) end)
	if not ok or not tags or #tags == 0 then
		return nil
	end
	return tags
end

%s

for _, instance in ipairs(game:GetDescendants()) do
	if instance:IsA("LuaSourceContainer") and allowed(instance) then
		total += 1
		if total > offset and #scripts < limit and collecting then
			local path = pathOf(instance)
			local source = instance.Source
			local sourceChunk = source
			local complete = true
			if #source > maxSourceSize then
				sourceChunk = string.sub(source, 1, maxSourceSize)
				complete = false
			end
			local estimatedSize = (#sourceChunk * 3) + (#table.concat(path, ".") * 2) + 384
			if #scripts > 0 and payloadSize + estimatedSize > maxPayloadSize then
				collecting = false
			else
				local enabled = nil
				local runContext = nil
				if instance:IsA("BaseScript") then
					enabled = instance.Enabled
				end
				if instance:IsA("Script") then
					local okRC, rc = pcall(function() return instance.RunContext.Name end)
					if okRC and rc then
						runContext = rc
					end
				end
				table.insert(scripts, {
					className = instance.ClassName,
					path = path,
					source = hexEncode(sourceChunk),
					hasChildren = #instance:GetChildren() > 0,
					sourceOffset = 0,
					sourceLength = #source,
					complete = complete,
					encoding = "hex",
					enabled = enabled,
					runContext = runContext,
					attributes = safeAttributes(instance),
					tags = safeTags(instance),
				})
				payloadSize += estimatedSize
			end
		end
	end
end

return HttpService:JSONEncode({
	total = total,
	offset = offset,
	scripts = scripts,
})`, string(servicesJSON), offset, limit, maxDepth, maxPayloadSize, sourceChunkSize, studio.LuauPathHelpers, studio.LuauHexEncode)
}

func sourceChunkCode(path []string, className string, offset, limit int) string {
	pathJSON, _ := json.Marshal(path)
	classJSON, _ := json.Marshal(className)
	return fmt.Sprintf(`local HttpService = game:GetService("HttpService")
local requestedPath = HttpService:JSONDecode(%q)
local requestedClass = HttpService:JSONDecode(%q)
local offset = %d
local limit = %d

%s
%s

for _, instance in ipairs(game:GetDescendants()) do
	if instance:IsA("LuaSourceContainer") and instance.ClassName == requestedClass and samePath(pathOf(instance), requestedPath) then
		local source = instance.Source
		local finish = math.min(#source, offset + limit)
		local chunk = string.sub(source, offset + 1, finish)
		return HttpService:JSONEncode({
			total = 1,
			offset = 0,
			scripts = {{
				className = instance.ClassName,
				path = requestedPath,
				source = hexEncode(chunk),
				hasChildren = #instance:GetChildren() > 0,
				sourceOffset = offset,
				sourceLength = #source,
				complete = finish >= #source,
				encoding = "hex",
			}},
		})
	end
end

return HttpService:JSONEncode({
	total = 0,
	offset = 0,
	scripts = {},
})`, string(pathJSON), string(classJSON), offset, limit, studio.LuauPathHelpers, studio.LuauHexEncode)
}

func parseBulkResponse(result protocol.ToolResult) (bulkResponse, error) {
	text, err := studio.FirstText(result)
	if err != nil {
		return bulkResponse{}, err
	}
	var response bulkResponse
	if err := studio.ExtractJSON(text, &response); err != nil {
		return bulkResponse{}, err
	}
	return response, nil
}

func decodeSource(file *ScriptFile) error {
	switch file.Encoding {
	case "", "utf8":
		return nil
	case "hex":
		decoded, err := hex.DecodeString(file.Source)
		if err != nil {
			return err
		}
		file.Source = string(decoded)
		file.Encoding = ""
		return nil
	default:
		return fmt.Errorf("unsupported source encoding %q", file.Encoding)
	}
}

func parseOptions(arguments map[string]any) (Options, error) {
	options := Options{OutputDir: "roblox-place", MaxDepth: studio.DefaultMaxDepth}
	if value, ok := arguments["studio_id"].(string); ok {
		options.StudioID = strings.TrimSpace(value)
	}
	if value, ok := arguments["output_dir"].(string); ok && strings.TrimSpace(value) != "" {
		options.OutputDir = strings.TrimSpace(value)
	}
	if value, ok := arguments["max_depth"]; ok {
		depth, err := studio.NumberValue(value)
		if err != nil {
			return Options{}, fmt.Errorf("max_depth: %w", err)
		}
		options.MaxDepth = depth
	}
	if value, ok := arguments["services"]; ok {
		services, err := studio.StringSliceValue(value)
		if err != nil {
			return Options{}, fmt.Errorf("services: %w", err)
		}
		options.Services = services
	}
	if value, ok := arguments["rojo_project"]; ok {
		b, err := studio.BoolValue(value)
		if err != nil {
			return Options{}, fmt.Errorf("rojo_project: %w", err)
		}
		options.WriteRojoProject = &b
	}
	if value, ok := arguments["sourcemap"]; ok {
		b, err := studio.BoolValue(value)
		if err != nil {
			return Options{}, fmt.Errorf("sourcemap: %w", err)
		}
		options.WriteSourcemap = &b
	}
	if value, ok := arguments["metadata"]; ok {
		b, err := studio.BoolValue(value)
		if err != nil {
			return Options{}, fmt.Errorf("metadata: %w", err)
		}
		options.WriteMetadata = &b
	}
	return options, nil
}

func LocalScriptPath(outputDir string, file ScriptFile) (string, string, error) {
	parts := file.Path
	if len(parts) < 2 {
		return "", "", fmt.Errorf("invalid script path %q", file.DisplayPath())
	}
	service := studio.SanitizeName(parts[0])
	name := studio.SanitizeName(parts[len(parts)-1])
	directories := make([]string, 0, len(parts)-1)
	for _, part := range parts[1 : len(parts)-1] {
		directories = append(directories, studio.SanitizeName(part))
	}

	base := filepath.Join(outputDir, "src", service)
	if len(directories) > 0 {
		base = filepath.Join(append([]string{base}, directories...)...)
	}
	extension := studio.ScriptExtension(file.ClassName)
	if file.HasChildren {
		base = filepath.Join(base, name)
		return service, filepath.Join(base, "init"+extension), nil
	}
	return service, filepath.Join(base, name+extension), nil
}

func MetaPathForScript(localPath string, file ScriptFile) string {
	if file.HasChildren {
		return filepath.Join(filepath.Dir(localPath), "init.meta.json")
	}
	ext := studio.ScriptExtension(file.ClassName)
	base := strings.TrimSuffix(localPath, ext)
	return base + ".meta.json"
}

func writeProject(outputDir string, tree map[string]any) error {
	name := filepath.Base(filepath.Clean(outputDir))
	project := map[string]any{
		"name":   name,
		"format": "gojo-v1",
		"tree":   tree,
	}
	data, err := json.MarshalIndent(project, "", "  ")
	if err != nil {
		return fmt.Errorf("encode place.json: %w", err)
	}
	data = append(data, '\n')
	if err := os.WriteFile(filepath.Join(outputDir, "place.json"), data, 0o644); err != nil {
		return fmt.Errorf("write place.json: %w", err)
	}
	return nil
}

func writeRojoProject(outputDir string, tree map[string]any) error {
	name := filepath.Base(filepath.Clean(outputDir))
	project := map[string]any{
		"name": name,
		"tree": tree,
	}
	data, err := json.MarshalIndent(project, "", "  ")
	if err != nil {
		return fmt.Errorf("encode default.project.json: %w", err)
	}
	data = append(data, '\n')
	if err := os.WriteFile(filepath.Join(outputDir, "default.project.json"), data, 0o644); err != nil {
		return fmt.Errorf("write default.project.json: %w", err)
	}
	return nil
}

func FormatResult(result Result) string {
	message := fmt.Sprintf("Pulled %d scripts from %s into %s in %d bulk chunks", result.Scripts, result.StudioName, result.OutputDir, result.Chunks)
	var extras []string
	if result.MetadataFiles > 0 {
		extras = append(extras, fmt.Sprintf("%d meta files", result.MetadataFiles))
	}
	if result.RojoProject {
		extras = append(extras, "default.project.json")
	}
	if result.SourcemapNodes > 0 {
		extras = append(extras, fmt.Sprintf("sourcemap.json (%d nodes)", result.SourcemapNodes))
	}
	if len(extras) > 0 {
		message += " [" + strings.Join(extras, ", ") + "]"
	}
	if result.Skipped > 0 || result.Failed > 0 || result.Collisions > 0 {
		message += fmt.Sprintf(" (%d skipped, %d failed, %d collisions)", result.Skipped, result.Failed, result.Collisions)
	}
	return message
}
