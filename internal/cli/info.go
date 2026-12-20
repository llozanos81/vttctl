package cli

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"runtime"
	"strings"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"

	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/sysinfo"
)

func (a *App) infoCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "info",
		GroupID: "info",
		Short:   "Show whether FoundryVTT is running and which world is active",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			st := a.fetchStatus(cmd.Context())
			if !st.Up() {
				return errors.New("FoundryVTT is not running")
			}
			if !st.Active {
				a.Log.OKf("FoundryVTT %s is running; no world is active.", st.VersionString())
				return nil
			}
			a.Log.OKf("FoundryVTT %s is running.", st.VersionString())
			a.Log.Infof(" System: %s", st.SystemString())
			a.Log.Infof(" World: %s", strings.ReplaceAll(st.WorldString(), "-", " "))
			return nil
		},
	})
}

func (a *App) statusCmd() *cobra.Command {
	var asJSON bool
	cmd := withEnv(&cobra.Command{
		Use:     "status",
		GroupID: "info",
		Short:   "Show host information (--json: FoundryVTT status as JSON)",
		Long: `Without flags, print host information: OS support, CPU, memory, network,
Docker. With --json, print FoundryVTT's status in vttctl's stable schema:
running, http, active, version, world, system, systemVersion, timestamp.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			ctx := cmd.Context()
			if asJSON {
				b, err := json.Marshal(a.fetchStatus(ctx))
				if err != nil {
					return err
				}
				fmt.Fprintln(a.Stdout, string(b))
				return nil
			}
			info := sysinfo.Collect(ctx, a.HTTP, a.PublicIPURL)
			w := a.Stdout
			fmt.Fprintf(w, "vttctl:      %s (home %s)\n", a.Version, a.Paths.Home)
			fmt.Fprintf(w, "OS:          %s %s [%s]\n", info.OS.Name, info.OS.VersionID, info.Support)
			fmt.Fprintf(w, "Arch:        %s\n", info.Arch)
			fmt.Fprintf(w, "CPU cores:   %d\n", info.CPUs)
			fmt.Fprintf(w, "RAM:         %s\n", info.RAM)
			fmt.Fprintf(w, "Interface:   %s\n", orNA(info.Iface))
			fmt.Fprintf(w, "Local IP:    %s\n", orNA(info.LocalIP))
			fmt.Fprintf(w, "Public IP:   %s\n", info.PublicIP)
			dv, err := a.Docker.ServerVersion(ctx)
			if err != nil {
				dv = "unreachable"
			}
			cv, err := a.Docker.ComposeVersion(ctx)
			if err != nil {
				cv = "missing"
			}
			fmt.Fprintf(w, "Docker:      %s (Compose %s)\n", dv, cv)
			fmt.Fprintf(w, "Default ver: %s\n", orNA(a.Cfg.DefaultVer))
			fmt.Fprintf(w, "URL:         %s\n", a.Cfg.PublicURL())
			return nil
		},
	})
	cmd.Flags().BoolVar(&asJSON, "json", false, "print FoundryVTT status as JSON")
	return cmd
}

func orNA(s string) string {
	if s == "" {
		return "N/A"
	}
	return s
}

// diagnosticsPaths are where FoundryVTT versions keep diagnostics.json.
var diagnosticsPaths = []string{
	docker.ContainerHome + "/userdata/Logs/diagnostics.json",
	docker.ContainerHome + "/userdata/diagnostics.json",
	docker.ContainerHome + "/userdata/diagnostics/diagnostics.json",
	docker.ContainerHome + "/diagnostics.json",
}

func (a *App) diagCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "diag",
		GroupID: "info",
		Short:   "Print FoundryVTT's diagnostics.json from the container",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			ctx := cmd.Context()
			id, err := a.appContainer(ctx, docker.ProdProject)
			if err != nil {
				return err
			}
			for _, p := range diagnosticsPaths {
				out, err := a.Docker.ExecOutput(ctx, id, "cat", p)
				if err != nil {
					continue
				}
				return a.printJSON(out)
			}
			out, err := a.Docker.ExecOutput(ctx, id, "wget", "-qO-", "http://localhost:30000/diagnostics.json")
			if err == nil && len(bytes.TrimSpace(out)) > 0 {
				return a.printJSON(out)
			}
			return errors.New("diagnostics.json not found in the container")
		},
	})
}

func (a *App) printJSON(raw []byte) error {
	var buf bytes.Buffer
	if err := json.Indent(&buf, bytes.TrimSpace(raw), "", "  "); err != nil {
		_, werr := a.Stdout.Write(raw)
		return werr
	}
	buf.WriteByte('\n')
	_, err := buf.WriteTo(a.Stdout)
	return err
}

func (a *App) webCmd() *cobra.Command {
	return withEnv(&cobra.Command{
		Use:     "web",
		GroupID: "info",
		Short:   "Show nginx connection statistics",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			ctx := cmd.Context()
			id, err := a.Docker.Container(ctx, docker.ProdProject, docker.WebService)
			if err != nil {
				return err
			}
			if id == "" {
				return errors.New("the nginx container is not running; run `vttctl start`")
			}
			out, err := a.Docker.ExecOutput(ctx, id, "curl", "-s", "http://localhost/basic_status")
			if err != nil {
				return err
			}
			_, err = a.Stdout.Write(out)
			return err
		},
	})
}

func (a *App) versionCmd() *cobra.Command {
	return &cobra.Command{
		Use:     "version",
		GroupID: "info",
		Short:   "Print the vttctl version",
		Args:    cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			fmt.Fprintf(a.Stdout, "vttctl %s (%s/%s, %s)\n", a.Version, runtime.GOOS, runtime.GOARCH, runtime.Version())
			return nil
		},
	}
}

// docsCmd writes docs/commands.md from the command tree.
func (a *App) docsCmd() *cobra.Command {
	return &cobra.Command{
		Use:    "docs",
		Short:  "Print the command reference as Markdown",
		Hidden: true,
		Args:   cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			var b strings.Builder
			b.WriteString("# vttctl command reference\n\n")
			b.WriteString("Generated by `vttctl docs`; do not edit by hand.\n\n")
			b.WriteString("Global flags:\n\n```\n" + cmd.Root().PersistentFlags().FlagUsages() + "```\n")
			var walk func(c *cobra.Command)
			walk = func(c *cobra.Command) {
				for _, sub := range c.Commands() {
					if sub.Hidden || !sub.IsAvailableCommand() || sub.Name() == "help" || sub.Name() == "completion" {
						continue
					}
					fmt.Fprintf(&b, "\n## %s\n\n%s\n\n", sub.CommandPath(), sub.Short)
					if sub.Long != "" {
						b.WriteString(sub.Long + "\n\n")
					}
					fmt.Fprintf(&b, "```\n%s\n```\n", sub.UseLine())
					if sub.HasAvailableLocalFlags() {
						local := pflag.NewFlagSet("", pflag.ContinueOnError)
						sub.LocalNonPersistentFlags().VisitAll(func(f *pflag.Flag) { local.AddFlag(f) })
						b.WriteString("\nFlags:\n\n```\n" + local.FlagUsages() + "```\n")
					}
					if sub.Example != "" {
						b.WriteString("\nExamples:\n\n```\n" + sub.Example + "\n```\n")
					}
					walk(sub)
				}
			}
			walk(cmd.Root())
			_, err := fmt.Fprint(a.Stdout, b.String())
			return err
		},
	}
}
