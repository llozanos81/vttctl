//go:build e2e

package e2e

import (
	"crypto/tls"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"strings"
	"testing"
	"time"

	"github.com/llozanos81/vttctl/internal/traefik"
)

const traefikFQDN = "vtt.e2e-vttctl.dev"

// viaTraefik sends a request to ports 80 or 443 of the test daemon with
// the public host name, accepting Traefik's self-signed certificate (the
// tests never contact Let's Encrypt).
func (e *env) viaTraefik(scheme, path, user, pw string) httpResult {
	e.t.Helper()
	port := e.httpPort
	if scheme == "https" {
		port = e.httpsPort
	}
	req, err := http.NewRequest(http.MethodGet, fmt.Sprintf("%s://127.0.0.1:%d%s", scheme, port, path), nil)
	if err != nil {
		e.t.Fatal(err)
	}
	req.Host = traefikFQDN
	if user != "" {
		req.SetBasicAuth(user, pw)
	}
	client := &http.Client{
		Timeout:       30 * time.Second,
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
		Transport: &http.Transport{TLSClientConfig: &tls.Config{
			ServerName:         traefikFQDN,
			InsecureSkipVerify: true, //nolint:gosec // Traefik's default certificate in a throwaway daemon
		}},
	}
	resp, err := client.Do(req)
	if err != nil {
		return httpResult{body: []byte(err.Error())}
	}
	defer resp.Body.Close()
	b, _ := io.ReadAll(resp.Body)
	r := httpResult{code: resp.StatusCode, body: b, header: resp.Header}
	_ = json.Unmarshal(b, &r.json)
	return r
}

// waitTraefik waits until Traefik routes path to FoundryVTT.
func (e *env) waitTraefik(scheme, path string) httpResult {
	e.t.Helper()
	var r httpResult
	for deadline := time.Now().Add(3 * time.Minute); time.Now().Before(deadline); time.Sleep(2 * time.Second) {
		if r = e.viaTraefik(scheme, path, "", ""); r.code == 200 {
			return r
		}
	}
	e.t.Fatalf("%s://%s%s through Traefik: %d %s", scheme, traefikFQDN, path, r.code, r.body)
	return r
}

func (e *env) container(service string) string {
	e.t.Helper()
	id := strings.TrimSpace(e.mustDocker("ps", "-q", "--filter", "label=com.docker.compose.project=foundryvtt_prod", "--filter", "label=com.docker.compose.service="+service))
	if id == "" {
		e.t.Fatalf("%s is not running", service)
	}
	return id
}

// lockoutComesFromClient fails 5 /backups logins through Traefik and
// checks the lockout hit the client's address, not Traefik's.
func (e *env) lockoutComesFromClient(scheme, traefikIP string) {
	e.t.Helper()
	for i := 1; i <= 5; i++ {
		r := e.viaTraefik(scheme, "/backups/", "admin", "wrong-"+randHex(4))
		want := http.StatusUnauthorized
		if i == 5 {
			want = http.StatusTooManyRequests
		}
		if r.code != want {
			e.t.Fatalf("bad login %d through Traefik: %d, want %d", i, r.code, want)
		}
	}
	logs := e.mustDocker("logs", e.container("auth"))
	m := regexp.MustCompile(`from (\S+) \(5 failures\): locked out`).FindAllStringSubmatch(logs, -1)
	if len(m) == 0 {
		e.t.Fatalf("no lockout logged:\n%s", logs)
	}
	if addr := m[len(m)-1][1]; addr == traefikIP || addr == "unknown" {
		e.t.Errorf("the lockout hit Traefik (%s), so one attacker would lock everyone out", addr)
	}
}

// traefikExternal publishes vttctl through a Traefik that vttctl did not
// start, as on a server that already runs one.
func (e *env) traefikExternal(t *testing.T, version string) {
	e.mustDocker("network", "create", "e2e_proxy")
	e.mustDocker("run", "-d", "--name", "e2e-traefik", "--network", "e2e_proxy", "-p", "80:80",
		"-v", "/var/run/docker.sock:/var/run/docker.sock:ro", traefik.Image,
		"--providers.docker=true", "--providers.docker.exposedbydefault=false", "--entrypoints.web.address=:80")
	t.Cleanup(func() {
		_, _ = e.docker("rm", "-f", "e2e-traefik")
		_, _ = e.docker("network", "rm", "e2e_proxy")
	})

	out := e.ok("--yes", "traefik", "setup", "--mode", "external", "--hostname", "vtt", "--domain", "e2e-vttctl.dev")
	for _, want := range []string{"TRAEFIK_NETWORK=e2e_proxy", "TRUSTED_PROXIES="} {
		if !strings.Contains(out, want) {
			t.Errorf("setup output misses %q:\n%s", want, out)
		}
	}
	e.waitRunning(version)
	if r := e.waitTraefik("http", "/api/status"); r.json["version"] != version {
		t.Errorf("status through Traefik: %s", r.body)
	}
	if st := e.ok("traefik"); !strings.Contains(st, "external") || !strings.Contains(st, "e2e-traefik") {
		t.Errorf("traefik status:\n%s", st)
	}
	ip := strings.TrimSpace(e.mustDocker("inspect", "--format", `{{(index .NetworkSettings.Networks "e2e_proxy").IPAddress}}`, "e2e-traefik"))
	e.lockoutComesFromClient("http", ip)
}

