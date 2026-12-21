package cli

import (
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/foundry"
	"github.com/llozanos81/vttctl/internal/home"
	"github.com/llozanos81/vttctl/internal/sysinfo"
)

func (a *App) validateCmd() *cobra.Command {
	return &cobra.Command{
		Use:     "validate",
		GroupID: groupSetup,
		Short:   "Check the host and prepare ~/.vttctl (run this first)",
		Long: `Check Docker and the Compose plugin, create the ~/.vttctl layout and the
managed files, create .env (with the wizard on a terminal, otherwise with
defaults), the backups page password, and the Docker volume and network.
Safe to run any time.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			ctx := cmd.Context()
			a.Log.Infof("vttctl home: %s", a.Paths.Home)
			if err := home.EnsureDirs(a.Paths); err != nil {
				return err
			}
			if _, err := home.SyncAssets(a.Paths); err != nil {
				return err
			}
			fresh := errors.Is(a.cfgErr, config.ErrNotFound)
			if fresh {
				if a.Prompt.Interactive && !a.yes {
					if err := a.runWizard(); err != nil {
						return err
					}
				} else {
					if err := config.Save(a.Paths.Env(), config.Defaults(), "vttctl configuration (defaults). Review and edit."); err != nil {
						return err
					}
					a.Log.Warnf("Created %s with defaults; review it or run `vttctl wizard`.", a.Paths.Env())
				}
			}
			if err := a.reloadConfig(); err != nil {
				return err
			}
			a.Log.OKf("Configuration %s is valid.", a.Paths.Env())

			var problems []string
			if _, err := a.Runner.LookPath("docker"); err != nil {
				problems = append(problems, "docker is not installed: https://docs.docker.com/engine/install/")
			} else if v, err := a.Docker.ServerVersion(ctx); err != nil {
				problems = append(problems, "cannot reach the Docker daemon; start it or add your user to the docker group (sudo usermod -aG docker $USER, then log in again)")
			} else {
				a.Log.OKf("Docker Engine %s.", v)
				if cv, err := a.Docker.ComposeVersion(ctx); err != nil {
					problems = append(problems, "the Docker Compose v2 plugin is missing: install docker-compose-plugin")
				} else {
					a.Log.OKf("Docker Compose %s.", cv)
				}
			}
			if len(problems) > 0 {
				for _, p := range problems {
					a.Log.Errorf("%s", p)
				}
				return errors.New("host is not ready")
			}
			if err := a.ensureRuntime(ctx); err != nil {
				return err
			}
			info := sysinfo.Collect(ctx, a.HTTP, "")
			switch info.Support {
			case sysinfo.Supported:
				a.Log.OKf("%s %s on %s is supported.", info.OS.Name, info.OS.VersionID, info.Arch)
			default:
				a.Log.Warnf("%s %s on %s is %s.", info.OS.Name, info.OS.VersionID, info.Arch, info.Support)
			}
			if fresh && a.Prompt.Interactive && !a.yes {
				// HTTPS: use the host's Traefik, or offer to run one.
				if err := a.traefikSetup(ctx, traefikOpts{noRestart: true}); err != nil {
					a.Log.Warnf("Traefik setup: %v. Run `vttctl traefik setup` later.", err)
				}
			} else if !a.Cfg.SSLEnabled {
				a.Log.Infof("For HTTPS, run `vttctl traefik setup`.")
			}
			if a.Cfg.DefaultVer == "" {
				a.Log.Infof("Next: copy a Linux/Node.js timed URL from foundryvtt.com and run `vttctl download \"<url>\"`.")
			}
			a.Log.OKf("Validation complete.")
			return nil
		},
	}
}

func (a *App) wizardCmd() *cobra.Command {
	return &cobra.Command{
		Use:     "wizard",
		GroupID: groupSetup,
		Short:   "Create or edit .env interactively",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if err := home.EnsureDirs(a.Paths); err != nil {
				return err
			}
			return a.runWizard()
		},
	}
}

func (a *App) runWizard() error {
	if !a.Prompt.Interactive {
		return errors.New("the wizard needs a terminal; edit .env directly instead")
	}
	c := a.Cfg // defaults or current values
	out := a.Stderr
	fmt.Fprintf(out, "vttctl configuration wizard. Press Enter to keep the value in brackets.\n\n")
	askInt := func(q string, cur, lo, hi int) (int, error) {
		for {
			s, err := a.Prompt.Ask(q, strconv.Itoa(cur))
			if err != nil {
				return 0, err
			}
			n, err := strconv.Atoi(s)
			if err == nil && n >= lo && n <= hi {
				return n, nil
			}
			fmt.Fprintf(out, "Enter a number between %d and %d.\n", lo, hi)
		}
	}
	askBool := func(q string, cur bool) (bool, error) {
		for {
			s, err := a.Prompt.Ask(q+" (true/false)", strconv.FormatBool(cur))
			if err != nil {
				return false, err
			}
			b, err := strconv.ParseBool(strings.ToLower(s))
			if err == nil {
				return b, nil
			}
			fmt.Fprintln(out, "Enter true or false.")
		}
	}
	var err error
	steps := []func() error{
		func() error {
			c.NginxProdPort, err = askInt("Nginx production port", c.NginxProdPort, 1, 65535)
			return err
		},
		func() error {
			c.PublicProdPort, err = askInt("Public port players connect to", c.PublicProdPort, 1, 65535)
			return err
		},
		func() error { c.SSLEnabled, err = askBool("Served over HTTPS by a proxy", c.SSLEnabled); return err },
		func() error { c.Hostname, err = a.Prompt.Ask("Host name (FQDN prefix)", c.Hostname); return err },
		func() error { c.Domain, err = a.Prompt.Ask("Domain", c.Domain); return err },
		func() error { c.Timezone, err = a.Prompt.Ask("Time zone", c.Timezone); return err },
		func() error { c.FoundryUID, err = askInt("FoundryVTT user ID", c.FoundryUID, 1000, 65535); return err },
		func() error { c.FoundryGID, err = askInt("FoundryVTT group ID", c.FoundryGID, 1000, 65535); return err },
		func() error {
			c.DevEnabled, err = askBool("Also run the development instance", c.DevEnabled)
			return err
		},
		func() error {
			if c.DevEnabled {
				c.NginxDevPort, err = askInt("Nginx development port", c.NginxDevPort, 1, 65535)
			}
			return err
		},
	}
	for _, s := range steps {
		if err := s(); err != nil {
			return err
		}
	}
	if err := c.Validate(); err != nil {
		return err
	}
	fmt.Fprintln(out, "\nSummary:")
	v := c.Values()
	for _, k := range config.Keys {
		fmt.Fprintf(out, "  %s=%s\n", k, v[k])
	}
	ok, err := a.Prompt.Confirm("Save this configuration?")
	if err != nil {
		return err
	}
	if !ok {
		a.Log.Warnf("Configuration not saved.")
		return nil
	}
	if err := config.Save(a.Paths.Env(), c, "vttctl configuration generated by the wizard on "+a.Now().Format("2006-01-02 15:04:05")); err != nil {
		return err
	}
	a.Log.OKf("Saved %s.", a.Paths.Env())
	return a.reloadConfig()
}

