//go:build e2e

package e2e

import (
	"archive/tar"
	"bytes"
	"crypto/md5" //nolint:gosec // test checksum
	"encoding/hex"
	"fmt"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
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

	t.Run("install", func(t *testing.T) {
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
		first := rels[0]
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
	})
	if t.Failed() {
		return
	}

	t.Run("upgrades", func(t *testing.T) {
		e.t = t
		prev := rels[0]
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
		if out, err := md5sum.CombinedOutput(); err != nil {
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
		if os.Getenv("VTTCTL_E2E_JSDOM") != "" {
			e.jsdom(t)
		}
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

// jsdom drives the real /admin page in jsdom (optional, needs node).
func (e *env) jsdom(t *testing.T) {
	script := filepath.Join(repoRoot(t), "e2e", "testdata", "admin_page.js")
	cmd := exec.Command("node", script)
	cmd.Env = append(os.Environ(),
		"JSDOM_DIR="+os.Getenv("VTTCTL_E2E_JSDOM"),
		"ADMIN_URL="+e.url("/admin/"),
		"ADMIN_PW="+e.adminPW,
		"WORK="+e.work,
	)
	out, err := cmd.CombinedOutput()
	t.Logf("jsdom:\n%s", out)
	if err != nil {
		t.Errorf("jsdom admin page test failed: %v", err)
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
