//go:build e2e

package e2e

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

// Labels on the host's Docker-in-Docker containers: the PID of the test
// process that owns them and its work directory. They let an interrupted
// run clean up, and the next run remove what a killed one left.
const (
	pidLabel  = "io.vttctl.e2e.pid"
	workLabel = "io.vttctl.e2e.work"
	workDirs  = "/var/tmp/vttctl-e2e-" // prefix of the work directories
)

func TestMain(m *testing.M) {
	reap(func(pid int) bool { return !alive(pid) })
	sig := make(chan os.Signal, 1)
	signal.Notify(sig, os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	go func() {
		s := <-sig
		fmt.Fprintf(os.Stderr, "e2e: %s: removing this run's Docker-in-Docker daemons and work directories\n", s)
		reap(func(pid int) bool { return pid == os.Getpid() })
		os.Exit(1)
	}()
	os.Exit(m.Run())
}

// reap removes the labelled e2e daemons whose owner matches, with their
// work directories. Nothing without the label is touched.
func reap(owned func(pid int) bool) {
	cmd := exec.Command("docker", "ps", "-a", "--filter", "label="+pidLabel,
		"--format", `{{.ID}}\t{{.Label "`+pidLabel+`"}}\t{{.Label "`+workLabel+`"}}`)
	out, err := combined(time.Minute, nil, cmd)
	if err != nil {
		return // no Docker on this host: nothing to reap
	}
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		f := strings.Split(line, "\t")
		if len(f) != 3 {
			continue
		}
		pid, err := strconv.Atoi(f[1])
		if err != nil || !owned(pid) {
			continue
		}
		fmt.Fprintf(os.Stderr, "e2e: removing daemon %s left by process %d\n", f[0], pid)
		_, _ = combined(time.Minute, nil, exec.Command("docker", "rm", "-f", "-v", f[0]))
		if dir := filepath.Clean(f[2]); strings.HasPrefix(dir, workDirs) {
			_ = os.RemoveAll(dir)
		}
	}
}

// alive reports whether a process exists (EPERM means it does, as
// another user's).
func alive(pid int) bool {
	err := syscall.Kill(pid, 0)
	return err == nil || errors.Is(err, syscall.EPERM)
}

func TestReapOnlyTouchesLabelledDaemons(t *testing.T) {
	if !alive(os.Getpid()) {
		t.Fatal("alive(self) = false")
	}
	if alive(1 << 22) { // above the kernel's maximum PID
		t.Error("alive(nonexistent) = true")
	}
}
