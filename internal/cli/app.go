// Package cli defines the vttctl commands. Commands only parse flags, call
// the internal packages and print; the logic lives in those packages.
package cli

import (
	"bytes"
	"context"
	"debug/elf"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/spf13/cobra"
	"golang.org/x/term"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/execx"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/home"
	"github.com/llozanos81/vttctl/internal/logx"
	"github.com/llozanos81/vttctl/internal/prompt"
	"github.com/llozanos81/vttctl/internal/status"
)

// needsEnv marks commands that require an existing, valid .env.
const needsEnv = "vttctl/needs-env"

// App carries the dependencies shared by all commands. Tests replace the
// Runner, HTTP client, streams and clock.
type App struct {
	Runner      execx.Runner
	HTTP        *http.Client
	Stdin       io.Reader
	Stdout      io.Writer
	Stderr      io.Writer
	Now         func() time.Time
	Version     string
	Color       bool
	PublicIPURL string
	// StatusURL overrides http://localhost:<NGINX_PROD_PORT>/api/status.
	StatusURL string
	// Executable returns the running binary, which is copied into the home
	// directory for the backups agent. Nil skips the copy (tests).
	Executable func() (string, error)

	// nginxChanged is set when ensureRuntime rewrote nginx files; running
	// web containers keep the old files until they restart.
	nginxChanged bool

	homeFlag string
	yes      bool
	debug    bool

	Paths  config.Paths
	Cfg    config.Config
	cfgErr error
	Log    *logx.Logger
	Prompt *prompt.Prompter
	Docker *docker.Client
}

// NewApp returns an App wired to the real system.
func NewApp(version string) *App {
	return &App{
		Runner:      execx.OS{},
		HTTP:        &http.Client{},
		Stdin:       os.Stdin,
		Stdout:      os.Stdout,
		Stderr:      os.Stderr,
		Now:         time.Now,
		Version:     version,
		Color:       term.IsTerminal(int(os.Stderr.Fd())),
		PublicIPURL: "https://4.ident.me",
		Executable:  os.Executable,
	}
}

// NewRootCmd builds the command tree.
func NewRootCmd(a *App) *cobra.Command {
	root := &cobra.Command{
		Use:   "vttctl",
		Short: "Install and operate FoundryVTT with Docker",
		Long: `vttctl downloads FoundryVTT releases, builds version-specific Docker
images, runs them behind nginx with Docker Compose, and backs up and restores
user data.

All files live in ~/.vttctl (override with --home or VTTCTL_HOME).`,
		Version:           a.Version,
		SilenceUsage:      true,
		SilenceErrors:     true,
		PersistentPreRunE: a.setup,
	}
	root.SetIn(a.Stdin)
	root.SetOut(a.Stdout)
	root.SetErr(a.Stderr)
	f := root.PersistentFlags()
	f.StringVar(&a.homeFlag, "home", "", "vttctl home directory (default ~/.vttctl, or $VTTCTL_HOME)")
	f.BoolVarP(&a.yes, "yes", "y", false, "answer yes to confirmations (for scripts)")
	f.BoolVar(&a.debug, "debug", false, "print debug messages")

	root.AddGroup(
		&cobra.Group{ID: "setup", Title: "Setup:"},
		&cobra.Group{ID: "release", Title: "Releases and images:"},
		&cobra.Group{ID: "run", Title: "Running FoundryVTT:"},
		&cobra.Group{ID: "data", Title: "Backups and data:"},
		&cobra.Group{ID: "info", Title: "Information:"},
	)
	root.AddCommand(
		a.validateCmd(), a.wizardCmd(), a.configCmd(), a.adminCmd(), a.migrateCmd(), a.defaultCmd(), a.upgradeCmd(),
		a.downloadCmd(), a.extractCmd(), a.buildCmd(), a.cleanupCmd(),
		a.startCmd(), a.stopCmd(), a.restartCmd(), a.reloadCmd(), a.logsCmd(),
		a.attachCmd(), a.monitorCmd(), a.cleanCmd(),
		a.backupCmd(), a.restoreCmd(), a.restoreTarCmd(), a.restoreDevCmd(), a.serveCmd(),
		a.infoCmd(), a.statusCmd(), a.diagCmd(), a.webCmd(), a.versionCmd(),
		a.docsCmd(),
	)
	return root
}

