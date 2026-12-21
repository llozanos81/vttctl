package cli

import (
	"context"
	"errors"
	"fmt"
	"path/filepath"
	"strings"
	"text/tabwriter"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/foundry"
)

const devHelp = `The development instance is a second FoundryVTT with its own user data
(volume ` + docker.DevVolume + `), on NGINX_DEV_PORT over plain HTTP. Use it to
try modules, systems, world changes or a new FoundryVTT version without
touching the players' server:

  vttctl dev import             copy production's data into dev
  vttctl dev version 14.360     run dev on another FoundryVTT version
  vttctl dev start              then work at http://<host>:NGINX_DEV_PORT
  vttctl dev diff               what differs from production
  vttctl dev promote            back up production, then copy dev into it

Check FoundryVTT's license terms before running two instances with the
same license key.`

func (a *App) devCmd() *cobra.Command {
	cmd := withEnv(&cobra.Command{
		Use:     "dev",
		GroupID: groupRun,
		Short:   "Development instance: status, import from production, promote to production",
		Long:    "Show the development instance.\n\n" + devHelp,
		Args:    cobra.NoArgs,
		RunE:    func(cmd *cobra.Command, _ []string) error { return a.devStatus(cmd.Context()) },
	})
	start := withEnv(&cobra.Command{
		Use:   "start",
		Short: "Start the development instance",
		Args:  cobra.NoArgs,
		RunE:  func(cmd *cobra.Command, _ []string) error { return a.devStart(cmd.Context()) },
	})
	stop := withEnv(&cobra.Command{
		Use:   "stop",
		Short: "Stop the development instance",
		Args:  cobra.NoArgs,
		RunE:  func(cmd *cobra.Command, _ []string) error { return a.devStop(cmd.Context()) },
	})
	diff := withEnv(&cobra.Command{
		Use:   "diff",
		Short: "Show the worlds, systems and modules that differ between dev and production",
		Args:  cobra.NoArgs,
		RunE:  func(cmd *cobra.Command, _ []string) error { return a.devDiff(cmd.Context()) },
	})
	var reset bool
	version := withEnv(&cobra.Command{
		Use:   "version [version]",
		Short: "Run the development instance on another FoundryVTT version (DEV_VER)",
		Long: `Set DEV_VER, build its image if needed and restart dev on it. Use it to
try a FoundryVTT upgrade on a copy of the worlds first; ` + "`vttctl dev promote`" + `
then moves the data and the version to production. --reset runs dev on
DEFAULT_VER again.`,
		Args: cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			if reset == (len(args) == 1) {
				return errors.New("give a version, or --reset")
			}
			return a.devVersion(cmd.Context(), firstArg(args))
		},
	})
	version.Flags().BoolVar(&reset, "reset", false, "run dev on DEFAULT_VER")
	var im devCopyOpts
	imp := withEnv(&cobra.Command{
		Use:   "import",
		Short: "Copy production's user data (or some worlds) into the development instance",
		Long: `Copy production's user data into dev, replacing dev's (or, with --world,
only those worlds). Production keeps running; --pause freezes it for the
few seconds of the copy so the worlds' databases are copied consistently.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.devImport(cmd.Context(), im) },
	})
	im.register(imp)
	imp.Flags().BoolVar(&im.pause, "pause", false, "pause production during the copy")
	var pr devCopyOpts
	promote := withEnv(&cobra.Command{
		Use:   "promote",
		Short: "Back up production, then replace its user data (or some worlds) with dev's",
		Long: `Move the development instance's data to production:

 1. back up production (` + "`vttctl restore`" + ` of that backup undoes the promotion);
 2. stop dev and production, so both are consistent;
 3. copy dev's user data over production's (with --world, only those
    worlds, and with --packages also every system and module);
 4. if dev runs a newer FoundryVTT (DEV_VER), make it production's
    DEFAULT_VER too, unless --keep-version;
 5. start production (and dev) again.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.devPromote(cmd.Context(), pr) },
	})
	pr.register(promote)
	promote.Flags().BoolVar(&pr.noBackup, "no-backup", false, "do not back up production first (no way back)")
	promote.Flags().BoolVar(&pr.keepVersion, "keep-version", false, "keep production's FoundryVTT version even if dev runs a newer one")
	promote.Flags().BoolVar(&pr.force, "force", false, "skip the version compatibility check")
	cmd.AddCommand(start, stop, diff, version, imp, promote)
	return cmd
}

