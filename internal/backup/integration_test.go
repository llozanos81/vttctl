//go:build integration

// Integration tests need a Docker daemon. They only use throwaway volumes
// named vttctl-it-*, never the real foundryvtt_UserData volume.
//
//	go test -tags integration ./internal/backup
package backup

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/execx"
)

func scratchVolume(t *testing.T) string {
	t.Helper()
	name := fmt.Sprintf("vttctl-it-%d", time.Now().UnixNano())
	if out, err := exec.Command("docker", "volume", "create", name).CombinedOutput(); err != nil {
		t.Skipf("docker unavailable: %v %s", err, out)
	}
	t.Cleanup(func() { exec.Command("docker", "volume", "rm", "-f", name).Run() })
	return name
}

func inVolume(t *testing.T, volume, script string) string {
	t.Helper()
	out, err := exec.Command("docker", "run", "--rm", "-v", volume+":/v", docker.BusyboxImage, "sh", "-c", script).CombinedOutput()
	if err != nil {
		t.Fatalf("%s: %v\n%s", script, err, out)
	}
	return strings.TrimSpace(string(out))
}

func realClient() *docker.Client {
	return &docker.Client{Runner: execx.OS{}, Stdout: os.Stderr, Stderr: os.Stderr}
}

func TestIntegrationBackupRestoreRoundTrip(t *testing.T) {
	ctx := context.Background()
	src, dst := scratchVolume(t), scratchVolume(t)
	inVolume(t, src, "mkdir -p /v/Data/worlds/w /v/Config && echo hello > /v/Data/worlds/w/world.json && echo '{}' > /v/Config/options.json")

	dir := t.TempDir()
	f, err := Create(ctx, realClient(), dir, src, "foundry_userdata_13.346-20260102.tar")
	if err != nil {
		t.Fatal(err)
	}
	if f.Size == 0 || len(f.MD5) != 32 {
		t.Fatalf("%+v", f)
	}
	if n, err := DetectStrip(f.Path); err != nil || n != 1 {
		t.Fatalf("strip %d %v", n, err)
	}
	if err := Restore(ctx, realClient(), f.Path, dst, 3000, 3001); err != nil {
		t.Fatal(err)
	}
	if got := inVolume(t, dst, "cat /v/Data/worlds/w/world.json; stat -c %u:%g /v/Data/worlds/w/world.json; ls /v"); got != "hello\n3000:3001\nConfig\nData" {
		t.Errorf("restored volume:\n%s", got)
	}
}

func TestIntegrationRestoreForeignArchives(t *testing.T) {
	ctx := context.Background()
	cases := map[string][]string{
		"plain.tar.gz":    {"Data/", "Data/x.txt", "Config/options.json"},
		"dotslash.tar.gz": {"./", "./Data/", "./Data/x.txt"},
		"nested.tar.gz":   {"home/foundry/userdata/Data/x.txt"},
	}
	for name, entries := range cases {
		t.Run(name, func(t *testing.T) {
			var b bytes.Buffer
			zw := gzip.NewWriter(&b)
			tw := tar.NewWriter(zw)
			for _, e := range entries {
				h := &tar.Header{Name: e, Mode: 0o644, Typeflag: tar.TypeReg, Size: 2}
				if strings.HasSuffix(e, "/") {
					h.Typeflag, h.Mode, h.Size = tar.TypeDir, 0o755, 0
				}
				tw.WriteHeader(h)
				if h.Size > 0 {
					tw.Write([]byte("ok"))
				}
			}
			tw.Close()
			zw.Close()
			p := filepath.Join(t.TempDir(), name)
			os.WriteFile(p, b.Bytes(), 0o644)
			dst := scratchVolume(t)
			if err := Restore(ctx, realClient(), p, dst, 3000, 3000); err != nil {
				t.Fatal(err)
			}
			if got := inVolume(t, dst, "cat /v/Data/x.txt 2>/dev/null || find /v"); got != "ok" {
				t.Errorf("Data/x.txt not at the volume root:\n%s", got)
			}
		})
	}
}