// setup resolves the home directory and loads .env before each command.
func (a *App) setup(cmd *cobra.Command, _ []string) error {
	h, err := config.ResolveHome(a.homeFlag)
	if err != nil {
		return err
	}
	a.Paths = config.Paths{Home: h}
	a.nginxChanged = false
	a.Log = logx.New(a.Stderr, a.Color, a.debug)
	a.Prompt = prompt.New(a.Stdin, a.Stderr, a.yes)
	a.Cfg, a.cfgErr = config.Load(a.Paths.Env())
	if a.cfgErr != nil && cmd.Annotations[needsEnv] == "true" {
		if errors.Is(a.cfgErr, config.ErrNotFound) {
			return fmt.Errorf("%s not found; run `vttctl validate` first (or `vttctl migrate --from <old vttctl dir>`)", a.Paths.Env())
		}
		return a.cfgErr
	}
	a.newDocker()
	return nil
}

func (a *App) newDocker() {
	runner := a.Runner
	if a.debug && a.Log != nil {
		runner = execx.Traced{Runner: runner, Log: func(l string) { a.Log.Debugf("$ %s", l) }}
	}
	a.Docker = &docker.Client{
		Runner: runner, Paths: a.Paths, Cfg: a.Cfg,
		Stdin: a.Stdin, Stdout: a.Stdout, Stderr: a.Stderr,
	}
}

// reloadConfig re-reads .env after a command changed it.
func (a *App) reloadConfig() error {
	cfg, err := config.Load(a.Paths.Env())
	if err != nil {
		return err
	}
	a.Cfg, a.cfgErr = cfg, nil
	a.newDocker()
	return nil
}

func withEnv(c *cobra.Command) *cobra.Command {
	if c.Annotations == nil {
		c.Annotations = map[string]string{}
	}
	c.Annotations[needsEnv] = "true"
	return c
}

func (a *App) statusURL() string {
	if a.StatusURL != "" {
		return a.StatusURL
	}
	return fmt.Sprintf("http://localhost:%d/api/status", a.Cfg.NginxProdPort)
}

func (a *App) fetchStatus(ctx context.Context) status.Status {
	return status.Fetch(ctx, a.HTTP, a.statusURL(), a.Now())
}

// ensureRuntime prepares everything `docker compose up` needs: directories,
// managed assets, the backups password file, the external volume and
// network.
func (a *App) ensureRuntime(ctx context.Context) error {
	if err := home.EnsureDirs(a.Paths); err != nil {
		return err
	}
	written, err := home.SyncAssets(a.Paths)
	if err != nil {
		return fmt.Errorf("write managed files: %w", err)
	}
	for _, w := range written {
		a.Log.Debugf("Updated %s", w)
		if strings.Contains(w, string(filepath.Separator)+"nginx"+string(filepath.Separator)) {
			a.nginxChanged = true
		}
	}
	if err := a.ensureLogin(a.backupsLogin()); err != nil {
		return err
	}
	if a.Cfg.WebAdmin {
		if err := a.ensureLogin(a.adminLogin()); err != nil {
			return err
		}
	}
	if err := a.installAgentBinary(); err != nil {
		return fmt.Errorf("install the backups agent: %w", err)
	}
	// Without index.html nginx answers /backups with 403 until the first
	// backup exists.
	if _, err := os.Stat(filepath.Join(a.Paths.Backups(), "index.html")); errors.Is(err, os.ErrNotExist) {
		if err := a.refreshBackups(a.Cfg.DefaultVer); err != nil {
			return fmt.Errorf("write backups page: %w", err)
		}
	}
	if created, err := a.Docker.EnsureVolume(ctx, docker.Volume); err != nil {
		return fmt.Errorf("create volume %s: %w", docker.Volume, err)
	} else if created {
		a.Log.Infof("Created Docker volume %s.", docker.Volume)
	}
	if created, err := a.Docker.EnsureNetwork(ctx, docker.Network); err != nil {
		return fmt.Errorf("create network %s: %w", docker.Network, err)
	} else if created {
		a.Log.Infof("Created Docker network %s.", docker.Network)
	}
	return nil
}

