package cli

import (
	"context"
	"errors"
	"fmt"
	"net/netip"
	"os"
	"slices"
	"strings"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/cloudflare"
	"github.com/llozanos81/vttctl/internal/config"
)

func (a *App) cloudflareCmd() *cobra.Command {
	cmd := withEnv(&cobra.Command{
		Use:     "cloudflare",
		GroupID: groupSetup,
		Short:   "Show the Cloudflare address list used by CLOUDFLARE_ONLY",
		Long: `Show whether CLOUDFLARE_ONLY is on and the Cloudflare addresses it allows.

With a DNS record proxied by Cloudflare, Cloudflare serves HTTPS to the
players and connects to this server. CLOUDFLARE_ONLY=true (set it with
` + "`vttctl traefik setup --mode cloudflare`" + `) refuses every connection that
does not come from Cloudflare, this server or a private network, so nobody
can bypass Cloudflare's protection by connecting to the server directly.

The list lives in ~/.vttctl/cloudflare/ips.txt. Until it is saved, vttctl
uses the list it was released with.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.cloudflareStatus() },
	})
	var ifEnabled bool
	update := &cobra.Command{
		Use:   "update",
		Short: "Download Cloudflare's current address list and apply it",
		Long: `Download Cloudflare's address list from ` + cloudflare.APIURL + `,
check it, save it and, if FoundryVTT is running with CLOUDFLARE_ONLY, apply
it (nginx and the login service are recreated; FoundryVTT keeps running).
The vttctl service runs it every day (` + "`vttctl service install`" + `).`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if ifEnabled && !a.Cfg.CloudflareOnly {
				a.Log.Debugf("CLOUDFLARE_ONLY is off: nothing to update.")
				return nil
			}
			ranges, err := cloudflare.Fetch(cmd.Context(), a.HTTP, a.cloudflareURL())
			if err != nil {
				return err
			}
			return a.saveCloudflare(cmd.Context(), ranges, "cloudflare")
		},
	}
	update.Flags().BoolVar(&ifEnabled, "if-enabled", false, "do nothing unless CLOUDFLARE_ONLY=true (for timers)")
	set := &cobra.Command{
		Use:   "set CIDR...",
		Short: "Replace the address list with your own CIDR ranges and apply it",
		Long: `Replace the allowed addresses with the given CIDR ranges (IPv4 at least
/8, IPv6 at least /16) and apply them. Loopback and private networks are
always allowed. ` + "`vttctl cloudflare update`" + ` replaces the list with
Cloudflare's again.`,
		Example: "  vttctl cloudflare set 173.245.48.0/20 103.21.244.0/22 2400:cb00::/32",
		Args:    cobra.MinimumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			ranges, err := cloudflare.Parse(strings.Join(args, "\n"))
			if err != nil {
				return err
			}
			return a.saveCloudflare(cmd.Context(), ranges, "custom")
		},
	}
	reset := &cobra.Command{
		Use:   "reset",
		Short: "Go back to the address list built into vttctl and apply it",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if err := os.Remove(a.Paths.CloudflareIPs()); err != nil && !errors.Is(err, os.ErrNotExist) {
				return err
			}
			a.Log.OKf("Using the address list built into vttctl %s.", a.Version)
			return a.applyCloudflare(cmd.Context())
		},
	}
	for _, c := range []*cobra.Command{update, set, reset} {
		withEnv(c)
	}
	cmd.AddCommand(update, set, reset)
	return cmd
}

func (a *App) cloudflareURL() string {
	if a.CloudflareURL != "" {
		return a.CloudflareURL
	}
	return cloudflare.APIURL
}

func (a *App) cloudflareStatus() error {
	l, err := a.cloudflareList()
	if err != nil {
		return err
	}
	w := a.Stdout
	state := "off (every address may connect)"
	switch {
	case a.Cfg.CloudflareOnly && a.Cfg.Traefik == config.TraefikManaged:
		state = "on, checked by vttctl's Traefik"
	case a.Cfg.CloudflareOnly:
		state = "on, checked by nginx"
	}
	fmt.Fprintf(w, "CLOUDFLARE_ONLY: %s\n", state)
	fmt.Fprintf(w, "List:            %s", l.Source)
	if !l.Updated.IsZero() {
		fmt.Fprintf(w, ", saved %s", l.Updated.Local().Format("2006-01-02 15:04"))
	}
	fmt.Fprintf(w, " (%d ranges)\n", len(l.Ranges))
	for _, r := range l.Strings() {
		fmt.Fprintf(w, "  %s\n", r)
	}
	fmt.Fprintf(w, "Always allowed:  %s\n", strings.Join(cloudflare.Local, " "))
	return nil
}

// saveCloudflare saves a new list if it differs from the current one and
// applies it.
func (a *App) saveCloudflare(ctx context.Context, ranges []netip.Prefix, source string) error {
	cur, err := cloudflare.Load(a.Paths.CloudflareIPs())
	if err == nil && cur.Source == source && slices.Equal(cur.Ranges, ranges) {
		a.Log.OKf("The address list is already up to date (%d ranges).", len(ranges))
		return nil
	}
	if err := config.WriteFileAtomic(a.Paths.CloudflareIPs(), cloudflare.Format(ranges, source, a.Now()), 0o644); err != nil {
		return err
	}
	a.Log.OKf("Saved %d address ranges (%s) to %s.", len(ranges), source, a.Paths.CloudflareIPs())
	return a.applyCloudflare(ctx)
}

// applyCloudflare rewrites the rules and recreates the running services
// that use them.
func (a *App) applyCloudflare(ctx context.Context) error {
	if !a.Cfg.CloudflareOnly {
		a.Log.Infof("CLOUDFLARE_ONLY is off: the list is used once you turn it on (`vttctl traefik setup --mode cloudflare`).")
		return nil
	}
	if err := a.reloadConfig(); err != nil {
		return err
	}
	if err := a.ensureRuntime(ctx); err != nil {
		return err
	}
	if _, err := a.applyServices(ctx); err != nil {
		return err
	}
	a.Log.OKf("The address list is in use.")
	return nil
}
