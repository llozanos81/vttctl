package backup

import (
	"archive/tar"
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"path/filepath"
	"strings"

	"github.com/llozanos81/vttctl/internal/docker"
)

// previousDir holds the volume's data while a restore runs. It is removed
// when the restore succeeds and moved back when it fails.
const previousDir = ".vttctl-restore-previous"

// RestoreOptions control how an archive is restored.
type RestoreOptions struct {
	// Merge extracts over the existing files instead of replacing the
	// whole user data (the behaviour of vttctl before 1.0).
	Merge bool
	// Log receives progress messages; may be nil.
	Log func(format string, args ...any)
}

func (o RestoreOptions) logf(format string, args ...any) {
	if o.Log != nil {
		o.Log(format, args...)
	}
}

// Restore extracts an archive into a volume and gives the files to
// uid:gid. By default the volume's current content is replaced: it is moved
// aside first and put back if anything fails, so a broken or unsafe
// archive never leaves a half-restored volume, even when ctx is
// cancelled. Every entry goes through Sanitize before it reaches tar.
func Restore(ctx context.Context, d *docker.Client, archive, volume string, uid, gid int, opts RestoreOptions) error {
	strip, err := DetectStrip(archive)
	if err != nil {
		return err
	}
	mount := []string{volume + ":/source"}
	run := func(stdout io.Writer, args ...string) error {
		return d.RunBusybox(ctx, mount, nil, stdout, args...)
	}
	if !opts.Merge {
		if err := prepareReplace(ctx, d, volume, opts); err != nil {
			return err
		}
	}
	st, err := extract(ctx, d, archive, volume, strip)
	if err != nil {
		if !opts.Merge {
			opts.logf("Restore failed; putting the previous data back ...")
			if rerr := rollback(context.WithoutCancel(ctx), d, volume); rerr != nil {
				return fmt.Errorf("%w; rollback also failed (the previous data is in %s inside volume %s): %w", err, previousDir, volume, rerr)
			}
		}
		return err
	}
	if st.Symlinks > 0 {
		opts.logf("Skipped %d symbolic link(s): FoundryVTT does not need them and they could expose files outside Data.", st.Symlinks)
	}
	if st.Special > 0 {
		opts.logf("Skipped %d device or FIFO entr(ies).", st.Special)
	}
	if !opts.Merge {
		if err := run(nil, "rm", "-rf", "/source/"+previousDir); err != nil {
			return fmt.Errorf("remove the previous data: %w", err)
		}
	}
	owner := fmt.Sprintf("%d:%d", uid, gid)
	if err := run(nil, "chown", "-R", owner, "/source"); err != nil {
		return fmt.Errorf("chown volume %s: %w", volume, err)
	}
	// Archives made elsewhere may carry directories without the execute
	// bit (or read-only files); FoundryVTT then cannot create Data/systems
	// and does not start.
	if err := run(nil, "chmod", "-R", "u+rwX", "/source"); err != nil {
		return fmt.Errorf("chmod volume %s: %w", volume, err)
	}
	return nil
}

// list returns the names in dir inside the volume.
func list(ctx context.Context, d *docker.Client, volume, dir string) ([]string, error) {
	var out strings.Builder
	if err := d.RunBusybox(ctx, []string{volume + ":/source"}, nil, &out, "ls", "-A", dir); err != nil {
		return nil, fmt.Errorf("list %s in volume %s: %w", dir, volume, err)
	}
	var names []string
	for _, n := range strings.Split(out.String(), "\n") {
		if n = strings.TrimSpace(n); n != "" {
			names = append(names, n)
		}
	}
	return names, nil
}

// prepareReplace moves the volume's content into previousDir. A
// previousDir left by an interrupted restore is rolled back first.
func prepareReplace(ctx context.Context, d *docker.Client, volume string, opts RestoreOptions) error {
	names, err := list(ctx, d, volume, "/source")
	if err != nil {
		return err
	}
	for _, n := range names {
		if n == previousDir {
			opts.logf("An interrupted restore left the previous data aside; putting it back first ...")
			if err := rollback(ctx, d, volume); err != nil {
				return err
			}
			if names, err = list(ctx, d, volume, "/source"); err != nil {
				return err
			}
			break
		}
	}
	mount := []string{volume + ":/source"}
	if err := d.RunBusybox(ctx, mount, nil, nil, "mkdir", "/source/"+previousDir); err != nil {
		return fmt.Errorf("prepare volume %s: %w", volume, err)
	}
	if len(names) == 0 {
		return nil
	}
	args := []string{"mv", "--"}
	for _, n := range names {
		args = append(args, "/source/"+n)
	}
	args = append(args, "/source/"+previousDir+"/")
	if err := d.RunBusybox(ctx, mount, nil, nil, args...); err != nil {
		if rerr := rollback(context.WithoutCancel(ctx), d, volume); rerr != nil {
			return fmt.Errorf("move the current data aside: %w (rollback: %w)", err, rerr)
		}
		return fmt.Errorf("move the current data aside: %w", err)
	}
	return nil
}

