package auth

import (
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/llozanos81/vttctl/internal/backup"
)

type clock struct {
	mu sync.Mutex
	t  time.Time
}

func (c *clock) now() time.Time { c.mu.Lock(); defer c.mu.Unlock(); return c.t }
func (c *clock) add(d time.Duration) {
	c.mu.Lock()
	c.t = c.t.Add(d)
	c.mu.Unlock()
}

func newServer(t *testing.T) (*Server, *clock, string) {
	t.Helper()
	dir := t.TempDir()
	line, err := backup.HtpasswdLine("admin", "correct-horse-battery")
	if err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(dir, "admin.htpasswd")
	if err := os.WriteFile(file, []byte(line), 0o600); err != nil {
		t.Fatal(err)
	}
	clk := &clock{t: time.Date(2026, 12, 20, 10, 0, 0, 0, time.UTC)}
	s := &Server{
		Realms: map[string]Realm{"admin": {Name: "VTTctl admin", File: file}},
		Now:    clk.now,
		Logf:   t.Logf,
	}
	return s, clk, file
}

func basic(user, pw string) string {
	return "Basic " + base64.StdEncoding.EncodeToString([]byte(user+":"+pw))
}

func do(t *testing.T, h http.Handler, ip, authz string) *httptest.ResponseRecorder {
	t.Helper()
	r := httptest.NewRequest(http.MethodGet, "/auth/admin", nil)
	r.Header.Set("X-Real-IP", ip)
	if authz != "" {
		r.Header.Set("Authorization", authz)
	}
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	return w
}

func TestLoginAndChallenge(t *testing.T) {
	s, _, _ := newServer(t)
	h := s.Handler()
	w := do(t, h, "203.0.113.1", "")
	if w.Code != http.StatusUnauthorized || !strings.Contains(w.Header().Get("WWW-Authenticate"), `realm="VTTctl admin"`) {
		t.Fatalf("no credentials: %d %v", w.Code, w.Header())
	}
	if w := do(t, h, "203.0.113.1", basic("admin", "correct-horse-battery")); w.Code != http.StatusNoContent {
		t.Fatalf("good login: %d", w.Code)
	}
	if w := do(t, h, "203.0.113.1", basic("nobody", "correct-horse-battery")); w.Code != http.StatusUnauthorized {
		t.Fatalf("unknown user: %d", w.Code)
	}
	r := httptest.NewRequest(http.MethodGet, "/auth/other", nil)
	w = httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusNotFound {
		t.Fatalf("unknown realm: %d", w.Code)
	}
}

func TestLockoutGrowsAndBlocksCorrectPassword(t *testing.T) {
	s, clk, _ := newServer(t)
	h := s.Handler()
	ip := "203.0.113.7"
	for i := 1; i <= 4; i++ {
		if w := do(t, h, ip, basic("admin", "guess"+string(rune('0'+i)))); w.Code != http.StatusUnauthorized {
			t.Fatalf("attempt %d: %d", i, w.Code)
		}
	}
	// The 5th failure starts a 1-minute lockout.
	w := do(t, h, ip, basic("admin", "guess5"))
	if w.Code != http.StatusForbidden || w.Header().Get("Retry-After") != "60" {
		t.Fatalf("5th failure: %d Retry-After=%q", w.Code, w.Header().Get("Retry-After"))
	}
	// Even the right password is refused while locked out.
	if w := do(t, h, ip, basic("admin", "correct-horse-battery")); w.Code != http.StatusForbidden {
		t.Fatalf("locked out, good password: %d", w.Code)
	}
	// Other clients are not affected.
	if w := do(t, h, "198.51.100.2", basic("admin", "correct-horse-battery")); w.Code != http.StatusNoContent {
		t.Fatalf("other client: %d", w.Code)
	}
	clk.add(61 * time.Second)
	if w := do(t, h, ip, basic("admin", "guess6")); w.Code != http.StatusForbidden || w.Header().Get("Retry-After") != "120" {
		t.Fatalf("6th failure doubles: %d %q", w.Code, w.Header().Get("Retry-After"))
	}
	clk.add(121 * time.Second)
	if w := do(t, h, ip, basic("admin", "correct-horse-battery")); w.Code != http.StatusNoContent {
		t.Fatalf("after lockout, good password: %d", w.Code)
	}
	// Success resets the counter.
	if w := do(t, h, ip, basic("admin", "again")); w.Code != http.StatusUnauthorized {
		t.Fatalf("after reset: %d", w.Code)
	}
}

