package cli

import (
	"context"
	"errors"
	"fmt"
	"log"
	"net/http"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/agent"
	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/cloudflare"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/logx"
	"github.com/llozanos81/vttctl/internal/selfupdate"
	"github.com/llozanos81/vttctl/internal/traefik"
)

func (a *App) serveCmd() *cobra.Command {
	var listen string
	cmd := withEnv(&cobra.Command{
		Use:     "serve",
		GroupID: groupSetup,
		Short:   "Run the /admin web interface agent (Compose starts it; see WEB_ADMIN)",
		Long: `Serve the /admin web interface. Compose runs this as the "agent" service
when WEB_ADMIN=true (the default); you do not normally run it by hand.

Each action on the page runs this same vttctl binary in a short-lived job
container, so it behaves like the CLI and survives nginx restarts. Backup
uploads are chunked and resumable, so archives of tens of GiB are fine.
The page is only reachable through nginx, behind the /admin login
(` + "`vttctl admin password`" + `).`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			// The agent's own messages (log.Printf) go through vttctl's
			// logger: the container log and ~/.vttctl/logs/vttctl.log.
			log.SetFlags(0)
			log.SetOutput(logWriter{a.Log})
			// The agent shares the Compose backend network with FoundryVTT.
			if a.StatusURL == "" {
				a.StatusURL = "http://" + docker.AppService + ":30000/api/status"
			}
			srv := &agent.Server{
				Dir:           a.Paths.Backups(),
				Uploads:       a.Paths.Uploads(),
				Secrets:       a.Paths.Secrets(),
				DevEnabled:    a.Cfg.DevEnabled,
				Version:       a.Version,
				Jobs:          docker.Jobs{C: a.Docker},
				Terminals:     docker.Terminals{C: a.Docker},
				Reports:       a.troubleshootDir(),
				LogDir:        a.Paths.Logs(),
				ContainerLogs: docker.ContainerLogs{C: a.Docker},
				Overview:      a.overview,
				Refresh:       func() error { return a.refreshBackups("") },
			}
			return a.serve(cmd.Context(), listen, srv)
		},
	})
	cmd.Flags().StringVar(&listen, "listen", ":8080", "address to listen on")
	return cmd
}

func (a *App) serve(ctx context.Context, listen string, srv *agent.Server) error {
	hs := &http.Server{
		Addr:              listen,
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       2 * time.Minute,
	}
	errc := make(chan error, 1)
	go func() { errc <- hs.ListenAndServe() }()
	a.Log.Infof("Admin agent listening on %s (home %s).", listen, a.Paths.Home)
	select {
	case err := <-errc:
		return fmt.Errorf("serve: %w", err)
	case <-ctx.Done():
	}
	a.Log.Infof("Shutting down the admin agent ...")
	shutdown, cancel := context.WithTimeout(context.WithoutCancel(ctx), 8*time.Second)
	defer cancel()
	if err := hs.Shutdown(shutdown); err != nil && !errors.Is(err, http.ErrServerClosed) {
		return err
	}
	return nil
}

type backupView struct {
	Name    string `json:"name"`
	Version string `json:"version"`
	Date    string `json:"date"`
	Size    int64  `json:"size"`
	MD5     string `json:"md5"`
	// Worlds is nil when the archive has no manifest yet: vttctl reads it
	// when restoring.
	Worlds []backup.World `json:"worlds"`
	// Targets are the installed versions that can run this backup;
	// Blocked explains why the others cannot.
	Targets []string `json:"targets"`
	Blocked []string `json:"blocked"`
}

type containerView struct {
	Service string `json:"service"`
	Status  string `json:"status"`
}

