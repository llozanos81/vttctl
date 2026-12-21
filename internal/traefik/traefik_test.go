package traefik

import (
	"context"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/internal/cloudflare"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/execx"
)

func cfg(mode string) config.Config {
	c := config.Defaults()
	c.Traefik, c.Hostname, c.Domain = mode, "vtt", "example.com"
	if mode == config.TraefikManaged {
		c.SSLEnabled, c.PublicProdPort = true, 443
	}
	return c
}

func TestOverrideExternalDefaultsMatchOldLabels(t *testing.T) {
	out, err := Override(cfg(config.TraefikExternal), nil)
	if err != nil {
		t.Fatal(err)
	}
	s := string(out)
	for _, want := range []string{
		`"traefik.enable=true"`,
		`"traefik.docker.network=frontend"`,
		`"traefik.http.routers.vttctl.entrypoints=web"`,
		"\"traefik.http.routers.vttctl.rule=Host(`vtt.example.com`)\"",
		`"traefik.http.services.vttctl.loadbalancer.server.port=80"`,
	} {
		if !strings.Contains(s, want) {
			t.Errorf("missing %s in\n%s", want, s)
		}
	}
	// Plain HTTP: no TLS labels, or Traefik would only match TLS.
	if strings.Contains(s, ".tls") || strings.Contains(s, "networks:") {
		t.Errorf("unexpected TLS or network in\n%s", s)
	}
}

func TestOverrideExternalHTTPSOnAnotherNetwork(t *testing.T) {
	c := cfg(config.TraefikExternal)
	c.TraefikNetwork, c.TraefikEntrypoint, c.TraefikCertResolver = "src_default", "websecure", "le"
	c.SSLEnabled, c.PublicProdPort = true, 443
	out, err := Override(c, nil)
	if err != nil {
		t.Fatal(err)
	}
	s := string(out)
	for _, want := range []string{
		`"traefik.http.routers.vttctl.tls=true"`,
		`"traefik.http.routers.vttctl.tls.certresolver=le"`,
		`"traefik.docker.network=src_default"`,
		"networks:\n      - traefik\nnetworks:\n  traefik:\n    external: true\n    name: src_default",
	} {
		if !strings.Contains(s, want) {
			t.Errorf("missing %q in\n%s", want, s)
		}
	}
}

func TestOverrideManaged(t *testing.T) {
	c := cfg(config.TraefikManaged)
	c.ACMEEmail = "gm@example.com"
	out, err := Override(c, nil)
	if err != nil {
		t.Fatal(err)
	}
	s := string(out)
	for _, want := range []string{
		"image: " + Image,
		`profiles: ["traefik"]`,
		"read_only: true",
		`cap_drop: ["ALL"]`,
		`"80:8000/tcp"`, `"443:8443/tcp"`,
		`entrypoint.to=:443"`,
		"acme.caserver=" + config.DefaultACMEServer,
		"acme.email=gm@example.com",
		"TRUSTED_PROXY_HOSTS=traefik",
	} {
		if !strings.Contains(s, want) {
			t.Errorf("missing %q in\n%s", want, s)
		}
	}
	if strings.Contains(s, "docker.sock") || strings.Contains(s, "traefik.enable") {
		t.Errorf("managed Traefik must not use Docker:\n%s", s)
	}
	dyn, err := Dynamic(c, nil)
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{"Host(`vtt.example.com`)", "certResolver: letsencrypt", `url: "http://web:80"`, "stsSeconds: 31536000"} {
		if !strings.Contains(string(dyn), want) {
			t.Errorf("dynamic config misses %q:\n%s", want, dyn)
		}
	}
	c.ACMEEmail = ""
	if out, _ := Override(c, nil); strings.Contains(string(out), "acme.email") {
		t.Error("empty email still passed to Traefik")
	}
}

func TestOverrideOff(t *testing.T) {
	out, err := Override(cfg(config.TraefikOff), nil)
	if err != nil || !strings.HasSuffix(string(out), "services: {}\n") {
		t.Fatalf("%v\n%s", err, out)
	}
}

func TestOverrideRejectsInjection(t *testing.T) {
	for _, mut := range []func(*config.Config){
		func(c *config.Config) { c.Domain = "example.com`) || Host(`evil" },
		func(c *config.Config) { c.TraefikEntrypoint = "web\"\n      - x" },
		func(c *config.Config) { c.TraefikNetwork = "a b" },
		func(c *config.Config) { c.ACMEEmail = "a@b.c\"\n" },
		func(c *config.Config) { c.ACMECAServer = "https://x/${HOME}" },
	} {
		c := cfg(config.TraefikExternal)
		mut(&c)
		if _, err := Override(c, nil); err == nil {
			t.Errorf("accepted %+v", c)
		}
	}
}