func TestRepeatedFailedLoginCountsOnce(t *testing.T) {
	s, _, _ := newServer(t)
	h := s.Handler()
	for i := 0; i < 20; i++ {
		if w := do(t, h, "203.0.113.9", basic("admin", "stale-password")); w.Code != http.StatusUnauthorized {
			t.Fatalf("resend %d: %d", i, w.Code)
		}
	}
}

func TestFailuresForgotten(t *testing.T) {
	s, clk, _ := newServer(t)
	h := s.Handler()
	for i := 0; i < 4; i++ {
		do(t, h, "203.0.113.4", basic("admin", "x"+string(rune('a'+i))))
	}
	clk.add(25 * time.Hour)
	if w := do(t, h, "203.0.113.4", basic("admin", "later")); w.Code != http.StatusUnauthorized {
		t.Fatalf("after 25h: %d", w.Code)
	}
}

func TestParallelGuessesCannotRacePastTheLimit(t *testing.T) {
	s, _, _ := newServer(t)
	h := s.Handler()
	var wg sync.WaitGroup
	codes := make(chan int, 40)
	for i := 0; i < 40; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			codes <- do(t, h, "203.0.113.5", basic("admin", "p"+strings.Repeat("x", i))).Code
		}(i)
	}
	wg.Wait()
	close(codes)
	unauthorized := 0
	for c := range codes {
		if c == http.StatusUnauthorized {
			unauthorized++
		}
	}
	if unauthorized != 4 {
		t.Fatalf("%d guesses were answered 401, want 4 (the 5th starts the lockout)", unauthorized)
	}
}

func TestPasswordChangeAppliesAtOnce(t *testing.T) {
	s, _, file := newServer(t)
	h := s.Handler()
	if w := do(t, h, "203.0.113.3", basic("admin", "correct-horse-battery")); w.Code != http.StatusNoContent {
		t.Fatal(w.Code)
	}
	line, _ := backup.HtpasswdLine("admin", "new-password-12345")
	if err := os.WriteFile(file, []byte(line), 0o600); err != nil {
		t.Fatal(err)
	}
	// Force a different mtime on file systems with coarse timestamps.
	_ = os.Chtimes(file, time.Now().Add(time.Minute), time.Now().Add(time.Minute))
	if w := do(t, h, "203.0.113.3", basic("admin", "correct-horse-battery")); w.Code != http.StatusUnauthorized {
		t.Fatalf("old password still accepted: %d", w.Code)
	}
	if w := do(t, h, "203.0.113.3", basic("admin", "new-password-12345")); w.Code != http.StatusNoContent {
		t.Fatalf("new password: %d", w.Code)
	}
}

func TestPolicyDelay(t *testing.T) {
	p := DefaultPolicy()
	want := map[int]time.Duration{0: 0, 4: 0, 5: time.Minute, 6: 2 * time.Minute, 10: 32 * time.Minute, 11: time.Hour, 50: time.Hour}
	for f, d := range want {
		if got := p.Delay(f); got != d {
			t.Errorf("Delay(%d) = %s, want %s", f, got, d)
		}
	}
}

func TestClientAddr(t *testing.T) {
	s := &Server{TrustedProxies: []netip.Prefix{netip.MustParsePrefix("172.16.0.0/12")}}
	cases := []struct{ real, xff, want string }{
		{"203.0.113.1", "1.2.3.4", "203.0.113.1"},               // untrusted peer: XFF ignored
		{"172.18.0.5", "198.51.100.7", "198.51.100.7"},          // trusted proxy
		{"172.18.0.5", "6.6.6.6, 198.51.100.7", "198.51.100.7"}, // spoofed left-most hop ignored
		{"172.18.0.5", "198.51.100.7, 172.18.0.9", "198.51.100.7"},
		{"172.18.0.5", "", "172.18.0.5"},
		{"", "", "unknown"},
	}
	for _, c := range cases {
		r := httptest.NewRequest(http.MethodGet, "/auth/admin", nil)
		r.Header.Set("X-Real-IP", c.real)
		r.Header.Set("X-Forwarded-For", c.xff)
		if got := s.ClientAddr(r); got != c.want {
			t.Errorf("ClientAddr(%q, %q) = %q, want %q", c.real, c.xff, got, c.want)
		}
	}
}

