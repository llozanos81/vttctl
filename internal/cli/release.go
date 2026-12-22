package cli

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/assets"
	"github.com/llozanos81/vttctl/internal/build"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/home"
)

func (a *App) downloadCmd() *cobra.Command {
	var urlFile string
	cmd := withEnv(&cobra.Command{
		Use:     "download <timed-url>",
		GroupID: groupRelease,
		Short:   "Download and extract a FoundryVTT release",
		Long: `Download a FoundryVTT release from a timed URL, validate it and extract it.

On foundryvtt.com open "Purchased Licenses", choose the Linux or Node.js
build and copy the timed URL. Quote it: it contains '&'.`,
		Example: `  vttctl download "https://foundryvtt.com/releases/download?build=346&platform=node&response_type=..."
  vttctl download --url-file /path/to/url.txt   # the file is deleted after reading`,
		Args: cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			raw, err := downloadURL(args, urlFile)
			if err != nil {
				return err
			}
			_, err = a.download(cmd.Context(), raw)
			return err
		},
	})
	cmd.Flags().StringVar(&urlFile, "url-file", "", "read the timed URL from this file and delete it (keeps the token out of process lists)")
	return cmd
}

// downloadURL takes the URL from the argument or, with --url-file, from a
// file that is removed once read.
func downloadURL(args []string, urlFile string) (string, error) {
	switch {
	case len(args) == 1 && urlFile != "":
		return "", errors.New("pass the URL as an argument or with --url-file, not both")
	case len(args) == 1:
		return args[0], nil
	case urlFile != "":
		b, err := os.ReadFile(urlFile)
		_ = os.Remove(urlFile)
		if err != nil {
			return "", fmt.Errorf("read --url-file: %w", err)
		}
		return strings.TrimSpace(string(b)), nil
	}
	return "", errors.New("missing the timed URL")
}

// download fetches a release, stores it in downloads/ and extracts it.
func (a *App) download(ctx context.Context, raw string) (string, error) {
	u, err := url.Parse(raw)
	if err != nil || u.Scheme != "https" || u.Host == "" {
		return "", errors.New("the download URL must be an https:// timed URL from foundryvtt.com")
	}
	if h := u.Hostname(); h != "foundryvtt.com" && !strings.HasSuffix(h, ".foundryvtt.com") {
		a.Log.Warnf("%s is not a foundryvtt.com host; continuing anyway.", h)
	}
	if err := home.EnsureDirs(a.Paths); err != nil {
		return "", err
	}
	if _, err := home.SyncAssets(a.Paths); err != nil {
		return "", err
	}
	// The URL contains a personal token: log only the host.
	a.Log.Infof("Downloading FoundryVTT from %s ...", u.Host)
	tmp, err := os.CreateTemp(a.Paths.Downloads(), ".download-*.partial")
	if err != nil {
		return "", err
	}
	defer os.Remove(tmp.Name())
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, raw, nil)
	if err != nil {
		_ = tmp.Close()
		return "", err
	}
	resp, err := a.HTTP.Do(req)
	if err != nil {
		_ = tmp.Close()
		return "", fmt.Errorf("download failed: %w", redactURL(err, raw))
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		_ = tmp.Close()
		return "", fmt.Errorf("download failed: HTTP %d (timed URLs expire after a few minutes; copy a new one)", resp.StatusCode)
	}
	n, err := io.Copy(tmp, &progress{r: resp.Body, total: resp.ContentLength, log: a.Log.Infof, enabled: a.Prompt.Interactive})
	if cerr := tmp.Close(); err == nil {
		err = cerr
	}
	if err != nil {
		return "", fmt.Errorf("download failed: %w", redactURL(err, raw))
	}
	a.Log.Infof("Downloaded %.1f MiB.", float64(n)/1024/1024)

	rel, err := foundry.InspectZip(tmp.Name())
	if err != nil {
		return "", err
	}
	if err := a.checkSupported(rel.Version); err != nil {
		return "", err
	}
	final := filepath.Join(a.Paths.Downloads(), foundry.ZipName(rel, raw))
	if err := os.Rename(tmp.Name(), final); err != nil {
		return "", err
	}
	a.Log.OKf("Saved FoundryVTT %s as %s.", rel.Version, filepath.Base(final))
	return rel.Version, a.extract(rel.Version)
}