// overview is the /admin dashboard data. Errors in one part are reported
// in that part, so the page still renders.
func (a *App) overview(ctx context.Context) (any, error) {
	cfg, err := config.Load(a.Paths.Env())
	if err != nil {
		return nil, err
	}
	// The page refreshes this every 10 seconds: the slow parts (Docker,
	// FoundryVTT's status, the release lookup) are independent, so they
	// run together and the answer takes as long as the slowest one.
	var (
		wg                sync.WaitGroup
		traefikV          map[string]any
		status            any
		extracted, images []string
		containers        []docker.LogContainer
		devVolume         bool
		update            map[string]any
	)
	run := func(f func()) { wg.Add(1); go func() { defer wg.Done(); f() }() }
	run(func() { traefikV = a.traefikView(ctx, cfg) })
	run(func() {
		statusCtx, cancel := context.WithTimeout(ctx, 4*time.Second)
		defer cancel()
		status = a.fetchStatus(statusCtx)
	})
	run(func() { extracted, images = a.installed(ctx) })
	run(func() { containers, _ = docker.ContainerLogs{C: a.Docker}.Containers(ctx) })
	run(func() { devVolume = a.Docker.VolumeExists(ctx, docker.DevVolume) })
	run(func() { update = a.latestRelease(ctx) })

	// Local files meanwhile.
	out := map[string]any{
		"vttctl":         a.Version,
		"home":           a.Paths.Home,
		"publicURL":      cfg.PublicURL(),
		"defaultVersion": cfg.DefaultVer,
		"devEnabled":     cfg.DevEnabled,
		"settings":       cfg.Values(),
		"settingsKeys":   config.Keys,
		"settingsHelp":   config.Help,
	}
	versions := map[string][]string{}
	if v, err := foundry.DownloadedVersions(a.Paths.Downloads()); err == nil {
		versions["downloaded"] = v
	}
	files, filesErr := backup.List(a.Paths.Backups())
	disk := map[string]any{}
	if free, err := agent.FreeBytes(a.Paths.Backups()); err == nil {
		disk["free"] = free
	}
	out["disk"] = disk
	cf := map[string]any{"enabled": cfg.CloudflareOnly, "local": cloudflare.Local}
	if l, err := cloudflare.Load(a.Paths.CloudflareIPs()); err == nil {
		cf["source"], cf["ranges"] = l.Source, l.Strings()
		if !l.Updated.IsZero() {
			cf["updated"] = l.Updated
		}
	} else {
		cf["error"] = err.Error()
	}
	out["cloudflare"] = cf

	wg.Wait()
	out["traefik"], out["status"], out["update"] = traefikV, status, update
	if extracted != nil {
		versions["extracted"] = extracted
	}
	if images != nil {
		versions["images"] = images
	}
	out["versions"] = versions

	checker := a.newRestoreChecker(extracted, images)
	backups := []backupView{}
	if filesErr == nil {
		var newest time.Time
		for _, f := range files {
			if f.ModTime.After(newest) {
				newest = f.ModTime
			}
		}
		if !newest.IsZero() {
			out["lastBackupDays"] = int(a.Now().Sub(newest).Hours() / 24)
		}
		for i := len(files) - 1; i >= 0; i-- {
			f := files[i]
			v := backupView{Name: f.Name, Version: f.Version, Date: backup.FormatDate(f.Date), Size: f.Size, MD5: f.MD5}
			m := backup.Manifest{FoundryVersion: f.Version}
			if f.Manifest != nil {
				m = *f.Manifest
				v.Worlds = m.Worlds
			}
			v.Targets, v.Blocked = checker.targets(m)
			backups = append(backups, v)
		}
	}
	out["backups"] = backups

	views := []containerView{}
	devRunning := false
	for _, c := range containers {
		service := c.Service
		if c.Project == docker.DevProject {
			service = "dev " + service
			devRunning = devRunning || (c.Service == docker.AppService && c.State == "running")
		}
		views = append(views, containerView{service, c.Status})
	}
	out["containers"] = views
	out["dev"] = map[string]any{
		"running": devRunning, "version": cfg.DevVersion(), "devVer": cfg.DevVer,
		"url": fmt.Sprintf("http://%s:%d", cfg.FQDN(), cfg.NginxDevPort), "volume": devVolume,
	}
	return out, nil
}

// latestRelease asks GitHub for the latest vttctl at most every 6 hours.
func (a *App) latestRelease(ctx context.Context) map[string]any {
	a.latestMu.Lock()
	defer a.latestMu.Unlock()
	if a.latestAt.IsZero() || a.Now().Sub(a.latestAt) > 6*time.Hour {
		lctx, cancel := context.WithTimeout(ctx, 5*time.Second)
		tag, err := selfupdate.Latest(lctx, a.HTTP, a.latestURL(), a.userAgent())
		cancel()
		a.latestAt = a.Now()
		if err == nil {
			a.latestTag = tag
		} else if a.latestTag == "" {
			a.latestAt = a.Now().Add(-5 * time.Hour) // retry in an hour
		}
	}
	return map[string]any{"current": a.Version, "latest": a.latestTag, "available": selfupdate.Newer(a.latestTag, a.Version)}
}

type traefikInstanceView struct {
	Name        string               `json:"name"`
	Image       string               `json:"image"`
	Networks    []string             `json:"networks"`
	Entrypoints []traefik.Entrypoint `json:"entrypoints"`
	Resolvers   []string             `json:"resolvers"`
	Docker      bool                 `json:"docker"`
	FromFile    bool                 `json:"fromFile"`
}

// traefikView is the HTTPS tab's data: the TRAEFIK settings, the Traefik
// containers on the host and the managed certificate.
func (a *App) traefikView(ctx context.Context, cfg config.Config) map[string]any {
	v := map[string]any{
		"mode": cfg.Traefik, "network": cfg.TraefikNetwork, "entrypoint": cfg.TraefikEntrypoint,
		"certResolver": cfg.TraefikCertResolver, "email": cfg.ACMEEmail,
		"hostname": cfg.Hostname, "domain": cfg.Domain, "fqdn": cfg.FQDN(), "publicName": config.PublicName(cfg.FQDN()),
		"https": cfg.SSLEnabled, "url": cfg.PublicURL(),
	}
	instances := []traefikInstanceView{}
	if found, err := traefik.Detect(ctx, a.Runner, docker.ProdProject); err == nil {
		for _, f := range found {
			instances = append(instances, traefikInstanceView{f.Name, f.Image, f.Networks, f.Entrypoints, f.Resolvers, f.DockerProvider, f.FromFile})
		}
	} else {
		v["detectError"] = err.Error()
	}
	v["instances"] = instances
	if cfg.Traefik == config.TraefikManaged {
		id, _ := a.Docker.Container(ctx, docker.ProdProject, traefik.Service)
		v["running"] = id != ""
		v["certificate"] = certificateState(filepath.Join(a.Paths.TraefikACME(), "acme.json"), cfg.FQDN(), a.Now())
	}
	return v
}

// logWriter sends the standard library logger's lines to a logx.Logger.
type logWriter struct{ l *logx.Logger }

func (w logWriter) Write(p []byte) (int, error) {
	w.l.Infof("%s", strings.TrimRight(string(p), "\n"))
	return len(p), nil
}
