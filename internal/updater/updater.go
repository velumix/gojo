package updater

import (
	"bufio"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/velumix/gojo/internal/platform"
)

const (
	DefaultRepo          = "velumix/gojo"
	DefaultAPIBase       = "https://api.github.com"
	DefaultCheckInterval = 6 * time.Hour
	InitialCheckDelay    = 20 * time.Second
)

type Asset struct {
	Name        string `json:"name"`
	DownloadURL string `json:"browser_download_url"`
	Size        int64  `json:"size"`
}

type Release struct {
	TagName    string  `json:"tag_name"`
	Name       string  `json:"name"`
	Body       string  `json:"body"`
	HTMLURL    string  `json:"html_url"`
	Draft      bool    `json:"draft"`
	Prerelease bool    `json:"prerelease"`
	Assets     []Asset `json:"assets"`
}

type CheckResult struct {
	CurrentVersion  string
	LatestVersion   string
	UpdateAvailable bool
	Release         Release
	SelectedAsset   *Asset
	AssetMode       string // "binary" or "installer"
	ChecksumAsset   *Asset
}

type ApplyResult struct {
	PreviousVersion string
	NewVersion      string
	AssetName       string
	Mode            string
	TargetPath      string
	ChecksumOK      bool
}

type Client struct {
	Repo       string
	APIBase    string
	HTTPClient *http.Client
	UserAgent  string
}

func NewClient(currentVersion string) *Client {
	return &Client{
		Repo:       DefaultRepo,
		APIBase:    DefaultAPIBase,
		HTTPClient: &http.Client{Timeout: 20 * time.Second},
		UserAgent:  "gojo/" + strings.TrimPrefix(currentVersion, "v"),
	}
}

// CleanupOldBinary removes any leftover gojo.exe.old created during a previous self-update.
func CleanupOldBinary() {
	exe, err := os.Executable()
	if err != nil {
		return
	}
	_ = os.Remove(exe + ".old")
	_ = os.Remove(exe + ".new")
}

// Check queries GitHub Releases for the latest version of Gojo.
func (c *Client) Check(ctx context.Context, currentVersion string) (CheckResult, error) {
	repo := c.Repo
	if repo == "" {
		repo = DefaultRepo
	}
	apiBase := strings.TrimRight(c.APIBase, "/")
	if apiBase == "" {
		apiBase = DefaultAPIBase
	}

	url := fmt.Sprintf("%s/repos/%s/releases/latest", apiBase, repo)
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return CheckResult{}, err
	}
	req.Header.Set("Accept", "application/vnd.github+json")
	if c.UserAgent != "" {
		req.Header.Set("User-Agent", c.UserAgent)
	} else {
		req.Header.Set("User-Agent", "gojo-updater")
	}
	if tok := strings.TrimSpace(os.Getenv("GITHUB_TOKEN")); tok != "" {
		req.Header.Set("Authorization", "Bearer "+tok)
	}

	httpClient := c.HTTPClient
	if httpClient == nil {
		httpClient = &http.Client{Timeout: 20 * time.Second}
	}

	resp, err := httpClient.Do(req)
	if err != nil {
		return CheckResult{}, fmt.Errorf("check GitHub releases: %w", err)
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return CheckResult{
			CurrentVersion:  normalizeVersion(currentVersion),
			LatestVersion:   normalizeVersion(currentVersion),
			UpdateAvailable: false,
		}, nil
	}
	if resp.StatusCode != http.StatusOK {
		body, _ := io.ReadAll(io.LimitReader(resp.Body, 512))
		return CheckResult{}, fmt.Errorf("GitHub API returned %s: %s", resp.Status, strings.TrimSpace(string(body)))
	}

	var rel Release
	if err := json.NewDecoder(resp.Body).Decode(&rel); err != nil {
		return CheckResult{}, fmt.Errorf("decode GitHub release: %w", err)
	}

	curr := normalizeVersion(currentVersion)
	latest := normalizeVersion(rel.TagName)
	asset, mode, checksum := selectAssets(rel.Assets)

	return CheckResult{
		CurrentVersion:  curr,
		LatestVersion:   latest,
		UpdateAvailable: !rel.Draft && !rel.Prerelease && CompareVersions(latest, curr) > 0,
		Release:         rel,
		SelectedAsset:   asset,
		AssetMode:       mode,
		ChecksumAsset:   checksum,
	}, nil
}

