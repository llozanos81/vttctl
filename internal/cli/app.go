// Package cli defines the vttctl commands. Commands only parse flags, call
// the internal packages and print; the logic lives in those packages.
package cli

import (
	"bytes"
	"context"
	"crypto/x509"
	"debug/elf"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/netip"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/spf13/cobra"
	"golang.org/x/term"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/cloudflare"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/execx"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/home"
	"github.com/llozanos81/vttctl/internal/lock"
	"github.com/llozanos81/vttctl/internal/logx"
	"github.com/llozanos81/vttctl/internal/prompt"
	"github.com/llozanos81/vttctl/internal/selfupdate"
	"github.com/llozanos81/vttctl/internal/status"
	"github.com/llozanos81/vttctl/internal/traefik"
)

// needsEnv marks commands that require an existing, valid .env.
const needsEnv = "vttctl/needs-env"

// App carries the dependencies shared by all commands. Tests replace the
// Runner, HTTP client, streams and clock.
type App struct {
	// lock is held while a command that changes the installation runs.
	lock *lock.Lock

	Runner execx.Runner
	HTTP   *http.Client
	Stdin  io.Reader
	Stdout io.Writer
	Stderr io.Writer
	// LogFile receives a copy of every log line; nil means
	// ~/.vttctl/logs/vttctl.log.
	LogFile     io.Writer
	Now         func() time.Time
	Version     string
	Color       bool
	PublicIPURL string
	// StatusURL overrides http://localhost:<NGINX_PROD_PORT>/api/status.
	StatusURL string
	// CloudflareURL overrides Cloudflare's address list API (tests).
	CloudflareURL string
	// ReleaseAPI and ReleaseBase override GitHub's latest-release API and
	// the release download directory (tests).
	ReleaseAPI, ReleaseBase string
	// Exec replaces the process with another program (syscall.Exec); nil
	// disables delegating to a newer ~/.vttctl/bin/vttctl (tests).
	Exec func(argv0 string, argv, env []string) error
	// Args are the command-line arguments, without the program name.
	Args []string
	// DoHURL overrides the public DNS-over-HTTPS resolver, RootCAs the
	// certificate pool and Screenshot the Chromium renderer of
	// `vttctl troubleshoot` (tests).
	DoHURL     string
	RootCAs    *x509.CertPool
	Screenshot func(ctx context.Context, url, path string) error
	// Executable returns the running binary, which is copied into the home
	// directory for the backups agent. Nil skips the copy (tests).
	Executable func() (string, error)

	homeFlag string
	yes      bool
	debug    bool

	// The latest vttctl release, cached by the /admin agent.
	latestMu  sync.Mutex
	latestAt  time.Time
	latestTag string

	Paths  config.Paths
	Cfg    config.Config
	cfgErr error
	Log    *logx.Logger
	Prompt *prompt.Prompter
	Docker *docker.Client
}

// newHTTPClient returns the client for downloads and API calls. It has no
// total time limit (a FoundryVTT release is hundreds of MiB), but a server
// must start answering within a minute; requests that should be quick add
// their own context deadline.
func newHTTPClient() *http.Client {
	tr := http.DefaultTransport.(*http.Transport).Clone() //nolint:forcetypeassert // the standard library's own type
	tr.ResponseHeaderTimeout = time.Minute
	return &http.Client{Transport: tr}
}

