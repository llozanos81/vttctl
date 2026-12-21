package cli

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/service"
)

const hostNote = `Docker access is root access on this server: vttctl reaches the host's
init system (systemd, or OpenRC on Alpine and Gentoo) through a short-lived
privileged container (nsenter into PID 1), so this works without sudo,
from the CLI and from /admin alike.`

func (a *App) serviceCmd() *cobra.Command {
	cmd := withEnv(&cobra.Command{
		Use:     "service",
		GroupID: groupSetup,
		Short:   "Show whether vttctl runs as a systemd service",
		Long: `Show the state of the systemd units installed by ` + "`vttctl service install`" + `.

` + hostNote,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.serviceStatus(cmd.Context()) },
	})
	var autoUpdate bool
	install := withEnv(&cobra.Command{
		Use:   "install",
		Short: "Run FoundryVTT, /admin and everything else as a systemd service",
		Long: `Install systemd units so that the whole stack (FoundryVTT, nginx, the
login service, /admin, Traefik) starts when the server boots, after Docker,
and stops cleanly when it shuts down (worlds are saved first):

  vttctl.service             vttctl start / vttctl stop / vttctl refresh (reload)
  vttctl-cloudflare.timer    daily ` + "`vttctl cloudflare update --if-enabled`" + `
  vttctl-update.timer        weekly ` + "`vttctl self-update`" + ` (with --auto-update)

The units run ~/.vttctl/bin/vttctl as you, not as root. Manage them with
systemctl as usual (systemctl status vttctl).

` + hostNote,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.serviceInstall(cmd.Context(), autoUpdate) },
	})
	install.Flags().BoolVar(&autoUpdate, "auto-update", false, "also upgrade vttctl to the latest release every week")
	uninstall := withEnv(&cobra.Command{
		Use:   "uninstall",
		Short: "Remove the vttctl systemd units (FoundryVTT keeps running)",
		Long: `Disable and remove the systemd units. FoundryVTT and the other containers
keep running; Docker still restarts them after a reboot (restart policies),
but nothing stops them cleanly before a shutdown.

` + hostNote,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.serviceUninstall(cmd.Context()) },
	})
	cmd.AddCommand(install, uninstall)
	return cmd
}

func (a *App) systemCmd() *cobra.Command {
	cmd := withEnv(&cobra.Command{
		Use:     "system",
		GroupID: groupInfo,
		Short:   "Show the server's uptime, pending reboot and vttctl service",
		Args:    cobra.NoArgs,
		RunE:    func(cmd *cobra.Command, _ []string) error { return a.systemStatus(cmd.Context()) },
	})
	reboot := withEnv(&cobra.Command{
		Use:   "reboot",
		Short: "Reboot the whole Linux server",
		Long: `Reboot the server. FoundryVTT saves its worlds and stops first; players
are disconnected until the server is back (usually one or two minutes).
FoundryVTT, nginx and /admin start again with Docker (and the vttctl
service, if installed).

` + hostNote,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.reboot(cmd.Context()) },
	})
	cmd.AddCommand(reboot)
	return cmd
}

func (a *App) serviceOptions() service.Options {
	return service.Options{
		Home: a.Paths.Home, Binary: a.Paths.AgentBinary(),
		UID: os.Getuid(), GID: os.Getgid(), DockerGID: docker.SocketGroup(),
	}
}

// hostInit detects the host's init system: systemd or OpenRC.
func (a *App) hostInit(ctx context.Context) (string, error) {
	if _, err := a.Docker.HostOutput(ctx, "cat", "/proc/1/comm"); err != nil {
		return "", fmt.Errorf("cannot reach the host through Docker: %w", err)
	}
	// sd_booted(3): systemd is PID 1 when this directory exists.
	if _, err := a.Docker.HostOutput(ctx, "test", "-d", "/run/systemd/system"); err == nil {
		return service.Systemd, nil
	}
	if _, err := a.Docker.HostOutput(ctx, "test", "-x", "/sbin/openrc-run"); err == nil {
		return service.OpenRC, nil
	}
	return "", errors.New("this server runs neither systemd nor OpenRC; FoundryVTT still starts at boot through Docker's restart policies, but is not stopped cleanly at shutdown")
}

// hostUser is the host's login name for this user ID.
func (a *App) hostUser(ctx context.Context) (string, error) {
	out, err := a.Docker.HostOutput(ctx, "cat", "/etc/passwd")
	if err != nil {
		return "", err
	}
	uid := strconv.Itoa(os.Getuid())
	for _, line := range strings.Split(string(out), "\n") {
		f := strings.Split(line, ":")
		if len(f) > 2 && f[2] == uid {
			return f[0], nil
		}
	}
	return "", fmt.Errorf("user ID %s is not in the server's /etc/passwd", uid)
}

