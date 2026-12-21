// Package troubleshoot checks, layer by layer, that players can reach
// FoundryVTT at its public address (HOSTNAME.DOMAIN), the way a player's
// browser does: the containers, FoundryVTT behind nginx on this server,
// DNS (the server's resolver and a public one), the TCP port, TLS and the
// certificate, and the HTTP answer, then a screenshot of the page. Every
// result reports what was observed, so a failure points at the layer that
// broke instead of a guess.
package troubleshoot

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/llozanos81/vttctl/internal/config"
)

// ScreenshotImage renders the page for the screenshot: Chromium's headless
// shell (linux/amd64 and linux/arm64), pinned by digest. It is pulled the
// first time a screenshot is taken.
const ScreenshotImage = "chromedp/headless-shell:160.0.8195.45@sha256:4e0b5aa7371da0f37d5aec4287254ee074753ad220a25206332a11459ae2e0b0"

// DoHURL is the public DNS-over-HTTPS resolver used to see what the rest
// of the internet resolves (JSON API).
const DoHURL = "https://cloudflare-dns.com/dns-query"

// Step results.
const (
	OK   = "ok"
	Warn = "warn"
	Fail = "fail"
	Skip = "skip"
)

// Step is one check and what it observed.
type Step struct {
	ID     string `json:"id"`
	Title  string `json:"title"`
	Status string `json:"status"`
	// Detail is what was observed (addresses, status codes, errors).
	Detail string `json:"detail"`
	// Hint is what to do about a warning or failure.
	Hint string `json:"hint,omitempty"`
	// Log has evidence such as a failing container's last log lines.
	Log        string `json:"log,omitempty"`
	DurationMS int64  `json:"durationMs"`
}

// Report is the result of Run.
type Report struct {
	URL        string    `json:"url"`
	FQDN       string    `json:"fqdn"`
	Mode       string    `json:"mode"`
	Started    time.Time `json:"started"`
	Steps      []Step    `json:"steps"`
	Screenshot string    `json:"screenshot,omitempty"`
	// OK is true when players can reach FoundryVTT at URL.
	OK bool `json:"ok"`
	// Summary is one sentence about the first failure, or success.
	Summary string `json:"summary"`
}

// Container is the state of one Compose service.
type Container struct {
	Service  string
	ID       string
	State    string // running, exited, restarting...
	Status   string // docker ps status, e.g. "Up 2 hours"
	Restarts int
}

// Env provides the probes. Each one is replaced in tests.
type Env struct {
	Cfg config.Config
	// Cloudflare is the CLOUDFLARE_ONLY address list.
	Cloudflare []netip.Prefix
	// Containers lists the production services.
	Containers func(ctx context.Context) ([]Container, error)
	// Logs returns a container's last lines.
	Logs func(ctx context.Context, id string) string
	// AppStatus fetches FoundryVTT's /api/status inside the Docker
	// network, from the web container (nginx to FoundryVTT).
	AppStatus func(ctx context.Context) (string, error)
	// Traefik describes the managed or external Traefik ("" if unused).
	Traefik func(ctx context.Context) (status, detail string)
	// LookupHost is the server's resolver.
	LookupHost func(ctx context.Context, host string) ([]string, error)
	// PublicLookup resolves through a public resolver (DNS over HTTPS).
	PublicLookup func(ctx context.Context, host string) ([]string, error)
	// PublicIP is this server's address as seen from the internet ("" if
	// unknown).
	PublicIP func(ctx context.Context) string
	// Dial opens TCP connections.
	Dial func(ctx context.Context, network, addr string) (net.Conn, error)
	// LocalURL is nginx on this server, e.g. http://127.0.0.1:30000.
	LocalURL string
	// HTTP fetches URLs; it must not follow redirects (Run checks them).
	HTTP *http.Client
	// RootCAs verifies certificates; nil uses the system pool.
	RootCAs *x509.CertPool
	// Screenshot renders url to a PNG file named name; nil skips it.
	Screenshot func(ctx context.Context, url, name string) error
	// ScreenshotName is the PNG file name passed to Screenshot.
	ScreenshotName string
	Now            func() time.Time
}

type runner struct {
	env Env
	rep *Report
}

func (r *runner) step(id, title string, f func(s *Step)) *Step {
	s := Step{ID: id, Title: title, Status: OK}
	start := r.env.Now()
	f(&s)
	s.DurationMS = r.env.Now().Sub(start).Milliseconds()
	r.rep.Steps = append(r.rep.Steps, s)
	return &r.rep.Steps[len(r.rep.Steps)-1]
}

