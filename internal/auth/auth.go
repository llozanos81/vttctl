// Package auth checks the /admin and /backups logins for nginx and limits
// failed attempts per client address.
//
// nginx sends every request for a protected location to Handler as an
// auth_request subrequest. The verdict is 204 (allow), 401 (ask for a
// login) or 403 with a Retry-After header while the client is locked out;
// foundry.conf turns that 403 into a 429 page.
//
// The policy follows OWASP's authentication guidance and NIST SP 800-63B
// §5.2.2 (rate limiting): a few free attempts, then an exponentially growing
// lockout, keyed by client address so an attacker cannot lock the owner out
// from elsewhere. During a lockout every attempt is refused without checking
// the password, so the lockout cannot be used to test guesses.
package auth

import (
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"fmt"
	"net"
	"net/http"
	"net/netip"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/llozanos81/vttctl/internal/backup"
)

// Policy is the failed-login policy.
type Policy struct {
	// FreeAttempts is the number of consecutive failures that starts the
	// first lockout.
	FreeAttempts int
	// BaseDelay is the first lockout; each further failure doubles it.
	BaseDelay time.Duration
	// MaxDelay caps the lockout.
	MaxDelay time.Duration
	// Forget resets a client's failures after this long without one.
	Forget time.Duration
	// MaxClients bounds memory; the stalest entries are dropped first.
	MaxClients int
	// CacheTTL is how long a verified login is remembered, so downloads and
	// /admin polling do not recompute the password hash on every request.
	CacheTTL time.Duration
}

// DefaultPolicy locks a client out for 1 minute after 5 consecutive
// failures, doubling with every further failure up to 1 hour. Failures are forgotten
// after a successful login or 24 hours without failures.
func DefaultPolicy() Policy {
	return Policy{
		FreeAttempts: 5,
		BaseDelay:    time.Minute,
		MaxDelay:     time.Hour,
		Forget:       24 * time.Hour,
		MaxClients:   10000,
		CacheTTL:     5 * time.Minute,
	}
}

// Delay returns the lockout after the given number of consecutive
// failures: 0 below FreeAttempts, then BaseDelay doubling up to MaxDelay.
func (p Policy) Delay(failures int) time.Duration {
	n := failures - p.FreeAttempts
	if n < 0 {
		return 0
	}
	d := p.BaseDelay
	for i := 0; i < n && d < p.MaxDelay; i++ {
		d *= 2
	}
	return min(d, p.MaxDelay)
}

// Realm is one protected area and its htpasswd file.
type Realm struct {
	Name string // shown in the browser's login dialog
	File string // htpasswd path
}

type client struct {
	failures    int
	lastFailure time.Time
	lockedUntil time.Time
	seen        map[[32]byte]bool // fingerprints of rejected logins
	busy        chan struct{}     // one password check at a time
}

type userFile struct {
	mod   time.Time
	size  int64
	users map[string]string
}

// Server decides auth_request subrequests.
type Server struct {
	// Realms maps the realm in the request path (/auth/<realm>) to its
	// login.
	Realms map[string]Realm
	Policy Policy
	// TrustedProxies are reverse proxies whose X-Forwarded-For is believed.
	// Empty means the client is the address nginx saw.
	TrustedProxies []netip.Prefix
	// TrustedHosts are DNS names of trusted proxies, such as the managed
	// Traefik's Compose service. They are resolved again every
	// HostRefresh, so a recreated container's new address is followed.
	TrustedHosts []string
	// LookupHost resolves TrustedHosts; nil uses the system resolver.
	LookupHost func(ctx context.Context, host string) ([]netip.Addr, error)
	Now        func() time.Time
	Logf       func(format string, args ...any)

	hostMu    sync.Mutex
	hostAddrs []netip.Addr
	hostsAt   time.Time

	once    sync.Once
	mu      sync.Mutex
	key     []byte
	clients map[string]*client
	files   map[string]*userFile
	ok      map[[32]byte]time.Time
}

func (s *Server) init() {
	s.once.Do(func() {
		s.key = make([]byte, 32)
		_, _ = rand.Read(s.key)
		s.clients = map[string]*client{}
		s.files = map[string]*userFile{}
		s.ok = map[[32]byte]time.Time{}
		if s.Policy == (Policy{}) {
			s.Policy = DefaultPolicy()
		}
	})
}

func (s *Server) now() time.Time {
	if s.Now != nil {
		return s.Now()
	}
	return time.Now()
}

func (s *Server) logf(format string, args ...any) {
	if s.Logf != nil {
		s.Logf(format, args...)
	}
}

// Handler serves GET /auth/<realm> and GET /healthz.
func (s *Server) Handler() http.Handler {
	s.init()
	mux := http.NewServeMux()
	// Any method: nginx subrequests normally use GET, but must never fail
	// with 405 for an upload (PUT) or a HEAD request.
	mux.HandleFunc("/auth/{realm}", s.check)
	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusNoContent) })
	return mux
}