// Apply downloads and installs the update described by check into targetExe.
func (c *Client) Apply(ctx context.Context, check CheckResult, targetExe string) (ApplyResult, error) {
	if check.SelectedAsset == nil {
		return ApplyResult{}, fmt.Errorf("release %s does not contain a Windows Gojo binary or installer asset", check.Release.TagName)
	}
	if targetExe == "" {
		exe, err := os.Executable()
		if err != nil {
			return ApplyResult{}, fmt.Errorf("resolve current executable: %w", err)
		}
		targetExe = exe
	}
	targetExe, err := filepath.Abs(targetExe)
	if err != nil {
		return ApplyResult{}, err
	}

	tmpDir, err := os.MkdirTemp("", "gojo-update-*")
	if err != nil {
		return ApplyResult{}, fmt.Errorf("create temp update dir: %w", err)
	}
	defer os.RemoveAll(tmpDir)

	downloadedPath := filepath.Join(tmpDir, filepath.Base(check.SelectedAsset.Name))
	if err := c.downloadToFile(ctx, check.SelectedAsset.DownloadURL, downloadedPath); err != nil {
		return ApplyResult{}, fmt.Errorf("download %s: %w", check.SelectedAsset.Name, err)
	}

	checksumOK := false
	if check.ChecksumAsset != nil {
		expected, err := c.fetchExpectedSHA256(ctx, check.ChecksumAsset.DownloadURL, check.SelectedAsset.Name)
		if err != nil {
			return ApplyResult{}, fmt.Errorf("fetch checksum: %w", err)
		}
		if expected != "" {
			actual, err := fileSHA256(downloadedPath)
			if err != nil {
				return ApplyResult{}, fmt.Errorf("hash downloaded asset: %w", err)
			}
			if !strings.EqualFold(actual, expected) {
				return ApplyResult{}, fmt.Errorf("SHA-256 mismatch for %s: got %s, want %s", check.SelectedAsset.Name, actual, expected)
			}
			checksumOK = true
		}
	}

	if err := verifyPEHeader(downloadedPath); err != nil {
		return ApplyResult{}, fmt.Errorf("verify downloaded executable: %w", err)
	}

	res := ApplyResult{
		PreviousVersion: check.CurrentVersion,
		NewVersion:      check.LatestVersion,
		AssetName:       check.SelectedAsset.Name,
		Mode:            check.AssetMode,
		TargetPath:      targetExe,
		ChecksumOK:      checksumOK,
	}

	switch check.AssetMode {
	case "binary":
		if err := replaceExecutable(targetExe, downloadedPath); err != nil {
			return ApplyResult{}, err
		}
		return res, nil
	case "installer":
		cmd := platform.HiddenCommand(
			downloadedPath,
			"/VERYSILENT",
			"/SUPPRESSMSGBOXES",
			"/NORESTART",
			"/CLOSEAPPLICATIONS",
		)
		if err := cmd.Start(); err != nil {
			return ApplyResult{}, fmt.Errorf("launch silent installer: %w", err)
		}
		return res, nil
	default:
		return ApplyResult{}, fmt.Errorf("unsupported update asset mode %q", check.AssetMode)
	}
}

func (c *Client) downloadToFile(ctx context.Context, rawURL, dstPath string) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, rawURL, nil)
	if err != nil {
		return err
	}
	if c.UserAgent != "" {
		req.Header.Set("User-Agent", c.UserAgent)
	}
	if tok := strings.TrimSpace(os.Getenv("GITHUB_TOKEN")); tok != "" {
		req.Header.Set("Authorization", "Bearer "+tok)
	}

	dlClient := &http.Client{Timeout: 3 * time.Minute}
	if c.HTTPClient != nil && c.HTTPClient.Transport != nil {
		dlClient.Transport = c.HTTPClient.Transport
	}

	resp, err := dlClient.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("download returned %s", resp.Status)
	}

	out, err := os.Create(dstPath)
	if err != nil {
		return err
	}
	defer out.Close()

	if _, err := io.Copy(out, resp.Body); err != nil {
		return err
	}
	return out.Sync()
}

func (c *Client) fetchExpectedSHA256(ctx context.Context, rawURL, assetName string) (string, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, rawURL, nil)
	if err != nil {
		return "", err
	}
	if c.UserAgent != "" {
		req.Header.Set("User-Agent", c.UserAgent)
	}
	httpClient := c.HTTPClient
	if httpClient == nil {
		httpClient = &http.Client{Timeout: 20 * time.Second}
	}
	resp, err := httpClient.Do(req)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return "", fmt.Errorf("checksum download returned %s", resp.Status)
	}

	scanner := bufio.NewScanner(io.LimitReader(resp.Body, 64*1024))
	wantLower := strings.ToLower(assetName)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		fields := strings.Fields(line)
		if len(fields) == 1 && len(fields[0]) == 64 {
			return fields[0], nil
		}
		if len(fields) >= 2 {
			fileField := strings.ToLower(strings.TrimPrefix(fields[len(fields)-1], "*"))
			if filepath.Base(fileField) == wantLower && len(fields[0]) == 64 {
				return fields[0], nil
			}
		}
	}
	return "", scanner.Err()
}

