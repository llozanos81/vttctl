package agent

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"strconv"
	"sync"
	"time"
)

// TerminalBackend runs interactive vttctl commands with a TTY
// (docker.Terminals).
type TerminalBackend interface {
	Create(ctx context.Context, id, action string, args []string) error
	Attach(ctx context.Context, id string) (io.ReadWriteCloser, error)
	Start(ctx context.Context, id string) error
	Resize(ctx context.Context, id string, cols, rows int) error
	Remove(ctx context.Context, id string) error
	RemoveAll(ctx context.Context) error
}

// Terminal session limits. Only commands from the catalog run in a
// session (never a free shell command line); input is not logged.
const (
	maxTerminals    = 2
	terminalIdle    = 15 * time.Minute
	terminalMaxLife = 4 * time.Hour
	terminalBuffer  = 256 << 10
	maxInput        = 16 << 10
)

type session struct {
	ID      string
	Action  string
	Title   string
	Created time.Time
	Done    bool

	mu       sync.Mutex
	buf      []byte // the last terminalBuffer bytes of output
	end      int64  // total bytes of output so far
	changed  chan struct{}
	conn     io.ReadWriteCloser
	lastUsed time.Time
}

// snapshot returns output from offset from on, the offset it ends at, a
// channel closed on the next change, and whether the session ended.
func (s *session) snapshot(from int64) ([]byte, int64, <-chan struct{}, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	start := s.end - int64(len(s.buf))
	if from < start {
		from = start
	}
	if from > s.end {
		from = s.end
	}
	out := append([]byte(nil), s.buf[from-start:]...)
	return out, s.end, s.changed, s.Done
}

// view is the session's JSON form.
func (s *session) view() map[string]any {
	s.mu.Lock()
	defer s.mu.Unlock()
	return map[string]any{"id": s.ID, "action": s.Action, "title": s.Title, "created": s.Created, "done": s.Done}
}

func (s *session) append(p []byte) {
	s.mu.Lock()
	s.buf = append(s.buf, p...)
	if over := len(s.buf) - terminalBuffer; over > 0 {
		s.buf = append([]byte(nil), s.buf[over:]...)
	}
	s.end += int64(len(p))
	close(s.changed)
	s.changed = make(chan struct{})
	s.mu.Unlock()
}

func (s *session) finish() {
	s.mu.Lock()
	if !s.Done {
		s.Done = true
		close(s.changed)
		s.changed = make(chan struct{})
	}
	s.mu.Unlock()
}

type terminals struct {
	mu       sync.Mutex
	sessions map[string]*session
	once     sync.Once
}

func (s *Server) terms() *terminals {
	s.termInit.Do(func() {
		s.termState = &terminals{sessions: map[string]*session{}}
	})
	return s.termState
}

// startReaper removes terminal containers left by a previous agent and
// then closes idle or expired sessions.
func (s *Server) startReaper() {
	t := s.terms()
	t.once.Do(func() {
		if s.Terminals == nil {
			return
		}
		ctx := context.Background()
		if err := s.Terminals.RemoveAll(ctx); err != nil {
			log.Printf("remove old terminal sessions: %v", err)
		}
		go func() {
			for range time.Tick(time.Minute) {
				now := s.now()
				t.mu.Lock()
				var stale []*session
				for _, ss := range t.sessions {
					ss.mu.Lock()
					idle := now.Sub(ss.lastUsed) > terminalIdle
					ss.mu.Unlock()
					if idle || now.Sub(ss.Created) > terminalMaxLife {
						stale = append(stale, ss)
					}
				}
				t.mu.Unlock()
				for _, ss := range stale {
					s.closeSession(ss, "closed after "+terminalIdle.String()+" without input")
				}
			}
		}()
	})
}

func (s *Server) closeSession(ss *session, why string) {
	t := s.terms()
	t.mu.Lock()
	delete(t.sessions, ss.ID)
	t.mu.Unlock()
	ss.mu.Lock()
	done := ss.Done
	ss.mu.Unlock()
	if !done && why != "" {
		ss.append([]byte("\r\n[" + why + "]\r\n"))
	}
	_ = ss.conn.Close()
	ss.finish()
	_ = s.Terminals.Remove(context.Background(), ss.ID)
}

func (s *Server) session(w http.ResponseWriter, r *http.Request) *session {
	id := r.PathValue("id")
	if !jobIDRe.MatchString(id) {
		writeError(w, http.StatusBadRequest, errors.New("invalid terminal id"))
		return nil
	}
	t := s.terms()
	t.mu.Lock()
	ss := t.sessions[id]
	t.mu.Unlock()
	if ss == nil {
		writeError(w, http.StatusNotFound, errors.New("terminal session not found: it ended or the agent restarted"))
	}
	return ss
}

func (s *Server) listTerminals(w http.ResponseWriter, _ *http.Request) {
	t := s.terms()
	t.mu.Lock()
	list := make([]map[string]any, 0, len(t.sessions))
	for _, ss := range t.sessions {
		list = append(list, ss.view())
	}
	t.mu.Unlock()
	writeJSON(w, http.StatusOK, map[string]any{"terminals": list})
}

