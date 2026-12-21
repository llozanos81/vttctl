package status

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

var now = time.Date(2026, 1, 2, 3, 4, 5, 0, time.UTC)

func serve(t *testing.T, code int, body string) string {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(code)
		w.Write([]byte(body))
	}))
	t.Cleanup(srv.Close)
	return srv.URL
}

func TestFetchActiveWorld(t *testing.T) {
	url := serve(t, 200, `{"active":true,"version":"13.346","world":"lost-mine","system":"dnd5e","systemVersion":"5.0.0","users":2}`)
	s := Fetch(context.Background(), http.DefaultClient, url, now)
	b, _ := json.Marshal(s)
	want := `{"running":"ok","http":200,"active":true,"version":"13.346","world":"lost-mine","system":"dnd5e","systemVersion":"5.0.0","timestamp":"2026-01-02T03:04:05Z"}`
	if string(b) != want {
		t.Errorf("got  %s\nwant %s", b, want)
	}
}

func TestFetchErrors(t *testing.T) {
	cases := map[string]struct {
		url  string
		http int
	}{
		"bad gateway": {serve(t, 502, "<html>"), 502},
		"not json":    {serve(t, 200, "<html>"), 200},
		"unreachable": {"http://127.0.0.1:1/api/status", 0},
	}
	for name, tc := range cases {
		s := Fetch(context.Background(), http.DefaultClient, tc.url, now)
		if s.Up() || s.Running != "error" || s.HTTP != tc.http || s.Active || s.Version != nil {
			t.Errorf("%s: %+v", name, s)
		}
	}
	b, _ := json.Marshal(Fetch(context.Background(), http.DefaultClient, "http://127.0.0.1:1/", now))
	want := `{"running":"error","http":0,"active":false,"version":null,"world":null,"system":null,"systemVersion":null,"timestamp":"2026-01-02T03:04:05Z"}`
	if string(b) != want {
		t.Errorf("got  %s\nwant %s", b, want)
	}
}