// ClientAddr returns the address a request is attributed to: X-Real-IP
// (set by nginx to the peer address), or, when that peer is a trusted
// proxy, the right-most untrusted address in X-Forwarded-For.
func (s *Server) ClientAddr(r *http.Request) string {
	peer, err := netip.ParseAddr(strings.TrimSpace(r.Header.Get("X-Real-IP")))
	if err != nil {
		return "unknown"
	}
	peer = peer.Unmap()
	if !s.trusted(peer) {
		return peer.String()
	}
	hops := strings.Split(r.Header.Get("X-Forwarded-For"), ",")
	for i := len(hops) - 1; i >= 0; i-- {
		a, err := netip.ParseAddr(strings.TrimSpace(hops[i]))
		if err != nil {
			break
		}
		a = a.Unmap()
		if !s.trusted(a) {
			return a.String()
		}
		peer = a
	}
	return peer.String()
}

// clientKey is the unit the lockout counts failures for: one IPv4
// address, or the /64 network of an IPv6 address, since every IPv6 client
// can pick any address in at least a /64.
func clientKey(addr string) string {
	a, err := netip.ParseAddr(addr)
	if err != nil || !a.Is6() {
		return addr
	}
	p, err := a.Prefix(64)
	if err != nil {
		return addr
	}
	return p.String()
}

func (s *Server) trusted(a netip.Addr) bool {
	for _, p := range s.TrustedProxies {
		if p.Contains(a) {
			return true
		}
	}
	for _, h := range s.trustedHostAddrs() {
		if h == a {
			return true
		}
	}
	return false
}

// HostRefresh is how long resolved TrustedHosts addresses are reused.
const HostRefresh = 30 * time.Second

