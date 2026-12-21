// Package logx prints vttctl's human-readable log lines:
//
//	[2026-01-02 03:04:05] [INFO] * message
//
// Colors are used only when the output is a terminal.
package logx

import (
	"fmt"
	"io"
	"strings"
	"sync"
	"time"
)

const (
	reset  = "\033[0m"
	cyan   = "\033[36m"
	green  = "\033[32m"
	yellow = "\033[33m"
	red    = "\033[31m"
)

// Logger writes leveled log lines.
type Logger struct {
	mu    sync.Mutex
	w     io.Writer
	file  io.Writer // uncolored copy of every line, e.g. a File
	tag   string    // the command, shown in the file's lines
	color bool
	debug bool
	// Now returns the timestamp for each line; tests replace it.
	Now func() time.Time
}

// WithFile also writes every line, without colors, to f, tagged with the
// command that wrote it (several vttctl processes share the file).
func (l *Logger) WithFile(f io.Writer, tag string) *Logger {
	l.file, l.tag = f, tag
	return l
}

// New returns a Logger writing to w.
func New(w io.Writer, color, debug bool) *Logger {
	return &Logger{w: w, color: color, debug: debug, Now: time.Now}
}

func (l *Logger) paint(color, s string) string {
	if !l.color {
		return s
	}
	return color + s + reset
}

func (l *Logger) line(level, color, suffix, format string, args ...any) {
	l.mu.Lock()
	defer l.mu.Unlock()
	msg := fmt.Sprintf(format, args...)
	ts := l.Now().Format("2006-01-02 15:04:05")
	fmt.Fprintf(l.w, "[%s] [%s] %s %s%s\n", ts, level, l.paint(color, "*"), msg, suffix)
	if l.file != nil {
		plain := strings.ReplaceAll(suffix, l.paint(green, "OK"), "OK")
		fmt.Fprintf(l.file, "[%s] [%s] [%s] * %s%s\n", ts, level, l.tag, msg, plain)
	}
}

// Debugf logs only when debug output is enabled.
func (l *Logger) Debugf(format string, args ...any) {
	if l.debug {
		l.line("DEBUG", cyan, "", format, args...)
	}
}

// Infof logs an informational message.
func (l *Logger) Infof(format string, args ...any) { l.line("INFO", green, "", format, args...) }

// Warnf logs a warning.
func (l *Logger) Warnf(format string, args ...any) { l.line("WARN", yellow, "", format, args...) }

// Errorf logs an error.
func (l *Logger) Errorf(format string, args ...any) { l.line("ERROR", red, "", format, args...) }

// OKf logs a successful step, ending the line with [OK].
func (l *Logger) OKf(format string, args ...any) {
	l.line("INFO", green, " ["+l.paint(green, "OK")+"]", format, args...)
}
