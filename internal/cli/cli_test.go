package cli

import (
	"archive/tar"
	"archive/zip"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/llozanos81/vttctl/internal/agent"
	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/execx"
	"github.com/llozanos81/vttctl/internal/prompt"
)

type harness struct {
	app    *App
	fake   *execx.Fake
	home   string
	stdout *bytes.Buffer
	stderr *bytes.Buffer
}

func newHarness(t *testing.T) *harness {
	t.Helper()
	h := &harness{fake: execx.NewFake(), home: filepath.Join(t.TempDir(), ".vttctl"), stdout: &bytes.Buffer{}, stderr: &bytes.Buffer{}}
	h.app = &App{
		Runner: h.fake, HTTP: http.DefaultClient, Stdin: strings.NewReader(""),
		Stdout: h.stdout, Stderr: h.stderr, Version: "1.0.0-test",
		Now:       func() time.Time { return time.Date(2026, 1, 2, 3, 4, 5, 0, time.UTC) },
		StatusURL: "http://127.0.0.1:1/api/status", // unreachable unless a test overrides it
		// Never reach GitHub, Cloudflare or public DNS from unit tests.
		ReleaseAPI: "http://127.0.0.1:1/latest", ReleaseBase: "http://127.0.0.1:1/dl",
		CloudflareURL: "http://127.0.0.1:1/ips", DoHURL: "http://127.0.0.1:1/dns",
	}
	return h
}

func (h *harness) run(args ...string) error {
	root := NewRootCmd(h.app)
	root.SetArgs(append([]string{"--home", h.home}, args...))
	defer h.app.Close()
	return root.ExecuteContext(context.Background())
}