func mode(c config.Config) string {
	switch {
	case c.CloudflareOnly && c.Traefik != config.TraefikManaged:
		return "cloudflare"
	case c.Traefik == config.TraefikManaged && c.CloudflareOnly:
		return "managed+cloudflare"
	}
	return c.Traefik
}

// Run checks every layer and returns the report. It never stops at the
// first failure: later checks show whether the problem is local, DNS,
// the network path or the proxy.
func Run(ctx context.Context, env Env) Report {
	if env.Now == nil {
		env.Now = time.Now
	}
	c := env.Cfg
	rep := Report{URL: c.PublicURL(), FQDN: c.FQDN(), Mode: mode(c), Started: env.Now()}
	r := &runner{env: env, rep: &rep}
	u, _ := url.Parse(rep.URL)
	port := u.Port()
	if port == "" {
		port = "80"
		if u.Scheme == "https" {
			port = "443"
		}
	}

	r.step("address", "Public address", func(s *Step) {
		s.Detail = fmt.Sprintf("Players use %s (HOSTNAME=%s, DOMAIN=%s, mode %s).", rep.URL, c.Hostname, c.Domain, rep.Mode)
		if !config.PublicName(rep.FQDN) {
			s.Status = Fail
			s.Hint = "Set HOSTNAME and DOMAIN (Settings) to a DNS name you own, e.g. vtt.example.com: " + rep.FQDN + " only works on this machine or network."
		}
	})

	r.step("containers", "Containers", func(s *Step) { r.containers(ctx, s) })

	r.step("foundry", "FoundryVTT inside Docker", func(s *Step) {
		body, err := env.AppStatus(ctx)
		if err != nil {
			s.Status, s.Detail = Fail, "nginx cannot reach FoundryVTT at app:30000: "+err.Error()
			s.Hint = "FoundryVTT is not answering: see the app container's log above, or run Server → Reload."
			return
		}
		s.Detail = "FoundryVTT answers: " + describeStatus(body)
	})

	r.step("nginx", "nginx on this server", func(s *Step) {
		code, body, hdr, err := r.get(ctx, env.LocalURL+"/api/status")
		switch {
		case err != nil:
			s.Status, s.Detail = Fail, fmt.Sprintf("GET %s/api/status: %v", env.LocalURL, err)
			s.Hint = "nginx does not answer on NGINX_PROD_PORT: check the web container above, and that no other program uses the port."
		case code == http.StatusForbidden && strings.Contains(body, "Cloudflare"):
			s.Status, s.Detail = Fail, "nginx refused this server's own address (CLOUDFLARE_ONLY)."
			s.Hint = "Run `vttctl refresh` to rewrite the allowed sources."
		case code != http.StatusOK:
			s.Status, s.Detail = Fail, fmt.Sprintf("GET %s/api/status answered %d %s", env.LocalURL, code, hdr.Get("Server"))
			s.Hint = "nginx answers but cannot reach FoundryVTT (502/504): see the FoundryVTT step."
		default:
			s.Detail = fmt.Sprintf("%s/api/status answers 200: %s", env.LocalURL, describeStatus(body))
		}
	})

	if env.Traefik != nil {
		if st, detail := env.Traefik(ctx); st != "" {
			r.step("traefik", "Traefik", func(s *Step) {
				s.Status, s.Detail = st, detail
				if st != OK {
					s.Hint = "See `vttctl traefik` and the HTTPS tab."
				}
			})
		}
	}

	var addrs []string
	r.step("dns", "DNS for "+rep.FQDN, func(s *Step) { addrs = r.dns(ctx, s, rep.FQDN) })

	var reachable []string
	r.step("tcp", "TCP port "+port, func(s *Step) { reachable = r.tcp(ctx, s, addrs, port) })

	if u.Scheme == "https" {
		r.step("tls", "HTTPS certificate", func(s *Step) {
			if len(reachable) == 0 {
				s.Status, s.Detail = Skip, "no address accepted the connection"
				return
			}
			r.tls(ctx, s, rep.FQDN, net.JoinHostPort(reachable[0], port))
		})
	}

	httpOK := r.step("http", "HTTP answer at "+rep.URL, func(s *Step) {
		if len(reachable) == 0 {
			s.Status, s.Detail = Skip, "no address accepted the connection"
			return
		}
		r.http(ctx, s, rep.URL)
	}).Status == OK

	if u.Scheme == "https" && c.Traefik == config.TraefikManaged {
		r.step("redirect", "HTTP redirects to HTTPS", func(s *Step) {
			code, _, hdr, err := r.get(ctx, "http://"+rep.FQDN+"/")
			switch {
			case err != nil:
				s.Status, s.Detail = Warn, "http://"+rep.FQDN+"/: "+err.Error()
				s.Hint = "Port 80 must be open for Let's Encrypt renewals and the redirect."
			case code >= 300 && code < 400 && strings.HasPrefix(hdr.Get("Location"), "https://"):
				s.Detail = fmt.Sprintf("%d to %s", code, hdr.Get("Location"))
			default:
				s.Status, s.Detail = Warn, fmt.Sprintf("answered %d without a redirect to HTTPS", code)
			}
		})
	}

	r.step("screenshot", "Screenshot", func(s *Step) {
		switch {
		case env.Screenshot == nil:
			s.Status, s.Detail = Skip, "not requested"
		case !httpOK:
			s.Status, s.Detail = Skip, "the public address does not work yet"
		default:
			sctx, cancel := context.WithTimeout(ctx, 6*time.Minute) // the first run pulls Chromium
			defer cancel()
			if err := env.Screenshot(sctx, rep.URL, env.ScreenshotName); err != nil {
				s.Status, s.Detail = Warn, "could not take a screenshot: "+err.Error()
				return
			}
			rep.Screenshot = env.ScreenshotName
			s.Detail = "rendered " + rep.URL + " in Chromium"
		}
	})

	rep.OK = httpOK
	switch {
	case httpOK:
		rep.Summary = "Players can reach FoundryVTT at " + rep.URL + "."
	default:
		for _, s := range rep.Steps {
			if s.Status == Fail {
				rep.Summary = s.Title + ": " + s.Detail
				break
			}
		}
		if rep.Summary == "" {
			rep.Summary = "FoundryVTT is not reachable at " + rep.URL + "."
		}
	}
	return rep
}

