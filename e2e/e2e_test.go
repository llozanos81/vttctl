//go:build e2e

package e2e

import (
	"archive/tar"
	"bytes"
	"crypto/md5" //nolint:gosec // test checksum
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"
)

const worldScript = `set -e
d=/home/foundry/userdata/Data/worlds/e2e
mkdir -p "$d"
head -c 2000000 /dev/urandom > "$d/blob.bin"
echo "{\"id\":\"e2e\",\"coreVersion\":\"$1\"}" > "$d/world.json"
md5sum "$d/blob.bin" | cut -d' ' -f1`

const worldSum = `md5sum /home/foundry/userdata/Data/worlds/e2e/blob.bin | cut -d' ' -f1`

func TestEndToEnd(t *testing.T) {
	e := setup(t)
	rels := releases(t, e.work)
	if len(rels) == 0 {
		t.Fatal("no releases to test")
	}
	for _, r := range rels {
		kind := "fake"
		if r.Real {
			kind = "real"
		}
		t.Logf("release %s (%s)", r.Version, kind)
	}
	e.adminPW = "admin-" + randHex(8)
	e.backupsPW = "backups-" + randHex(8)
	var worldMD5 string

	// The install is the base of every group, so it always runs, even with
	// -run TestEndToEnd/<group>. Without the upgrades group it installs the
	// newest release directly.
	first := rels[0]
	if !selected(t, "upgrades") {
		first = rels[len(rels)-1]
	}
	install := func(t *testing.T) {
		t.Logf("install: FoundryVTT %s", first.Version)
		e.t = t
		out := e.ok("-y", "validate")
		for _, want := range []string{"Backups page login created", "Admin interface login created", "Validation complete"} {
			if !strings.Contains(out, want) {
				t.Errorf("validate output misses %q:\n%s", want, out)
			}
		}
		e.ok("config", "set", fmt.Sprintf("NGINX_PROD_PORT=%d", e.prodPort), fmt.Sprintf("PUBLIC_PROD_PORT=%d", e.prodPort),
			fmt.Sprintf("NGINX_DEV_PORT=%d", e.devPort), "TIMEZONE=America/Mexico_City")
		if _, err := e.vttctl(e.adminPW+"\n", "admin", "password", "--stdin"); err != nil {
			t.Fatal(err)
		}
		if _, err := e.vttctl(e.backupsPW+"\n", "backup", "password", "--stdin"); err != nil {
			t.Fatal(err)
		}
		e.stage(first)
		e.ok("build", first.Version)
		e.mustDocker("builder", "prune", "-af")
		if !strings.Contains(e.ok("config"), "DEFAULT_VER="+first.Version) {
			t.Error("first build did not set DEFAULT_VER")
		}
		e.ok("start")
		e.waitRunning(first.Version)
		worldMD5 = strings.TrimSpace(e.appExec(worldScript, first.Version))
		if tz := strings.TrimSpace(e.appExec("date +%Z")); tz != "CST" && tz != "CDT" {
			t.Errorf("TIMEZONE not applied in the image: %q", tz)
		}
		if uid := strings.TrimSpace(e.appExec("id -u")); uid != "3000" {
			t.Errorf("app runs as uid %s", uid)
		}
	}
	install(t)
	if t.Failed() {
		return
	}

	t.Run("upgrades", func(t *testing.T) {
		e.t = t
		prev := first
		// Worlds only migrate when launched: jumping more than two
		// generations past them is refused.
		for _, r := range rels[1:] {
			if r.Major >= prev.Major+3 {
				out, err := e.vttctl("", "-y", "upgrade", r.Version)
				if err == nil || !strings.Contains(out, "only migrates data from") {
					t.Errorf("upgrade %s -> %s with unlaunched worlds: %v\n%s", prev.Version, r.Version, err, out)
				}
				break
			}
		}
		for _, r := range rels[1:] {
			e.stage(r)
			out := e.ok("-y", "upgrade", r.Version)
			// Real releases are large: drop the build cache after each build.
			e.mustDocker("builder", "prune", "-af")
			if !strings.Contains(out, r.Version) {
				t.Errorf("upgrade %s output:\n%s", r.Version, out)
			}
			e.waitRunning(r.Version)
			launchWorld(e, r.Version)
			if got := strings.TrimSpace(e.appExec(worldSum)); got != worldMD5 {
				t.Fatalf("world data changed by the upgrade %s -> %s: %s != %s", prev.Version, r.Version, got, worldMD5)
			}
			if strings.Contains(e.appExec("ls /home/foundry/vtt"), "chrome-sandbox") {
				t.Errorf("%s: image ships the Electron desktop runtime", r.Version)
			}
			if r.Major >= 11 {
				patched := e.appExec("cat /home/foundry/vtt/resources/app/templates/setup/setup-menu.hbs /home/foundry/vtt/resources/app/templates/setup/update-notes.hbs /home/foundry/vtt/templates/setup/setup-menu.hbs /home/foundry/vtt/templates/setup/update-notes.hbs 2>/dev/null || true")
				if strings.Contains(patched, `data-action="update"`) {
					t.Errorf("v%d: update button not disabled:\n%s", r.Major, patched)
				}
			}
			// Going back is refused; the old version can then be deleted.
			if out, err := e.vttctl("", "-y", "upgrade", prev.Version); err == nil {
				t.Errorf("downgrade accepted:\n%s", out)
			}
			e.ok("-y", "cleanup", prev.Version)
			if strings.Contains(e.mustDocker("image", "ls", "--format", "{{.Tag}}", "foundryvtt"), prev.Version) {
				t.Errorf("cleanup left image foundryvtt:%s", prev.Version)
			}
			prev = r
		}
	})
	if t.Failed() {
		return
	}
	current := rels[len(rels)-1]

	t.Run("cli-operations", func(t *testing.T) {
		e.t = t
		for _, cmd := range [][]string{{"info"}, {"status"}, {"web"}, {"reload"}, {"logs", "--tail", "20"}, {"backup", "list"}} {
			e.ok(cmd...)
		}
		e.waitRunning(current.Version)
		out := e.ok("-y", "backup", "--stop")
		if !strings.Contains(out, "created") {
			t.Errorf("backup output:\n%s", out)
		}
		e.waitRunning(current.Version)
		files, _ := filepath.Glob(filepath.Join(e.home, "backups", "FoundryVTT", "foundry_userdata_"+current.Version+"-*.tar"))
		if len(files) != 1 {
			t.Fatalf("backups: %v", files)
		}
		md5sum := exec.Command("md5sum", "-c", filepath.Base(files[0])+".md5")
		md5sum.Dir = filepath.Dir(files[0])
		if out, err := combined(time.Minute, t.Logf, md5sum); err != nil {
			t.Errorf("md5 sidecar: %v %s", err, out)
		}
		// The backup records the FoundryVTT and world versions.
		if out := e.ok("backup", "inspect", filepath.Base(files[0])); !strings.Contains(out, "FoundryVTT:   "+current.Version) ||
			!strings.Contains(out, "e2e") || !strings.Contains(out, "Restore into: "+current.Version) {
			t.Errorf("backup inspect:\n%s", out)
		}
		exists := func(world string) bool {
			return strings.TrimSpace(e.appExec("test -f /home/foundry/userdata/Data/worlds/"+world+"/world.json && echo yes || true")) == "yes"
		}
		// Foreign archive with ./ prefix restored through restore-tar: it
		// replaces the user data.
		foreign := filepath.Join(e.work, "foreign.tar")
		writeTar(t, foreign, map[string]string{"./Data/worlds/foreign/world.json": `{"id":"foreign"}`})
		e.ok("-y", "restore-tar", foreign)
		e.waitRunning(current.Version)
		owner := strings.TrimSpace(e.appExec("stat -c %u:%g /home/foundry/userdata/Data/worlds/foreign/world.json"))
		if owner != "3000:3000" {
			t.Errorf("restored owner %s", owner)
		}
		if exists("e2e") {
			t.Error("restore kept the previous worlds")
		}
		// --merge keeps the current files.
		second := filepath.Join(e.work, "second.tar")
		writeTar(t, second, map[string]string{"Data/worlds/second/world.json": `{"id":"second"}`})
		e.ok("-y", "restore-tar", "--merge", second)
		e.waitRunning(current.Version)
		if !exists("foreign") || !exists("second") {
			t.Error("--merge lost data")
		}
		// Data from a newer FoundryVTT is refused before anything changes.
		newer := filepath.Join(e.work, "newer.tar")
		writeTar(t, newer, map[string]string{"Data/worlds/newer/world.json": `{"id":"newer","coreVersion":"99.1"}`})
		if out, err := e.vttctl("", "-y", "restore-tar", newer); err == nil || !strings.Contains(out, "cannot downgrade") {
			t.Errorf("newer data accepted: %v\n%s", err, out)
		}
		// An unsafe entry halfway through rolls the volume back.
		bad := filepath.Join(e.work, "bad.tar")
		writeTarOrdered(t, bad, [][2]string{
			{"Data/worlds/bad/world.json", `{"id":"bad"}`},
			{"Data/../../escape", "x"},
		})
		if out, err := e.vttctl("", "-y", "restore-tar", bad); err == nil || !strings.Contains(out, "unsafe path") {
			t.Errorf("unsafe archive: %v\n%s", err, out)
		}
		e.waitRunning(current.Version)
		if exists("bad") || !exists("foreign") || !exists("second") {
			t.Error("failed restore was not rolled back")
		}
		// Restoring the vttctl backup brings the original world back.
		e.ok("-y", "restore", filepath.Base(files[0]))
		e.waitRunning(current.Version)
		if got := strings.TrimSpace(e.appExec(worldSum)); got != worldMD5 || exists("foreign") {
			t.Errorf("restore of %s: world %q, foreign present %v", filepath.Base(files[0]), got, exists("foreign"))
		}
		// /backups needs its own login.
		if r := e.request(http.MethodGet, "/backups/", "", "", nil, nil); r.code != 401 {
			t.Errorf("/backups without login: %d", r.code)
		}
		if r := e.request(http.MethodGet, "/backups/"+filepath.Base(files[0]), "admin", e.backupsPW, nil, nil); r.code != 200 {
			t.Errorf("backup download: %d", r.code)
		}
	})

	t.Run("admin-web", func(t *testing.T) {
		e.t = t
		if r := e.request(http.MethodGet, "/admin/", "admin", e.backupsPW, nil, nil); r.code != 401 {
			t.Errorf("/admin with the backups password: %d", r.code)
		}
		page := e.request(http.MethodGet, "/admin/", "admin", e.adminPW, nil, nil)
		if page.code != 200 || !bytes.Contains(page.body, []byte("VTTctl admin")) {
			t.Fatalf("/admin: %d", page.code)
		}
		if r := e.admin(http.MethodGet, "/overview", nil); r.code != 200 || r.json["defaultVersion"] != current.Version {
			t.Errorf("overview: %d %s", r.code, r.body)
		}
		if log := e.mustJob("info", nil, ""); !strings.Contains(log, "is running") {
			t.Errorf("info job log:\n%s", log)
		}
		// The job container must report the Docker host's OS (here the
		// Docker-in-Docker container), read from the mounted os-release.
		daemonOS := strings.TrimSpace(e.mustDocker("info", "--format", "{{.OperatingSystem}}"))
		if log := e.mustJob("status", nil, ""); !strings.Contains(log, strings.Fields(daemonOS)[0]) {
			t.Errorf("status job OS does not match the daemon host (%s):\n%s", daemonOS, log)
		}

		// Resumable upload of a backup, then restore it from the web.
		name := "foundry_userdata_" + current.Version + "-20200101.tar"
		archive := filepath.Join(e.work, name)
		writeTar(t, archive, map[string]string{
			"source/Data/worlds/uploaded/world.json": `{"id":"uploaded"}`,
			"source/Data/worlds/uploaded/blob.bin":   strings.Repeat("vttctl", 600000),
		})
		data, _ := os.ReadFile(archive)
		const chunk = 1 << 20
		put := func(off int) httpResult {
			end := min(off+chunk, len(data))
			return e.admin(http.MethodPut, fmt.Sprintf("/uploads/%s?offset=%d&total=%d", name, off, len(data)), data[off:end])
		}
		if r := put(0); r.code != 200 {
			t.Fatalf("first chunk: %d %s", r.code, r.body)
		}
		if r := put(0); r.code != http.StatusConflict { // retried chunk
			t.Errorf("duplicate chunk: %d", r.code)
		}
		st := e.admin(http.MethodGet, "/uploads/"+name, nil)
		for off := int(st.json["size"].(float64)); off < len(data); off += chunk {
			if r := put(off); r.code != 200 {
				t.Fatalf("chunk at %d: %d %s", off, r.code, r.body)
			}
		}
		done := e.admin(http.MethodPost, fmt.Sprintf("/uploads/%s/complete?total=%d", name, len(data)), []byte{})
		sum := md5.Sum(data) //nolint:gosec // test
		if done.code != 200 || done.json["md5"] != hex.EncodeToString(sum[:]) {
			t.Fatalf("complete: %d %s", done.code, done.body)
		}
		index := e.request(http.MethodGet, "/backups/", "admin", e.backupsPW, nil, nil)
		meta := e.request(http.MethodGet, "/backups/metadata.json", "admin", e.backupsPW, nil, nil)
		if !bytes.Contains(index.body, []byte(name)) || !bytes.Contains(meta.body, []byte("20200101")) {
			t.Errorf("upload not listed on /backups:\n%s\n%s", index.body, meta.body)
		}
		if r := e.admin(http.MethodPost, "/jobs", map[string]any{"action": "restore", "params": map[string]string{"file": name}, "confirm": "nope"}); r.code != 400 {
			t.Errorf("restore without the right confirmation: %d", r.code)
		}
		e.mustJob("restore", map[string]string{"file": name, "backup_first": "true"}, name)
		e.waitRunning(current.Version)
		if got := strings.TrimSpace(e.appExec("cat /home/foundry/userdata/Data/worlds/uploaded/world.json")); got != `{"id":"uploaded"}` {
			t.Errorf("restored world: %q", got)
		}
		// backup_first kept the previous data; restoring it brings the
		// original world back.
		before, _ := filepath.Glob(filepath.Join(e.home, "backups", "FoundryVTT", "*.before-restore.tar"))
		if len(before) != 1 {
			t.Fatalf("before-restore backups: %v", before)
		}
		ov := e.admin(http.MethodGet, "/overview", nil)
		if !bytes.Contains(ov.body, []byte(`"targets":["`+current.Version+`"]`)) {
			t.Errorf("overview lacks restore targets:\n%s", ov.body)
		}
		e.mustJob("restore", map[string]string{"file": filepath.Base(before[0])}, filepath.Base(before[0]))
		e.waitRunning(current.Version)
		if got := strings.TrimSpace(e.appExec(worldSum)); got != worldMD5 {
			t.Errorf("restoring the before-restore backup: %q", got)
		}

		// Settings, backup and delete from the web.
		e.mustJob("config-set", map[string]string{"DOMAIN": "example.test"}, "")
		if !strings.Contains(e.ok("config"), "DOMAIN=example.test") {
			t.Error("config-set job did not update .env")
		}
		e.mustJob("backup", nil, "")
		e.mustJob("backup-delete", map[string]string{"file": name}, name)
		if _, err := os.Stat(filepath.Join(e.home, "backups", "FoundryVTT", name)); err == nil {
			t.Error("backup-delete left the file")
		}

		// Restart from the web: nginx and the agent restart under the job.
		e.mustJob("restart", nil, "")
		e.waitRunning(current.Version)
		if r := e.admin(http.MethodGet, "/overview", nil); r.code != 200 {
			t.Errorf("admin after restart: %d", r.code)
		}
		if os.Getenv("VTTCTL_E2E_PLAYWRIGHT") != "" {
			e.browser(t)
		}
	})

	t.Run("login-security", func(t *testing.T) {
		e.t = t
		// Security headers, and no version banners.
		r := e.request(http.MethodGet, "/backups/", "admin", e.backupsPW, nil, nil)
		if r.code != 200 || r.header.Get("X-Frame-Options") != "DENY" || !strings.Contains(r.header.Get("Content-Security-Policy"), "frame-ancestors 'none'") ||
			r.header.Get("X-Content-Type-Options") != "nosniff" || r.header.Get("Server") != "nginx" {
			t.Errorf("/backups headers: %d %v", r.code, r.header)
		}
		if r := e.request(http.MethodGet, "/", "", "", nil, nil); r.header.Get("X-Powered-By") != "" || r.header.Get("Server") != "nginx" {
			t.Errorf("/ headers: %v", r.header)
		}

		// A password generated from /admin is never in the job log and can
		// be read once.
		id, state, log := e.jobID("backup-password", nil, "")
		if state != "done" {
			t.Fatalf("backup-password: %s\n%s", state, log)
		}
		sec := e.admin(http.MethodPost, "/jobs/"+id+"/secret", nil)
		pw, _ := sec.json["password"].(string)
		if sec.code != 200 || len(pw) != 20 || strings.Contains(log, pw) {
			t.Fatalf("secret: %d %s\n%s", sec.code, sec.body, log)
		}
		if again := e.admin(http.MethodPost, "/jobs/"+id+"/secret", nil); again.code != 404 {
			t.Errorf("password shown twice: %d", again.code)
		}
		if r := e.request(http.MethodGet, "/backups/", "admin", pw, nil, nil); r.code != 200 {
			t.Errorf("new /backups password: %d", r.code)
		}
		e.backupsPW = pw

		// 5 failed logins lock the address out, even for the right
		// password and on the other login.
		for i := 1; i <= 4; i++ {
			if r := e.request(http.MethodGet, "/admin/", "admin", fmt.Sprintf("wrong-%d", i), nil, nil); r.code != 401 {
				t.Fatalf("failed login %d: %d", i, r.code)
			}
		}
		r = e.request(http.MethodGet, "/admin/", "admin", "wrong-5", nil, nil)
		if r.code != 429 || r.header.Get("Retry-After") != "60" {
			t.Fatalf("5th failed login: %d Retry-After=%q %s", r.code, r.header.Get("Retry-After"), r.body)
		}
		if r := e.request(http.MethodGet, "/admin/", "admin", e.adminPW, nil, nil); r.code != 429 {
			t.Errorf("locked out, right password: %d", r.code)
		}
		if r := e.request(http.MethodGet, "/backups/", "admin", e.backupsPW, nil, nil); r.code != 429 {
			t.Errorf("locked out, /backups: %d", r.code)
		}
		authID := strings.TrimSpace(e.mustDocker("ps", "-q", "--filter", "label=com.docker.compose.project=foundryvtt_prod", "--filter", "label=com.docker.compose.service=auth"))
		if logs, _ := e.docker("logs", authID); !strings.Contains(logs, "locked out for 1m0s") {
			t.Errorf("auth service did not log the lockout:\n%s", logs)
		}
		// The auth service is read-only and has no Docker socket.
		if out := e.mustDocker("inspect", "--format", "{{.HostConfig.ReadonlyRootfs}} {{len .HostConfig.CapDrop}} {{range .Mounts}}{{.Destination}} {{end}}", authID); !strings.HasPrefix(out, "true 1") || strings.Contains(out, "docker.sock") {
			t.Errorf("auth container: %s", out)
		}
		// A restart clears lockouts.
		e.ok("restart")
		e.waitRunning(current.Version)
		if r := e.request(http.MethodGet, "/admin/", "admin", e.adminPW, nil, nil); r.code != 200 {
			t.Errorf("after restart: %d", r.code)
		}
	})

	t.Run("vttctl-upgrade", func(t *testing.T) {
		e.t = t
		// The README way: run install.sh again. It replaces the binary and
		// applies it to the running install. nginx, the login service and
		// the /admin agent must run the new version; FoundryVTT must not
		// restart.
		ids := func() map[string]string {
			m := map[string]string{}
			for _, svc := range []string{"app", "web", "auth", "agent"} {
				m[svc] = strings.TrimSpace(e.mustDocker("ps", "-q", "--no-trunc", "--filter", "label=com.docker.compose.project=foundryvtt_prod", "--filter", "label=com.docker.compose.service="+svc))
				if m[svc] == "" {
					t.Fatalf("%s is not running", svc)
				}
			}
			return m
		}
		before := ids()
		if v := e.admin(http.MethodGet, "/actions", nil).json["version"]; v != "e2e" {
			t.Fatalf("agent version before: %v", v)
		}

		mirror := filepath.Join(e.work, "mirror")
		asset := "vttctl_linux_" + runtime.GOARCH
		build := exec.Command("go", "build", "-o", filepath.Join(mirror, asset), "-ldflags", "-X main.version=e2e-upgraded", "./cmd/vttctl")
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

		cmd := exec.Command("sh", filepath.Join(repoRoot(t), "install.sh"))
		cmd.Env = append(e.environ(), "VTTCTL_DOWNLOAD_URL="+srv.URL, "PREFIX="+filepath.Dir(e.bin), "VTTCTL_HOME="+e.home, "VTTCTL_VERIFY=skip")
		out, err := combined(scriptTimeout, t.Logf, cmd)
		if err != nil {
			t.Fatalf("install.sh: %v\n%s", err, out)
		}
		for _, want := range []string{"Upgraded: vttctl e2e (", "-> vttctl e2e-upgraded (", "Applying the upgrade to " + e.home} {
			if !strings.Contains(string(out), want) {
				t.Errorf("install.sh output misses %q:\n%s", want, out)
			}
		}

		after := ids()
		if after["app"] != before["app"] {
			t.Error("upgrading vttctl restarted FoundryVTT")
		}
		if after["web"] != before["web"] {
			t.Error("nginx was recreated although its config did not change")
		}
		for _, svc := range []string{"auth", "agent"} {
			if after[svc] == before[svc] {
				t.Errorf("%s still runs the old vttctl", svc)
			}
		}
		e.waitRunning(current.Version)
		deadline := time.Now().Add(time.Minute)
		var v any
		for time.Now().Before(deadline) {
			if v = e.admin(http.MethodGet, "/actions", nil).json["version"]; v == "e2e-upgraded" {
				break
			}
			time.Sleep(time.Second)
		}
		if v != "e2e-upgraded" {
			t.Errorf("/admin runs vttctl %v, want e2e-upgraded", v)
		}
		if r := e.request(http.MethodGet, "/backups/", "admin", e.backupsPW, nil, nil); r.code != 200 {
			t.Errorf("/backups after the upgrade: %d", r.code)
		}
		// Running it again changes nothing.
		e.ok("refresh")
		if again := ids(); again["auth"] != after["auth"] || again["agent"] != after["agent"] || again["app"] != after["app"] {
			t.Error("a second refresh recreated containers")
		}
	})

	t.Run("admin-features", func(t *testing.T) {
		e.t = t
		t.Run("terminal", func(t *testing.T) { e.t = t; e.adminTerminal(t) })
		t.Run("troubleshoot", func(t *testing.T) { e.t = t; e.adminTroubleshoot(t) })
		t.Run("cloudflare", func(t *testing.T) { e.t = t; e.cloudflareMode(t, current.Version) })
		t.Run("dev", func(t *testing.T) { e.t = t; e.devWorkflow(t, current.Version) })
		t.Run("host-services", func(t *testing.T) { e.t = t; e.hostServices(t) })
		t.Run("self-update", func(t *testing.T) { e.t = t; e.selfUpdateFromMirror(t) })
		t.Run("files-under-home", func(t *testing.T) { e.t = t; e.filesUnderHome(t) })
	})

	t.Run("traefik", func(t *testing.T) {
		e.t = t
		if os.Getenv("VTTCTL_E2E_DOCKER_HOST") != "" {
			t.Skip("needs ports 80 and 443 of a Docker-in-Docker daemon")
		}
		e.traefikExternal(t, current.Version)
		e.traefikManaged(t)
		// Back to plain nginx for the teardown.
		e.ok("--yes", "traefik", "setup", "--mode", "off")
		e.waitRunning(current.Version)
	})

	t.Run("teardown", func(t *testing.T) {
		e.t = t
		e.ok("-y", "clean", "--all")
		if out := e.mustDocker("volume", "ls", "-q"); strings.Contains(out, "foundryvtt_UserData") {
			t.Errorf("clean --all left the volume:\n%s", out)
		}
	})
}