// redactURL removes the timed URL (which carries a token) from errors.
func redactURL(err error, raw string) error {
	return errors.New(strings.ReplaceAll(err.Error(), raw, "<timed-url>"))
}

type progress struct {
	r       io.Reader
	total   int64
	done    int64
	next    int64
	log     func(string, ...any)
	enabled bool
}

func (p *progress) Read(b []byte) (int, error) {
	n, err := p.r.Read(b)
	p.done += int64(n)
	if p.enabled && p.total > 0 && p.done*10 >= p.next*p.total && p.next <= 10 {
		p.log("  %3d%% (%.0f of %.0f MiB)", p.next*10, float64(p.done)/1048576, float64(p.total)/1048576)
		p.next++
	}
	return n, err
}

func (a *App) checkSupported(version string) error {
	compat, err := foundry.LoadCompat(a.Paths.FoundryJSON())
	if err != nil {
		return err
	}
	major, err := foundry.Major(version)
	if err != nil {
		return err
	}
	if _, ok := compat[major]; !ok {
		var majors []string
		for m := range compat {
			majors = append(majors, strconv.Itoa(m))
		}
		foundry.Sort(majors)
		return fmt.Errorf("FoundryVTT %d is not supported (supported: %s)", major, strings.Join(majors, ", "))
	}
	return nil
}

func (a *App) extractCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "extract <version>",
		GroupID: groupRelease,
		Short:   "Extract a downloaded release (download does this automatically)",
		Args:    cobra.ExactArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			if !foundry.ValidVersion(args[0]) {
				return fmt.Errorf("invalid version %q, expected e.g. 13.346", args[0])
			}
			return a.extract(args[0])
		},
	})
}

// extract unpacks downloads/<zip> into FoundryVTT/<version>, replacing a
// previous extraction only after the new one is validated.
func (a *App) extract(version string) error {
	zipPath, err := foundry.FindZip(a.Paths.Downloads(), version)
	if err != nil {
		return err
	}
	if err := home.EnsureDirs(a.Paths); err != nil {
		return err
	}
	a.Log.Infof("Extracting FoundryVTT %s ...", version)
	tmp, err := os.MkdirTemp(a.Paths.Foundry(), ".extract-"+version+"-*")
	if err != nil {
		return err
	}
	defer os.RemoveAll(tmp)
	if err := foundry.Extract(zipPath, tmp); err != nil {
		return err
	}
	got, err := foundry.ValidateApp(tmp)
	if err != nil {
		return err
	}
	if got != version {
		return fmt.Errorf("%s contains FoundryVTT %s, not %s", filepath.Base(zipPath), got, version)
	}
	// Electron builds keep package.json under resources/app.
	if _, err := os.Stat(filepath.Join(tmp, "package.json")); os.IsNotExist(err) {
		if data, err := os.ReadFile(filepath.Join(tmp, "resources", "app", "package.json")); err == nil {
			//nolint:gosec // tmp is a directory vttctl just created
			if err := os.WriteFile(filepath.Join(tmp, "package.json"), data, 0o644); err != nil {
				return err
			}
		}
	}
	if _, err := os.Stat(filepath.Join(tmp, "foundryvtt")); err == nil {
		if err := os.Chmod(filepath.Join(tmp, "foundryvtt"), 0o755); err != nil {
			return err
		}
	}
	// Diagnostics helper shipped inside the image.
	if data, err := fs.ReadFile(assets.Home(), "FoundryVTT/topdirsize.sh"); err == nil {
		if err := os.WriteFile(filepath.Join(tmp, "topdirsize.sh"), data, 0o755); err != nil {
			return err
		}
	}
	if err := os.Chmod(tmp, 0o755); err != nil {
		return err
	}
	dest := a.Paths.VersionDir(version)
	if err := os.RemoveAll(dest); err != nil {
		return err
	}
	if err := os.Rename(tmp, dest); err != nil {
		return err
	}
	a.Log.OKf("Extracted FoundryVTT %s. Next: `vttctl build %s`.", version, version)
	return nil
}