func (r *runner) containers(ctx context.Context, s *Step) {
	list, err := r.env.Containers(ctx)
	if err != nil {
		s.Status, s.Detail = Fail, "docker: "+err.Error()
		return
	}
	want := []string{"app", "web", "auth"}
	if r.env.Cfg.Traefik == config.TraefikManaged {
		want = append(want, "traefik")
	}
	byService := map[string]Container{}
	for _, c := range list {
		byService[c.Service] = c
	}
	var parts []string
	for _, svc := range want {
		c, ok := byService[svc]
		switch {
		case !ok:
			s.Status = Fail
			parts = append(parts, svc+": missing")
			s.Hint = "Start everything with Server → Start (vttctl start)."
		case c.State != "running":
			s.Status = Fail
			parts = append(parts, fmt.Sprintf("%s: %s (%s)", svc, c.State, c.Status))
			s.Log += "--- " + svc + " ---\n" + r.env.Logs(ctx, c.ID) + "\n"
			s.Hint = "A container is not running: its log is below."
		case c.Restarts > 0 && strings.Contains(c.Status, "second"):
			if s.Status == OK {
				s.Status = Warn
			}
			parts = append(parts, fmt.Sprintf("%s: running, restarted %d times", svc, c.Restarts))
			s.Log += "--- " + svc + " ---\n" + r.env.Logs(ctx, c.ID) + "\n"
		default:
			parts = append(parts, svc+": "+c.Status)
		}
	}
	s.Detail = strings.Join(parts, "; ")
}

// describeStatus summarizes FoundryVTT's /api/status JSON.
func describeStatus(body string) string {
	var st struct {
		Active  bool   `json:"active"`
		Version string `json:"version"`
		World   string `json:"world"`
	}
	if err := json.Unmarshal([]byte(body), &st); err != nil || st.Version == "" {
		return "an answer that is not FoundryVTT's status (" + clip(body, 80) + ")"
	}
	if st.Active {
		return fmt.Sprintf("FoundryVTT %s, world %s is active", st.Version, st.World)
	}
	return fmt.Sprintf("FoundryVTT %s, no world launched", st.Version)
}

func clip(s string, n int) string {
	s = strings.Join(strings.Fields(s), " ")
	if len(s) > n {
		return s[:n] + "..."
	}
	return s
}

func (r *runner) inCloudflare(addr string) bool {
	a, err := netip.ParseAddr(addr)
	if err != nil {
		return false
	}
	for _, p := range r.env.Cloudflare {
		if p.Contains(a.Unmap()) {
			return true
		}
	}
	return false
}