func (h *harness) writeEnv(t *testing.T, content string) {
	t.Helper()
	os.MkdirAll(h.home, 0o755)
	if err := os.WriteFile(filepath.Join(h.home, ".env"), []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func (h *harness) mustFind(t *testing.T, prefix string) execx.Call {
	t.Helper()
	c, ok := h.fake.Find(prefix)
	if !ok {
		t.Fatalf("command %q not run; ran:\n%s", prefix, strings.Join(h.fake.Commands(), "\n"))
	}
	return c
}

// prodCompose is the docker compose prefix for the production project
// once `start` has written the Traefik override.
func (h *harness) prodCompose() string {
	return "docker compose -p foundryvtt_prod -f " + filepath.Join(h.home, "docker", "docker-compose.yml") +
		" -f " + filepath.Join(h.home, "docker", "docker-compose.traefik.yml")
}

func envValue(env []string, key string) string {
	for _, kv := range env {
		if v, ok := strings.CutPrefix(kv, key+"="); ok {
			return v
		}
	}
	return ""
}

func TestValidateFreshHost(t *testing.T) {
	h := newHarness(t)
	h.fake.On("docker volume inspect", execx.Response{Err: errors.New("no such volume")})
	h.fake.On("docker network inspect", execx.Response{Err: errors.New("no such network")})
	h.fake.On("docker version", execx.Response{Stdout: "29.4.2\n"})
	h.fake.On("docker compose version", execx.Response{Stdout: "5.1.3\n"})
	if err := h.run("validate"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	for _, f := range []string{".env", "docker/docker-compose.yml", "docker/nginx/auth/backups.htpasswd", "FoundryVTT/docker-entrypoint.sh", "backups/FoundryVTT/native", "backups/FoundryVTT/index.html", "downloads"} {
		if _, err := os.Stat(filepath.Join(h.home, f)); err != nil {
			t.Error(err)
		}
	}
	h.mustFind(t, "docker volume create foundryvtt_UserData")
	h.mustFind(t, "docker network create frontend")
	// Not a terminal: the first password goes to a private file, not the log.
	assertPasswordFile(t, filepath.Join(h.home, "secrets", "backups-password.txt"), filepath.Join(h.home, "docker", "nginx", "auth", "backups.htpasswd"), h.stderr.String())
}

// assertPasswordFile checks a generated password saved to a private file
// matches the login, is private, and never appears in the log.
func assertPasswordFile(t *testing.T, file, htpasswd, log string) {
	t.Helper()
	info, err := os.Stat(file)
	if err != nil {
		t.Fatalf("password file: %v\n%s", err, log)
	}
	if info.Mode().Perm() != 0o600 {
		t.Errorf("%s mode %v, want 0600", file, info.Mode().Perm())
	}
	pw, _ := os.ReadFile(file)
	p := strings.TrimSpace(string(pw))
	if len(p) != 20 || strings.Contains(log, p) {
		t.Errorf("password %q missing or logged:\n%s", p, log)
	}
	line, _ := os.ReadFile(htpasswd)
	user, hash, _ := strings.Cut(strings.TrimSpace(string(line)), ":")
	salt := strings.SplitN(hash, "$", 4)[2]
	if user != "admin" || backup.SHA512Crypt(p, salt) != hash {
		t.Errorf("password file does not match %s", htpasswd)
	}
	if hi, err := os.Stat(htpasswd); err != nil || hi.Mode().Perm() != 0o600 {
		t.Errorf("%s must be private: %v", htpasswd, err)
	}
}

func TestValidateReportsMissingDocker(t *testing.T) {
	h := newHarness(t)
	h.fake.Missing["docker"] = true
	if err := h.run("validate"); err == nil || !strings.Contains(h.stderr.String(), "docs.docker.com") {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
}

func TestCommandsRequireEnv(t *testing.T) {
	h := newHarness(t)
	err := h.run("start")
	if err == nil || !strings.Contains(err.Error(), "vttctl validate") {
		t.Fatalf("got %v", err)
	}
	if len(h.fake.Calls) != 0 {
		t.Errorf("docker called: %v", h.fake.Commands())
	}
}

func TestStart(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\nHOSTNAME=vtt\nDOMAIN=example.com\nPUBLIC_PROD_PORT=443\nSSL_ENABLED=true\nFOUNDRY_UID=3100\n")
	if err := h.run("start"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	compose := filepath.Join(h.home, "docker", "docker-compose.yml")
	c := h.mustFind(t, "docker compose -p foundryvtt_prod -f "+compose+" -f "+filepath.Join(h.home, "docker", "docker-compose.traefik.yml")+" up -d --remove-orphans")
	vars, _ := base64.StdEncoding.DecodeString(envValue(c.Cmd.Env, "VARS"))
	if string(vars) != "FQDN=vtt.example.com\nPROXY_PORT=443\nUPNP=false\nPROXY_SSL=true\n" {
		t.Errorf("VARS=%q", vars)
	}
	if envValue(c.Cmd.Env, "TAG") != "13.346" || envValue(c.Cmd.Env, "FOUNDRY_UID") != "3100" {
		t.Errorf("env %v", c.Cmd.Env)
	}
	if _, ok := h.fake.Find("docker compose -p foundryvtt_dev"); ok {
		t.Error("dev started without DEV_ENABLED")
	}
	if !strings.Contains(h.stderr.String(), "https://vtt.example.com") {
		t.Errorf("URL not printed:\n%s", h.stderr)
	}
}

func TestStartNeedsImage(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.fake.On("docker image inspect", execx.Response{Err: errors.New("no such image")})
	if err := h.run("start"); err == nil || !strings.Contains(err.Error(), "vttctl build 13.346") {
		t.Fatalf("got %v", err)
	}
}

func TestBuildRendersAndSetsDefault(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "TIMEZONE=America/Mexico_City\n")
	os.MkdirAll(filepath.Join(h.home, "FoundryVTT", "13.346"), 0o755)
	os.MkdirAll(filepath.Join(h.home, "FoundryVTT", "8.100"), 0o755) // unsupported major: ignored
	h.fake.On("docker image inspect", execx.Response{Err: errors.New("no such image")})
	if err := h.run("build", "13.346"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	ctx := filepath.Join(h.home, "FoundryVTT")
	want := "docker build --build-arg BUILD_VER=13.346 --build-arg FOUNDRY_GID=3000 --build-arg FOUNDRY_UID=3000 --build-arg TIMEZONE=America/Mexico_City -f " +
		filepath.Join(ctx, "Dockerfile") + " -t foundryvtt:13.346 " + ctx
	h.mustFind(t, want)
	df, _ := os.ReadFile(filepath.Join(ctx, "Dockerfile"))
	if !strings.Contains(string(df), "FROM alpine:3.22") {
		t.Errorf("Dockerfile:\n%s", df)
	}
	ignore, _ := os.ReadFile(filepath.Join(ctx, ".dockerignore"))
	if !strings.Contains(string(ignore), "!13.346") {
		t.Errorf(".dockerignore: %s", ignore)
	}
	env, _ := os.ReadFile(filepath.Join(h.home, ".env"))
	if !strings.Contains(string(env), "DEFAULT_VER=13.346") || !strings.Contains(string(env), "TIMEZONE=America/Mexico_City") {
		t.Errorf(".env: %s", env)
	}
	if err := h.run("build", "8.100"); err == nil {
		t.Error("unsupported version built")
	}
}

func TestBuildWithoutVersionNeedsTerminal(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "")
	os.MkdirAll(filepath.Join(h.home, "FoundryVTT", "13.346"), 0o755)
	h.run("validate") // writes foundryvtt.json
	if err := h.run("build"); err == nil || !strings.Contains(err.Error(), "as an argument") {
		t.Fatalf("got %v", err)
	}
}

func TestStatusJSON(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "")
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		fmt.Fprint(w, `{"active":false,"version":"13.346","world":null,"system":null}`)
	}))
	defer srv.Close()
	h.app.StatusURL = srv.URL
	if err := h.run("status", "--json=true"); err != nil {
		t.Fatal(err)
	}
	want := `{"running":"ok","http":200,"active":false,"version":"13.346","world":null,"system":null,"systemVersion":null,"timestamp":"2026-01-02T03:04:05Z"}` + "\n"
	if h.stdout.String() != want {
		t.Errorf("got %s", h.stdout)
	}
	h.stdout.Reset()
	if err := h.run("info"); err != nil || !strings.Contains(h.stderr.String(), "no world is active") {
		t.Errorf("info: %v\n%s", err, h.stderr)
	}
}

func tarBytes(t *testing.T, names ...string) string {
	t.Helper()
	var b bytes.Buffer
	tw := tar.NewWriter(&b)
	for _, n := range names {
		tw.WriteHeader(&tar.Header{Name: n, Mode: 0o644, Typeflag: tar.TypeReg})
	}
	tw.Close()
	return b.String()
}