// rollback deletes whatever was extracted and moves previousDir back.
func rollback(ctx context.Context, d *docker.Client, volume string) error {
	mount := []string{volume + ":/source"}
	names, err := list(ctx, d, volume, "/source")
	if err != nil {
		return err
	}
	rm := []string{"rm", "-rf", "--"}
	for _, n := range names {
		if n != previousDir {
			rm = append(rm, "/source/"+n)
		}
	}
	if len(rm) > 3 {
		if err := d.RunBusybox(ctx, mount, nil, nil, rm...); err != nil {
			return err
		}
	}
	prev, err := list(ctx, d, volume, "/source/"+previousDir)
	if err != nil {
		return err
	}
	if len(prev) > 0 {
		mv := []string{"mv", "--"}
		for _, n := range prev {
			mv = append(mv, "/source/"+previousDir+"/"+n)
		}
		if err := d.RunBusybox(ctx, mount, nil, nil, append(mv, "/source/")...); err != nil {
			return err
		}
	}
	return d.RunBusybox(ctx, mount, nil, nil, "rmdir", "/source/"+previousDir)
}

// extract streams the sanitized archive into tar inside the volume.
func extract(ctx context.Context, d *docker.Client, archive, volume string, strip int) (SanitizeStats, error) {
	rc, err := open(archive)
	if err != nil {
		return SanitizeStats{}, err
	}
	defer rc.Close()
	pr, pw := io.Pipe()
	type result struct {
		st  SanitizeStats
		err error
	}
	done := make(chan result, 1)
	go func() {
		st, err := Sanitize(bufio.NewReaderSize(rc, 1<<20), pw, strip)
		_ = pw.CloseWithError(err)
		done <- result{st, err}
	}()
	err = d.RunBusybox(ctx, []string{volume + ":/source"}, pr, nil, "tar", "-xf", "-", "-C", "/source")
	_ = pr.CloseWithError(errors.New("tar exited"))
	res := <-done
	if res.err != nil {
		return res.st, fmt.Errorf("%s: %w", filepath.Base(archive), res.err)
	}
	if err != nil {
		return res.st, fmt.Errorf("extract into volume %s: %w", volume, err)
	}
	return res.st, nil
}

// SanitizeStats counts what Sanitize kept and dropped.
type SanitizeStats struct {
	Entries  int
	Symlinks int // skipped: they could expose files outside Data to players
	Special  int // skipped: devices, FIFOs
}

// Sanitize copies a tar stream, dropping strip leading path components and
// the vttctl manifest. Paths with ".." are rejected. Symbolic links,
// devices and FIFOs are skipped; hard links must point to a file already
// copied; setuid, setgid and sticky bits are cleared.
func Sanitize(r io.Reader, w io.Writer, strip int) (SanitizeStats, error) {
	tr := tar.NewReader(r)
	tw := tar.NewWriter(w)
	var st SanitizeStats
	files := map[string]bool{}
	for {
		h, err := tr.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return st, err
		}
		if strings.Trim(h.Name, "/") == ManifestName {
			continue
		}
		if hasDotDot(h.Name) {
			return st, fmt.Errorf("unsafe path %q", h.Name)
		}
		name, ok := stripName(h.Name, strip)
		if !ok {
			continue // the stripped leading directories themselves
		}
		out := &tar.Header{
			Name: name, Mode: h.Mode & 0o777, ModTime: h.ModTime,
			Uid: h.Uid, Gid: h.Gid, Typeflag: h.Typeflag, Format: tar.FormatPAX,
		}
		switch h.Typeflag {
		case tar.TypeReg, tar.TypeRegA: //nolint:staticcheck // TypeRegA appears in old archives
			out.Typeflag, out.Size = tar.TypeReg, h.Size
		case tar.TypeDir:
		case tar.TypeSymlink:
			st.Symlinks++
			continue
		case tar.TypeLink:
			target, ok := stripName(h.Linkname, strip)
			if !ok || hasDotDot(h.Linkname) || !files[target] {
				return st, fmt.Errorf("unsafe hard link %q -> %q", h.Name, h.Linkname)
			}
			out.Linkname = target
		default:
			st.Special++
			continue
		}
		if err := tw.WriteHeader(out); err != nil {
			return st, err
		}
		if out.Typeflag == tar.TypeReg {
			// The archive is the admin's own backup; its size is bounded by
			// the tar headers and the volume, like the tar it replaces.
			if _, err := io.Copy(tw, tr); err != nil { //nolint:gosec // G110, see above
				return st, err
			}
			files[name] = true
		}
		st.Entries++
	}
	if st.Entries == 0 {
		return st, errors.New("the archive is empty")
	}
	return st, tw.Close()
}

func hasDotDot(name string) bool {
	for _, p := range strings.Split(name, "/") {
		if p == ".." {
			return true
		}
	}
	return false
}
