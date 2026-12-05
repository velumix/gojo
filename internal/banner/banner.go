package banner

import (
	"errors"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/studio"
)

const width = 56

func Print(caller protocol.ToolCaller) error {
	_, err := PrintWithTarget(caller)
	return err
}

func PrintWithTarget(caller protocol.ToolCaller) (string, error) {
	studios, err := studio.ListStudios(caller)
	if err != nil {
		return "", err
	}
	if len(studios) == 0 {
		return "", errors.New("no connected Studio instance")
	}
	target := studios[0]
	_, err = caller.CallTool("execute_luau", map[string]any{
		"code":           code(target.Name),
		"datamodel_type": "Edit",
		"studio_id":      target.ID,
	})
	return target.Name, err
}

func code(studioName string) string {
	studioName = strings.NewReplacer("\r", " ", "\n", " ").Replace(studioName)
	rule := strings.Repeat("━", width)
	lines := []string{
		"",
		rule,
		center("⚡ G O J O   M C P  //  O N L I N E ⚡", width),
		"   STATUS  :  ONLINE 🟢",
		"   LINK    :  ROBLOX STUDIO 💻",
		"   TARGET  :  " + studioName + " 🏷️",
		"   READY   :  TOOLS DISCOVERABLE 🔍",
		rule,
	}
	return "print(" + quote(strings.Join(lines, "\n")) + ")"
}

func center(value string, targetWidth int) string {
	valueWidth := len([]rune(value))
	if valueWidth >= targetWidth {
		return value
	}
	return strings.Repeat(" ", (targetWidth-valueWidth)/2) + value
}

func quote(value string) string {
	value = strings.ReplaceAll(value, `\`, `\\`)
	value = strings.ReplaceAll(value, `"`, `\"`)
	value = strings.ReplaceAll(value, "\r", `\r`)
	value = strings.ReplaceAll(value, "\n", `\n`)
	return `"` + value + `"`
}
