// Package agent serves the /admin web interface. nginx proxies /admin/ to
// it after HTTP basic auth (its own login, see `vttctl admin password`); it
// is never published on a host port.
//
// Every action runs the vttctl binary itself in a detached job container
// (see docker.Jobs) with arguments built from a fixed catalog, so the web
// interface behaves exactly like the CLI and long jobs survive restarts of
// nginx and of the agent. Backup uploads are handled in-process: they are
// chunked and resumable because archives can be tens of GiB.
package agent

import (
	"context"
	"crypto/rand"
	_ "embed" // admin.html
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/docker"
)

//go:embed web/admin.html
var adminPage []byte

// DefaultMaxChunk is the largest upload chunk accepted. nginx's
// client_max_body_size for /admin/ must be at least this.
const DefaultMaxChunk = 128 << 20

// csrfHeader must be sent with every request that changes state. Browsers
// cannot add it to cross-site form posts, so a logged-in user's cached
// basic-auth credentials cannot be abused by another site.
const csrfHeader = "X-Requested-With"

// JobRunner starts and inspects job containers (docker.Jobs).
type JobRunner interface {
	Start(ctx context.Context, id, action, title string, args []string) error
	List(ctx context.Context) ([]docker.JobInfo, error)
	Logs(ctx context.Context, id string) (string, error)
	Prune(ctx context.Context) error
}

// Server implements the admin API. Dir is the published backups
// directory, Uploads a private directory on the same file system for
// partial uploads, and Secrets a private directory for download URLs
// handed to jobs.
type Server struct {
	Dir        string
	Uploads    string
	Secrets    string
	DevEnabled bool
	Version    string
	Jobs       JobRunner
	// Overview returns the dashboard data.
	Overview func(ctx context.Context) (any, error)
	// Refresh rewrites the /backups index.html and metadata.json.
	Refresh func() error
	// Free returns the bytes available in dir; nil uses statfs.
	Free     func(dir string) (uint64, error)
	MaxChunk int64
	Now      func() time.Time

	upload sync.Mutex // serializes upload writes
	start  sync.Mutex // serializes job starts
}

