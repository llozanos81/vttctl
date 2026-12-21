// Package selfupdate downloads and verifies vttctl releases for
// `vttctl self-update`, with the same checks as install.sh: the SHA-256
// checksum from checksums.txt and, when cosign is installed, the Sigstore
// signature of checksums.txt made by the release workflow.
package selfupdate

import (
	"bufio"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"time"

	"github.com/llozanos81/vttctl/internal/execx"
)

// Repo is the GitHub repository vttctl is released from.
const Repo = "llozanos81/vttctl"

// LatestAPI returns the newest release.
const LatestAPI = "https://api.github.com/repos/" + Repo + "/releases/latest"

// Signature identity of checksums.txt (see install.sh).
const (
	signerRe = `^https://github.com/` + Repo + `/\.github/workflows/release\.yml@refs/tags/v`
	issuer   = "https://token.actions.githubusercontent.com"
)

// Size limits for downloads.
const (
	maxBinary    = 256 << 20
	maxChecksums = 1 << 20
)

// BaseURL is the directory with a release's files: tag "latest" or e.g.
// "v1.2.3". mirror (VTTCTL_DOWNLOAD_URL) overrides it.
func BaseURL(tag, mirror string) string {
	if mirror != "" {
		return strings.TrimRight(mirror, "/")
	}
	if tag == "" || tag == "latest" {
		return "https://github.com/" + Repo + "/releases/latest/download"
	}
	return "https://github.com/" + Repo + "/releases/download/" + tag
}

// Asset is the release file for a Go architecture.
func Asset(arch string) string { return "vttctl_linux_" + arch }

// Version is a release version vX.Y.Z[-pre].
type Version struct {
	Major, Minor, Patch int
	Pre                 string
}

var versionRe = regexp.MustCompile(`^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$`)

// devRe matches `git describe` suffixes (commits after a tag, dirty trees),
// which are not releases.
var devRe = regexp.MustCompile(`(^|-)\d+-g[0-9a-f]+|dirty`)

// ParseVersion parses a release version. Development builds ("dev", a
// commit hash, "v1.2.3-4-gabcdef") are not releases and return false.
func ParseVersion(s string) (Version, bool) {
	m := versionRe.FindStringSubmatch(strings.TrimSpace(s))
	if m == nil || devRe.MatchString(m[4]) {
		return Version{}, false
	}
	n := func(x string) int { v, _ := strconv.Atoi(x); return v }
	return Version{Major: n(m[1]), Minor: n(m[2]), Patch: n(m[3]), Pre: m[4]}, true
}

// Compare returns -1, 0 or 1. A pre-release sorts before its release.
func Compare(a, b Version) int {
	for _, d := range [][2]int{{a.Major, b.Major}, {a.Minor, b.Minor}, {a.Patch, b.Patch}} {
		switch {
		case d[0] < d[1]:
			return -1
		case d[0] > d[1]:
			return 1
		}
	}
	switch {
	case a.Pre == b.Pre:
		return 0
	case a.Pre == "":
		return 1
	case b.Pre == "":
		return -1
	case a.Pre < b.Pre:
		return -1
	}
	return 1
}

// Newer reports whether candidate is a release newer than current. False
// when either is not a release version.
func Newer(candidate, current string) bool {
	c, ok1 := ParseVersion(candidate)
	v, ok2 := ParseVersion(current)
	return ok1 && ok2 && Compare(c, v) > 0
}

func get(ctx context.Context, client *http.Client, url, userAgent string) (*http.Response, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("User-Agent", userAgent)
	resp, err := client.Do(req)
	if err != nil {
		return nil, err
	}
	if resp.StatusCode != http.StatusOK {
		_ = resp.Body.Close()
		return nil, fmt.Errorf("GET %s: %s", url, resp.Status)
	}
	return resp, nil
}

