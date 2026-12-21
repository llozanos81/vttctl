package backup

import (
	"archive/tar"
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"time"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/foundry"
)

// ManifestName is the first entry of every archive vttctl creates. Restores
// never extract it.
const ManifestName = "vttctl-backup.json"

// maxJSON bounds manifest and world.json reads from untrusted archives.
const maxJSON = 1 << 20

// World is one FoundryVTT world found in the user data.
type World struct {
	ID            string `json:"id"`
	Title         string `json:"title,omitempty"`
	CoreVersion   string `json:"coreVersion,omitempty"` // last FoundryVTT version that migrated it
	System        string `json:"system,omitempty"`
	SystemVersion string `json:"systemVersion,omitempty"`
}

// Manifest describes what a backup contains and which FoundryVTT wrote it.
// It lets restore pick a FoundryVTT version that can read the data.
type Manifest struct {
	Format int `json:"format"`
	// FoundryVersion is the FoundryVTT version that ran on the data when
	// the backup was taken ("" when unknown).
	FoundryVersion string    `json:"foundryVersion,omitempty"`
	Created        time.Time `json:"created,omitzero"`
	Vttctl         string    `json:"vttctl,omitempty"`
	Worlds         []World   `json:"worlds"`
	// Source is "archive" (vttctl manifest), "scan" (read from world.json
	// files in an archive without one) or "volume".
	Source string `json:"source,omitempty"`
}

// Newest is the newest FoundryVTT version that wrote the data: the oldest
// version it can be restored into.
func (m Manifest) Newest() string {
	v := m.FoundryVersion
	for _, w := range m.Worlds {
		if w.CoreVersion != "" && (v == "" || foundry.Compare(w.CoreVersion, v) > 0) {
			v = w.CoreVersion
		}
	}
	return v
}

// Oldest is the oldest world version: it decides whether a FoundryVTT
// version can still migrate the data.
func (m Manifest) Oldest() string {
	v := ""
	for _, w := range m.Worlds {
		if w.CoreVersion != "" && (v == "" || foundry.Compare(w.CoreVersion, v) < 0) {
			v = w.CoreVersion
		}
	}
	if v == "" {
		return m.FoundryVersion
	}
	return v
}

// worldJSON covers world.json from v9 ("name") to v14 ("id").
type worldJSON struct {
	ID            string `json:"id"`
	Name          string `json:"name"`
	Title         string `json:"title"`
	CoreVersion   string `json:"coreVersion"`
	System        string `json:"system"`
	SystemVersion string `json:"systemVersion"`
}

func (w worldJSON) world(fallbackID string) World {
	id := w.ID
	if id == "" {
		id = w.Name
	}
	if id == "" {
		id = fallbackID
	}
	core := w.CoreVersion
	if v, err := foundry.Normalize(core); err == nil {
		core = v
	} else {
		core = ""
	}
	return World{ID: id, Title: w.Title, CoreVersion: core, System: w.System, SystemVersion: w.SystemVersion}
}

// VolumeWorlds reads every Data/worlds/*/world.json in a user-data volume.
// A volume without worlds returns an empty list.
func VolumeWorlds(ctx context.Context, d *docker.Client, volume string) ([]World, error) {
	var out strings.Builder
	err := d.RunBusybox(ctx, []string{volume + ":/source:ro"}, nil, &out,
		"find", "/source/Data/worlds", "-mindepth", "2", "-maxdepth", "2", "-name", "world.json", "-type", "f", "-exec", "cat", "{}", "+")
	if err != nil && out.Len() == 0 {
		// find fails when Data/worlds does not exist yet.
		return []World{}, nil //nolint:nilerr // an empty volume has no worlds
	}
	worlds := []World{}
	dec := json.NewDecoder(strings.NewReader(out.String()))
	for i := 1; ; i++ {
		var w worldJSON
		if err := dec.Decode(&w); err != nil {
			if errors.Is(err, io.EOF) {
				break
			}
			return worlds, fmt.Errorf("parse world.json in volume %s: %w", volume, err)
		}
		worlds = append(worlds, w.world(fmt.Sprintf("world-%d", i)))
	}
	return worlds, nil
}

