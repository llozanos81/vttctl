// Package backup creates, lists, restores and deletes FoundryVTT user-data
// backups, and maintains metadata.json and the index.html listing.
package backup

import (
	"archive/tar"
	"bufio"
	"compress/bzip2"
	"compress/gzip"
	"context"
	"crypto/md5" //nolint:gosec // MD5 is the checksum users verify with md5sum, not a security control
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"html/template"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/llozanos81/vttctl/assets"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/foundry"
)

// Suffixes accepted as backup archives.
var Suffixes = []string{".tar", ".tar.gz", ".tgz", ".tar.bz2"}

// File is one backup archive.
type File struct {
	Name    string
	Path    string
	Version string
	Date    string // YYYYMMDD, may be empty
	Size    int64
	ModTime time.Time
	MD5     string // from the .md5 sidecar, may be empty
	// Manifest is nil for archives without a vttctl manifest that were
	// never inspected (vttctl restore inspects them).
	Manifest *Manifest
}

// IsArchive reports whether name has a backup archive suffix.
func IsArchive(name string) bool {
	for _, s := range Suffixes {
		if strings.HasSuffix(name, s) {
			return true
		}
	}
	return false
}

// Name is the file name of a backup taken on day.
func Name(version string, day time.Time) string {
	return fmt.Sprintf("foundry_userdata_%s-%s.tar", version, day.Format("20060102"))
}

// readManifest is ReadManifest, replaceable in tests.
var readManifest = ReadManifest

// manifestCache remembers what an archive without a sidecar holds, by
// path, size and modification time, so listing does not decompress the
// start of every archive each time.
var manifestCache sync.Map // path -> cachedManifest

type cachedManifest struct {
	size int64
	mod  time.Time
	m    Manifest
	ok   bool
}

func archiveManifest(path string, info fs.FileInfo) (Manifest, bool) {
	if v, hit := manifestCache.Load(path); hit {
		if c := v.(cachedManifest); c.size == info.Size() && c.mod.Equal(info.ModTime()) { //nolint:forcetypeassert // only cachedManifest is stored
			return c.m, c.ok
		}
	}
	m, ok, err := readManifest(path)
	if err == nil { // a read error is retried next time
		manifestCache.Store(path, cachedManifest{size: info.Size(), mod: info.ModTime(), m: m, ok: ok})
	}
	return m, ok
}