func (r *runner) dns(ctx context.Context, s *Step, fqdn string) []string {
	local, lerr := r.env.LookupHost(ctx, fqdn)
	var public []string
	var perr error
	if r.env.PublicLookup != nil {
		public, perr = r.env.PublicLookup(ctx, fqdn)
	}
	ip := ""
	if r.env.PublicIP != nil {
		ip = r.env.PublicIP(ctx)
	}
	var notes []string
	switch {
	case lerr != nil:
		notes = append(notes, "this server's resolver: "+lerr.Error())
	default:
		notes = append(notes, "this server's resolver: "+strings.Join(local, ", "))
	}
	switch {
	case r.env.PublicLookup == nil:
	case perr != nil:
		notes = append(notes, "public DNS (1.1.1.1): "+perr.Error())
	default:
		notes = append(notes, "public DNS (1.1.1.1): "+strings.Join(public, ", "))
	}
	if ip != "" {
		notes = append(notes, "this server's public address: "+ip)
	}
	s.Detail = strings.Join(notes, "; ")
	addrs := public
	if len(addrs) == 0 {
		addrs = local
	}
	if len(addrs) == 0 {
		s.Status = Fail
		s.Hint = "Create a DNS A record (and AAAA for IPv6) for " + fqdn + " pointing to this server's public address"
		if ip != "" {
			s.Hint += " " + ip
		}
		s.Hint += ". New records can take a few minutes to appear."
		return nil
	}
	cf := r.env.Cfg.CloudflareOnly
	if cf {
		for _, a := range addrs {
			if !r.inCloudflare(a) {
				s.Status = Fail
				s.Hint = fmt.Sprintf("%s resolves to %s, which is not Cloudflare: turn the DNS record's proxy on (orange cloud), or this server refuses the players (CLOUDFLARE_ONLY).", fqdn, a)
				return addrs
			}
		}
		s.Detail += "; the name is proxied by Cloudflare"
		return addrs
	}
	if ip != "" && !slices.Contains(addrs, ip) {
		allCF := true
		for _, a := range addrs {
			allCF = allCF && r.inCloudflare(a)
		}
		s.Status = Warn
		if allCF {
			s.Hint = "The name is proxied by Cloudflare, but CLOUDFLARE_ONLY is off: use HTTPS → Cloudflare so that invitation links and the source check match."
		} else {
			s.Hint = fmt.Sprintf("%s does not point to this server's public address %s. That is fine behind a load balancer or a NAT with another address; otherwise fix the DNS record.", fqdn, ip)
		}
	}
	if len(local) > 0 && len(public) > 0 && !sameSet(local, public) {
		if s.Status == OK {
			s.Status = Warn
		}
		s.Hint = strings.TrimSpace(s.Hint + " This server's resolver and the public DNS disagree (split DNS or a record that just changed).")
	}
	return addrs
}

func sameSet(a, b []string) bool {
	a, b = slices.Clone(a), slices.Clone(b)
	slices.Sort(a)
	slices.Sort(b)
	return slices.Equal(a, b)
}

func (r *runner) tcp(ctx context.Context, s *Step, addrs []string, port string) []string {
	if len(addrs) == 0 {
		s.Status, s.Detail = Skip, "no address to connect to"
		return nil
	}
	var ok, notes []string
	refused, timedOut := false, false
	for _, a := range addrs {
		dctx, cancel := context.WithTimeout(ctx, 6*time.Second)
		conn, err := r.env.Dial(dctx, "tcp", net.JoinHostPort(a, port))
		cancel()
		if err != nil {
			notes = append(notes, fmt.Sprintf("%s: %v", net.JoinHostPort(a, port), err))
			var ne net.Error
			switch {
			case errors.Is(err, errRefused) || strings.Contains(err.Error(), "refused"):
				refused = true
			case errors.As(err, &ne) && ne.Timeout(), errors.Is(err, context.DeadlineExceeded):
				timedOut = true
			}
			continue
		}
		_ = conn.Close()
		ok = append(ok, a)
		notes = append(notes, net.JoinHostPort(a, port)+": connected")
	}
	s.Detail = strings.Join(notes, "; ")
	switch {
	case len(ok) == len(addrs):
	case len(ok) > 0:
		s.Status = Warn
		s.Hint = "Some addresses do not accept connections (often IPv6): players on those fail. Fix the firewall for them or remove their DNS records."
	default:
		s.Status = Fail
		switch {
		case timedOut:
			s.Hint = "The connection timed out: a firewall drops it. Open port " + port + " in the server's firewall (ufw/firewalld) and in your cloud provider's security group, and forward it on your router if the server is at home."
		case refused:
			s.Hint = "The connection was refused: nothing listens on port " + port + " at that address, or a firewall rejects it. Check that nginx/Traefik publishes the port and that the DNS record points to this server."
		default:
			s.Hint = "Players cannot open a connection to the server."
		}
		if r.env.Cfg.Traefik == config.TraefikManaged && port == "443" {
			s.Hint += " With vttctl's Traefik, ports 80 and 443 must both be open."
		}
	}
	return ok
}

