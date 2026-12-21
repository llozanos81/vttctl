package foundry

import (
	"archive/zip"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"strings"
)

// Release describes a validated FoundryVTT release zip.
type Release struct {
	// Version in "<generation>.<build>" form.
	Version string
	// Electron is true for the Linux desktop build (resources/app layout).
	Electron bool
}

// packageJSON is the subset of FoundryVTT's package.json we check.
type packageJSON struct {
	Name    string `json:"name"`
	Version string `json:"version"`
	Release struct {
		Generation int `json:"generation"`
		Build      int `json:"build"`
	} `json:"release"`
}

// ParsePackageJSON validates FoundryVTT's package.json and returns the
// normalized version. The release block wins over "version": v9 ships
// "version": "9.0.0" with the build number only in release.build.
func ParsePackageJSON(data []byte) (string, error) {
	var p packageJSON
	if err := json.Unmarshal(data, &p); err != nil {
		return "", fmt.Errorf("package.json is not valid JSON: %w", err)
	}
	if !strings.Contains(strings.ToLower(p.Name), "foundry") {
		return "", fmt.Errorf("package.json name %q is not FoundryVTT", p.Name)
	}
	if p.Release.Generation > 0 && p.Release.Build > 0 {
		return Normalize(fmt.Sprintf("%d.%d", p.Release.Generation, p.Release.Build))
	}
	if p.Version == "" {
		return "", errors.New("package.json has no version")
	}
	return Normalize(p.Version)
}

// InspectZip checks that path is a FoundryVTT Linux or Node.js release and
// returns its version.
func InspectZip(zipPath string) (Release, error) {
	zr, err := zip.OpenReader(zipPath)
	if err != nil {
		return Release{}, fmt.Errorf("%s is not a zip file: %w", filepath.Base(zipPath), err)
	}
	defer zr.Close()

	var pkg *zip.File
	var r Release
	looksLikeFoundry := false
	for _, f := range zr.File {
		name := strings.TrimPrefix(f.Name, "./")
		lower := strings.ToLower(name)
		switch {
		case strings.HasSuffix(lower, ".exe") || strings.Contains(name, ".app/Contents/"):
			return Release{}, errors.New("this is the Windows or macOS build; download the Linux or Node.js build")
		case name == "package.json", name == "resources/app/package.json" && pkg == nil:
			pkg = f
		}
		if strings.HasPrefix(name, "resources/app/") || name == "foundryvtt" || name == "libEGL.so" {
			r.Electron = true
			looksLikeFoundry = true
		}
		for _, d := range []string{"client/", "common/", "public/", "templates/"} {
			if strings.HasPrefix(name, d) {
				looksLikeFoundry = true
			}
		}
		if name == "license.html" {
			looksLikeFoundry = true
		}
	}
	if pkg == nil {
		return Release{}, errors.New("package.json not found: not a FoundryVTT release")
	}
	if !looksLikeFoundry {
		return Release{}, errors.New("missing FoundryVTT directories: not a FoundryVTT release")
	}
	rc, err := pkg.Open()
	if err != nil {
		return Release{}, err
	}
	defer rc.Close()
	data, err := io.ReadAll(io.LimitReader(rc, 1<<20))
	if err != nil {
		return Release{}, err
	}
	r.Version, err = ParsePackageJSON(data)
	return r, err
}

// ZipName is the file name a downloaded release is stored under.
func ZipName(r Release, url string) string {
	switch {
	case r.Electron:
		return "FoundryVTT-" + r.Version + ".zip"
	case strings.Contains(url, "FoundryVTT-Linux-"):
		return "FoundryVTT-Linux-" + r.Version + ".zip"
	default:
		return "FoundryVTT-Node-" + r.Version + ".zip"
	}
}

// Extract unpacks zipPath into dest, which must not exist. Entries that
// would land outside dest (zip slip) abort the extraction.
func Extract(zipPath, dest string) error {
	zr, err := zip.OpenReader(zipPath)
	if err != nil {
		return err
	}
	defer zr.Close()
	if err := os.MkdirAll(dest, 0o755); err != nil {
		return err
	}
	for _, f := range zr.File {
		if err := extractFile(f, dest); err != nil {
			return fmt.Errorf("extract %s: %w", f.Name, err)
		}
	}
	return nil
}

var errEscape = errors.New("path escapes the target directory")

// maxEntrySize caps one extracted file (FoundryVTT releases are a few
// hundred MiB in total) to stop decompression bombs.
const maxEntrySize = 2 << 30

// safeJoin joins a slash-separated archive path to root, rejecting absolute
// paths and any ".." component.
func safeJoin(root, name string) (string, error) {
	name = strings.ReplaceAll(name, `\`, "/")
	if path.IsAbs(name) {
		return "", errEscape
	}
	for _, part := range strings.Split(name, "/") {
		if part == ".." {
			return "", errEscape
		}
	}
	target := filepath.Join(root, filepath.FromSlash(name))
	rel, err := filepath.Rel(root, target)
	if err != nil || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
		return "", errEscape
	}
	return target, nil
}

func extractFile(f *zip.File, dest string) error {
	target, err := safeJoin(dest, f.Name)
	if err != nil {
		return err
	}
	mode := f.Mode()
	switch {
	case mode.IsDir():
		return os.MkdirAll(target, 0o755)
	case mode&fs.ModeSymlink != 0:
		rc, err := f.Open()
		if err != nil {
			return err
		}
		link, err := io.ReadAll(io.LimitReader(rc, 4096))
		_ = rc.Close()
		if err != nil {
			return err
		}
		linkTarget := string(link)
		if path.IsAbs(linkTarget) {
			return errEscape
		}
		if _, err := safeJoin(dest, path.Join(path.Dir(f.Name), linkTarget)); err != nil {
			return err
		}
		if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
			return err
		}
		return os.Symlink(linkTarget, target)
	case mode.IsRegular():
		if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
			return err
		}
		perm := mode.Perm() | 0o644
		rc, err := f.Open()
		if err != nil {
			return err
		}
		defer rc.Close()
		out, err := os.OpenFile(target, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, perm)
		if err != nil {
			return err
		}
		n, err := io.Copy(out, io.LimitReader(rc, maxEntrySize+1))
		if err != nil {
			_ = out.Close()
			return err
		}
		if n > maxEntrySize {
			_ = out.Close()
			return errors.New("file larger than 2 GiB")
		}
		return out.Close()
	default:
		return nil // devices, pipes: ignored
	}
}

// ValidateApp checks an extracted release directory and returns its
// version.
func ValidateApp(dir string) (string, error) {
	var data []byte
	var err error
	for _, p := range []string{"package.json", filepath.Join("resources", "app", "package.json")} {
		data, err = os.ReadFile(filepath.Join(dir, p))
		if err == nil {
			break
		}
	}
	if err != nil {
		return "", errors.New("package.json not found: not a FoundryVTT release")
	}
	version, err := ParsePackageJSON(data)
	if err != nil {
		return "", err
	}
	for _, p := range []string{"client", "common", "public", "resources", "templates", "foundryvtt", "license.html"} {
		if _, err := os.Stat(filepath.Join(dir, p)); err == nil {
			return version, nil
		}
	}
	return "", errors.New("missing FoundryVTT directories: not a FoundryVTT release")
}
