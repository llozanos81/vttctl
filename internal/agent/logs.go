package agent

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"

	"github.com/llozanos81/vttctl/internal/docker"
)

// Log limits: the page asks for the last lines; a download sends the
// whole file (or this many container lines).
const (
	defaultLogTail  = 500
	maxLogTail      = 20000
	downloadLogTail = 100000
	maxJobLogs      = 50 // saved job logs listed
	readBlock       = 64 << 10
	maxTailBytes    = 8 << 20 // most read from a file's end for the page
)

// LogContainer is a container whose output /admin shows.
type LogContainer = docker.LogContainer

// ContainerLogger lists vttctl's Compose containers and reads their logs
// (docker.ContainerLogs).
type ContainerLogger interface {
	Containers(ctx context.Context) ([]LogContainer, error)
	Logs(ctx context.Context, id string, tail int) (string, error)
}

// LogSource is one log the page can show. Only these IDs are accepted,
// so a request can never name an arbitrary file or container.
type LogSource struct {
	ID    string `json:"id"`
	Group string `json:"group"`
	Title string `json:"title"`
	Size  int64  `json:"size,omitempty"`
	State string `json:"state,omitempty"`

	path      string // file sources
	container string // container sources
}

// logSources lists the readable logs: vttctl's own log, the containers of
// both Compose projects, and the newest saved job logs.
func (s *Server) logSources(ctx context.Context) ([]LogSource, error) {
	var out []LogSource
	if s.LogDir != "" {
		for _, f := range []struct{ id, name string }{{"vttctl", "vttctl.log"}, {"vttctl.1", "vttctl.log.1"}} {
			path := filepath.Join(s.LogDir, f.name)
			if st, err := os.Stat(path); err == nil {
				out = append(out, LogSource{ID: f.id, Group: "vttctl", Title: f.name, Size: st.Size(), path: path})
			}
		}
	}
	if s.ContainerLogs != nil {
		cs, err := s.ContainerLogs.Containers(ctx)
		if err != nil {
			return nil, err
		}
		for _, c := range cs {
			out = append(out, LogSource{ID: "container:" + c.Project + ":" + c.Service, Group: "Containers",
				Title: c.Project + " / " + c.Service, State: c.State, container: c.ID})
		}
	}
	if s.LogDir != "" {
		out = append(out, savedJobLogs(filepath.Join(s.LogDir, "jobs"))...)
	}
	return out, nil
}

func savedJobLogs(dir string) []LogSource {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil
	}
	var out []LogSource
	for _, e := range entries {
		id, ok := strings.CutSuffix(e.Name(), ".log")
		info, err := e.Info()
		if !ok || !jobIDRe.MatchString(id) || err != nil || !info.Mode().IsRegular() {
			continue
		}
		out = append(out, LogSource{ID: "job:" + id, Group: "Finished jobs", Title: id, Size: info.Size(), path: filepath.Join(dir, e.Name())})
	}
	// Job IDs start with the date: newest first.
	sort.Slice(out, func(a, b int) bool { return out[a].ID > out[b].ID })
	if len(out) > maxJobLogs {
		out = out[:maxJobLogs]
	}
	return out
}

func (s *Server) listLogs(w http.ResponseWriter, r *http.Request) {
	src, err := s.logSources(r.Context())
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"sources": src})
}

