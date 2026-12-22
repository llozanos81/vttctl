package lock

import (
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestAcquireIsExclusive(t *testing.T) {
	path := filepath.Join(t.TempDir(), "vttctl.lock")
	l, err := Acquire(path, "restore foo.tar")
	if err != nil {
		t.Fatal(err)
	}
	// A second open file description conflicts even in the same process,
	// as another vttctl process (or a /admin job container) would.
	_, err = Acquire(path, "backup")
	var busy *BusyError
	if !errors.As(err, &busy) || !errors.Is(err, ErrBusy) {
		t.Fatalf("second Acquire: %v", err)
	}
	if !strings.Contains(err.Error(), "restore foo.tar") || !strings.Contains(err.Error(), "pid") {
		t.Errorf("message does not name the holder: %v", err)
	}
	l.Release()
	l.Release() // idempotent
	l2, err := Acquire(path, "backup")
	if err != nil {
		t.Fatalf("after Release: %v", err)
	}
	defer l2.Release()
	if info, err := os.Stat(path); err != nil || info.Mode().Perm() != 0o600 {
		t.Errorf("lock file: %v %v", info, err)
	}
}

func TestReleaseNil(t *testing.T) {
	var l *Lock
	l.Release() // a command that took no lock
}