func TestTrustedHostsFollowTheContainer(t *testing.T) {
	now := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	addr, lookups := "172.20.0.2", 0
	s := &Server{
		TrustedHosts: []string{"traefik"},
		Now:          func() time.Time { return now },
		LookupHost: func(_ context.Context, host string) ([]netip.Addr, error) {
			lookups++
			if host != "traefik" {
				t.Errorf("resolved %q", host)
			}
			if addr == "" {
				return nil, errors.New("no such host")
			}
			return []netip.Addr{netip.MustParseAddr(addr)}, nil
		},
	}
	client := func(real string) string {
		r := httptest.NewRequest(http.MethodGet, "/auth/admin", nil)
		r.Header.Set("X-Real-IP", real)
		r.Header.Set("X-Forwarded-For", "198.51.100.7")
		return s.ClientAddr(r)
	}
	if got := client("172.20.0.2"); got != "198.51.100.7" {
		t.Errorf("via traefik: %s", got)
	}
	if got := client("172.20.0.3"); got != "172.20.0.3" {
		t.Errorf("another container is not trusted: %s", got)
	}
	if lookups != 1 {
		t.Errorf("%d lookups within %v", lookups, HostRefresh)
	}
	// Traefik recreated with a new address.
	addr = "172.20.0.9"
	now = now.Add(HostRefresh + time.Second)
	if got := client("172.20.0.9"); got != "198.51.100.7" {
		t.Errorf("after refresh: %s", got)
	}
	if got := client("172.20.0.2"); got != "172.20.0.2" {
		t.Errorf("old address still trusted: %s", got)
	}
	// A failed lookup keeps the last known address.
	addr = ""
	now = now.Add(HostRefresh + time.Second)
	if got := client("172.20.0.9"); got != "198.51.100.7" {
		t.Errorf("after failed lookup: %s", got)
	}
}

func TestAnyMethod(t *testing.T) {
	s, _, _ := newServer(t)
	h := s.Handler()
	for _, m := range []string{http.MethodPut, http.MethodHead, http.MethodPost} {
		r := httptest.NewRequest(m, "/auth/admin", nil)
		r.Header.Set("X-Real-IP", "203.0.113.20")
		r.Header.Set("Authorization", basic("admin", "correct-horse-battery"))
		w := httptest.NewRecorder()
		h.ServeHTTP(w, r)
		if w.Code != http.StatusNoContent {
			t.Errorf("%s: %d", m, w.Code)
		}
	}
}

// Anyone with IPv6 controls at least a /64: changing the address inside
// it must not reset the lockout.
func TestIPv6LockoutCoversTheSlash64(t *testing.T) {
	s, _, _ := newServer(t)
	h := s.Handler()
	for i := 1; i <= 5; i++ {
		ip := fmt.Sprintf("2001:db8:1:2::%x", i) // a new address each time
		do(t, h, ip, basic("admin", fmt.Sprintf("guess%d", i)))
	}
	if w := do(t, h, "2001:db8:1:2:ffff::1", basic("admin", "correct-horse-battery")); w.Code != http.StatusForbidden {
		t.Fatalf("same /64 after 5 failures: %d, want 403", w.Code)
	}
	if w := do(t, h, "2001:db8:1:3::1", basic("admin", "correct-horse-battery")); w.Code != http.StatusNoContent {
		t.Fatalf("another /64: %d", w.Code)
	}
	// IPv4 (also written as IPv4-mapped IPv6) keeps one address per client.
	for i := 1; i <= 5; i++ {
		do(t, h, "::ffff:198.51.100.7", basic("admin", fmt.Sprintf("guess%d", i)))
	}
	if w := do(t, h, "198.51.100.7", basic("admin", "correct-horse-battery")); w.Code != http.StatusForbidden {
		t.Fatalf("mapped IPv4 lockout: %d", w.Code)
	}
	if w := do(t, h, "198.51.100.8", basic("admin", "correct-horse-battery")); w.Code != http.StatusNoContent {
		t.Fatalf("neighbour IPv4: %d", w.Code)
	}
}
