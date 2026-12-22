package backup

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/md5"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/execx"
)

func makeTar(t *testing.T, names ...string) []byte {
	t.Helper()
	var b bytes.Buffer
	tw := tar.NewWriter(&b)
	for _, n := range names {
		h := &tar.Header{Name: n, Mode: 0o644, Typeflag: tar.TypeReg}
		if strings.HasSuffix(n, "/") {
			h.Typeflag, h.Mode = tar.TypeDir, 0o755
		}
		if err := tw.WriteHeader(h); err != nil {
			t.Fatal(err)
		}
	}
	tw.Close()
	return b.Bytes()
}

func writeFile(t *testing.T, dir, name string, data []byte) string {
	t.Helper()
	p := filepath.Join(dir, name)
	if err := os.WriteFile(p, data, 0o644); err != nil {
		t.Fatal(err)
	}
	return p
}

func TestDetectStrip(t *testing.T) {
	dir := t.TempDir()
	var gz bytes.Buffer
	zw := gzip.NewWriter(&gz)
	zw.Write(makeTar(t, "Data/", "Data/worlds/a.db", "Config/options.json"))
	zw.Close()
	cases := map[string]struct {
		data []byte
		want int
		err  bool
	}{
		"vttctl.tar":     {makeTar(t, "source/", "source/Data/", "source/Data/x"), 1, false},
		"plain.tar.gz":   {gz.Bytes(), 0, false},
		"nested.tar":     {makeTar(t, "home/foundry/userdata/Config/options.json"), 3, false},
		"dotslash.tar":   {makeTar(t, "./", "./Data/", "./Data/x"), 0, false},
		"other.tar":      {makeTar(t, "photos/cat.jpg"), 0, true},
		"traversal.tar":  {makeTar(t, "../Data/x"), 0, true},
		"file-named.tar": {makeTar(t, "notes/Data"), 0, true}, // a file called Data is not the root
	}
	for name, tc := range cases {
		got, err := DetectStrip(writeFile(t, dir, name, tc.data))
		if tc.err != (err != nil) || (!tc.err && got != tc.want) {
			t.Errorf("%s: got %d, %v", name, got, err)
		}
	}
	if _, err := DetectStrip(writeFile(t, dir, "x.zip", nil)); err == nil {
		t.Error("zip accepted")
	}
}

func fakeClient(f *execx.Fake) *docker.Client {
	return &docker.Client{Runner: f, Stdout: &bytes.Buffer{}, Stderr: &bytes.Buffer{}}
}

func TestCreateIsAtomicAndHashed(t *testing.T) {
	dir := t.TempDir()
	payload := string(makeTar(t, "source/", "source/Data/x"))
	f := execx.NewFake().On("docker run --rm -v vol:/source:ro "+docker.BusyboxImage+" tar -cf - -C / source", execx.Response{Stdout: payload})
	m := Manifest{FoundryVersion: "13.346", Worlds: []World{{ID: "w1", CoreVersion: "12.343"}}}
	got, err := Create(context.Background(), fakeClient(f), dir, "vol", "foundry_userdata_13.346-20260102.tar", m)
	if err != nil {
		t.Fatal(err)
	}
	data, _ := os.ReadFile(got.Path)
	sum := md5.Sum(data)
	if got.MD5 != hex.EncodeToString(sum[:]) || got.Version != "13.346" || got.Date != "20260102" {
		t.Errorf("%+v", got)
	}
	// The manifest is the first entry, busybox's stream follows it, and it
	// is cached in a .json sidecar.
	tr := tar.NewReader(bytes.NewReader(data))
	var entries []string
	for h, err := tr.Next(); err == nil; h, err = tr.Next() {
		entries = append(entries, h.Name)
	}
	if strings.Join(entries, ",") != ManifestName+",source/,source/Data/x" {
		t.Errorf("entries %v", entries)
	}
	if rm, ok, err := ReadManifest(got.Path); err != nil || !ok || rm.FoundryVersion != "13.346" || rm.Worlds[0].CoreVersion != "12.343" || rm.Source != "archive" {
		t.Errorf("manifest %+v %v %v", rm, ok, err)
	}
	if _, err := os.Stat(got.Path + ".json"); err != nil {
		t.Error(err)
	}
	if strip, err := DetectStrip(got.Path); err != nil || strip != 1 {
		t.Errorf("strip %d %v", strip, err)
	}
	side, _ := os.ReadFile(got.Path + ".md5")
	if string(side) != got.MD5+"  foundry_userdata_13.346-20260102.tar\n" {
		t.Errorf("sidecar %q", side)
	}
	// A failed backup leaves no archive and no .partial behind.
	failing := execx.NewFake().On("docker run", execx.Response{Stdout: "half", Err: errors.New("killed")})
	if _, err := Create(context.Background(), fakeClient(failing), dir, "vol", "foundry_userdata_13.346-20260103.tar", Manifest{}); err == nil {
		t.Fatal("expected error")
	}
	dirents, _ := os.ReadDir(dir)
	var names []string
	for _, e := range dirents {
		names = append(names, e.Name())
	}
	if len(names) != 3 {
		t.Errorf("leftovers: %v", names)
	}
}

