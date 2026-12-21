package logx

import (
	"os"
	"path/filepath"
	"sync"
)

// MaxFileSize is the size at which a log file is rotated to <path>.1.
const MaxFileSize = 10 << 20

// File is an append-only log file under the vttctl home. It is opened on
// the first write, so commands that log nothing create nothing; it only
// writes once the home exists; and it
// never fails a command: when the file cannot be written (a read-only
// container, a full disk) the line still reaches the terminal.
type File struct {
	Path string

	mu     sync.Mutex
	f      *os.File
	failed bool
}

// NewFile returns a File writing to path.
func NewFile(path string) *File { return &File{Path: path} }

// Write appends p, rotating the file first when it is too large. Errors
// are swallowed (see File).
func (l *File) Write(p []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.failed {
		return len(p), nil
	}
	if l.f == nil {
		if err := l.open(); err != nil {
			l.failed = true
			return len(p), nil
		}
	}
	if _, err := l.f.Write(p); err != nil {
		l.failed = true
	}
	return len(p), nil
}

func (l *File) open() error {
	// Create logs/, but never the vttctl home itself: a command run
	// before `vttctl validate` must not leave an empty install behind.
	dir := filepath.Dir(l.Path)
	if _, err := os.Stat(filepath.Dir(dir)); err != nil {
		return err
	}
	if err := os.Mkdir(dir, 0o755); err != nil && !os.IsExist(err) {
		return err
	}
	if st, err := os.Stat(l.Path); err == nil && st.Size() > MaxFileSize {
		// Several vttctl processes may race here; losing one rotation
		// is harmless.
		_ = os.Rename(l.Path, l.Path+".1")
	}
	f, err := os.OpenFile(l.Path, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o640) //nolint:gosec // vttctl's own log file
	if err != nil {
		return err
	}
	l.f = f
	return nil
}

// Close closes the file if it was opened.
func (l *File) Close() error {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.f == nil {
		return nil
	}
	err := l.f.Close()
	l.f = nil
	return err
}
