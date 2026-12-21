package troubleshoot

import (
	"context"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"strings"
	"testing"
	"time"

	"github.com/llozanos81/vttctl/internal/config"
)

const okStatus = `{"active":true,"version":"13.351","world":"w1"}`

// env returns probes for a server that works; tests break one layer.
func env(t *testing.T, srv *httptest.Server) Env {
	t.Helper()
	c := config.Defaults()
	c.Hostname, c.Domain, c.Traefik = "vtt", "example.com", config.TraefikOff
	host := strings.TrimPrefix(strings.TrimPrefix(srv.URL, "https://"), "http://")
	_, port, _ := net.SplitHostPort(host)
	return Env{
		Cfg: c,
		Containers: func(context.Context) ([]Container, error) {
			return []Container{{Service: "app", State: "running", Status: "Up"}, {Service: "web", State: "running", Status: "Up"}, {Service: "auth", State: "running", Status: "Up"}}, nil
		},
		Logs:         func(context.Context, string) string { return "boom" },
		AppStatus:    func(context.Context) (string, error) { return okStatus, nil },
		LookupHost:   func(context.Context, string) ([]string, error) { return []string{"203.0.113.7"}, nil },
		PublicLookup: func(context.Context, string) ([]string, error) { return []string{"203.0.113.7"}, nil },
		PublicIP:     func(context.Context) string { return "203.0.113.7" },
		Dial: func(ctx context.Context, network, _ string) (net.Conn, error) {
			var d net.Dialer
			return d.DialContext(ctx, network, "127.0.0.1:"+port)
		},
		LocalURL: srv.URL,
		HTTP: &http.Client{Transport: &http.Transport{
			DialContext: func(ctx context.Context, network, _ string) (net.Conn, error) {
				var d net.Dialer
				return d.DialContext(ctx, network, host)
			},
			TLSClientConfig: srv.Client().Transport.(*http.Transport).TLSClientConfig,
		}, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }},
		Now: time.Now,
	}
}

func step(t *testing.T, r Report, id string) Step {
	t.Helper()
	for _, s := range r.Steps {
		if s.ID == id {
			return s
		}
	}
	t.Fatalf("no step %s in %+v", id, r.Steps)
	return Step{}
}

func statusServer() *httptest.Server {
	return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { _, _ = w.Write([]byte(okStatus)) }))
}

func TestAllGood(t *testing.T) {
	srv := statusServer()
	defer srv.Close()
	e := env(t, srv)
	shot := ""
	e.Screenshot = func(_ context.Context, url, name string) error { shot = url; return nil }
	e.ScreenshotName = "s.png"
	r := Run(context.Background(), e)
	if !r.OK || r.Screenshot != "s.png" || shot != "http://vtt.example.com:30000" {
		t.Fatalf("%+v", r)
	}
	for _, s := range r.Steps {
		if s.Status != OK {
			t.Errorf("%s: %s %s", s.ID, s.Status, s.Detail)
		}
	}
}

func TestFindsTheBrokenLayer(t *testing.T) {
	srv := statusServer()
	defer srv.Close()

	e := env(t, srv)
	e.Containers = func(context.Context) ([]Container, error) {
		return []Container{{Service: "app", ID: "a1", State: "exited", Status: "Exited (1)"}, {Service: "web", State: "running"}, {Service: "auth", State: "running"}}, nil
	}
	e.AppStatus = func(context.Context) (string, error) { return "", errors.New("connection refused") }
	r := Run(context.Background(), e)
	if s := step(t, r, "containers"); s.Status != Fail || !strings.Contains(s.Log, "boom") || !strings.Contains(s.Detail, "app: exited") {
		t.Errorf("containers: %+v", s)
	}
	if s := step(t, r, "foundry"); s.Status != Fail {
		t.Errorf("foundry: %+v", s)
	}

	e = env(t, srv)
	e.LookupHost = func(context.Context, string) ([]string, error) { return nil, errors.New("no such host") }
	e.PublicLookup = e.LookupHost
	r = Run(context.Background(), e)
	if s := step(t, r, "dns"); s.Status != Fail || !strings.Contains(s.Hint, "203.0.113.7") {
		t.Errorf("dns: %+v", s)
	}
	if r.OK || !strings.HasPrefix(r.Summary, "DNS for vtt.example.com") {
		t.Errorf("summary %q", r.Summary)
	}

	e = env(t, srv)
	e.Dial = func(context.Context, string, string) (net.Conn, error) { return nil, errRefused }
	r = Run(context.Background(), e)
	if s := step(t, r, "tcp"); s.Status != Fail || !strings.Contains(s.Hint, "refused") {
		t.Errorf("tcp: %+v", s)
	}
	if s := step(t, r, "http"); s.Status != Skip {
		t.Errorf("http not skipped: %+v", s)
	}

	e = env(t, srv)
	e.PublicLookup = func(context.Context, string) ([]string, error) { return []string{"198.51.100.1"}, nil }
	r = Run(context.Background(), e)
	if s := step(t, r, "dns"); s.Status != Warn || !strings.Contains(s.Hint, "does not point to this server") {
		t.Errorf("dns mismatch: %+v", s)
	}
}

func TestCloudflare(t *testing.T) {
	bad := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Cf-Ray", "abc-MAD")
		w.WriteHeader(522)
	}))
	defer bad.Close()
	e := env(t, bad)
	e.Cfg.CloudflareOnly = true
	e.Cloudflare = []netip.Prefix{netip.MustParsePrefix("104.16.0.0/13")}
	e.AppStatus = func(context.Context) (string, error) { return okStatus, nil }
	r := Run(context.Background(), e)
	if s := step(t, r, "dns"); s.Status != Fail || !strings.Contains(s.Hint, "orange cloud") {
		t.Errorf("dns not proxied: %+v", s)
	}
	e.LookupHost = func(context.Context, string) ([]string, error) { return []string{"104.16.1.1"}, nil }
	e.PublicLookup = e.LookupHost
	r = Run(context.Background(), e)
	if s := step(t, r, "dns"); s.Status != OK {
		t.Errorf("dns: %+v", s)
	}
	if s := step(t, r, "http"); s.Status != Fail || !strings.Contains(s.Detail, "522 via Cloudflare") || !strings.Contains(s.Hint, "timed out") {
		t.Errorf("http: %+v", s)
	}
}

func TestTLS(t *testing.T) {
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { _, _ = w.Write([]byte(okStatus)) }))
	defer srv.Close()
	e := env(t, srv)
	e.Cfg.SSLEnabled, e.Cfg.PublicProdPort = true, 443
	r := Run(context.Background(), e)
	// httptest's certificate is for example.com, not vtt.example.com, and
	// from an unknown authority.
	if s := step(t, r, "tls"); s.Status != Fail || !strings.Contains(s.Detail, "certificate") {
		t.Errorf("tls: %+v", s)
	}
}

func TestDoHLookup(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("type") == "A" {
			_, _ = w.Write([]byte(`{"Status":0,"Answer":[{"type":5,"data":"x.cdn."},{"type":1,"data":"203.0.113.7"}]}`))
			return
		}
		_, _ = w.Write([]byte(`{"Status":0}`))
	}))
	defer srv.Close()
	got, err := DoHLookup(srv.Client(), srv.URL)(context.Background(), "vtt.example.com")
	if err != nil || len(got) != 1 || got[0] != "203.0.113.7" {
		t.Fatalf("%v %v", got, err)
	}
}