type devCopyOpts struct {
	worlds                       []string
	packages                     bool
	pause, noBackup, keepVersion bool
	force                        bool
}

func (o *devCopyOpts) register(c *cobra.Command) {
	c.Flags().StringArrayVar(&o.worlds, "world", nil, "copy only this world (repeat for several); default: all user data")
	c.Flags().BoolVar(&o.packages, "packages", false, "with --world, also copy every system and module")
}

func (a *App) running(ctx context.Context, project, service string) string {
	id, _ := a.Docker.Container(ctx, project, service)
	return id
}

func (a *App) devURL() string {
	return fmt.Sprintf("http://%s:%d", a.Cfg.FQDN(), a.Cfg.NginxDevPort)
}

func (a *App) devStatus(ctx context.Context) error {
	w := tabwriter.NewWriter(a.Stdout, 0, 4, 2, ' ', 0)
	state := "stopped"
	if a.running(ctx, docker.DevProject, docker.AppService) != "" {
		state = "running at " + a.devURL()
	}
	fmt.Fprintf(w, "Development:\t%s\n", state)
	fmt.Fprintf(w, "Version:\tdev %s, production %s\n", orUnknown(a.Cfg.DevVersion()), orUnknown(a.Cfg.DefaultVer))
	fmt.Fprintf(w, "Starts with vttctl start:\t%t (DEV_ENABLED)\n", a.Cfg.DevEnabled)
	for _, v := range []struct{ name, volume string }{{"dev", docker.DevVolume}, {"production", docker.Volume}} {
		if !a.Docker.VolumeExists(ctx, v.volume) {
			fmt.Fprintf(w, "Data (%s):\tnone yet\n", v.name)
			continue
		}
		c, err := backup.VolumeContents(ctx, a.Docker, v.volume)
		if err != nil {
			return err
		}
		fmt.Fprintf(w, "Data (%s):\t%d worlds, %d systems, %d modules\n", v.name, len(c.Worlds), len(c.Systems), len(c.Modules))
	}
	return w.Flush()
}

func (a *App) devImage(ctx context.Context) error {
	v := a.Cfg.DevVersion()
	if v == "" {
		return errors.New("DEFAULT_VER is not set; run `vttctl build` or `vttctl default`")
	}
	return a.prepareVersion(ctx, v)
}

func (a *App) devStart(ctx context.Context) error {
	if err := a.devImage(ctx); err != nil {
		return err
	}
	if err := a.ensureRuntime(ctx); err != nil {
		return err
	}
	if _, err := a.Docker.EnsureVolume(ctx, docker.DevVolume); err != nil {
		return err
	}
	if err := a.Docker.Compose(ctx, true, "up", "-d", "--remove-orphans"); err != nil {
		return err
	}
	a.Log.OKf("Development instance (FoundryVTT %s) started: %s", a.Cfg.DevVersion(), a.devURL())
	return nil
}

func (a *App) devStop(ctx context.Context) error {
	if id := a.running(ctx, docker.DevProject, docker.AppService); id != "" {
		if _, err := a.Docker.ExecOutput(ctx, id, "pm2", "stop", "all"); err != nil {
			a.Log.Debugf("pm2 stop: %v", err)
		}
	}
	if err := a.Docker.Compose(ctx, true, "stop"); err != nil {
		return err
	}
	a.Log.OKf("Development instance stopped.")
	return nil
}

func (a *App) devDiff(ctx context.Context) error {
	var c [2]backup.Contents
	for i, v := range []string{docker.DevVolume, docker.Volume} {
		if !a.Docker.VolumeExists(ctx, v) {
			continue
		}
		var err error
		if c[i], err = backup.VolumeContents(ctx, a.Docker, v); err != nil {
			return err
		}
	}
	changes := backup.Diff(c[0], c[1])
	if len(changes) == 0 {
		fmt.Fprintln(a.Stdout, "Dev and production have the same worlds, systems and modules (contents may still differ).")
		return nil
	}
	w := tabwriter.NewWriter(a.Stdout, 0, 4, 2, ' ', 0)
	fmt.Fprintln(w, "KIND\tID\tDEV\tPRODUCTION")
	for _, ch := range changes {
		fmt.Fprintf(w, "%s\t%s\t%s\t%s\n", ch.Kind, ch.ID, orDash(ch.From), orDash(ch.To))
	}
	return w.Flush()
}

