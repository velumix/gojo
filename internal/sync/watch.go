package sync

import (
	"context"
	"fmt"
	"path/filepath"
	"time"

	"github.com/velumix/gojo/internal/protocol"
	"github.com/velumix/gojo/internal/pull"
	"github.com/velumix/gojo/internal/studio"
)

type WatchOptions struct {
	StudioID     string
	ProjectDir   string
	Services     []string
	MaxDepth     int
	Delete       bool
	PullFirst    bool
	PollInterval time.Duration
}

// Watch polls <ProjectDir>/src and pushes changed/new scripts to Roblox Studio in real time.
func Watch(ctx context.Context, caller protocol.ToolCaller, opts WatchOptions, onEvent func(string)) error {
	if caller == nil {
		return fmt.Errorf("Studio MCP caller is unavailable")
	}
	if opts.ProjectDir == "" {
		opts.ProjectDir = "roblox-place"
	}
	absDir, err := filepath.Abs(opts.ProjectDir)
	if err != nil {
		return fmt.Errorf("resolve project directory: %w", err)
	}
	if opts.PollInterval <= 0 {
		opts.PollInterval = 400 * time.Millisecond
	}
	if opts.MaxDepth == 0 {
		opts.MaxDepth = studio.DefaultMaxDepth
	}
	emit := func(format string, args ...any) {
		if onEvent != nil {
			onEvent(fmt.Sprintf(format, args...))
		}
	}

	info, err := studio.ResolveStudio(caller, opts.StudioID)
	if err != nil {
		return err
	}

	if opts.PullFirst {
		emit("Initial pull from Studio %q into %s...", info.Name, absDir)
		res, err := pull.Pull(caller, pull.Options{
			StudioID:  info.ID,
			OutputDir: absDir,
			Services:  opts.Services,
			MaxDepth:  opts.MaxDepth,
		})
		if err != nil {
			return fmt.Errorf("initial pull failed: %w", err)
		}
		emit("%s", pull.FormatResult(res))
	}

	initial, err := ScanLocal(absDir, opts.Services, nil)
	if err != nil {
		return err
	}
	prev := make(map[string]LocalScript, len(initial))
	for _, sc := range initial {
		prev[sc.Key()] = sc
	}
	emit("Watching %s (%d scripts) -> Studio %q (Ctrl+C to stop)", filepath.Join(absDir, "src"), len(prev), info.Name)

	ticker := time.NewTicker(opts.PollInterval)
	defer ticker.Stop()

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-ticker.C:
			current, err := ScanLocal(absDir, opts.Services, nil)
			if err != nil {
				continue
			}
			currMap := make(map[string]LocalScript, len(current))
			var changed []LocalScript
			for _, sc := range current {
				currMap[sc.Key()] = sc
				old, existed := prev[sc.Key()]
				if !existed || old.Hash != sc.Hash {
					changed = append(changed, sc)
				}
			}

			var removed []DiffEntry
			if opts.Delete {
				for key, old := range prev {
					if _, stillHere := currMap[key]; !stillHere {
						removed = append(removed, DiffEntry{
							Path:      old.Path,
							ClassName: old.ClassName,
							Status:    "deleted_local",
						})
					}
				}
			}

			if len(changed) == 0 && len(removed) == 0 {
				continue
			}

			if len(changed) > 0 {
				if _, err := applyUpserts(caller, info.ID, changed); err != nil {
					emit("Sync push error: %v", err)
					continue
				}
				for _, sc := range changed {
					emit("Synced %s [%s]", sc.DisplayPath(), sc.ClassName)
				}
			}
			if len(removed) > 0 {
				if err := applyDeletes(caller, info.ID, removed); err != nil {
					emit("Sync delete error: %v", err)
					continue
				}
				for _, rem := range removed {
					emit("Deleted %s [%s] from Studio", rem.DisplayPath(), rem.ClassName)
				}
			}

			prev = currMap
		}
	}
}
