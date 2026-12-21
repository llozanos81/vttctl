package config

import (
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func write(t *testing.T, content string) string {
	t.Helper()
	p := filepath.Join(t.TempDir(), ".env")
	if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	return p
}

func TestLoadToleratesCommentsQuotesAndExport(t *testing.T) {
	// Comment lines made the old `export $(cat .env | xargs)` abort.
	p := write(t, `# Remove all comments for .env
NGINX_PROD_PORT=8043   # inline comment
export DOMAIN="example.com"
HOSTNAME='vtt'
SSL_ENABLED=TRUE
UNKNOWN_KEY=ignored
`)
	c, err := Load(p)
	if err != nil {
		t.Fatal(err)
	}
	if c.NginxProdPort != 8043 || c.Domain != "example.com" || c.Hostname != "vtt" || !c.SSLEnabled {
		t.Fatalf("unexpected config: %+v", c)
	}
	if c.FQDN() != "vtt.example.com" || c.WebProto() != "https" {
		t.Errorf("FQDN=%s proto=%s", c.FQDN(), c.WebProto())
	}
	if c.FoundryUID != 3000 || c.PublicProdPort != 30000 {
		t.Errorf("defaults not applied: %+v", c)
	}
}

func TestFQDNNeverUsesMachineHostname(t *testing.T) {
	t.Setenv("HOSTNAME", "machine-name")
	c, err := Load(write(t, "HOSTNAME=\nDOMAIN=example.com\n"))
	if err != nil {
		t.Fatal(err)
	}
	// Empty HOSTNAME keeps the default, never the process environment.
	if strings.Contains(c.FQDN(), "machine-name") {
		t.Fatalf("FQDN %q leaked the machine host name", c.FQDN())
	}
	c.Hostname = ""
	if c.FQDN() != "example.com" {
		t.Errorf("FQDN=%s", c.FQDN())
	}
}

func TestLoadErrors(t *testing.T) {
	if _, err := Load(filepath.Join(t.TempDir(), ".env")); !errors.Is(err, ErrNotFound) {
		t.Errorf("missing file: %v", err)
	}
	for _, bad := range []string{
		"NGINX_PROD_PORT=abc\n", "NGINX_PROD_PORT=70000\n", "FOUNDRY_UID=0\n",
		"DEFAULT_VER=13\n", "SSL_ENABLED=maybe\n", "HOSTNAME=bad_name\n",
	} {
		if _, err := Load(write(t, bad)); err == nil {
			t.Errorf("%q: expected an error", bad)
		}
	}
}

func TestSaveLoadRoundTrip(t *testing.T) {
	p := filepath.Join(t.TempDir(), "sub", ".env")
	c := Defaults()
	c.DefaultVer, c.DevEnabled, c.Timezone = "13.346", true, "America/Mexico_City"
	if err := Save(p, c, "generated\nby test"); err != nil {
		t.Fatal(err)
	}
	got, err := Load(p)
	if err != nil {
		t.Fatal(err)
	}
	if got != c {
		t.Errorf("round trip: got %+v want %+v", got, c)
	}
	data, _ := os.ReadFile(p)
	if !strings.HasPrefix(string(data), "# generated\n# by test\n") {
		t.Errorf("header: %q", data)
	}
}

func TestSetKeyKeepsOtherLines(t *testing.T) {
	p := write(t, "# my notes\nDEFAULT_VER=11.315\nDOMAIN=x.org\n")
	if err := SetKey(p, "DEFAULT_VER", "13.346"); err != nil {
		t.Fatal(err)
	}
	if err := SetKey(p, "TIMEZONE", "UTC"); err != nil {
		t.Fatal(err)
	}
	data, _ := os.ReadFile(p)
	want := "# my notes\nDEFAULT_VER=13.346\nDOMAIN=x.org\nTIMEZONE=UTC\n"
	if string(data) != want {
		t.Errorf("got %q want %q", data, want)
	}
}

func TestPublicURL(t *testing.T) {
	c := Defaults()
	c.Hostname, c.Domain = "vtt", "example.com"
	cases := []struct {
		port int
		ssl  bool
		want string
	}{
		{80, false, "http://vtt.example.com"},
		{443, true, "https://vtt.example.com"},
		{30000, false, "http://vtt.example.com:30000"},
		{80, true, "https://vtt.example.com:80"},
	}
	for _, tc := range cases {
		c.PublicProdPort, c.SSLEnabled = tc.port, tc.ssl
		if got := c.PublicURL(); got != tc.want {
			t.Errorf("%d/%v: %s", tc.port, tc.ssl, got)
		}
	}
}

func TestResolveHome(t *testing.T) {
	t.Setenv("VTTCTL_HOME", "")
	t.Setenv("HOME", "/home/alice")
	if h, _ := ResolveHome(""); h != "/home/alice/.vttctl" {
		t.Errorf("default home %s", h)
	}
	t.Setenv("VTTCTL_HOME", "/srv/vtt")
	if h, _ := ResolveHome(""); h != "/srv/vtt" {
		t.Errorf("env home %s", h)
	}
	if h, _ := ResolveHome("/opt/x"); h != "/opt/x" {
		t.Errorf("flag home %s", h)
	}
}

func TestTrustedProxies(t *testing.T) {
	got, err := ParseTrustedProxies(" 172.16.0.0/12, 10.0.0.7 ,fd00::/8,")
	if err != nil {
		t.Fatal(err)
	}
	want := []string{"172.16.0.0/12", "10.0.0.7/32", "fd00::/8"}
	if len(got) != len(want) {
		t.Fatalf("got %v", got)
	}
	for i := range want {
		if got[i].String() != want[i] {
			t.Errorf("%d: %s, want %s", i, got[i], want[i])
		}
	}
	if p, err := ParseTrustedProxies(""); err != nil || len(p) != 0 {
		t.Errorf("empty: %v %v", p, err)
	}
	c := Defaults()
	if err := c.Set("TRUSTED_PROXIES", "traefik"); err != nil {
		t.Fatal(err)
	}
	if err := c.Validate(); err == nil || !strings.Contains(err.Error(), "TRUSTED_PROXIES") {
		t.Errorf("bad value accepted: %v", err)
	}
}

func TestTraefikValidation(t *testing.T) {
	c := Defaults()
	if c.Traefik != TraefikExternal || c.TraefikNetwork != "frontend" || c.TraefikEntrypoint != "web" {
		t.Fatalf("defaults %+v must match the labels of vttctl before 1.0", c)
	}
	c.Traefik = TraefikManaged
	err := c.Validate()
	if err == nil || !strings.Contains(err.Error(), "SSL_ENABLED=true and PUBLIC_PROD_PORT=443") || !strings.Contains(err.Error(), "public DNS name") {
		t.Fatalf("managed with defaults: %v", err)
	}
	c.SSLEnabled, c.PublicProdPort, c.Domain = true, 443, "example.com"
	if err := c.Validate(); err != nil {
		t.Fatal(err)
	}
	c.NginxProdPort = 443
	if c.Validate() == nil {
		t.Error("NGINX_PROD_PORT 443 accepted with managed Traefik")
	}
	for _, bad := range []string{"TRAEFIK=on", "DOMAIN=a`b", "TRAEFIK_NETWORK=a/b", "TRAEFIK_ENTRYPOINT=a.b", "ACME_EMAIL=x", "ACME_CA_SERVER=ftp://x"} {
		d := Defaults()
		k, v, _ := strings.Cut(bad, "=")
		_ = d.Set(k, v)
		if d.Validate() == nil {
			t.Errorf("%s accepted", bad)
		}
	}
	if d := Defaults(); d.ACMEServer() != DefaultACMEServer {
		t.Error(d.ACMEServer())
	}
}

func TestPublicName(t *testing.T) {
	for name, want := range map[string]bool{
		"vtt.example.com": true, "example.org.": true, "localhost": false, "vtt.localhost": false,
		"vtt": false, "192.0.2.1": false, "vtt.lan": false, "vtt.home.arpa": false, "vtt.test": false,
	} {
		if got := PublicName(name); got != want {
			t.Errorf("PublicName(%q) = %v", name, got)
		}
	}
}

func TestEveryKeyHasHelp(t *testing.T) {
	for _, k := range Keys {
		h, ok := Help[k]
		if !ok || h.Group == "" || h.Help == "" || h.Type == "" {
			t.Errorf("%s: missing help %+v", k, h)
		}
	}
	if len(Help) != len(Keys) {
		t.Errorf("Help has %d keys, Keys %d", len(Help), len(Keys))
	}
}
