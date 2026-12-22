package cli

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/agent"
	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/prompt"
)

func (a *App) backupCmd() *cobra.Command {
	var cleanup, stop bool
	cmd := withEnv(&cobra.Command{
		Use:     "backup",
		GroupID: groupData,
		Short:   "Back up the user data volume (--cleanup to delete old backups)",
		Long: `Archive the FoundryVTT user data volume into
~/.vttctl/backups/FoundryVTT/foundry_userdata_<version>-<YYYYMMDD>.tar and
update the /backups page.

The archive is written to a .partial file and renamed when complete, so an
interrupted backup is never mistaken for a good one; tmux or screen are no
longer required. Use --stop for a fully consistent snapshot: FoundryVTT is
stopped during the backup and started again afterwards.

With --cleanup, delete backups instead: pass file names, or pick them from
a list.`,
		Example: `  vttctl backup
  vttctl backup --stop
  vttctl backup --cleanup
  vttctl backup --cleanup foundry_userdata_13.346-20260101.tar -y`,
		RunE: func(cmd *cobra.Command, args []string) error {
			if cleanup {
				return a.cleanupBackups(args)
			}
			if len(args) > 0 {
				return errors.New("file names are only accepted with --cleanup")
			}
			_, err := a.backup(cmd.Context(), stop, "")
			return err
		},
	})
	cmd.Flags().BoolVar(&cleanup, "cleanup", false, "delete backups instead of creating one")
	cmd.Flags().BoolVar(&stop, "stop", false, "stop FoundryVTT during the backup for a consistent snapshot")
	cmd.AddCommand(a.backupPasswordCmd(), a.backupListCmd(), a.backupInspectCmd())
	return cmd
}

// backup archives the production volume. suffix is added to the file name
// before the extension (e.g. ".before-restore").
func (a *App) backup(ctx context.Context, stop bool, suffix string) (backup.File, error) {
	if !a.Docker.VolumeExists(ctx, docker.Volume) {
		return backup.File{}, fmt.Errorf("volume %s does not exist: nothing to back up", docker.Volume)
	}
	if err := a.checkBackupSpace(ctx); err != nil {
		return backup.File{}, err
	}
	st := a.fetchStatus(ctx)
	version := st.VersionString()
	if version == "" {
		version = a.Cfg.DefaultVer
	}
	if version == "" {
		return backup.File{}, errors.New("cannot tell the FoundryVTT version: start FoundryVTT or set DEFAULT_VER")
	}
	if v, err := foundry.Normalize(version); err == nil {
		version = v
	}
	if st.Active && !stop {
		a.Log.Warnf("World %q is active; changes made during the backup may be missed. Use --stop for a consistent snapshot.", st.WorldString())
	}
	if stop {
		if id, err := a.Docker.Container(ctx, docker.ProdProject, docker.AppService); err == nil && id != "" {
			a.Log.Infof("Stopping FoundryVTT for the backup ...")
			if err := a.Docker.Compose(ctx, false, "stop", docker.AppService); err != nil {
				return backup.File{}, err
			}
			defer func() {
				// Restart even if the backup was interrupted.
				if err := a.Docker.Compose(context.WithoutCancel(ctx), false, "start", docker.AppService); err != nil {
					a.Log.Errorf("Could not start FoundryVTT again: %v", err)
				} else {
					a.Log.Infof("FoundryVTT is starting again.")
				}
			}()
		}
	}
	worlds, err := backup.VolumeWorlds(ctx, a.Docker, docker.Volume)
	if err != nil {
		a.Log.Warnf("Could not read the worlds' versions: %v", err)
	}
	begin := a.Now()
	name := a.backupName(version, begin, suffix)
	a.Log.Infof("Backing up FoundryVTT %s to %s ...", version, name)
	f, err := backup.Create(ctx, a.Docker, a.Paths.Backups(), docker.Volume, name, backup.Manifest{
		FoundryVersion: version, Created: begin.UTC(), Vttctl: a.Version, Worlds: worlds,
	})
	if err != nil {
		return backup.File{}, err
	}
	logWorlds(a.Log, worlds)
	if err := a.refreshBackups(version); err != nil {
		return f, fmt.Errorf("backup saved, but the listing was not updated: %w", err)
	}
	a.Log.OKf("Backup %s (%s, md5 %s) created in %s.", f.Name, backup.HumanSize(f.Size), f.MD5, a.Now().Sub(begin).Round(time.Second))
	a.Log.Infof("Download it from %s/backups/", a.Cfg.PublicURL())
	return f, nil
}

