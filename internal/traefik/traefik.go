// Package traefik connects vttctl to Traefik: it finds a Traefik already
// running on the host, renders the Compose override that publishes nginx
// through it (TRAEFIK=external) or runs vttctl's own Traefik on ports 80
// and 443 (TRAEFIK=managed), and the managed Traefik's dynamic
// configuration.
package traefik

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/netip"
	"sort"
	"strings"
	"text/template"

	"github.com/llozanos81/vttctl/internal/cloudflare"
	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/execx"
)

// Image is the managed Traefik, pinned by digest. Dependabot cannot see
// it (it is not in a static Compose file): update it by hand, with
// TestImagesArePinned.
const Image = "traefik:v3.8.3@sha256:1b619d8d1a5b81c0669c88bb131d09e8fbf578f5105e6d4bc516121ef7db0a09"

// Service is the Compose service and DNS name of the managed Traefik.
const Service = "traefik"

// Profile is the Compose profile that enables the managed Traefik.
const Profile = "traefik"

// Resolver is the managed Traefik's Let's Encrypt certificate resolver.
const Resolver = "letsencrypt"

// Router is the name of the Traefik router and service for FoundryVTT.
const Router = "vttctl"

// Container ports of the managed Traefik; Docker publishes them on 80 and
// 443, so Traefik needs no privileges to bind them.
const (
	httpPort  = 8000
	httpsPort = 8443
)

var overrideTmpl = template.Must(template.New("override").Parse(`# Managed by vttctl: generated from .env (TRAEFIK={{.Mode}}) by
# ` + "`vttctl start`" + `. Do not edit; your changes will be overwritten.
{{- if eq .Mode "external"}}
services:
  web:
    labels:
      - "traefik.enable=true"
      - "traefik.docker.network={{.Network}}"
      - "traefik.http.routers.{{.Router}}.entrypoints={{.Entrypoint}}"
      - "traefik.http.routers.{{.Router}}.rule=Host(` + "`{{.FQDN}}`" + `)"
      - "traefik.http.routers.{{.Router}}.service={{.Router}}"
{{- if .TLS}}
      - "traefik.http.routers.{{.Router}}.tls=true"
{{- end}}
{{- if .CertResolver}}
      - "traefik.http.routers.{{.Router}}.tls.certresolver={{.CertResolver}}"
{{- end}}
      - "traefik.http.services.{{.Router}}.loadbalancer.server.port=80"
{{- if ne .Network "frontend"}}
    networks:
      - traefik
networks:
  traefik:
    external: true
    name: {{.Network}}
{{- end}}
{{- else if eq .Mode "managed"}}
services:
  traefik:
    # Terminates HTTPS for FoundryVTT with a Let's Encrypt certificate and
    # redirects HTTP to HTTPS. Its routes come from a file that vttctl
    # writes, so it has no Docker socket. Ports 80 and 443 are published
    # to unprivileged container ports.
    profiles: ["traefik"]
    image: {{.Image}}
    restart: always
    user: "${VTTCTL_UID}:${VTTCTL_GID}"
    read_only: true
    cap_drop: ["ALL"]
    security_opt: ["no-new-privileges:true"]
    command:
      - "--global.checknewversion=false"
      - "--global.sendanonymoususage=false"
      - "--log.level=INFO"
      - "--entrypoints.web.address=:{{.HTTPPort}}"
      - "--entrypoints.web.http.redirections.entrypoint.to=:443"
      - "--entrypoints.web.http.redirections.entrypoint.scheme=https"
      - "--entrypoints.web.http.redirections.entrypoint.permanent=true"
      - "--entrypoints.websecure.address=:{{.HTTPSPort}}"
{{- if .Cloudflare}}
      # CLOUDFLARE_ONLY: keep Cloudflare's X-Forwarded-For so nginx and the
      # login lockout see the player's address.
      - "--entrypoints.web.forwardedheaders.trustedips={{.CloudflareIPs}}"
      - "--entrypoints.websecure.forwardedheaders.trustedips={{.CloudflareIPs}}"
{{- end}}
      # /admin upload chunks and big /backups downloads take a while on
      # slow links; Traefik's 60 s default read timeout would cut them.
      - "--entrypoints.websecure.transport.respondingtimeouts.readtimeout=15m"
      - "--certificatesresolvers.{{.Resolver}}.acme.storage=/acme/acme.json"
      - "--certificatesresolvers.{{.Resolver}}.acme.httpchallenge.entrypoint=web"
      - "--certificatesresolvers.{{.Resolver}}.acme.caserver={{.CAServer}}"
{{- if .Email}}
      - "--certificatesresolvers.{{.Resolver}}.acme.email={{.Email}}"
{{- end}}
      - "--providers.file.directory=/dynamic"
      - "--providers.file.watch=true"
    ports:
      - "80:{{.HTTPPort}}/tcp"
      - "443:{{.HTTPSPort}}/tcp"
    volumes:
      - ${VTTCTL_HOME}/traefik/dynamic:/dynamic:ro
      - ${VTTCTL_HOME}/traefik/acme:/acme
    networks:
      - backend
  auth:
    environment:
      # The login lockout trusts X-Forwarded-For only from this Traefik.
      - TRUSTED_PROXY_HOSTS={{.Service}}
{{- else}}
services: {}
{{- end}}
`))