var nameRe = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._-]{0,199}$`)

// ValidName reports whether name is acceptable as a backup file name.
func ValidName(name string) error {
	if !nameRe.MatchString(name) || strings.Contains(name, "..") || filepath.Base(name) != name || !backup.IsArchive(name) {
		return fmt.Errorf("invalid file name %q: use letters, digits, '.', '_' or '-' and end in .tar, .tar.gz, .tgz or .tar.bz2", name)
	}
	return nil
}

var jobIDRe = regexp.MustCompile(`^[0-9]{8}-[0-9]{6}-[0-9a-f]{6}$`)

// Handler returns the HTTP handler for /admin/.
func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /admin/{$}", s.page)
	mux.HandleFunc("GET /admin/api/overview", s.overview)
	mux.HandleFunc("GET /admin/api/actions", s.actions)
	mux.HandleFunc("GET /admin/api/jobs", s.listJobs)
	mux.HandleFunc("GET /admin/api/jobs/{id}", s.jobDetail)
	mux.HandleFunc("POST /admin/api/jobs", s.startJob)
	mux.HandleFunc("GET /admin/api/uploads/{name}", s.uploadStatus)
	mux.HandleFunc("PUT /admin/api/uploads/{name}", s.uploadChunk)
	mux.HandleFunc("POST /admin/api/uploads/{name}/complete", s.uploadComplete)
	mux.HandleFunc("DELETE /admin/api/uploads/{name}", s.uploadAbort)
	return guard(mux)
}

func guard(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "no-store")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("X-Frame-Options", "DENY")
		if r.Method != http.MethodGet && r.Method != http.MethodHead {
			if r.Header.Get(csrfHeader) != "vttctl" || r.Header.Get("Sec-Fetch-Site") == "cross-site" {
				writeError(w, http.StatusForbidden, errors.New("missing "+csrfHeader+" header"))
				return
			}
		}
		next.ServeHTTP(w, r)
	})
}

func writeJSON(w http.ResponseWriter, code int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(v)
}

func writeError(w http.ResponseWriter, code int, err error) {
	writeJSON(w, code, map[string]string{"error": err.Error()})
}

func (s *Server) now() time.Time {
	if s.Now != nil {
		return s.Now()
	}
	return time.Now()
}

func (s *Server) maxChunk() int64 {
	if s.MaxChunk > 0 {
		return s.MaxChunk
	}
	return DefaultMaxChunk
}

func (s *Server) free(dir string) (uint64, error) {
	if s.Free != nil {
		return s.Free(dir)
	}
	return FreeBytes(dir)
}

// FreeBytes returns the space available to unprivileged users in dir.
func FreeBytes(dir string) (uint64, error) {
	var st syscall.Statfs_t
	if err := syscall.Statfs(dir, &st); err != nil {
		return 0, err
	}
	return st.Bavail * uint64(st.Bsize), nil //nolint:gosec // Bsize is positive
}

func (s *Server) page(w http.ResponseWriter, _ *http.Request) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Content-Security-Policy", "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-ancestors 'none'")
	_, _ = w.Write(adminPage)
}

func (s *Server) overview(w http.ResponseWriter, r *http.Request) {
	if s.Overview == nil {
		writeJSON(w, http.StatusOK, map[string]any{})
		return
	}
	v, err := s.Overview(r.Context())
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	writeJSON(w, http.StatusOK, v)
}

func (s *Server) actions(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{"actions": Catalog(s.DevEnabled), "maxChunk": s.maxChunk(), "version": s.Version})
}

func (s *Server) listJobs(w http.ResponseWriter, r *http.Request) {
	jobs, err := s.Jobs.List(r.Context())
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	if jobs == nil {
		jobs = []docker.JobInfo{}
	}
	writeJSON(w, http.StatusOK, map[string]any{"jobs": jobs})
}

func (s *Server) jobDetail(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("id")
	if !jobIDRe.MatchString(id) {
		writeError(w, http.StatusBadRequest, errors.New("invalid job id"))
		return
	}
	jobs, err := s.Jobs.List(r.Context())
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	for _, j := range jobs {
		if j.ID == id {
			log, err := s.Jobs.Logs(r.Context(), id)
			if err != nil {
				log += "\n(" + err.Error() + ")"
			}
			writeJSON(w, http.StatusOK, map[string]any{"job": j, "log": log})
			return
		}
	}
	writeError(w, http.StatusNotFound, errors.New("job not found"))
}

type jobRequest struct {
	Action  string            `json:"action"`
	Params  map[string]string `json:"params"`
	Confirm string            `json:"confirm"`
}

func (s *Server) newID() (string, error) {
	b := make([]byte, 3)
	if _, err := rand.Read(b); err != nil {
		return "", err
	}
	return s.now().UTC().Format("20060102-150405") + "-" + hex.EncodeToString(b), nil
}

func (s *Server) startJob(w http.ResponseWriter, r *http.Request) {
	var req jobRequest
	dec := json.NewDecoder(http.MaxBytesReader(w, r.Body, 64<<10))
	if err := dec.Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, fmt.Errorf("invalid request: %w", err))
		return
	}
	act, ok := Find(req.Action, s.DevEnabled)
	if !ok {
		writeError(w, http.StatusBadRequest, fmt.Errorf("unknown action %q", req.Action))
		return
	}
	if req.Params == nil {
		req.Params = map[string]string{}
	}
	if err := act.check(req.Params, s.Dir); err != nil {
		writeError(w, http.StatusBadRequest, err)
		return
	}
	if want := act.ConfirmWord(req.Params); want != "" && strings.TrimSpace(req.Confirm) != want {
		writeError(w, http.StatusBadRequest, fmt.Errorf("type %q to confirm", want))
		return
	}

	s.start.Lock()
	defer s.start.Unlock()
	ctx := r.Context()
	if !act.ReadOnly {
		jobs, err := s.Jobs.List(ctx)
		if err != nil {
			writeError(w, http.StatusInternalServerError, err)
			return
		}
		for _, j := range jobs {
			if j.State == "running" {
				if other, ok := Find(j.Action, true); !ok || !other.ReadOnly {
					writeJSON(w, http.StatusConflict, map[string]any{"error": "wait for the running job to finish: " + j.Title, "job": j})
					return
				}
			}
		}
	}
	id, err := s.newID()
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	args, err := act.args(req.Params, func(url string) (string, error) { return s.writeSecret(id, url) })
	if err != nil {
		writeError(w, http.StatusBadRequest, err)
		return
	}
	title := act.TitleFor(req.Params)
	if err := s.Jobs.Start(ctx, id, act.ID, title, args); err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	_ = s.Jobs.Prune(ctx)
	writeJSON(w, http.StatusAccepted, map[string]any{"job": docker.JobInfo{ID: id, Action: act.ID, Title: title, State: "running", Created: s.now()}})
}

// writeSecret stores a download URL for a job in a private file that
// `vttctl download --url-file` deletes after reading. Old files are removed.
func (s *Server) writeSecret(id, url string) (string, error) {
	if err := os.MkdirAll(s.Secrets, 0o700); err != nil {
		return "", err
	}
	if entries, err := os.ReadDir(s.Secrets); err == nil {
		for _, e := range entries {
			if info, err := e.Info(); err == nil && s.now().Sub(info.ModTime()) > time.Hour {
				_ = os.Remove(filepath.Join(s.Secrets, e.Name()))
			}
		}
	}
	p := filepath.Join(s.Secrets, id+".url")
	if err := os.WriteFile(p, []byte(url+"\n"), 0o600); err != nil {
		return "", err
	}
	return p, nil
}