func (a *App) buildCmd() *cobra.Command {
	var force bool
	cmd := withEnv(&cobra.Command{
		Use:     "build [version]",
		GroupID: groupRelease,
		Short:   "Build the Docker image foundryvtt:<version>",
		Long: `Render the Dockerfile for an extracted version and build the image
foundryvtt:<version>. Existing images are kept unless --force is given.`,
		Args: cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			if _, err := home.SyncAssets(a.Paths); err != nil {
				return err
			}
			versions, err := a.buildableVersions()
			if err != nil {
				return err
			}
			v, err := a.chooseVersion(firstArg(args), versions, "build")
			if err != nil {
				return err
			}
			return a.build(cmd.Context(), v, force)
		},
	})
	cmd.Flags().BoolVar(&force, "force", false, "rebuild even if the image exists")
	return cmd
}

func (a *App) buildableVersions() ([]string, error) {
	compat, err := foundry.LoadCompat(a.Paths.FoundryJSON())
	if err != nil {
		return nil, err
	}
	all, err := foundry.ExtractedVersions(a.Paths.Foundry())
	if err != nil {
		return nil, err
	}
	var out []string
	for _, v := range all {
		if m, err := foundry.Major(v); err == nil {
			if _, ok := compat[m]; ok {
				out = append(out, v)
			}
		}
	}
	return out, nil
}

func (a *App) build(ctx context.Context, version string, force bool) error {
	if _, err := home.SyncAssets(a.Paths); err != nil {
		return err
	}
	tag := docker.Image(version)
	if !force && a.Docker.ImageExists(ctx, tag) {
		a.Log.OKf("Image %s already exists; use --force to rebuild.", tag)
		return nil
	}
	compat, err := foundry.LoadCompat(a.Paths.FoundryJSON())
	if err != nil {
		return err
	}
	major, err := foundry.Major(version)
	if err != nil {
		return err
	}
	c, ok := compat[major]
	if !ok {
		return fmt.Errorf("FoundryVTT %d is not in %s", major, a.Paths.FoundryJSON())
	}
	now := a.Now()
	var df bytes.Buffer
	if err := build.RenderDockerfile(&df, build.Data{
		Major: major, FullVersion: version, NodeJS: c.NodeJS, Alpine: c.Alpine,
		Date: now.Format("2006-01-02"), Time: now.Format("15:04:05"),
	}); err != nil {
		return err
	}
	if err := config.WriteFileAtomic(a.Paths.Dockerfile(), df.Bytes(), 0o644); err != nil {
		return err
	}
	if err := config.WriteFileAtomic(a.Paths.DockerIgnore(), []byte(build.DockerIgnore(version, isElectron(a.Paths.Foundry(), version))), 0o644); err != nil {
		return err
	}
	a.Log.Infof("Building %s (Node.js %s, Alpine %s) ...", tag, c.NodeJS, c.Alpine)
	err = a.Docker.Build(ctx, a.Paths.Dockerfile(), a.Paths.Foundry(), tag, map[string]string{
		"BUILD_VER":   version,
		"TIMEZONE":    a.Cfg.Timezone,
		"FOUNDRY_UID": strconv.Itoa(a.Cfg.FoundryUID),
		"FOUNDRY_GID": strconv.Itoa(a.Cfg.FoundryGID),
	})
	if err != nil {
		return err
	}
	a.Log.OKf("Built %s.", tag)
	if a.Cfg.DefaultVer == "" {
		if err := config.SetKey(a.Paths.Env(), "DEFAULT_VER", version); err != nil {
			return err
		}
		a.Log.Infof("DEFAULT_VER set to %s. Next: `vttctl start`.", version)
		return a.reloadConfig()
	}
	return nil
}

