package studio

import (
	"encoding/json"
	"fmt"
	"strconv"
	"strings"
	"time"

	"github.com/velumix/gojo/internal/protocol"
)

const (
	DefaultToolAttempts = 5
	DefaultMaxDepth     = 25
	MaxAllowedDepth     = 25
)

// RetryDelay controls the pause between retried Studio tool calls.
// Tests may override this to zero.
var RetryDelay = time.Second

// DefaultServices lists the standard Roblox DataModel services scanned by Gojo.
var DefaultServices = []string{
	"Workspace",
	"Lighting",
	"ReplicatedFirst",
	"ReplicatedStorage",
	"ServerScriptService",
	"ServerStorage",
	"StarterGui",
	"StarterPack",
	"StarterPlayer",
	"SoundService",
	"Teams",
	"Chat",
	"TextChatService",
	"TestService",
}

type Info struct {
	ID   string `json:"id"`
	Name string `json:"name"`
}

func CallWithRetry(caller protocol.ToolCaller, name string, arguments map[string]any) (protocol.ToolResult, error) {
	if caller == nil {
		return protocol.ToolResult{}, fmt.Errorf("Studio MCP caller is unavailable")
	}
	var lastErr error
	for attempt := 0; attempt < DefaultToolAttempts; attempt++ {
		result, err := caller.CallTool(name, arguments)
		if err == nil {
			return result, nil
		}
		lastErr = err
		if attempt < DefaultToolAttempts-1 && RetryDelay > 0 {
			time.Sleep(RetryDelay)
		}
	}
	return protocol.ToolResult{}, lastErr
}

func FirstText(result protocol.ToolResult) (string, error) {
	for _, content := range result.Content {
		if content.Type == "text" && content.Text != "" {
			return content.Text, nil
		}
	}
	return "", fmt.Errorf("Studio response was empty")
}

func ListStudios(caller protocol.ToolCaller) ([]Info, error) {
	result, err := CallWithRetry(caller, "list_roblox_studios", map[string]any{})
	if err != nil {
		return nil, fmt.Errorf("list Studios: %w", err)
	}
	text, err := FirstText(result)
	if err != nil {
		return nil, err
	}
	var listing struct {
		Studios []Info `json:"studios"`
	}
	if err := json.Unmarshal([]byte(text), &listing); err != nil {
		return nil, fmt.Errorf("parse Studios: %w", err)
	}
	return listing.Studios, nil
}

func ResolveStudio(caller protocol.ToolCaller, requestedID string) (Info, error) {
	requestedID = strings.TrimSpace(requestedID)
	studios, err := ListStudios(caller)
	if err != nil {
		if requestedID != "" {
			return Info{ID: requestedID, Name: requestedID}, nil
		}
		return Info{}, err
	}
	if len(studios) == 0 {
		return Info{}, fmt.Errorf("no connected Roblox Studio instances")
	}
	if requestedID != "" {
		for _, s := range studios {
			if s.ID == requestedID || strings.EqualFold(s.ID, requestedID) {
				return s, nil
			}
		}
		for _, s := range studios {
			if strings.Contains(strings.ToLower(s.Name), strings.ToLower(requestedID)) {
				return s, nil
			}
		}
		return Info{ID: requestedID, Name: requestedID}, nil
	}
	if len(studios) > 1 {
		names := make([]string, 0, len(studios))
		for _, s := range studios {
			names = append(names, fmt.Sprintf("%s (%s)", s.Name, s.ID))
		}
		return Info{}, fmt.Errorf("studio_id is required when multiple Studios are connected: %s", strings.Join(names, ", "))
	}
	return studios[0], nil
}

// ExtractJSON finds the outermost JSON object in text and unmarshals it into dst.
func ExtractJSON(text string, dst any) error {
	start := strings.Index(text, "{")
	end := strings.LastIndex(text, "}")
	if start < 0 || end < start {
		return fmt.Errorf("Studio response did not contain JSON")
	}
	if err := json.Unmarshal([]byte(text[start:end+1]), dst); err != nil {
		return fmt.Errorf("parse Studio JSON response: %w (payload %d bytes)", err, len(text))
	}
	return nil
}

// LuauHexEncode provides a self-contained hexEncode(value) Luau function.
const LuauHexEncode = `local hexDigits = "0123456789abcdef"
local function hexEncode(value)
	local parts = {}
	for index = 1, #value do
		local byte = string.byte(value, index)
		local high = math.floor(byte / 16) + 1
		local low = (byte % 16) + 1
		parts[index] = string.sub(hexDigits, high, high) .. string.sub(hexDigits, low, low)
	end
	return table.concat(parts)
end`

// LuauHexDecode provides a self-contained hexDecode(value) Luau function.
const LuauHexDecode = `local function hexDecode(value)
	local parts = {}
	local outIndex = 1
	for index = 1, #value, 2 do
		local byte = tonumber(string.sub(value, index, index + 1), 16) or 0
		parts[outIndex] = string.char(byte)
		outIndex += 1
	end
	return table.concat(parts)
end`

// LuauPathHelpers provides rootService(instance), pathOf(instance), and samePath(left, right).
const LuauPathHelpers = `local function rootService(instance)
	local cursor = instance
	local depth = 0
	while cursor.Parent and cursor.Parent ~= game do
		cursor = cursor.Parent
		depth += 1
	end
	return cursor.Name, depth
end

local function pathOf(instance)
	local parts = {}
	local cursor = instance
	while cursor and cursor ~= game do
		table.insert(parts, 1, cursor.Name)
		cursor = cursor.Parent
	end
	return parts
end

local function samePath(left, right)
	if #left ~= #right then
		return false
	end
	for index = 1, #left do
		if left[index] ~= right[index] then
			return false
		end
	end
	return true
end`

func NumberValue(value any) (int, error) {
	switch v := value.(type) {
	case int:
		return v, nil
	case int64:
		return int(v), nil
	case float64:
		return int(v), nil
	case json.Number:
		return strconv.Atoi(string(v))
	default:
		return 0, fmt.Errorf("must be an integer")
	}
}

func BoolValue(value any) (bool, error) {
	b, ok := value.(bool)
	if !ok {
		return false, fmt.Errorf("must be a boolean")
	}
	return b, nil
}

func StringSliceValue(value any) ([]string, error) {
	switch items := value.(type) {
	case []any:
		out := make([]string, 0, len(items))
		for _, item := range items {
			s, ok := item.(string)
			if !ok {
				return nil, fmt.Errorf("must be an array of strings")
			}
			if trimmed := strings.TrimSpace(s); trimmed != "" {
				out = append(out, trimmed)
			}
		}
		return out, nil
	case []string:
		out := make([]string, 0, len(items))
		for _, s := range items {
			if trimmed := strings.TrimSpace(s); trimmed != "" {
				out = append(out, trimmed)
			}
		}
		return out, nil
	default:
		return nil, fmt.Errorf("must be an array of strings")
	}
}

func ScriptExtension(className string) string {
	switch className {
	case "Script":
		return ".server.luau"
	case "LocalScript":
		return ".client.luau"
	case "ModuleScript":
		return ".luau"
	default:
		return ""
	}
}

func SanitizeName(value string) string {
	value = strings.NewReplacer(
		"/", "_",
		"\\", "_",
		":", "_",
		"*", "_",
		"?", "_",
		"\"", "_",
		"<", "_",
		">", "_",
		"|", "_",
	).Replace(value)
	if value == "" || value == "." || value == ".." {
		return "_"
	}
	return value
}
