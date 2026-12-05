package updater

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestCompareVersions(t *testing.T) {
	cases := []struct {
		a, b string
		want int
	}{
		{"0.2.0", "0.2.0", 0},
		{"v0.2.1", "0.2.0", 1},
		{"v0.10.0", "v0.2.9", 1},
		{"0.1.9", "0.2.0", -1},
		{"0.2.0", "0.2.0-rc1", 1},
		{"1.0.0", "0.99.99", 1},
	}
	for _, tc := range cases {
		if got := CompareVersions(tc.a, tc.b); got != tc.want {
			t.Errorf("CompareVersions(%q, %q) = %d, want %d", tc.a, tc.b, got, tc.want)
		}
	}
}

func TestCheckAndApplyBinaryUpdateWithSHA256(t *testing.T) {
	newBinary := []byte("MZ-fake-new-gojo-v0.3.0-binary-payload")
	sum := sha256.Sum256(newBinary)
	sumHex := hex.EncodeToString(sum[:])

	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/repos/velumix/gojo/releases/latest":
			_ = json.NewEncoder(w).Encode(Release{
				TagName: "v0.3.0",
				Name:    "Gojo v0.3.0",
				HTMLURL: "https://github.com/velumix/gojo/releases/tag/v0.3.0",
				Assets: []Asset{
					{Name: "gojo-windows-amd64.exe", DownloadURL: srv.URL + "/download/gojo-windows-amd64.exe", Size: int64(len(newBinary))},
					{Name: "Gojo-Setup-0.3.0-win64.exe", DownloadURL: srv.URL + "/download/setup.exe", Size: 100},
					{Name: "checksums.txt", DownloadURL: srv.URL + "/download/checksums.txt"},
				},
			})
		case "/download/gojo-windows-amd64.exe":
			_, _ = w.Write(newBinary)
		case "/download/checksums.txt":
			_, _ = w.Write([]byte(sumHex + "  gojo-windows-amd64.exe\n"))
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	client := &Client{
		Repo:       "velumix/gojo",
		APIBase:    srv.URL,
		HTTPClient: srv.Client(),
	}

	checkRes, err := client.Check(context.Background(), "0.2.0")
	if err != nil {
		t.Fatal(err)
	}
	if !checkRes.UpdateAvailable || checkRes.LatestVersion != "0.3.0" || checkRes.AssetMode != "binary" {
		t.Fatalf("unexpected check result: %#v", checkRes)
	}

	dir := t.TempDir()
	targetExe := filepath.Join(dir, "gojo.exe")
	if err := os.WriteFile(targetExe, []byte("MZ-old-v0.2.0"), 0o755); err != nil {
		t.Fatal(err)
	}

	applyRes, err := client.Apply(context.Background(), checkRes, targetExe)
	if err != nil {
		t.Fatal(err)
	}
	if !applyRes.ChecksumOK || applyRes.Mode != "binary" || applyRes.NewVersion != "0.3.0" {
		t.Fatalf("unexpected apply result: %#v", applyRes)
	}

	gotBytes, err := os.ReadFile(targetExe)
	if err != nil {
		t.Fatal(err)
	}
	if string(gotBytes) != string(newBinary) {
		t.Fatalf("updated binary = %q, want %q", string(gotBytes), string(newBinary))
	}
	if _, err := os.Stat(targetExe + ".old"); err != nil {
		t.Fatalf("expected backup %s.old to exist until next startup: %v", targetExe, err)
	}
}

func TestApplyRejectsBadChecksum(t *testing.T) {
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/download/gojo.exe":
			_, _ = w.Write([]byte("MZ-tampered-binary"))
		case "/download/checksums.txt":
			_, _ = w.Write([]byte(strings.Repeat("a", 64) + "  gojo-windows-amd64.exe\n"))
		}
	}))
	defer srv.Close()

	client := &Client{HTTPClient: srv.Client()}
	dir := t.TempDir()
	targetExe := filepath.Join(dir, "gojo.exe")
	_ = os.WriteFile(targetExe, []byte("MZ-original"), 0o755)

	_, err := client.Apply(context.Background(), CheckResult{
		CurrentVersion:  "0.2.0",
		LatestVersion:   "0.3.0",
		UpdateAvailable: true,
		AssetMode:       "binary",
		SelectedAsset:   &Asset{Name: "gojo-windows-amd64.exe", DownloadURL: srv.URL + "/download/gojo.exe"},
		ChecksumAsset:   &Asset{Name: "checksums.txt", DownloadURL: srv.URL + "/download/checksums.txt"},
	}, targetExe)
	if err == nil || !strings.Contains(err.Error(), "SHA-256 mismatch") {
		t.Fatalf("expected SHA-256 mismatch error, got %v", err)
	}

	// Original binary must remain untouched!
	got, _ := os.ReadFile(targetExe)
	if string(got) != "MZ-original" {
		t.Fatalf("original binary was modified on checksum failure: %q", string(got))
	}
}
