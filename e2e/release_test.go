//go:build e2e

package e2e

import (
	"archive/zip"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/assets"
	"github.com/llozanos81/vttctl/internal/foundry"
)

// release is one FoundryVTT version used by the tests.
type release struct {
	Version string
	Major   int
	Zip     string // path to the zip
	Real    bool
}

// fakeMain is a tiny FoundryVTT stand-in: it serves /api/status like the
// real server and records each start in the user-data volume.
const fakeMain = `const http = require("http"), fs = require("fs"), path = require("path");
const { release } = require("./package.json");
const version = release.generation + "." + release.build;
let dataPath = "/home/foundry/userdata";
for (const a of process.argv) if (a.startsWith("--dataPath=")) dataPath = a.slice(11);
fs.mkdirSync(path.join(dataPath, "Logs"), { recursive: true });
fs.appendFileSync(path.join(dataPath, "Logs", "fake-starts.log"), version + "\n");
http.createServer((req, res) => {
  if (req.url === "/api/status") {
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ active: false, version }));
    return;
  }
  if (req.url === "/license") {
    res.setHeader("Content-Type", "text/html");
    res.end("<!DOCTYPE html><title>Foundry Virtual Tabletop</title><h1>License</h1>");
    return;
  }
  res.statusCode = 302; res.setHeader("Location", "/license"); res.end();
}).listen(30000, () => console.log("fake FoundryVTT " + version + " listening on 30000"));
`

// fakeZip writes a Node.js-build-shaped zip for version: v9-v12 keep the
// app under resources/app/, v13+ at the root.
func fakeZip(t *testing.T, dir, version string, major int) string {
	t.Helper()
	path := filepath.Join(dir, "FoundryVTT-Node-"+version+".zip")
	f, err := os.Create(path)
	if err != nil {
		t.Fatal(err)
	}
	zw := zip.NewWriter(f)
	app := "resources/app/"
	if major >= 13 {
		app = ""
	}
	// Like the real v9 release, "version" may omit the build number; the
	// release block carries it.
	pkgVersion := version + ".0"
	if major == 9 {
		pkgVersion = "9.0.0"
	}
	build := strings.SplitN(version, ".", 2)[1]
	files := map[string]string{
		app + "package.json":                     fmt.Sprintf(`{"name":"foundryvtt","version":"%s","release":{"generation":%d,"build":%s},"main":"main.js"}`, pkgVersion, major, build),
		app + "main.js":                          fakeMain,
		app + "license.html":                     "<html></html>",
		app + "templates/setup/setup-menu.hbs":   `<button data-action="update" data-tooltip="Update"></button>`,
		app + "templates/setup/update-notes.hbs": `<button type="button" class="bright" data-action="update"></button>`,
		app + "public/lang/en.json":              `{"SETUP.UpdateHint":"Update"}`,
	}
	for name, body := range files {
		w, err := zw.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := io.WriteString(w, body); err != nil {
			t.Fatal(err)
		}
	}
	if err := zw.Close(); err != nil {
		t.Fatal(err)
	}
	if err := f.Close(); err != nil {
		t.Fatal(err)
	}
	return path
}

// supportedMajors are the majors in the embedded foundryvtt.json.
func supportedMajors(t *testing.T) []int {
	t.Helper()
	tmp := filepath.Join(t.TempDir(), "foundryvtt.json")
	b, err := fsRead("FoundryVTT/foundryvtt.json")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(tmp, b, 0o644); err != nil {
		t.Fatal(err)
	}
	compat, err := foundry.LoadCompat(tmp)
	if err != nil {
		t.Fatal(err)
	}
	var majors []int
	for m := range compat {
		majors = append(majors, m)
	}
	sort.Ints(majors)
	return majors
}

func fsRead(name string) ([]byte, error) {
	f, err := assets.Home().Open(name)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	return io.ReadAll(f)
}

var zipRe = regexp.MustCompile(`^FoundryVTT(?:-Node|-Linux)?-(\d+)\.(\d+)\.zip$`)

// releases picks, for every major to test, the newest real zip in
// VTTCTL_E2E_ZIPS or else a generated fake.
func releases(t *testing.T, work string) []release {
	t.Helper()
	majors := supportedMajors(t)
	if only := os.Getenv("VTTCTL_E2E_MAJORS"); only != "" {
		var picked []int
		for _, s := range strings.Split(only, ",") {
			m, err := strconv.Atoi(strings.TrimSpace(s))
			if err != nil {
				t.Fatalf("VTTCTL_E2E_MAJORS: %v", err)
			}
			picked = append(picked, m)
		}
		sort.Ints(picked)
		majors = picked
	}
	real := map[int]release{}
	if dir := os.Getenv("VTTCTL_E2E_ZIPS"); dir != "" {
		entries, err := os.ReadDir(dir)
		if err != nil {
			t.Fatalf("VTTCTL_E2E_ZIPS: %v", err)
		}
		for _, e := range entries {
			m := zipRe.FindStringSubmatch(e.Name())
			if m == nil {
				continue
			}
			major, _ := strconv.Atoi(m[1])
			v := m[1] + "." + m[2]
			if cur, ok := real[major]; !ok || foundry.Compare(v, cur.Version) > 0 {
				real[major] = release{Version: v, Major: major, Zip: filepath.Join(dir, e.Name()), Real: true}
			}
		}
		for m := range real {
			if !contains(supportedMajors(t), m) {
				t.Logf("skipping real zip for v%d: not in foundryvtt.json (unsupported major)", m)
				delete(real, m)
			}
		}
	}
	fakes := filepath.Join(work, "fake-releases")
	if err := os.MkdirAll(fakes, 0o755); err != nil {
		t.Fatal(err)
	}
	var out []release
	for _, m := range majors {
		if r, ok := real[m]; ok {
			out = append(out, r)
			continue
		}
		v := fmt.Sprintf("%d.900", m)
		out = append(out, release{Version: v, Major: m, Zip: fakeZip(t, fakes, v, m)})
	}
	return out
}

func contains(xs []int, x int) bool {
	for _, v := range xs {
		if v == x {
			return true
		}
	}
	return false
}

// stage links (or copies) a release zip into downloads/ and extracts it
// with vttctl. Linking saves disk space with real, large releases.
func (e *env) stage(r release) {
	e.t.Helper()
	dst := filepath.Join(e.home, "downloads", filepath.Base(r.Zip))
	if os.Link(r.Zip, dst) == nil {
		e.ok("extract", r.Version)
		return
	}
	in, err := os.Open(r.Zip)
	if err != nil {
		e.t.Fatal(err)
	}
	defer in.Close()
	out, err := os.Create(dst)
	if err != nil {
		e.t.Fatal(err)
	}
	if _, err := io.Copy(out, in); err != nil {
		e.t.Fatal(err)
	}
	if err := out.Close(); err != nil {
		e.t.Fatal(err)
	}
	e.ok("extract", r.Version)
}