func (a *App) devVersion(ctx context.Context, version string) error {
	if version != "" {
		if !foundry.ValidVersion(version) {
			return fmt.Errorf("invalid version %q, expected e.g. 13.351", version)
		}
		if a.Docker.VolumeExists(ctx, docker.DevVolume) {
			worlds, err := backup.VolumeWorlds(ctx, a.Docker, docker.DevVolume)
			if err == nil && len(worlds) > 0 {
				compat, err := foundry.LoadCompat(a.Paths.FoundryJSON())
				if err != nil {
					return err
				}
				m := backup.Manifest{Worlds: worlds}
				if err := foundry.CheckRestore(compat, m.Newest(), m.Oldest(), version); err != nil {
					return fmt.Errorf("dev's worlds cannot run on FoundryVTT %s: %w", version, err)
				}
			}
		}
		if err := a.prepareVersion(ctx, version); err != nil {
			return err
		}
	}
	if err := config.SetKey(a.Paths.Env(), "DEV_VER", version); err != nil {
		return err
	}
	if err := a.reloadConfig(); err != nil {
		return err
	}
	a.Log.OKf("The development instance runs FoundryVTT %s.", a.Cfg.DevVersion())
	if a.running(ctx, docker.DevProject, docker.WebService) != "" {
		return a.devStart(ctx)
	}
	a.Log.Infof("Start it with `vttctl dev start`.")
	return nil
}

func (a *App) devImport(ctx context.Context, o devCopyOpts) error {
	if !a.Docker.VolumeExists(ctx, docker.Volume) {
		return fmt.Errorf("volume %s does not exist: production has no data yet", docker.Volume)
	}
	if foundry.Compare(a.Cfg.DevVersion(), a.Cfg.DefaultVer) < 0 && !o.force {
		return fmt.Errorf("dev runs FoundryVTT %s, older than production's %s, and could not read the data: run `vttctl dev version %s` first", a.Cfg.DevVersion(), a.Cfg.DefaultVer, a.Cfg.DefaultVer)
	}
	what := "ALL of dev's user data with production's"
	if len(o.worlds) > 0 {
		what = "dev's worlds " + strings.Join(o.worlds, ", ") + " with production's"
	}
	if err := confirmOrCancel(a.Prompt, "Replace "+what+"? Production is not changed."); err != nil {
		return err
	}
	if _, err := a.Docker.EnsureVolume(ctx, docker.DevVolume); err != nil {
		return err
	}
	devApp := a.running(ctx, docker.DevProject, docker.AppService)
	if devApp != "" {
		if err := a.Docker.Compose(ctx, true, "stop", docker.AppService); err != nil {
			return err
		}
	}
	if prod := a.running(ctx, docker.ProdProject, docker.AppService); prod != "" && o.pause {
		a.Log.Infof("Pausing production during the copy ...")
		if err := a.Docker.Pause(ctx, prod); err != nil {
			return err
		}
		defer func() {
			if err := a.Docker.Unpause(context.WithoutCancel(ctx), prod); err != nil {
				a.Log.Errorf("Could not resume production: %v (run `docker unpause %s`)", err, prod)
			}
		}()
	}
	err := backup.CopyVolume(ctx, a.Docker, docker.Volume, docker.DevVolume, backup.CopyOptions{Worlds: o.worlds, Packages: o.packages, Log: a.Log.Infof})
	if devApp != "" {
		if serr := a.Docker.Compose(context.WithoutCancel(ctx), true, "start", docker.AppService); serr != nil {
			a.Log.Errorf("Could not start dev again: %v", serr)
		}
	}
	if err != nil {
		return err
	}
	a.Log.OKf("Imported production's data into dev. Start it with `vttctl dev start`: %s", a.devURL())
	return nil
}

