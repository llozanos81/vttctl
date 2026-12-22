//go:build e2e

package e2e

import (
	"bytes"
	"flag"
	"fmt"
	"os/exec"
	"regexp"
	"strings"
	"testing"
	"time"
)

// Time limits for external commands. Every command the suite runs gets
// one, so a stuck docker, node or install.sh fails the test with its
// output instead of hanging the run.
const (
	dockerTimeout  = 10 * time.Minute // docker CLI (pulls included)
	buildTimeout   = 5 * time.Minute  // go build
	scriptTimeout  = 10 * time.Minute // install.sh, self-update
	vttctlTimeout  = 20 * time.Minute // vttctl (builds FoundryVTT images)
	browserTimeout = 20 * time.Minute // the /admin page in Chromium (waits for jobs)
	// waitDelay closes the output pipes this long after the process
	// exits or is killed, even if a child still holds them.
	waitDelay = 5 * time.Second
	// heartbeat is how often a long command reports that it still runs.
	heartbeat = time.Minute
)

// combined runs cmd with a time limit and returns its combined output.
// logf, if not nil, gets a line every minute while the command runs, so a
// slow step is visible with -v.
func combined(timeout time.Duration, logf func(string, ...any), cmd *exec.Cmd) ([]byte, error) {
	var b bytes.Buffer
	if cmd.Stdout == nil && cmd.Stderr == nil {
		cmd.Stdout, cmd.Stderr = &b, &b
	}
	cmd.WaitDelay = waitDelay
	if err := cmd.Start(); err != nil {
		return nil, err
	}
	killed := make(chan struct{})
	timer := time.AfterFunc(timeout, func() {
		close(killed)
		_ = cmd.Process.Kill()
	})
	done := make(chan struct{})
	if logf != nil {
		go func() {
			start := time.Now()
			tick := time.NewTicker(heartbeat)
			defer tick.Stop()
			for {
				select {
				case <-done:
					return
				case <-tick.C:
					logf("still running %s (%s)", describe(cmd), time.Since(start).Round(time.Second))
				}
			}
		}()
	}
	err := cmd.Wait()
	close(done)
	timer.Stop()
	select {
	case <-killed:
		return b.Bytes(), fmt.Errorf("%s timed out after %s and was killed: %w", describe(cmd), timeout, err)
	default:
	}
	return b.Bytes(), err
}

// describe names a command for messages: program and first arguments.
func describe(cmd *exec.Cmd) string {
	args := cmd.Args
	if len(args) > 4 {
		args = append(args[:4:4], "…")
	}
	return strings.Join(args, " ")
}

func TestCombinedKillsHungCommands(t *testing.T) {
	// The background sleep keeps the output pipe open after sh is killed:
	// without WaitDelay, Wait would block for a minute.
	start := time.Now()
	out, err := combined(time.Second, nil, exec.Command("sh", "-c", "echo started; sleep 60 & sleep 60"))
	if err == nil || !strings.Contains(err.Error(), "timed out after 1s") {
		t.Fatalf("err = %v", err)
	}
	if !strings.Contains(string(out), "started") {
		t.Errorf("output before the timeout is lost: %q", out)
	}
	if d := time.Since(start); d > time.Second+waitDelay+2*time.Second {
		t.Errorf("returned after %s", d)
	}
	if out, err := combined(time.Minute, nil, exec.Command("sh", "-c", "echo ok")); err != nil || string(out) != "ok\n" {
		t.Errorf("normal command: %q, %v", out, err)
	}
}

// selected reports whether -run selects the TestEndToEnd group name (the
// second element of the pattern). Groups are independent: each needs only
// the base install, which always runs.
func selected(t *testing.T, name string) bool {
	t.Helper()
	f := flag.Lookup("test.run")
	if f == nil {
		return true
	}
	parts := strings.Split(f.Value.String(), "/")
	if len(parts) < 2 || parts[1] == "" {
		return true
	}
	ok, err := regexp.MatchString(parts[1], name)
	if err != nil {
		t.Fatalf("-run %q: %v", f.Value.String(), err)
	}
	return ok
}