func TestRestoreReplacesWithRollback(t *testing.T) {
	dir := t.TempDir()
	p := writeFile(t, dir, "b.tar", makeTar(t, "source/Data/x"))
	img := docker.BusyboxImage
	f := execx.NewFake().On("docker run --rm -v vol:/source "+img+" ls -A /source", execx.Response{Stdout: "Config\nData\n"})
	if err := Restore(context.Background(), fakeClient(f), p, "vol", 3000, 3001, RestoreOptions{}); err != nil {
		t.Fatal(err)
	}
	pre := "docker run --rm -v vol:/source " + img + " "
	want := []string{
		pre + "ls -A /source",
		pre + "mkdir /source/" + previousDir,
		pre + "mv -- /source/Config /source/Data /source/" + previousDir + "/",
		"docker run --rm -i -v vol:/source " + img + " tar -xf - -C /source",
		pre + "rm -rf /source/" + previousDir,
		pre + "chown -R 3000:3001 /source",
		pre + "chmod -R u+rwX /source",
	}
	if got := f.Commands(); strings.Join(got, "\n") != strings.Join(want, "\n") {
		t.Errorf("got\n%s", strings.Join(got, "\n"))
	}
	// The stream reaching tar is stripped and has no manifest.
	tr := tar.NewReader(bytes.NewReader(f.Calls[3].Stdin))
	h, err := tr.Next()
	if err != nil || h.Name != "Data/x" {
		t.Errorf("first entry %v %v", h, err)
	}

	// A failing extraction puts the previous data back.
	f = execx.NewFake().
		On(pre+"ls -A /source/"+previousDir, execx.Response{Stdout: "Config\nData\n"}).
		On(pre+"ls -A /source", execx.Response{Stdout: "Data\n" + previousDir + "\n"}).
		On("docker run --rm -i", execx.Response{Err: errors.New("no space left")})
	err = Restore(context.Background(), fakeClient(f), p, "vol", 3000, 3001, RestoreOptions{})
	if err == nil || !strings.Contains(err.Error(), "no space left") {
		t.Fatalf("err %v", err)
	}
	cmds := strings.Join(f.Commands(), "\n")
	for _, w := range []string{
		pre + "rm -rf -- /source/Data",
		pre + "mv -- /source/" + previousDir + "/Config /source/" + previousDir + "/Data /source/",
		pre + "rmdir /source/" + previousDir,
	} {
		if !strings.Contains(cmds, w) {
			t.Errorf("missing %q in\n%s", w, cmds)
		}
	}
	if strings.Contains(cmds, "chown") {
		t.Error("chown after a failed restore")
	}

	// --merge extracts over the existing files.
	f = execx.NewFake()
	if err := Restore(context.Background(), fakeClient(f), p, "vol", 1, 2, RestoreOptions{Merge: true}); err != nil {
		t.Fatal(err)
	}
	if got := f.Commands(); len(got) != 3 || !strings.Contains(got[0], "tar -xf") || !strings.Contains(got[2], "chmod -R u+rwX") {
		t.Errorf("merge: %v", got)
	}
}

