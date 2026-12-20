package home

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/llozanos81/vttctl/internal/config"
)

func TestSyncAssets(t *testing.T) {
	p := config.Paths{Home: t.TempDir()}
	if err := EnsureDirs(p); err != nil {
		t.Fatal(err)
	}
	written, err := SyncAssets(p)
	if err != nil || len(written) < 6 {
		t.Fatalf("%v %v", written, err)
	}
	info, err := os.Stat(filepath.Join(p.Foundry(), "docker-entrypoint.sh"))
	if err != nil || info.Mode().Perm() != 0o755 {
		t.Errorf("entrypoint: %v %v", info, err)
	}
	for _, f := range []string{p.ComposeProd(), p.ComposeDev(), p.FoundryJSON(), filepath.Join(p.Home, "docker", "nginx", "foundry.conf")} {
		if _, err := os.Stat(f); err != nil {
			t.Error(err)
		}
	}
	again, err := SyncAssets(p)
	if err != nil || len(again) != 0 {
		t.Errorf("second sync wrote %v (%v)", again, err)
	}
	os.WriteFile(p.ComposeProd(), []byte("edited"), 0o644)
	again, _ = SyncAssets(p)
	if len(again) != 1 {
		t.Errorf("edited file not restored: %v", again)
	}
}

func TestMigration(t *testing.T) {
	old := t.TempDir()
	mk := func(rel, body string) {
		p := filepath.Join(old, rel)
		os.MkdirAll(filepath.Dir(p), 0o755)
		os.WriteFile(p, []byte(body), 0o644)
	}
	mk(".env", "DEFAULT_VER=11.315\n")
	mk("FoundryVTT/11.315/package.json", "{}")
	mk("FoundryVTT/docker-entrypoint.sh", "old")
	mk("backups/FoundryVTT/foundry_userdata_11.315-20250101.tar", "tar")
	mk("backups/FoundryVTT/index.html", "old index")
	// downloads is a symlink to another disk, as on real installs.
	disk := t.TempDir()
	os.WriteFile(filepath.Join(disk, "FoundryVTT-11.315.zip"), []byte("zip"), 0o644)
	os.Symlink(disk, filepath.Join(old, "downloads"))

	to := config.Paths{Home: filepath.Join(t.TempDir(), ".vttctl")}
	EnsureDirs(to)
	os.WriteFile(filepath.Join(to.Backups(), "index.html"), []byte("new index"), 0o644)
	if err := (Migration{From: old, To: to}).Run(); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(to.Env()); string(b) != "DEFAULT_VER=11.315\n" {
		t.Errorf(".env: %q", b)
	}
	if _, err := os.Stat(filepath.Join(to.VersionDir("11.315"), "package.json")); err != nil {
		t.Error(err)
	}
	if _, err := os.Stat(filepath.Join(to.Backups(), "foundry_userdata_11.315-20250101.tar")); err != nil {
		t.Error(err)
	}
	if b, _ := os.ReadFile(filepath.Join(to.Backups(), "index.html")); string(b) != "new index" {
		t.Errorf("existing file overwritten: %q", b)
	}
	if _, err := os.Stat(filepath.Join(to.Foundry(), "docker-entrypoint.sh")); err == nil {
		t.Error("managed file migrated")
	}
	target, err := os.Readlink(to.Downloads())
	if err != nil || target != disk {
		t.Errorf("downloads link: %s %v", target, err)
	}
	if _, err := os.Stat(filepath.Join(to.Downloads(), "FoundryVTT-11.315.zip")); err != nil {
		t.Error(err)
	}
	if err := (Migration{From: to.Home, To: to}).Run(); err == nil {
		t.Error("same directory accepted")
	}
}
