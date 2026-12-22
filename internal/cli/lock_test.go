package cli

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/execx"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/lock"
)

func TestMutatingCommandsTakeTheLock(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	held, err := lock.Acquire(filepath.Join(h.home, "vttctl.lock"), "restore big.tar")
	if err != nil {
		t.Fatal(err)
	}
	err = h.run("stop")
	if !errors.Is(err, lock.ErrBusy) || !strings.Contains(err.Error(), "restore big.tar") {
		t.Fatalf("stop while locked: %v", err)
	}
	if n := len(h.fake.Calls); n != 0 {
		t.Errorf("stop ran %d commands while locked: %v", n, h.fake.Commands())
	}
	// Reading never waits for a change in progress.
	if err := h.run("version"); err != nil {
		t.Errorf("version while locked: %v", err)
	}
	if err := h.run("status", "--json"); err != nil && errors.Is(err, lock.ErrBusy) {
		t.Errorf("status while locked: %v", err)
	}
	held.Release()

	// The lock is released after each command, also after a failure.
	if err := h.run("stop"); err != nil {
		t.Fatalf("stop: %v", err)
	}
	if err := h.run("stop"); err != nil {
		t.Fatalf("second stop: %v", err)
	}
}

func TestReadOnlyCommandsAreKnown(t *testing.T) {
	root := NewRootCmd(newHarness(t).app)
	for path := range readOnly {
		args := strings.Fields(path)
		if c, _, err := root.Find(args); err != nil || c.CommandPath() != "vttctl "+path {
			t.Errorf("readOnly lists %q, which is not a command", path)
		}
	}
}

// A second backup on the same day must not replace the first one: that
// may be the last good copy.
func TestSameDayBackupKeepsTheEarlierOne(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.run("validate")
	h.fake.On("docker run --rm -v foundryvtt_UserData:/source:ro", execx.Response{Stdout: tarBytes(t, "source/Data/worlds/x.db")})
	if err := h.run("backup"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	dir := filepath.Join(h.home, "backups", "FoundryVTT")
	first := filepath.Join(dir, "foundry_userdata_13.346-20260102.tar")
	before, err := os.ReadFile(first)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(first, append(before, "marker"...), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := h.run("backup"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if b, _ := os.ReadFile(first); !strings.HasSuffix(string(b), "marker") {
		t.Error("the first backup of the day was replaced")
	}
	second := filepath.Join(dir, "foundry_userdata_13.346-20260102.030405.tar")
	if _, err := os.Stat(second); err != nil {
		t.Errorf("second backup: %v", err)
	}
	if v, d := foundry.ParseBackupName(filepath.Base(second)); v != "13.346" || d != "20260102" {
		t.Errorf("second name parses as %q %q", v, d)
	}
}

func TestCleanupRefusesVersionsInUse(t *testing.T) {
	setup := func() *harness {
		h := newHarness(t)
		h.writeEnv(t, "DEFAULT_VER=13.351\n")
		for _, v := range []string{"13.351", "12.343"} {
			_ = os.MkdirAll(filepath.Join(h.home, "FoundryVTT", v), 0o755)
		}
		return h
	}
	extracted := func(h *harness, v string) bool {
		_, err := os.Stat(filepath.Join(h.home, "FoundryVTT", v))
		return err == nil
	}

	// The running version: refused before anything is deleted.
	h := setup()
	h.fake.On("docker ps -aq --filter ancestor=foundryvtt:12.343", execx.Response{Stdout: "abc\n"})
	if err := h.run("-y", "cleanup", "12.343"); err == nil || !strings.Contains(err.Error(), "in use") {
		t.Errorf("running version: %v", err)
	}
	if !extracted(h, "12.343") {
		t.Error("files of a running version were deleted")
	}

	// DEFAULT_VER: refused even with --yes (/admin always passes it).
	h = setup()
	if err := h.run("-y", "cleanup", "13.351"); err == nil || !strings.Contains(err.Error(), "DEFAULT_VER") {
		t.Errorf("DEFAULT_VER: %v", err)
	}
	if !extracted(h, "13.351") {
		t.Error("DEFAULT_VER was deleted")
	}

	// Another stopped version is deleted.
	h = setup()
	if err := h.run("-y", "cleanup", "12.343"); err != nil || extracted(h, "12.343") {
		t.Errorf("stopped version: %v, still there: %v", err, extracted(h, "12.343"))
	}

	// --all needs every version stopped, and then removes them all.
	h = setup()
	h.fake.On("docker ps -aq --filter ancestor=foundryvtt:13.351", execx.Response{Stdout: "abc\n"})
	if err := h.run("-y", "cleanup", "--all"); err == nil || !extracted(h, "12.343") || !extracted(h, "13.351") {
		t.Errorf("--all while running: %v", err)
	}
	h = setup()
	if err := h.run("-y", "cleanup", "--all"); err != nil || extracted(h, "12.343") || extracted(h, "13.351") {
		t.Errorf("--all: %v", err)
	}
}

func TestBackupRefusedWithoutDiskSpace(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.run("validate")
	h.fake.On("docker run --rm -v foundryvtt_UserData:/source:ro "+docker.BusyboxImage+" du", execx.Response{Stdout: "9999999999999\t/source\n"})
	h.fake.On("docker run --rm -v foundryvtt_UserData:/source:ro", execx.Response{Stdout: tarBytes(t, "source/Data/worlds/x.db")})
	err := h.run("backup", "--stop")
	if err == nil || !strings.Contains(err.Error(), "not enough disk space") {
		t.Fatalf("backup: %v", err)
	}
	for _, c := range h.fake.Commands() {
		if strings.Contains(c, " stop app") {
			t.Error("FoundryVTT was stopped for a backup that cannot fit")
		}
	}
	matches, _ := filepath.Glob(filepath.Join(h.home, "backups", "FoundryVTT", "*.tar*"))
	if len(matches) != 0 {
		t.Errorf("files left: %v", matches)
	}
}

// lockProbe runs commands for real and, when one is a `refresh`, records
// whether the installation lock could be taken at that moment.
type lockProbe struct {
	execx.OS
	path    string
	freeFor []string
}

func (p *lockProbe) Run(ctx context.Context, c execx.Cmd) error {
	if len(c.Args) > 0 && c.Args[len(c.Args)-1] == "refresh" {
		if l, err := lock.Acquire(p.path, "probe"); err == nil {
			p.freeFor = append(p.freeFor, "refresh")
			l.Release()
		}
	}
	return p.OS.Run(ctx, c)
}

func TestSelfUpdateHandsTheLockToRefresh(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.app.Version = "v1.0.0"
	probe := &lockProbe{path: filepath.Join(h.home, "vttctl.lock")}
	h.app.Runner = probe
	srv := releaseServer(t, "v1.2.0")
	h.app.ReleaseAPI = srv.URL + "/latest"
	h.app.ReleaseBase = srv.URL + "/dl"
	if err := h.run("self-update", "--verify", "skip"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if len(probe.freeFor) != 1 {
		t.Fatal("refresh ran while self-update still held the lock: it would refuse to run")
	}
}
