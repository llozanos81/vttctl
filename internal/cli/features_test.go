package cli

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/execx"
	"github.com/llozanos81/vttctl/internal/troubleshoot"
)

func readFile(t *testing.T, path string) string {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

func TestCloudflareMode(t *testing.T) {
	h := newHarness(t)
	stubNetwork(t, false, nil)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	if err := h.run("--yes", "traefik", "setup", "--mode", "cloudflare", "--hostname", "vtt", "--domain", "example.com", "--port", "80", "--no-restart"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	env := readFile(t, filepath.Join(h.home, ".env"))
	for _, want := range []string{"CLOUDFLARE_ONLY=true", "TRAEFIK=off", "SSL_ENABLED=true", "PUBLIC_PROD_PORT=443", "NGINX_PROD_PORT=80"} {
		if !strings.Contains(env, want) {
			t.Errorf(".env misses %q:\n%s", want, env)
		}
	}
	if err := h.run("start"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	httpRules := readFile(t, filepath.Join(h.home, "docker", "nginx", "vttctl", "sources-http.conf"))
	serverRules := readFile(t, filepath.Join(h.home, "docker", "nginx", "vttctl", "sources-server.conf"))
	if !strings.Contains(httpRules, "default 0;") || !strings.Contains(httpRules, "173.245.48.0/20 1;") {
		t.Errorf("geo:\n%s", httpRules)
	}
	if !strings.Contains(serverRules, "real_ip_header CF-Connecting-IP;") {
		t.Errorf("server rules:\n%s", serverRules)
	}
	up := h.mustFind(t, h.prodCompose()+" up -d --remove-orphans")
	if got := envValue(up.Cmd.Env, "TRUSTED_PROXIES"); !strings.Contains(got, "173.245.48.0/20") {
		t.Errorf("TRUSTED_PROXIES=%q", got)
	}
	if got := envValue(up.Cmd.Env, "NGINX_PROD_PUBLISH"); got != "80" {
		t.Errorf("NGINX_PROD_PUBLISH=%q", got)
	}

	// A custom list, then Cloudflare's, both applied to the running stack.
	h.fake.On("docker compose -p foundryvtt_prod", execx.Response{})
	h.fake.On("docker ps --filter label=com.docker.compose.project=foundryvtt_prod --filter label=com.docker.compose.service=web", execx.Response{Stdout: "web1\n"})
	if err := h.run("cloudflare", "set", "198.51.100.0/24"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if s := readFile(t, filepath.Join(h.home, "docker", "nginx", "vttctl", "sources-http.conf")); !strings.Contains(s, "198.51.100.0/24 1;") || strings.Contains(s, "173.245.48.0/20") {
		t.Errorf("custom list not applied:\n%s", s)
	}
	if err := h.run("cloudflare", "set", "0.0.0.0/0"); err == nil {
		t.Error("accepted 0.0.0.0/0")
	}
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"success":true,"result":{"ipv4_cidrs":["203.0.113.0/24"],"ipv6_cidrs":[]}}`))
	}))
	defer api.Close()
	h.app.CloudflareURL = api.URL
	if err := h.run("cloudflare", "update"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if s := readFile(t, filepath.Join(h.home, "cloudflare", "ips.txt")); !strings.Contains(s, "# vttctl: cloudflare ") || !strings.Contains(s, "203.0.113.0/24") {
		t.Errorf("ips.txt:\n%s", s)
	}
	out := h.stdout.Len()
	if err := h.run("cloudflare"); err != nil {
		t.Fatal(err)
	}
	if s := h.stdout.String()[out:]; !strings.Contains(s, "on, checked by nginx") || !strings.Contains(s, "203.0.113.0/24") {
		t.Errorf("status:\n%s", s)
	}

	// Turning HTTPS off goes back to plain HTTP for everyone.
	if err := h.run("--yes", "traefik", "setup", "--mode", "off", "--no-restart"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	env = readFile(t, filepath.Join(h.home, ".env"))
	for _, want := range []string{"CLOUDFLARE_ONLY=false", "SSL_ENABLED=false", "PUBLIC_PROD_PORT=80"} {
		if !strings.Contains(env, want) {
			t.Errorf(".env misses %q:\n%s", want, env)
		}
	}
}

func TestCloudflareNeedsOwnProxy(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\nCLOUDFLARE_ONLY=true\n")
	if err := h.run("start"); err == nil || !strings.Contains(err.Error(), "CLOUDFLARE_ONLY needs TRAEFIK=off or managed") {
		t.Fatalf("got %v", err)
	}
}

// releaseServer serves a fake vttctl release: a shell script that prints
// its version.
func releaseServer(t *testing.T, version string) *httptest.Server {
	t.Helper()
	asset := "vttctl_linux_" + runtime.GOARCH
	bin := []byte("#!/bin/sh\nif [ \"$1\" = version ]; then echo \"vttctl " + version + " (linux)\"; else echo \"ran $*\"; fi\n")
	sum := sha256.Sum256(bin)
	sums := hex.EncodeToString(sum[:]) + "  " + asset + "\n"
	mux := http.NewServeMux()
	mux.HandleFunc("/latest", func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"tag_name":"` + version + `"}`))
	})
	mux.HandleFunc("/dl/"+asset, func(w http.ResponseWriter, _ *http.Request) { _, _ = w.Write(bin) })
	mux.HandleFunc("/dl/checksums.txt", func(w http.ResponseWriter, _ *http.Request) { _, _ = w.Write([]byte(sums)) })
	mux.HandleFunc("/bad/"+asset, func(w http.ResponseWriter, _ *http.Request) { _, _ = w.Write(append(bin, '#')) })
	mux.HandleFunc("/bad/checksums.txt", func(w http.ResponseWriter, _ *http.Request) { _, _ = w.Write([]byte(sums)) })
	srv := httptest.NewServer(mux)
	t.Cleanup(srv.Close)
	return srv
}

