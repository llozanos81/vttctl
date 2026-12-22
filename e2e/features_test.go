//go:build e2e

package e2e

import (
	"bufio"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"
)

// terminalStream reads a terminal's server-sent events into a buffer.
type terminalStream struct {
	mu   sync.Mutex
	out  bytes.Buffer
	done chan struct{}
	resp *http.Response
}

func (e *env) openTerminalStream(id string) *terminalStream {
	e.t.Helper()
	// The stream stays open while the test reads it; the deadline only
	// stops a hung server from blocking the run.
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Minute)
	e.t.Cleanup(cancel)
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, e.url("/admin/api/terminals/"+id+"/stream"), nil)
	if err != nil {
		e.t.Fatal(err)
	}
	req.SetBasicAuth("admin", e.adminPW)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		e.t.Fatal(err)
	}
	if resp.StatusCode != 200 || !strings.HasPrefix(resp.Header.Get("Content-Type"), "text/event-stream") {
		e.t.Fatalf("stream: %d %s", resp.StatusCode, resp.Header.Get("Content-Type"))
	}
	s := &terminalStream{done: make(chan struct{}), resp: resp}
	go func() {
		defer close(s.done)
		sc := bufio.NewScanner(resp.Body)
		sc.Buffer(make([]byte, 1<<20), 1<<20)
		event := ""
		for sc.Scan() {
			line := sc.Text()
			switch {
			case strings.HasPrefix(line, "event: "):
				event = strings.TrimPrefix(line, "event: ")
			case strings.HasPrefix(line, "data: ") && event == "":
				b, err := base64.StdEncoding.DecodeString(strings.TrimPrefix(line, "data: "))
				if err == nil {
					s.mu.Lock()
					s.out.Write(b)
					s.mu.Unlock()
				}
			case line == "":
				event = ""
			}
		}
	}()
	return s
}

func (s *terminalStream) text() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.out.String()
}

func (s *terminalStream) waitFor(t *testing.T, want string, d time.Duration) {
	t.Helper()
	deadline := time.Now().Add(d)
	for time.Now().Before(deadline) {
		if strings.Contains(s.text(), want) {
			return
		}
		time.Sleep(200 * time.Millisecond)
	}
	t.Fatalf("terminal output lacks %q:\n%s", want, s.text())
}

// adminTerminal opens a web terminal, runs a command in FoundryVTT's
// container through it and closes it.
func (e *env) adminTerminal(t *testing.T) {
	if r := e.admin(http.MethodPost, "/jobs", map[string]any{"action": "term-attach", "params": map[string]string{}}); r.code != 400 {
		t.Errorf("terminal action started as a job: %d %s", r.code, r.body)
	}
	if r := e.admin(http.MethodPost, "/terminals", map[string]any{"action": "info"}); r.code != 400 {
		t.Errorf("non-terminal action opened a terminal: %d", r.code)
	}
	// Without the CSRF header nothing starts.
	if r := e.request(http.MethodPost, "/admin/api/terminals", "admin", e.adminPW, strings.NewReader(`{"action":"term-attach"}`), nil); r.code != 403 {
		t.Errorf("terminal without the CSRF header: %d", r.code)
	}
	r := e.admin(http.MethodPost, "/terminals", map[string]any{"action": "term-attach"})
	if r.code != http.StatusCreated {
		t.Fatalf("open terminal: %d %s", r.code, r.body)
	}
	id := r.json["terminal"].(map[string]any)["id"].(string)
	s := e.openTerminalStream(id)
	defer s.resp.Body.Close()
	if r := e.admin(http.MethodPost, "/terminals/"+id+"/resize", map[string]int{"cols": 120, "rows": 40}); r.code != 204 && r.code != 200 {
		t.Errorf("resize: %d %s", r.code, r.body)
	}
	// The shell may print its prompt late; send until the answer appears.
	deadline := time.Now().Add(90 * time.Second)
	for !strings.Contains(s.text(), "vtt42") && time.Now().Before(deadline) {
		if r := e.admin(http.MethodPost, "/terminals/"+id+"/input", []byte("echo vtt$((40+2)) $(stty size)\r")); r.code != 204 && r.code != 200 {
			t.Fatalf("input: %d %s", r.code, r.body)
		}
		time.Sleep(3 * time.Second)
	}
	s.waitFor(t, "vtt42", time.Second)
	if !strings.Contains(s.text(), "vtt42 40 120") {
		t.Errorf("terminal size not applied:\n%s", s.text())
	}
	if l := e.admin(http.MethodGet, "/terminals", nil); !bytes.Contains(l.body, []byte(id)) {
		t.Errorf("terminal not listed: %s", l.body)
	}
	if r := e.admin(http.MethodDelete, "/terminals/"+id, nil); r.code != 204 && r.code != 200 {
		t.Errorf("close: %d %s", r.code, r.body)
	}
	select {
	case <-s.done:
	case <-time.After(30 * time.Second):
		t.Error("the stream did not end after closing the terminal")
	}
	deadline = time.Now().Add(30 * time.Second)
	for {
		left := strings.TrimSpace(e.mustDocker("ps", "-aq", "--filter", "label=io.vttctl.terminal"))
		if left == "" {
			break
		}
		if time.Now().After(deadline) {
			t.Errorf("terminal container left behind: %s", left)
			break
		}
		time.Sleep(time.Second)
	}
}

