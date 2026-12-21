package agent

import (
	"bufio"
	"context"
	"encoding/base64"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

type fakeTerms struct {
	mu      sync.Mutex
	created map[string][]string
	conns   map[string]net.Conn // the container's side
	resized string
	removed []string
}

func (f *fakeTerms) Create(_ context.Context, id, _ string, args []string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.created[id] = args
	return nil
}

func (f *fakeTerms) Attach(_ context.Context, id string) (io.ReadWriteCloser, error) {
	a, b := net.Pipe()
	f.mu.Lock()
	f.conns[id] = b
	f.mu.Unlock()
	return a, nil
}

func (f *fakeTerms) Start(_ context.Context, id string) error {
	f.mu.Lock()
	c := f.conns[id]
	f.mu.Unlock()
	// The "container" prints a prompt, then echoes one line.
	go func() {
		_, _ = c.Write([]byte("hello$ "))
		line, _ := bufio.NewReader(c).ReadString('\n')
		_, _ = c.Write([]byte("echo:" + line))
	}()
	return nil
}

func (f *fakeTerms) Resize(_ context.Context, _ string, cols, rows int) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.resized = strconv.Itoa(cols) + "x" + strconv.Itoa(rows)
	return nil
}

func (f *fakeTerms) Remove(_ context.Context, id string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.removed = append(f.removed, id)
	return nil
}

func (f *fakeTerms) RemoveAll(context.Context) error { return nil }

func TestTerminal(t *testing.T) {
	f := newFixture(t)
	ft := &fakeTerms{created: map[string][]string{}, conns: map[string]net.Conn{}}
	f.srv.Terminals = ft

	if code, _ := f.do(t, http.MethodPost, "/admin/api/terminals", []byte(`{"action":"restart"}`)); code != http.StatusBadRequest {
		t.Errorf("non-terminal action started: %d", code)
	}
	if code, _ := f.do(t, http.MethodPost, "/admin/api/jobs", []byte(`{"action":"term-attach"}`)); code != http.StatusBadRequest {
		t.Errorf("terminal action started as a job: %d", code)
	}
	code, out := f.do(t, http.MethodPost, "/admin/api/terminals", []byte(`{"action":"term-attach"}`))
	if code != http.StatusCreated {
		t.Fatalf("%d %v", code, out)
	}
	id := out["terminal"].(map[string]any)["id"].(string)
	if got := strings.Join(ft.created[id], " "); got != "attach" {
		t.Errorf("args %q", got)
	}

	resp, err := http.Get(f.ts.URL + "/admin/api/terminals/" + id + "/stream")
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if ct := resp.Header.Get("Content-Type"); ct != "text/event-stream" {
		t.Fatalf("content type %q", ct)
	}
	events := make(chan string, 10)
	go func() {
		sc := bufio.NewScanner(resp.Body)
		for sc.Scan() {
			if d, ok := strings.CutPrefix(sc.Text(), "data: "); ok {
				b, _ := base64.StdEncoding.DecodeString(d)
				events <- string(b)
			}
		}
	}()
	waitFor := func(want string) {
		t.Helper()
		got := ""
		deadline := time.After(5 * time.Second)
		for !strings.Contains(got, want) {
			select {
			case e := <-events:
				got += e
			case <-deadline:
				t.Fatalf("no %q in %q", want, got)
			}
		}
	}
	waitFor("hello$ ")

	// Input needs the CSRF header like every other change.
	req, _ := http.NewRequest(http.MethodPost, f.ts.URL+"/admin/api/terminals/"+id+"/input", strings.NewReader("ls\n"))
	if r, err := http.DefaultClient.Do(req); err != nil || r.StatusCode != http.StatusForbidden {
		t.Fatalf("input without CSRF header: %v %v", r, err)
	}
	if code, _ := f.do(t, http.MethodPost, "/admin/api/terminals/"+id+"/input", []byte("ls\n")); code != http.StatusNoContent {
		t.Fatalf("input %d", code)
	}
	waitFor("echo:ls")

	if code, _ := f.do(t, http.MethodPost, "/admin/api/terminals/"+id+"/resize", []byte(`{"cols":120,"rows":40}`)); code != http.StatusNoContent {
		t.Errorf("resize %d", code)
	}
	if code, _ := f.do(t, http.MethodPost, "/admin/api/terminals/"+id+"/resize", []byte(`{"cols":100000,"rows":40}`)); code != http.StatusBadRequest {
		t.Errorf("huge resize %d", code)
	}

	// At most two sessions.
	f.do(t, http.MethodPost, "/admin/api/terminals", []byte(`{"action":"term-logs"}`))
	if code, _ := f.do(t, http.MethodPost, "/admin/api/terminals", []byte(`{"action":"term-monitor"}`)); code != http.StatusConflict {
		t.Errorf("third session: %d", code)
	}
	if code, _ := f.do(t, http.MethodDelete, "/admin/api/terminals/"+id, nil); code != http.StatusNoContent {
		t.Errorf("close %d", code)
	}
	ft.mu.Lock()
	removed := strings.Join(ft.removed, " ")
	ft.mu.Unlock()
	if !strings.Contains(removed, id) {
		t.Errorf("container not removed: %q", removed)
	}
	if code, _ := f.do(t, http.MethodPost, "/admin/api/terminals/"+id+"/input", []byte("x")); code != http.StatusNotFound {
		t.Errorf("input after close: %d", code)
	}
}

func TestVendorAndReports(t *testing.T) {
	f := newFixture(t)
	f.srv.Reports = t.TempDir()
	resp, err := http.Get(f.ts.URL + "/admin/vendor/xterm.js")
	if err != nil || resp.StatusCode != 200 || !strings.HasPrefix(resp.Header.Get("Content-Type"), "text/javascript") {
		t.Fatalf("xterm.js: %v %v", resp, err)
	}
	resp.Body.Close()
	if r, _ := http.Get(f.ts.URL + "/admin/vendor/..%2fadmin.html"); r.StatusCode != http.StatusNotFound {
		t.Errorf("vendor served %d", r.StatusCode)
	}
	if code, _ := f.do(t, http.MethodGet, "/admin/api/troubleshoot", nil); code != http.StatusNotFound {
		t.Errorf("report without one: %d", code)
	}
	if err := os.WriteFile(filepath.Join(f.srv.Reports, "report.json"), []byte(`{"ok":true}`), 0o644); err != nil {
		t.Fatal(err)
	}
	if code, out := f.do(t, http.MethodGet, "/admin/api/troubleshoot", nil); code != 200 || out["ok"] != true {
		t.Errorf("report %d %v", code, out)
	}
}