func (a *App) cleanupCmd() *cobra.Command {
	var all bool
	cmd := withEnv(&cobra.Command{
		Use:     "cleanup [version]",
		GroupID: groupRelease,
		Short:   "Delete a version's zip, extracted files and image (--all: every version)",
		Long: `Delete the downloaded zip, the extracted directory and the Docker image of
one FoundryVTT version. With --all, stop the containers and delete every
version. User data (the Docker volume) and backups are never touched.`,
		Args: cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			ctx := cmd.Context()
			versions, err := a.knownVersions(ctx)
			if err != nil {
				return err
			}
			if all {
				if err := confirmOrCancel(a.Prompt, fmt.Sprintf("Stop FoundryVTT and delete every version (%s)? Backups and user data are kept.", orNone(versions))); err != nil {
					return err
				}
				if err := a.Docker.Compose(ctx, false, "down", "--remove-orphans"); err != nil {
					return err
				}
				if id, _ := a.Docker.Container(ctx, docker.DevProject, docker.AppService); id != "" {
					if err := a.Docker.Compose(ctx, true, "down", "--remove-orphans"); err != nil {
						return err
					}
				}
				if err := a.checkRemovable(ctx, versions, false); err != nil {
					return err
				}
				for _, v := range versions {
					if err := a.removeVersion(ctx, v); err != nil {
						return err
					}
				}
				a.Log.OKf("All versions removed.")
				return nil
			}
			v, err := a.chooseVersion(firstArg(args), versions, "delete")
			if err != nil {
				return err
			}
			if err := a.checkRemovable(ctx, []string{v}, true); err != nil {
				return err
			}
			if err := confirmOrCancel(a.Prompt, fmt.Sprintf("Delete the zip, extracted files and image of FoundryVTT %s?", v)); err != nil {
				return err
			}
			if err := a.removeVersion(ctx, v); err != nil {
				return err
			}
			a.Log.OKf("FoundryVTT %s removed.", v)
			return nil
		},
	})
	cmd.Flags().BoolVar(&all, "all", false, "remove every version")
	return cmd
}

// knownVersions is the union of downloaded, extracted and built versions.
func (a *App) knownVersions(ctx context.Context) ([]string, error) {
	seen := map[string]bool{}
	var out []string
	add := func(vs []string) {
		for _, v := range vs {
			if !seen[v] && foundry.ValidVersion(v) {
				seen[v] = true
				out = append(out, v)
			}
		}
	}
	d, err := foundry.DownloadedVersions(a.Paths.Downloads())
	if err != nil {
		return nil, err
	}
	add(d)
	e, err := foundry.ExtractedVersions(a.Paths.Foundry())
	if err != nil {
		return nil, err
	}
	add(e)
	if imgs, err := a.Docker.ImageVersions(ctx); err == nil {
		add(imgs)
	}
	foundry.Sort(out)
	return out, nil
}

// checkRemovable refuses, before anything is deleted, versions that a
// container uses and, for a single deletion, DEFAULT_VER (`start` would
// fail; /admin always confirms with --yes, so a warning is not enough).
func (a *App) checkRemovable(ctx context.Context, versions []string, single bool) error {
	for _, v := range versions {
		if single && v == a.Cfg.DefaultVer {
			return fmt.Errorf("FoundryVTT %s is DEFAULT_VER: make another version the default first (vttctl default <version>)", v)
		}
		if a.Docker.ImageInUse(ctx, docker.Image(v)) {
			return fmt.Errorf("FoundryVTT %s is in use by a container (running or stopped): switch versions, or remove the containers with `vttctl clean`, first", v)
		}
	}
	return nil
}

func (a *App) removeVersion(ctx context.Context, v string) error {
	for _, n := range foundry.ZipNames(v) {
		if err := os.Remove(filepath.Join(a.Paths.Downloads(), n)); err == nil {
			a.Log.Infof("Deleted downloads/%s", n)
		} else if !os.IsNotExist(err) {
			return err
		}
	}
	if _, err := os.Stat(a.Paths.VersionDir(v)); err == nil {
		if err := os.RemoveAll(a.Paths.VersionDir(v)); err != nil {
			return err
		}
		a.Log.Infof("Deleted FoundryVTT/%s/", v)
	}
	if a.Docker.ImageExists(ctx, docker.Image(v)) {
		if err := a.Docker.RemoveImage(ctx, docker.Image(v)); err != nil {
			return fmt.Errorf("remove image (is it running?): %w", err)
		}
		a.Log.Infof("Deleted image %s", docker.Image(v))
	}
	return nil
}

// isElectron reports whether the extracted version is the Electron "Linux"
// build, whose server lives in resources/app.
func isElectron(foundryDir, version string) bool {
	_, err := os.Stat(filepath.Join(foundryDir, version, "resources", "app", "main.js"))
	return err == nil
}
