package tools

import (
	"encoding/json"
	"fmt"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/studio"
)

type SearchOptions struct {
	StudioID      string
	Query         string
	Services      []string
	CaseSensitive bool
	UsePattern    bool
	MaxResults    int
	MaxDepth      int
}

type SearchMatch struct {
	Path      []string `json:"path"`
	ClassName string   `json:"className"`
	Line      int      `json:"line"`
	Text      string   `json:"text"`
}

func (m SearchMatch) DisplayPath() string {
	return strings.Join(m.Path, ".")
}

type SearchResult struct {
	StudioName     string        `json:"studioName"`
	Query          string        `json:"query"`
	Matches        []SearchMatch `json:"matches"`
	ScriptsScanned int           `json:"scriptsScanned"`
	Truncated      bool          `json:"truncated"`
}

func SearchScripts(caller protocol.ToolCaller, opts SearchOptions) (SearchResult, error) {
	if caller == nil {
		return SearchResult{}, fmt.Errorf("Studio MCP caller is unavailable")
	}
	if opts.Query == "" {
		return SearchResult{}, fmt.Errorf("query is required")
	}
	if opts.MaxResults <= 0 {
		opts.MaxResults = 50
	}
	if opts.MaxResults > 300 {
		opts.MaxResults = 300
	}
	if opts.MaxDepth <= 0 {
		opts.MaxDepth = studio.DefaultMaxDepth
	}
	if len(opts.Services) == 0 {
		opts.Services = append([]string(nil), studio.DefaultServices...)
	}

	info, err := studio.ResolveStudio(caller, opts.StudioID)
	if err != nil {
		return SearchResult{}, err
	}

	servicesJSON, _ := json.Marshal(opts.Services)
	queryJSON, _ := json.Marshal(opts.Query)

	code := fmt.Sprintf(`local HttpService = game:GetService("HttpService")
local requested = HttpService:JSONDecode(%q)
local query = HttpService:JSONDecode(%q)
local caseSensitive = %t
local usePattern = %t
local maxResults = %d
local maxDepth = %d

%s

local function allowed(instance)
	local root, depth = rootService(instance)
	if depth > maxDepth then
		return false
	end
	for _, s in ipairs(requested) do
		if root == s then
			return true
		end
	end
	return false
end

local needle = caseSensitive and query or string.lower(query)
local matches = {}
local scriptsScanned = 0
local truncated = false

for _, inst in ipairs(game:GetDescendants()) do
	if inst:IsA("LuaSourceContainer") and allowed(inst) then
		scriptsScanned += 1
		local src = inst.Source
		local lineNum = 0
		for line in string.gmatch(src .. "\n", "(.-)\n") do
			lineNum += 1
			local hay = caseSensitive and line or string.lower(line)
			local ok, found = pcall(function()
				return string.find(hay, needle, 1, not usePattern) ~= nil
			end)
			if ok and found then
				if #matches >= maxResults then
					truncated = true
					break
				end
				local trimmed = string.gsub(line, "^%%s+", "")
				if #trimmed > 180 then
					trimmed = string.sub(trimmed, 1, 180) .. "..."
				end
				table.insert(matches, {
					path = pathOf(inst),
					className = inst.ClassName,
					line = lineNum,
					text = trimmed,
				})
			end
		end
		if truncated then
			break
		end
	end
end

return HttpService:JSONEncode({
	matches = matches,
	scriptsScanned = scriptsScanned,
	truncated = truncated,
})`, string(servicesJSON), string(queryJSON), opts.CaseSensitive, opts.UsePattern, opts.MaxResults, opts.MaxDepth, studio.LuauPathHelpers)

	resp, err := studio.CallWithRetry(caller, "execute_luau", map[string]any{
		"code":           code,
		"datamodel_type": "Edit",
		"studio_id":      info.ID,
	})
	if err != nil {
		return SearchResult{}, fmt.Errorf("search scripts: %w", err)
	}
	text, err := studio.FirstText(resp)
	if err != nil {
		return SearchResult{}, err
	}
	var res SearchResult
	if err := studio.ExtractJSON(text, &res); err != nil {
		return SearchResult{}, err
	}
	res.StudioName = info.Name
	res.Query = opts.Query
	return res, nil
}

func FormatSearch(res SearchResult) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Search %q in Studio %q: %d matches across %d scripts",
		res.Query, res.StudioName, len(res.Matches), res.ScriptsScanned)
	if res.Truncated {
		b.WriteString(" (truncated)")
	}
	for _, m := range res.Matches {
		fmt.Fprintf(&b, "\n  %s [%s]:%d: %s", m.DisplayPath(), m.ClassName, m.Line, m.Text)
	}
	return b.String()
}