// List returns the archives in dir sorted by name.
func List(dir string) ([]File, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	var out []File
	for _, e := range entries {
		if e.IsDir() || !IsArchive(e.Name()) {
			continue
		}
		info, err := e.Info()
		if err != nil {
			return nil, err
		}
		f := File{Name: e.Name(), Path: filepath.Join(dir, e.Name()), Size: info.Size(), ModTime: info.ModTime()}
		f.Version, f.Date = foundry.ParseBackupName(e.Name())
		f.MD5 = readSidecar(f.Path + ".md5")
		if m, ok := readSidecarManifest(f.Path); ok {
			f.Manifest = &m
		} else if m, ok := archiveManifest(f.Path, info); ok {
			f.Manifest = &m
		}
		if f.Manifest != nil && f.Manifest.FoundryVersion != "" {
			f.Version = f.Manifest.FoundryVersion
		}
		out = append(out, f)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
	return out, nil
}

func readSidecar(path string) string {
	b, err := os.ReadFile(path)
	if err != nil {
		return ""
	}
	sum, _, _ := strings.Cut(strings.TrimSpace(string(b)), " ")
	return sum
}

// Latest returns the most recently modified archive.
func Latest(files []File) (File, bool) {
	if len(files) == 0 {
		return File{}, false
	}
	latest := files[0]
	for _, f := range files[1:] {
		if f.ModTime.After(latest.ModTime) {
			latest = f
		}
	}
	return latest, true
}

// Create streams the user-data volume into dir/<name> through a busybox
// container. The archive is written to <name>.partial and renamed only on
// success, so an interrupted backup never looks complete. The manifest is
// the archive's first entry and is also cached in <name>.json; an MD5
// sidecar (md5sum format) is written next to it.
func Create(ctx context.Context, d *docker.Client, dir, volume, name string, m Manifest) (File, error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return File{}, err
	}
	final := filepath.Join(dir, name)
	partial := final + ".partial"
	out, err := os.OpenFile(partial, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o644)
	if err != nil {
		return File{}, err
	}
	ok := false
	defer func() {
		if !ok {
			_ = out.Close()
			_ = os.Remove(partial)
		}
	}()
	hash := md5.New() //nolint:gosec // see import
	buf := bufio.NewWriterSize(io.MultiWriter(out, hash), 1<<20)
	m.Format, m.Source = 1, ""
	if m.Worlds == nil {
		m.Worlds = []World{}
	}
	if err := writeManifestEntry(buf, m); err != nil {
		return File{}, err
	}
	err = d.RunBusybox(ctx, []string{volume + ":/source:ro"}, nil, buf, "tar", "-cf", "-", "-C", "/", "source")
	if err != nil {
		return File{}, fmt.Errorf("archive volume %s: %w", volume, err)
	}
	if err := buf.Flush(); err != nil {
		return File{}, err
	}
	if err := out.Sync(); err != nil {
		return File{}, err
	}
	if err := out.Close(); err != nil {
		return File{}, err
	}
	sum := hex.EncodeToString(hash.Sum(nil))
	if err := os.Rename(partial, final); err != nil {
		return File{}, err
	}
	ok = true
	if err := config.WriteFileAtomic(final+".md5", []byte(sum+"  "+name+"\n"), 0o644); err != nil {
		return File{}, err
	}
	m.Source = "archive"
	if err := WriteSidecar(final, m); err != nil {
		return File{}, err
	}
	info, err := os.Stat(final)
	if err != nil {
		return File{}, err
	}
	f := File{Name: name, Path: final, Size: info.Size(), ModTime: info.ModTime(), MD5: sum, Manifest: &m}
	f.Version, f.Date = foundry.ParseBackupName(name)
	return f, nil
}

// Delete removes an archive and its sidecar.
func Delete(f File) error {
	if err := os.Remove(f.Path); err != nil {
		return err
	}
	for _, side := range []string{f.Path + ".md5", sidecarPath(f.Path)} {
		if err := os.Remove(side); err != nil && !os.IsNotExist(err) {
			return err
		}
	}
	return nil
}

// tarFlag returns busybox's tar decompression flag for an archive name.
func tarFlag(path string) (string, error) {
	switch {
	case strings.HasSuffix(path, ".tar.gz"), strings.HasSuffix(path, ".tgz"):
		return "z", nil
	case strings.HasSuffix(path, ".tar.bz2"):
		return "j", nil
	case strings.HasSuffix(path, ".tar"):
		return "", nil
	}
	return "", fmt.Errorf("%s: unsupported format (use .tar, .tar.gz, .tgz or .tar.bz2)", filepath.Base(path))
}

// open returns the uncompressed tar stream of an archive.
func open(path string) (io.ReadCloser, error) {
	flag, err := tarFlag(path)
	if err != nil {
		return nil, err
	}
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	switch flag {
	case "z":
		zr, err := gzip.NewReader(f)
		if err != nil {
			_ = f.Close()
			return nil, fmt.Errorf("%s: %w", filepath.Base(path), err)
		}
		return struct {
			io.Reader
			io.Closer
		}{zr, f}, nil
	case "j":
		return struct {
			io.Reader
			io.Closer
		}{bzip2.NewReader(f), f}, nil
	default:
		return f, nil
	}
}

// userDataDirs mark the root of a FoundryVTT user-data directory.
var userDataDirs = map[string]bool{"Data": true, "Config": true, "Logs": true}

