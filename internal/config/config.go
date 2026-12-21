// Package config loads, validates and writes the vttctl .env file and
// resolves the paths of the vttctl home directory (~/.vttctl by default).
package config

import (
	"bufio"
	"bytes"
	"errors"
	"fmt"
	"io/fs"
	"net/netip"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"

	"github.com/joho/godotenv"
)

// ErrNotFound is returned by Load when the .env file does not exist.
var ErrNotFound = errors.New(".env file not found")

// Keys in the order they are written to .env.
var Keys = []string{
	"NGINX_PROD_PORT", "NGINX_DEV_PORT", "PUBLIC_PROD_PORT", "SSL_ENABLED",
	"HOSTNAME", "DOMAIN", "DEFAULT_VER", "TIMEZONE",
	"FOUNDRY_UID", "FOUNDRY_GID", "DEV_ENABLED", "WEB_ADMIN",
	"TRUSTED_PROXIES",
	"TRAEFIK", "TRAEFIK_NETWORK", "TRAEFIK_ENTRYPOINT", "TRAEFIK_CERTRESOLVER",
	"ACME_EMAIL", "ACME_CA_SERVER",
	"CLOUDFLARE_ONLY", "DEV_VER",
}

// Traefik modes (TRAEFIK in .env).
const (
	// TraefikExternal publishes FoundryVTT through a Traefik that is not
	// managed by vttctl, with Docker labels. It is the default and, with
	// the default network and entry point, matches vttctl before 1.0.
	TraefikExternal = "external"
	// TraefikManaged runs a Traefik for vttctl on ports 80 and 443, with
	// a Let's Encrypt certificate.
	TraefikManaged = "managed"
	// TraefikOff publishes FoundryVTT only on NGINX_PROD_PORT.
	TraefikOff = "off"
)

// DefaultACMEServer is Let's Encrypt's production directory.
const DefaultACMEServer = "https://acme-v02.api.letsencrypt.org/directory"

var versionRe = regexp.MustCompile(`^\d+\.\d+$`)

// Config is the content of .env.
type Config struct {
	NginxProdPort  int
	NginxDevPort   int
	PublicProdPort int
	SSLEnabled     bool
	Hostname       string
	Domain         string
	DefaultVer     string
	Timezone       string
	FoundryUID     int
	FoundryGID     int
	DevEnabled     bool
	// WebAdmin runs the agent behind the /admin web interface.
	WebAdmin bool
	// TrustedProxies lists reverse proxies (addresses or CIDRs, comma
	// separated) whose X-Forwarded-For identifies the client for the
	// failed-login lockout. Empty trusts no proxy.
	TrustedProxies string
	// Traefik is TraefikExternal, TraefikManaged or TraefikOff.
	Traefik string
	// TraefikNetwork is the Docker network an external Traefik reaches
	// nginx on.
	TraefikNetwork string
	// TraefikEntrypoint is the external Traefik's entry point for the
	// FoundryVTT router.
	TraefikEntrypoint string
	// TraefikCertResolver is the external Traefik's certificate resolver
	// for the router; empty uses Traefik's default certificate.
	TraefikCertResolver string
	// ACMEEmail is the optional contact address for Let's Encrypt
	// (managed Traefik).
	ACMEEmail string
	// ACMECAServer overrides the ACME directory URL (managed Traefik),
	// for example Let's Encrypt's staging server.
	ACMECAServer string
	// CloudflareOnly accepts connections only from Cloudflare's proxies
	// (and from loopback and private addresses), for a site whose DNS
	// record is proxied by Cloudflare. The list of Cloudflare addresses is
	// kept in ~/.vttctl/cloudflare/ips.txt (`vttctl cloudflare update`).
	CloudflareOnly bool
	// DevVer is the FoundryVTT version of the development instance; empty
	// runs DefaultVer.
	DevVer string
}

// DevVersion is the FoundryVTT version the development instance runs.
func (c Config) DevVersion() string {
	if c.DevVer != "" {
		return c.DevVer
	}
	return c.DefaultVer
}

// Defaults returns the configuration used for keys missing from .env.
func Defaults() Config {
	return Config{
		NginxProdPort:  30000,
		NginxDevPort:   9043,
		PublicProdPort: 30000,
		Hostname:       "vtt",
		Domain:         "localhost",
		Timezone:       "UTC",
		FoundryUID:     3000,
		FoundryGID:     3000,
		WebAdmin:       true,

		Traefik:           TraefikExternal,
		TraefikNetwork:    "frontend",
		TraefikEntrypoint: "web",
	}
}

