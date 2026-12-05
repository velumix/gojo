package tools

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"time"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/pull"
	gosync "github.com/velumix/gojo/internal/sync"
)

const snapshotsRelDir = ".gojo/snapshots"

var labelSanitizer = regexp.MustCompile(`[^a-zA-Z0-9_-]+`)

type SnapshotMetadata struct {
	ID         string    `json:"id"`
	Label      string    `json:"label,omitempty"`
	StudioName string    `json:"studioName"`
	CreatedAt  time.Time `json:"createdAt"`
	Scripts    int       `json:"scripts"`
	Services   []string  `json:"services,omitempty"`
	Path       string    `json:"path"`
}

type SnapshotOptions struct {
	StudioID   string
	ProjectDir string
	Label      string
	Services   []string
	MaxDepth   int
	ListOnly   bool
}

type RestoreOptions struct {
	StudioID   string
	ProjectDir string
	Snapshot   string
	Services   []string
	MaxDepth   int
	DryRun     bool
	Delete     bool
}

func SnapshotsDir(projectDir string) (string, error) {
	if projectDir == "" {
		projectDir = "."
	}
	abs, err := filepath.Abs(projectDir)
	if err != nil {
		return "", err
	}
	return filepath.Join(abs, filepath.FromSlash(snapshotsRelDir)), nil
}

func ListSnapshots(projectDir string) ([]SnapshotMetadata, error) {
	dir, err := SnapshotsDir(projectDir)
	if err != nil {
		return nil, err
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	var out []SnapshotMetadata
	for _, entry := range entries {
		if !entry.IsDir() {
			continue
		}
		snapPath := filepath.Join(dir, entry.Name())
		meta := SnapshotMetadata{
			ID:   entry.Name(),
			Path: snapPath,
		}
		if raw, err := os.ReadFile(filepath.Join(snapPath, "snapshot.json")); err == nil {
			_ = json.Unmarshal(raw, &meta)
			meta.Path = snapPath
		}
		out = append(out, meta)
	}
	// Newest first (timestamp prefix sorts chronologically).
	sort.Slice(out, func(i, j int) bool {
		return out[i].ID > out[j].ID
	})
	return out, nil
}

func CreateSnapshot(caller protocol.ToolCaller, opts SnapshotOptions) (SnapshotMetadata, error) {
	dir, err := SnapshotsDir(opts.ProjectDir)
	if err != nil {
		return SnapshotMetadata{}, err
	}
	now := time.Now().UTC()
	id := now.Format("20060102-150405")
	if label := strings.Trim(labelSanitizer.ReplaceAllString(strings.TrimSpace(opts.Label), "-"), "-"); label != "" {
		if len(label) > 40 {
			label = label[:40]
		}
		id = id + "-" + label
	}
	snapPath := filepath.Join(dir, id)

	falseVal := false
	pullRes, err := pull.Pull(caller, pull.Options{
		StudioID:         opts.StudioID,
		OutputDir:        snapPath,
		Services:         opts.Services,
		MaxDepth:         opts.MaxDepth,
		WriteRojoProject: &falseVal,
		WriteSourcemap:   &falseVal,
	})
	if err != nil {
		return SnapshotMetadata{}, err
	}

	meta := SnapshotMetadata{
		ID:         id,
		Label:      strings.TrimSpace(opts.Label),
		StudioName: pullRes.StudioName,
		CreatedAt:  now,
		Scripts:    pullRes.Scripts,
		Services:   opts.Services,
		Path:       snapPath,
	}
	raw, err := json.MarshalIndent(meta, "", "  ")
	if err != nil {
		return SnapshotMetadata{}, err
	}
	raw = append(raw, '\n')
	if err := os.WriteFile(filepath.Join(snapPath, "snapshot.json"), raw, 0o644); err != nil {
		return SnapshotMetadata{}, err
	}
	return meta, nil
}

func RestoreSnapshot(caller protocol.ToolCaller, opts RestoreOptions) (gosync.PushResult, SnapshotMetadata, error) {
	snaps, err := ListSnapshots(opts.ProjectDir)
	if err != nil {
		return gosync.PushResult{}, SnapshotMetadata{}, err
	}
	if len(snaps) == 0 {
		return gosync.PushResult{}, SnapshotMetadata{}, fmt.Errorf("no snapshots found under %s", snapshotsRelDir)
	}

	target := strings.TrimSpace(opts.Snapshot)
	if target == "" || strings.EqualFold(target, "latest") {
		target = snaps[0].ID
	}

	var chosen *SnapshotMetadata
	for i := range snaps {
		if snaps[i].ID == target || strings.EqualFold(snaps[i].Label, target) {
			chosen = &snaps[i]
			break
		}
	}
	if chosen == nil {
		return gosync.PushResult{}, SnapshotMetadata{}, fmt.Errorf("snapshot %q not found", target)
	}

	pushRes, err := gosync.Push(caller, gosync.PushOptions{
		StudioID:   opts.StudioID,
		ProjectDir: chosen.Path,
		Services:   opts.Services,
		MaxDepth:   opts.MaxDepth,
		DryRun:     opts.DryRun,
		Delete:     opts.Delete,
	})
	if err != nil {
		return gosync.PushResult{}, *chosen, err
	}
	return pushRes, *chosen, nil
}

func FormatSnapshotsList(snaps []SnapshotMetadata) string {
	if len(snaps) == 0 {
		return "No snapshots found."
	}
	var b strings.Builder
	fmt.Fprintf(&b, "Found %d snapshot(s):", len(snaps))
	for _, s := range snaps {
		fmt.Fprintf(&b, "\n  %s — %d scripts from %q", s.ID, s.Scripts, s.StudioName)
		if s.Label != "" {
			fmt.Fprintf(&b, " (label: %s)", s.Label)
		}
	}
	return b.String()
}