func TestSanitize(t *testing.T) {
	build := func(hs ...*tar.Header) []byte {
		var b bytes.Buffer
		tw := tar.NewWriter(&b)
		for _, h := range hs {
			if h.Typeflag == tar.TypeReg {
				h.Size = 2
			}
			if err := tw.WriteHeader(h); err != nil {
				t.Fatal(err)
			}
			if h.Typeflag == tar.TypeReg {
				tw.Write([]byte("ok"))
			}
		}
		tw.Close()
		return b.Bytes()
	}
	reg := func(n string) *tar.Header { return &tar.Header{Name: n, Typeflag: tar.TypeReg, Mode: 0o4755} }
	good := build(
		&tar.Header{Name: ManifestName, Typeflag: tar.TypeReg, Mode: 0o644},
		&tar.Header{Name: "source/", Typeflag: tar.TypeDir, Mode: 0o755},
		reg("source/Data/a"),
		&tar.Header{Name: "source/Data/l", Typeflag: tar.TypeSymlink, Linkname: "../Config/license.json"},
		&tar.Header{Name: "source/Data/h", Typeflag: tar.TypeLink, Linkname: "source/Data/a"},
		&tar.Header{Name: "source/dev", Typeflag: tar.TypeChar},
	)
	var out bytes.Buffer
	st, err := Sanitize(bytes.NewReader(good), &out, 1)
	if err != nil || st.Entries != 2 || st.Symlinks != 1 || st.Special != 1 {
		t.Fatalf("%+v %v", st, err)
	}
	tr := tar.NewReader(&out)
	h, _ := tr.Next()
	if h.Name != "Data/a" || h.Mode != 0o755 {
		t.Errorf("%s %o", h.Name, h.Mode)
	}
	if h, _ = tr.Next(); h.Name != "Data/h" || h.Linkname != "Data/a" {
		t.Errorf("hard link %s -> %s", h.Name, h.Linkname)
	}
	for name, hs := range map[string][]*tar.Header{
		"dotdot":      {reg("source/Data/../../etc/passwd")},
		"link out":    {&tar.Header{Name: "source/Data/h", Typeflag: tar.TypeLink, Linkname: "/etc/shadow"}},
		"link absent": {&tar.Header{Name: "source/Data/h", Typeflag: tar.TypeLink, Linkname: "source/Data/missing"}},
		"empty":       {&tar.Header{Name: "source/", Typeflag: tar.TypeDir}},
	} {
		if _, err := Sanitize(bytes.NewReader(build(hs...)), io.Discard, 1); err == nil {
			t.Errorf("%s: accepted", name)
		}
	}
}

func TestInspectScansArchivesWithoutManifest(t *testing.T) {
	var b bytes.Buffer
	tw := tar.NewWriter(&b)
	for name, body := range map[string]string{
		"backup/Data/worlds/old/world.json": `{"name":"old","title":"Old","coreVersion":"9.280","system":"dnd5e"}`,
		"backup/Data/worlds/new/world.json": `{"id":"new","coreVersion":"13.351","system":"pf2e","systemVersion":"7.0"}`,
		"backup/Config/options.json":        `{}`,
	} {
		tw.WriteHeader(&tar.Header{Name: name, Typeflag: tar.TypeReg, Mode: 0o644, Size: int64(len(body))})
		tw.Write([]byte(body))
	}
	tw.Close()
	p := writeFile(t, t.TempDir(), "foundry_userdata_13.351-20260101.tar", b.Bytes())
	m, err := Inspect(p)
	if err != nil {
		t.Fatal(err)
	}
	if m.Source != "scan" || m.FoundryVersion != "13.351" || len(m.Worlds) != 2 || m.Oldest() != "9.280" || m.Newest() != "13.351" {
		t.Errorf("%+v", m)
	}
	if _, ok, _ := ReadManifest(p); ok {
		t.Error("no manifest expected")
	}
}

