package sync

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/velumix/gojo/internal/pull"
)

// LocalScript represents one script discovered on disk under <projectDir>/src/.
type LocalScript struct {
	Path      []string
	ClassName string
	LocalPath string
	RelPath   string
	Source    string // LF-normalized source
	Meta      *pull.ScriptMeta
	Hash      string
}

func (s LocalScript) DisplayPath() string {
	return strings.Join(s.Path, ".")
}

func (s LocalScript) Key() string {
	return strings.Join(s.Path, "\x00") + "\x00" + s.ClassName
}

func NormalizeSource(s string) string {
	return strings.ReplaceAll(s, "\r\n", "\n")
}

func HashScript(source string, meta *pull.ScriptMeta) string {
	h := sha256.New()
	_, _ = h.Write([]byte(NormalizeSource(source)))
	if meta != nil {
		if data, err := json.Marshal(meta); err == nil {
			_, _ = h.Write([]byte{0})
			_, _ = h.Write(data)
		}
	}
	return hex.EncodeToString(h.Sum(nil))
}

// ScanLocal walks <projectDir>/src and returns all mapped Luau scripts sorted by path.
func ScanLocal(projectDir string, services []string, pathsFilter []string) ([]LocalScript, error) {
	absRoot, err := filepath.Abs(projectDir)
	if err != nil {
		return nil, fmt.Errorf("resolve project directory: %w", err)
	}
	srcDir := filepath.Join(absRoot, "src")
	info, err := os.Stat(srcDir)
	if err != nil {
		return nil, fmt.Errorf("source directory %s not found: %w", srcDir, err)
	}
	if !info.IsDir() {
		return nil, fmt.Errorf("%s is not a directory", srcDir)
	}

	serviceSet := make(map[string]struct{}, len(services))
	for _, svc := range services {
		if trimmed := strings.TrimSpace(svc); trimmed != "" {
			serviceSet[strings.ToLower(trimmed)] = struct{}{}
		}
	}

	var scripts []LocalScript
	err = filepath.WalkDir(srcDir, func(path string, d fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if d.IsDir() {
			if strings.HasPrefix(d.Name(), ".") {
				return filepath.SkipDir
			}
			return nil
		}

		className, baseName, isInit, ok := parseScriptFileName(d.Name())
		if !ok {
			return nil
		}

		relFromSrc, err := filepath.Rel(srcDir, path)
		if err != nil {
			return err
		}
		relSlash := filepath.ToSlash(relFromSrc)
		dirParts := strings.Split(filepath.ToSlash(filepath.Dir(relFromSrc)), "/")
		if len(dirParts) == 1 && dirParts[0] == "." {
			// Skip files sitting directly in src/ without a service folder.
			return nil
		}

		var instancePath []string
		if isInit {
			if len(dirParts) < 2 {
				return nil
			}
			instancePath = append(instancePath, dirParts...)
		} else {
			instancePath = append(instancePath, dirParts...)
			instancePath = append(instancePath, baseName)
		}

		if len(serviceSet) > 0 {
			if _, allowed := serviceSet[strings.ToLower(instancePath[0])]; !allowed {
				return nil
			}
		}

		relFromRoot := filepath.ToSlash(filepath.Join("src", relSlash))
		if len(pathsFilter) > 0 && !matchesPathFilter(instancePath, relFromRoot, pathsFilter) {
			return nil
		}

		raw, err := os.ReadFile(path)
		if err != nil {
			return fmt.Errorf("read %s: %w", relFromRoot, err)
		}
		source := NormalizeSource(string(raw))
		meta := readCompanionMeta(path, isInit, baseName)

		scripts = append(scripts, LocalScript{
			Path:      instancePath,
			ClassName: className,
			LocalPath: path,
			RelPath:   relFromRoot,
			Source:    source,
			Meta:      meta,
			Hash:      HashScript(source, meta),
		})
		return nil
	})
	if err != nil {
		return nil, err
	}

	sort.Slice(scripts, func(i, j int) bool {
		if scripts[i].DisplayPath() != scripts[j].DisplayPath() {
			return scripts[i].DisplayPath() < scripts[j].DisplayPath()
		}
		return scripts[i].ClassName < scripts[j].ClassName
	})
	return scripts, nil
}

func parseScriptFileName(name string) (className string, baseName string, isInit bool, ok bool) {
	lower := strings.ToLower(name)
	suffixes := []struct {
		ext   string
		class string
	}{
		{".server.luau", "Script"},
		{".client.luau", "LocalScript"},
		{".server.lua", "Script"},
		{".client.lua", "LocalScript"},
		{".luau", "ModuleScript"},
		{".lua", "ModuleScript"},
	}
	for _, s := range suffixes {
		if strings.HasSuffix(lower, s.ext) {
			stem := name[:len(name)-len(s.ext)]
			if stem == "" {
				return "", "", false, false
			}
			return s.class, stem, strings.EqualFold(stem, "init"), true
		}
	}
	return "", "", false, false
}

func readCompanionMeta(scriptPath string, isInit bool, baseName string) *pull.ScriptMeta {
	var metaPath string
	if isInit {
		metaPath = filepath.Join(filepath.Dir(scriptPath), "init.meta.json")
	} else {
		metaPath = filepath.Join(filepath.Dir(scriptPath), baseName+".meta.json")
	}
	data, err := os.ReadFile(metaPath)
	if err != nil {
		return nil
	}
	var meta pull.ScriptMeta
	if err := json.Unmarshal(data, &meta); err != nil {
		return nil
	}
	if len(meta.Properties) == 0 && len(meta.Attributes) == 0 && len(meta.Tags) == 0 {
		return nil
	}
	return &meta
}

func matchesPathFilter(instancePath []string, relPath string, filters []string) bool {
	dotted := strings.ToLower(strings.Join(instancePath, "."))
	relLower := strings.ToLower(filepath.ToSlash(relPath))
	for _, raw := range filters {
		f := strings.ToLower(strings.TrimSpace(filepath.ToSlash(raw)))
		if f == "" {
			continue
		}
		if f == dotted || strings.HasPrefix(dotted, f+".") {
			return true
		}
		if f == relLower || strings.HasPrefix(relLower, strings.TrimSuffix(f, "/")+"/") || strings.HasSuffix(relLower, "/"+f) {
			return true
		}
	}
	return false
}