func writeTar(t *testing.T, path string, files map[string]string) {
	t.Helper()
	f, err := os.Create(path)
	if err != nil {
		t.Fatal(err)
	}
	tw := tar.NewWriter(f)
	dirs := map[string]bool{}
	for name, body := range files {
		parts := strings.Split(name, "/")
		for i := 1; i < len(parts); i++ {
			d := strings.Join(parts[:i], "/") + "/"
			if !dirs[d] && d != "./" {
				dirs[d] = true
				if err := tw.WriteHeader(&tar.Header{Name: d, Typeflag: tar.TypeDir, Mode: 0o755}); err != nil {
					t.Fatal(err)
				}
			}
		}
		if err := tw.WriteHeader(&tar.Header{Name: name, Typeflag: tar.TypeReg, Mode: 0o644, Size: int64(len(body))}); err != nil {
			t.Fatal(err)
		}
		if _, err := tw.Write([]byte(body)); err != nil {
			t.Fatal(err)
		}
	}
	if err := tw.Close(); err != nil {
		t.Fatal(err)
	}
	if err := f.Close(); err != nil {
		t.Fatal(err)
	}
}

// browser drives the real /admin page in Chromium with Playwright
// (optional: needs node and VTTCTL_E2E_PLAYWRIGHT).
func (e *env) browser(t *testing.T) {
	script := filepath.Join(repoRoot(t), "e2e", "testdata", "admin_page.js")
	cmd := exec.Command("node", script)
	cmd.Env = append(os.Environ(),
		"PLAYWRIGHT_DIR="+os.Getenv("VTTCTL_E2E_PLAYWRIGHT"),
		"SCREENS="+os.Getenv("VTTCTL_E2E_SCREENS"),
		"ADMIN_URL="+e.url("/admin/"),
		"ADMIN_PW="+e.adminPW,
		"BACKUPS_PW="+e.backupsPW,
		"WORK="+e.work,
	)
	out, err := combined(browserTimeout, t.Logf, cmd)
	t.Logf("browser:\n%s", out)
	if err != nil {
		t.Errorf("browser test of the admin page failed: %v", err)
	}
}

// launchWorld does what FoundryVTT does when a world is launched in a new
// version: it records that version in world.json.
func launchWorld(e *env, version string) {
	e.t.Helper()
	e.appExec(`echo "{\"id\":\"e2e\",\"coreVersion\":\"$1\"}" > /home/foundry/userdata/Data/worlds/e2e/world.json`, version)
}

// writeTarOrdered writes regular files in the given order.
func writeTarOrdered(t *testing.T, path string, files [][2]string) {
	t.Helper()
	f, err := os.Create(path)
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	tw := tar.NewWriter(f)
	for _, nf := range files {
		if err := tw.WriteHeader(&tar.Header{Name: nf[0], Typeflag: tar.TypeReg, Mode: 0o644, Size: int64(len(nf[1]))}); err != nil {
			t.Fatal(err)
		}
		if _, err := tw.Write([]byte(nf[1])); err != nil {
			t.Fatal(err)
		}
	}
	if err := tw.Close(); err != nil {
		t.Fatal(err)
	}
}
