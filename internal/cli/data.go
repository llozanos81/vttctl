package cli

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/prompt"
)

func (a *App) backupCmd() *cobra.Command {
	var cleanup, stop bool
	cmd := withEnv(&cobra.Command{
		Use:     "backup",
		GroupID: "data",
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
			return a.backup(cmd.Context(), stop)
		},
	})
	cmd.Flags().BoolVar(&cleanup, "cleanup", false, "delete backups instead of creating one")
	cmd.Flags().BoolVar(&stop, "stop", false, "stop FoundryVTT during the backup for a consistent snapshot")
	cmd.AddCommand(a.backupPasswordCmd(), a.backupListCmd())
	return cmd
}

func (a *App) backup(ctx context.Context, stop bool) error {
	if !a.Docker.VolumeExists(ctx, docker.Volume) {
		return fmt.Errorf("volume %s does not exist: nothing to back up", docker.Volume)
	}
	st := a.fetchStatus(ctx)
	version := st.VersionString()
	if version == "" {
		version = a.Cfg.DefaultVer
	}
	if version == "" {
		return errors.New("cannot tell the FoundryVTT version: start FoundryVTT or set DEFAULT_VER")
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
				return err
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
	begin := a.Now()
	name := backup.Name(version, begin)
	if _, err := os.Stat(filepath.Join(a.Paths.Backups(), name)); err == nil {
		a.Log.Warnf("%s already exists and will be replaced when this backup completes (one backup per version and day).", name)
	}
	a.Log.Infof("Backing up FoundryVTT %s to %s ...", version, name)
	f, err := backup.Create(ctx, a.Docker, a.Paths.Backups(), docker.Volume, name)
	if err != nil {
		return err
	}
	if err := a.refreshBackups(version); err != nil {
		return fmt.Errorf("backup saved, but the listing was not updated: %w", err)
	}
	a.Log.OKf("Backup %s (%s, md5 %s) created in %s.", f.Name, backup.HumanSize(f.Size), f.MD5, a.Now().Sub(begin).Round(time.Second))
	a.Log.Infof("Download it from %s/backups/", a.Cfg.PublicURL())
	return nil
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
	var user string
	var generate bool
	cmd := &cobra.Command{
		Use:   "password",
		Short: "Set the login for the /backups page",
		Long: `Set the user and password nginx asks for on the /backups page. The
password is stored as a SHA-512 crypt hash in
~/.vttctl/docker/nginx/auth/backups.htpasswd and applies immediately.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			var pw string
			var err error
			if generate {
				pw, err = backup.RandomString(20, "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789")
				if err != nil {
					return err
				}
			} else {
				pw, err = a.Prompt.Password("New password")
				if err != nil {
					return err
				}
				again, err := a.Prompt.Password("Repeat password")
				if err != nil {
					return err
				}
				if pw != again {
					return errors.New("passwords do not match")
				}
			}
			line, err := backup.HtpasswdLine(user, pw)
			if err != nil {
				return err
			}
			if err := config.WriteFileAtomic(a.Paths.Htpasswd(), []byte(line), 0o644); err != nil {
				return err
			}
			if generate {
				a.Log.Warnf("Backups page login: user %s, password %s", user, pw)
			}
			a.Log.OKf("Backups page login updated for user %s.", user)
			return nil
		},
	}
	cmd.Flags().StringVar(&user, "user", "admin", "user name")
	cmd.Flags().BoolVar(&generate, "generate", false, "generate a random password and print it")
	return cmd
}

func (a *App) restoreCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "restore [backup]",
		GroupID: "data",
		Short:   "Restore a backup into the user data volume",
		Long: `Restore a backup from ~/.vttctl/backups/FoundryVTT into the user data
volume. Without an argument, pick one from a list (with --yes: the latest).
FoundryVTT is stopped during the restore and started again afterwards.`,
		Args: cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			path, err := a.pickBackup(firstArg(args))
			if err != nil {
				return err
			}
			return a.restoreInto(cmd.Context(), path, false)
		},
	})
}

func (a *App) restoreTarCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "restore-tar <file>",
		GroupID: "data",
		Short:   "Restore any FoundryVTT user-data archive (.tar, .tar.gz, .tgz, .tar.bz2)",
		Long: `Restore an archive made outside vttctl. The archive must contain the
FoundryVTT user-data directories (Data, Config, Logs) at any depth; leading
directories are stripped automatically.`,
		Args: cobra.ExactArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			path, err := filepath.Abs(args[0])
			if err != nil {
				return err
			}
			if _, err := os.Stat(path); err != nil {
				return err
			}
			return a.restoreInto(cmd.Context(), path, false)
		},
	})
}

func (a *App) restoreDevCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "restoredev [backup]",
		GroupID: "data",
		Short:   "Restore a backup (default: the latest) into the development instance",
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
			return a.restoreInto(cmd.Context(), path, true)
		},
	})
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

func (a *App) restoreInto(ctx context.Context, archive string, dev bool) error {
	volume, project := docker.Volume, docker.ProdProject
	if dev {
		volume, project = docker.DevVolume, docker.DevProject
	}
	if err := confirmOrCancel(a.Prompt, fmt.Sprintf("Restore %s into volume %s? Files with the same names are overwritten.", filepath.Base(archive), volume)); err != nil {
		return err
	}
	if _, err := backup.DetectStrip(archive); err != nil {
		return err
	}
	if _, err := a.Docker.EnsureVolume(ctx, volume); err != nil {
		return err
	}
	id, _ := a.Docker.Container(ctx, project, docker.AppService)
	if id != "" {
		a.Log.Infof("Stopping FoundryVTT during the restore ...")
		if err := a.Docker.Compose(ctx, dev, "stop", docker.AppService); err != nil {
			return err
		}
	}
	a.Log.Infof("Restoring %s ...", filepath.Base(archive))
	err := backup.Restore(ctx, a.Docker, archive, volume, a.Cfg.FoundryUID, a.Cfg.FoundryGID)
	if id != "" {
		if serr := a.Docker.Compose(context.WithoutCancel(ctx), dev, "start", docker.AppService); serr != nil {
			a.Log.Errorf("Could not start FoundryVTT again: %v", serr)
		}
	}
	if err != nil {
		return err
	}
	a.Log.OKf("Restored %s into %s.", filepath.Base(archive), volume)
	return nil
}
