package sync

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"path/filepath"
	"sort"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/pull"
	"github.com/velumix/gojo/internal/studio"
)

const (
	pushMaxPayloadBytes = 70000
	pushSourceChunkSize = 32000
)

type DiffOptions struct {
	StudioID     string
	ProjectDir   string
	Services     []string
	Paths        []string
	MaxDepth     int
	IncludePatch bool
}

type DiffEntry struct {
	Path        []string `json:"path"`
	ClassName   string   `json:"className"`
	RelPath     string   `json:"relPath,omitempty"`
	Status      string   `json:"status"` // added_local, modified, deleted_local
	LocalLines  int      `json:"localLines,omitempty"`
	StudioLines int      `json:"studioLines,omitempty"`
	MetaChanged bool     `json:"metaChanged,omitempty"`
	Patch       string   `json:"patch,omitempty"`
}

func (e DiffEntry) DisplayPath() string {
	return strings.Join(e.Path, ".")
}

type DiffResult struct {
	StudioID   string      `json:"studioId"`
	StudioName string      `json:"studioName"`
	ProjectDir string      `json:"projectDir"`
	Added      []DiffEntry `json:"added"`
	Modified   []DiffEntry `json:"modified"`
	Deleted    []DiffEntry `json:"deleted"`
	Unchanged  int         `json:"unchanged"`

	localByKey  map[string]LocalScript
	studioByKey map[string]pull.ScriptFile
}

type PushOptions struct {
	StudioID   string
	ProjectDir string
	Services   []string
	Paths      []string
	MaxDepth   int
	DryRun     bool
	Delete     bool
	Force      bool
}

type PushResult struct {
	StudioName string   `json:"studioName"`
	ProjectDir string   `json:"projectDir"`
	DryRun     bool     `json:"dryRun"`
	Created    int      `json:"created"`
	Updated    int      `json:"updated"`
	Deleted    int      `json:"deleted"`
	Unchanged  int      `json:"unchanged"`
	Batches    int      `json:"batches"`
	Paths      []string `json:"paths,omitempty"`
}

