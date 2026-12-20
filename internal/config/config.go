// Package config loads, validates and writes the vttctl .env file and
// resolves the paths of the vttctl home directory (~/.vttctl by default).
package config

import (
	"bufio"
	"bytes"
	"errors"
	"fmt"
	"io/fs"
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
}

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
	}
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
	if c.Hostname != "" && !validLabel(c.Hostname) {
		errs = append(errs, fmt.Errorf("HOSTNAME: %q may only contain letters, digits and '-'", c.Hostname))
	}
	return errors.Join(errs...)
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