// DetectStrip returns how many leading path components to strip so that
// the archive's Data/Config/Logs directories land at the volume root. It
// works for vttctl backups (source/Data/...) and plain user-data archives.
func DetectStrip(path string) (int, error) {
	rc, err := open(path)
	if err != nil {
		return 0, err
	}
	defer rc.Close()
	tr := tar.NewReader(rc)
	for i := 0; i < 100000; i++ {
		h, err := tr.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return 0, fmt.Errorf("%s: %w", filepath.Base(path), err)
		}
		if strings.Trim(h.Name, "/") == ManifestName {
			continue
		}
		if hasDotDot(h.Name) {
			return 0, fmt.Errorf("%s: unsafe path %q", filepath.Base(path), h.Name)
		}
		// Count components the way Sanitize strips them: "" and "." do
		// not count, so "./Data/x" needs no stripping.
		var parts []string
		for _, p := range strings.Split(h.Name, "/") {
			if p != "" && p != "." {
				parts = append(parts, p)
			}
		}
		for idx, p := range parts {
			if userDataDirs[p] && (idx < len(parts)-1 || h.Typeflag == tar.TypeDir) {
				return idx, nil
			}
		}
	}
	return 0, fmt.Errorf("%s: no Data, Config or Logs directory found; not a FoundryVTT user-data archive", filepath.Base(path))
}

// Entry is one metadata.json value.
type Entry struct {
	Version  string `json:"version"`
	Filename string `json:"filename"`
	Size     string `json:"size"`
}

// Metadata maps backup dates to entries, as published in metadata.json.
func Metadata(files []File, baseURL string) map[string]Entry {
	m := map[string]Entry{}
	for _, f := range files {
		if f.Date == "" {
			continue // uploaded archives with other names have no date key
		}
		m[f.Date] = Entry{
			Version:  f.Version,
			Filename: baseURL + "/backups/" + f.Name,
			Size:     fmt.Sprintf("%.0f MB", float64(f.Size)/1024/1024+0.5),
		}
	}
	return m
}

// Row is one line of the HTML listing.
type Row struct {
	File, Version, Date, Size, MD5 string
}

// Page feeds backup_index.html.tmpl.
type Page struct {
	Major         int
	RefreshMillis int
	VttctlVersion string
	Rows          []Row
}

// RenderIndex writes the HTML listing.
func RenderIndex(w io.Writer, p Page) error {
	src, err := assets.Template("backup_index.html.tmpl")
	if err != nil {
		return err
	}
	t, err := template.New("index").Parse(src)
	if err != nil {
		return err
	}
	return t.Execute(w, p)
}

// HumanSize formats bytes like du -h.
func HumanSize(n int64) string {
	const unit = 1024
	if n < unit {
		return fmt.Sprintf("%dB", n)
	}
	div, exp := int64(unit), 0
	for m := n / unit; m >= unit; m /= unit {
		div *= unit
		exp++
	}
	return fmt.Sprintf("%.1f%c", float64(n)/float64(div), "KMGTPE"[exp])
}

// FormatDate turns YYYYMMDD into YYYY-MM-DD.
func FormatDate(d string) string {
	t, err := time.Parse("20060102", d)
	if err != nil {
		return d
	}
	return t.Format("2006-01-02")
}

// Refresh rewrites metadata.json and index.html in dir.
func Refresh(dir, baseURL string, major int, vttctlVersion string) error {
	files, err := List(dir)
	if err != nil {
		return err
	}
	meta, err := json.MarshalIndent(Metadata(files, baseURL), "", "  ")
	if err != nil {
		return err
	}
	if err := config.WriteFileAtomic(filepath.Join(dir, "metadata.json"), append(meta, '\n'), 0o644); err != nil {
		return err
	}
	page := Page{Major: major, RefreshMillis: 300000, VttctlVersion: vttctlVersion}
	for _, f := range files {
		page.Rows = append(page.Rows, Row{
			File: f.Name, Version: f.Version, Date: FormatDate(f.Date), Size: HumanSize(f.Size), MD5: f.MD5,
		})
	}
	var b strings.Builder
	if err := RenderIndex(&b, page); err != nil {
		return err
	}
	return config.WriteFileAtomic(filepath.Join(dir, "index.html"), []byte(b.String()), 0o644)
}