func (a *App) devPromote(ctx context.Context, o devCopyOpts) error {
	if !a.Docker.VolumeExists(ctx, docker.DevVolume) {
		return fmt.Errorf("volume %s does not exist: the development instance has no data", docker.DevVolume)
	}
	target := a.Cfg.DefaultVer
	devVer := a.Cfg.DevVersion()
	if foundry.Compare(devVer, target) > 0 && !o.keepVersion {
		target = devVer
	}
	worlds, err := backup.VolumeWorlds(ctx, a.Docker, docker.DevVolume)
	if err != nil {
		return err
	}
	if len(worlds) > 0 {
		compat, err := foundry.LoadCompat(a.Paths.FoundryJSON())
		if err != nil {
			return err
		}
		m := backup.Manifest{Worlds: worlds}
		if err := foundry.CheckRestore(compat, m.Newest(), m.Oldest(), target); err != nil {
			if !o.force {
				return fmt.Errorf("production's FoundryVTT %s cannot read dev's worlds: %w (promote without --keep-version, or --force)", target, err)
			}
			a.Log.Warnf("Promoting anyway (--force): %v", err)
		}
	}
	what := "ALL of production's user data with dev's"
	if len(o.worlds) > 0 {
		what = "production's worlds " + strings.Join(o.worlds, ", ") + " with dev's"
		if o.packages {
			what += ", and overwrite its systems and modules with dev's"
		}
	}
	if target != a.Cfg.DefaultVer {
		what += fmt.Sprintf(", and upgrade production to FoundryVTT %s", target)
	}
	if err := confirmOrCancel(a.Prompt, "Replace "+what+"? Players are disconnected for a moment."); err != nil {
		return err
	}
	var safety string
	if !o.noBackup && a.Docker.VolumeExists(ctx, docker.Volume) {
		a.Log.Infof("Backing up production first ...")
		f, err := a.backup(ctx, false, ".before-promote")
		if err != nil {
			return fmt.Errorf("backup before promote: %w", err)
		}
		safety = filepath.Base(f.Path)
	}
	if _, err := a.Docker.EnsureVolume(ctx, docker.Volume); err != nil {
		return err
	}
	devApp := a.running(ctx, docker.DevProject, docker.AppService)
	if devApp != "" {
		if err := a.Docker.Compose(ctx, true, "stop", docker.AppService); err != nil {
			return err
		}
	}
	prodApp := a.running(ctx, docker.ProdProject, docker.AppService)
	if prodApp != "" {
		a.Log.Infof("Stopping production during the copy ...")
		if _, err := a.Docker.ExecOutput(ctx, prodApp, "pm2", "stop", "all"); err != nil {
			a.Log.Debugf("pm2 stop: %v", err)
		}
		if err := a.Docker.Compose(ctx, false, "stop", docker.AppService); err != nil {
			return err
		}
	}
	err = backup.CopyVolume(ctx, a.Docker, docker.DevVolume, docker.Volume, backup.CopyOptions{Worlds: o.worlds, Packages: o.packages, Log: a.Log.Infof})
	bg := context.WithoutCancel(ctx)
	if err == nil && target != a.Cfg.DefaultVer {
		if err = config.SetKey(a.Paths.Env(), "DEFAULT_VER", target); err == nil {
			err = a.reloadConfig()
		}
		if err == nil {
			a.Log.Infof("Production now runs FoundryVTT %s.", target)
			err = a.start(bg)
			prodApp = ""
		}
	}
	if prodApp != "" {
		if serr := a.Docker.Compose(bg, false, "start", docker.AppService); serr != nil {
			a.Log.Errorf("Could not start production again: %v", serr)
		}
	}
	if devApp != "" {
		if serr := a.Docker.Compose(bg, true, "start", docker.AppService); serr != nil {
			a.Log.Errorf("Could not start dev again: %v", serr)
		}
	}
	if err != nil {
		if safety != "" {
			a.Log.Errorf("Promotion failed. Production's previous data is in %s: `vttctl restore %s` puts it back.", safety, safety)
		}
		return err
	}
	msg := "Promoted dev to production."
	if safety != "" {
		msg += fmt.Sprintf(" To undo it: vttctl restore %s", safety)
	}
	a.Log.OKf("%s", msg)
	return nil
}