func (a *App) migrateCmd() *cobra.Command {
	var from string
	cmd := &cobra.Command{
		Use:     "migrate --from <old vttctl directory>",
		GroupID: groupSetup,
		Short:   "Move .env, downloads, releases and backups from a vttctl.sh checkout",
		Long: `Move the runtime data of an installation made with the old vttctl.sh
(a git checkout) into ~/.vttctl: .env, downloads/, FoundryVTT/<version>/ and
backups/FoundryVTT/. Existing files in ~/.vttctl are never overwritten.
Docker volumes and images are not touched.`,
		Example: "  vttctl migrate --from ~/vttctl",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if from == "" {
				return errors.New("--from is required")
			}
			if err := home.EnsureDirs(a.Paths); err != nil {
				return err
			}
			if err := confirmOrCancel(a.Prompt, fmt.Sprintf("Move vttctl data from %s to %s?", from, a.Paths.Home)); err != nil {
				return err
			}
			m := home.Migration{From: from, To: a.Paths, Log: a.Log.Infof}
			if err := m.Run(); err != nil {
				return err
			}
			if _, err := home.SyncAssets(a.Paths); err != nil {
				return err
			}
			if err := a.reloadConfig(); err != nil {
				return fmt.Errorf("migrated, but .env needs attention: %w", err)
			}
			a.Log.OKf("Migration complete. Run `vttctl validate`, then `vttctl restart`.")
			return nil
		},
	}
	cmd.Flags().StringVar(&from, "from", "", "old vttctl directory (the git checkout)")
	return cmd
}

func (a *App) defaultCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "default [version]",
		GroupID: groupSetup,
		Short:   "Set DEFAULT_VER, the FoundryVTT version `start` runs",
		Args:    cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			versions, err := foundry.ExtractedVersions(a.Paths.Foundry())
			if err != nil {
				return err
			}
			v, err := a.chooseVersion(firstArg(args), versions, "set as default")
			if err != nil {
				return err
			}
			if err := config.SetKey(a.Paths.Env(), "DEFAULT_VER", v); err != nil {
				return err
			}
			a.Log.OKf("Default version set to %s. Run `vttctl restart` to apply it.", v)
			return nil
		},
	})
}

func (a *App) upgradeCmd() *cobra.Command {
	var force bool
	cmd := withEnv(&cobra.Command{
		Use:     "upgrade <version>",
		GroupID: groupSetup,
		Short:   "Build a newer version, make it the default and restart",
		Args:    cobra.ExactArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			target := args[0]
			if !foundry.ValidVersion(target) {
				return fmt.Errorf("invalid version %q, expected e.g. 13.346", target)
			}
			if cur := a.Cfg.DefaultVer; cur != "" && foundry.Compare(target, cur) <= 0 {
				return fmt.Errorf("%s is not newer than the current default %s; use `vttctl default` to switch versions", target, cur)
			}
			if err := a.checkUpgrade(cmd.Context(), target); err != nil {
				if !force {
					return fmt.Errorf("cannot upgrade to %s: %w (--force upgrades anyway)", target, err)
				}
				a.Log.Warnf("Upgrading anyway (--force): %v", err)
			}
			if _, err := os.Stat(a.Paths.VersionDir(target)); err != nil {
				if _, zerr := foundry.FindZip(a.Paths.Downloads(), target); zerr != nil {
					return fmt.Errorf("FoundryVTT %s is not downloaded; run `vttctl download <url>` first", target)
				}
				if err := a.extract(target); err != nil {
					return err
				}
			}
			if err := a.build(cmd.Context(), target, false); err != nil {
				return err
			}
			if err := config.SetKey(a.Paths.Env(), "DEFAULT_VER", target); err != nil {
				return err
			}
			if err := a.reloadConfig(); err != nil {
				return err
			}
			if err := a.restart(cmd.Context()); err != nil {
				return err
			}
			a.Log.OKf("Upgraded to FoundryVTT %s. Each world migrates the first time it is launched.", target)
			return nil
		},
	})
	cmd.Flags().BoolVar(&force, "force", false, "upgrade even if the current worlds are too old for the target version")
	return cmd
}

func firstArg(args []string) string {
	if len(args) > 0 {
		return args[0]
	}
	return ""
}
