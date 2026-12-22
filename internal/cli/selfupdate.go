package cli

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/execx"
	"github.com/llozanos81/vttctl/internal/selfupdate"
)

// Environment variables of the delegation to a newer ~/.vttctl/bin/vttctl.
const (
	envNoDelegate = "VTTCTL_NO_DELEGATE"
	envPathBinary = "VTTCTL_PATH_BINARY"
)

type selfUpdateOpts struct {
	version, verify  string
	check, noRefresh bool
	force            bool
}

func (a *App) selfUpdateCmd() *cobra.Command {
	var o selfUpdateOpts
	cmd := &cobra.Command{
		Use:     "self-update",
		GroupID: groupSetup,
		Short:   "Upgrade vttctl itself, the /admin page and the login service",
		Long: `Download a vttctl release from GitHub (the latest by default), check its
SHA-256 checksum and, if cosign is installed, its signature, then install it
and apply it like ` + "`vttctl refresh`" + `: the /admin agent, the login service
and nginx are recreated with the new version. FoundryVTT keeps running.

It replaces ~/.vttctl/bin/vttctl (used by /admin, the login service and the
vttctl service) and the vttctl you ran, if it can write to it. When /admin
runs the update, the vttctl on the server's PATH is not reachable: it then
runs the newer ~/.vttctl/bin/vttctl for you and says so, until you update
it with ` + "`vttctl self-update`" + ` or install.sh.

VTTCTL_DOWNLOAD_URL points at a mirror with the release files.`,
		Example: `  vttctl self-update --check
  vttctl self-update
  vttctl self-update --version v1.4.0`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.selfUpdate(cmd.Context(), o) },
	}
	f := cmd.Flags()
	f.StringVar(&o.version, "version", "", "release tag to install, e.g. v1.4.0 (default: the latest)")
	f.StringVar(&o.verify, "verify", selfupdate.VerifyAuto, "signature check with cosign: auto, require or skip")
	f.BoolVar(&o.check, "check", false, "only report whether a newer release exists")
	f.BoolVar(&o.noRefresh, "no-refresh", false, "install without recreating the services")
	f.BoolVar(&o.force, "force", false, "reinstall the same version, or install an older one")
	return cmd
}

func (a *App) userAgent() string { return "vttctl/" + a.Version }

func (a *App) latestURL() string {
	if a.ReleaseAPI != "" {
		return a.ReleaseAPI
	}
	return selfupdate.LatestAPI
}