// errRefused lets tests simulate a refused connection.
var errRefused = errors.New("connection refused")

func (r *runner) handshake(ctx context.Context, cfg *tls.Config, addr string) (tls.ConnectionState, error) {
	tctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	raw, err := r.env.Dial(tctx, "tcp", addr)
	if err != nil {
		return tls.ConnectionState{}, err
	}
	defer raw.Close()
	conn := tls.Client(raw, cfg)
	if err := conn.HandshakeContext(tctx); err != nil {
		return tls.ConnectionState{}, err
	}
	return conn.ConnectionState(), nil
}

func (r *runner) tls(ctx context.Context, s *Step, fqdn, addr string) {
	cs, err := r.handshake(ctx, &tls.Config{ServerName: fqdn, RootCAs: r.env.RootCAs, MinVersion: tls.VersionTLS12}, addr)
	if err == nil {
		cert := cs.PeerCertificates[0]
		s.Detail = fmt.Sprintf("valid for %s, issued by %s, expires %s", strings.Join(cert.DNSNames, ", "), cert.Issuer.CommonName, cert.NotAfter.UTC().Format("2006-01-02"))
		if left := cert.NotAfter.Sub(r.env.Now()); left < 14*24*time.Hour {
			s.Status = Warn
			s.Hint = fmt.Sprintf("The certificate expires in %d days and should have been renewed: check Traefik's log.", int(left.Hours()/24))
		}
		return
	}
	s.Status, s.Detail = Fail, err.Error()
	// Look at the certificate anyway to say what is wrong with it.
	if cs, err2 := r.handshake(ctx, &tls.Config{ServerName: fqdn, InsecureSkipVerify: true}, addr); err2 == nil { //nolint:gosec // only to describe a broken certificate
		cert := cs.PeerCertificates[0]
		s.Detail += fmt.Sprintf(" (the server sent a certificate for %s, issued by %s)", strings.Join(append([]string{cert.Subject.CommonName}, cert.DNSNames...), ", "), cert.Issuer.CommonName)
		if strings.Contains(cert.Subject.CommonName, "TRAEFIK DEFAULT CERT") {
			s.Hint = "Traefik has no certificate for " + fqdn + " yet and serves its default one: Let's Encrypt could not validate the name. Check that DNS points here and port 80 is open, then see `docker logs foundryvtt_prod-traefik-1`."
			return
		}
	}
	var unknown x509.UnknownAuthorityError
	var hostErr x509.HostnameError
	switch {
	case errors.As(err, &hostErr):
		s.Hint = "The certificate is for another name: the DNS record may point to another site, or the proxy has no certificate for " + fqdn + "."
	case errors.As(err, &unknown):
		s.Hint = "The certificate is not from a trusted authority (self-signed or a staging CA): players get a security warning."
	default:
		s.Hint = "The HTTPS handshake failed: is something other than HTTPS listening on this port?"
	}
}