func fileSHA256(path string) (string, error) {
	f, err := os.Open(path)
	if err != nil {
		return "", err
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return "", err
	}
	return hex.EncodeToString(h.Sum(nil)), nil
}

func verifyPEHeader(path string) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer f.Close()
	var header [2]byte
	if _, err := io.ReadFull(f, header[:]); err != nil {
		return errors.New("downloaded file is truncated")
	}
	if header[0] != 'M' || header[1] != 'Z' {
		return errors.New("downloaded file is not a valid Windows executable (missing MZ header)")
	}
	return nil
}

// replaceExecutable safely swaps targetExe even while it is running on Windows.
func replaceExecutable(targetExe, downloadedPath string) error {
	newPath := targetExe + ".new"
	oldPath := targetExe + ".old"

	if err := copyFile(downloadedPath, newPath); err != nil {
		return fmt.Errorf("stage updated binary: %w", err)
	}

	_ = os.Remove(oldPath)

	hadOriginal := false
	if _, err := os.Stat(targetExe); err == nil {
		hadOriginal = true
		if err := os.Rename(targetExe, oldPath); err != nil {
			_ = os.Remove(newPath)
			return fmt.Errorf("move current binary aside: %w", err)
		}
	}

	if err := os.Rename(newPath, targetExe); err != nil {
		if hadOriginal {
			_ = os.Rename(oldPath, targetExe)
		}
		_ = os.Remove(newPath)
		return fmt.Errorf("install updated binary: %w", err)
	}
	return nil
}

func copyFile(src, dst string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()

	out, err := os.OpenFile(dst, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o755)
	if err != nil {
		return err
	}
	defer out.Close()

	if _, err := io.Copy(out, in); err != nil {
		return err
	}
	return out.Sync()
}

func selectAssets(assets []Asset) (selected *Asset, mode string, checksum *Asset) {
	var binaryCandidate *Asset
	var installerCandidate *Asset

	for i := range assets {
		a := &assets[i]
		lower := strings.ToLower(a.Name)
		if lower == "gojo-windows-amd64.exe" || lower == "gojo_windows_amd64.exe" || lower == "gojo.exe" {
			binaryCandidate = a
		} else if strings.HasSuffix(lower, ".exe") && strings.Contains(lower, "setup") {
			installerCandidate = a
		}
	}

	if binaryCandidate != nil {
		selected = binaryCandidate
		mode = "binary"
	} else if installerCandidate != nil {
		selected = installerCandidate
		mode = "installer"
	}

	if selected != nil {
		wantSidecar := strings.ToLower(selected.Name) + ".sha256"
		for i := range assets {
			a := &assets[i]
			lower := strings.ToLower(a.Name)
			if lower == wantSidecar || lower == "checksums.txt" || lower == "sha256sums.txt" {
				checksum = a
				break
			}
		}
	}
	return selected, mode, checksum
}

func normalizeVersion(v string) string {
	v = strings.TrimSpace(v)
	v = strings.TrimPrefix(v, "v")
	v = strings.TrimPrefix(v, "V")
	return v
}

// CompareVersions compares two semver strings (ignoring leading 'v').
// Returns 1 if a > b, -1 if a < b, 0 if equal.
func CompareVersions(a, b string) int {
	aCore, aPre := splitPrerelease(normalizeVersion(a))
	bCore, bPre := splitPrerelease(normalizeVersion(b))

	aParts := parseVersionNums(aCore)
	bParts := parseVersionNums(bCore)
	maxLen := len(aParts)
	if len(bParts) > maxLen {
		maxLen = len(bParts)
	}
	for i := 0; i < maxLen; i++ {
		av, bv := 0, 0
		if i < len(aParts) {
			av = aParts[i]
		}
		if i < len(bParts) {
			bv = bParts[i]
		}
		if av > bv {
			return 1
		}
		if av < bv {
			return -1
		}
	}
	// Stable release beats prerelease of the same version number.
	if aPre == "" && bPre != "" {
		return 1
	}
	if aPre != "" && bPre == "" {
		return -1
	}
	return strings.Compare(aPre, bPre)
}

func splitPrerelease(v string) (string, string) {
	if idx := strings.IndexByte(v, '-'); idx >= 0 {
		return v[:idx], v[idx+1:]
	}
	return v, ""
}

func parseVersionNums(core string) []int {
	if core == "" {
		return nil
	}
	parts := strings.Split(core, ".")
	nums := make([]int, len(parts))
	for i, p := range parts {
		n, _ := strconv.Atoi(p)
		nums[i] = n
	}
	return nums
}

