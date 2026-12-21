package agent

import (
	"archive/tar"
	"bytes"
	"context"
	"crypto/md5" //nolint:gosec // test checksum
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/llozanos81/vttctl/internal/docker"
)

type fakeJobs struct {
	mu      sync.Mutex
	started []startCall
	jobs    []docker.JobInfo
	logs    map[string]string
	fail    error
}

type startCall struct {
	id, action, title string
	args              []string
}

func (j *fakeJobs) Start(_ context.Context, id, action, title string, args []string) error {
	j.mu.Lock()
	defer j.mu.Unlock()
	if j.fail != nil {
		return j.fail
	}
	j.started = append(j.started, startCall{id, action, title, args})
	j.jobs = append(j.jobs, docker.JobInfo{ID: id, Action: action, Title: title, State: "running"})
	return nil
}

func (j *fakeJobs) List(context.Context) ([]docker.JobInfo, error) {
	j.mu.Lock()
	defer j.mu.Unlock()
	return append([]docker.JobInfo(nil), j.jobs...), nil
}

func (j *fakeJobs) Logs(_ context.Context, id string) (string, error) {
	j.mu.Lock()
	defer j.mu.Unlock()
	return j.logs[id], nil
}

func (j *fakeJobs) Prune(context.Context) error { return nil }

func (j *fakeJobs) finishAll() {
	j.mu.Lock()
	defer j.mu.Unlock()
	for i := range j.jobs {
		j.jobs[i].State = "done"
	}
}

type fixture struct {
	srv  *Server
	ts   *httptest.Server
	jobs *fakeJobs
}

func newFixture(t *testing.T) *fixture {
	t.Helper()
	root := t.TempDir()
	f := &fixture{jobs: &fakeJobs{logs: map[string]string{}}}
	f.srv = &Server{
		Dir:      filepath.Join(root, "FoundryVTT"),
		Uploads:  filepath.Join(root, "uploads"),
		Secrets:  filepath.Join(root, "secrets"),
		Version:  "test",
		MaxChunk: 1024,
		Free:     func(string) (uint64, error) { return 1 << 40, nil },
		Refresh:  func() error { return nil },
		Jobs:     f.jobs,
		Now:      func() time.Time { return time.Date(2026, 12, 20, 15, 0, 0, 0, time.UTC) },
		Overview: func(context.Context) (any, error) { return map[string]any{"ok": true}, nil },
	}
	if err := os.MkdirAll(f.srv.Dir, 0o755); err != nil {
		t.Fatal(err)
	}
	f.ts = httptest.NewServer(f.srv.Handler())
	t.Cleanup(f.ts.Close)
	return f
}

func (f *fixture) do(t *testing.T, method, path string, body []byte) (int, map[string]any) {
	t.Helper()
	req, err := http.NewRequest(method, f.ts.URL+path, bytes.NewReader(body))
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set(csrfHeader, "vttctl")
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	var out map[string]any
	_ = json.NewDecoder(resp.Body).Decode(&out)
	return resp.StatusCode, out
}