func (r *runner) get(ctx context.Context, rawURL string) (int, string, http.Header, error) {
	gctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(gctx, http.MethodGet, rawURL, nil)
	if err != nil {
		return 0, "", nil, err
	}
	req.Header.Set("User-Agent", "vttctl-troubleshoot")
	resp, err := r.env.HTTP.Do(req)
	if err != nil {
		return 0, "", nil, err
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(io.LimitReader(resp.Body, 64<<10))
	return resp.StatusCode, string(body), resp.Header, nil
}

// cloudflareErrors explains Cloudflare's 52x answers.
var cloudflareErrors = map[int]string{
	520: "Cloudflare got an empty or invalid answer from this server.",
	521: "Cloudflare could not connect to this server: nginx is not reachable on the origin port, or the server's firewall blocks Cloudflare.",
	522: "Cloudflare's connection to this server timed out: a firewall drops it, or the origin port is wrong (Cloudflare proxies HTTP to 80, 8080, 8880, 2052, 2082, 2086, 2095 unless an Origin Rule says otherwise).",
	523: "Cloudflare cannot route to this server's address: check the DNS record's address.",
	524: "This server took too long to answer Cloudflare.",
	525: "Cloudflare's HTTPS handshake with this server failed: with HTTPS → Cloudflare set SSL/TLS to Flexible, or Full with vttctl's Traefik.",
	526: "Cloudflare does not accept this server's certificate: set SSL/TLS to Full (not strict) until Traefik has a valid one.",
}

func (r *runner) http(ctx context.Context, s *Step, base string) {
	code, body, hdr, err := r.get(ctx, strings.TrimRight(base, "/")+"/api/status")
	if err != nil {
		s.Status, s.Detail = Fail, err.Error()
		s.Hint = "The connection opens but the request fails: see the TLS step, or a proxy in front of the server."
		return
	}
	via := ""
	if ray := hdr.Get("Cf-Ray"); ray != "" {
		via = " via Cloudflare (cf-ray " + ray + ")"
	} else if srv := hdr.Get("Server"); srv != "" {
		via = " from " + srv
	}
	switch {
	case code == http.StatusOK:
		desc := describeStatus(body)
		if strings.HasPrefix(desc, "an answer that is not") {
			s.Status = Fail
			s.Detail = fmt.Sprintf("200%s, but %s", via, desc)
			s.Hint = "Another web site answers at this address: the DNS record or the proxy route points elsewhere."
			return
		}
		s.Detail = fmt.Sprintf("200%s: %s", via, desc)
	case cloudflareErrors[code] != "":
		s.Status, s.Detail = Fail, fmt.Sprintf("%d%s", code, via)
		s.Hint = cloudflareErrors[code]
	case code == http.StatusForbidden && strings.Contains(body, "Cloudflare"):
		s.Status, s.Detail = Fail, "403: nginx refused the connection (CLOUDFLARE_ONLY)"
		s.Hint = "The request did not come through Cloudflare: proxy the DNS record (orange cloud)."
	case code >= 300 && code < 400:
		s.Status, s.Detail = Fail, fmt.Sprintf("%d%s, redirect to %s", code, via, hdr.Get("Location"))
		s.Hint = "The address redirects elsewhere: check SSL_ENABLED and PUBLIC_PROD_PORT, and the proxy's settings."
	case code == http.StatusNotFound:
		s.Status, s.Detail = Fail, "404"+via
		s.Hint = "The proxy has no route for " + r.rep.FQDN + ": with your own Traefik, check its network, entry point and that it reads Docker labels (`vttctl traefik`)."
	case code == http.StatusBadGateway || code == http.StatusServiceUnavailable || code == http.StatusGatewayTimeout:
		s.Status, s.Detail = Fail, strconv.Itoa(code)+via
		s.Hint = "The proxy cannot reach FoundryVTT: see the containers and FoundryVTT steps."
	default:
		s.Status, s.Detail = Fail, strconv.Itoa(code)+via+": "+clip(body, 120)
	}
}

// DoHLookup returns a resolver that asks a public DNS-over-HTTPS server
// (JSON API) for A and AAAA records.
func DoHLookup(client *http.Client, endpoint string) func(ctx context.Context, host string) ([]string, error) {
	return func(ctx context.Context, host string) ([]string, error) {
		var out []string
		for _, typ := range []string{"A", "AAAA"} {
			ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
			req, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint+"?name="+url.QueryEscape(host)+"&type="+typ, nil)
			if err != nil {
				cancel()
				return nil, err
			}
			req.Header.Set("Accept", "application/dns-json")
			resp, err := client.Do(req)
			if err != nil {
				cancel()
				return nil, err
			}
			var ans struct {
				Status int `json:"Status"`
				Answer []struct {
					Type int    `json:"type"`
					Data string `json:"data"`
				} `json:"Answer"`
			}
			err = json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&ans)
			_ = resp.Body.Close()
			cancel()
			if err != nil {
				return nil, fmt.Errorf("parse DNS answer: %w", err)
			}
			if ans.Status == 3 {
				return nil, fmt.Errorf("no such name (NXDOMAIN)")
			}
			for _, a := range ans.Answer {
				if (a.Type == 1 || a.Type == 28) && net.ParseIP(a.Data) != nil {
					out = append(out, a.Data)
				}
			}
		}
		if len(out) == 0 {
			return nil, errors.New("no A or AAAA record")
		}
		return out, nil
	}
}