// Diff compares local scripts under <ProjectDir>/src against live Studio scripts.
func Diff(caller protocol.ToolCaller, opts DiffOptions) (DiffResult, error) {
	if caller == nil {
		return DiffResult{}, fmt.Errorf("Studio MCP caller is unavailable")
	}
	if opts.ProjectDir == "" {
		opts.ProjectDir = "roblox-place"
	}
	absDir, err := filepath.Abs(opts.ProjectDir)
	if err != nil {
		return DiffResult{}, fmt.Errorf("resolve project directory: %w", err)
	}
	if opts.MaxDepth == 0 {
		opts.MaxDepth = studio.DefaultMaxDepth
	}

	localScripts, err := ScanLocal(absDir, opts.Services, opts.Paths)
	if err != nil {
		return DiffResult{}, err
	}

	services := opts.Services
	if len(services) == 0 {
		// Derive services from local src/ subdirectories if present; otherwise default services.
		svcSet := make(map[string]struct{})
		for _, ls := range localScripts {
			if len(ls.Path) > 0 {
				svcSet[ls.Path[0]] = struct{}{}
			}
		}
		if len(svcSet) > 0 {
			for svc := range svcSet {
				services = append(services, svc)
			}
			sort.Strings(services)
		} else {
			services = append([]string(nil), studio.DefaultServices...)
		}
	}

	info, err := studio.ResolveStudio(caller, opts.StudioID)
	if err != nil {
		return DiffResult{}, err
	}

	remoteScripts, _, _, err := pull.FetchStudioScripts(caller, info.ID, services, opts.MaxDepth)
	if err != nil {
		return DiffResult{}, err
	}

	localByKey := make(map[string]LocalScript, len(localScripts))
	for _, ls := range localScripts {
		localByKey[ls.Key()] = ls
	}

	studioByKey := make(map[string]pull.ScriptFile, len(remoteScripts))
	for _, rs := range remoteScripts {
		if len(opts.Paths) > 0 && !matchesPathFilter(rs.Path, "", opts.Paths) {
			continue
		}
		studioByKey[rs.Key()] = rs
	}

	res := DiffResult{
		StudioID:    info.ID,
		StudioName:  info.Name,
		ProjectDir:  absDir,
		localByKey:  localByKey,
		studioByKey: studioByKey,
	}

	for key, ls := range localByKey {
		rs, exists := studioByKey[key]
		if !exists {
			res.Added = append(res.Added, DiffEntry{
				Path:       ls.Path,
				ClassName:  ls.ClassName,
				RelPath:    ls.RelPath,
				Status:     "added_local",
				LocalLines: countLines(ls.Source),
			})
			continue
		}

		remoteSource := NormalizeSource(rs.Source)
		sourceDiffers := ls.Source != remoteSource
		metaDiffers := metaChanged(ls.Meta, rs)
		if !sourceDiffers && !metaDiffers {
			res.Unchanged++
			continue
		}

		entry := DiffEntry{
			Path:        ls.Path,
			ClassName:   ls.ClassName,
			RelPath:     ls.RelPath,
			Status:      "modified",
			LocalLines:  countLines(ls.Source),
			StudioLines: countLines(remoteSource),
			MetaChanged: metaDiffers,
		}
		if opts.IncludePatch && sourceDiffers {
			entry.Patch = buildSnippetDiff(remoteSource, ls.Source, 40)
		}
		res.Modified = append(res.Modified, entry)
	}

	for key, rs := range studioByKey {
		if _, exists := localByKey[key]; !exists {
			res.Deleted = append(res.Deleted, DiffEntry{
				Path:        rs.Path,
				ClassName:   rs.ClassName,
				Status:      "deleted_local",
				StudioLines: countLines(NormalizeSource(rs.Source)),
			})
		}
	}

	sortDiffEntries(res.Added)
	sortDiffEntries(res.Modified)
	sortDiffEntries(res.Deleted)
	return res, nil
}

// Push writes local script additions/edits (and optional deletions) back to Studio.
func Push(caller protocol.ToolCaller, opts PushOptions) (PushResult, error) {
	diffRes, err := Diff(caller, DiffOptions{
		StudioID:   opts.StudioID,
		ProjectDir: opts.ProjectDir,
		Services:   opts.Services,
		Paths:      opts.Paths,
		MaxDepth:   opts.MaxDepth,
	})
	if err != nil {
		return PushResult{}, err
	}

	var toUpsert []LocalScript
	createdCount := 0
	updatedCount := 0
	var touchedPaths []string

	for _, e := range diffRes.Added {
		ls := diffRes.localByKey[entryKey(e)]
		toUpsert = append(toUpsert, ls)
		createdCount++
		touchedPaths = append(touchedPaths, "+"+e.DisplayPath()+" ("+e.ClassName+")")
	}
	for _, e := range diffRes.Modified {
		ls := diffRes.localByKey[entryKey(e)]
		toUpsert = append(toUpsert, ls)
		updatedCount++
		touchedPaths = append(touchedPaths, "~"+e.DisplayPath()+" ("+e.ClassName+")")
	}
	if opts.Force {
		for key, ls := range diffRes.localByKey {
			if _, inStudio := diffRes.studioByKey[key]; inStudio {
				already := false
				for _, u := range toUpsert {
					if u.Key() == key {
						already = true
						break
					}
				}
				if !already {
					toUpsert = append(toUpsert, ls)
					updatedCount++
					touchedPaths = append(touchedPaths, "~"+ls.DisplayPath()+" ("+ls.ClassName+")")
				}
			}
		}
	}

	var toDelete []DiffEntry
	if opts.Delete {
		toDelete = append(toDelete, diffRes.Deleted...)
		for _, e := range toDelete {
			touchedPaths = append(touchedPaths, "-"+e.DisplayPath()+" ("+e.ClassName+")")
		}
	}

	result := PushResult{
		StudioName: diffRes.StudioName,
		ProjectDir: diffRes.ProjectDir,
		DryRun:     opts.DryRun,
		Created:    createdCount,
		Updated:    updatedCount,
		Deleted:    len(toDelete),
		Unchanged:  diffRes.Unchanged,
		Paths:      touchedPaths,
	}
	if opts.Force {
		result.Unchanged = 0
	}

	if opts.DryRun || (len(toUpsert) == 0 && len(toDelete) == 0) {
		return result, nil
	}

	batches, err := applyUpserts(caller, diffRes.StudioID, toUpsert)
	if err != nil {
		return PushResult{}, err
	}
	result.Batches += batches

	if len(toDelete) > 0 {
		if err := applyDeletes(caller, diffRes.StudioID, toDelete); err != nil {
			return PushResult{}, err
		}
		result.Batches++
	}

	return result, nil
}