var dynamicTmpl = template.Must(template.New("dynamic").Parse(`# Managed by vttctl: generated from .env by ` + "`vttctl start`" + `. Do not edit.
http:
  routers:
    {{.Router}}:
      rule: "Host(` + "`{{.FQDN}}`" + `)"
      entryPoints: ["websecure"]
      service: {{.Router}}
      middlewares: [{{if .Cloudflare}}"{{.Router}}-cloudflare", {{end}}"{{.Router}}-hsts"]
      tls:
        certResolver: {{.Resolver}}
  middlewares:
    {{.Router}}-hsts:
      headers:
        stsSeconds: 31536000
{{- if .Cloudflare}}
    # CLOUDFLARE_ONLY: only Cloudflare's proxies, this server and private
    # networks may connect.
    {{.Router}}-cloudflare:
      ipAllowList:
        sourceRange:
{{- range .Sources}}
          - "{{.}}"
{{- end}}
{{- end}}
  services:
    {{.Router}}:
      loadBalancer:
        servers:
          - url: "http://web:80"
`))

type data struct {
	Mode, Network, Entrypoint, FQDN, CertResolver string
	TLS                                           bool
	Image, Resolver, CAServer, Email, Router      string
	Service                                       string
	HTTPPort, HTTPSPort                           int
	Cloudflare                                    bool
	CloudflareIPs                                 string
	Sources                                       []string
}

func newData(c config.Config, cf []netip.Prefix) data {
	d := data{
		Mode: c.Traefik, Network: c.TraefikNetwork, Entrypoint: c.TraefikEntrypoint,
		FQDN: c.FQDN(), CertResolver: c.TraefikCertResolver, TLS: c.SSLEnabled,
		Image: Image, Resolver: Resolver, CAServer: c.ACMEServer(), Email: c.ACMEEmail,
		Router: Router, Service: Service, HTTPPort: httpPort, HTTPSPort: httpsPort,
	}
	if c.CloudflareOnly && len(cf) > 0 {
		d.Cloudflare = true
		ips := make([]string, len(cf))
		for i, p := range cf {
			ips[i] = p.String()
		}
		d.CloudflareIPs = strings.Join(ips, ",")
		d.Sources = append(append([]string{}, cloudflare.Local...), ips...)
	}
	return d
}

// Override renders the Compose override for the production project. The
// values come from a validated config and parsed address ranges, so they
// cannot break out of the YAML strings or the Host rule. cf is the
// CLOUDFLARE_ONLY address list.
func Override(c config.Config, cf []netip.Prefix) ([]byte, error) {
	if err := c.Validate(); err != nil {
		return nil, err
	}
	var b bytes.Buffer
	if err := overrideTmpl.Execute(&b, newData(c, cf)); err != nil {
		return nil, err
	}
	return b.Bytes(), nil
}

// Dynamic renders the managed Traefik's routes to nginx.
func Dynamic(c config.Config, cf []netip.Prefix) ([]byte, error) {
	if err := c.Validate(); err != nil {
		return nil, err
	}
	var b bytes.Buffer
	if err := dynamicTmpl.Execute(&b, newData(c, cf)); err != nil {
		return nil, err
	}
	return b.Bytes(), nil
}

// Entrypoint is a Traefik entry point found in a container's arguments.
type Entrypoint struct {
	Name    string `json:"name"`
	Address string `json:"address"`
}

// HTTPS reports whether the entry point listens on port 443.
func (e Entrypoint) HTTPS() bool { return strings.HasSuffix(e.Address, ":443") }

// Instance is a Traefik container found on the host.
type Instance struct {
	ID, Name, Image string
	Networks        []string
	Entrypoints     []Entrypoint
	Resolvers       []string
	// DockerProvider is false when the arguments show Traefik does not
	// read Docker labels. Unknown (a config file) counts as true.
	DockerProvider bool
	// FromFile is true when Traefik reads a configuration file, so its
	// entry points and resolvers are not known.
	FromFile bool
}