// troubleshootJSON is the subset of the report the test reads.
type troubleshootJSON struct {
	OK    bool   `json:"ok"`
	URL   string `json:"url"`
	Steps []struct {
		ID     string `json:"id"`
		Status string `json:"status"`
		Detail string `json:"detail"`
		Hint   string `json:"hint"`
	} `json:"steps"`
	Screenshot string `json:"screenshot"`
}

func (r troubleshootJSON) step(id string) string {
	for _, s := range r.Steps {
		if s.ID == id {
			return s.Status
		}
	}
	return ""
}

// adminTroubleshoot checks a broken name (the DNS step must say so) and a
// working one, through /admin with a screenshot.
func (e *env) adminTroubleshoot(t *testing.T) {
	e.ok("config", "set", "HOSTNAME=vtt", "DOMAIN=does-not-exist.invalid")
	out, err := e.vttctl("", "troubleshoot", "--json")
	if err == nil {
		t.Errorf("troubleshoot passed with an unresolvable name:\n%s", out)
	}
	var bad troubleshootJSON
	if jerr := json.Unmarshal([]byte(out[strings.Index(out, "{"):strings.LastIndex(out, "}")+1]), &bad); jerr != nil {
		t.Fatalf("troubleshoot --json: %v\n%s", jerr, out)
	}
	if bad.OK || bad.step("dns") != "fail" || bad.step("containers") != "ok" || bad.step("nginx") != "ok" {
		t.Errorf("broken DNS report:\n%s", out)
	}

	// A public name that resolves to the loopback address, where the job
	// (host network inside the daemon) reaches nginx. *.localhost names are
	// reported as local-only on purpose.
	if _, err := net.LookupHost("vtt.localtest.me"); err != nil {
		t.Skipf("vtt.localtest.me does not resolve here: %v", err)
	}
	e.ok("config", "set", "HOSTNAME=vtt", "DOMAIN=localtest.me")
	_, state, log := e.jobID("troubleshoot", map[string]string{"screenshot": "true"}, "")
	if state != "done" {
		t.Errorf("troubleshoot job: %s\n%s", state, log)
	}
	r := e.admin(http.MethodGet, "/troubleshoot", nil)
	var rep troubleshootJSON
	if err := json.Unmarshal(r.body, &rep); err != nil || !rep.OK {
		t.Fatalf("report: %d %v\n%s", r.code, err, r.body)
	}
	for _, id := range []string{"containers", "foundry", "nginx", "dns", "tcp", "http", "screenshot"} {
		if st := rep.step(id); st != "ok" && (st != "warn" || id == "screenshot") {
			t.Errorf("step %s: %q\n%s", id, st, r.body)
		}
	}
	shot := e.request(http.MethodGet, "/admin/api/troubleshoot/screenshot", "admin", e.adminPW, nil, nil)
	if shot.code != 200 || !bytes.HasPrefix(shot.body, []byte("\x89PNG")) || len(shot.body) < 2000 {
		t.Errorf("screenshot: %d, %d bytes", shot.code, len(shot.body))
	}
}