type upsertItem struct {
	Path      []string         `json:"path"`
	ClassName string           `json:"className"`
	SourceHex string           `json:"sourceHex"`
	Meta      *pull.ScriptMeta `json:"meta,omitempty"`
}

func applyUpserts(caller protocol.ToolCaller, studioID string, scripts []LocalScript) (int, error) {
	batches := 0
	var smallBatch []upsertItem
	batchSize := 0

	flushSmall := func() error {
		if len(smallBatch) == 0 {
			return nil
		}
		if err := executeUpsertBatch(caller, studioID, smallBatch); err != nil {
			return err
		}
		batches++
		smallBatch = nil
		batchSize = 0
		return nil
	}

	for _, sc := range scripts {
		if len(sc.Source) > pushSourceChunkSize {
			if err := flushSmall(); err != nil {
				return batches, err
			}
			n, err := executeChunkedUpsert(caller, studioID, sc)
			if err != nil {
				return batches, err
			}
			batches += n
			continue
		}

		encoded := hex.EncodeToString([]byte(sc.Source))
		item := upsertItem{
			Path:      sc.Path,
			ClassName: sc.ClassName,
			SourceHex: encoded,
			Meta:      sc.Meta,
		}
		estimated := len(encoded) + 512
		if len(smallBatch) > 0 && batchSize+estimated > pushMaxPayloadBytes {
			if err := flushSmall(); err != nil {
				return batches, err
			}
		}
		smallBatch = append(smallBatch, item)
		batchSize += estimated
	}

	if err := flushSmall(); err != nil {
		return batches, err
	}
	return batches, nil
}