func TestIsTraefikImage(t *testing.T) {
	for img, want := range map[string]bool{
		"traefik:v3.0.2": true, "traefik": true, "docker.io/library/traefik:v3@sha256:abc": true,
		"ghcr.io/x/traefik:3": true, "traefik/whoami": false, "nginx:alpine": false, "my-traefik:1": false,
	} {
		if got := isTraefikImage(img); got != want {
			t.Errorf("isTraefikImage(%q) = %v", img, got)
		}
	}
}

// The host Traefik this was written against: flags, one network, and a
// malformed websecure entry point that Traefik ignores.
const inspectJSON = `[{"Id":"abc123","Name":"/src-vttos-router-1",
 "Args":["--providers.docker=true","--providers.docker.exposedbydefault=false","--entrypoints.web.address=:80","--entrypoints.websecure=:443","--certificatesresolvers.le.acme.storage=/a.json","--certificatesresolvers.le.acme.tlschallenge=true","--api.insecure=true"],
 "Config":{"Image":"traefik:v3.0.2","Cmd":["--providers.docker=true"]},
 "NetworkSettings":{"Networks":{"src_default":{}}}}]`

func TestDetect(t *testing.T) {
	f := execx.NewFake()
	f.On("docker ps", execx.Response{Stdout: "abc123\ttraefik:v3.0.2\tsrc\nown1\ttraefik:v3.8.3\tfoundryvtt_prod\nnn\tnginx:1\tx\n"})
	f.On("docker inspect abc123", execx.Response{Stdout: inspectJSON})
	got, err := Detect(context.Background(), f, "foundryvtt_prod")
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 1 {
		t.Fatalf("found %+v", got)
	}
	i := got[0]
	if i.Name != "src-vttos-router-1" || strings.Join(i.Networks, ",") != "src_default" || !i.DockerProvider || i.FromFile {
		t.Errorf("%+v", i)
	}
	if len(i.Entrypoints) != 1 || i.Entrypoints[0] != (Entrypoint{"web", ":80"}) {
		t.Errorf("entry points %+v", i.Entrypoints)
	}
	if strings.Join(i.Resolvers, ",") != "le" {
		t.Errorf("resolvers %v", i.Resolvers)
	}
	if !strings.Contains(i.Describe(), "web(:80)") {
		t.Error(i.Describe())
	}
}

func TestDetectConfigFile(t *testing.T) {
	f := execx.NewFake()
	f.On("docker ps", execx.Response{Stdout: "x1\ttraefik:v3\t\n"})
	f.On("docker inspect x1", execx.Response{Stdout: `[{"Id":"x1","Name":"/t","Args":[],"Config":{"Image":"traefik:v3"},"NetworkSettings":{"Networks":{"proxy":{},"host":{}}}}]`})
	got, err := Detect(context.Background(), f, "foundryvtt_prod")
	if err != nil || len(got) != 1 || !got[0].FromFile || !got[0].DockerProvider || strings.Join(got[0].Networks, ",") != "proxy" {
		t.Fatalf("%v %+v", err, got)
	}
}

func TestManagedCloudflareOnly(t *testing.T) {
	c := cfg(config.TraefikManaged)
	c.CloudflareOnly = true
	cf, err := cloudflare.Parse("173.245.48.0/20\n2400:cb00::/32")
	if err != nil {
		t.Fatal(err)
	}
	out, err := Override(c, cf)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(out), "--entrypoints.websecure.forwardedheaders.trustedips=173.245.48.0/20,2400:cb00::/32") {
		t.Errorf("Cloudflare not trusted for X-Forwarded-For:\n%s", out)
	}
	dyn, err := Dynamic(c, cf)
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{`middlewares: ["vttctl-cloudflare", "vttctl-hsts"]`, "ipAllowList:", `- "173.245.48.0/20"`, `- "127.0.0.0/8"`} {
		if !strings.Contains(string(dyn), want) {
			t.Errorf("missing %q in\n%s", want, dyn)
		}
	}
	c.CloudflareOnly = false
	if dyn, _ := Dynamic(c, cf); strings.Contains(string(dyn), "ipAllowList") {
		t.Errorf("allow list without CLOUDFLARE_ONLY:\n%s", dyn)
	}
}