func (a *App) selfUpdate(ctx context.Context, o selfUpdateOpts) error {
	mirror := os.Getenv("VTTCTL_DOWNLOAD_URL")
	if a.ReleaseBase != "" {
		mirror = a.ReleaseBase
	}
	tag := o.version
	if tag != "" {
		if _, ok := selfupdate.ParseVersion(tag); !ok {
			return fmt.Errorf("--version %q must look like v1.4.0", tag)
		}
		if !strings.HasPrefix(tag, "v") {
			tag = "v" + tag
		}
	}
	if tag == "" && (mirror == "" || o.check) {
		latest, err := selfupdate.Latest(ctx, a.HTTP, a.latestURL(), a.userAgent())
		if err != nil {
			return err
		}
		tag = latest
	}
	if o.check {
		fmt.Fprintf(a.Stdout, "Installed: %s\nLatest:    %s\n", a.Version, tag)
		switch {
		case selfupdate.Newer(tag, a.Version):
			fmt.Fprintln(a.Stdout, "A newer vttctl is available: run `vttctl self-update`.")
		case !isRelease(a.Version):
			fmt.Fprintln(a.Stdout, "This is a development build.")
		default:
			fmt.Fprintln(a.Stdout, "vttctl is up to date.")
		}
		return nil
	}
	if tag != "" && !o.force && isRelease(a.Version) && !selfupdate.Newer(tag, a.Version) {
		a.Log.OKf("vttctl %s is up to date (latest: %s). --force reinstalls it.", a.Version, tag)
		return nil
	}

	bin := a.Paths.AgentBinary()
	if err := os.MkdirAll(filepath.Dir(bin), 0o755); err != nil {
		return err
	}
	// Download next to the target, so the new binary is renamed into
	// place and never seen half-written.
	tmp, err := os.MkdirTemp(filepath.Dir(bin), ".update-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(tmp)
	base := selfupdate.BaseURL(tag, mirror)
	asset := selfupdate.Asset(runtime.GOARCH)
	if tag == "" {
		tag = "from " + base
	}
	a.Log.Infof("Downloading %s %s ...", asset, tag)
	file, err := selfupdate.Download(ctx, a.HTTP, base, asset, tmp, a.userAgent())
	if err != nil {
		return err
	}
	switch err := selfupdate.VerifySignature(ctx, a.Runner, a.HTTP, base, tmp, o.verify, a.userAgent()); {
	case errors.Is(err, selfupdate.ErrNoCosign):
		a.Log.Infof("Checked the SHA-256 checksum. Install cosign to also verify the release signature.")
	case err != nil:
		return err
	case o.verify == selfupdate.VerifySkip:
		a.Log.Warnf("Checked the SHA-256 checksum only (--verify skip).")
	default:
		a.Log.Infof("Verified the checksum and the release signature.")
	}
	if err := os.Chmod(file, 0o755); err != nil { //nolint:gosec // an executable
		return err
	}
	out, err := a.Runner.Output(ctx, execx.Cmd{Name: file, Args: []string{"version"}})
	if err != nil {
		return fmt.Errorf("the downloaded vttctl does not run on this server: %w", err)
	}
	newVersion := versionFromOutput(string(out))
	if !o.force && isRelease(a.Version) && !selfupdate.Newer(newVersion, a.Version) {
		a.Log.OKf("vttctl %s is up to date (downloaded %s). --force installs it anyway.", a.Version, newVersion)
		return nil
	}
	if err := os.Rename(file, bin); err != nil { //nolint:gosec // both paths are under the vttctl home
		return err
	}
	if err := config.WriteFileAtomic(a.Paths.AgentBinaryVersion(), []byte(newVersion+"\n"), 0o644); err != nil {
		return err
	}
	a.Log.OKf("Installed vttctl %s in %s.", newVersion, bin)
	a.replacePathBinaries(bin, newVersion)

	if o.noRefresh {
		a.Log.Infof("Run `vttctl refresh` to apply it to /admin and the login service.")
		return nil
	}
	if errors.Is(a.cfgErr, config.ErrNotFound) {
		return nil
	}
	a.Log.Infof("Applying vttctl %s (/admin reconnects in a moment) ...", newVersion)
	// The new binary is in place: hand the installation lock to the
	// refresh it runs, which takes the lock itself.
	a.Close()
	return a.Runner.Run(ctx, execx.Cmd{
		Name: bin, Args: []string{"--home", a.Paths.Home, "refresh"},
		Stdout: a.Stdout, Stderr: a.Stderr,
		Env: append(os.Environ(), envNoDelegate+"=1"),
	})
}

// replacePathBinaries copies the new vttctl over the one that was run (and
// the one on PATH that delegated to it), when it can write there.
func (a *App) replacePathBinaries(bin, version string) {
	var targets []string
	if a.Executable != nil {
		if self, err := a.Executable(); err == nil {
			targets = append(targets, self)
		}
	}
	if p := os.Getenv(envPathBinary); p != "" {
		targets = append(targets, p)
	}
	seen := map[string]bool{}
	for _, t := range targets {
		real, err := filepath.EvalSymlinks(t)
		if err != nil || seen[real] || real == bin {
			continue
		}
		seen[real] = true
		if err := copyExecutable(bin, real); err != nil {
			a.Log.Warnf("Could not update %s (%v): run `sudo install -m 0755 %s %s`, or install.sh. Until then it runs %s for you.", real, err, bin, real, bin)
			continue
		}
		a.Log.OKf("Updated %s to %s.", real, version)
	}
}

// copyExecutable replaces dst atomically with a copy of src.
func copyExecutable(src, dst string) error {
	in, err := os.Open(src) //nolint:gosec // vttctl's own binary
	if err != nil {
		return err
	}
	defer in.Close()
	tmp, err := os.CreateTemp(filepath.Dir(dst), ".vttctl-*.tmp")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	if _, err := io.Copy(tmp, in); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Chmod(0o755); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	return os.Rename(tmp.Name(), dst) //nolint:gosec // dst is this executable or VTTCTL_PATH_BINARY
}

// versionFromOutput reads "vttctl v1.2.3 (linux/amd64, go1.27)".
func versionFromOutput(s string) string {
	f := strings.Fields(s)
	if len(f) >= 2 && f[0] == "vttctl" {
		return f[1]
	}
	return strings.TrimSpace(s)
}

func isRelease(v string) bool {
	_, ok := selfupdate.ParseVersion(v)
	return ok
}

// homeBinaryVersion is the version recorded for ~/.vttctl/bin/vttctl.
func (a *App) homeBinaryVersion() string {
	b, err := os.ReadFile(a.Paths.AgentBinaryVersion())
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(b))
}

// delegate runs ~/.vttctl/bin/vttctl instead of this binary when that one
// is a newer release (installed by `self-update` from /admin), so that an
// old copy on PATH never rewrites the managed files with older ones.
func (a *App) delegate() error {
	if a.Exec == nil || a.Executable == nil || os.Getenv(envNoDelegate) != "" {
		return nil
	}
	home := a.homeBinaryVersion()
	if !selfupdate.Newer(home, a.Version) {
		return nil
	}
	self, err := a.Executable()
	if err != nil {
		return nil //nolint:nilerr // keep running this binary
	}
	if self, err = filepath.EvalSymlinks(self); err != nil {
		return nil //nolint:nilerr // keep running this binary
	}
	bin := a.Paths.AgentBinary()
	if self == bin {
		return nil
	}
	if info, err := os.Stat(bin); err != nil || info.Mode()&0o111 == 0 {
		return nil //nolint:nilerr // nothing to delegate to
	}
	fmt.Fprintf(a.Stderr, "Note: %s is vttctl %s, older than %s (%s): running that one. Update this copy with `vttctl self-update`.\n", self, a.Version, bin, home)
	env := append(os.Environ(), envNoDelegate+"=1", envPathBinary+"="+self)
	return a.Exec(bin, append([]string{bin}, a.Args...), env)
}