func (s *Server) startTerminal(w http.ResponseWriter, r *http.Request) {
	if s.Terminals == nil {
		writeError(w, http.StatusNotImplemented, errors.New("terminals are not available"))
		return
	}
	s.startReaper()
	var req jobRequest
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 64<<10)).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, fmt.Errorf("invalid request: %w", err))
		return
	}
	act, ok := Find(req.Action, s.DevEnabled)
	if !ok || !act.Terminal {
		writeError(w, http.StatusBadRequest, fmt.Errorf("%q is not a terminal command", req.Action))
		return
	}
	if req.Params == nil {
		req.Params = map[string]string{}
	}
	if err := act.check(req.Params, s.Dir); err != nil {
		writeError(w, http.StatusBadRequest, err)
		return
	}
	t := s.terms()
	t.mu.Lock()
	if len(t.sessions) >= maxTerminals {
		t.mu.Unlock()
		writeError(w, http.StatusConflict, fmt.Errorf("at most %d terminals at a time: close one first", maxTerminals))
		return
	}
	id, err := s.newID()
	if err != nil {
		t.mu.Unlock()
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	ss := &session{ID: id, Action: act.ID, Title: act.TitleFor(req.Params), Created: s.now(), lastUsed: s.now(), changed: make(chan struct{})}
	t.sessions[id] = ss
	t.mu.Unlock()

	fail := func(err error) {
		t.mu.Lock()
		delete(t.sessions, id)
		t.mu.Unlock()
		_ = s.Terminals.Remove(context.Background(), id)
		writeError(w, http.StatusInternalServerError, err)
	}
	ctx := r.Context()
	args := act.argv(req.Params)
	if err := s.Terminals.Create(ctx, id, act.ID, args); err != nil {
		fail(err)
		return
	}
	conn, err := s.Terminals.Attach(ctx, id)
	if err != nil {
		fail(err)
		return
	}
	ss.conn = conn
	if err := s.Terminals.Start(ctx, id); err != nil {
		_ = conn.Close()
		fail(err)
		return
	}
	go func() {
		b := make([]byte, 32<<10)
		for {
			n, err := conn.Read(b)
			if n > 0 {
				ss.append(b[:n])
			}
			if err != nil {
				ss.append([]byte("\r\n[session ended]\r\n"))
				ss.finish()
				return
			}
		}
	}()
	log.Printf("terminal %s started: %s", id, act.ID)
	writeJSON(w, http.StatusCreated, map[string]any{"terminal": ss.view()})
}

// streamTerminal sends the session's output as server-sent events. Each
// event carries base64 bytes and its end offset as the event ID, so a
// reconnecting EventSource resumes where it stopped (Last-Event-ID).
func (s *Server) streamTerminal(w http.ResponseWriter, r *http.Request) {
	ss := s.session(w, r)
	if ss == nil {
		return
	}
	flusher, ok := w.(http.Flusher)
	if !ok {
		writeError(w, http.StatusInternalServerError, errors.New("streaming unsupported"))
		return
	}
	from := int64(0)
	for _, v := range []string{r.Header.Get("Last-Event-ID"), r.URL.Query().Get("from")} {
		if n, err := strconv.ParseInt(v, 10, 64); err == nil && n >= 0 {
			from = n
			break
		}
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("X-Accel-Buffering", "no")
	w.WriteHeader(http.StatusOK)
	heartbeat := time.NewTicker(20 * time.Second)
	defer heartbeat.Stop()
	for {
		data, end, changed, done := ss.snapshot(from)
		if len(data) > 0 {
			if _, err := fmt.Fprintf(w, "id: %d\ndata: %s\n\n", end, base64.StdEncoding.EncodeToString(data)); err != nil {
				return
			}
			from = end
			flusher.Flush()
			continue
		}
		if done {
			fmt.Fprint(w, "event: exit\ndata: {}\n\n")
			flusher.Flush()
			return
		}
		select {
		case <-r.Context().Done():
			return
		case <-changed:
		case <-heartbeat.C:
			// Keeps proxies (Cloudflare, Traefik) from closing the stream.
			if _, err := fmt.Fprint(w, ": keep-alive\n\n"); err != nil {
				return
			}
			flusher.Flush()
		}
	}
}

func (s *Server) inputTerminal(w http.ResponseWriter, r *http.Request) {
	ss := s.session(w, r)
	if ss == nil {
		return
	}
	data, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxInput))
	if err != nil {
		writeError(w, http.StatusBadRequest, err)
		return
	}
	ss.mu.Lock()
	ss.lastUsed = s.now()
	ss.mu.Unlock()
	if _, err := ss.conn.Write(data); err != nil {
		writeError(w, http.StatusGone, errors.New("the session ended"))
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) resizeTerminal(w http.ResponseWriter, r *http.Request) {
	ss := s.session(w, r)
	if ss == nil {
		return
	}
	var req struct{ Cols, Rows int }
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1024)).Decode(&req); err != nil || req.Cols < 10 || req.Cols > 500 || req.Rows < 3 || req.Rows > 300 {
		writeError(w, http.StatusBadRequest, errors.New("cols must be 10-500 and rows 3-300"))
		return
	}
	if err := s.Terminals.Resize(r.Context(), ss.ID, req.Cols, req.Rows); err != nil {
		writeError(w, http.StatusConflict, err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) closeTerminal(w http.ResponseWriter, r *http.Request) {
	ss := s.session(w, r)
	if ss == nil {
		return
	}
	s.closeSession(ss, "closed")
	log.Printf("terminal %s closed", ss.ID)
	w.WriteHeader(http.StatusNoContent)
}