func TestBackupThenRestore(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.run("validate") // writes foundryvtt.json
	h.fake.On("docker run --rm -v foundryvtt_UserData:/source:ro "+docker.BusyboxImage+" find", execx.Response{Stdout: `{"id":"w","coreVersion":"12.343"}`})
	h.fake.On("docker run --rm -v foundryvtt_UserData:/source:ro", execx.Response{Stdout: tarBytes(t, "source/Data/worlds/x.db")})
	if err := h.run("backup"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	dir := filepath.Join(h.home, "backups", "FoundryVTT")
	for _, f := range []string{"foundry_userdata_13.346-20260102.tar", "foundry_userdata_13.346-20260102.tar.md5", "metadata.json", "index.html"} {
		if _, err := os.Stat(filepath.Join(dir, f)); err != nil {
			t.Error(err)
		}
	}

	// Restore with --yes picks the latest backup and stops/starts the app.
	h.fake.On("docker ps --filter label=com.docker.compose.project=foundryvtt_prod --filter label=com.docker.compose.service=app", execx.Response{Stdout: "abc123\n"})
	before := len(h.fake.Calls)
	if err := h.run("restore", "-y"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	var got []string
	for _, c := range h.fake.Commands()[before:] {
		if strings.Contains(c, " stop app") || strings.Contains(c, " start app") || strings.Contains(c, "tar -xf") || strings.Contains(c, "chown") || strings.Contains(c, " mv ") {
			got = append(got, c[strings.LastIndex(c, " -f ")+1:])
		}
	}
	if len(got) != 4 || !strings.HasSuffix(got[0], "stop app") || !strings.Contains(got[1], "tar -xf - -C /source") ||
		!strings.Contains(got[2], "chown -R 3000:3000 /source") || !strings.HasSuffix(got[3], "start app") {
		t.Errorf("restore sequence:\n%s", strings.Join(got, "\n"))
	}
	if !strings.Contains(h.stderr.String(), "world w ") {
		t.Errorf("worlds not reported:\n%s", h.stderr)
	}

	// The backup's manifest records the worlds; restoring into an older
	// version is refused, and so is a version that cannot migrate them.
	name := "foundry_userdata_13.346-20260102.tar"
	h.stdout.Reset()
	if err := h.run("backup", "inspect", name); err != nil || !strings.Contains(h.stdout.String(), "FoundryVTT:   13.346") ||
		!strings.Contains(h.stdout.String(), "w                        FoundryVTT 12.343") {
		t.Errorf("inspect: %v\n%s", err, h.stdout)
	}
	if err := h.run("restore", "-y", name, "--to", "12.343"); err == nil || !strings.Contains(err.Error(), "cannot downgrade") {
		t.Errorf("downgrade: %v", err)
	}
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
}

func TestRestoreRefusesTooOldWorlds(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=14.371\n")
	h.run("validate")
	dir := filepath.Join(h.home, "backups", "FoundryVTT")
	var b bytes.Buffer
	tw := tar.NewWriter(&b)
	body := `{"name":"old","coreVersion":"9.280"}`
	tw.WriteHeader(&tar.Header{Name: "Data/worlds/old/world.json", Typeflag: tar.TypeReg, Mode: 0o644, Size: int64(len(body))})
	tw.Write([]byte(body))
	tw.Close()
	os.MkdirAll(dir, 0o755)
	os.WriteFile(filepath.Join(dir, "old.tar"), b.Bytes(), 0o644)
	err := h.run("restore", "-y", "old.tar")
	if err == nil || !strings.Contains(err.Error(), "only migrates data from v12") || !strings.Contains(err.Error(), "--force") {
		t.Fatalf("got %v", err)
	}
	// The scan result is cached next to the archive.
	if _, err := os.Stat(filepath.Join(dir, "old.tar.json")); err != nil {
		t.Error(err)
	}
	for _, c := range h.fake.Commands() {
		if strings.Contains(c, "tar -xf") {
			t.Errorf("extracted although refused: %s", c)
		}
	}
}

func TestBackupStopRestartsEvenOnFailure(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.fake.On("docker ps", execx.Response{Stdout: "abc123\n"})
	h.fake.On("docker run", execx.Response{Err: errors.New("disk full")})
	if err := h.run("backup", "--stop"); err == nil {
		t.Fatal("expected error")
	}
	h.mustFind(t, "docker compose -p foundryvtt_prod -f "+filepath.Join(h.home, "docker", "docker-compose.yml")+" start app")
}

func TestDestructiveCommandsNeedConfirmation(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "")
	err := h.run("clean", "--all")
	if !errors.Is(err, prompt.ErrNotInteractive) {
		t.Fatalf("got %v", err)
	}
	if len(h.fake.Calls) != 0 {
		t.Fatalf("ran without confirmation: %v", h.fake.Commands())
	}
	if err := h.run("clean", "--all", "--yes"); err != nil {
		t.Fatal(err)
	}
	h.mustFind(t, "docker volume rm foundryvtt_UserData")
}

func TestBackupCleanupByName(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "")
	dir := filepath.Join(h.home, "backups", "FoundryVTT")
	os.MkdirAll(dir, 0o755)
	for _, n := range []string{"foundry_userdata_13.346-20260101.tar", "foundry_userdata_13.346-20260102.tar"} {
		os.WriteFile(filepath.Join(dir, n), []byte("x"), 0o644)
	}
	if err := h.run("backup", "--cleanup", "foundry_userdata_13.346-20260101.tar", "-y"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(dir, "foundry_userdata_13.346-20260101.tar")); !os.IsNotExist(err) {
		t.Error("not deleted")
	}
	if _, err := os.Stat(filepath.Join(dir, "foundry_userdata_13.346-20260102.tar")); err != nil {
		t.Error(err)
	}
	if err := h.run("backup", "--cleanup", "nope.tar", "-y"); err == nil {
		t.Error("unknown backup accepted")
	}
}

