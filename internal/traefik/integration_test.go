//go:build integration

// `docker compose config` only parses files: it creates nothing.
//
//	go test -tags integration ./internal/traefik
package traefik

import (
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/assets"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
)

func TestComposeAcceptsOverride(t *testing.T) {
	if err := exec.Command("docker", "compose", "version").Run(); err != nil {
		t.Skipf("docker compose unavailable: %v", err)
	}
	base, err := fs.ReadFile(assets.Home(), "docker/docker-compose.yml")
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	baseFile := filepath.Join(dir, "docker-compose.yml")
	if err := os.WriteFile(baseFile, base, 0o644); err != nil {
		t.Fatal(err)
	}
	external := cfg(config.TraefikExternal)
	external.TraefikNetwork, external.TraefikEntrypoint, external.TraefikCertResolver = "src_default", "websecure", "le"
	external.SSLEnabled, external.PublicProdPort = true, 443
	for name, c := range map[string]config.Config{
		"external-default": cfg(config.TraefikExternal),
		"external-https":   external,
		"managed":          cfg(config.TraefikManaged),
		"off":              cfg(config.TraefikOff),
	} {
		t.Run(name, func(t *testing.T) {
			out, err := Override(c, nil)
			if err != nil {
				t.Fatal(err)
			}
			override := filepath.Join(dir, name+".yml")
			if err := os.WriteFile(override, out, 0o644); err != nil {
				t.Fatal(err)
			}
			cl := &docker.Client{Cfg: c, Paths: config.Paths{Home: dir}}
			cmd := exec.Command("docker", "compose", "-p", "vttctl-it-config", "-f", baseFile, "-f", override, "config")
			cmd.Env = append(os.Environ(), cl.ComposeEnv()...)
			got, err := cmd.CombinedOutput()
			if err != nil {
				t.Fatalf("compose config: %v\n%s\n%s", err, got, out)
			}
			s := string(got)
			switch name {
			case "managed":
				for _, want := range []string{"traefik:", "published: \"80\"", "published: \"443\"", "host_ip: 127.0.0.1", "TRUSTED_PROXY_HOSTS: traefik"} {
					if !strings.Contains(s, want) {
						t.Errorf("missing %q in\n%s", want, s)
					}
				}
			case "external-https":
				for _, want := range []string{"traefik.http.routers.vttctl.tls.certresolver: le", "name: src_default"} {
					if !strings.Contains(s, want) {
						t.Errorf("missing %q in\n%s", want, s)
					}
				}
			case "off":
				if strings.Contains(s, "traefik.enable") {
					t.Errorf("labels with TRAEFIK=off:\n%s", s)
				}
			}
		})
	}
}