func userDataTar(t *testing.T, size int) []byte {
	t.Helper()
	var b bytes.Buffer
	tw := tar.NewWriter(&b)
	payload := bytes.Repeat([]byte("x"), size)
	for _, h := range []*tar.Header{
		{Name: "source/", Typeflag: tar.TypeDir, Mode: 0o755},
		{Name: "source/Data/", Typeflag: tar.TypeDir, Mode: 0o755},
		{Name: "source/Data/blob", Typeflag: tar.TypeReg, Mode: 0o644, Size: int64(size)},
	} {
		if err := tw.WriteHeader(h); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := tw.Write(payload); err != nil {
		t.Fatal(err)
	}
	if err := tw.Close(); err != nil {
		t.Fatal(err)
	}
	return b.Bytes()
}

func TestChunkedUploadResumesAndVerifies(t *testing.T) {
	f := newFixture(t)
	data := userDataTar(t, 5000)
	total := len(data)
	name := "my_world.tar"
	put := func(off, end int) (int, map[string]any) {
		return f.do(t, http.MethodPut, fmt.Sprintf("/admin/api/uploads/%s?offset=%d&total=%d", name, off, total), data[off:end])
	}

	if code, out := put(0, 1024); code != 200 || out["size"] != 1024.0 {
		t.Fatalf("first chunk: %d %v", code, out)
	}
	// A retried or out-of-order chunk is rejected with the current size.
	if code, out := put(0, 1024); code != http.StatusConflict || out["size"] != 1024.0 {
		t.Fatalf("stale chunk: %d %v", code, out)
	}
	// The browser asks where to resume.
	if code, out := f.do(t, http.MethodGet, "/admin/api/uploads/"+name, nil); code != 200 || out["size"] != 1024.0 {
		t.Fatalf("status: %d %v", code, out)
	}
	// Completing early fails.
	if code, _ := f.do(t, http.MethodPost, fmt.Sprintf("/admin/api/uploads/%s/complete?total=%d", name, total), nil); code != http.StatusConflict {
		t.Fatalf("early complete: %d", code)
	}
	for off := 1024; off < total; off += 1024 {
		if code, out := put(off, min(off+1024, total)); code != 200 {
			t.Fatalf("chunk at %d: %d %v", off, code, out)
		}
	}
	code, out := f.do(t, http.MethodPost, fmt.Sprintf("/admin/api/uploads/%s/complete?total=%d", name, total), nil)
	if code != 200 {
		t.Fatalf("complete: %d %v", code, out)
	}
	sum := md5.Sum(data) //nolint:gosec // test
	if out["md5"] != hex.EncodeToString(sum[:]) {
		t.Errorf("md5 %v, want %x", out["md5"], sum)
	}
	got, err := os.ReadFile(filepath.Join(f.srv.Dir, name))
	if err != nil || !bytes.Equal(got, data) {
		t.Fatalf("stored file differs (err %v)", err)
	}
	side, _ := os.ReadFile(filepath.Join(f.srv.Dir, name+".md5"))
	if want := hex.EncodeToString(sum[:]) + "  " + name + "\n"; string(side) != want {
		t.Errorf("sidecar %q, want %q", side, want)
	}
	if entries, _ := os.ReadDir(f.srv.Uploads); len(entries) != 0 {
		t.Errorf("uploads dir not cleaned: %v", entries)
	}
	// The same name cannot be uploaded again.
	if code, _ := put(0, 10); code != http.StatusConflict {
		t.Errorf("re-upload over existing backup: %d", code)
	}
}

func TestUploadRejectsBadInput(t *testing.T) {
	f := newFixture(t)
	for _, name := range []string{"..tar", "a.zip", ".hidden.tar", "a%2Fb.tar", "x.tar.partial"} {
		if code, _ := f.do(t, http.MethodPut, "/admin/api/uploads/"+name+"?offset=0&total=10", []byte("x")); code != http.StatusBadRequest && code != http.StatusNotFound {
			t.Errorf("name %q accepted: %d", name, code)
		}
	}
	// Chunk larger than the limit.
	if code, _ := f.do(t, http.MethodPut, "/admin/api/uploads/a.tar?offset=0&total=5000", make([]byte, 2000)); code != http.StatusRequestEntityTooLarge {
		t.Errorf("oversized chunk: %d", code)
	}
	// More data than announced is not kept.
	if code, _ := f.do(t, http.MethodPut, "/admin/api/uploads/b.tar?offset=0&total=10", make([]byte, 20)); code != http.StatusBadRequest {
		t.Errorf("overlong chunk: %d", code)
	}
	if size, _ := fileSize(f.srv.partialPath("b.tar")); size != 0 {
		t.Errorf("overlong chunk left %d bytes", size)
	}
	// Not enough disk space.
	f.srv.Free = func(string) (uint64, error) { return 100, nil }
	if code, out := f.do(t, http.MethodPut, "/admin/api/uploads/c.tar?offset=0&total=1000", make([]byte, 10)); code != http.StatusInsufficientStorage {
		t.Errorf("disk full: %d %v", code, out)
	}
	// A file that is not a FoundryVTT archive is discarded on completion.
	f.srv.Free = nil
	junk := []byte("definitely not a tar archive, just text")
	if code, _ := f.do(t, http.MethodPut, fmt.Sprintf("/admin/api/uploads/junk.tar?offset=0&total=%d", len(junk)), junk); code != 200 {
		t.Fatalf("junk chunk: %d", code)
	}
	if code, _ := f.do(t, http.MethodPost, fmt.Sprintf("/admin/api/uploads/junk.tar/complete?total=%d", len(junk)), nil); code != http.StatusUnprocessableEntity {
		t.Errorf("junk complete: %d", code)
	}
	if exists(f.srv.partialPath("junk.tar")) || exists(filepath.Join(f.srv.Dir, "junk.tar")) {
		t.Error("junk upload was kept")
	}
}

func TestUploadAbort(t *testing.T) {
	f := newFixture(t)
	f.do(t, http.MethodPut, "/admin/api/uploads/a.tar?offset=0&total=100", []byte("12345"))
	if code, _ := f.do(t, http.MethodDelete, "/admin/api/uploads/a.tar", nil); code != 200 {
		t.Fatalf("abort: %d", code)
	}
	if exists(f.srv.partialPath("a.tar")) || exists(f.srv.statePath("a.tar")) {
		t.Error("abort left files behind")
	}
}

func TestStateChangesNeedCSRFHeader(t *testing.T) {
	f := newFixture(t)
	for _, method := range []string{http.MethodPut, http.MethodPost, http.MethodDelete} {
		req, _ := http.NewRequest(method, f.ts.URL+"/admin/api/uploads/a.tar?offset=0&total=1", strings.NewReader("x"))
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusForbidden {
			t.Errorf("%s without header: %d", method, resp.StatusCode)
		}
	}
	req, _ := http.NewRequest(http.MethodPost, f.ts.URL+"/admin/api/jobs", strings.NewReader("{}"))
	req.Header.Set(csrfHeader, "vttctl")
	req.Header.Set("Sec-Fetch-Site", "cross-site")
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusForbidden {
		t.Errorf("cross-site request: %d", resp.StatusCode)
	}
	resp, err = http.Get(f.ts.URL + "/admin/api/actions")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != 200 {
		t.Errorf("GET without header: %d", resp.StatusCode)
	}
}

func startJob(t *testing.T, f *fixture, action string, params map[string]string, confirm string) (int, map[string]any) {
	t.Helper()
	b, _ := json.Marshal(jobRequest{Action: action, Params: params, Confirm: confirm})
	return f.do(t, http.MethodPost, "/admin/api/jobs", b)
}

func TestJobsBuildCLIArguments(t *testing.T) {
	f := newFixture(t)
	backupName := "foundry_userdata_13.351-20261220.tar"
	if err := os.WriteFile(filepath.Join(f.srv.Dir, backupName), userDataTar(t, 10), 0o644); err != nil {
		t.Fatal(err)
	}
	cases := []struct {
		action  string
		params  map[string]string
		confirm string
		want    []string
	}{
		{"info", nil, "", []string{"info"}},
		{"logs", map[string]string{"tail": "50"}, "", []string{"logs", "--tail", "50"}},
		{"build", map[string]string{"version": "13.351", "force": "true"}, "", []string{"build", "13.351", "--force"}},
		{"upgrade", map[string]string{"version": "13.351"}, "", []string{"upgrade", "13.351"}},
		{"backup", map[string]string{"stop": "true"}, "", []string{"backup", "--stop"}},
		{"restore", map[string]string{"file": backupName}, backupName, []string{"restore", backupName}},
		{"restore", map[string]string{"file": backupName, "to": "13.351", "backup_first": "true"}, backupName, []string{"restore", backupName, "--to=13.351", "--backup-first"}},
		{"cleanup", map[string]string{"version": "11.315"}, "11.315", []string{"cleanup", "11.315"}},
		{"clean-all", nil, "clean-all", []string{"clean", "--all"}},
		{"config-set", map[string]string{"HOSTNAME": "vtt", "DOMAIN": "example.com"}, "", []string{"config", "set", "DOMAIN=example.com", "HOSTNAME=vtt"}},
		{"restore", map[string]string{"file": backupName, "merge": "true", "force": "true"}, backupName, []string{"restore", backupName, "--merge", "--force"}},
		{"upgrade", map[string]string{"version": "14.360", "force": "true"}, "", []string{"upgrade", "14.360", "--force"}},
		{"backup-inspect", map[string]string{"file": backupName}, "", []string{"backup", "inspect", backupName}},
		{"traefik", nil, "", []string{"traefik"}},
		{"traefik-setup", map[string]string{"mode": "managed", "hostname": "vtt", "domain": "example.com", "email": "gm@example.com", "no_restart": "true"}, "traefik-setup",
			[]string{"traefik", "setup", "--mode=managed", "--hostname=vtt", "--domain=example.com", "--email=gm@example.com", "--no-restart"}},
		{"traefik-setup", map[string]string{"mode": "external", "network": "proxy", "entrypoint": "websecure", "certresolver": "none", "https": "true"}, "traefik-setup",
			[]string{"traefik", "setup", "--mode=external", "--network=proxy", "--entrypoint=websecure", "--certresolver=none", "--https"}},
	}
	for _, c := range cases {
		f.jobs.finishAll()
		code, out := startJob(t, f, c.action, c.params, c.confirm)
		if code != http.StatusAccepted {
			t.Errorf("%s: %d %v", c.action, code, out)
			continue
		}
		got := f.jobs.started[len(f.jobs.started)-1]
		if strings.Join(got.args, " ") != strings.Join(c.want, " ") {
			t.Errorf("%s args = %q, want %q", c.action, got.args, c.want)
		}
		if !jobIDRe.MatchString(got.id) {
			t.Errorf("%s: job id %q", c.action, got.id)
		}
	}
}

func TestJobValidation(t *testing.T) {
	f := newFixture(t)
	backupName := "ok.tar"
	if err := os.WriteFile(filepath.Join(f.srv.Dir, backupName), userDataTar(t, 10), 0o644); err != nil {
		t.Fatal(err)
	}
	for _, c := range []struct {
		action  string
		params  map[string]string
		confirm string
	}{
		{"rm-rf", nil, ""}, // unknown action
		{"build", map[string]string{"version": "13.351; rm -rf /"}, ""},                // bad version
		{"build", map[string]string{"version": "13.351", "extra": "--privileged"}, ""}, // unknown param
		{"build", nil, ""}, // missing param
		{"restore", map[string]string{"file": "missing.tar"}, "missing.tar"}, // file not found
		{"restore", map[string]string{"file": backupName, "to": "13.351; rm -rf /"}, backupName},
		{"restore", map[string]string{"file": "../etc/passwd.tar"}, "../etc/passwd.tar"},
		{"clean-all", nil, "yes"},                                     // wrong confirmation
		{"cleanup", map[string]string{"version": "11.315"}, ""},       // missing confirmation
		{"download", map[string]string{"url": "http://insecure"}, ""}, // not https
		{"config-set", map[string]string{"NOPE": "1"}, ""},
		{"config-set", map[string]string{"NGINX_PROD_PORT": "abc"}, ""},
		{"config-set", map[string]string{"DOMAIN": "a\nDEFAULT_VER=1.0"}, ""},
		{"restoredev", map[string]string{"file": "x.tar"}, "x.tar"}, // dev disabled
	} {
		if code, out := startJob(t, f, c.action, c.params, c.confirm); code != http.StatusBadRequest {
			t.Errorf("%s %v accepted: %d %v", c.action, c.params, code, out)
		}
	}
	if len(f.jobs.started) != 0 {
		t.Errorf("invalid requests started jobs: %+v", f.jobs.started)
	}
}

func TestOneMutatingJobAtATime(t *testing.T) {
	f := newFixture(t)
	if code, _ := startJob(t, f, "build", map[string]string{"version": "13.351"}, ""); code != http.StatusAccepted {
		t.Fatal(code)
	}
	if code, _ := startJob(t, f, "start", nil, ""); code != http.StatusConflict {
		t.Errorf("second mutating job: %d", code)
	}
	if code, _ := startJob(t, f, "info", nil, ""); code != http.StatusAccepted {
		t.Errorf("read-only job while busy: %d", code)
	}
	f.jobs.finishAll()
	if code, _ := startJob(t, f, "start", nil, ""); code != http.StatusAccepted {
		t.Errorf("after finishing: %d", code)
	}
}

func TestDownloadURLGoesToSecretFile(t *testing.T) {
	f := newFixture(t)
	url := "https://r2.foundryvtt.com/releases/13.351/FoundryVTT-Node-13.351.zip?verify=SECRET"
	if code, out := startJob(t, f, "download", map[string]string{"url": url}, ""); code != http.StatusAccepted {
		t.Fatalf("%d %v", code, out)
	}
	got := f.jobs.started[0]
	joined := strings.Join(got.args, " ") + got.title
	if strings.Contains(joined, "SECRET") {
		t.Fatalf("token leaked into job args or title: %q", joined)
	}
	if len(got.args) != 3 || got.args[1] != "--url-file" {
		t.Fatalf("args %q", got.args)
	}
	b, err := os.ReadFile(got.args[2])
	if err != nil || strings.TrimSpace(string(b)) != url {
		t.Fatalf("secret file = %q, %v", b, err)
	}
	if info, _ := os.Stat(got.args[2]); info.Mode().Perm() != 0o600 {
		t.Errorf("secret file mode %v", info.Mode().Perm())
	}
}

func TestGeneratedPasswordIsShownOnce(t *testing.T) {
	f := newFixture(t)
	if code, out := startJob(t, f, "backup-password", nil, ""); code != http.StatusAccepted {
		t.Fatalf("%d %v", code, out)
	}
	got := f.jobs.started[0]
	file := filepath.Join(f.srv.Secrets, got.id+".password")
	if want := []string{"backup", "password", "--generate", "--output-file", file}; strings.Join(got.args, " ") != strings.Join(want, " ") {
		t.Fatalf("args %q, want %q", got.args, want)
	}
	if info, err := os.Stat(f.srv.Secrets); err != nil || info.Mode().Perm() != 0o700 {
		t.Fatalf("secrets dir: %v", err)
	}
	// The job (here: the test) writes the file; the page reads it once.
	if err := os.WriteFile(file, []byte("s3cret-pass\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	path := "/admin/api/jobs/" + got.id + "/secret"
	req, _ := http.NewRequest(http.MethodPost, f.ts.URL+path, nil)
	if resp, err := http.DefaultClient.Do(req); err != nil || resp.StatusCode != http.StatusForbidden {
		t.Fatalf("without the CSRF header: %v %v", resp, err)
	}
	if code, out := f.do(t, http.MethodPost, path, nil); code != http.StatusOK || out["password"] != "s3cret-pass" {
		t.Fatalf("first read: %d %v", code, out)
	}
	if code, _ := f.do(t, http.MethodPost, path, nil); code != http.StatusNotFound {
		t.Fatalf("second read: %d", code)
	}
	if code, _ := f.do(t, http.MethodPost, "/admin/api/jobs/..%2Fx/secret", nil); code != http.StatusBadRequest && code != http.StatusNotFound {
		t.Fatalf("bad id: %d", code)
	}
}

func TestJobDetailAndListing(t *testing.T) {
	f := newFixture(t)
	_, out := startJob(t, f, "info", nil, "")
	id := out["job"].(map[string]any)["id"].(string)
	f.jobs.logs[id] = "[INFO] * running"
	code, detail := f.do(t, http.MethodGet, "/admin/api/jobs/"+id, nil)
	if code != 200 || detail["log"] != "[INFO] * running" {
		t.Errorf("detail %d %v", code, detail)
	}
	if code, _ := f.do(t, http.MethodGet, "/admin/api/jobs/../../etc", nil); code == 200 {
		t.Error("path in job id accepted")
	}
	if code, _ := f.do(t, http.MethodGet, "/admin/api/jobs/20990101-000000-abcdef", nil); code != http.StatusNotFound {
		t.Errorf("unknown job: %d", code)
	}
	code, list := f.do(t, http.MethodGet, "/admin/api/jobs", nil)
	if code != 200 || len(list["jobs"].([]any)) != 1 {
		t.Errorf("list %d %v", code, list)
	}
}

func TestPageAndCatalog(t *testing.T) {
	f := newFixture(t)
	resp, err := http.Get(f.ts.URL + "/admin/")
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if resp.StatusCode != 200 || !strings.Contains(string(body), "VTTctl admin") || resp.Header.Get("X-Frame-Options") != "DENY" {
		t.Errorf("page: %d %q", resp.StatusCode, resp.Header)
	}
	_, out := f.do(t, http.MethodGet, "/admin/api/actions", nil)
	ids := map[string]bool{}
	for _, a := range out["actions"].([]any) {
		ids[a.(map[string]any)["id"].(string)] = true
	}
	for _, want := range []string{"start", "stop", "restart", "reload", "download", "build", "upgrade", "default", "cleanup", "backup", "restore", "backup-delete", "config-set", "logs", "info", "status"} {
		if !ids[want] {
			t.Errorf("catalog misses %s", want)
		}
	}
	for _, want := range []string{"restoredev", "dev-import", "dev-promote", "troubleshoot", "self-update", "system-reboot", "service-install", "cloudflare-set", "term-attach"} {
		if !ids[want] {
			t.Errorf("catalog misses %s", want)
		}
	}
	if code, o := f.do(t, http.MethodGet, "/admin/api/overview", nil); code != 200 || o["ok"] != true {
		t.Errorf("overview %d %v", code, o)
	}
}

func TestChosenPasswordNeverInArgv(t *testing.T) {
	f := newFixture(t)
	const pw = "correct horse battery staple"
	for _, c := range []struct{ action, cmd string }{{"admin-password", "admin"}, {"backup-password-set", "backup"}} {
		f.jobs.finishAll()
		if code, out := startJob(t, f, c.action, map[string]string{"password": pw}, ""); code != http.StatusAccepted {
			t.Fatalf("%s: %d %v", c.action, code, out)
		}
		got := f.jobs.started[len(f.jobs.started)-1]
		file := filepath.Join(f.srv.Secrets, got.id+".newpassword")
		if want := []string{c.cmd, "password", "--password-file", file}; strings.Join(got.args, " ") != strings.Join(want, " ") {
			t.Errorf("args %q, want %q", got.args, want)
		}
		if strings.Contains(strings.Join(got.args, " ")+got.title, "horse") {
			t.Errorf("password in argv or title: %q %q", got.args, got.title)
		}
		info, err := os.Stat(file)
		if err != nil || info.Mode().Perm() != 0o600 {
			t.Fatalf("password file: %v %v", info, err)
		}
		if b, _ := os.ReadFile(file); string(b) != pw+"\n" {
			t.Errorf("password file holds %q (spaces must be kept)", b)
		}
	}
	for _, bad := range []string{"short", strings.Repeat("x", 129), "fifteen chars!!\nx"} {
		f.jobs.finishAll()
		if code, _ := startJob(t, f, "admin-password", map[string]string{"password": bad}, ""); code != http.StatusBadRequest {
			t.Errorf("accepted password %q", bad)
		}
	}
}

func TestPreview(t *testing.T) {
	f := newFixture(t)
	body, _ := json.Marshal(map[string]any{"action": "download", "params": map[string]string{"url": "https://r.example/FoundryVTT-13.351.zip?verify=secret-token"}})
	code, out := f.do(t, http.MethodPost, "/admin/api/preview", body)
	if code != http.StatusOK || out["command"] != "vttctl -y download --url-file <private url file>" {
		t.Fatalf("download preview: %d %v", code, out)
	}
	if strings.Contains(fmt.Sprint(out), "secret-token") {
		t.Error("preview leaks the URL")
	}
	entries, _ := os.ReadDir(f.srv.Secrets)
	if len(entries) != 0 || len(f.jobs.started) != 0 {
		t.Errorf("preview wrote %d files or started %d jobs", len(entries), len(f.jobs.started))
	}
	body, _ = json.Marshal(map[string]any{"action": "clean-all"})
	if code, out := f.do(t, http.MethodPost, "/admin/api/preview", body); code != 200 || out["confirm"] != "clean-all" || out["danger"] != true || out["warning"] == "" {
		t.Errorf("clean-all preview: %d %v", code, out)
	}
	body, _ = json.Marshal(map[string]any{"action": "traefik-setup", "params": map[string]string{"mode": "managed", "hostname": "vtt --mode=off"}})
	if code, _ := f.do(t, http.MethodPost, "/admin/api/preview", body); code != http.StatusBadRequest {
		t.Errorf("flag injection accepted: %d", code)
	}
	body, _ = json.Marshal(map[string]any{"action": "traefik-setup", "params": map[string]string{"mode": "everything"}})
	if code, _ := f.do(t, http.MethodPost, "/admin/api/preview", body); code != http.StatusBadRequest {
		t.Errorf("bad choice accepted: %d", code)
	}
	req, _ := http.NewRequest(http.MethodPost, f.ts.URL+"/admin/api/preview", strings.NewReader("{}"))
	if resp, err := http.DefaultClient.Do(req); err != nil || resp.StatusCode != http.StatusForbidden {
		t.Errorf("preview without the CSRF header: %v %v", resp, err)
	}
}