func releaseZip(t *testing.T) []byte {
	t.Helper()
	var b bytes.Buffer
	zw := zip.NewWriter(&b)
	for name, body := range map[string]string{
		"package.json": `{"name":"foundryvtt","version":"13.346.0"}`,
		"main.js":      "//",
		"client/x.js":  "//",
	} {
		w, _ := zw.Create(name)
		w.Write([]byte(body))
	}
	zw.Close()
	return b.Bytes()
}

func TestDownloadExtractsAndHidesToken(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "")
	zipData := releaseZip(t)
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("verify") != "SECRET-TOKEN" {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		w.Write(zipData)
	}))
	defer srv.Close()
	h.app.HTTP = srv.Client()
	if err := h.run("download", srv.URL+"/releases/download?verify=SECRET-TOKEN"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	for _, f := range []string{"downloads/FoundryVTT-Node-13.346.zip", "FoundryVTT/13.346/package.json", "FoundryVTT/13.346/topdirsize.sh"} {
		if _, err := os.Stat(filepath.Join(h.home, f)); err != nil {
			t.Error(err)
		}
	}
	if strings.Contains(h.stderr.String(), "SECRET-TOKEN") {
		t.Errorf("token logged:\n%s", h.stderr)
	}
	err := h.run("download", srv.URL+"/releases/download?verify=EXPIRED")
	if err == nil || !strings.Contains(err.Error(), "expire") || strings.Contains(err.Error(), "EXPIRED") {
		t.Errorf("got %v", err)
	}
	if err := h.run("download", "http://foundryvtt.com/x"); err == nil {
		t.Error("plain http accepted")
	}
	entries, _ := os.ReadDir(filepath.Join(h.home, "downloads"))
	for _, e := range entries {
		if strings.HasSuffix(e.Name(), ".partial") {
			t.Errorf("leftover %s", e.Name())
		}
	}
}

func TestDefaultAndUpgradeChecks(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "# keep me\nDEFAULT_VER=12.331\n")
	os.MkdirAll(filepath.Join(h.home, "FoundryVTT", "13.346"), 0o755)
	if err := h.run("default", "13.346"); err != nil {
		t.Fatal(err)
	}
	env, _ := os.ReadFile(filepath.Join(h.home, ".env"))
	if string(env) != "# keep me\nDEFAULT_VER=13.346\n" {
		t.Errorf(".env: %q", env)
	}
	if err := h.run("upgrade", "13.300"); err == nil || !strings.Contains(err.Error(), "not newer") {
		t.Errorf("downgrade: %v", err)
	}
	if err := h.run("upgrade", "14.1"); err == nil || !strings.Contains(err.Error(), "not downloaded") {
		t.Errorf("missing: %v", err)
	}
}

func TestBackupPasswordAndDocs(t *testing.T) {
	h := newHarness(t)
	if err := h.run("backup", "password", "--generate", "--user", "gm"); err != nil {
		t.Fatal(err)
	}
	b, _ := os.ReadFile(filepath.Join(h.home, "docker", "nginx", "auth", "backups.htpasswd"))
	if !strings.HasPrefix(string(b), "gm:$6$") {
		t.Errorf("htpasswd %q", b)
	}
	if err := h.run("docs"); err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{"## vttctl backup password", "## vttctl migrate", "--stop"} {
		if !strings.Contains(h.stdout.String(), want) {
			t.Errorf("docs lack %q", want)
		}
	}
}