// traefikManaged lets vttctl run Traefik on ports 80 and 443.
func (e *env) traefikManaged(t *testing.T) {
	// The other Traefik holds port 80: setup must refuse.
	if out, err := e.vttctl("", "--yes", "traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "e2e-vttctl.dev"); err == nil ||
		!strings.Contains(out, "port 80 is used by the container e2e-traefik") {
		t.Fatalf("setup ignored the busy port: %v\n%s", err, out)
	}
	e.mustDocker("rm", "-f", "e2e-traefik")
	// Never contact Let's Encrypt from tests: Traefik then serves its
	// default certificate.
	e.ok("config", "set", "ACME_CA_SERVER=https://127.0.0.1:1/directory")
	// Real FoundryVTT writes options.json on its first start; the fake
	// releases do not. The entrypoint updates it on the next start.
	e.appExec(`mkdir -p /home/foundry/userdata/Config && printf '{"language":"en.core","proxySSL":false}' > /home/foundry/userdata/Config/options.json`)
	e.ok("--yes", "traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "e2e-vttctl.dev", "--email", "gm@e2e-vttctl.dev")
	_, _ = e.docker("network", "rm", "e2e_proxy") // nginx left it

	r := e.waitTraefik("https", "/api/status")
	if r.header.Get("Strict-Transport-Security") == "" {
		t.Error("no HSTS header over HTTPS")
	}
	redirect := e.viaTraefik("http", "/join?x=1", "", "")
	if redirect.code != http.StatusPermanentRedirect && redirect.code != http.StatusMovedPermanently {
		t.Errorf("HTTP: %d, want a permanent redirect", redirect.code)
	}
	if loc := redirect.header.Get("Location"); loc != "https://"+traefikFQDN+"/join?x=1" {
		t.Errorf("redirect to %q", loc)
	}
	if r := e.viaTraefik("https", "/backups/", "admin", e.backupsPW); r.code != 200 {
		t.Errorf("/backups over HTTPS: %d", r.code)
	}

	// nginx no longer serves plain HTTP to the network.
	if out := e.mustDocker("inspect", "--format", `{{range $p, $b := .HostConfig.PortBindings}}{{range $b}}{{.HostIp}} {{end}}{{end}}`, e.container("web")); strings.TrimSpace(out) != "127.0.0.1" {
		t.Errorf("nginx published on %q", out)
	}
	// Traefik: read-only, no capabilities, no Docker socket.
	tr := e.container(traefik.Service)
	if out := e.mustDocker("inspect", "--format", "{{.HostConfig.ReadonlyRootfs}} {{len .HostConfig.CapDrop}} {{range .Mounts}}{{.Destination}} {{end}}", tr); !strings.HasPrefix(out, "true 1") || strings.Contains(out, "docker.sock") {
		t.Errorf("traefik container: %s", out)
	}
	// FoundryVTT builds https:// invitation links.
	opts := e.appExec(`cat /home/foundry/userdata/Config/options.json`)
	var o struct {
		ProxySSL  bool   `json:"proxySSL"`
		ProxyPort int    `json:"proxyPort"`
		Hostname  string `json:"hostname"`
	}
	if err := json.Unmarshal([]byte(opts), &o); err != nil || !o.ProxySSL || o.ProxyPort != 443 || o.Hostname != traefikFQDN {
		t.Errorf("options.json: %v %s", err, opts)
	}
	if st := e.ok("traefik"); !strings.Contains(st, "managed") || !strings.Contains(st, "Traefik:     running") || !strings.Contains(st, "Certificate:") {
		t.Errorf("traefik status:\n%s", st)
	}
	ip := strings.TrimSpace(e.mustDocker("inspect", "--format", `{{(index .NetworkSettings.Networks "foundryvtt_prod_backend").IPAddress}}`, tr))
	e.lockoutComesFromClient("https", ip)
}
