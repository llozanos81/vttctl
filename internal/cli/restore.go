package cli

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/logx"
)

// restoreFlags are shared by the restore commands.
type restoreFlags struct {
	to          string
	merge       bool
	force       bool
	backupFirst bool
}

func (f *restoreFlags) register(cmd *cobra.Command, prod bool) {
	if prod {
		cmd.Flags().StringVar(&f.to, "to", "", "FoundryVTT version to run after the restore (default: DEFAULT_VER); it becomes the default")
		cmd.Flags().BoolVar(&f.backupFirst, "backup-first", false, "back up the current data before replacing it")
	}
	cmd.Flags().BoolVar(&f.merge, "merge", false, "extract over the current files instead of replacing the user data")
	cmd.Flags().BoolVar(&f.force, "force", false, "restore even if the target version cannot read the backup's data")
}

const restoreHelp = `The backup's FoundryVTT version and the version of each world are read
from the archive (or its .json sidecar). The target version (DEFAULT_VER,
or --to) must be the same or newer: FoundryVTT never downgrades data. Each
FoundryVTT release only migrates data from the last two generations, so
older backups must be upgraded in steps. Worlds migrate the first time
they are launched in the new version.

The current user data is replaced: it is moved aside, the archive is
extracted, and on any error the previous data is put back. Use --merge to
extract over the existing files instead, and --backup-first to keep a copy
of the current data. Symbolic links and device files in the archive are
skipped.`

func (a *App) restoreCmd() *cobra.Command {
	var f restoreFlags
	cmd := withEnv(&cobra.Command{
		Use:     "restore [backup]",
		GroupID: groupData,
		Short:   "Restore a backup into the user data volume",
		Long: `Restore a backup from ~/.vttctl/backups/FoundryVTT into the user data
volume. Without an argument, pick one from a list (with --yes: the latest).
FoundryVTT is stopped during the restore and started again afterwards.

` + restoreHelp,
		Example: `  vttctl restore foundry_userdata_12.343-20260101.tar
  vttctl restore foundry_userdata_12.343-20260101.tar --to 13.351 --backup-first`,
		Args: cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			path, err := a.pickBackup(firstArg(args))
			if err != nil {
				return err
			}
			return a.restoreInto(cmd.Context(), path, false, f)
		},
	})
	f.register(cmd, true)
	return cmd
}

func (a *App) restoreTarCmd() *cobra.Command {
	var f restoreFlags
	cmd := withEnv(&cobra.Command{
		Use:     "restore-tar <file>",
		GroupID: groupData,
		Short:   "Restore any FoundryVTT user-data archive (.tar, .tar.gz, .tgz, .tar.bz2)",
		Long: `Restore an archive made outside vttctl. The archive must contain the
FoundryVTT user-data directories (Data, Config, Logs) at any depth; leading
directories are stripped automatically. Archives without a vttctl manifest
are read completely first to find the worlds' versions.

` + restoreHelp,
		Args: cobra.ExactArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			path, err := filepath.Abs(args[0])
			if err != nil {
				return err
			}
			if _, err := os.Stat(path); err != nil {
				return err
			}
			return a.restoreInto(cmd.Context(), path, false, f)
		},
	})
	f.register(cmd, true)
	return cmd
}

func (a *App) restoreDevCmd() *cobra.Command {
	var f restoreFlags
	cmd := withEnv(&cobra.Command{
		Use:     "restoredev [backup]",
		GroupID: groupData,
		Short:   "Restore a backup (default: the latest) into the development instance",
		Long:    "Restore a backup into the development instance, which also runs DEFAULT_VER.\n\n" + restoreHelp,
		Args:    cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			arg := firstArg(args)
			var path string
			var err error
			if arg == "" {
				files, lerr := backup.List(a.Paths.Backups())
				if lerr != nil {
					return lerr
				}
				latest, ok := backup.Latest(files)
				if !ok {
					return fmt.Errorf("no backups in %s", a.Paths.Backups())
				}
				path = latest.Path
			} else if path, err = a.resolveBackup(arg); err != nil {
				return err
			}
			return a.restoreInto(cmd.Context(), path, true, f)
		},
	})
	f.register(cmd, false)
	return cmd
}

