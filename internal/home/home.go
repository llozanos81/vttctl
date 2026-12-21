// Package home prepares the vttctl home directory (~/.vttctl): it creates
// the directory layout, keeps the managed assets in sync with the binary,
// and migrates installations made by the old vttctl.sh.
package home

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"

	"github.com/llozanos81/vttctl/assets"
	"github.com/llozanos81/vttctl/internal/config"
)

// EnsureDirs creates the directory layout.
func EnsureDirs(p config.Paths) error {
	for _, d := range p.Dirs() {
		if err := os.MkdirAll(d, 0o755); err != nil {
			return err
		}
	}
	return nil
}

// SyncAssets writes the embedded managed files (Compose files, nginx
// config, entrypoint, foundryvtt.json) into the home directory, replacing
// files whose content differs. It returns the paths it wrote.
func SyncAssets(p config.Paths) ([]string, error) {
	var written []string
	err := fs.WalkDir(assets.Home(), ".", func(name string, d fs.DirEntry, err error) error {
		if err != nil || d.IsDir() {
			return err
		}
		data, err := fs.ReadFile(assets.Home(), name)
		if err != nil {
			return err
		}
		target := filepath.Join(p.Home, filepath.FromSlash(name))
		perm := fs.FileMode(0o644)
		if strings.HasSuffix(name, ".sh") {
			perm = 0o755
		}
		if cur, err := os.ReadFile(target); err == nil && bytes.Equal(cur, data) {
			if info, err := os.Stat(target); err == nil && info.Mode().Perm() == perm {
				return nil
			}
		}
		if err := config.WriteFileAtomic(target, data, perm); err != nil {
			return err
		}
		written = append(written, target)
		return nil
	})
	return written, err
}

// Migration moves the runtime data of an old vttctl.sh checkout into the
// home directory.
type Migration struct {
	From string
	To   config.Paths
	// Log receives one line per moved item.
	Log func(format string, args ...any)
}

// items lists what is moved, relative to both roots.
func (m Migration) items() ([]string, error) {
	items := []string{".env", "downloads", filepath.Join("backups", "FoundryVTT")}
	entries, err := os.ReadDir(filepath.Join(m.From, "FoundryVTT"))
	if err != nil && !os.IsNotExist(err) {
		return nil, err
	}
	for _, e := range entries {
		if e.IsDir() && len(e.Name()) > 0 && e.Name()[0] >= '0' && e.Name()[0] <= '9' {
			items = append(items, filepath.Join("FoundryVTT", e.Name()))
		}
	}
	return items, nil
}

// Run moves every item that exists in From and is absent in To. Existing
// targets are never overwritten. Symlinks (e.g. downloads pointing to
// another disk) are recreated as absolute links to the same place.
func (m Migration) Run() error {
	if _, err := os.Stat(m.From); err != nil {
		return fmt.Errorf("source %s: %w", m.From, err)
	}
	from, _ := filepath.Abs(m.From)
	if from == m.To.Home {
		return errors.New("source and destination are the same directory")
	}
	items, err := m.items()
	if err != nil {
		return err
	}
	for _, it := range items {
		src, dst := filepath.Join(from, it), filepath.Join(m.To.Home, it)
		info, err := os.Lstat(src)
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return err
		}
		if err := mergeInto(src, dst, info); err != nil {
			return fmt.Errorf("move %s: %w", it, err)
		}
		if m.Log != nil {
			m.Log("moved %s -> %s", src, dst)
		}
	}
	return nil
}

// mergeInto moves src to dst. When dst is an existing directory the
// entries of src are moved into it one by one, skipping existing names.
func mergeInto(src, dst string, info fs.FileInfo) error {
	if info.Mode()&fs.ModeSymlink != 0 {
		target, err := filepath.EvalSymlinks(src)
		if err != nil {
			return err
		}
		if _, err := os.Lstat(dst); err == nil {
			if dinfo, err := os.Stat(dst); err == nil && dinfo.IsDir() {
				entries, _ := os.ReadDir(dst)
				if len(entries) > 0 {
					return fmt.Errorf("%s is a link to %s but %s already has files; move them manually", src, target, dst)
				}
				if err := os.Remove(dst); err != nil {
					return err
				}
			} else {
				return fmt.Errorf("%s already exists", dst)
			}
		}
		if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
			return err
		}
		if err := os.Symlink(target, dst); err != nil {
			return err
		}
		return os.Remove(src)
	}
	dinfo, err := os.Stat(dst)
	if os.IsNotExist(err) {
		if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
			return err
		}
		return move(src, dst)
	}
	if err != nil {
		return err
	}
	if !info.IsDir() || !dinfo.IsDir() {
		return fmt.Errorf("%s already exists", dst)
	}
	entries, err := os.ReadDir(src)
	if err != nil {
		return err
	}
	for _, e := range entries {
		s, d := filepath.Join(src, e.Name()), filepath.Join(dst, e.Name())
		if _, err := os.Lstat(d); err == nil {
			continue // never overwrite
		}
		ei, err := os.Lstat(s)
		if err != nil {
			return err
		}
		if err := mergeInto(s, d, ei); err != nil {
			return err
		}
	}
	return nil
}

// move renames, falling back to copy+delete across file systems.
func move(src, dst string) error {
	if err := os.Rename(src, dst); err == nil {
		return nil
	}
	if err := copyTree(src, dst); err != nil {
		_ = os.RemoveAll(dst)
		return err
	}
	return os.RemoveAll(src)
}

// copyTree copies the user's own old installation; the source is trusted,
// so the symlink TOCTOU warnings from gosec (G122) do not apply.
//
//nolint:gosec
func copyTree(src, dst string) error {
	return filepath.WalkDir(src, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(src, path)
		target := filepath.Join(dst, rel)
		info, err := os.Lstat(path)
		if err != nil {
			return err
		}
		switch {
		case info.IsDir():
			return os.MkdirAll(target, info.Mode().Perm()|0o700)
		case info.Mode()&fs.ModeSymlink != 0:
			link, err := os.Readlink(path)
			if err != nil {
				return err
			}
			return os.Symlink(link, target)
		case info.Mode().IsRegular():
			in, err := os.Open(path)
			if err != nil {
				return err
			}
			defer in.Close()
			out, err := os.OpenFile(target, os.O_CREATE|os.O_WRONLY|os.O_EXCL, info.Mode().Perm())
			if err != nil {
				return err
			}
			if _, err := io.Copy(out, in); err != nil {
				_ = out.Close()
				return err
			}
			return out.Close()
		}
		return nil
	})
}