func TestSelfUpdate(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.app.Version = "v1.0.0"
	h.app.Runner = execx.OS{}
	srv := releaseServer(t, "v1.2.0")
	h.app.ReleaseAPI = srv.URL + "/latest"

	out := h.stdout.Len()
	if err := h.run("self-update", "--check"); err != nil {
		t.Fatal(err)
	}
	if s := h.stdout.String()[out:]; !strings.Contains(s, "Latest:    v1.2.0") || !strings.Contains(s, "newer vttctl is available") {
		t.Errorf("check:\n%s", s)
	}

	h.app.ReleaseBase = srv.URL + "/bad"
	if err := h.run("self-update", "--verify", "skip"); err == nil || !strings.Contains(err.Error(), "checksum mismatch") {
		t.Fatalf("installed a corrupt binary: %v", err)
	}
	bin := filepath.Join(h.home, "bin", "vttctl")
	if _, err := os.Stat(bin); err == nil {
		t.Fatal("corrupt binary left in place")
	}

	// The running copy is replaced too.
	self := filepath.Join(t.TempDir(), "vttctl")
	if err := os.WriteFile(self, []byte("old"), 0o755); err != nil {
		t.Fatal(err)
	}
	h.app.Executable = func() (string, error) { return self, nil }
	h.app.ReleaseBase = srv.URL + "/dl"
	if err := h.run("self-update", "--verify", "skip"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if got := readFile(t, filepath.Join(h.home, "bin", "vttctl.version")); got != "v1.2.0\n" {
		t.Errorf("version file %q", got)
	}
	if got := readFile(t, self); !strings.Contains(got, "vttctl v1.2.0") {
		t.Errorf("running copy not updated: %q", got)
	}
	if !strings.Contains(h.stdout.String(), "ran --home "+h.home+" refresh") {
		t.Errorf("refresh not run with the new binary:\n%s", h.stdout)
	}

	// An older vttctl never replaces the newer home binary.
	h.app.Version = "v1.1.0"
	h.app.Runner = execx.NewFake()
	h.app.Executable = func() (string, error) { return self, nil }
	if err := h.app.installAgentBinary(); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(readFile(t, bin), "v1.2.0") {
		t.Error("downgraded ~/.vttctl/bin/vttctl")
	}
}

func TestDelegateToNewerHomeBinary(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.app.Version = "v1.0.0"
	bin := filepath.Join(h.home, "bin", "vttctl")
	if err := os.MkdirAll(filepath.Dir(bin), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(bin, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(h.home, "bin", "vttctl.version"), []byte("v1.3.0\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	self := filepath.Join(t.TempDir(), "vttctl")
	if err := os.WriteFile(self, []byte("x"), 0o755); err != nil {
		t.Fatal(err)
	}
	h.app.Executable = func() (string, error) { return self, nil }
	h.app.Args = []string{"--home", h.home, "info"}
	var gotArgv []string
	var gotEnv []string
	h.app.Exec = func(argv0 string, argv, env []string) error {
		gotArgv, gotEnv = append([]string{argv0}, argv...), env
		return errors.New("exec stub")
	}
	t.Setenv(envNoDelegate, "")
	if err := h.run("info"); err == nil || !strings.Contains(err.Error(), "exec stub") {
		t.Fatalf("did not delegate: %v", err)
	}
	if gotArgv[0] != bin || strings.Join(gotArgv[2:], " ") != "--home "+h.home+" info" {
		t.Errorf("argv %q", gotArgv)
	}
	if !strings.Contains(strings.Join(gotEnv, "\n"), envPathBinary+"="+self) {
		t.Error("the PATH copy is not passed on")
	}
	// Not with the same or an older version.
	h.app.Version = "v1.3.0"
	gotArgv = nil
	_ = h.run("version")
	if gotArgv != nil {
		t.Error("delegated to the same version")
	}
}

func TestServiceInstall(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.fake.On("docker run --rm --privileged --pid=host --network=none --label io.vttctl.host=1 "+busybox()+" nsenter -t 1 -m -u -i -n -p -- test -x /sbin/openrc-run", execx.Response{Err: errors.New("exit 1")})
	if err := h.run("--yes", "service", "install", "--auto-update"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	host := "docker run --rm --privileged --pid=host --network=none --label io.vttctl.host=1 " + busybox() + " nsenter -t 1 -m -u -i -n -p -- "
	h.mustFind(t, host+"install -D -m 0644 "+filepath.Join(h.home, "systemd", "vttctl.service")+" /etc/systemd/system/vttctl.service")
	h.mustFind(t, host+"systemctl daemon-reload")
	h.mustFind(t, host+"systemctl enable --now vttctl-cloudflare.timer vttctl-update.timer")
	h.mustFind(t, host+"systemctl enable vttctl.service")
	unit := readFile(t, filepath.Join(h.home, "systemd", "vttctl.service"))
	for _, want := range []string{"ExecStart=" + filepath.Join(h.home, "bin", "vttctl") + " --home " + h.home + " --yes start", "Requires=docker.service", "ExecStop="} {
		if !strings.Contains(unit, want) {
			t.Errorf("unit misses %q:\n%s", want, unit)
		}
	}

	// OpenRC (Alpine): an init script run through su as this user.
	h2 := newHarness(t)
	h2.writeEnv(t, "DEFAULT_VER=13.346\n")
	h2.fake.On(host+"test -d /run/systemd/system", execx.Response{Err: errors.New("exit 1")})
	h2.fake.On(host+"cat /etc/passwd", execx.Response{Stdout: "root:x:0:0::/root:/bin/sh\ngm:x:" + strconv.Itoa(os.Getuid()) + ":1000::/home/gm:/bin/sh\n"})
	if os.Getuid() == 0 {
		h2.fake.On(host+"cat /etc/passwd", execx.Response{Stdout: "gm:x:0:0::/root:/bin/sh\n"})
	}
	if err := h2.run("--yes", "service", "install"); err != nil {
		t.Fatalf("%v\n%s", err, h2.stderr)
	}
	h2.mustFind(t, host+"install -D -m 0755 "+filepath.Join(h2.home, "systemd", "vttctl")+" /etc/init.d/vttctl")
	h2.mustFind(t, host+"rc-update add vttctl default")
	script := readFile(t, filepath.Join(h2.home, "systemd", "vttctl"))
	if !strings.HasPrefix(script, "#!/sbin/openrc-run") || !strings.Contains(script, "need docker") || !strings.Contains(script, " gm\n") {
		t.Errorf("init script:\n%s", script)
	}
}

func busybox() string { return docker.BusyboxImage }

func TestSystemReboot(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	host := "docker run --rm --privileged --pid=host --network=none --label io.vttctl.host=1 " + busybox() + " nsenter -t 1 -m -u -i -n -p -- "
	h.fake.On(host+"cat /proc/sys/kernel/hostname", execx.Response{Stdout: "vtt-server\n"})
	if err := h.run("system", "reboot"); err == nil {
		t.Fatal("rebooted without confirmation")
	}
	if _, ok := h.fake.Find(host + "systemctl reboot"); ok {
		t.Fatal("rebooted without confirmation")
	}
	if err := h.run("--yes", "system", "reboot"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	h.mustFind(t, host+"systemctl reboot")
}

func TestDevImportAndPromote(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\nDEV_VER=14.360\n")
	// dev import refuses a dev older than production.
	h2 := newHarness(t)
	h2.writeEnv(t, "DEFAULT_VER=14.360\nDEV_VER=13.346\n")
	if err := h2.run("--yes", "dev", "import"); err == nil || !strings.Contains(err.Error(), "older than production") {
		t.Fatalf("got %v", err)
	}

	if err := h.run("--yes", "dev", "import", "--world", "w1", "--packages"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	bb := "docker run --rm -v foundryvtt_UserData:/from:ro -v foundryvtt_dev_UserData:/to " + busybox() + " "
	h.mustFind(t, bb+"cp -a /from/Data/worlds/w1 /to/Data/worlds/w1")
	h.mustFind(t, bb+"cp -a /from/Data/modules/. /to/Data/modules/")
	if err := h.run("--yes", "dev", "import", "--world", "../etc"); err == nil {
		t.Error("accepted a path as world ID")
	}

	// Promote: production moves to dev's newer version.
	h.fake.Calls = nil
	if err := h.run("--yes", "dev", "promote", "--no-backup"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	back := "docker run --rm -v foundryvtt_dev_UserData:/from:ro -v foundryvtt_UserData:/to " + busybox() + " "
	h.mustFind(t, back+"find /to -mindepth 1 -maxdepth 1 -exec rm -rf {} +")
	h.mustFind(t, back+"cp -a /from/. /to/")
	if env := readFile(t, filepath.Join(h.home, ".env")); !strings.Contains(env, "DEFAULT_VER=14.360") {
		t.Errorf("production not moved to dev's version:\n%s", env)
	}
	up := h.mustFind(t, h.prodCompose()+" up -d --remove-orphans")
	if got := envValue(up.Cmd.Env, "TAG"); got != "14.360" {
		t.Errorf("TAG=%q", got)
	}
	if got := envValue(up.Cmd.Env, "DEV_TAG"); got != "14.360" {
		t.Errorf("DEV_TAG=%q", got)
	}
}

func TestTroubleshootCommand(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\nHOSTNAME=vtt\nDOMAIN=example.com\n")
	status := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"active":true,"version":"13.346","world":"w1"}`))
	}))
	defer status.Close()
	h.app.StatusURL = status.URL + "/api/status"
	h.fake.On("docker ps -a --filter label=com.docker.compose.project=foundryvtt_prod --format", execx.Response{Stdout: "a1|app|running|Up 2 hours\nw1|web|running|Up 2 hours\nu1|auth|running|Up 2 hours\n"})
	h.fake.On("docker exec", execx.Response{Stdout: `{"active":true,"version":"13.346","world":"w1"}`})
	h.fake.On("docker ps --filter label=com.docker.compose.project=foundryvtt_prod --filter label=com.docker.compose.service=web", execx.Response{Stdout: "w1\n"})
	stubNetwork(t, false, []string{"127.0.0.1"})
	_, port, _ := net.SplitHostPort(strings.TrimPrefix(status.URL, "http://"))
	old := dialer
	dialer = func(ctx context.Context, network, _ string) (net.Conn, error) {
		var d net.Dialer
		return d.DialContext(ctx, network, "127.0.0.1:"+port)
	}
	defer func() { dialer = old }()
	h.app.DoHURL = "http://127.0.0.1:1/dns"
	h.app.HTTP = &http.Client{Transport: rewrite{to: strings.TrimPrefix(status.URL, "http://")}}
	h.app.Screenshot = func(_ context.Context, _, path string) error { return os.WriteFile(path, []byte("png"), 0o644) }
	if err := h.run("troubleshoot", "--screenshot"); err != nil {
		t.Fatalf("%v\n%s\n%s", err, h.stdout, h.stderr)
	}
	out := h.stdout.String()
	for _, want := range []string{"[OK  ] Containers", "[OK  ] FoundryVTT inside Docker", "[OK  ] HTTP answer at http://vtt.example.com:30000", "Players can reach FoundryVTT"} {
		if !strings.Contains(out, want) {
			t.Errorf("missing %q in\n%s", want, out)
		}
	}
	rep := readFile(t, filepath.Join(h.home, "troubleshoot", "report.json"))
	if !strings.Contains(rep, `"screenshot": "screenshot.png"`) || !strings.Contains(rep, `"ok": true`) {
		t.Errorf("report:\n%s", rep)
	}
	_ = troubleshoot.OK
}

// rewrite sends every request to one test server.
type rewrite struct{ to string }

func (r rewrite) RoundTrip(req *http.Request) (*http.Response, error) {
	req = req.Clone(req.Context())
	req.URL.Scheme, req.URL.Host = "http", r.to
	return http.DefaultTransport.RoundTrip(req)
}

func TestCommandsLogUnderHome(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.351\n")
	if err := h.run("dev", "version", "13.351"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	got, err := os.ReadFile(filepath.Join(h.home, "logs", "vttctl.log"))
	if err != nil {
		t.Fatalf("no log under the home: %v", err)
	}
	if !strings.Contains(string(got), "] [dev version] * The development instance runs FoundryVTT 13.351.") {
		t.Errorf("log lines lack the command tag:\n%s", got)
	}
}

// The dashboard is polled every 10 seconds: its cost must not grow with
// the number of backups.
func TestOverviewDockerCallsDoNotGrowWithBackups(t *testing.T) {
	calls := func(backups int) (total, images int) {
		h := newHarness(t)
		h.writeEnv(t, "DEFAULT_VER=13.351\n")
		dir := filepath.Join(h.home, "backups", "FoundryVTT")
		_ = os.MkdirAll(dir, 0o755)
		compat, err := os.ReadFile(filepath.Join("..", "..", "assets", "home", "FoundryVTT", "foundryvtt.json"))
		if err != nil {
			t.Fatal(err)
		}
		_ = os.MkdirAll(filepath.Join(h.home, "FoundryVTT"), 0o755)
		_ = os.WriteFile(filepath.Join(h.home, "FoundryVTT", "foundryvtt.json"), compat, 0o644)
		for i := 0; i < backups; i++ {
			_ = os.WriteFile(filepath.Join(dir, fmt.Sprintf("foundry_userdata_13.351-202612%02d.tar", i+1)), []byte("x"), 0o644)
		}
		if err := h.run("version"); err != nil { // loads paths and config
			t.Fatal(err)
		}
		before := len(h.fake.Calls)
		if _, err := h.app.overview(context.Background()); err != nil {
			t.Fatal(err)
		}
		for _, c := range h.fake.Commands()[before:] {
			if strings.HasPrefix(c, "docker ") {
				total++
			}
			if strings.HasPrefix(c, "docker image ls") {
				images++
			}
		}
		return total, images
	}
	one, img1 := calls(1)
	many, imgN := calls(12)
	if many != one || imgN != 1 || img1 != 1 {
		t.Errorf("docker calls: %d with 1 backup, %d with 12; docker images: %d and %d", one, many, img1, imgN)
	}
	if one > 8 {
		t.Errorf("overview runs %d docker commands", one)
	}
}

// A server that accepts the connection but never answers must not hang
// a download or a release lookup forever.
func TestNewAppHTTPClientHasHeaderTimeout(t *testing.T) {
	tr, ok := NewApp("test").HTTP.Transport.(*http.Transport)
	if !ok || tr.ResponseHeaderTimeout <= 0 || tr.ResponseHeaderTimeout > 2*time.Minute {
		t.Fatalf("transport = %#v", NewApp("test").HTTP.Transport)
	}
	if tr.Proxy == nil {
		t.Error("the proxy settings (HTTPS_PROXY) must still apply")
	}
}

// slowRunner makes every docker command take d, like the real CLI.
type slowRunner struct {
	execx.Runner
	d time.Duration
}

func (s slowRunner) Run(ctx context.Context, c execx.Cmd) error {
	time.Sleep(s.d)
	return s.Runner.Run(ctx, c)
}

func (s slowRunner) Output(ctx context.Context, c execx.Cmd) ([]byte, error) {
	time.Sleep(s.d)
	return s.Runner.Output(ctx, c)
}

// The dashboard refreshes every 10 seconds: its independent Docker
// queries must run together, not one after another.
func TestOverviewQueriesRunConcurrently(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.351\n")
	const d = 100 * time.Millisecond
	h.app.Runner = slowRunner{Runner: h.fake, d: d}
	if err := h.run("version"); err != nil {
		t.Fatal(err)
	}
	before := len(h.fake.Calls)
	start := time.Now()
	if _, err := h.app.overview(context.Background()); err != nil {
		t.Fatal(err)
	}
	elapsed := time.Since(start)
	n := 0
	for _, c := range h.fake.Commands()[before:] {
		if strings.HasPrefix(c, "docker ") {
			n++
		}
	}
	// Sequential would take n*d; allow two rounds (traefik detection is
	// ps then inspect) plus slack.
	if n < 3 || elapsed > 3*d+150*time.Millisecond {
		t.Errorf("%d docker commands took %s (sequential: %s)", n, elapsed, time.Duration(n)*d)
	}
}
