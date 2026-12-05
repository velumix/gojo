package tools

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/studio"
)

type RunFileOptions struct {
	StudioID      string
	FilePath      string
	DataModelType string
}

type RunFileResult struct {
	StudioName    string
	FilePath      string
	DataModelType string
	Output        string
}

func RunLuauFile(caller protocol.ToolCaller, opts RunFileOptions) (RunFileResult, error) {
	if caller == nil {
		return RunFileResult{}, fmt.Errorf("Studio MCP caller is unavailable")
	}
	if strings.TrimSpace(opts.FilePath) == "" {
		return RunFileResult{}, fmt.Errorf("file_path is required")
	}
	absPath, err := filepath.Abs(opts.FilePath)
	if err != nil {
		return RunFileResult{}, fmt.Errorf("resolve file path: %w", err)
	}
	data, err := os.ReadFile(absPath)
	if err != nil {
		return RunFileResult{}, fmt.Errorf("read %s: %w", absPath, err)
	}

	dmType := strings.TrimSpace(opts.DataModelType)
	if dmType == "" {
		dmType = "Edit"
	}

	info, err := studio.ResolveStudio(caller, opts.StudioID)
	if err != nil {
		return RunFileResult{}, err
	}

	resp, err := studio.CallWithRetry(caller, "execute_luau", map[string]any{
		"code":           string(data),
		"datamodel_type": dmType,
		"studio_id":      info.ID,
	})
	if err != nil {
		return RunFileResult{}, fmt.Errorf("execute %s: %w", filepath.Base(absPath), err)
	}

	var parts []string
	for _, block := range resp.Content {
		if block.Type == "text" && block.Text != "" {
			parts = append(parts, block.Text)
		}
	}

	return RunFileResult{
		StudioName:    info.Name,
		FilePath:      absPath,
		DataModelType: dmType,
		Output:        strings.Join(parts, "\n"),
	}, nil
}

func FormatRunFile(res RunFileResult) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Executed %s in Studio %q (%s DataModel)", res.FilePath, res.StudioName, res.DataModelType)
	if strings.TrimSpace(res.Output) != "" {
		fmt.Fprintf(&b, ":\n%s", res.Output)
	} else {
		b.WriteString(" (no output)")
	}
	return b.String()
}
