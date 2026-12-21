package cli

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/traefik"
)

func (a *App) startCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "start",
		GroupID: groupRun,
		Short:   "Start FoundryVTT (and the dev instance if DEV_ENABLED)",
		Args:    cobra.NoArgs,
		RunE:    func(cmd *cobra.Command, _ []string) error { return a.start(cmd.Context()) },
	})
}

func (a *App) start(ctx context.Context) error {
	v := a.Cfg.DefaultVer
	if v == "" {
		return errors.New("DEFAULT_VER is not set; run `vttctl build` or `vttctl default`")
	}
	if !a.Docker.ImageExists(ctx, docker.Image(v)) {
		return fmt.Errorf("image %s does not exist; run `vttctl build %s`", docker.Image(v), v)
	}
	if err := a.ensureRuntime(ctx); err != nil {
		return err
	}
	a.Log.Infof("Starting FoundryVTT %s ...", v)
	if err := a.Docker.Compose(ctx, false, "up", "-d", "--remove-orphans"); err != nil {
		return err
	}
	a.removeDisabledAgent(ctx)
	if a.Cfg.DevEnabled {
		if err := a.Docker.Compose(ctx, true, "up", "-d", "--remove-orphans"); err != nil {
			return err
		}
	}
	a.Log.OKf("FoundryVTT %s started: %s", v, a.Cfg.PublicURL())
	return nil
}

// removeDisabledAgent removes an /admin agent left running from when
// WEB_ADMIN was true: profiles hide a disabled service from Compose.
func (a *App) removeDisabledAgent(ctx context.Context) {
	if a.Cfg.WebAdmin {
		return
	}
	if id, _ := a.Docker.Container(ctx, docker.ProdProject, docker.AgentService); id != "" {
		if err := a.Docker.RemoveContainer(ctx, id); err != nil {
			a.Log.Warnf("Could not remove the /admin agent: %v", err)
		}
	}
}

