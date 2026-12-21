package cli

import (
	"context"
	"crypto/x509"
	"encoding/base64"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/prompt"
	"github.com/llozanos81/vttctl/internal/sysinfo"
	"github.com/llozanos81/vttctl/internal/traefik"
)

// Network probes, replaced in tests.
var (
	lookupHost = func(ctx context.Context, host string) ([]string, error) {
		return net.DefaultResolver.LookupHost(ctx, host)
	}
	portAnswers = func(port int) bool {
		c, err := net.DialTimeout("tcp", net.JoinHostPort("127.0.0.1", strconv.Itoa(port)), time.Second)
		if err != nil {
			return false
		}
		_ = c.Close()
		return true
	}
)

func (a *App) traefikCmd() *cobra.Command {
	cmd := withEnv(&cobra.Command{
		Use:     "traefik",
		GroupID: groupSetup,
		Short:   "Show how FoundryVTT is published through Traefik (HTTPS)",
		Long: `Show the TRAEFIK mode, the Traefik containers on this host and, for the
Traefik run by vttctl, its certificate.

TRAEFIK in .env selects how players reach FoundryVTT:

  external  through a Traefik you already run, with Docker labels on nginx
            (TRAEFIK_NETWORK, TRAEFIK_ENTRYPOINT, TRAEFIK_CERTRESOLVER)
  managed   through a Traefik run by vttctl on ports 80 and 443, with a
            Let's Encrypt certificate; HTTP redirects to HTTPS
  off       only on NGINX_PROD_PORT

` + "`vttctl traefik setup`" + ` chooses one for you.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error { return a.traefikStatus(cmd.Context()) },
	})
	cmd.AddCommand(a.traefikSetupCmd())
	return cmd
}

type traefikOpts struct {
	mode, network, entrypoint, resolver, email, hostname, domain string
	https, noRestart                                             bool
	httpsSet                                                     bool
	port                                                         int
	cloudflare, cloudflareSet                                    bool
}

// modeCloudflare is `traefik setup --mode cloudflare`: no Traefik
// (TRAEFIK=off), HTTPS terminated by Cloudflare, and CLOUDFLARE_ONLY.
const modeCloudflare = "cloudflare"

// cloudflarePorts are the HTTP ports Cloudflare proxies without an Origin
// Rule.
var cloudflarePorts = []int{80, 8080, 8880, 2052, 2082, 2086, 2095}

func (a *App) traefikSetupCmd() *cobra.Command {
	var o traefikOpts
	cmd := withEnv(&cobra.Command{
		Use:   "setup",
		Short: "Publish FoundryVTT over HTTPS through an existing or a new Traefik",
		Long: `Find the Traefik containers on this host and configure vttctl for them.

If one is running, vttctl publishes nginx through it with Docker labels
(TRAEFIK=external): it joins nginx to Traefik's network and uses its entry
point and certificate resolver. It also trusts that network in
TRUSTED_PROXIES so the login lockout sees the real client address.

If none is running, it offers to run one for vttctl (TRAEFIK=managed) on
ports 80 and 443: HTTP redirects to HTTPS, and the certificate comes from
Let's Encrypt. This needs a DNS name (HOSTNAME.DOMAIN) that points to this
server, and ports 80 and 443 reachable from the internet. nginx is then
published only on 127.0.0.1.

--mode cloudflare is for a DNS record proxied by Cloudflare: Cloudflare
serves HTTPS to players and connects to nginx over HTTP on NGINX_PROD_PORT
(--port; Cloudflare proxies 80, 8080, 8880, 2052, 2082, 2086 and 2095, or
any port with an Origin Rule). There is no Traefik, invitation links use
https://, and CLOUDFLARE_ONLY=true refuses connections that do not come
from Cloudflare (or from this server and private networks). With
--mode managed, --cloudflare does the same in front of vttctl's Traefik
(set Cloudflare's SSL mode to Full (strict)).

--mode off turns HTTPS off: players use http:// on NGINX_PROD_PORT.

Without a terminal, give --mode and --yes. FoundryVTT is restarted to apply
the change unless --no-restart.`,
		Example: `  vttctl traefik setup
  vttctl traefik setup --mode managed --hostname vtt --domain example.com --yes
  vttctl traefik setup --mode external --network proxy --entrypoint websecure --certresolver le --yes
  vttctl traefik setup --mode cloudflare --hostname vtt --domain example.com --port 80 --yes
  vttctl traefik setup --mode off --yes`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			o.httpsSet = cmd.Flags().Changed("https")
			o.cloudflareSet = cmd.Flags().Changed("cloudflare")
			return a.traefikSetup(cmd.Context(), o)
		},
	})
	f := cmd.Flags()
	f.StringVar(&o.mode, "mode", "", "external, managed, cloudflare or off (default: ask)")
	f.IntVar(&o.port, "port", 0, "cloudflare, off: host port nginx listens on (NGINX_PROD_PORT)")
	f.BoolVar(&o.cloudflare, "cloudflare", false, "managed: accept only connections from Cloudflare (CLOUDFLARE_ONLY)")
	f.StringVar(&o.network, "network", "", "external: Docker network shared with Traefik")
	f.StringVar(&o.entrypoint, "entrypoint", "", "external: Traefik entry point")
	f.StringVar(&o.resolver, "certresolver", "", "external: Traefik certificate resolver (\"none\" for Traefik's default certificate)")
	f.BoolVar(&o.https, "https", false, "external: the entry point serves HTTPS (default: when it listens on :443)")
	f.StringVar(&o.email, "email", "", "managed: contact email for Let's Encrypt (optional)")
	f.StringVar(&o.hostname, "hostname", "", "public host name (HOSTNAME)")
	f.StringVar(&o.domain, "domain", "", "public domain (DOMAIN)")
	f.BoolVar(&o.noRestart, "no-restart", false, "save the settings without restarting FoundryVTT")
	return cmd
}

// traefikSetup chooses a TRAEFIK mode, saves it and applies it.
func (a *App) traefikSetup(ctx context.Context, o traefikOpts) error {
	found, err := traefik.Detect(ctx, a.Runner, docker.ProdProject)
	if err != nil {
		return fmt.Errorf("%w (is Docker running?)", err)
	}
	cfg := a.Cfg
	if o.hostname != "" {
		cfg.Hostname = o.hostname
	}
	if o.domain != "" {
		cfg.Domain = o.domain
	}
	interactive := a.Prompt.Interactive && !a.yes
	var inst *traefik.Instance

	mode := strings.ToLower(o.mode)
	switch {
	case mode != "":
		if mode == config.TraefikExternal && o.network == "" {
			if len(found) != 1 {
				return fmt.Errorf("found %d Traefik containers: name the network with --network", len(found))
			}
			inst = &found[0]
		}
	case !interactive:
		return fmt.Errorf("give --mode external, managed, cloudflare or off (found %d Traefik containers)%s", len(found), describeAll(found))
	case len(found) > 0:
		a.Log.Infof("Traefik is running on this server:%s", describeAll(found))
		items := make([]string, 0, len(found)+1)
		for _, f := range found {
			items = append(items, "Publish FoundryVTT through "+f.Name)
		}
		items = append(items, "Do not use Traefik (players use port "+strconv.Itoa(cfg.NginxProdPort)+")")
		i, err := a.Prompt.Choose("How should players reach FoundryVTT?", items, "")
		if err != nil {
			return err
		}
		if i == len(found) {
			mode = config.TraefikOff
		} else {
			mode, inst = config.TraefikExternal, &found[i]
		}
	default:
		a.Log.Infof("No Traefik is running on this server.")
		ok, err := a.Prompt.Confirm("Set up Traefik for vttctl on ports 80 (HTTP, redirected to HTTPS) and 443 (HTTPS with a free Let's Encrypt certificate)?")
		if err != nil {
			return err
		}
		if !ok {
			a.Log.Infof("Nothing changed. Run `vttctl traefik setup` any time.")
			return nil
		}
		mode = config.TraefikManaged
	}

	if o.port != 0 {
		if mode != config.TraefikOff && mode != modeCloudflare {
			return errors.New("--port is only for --mode cloudflare or off")
		}
		cfg.NginxProdPort = o.port
	}
	if o.cloudflareSet && mode != config.TraefikManaged {
		return errors.New("--cloudflare is only for --mode managed; use --mode cloudflare without Traefik")
	}
	switch mode {
	case config.TraefikExternal:
		cfg.CloudflareOnly = false
		err = a.setupExternal(ctx, &cfg, inst, o, interactive)
	case config.TraefikManaged:
		if o.cloudflareSet {
			cfg.CloudflareOnly = o.cloudflare
		}
		err = a.setupManaged(ctx, &cfg, o, interactive)
	case modeCloudflare:
		err = a.setupCloudflare(&cfg, interactive)
	case config.TraefikOff:
		// Players use plain HTTP on nginx's port, unless --https says
		// another proxy in front serves HTTPS.
		wasHTTPS := cfg.Traefik == config.TraefikManaged || cfg.CloudflareOnly
		cfg.Traefik, cfg.CloudflareOnly = config.TraefikOff, false
		switch {
		case o.httpsSet && o.https:
			cfg.SSLEnabled, cfg.PublicProdPort = true, 443
		case o.httpsSet || wasHTTPS || o.port != 0:
			cfg.SSLEnabled, cfg.PublicProdPort = false, cfg.NginxProdPort
		}
	default:
		return fmt.Errorf("--mode %q must be external, managed, cloudflare or off", o.mode)
	}
	if err != nil {
		return err
	}
	if err := cfg.Validate(); err != nil {
		return err
	}
	return a.saveTraefik(ctx, cfg, o)
}

func describeAll(found []traefik.Instance) string {
	var b strings.Builder
	for _, f := range found {
		b.WriteString("\n  - " + f.Describe())
	}
	return b.String()
}

func (a *App) setupExternal(ctx context.Context, cfg *config.Config, inst *traefik.Instance, o traefikOpts, interactive bool) error {
	cfg.Traefik = config.TraefikExternal
	var err error
	if cfg.TraefikNetwork, err = a.chooseNetwork(inst, o, cfg.TraefikNetwork, interactive); err != nil {
		return err
	}
	if !a.Docker.NetworkExists(ctx, cfg.TraefikNetwork) {
		return fmt.Errorf("network %s does not exist", cfg.TraefikNetwork)
	}
	if inst != nil && !inst.DockerProvider {
		a.Log.Warnf("%s does not seem to read Docker labels: add --providers.docker=true to its arguments.", inst.Name)
	}

	ep, err := a.chooseEntrypoint(inst, o, cfg.TraefikEntrypoint, interactive)
	if err != nil {
		return err
	}
	cfg.TraefikEntrypoint = ep.Name
	https := ep.HTTPS()
	switch {
	case o.httpsSet:
		https = o.https
	case ep.Address == "" && interactive:
		if https, err = a.Prompt.Confirm("Does entry point " + ep.Name + " serve HTTPS?"); err != nil {
			return err
		}
	}
	cfg.SSLEnabled = https
	cfg.PublicProdPort = 80
	if https {
		cfg.PublicProdPort = 443
	}

	cfg.TraefikCertResolver = ""
	if https {
		if cfg.TraefikCertResolver, err = a.chooseResolver(inst, o, interactive); err != nil {
			return err
		}
	}
	if err := a.askPublicName(cfg, interactive, https && cfg.TraefikCertResolver != ""); err != nil {
		return err
	}

	// The login lockout must see clients, not Traefik.
	subnets, err := a.Docker.NetworkSubnets(ctx, cfg.TraefikNetwork)
	if err != nil {
		return fmt.Errorf("inspect network %s: %w", cfg.TraefikNetwork, err)
	}
	cfg.TrustedProxies = mergeList(cfg.TrustedProxies, subnets)
	return nil
}

// chooseNetwork picks the network shared by Traefik and nginx: the flag,
// Traefik's only network, or the user's choice; cur when nothing is known.
func (a *App) chooseNetwork(inst *traefik.Instance, o traefikOpts, cur string, interactive bool) (string, error) {
	switch {
	case o.network != "":
		return o.network, nil
	case inst == nil || len(inst.Networks) == 0:
		return cur, nil
	case len(inst.Networks) == 1:
		return inst.Networks[0], nil
	case interactive:
		i, err := a.Prompt.Choose("Network shared by Traefik and nginx:", inst.Networks, cur)
		if err != nil {
			return "", err
		}
		return inst.Networks[i], nil
	default:
		return "", fmt.Errorf("%s is on several networks (%s): choose one with --network", inst.Name, strings.Join(inst.Networks, ", "))
	}
}

// chooseEntrypoint picks Traefik's entry point for FoundryVTT: the flag,
// the user's choice, or the HTTPS one (the first if none is). A named
// entry point gets its address from Traefik when Traefik has it.
func (a *App) chooseEntrypoint(inst *traefik.Instance, o traefikOpts, cur string, interactive bool) (traefik.Entrypoint, error) {
	var eps []traefik.Entrypoint
	if inst != nil {
		eps = inst.Entrypoints
	}
	ep := traefik.Entrypoint{Name: o.entrypoint}
	if ep.Name == "" {
		switch {
		case len(eps) == 0 && interactive:
			name, err := a.Prompt.Ask("Traefik entry point for FoundryVTT", cur)
			if err != nil {
				return ep, err
			}
			ep.Name = name
		case len(eps) == 0:
			ep.Name = cur
		case interactive && len(eps) > 1:
			items := make([]string, len(eps))
			for i, e := range eps {
				items[i] = e.Name + " (" + e.Address + ")"
			}
			i, err := a.Prompt.Choose("Traefik entry point for FoundryVTT:", items, "")
			if err != nil {
				return ep, err
			}
			ep = eps[i]
		default:
			ep = eps[0]
			for _, e := range eps {
				if e.HTTPS() {
					ep = e
				}
			}
		}
	}
	for _, e := range eps {
		if e.Name == ep.Name {
			ep = e
		}
	}
	return ep, nil
}

// chooseResolver picks the certificate resolver for an HTTPS entry point;
// "" means Traefik's default or file certificates.
func (a *App) chooseResolver(inst *traefik.Instance, o traefikOpts, interactive bool) (string, error) {
	var resolvers []string
	if inst != nil {
		resolvers = inst.Resolvers
	}
	switch {
	case o.resolver == "none":
		return "", nil
	case o.resolver != "":
		return o.resolver, nil
	case len(resolvers) == 1 && !interactive:
		return resolvers[0], nil
	case len(resolvers) > 0 && interactive:
		items := append(slices.Clone(resolvers), "None (Traefik's default or file certificates)")
		i, err := a.Prompt.Choose("Certificate resolver:", items, "")
		if err != nil || i >= len(resolvers) {
			return "", err
		}
		return resolvers[i], nil
	case len(resolvers) > 1:
		return "", fmt.Errorf("%s has several certificate resolvers (%s): choose one with --certresolver", inst.Name, strings.Join(resolvers, ", "))
	}
	return "", nil
}

// setupCloudflare serves plain HTTP to Cloudflare, which serves HTTPS to
// players, and refuses every other source.
func (a *App) setupCloudflare(cfg *config.Config, interactive bool) error {
	cfg.Traefik, cfg.CloudflareOnly = config.TraefikOff, true
	cfg.SSLEnabled, cfg.PublicProdPort = true, 443
	if err := a.askPublicName(cfg, interactive, true); err != nil {
		return err
	}
	if !slices.Contains(cloudflarePorts, cfg.NginxProdPort) {
		a.Log.Warnf("Cloudflare proxies HTTP only to ports 80, 8080, 8880, 2052, 2082, 2086 and 2095: use --port 80, or add an Origin Rule in Cloudflare that sends %s to port %d.", cfg.FQDN(), cfg.NginxProdPort)
	}
	l, err := a.cloudflareList()
	if err != nil {
		return err
	}
	a.Log.Infof("In Cloudflare: proxy the DNS record of %s (orange cloud) and set SSL/TLS to Flexible. Allowed sources: %d Cloudflare ranges (%s list), this server and private networks.", cfg.FQDN(), len(l.Ranges), l.Source)
	return nil
}

func (a *App) setupManaged(ctx context.Context, cfg *config.Config, o traefikOpts, interactive bool) error {
	for _, port := range []int{80, 443} {
		name, err := a.Docker.PortPublisher(ctx, port)
		if err != nil {
			return err
		}
		own := strings.HasPrefix(name, docker.ProdProject+"-"+traefik.Service+"-")
		switch {
		case name != "" && !own:
			return fmt.Errorf("port %d is used by the container %s: stop it, or use it with `vttctl traefik setup --mode external`", port, name)
		case name == "" && localDocker() && portAnswers(port):
			return fmt.Errorf("another program on this server listens on port %d: stop it first", port)
		}
	}
	cfg.Traefik, cfg.SSLEnabled, cfg.PublicProdPort = config.TraefikManaged, true, 443
	if cfg.NginxProdPort == 80 || cfg.NginxProdPort == 443 {
		cfg.NginxProdPort = 30000
	}
	if err := a.askPublicName(cfg, interactive, true); err != nil {
		return err
	}
	switch {
	case o.email != "":
		cfg.ACMEEmail = o.email
	case interactive:
		email, err := a.Prompt.Ask("Contact email for Let's Encrypt (optional, '-' for none)", orDash(cfg.ACMEEmail))
		if err != nil {
			return err
		}
		cfg.ACMEEmail = strings.TrimPrefix(email, "-")
	}
	a.checkDNS(ctx, cfg.FQDN())
	return nil
}

// localDocker reports whether the Docker daemon runs on this machine, so
// its published ports are this machine's ports.
func localDocker() bool {
	h := os.Getenv("DOCKER_HOST")
	return h == "" || strings.HasPrefix(h, "unix://")
}

func orDash(s string) string {
	if s == "" {
		return "-"
	}
	return s
}

// askPublicName makes sure HOSTNAME.DOMAIN is a public DNS name when a
// certificate is requested for it.
func (a *App) askPublicName(cfg *config.Config, interactive, needPublic bool) error {
	if interactive {
		fmt.Fprintf(a.Stderr, "Players will use %s://%s\n", cfg.WebProto(), cfg.FQDN())
		for {
			ok, err := a.Prompt.Confirm("Is " + cfg.FQDN() + " the right public name?")
			if err != nil {
				return err
			}
			if ok && (!needPublic || config.PublicName(cfg.FQDN())) {
				return nil
			}
			if ok {
				fmt.Fprintf(a.Stderr, "A Let's Encrypt certificate needs a public DNS name, not %s.\n", cfg.FQDN())
			}
			if cfg.Hostname, err = a.Prompt.Ask("Host name (empty for none, e.g. vtt)", cfg.Hostname); err != nil {
				return err
			}
			if cfg.Domain, err = a.Prompt.Ask("Domain (e.g. example.com)", cfg.Domain); err != nil {
				return err
			}
		}
	}
	if needPublic && !config.PublicName(cfg.FQDN()) {
		return fmt.Errorf("%s is not a public DNS name: give --hostname and --domain", cfg.FQDN())
	}
	return nil
}

// checkDNS warns when the name does not resolve to this server's public
// address, because Let's Encrypt would then fail.
func (a *App) checkDNS(ctx context.Context, fqdn string) {
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	addrs, err := lookupHost(ctx, fqdn)
	if err != nil || len(addrs) == 0 {
		a.Log.Warnf("%s does not resolve yet: create a DNS A (and AAAA) record pointing to this server before players connect.", fqdn)
		return
	}
	if a.PublicIPURL == "" {
		return
	}
	ip := sysinfo.PublicIP(ctx, a.HTTP, a.PublicIPURL)
	if ip != "N/A" && !slices.Contains(addrs, ip) {
		a.Log.Warnf("%s resolves to %s, but this server's public address is %s: Let's Encrypt will fail until DNS points here.", fqdn, strings.Join(addrs, ", "), ip)
	}
}

// mergeList appends items missing from a comma-separated list.
func mergeList(list string, items []string) string {
	have := splitList(list)
	for _, it := range items {
		if !slices.Contains(have, it) {
			have = append(have, it)
		}
	}
	return strings.Join(have, ",")
}

// saveTraefik writes the changed keys, then restarts FoundryVTT to apply
// them if it is running.
func (a *App) saveTraefik(ctx context.Context, cfg config.Config, o traefikOpts) error {
	before, after := a.Cfg.Values(), cfg.Values()
	var keys []string
	for _, k := range config.Keys {
		if before[k] != after[k] || k == "TRAEFIK" && !envHasKey(a.Paths.Env(), k) {
			keys = append(keys, k)
		}
	}
	if len(keys) == 0 {
		a.Log.OKf("Nothing to change: TRAEFIK=%s is already set up.", cfg.Traefik)
		return nil
	}
	fmt.Fprintln(a.Stderr, "Changes to .env:")
	for _, k := range keys {
		fmt.Fprintf(a.Stderr, "  %s=%s\n", k, after[k])
	}
	ok, err := a.Prompt.Confirm("Save these settings?")
	if err != nil {
		if errors.Is(err, prompt.ErrNotInteractive) {
			return errors.New("add --yes to save the settings without a terminal")
		}
		return err
	}
	if !ok {
		a.Log.Warnf("Nothing saved.")
		return nil
	}
	for _, k := range keys {
		if err := config.SetKey(a.Paths.Env(), k, after[k]); err != nil {
			return err
		}
	}
	if err := a.reloadConfig(); err != nil {
		return err
	}
	a.Log.OKf("Saved %s.", a.Paths.Env())
	if cfg.Traefik == config.TraefikManaged {
		a.Log.Infof("Allow ports 80 and 443 in the server's firewall. The certificate is requested on the first HTTPS visit; `vttctl traefik` shows it.")
	}
	if cfg.CloudflareOnly {
		a.Log.Infof("Only Cloudflare, this server and private networks can connect now. Keep the address list current with `vttctl cloudflare update` (the vttctl service does it daily).")
	}

	running, _ := a.Docker.Container(ctx, docker.ProdProject, docker.WebService)
	switch {
	case running == "":
		a.Log.Infof("Run `vttctl start` to use it: %s", cfg.PublicURL())
		return nil
	case o.noRestart:
		a.Log.Infof("Run `vttctl restart` when no one is playing to apply it.")
		return nil
	}
	ok, err = a.Prompt.Confirm("Restart FoundryVTT now to apply it? Players are disconnected for a moment.")
	if err != nil && !errors.Is(err, prompt.ErrNotInteractive) {
		return err
	}
	if !ok {
		a.Log.Infof("Run `vttctl restart` when no one is playing to apply it.")
		return nil
	}
	if err := a.restart(ctx); err != nil {
		return err
	}
	a.Log.OKf("Players now use %s", a.Cfg.PublicURL())
	return nil
}

// envHasKey reports whether .env sets key explicitly.
func envHasKey(path, key string) bool {
	b, err := os.ReadFile(path)
	if err != nil {
		return false
	}
	for _, line := range strings.Split(string(b), "\n") {
		if strings.HasPrefix(strings.TrimSpace(line), key+"=") {
			return true
		}
	}
	return false
}

func (a *App) traefikStatus(ctx context.Context) error {
	w := a.Stdout
	c := a.Cfg
	switch {
	case c.Traefik == config.TraefikManaged:
		fmt.Fprintln(w, "Mode:        managed (Traefik run by vttctl on ports 80 and 443)")
	case c.Traefik == config.TraefikExternal:
		fmt.Fprintf(w, "Mode:        external (labels for a Traefik on network %s, entry point %s", c.TraefikNetwork, c.TraefikEntrypoint)
		if c.TraefikCertResolver != "" {
			fmt.Fprintf(w, ", certificate resolver %s", c.TraefikCertResolver)
		}
		fmt.Fprintln(w, ")")
	case c.CloudflareOnly:
		fmt.Fprintf(w, "Mode:        cloudflare (Cloudflare serves HTTPS and connects to nginx on port %d)\n", c.NginxProdPort)
	default:
		fmt.Fprintf(w, "Mode:        off (nginx on port %d only)\n", c.NginxProdPort)
	}
	if c.CloudflareOnly {
		l, err := a.cloudflareList()
		if err != nil {
			return err
		}
		fmt.Fprintf(w, "Sources:     only Cloudflare (%d ranges, %s list), this server and private networks\n", len(l.Ranges), l.Source)
	}
	fmt.Fprintf(w, "URL:         %s\n", c.PublicURL())

	found, err := traefik.Detect(ctx, a.Runner, docker.ProdProject)
	if err != nil {
		return err
	}
	if c.Traefik == config.TraefikManaged {
		id, _ := a.Docker.Container(ctx, docker.ProdProject, traefik.Service)
		state := "not running; run `vttctl start`"
		if id != "" {
			state = "running"
		}
		fmt.Fprintf(w, "Traefik:     %s\n", state)
		fmt.Fprintf(w, "Certificate: %s\n", certificateState(filepath.Join(a.Paths.TraefikACME(), "acme.json"), c.FQDN(), a.Now()))
		if len(found) > 0 {
			fmt.Fprintf(w, "Other Traefik containers:%s\n", describeAll(found))
		}
		return nil
	}
	if len(found) == 0 {
		fmt.Fprintln(w, "Traefik:     none running on this server")
		if c.Traefik == config.TraefikExternal {
			fmt.Fprintln(w, "             (the labels have no effect; `vttctl traefik setup` can run one)")
		}
		return nil
	}
	fmt.Fprintf(w, "Traefik:%s\n", describeAll(found))
	if c.Traefik == config.TraefikExternal {
		onNet := false
		for _, f := range found {
			onNet = onNet || slices.Contains(f.Networks, c.TraefikNetwork)
		}
		if !onNet {
			a.Log.Warnf("No Traefik is on network %s: run `vttctl traefik setup`.", c.TraefikNetwork)
		}
	}
	return nil
}

// certificateState reads Traefik's acme.json for the name's certificate.
func certificateState(path, fqdn string, now time.Time) string {
	raw, err := os.ReadFile(path)
	if errors.Is(err, os.ErrNotExist) || err == nil && len(raw) == 0 {
		return "not requested yet (it is requested on the first HTTPS visit)"
	}
	if err != nil {
		return "unknown: " + err.Error()
	}
	var store map[string]struct {
		Certificates []struct {
			Domain struct {
				Main string `json:"main"`
			} `json:"domain"`
			Certificate string `json:"certificate"`
		}
	}
	if err := json.Unmarshal(raw, &store); err != nil {
		return "unknown: " + err.Error()
	}
	var names []string
	for _, r := range store {
		for _, cert := range r.Certificates {
			if cert.Domain.Main != fqdn {
				names = append(names, cert.Domain.Main)
				continue
			}
			der, err := base64.StdEncoding.DecodeString(cert.Certificate)
			if err != nil {
				return "unreadable"
			}
			block, _ := pem.Decode(der)
			if block == nil {
				return "unreadable"
			}
			x, err := x509.ParseCertificate(block.Bytes)
			if err != nil {
				return "unreadable"
			}
			if now.After(x.NotAfter) {
				return "expired on " + x.NotAfter.UTC().Format("2006-01-02") + " (check `docker logs " + docker.ProdProject + "-traefik-1`)"
			}
			return fmt.Sprintf("valid until %s (Traefik renews it)", x.NotAfter.UTC().Format("2006-01-02"))
		}
	}
	sort.Strings(names)
	msg := "not issued yet for " + fqdn + ": check DNS, ports 80/443 and `docker logs " + docker.ProdProject + "-traefik-1`"
	if len(names) > 0 {
		msg += " (has: " + strings.Join(names, ", ") + ")"
	}
	return msg
}