func (a *App) serviceInstall(ctx context.Context, autoUpdate bool) error {
	o := a.serviceOptions()
	o.AutoUpdate = autoUpdate
	init, err := a.hostInit(ctx)
	if err != nil {
		return err
	}
	var files []service.File
	if init == service.OpenRC {
		if o.User, err = a.hostUser(ctx); err != nil {
			return err
		}
		files, err = service.RenderOpenRC(o)
	} else {
		files, err = service.RenderSystemd(o)
	}
	if err != nil {
		return err
	}
	if err := a.installAgentBinary(); err != nil {
		return err
	}
	dests := make([]string, len(files))
	for i, f := range files {
		dests[i] = f.Dest
	}
	if err := confirmOrCancel(a.Prompt, fmt.Sprintf("Install the vttctl service (%s) on this server: %s?", init, strings.Join(dests, ", "))); err != nil {
		return err
	}
	if err := os.MkdirAll(a.Paths.Systemd(), 0o755); err != nil {
		return err
	}
	for _, f := range files {
		src := filepath.Join(a.Paths.Systemd(), f.Name)
		if err := config.WriteFileAtomic(src, f.Content, 0o644); err != nil {
			return err
		}
		if err := a.Docker.HostRun(ctx, "install", "-D", "-m", f.Mode, src, f.Dest); err != nil {
			return fmt.Errorf("install %s: %w", f.Dest, err)
		}
	}
	running, _ := a.Docker.Container(ctx, docker.ProdProject, docker.WebService)
	if init == service.OpenRC {
		if !autoUpdate {
			a.removeFiles(ctx, []string{service.OpenRCUpdate})
		}
		if err := a.Docker.HostRun(ctx, "rc-update", "add", "vttctl", "default"); err != nil {
			return err
		}
		// Mark it started (it runs `vttctl start`, a no-op while running)
		// so that OpenRC stops FoundryVTT cleanly at shutdown.
		if running != "" {
			if err := a.Docker.HostRun(ctx, "rc-service", "vttctl", "start"); err != nil {
				return err
			}
		}
		a.Log.OKf("vttctl runs as an OpenRC service: FoundryVTT starts at boot and stops cleanly at shutdown. `rc-service vttctl status` shows it; crond runs the daily jobs.")
		return nil
	}
	// Drop units installed before but not wanted now (--auto-update off).
	var stale []string
	for _, name := range service.All {
		wanted := false
		for _, f := range files {
			wanted = wanted || f.Name == name
		}
		if !wanted {
			stale = append(stale, name)
		}
	}
	a.removeUnits(ctx, stale)
	if err := a.Docker.HostRun(ctx, "systemctl", "daemon-reload"); err != nil {
		return err
	}
	timers := []string{"enable", "--now", service.CloudflareTmr}
	if autoUpdate {
		timers = append(timers, service.UpdateTmr)
	}
	if err := a.Docker.HostRun(ctx, append([]string{"systemctl"}, timers...)...); err != nil {
		return err
	}
	// Starting vttctl.service runs `vttctl start`: only do it now if
	// FoundryVTT is running anyway, so the unit is active and stops it
	// cleanly at shutdown.
	enable := []string{"enable", service.Main}
	if running != "" {
		enable = []string{"enable", "--now", service.Main}
	}
	if err := a.Docker.HostRun(ctx, append([]string{"systemctl"}, enable...)...); err != nil {
		return err
	}
	a.Log.OKf("vttctl runs as a systemd service: FoundryVTT starts at boot and stops cleanly at shutdown. `systemctl status vttctl` shows it.")
	return nil
}

func (a *App) removeFiles(ctx context.Context, paths []string) {
	if _, err := a.Docker.HostOutput(ctx, append([]string{"rm", "-f"}, paths...)...); err != nil {
		a.Log.Warnf("Could not remove %s: %v", strings.Join(paths, ", "), err)
	}
}

// removeUnits disables and deletes systemd units; vttctl.service is not
// stopped, which would stop FoundryVTT.
func (a *App) removeUnits(ctx context.Context, names []string) {
	if len(names) == 0 {
		return
	}
	paths := make([]string, 0, len(names))
	for _, n := range names {
		args := []string{"disable", n}
		if strings.HasSuffix(n, ".timer") {
			args = []string{"disable", "--now", n}
		}
		if _, err := a.Docker.HostOutput(ctx, append([]string{"systemctl"}, args...)...); err != nil {
			a.Log.Debugf("systemctl %s: %v", strings.Join(args, " "), err)
		}
		paths = append(paths, service.Dir+"/"+n)
	}
	a.removeFiles(ctx, paths)
}

func (a *App) serviceUninstall(ctx context.Context) error {
	init, err := a.hostInit(ctx)
	if err != nil {
		return err
	}
	if err := confirmOrCancel(a.Prompt, "Remove the vttctl service? FoundryVTT keeps running."); err != nil {
		return err
	}
	if init == service.OpenRC {
		if _, err := a.Docker.HostOutput(ctx, "rc-update", "del", "vttctl", "default"); err != nil {
			a.Log.Debugf("rc-update del: %v", err)
		}
		a.removeFiles(ctx, service.OpenRCAll)
	} else {
		a.removeUnits(ctx, service.All)
		if err := a.Docker.HostRun(ctx, "systemctl", "daemon-reload"); err != nil {
			return err
		}
	}
	a.Log.OKf("Removed the vttctl service.")
	return nil
}

