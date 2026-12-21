package backup

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"regexp"
	"sort"
	"strings"

	"github.com/llozanos81/vttctl/internal/docker"
)

// Package is an installed FoundryVTT system or module.
type Package struct {
	ID      string `json:"id"`
	Title   string `json:"title,omitempty"`
	Version string `json:"version,omitempty"`
}

// Contents lists the worlds, systems and modules in a user-data volume.
type Contents struct {
	Worlds  []World   `json:"worlds"`
	Systems []Package `json:"systems"`
	Modules []Package `json:"modules"`
}

type packageJSON struct {
	ID      string `json:"id"`
	Name    string `json:"name"`
	Title   string `json:"title"`
	Version any    `json:"version"`
}

func volumePackages(ctx context.Context, d *docker.Client, volume, dir, manifest string) ([]Package, error) {
	var out strings.Builder
	err := d.RunBusybox(ctx, []string{volume + ":/source:ro"}, nil, &out,
		"find", "/source/Data/"+dir, "-mindepth", "2", "-maxdepth", "2", "-name", manifest, "-type", "f", "-exec", "cat", "{}", "+")
	if err != nil && out.Len() == 0 {
		return []Package{}, nil //nolint:nilerr // the directory does not exist yet
	}
	pkgs := []Package{}
	dec := json.NewDecoder(strings.NewReader(out.String()))
	for {
		var p packageJSON
		if err := dec.Decode(&p); err != nil {
			if errors.Is(err, io.EOF) {
				break
			}
			return pkgs, fmt.Errorf("parse %s in volume %s: %w", manifest, volume, err)
		}
		id := p.ID
		if id == "" {
			id = p.Name
		}
		v := ""
		if p.Version != nil {
			v = strings.TrimSpace(fmt.Sprint(p.Version))
		}
		pkgs = append(pkgs, Package{ID: id, Title: p.Title, Version: v})
	}
	sort.Slice(pkgs, func(i, j int) bool { return pkgs[i].ID < pkgs[j].ID })
	return pkgs, nil
}

// VolumeContents reads the worlds, systems and modules of a volume.
func VolumeContents(ctx context.Context, d *docker.Client, volume string) (Contents, error) {
	var c Contents
	var err error
	if c.Worlds, err = VolumeWorlds(ctx, d, volume); err != nil {
		return c, err
	}
	sort.Slice(c.Worlds, func(i, j int) bool { return c.Worlds[i].ID < c.Worlds[j].ID })
	if c.Systems, err = volumePackages(ctx, d, volume, "systems", "system.json"); err != nil {
		return c, err
	}
	c.Modules, err = volumePackages(ctx, d, volume, "modules", "module.json")
	return c, err
}

// Change is one difference between two volumes.
type Change struct {
	Kind string `json:"kind"` // world, system, module
	ID   string `json:"id"`
	// From and To are the versions in the source and the target; "" when
	// it is missing there.
	From string `json:"from"`
	To   string `json:"to"`
}

// Diff lists what copying from src over dst would change: items only in
// src, only in dst, or with different versions.
func Diff(src, dst Contents) []Change {
	var out []Change
	cmp := func(kind string, a, b map[string]string) {
		ids := map[string]bool{}
		for id := range a {
			ids[id] = true
		}
		for id := range b {
			ids[id] = true
		}
		sorted := make([]string, 0, len(ids))
		for id := range ids {
			sorted = append(sorted, id)
		}
		sort.Strings(sorted)
		for _, id := range sorted {
			va, inA := a[id]
			vb, inB := b[id]
			if inA && inB && va == vb {
				continue
			}
			if inA && va == "" {
				va = "?"
			}
			if inB && vb == "" {
				vb = "?"
			}
			out = append(out, Change{Kind: kind, ID: id, From: va, To: vb})
		}
	}
	worlds := func(ws []World) map[string]string {
		m := map[string]string{}
		for _, w := range ws {
			m[w.ID] = w.CoreVersion
			if w.SystemVersion != "" {
				m[w.ID] += " (" + w.System + " " + w.SystemVersion + ")"
			}
		}
		return m
	}
	pkgs := func(ps []Package) map[string]string {
		m := map[string]string{}
		for _, p := range ps {
			m[p.ID] = p.Version
		}
		return m
	}
	cmp("world", worlds(src.Worlds), worlds(dst.Worlds))
	cmp("system", pkgs(src.Systems), pkgs(dst.Systems))
	cmp("module", pkgs(src.Modules), pkgs(dst.Modules))
	return out
}

// WorldIDRe matches FoundryVTT world IDs (directory names).
var WorldIDRe = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$`)

// CopyOptions select what CopyVolume copies.
type CopyOptions struct {
	// Worlds copies only these worlds (replacing them in the target);
	// empty copies the whole volume, replacing the target's content.
	Worlds []string
	// Packages also copies every system and module, over the target's
	// (with Worlds).
	Packages bool
	Log      func(format string, args ...any)
}

// CopyVolume copies user data from one volume to another with busybox.
// The caller stops the FoundryVTT containers using dst first.
func CopyVolume(ctx context.Context, d *docker.Client, src, dst string, o CopyOptions) error {
	mounts := []string{src + ":/from:ro", dst + ":/to"}
	run := func(args ...string) error { return d.RunBusybox(ctx, mounts, nil, io.Discard, args...) }
	logf := o.Log
	if logf == nil {
		logf = func(string, ...any) {}
	}
	if len(o.Worlds) == 0 {
		logf("Replacing all user data in %s with %s ...", dst, src)
		if err := run("find", "/to", "-mindepth", "1", "-maxdepth", "1", "-exec", "rm", "-rf", "{}", "+"); err != nil {
			return fmt.Errorf("empty %s: %w", dst, err)
		}
		if err := run("cp", "-a", "/from/.", "/to/"); err != nil {
			return fmt.Errorf("copy %s to %s: %w", src, dst, err)
		}
		return nil
	}
	for _, w := range o.Worlds {
		if !WorldIDRe.MatchString(w) {
			return fmt.Errorf("invalid world ID %q", w)
		}
		if err := run("test", "-f", "/from/Data/worlds/"+w+"/world.json"); err != nil {
			return fmt.Errorf("world %s is not in %s", w, src)
		}
	}
	if err := run("mkdir", "-p", "/to/Data/worlds"); err != nil {
		return err
	}
	for _, w := range o.Worlds {
		logf("Copying world %s ...", w)
		if err := run("rm", "-rf", "/to/Data/worlds/"+w); err != nil {
			return err
		}
		if err := run("cp", "-a", "/from/Data/worlds/"+w, "/to/Data/worlds/"+w); err != nil {
			return fmt.Errorf("copy world %s: %w", w, err)
		}
	}
	if o.Packages {
		for _, dir := range []string{"systems", "modules"} {
			if err := run("test", "-d", "/from/Data/"+dir); err != nil {
				continue
			}
			logf("Copying %s ...", dir)
			if err := run("mkdir", "-p", "/to/Data/"+dir); err != nil {
				return err
			}
			if err := run("cp", "-a", "/from/Data/"+dir+"/.", "/to/Data/"+dir+"/"); err != nil {
				return fmt.Errorf("copy %s: %w", dir, err)
			}
		}
	}
	return nil
}