// Latest returns the newest release's tag from GitHub's API.
func Latest(ctx context.Context, client *http.Client, apiURL, userAgent string) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	resp, err := get(ctx, client, apiURL, userAgent)
	if err != nil {
		return "", fmt.Errorf("find the latest vttctl release: %w", err)
	}
	defer resp.Body.Close()
	var rel struct {
		Tag string `json:"tag_name"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&rel); err != nil {
		return "", fmt.Errorf("parse the latest vttctl release: %w", err)
	}
	if _, ok := ParseVersion(rel.Tag); !ok {
		return "", fmt.Errorf("the latest release has an unexpected tag %q", rel.Tag)
	}
	return rel.Tag, nil
}

func download(ctx context.Context, client *http.Client, url, dst, userAgent string, limit int64) error {
	resp, err := get(ctx, client, url, userAgent)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	f, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o600) //nolint:gosec // our temp dir
	if err != nil {
		return err
	}
	n, err := io.Copy(f, io.LimitReader(resp.Body, limit+1))
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err != nil {
		return err
	}
	if n > limit {
		return fmt.Errorf("%s is larger than %d MiB", url, limit>>20)
	}
	return nil
}

// Download fetches asset and checksums.txt from base into dir and checks
// the asset's SHA-256. It returns the asset's path.
func Download(ctx context.Context, client *http.Client, base, asset, dir, userAgent string) (string, error) {
	bin := filepath.Join(dir, asset)
	if err := download(ctx, client, base+"/"+asset, bin, userAgent, maxBinary); err != nil {
		return "", fmt.Errorf("download %s: %w", asset, err)
	}
	sums := filepath.Join(dir, "checksums.txt")
	if err := download(ctx, client, base+"/checksums.txt", sums, userAgent, maxChecksums); err != nil {
		return "", fmt.Errorf("download checksums.txt: %w", err)
	}
	want, err := checksumFor(sums, asset)
	if err != nil {
		return "", err
	}
	got, err := fileSHA256(bin)
	if err != nil {
		return "", err
	}
	if got != want {
		return "", fmt.Errorf("checksum mismatch for %s: do not install this file", asset)
	}
	return bin, nil
}

func checksumFor(path, asset string) (string, error) {
	f, err := os.Open(path) //nolint:gosec // our temp dir
	if err != nil {
		return "", err
	}
	defer f.Close()
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		fields := strings.Fields(sc.Text())
		if len(fields) == 2 && strings.TrimPrefix(fields[1], "*") == asset {
			if _, err := hex.DecodeString(fields[0]); err != nil || len(fields[0]) != 64 {
				return "", fmt.Errorf("checksums.txt: bad checksum for %s", asset)
			}
			return strings.ToLower(fields[0]), nil
		}
	}
	if err := sc.Err(); err != nil {
		return "", err
	}
	return "", fmt.Errorf("checksums.txt has no entry for %s", asset)
}

func fileSHA256(path string) (string, error) {
	f, err := os.Open(path) //nolint:gosec // our temp dir
	if err != nil {
		return "", err
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return "", err
	}
	return hex.EncodeToString(h.Sum(nil)), nil
}

// Verify modes, as VTTCTL_VERIFY in install.sh.
const (
	VerifyAuto    = "auto"
	VerifyRequire = "require"
	VerifySkip    = "skip"
)

// ErrNoCosign means cosign is not installed.
var ErrNoCosign = errors.New("cosign is not installed")

// VerifySignature checks the Sigstore bundle of checksums.txt (already in
// dir) with cosign. It returns ErrNoCosign, without an error for mode
// auto's caller to report, when cosign is missing or the release has no
// bundle.
func VerifySignature(ctx context.Context, r execx.Runner, client *http.Client, base, dir, mode, userAgent string) error {
	switch mode {
	case VerifySkip:
		return nil
	case VerifyAuto, VerifyRequire:
	default:
		return fmt.Errorf("--verify must be auto, require or skip, not %q", mode)
	}
	if _, err := r.LookPath("cosign"); err != nil {
		if mode == VerifyRequire {
			return errors.New("cosign is required to verify the signature (https://docs.sigstore.dev/cosign/system_config/installation/)")
		}
		return ErrNoCosign
	}
	bundle := filepath.Join(dir, "checksums.txt.sigstore.json")
	if err := download(ctx, client, base+"/checksums.txt.sigstore.json", bundle, userAgent, maxChecksums); err != nil {
		if mode == VerifyRequire {
			return fmt.Errorf("this release has no signature: %w", err)
		}
		return ErrNoCosign
	}
	_, err := r.Output(ctx, execx.Cmd{Name: "cosign", Args: []string{
		"verify-blob", "--bundle", bundle,
		"--certificate-identity-regexp", signerRe,
		"--certificate-oidc-issuer", issuer,
		filepath.Join(dir, "checksums.txt"),
	}})
	if err != nil {
		return fmt.Errorf("signature check failed for checksums.txt: do not install this release: %w", err)
	}
	return nil
}