// writeManifestEntry writes m as the first tar entry, without the
// end-of-archive marker, so busybox's tar stream can follow it.
func writeManifestEntry(w io.Writer, m Manifest) error {
	data, err := json.MarshalIndent(m, "", "  ")
	if err != nil {
		return err
	}
	tw := tar.NewWriter(w)
	mod := m.Created
	if mod.IsZero() {
		mod = time.Now()
	}
	if err := tw.WriteHeader(&tar.Header{Name: ManifestName, Mode: 0o644, Size: int64(len(data)), ModTime: mod, Typeflag: tar.TypeReg}); err != nil {
		return err
	}
	if _, err := tw.Write(data); err != nil {
		return err
	}
	return tw.Flush() // not Close: no end-of-archive blocks
}

// ReadManifest returns the manifest stored as the archive's first entry.
// ok is false for archives without one (older vttctl, other tools).
func ReadManifest(path string) (m Manifest, ok bool, err error) {
	rc, err := open(path)
	if err != nil {
		return m, false, err
	}
	defer rc.Close()
	tr := tar.NewReader(rc)
	h, err := tr.Next()
	if err != nil || h.Name != ManifestName {
		return m, false, nil //nolint:nilerr // not a vttctl manifest
	}
	if err := json.NewDecoder(io.LimitReader(tr, maxJSON)).Decode(&m); err != nil {
		return m, false, fmt.Errorf("%s: invalid %s: %w", filepath.Base(path), ManifestName, err)
	}
	m.Source = "archive"
	return m, true, nil
}

// sidecarPath is where the manifest of an archive is cached.
func sidecarPath(archive string) string { return archive + ".json" }

// readSidecarManifest loads <archive>.json.
func readSidecarManifest(archive string) (Manifest, bool) {
	b, err := os.ReadFile(sidecarPath(archive))
	if err != nil {
		return Manifest{}, false
	}
	var m Manifest
	if json.Unmarshal(b, &m) != nil {
		return Manifest{}, false
	}
	return m, true
}

// WriteSidecar caches m next to the archive.
func WriteSidecar(archive string, m Manifest) error {
	data, err := json.MarshalIndent(m, "", "  ")
	if err != nil {
		return err
	}
	return config.WriteFileAtomic(sidecarPath(archive), append(data, '\n'), 0o644)
}

var worldJSONRe = regexp.MustCompile(`^Data/worlds/([^/]+)/world\.json$`)

// Inspect describes an archive: its manifest when it has one, otherwise
// the worlds found by reading the whole archive (slow for large files).
// The version in a vttctl file name is used as the FoundryVTT version.
func Inspect(path string) (Manifest, error) {
	if m, ok := readSidecarManifest(path); ok {
		return m, nil
	}
	if m, ok, err := ReadManifest(path); err != nil || ok {
		return m, err
	}
	strip, err := DetectStrip(path)
	if err != nil {
		return Manifest{}, err
	}
	rc, err := open(path)
	if err != nil {
		return Manifest{}, err
	}
	defer rc.Close()
	m := Manifest{Format: 1, Source: "scan", Worlds: []World{}}
	m.FoundryVersion, _ = foundry.ParseBackupName(filepath.Base(path))
	tr := tar.NewReader(bufio.NewReaderSize(rc, 1<<20))
	for {
		h, err := tr.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return Manifest{}, fmt.Errorf("%s: %w", filepath.Base(path), err)
		}
		name, ok := stripName(h.Name, strip)
		if !ok || (h.Typeflag != tar.TypeReg && h.Typeflag != tar.TypeRegA) { //nolint:staticcheck // TypeRegA appears in old archives
			continue
		}
		if mm := worldJSONRe.FindStringSubmatch(name); mm != nil {
			var w worldJSON
			if err := json.NewDecoder(io.LimitReader(tr, maxJSON)).Decode(&w); err == nil {
				m.Worlds = append(m.Worlds, w.world(mm[1]))
			}
		}
	}
	return m, nil
}

// stripName cleans an archive path and removes strip leading components.
// ok is false when nothing is left or the path is unsafe.
func stripName(name string, strip int) (string, bool) {
	var parts []string
	for _, p := range strings.Split(name, "/") {
		switch p {
		case "", ".":
			continue
		case "..":
			return "", false
		}
		parts = append(parts, p)
	}
	if len(parts) <= strip {
		return "", false
	}
	return strings.Join(parts[strip:], "/"), true
}