func TestVolumeWorlds(t *testing.T) {
	f := execx.NewFake().On("docker run", execx.Response{Stdout: `{"id":"a","coreVersion":"12.343.0","system":"dnd5e"}
{"name":"b","coreVersion":"bogus"}`})
	ws, err := VolumeWorlds(context.Background(), fakeClient(f), "vol")
	if err != nil || len(ws) != 2 || ws[0].CoreVersion != "12.343" || ws[1].ID != "b" || ws[1].CoreVersion != "" {
		t.Errorf("%+v %v", ws, err)
	}
	want := "docker run --rm -v vol:/source:ro " + docker.BusyboxImage + " find /source/Data/worlds -mindepth 2 -maxdepth 2 -name world.json -type f -exec cat {} +"
	if f.Commands()[0] != want {
		t.Errorf("%s", f.Commands()[0])
	}
	empty := execx.NewFake().On("docker run", execx.Response{Err: errors.New("no such dir")})
	if ws, err := VolumeWorlds(context.Background(), fakeClient(empty), "vol"); err != nil || len(ws) != 0 {
		t.Errorf("%v %v", ws, err)
	}
}

func TestListMetadataAndIndex(t *testing.T) {
	dir := t.TempDir()
	writeFile(t, dir, "foundry_userdata_13.346-20260102.tar", make([]byte, 3*1024*1024))
	writeFile(t, dir, "foundry_userdata_13.346-20260102.tar.md5", []byte("abc  x\n"))
	writeFile(t, dir, "foundry_userdata_12.331-20251201.tar.gz", []byte("x"))
	writeFile(t, dir, "<script>.tar", []byte("x"))
	writeFile(t, dir, "x.tar.partial", []byte("x"))
	writeFile(t, dir, "index.html", []byte("old"))
	files, err := List(dir)
	if err != nil || len(files) != 3 {
		t.Fatalf("%v %v", files, err)
	}
	if err := Refresh(dir, "https://vtt.example.com", 13, "1.0.0"); err != nil {
		t.Fatal(err)
	}
	var meta map[string]Entry
	data, _ := os.ReadFile(filepath.Join(dir, "metadata.json"))
	if err := json.Unmarshal(data, &meta); err != nil {
		t.Fatal(err)
	}
	e := meta["20260102"]
	if e.Version != "13.346" || e.Size != "4 MB" || e.Filename != "https://vtt.example.com/backups/foundry_userdata_13.346-20260102.tar" {
		t.Errorf("%+v", e)
	}
	html, _ := os.ReadFile(filepath.Join(dir, "index.html"))
	s := string(html)
	for _, want := range []string{"theme-dark", "VTTctl Version 1.0.0", "2026-01-02", "<code>abc</code>", "&lt;script&gt;.tar", "300000"} {
		if !strings.Contains(s, want) {
			t.Errorf("index.html lacks %q", want)
		}
	}
	if strings.Contains(s, "<script>.tar") {
		t.Error("file name not escaped")
	}
}

func TestIndexLayouts(t *testing.T) {
	for major, want := range map[int]string{9: `class="vtt setup"`, 11: `class="watermark"`, 13: `id="software-version"`} {
		var b strings.Builder
		if err := RenderIndex(&b, Page{Major: major, RefreshMillis: 1000}); err != nil {
			t.Fatal(err)
		}
		if !strings.Contains(b.String(), want) || !strings.Contains(b.String(), "No backups yet.") {
			t.Errorf("v%d layout:\n%s", major, b.String())
		}
	}
}

