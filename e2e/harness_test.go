//go:build e2e

// Package e2e runs the vttctl binary end to end against a throwaway
// Docker-in-Docker daemon, so the host's containers, volumes and networks
// are never touched.
//
//	make e2e                                  # fake releases for every major
//	VTTCTL_E2E_ZIPS=~/foundry-zips make e2e   # real FoundryVTT zips where present
//	go test -tags e2e -run TestDistros ./e2e  # install.sh on every supported distribution
//	make e2e E2E_RUN=TestEndToEnd/admin-web   # one group: each runs after the base install
//	make e2e-bg; make e2e-wait                # detached from the calling session (detach.sh)
//
// Environment:
//
//	VTTCTL_E2E_ZIPS         directory with FoundryVTT[-Node|-Linux]-<version>.zip files
//	VTTCTL_E2E_MAJORS       majors to chain, e.g. "11,12,13" (default: all supported)
//	VTTCTL_E2E_DOCKER_HOST  use this daemon instead of starting Docker-in-Docker
//	VTTCTL_E2E_WORKDIR      work directory (default: a new dir in /var/tmp)
//	VTTCTL_E2E_KEEP=1       keep the daemon and work directory for debugging
//	VTTCTL_E2E_PLAYWRIGHT   directory with node_modules/playwright and browsers/
//	                        (Chromium): also drive /admin in a real browser
//	VTTCTL_E2E_SCREENS      keep the browser's screenshots there (default: work dir)
//	VTTCTL_E2E_DISTROS      images for TestDistros (install.sh + status per distribution)
//	E2E_TIMEOUT             make e2e's go test -timeout (default 45m)
//
// Nothing waits without a limit: every command has a deadline (exec_test.go)
// and long ones log "still running" every minute. Ctrl-C or SIGTERM removes
// this run's Docker-in-Docker daemon and work directory before exiting; a
// run killed with SIGKILL is cleaned up by the next one (main_test.go).
package e2e

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"testing"
	"time"
)

type env struct {
	t          *testing.T
	bin        string
	work       string
	home       string
	dockerHost string
	prodPort   int
	devPort    int
	// httpPort and httpsPort reach ports 80 and 443 of the test daemon,
	// where Traefik listens.
	httpPort  int
	httpsPort int
	adminPW   string
	backupsPW string
	dockerGID string
}

func repoRoot(t *testing.T) string {
	_, file, _, _ := runtime.Caller(0)
	return filepath.Dir(filepath.Dir(file))
}

func freePort(t *testing.T) int {
	t.Helper()
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port
}