func executeUpsertBatch(caller protocol.ToolCaller, studioID string, items []upsertItem) error {
	payloadBytes, err := json.Marshal(items)
	if err != nil {
		return fmt.Errorf("encode push batch: %w", err)
	}
	code := fmt.Sprintf(`local HttpService = game:GetService("HttpService")
local CollectionService = game:GetService("CollectionService")
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local items = HttpService:JSONDecode(%q)

%s

local function findOrCreateService(name)
	local ok, svc = pcall(function() return game:GetService(name) end)
	if ok and svc then
		return svc
	end
	return game:FindFirstChild(name)
end

local function findChildOfClass(parent, name, className)
	for _, child in ipairs(parent:GetChildren()) do
		if child.Name == name and child.ClassName == className then
			return child
		end
	end
	return nil
end

local function applyMeta(inst, meta)
	if not meta then
		return
	end
	if meta.properties then
		if meta.properties.Enabled ~= nil and inst:IsA("BaseScript") then
			pcall(function() inst.Enabled = meta.properties.Enabled end)
		end
		if meta.properties.RunContext and inst:IsA("Script") then
			pcall(function()
				local rc = Enum.RunContext[meta.properties.RunContext]
				if rc then
					inst.RunContext = rc
				end
			end)
		end
	end
	if meta.attributes then
		for k, v in pairs(meta.attributes) do
			pcall(function() inst:SetAttribute(k, v) end)
		end
	end
	if meta.tags then
		for _, tag in ipairs(meta.tags) do
			pcall(function() CollectionService:AddTag(inst, tag) end)
		end
	end
end

local okRec, recording = pcall(function()
	return ChangeHistoryService:TryBeginRecording("GojoPush", "Gojo Push Scripts")
end)

local applied = 0
local errorsList = {}

for _, item in ipairs(items) do
	local okItem, errItem = pcall(function()
		local path = item.path
		local parent = findOrCreateService(path[1])
		if not parent then
			error("service not found: " .. tostring(path[1]))
		end
		for i = 2, #path - 1 do
			local seg = path[i]
			local nextInst = parent:FindFirstChild(seg)
			if not nextInst then
				nextInst = Instance.new("Folder")
				nextInst.Name = seg
				nextInst.Parent = parent
			end
			parent = nextInst
		end
		local leafName = path[#path]
		local target = findChildOfClass(parent, leafName, item.className)
		if not target then
			target = Instance.new(item.className)
			target.Name = leafName
			target.Parent = parent
		end
		target.Source = hexDecode(item.sourceHex)
		applyMeta(target, item.meta)
		applied += 1
	end)
	if not okItem then
		table.insert(errorsList, tostring(errItem))
	end
end

if okRec and recording then
	pcall(function()
		ChangeHistoryService:FinishRecording(recording, Enum.FinishRecordingOperation.Commit)
	end)
end

return HttpService:JSONEncode({
	applied = applied,
	errors = errorsList,
})`, string(payloadBytes), studio.LuauHexDecode)

	resp, err := studio.CallWithRetry(caller, "execute_luau", map[string]any{
		"code":           code,
		"datamodel_type": "Edit",
		"studio_id":      studioID,
	})
	if err != nil {
		return fmt.Errorf("push scripts batch: %w", err)
	}
	text, err := studio.FirstText(resp)
	if err != nil {
		return err
	}
	var res struct {
		Applied int      `json:"applied"`
		Errors  []string `json:"errors"`
	}
	if err := studio.ExtractJSON(text, &res); err != nil {
		return err
	}
	if len(res.Errors) > 0 {
		return fmt.Errorf("Studio push errors: %s", strings.Join(res.Errors, "; "))
	}
	return nil
}