// ACMEServer is ACME_CA_SERVER, or Let's Encrypt's production directory.
func (c Config) ACMEServer() string {
	if c.ACMECAServer != "" {
		return c.ACMECAServer
	}
	return DefaultACMEServer
}

// FQDN is the public host name: HOSTNAME.DOMAIN, or whichever is set.
// Unlike the old Bash script it never falls back to the machine host name.
func (c Config) FQDN() string {
	switch {
	case c.Hostname != "" && c.Domain != "":
		return c.Hostname + "." + c.Domain
	case c.Domain != "":
		return c.Domain
	case c.Hostname != "":
		return c.Hostname
	default:
		return "localhost"
	}
}

// WebProto is "https" when SSL is enabled, else "http".
func (c Config) WebProto() string {
	if c.SSLEnabled {
		return "https"
	}
	return "http"
}

// PublicURL is the URL players use to reach FoundryVTT.
func (c Config) PublicURL() string {
	u := c.WebProto() + "://" + c.FQDN()
	defaultPort := 80
	if c.SSLEnabled {
		defaultPort = 443
	}
	if c.PublicProdPort != defaultPort {
		u += ":" + strconv.Itoa(c.PublicProdPort)
	}
	return u
}

// Values returns the configuration as .env key/value pairs.
func (c Config) Values() map[string]string {
	return map[string]string{
		"NGINX_PROD_PORT":  strconv.Itoa(c.NginxProdPort),
		"NGINX_DEV_PORT":   strconv.Itoa(c.NginxDevPort),
		"PUBLIC_PROD_PORT": strconv.Itoa(c.PublicProdPort),
		"SSL_ENABLED":      strconv.FormatBool(c.SSLEnabled),
		"HOSTNAME":         c.Hostname,
		"DOMAIN":           c.Domain,
		"DEFAULT_VER":      c.DefaultVer,
		"TIMEZONE":         c.Timezone,
		"FOUNDRY_UID":      strconv.Itoa(c.FoundryUID),
		"FOUNDRY_GID":      strconv.Itoa(c.FoundryGID),
		"DEV_ENABLED":      strconv.FormatBool(c.DevEnabled),
		"WEB_ADMIN":        strconv.FormatBool(c.WebAdmin),
		"TRUSTED_PROXIES":  c.TrustedProxies,

		"TRAEFIK":              c.Traefik,
		"TRAEFIK_NETWORK":      c.TraefikNetwork,
		"TRAEFIK_ENTRYPOINT":   c.TraefikEntrypoint,
		"TRAEFIK_CERTRESOLVER": c.TraefikCertResolver,
		"ACME_EMAIL":           c.ACMEEmail,
		"ACME_CA_SERVER":       c.ACMECAServer,
		"CLOUDFLARE_ONLY":      strconv.FormatBool(c.CloudflareOnly),
		"DEV_VER":              c.DevVer,
	}
}

// Set assigns one key from its string form.
func (c *Config) Set(key, value string) error {
	value = strings.TrimSpace(value)
	if value == "" {
		return nil // keep the default
	}
	atoi := func(dst *int) error {
		n, err := strconv.Atoi(value)
		if err != nil {
			return fmt.Errorf("%s: %q is not a number", key, value)
		}
		*dst = n
		return nil
	}
	parseBool := func(dst *bool) error {
		b, err := strconv.ParseBool(strings.ToLower(value))
		if err != nil {
			return fmt.Errorf("%s: %q is not true or false", key, value)
		}
		*dst = b
		return nil
	}
	switch key {
	case "NGINX_PROD_PORT":
		return atoi(&c.NginxProdPort)
	case "NGINX_DEV_PORT":
		return atoi(&c.NginxDevPort)
	case "PUBLIC_PROD_PORT":
		return atoi(&c.PublicProdPort)
	case "SSL_ENABLED":
		return parseBool(&c.SSLEnabled)
	case "HOSTNAME":
		c.Hostname = value
	case "DOMAIN":
		c.Domain = value
	case "DEFAULT_VER":
		c.DefaultVer = value
	case "TIMEZONE":
		c.Timezone = value
	case "FOUNDRY_UID":
		return atoi(&c.FoundryUID)
	case "FOUNDRY_GID":
		return atoi(&c.FoundryGID)
	case "DEV_ENABLED":
		return parseBool(&c.DevEnabled)
	case "WEB_ADMIN":
		return parseBool(&c.WebAdmin)
	case "TRUSTED_PROXIES":
		c.TrustedProxies = value
	case "TRAEFIK":
		c.Traefik = strings.ToLower(value)
	case "TRAEFIK_NETWORK":
		c.TraefikNetwork = value
	case "TRAEFIK_ENTRYPOINT":
		c.TraefikEntrypoint = value
	case "TRAEFIK_CERTRESOLVER":
		c.TraefikCertResolver = value
	case "ACME_EMAIL":
		c.ACMEEmail = value
	case "ACME_CA_SERVER":
		c.ACMECAServer = value
	case "CLOUDFLARE_ONLY":
		return parseBool(&c.CloudflareOnly)
	case "DEV_VER":
		c.DevVer = value
	}
	return nil // unknown keys are ignored
}