// cloudflareMode switches to Cloudflare-only and back.
func (e *env) cloudflareMode(t *testing.T, version string) {
	e.ok("--yes", "traefik", "setup", "--mode", "cloudflare", "--port", fmt.Sprint(e.prodPort))
	e.waitRunning(version)
	cfg := e.ok("config")
	for _, want := range []string{"CLOUDFLARE_ONLY=true", "SSL_ENABLED=true", "PUBLIC_PROD_PORT=443", "TRAEFIK=off"} {
		if !strings.Contains(cfg, want) {
			t.Errorf(".env lacks %s:\n%s", want, cfg)
		}
	}
	web := strings.TrimSpace(e.mustDocker("ps", "-q", "--filter", "label=com.docker.compose.project=foundryvtt_prod", "--filter", "label=com.docker.compose.service=web"))
	conf := e.mustDocker("exec", web, "nginx", "-T")
	for _, want := range []string{"real_ip_header CF-Connecting-IP", "set_real_ip_from 173.245.48.0/20", "$vttctl_source_ok"} {
		if !strings.Contains(conf, want) {
			t.Errorf("nginx config lacks %q", want)
		}
	}
	// This test reaches nginx from a private address, which is always
	// allowed.
	if r := e.request(http.MethodGet, "/api/status", "", "", nil, nil); r.code != 200 {
		t.Errorf("local source refused: %d %s", r.code, r.body)
	}
	e.ok("cloudflare", "set", "203.0.113.0/24", "2001:db8::/32")
	// The nginx config changed: web was recreated.
	web = strings.TrimSpace(e.mustDocker("ps", "-q", "--filter", "label=com.docker.compose.project=foundryvtt_prod", "--filter", "label=com.docker.compose.service=web"))
	if conf := e.mustDocker("exec", web, "cat", "/etc/nginx/vttctl/sources-server.conf"); !strings.Contains(conf, "203.0.113.0/24") || strings.Contains(conf, "173.245.48.0/20") {
		t.Errorf("cloudflare set not applied:\n%s", conf)
	}
	if out := e.ok("cloudflare"); !strings.Contains(out, "203.0.113.0/24") {
		t.Errorf("cloudflare status:\n%s", out)
	}
	e.ok("cloudflare", "reset")
	if r := e.admin(http.MethodGet, "/overview", nil); !bytes.Contains(r.body, []byte(`"enabled":true`)) || !bytes.Contains(r.body, []byte("173.245.48.0/20")) {
		t.Errorf("overview cloudflare:\n%s", r.body)
	}

	e.ok("--yes", "traefik", "setup", "--mode", "off")
	e.ok("config", "set", fmt.Sprintf("PUBLIC_PROD_PORT=%d", e.prodPort), "SSL_ENABLED=false")
	e.ok("restart")
	e.waitRunning(version)
	if cfg := e.ok("config"); !strings.Contains(cfg, "CLOUDFLARE_ONLY=false") {
		t.Errorf("mode off left CLOUDFLARE_ONLY on:\n%s", cfg)
	}
}

// devWorkflow imports production into dev, changes a world there and
// promotes it back.
func (e *env) devWorkflow(t *testing.T, version string) {
	e.ok("config", "set", "DEV_ENABLED=true")
	// Earlier steps replace production's data; start from a known world.
	sum := strings.TrimSpace(e.appExec(worldScript, version))
	e.mustJob("dev-import", nil, "dev-import")
	e.mustJob("dev-start", nil, "")
	devApp := ""
	deadline := time.Now().Add(4 * time.Minute)
	for time.Now().Before(deadline) {
		devApp = strings.TrimSpace(e.mustDocker("ps", "-q", "--filter", "label=com.docker.compose.project=foundryvtt_dev", "--filter", "label=com.docker.compose.service=app"))
		r, err := (&http.Client{Timeout: 10 * time.Second}).Get(fmt.Sprintf("http://127.0.0.1:%d/api/status", e.devPort))
		if err == nil {
			r.Body.Close()
			if r.StatusCode == 200 && devApp != "" {
				break
			}
		}
		time.Sleep(3 * time.Second)
	}
	if devApp == "" {
		t.Fatal("dev did not start")
	}
	if got := strings.TrimSpace(e.mustDocker("exec", devApp, "md5sum", "/home/foundry/userdata/Data/worlds/e2e/blob.bin")); !strings.HasPrefix(got, sum) {
		t.Errorf("dev import: %q", got)
	}
	e.mustDocker("exec", devApp, "sh", "-c", "echo changed-in-dev > /home/foundry/userdata/Data/worlds/e2e/dev.txt")
	// diff compares IDs and versions: after an import they match.
	if out := e.mustJob("dev-diff", nil, ""); !strings.Contains(out, "same worlds") {
		t.Errorf("dev diff after import:\n%s", out)
	}
	e.mustJob("dev-promote", map[string]string{"worlds": "e2e"}, "dev-promote")
	e.waitRunning(version)
	if got := strings.TrimSpace(e.appExec("cat /home/foundry/userdata/Data/worlds/e2e/dev.txt")); got != "changed-in-dev" {
		t.Errorf("promoted world: %q", got)
	}
	if b, _ := filepath.Glob(filepath.Join(e.home, "backups", "FoundryVTT", "*.before-promote.tar")); len(b) != 1 {
		t.Errorf("before-promote backups: %v", b)
	}
	e.mustJob("dev-stop", nil, "")
	e.ok("config", "set", "DEV_ENABLED=false")
}

