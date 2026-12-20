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
		"dotslash.tar":   {makeTar(t, "./", "./Data/", "./Data/x"), 1, false},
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
	got, err := Create(context.Background(), fakeClient(f), dir, "vol", "foundry_userdata_13.346-20260102.tar")
	if err != nil {
		t.Fatal(err)
	}
	sum := md5.Sum([]byte(payload))
	if got.MD5 != hex.EncodeToString(sum[:]) || got.Version != "13.346" || got.Date != "20260102" {
		t.Errorf("%+v", got)
	}
	side, _ := os.ReadFile(got.Path + ".md5")
	if string(side) != got.MD5+"  foundry_userdata_13.346-20260102.tar\n" {
		t.Errorf("sidecar %q", side)
	}
	// A failed backup leaves no archive and no .partial behind.
	failing := execx.NewFake().On("docker run", execx.Response{Stdout: "half", Err: errors.New("killed")})
	if _, err := Create(context.Background(), fakeClient(failing), dir, "vol", "foundry_userdata_13.346-20260103.tar"); err == nil {
		t.Fatal("expected error")
	}
	entries, _ := os.ReadDir(dir)
	var names []string
	for _, e := range entries {
		names = append(names, e.Name())
	}
	if len(names) != 2 {
		t.Errorf("leftovers: %v", names)
	}
}

func TestRestoreCommands(t *testing.T) {
	dir := t.TempDir()
	p := writeFile(t, dir, "b.tar", makeTar(t, "source/Data/x"))
	f := execx.NewFake()
	if err := Restore(context.Background(), fakeClient(f), p, "vol", 3000, 3001); err != nil {
		t.Fatal(err)
	}
	cmds := f.Commands()
	want := []string{
		"docker run --rm -i -v vol:/source " + docker.BusyboxImage + " tar -xf - -C /source --strip-components=1",
		"docker run --rm -v vol:/source " + docker.BusyboxImage + " chown -R 3000:3001 /source",
	}
	if strings.Join(cmds, "\n") != strings.Join(want, "\n") {
		t.Errorf("got\n%s", strings.Join(cmds, "\n"))
	}
	if len(f.Calls[0].Stdin) == 0 {
		t.Error("archive not streamed to tar")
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
	line, err := HtpasswdLine("admin", "correct horse")
	if err != nil || !strings.HasPrefix(line, "admin:$6$") || !strings.HasSuffix(line, "\n") {
		t.Errorf("%q %v", line, err)
	}
	for _, bad := range [][2]string{{"", "password1"}, {"a:b", "password1"}, {"admin", "short"}} {
		if _, err := HtpasswdLine(bad[0], bad[1]); err == nil {
			t.Errorf("%v accepted", bad)
		}
	}
}