// trustedHostAddrs returns the addresses of TrustedHosts, resolving them
// when the last lookup is older than HostRefresh. A failed lookup keeps
// the previous addresses.
func (s *Server) trustedHostAddrs() []netip.Addr {
	if len(s.TrustedHosts) == 0 {
		return nil
	}
	s.hostMu.Lock()
	defer s.hostMu.Unlock()
	now := s.now()
	if !s.hostsAt.IsZero() && now.Sub(s.hostsAt) < HostRefresh {
		return s.hostAddrs
	}
	lookup := s.LookupHost
	if lookup == nil {
		lookup = func(ctx context.Context, host string) ([]netip.Addr, error) {
			return net.DefaultResolver.LookupNetIP(ctx, "ip", host)
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	var addrs []netip.Addr
	for _, h := range s.TrustedHosts {
		found, err := lookup(ctx, h)
		if err != nil {
			s.logf("resolve trusted proxy %s: %v", h, err)
			return s.hostAddrs
		}
		for _, a := range found {
			addrs = append(addrs, a.Unmap())
		}
	}
	s.hostAddrs, s.hostsAt = addrs, now
	return addrs
}

func (s *Server) fingerprint(realm, header string) [32]byte {
	m := hmac.New(sha256.New, s.key)
	m.Write([]byte(realm))
	m.Write([]byte{0})
	m.Write([]byte(header))
	var out [32]byte
	copy(out[:], m.Sum(nil))
	return out
}

func (s *Server) check(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	name := r.PathValue("realm")
	realm, ok := s.Realms[name]
	if !ok {
		http.NotFound(w, r)
		return
	}
	addr := clientKey(s.ClientAddr(r))
	now := s.now()

	s.mu.Lock()
	if c := s.lookup(addr, now); c != nil {
		if wait := c.lockedUntil.Sub(now); wait > 0 {
			s.mu.Unlock()
			locked(w, wait)
			return
		}
	}
	header := r.Header.Get("Authorization")
	if header == "" {
		s.mu.Unlock()
		challenge(w, realm)
		return
	}
	// users re-reads a changed file and then drops the cached logins.
	users, ferr := s.users(realm.File)
	if ferr != nil {
		s.mu.Unlock()
		s.logf("auth: %v", ferr)
		http.Error(w, "login file unavailable", http.StatusInternalServerError)
		return
	}
	fp := s.fingerprint(name, header)
	if exp, ok := s.ok[fp]; ok && now.Before(exp) {
		delete(s.clients, addr)
		s.mu.Unlock()
		w.WriteHeader(http.StatusNoContent)
		return
	}
	c := s.client(addr, now)
	busy := c.busy
	s.mu.Unlock()

	// One password check per client at a time: parallel guesses cannot
	// race past the counter.
	select {
	case busy <- struct{}{}:
	case <-r.Context().Done():
		return
	}
	defer func() { <-busy }()

	s.mu.Lock()
	now = s.now()
	if wait := c.lockedUntil.Sub(now); wait > 0 {
		s.mu.Unlock()
		locked(w, wait)
		return
	}
	s.mu.Unlock()

	user, good := verify(users, header)

	s.mu.Lock()
	defer s.mu.Unlock()
	now = s.now()
	if good {
		if c.failures > 0 {
			s.logf("auth: %s login for %q from %s after %d failed attempts", name, user, addr, c.failures)
		}
		delete(s.clients, addr)
		s.ok[fp] = now.Add(s.Policy.CacheTTL)
		s.pruneOK(now)
		w.WriteHeader(http.StatusNoContent)
		return
	}
	if c.seen[fp] {
		// The browser resent a login that already failed: do not count it
		// twice.
		challenge(w, realm)
		return
	}
	if len(c.seen) < 64 {
		c.seen[fp] = true
	}
	c.failures++
	c.lastFailure = now
	if d := s.Policy.Delay(c.failures); d > 0 {
		c.lockedUntil = now.Add(d)
		s.logf("auth: %s login failed for %q from %s (%d failures): locked out for %s", name, clip(user), addr, c.failures, d)
		locked(w, d)
		return
	}
	s.logf("auth: %s login failed for %q from %s (%d of %d free attempts)", name, clip(user), addr, c.failures, s.Policy.FreeAttempts)
	challenge(w, realm)
}

// lookup returns the state for addr, or nil, forgetting old failures.
// s.mu is held.
func (s *Server) lookup(addr string, now time.Time) *client {
	c, ok := s.clients[addr]
	if ok && !c.lastFailure.IsZero() && now.Sub(c.lastFailure) > s.Policy.Forget && !now.Before(c.lockedUntil) {
		delete(s.clients, addr)
		return nil
	}
	return c
}

// client returns the state for addr, creating it. s.mu is held.
func (s *Server) client(addr string, now time.Time) *client {
	c := s.lookup(addr, now)
	if c == nil {
		if len(s.clients) >= s.Policy.MaxClients {
			s.evict()
		}
		c = &client{seen: map[[32]byte]bool{}, busy: make(chan struct{}, 1)}
		s.clients[addr] = c
	}
	return c
}

// evict drops the client whose lockout ended longest ago. s.mu is held.
func (s *Server) evict() {
	var victim string
	var oldest time.Time
	for a, c := range s.clients {
		end := c.lockedUntil
		if c.lastFailure.After(end) {
			end = c.lastFailure
		}
		if victim == "" || end.Before(oldest) {
			victim, oldest = a, end
		}
	}
	delete(s.clients, victim)
}

func (s *Server) pruneOK(now time.Time) {
	if len(s.ok) < 1024 {
		return
	}
	for k, exp := range s.ok {
		if !now.Before(exp) {
			delete(s.ok, k)
		}
	}
}

// users returns the logins in an htpasswd file, re-reading it when it
// changes. A password change therefore applies at once and drops the
// cached logins. s.mu is held.
func (s *Server) users(path string) (map[string]string, error) {
	info, err := os.Stat(path)
	if err != nil {
		return nil, fmt.Errorf("read %s: %w", filepath.Base(path), err)
	}
	if f, ok := s.files[path]; ok && f.mod.Equal(info.ModTime()) && f.size == info.Size() {
		return f.users, nil
	}
	data, err := os.ReadFile(path) //nolint:gosec // path comes from the fixed realm table
	if err != nil {
		return nil, fmt.Errorf("read %s: %w", filepath.Base(path), err)
	}
	users := map[string]string{}
	for _, line := range strings.Split(string(data), "\n") {
		line = strings.TrimSpace(line)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		u, h, ok := strings.Cut(line, ":")
		if !ok {
			continue
		}
		if !strings.HasPrefix(h, "$6$") || strings.HasPrefix(h, "$6$rounds=") {
			s.logf("auth: %s: user %q has an unsupported password hash; set it again with vttctl", filepath.Base(path), u)
			continue
		}
		users[u] = h
	}
	if _, had := s.files[path]; had {
		clear(s.ok)
	}
	s.files[path] = &userFile{mod: info.ModTime(), size: info.Size(), users: users}
	return users, nil
}

// dummyHash is checked for unknown users so they take as long as known ones.
var dummyHash = backup.SHA512Crypt("vttctl-no-such-user", "vttctlvttctlvttc")

// verify checks a Basic Authorization header against the logins.
func verify(users map[string]string, header string) (string, bool) {
	scheme, enc, ok := strings.Cut(header, " ")
	if !ok || !strings.EqualFold(scheme, "Basic") {
		return "", false
	}
	raw, err := base64.StdEncoding.DecodeString(strings.TrimSpace(enc))
	if err != nil {
		return "", false
	}
	user, pw, ok := strings.Cut(string(raw), ":")
	if !ok {
		return user, false
	}
	hash, known := users[user]
	if !known {
		hash = dummyHash
	}
	salt := strings.TrimPrefix(hash, "$6$")
	salt, _, _ = strings.Cut(salt, "$")
	got := backup.SHA512Crypt(pw, salt)
	match := subtle.ConstantTimeCompare([]byte(got), []byte(hash)) == 1
	return user, known && match
}

func clip(s string) string {
	if len(s) > 64 {
		return s[:64] + "…"
	}
	return s
}

func challenge(w http.ResponseWriter, realm Realm) {
	w.Header().Set("WWW-Authenticate", `Basic realm="`+realm.Name+`", charset="UTF-8"`)
	w.WriteHeader(http.StatusUnauthorized)
}

func locked(w http.ResponseWriter, wait time.Duration) {
	secs := int((wait + time.Second - 1) / time.Second)
	w.Header().Set("Retry-After", strconv.Itoa(secs))
	w.WriteHeader(http.StatusForbidden)
}
