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
	inVolume(t, src, `mkdir -p /v/Data/worlds/w /v/Config && echo '{"id":"w","coreVersion":"12.343"}' > /v/Data/worlds/w/world.json && echo '{}' > /v/Config/options.json`)
	inVolume(t, dst, "mkdir -p /v/Data/worlds/old /v/Logs && echo old > /v/Data/worlds/old/world.json")

	worlds, err := VolumeWorlds(ctx, realClient(), src)
	if err != nil || len(worlds) != 1 || worlds[0].CoreVersion != "12.343" {
		t.Fatalf("worlds %+v %v", worlds, err)
	}
	dir := t.TempDir()
	f, err := Create(ctx, realClient(), dir, src, "foundry_userdata_13.346-20260102.tar", Manifest{FoundryVersion: "13.346", Worlds: worlds})
	if err != nil {
		t.Fatal(err)
	}
	if m, ok, err := ReadManifest(f.Path); !ok || err != nil || m.Oldest() != "12.343" || m.Newest() != "13.346" {
		t.Fatalf("manifest %+v %v %v", m, ok, err)
	}
	if f.Size == 0 || len(f.MD5) != 32 {
		t.Fatalf("%+v", f)
	}
	if n, err := DetectStrip(f.Path); err != nil || n != 1 {
		t.Fatalf("strip %d %v", n, err)
	}
	if err := Restore(ctx, realClient(), f.Path, dst, 3000, 3001, RestoreOptions{}); err != nil {
		t.Fatal(err)
	}
	// The previous content (Logs, the old world) is replaced.
	if got := inVolume(t, dst, "stat -c %u:%g /v/Data/worlds/w/world.json; ls -A /v; ls /v/Data/worlds"); got != "3000:3001\nConfig\nData\nw" {
		t.Errorf("restored volume:\n%s", got)
	}

	// An archive that turns out to be unsafe halfway leaves the volume as
	// it was.
	var b bytes.Buffer
	tw := tar.NewWriter(&b)
	for _, n := range []string{"Data/worlds/bad/world.json", "Data/../../escape"} {
		tw.WriteHeader(&tar.Header{Name: n, Mode: 0o644, Typeflag: tar.TypeReg, Size: 2})
		tw.Write([]byte("ok"))
	}
	tw.Close()
	bad := filepath.Join(dir, "bad.tar")
	os.WriteFile(bad, b.Bytes(), 0o644)
	if err := Restore(ctx, realClient(), bad, dst, 3000, 3001, RestoreOptions{}); err == nil || !strings.Contains(err.Error(), "unsafe path") {
		t.Fatalf("unsafe archive: %v", err)
	}
	if got := inVolume(t, dst, "ls -A /v; ls /v/Data/worlds"); got != "Config\nData\nw" {
		t.Errorf("not rolled back:\n%s", got)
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
			if err := Restore(ctx, realClient(), p, dst, 3000, 3000, RestoreOptions{}); err != nil {
				t.Fatal(err)
			}
			if got := inVolume(t, dst, "cat /v/Data/x.txt 2>/dev/null || find /v"); got != "ok" {
				t.Errorf("Data/x.txt not at the volume root:\n%s", got)
			}
		})
	}
}

// An archive whose directories lack the execute bit must still leave a
// volume FoundryVTT (uid 3000) can write to.
func TestIntegrationRestoreFixesModes(t *testing.T) {
	ctx := context.Background()
	var b bytes.Buffer
	tw := tar.NewWriter(&b)
	for _, h := range []*tar.Header{
		{Name: "Data/", Mode: 0o644, Typeflag: tar.TypeDir},
		{Name: "Data/worlds/", Mode: 0o600, Typeflag: tar.TypeDir},
		{Name: "Data/worlds/w.txt", Mode: 0o400, Typeflag: tar.TypeReg, Size: 2},
	} {
		tw.WriteHeader(h)
		if h.Size > 0 {
			tw.Write([]byte("ok"))
		}
	}
	tw.Close()
	p := filepath.Join(t.TempDir(), "modes.tar")
	os.WriteFile(p, b.Bytes(), 0o644)
	dst := scratchVolume(t)
	if err := Restore(ctx, realClient(), p, dst, 3000, 3000, RestoreOptions{}); err != nil {
		t.Fatal(err)
	}
	if got := inVolume(t, dst, "stat -c '%a %n' /v/Data /v/Data/worlds /v/Data/worlds/w.txt"); got != "744 /v/Data\n700 /v/Data/worlds\n600 /v/Data/worlds/w.txt" {
		t.Errorf("modes after restore:\n%s", got)
	}
}
