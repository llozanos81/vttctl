package logx

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestFileGetsPlainTaggedLines(t *testing.T) {
	path := filepath.Join(t.TempDir(), "logs", "vttctl.log")
	f := NewFile(path)
	var term bytes.Buffer
	l := New(&term, true, false).WithFile(f, "backup")
	l.Now = func() time.Time { return time.Date(2026, 1, 2, 3, 4, 5, 0, time.UTC) }
	if _, err := os.Stat(path); err == nil {
		t.Fatal("file created before the first line")
	}
	l.OKf("Backup %s", "done")
	l.Errorf("oops")
	_ = f.Close()
	got, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	want := "[2026-01-02 03:04:05] [INFO] [backup] * Backup done [OK]\n[2026-01-02 03:04:05] [ERROR] [backup] * oops\n"
	if string(got) != want {
		t.Errorf("file:\n%q\nwant\n%q", got, want)
	}
	if !strings.Contains(term.String(), "\033[") {
		t.Error("terminal lost its colors")
	}
}

func TestFileRotatesAndNeverFails(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "vttctl.log")
	if err := os.WriteFile(path, bytes.Repeat([]byte("x"), MaxFileSize+1), 0o640); err != nil {
		t.Fatal(err)
	}
	f := NewFile(path)
	if _, err := f.Write([]byte("new\n")); err != nil {
		t.Fatal(err)
	}
	_ = f.Close()
	if got, _ := os.ReadFile(path); string(got) != "new\n" {
		t.Errorf("after rotation: %q", got)
	}
	if st, err := os.Stat(path + ".1"); err != nil || st.Size() != MaxFileSize+1 {
		t.Errorf("rotated file: %v %v", st, err)
	}
	// No home yet: nothing is created.
	missing := filepath.Join(dir, "home", "logs", "vttctl.log")
	if _, err := NewFile(missing).Write([]byte("x\n")); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(dir, "home")); err == nil {
		t.Error("the log created the home")
	}
	// A path that cannot be created is ignored.
	bad := NewFile(filepath.Join(path, "not-a-dir", "x.log"))
	if n, err := bad.Write([]byte("line\n")); err != nil || n != 5 {
		t.Errorf("write to an impossible path: %d %v", n, err)
	}
}