func randHex(n int) string {
	b := make([]byte, n)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

// host runs a command against the host's own Docker (only to manage the
// Docker-in-Docker container).
func host(t *testing.T, args ...string) string {
	t.Helper()
	out, err := combined(dockerTimeout, t.Logf, exec.Command("docker", args...))
	if err != nil {
		t.Fatalf("docker %s: %v\n%s", strings.Join(args, " "), err, out)
	}
	return strings.TrimSpace(string(out))
}

func setup(t *testing.T) *env {
	t.Helper()
	e := &env{t: t, prodPort: freePort(t), devPort: freePort(t), httpPort: freePort(t), httpsPort: freePort(t)}
	e.work = os.Getenv("VTTCTL_E2E_WORKDIR")
	if e.work == "" {
		// Not /tmp: docker:dind mounts its own tmpfs there, which would hide
		// the files that bind mounts need.
		dir, err := os.MkdirTemp("/var/tmp", "vttctl-e2e-")
		if err != nil {
			t.Fatal(err)
		}
		e.work = dir
	}
	e.home = filepath.Join(e.work, "home")
	keep := os.Getenv("VTTCTL_E2E_KEEP") == "1"

	e.bin = filepath.Join(e.work, "vttctl")
	build := exec.Command("go", "build", "-o", e.bin, "-ldflags", "-X main.version=e2e", "./cmd/vttctl")
	build.Dir = repoRoot(t)
	build.Env = append(os.Environ(), "CGO_ENABLED=0")
	if out, err := combined(buildTimeout, t.Logf, build); err != nil {
		t.Fatalf("build vttctl: %v\n%s", err, out)
	}

	if dh := os.Getenv("VTTCTL_E2E_DOCKER_HOST"); dh != "" {
		e.dockerHost = dh
	} else {
		name := "vttctl-e2e-dind-" + randHex(3)
		host(t, "run", "-d", "--privileged", "--name", name,
			"--label", pidLabel+"="+strconv.Itoa(os.Getpid()),
			"--label", workLabel+"="+e.work,
			"-e", "DOCKER_TLS_CERTDIR=",
			"-v", e.work+":"+e.work,
			"-p", "127.0.0.1::2375",
			"-p", fmt.Sprintf("127.0.0.1:%d:%d", e.prodPort, e.prodPort),
			"-p", fmt.Sprintf("127.0.0.1:%d:%d", e.devPort, e.devPort),
			"-p", fmt.Sprintf("127.0.0.1:%d:80", e.httpPort),
			"-p", fmt.Sprintf("127.0.0.1:%d:443", e.httpsPort),
			"docker:dind", "--host=tcp://0.0.0.0:2375", "--host=unix:///var/run/docker.sock")
		t.Cleanup(func() {
			if keep {
				t.Logf("kept daemon %s and %s", name, e.work)
				return
			}
			_, _ = combined(dockerTimeout, nil, exec.Command("docker", "rm", "-f", "-v", name))
		})
		addr := host(t, "port", name, "2375/tcp")
		e.dockerHost = "tcp://" + strings.Split(addr, "\n")[0]
		e.waitDocker()
		// The agent runs as this user inside the daemon: give it the
		// socket's group there.
		e.dockerGID = host(t, "exec", name, "stat", "-c", "%g", "/var/run/docker.sock")
	}
	t.Cleanup(func() {
		if !keep {
			_ = os.RemoveAll(e.work)
		}
	})
	return e
}

func (e *env) waitDocker() {
	deadline := time.Now().Add(90 * time.Second)
	for time.Now().Before(deadline) {
		if _, err := e.docker("info"); err == nil {
			return
		}
		time.Sleep(time.Second)
	}
	e.t.Fatal("Docker-in-Docker did not start")
}

func (e *env) environ() []string {
	env := append(os.Environ(), "DOCKER_HOST="+e.dockerHost)
	if e.dockerGID != "" {
		env = append(env, "VTTCTL_DOCKER_GID="+e.dockerGID)
	}
	return env
}

// docker runs the docker CLI against the test daemon.
func (e *env) docker(args ...string) (string, error) {
	cmd := exec.Command("docker", args...)
	cmd.Env = e.environ()
	out, err := combined(dockerTimeout, e.t.Logf, cmd)
	return string(out), err
}

func (e *env) mustDocker(args ...string) string {
	e.t.Helper()
	out, err := e.docker(args...)
	if err != nil {
		e.t.Fatalf("docker %s: %v\n%s", strings.Join(args, " "), err, out)
	}
	return out
}

// vttctl runs the binary under test and returns its combined output.
func (e *env) vttctl(stdin string, args ...string) (string, error) {
	cmd := exec.Command(e.bin, append([]string{"--home", e.home}, args...)...)
	cmd.Env = e.environ()
	cmd.Stdin = strings.NewReader(stdin)
	out, err := combined(vttctlTimeout, e.t.Logf, cmd)
	return string(out), err
}

func (e *env) ok(args ...string) string {
	e.t.Helper()
	out, err := e.vttctl("", args...)
	if err != nil {
		e.t.Fatalf("vttctl %s: %v\n%s", strings.Join(args, " "), err, out)
	}
	return out
}

func (e *env) url(path string) string {
	return fmt.Sprintf("http://127.0.0.1:%d%s", e.prodPort, path)
}

type statusJSON struct {
	Running string `json:"running"`
	HTTP    int    `json:"http"`
	Version string `json:"version"`
}

// waitRunning waits until FoundryVTT answers /api/status with version.
func (e *env) waitRunning(version string) {
	e.t.Helper()
	deadline := time.Now().Add(4 * time.Minute)
	var last string
	for time.Now().Before(deadline) {
		out, _ := e.vttctl("", "status", "--json")
		last = out
		var s statusJSON
		if json.Unmarshal([]byte(strings.TrimSpace(lastLine(out))), &s) == nil && s.HTTP == 200 && s.Version == version {
			return
		}
		time.Sleep(3 * time.Second)
	}
	logs, _ := e.vttctl("", "logs", "--tail", "80")
	e.t.Fatalf("FoundryVTT %s did not come up; last status %s\n%s", version, last, logs)
}

func lastLine(s string) string {
	lines := strings.Split(strings.TrimSpace(s), "\n")
	return lines[len(lines)-1]
}

// appExec runs a shell command in the FoundryVTT container as its user.
// appExec runs a shell script in the app container; args become $1, $2...
// (this is test code driving a throwaway container, not vttctl).
func (e *env) appExec(script string, args ...string) string {
	e.t.Helper()
	id := strings.TrimSpace(e.mustDocker("ps", "-q", "--filter", "label=com.docker.compose.project=foundryvtt_prod", "--filter", "label=com.docker.compose.service=app"))
	if id == "" {
		e.t.Fatal("app container not running")
	}
	return e.mustDocker(append([]string{"exec", id, "sh", "-c", script, "sh"}, args...)...)
}

type httpResult struct {
	code   int
	body   []byte
	json   map[string]any
	header http.Header
}

func (e *env) request(method, path, user, pw string, body io.Reader, headers map[string]string) httpResult {
	e.t.Helper()
	req, err := http.NewRequest(method, e.url(path), body)
	if err != nil {
		e.t.Fatal(err)
	}
	if user != "" {
		req.SetBasicAuth(user, pw)
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	client := &http.Client{Timeout: 5 * time.Minute, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Do(req)
	if err != nil {
		return httpResult{code: 0, body: []byte(err.Error())}
	}
	defer resp.Body.Close()
	b, _ := io.ReadAll(resp.Body)
	r := httpResult{code: resp.StatusCode, body: b, header: resp.Header}
	_ = json.Unmarshal(b, &r.json)
	return r
}

// admin calls the /admin API with the admin login and CSRF header.
func (e *env) admin(method, path string, body any) httpResult {
	e.t.Helper()
	var rd io.Reader
	h := map[string]string{"X-Requested-With": "vttctl"}
	switch b := body.(type) {
	case nil:
	case []byte:
		rd = bytes.NewReader(b)
	default:
		j, _ := json.Marshal(b)
		rd = bytes.NewReader(j)
		h["Content-Type"] = "application/json"
	}
	return e.request(method, "/admin/api"+path, "admin", e.adminPW, rd, h)
}

// job starts an admin job and waits for it, tolerating the agent being
// away while nginx or the agent restart.
func (e *env) job(action string, params map[string]string, confirm string) (state, log string) {
	e.t.Helper()
	_, state, log = e.jobID(action, params, confirm)
	return state, log
}

// jobID is job, also returning the job ID.
func (e *env) jobID(action string, params map[string]string, confirm string) (id, state, log string) {
	e.t.Helper()
	r := e.admin(http.MethodPost, "/jobs", map[string]any{"action": action, "params": params, "confirm": confirm})
	if r.code != http.StatusAccepted {
		e.t.Fatalf("start %s: %d %s", action, r.code, r.body)
	}
	id = r.json["job"].(map[string]any)["id"].(string)
	start := time.Now()
	next := start.Add(heartbeat)
	last := ""
	for time.Since(start) < vttctlTimeout {
		time.Sleep(2 * time.Second)
		d := e.admin(http.MethodGet, "/jobs/"+id, nil)
		if d.code != 200 {
			continue // agent restarting
		}
		job := d.json["job"].(map[string]any)
		last = fmt.Sprint(d.json["log"])
		if job["state"] != "running" {
			return id, job["state"].(string), last
		}
		if time.Now().After(next) {
			e.t.Logf("job %s (%s) still running (%s): %s", id, action, time.Since(start).Round(time.Second), lastLine(last))
			next = next.Add(heartbeat)
		}
	}
	e.t.Fatalf("job %s (%s) did not finish in %s; log:\n%s", id, action, vttctlTimeout, last)
	return id, "", ""
}

func (e *env) mustJob(action string, params map[string]string, confirm string) string {
	e.t.Helper()
	state, log := e.job(action, params, confirm)
	if state != "done" {
		e.t.Fatalf("job %s: %s\n%s", action, state, log)
	}
	return log
}
