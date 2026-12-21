package cli

import (
	"bufio"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/spf13/cobra"
	"golang.org/x/term"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/config"
)

const passwordAlphabet = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789"

// login describes one nginx basic-auth file.
type login struct {
	path  string // htpasswd file
	label string // "Backups page" / "Admin interface"
	hint  string // command that changes it
}

func (a *App) backupsLogin() login {
	return login{a.Paths.Htpasswd(), "Backups page", "vttctl backup password"}
}

func (a *App) adminLogin() login {
	return login{a.Paths.AdminHtpasswd(), "Admin interface", "vttctl admin password"}
}

// ensureLogin creates a login with a random password the first time. The
// password is shown on a terminal; otherwise (cron, /admin jobs) it is
// saved to a private file in the secrets directory instead of a log.
// Existing files are made private: only the auth service reads them.
func (a *App) ensureLogin(l login) error {
	if info, err := os.Stat(l.path); err == nil {
		if !info.IsDir() && info.Size() > 0 {
			if info.Mode().Perm() != loginFileMode {
				if err := os.Chmod(l.path, loginFileMode); err != nil {
					return fmt.Errorf("make %s private: %w", l.path, err)
				}
			}
			return nil
		}
		if info.IsDir() { // created by Docker when the file was missing
			if err := os.Remove(l.path); err != nil {
				return fmt.Errorf("%s is a directory; remove it: %w", l.path, err)
			}
		}
	}
	pw, err := backup.RandomString(20, passwordAlphabet)
	if err != nil {
		return err
	}
	if err := writeLogin(l.path, "admin", pw); err != nil {
		return err
	}
	if a.stdoutIsTerminal() {
		a.Log.Warnf("%s login created: user admin, password %s", l.label, pw)
		a.Log.Warnf("Store it now; change it with `%s`.", l.hint)
		return nil
	}
	file := filepath.Join(a.Paths.Secrets(), strings.TrimSuffix(filepath.Base(l.path), ".htpasswd")+"-password.txt")
	_ = os.Remove(file) // left over from an earlier login
	if err := writeSecretFile(file, pw); err != nil {
		return err
	}
	a.Log.Warnf("%s login created for user admin. Not a terminal, so the password was saved to %s: read it, then delete the file. Change it with `%s`.", l.label, file, l.hint)
	return nil
}

// loginFileMode keeps password hashes away from other local users.
const loginFileMode = 0o600

func writeLogin(path, user, pw string) error {
	line, err := backup.HtpasswdLine(user, pw)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(dirOf(path), 0o755); err != nil {
		return err
	}
	return config.WriteFileAtomic(path, []byte(line), loginFileMode)
}

// writeSecretFile stores a generated password in a new private file. It
// refuses to overwrite: the path is chosen by the caller (or the agent).
func writeSecretFile(path, pw string) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return err
	}
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600) //nolint:gosec // path from the CLI user or the agent
	if err != nil {
		return fmt.Errorf("write password file: %w", err)
	}
	if _, err := fmt.Fprintln(f, pw); err != nil {
		_ = f.Close()
		_ = os.Remove(path)
		return fmt.Errorf("write password file: %w", err)
	}
	return f.Close()
}

func (a *App) stdoutIsTerminal() bool {
	f, ok := a.Stdout.(*os.File)
	return ok && term.IsTerminal(int(f.Fd()))
}

func dirOf(p string) string {
	if i := strings.LastIndexByte(p, '/'); i > 0 {
		return p[:i]
	}
	return "."
}