// Describe is a one-line summary for prompts.
func (i Instance) Describe() string {
	var eps []string
	for _, e := range i.Entrypoints {
		eps = append(eps, e.Name+"("+e.Address+")")
	}
	s := fmt.Sprintf("%s (%s), networks: %s", i.Name, i.Image, strings.Join(i.Networks, ", "))
	if len(eps) > 0 {
		s += "; entry points: " + strings.Join(eps, ", ")
	}
	if len(i.Resolvers) > 0 {
		s += "; certificate resolvers: " + strings.Join(i.Resolvers, ", ")
	}
	if i.FromFile {
		s += "; configured with a file"
	}
	return s
}

// Detect lists running Traefik containers other than vttctl's own.
func Detect(ctx context.Context, r execx.Runner, ownProject string) ([]Instance, error) {
	out, err := r.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"ps", "--format", `{{.ID}}	{{.Image}}	{{.Label "com.docker.compose.project"}}`,
	}})
	if err != nil {
		return nil, fmt.Errorf("list containers: %w", err)
	}
	var ids []string
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		f := strings.Split(line, "\t")
		if len(f) < 2 || !isTraefikImage(f[1]) || len(f) > 2 && f[2] == ownProject {
			continue
		}
		ids = append(ids, f[0])
	}
	var found []Instance
	for _, id := range ids {
		raw, err := r.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"inspect", id}})
		if err != nil {
			return nil, fmt.Errorf("inspect %s: %w", id, err)
		}
		inst, err := parseInspect(raw)
		if err != nil {
			return nil, err
		}
		found = append(found, inst)
	}
	return found, nil
}

// isTraefikImage matches traefik, library/traefik, any registry's
// .../traefik, with a tag or digest.
func isTraefikImage(ref string) bool {
	ref, _, _ = strings.Cut(ref, "@")
	if i := strings.LastIndex(ref, ":"); i > strings.LastIndex(ref, "/") {
		ref = ref[:i]
	}
	return ref == "traefik" || strings.HasSuffix(ref, "/traefik")
}

func parseInspect(raw []byte) (Instance, error) {
	var v []struct {
		ID     string `json:"Id"`
		Name   string
		Args   []string
		Config struct {
			Image string
			Cmd   []string
		}
		NetworkSettings struct {
			Networks map[string]json.RawMessage
		}
	}
	if err := json.Unmarshal(raw, &v); err != nil {
		return Instance{}, fmt.Errorf("parse docker inspect: %w", err)
	}
	if len(v) != 1 {
		return Instance{}, fmt.Errorf("docker inspect returned %d containers", len(v))
	}
	c := v[0]
	inst := Instance{ID: c.ID, Name: strings.TrimPrefix(c.Name, "/"), Image: c.Config.Image, DockerProvider: true}
	for n := range c.NetworkSettings.Networks {
		if n != "host" && n != "none" {
			inst.Networks = append(inst.Networks, n)
		}
	}
	sort.Strings(inst.Networks)
	args := c.Args
	if len(args) == 0 {
		args = c.Config.Cmd
	}
	flags := 0
	resolvers := map[string]bool{}
	docker := false
	for _, a := range args {
		a = strings.TrimLeft(a, "-")
		key, val, _ := strings.Cut(a, "=")
		lk := strings.ToLower(key)
		switch {
		case strings.HasPrefix(lk, "configfile"):
			inst.FromFile = true
		case strings.HasPrefix(lk, "entrypoints.") && strings.HasSuffix(lk, ".address"):
			name := key[len("entrypoints.") : len(key)-len(".address")]
			if !strings.Contains(name, ".") {
				inst.Entrypoints = append(inst.Entrypoints, Entrypoint{Name: name, Address: val})
			}
		case strings.HasPrefix(lk, "certificatesresolvers."):
			if name, _, ok := strings.Cut(key[len("certificatesresolvers."):], "."); ok {
				resolvers[name] = true
			}
		case strings.HasPrefix(lk, "providers.docker"):
			docker = true
		}
		if strings.Contains(key, ".") {
			flags++
		}
	}
	// Without flags Traefik reads /etc/traefik/traefik.y(a)ml or .toml.
	if flags == 0 {
		inst.FromFile = true
	}
	if !inst.FromFile && !docker {
		inst.DockerProvider = false
	}
	for r := range resolvers {
		inst.Resolvers = append(inst.Resolvers, r)
	}
	sort.Strings(inst.Resolvers)
	return inst, nil
}
