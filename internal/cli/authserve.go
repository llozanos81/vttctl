package cli

import (
	"context"
	"errors"
	"fmt"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/auth"
	"github.com/llozanos81/vttctl/internal/config"
)

func (a *App) serveAuthCmd() *cobra.Command {
	var listen, dir, trusted, trustedHosts string
	cmd := &cobra.Command{
		Use:     "serve-auth",
		GroupID: groupSetup,
		Short:   "Check /admin and /backups logins for nginx (Compose starts it)",
		Long: `Check the /admin and /backups logins for nginx. Compose runs this as the
"auth" service; you do not normally run it by hand. It has no Docker access
and only reads the htpasswd files.

nginx asks it about every request to /admin and /backups. After 5
consecutive failed logins from one address, that address is locked out for
1 minute; each further failure doubles the lockout, up to 1 hour. While
locked out, every login from that address is refused, even a correct one,
and nginx answers 429 with Retry-After. A successful login, or 24 hours
without failures, clears the count. ` + "`vttctl restart`" + ` clears all lockouts.

Behind a reverse proxy, every client seems to come from the proxy. List
the proxy's addresses in TRUSTED_PROXIES so the real client address in
X-Forwarded-For is used instead. With TRAEFIK=managed, vttctl also trusts
its own Traefik by name (--trusted-proxy-hosts).`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			proxies, err := config.ParseTrustedProxies(trusted)
			if err != nil {
				return err
			}
			if dir == "" {
				dir = filepath.Dir(a.Paths.Htpasswd())
			}
			logger := log.New(a.Stderr, "", log.LstdFlags|log.LUTC)
			srv := &auth.Server{
				Realms: map[string]auth.Realm{
					"admin":   {Name: "VTTctl admin", File: filepath.Join(dir, filepath.Base(a.Paths.AdminHtpasswd()))},
					"backups": {Name: "VTTctl backups", File: filepath.Join(dir, filepath.Base(a.Paths.Htpasswd()))},
				},
				Policy:         auth.DefaultPolicy(),
				TrustedProxies: proxies,
				TrustedHosts:   splitList(trustedHosts),
				Logf:           logger.Printf,
			}
			return a.serveAuth(cmd.Context(), listen, srv)
		},
	}
	cmd.Flags().StringVar(&listen, "listen", ":8081", "address to listen on")
	cmd.Flags().StringVar(&dir, "dir", "", "directory with admin.htpasswd and backups.htpasswd (default <home>/docker/nginx/auth)")
	cmd.Flags().StringVar(&trusted, "trusted-proxies", os.Getenv("TRUSTED_PROXIES"), "comma-separated reverse proxy addresses or CIDRs whose X-Forwarded-For is trusted")
	cmd.Flags().StringVar(&trustedHosts, "trusted-proxy-hosts", os.Getenv("TRUSTED_PROXY_HOSTS"), "comma-separated DNS names of trusted reverse proxies, resolved every 30 seconds")
	return cmd
}

// splitList splits a comma-separated list, dropping empty items.
func splitList(s string) []string {
	var out []string
	for _, f := range strings.Split(s, ",") {
		if f = strings.TrimSpace(f); f != "" {
			out = append(out, f)
		}
	}
	return out
}

func (a *App) serveAuth(ctx context.Context, listen string, srv *auth.Server) error {
	hs := &http.Server{
		Addr:              listen,
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       10 * time.Second,
		WriteTimeout:      10 * time.Second,
		IdleTimeout:       2 * time.Minute,
		MaxHeaderBytes:    32 << 10,
	}
	errc := make(chan error, 1)
	go func() { errc <- hs.ListenAndServe() }()
	a.Log.Infof("Login checker listening on %s (%d trusted proxies, %d trusted proxy names).", listen, len(srv.TrustedProxies), len(srv.TrustedHosts))
	select {
	case err := <-errc:
		return fmt.Errorf("serve-auth: %w", err)
	case <-ctx.Done():
	}
	shutdown, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
	defer cancel()
	if err := hs.Shutdown(shutdown); err != nil && !errors.Is(err, http.ErrServerClosed) {
		return err
	}
	return nil
}