func TestMigrateCommand(t *testing.T) {
	h := newHarness(t)
	old := t.TempDir()
	os.WriteFile(filepath.Join(old, ".env"), []byte("DEFAULT_VER=11.315\n"), 0o644)
	os.MkdirAll(filepath.Join(old, "FoundryVTT", "11.315"), 0o755)
	if err := h.run("migrate", "--from", old, "-y"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if _, err := os.Stat(filepath.Join(h.home, "FoundryVTT", "11.315")); err != nil {
		t.Error(err)
	}
	if _, err := os.Stat(filepath.Join(h.home, "docker", "docker-compose.yml")); err != nil {
		t.Error(err)
	}
}

func TestTerminalCommandsRefuseWithoutTTY(t *testing.T) {
	for _, c := range []string{"attach", "monitor"} {
		h := newHarness(t)
		h.writeEnv(t, "")
		err := h.run(c)
		if err == nil || !strings.Contains(err.Error(), "needs a terminal") {
			t.Errorf("%s without a TTY: err = %v", c, err)
		}
		if len(h.fake.Commands()) != 0 {
			t.Errorf("%s ran docker without a TTY: %q", c, h.fake.Commands())
		}
	}
}

func TestStartManagesWebAgent(t *testing.T) {
	h := newHarness(t)
	self := filepath.Join(t.TempDir(), "vttctl-bin")
	if err := os.WriteFile(self, []byte("binary-v1"), 0o755); err != nil {
		t.Fatal(err)
	}
	h.app.Executable = func() (string, error) { return self, nil }
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	if err := h.run("start"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if b, err := os.ReadFile(filepath.Join(h.home, "bin", "vttctl")); err != nil || string(b) != "binary-v1" {
		t.Fatalf("agent binary = %q, %v", b, err)
	}
	up := h.mustFind(t, "docker compose -p foundryvtt_prod")
	env := strings.Join(up.Cmd.Env, "\n")
	for _, kv := range []string{"COMPOSE_PROFILES=agent", "VTTCTL_HOME=" + h.home, "DOCKER_SOCKET="} {
		if !strings.Contains(env, kv) {
			t.Errorf("compose env misses %q", kv)
		}
	}

	// Compose recreates the services that run the binary or read the nginx
	// config when these labels change, instead of vttctl restarting them.
	sum := sha256.Sum256([]byte("binary-v1"))
	if got := envValue(up.Cmd.Env, "VTTCTL_BINARY_SHA256"); got != hex.EncodeToString(sum[:]) {
		t.Errorf("VTTCTL_BINARY_SHA256=%q", got)
	}
	if len(envValue(up.Cmd.Env, "NGINX_CONFIG_SHA256")) != 64 {
		t.Errorf("NGINX_CONFIG_SHA256 missing: %v", up.Cmd.Env)
	}
	for _, c := range h.fake.Commands() {
		if strings.Contains(c, " restart ") {
			t.Errorf("start restarts a service itself: %s", c)
		}
	}
	// An upgraded vttctl changes the label, so `up -d` recreates auth and agent.
	if err := os.WriteFile(self, []byte("binary-v2"), 0o755); err != nil {
		t.Fatal(err)
	}
	h.fake.Calls = nil
	if err := h.run("start"); err != nil {
		t.Fatal(err)
	}
	sum = sha256.Sum256([]byte("binary-v2"))
	if got := envValue(h.mustFind(t, "docker compose -p foundryvtt_prod").Cmd.Env, "VTTCTL_BINARY_SHA256"); got != hex.EncodeToString(sum[:]) {
		t.Errorf("after upgrade VTTCTL_BINARY_SHA256=%q", got)
	}

	// Disabled: no profile, and a leftover agent is removed.
	h2 := newHarness(t)
	h2.app.Executable = h.app.Executable
	h2.writeEnv(t, "DEFAULT_VER=13.346\nWEB_ADMIN=false\n")
	h2.fake.On("docker ps --filter label=com.docker.compose.project=foundryvtt_prod --filter label=com.docker.compose.service=agent", execx.Response{Stdout: "agent123\n"})
	if err := h2.run("start"); err != nil {
		t.Fatalf("%v\n%s", err, h2.stderr)
	}
	// The auth service runs the binary even without /admin.
	if _, err := os.Stat(filepath.Join(h2.home, "bin", "vttctl")); err != nil {
		t.Errorf("vttctl not installed for the auth service: %v", err)
	}
	if up := h2.mustFind(t, "docker compose -p foundryvtt_prod"); !strings.Contains(strings.Join(up.Cmd.Env, "\n"), "COMPOSE_PROFILES=\n") &&
		!strings.HasSuffix(strings.Join(up.Cmd.Env, "\n"), "COMPOSE_PROFILES=") {
		t.Errorf("profile still enabled: %v", up.Cmd.Env)
	}
	h2.mustFind(t, "docker rm -f agent123")
}

func TestAdminPasswordSetAndReset(t *testing.T) {
	h := newHarness(t)
	path := filepath.Join(h.home, "docker", "nginx", "auth", "admin.htpasswd")
	if err := h.run("admin", "password", "--reset"); err != nil {
		t.Fatal(err)
	}
	first, _ := os.ReadFile(path)
	// The generated password is printed alone on stdout, never in the log.
	pw := strings.TrimSpace(h.stdout.String())
	salt := strings.SplitN(strings.TrimPrefix(strings.TrimSpace(string(first)), "admin:"), "$", 4)
	if !strings.HasPrefix(string(first), "admin:$6$") || len(pw) != 20 || strings.Contains(h.stderr.String(), pw) ||
		backup.SHA512Crypt(pw, salt[2]) != strings.TrimPrefix(strings.TrimSpace(string(first)), "admin:") {
		t.Fatalf("reset: %q stdout %q\n%s", first, pw, h.stderr)
	}
	// --output-file writes a new private file and prints nothing.
	h.stdout.Reset()
	out := filepath.Join(t.TempDir(), "pw")
	if err := h.run("admin", "password", "--reset", "--output-file", out); err != nil {
		t.Fatal(err)
	}
	if b, err := os.ReadFile(out); err != nil || len(strings.TrimSpace(string(b))) != 20 || h.stdout.Len() != 0 {
		t.Errorf("--output-file: %q %v stdout %q", b, err, h.stdout)
	}
	if err := h.run("admin", "password", "--reset", "--output-file", out); err == nil {
		t.Error("--output-file overwrote an existing file")
	}
	if err := h.run("admin", "password", "--stdin", "--output-file", out+"2"); err == nil {
		t.Error("--output-file without --generate accepted")
	}
	first, _ = os.ReadFile(path)
	h.app.Stdin = strings.NewReader("correct horse battery\n")
	if err := h.run("admin", "password", "--stdin", "--user", "gm"); err != nil {
		t.Fatal(err)
	}
	second, _ := os.ReadFile(path)
	if !strings.HasPrefix(string(second), "gm:$6$") || string(second) == string(first) {
		t.Errorf("stdin password not stored: %q", second)
	}
	h.app.Stdin = strings.NewReader("short\n")
	if err := h.run("admin", "password", "--stdin"); err == nil {
		t.Error("short password accepted")
	}
	if err := h.run("admin", "password", "--stdin", "--generate"); err == nil {
		t.Error("--stdin with --generate accepted")
	}
	// Without a terminal and without flags it refuses instead of blocking.
	h.app.Stdin = strings.NewReader("")
	if err := h.run("admin", "password"); err == nil {
		t.Error("interactive prompt without a TTY")
	}
	// The backups login is separate.
	if _, err := os.Stat(filepath.Join(h.home, "docker", "nginx", "auth", "backups.htpasswd")); err == nil {
		t.Error("admin password touched the backups login")
	}
}

func TestValidateCreatesAdminLogin(t *testing.T) {
	h := newHarness(t)
	h.fake.On("docker version", execx.Response{Stdout: "29.4.2\n"})
	h.fake.On("docker compose version", execx.Response{Stdout: "5.1.3\n"})
	if err := h.run("validate"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	assertPasswordFile(t, filepath.Join(h.home, "secrets", "admin-password.txt"), filepath.Join(h.home, "docker", "nginx", "auth", "admin.htpasswd"), h.stderr.String())
	h2 := newHarness(t)
	h2.writeEnv(t, "WEB_ADMIN=false\n")
	h2.fake.On("docker version", execx.Response{Stdout: "29.4.2\n"})
	h2.fake.On("docker compose version", execx.Response{Stdout: "5.1.3\n"})
	if err := h2.run("validate"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(h2.home, "docker", "nginx", "auth", "admin.htpasswd")); err == nil {
		t.Error("admin login created with WEB_ADMIN=false")
	}
}

func TestConfigShowAndSet(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "# my comment\nHOSTNAME=vtt\nDEFAULT_VER=13.346\n")
	if err := h.run("config", "set", "domain=example.com", "PUBLIC_PROD_PORT=443", "SSL_ENABLED=true"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	b, _ := os.ReadFile(filepath.Join(h.home, ".env"))
	for _, want := range []string{"# my comment", "HOSTNAME=vtt", "DOMAIN=example.com", "PUBLIC_PROD_PORT=443", "SSL_ENABLED=true"} {
		if !strings.Contains(string(b), want) {
			t.Errorf(".env misses %q:\n%s", want, b)
		}
	}
	before := string(b)
	for _, bad := range [][]string{{"NGINX_PROD_PORT=99999"}, {"NOPE=1"}, {"HOSTNAME"}, {"DOMAIN=ok", "FOUNDRY_UID=1"}} {
		if err := h.run(append([]string{"config", "set"}, bad...)...); err == nil {
			t.Errorf("config set %v accepted", bad)
		}
	}
	if after, _ := os.ReadFile(filepath.Join(h.home, ".env")); string(after) != before {
		t.Errorf("invalid config set changed .env:\n%s", after)
	}
	h.stdout.Reset()
	if err := h.run("config"); err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{"DOMAIN=example.com\n", "WEB_ADMIN=true\n", "DEFAULT_VER=13.346\n"} {
		if !strings.Contains(h.stdout.String(), want) {
			t.Errorf("config output misses %q:\n%s", want, h.stdout)
		}
	}
}

func TestDownloadURLFileAndLogsTail(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "")
	zipData := releaseZip(t)
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("verify") != "SECRET-TOKEN" {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		_, _ = w.Write(zipData)
	}))
	defer srv.Close()
	h.app.HTTP = srv.Client()
	urlFile := filepath.Join(t.TempDir(), "job.url")
	if err := os.WriteFile(urlFile, []byte(srv.URL+"/releases/download?verify=SECRET-TOKEN\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := h.run("download", "--url-file", urlFile); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if _, err := os.Stat(urlFile); err == nil {
		t.Error("--url-file was not deleted")
	}
	if strings.Contains(h.stderr.String(), "SECRET-TOKEN") {
		t.Error("token logged")
	}
	if err := h.run("download", "--url-file", urlFile, "https://x"); err == nil {
		t.Error("URL and --url-file together accepted")
	}
	if err := h.run("download"); err == nil {
		t.Error("download without URL accepted")
	}
	if err := h.run("logs", "--tail", "50"); err != nil {
		t.Fatal(err)
	}
	h.mustFind(t, "docker compose -p foundryvtt_prod -f "+filepath.Join(h.home, "docker", "docker-compose.yml")+" logs --tail 50")
}

func TestUpgradeRefusesTooOldWorlds(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=11.315\n")
	h.run("validate")
	h.fake.On("docker volume inspect", execx.Response{})
	h.fake.On("docker run --rm -v foundryvtt_UserData:/source:ro "+docker.BusyboxImage+" find", execx.Response{Stdout: `{"name":"old","coreVersion":"9.280"}`})
	err := h.run("upgrade", "13.351")
	if err == nil || !strings.Contains(err.Error(), "cannot upgrade to 13.351") || !strings.Contains(err.Error(), "only migrates data from v11") {
		t.Fatalf("got %v", err)
	}
	// --force goes on (and then fails here because 13.351 is not downloaded).
	if err := h.run("upgrade", "13.351", "--force"); err == nil || !strings.Contains(err.Error(), "not downloaded") {
		t.Errorf("--force: %v", err)
	}
}

func TestRefreshAppliesUpgradeWithoutTouchingFoundry(t *testing.T) {
	h := newHarness(t)
	self := filepath.Join(t.TempDir(), "vttctl-bin")
	if err := os.WriteFile(self, []byte("binary-v2"), 0o755); err != nil {
		t.Fatal(err)
	}
	h.app.Executable = func() (string, error) { return self, nil }
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	ps := "docker ps --filter label=com.docker.compose.project=foundryvtt_prod --filter label=com.docker.compose.service="
	h.fake.On(ps+"web", execx.Response{Stdout: "web1\n"})
	h.fake.On(ps+"app", execx.Response{Stdout: "app1\n"})
	h.fake.On(h.prodCompose()+" config --hash app", execx.Response{Stdout: "app newhash\n"})
	h.fake.On("docker inspect --format", execx.Response{Stdout: "oldhash\n"})
	if err := h.run("refresh"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	if b, _ := os.ReadFile(filepath.Join(h.home, "bin", "vttctl")); string(b) != "binary-v2" {
		t.Errorf("binary not installed: %q", b)
	}
	if _, err := os.Stat(filepath.Join(h.home, "docker", "nginx", "foundry.conf")); err != nil {
		t.Errorf("managed files not written: %v", err)
	}
	h.mustFind(t, h.prodCompose()+" up -d --no-deps web auth ddb agent")
	for _, c := range h.fake.Commands() {
		if strings.Contains(c, " up ") && !strings.HasSuffix(c, " up -d --no-deps web auth ddb agent") ||
			strings.Contains(c, " stop") || strings.Contains(c, " restart") || strings.Contains(c, " exec ") || strings.Contains(c, " rm ") {
			t.Errorf("refresh touched FoundryVTT: %s", c)
		}
	}
	if !strings.Contains(h.stderr.String(), "run `vttctl restart` when no one is playing") {
		t.Errorf("changed app settings not reported:\n%s", h.stderr)
	}
}

func TestRefreshStoppedOrNotInstalled(t *testing.T) {
	h := newHarness(t)
	if err := h.run("refresh"); err != nil || len(h.fake.Calls) != 0 {
		t.Fatalf("no install: %v %q", err, h.fake.Commands())
	}
	if _, err := os.Stat(h.home); !errors.Is(err, os.ErrNotExist) {
		t.Errorf("refresh created %s without an install", h.home)
	}

	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	if err := h.run("refresh"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	for _, c := range h.fake.Commands() {
		if strings.Contains(c, " up ") {
			t.Errorf("stopped stack started: %s", c)
		}
	}
	if !strings.Contains(h.stderr.String(), "next `vttctl start`") {
		t.Errorf("missing hint:\n%s", h.stderr)
	}
}

func stubNetwork(t *testing.T, answers bool, resolves []string) {
	t.Helper()
	oldLookup, oldPort := lookupHost, portAnswers
	lookupHost = func(context.Context, string) ([]string, error) {
		if resolves == nil {
			return nil, errors.New("no such host")
		}
		return resolves, nil
	}
	portAnswers = func(int) bool { return answers }
	t.Cleanup(func() { lookupHost, portAnswers = oldLookup, oldPort })
}

func TestTraefikSetupManaged(t *testing.T) {
	h := newHarness(t)
	stubNetwork(t, false, nil)
	h.writeEnv(t, "DEFAULT_VER=13.346\n# keep me\n")
	if err := h.run("traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "example.com", "--email", "gm@example.com"); err == nil ||
		!strings.Contains(err.Error(), "--yes") {
		t.Fatalf("saved without --yes: %v", err)
	}
	if err := h.run("--yes", "traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "example.com", "--email", "gm@example.com"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	env, _ := os.ReadFile(filepath.Join(h.home, ".env"))
	for _, want := range []string{"# keep me", "TRAEFIK=managed", "SSL_ENABLED=true", "PUBLIC_PROD_PORT=443", "DOMAIN=example.com", "ACME_EMAIL=gm@example.com"} {
		if !strings.Contains(string(env), want) {
			t.Errorf(".env misses %q:\n%s", want, env)
		}
	}
	if !strings.Contains(h.stderr.String(), "does not resolve yet") {
		t.Errorf("no DNS warning:\n%s", h.stderr)
	}
	for _, c := range h.fake.Commands() {
		if strings.HasPrefix(c, "docker compose") {
			t.Errorf("stopped stack started: %s", c)
		}
	}

	// start writes the override and the routes, and keeps nginx local.
	h.fake.Calls = nil
	if err := h.run("start"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	up := h.mustFind(t, h.prodCompose()+" up -d --remove-orphans")
	if got := envValue(up.Cmd.Env, "COMPOSE_PROFILES"); got != "agent,traefik" {
		t.Errorf("COMPOSE_PROFILES=%q", got)
	}
	if got := envValue(up.Cmd.Env, "NGINX_PROD_PUBLISH"); got != "127.0.0.1:30000" {
		t.Errorf("NGINX_PROD_PUBLISH=%q", got)
	}
	override, _ := os.ReadFile(filepath.Join(h.home, "docker", "docker-compose.traefik.yml"))
	if !strings.Contains(string(override), "acme.email=gm@example.com") {
		t.Errorf("override:\n%s", override)
	}
	dyn, _ := os.ReadFile(filepath.Join(h.home, "traefik", "dynamic", "vttctl.yml"))
	if !strings.Contains(string(dyn), "Host(`vtt.example.com`)") {
		t.Errorf("routes:\n%s", dyn)
	}
	if info, err := os.Stat(filepath.Join(h.home, "traefik", "acme")); err != nil || info.Mode().Perm() != 0o700 {
		t.Errorf("acme dir: %v %v", info, err)
	}

	// Back to off: players use nginx again, without HTTPS.
	if err := h.run("--yes", "traefik", "setup", "--mode", "off"); err != nil {
		t.Fatal(err)
	}
	env, _ = os.ReadFile(filepath.Join(h.home, ".env"))
	for _, want := range []string{"TRAEFIK=off", "SSL_ENABLED=false", "PUBLIC_PROD_PORT=30000"} {
		if !strings.Contains(string(env), want) {
			t.Errorf(".env misses %q:\n%s", want, env)
		}
	}
}

func TestTraefikSetupManagedPortTaken(t *testing.T) {
	h := newHarness(t)
	stubNetwork(t, false, []string{"203.0.113.5"})
	h.writeEnv(t, "DEFAULT_VER=13.346\n")
	h.fake.On("docker ps --filter publish=80", execx.Response{Stdout: "other-proxy\n"})
	err := h.run("--yes", "traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "example.com")
	if err == nil || !strings.Contains(err.Error(), "port 80 is used by the container other-proxy") {
		t.Fatalf("got %v", err)
	}
	stubNetwork(t, true, []string{"203.0.113.5"})
	h2 := newHarness(t)
	h2.writeEnv(t, "DEFAULT_VER=13.346\n")
	if err := h2.run("--yes", "traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "example.com"); err == nil || !strings.Contains(err.Error(), "listens on port 80") {
		t.Fatalf("got %v", err)
	}
	h3 := newHarness(t)
	h3.writeEnv(t, "DEFAULT_VER=13.346\n")
	stubNetwork(t, false, nil)
	if err := h3.run("--yes", "traefik", "setup", "--mode", "managed"); err == nil || !strings.Contains(err.Error(), "not a public DNS name") {
		t.Fatalf("localhost accepted: %v", err)
	}
}

func TestTraefikSetupExternalDetected(t *testing.T) {
	h := newHarness(t)
	h.writeEnv(t, "DEFAULT_VER=13.346\nHOSTNAME=vtt\nDOMAIN=example.com\nTRUSTED_PROXIES=10.0.0.1\n")
	h.fake.On("docker ps --format", execx.Response{Stdout: "abc\ttraefik:v3.0.2\tsrc\n"})
	h.fake.On("docker inspect abc", execx.Response{Stdout: `[{"Id":"abc","Name":"/proxy-1","Args":["--providers.docker=true","--entrypoints.web.address=:80","--entrypoints.websecure.address=:443","--certificatesresolvers.le.acme.tlschallenge=true"],"Config":{"Image":"traefik:v3.0.2"},"NetworkSettings":{"Networks":{"proxy":{}}}}]`})
	h.fake.On("docker network inspect --format", execx.Response{Stdout: "172.30.0.0/16 \n"})
	if err := h.run("--yes", "traefik", "setup", "--mode", "external"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	env, _ := os.ReadFile(filepath.Join(h.home, ".env"))
	for _, want := range []string{"TRAEFIK=external", "TRAEFIK_NETWORK=proxy", "TRAEFIK_ENTRYPOINT=websecure", "TRAEFIK_CERTRESOLVER=le", "SSL_ENABLED=true", "PUBLIC_PROD_PORT=443", "TRUSTED_PROXIES=10.0.0.1,172.30.0.0/16"} {
		if !strings.Contains(string(env), want) {
			t.Errorf(".env misses %q:\n%s", want, env)
		}
	}
	h.fake.Calls = nil
	if err := h.run("start"); err != nil {
		t.Fatalf("%v\n%s", err, h.stderr)
	}
	h.mustFind(t, "docker network inspect proxy")
	override, _ := os.ReadFile(filepath.Join(h.home, "docker", "docker-compose.traefik.yml"))
	if !strings.Contains(string(override), "tls.certresolver=le") || !strings.Contains(string(override), "name: proxy") {
		t.Errorf("override:\n%s", override)
	}
	out := h.stdout.Len()
	if err := h.run("traefik"); err != nil {
		t.Fatal(err)
	}
	if s := h.stdout.String()[out:]; !strings.Contains(s, "external") || !strings.Contains(s, "proxy-1") || !strings.Contains(s, "https://vtt.example.com") {
		t.Errorf("status:\n%s", s)
	}
}

// Every /admin action must be a command line the real CLI accepts.
func TestAdminActionsMatchTheCLI(t *testing.T) {
	dir := t.TempDir()
	const file = "foundry_userdata_13.351-20261220.tar"
	if err := os.WriteFile(filepath.Join(dir, file), []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	full := map[string]string{
		"file": file, "version": "13.351", "to": "13.351", "tail": "10", "url": "https://r.example/x.zip",
		"mode": "managed", "hostname": "vtt", "domain": "example.com", "email": "a@example.com", "network": "proxy",
		"entrypoint": "websecure", "certresolver": "le", "password": "fifteen-chars-ok",
	}
	for _, act := range agent.Catalog(true) {
		p := map[string]string{}
		for _, d := range act.Params {
			switch d.Kind {
			case agent.KindSettings:
				p["HOSTNAME"] = "vtt"
			case agent.KindBool:
				p[d.Name] = "true"
			case agent.KindTag:
				p[d.Name] = "v1.4.0"
			case agent.KindCIDRs:
				p[d.Name] = "173.245.48.0/20, 2400:cb00::/32"
			case agent.KindWorlds:
				p[d.Name] = "world-one, world2"
			case agent.KindPort:
				p[d.Name] = "8080"
			default:
				p[d.Name] = full[d.Name]
			}
		}
		args, err := act.CommandLine(p, dir)
		if err != nil {
			t.Errorf("%s: %v", act.ID, err)
			continue
		}
		root := NewRootCmd(newHarness(t).app)
		cmd, rest, err := root.Find(args)
		if err != nil || cmd == root {
			t.Errorf("%s: %q is not a command: %v", act.ID, args, err)
			continue
		}
		if err := cmd.ParseFlags(rest); err != nil {
			t.Errorf("%s: %q: %v", act.ID, args, err)
		}
		if err := cmd.ValidateArgs(cmd.Flags().Args()); err != nil {
			t.Errorf("%s: %q: %v", act.ID, args, err)
		}
	}
}