// Validate checks value ranges and formats.
func (c Config) Validate() error {
	var errs []error
	for name, p := range map[string]int{
		"NGINX_PROD_PORT": c.NginxProdPort, "NGINX_DEV_PORT": c.NginxDevPort,
		"PUBLIC_PROD_PORT": c.PublicProdPort,
	} {
		if p < 1 || p > 65535 {
			errs = append(errs, fmt.Errorf("%s: %d is not a valid port", name, p))
		}
	}
	for name, id := range map[string]int{"FOUNDRY_UID": c.FoundryUID, "FOUNDRY_GID": c.FoundryGID} {
		if id < 1000 || id > 65535 {
			errs = append(errs, fmt.Errorf("%s: %d must be between 1000 and 65535", name, id))
		}
	}
	if c.DefaultVer != "" && !versionRe.MatchString(c.DefaultVer) {
		errs = append(errs, fmt.Errorf("DEFAULT_VER: %q must look like 13.346", c.DefaultVer))
	}
	if c.DevVer != "" && !versionRe.MatchString(c.DevVer) {
		errs = append(errs, fmt.Errorf("DEV_VER: %q must look like 13.346", c.DevVer))
	}
	if c.Hostname != "" && !validLabel(c.Hostname) {
		errs = append(errs, fmt.Errorf("HOSTNAME: %q may only contain letters, digits and '-'", c.Hostname))
	}
	if c.Domain != "" && !domainRe.MatchString(c.Domain) {
		errs = append(errs, fmt.Errorf("DOMAIN: %q may only contain letters, digits, '-', '_' and '.'", c.Domain))
	}
	if _, err := ParseTrustedProxies(c.TrustedProxies); err != nil {
		errs = append(errs, fmt.Errorf("TRUSTED_PROXIES: %w", err))
	}
	errs = append(errs, c.validateTraefik()...)
	return errors.Join(errs...)
}

var (
	domainRe  = regexp.MustCompile(`^[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)*\.?$`)
	networkRe = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$`)
	nameRe    = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`)
	emailRe   = regexp.MustCompile(`^[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$`)
	urlRe     = regexp.MustCompile(`^https?://[A-Za-z0-9.-]+(:[0-9]+)?(/[A-Za-z0-9._~/-]*)?$`)
)

func (c Config) validateTraefik() []error {
	var errs []error
	switch c.Traefik {
	case TraefikExternal, TraefikManaged, TraefikOff:
	default:
		errs = append(errs, fmt.Errorf("TRAEFIK: %q must be external, managed or off", c.Traefik))
	}
	if !networkRe.MatchString(c.TraefikNetwork) {
		errs = append(errs, fmt.Errorf("TRAEFIK_NETWORK: %q is not a Docker network name", c.TraefikNetwork))
	}
	if !nameRe.MatchString(c.TraefikEntrypoint) {
		errs = append(errs, fmt.Errorf("TRAEFIK_ENTRYPOINT: %q may only contain letters, digits, '-' and '_'", c.TraefikEntrypoint))
	}
	if c.TraefikCertResolver != "" && !nameRe.MatchString(c.TraefikCertResolver) {
		errs = append(errs, fmt.Errorf("TRAEFIK_CERTRESOLVER: %q may only contain letters, digits, '-' and '_'", c.TraefikCertResolver))
	}
	if c.ACMEEmail != "" && !emailRe.MatchString(c.ACMEEmail) {
		errs = append(errs, fmt.Errorf("ACME_EMAIL: %q is not an email address", c.ACMEEmail))
	}
	if c.ACMECAServer != "" && !urlRe.MatchString(c.ACMECAServer) {
		errs = append(errs, fmt.Errorf("ACME_CA_SERVER: %q is not an http(s) URL", c.ACMECAServer))
	}
	if c.CloudflareOnly && c.Traefik == TraefikExternal {
		errs = append(errs, errors.New("CLOUDFLARE_ONLY needs TRAEFIK=off or managed: with your own Traefik, restrict the source addresses there (ipAllowList)"))
	}
	if c.Traefik == TraefikManaged {
		if !c.SSLEnabled || c.PublicProdPort != 443 {
			errs = append(errs, errors.New("TRAEFIK=managed serves HTTPS on port 443: set SSL_ENABLED=true and PUBLIC_PROD_PORT=443"))
		}
		if f := c.FQDN(); !PublicName(f) {
			errs = append(errs, fmt.Errorf("TRAEFIK=managed needs a public DNS name for the Let's Encrypt certificate, not %q: set HOSTNAME and DOMAIN", f))
		}
		if c.NginxProdPort == 80 || c.NginxProdPort == 443 {
			errs = append(errs, fmt.Errorf("NGINX_PROD_PORT: %d is used by Traefik with TRAEFIK=managed", c.NginxProdPort))
		}
	}
	return errs
}