// selfUpdateFromMirror upgrades vttctl and /admin with `self-update`.
func (e *env) selfUpdateFromMirror(t *testing.T) {
	mirror := filepath.Join(e.work, "mirror-self-update")
	asset := "vttctl_linux_" + runtime.GOARCH
	build := exec.Command("go", "build", "-o", filepath.Join(mirror, asset), "-ldflags", "-X main.version=v9.9.9", "./cmd/vttctl")
	build.Dir = repoRoot(t)
	build.Env = append(os.Environ(), "CGO_ENABLED=0")
	if out, err := combined(buildTimeout, t.Logf, build); err != nil {
		t.Fatalf("build: %v\n%s", err, out)
	}
	b, _ := os.ReadFile(filepath.Join(mirror, asset))
	sum := sha256.Sum256(b)
	if err := os.WriteFile(filepath.Join(mirror, "checksums.txt"), []byte(hex.EncodeToString(sum[:])+"  "+asset+"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	srv := httptest.NewServer(http.FileServer(http.Dir(mirror)))
	defer srv.Close()
	// A corrupted mirror is refused.
	bad := filepath.Join(e.work, "mirror-bad")
	_ = os.MkdirAll(bad, 0o755)
	_ = os.WriteFile(filepath.Join(bad, asset), []byte("not vttctl"), 0o755)
	_ = os.WriteFile(filepath.Join(bad, "checksums.txt"), []byte(hex.EncodeToString(sum[:])+"  "+asset+"\n"), 0o644)
	badSrv := httptest.NewServer(http.FileServer(http.Dir(bad)))
	defer badSrv.Close()
	run := func(url string, args ...string) (string, error) {
		cmd := exec.Command(e.bin, append([]string{"--home", e.home, "self-update", "--verify", "skip"}, args...)...)
		cmd.Env = append(e.environ(), "VTTCTL_DOWNLOAD_URL="+url)
		out, err := combined(scriptTimeout, t.Logf, cmd)
		return string(out), err
	}
	if out, err := run(badSrv.URL, "--force"); err == nil || !strings.Contains(strings.ToLower(out), "checksum") {
		t.Errorf("corrupted download accepted: %v\n%s", err, out)
	}
	if out, err := run(srv.URL, "--force"); err != nil {
		t.Fatalf("self-update: %v\n%s", err, out)
	}
	if v, _ := os.ReadFile(filepath.Join(e.home, "bin", "vttctl.version")); strings.TrimSpace(string(v)) != "v9.9.9" {
		t.Errorf("bin/vttctl.version: %q", v)
	}
	deadline := time.Now().Add(time.Minute)
	var v any
	for time.Now().Before(deadline) {
		if v = e.admin(http.MethodGet, "/actions", nil).json["version"]; v == "v9.9.9" {
			break
		}
		time.Sleep(time.Second)
	}
	if v != "v9.9.9" {
		t.Errorf("/admin runs vttctl %v after self-update", v)
	}
}

// hostServices checks that service management fails cleanly where the
// host has neither systemd nor OpenRC (the Docker-in-Docker container).
func (e *env) hostServices(t *testing.T) {
	out, err := e.vttctl("", "-y", "service", "install")
	if err == nil {
		t.Errorf("service install succeeded inside Docker-in-Docker:\n%s", out)
	}
	if !strings.Contains(out, "neither systemd nor OpenRC") {
		t.Errorf("service install error:\n%s", out)
	}
	if out, _ := e.vttctl("", "system"); !strings.Contains(strings.ToLower(out), "uptime") {
		t.Errorf("system:\n%s", out)
	}
	if left := strings.TrimSpace(e.mustDocker("ps", "-aq", "--filter", "label=io.vttctl.host")); left != "" {
		t.Errorf("host helper containers left: %s", left)
	}
}

// filesUnderHome checks that logs land in the vttctl home: CLI commands,
// /admin jobs and the agent, and that install.sh left nothing behind.
func (e *env) filesUnderHome(t *testing.T) {
	b, err := os.ReadFile(filepath.Join(e.home, "logs", "vttctl.log"))
	if err != nil {
		t.Fatalf("no vttctl.log under the home: %v", err)
	}
	log := string(b)
	for _, want := range []string{"] [start] * ", "] [troubleshoot] * ", "] [serve] * terminal "} {
		if !strings.Contains(log, want) {
			t.Errorf("vttctl.log lacks %q", want)
		}
	}
	if left, _ := filepath.Glob(filepath.Join(e.home, "downloads", ".vttctl-install.*")); len(left) > 0 {
		t.Errorf("install.sh left %v", left)
	}
}
