// Package foundry handles FoundryVTT releases: version strings, the
// version compatibility table, and validating and extracting release zips.
package foundry

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

var (
	versionRe    = regexp.MustCompile(`^\d+\.\d+$`)
	versionDirRe = regexp.MustCompile(`^\d+\.\d+(\.\d+)?$`)
	// Backup file names: foundry_userdata_<version>-<YYYYMMDD>.tar[.gz|.bz2]
	backupVersionRe = regexp.MustCompile(`\d+\.\d{3}`)
	backupDateRe    = regexp.MustCompile(`-(2\d{7})\.`)
)

// ValidVersion reports whether v looks like "13.346".
func ValidVersion(v string) bool { return versionRe.MatchString(v) }

// Normalize reduces a package.json version such as "13.346.0" to the
// "<generation>.<build>" form used for directories, image tags and
// DEFAULT_VER.
func Normalize(v string) (string, error) {
	parts := strings.Split(strings.TrimSpace(v), ".")
	if len(parts) < 2 || len(parts) > 3 || !versionDirRe.MatchString(v) {
		return "", fmt.Errorf("invalid FoundryVTT version %q", v)
	}
	return parts[0] + "." + parts[1], nil
}

// Major returns the generation number of "13.346".
func Major(v string) (int, error) {
	head, _, _ := strings.Cut(v, ".")
	n, err := strconv.Atoi(head)
	if err != nil {
		return 0, fmt.Errorf("invalid FoundryVTT version %q", v)
	}
	return n, nil
}

// Compare compares dotted numeric versions, returning -1, 0 or 1.
func Compare(a, b string) int {
	as, bs := strings.Split(a, "."), strings.Split(b, ".")
	for i := 0; i < len(as) || i < len(bs); i++ {
		var x, y int
		if i < len(as) {
			x, _ = strconv.Atoi(as[i])
		}
		if i < len(bs) {
			y, _ = strconv.Atoi(bs[i])
		}
		switch {
		case x < y:
			return -1
		case x > y:
			return 1
		}
	}
	return 0
}

// Sort orders versions ascending.
func Sort(vs []string) {
	sort.Slice(vs, func(i, j int) bool { return Compare(vs[i], vs[j]) < 0 })
}

// ParseBackupName extracts the version and YYYYMMDD date from a backup file
// name. Missing parts are returned as "".
func ParseBackupName(name string) (version, date string) {
	version = backupVersionRe.FindString(name)
	if m := backupDateRe.FindStringSubmatch(name); m != nil {
		date = m[1]
	}
	return version, date
}

// Compat is one row of foundryvtt.json.
type Compat struct {
	Major  int
	NodeJS string
	Alpine string
	// MigratesFrom is the oldest generation whose world data this major
	// migrates directly. FoundryVTT keeps compatibility code for about two
	// generations ({since: N, until: N+2}), so it defaults to Major-2.
	MigratesFrom int
}

// LoadCompat reads foundryvtt.json and indexes it by major version.
func LoadCompat(path string) (map[int]Compat, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	var doc struct {
		FoundryVTT []struct {
			Version string `json:"version"`
			NodeJS  string `json:"nodejs"`
			Alpine  string `json:"alpine"`
			// Pointer: 0 is not a meaningful default.
			MigratesFrom *int `json:"migratesFrom"`
		} `json:"foundryvtt"`
	}
	if err := json.Unmarshal(data, &doc); err != nil {
		return nil, fmt.Errorf("%s: %w", path, err)
	}
	out := map[int]Compat{}
	for _, row := range doc.FoundryVTT {
		m, err := Major(row.Version)
		if err != nil {
			return nil, fmt.Errorf("%s: %w", path, err)
		}
		c := Compat{Major: m, NodeJS: row.NodeJS, Alpine: row.Alpine, MigratesFrom: m - 2}
		if row.MigratesFrom != nil {
			c.MigratesFrom = *row.MigratesFrom
		}
		out[m] = c
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("%s: no versions listed", path)
	}
	return out, nil
}

// ExtractedVersions lists FoundryVTT/<version> directories, sorted.
func ExtractedVersions(foundryDir string) ([]string, error) {
	entries, err := os.ReadDir(foundryDir)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	var out []string
	for _, e := range entries {
		if e.IsDir() && versionDirRe.MatchString(e.Name()) {
			out = append(out, e.Name())
		}
	}
	Sort(out)
	return out, nil
}

// ZipNames are the download file names tried for a version, newest naming
// first.
func ZipNames(version string) []string {
	return []string{
		"FoundryVTT-" + version + ".zip",
		"FoundryVTT-Node-" + version + ".zip",
		"FoundryVTT-Linux-" + version + ".zip",
	}
}

// FindZip returns the downloaded zip for version.
func FindZip(downloads, version string) (string, error) {
	for _, n := range ZipNames(version) {
		p := filepath.Join(downloads, n)
		if _, err := os.Stat(p); err == nil {
			return p, nil
		}
	}
	return "", fmt.Errorf("no zip for FoundryVTT %s in %s (tried %s); run `vttctl download <url>` first",
		version, downloads, strings.Join(ZipNames(version), ", "))
}

// DownloadedVersions lists versions that have a zip in downloads.
func DownloadedVersions(downloads string) ([]string, error) {
	entries, err := os.ReadDir(downloads)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	re := regexp.MustCompile(`^FoundryVTT-(?:Node-|Linux-)?(\d+\.\d+)\.zip$`)
	var out []string
	for _, e := range entries {
		if m := re.FindStringSubmatch(e.Name()); m != nil {
			out = append(out, m[1])
		}
	}
	Sort(out)
	return out, nil
}

// CheckRestore reports whether user data last written by FoundryVTT
// dataVersion can run on target. newest is the newest version that wrote
// the data (the server or any world); oldest is the oldest world. Either may
// be "" when unknown, and then that check is skipped.
//
// FoundryVTT migrates data forward when a world is launched but never
// backward ("Documents from a core version newer than the running version
// cannot be migrated"), and only keeps migrations for a few generations.
func CheckRestore(compat map[int]Compat, newest, oldest, target string) error {
	if newest != "" && Compare(newest, target) > 0 {
		return fmt.Errorf("the data was written by FoundryVTT %s, newer than %s: FoundryVTT cannot downgrade data; restore into %s or newer", newest, target, newest)
	}
	tm, err := Major(target)
	if err != nil {
		return err
	}
	c, ok := compat[tm]
	if !ok {
		return fmt.Errorf("FoundryVTT %d is not supported", tm)
	}
	if oldest == "" {
		return nil
	}
	om, err := Major(oldest)
	if err != nil {
		return err
	}
	if om < c.MigratesFrom {
		return fmt.Errorf("a world was last migrated by FoundryVTT %s, but %s only migrates data from v%d or newer: "+
			"upgrade in steps instead (restore into v%d, launch every world once, back up, and repeat up to v%d)",
			oldest, target, c.MigratesFrom, min(om+2, tm-1), tm)
	}
	return nil
}
