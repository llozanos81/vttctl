package foundry

import (
	"archive/zip"
	"io/fs"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

type entry struct {
	name, body string
	mode       fs.FileMode
}

// MakeZip writes a zip with the given entries.
func makeZip(t *testing.T, entries ...entry) string {
	t.Helper()
	p := filepath.Join(t.TempDir(), "release.zip")
	f, err := os.Create(p)
	if err != nil {
		t.Fatal(err)
	}
	zw := zip.NewWriter(f)
	for _, e := range entries {
		h := &zip.FileHeader{Name: e.name, Method: zip.Deflate}
		mode := e.mode
		if mode == 0 {
			mode = 0o644
		}
		h.SetMode(mode)
		w, err := zw.CreateHeader(h)
		if err != nil {
			t.Fatal(err)
		}
		w.Write([]byte(e.body))
	}
	if err := zw.Close(); err != nil {
		t.Fatal(err)
	}
	f.Close()
	return p
}

const pkg = `{"name":"foundryvtt","version":"13.346.0"}`

func TestVersions(t *testing.T) {
	if v, err := Normalize("13.346.0"); err != nil || v != "13.346" {
		t.Errorf("Normalize: %s %v", v, err)
	}
	for _, bad := range []string{"13", "x.1", "1.2.3.4", ""} {
		if _, err := Normalize(bad); err == nil {
			t.Errorf("Normalize(%q) accepted", bad)
		}
	}
	vs := []string{"13.346", "9.280", "11.315", "13.33"}
	Sort(vs)
	if !reflect.DeepEqual(vs, []string{"9.280", "11.315", "13.33", "13.346"}) {
		t.Errorf("Sort: %v", vs)
	}
	v, d := ParseBackupName("foundry_userdata_13.346-20260102.tar.gz")
	if v != "13.346" || d != "20260102" {
		t.Errorf("ParseBackupName: %s %s", v, d)
	}
	if v, d := ParseBackupName("random.tar"); v != "" || d != "" {
		t.Errorf("ParseBackupName(random): %s %s", v, d)
	}
}

func TestInspectZip(t *testing.T) {
	node := makeZip(t, entry{name: "package.json", body: pkg}, entry{name: "client/x.js"})
	r, err := InspectZip(node)
	if err != nil || r.Version != "13.346" || r.Electron {
		t.Fatalf("node: %+v %v", r, err)
	}
	if ZipName(r, "https://x") != "FoundryVTT-Node-13.346.zip" {
		t.Errorf("node name %s", ZipName(r, ""))
	}
	electron := makeZip(t, entry{name: "resources/app/package.json", body: `{"name":"FoundryVTT","version":"12.331"}`}, entry{name: "foundryvtt", mode: 0o755})
	r, err = InspectZip(electron)
	if err != nil || r.Version != "12.331" || !r.Electron {
		t.Fatalf("electron: %+v %v", r, err)
	}
	for name, p := range map[string]string{
		"windows":    makeZip(t, entry{name: "resources/app/package.json", body: pkg}, entry{name: "FoundryVTT.exe"}),
		"no package": makeZip(t, entry{name: "client/x.js"}),
		"not foundry": makeZip(t, entry{name: "package.json", body: `{"name":"left-pad","version":"1.0.0"}`},
			entry{name: "client/x.js"}),
		"no dirs": makeZip(t, entry{name: "package.json", body: pkg}),
	} {
		if _, err := InspectZip(p); err == nil {
			t.Errorf("%s: accepted", name)
		}
	}
}

func TestExtractRejectsZipSlip(t *testing.T) {
	for _, bad := range []entry{
		{name: "../evil.txt", body: "x"},
		{name: "a/../../evil.txt", body: "x"},
		{name: "/etc/evil", body: "x"},
		{name: "link", body: "../../etc/passwd", mode: fs.ModeSymlink | 0o777},
		{name: "link2", body: "/etc/passwd", mode: fs.ModeSymlink | 0o777},
	} {
		dest := filepath.Join(t.TempDir(), "out")
		if err := Extract(makeZip(t, bad), dest); err == nil {
			t.Errorf("%s: extracted", bad.name)
		}
	}
}

func TestExtractAndValidate(t *testing.T) {
	z := makeZip(t,
		entry{name: "package.json", body: pkg},
		entry{name: "client/"},
		entry{name: "client/x.js", body: "ok"},
		entry{name: "bin/run", body: "#!", mode: 0o755},
		entry{name: "lib/libx.so", body: "elf"},
		entry{name: "lib/libx.so.1", body: "libx.so", mode: fs.ModeSymlink | 0o777},
	)
	dest := filepath.Join(t.TempDir(), "13.346")
	if err := Extract(z, dest); err != nil {
		t.Fatal(err)
	}
	if v, err := ValidateApp(dest); err != nil || v != "13.346" {
		t.Errorf("ValidateApp: %s %v", v, err)
	}
	if info, _ := os.Stat(filepath.Join(dest, "bin/run")); info.Mode().Perm()&0o100 == 0 {
		t.Errorf("exec bit lost: %v", info.Mode())
	}
	if target, err := os.Readlink(filepath.Join(dest, "lib/libx.so.1")); err != nil || target != "libx.so" {
		t.Errorf("symlink: %s %v", target, err)
	}
}

func TestCompatAndListing(t *testing.T) {
	dir := t.TempDir()
	os.WriteFile(filepath.Join(dir, "foundryvtt.json"), []byte(`{"foundryvtt":[{"version":"12.xxx","nodejs":"20.x.x","alpine":"3.20"},{"version":"13.xxx","nodejs":"22.x.x","alpine":"3.22"}]}`), 0o644)
	c, err := LoadCompat(filepath.Join(dir, "foundryvtt.json"))
	if err != nil || c[12].Alpine != "3.20" || c[13].NodeJS != "22.x.x" {
		t.Fatalf("%+v %v", c, err)
	}
	for _, d := range []string{"13.346", "9.280", "templates", "12.331.1"} {
		os.Mkdir(filepath.Join(dir, d), 0o755)
	}
	got, _ := ExtractedVersions(dir)
	if !reflect.DeepEqual(got, []string{"9.280", "12.331.1", "13.346"}) {
		t.Errorf("ExtractedVersions: %v", got)
	}
	for _, n := range []string{"FoundryVTT-13.346.zip", "FoundryVTT-Node-12.331.zip", "other.zip"} {
		os.WriteFile(filepath.Join(dir, n), nil, 0o644)
	}
	got, _ = DownloadedVersions(dir)
	if !reflect.DeepEqual(got, []string{"12.331", "13.346"}) {
		t.Errorf("DownloadedVersions: %v", got)
	}
	if p, err := FindZip(dir, "12.331"); err != nil || !strings.HasSuffix(p, "FoundryVTT-Node-12.331.zip") {
		t.Errorf("FindZip: %s %v", p, err)
	}
}

func TestShippedCompatTable(t *testing.T) {
	c, err := LoadCompat(filepath.Join("..", "..", "assets", "home", "FoundryVTT", "foundryvtt.json"))
	if err != nil {
		t.Fatal(err)
	}
	for _, m := range []int{9, 10, 11, 12, 13} {
		if _, ok := c[m]; !ok {
			t.Errorf("major %d missing from foundryvtt.json", m)
		}
	}
}

func TestParsePackageJSONUsesReleaseBlock(t *testing.T) {
	for body, want := range map[string]string{
		// Real v9.280: "version" carries no build number.
		`{"name":"foundryvtt","version":"9.0.0","release":{"generation":9,"build":280}}`:     "9.280",
		`{"name":"foundryvtt","version":"14.371.0","release":{"generation":14,"build":371}}`: "14.371",
		`{"name":"foundryvtt","version":"13.346.0"}`:                                         "13.346",
	} {
		got, err := ParsePackageJSON([]byte(body))
		if err != nil || got != want {
			t.Errorf("ParsePackageJSON(%s) = %q, %v; want %q", body, got, err, want)
		}
	}
}

func TestCheckRestore(t *testing.T) {
	compat := map[int]Compat{
		11: {Major: 11, MigratesFrom: 9}, 12: {Major: 12, MigratesFrom: 10},
		13: {Major: 13, MigratesFrom: 11}, 14: {Major: 14, MigratesFrom: 12},
	}
	for _, c := range []struct {
		newest, oldest, target string
		ok                     bool
	}{
		{"12.343", "12.343", "12.343", true},  // same version
		{"12.343", "11.315", "13.351", true},  // newer, within two generations
		{"12.343", "12.331", "14.371", true},  // v14 migrates v12
		{"13.351", "13.351", "12.343", false}, // never downgrade
		{"13.351", "13.351", "13.345", false}, // not even within a generation
		{"11.315", "9.280", "12.343", false},  // v9 worlds are too old for v12
		{"11.315", "9.280", "11.315", true},   // ... but v11 migrates them
		{"", "", "13.351", true},              // unknown: no check
		{"12.343", "12.343", "15.100", false}, // unsupported major
	} {
		err := CheckRestore(compat, c.newest, c.oldest, c.target)
		if (err == nil) != c.ok {
			t.Errorf("CheckRestore(%s, %s -> %s) = %v", c.newest, c.oldest, c.target, err)
		}
	}
}

func TestLoadCompatMigratesFrom(t *testing.T) {
	p := filepath.Join(t.TempDir(), "f.json")
	os.WriteFile(p, []byte(`{"foundryvtt":[{"version":"13.xxx","nodejs":"22.x.x","alpine":"3.22"},{"version":"14.xxx","nodejs":"24.x.x","alpine":"3.24","migratesFrom":11}]}`), 0o644)
	c, err := LoadCompat(p)
	if err != nil || c[13].MigratesFrom != 11 || c[14].MigratesFrom != 11 {
		t.Errorf("%+v %v", c, err)
	}
}