func (a *App) backupInspectCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "inspect <backup>",
		Short: "Show a backup's FoundryVTT version, its worlds and the versions it can be restored into",
		Args:  cobra.ExactArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			path, err := a.resolveBackup(args[0])
			if err != nil {
				if path, err = filepath.Abs(args[0]); err != nil {
					return err
				}
			}
			m, err := a.inspectBackup(path, a.Log)
			if err != nil {
				return err
			}
			w := a.Stdout
			fmt.Fprintf(w, "Backup:       %s\n", filepath.Base(path))
			fmt.Fprintf(w, "FoundryVTT:   %s\n", orUnknown(m.FoundryVersion))
			if !m.Created.IsZero() {
				fmt.Fprintf(w, "Created:      %s\n", m.Created.Format(time.RFC3339))
			}
			for _, wd := range m.Worlds {
				fmt.Fprintf(w, "World:        %-24s FoundryVTT %-8s %s %s\n", wd.ID, orUnknown(wd.CoreVersion), wd.System, wd.SystemVersion)
			}
			ok, bad := a.newRestoreChecker(a.installed(cmd.Context())).targets(m)
			fmt.Fprintf(w, "Restore into: %s\n", strings.Join(ok, ", "))
			if len(ok) == 0 {
				fmt.Fprintf(w, "Restore into: none of the installed versions\n")
			}
			for _, b := range bad {
				fmt.Fprintf(w, "  not %s\n", b)
			}
			return nil
		},
	}
}

func orUnknown(v string) string {
	if v == "" {
		return "unknown"
	}
	return v
}

// logWorlds prints one line per world.
func logWorlds(log *logx.Logger, worlds []backup.World) {
	for _, w := range worlds {
		log.Infof("  world %-24s FoundryVTT %-8s %s %s", w.ID, orUnknown(w.CoreVersion), w.System, w.SystemVersion)
	}
}

// installedVersions lists versions that are extracted or have an image,
// sorted, without duplicates.
func installedVersions(extracted, images []string) []string {
	seen := map[string]bool{}
	var out []string
	for _, v := range append(append([]string{}, extracted...), images...) {
		if !seen[v] {
			seen[v] = true
			out = append(out, v)
		}
	}
	foundry.Sort(out)
	return out
}

// restoreChecker answers which installed versions can run a backup. It
// reads the version table and asks Docker once, then serves any number
// of backups (the dashboard lists them all every few seconds).
type restoreChecker struct {
	compat    map[int]foundry.Compat
	err       error
	installed []string
}

// newRestoreChecker builds a checker from the extracted versions and the
// image tags the caller already has.
func (a *App) newRestoreChecker(extracted, images []string) restoreChecker {
	compat, err := foundry.LoadCompat(a.Paths.FoundryJSON())
	return restoreChecker{compat: compat, err: err, installed: installedVersions(extracted, images)}
}

// installed reads the extracted versions and image tags.
func (a *App) installed(ctx context.Context) (extracted, images []string) {
	extracted, _ = foundry.ExtractedVersions(a.Paths.Foundry())
	images, _ = a.Docker.ImageVersions(ctx)
	return extracted, images
}

// targets splits the installed versions into those that can run the
// backup's data and the reasons the others cannot.
func (rc restoreChecker) targets(m backup.Manifest) (ok, bad []string) {
	if rc.err != nil {
		return nil, []string{rc.err.Error()}
	}
	for _, v := range rc.installed {
		if err := foundry.CheckRestore(rc.compat, m.Newest(), m.Oldest(), v); err != nil {
			bad = append(bad, v+": "+err.Error())
		} else {
			ok = append(ok, v)
		}
	}
	return ok, bad
}

// inspectBackup returns an archive's manifest, scanning archives without
// one and caching the result next to archives in the backups directory.
func (a *App) inspectBackup(path string, log *logx.Logger) (backup.Manifest, error) {
	if m, ok, err := backup.ReadManifest(path); err != nil || ok {
		return m, err
	}
	if _, err := os.Stat(path + ".json"); err != nil {
		log.Infof("%s has no vttctl manifest; reading it to find its worlds ...", filepath.Base(path))
	}
	m, err := backup.Inspect(path)
	if err != nil {
		return m, err
	}
	if filepath.Dir(path) == filepath.Clean(a.Paths.Backups()) {
		if err := backup.WriteSidecar(path, m); err != nil {
			log.Warnf("Could not cache the manifest: %v", err)
		}
	}
	return m, nil
}

func (a *App) restoreInto(ctx context.Context, archive string, dev bool, f restoreFlags) error {
	volume := docker.Volume
	if dev {
		volume = docker.DevVolume
	}
	how := "The current user data is replaced (it is put back if the restore fails)."
	if f.merge {
		how = "Files with the same names are overwritten; other files are kept."
	}
	if err := confirmOrCancel(a.Prompt, fmt.Sprintf("Restore %s into volume %s? %s", filepath.Base(archive), volume, how)); err != nil {
		return err
	}
	return a.restoreArchive(ctx, archive, dev, f, a.Log)
}