// unitState is systemctl's is-enabled and is-active answers for a unit.
func (a *App) unitState(ctx context.Context, unit string) (enabled, active string) {
	q := func(verb string) string {
		out, _ := a.Docker.HostOutput(ctx, "systemctl", verb, unit)
		s := strings.TrimSpace(string(out))
		if s == "" {
			return "unknown"
		}
		return s
	}
	return q("is-enabled"), q("is-active")
}

// serviceState describes the vttctl service in one line.
func (a *App) serviceState(ctx context.Context) string {
	init, err := a.hostInit(ctx)
	if err != nil {
		return err.Error()
	}
	if init == service.OpenRC {
		if _, err := a.Docker.HostOutput(ctx, "test", "-e", service.OpenRCScript); err != nil {
			return "not installed (OpenRC)"
		}
		out, _ := a.Docker.HostOutput(ctx, "rc-service", "vttctl", "status")
		return "installed (OpenRC): " + strings.TrimSpace(string(out))
	}
	enabled, active := a.unitState(ctx, service.Main)
	if enabled == "not-found" || enabled == "unknown" {
		return "not installed (systemd)"
	}
	return fmt.Sprintf("%s, %s (systemd)", enabled, active)
}

func (a *App) serviceStatus(ctx context.Context) error {
	init, err := a.hostInit(ctx)
	if err != nil {
		return err
	}
	if init == service.OpenRC {
		fmt.Fprintf(a.Stdout, "vttctl (OpenRC): %s\n", a.serviceState(ctx))
		for _, f := range service.OpenRCAll[1:] {
			state := "not installed"
			if _, err := a.Docker.HostOutput(ctx, "test", "-e", f); err == nil {
				state = "installed"
			}
			fmt.Fprintf(a.Stdout, "%-40s %s\n", f, state)
		}
		return nil
	}
	for _, u := range service.All {
		enabled, active := a.unitState(ctx, u)
		if enabled == "not-found" || enabled == "unknown" {
			enabled = "not installed"
		}
		fmt.Fprintf(a.Stdout, "%-27s %s, %s\n", u, enabled, active)
	}
	return nil
}

func (a *App) systemStatus(ctx context.Context) error {
	w := a.Stdout
	if out, err := a.Docker.HostOutput(ctx, "cat", "/proc/uptime"); err == nil {
		if f := strings.Fields(string(out)); len(f) > 0 {
			if secs, err := strconv.ParseFloat(f[0], 64); err == nil {
				fmt.Fprintf(w, "Uptime:         %s\n", (time.Duration(secs) * time.Second).Round(time.Minute))
			}
		}
	} else {
		return fmt.Errorf("cannot reach the host through Docker: %w", err)
	}
	reboot := "no"
	if out, err := a.Docker.HostOutput(ctx, "cat", "/var/run/reboot-required.pkgs"); err == nil {
		reboot = "yes, for: " + strings.Join(strings.Fields(string(out)), ", ")
	} else if _, err := a.Docker.HostOutput(ctx, "cat", "/var/run/reboot-required"); err == nil {
		reboot = "yes (system updates)"
	}
	fmt.Fprintf(w, "Reboot needed:  %s\n", reboot)
	fmt.Fprintf(w, "vttctl service: %s\n", a.serviceState(ctx))
	return nil
}

func (a *App) reboot(ctx context.Context) error {
	host, _ := a.Docker.HostOutput(ctx, "cat", "/proc/sys/kernel/hostname")
	name := strings.TrimSpace(string(host))
	if name == "" {
		return errors.New("cannot reach the host through Docker")
	}
	if err := confirmOrCancel(a.Prompt, fmt.Sprintf("Reboot the server %s now? Players are disconnected until it is back.", name)); err != nil {
		return err
	}
	init, _ := a.hostInit(ctx)
	// Let FoundryVTT save its worlds; the containers start again at boot.
	if id, err := a.Docker.Container(ctx, docker.ProdProject, docker.AppService); err == nil && id != "" {
		a.Log.Infof("Stopping FoundryVTT cleanly ...")
		if _, err := a.Docker.ExecOutput(ctx, id, "pm2", "stop", "all"); err != nil {
			a.Log.Warnf("pm2 stop: %v", err)
		}
	}
	a.Log.Infof("Rebooting %s ...", name)
	// systemctl reboot, or the init system's own reboot (OpenRC, SysV).
	argv := []string{"reboot"}
	if init == service.Systemd {
		argv = []string{"systemctl", "reboot"}
	}
	if err := a.Docker.HostRun(ctx, argv...); err != nil {
		return fmt.Errorf("reboot: %w", err)
	}
	a.Log.OKf("The server is rebooting.")
	return nil
}

func (a *App) adminRestartCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:   "restart",
		Short: "Restart the /admin agent and the login service (FoundryVTT keeps running)",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			services := []string{docker.AuthService}
			if a.Cfg.WebAdmin {
				services = append(services, docker.AgentService)
			}
			if err := a.Docker.Compose(cmd.Context(), false, append([]string{"restart"}, services...)...); err != nil {
				return err
			}
			a.Log.OKf("Restarted %s.", strings.Join(services, " and "))
			return nil
		},
	})
}