// NewApp returns an App wired to the real system.
func NewApp(version string) *App {
	return &App{
		Runner:      execx.OS{},
		HTTP:        newHTTPClient(),
		Stdin:       os.Stdin,
		Stdout:      os.Stdout,
		Stderr:      os.Stderr,
		Now:         time.Now,
		Version:     version,
		Color:       term.IsTerminal(int(os.Stderr.Fd())),
		PublicIPURL: "https://4.ident.me",
		Executable:  os.Executable,
		Exec:        syscall.Exec,
		Args:        os.Args[1:],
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
		&cobra.Group{ID: groupSetup, Title: "Setup:"},
		&cobra.Group{ID: groupRelease, Title: "Releases and images:"},
		&cobra.Group{ID: groupRun, Title: "Running FoundryVTT:"},
		&cobra.Group{ID: groupData, Title: "Backups and data:"},
		&cobra.Group{ID: groupInfo, Title: "Information:"},
	)
	root.AddCommand(
		a.validateCmd(), a.refreshCmd(), a.selfUpdateCmd(), a.serviceCmd(), a.wizardCmd(), a.traefikCmd(), a.cloudflareCmd(), a.configCmd(), a.adminCmd(), a.migrateCmd(), a.defaultCmd(), a.upgradeCmd(),
		a.downloadCmd(), a.extractCmd(), a.buildCmd(), a.cleanupCmd(),
		a.startCmd(), a.stopCmd(), a.restartCmd(), a.reloadCmd(), a.logsCmd(),
		a.attachCmd(), a.monitorCmd(), a.cleanCmd(), a.devCmd(),
		a.backupCmd(), a.restoreCmd(), a.restoreTarCmd(), a.restoreDevCmd(), a.serveCmd(), a.serveAuthCmd(),
		a.infoCmd(), a.statusCmd(), a.systemCmd(), a.troubleshootCmd(), a.diagCmd(), a.webCmd(), a.versionCmd(),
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
	if err := a.delegate(); err != nil {
		return fmt.Errorf("run %s: %w", a.Paths.AgentBinary(), err)
	}
	a.Log = logx.New(a.Stderr, a.Color, a.debug)
	logFile := a.LogFile
	if logFile == nil {
		logFile = logx.NewFile(a.Paths.LogFile())
	}
	name := strings.TrimPrefix(cmd.CommandPath(), cmd.Root().Name()+" ")
	a.Log.WithFile(logFile, name)
	if err := a.takeLock(name); err != nil {
		return err
	}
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

// readOnly lists the commands that only read, so they run while another
// command changes the installation. Every other command takes the lock:
// a new command is serialised unless it is added here.
var readOnly = map[string]bool{
	"admin": true, "attach": true, "backup inspect": true, "backup list": true,
	"cloudflare": true, "config": true, "dev": true, "dev diff": true,
	"diag": true, "docs": true, "info": true, "logs": true, "monitor": true,
	"serve": true, "serve-auth": true, "service": true, "status": true,
	"system": true, "traefik": true, "troubleshoot": true, "version": true,
	"web": true,
}

// takeLock serialises commands that change the installation (see
// internal/lock). The holder is described by the command name only:
// arguments may be secrets, like a timed download URL.
func (a *App) takeLock(name string) error {
	a.Close()
	first, _, _ := strings.Cut(name, " ")
	if readOnly[name] || name == "" || first == "help" || first == "completion" || strings.HasPrefix(first, "__complete") {
		return nil
	}
	if _, err := os.Stat(a.Paths.Home); err != nil {
		return nil //nolint:nilerr // nothing installed yet: nothing to protect
	}
	l, err := lock.Acquire(a.Paths.LockFile(), "vttctl "+name)
	if err != nil {
		return err
	}
	a.lock = l
	return nil
}

// Close releases what the last command held. main calls it before exiting.
func (a *App) Close() {
	a.lock.Release()
	a.lock = nil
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
	if a.Cfg.CloudflareOnly {
		if l, err := cloudflare.Load(a.Paths.CloudflareIPs()); err == nil {
			a.Docker.Cloudflare = l.Strings()
		}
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
		return fmt.Errorf("install vttctl for the auth and agent services: %w", err)
	}
	cf, err := a.cloudflareList()
	if err != nil {
		return err
	}
	if err := a.writeSourceRules(cf.Ranges); err != nil {
		return fmt.Errorf("write the nginx source rules: %w", err)
	}
	if err := a.writeTraefikFiles(cf.Ranges); err != nil {
		return fmt.Errorf("write Traefik configuration: %w", err)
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
	// Another Traefik's network belongs to it: never create it.
	if n := a.Cfg.TraefikNetwork; a.Cfg.Traefik == config.TraefikExternal && n != docker.Network && !a.Docker.NetworkExists(ctx, n) {
		return fmt.Errorf("TRAEFIK_NETWORK %s does not exist: start your Traefik, or run `vttctl traefik setup`", n)
	}
	return nil
}

// cloudflareList is the saved Cloudflare address list, or the built-in one.
func (a *App) cloudflareList() (cloudflare.List, error) {
	l, err := cloudflare.Load(a.Paths.CloudflareIPs())
	if err != nil {
		return l, fmt.Errorf("%w: fix it with `vttctl cloudflare set` or `vttctl cloudflare update`", err)
	}
	return l, nil
}

// writeSourceRules writes the nginx includes for CLOUDFLARE_ONLY. With
// TRAEFIK=managed the managed Traefik checks the source instead, because
// nginx only sees Traefik's address.
func (a *App) writeSourceRules(cf []netip.Prefix) error {
	nginx := a.Cfg.CloudflareOnly && a.Cfg.Traefik != config.TraefikManaged
	if err := os.MkdirAll(a.Paths.NginxIncludes(), 0o755); err != nil {
		return err
	}
	if err := writeIfChanged(a.Paths.NginxSourcesHTTP(), cloudflare.NginxHTTP(nginx, cf)); err != nil {
		return err
	}
	return writeIfChanged(a.Paths.NginxSourcesServer(), cloudflare.NginxServer(nginx, cf))
}

// writeTraefikFiles writes the Compose override for the TRAEFIK mode and,
// for the managed Traefik, its routes and certificate directory.
func (a *App) writeTraefikFiles(cf []netip.Prefix) error {
	override, err := traefik.Override(a.Cfg, cf)
	if err != nil {
		return err
	}
	if err := writeIfChanged(a.Paths.ComposeTraefik(), override); err != nil {
		return err
	}
	if a.Cfg.Traefik != config.TraefikManaged {
		return nil
	}
	if err := os.MkdirAll(a.Paths.TraefikDynamic(), 0o755); err != nil {
		return err
	}
	// acme.json holds the Let's Encrypt account key: keep it private.
	if err := os.MkdirAll(a.Paths.TraefikACME(), 0o700); err != nil {
		return err
	}
	if err := os.Chmod(a.Paths.TraefikACME(), 0o700); err != nil {
		return err
	}
	dyn, err := traefik.Dynamic(a.Cfg, cf)
	if err != nil {
		return err
	}
	return writeIfChanged(filepath.Join(a.Paths.TraefikDynamic(), "vttctl.yml"), dyn)
}

// writeIfChanged writes data atomically (mode 0644) unless the file
// already has it.
func writeIfChanged(path string, data []byte) error {
	if cur, err := os.ReadFile(path); err == nil && bytes.Equal(cur, data) {
		return nil
	}
	return config.WriteFileAtomic(path, data, 0o644)
}

// installAgentBinary copies this vttctl into ~/.vttctl/bin for the Compose
// auth and agent services, so they always run the same version as the CLI.
func (a *App) installAgentBinary() error {
	if a.Executable == nil {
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
	// Never replace a newer release installed by `self-update` (from
	// /admin, which cannot update this copy).
	if have := a.homeBinaryVersion(); selfupdate.Newer(have, a.Version) {
		a.Log.Warnf("%s is vttctl %s, newer than this vttctl %s: keeping it. Update this copy with `vttctl self-update`.", dst, have, a.Version)
		return nil
	}
	if dynamic, err := isDynamicELF(self); err == nil && dynamic {
		a.Log.Warnf("This vttctl is dynamically linked, but the login service and the /admin agent run it in minimal containers. " +
			"Install a release binary or rebuild with CGO_ENABLED=0, or /admin and /backups will not work.")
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
	if err := config.WriteFileAtomic(dst, want, 0o755); err != nil {
		return err
	}
	return config.WriteFileAtomic(a.Paths.AgentBinaryVersion(), []byte(a.Version+"\n"), 0o644)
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