func executeChunkedUpsert(caller protocol.ToolCaller, studioID string, sc LocalScript) (int, error) {
	totalChunks := 0
	src := sc.Source
	for offset := 0; offset < len(src); offset += pushSourceChunkSize {
		end := offset + pushSourceChunkSize
		if end > len(src) {
			end = len(src)
		}
		chunkHex := hex.EncodeToString([]byte(src[offset:end]))
		isFirst := offset == 0
		isLast := end >= len(src)

		pathJSON, _ := json.Marshal(sc.Path)
		metaJSON := "null"
		if sc.Meta != nil {
			if b, err := json.Marshal(sc.Meta); err == nil {
				metaJSON = string(b)
			}
		}

		code := fmt.Sprintf(`local HttpService = game:GetService("HttpService")
local CollectionService = game:GetService("CollectionService")
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local path = HttpService:JSONDecode(%q)
local className = %q
local chunkHex = %q
local isFirst = %t
local isLast = %t
local meta = HttpService:JSONDecode(%q)

%s

if isFirst then
	_G.__gojo_upload_buf = {}
end
table.insert(_G.__gojo_upload_buf, hexDecode(chunkHex))

if not isLast then
	return HttpService:JSONEncode({ applied = 0, buffered = #_G.__gojo_upload_buf })
end

local fullSource = table.concat(_G.__gojo_upload_buf)
_G.__gojo_upload_buf = nil

local okRec, recording = pcall(function()
	return ChangeHistoryService:TryBeginRecording("GojoPush", "Gojo Push Script")
end)

local okSvc, parent = pcall(function() return game:GetService(path[1]) end)
if not okSvc or not parent then
	parent = game:FindFirstChild(path[1])
end
if not parent then
	error("service not found: " .. tostring(path[1]))
end
for i = 2, #path - 1 do
	local nextInst = parent:FindFirstChild(path[i])
	if not nextInst then
		nextInst = Instance.new("Folder")
		nextInst.Name = path[i]
		nextInst.Parent = parent
	end
	parent = nextInst
end
local target = nil
for _, child in ipairs(parent:GetChildren()) do
	if child.Name == path[#path] and child.ClassName == className then
		target = child
		break
	end
end
if not target then
	target = Instance.new(className)
	target.Name = path[#path]
	target.Parent = parent
end
target.Source = fullSource

if meta then
	if meta.properties then
		if meta.properties.Enabled ~= nil and target:IsA("BaseScript") then
			pcall(function() target.Enabled = meta.properties.Enabled end)
		end
		if meta.properties.RunContext and target:IsA("Script") then
			pcall(function()
				local rc = Enum.RunContext[meta.properties.RunContext]
				if rc then target.RunContext = rc end
			end)
		end
	end
	if meta.attributes then
		for k, v in pairs(meta.attributes) do
			pcall(function() target:SetAttribute(k, v) end)
		end
	end
	if meta.tags then
		for _, tag in ipairs(meta.tags) do
			pcall(function() CollectionService:AddTag(target, tag) end)
		end
	end
end

if okRec and recording then
	pcall(function()
		ChangeHistoryService:FinishRecording(recording, Enum.FinishRecordingOperation.Commit)
	end)
end

return HttpService:JSONEncode({ applied = 1 })`, string(pathJSON), sc.ClassName, chunkHex, isFirst, isLast, metaJSON, studio.LuauHexDecode)

		if _, err := studio.CallWithRetry(caller, "execute_luau", map[string]any{
			"code":           code,
			"datamodel_type": "Edit",
			"studio_id":      studioID,
		}); err != nil {
			return totalChunks, fmt.Errorf("push chunk for %s: %w", sc.DisplayPath(), err)
		}
		totalChunks++
	}
	return totalChunks, nil
}

func applyDeletes(caller protocol.ToolCaller, studioID string, entries []DiffEntry) error {
	type delItem struct {
		Path      []string `json:"path"`
		ClassName string   `json:"className"`
	}
	items := make([]delItem, 0, len(entries))
	for _, e := range entries {
		items = append(items, delItem{Path: e.Path, ClassName: e.ClassName})
	}
	payloadBytes, err := json.Marshal(items)
	if err != nil {
		return err
	}

	code := fmt.Sprintf(`local HttpService = game:GetService("HttpService")
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local items = HttpService:JSONDecode(%q)

%s

local okRec, recording = pcall(function()
	return ChangeHistoryService:TryBeginRecording("GojoDelete", "Gojo Delete Scripts")
end)

local deleted = 0
for _, item in ipairs(items) do
	for _, inst in ipairs(game:GetDescendants()) do
		if inst:IsA("LuaSourceContainer") and inst.ClassName == item.className and samePath(pathOf(inst), item.path) then
			inst:Destroy()
			deleted += 1
			break
		end
	end
end

if okRec and recording then
	pcall(function()
		ChangeHistoryService:FinishRecording(recording, Enum.FinishRecordingOperation.Commit)
	end)
end

return HttpService:JSONEncode({ deleted = deleted })`, string(payloadBytes), studio.LuauPathHelpers)

	_, err = studio.CallWithRetry(caller, "execute_luau", map[string]any{
		"code":           code,
		"datamodel_type": "Edit",
		"studio_id":      studioID,
	})
	return err
}

func metaChanged(localMeta *pull.ScriptMeta, remote pull.ScriptFile) bool {
	if localMeta == nil {
		return false
	}
	remoteMeta, _ := remote.ToMeta()
	lb, err1 := json.Marshal(localMeta)
	rb, err2 := json.Marshal(remoteMeta)
	if err1 != nil || err2 != nil {
		return false
	}
	return string(lb) != string(rb)
}

