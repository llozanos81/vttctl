package cli

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/docker"
)

func (a *App) startCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "start",
		GroupID: "run",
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
	if a.nginxChanged {
		a.Log.Infof("Restarting nginx to apply its updated configuration ...")
		if err := a.Docker.Compose(ctx, false, "restart", docker.WebService); err != nil {
			return err
		}
	}
	if !a.Cfg.WebAdmin {
		// Profiles hide a disabled service from Compose, so remove an agent
		// left running from when WEB_ADMIN was true.
		if id, _ := a.Docker.Container(ctx, docker.ProdProject, docker.AgentService); id != "" {
			if err := a.Docker.RemoveContainer(ctx, id); err != nil {
				a.Log.Warnf("Could not remove the backups agent: %v", err)
			}
		}
	}
	if a.Cfg.DevEnabled {
		if err := a.Docker.Compose(ctx, true, "up", "-d", "--remove-orphans"); err != nil {
			return err
		}
		if a.nginxChanged {
			if err := a.Docker.Compose(ctx, true, "restart", docker.WebService); err != nil {
				return err
			}
		}
	}
	a.Log.OKf("FoundryVTT %s started: %s", v, a.Cfg.PublicURL())
	return nil
}

func (a *App) stopCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "stop",
		GroupID: "run",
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
		GroupID: "run",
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

func (a *App) appContainer(ctx context.Context, project string) (string, error) {
	id, err := a.Docker.Container(ctx, project, docker.AppService)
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
		GroupID: "run",
		Short:   "Restart the FoundryVTT Node.js process inside the container",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			id, err := a.appContainer(cmd.Context(), docker.ProdProject)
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
		GroupID: "run",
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
		GroupID: "run",
		Short:   "Open a shell in the FoundryVTT container",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if !a.Prompt.Interactive {
				return errors.New("attach needs a terminal; use `docker exec` for scripted commands")
			}
			id, err := a.appContainer(cmd.Context(), docker.ProdProject)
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
		GroupID: "run",
		Short:   "Open the PM2 process monitor in the container",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if !a.Prompt.Interactive {
				return errors.New("monitor needs a terminal; use `vttctl logs` or `vttctl info` instead")
			}
			id, err := a.appContainer(cmd.Context(), docker.ProdProject)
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
		GroupID: "run",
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