// PublicName reports whether name can have a public certificate: a DNS
// name with a dot that is not an IP address or a local-only name.
func PublicName(name string) bool {
	name = strings.TrimSuffix(strings.ToLower(name), ".")
	if _, err := netip.ParseAddr(name); err == nil || !strings.Contains(name, ".") {
		return false
	}
	for _, local := range []string{".localhost", ".local", ".internal", ".lan", ".home.arpa", ".test", ".invalid", ".example"} {
		if strings.HasSuffix(name, local) {
			return false
		}
	}
	return true
}

// ParseTrustedProxies parses a comma-separated list of IP addresses and
// CIDR prefixes. An empty string is an empty list.
func ParseTrustedProxies(s string) ([]netip.Prefix, error) {
	var out []netip.Prefix
	for _, f := range strings.Split(s, ",") {
		f = strings.TrimSpace(f)
		if f == "" {
			continue
		}
		if p, err := netip.ParsePrefix(f); err == nil {
			out = append(out, p.Masked())
			continue
		}
		a, err := netip.ParseAddr(f)
		if err != nil {
			return nil, fmt.Errorf("%q is not an IP address or CIDR", f)
		}
		out = append(out, netip.PrefixFrom(a.Unmap(), a.Unmap().BitLen()))
	}
	return out, nil
}

func validLabel(s string) bool {
	for _, r := range s {
		ok := r == '-' || r >= '0' && r <= '9' || r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z'
		if !ok {
			return false
		}
	}
	return true
}

// Load reads path. Missing keys keep their defaults. If the file does not
// exist it returns Defaults() and an error wrapping ErrNotFound.
func Load(path string) (Config, error) {
	c := Defaults()
	m, err := godotenv.Read(path)
	if err != nil {
		if errors.Is(err, fs.ErrNotExist) {
			return c, fmt.Errorf("%s: %w", path, ErrNotFound)
		}
		return c, fmt.Errorf("read %s: %w", path, err)
	}
	for _, k := range Keys {
		if err := c.Set(k, m[k]); err != nil {
			return c, fmt.Errorf("%s: %w", path, err)
		}
	}
	if err := c.Validate(); err != nil {
		return c, fmt.Errorf("%s: %w", path, err)
	}
	return c, nil
}

// Save writes the whole configuration to path.
func Save(path string, c Config, header string) error {
	var b bytes.Buffer
	if header != "" {
		for _, line := range strings.Split(strings.TrimRight(header, "\n"), "\n") {
			fmt.Fprintf(&b, "# %s\n", line)
		}
	}
	v := c.Values()
	for _, k := range Keys {
		fmt.Fprintf(&b, "%s=%s\n", k, v[k])
	}
	return WriteFileAtomic(path, b.Bytes(), 0o644)
}

// SetKey updates one key in an existing .env, keeping every other line
// (including comments) untouched. The key is appended if absent.
func SetKey(path, key, value string) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	var out bytes.Buffer
	found := false
	sc := bufio.NewScanner(bytes.NewReader(data))
	for sc.Scan() {
		line := sc.Text()
		trimmed := strings.TrimSpace(strings.TrimPrefix(strings.TrimSpace(line), "export "))
		if !found && strings.HasPrefix(trimmed, key+"=") {
			line = key + "=" + value
			found = true
		}
		out.WriteString(line + "\n")
	}
	if err := sc.Err(); err != nil {
		return err
	}
	if !found {
		out.WriteString(key + "=" + value + "\n")
	}
	info, err := os.Stat(path)
	if err != nil {
		return err
	}
	return WriteFileAtomic(path, out.Bytes(), info.Mode().Perm())
}

// WriteFileAtomic writes data to a temporary file in the same directory and
// renames it over path, so readers never see a partial file.
func WriteFileAtomic(path string, data []byte, perm fs.FileMode) error {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(dir, "."+filepath.Base(path)+".*.tmp")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name()) // no-op after a successful rename
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Chmod(perm); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Sync(); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	return os.Rename(tmp.Name(), path)
}