func TestLatestAndHelpers(t *testing.T) {
	now := time.Now()
	f, ok := Latest([]File{{Name: "a", ModTime: now.Add(-time.Hour)}, {Name: "b", ModTime: now}, {Name: "c", ModTime: now.Add(-2 * time.Hour)}})
	if !ok || f.Name != "b" {
		t.Errorf("Latest: %v", f)
	}
	if _, ok := Latest(nil); ok {
		t.Error("Latest(nil)")
	}
	if HumanSize(512) != "512B" || HumanSize(1536) != "1.5K" || HumanSize(3<<30) != "3.0G" {
		t.Errorf("HumanSize: %s %s %s", HumanSize(512), HumanSize(1536), HumanSize(3<<30))
	}
	if Name("13.346", time.Date(2026, 1, 2, 0, 0, 0, 0, time.UTC)) != "foundry_userdata_13.346-20260102.tar" {
		t.Error("Name")
	}
}

func TestSHA512Crypt(t *testing.T) {
	// Vectors produced by glibc crypt(3).
	cases := []struct{ pw, salt, want string }{
		{"Hello world!", "saltstring", "$6$saltstring$svn8UoSVapNtMuq1ukKS4tPQd8iKwSMHWjl/O817G3uBnIFNjnQJuesI68u4OTLiBFdcbYEdFCoEOfaS35inz1"},
		{"correct horse battery", "abcdefghABCDEFGH", "$6$abcdefghABCDEFGH$KJfzIMOrZL2sr.w0a7t/wBomefbZiM.Ck1iN2av/cyUWupVQPhKf3K7rkiyC./pHmNxey4KTuEN7K92FkINhn0"},
	}
	for _, tc := range cases {
		if got := SHA512Crypt(tc.pw, tc.salt); got != tc.want {
			t.Errorf("%q/%q:\n got %s\nwant %s", tc.pw, tc.salt, got, tc.want)
		}
	}
	line, err := HtpasswdLine("admin", "correct horse battery")
	if err != nil || !strings.HasPrefix(line, "admin:$6$") || !strings.HasSuffix(line, "\n") {
		t.Errorf("%q %v", line, err)
	}
	long := strings.Repeat("x", 129)
	for _, bad := range [][2]string{{"", "password1-long-enough"}, {"a:b", "password1-long-enough"}, {"admin", "short"},
		{"admin", "fourteen-chars"}, {"admin", long}, {"admin", "two\nlines-long-enough"}} {
		if _, err := HtpasswdLine(bad[0], bad[1]); err == nil {
			t.Errorf("%v accepted", bad)
		}
	}
	// The minimum counts characters, not bytes; the same rule as /admin.
	if err := CheckPassword("ñandú-ñandú-ñan"); err != nil {
		t.Errorf("15 characters refused: %v", err)
	}
	if err := CheckPassword("ñandú-ñandú-ña"); err == nil {
		t.Error("14 characters (more bytes) accepted")
	}
}

// The dashboard lists backups every 10 seconds: an archive without a
// manifest is opened once, not on every listing, until it changes.
func TestListReadsEachArchiveOnce(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "foundry_userdata_13.351-20260101.tar")
	if err := os.WriteFile(path, []byte("not a vttctl archive"), 0o644); err != nil {
		t.Fatal(err)
	}
	reads := 0
	orig := readManifest
	readManifest = func(p string) (Manifest, bool, error) { reads++; return orig(p) }
	t.Cleanup(func() { readManifest = orig })
	for range 3 {
		if _, err := List(dir); err != nil {
			t.Fatal(err)
		}
	}
	if reads != 1 {
		t.Errorf("archive read %d times in 3 listings", reads)
	}
	if err := os.WriteFile(path, []byte("replaced by a bigger archive"), 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := List(dir); err != nil {
		t.Fatal(err)
	}
	if reads != 2 {
		t.Errorf("changed archive not read again: %d reads", reads)
	}
}