func entryKey(e DiffEntry) string {
	return strings.Join(e.Path, "\x00") + "\x00" + e.ClassName
}

func countLines(s string) int {
	if s == "" {
		return 0
	}
	return strings.Count(s, "\n") + 1
}

func sortDiffEntries(entries []DiffEntry) {
	sort.Slice(entries, func(i, j int) bool {
		if entries[i].DisplayPath() != entries[j].DisplayPath() {
			return entries[i].DisplayPath() < entries[j].DisplayPath()
		}
		return entries[i].ClassName < entries[j].ClassName
	})
}

func buildSnippetDiff(oldText, newText string, maxLines int) string {
	oldLines := strings.Split(oldText, "\n")
	newLines := strings.Split(newText, "\n")

	// Trim common prefix and suffix for a concise readable diff preview.
	prefix := 0
	for prefix < len(oldLines) && prefix < len(newLines) && oldLines[prefix] == newLines[prefix] {
		prefix++
	}
	oldEnd := len(oldLines)
	newEnd := len(newLines)
	for oldEnd > prefix && newEnd > prefix && oldLines[oldEnd-1] == newLines[newEnd-1] {
		oldEnd--
		newEnd--
	}

	var out []string
	out = append(out, fmt.Sprintf("@@ -%d,%d +%d,%d @@", prefix+1, oldEnd-prefix, prefix+1, newEnd-prefix))
	for i := prefix; i < oldEnd && len(out) < maxLines; i++ {
		out = append(out, "-"+oldLines[i])
	}
	for i := prefix; i < newEnd && len(out) < maxLines; i++ {
		out = append(out, "+"+newLines[i])
	}
	if len(out) >= maxLines {
		out = append(out, "... (diff truncated)")
	}
	return strings.Join(out, "\n")
}

func FormatDiff(res DiffResult) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Diff between %s and Studio %q:\n", res.ProjectDir, res.StudioName)
	fmt.Fprintf(&b, "  +%d local-only (to create), ~%d modified, -%d studio-only, =%d unchanged\n",
		len(res.Added), len(res.Modified), len(res.Deleted), res.Unchanged)

	for _, e := range res.Added {
		fmt.Fprintf(&b, "  + %s [%s] (%d lines)\n", e.DisplayPath(), e.ClassName, e.LocalLines)
	}
	for _, e := range res.Modified {
		metaNote := ""
		if e.MetaChanged {
			metaNote = ", meta changed"
		}
		fmt.Fprintf(&b, "  ~ %s [%s] (%d -> %d lines%s)\n", e.DisplayPath(), e.ClassName, e.StudioLines, e.LocalLines, metaNote)
		if e.Patch != "" {
			for _, line := range strings.Split(e.Patch, "\n") {
				fmt.Fprintf(&b, "      %s\n", line)
			}
		}
	}
	for _, e := range res.Deleted {
		fmt.Fprintf(&b, "  - %s [%s] (%d lines, only in Studio)\n", e.DisplayPath(), e.ClassName, e.StudioLines)
	}
	return strings.TrimRight(b.String(), "\n")
}

func FormatPush(res PushResult) string {
	verb := "Pushed"
	if res.DryRun {
		verb = "[dry-run] Would push"
	}
	var b strings.Builder
	fmt.Fprintf(&b, "%s to Studio %q from %s: %d created, %d updated, %d deleted, %d unchanged",
		verb, res.StudioName, res.ProjectDir, res.Created, res.Updated, res.Deleted, res.Unchanged)
	if !res.DryRun && res.Batches > 0 {
		fmt.Fprintf(&b, " (%d Studio batches)", res.Batches)
	}
	if len(res.Paths) > 0 {
		limit := len(res.Paths)
		if limit > 30 {
			limit = 30
		}
		for _, p := range res.Paths[:limit] {
			fmt.Fprintf(&b, "\n  %s", p)
		}
		if len(res.Paths) > limit {
			fmt.Fprintf(&b, "\n  ... and %d more", len(res.Paths)-limit)
		}
	}
	return b.String()
}