// checkBackupSpace refuses a backup that would fill the disk, before
// FoundryVTT is stopped for it. If the volume cannot be measured, it only
// warns: a backup is better than none.
func (a *App) checkBackupSpace(ctx context.Context) error {
	size, err := backup.VolumeSize(ctx, a.Docker, docker.Volume)
	if err != nil {
		a.Log.Warnf("Could not check the free disk space: %v", err)
		return nil
	}
	if err := os.MkdirAll(a.Paths.Backups(), 0o755); err != nil {
		return err
	}
	free, err := agent.FreeBytes(a.Paths.Backups())
	if err != nil {
		a.Log.Warnf("Could not check the free disk space: %v", err)
		return nil
	}
	return backup.CheckSpace(size, free)
}

// backupName is foundry_userdata_<version>-<YYYYMMDD><suffix>.tar, or,
// when that exists, with the time added (-<YYYYMMDD>.<HHMMSS><suffix>.tar):
// a backup never replaces another, which may be the last good copy. The
// version and date are read from both forms. The lock (internal/lock)
// keeps two backups from choosing the same name.
func (a *App) backupName(version string, at time.Time, suffix string) string {
	base := strings.TrimSuffix(backup.Name(version, at), ".tar")
	name := base + suffix + ".tar"
	if a.backupExists(name) {
		name = base + "." + at.Format("150405") + suffix + ".tar"
	}
	return name
}

// backupExists reports whether name exists in any compression.
func (a *App) backupExists(name string) bool {
	for _, ext := range []string{"", ".gz", ".bz2"} {
		if _, err := os.Stat(filepath.Join(a.Paths.Backups(), name+ext)); err == nil {
			return true
		}
	}
	return false
}

func (a *App) cleanupBackups(names []string) error {
	files, err := backup.List(a.Paths.Backups())
	if err != nil {
		return err
	}
	if len(files) == 0 {
		a.Log.Infof("No backups in %s.", a.Paths.Backups())
		return nil
	}
	sort.Slice(files, func(i, j int) bool { return files[i].ModTime.Before(files[j].ModTime) })
	var picked []backup.File
	if len(names) > 0 {
		byName := map[string]backup.File{}
		for _, f := range files {
			byName[f.Name] = f
		}
		for _, n := range names {
			f, ok := byName[filepath.Base(n)]
			if !ok {
				return fmt.Errorf("backup %q not found in %s", n, a.Paths.Backups())
			}
			picked = append(picked, f)
		}
	} else {
		items := make([]string, len(files))
		for i, f := range files {
			items[i] = fmt.Sprintf("%s  (%s, %s)", f.Name, backup.HumanSize(f.Size), f.ModTime.Format("2006-01-02"))
		}
		idx, err := a.Prompt.ChooseMany("Select backups to delete (oldest first):", items)
		if err != nil {
			return err
		}
		for _, i := range idx {
			picked = append(picked, files[i])
		}
	}
	for _, f := range picked {
		if err := confirmOrCancel(a.Prompt, fmt.Sprintf("Delete backup %s?", f.Name)); err != nil {
			return err
		}
		if err := backup.Delete(f); err != nil {
			return err
		}
		a.Log.Infof("Deleted %s.", f.Name)
	}
	if err := a.refreshBackups(""); err != nil {
		return err
	}
	a.Log.OKf("Backup listing updated.")
	return nil
}

func (a *App) backupListCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "list",
		Short: "List backups",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			files, err := backup.List(a.Paths.Backups())
			if err != nil {
				return err
			}
			if len(files) == 0 {
				a.Log.Infof("No backups in %s", a.Paths.Backups())
				return nil
			}
			for _, f := range files {
				fmt.Fprintf(a.Stdout, "%-48s %-8s %-10s %8s %s\n", f.Name, f.Version, backup.FormatDate(f.Date), backup.HumanSize(f.Size), f.MD5)
			}
			return nil
		},
	}
}

func (a *App) backupPasswordCmd() *cobra.Command {
	return a.passwordCmd(a.backupsLogin, "Set or reset the login for the /backups page")
}

// pickBackup resolves an argument or lets the user pick a backup.
func (a *App) pickBackup(arg string) (string, error) {
	if arg != "" {
		return a.resolveBackup(arg)
	}
	files, err := backup.List(a.Paths.Backups())
	if err != nil {
		return "", err
	}
	latest, ok := backup.Latest(files)
	if !ok {
		return "", fmt.Errorf("no backups in %s", a.Paths.Backups())
	}
	if !a.Prompt.Interactive {
		if a.yes {
			return latest.Path, nil
		}
		return "", prompt.ErrNotInteractive
	}
	names := make([]string, len(files))
	for i, f := range files {
		names[i] = f.Name
	}
	i, err := a.Prompt.Choose("Select the backup to restore (latest is marked):", names, latest.Name)
	if err != nil {
		return "", err
	}
	return files[i].Path, nil
}
