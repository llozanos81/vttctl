package cloudflare

import (
	"context"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestParse(t *testing.T) {
	got, err := Parse("# comment\n173.245.48.1/20, 2400:cb00::/32\n\n173.245.48.0/20 # dup\n")
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 || got[0].String() != "173.245.48.0/20" {
		t.Fatalf("got %v", got)
	}
	for _, bad := range []string{"", "# only", "1.2.3.4", "0.0.0.0/0", "10.0.0.0/7", "::/0", "2400::/15", "1.2.3.0/24;rm", "1.2.3.0/24\"\n"} {
		if _, err := Parse(bad); err == nil {
			t.Errorf("accepted %q", bad)
		}
	}
	if _, err := Parse(strings.Join(manyRanges(maxRanges+1), "\n")); err == nil {
		t.Error("accepted a huge list")
	}
}

func manyRanges(n int) []string {
	out := make([]string, n)
	for i := range out {
		out[i] = "10." + strconv.Itoa(i/256) + "." + strconv.Itoa(i%256) + ".0/24"
	}
	return out
}

func TestDefaultIsValid(t *testing.T) {
	l := builtin()
	if len(l.Ranges) != len(Default) || l.Source != "built-in" {
		t.Fatalf("%+v", l)
	}
	for _, l := range Local {
		if _, err := netip.ParsePrefix(l); err != nil {
			t.Error(err)
		}
	}
}

func TestLoadSave(t *testing.T) {
	path := filepath.Join(t.TempDir(), "ips.txt")
	l, err := Load(path)
	if err != nil || l.Source != "built-in" {
		t.Fatalf("%+v %v", l, err)
	}
	r, _ := Parse("1.2.3.0/24")
	now := time.Date(2026, 12, 21, 10, 0, 0, 0, time.UTC)
	if err := os.WriteFile(path, Format(r, "cloudflare", now), 0o644); err != nil {
		t.Fatal(err)
	}
	l, err = Load(path)
	if err != nil || l.Source != "cloudflare" || !l.Updated.Equal(now) || len(l.Ranges) != 1 {
		t.Fatalf("%+v %v", l, err)
	}
	if err := os.WriteFile(path, []byte("1.2.3.0/24\n4.5.6.0/24\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if l, _ = Load(path); l.Source != "custom" || len(l.Ranges) != 2 {
		t.Fatalf("%+v", l)
	}
	if err := os.WriteFile(path, []byte("garbage\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := Load(path); err == nil {
		t.Fatal("loaded a broken list")
	}
}

func TestFetch(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"result":{"ipv4_cidrs":["173.245.48.0/20"],"ipv6_cidrs":["2400:cb00::/32"]},"success":true}`))
	}))
	defer srv.Close()
	got, err := Fetch(context.Background(), srv.Client(), srv.URL)
	if err != nil || len(got) != 2 {
		t.Fatalf("%v %v", got, err)
	}
	bad := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"result":{"ipv4_cidrs":["0.0.0.0/0"]},"success":true}`))
	}))
	defer bad.Close()
	if _, err := Fetch(context.Background(), bad.Client(), bad.URL); err == nil {
		t.Fatal("accepted 0.0.0.0/0 from the API")
	}
}

func TestNginx(t *testing.T) {
	r, _ := Parse("173.245.48.0/20")
	if s := string(NginxHTTP(false, r)); !strings.Contains(s, "default 1;") || strings.Contains(s, "173.245") {
		t.Errorf("disabled:\n%s", s)
	}
	if s := string(NginxServer(false, r)); strings.Contains(s, "return") || strings.Contains(s, "real_ip") {
		t.Errorf("disabled:\n%s", s)
	}
	h := string(NginxHTTP(true, r))
	for _, want := range []string{"geo $realip_remote_addr $vttctl_source_ok", "default 0;", "173.245.48.0/20 1;", "127.0.0.0/8 1;", "10.0.0.0/8 1;"} {
		if !strings.Contains(h, want) {
			t.Errorf("missing %q in\n%s", want, h)
		}
	}
	s := string(NginxServer(true, r))
	for _, want := range []string{"set_real_ip_from 173.245.48.0/20;", "real_ip_header CF-Connecting-IP;", "if ($vttctl_source_ok = 0)", "return 403"} {
		if !strings.Contains(s, want) {
			t.Errorf("missing %q in\n%s", want, s)
		}
	}
}