// RestartSelf launches a detached copy of targetExe with the given args.
func RestartSelf(targetExe string, args []string) error {
	cmd := platform.HiddenCommand(targetExe, args...)
	cmd.Dir = filepath.Dir(targetExe)
	return cmd.Start()
}

// WatchOptions configures background auto-update checks during `gojo --watch`.
type WatchOptions struct {
	CurrentVersion string
	Interval       time.Duration
	InitialDelay   time.Duration
	RestartArgs    []string
	OnStatus       func(string)
	OnRestart      func()
}

// StartBackgroundLoop periodically checks GitHub Releases and applies updates automatically.
// Returns a trigger function to request an immediate check (for example from the tray menu).
func StartBackgroundLoop(ctx context.Context, opts WatchOptions) func() {
	if opts.Interval <= 0 {
		opts.Interval = DefaultCheckInterval
	}
	if opts.InitialDelay <= 0 {
		opts.InitialDelay = InitialCheckDelay
	}

	trigger := make(chan struct{}, 1)
	client := NewClient(opts.CurrentVersion)

	runCheck := func(manual bool) {
		checkCtx, cancel := context.WithTimeout(ctx, 30*time.Second)
		defer cancel()

		res, err := client.Check(checkCtx, opts.CurrentVersion)
		if err != nil {
			log.Printf("Auto-update check failed: %v", err)
			if manual && opts.OnStatus != nil {
				opts.OnStatus("Update check failed")
			}
			return
		}
		if !res.UpdateAvailable {
			if manual {
				log.Printf("Gojo is up to date (v%s)", res.CurrentVersion)
				if opts.OnStatus != nil {
					opts.OnStatus("Up to date (v" + res.CurrentVersion + ")")
				}
			}
			return
		}

		log.Printf("Gojo update available: v%s -> v%s (%s)", res.CurrentVersion, res.LatestVersion, res.Release.HTMLURL)
		if opts.OnStatus != nil {
			opts.OnStatus("Updating to v" + res.LatestVersion + "...")
		}

		applyCtx, applyCancel := context.WithTimeout(ctx, 4*time.Minute)
		defer applyCancel()

		applied, err := client.Apply(applyCtx, res, "")
		if err != nil {
			log.Printf("Auto-update apply failed: %v", err)
			if opts.OnStatus != nil {
				opts.OnStatus("Update failed (v" + res.LatestVersion + ")")
			}
			return
		}

		log.Printf("Gojo updated from v%s to v%s via %s (%s)", applied.PreviousVersion, applied.NewVersion, applied.AssetName, applied.Mode)
		if applied.Mode == "binary" {
			restartArgs := opts.RestartArgs
			if len(restartArgs) == 0 {
				restartArgs = []string{"--watch"}
			}
			if err := RestartSelf(applied.TargetPath, restartArgs); err != nil {
				log.Printf("Updated Gojo restart failed: %v", err)
				return
			}
			log.Printf("Restarted Gojo v%s; shutting down previous process", applied.NewVersion)
			if opts.OnRestart != nil {
				opts.OnRestart()
			}
		} else if opts.OnRestart != nil {
			opts.OnRestart()
		}
	}

	go func() {
		initialTimer := time.NewTimer(opts.InitialDelay)
		defer initialTimer.Stop()
		ticker := time.NewTicker(opts.Interval)
		defer ticker.Stop()

		for {
			select {
			case <-ctx.Done():
				return
			case <-initialTimer.C:
				runCheck(false)
			case <-ticker.C:
				runCheck(false)
			case <-trigger:
				runCheck(true)
			}
		}
	}()

	return func() {
		select {
		case trigger <- struct{}{}:
		default:
		}
	}
}

func FormatCheck(res CheckResult) string {
	if !res.UpdateAvailable {
		return fmt.Sprintf("Gojo is up to date (v%s, latest on GitHub: v%s)", res.CurrentVersion, res.LatestVersion)
	}
	assetInfo := "no Windows asset attached"
	if res.SelectedAsset != nil {
		assetInfo = fmt.Sprintf("%s (%s)", res.SelectedAsset.Name, res.AssetMode)
	}
	return fmt.Sprintf("Update available: v%s -> v%s [%s]\nRelease: %s",
		res.CurrentVersion, res.LatestVersion, assetInfo, res.Release.HTMLURL)
}

func FormatApply(res ApplyResult) string {
	note := "updated binary in place"
	if res.Mode == "installer" {
		note = "launched silent Windows installer"
	}
	checksumNote := ""
	if res.ChecksumOK {
		checksumNote = ", SHA-256 verified"
	}
	return fmt.Sprintf("Updated Gojo v%s -> v%s (%s, %s%s) at %s",
		res.PreviousVersion, res.NewVersion, res.AssetName, note, checksumNote, res.TargetPath)
}