// restoreArchive restores without asking; the caller confirmed.
func (a *App) restoreArchive(ctx context.Context, archive string, dev bool, f restoreFlags, log *logx.Logger) error {
	volume, project := docker.Volume, docker.ProdProject
	if dev {
		volume, project = docker.DevVolume, docker.DevProject
	}
	if _, err := backup.DetectStrip(archive); err != nil {
		return err
	}
	m, err := a.inspectBackup(archive, log)
	if err != nil {
		return err
	}
	log.Infof("%s: FoundryVTT %s, %d world(s).", filepath.Base(archive), orUnknown(m.FoundryVersion), len(m.Worlds))
	logWorlds(log, m.Worlds)
	current := a.Cfg.DefaultVer
	target := current
	if f.to != "" {
		if !foundry.ValidVersion(f.to) {
			return fmt.Errorf("invalid version %q, expected e.g. 13.351", f.to)
		}
		target = f.to
	}
	if target == "" {
		return errors.New("DEFAULT_VER is not set: pass --to <version>")
	}
	compat, err := foundry.LoadCompat(a.Paths.FoundryJSON())
	if err != nil {
		return err
	}
	if err := foundry.CheckRestore(compat, m.Newest(), m.Oldest(), target); err != nil {
		if !f.force {
			return fmt.Errorf("cannot restore into FoundryVTT %s: %w (--force restores anyway)", target, err)
		}
		log.Warnf("Restoring anyway (--force): %v", err)
	}
	if m.Newest() == "" {
		log.Warnf("The backup's FoundryVTT version is unknown; make sure %s can read it.", target)
	}
	if target != current {
		if err := a.prepareVersion(ctx, target); err != nil {
			return err
		}
	}
	if f.backupFirst && a.Docker.VolumeExists(ctx, docker.Volume) {
		log.Infof("Backing up the current data first ...")
		if _, err := a.backup(ctx, false, ".before-restore"); err != nil {
			return fmt.Errorf("backup before restore: %w", err)
		}
	}
	if _, err := a.Docker.EnsureVolume(ctx, volume); err != nil {
		return err
	}
	id, _ := a.Docker.Container(ctx, project, docker.AppService)
	if id != "" {
		log.Infof("Stopping FoundryVTT during the restore ...")
		if err := a.Docker.Compose(ctx, dev, "stop", docker.AppService); err != nil {
			return err
		}
	}
	log.Infof("Restoring %s ...", filepath.Base(archive))
	err = backup.Restore(ctx, a.Docker, archive, volume, a.Cfg.FoundryUID, a.Cfg.FoundryGID,
		backup.RestoreOptions{Merge: f.merge, Log: log.Infof})
	if err == nil && target != current {
		if err = config.SetKey(a.Paths.Env(), "DEFAULT_VER", target); err == nil {
			err = a.reloadConfig()
		}
		if err == nil {
			log.Infof("Default version set to %s; starting it ...", target)
			if err := a.start(context.WithoutCancel(ctx)); err != nil {
				return err
			}
			id = ""
		}
	}
	if id != "" {
		if serr := a.Docker.Compose(context.WithoutCancel(ctx), dev, "start", docker.AppService); serr != nil {
			log.Errorf("Could not start FoundryVTT again: %v", serr)
		} else {
			log.Infof("FoundryVTT is starting again.")
		}
	}
	if err != nil {
		return err
	}
	log.OKf("Restored %s into %s (FoundryVTT %s).", filepath.Base(archive), volume, target)
	if n := m.Newest(); n != "" && foundry.Compare(target, n) > 0 {
		log.Infof("FoundryVTT %s migrates each world from %s the first time it is launched: launch every world once, then take a new backup.", target, n)
	}
	return nil
}

// prepareVersion makes sure the image for version exists: it extracts the
// downloaded zip and builds the image when needed.
func (a *App) prepareVersion(ctx context.Context, version string) error {
	if a.Docker.ImageExists(ctx, docker.Image(version)) {
		return nil
	}
	if _, err := os.Stat(a.Paths.VersionDir(version)); err != nil {
		if _, zerr := foundry.FindZip(a.Paths.Downloads(), version); zerr != nil {
			return fmt.Errorf("FoundryVTT %s is not downloaded; run `vttctl download <url>` first", version)
		}
		if err := a.extract(version); err != nil {
			return err
		}
	}
	return a.build(ctx, version, false)
}

// checkUpgrade refuses an upgrade the current worlds cannot survive.
func (a *App) checkUpgrade(ctx context.Context, target string) error {
	if !a.Docker.VolumeExists(ctx, docker.Volume) {
		return nil
	}
	worlds, err := backup.VolumeWorlds(ctx, a.Docker, docker.Volume)
	if err != nil {
		a.Log.Warnf("Could not read the worlds' versions: %v", err)
		return nil
	}
	if len(worlds) == 0 {
		return nil
	}
	compat, err := foundry.LoadCompat(a.Paths.FoundryJSON())
	if err != nil {
		return err
	}
	m := backup.Manifest{Worlds: worlds}
	return foundry.CheckRestore(compat, m.Newest(), m.Oldest(), target)
}
