// Package lock keeps two vttctl commands from changing an installation at
// the same time: the CLI, /admin jobs (containers that mount the home at
// the same path) and the scheduled units all take the same flock(2) on
// ~/.vttctl/vttctl.lock. The kernel drops it when the process ends, even
// if it is killed, so a stale lock cannot remain.
package lock

import (
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"syscall"
	"time"
)

// ErrBusy is matched by errors.Is when another command holds the lock.
var ErrBusy = errors.New("another vttctl command is changing this installation")

// BusyError names the command that holds the lock.
type BusyError struct{ Holder string }

func (e *BusyError) Error() string {
	if e.Holder == "" {
		return ErrBusy.Error() + "; wait for it to finish"
	}
	return ErrBusy.Error() + " (" + e.Holder + "); wait for it to finish"
}

// Is makes errors.Is(err, ErrBusy) true.
func (e *BusyError) Is(target error) bool { return target == ErrBusy }

// Lock is a held lock.
type Lock struct{ f *os.File }

// Acquire takes the lock at path without waiting. holder describes the
// command (e.g. "restore foo.tar") and is shown to whoever finds the lock
// taken.
func Acquire(path, holder string) (*Lock, error) {
	f, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o600) //nolint:gosec // vttctl's own lock file
	if err != nil {
		return nil, fmt.Errorf("open %s: %w", path, err)
	}
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil { //nolint:gosec // a file descriptor fits in int
		b, _ := io.ReadAll(io.LimitReader(f, 512))
		_ = f.Close()
		if errors.Is(err, syscall.EWOULDBLOCK) {
			return nil, &BusyError{Holder: strings.TrimSpace(string(b))}
		}
		return nil, fmt.Errorf("lock %s: %w", path, err)
	}
	info := fmt.Sprintf("%s, pid %d, since %s", holder, os.Getpid(), time.Now().Format("2006-01-02 15:04:05"))
	if err := f.Truncate(0); err == nil {
		_, _ = f.WriteAt([]byte(info+"\n"), 0)
	}
	return &Lock{f: f}, nil
}

// Release drops the lock. It is safe on a nil or released Lock.
func (l *Lock) Release() {
	if l == nil || l.f == nil {
		return
	}
	_ = l.f.Close() // closing the descriptor releases the flock
	l.f = nil
}
