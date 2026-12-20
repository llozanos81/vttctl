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