// readLog returns the last lines of one source, optionally filtered by a
// case-insensitive text and a minimum level, or downloads it.
func (s *Server) readLog(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	tail := defaultLogTail
	if v := q.Get("tail"); v != "" {
		n, err := strconv.Atoi(v)
		if err != nil || n < 1 {
			writeError(w, http.StatusBadRequest, errors.New("tail must be a positive number"))
			return
		}
		tail = min(n, maxLogTail)
	}
	sources, err := s.logSources(r.Context())
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	var src *LogSource
	for i := range sources {
		if sources[i].ID == q.Get("source") {
			src = &sources[i]
		}
	}
	if src == nil {
		writeError(w, http.StatusNotFound, fmt.Errorf("unknown log %q", q.Get("source")))
		return
	}
	if q.Get("download") == "1" {
		s.downloadLog(w, r, src)
		return
	}
	var lines []string
	truncated := false
	if src.path != "" {
		lines, truncated, err = tailLines(src.path, tail)
	} else {
		var text string
		text, err = s.ContainerLogs.Logs(r.Context(), src.container, tail)
		lines = splitLines(text)
		truncated = len(lines) >= tail
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	lines = filterLines(lines, q.Get("q"), q.Get("level"))
	text := strings.Join(lines, "\n")
	if text != "" {
		text += "\n"
	}
	writeJSON(w, http.StatusOK, map[string]any{"source": src, "text": text, "lines": len(lines), "truncated": truncated})
}

func (s *Server) downloadLog(w http.ResponseWriter, r *http.Request, src *LogSource) {
	name := logFileName(src.ID)
	if src.path != "" {
		name = filepath.Base(src.path)
	}
	w.Header().Set("Content-Type", "text/plain; charset=utf-8")
	w.Header().Set("Content-Disposition", `attachment; filename="`+name+`"`)
	if src.path != "" {
		f, err := os.Open(src.path) //nolint:gosec // a path from logSources
		if err != nil {
			writeError(w, http.StatusInternalServerError, err)
			return
		}
		defer f.Close()
		_, _ = io.Copy(w, f)
		return
	}
	text, err := s.ContainerLogs.Logs(r.Context(), src.container, downloadLogTail)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	_, _ = io.WriteString(w, text)
}

// logFileName turns a source ID into a download name made only of
// letters, digits, '.', '_' and '-', safe inside a quoted header value.
func logFileName(id string) string {
	return strings.Map(func(r rune) rune {
		if r < 128 && (r == '.' || r == '-' || r == '_' || r >= '0' && r <= '9' || r >= 'A' && r <= 'Z' || r >= 'a' && r <= 'z') {
			return r
		}
		return '_'
	}, id) + ".log"
}

// tailLines returns the last n lines of a file, reading it backwards in
// blocks so a large log costs only what is shown, and never more than
// maxTailBytes (a file may have very long lines). truncated reports that
// earlier lines exist.
func tailLines(path string, n int) (lines []string, truncated bool, err error) {
	f, err := os.Open(path) //nolint:gosec // a path from logSources
	if err != nil {
		return nil, false, err
	}
	defer f.Close()
	st, err := f.Stat()
	if err != nil {
		return nil, false, err
	}
	end := st.Size()
	var buf []byte
	for end > 0 && len(buf) < maxTailBytes && bytes.Count(buf, []byte{'\n'}) <= n {
		start := max(end-min(readBlock, int64(maxTailBytes-len(buf))), 0)
		block := make([]byte, end-start)
		if _, err := f.ReadAt(block, start); err != nil && !errors.Is(err, io.EOF) {
			return nil, false, err
		}
		buf = append(block, buf...)
		end = start
	}
	all := splitLines(string(buf))
	if end > 0 && len(all) > 0 {
		all = all[1:] // the first line may be partial
	}
	if len(all) > n {
		return all[len(all)-n:], true, nil
	}
	return all, end > 0, nil
}

func splitLines(s string) []string {
	s = strings.TrimSuffix(s, "\n")
	if s == "" {
		return nil
	}
	return strings.Split(s, "\n")
}

// levels orders vttctl's log levels for the "at least" filter.
var levels = map[string]int{"DEBUG": 0, "INFO": 1, "WARN": 2, "ERROR": 3}

// filterLines keeps lines containing q (case-insensitive) and, when level
// is set, vttctl lines of that level or higher.
func filterLines(lines []string, q, level string) []string {
	q = strings.ToLower(q)
	minLevel, byLevel := levels[strings.ToUpper(level)]
	if !byLevel && q == "" {
		return lines
	}
	var out []string
	for _, l := range lines {
		if q != "" && !strings.Contains(strings.ToLower(l), q) {
			continue
		}
		if byLevel && lineLevel(l) < minLevel {
			continue
		}
		out = append(out, l)
	}
	return out
}

// lineLevel reads "[ts] [LEVEL] …"; other lines count as INFO.
func lineLevel(l string) int {
	if _, rest, ok := strings.Cut(l, "] ["); ok {
		if lv, _, ok := strings.Cut(rest, "]"); ok {
			if n, ok := levels[lv]; ok {
				return n
			}
		}
	}
	return levels["INFO"]
}