// passwordCmd builds `password` subcommands for a login.
func (a *App) passwordCmd(get func() login, short string) *cobra.Command {
	var user, outFile, pwFile string
	var generate, fromStdin bool
	cmd := &cobra.Command{
		Use:   "password",
		Short: short,
		Long: short + `.

Without flags the new password is asked twice on the terminal. --generate
(or --reset) creates a random one and prints only the password on standard
output, never in the log; with --output-file it is written to a new private
file instead. --stdin reads it from standard input for scripts, and
--password-file from a private file that is deleted after reading (used by
/admin, so the password never appears in a process list). The
password is stored as a SHA-512 crypt hash and applies immediately, without
restarting nginx.`,
		Example: `  vttctl admin password             # type a new password
  vttctl admin password --reset     # forgot it: print a new random one
  PW=$(vttctl backup password --generate)
  echo "$PW" | vttctl admin password --stdin`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			l := get()
			if outFile != "" && !generate {
				return errors.New("--output-file needs --generate")
			}
			var pw string
			var err error
			switch {
			case generate:
				if pw, err = backup.RandomString(20, passwordAlphabet); err != nil {
					return err
				}
			case pwFile != "":
				data, rerr := os.ReadFile(pwFile)
				if rerr != nil {
					return fmt.Errorf("read password file: %w", rerr)
				}
				if err := os.Remove(pwFile); err != nil {
					return fmt.Errorf("delete password file: %w", err)
				}
				pw, _, _ = strings.Cut(string(data), "\n")
				pw = strings.TrimRight(pw, "\r")
			case fromStdin:
				line, rerr := bufio.NewReader(a.Stdin).ReadString('\n')
				if rerr != nil && line == "" {
					return fmt.Errorf("read password from stdin: %w", rerr)
				}
				pw = strings.TrimRight(line, "\r\n")
			default:
				if pw, err = a.Prompt.Password("New password"); err != nil {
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
			if err := writeLogin(l.path, user, pw); err != nil {
				return err
			}
			switch {
			case generate && outFile != "":
				if err := writeSecretFile(outFile, pw); err != nil {
					return err
				}
			case generate:
				fmt.Fprintln(a.Stdout, pw)
			}
			a.Log.OKf("%s login updated for user %s.", l.label, user)
			return nil
		},
	}
	cmd.Flags().StringVar(&user, "user", "admin", "user name")
	cmd.Flags().BoolVar(&generate, "generate", false, "generate a random password and print it")
	cmd.Flags().BoolVar(&generate, "reset", false, "same as --generate")
	cmd.Flags().BoolVar(&fromStdin, "stdin", false, "read the password from standard input")
	cmd.Flags().StringVar(&outFile, "output-file", "", "with --generate, write the password to this new private file instead of standard output")
	cmd.Flags().StringVar(&pwFile, "password-file", "", "read the password from this private file and delete it")
	cmd.MarkFlagsMutuallyExclusive("generate", "stdin", "password-file")
	cmd.MarkFlagsMutuallyExclusive("reset", "stdin", "password-file")
	return cmd
}

func (a *App) adminCmd() *cobra.Command {
	cmd := &cobra.Command{
		Use:     "admin",
		GroupID: groupSetup,
		Short:   "Manage the /admin web interface login",
		Long: `The /admin page runs vttctl commands from a browser: status, downloads,
builds, upgrades, start/stop, backups, uploads and restores. It needs
WEB_ADMIN=true (the default) and its own login, separate from /backups.`,
	}
	cmd.AddCommand(a.passwordCmd(a.adminLogin, "Set or reset the login for the /admin web interface"), a.adminRestartCmd())
	return cmd
}

func (a *App) configCmd() *cobra.Command {
	cmd := withEnv(&cobra.Command{
		Use:     "config",
		GroupID: groupSetup,
		Short:   "Show the .env settings (config set KEY=VALUE changes them)",
		Args:    cobra.NoArgs,
		RunE: func(_ *cobra.Command, _ []string) error {
			values := a.Cfg.Values()
			for _, k := range config.Keys {
				fmt.Fprintf(a.Stdout, "%s=%s\n", k, values[k])
			}
			return nil
		},
	})
	set := withEnv(&cobra.Command{
		Use:   "set KEY=VALUE...",
		Short: "Change .env settings (validated; other lines and comments are kept)",
		Long: `Change one or more .env settings. Values are validated together before
anything is written. Run ` + "`vttctl restart`" + ` to apply them.`,
		Example: `  vttctl config set HOSTNAME=vtt DOMAIN=example.com PUBLIC_PROD_PORT=443 SSL_ENABLED=true`,
		Args:    cobra.MinimumNArgs(1),
		RunE: func(_ *cobra.Command, args []string) error {
			known := map[string]bool{}
			for _, k := range config.Keys {
				known[k] = true
			}
			cfg := a.Cfg
			changes := map[string]string{}
			for _, arg := range args {
				k, v, ok := strings.Cut(arg, "=")
				k = strings.ToUpper(strings.TrimSpace(k))
				if !ok || !known[k] {
					return fmt.Errorf("%q: expected KEY=VALUE with KEY one of %s", arg, strings.Join(config.Keys, ", "))
				}
				if strings.ContainsAny(v, "\n\r") {
					return fmt.Errorf("%s: value must be on one line", k)
				}
				if err := cfg.Set(k, v); err != nil {
					return err
				}
				changes[k] = strings.TrimSpace(v)
			}
			if err := cfg.Validate(); err != nil {
				return err
			}
			keys := make([]string, 0, len(changes))
			for k := range changes {
				keys = append(keys, k)
			}
			sort.Strings(keys)
			for _, k := range keys {
				if err := config.SetKey(a.Paths.Env(), k, changes[k]); err != nil {
					return err
				}
				a.Log.Infof("%s=%s", k, changes[k])
			}
			a.Log.OKf("Saved %s. Run `vttctl restart` to apply the changes.", a.Paths.Env())
			return nil
		},
	})
	cmd.AddCommand(set)
	return cmd
}