// installAgentBinary copies this vttctl into ~/.vttctl/bin for the Compose
// agent service, so the agent always runs the same version as the CLI.
func (a *App) installAgentBinary() error {
	if !a.Cfg.WebAdmin || a.Executable == nil {
		return nil
	}
	self, err := a.Executable()
	if err != nil {
		return err
	}
	if self, err = filepath.EvalSymlinks(self); err != nil {
		return err
	}
	dst := a.Paths.AgentBinary()
	if self == dst {
		return nil
	}
	if dynamic, err := isDynamicELF(self); err == nil && dynamic {
		a.Log.Warnf("This vttctl is dynamically linked, but the backups agent runs it in an Alpine container. " +
			"Install a release binary or rebuild with CGO_ENABLED=0 to use upload and restore on the /backups page.")
		return nil
	}
	want, err := os.ReadFile(self)
	if err != nil {
		return err
	}
	if have, err := os.ReadFile(dst); err == nil && bytes.Equal(have, want) {
		return nil
	}
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	a.Log.Debugf("Installing %s for the backups agent", dst)
	return config.WriteFileAtomic(dst, want, 0o755)
}

// isDynamicELF reports whether an executable needs a dynamic loader.
func isDynamicELF(path string) (bool, error) {
	f, err := elf.Open(path)
	if err != nil {
		return false, err
	}
	defer f.Close()
	for _, p := range f.Progs {
		if p.Type == elf.PT_INTERP {
			return true, nil
		}
	}
	return false, nil
}

// runningMajor is the major version used to style the backup page.
func (a *App) pageMajor(version string) int {
	for _, v := range []string{version, a.Cfg.DefaultVer} {
		if m, err := foundry.Major(v); err == nil && v != "" {
			return m
		}
	}
	return 13
}

func (a *App) refreshBackups(version string) error {
	return backup.Refresh(a.Paths.Backups(), a.Cfg.PublicURL(), a.pageMajor(version), a.Version)
}

// resolveBackup finds a backup by path or by name in the backups dir.
func (a *App) resolveBackup(arg string) (string, error) {
	if _, err := os.Stat(arg); err == nil {
		return filepath.Abs(arg)
	}
	p := filepath.Join(a.Paths.Backups(), filepath.Base(arg))
	if _, err := os.Stat(p); err != nil {
		return "", fmt.Errorf("backup %q not found (looked in %s)", arg, a.Paths.Backups())
	}
	return p, nil
}

// chooseVersion picks a version from candidates: the argument, an
// interactive menu, or DEFAULT_VER with --yes.
func (a *App) chooseVersion(arg string, candidates []string, what string) (string, error) {
	if arg != "" {
		for _, v := range candidates {
			if v == arg {
				return v, nil
			}
		}
		return "", fmt.Errorf("version %s is not available (available: %s)", arg, orNone(candidates))
	}
	if len(candidates) == 0 {
		return "", fmt.Errorf("no versions available to %s", what)
	}
	if !a.Prompt.Interactive {
		if a.yes && a.Cfg.DefaultVer != "" {
			return a.chooseVersion(a.Cfg.DefaultVer, candidates, what)
		}
		return "", fmt.Errorf("pass the version to %s as an argument (available: %s)", what, orNone(candidates))
	}
	i, err := a.Prompt.Choose(fmt.Sprintf("Select the FoundryVTT version to %s:", what), candidates, a.Cfg.DefaultVer)
	if err != nil {
		return "", err
	}
	return candidates[i], nil
}

func orNone(vs []string) string {
	if len(vs) == 0 {
		return "none"
	}
	return strings.Join(vs, ", ")
}

func confirmOrCancel(p *prompt.Prompter, question string) error {
	ok, err := p.Confirm(question)
	if err != nil {
		return err
	}
	if !ok {
		return prompt.ErrCancelled
	}
	return nil
}