func (a *App) refreshCmd() *cobra.Command {
	return &cobra.Command{
		Use:     "refresh",
		GroupID: groupSetup,
		Short:   "Apply a newly installed vttctl to this install, without stopping FoundryVTT",
		Long: `Apply a newly installed vttctl to this install. install.sh runs it for you
after an upgrade.

It rewrites the managed files in ~/.vttctl and installs the new binary for
the login service and the /admin agent. If FoundryVTT is running, it
recreates nginx, the login service, the ddb proxy and the /admin agent when
they changed. FoundryVTT itself keeps running: if its container settings
changed, vttctl says so and they apply at the next ` + "`vttctl restart`" + `.

Without a vttctl install (no .env yet) it does nothing.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.refresh(cmd.Context()) },
	}
}

func (a *App) refresh(ctx context.Context) error {
	if errors.Is(a.cfgErr, config.ErrNotFound) {
		a.Log.Infof("No vttctl install in %s yet; nothing to update. Run `vttctl validate` to set one up.", a.Paths.Home)
		return nil
	}
	if a.cfgErr != nil {
		return a.cfgErr
	}
	if err := a.ensureRuntime(ctx); err != nil {
		return err
	}
	restartNeeded, err := a.applyServices(ctx)
	if err != nil {
		return err
	}
	if restartNeeded {
		a.Log.Warnf("FoundryVTT's container settings changed; run `vttctl restart` when no one is playing to apply them.")
	}
	a.Log.OKf("vttctl %s is in use.", a.Version)
	return nil
}

// applyServices recreates the running nginx, login service, ddb proxy,
// /admin agent and Traefik if their configuration changed, without
// touching FoundryVTT. It reports whether FoundryVTT's own container is
// outdated. Call ensureRuntime first.
func (a *App) applyServices(ctx context.Context) (bool, error) {
	restartNeeded := false
	for _, dev := range []bool{false, true} {
		if dev && !a.Cfg.DevEnabled {
			continue
		}
		project := docker.ProdProject
		if dev {
			project = docker.DevProject
		}
		if id, err := a.Docker.Container(ctx, project, docker.WebService); err != nil {
			return false, err
		} else if id == "" {
			if !dev {
				a.Log.Infof("FoundryVTT is not running; the update applies at the next `vttctl start`.")
			}
			continue
		}
		services := []string{docker.WebService, docker.AuthService}
		if !dev {
			services = append(services, docker.DdbService)
			if a.Cfg.WebAdmin {
				services = append(services, docker.AgentService)
			}
			if a.Cfg.Traefik == config.TraefikManaged {
				services = append(services, traefik.Service)
			}
		}
		// --no-deps keeps Compose away from the app service: recreating it
		// would disconnect the players.
		if err := a.Docker.Compose(ctx, dev, append([]string{"up", "-d", "--no-deps"}, services...)...); err != nil {
			return false, err
		}
		if a.appOutdated(ctx, dev, project) {
			restartNeeded = true
		}
	}
	a.removeDisabledAgent(ctx)
	return restartNeeded, nil
}

// appOutdated reports whether the running app container differs from what
// the Compose file now describes, so `up` would recreate it.
func (a *App) appOutdated(ctx context.Context, dev bool, project string) bool {
	id, err := a.Docker.Container(ctx, project, docker.AppService)
	if err != nil || id == "" {
		return false
	}
	want, err := a.Docker.ServiceConfigHash(ctx, dev, docker.AppService)
	if err != nil {
		a.Log.Debugf("compose config --hash: %v", err)
		return false
	}
	have, err := a.Docker.ContainerLabel(ctx, id, "com.docker.compose.config-hash")
	if err != nil || have == "" {
		return false
	}
	return have != want
}

func (a *App) stopCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "stop",
		GroupID: groupRun,
		Short:   "Stop FoundryVTT gracefully",
		Args:    cobra.NoArgs,
		RunE:    func(cmd *cobra.Command, _ []string) error { return a.stop(cmd.Context()) },
	})
}

func (a *App) stop(ctx context.Context) error {
	for _, dev := range []bool{false, true} {
		if dev && !a.Cfg.DevEnabled {
			continue
		}
		project := docker.ProdProject
		if dev {
			project = docker.DevProject
		}
		// Let PM2 stop Node.js cleanly so worlds are flushed to disk.
		if id, err := a.Docker.Container(ctx, project, docker.AppService); err == nil && id != "" {
			if _, err := a.Docker.ExecOutput(ctx, id, "pm2", "stop", "all"); err != nil {
				a.Log.Debugf("pm2 stop: %v", err)
			}
		}
		if err := a.Docker.Compose(ctx, dev, "stop"); err != nil {
			return err
		}
	}
	a.Log.OKf("FoundryVTT stopped.")
	return nil
}

func (a *App) restartCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "restart",
		GroupID: groupRun,
		Short:   "Stop and start FoundryVTT (applies .env and DEFAULT_VER changes)",
		Args:    cobra.NoArgs,
		RunE:    func(cmd *cobra.Command, _ []string) error { return a.restart(cmd.Context()) },
	})
}

func (a *App) restart(ctx context.Context) error {
	if err := a.stop(ctx); err != nil {
		return err
	}
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-time.After(2 * time.Second):
	}
	return a.start(ctx)
}

// appContainer returns the running production app container.
func (a *App) appContainer(ctx context.Context) (string, error) {
	id, err := a.Docker.Container(ctx, docker.ProdProject, docker.AppService)
	if err != nil {
		return "", err
	}
	if id == "" {
		return "", errors.New("the FoundryVTT app container is not running; run `vttctl start`")
	}
	return id, nil
}

func (a *App) reloadCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "reload",
		Aliases: []string{"force-reload"},
		GroupID: groupRun,
		Short:   "Restart the FoundryVTT Node.js process inside the container",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			id, err := a.appContainer(cmd.Context())
			if err != nil {
				return err
			}
			if _, err := a.Docker.ExecOutput(cmd.Context(), id, "pm2", "restart", "foundry"); err != nil {
				return err
			}
			a.Log.OKf("FoundryVTT application reloaded.")
			return nil
		},
	})
}

func (a *App) logsCmd() *cobra.Command {
	var follow bool
	var tail string
	cmd := withEnv(&cobra.Command{
		Use:     "logs",
		GroupID: groupRun,
		Short:   "Show container logs (-f to follow)",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			args := []string{"logs", "--tail", tail}
			if follow {
				args = append(args, "-f")
			}
			return a.Docker.Compose(cmd.Context(), false, args...)
		},
	})
	cmd.Flags().BoolVarP(&follow, "follow", "f", false, "follow the logs")
	cmd.Flags().BoolVar(&follow, "live", false, "same as --follow")
	cmd.Flags().StringVar(&tail, "tail", "all", "number of lines to show from the end of each log")
	return cmd
}

func (a *App) attachCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "attach",
		GroupID: groupRun,
		Short:   "Open a shell in the FoundryVTT container",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if !a.Prompt.Interactive {
				return errors.New("attach needs a terminal; use `docker exec` for scripted commands")
			}
			id, err := a.appContainer(cmd.Context())
			if err != nil {
				return err
			}
			return a.Docker.Shell(cmd.Context(), id, docker.ContainerHome)
		},
	})
}

func (a *App) monitorCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "monitor",
		GroupID: groupRun,
		Short:   "Open the PM2 process monitor in the container",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if !a.Prompt.Interactive {
				return errors.New("monitor needs a terminal; use `vttctl logs` or `vttctl info` instead")
			}
			id, err := a.appContainer(cmd.Context())
			if err != nil {
				return err
			}
			return a.Docker.Exec(cmd.Context(), id, true, "pm2", "monit")
		},
	})
}

func (a *App) cleanCmd() *cobra.Command {
	var all bool
	cmd := withEnv(&cobra.Command{
		Use:     "clean",
		GroupID: groupRun,
		Short:   "Remove the containers (--all also deletes the user data volume)",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			ctx := cmd.Context()
			q := "Stop and remove the FoundryVTT containers? User data is kept."
			if all {
				q = fmt.Sprintf("Remove the containers AND the volumes %s and %s? This permanently deletes worlds, modules and settings not in a backup.", docker.Volume, docker.DevVolume)
			}
			if err := confirmOrCancel(a.Prompt, q); err != nil {
				return err
			}
			for _, dev := range []bool{false, true} {
				if err := a.Docker.Compose(ctx, dev, "down", "--remove-orphans"); err != nil {
					return err
				}
			}
			if all {
				for _, v := range []string{docker.Volume, docker.DevVolume} {
					if a.Docker.VolumeExists(ctx, v) {
						if err := a.Docker.RemoveVolume(ctx, v); err != nil {
							return err
						}
						a.Log.Infof("Deleted volume %s.", v)
					}
				}
			}
			a.Log.OKf("Containers removed.")
			return nil
		},
	})
	cmd.Flags().BoolVar(&all, "all", false, "also delete the user data volumes")
	return cmd
}
