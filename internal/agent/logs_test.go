package agent

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestTailLines(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "x.log")
	var b strings.Builder
	for i := 1; i <= 5000; i++ {
		fmt.Fprintf(&b, "line %04d %s\n", i, strings.Repeat("x", 40)) // > one read block
	}
	if err := os.WriteFile(path, []byte(b.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	got, truncated, err := tailLines(path, 3)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 3 || !strings.HasPrefix(got[0], "line 4998") || !strings.HasPrefix(got[2], "line 5000") || !truncated {
		t.Errorf("tail 3 = %q truncated=%v", got, truncated)
	}
	all, truncated, _ := tailLines(path, 10000)
	if len(all) != 5000 || truncated {
		t.Errorf("tail of everything: %d lines, truncated=%v", len(all), truncated)
	}
	// No trailing newline, and an empty file.
	_ = os.WriteFile(path, []byte("a\nb"), 0o644)
	if got, _, _ := tailLines(path, 5); strings.Join(got, ",") != "a,b" {
		t.Errorf("no trailing newline: %q", got)
	}
	_ = os.WriteFile(path, nil, 0o644)
	if got, _, _ := tailLines(path, 5); len(got) != 0 {
		t.Errorf("empty file: %q", got)
	}
}

func TestFilterLines(t *testing.T) {
	lines := []string{
		"[2026-12-21 10:00:00] [INFO] [backup] * Backup done",
		"[2026-12-21 10:00:01] [ERROR] [restore] * Restore FAILED",
		"[2026-12-21 10:00:02] [WARN] [restore] * slow disk",
		"plain container line with error inside",
	}
	if got := filterLines(lines, "restore", ""); len(got) != 2 {
		t.Errorf("q=restore: %q", got)
	}
	if got := filterLines(lines, "failed", ""); len(got) != 1 {
		t.Errorf("q is case-insensitive: %q", got)
	}
	if got := filterLines(lines, "", "WARN"); len(got) != 2 || !strings.Contains(got[0], "ERROR") {
		t.Errorf("level=WARN keeps WARN and ERROR: %q", got)
	}
	if got := filterLines(lines, "", "ERROR"); len(got) != 1 {
		t.Errorf("level=ERROR: %q", got)
	}
}

type fakeContainerLogs struct{ asked string }

func (f *fakeContainerLogs) Containers(context.Context) ([]LogContainer, error) {
	return []LogContainer{
		{Project: "foundryvtt_prod", Service: "app", ID: "abc", State: "running"},
		{Project: "foundryvtt_dev", Service: "web", ID: "def", State: "exited"},
	}, nil
}

func (f *fakeContainerLogs) Logs(_ context.Context, id string, tail int) (string, error) {
	f.asked = fmt.Sprintf("%s/%d", id, tail)
	return "c1\nc2 ERROR boom\nc3\n", nil
}

func logsFixture(t *testing.T) (*fixture, *fakeContainerLogs) {
	t.Helper()
	f := newFixture(t)
	dir := filepath.Join(t.TempDir(), "logs")
	_ = os.MkdirAll(filepath.Join(dir, "jobs"), 0o755)
	_ = os.WriteFile(filepath.Join(dir, "vttctl.log"), []byte("[t] [INFO] [start] * one\n[t] [ERROR] [start] * two\n"), 0o640)
	_ = os.WriteFile(filepath.Join(dir, "vttctl.log.1"), []byte("old\n"), 0o640)
	_ = os.WriteFile(filepath.Join(dir, "jobs", "20261220-150000-aaaaaa.log"), []byte("# job\nbuilt\n"), 0o640)
	_ = os.WriteFile(filepath.Join(dir, "jobs", "evil.log"), []byte("x"), 0o640)
	cl := &fakeContainerLogs{}
	f.srv.LogDir, f.srv.ContainerLogs = dir, cl
	return f, cl
}

func TestLogSources(t *testing.T) {
	f, _ := logsFixture(t)
	code, out := f.do(t, http.MethodGet, "/admin/api/logs", nil)
	if code != 200 {
		t.Fatalf("%d %v", code, out)
	}
	var ids []string
	for _, s := range out["sources"].([]any) {
		ids = append(ids, s.(map[string]any)["id"].(string))
	}
	want := "vttctl vttctl.1 container:foundryvtt_prod:app container:foundryvtt_dev:web job:20261220-150000-aaaaaa"
	if strings.Join(ids, " ") != want {
		t.Errorf("sources = %v", ids)
	}
}

func TestReadLog(t *testing.T) {
	f, cl := logsFixture(t)
	code, out := f.do(t, http.MethodGet, "/admin/api/log?source=vttctl&tail=1", nil)
	if code != 200 || out["text"] != "[t] [ERROR] [start] * two\n" || out["truncated"] != true {
		t.Errorf("vttctl tail=1: %d %v", code, out)
	}
	code, out = f.do(t, http.MethodGet, "/admin/api/log?source=vttctl&level=ERROR", nil)
	if code != 200 || out["text"] != "[t] [ERROR] [start] * two\n" {
		t.Errorf("level filter: %d %v", code, out)
	}
	code, out = f.do(t, http.MethodGet, "/admin/api/log?source=container:foundryvtt_prod:app&tail=50&q=boom", nil)
	if code != 200 || out["text"] != "c2 ERROR boom\n" || cl.asked != "abc/50" {
		t.Errorf("container: %d %v asked %s", code, out, cl.asked)
	}
	code, out = f.do(t, http.MethodGet, "/admin/api/log?source=job:20261220-150000-aaaaaa", nil)
	if code != 200 || !strings.Contains(out["text"].(string), "built") {
		t.Errorf("job: %d %v", code, out)
	}
	for _, bad := range []string{"", "../../etc/passwd", "job:evil", "job:../vttctl", "container:other:app", "vttctl.2", "file:/etc/passwd"} {
		if code, _ := f.do(t, http.MethodGet, "/admin/api/log?source="+bad, nil); code != http.StatusNotFound && code != http.StatusBadRequest {
			t.Errorf("source %q: %d", bad, code)
		}
	}
	if code, _ := f.do(t, http.MethodGet, "/admin/api/log?source=vttctl&tail=abc", nil); code != http.StatusBadRequest {
		t.Errorf("bad tail: %d", code)
	}
}

func TestDownloadLog(t *testing.T) {
	f, _ := logsFixture(t)
	resp, err := http.Get(f.ts.URL + "/admin/api/log?source=vttctl&download=1")
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(resp.Body)
	if resp.StatusCode != 200 || !strings.Contains(resp.Header.Get("Content-Disposition"), `attachment; filename="vttctl.log"`) ||
		!strings.HasPrefix(resp.Header.Get("Content-Type"), "text/plain") || string(body) != "[t] [INFO] [start] * one\n[t] [ERROR] [start] * two\n" {
		t.Errorf("download: %d %v %q", resp.StatusCode, resp.Header, body)
	}
}

// A file without new lines must not be read whole: the tail stops at
// maxTailBytes and reports earlier data.
func TestTailLinesBoundedMemory(t *testing.T) {
	path := filepath.Join(t.TempDir(), "big.log")
	if err := os.WriteFile(path, []byte(strings.Repeat("x", maxTailBytes*2)+"\nlast\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	lines, truncated, err := tailLines(path, 10)
	if err != nil || !truncated {
		t.Fatalf("truncated = %v, err = %v", truncated, err)
	}
	total := 0
	for _, l := range lines {
		total += len(l)
	}
	if total > maxTailBytes || lines[len(lines)-1] != "last" {
		t.Errorf("read %d bytes, last line %q", total, lines[len(lines)-1])
	}
}

func TestLogFileName(t *testing.T) {
	for in, want := range map[string]string{
		"container:foundryvtt_prod:app": "container_foundryvtt_prod_app.log",
		"container:p:a\"b\r\nX: y":      "container_p_a_b__X__y.log",
	} {
		if got := logFileName(in); got != want {
			t.Errorf("logFileName(%q) = %q, want %q", in, got, want)
		}
	}
}
